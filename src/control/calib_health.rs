//! Erkennt im laufenden Guiding, ob die Kalibrierung noch zur Kamera passt.
//!
//! Wird die Guide-Kamera nach der Kalibrierung gedreht (z. B. beim Filterwechsel aus- und
//! wieder eingebaut), schieben die Korrekturimpulse den Stern schräg statt zurück zur
//! Sollposition. Der Fehler kreist dann um den Lock-Punkt und schaukelt sich auf.
//!
//! Der Monitor schätzt aus einem gleitenden Fenster, wohin die gesendeten Korrekturen den
//! Stern tatsächlich bewegt haben: `Δe(n) = M1 · a(n) + M2 · a(n-1) + c`
//! (`a` = angewandte Korrektur in Bogensekunden, zwei Takte wegen laufender Belichtung,
//! `c` = Drift). Aus `M = M1 + M2` ergeben sich Drehwinkel und Spiegelung. Bei passender
//! Kalibrierung liegt der Winkel nahe 0°.

use std::collections::VecDeque;

/// Bilder pro Schätzfenster.
const WINDOW: usize = 40;
/// Neue Drehwinkel-Schätzung alle so vielen Bilder.
const EVAL_EVERY: usize = 10;
/// Schnellprüfung auf Mitkopplung (Korrektur vergrößert den Fehler): ab so vielen Bildern ...
const FAST_MIN: usize = 15;
/// ... und dann alle so vielen Bilder. Eine Mitkopplung treibt den Stern binnen weniger Bilder
/// aus dem Suchfenster, deshalb wartet diese Prüfung nicht auf das volle Fenster.
const FAST_EVERY: usize = 5;
/// Bestimmtheitsmaß, ab dem eine einzelne Schnellprüfung reicht.
const FAST_MIN_R2: f64 = 0.8;
/// So viele aufeinanderfolgende Schätzungen müssen übereinstimmen.
const CONFIRM: usize = 3;
/// Ab diesem Drehwinkel wird gewarnt.
const ANGLE_LIMIT_DEG: f64 = 35.0;
/// Mindest-RMS der Korrekturen im Fenster, sonst ist die Schätzung reines Rauschen.
const MIN_CORR_RMS_AS: f64 = 0.3;
/// Mindest-Bestimmtheitsmaß, damit eine Schätzung überhaupt zählt.
const MIN_R2: f64 = 0.2;
/// Strengeres Bestimmtheitsmaß für die Drehwinkel-Warnung (filtert seeing- oder windgetriebene
/// Fenster aus). Die Spiegelung braucht das nicht: dort läuft eine Achse weg und `det < 0` ist
/// bei passender Kalibrierung praktisch ausgeschlossen.
const ROT_MIN_R2: f64 = 0.4;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CalibWarning {
    /// Korrekturen wirken um `angle_deg` gedreht (positiv = gegen den Uhrzeigersinn in RA/DEC).
    Rotated { angle_deg: f64 },
    /// Eine Achse wirkt gespiegelt (meist DEC vertauscht).
    Mirrored,
}

#[derive(Debug, Clone, Copy)]
pub struct ResponseEstimate {
    pub angle_deg: f64,
    pub det: f64,
    pub r2: f64,
}

#[derive(Debug, Default)]
pub struct CalibHealthMonitor {
    /// `[err_ra, err_dec, corr_ra, corr_dec]` in Bogensekunden.
    samples: VecDeque<[f64; 4]>,
    since_eval: usize,
    recent: VecDeque<ResponseEstimate>,
    warning: Option<CalibWarning>,
}

