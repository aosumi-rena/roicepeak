use super::{Controls, Edits, Parameters, PreparedQuery, RenderTimings, Synthesizer};
use crate::{
    Result,
    graph::Budget,
    invalid,
    phonemes::{Encoded, NONE, Token, validate_code},
    rnni::{SemanticText, SemanticUtterance, SemanticVoice},
    speech_frontend::Language,
    stylebook::Style,
    tensor::{MAX_ELEMENTS, Tensor, checked_elements},
};
use std::{borrow::Cow, sync::Arc, time::Instant};

#[path = "synthesis_wsola.rs"]
mod wsola;

pub(super) struct Query {
    parts: Vec<SemanticUtterance>,
    natural_wave: Vec<f32>,
    pub(super) natural_hz: Vec<f32>,
    pitch_deviation: f64,
    pub(super) counts: Vec<usize>,
    pauses: Vec<bool>,
    ticks: usize,
    selected_language: Option<Language>,
    lexical_fallback: Option<Vec<Vec<bool>>>,
}

pub(super) fn language(
    tokens: &[Token],
    selected: Option<Language>,
    available: &[Language],
) -> Result<Language> {
    let mut base = selected;
    let mut has_speech = false;
    for token in tokens {
        if !token
            .syllables
            .iter()
            .flat_map(|s| &s.phones)
            .any(|phone| !matches!(phone.symbol.as_str(), "sil" | "pau"))
        {
            continue;
        }
        has_speech = true;
        let language = Language::from_token_id(token.language)
            .ok_or_else(|| invalid("Unknown semantic token language"))?;
        if language != Language::English {
            if base.is_some_and(|existing| existing != language) {
                return Err(invalid("Incompatible languages in semantic utterance"));
            }
            base = Some(language);
        }
    }
    let language = base.unwrap_or(Language::English);
    if !has_speech || !available.contains(&language) {
        return Err(invalid("Unavailable semantic voice language"));
    }
    Ok(language)
}

fn alignment(
    attention: &Tensor,
    ticks: usize,
    sites: &[(usize, usize)],
    nucleus: &[bool],
    hz: &[f32],
    budget: &mut Budget,
) -> Result<Vec<usize>> {
    let phones = attention.cols();
    let frames = attention.rows();
    if frames == 0
        || phones == 0
        || sites.len() != phones
        || nucleus.len() != phones
        || frames.checked_mul(ticks) != Some(hz.len())
        || hz.len() < phones
    {
        return Err(invalid(
            "Semantic attention has insufficient frames for monotone alignment",
        ));
    }
    let subdivision = if frames < phones { ticks } else { 1 };
    let steps = frames * subdivision;
    let size = checked_elements(steps, phones)?;
    budget.spend(size + attention.values().len(), size)?;
    let mut log_mean = vec![0.0f64; phones];
    for row in attention.values().chunks_exact(phones) {
        for (mass, &value) in log_mean.iter_mut().zip(row) {
            *mass += f64::from(value);
        }
    }
    for mass in &mut log_mean {
        *mass = if *mass > 0.0 {
            (*mass / frames as f64).ln()
        } else {
            0.0
        };
    }
    let mut advances = vec![false; size];
    let mut scores = vec![f64::NEG_INFINITY; phones];
    scores[0] = 0.0;
    for t in 0..steps {
        let row = attention.row(t / subdivision);
        let low = phones.saturating_sub(steps - t);
        let high = t.min(phones - 1);
        for j in (low..=high).rev() {
            let advance = t != 0 && j != 0 && scores[j - 1] > scores[j];
            if advance {
                scores[j] = scores[j - 1];
                advances[t * phones + j] = true;
            }
            scores[j] += f64::from(row[j].max(1.0e-12)).ln() - log_mean[j];
        }
        if low != 0 {
            scores[low - 1] = f64::NEG_INFINITY;
        }
    }
    let mut counts = vec![0; phones];
    let mut j = phones - 1;
    for t in (0..steps).rev() {
        counts[j] += ticks / subdivision;
        if advances[t * phones + j] {
            j -= 1;
        }
    }
    if j != 0 || counts.contains(&0) {
        return Err(invalid(
            "Semantic attention yielded an incomplete alignment",
        ));
    }
    if subdivision == 1 && ticks > 1 {
        budget.spend(hz.len() + phones * 4, 0)?;
        let mut start = 0;
        let mut previous = 0;
        for i in 1..phones {
            let edge = start + counts[i - 1];
            let mut refined = edge;
            if sites[i - 1] == sites[i] {
                let frame = edge / ticks;
                let difference = |frame| {
                    let row = attention.row(frame);
                    (f64::from(row[i].max(1.0e-12)).ln() - log_mean[i])
                        - (f64::from(row[i - 1].max(1.0e-12)).ln() - log_mean[i - 1])
                };
                let left = difference(frame - 1);
                let right = difference(frame);
                let low = edge - (counts[i - 1] - 1) / 2;
                let high = edge + (counts[i] - 1) / 2;
                if left < 0.0 && right > 0.0 {
                    let offset = ticks as f64 * (-left / (right - left) - 0.5);
                    refined = ((edge as f64 + offset).round() as usize).clamp(low, high);
                }
                if nucleus[i - 1] != nucleus[i] {
                    let first = low.max(refined.saturating_sub(2 * ticks)).max(2);
                    let last = high.min(refined + 2 * ticks).min(hz.len() - 2);
                    let matches = |t: usize| (hz[t] > 0.0) == nucleus[i];
                    let mut transitions = (first..=last).filter(|&t| {
                        !matches(t - 2) && !matches(t - 1) && matches(t) && matches(t + 1)
                    });
                    if let Some(t) = transitions.next()
                        && transitions.next().is_none()
                    {
                        refined = t;
                    }
                }
            }
            counts[i - 1] = refined - previous;
            previous = refined;
            start = edge;
        }
        counts[phones - 1] = hz.len() - previous;
    }
    Ok(counts)
}

