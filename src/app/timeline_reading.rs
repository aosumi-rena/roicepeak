use super::mora::Word;
use crate::app::{
    document::Block,
    i18n::{Locale, tr},
    style,
};
use eframe::egui::{self, Rect, Sense, Vec2};
use roicepeak::speech_frontend::Language;

#[derive(Clone, Default)]
pub(super) struct Editor {
    target: Option<(u64, u64, usize)>,
    text: String,
    original: String,
    language: Option<Language>,
    alternate: Option<Language>,
    composition: super::composition::Composition,
    field_id: Option<egui::Id>,
    rect: Option<Rect>,
}

impl Editor {
    pub(super) fn load(ctx: &egui::Context, block: u64) -> Self {
        let mut value = ctx
            .data_mut(|d| d.get_temp::<Self>(egui::Id::new("reading-editor")))
            .unwrap_or_default();
        if value.target.is_some_and(|target| target.0 != block) {
            value = Self::default();
        }
        value
    }

    pub(super) fn store(self, ctx: &egui::Context) {
        ctx.data_mut(|d| d.insert_temp(egui::Id::new("reading-editor"), self));
    }

    pub(super) fn word(
        &mut self,
        ui: &mut egui::Ui,
        block: &mut Block,
        word: &Word,
        card: Rect,
        basis_current: bool,
        semantic: bool,
        locale: Locale,
        error: &mut Option<String>,
    ) -> bool {
        let mut changed = false;
        if !ui.is_enabled() {
            self.target = None;
            self.field_id = None;
            self.composition = super::composition::Composition::default();
            return false;
        }
        let rect = Rect::from_min_size(
            card.min + Vec2::new(0.0, 28.0),
            Vec2::new(card.width(), 32.0),
        );
        let target = (block.id, word.sentence_id, word.token);
        let id = ui.id().with(("word-reading", target));
        let language = Language::from_token_id(word.language);
        let enabled = basis_current
            && language.is_some()
            && (language == Some(Language::Japanese)
                || word.morae.iter().any(|mora| !mora.reading.is_empty()));
        let mut initial = false;
        if self.target != Some(target) {
            let response = ui.interact(
                rect,
                id.with("open"),
                if enabled {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, enabled, &word.text)
            });
            let Some(language) = language.filter(|_| response.clicked()) else {
                return false;
            };
            let Some(sentence) = block.sentences.iter().find(|s| s.id == word.sentence_id) else {
                return false;
            };
            let Some(state) = sentence.words.get(word.token) else {
                return false;
            };
            self.target = Some(target);
            self.language = Some(language);
            self.alternate = Language::from_name(&block.narrator.language)
                .filter(|base| {
                    semantic
                        && sentence.query.raw.get(word.token).is_some_and(|raw| {
                            raw.language == base.token_id()
                                && base.english_loan_reading(&raw.surface).is_some()
                        })
                })
                .and_then(|base| {
                    if language == base {
                        Some(Language::English)
                    } else if language == Language::English {
                        Some(base)
                    } else {
                        None
                    }
                });
            self.text = language.format_reading(&state.token().syllables);
            self.original.clone_from(&self.text);
            self.composition = super::composition::Composition::default();
            initial = true;
            ui.memory_mut(|m| m.request_focus(id));
        }
        self.rect = Some(rect);
        self.field_id = Some(id);
        let focused = initial || ui.memory(|m| m.has_focus(id));
        let (enter, escape) = self.composition.keys(ui, focused);
        ui.painter().rect_filled(rect, 1, egui::Color32::WHITE);
        ui.painter().rect_stroke(
            rect,
            1,
            egui::Stroke::new(1.0, style::BORDER),
            egui::StrokeKind::Inside,
        );
        let font = style::text_font(16.0, &self.text);
        let field = ui.put(
            rect.shrink2(Vec2::new(3.0, 1.0)),
            egui::TextEdit::singleline(&mut self.text)
                .id(id)
                .char_limit(4096)
                .font(font)
                .horizontal_align(egui::Align::Center)
                .vertical_align(egui::Align::Center)
                .margin(egui::Margin::ZERO)
                .frame(egui::Frame::NONE),
        );
        if initial {
            field.request_focus();
            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) {
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(self.text.chars().count()),
                    )));
                state.store(ui.ctx(), id);
            }
        }
        if escape
            || self
                .composition
                .finish(enter || (!initial && field.lost_focus()))
        {
            if !escape && basis_current {
                match self.commit(block) {
                    Ok(value) => changed = value,
                    Err(_) => {
                        *error = Some(format!(
                            "{}\n{}",
                            crate::app::i18n::tr(locale, "読みの編集", "Edit Pronunciation"),
                            self.pronunciation_hint(locale)
                        ));
                    }
                }
            }
            self.target = None;
            self.field_id = None;
            self.composition = super::composition::Composition::default();
            if field.has_focus() {
                ui.memory_mut(|m| m.surrender_focus(id));
            }
        }
        changed
    }

    fn commit(&self, block: &mut Block) -> Result<bool, String> {
        if self.text.trim() == self.original.trim() {
            return Ok(false);
        }
        let (block_id, sentence_id, token_index) = self.target.ok_or("No edited word")?;
        if block.id != block_id {
            return Err("Edited block changed".into());
        }
        let sentence = block
            .sentences
            .iter_mut()
            .find(|s| s.id == sentence_id)
            .ok_or("Sentence changed")?;
        if sentence.query.text != sentence.text
            || !sentence
                .words
                .get(token_index)
                .zip(sentence.query.controlled.get(token_index))
                .is_some_and(|(word, query)| word.matches_query(query))
        {
            return Err("Reading query basis no longer matches the word".into());
        }
        let baseline = sentence
            .query
            .raw
            .get(token_index)
            .ok_or("Reading basis unavailable")?
            .clone();
        let word = sentence.words.get_mut(token_index).ok_or("Word changed")?;
        let language = Language::from_token_id(word.language)
            .filter(|language| Some(*language) == self.language)
            .ok_or("Edited language changed")?;
        let (language, syllables) = language
            .edit_reading(&self.text)
            .map(|reading| (language, reading))
            .or_else(|err| {
                let alternate = self.alternate.ok_or(err)?;
                alternate
                    .edit_reading(&self.text)
                    .map(|reading| (alternate, reading))
            })
            .map_err(|error| error.to_string())?;
        let token = roicepeak::phonemes::Token {
            text: word.surface.clone(),
            language: language.token_id(),
            pos: word.pos,
            syllables,
        };
        let changed = word.replace_reading(&baseline, &token);
        if changed {
            block.segments.clear();
        }
        Ok(changed)
    }

    fn pronunciation_hint(&self, locale: Locale) -> String {
        let hint = |language| {
            crate::app::i18n::text(
                locale,
                match language {
                    Language::Japanese => "Please input a pronunciation using kanas.",
                    Language::Mandarin => "Enter pinyin with tone numbers, e.g. yin2 hang2.",
                    Language::English => "Enter ARPAbet with stress, e.g. HH AH0 L OW1.",
                    Language::Cantonese => "Enter Jyutping with tone numbers, e.g. nei5 hou2.",
                    Language::Hokkien => "Enter a Tâi-lô reading, e.g. guá or gua2.",
                    Language::Shanghainese | Language::Sichuanese => {
                        "Enter a dictionary reading. Separate syllables with spaces."
                    }
                },
            )
        };
        let current = hint(self.language.unwrap_or(Language::Japanese));
        match self.alternate {
            Some(other) => format!("{current}\n{}", hint(other)),
            None => current.to_owned(),
        }
    }
}

