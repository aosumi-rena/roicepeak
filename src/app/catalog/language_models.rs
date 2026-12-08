use super::{resolve, standalone};
use crate::app::render::{EmotionBinding, VoiceBinding};
use roicepeak::{manifest::VoiceResources, speech_frontend::Language};
use serde::Deserialize;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

#[derive(Deserialize)]
struct Definition {
    languages: Vec<String>,
    rnni: serde_json::Value,
}

pub(super) fn load(
    root: &resolve::Root,
    files: &[PathBuf],
) -> Result<BTreeMap<String, Arc<VoiceBinding>>, String> {
    let mut result = BTreeMap::new();
    if files.len() > Language::ALL.len() {
        return Err("Too many language models for one voice".into());
    }
    for file in files {
        let path = resolve::file(root, file)?;
        let bytes = resolve::read(&path, 8 * 1024 * 1024)?;
        let definition: Definition =
            serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        if definition.languages.is_empty() || definition.languages.len() > Language::ALL.len() {
            return Err("Invalid language model language count".into());
        }
        let languages = definition
            .languages
            .iter()
            .map(|name| {
                Language::from_name(name).ok_or_else(|| format!("Unknown model language {name:?}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let resources = standalone::resources(root.directory.clone(), definition.rnni, &languages)?;
        let emotion_bindings = match &resources {
            VoiceResources::Semantic { reference, .. } => reference
                .expressions
                .keys()
                .map(|key| EmotionBinding {
                    label: key.clone(),
                    key: key.clone(),
                })
                .collect(),
            _ => Vec::new(),
        };
        let binding = Arc::new(VoiceBinding {
            shares_narrator_controls: true,
            source: path,
            source_bytes: Arc::new(bytes),
            metadata_files: Vec::new(),
            resources,
            main_emotion: Some("normal".into()),
            emotion_bindings,
        });
        for language in languages {
            if result
                .insert(language.name().to_owned(), Arc::clone(&binding))
                .is_some()
            {
                return Err(format!("More than one model for {}", language.name()));
            }
        }
    }
    Ok(result)
}
