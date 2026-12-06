use super::SemanticLexicon;
use crate::{Result, invalid, japanese::Analysis, phonemes::Syllable, speech_frontend::Language};
use serde::Deserialize;
use std::collections::HashMap;

type Weights = HashMap<String, i16>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    minimum_logit: u16,
    minimum_context: u16,
    classes: HashMap<String, String>,
    suffixes: Vec<(String, usize, String)>,
    shared: Weights,
    words: HashMap<String, Word>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Word {
    readings: [String; 2],
    bias: i16,
    shared: bool,
    weights: Weights,
}

struct Pronunciation {
    ids: Vec<usize>,
    syllables: Vec<Syllable>,
}

pub(super) struct Homographs {
    definition: Definition,
    choices: HashMap<String, [Pronunciation; 2]>,
}

impl Definition {
    pub(super) fn bind(mut self, lexicon: &SemanticLexicon) -> Result<Homographs> {
        let mut choices = HashMap::new();
        for (word, entry) in &self.words {
            if word.is_empty() || !word.bytes().all(|b| b.is_ascii_lowercase()) {
                return Err(invalid("Invalid English homograph"));
            }
            let [a, b] = &entry.readings;
            let parse = |reading: &str| -> Result<Pronunciation> {
                let syllables = Language::English.edit_reading(reading)?;
                let mut ids = Vec::new();
                for syllable in &syllables {
                    lexicon.english(&mut ids, syllable)?;
                }
                Ok(Pronunciation { ids, syllables })
            };
            if let (Ok(first), Ok(second)) = (parse(a), parse(b))
                && first.ids != second.ids
            {
                choices.insert(word.clone(), [first, second]);
            }
        }
        self.words.retain(|word, _| choices.contains_key(word));
        Ok(Homographs {
            definition: self,
            choices,
        })
    }

    fn class<'a>(&'a self, word: Option<&str>) -> &'a str {
        match word {
            None => "edge",
            Some("~") => "masked",
            Some(word) => {
                if let Some(class) = self.classes.get(word) {
                    return class;
                }
                self.suffixes
                    .iter()
                    .find(|(suffix, min, _)| word.len() >= *min && word.ends_with(suffix))
                    .map_or("open", |(_, _, class)| class.as_str())
            }
        }
    }

    fn choose(&self, word: &str, before: &str, after: &str) -> Option<usize> {
        let entry = self.words.get(word)?;
        let [p1, p2] = neighbors(before, true);
        let [n1, n2] = neighbors(after, false);
        let mut neighbors = [p1, p2, n1, n2];
        for neighbor in neighbors.iter_mut().flatten() {
            if neighbor == word
                || neighbor.strip_suffix('s') == Some(word)
                || word.strip_suffix('s') == Some(neighbor.as_str())
            {
                *neighbor = "~".into();
            }
        }
        if neighbors.iter().flatten().all(|w| w == "~") {
            return None;
        }
        let classes = neighbors.each_ref().map(|v| self.class(v.as_deref()));
        let mut evidence = 0i32;
        let mut add = |key: String| {
            evidence += i32::from(*entry.weights.get(&key).unwrap_or(&0));
            if entry.shared {
                evidence += i32::from(*self.shared.get(&key).unwrap_or(&0));
            }
        };
        for ((pos, neighbor), class) in ["P1", "P2", "N1", "N2"].iter().zip(neighbors).zip(classes)
        {
            add(format!("{pos}={class}"));
            if let Some(value) = neighbor
                && value != "~"
            {
                add(format!("{pos}@{value}"));
            }
        }
        let [p1, p2, n1, n2] = classes;
        add(format!("PN={p1}/{n1}"));
        add(format!("PP={p2}/{p1}"));
        add(format!("NN={n1}/{n2}"));
        let score = evidence + i32::from(entry.bias);
        (score != 0
            && score.abs() >= i32::from(self.minimum_logit)
            && score.signum() * evidence >= i32::from(self.minimum_context))
        .then_some(usize::from(score > 0))
    }
}

fn joined(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '\'' | '’' | '-' | '‐' | '‑')
}

fn neighbors(mut side: &str, left: bool) -> [Option<String>; 2] {
    let mut out = [None, None];
    let space = |c: char| c.is_ascii_whitespace() || c == '\u{b}';
    let letter = |c: char| c.is_ascii_alphabetic() || matches!(c, '\'' | '’');
    for slot in &mut out {
        let trimmed = if left {
            side.trim_end_matches(space)
        } else {
            side.trim_start_matches(space)
        };
        if trimmed.len() == side.len() {
            break;
        }
        let word;
        if left {
            side = trimmed.trim_end_matches(letter);
            word = &trimmed[side.len()..];
        } else {
            side = trimmed.trim_start_matches(letter);
            word = &trimmed[..trimmed.len() - side.len()];
        }
        if word.split(['\'', '’']).any(str::is_empty) {
            break;
        }
        *slot = Some(word.to_ascii_lowercase().replace('’', "'"));
    }
    out
}

impl Homographs {
    pub(super) fn apply(
        &self,
        analysis: &mut Analysis,
        keep: &impl Fn(usize) -> bool,
        lexicon: &SemanticLexicon,
    ) -> Result<()> {
        let Some(text) = analysis.input_text.as_deref() else {
            return Ok(());
        };
        let english = Language::English.token_id();
        if analysis.input_ranges.len() != analysis.tokens.len()
            || analysis.predict.len() != analysis.tokens.len()
        {
            return Err(invalid("English analysis has inconsistent token metadata"));
        }
        let mut start = 0;
        while start < analysis.tokens.len() {
            let mut end = start;
            while end < analysis.tokens.len() && analysis.tokens[end].language == english {
                end += 1;
            }
            if start == end {
                start += 1;
                continue;
            }
            let spans = &analysis.input_ranges[start..end];
            let (Some(first), Some(last)) = (&spans[0], &spans[spans.len() - 1]) else {
                start = end;
                continue;
            };
            for i in start..end {
                let token = &mut analysis.tokens[i];
                if keep(i) {
                    continue;
                }
                let Some(choices) = self.choices.get(&token.text) else {
                    continue;
                };
                let Some(r) = analysis.input_ranges[i].as_ref() else {
                    continue;
                };
                if text.get(r.clone()) != Some(token.text.as_str())
                    || text[..r.start].ends_with(joined)
                    || text[r.end..].starts_with(joined)
                {
                    continue;
                }
                let (Some(before), Some(after)) =
                    (text.get(first.start..r.start), text.get(r.end..last.end))
                else {
                    continue;
                };
                let Some(index) = self.definition.choose(&token.text, before, after) else {
                    continue;
                };
                let mut actual = Vec::new();
                if token
                    .syllables
                    .iter()
                    .all(|s| lexicon.english(&mut actual, s).is_ok())
                    && actual == choices[1 - index].ids
                {
                    token.syllables.clone_from(&choices[index].syllables);
                    analysis.predict[i] = vec![false; token.syllables.len()];
                }
            }
            start = end;
        }
        Ok(())
    }
}
