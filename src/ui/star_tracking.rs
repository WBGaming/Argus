//! Stern-Vermessung, Kandidaten-Scan, Kometen-/Objekt-Tracking und N.I.N.A.-Settling-Zustand.

use crate::hardware::CameraFrame;
use crate::hardware::nina_bridge::SettleParams;
use std::collections::VecDeque;
use std::time::Instant;

pub(super) struct SettlingState {
    pub(super) params: SettleParams,
    pub(super) started_at: Instant,
    pub(super) in_range_since: Option<Instant>,
    pub(super) total_frames: u32,
    pub(super) dropped_frames: u32,
    pub(super) last_dist_px: f64,
}

#[derive(Debug, Clone)]
pub(super) struct LocalStarMetrics {
    pub(super) cx: f32,
    pub(super) cy: f32,
    pub(super) peak_adu: f32,
    pub(super) sat_ratio: f32,
    pub(super) bg_adu: f32,
    pub(super) bg_noise: f32,
    pub(super) snr: f32,
    pub(super) fwhm_px: f32,
    /// Fluss über dem Hintergrund im 11×11-Kern (ADU), wie PHD2s "Star Mass"
    pub(super) mass: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StarVerdict {
    Recommended,
    Marginal,
    NotRecommended,
}

#[derive(Debug, Clone)]
pub(super) struct StarCandidateScan {
    pub(super) cx: f32,
    pub(super) cy: f32,
    pub(super) target_frames: usize,
    pub(super) samples: Vec<LocalStarMetrics>,
    pub(super) done: bool,
    pub(super) verdict: StarVerdict,
    pub(super) reason: String,
    pub(super) mean_snr: f32,
    pub(super) mean_fwhm_px: f32,
    pub(super) jitter_px: f32,
    pub(super) max_sat: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CometPhase {
    Measuring,
    VectorLocked,
}

#[derive(Debug, Clone)]
pub(super) struct CometVectorTracker {
    pub(super) phase: CometPhase,
    /// Aktuelle Position des Kometen auf dem Sensor (während der Messphase nachgeführt)
    pub(super) pos_x: f32,
    pub(super) pos_y: f32,
    pub(super) started_at: Instant,
    pub(super) measure_duration_s: f64,
    /// Falls beim Messen kein Guiding aktiv ist: Referenz-Anker umliegender Sterne für Mesh-Subtraktion
    pub(super) bg_anchors: Vec<(f32, f32)>,
    /// Samples: (t_s, x_rel_to_mesh_px, y_rel_to_mesh_px)
    pub(super) samples: Vec<(f64, f64, f64)>,
    /// Gefitteter konstanter Geschwindigkeitsvektor im Sensor-System (px/s)
    pub(super) vx_px_s: f64,
    pub(super) vy_px_s: f64,
    /// Gefitteter konstanter Geschwindigkeitsvektor in Montierungs-Koordinaten ("/min)
    pub(super) ra_as_min: f64,
    pub(super) dec_as_min: f64,
    /// Lineare Regressions-Güte R² (0.0 .. 1.0)
    pub(super) r2: f64,
}

/// Proaktiver Hintergrund-Objekt-Track für die automatische Erkennung von einfliegenden Kometen / Asteroiden (`△`).
#[derive(Debug, Clone)]
pub(super) struct SkyObjectTrack {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) last_seen: Instant,
    pub(super) missed_frames: u8,
    /// (t_s_since_master, x_rel_to_mesh, y_rel_to_mesh)
    pub(super) samples: VecDeque<(f64, f64, f64)>,
    pub(super) vx_px_s: f64,
    pub(super) vy_px_s: f64,
    pub(super) r2: f64,
    pub(super) confirmed_drifter: bool,
    pub(super) announced: bool,
}

/// Lineare Regression auf 2D-Zeitreihe `(t_s, x, y)` -> `(vx, vy, r2_combined)`.
pub(super) fn fit_linear_velocity_2d(samples: &[(f64, f64, f64)]) -> Option<(f64, f64, f64)> {
    if samples.len() < 4 {
        return None;
    }
    let n = samples.len() as f64;
    let mt = samples.iter().map(|s| s.0).sum::<f64>() / n;
    let mx = samples.iter().map(|s| s.1).sum::<f64>() / n;
    let my = samples.iter().map(|s| s.2).sum::<f64>() / n;
    let mut var_t = 0.0;
    let mut cov_tx = 0.0;
    let mut cov_ty = 0.0;
    for &(t, x, y) in samples {
        let dt = t - mt;
        var_t += dt * dt;
        cov_tx += dt * (x - mx);
        cov_ty += dt * (y - my);
    }
    if var_t < 1e-3 {
        return None;
    }
    let vx = cov_tx / var_t;
    let vy = cov_ty / var_t;

    let mut ss_tot = 0.0;
    let mut ss_res = 0.0;
    for &(t, x, y) in samples {
        let dt = t - mt;
        let px = mx + vx * dt;
        let py = my + vy * dt;
        ss_tot += (x - mx).powi(2) + (y - my).powi(2);
        ss_res += (x - px).powi(2) + (y - py).powi(2);
    }
    let r2 = if ss_tot > 1e-6 {
        (1.0 - ss_res / ss_tot).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some((vx, vy, r2))
}

/// Vermisst einen einzelnen Stern (oder eine beliebige Klick-Position) direkt im Live-Frame.
/// Sucht im ±7px-Fenster das lokale Maximum, berechnet Hintergrund/MAD, SNR, Schwerpunkt & FWHM.
pub(super) fn measure_local_star(frame: &CameraFrame, hint_x: f32, hint_y: f32) -> LocalStarMetrics {
    let w = frame.width as isize;
    let h = frame.height as isize;
    let hx = hint_x.round() as isize;
    let hy = hint_y.round() as isize;

    // 1) Lokales Maximum im ±7px Suchradius finden (fängt kleine Sterne punktgenau ein)
    let mut best_x = hx.clamp(1, (w - 2).max(1));
    let mut best_y = hy.clamp(1, (h - 2).max(1));
    let mut best_v = 0.0_f32;
    for dy in -7..=7 {
        let yy = hy + dy;
        if yy < 2 || yy >= h - 2 {
            continue;
        }
        let row = (yy as usize) * frame.width;
        for dx in -7..=7 {
            let xx = hx + dx;
            if xx < 2 || xx >= w - 2 {
                continue;
            }
            let v = frame.pixels[row + xx as usize] as f32;
            if v > best_v {
                best_v = v;
                best_x = xx;
                best_y = yy;
            }
        }
    }

    // 2) Hintergrund-Median & MAD-Rauschen im Ring r = 8..13 px
    let mut ring = Vec::with_capacity(256);
    for dy in -13..=13isize {
        let yy = best_y + dy;
        if yy < 0 || yy >= h {
            continue;
        }
        let row = (yy as usize) * frame.width;
        for dx in -13..=13isize {
            let r2 = dx * dx + dy * dy;
            if !(64..=169).contains(&r2) {
                continue;
            }
            let xx = best_x + dx;
            if xx < 0 || xx >= w {
                continue;
            }
            ring.push(frame.pixels[row + xx as usize] as f32);
        }
    }
    let (bg_adu, bg_noise) = if ring.is_empty() {
        (0.0, 5.0)
    } else {
        ring.sort_unstable_by(|a, b| a.total_cmp(b));
        let med = ring[ring.len() / 2];
        let mut dev: Vec<f32> = ring.iter().map(|&v| (v - med).abs()).collect();
        dev.sort_unstable_by(|a, b| a.total_cmp(b));
        let mad = (dev[dev.len() / 2] * 1.4826).max(1.5);
        (med, mad)
    };

    // 3) Fluss-gewichteter Schwerpunkt & 2. Moment (FWHM) im 5px-Kern
    let mut sum_w = 0.0_f64;
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    for dy in -5..=5isize {
        let yy = best_y + dy;
        if yy < 0 || yy >= h {
            continue;
        }
        let row = (yy as usize) * frame.width;
        for dx in -5..=5isize {
            let xx = best_x + dx;
            if xx < 0 || xx >= w {
                continue;
            }
            let flx = (frame.pixels[row + xx as usize] as f32 - bg_adu - 1.5 * bg_noise).max(0.0) as f64;
            sum_w += flx;
            sum_x += flx * (xx as f64);
            sum_y += flx * (yy as f64);
        }
    }
    let (cx, cy) = if sum_w > 1.0 {
        ((sum_x / sum_w) as f32, (sum_y / sum_w) as f32)
    } else {
        (best_x as f32, best_y as f32)
    };

    let mut m_rr = 0.0_f64;
    if sum_w > 1.0 {
        for dy in -5..=5isize {
            let yy = best_y + dy;
            if yy < 0 || yy >= h {
                continue;
            }
            let row = (yy as usize) * frame.width;
            for dx in -5..=5isize {
                let xx = best_x + dx;
                if xx < 0 || xx >= w {
                    continue;
                }
                let flx = (frame.pixels[row + xx as usize] as f32 - bg_adu - 1.5 * bg_noise).max(0.0) as f64;
                if flx > 0.0 {
                    let rx = xx as f64 - cx as f64;
                    let ry = yy as f64 - cy as f64;
                    m_rr += flx * (rx * rx + ry * ry);
                }
            }
        }
    }
    let sigma_px = if sum_w > 1.0 {
        ((m_rr / (2.0 * sum_w)).max(0.04)).sqrt() as f32
    } else {
        0.5
    };
    let fwhm_px = (2.355 * sigma_px).clamp(0.5, 25.0);
    let snr = ((best_v - bg_adu).max(0.0)) / bg_noise.max(1.0);
    let sat_ratio = (best_v / frame.max_adu.max(1) as f32).clamp(0.0, 1.0);

    LocalStarMetrics {
        mass: sum_w as f32,
        cx,
        cy,
        peak_adu: best_v,
        sat_ratio,
        bg_adu,
        bg_noise,
        snr,
        fwhm_px,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comet_linear_velocity_regression_recovers_exact_vector() {
        // Komet bewegt sich exakt mit (+0.25 px/s, -0.10 px/s) gegen das starre Sternen-Mesh
        let samples: Vec<(f64, f64, f64)> = (0..20)
            .map(|i| {
                let t = i as f64;
                (t, 400.0 + 0.25 * t, 300.0 - 0.10 * t)
            })
            .collect();
        let (vx, vy, r2) = fit_linear_velocity_2d(&samples).unwrap();
        assert!((vx - 0.25).abs() < 1e-9);
        assert!((vy - (-0.10)).abs() < 1e-9);
        assert!(r2 > 0.9999);
    }
}

/// Lock-Shift über die PHD2-API (N.I.N.A. Kometen-Guiding): Die Lock-Position wandert mit
/// konstanter Rate. `sensor_axes`: Rate in Sensor-X/Y statt RA/Dec, `pixels`: px/h statt "/h.
#[derive(Debug, Clone, Copy, Default)]
pub(in crate::ui) struct ApiLockShift {
    pub enabled: bool,
    pub rate_x: f64,
    pub rate_y: f64,
    pub pixels: bool,
    pub sensor_axes: bool,
}
