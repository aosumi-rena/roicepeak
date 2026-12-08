use super::{Language, Phone, Syllable, Words, invalid, punctuation, silence};
use crate::Result;
use std::{collections::HashMap, sync::OnceLock};
use unicode_normalization::UnicodeNormalization;

const PHRASE: u32 = 0x4000;
const CITATION: u32 = 0x8000;

pub fn tone_key(language: Language, code: u32) -> Option<String> {
    if !language.regional() || code >> 16 != language.token_id() {
        return None;
    }
    let mut value = code & 0xffff;
    if value < PHRASE {
        return (value <= 9).then(|| format!("L{value}"));
    }
    let kind = match value & 0xc000 {
        CITATION => 'C',
        PHRASE => 'D',
        _ => return None,
    };
    value &= 0x3fff;
    let mut digits = Vec::new();
    while value > 0 {
        let digit = value % 6;
        if digit == 0 || digits.len() == 5 {
            return None;
        }
        digits.push(char::from(b'0' + digit as u8));
        value /= 6;
    }
    (!digits.is_empty()).then(|| {
        std::iter::once(kind)
            .chain(digits.into_iter().rev())
            .collect()
    })
}

fn tone_code(language: Language, key: &str) -> Option<u32> {
    let value = if let Some(digits) = key.strip_prefix(['C', 'D']) {
        if digits.is_empty() || digits.len() > 5 {
            return None;
        }
        digits.bytes().try_fold(0, |value, b| {
            (b'1'..=b'5')
                .contains(&b)
                .then(|| 6 * value + u32::from(b - b'0'))
        })? + if key.starts_with('C') {
            CITATION
        } else {
            PHRASE
        }
    } else {
        let digit = key.strip_prefix('L')?.as_bytes();
        if digit.len() != 1 || !digit[0].is_ascii_digit() {
            return None;
        }
        u32::from(digit[0] - b'0')
    };
    Some(language.token_id() << 16 | value)
}

struct Lexicon {
    words: HashMap<&'static str, &'static str>,
    readings: HashMap<&'static str, (&'static str, usize, u32)>,
    longest: usize,
}

impl Lexicon {
    fn load(
        language: Language,
        words: &'static str,
        characters: &'static str,
        readings: &'static str,
    ) -> Self {
        let words: HashMap<_, _> = characters
            .lines()
            .chain(words.lines())
            .filter_map(|s| s.split_once('\t'))
            .collect();
        let longest = words.keys().map(|s| s.len()).max().unwrap_or(0);
        let readings = readings
            .lines()
            .map(|line| {
                let mut fields = line.split('\t');
                let name = fields.next().unwrap();
                let phones = fields.next().unwrap();
                let nucleus = fields.next().unwrap().parse().unwrap();
                let code = tone_code(language, fields.next().unwrap()).unwrap();
                (name, (phones, nucleus, code))
            })
            .collect();
        Self {
            words,
            readings,
            longest,
        }
    }

    fn syllable(&self, name: &str) -> Result<Syllable> {
        let &(phones, nucleus, code) = self
            .readings
            .get(name)
            .ok_or_else(|| invalid(format!("Unknown regional pronunciation {name:?}")))?;
        Ok(Syllable {
            reading: name.to_owned(),
            code,
            phones: phones
                .split_whitespace()
                .enumerate()
                .map(|(i, symbol)| Phone {
                    symbol: symbol.to_owned(),
                    nucleus: i == nucleus,
                })
                .collect(),
        })
    }

    fn prefix<'a>(&self, text: &'a str) -> Option<(&'a str, &str)> {
        let max = text.floor_char_boundary(text.len().min(self.longest));
        let prefix = &text[..max];
        std::iter::once(max)
            .chain(prefix.char_indices().rev().map(|(i, _)| i))
            .find_map(|i| self.words.get(&text[..i]).map(|&entry| (&text[..i], entry)))
    }
}

