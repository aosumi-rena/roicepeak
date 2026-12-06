use super::{BoundarySilence, Edits, Parameters, PreparedQuery, RenderTimings, Synthesizer};
use crate::{
    Result,
    graph::Budget,
    invalid,
    phonemes::{Encoded, NONE, Token, code_name},
    rnni::{AcousticModel, DurationModel},
    stylebook::Style,
    tensor::{MAX_ELEMENTS, Tensor},
};
use std::{sync::Arc, time::Instant};

pub(super) struct Query {
    tokens: Vec<Token>,
    counts: Vec<usize>,
    envelope: Tensor,
}

impl Query {
    pub(super) fn estimated_bytes(&self) -> usize {
        use crate::memory as m;
        m::sum([
            m::nested(&self.tokens, |t| {
                t.text.capacity()
                    + m::nested(&t.syllables, |s| {
                        s.reading.capacity() + m::nested(&s.phones, |p| p.symbol.capacity())
                    })
            }),
            m::values(&self.counts),
            self.envelope.estimated_bytes(),
        ])
    }
}

fn encoded(tokens: &[Token], ids: Tensor, edited: Option<&[u32]>) -> Result<Encoded> {
    let rows = ids.rows();
    let mut references = Vec::with_capacity(rows);
    let mut nucleus = Vec::with_capacity(rows);
    let mut codes = Vec::with_capacity(rows);
    let mut symbols = Vec::with_capacity(rows);
    let mut slot = 0;
    for (t, token) in tokens.iter().enumerate() {
        if !(1..=4).contains(&token.language) || token.syllables.len() > 100_000 {
            return Err(invalid("Invalid neural token language or syllable count"));
        }
        for (s, syllable) in token.syllables.iter().enumerate() {
            for (p, phone) in syllable.phones.iter().enumerate() {
                let i = references.len();
                let code = if phone.nucleus { syllable.code } else { NONE };
                for value in [code, edited.map_or(code, |codes| codes[i])] {
                    code_name(value)?;
                    if value != NONE && (token.language == 4) != (0x5001..=0x5006).contains(&value)
                    {
                        return Err(invalid("Syllable tone does not match the token language"));
                    }
                }
                if phone.symbol.len() > 4096 {
                    return Err(invalid("Phoneme input budget"));
                }
                references.push([t, s, p, slot, i]);
                nucleus.push(phone.nucleus);
                codes.push(code);
                symbols.push(phone.symbol.clone());
            }
            slot += 1;
        }
    }
    if rows < 2 || references.len() != rows {
        return Err(invalid("Neural query phone dimensions differ"));
    }
    Ok(Encoded {
        linguistic: ids,
        references,
        nucleus,
        codes,
        symbols,
    })
}

impl Synthesizer {
    pub(super) fn prepare_envelope_query(
        &self,
        tokens: &[Token],
        language: &str,
        speaker: &str,
        duration: &DurationModel,
        acoustic: &AcousticModel,
        mut style: Style,
        edits: &Edits,
        budget: &mut Budget,
        started: Option<Instant>,
    ) -> Result<PreparedQuery> {
        if tokens.len() > 4096 {
            return Err(invalid("Too many neural tokens"));
        }
        let edited = edits.accent_codes.as_deref();
        let frames = duration
            .predict(tokens, speaker, edited, budget)?
            .ok_or_else(|| invalid("Unsupported RNNI duration language"))?;
        let mut counts: Vec<_> = frames.iter().map(|v| v.round() as usize).collect();
        let raw_query_durations = counts.iter().map(|&v| v as f32 * 0.005).collect();
        let ids = acoustic.categorical_ids(tokens, language, speaker, &counts, edited, budget)?;
        let x = encoded(tokens, ids, edited)?;
        if edits.boundary_silence == BoundarySilence::NativeEditorDefault {
            counts[0] = (super::EDITOR_LEADING_SECONDS / 0.005).round() as usize;
        }
        let encoding_elapsed = started.map_or(std::time::Duration::ZERO, |s| s.elapsed());
        if counts
            .iter()
            .try_fold(0usize, |sum, n| sum.checked_add(*n))
            .is_none_or(|n| n > MAX_ELEMENTS / crate::vocoder::HOP)
        {
            return Err(invalid("RNNI waveform exceeds the sample budget"));
        }
        let envelope = acoustic
            .predict(tokens, speaker, &counts, edited, 0.0, None, budget)?
            .ok_or_else(|| invalid("Unsupported RNNI acoustic language or speaker"))?;
        let register = acoustic
            .speaker_register(speaker)
            .ok_or_else(|| invalid("Unknown RNNI speaker"))?;
        let mut start = 0;
        let mut predictions = Vec::with_capacity(frames.len() * 3);
        for (i, &count) in counts.iter().enumerate() {
            let end = start + count;
            let mut pitch = 0.0;
            let mut voiced = 0;
            for frame in start..end {
                let hz = envelope.row(frame)[0];
                if hz > 0.0 {
                    pitch += (f64::from(hz) / f64::from(register)).log2();
                    voiced += 1;
                }
            }
            let relative = if voiced == 0 {
                0.0
            } else {
                pitch / f64::from(voiced)
            };
            let coordinate = (0.5 - relative).clamp(0.0, 1.0) as f32;
            let code = edited.map_or(x.codes[i], |codes| codes[i]);
            predictions.extend([code as f32, coordinate, frames[i]]);
            start = end;
        }
        style.intonation = 0.0;
        let n = frames.len();
        Ok(PreparedQuery {
            identity: Arc::clone(&self.identity),
            encoded: x,
            language: Tensor::zeros(0, 1)?,
            prosody: Tensor::new(n, 3, predictions)?,
            style,
            contour: None,
            envelope: Some(Query {
                tokens: tokens.to_vec(),
                counts,
                envelope,
            }),
            semantic: None,
            raw_query_durations,
            prediction_mask: edits.predict.as_ref().map(|_| vec![false; n]),
            source_prediction: edits.predict.clone(),
            source_accent_codes: edits.accent_codes.clone(),
            timings: started.map(|s| RenderTimings {
                encoding: encoding_elapsed,
                prosody: s.elapsed().saturating_sub(encoding_elapsed),
                total: s.elapsed(),
                ..Default::default()
            }),
        })
    }