impl CalibHealthMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Verwirft die Messhistorie (Guiding-Start, Dither, Sternverlust). Eine bestehende Warnung bleibt.
    pub fn reset(&mut self) {
        self.samples.clear();
        self.recent.clear();
        self.since_eval = 0;
    }

    /// Nach neuer Kalibrierung: Warnung und Historie löschen.
    pub fn clear_warning(&mut self) {
        self.warning = None;
        self.reset();
    }

    pub fn warning(&self) -> Option<CalibWarning> {
        self.warning
    }

    /// Ein Guiding-Schritt: gemessene Ablage und die danach angewandte Korrektur (Vorzeichen wie
    /// die Pulse: positiv bewegt den Stern in positive Ablage-Richtung). Liefert eine Warnung nur
    /// in dem Schritt, in dem sie neu entsteht.
    pub fn push(&mut self, err_ra: f64, err_dec: f64, corr_ra: f64, corr_dec: f64) -> Option<CalibWarning> {
        if ![err_ra, err_dec, corr_ra, corr_dec].iter().all(|v| v.is_finite()) {
            self.reset();
            return None;
        }
        self.samples.push_back([err_ra, err_dec, corr_ra, corr_dec]);
        if self.samples.len() > WINDOW {
            self.samples.pop_front();
        }
        self.since_eval += 1;
        if self.warning.is_some() {
            return None;
        }

        // Schnellprüfung: Spiegelung oder mehr als 100° Drehung heißt, die Korrekturen schieben
        // den Stern weg statt zurück. Bei eindeutigem Fit sofort warnen.
        if self.samples.len() >= FAST_MIN && self.since_eval % FAST_EVERY == 0 {
            let fast = estimate_response(self.samples.make_contiguous())
                .filter(|e| e.r2 >= FAST_MIN_R2 && (e.det < 0.0 || e.angle_deg.abs() > 100.0));
            if let Some(e) = fast {
                let w = if e.det < 0.0 {
                    CalibWarning::Mirrored
                } else {
                    CalibWarning::Rotated { angle_deg: e.angle_deg }
                };
                self.warning = Some(w);
                return self.warning;
            }
        }

        if self.samples.len() < WINDOW || self.since_eval < EVAL_EVERY {
            return None;
        }
        self.since_eval = 0;

        let Some(est) = estimate_response(self.samples.make_contiguous()) else {
            self.recent.clear();
            return None;
        };
        self.recent.push_back(est);
        if self.recent.len() > CONFIRM {
            self.recent.pop_front();
        }
        if self.recent.len() < CONFIRM {
            return None;
        }

        let warning = if self
            .recent
            .iter()
            .all(|e| e.angle_deg.abs() > ANGLE_LIMIT_DEG && e.r2 >= ROT_MIN_R2)
        {
            let (s, c) = self.recent.iter().fold((0.0, 0.0), |(s, c), e| {
                let r = e.angle_deg.to_radians();
                (s + r.sin(), c + r.cos())
            });
            Some(CalibWarning::Rotated { angle_deg: s.atan2(c).to_degrees() })
        } else if self.recent.iter().all(|e| e.det < 0.0) {
            Some(CalibWarning::Mirrored)
        } else {
            None
        };
        self.warning = warning;
        warning
    }
}

/// Schätzt aus einem Fenster `[err_ra, err_dec, corr_ra, corr_dec]` die Wirkung der Korrekturen.
pub fn estimate_response(samples: &[[f64; 4]]) -> Option<ResponseEstimate> {
    let n = samples.len();
    if n < 12 {
        return None;
    }
    let corr_rms = (samples.iter().map(|s| s[2] * s[2] + s[3] * s[3]).sum::<f64>() / n as f64).sqrt();
    if corr_rms < MIN_CORR_RMS_AS {
        return None;
    }

    // Normalgleichungen für 5 Regressoren (a_ra, a_dec, a_ra(n-1), a_dec(n-1), 1) und 2 Ausgänge.
    let mut xtx = [[0.0_f64; 5]; 5];
    let mut xty = [[0.0_f64; 2]; 5];
    let mut rows: Vec<([f64; 5], [f64; 2])> = Vec::with_capacity(n);
    for i in 1..n - 1 {
        let x = [samples[i][2], samples[i][3], samples[i - 1][2], samples[i - 1][3], 1.0];
        let y = [samples[i + 1][0] - samples[i][0], samples[i + 1][1] - samples[i][1]];
        for r in 0..5 {
            for c in 0..5 {
                xtx[r][c] += x[r] * x[c];
            }
            xty[r][0] += x[r] * y[0];
            xty[r][1] += x[r] * y[1];
        }
        rows.push((x, y));
    }
    let coef = solve5(xtx, xty)?;

    let mut ss_res = 0.0;
    let mut ss_tot = 0.0;
    let m = rows.len() as f64;
    let mean = rows.iter().fold([0.0, 0.0], |a, (_, y)| [a[0] + y[0] / m, a[1] + y[1] / m]);
    for (x, y) in &rows {
        for k in 0..2 {
            let pred: f64 = (0..5).map(|r| x[r] * coef[r][k]).sum();
            ss_res += (y[k] - pred).powi(2);
            ss_tot += (y[k] - mean[k]).powi(2);
        }
    }
    let r2 = if ss_tot > 1e-12 { 1.0 - ss_res / ss_tot } else { 0.0 };
    if r2 < MIN_R2 {
        return None;
    }

    // M[Ausgang][Achse]: Summe beider Verzögerungsstufen.
    let m00 = coef[0][0] + coef[2][0];
    let m01 = coef[1][0] + coef[3][0];
    let m10 = coef[0][1] + coef[2][1];
    let m11 = coef[1][1] + coef[3][1];
    Some(ResponseEstimate {
        angle_deg: (m10 - m01).atan2(m00 + m11).to_degrees(),
        det: m00 * m11 - m01 * m10,
        r2,
    })
}

