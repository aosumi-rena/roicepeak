use super::{Conv, Header, Weights, conv};
use crate::{Result, graph::Budget, rnni::product, tensor::Tensor};

struct Relative {
    keys: Tensor,
    values: Tensor,
    radius: usize,
}

pub(super) struct Attention {
    query: Conv,
    key: Conv,
    value: Conv,
    output: Conv,
    heads: usize,
    relative: Option<Relative>,
}

impl Attention {
    pub(super) fn read(
        w: &mut Weights<'_>,
        channels: usize,
        heads: usize,
        radius: Option<usize>,
    ) -> Result<Self> {
        let width = channels / heads;
        let relative = radius
            .map(|r| -> Result<Relative> {
                Ok(Relative {
                    keys: w.half_tensor(2 * r + 1, width)?,
                    values: w.half_tensor(2 * r + 1, width)?,
                    radius: r,
                })
            })
            .transpose()?;
        Ok(Self {
            query: conv(w, channels, channels, 1)?,
            key: conv(w, channels, channels, 1)?,
            value: conv(w, channels, channels, 1)?,
            output: conv(w, channels, channels, 1)?,
            heads,
            relative,
        })
    }

    pub(super) fn heads(&self) -> usize {
        self.heads
    }

    pub(super) fn run(
        &self,
        x: &Tensor,
        source: &Tensor,
        budget: &mut Budget,
        mut alignment: Option<&mut Tensor>,
    ) -> Result<Tensor> {
        let q = self.query.run(x, budget)?;
        let k = self.key.run(source, budget)?;
        let v = self.value.run(source, budget)?;
        let width = q.cols() / self.heads;
        let (target, source) = (q.rows(), k.rows());
        let tile = target.min(64);
        let local = self.relative.as_ref().map_or(0, |r| 2 * r.radius + 1);
        budget.spend(
            target
                .saturating_mul(source + local)
                .saturating_mul(q.cols())
                .saturating_mul(2),
            2 * source * width + tile * (source + 2 * width) + target * q.cols(),
        )?;
        let mut output = Tensor::zeros(target, q.cols())?;
        let mut keys = vec![0.; source * width];
        let mut values = vec![0.; source * width];
        let mut queries = vec![0.; tile * width];
        let mut scores = vec![0.; tile * source];
        let mut head_output = vec![0.; tile * width];
        let scale = (width as f32).sqrt().recip();
        for h in 0..self.heads {
            let range = h * width..(h + 1) * width;
            for j in 0..source {
                keys[j * width..(j + 1) * width].copy_from_slice(&k.row(j)[range.clone()]);
                for (c, &a) in v.row(j)[range.clone()].iter().enumerate() {
                    values[c * source + j] = a;
                }
            }
            for start in (0..target).step_by(tile) {
                let n = tile.min(target - start);
                let queries = &mut queries[..n * width];
                let scores = &mut scores[..n * source];
                let head_output = &mut head_output[..n * width];
                for (i, row) in queries.chunks_exact_mut(width).enumerate() {
                    for (v, &a) in row.iter_mut().zip(&q.row(start + i)[range.clone()]) {
                        *v = a * scale;
                    }
                }
                product::rows(queries, &keys, width, source, scores)?;
                for (i, row) in scores.chunks_exact_mut(source).enumerate() {
                    let pos = start + i;
                    if let Some(r) = &self.relative {
                        let query = &queries[i * width..(i + 1) * width];
                        for j in pos.saturating_sub(r.radius)..(pos + r.radius + 1).min(source) {
                            let key = r.keys.row(j + r.radius - pos);
                            row[j] += query.iter().zip(key).map(|(&a, &b)| a * b).sum::<f32>();
                        }
                    }
                    let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                    let mut sum = 0.;
                    for v in &mut *row {
                        *v = (*v - max).exp();
                        sum += *v;
                    }
                    for v in &mut *row {
                        *v /= sum;
                    }
                    if let Some(a) = alignment.as_deref_mut() {
                        for (acc, &p) in a.row_mut(pos).iter_mut().zip(row.iter()) {
                            *acc += p;
                        }
                    }
                }
                product::rows(scores, &values, source, width, head_output)?;
                for (i, o) in head_output.chunks_exact_mut(width).enumerate() {
                    let pos = start + i;
                    if let Some(r) = &self.relative {
                        let row = &scores[i * source..(i + 1) * source];
                        for j in pos.saturating_sub(r.radius)..(pos + r.radius + 1).min(source) {
                            let e = r.values.row(j + r.radius - pos);
                            for (v, &a) in o.iter_mut().zip(e) {
                                *v += row[j] * a;
                            }
                        }
                    }
                    output.row_mut(pos)[range.clone()].copy_from_slice(o);
                }
            }
        }
        self.output.run(&output, budget)
    }
}

struct Normalization {
    gain: Tensor,
    bias: Tensor,
    epsilon: f32,
}

impl Normalization {
    fn read(w: &mut Weights<'_>, h: &Header) -> Result<Self> {
        Ok(Self {
            gain: w.half_tensor(1, h.hidden)?,
            bias: w.half_tensor(1, h.hidden)?,
            epsilon: h.norm_epsilon,
        })
    }

    fn apply(&self, x: &mut Tensor, change: &Tensor) {
        let width = x.cols();
        for (i, row) in x.values_mut().chunks_exact_mut(width).enumerate() {
            for (v, &d) in row.iter_mut().zip(change.row(i)) {
                *v += d;
            }
            let mean = row.iter().map(|&v| f64::from(v)).sum::<f64>() / width as f64;
            let var = row
                .iter()
                .map(|&v| (f64::from(v) - mean).powi(2))
                .sum::<f64>()
                / width as f64;
            let inv = (var + f64::from(self.epsilon)).sqrt().recip() as f32;
            for ((v, &g), &b) in row
                .iter_mut()
                .zip(self.gain.values())
                .zip(self.bias.values())
            {
                *v = (*v - mean as f32) * inv * g + b;
            }
        }
    }
}

struct Block {
    attention: Attention,
    norm1: Normalization,
    expand: Conv,
    reduce: Conv,
    norm2: Normalization,
}

pub(super) struct Encoder(Vec<Block>);

impl Encoder {
    pub(super) fn read(w: &mut Weights<'_>, h: &Header, layers: usize) -> Result<Self> {
        let mut blocks = Vec::with_capacity(layers);
        for _ in 0..layers {
            blocks.push(Block {
                attention: Attention::read(w, h.hidden, h.heads, Some(h.relative_window))?,
                norm1: Normalization::read(w, h)?,
                expand: conv(w, h.hidden, h.filter_width, h.kernel)?,
                reduce: conv(w, h.filter_width, h.hidden, h.kernel)?,
                norm2: Normalization::read(w, h)?,
            });
        }
        Ok(Self(blocks))
    }

    pub(super) fn run(&self, mut x: Tensor, budget: &mut Budget) -> Result<Tensor> {
        for b in &self.0 {
            let a = b.attention.run(&x, &x, budget, None)?;
            b.norm1.apply(&mut x, &a);
            let mut y = b.expand.run(&x, budget)?;
            for v in y.values_mut() {
                *v = v.max(0.);
            }
            let y = b.reduce.run(&y, budget)?;
            b.norm2.apply(&mut x, &y);
        }
        Ok(x)
    }
}
