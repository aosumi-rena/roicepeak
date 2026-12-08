use crate::{
    Result, invalid,
    phonemes::Encoded,
    tensor::{MAX_ELEMENTS, Tensor},
};
use std::{collections::BTreeMap, ops::Range};

pub const LIMIT_CENTS: i16 = 1200;
pub type Knots = [i16; 3];

pub fn valid(knots: &Knots) -> bool {
    knots
        .iter()
        .all(|v| (-LIMIT_CENTS..=LIMIT_CENTS).contains(v))
}

pub fn automatic(knots: &Knots) -> bool {
    *knots == [0; 3]
}

fn rimes(encoded: &Encoded, counts: &[usize]) -> impl Iterator<Item = (usize, Range<usize>)> {
    let mut phone = 0;
    let mut frame = 0;
    encoded
        .references
        .chunk_by(|a, b| a[3] == b[3])
        .filter_map(move |group| {
            let first = phone;
            let mut start = None;
            for &count in &counts[first..first + group.len()] {
                if encoded.nucleus[phone] && start.is_none() {
                    start = Some(frame);
                }
                frame += count;
                phone += 1;
            }
            start
                .filter(|&a| a < frame)
                .map(|a| (group[0][3], a..frame))
        })
}

fn centers(range: Range<usize>, voiced: impl Fn(usize) -> bool) -> Option<[usize; 3]> {
    let n = range.clone().filter(|&i| voiced(i)).count();
    if n == 0 {
        return None;
    }
    let ranks: [_; 3] = std::array::from_fn(|k| ((2 * k + 1) * n / 6).min(n - 1));
    let mut result = [0; 3];
    for (ordinal, frame) in range.filter(|&i| voiced(i)).enumerate() {
        for (k, &rank) in ranks.iter().enumerate() {
            if ordinal == rank {
                result[k] = frame;
            }
        }
    }
    Some(result)
}

fn knot_hz(rime: &[f32], center: usize) -> f32 {
    let mut window = [0.0; 5];
    let mut n = 0;
    for &hz in &rime[center.saturating_sub(2)..(center + 3).min(rime.len())] {
        if hz.is_finite() && hz > 0.0 {
            window[n] = hz;
            n += 1;
        }
    }
    window[..n].sort_unstable_by(f32::total_cmp);
    (window[(n - 1) / 2] + window[n / 2]) * 0.5
}

pub(crate) fn measured(encoded: &Encoded, counts: &[usize], hz: &[f32]) -> Vec<Option<[f32; 3]>> {
    let slots = encoded.references.last().map_or(0, |last| last[3] + 1);
    let mut result = vec![None; slots];
    if counts.len() != encoded.references.len() || counts.iter().sum::<usize>() != hz.len() {
        return result;
    }
    let mut voiced: Vec<_> = hz
        .iter()
        .copied()
        .filter(|&v| v > 0.0 && v.is_finite())
        .collect();
    if voiced.is_empty() {
        return result;
    }
    let middle = voiced.len() / 2;
    let register = *voiced.select_nth_unstable_by(middle, f32::total_cmp).1;
    for (slot, range) in rimes(encoded, counts) {
        let rime = &hz[range];
        result[slot] = centers(0..rime.len(), |i| rime[i].is_finite() && rime[i] > 0.0)
            .map(|times| times.map(|i| 1200.0 * (knot_hz(rime, i) / register).log2()));
    }
    result
}

pub(crate) fn offsets(
    encoded: &Encoded,
    controls: &Tensor,
    edits: &BTreeMap<usize, Knots>,
    voiced: impl Fn(usize) -> bool,
) -> Result<Vec<f32>> {
    if edits.is_empty() {
        return Ok(Vec::new());
    }
    if edits.values().any(|v| !valid(v))
        || controls.cols() != 3
        || controls.rows() != encoded.references.len()
    {
        return Err(invalid("Invalid syllable pitch controls"));
    }
    let counts: Vec<_> = controls
        .values()
        .chunks_exact(3)
        .map(|row| row[2] as usize)
        .collect();
    let frames = counts
        .iter()
        .try_fold(0usize, |frames, &n| frames.checked_add(n))
        .filter(|&n| n <= MAX_ELEMENTS)
        .ok_or_else(|| invalid("Pitch contour exceeds frame limit"))?;
    let mut offsets = vec![0.0; frames];
    for (slot, range) in rimes(encoded, &counts) {
        let Some(knots) = edits.get(&slot) else {
            continue;
        };
        let Some(times) = centers(range.clone(), &voiced) else {
            continue;
        };
        for i in range {
            if times[0] == times[2] {
                offsets[i] = knots.iter().map(|&v| f32::from(v)).sum::<f32>() / 3.0;
                continue;
            }
            let a = usize::from(i >= times[1]);
            let width = times[a + 1] - times[a];
            let t = if width == 0 {
                0.5
            } else {
                i.saturating_sub(times[a]).min(width) as f32 / width as f32
            };
            offsets[i] = f32::from(knots[a]) * (1.0 - t) + f32::from(knots[a + 1]) * t;
        }
    }
    Ok(offsets)
}

pub(crate) fn apply(
    physical: &mut Tensor,
    hz_column: usize,
    offsets: &[f32],
    first_frame: usize,
) -> Result<()> {
    if offsets.is_empty() {
        return Ok(());
    }
    let values = offsets
        .get(first_frame..)
        .and_then(|v| v.get(..physical.rows()))
        .ok_or_else(|| invalid("Pitch contour and acoustic frame counts differ"))?;
    for (i, &cents) in values.iter().enumerate() {
        if cents != 0.0 {
            let hz = &mut physical.row_mut(i)[hz_column];
            if *hz > 0.0 {
                *hz *= (cents / 1200.0).exp2();
            }
        }
    }
    Ok(())
}
