use crate::{
    Result, invalid,
    japanese::Analysis,
    phonemes::{NONE, Syllable, Token},
    speech_frontend::{Language, attach_english_punctuation, cantonese_loan_words, spoken_number},
};
use serde::Deserialize;
use std::collections::HashMap;
use std::ops::Range;

mod homographs;
mod mandarin;
mod predictor_phones;
mod pronunciation;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LexiconData {
    version: u32,
    predictor_phones: Option<predictor_phones::Definition>,
    symbols: Vec<String>,
    pinyin: HashMap<String, [String; 2]>,
    jyutping: HashMap<String, [String; 2]>,
    han_normalization: HashMap<char, char>,
    mandarin_normalization: HashMap<char, char>,
    short_english: Option<ShortEnglish>,
    english_homographs: Option<homographs::Definition>,
    #[serde(default)]
    fused_readings: HashMap<String, Vec<FusedReading>>,
    #[serde(default)]
    alternate_readings: HashMap<String, Vec<AlternateReading>>,
    #[serde(default)]
    cantonese_readings: Vec<pronunciation::DeclaredReading>,
    #[serde(default)]
    cantonese_compounds: Vec<Box<str>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlternateReading {
    at: usize,
    native: String,
    phones: [String; 2],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FusedReading {
    at: usize,
    stem: String,
    phones: [String; 2],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortEnglish {
    below: usize,
    prefix: String,
}

pub struct SemanticLexicon {
    predictor_phones: Option<predictor_phones::Inventory>,
    symbols: HashMap<String, usize>,
    ordered: Vec<String>,
    pinyin: HashMap<String, [String; 2]>,
    jyutping: HashMap<String, [String; 2]>,
    han_normalization: HashMap<char, char>,
    mandarin_normalization: HashMap<char, char>,
    short_english: Option<(usize, usize)>,
    english_homographs: Option<homographs::Homographs>,
    mandarin_readings: Option<mandarin::ReadingModel>,
    fused_readings: HashMap<String, Vec<FusedReading>>,
    alternate_readings: HashMap<String, Vec<AlternateReading>>,
    cantonese_readings: pronunciation::Readings,
}

#[derive(Debug, serde::Serialize)]
pub struct SemanticContextSpan {
    pub phones: Range<usize>,
    pub normalized_text: String,
    pub word2ph: Vec<usize>,
}

#[derive(Debug)]
pub struct SemanticText {
    pub phones: Vec<usize>,
    pub sites: Vec<(usize, usize)>,
    pub lexical_fallback_sites: Vec<(usize, usize)>,
    pub normalized_text: String,
    pub word2ph: Vec<usize>,
    pub context_spans: Vec<SemanticContextSpan>,
}

impl SemanticText {
    pub(super) fn portion(&self, range: Range<usize>) -> Result<Self> {
        let sites = self
            .sites
            .get(range.clone())
            .ok_or_else(|| invalid("Invalid semantic site range"))?;
        let mut part = Self {
            phones: self
                .phones
                .get(range.clone())
                .ok_or_else(|| invalid("Invalid semantic phone range"))?
                .to_vec(),
            sites: sites.to_vec(),
            lexical_fallback_sites: Vec::new(),
            normalized_text: String::new(),
            word2ph: Vec::new(),
            context_spans: Vec::new(),
        };
        if let (Some(first), Some(last)) = (sites.first(), sites.last()) {
            part.lexical_fallback_sites.extend(
                self.lexical_fallback_sites
                    .iter()
                    .copied()
                    .filter(|s| first <= s && s <= last),
            );
        }
        let mut take = |start: usize, text: &str, counts: &[usize]| {
            if start >= range.end || start + counts.iter().sum::<usize>() <= range.start {
                return;
            }
            let mut pos = start;
            let mut span = SemanticContextSpan {
                phones: 0..0,
                normalized_text: String::new(),
                word2ph: Vec::new(),
            };
            for (ch, &count) in text.chars().zip(counts) {
                let end = pos + count;
                if (pos < range.end && end > range.start)
                    || (count == 0 && range.start < pos && pos == range.end)
                    || (count == 0 && pos == start && pos == range.start)
                {
                    let first = pos.max(range.start);
                    let last = end.min(range.end);
                    if span.word2ph.is_empty() {
                        span.phones.start = first - range.start;
                    }
                    span.phones.end = last - range.start;
                    span.normalized_text.push(ch);
                    span.word2ph.push(last - first);
                }
                pos = end;
            }
            if !span.word2ph.is_empty() {
                part.context_spans.push(span);
            }
        };
        take(0, &self.normalized_text, &self.word2ph);
        for span in &self.context_spans {
            take(span.phones.start, &span.normalized_text, &span.word2ph);
        }
        Ok(part)
    }

    fn finish_context_span(&mut self) {
        if !self.word2ph.is_empty() {
            let end = self.phones.len();
            self.context_spans.push(SemanticContextSpan {
                phones: end - self.word2ph.iter().sum::<usize>()..end,
                normalized_text: std::mem::take(&mut self.normalized_text),
                word2ph: std::mem::take(&mut self.word2ph),
            });
        }
    }
}

impl SemanticLexicon {
    pub const MAX_BYTES: usize = 2 * 1024 * 1024;

    pub fn load(path: &std::path::Path) -> Result<Self> {
        Self::parse(&crate::manifest::bytes(path, Self::MAX_BYTES)?)
    }

    pub fn load_with_readings(
        path: &std::path::Path,
        model: Option<&std::path::Path>,
    ) -> Result<Self> {
        let mut lexicon = Self::load(path)?;
        if let Some(model) = model {
            lexicon.set_mandarin_readings(&crate::manifest::bytes(model, super::MAX_BYTES)?)?;
        }
        Ok(lexicon)
    }

    pub(super) fn set_mandarin_readings(&mut self, bytes: &[u8]) -> Result<()> {
        self.mandarin_readings = Some(mandarin::ReadingModel::parse(bytes, self)?);
        Ok(())
    }

    pub fn analyze(&self, language: Language, text: &str) -> Result<Analysis> {
        let analysis = language.analyze_semantic(text, None)?;
        self.adapt_readings(language, analysis, |_| false)
    }

    pub fn adapt_readings(
        &self,
        language: Language,
        mut analysis: Analysis,
        keep: impl Fn(usize) -> bool,
    ) -> Result<Analysis> {
        if language.regional() {
            for (i, token) in analysis.tokens.iter_mut().enumerate() {
                if !keep(i)
                    && token.language == language.token_id()
                    && let Some(entry) =
                        crate::speech_frontend::regional::entry(language, &token.text)
                    && !self.supports_regional(language, &token.syllables)
                    && let Some(syllables) = entry.readings().find_map(|(reading, _)| {
                        let variant = language.edit_reading(reading).ok()?;
                        self.supports_regional(language, &variant)
                            .then_some(variant)
                    })
                {
                    analysis.predict[i] = vec![false; syllables.len()];
                    token.syllables = syllables;
                }
            }
        }
        if language == Language::Mandarin
            && let Some(model) = &self.mandarin_readings
        {
            model.apply(&mut analysis, &keep)?;
        }
        if let Some(homographs) = &self.english_homographs {
            homographs.apply(&mut analysis, &keep, self)?;
        }
        if language == Language::Cantonese {
            self.cantonese_readings.apply(&mut analysis, &keep, self)?;
            return self.adapt_cantonese_loans(analysis, keep);
        }
        Ok(analysis)
    }

    pub fn adapt_cantonese_loans(
        &self,
        mut analysis: Analysis,
        keep: impl Fn(usize) -> bool,
    ) -> Result<Analysis> {
        let language = Language::Cantonese;
        let mut replacements = Vec::new();
        for (i, token) in analysis.tokens.iter().enumerate() {
            if !keep(i)
                && token.language == language.token_id()
                && let Some(words) =
                    cantonese_loan_words(&token.text, &token.syllables, |syllable| {
                        self.han(&mut Vec::new(), language, syllable, None, None)
                            .is_ok()
                    })?
            {
                replacements.push((i, words));
            }
        }
        if replacements.is_empty() {
            return Ok(analysis);
        }
        if analysis.input_ranges.len() != analysis.tokens.len()
            || analysis.predict.len() != analysis.tokens.len()
        {
            return Err(invalid(
                "Cantonese analysis has inconsistent token metadata",
            ));
        }
        let count = analysis.tokens.len() - replacements.len()
            + replacements
                .iter()
                .map(|(_, words)| words.len())
                .sum::<usize>();
        if count > 4096 {
            return Err(invalid("Sentence has too many words"));
        }
        let mut replacements = replacements.into_iter().peekable();
        let tokens = std::mem::take(&mut analysis.tokens);
        let ranges = std::mem::take(&mut analysis.input_ranges);
        let predicted = std::mem::take(&mut analysis.predict);
        for (i, ((token, range), flags)) in
            tokens.into_iter().zip(ranges).zip(predicted).enumerate()
        {
            if let Some((_, words)) = replacements.next_if(|(index, _)| *index == i) {
                let range = range.ok_or_else(|| invalid("Missing loanword source span"))?;
                if range.end.checked_sub(range.start) != Some(token.text.len()) {
                    return Err(invalid(
                        "Loanword source span differs from its surface text",
                    ));
                }
                let start = range.start;
                for (span, syllables, language) in words {
                    analysis.predict.push(vec![false; syllables.len()]);
                    analysis
                        .input_ranges
                        .push(Some(start + span.start..start + span.end));
                    analysis.tokens.push(Token {
                        text: token.text[span].to_owned(),
                        language: language.token_id(),
                        pos: if syllables[0].phones[0].symbol == "pau" {
                            0x100b
                        } else {
                            token.pos
                        },
                        syllables,
                    });
                }
            } else {
                analysis.tokens.push(token);
                analysis.input_ranges.push(range);
                analysis.predict.push(flags);
            }
        }
        attach_english_punctuation(&mut analysis.tokens);
        Ok(analysis)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > Self::MAX_BYTES {
            return Err(invalid("Semantic lexicon exceeds its size limit"));
        }
        let data: LexiconData =
            serde_json::from_slice(bytes).map_err(|e| invalid(e.to_string()))?;
        if data.version != 1
            || data.symbols.is_empty()
            || data.symbols.len() > 4096
            || data.pinyin.len() > 4096
            || data.jyutping.len() > 8192
            || data.han_normalization.len() > 32768
            || data.mandarin_normalization.len() > 32768
            || data.fused_readings.len() > 8192
            || data.alternate_readings.len() > 8192
        {
            return Err(invalid("Unsupported semantic lexicon dimensions"));
        }
        let mut symbols = HashMap::with_capacity(data.symbols.len());
        for (id, symbol) in data.symbols.iter().enumerate() {
            if symbol.is_empty()
                || symbol.len() > 32
                || symbols.insert(symbol.clone(), id).is_some()
            {
                return Err(invalid("Invalid or duplicate semantic symbol"));
            }
        }
        for (table, tones) in [(&data.pinyin, 5), (&data.jyutping, 6)] {
            for (key, [onset, rhyme]) in table {
                if key.is_empty()
                    || key.len() > 24
                    || !symbols.contains_key(onset)
                    || rhyme.is_empty()
                    || rhyme.len() > 30
                    || !(1..=tones).any(|t| symbols.contains_key(&format!("{rhyme}{t}")))
                {
                    return Err(invalid("Invalid semantic reading table"));
                }
            }
        }
        for (word, rules) in &data.fused_readings {
            if word.len() > 128 || rules.is_empty() || rules.len() > 16 {
                return Err(invalid("Invalid fused semantic reading"));
            }
            let mut previous = 0;
            for rule in rules {
                if rule.at <= previous
                    || word.chars().nth(rule.at) != Some('儿')
                    || !data.pinyin.contains_key(&rule.stem)
                    || !rule.phones.iter().all(|p| symbols.contains_key(p))
                {
                    return Err(invalid("Invalid fused semantic reading rule"));
                }
                previous = rule.at;
            }
        }
        for (word, rules) in &data.alternate_readings {
            if word.len() > 128 || rules.is_empty() || rules.len() > 16 {
                return Err(invalid("Invalid alternate semantic reading"));
            }
            let mut previous = None;
            for rule in rules {
                if previous.is_some_and(|index| index >= rule.at)
                    || rule.at >= word.chars().count()
                    || !matches!(rule.native.as_bytes().last(), Some(b'1'..=b'5'))
                    || rule.native.len() > 24
                    || data
                        .pinyin
                        .contains_key(rule.native.trim_end_matches(|c: char| c.is_ascii_digit()))
                    || !rule.phones.iter().all(|p| symbols.contains_key(p))
                {
                    return Err(invalid("Invalid alternate semantic reading rule"));
                }
                previous = Some(rule.at);
            }
        }
        let short_english = data
            .short_english
            .map(|rule| -> Result<_> {
                let id = symbols
                    .get(&rule.prefix)
                    .copied()
                    .filter(|_| (1..=16).contains(&rule.below))
                    .ok_or_else(|| invalid("Invalid short English phrase rule"))?;
                Ok((rule.below, id))
            })
            .transpose()?;
        let mut lexicon = Self {
            predictor_phones: data
                .predictor_phones
                .map(|definition| definition.bind(data.symbols.len()))
                .transpose()?,
            symbols,
            ordered: data.symbols,
            pinyin: data.pinyin,
            jyutping: data.jyutping,
            han_normalization: data.han_normalization,
            mandarin_normalization: data.mandarin_normalization,
            short_english,
            fused_readings: data.fused_readings,
            alternate_readings: data.alternate_readings,
            cantonese_readings: Default::default(),
            english_homographs: None,
            mandarin_readings: None,
        };
        lexicon.cantonese_readings = pronunciation::Readings::new(
            data.cantonese_readings,
            data.cantonese_compounds,
            &lexicon,
        )?;
        lexicon.english_homographs = data
            .english_homographs
            .map(|model| model.bind(&lexicon))
            .transpose()?;
        Ok(lexicon)
    }

    pub fn symbol(&self, id: usize) -> Option<&str> {
        self.ordered.get(id).map(String::as_str)
    }

    pub fn encode(&self, language: Language, tokens: &[Token]) -> Result<SemanticText> {
        self.encode_inner(language, tokens, false, None)
    }

    pub fn encode_analyzed(&self, language: Language, tokens: &[Token]) -> Result<SemanticText> {
        self.encode_inner(language, tokens, true, None)
    }

    pub fn encode_with_lexical_fallback(
        &self,
        language: Language,
        tokens: &[Token],
        automatic: Option<&[Vec<bool>]>,
    ) -> Result<SemanticText> {
        self.encode_inner(language, tokens, false, automatic)
    }

    fn encode_inner(
        &self,
        language: Language,
        tokens: &[Token],
        all_automatic: bool,
        automatic: Option<&[Vec<bool>]>,
    ) -> Result<SemanticText> {
        if language == Language::Japanese || tokens.len() > 4096 {
            return Err(invalid("Unsupported semantic text language or length"));
        }
        if automatic.is_some_and(|mask| {
            mask.len() != tokens.len()
                || mask
                    .iter()
                    .zip(tokens)
                    .any(|(row, token)| row.len() != token.syllables.len())
        }) {
            return Err(invalid(
                "Semantic lexical provenance does not match the syllables",
            ));
        }
        let mut out = SemanticText {
            phones: Vec::new(),
            sites: Vec::new(),
            lexical_fallback_sites: Vec::new(),
            normalized_text: String::new(),
            word2ph: Vec::new(),
            context_spans: Vec::new(),
        };
        let mut aligned = true;
        let can_mix = matches!(language, Language::Mandarin | Language::Cantonese);
        let mut mixed = false;
        let mut english_start = 0;
        for (index, token) in tokens.iter().enumerate() {
            if token.text.is_empty()
                && matches!(token.pos, 0x2000 | 0x2001)
                && token.syllables.len() == 1
                && token.syllables[0].phones.len() == 1
                && token.syllables[0].phones[0].symbol == "sil"
            {
                continue;
            }
            let embedded = can_mix && token.language == Language::English.token_id();
            if (token.language != language.token_id() && !embedded)
                || token.syllables.is_empty()
                || token.syllables.len() > 4096
                || token.text.len() > 65536
            {
                return Err(invalid("Invalid semantic text token"));
            }
            let pause = token.syllables.len() == 1
                && token.syllables[0].phones.len() == 1
                && token.syllables[0].phones[0].symbol == "pau";
            if embedded {
                if index == 0 || tokens[index - 1].language != token.language {
                    if language == Language::Mandarin {
                        out.finish_context_span();
                    }
                    english_start = out.phones.len();
                }
                mixed = true;
            }
            if pause {
                let symbol = punctuation(&token.text, language).ok_or_else(|| {
                    invalid(format!("Unsupported semantic punctuation {}", token.text))
                })?;
                self.push(&mut out.phones, symbol)?;
                out.sites.push((index, 0));
                if matches!(language, Language::Mandarin | Language::Cantonese) && !embedded {
                    out.normalized_text.push_str(symbol);
                    out.word2ph.push(1);
                }
            } else if language == Language::English || embedded {
                for (s, syllable) in token.syllables.iter().enumerate() {
                    self.english(&mut out.phones, syllable)?;
                    out.sites
                        .extend(std::iter::repeat_n((index, s), syllable.phones.len()));
                }
            } else if language.regional() {
                for (s, syllable) in token.syllables.iter().enumerate() {
                    self.regional(&mut out.phones, language, syllable)?;
                    out.sites
                        .extend(std::iter::repeat_n((index, s), syllable.phones.len()));
                }
            } else {
                let ordinal = index
                    .checked_sub(1)
                    .is_some_and(|i| tokens[i].text.ends_with('第'));
                let before_year = tokens
                    .get(index + 1)
                    .is_some_and(|n| n.text.starts_with('年'));
                let number = spoken_number(language, &token.text, ordinal, before_year);
                let surface = number.as_deref().unwrap_or(&token.text);
                let normalized: String = surface
                    .chars()
                    .map(|c| {
                        let ch = self.han_normalization.get(&c).copied().unwrap_or(c);
                        if language == Language::Mandarin {
                            self.mandarin_normalization.get(&ch).copied().unwrap_or(ch)
                        } else {
                            ch
                        }
                    })
                    .collect();
                let count = normalized.chars().count();
                let rules = (language == Language::Mandarin && count > token.syllables.len())
                    .then(|| self.fused_readings.get(&normalized))
                    .flatten();
                let alternates = (language == Language::Mandarin)
                    .then(|| self.alternate_readings.get(&normalized))
                    .flatten();
                let context_start = out.word2ph.len();
                let phone_start = out.phones.len();
                for (s, syllable) in token.syllables.iter().enumerate() {
                    let allow = all_automatic || automatic.is_some_and(|mask| mask[index][s]);
                    let consumed = out.word2ph.len() - context_start;
                    let source_fusion = rules.and_then(|rules| {
                        let next = rules.partition_point(|rule| rule.at <= consumed);
                        let rule = rules.get(next)?;
                        let missing = count.saturating_sub(consumed + token.syllables.len() - s);
                        if rule.at != consumed + 1 || missing == 0 {
                            return None;
                        }
                        let matches = reading_base(&syllable.reading).strip_suffix('r')
                            == Some(rule.stem.as_str());
                        (matches || missing == rules.len() - next).then_some((rule, matches))
                    });
                    let rule = source_fusion
                        .and_then(|(rule, matches)| (allow || matches).then_some(rule));
                    let alternate = alternates.and_then(|r| {
                        r.iter()
                            .find(|r| allow && r.at == consumed && r.native == syllable.reading)
                    });
                    if rule.is_some() && alternate.is_some() {
                        return Err(invalid("Conflicting semantic reading rules"));
                    }
                    let start = out.phones.len();
                    self.han(&mut out.phones, language, syllable, rule, alternate)?;
                    if rule.is_some() || alternate.is_some() {
                        out.lexical_fallback_sites.push((index, s));
                    }
                    let emitted = out.phones.len() - start;
                    out.sites.extend(std::iter::repeat_n((index, s), emitted));
                    out.word2ph.push(2);
                    if source_fusion.is_some() {
                        out.word2ph.push(emitted - 2);
                    }
                }
                let han = normalized.chars().all(|c| matches!(c, '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}'));
                if language == Language::Mandarin
                    && han
                    && count > 0
                    && out.word2ph.len() - context_start != count
                    && automatic.is_some_and(|mask| mask[index].iter().all(|&value| !value))
                {
                    let phones = out.phones.len() - phone_start;
                    let boundary = |i| (phones * i + count / 2) / count;
                    out.word2ph.truncate(context_start);
                    out.word2ph
                        .extend((0..count).map(|i| boundary(i + 1) - boundary(i)));
                }
                let is_aligned = han && out.word2ph.len() - context_start == count;
                if !is_aligned && language == Language::Mandarin {
                    return Err(invalid(format!(
                        "Mandarin contextual alignment is unavailable for {}",
                        token.text
                    )));
                }
                aligned &= is_aligned;
                if aligned {
                    out.normalized_text.push_str(&normalized);
                }
            }
            if embedded
                && !tokens
                    .get(index + 1)
                    .is_some_and(|next| next.language == token.language)
                && let Some((below, prefix)) = self.short_english
                && out.phones.len() - english_start < below
            {
                if out.phones.len() >= 4096 {
                    return Err(invalid("Semantic text exceeds its phone limit"));
                }
                out.phones.insert(english_start, prefix);
                out.sites.insert(english_start, out.sites[english_start]);
            }
        }
        if out.phones.is_empty() {
            return Err(invalid("Semantic text is empty"));
        }
        if language == Language::English
            && let Some((below, prefix)) = self.short_english
            && out.phones.len() < below
        {
            out.phones.insert(0, prefix);
            out.sites.insert(0, out.sites[0]);
        }
        if mixed && language == Language::Mandarin {
            out.finish_context_span();
        } else if mixed || !aligned {
            out.normalized_text.clear();
            out.word2ph.clear();
        }
        Ok(out)
    }

    fn id(&self, symbol: &str) -> Result<usize> {
        self.symbols
            .get(symbol)
            .copied()
            .ok_or_else(|| invalid(format!("Voice has no semantic symbol for {symbol}")))
    }

    fn push(&self, phones: &mut Vec<usize>, symbol: &str) -> Result<()> {
        if phones.len() >= 4096 {
            return Err(invalid("Semantic text exceeds its phone limit"));
        }
        phones.push(self.id(symbol)?);
        Ok(())
    }

    fn regional(
        &self,
        phones: &mut Vec<usize>,
        language: Language,
        syllable: &Syllable,
    ) -> Result<()> {
        let tone = crate::speech_frontend::regional::tone_key(language, syllable.code)
            .ok_or_else(|| invalid("Invalid regional tone"))?;
        for phone in &syllable.phones {
            let mut symbol = format!("ipa:{}:{}", language.token_id(), phone.symbol);
            if phone.nucleus {
                symbol.push(':');
                symbol.push_str(&tone);
            }
            self.push(phones, &symbol)?;
        }
        Ok(())
    }

    fn supports_regional(&self, language: Language, syllables: &[Syllable]) -> bool {
        let mut phones = Vec::new();
        syllables
            .iter()
            .all(|s| self.regional(&mut phones, language, s).is_ok())
    }

    fn english(&self, phones: &mut Vec<usize>, syllable: &Syllable) -> Result<()> {
        let unstressed_consonants =
            syllable.code == NONE && syllable.phones.iter().all(|p| !p.nucleus);
        if (!(0x4000..=0x4002).contains(&syllable.code) && !unstressed_consonants)
            || syllable.phones.is_empty()
        {
            return Err(invalid("Invalid semantic English stress or phones"));
        }
        for phone in &syllable.phones {
            if phone.symbol.len() > 16 || !phone.symbol.bytes().all(|b| b.is_ascii_alphabetic()) {
                return Err(invalid("Invalid English phone spelling"));
            }
            let mut symbol = phone.symbol.to_ascii_uppercase();
            if phone.nucleus {
                let stress = (syllable.code - 0x4000) as u8;
                if symbol == "AX" && stress == 0 {
                    symbol = "AH".to_owned();
                }
                symbol.push(char::from(b'0' + stress));
            }
            self.push(phones, &symbol)?;
        }
        Ok(())
    }

    fn han(
        &self,
        phones: &mut Vec<usize>,
        language: Language,
        syllable: &Syllable,
        fusion: Option<&FusedReading>,
        alternate: Option<&AlternateReading>,
    ) -> Result<()> {
        let (table, tone) = match (language, syllable.code) {
            (Language::Mandarin, 0x3000) => (&self.pinyin, 5),
            (Language::Mandarin, 0x3001..=0x3004) => (&self.pinyin, syllable.code - 0x3000),
            (Language::Cantonese, 0x5001..=0x5006) => (&self.jyutping, syllable.code - 0x5000),
            _ => return Err(invalid("Invalid semantic surface tone")),
        };
        if syllable.reading.len() > 32 || syllable.phones.is_empty() || syllable.phones.len() > 32 {
            return Err(invalid("Invalid semantic Chinese reading"));
        }
        let parsed = language.edit_reading(&syllable.reading)?;
        if parsed.len() != 1
            || !parsed[0]
                .phones
                .iter()
                .map(|p| (&p.symbol, p.nucleus))
                .eq(syllable.phones.iter().map(|p| (&p.symbol, p.nucleus)))
        {
            return Err(invalid(format!(
                "Edited phones differ from the reading {}",
                syllable.reading
            )));
        }
        let base = reading_base(&syllable.reading);
        if let Some(rule) = alternate
            && !table.contains_key(&base)
            && rule.native.ends_with(char::from(b'0' + tone as u8))
        {
            for symbol in &rule.phones {
                self.push(phones, symbol)?;
            }
            return Ok(());
        }
        let reading = if let Some(rule) = fusion {
            if base.strip_suffix('r') != Some(rule.stem.as_str()) {
                return Err(invalid(format!(
                    "Fused lexical reading disagrees with {}",
                    syllable.reading
                )));
            }
            rule.stem.as_str()
        } else {
            &base
        };
        if language == Language::Cantonese && !table.contains_key(reading) {
            // The combination table omits some real Jyutping syllables. Use the
            // bank's own onset and toned rime when both are in its inventory.
            let initial = [
                "gw", "kw", "ng", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "w", "z",
                "c", "s", "j",
            ]
            .into_iter()
            .find(|onset| reading.starts_with(onset))
            .unwrap_or("");
            let rime = &reading[initial.len()..];
            let toned = format!("Y{rime}{tone}");
            let parts = if !rime.is_empty() && self.symbols.contains_key(&toned) {
                vec![toned]
            } else if rime == "eu" {
                vec!["Ye".into(), format!("Yu{tone}")]
            } else if let Some(coda) = ["ng", "m", "n", "p", "t", "k"]
                .into_iter()
                .find(|coda| rime.len() > coda.len() && rime.ends_with(coda))
            {
                vec![
                    format!("Y{}{tone}", &rime[..rime.len() - coda.len()]),
                    format!("Y{coda}"),
                ]
            } else {
                Vec::new()
            };
            if !parts.is_empty() && parts.iter().all(|part| self.symbols.contains_key(part)) {
                if !initial.is_empty() {
                    self.push(phones, &format!("Y{initial}"))?;
                }
                for part in parts {
                    self.push(phones, &part)?;
                }
                return Ok(());
            }
        }
        let [onset, rhyme] = table.get(reading).ok_or_else(|| {
            invalid(format!(
                "Voice has no semantic reading for {}",
                syllable.reading
            ))
        })?;
        self.push(phones, onset)?;
        self.push(phones, &format!("{rhyme}{tone}"))?;
        if let Some(rule) = fusion {
            for symbol in &rule.phones {
                self.push(phones, symbol)?;
            }
        }
        Ok(())
    }
}

fn reading_base(reading: &str) -> String {
    reading
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .replace('ü', "v")
        .replace("u:", "v")
        .to_ascii_lowercase()
}

fn punctuation(surface: &str, language: Language) -> Option<&'static str> {
    let mut chars = surface.chars();
    let mark = crate::speech_frontend::punctuation_form(chars.next()?);
    if chars.next().is_some() {
        return None;
    }
    Some(match mark {
        ',' | '，' | '、' | ':' | '：' | ';' | '；' | '·' => ",",
        '.' | '。' | '．' => ".",
        '!' | '！' => "!",
        '?' | '？' => "?",
        '…' => "…",
        '-' | '－' | '–' | '—' => "-",
        '~' | '～' if language == Language::Cantonese => "-",
        '~' | '～' if language == Language::Mandarin => "…",
        _ => return None,
    })
}
