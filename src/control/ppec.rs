use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::f64::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

/// 4 Harmonische: [fast_1, fast_2, slow_1, slow_2]
const K: usize = 4;
/// 120 Phasen-Bins für die nicht-sinusförmige Zahnlücken-Tabelle (bei 480s = 4s pro Bin)
const EMP_BINS: usize = 120;

/// Verhalten der periodischen Fehlerkorrektur direkt nach einem Montierungs-Schwenk (GoTo / Flip).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostSlewPeMode {
    /// Montierung läuft kurz frei auf Sidereal Rate, Argus kartiert die Bewegung auf die bekannte
    /// Montierungs-Signatur (Phase-Re-Lock) und startet danach volles Guiding + PPEC.
    RelockSidereal,
    /// Sofort guiden (PPEC zunächst 0% Feedforward); Phase rastet im Hintergrund aus den
    /// rekonstruierten Open-Loop-Daten ein und blendet PPEC danach sanft hoch.
    GuideImmediately,
}

impl Default for PostSlewPeMode {
    fn default() -> Self {
        Self::RelockSidereal
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelockPhase {
    Inactive,
    Relocking,
    Locked,
}

#[derive(Debug, Clone)]
pub struct RelockStatus {
    pub phase: RelockPhase,
    pub elapsed_s: f64,
    pub max_s: f64,
    pub confidence: f32,
    pub best_shift_s: f64,
    pub status_text: String,
}

/// Gespeicherte Montierungs-Kurvenform (unabhängig von der aktuellen Phasenlage).
#[derive(Debug, Clone, Default)]
struct MountPeSignature {
    fast_period_s: f64,
    fast_enabled: bool,
    slow_period_s: f64,
    slow_enabled: bool,
    slow_a: [f64; 2],
    slow_b: [f64; 2],
    empirical_table: Vec<f64>,
    valid: bool,
    /// |cos(Dec)| beim Einlernen der Kurve (None = unbekannt, z. B. ohne Montierungsverbindung)
    cos_dec: Option<f64>,
}

impl MountPeSignature {
    fn eval_slow(&self, t_s: f64) -> f64 {
        if !self.slow_enabled || self.slow_period_s < 60.0 {
            return 0.0;
        }
        let w = TAU / self.slow_period_s;
        let mut s = self.slow_a[0] * (w * t_s).sin()
            + self.slow_b[0] * (w * t_s).cos()
            + self.slow_a[1] * (2.0 * w * t_s).sin()
            + self.slow_b[1] * (2.0 * w * t_s).cos();
        if self.empirical_table.len() == EMP_BINS {
            let pos = (t_s.rem_euclid(self.slow_period_s) / self.slow_period_s) * EMP_BINS as f64;
            let i0 = (pos.floor() as usize) % EMP_BINS;
            let i1 = (i0 + 1) % EMP_BINS;
            let frac = pos - pos.floor();
            s += self.empirical_table[i0] * (1.0 - frac) + self.empirical_table[i1] * frac;
        }
        s
    }

    fn slow_amplitude(&self) -> f64 {
        if self.slow_enabled {
            self.slow_a[0].hypot(self.slow_b[0])
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountProfile {
    pub name: String,
    pub fast_period_s: f64,
    pub fast_enabled: bool,
    pub fast_amp_arcsec: f64,
    pub slow_period_s: f64,
    pub slow_enabled: bool,
    pub slow_amp_arcsec: f64,
    pub guide_rate_arcsec_s: f64,
    /// DEC-Guide-Rate ("/s), 0 = wie RA (ältere Profile)
    #[serde(default)]
    pub guide_rate_dec_arcsec_s: f64,
    pub dec_backlash_ms: f64,
    pub camera_angle_deg: f64,
    #[serde(default)]
    pub empirical_table: Vec<f64>,
    #[serde(default)]
    pub hot_pixels: Vec<(usize, usize)>,
    #[serde(default)]
    pub slow_sig_a: [f64; 2],
    #[serde(default)]
    pub slow_sig_b: [f64; 2],
    /// Kennung der Montierung (Treiberart + Gerätename) für automatisch verwaltete Profile,
    /// leer bei von Hand gespeicherten Profilen
    #[serde(default)]
    pub mount_key: String,
}

impl MountProfile {
    fn safe_filename(name: &str) -> String {
        let cleaned: String = name
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if cleaned.is_empty() {
            "default_mount".into()
        } else {
            cleaned
        }
    }

    pub fn save(&self, dir: &str) -> Result<String> {
        fs::create_dir_all(dir).with_context(|| format!("Konnte Ordner '{dir}' nicht anlegen"))?;
        let fname = format!("{}.json", Self::safe_filename(&self.name));
        let path = Path::new(dir).join(&fname);
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json).with_context(|| format!("Schreibfehler: {}", path.display()))?;
        Ok(path.display().to_string())
    }

    pub fn load(dir: &str, name: &str) -> Result<Self> {
        let fname = format!("{}.json", Self::safe_filename(name));
        let path = Path::new(dir).join(&fname);
        let txt = fs::read_to_string(&path)
            .with_context(|| format!("Profil nicht gefunden: {}", path.display()))?;
        let prof: Self = serde_json::from_str(&txt)?;
        Ok(prof)
    }

    pub fn list_names(dir: &str) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p: PathBuf = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("json") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        out.push(stem.to_string());
                    }
                }
            }
        }
        out.sort();
        out
    }

    /// Profilname des automatisch verwalteten Profils einer Montierung.
    pub fn auto_name(mount_key: &str) -> String {
        format!("auto_{}", mount_key.trim())
    }

    /// Automatisch verwaltetes Profil dieser Montierung, falls vorhanden. Der gespeicherte
    /// Schlüssel muss genau passen (zwei Namen können denselben Dateinamen ergeben).
    pub fn load_auto(dir: &str, mount_key: &str) -> Option<Self> {
        let prof = Self::load(dir, &Self::auto_name(mount_key)).ok()?;
        (prof.mount_key == mount_key).then_some(prof)
    }

    /// Enthält eine gelernte PE-Kurve (sonst nur Mechanik-Werte wie das DEC-Spiel).
    pub fn has_pe_curve(&self) -> bool {
        let slow_amp = self.slow_sig_a[0].hypot(self.slow_sig_b[0]);
        (self.slow_enabled && (slow_amp >= 0.25 || self.empirical_table.len() == EMP_BINS))
            || (self.fast_enabled && self.fast_amp_arcsec >= 0.12)
    }

    /// Entfernt die PE-Kurve (nur Mechanik-Werte bleiben), `has_pe_curve()` ist danach false.
    pub fn clear_pe_curve(&mut self) {
        self.fast_amp_arcsec = 0.0;
        self.slow_amp_arcsec = 0.0;
        self.empirical_table.clear();
        self.slow_sig_a = [0.0; 2];
        self.slow_sig_b = [0.0; 2];
    }

    /// Übernimmt die PE-Kurve aus `other` (Perioden, Signatur, Tabelle).
    pub fn copy_pe_from(&mut self, other: &MountProfile) {
        self.fast_period_s = other.fast_period_s;
        self.fast_enabled = other.fast_enabled;
        self.fast_amp_arcsec = other.fast_amp_arcsec;
        self.slow_period_s = other.slow_period_s;
        self.slow_enabled = other.slow_enabled;
        self.slow_amp_arcsec = other.slow_amp_arcsec;
        self.empirical_table = other.empirical_table.clone();
        self.slow_sig_a = other.slow_sig_a;
        self.slow_sig_b = other.slow_sig_b;
    }
}

#[derive(Debug, Clone)]
struct RefinedModel {
    fast_period_s: f64,
    fast_valid: bool,
    fast_snr: f64,
    fast_a: [f64; 2],
    fast_b: [f64; 2],

    slow_period_s: f64,
    slow_period_refined: bool,
    slow_fitted: bool,
    slow_snr: f64,
    slow_a: [f64; 2],
    slow_b: [f64; 2],

    empirical_table: Option<Vec<f64>>,
    span_minutes: f64,
}