    pub(super) fn predict_envelope(
        &self,
        prepared: &PreparedQuery,
        query: &Query,
        controls: &Tensor,
        params: &Parameters,
        edits: &Edits,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        let counts: Vec<_> = controls
            .values()
            .chunks_exact(3)
            .map(|row| row[2] as usize)
            .collect();
        let mut envelope = if counts == query.counts {
            budget.spend(0, query.envelope.values().len())?;
            query.envelope.clone()
        } else {
            let voice = self
                .neural
                .as_ref()
                .ok_or_else(|| invalid("Missing RNNI voice"))?;
            let model = voice
                .acoustic
                .as_ref()
                .ok_or_else(|| invalid("Missing RNNI acoustic model"))?;
            model
                .predict(
                    &query.tokens,
                    &voice.speaker,
                    &counts,
                    edits.accent_codes.as_deref(),
                    0.0,
                    None,
                    budget,
                )?
                .ok_or_else(|| invalid("Voice does not support the selected acoustic language"))?
        };
        if let Some(cents) = self.phone_pitch_offsets(prepared, params, edits)? {
            let mut start = 0;
            for (&count, cents) in counts.iter().zip(cents) {
                if cents != 0.0 {
                    let factor = (f64::from(cents) / 1200.0).clamp(-8.0, 8.0).exp2();
                    for frame in start..start + count {
                        let hz = &mut envelope.row_mut(frame)[0];
                        if *hz > 0.0 {
                            *hz = (f64::from(*hz) * factor).clamp(40.0, 1000.0) as f32;
                        }
                    }
                }
                start += count;
            }
        }
        Ok(envelope)
    }

    pub(super) fn phone_pitch_offsets(
        &self,
        prepared: &PreparedQuery,
        params: &Parameters,
        edits: &Edits,
    ) -> Result<Option<Vec<f32>>> {
        let global_cents = match edits.scalar_layers {
            Some(layers) => 1200.0 * layers.resolve_with_policy(edits.value_policy)?.pitch_offset,
            None => params.pitch,
        };
        let local = if edits.pitch.is_empty() && edits.intonation_delta.is_empty() {
            None
        } else {
            let mut local_edits = edits.clone();
            if let Some(layers) = &mut local_edits.scalar_layers {
                layers.project.pitch = 0.0;
                layers.narrator.pitch = 0.0;
                layers.block.pitch = 0.0;
            }
            let flat = Parameters {
                pitch: 0.0,
                ..params.clone()
            };
            let adjusted = self
                .prepared_controls_impl(prepared, &flat, &local_edits)?
                .values;
            self.neutral_pitch_controls(prepared, &flat, &local_edits, &adjusted)?
                .map(|neutral| (neutral, adjusted))
        };
        if global_cents == 0.0 && local.is_none() {
            return Ok(None);
        }
        let mut offsets = Vec::with_capacity(prepared.encoded.references.len());
        for group in prepared.encoded.references.chunk_by(|a, b| a[3] == b[3]) {
            let adjustment = local.as_ref().and_then(|(neutral, adjusted)| {
                group
                    .iter()
                    .map(|r| r[4])
                    .find(|&i| prepared.encoded.nucleus[i])
                    .map(|i| 1200.0 * (neutral.row(i)[0] - adjusted.row(i)[0]))
            });
            let cents = global_cents + adjustment.unwrap_or(0.0);
            offsets.extend(std::iter::repeat_n(cents, group.len()));
        }
        Ok(Some(offsets))
    }
}