pub(super) fn finish_pointer_edit(
    ctx: &egui::Context,
    project: &mut crate::app::document::Project,
    selected: Option<u64>,
    basis_current: bool,
    visible: bool,
    ui_enabled: bool,
    locale: Locale,
    error: &mut Option<String>,
) -> bool {
    let mut changed = false;
    let Some(mut editor) = ctx.data_mut(|d| d.get_temp::<Editor>(egui::Id::new("reading-editor")))
    else {
        return false;
    };
    let Some(target) = editor.target else {
        return false;
    };
    if !ui_enabled {
        editor.target = None;
        editor.field_id = None;
        editor.composition = super::composition::Composition::default();
        editor.store(ctx);
        return false;
    }
    editor.composition.refresh(ctx, editor.field_id, true);
    let outside = ctx.input(|input| {
        input.pointer.any_pressed()
            && input
                .pointer
                .interact_pos()
                .is_some_and(|p| editor.rect.is_some_and(|r| !r.contains(p)))
    });
    if editor
        .composition
        .finish(outside || selected != Some(target.0) || !visible)
    {
        if basis_current {
            if let Some(block) = project.blocks.iter_mut().find(|b| b.id == target.0) {
                match editor.commit(block) {
                    Ok(value) => changed = value,
                    Err(_) => {
                        *error = Some(editor.pronunciation_hint(locale));
                    }
                }
            }
        }
        editor.target = None;
        editor.field_id = None;
        editor.composition = super::composition::Composition::default();
    }
    editor.store(ctx);
    changed
}

pub(super) fn header_help(response: egui::Response, word: &Word, locale: Locale) {
    if !response.hovered() {
        return;
    }
    let Some(entry) = Language::from_token_id(word.language)
        .and_then(|lang| roicepeak::speech_frontend::regional::entry(lang, &word.text))
    else {
        return;
    };
    let forms = entry
        .written_forms()
        .filter(|(status, _)| matches!(*status, "ambiguous_spelling" | "review_reverse"));
    let choices = entry.readings().nth(1).is_some();
    if forms.is_some() || choices || entry.partial() || entry.estimated() {
        response.on_hover_ui(|ui| {
            if let Some((_, headwords)) = forms {
                ui.label(tr(locale, "表記を確認", "Check spelling"));
                ui.label(headwords.collect::<Vec<_>>().join(" / "));
            }
            if entry.estimated() {
                ui.label(crate::app::i18n::text(locale, "Estimated pronunciation"));
            }
            if choices {
                ui.label(tr(
                    locale,
                    "右クリックで読みを選択",
                    "Right-click to choose a pronunciation.",
                ));
            }
            if entry.partial() {
                ui.label(tr(
                    locale,
                    "ほかの読みがある可能性があります",
                    "Other readings may exist.",
                ));
            }
        });
    }
}
