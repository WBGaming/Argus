use crate::hardware::CameraFrame;

/// Schneidet ein quadratisches Patch um (center_x, center_y) aus und normalisiert es
/// exakt wie beim Training: arcsinh((I - median) / (3 * MAD + 1)).
/// Gibt (origin_x, origin_y, normalized_patch) zurück.
pub fn extract_normalized_patch(
    frame: &CameraFrame,
    center_x: f32,
    center_y: f32,
    patch_size: usize,
) -> (usize, usize, Vec<f32>) {
    let half = (patch_size / 2) as isize;
    let max_x0 = frame.width.saturating_sub(patch_size) as isize;
    let max_y0 = frame.height.saturating_sub(patch_size) as isize;

    let x0 = (center_x.round() as isize - half).clamp(0, max_x0) as usize;
    let y0 = (center_y.round() as isize - half).clamp(0, max_y0) as usize;

    let n = patch_size * patch_size;
    let mut raw = Vec::with_capacity(n);
    for dy in 0..patch_size {
        let row_start = (y0 + dy) * frame.width + x0;
        for dx in 0..patch_size {
            raw.push(frame.pixels[row_start + dx] as f32);
        }
    }

    let mut sorted = raw.clone();
    sorted.sort_unstable_by(|a, b| a.total_cmp(b));
    let med = sorted[n / 2];

    let mut abs_dev: Vec<f32> = raw.iter().map(|&v| (v - med).abs()).collect();
    abs_dev.sort_unstable_by(|a, b| a.total_cmp(b));
    let mad = abs_dev[n / 2] * 1.4826;
    let denom = 3.0 * mad + 1.0;

    let norm: Vec<f32> = raw.into_iter().map(|v| ((v - med) / denom).asinh()).collect();
    (x0, y0, norm)
}