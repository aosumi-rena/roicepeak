use super::{Header, Projection, Weights};
use crate::{Result, graph::Budget, tensor::Tensor};

#[derive(Default)]
pub(super) struct Cache {
    keys: Vec<f32>,
    values: Vec<f32>,
}

impl Cache {
    pub(super) fn truncate(&mut self, elements: usize) {
        self.keys.truncate(elements);
        self.values.truncate(elements);
    }
}

struct LayerNorm {
    weight: Tensor,
    bias: Tensor,
    eps: f32,
}

impl LayerNorm {
    fn read(data: &mut Weights<'_>, h: &Header) -> Result<Self> {
        Ok(Self {
            weight: data.half_tensor(1, h.width)?,
            bias: data.half_tensor(1, h.width)?,
            eps: h.eps,
        })
    }
    fn apply(&self, x: &mut Tensor, residual: &Tensor) {
        let width = x.cols();
        for (row, add) in x
            .values_mut()
            .chunks_exact_mut(width)
            .zip(residual.values().chunks_exact(width))
        {
            for (v, &r) in row.iter_mut().zip(add) {
                *v += r;
            }
            let mean = row.iter().sum::<f32>() / width as f32;
            let var = row.iter().map(|&v| (v - mean) * (v - mean)).sum::<f32>() / width as f32;
            let scale = (var + self.eps).sqrt().recip();
            for ((v, &w), &b) in row
                .iter_mut()
                .zip(self.weight.values())
                .zip(self.bias.values())
            {
                *v = (*v - mean) * scale * w + b;
            }
        }
    }
}

pub(super) struct Block {
    qkv: Projection,
    mix: Projection,
    expand: Projection,
    reduce: Projection,
    attention_norm: LayerNorm,
    output_norm: LayerNorm,
    heads: usize,
}

impl Block {
    pub(super) fn estimated_bytes(&self) -> usize {
        crate::memory::sum([
            self.qkv.estimated_bytes(),
            self.mix.estimated_bytes(),
            self.expand.estimated_bytes(),
            self.reduce.estimated_bytes(),
            self.attention_norm.weight.estimated_bytes(),
            self.attention_norm.bias.estimated_bytes(),
            self.output_norm.weight.estimated_bytes(),
            self.output_norm.bias.estimated_bytes(),
        ])
    }

    pub(super) fn read(data: &mut Weights<'_>, h: &Header) -> Result<Self> {
        Ok(Self {
            qkv: data.projection(h.width, 3 * h.width, true)?,
            mix: data.projection(h.width, h.width, true)?,
            expand: data.projection(h.width, h.hidden, true)?,
            reduce: data.projection(h.hidden, h.width, true)?,
            attention_norm: LayerNorm::read(data, h)?,
            output_norm: LayerNorm::read(data, h)?,
            heads: h.heads,
        })
    }

    pub(super) fn run(
        &self,
        mut x: Tensor,
        cache: &mut Cache,
        text: usize,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        let rows = x.rows();
        let width = x.cols();
        let before = cache.keys.len() / width;
        let len = before + rows;
        let size = width / self.heads;
        let scale = (size as f32).sqrt().recip();
        let qkv = self.qkv.run(&x, budget)?;
        budget.spend(
            2usize
                .saturating_mul(rows)
                .saturating_mul(len)
                .saturating_mul(width),
            3 * rows * width + len,
        )?;
        for qkv in qkv.values().chunks_exact(3 * width) {
            cache.keys.extend_from_slice(&qkv[width..2 * width]);
            cache.values.extend_from_slice(&qkv[2 * width..]);
        }
        let mut mixed = Tensor::zeros(rows, width)?;
        let mut logits = vec![0.0; len];
        for i in 0..rows {
            let limit = text.max(before + i + 1);
            for head in 0..self.heads {
                let first = head * size;
                let range = first..first + size;
                let q = &qkv.row(i)[range.clone()];
                let mut max = f32::NEG_INFINITY;
                for (score, k) in logits[..limit]
                    .iter_mut()
                    .zip(cache.keys.chunks_exact(width))
                {
                    *score = q
                        .iter()
                        .zip(&k[range.clone()])
                        .map(|(a, b)| a * b)
                        .sum::<f32>()
                        * scale;
                    max = max.max(*score);
                }
                let scores = &mut logits[..limit];
                for s in &mut *scores {
                    *s = (*s - max).exp();
                }
                let norm = scores.iter().sum::<f32>().recip();
                let out = &mut mixed.row_mut(i)[range.clone()];
                for (&s, v) in scores.iter().zip(cache.values.chunks_exact(width)) {
                    let weight = s * norm;
                    for (y, &v) in out.iter_mut().zip(&v[range.clone()]) {
                        *y += weight * v;
                    }
                }
            }
        }
        self.attention_norm
            .apply(&mut x, &self.mix.run(&mixed, budget)?);
        let mut expanded = self.expand.run(&x, budget)?;
        for v in expanded.values_mut() {
            *v = v.max(0.0);
        }
        self.output_norm
            .apply(&mut x, &self.reduce.run(&expanded, budget)?);
        Ok(x)
    }
}
