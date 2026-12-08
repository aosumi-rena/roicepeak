mod segments;

use super::{
    ContextEncoder, SemanticDecoder, SemanticLexicon, SemanticModel, SemanticSampling, WaveDecoder,
};
use crate::{
    Result,
    graph::Budget,
    invalid,
    manifest::bytes,
    phonemes::Token,
    sampling::NormalStream,
    speech_frontend::Language,
    tensor::{MAX_FILE_BYTES, Tensor},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::SystemTime,
};

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct SemanticPaths {
    pub semantic: PathBuf,
    pub prior: PathBuf,
    pub waveform: PathBuf,
    pub lexicon: PathBuf,
    pub text_encoder: Option<PathBuf>,
    pub mandarin_readings: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct SemanticReference {
    pub phones: Vec<usize>,
    pub codes: Vec<usize>,
    pub conditioning: PathBuf,
    pub text_features: Option<PathBuf>,
    #[serde(default)]
    pub expressions: BTreeMap<String, PathBuf>,
}

impl SemanticReference {
    pub fn validate(&self) -> Result<()> {
        if self.phones.is_empty()
            || self.phones.len() > 4096
            || self.codes.is_empty()
            || self.codes.len() > 4096
            || self.expressions.len() > 64
            || self.expressions.keys().any(|key| {
                key.trim().is_empty()
                    || key.trim() != key
                    || key == "normal"
                    || key.len() > 256
                    || key.chars().any(char::is_control)
            })
        {
            return Err(invalid("Invalid semantic voice reference"));
        }
        Ok(())
    }
}

impl SemanticPaths {
    pub fn file_paths(&self, reference: &SemanticReference) -> Vec<PathBuf> {
        let mut files = vec![
            self.semantic.clone(),
            self.prior.clone(),
            self.waveform.clone(),
            self.lexicon.clone(),
            reference.conditioning.clone(),
        ];
        files.extend(self.text_encoder.iter().cloned());
        files.extend(self.mandarin_readings.iter().cloned());
        files.extend(reference.text_features.iter().cloned());
        files.extend(reference.expressions.values().cloned());
        files
    }
}

pub struct SemanticVoice {
    predictor: SemanticModel,
    decoder: SemanticDecoder,
    waveform: WaveDecoder,
    pub(crate) lexicon: SemanticLexicon,
    context: Option<Arc<ContextSource>>,
    reference: SemanticReference,
    reference_features: Option<Tensor>,
    speaker: Tensor,
    pub(crate) stylebook: crate::stylebook::Stylebook,
    size: usize,
}

#[derive(Clone)]
pub struct SemanticUtterance {
    pub(crate) conditioning: Tensor,
    pub latent: Tensor,
    pub attention: Tensor,
    pub phones: Vec<usize>,
    pub sites: Vec<(usize, usize)>,
    pub codes: Vec<usize>,
}

pub struct SemanticSpeech {
    pub pcm: Tensor,
    pub phones: usize,
    pub codes: usize,
}

impl SemanticVoice {
    pub fn load(paths: &SemanticPaths, reference: &SemanticReference) -> Result<Self> {
        reference.validate()?;
        let predictor = SemanticModel::parse(&bytes(&paths.semantic, SemanticModel::MAX_BYTES)?)?;
        let mut size = predictor.estimated_bytes();
        let mut read = |path: &Path, limit, scale| -> Result<Vec<u8>> {
            let data = bytes(path, limit)?;
            size = size.saturating_add(data.len().saturating_mul(scale));
            Ok(data)
        };
        let decoder = SemanticDecoder::parse(&read(&paths.prior, SemanticDecoder::MAX_BYTES, 2)?)?;
        let waveform = WaveDecoder::parse(&read(&paths.waveform, WaveDecoder::MAX_BYTES, 1)?)?;
        let mut lexicon =
            SemanticLexicon::parse(&read(&paths.lexicon, SemanticLexicon::MAX_BYTES, 2)?)?;
        lexicon.validate_predictor(predictor.phone_count())?;
        if let Some(path) = &paths.mandarin_readings {
            lexicon.set_mandarin_readings(&read(path, super::MAX_BYTES, 2)?)?;
        }
        let speaker = Tensor::from_rmat(&read(&reference.conditioning, MAX_FILE_BYTES, 1)?)?;
        let reference_features = reference
            .text_features
            .as_deref()
            .map(|path| Tensor::from_rmat(&read(path, MAX_FILE_BYTES, 1)?))
            .transpose()?;
        if (speaker.rows(), speaker.cols()) != (1, decoder.conditioning_width())
            || reference.codes.iter().any(|&i| i >= predictor.eos())
            || reference
                .phones
                .iter()
                .any(|&i| i >= predictor.phone_count())
            || reference_features.as_ref().is_some_and(|f| {
                (f.rows(), f.cols()) != (reference.phones.len(), predictor.text_width())
            })
        {
            return Err(invalid("Semantic voice reference differs from its models"));
        }
        let context = paths
            .text_encoder
            .as_deref()
            .map(shared_context)
            .transpose()?;
        let mut expressions = BTreeMap::new();
        for (name, path) in &reference.expressions {
            let vector = Tensor::from_rmat(&bytes(path, 12 + 4 * speaker.cols())?)?;
            if vector.rows() != 1 || vector.cols() != speaker.cols() {
                return Err(invalid(
                    "Expression and neutral voice conditioning dimensions differ",
                ));
            }
            expressions.insert(name.clone(), vector.values().to_vec());
        }
        let stylebook = crate::stylebook::Stylebook::references(speaker.values(), expressions);
        size = size.saturating_add(stylebook.estimated_bytes());
        Ok(Self {
            predictor,
            decoder,
            waveform,
            lexicon,
            context,
            reference: reference.clone(),
            reference_features,
            speaker,
            stylebook,
            size,
        })
    }

    pub fn estimated_bytes(&self) -> usize {
        self.size.saturating_add(self.context_allocation(true).1)
    }
    pub(crate) fn voice_bytes(&self) -> usize {
        self.size
    }
    pub(crate) fn context_allocation(&self, reserve: bool) -> (usize, usize) {
        self.context
            .as_ref()
            .filter(|source| reserve || source.encoder.get().is_some())
            .map_or((0, 0), |source| {
                let cached = source.encoder.get().map_or(0, ContextEncoder::cached_bytes);
                (
                    Arc::as_ptr(source).addr(),
                    (source.key.1 as usize).saturating_add(cached),
                )
            })
    }
    pub fn sample_rate(&self) -> u32 {
        self.waveform.sample_rate()
    }
    pub fn samples_per_frame(&self) -> usize {
        self.waveform.samples_per_frame()
    }
    pub fn symbol(&self, id: usize) -> Option<&str> {
        self.lexicon.symbol(id)
    }
    pub fn text(&self, language: Language, tokens: &[Token]) -> Result<super::SemanticText> {
        self.lexicon.encode(language, tokens)
    }
    pub fn text_with_lexical_fallback(
        &self,
        language: Language,
        tokens: &[Token],
        mask: Option<&[Vec<bool>]>,
    ) -> Result<super::SemanticText> {
        self.lexicon
            .encode_with_lexical_fallback(language, tokens, mask)
    }

    fn context(&self) -> Result<&ContextEncoder> {
        self.context
            .as_ref()
            .ok_or_else(|| invalid("Mandarin contextual text model is missing"))?
            .load()
    }

    pub fn prepare(
        &self,
        language: Language,
        tokens: &[Token],
        seed: u32,
        budget: &mut Budget,
    ) -> Result<SemanticUtterance> {
        self.prepare_text(language, self.text(language, tokens)?, seed, &[], budget)
    }
    pub fn prepare_with_lexical_fallback(
        &self,
        language: Language,
        tokens: &[Token],
        seed: u32,
        mask: Option<&[Vec<bool>]>,
        budget: &mut Budget,
    ) -> Result<SemanticUtterance> {
        self.prepare_text(
            language,
            self.text_with_lexical_fallback(language, tokens, mask)?,
            seed,
            &[],
            budget,
        )
    }
    pub fn prepare_analyzed(
        &self,
        language: Language,
        tokens: &[Token],
        seed: u32,
        budget: &mut Budget,
    ) -> Result<SemanticUtterance> {
        self.prepare_text(
            language,
            self.lexicon.encode_analyzed(language, tokens)?,
            seed,
            &[],
            budget,
        )
    }
    pub fn speak(
        &self,
        language: Language,
        text: &str,
        seed: u32,
        weights: Option<&[f32]>,
        group_budget: impl Fn() -> Budget,
    ) -> Result<SemanticSpeech> {
        let ranges = crate::sentences::partition_for_language(text, language.name());
        let style = weights
            .map(|weights| self.stylebook.mix(weights))
            .transpose()?;
        let conditioning = style
            .as_ref()
            .map_or(&[][..], |style| style.embedding.as_slice());
        let mut samples = Vec::new();
        let (mut phones, mut codes) = (0, 0);
        for group in ranges.chunks(2) {
            let span = group[0].bytes.start..group[group.len() - 1].bytes.end;
            let tokens = self.lexicon.analyze(language, text[span].trim())?.tokens;
            let mapped = self.lexicon.encode_analyzed(language, &tokens)?;
            if mapped.phones.is_empty() {
                continue;
            }
            let mut budget = self.passage_budget(mapped.phones.len(), group_budget());
            for part in self.prepare_parts(language, mapped, seed, conditioning, &mut budget)? {
                let pcm = self.wave_conditioned(&part.latent, &part.conditioning, &mut budget)?;
                let size = samples
                    .len()
                    .checked_add(pcm.rows())
                    .filter(|&n| n <= crate::tensor::MAX_ELEMENTS)
                    .ok_or_else(|| invalid("Speech exceeds the waveform size limit"))?;
                budget.spend(0, pcm.rows())?;
                samples.reserve(size - samples.len());
                samples.extend_from_slice(pcm.values());
                phones += part.phones.len();
                codes += part.codes.len();
            }
        }
        if samples.is_empty() {
            return Err(invalid("Text contains no speech phones"));
        }
        Ok(SemanticSpeech {
            pcm: Tensor::new(samples.len(), 1, samples)?,
            phones,
            codes,
        })
    }

    fn prepare_part(
        &self,
        language: Language,
        text: &super::SemanticText,
        predictor_phones: &[usize],
        seed: u32,
        embedding: &[f32],
        mut sampling: SemanticSampling,
        min_codes: usize,
        budget: &mut Budget,
    ) -> Result<Option<SemanticUtterance>> {
        if text.phones.is_empty() {
            return Err(invalid("Text contains no speech phones"));
        }
        let phones = [&self.reference.phones[..], predictor_phones].concat();
        let has_target_context = language == Language::Mandarin
            && (!text.word2ph.is_empty() || !text.context_spans.is_empty());
        let context = if has_target_context || self.reference_features.is_some() {
            let width = self.predictor.text_width();
            let mut combined = Tensor::zeros(phones.len(), width)?;
            let (before, after) = combined
                .values_mut()
                .split_at_mut(self.reference.phones.len() * width);
            if let Some(prompt) = &self.reference_features {
                before.copy_from_slice(prompt.values());
            }
            if has_target_context {
                let encoder = self.context()?;
                let mut assign = |range: std::ops::Range<usize>, value: &str, counts: &[usize]| {
                    let features = encoder.phone_features(value, counts, budget)?;
                    if range.end > text.phones.len()
                        || range.start >= range.end
                        || (features.rows(), features.cols()) != (range.len(), width)
                    {
                        return Err(invalid("Contextual text and speech phones differ"));
                    }
                    after[range.start * width..range.end * width]
                        .copy_from_slice(features.values());
                    Ok(())
                };
                if text.context_spans.is_empty() {
                    assign(0..text.phones.len(), &text.normalized_text, &text.word2ph)?;
                } else {
                    let mut end = 0;
                    for span in &text.context_spans {
                        if span.phones.start < end {
                            return Err(invalid("Overlapping contextual text spans"));
                        }
                        assign(span.phones.clone(), &span.normalized_text, &span.word2ph)?;
                        end = span.phones.end;
                    }
                }
            }
            Some(combined)
        } else {
            None
        };
        let mut generate = |sampling: &SemanticSampling| {
            let state =
                self.predictor
                    .start(&phones, context.as_ref(), &self.reference.codes, budget)?;
            sampling.generate_with_stream(state, budget)
        };
        let (mut sample, mut stream) = generate(&sampling)?;
        let mut noise_seed = seed;
        if !sample.ended || sample.codes.len() < min_codes {
            sampling.seed = sampling.seed.wrapping_add(1);
            let (retry, retry_stream) = generate(&sampling)?;
            if retry.ended && (!sample.ended || retry.codes.len() >= min_codes) {
                if sample.ended {
                    noise_seed = seed.wrapping_add(1);
                }
                sample = retry;
                stream = retry_stream;
            } else if !sample.ended {
                return Ok(None);
            }
        }
        let codes = sample.codes;
        if codes.is_empty() {
            return Err(invalid("Speech predictor ended before producing audio"));
        }
        let conditioning = if embedding.is_empty() {
            self.speaker.clone()
        } else {
            Tensor::new(1, self.speaker.cols(), embedding.to_vec())?
        };
        let frames = codes
            .len()
            .checked_mul(self.decoder.frames_per_code())
            .ok_or_else(|| invalid("Semantic frame count overflow"))?;
        let width = self.decoder.latent_width();
        budget.spend(0, crate::tensor::checked_elements(frames, width)?)?;
        let noise = if let Some(rng) = &mut stream {
            super::semantic::acoustic_noise(frames, width, rng)?
        } else {
            let mut noise = Tensor::zeros(frames, width)?;
            let mut rng = NormalStream::new(noise_seed);
            for value in noise.values_mut() {
                *value = rng.normal();
            }
            noise
        };
        let (latent, attention) = self.decoder.latent_with_alignment(
            &codes,
            &text.phones,
            conditioning.values(),
            &noise,
            budget,
        )?;
        Ok(Some(SemanticUtterance {
            conditioning,
            latent,
            attention,
            phones: text.phones.clone(),
            sites: text.sites.clone(),
            codes,
        }))
    }

    pub(crate) fn wave_retimed(
        &self,
        parts: &[SemanticUtterance],
        positions: impl ExactSizeIterator<Item = f64>,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        if let [part] = parts {
            let latent = super::prior::interpolate_frames(&part.latent, positions, budget)?;
            return self.wave_conditioned(&latent, &part.conditioning, budget);
        }
        let output_len =
            crate::tensor::checked_elements(positions.len(), self.samples_per_frame())?;
        let positions: Vec<_> = positions.collect();
        let mut remaining = positions.as_slice();
        let mut output = Vec::with_capacity(output_len);
        let mut start = 0;
        for part in parts {
            let end = start + part.latent.rows();
            let count = remaining.partition_point(|&p| p + 0.5 < end as f64);
            let (current, next) = remaining.split_at(count);
            if !current.is_empty() {
                let local = current.iter().map(|&p| p - start as f64);
                let latent = super::prior::interpolate_frames(&part.latent, local, budget)?;
                output.extend(
                    self.wave_conditioned(&latent, &part.conditioning, budget)?
                        .into_values(),
                );
            }
            remaining = next;
            start = end;
        }
        if !remaining.is_empty() {
            return Err(invalid("Retimed speech exceeds its source frames"));
        }
        Tensor::new(output_len, 1, output)
    }

    pub fn wave(&self, latent: &Tensor, budget: &mut Budget) -> Result<Tensor> {
        self.waveform.decode(latent, &self.speaker, budget)
    }
    pub(crate) fn wave_conditioned(
        &self,
        latent: &Tensor,
        conditioning: &Tensor,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        self.waveform.decode(latent, conditioning, budget)
    }
}

type CacheKey = (PathBuf, u64, Option<SystemTime>);
type EncoderCache = Mutex<BTreeMap<CacheKey, Weak<ContextSource>>>;

struct ContextSource {
    key: CacheKey,
    encoder: OnceLock<ContextEncoder>,
    loading: Mutex<()>,
}

impl ContextSource {
    fn load(&self) -> Result<&ContextEncoder> {
        if let Some(encoder) = self.encoder.get() {
            return Ok(encoder);
        }
        let _guard = self
            .loading
            .lock()
            .map_err(|_| invalid("Text encoder cache unavailable"))?;
        if let Some(encoder) = self.encoder.get() {
            return Ok(encoder);
        }
        let (path, length, modified) = &self.key;
        let data = bytes(path, ContextEncoder::MAX_BYTES)?;
        if data.len() as u64 != *length || path.metadata()?.modified().ok() != *modified {
            return Err(invalid("Contextual text model changed during loading"));
        }
        let encoder = ContextEncoder::parse(data)?;
        Ok(self.encoder.get_or_init(|| encoder))
    }
}

fn shared_context(path: &Path) -> Result<Arc<ContextSource>> {
    static CACHE: OnceLock<EncoderCache> = OnceLock::new();
    let resolved = path.canonicalize()?;
    let meta = resolved.metadata()?;
    if !meta.is_file() || meta.len() > ContextEncoder::MAX_BYTES as u64 {
        return Err(invalid("Invalid contextual text model size"));
    }
    let key = (resolved, meta.len(), meta.modified().ok());
    let mut cache = CACHE
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| invalid("Text encoder cache unavailable"))?;
    if let Some(encoder) = cache.get(&key).and_then(Weak::upgrade) {
        return Ok(encoder);
    }
    let model = Arc::new(ContextSource {
        key: key.clone(),
        encoder: OnceLock::new(),
        loading: Mutex::new(()),
    });
    cache.retain(|_, entry| entry.strong_count() > 0);
    cache.insert(key, Arc::downgrade(&model));
    Ok(model)
}
