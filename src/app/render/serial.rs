use super::{MAX_AUDIO, PreparedProject, RenderedBlock, Request};
use crate::app::document::OffsetMode;
use roicepeak::{Error, Result};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

pub(crate) struct Serial {
    pub(crate) request: Arc<Request>,
    pub(crate) blocks: Vec<OnceLock<RenderedBlock>>,
    pub(super) units: usize,
    pub(super) ready_units: AtomicUsize,
    pub(super) known: AtomicUsize,
    pub(super) length: OnceLock<usize>,
    pub(super) error: OnceLock<String>,
    audio: Mutex<Vec<Piece>>,
}

struct Piece {
    start: usize,
    prefix_end: usize,
    retained: usize,
    samples: Arc<Vec<f32>>,
}

impl Serial {
    pub(super) fn for_request(request: &Arc<Request>) -> Option<Arc<Self>> {
        let blocks = &request.project.blocks;
        let neutral = |p: &crate::app::document::Parameters| {
            p.speed.normalized() == 1.0
                && p.pitch.normalized() == 0.0
                && p.pause.normalized() == 1.0
                && p.volume.normalized() == 1.0
                && p.emotions.values().all(|v| v.normalized() == 0.0)
        };
        if blocks.len() < 2 || !neutral(&request.project.global) {
            return None;
        }
        let mut spoken = 0;
        let mut units = 0usize;
        let mut semantic = false;
        for block in blocks {
            if !block.has_synthesis_units() {
                continue;
            }
            if (spoken != 0 && block.offset_mode != OffsetMode::PreviousEnd)
                || !block.offset_seconds.is_finite()
                || block.offset_seconds < 0.0
                || !neutral(&block.parameters)
                || request
                    .project
                    .narrator_settings
                    .get(&block.narrator.identity)
                    .is_some_and(|p| !neutral(p))
                || block.sentences.iter().any(|sentence| {
                    sentence.ssml.is_some() || sentence.words.iter().any(|word| word.manual())
                })
            {
                return None;
            }
            semantic |= request
                .config
                .binding(&block.narrator)
                .ok()?
                .resources
                .semantic();
            spoken += 1;
            units = units.checked_add(block.sentence_ranges().len())?;
        }
        (spoken >= 2 && semantic).then(|| {
            Arc::new(Self {
                request: Arc::clone(request),
                blocks: (0..blocks.len()).map(|_| OnceLock::new()).collect(),
                units,
                ready_units: AtomicUsize::new(0),
                known: AtomicUsize::new(0),
                length: OnceLock::new(),
                error: OnceLock::new(),
                audio: Mutex::new(Vec::new()),
            })
        })
    }

    pub(super) fn append(
        &self,
        index: usize,
        block: &RenderedBlock,
        audio: &[(usize, Arc<Vec<f32>>)],
        sealed: usize,
    ) -> Result<()> {
        let known = self.known.load(Ordering::Acquire);
        if sealed > MAX_AUDIO || sealed < known {
            return Err(Error("Invalid sequential playback extent".into()));
        }
        let mut pieces = self
            .audio
            .lock()
            .map_err(|_| Error("Playback audio unavailable".into()))?;
        let (mut prefix_end, mut retained) =
            pieces.last().map_or((0, 0), |p| (p.prefix_end, p.retained));
        for (start, samples) in audio {
            if *start < known || pieces.last().is_some_and(|p| p.start > *start) {
                return Err(Error("Sentence overlaps published playback audio".into()));
            }
            let end = start
                .checked_add(samples.len())
                .filter(|&n| n <= MAX_AUDIO)
                .ok_or_else(|| Error("Playback placement exceeds sample budget".into()))?;
            retained = retained
                .checked_add(samples.len())
                .filter(|&n| n <= MAX_AUDIO)
                .ok_or_else(|| {
                    Error("Combined sentence audio exceeds the playback memory budget".into())
                })?;
            prefix_end = prefix_end.max(end);
            pieces.push(Piece {
                start: *start,
                samples: Arc::clone(samples),
                prefix_end,
                retained,
            });
        }
        self.blocks
            .get(index)
            .ok_or_else(|| Error("Unknown playback block".into()))?
            .set(block.clone())
            .map_err(|_| Error("Playback block was published twice".into()))?;
        self.ready_units.fetch_add(audio.len(), Ordering::Release);
        self.known.store(sealed, Ordering::Release);
        Ok(())
    }

    pub(super) fn finish(&self, plan: &PreparedProject) -> Result<()> {
        if self.ready_units.load(Ordering::Acquire) != self.units
            || plan.units.len() != self.units
            || self.blocks.iter().any(|b| b.get().is_none())
            || plan.samples < self.known.load(Ordering::Acquire)
            || plan.samples > MAX_AUDIO
            || plan.samples == 0
        {
            return Err(Error("Incomplete sequential playback plan".into()));
        }
        self.known.store(plan.samples, Ordering::Release);
        self.length
            .set(plan.samples)
            .map_err(|_| Error("Playback was completed twice".into()))
    }

    pub(super) fn window(
        &self,
        start: usize,
        end: usize,
    ) -> std::result::Result<Option<Vec<f32>>, String> {
        if start > end || end > MAX_AUDIO || self.length.get().is_some_and(|&n| end > n) {
            return Err("Playback source window is outside the project".into());
        }
        if end > self.known.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut output = vec![0.0; end - start];
        let pieces = self
            .audio
            .lock()
            .map_err(|_| "Playback audio unavailable")?;
        let first = pieces.partition_point(|piece| piece.prefix_end <= start);
        for piece in pieces[first..].iter().take_while(|piece| piece.start < end) {
            let from = start.saturating_sub(piece.start);
            let to = (end - piece.start).min(piece.samples.len());
            if let Some(samples) = piece.samples.get(from..to) {
                crate::app::placement::mix(
                    &mut output,
                    piece.start.saturating_sub(start),
                    samples,
                )?;
            }
        }
        Ok(Some(output))
    }
}