fn lexicon(language: Language) -> &'static Lexicon {
    macro_rules! table {
        ($name:literal) => {{
            static LEXICON: OnceLock<Lexicon> = OnceLock::new();
            LEXICON.get_or_init(|| {
                Lexicon::load(
                    language,
                    include_str!(concat!("../../assets/", $name, "-words.tsv")),
                    include_str!(concat!("../../assets/", $name, "-characters.tsv")),
                    include_str!(concat!("../../assets/", $name, "-syllables.tsv")),
                )
            })
        }};
    }
    match language {
        Language::Hokkien => table!("hokkien"),
        Language::Shanghainese => table!("shanghainese"),
        Language::Sichuanese => table!("sichuanese"),
        _ => unreachable!(),
    }
}

pub struct Entry(&'static str);

impl Entry {
    pub fn readings(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        let mut fields = self.0.split('\t');
        std::iter::from_fn(move || Some((fields.next()?, fields.next()?)))
    }

    pub fn estimated(&self) -> bool {
        self.readings()
            .next()
            .is_some_and(|(_, source)| source.starts_with("estimate:"))
    }

    pub fn partial(&self) -> bool {
        self.0
            .rsplit('\t')
            .next()
            .is_some_and(|f| f.starts_with('?'))
    }

    pub fn written_forms(&self) -> Option<(&'static str, impl Iterator<Item = &'static str>)> {
        let metadata = self
            .0
            .rsplit('\t')
            .next()?
            .trim_start_matches('?')
            .strip_prefix('@')?;
        let (status, headwords) = metadata.split_once('|')?;
        Some((status, headwords.split('|')))
    }
}

pub fn reading_matches<'a>(
    language: Language,
    candidate: &str,
    mut actual: impl Iterator<Item = &'a str>,
) -> bool {
    candidate.split_whitespace().all(|part| {
        actual.next().is_some_and(|value| {
            part == value
                || (language == Language::Hokkien
                    && tailo_key(part).is_some_and(|key| Some(key) == tailo_key(value)))
        })
    }) && actual.next().is_none()
}

fn roman_word(text: &str) -> Option<String> {
    text.split('-')
        .map(tailo_key)
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.join("-"))
}

pub fn entry(language: Language, text: &str) -> Option<Entry> {
    if language == Language::Cantonese {
        static EXTRA: OnceLock<HashMap<&str, &str>> = OnceLock::new();
        return EXTRA
            .get_or_init(|| {
                include_str!("../../assets/cantonese-characters.tsv")
                    .lines()
                    .filter_map(|line| line.split_once('\t'))
                    .collect()
            })
            .get(text)
            .copied()
            .map(Entry);
    }
    if !language.regional() {
        return None;
    }
    let words = &lexicon(language).words;
    words
        .get(text)
        .copied()
        .or_else(|| {
            if language == Language::Hokkien {
                words.get(roman_word(text)?.as_str()).copied()
            } else {
                None
            }
        })
        .map(Entry)
}

fn tailo_key(spelling: &str) -> Option<String> {
    let mut plain = String::new();
    let mut tone = None;
    for ch in spelling.chars().flat_map(char::to_lowercase).nfd() {
        let mark = match ch {
            '\u{0301}' => '2',
            '\u{0300}' => '3',
            '\u{0302}' => '5',
            '\u{030c}' => '6',
            '\u{0304}' => '7',
            '\u{030d}' => '8',
            '\u{030b}' => '9',
            'a'..='z' | '1'..='9' => {
                plain.push(ch);
                continue;
            }
            _ => return None,
        };
        if tone.replace(mark).is_some() {
            return None;
        }
    }
    let digit = plain.chars().last().filter(char::is_ascii_digit);
    if digit.is_some() {
        plain.pop();
    }
    if plain.is_empty()
        || !plain.bytes().all(|b| b.is_ascii_lowercase())
        || matches!((digit, tone), (Some(a), Some(b)) if a != b)
    {
        return None;
    }
    let written = tone.or(digit).unwrap_or_else(|| {
        if plain.ends_with(['p', 't', 'k', 'h']) {
            '4'
        } else {
            '1'
        }
    });
    plain.push(written);
    Some(plain)
}

