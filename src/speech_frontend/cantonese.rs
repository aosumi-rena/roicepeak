use super::{Language, Syllable, Words, english_loan_words, numbers, phone, silence};
use crate::{Result, invalid};
use std::ops::Range;
use std::{collections::HashMap, sync::OnceLock};

struct Lexicon {
    entries: HashMap<&'static str, &'static str>,
    lengths: HashMap<char, usize>,
}

pub(crate) fn lookup(text: &str) -> Option<(&str, &'static str)> {
    lookup_with(text, None)
}

fn lookup_with<'a>(
    text: &'a str,
    loan_reading: Option<&dyn Fn(&str) -> bool>,
) -> Option<(&'a str, &'static str)> {
    static LEXICON: OnceLock<Lexicon> = OnceLock::new();
    let lexicon = LEXICON.get_or_init(|| {
        let entries: HashMap<_, _> = include_str!("../../assets/jyutping.tsv")
            .lines()
            .chain(include_str!("../../assets/jyutping-expressions.tsv").lines())
            .filter_map(|line| line.split_once('\t'))
            .collect();
        let mut lengths = HashMap::<_, usize>::new();
        for word in entries.keys() {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                let length = lengths.entry(first).or_default();
                *length = (*length).max(chars.count() + 1);
            }
        }
        Lexicon { entries, lengths }
    });
    let first = folded(text.chars().next()?);
    let length = lexicon.lengths.get(&first).copied().unwrap_or(1);
    let mut key = String::new();
    let mut matched = None;
    for (offset, ch) in text.char_indices().take(length) {
        let last = folded(ch);
        key.push(last);
        let end = offset + ch.len_utf8();
        if let Some(&reading) = lexicon.entries.get(key.as_str()) {
            let next = text[end..].chars().next();
            if !(last.is_ascii_alphanumeric() && next.is_some_and(super::english::continues_word))
                && loan_reading.is_none_or(|accept| {
                    !key.bytes().any(|b| b.is_ascii_alphabetic()) || accept(reading)
                })
            {
                matched = Some((&text[..end], reading));
            }
        }
    }
    matched.or_else(|| {
        let ch = &text[..text.chars().next()?.len_utf8()];
        let (reading, _) = super::regional::entry(Language::Cantonese, ch)?
            .readings()
            .next()?;
        Some((ch, reading))
    })
}

fn folded(ch: char) -> char {
    super::english::ascii_form(ch).to_ascii_lowercase()
}

pub(super) fn words(text: &str) -> Result<Words> {
    scan(text, None)
}

pub(super) fn scan(text: &str, english_words: Option<&mut Vec<usize>>) -> Result<Words> {
    scan_with(text, english_words, None)
}

pub(crate) fn loan_words(
    text: &str,
    syllables: &[Syllable],
    supported: impl Fn(&Syllable) -> bool,
) -> Result<Option<Vec<(Range<usize>, Vec<Syllable>, Language)>>> {
    if !text.chars().any(|ch| folded(ch).is_ascii_alphabetic()) || syllables.iter().all(&supported)
    {
        return Ok(None);
    }
    if let Some(words) = english_loan_words(text) {
        return Ok(Some(
            words
                .into_iter()
                .map(|(r, s)| (r, s, Language::English))
                .collect(),
        ));
    }
    let mut english = Vec::new();
    let accept = |r: &str| {
        edit_reading(r).is_some_and(|reading| {
            !reading.is_empty()
                && reading.iter().all(&supported)
                && syllables.windows(reading.len()).any(|span| {
                    span.iter()
                        .zip(&reading)
                        .all(|(old, new)| old.reading == new.reading)
                })
        })
    };
    let words = scan_with(text, Some(&mut english), Some(&accept))?;
    if english.is_empty() {
        return Ok(None);
    }
    let mut english = english.into_iter().peekable();
    let parts = words
        .into_iter()
        .enumerate()
        .map(|(i, (range, syllables))| {
            let lang = if english.next_if_eq(&i).is_some() {
                Language::English
            } else {
                Language::Cantonese
            };
            (range, syllables, lang)
        })
        .collect();
    Ok(Some(parts))
}

