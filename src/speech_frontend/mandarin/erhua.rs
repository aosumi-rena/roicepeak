use super::{Syllable, phone};

pub(super) fn attached(reading: &str) -> bool {
    let base = reading.trim_end_matches(|ch: char| ch.is_ascii_digit());
    base != "er" && base.ends_with('r')
}

pub(super) fn attach(syllable: &mut Syllable) -> Option<()> {
    let nucleus = syllable.phones.iter().position(|phone| phone.nucleus)?;
    if syllable.phones.last()?.symbol == r"r\`" {
        return None;
    }
    let coda = syllable
        .phones
        .get(nucleus + 1)
        .map(|phone| phone.symbol.as_str());
    let vowel = syllable.phones[nucleus].symbol.as_str();
    let replacement = match (vowel, coda) {
        ("e", Some(r":\i")) => Some("@"),
        ("ue", Some(r":\i")) => Some("u@"),
        ("ie", None) => Some("i"),
        ("yE", None) => Some("y"),
        _ => None,
    };
    if let Some(vowel) = replacement {
        syllable.phones[nucleus] = phone(vowel, true);
    }
    syllable.phones.truncate(nucleus + 1);
    syllable.phones.push(phone(r"r\`", false));
    if matches!(replacement, Some("i" | "y")) && nucleus == 1 && syllable.phones[0].symbol == "j" {
        syllable.phones.remove(0);
    }
    let end = syllable
        .reading
        .trim_end_matches(|ch: char| ch.is_ascii_digit())
        .len();
    syllable.reading.insert(end, 'r');
    Some(())
}
