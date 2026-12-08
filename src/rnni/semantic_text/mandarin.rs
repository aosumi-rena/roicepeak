use super::SemanticLexicon;
use crate::{
    Result, invalid,
    japanese::Analysis,
    rnni::{Linear, Weights},
    speech_frontend::Language,
    tensor::Tensor,
};
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    vocabulary: Vec<String>,
    readings: Vec<String>,
    polyphones: HashMap<char, Vec<usize>>,
    bos: usize,
    eos: usize,
    unknown: usize,
    embedding: usize,
    hidden: usize,
    projection: usize,
}

struct Direction {
    input: Linear,
    recurrent: Linear,
}

impl Direction {
    fn run(
        &self,
        embeddings: &Tensor,
        ids: impl Iterator<Item = (usize, usize)>,
        states: &mut Tensor,
        offset: usize,
    ) {
        let width = states.cols() / 2;
        let mut hidden = vec![0.0; width];
        let mut cell = vec![0.0; width];
        let mut gates = vec![0.0; width * 4];
        let mut recurrent = vec![0.0; width * 4];
        let sigmoid = |x: f32| 1.0 / (1.0 + (-x).exp());
        for (index, id) in ids {
            self.input.apply(embeddings.row(id), &mut gates);
            self.recurrent.apply(&hidden, &mut recurrent);
            for (gate, r) in gates.iter_mut().zip(&recurrent) {
                *gate += r;
            }
            for i in 0..width {
                cell[i] = sigmoid(gates[i + width]) * cell[i]
                    + sigmoid(gates[i]) * gates[i + 2 * width].tanh();
                hidden[i] = sigmoid(gates[i + 3 * width]) * cell[i].tanh();
            }
            let start = index * states.cols() + offset;
            states.values_mut()[start..start + width].copy_from_slice(&hidden);
        }
    }
}

pub(super) struct ReadingModel {
    characters: HashMap<char, usize>,
    header: Header,
    embeddings: Tensor,
    forward: Direction,
    backward: Direction,
    projection: Linear,
    output: Linear,
}

impl ReadingModel {
    pub(super) fn parse(bytes: &[u8], lexicon: &SemanticLexicon) -> Result<Self> {
        let (mut h, mut data) = Weights::open::<Header>(bytes, 8, crate::rnni::MAX_BYTES)?;
        let n = h.vocabulary.len();
        if [h.bos, h.eos, h.unknown].iter().any(|&id| id >= n)
            || [h.embedding, h.hidden, h.projection]
                .iter()
                .any(|&w| !(1..=256).contains(&w))
            || h.readings.is_empty()
            || h.readings.len() > 4096
        {
            return Err(invalid("Invalid Mandarin reading model dimensions"));
        }
        let mut characters = HashMap::with_capacity(n);
        for (i, name) in h.vocabulary.iter().enumerate() {
            let mut chars = name.chars();
            if let Some(ch) = chars.next()
                && chars.next().is_none()
                && characters.insert(ch, i).is_some()
            {
                return Err(invalid("Duplicate Mandarin model character"));
            }
        }
        let supported: Vec<_> = h
            .readings
            .iter()
            .map(|s| {
                Language::Mandarin.edit_reading(s).is_ok_and(|v| {
                    v.len() == 1
                        && lexicon
                            .han(&mut Vec::new(), Language::Mandarin, &v[0], None, None)
                            .is_ok()
                })
            })
            .collect();
        for (ch, ids) in &mut h.polyphones {
            if !characters.contains_key(ch) || ids.iter().any(|&id| id >= supported.len()) {
                return Err(invalid("Invalid Mandarin model reading inventory"));
            }
            ids.retain(|&id| supported[id]);
        }
        let embeddings = data.tensor(n, h.embedding)?;
        let mut direction = || -> Result<Direction> {
            Ok(Direction {
                input: Linear::read(&mut data, h.embedding, h.hidden * 4)?,
                recurrent: Linear::read(&mut data, h.hidden, h.hidden * 4)?,
            })
        };
        let forward = direction()?;
        let backward = direction()?;
        let projection = Linear::read(&mut data, h.hidden * 2, h.projection)?;
        let output = Linear::read(&mut data, h.projection, h.readings.len())?;
        data.finish()?;
        Ok(Self {
            characters,
            header: h,
            embeddings,
            forward,
            backward,
            projection,
            output,
        })
    }

    pub(super) fn apply(
        &self,
        analysis: &mut Analysis,
        keep: &impl Fn(usize) -> bool,
    ) -> Result<()> {
        let Some(text) = analysis.input_text.as_deref() else {
            return Ok(());
        };
        if analysis.input_ranges.len() != analysis.tokens.len()
            || analysis.predict.len() != analysis.tokens.len()
        {
            return Err(invalid("Mandarin analysis has inconsistent token metadata"));
        }
        let mut sites = HashMap::new();
        for (i, (token, range)) in analysis
            .tokens
            .iter()
            .zip(&analysis.input_ranges)
            .enumerate()
        {
            let (Some(range), [syllable]) = (range, token.syllables.as_slice()) else {
                continue;
            };
            let mut chars = token.text.chars();
            if token.language == Language::Mandarin.token_id()
                && let Some(ch) = chars.next()
                && chars.next().is_none()
                && let Some(allowed) = self.header.polyphones.get(&ch)
                && !allowed.is_empty()
                && text.get(range.clone()) == Some(&token.text)
                && !keep(i)
            {
                sites.insert(range.start, (allowed, &syllable.reading));
            }
        }
        if sites.is_empty() {
            return Ok(());
        }
        let mut ids = vec![self.header.bos];
        ids.extend(text.chars().map(|ch| {
            self.characters
                .get(&ch)
                .copied()
                .unwrap_or(self.header.unknown)
        }));
        ids.push(self.header.eos);
        let mut states = Tensor::zeros(ids.len(), self.header.hidden * 2)?;
        let rows = ids.iter().copied().enumerate();
        self.forward
            .run(&self.embeddings, rows.clone(), &mut states, 0);
        self.backward.run(
            &self.embeddings,
            rows.rev(),
            &mut states,
            self.header.hidden,
        );
        let mut projected = vec![0.0; self.header.projection];
        let mut logits = vec![0.0; self.header.readings.len()];
        let mut replacements = HashMap::new();
        for (i, (byte, _)) in text.char_indices().enumerate() {
            let Some((allowed, original)) = sites.get(&byte) else {
                continue;
            };
            self.projection.apply(states.row(i + 1), &mut projected);
            for value in &mut projected {
                *value = value.max(0.0);
            }
            self.output.apply(&projected, &mut logits);
            let mut best = 0;
            for j in 1..logits.len() {
                if logits[j] > logits[best] {
                    best = j;
                }
            }
            let reading = self.header.readings[best].as_str();
            if allowed.contains(&best) && reading != original.as_str() {
                replacements.insert(byte, reading);
            }
        }
        if !replacements.is_empty() {
            *analysis = Language::mandarin_with_readings(text, &replacements)?;
        }
        Ok(())
    }
}
