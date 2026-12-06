mod encoder;
mod flow;

use super::{Weights, filter::Conv};
use crate::{
    Result,
    graph::Budget,
    invalid,
    tensor::{Tensor, checked_elements},
};
use encoder::{Attention, Encoder};
use flow::Coupling;
use serde::Deserialize;

#[derive(Deserialize)]
struct Header {
    codes: usize,
    code_width: usize,
    phones: usize,
    hidden: usize,
    latent: usize,
    conditioning: usize,
    frames_per_code: usize,
    heads: usize,
    filter_width: usize,
    kernel: usize,
    relative_window: usize,
    encoder_layers: [usize; 3],
    cross_width: usize,
    cross_heads: usize,
    flows: usize,
    flow_hidden: usize,
    flow_kernel: usize,
    flow_dilations: Vec<usize>,
    norm_epsilon: f32,
    noise_scale: f32,
}

impl Header {
    fn validate(&self) -> Result<()> {
        let odd = |n| (1..=31).contains(&n) && n % 2 == 1;
        if ![self.codes, self.phones]
            .iter()
            .all(|v| (1..=65536).contains(v))
            || ![
                self.code_width,
                self.hidden,
                self.latent,
                self.conditioning,
                self.cross_width,
                self.flow_hidden,
            ]
            .iter()
            .all(|v| (1..=4096).contains(v))
            || !(1..=8).contains(&self.frames_per_code)
            || self.latent % 2 != 0
            || self.heads == 0
            || self.hidden % self.heads != 0
            || self.cross_heads == 0
            || self.cross_width % self.cross_heads != 0
            || !(1..=8192).contains(&self.filter_width)
            || !odd(self.kernel)
            || !odd(self.flow_kernel)
            || self.relative_window > 64
            || !self.encoder_layers.iter().all(|v| (1..=32).contains(v))
            || !(1..=16).contains(&self.flows)
            || self.flow_dilations.is_empty()
            || self.flow_dilations.len() > 16
            || !self.flow_dilations.iter().all(|v| (1..=256).contains(v))
            || !(0.0 < self.norm_epsilon && self.norm_epsilon <= 1.0)
            || !(0.0..=4.0).contains(&self.noise_scale)
        {
            return Err(invalid("Invalid semantic acoustic model dimensions"));
        }
        Ok(())
    }
}

pub struct SemanticDecoder {
    codes: Tensor,
    phones: Tensor,
    code_projection: Conv,
    speaker_projection: Conv,
    code_encoder: Encoder,
    phone_encoder: Encoder,
    content: Conv,
    text: Conv,
    cross: Attention,
    mix: Conv,
    output_encoder: Encoder,
    distribution: Conv,
    flows: Vec<Coupling>,
    latent: usize,
    conditioning: usize,
    frames_per_code: usize,
    noise_scale: f32,
}

fn conv(w: &mut Weights<'_>, inputs: usize, outputs: usize, taps: usize) -> Result<Conv> {
    let weights = w.half_tensor(outputs, inputs * taps)?;
    let bias = w.half_tensor(1, outputs)?;
    Conv::from_parts(weights, bias, inputs, taps, 1)
}

fn embed(table: &Tensor, ids: &[usize], repeat: usize, budget: &mut Budget) -> Result<Tensor> {
    let frames = ids.len() * repeat;
    budget.spend(0, frames * table.cols())?;
    let mut x = Tensor::zeros(frames, table.cols())?;
    for (i, row) in x.values_mut().chunks_exact_mut(table.cols()).enumerate() {
        row.copy_from_slice(table.row(ids[i / repeat]));
    }
    Ok(x)
}

pub(crate) fn interpolate_frames(
    source: &Tensor,
    positions: impl ExactSizeIterator<Item = f64>,
    budget: &mut Budget,
) -> Result<Tensor> {
    let size = checked_elements(positions.len(), source.cols())?;
    if source.rows() == 0 {
        return Err(invalid("Empty acoustic frame sequence"));
    }
    budget.spend(size * 3, size)?;
    let mut result = Tensor::zeros(positions.len(), source.cols())?;
    let last = source.rows() - 1;
    for (dest, at) in result
        .values_mut()
        .chunks_exact_mut(source.cols())
        .zip(positions)
    {
        let at = at.clamp(0.0, last as f64);
        let left = at.floor() as usize;
        let weight = (at - left as f64) as f32;
        for ((out, &a), &b) in dest
            .iter_mut()
            .zip(source.row(left))
            .zip(source.row((left + 1).min(last)))
        {
            *out = (1.0 - weight) * a + weight * b;
        }
    }
    Ok(result)
}

