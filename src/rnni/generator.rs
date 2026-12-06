use super::{
    Weights,
    filter::{Conv, Upsample},
};
use crate::{Result, graph::Budget, invalid, tensor::Tensor};
use serde::Deserialize;

#[derive(Deserialize)]
struct Header {
    sample_rate: u32,
    latent: usize,
    conditioning: usize,
    channels: usize,
    edge_kernel: usize,
    upsample: Vec<[usize; 2]>,
    residual_kernels: Vec<usize>,
    dilations: Vec<Vec<usize>>,
    slope: f32,
    final_slope: f32,
}

struct Stage {
    upsample: Upsample,
    branches: Vec<Vec<(Conv, Conv)>>,
}

pub struct WaveDecoder {
    pre: Conv,
    condition: Conv,
    stages: Vec<Stage>,
    post: Conv,
    slope: f32,
    final_slope: f32,
    rate: u32,
    stride: usize,
    halo: usize,
    tile: usize,
}

fn leak(x: &mut Tensor, slope: f32) {
    for v in x.values_mut() {
        if *v < 0.0 {
            *v *= slope;
        }
    }
}

impl WaveDecoder {
    pub const MAX_BYTES: usize = 384 * 1024 * 1024;

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let (h, mut w) = Weights::open_limited::<Header>(bytes, 5, Self::MAX_BYTES)?;
        let odd_kernel = |k: usize| (1..=31).contains(&k) && k % 2 == 1;
        if !(8000..=96000).contains(&h.sample_rate)
            || !(1..=2048).contains(&h.latent)
            || !(1..=4096).contains(&h.conditioning)
            || !(2..=2048).contains(&h.channels)
            || !odd_kernel(h.edge_kernel)
            || h.upsample.is_empty()
            || h.upsample.len() > 10
            || h.residual_kernels.is_empty()
            || h.residual_kernels.len() > 8
            || h.residual_kernels.len() != h.dilations.len()
            || !h.residual_kernels.iter().copied().all(odd_kernel)
            || h.dilations
                .iter()
                .any(|ds| ds.is_empty() || ds.len() > 8 || ds.iter().any(|d| !(1..=32).contains(d)))
            || ![h.slope, h.final_slope]
                .into_iter()
                .all(|v| (0.0..=1.0).contains(&v))
        {
            return Err(invalid("Invalid neural waveform model dimensions"));
        }
        let pre = Conv::read(&mut w, h.latent, h.channels, h.edge_kernel, 1)?;
        let condition = Conv::read(&mut w, h.conditioning, h.channels, 1, 1)?;
        let mut stages = Vec::with_capacity(h.upsample.len());
        let mut channels = h.channels;
        let mut stride = 1usize;
        let mut peak = h.channels;
        for &[s, k] in &h.upsample {
            if !(1..=32).contains(&s)
                || k < s
                || k > 64
                || (k - s) % 2 != 0
                || channels % 2 != 0
                || stride * s > 4096
            {
                return Err(invalid("Invalid waveform upsampling geometry"));
            }
            let next = channels / 2;
            let upsample = Upsample::read(&mut w, channels, next, k, s)?;
            channels = next;
            stride *= s;
            peak = peak.max(channels * stride);
            let mut branches = Vec::new();
            for (&k, ds) in h.residual_kernels.iter().zip(&h.dilations) {
                let mut pairs = Vec::new();
                for &d in ds {
                    pairs.push((
                        Conv::read(&mut w, channels, channels, k, d)?,
                        Conv::read(&mut w, channels, channels, k, 1)?,
                    ));
                }
                branches.push(pairs);
            }
            stages.push(Stage { upsample, branches });
        }
        let post = Conv::read(&mut w, channels, 1, h.edge_kernel, 1)?;
        w.finish()?;
        let residual = h
            .residual_kernels
            .iter()
            .zip(&h.dilations)
            .map(|(&k, ds)| (k / 2) * ds.iter().map(|d| d + 1).sum::<usize>())
            .max()
            .unwrap_or(0);
        let mut halo = h.edge_kernel / 2;
        for &[s, k] in h.upsample.iter().rev() {
            halo = (halo + residual + k - 1).div_ceil(s);
        }
        halo += h.edge_kernel / 2;
        let window = (4 * 1024 * 1024 / peak).min(512);
        let tile = window
            .checked_sub(2 * halo)
            .filter(|&n| n > 0)
            .ok_or_else(|| invalid("Waveform convolution context exceeds working limit"))?;
        Ok(Self {
            pre,
            condition,
            stages,
            post,
            slope: h.slope,
            final_slope: h.final_slope,
            rate: h.sample_rate,
            stride,
            halo,
            tile,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }
    pub fn samples_per_frame(&self) -> usize {
        self.stride
    }

    fn segment(&self, x: &Tensor, condition: &Tensor, budget: &mut Budget) -> Result<Tensor> {
        let mut x = self.pre.run(x, budget)?;
        let channels = x.cols();
        for row in x.values_mut().chunks_exact_mut(channels) {
            for (a, b) in row.iter_mut().zip(condition.values()) {
                *a += b;
            }
        }
        for stage in &self.stages {
            leak(&mut x, self.slope);
            let up = stage.upsample.run(&x, budget)?;
            let mut sum = Tensor::zeros(up.rows(), up.cols())?;
            for branch in &stage.branches {
                let mut r = up.clone();
                for (c1, c2) in branch {
                    let mut h = r.clone();
                    leak(&mut h, self.slope);
                    let mut h = c1.run(&h, budget)?;
                    leak(&mut h, self.slope);
                    let h = c2.run(&h, budget)?;
                    for (a, v) in r.values_mut().iter_mut().zip(h.values()) {
                        *a += v;
                    }
                }
                for (a, v) in sum.values_mut().iter_mut().zip(r.values()) {
                    *a += v;
                }
            }
            for y in sum.values_mut() {
                *y /= stage.branches.len() as f32;
            }
            x = sum;
        }
        leak(&mut x, self.final_slope);
        let mut out = self.post.run(&x, budget)?;
        for y in out.values_mut() {
            *y = y.tanh();
        }
        out.ensure_finite()?;
        Ok(out)
    }

    pub fn decode(
        &self,
        latent: &Tensor,
        condition: &Tensor,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        if condition.rows() != 1 || latent.rows() == 0 {
            return Err(invalid("Invalid waveform conditioning shape"));
        }
        let condition = self.condition.run(condition, budget)?;
        let count = latent
            .rows()
            .checked_mul(self.stride)
            .ok_or_else(|| invalid("Waveform length overflow"))?;
        let mut output = Tensor::zeros(count, 1)?;
        for start in (0..latent.rows()).step_by(self.tile) {
            let end = (start + self.tile).min(latent.rows());
            let left = start.saturating_sub(self.halo);
            let right = (end + self.halo).min(latent.rows());
            let segment = Tensor::new(
                right - left,
                latent.cols(),
                latent.values()[left * latent.cols()..right * latent.cols()].to_vec(),
            )?;
            let pcm = self.segment(&segment, &condition, budget)?;
            output.values_mut()[start * self.stride..end * self.stride].copy_from_slice(
                &pcm.values()[(start - left) * self.stride..(end - left) * self.stride],
            );
        }
        Ok(output)
    }
}
