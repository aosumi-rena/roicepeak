use crate::{Result, graph::Budget, invalid, tensor::MAX_ELEMENTS};

pub(super) fn sample_at(tick: usize, rate: u32) -> Result<usize> {
    (tick as u64)
        .checked_mul(u64::from(rate))
        .map(|v| v.div_ceil(200))
        .filter(|&v| v <= MAX_ELEMENTS as u64)
        .map(|v| v as usize)
        .ok_or_else(|| invalid("Semantic waveform exceeds the compression limit"))
}

#[derive(Clone, Copy)]
struct Boundary {
    source: usize,
    target: usize,
}

pub(super) fn compress(
    samples: &[f32],
    rate: u32,
    source: &[usize],
    target: &[usize],
    pauses: &[bool],
    budget: &mut Budget,
) -> Result<Vec<f32>> {
    if source.len() != target.len()
        || source.len() != pauses.len()
        || !(8_000..=96_000).contains(&rate)
    {
        return Err(invalid("Invalid semantic compression timing"));
    }
    budget.spend(0, 2 * (source.len() + 1))?;
    let mut bounds = Vec::with_capacity(source.len() + 1);
    bounds.push(Boundary {
        source: 0,
        target: 0,
    });
    let (mut from, mut to) = (0usize, 0usize);
    for (&a, &b) in source.iter().zip(target) {
        if b > a {
            return Err(invalid("Semantic compression cannot extend a phone"));
        }
        from = from
            .checked_add(a)
            .ok_or_else(|| invalid("Invalid source duration"))?;
        to = to
            .checked_add(b)
            .ok_or_else(|| invalid("Invalid target duration"))?;
        bounds.push(Boundary {
            source: sample_at(from, rate)?,
            target: sample_at(to, rate)?,
        });
    }
    let end = bounds[source.len()];
    if end.source != samples.len() {
        return Err(invalid(
            "Semantic compression source differs from its timing",
        ));
    }
    budget.spend(0, end.target)?;
    let mut output = vec![0.0; end.target];
    let mut i = 0;
    while i < source.len() {
        let mut j = i + 1;
        if target[i] > 0 {
            if source[i] == target[i] {
                let s = &samples[bounds[i].source..bounds[j].source];
                let d = &mut output[bounds[i].target..bounds[j].target];
                if s.len() == d.len() {
                    d.copy_from_slice(s);
                } else {
                    let scale = (s.len() - 1) as f64 / (d.len() - 1) as f64;
                    for (t, v) in d.iter_mut().enumerate() {
                        let position = t as f64 * scale;
                        let l = (position as usize).min(s.len() - 1);
                        *v = s[l] + (s[(l + 1).min(s.len() - 1)] - s[l]) * position.fract() as f32;
                    }
                }
            } else {
                if !pauses[i] {
                    while j < source.len() && !pauses[j] && target[j] > 0 && target[j] < source[j] {
                        j += 1;
                    }
                }
                compress_span(samples, &mut output, &bounds[i..=j], rate as usize, budget)?;
            }
        }
        i = j;
    }
    Ok(output)
}

fn compress_span(
    input: &[f32],
    output: &mut [f32],
    bounds: &[Boundary],
    rate: usize,
    budget: &mut Budget,
) -> Result<()> {
    let first = bounds[0];
    let last = bounds[bounds.len() - 1];
    let input = &input[first.source..last.source];
    let output = &mut output[first.target..last.target];
    if output.len() < 3 {
        if let Some(v) = output.first_mut() {
            *v = input[0];
        }
        if output.len() == 2 {
            output[1] = input[input.len() - 1];
        }
        return Ok(());
    }
    let window = (rate / 25).min((output.len() * 2 / 3).max(2));
    let extent = output.len() - window;
    let hops = extent.div_ceil(window / 2);
    output[..window].copy_from_slice(&input[..window]);
    let mut previous = 0;
    for k in 1..=hops {
        let start = ((k as u64 * extent as u64 + hops as u64 / 2) / hops as u64) as usize;
        let overlap = previous + window - start;
        let limit = input.len() - window;
        let pos = if k == hops {
            limit
        } else {
            let center = first.target + start + window / 2;
            let j = bounds.partition_point(|b| b.target <= center);
            let (a, b) = (bounds[j - 1], bounds[j]);
            let fraction = (center - a.target) as f64 / (b.target - a.target) as f64;
            let center = (a.source - first.source) as f64 + fraction * (b.source - a.source) as f64;
            let nominal = ((center.round() as usize).saturating_sub(window / 2)).min(limit);
            best_start(
                input,
                &output[start..start + overlap],
                nominal,
                limit,
                rate,
                budget,
            )?
        };
        budget.spend(overlap * 6, 0)?;
        for t in 0..overlap {
            let weight = (0.5
                - 0.5 * (std::f64::consts::PI * (t as f64 + 0.5) / overlap as f64).cos())
                as f32;
            output[start + t] = output[start + t] * (1.0 - weight) + input[pos + t] * weight;
        }
        output[start + overlap..start + window]
            .copy_from_slice(&input[pos + overlap..pos + window]);
        previous = start;
    }
    Ok(())
}

