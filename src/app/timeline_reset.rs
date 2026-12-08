use super::mora::Word;
use crate::app::{
    document::{Block, state},
    editor::Mode,
    i18n::{Locale, tr},
};
use eframe::egui::{self, Rect, Sense};
use roicepeak::{phonemes::Token, speech_frontend::Language};

use crate::app::native_menu as menu;

#[derive(Clone, Copy)]
enum Kind {
    Reading,
    Duration,
    Intonation,
    Accent,
    Pitch,
}

pub(super) fn word(
    ui: &mut egui::Ui,
    block: &mut Block,
    word: &Word,
    rect: Rect,
    mode: Mode,
    enabled: bool,
    semantic: bool,
    locale: Locale,
) -> bool {
    let id = ui
        .id()
        .with(("word-menu", block.id, word.sentence_id, word.token));
    let anchor = ui.interact(rect, id.with("anchor"), Sense::hover());
    let open = (ui.rect_contains_pointer(rect) && ui.input(|i| i.pointer.secondary_clicked()))
        .then_some(egui::SetOpenCommand::Bool(true));
    if open.is_none() && !egui::Popup::is_id_open(ui.ctx(), id) {
        return false;
    }
    let lane = match mode {
        Mode::Accent if word.language != 1 => Kind::Pitch,
        Mode::Accent => Kind::Accent,
        Mode::Intonation => Kind::Intonation,
        Mode::Duration => Kind::Duration,
    };
    let actions = [
        (Kind::Reading, false),
        (lane, false),
        (Kind::Reading, true),
        (lane, true),
    ];
    let rows = actions.map(|(kind, all)| {
        let editable = if all {
            block
                .sentences
                .iter()
                .any(|s| s.words.iter().any(|w| edited(w, kind)))
        } else {
            block
                .sentences
                .get(word.sentence_index)
                .filter(|s| s.id == word.sentence_id)
                .and_then(|s| s.words.get(word.token))
                .is_some_and(|w| edited(w, kind))
        };
        let (ja, en) = label(kind, all);
        menu::Row {
            text: tr(locale, ja, en),
            enabled: enabled && editable,
        }
    });
    let english = Language::from_name(&block.narrator.language)
        .filter(|base| semantic && enabled && base.token_id() == word.language)
        .and_then(|base| base.english_loan_reading(&word.text));
    let label = english
        .as_ref()
        .map(|_| tr(locale, "英語の読みを使う", "Use English Pronunciation"));
    let language = Language::from_token_id(word.language);
    let readings = language
        .filter(|_| enabled)
        .and_then(|l| roicepeak::speech_frontend::regional::entry(l, &word.text))
        .map_or_else(Vec::new, |entry| entry.readings().collect());
    let current = language.and_then(|language| {
        readings.iter().position(|(reading, _)| {
            roicepeak::speech_frontend::regional::reading_matches(
                language,
                reading,
                word.morae.iter().map(|m| m.reading.as_str()),
            )
        })
    });
    let labels: Vec<_> = readings
        .iter()
        .map(|&(reading, source)| reading_label(locale, reading, source))
        .collect();
    let choices = (
        tr(locale, "辞書の読み", "Dictionary Pronunciations"),
        labels.as_slice(),
        current,
    );
    let Some(index) = menu::show(ui, &anchor, id, open, &rows, label, choices) else {
        return false;
    };
    if index >= actions.len() {
        let (language, syllables) = if index == actions.len() {
            (Language::English, english)
        } else if let Some(language) = language {
            (
                language,
                readings
                    .get(index - actions.len() - 1)
                    .and_then(|(reading, _)| language.edit_reading(reading).ok()),
            )
        } else {
            return false;
        };
        let Some(sentence) = block
            .sentences
            .get_mut(word.sentence_index)
            .filter(|s| s.id == word.sentence_id && s.text == s.query.text)
        else {
            return false;
        };
        let Some(((current, baseline), syllables)) = sentence
            .words
            .get_mut(word.token)
            .zip(sentence.query.raw.get(word.token))
            .zip(syllables)
        else {
            return false;
        };
        if !sentence
            .query
            .controlled
            .get(word.token)
            .is_some_and(|q| current.matches_query(q))
        {
            return false;
        }
        let reading = Token {
            text: current.surface.clone(),
            pos: current.pos,
            language: language.token_id(),
            syllables,
        };
        let changed = current.replace_reading(baseline, &reading);
        if changed {
            block.segments.clear();
        }
        return changed;
    }
    let (kind, all) = actions[index];
    let mut changed = false;
    for (sentence_index, sentence) in block.sentences.iter_mut().enumerate() {
        if !all && (sentence_index != word.sentence_index || sentence.id != word.sentence_id) {
            continue;
        }
        if sentence.query.text != sentence.text
            || (all && !sentence.query.matches(&sentence.text, &sentence.words))
        {
            continue;
        }
        for (token, current) in sentence.words.iter_mut().enumerate() {
            if !all && token != word.token {
                continue;
            }
            if !sentence
                .query
                .controlled
                .get(token)
                .is_some_and(|query| current.matches_query(query))
            {
                continue;
            }
            let basis = match kind {
                Kind::Reading => &sentence.query.raw,
                Kind::Accent if all => &sentence.query.pronunciation,
                Kind::Accent => &sentence.query.predicted,
                _ => &sentence.query.controlled,
            };
            changed |= reset(current, basis.get(token), kind);
        }
    }
    if !changed {
        return false;
    }
    if matches!(kind, Kind::Reading) {
        block.segments.clear();
    } else {
        for segment in &mut block.segments {
            if let Some(sentence) = block.sentences.get(segment.sentence.index) {
                state::project(&sentence.words, std::slice::from_mut(segment));
            }
        }
    }
    matches!(kind, Kind::Reading | Kind::Accent)
}

