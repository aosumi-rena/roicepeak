use super::{Edits, Parameters, Render, RenderTimings, Synthesizer};
use crate::{
    Result,
    graph::Budget,
    invalid,
    phonemes::{Encoded, Token},
    stylebook::Style,
    tensor::Tensor,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub struct PreparedQuery {
    pub(super) identity: Arc<()>,
    pub(super) encoded: Encoded,
    pub(super) language: Tensor,
    pub(super) prosody: Tensor,
    pub(super) style: Style,
    pub(super) contour: Option<crate::rnni::IntonationPlan>,
    pub(super) envelope: Option<super::envelope::Query>,
    pub(super) semantic: Option<super::semantic::Query>,
    pub(super) raw_query_durations: Vec<f32>,
    pub(super) prediction_mask: Option<Vec<bool>>,
    pub(super) source_prediction: Option<Vec<Vec<bool>>>,
    pub(super) source_accent_codes: Option<Vec<u32>>,
    pub(super) timings: Option<RenderTimings>,
}
impl PreparedQuery {
    pub fn has_prepared_waveform(&self, controls: &super::Controls) -> bool {
        self.semantic.as_ref().is_some_and(|query| {
            let values = &controls.values;
            values.cols() == 3
                && values.rows() == query.counts.len() + 2
                && query
                    .counts
                    .iter()
                    .enumerate()
                    .all(|(i, &count)| values.row(i + 1)[2] == count as f32)
        })
    }

    pub fn encoded(&self) -> &Encoded {
        &self.encoded
    }
    pub fn language(&self) -> &Tensor {
        &self.language
    }
    pub fn prosody(&self) -> &Tensor {
        &self.prosody
    }
    pub fn raw_query_durations(&self) -> &[f32] {
        &self.raw_query_durations
    }
    pub fn intonation_coordinates(&self, invert: bool) -> Vec<f32> {
        super::intonation::coordinates(&self.encoded, &self.prosody, &self.style, invert)
    }
    pub fn natural_pitch(&self) -> Vec<Option<[f32; 3]>> {
        self.semantic.as_ref().map_or_else(Vec::new, |query| {
            let counts: Vec<_> = std::iter::once(0)
                .chain(query.counts.iter().copied())
                .chain([0])
                .collect();
            crate::syllable_pitch::measured(&self.encoded, &counts, &query.natural_hz)
        })
    }

    pub fn prediction_mask(&self) -> Option<&[bool]> {
        self.prediction_mask.as_deref()
    }
    pub fn timings(&self) -> Option<&RenderTimings> {
        self.timings.as_ref()
    }

    pub fn estimated_bytes(&self) -> usize {
        use crate::memory as m;
        m::sum([
            std::mem::size_of::<Self>(),
            m::arc::<()>(0),
            m::values(&self.raw_query_durations),
            self.encoded.estimated_bytes(),
            self.language.estimated_bytes(),
            self.prosody.estimated_bytes(),
            self.style.estimated_bytes(),
            self.envelope.as_ref().map_or(0, |q| q.estimated_bytes()),
            self.semantic.as_ref().map_or(0, |q| q.estimated_bytes()),
            self.contour
                .as_ref()
                .map_or(0, |plan| crate::memory::values(&plan.sites)),
            m::optional(&self.prediction_mask, m::values),
            m::optional(&self.source_accent_codes, m::values),
            m::optional(&self.source_prediction, |rows| m::nested(rows, m::values)),
        ])
    }
    pub(super) fn validate(&self, synth: &Synthesizer, edits: &Edits) -> Result<()> {
        if !Arc::ptr_eq(&self.identity, &synth.identity) {
            return Err(invalid(
                "prepared query belongs to different compiled models",
            ));
        }
        if self.source_prediction != edits.predict
            || self.source_accent_codes != edits.accent_codes
            || self.semantic.as_ref().is_some_and(|q| !q.matches(edits))
        {
            return Err(invalid("prepared query prediction/accent inputs changed"));
        }
        Ok(())
    }
    pub(super) fn copy_encoded(&self) -> Encoded {
        Encoded {
            linguistic: self.encoded.linguistic.clone(),
            references: self.encoded.references.clone(),
            nucleus: self.encoded.nucleus.clone(),
            codes: self.encoded.codes.clone(),
            symbols: self.encoded.symbols.clone(),
        }
    }
}
impl Synthesizer {
    pub fn prepare_edited(
        &self,
        tokens: &[Token],
        weights: &[f32],
        edits: &Edits,
        budget: &mut Budget,
    ) -> Result<PreparedQuery> {
        self.prepare_query_impl(tokens, weights, edits, budget, false)
    }
    pub fn prepare_edited_profiled(
        &self,
        tokens: &[Token],
        weights: &[f32],
        edits: &Edits,
        budget: &mut Budget,
    ) -> Result<PreparedQuery> {
        self.prepare_query_impl(tokens, weights, edits, budget, true)
    }
    pub fn render_prepared(
        &self,
        prepared: &PreparedQuery,
        params: &Parameters,
        edits: &Edits,
        budget: &mut Budget,
    ) -> Result<Render> {
        let scalars = self.validate_parameters(params, edits)?;
        self.render_prepared_impl(prepared, params, edits, budget, false, scalars, 0, None)
    }
    pub fn render_prepared_profiled(
        &self,
        prepared: &PreparedQuery,
        params: &Parameters,
        edits: &Edits,
        budget: &mut Budget,
    ) -> Result<Render> {
        let scalars = self.validate_parameters(params, edits)?;
        self.render_prepared_impl(prepared, params, edits, budget, true, scalars, 0, None)
    }
    pub fn render_prepared_profiled_streamed(
        &self,
        prepared: &PreparedQuery,
        params: &Parameters,
        edits: &Edits,
        budget: &mut Budget,
        emit: &mut dyn FnMut(&[f32]) -> Result<()>,
    ) -> Result<Render> {
        self.render_prepared_profiled_streamed_at(
            prepared,
            params,
            edits,
            budget,
            0,
            &mut |_, pcm| emit(pcm),
        )
        .map(|(_, render)| render)
    }

    pub fn seek_preroll_samples(&self) -> Option<usize> {
        let frames = match self.native().ok()?.acoustic.as_ref() {
            super::Acoustic::Legacy(model) if model.frame_period == 0.005 => 320,
            super::Acoustic::Modern(pitch, decoder)
                if decoder.frame_period == 0.005
                    && super::AcousticPackets::new(pitch, decoder).is_ok() =>
            {
                576
            }
            _ => return None,
        };
        Some(frames * crate::vocoder::HOP)
    }

    pub fn render_prepared_profiled_streamed_at(
        &self,
        prepared: &PreparedQuery,
        params: &Parameters,
        edits: &Edits,
        budget: &mut Budget,
        target_sample: usize,
        emit: &mut dyn FnMut(usize, &[f32]) -> Result<()>,
    ) -> Result<(usize, Render)> {
        let mut first_frame = if target_sample == 0
            || !edits.syllable_pitch.is_empty()
            || prepared.envelope.is_some()
            || prepared.semantic.is_some()
        {
            0
        } else {
            self.seek_preroll_samples().map_or(0, |preroll| {
                target_sample.saturating_sub(preroll) / crate::vocoder::HOP
            })
        };
        let scalars = self.validate_parameters(params, edits)?;
        if first_frame != 0
            && (prepared.contour.is_some()
                || (self.native()?.encoder.mandarin_without_tones().is_some()
                    && super::mandarin::has_tones(&prepared.prosody)))
        {
            prepared.validate(self, edits)?;
            let controls = self.prepared_controls_impl(prepared, params, edits)?;
            first_frame = if let Some(plan) = &prepared.contour {
                super::contour::Contours::new(plan, &controls.values, first_frame)?.seek_start()
            } else {
                self.mandarin_pitch(prepared, &controls.values, first_frame)
                    .seek_start()
            };
        }
        let first_sample = first_frame * crate::vocoder::HOP;
        let mut cursor = first_sample;
        let render = self.render_prepared_impl(
            prepared,
            params,
            edits,
            budget,
            true,
            scalars,
            first_frame,
            Some(&mut |pcm| {
                emit(cursor, pcm)?;
                cursor += pcm.len();
                Ok(())
            }),
        )?;
        Ok((first_sample, render))
    }
    pub fn controls_prepared(
        &self,
        prepared: &PreparedQuery,
        params: &Parameters,
        edits: &Edits,
    ) -> Result<super::Controls> {
        self.validate_parameters(params, edits)?;
        prepared.validate(self, edits)?;
        self.prepared_controls_impl(prepared, params, edits)
    }
    pub(super) fn prepared_controls_impl(
        &self,
        prepared: &PreparedQuery,
        params: &Parameters,
        edits: &Edits,
    ) -> Result<super::Controls> {
        if let Some(query) = &prepared.semantic {
            return query.controls(prepared, params, edits);
        }
        let period = if prepared.envelope.is_some() {
            0.005
        } else {
            match self.native()?.acoustic.as_ref() {
                super::Acoustic::Legacy(model) => model.frame_period,
                super::Acoustic::Modern(_, model) => model.frame_period,
            }
        };
        super::prepare_controls(
            &prepared.encoded,
            &prepared.prosody,
            &prepared.style,
            &prepared.raw_query_durations,
            period,
            params,
            edits,
            None,
        )
    }
    pub(super) fn validate_tokens(tokens: &[Token]) -> Result<()> {
        if tokens.len() < 2 || tokens[0].pos != 0x2000 || tokens.last().unwrap().pos != 0x2001 {
            return Err(invalid("render requires explicit BOS and EOS tokens"));
        }
        Ok(())
    }
    pub(super) fn prepare_query_impl(
        &self,
        tokens: &[Token],
        weights: &[f32],
        edits: &Edits,
        budget: &mut Budget,
        collect_timings: bool,
    ) -> Result<PreparedQuery> {
        Self::validate_tokens(tokens)?;
        let started = collect_timings.then(Instant::now);
        if edits.predict.as_ref().is_some_and(|mask| {
            mask.len() != tokens.len()
                || mask
                    .iter()
                    .zip(tokens)
                    .any(|(row, token)| row.len() != token.syllables.len())
        }) {
            return Err(invalid("token/syllable prediction mask dimensions"));
        }
        if matches!(
            &self.provider,
            super::Provider::Standalone(_) | super::Provider::Semantic(..)
        ) && self.emotions().len() == 1
            && weights != [1.0]
        {
            return Err(invalid(
                "Standalone RNNI voice supports only the normal style",
            ));
        }
        let style = self.stylebook().mix(weights)?;
        if let super::Provider::Semantic(voice, languages) = &self.provider {
            let language = super::semantic::language(tokens, edits.semantic_language, languages)?;
            return self.prepare_semantic(voice, language, tokens, style, edits, budget, started);
        }
        let spoken = crate::rnni::speech_language(tokens);
        if let super::Provider::Standalone(languages) = &self.provider
            && !languages
                .iter()
                .any(|language| crate::rnni::language_key(language.token_id()) == spoken)
        {
            return Err(invalid(
                "Spoken language is unavailable for this standalone RNNI voice",
            ));
        }
        if let Some(voice) = &self.neural
            && let (Some(duration), Some(acoustic)) = (&voice.duration, &voice.acoustic)
            && let Some(language @ ("en" | "zh" | "yue")) = spoken
            && duration.supports(language, &voice.speaker)
            && acoustic.supports(language, &voice.speaker)
            && self
                .stylebook
                .emotions
                .iter()
                .zip(weights)
                .all(|(name, weight)| *weight == 0.0 || name == "normal")
        {
            return self.prepare_envelope_query(
                tokens,
                language,
                &voice.speaker,
                duration,
                acoustic,
                style,
                edits,
                budget,
                started,
            );
        }
        let models = self.native()?;
        let mut checkpoint = started;
        let mut stage_elapsed = || {
            checkpoint.as_mut().map_or(Duration::ZERO, |previous| {
                let now = Instant::now();
                let elapsed = now.duration_since(*previous);
                *previous = now;
                elapsed
            })
        };
        let x = models.encoder.encode(tokens)?;
        if x.linguistic.rows() < 2 {
            return Err(invalid("render needs boundary phonemes"));
        }
        let encoding_elapsed = stage_elapsed();
        let lm = models.lm.run_tokens(tokens, budget)?;
        let language_elapsed = stage_elapsed();
        let words: Vec<_> = x.references.iter().map(|r| r[0]).collect();
        let predict = edits.predict.as_ref().map(|mask| {
            x.references
                .iter()
                .map(|r| tokens[r[0]].language == 1 && mask[r[0]][r[1]])
                .collect::<Vec<_>>()
        });
        let default_mask =
            (predict.is_none() && tokens.iter().any(|t| matches!(t.language, 2..=4))).then(|| {
                x.references
                    .iter()
                    .map(|r| tokens[r[0]].language == 1)
                    .collect::<Vec<_>>()
            });
        let (prosody_style, _) = self.style_inputs(&style.embedding)?;
        let mut predicted = models.prosody.run_with_prediction(
            &x.linguistic,
            &lm,
            &words,
            predict
                .as_deref()
                .or(default_mask.as_deref())
                .map(|mask| (mask, x.codes.as_slice())),
            edits.accent_codes.as_deref(),
            &self.speaker_im,
            &self.speaker_accent,
            prosody_style,
            budget,
        )?;
        let period = match models.acoustic.as_ref() {
            super::Acoustic::Legacy(model) => model.frame_period,
            super::Acoustic::Modern(_, model) => model.frame_period,
        };
        let native_extensions = self
            .neural
            .as_ref()
            .filter(|voice| voice.acoustic.is_none());
        let learned = if let Some(voice) = native_extensions
            && let Some(model) = &voice.duration
        {
            model.predict(
                tokens,
                &voice.speaker,
                edits.accent_codes.as_deref(),
                budget,
            )?
        } else {
            None
        };
        if let Some(frames) = &learned {
            if frames.len() != x.symbols.len() {
                return Err(invalid("Duration sequence differs from acoustic phones"));
            }
            for (i, &duration) in frames.iter().enumerate() {
                if !matches!(x.symbols[i].as_str(), "sil" | "pau") {
                    predicted.row_mut(i)[2] = duration * 0.005 / period;
                }
            }
        }
        let mut raw_query_durations = super::duration::raw(&x, &predicted, &style, period)?;
        if learned.is_none()
            && let Some(language) = models.encoder.mandarin_without_tones()
        {
            super::mandarin::shorten_neutral(
                &x,
                &predicted,
                language,
                period,
                &mut raw_query_durations,
            );
        }
        if learned.is_none()
            && tokens
                .iter()
                .any(|token| token.language == 3 && token.syllables.len() > 1)
            && models.encoder.english_without_stress().is_some()
        {
            super::duration::apply_english_stress(
                &x,
                &predicted,
                tokens,
                period,
                &mut raw_query_durations,
            );
        }
        let prosody_elapsed = stage_elapsed();
        let timings = started.map(|started| RenderTimings {
            encoding: encoding_elapsed,
            language: language_elapsed,
            prosody: prosody_elapsed,
            total: started.elapsed(),
            ..Default::default()
        });
        Ok(PreparedQuery {
            identity: Arc::clone(&self.identity),
            encoded: x,
            language: lm,
            prosody: predicted,
            contour: if let Some(voice) = native_extensions
                && let Some(model) = &voice.intonation
                && tokens.iter().any(|t| matches!(t.language, 2..=4))
            {
                model
                    .predict(
                        tokens,
                        &voice.speaker,
                        edits.accent_codes.as_deref(),
                        budget,
                    )?
                    .filter(|plan| plan.strength > 0.0 && !plan.sites.is_empty())
            } else {
                None
            },
            style,
            envelope: None,
            semantic: None,
            raw_query_durations,
            prediction_mask: predict,
            source_prediction: edits.predict.clone(),
            source_accent_codes: edits.accent_codes.clone(),
            timings,
        })
    }
}
