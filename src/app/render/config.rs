use crate::app::document::{VoiceRef, VoiceSourceInfo, resolve_source};
use roicepeak::manifest::VoiceResources;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};
#[derive(Clone, Debug)]
pub struct Config {
    pub value_policy: roicepeak::scalar_layers::ValuePolicy,
    pub dictionary: Option<PathBuf>,
    pub voices: Arc<BTreeMap<String, VoiceModels>>,
    pub selections: Arc<[VoiceSource]>,
}
impl PartialEq for Config {
    fn eq(&self, other: &Self) -> bool {
        self.value_policy == other.value_policy
            && self.dictionary == other.dictionary
            && (Arc::ptr_eq(&self.voices, &other.voices) || self.voices == other.voices)
            && (Arc::ptr_eq(&self.selections, &other.selections)
                || self.selections == other.selections)
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceSource {
    pub identity: String,
    pub languages: Vec<String>,
    pub version: u32,
    pub binding_key: String,
}
impl VoiceSourceInfo for VoiceSource {
    fn identity(&self) -> &str {
        &self.identity
    }
    fn languages(&self) -> &[String] {
        &self.languages
    }
    fn version(&self) -> u32 {
        self.version
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceModels {
    pub primary: VoiceBinding,
    pub by_language: BTreeMap<String, Arc<VoiceBinding>>,
}
impl VoiceModels {
    pub fn bindings(&self) -> impl Iterator<Item = &VoiceBinding> {
        std::iter::once(&self.primary).chain(self.by_language.values().map(Arc::as_ref))
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceBinding {
    pub source: PathBuf,
    pub shares_narrator_controls: bool,
    pub source_bytes: Arc<Vec<u8>>,
    pub metadata_files: Vec<(PathBuf, Vec<u8>)>,
    pub resources: VoiceResources,
    pub main_emotion: Option<String>,
    pub emotion_bindings: Vec<EmotionBinding>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct EmotionBinding {
    pub label: String,
    pub key: String,
}
impl Config {
    pub fn from_catalog(
        dictionary: Option<PathBuf>,
        catalog: &crate::app::catalog::Catalog,
    ) -> Result<Self, String> {
        let config = Self {
            value_policy: Default::default(),
            dictionary,
            voices: Arc::new(
                catalog
                    .voices
                    .iter()
                    .map(|voice| {
                        (
                            voice.key.clone(),
                            VoiceModels {
                                primary: voice.binding.clone(),
                                by_language: voice.language_models.clone(),
                            },
                        )
                    })
                    .collect(),
            ),
            selections: catalog
                .voices
                .iter()
                .map(|voice| VoiceSource {
                    identity: voice.collection_name.clone(),
                    languages: voice.languages.clone(),
                    version: voice.version,
                    binding_key: voice.key.clone(),
                })
                .collect(),
        };
        config.validate()?;
        Ok(config)
    }
    pub fn binding(&self, reference: &VoiceRef) -> Result<&VoiceBinding, String> {
        if roicepeak::speech_frontend::Language::from_name(&reference.language).is_none() {
            return Err(format!(
                "No text frontend for language {:?}",
                reference.language
            ));
        }
        let selected = resolve_source(reference, &self.selections)
            .ok_or_else(|| format!("Unavailable narrator {reference}"))?;
        self.voices
            .get(&selected.binding_key)
            .map(|models| {
                models
                    .by_language
                    .get(&reference.language)
                    .map_or(&models.primary, Arc::as_ref)
            })
            .ok_or_else(|| format!("No model binding for narrator {reference}"))
    }
    pub(super) fn validate(&self) -> Result<(), String> {
        if self.voices.is_empty()
            || self.voices.len() > 256
            || self.selections.len() != self.voices.len()
        {
            return Err("The catalog must contain 1 to 256 resolved voices".into());
        }
        if self
            .dictionary
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err("Invalid Japanese dictionary path".into());
        }
        for source in self.selections.iter() {
            if source.identity.is_empty()
                || source.identity.len() > 4096
                || source.languages.is_empty()
                || !self.voices.contains_key(&source.binding_key)
            {
                return Err("Invalid narrator selection metadata".into());
            }
        }
        for (name, voice) in self
            .voices
            .iter()
            .flat_map(|(name, models)| models.bindings().map(move |binding| (name, binding)))
        {
            if name.is_empty()
                || name.len() > 4096
                || voice.source.as_os_str().is_empty()
                || voice.source_bytes.is_empty()
                || voice.source_bytes.len() > 8 * 1024 * 1024
                || voice.emotion_bindings.len() > 1024
            {
                return Err("Invalid narrator/resource binding".into());
            }
            let mut labels = BTreeSet::new();
            let mut keys = BTreeSet::new();
            for EmotionBinding { label, key } in &voice.emotion_bindings {
                if label.is_empty() || key.is_empty() || label.len() > 4096 || key.len() > 4096 {
                    return Err("Invalid emotion label binding".into());
                }
                if !labels.insert(label)
                    || !keys.insert(key)
                    || voice.main_emotion.as_ref() == Some(key)
                {
                    return Err("Emotion controls require unique labels and engine keys distinct from the main emotion".into());
                }
            }
        }
        Ok(())
    }
}
