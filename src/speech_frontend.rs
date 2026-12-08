mod cantonese;
mod clock;
mod english;
mod mandarin;
mod numbers;
pub mod regional;

pub(crate) use cantonese::{loan_words as cantonese_loan_words, lookup as cantonese_entry};

use crate::{
    Result,
    frontend::{Tagger, UserDictionary},
    invalid,
    japanese::{self, Analysis},
    phonemes::{NONE, Phone, Syllable, Token},
};
use std::{collections::HashMap, ops::Range};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Japanese,
    Mandarin,
    English,
    Cantonese,
    Hokkien,
    Shanghainese,
    Sichuanese,
}

impl Language {
    pub const ALL: [Self; 7] = [
        Self::Japanese,
        Self::Mandarin,
        Self::English,
        Self::Cantonese,
        Self::Hokkien,
        Self::Shanghainese,
        Self::Sichuanese,
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "japanese" => Some(Self::Japanese),
            "mandarin" => Some(Self::Mandarin),
            "english" => Some(Self::English),
            "cantonese" => Some(Self::Cantonese),
            "hokkien" | "nan-TW" => Some(Self::Hokkien),
            "shanghainese" | "wuu-CN-x-shanghai" => Some(Self::Shanghainese),
            "sichuanese" | "cmn-CN-x-chengdu" => Some(Self::Sichuanese),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Japanese => "japanese",
            Self::Mandarin => "mandarin",
            Self::English => "english",
            Self::Cantonese => "cantonese",
            Self::Hokkien => "hokkien",
            Self::Shanghainese => "shanghainese",
            Self::Sichuanese => "sichuanese",
        }
    }

    pub fn regional(self) -> bool {
        matches!(self, Self::Hokkien | Self::Shanghainese | Self::Sichuanese)
    }

    pub fn from_token_id(id: u32) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|language| language.token_id() == id)
    }

    pub fn initialism_len(self, text: &str) -> Option<usize> {
        match self {
            Self::English => english::initialism_len(text),
            _ => None,
        }
    }

    pub fn honorific_len(self, text: &str) -> Option<usize> {
        match self {
            Self::English => english::honorific(text).map(|(length, _)| length),
            _ => None,
        }
    }

    pub(crate) fn model_word(self, text: &str) -> String {
        if text.is_ascii() {
            return text.to_owned();
        }
        let normalize = match self {
            Self::Japanese | Self::Hokkien | Self::Shanghainese | Self::Sichuanese => false,
            Self::English => true,
            Self::Mandarin | Self::Cantonese => {
                numbers::scan(text, 0).is_some_and(|number| number.end == text.len())
            }
        };
        if normalize {
            text.chars()
                .map(|ch| match ch {
                    '\u{2212}' => '-',
                    '\u{2019}' => '\'',
                    _ => english::ascii_form(ch),
                })
                .collect()
        } else {
            text.to_owned()
        }
    }

    pub fn format_reading(self, syllables: &[Syllable]) -> String {
        match self {
            Self::Japanese => syllables
                .iter()
                .map(|syllable| syllable.reading.as_str())
                .collect(),
            Self::Mandarin => mandarin::format_reading(syllables),
            Self::English => english::format_reading(syllables),
            Self::Cantonese => cantonese::format_reading(syllables),
            Self::Hokkien | Self::Shanghainese | Self::Sichuanese => syllables
                .iter()
                .map(|s| s.reading.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        }
    }

    pub fn edit_reading(self, text: &str) -> Result<Vec<Syllable>> {
        match self {
            Self::Japanese => japanese::edit_reading(text),
            Self::Hokkien | Self::Shanghainese | Self::Sichuanese => regional::edited(self, text),
            Self::Cantonese => cantonese::edit_reading(text)
                .ok_or_else(|| invalid("Invalid Jyutping pronunciation")),
            Self::Mandarin => {
                mandarin::edit_reading(text).ok_or_else(|| invalid("Invalid pinyin pronunciation"))
            }
            Self::English => {
                english::edit_reading(text).ok_or_else(|| invalid("Invalid ARPAbet pronunciation"))
            }
        }
    }

    pub fn english_loan_reading(self, text: &str) -> Option<Vec<Syllable>> {
        if !matches!(self, Self::Mandarin | Self::Cantonese) {
            return None;
        }
        let (end, syllables) = english::embedded_word(text, 0)?;
        (end == text.len()).then_some(syllables)
    }

    pub fn token_id(self) -> u32 {
        match self {
            Self::Japanese => 1,
            Self::Mandarin => 2,
            Self::English => 3,
            Self::Cantonese => 4,
            Self::Hokkien => 5,
            Self::Shanghainese => 6,
            Self::Sichuanese => 7,
        }
    }

    pub fn analyze(
        self,
        text: &str,
        tagger: Option<(&Tagger, &UserDictionary)>,
    ) -> Result<Analysis> {
        self.analyze_inner(text, tagger, false, None)
    }

    pub fn analyze_semantic(
        self,
        text: &str,
        tagger: Option<(&Tagger, &UserDictionary)>,
    ) -> Result<Analysis> {
        self.analyze_inner(text, tagger, true, None)
    }

    pub(crate) fn mandarin_with_readings(
        text: &str,
        readings: &HashMap<usize, &str>,
    ) -> Result<Analysis> {
        Self::Mandarin.analyze_inner(text, None, true, Some(readings))
    }

    fn analyze_inner(
        self,
        text: &str,
        tagger: Option<(&Tagger, &UserDictionary)>,
        mixed_english: bool,
        readings: Option<&HashMap<usize, &str>>,
    ) -> Result<Analysis> {
        if self == Self::Japanese {
            let (tagger, user) = tagger.ok_or_else(|| invalid("Japanese dictionary required"))?;
            let exclusions = tagger.normalization_exclusions(text, Some(user))?;
            let normalized = japanese::normalize_excluding(text, &exclusions)?;
            let mut analysis = japanese::analyze(&tagger.parse_with_user(&normalized, user)?)?;
            analysis.input_text = Some(normalized);
            analysis.normalization_exclusions = exclusions;
            return Ok(analysis);
        }
        if text.len() > 65_536 {
            return Err(invalid("Sentence is too long"));
        }
        let mut english_words = Vec::new();
        let mark_english = mixed_english.then_some(&mut english_words);
        let words = match self {
            Self::English if mixed_english => english::semantic_words(text),
            Self::English => english::words(text),
            Self::Mandarin => mandarin::scan(text, mark_english, readings),
            Self::Cantonese => cantonese::scan(text, mark_english)?,
            Self::Hokkien | Self::Shanghainese | Self::Sichuanese => regional::scan(self, text)?,
            Self::Japanese => unreachable!(),
        };
        if words.len() > 4094 {
            return Err(invalid("Sentence has too many words"));
        }
        let mut tokens = vec![boundary(0x2000)];
        let mut input_ranges = vec![None];
        let mut english_words = english_words.into_iter().peekable();
        for (index, (range, syllables)) in words.into_iter().enumerate() {
            let punctuation = syllables[0].phones[0].symbol == "pau";
            tokens.push(Token {
                text: text[range.clone()].to_owned(),
                language: if english_words.next_if_eq(&index).is_some() {
                    Self::English.token_id()
                } else {
                    self.token_id()
                },
                pos: if punctuation { 0x100b } else { 0x1017 },
                syllables,
            });
            input_ranges.push(Some(range));
        }
        tokens.push(boundary(0x2001));
        input_ranges.push(None);
        if mixed_english && matches!(self, Self::Mandarin | Self::Cantonese) {
            attach_english_punctuation(&mut tokens);
        }
        let predict = tokens
            .iter()
            .map(|token| vec![false; token.syllables.len()])
            .collect();
        Ok(Analysis {
            tokens,
            input_ranges,
            input_text: Some(text.to_owned()),
            normalization_exclusions: Default::default(),
            predict,
        })
    }
}