impl SemanticDecoder {
    pub const MAX_BYTES: usize = 256 * 1024 * 1024;

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let (h, mut w) = Weights::open_limited::<Header>(bytes, 6, Self::MAX_BYTES)?;
        h.validate()?;
        let codes = w.half_tensor(h.codes, h.code_width)?;
        let phones = w.half_tensor(h.phones, h.hidden)?;
        let code_projection = conv(&mut w, h.code_width, h.hidden, 1)?;
        let speaker_projection = conv(&mut w, h.conditioning, h.cross_width, 1)?;
        let code_encoder = Encoder::read(&mut w, &h, h.encoder_layers[0])?;
        let phone_encoder = Encoder::read(&mut w, &h, h.encoder_layers[1])?;
        let content = conv(&mut w, h.hidden, h.cross_width, 1)?;
        let text = conv(&mut w, h.hidden, h.cross_width, 1)?;
        let cross = Attention::read(&mut w, h.cross_width, h.cross_heads, None)?;
        let mix = conv(&mut w, h.cross_width, h.hidden, 1)?;
        let output_encoder = Encoder::read(&mut w, &h, h.encoder_layers[2])?;
        let distribution = conv(&mut w, h.hidden, 2 * h.latent, 1)?;
        let flows = (0..h.flows)
            .map(|_| Coupling::read(&mut w, &h))
            .collect::<Result<Vec<_>>>()?;
        w.finish()?;
        Ok(Self {
            codes,
            phones,
            code_projection,
            speaker_projection,
            code_encoder,
            phone_encoder,
            content,
            text,
            cross,
            mix,
            output_encoder,
            distribution,
            flows,
            latent: h.latent,
            conditioning: h.conditioning,
            frames_per_code: h.frames_per_code,
            noise_scale: h.noise_scale,
        })
    }

    pub fn latent_width(&self) -> usize {
        self.latent
    }

    pub fn frames_per_code(&self) -> usize {
        self.frames_per_code
    }

    pub fn conditioning_width(&self) -> usize {
        self.conditioning
    }

    pub fn latent(
        &self,
        codes: &[usize],
        phones: &[usize],
        speaker: &[f32],
        epsilon: &Tensor,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        self.latent_at_speed(codes, phones, speaker, epsilon, 1.0, budget)
    }

    pub fn latent_at_speed(
        &self,
        codes: &[usize],
        phones: &[usize],
        speaker: &[f32],
        epsilon: &Tensor,
        speed: f64,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        if !speed.is_finite() || speed <= 0.0 {
            return Err(invalid("Invalid acoustic playback speed"));
        }
        let frames = codes
            .len()
            .checked_mul(self.frames_per_code)
            .ok_or_else(|| invalid("Semantic frame count overflow"))?;
        let rows = if speed == 1.0 {
            Some(frames)
        } else {
            ((frames as f64 / speed) as usize).checked_add(1)
        };
        if rows != Some(epsilon.rows()) || epsilon.rows() == 0 || epsilon.cols() != self.latent {
            return Err(invalid("Invalid semantic acoustic noise dimensions"));
        }
        let speaker = self.speaker(speaker)?;
        let (features, _) = self.features(codes, phones, &speaker, false, budget)?;
        let count = epsilon.rows();
        let features = if count == frames {
            features
        } else {
            let ratio = frames as f32 / count as f32;
            interpolate_frames(
                &features,
                (0..count).map(|i| f64::from((i as f32 + 0.5) * ratio - 0.5)),
                budget,
            )?
        };
        self.sample_features(&features, &speaker, epsilon, budget)
    }

    pub fn latent_with_alignment(
        &self,
        codes: &[usize],
        phones: &[usize],
        speaker: &[f32],
        epsilon: &Tensor,
        budget: &mut Budget,
    ) -> Result<(Tensor, Tensor)> {
        if codes.len().checked_mul(self.frames_per_code) != Some(epsilon.rows())
            || epsilon.cols() != self.latent
        {
            return Err(invalid("Invalid semantic acoustic noise dimensions"));
        }
        let speaker = self.speaker(speaker)?;
        let (features, alignment) =
            self.features_with_alignment(codes, phones, &speaker, budget)?;
        let latent = self.sample_features(&features, &speaker, epsilon, budget)?;
        Ok((latent, alignment))
    }

    pub(super) fn features_with_alignment(
        &self,
        codes: &[usize],
        phones: &[usize],
        speaker: &Tensor,
        budget: &mut Budget,
    ) -> Result<(Tensor, Tensor)> {
        let (features, alignment) = self.features(codes, phones, speaker, true, budget)?;
        Ok((
            features,
            alignment.ok_or_else(|| invalid("Missing semantic phone attention"))?,
        ))
    }

    fn speaker(&self, values: &[f32]) -> Result<Tensor> {
        if values.len() != self.conditioning {
            return Err(invalid("Invalid acoustic speaker vector"));
        }
        Tensor::new(1, self.conditioning, values.to_vec())
    }

    fn features(
        &self,
        codes: &[usize],
        phones: &[usize],
        speaker: &Tensor,
        collect_alignment: bool,
        budget: &mut Budget,
    ) -> Result<(Tensor, Option<Tensor>)> {
        if codes.is_empty()
            || codes.len() > 4096 / self.frames_per_code
            || phones.is_empty()
            || phones.len() > 4096
        {
            return Err(invalid("Invalid semantic acoustic input dimensions"));
        }
        if codes.iter().any(|&i| i >= self.codes.rows())
            || phones.iter().any(|&i| i >= self.phones.rows())
        {
            return Err(invalid("Unknown semantic acoustic input ID"));
        }
        let y = embed(&self.codes, codes, self.frames_per_code, budget)?;
        let y = self.code_projection.run(&y, budget)?;
        let y = self.code_encoder.run(y, budget)?;
        let text = embed(&self.phones, phones, 1, budget)?;
        let text = self.phone_encoder.run(text, budget)?;
        let y = self.content.run(&y, budget)?;
        let text = self.text.run(&text, budget)?;
        let ge = self.speaker_projection.run(speaker, budget)?;
        let mut alignment = if collect_alignment {
            let cells = y.rows() * text.rows();
            budget.spend(cells.saturating_mul(self.cross.heads()), cells)?;
            Some(Tensor::zeros(y.rows(), text.rows())?)
        } else {
            None
        };
        let mut mixed = self.cross.run(&y, &text, budget, alignment.as_mut())?;
        if let Some(a) = &mut alignment {
            for row in a.values_mut().chunks_exact_mut(text.rows()) {
                let total = row.iter().sum::<f32>();
                if !total.is_finite() || total <= 0. {
                    return Err(invalid("Invalid semantic phone attention"));
                }
                for v in row {
                    *v /= total;
                }
            }
        }
        for (i, row) in mixed.values_mut().chunks_exact_mut(ge.cols()).enumerate() {
            for ((v, &r), &s) in row.iter_mut().zip(y.row(i)).zip(ge.values()) {
                *v = (*v + r) + s;
            }
        }
        let mixed = self.mix.run(&mixed, budget)?;
        Ok((self.output_encoder.run(mixed, budget)?, alignment))
    }

    pub(super) fn sample_features(
        &self,
        features: &Tensor,
        speaker: &Tensor,
        epsilon: &Tensor,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        if features.rows() != epsilon.rows() || epsilon.cols() != self.latent {
            return Err(invalid("Invalid semantic acoustic noise dimensions"));
        }
        let stats = self.distribution.run(features, budget)?;
        budget.spend(epsilon.values().len(), epsilon.values().len())?;
        let mut z = Tensor::zeros(epsilon.rows(), self.latent)?;
        for i in 0..z.rows() {
            let (mean, logs) = stats.row(i).split_at(self.latent);
            for (((v, &m), &l), &e) in z
                .row_mut(i)
                .iter_mut()
                .zip(mean)
                .zip(logs)
                .zip(epsilon.row(i))
            {
                *v = m + e * l.exp() * self.noise_scale;
            }
        }
        z.ensure_finite()?;
        for flow in self.flows.iter().rev() {
            flow.reverse(&mut z, speaker, budget)?;
        }
        z.ensure_finite()?;
        Ok(z)
    }
}
