mod features;

use super::{Linear, Weights};
use crate::{
    Result,
    graph::Budget,
    invalid,
    phonemes::Token,
    tensor::{Tensor, checked_elements},
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Header {
    columns: [String; 18],
    numeric: [String; 13],
    vocab: [Vec<String>; 18],
    embedding_dims: [usize; 18],
    hidden: Vec<usize>,
    output_mean: Vec<f32>,
    output_std: Vec<f32>,
    speaker_register_hz: BTreeMap<String, f32>,
    languages: BTreeSet<String>,
    frame_ms: u32,
    analysis_rate: u32,
    voiced_threshold: f32,
    fft_size: usize,
    mel_count: usize,
    ap_count: usize,
}

pub struct AcousticModel {
    embeddings: Vec<(BTreeMap<String, usize>, Tensor)>,
    layers: Vec<Linear>,
    mean: Vec<f32>,
    scale: Vec<f32>,
    registers: BTreeMap<String, f32>,
    languages: BTreeSet<String>,
    size: usize,
}

impl AcousticModel {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let (h, mut data) = Weights::open::<Header>(bytes, 3, crate::rnni::MAX_BYTES)?;
        if h.columns != features::COLUMNS
            || h.numeric != features::NUMERIC
            || (
                h.analysis_rate,
                h.frame_ms,
                h.fft_size,
                h.mel_count,
                h.ap_count,
            ) != (48_000, 5, 2048, 64, 5)
            || h.voiced_threshold != 0.5
            || h.output_mean.len() != 69
            || h.output_std.len() != 69
            || h.output_mean.iter().any(|v| !v.is_finite())
            || h.output_std.iter().any(|&v| !v.is_finite() || v <= 0.0)
            || h.hidden.is_empty()
            || h.hidden.len() > 8
            || h.hidden
                .iter()
                .chain(&h.embedding_dims)
                .any(|d| !(1..=1024).contains(d))
            || h.languages.is_empty()
            || h.languages.iter().any(|l| {
                !matches!(l.as_str(), "ja" | "zh" | "en" | "yue") || !h.vocab[0].contains(l)
            })
            || h.speaker_register_hz.is_empty()
            || h.speaker_register_hz
                .values()
                .any(|&hz| !hz.is_finite() || hz <= 0.0)
        {
            return Err(invalid(
                "Invalid frame acoustic model calibration or dimensions",
            ));
        }
        let mut embeddings = Vec::with_capacity(h.vocab.len());
        for (names, dim) in h.vocab.into_iter().zip(h.embedding_dims) {
            let n = names.len();
            if n > 65536 {
                return Err(invalid("Acoustic vocabulary size limit"));
            }
            let ids: BTreeMap<_, _> = names.into_iter().zip(1..).collect();
            if ids.len() != n {
                return Err(invalid("Duplicate acoustic vocabulary entry"));
            }
            embeddings.push((ids, data.tensor(n + 1, dim)?));
        }
        if h.speaker_register_hz
            .keys()
            .any(|speaker| !embeddings[1].0.contains_key(speaker))
        {
            return Err(invalid(
                "Acoustic speaker register is missing its embedding",
            ));
        }
        let mut width = h.embedding_dims.iter().sum::<usize>() + features::NUMERIC.len();
        let mut layers = Vec::with_capacity(h.hidden.len() + 1);
        for next in h.hidden.into_iter().chain([71]) {
            layers.push(Linear::read(&mut data, width, next)?);
            width = next;
        }
        data.finish()?;
        let size = embeddings
            .iter()
            .map(|(ids, t)| {
                crate::memory::btree(ids, crate::memory::string, |_| 0) + t.estimated_bytes()
            })
            .sum::<usize>()
            + layers
                .iter()
                .map(|l| l.weights.estimated_bytes() + l.bias.estimated_bytes())
                .sum::<usize>()
            + crate::memory::btree(&h.speaker_register_hz, crate::memory::string, |_| 0)
            + crate::memory::values(&h.output_mean)
            + crate::memory::values(&h.output_std)
            + h.languages
                .iter()
                .map(|l| size_of::<String>() + l.capacity())
                .sum::<usize>();
        Ok(Self {
            embeddings,
            layers,
            mean: h.output_mean,
            scale: h.output_std,
            registers: h.speaker_register_hz,
            languages: h.languages,
            size,
        })
    }

    pub fn estimated_bytes(&self) -> usize {
        self.size
    }

    pub fn supports(&self, language: &str, speaker: &str) -> bool {
        self.languages.contains(language) && self.registers.contains_key(speaker)
    }

    pub(crate) fn speaker_register(&self, speaker: &str) -> Option<f32> {
        self.registers.get(speaker).copied()
    }

    pub(crate) fn categorical_ids(
        &self,
        tokens: &[Token],
        language: &str,
        speaker: &str,
        counts: &[usize],
        edited: Option<&[u32]>,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        let phones = features::phones(tokens, language, counts, edited)?;
        let width = features::COLUMNS.len();
        let elements = checked_elements(phones.len(), width)?;
        budget.spend(0, elements)?;
        let mut values = Vec::with_capacity(elements);
        for i in 0..phones.len() {
            let fields = features::categorical(&phones, i, language, speaker);
            values.extend(
                self.embeddings
                    .iter()
                    .zip(fields)
                    .map(|((ids, _), field)| ids.get(&field).copied().unwrap_or(0) as f32),
            );
        }
        Tensor::new(phones.len(), width, values)
    }

    pub fn predict(
        &self,
        tokens: &[Token],
        speaker: &str,
        phone_frames: &[usize],
        edited_codes: Option<&[u32]>,
        pitch_cents: f32,
        frame_cents: Option<&[f32]>,
        budget: &mut Budget,
    ) -> Result<Option<Tensor>> {
        let Some(lang) = features::language(tokens) else {
            return Ok(None);
        };
        if !self.supports(lang, speaker) {
            return Ok(None);
        }
        self.predict_reference(
            tokens,
            speaker,
            phone_frames,
            edited_codes,
            pitch_cents,
            frame_cents,
            budget,
        )
    }

    pub fn predict_reference(
        &self,
        tokens: &[Token],
        speaker: &str,
        phone_frames: &[usize],
        edited_codes: Option<&[u32]>,
        pitch_cents: f32,
        frame_cents: Option<&[f32]>,
        budget: &mut Budget,
    ) -> Result<Option<Tensor>> {
        let Some(lang) = features::language(tokens) else {
            return Ok(None);
        };
        let Some(&register) = self.registers.get(speaker) else {
            return Ok(None);
        };
        if !self.embeddings[0].0.contains_key(lang) {
            return Ok(None);
        }
        let total = phone_frames
            .iter()
            .copied()
            .try_fold(0usize, usize::checked_add)
            .filter(|&n| n > 0)
            .ok_or_else(|| invalid("Invalid acoustic frame count"))?;
        let values = checked_elements(total, 70)?;
        if !pitch_cents.is_finite()
            || frame_cents.is_some_and(|c| c.len() != total || c.iter().any(|v| !v.is_finite()))
        {
            return Err(invalid("Invalid acoustic pitch controls"));
        }
        let phones = features::phones(tokens, lang, phone_frames, edited_codes)?;
        let first = &self.layers[0];
        let fixed = first.weights.cols() - features::NUMERIC.len();
        let per_frame = first.weights.rows() * features::NUMERIC.len()
            + self.layers[1..]
                .iter()
                .map(|l| l.weights.values().len())
                .sum::<usize>();
        let active = phone_frames.iter().filter(|&&f| f > 0).count();
        let work = per_frame.saturating_mul(total).saturating_add(
            first
                .weights
                .rows()
                .saturating_mul(fixed)
                .saturating_mul(active),
        );
        budget.spend(work, values)?;
        let mut output = Vec::with_capacity(values);
        let mut embedding = Vec::with_capacity(fixed);
        let mut prefix = vec![0.0; first.weights.rows()];
        let mut buffers: Vec<_> = self
            .layers
            .iter()
            .map(|l| vec![0.0; l.weights.rows()])
            .collect();
        let mut start = 0;
        for (i, &count) in phone_frames.iter().enumerate() {
            if count == 0 {
                continue;
            }
            let fields = features::categorical(&phones, i, lang, speaker);
            embedding.clear();
            for ((ids, table), field) in self.embeddings.iter().zip(&fields) {
                embedding.extend_from_slice(table.row(ids.get(field).copied().unwrap_or(0)));
            }
            for (j, v) in prefix.iter_mut().enumerate() {
                *v = first.weights.row(j)[..fixed]
                    .iter()
                    .zip(&embedding)
                    .fold(first.bias.values()[j], |acc, (&w, &x)| acc + w * x);
            }
            let phase = features::FrameFeatures::new(&phones, phone_frames, i, start, total);
            for j in 0..count {
                let numeric = phase.at(j);
                for (k, value) in buffers[0].iter_mut().enumerate() {
                    let x = first.weights.row(k)[fixed..]
                        .iter()
                        .zip(numeric)
                        .fold(prefix[k], |acc, (&w, x)| acc + w * x);
                    *value = silu(x);
                }
                for (j, layer) in self.layers.iter().enumerate().skip(1) {
                    let (before, after) = buffers.split_at_mut(j);
                    layer.apply(&before[j - 1], &mut after[0]);
                    if j + 1 < self.layers.len() {
                        for value in &mut after[0] {
                            *value = silu(*value);
                        }
                    }
                }
                let raw = &buffers[self.layers.len() - 1];
                if raw.iter().any(|v| !v.is_finite()) {
                    return Err(invalid("Nonfinite frame acoustic prediction"));
                }
                let cents =
                    f64::from(pitch_cents) + f64::from(frame_cents.map_or(0.0, |c| c[start + j]));
                let hz = if 1.0 / (1.0 + (-raw[69].clamp(-80.0, 80.0)).exp()) >= 0.5 {
                    let native =
                        (register * (raw[70] / 2.0).clamp(-8.0, 8.0).exp2()).clamp(40.0, 1000.0);
                    if cents == 0.0 {
                        native
                    } else {
                        (f64::from(native) * (cents / 1200.0).clamp(-8.0, 8.0).exp2())
                            .clamp(40.0, 1000.0) as f32
                    }
                } else {
                    0.0
                };
                output.push(hz);
                for (k, &r) in raw[..69].iter().enumerate() {
                    let v = r * self.scale[k] + self.mean[k];
                    output.push(if k < 64 {
                        v.clamp(-27.631021, 8.0)
                    } else {
                        v.clamp(-80.0, 0.0)
                    });
                }
            }
            start += count;
        }
        Tensor::new(total, 70, output).map(Some)
    }
}

fn silu(x: f32) -> f32 {
    x / (1.0 + (-x.clamp(-80.0, 80.0)).exp())
}
