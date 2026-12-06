use crate::app::{
    dictionary,
    document::{Project, SentenceState, WordState, alignment, ssml, state},
    sentence_edit::WordPositions,
};
use roicepeak::{
    frontend::{Tagger, UserDictionary, UserPartOfSpeech, UserWord},
    japanese::Pronunciation,
    manifest::VoiceResources,
    rnni::SemanticLexicon,
    speech_frontend::Language,
};
use std::path::Path;

fn current(sentence: &SentenceState) -> bool {
    sentence.word_positions.source == sentence.text
        && sentence.word_positions.ranges.len() == sentence.words.len()
        && sentence.word_positions.validate(&sentence.words).is_ok()
}

pub(crate) fn required(project: &Project) -> Result<bool, String> {
    for block in &project.blocks {
        if block.sentences.is_empty() {
            if !block.text.is_empty() {
                return Ok(true);
            }
            continue;
        }
        let mut remainder = block.text.as_str();
        for sentence in &block.sentences {
            let Some(rest) = remainder.strip_prefix(sentence.text.as_str()) else {
                return Ok(true);
            };
            remainder = rest;
            if sentence.ssml.is_some() || !current(sentence) {
                return Ok(true);
            }
        }
        if !remainder.is_empty() {
            return Ok(true);
        }
    }
    project.validate()?;
    Ok(false)
}

fn dictionary_words(snapshot: &dictionary::Snapshot) -> Result<Vec<UserWord>, String> {
    snapshot.validate()?;
    snapshot
        .entries()
        .iter()
        .filter(|entry| !entry.native.opaque)
        .map(|entry| {
            let reading = Pronunciation::new(&entry.word, &entry.reading, entry.accent)
                .map_err(|e| e.to_string())?;
            Ok(UserWord {
                spelling: reading.spelling().into(),
                reading: reading.reading().into(),
                accent: reading.accent(),
                part_of_speech: UserPartOfSpeech::try_from(entry.part_of_speech)
                    .map_err(|e| e.to_string())?,
                priority: entry.priority,
                overwrite_accents: entry.native.overwrite_accents.clone(),
            })
        })
        .collect()
}

fn boundary(word: &WordState) -> bool {
    matches!(word.pos, 0x2000 | 0x2001)
}

fn retainable(old: &WordState, new: &WordState, mixed: Option<Language>) -> bool {
    old.surface == new.surface
        && new.accepts_reading(old, mixed)
        && old.pos == new.pos
        && (old.pronunciation_edited
            || (old.morae.len() == new.morae.len()
                && old.morae.iter().zip(&new.morae).all(|(a, b)| {
                    a.reading == b.reading
                        && a.phones.len() == b.phones.len()
                        && a.phones
                            .iter()
                            .zip(&b.phones)
                            .all(|(a, b)| a.symbol == b.symbol && a.nucleus == b.nucleus)
                })))
}

fn preserve(
    saved: &[WordState],
    fresh: &mut [WordState],
    mixed: Option<Language>,
) -> Result<(), String> {
    let ordinary = |words: &[WordState]| {
        words
            .iter()
            .enumerate()
            .filter_map(|(index, word)| (!boundary(word)).then_some(index))
            .collect::<Vec<_>>()
    };
    let old = ordinary(saved);
    let new = ordinary(fresh);
    let changes = alignment::align(
        &old.iter()
            .map(|i| saved[*i].surface.as_str())
            .collect::<Vec<_>>(),
        &new.iter()
            .map(|i| fresh[*i].surface.as_str())
            .collect::<Vec<_>>(),
    )?;
    for change in changes {
        if change.kind != 0 {
            continue;
        }
        if let (Some(a), Some(b)) = (change.old, change.new) {
            if retainable(&saved[old[a]], &fresh[new[b]], mixed) {
                fresh[new[b]] = saved[old[a]].clone();
            }
        }
    }
    for word in fresh.iter_mut().filter(|word| boundary(word)) {
        if let Some(old) = saved.iter().find(|old| retainable(old, word, None)) {
            *word = old.clone();
        }
    }
    Ok(())
}

pub(crate) fn prepare(
    project: &Project,
    config: Option<&crate::app::render::Config>,
    dictionary_path: Option<&Path>,
    snapshot: &dictionary::Snapshot,
) -> Result<Project, String> {
    if !required(project)? {
        return Ok(project.clone());
    }
    let mut prepared = project.clone();
    let mut lexical: Option<(Tagger, UserDictionary)> = None;
    let mut lexicon: Option<((&Path, Option<&Path>), SemanticLexicon)> = None;
    for block in &mut prepared.blocks {
        block.sync_sentences()?;
        let binding = config.and_then(|c| c.binding(&block.narrator).ok());
        for sentence in &mut block.sentences {
            if current(sentence) && sentence.ssml.is_none() {
                continue;
            }
            let old_words = sentence.words.clone();
            let old_positions = sentence.word_positions.clone();
            if !current(sentence) {
                let language = Language::from_name(&block.narrator.language)
                    .ok_or_else(|| format!("Unsupported language {}", block.narrator.language))?;
                if language == Language::Japanese && lexical.is_none() {
                    let path = dictionary_path
                        .ok_or("Select a Japanese pronunciation dictionary in settings")?;
                    let tagger = Tagger::open(path, &[]).map_err(|e| e.to_string())?;
                    let user = tagger
                        .user_dictionary(&dictionary_words(snapshot)?)
                        .map_err(|e| e.to_string())?;
                    lexical = Some((tagger, user));
                }
                let dictionary = lexical.as_ref().map(|(tagger, user)| (tagger, user));
                let analysis = match binding.map(|voice| &voice.resources) {
                    Some(VoiceResources::Semantic { paths, .. }) => {
                        let files = (paths.lexicon.as_path(), paths.mandarin_readings.as_deref());
                        if lexicon.as_ref().is_none_or(|(key, _)| *key != files) {
                            lexicon = Some((
                                files,
                                SemanticLexicon::load_with_readings(files.0, files.1)
                                    .map_err(|e| e.to_string())?,
                            ));
                        }
                        let lexicon = &lexicon.as_ref().unwrap().1;
                        match state::with_saved_readings(
                            lexicon,
                            language,
                            &sentence.text,
                            &old_words,
                        )? {
                            Some(analysis) => Ok(analysis),
                            None => lexicon.analyze(language, &sentence.text),
                        }
                    }
                    None if matches!(language, Language::Mandarin | Language::Cantonese)
                        && old_words.iter().any(|w| {
                            Language::from_token_id(w.language) == Some(Language::English)
                        }) =>
                    {
                        language.analyze_semantic(&sentence.text, dictionary)
                    }
                    _ => language.analyze(&sentence.text, dictionary),
                }
                .map_err(|e| e.to_string())?;
                let positions = WordPositions::from_analysis(&sentence.text, &analysis)?;
                let mut words = state::from_analysis(&analysis)?;
                let mixed = binding
                    .is_none_or(|b| b.resources.semantic())
                    .then_some(language);
                preserve(&sentence.words, &mut words, mixed)?;
                sentence.words = words;
                sentence.word_positions = positions;
            }
            if let Some(pending) = sentence.ssml.as_ref() {
                ssml::apply(pending, &sentence.word_positions, &mut sentence.words)?;
            }
            sentence.ssml = None;
            if sentence.words != old_words || sentence.word_positions != old_positions {
                sentence.query = Default::default();
            }
        }
    }
    prepared.validate()?;
    Ok(prepared)
}
