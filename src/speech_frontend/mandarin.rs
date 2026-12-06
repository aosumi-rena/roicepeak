use super::{Syllable, Words, numbers, phone, punctuation, silence};
use pinyin::ToPinyin;
use std::{collections::HashMap, sync::OnceLock};

mod erhua;

fn lexicon() -> &'static HashMap<&'static str, &'static str> {
    static LEXICON: OnceLock<HashMap<&str, &str>> = OnceLock::new();
    LEXICON.get_or_init(|| {
        include_str!("../../assets/pinyin-phrases.tsv")
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .collect()
    })
}

fn word_reading(word: &str) -> Option<&'static str> {
    static WORDS: OnceLock<Vec<(&str, &str)>> = OnceLock::new();
    let words = WORDS.get_or_init(|| {
        include_str!("../../assets/mandarin-words.tsv")
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .collect()
    });
    words
        .binary_search_by_key(&word, |entry| entry.0)
        .ok()
        .map(|index| words[index].1)
}

fn phrases<'a>(
    text: &'a str,
    characters: &'a [(usize, char)],
    index: usize,
) -> impl Iterator<Item = (usize, usize, &'static str)> + 'a {
    [4, 3, 2].into_iter().filter_map(move |len| {
        let &(last, ch) = characters.get(index + len - 1)?;
        let end = last + ch.len_utf8();
        let word = &text[characters[index].0..end];
        let general = word_reading(word);
        let reading = general
            .filter(|parts| parts.split_ascii_whitespace().any(|part| part == "r5"))
            .or_else(|| lexicon().get(word).copied())
            .or(general)?;
        Some((len, end, reading))
    })
}

fn starts_er_word(text: &str, characters: &[(usize, char)], index: usize) -> bool {
    phrases(text, characters, index)
        .find(|(_, _, reading)| reading.starts_with("er2 "))
        .is_some_and(|(len, _, _)| {
            len > phrases(text, characters, index + 1)
                .next()
                .map_or(1, |(next, _, _)| next)
        })
}

pub(super) fn words(text: &str) -> Words {
    scan(text, None, None)
}

pub(super) fn scan(
    text: &str,
    mut english_words: Option<&mut Vec<usize>>,
    readings: Option<&HashMap<usize, &str>>,
) -> Words {
    let mut words = Vec::new();
    let mut cardinal_ones = Vec::new();
    let characters = text.char_indices().collect::<Vec<_>>();
    let mut index = 0;
    while let Some(&(start, ch)) = characters.get(index) {
        if english_words.is_some()
            && let Some((length, reading)) = numbers::date_or_fraction(text, start)
                .or_else(|| super::clock::mandarin(&text[start..]))
        {
            let end = start + length;
            if reading.ends_with('一') {
                cardinal_ones.push(words.len());
            }
            let syllables = self::words(&reading)
                .into_iter()
                .flat_map(|(_, syllables)| syllables)
                .collect();
            words.push((start..end, syllables));
            while characters.get(index).is_some_and(|(byte, _)| *byte < end) {
                index += 1;
            }
            continue;
        }
        if let Some(number) = numbers::scan(text, start) {
            let end = start + number.end;
            let year = number.integer.len() == 4
                && number.fraction.is_empty()
                && !number.percent
                && text[start..end].chars().count() == 4
                && !text[..start].trim_end().ends_with('第')
                && text[end..].starts_with('年');
            let reading = numbers::chinese_text(&number, year);
            let syllables = self::words(&reading)
                .into_iter()
                .flat_map(|(_, syllables)| syllables)
                .collect::<Vec<_>>();
            if !syllables.is_empty() {
                if number.sign.is_none()
                    && number.fraction.is_empty()
                    && !number.percent
                    && !number.integer.starts_with('0')
                    && number.integer.ends_with('1')
                    && number.integer.len() <= 12
                    && !year
                {
                    cardinal_ones.push(words.len());
                }
                words.push((start..end, syllables));
            }
            while characters.get(index).is_some_and(|(byte, _)| *byte < end) {
                index += 1;
            }
            continue;
        }
        let end = start + ch.len_utf8();
        let matched = phrases(text, &characters, index).find_map(|(len, end, parts)| {
            if parts.ends_with(" r5") && starts_er_word(text, &characters, index + len - 1) {
                return None;
            }
            let mut syllables = Vec::new();
            for part in parts.split_ascii_whitespace() {
                push_reading(&mut syllables, part)?;
            }
            Some((len, end, syllables))
        });
        if let Some((len, end, syllables)) = matched {
            words.push((start..end, syllables));
            index += len;
            continue;
        }
        if let Some(indices) = english_words.as_deref_mut()
            && let Some((length, syllables)) = super::english::embedded_word(text, start)
        {
            indices.push(words.len());
            let end = start + length;
            words.push((start..end, syllables));
            while characters.get(index).is_some_and(|(byte, _)| *byte < end) {
                index += 1;
            }
            continue;
        }
        let syllable = if punctuation(ch) {
            Some(silence("pau"))
        } else {
            readings
                .and_then(|r| r.get(&start))
                .and_then(|r| syllable(r))
                .or_else(|| {
                    ch.to_pinyin()
                        .and_then(|reading| syllable(reading.with_tone_num_end()))
                })
        };
        if let Some(syllable) = syllable {
            words.push((start..end, vec![syllable]));
        }
        index += 1;
    }
    apply_numeral_boundaries(text, &mut words);
    apply_tones(text, &mut words);
    apply_cardinal_tones(text, &mut words, &cardinal_ones);
    words
}

fn apply_numeral_boundaries(text: &str, words: &mut Words) {
    let is_numeral = |start: usize| text[start..].starts_with(numbers::begins);
    for index in 1..words.len() {
        let (previous, following) = words.split_at_mut(index);
        let (left, syllables) = &mut previous[index - 1];
        let (right, next) = &following[0];
        if is_numeral(left.start) != is_numeral(right.start)
            && text[left.end..right.start].chars().all(char::is_whitespace)
            && next[0].code == 0x3003
            && let Some(last) = syllables
                .last_mut()
                .filter(|syllable| syllable.code == 0x3003)
        {
            last.code = 0x3002;
        }
    }
}

fn apply_tones(text: &str, words: &mut Words) {
    let is_digit = |ch| "零〇一二三四五六七八九".contains(ch);
    for (range, syllables) in words.iter_mut() {
        let surface = &text[range.clone()];
        if surface.chars().next().is_some_and(numbers::begins) {
            continue;
        }
        let mut right_pair = false;
        if syllables.len() == 3 && surface.chars().count() == 3 {
            let mut boundaries = surface.char_indices().map(|(index, _)| index).skip(1);
            if let (Some(second), Some(third)) = (boundaries.next(), boundaries.next()) {
                right_pair = word_reading(&surface[second..]).is_some()
                    && word_reading(&surface[..third]).is_none();
            }
        }
        let first = usize::from(right_pair);
        for pair in syllables[first..].chunks_exact_mut(2) {
            if pair[0].code == 0x3003 && pair[1].code == 0x3003 {
                pair[0].code = 0x3002;
            }
        }
    }
    let mut readings = words
        .iter_mut()
        .flat_map(|(range, syllables)| {
            let start = range.start;
            let surface = &text[range.clone()];
            let numeral = surface.chars().next().is_some_and(numbers::begins);
            let fixed_reading = syllables.len() > 1 && lexicon().contains_key(surface);
            let mut characters = surface.char_indices().peekable();
            syllables
                .iter_mut()
                .filter(move |_| !numeral)
                .map_while(move |syllable| {
                    let (offset, ch) = characters.next()?;
                    let mut end = offset + ch.len_utf8();
                    if erhua::attached(&syllable.reading)
                        && let Some((pos, suffix)) =
                            characters.next_if(|(_, ch)| matches!(ch, '儿' | '兒'))
                    {
                        end = pos + suffix.len_utf8();
                    }
                    Some((start + offset, start + end, ch, syllable, fixed_reading))
                })
        })
        .peekable();
    while let Some((position, end, ch, syllable, fixed_reading)) = readings.next() {
        let (next_char, next_tone) = readings
            .peek()
            .filter(|(next, _, _, _, _)| text[end..*next].chars().all(char::is_whitespace))
            .map_or(('\0', 0), |(_, _, ch, next, _)| (*ch, next.code));
        syllable.code = match (ch, syllable.code, next_tone) {
            ('个' | '個', 0x3004, _)
                if !matches!(next_char, '个' | '個')
                    && text[..position].ends_with(|ch: char| {
                        ch.is_ascii_digit()
                            || ('０'..='９').contains(&ch)
                            || is_digit(ch)
                            || "两兩十百千万萬亿億".contains(ch)
                    }) =>
            {
                0x3000
            }
            ('一' | '不', _, 0x3000..=0x3004)
                if !is_digit(next_char)
                    && text[..position].ends_with(next_char)
                    && text[end..].starts_with(next_char) =>
            {
                0x3000
            }
            ('不', 0x3004, 0x3004) => 0x3002,
            ('一', 0x3001, 0x3000..=0x3004)
                if !fixed_reading
                    && !text[..position].ends_with(|ch| ch == '第' || is_digit(ch))
                    && !is_digit(next_char) =>
            {
                one_tone(next_tone, next_char)
            }
            (_, 0x3003, 0x3003) => 0x3002,
            (_, code, _) => code,
        };
    }
}

fn one_tone(next: u32, next_char: char) -> u32 {
    match (next, next_char) {
        (0x3004, _) | (0x3000, '个' | '個') => 0x3002,
        (0x3001..=0x3003, _) => 0x3004,
        _ => 0x3001,
    }
}

fn apply_cardinal_tones(text: &str, words: &mut Words, indices: &[usize]) {
    for &index in indices {
        let Some([(range, syllables), (following, next)]) = words.get_mut(index..index + 2) else {
            continue;
        };
        if !text[range.end..following.start]
            .chars()
            .all(char::is_whitespace)
            || text[..range.start].trim_end().ends_with('第')
            || text[following.start..].starts_with(['月', '日', '号'])
        {
            continue;
        }
        let Some(last) = syllables.last_mut().filter(|item| item.code == 0x3001) else {
            continue;
        };
        let tone = if matches!(&text[range.clone()], "1" | "１") {
            let mut phrase = String::from("一");
            let mut fixed = None;
            for ch in text[following.start..].chars().take(2) {
                phrase.push(ch);
                if let Some(reading) = lexicon()
                    .get(phrase.as_str())
                    .and_then(|entry| entry.split_ascii_whitespace().next())
                    .and_then(syllable)
                {
                    fixed = Some(reading.code);
                }
            }
            fixed
        } else {
            None
        };
        let next_char = text[following.clone()].chars().next().unwrap_or_default();
        last.code = tone.unwrap_or_else(|| one_tone(next[0].code, next_char));
    }
}

pub(super) fn format_reading(syllables: &[Syllable]) -> String {
    let mut readings = Vec::with_capacity(syllables.len());
    for syllable in syllables {
        let mut reading = syllable
            .reading
            .trim_end_matches(|ch: char| ch.is_ascii_digit())
            .to_owned();
        if (0x3001..=0x3004).contains(&syllable.code) {
            reading.push(char::from(b'0' + (syllable.code - 0x3000) as u8));
        }
        readings.push(reading);
    }
    readings.join(" ")
}

pub(super) fn edit_reading(text: &str) -> Option<Vec<Syllable>> {
    let mut syllables = Vec::new();
    for part in text.split_whitespace() {
        push_reading(&mut syllables, &numbered(part)?)?;
    }
    (!syllables.is_empty()).then_some(syllables)
}

fn push_reading(syllables: &mut Vec<Syllable>, part: &str) -> Option<()> {
    if part == "r5" {
        erhua::attach(syllables.last_mut()?)
    } else {
        syllables.push(syllable(part)?);
        Some(())
    }
}

fn numbered(part: &str) -> Option<String> {
    let lower = part.to_lowercase().replace("u:", "ü");
    let suffix = lower.chars().last().filter(|ch| ('0'..='5').contains(ch));
    let base = &lower[..lower.len() - usize::from(suffix.is_some())];
    let mut normalized = String::new();
    let mut tone = None;
    for ch in base.chars() {
        let mut accent = None;
        if ch.is_ascii_lowercase() || matches!(ch, 'ü' | 'ê') {
            normalized.push(ch);
        } else if ch == '\u{0308}' && normalized.ends_with('u') {
            normalized.pop();
            normalized.push('ü');
        } else if ch == '\u{0302}' && normalized.ends_with('e') {
            normalized.pop();
            normalized.push('ê');
        } else if let Some(index) = ['\u{0304}', '\u{0301}', '\u{030c}', '\u{0300}']
            .iter()
            .position(|mark| *mark == ch)
        {
            if !normalized.ends_with(['a', 'e', 'i', 'o', 'u', 'v', 'ü', 'ê', 'n', 'm']) {
                return None;
            }
            accent = Some(index);
        } else {
            let (index, letter) = [
                ("āēīōūǖ", "aeiouü"),
                ("áéíóúǘńḿế", "aeiouünmê"),
                ("ǎěǐǒǔǚň", "aeiouün"),
                ("àèìòùǜǹề", "aeiouünê"),
            ]
            .into_iter()
            .enumerate()
            .find_map(|(index, (marks, letters))| {
                marks
                    .chars()
                    .zip(letters.chars())
                    .find(|(mark, _)| *mark == ch)
                    .map(|(_, letter)| (index, letter))
            })?;
            normalized.push(letter);
            accent = Some(index);
        }
        if let Some(index) = accent
            && tone.replace(char::from(b'1' + index as u8)).is_some()
        {
            return None;
        }
    }
    if normalized.is_empty() || (tone.is_some() && suffix.is_some() && tone != suffix) {
        return None;
    }
    if let Some(tone) = tone.or(suffix) {
        normalized.push(tone);
    }
    Some(normalized)
}

fn syllable(reading: &str) -> Option<Syllable> {
    if erhua::attached(reading) {
        let mut plain = reading.to_owned();
        plain.remove(plain.rfind('r')?);
        let mut syllable = plain_syllable(&plain)?;
        erhua::attach(&mut syllable)?;
        return Some(syllable);
    }
    plain_syllable(reading)
}

fn plain_syllable(reading: &str) -> Option<Syllable> {
    let base = reading
        .trim_end_matches(|ch: char| ch.is_ascii_digit())
        .replace('v', "ü");
    let tone = reading.as_bytes().last()?.wrapping_sub(b'0');
    let code = 0x3000 + if tone <= 4 { u32::from(tone) } else { 0 };
    let (initial, ending) = split(&base);
    let corrected;
    let ending = if let Some(rest) = ending.strip_prefix('y').filter(|_| initial.is_empty()) {
        corrected = match rest.chars().next()? {
            'u' => format!("ü{}", &rest[1..]),
            'i' | 'ü' => rest.to_owned(),
            _ => format!("i{rest}"),
        };
        &corrected
    } else if let Some(rest) = ending.strip_prefix('w').filter(|_| initial.is_empty()) {
        if rest.is_empty() {
            return None;
        }
        corrected = if rest.starts_with('u') {
            rest.to_owned()
        } else {
            format!("u{rest}")
        };
        &corrected
    } else if let Some(rest) = ending
        .strip_prefix('u')
        .filter(|_| matches!(initial, "j" | "q" | "x"))
    {
        corrected = format!("ü{rest}");
        &corrected
    } else {
        ending
    };
    let (nucleus, coda) = rhyme(initial, ending)?;
    let mut phones = Vec::with_capacity(3);
    if let Some(onset) = onset(initial) {
        phones.push(phone(onset, false));
    } else if ending.chars().count() > 1 && !matches!(ending, "in" | "ing" | "ün") {
        let glide = match ending.chars().next()? {
            'i' | 'ü' => Some("j"),
            'u' => Some("w"),
            _ => None,
        };
        if let Some(glide) = glide {
            phones.push(phone(glide, false));
        }
    }
    phones.push(phone(nucleus, true));
    if let Some(coda) = coda {
        phones.push(phone(coda, false));
    }
    Some(Syllable {
        reading: reading.to_owned(),
        code,
        phones,
    })
}

fn split(pinyin: &str) -> (&str, &str) {
    if matches!(pinyin, "m" | "n" | "ng") {
        return ("", pinyin);
    }
    for initial in ["zh", "ch", "sh"] {
        if let Some(rest) = pinyin.strip_prefix(initial) {
            return (initial, rest);
        }
    }
    if pinyin
        .as_bytes()
        .first()
        .is_some_and(|ch| b"bpmfdtnlgkhjqxrzcs".contains(ch))
    {
        return pinyin.split_at(1);
    }
    ("", pinyin)
}

fn onset(initial: &str) -> Option<&'static str> {
    Some(match initial {
        "b" => "p",
        "p" => "ph",
        "m" => "m",
        "f" => "f",
        "d" => "t",
        "t" => "th",
        "n" => "n",
        "l" => "l",
        "g" => "k",
        "k" => "kh",
        "h" => "x",
        "j" => r"ts\",
        "q" => r"ts\h",
        "x" => r"s\",
        "zh" => "ts`",
        "ch" => "ts`h",
        "sh" => "s`",
        "r" => "z`",
        "z" => "ts",
        "c" => "tsh",
        "s" => "s",
        _ => return None,
    })
}

