mod windows;

use crate::{
    Result,
    graph::Budget,
    invalid,
    tensor::{Tensor, checked_elements},
};
use std::sync::OnceLock;

const RATE: usize = 48_000;
const HOP: usize = 240;
const FFT: usize = 2048;
const BINS: usize = FFT / 2 + 1;
const BANDS: usize = 64;
const AP_BANDS: usize = 5;
const COLUMNS: usize = 1 + BANDS + AP_BANDS;
const EPS: f64 = 1e-12;

struct Interpolation {
    left: usize,
    fraction: f64,
}

impl Interpolation {
    fn grid(nodes: &[f64]) -> Vec<Self> {
        (0..BINS)
            .map(|bin| {
                let hz = (bin * RATE) as f64 / FFT as f64;
                let upper = nodes
                    .partition_point(|&node| node < hz)
                    .clamp(1, nodes.len() - 1);
                let left = upper - 1;
                Self {
                    left,
                    fraction: (hz - nodes[left]) / (nodes[upper] - nodes[left]),
                }
            })
            .collect()
    }

    fn sample(&self, nodes: &[f64]) -> f64 {
        let a = nodes[self.left];
        a + (nodes[self.left + 1] - a) * self.fraction
    }
}

struct Decoder {
    spectrum: Vec<Interpolation>,
    aperiodicity: Vec<Interpolation>,
}

impl Decoder {
    fn new() -> Self {
        let nyquist = (RATE / 2) as f64;
        let scale = (1.0 + nyquist / 700.0).ln() / (BANDS - 1) as f64;
        let mut frequencies: [f64; BANDS] =
            std::array::from_fn(|i| 700.0 * (scale * i as f64).exp_m1());
        frequencies[BANDS - 1] = nyquist;
        Self {
            spectrum: Interpolation::grid(&frequencies),
            aperiodicity: Interpolation::grid(&[
                0.0, 3000.0, 6000.0, 9000.0, 12000.0, 15000.0, nyquist,
            ]),
        }
    }

    fn spectrum(&self, row: &[f32]) -> Vec<f64> {
        let nodes: [f64; BANDS] = std::array::from_fn(|i| f64::from(row[1 + i]));
        self.spectrum
            .iter()
            .map(|bin| bin.sample(&nodes).exp())
            .collect()
    }

    fn aperiodicity(&self, coded: &[f32]) -> Vec<f64> {
        if coded.iter().map(|&x| f64::from(x)).sum::<f64>() > -0.5 * AP_BANDS as f64 {
            return vec![1.0 - EPS; BINS];
        }
        let mut nodes = [-EPS; AP_BANDS + 2];
        nodes[0] = -60.0;
        for (dest, &db) in nodes[1..=AP_BANDS].iter_mut().zip(coded) {
            *dest = f64::from(db);
        }
        self.aperiodicity
            .iter()
            .map(|bin| (bin.sample(&nodes) * (std::f64::consts::LN_10 / 20.0)).exp())
            .collect()
    }

    fn synthesize(&self, rows: &[f32], prime: Option<f64>) -> Result<Vec<f64>> {
        let prefix = if prime.is_some() { 2 } else { 0 };
        let frames = rows.len() / COLUMNS + prefix;
        let mut f0 = Vec::with_capacity(frames);
        let mut spectrum = Vec::with_capacity(frames);
        let mut aperiodicity = Vec::with_capacity(frames);
        if let Some(pitch) = prime {
            let row = &rows[..COLUMNS];
            for _ in 0..2 {
                f0.push(pitch);
                spectrum.push(self.spectrum(row));
                aperiodicity.push(self.aperiodicity(&row[1 + BANDS..]));
            }
        }
        for row in rows.chunks_exact(COLUMNS) {
            f0.push(f64::from(row[0]));
            spectrum.push(self.spectrum(row));
            aperiodicity.push(self.aperiodicity(&row[1 + BANDS..]));
        }
        world_rs::synthesis::synthesis(
            &f0,
            frames,
            &spectrum,
            &aperiodicity,
            FFT,
            5.0,
            RATE as f64,
            frames * HOP,
        )
        .map_err(|error| invalid(format!("WORLD synthesis: {error}")))
    }
}

pub fn render(features: &Tensor, budget: &mut Budget) -> Result<Tensor> {
    let frames = features.rows();
    if features.cols() != COLUMNS || frames == 0 {
        return Err(invalid(
            "WORLD requires one or more frames of 70 acoustic values",
        ));
    }
    let samples = checked_elements(1, frames.saturating_mul(HOP))?;
    for row in features.values().chunks_exact(COLUMNS) {
        if !(0.0..=(RATE / 2) as f32).contains(&row[0])
            || row[1..=BANDS]
                .iter()
                .any(|&x| !(-700.0..=176.0).contains(&x))
            || row[1 + BANDS..].iter().any(|&x| !x.is_finite() || x > 0.0)
        {
            return Err(invalid(
                "Invalid WORLD pitch, log-power envelope or coded aperiodicity",
            ));
        }
    }
    let segments = windows::plan(features);
    let largest = segments.iter().map(|s| s.frame_count()).max().unwrap();
    let elements = largest * 2 * (4 * BINS + 12 * HOP + 16) + 64 * FFT + samples;
    let work = segments
        .iter()
        .fold(0usize, |sum, s| sum.saturating_add(s.cost(features)));
    budget.spend(work, elements)?;
    static DECODER: OnceLock<Decoder> = OnceLock::new();
    let decoder = DECODER.get_or_init(Decoder::new);
    let mut output = Vec::with_capacity(samples);
    let mut phase = windows::PulsePhase::default();
    for segment in segments {
        let prime = phase.prime(features, segment.source.start);
        let rows = &features.values()[segment.source.start * COLUMNS..segment.source.end * COLUMNS];
        let wave = decoder.synthesize(rows, prime)?;
        segment.append(&wave, &mut output);
    }
    Tensor::new(1, samples, output)
}
