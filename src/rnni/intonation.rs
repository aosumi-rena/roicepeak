mod application;
pub use application::apply_native_contour;

use super::{Linear, Weights};
use crate::{Result, graph::Budget, invalid, phonemes::Token, tensor::Tensor};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

const COLUMNS: [&str; 14] = [
    "language",
    "speaker",
    "symbol",
    "tonecode",
    "previous_tonecode",
    "next_tonecode",
    "previous_symbol",
    "next_symbol",
    "onset",
    "coda",
    "first_in_word",
    "last_in_word",
    "sentence_pos",
    "sentence_length",
];

#[derive(Deserialize)]
struct Header {
    columns: [String; 14],
    vocab: [Vec<String>; 14],
    embedding_dims: [usize; 14],
    hidden: [usize; 2],
    languages: BTreeSet<String>,
    strengths: BTreeMap<String, f32>,
    speaker_register_hz: BTreeMap<String, f32>,
    contour_medians: BTreeMap<String, [f32; 3]>,
}

pub struct IntonationModel {
    embeddings: Vec<(BTreeMap<String, usize>, Tensor)>,
    layers: [Linear; 3],
    strengths: BTreeMap<String, f32>,
    registers: BTreeMap<String, f32>,
    medians: BTreeMap<String, [f32; 3]>,
    size: usize,
}

#[derive(Clone)]
pub struct ContourSite {
    pub phones: Range<usize>,
    pub knots_st: [f32; 3],
}

#[derive(Clone)]
pub struct IntonationPlan {
    pub language: &'static str,
    pub strength: f32,
    pub sites: Vec<ContourSite>,
}

struct Nucleus {
    word: usize,
    phones: Range<usize>,
    symbol: String,
    tone: String,
    code: u32,
    onset: String,
    coda: String,
}

fn rest(symbol: &str) -> bool {
    matches!(
        symbol,
        "sil" | "pau" | "sp" | "br" | "SP" | "AP" | "EP" | "GS"
    )
}