pub(super) fn edited(language: Language, text: &str) -> Result<Vec<Syllable>> {
    let dictionary = lexicon(language);
    let text: String = text.to_lowercase().nfc().collect();
    if language == Language::Hokkien && text.contains("--") {
        return Err(invalid(
            "A light-tone reading requires a supported pronunciation",
        ));
    }
    let syllables = text
        .split(|ch: char| ch.is_whitespace() || (language == Language::Hokkien && ch == '-'))
        .filter(|s| !s.is_empty())
        .map(|s| {
            if language == Language::Hokkien {
                if let Some(key) = tailo_key(s) {
                    let mut syllable = dictionary.syllable(&key)?;
                    syllable.reading = s.to_owned();
                    return Ok(syllable);
                }
            }
            dictionary.syllable(s)
        })
        .collect::<Result<Vec<_>>>()?;
    if syllables.is_empty() || syllables.len() > 4096 {
        return Err(invalid("Expected a regional pronunciation"));
    }
    Ok(syllables)
}

fn delimiter(ch: char) -> bool {
    ch.is_whitespace() || "「」『』（）()《》〈〉【】〔〕“”‘’".contains(ch)
}

pub(super) fn scan(language: Language, text: &str) -> Result<Words> {
    let mut words = Vec::new();
    let dictionary = lexicon(language);
    let mut start = 0;
    while let Some(ch) = text[start..].chars().next() {
        let rest = &text[start..];
        if delimiter(ch) {
            start += ch.len_utf8();
            continue;
        }
        let (bytes, syllables) = if let Some(number) = super::numbers::scan(text, start) {
            let year = number.integer.len() == 4
                && number.fraction.is_empty()
                && !number.percent
                && rest[number.end..].starts_with('年')
                && !text[..start].trim_end().ends_with('第');
            let expanded = super::numbers::chinese_text(&number, year);
            let mut syllables = Vec::new();
            for glyph in expanded.chars() {
                let mut bytes = [0; 4];
                let head = glyph.encode_utf8(&mut bytes);
                let entry = dictionary
                    .words
                    .get(head as &str)
                    .ok_or_else(|| invalid(format!("No regional numeral reading for {glyph}")))?;
                syllables.extend(edited(language, entry.split('\t').next().unwrap())?);
            }
            (number.end, syllables)
        } else if punctuation(ch) {
            (ch.len_utf8(), vec![silence("pau")])
        } else if language == Language::Hokkien && !super::han(ch) {
            let end = rest
                .char_indices()
                .skip(1)
                .find(|(_, c)| delimiter(*c) || punctuation(*c) || super::han(*c))
                .map_or(rest.len(), |(i, _)| i);
            let spelling = &rest[..end];
            let key = roman_word(spelling);
            if !key
                .as_ref()
                .is_some_and(|key| dictionary.words.contains_key(key.as_str()))
            {
                return Err(invalid(format!(
                    "No Taiwanese Hokkien word reading for {spelling:?} at byte {start}"
                )));
            }
            (end, edited(language, spelling)?)
        } else if let Some((word, entry)) = dictionary.prefix(rest) {
            (
                word.len(),
                edited(language, entry.split('\t').next().unwrap())?,
            )
        } else {
            let end = rest
                .char_indices()
                .skip(1)
                .find(|(_, c)| delimiter(*c) || punctuation(*c) || super::han(*c))
                .map_or(rest.len(), |(i, _)| i);
            let syllables = edited(language, &rest[..end]).map_err(|_| {
                invalid(format!(
                    "No {} reading for {ch:?} at byte {start}",
                    language.name()
                ))
            })?;
            (end, syllables)
        };
        words.push((start..start + bytes, syllables));
        start += bytes;
    }
    Ok(words)
}
