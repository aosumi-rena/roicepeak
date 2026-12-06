use super::{ascii_form, lexicon, lts};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

fn letter(raw: char) -> Option<char> {
    let ch = ascii_form(raw);
    let base = if ch.is_ascii() { ch } else { ch.nfd().next()? };
    Some(match base {
        'a'..='z' | 'A'..='Z' => base.to_ascii_lowercase(),
        'Æ' | 'æ' => 'æ',
        'Œ' | 'œ' => 'œ',
        'ẞ' | 'ß' => 'ß',
        'Đ' | 'đ' => 'd',
        'ı' => 'i',
        'Ł' | 'ł' => 'l',
        'Ø' | 'ø' => 'o',
        _ => return None,
    })
}

pub(crate) fn continues_word(ch: char) -> bool {
    ascii_form(ch).is_ascii_digit() || letter(ch).is_some() || is_combining_mark(ch)
}

pub(super) fn token(text: &str) -> Option<(usize, String)> {
    let mut chars = text.chars();
    if matches!(ascii_form(chars.next()?), '\'' | '’') && chars.next().and_then(letter).is_none()
    {
        return None;
    }
    let mut word = String::new();
    let mut end = 0;
    for (at, raw) in text.char_indices() {
        match letter(raw) {
            Some('æ') => word.push_str("ae"),
            Some('œ') => word.push_str("oe"),
            Some('ß') => word.push_str("ss"),
            Some(ch) => word.push(ch),
            None if matches!(ascii_form(raw), '\'' | '’') => word.push('\''),
            None if !word.is_empty() && is_combining_mark(raw) => (),
            None => break,
        }
        end = at + raw.len_utf8();
    }
    word.truncate(word.trim_end_matches('\'').len());
    if word.is_empty() || (word.starts_with('\'') && !lexicon().contains_key(word.as_str())) {
        None
    } else {
        Some((end, word))
    }
}

pub(super) fn letters(word: &str) -> String {
    let mut result = Vec::new();
    let mut spelling = word.bytes().filter(u8::is_ascii_lowercase).peekable();
    while let Some(ch) = spelling.next() {
        let key = [ch, b'.'];
        let name = lexicon()[std::str::from_utf8(&key).unwrap()];
        result.push(if spelling.peek().is_some() {
            name.replace('1', "2")
        } else {
            name.to_owned()
        });
    }
    result.join(" ")
}

fn plural(phones: &str) -> &'static str {
    match phones.split_ascii_whitespace().next_back() {
        Some("CH" | "JH" | "S" | "SH" | "Z" | "ZH") => "IH0 Z",
        Some("F" | "K" | "P" | "T" | "TH") => "S",
        _ => "Z",
    }
}

fn stem(base: &str, suffix: &str) -> Option<&'static str> {
    let dict = lexicon();
    if matches!(suffix, "ed" | "ing") {
        if let Some(phones) = dict.get(format!("{base}e").as_str()) {
            return Some(*phones);
        }
        let bytes = base.as_bytes();
        if bytes.len() > 2
            && bytes[bytes.len() - 1] == bytes[bytes.len() - 2]
            && let Some(&phones) = dict.get(&base[..base.len() - 1])
        {
            return Some(phones);
        }
    }
    dict.get(base).copied()
}

fn inflected(word: &str) -> Option<String> {
    for (suffix, ending) in [
        ("ies", "s"),
        ("ing", "ing"),
        ("ied", "ed"),
        ("ed", "ed"),
        ("s", "s"),
    ] {
        let Some(base) = word.strip_suffix(suffix).filter(|base| base.len() >= 2) else {
            continue;
        };
        let base_phones = if matches!(suffix, "ies" | "ied") {
            lexicon().get(format!("{base}y").as_str()).copied()
        } else {
            stem(base, suffix).or_else(|| {
                (suffix == "s")
                    .then(|| base.strip_suffix('e'))
                    .flatten()
                    .filter(|base| {
                        ["ch", "sh", "ss", "x", "z"]
                            .iter()
                            .any(|&end| base.ends_with(end))
                    })
                    .and_then(|base| lexicon().get(base).copied())
            })
        };
        if let Some(phones) = base_phones {
            let tail = match ending {
                "s" => plural(phones),
                "ing" => "IH0 NG",
                _ => match phones.split_ascii_whitespace().next_back() {
                    Some("D" | "T") => "IH0 D",
                    Some("CH" | "F" | "K" | "P" | "S" | "SH" | "TH") => "T",
                    _ => "D",
                },
            };
            return Some(format!("{phones} {tail}"));
        }
    }
    None
}

