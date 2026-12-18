//! Guiding Assistant (wie in PHD2): misst bei abgeschalteter Pulsausgabe die freie Sternbewegung
//! auf den Montierungsachsen und leitet daraus Empfehlungen ab.
//!
//! - Hochfrequente Streuung pro Bild aus den Differenzen aufeinanderfolgender Messungen (/√2):
//!   unabhängig von Drift und Periodenfehler, also das, was der Regler nicht korrigieren soll.
//! - DEC-Drift aus einer Geraden durch die DEC-Ablage, daraus der Polfehler (PHD2-Formel).
//! - RA: Spitze-Spitze und größte Driftrate über 60-s-Fenster (Periodenfehler-Steilheit).
//! - Allan-Abweichung über Blockmittel: die Mittelungszeit mit der kleinsten Streuung ist die
//!   Belichtungszeit, bei der Seeing ausgemittelt ist, bevor Drift und Periodenfehler dominieren.

use crate::control::kalman::{DecGuideMode, recommended_dec_mode_for};

/// Mindestdauer für eine belastbare Auswertung (s).
pub const MIN_DURATION_S: f64 = 60.0;
/// Danach beendet die App die Messung selbst (s).
pub const MAX_DURATION_S: f64 = 600.0;
/// Fenster für die größte RA-Driftrate (s).
const RA_RATE_WINDOW_S: f64 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Sample {
    t_s: f64,
    ra: f64,
    dec: f64,
}

#[derive(Debug, Clone, Default)]
pub struct GuidingAssistant {
    samples: Vec<Sample>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AssistantReport {
    pub duration_s: f64,
    pub frames: usize,
    /// Streuung einer Einzelmessung ("), Seeing + Messrauschen
    pub ra_hf_rms: f64,
    pub dec_hf_rms: f64,
    /// RA Spitze-Spitze über die ganze Messung (")
    pub ra_peak_to_peak: f64,
    /// Größte RA-Driftrate über ein 60-s-Fenster ("/min), 0 bei kürzerer Messung
    pub ra_max_drift_as_min: f64,
    /// DEC-Drift ("/min), positiv = nach Norden
    pub dec_drift_as_min: f64,
    /// Polfehler (Bogenminuten), `None` ohne Deklination
    pub pa_error_arcmin: Option<f64>,
    /// Mittelungszeit mit der kleinsten Allan-Abweichung (s)
    pub best_averaging_s: f64,
    pub rec_min_move_as: f64,
    pub rec_dec_mode: DecGuideMode,
}

impl GuidingAssistant {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, t_s: f64, ra: f64, dec: f64) {
        if t_s.is_finite() && ra.is_finite() && dec.is_finite() {
            self.samples.push(Sample { t_s, ra, dec });
        }
    }

    pub fn frames(&self) -> usize {
        self.samples.len()
    }

    pub fn duration_s(&self) -> f64 {
        match (self.samples.first(), self.samples.last()) {
            (Some(a), Some(b)) => b.t_s - a.t_s,
            _ => 0.0,
        }
    }

    /// `dec_deg`: Deklination des Ziels für den Polfehler (cos(Dec)), `None` ohne Montierungsdaten.
    pub fn report(&self, dec_deg: Option<f64>) -> Option<AssistantReport> {
        let n = self.samples.len();
        if n < 10 {
            return None;
        }
        let duration_s = self.duration_s();
        if duration_s <= 0.0 {
            return None;
        }

        let hf = |f: fn(&Sample) -> f64| {
            let d: Vec<f64> = self.samples.windows(2).map(|w| f(&w[1]) - f(&w[0])).collect();
            let ms = d.iter().map(|x| x * x).sum::<f64>() / d.len() as f64;
            (ms / 2.0).sqrt()
        };
        let ra_hf_rms = hf(|s| s.ra);
        let dec_hf_rms = hf(|s| s.dec);

        let (ra_min, ra_max) = self
            .samples
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), s| (lo.min(s.ra), hi.max(s.ra)));

        let dec_drift_as_min = slope(&self.samples, |s| s.dec) * 60.0;
        let pa_error_arcmin = dec_deg.map(|d| {
            let c = d.to_radians().cos().abs().max(0.1);
            3.8197 * dec_drift_as_min.abs() / c
        });

        // Größte RA-Driftrate über gleitende 60-s-Fenster (Schritt: ein Bild)
        let mut ra_max_drift_as_min: f64 = 0.0;
        if duration_s >= RA_RATE_WINDOW_S {
            let mut j = 0;
            for i in 0..n {
                while j < n && self.samples[j].t_s - self.samples[i].t_s < RA_RATE_WINDOW_S {
                    j += 1;
                }
                if j >= n {
                    break;
                }
                let r = slope(&self.samples[i..=j], |s| s.ra) * 60.0;
                ra_max_drift_as_min = ra_max_drift_as_min.max(r.abs());
            }
        }

        let dt = duration_s / (n - 1) as f64;
        let best_averaging_s = best_averaging_time(&self.samples) as f64 * dt;

        // Totzone knapp über der Seeing-Streuung der lauteren Achse (wie der Assistent beim
        // Kalibrieren: etwa die halbe Streuung der Ablage, hier pro Bild gemessen)
        let rec_min_move_as = (0.65 * ra_hf_rms.max(dec_hf_rms)).clamp(0.05, 0.5);

        Some(AssistantReport {
            duration_s,
            frames: n,
            ra_hf_rms,
            dec_hf_rms,
            ra_peak_to_peak: ra_max - ra_min,
            ra_max_drift_as_min,
            dec_drift_as_min,
            pa_error_arcmin,
            best_averaging_s,
            rec_min_move_as,
            rec_dec_mode: recommended_dec_mode_for(dec_drift_as_min),
        })
    }
}