fn reset(current: &mut state::WordState, baseline: Option<&state::WordState>, kind: Kind) -> bool {
    match kind {
        Kind::Reading => {
            return baseline.is_some_and(|baseline| current.reset_reading(baseline));
        }
        Kind::Pitch => {
            let changed = edited(current, kind);
            for mora in &mut current.morae {
                mora.pitch_curve = [0; 3];
            }
            return changed;
        }
        Kind::Duration => {
            let changed = current.has_duration_edits();
            current.reset_duration();
            return changed;
        }
        Kind::Intonation => {
            let changed = edited(current, kind);
            current.reset_intonation();
            return changed;
        }
        Kind::Accent => {
            if !edited(current, kind) {
                return false;
            }
            let Some(baseline) =
                baseline.filter(|baseline| current.morae.len() == baseline.morae.len())
            else {
                return false;
            };
            for (index, mora) in current.morae.iter_mut().enumerate() {
                mora.code = baseline.morae[index].code;
                mora.accent_edited = false;
            }
        }
    }
    true
}

fn edited(word: &state::WordState, kind: Kind) -> bool {
    match kind {
        Kind::Reading => word.pronunciation_edited,
        Kind::Pitch => word.morae.iter().any(|m| m.pitch_curve != [0; 3]),
        Kind::Duration => word.has_duration_edits(),
        Kind::Intonation => word.morae.iter().any(|m| m.intonation_delta != 0.0),
        Kind::Accent => word.morae.iter().any(|m| m.accent_edited),
    }
}

fn label(kind: Kind, all: bool) -> (&'static str, &'static str) {
    match (kind, all) {
        (Kind::Pitch, false) => ("ピッチ曲線をリセット", "Reset Pitch Contour"),
        (Kind::Pitch, true) => ("すべてのピッチ曲線をリセット", "Reset All Pitch Contours"),
        (Kind::Reading, false) => ("読みをリセット", "Reset Pronunciation"),
        (Kind::Duration, false) => ("長さをリセット", "Reset Duration"),
        (Kind::Intonation, false) => ("イントネーションをリセット", "Reset Intonation"),
        (Kind::Accent, false) => ("アクセントをリセット", "Reset Accent"),
        (Kind::Reading, true) => ("すべての読みをリセット", "Reset All Pronunciations"),
        (Kind::Duration, true) => ("すべての長さをリセット", "Reset All Durations"),
        (Kind::Intonation, true) => (
            "すべてのイントネーションをリセット",
            "Reset All Intonations",
        ),
        (Kind::Accent, true) => ("すべてのアクセントをリセット", "Reset All Accents"),
    }
}

fn reading_label<'a>(locale: Locale, reading: &'a str, source: &str) -> &'a str {
    if source.starts_with("tw-head:") {
        for row in include_str!("../../assets/hokkien-reading-usage.tsv").lines() {
            if let Some((id, labels)) = row.split_once('\t')
                && id == source
                && let Some((japanese, english)) = labels.split_once('\t')
            {
                return tr(locale, japanese, english);
            }
        }
    }
    reading
}
