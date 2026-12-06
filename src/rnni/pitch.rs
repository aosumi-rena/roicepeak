use crate::{Result, graph::Budget, invalid, tensor::MAX_ELEMENTS};
use std::ops::Range;

const TICKS: usize = 200;
const FLOOR: f64 = 60.;
const CEILING: f64 = 650.;

struct Grid {
    rate: usize,
    ticks: usize,
    samples: usize,
}

impl Grid {
    fn new(rate: u32, samples: &[f32]) -> Result<Self> {
        if !(8_000..=96_000).contains(&rate)
            || samples.len() > MAX_ELEMENTS
            || samples.iter().any(|x| !x.is_finite())
        {
            return Err(invalid("Invalid speech waveform for pitch analysis"));
        }
        let rate = rate as usize;
        let ticks = (samples.len() as u64 * TICKS as u64).div_ceil(rate as u64) as usize;
        Ok(Self {
            rate,
            ticks,
            samples: samples.len(),
        })
    }

    fn sample(&self, tick: usize) -> usize {
        ((tick as u64 * self.rate as u64).div_ceil(TICKS as u64) as usize).min(self.samples)
    }

    fn tick(&self, sample: usize) -> usize {
        (sample as u64 * TICKS as u64 / self.rate as u64) as usize
    }
}

pub fn measured_f0(samples: &[f32], rate: u32, budget: &mut Budget) -> Result<Vec<f32>> {
    let grid = Grid::new(rate, samples)?;
    budget.spend(0, grid.ticks)?;
    let mut result = vec![0.; grid.ticks];
    let options = world_rs::dio::DioOption {
        f0_floor: FLOOR,
        f0_ceil: CEILING,
        ..world_rs::dio::initialize_dio_option()
    };
    for start in (0..grid.ticks).step_by(600) {
        let end = (start + 600).min(grid.ticks);
        let left = start.saturating_sub(40);
        let section = &samples[grid.sample(left)..grid.sample((end + 40).min(grid.ticks))];
        if section.len() < (2. * f64::from(rate) / FLOOR).ceil() as usize
            || section.iter().all(|&v| v == 0.)
        {
            continue;
        }
        let fft = (section.len() + grid.rate / FLOOR as usize * 4 + 1).next_power_of_two();
        budget.spend(
            fft.saturating_mul(fft.ilog2() as usize).saturating_mul(32),
            32 * fft + section.len(),
        )?;
        let wave: Vec<f64> = section.iter().copied().map(f64::from).collect();
        let estimated = world_rs::dio::dio(&wave, f64::from(rate), &options)
            .map_err(|e| invalid(format!("Speech pitch analysis failed: {e}")))?;
        let hertz = world_rs::stonemask::stone_mask(
            &wave,
            wave.len(),
            f64::from(rate),
            &estimated.temporal_positions,
            &estimated.f0,
            estimated.f0_length,
        )
        .map_err(|e| invalid(format!("Speech pitch refinement failed: {e}")))?;
        let values = hertz
            .get(start - left..end - left)
            .ok_or_else(|| invalid("Incomplete speech pitch analysis"))?;
        for (v, &hz) in result[start..end].iter_mut().zip(values) {
            if (FLOOR..=CEILING).contains(&hz) {
                *v = hz as f32;
            }
        }
    }
    Ok(result)
}

fn next_span(from: usize, end: usize, active: impl Fn(usize) -> bool) -> Option<Range<usize>> {
    let start = (from..end).find(|&i| active(i))?;
    Some(start..(start + 1..end).find(|&i| !active(i)).unwrap_or(end))
}

struct Voiced<'a> {
    x: &'a [f32],
    f0: &'a [f32],
    grid: &'a Grid,
    frames: Range<usize>,
    samples: Range<usize>,
}

