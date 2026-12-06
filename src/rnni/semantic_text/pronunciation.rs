use super::SemanticLexicon;
use crate::{
    Result, invalid,
    japanese::Analysis,
    phonemes::{Syllable, Token},
    speech_frontend::{Language, cantonese_entry},
};
use serde::Deserialize;
use std::{collections::HashMap, ops::Range};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Context {
    Any,
    Left(char),
    Right(char),
    Neighbors(char, char),
    PreviousReading(String),
    NextReading(String),
    Word(String, usize),
}

#[derive(Deserialize)]
pub(super) struct DeclaredReading(char, String, String, Context);

struct Rule {
    context: Context,
    syllable: Option<Syllable>,
}

#[derive(Default)]
pub(super) struct Readings {
    rules: HashMap<char, HashMap<String, Vec<Rule>>>,
    compounds: Vec<Box<str>>,
    longest: usize,
}

fn han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{323af}')
}

fn syllable(reading: &str) -> Result<Syllable> {
    if reading.len() > 32 {
        return Err(invalid("Invalid contextual Cantonese reading"));
    }
    let mut syllables = Language::Cantonese.edit_reading(reading)?;
    if syllables.len() != 1 || syllables[0].reading != reading {
        return Err(invalid("Expected one tone-numbered Cantonese syllable"));
    }
    Ok(syllables.remove(0))
}

impl Readings {
    pub(super) fn new(
        rows: Vec<DeclaredReading>,
        mut compounds: Vec<Box<str>>,
        lexicon: &SemanticLexicon,
    ) -> Result<Self> {
        let mut longest = 0;
        for word in &compounds {
            if !word.chars().all(han) || !(2..=64).contains(&word.chars().count()) {
                return Err(invalid("Invalid Cantonese compound"));
            }
            longest = longest.max(word.len());
        }
        compounds.sort_unstable();
        compounds.dedup();
        let mut readings = Self {
            compounds,
            longest,
            ..Self::default()
        };
        for DeclaredReading(glyph, from, to, context) in rows {
            if !han(glyph)
                || matches!(&context, Context::Word(word, i) if word.chars().nth(*i) != Some(glyph))
            {
                return Err(invalid("Invalid Cantonese reading context"));
            }
            syllable(&from)?;
            let next = syllable(&to)?;
            let supported = from != to
                && lexicon
                    .han(&mut Vec::new(), Language::Cantonese, &next, None, None)
                    .is_ok();
            readings
                .rules
                .entry(glyph)
                .or_default()
                .entry(from)
                .or_default()
                .push(Rule {
                    context,
                    syllable: supported.then_some(next),
                });
        }
        Ok(readings)
    }

    pub(super) fn apply(
        &self,
        analysis: &mut Analysis,
        keep: &impl Fn(usize) -> bool,
        lexicon: &SemanticLexicon,
    ) -> Result<()> {
        if self.rules.is_empty() && self.compounds.is_empty() {
            return Ok(());
        }
        let Some(text) = analysis.input_text.as_deref() else {
            return Ok(());
        };
        if analysis.input_ranges.len() != analysis.tokens.len() {
            return Err(invalid("Cantonese tokens and source ranges disagree"));
        }
        let span = |i: usize, token: &Token| -> Option<Range<usize>> {
            let r = analysis.input_ranges[i].as_ref()?;
            let mut glyphs = token.text.chars();
            (token.language == Language::Cantonese.token_id()
                && token.syllables.len() == 1
                && glyphs.next().is_some_and(han)
                && glyphs.next().is_none()
                && text.get(r.clone()) == Some(token.text.as_str())
                && !keep(i))
            .then(|| r.clone())
        };
        let mut i = 0;
        while i < analysis.tokens.len() {
            let start = i;
            i += 1;
            let Some(mut run) = span(start, &analysis.tokens[start]) else {
                continue;
            };
            while i < analysis.tokens.len()
                && let Some(next) = span(i, &analysis.tokens[i])
                && next.start == run.end
            {
                run.end = next.end;
                i += 1;
            }
            self.apply_run(&text[run], &mut analysis.tokens[start..i], lexicon);
        }
        Ok(())
    }