fn encode(
    voice: &SemanticVoice,
    language: Language,
    tokens: &[Token],
    text: &SemanticText,
) -> Result<(Encoded, Vec<bool>)> {
    let rows = text.phones.len() + 2;
    if rows < 3 || text.phones.len() != text.sites.len() || tokens.len() < 3 {
        return Err(invalid("Invalid semantic text sites"));
    }
    let mut x = Encoded {
        linguistic: Tensor::new(
            rows,
            1,
            std::iter::once(-1.0)
                .chain(text.phones.iter().map(|&id| id as f32))
                .chain([-1.0])
                .collect(),
        )?,
        symbols: vec!["sil".to_owned()],
        codes: vec![NONE],
        references: vec![[0; 5]],
        nucleus: vec![false],
    };
    let mut pauses = vec![true];
    let mut first = 0;
    let mut slot = 1;
    for (t, token) in tokens.iter().enumerate().skip(1).take(tokens.len() - 2) {
        for (s, syllable) in token.syllables.iter().enumerate() {
            let count = text.sites[first..]
                .iter()
                .take_while(|&&site| site == (t, s))
                .count();
            let source = &syllable.phones;
            let pause = source.len() == 1 && source[0].symbol == "pau";
            let english_token = token.language == Language::English.token_id();
            let direct = (english_token || language.regional()) && !pause;
            let run_start = t == 1 || tokens[t - 1].language != token.language;
            let prefix =
                usize::from(english_token && run_start && s == 0 && count == source.len() + 1);
            if (pause && count != 1 + prefix)
                || (direct && count != source.len() + prefix)
                || (!pause
                    && !direct
                    && count != 2
                    && !(language == Language::Mandarin && count == 4))
                || count == 0
            {
                return Err(invalid(
                    "Semantic phone sites differ from the selected reading",
                ));
            }
            let center = source.iter().position(|p| p.nucleus);
            for k in 0..count {
                let index = first + k;
                let name = voice
                    .symbol(text.phones[index])
                    .ok_or_else(|| invalid("Missing semantic phone symbol"))?;
                let (source_phone, nucleus) = if k < prefix {
                    (None, false)
                } else if pause {
                    (Some(0), false)
                } else if direct {
                    let i = k.checked_sub(prefix);
                    (i, i.is_some_and(|i| source[i].nucleus))
                } else if k == 1 {
                    (center, true)
                } else if k == 0 {
                    (center.filter(|&n| n > 0).map(|_| 0), false)
                } else if k == 3 && source.last().is_some_and(|p| p.symbol == "r\\`") {
                    (Some(source.len() - 1), false)
                } else {
                    (None, false)
                };
                x.references
                    .push([t, s, source_phone.unwrap_or(source.len()), slot, index + 1]);
                x.symbols.push(name.to_owned());
                x.nucleus.push(nucleus);
                x.codes.push(if nucleus { syllable.code } else { NONE });
                pauses.push(pause && k >= prefix);
            }
            first += count;
            slot += 1;
        }
    }
    if first != text.phones.len() {
        return Err(invalid("Unmatched semantic phone site"));
    }
    x.references.push([tokens.len() - 1, 0, 0, slot, rows - 1]);
    x.symbols.push("sil".to_owned());
    x.nucleus.push(false);
    x.codes.push(NONE);
    pauses.push(true);
    Ok((x, pauses))
}