fn scan_with(
    text: &str,
    mut english_words: Option<&mut Vec<usize>>,
    loan_reading: Option<&dyn Fn(&str) -> bool>,
) -> Result<Words> {
    let mut words = Vec::new();
    let mut start = 0;
    while let Some(ch) = text[start..].chars().next() {
        let rest = &text[start..];
        let mut end = start + ch.len_utf8();
        if ch.is_whitespace()
            || english_words.is_some()
                && matches!(
                    ch,
                    '"' | '\''
                        | '“'
                        | '”'
                        | '‘'
                        | '’'
                        | '「'
                        | '」'
                        | '『'
                        | '』'
                        | '《'
                        | '》'
                        | '〈'
                        | '〉'
                        | '('
                        | ')'
                        | '（'
                        | '）'
                        | '['
                        | ']'
                        | '【'
                        | '】'
                )
        {
            start = end;
            continue;
        }
        if let Some((word, reading)) = lookup_with(rest, loan_reading) {
            end = start + word.len();
            let syllables = edit_reading(reading)
                .ok_or_else(|| invalid(format!("Invalid dictionary pronunciation for {word}")))?;
            if word.chars().count() == 1 || word.chars().any(|ch| folded(ch).is_ascii_alphabetic())
            {
                words.push((start..end, syllables));
            } else {
                for ((offset, ch), syllable) in word.char_indices().zip(syllables) {
                    let from = start + offset;
                    words.push((from..from + ch.len_utf8(), vec![syllable]));
                }
            }
        } else if ch.is_ascii_alphabetic()
            && let Some((length, syllable)) = explicit(rest)
        {
            end = start + length;
            words.push((start..end, vec![syllable]));
        } else if let Some(indices) = english_words.as_deref_mut()
            && let Some((length, syllables)) = super::english::embedded_word(text, start)
            && !rest[length..].starts_with(|c: char| folded(c).is_ascii_digit())
        {
            indices.push(words.len());
            end = start + length;
            words.push((start..end, syllables));
        } else if ch.is_ascii_alphabetic() {
            return Err(invalid(format!(
                "Expected tone-numbered Jyutping at byte {start}"
            )));
        } else if let Some((length, reading)) = english_words
            .as_ref()
            .and_then(|_| numbers::date_or_fraction(text, start))
            .or_else(|| super::clock::cantonese(rest))
        {
            end = start + length;
            let syllables = self::words(&reading)?
                .into_iter()
                .flat_map(|(_, syllables)| syllables)
                .collect();
            words.push((start..end, syllables));
        } else if let Some(number) = numbers::scan(text, start) {
            end = start + number.end;
            let year = number.integer.len() == 4
                && number.fraction.is_empty()
                && !number.percent
                && text[start..end].chars().count() == 4
                && !text[..start].trim_end().ends_with('第')
                && text[end..].starts_with('年');
            let expanded = numbers::chinese_text(&number, year);
            let mut syllables = Vec::new();
            for ch in expanded.chars() {
                let mut bytes = [0; 4];
                let unit = ch.encode_utf8(&mut bytes);
                let (_, syllable) = lookup(unit)
                    .and_then(|(_, reading)| explicit(reading))
                    .ok_or_else(|| invalid(format!("No Cantonese numeral reading for {ch}")))?;
                syllables.push(syllable);
            }
            words.push((start..end, syllables));
        } else if ch.is_alphanumeric() {
            return Err(invalid(format!(
                "No Cantonese reading for {ch} at byte {start}"
            )));
        } else {
            words.push((start..end, vec![silence("pau")]));
        }
        start = end;
    }
    Ok(words)
}

