use super::{SemanticUtterance, SemanticVoice};
use crate::{
    Result, graph::Budget, invalid, rnni::SemanticText, speech_frontend::Language, tensor::Tensor,
};

impl SemanticVoice {
    fn target_context(&self) -> usize {
        self.predictor
            .context_limit()
            .saturating_sub(self.reference.phones.len() + self.reference.codes.len())
    }

    pub(crate) fn passage_budget(&self, mut phones: usize, mut unit: Budget) -> Budget {
        phones = phones.saturating_mul(self.lexicon.predictor_expansion());
        let available = self.target_context();
        while phones > 1
            && phones.saturating_add(self.predictor.speech_sampling(phones, 0).max_codes)
                > available
        {
            phones = phones.div_ceil(2);
            unit.multiply_adds = unit.multiply_adds.saturating_mul(2);
            unit.output_elements = unit.output_elements.saturating_mul(2);
        }
        unit
    }

    fn fits_text_encoder(&self, language: Language, text: &SemanticText) -> Result<bool> {
        if language == Language::Mandarin
            && (!text.word2ph.is_empty() || !text.context_spans.is_empty())
        {
            let encoder = self.context()?;
            if !encoder.supports_length(&text.normalized_text, text.word2ph.len())? {
                return Ok(false);
            }
            for span in &text.context_spans {
                if !encoder.supports_length(&span.normalized_text, span.word2ph.len())? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn division(&self, text: &SemanticText) -> Option<usize> {
        let spoken = |id: &usize| {
            self.symbol(*id)
                .is_some_and(|s| s.starts_with(char::is_alphabetic))
        };
        let first = text.phones.iter().position(spoken)?;
        let last = text.phones.iter().rposition(spoken)?;
        let middle = text.phones.len() / 2;
        (first + 1..=last)
            .filter(|&i| text.sites[i - 1] != text.sites[i])
            .min_by_key(|&i| {
                let distance = middle.abs_diff(i);
                let pause = matches!(
                    self.symbol(text.phones[i - 1]),
                    Some("," | "." | "!" | "?" | "…" | ";" | ":")
                );
                (
                    distance > middle / 2,
                    !pause,
                    text.sites[i - 1].0 == text.sites[i].0,
                    distance,
                )
            })
    }

    pub(crate) fn prepare_parts(
        &self,
        language: Language,
        text: SemanticText,
        seed: u32,
        embedding: &[f32],
        budget: &mut Budget,
    ) -> Result<Vec<SemanticUtterance>> {
        let room = self.target_context();
        let mut pending = vec![(text, false)];
        let mut parts = Vec::new();
        while let Some((text, divided)) = pending.pop() {
            let n = text.phones.len();
            if n == 0 || text.sites.len() != n {
                return Err(invalid("Invalid semantic phone sequence"));
            }
            let predictor_phones = self.lexicon.predictor_input(language, &text)?;
            let mut sampling = self.predictor.speech_sampling(predictor_phones.len(), seed);
            let remaining = room.saturating_sub(predictor_phones.len());
            let spoken = text
                .phones
                .iter()
                .filter(|&&id| {
                    self.symbol(id)
                        .is_some_and(|s| s.starts_with(char::is_alphabetic))
                })
                .count();
            let min_codes = spoken.div_ceil(self.decoder.frames_per_code());
            let cut = self.division(&text);
            if self.fits_text_encoder(language, &text)?
                && remaining >= sampling.min_codes.max(min_codes)
                && (!divided || sampling.max_codes <= remaining || cut.is_none())
            {
                sampling.max_codes = sampling.max_codes.min(remaining);
                if let Some(unit) = self.prepare_part(
                    language,
                    &text,
                    &predictor_phones,
                    seed,
                    embedding,
                    sampling,
                    min_codes,
                    budget,
                )? && (!divided || cut.is_none() || unit.codes.len() >= min_codes)
                {
                    parts.push(unit);
                    continue;
                }
            }
            let cut = cut.ok_or_else(|| invalid("Speech generation exceeded its length limit"))?;
            pending.push((text.portion(cut..n)?, true));
            pending.push((text.portion(0..cut)?, true));
        }
        Ok(parts)
    }

    pub(crate) fn prepare_text(
        &self,
        language: Language,
        text: SemanticText,
        seed: u32,
        embedding: &[f32],
        budget: &mut Budget,
    ) -> Result<SemanticUtterance> {
        let mut parts = self.prepare_parts(language, text, seed, embedding, budget)?;
        if parts.len() == 1 {
            return Ok(parts.pop().unwrap());
        }
        let first = parts
            .first()
            .ok_or_else(|| invalid("Missing prepared speech"))?;
        let rows = parts.iter().map(|p| p.latent.rows()).sum();
        let cols = parts.iter().map(|p| p.phones.len()).sum();
        let mut attention = Tensor::zeros(rows, cols)?;
        let width = first.latent.cols();
        let mut latent = Tensor::zeros(rows, width)?;
        budget.spend(0, attention.values().len() + latent.values().len())?;
        let conditioning = first.conditioning.clone();
        let mut phones = Vec::with_capacity(cols);
        let mut sites = Vec::with_capacity(cols);
        let mut codes = Vec::new();
        let mut start = 0;
        for part in parts {
            let end = start + part.latent.rows();
            latent.values_mut()[start * width..end * width].copy_from_slice(part.latent.values());
            let columns = phones.len()..phones.len() + part.phones.len();
            for i in 0..part.attention.rows() {
                attention.row_mut(start + i)[columns.clone()]
                    .copy_from_slice(part.attention.row(i));
            }
            phones.extend(part.phones);
            sites.extend(part.sites);
            codes.extend(part.codes);
            start = end;
        }
        Ok(SemanticUtterance {
            conditioning,
            latent,
            attention,
            phones,
            sites,
            codes,
        })
    }
}