fn prefixed(word: &str) -> Option<String> {
    for prefix in [
        "micro", "multi", "cyber", "hyper", "nano", "photo", "video", "audio", "re", "un",
    ] {
        let Some(root) = word.strip_prefix(prefix).filter(|root| root.len() >= 3) else {
            continue;
        };
        let Some(&phones) = lexicon().get(root) else {
            continue;
        };
        if matches!(prefix, "re" | "un") {
            if root.ends_with("ed")
                || root.ends_with("ing")
                || lexicon().contains_key(format!("{}ing", root.trim_end_matches('e')).as_str())
            {
                let prefix_phones = if prefix == "re" { "R IY2" } else { "AH2 N" };
                return Some(format!("{prefix_phones} {phones}"));
            }
        } else if let Some(&prefix_phones) = lexicon().get(prefix) {
            return Some(format!("{prefix_phones} {}", phones.replace('1', "2")));
        }
    }
    None
}

pub(super) fn from_text(word: &str, source: &str) -> String {
    if matches!(word, "resume" | "resumes" | "resume's") {
        let text = source.to_lowercase();
        if text.contains("mé") || text.contains("me\u{301}") {
            return if word == "resume" {
                "R EH1 Z AH0 M EY2"
            } else {
                "R EH1 Z AH0 M EY2 Z"
            }
            .to_owned();
        }
    }
    let source = source.trim_end_matches(['\'', '’']);
    let stem = source.split(['\'', '’']).next().unwrap_or(source);
    if let Some(base) = stem.strip_suffix('s')
        && base.len() > 1
        && base.chars().map(ascii_form).all(|c| c.is_ascii_uppercase())
        && let Some(base_word) = word.strip_suffix('s')
    {
        let phones = pronunciation(base_word, true);
        return format!("{phones} {}", plural(&phones));
    }
    let uppercase = stem
        .chars()
        .map(ascii_form)
        .all(|ch| ch.is_ascii_uppercase());
    pronunciation(word, uppercase)
}

fn pronunciation(word: &str, uppercase: bool) -> String {
    let (base, suffix) = word
        .rsplit_once('\'')
        .filter(|(base, tail)| {
            !base.is_empty() && matches!(*tail, "s" | "ll" | "re" | "ve" | "d" | "m")
        })
        .unwrap_or((word, ""));
    let dict = lexicon();
    let spoken = if uppercase
        && matches!(
            base,
            "ai" | "us" | "uk" | "eu" | "un" | "id" | "ad" | "pc" | "ui" | "pr"
        ) {
        letters(base)
    } else if let Some(&phones) = dict.get(word) {
        return phones.to_owned();
    } else if let Some(&phones) = dict.get(base) {
        phones.to_owned()
    } else if uppercase && base.len() <= 5 {
        letters(base)
    } else if let Some(phones) = inflected(base).or_else(|| prefixed(base)) {
        phones
    } else {
        let phones = lts::pronunciation(base);
        if phones.bytes().any(|ch| ch.is_ascii_digit()) {
            phones
        } else {
            letters(base)
        }
    };
    if suffix.is_empty() {
        return spoken;
    }
    let tail = match suffix {
        "s" => plural(&spoken),
        "ll" => "L",
        "re" => "R",
        "ve" => "V",
        "d" => "D",
        "m" => "M",
        _ => unreachable!(),
    };
    format!("{spoken} {tail}")
}
