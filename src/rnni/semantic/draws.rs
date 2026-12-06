use crate::{Result, sampling::NormalStream, tensor::Tensor};

fn uniform(stream: &mut NormalStream) -> f64 {
    let bits = (u64::from(stream.word()) << 32 | u64::from(stream.word())) & ((1 << 53) - 1);
    bits as f64 / (1u64 << 53) as f64
}

pub(super) fn race(stream: &mut NormalStream, weights: &[f32]) -> usize {
    let mut best = 0;
    let mut highest = f32::NEG_INFINITY;
    for (id, &weight) in weights.iter().enumerate() {
        let noise = -(-uniform(stream)).ln_1p() as f32;
        if weight > 0.0 {
            let score = weight / noise;
            if score > highest {
                highest = score;
                best = id;
            }
        }
    }
    best
}

pub(in crate::rnni) fn acoustic_noise(
    rows: usize,
    cols: usize,
    stream: &mut NormalStream,
) -> Result<Tensor> {
    let mut noise = Tensor::zeros(rows, cols)?;
    let size = noise.values().len();
    let mut set = |i: usize, value| noise.row_mut(i % rows)[i / rows] = value;
    if size < 16 {
        for i in (0..size).step_by(2) {
            let angle = std::f64::consts::TAU * uniform(stream);
            let radius = (-2.0 * (-uniform(stream)).ln_1p()).sqrt();
            let (s, c) = angle.sin_cos();
            set(i, (radius * c) as f32);
            if i + 1 < size {
                set(i + 1, (radius * s) as f32);
            }
        }
    } else {
        let mut group = |start: usize, stream: &mut NormalStream| {
            let u: [f32; 16] =
                std::array::from_fn(|_| (stream.word() & 0xff_ffff) as f32 / 16777216.0);
            for j in 0..8 {
                let radius = (-2.0 * (-u[j]).ln_1p()).sqrt();
                let (s, c) = (std::f32::consts::TAU * u[8 + j]).sin_cos();
                set(start + j, radius * c);
                set(start + 8 + j, radius * s);
            }
        };
        for start in (0..size / 16).map(|i| 16 * i) {
            group(start, stream);
        }
        if size % 16 != 0 {
            for _ in 0..size % 16 {
                stream.word();
            }
            group(size - 16, stream);
        }
    }
    Ok(noise)
}
