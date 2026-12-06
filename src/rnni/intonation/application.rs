use crate::{Result, invalid};

pub fn apply_native_contour(
    physical: &mut [f32],
    target: [f32; 3],
    language: &str,
    strength: f32,
    user_cents: Option<&[f32]>,
) -> Result<()> {
    const WIDTH: usize = 72;
    let frames = physical.len() / WIDTH;
    if !physical.len().is_multiple_of(WIDTH)
        || !(0.0..=1.0).contains(&strength)
        || target.iter().any(|v| !v.is_finite())
        || user_cents
            .is_some_and(|values| values.len() != frames || values.iter().any(|v| !v.is_finite()))
    {
        return Err(invalid("Invalid native contour dimensions or controls"));
    }
    let correct = strength > 0.0 && matches!(language, "en" | "zh" | "yue");
    if !correct && user_cents.is_none() {
        return Ok(());
    }
    let voiced: Vec<_> = physical
        .chunks_exact(WIDTH)
        .enumerate()
        .filter_map(|(i, row)| (row[0] > 0.5 && row[1].is_finite() && row[1] > 40.0).then_some(i))
        .collect();
    let n = voiced.len();
    let mut centers = [0.0; 3];
    let mut residual = [0.0; 3];
    if correct && n >= 6 {
        let mut start = 0;
        for part in 0..3 {
            let end = start + n / 3 + usize::from(part < n % 3);
            centers[part] = (start + end - 1) as f64 / 2.0;
            let mut knots: Vec<_> = voiced[start..end]
                .iter()
                .map(|&i| 12.0 * f64::from(physical[i * WIDTH + 1]).log2())
                .collect();
            knots.sort_unstable_by(f64::total_cmp);
            let mid = knots.len() / 2;
            let median = (knots[mid] + knots[(knots.len() - 1) / 2]) * 0.5;
            residual[part] = (f64::from(target[part]) - median).clamp(-6.0, 6.0);
            start = end;
        }
    }
    let mut updates = Vec::with_capacity(n);
    for (ordinal, &frame) in voiced.iter().enumerate() {
        let mut hz = f64::from(physical[frame * WIDTH + 1]);
        if correct && n >= 6 {
            let t = ordinal as f64;
            let left = usize::from(t > centers[1]);
            let phase = ((t - centers[left]) / (centers[left + 1] - centers[left])).clamp(0.0, 1.0);
            let delta = residual[left] + (residual[left + 1] - residual[left]) * phase;
            let taper = (ordinal + 1).min(n - ordinal).min(3) as f64 / 3.0;
            hz *= (f64::from(strength) * taper * delta / 12.0).exp2();
        }
        if let Some(curve) = user_cents {
            hz *= (f64::from(curve[frame]) / 1200.0).exp2();
        }
        let hz = hz as f32;
        if !hz.is_finite() {
            return Err(invalid("Nonfinite native contour output"));
        }
        updates.push(hz);
    }
    for (frame, hz) in voiced.into_iter().zip(updates) {
        physical[frame * WIDTH + 1] = hz;
    }
    Ok(())
}