impl Synthesizer {
    pub(super) fn prepare_semantic(
        &self,
        voice: &SemanticVoice,
        language: Language,
        tokens: &[Token],
        style: Style,
        edits: &Edits,
        budget: &mut Budget,
        started: Option<Instant>,
    ) -> Result<PreparedQuery> {
        let mut source = Cow::Borrowed(tokens);
        let mut mask = edits.semantic_lexical_fallback.clone();
        if mask.as_ref().is_some_and(|m| {
            m.len() != tokens.len()
                || m.iter()
                    .zip(tokens)
                    .any(|(row, t)| row.len() != t.syllables.len())
        }) {
            return Err(invalid(
                "Semantic reading provenance dimensions differ from the source tokens",
            ));
        }
        let mut text = voice.text_with_lexical_fallback(language, tokens, mask.as_deref())?;
        let (mut x, pauses) = encode(voice, language, tokens, &text)?;
        if let Some(codes) = &edits.accent_codes {
            if codes.len() != x.codes.len() {
                return Err(invalid(
                    "Semantic accent count differs from the target phone sequence",
                ));
            }
            for (i, &code) in codes.iter().enumerate() {
                if code != x.codes[i] {
                    validate_code(code)?;
                    if !x.nucleus[i] {
                        return Err(invalid(
                            "Semantic tone or stress requires a syllable nucleus",
                        ));
                    }
                    let [t, s, ..] = x.references[i];
                    source.to_mut()[t].syllables[s].code = code;
                    if let Some(mask) = &mut mask {
                        mask[t][s] = false;
                    }
                }
            }
            if matches!(source, Cow::Owned(_)) {
                text = voice.text_with_lexical_fallback(language, &source, mask.as_deref())?;
                let updated = encode(voice, language, &source, &text)?.0;
                if updated.references != x.references {
                    return Err(invalid("Accent edit changed the semantic phone alignment"));
                }
                x = updated;
            }
        }
        let sample_rate = voice.sample_rate() as usize;
        let stride = voice
            .samples_per_frame()
            .checked_mul(200)
            .ok_or_else(|| invalid("Semantic frame period overflow"))?;
        if sample_rate == 0 || stride == 0 || stride % sample_rate != 0 {
            return Err(invalid(
                "Semantic model frame period does not align with the editor's 5-ms grid",
            ));
        }
        let ticks = stride / sample_rate;
        let parts = voice.prepare_parts(language, text, 0, &style.embedding, budget)?;
        let mut natural_wave = Vec::new();
        let mut natural_hz = Vec::new();
        let mut counts = Vec::new();
        for part in &parts {
            if part.attention.rows() != part.latent.rows()
                || part.attention.cols() != part.phones.len()
            {
                return Err(invalid(
                    "Semantic decoder and text attention dimensions differ",
                ));
            }
            let pcm = voice
                .wave_conditioned(&part.latent, &part.conditioning, budget)?
                .into_column()?;
            if part.latent.rows().checked_mul(voice.samples_per_frame()) != Some(pcm.rows())
                || natural_wave.len().saturating_add(pcm.rows()) > MAX_ELEMENTS
            {
                return Err(invalid("Invalid semantic waveform length"));
            }
            let hz = crate::rnni::pitch::measured_f0(pcm.values(), voice.sample_rate(), budget)?;
            let first = 1 + counts.len();
            let end = first + part.phones.len();
            let nucleus = x
                .nucleus
                .get(first..end)
                .ok_or_else(|| invalid("Invalid semantic phone alignment"))?;
            counts.extend(alignment(
                &part.attention,
                ticks,
                &part.sites,
                nucleus,
                &hz,
                budget,
            )?);
            if natural_wave.is_empty() {
                natural_wave = pcm.into_values();
                natural_hz = hz;
            } else {
                natural_wave.extend(pcm.into_values());
                natural_hz.extend(hz);
            }
        }
        let raw_query_durations = std::iter::once(0.0)
            .chain(counts.iter().map(|&n| n as f32 * 0.005))
            .chain([0.0])
            .collect::<Vec<_>>();
        let n = x.references.len();
        let mean_log_hz = |samples: &[f32]| {
            let (sum, n) = samples
                .iter()
                .filter(|&&f| f > 0.0)
                .fold((0.0f64, 0usize), |(sum, n), &f| {
                    (sum + f64::from(f).log2(), n + 1)
                });
            (n > 0).then(|| sum / n as f64)
        };
        let register = mean_log_hz(&natural_hz);
        let pitch_deviation = register.map_or(0.0, |mean| {
            let (squared, count) = natural_hz
                .iter()
                .filter(|&&hz| hz > 0.0)
                .fold((0.0f64, 0usize), |(sum, n), &hz| {
                    (sum + (f64::from(hz).log2() - mean).powi(2), n + 1)
                });
            (squared / count as f64).sqrt()
        });
        let mut start = 0;
        let mut predictions = Vec::with_capacity(3 * n);
        for (&code, count) in x
            .codes
            .iter()
            .zip(std::iter::once(0).chain(counts.iter().copied()).chain([0]))
        {
            let end = start + count;
            let coordinate = mean_log_hz(&natural_hz[start..end])
                .zip(register)
                .map_or(0.5, |(hz, base)| (0.5 + base - hz).clamp(0.0, 1.0) as f32);
            predictions.extend([code as f32, coordinate, count as f32]);
            start = end;
        }
        let prosody = Tensor::new(n, 3, predictions)?;
        Ok(PreparedQuery {
            identity: Arc::clone(&self.identity),
            encoded: x,
            language: Tensor::zeros(0, 1)?,
            style,
            prosody,
            contour: None,
            envelope: None,
            semantic: Some(Query {
                parts,
                natural_wave,
                natural_hz,
                pitch_deviation,
                counts,
                pauses,
                ticks,
                selected_language: edits.semantic_language,
                lexical_fallback: edits.semantic_lexical_fallback.clone(),
            }),
            raw_query_durations,
            prediction_mask: edits.predict.as_ref().map(|_| vec![false; n]),
            source_prediction: edits.predict.clone(),
            source_accent_codes: edits.accent_codes.clone(),
            timings: started.map(|s| RenderTimings {
                prosody: s.elapsed(),
                total: s.elapsed(),
                ..Default::default()
            }),
        })
    }
}

