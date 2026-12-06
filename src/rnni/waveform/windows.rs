use super::{BANDS, BINS, COLUMNS, FFT, HOP, RATE, Tensor};
use std::ops::Range;

const WINDOW: usize = 2048;
const BLEND: usize = 16;
const GUARD: usize = 14;
const SEARCH: usize = 180;

pub(super) struct Window {
    pub source: Range<usize>,
    output: Range<usize>,
}

pub(super) fn plan(features: &Tensor) -> Vec<Window> {
    let mut windows = Vec::new();
    let mut start = 0usize;
    while start < features.rows() {
        let source_start = start.saturating_sub(GUARD);
        let prefix = usize::from(source_start > 0) * 2;
        let limit = source_start + WINDOW - prefix;
        let end = if features.rows() <= limit {
            features.rows()
        } else {
            let target = limit - BLEND - GUARD;
            let mut best = target;
            let mut quietest = f64::INFINITY;
            for index in target - SEARCH..=target {
                let region = &features.values()[index * COLUMNS..(index + BLEND) * COLUMNS];
                if region.chunks_exact(COLUMNS).all(|r| r[0] == 0.0) {
                    let level: f64 = region
                        .chunks_exact(COLUMNS)
                        .map(|r| {
                            f64::from(
                                r[1..=BANDS]
                                    .iter()
                                    .copied()
                                    .fold(f32::NEG_INFINITY, f32::max),
                            )
                        })
                        .sum();
                    if level <= quietest {
                        quietest = level;
                        best = index;
                    }
                }
            }
            best
        };
        let output_end = (end + BLEND).min(features.rows());
        windows.push(Window {
            source: source_start..(output_end + GUARD).min(features.rows()),
            output: start..output_end,
        });
        start = end;
    }
    windows
}

fn coarse(raw: f32) -> f64 {
    if raw < (RATE / FFT + 1) as f32 {
        0.0
    } else {
        f64::from(raw)
    }
}

impl Window {
    fn prefix(&self) -> usize {
        usize::from(self.source.start > 0) * 2
    }

    pub fn frame_count(&self) -> usize {
        self.source.len() + self.prefix()
    }

    pub fn cost(&self, features: &Tensor) -> usize {
        let mut previous: f64 = 0.0;
        let mut last: f64 = 0.0;
        let mut frequency_sum = self.prefix() as f64 * 500.0;
        for index in self.source.clone() {
            previous = last;
            last = coarse(features.row(index)[0]);
            if last == 0.0 {
                last = 500.0;
            }
            frequency_sum += previous.max(last);
        }
        frequency_sum += 2.0 * last + previous + 500.0;
        let pulses = (frequency_sum * HOP as f64 / RATE as f64).ceil() as usize + 1;
        pulses
            .saturating_mul(8 * FFT * FFT.ilog2() as usize)
            .saturating_add(self.frame_count() * BINS * 2)
    }

    pub fn append(&self, wave: &[f64], output: &mut Vec<f32>) {
        let offset = (self.prefix() + self.output.start - self.source.start) * HOP;
        let current = &wave[offset..offset + self.output.len() * HOP];
        let overlap = &mut output[self.output.start * HOP..];
        let len = overlap.len();
        if len > 0 {
            let (mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0);
            for (&left, &right) in overlap.iter().zip(current) {
                let left = f64::from(left);
                xx += left * left;
                yy += right * right;
                xy += left * right;
            }
            let correlation = if xx * yy > 0.0 {
                (xy / (xx * yy).sqrt()).clamp(0.0, 1.0)
            } else {
                0.0
            };
            for (i, (left, &right)) in overlap.iter_mut().zip(current).enumerate() {
                let t = i as f64 / (len - 1) as f64;
                let b = 0.5 - 0.5 * (std::f64::consts::PI * t).cos();
                let a = 1.0 - b;
                let norm = (a * a + b * b + 2.0 * correlation * a * b).sqrt();
                *left = ((a * f64::from(*left) + b * right) / norm) as f32;
            }
        }
        output.extend(current[len..].iter().map(|&v| v as f32));
    }
}

#[derive(Default)]
pub(super) struct PulsePhase {
    frame: usize,
    cycles: f64,
}

fn interval_cycles(a: f64, b: f64, frame: usize) -> f64 {
    if a == 0.0 && b == 0.0 {
        return 500.0 * HOP as f64 / RATE as f64;
    }
    if a != 0.0 && b != 0.0 {
        return (a * (HOP + 1) as f64 + b * (HOP - 1) as f64) / (2.0 * RATE as f64);
    }
    let t0 = frame as f64 * 0.005;
    let dt = (frame + 1) as f64 * 0.005 - t0;
    (0..HOP)
        .map(|k| {
            let t = (((frame * HOP + k) as f64 / RATE as f64) - t0) / dt;
            let voiced = if a == 0.0 { t > 0.5 } else { 1.0 - t > 0.5 };
            if voiced { a + (b - a) * t } else { 500.0 }
        })
        .sum::<f64>()
        / RATE as f64
}

impl PulsePhase {
    pub fn prime(&mut self, features: &Tensor, start: usize) -> Option<f64> {
        if start == 0 {
            return None;
        }
        for frame in self.frame..start {
            self.cycles += interval_cycles(
                coarse(features.row(frame)[0]),
                coarse(features.row(frame + 1)[0]),
                frame,
            );
        }
        self.frame = start;
        self.cycles = self.cycles.fract();
        let first = coarse(features.row(start)[0]);
        let phase = |hz| interval_cycles(hz, hz, 0) + interval_cycles(hz, first, 1);
        let baseline = phase(200.0);
        let slope = (phase(400.0) - baseline) / 200.0;
        Some(200.0 + (self.cycles - baseline).rem_euclid(1.0) / slope)
    }
}