fn best_start(
    input: &[f32],
    reference: &[f32],
    nominal: usize,
    limit: usize,
    rate: usize,
    budget: &mut Budget,
) -> Result<usize> {
    let radius = rate / 100;
    let lo = nominal.saturating_sub(radius);
    let hi = (nominal + radius).min(limit);
    let stride = (rate / 8000).max(1);
    budget.spend(
        2 * ((hi - lo) / stride + 1) * reference.len().div_ceil(stride)
            + 2 * (2 * stride + 1) * reference.len(),
        0,
    )?;
    if reference.iter().all(|&v| v == 0.0) {
        return Ok(nominal);
    }
    let search = |low: usize, high: usize, step: usize| {
        let mut best = nominal;
        let mut score = f64::NEG_INFINITY;
        for pos in (low..=high).step_by(step) {
            let (mut cross, mut power) = (0.0, 0.0);
            for t in (0..reference.len()).step_by(step) {
                let sample = f64::from(input[pos + t]);
                cross += f64::from(reference[t]) * sample;
                power += sample * sample;
            }
            if power > 0.0 {
                let correlation = cross / power.sqrt();
                if correlation > score
                    || (correlation == score && pos.abs_diff(nominal) < best.abs_diff(nominal))
                {
                    score = correlation;
                    best = pos;
                }
            }
        }
        best
    };
    let coarse = search(lo, hi, stride);
    Ok(if stride == 1 {
        coarse
    } else {
        search(
            lo.max(coarse.saturating_sub(stride)),
            hi.min(coarse + stride),
            1,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiny_spans_keep_their_available_endpoints() {
        for size in 0..=6 {
            let input = [0.1, 0.2, 0.9, -0.7, 0.3, 0.5, -0.1, 0.6];
            let bounds = [
                Boundary {
                    source: 0,
                    target: 0,
                },
                Boundary {
                    source: input.len(),
                    target: size,
                },
            ];
            let mut output = vec![0.; size];
            compress_span(&input, &mut output, &bounds, 48000, &mut Budget::default()).unwrap();
            if size > 0 {
                assert_eq!(output[0], input[0]);
            }
            if size > 1 {
                assert_eq!(output.last(), input.last());
            }
        }
    }

    #[test]
    fn deleted_phone_and_empty_pause_keep_their_neighbors_separate() {
        let mut input = vec![0.25; 320];
        input.extend(vec![0.9; 80]);
        input.extend(vec![0.; 160]);
        input.extend(vec![-0.5; 320]);
        let out = compress(
            &input,
            16000,
            &[4, 1, 0, 2, 4],
            &[2, 0, 0, 1, 4],
            &[false, false, true, true, false],
            &mut Budget::default(),
        )
        .unwrap();
        assert_eq!(out.len(), 560);
        assert!(out[..160].iter().all(|&v| (v - 0.25).abs() < 1e-6));
        assert!(out[160..240].iter().all(|&v| v == 0.));
        assert_eq!(&out[240..], &input[560..]);
    }

    #[test]
    fn fractional_clock_keeps_phone_endpoints_and_absolute_length() {
        let input: Vec<_> = (0..882).map(|i| i as f32 / 1000.).collect();
        let out = compress(
            &input,
            44100,
            &[2, 1, 1],
            &[1, 1, 1],
            &[false, true, false],
            &mut Budget::default(),
        )
        .unwrap();
        assert_eq!(out.len(), 662);
        assert_eq!([out[0], out[220]], [input[0], input[440]]);
        assert_eq!([out[221], out[440]], [input[441], input[661]]);
        assert_eq!([out[441], out[661]], [input[662], input[881]]);
    }
}