/// Gauß-Elimination mit Pivotsuche für ein 5×5-System mit zwei rechten Seiten.
fn solve5(mut a: [[f64; 5]; 5], mut b: [[f64; 2]; 5]) -> Option<[[f64; 2]; 5]> {
    for col in 0..5 {
        let piv = (col..5).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        if a[piv][col].abs() < 1e-9 {
            return None;
        }
        a.swap(col, piv);
        b.swap(col, piv);
        for row in col + 1..5 {
            let f = a[row][col] / a[col][col];
            for c in col..5 {
                a[row][c] -= f * a[col][c];
            }
            b[row][0] -= f * b[col][0];
            b[row][1] -= f * b[col][1];
        }
    }
    let mut x = [[0.0_f64; 2]; 5];
    for row in (0..5).rev() {
        for k in 0..2 {
            let s: f64 = (row + 1..5).map(|c| a[row][c] * x[c][k]).sum();
            x[row][k] = (b[row][k] - s) / a[row][row];
        }
    }
    Some(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministischer Normalverteilungs-Generator (LCG + Box-Muller).
    struct Rng(u64);
    impl Rng {
        fn uniform(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
        fn normal(&mut self) -> f64 {
            let (u1, u2) = (self.uniform(), self.uniform());
            (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
        }
    }

    /// Simulierter Regelkreis: Messrauschen (Seeing), Drift, P-Regler, Korrektur wirkt zur Hälfte
    /// sofort und zur Hälfte ein Bild später, tatsächliche Wirkung um `theta_deg` gedreht.
    fn run_loop(theta_deg: f64, mirror_dec: bool, noise_as: f64, gain: f64, frames: usize) -> Vec<CalibWarning> {
        let mut rng = Rng(42);
        let (s, c) = theta_deg.to_radians().sin_cos();
        let mut mon = CalibHealthMonitor::new();
        let mut pos = [0.0_f64, 0.0];
        let mut prev = [0.0_f64, 0.0];
        let mut raised = Vec::new();
        for _ in 0..frames {
            pos[0] += 0.15;
            pos[1] += 0.25;
            let meas = [pos[0] + noise_as * rng.normal(), pos[1] + noise_as * rng.normal()];
            let corr = [(-gain * meas[0]).clamp(-9.0, 9.0), (-gain * meas[1]).clamp(-9.0, 9.0)];
            let applied = [0.5 * corr[0] + 0.5 * prev[0], 0.5 * corr[1] + 0.5 * prev[1]];
            let applied = [applied[0], if mirror_dec { -applied[1] } else { applied[1] }];
            pos[0] += c * applied[0] - s * applied[1];
            pos[1] += s * applied[0] + c * applied[1];
            prev = corr;
            if let Some(w) = mon.push(meas[0], meas[1], corr[0], corr[1]) {
                raised.push(w);
            }
        }
        raised
    }

    #[test]
    fn matching_calibration_never_warns() {
        for &(noise, gain) in &[(0.8, 0.6), (2.5, 0.3), (0.3, 0.9), (1.5, 0.8)] {
            assert!(run_loop(0.0, false, noise, gain, 800).is_empty(), "noise {noise} gain {gain}");
            assert!(run_loop(20.0, false, noise, gain, 800).is_empty(), "20° noise {noise} gain {gain}");
        }
    }

    #[test]
    fn rotated_camera_is_detected_with_angle() {
        for &theta in &[60.0, 90.0, -75.0] {
            let w = run_loop(theta, false, 0.8, 0.6, 400);
            match w.as_slice() {
                [CalibWarning::Rotated { angle_deg }] => {
                    assert!((angle_deg - theta).abs() < 20.0, "theta {theta}: estimated {angle_deg}");
                }
                other => panic!("theta {theta}: {other:?}"),
            }
        }
    }

    #[test]
    fn mirrored_dec_is_detected() {
        assert_eq!(run_loop(0.0, true, 0.8, 0.6, 400), vec![CalibWarning::Mirrored]);
    }

    #[test]
    fn reversed_corrections_are_detected_quickly() {
        // 180°: beide Achsen laufen weg. Die Warnung muss kommen, bevor der Stern verloren wäre.
        let mut mon = CalibHealthMonitor::new();
        let mut pos = [0.5_f64, -0.3];
        let mut rng = Rng(7);
        let mut at = None;
        for i in 0..60 {
            let meas = [pos[0] + 0.5 * rng.normal(), pos[1] + 0.5 * rng.normal()];
            let corr = [(-0.6 * meas[0]).clamp(-9.0, 9.0), (-0.6 * meas[1]).clamp(-9.0, 9.0)];
            pos[0] -= corr[0];
            pos[1] -= corr[1];
            if let Some(w) = mon.push(meas[0], meas[1], corr[0], corr[1]) {
                at = Some((i, w));
                break;
            }
        }
        let (i, w) = at.expect("no warning");
        assert!(i < 30, "too late: frame {i}");
        assert!(matches!(w, CalibWarning::Rotated { angle_deg } if angle_deg.abs() > 150.0), "{w:?}");
    }

    #[test]
    fn quiet_loop_without_corrections_gives_no_estimate() {
        let samples: Vec<[f64; 4]> = (0..40).map(|i| [0.1 * (i as f64).sin(), 0.0, 0.0, 0.0]).collect();
        assert!(estimate_response(&samples).is_none());
    }
}