fn explicit(text: &str) -> Option<(usize, Syllable)> {
    let base_len = text.bytes().take_while(u8::is_ascii_alphabetic).count();
    let tone = *text.as_bytes().get(base_len)?;
    if !(b'1'..=b'6').contains(&tone) {
        return None;
    }
    let end = base_len + 1;
    let reading = text[..end].to_ascii_lowercase();
    let base = &reading[..base_len];
    let (onset, final_part) = if matches!(base, "m" | "ng") {
        (None, base)
    } else {
        const ONSETS: [(&str, &str); 19] = [
            ("gw", "kw"),
            ("kw", "kwh"),
            ("ng", "N"),
            ("b", "p"),
            ("p", "ph"),
            ("m", "m"),
            ("f", "f"),
            ("d", "t"),
            ("t", "th"),
            ("n", "n"),
            ("l", "l"),
            ("g", "k"),
            ("k", "kh"),
            ("h", "h"),
            ("w", "w"),
            ("z", "ts"),
            ("c", "tsh"),
            ("s", "s"),
            ("j", "j"),
        ];
        ONSETS
            .iter()
            .find_map(|&(initial, symbol)| {
                base.strip_prefix(initial).map(|rest| (Some(symbol), rest))
            })
            .unwrap_or((None, base))
    };
    let (nucleus, coda) = rhyme(final_part, onset)?;
    let mut phones = Vec::with_capacity(3);
    if let Some(symbol) = onset {
        phones.push(phone(symbol, false));
    }
    phones.push(phone(nucleus, true));
    if let Some(symbol) = coda {
        phones.push(phone(symbol, false));
    }
    Some((
        end,
        Syllable {
            reading,
            code: 0x5000 + u32::from(tone - b'0'),
            phones,
        },
    ))
}

fn rhyme(final_part: &str, onset: Option<&str>) -> Option<(&'static str, Option<&'static str>)> {
    if matches!(onset, None | Some("h")) {
        match final_part {
            "m" => return Some(("m=", None)),
            "ng" => return Some(("N=", None)),
            _ => {}
        }
    }
    let vowel = ["aa", "oe", "eo", "yu", "a", "e", "i", "o", "u"]
        .into_iter()
        .find(|vowel| final_part.starts_with(vowel))?;
    let ending = &final_part[vowel.len()..];
    let nucleus = match (vowel, ending) {
        ("aa", _) => "a",
        ("a", _) => "6",
        ("e", "i") => "e",
        ("e", _) => "E",
        ("i", "ng" | "k") => "I",
        ("i", "" | "u" | "m" | "n" | "p" | "t") => "i",
        ("o", "u") => "o",
        ("o", "" | "i" | "n" | "ng" | "t" | "k") => "O",
        ("u", "ng" | "k") => "U",
        ("u", "" | "i" | "m" | "n" | "p" | "t") => "u",
        ("oe", "" | "n" | "ng" | "t" | "k") => "9",
        ("eo", "i" | "n" | "t") => "8",
        ("yu", "" | "n" | "t") => "y",
        _ => return None,
    };
    let coda = match ending {
        "" => None,
        "i" => Some(":i"),
        "u" => Some(":u"),
        "m" => Some(":m"),
        "n" => Some(":n"),
        "ng" => Some(":N"),
        "p" => Some(":p_}"),
        "t" => Some(":t_}"),
        "k" => Some(":k_}"),
        _ => return None,
    };
    Some((nucleus, coda))
}

pub(super) fn edit_reading(text: &str) -> Option<Vec<Syllable>> {
    let mut syllables = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let (length, syllable) = explicit(rest)?;
        syllables.push(syllable);
        rest = rest[length..].trim_start();
    }
    (!syllables.is_empty()).then_some(syllables)
}

pub(super) fn format_reading(syllables: &[Syllable]) -> String {
    syllables
        .iter()
        .map(|syllable| {
            if (0x5001..=0x5006).contains(&syllable.code) {
                let base = syllable
                    .reading
                    .trim_end_matches(|ch: char| ch.is_ascii_digit());
                format!("{base}{}", syllable.code - 0x5000)
            } else {
                syllable.reading.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
