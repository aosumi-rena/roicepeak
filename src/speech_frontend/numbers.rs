pub(super) struct Number {
    pub(super) end: usize,
    pub(super) sign: Option<Sign>,
    pub(super) integer: String,
    pub(super) fraction: String,
    pub(super) percent: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Sign {
    Plus,
    Minus,
}

pub(super) fn sign(ch: char) -> Option<Sign> {
    match ch {
        '+' | '＋' => Some(Sign::Plus),
        '-' | '－' | '−' => Some(Sign::Minus),
        _ => None,
    }
}

pub(super) fn begins(ch: char) -> bool {
    digit(ch).is_some() || sign(ch).is_some() || fraction_symbol(ch) || matches!(ch, '.' | '．')
}

pub(super) fn digit(ch: char) -> Option<u8> {
    match ch {
        '0'..='9' => Some(ch as u8 - b'0'),
        '０'..='９' => Some((u32::from(ch) - u32::from('０')) as u8),
        _ => None,
    }
}

fn digits(text: &str, end: &mut usize) -> String {
    let mut value = String::new();
    for ch in text[*end..].chars() {
        let Some(number) = digit(ch) else { break };
        value.push(char::from(b'0' + number));
        *end += ch.len_utf8();
    }
    value
}

fn calendar_date(year: &str, month: &str, day: &str) -> Option<String> {
    if year.len() != 4 || month.len() > 2 || day.len() > 2 {
        return None;
    }
    let y: u16 = year.parse().ok()?;
    let m: u8 = month.parse().ok()?;
    let d: u8 = day.parse().ok()?;
    let days = match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    (y != 0 && (1..=days).contains(&d)).then(|| {
        format!(
            "{}年{}月{}日",
            chinese_integer(year, true),
            chinese_integer(&m.to_string(), false),
            chinese_integer(&d.to_string(), false)
        )
    })
}

pub(super) struct Fraction {
    pub end: usize,
    pub sign: Option<Sign>,
    pub whole: Option<String>,
    pub numerator: String,
    pub denominator: String,
}

fn fraction_symbol(ch: char) -> bool {
    matches!(ch, '¼'..='¾' | '⅐'..='⅞' | '↉')
}

fn joins_numeric_token(ch: char) -> bool {
    let ch = super::english::ascii_form(ch);
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '/' | '-' | '⁄') || fraction_symbol(ch)
}

pub(super) fn numeric_end(tail: &str) -> bool {
    let mut chars = tail.chars();
    let next = chars.next();
    !next.is_some_and(joins_numeric_token)
        && !(matches!(next, Some('.' | '．')) && chars.next().and_then(digit).is_some())
}

fn canonical_digits(value: &str) -> &str {
    let digits = value.trim_start_matches('0');
    if digits.is_empty() { "0" } else { digits }
}

pub(super) fn fraction(source: &str, start: usize) -> Option<Fraction> {
    use unicode_normalization::UnicodeNormalization;

    let text = &source[start..];
    let first = text.chars().next()?;
    if !(digit(first).is_some() || sign(first).is_some() || fraction_symbol(first))
        || source[..start]
            .chars()
            .next_back()
            .is_some_and(joins_numeric_token)
    {
        return None;
    }
    let sign = sign(first);
    let mut end = if sign.is_some() { first.len_utf8() } else { 0 };
    let left = digits(text, &mut end);
    let after_space = text[end..].trim_start_matches([' ', '\u{a0}', '\u{202f}']);
    let spaced = !left.is_empty() && after_space.len() < text.len() - end;
    if spaced {
        end = text.len() - after_space.len();
    }
    let mut whole = None;
    let (numerator, denominator) =
        if let Some(glyph) = text[end..].chars().next().filter(|&ch| fraction_symbol(ch)) {
            end += glyph.len_utf8();
            whole = (!left.is_empty()).then_some(left);
            let expanded: String = glyph.to_string().nfkd().collect();
            let (n, d) = expanded.split_once('⁄')?;
            (n.to_owned(), d.to_owned())
        } else {
            let numerator = if spaced {
                whole = Some(left);
                digits(text, &mut end)
            } else {
                left
            };
            let slash = text[end..].chars().next()?;
            if numerator.is_empty() || !matches!(slash, '/' | '／' | '⁄') {
                return None;
            }
            end += slash.len_utf8();
            let denominator = digits(text, &mut end);
            if denominator.is_empty() {
                return None;
            }
            (numerator, denominator)
        };
    let numerator = canonical_digits(&numerator);
    let denominator = canonical_digits(&denominator);
    if denominator == "0"
        || whole.is_some() && (numerator.len(), numerator) >= (denominator.len(), denominator)
    {
        return None;
    }
    Some(Fraction {
        end,
        sign,
        whole,
        numerator: numerator.to_owned(),
        denominator: denominator.to_owned(),
    })
}

