use super::{Models, Provider, Synthesizer};
use crate::{
    Result,
    acoustic::LegacyAcoustic,
    dnni::Node,
    invalid,
    language::LanguageModel,
    memory as m,
    modern::{AcousticDecoder, PitchModel, StyleLayout},
    phonemes::PhonemeEncoder,
    prosody::Prosody,
    stylebook::{Offsets, Stylebook, speaker_vector, split_speakers},
    vocoder::Vocoder,
};
use std::{borrow::Borrow, collections::BTreeSet, sync::Arc};

pub(super) enum Acoustic {
    Legacy(LegacyAcoustic),
    Modern(PitchModel, AcousticDecoder),
}

#[derive(Clone)]
pub(super) struct CompiledModels {
    pub(super) encoder: Arc<PhonemeEncoder>,
    pub(super) lm: LanguageModel,
    pub(super) prosody: Arc<Prosody>,
    pub(super) acoustic: Arc<Acoustic>,
    pub(super) vocoder: Vocoder,
    pub(super) style_layout: Option<StyleLayout>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ModelMemory([(usize, usize); 3]);

impl ModelMemory {
    pub fn bytes(&self) -> usize {
        m::sum(self.0.map(|(_, bytes)| bytes))
    }

    pub fn retained_bytes<M: Borrow<Self>>(models: impl IntoIterator<Item = M>) -> usize {
        let mut seen = BTreeSet::new();
        m::sum(
            models
                .into_iter()
                .flat_map(|model| model.borrow().0)
                .filter_map(|(allocation, bytes)| seen.insert(allocation).then_some(bytes)),
        )
    }
}

pub(crate) struct VoiceNodes<'a, 'b> {
    pub(crate) acoustic: &'b Node<'a>,
    pub(crate) intonation: &'b Node<'a>,
    pub(crate) accent: &'b Node<'a>,
    pub(crate) stylebook: &'b Node<'a>,
}

impl Synthesizer {
    pub(crate) fn standalone(
        voice: crate::rnni::VoiceModels,
        languages: Vec<crate::speech_frontend::Language>,
    ) -> Result<Self> {
        let (Some(duration), Some(acoustic)) = (&voice.duration, &voice.acoustic) else {
            return Err(invalid(
                "Standalone RNNI voice requires duration and acoustic models",
            ));
        };
        for language in &languages {
            let key = crate::rnni::language_key(language.token_id())
                .ok_or_else(|| invalid("Unknown RNNI language"))?;
            if !duration.supports(key, &voice.speaker) || !acoustic.supports(key, &voice.speaker) {
                return Err(invalid(format!(
                    "RNNI models do not support {} for speaker {:?}",
                    language.name(),
                    voice.speaker
                )));
            }
        }
        if languages.is_empty() {
            return Err(invalid("Standalone RNNI voice requires a spoken language"));
        }
        Ok(Self::neutral_voice(
            Provider::Standalone(languages),
            Some(voice),
        ))
    }

    pub(crate) fn semantic(
        voice: crate::rnni::SemanticVoice,
        languages: Vec<crate::speech_frontend::Language>,
    ) -> Self {
        Self::neutral_voice(Provider::Semantic(Box::new(voice), languages), None)
    }

    fn neutral_voice(provider: Provider, neural: Option<crate::rnni::VoiceModels>) -> Self {
        Self {
            identity: Arc::new(()),
            provider,
            stylebook: Stylebook::neutral(),
            speaker: 0,
            speaker_im: Vec::new(),
            speaker_accent: Vec::new(),
            speaker_pitch: Vec::new(),
            speaker_decoder: Vec::new(),
            neural,
        }
    }
    pub fn compile(
        models: Models<'_, '_>,
        speaker: usize,
        offsets: Option<Offsets>,
        style_phones: Vec<String>,
        custom_speaker: Option<&[f32]>,
    ) -> Result<Self> {
        let encoder = PhonemeEncoder::compile(models.phonemes)?;
        let (acoustic, style_layout) = if models.acoustic.tag == "_ttsna0" {
            (
                Acoustic::Legacy(LegacyAcoustic::compile(models.acoustic)?),
                None,
            )
        } else {
            let pitch = PitchModel::compile(models.acoustic)?;
            let decoder = AcousticDecoder::compile(models.acoustic)?;
            let layout = StyleLayout::compile(models.acoustic, &pitch, &decoder)?;
            (Acoustic::Modern(pitch, decoder), Some(layout))
        };
        let compiled = Arc::new(CompiledModels {
            prosody: Arc::new(Prosody::compile(
                models.intonation,
                models.accent,
                encoder.format.clone(),
            )?),
            encoder: Arc::new(encoder),
            lm: LanguageModel::compile(models.language)?,
            acoustic: Arc::new(acoustic),
            vocoder: Vocoder::compile(models.vocoder)?,
            style_layout,
        });
        Self::bind_models(
            compiled,
            VoiceNodes {
                acoustic: models.acoustic,
                intonation: models.intonation,
                accent: models.accent,
                stylebook: models.stylebook,
            },
            speaker,
            offsets,
            style_phones,
            custom_speaker,
        )
    }

