use crate::app::{
    document::Project,
    render::{Config, Request, Worker},
};
use roicepeak::{tensor::Tensor, wave};
use serde_json::json;
use std::{
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

pub(super) fn render(
    config: Config,
    project: Project,
    user_dictionary: crate::app::dictionary::Snapshot,
    output: &Path,
    prepare_first: bool,
) -> Result<(), String> {
    let mut worker = Worker::default();
    let started = Instant::now();
    let request = Request {
        config: config.clone(),
        project: project.clone(),
        user_dictionary: user_dictionary.clone(),
    };
    let preparation_running = if prepare_first {
        worker.prepare(request.clone())?;
        super::wait(|| {
            if worker.preparation_running() {
                Some(Ok(true))
            } else if !worker.preparing() {
                Some(Ok(false))
            } else {
                None
            }
        })?
    } else {
        false
    };
    worker.start_playback(request, 0.0, None)?;
    let source = super::wait(|| worker.poll_playback())?;
    let plan_seconds = started.elapsed().as_secs_f64();
    let first_end = source.available_samples().min(128);
    let (first_ready, first_seconds, first_pcm) = loop {
        if let Some(pcm) = source.mix_window(0, first_end)? {
            break (source.ready_units(), started.elapsed().as_secs_f64(), pcm);
        }
        if started.elapsed() > Duration::from_secs(1800) {
            return Err("Progressive playback exceeded 30 minutes".into());
        }
        source.wait();
    };
    let mut missed_window = false;
    let mut seek_deferred = false;
    let open = source.final_samples().is_none();
    let mut progressive = Vec::new();
    let mixed = loop {
        if let Some(error) = source.failure() {
            return Err(error.into());
        }
        if source.serial().is_some() {
            let known = source.available_samples();
            if progressive.len() < known {
                if let Some(pcm) = source.mix_window(progressive.len(), known)? {
                    progressive.extend(pcm);
                }
            }
            if source.final_samples().is_none() && known < 48_000 * 600 {
                seek_deferred |= !source.covers_seek((known + 1) as f64 / 48_000.0);
                missed_window |= matches!(source.mix_window(known, known + 1), Ok(None));
            }
        }
        if let Some(n) = source.final_samples()
            && let Some(pcm) = source.mix_window(0, n)?
        {
            if source.serial().is_some() {
                if progressive.len() < n {
                    progressive.extend_from_slice(&pcm[progressive.len()..]);
                }
                if progressive != pcm || !pcm.starts_with(&first_pcm) {
                    return Err("Previously published playback samples changed".into());
                }
            }
            break pcm;
        }
        if started.elapsed() > Duration::from_secs(1800) {
            return Err("Progressive playback exceeded 30 minutes".into());
        }
        source.wait();
    };
    let progressive_seconds = started.elapsed().as_secs_f64();
    worker.submit(Request {
        config,
        project,
        user_dictionary,
    })?;
    let rendered = super::wait(|| worker.poll())?;
    let guide_error = source.serial().and_then(|serial| {
        if serial.blocks.len() != rendered.blocks.len() {
            return Some("Block count".to_owned());
        }
        serial
            .blocks
            .iter()
            .zip(&rendered.blocks)
            .find_map(|(published, expected)| {
                let field = match published.get() {
                    None => "missing block",
                    Some(b)
                        if b.id != expected.id
                            || b.start != expected.start
                            || b.duration != expected.duration =>
                    {
                        "placement"
                    }
                    Some(b) if b.segments != expected.segments => "phoneme segments",
                    Some(b) if b.sentences != expected.sentences => "sentence state",
                    Some(b) if b.timing != expected.timing => "word/phone guide timing",
                    _ => return None,
                };
                Some(format!("Block {} {field}", expected.id))
            })
    });
    let serial_guide = source.serial().map(|_| guide_error.is_none());
    worker.cancel();
    let stale_read_rejected = source.mix_window(0, first_end).is_err();
    let differences = mixed
        .iter()
        .zip(rendered.pcm.iter())
        .filter(|(actual, expected)| actual.to_bits() != expected.to_bits())
        .count();
    let same_length = mixed.len() == rendered.pcm.len();
    let tensor = Tensor::new(mixed.len(), 1, mixed).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    wave::write(&mut bytes, &tensor, rendered.rate, wave::Encoding::Float32)
        .map_err(|error| error.to_string())?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|error| error.to_string())?;
    file.write_all(&bytes).map_err(|error| error.to_string())?;
    println!(
        "{}",
        json!({
            "samples":tensor.rows(), "units":source.total_units(),
            "ready_units_at_first_read":first_ready, "first_read_samples":first_end,
            "open_length_at_first_read": open, "unavailable_read_returned_pending":missed_window,
            "unplanned_seek_requires_replan":seek_deferred,"progressive_guide_matches_eager":serial_guide,
            "preparation_seconds":plan_seconds, "first_read_seconds":first_seconds,
            "background_preparation_running_at_play":preparation_running,
            "progressive_completion_seconds":progressive_seconds,
            "whole_sentence_inference":true, "device_stream_opened":false,
            "same_length_as_eager":same_length, "different_pcm_words":differences,
            "bit_identical_to_eager":same_length && differences == 0,
            "cancelled_source":source.cancelled(), "stale_read_rejected":stale_read_rejected,
            "eager_profile":rendered.profile
        })
    );
    if let Some(field) = guide_error {
        return Err(format!(
            "Progressive playback and eager guide differ: {field}"
        ));
    }
    if !same_length || differences != 0 {
        return Err("Progressive playback and eager render PCM differ".into());
    }
    Ok(())
}
