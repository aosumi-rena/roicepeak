use super::{Weights, product};
use crate::{
    Result,
    graph::Budget,
    invalid,
    tensor::{Tensor, checked_elements},
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Deserialize)]
struct Header {
    vocab: Vec<String>,
    width: usize,
    hidden: usize,
    layers: usize,
    heads: usize,
    positions: usize,
    epsilon: f32,
}

pub struct ContextEncoder {
    bytes: Vec<u8>,
    start: usize,
    vocab: BTreeMap<String, usize>,
    width: usize,
    hidden: usize,
    heads: usize,
    positions: usize,
    layers: usize,
    eps: f32,
    last: Mutex<Option<Arc<Encoding>>>,
}

struct Encoding {
    ids: Vec<usize>,
    features: Tensor,
    multiply_adds: usize,
    output_elements: usize,
}

impl ContextEncoder {
    pub const MAX_BYTES: usize = 768 * 1024 * 1024;
    pub fn parse(bytes: Vec<u8>) -> Result<Self> {
        let (h, payload) = Weights::open::<Header>(&bytes, 7, Self::MAX_BYTES)?;
        if !(1..=65536).contains(&h.vocab.len())
            || !(1..=2048).contains(&h.width)
            || !(1..=8192).contains(&h.hidden)
            || !(1..=64).contains(&h.layers)
            || !(2..=4096).contains(&h.positions)
            || h.heads == 0
            || h.width % h.heads != 0
            || !h.epsilon.is_finite()
            || h.epsilon <= 0.0
            || h.epsilon > 1.0
        {
            return Err(invalid("Invalid text encoder dimensions"));
        }
        let d = h.width as u64;
        let layer = 4 * d * d + 2 * d * h.hidden as u64 + 9 * d + h.hidden as u64;
        let elements =
            (h.vocab.len() as u64 + h.positions as u64 + 3) * d + h.layers as u64 * layer;
        if payload.0.remaining().len() as u64 != 2 * elements {
            return Err(invalid("Text encoder weight size mismatch"));
        }
        let start = bytes.len() - payload.0.remaining().len();
        let count = h.vocab.len();
        let vocab: BTreeMap<_, _> = h
            .vocab
            .into_iter()
            .enumerate()
            .map(|(i, w)| (w, i))
            .collect();
        if vocab.len() != count
            || ["[CLS]", "[SEP]", "[UNK]"]
                .into_iter()
                .any(|key| !vocab.contains_key(key))
        {
            return Err(invalid("Invalid text encoder vocabulary"));
        }
        Ok(Self {
            bytes,
            start,
            vocab,
            width: h.width,
            hidden: h.hidden,
            heads: h.heads,
            positions: h.positions,
            layers: h.layers,
            eps: h.epsilon,
            last: Mutex::default(),
        })
    }

    pub fn phone_features(
        &self,
        text: &str,
        repetitions: &[usize],
        budget: &mut Budget,
    ) -> Result<Tensor> {
        let chars: Vec<_> = text.chars().collect();
        if chars.len() != repetitions.len()
            || chars.is_empty()
            || repetitions.iter().all(|&count| count == 0)
        {
            return Err(invalid(
                "Invalid character alignment for contextual encoding",
            ));
        }
        let phone_count = repetitions
            .iter()
            .try_fold(0usize, |a, b| a.checked_add(*b))
            .ok_or_else(|| invalid("Text encoder phone count overflow"))?;
        checked_elements(phone_count, self.width)?;
        let pieces = self
            .pieces(&chars)?
            .ok_or_else(|| invalid("Text exceeds the contextual encoder's sequence length"))?;
        let mut ids = Vec::with_capacity(pieces.len() + 2);
        ids.push(self.vocab["[CLS]"]);
        ids.extend(pieces.iter().map(|&(id, _)| id));
        ids.push(self.vocab["[SEP]"]);
        let encoded = self.encoding(ids, budget)?;
        let mut y = Tensor::zeros(phone_count, self.width)?;
        let mut rows = y.values_mut().chunks_exact_mut(self.width);
        let mut start = 0;
        for (i, &(_, end)) in pieces.iter().enumerate() {
            let count = repetitions[start..end].iter().sum::<usize>();
            for row in rows.by_ref().take(count) {
                row.copy_from_slice(encoded.features.row(i + 1));
            }
            start = end;
        }
        Ok(y)
    }

