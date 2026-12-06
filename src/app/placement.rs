use crate::app::document::{Block, OffsetMode};

const SAMPLE_RATE: f64 = 48_000.0;

pub struct SentencePlacement {
    pub start: f64,
    pub duration: f64,
    pub sample_start: usize,
}

pub struct BlockPlacement {
    pub start: f64,
    pub duration: f64,
    pub sample_end: usize,
    pub sentences: Vec<SentencePlacement>,
}

#[derive(Clone, Copy, Default)]
struct Anchor {
    seconds: f64,
    sample: usize,
}

impl Anchor {
    fn after_samples(self, count: usize, limit: usize) -> Result<Self, String> {
        let sample = self
            .sample
            .checked_add(count)
            .filter(|&v| v <= limit)
            .ok_or("Project placement exceeds the synthesis sample budget")?;
        let seconds = self.seconds + count as f64 / SAMPLE_RATE;
        Ok(Self { seconds, sample })
    }
}

pub struct Planner {
    previous: Option<(Anchor, Anchor)>,
    maximum_end: usize,
    max_samples: usize,
}

impl Planner {
    pub fn new(max_samples: usize) -> Self {
        Self {
            previous: None,
            maximum_end: 0,
            max_samples,
        }
    }

    pub fn append(
        &mut self,
        block: &Block,
        sentence_samples: &[usize],
    ) -> Result<BlockPlacement, String> {
        if !block.offset_seconds.is_finite() {
            return Err("Block offset must be finite".into());
        }
        let reference = match (block.offset_mode, self.previous) {
            (OffsetMode::PreviousStart, Some((start, _))) => start,
            (OffsetMode::PreviousEnd, Some((_, end))) => end,
            _ => Anchor::default(),
        };
        let start = if block.offset_seconds == 0.0 {
            reference
        } else {
            let seconds = (reference.seconds + block.offset_seconds).max(0.0);
            let index = sample_index(seconds, self.max_samples)?;
            let sample = if block.offset_seconds > 0.0 {
                index.max(reference.sample)
            } else {
                index.min(reference.sample)
            };
            Anchor { seconds, sample }
        };
        let mut cursor = start;
        let mut sentences = Vec::with_capacity(sentence_samples.len());
        for &count in sentence_samples {
            sentences.push(SentencePlacement {
                start: cursor.seconds,
                duration: count as f64 / SAMPLE_RATE,
                sample_start: cursor.sample,
            });
            cursor = cursor.after_samples(count, self.max_samples)?;
        }
        if !sentences.is_empty() {
            self.previous = Some((start, cursor));
            let timeline_end = sample_index(cursor.seconds, self.max_samples)?;
            self.maximum_end = self.maximum_end.max(cursor.sample).max(timeline_end);
        }
        Ok(BlockPlacement {
            start: start.seconds,
            duration: (cursor.sample - start.sample) as f64 / SAMPLE_RATE,
            sample_end: cursor.sample,
            sentences,
        })
    }

    pub fn sample_count(&self) -> usize {
        self.maximum_end
    }
}
fn sample_index(seconds: f64, max_samples: usize) -> Result<usize, String> {
    let samples = (seconds * SAMPLE_RATE).floor();
    if !samples.is_finite() || samples < 0.0 || samples > max_samples as f64 {
        return Err("Project placement exceeds the synthesis sample budget".into());
    }
    Ok(samples as usize)
}

pub fn mix(output: &mut [f32], sample_start: usize, pcm: &[f32]) -> Result<(), String> {
    let destination = output
        .get_mut(sample_start..)
        .and_then(|tail| tail.get_mut(..pcm.len()))
        .ok_or("Sentence extends outside the project audio buffer")?;
    for (destination, source) in destination.iter_mut().zip(pcm) {
        let value = *destination + *source;
        if !value.is_finite() {
            return Err("Non-finite mixed speech sample".into());
        }
        *destination = value;
    }
    Ok(())
}
