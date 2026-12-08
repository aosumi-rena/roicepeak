use super::{Language, Result, SemanticLexicon, SemanticText, invalid};
use serde::Deserialize;
use std::{borrow::Cow, collections::HashMap};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    language: String,
    symbols: usize,
    syllables: Vec<Pronunciation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pronunciation {
    acoustic: Vec<usize>,
    final_phones: Vec<usize>,
    linked_phones: Vec<usize>,
}

pub(super) struct Inventory {
    language: Language,
    symbols: usize,
    readings: HashMap<Vec<usize>, (Vec<usize>, Vec<usize>)>,
    expansion: usize,
}

impl Definition {
    pub(super) fn bind(self, acoustic_symbols: usize) -> Result<Inventory> {
        let language = Language::from_name(&self.language)
            .filter(|language| language.regional())
            .ok_or_else(|| invalid("Unsupported regional predictor language"))?;
        if !(1..=65536).contains(&self.symbols) || !(1..=65536).contains(&self.syllables.len()) {
            return Err(invalid("Invalid regional predictor inventory size"));
        }
        let mut readings = HashMap::with_capacity(self.syllables.len());
        let mut expansion = 1;
        for row in self.syllables {
            if row.acoustic.is_empty()
                || row.acoustic.len() > 32
                || row.acoustic.iter().any(|&id| id >= acoustic_symbols)
                || [&row.final_phones, &row.linked_phones]
                    .into_iter()
                    .any(|phones| {
                        phones.is_empty()
                            || phones.len() > 32
                            || phones.iter().any(|&id| id >= self.symbols)
                    })
            {
                return Err(invalid("Invalid regional predictor pronunciation"));
            }
            let width = row.final_phones.len().max(row.linked_phones.len());
            expansion = expansion.max(width.div_ceil(row.acoustic.len()));
            if readings
                .insert(row.acoustic, (row.final_phones, row.linked_phones))
                .is_some()
            {
                return Err(invalid("Duplicate regional predictor pronunciation"));
            }
        }
        Ok(Inventory {
            language,
            symbols: self.symbols,
            readings,
            expansion,
        })
    }
}

impl SemanticLexicon {
    pub(crate) fn validate_predictor(&self, symbols: usize) -> Result<()> {
        if self
            .predictor_phones
            .as_ref()
            .is_some_and(|map| map.symbols != symbols)
        {
            return Err(invalid(
                "Regional predictor phone count differs from the model",
            ));
        }
        Ok(())
    }

    pub(crate) fn predictor_expansion(&self) -> usize {
        self.predictor_phones
            .as_ref()
            .map_or(1, |map| map.expansion)
    }

    pub(crate) fn predictor_input<'a>(
        &self,
        language: Language,
        text: &'a SemanticText,
    ) -> Result<Cow<'a, [usize]>> {
        let Some(map) = self
            .predictor_phones
            .as_ref()
            .filter(|map| map.language == language)
        else {
            return Ok(Cow::Borrowed(&text.phones));
        };
        if text.sites.len() != text.phones.len() {
            return Err(invalid("Invalid acoustic phone alignment"));
        }
        let mut phones = Vec::with_capacity(text.phones.len());
        let mut start = 0;
        while start < text.sites.len() {
            let site = text.sites[start];
            let mut end = start + 1;
            while text.sites.get(end) == Some(&site) {
                end += 1;
            }
            let key = &text.phones[start..end];
            let (final_phones, linked_phones) = map.readings.get(key).ok_or_else(|| {
                invalid(format!(
                    "Predictor has no pronunciation for acoustic syllable {key:?}"
                ))
            })?;
            let linked = text.sites.get(end).is_some_and(|next| next.0 == site.0);
            phones.extend_from_slice(if linked { linked_phones } else { final_phones });
            start = end;
        }
        Ok(Cow::Owned(phones))
    }
}
