use super::{Conv, Header, Weights, conv};
use crate::{Result, graph::Budget, tensor::Tensor};

pub(super) struct Coupling {
    pre: Conv,
    condition: Conv,
    stages: Vec<(Conv, Conv)>,
    post: Conv,
    hidden: usize,
}

impl Coupling {
    pub(super) fn read(w: &mut Weights<'_>, h: &Header) -> Result<Self> {
        let hidden = h.flow_hidden;
        let count = h.flow_dilations.len();
        let pre = conv(w, h.latent / 2, hidden, 1)?;
        let condition = Conv::read(w, h.conditioning, 2 * hidden * count, 1, 1)?;
        let mut stages = Vec::with_capacity(count);
        for (i, &d) in h.flow_dilations.iter().enumerate() {
            let skip = if i + 1 < count { 2 * hidden } else { hidden };
            stages.push((
                Conv::read(w, hidden, 2 * hidden, h.flow_kernel, d)?,
                Conv::read(w, hidden, skip, 1, 1)?,
            ));
        }
        Ok(Self {
            pre,
            condition,
            stages,
            post: conv(w, hidden, h.latent / 2, 1)?,
            hidden,
        })
    }

    pub(super) fn reverse(
        &self,
        x: &mut Tensor,
        speaker: &Tensor,
        budget: &mut Budget,
    ) -> Result<()> {
        let frames = x.rows();
        let width = x.cols();
        budget.spend(0, frames * (width / 2 + 2 * self.hidden))?;
        let mut first = Tensor::zeros(frames, width / 2)?;
        for (i, row) in x.values_mut().chunks_exact_mut(width).enumerate() {
            row.reverse();
            first.row_mut(i).copy_from_slice(&row[..width / 2]);
        }
        let mut h = self.pre.run(&first, budget)?;
        let cond = self.condition.run(speaker, budget)?;
        let mut sum = Tensor::zeros(frames, self.hidden)?;
        let mut gated = Tensor::zeros(frames, self.hidden)?;
        for (i, (input, skip)) in self.stages.iter().enumerate() {
            let g = input.run(&h, budget)?;
            let (c1, c2) =
                cond.values()[i * 2 * self.hidden..(i + 1) * 2 * self.hidden].split_at(self.hidden);
            for j in 0..frames {
                let (a, b) = g.row(j).split_at(self.hidden);
                for n in 0..self.hidden {
                    gated.row_mut(j)[n] = (a[n] + c1[n]).tanh() / (1. + (-(b[n] + c2[n])).exp());
                }
            }
            let s = skip.run(&gated, budget)?;
            for j in 0..frames {
                let out = if i + 1 < self.stages.len() {
                    let (r, skip) = s.row(j).split_at(self.hidden);
                    for (v, &change) in h.row_mut(j).iter_mut().zip(r) {
                        *v += change;
                    }
                    skip
                } else {
                    s.row(j)
                };
                for (v, &s) in sum.row_mut(j).iter_mut().zip(out) {
                    *v += s;
                }
            }
        }
        let shift = self.post.run(&sum, budget)?;
        for (i, row) in x.values_mut().chunks_exact_mut(width).enumerate() {
            for (v, &m) in row[width / 2..].iter_mut().zip(shift.row(i)) {
                *v -= m;
            }
        }
        Ok(())
    }
}
