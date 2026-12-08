use super::{Segment, alignment};
use roicepeak::{
    japanese::Analysis,
    phonemes::{Phone, Syllable, Token},
    speech_frontend::Language,
};
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DurationMode {
    Relative,
    Absolute,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct DurationState {
    pub mode: DurationMode,
    pub value: f64,
}
impl Default for DurationState {
    fn default() -> Self {
        Self {
            mode: DurationMode::Relative,
            value: 1.0,
        }
    }
}
impl DurationState {
    pub fn valid(self) -> bool {
        self.value.is_finite() && self.value >= 0.0
    }
    pub fn edited(self) -> bool {
        self != Self::default()
    }
    pub fn converted(self, mode: DurationMode, raw_seconds: f64) -> Option<Self> {
        if !raw_seconds.is_finite() || raw_seconds < 0.0 || !self.valid() {
            return None;
        }
        if self.mode == mode {
            return Some(self);
        }
        let value = match mode {
            DurationMode::Absolute => (self.value * raw_seconds).clamp(0.01, 10.0),
            DurationMode::Relative if raw_seconds > 0.0 => {
                (self.value / raw_seconds).clamp(0.5, 2.0)
            }
            DurationMode::Relative => 0.0,
        };
        Some(Self { mode, value })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PhoneState {
    pub symbol: String,
    pub nucleus: bool,
    pub stored_nucleus: bool,
    pub duration: DurationState,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MoraState {
    pub reading: String,
    pub code: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reading_accent: Option<std::num::NonZeroU32>,
    pub prediction_eligible: bool,
    pub accent_edited: bool,
    pub intonation_delta: f32,
    #[serde(default, skip_serializing_if = "roicepeak::syllable_pitch::automatic")]
    pub pitch_curve: roicepeak::syllable_pitch::Knots,
    pub phones: Vec<PhoneState>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WordState {
    pub surface: String,
    pub language: u32,
    pub pos: u32,
    pub pronunciation_edited: bool,
    pub morae: Vec<MoraState>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SentenceState {
    pub id: u64,
    #[serde(deserialize_with = "crate::app::native_origin::required_owner")]
    pub(crate) native_owner: Option<crate::app::native_origin::NativeOwner>,
    pub text: String,
    pub has_eos: bool,
    pub words: Vec<WordState>,
    pub word_positions: crate::app::sentence_edit::WordPositions,
    pub query: WordQueryState,
    #[serde(deserialize_with = "super::ssml::required")]
    pub ssml: Option<super::ssml::Pending>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct WordQueryState {
    pub text: String,
    pub raw: Vec<WordState>,
    pub pronunciation: Vec<WordState>,
    pub predicted: Vec<WordState>,
    pub controlled: Vec<WordState>,
}
impl WordQueryState {
    pub(crate) fn boundary_only(&self) -> bool {
        self.snapshots().iter().all(|words| {
            words.len() == 2
                && words.iter().zip([0x2000, 0x2001]).all(|(word, pos)| {
                    word.pos == pos
                        && word.language == 1
                        && word.surface.is_empty()
                        && word.morae.len() == 1
                        && word.morae[0].reading.is_empty()
                        && word.morae[0].phones.len() == 1
                        && word.morae[0].phones[0].symbol == "sil"
                })
        })
    }

    pub fn matches(&self, text: &str, words: &[WordState]) -> bool {
        self.text == text
            && self.controlled.len() == words.len()
            && words
                .iter()
                .zip(&self.controlled)
                .all(|(a, b)| a.matches_query(b))
    }
    pub fn snapshots(&self) -> [&Vec<WordState>; 4] {
        [
            &self.raw,
            &self.pronunciation,
            &self.predicted,
            &self.controlled,
        ]
    }
}
impl WordState {
    pub fn matches_query(&self, query: &Self) -> bool {
        self.surface == query.surface
            && self.language == query.language
            && self.morae.len() == query.morae.len()
            && self
                .morae
                .iter()
                .zip(&query.morae)
                .all(|(a, b)| a.reading == b.reading)
    }

    pub fn reading(&self) -> String {
        self.morae.iter().map(|m| m.reading.as_str()).collect()
    }
    pub fn has_duration_edits(&self) -> bool {
        self.morae
            .iter()
            .any(|m| m.phones.iter().any(|p| p.duration.edited()))
    }
    pub fn reset_duration(&mut self) {
        for mora in &mut self.morae {
            mora.reset_duration();
        }
    }
    pub fn reset_intonation(&mut self) {
        for mora in &mut self.morae {
            mora.intonation_delta = 0.0;
        }
    }
    pub fn reset_reading(&mut self, baseline: &Self) -> bool {
        if !self.pronunciation_edited && self.reading() == baseline.reading() {
            return false;
        }
        *self = baseline.clone();
        self.pronunciation_edited = false;
        true
    }
    pub fn accepts_reading(&self, saved: &Self, mixed: Option<Language>) -> bool {
        self.language == saved.language
            || (saved.pronunciation_edited
                && saved.language == Language::English.token_id()
                && self.surface == saved.surface
                && mixed.is_some_and(|base| {
                    self.language == base.token_id()
                        && base.english_loan_reading(&self.surface).is_some()
                }))
    }

    pub fn replace_reading(&mut self, baseline: &Self, token: &Token) -> bool {
        if self.language == token.language && self.same_pronunciation(&token.syllables) {
            return false;
        }
        if baseline.language == token.language && baseline.same_pronunciation(&token.syllables) {
            return self.reset_reading(baseline);
        }
        self.language = token.language;
        let predict = self.language == 1;
        self.morae = Self::from_token(token, &vec![predict; token.syllables.len()]).morae;
        if predict {
            for (index, mora) in self.morae.iter_mut().enumerate() {
                for phone in &mut mora.phones {
                    phone.stored_nucleus = false;
                }
                mora.code = if index == 0 {
                    roicepeak::phonemes::LOW
                } else {
                    roicepeak::phonemes::HIGH
                };
            }
        }
        self.pronunciation_edited = true;
        true
    }

    fn same_pronunciation(&self, syllables: &[Syllable]) -> bool {
        if self.language == 1 {
            return syllables
                .iter()
                .map(|syllable| syllable.reading.as_str())
                .collect::<String>()
                == self.reading();
        }
        self.morae.len() == syllables.len()
            && self.morae.iter().zip(syllables).all(|(stored, syllable)| {
                stored.code == syllable.code
                    && stored.phones.len() == syllable.phones.len()
                    && stored
                        .phones
                        .iter()
                        .zip(&syllable.phones)
                        .all(|(left, right)| {
                            left.symbol == right.symbol && left.nucleus == right.nucleus
                        })
            })
    }
    fn from_token(token: &Token, predict: &[bool]) -> Self {
        Self {
            surface: token.text.clone(),
            language: token.language,
            pos: token.pos,
            pronunciation_edited: false,
            morae: token
                .syllables
                .iter()
                .zip(predict)
                .map(|(s, eligible)| MoraState {
                    reading: s.reading.clone(),
                    code: s.code,
                    reading_accent: None,
                    prediction_eligible: *eligible,
                    accent_edited: false,
                    intonation_delta: 0.0,
                    pitch_curve: [0; 3],
                    phones: s
                        .phones
                        .iter()
                        .map(|p| PhoneState {
                            symbol: p.symbol.clone(),
                            nucleus: p.nucleus,
                            stored_nucleus: p.nucleus,
                            duration: DurationState::default(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
    pub(crate) fn token(&self) -> Token {
        Token {
            text: self.surface.clone(),
            language: self.language,
            pos: self.pos,
            syllables: self
                .morae
                .iter()
                .map(|m| Syllable {
                    reading: m.reading.clone(),
                    code: m.code,
                    phones: m
                        .phones
                        .iter()
                        .map(|p| Phone {
                            symbol: p.symbol.clone(),
                            nucleus: p.nucleus,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
    pub fn manual(&self) -> bool {
        self.pronunciation_edited
            || self.morae.iter().any(|m| {
                m.accent_edited
                    || m.pitch_curve != [0; 3]
                    || m.intonation_delta != 0.0
                    || m.phones.iter().any(|p| p.duration.edited())
            })
    }
}
impl MoraState {
    pub(crate) fn authored_code(&self) -> u32 {
        if self.accent_edited {
            self.code
        } else {
            self.reading_accent.map_or(self.code, |code| code.get())
        }
    }

    pub fn duration_mode(&self, language: u32) -> Option<DurationMode> {
        self.phones
            .iter()
            .find(|p| duration_phone(language, &p.symbol, p.nucleus))
            .map(|p| p.duration.mode)
    }
    pub fn duration_value(&self, language: u32) -> Option<f64> {
        self.phones
            .iter()
            .rev()
            .find(|p| duration_phone(language, &p.symbol, p.nucleus))
            .map(|p| p.duration.value)
    }
    pub fn first_duration(&self, language: u32) -> Option<DurationState> {
        self.phones
            .iter()
            .find(|p| duration_phone(language, &p.symbol, p.nucleus))
            .map(|p| p.duration)
    }
    pub fn set_duration(&mut self, language: u32, value: DurationState) {
        for phone in &mut self.phones {
            if duration_phone(language, &phone.symbol, phone.nucleus) {
                phone.duration = value;
            }
        }
    }
    pub fn set_duration_value(&mut self, language: u32, value: f64) {
        for phone in &mut self.phones {
            if duration_phone(language, &phone.symbol, phone.nucleus) {
                phone.duration.value = value;
            }
        }
    }
    pub fn reset_duration(&mut self) {
        for phone in &mut self.phones {
            phone.duration = DurationState::default();
        }
    }
}
pub fn duration_phone(language: u32, symbol: &str, nucleus: bool) -> bool {
    matches!(symbol, "cl" | "sil" | "pau")
        || if language == 1 {
            matches!(symbol, "a" | "i" | "u" | "e" | "o" | "N")
        } else {
            nucleus
        }
}
fn boundaries(pos: u32) -> bool {
    matches!(pos, 0x2000 | 0x2001)
}
fn ordinary(words: &[WordState]) -> Vec<usize> {
    words
        .iter()
        .enumerate()
        .filter_map(|(i, w)| (!boundaries(w.pos)).then_some(i))
        .collect()
}
pub fn from_analysis(analysis: &Analysis) -> Result<Vec<WordState>, String> {
    if analysis.tokens.len() != analysis.predict.len()
        || analysis
            .tokens
            .iter()
            .zip(&analysis.predict)
            .any(|(token, predict)| token.syllables.len() != predict.len())
    {
        return Err("Analysis prediction eligibility dimensions differ from its moras".into());
    }
    Ok(analysis
        .tokens
        .iter()
        .zip(&analysis.predict)
        .map(|(token, predict)| WordState::from_token(token, predict))
        .collect())
}
pub fn matching_words<'a>(
    saved: &'a [WordState],
    fresh: &[WordState],
    mixed: Option<Language>,
) -> Result<Vec<Option<&'a WordState>>, String> {
    let mut matched = vec![None; fresh.len()];
    if saved.is_empty() {
        return Ok(matched);
    }
    let oi = ordinary(saved);
    let ni = ordinary(fresh);
    let changes = alignment::align(
        &oi.iter()
            .map(|i| saved[*i].surface.as_str())
            .collect::<Vec<_>>(),
        &ni.iter()
            .map(|i| fresh[*i].surface.as_str())
            .collect::<Vec<_>>(),
    )?;
    for change in changes {
        if change.kind != 0 {
            continue;
        }
        let (Some(a), Some(b)) = (change.old, change.new) else {
            continue;
        };
        if fresh[ni[b]].accepts_reading(&saved[oi[a]], mixed) {
            matched[ni[b]] = Some(&saved[oi[a]]);
        }
    }
    Ok(matched)
}
pub fn with_saved_readings(
    lexicon: &roicepeak::rnni::SemanticLexicon,
    language: roicepeak::speech_frontend::Language,
    text: &str,
    saved: &[WordState],
) -> Result<Option<Analysis>, String> {
    if language == Language::Japanese
        || !saved.iter().any(|w| {
            w.manual()
                && (Language::from_token_id(w.language) == Some(Language::English)
                    || (matches!(language, Language::Cantonese | Language::Mandarin)
                        && Language::from_token_id(w.language) == Some(language)))
        })
    {
        return Ok(None);
    }
    let native = language
        .analyze_semantic(text, None)
        .map_err(|e| e.to_string())?;
    let words = from_analysis(&native)?;
    let matched = matching_words(saved, &words, None)?;
    lexicon
        .adapt_readings(language, native, |i| {
            matched[i].is_some_and(WordState::manual)
        })
        .map(Some)
        .map_err(|e| e.to_string())
}
pub fn pronunciation_query(
    raw: &Analysis,
    fresh: &[WordState],
    matched: &[Option<&WordState>],
) -> (Analysis, Vec<WordState>) {
    let mut pronunciation = fresh.to_vec();
    let mut tokens: Vec<_> = fresh.iter().map(WordState::token).collect();
    let mut predict = raw.predict.clone();
    for (index, prior) in matched.iter().enumerate() {
        if let Some(old) = prior
            && old.pronunciation_edited
        {
            pronunciation[index].language = old.language;
            pronunciation[index].morae = old.morae.clone();
            pronunciation[index].pronunciation_edited = true;
            for mora in &mut pronunciation[index].morae {
                mora.code = mora.authored_code();
            }
            tokens[index] = pronunciation[index].token();
            predict[index] = old
                .morae
                .iter()
                .map(|m| m.prediction_eligible && !m.accent_edited)
                .collect();
        }
    }
    if tokens
        .iter()
        .zip(fresh)
        .any(|(t, w)| t.language != w.language)
    {
        roicepeak::speech_frontend::attach_english_punctuation(&mut tokens);
        for (word, token) in pronunciation.iter_mut().zip(&tokens) {
            word.language = token.language;
        }
    }
    (
        Analysis {
            tokens,
            input_ranges: raw.input_ranges.clone(),
            input_text: raw.input_text.clone(),
            normalization_exclusions: raw.normalization_exclusions.clone(),
            predict,
        },
        pronunciation,
    )
}
pub fn token_signature(analysis: &Analysis) -> Result<Vec<u8>, String> {
    serde_json::to_vec(&from_analysis(analysis)?).map_err(|e| e.to_string())
}
pub fn reconcile(
    saved: &[WordState],
    fresh: &[WordState],
    mixed: Option<Language>,
) -> Result<Vec<WordState>, String> {
    let oi = ordinary(saved);
    let ni = ordinary(fresh);
    let changes = alignment::align(
        &oi.iter()
            .map(|i| saved[*i].surface.as_str())
            .collect::<Vec<_>>(),
        &ni.iter()
            .map(|i| fresh[*i].surface.as_str())
            .collect::<Vec<_>>(),
    )?;
    let mut output = fresh.to_vec();
    for change in changes {
        if change.kind > 1 {
            continue;
        }
        let (Some(a), Some(b)) = (change.old, change.new) else {
            continue;
        };
        retain(&saved[oi[a]], &mut output[ni[b]], mixed);
    }
    for out in &mut output {
        if boundaries(out.pos) {
            if let Some(old) = saved.iter().find(|old| old.pos == out.pos) {
                retain(old, out, None);
            }
        }
    }
    Ok(output)
}
fn retain(old: &WordState, new: &mut WordState, mixed: Option<Language>) {
    let same = old.surface == new.surface
        && old.language == new.language
        && old.morae.len() == new.morae.len()
        && old
            .morae
            .iter()
            .zip(&new.morae)
            .all(|(a, b)| a.reading == b.reading);
    if same {
        let mut kept = old.clone();
        kept.pos = new.pos;
        kept.language = new.language;
        for (a, b) in kept.morae.iter_mut().zip(&new.morae) {
            if kept.pronunciation_edited
                && kept.language == 1
                && a.prediction_eligible
                && a.reading_accent.is_none()
            {
                a.reading_accent = std::num::NonZeroU32::new(a.code);
            }
            if !a.accent_edited && (!kept.pronunciation_edited || kept.language == 1) {
                a.code = b.code;
            }
        }
        *new = kept;
    } else if old.surface == new.surface
        && old.pronunciation_edited
        && new.accepts_reading(old, mixed)
    {
        *new = old.clone();
    }
}
pub fn projected_codes(words: &[WordState], segments: &[Segment]) -> Vec<WordState> {
    let mut words = words.to_vec();
    for segment in segments {
        if segment.nucleus {
            if let Some(mora) = words
                .get_mut(segment.token)
                .and_then(|word| word.morae.get_mut(segment.mora))
            {
                mora.code = segment.accent_code;
            }
        }
    }
    words
}
pub fn project(words: &[WordState], segments: &mut [Segment]) {
    for segment in segments {
        if let Some(m) = words
            .get(segment.token)
            .and_then(|w| w.morae.get(segment.mora))
        {
            segment.accent_edited = m.accent_edited;
            segment.intonation_delta = m.intonation_delta;
            segment.pitch_curve = m.pitch_curve;
            segment.high = m.code == roicepeak::phonemes::HIGH;
            segment.accent_code = m.code;
            segment.intonation = m.intonation_delta + segment.raw_query_intonation;
            if let Some(p) = m.phones.get(segment.phone) {
                segment.duration_edit = p.duration;
            }
        }
    }
}
