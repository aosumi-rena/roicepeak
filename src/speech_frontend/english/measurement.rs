use super::{
    Syllable, Word, append_word,
    numbers::{Fraction, Number},
};

fn horizontal(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\u{a0}' | '\u{202f}')
}

fn symbol(text: &str) -> (&str, &str) {
    let end = text.find(|ch: char| {
        !ch.is_alphanumeric() && !matches!(ch, '_' | '°' | '℃' | '℉' | '^' | '·' | '⋅' | '⁻')
    });
    text.split_at(end.unwrap_or(text.len()))
}

fn factor(unit: &str, singular: bool, out: &mut Vec<Syllable>) -> Option<()> {
    let (base, power) =
        if let Some(base) = unit.strip_suffix('²').or_else(|| unit.strip_suffix("^2")) {
            (base, Some(("square", "squared")))
        } else if let Some(base) = unit.strip_suffix('³').or_else(|| unit.strip_suffix("^3")) {
            (base, Some(("cubic", "cubed")))
        } else {
            (unit, None)
        };
    let (one, many) = match base {
        "µm" | "μm" => ("micrometer", "micrometers"),
        "mm" => ("millimeter", "millimeters"),
        "cm" => ("centimeter", "centimeters"),
        "m" => ("meter", "meters"),
        "km" => ("kilometer", "kilometers"),
        "µg" | "μg" => ("microgram", "micrograms"),
        "mg" => ("milligram", "milligrams"),
        "g" => ("gram", "grams"),
        "kg" => ("kilogram", "kilograms"),
        "mL" | "ml" => ("milliliter", "milliliters"),
        "L" | "l" => ("liter", "liters"),
        "ms" => ("millisecond", "milliseconds"),
        "s" => ("second", "seconds"),
        "min" => ("minute", "minutes"),
        "h" => ("hour", "hours"),
        "Hz" => ("hertz", "hertz"),
        "°" | "°C" | "℃" | "°F" | "℉" => ("degree", "degrees"),
        _ => return None,
    };
    let length = matches!(base, "µm" | "μm" | "mm" | "cm" | "m" | "km");
    if let Some((prefix, _)) = power
        && length
    {
        append_word(out, prefix);
    }
    append_word(out, if singular { one } else { many });
    match base {
        "°C" | "℃" => append_word(out, "celsius"),
        "°F" | "℉" => append_word(out, "fahrenheit"),
        _ => {}
    }
    if let Some((_, suffix)) = power
        && !length
    {
        append_word(out, suffix);
    }
    Some(())
}

pub(super) fn after(text: &str, end: usize, number: &Number) -> Option<Word> {
    let singular = number.integer.trim_start_matches('0') == "1"
        && number.fraction.bytes().all(|digit| digit == b'0');
    read_unit(text, end, singular)
}

pub(super) fn after_fraction(text: &str, end: usize, number: &Fraction) -> Option<Word> {
    let proper = number.whole.is_none()
        && (number.numerator.len(), &number.numerator)
            < (number.denominator.len(), &number.denominator);
    let one = number.whole.is_none() && number.numerator == number.denominator;
    let (range, mut unit) = read_unit(text, end, proper || one)?;
    if proper {
        let mut words = Vec::new();
        append_word(&mut words, "of");
        append_word(
            &mut words,
            if unit.first()?.phones.first()?.nucleus {
                "an"
            } else {
                "a"
            },
        );
        words.append(&mut unit);
        unit = words;
    }
    Some((range, unit))
}

fn read_unit(text: &str, end: usize, singular: bool) -> Option<Word> {
    let rest = text[end..].trim_start_matches(horizontal);
    let start = text.len() - rest.len();
    let (numerator, mut remaining) = symbol(rest);
    let mut out = Vec::new();
    factor(numerator, singular, &mut out)?;
    if let Some(denominator) = remaining.trim_start_matches(horizontal).strip_prefix('/') {
        let (unit, tail) = symbol(denominator.trim_start_matches(horizontal));
        if tail.trim_start_matches(horizontal).starts_with('/') {
            return None;
        }
        append_word(&mut out, "per");
        factor(unit, true, &mut out)?;
        remaining = tail;
    }
    Some((start..text.len() - remaining.len(), out))
}
