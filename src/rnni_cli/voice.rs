use super::{read, semantic_budget};
use roicepeak::{
    Error, Result,
    rnni::{SemanticPaths, SemanticReference, SemanticVoice},
    speech_frontend::Language,
    wave::{self, Encoding},
};
use serde::Deserialize;
use std::{
    fs::OpenOptions,
    path::{Component, Path, PathBuf},
};

#[derive(Deserialize)]
struct Profile {
    rnni: Option<Models>,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    language_models: Vec<PathBuf>,
}

#[derive(Deserialize)]
struct LanguageModels {
    languages: Vec<String>,
    rnni: Models,
}

#[derive(Deserialize)]
struct Models {
    #[serde(flatten)]
    paths: SemanticPaths,
    reference: SemanticReference,
}

pub(super) fn speak(
    root: &str,
    profile: &str,
    language: &str,
    text: &str,
    destination: &str,
    seed: u32,
) -> Result<()> {
    let root = Path::new(root).canonicalize()?;
    let resolve = |p: &Path| -> Result<PathBuf> {
        if p.as_os_str().is_empty()
            || p.components()
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return Err(Error("Expected a model-root-relative resource path".into()));
        }
        let file = root.join(p).canonicalize()?;
        if !file.starts_with(&root) {
            return Err(Error("Resource path escapes voice root".into()));
        }
        Ok(file)
    };
    let profile: Profile = serde_json::from_slice(&read(profile, 2 * 1024 * 1024)?)
        .map_err(|e| Error(e.to_string()))?;
    let language =
        Language::from_name(language).ok_or_else(|| Error("Unknown speech language".into()))?;
    if profile.language_models.len() > Language::ALL.len() {
        return Err(Error("Too many language models for one voice".into()));
    }
    let mut selected = None;
    for file in &profile.language_models {
        let path = resolve(file)?;
        let path = path
            .to_str()
            .ok_or_else(|| Error("Invalid model path".into()))?;
        let group: LanguageModels = serde_json::from_slice(&read(path, 8 * 1024 * 1024)?)
            .map_err(|e| Error(e.to_string()))?;
        if group.languages.iter().any(|name| name == language.name())
            && selected.replace(group.rnni).is_some()
        {
            return Err(Error(format!(
                "More than one model for {}",
                language.name()
            )));
        }
    }
    let models = selected
        .or_else(|| {
            profile
                .rnni
                .filter(|_| profile.languages.iter().any(|name| name == language.name()))
        })
        .ok_or_else(|| {
            Error(format!(
                "Voice has no semantic model for {}",
                language.name()
            ))
        })?;
    let Models {
        mut paths,
        mut reference,
    } = models;
    paths.semantic = resolve(&paths.semantic)?;
    paths.prior = resolve(&paths.prior)?;
    paths.waveform = resolve(&paths.waveform)?;
    paths.lexicon = resolve(&paths.lexicon)?;
    paths.text_encoder = paths.text_encoder.map(|p| resolve(&p)).transpose()?;
    paths.mandarin_readings = paths.mandarin_readings.map(|p| resolve(&p)).transpose()?;
    reference.conditioning = resolve(&reference.conditioning)?;
    reference.text_features = reference.text_features.map(|p| resolve(&p)).transpose()?;
    reference.validate()?;
    for path in reference.expressions.values_mut() {
        *path = resolve(path)?;
    }
    let text = String::from_utf8(read(text, 65_536)?)
        .map_err(|_| Error("Speech text must be UTF-8".into()))?;
    let voice = SemanticVoice::load(&paths, &reference)?;
    let speech = voice.speak(language, &text, seed, None, semantic_budget)?;
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(destination)?;
    wave::write(
        &mut file,
        &speech.pcm,
        voice.sample_rate(),
        Encoding::Float32,
    )?;
    file.sync_all()?;
    println!(
        "{}",
        serde_json::json!({"sample_rate":voice.sample_rate(),"samples":speech.pcm.rows(),"phones":speech.phones,"codes":speech.codes})
    );
    Ok(())
}