impl Query {
    pub(super) fn stages(
        &self,
        stages: &mut std::collections::BTreeMap<&'static str, Tensor>,
    ) -> Result<()> {
        if let [part] = self.parts.as_slice() {
            stages.insert("attention", part.attention.clone());
            stages.insert("latent", part.latent.clone());
        } else {
            let frames = self.parts.iter().map(|part| part.latent.rows()).sum();
            let width = self.parts[0].latent.cols();
            checked_elements(frames, width)?;
            let elements = self
                .parts
                .iter()
                .map(|part| part.attention.values().len())
                .sum();
            checked_elements(elements, 1)?;
            let shapes = self
                .parts
                .iter()
                .flat_map(|part| [part.attention.rows() as f32, part.attention.cols() as f32])
                .collect();
            stages.insert(
                "attention_blocks",
                Tensor::new(self.parts.len(), 2, shapes)?,
            );
            let values = self
                .parts
                .iter()
                .flat_map(|part| part.attention.values().iter().copied())
                .collect();
            stages.insert("attention_values", Tensor::new(elements, 1, values)?);
            let latent = self
                .parts
                .iter()
                .flat_map(|part| part.latent.values().iter().copied())
                .collect();
            stages.insert("latent", Tensor::new(frames, width, latent)?);
        }
        let codes: Vec<_> = self
            .parts
            .iter()
            .flat_map(|part| part.codes.iter().map(|&c| c as f32))
            .collect();
        stages.insert("semantic_codes", Tensor::new(codes.len(), 1, codes)?);
        stages.insert(
            "query_f0",
            Tensor::new(self.natural_hz.len(), 1, self.natural_hz.clone())?,
        );
        Ok(())
    }