impl IntonationModel {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let (header, mut data) = Weights::open::<Header>(bytes, 2, crate::rnni::MAX_BYTES)?;
        if header.columns != COLUMNS
            || header.hidden != [64, 32]
            || header
                .embedding_dims
                .iter()
                .any(|d| !(1..=1024).contains(d))
            || header.speaker_register_hz.is_empty()
            || header
                .speaker_register_hz
                .values()
                .any(|&hz| !hz.is_finite() || hz <= 0.0)
            || header.languages.is_empty()
            || header.languages.iter().any(|lang| {
                !matches!(lang.as_str(), "en" | "zh" | "yue")
                    || !header.strengths.contains_key(lang)
                    || !header.contour_medians.contains_key(&format!("*/{lang}/*"))
            })
            || header.strengths.iter().any(|(lang, &value)| {
                !(0.0..=1.0).contains(&value)
                    || if lang == "ja" {
                        value != 0.0
                    } else {
                        !header.languages.contains(lang)
                    }
            })
            || header
                .contour_medians
                .values()
                .flatten()
                .any(|v| !v.is_finite())
        {
            return Err(invalid(
                "Invalid intonation model dimensions or calibration",
            ));
        }
        let mut embeddings = Vec::with_capacity(COLUMNS.len());
        for (words, dim) in header.vocab.into_iter().zip(header.embedding_dims) {
            let count = words.len();
            if count > 65_536 {
                return Err(invalid("Intonation vocabulary size limit"));
            }
            let ids: BTreeMap<_, _> = words.into_iter().zip(1..).collect();
            if ids.len() != count {
                return Err(invalid("Duplicate intonation vocabulary entry"));
            }
            embeddings.push((ids, data.tensor(count + 1, dim)?));
        }
        let layers = [
            Linear::read(
                &mut data,
                header.embedding_dims.iter().sum::<usize>() + 3,
                64,
            )?,
            Linear::read(&mut data, 64, 32)?,
            Linear::read(&mut data, 32, 3)?,
        ];
        data.finish()?;
        let size = embeddings
            .iter()
            .map(|(ids, table)| {
                crate::memory::btree(ids, crate::memory::string, |_| 0) + table.estimated_bytes()
            })
            .sum::<usize>()
            + layers
                .iter()
                .map(|l| l.weights.estimated_bytes() + l.bias.estimated_bytes())
                .sum::<usize>()
            + crate::memory::btree(&header.contour_medians, crate::memory::string, |_| 0)
            + crate::memory::btree(&header.strengths, crate::memory::string, |_| 0)
            + crate::memory::btree(&header.speaker_register_hz, crate::memory::string, |_| 0);
        Ok(Self {
            embeddings,
            layers,
            strengths: header.strengths,
            registers: header.speaker_register_hz,
            medians: header.contour_medians,
            size,
        })
    }

    pub fn estimated_bytes(&self) -> usize {
        self.size
    }

    pub fn predict(
        &self,
        tokens: &[Token],
        speaker: &str,
        edited: Option<&[u32]>,
        budget: &mut Budget,
    ) -> Result<Option<IntonationPlan>> {
        let mut languages = tokens
            .iter()
            .filter(|t| {
                t.syllables
                    .iter()
                    .flat_map(|s| &s.phones)
                    .any(|p| !rest(&p.symbol))
            })
            .map(|t| t.language);
        let Some(id) = languages.next() else {
            return Ok(None);
        };
        if languages.any(|v| v != id) {
            return Ok(None);
        }
        let lang = match id {
            1 => "ja",
            2 => "zh",
            3 => "en",
            4 => "yue",
            _ => return Ok(None),
        };
        let (Some(&strength), Some(&register)) =
            (self.strengths.get(lang), self.registers.get(speaker))
        else {
            return Ok(None);
        };
        let count = tokens
            .iter()
            .flat_map(|t| &t.syllables)
            .map(|s| s.phones.len())
            .try_fold(0usize, usize::checked_add);
        let count = count
            .filter(|&n| n <= 100_000)
            .ok_or_else(|| invalid("Intonation phone limit"))?;
        if edited.is_some_and(|codes| codes.len() != count) {
            return Err(invalid("Intonation code count differs from phones"));
        }
        let qualified = |s: &str| format!("{lang}/{s}");
        let mut nuclei = Vec::new();
        let mut first = 0;
        for (word, token) in tokens.iter().enumerate() {
            for syllable in &token.syllables {
                let phones = &syllable.phones;
                for (p, ph) in phones
                    .iter()
                    .enumerate()
                    .filter(|(_, ph)| ph.nucleus && !rest(&ph.symbol))
                {
                    let idx = first + p;
                    let end = phones[p + 1..]
                        .iter()
                        .position(|q| q.nucleus || rest(&q.symbol))
                        .map_or(phones.len(), |after| p + 1 + after);
                    let code = edited.map_or(syllable.code, |values| values[idx]);
                    let onset = p
                        .checked_sub(1)
                        .and_then(|j| phones.get(j))
                        .filter(|q| !rest(&q.symbol))
                        .map(|q| qualified(&q.symbol))
                        .unwrap_or_else(|| "<none>".into());
                    let coda = if end > p + 1 {
                        qualified(&phones[end - 1].symbol)
                    } else {
                        "<none>".into()
                    };
                    nuclei.push(Nucleus {
                        word,
                        phones: idx..first + end,
                        symbol: qualified(&ph.symbol),
                        code,
                        tone: format!("{lang}/{code}"),
                        onset,
                        coda,
                    });
                }
                first += phones.len();
            }
        }
        let work = self
            .layers
            .iter()
            .map(|layer| layer.weights.values().len())
            .sum::<usize>();
        budget.spend(
            work.saturating_mul(nuclei.len()),
            nuclei.len().saturating_mul(3),
        )?;
        let baseline = (12.0 * f64::from(register).log2()) as f32;
        let mut input = Vec::with_capacity(self.layers[0].weights.cols());
        let mut sites = Vec::with_capacity(nuclei.len());
        let length = (nuclei.len() / 4).min(9).to_string();
        for (k, n) in nuclei.iter().enumerate() {
            let prev = k.checked_sub(1).and_then(|p| nuclei.get(p));
            let next = nuclei.get(k + 1);
            let position = (10 * k / nuclei.len().saturating_sub(1).max(1))
                .min(9)
                .to_string();
            let fields = [
                lang,
                speaker,
                &n.symbol,
                &n.tone,
                prev.map_or("<boundary>", |p| p.tone.as_str()),
                next.map_or("<boundary>", |p| p.tone.as_str()),
                prev.map_or("<boundary>", |p| p.symbol.as_str()),
                next.map_or("<boundary>", |p| p.symbol.as_str()),
                &n.onset,
                &n.coda,
                if prev.is_none_or(|p| p.word != n.word) {
                    "1"
                } else {
                    "0"
                },
                if next.is_none_or(|p| p.word != n.word) {
                    "1"
                } else {
                    "0"
                },
                &position,
                &length,
            ];
            let prior = self
                .medians
                .get(&format!("{speaker}/{lang}/{}", n.code))
                .or_else(|| self.medians.get(&format!("*/{lang}/{}", n.code)))
                .or_else(|| self.medians.get(&format!("*/{lang}/*")))
                .ok_or_else(|| invalid("Missing intonation contour prior"))?;
            input.clear();
            for (field, (ids, table)) in fields.iter().zip(&self.embeddings) {
                input.extend_from_slice(table.row(ids.get(*field).copied().unwrap_or(0)));
            }
            input.extend(prior.iter().map(|st| st / 6.0));
            let mut a = [0.0; 64];
            let mut b = [0.0; 32];
            let mut knots_st = [0.0; 3];
            self.layers[0].apply(&input, &mut a);
            silu(&mut a);
            self.layers[1].apply(&a, &mut b);
            silu(&mut b);
            self.layers[2].apply(&b, &mut knots_st);
            for (st, &center) in knots_st.iter_mut().zip(prior) {
                *st = (*st + center) + baseline;
                if !st.is_finite() {
                    return Err(invalid("Nonfinite intonation prediction"));
                }
            }
            sites.push(ContourSite {
                phones: n.phones.clone(),
                knots_st,
            });
        }
        Ok(Some(IntonationPlan {
            language: lang,
            strength,
            sites,
        }))
    }
}

fn silu(values: &mut [f32]) {
    for v in values {
        *v /= 1.0 + (-*v).exp();
    }
}
