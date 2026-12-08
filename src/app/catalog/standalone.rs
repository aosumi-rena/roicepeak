use super::{
    EmotionMetadata, PortraitSources, Voice, artwork, inheritance::Resolved, labels::Labels,
    metadata, resolve,
};
use crate::app::render::{EmotionBinding, VoiceBinding};
use roicepeak::{
    manifest::{NeuralResources, VoiceResources},
    speech_frontend::Language,
};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Deserialize)]
struct Description {
    name: String,
    languages: Vec<String>,
    version: u32,
    #[serde(default)]
    vendor: String,
    #[serde(default)]
    can_commercial: bool,
    artwork: Option<Artwork>,
    key_color: Option<String>,
    standing_pic_default_region: Option<[i32; 4]>,
    standing_pic_side_panel_region: Option<[i32; 4]>,
    emotions: Option<serde_json::Value>,
    styles: Option<serde_json::Value>,
    rnni: serde_json::Value,
}

#[derive(Deserialize)]
struct Semantic {
    #[serde(flatten)]
    paths: roicepeak::rnni::SemanticPaths,
    reference: roicepeak::rnni::SemanticReference,
}

pub(super) fn resources(
    root: PathBuf,
    value: serde_json::Value,
    languages: &[Language],
) -> Result<VoiceResources, String> {
    if [
        "semantic",
        "prior",
        "waveform",
        "lexicon",
        "reference",
        "text_encoder",
        "mandarin_readings",
    ]
    .iter()
    .any(|key| value.get(key).is_some())
    {
        if ["duration", "acoustic", "intonation"]
            .iter()
            .any(|key| value.get(key).is_some())
        {
            return Err("Semantic voice cannot also declare frame acoustic models".into());
        }
        let Semantic {
            mut paths,
            mut reference,
        } = serde_json::from_value(value).map_err(|e| format!("Semantic voice metadata: {e}"))?;
        if languages.contains(&Language::Japanese)
            || (languages.contains(&Language::Mandarin) && paths.text_encoder.is_none())
        {
            return Err("Semantic voice requires a supported language and a contextual text model for Mandarin".into());
        }
        reference.validate().map_err(|e| e.to_string())?;
        let root = resolve::Root::plain(root);
        for path in [
            &mut paths.semantic,
            &mut paths.prior,
            &mut paths.waveform,
            &mut paths.lexicon,
            &mut reference.conditioning,
        ]
        .into_iter()
        .chain(&mut paths.text_encoder)
        .chain(&mut paths.mandarin_readings)
        .chain(&mut reference.text_features)
        .chain(reference.expressions.values_mut())
        {
            *path = resolve::file(&root, path)?;
        }
        return Ok(VoiceResources::Semantic {
            paths,
            reference,
            languages: languages.to_vec(),
        });
    }
    let neural: NeuralResources =
        serde_json::from_value(value).map_err(|e| format!("Frame acoustic voice metadata: {e}"))?;
    let neural = metadata::neural_resources(&root, neural)?;
    neural
        .validate_standalone(languages)
        .map_err(|e| e.to_string())?;
    Ok(VoiceResources::Standalone {
        neural,
        languages: languages.to_vec(),
    })
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Artwork {
    Image(PathBuf),
    Images {
        avatar: Option<PathBuf>,
        portrait: Option<PathBuf>,
    },
}

pub(super) fn load(
    root: &resolve::Root,
    source: &Path,
    bytes: Arc<Vec<u8>>,
    labels: Arc<Labels>,
    resolved: Resolved,
    inspect_portraits: bool,
) -> Result<Voice, String> {
    let profile: Description = serde_json::from_value(serde_json::Value::Object(resolved.fields))
        .map_err(|e| format!("Standalone RNNI voice metadata: {e}"))?;
    metadata::text(&profile.name)?;
    if profile.version > i32::MAX as u32 {
        return Err("Standalone voice version exceeds the VPP narrator version range".into());
    }
    if !profile.vendor.is_empty() {
        metadata::text(&profile.vendor)?;
    }
    if profile.languages.is_empty() || profile.languages.len() > Language::ALL.len() {
        return Err("Standalone RNNI voice requires supported languages".into());
    }
    let mut languages = Vec::with_capacity(profile.languages.len());
    for name in &profile.languages {
        let language = match name.as_str() {
            "en" => Some(Language::English),
            "zh" => Some(Language::Mandarin),
            "yue" => Some(Language::Cantonese),
            "ja" => Some(Language::Japanese),
            name => Language::from_name(name),
        }
        .ok_or_else(|| format!("Unknown language {name:?} for standalone RNNI voice"))?;
        if languages.contains(&language) {
            return Err(format!("Repeated standalone RNNI voice language {name:?}"));
        }
        languages.push(language);
    }
    let resources = resources(resolved.neural_root, profile.rnni, &languages)?;
    let mut emotions = vec![EmotionMetadata {
        key: "normal".into(),
        label: "Normal".into(),
        is_main: true,
        enabled: true,
    }];
    let mut emotion_bindings = Vec::new();
    if let VoiceResources::Semantic { reference, .. } = &resources {
        for key in reference.expressions.keys() {
            emotions.push(EmotionMetadata {
                key: key.clone(),
                label: key.clone(),
                is_main: false,
                enabled: true,
            });
            emotion_bindings.push(EmotionBinding {
                key: key.clone(),
                label: key.clone(),
            });
        }
    }
    let available = |key: &str| emotions.iter().any(|row| row.key == key);
    for value in [profile.emotions, profile.styles].into_iter().flatten() {
        let valid = match value {
            serde_json::Value::Array(names) => names
                .iter()
                .all(|name| name.as_str().is_some_and(available)),
            serde_json::Value::Object(rows) => rows.keys().all(|name| available(name)),
            _ => false,
        };
        if !valid {
            return Err(
                "Standalone voice declares an emotion without a conditioning vector".into(),
            );
        }
    }
    let (avatar, portrait) = match profile.artwork {
        Some(Artwork::Image(path)) => (Some(path.clone()), Some(path)),
        Some(Artwork::Images { avatar, portrait }) => (avatar, portrait),
        None => (None, None),
    };
    let artwork_root = resolve::Root::plain(resolved.artwork_root);
    let file = |path: Option<PathBuf>| {
        path.and_then(|path| {
            resolve::file(&artwork_root, &path)
                .map_err(|e| root.problem(format!("Optional artwork: {e}")))
                .ok()
        })
    };
    let avatar_file = file(avatar);
    let avatar = avatar_file.as_ref().and_then(|path| {
        resolve::read(path, 2 * 1024 * 1024)
            .and_then(|bytes| artwork::validate_image(&bytes).map(|_| bytes))
            .map_err(|e| root.problem(format!("Optional avatar: {e}")))
            .ok()
    });
    let portrait_sources = PortraitSources::standalone(
        root,
        Arc::clone(&bytes),
        avatar_file,
        file(portrait),
        profile.standing_pic_default_region,
        profile.standing_pic_side_panel_region,
    );
    let portrait_main = if inspect_portraits {
        portrait_sources
            .load("normal")
            .map_err(|e| root.problem(format!("Optional portrait: {e}")))
            .unwrap_or(None)
    } else {
        None
    };
    Ok(Voice {
        key: format!("{}@{}", profile.name, profile.version),
        collection_name: profile.name.clone(),
        name: profile.name,
        labels,
        version: profile.version,
        vendor: profile.vendor,
        default_language: languages.first().copied(),
        languages: languages.iter().map(|l| l.name().to_owned()).collect(),
        emotions,
        can_commercial: profile.can_commercial,
        color: profile
            .key_color
            .as_deref()
            .map(metadata::key_color)
            .transpose()?
            .unwrap_or([96, 128, 155]),
        avatar,
        portrait_main,
        portrait_sources,
        language_models: Default::default(),
        binding: VoiceBinding {
            shares_narrator_controls: false,
            source: source.to_owned(),
            source_bytes: bytes,
            metadata_files: resolved.dependencies,
            resources,
            main_emotion: Some("normal".into()),
            emotion_bindings,
        },
    })
}