    pub(super) fn matches(&self, edits: &Edits) -> bool {
        self.selected_language == edits.semantic_language
            && self.lexical_fallback == edits.semantic_lexical_fallback
    }
    pub(super) fn estimated_bytes(&self) -> usize {
        use crate::memory as m;
        m::sum([
            m::nested(&self.parts, |part| {
                m::sum([
                    part.latent.estimated_bytes(),
                    part.conditioning.estimated_bytes(),
                    part.attention.estimated_bytes(),
                    m::values(&part.phones),
                    m::values(&part.codes),
                    m::values(&part.sites),
                ])
            }),
            m::values(&self.natural_wave),
            m::values(&self.natural_hz),
            m::values(&self.counts),
            m::values(&self.pauses),
            m::optional(&self.lexical_fallback, |rows| m::nested(rows, m::values)),
        ])
    }

    fn scale_timing(&self, values: &mut Tensor, edits: &Edits, speed: f64, pause: f64) {
        for (rest, factor) in [(false, speed), (true, pause)] {
            if factor == 1.0 {
                continue;
            }
            let phones = self.counts.iter().enumerate().filter(|(i, _)| {
                let row = i + 1;
                self.pauses[row] == rest
                    && !edits.authored_duration.contains_key(&row)
                    && !edits.duration.contains_key(&row)
            });
            let count = phones.clone().count();
            let original = phones.clone().map(|(_, &n)| n).sum::<usize>();
            let minimum = usize::from(!rest && factor > 0.0);
            let total = ((original as f64 * factor).round() as usize).max(minimum * count);
            let mut source = 0;
            let mut written = 0;
            for (ordinal, (i, &frames)) in phones.enumerate() {
                source += frames;
                let desired = (source as f64 * factor).round() as usize;
                let remaining = count - ordinal - 1;
                let end = desired.clamp(written + minimum, total - minimum * remaining);
                values.row_mut(i + 1)[2] = (end - written) as f32;
                written = end;
            }
        }
    }

    pub(super) fn controls(
        &self,
        prepared: &PreparedQuery,
        params: &Parameters,
        edits: &Edits,
    ) -> Result<Controls> {
        let layers = edits
            .scalar_layers
            .map(|l| l.resolve_with_policy(edits.value_policy))
            .transpose()?;
        let speed = layers.map_or(100.0 / f64::from(params.speed), |l| l.speed_duration_factor);
        let pause = layers.map_or(f64::from(params.pause) / 100.0, |l| l.pause_duration_factor);
        let durations = prepared
            .raw_query_durations
            .iter()
            .zip(&self.pauses)
            .map(|(&seconds, &p)| (f64::from(seconds) * if p { pause } else { speed }) as f32)
            .collect::<Vec<_>>();
        let mut timing = edits.clone();
        if let Some(layers) = &mut timing.scalar_layers {
            for layer in [&mut layers.project, &mut layers.block, &mut layers.narrator] {
                layer.speed = 1.0;
                layer.pause = 1.0;
            }
        }
        let mut controls = super::prepare_controls(
            &prepared.encoded,
            &prepared.prosody,
            &prepared.style,
            &durations,
            0.005,
            &Parameters {
                speed: 100.0,
                pause: 100.0,
                ..params.clone()
            },
            &timing,
            Some(self.pitch_deviation),
        )?;
        self.scale_timing(&mut controls.values, edits, speed, pause);
        let mut tick = controls.values.row(0)[2] as u64;
        for phone in &mut controls.phone_timing {
            phone.start = tick as f64 / 200.0;
            tick += controls.values.row(phone.index)[2] as u64;
            phone.duration = tick as f64 / 200.0 - phone.start;
        }
        Ok(controls)
    }