pub(super) fn date_or_fraction(source: &str, start: usize) -> Option<(usize, String)> {
    if let Some(f) = fraction(source, start).filter(|f| numeric_end(&source[start + f.end..])) {
        let mut spoken = match f.sign {
            Some(Sign::Plus) => "正",
            Some(Sign::Minus) => "负",
            None => "",
        }
        .to_owned();
        if let Some(whole) = f.whole {
            spoken.push_str(&chinese_integer(&whole, false));
            spoken.push('又');
        }
        spoken.push_str(&chinese_integer(&f.denominator, false));
        spoken.push_str("分之");
        spoken.push_str(&chinese_integer(&f.numerator, false));
        return Some((f.end, spoken));
    }
    let text = &source[start..];
    if !text.starts_with(|ch| digit(ch).is_some())
        || source[..start]
            .chars()
            .next_back()
            .is_some_and(joins_numeric_token)
    {
        return None;
    }
    let mut end = 0;
    let year = digits(text, &mut end);
    if year.len() != 4 {
        return None;
    }
    let sep = text[end..].chars().next()?;
    let kind = super::english::ascii_form(sep);
    if !matches!(kind, '/' | '-') {
        return None;
    }
    end += sep.len_utf8();
    let month = digits(text, &mut end);
    let next = text[end..].chars().next()?;
    if super::english::ascii_form(next) != kind {
        return None;
    }
    end += next.len_utf8();
    let day = digits(text, &mut end);
    if !numeric_end(&text[end..]) {
        return None;
    }
    Some((end, calendar_date(&year, &month, &day)?))
}

pub(super) fn scan(source: &str, start: usize) -> Option<Number> {
    let text = &source[start..];
    let first = text.chars().next()?;
    if !begins(first) {
        return None;
    }
    let sign = sign(first);
    if digit(first).is_none()
        && source[..start].chars().next_back().is_some_and(|ch| {
            ch.is_ascii_alphanumeric()
                || digit(ch).is_some()
                || matches!(ch, '_' | 'Ａ'..='Ｚ' | 'ａ'..='ｚ')
        })
    {
        return None;
    }
    let mut end = 0;
    if sign.is_some() {
        end = first.len_utf8();
    }
    let mut integer = digits(text, &mut end);
    if !integer.is_empty() && integer.len() <= 3 && !integer.starts_with('0') {
        while let Some(separator @ (',' | '，')) = text[end..].chars().next() {
            let mut stop = end + separator.len_utf8();
            let full_width_digit = |ch| matches!(ch, '０'..='９');
            if separator == '，'
                && !(text[..end].ends_with(full_width_digit)
                    && text[stop..].starts_with(full_width_digit))
            {
                break;
            }
            let group = digits(text, &mut stop);
            if group.len() != 3 {
                break;
            }
            integer.push_str(&group);
            end = stop;
        }
    }
    let mut fraction = String::new();
    if let Some(separator @ ('.' | '．')) = text[end..].chars().next() {
        let mut stop = end + separator.len_utf8();
        fraction = digits(text, &mut stop);
        if !fraction.is_empty() {
            end = stop;
        }
    }
    if integer.is_empty() {
        if fraction.is_empty() {
            return None;
        }
        integer.push('0');
    }
    let percent = if let Some(sign @ ('%' | '％')) = text[end..].chars().next() {
        end += sign.len_utf8();
        true
    } else {
        false
    };
    Some(Number {
        end,
        sign,
        integer,
        fraction,
        percent,
    })
}

const DIGITS: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];

pub(super) fn chinese_integer(integer: &str, by_digit: bool) -> String {
    let mut whole = String::new();
    if by_digit || integer.starts_with('0') || integer.len() > 12 {
        whole.extend(
            integer
                .bytes()
                .map(|digit| DIGITS[usize::from(digit - b'0')]),
        );
    } else {
        const PLACES: [char; 3] = ['十', '百', '千'];
        const GROUPS: [char; 2] = ['万', '亿'];
        let mut gap = false;
        for (position, group) in integer.as_bytes().rchunks(4).enumerate().rev() {
            if group.iter().all(|&digit| digit == b'0') {
                gap = true;
                continue;
            }
            if !whole.is_empty() && (gap || group[0] == b'0') {
                whole.push('零');
            }
            let mut pending_zero = false;
            let mut started = false;
            for (index, &digit) in group.iter().enumerate() {
                let place = group.len() - index - 1;
                if digit == b'0' {
                    pending_zero |= started;
                    continue;
                }
                if pending_zero {
                    whole.push('零');
                    pending_zero = false;
                }
                if !(whole.is_empty() && place == 1 && digit == b'1') {
                    whole.push(DIGITS[usize::from(digit - b'0')]);
                }
                if place > 0 {
                    whole.push(PLACES[place - 1]);
                }
                started = true;
            }
            if position > 0 {
                whole.push(GROUPS[position - 1]);
            }
            gap = false;
        }
    }
    whole
}

pub(super) fn chinese_text(number: &Number, year: bool) -> String {
    let mut reading = String::new();
    if let Some(sign) = number.sign {
        reading.push(match sign {
            Sign::Plus => '正',
            Sign::Minus => '负',
        });
    }
    if number.percent {
        reading.push_str("百分之");
    }
    reading.push_str(&chinese_integer(&number.integer, year));
    if !number.fraction.is_empty() {
        reading.push('点');
        reading.extend(
            number
                .fraction
                .bytes()
                .map(|digit| DIGITS[usize::from(digit - b'0')]),
        );
    }
    reading
}
