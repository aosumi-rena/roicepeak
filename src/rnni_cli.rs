use super::{read, read_tokens, write_tensor};
mod pitch;
mod voice;
use roicepeak::rnni::{SemanticModel, SemanticSampling};
use roicepeak::{
    Error, Result,
    graph::Budget,
    tensor::{MAX_FILE_BYTES, Tensor},
};
use std::fs::OpenOptions;

#[derive(serde::Deserialize)]
struct SemanticInput {
    phones: Vec<usize>,
    prompt: Vec<usize>,
    #[serde(default)]
    continuation: Vec<usize>,
    sampling: Option<SemanticSampling>,
}

fn speech_budget() -> Budget {
    Budget {
        multiply_adds: 100_000_000_000,
        output_elements: 512 * 1024 * 1024,
    }
}
fn semantic_budget() -> Budget {
    Budget {
        multiply_adds: 2_000_000_000_000,
        output_elements: speech_budget().output_elements * 8,
    }
}
pub(super) fn execute(args: &[String]) -> Result<bool> {
    if pitch::execute(args)? {
        return Ok(true);
    }
    match args {
        [cmd, root, profile, lang, text, output, rest @ ..]
            if cmd == "speak-semantic" && rest.len() <= 1 =>
        {
            let seed = rest
                .first()
                .map_or(Ok(42), |s| s.parse::<u32>())
                .map_err(|_| Error("Invalid speech seed".into()))?;
            voice::speak(root, profile, lang, text, output, seed)?;
            Ok(true)
        }
        [cmd, lexicon, lang, input, rest @ ..] if cmd == "semantic-phones" => {
            let strict = rest.last().is_some_and(|arg| arg == "--strict");
            let model = match &rest[..rest.len() - usize::from(strict)] {
                [] => None,
                [flag, path] if flag == "--readings" && lang == "mandarin" => {
                    Some(std::path::Path::new(path))
                }
                _ => return Err(Error("Unexpected semantic phone argument".into())),
            };
            let lexicon = roicepeak::rnni::SemanticLexicon::load_with_readings(
                std::path::Path::new(lexicon),
                model,
            )?;
            let language = roicepeak::speech_frontend::Language::from_name(lang)
                .ok_or_else(|| Error("Unknown speech language".into()))?;
            let text = String::from_utf8(read(input, 65_536)?)
                .map_err(|_| Error("Speech text must be UTF-8".into()))?;
            let tokens = lexicon.analyze(language, &text)?.tokens;
            let mapped = if strict {
                lexicon.encode(language, &tokens)?
            } else {
                lexicon.encode_analyzed(language, &tokens)?
            };
            println!(
                "{}",
                serde_json::json!({"phones":mapped.phones,"word2ph":mapped.word2ph,"sites":mapped.sites,"normalized_text":mapped.normalized_text,"context_spans":mapped.context_spans,"lexical_fallback_sites":mapped.lexical_fallback_sites})
            );
            Ok(true)
        }
        [cmd, model, input, output] if cmd == "contextualize-text" => {
            #[derive(serde::Deserialize)]
            struct Text {
                normalized_text: String,
                word2ph: Vec<usize>,
            }
            let text: Text = serde_json::from_slice(&read(input, 256 * 1024)?)
                .map_err(|e| Error(e.to_string()))?;
            let encoder = roicepeak::rnni::ContextEncoder::parse(read(
                model,
                roicepeak::rnni::ContextEncoder::MAX_BYTES,
            )?)?;
            let features = encoder.phone_features(
                &text.normalized_text,
                &text.word2ph,
                &mut speech_budget(),
            )?;
            write_tensor(output, &features)?;
            Ok(true)
        }
        [
            cmd,
            model,
            codes,
            phones,
            speaker,
            epsilon,
            output,
            extra @ ..,
        ] if cmd == "decode-semantics"
            && (extra.len() <= 1 || matches!(extra, [flag, _] if flag == "--speed")) =>
        {
            let decoder = roicepeak::rnni::SemanticDecoder::parse(&read(
                model,
                roicepeak::rnni::SemanticDecoder::MAX_BYTES,
            )?)?;
            let ids = |path: &str| -> Result<Vec<usize>> {
                serde_json::from_slice(&read(path, 256 * 1024)?).map_err(|e| Error(e.to_string()))
            };
            let speaker = Tensor::from_rmat(&read(speaker, MAX_FILE_BYTES)?)?;
            if speaker.rows() != 1 {
                return Err(Error("Expected one speaker vector".into()));
            }
            let epsilon = Tensor::from_rmat(&read(epsilon, MAX_FILE_BYTES)?)?;
            let codes = ids(codes)?;
            let phones = ids(phones)?;
            let latent = if let [_, speed] = extra {
                decoder.latent_at_speed(
                    &codes,
                    &phones,
                    speaker.values(),
                    &epsilon,
                    speed
                        .parse()
                        .map_err(|_| Error("Invalid acoustic playback speed".into()))?,
                    &mut speech_budget(),
                )?
            } else if let Some(align) = extra.first() {
                if std::path::Path::new(output).exists() {
                    return Err(Error("Latent output already exists".into()));
                }
                let (latent, weights) = decoder.latent_with_alignment(
                    &codes,
                    &phones,
                    speaker.values(),
                    &epsilon,
                    &mut speech_budget(),
                )?;
                write_tensor(align, &weights)?;
                latent
            } else {
                decoder.latent(
                    &codes,
                    &phones,
                    speaker.values(),
                    &epsilon,
                    &mut speech_budget(),
                )?
            };
            write_tensor(output, &latent)?;
            Ok(true)
        }
        [cmd, model, latent, conditioning, output] if cmd == "decode-waveform" => {
            let decoder = roicepeak::rnni::WaveDecoder::parse(&read(
                model,
                roicepeak::rnni::WaveDecoder::MAX_BYTES,
            )?)?;
            let latent = Tensor::from_rmat(&read(latent, MAX_FILE_BYTES)?)?;
            let conditioning = Tensor::from_rmat(&read(conditioning, MAX_FILE_BYTES)?)?;
            let mut budget = semantic_budget();
            let pcm = decoder.decode(&latent, &conditioning, &mut budget)?;
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(output)?;
            roicepeak::wave::write(
                &mut file,
                &pcm,
                decoder.sample_rate(),
                roicepeak::wave::Encoding::Float32,
            )?;
            file.sync_all()?;
            Ok(true)
        }
        [cmd, model, input, context, output]
            if cmd == "semantic-logits" || cmd == "generate-semantics" =>
        {
            let spec: SemanticInput = serde_json::from_slice(&read(input, 256 * 1024)?)
                .map_err(|e| Error(e.to_string()))?;
            let features = (context != "-")
                .then(|| Tensor::from_rmat(&read(context, MAX_FILE_BYTES)?))
                .transpose()?;
            let model = SemanticModel::parse(&read(model, SemanticModel::MAX_BYTES)?)?;
            let mut budget = speech_budget();
            let mut state =
                model.start(&spec.phones, features.as_ref(), &spec.prompt, &mut budget)?;
            if cmd == "generate-semantics" {
                let sampling = spec
                    .sampling
                    .ok_or_else(|| Error("Missing semantic sampling settings".into()))?;
                for &id in &spec.continuation {
                    state.advance(id, &mut budget)?;
                }
                let sample = sampling.generate(state, &mut budget)?;
                let mut file = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(output)?;
                serde_json::to_writer(&mut file, &sample.codes)
                    .map_err(|e| Error(e.to_string()))?;
                file.sync_all()?;
                println!(
                    "{}",
                    serde_json::json!({"codes":sample.codes.len(),"stop":if sample.ended{"eos"}else{"limit"}})
                );
            } else {
                let cols = state.logits().len();
                if (spec.continuation.len() + 1).saturating_mul(cols)
                    > roicepeak::tensor::MAX_ELEMENTS
                {
                    return Err(Error("Semantic output exceeds tensor limit".into()));
                }
                let mut logits = state.logits().to_vec();
                for &id in &spec.continuation {
                    state.advance(id, &mut budget)?;
                    logits.extend_from_slice(state.logits());
                }
                write_tensor(
                    output,
                    &Tensor::new(spec.continuation.len() + 1, cols, logits)?,
                )?;
            }
            Ok(true)
        }
        [cmd, model, speaker, input] if cmd == "predict-intonation" => {
            let model =
                roicepeak::rnni::IntonationModel::parse(&read(model, roicepeak::rnni::MAX_BYTES)?)?;
            let tokens = read_tokens(input)?;
            let plan = model.predict(&tokens, speaker, None, &mut Default::default())?;
            let result = plan.map(|p| serde_json::json!({"language":p.language,"strength":p.strength,
                "sites":p.sites.iter().map(|s|serde_json::json!({"phones":[s.phones.start,s.phones.end],"knots_st":s.knots_st})).collect::<Vec<_>>()}));
            serde_json::to_writer(std::io::stdout().lock(), &result)
                .map_err(|e| Error(e.to_string()))?;
            println!();
            Ok(true)
        }
        [cmd, lang, strength, knots, input, cents, output] if cmd == "apply-contour" => {
            let number = |s: &str| {
                s.parse::<f32>()
                    .map_err(|_| Error("Invalid contour number".into()))
            };
            let knots = knots
                .split(',')
                .map(number)
                .collect::<Result<Vec<_>>>()?
                .try_into()
                .map_err(|_| Error("Expected three contour knots".into()))?;
            let curve = (cents != "-")
                .then(|| Tensor::from_rmat(&read(cents, MAX_FILE_BYTES)?))
                .transpose()?;
            let phys = Tensor::from_rmat(&read(input, MAX_FILE_BYTES)?)?;
            if phys.cols() != 72 {
                return Err(Error("Expected 72 physical channels".into()));
            }
            let mut values = phys.values().to_vec();
            roicepeak::rnni::apply_native_contour(
                &mut values,
                knots,
                lang,
                number(strength)?,
                curve.as_ref().map(Tensor::values),
            )?;
            write_tensor(output, &Tensor::new(phys.rows(), 72, values)?)?;
            Ok(true)
        }
        [cmd, input, output] if cmd == "render-envelope" => {
            let source = Tensor::from_rmat(&read(input, MAX_FILE_BYTES)?)?;
            let mut budget = speech_budget();
            let pcm = roicepeak::rnni::waveform::render(&source, &mut budget)?;
            write_tensor(output, &pcm)?;
            Ok(true)
        }
        [cmd, model, speaker, input, output] if cmd == "predict-durations" => {
            let model =
                roicepeak::rnni::DurationModel::parse(&read(model, roicepeak::rnni::MAX_BYTES)?)?;
            let tokens = read_tokens(input)?;
            let frames = model
                .predict(&tokens, speaker, None, &mut Default::default())?
                .ok_or_else(|| Error("Duration model does not support this utterance".into()))?;
            write_tensor(output, &Tensor::new(frames.len(), 1, frames)?)?;
            Ok(true)
        }
        [cmd, model, speaker, input, frames, output, rest @ ..]
            if cmd == "predict-envelope" && rest.len() <= 2 =>
        {
            let acoustic =
                roicepeak::rnni::AcousticModel::parse(&read(model, roicepeak::rnni::MAX_BYTES)?)?;
            let counts = Tensor::from_rmat(&read(frames, MAX_FILE_BYTES)?)?.into_column()?;
            let counts = counts
                .values()
                .iter()
                .map(|&v| {
                    if v < 0.0 || v.fract() != 0.0 || v > 1_000_000.0 {
                        return Err(Error("Invalid phone frame count".into()));
                    }
                    Ok(v as usize)
                })
                .collect::<Result<Vec<_>>>()?;
            let pitch = rest
                .first()
                .map(|s| s.parse::<f32>().map_err(|_| Error("Invalid pitch".into())))
                .transpose()?
                .unwrap_or(0.0);
            let curve = rest
                .get(1)
                .map(|p| Tensor::from_rmat(&read(p, MAX_FILE_BYTES)?)?.into_column())
                .transpose()?;
            let result = acoustic
                .predict_reference(
                    &read_tokens(input)?,
                    speaker,
                    &counts,
                    None,
                    pitch,
                    curve.as_ref().map(Tensor::values),
                    &mut speech_budget(),
                )?
                .ok_or_else(|| Error("Unsupported acoustic language or speaker".into()))?;
            write_tensor(output, &result)?;
            Ok(true)
        }
        [cmd, duration, acoustic, speaker, lang, input, output] if cmd == "speak-rnni" => {
            let language = roicepeak::speech_frontend::Language::from_name(lang)
                .ok_or_else(|| Error("Unknown speech language".into()))?;
            let text = String::from_utf8(read(input, 65_536)?)
                .map_err(|_| Error("Speech text must be UTF-8".into()))?;
            let tokens = language.analyze(&text, None)?.tokens;
            let duration = roicepeak::rnni::DurationModel::parse(&read(
                duration,
                roicepeak::rnni::MAX_BYTES,
            )?)?;
            let acoustic = roicepeak::rnni::AcousticModel::parse(&read(
                acoustic,
                roicepeak::rnni::MAX_BYTES,
            )?)?;
            let pcm = roicepeak::rnni::speak(
                &duration,
                &acoustic,
                speaker,
                &tokens,
                &mut speech_budget(),
            )?;
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(output)?;
            roicepeak::wave::write(&mut file, &pcm, 48000, roicepeak::wave::Encoding::Float32)?;
            file.sync_all()?;
            Ok(true)
        }
        _ => Ok(false),
    }
}