type Word = (Range<usize>, Vec<Syllable>);
type Words = Vec<Word>;

pub fn attach_english_punctuation(tokens: &mut [Token]) {
    let ascii_mark = |token: &Token| {
        matches!(token.text.as_str(), "." | "," | "!" | "?" | ":" | ";")
            && token.syllables.len() == 1
            && token.syllables[0].phones.len() == 1
            && token.syllables[0].phones[0].symbol == "pau"
    };
    let english = Language::English.token_id();
    let mut after_english = tokens
        .iter()
        .find(|token| !token.text.is_empty() && !ascii_mark(token))
        .is_some_and(|token| token.language == english);
    for token in tokens {
        if token.text.is_empty() {
            continue;
        }
        if ascii_mark(token) {
            if after_english {
                token.language = english;
            }
        } else {
            after_english = token.language == english;
        }
    }
}

fn english_loan_words(text: &str) -> Option<Words> {
    let mut words = Vec::new();
    let mut start = 0;
    while let Some(ch) = text[start..].chars().next() {
        if ch.is_whitespace() {
            start += ch.len_utf8();
            continue;
        }
        let (length, syllables) = english::embedded_word(text, start)?;
        let end = start + length;
        words.push((start..end, syllables));
        start = end;
    }
    (!words.is_empty()).then_some(words)
}

pub(crate) fn spoken_number(
    language: Language,
    text: &str,
    ordinal: bool,
    before_year: bool,
) -> Option<String> {
    if matches!(language, Language::Mandarin | Language::Cantonese)
        && let Some((end, reading)) = numbers::date_or_fraction(text, 0)
        && end == text.len()
    {
        return Some(reading);
    }
    if language == Language::Mandarin
        && let Some((end, reading)) = clock::mandarin(text)
        && end == text.len()
    {
        return Some(reading);
    }
    let number = numbers::scan(text, 0)?;
    if number.end != text.len() {
        return None;
    }
    let year = before_year
        && !ordinal
        && number.integer.len() == 4
        && text.chars().count() == 4
        && number.fraction.is_empty()
        && !number.percent;
    Some(numbers::chinese_text(&number, year))
}

fn boundary(pos: u32) -> Token {
    Token {
        text: String::new(),
        language: Language::Japanese.token_id(),
        pos,
        syllables: vec![silence("sil")],
    }
}

fn silence(symbol: &str) -> Syllable {
    Syllable {
        reading: String::new(),
        code: NONE,
        phones: vec![phone(symbol, false)],
    }
}

fn phone(symbol: &str, nucleus: bool) -> Phone {
    Phone {
        symbol: symbol.to_owned(),
        nucleus,
    }
}

pub(crate) fn punctuation_form(ch: char) -> char {
    match ch {
        '︐' | '﹐' => ',',
        '︑' | '﹑' | '､' => '、',
        '︒' | '｡' => '。',
        '﹒' => '.',
        '︓' | '﹕' => ':',
        '︔' | '﹔' => ';',
        '︕' | '﹗' => '!',
        '︖' | '﹖' => '?',
        '︙' => '…',
        '︱' | '﹘' => '—',
        '︲' => '–',
        '﹣' => '-',
        _ => ch,
    }
}

pub(crate) fn han(c: char) -> bool {
    matches!(c, '〇' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{3347f}')
}

fn punctuation(ch: char) -> bool {
    ",.!?;:…—，。！？、；：".contains(punctuation_form(ch))
}
