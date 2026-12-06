mod block;
mod draws;
#[allow(unsafe_code)]
mod projection;
mod sample;
pub(super) use draws::acoustic_noise;
pub use sample::{SemanticSample, SemanticSampling};

use super::Weights;
use crate::{
    Result,
    graph::Budget,
    invalid,
    tensor::{Tensor, checked_elements},
};
use block::{Block, Cache};
use projection::Projection;
use serde::Deserialize;

#[derive(Deserialize)]
struct Header {
    width: usize,
    heads: usize,
    hidden: usize,
    layers: usize,
    phones: usize,
    codes: usize,
    text_features: usize,
    eps: f32,
    sampling: Option<SamplingProfile>,
}

#[derive(Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
enum SamplingProfile {
    ExponentialRace {
        top_k: usize,
        top_p: f32,
        temperature: f32,
        repetition_penalty: f32,
    },
}

impl Weights<'_> {
    pub(super) fn half_tensor(&mut self, rows: usize, cols: usize) -> Result<Tensor> {
        let size = checked_elements(rows, cols)? * 2;
        let (bytes, rest) = self
            .0
            .split_at_checked(size)
            .ok_or_else(|| invalid("Incomplete semantic model weights"))?;
        self.0 = rest;
        let values = bytes
            .chunks_exact(2)
            .map(|pair| half::f16::from_le_bytes([pair[0], pair[1]]).to_f32())
            .collect();
        Tensor::new(rows, cols, values)
    }
}

pub struct SemanticModel {
    phones: Tensor,
    codes: Tensor,
    scales: [f32; 2],
    frequencies: Vec<f32>,
    text_features: usize,
    context: Projection,
    blocks: Vec<Block>,
    output: Projection,
    sampling: Option<SamplingProfile>,
}