fn rhyme(initial: &str, ending: &str) -> Option<(&'static str, Option<&'static str>)> {
    Some(match ending {
        "m" if matches!(initial, "" | "h") => ("m", None),
        "n" if initial.is_empty() => ("n", None),
        "ng" if matches!(initial, "" | "h") => ("N", None),
        "a" => ("a", None),
        "o" if matches!(initial, "b" | "p" | "m" | "f") => ("uo", None),
        "o" => ("o", None),
        "e" => ("7", None),
        "ê" => ("e", None),
        "ai" => ("a", Some(r":\i")),
        "ei" => ("e", Some(r":\i")),
        "ao" => ("AU", None),
        "ou" => ("@U", None),
        "an" => ("a", Some(":n")),
        "en" => ("@", Some(":n")),
        "ang" => ("A", Some("N")),
        "eng" => ("@", Some("N")),
        "ong" => ("U", Some("N")),
        "er" => ("a", Some(r"r\`")),
        "i" if matches!(initial, "z" | "c" | "s") => (r"i\", None),
        "i" if matches!(initial, "zh" | "ch" | "sh" | "r") => ("i`", None),
        "i" => ("i", None),
        "ia" => ("ia", None),
        "ie" => ("ie", None),
        "io" => ("o", None),
        "iao" => ("iAU", None),
        "iu" | "iou" => ("i@U", None),
        "ian" => ("iE", Some(":n")),
        "in" => ("i", Some(":n")),
        "iang" => ("iA", Some("N")),
        "ing" => ("i", Some("N")),
        "iong" => ("iU", Some("N")),
        "u" => ("u", None),
        "ua" => ("ua", None),
        "uo" => ("uo", None),
        "uai" => ("ua", Some(r":\i")),
        "ui" | "uei" => ("ue", Some(r":\i")),
        "uan" => ("ua", Some(":n")),
        "un" | "uen" => ("u@", Some(":n")),
        "uang" => ("uA", Some("N")),
        "ueng" => ("u@", Some("N")),
        "ü" => ("y", None),
        "üe" => ("yE", None),
        "üan" => ("y{", Some(":n")),
        "ün" => ("y", Some(":n")),
        _ => return None,
    })
}