fn median_f64(vals: &mut [f64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let m = vals.len() / 2;
    if vals.len() % 2 == 1 {
        vals[m]
    } else {
        0.5 * (vals[m - 1] + vals[m])
    }
}

pub struct AdaptivePpec {
    pub fast_period_s: f64,
    pub slow_period_s: f64,
    pub fast_enabled: bool,
    pub slow_enabled: bool,
    pub empirical_enabled: bool,
    pub bg_calibrator_enabled: bool,
    pub bg_window_minutes: f64,
    pub predictive_weight: f64,

    // sin/cos Amplituden pro Harmonischer (in Bogensekunden)
    a: [f64; K],
    b: [f64; K],
    // Phasen-gefalteter nicht-sinusförmiger Restfehler (120 Bins)
    empirical_table: Vec<f64>,

    prev_t_s: Option<f64>,
    prev_res_ra: Option<f64>,
    samples: usize,

    // 0.5s-Buckets der rekonstruierten Open-Loop-RA-Kurve (bis 60 Min.)
    open_loop_pos: f64,
    buckets: VecDeque<(u64, f64, u32)>,
    last_refine_t_s: f64,
    refinement_count: usize,
    last_fast_snr: f64,
    last_slow_snr: f64,

    bg_running: Arc<AtomicBool>,
    /// Ergebnis der Hintergrund-Analyse, markiert mit der Epoche, in der sie gestartet wurde
    bg_result: Arc<Mutex<Option<(u64, RefinedModel)>>>,
    /// Wird bei jedem Phasenbruch (Schwenk, Reset, Profil-Import) erhöht; ältere Analysen werden verworfen
    bg_epoch: u64,
    /// Aktuelle Deklination der Montierung (für die erwartete cos(Dec)-Skala beim Re-Lock)
    cur_dec_deg: Option<f64>,
    /// |cos(Dec)|, bei der die aktuellen Koeffizienten gelernt wurden (bleibt beim Schwenk stehen)
    model_cos_dec: Option<f64>,

    // Gespeicherte Montierungs-Signatur & Post-Slew Phase-Re-Lock
    signature: MountPeSignature,
    relock_phase: RelockPhase,
    relock_start_t_s: f64,
    relock_max_s: f64,
    relock_samples: Vec<(f64, f64)>,
    relock_confidence: f32,
    relock_best_shift_s: f64,
    relock_best_scale: f64,
    relock_prev_shift_s: Option<f64>,
    relock_stable_hits: usize,
    relock_last_eval_t_s: f64,
    relock_status_text: String,
    relock_ramp_frames: usize,
}

impl AdaptivePpec {
    pub fn new(fast_period_s: f64, slow_period_s: f64) -> Self {
        Self {
            fast_period_s: fast_period_s.clamp(3.0, 60.0),
            slow_period_s: slow_period_s.clamp(60.0, 1200.0),
            fast_enabled: true,
            slow_enabled: true,
            empirical_enabled: true,
            bg_calibrator_enabled: true,
            bg_window_minutes: 45.0,
            predictive_weight: 0.70,
            a: [0.0; K],
            b: [0.0; K],
            empirical_table: Vec::new(),
            prev_t_s: None,
            prev_res_ra: None,
            samples: 0,
            open_loop_pos: 0.0,
            buckets: VecDeque::with_capacity(7200),
            last_refine_t_s: 0.0,
            refinement_count: 0,
            last_fast_snr: 0.0,
            last_slow_snr: 0.0,
            bg_running: Arc::new(AtomicBool::new(false)),
            bg_result: Arc::new(Mutex::new(None)),
            bg_epoch: 0,
            cur_dec_deg: None,
            model_cos_dec: None,
            signature: MountPeSignature::default(),
            relock_phase: RelockPhase::Inactive,
            relock_start_t_s: 0.0,
            relock_max_s: 45.0,
            relock_samples: Vec::with_capacity(256),
            relock_confidence: 0.0,
            relock_best_shift_s: 0.0,
            relock_best_scale: 1.0,
            relock_prev_shift_s: None,
            relock_stable_hits: 0,
            relock_last_eval_t_s: 0.0,
            relock_status_text: String::new(),
            relock_ramp_frames: 25,
        }
    }

    pub fn set_periods(&mut self, fast_period_s: f64, slow_period_s: f64) {
        self.fast_period_s = fast_period_s.clamp(3.0, 60.0);
        self.slow_period_s = slow_period_s.clamp(60.0, 1200.0);
        self.reset();
    }

    pub fn reset(&mut self) {
        self.a = [0.0; K];
        self.b = [0.0; K];
        self.empirical_table.clear();
        self.prev_t_s = None;
        self.prev_res_ra = None;
        self.samples = 0;
        self.open_loop_pos = 0.0;
        self.buckets.clear();
        self.last_refine_t_s = 0.0;
        self.refinement_count = 0;
        self.last_fast_snr = 0.0;
        self.last_slow_snr = 0.0;
        self.invalidate_background_results();
        self.model_cos_dec = None;
        self.signature = MountPeSignature::default();
        self.relock_phase = RelockPhase::Inactive;
        self.relock_samples.clear();
        self.relock_confidence = 0.0;
        self.relock_best_shift_s = 0.0;
        self.relock_best_scale = 1.0;
        self.relock_prev_shift_s = None;
        self.relock_stable_hits = 0;
        self.relock_status_text.clear();
        self.relock_ramp_frames = 25;
    }

    /// Aktualisiert die interne Montierungs-Signatur (Kurvenform ohne Phasenbindung).
    fn capture_signature(&mut self) {
        let fast_amp = self.fast_amplitude_arcsec();
        let slow_amp = self.slow_amplitude_arcsec();
        let has_emp = self.empirical_table.len() == EMP_BINS;
        if (self.slow_enabled && (slow_amp >= 0.25 || has_emp))
            || (self.fast_enabled && fast_amp >= 0.12)
        {
            self.signature = MountPeSignature {
                fast_period_s: self.fast_period_s,
                fast_enabled: self.fast_enabled && fast_amp >= 0.12,
                slow_period_s: self.slow_period_s,
                slow_enabled: self.slow_enabled && (slow_amp >= 0.25 || has_emp),
                slow_a: [self.a[2], self.a[3]],
                slow_b: [self.b[2], self.b[3]],
                empirical_table: self.empirical_table.clone(),
                valid: true,
                cos_dec: self.model_cos_dec,
            };
        }
    }

    /// Meldet die aktuelle Deklination (None, wenn keine Montierung verbunden ist).
    pub fn set_declination_deg(&mut self, dec_deg: Option<f64>) {
        self.cur_dec_deg = dec_deg.filter(|d| d.is_finite());
    }

    fn cur_cos_dec(&self) -> Option<f64> {
        self.cur_dec_deg.map(|d| d.to_radians().cos().abs().max(0.05))
    }

    /// Erwartete Amplituden-Skala der gespeicherten Kurve an der aktuellen Deklination
    /// (RA-PE am Himmel ∝ cos Dec). None, wenn eine der beiden Deklinationen unbekannt ist.
    fn expected_relock_scale(&self) -> Option<f64> {
        match (self.signature.cos_dec, self.cur_cos_dec()) {
            (Some(c_sig), Some(c_now)) => Some((c_now / c_sig).clamp(0.25, 2.2)),
            _ => None,
        }
    }

    /// Verwirft laufende und fertige Hintergrund-Analysen (sie beziehen sich auf eine alte Phasenlage).
    fn invalidate_background_results(&mut self) {
        self.bg_epoch = self.bg_epoch.wrapping_add(1);
        if let Ok(mut g) = self.bg_result.lock() {
            *g = None;
        }
    }

    pub fn has_mount_signature(&self) -> bool {
        self.signature.valid
    }

    pub fn is_relocking(&self) -> bool {
        self.relock_phase == RelockPhase::Relocking
    }

    pub fn relock_status(&self) -> RelockStatus {
        let elapsed_s = match (self.relock_samples.first(), self.relock_samples.last()) {
            (Some(f), Some(l)) => (l.0 - f.0).max(0.0),
            _ => 0.0,
        };
        RelockStatus {
            phase: self.relock_phase,
            elapsed_s,
            max_s: self.relock_max_s,
            confidence: self.relock_confidence,
            best_shift_s: self.relock_best_shift_s,
            status_text: self.relock_status_text.clone(),
        }
    }

    /// Nach einem Montierungs-Schwenk (GoTo / Meridian-Flip):
    /// Sichert die bekannte Kurvenform, löscht alte Vor-Schwenk-Phasen-Buckets und startet
    /// den sicheren Phase-Re-Lock (Feedforward = 0%, bis die neue Phase eindeutig eingerastet ist).
    pub fn notify_slew_finished(&mut self, t_s: f64) {
        self.capture_signature();

        // Vor-Schwenk-Buckets verwerfen, damit alte & neue Phase nie vermischt werden!
        self.buckets.clear();
        self.open_loop_pos = 0.0;
        self.prev_t_s = None;
        self.prev_res_ra = None;
        self.last_refine_t_s = t_s;
        self.invalidate_background_results();

        if self.signature.valid {
            self.start_relock(t_s);
            self.relock_status_text = crate::ui::i18n::t(
                "Slew detected — mapping new phase onto known mount curve...",
                "Schwenk erkannt — kartiere neue Phase auf bekannte Montierungskurve...",
            )
            .into();
        } else {
            // Noch keine Signatur gelernt -> normal neu sammeln
            self.a = [0.0; K];
            self.b = [0.0; K];
            self.empirical_table.clear();
            self.samples = 0;
            self.relock_phase = RelockPhase::Inactive;
            self.relock_status_text.clear();
        }
    }

    /// Startet die Phasensuche auf der gespeicherten Signatur. Die aktuellen Koeffizienten stehen
    /// bis zum Einrasten auf 0, PPEC drückt also nie phasenverkehrt.
    fn start_relock(&mut self, t_s: f64) {
        self.a = [0.0; K];
        self.b = [0.0; K];
        self.empirical_table.clear();
        self.relock_phase = RelockPhase::Relocking;
        self.relock_start_t_s = t_s;
        self.relock_last_eval_t_s = t_s;
        self.relock_samples.clear();
        self.relock_confidence = 0.0;
        self.relock_best_shift_s = 0.0;
        self.relock_best_scale = 1.0;
        self.relock_prev_shift_s = None;
        self.relock_stable_hits = 0;
        self.relock_ramp_frames = 0;
    }

    /// Nichts gelernt und noch keine Signatur: frischer Zustand (z. B. direkt nach dem Start).
    pub fn is_fresh(&self) -> bool {
        self.samples == 0 && !self.signature.valid && self.relock_phase == RelockPhase::Inactive
    }

    /// Kurvenform bekannt (Profil geladen), Phase aber nicht, weil seitdem nichts gelernt wurde:
    /// sucht beim Guiding-Start nur die Phase, statt die Perioden neu zu lernen. Bis zum Einrasten
    /// gibt PPEC keinen Feedforward aus. Liefert true, wenn die Suche gestartet wurde.
    pub fn begin_relock_if_phase_unknown(&mut self, t_s: f64) -> bool {
        if !self.signature.valid || self.relock_phase != RelockPhase::Inactive || self.samples > 0 {
            return false;
        }
        self.buckets.clear();
        self.open_loop_pos = 0.0;
        self.prev_t_s = None;
        self.prev_res_ra = None;
        self.last_refine_t_s = t_s;
        self.invalidate_background_results();
        self.start_relock(t_s);
        self.relock_status_text = crate::ui::i18n::t(
            "Mount profile loaded — searching the current worm phase...",
            "Montierungsprofil geladen — suche die aktuelle Schneckenphase...",
        )
        .into();
        true
    }

    /// Wendet eine gefundene Phasenverschiebung `shift_s` (inkl. Deklinations-Skalierung `scale`)
    /// auf die gespeicherte Montierungs-Signatur an und fittet bei aktivem schnellem Ritzel-PE
    /// dessen exakte aktuelle Phase direkt auf den neuen Samples.
    fn apply_locked_phase(&mut self, shift_s: f64, scale: f64, pts: &[(f64, f64)]) {
        let sc = scale.clamp(0.30, 2.20);
        // 1) Langsame Schnecken-Signatur um `shift_s` phasenrotieren und an neue Deklination skalieren:
        //    sc * (a*sin(w*(t+s)) + b*cos(w*(t+s)))
        //  = sc * ((a*cos(w*s) - b*sin(w*s))*sin(w*t) + (a*sin(w*s) + b*cos(w*s))*cos(w*t))
        if self.signature.slow_enabled {
            self.slow_period_s = self.signature.slow_period_s;
            self.slow_enabled = true;
            for h in 0..2 {
                let w = TAU * (h as f64 + 1.0) / self.slow_period_s;
                let cs = (w * shift_s).cos();
                let sn = (w * shift_s).sin();
                let a0 = self.signature.slow_a[h];
                let b0 = self.signature.slow_b[h];
                self.a[2 + h] = (a0 * cs - b0 * sn) * sc;
                self.b[2 + h] = (a0 * sn + b0 * cs) * sc;
            }
            if self.signature.empirical_table.len() == EMP_BINS {
                let mut shifted = vec![0.0_f64; EMP_BINS];
                let bin_shift = (shift_s.rem_euclid(self.slow_period_s) / self.slow_period_s)
                    * EMP_BINS as f64;
                for i in 0..EMP_BINS {
                    let src = (i as f64 + bin_shift).rem_euclid(EMP_BINS as f64);
                    let i0 = (src.floor() as usize) % EMP_BINS;
                    let i1 = (i0 + 1) % EMP_BINS;
                    let frac = src - src.floor();
                    shifted[i] = (self.signature.empirical_table[i0] * (1.0 - frac)
                        + self.signature.empirical_table[i1] * frac)
                        * sc;
                }
                self.empirical_table = shifted;
            }
        }

        // 2) Schneller Ritzel-PE: über die gerade gesammelten 14–45 s direkt per Hann-Fourier
        //    exakt phasenrichtig bestimmen (nach Abzug der skalierten langsamen Kurve)
        if self.signature.fast_enabled && pts.len() >= 10 {
            self.fast_period_s = self.signature.fast_period_s;
            self.fast_enabled = true;
            let residual: Vec<(f64, f64)> = pts
                .iter()
                .map(|&(t, y)| (t, y - sc * self.signature.eval_slow(t + shift_s)))
                .collect();
            // Auf 1–4 Ritzelperioden ist ein Hann-Fourier-Schätzer durch Leckeffekte verzerrt:
            // stattdessen Kleinste-Quadrate mit Offset + Drift als Störterme.
            let (fa0, fb0, fa1, fb1) =
                fit_fast_harmonics_ls(&residual, self.fast_period_s).unwrap_or((0.0, 0.0, 0.0, 0.0));
            self.a[0] = fa0.clamp(-3.5, 3.5);
            self.b[0] = fb0.clamp(-3.5, 3.5);
            self.a[1] = fa1.clamp(-2.0, 2.0);
            self.b[1] = fb1.clamp(-2.0, 2.0);
        }

        self.samples = self.samples.max(40);
        self.model_cos_dec = self.cur_cos_dec();
        self.relock_phase = RelockPhase::Locked;
        self.relock_ramp_frames = 0;
        self.relock_status_text = if crate::ui::i18n::is_de() {
            format!(
                "Phase eingerastet (Δφ={:+.0}s, Skala {:.2}×, Sicherheit {:.0}%) — PPEC aktiv",
                shift_s,
                sc,
                self.relock_confidence * 100.0
            )
        } else {
            format!(
                "Phase locked (Δφ={:+.0}s, scale {:.2}×, confidence {:.0}%) — PPEC active",
                shift_s,
                sc,
                self.relock_confidence * 100.0
            )
        };
    }

    /// Bricht den Phase-Re-Lock auf Benutzerwunsch ab (übernimmt beste Phase bei Konfidenz >= 45%).
    pub fn force_finish_relock(&mut self) {
        if self.relock_phase != RelockPhase::Relocking {
            return;
        }
        let pts = self.relock_samples.clone();
        if self.relock_confidence >= 0.45 && pts.len() >= 10 {
            self.apply_locked_phase(self.relock_best_shift_s, self.relock_best_scale, &pts);
            self.relock_status_text = if crate::ui::i18n::is_de() {
                format!(
                    "Manuell übernommen (Δφ={:+.0}s, Sicherheit {:.0}%)",
                    self.relock_best_shift_s,
                    self.relock_confidence * 100.0
                )
            } else {
                format!(
                    "Accepted manually (Δφ={:+.0}s, confidence {:.0}%)",
                    self.relock_best_shift_s,
                    self.relock_confidence * 100.0
                )
            };
        } else {
            self.relock_phase = RelockPhase::Inactive;
            self.relock_ramp_frames = 0;
            self.samples = 0;
            self.relock_status_text = crate::ui::i18n::t(
                "Phase re-lock skipped — PPEC relearning smoothly",
                "Phase-Re-Lock übersprungen — PPEC lernt sanft neu",
            )
            .into();
        }
    }

    /// Speist einen neuen post-Slew Open-Loop-RA-Messpunkt `(t_s, ra_arcsec)` in den schnellen
    /// Variable-Projection + Bayesian-Karten-Abgleich ein (exakte Ritzel-Entkopplung ohne Boxcar-Verlust,
    /// cos(Dec)-skaleninvariant, typischer Lock in ~14–28 s statt 120 s).
    pub fn feed_relock_sample(&mut self, t_s: f64, open_loop_ra: f64) -> bool {
        if self.relock_phase != RelockPhase::Relocking {
            return true;
        }
        self.relock_samples.push((t_s, open_loop_ra));
        // Im Sidereal-Modus kommt die Open-Loop-Position direkt von außen: weiterführen, damit die
        // Kurve beim Übergang ins normale Guiding (Anker neu genullt) nicht springt.
        self.open_loop_pos = open_loop_ra;
        self.push_open_loop_sample(t_s, open_loop_ra);

        let elapsed = match (self.relock_samples.first(), self.relock_samples.last()) {
            (Some(f), Some(l)) => (l.0 - f.0).max(0.0),
            _ => 0.0,
        };

        // Höchstens ~1× pro Sekunde auswerten (< 0.15 ms CPU)
        if (t_s - self.relock_last_eval_t_s) < 0.85 && elapsed < self.relock_max_s {
            return false;
        }
        self.relock_last_eval_t_s = t_s;

        if self.relock_samples.len() < 8 || elapsed < 7.0 {
            self.relock_confidence = (elapsed / 22.0).clamp(0.0, 0.25) as f32;
            self.relock_status_text = if crate::ui::i18n::is_de() {
                format!(
                    "Schnell-Re-Lock: sammle Daten ({:.0} s, {} Bilder)...",
                    elapsed,
                    self.relock_samples.len()
                )
            } else {
                format!(
                    "Fast Re-Lock: collecting data ({:.0} s, {} frames)...",
                    elapsed,
                    self.relock_samples.len()
                )
            };
            return false;
        }

        // Fall A: Langsame Schnecken-Signatur bekannt -> Variable Projection + Bayesian Posterior!
        if self.signature.slow_enabled && self.signature.slow_amplitude() >= 0.25 {
            let p_slow = self.signature.slow_period_s;
            let pts = &self.relock_samples;
            let n = pts.len();

            // 1) Orthonormale Störbasis Q = span{1, sin(w_fast*t), cos(w_fast*t)} via Modified Gram-Schmidt.
            //    Entfernt DC-Offset UND das schnelle Ritzel-Ripple exakt — ohne Boxcar-Glättung und ohne Randverlust!
            let mut basis: Vec<Vec<f64>> = Vec::with_capacity(3);
            basis.push(vec![1.0; n]);
            if self.signature.fast_enabled && n >= 10 && elapsed >= self.signature.fast_period_s * 0.6 {
                let w_f = TAU / self.signature.fast_period_s;
                basis.push(pts.iter().map(|&(t, _)| (w_f * t).sin()).collect());
                basis.push(pts.iter().map(|&(t, _)| (w_f * t).cos()).collect());
            }
            let mut q_basis: Vec<Vec<f64>> = Vec::with_capacity(basis.len());
            for mut v in basis {
                for q in &q_basis {
                    let dot: f64 = v.iter().zip(q.iter()).map(|(a, b)| a * b).sum();
                    for (vi, &qi) in v.iter_mut().zip(q.iter()) {
                        *vi -= dot * qi;
                    }
                }
                let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
                if norm > 1e-6 {
                    for vi in &mut v {
                        *vi /= norm;
                    }
                    q_basis.push(v);
                }
            }

            let project_perp = |vec: &[f64], out: &mut [f64]| {
                out.copy_from_slice(vec);
                for q in &q_basis {
                    let dot: f64 = out.iter().zip(q.iter()).map(|(a, b)| a * b).sum();
                    for (oi, &qi) in out.iter_mut().zip(q.iter()) {
                        *oi -= dot * qi;
                    }
                }
            };

            let y_raw: Vec<f64> = pts.iter().map(|p| p.1).collect();
            let mut y_p = vec![0.0_f64; n];
            project_perp(&y_raw, &mut y_p);
            let norm_y2: f64 = y_p.iter().map(|v| v * v).sum();

            // Messrauschen (Seeing) robust aus zweiten Differenzen der bereinigten Kurve (Offset und
            // Ritzel schon herausprojiziert, Steigung der Schnecke fällt bei Δ² weg):
            // weißes Rauschen => Var(Δ²y) = 6σ²  =>  σ ≈ 1.4826·MAD(Δ²y)/√6.
            // Ohne diese Schätzung wirkt das Posterior viel zu sicher, weil die Skala Rauschen mitfittet.
            let mut d2: Vec<f64> = y_p.windows(3).map(|w| (w[2] - 2.0 * w[1] + w[0]).abs()).collect();
            let noise_var = (1.4826 * median_f64(&mut d2) / 6.0_f64.sqrt()).max(0.06).powi(2);

            // cos(Dec)-Skala: bei bekannter Deklination vor/nach dem Schwenk ist sie physikalisch
            // festgelegt (enger Prior). Frei gefittet ist sie mit der Phase fast entartet: auf 15–45 s
            // einer 480-s-Schnecke sieht man im Wesentlichen nur eine Steigung.
            let (alpha0, alpha_sd) = match self.expected_relock_scale() {
                Some(a) => (a, 0.12),
                None => (1.0, 0.60),
            };
            let lambda = noise_var / (alpha_sd * alpha_sd);

            // Hilfsfunktion: exakter skaleninvarianter Variable-Projection-SSE für Kandidat `shift`
            let mut m_raw = vec![0.0_f64; n];
            let mut m_p = vec![0.0_f64; n];
            let mut eval_shift = |shift: f64| -> (f64, f64) {
                for (k, &(ts, _)) in pts.iter().enumerate() {
                    m_raw[k] = self.signature.eval_slow(ts + shift);
                }
                project_perp(&m_raw, &mut m_p);
                let norm_m2: f64 = m_p.iter().map(|v| v * v).sum();
                let dot_ym: f64 = y_p.iter().zip(m_p.iter()).map(|(a, b)| a * b).sum();
                // Ridge-Schätzung der Skala mit Gauß-Prior α ~ N(α0, alpha_sd²), analytisch:
                // min ‖y − α·m‖² + λ(α − α0)²  =>  α = (⟨y,m⟩ + λ·α0) / (‖m‖² + λ)
                let alpha = ((dot_ym + lambda * alpha0) / (norm_m2 + lambda)).clamp(0.25, 2.20);
                let sse_raw = (norm_y2 - 2.0 * alpha * dot_ym + alpha * alpha * norm_m2).max(0.0);
                (sse_raw + lambda * (alpha - alpha0).powi(2), alpha)
            };

            // 2) Grobe Suche über 120 Phasen (alle 3° der Schnecke)
            let steps = 120usize;
            let mut sses = vec![0.0_f64; steps];
            let mut best_i = 0usize;
            let mut min_sse = f64::MAX;
            let mut best_alpha = 1.0_f64;

            for i in 0..steps {
                let shift = (i as f64 / steps as f64) * p_slow;
                let (sse, alpha) = eval_shift(shift);
                sses[i] = sse;
                if sse < min_sse {
                    min_sse = sse;
                    best_i = i;
                    best_alpha = alpha;
                }
            }

            // 3) Bayesianische Posterior-Verteilung über alle 120 Phasen berechnen
            let dof = (n as f64 - q_basis.len() as f64 - 1.0).max(4.0);
            // Rauschvarianz: Maximum aus Fit-Residuum und unabhängiger Differenz-Schätzung.
            // 2× Temperatur deckt zeitlich korreliertes Seeing und unmodellierte RA-Drift ab
            // (Monte-Carlo: halbiert falsche Locks unter Drift gegenüber 1.35×).
            let sigma2 = (min_sse / dof).max(noise_var);
            let temp = 2.0 * sigma2 * 2.0;
            let mut weights = vec![0.0_f64; steps];
            let mut w_sum = 0.0_f64;
            for i in 0..steps {
                let w = (-(sses[i] - min_sse) / temp).exp();
                weights[i] = w;
                w_sum += w;
            }
            // Wahrscheinlichkeitsmasse innerhalb ±18 s um den besten Peak
            let peak_bins = ((18.0 / p_slow) * steps as f64).ceil().max(3.0) as usize;
            let mut peak_mass = 0.0_f64;
            for i in 0..steps {
                let d = i.abs_diff(best_i);
                let circ = d.min(steps - d);
                if circ <= peak_bins {
                    peak_mass += weights[i];
                }
            }
            if w_sum > 1e-12 {
                peak_mass /= w_sum;
            }

            // 4) Feinsuche ±1 Bin um best_i in 0.5s-Schritten
            let coarse_shift = (best_i as f64 / steps as f64) * p_slow;
            let bin_w = p_slow / steps as f64;
            let mut fine_best_shift = coarse_shift;
            let mut fine_min_sse = min_sse;
            let mut fine_best_alpha = best_alpha;
            let mut s = coarse_shift - bin_w;
            while s <= coarse_shift + bin_w {
                let shift = s.rem_euclid(p_slow);
                let (sse, alpha) = eval_shift(shift);
                if sse < fine_min_sse {
                    fine_min_sse = sse;
                    fine_best_shift = shift;
                    fine_best_alpha = alpha;
                }
                s += 0.5;
            }

            let r2_fit = if norm_y2 > 1e-4 {
                (1.0 - fine_min_sse / norm_y2).clamp(0.0, 1.0)
            } else {
                0.0
            };

            // 5) Konsistenz-Prüfung über 2 aufeinanderfolgende Sekunden
            if let Some(prev_s) = self.relock_prev_shift_s {
                let d_shift = (fine_best_shift - prev_s)
                    .rem_euclid(p_slow)
                    .min((prev_s - fine_best_shift).rem_euclid(p_slow));
                if d_shift <= 7.0 && r2_fit >= 0.72 {
                    self.relock_stable_hits += 1;
                } else {
                    self.relock_stable_hits = 0;
                }
            }
            self.relock_prev_shift_s = Some(fine_best_shift);

            let span_q = (elapsed / 16.0).clamp(0.0, 1.0);
            let stab_q = (self.relock_stable_hits as f64 / 2.0).clamp(0.0, 1.0);
            let conf = (r2_fit.sqrt() * (0.20 + 0.65 * peak_mass + 0.15 * stab_q) * span_q)
                .clamp(0.0, 1.0) as f32;

            self.relock_best_shift_s = fine_best_shift;
            self.relock_best_scale = fine_best_alpha;
            self.relock_confidence = conf;
            self.relock_status_text = if crate::ui::i18n::is_de() {
                format!(
                    "Schnell-Re-Lock: {:.0}s | Sicherheit {:.0}% (R²={:.0}%, Peak {:.0}%, Δφ={:.0}s)",
                    elapsed,
                    conf * 100.0,
                    r2_fit * 100.0,
                    peak_mass * 100.0,
                    fine_best_shift
                )
            } else {
                format!(
                    "Fast Re-Lock: {:.0}s | Confidence {:.0}% (R²={:.0}%, peak {:.0}%, Δφ={:.0}s)",
                    elapsed,
                    conf * 100.0,
                    r2_fit * 100.0,
                    peak_mass * 100.0,
                    fine_best_shift
                )
            };

            let fast_lock =
                elapsed >= 14.0 && self.relock_stable_hits >= 2 && peak_mass >= 0.74 && conf >= 0.76;
            let medium_lock =
                elapsed >= 22.0 && self.relock_stable_hits >= 2 && peak_mass >= 0.62 && conf >= 0.66;

            if fast_lock || medium_lock || elapsed >= self.relock_max_s {
                let pts_owned = self.relock_samples.clone();
                // Beim Timeout nur übernehmen, wenn die Phase eindeutig ist: Eine falsche Phase
                // drückt die Montierung dauerhaft in die falsche Richtung (schlimmer als gar keine PPEC).
                let accept = fast_lock || medium_lock || (peak_mass >= 0.62 && conf >= 0.55);
                if accept {
                    self.apply_locked_phase(fine_best_shift, fine_best_alpha, &pts_owned);
                } else {
                    self.relock_phase = RelockPhase::Inactive;
                    self.relock_ramp_frames = 0;
                    self.samples = 0;
                    self.relock_status_text = crate::ui::i18n::t(
                        "Phase re-lock timeout (weak PE) — PPEC adapting live",
                        "Phase-Re-Lock Timeout (schwacher PE) — PPEC lernt live weiter",
                    )
                    .into();
                }
                return true;
            }
            return false;
        }

        // Fall B: Nur schneller Ritzel-PE (z. B. 12.2 s) vorhanden -> nach ~1.4 Zyklen (~17 s) fertig!
        let need_s = (self.signature.fast_period_s * 1.4).clamp(14.0, 24.0);
        self.relock_confidence = (elapsed / need_s).clamp(0.0, 1.0) as f32;
        self.relock_status_text = if crate::ui::i18n::is_de() {
            format!(
                "Ritzel-Phase-Re-Lock: {:.0}/{:.0}s ({:.0}%)",
                elapsed.min(need_s),
                need_s,
                self.relock_confidence * 100.0
            )
        } else {
            format!(
                "Pinion Phase Re-Lock: {:.0}/{:.0}s ({:.0}%)",
                elapsed.min(need_s),
                need_s,
                self.relock_confidence * 100.0
            )
        };
        if elapsed >= need_s {
            let pts = self.relock_samples.clone();
            self.apply_locked_phase(0.0, 1.0, &pts);
            return true;
        }
        false
    }

    /// Behält das gelernte Wellenmodell, die Phase auf `master_clock` und den 60-Min-Puffer!
    pub fn reset_tracking_state(&mut self) {
        self.prev_t_s = None;
        self.prev_res_ra = None;
    }

    fn push_open_loop_sample(&mut self, t_s: f64, y: f64) {
        let key = (t_s.max(0.0) * 2.0).floor() as u64; // 0.5 s Raster
        if let Some(back) = self.buckets.back_mut() {
            if back.0 == key {
                back.1 += y;
                back.2 += 1;
            } else if key > back.0 {
                self.buckets.push_back((key, y, 1));
            }
        } else {
            self.buckets.push_back((key, y, 1));
        }

        let max_age_keys = (self.bg_window_minutes.clamp(10.0, 90.0) * 60.0 * 2.0) as u64;
        while let Some(front) = self.buckets.front() {
            if key.saturating_sub(front.0) > max_age_keys {
                self.buckets.pop_front();
            } else {
                break;
            }
        }
    }

    /// Übernimmt unguided Messpunkte `(t_master_s, ra_arcsec)` aus dem Assistenten
    /// direkt in den Rolling-Puffer und startet sofort den ersten Spektral-Fit.
    pub fn seed_from_unguided(
        &mut self,
        samples: &[(f64, f64)],
        fast_snr_ok: bool,
        slow_snr_ok: bool,
    ) {
        self.reset();
        self.fast_enabled = fast_snr_ok;
        self.slow_enabled = slow_snr_ok;

        if samples.len() < 16 {
            return;
        }

        for &(t, y) in samples {
            self.push_open_loop_sample(t, y);
        }
        if let Some(&(t_last, y_last)) = samples.last() {
            self.open_loop_pos = y_last;
            self.last_refine_t_s = t_last;
        }

        // Sofortige synchrone Erst-Analyse auf den Wizard-Daten (dauert < 2 ms)
        let pts = self.snapshot_bucket_points();
        if let Some(model) = run_background_analysis(&pts, self.fast_period_s, self.slow_period_s) {
            self.apply_refined_model(model, true);
        }
        self.samples = samples.len();
        self.capture_signature();
    }

    pub fn export_profile(
        &self,
        name: &str,
        guide_rate_arcsec_s: f64,
        dec_backlash_ms: f64,
        camera_angle_deg: f64,
        hot_pixels: &[(usize, usize)],
    ) -> MountProfile {
        let (sa, sb) = if self.signature.valid {
            (self.signature.slow_a, self.signature.slow_b)
        } else {
            ([self.a[2], self.a[3]], [self.b[2], self.b[3]])
        };
        MountProfile {
            name: name.trim().to_string(),
            fast_period_s: self.fast_period_s,
            fast_enabled: self.fast_enabled,
            fast_amp_arcsec: self.fast_amplitude_arcsec(),
            slow_period_s: self.slow_period_s,
            slow_enabled: self.slow_enabled,
            slow_amp_arcsec: self.slow_amplitude_arcsec(),
            guide_rate_arcsec_s,
            guide_rate_dec_arcsec_s: 0.0,
            dec_backlash_ms,
            camera_angle_deg,
            empirical_table: if self.signature.valid && !self.signature.empirical_table.is_empty() {
                self.signature.empirical_table.clone()
            } else {
                self.empirical_table.clone()
            },
            hot_pixels: hot_pixels.to_vec(),
            slow_sig_a: sa,
            slow_sig_b: sb,
            mount_key: String::new(),
        }
    }

    /// Lädt bekannte Perioden, Kurvenform-Signatur & Mechanik-Parameter einer Montierung.
    /// Phasen-Koeffizienten bleiben auf 0 und rasten per Phase-Re-Lock (oder live) phasenrichtig ein.
    pub fn import_profile(&mut self, prof: &MountProfile) {
        self.reset();
        self.fast_period_s = prof.fast_period_s.clamp(3.0, 60.0);
        self.fast_enabled = prof.fast_enabled;
        self.slow_period_s = prof.slow_period_s.clamp(60.0, 1200.0);
        self.slow_enabled = prof.slow_enabled;
        let slow_amp_sig = prof.slow_sig_a[0].hypot(prof.slow_sig_b[0]);
        let has_emp = prof.empirical_table.len() == EMP_BINS;
        if (prof.slow_enabled && (slow_amp_sig >= 0.25 || has_emp))
            || (prof.fast_enabled && prof.fast_amp_arcsec >= 0.12)
        {
            self.signature = MountPeSignature {
                fast_period_s: self.fast_period_s,
                fast_enabled: prof.fast_enabled && prof.fast_amp_arcsec >= 0.12,
                slow_period_s: self.slow_period_s,
                slow_enabled: prof.slow_enabled && (slow_amp_sig >= 0.25 || has_emp),
                slow_a: prof.slow_sig_a,
                slow_b: prof.slow_sig_b,
                empirical_table: prof.empirical_table.clone(),
                valid: true,
                cos_dec: None,
            };
        }
    }

    fn omegas(&self) -> [f64; K] {
        let w_fast = TAU / self.fast_period_s;
        let w_slow = TAU / self.slow_period_s;
        [w_fast, 2.0 * w_fast, w_slow, 2.0 * w_slow]
    }

    fn eval_empirical(&self, t_s: f64) -> f64 {
        if !self.empirical_enabled || self.empirical_table.len() != EMP_BINS {
            return 0.0;
        }
        let pos = (t_s.rem_euclid(self.slow_period_s) / self.slow_period_s) * EMP_BINS as f64;
        let i0 = (pos.floor() as usize) % EMP_BINS;
        let i1 = (i0 + 1) % EMP_BINS;
        let frac = pos - pos.floor();
        self.empirical_table[i0] * (1.0 - frac) + self.empirical_table[i1] * frac
    }

    fn eval_periodic(&self, t_s: f64) -> f64 {
        let omegas = self.omegas();
        let mut s = 0.0;
        if self.fast_enabled {
            for idx in 0..2 {
                let ang = omegas[idx] * t_s;
                s += self.a[idx] * ang.sin() + self.b[idx] * ang.cos();
            }
        }
        if self.slow_enabled {
            for idx in 2..4 {
                let ang = omegas[idx] * t_s;
                s += self.a[idx] * ang.sin() + self.b[idx] * ang.cos();
            }
            s += self.eval_empirical(t_s);
        }
        s
    }

    fn snapshot_bucket_points(&self) -> Vec<(f64, f64)> {
        self.buckets
            .iter()
            .filter(|b| b.2 > 0)
            .map(|&(k, sum_y, cnt)| (k as f64 * 0.5 + 0.25, sum_y / cnt as f64))
            .collect()
    }

    /// Startet eine nicht-blockierende Hintergrund-Spektralanalyse über den aktuellen 30–60-Min-Puffer.
    pub fn trigger_background_refine(&mut self) {
        if self.bg_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let pts = self.snapshot_bucket_points();
        if pts.len() < 60 {
            self.bg_running.store(false, Ordering::Release);
            return;
        }
        let cur_fast = self.fast_period_s;
        let cur_slow = self.slow_period_s;
        let running_flag = Arc::clone(&self.bg_running);
        let result_slot = Arc::clone(&self.bg_result);
        let epoch = self.bg_epoch;

        thread::spawn(move || {
            let res = run_background_analysis(&pts, cur_fast, cur_slow);
            if let Some(model) = res {
                if let Ok(mut guard) = result_slot.lock() {
                    *guard = Some((epoch, model));
                }
            }
            running_flag.store(false, Ordering::Release);
        });
    }

    fn apply_refined_model(&mut self, m: RefinedModel, direct: bool) {
        self.last_fast_snr = m.fast_snr;
        self.last_slow_snr = m.slow_snr;

        if m.fast_valid {
            let period_jumped = (self.fast_period_s - m.fast_period_s).abs() > 0.15;
            self.fast_period_s = m.fast_period_s;
            self.fast_enabled = true;
            let alpha = if direct || period_jumped { 1.0 } else { 0.75 };
            for i in 0..2 {
                self.a[i] = self.a[i] * (1.0 - alpha) + m.fast_a[i] * alpha;
                self.b[i] = self.b[i] * (1.0 - alpha) + m.fast_b[i] * alpha;
            }
        } else if direct {
            self.fast_enabled = false;
            self.a[0] = 0.0;
            self.b[0] = 0.0;
            self.a[1] = 0.0;
            self.b[1] = 0.0;
        }

        if m.slow_fitted {
            let period_jumped = (self.slow_period_s - m.slow_period_s).abs() > 2.0;
            if m.slow_period_refined {
                self.slow_period_s = m.slow_period_s;
            }
            let alpha = if direct || period_jumped { 1.0 } else { 0.70 };
            for i in 0..2 {
                self.a[2 + i] = self.a[2 + i] * (1.0 - alpha) + m.slow_a[i] * alpha;
                self.b[2 + i] = self.b[2 + i] * (1.0 - alpha) + m.slow_b[i] * alpha;
            }
        }

        if let Some(tbl) = m.empirical_table {
            if self.empirical_table.len() == EMP_BINS && !direct {
                for (old, new_v) in self.empirical_table.iter_mut().zip(tbl.iter()) {
                    *old = *old * 0.30 + *new_v * 0.70;
                }
            } else {
                self.empirical_table = tbl;
            }
        }

        self.refinement_count += 1;
        self.model_cos_dec = self.cur_cos_dec();
        self.capture_signature();
    }

    /// Übernimmt fertige Hintergrund-Verfeinerungen lockfrei in den Live-Regler.
    pub fn poll_refinement(&mut self) -> Option<String> {
        let (epoch, model) = {
            let mut guard = self.bg_result.try_lock().ok()?;
            guard.take()
        }?;
        // Vor einem Schwenk/Reset gestartete Analysen kennen die neue Phase nicht -> verwerfen.
        // Während des Re-Locks ebenfalls nichts übernehmen (Kurve wird gerade neu eingerastet).
        if epoch != self.bg_epoch || self.relock_phase == RelockPhase::Relocking {
            return None;
        }
        let span_m = model.span_minutes;
        let emp = model.empirical_table.is_some();
        self.apply_refined_model(model, false);
        Some(format!(
            "{} #{}: {:.1}m {} | {:.2}s (±{:.2}\") & {:.0}s (±{:.2}\"){}",
            crate::ui::i18n::t("Background calibrator", "Dauer-Kalibrierer"),
            self.refinement_count,
            span_m,
            crate::ui::i18n::t("baseline", "Basis"),
            self.fast_period_s,
            self.fast_amplitude_arcsec(),
            self.slow_period_s,
            self.slow_amplitude_arcsec(),
            if emp { " + 120-Bin PEC" } else { "" }
        ))
    }

    pub fn update_and_predict(
        &mut self,
        t_s: f64,
        dt_s: f64,
        residual_ra_arcsec: f64,
        last_applied_ra_shift_arcsec: f64,
    ) -> f64 {
        if let (Some(pt), Some(pr)) = (self.prev_t_s, self.prev_res_ra) {
            let step_dt = t_s - pt;
            if step_dt > 0.01 && step_dt <= 10.0 {
                let delta_mount = (residual_ra_arcsec - pr) - last_applied_ra_shift_arcsec;

                // Windböen-Schutz: normale Schritte in Rolling-Puffer & Online-LMS einspeisen
                if delta_mount.abs() < 2.2 {
                    self.open_loop_pos += delta_mount.clamp(-1.8, 1.8);

                    // Während Hintergrund-Phase-Re-Lock (Modus "Sofort guiden"):
                    // Rekonstruierte Open-Loop-Bewegung auf bekannte Signatur mappen, KEIN Feedforward!
                    if self.relock_phase == RelockPhase::Relocking {
                        self.feed_relock_sample(t_s, self.open_loop_pos);
                        self.prev_t_s = Some(t_s);
                        self.prev_res_ra = Some(residual_ra_arcsec);
                        return 0.0;
                    }

                    self.push_open_loop_sample(t_s, self.open_loop_pos);

                    let omegas = self.omegas();
                    let mut d_sin = [0.0; K];
                    let mut d_cos = [0.0; K];
                    let mut pred_delta = 0.0;
                    let mut norm2 = 0.08;

                    for idx in 0..K {
                        let active = if idx < 2 {
                            self.fast_enabled
                        } else {
                            self.slow_enabled
                        };
                        if !active {
                            continue;
                        }
                        let w = omegas[idx];
                        d_sin[idx] = (w * t_s).sin() - (w * pt).sin();
                        d_cos[idx] = (w * t_s).cos() - (w * pt).cos();
                        pred_delta += self.a[idx] * d_sin[idx] + self.b[idx] * d_cos[idx];
                        norm2 += d_sin[idx] * d_sin[idx] + d_cos[idx] * d_cos[idx];
                    }

                    // Empirical-Anteil ebenfalls von der Innovation abziehen, damit LMS nicht doppelt lernt
                    if self.slow_enabled {
                        pred_delta += self.eval_empirical(t_s) - self.eval_empirical(pt);
                    }

                    let err = (delta_mount - pred_delta).clamp(-0.65, 0.65);
                    let lr_fast = (0.040 * step_dt.sqrt()).clamp(0.012, 0.07);
                    let lr_slow = (0.016 * step_dt.sqrt()).clamp(0.004, 0.03);
                    let leak = 0.9997;

                    for idx in 0..K {
                        let (active, lr, lim) = if idx < 2 {
                            (self.fast_enabled, lr_fast, 3.5)
                        } else {
                            (self.slow_enabled, lr_slow, 12.0)
                        };
                        if !active {
                            continue;
                        }
                        self.a[idx] = (self.a[idx] * leak + lr * err * d_sin[idx] / norm2)
                            .clamp(-lim, lim);
                        self.b[idx] = (self.b[idx] * leak + lr * err * d_cos[idx] / norm2)
                            .clamp(-lim, lim);
                    }

                    self.samples += 1;
                    self.model_cos_dec = self.cur_cos_dec();
                }
            }
        }

        self.prev_t_s = Some(t_s);
        self.prev_res_ra = Some(residual_ra_arcsec);

        if self.relock_phase == RelockPhase::Relocking {
            return 0.0;
        }

        // Automatische Hintergrund-Verfeinerung alle 30 Sekunden
        if self.bg_calibrator_enabled
            && !self.bg_running.load(Ordering::Relaxed)
            && self.buckets.len() >= 90
            && (t_s - self.last_refine_t_s) >= 30.0
        {
            self.last_refine_t_s = t_s;
            self.trigger_background_refine();
        }

        if self.samples < 12 {
            return 0.0;
        }
        let base_ramp = ((self.samples as f64 - 12.0) / 25.0).clamp(0.0, 1.0);
        // Nach erfolgreichem Phase-Re-Lock sanft über 12 Frames auf 100% einblenden
        let relock_ramp = if self.relock_phase == RelockPhase::Locked {
            self.relock_ramp_frames = self.relock_ramp_frames.saturating_add(1);
            (self.relock_ramp_frames as f64 / 12.0).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let ramp = base_ramp * relock_ramp;
        let pe_now = self.eval_periodic(t_s);
        let pe_next = self.eval_periodic(t_s + dt_s.clamp(0.05, 3.0));
        let delta_pe = (pe_next - pe_now).clamp(-1.0, 1.0);

        (-delta_pe * self.predictive_weight.clamp(0.0, 1.0) * ramp).clamp(-0.85, 0.85)
    }

    /// Reiner Blind-Feedforward (Open-Loop) für Wolken-Überbrückung ohne Sternsicht:
    /// Wertet die gelernte Schnecken-/Ritzel-Kurve exakt auf `master_clock` weiter aus,
    /// ohne LMS oder Rolling-Buckets mit fehlenden Messdaten zu verunreinigen!
    pub fn predict_blind_feedforward(&mut self, t_s: f64, dt_s: f64) -> f64 {
        // Tracking-Differenz zurücksetzen, damit der erste Stern nach der Wolke keinen Sprung erzeugt
        self.prev_t_s = None;
        self.prev_res_ra = None;

        if self.relock_phase == RelockPhase::Relocking || self.samples < 12 {
            return 0.0;
        }
        let base_ramp = ((self.samples as f64 - 12.0) / 25.0).clamp(0.0, 1.0);
        let pe_now = self.eval_periodic(t_s);
        let pe_next = self.eval_periodic(t_s + dt_s.clamp(0.05, 3.0));
        let delta_pe = (pe_next - pe_now).clamp(-1.0, 1.0);

        (-delta_pe * self.predictive_weight.clamp(0.0, 1.0) * base_ramp).clamp(-0.85, 0.85)
    }

    pub fn fast_amplitude_arcsec(&self) -> f64 {
        if self.fast_enabled {
            self.a[0].hypot(self.b[0])
        } else {
            0.0
        }
    }

    pub fn slow_amplitude_arcsec(&self) -> f64 {
        if self.slow_enabled {
            self.a[2].hypot(self.b[2])
        } else {
            0.0
        }
    }

    pub fn buffer_span_minutes(&self) -> f64 {
        match (self.buckets.front(), self.buckets.back()) {
            (Some(f), Some(b)) => ((b.0.saturating_sub(f.0)) as f64 * 0.5) / 60.0,
            _ => 0.0,
        }
    }

    pub fn refinement_count(&self) -> usize {
        self.refinement_count
    }

    pub fn empirical_ready(&self) -> bool {
        self.empirical_table.len() == EMP_BINS
    }

    pub fn is_refining(&self) -> bool {
        self.bg_running.load(Ordering::Relaxed)
    }

    pub fn fast_snr(&self) -> f64 {
        self.last_fast_snr
    }

    pub fn slow_snr(&self) -> f64 {
        self.last_slow_snr
    }
}

// ============================================================================
// HINTERGRUND-SPEKTRALANALYSE + PHASEN-GEFALTETE ZAHNLÜCKEN-PEC
// ============================================================================
fn hann_fourier_coeffs(pts: &[(f64, f64)], period_s: f64, harmonic: f64) -> (f64, f64) {
    let n = pts.len();
    if n < 8 {
        return (0.0, 0.0);
    }
    let w = TAU * harmonic / period_s;
    let denom_n = (n - 1).max(1) as f64;
    let (mut s_sin, mut s_cos, mut w_sum) = (0.0, 0.0, 0.0);
    for (i, &(t, y)) in pts.iter().enumerate() {
        let hann = 0.5 * (1.0 - (TAU * i as f64 / denom_n).cos());
        let ang = w * t;
        s_sin += hann * y * ang.sin();
        s_cos += hann * y * ang.cos();
        w_sum += hann;
    }
    if w_sum < 1e-6 {
        (0.0, 0.0)
    } else {
        (2.0 * s_sin / w_sum, 2.0 * s_cos / w_sum)
    }
}

/// Kleinste-Quadrate-Fit von y ≈ c0 + c1·t + a1 sin ωt + b1 cos ωt + a2 sin 2ωt + b2 cos 2ωt.
/// Liefert (a1, b1, a2, b2) oder None bei zu wenigen Punkten / singulärem System.
fn fit_fast_harmonics_ls(pts: &[(f64, f64)], period_s: f64) -> Option<(f64, f64, f64, f64)> {
    const M: usize = 6;
    if pts.len() < 10 || period_s <= 0.0 {
        return None;
    }
    let w = TAU / period_s;
    let t0 = pts.iter().map(|p| p.0).sum::<f64>() / pts.len() as f64;
    let mut ata = [[0.0_f64; M]; M];
    let mut aty = [0.0_f64; M];
    for &(t, y) in pts {
        let row = [
            1.0,
            t - t0,
            (w * t).sin(),
            (w * t).cos(),
            (2.0 * w * t).sin(),
            (2.0 * w * t).cos(),
        ];
        for i in 0..M {
            aty[i] += row[i] * y;
            for j in 0..M {
                ata[i][j] += row[i] * row[j];
            }
        }
    }
    // Gauß-Elimination mit Spaltenpivot (6×6) + winzige Tikhonov-Regularisierung
    for (i, r) in ata.iter_mut().enumerate() {
        r[i] += 1e-9;
    }
    for col in 0..M {
        let piv = (col..M).max_by(|&a, &b| ata[a][col].abs().total_cmp(&ata[b][col].abs()))?;
        if ata[piv][col].abs() < 1e-9 {
            return None;
        }
        ata.swap(col, piv);
        aty.swap(col, piv);
        for r in (col + 1)..M {
            let f = ata[r][col] / ata[col][col];
            for c in col..M {
                ata[r][c] -= f * ata[col][c];
            }
            aty[r] -= f * aty[col];
        }
    }
    let mut x = [0.0_f64; M];
    for i in (0..M).rev() {
        let mut acc = aty[i];
        for j in (i + 1)..M {
            acc -= ata[i][j] * x[j];
        }
        x[i] = acc / ata[i][i];
    }
    x.iter().all(|v| v.is_finite()).then_some((x[2], x[3], x[4], x[5]))
}

fn run_background_analysis(
    pts: &[(f64, f64)],
    cur_fast_period: f64,
    cur_slow_period: f64,
) -> Option<RefinedModel> {
    let n = pts.len();
    if n < 60 {
        return None;
    }
    let span = pts.last()?.0 - pts.first()?.0;
    if span < 40.0 {
        return None;
    }

    // 1) Lineares Enttrenden (entfernt konstanten Polar-/Rate-Drift)
    let nf = n as f64;
    let mean_t = pts.iter().map(|p| p.0).sum::<f64>() / nf;
    let mean_y = pts.iter().map(|p| p.1).sum::<f64>() / nf;
    let cov_ty: f64 = pts.iter().map(|p| (p.0 - mean_t) * (p.1 - mean_y)).sum();
    let var_t: f64 = pts
        .iter()
        .map(|p| (p.0 - mean_t).powi(2))
        .sum::<f64>()
        .max(1e-6);
    let slope = cov_ty / var_t;

    let y_det: Vec<(f64, f64)> = pts
        .iter()
        .map(|&(t, y)| (t, y - (mean_y + slope * (t - mean_t))))
        .collect();

    // 2) Hochpass per 35s-Gleitmittelwert (trennt 480s-Schnecke sauber vom 5..35s-Band)
    let mut pref = Vec::with_capacity(n + 1);
    pref.push(0.0_f64);
    for &(_, yd) in &y_det {
        pref.push(pref.last().copied().unwrap_or(0.0) + yd);
    }
    let half_win: usize = 35; // +-17.5s bei 0.5s Raster
    let mut y_hp = Vec::with_capacity(n);
    for i in 0..n {
        let lo = i.saturating_sub(half_win);
        let hi = (i + half_win + 1).min(n);
        let ma = (pref[hi] - pref[lo]) / (hi - lo) as f64;
        y_hp.push((y_det[i].0, y_det[i].1 - ma));
    }

    // 3) Grobsuche + Feinsuche für schnellen Ritzel-PE (5.0 .. 35.0 s)
    let mut coarse_amps = Vec::with_capacity(160);
    let mut best_fast_p = cur_fast_period;
    let mut best_fast_amp = 0.0;

    let mut p = 5.0;
    while p <= 35.0 {
        let (sa, sb) = hann_fourier_coeffs(&y_hp, p, 1.0);
        let amp = sa.hypot(sb);
        coarse_amps.push(amp);
        if amp > best_fast_amp {
            best_fast_amp = amp;
            best_fast_p = p;
        }
        p += 0.2;
    }

    let noise_floor_fast = median_f64(&mut coarse_amps).max(0.015);
    let mut fine_p = (best_fast_p - 0.4).max(5.0);
    let fine_end = (best_fast_p + 0.4).min(35.0);
    while fine_p <= fine_end {
        let (sa, sb) = hann_fourier_coeffs(&y_hp, fine_p, 1.0);
        let amp = sa.hypot(sb);
        if amp > best_fast_amp {
            best_fast_amp = amp;
            best_fast_p = fine_p;
        }
        fine_p += 0.02;
    }

    let fast_snr = best_fast_amp / noise_floor_fast;
    let fast_valid = fast_snr >= 2.4 && best_fast_amp >= 0.08;
    let (fa0, fb0) = if fast_valid {
        hann_fourier_coeffs(&y_hp, best_fast_p, 1.0)
    } else {
        (0.0, 0.0)
    };
    let (fa1, fb1) = if fast_valid {
        hann_fourier_coeffs(&y_hp, best_fast_p, 2.0)
    } else {
        (0.0, 0.0)
    };

    // 4) Schnellen PE abziehen -> Langsamen Schnecken-PE isolieren
    let w_fast = TAU / best_fast_p;
    let y_slow: Vec<(f64, f64)> = y_det
        .iter()
        .map(|&(t, y)| {
            if fast_valid {
                let fast_val = fa0 * (w_fast * t).sin()
                    + fb0 * (w_fast * t).cos()
                    + fa1 * (2.0 * w_fast * t).sin()
                    + fb1 * (2.0 * w_fast * t).cos();
                (t, y - fast_val)
            } else {
                (t, y)
            }
        })
        .collect();

    // Freie Schnecken-Periodensuche erst ab >= 1.15 Zyklen (verhindert 340s-Fehlfit bei kurzen Scans!)
    let mut slow_period = cur_slow_period;
    let mut slow_period_refined = false;
    let mut slow_snr = 0.0;

    if span >= (cur_slow_period * 1.15).max(520.0) {
        let mut s_amps = Vec::with_capacity(160);
        let mut best_sp = cur_slow_period;
        let mut best_sa = 0.0;
        let mut sp = 120.0;
        while sp <= 720.0 {
            let (sa, sb) = hann_fourier_coeffs(&y_slow, sp, 1.0);
            let amp = sa.hypot(sb);
            s_amps.push(amp);
            if amp > best_sa {
                best_sa = amp;
                best_sp = sp;
            }
            sp += 4.0;
        }
        let s_floor = median_f64(&mut s_amps).max(0.05);
        let mut fsp = (best_sp - 8.0).max(120.0);
        let fsp_end = (best_sp + 8.0).min(720.0);
        while fsp <= fsp_end {
            let (sa, sb) = hann_fourier_coeffs(&y_slow, fsp, 1.0);
            let amp = sa.hypot(sb);
            if amp > best_sa {
                best_sa = amp;
                best_sp = fsp;
            }
            fsp += 0.5;
        }
        slow_snr = best_sa / s_floor;
        if slow_snr >= 2.0 && best_sa >= 0.25 {
            slow_period = best_sp;
            slow_period_refined = true;
        }
    }

    let slow_fitted = span >= slow_period * 0.75;
    let (sa0, sb0, sa1, sb1) = if slow_fitted {
        let (a0, b0) = hann_fourier_coeffs(&y_slow, slow_period, 1.0);
        let (a1, b1) = hann_fourier_coeffs(&y_slow, slow_period, 2.0);
        (
            a0.clamp(-14.0, 14.0),
            b0.clamp(-14.0, 14.0),
            a1.clamp(-6.0, 6.0),
            b1.clamp(-6.0, 6.0),
        )
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };

    // 5) Phasen-gefaltete Empirical-PEC-Tabelle (erfasst nicht-sinusförmige Zahnlücken-Fehler)
    let empirical_table = if slow_fitted && span >= slow_period * 1.4 {
        let w_slow = TAU / slow_period;
        let mut bin_sum = vec![0.0_f64; EMP_BINS];
        let mut bin_cnt = vec![0u32; EMP_BINS];

        for &(t, y) in &y_slow {
            let harm = sa0 * (w_slow * t).sin()
                + sb0 * (w_slow * t).cos()
                + sa1 * (2.0 * w_slow * t).sin()
                + sb1 * (2.0 * w_slow * t).cos();
            let res = (y - harm).clamp(-4.0, 4.0);
            let ph = t.rem_euclid(slow_period) / slow_period;
            let idx = ((ph * EMP_BINS as f64) as usize) % EMP_BINS;
            bin_sum[idx] += res;
            bin_cnt[idx] += 1;
        }

        let filled = bin_cnt.iter().filter(|&&c| c >= 2).count();
        if filled >= (EMP_BINS * 85) / 100 {
            let mut tbl = vec![0.0_f64; EMP_BINS];
            for i in 0..EMP_BINS {
                if bin_cnt[i] > 0 {
                    tbl[i] = bin_sum[i] / bin_cnt[i] as f64;
                }
            }
            // Leere Einzel-Bins zirkulär auffüllen
            for i in 0..EMP_BINS {
                if bin_cnt[i] == 0 {
                    let prev = (i + EMP_BINS - 1) % EMP_BINS;
                    let next = (i + 1) % EMP_BINS;
                    tbl[i] = 0.5 * (tbl[prev] + tbl[next]);
                }
            }
            // Zweifache zirkuläre Glättung [0.25, 0.5, 0.25] gegen Rest-Rauschen
            for _ in 0..2 {
                let mut sm = vec![0.0_f64; EMP_BINS];
                for i in 0..EMP_BINS {
                    let prev = (i + EMP_BINS - 1) % EMP_BINS;
                    let next = (i + 1) % EMP_BINS;
                    sm[i] = 0.25 * tbl[prev] + 0.50 * tbl[i] + 0.25 * tbl[next];
                }
                tbl = sm;
            }
            // Mittelwertfrei & begrenzt halten
            let mean_tbl = tbl.iter().sum::<f64>() / EMP_BINS as f64;
            for v in &mut tbl {
                *v = (*v - mean_tbl).clamp(-3.0, 3.0);
            }
            Some(tbl)
        } else {
            None
        }
    } else {
        None
    };

    Some(RefinedModel {
        fast_period_s: best_fast_p,
        fast_valid,
        fast_snr,
        fast_a: [fa0.clamp(-3.5, 3.5), fa1.clamp(-2.0, 2.0)],
        fast_b: [fb0.clamp(-3.5, 3.5), fb1.clamp(-2.0, 2.0)],
        slow_period_s: slow_period,
        slow_period_refined,
        slow_fitted,
        slow_snr,
        slow_a: [sa0, sa1],
        slow_b: [sb0, sb1],
        empirical_table,
        span_minutes: span / 60.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_relock_recovers_shifted_worm_phase_after_slew() {
        let mut ppec = AdaptivePpec::new(12.2, 480.0);
        let true_curve = |t: f64| -> f64 {
            let w_slow = TAU / 480.0;
            let w_fast = TAU / 12.2;
            6.0 * (w_slow * t + 0.4).sin()
                + 2.2 * (2.0 * w_slow * t - 0.8).cos()
                + 0.7 * (w_fast * t + 0.2).sin()
        };

        // 1) Einmaliges Einlernen über ~1.5 Schneckenperioden (720 s @ 1 Hz)
        let mut init_samples = Vec::new();
        for sec in 0..720 {
            let t = sec as f64;
            init_samples.push((t, true_curve(t)));
        }
        ppec.seed_from_unguided(&init_samples, true, true);
        assert!(ppec.has_mount_signature(), "Signatur sollte nach Erst-Scan gespeichert sein");

        // 2) Simulierter Schwenk: Schneckenwelle springt mechanisch um +173.0 Sekunden!
        let slew_end_t = 760.0;
        let true_phase_shift = 173.0;
        ppec.notify_slew_finished(slew_end_t);
        assert!(ppec.is_relocking());

        // 3) Post-Slew Sidereal-Beobachtung: Argus schaut ab t=760s zu
        let base_y = true_curve(slew_end_t + true_phase_shift);
        let mut locked_at = None;
        for step in 0..120 {
            let t = slew_end_t + step as f64;
            let meas_ra = true_curve(t + true_phase_shift) - base_y;
            if ppec.feed_relock_sample(t, meas_ra) {
                locked_at = Some(step);
                break;
            }
        }

        let st = ppec.relock_status();
        assert!(
            locked_at.is_some(),
            "Phase-Re-Lock hätte einrasten müssen (Status: {:?})",
            st
        );
        // Zirkuläre Phasen-Differenz modulo 480 s prüfen
        let diff = (st.best_shift_s - true_phase_shift)
            .rem_euclid(480.0)
            .min((true_phase_shift - st.best_shift_s).rem_euclid(480.0));
        assert!(
            diff < 8.0,
            "Gefundener Phasenversatz {:.1}s weicht zu stark von {:.1}s ab (diff={:.1}s, lock nach {:?}s)",
            st.best_shift_s,
            true_phase_shift,
            diff,
            locked_at
        );
        assert!(
            locked_at.unwrap() <= 25,
            "Schnell-Re-Lock sollte in <= 25 s einrasten (brauchte {:?} s)",
            locked_at
        );
    }

    /// Profil aus einer früheren Sitzung: Kurve bekannt, Phase unbekannt. Beim Guiding-Start
    /// startet die Phasensuche ohne Schwenk und rastet auf der verschobenen Schnecke ein.
    #[test]
    fn imported_profile_relocks_phase_at_guiding_start() {
        let p_slow = 480.0;
        let curve = |t: f64| -> f64 {
            6.0 * (TAU / p_slow * t + 0.4).sin() + 2.2 * (2.0 * TAU / p_slow * t - 0.8).cos()
        };
        let mut first = AdaptivePpec::new(12.2, p_slow);
        let init: Vec<(f64, f64)> = (0..720).map(|s| (s as f64, curve(s as f64))).collect();
        first.seed_from_unguided(&init, true, true);
        assert!(first.has_mount_signature());
        let prof = first.export_profile("test", 7.5, 300.0, 0.0, &[]);
        assert!(prof.has_pe_curve());

        // Neue Sitzung: Uhr beginnt bei 0, die Schnecke steht an einer unbekannten Stelle.
        // An manchen Stellen ist die Kurve über 45 s fast gerade, dann darf die Suche ohne
        // Ergebnis enden; sie wird beim nächsten Guiding-Start wiederholt.
        let mut locked_count = 0;
        for &shift in &[40.0, 173.0, 291.0, 400.0] {
            let mut ppec = AdaptivePpec::new(12.2, p_slow);
            assert!(ppec.is_fresh());
            assert!(!ppec.begin_relock_if_phase_unknown(0.0), "ohne Profil keine Phasensuche");
            ppec.import_profile(&prof);
            assert!(!ppec.is_fresh());
            assert!(ppec.begin_relock_if_phase_unknown(5.0));
            assert!(ppec.is_relocking());
            assert!(!ppec.begin_relock_if_phase_unknown(6.0), "läuft schon");

            let t0 = 5.0;
            let base = curve(t0 + shift);
            let mut finished = false;
            for step in 0..60 {
                let t = t0 + step as f64;
                if ppec.feed_relock_sample(t, curve(t + shift) - base) {
                    finished = true;
                    break;
                }
            }
            assert!(finished, "Suche muss nach spätestens 45 s enden");
            let st = ppec.relock_status();
            if st.phase == RelockPhase::Locked {
                locked_count += 1;
                let diff = (st.best_shift_s - shift)
                    .rem_euclid(p_slow)
                    .min((shift - st.best_shift_s).rem_euclid(p_slow));
                assert!(diff < 8.0, "falsche Phase eingerastet: {diff:.1} s bei {shift} s");
                // Phase bekannt: ein weiterer Guiding-Start sucht nicht erneut
                assert!(!ppec.begin_relock_if_phase_unknown(100.0));
            } else {
                assert!(ppec.begin_relock_if_phase_unknown(100.0), "ohne Ergebnis erneut suchen");
            }
        }
        assert!(locked_count >= 2, "nur {locked_count} von 4 Stellungen eingerastet");
    }

    #[test]
    fn auto_profile_roundtrip_checks_key() {
        let dir = std::env::temp_dir().join(format!("argus_auto_prof_{}", std::process::id()));
        let dir_s = dir.to_string_lossy().to_string();
        let key = "ASCOM: EQ6-R Pro";
        let mut prof = AdaptivePpec::new(12.0, 480.0).export_profile(
            &MountProfile::auto_name(key),
            7.5,
            420.0,
            0.0,
            &[],
        );
        prof.mount_key = key.into();
        assert!(!prof.has_pe_curve(), "frischer PPEC hat keine Kurve");
        prof.save(&dir_s).unwrap();
        let back = MountProfile::load_auto(&dir_s, key).expect("Profil fehlt");
        assert_eq!(back.dec_backlash_ms, 420.0);
        // Anderer Name, gleicher Dateiname nach dem Bereinigen (" " und "/" werden beide "_")
        assert!(MountProfile::load_auto(&dir_s, "ASCOM: EQ6-R/Pro").is_none());
        assert!(MountProfile::load_auto(&dir_s, "INDI: EQ6-R Pro").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Deterministischer Gauß-Generator (LCG + Box-Muller), damit Tests ohne `rand` reproduzierbar bleiben.
    struct TestRng(u64);
    impl TestRng {
        fn uniform(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f64 {
            let u1 = self.uniform();
            let u2 = self.uniform();
            (-2.0 * u1.ln()).sqrt() * (TAU * u2).cos()
        }
    }

    /// Ergebnis eines simulierten Schwenks: (eingerastet?, |Phasenfehler| s,
    /// RMS(Modell − Wahrheit) / RMS(Wahrheit) über die 240 s nach dem Lock).
    fn simulate_noisy_relock(seed: u64, cos_new: f64, drift_as_s: f64, seeing_as: f64) -> (bool, f64, f64) {
        let mut rng = TestRng(seed);
        let p_slow = 480.0;
        let p_fast = 12.2;
        let ph1 = rng.uniform() * TAU;
        let ph2 = rng.uniform() * TAU;
        let curve = move |t: f64| -> f64 {
            5.0 * (TAU / p_slow * t + ph1).sin()
                + 1.6 * (2.0 * TAU / p_slow * t + ph2).cos()
                + 0.6 * (TAU / p_fast * t + 0.3).sin()
        };

        // Einlernen bei Dec 0° (cos = 1) über 1.5 Schneckenperioden, 2-s-Frames, mit Seeing
        let mut ppec = AdaptivePpec::new(p_fast, p_slow);
        ppec.set_declination_deg(Some(0.0));
        let init: Vec<(f64, f64)> = (0..360)
            .map(|i| {
                let t = i as f64 * 2.0;
                (t, curve(t) + seeing_as * rng.gauss())
            })
            .collect();
        ppec.seed_from_unguided(&init, true, true);
        if !ppec.has_mount_signature() {
            return (false, f64::NAN, f64::NAN);
        }

        // Schwenk: neue Deklination, Schneckenphase springt zufällig
        let shift = rng.uniform() * p_slow;
        let slew_end = 800.0;
        ppec.set_declination_deg(Some(cos_new.clamp(-1.0, 1.0).acos().to_degrees()));
        ppec.notify_slew_finished(slew_end);
        let truth = |t: f64| cos_new * curve(t + shift);
        let y0 = truth(slew_end);
        let mut t_lock = None;
        for i in 0..40 {
            let t = slew_end + i as f64 * 2.0;
            let y = truth(t) - y0 + drift_as_s * (t - slew_end) + seeing_as * rng.gauss();
            if ppec.feed_relock_sample(t, y) {
                t_lock = Some(t);
                break;
            }
        }
        let st = ppec.relock_status();
        let Some(t_lock) = t_lock else {
            return (false, f64::NAN, f64::NAN);
        };
        if st.phase != RelockPhase::Locked {
            // Sauberer Abbruch ohne Lock = kein Schaden (PPEC lernt live neu)
            return (false, f64::NAN, 0.0);
        }
        let d = (st.best_shift_s - shift).rem_euclid(p_slow);
        let phase_err = d.min(p_slow - d);

        // Vergleich der vorhergesagten PE-Kurve (DC-frei) mit der Wahrheit
        let ts: Vec<f64> = (0..240).map(|k| t_lock + k as f64).collect();
        let m: Vec<f64> = ts.iter().map(|&t| ppec.eval_periodic(t)).collect();
        let g: Vec<f64> = ts.iter().map(|&t| truth(t)).collect();
        let mm = m.iter().sum::<f64>() / m.len() as f64;
        let gm = g.iter().sum::<f64>() / g.len() as f64;
        let err = m
            .iter()
            .zip(&g)
            .map(|(a, b)| ((a - mm) - (b - gm)).powi(2))
            .sum::<f64>();
        let base = g.iter().map(|b| (b - gm).powi(2)).sum::<f64>();
        (true, phase_err, (err / base.max(1e-9)).sqrt())
    }

    /// Statistik über viele zufällige Schwenks mit Seeing, RA-Drift und Deklinationswechsel.
    /// `cargo test --lib relock_monte_carlo -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn relock_monte_carlo_report() {
        for &(cos_new, drift, seeing) in &[
            (1.0, 0.0, 0.35),
            (0.6, 0.0, 0.35),
            (1.0, 0.02, 0.35),
            (0.6, 0.02, 0.6),
        ] {
            let (mut locked, mut good, mut harmful) = (0, 0, 0);
            let mut ratios = Vec::new();
            let runs = 200;
            for seed in 0..runs {
                let (l, pe, ratio) = simulate_noisy_relock(seed * 7919 + 13, cos_new, drift, seeing);
                if l {
                    locked += 1;
                    if pe < 20.0 {
                        good += 1;
                    }
                }
                if ratio.is_finite() {
                    if ratio > 1.0 {
                        harmful += 1;
                    }
                    ratios.push(ratio);
                }
            }
            ratios.sort_by(|a, b| a.total_cmp(b));
            let med = ratios.get(ratios.len() / 2).copied().unwrap_or(f64::NAN);
            let p90 = ratios.get(ratios.len() * 9 / 10).copied().unwrap_or(f64::NAN);
            println!(
                "cos={cos_new:.1} drift={drift:.2}\"/s seeing={seeing:.2}\": locked {locked}/{runs}, phase<20s {good}, \
                 schädlich(>100%) {harmful}, Restfehler median {:.0}% p90 {:.0}%",
                med * 100.0,
                p90 * 100.0
            );
        }
    }

    /// Regressionsschutz: Mit realistischem Seeing und Drift darf ein Lock die PE höchstens selten
    /// verschlimmern (falsche Phase => PPEC drückt dauerhaft gegen die Montierung).
    #[test]
    fn noisy_relock_rarely_locks_onto_wrong_phase() {
        let runs = 60;
        let mut harmful = 0;
        for seed in 0..runs {
            let (_, _, ratio) = simulate_noisy_relock(seed * 104729 + 7, 0.7, 0.01, 0.35);
            if ratio.is_finite() && ratio > 1.0 {
                harmful += 1;
            }
        }
        assert!(
            harmful * 10 <= runs,
            "{harmful}/{runs} Re-Locks verschlimmern die PE (falsche Phase)"
        );
    }

    #[test]
    fn stale_background_result_from_before_slew_is_discarded() {
        let mut ppec = AdaptivePpec::new(12.2, 480.0);
        let curve = |t: f64| 5.0 * (TAU / 480.0 * t).sin() + 0.6 * (TAU / 12.2 * t).sin();
        let init: Vec<(f64, f64)> = (0..720).map(|s| (s as f64, curve(s as f64))).collect();
        ppec.seed_from_unguided(&init, true, true);

        // Analyse "läuft" noch, als der Schwenk endet: Ergebnis landet erst danach im Slot
        let pts = ppec.snapshot_bucket_points();
        let stale = run_background_analysis(&pts, 12.2, 480.0).expect("Analyse");
        let epoch_at_spawn = ppec.bg_epoch;
        ppec.notify_slew_finished(760.0);
        *ppec.bg_result.lock().unwrap() = Some((epoch_at_spawn, stale));

        assert!(ppec.poll_refinement().is_none(), "veraltetes Vor-Schwenk-Modell darf nicht übernommen werden");
        assert!(ppec.is_relocking());
    }

    #[test]
    fn sidereal_relock_keeps_open_loop_curve_continuous() {
        let mut ppec = AdaptivePpec::new(12.2, 480.0);
        let curve = |t: f64| 5.0 * (TAU / 480.0 * t).sin() + 0.6 * (TAU / 12.2 * t).sin();
        let init: Vec<(f64, f64)> = (0..720).map(|s| (s as f64, curve(s as f64))).collect();
        ppec.seed_from_unguided(&init, true, true);
        ppec.notify_slew_finished(760.0);

        // Sidereal-Modus: Montierung läuft frei, Stern wandert auf +3" weg
        let mut t = 760.0;
        let mut last_y = 0.0;
        while !ppec.feed_relock_sample(t, last_y) {
            t += 1.0;
            last_y = curve(t + 100.0) - curve(860.0) + 3.0;
        }
        // Danach normales Guiding: der Anker wird neu genullt (Messung springt auf 0),
        // die Open-Loop-Kurve im Puffer darf dabei aber NICHT springen.
        let before = ppec.buckets.back().map(|b| b.1 / b.2 as f64).unwrap();
        ppec.update_and_predict(t + 1.0, 1.0, 0.0, 0.0);
        ppec.update_and_predict(t + 2.0, 1.0, 0.05, 0.0);
        let after = ppec.buckets.back().map(|b| b.1 / b.2 as f64).unwrap();
        assert!(
            (after - before).abs() < 0.5,
            "Open-Loop-Kurve springt nach dem Re-Lock um {:.2}\"",
            after - before
        );
    }

    #[test]
    fn phase_relock_handles_declination_cos_scaling_fast() {
        // Testet einen Schwenk von Dec=0° (cos=1.0) auf Dec=60° (cos=0.5) bei reiner Sinus-PE!
        let mut ppec = AdaptivePpec::new(12.2, 480.0);
        let base_curve = |t: f64| -> f64 {
            let w_slow = TAU / 480.0;
            let w_fast = TAU / 12.2;
            4.5 * (w_slow * t).sin() + 0.65 * (w_fast * t).sin()
        };

        let init: Vec<(f64, f64)> = (0..600).map(|s| (s as f64, base_curve(s as f64))).collect();
        ppec.seed_from_unguided(&init, true, true);
        assert!(ppec.has_mount_signature());

        let slew_end_t = 650.0;
        let true_shift = 95.0;
        let cos_dec = 0.5; // Dec = 60°!
        ppec.notify_slew_finished(slew_end_t);

        let base_y = cos_dec * base_curve(slew_end_t + true_shift);
        let mut locked_at = None;
        for step in 0..60 {
            let t = slew_end_t + step as f64;
            let meas_ra = cos_dec * base_curve(t + true_shift) - base_y;
            if ppec.feed_relock_sample(t, meas_ra) {
                locked_at = Some(step);
                break;
            }
        }
        let st = ppec.relock_status();
        assert!(
            locked_at.is_some() && locked_at.unwrap() <= 45,
            "Dec=60° Re-Lock hätte <= 45 s einrasten müssen (got {:?}, st={:?})",
            locked_at,
            st
        );
        let diff = (st.best_shift_s - true_shift)
            .rem_euclid(480.0)
            .min((true_shift - st.best_shift_s).rem_euclid(480.0));
        assert!(
            diff < 12.0,
            "Dec=60° Phasenversatz {:.1}s weicht zu stark von {:.1}s ab (diff={:.1}s, lock={:?}s)",
            st.best_shift_s,
            true_shift,
            diff,
            locked_at
        );
    }
}