impl SemanticModel {
    pub const MAX_BYTES: usize = 384 * 1024 * 1024;

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let (h, mut w) = Weights::open_limited::<Header>(bytes, 4, Self::MAX_BYTES)?;
        if !(2..=2048).contains(&h.width)
            || h.width % 2 != 0
            || h.heads == 0
            || h.width % h.heads != 0
            || !(1..=8192).contains(&h.hidden)
            || !(1..=64).contains(&h.layers)
            || !(1..=65536).contains(&h.phones)
            || !(2..=65536).contains(&h.codes)
            || !(1..=4096).contains(&h.text_features)
            || !(0.0..=1.0).contains(&h.eps)
            || h.eps == 0.0
        {
            return Err(invalid("Invalid semantic model dimensions"));
        }
        if let Some(SamplingProfile::ExponentialRace {
            top_k,
            top_p,
            temperature,
            repetition_penalty,
        }) = &h.sampling
            && (!(1..=h.codes).contains(top_k)
                || !(0.0..=1.0).contains(top_p)
                || !temperature.is_finite()
                || *temperature <= 0.0
                || !repetition_penalty.is_finite()
                || *repetition_penalty <= 0.0)
        {
            return Err(invalid("Invalid semantic model sampling parameters"));
        }
        let phones = w.half_tensor(h.phones, h.width)?;
        let codes = w.half_tensor(h.codes, h.width)?;
        let scales = [
            w.half_tensor(1, 1)?.values()[0],
            w.half_tensor(1, 1)?.values()[0],
        ];
        let frequencies = (0..h.width)
            .step_by(2)
            .map(|i| (i as f32 * (-10000f32.ln() / h.width as f32)).exp())
            .collect();
        let context = w.projection(h.text_features, h.width, true)?;
        let blocks = (0..h.layers)
            .map(|_| Block::read(&mut w, &h))
            .collect::<Result<_>>()?;
        let output = w.projection(h.width, h.codes, false)?;
        w.finish()?;
        Ok(Self {
            phones,
            codes,
            scales,
            frequencies,
            text_features: h.text_features,
            context,
            blocks,
            output,
            sampling: h.sampling,
        })
    }

    pub(super) fn speech_sampling(&self, phones: usize, seed: u32) -> SemanticSampling {
        let (top_k, top_p, temperature, repetition_penalty) = match self.sampling {
            Some(SamplingProfile::ExponentialRace {
                top_k,
                top_p,
                temperature,
                repetition_penalty,
            }) => (top_k, top_p, temperature, repetition_penalty),
            None => (5, 1.0, 1.0, 1.35),
        };
        SemanticSampling {
            top_k,
            top_p,
            temperature,
            repetition_penalty,
            min_codes: 11,
            max_codes: phones.saturating_mul(6).saturating_add(28).clamp(100, 1500),
            seed: u64::from(seed),
        }
    }

    pub(super) fn context_limit(&self) -> usize {
        4096.min(crate::tensor::MAX_ELEMENTS / self.phones.cols() / self.blocks.len())
    }

    fn limit(&self, length: usize) -> Result<()> {
        if length == 0 || length > self.context_limit() {
            return Err(invalid("Semantic context length exceeds model limit"));
        }
        Ok(())
    }

    fn position(&self, row: &mut [f32], index: usize, scale: f32) {
        for (pair, &frequency) in row.chunks_exact_mut(2).zip(&self.frequencies) {
            let (sin, cos) = (index as f32 * frequency).sin_cos();
            pair[0] += scale * sin;
            pair[1] += scale * cos;
        }
    }

    fn code_row(&self, row: &mut [f32], token: usize, index: usize) -> Result<()> {
        if token >= self.eos() {
            return Err(invalid("Unknown speech code"));
        }
        row.copy_from_slice(self.codes.row(token));
        self.position(row, index, self.scales[1]);
        Ok(())
    }

    pub fn eos(&self) -> usize {
        self.codes.rows() - 1
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        crate::memory::sum([
            self.phones.estimated_bytes(),
            self.codes.estimated_bytes(),
            crate::memory::values(&self.frequencies),
            self.context.estimated_bytes(),
            crate::memory::nested(&self.blocks, Block::estimated_bytes),
            self.output.estimated_bytes(),
        ])
    }
    pub(super) fn text_width(&self) -> usize {
        self.text_features
    }
    pub(super) fn phone_count(&self) -> usize {
        self.phones.rows()
    }

    pub fn start(
        &self,
        phones: &[usize],
        features: Option<&Tensor>,
        prompt: &[usize],
        budget: &mut Budget,
    ) -> Result<SemanticState<'_>> {
        let length = phones
            .len()
            .checked_add(prompt.len())
            .ok_or_else(|| invalid("Semantic context overflow"))?;
        self.limit(length)?;
        if phones.is_empty()
            || phones.iter().any(|&p| p >= self.phones.rows())
            || features.is_some_and(|f| (f.rows(), f.cols()) != (phones.len(), self.text_features))
        {
            return Err(invalid("Invalid semantic text input"));
        }
        let context = if let Some(f) = features {
            self.context.run(f, budget)?
        } else {
            self.context
                .run(&Tensor::zeros(1, self.text_features)?, budget)?
        };
        let width = self.phones.cols();
        let mut x = Tensor::zeros(length, width)?;
        for (i, &token) in phones.iter().enumerate() {
            let row = x.row_mut(i);
            row.copy_from_slice(self.phones.row(token));
            for (v, c) in row
                .iter_mut()
                .zip(context.row(if context.rows() == 1 { 0 } else { i }))
            {
                *v += c;
            }
            self.position(row, i, self.scales[0]);
        }
        for (i, &token) in prompt.iter().enumerate() {
            self.code_row(x.row_mut(phones.len() + i), token, i)?;
        }
        let mut caches = Vec::with_capacity(self.blocks.len());
        for block in &self.blocks {
            let mut cache = Cache::default();
            x = block.run(x, &mut cache, phones.len(), budget)?;
            caches.push(cache);
        }
        let last = Tensor::new(1, width, x.row(length - 1).to_vec())?;
        let logits = self.output.run(&last, budget)?;
        Ok(SemanticState {
            model: self,
            caches,
            phones: phones.len(),
            prompt: prompt.len(),
            history: prompt.to_vec(),
            logits,
        })
    }
}

pub struct SemanticState<'a> {
    model: &'a SemanticModel,
    caches: Vec<Cache>,
    phones: usize,
    prompt: usize,
    history: Vec<usize>,
    logits: Tensor,
}

impl SemanticState<'_> {
    pub fn logits(&self) -> &[f32] {
        self.logits.values()
    }

    pub fn advance(&mut self, token: usize, budget: &mut Budget) -> Result<()> {
        let previous = self.phones + self.history.len();
        self.model.limit(previous + 1)?;
        let width = self.model.phones.cols();
        let mut x = Tensor::zeros(1, width)?;
        self.model
            .code_row(x.row_mut(0), token, self.history.len())?;
        let next = (|| {
            for (block, cache) in self.model.blocks.iter().zip(&mut self.caches) {
                x = block.run(x, cache, 0, budget)?;
            }
            self.model.output.run(&x, budget)
        })();
        match next {
            Ok(logits) => {
                self.logits = logits;
                self.history.push(token);
                Ok(())
            }
            Err(err) => {
                for cache in &mut self.caches {
                    cache.truncate(previous * width);
                }
                Err(err)
            }
        }
    }
}
