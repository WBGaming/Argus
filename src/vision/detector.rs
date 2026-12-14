use crate::hardware::CameraFrame;

#[derive(Debug, Clone, Copy)]
pub struct DetectedStar {
    pub x: f32,
    pub y: f32,
    pub peak: f32,
    pub snr: f32,
    pub elongation: f32,
}

/// Findet die besten runden, ungesättigten Leitstern-Kandidaten im Vollbild
/// mit einem Standard-Sicherheitskragen von 32 px zum Bildrand.
pub fn detect_stars(frame: &CameraFrame, max_stars: usize) -> Vec<DetectedStar> {
    detect_stars_with_margin(frame, max_stars, 32)
}

/// Findet Leitstern-Kandidaten innerhalb eines konfigurierbaren Sicherheitskragens (`margin` px zum Rand).
/// Unterstützt auch schwache Kurzbelichtungs-Sterne (Fallback auf 4.8σ bei < 4 Kandidaten).
pub fn detect_stars_with_margin(
    frame: &CameraFrame,
    max_stars: usize,
    margin: usize,
) -> Vec<DetectedStar> {
    let w = frame.width;
    let h = frame.height;
    let margin = margin.max(16).min(w / 4).min(h / 4);
    if w <= margin * 2 || h <= margin * 2 {
        return Vec::new();
    }

    // 1) Schneller Median + MAD auf 8x8-Subsampling
    let mut sample = Vec::with_capacity((w / 8) * (h / 8));
    for y in (0..h).step_by(8) {
        let row = &frame.pixels[y * w..(y + 1) * w];
        for x in (0..w).step_by(8) {
            sample.push(row[x] as f32);
        }
    }
    if sample.is_empty() {
        return Vec::new();
    }
    sample.sort_unstable_by(|a, b| a.total_cmp(b));
    let med = sample[sample.len() / 2];

    let mut abs_dev: Vec<f32> = sample.iter().map(|&v| (v - med).abs()).collect();
    abs_dev.sort_unstable_by(|a, b| a.total_cmp(b));
    let mad = (abs_dev[abs_dev.len() / 2] * 1.4826).max(1.0);

    let peak_thresh_hi = med + 6.5 * mad;
    let peak_thresh_lo = med + 4.8 * mad;
    let neighbor_thresh = med + 2.0 * mad;
    let sat_limit = (frame.max_adu as f32) * 0.94;

    // 2) Lokale 5x5-Maxima + Hotpixel- & Satellitenstrich-Filter
    // Primär ab 6.5σ; falls Kurzbelichtung (< 4 Sterne), Fallback auf 4.8σ
    let mut candidates: Vec<DetectedStar> = Vec::new();
    let mut faint_candidates: Vec<DetectedStar> = Vec::new();
    for y in margin..(h - margin) {
        for x in margin..(w - margin) {
            let val = frame.pixels[y * w + x] as f32;
            if val < peak_thresh_lo || val >= sat_limit {
                continue;
            }

            let mut is_max = true;
            let mut bright_neighbors = 0u32;

            'nb: for dy in -2isize..=2 {
                let ny = (y as isize + dy) as usize;
                let row = &frame.pixels[ny * w..(ny + 1) * w];
                for dx in -2isize..=2 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = (x as isize + dx) as usize;
                    let nv = row[nx] as f32;
                    if nv > val {
                        is_max = false;
                        break 'nb;
                    }
                    if dx.abs() <= 1 && dy.abs() <= 1 && nv > neighbor_thresh {
                        bright_neighbors += 1;
                    }
                }
            }

            if !is_max || bright_neighbors < 2 {
                continue;
            }

            // 7x7 Schwerpunkt + 2. Zentralmomente für Rundheitsprüfung (wirft Satellitenstriche raus)
            let mut sum_w = 0.0_f32;
            let mut sum_x = 0.0_f32;
            let mut sum_y = 0.0_f32;
            for dy in -3isize..=3 {
                let ny = (y as isize + dy) as usize;
                for dx in -3isize..=3 {
                    let nx = (x as isize + dx) as usize;
                    let wv = (frame.pixels[ny * w + nx] as f32 - med - 2.0 * mad).max(0.0);
                    sum_w += wv;
                    sum_x += wv * (nx as f32);
                    sum_y += wv * (ny as f32);
                }
            }
            if sum_w <= 0.0 {
                continue;
            }
            let cx = sum_x / sum_w;
            let cy = sum_y / sum_w;

            let mut mxx = 0.0_f32;
            let mut myy = 0.0_f32;
            let mut mxy = 0.0_f32;
            for dy in -3isize..=3 {
                let ny = (y as isize + dy) as usize;
                for dx in -3isize..=3 {
                    let nx = (x as isize + dx) as usize;
                    let wv = (frame.pixels[ny * w + nx] as f32 - med - 2.0 * mad).max(0.0);
                    let rx = nx as f32 - cx;
                    let ry = ny as f32 - cy;
                    mxx += wv * rx * rx;
                    myy += wv * ry * ry;
                    mxy += wv * rx * ry;
                }
            }
            mxx /= sum_w;
            myy /= sum_w;
            mxy /= sum_w;

            let trace = mxx + myy;
            let diff = ((mxx - myy).powi(2) + 4.0 * mxy * mxy).sqrt();
            let lam_max = 0.5 * (trace + diff);
            let lam_min = (0.5 * (trace - diff)).max(1e-4);
            let elongation = (lam_max / lam_min).sqrt();

            // Echte Sterne (auch mit Eck-Koma) liegen meist bei 1.0–1.8; Striche bei > 2.4
            if elongation > 2.15 {
                continue;
            }

            let star = DetectedStar {
                x: cx,
                y: cy,
                peak: val,
                snr: (val - med) / mad,
                elongation,
            };
            if val >= peak_thresh_hi {
                candidates.push(star);
            } else {
                faint_candidates.push(star);
            }
        }
    }

    if candidates.len() < max_stars.min(8) {
        candidates.extend(faint_candidates);
    }

    // 3) Nach SNR sortieren & Mindestabstand (24 px) erzwingen
    candidates.sort_unstable_by(|a, b| b.snr.total_cmp(&a.snr));
    let mut selected: Vec<DetectedStar> = Vec::with_capacity(max_stars);
    let min_dist2 = 24.0_f32 * 24.0_f32;

    for cand in candidates {
        if selected.len() >= max_stars {
            break;
        }
        let too_close = selected
            .iter()
            .any(|s| (s.x - cand.x).powi(2) + (s.y - cand.y).powi(2) < min_dist2);
        if !too_close {
            selected.push(cand);
        }
    }

    selected
}