    fn encoding(&self, ids: Vec<usize>, budget: &mut Budget) -> Result<Arc<Encoding>> {
        if let Some(hit) = self
            .last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|item| item.ids == ids)
            .cloned()
        {
            budget.spend(hit.multiply_adds, hit.output_elements)?;
            return Ok(hit);
        }
        let (macs, elements) = (budget.multiply_adds, budget.output_elements);
        let features = self.encode(&ids, budget)?;
        let entry = Arc::new(Encoding {
            ids,
            features,
            multiply_adds: macs - budget.multiply_adds,
            output_elements: elements - budget.output_elements,
        });
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&entry));
        Ok(entry)
    }

    pub(super) fn cached_bytes(&self) -> usize {
        self.last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, |entry| {
                std::mem::size_of::<Encoding>()
                    + crate::memory::values(&entry.ids)
                    + entry.features.estimated_bytes()
            })
    }

    pub(super) fn supports_length(&self, text: &str, characters: usize) -> Result<bool> {
        if characters <= self.positions - 2 {
            return Ok(true);
        }
        Ok(self.pieces(&text.chars().collect::<Vec<_>>())?.is_some())
    }

    fn pieces(&self, chars: &[char]) -> Result<Option<Vec<(usize, usize)>>> {
        if chars
            .iter()
            .any(|c| c.is_whitespace() || c.is_control() || c.is_ascii_alphanumeric())
        {
            return Err(invalid(
                "Expected normalized Mandarin characters and punctuation",
            ));
        }
        let separate = |c: char| {
            c.is_ascii_punctuation()
                || c == '…'
                || matches!(c as u32,
                0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff |
                0x20000..=0x2a6df | 0x2a700..=0x2b73f | 0x2b740..=0x2b81f |
                0x2b920..=0x2ceaf | 0x2f800..=0x2fa1f)
        };
        let mut out = Vec::new();
        let mut start = 0;
        while start < chars.len() {
            let mut end = start + 1;
            if !separate(chars[start]) {
                while end < chars.len() && !separate(chars[end]) {
                    end += 1;
                }
            }
            let previous = out.len();
            let mut pos = start;
            if end - start <= 100 {
                while pos < end {
                    let found = (pos + 1..=end).rev().find_map(|to| {
                        let mut word = if pos == start {
                            String::new()
                        } else {
                            String::from("##")
                        };
                        word.extend(&chars[pos..to]);
                        self.vocab.get(&word).map(|&id| (id, to))
                    });
                    let Some(piece) = found else { break };
                    out.push(piece);
                    pos = piece.1;
                }
            }
            if pos < end {
                out.truncate(previous);
                out.push((self.vocab["[UNK]"], end));
            }
            if out.len() + 2 > self.positions {
                return Ok(None);
            }
            start = end;
        }
        Ok(Some(out))
    }

    fn encode(&self, ids: &[usize], budget: &mut Budget) -> Result<Tensor> {
        let width = self.width;
        let seq = ids.len();
        let raw = &self.bytes[self.start..];
        let mut payload = librnni::Weights::new(raw);
        let words = payload.tensor(&[self.vocab.len(), width], librnni::DType::F16)?;
        let positions = payload.tensor(&[self.positions, width], librnni::DType::F16)?;
        let mut weights = Weights(payload);
        let segment = weights.half_tensor(1, width)?;
        let mut x = Tensor::zeros(seq, width)?;
        let row = |data: &[u8], i: usize, j: usize| {
            let p = 2 * (i * width + j);
            half::f16::from_le_bytes([data[p], data[p + 1]]).to_f32()
        };
        for (i, &word) in ids.iter().enumerate() {
            for (j, v) in x.row_mut(i).iter_mut().enumerate() {
                *v = (row(words, word, j) + segment.values()[j]) + row(positions, i, j);
            }
        }
        norm(&mut weights, &mut x, None, self.eps)?;
        for _ in 0..self.layers {
            let qkv = dense(&mut weights, &x, 3 * width, budget)?;
            let a = attention(&qkv, self.heads, budget)?;
            let mixed = dense(&mut weights, &a, width, budget)?;
            norm(&mut weights, &mut x, Some(&mixed), self.eps)?;
            let mut hidden = dense(&mut weights, &x, self.hidden, budget)?;
            for v in hidden.values_mut() {
                *v = 0.5 * *v * (1.0 + libm::erff(*v * std::f32::consts::FRAC_1_SQRT_2));
            }
            let projected = dense(&mut weights, &hidden, width, budget)?;
            norm(&mut weights, &mut x, Some(&projected), self.eps)?;
        }
        weights.finish()?;
        x.ensure_finite()?;
        Ok(x)
    }
}

