use super::{Linear, Weights};
use crate::{Result, graph::Budget, invalid, phonemes::Token, tensor::Tensor};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Header {
    vocab: [Vec<String>; 16],
    embedding_dims: [usize; 16],
    hidden: [usize; 2],
    language_medians: BTreeMap<String, f32>,
    phone_medians: BTreeMap<String, f32>,
    languages: BTreeSet<String>,
}

struct Embedding {
    ids: BTreeMap<String, usize>,
    table: Tensor,
}

pub struct DurationModel {
    embeddings: Vec<Embedding>,
    layers: [Linear; 3],
    language_medians: BTreeMap<String, f32>,
    phone_medians: BTreeMap<String, f32>,
    languages: BTreeSet<String>,
    size: usize,
}

impl DurationModel {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let (header, mut data) = Weights::open::<Header>(bytes, 1, crate::rnni::MAX_BYTES)?;
        let enabled = &header.languages;
        if enabled.is_empty()
            || enabled.iter().any(|l| {
                !matches!(l.as_str(), "en" | "zh" | "yue")
                    || !header.language_medians.contains_key(l)
            })
            || header
                .language_medians
                .values()
                .chain(header.phone_medians.values())
                .any(|&m| !m.is_finite() || m < 0.0)
            || header
                .embedding_dims
                .iter()
                .chain(&header.hidden)
                .any(|&d| d == 0 || d > 1024)
        {
            return Err(invalid("Invalid duration model dimensions or calibration"));
        }
        let mut embeddings = Vec::with_capacity(header.vocab.len());
        for (names, dim) in header.vocab.into_iter().zip(header.embedding_dims) {
            let count = names.len();
            if count > 65536 {
                return Err(invalid("Duration vocabulary size limit"));
            }
            let ids: BTreeMap<_, _> = names.into_iter().zip(1..).collect();
            if ids.len() != count {
                return Err(invalid("Duplicate duration vocabulary entry"));
            }
            embeddings.push(Embedding {
                ids,
                table: data.tensor(count + 1, dim)?,
            });
        }
        let [a, b] = header.hidden;
        let layers = [
            Linear::read(
                &mut data,
                1 + header.embedding_dims.iter().sum::<usize>(),
                a,
            )?,
            Linear::read(&mut data, a, b)?,
            Linear::read(&mut data, b, 1)?,
        ];
        data.finish()?;
        let size = embeddings
            .iter()
            .map(|e| {
                e.table.estimated_bytes()
                    + crate::memory::btree(&e.ids, crate::memory::string, |_| 0)
            })
            .sum::<usize>()
            + layers
                .iter()
                .map(|l| l.weights.estimated_bytes() + l.bias.estimated_bytes())
                .sum::<usize>()
            + crate::memory::btree(&header.phone_medians, crate::memory::string, |_| 0)
            + crate::memory::btree(&header.language_medians, crate::memory::string, |_| 0);
        Ok(Self {
            embeddings,
            layers,
            language_medians: header.language_medians,
            phone_medians: header.phone_medians,
            languages: header.languages,
            size,
        })
    }

    pub fn estimated_bytes(&self) -> usize {
        self.size
    }

    pub(crate) fn supports(&self, language: &str, speaker: &str) -> bool {
        self.languages.contains(language) && self.embeddings[1].ids.contains_key(speaker)
    }

    pub fn predict(
        &self,
        tokens: &[Token],
        speaker: &str,
        edited: Option<&[u32]>,
        budget: &mut Budget,
    ) -> Result<Option<Vec<f32>>> {
        let Some(lang) = super::speech_language(tokens) else {
            return Ok(None);
        };
        if !self.languages.contains(lang) {
            return Ok(None);
        }
        let mut context = Vec::new();
        for (word, token) in tokens.iter().enumerate() {
            for (s, syllable) in token.syllables.iter().enumerate() {
                for (p, phone) in syllable.phones.iter().enumerate() {
                    if context.len() >= 100_000 {
                        return Err(invalid("Duration phone limit"));
                    }
                    context.push((
                        word,
                        s,
                        p,
                        phone,
                        if phone.nucleus {
                            syllable.code
                        } else {
                            crate::phonemes::NONE
                        },
                    ));
                }
            }
        }
        let count = context.len();
        if edited.is_some_and(|codes| codes.len() != count) {
            return Err(invalid("Duration code count differs from phones"));
        }
        let mut frames = Vec::with_capacity(count);
        let work = self
            .layers
            .iter()
            .map(|l| l.weights.values().len())
            .sum::<usize>();
        budget.spend(work.saturating_mul(count), count)?;
        let phones: Vec<_> = context
            .iter()
            .map(|r| format!("{lang}/{}", r.3.symbol))
            .collect();
        let mut input = Vec::with_capacity(self.layers[0].weights.cols());
        let mut hidden_a = vec![0.0; self.layers[0].weights.rows()];
        let mut hidden_b = vec![0.0; self.layers[1].weights.rows()];
        let yes = |v: bool| if v { "1" } else { "0" };
        for (i, r) in context.iter().enumerate() {
            let prev = i.checked_sub(1).map(|j| &context[j]);
            let next = context.get(i + 1);
            let neighbor = |n: isize| {
                i.checked_add_signed(n)
                    .and_then(|j| phones.get(j))
                    .map_or("<boundary>", String::as_str)
            };
            let code = edited.map_or(r.4, |codes| codes[i]).to_string();
            let ordinal = r.2.min(5).to_string();
            let position = (10 * i / (count.saturating_sub(1)).max(1))
                .min(9)
                .to_string();
            let length = (count / 8).min(9).to_string();
            let fields = [
                lang,
                speaker,
                &phones[i],
                neighbor(-1),
                neighbor(1),
                &code,
                yes(r.3.nucleus),
                yes(prev.is_none_or(|p| p.0 != r.0)),
                yes(next.is_none_or(|n| n.0 != r.0)),
                yes(prev.is_none_or(|p| (p.0, p.1) != (r.0, r.1))),
                yes(next.is_none_or(|n| (n.0, n.1) != (r.0, r.1))),
                &ordinal,
                &position,
                &length,
                neighbor(-2),
                neighbor(2),
            ];
            input.clear();
            for (field, embedding) in fields.iter().zip(&self.embeddings) {
                let id = embedding.ids.get(*field).copied().unwrap_or(0);
                input.extend_from_slice(embedding.table.row(id));
            }
            let median = self
                .phone_medians
                .get(&phones[i])
                .unwrap_or(&self.language_medians[lang])
                .ln_1p();
            input.push(median / 4.0);
            self.layers[0].apply(&input, &mut hidden_a);
            silu(&mut hidden_a);
            self.layers[1].apply(&hidden_a, &mut hidden_b);
            silu(&mut hidden_b);
            let mut output = [0.0];
            self.layers[2].apply(&hidden_b, &mut output);
            if !output[0].is_finite() {
                return Err(invalid("Nonfinite duration prediction"));
            }
            frames.push((median + output[0]).clamp(0.0, 5.7).exp_m1());
        }
        Ok(Some(frames))
    }
}

fn silu(values: &mut [f32]) {
    for x in values {
        *x /= 1.0 + (-*x).exp();
    }
}