/// Steigung (Einheit pro Sekunde) einer Ausgleichsgeraden.
fn slope(samples: &[Sample], f: fn(&Sample) -> f64) -> f64 {
    let n = samples.len() as f64;
    if n < 2.0 {
        return 0.0;
    }
    let mt = samples.iter().map(|s| s.t_s).sum::<f64>() / n;
    let my = samples.iter().map(f).sum::<f64>() / n;
    let (mut sxy, mut sxx) = (0.0, 0.0);
    for s in samples {
        let dt = s.t_s - mt;
        sxy += dt * (f(s) - my);
        sxx += dt * dt;
    }
    if sxx > 0.0 { sxy / sxx } else { 0.0 }
}

/// Blockgröße (Bilder) mit der kleinsten Allan-Abweichung über beide Achsen. Geprüft werden
/// Blockgrößen, für die mindestens 8 Blöcke vorliegen.
fn best_averaging_time(samples: &[Sample]) -> usize {
    let n = samples.len();
    let mut best = (1usize, f64::INFINITY);
    let mut m = 1usize;
    while n / m >= 8 {
        let blocks = n / m;
        let mean = |k: usize, f: fn(&Sample) -> f64| {
            samples[k * m..(k + 1) * m].iter().map(f).sum::<f64>() / m as f64
        };
        let mut avar = 0.0;
        for k in 0..blocks - 1 {
            let dr = mean(k + 1, |s| s.ra) - mean(k, |s| s.ra);
            let dd = mean(k + 1, |s| s.dec) - mean(k, |s| s.dec);
            avar += dr * dr + dd * dd;
        }
        avar /= 2.0 * (blocks - 1) as f64;
        if avar < best.1 {
            best = (m, avar);
        }
        m *= 2;
    }
    best.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::dec_gate::tests::Noise;

    /// Freie Montierung: Seeing `seeing`", DEC-Drift `drift` "/min, RA-Periodenfehler (Amplitude,
    /// Periode), Belichtung `dt`.
    fn run(seeing: f64, drift: f64, pe: (f64, f64), dt: f64, secs: f64) -> GuidingAssistant {
        let mut ga = GuidingAssistant::new();
        let mut noise = Noise::new(42);
        let mut t = 0.0;
        while t <= secs {
            let ra = pe.0 * (std::f64::consts::TAU * t / pe.1).sin() + seeing * noise.gauss();
            let dec = drift / 60.0 * t + seeing * noise.gauss();
            ga.push(t, ra, dec);
            t += dt;
        }
        ga
    }

    #[test]
    fn needs_enough_samples() {
        let mut ga = GuidingAssistant::new();
        for i in 0..5 {
            ga.push(i as f64, 0.0, 0.0);
        }
        assert!(ga.report(None).is_none());
    }

    #[test]
    fn measures_seeing_independent_of_drift_and_pe() {
        let r = run(0.4, 1.2, (8.0, 480.0), 2.0, 180.0).report(Some(0.0)).unwrap();
        assert!((r.ra_hf_rms - 0.4).abs() < 0.08, "ra hf {}", r.ra_hf_rms);
        assert!((r.dec_hf_rms - 0.4).abs() < 0.08, "dec hf {}", r.dec_hf_rms);
        assert!((r.dec_drift_as_min - 1.2).abs() < 0.15, "drift {}", r.dec_drift_as_min);
        assert_eq!(r.rec_dec_mode, DecGuideMode::SouthOnly);
        // 1.2 "/min am Äquator -> 4.6' Polfehler
        assert!((r.pa_error_arcmin.unwrap() - 4.58).abs() < 0.6);
        // PE 8" Amplitude, 480 s, davon 180 s gemessen (0..135°): Spitze-Spitze ~8",
        // steilste Stelle 2π·8/480 "/s = 6.3 "/min
        assert!(r.ra_peak_to_peak > 7.0 && r.ra_peak_to_peak < 11.0, "pp {}", r.ra_peak_to_peak);
        assert!(r.ra_max_drift_as_min > 4.0 && r.ra_max_drift_as_min < 7.0, "ra rate {}", r.ra_max_drift_as_min);
        assert!((r.rec_min_move_as - 0.26).abs() < 0.06);
    }

    #[test]
    fn calm_mount_recommends_both_directions_and_longer_averaging() {
        // Nur Seeing: Mitteln hilft immer -> große Mittelungszeit
        let calm = run(0.5, 0.0, (0.0, 480.0), 1.0, 240.0).report(None).unwrap();
        assert_eq!(calm.rec_dec_mode, DecGuideMode::Both);
        assert!(calm.pa_error_arcmin.is_none());
        assert!(calm.best_averaging_s >= 8.0, "calm {}", calm.best_averaging_s);
        // Schneller Periodenfehler: Mitteln über lange Zeit schadet -> kurze Mittelungszeit
        let fast_pe = run(0.3, 0.0, (3.0, 40.0), 1.0, 240.0).report(None).unwrap();
        assert!(fast_pe.best_averaging_s < calm.best_averaging_s, "pe {}", fast_pe.best_averaging_s);
    }
}
