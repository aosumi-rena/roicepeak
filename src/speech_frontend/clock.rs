fn field(text: &str, min: usize, max: usize) -> Option<(usize, u8)> {
    let mut value = 0;
    let mut end = 0;
    let mut count = 0;
    for ch in text.chars() {
        let Some(digit) = super::numbers::digit(ch) else {
            break;
        };
        count += 1;
        if count > max {
            return None;
        }
        value = value * 10 + digit;
        end += ch.len_utf8();
    }
    (count >= min).then_some((end, value))
}

fn sexagesimal(text: &str) -> Option<(usize, u8)> {
    let rest = text.strip_prefix([':', '：'])?;
    let (length, value) = field(rest, 2, 2)?;
    (value < 60).then_some((text.len() - rest.len() + length, value))
}

struct Clock {
    end: usize,
    hour: u8,
    minute: u8,
    second: Option<u8>,
}

fn parse(text: &str) -> Option<Clock> {
    let (hour_len, hour) = field(text, 1, 2)?;
    if hour >= 24 {
        return None;
    }
    let (minute_len, minute) = sexagesimal(&text[hour_len..])?;
    let end = hour_len + minute_len;
    let seconds = sexagesimal(&text[end..]);
    Some(Clock {
        end: end + seconds.map_or(0, |(length, _)| length),
        hour,
        minute,
        second: seconds.map(|(_, value)| value),
    })
}

pub(super) fn cantonese(text: &str) -> Option<(usize, String)> {
    let Clock {
        end,
        hour,
        minute,
        second,
    } = parse(text)?;
    let mut reading = if hour == 2 {
        String::from("兩點")
    } else {
        format!("{hour}點")
    };
    if minute == 30 && second.is_none() {
        reading.push('半');
    } else if minute > 0 {
        reading.push_str(&format!("{minute:02}分"));
    } else if second.is_some() {
        reading.push_str("零分");
    } else {
        reading.push('正');
    }
    if let Some(value) = second {
        if value == 0 {
            reading.push_str("零秒");
        } else {
            reading.push_str(&format!("{value:02}秒"));
        }
    }
    Some((end, reading))
}

impl Clock {
    fn mandarin(&self) -> String {
        use super::numbers::chinese_integer;
        let mut reading = if self.hour == 2 {
            String::from("两")
        } else {
            chinese_integer(&self.hour.to_string(), false)
        };
        reading.push('点');
        if self.minute == 30 && self.second.unwrap_or(0) == 0 {
            reading.push('半');
        } else if self.minute > 0 || self.second.unwrap_or(0) > 0 {
            let minute = if self.minute == 0 {
                "0".to_owned()
            } else {
                format!("{:02}", self.minute)
            };
            reading.push_str(&chinese_integer(&minute, false));
            reading.push('分');
        }
        if let Some(second) = self.second.filter(|&s| s != 0) {
            reading.push_str(&chinese_integer(&format!("{second:02}"), false));
            reading.push('秒');
        }
        reading
    }
}

pub(super) fn mandarin(text: &str) -> Option<(usize, String)> {
    let first = parse(text)?;
    let mut reading = first.mandarin();
    let mut end = first.end;
    let rest = text[end..].trim_start();
    if let Some(after) = rest.strip_prefix(['-', '–', '—', '~', '～']) {
        let next = after.trim_start();
        if let Some(second) = parse(next) {
            reading.push('至');
            reading.push_str(&second.mandarin());
            end = text.len() - next.len() + second.end;
        }
    }
    Some((end, reading))
}
