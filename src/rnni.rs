mod acoustic;
mod context;
mod voice;
pub use context::ContextEncoder;
pub use voice::{
    SemanticPaths, SemanticReference, SemanticSpeech, SemanticUtterance, SemanticVoice,
};
mod prior;
pub use prior::SemanticDecoder;
mod filter;
mod generator;
use crate::tensor::product;
pub use generator::WaveDecoder;
mod semantic;
mod semantic_text;
pub use acoustic::AcousticModel;
pub use semantic::{SemanticModel, SemanticSample, SemanticSampling, SemanticState};
pub use semantic_text::{SemanticContextSpan, SemanticLexicon, SemanticText};
mod intonation;
pub mod pitch;
pub mod waveform;
pub use intonation::{IntonationModel, IntonationPlan, apply_native_contour};

pub(crate) struct VoiceModels {
    pub speaker: String,
    pub duration: Option<DurationModel>,
    pub acoustic: Option<AcousticModel>,
    pub intonation: Option<IntonationModel>,
}

impl VoiceModels {
    pub fn estimated_bytes(&self) -> usize {
        self.speaker.capacity()
            + self
                .acoustic
                .as_ref()
                .map_or(0, AcousticModel::estimated_bytes)
            + self
                .duration
                .as_ref()
                .map_or(0, DurationModel::estimated_bytes)
            + self
                .intonation
                .as_ref()
                .map_or(0, IntonationModel::estimated_bytes)
    }
}
mod duration;
use crate::{
    Result, invalid,
    tensor::{Tensor, checked_elements, floats},
};
pub use duration::DurationModel;
use serde::de::DeserializeOwned;

pub const MAX_BYTES: usize = 16 * 1024 * 1024;

struct Weights<'a>(librnni::Weights<'a>);

impl<'a> Weights<'a> {
    fn open<T: DeserializeOwned>(
        bytes: &'a [u8],
        architecture: u32,
        limit: usize,
    ) -> Result<(T, Self)> {
        let (header, payload) = librnni::open(bytes, architecture, limit)?;
        Ok((header, Self(payload)))
    }

    fn tensor_bytes(
        &mut self,
        rows: usize,
        cols: usize,
        dtype: librnni::DType,
    ) -> Result<&'a [u8]> {
        checked_elements(rows, cols)?;
        Ok(self.0.tensor(&[rows, cols], dtype)?)
    }

    fn tensor(&mut self, rows: usize, cols: usize) -> Result<Tensor> {
        let bytes = self.tensor_bytes(rows, cols, librnni::DType::F32)?;
        Tensor::new(rows, cols, floats(bytes))
    }

    fn finish(self) -> Result<()> {
        Ok(self.0.finish()?)
    }
}

struct Linear {
    weights: Tensor,
    bias: Tensor,
}

impl Linear {
    fn read(data: &mut Weights<'_>, inputs: usize, outputs: usize) -> Result<Self> {
        Ok(Self {
            weights: data.tensor(outputs, inputs)?,
            bias: data.tensor(1, outputs)?,
        })
    }

    fn apply(&self, input: &[f32], output: &mut [f32]) {
        for ((row, &bias), y) in self
            .weights
            .values()
            .chunks_exact(input.len())
            .zip(self.bias.values())
            .zip(output)
        {
            *y = row
                .iter()
                .zip(input)
                .fold(bias, |sum, (&w, &x)| sum + w * x);
        }
    }
}

pub(crate) fn speech_language(tokens: &[crate::phonemes::Token]) -> Option<&'static str> {
    let mut spoken = tokens
        .iter()
        .filter(|t| {
            t.syllables
                .iter()
                .flat_map(|s| &s.phones)
                .any(|p| !matches!(p.symbol.as_str(), "sil" | "pau"))
        })
        .map(|t| t.language);
    let lang = spoken.next()?;
    if spoken.any(|x| x != lang) {
        return None;
    }
    language_key(lang)
}

pub(crate) fn language_key(lang: u32) -> Option<&'static str> {
    match lang {
        1 => Some("ja"),
        2 => Some("zh"),
        3 => Some("en"),
        4 => Some("yue"),
        _ => None,
    }
}

pub fn speak(
    duration: &DurationModel,
    acoustic: &AcousticModel,
    speaker: &str,
    tokens: &[crate::phonemes::Token],
    budget: &mut crate::graph::Budget,
) -> Result<Tensor> {
    let frames = duration
        .predict(tokens, speaker, None, budget)?
        .ok_or_else(|| invalid("Unsupported duration language"))?;
    let counts: Vec<_> = frames.into_iter().map(|f| f.round() as usize).collect();
    let envelope = acoustic
        .predict(tokens, speaker, &counts, None, 0.0, None, budget)?
        .ok_or_else(|| invalid("Unsupported acoustic language or speaker"))?;
    waveform::render(&envelope, budget)?.into_column()
}