impl Voiced<'_> {
    fn marks(&self, budget: &mut Budget) -> Result<Vec<usize>> {
        if (self.samples.len() as f64)
            < 2. * self.grid.rate as f64 / f64::from(self.f0[self.frames.start])
        {
            return Ok(Vec::new());
        }
        let mut anchor = self.samples.start;
        for i in self.samples.clone() {
            if self.x[i].abs() > self.x[anchor].abs() {
                anchor = i;
            }
        }
        let mut marks = self.follow(anchor, -1., budget)?;
        marks.reverse();
        marks.push(anchor);
        marks.extend(self.follow(anchor, 1., budget)?);
        Ok(marks)
    }

    fn follow(
        &self,
        mut current: usize,
        direction: f64,
        budget: &mut Budget,
    ) -> Result<Vec<usize>> {
        let stride = (self.grid.rate / 24_000).max(1);
        let mut marks = Vec::new();
        loop {
            let p = self.grid.rate as f64 / f64::from(self.f0[self.grid.tick(current)]);
            let guess = current as f64 + direction * p;
            if guess < self.samples.start as f64 || guess >= self.samples.end as f64 {
                break;
            }
            let center = guess.round() as usize;
            let radius = ((0.20 * p) as usize).max(2);
            let half = ((0.40 * p).round() as usize).max(4);
            if current < half || current + half >= self.x.len() || self.x.len() <= half {
                break;
            }
            let first = center
                .saturating_sub(radius)
                .max(half)
                .max(self.samples.start);
            let last = (center + radius)
                .min(self.x.len() - half - 1)
                .min(self.samples.end - 1);
            if first > last {
                break;
            }
            let n = (2 * half + 1).div_ceil(stride);
            budget.spend((last + 1 - first).saturating_mul(n * 2), 1)?;
            let mut best = first;
            let mut highest = f64::NEG_INFINITY;
            for i in first..=last {
                let mut dot = 0.;
                let mut energy = 0.;
                for offset in (0..=2 * half).step_by(stride) {
                    let candidate = f64::from(self.x[i - half + offset]);
                    dot += candidate * f64::from(self.x[current - half + offset]);
                    energy += candidate * candidate;
                }
                let score = dot / energy.max(1e-20).sqrt();
                if score > highest {
                    highest = score;
                    best = i;
                }
            }
            if direction * (best as f64 - current as f64) <= 2. {
                break;
            }
            marks.push(best);
            current = best;
        }
        Ok(marks)
    }

    fn edit(
        &self,
        output: &mut [f32],
        frames: Range<usize>,
        cents: &[f32],
        marks: &[usize],
        budget: &mut Budget,
    ) -> Result<()> {
        let a = self.grid.sample(frames.start);
        let b = self.grid.sample(frames.end);
        let n = b - a;
        if n < 2 {
            return Ok(());
        }
        budget.spend(0, 2 * n + frames.len())?;
        let mut signal = vec![0.; n];
        let mut weight = vec![0.; n];
        let preceding = marks.partition_point(|&m| m <= a).saturating_sub(1);
        let mut center = marks[preceding] as f64;
        if center > a as f64 {
            center -= self.grid.rate as f64 / f64::from(self.f0[frames.start]);
        }
        let stop = b as f64 + self.grid.rate as f64 / f64::from(self.f0[frames.end - 1]);
        while center < stop {
            let pos = center.round() as isize;
            let j = marks.partition_point(|&m| (m as isize) < pos);
            let j = if j == marks.len()
                || (j > 0 && pos - marks[j - 1] as isize <= marks[j] as isize - pos)
            {
                j - 1
            } else {
                j
            };
            let origin = marks[j] as isize;
            let prev = if j > 0 {
                marks[j] - marks[j - 1]
            } else {
                marks[1] - marks[0]
            } as isize;
            let next = if j + 1 < marks.len() {
                (marks[j + 1] - marks[j]) as isize
            } else {
                prev
            };
            let first = (a as isize).max(pos - prev).max(pos - origin);
            let last = (b as isize)
                .min(pos + next + 1)
                .min(pos + self.x.len() as isize - origin);
            budget.spend((last - first).max(0) as usize * 8, 0)?;
            for k in first..last {
                let shift = k - pos;
                let width = if shift <= 0 { prev } else { next };
                let window = 0.5 + 0.5 * (std::f64::consts::PI * shift as f64 / width as f64).cos();
                let dst = k as usize - a;
                signal[dst] += f64::from(self.x[(origin + shift) as usize]) * window;
                weight[dst] += window;
            }
            let tick = (center * TICKS as f64 / self.grid.rate as f64).round() as usize;
            let tick = tick.clamp(frames.start, frames.end - 1);
            let source = marks
                .partition_point(|&m| (m as f64) < center)
                .saturating_sub(1)
                .min(marks.len() - 2);
            let hz = f64::from(self.f0[tick]);
            let target =
                (hz * (f64::from(cents[tick]) / 1200.).clamp(-8., 8.).exp2()).clamp(40., 1000.);
            center += (marks[source + 1] - marks[source]) as f64 * hz / target;
        }
        let mut frequencies = self.f0[frames].to_vec();
        let mid = frequencies.len() / 2;
        frequencies.select_nth_unstable_by(mid, f32::total_cmp);
        let fade = ((1.5 * self.grid.rate as f64 / f64::from(frequencies[mid])).round() as usize)
            .clamp(1, n / 2);
        for k in 0..n {
            if weight[k] <= 1e-6 {
                continue;
            }
            let distance = k.min(n - 1 - k);
            let mix = if distance < fade {
                (std::f64::consts::FRAC_PI_2 * distance as f64 / fade as f64)
                    .sin()
                    .powi(2)
            } else {
                1.
            };
            let dry = f64::from(self.x[a + k]);
            output[a + k] = (dry + mix * (signal[k] / weight[k] - dry)) as f32;
        }
        Ok(())
    }
}

pub fn apply_pitch(
    samples: &mut [f32],
    rate: u32,
    base_hz: &[f32],
    cents: &[f32],
    budget: &mut Budget,
) -> Result<()> {
    let grid = Grid::new(rate, samples)?;
    if grid.ticks != base_hz.len()
        || grid.ticks != cents.len()
        || cents.iter().any(|x| !x.is_finite())
        || base_hz
            .iter()
            .any(|&v| v != 0. && !(FLOOR..=CEILING).contains(&f64::from(v)))
    {
        return Err(invalid("Invalid waveform pitch control grid"));
    }
    if !base_hz.iter().zip(cents).any(|(&v, &c)| v > 0. && c != 0.) {
        return Ok(());
    }
    budget.spend(0, samples.len())?;
    let mut output = samples.to_vec();
    let mut from = 0;
    while let Some(frames) = next_span(from, grid.ticks, |i| base_hz[i] > 0.) {
        from = frames.end;
        if cents[frames.clone()].iter().all(|&v| v == 0.) {
            continue;
        }
        let segment = Voiced {
            x: samples,
            f0: base_hz,
            grid: &grid,
            samples: grid.sample(frames.start)..grid.sample(frames.end),
            frames: frames.clone(),
        };
        let marks = segment.marks(budget)?;
        if marks.len() < 3 {
            continue;
        }
        let mut tick = frames.start;
        while let Some(active) = next_span(tick, frames.end, |i| cents[i] != 0.) {
            tick = active.end;
            segment.edit(&mut output, active, cents, &marks, budget)?;
        }
    }
    samples.copy_from_slice(&output);
    Ok(())
}