    pub(crate) fn rebind_models(
        &self,
        nodes: VoiceNodes<'_, '_>,
        speaker: usize,
        offsets: Option<Offsets>,
        style_phones: Vec<String>,
        custom_speaker: Option<&[f32]>,
    ) -> Result<Self> {
        Self::bind_models(
            Arc::clone(self.native()?),
            nodes,
            speaker,
            offsets,
            style_phones,
            custom_speaker,
        )
    }

    fn bind_models(
        models: Arc<CompiledModels>,
        nodes: VoiceNodes<'_, '_>,
        speaker: usize,
        offsets: Option<Offsets>,
        style_phones: Vec<String>,
        custom_speaker: Option<&[f32]>,
    ) -> Result<Self> {
        if matches!(models.acoustic.as_ref(), Acoustic::Legacy(_)) && custom_speaker.is_some() {
            return Err(invalid("custom speakers require modern acoustic models"));
        }
        let custom = custom_speaker
            .map(|values| {
                let mut owners: Vec<_> = nodes.acoustic.children.iter().collect();
                owners.extend([nodes.intonation, nodes.accent]);
                split_speakers(values, &owners)
            })
            .transpose()?;
        let vector = |owner: &Node<'_>| match &custom {
            Some(v) => v
                .get(&owner.tag)
                .cloned()
                .ok_or_else(|| invalid("missing custom speaker owner")),
            None => speaker_vector(owner, speaker),
        };
        let (speaker_pitch, speaker_decoder) = match models.acoustic.as_ref() {
            Acoustic::Legacy(_) => (Vec::new(), Vec::new()),
            Acoustic::Modern(..) => {
                let find = |tag: &str| {
                    nodes
                        .acoustic
                        .children
                        .iter()
                        .find(|node| node.tag.starts_with(tag))
                        .ok_or_else(|| invalid("missing acoustic speaker owner"))
                };
                (vector(find("_ttsdf")?)?, vector(find("_ttsdt")?)?)
            }
        };
        let stylebook = match models.style_layout {
            Some(layout) => Stylebook::compile_for_model(
                nodes.stylebook,
                offsets,
                style_phones,
                layout.channels(),
            )?,
            None => Stylebook::compile(nodes.stylebook, offsets, style_phones)?,
        };
        Ok(Self {
            identity: Arc::new(()),
            provider: Provider::Native(models),
            stylebook,
            speaker,
            speaker_im: vector(nodes.intonation)?,
            speaker_accent: vector(nodes.accent)?,
            speaker_pitch,
            speaker_decoder,
            neural: None,
        })
    }

    pub fn shares_models(&self, other: &Self) -> bool {
        match (&self.provider, &other.provider) {
            (Provider::Native(a), Provider::Native(b)) => Arc::ptr_eq(a, b),
            _ => std::ptr::eq(self, other),
        }
    }

    pub fn model_bytes(&self) -> usize {
        self.model_memory().bytes()
    }

    pub fn model_memory(&self) -> ModelMemory {
        self.shared_model_memory(true)
    }

    pub fn resident_model_memory(&self) -> ModelMemory {
        self.shared_model_memory(false)
    }

    fn shared_model_memory(&self, reserve_context: bool) -> ModelMemory {
        if let Provider::Semantic(voice, _) = &self.provider {
            return ModelMemory([voice.context_allocation(reserve_context), (0, 0), (0, 0)]);
        }
        let Provider::Native(models) = &self.provider else {
            return ModelMemory([(0, 0); 3]);
        };
        let acoustic = match models.acoustic.as_ref() {
            Acoustic::Legacy(model) => model.estimated_bytes(),
            Acoustic::Modern(pitch, decoder) => {
                m::sum([pitch.estimated_bytes(), decoder.estimated_bytes()])
            }
        };
        let local = m::arc::<CompiledModels>(m::sum([
            m::arc::<PhonemeEncoder>(models.encoder.estimated_bytes()),
            models.lm.local_bytes(),
            m::arc::<Prosody>(models.prosody.estimated_bytes()),
            m::arc::<Acoustic>(acoustic),
            models.vocoder.estimated_bytes(),
        ]));
        let [characters, transformer] = models.lm.shared_allocations();
        ModelMemory([(Arc::as_ptr(models).addr(), local), characters, transformer])
    }

    pub fn voice_bytes(&self) -> usize {
        m::sum([
            m::arc::<()>(0),
            self.stylebook.estimated_bytes(),
            m::values(&self.speaker_im),
            m::values(&self.speaker_accent),
            m::values(&self.speaker_pitch),
            m::values(&self.speaker_decoder),
            match &self.provider {
                Provider::Standalone(languages) => m::values(languages),
                Provider::Semantic(voice, languages) => {
                    voice.voice_bytes().saturating_add(m::values(languages))
                }
                Provider::Native(_) => 0,
            },
            self.neural
                .as_ref()
                .map_or(0, crate::rnni::VoiceModels::estimated_bytes),
        ])
    }

    pub fn estimated_bytes(&self) -> usize {
        self.voice_bytes().saturating_add(self.model_bytes())
    }
}