    fn compound<'a>(&self, text: &'a str, minimum: usize) -> Option<&'a str> {
        let end = text.floor_char_boundary(self.longest.min(text.len()));
        if minimum >= end {
            return None;
        }
        let prefix = &text[..end];
        std::iter::once(end)
            .chain(prefix.char_indices().rev().map(|(i, _)| i))
            .take_while(|&len| len > minimum)
            .map(|len| &text[..len])
            .find(|word| {
                self.compounds
                    .binary_search_by(|item| item.as_ref().cmp(word))
                    .is_ok()
            })
    }

    fn words<'a>(
        &self,
        text: &'a str,
        count: usize,
        compounds: bool,
    ) -> Option<Vec<(&'a str, usize, &'static str)>> {
        let mut rest = text;
        let mut words = Vec::with_capacity(count);
        while !rest.is_empty() {
            let (word, reading) = cantonese_entry(rest)?;
            if compounds && let Some(compound) = self.compound(rest, word.len()) {
                for (i, (offset, ch)) in compound.char_indices().enumerate() {
                    let glyph = &compound[offset..offset + ch.len_utf8()];
                    let (_, reading) = cantonese_entry(glyph)?;
                    words.push((compound, i, reading));
                }
                rest = &rest[compound.len()..];
            } else {
                let first = words.len();
                words.extend(
                    reading
                        .split_ascii_whitespace()
                        .enumerate()
                        .map(|(i, r)| (word, i, r)),
                );
                if words.len() - first != word.chars().count() {
                    return None;
                }
                rest = &rest[word.len()..];
            }
        }
        (words.len() == count).then_some(words)
    }

    fn apply_run(&self, text: &str, tokens: &mut [Token], lexicon: &SemanticLexicon) {
        let Some(mut words) = self.words(text, tokens.len(), false) else {
            return;
        };
        if words
            .iter()
            .zip(tokens.iter())
            .any(|(&(_, _, reading), token)| token.syllables[0].reading != reading)
        {
            return;
        }
        if !self.compounds.is_empty() {
            let Some(segmented) = self.words(text, tokens.len(), true) else {
                return;
            };
            words = segmented;
            for (token, &(_, _, reading)) in tokens.iter_mut().zip(&words) {
                if token.syllables[0].reading != reading
                    && let Ok(next) = syllable(reading)
                    && lexicon
                        .han(&mut Vec::new(), Language::Cantonese, &next, None, None)
                        .is_ok()
                {
                    token.syllables[0] = next;
                }
            }
        }
        if self.rules.is_empty() {
            return;
        }
        let mut edits = Vec::new();
        for (i, token) in tokens.iter().enumerate() {
            let glyph = token.text.chars().next().unwrap();
            let Some(rules) = self
                .rules
                .get(&glyph)
                .and_then(|r| r.get(&token.syllables[0].reading))
            else {
                continue;
            };
            let left = i.checked_sub(1).map(|j| &tokens[j]);
            let right = tokens.get(i + 1);
            let left_char = left.and_then(|t| t.text.chars().next()).unwrap_or('^');
            let right_char = right.and_then(|t| t.text.chars().next()).unwrap_or('$');
            let matched = rules.iter().find(|rule| match &rule.context {
                Context::Any => true,
                Context::Left(ch) => *ch == left_char,
                Context::Right(ch) => *ch == right_char,
                Context::Neighbors(a, b) => (*a, *b) == (left_char, right_char),
                Context::PreviousReading(s) => {
                    s == left.map_or("^", |t| t.syllables[0].reading.as_str())
                }
                Context::NextReading(s) => {
                    s == right.map_or("$", |t| t.syllables[0].reading.as_str())
                }
                Context::Word(word, j) => (word.as_str(), *j) == (words[i].0, words[i].1),
            });
            if let Some(syllable) = matched.and_then(|rule| rule.syllable.as_ref()) {
                edits.push((i, syllable));
            }
        }
        for (i, syllable) in edits {
            tokens[i].syllables[0].clone_from(syllable);
        }
    }
}