    pub(super) fn render(
        &self,
        voice: &SemanticVoice,
        controls: &Tensor,
        cents: Option<&[f32]>,
        encoded: &Encoded,
        curve: &std::collections::BTreeMap<usize, crate::syllable_pitch::Knots>,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        if controls.rows() != self.counts.len() + 2 || controls.cols() != 3 {
            return Err(invalid(
                "Semantic timing differs from the prepared phone sequence",
            ));
        }
        let counts: Vec<_> = controls
            .values()
            .chunks_exact(3)
            .map(|r| r[2] as usize)
            .collect();
        let total = counts
            .iter()
            .try_fold(0usize, |sum, &n| sum.checked_add(n))
            .and_then(|n| n.checked_mul(240))
            .filter(|&n| n <= MAX_ELEMENTS)
            .ok_or_else(|| invalid("Semantic waveform exceeds the output limit"))?;
        let body = &counts[1..counts.len() - 1];
        let body_ticks: usize = body.iter().sum();
        let rows = body_ticks.div_ceil(self.ticks);
        let natural = body == self.counts.as_slice();
        let compress = !natural && body.iter().zip(&self.counts).all(|(to, from)| to <= from);
        let mut output = vec![0.0; counts[0] * 240];
        if rows != 0 {
            let rendered;
            let mut pcm: Cow<[f32]> = if natural {
                Cow::Borrowed(&self.natural_wave)
            } else if compress {
                Cow::Owned(wsola::compress(
                    &self.natural_wave,
                    voice.sample_rate(),
                    &self.counts,
                    body,
                    &self.pauses[1..counts.len() - 1],
                    budget,
                )?)
            } else {
                let (mut idx, mut target_start, mut original_start) = (0, 0, 0);
                let positions = (0..rows).map(|r| {
                    let tick = ((r as f64 + 0.5) * self.ticks as f64).min(body_ticks as f64 - 0.5);
                    while tick >= (target_start + body[idx]) as f64 {
                        target_start += body[idx];
                        original_start += self.counts[idx];
                        idx += 1;
                    }
                    let fraction = (tick - target_start as f64) / body[idx] as f64;
                    (original_start as f64 + fraction * self.counts[idx] as f64) / self.ticks as f64
                        - 0.5
                });
                rendered = voice
                    .wave_retimed(&self.parts, positions, budget)?
                    .into_column()?;
                Cow::Borrowed(rendered.values())
            };
            let expected = if compress {
                wsola::sample_at(body_ticks, voice.sample_rate())?
            } else {
                rows.checked_mul(voice.samples_per_frame())
                    .ok_or_else(|| invalid("Semantic waveform size overflow"))?
            };
            if pcm.len() != expected {
                return Err(invalid(
                    "Semantic waveform length differs from the prepared duration",
                ));
            }
            if cents.is_some() || !curve.is_empty() {
                if cents.is_some_and(|v| v.len() != counts.len()) {
                    return Err(invalid(
                        "Semantic pitch offsets differ from the phone sequence",
                    ));
                }
                let mut offsets = Vec::with_capacity(rows * self.ticks);
                for (i, &n) in body.iter().enumerate() {
                    offsets.extend(std::iter::repeat_n(cents.map_or(0.0, |v| v[i + 1]), n));
                }
                if !curve.is_empty() || offsets.iter().any(|&c| c != 0.0) {
                    let measured;
                    let hz = if natural {
                        self.natural_hz.as_slice()
                    } else {
                        measured =
                            crate::rnni::pitch::measured_f0(&pcm, voice.sample_rate(), budget)?;
                        measured.as_slice()
                    };
                    let shifts =
                        crate::syllable_pitch::offsets(encoded, controls, curve, |frame| {
                            frame
                                .checked_sub(counts[0])
                                .and_then(|i| hz.get(i))
                                .is_some_and(|&f| f > 0.)
                        })?;
                    if !shifts.is_empty() {
                        for (offset, &shift) in offsets.iter_mut().zip(&shifts[counts[0]..]) {
                            *offset += shift;
                        }
                    }
                    offsets.resize(hz.len(), 0.0);
                    crate::rnni::pitch::apply_pitch(
                        pcm.to_mut(),
                        voice.sample_rate(),
                        hz,
                        &offsets,
                        budget,
                    )?;
                }
            }
            let samples = body_ticks * 240;
            if voice.sample_rate() == 48_000 {
                output.extend_from_slice(&pcm[..samples]);
            } else {
                budget.spend(samples * 64, samples)?;
                let mut resampler = super::rate_conversion::Sinc::new(voice.sample_rate(), 48_000);
                output.extend(resampler.window(&pcm, 0, 0, samples));
            }
        }
        output.resize(total, 0.0);
        Tensor::new(total, 1, output)
    }
}