fn dense(w: &mut Weights<'_>, x: &Tensor, outputs: usize, budget: &mut Budget) -> Result<Tensor> {
    let inputs = x.cols();
    budget.spend(
        x.rows().saturating_mul(inputs).saturating_mul(outputs),
        x.rows() * outputs + inputs * outputs,
    )?;
    let matrix = w.half_tensor(outputs, inputs)?;
    let bias = w.half_tensor(1, outputs)?;
    let mut out = Tensor::zeros(x.rows(), outputs)?;
    product::rows(
        x.values(),
        matrix.values(),
        inputs,
        outputs,
        out.values_mut(),
    )?;
    for row in out.values_mut().chunks_exact_mut(outputs) {
        for (y, b) in row.iter_mut().zip(bias.values()) {
            *y += *b;
        }
    }
    Ok(out)
}

fn norm(w: &mut Weights<'_>, x: &mut Tensor, residual: Option<&Tensor>, eps: f32) -> Result<()> {
    let width = x.cols();
    let weight = w.half_tensor(1, width)?;
    let bias = w.half_tensor(1, width)?;
    if let Some(r) = residual {
        for (a, b) in x.values_mut().iter_mut().zip(r.values()) {
            *a += b;
        }
    }
    for row in x.values_mut().chunks_exact_mut(width) {
        let mean = row.iter().sum::<f32>() / width as f32;
        let variance = row.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / width as f32;
        let scale = (variance + eps).sqrt().recip();
        for ((v, a), b) in row.iter_mut().zip(weight.values()).zip(bias.values()) {
            *v = (*v - mean) * scale * a + b;
        }
    }
    Ok(())
}

fn attention(qkv: &Tensor, heads: usize, budget: &mut Budget) -> Result<Tensor> {
    let rows = qkv.rows();
    let width = qkv.cols() / 3;
    let channels = width / heads;
    budget.spend(
        2usize
            .saturating_mul(rows)
            .saturating_mul(rows)
            .saturating_mul(width),
        rows * width + rows,
    )?;
    let mut out = Tensor::zeros(rows, width)?;
    let mut weights = vec![0.0; rows];
    let scale = (channels as f32).sqrt().recip();
    for i in 0..rows {
        for h in 0..heads {
            let start = h * channels;
            let q = &qkv.row(i)[start..start + channels];
            for (t, w) in weights.iter_mut().enumerate() {
                let k = &qkv.row(t)[start + width..start + width + channels];
                *w = q.iter().zip(k).map(|(x, y)| x * y).sum::<f32>() * scale;
            }
            let max = weights.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            for w in &mut weights {
                *w = (*w - max).exp();
            }
            let norm = weights.iter().sum::<f32>().recip();
            let y = &mut out.row_mut(i)[start..start + channels];
            for (t, &w) in weights.iter().enumerate() {
                let v = &qkv.row(t)[start + 2 * width..start + 2 * width + channels];
                for (a, b) in y.iter_mut().zip(v) {
                    *a += (w * norm) * b;
                }
            }
        }
    }
    Ok(out)
}
