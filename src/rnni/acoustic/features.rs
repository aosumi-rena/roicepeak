use crate::{
    Result, invalid,
    phonemes::{NONE, Token},
};

pub(super) const COLUMNS: [&str; 18] = [
    "language",
    "speaker",
    "phone",
    "left",
    "right",
    "left2",
    "right2",
    "syllable_code",
    "effective_code",
    "surface_tone",
    "lexical_tone",
    "stress",
    "nucleus",
    "syllable_phone_pos",
    "word_start",
    "word_end",
    "previous_nucleus",
    "next_nucleus",
];
pub(super) const NUMERIC: [&str; 13] = [
    "phase",
    "sin_pi_phase",
    "cos_pi_phase",
    "since_phone_start_log",
    "until_phone_end_log",
    "phone_duration_log",
    "previous_duration_log",
    "next_duration_log",
    "utterance_time_fraction",
    "utterance_phone_fraction",
    "syllable_phone_fraction",
    "phone_start_onset",
    "phone_end_release",
];

pub(super) fn language(tokens: &[Token]) -> Option<&'static str> {
    let mut ids = tokens
        .iter()
        .filter(|token| {
            token.syllables.iter().flat_map(|s| &s.phones).any(|p| {
                !matches!(
                    p.symbol.as_str(),
                    "sil" | "pau" | "sp" | "br" | "SP" | "AP" | "EP" | "GS"
                )
            })
        })
        .map(|t| t.language);
    let id = ids.next()?;
    if ids.any(|other| other != id) {
        return None;
    }
    match id {
        1 => Some("ja"),
        2 => Some("zh"),
        3 => Some("en"),
        4 => Some("yue"),
        _ => None,
    }
}

fn tone(code: u32) -> Option<u32> {
    match code {
        0x3000 => Some(5),
        0x3001..=0x3004 => Some(code - 0x3000),
        0x5001..=0x5006 => Some(code - 0x5000),
        _ => None,
    }
}

pub(super) struct Phone {
    symbol: String,
    word: usize,
    position: usize,
    syllable_len: usize,
    syllable_code: u32,
    effective_code: u32,
    surface: Option<u32>,
    lexical: Option<u32>,
    stress: Option<u32>,
    nucleus: bool,
    previous_nucleus: Option<usize>,
    next_nucleus: Option<usize>,
}

pub(super) fn phones(
    tokens: &[Token],
    lang: &str,
    counts: &[usize],
    edited: Option<&[u32]>,
) -> Result<Vec<Phone>> {
    let count = tokens
        .iter()
        .flat_map(|t| &t.syllables)
        .map(|s| s.phones.len())
        .try_fold(0usize, usize::checked_add)
        .filter(|&n| n <= 100_000)
        .ok_or_else(|| invalid("Acoustic phone limit"))?;
    if counts.len() != count || edited.is_some_and(|codes| codes.len() != count) {
        return Err(invalid("Acoustic input count differs from phones"));
    }
    let mut out = Vec::with_capacity(count);
    let mut previous_nucleus = None;
    for (word, token) in tokens.iter().enumerate() {
        for syllable in &token.syllables {
            let first = out.len();
            let nucleus = syllable.phones.iter().position(|p| p.nucleus);
            let syllable_code =
                nucleus.map_or(NONE, |i| edited.map_or(syllable.code, |c| c[first + i]));
            let surface_code = nucleus.map_or(syllable.code, |_| syllable_code);
            let surface = tone(surface_code);
            let lexical = surface
                .and_then(|_| syllable.reading.chars().last()?.to_digit(10))
                .map(|n| if n == 0 { 5 } else { n })
                .or(surface);
            let stress = match surface_code {
                0x4000..=0x4002 => Some(surface_code - 0x4000),
                _ => None,
            };
            for (position, p) in syllable.phones.iter().enumerate() {
                let index = out.len();
                out.push(Phone {
                    symbol: format!("{lang}/{}", p.symbol),
                    word,
                    position,
                    syllable_len: syllable.phones.len(),
                    syllable_code,
                    effective_code: if p.nucleus {
                        edited.map_or(syllable.code, |c| c[index])
                    } else {
                        NONE
                    },
                    surface,
                    lexical,
                    stress,
                    nucleus: p.nucleus,
                    previous_nucleus,
                    next_nucleus: None,
                });
                if p.nucleus {
                    previous_nucleus = Some(index);
                }
            }
        }
    }
    let mut next = None;
    for (i, p) in out.iter_mut().enumerate().rev() {
        p.next_nucleus = next;
        if p.nucleus {
            next = Some(i);
        }
    }
    Ok(out)
}

pub(super) fn categorical(phones: &[Phone], i: usize, lang: &str, speaker: &str) -> [String; 18] {
    let p = &phones[i];
    let symbol = |j: Option<usize>| {
        j.and_then(|k| phones.get(k))
            .map_or_else(|| "<boundary>".into(), |ph| ph.symbol.clone())
    };
    let tag = |code: Option<u32>| code.map_or_else(|| "<none>".into(), |n| format!("{lang}/{n}"));
    let yes = |v: bool| {
        if v {
            String::from("1")
        } else {
            String::from("0")
        }
    };
    [
        lang.into(),
        speaker.into(),
        p.symbol.clone(),
        symbol(i.checked_sub(1)),
        symbol(Some(i + 1)),
        symbol(i.checked_sub(2)),
        symbol(Some(i + 2)),
        tag(Some(p.syllable_code)),
        tag(Some(p.effective_code)),
        tag(p.surface),
        tag(p.lexical),
        tag(p.stress),
        yes(p.nucleus),
        p.position.min(5).to_string(),
        yes(i == 0 || phones[i - 1].word != p.word),
        yes(i + 1 == phones.len() || phones[i + 1].word != p.word),
        symbol(p.previous_nucleus),
        symbol(p.next_nucleus),
    ]
}

fn duration_log(frames: f32) -> f32 {
    frames.min(300.0).ln_1p() / 5.0
}

pub(super) struct FrameFeatures {
    count: usize,
    start: usize,
    total: usize,
    duration: [f32; 3],
    utterance_position: f32,
    syllable_position: f32,
}

impl FrameFeatures {
    pub(super) fn new(
        phones: &[Phone],
        counts: &[usize],
        i: usize,
        start: usize,
        total: usize,
    ) -> Self {
        let p = &phones[i];
        Self {
            count: counts[i],
            start,
            total,
            duration: [
                duration_log(counts[i] as f32),
                duration_log(i.checked_sub(1).map_or(0, |j| counts[j]) as f32),
                duration_log(counts.get(i + 1).copied().unwrap_or(0) as f32),
            ],
            utterance_position: i as f32 / phones.len().saturating_sub(1).max(1) as f32,
            syllable_position: p.position as f32 / p.syllable_len.saturating_sub(1).max(1) as f32,
        }
    }

    pub(super) fn at(&self, j: usize) -> [f32; 13] {
        let t = self.count as f32;
        let f = j as f32;
        let u = (f + 0.5) / t;
        let (sin, cos) = (std::f32::consts::PI * u).sin_cos();
        [
            u,
            sin,
            cos,
            duration_log(f + 0.5),
            duration_log(t - f - 0.5),
            self.duration[0],
            self.duration[1],
            self.duration[2],
            (self.start as f32 + f + 0.5) / self.total as f32,
            self.utterance_position,
            self.syllable_position,
            (-f / 4.0).exp(),
            (-(t - 1.0 - f) / 4.0).exp(),
        ]
    }
}
