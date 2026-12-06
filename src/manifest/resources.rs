use super::{Manifest, bytes};
use crate::{
    Result, dnni, invalid,
    language::CharacterCache,
    stylebook::Offsets,
    synthesis::{Edits, Models, Parameters, Synthesizer, VoiceNodes},
    vocoder::Effects,
};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct NeuralResources {
    pub speaker: String,
    pub duration: Option<PathBuf>,
    pub acoustic: Option<PathBuf>,
    pub intonation: Option<PathBuf>,
}

impl NeuralResources {
    fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.duration
            .iter()
            .chain(&self.intonation)
            .chain(&self.acoustic)
    }

    fn parse(&self) -> Result<crate::rnni::VoiceModels> {
        if self.paths().next().is_none()
            || self.speaker.trim().is_empty()
            || self.speaker.len() > 1024
            || self.speaker.contains('\0')
        {
            return Err(invalid("Invalid RNNI voice resources"));
        }
        let read = |path: &PathBuf| {
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rnni"))
            {
                return Err(invalid("Expected an RNNI model file"));
            }
            bytes(path, crate::rnni::MAX_BYTES)
        };
        let duration = self
            .duration
            .as_ref()
            .map(|p| crate::rnni::DurationModel::parse(&read(p)?))
            .transpose()?;
        let intonation = self
            .intonation
            .as_ref()
            .map(|p| crate::rnni::IntonationModel::parse(&read(p)?))
            .transpose()?;
        let acoustic = self
            .acoustic
            .as_ref()
            .map(|p| crate::rnni::AcousticModel::parse(&read(p)?))
            .transpose()?;
        Ok(crate::rnni::VoiceModels {
            speaker: self.speaker.clone(),
            duration,
            intonation,
            acoustic,
        })
    }

    pub(super) fn load(&self, synth: &mut Synthesizer) -> Result<()> {
        synth.set_voice_models(self.parse()?);
        Ok(())
    }

    pub fn validate_standalone(
        &self,
        languages: &[crate::speech_frontend::Language],
    ) -> Result<()> {
        use std::{
            collections::{BTreeMap, BTreeSet},
            io::Read,
        };
        #[derive(serde::Deserialize)]
        struct Header {
            languages: BTreeSet<String>,
            vocab: Vec<Vec<String>>,
            speaker_register_hz: Option<BTreeMap<String, f32>>,
        }
        if languages.is_empty() || self.speaker.trim().is_empty() {
            return Err(invalid(
                "Standalone RNNI voice requires a speaker and languages",
            ));
        }
        let (Some(duration), Some(acoustic)) = (&self.duration, &self.acoustic) else {
            return Err(invalid(
                "Standalone RNNI voice requires duration and acoustic models",
            ));
        };
        for (architecture, path) in [(1, duration), (3, acoustic)] {
            let mut file = std::fs::File::open(path)?;
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rnni"))
                || file.metadata()?.len() > crate::rnni::MAX_BYTES as u64
            {
                return Err(invalid("Expected a bounded RNNI model file"));
            }
            let mut prefix = [0; 16];
            file.read_exact(&mut prefix)?;
            let mut bytes = vec![0; crate::rnni::header_size(&prefix, architecture)?];
            file.read_exact(&mut bytes)?;
            let header: Header =
                serde_json::from_slice(&bytes).map_err(|e| invalid(e.to_string()))?;
            if !header
                .vocab
                .get(1)
                .is_some_and(|v| v.contains(&self.speaker))
                || (architecture == 3
                    && !header
                        .speaker_register_hz
                        .as_ref()
                        .is_some_and(|r| r.contains_key(&self.speaker)))
            {
                return Err(invalid(format!(
                    "RNNI model does not support speaker {:?}",
                    self.speaker
                )));
            }
            for language in languages {
                let key = crate::rnni::language_key(language.token_id());
                if !key.is_some_and(|key| header.languages.contains(key)) {
                    return Err(invalid(format!(
                        "RNNI model does not support {}",
                        language.name()
                    )));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum VoiceResources {
    Native(ModelResources),
    Standalone {
        neural: NeuralResources,
        languages: Vec<crate::speech_frontend::Language>,
    },
    Semantic {
        paths: crate::rnni::SemanticPaths,
        reference: crate::rnni::SemanticReference,
        languages: Vec<crate::speech_frontend::Language>,
    },
}

impl VoiceResources {
    pub fn file_paths(&self) -> Vec<PathBuf> {
        match self {
            Self::Native(resources) => resources.file_paths(),
            Self::Standalone { neural, .. } => neural.paths().cloned().collect(),
            Self::Semantic {
                paths, reference, ..
            } => paths.file_paths(reference),
        }
    }

    pub fn estimated_bytes(&self) -> usize {
        match self {
            Self::Native(resources) => resources.estimated_bytes(),
            Self::Standalone { neural, languages } => {
                neural.speaker.capacity()
                    + neural
                        .paths()
                        .map(|path| crate::memory::path(path))
                        .sum::<usize>()
                    + crate::memory::values(languages)
            }
            Self::Semantic {
                paths,
                reference,
                languages,
            } => {
                paths
                    .file_paths(reference)
                    .iter()
                    .map(crate::memory::path)
                    .sum::<usize>()
                    + crate::memory::values(&reference.phones)
                    + crate::memory::values(&reference.codes)
                    + crate::memory::values(languages)
            }
        }
    }

    pub fn can_rebind(&self, other: &Self) -> bool {
        matches!((self, other), (Self::Native(a), Self::Native(b)) if a.vocoder_effects == b.vocoder_effects)
    }
    pub fn semantic(&self) -> bool {
        matches!(self, Self::Semantic { .. })
    }
    pub fn neutral_only(&self) -> bool {
        match self {
            Self::Native(_) => false,
            Self::Standalone { .. } => true,
            Self::Semantic { reference, .. } => reference.expressions.is_empty(),
        }
    }
    pub fn inference_budget(&self, ordinary: crate::graph::Budget) -> crate::graph::Budget {
        if self.semantic() {
            crate::graph::Budget::semantic()
        } else {
            ordinary
        }
    }

    pub fn load(&self, reuse: Option<&Manifest>) -> Result<Manifest> {
        match self {
            Self::Native(resources) => Manifest::load_resources(resources, reuse),
            Self::Standalone { neural, languages } => Ok(Manifest {
                synth: Synthesizer::standalone(neural.parse()?, languages.clone())?,
                weights: vec![1.0],
                parameters: Parameters::default(),
                edits: Edits::default(),
            }),
            Self::Semantic {
                paths,
                reference,
                languages,
            } => Ok(Manifest {
                synth: Synthesizer::semantic(
                    crate::rnni::SemanticVoice::load(paths, reference)?,
                    languages.clone(),
                ),
                weights: std::iter::once(1.0)
                    .chain(std::iter::repeat_n(0.0, reference.expressions.len()))
                    .collect(),
                parameters: Parameters::default(),
                edits: Edits::default(),
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CharacterCacheResources {
    pub descriptor: PathBuf,
    pub keys: PathBuf,
    pub data: PathBuf,
}
impl CharacterCacheResources {
    pub fn estimated_bytes(&self) -> usize {
        crate::memory::sum([
            crate::memory::path(&self.descriptor),
            crate::memory::path(&self.keys),
            crate::memory::path(&self.data),
        ])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelResources {
    pub neural: Option<NeuralResources>,
    pub phonemes: PathBuf,
    pub language: PathBuf,
    pub intonation: PathBuf,
    pub accent: PathBuf,
    pub acoustic: PathBuf,
    pub vocoder: PathBuf,
    pub stylebook: Vec<u8>,
    pub speaker_vector: Option<Vec<f32>>,
    pub speaker: usize,
    pub offsets: Option<Offsets>,
    pub style_phonemes: Vec<String>,
    pub character_cache: Option<CharacterCacheResources>,
    pub weights: Vec<f32>,
    pub fixed_seeding: bool,
    pub invert_intonation: bool,
    pub vocoder_effects: Effects,
}

impl ModelResources {
    pub fn estimated_bytes(&self) -> usize {
        use crate::memory as m;
        m::sum([
            m::path(&self.phonemes),
            self.neural.as_ref().map_or(0, |r| {
                r.paths().map(|path| m::path(path)).sum::<usize>() + r.speaker.capacity()
            }),
            m::path(&self.language),
            m::path(&self.intonation),
            m::path(&self.accent),
            m::path(&self.acoustic),
            m::path(&self.vocoder),
            m::values(&self.stylebook),
            m::optional(&self.speaker_vector, m::values),
            m::nested(&self.style_phonemes, m::string),
            m::optional(
                &self.character_cache,
                CharacterCacheResources::estimated_bytes,
            ),
            m::values(&self.weights),
            self.vocoder_effects.estimated_bytes(),
        ])
    }

    pub fn file_paths(&self) -> Vec<PathBuf> {
        let mut paths = vec![
            self.phonemes.clone(),
            self.language.clone(),
            self.intonation.clone(),
            self.accent.clone(),
            self.acoustic.clone(),
            self.vocoder.clone(),
        ];
        if let Some(cache) = &self.character_cache {
            paths.extend([
                cache.descriptor.clone(),
                cache.keys.clone(),
                cache.data.clone(),
            ]);
        }
        if let Some(model) = &self.neural {
            paths.extend(model.paths().cloned());
        }
        paths
    }
}

impl Manifest {
    pub fn from_resources(resources: &ModelResources) -> Result<Self> {
        Self::load_resources(resources, None)
    }

    pub fn from_resources_reusing(resources: &ModelResources, source: &Self) -> Result<Self> {
        Self::load_resources(resources, Some(source))
    }

    fn load_resources(resources: &ModelResources, source: Option<&Self>) -> Result<Self> {
        if resources.stylebook.is_empty() || resources.stylebook.len() > 16 * 1024 * 1024 {
            return Err(invalid("catalog stylebook byte limit"));
        }
        let intonation = bytes(&resources.intonation, dnni::MAX_BYTES)?;
        let accent = bytes(&resources.accent, dnni::MAX_BYTES)?;
        let acoustic = bytes(&resources.acoustic, dnni::MAX_BYTES)?;
        let intonation = dnni::parse(&intonation)?;
        let accent = dnni::parse(&accent)?;
        let acoustic = dnni::parse(&acoustic)?;
        let stylebook = dnni::parse(&resources.stylebook)?;
        let offsets = resources.offsets.clone();
        let phones = resources.style_phonemes.clone();
        let speaker = resources.speaker;
        let vector = resources.speaker_vector.as_deref();
        let mut synth = if let Some(source) = source {
            source.synth.rebind_models(
                VoiceNodes {
                    acoustic: &acoustic,
                    intonation: &intonation,
                    accent: &accent,
                    stylebook: &stylebook,
                },
                speaker,
                offsets,
                phones,
                vector,
            )?
        } else {
            let phonemes = bytes(&resources.phonemes, dnni::MAX_BYTES)?;
            let language = bytes(&resources.language, dnni::MAX_BYTES)?;
            let vocoder = bytes(&resources.vocoder, dnni::MAX_BYTES)?;
            let mut synth = Synthesizer::compile(
                Models {
                    phonemes: &dnni::parse(&phonemes)?,
                    language: &dnni::parse(&language)?,
                    intonation: &intonation,
                    accent: &accent,
                    acoustic: &acoustic,
                    vocoder: &dnni::parse(&vocoder)?,
                    stylebook: &stylebook,
                },
                speaker,
                offsets,
                phones,
                vector,
            )?;
            synth.set_vocoder_effects(resources.vocoder_effects.clone());
            if let Some(cache) = &resources.character_cache {
                synth.set_character_cache(CharacterCache::parse(
                    &bytes(&cache.descriptor, 65_536)?,
                    &bytes(&cache.keys, 16 * 1024 * 1024)?,
                    &bytes(&cache.data, crate::tensor::MAX_ELEMENTS * 4)?,
                )?)?;
            }
            synth
        };
        if let Some(model) = &resources.neural {
            model.load(&mut synth)?;
        }
        if resources.weights.len() != synth.emotions().len()
            || resources.weights.iter().any(|v| !v.is_finite())
        {
            return Err(invalid("catalog baseline emotion weights"));
        }
        Ok(Self {
            synth,
            weights: resources.weights.clone(),
            parameters: Parameters {
                fixed_seeding: resources.fixed_seeding,
                invert_intonation: resources.invert_intonation,
                ..Parameters::default()
            },
            edits: Edits::default(),
        })
    }
}
