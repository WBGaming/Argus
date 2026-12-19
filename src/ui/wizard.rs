use crate::control::quick_cal::{
    cal_target_for_stars, longer_cal_pulse, BacklashClear, CalDir, CalSchedule, CalSegment, CalTrailPoint,
    ClearStep, CAL_SHORT_FRACTION,
};

/// Zielstrecke pro Achse (px), solange die App keine eigene setzt (entspricht `cal_target_px`)
const DEFAULT_CAL_TARGET_PX: f64 = 12.0;
/// Längster Kalibrier-Puls beim automatischen Verlängern (ms, Obergrenze des Reglers)
const CAL_RESTART_MAX_PULSE_MS: u32 = 2000;
/// Mindestbewegung pro Achse ("), darunter ist die Richtung nicht verlässlich
const CAL_MIN_AXIS_MOTION_AS: f64 = 2.0;
use crate::hardware::CameraFrame;
use crate::ui::i18n::{l10n, t};
use crate::vision::detector::DetectedStar;
use eframe::egui;
use std::collections::HashMap;
use std::f64::consts::TAU;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardPhase {
    Idle,
    HotPixels,
    Seeing,
    MountCal,
    PeriodicError,
    Done,
}

#[derive(Debug, Clone, Copy)]
pub struct WizardPulse {
    pub ra_dir: Option<u8>,  // 2 = East, 3 = West
    pub ra_ms: u32,
    pub dec_dir: Option<u8>, // 0 = North, 1 = South
    pub dec_ms: u32,
}

/// 2D-Transformationsmatrix von Sensor-Bogensekunden (dx, dy) in Montierungs-Achsen (RA, DEC)
/// inkl. Kamera-Rotation, OAG-Spiegelung, cos(Dec)-Skalierung und automatischem Meridian-Flip.
#[derive(Debug, Clone, Copy)]
pub struct CalibMatrix {
    pub east_unit: (f64, f64),
    pub north_unit: (f64, f64),
    pub cal_dec_deg: f64,
    pub cal_pier_side: i32,
    /// Rotator-Winkel (°) zum Zeitpunkt der Kalibrierung (für OAG-Rotator-Kompensation)
    pub cal_rotator_deg: f64,
    pub valid: bool,
}

impl Default for CalibMatrix {
    fn default() -> Self {
        Self {
            east_unit: (1.0, 0.0),
            north_unit: (0.0, 1.0),
            cal_dec_deg: 0.0,
            cal_pier_side: 0,
            cal_rotator_deg: 0.0,
            valid: false,
        }
    }
}

impl CalibMatrix {
    /// Wandelt Sensor-Versatz `(dx_as, dy_as)` in echte Montierungs-Ablage `(ra_as, dec_as)` um.
    pub fn sensor_to_mount(
        &self,
        dx_as: f64,
        dy_as: f64,
        cur_pier_side: i32,
        flip_active: bool,
    ) -> (f64, f64) {
        if !self.valid {
            let s = if flip_active && cur_pier_side != self.cal_pier_side {
                -1.0
            } else {
                1.0
            };
            return (dx_as * s, dy_as * s);
        }
        let (ex, ey) = self.east_unit;
        let (nx, ny) = self.north_unit;
        let det = ex * ny - ey * nx;
        if det.abs() < 0.25 {
            return (dx_as, dy_as);
        }
        let mut ra_as = (ny * dx_as - nx * dy_as) / det;
        let mut dec_as = (-ey * dx_as + ex * dy_as) / det;
        if flip_active && cur_pier_side != self.cal_pier_side {
            ra_as = -ra_as;
            dec_as = -dec_as;
        }
        (ra_as, dec_as)
    }

    /// Exakte Umkehrung von `sensor_to_mount`: wandelt Montierungs-Versatz `(ra_as, dec_as)`
    /// (z. B. für Differential-Flexure / Lock-Shift) zurück in Sensor-Bogensekunden `(dx_as, dy_as)`.
    pub fn mount_to_sensor(
        &self,
        mut ra_as: f64,
        mut dec_as: f64,
        cur_pier_side: i32,
        flip_active: bool,
    ) -> (f64, f64) {
        if flip_active && cur_pier_side != self.cal_pier_side {
            ra_as = -ra_as;
            dec_as = -dec_as;
        }
        if !self.valid {
            return (ra_as, dec_as);
        }
        let (ex, ey) = self.east_unit;
        let (nx, ny) = self.north_unit;
        (ra_as * ex + dec_as * nx, ra_as * ey + dec_as * ny)
    }

    /// Skalierungsfaktor für RA-Pulse bei anderer Deklination als während der Kalibrierung.
    pub fn ra_cos_dec_scale(&self, cur_dec_deg: f64) -> f64 {
        let c_cal = self.cal_dec_deg.to_radians().cos().abs().max(0.1);
        let c_now = cur_dec_deg.to_radians().cos().abs().max(0.1);
        (c_cal / c_now).clamp(0.4, 4.0)
    }

    /// Dreht die Kalibrierungs-Basisvektoren (`east_unit`, `north_unit`) exakt um die
    /// Rotator-Winkeländerung `Δθ = ±(cur_rotator_deg - cal_rotator_deg)` für OAG-Setups,
    /// bei denen die Guide-Kamera hinter dem Rotator mitdreht.
    pub fn rotated_for_oag(&self, cur_rotator_deg: f64, reverse_sign: bool) -> Self {
        let sign = if reverse_sign { -1.0 } else { 1.0 };
        let delta_deg = (cur_rotator_deg - self.cal_rotator_deg) * sign;
        if delta_deg.abs() < 1e-4 {
            return *self;
        }
        let (s, c) = delta_deg.to_radians().sin_cos();
        let rot = |(x, y): (f64, f64)| (x * c - y * s, x * s + y * c);
        let mut out = *self;
        out.east_unit = rot(self.east_unit);
        out.north_unit = rot(self.north_unit);
        out
    }
}

#[derive(Debug, Clone)]
pub struct CalibrationReport {
    pub hot_pixels: Vec<(usize, usize)>,
    pub seeing_jitter_arcsec: f64,
    pub seeing_label: String,
    pub rec_min_move_arcsec: f64,
    pub rec_aggression_ra: f64,
    pub rec_aggression_dec: f64,
    pub measured_guide_rate_as_s: f64,
    pub camera_angle_deg: f64,
    pub dec_backlash_ms: f64,
    pub matrix: CalibMatrix,
    pub fast_pe_period_s: f64,
    pub fast_pe_amp_arcsec: f64,
    pub fast_pe_snr: f64,
    pub fast_pe_valid: bool,
    pub slow_pe_period_s: f64,
    pub slow_pe_amp_arcsec: f64,
    pub slow_pe_valid: bool,
    pub pe_samples: Vec<(f64, f64)>,
    /// Unguided DEC-Verlauf (t_s, dec_as) aus Phase 4 zur Polfehler-Bestimmung
    pub dec_samples: Vec<(f64, f64)>,
    /// Gemessene lineare DEC-Drift ("/min) während des unkorrigierten Scans
    pub dec_drift_arcsec_min: f64,
    /// Geschätzter Mindest-Polfehler in Bogenminuten (Scheiner: |DEC-Drift| / 0.2625)
    pub pa_error_arcmin: f64,
    /// Sterngeschwindigkeit während der RA-Pulse (px/s), Ost- gegen Westfahrt verrechnet, damit eine
    /// gleichmäßige Drift herausfällt (0 = nicht gemessen). Für die Brennweiten-Prüfung.
    pub cal_ra_px_per_s: f64,
    /// Sterngeschwindigkeit während der DEC-Nord-Pulse (px/s, ohne Driftkorrektur; 0 = nicht gemessen).
    pub cal_dec_px_per_s: f64,
    /// DEC-Spiel vor der Nord-Messung freigeräumt (false: Grenze erreicht, ohne dass sich die Sterne bewegten).
    pub dec_clear_ok: bool,
    /// Dafür gesendete Pulszeit nach Nord (ms).
    pub dec_clear_ms: f64,
    /// Zurückgelegte Strecke der Kalibrierung pro Achse (px, RA Ost gegen West verrechnet)
    pub cal_ra_dist_px: f64,
    pub cal_dec_dist_px: f64,
    /// Gesendete Kalibrier-Pulse nach Ost bzw. Nord (nach Zielstrecke bestimmt)
    pub cal_ra_pulses: usize,
    pub cal_dec_pulses: usize,
}

impl Default for CalibrationReport {
    fn default() -> Self {
        Self {
            hot_pixels: Vec::new(),
            seeing_jitter_arcsec: 0.0,
            seeing_label: t("Not measured yet", "Noch nicht gemessen").into(),
            rec_min_move_arcsec: 0.15,
            rec_aggression_ra: 0.60,
            rec_aggression_dec: 0.55,
            measured_guide_rate_as_s: 7.5,
            camera_angle_deg: 0.0,
            dec_backlash_ms: 0.0,
            matrix: CalibMatrix::default(),
            fast_pe_period_s: 12.2,
            fast_pe_amp_arcsec: 0.0,
            fast_pe_snr: 0.0,
            fast_pe_valid: false,
            slow_pe_period_s: 480.0,
            slow_pe_amp_arcsec: 0.0,
            slow_pe_valid: true,
            pe_samples: Vec::new(),
            dec_samples: Vec::new(),
            dec_drift_arcsec_min: 0.0,
            pa_error_arcmin: 0.0,
            cal_ra_px_per_s: 0.0,
            cal_dec_px_per_s: 0.0,
            dec_clear_ok: true,
            dec_clear_ms: 0.0,
            cal_ra_dist_px: 0.0,
            cal_dec_dist_px: 0.0,
            cal_ra_pulses: 0,
            cal_dec_pulses: 0,
        }
    }
}

pub struct CalibrationWizard {
    pub phase: WizardPhase,
    pub report: CalibrationReport,
    pub pe_scan_duration_s: f64,
    pub cal_pulse_ms: u32,
    /// Zielstrecke pro Achse (px); die App setzt sie vor dem Start aus den Kalibrier-Optionen
    pub cal_target_px: f64,
    pub status_msg: String,
    /// Ergebnisse übernehmen; wird nach erfolgreichem Abschluss automatisch gesetzt (wie PHD2)
    pub apply_requested: bool,
    /// "Guiding starten" nach der Kalibrierung geklickt
    pub guide_requested: bool,
    /// "Kalibrierung starten" geklickt: die App entscheidet über den Schwenk und startet dann
    pub start_requested: bool,
    pub flip_requested: bool,

    // Phase 1: Hotpixel
    hp_frames_target: usize,
    hp_frames_done: usize,
    hp_counts: HashMap<(usize, usize), usize>,

    // Phase 2: Seeing (Multi-Star)
    seeing_target: usize,
    seeing_anchors: Vec<(f32, f32)>,
    seeing_prev_med: Option<(f64, f64)>,
    seeing_deltas: Vec<(f64, f64)>,

    // Phase 3: Multi-Star 2D-Montierungs-Kalibrierung (Ost -> West -> Nord -> Süd)
    cal_schedule: CalSchedule,
    cal_anchors: Vec<(f32, f32)>,
    cal_prev_med: Option<(f64, f64)>,
    cal_east_vec: (f64, f64),
    cal_west_vec: (f64, f64),
    cal_north_vec: (f64, f64),
    cal_south_vec: (f64, f64),
    /// Freiräumen des DEC-Spiels vor dem ersten Nord-Puls (läuft, bzw. schon erledigt)
    cal_clear: Option<BacklashClear>,
    cal_clear_done: bool,
    /// Messpunkte der Achsen-Kalibrierung (px, Median-Verschiebung relativ zum Start)
    cal_trail: Vec<CalTrailPoint>,

    // Phase 4: Periodenfehler (fixe Mindestdauer + adaptives Konvergenz-Lernen)
    pub pe_auto_extend: bool,
    pub pe_max_duration_s: f64,
    pub pe_elapsed_s: f64,
    pub pe_confidence: f32,
    pub pe_stability_note: String,
    pe_start_t_s: Option<f64>,
    pe_anchors: Vec<(f32, f32)>,
    /// Letzte gemessene Ablage der PE-Ankersterne (px). Die Montierung läuft in Phase 4 ungeführt,
    /// bei starkem Polfehler wandern die Sterne weit: gesucht wird um Anker + letzte Ablage.
    pe_last_shift: (f64, f64),
    pe_last_check_s: f64,
    pe_prev_fast_p: f64,
    pe_prev_fast_amp: f64,
    pe_prev_slow_amp: f64,
    pe_stable_checks: usize,
}

fn median_f64(vals: &mut [f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let m = vals.len() / 2;
    if vals.len() % 2 == 1 {
        Some(vals[m])
    } else {
        Some(0.5 * (vals[m - 1] + vals[m]))
    }
}

impl CalibrationWizard {
    pub fn new() -> Self {
        Self {
            phase: WizardPhase::Idle,
            report: CalibrationReport::default(),
            pe_scan_duration_s: 120.0,
            cal_pulse_ms: 450,
            cal_target_px: DEFAULT_CAL_TARGET_PX,
            status_msg: t(
                "Ready. Connect camera & mount, check the calibration position, then start.",
                "Bereit. Kamera & Montierung verbinden, Kalibrier-Position prüfen, dann starten.",
            )
            .into(),
            apply_requested: false,
            guide_requested: false,
            start_requested: false,
            flip_requested: false,
            hp_frames_target: 12,
            hp_frames_done: 0,
            hp_counts: HashMap::new(),
            seeing_target: 20,
            seeing_anchors: Vec::new(),
            seeing_prev_med: None,
            seeing_deltas: Vec::new(),
            cal_schedule: CalSchedule::new(DEFAULT_CAL_TARGET_PX),
            cal_anchors: Vec::new(),
            cal_prev_med: None,
            cal_east_vec: (0.0, 0.0),
            cal_west_vec: (0.0, 0.0),
            cal_north_vec: (0.0, 0.0),
            cal_south_vec: (0.0, 0.0),
            cal_clear: None,
            cal_clear_done: false,
            cal_trail: Vec::new(),
            pe_auto_extend: true,
            pe_max_duration_s: 600.0,
            pe_elapsed_s: 0.0,
            pe_confidence: 0.0,
            pe_stability_note: String::new(),
            pe_start_t_s: None,
            pe_anchors: Vec::new(),
            pe_last_shift: (0.0, 0.0),
            pe_last_check_s: 0.0,
            pe_prev_fast_p: 0.0,
            pe_prev_fast_amp: 0.0,
            pe_prev_slow_amp: 0.0,
            pe_stable_checks: 0,
        }
    }

    pub fn is_running(&self) -> bool {
        !matches!(self.phase, WizardPhase::Idle | WizardPhase::Done)
    }

    pub fn is_scanning_hotpixels(&self) -> bool {
        self.phase == WizardPhase::HotPixels
    }

    /// Läuft gerade die Achsen-Kalibrierung (Phase 3)?
    pub fn is_calibrating_axes(&self) -> bool {
        self.phase == WizardPhase::MountCal
    }

    /// Startposition des hellsten Ankersterns der Achsen-Kalibrierung (px).
    pub fn cal_star(&self) -> Option<(f32, f32)> {
        self.cal_anchors.first().copied()
    }

    /// Messpunkte der Achsen-Kalibrierung (px relativ zum Start).
    pub fn cal_trail(&self) -> &[CalTrailPoint] {
        &self.cal_trail
    }

    /// Gemessene Ost- und Nord-Strecke (px), sobald die Achsen-Kalibrierung fertig ist.
    pub fn cal_axes_px(&self) -> Option<((f64, f64), (f64, f64))> {
        (!self.cal_trail.is_empty()
            && matches!(self.phase, WizardPhase::PeriodicError | WizardPhase::Done))
        .then_some((self.cal_east_vec, self.cal_north_vec))
    }

    pub fn start(&mut self) {
        self.phase = WizardPhase::HotPixels;
        self.apply_requested = false;
        self.guide_requested = false;
        self.hp_frames_done = 0;
        self.hp_counts.clear();
        self.seeing_anchors.clear();
        self.seeing_prev_med = None;
        self.seeing_deltas.clear();
        self.reset_mount_cal();
        self.pe_start_t_s = None;
        self.pe_elapsed_s = 0.0;
        self.pe_confidence = 0.0;
        self.pe_stability_note.clear();
        self.pe_last_check_s = 0.0;
        self.pe_prev_fast_p = 0.0;
        self.pe_prev_fast_amp = 0.0;
        self.pe_prev_slow_amp = 0.0;
        self.pe_stable_checks = 0;
        self.pe_anchors.clear();
        self.pe_last_shift = (0.0, 0.0);
        self.report.pe_samples.clear();
        self.report.dec_samples.clear();
        self.status_msg = t(
            "Phase 1/4: Scanning static hot pixels (12 frames)...",
            "Phase 1/4: Suche statische Hotpixel (12 Bilder)...",
        )
        .into();
    }

    /// Achsen-Kalibrierung auf Anfang (auch für den Neustart mit längeren Pulsen).
    fn reset_mount_cal(&mut self) {
        self.cal_schedule = CalSchedule::new(self.cal_target_px);
        self.cal_anchors.clear();
        self.cal_prev_med = None;
        self.cal_east_vec = (0.0, 0.0);
        self.cal_west_vec = (0.0, 0.0);
        self.cal_north_vec = (0.0, 0.0);
        self.cal_south_vec = (0.0, 0.0);
        self.cal_clear = None;
        self.cal_clear_done = false;
        self.cal_trail.clear();
        self.report.dec_clear_ok = true;
        self.report.dec_clear_ms = 0.0;
    }

    /// Zielstrecke der laufenden bzw. letzten Achsen-Kalibrierung (px, an die Sternzahl angepasst).
    pub fn cal_target_now(&self) -> f64 {
        self.cal_schedule.target()
    }

    pub fn abort(&mut self) {
        self.phase = WizardPhase::Idle;
        self.status_msg = t("Wizard cancelled.", "Assistent abgebrochen.").into();
    }

    pub fn clean_hot_pixels(&self, frame: &mut CameraFrame) {
        if self.report.hot_pixels.is_empty() {
            return;
        }
        let w = frame.width;
        let h = frame.height;
        for &(x, y) in &self.report.hot_pixels {
            if x > 0 && x + 1 < w && y > 0 && y + 1 < h {
                let mut nb = [
                    frame.pixels[(y - 1) * w + x],
                    frame.pixels[(y + 1) * w + x],
                    frame.pixels[y * w + (x - 1)],
                    frame.pixels[y * w + (x + 1)],
                ];
                nb.sort_unstable();
                frame.pixels[y * w + x] = ((nb[1] as u32 + nb[2] as u32) / 2) as u16;
            }
        }
    }

    pub fn on_frame(
        &mut self,
        frame: &CameraFrame,
        stars: &[DetectedStar],
        plate_scale: f64,
        master_clock: Instant,
        mount_dec_deg: f64,
        mount_pier_side: i32,
    ) -> Option<WizardPulse> {
        match self.phase {
            WizardPhase::HotPixels => {
                self.step_hotpixels(frame);
                None
            }
            WizardPhase::Seeing => {
                self.step_seeing(stars, plate_scale);
                None
            }
            WizardPhase::MountCal => {
                self.step_mount_cal(stars, plate_scale, mount_dec_deg, mount_pier_side)
            }
            WizardPhase::PeriodicError => {
                self.step_periodic_error(stars, plate_scale, master_clock, mount_pier_side);
                None
            }
            WizardPhase::Idle | WizardPhase::Done => None,
        }
    }

    fn nearest_star(
        stars: &[DetectedStar],
        target: (f32, f32),
        max_dist: f32,
    ) -> Option<(f32, f32)> {
        stars
            .iter()
            .map(|s| (s, (s.x - target.0).hypot(s.y - target.1)))
            .filter(|&(_, d)| d <= max_dist)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(s, _)| (s.x, s.y))
    }

    /// Median-Verschiebung der Ankersterne. Gesucht wird jeweils um `Anker + predicted`
    /// (letzte bekannte Verschiebung), damit driftende Sterne nicht aus dem Suchradius laufen.
    fn multi_star_median_shift(
        anchors: &[(f32, f32)],
        stars: &[DetectedStar],
        max_dist: f32,
        predicted: (f64, f64),
    ) -> Option<(f64, f64)> {
        let mut dxs = Vec::with_capacity(anchors.len());
        let mut dys = Vec::with_capacity(anchors.len());
        let (px, py) = (predicted.0 as f32, predicted.1 as f32);
        for &a in anchors {
            if let Some((sx, sy)) = Self::nearest_star(stars, (a.0 + px, a.1 + py), max_dist) {
                dxs.push((sx - a.0) as f64);
                dys.push((sy - a.1) as f64);
            }
        }
        if dxs.is_empty() {
            return None;
        }
        Some((median_f64(&mut dxs)?, median_f64(&mut dys)?))
    }

    fn step_hotpixels(&mut self, frame: &CameraFrame) {
        let w = frame.width;
        let h = frame.height;
        if w < 10 || h < 10 {
            return;
        }

        let mut sample = Vec::with_capacity(4096);
        let step = (frame.pixels.len() / 4096).max(1);
        for &v in frame.pixels.iter().step_by(step) {
            sample.push(v);
        }
        sample.sort_unstable();
        let med = sample[sample.len() / 2] as f32;
        let mut devs: Vec<f32> = sample.iter().map(|&v| (v as f32 - med).abs()).collect();
        devs.sort_by(|a, b| a.total_cmp(b));
        let mad = (devs[devs.len() / 2] * 1.4826).max(2.0);
        let thresh = med + 7.0 * mad;

        for y in 1..(h - 1) {
            let row = y * w;
            for x in 1..(w - 1) {
                let v = frame.pixels[row + x] as f32;
                if v > thresh {
                    let n_max = frame.pixels[(y - 1) * w + x]
                        .max(frame.pixels[(y + 1) * w + x])
                        .max(frame.pixels[row + x - 1])
                        .max(frame.pixels[row + x + 1]) as f32;
                    if v > n_max * 1.55 + 4.0 * mad {
                        *self.hp_counts.entry((x, y)).or_insert(0) += 1;
                    }
                }
            }
        }

        self.hp_frames_done += 1;
        self.status_msg = l10n!(
            "Phase 1/4: Hot-pixel scan ({}/{})",
            "Phase 1/4: Hotpixel-Scan ({}/{})",
            self.hp_frames_done,
            self.hp_frames_target,
        );

        if self.hp_frames_done >= self.hp_frames_target {
            let min_hits = self.hp_frames_target.saturating_sub(1).max(1);
            let mut persistent: Vec<(usize, usize)> = self
                .hp_counts
                .iter()
                .filter_map(|(&pos, &cnt)| if cnt >= min_hits { Some(pos) } else { None })
                .collect();
            persistent.sort_unstable();
            self.report.hot_pixels = persistent;

            self.phase = WizardPhase::Seeing;
            self.seeing_anchors.clear();
            self.seeing_prev_med = None;
            self.seeing_deltas.clear();
            self.status_msg = l10n!(
                "Phase 2/4: {} permanent hot pixels found. Measuring seeing...",
                "Phase 2/4: {} permanente Hotpixel gefunden. Messe Seeing...",
                self.report.hot_pixels.len(),
            );
        }
    }

    fn step_seeing(&mut self, stars: &[DetectedStar], plate_scale: f64) {
        if self.seeing_anchors.is_empty() {
            if stars.is_empty() {
                return;
            }
            self.seeing_anchors = stars.iter().take(16).map(|s| (s.x, s.y)).collect();
            self.seeing_prev_med = Some((0.0, 0.0));
            return;
        }

        let Some(cur) = Self::multi_star_median_shift(
            &self.seeing_anchors,
            stars,
            20.0,
            self.seeing_prev_med.unwrap_or((0.0, 0.0)),
        ) else {
            return;
        };

        if let Some(prev) = self.seeing_prev_med {
            let dx = (cur.0 - prev.0) * plate_scale;
            let dy = (cur.1 - prev.1) * plate_scale;
            self.seeing_deltas.push((dx, dy));
        }
        self.seeing_prev_med = Some(cur);

        self.status_msg = l10n!(
            "Phase 2/4: Seeing analysis ({}/{})",
            "Phase 2/4: Seeing-Analyse ({}/{})",
            self.seeing_deltas.len(),
            self.seeing_target,
        );

        if self.seeing_deltas.len() >= self.seeing_target {
            let n = self.seeing_deltas.len() as f64;
            let mx = self.seeing_deltas.iter().map(|d| d.0).sum::<f64>() / n;
            let my = self.seeing_deltas.iter().map(|d| d.1).sum::<f64>() / n;
            let var = self
                .seeing_deltas
                .iter()
                .map(|d| (d.0 - mx).powi(2) + (d.1 - my).powi(2))
                .sum::<f64>()
                / (2.0 * n);
            let jitter_as = (var.sqrt() / std::f64::consts::SQRT_2).clamp(0.05, 2.0);

            self.report.seeing_jitter_arcsec = jitter_as;
            if jitter_as < 0.20 {
                self.report.seeing_label = t("Good (calm air)", "Gut (ruhige Luft)").into();
                self.report.rec_min_move_arcsec = 0.08;
                self.report.rec_aggression_ra = 0.65;
                self.report.rec_aggression_dec = 0.60;
            } else if jitter_as < 0.40 {
                self.report.seeing_label = t("Moderate (average seeing)", "Mittel (normales Seeing)").into();
                self.report.rec_min_move_arcsec = (jitter_as * 0.50).clamp(0.12, 0.22);
                self.report.rec_aggression_ra = 0.55;
                self.report.rec_aggression_dec = 0.50;
            } else {
                self.report.seeing_label = t("Turbulent (poor seeing)", "Unruhig (starkes Seeing)").into();
                self.report.rec_min_move_arcsec = (jitter_as * 0.55).clamp(0.22, 0.36);
                self.report.rec_aggression_ra = 0.45;
                self.report.rec_aggression_dec = 0.42;
            }

            self.phase = WizardPhase::MountCal;
            self.reset_mount_cal();
            self.status_msg = t(
                "Phase 3/4: Multi-star 2D calibration (East / West / North / South)...",
                "Phase 3/4: Mehrstern-2D-Kalibrierung (Ost / West / Nord / Süd)...",
            )
            .into();
        }
    }

    // ------------------------------------------------------------------------
    // PHASE 3: MULTI-STAR 2D-KALIBRIERUNG (ROTATION, SPIEGELUNG, BACKLASH)
    // ------------------------------------------------------------------------
    fn step_mount_cal(
        &mut self,
        stars: &[DetectedStar],
        plate_scale: f64,
        mount_dec_deg: f64,
        mount_pier_side: i32,
    ) -> Option<WizardPulse> {
        if self.cal_anchors.is_empty() {
            if stars.is_empty() {
                return None;
            }
            self.cal_anchors = stars.iter().take(20).map(|s| (s.x, s.y)).collect();
            self.cal_prev_med = Some((0.0, 0.0));
            self.cal_trail.push(CalTrailPoint { x: 0.0, y: 0.0, seg: CalSegment::East });
            // Wenige Sterne: Messrauschen größer, also längere Strecke
            self.cal_schedule = CalSchedule::new(cal_target_for_stars(self.cal_target_px, self.cal_anchors.len()));
            self.cal_schedule.start();
            self.status_msg = self.cal_step_status(CalDir::East, 1, None);
            return Some(WizardPulse {
                ra_dir: Some(2),
                ra_ms: self.cal_pulse_ms,
                dec_dir: None,
                dec_ms: 0,
            });
        }

        let cur = Self::multi_star_median_shift(
            &self.cal_anchors,
            stars,
            40.0,
            self.cal_prev_med.unwrap_or((0.0, 0.0)),
        )?;
        let prev = self.cal_prev_med.replace(cur).unwrap_or(cur);
        self.cal_trail.push(CalTrailPoint {
            x: cur.0,
            y: cur.1,
            seg: CalSegment::of(self.cal_schedule.dir(), self.cal_clear.is_some()),
        });
        let dx = cur.0 - prev.0;
        let dy = cur.1 - prev.1;
        let p_ms = self.cal_pulse_ms;

        if let Some(clear) = self.cal_clear.as_mut() {
            // DEC-Spiel freiräumen: diese Bewegung zählt nicht zur Messung
            match clear.feed(cur) {
                ClearStep::Pulse => {
                    self.status_msg = Self::clear_status(clear.sent(), clear.max_pulses());
                    return Some(WizardPulse { ra_dir: None, ra_ms: 0, dec_dir: Some(0), dec_ms: p_ms });
                }
                ClearStep::Wait => {
                    self.status_msg = t(
                        "Phase 3/4: waiting for the mount to settle...",
                        "Phase 3/4: Montierung kommt zur Ruhe...",
                    )
                    .into();
                    return None;
                }
                ClearStep::Done => {
                    self.report.dec_clear_ok = clear.cleared();
                    self.report.dec_clear_ms = clear.sent_ms() as f64;
                    self.cal_clear = None;
                    self.cal_clear_done = true;
                    return self.cal_slot_action(plate_scale, mount_dec_deg, mount_pier_side);
                }
            }
        }

        // Bewegung dem Abschnitt zuordnen, zu dem das Bild gehört. Die Ruhebilder am Ende eines
        // Abschnitts zählen mit: Sie enthalten den Rest des letzten Pulses.
        let target = match self.cal_schedule.dir() {
            Some(CalDir::East) => Some(&mut self.cal_east_vec),
            Some(CalDir::West) => Some(&mut self.cal_west_vec),
            Some(CalDir::North) => Some(&mut self.cal_north_vec),
            Some(CalDir::South) => Some(&mut self.cal_south_vec),
            None => None,
        };
        let moved = target.map(|v| {
            v.0 += dx;
            v.1 += dy;
            v.0.hypot(v.1)
        });
        self.cal_schedule.advance(moved.unwrap_or(0.0));

        if self.cal_schedule.slot() == Some((CalDir::North, 0)) && !self.cal_clear_done {
            // Schwelle: halber RA-Schritt, mindestens 3 sigma des gemessenen Seeings (quer zur
            // RA-Achse, als Abstand zum Startpunkt) und 0.5 px
            let jitter_px = self.report.seeing_jitter_arcsec / plate_scale.max(1e-3);
            let floor = (3.0 * std::f64::consts::SQRT_2 * jitter_px).max(0.5);
            let mut clear = BacklashClear::new(
                self.cal_east_vec,
                self.cal_west_vec,
                self.cal_schedule.ra_pulses(),
                p_ms,
                floor,
            );
            let step = clear.feed(cur);
            debug_assert_eq!(step, ClearStep::Pulse);
            self.status_msg = Self::clear_status(clear.sent(), clear.max_pulses());
            self.cal_clear = Some(clear);
            return Some(WizardPulse { ra_dir: None, ra_ms: 0, dec_dir: Some(0), dec_ms: p_ms });
        }
        self.cal_slot_action(plate_scale, mount_dec_deg, mount_pier_side)
    }

    /// Statuszeile für einen Kalibrier-Puls; `total` = `None`, solange bis zur Zielstrecke gepulst wird.
    fn cal_step_status(&self, dir: CalDir, n: usize, total: Option<usize>) -> String {
        let label = match dir {
            CalDir::East => t("RA-East step", "RA-Ost Schritt"),
            CalDir::West => t("RA-West return", "RA-West Rückfahrt"),
            CalDir::North => t("DEC-North step", "DEC-Nord Schritt"),
            CalDir::South => t("DEC-South & backlash test", "DEC-Süd & Backlash-Test"),
        };
        match total {
            Some(total) => format!("Phase 3/4: {label} {n}/{total}..."),
            None => l10n!(
                "Phase 3/4: {label} {n} (until {target:.0} px)...",
                "Phase 3/4: {label} {n} (bis {target:.0} px)...",
                label = label,
                n = n,
                target = self.cal_schedule.target(),
            ),
        }
    }

    fn clear_status(sent: usize, max: usize) -> String {
        l10n!(
            "Phase 3/4: clearing DEC backlash (North {sent}/max. {max})...",
            "Phase 3/4: DEC-Getriebespiel freiräumen (Nord {sent}/max. {max})...",
            sent = sent,
            max = max,
        )
    }

    /// Puls, Ruhebild oder Auswertung für den aktuellen Teilschritt der Achsen-Kalibrierung.
    fn cal_slot_action(
        &mut self,
        plate_scale: f64,
        mount_dec_deg: f64,
        mount_pier_side: i32,
    ) -> Option<WizardPulse> {
        let p_ms = self.cal_pulse_ms;
        if !self.cal_schedule.finished() {
            return match self.cal_schedule.pulse_dir() {
                Some(dir) => {
                    let (n, total) = self.cal_schedule.pulse_progress().unwrap_or((1, None));
                    self.status_msg = self.cal_step_status(dir, n, total);
                    let p = dir.pulse(p_ms);
                    Some(WizardPulse { ra_dir: p.ra_dir, ra_ms: p.ra_ms, dec_dir: p.dec_dir, dec_ms: p.dec_ms })
                }
                None => {
                    // Ruhebild: kein Puls, damit der letzte Puls vollständig im Bild ankommt
                    self.status_msg = t(
                        "Phase 3/4: waiting for the mount to settle...",
                        "Phase 3/4: Montierung kommt zur Ruhe...",
                    )
                    .into();
                    None
                }
            };
        }
        {
            {
                let (ra_n, dec_n) = (self.cal_schedule.ra_pulses(), self.cal_schedule.dec_pulses());
                let total_s = (ra_n as f64 * p_ms as f64) / 1000.0;
                let dec_total_s = (dec_n as f64 * p_ms as f64) / 1000.0;
                let e_len = self.cal_east_vec.0.hypot(self.cal_east_vec.1).max(1e-3);
                let n_len = self.cal_north_vec.0.hypot(self.cal_north_vec.1).max(1e-3);
                // Ost minus West: die Pulse-Bewegung zählt doppelt, gleichmäßige Drift fällt heraus
                let ra_motion = (self.cal_east_vec.0 - self.cal_west_vec.0)
                    .hypot(self.cal_east_vec.1 - self.cal_west_vec.1)
                    / 2.0;

                // Zu wenig Strecke: mit doppelt so langen Pulsen neu (PHD2 bricht hier ab)
                let target = self.cal_schedule.target();
                let shortest = ra_motion.min(n_len);
                let no_motion = shortest * plate_scale < CAL_MIN_AXIS_MOTION_AS;
                if no_motion || shortest < CAL_SHORT_FRACTION * target {
                    if let Some(longer) = longer_cal_pulse(p_ms, CAL_RESTART_MAX_PULSE_MS) {
                        self.cal_pulse_ms = longer;
                        self.reset_mount_cal();
                        self.status_msg = l10n!(
                            "Phase 3/4: too little motion (RA {ra:.1} px, DEC {dec:.1} px of {target:.0} px), recalibrating with {ms} ms pulses...",
                            "Phase 3/4: zu wenig Bewegung (RA {ra:.1} px, DEC {dec:.1} px von {target:.0} px), Kalibrierung neu mit {ms} ms Pulsen...",
                            ra = ra_motion,
                            dec = n_len,
                            target = target,
                            ms = longer,
                        );
                        return None;
                    }
                    if no_motion {
                        self.phase = WizardPhase::Idle;
                        self.status_msg = l10n!(
                            "Calibration failed: the stars hardly moved even with {ms} ms pulses (RA {ra:.1} px, DEC {dec:.1} px). Is the mount connected and tracking, and does it accept guide pulses?",
                            "Kalibrierung fehlgeschlagen: Die Sterne haben sich selbst mit {ms} ms Pulsen kaum bewegt (RA {ra:.1} px, DEC {dec:.1} px). Ist die Montierung verbunden, führt nach und nimmt Guide-Pulse an?",
                            ms = p_ms,
                            ra = ra_motion,
                            dec = n_len,
                        );
                        return None;
                    }
                }

                let rate_as_s = ((e_len * plate_scale) / total_s.max(0.1)).clamp(1.5, 20.0);
                let angle_deg = self
                    .cal_east_vec
                    .1
                    .atan2(self.cal_east_vec.0)
                    .to_degrees()
                    .rem_euclid(360.0);
                // 359.99° würde als "360.0°" angezeigt; das ist derselbe Winkel wie 0°
                let angle_deg = if angle_deg >= 359.95 { 0.0 } else { angle_deg };

                self.report.measured_guide_rate_as_s = rate_as_s;
                self.report.cal_ra_px_per_s = ra_motion / total_s.max(0.1);
                self.report.cal_dec_px_per_s = n_len / dec_total_s.max(0.1);
                self.report.cal_ra_dist_px = ra_motion;
                self.report.cal_dec_dist_px = n_len;
                self.report.cal_ra_pulses = ra_n;
                self.report.cal_dec_pulses = dec_n;
                self.report.camera_angle_deg = angle_deg;
                // Getriebespiel aus der Gesamtstrecke nach Süden: gesendete Pulszeit minus der Zeit,
                // die die gemessene Strecke bei der Nord-Geschwindigkeit gebraucht hätte. Robust
                // gegen Verzögerung zwischen Puls und Bild, weil das Ruhebild den Rest mitzählt.
                let south_px = -(self.cal_south_vec.0 * self.cal_north_vec.0
                    + self.cal_south_vec.1 * self.cal_north_vec.1)
                    / n_len;
                let dec_px_per_ms = n_len / (dec_n as f64 * p_ms as f64);
                let south_sent_ms = ((dec_n + 1) as u32 * p_ms) as f64;
                self.report.dec_backlash_ms =
                    (south_sent_ms - south_px.max(0.0) / dec_px_per_ms).clamp(0.0, 2000.0);
                self.report.matrix = CalibMatrix {
                    east_unit: (self.cal_east_vec.0 / e_len, self.cal_east_vec.1 / e_len),
                    north_unit: (self.cal_north_vec.0 / n_len, self.cal_north_vec.1 / n_len),
                    cal_dec_deg: mount_dec_deg,
                    cal_pier_side: mount_pier_side,
                    cal_rotator_deg: 0.0,
                    valid: true,
                };

                self.phase = WizardPhase::PeriodicError;
                self.pe_start_t_s = None;
                self.pe_elapsed_s = 0.0;
                self.pe_confidence = 0.0;
                self.pe_stability_note = t(
                    "Collecting baseline data (min. 2 min)...",
                    "Sammle Basisdaten (mind. 2 Min.)...",
                )
                .into();
                self.pe_last_check_s = 0.0;
                self.pe_stable_checks = 0;
                self.pe_anchors.clear();
                self.report.pe_samples.clear();
                self.report.dec_samples.clear();
                self.report.dec_drift_arcsec_min = 0.0;
                self.report.pa_error_arcmin = 0.0;
                self.status_msg = l10n!(
                    "Phase 4/4: Learning mount PE signature (min. {:.0} s, then until stable)...",
                    "Phase 4/4: Montierungs-PE-Signatur einlernen (mind. {:.0} s, danach bis stabil)...",
                    self.pe_scan_duration_s,
                );
                None
            }
        }
    }

    fn step_periodic_error(
        &mut self,
        stars: &[DetectedStar],
        plate_scale: f64,
        master_clock: Instant,
        mount_pier_side: i32,
    ) {
        if self.pe_anchors.is_empty() {
            if stars.is_empty() {
                return;
            }
            self.pe_anchors = stars.iter().take(24).map(|s| (s.x, s.y)).collect();
            self.pe_last_shift = (0.0, 0.0);
            self.pe_start_t_s = Some(master_clock.elapsed().as_secs_f64());
            return;
        }

        let Some((med_dx_px, med_dy_px)) =
            Self::multi_star_median_shift(&self.pe_anchors, stars, 30.0, self.pe_last_shift)
        else {
            // Kein Ankerstern gefunden (Wolke, oder Sterne aus dem Bild gelaufen): sichtbar melden
            // statt stillschweigend stehen zu bleiben.
            self.status_msg = l10n!(
                "Phase 4/4: anchor stars not found ({:.0} s measured). Clouds? Stars drifted out of the frame? Waiting...",
                "Phase 4/4: Ankersterne nicht gefunden ({:.0} s gemessen). Wolken? Sterne aus dem Bild gelaufen? Warte...",
                self.pe_elapsed_s,
            );
            return;
        };
        self.pe_last_shift = (med_dx_px, med_dy_px);

        let t_master = master_clock.elapsed().as_secs_f64();
        let start_t = self.pe_start_t_s.unwrap_or(t_master);
        let elapsed = (t_master - start_t).max(0.0);
        self.pe_elapsed_s = elapsed;

        // Bereits über die gerade gelernte 2D-Matrix auf echte RA- und DEC-Achsen projizieren!
        let (ra_as, dec_as) = self.report.matrix.sensor_to_mount(
            med_dx_px * plate_scale,
            med_dy_px * plate_scale,
            mount_pier_side,
            true,
        );
        self.report.pe_samples.push((t_master, ra_as));
        self.report.dec_samples.push((t_master, dec_as));

        // Alle 10 Sekunden live Spektrum & Kurven-Stabilität prüfen
        if elapsed >= 25.0 && (elapsed - self.pe_last_check_s) >= 10.0 {
            self.pe_last_check_s = elapsed;
            self.analyze_pe_spectrum();

            let fast_p = self.report.fast_pe_period_s;
            let fast_a = self.report.fast_pe_amp_arcsec;
            let slow_a = self.report.slow_pe_amp_arcsec;

            if self.pe_prev_fast_p > 0.0 {
                let dp_fast = (fast_p - self.pe_prev_fast_p).abs();
                let da_fast = (fast_a - self.pe_prev_fast_amp).abs() / fast_a.max(0.15);
                let da_slow = (slow_a - self.pe_prev_slow_amp).abs() / slow_a.max(0.5);
                let stable_now = (!self.report.fast_pe_valid || (dp_fast <= 0.25 && da_fast <= 0.10))
                    && da_slow <= 0.08;
                if stable_now {
                    self.pe_stable_checks += 1;
                } else {
                    self.pe_stable_checks = self.pe_stable_checks.saturating_sub(1);
                }
            }
            self.pe_prev_fast_p = fast_p;
            self.pe_prev_fast_amp = fast_a;
            self.pe_prev_slow_amp = slow_a;

            let time_q = (elapsed / self.pe_scan_duration_s.max(30.0)).clamp(0.0, 1.0);
            let snr_q = if self.report.fast_pe_valid {
                ((self.report.fast_pe_snr - 1.5) / 4.0).clamp(0.2, 1.0)
            } else {
                0.75
            };
            let stab_q = (self.pe_stable_checks as f64 / 3.0).clamp(0.0, 1.0);
            // Über 120s hinaus gewinnt die Schnecken-Kurve weiter an Sicherheit (bis ~540s = volle Periode)
            let cycle_q = (elapsed / 480.0).clamp(0.0, 1.0);
            let conf = if elapsed < self.pe_scan_duration_s {
                (0.55 * time_q + 0.25 * snr_q + 0.20 * stab_q).clamp(0.0, 0.78)
            } else {
                (0.45 * stab_q + 0.30 * snr_q + 0.25 * cycle_q.max(0.55)).clamp(0.0, 1.0)
            };
            self.pe_confidence = conf as f32;

            self.pe_stability_note = if elapsed < self.pe_scan_duration_s {
                l10n!(
                    "Baseline phase: {:.0}/{:.0}s — learning mount curve...",
                    "Basis-Phase: {:.0}/{:.0}s — Modell lernt Montierungskurve...",
                    elapsed,
                    self.pe_scan_duration_s,
                )
            } else if self.pe_stable_checks >= 3 && conf >= 0.88 {
                t(
                    "Curve converged — mount signature fully captured!",
                    "Kurve stabil — Montierungs-Signatur vollständig erfasst!",
                )
                .into()
            } else {
                l10n!(
                    "Fine-tuning ({}/3 stable checks, confidence {:.0}%) — ready to accept manually",
                    "Feinabgleich ({}/3 stabile Prüfungen, Sicherheit {:.0}%) — ab jetzt manuell übernehmbar",
                    self.pe_stable_checks.min(3),
                    conf * 100.0,
                )
            };
        } else if elapsed < 25.0 {
            self.pe_confidence = (elapsed / self.pe_scan_duration_s.max(60.0) * 0.4).clamp(0.0, 0.25) as f32;
            self.pe_stability_note = l10n!(
                "Collecting initial samples ({:.0} s)...",
                "Sammle Erst-Messwerte ({:.0} s)...",
                elapsed,
            );
        }

        self.status_msg = l10n!(
            "Phase 4/4: PE learning {:.0}s (min {:.0}s) | Confidence {:.0}% | {} stars",
            "Phase 4/4: PE-Einlernen {:.0}s (Basis {:.0}s) | Sicherheit {:.0}% | {} Sterne",
            elapsed,
            self.pe_scan_duration_s,
            self.pe_confidence * 100.0,
            self.pe_anchors.len(),
        );

        let min_done = elapsed >= self.pe_scan_duration_s;
        let auto_converged = min_done
            && (!self.pe_auto_extend
                || (self.pe_stable_checks >= 3 && self.pe_confidence >= 0.88)
                || elapsed >= self.pe_max_duration_s);

        if auto_converged {
            self.finish_pe_scan_now(false);
        }
    }

    /// Schließt den PE-Scan sofort ab (automatisch bei Konvergenz oder manuell durch den Nutzer ab 2 Min.).
    pub fn finish_pe_scan_now(&mut self, manual_override: bool) {
        if self.phase != WizardPhase::PeriodicError {
            return;
        }
        self.analyze_pe_spectrum();
        self.phase = WizardPhase::Done;
        // Wie PHD2: eine abgeschlossene Kalibrierung gilt sofort, ohne extra Klick
        self.apply_requested = true;
        self.status_msg = if manual_override {
            l10n!(
                "PE scan accepted manually after {:.0} s (confidence {:.0}%). All results applied.",
                "PE-Scan nach {:.0} s manuell übernommen (Sicherheit {:.0}%). Alle Ergebnisse übernommen.",
                self.pe_elapsed_s,
                self.pe_confidence * 100.0,
            )
        } else {
            l10n!(
                "Mount signature fully captured ({:.0} s, confidence {:.0}%). All results applied.",
                "Montierungs-Signatur vollständig erfasst ({:.0} s, Sicherheit {:.0}%). Alle Ergebnisse übernommen.",
                self.pe_elapsed_s,
                self.pe_confidence * 100.0,
            )
        };
    }

    fn analyze_pe_spectrum(&mut self) {
        let pts = &self.report.pe_samples;
        if pts.len() < 20 {
            return;
        }
        // Polfehler-Analyse aus unkorrigiertem DEC-Verlauf (lineare Regression -> "/min -> Bogenminuten)
        let dpts = &self.report.dec_samples;
        if dpts.len() >= 10 {
            let dn = dpts.len() as f64;
            let d_mean_t = dpts.iter().map(|p| p.0).sum::<f64>() / dn;
            let d_mean_y = dpts.iter().map(|p| p.1).sum::<f64>() / dn;
            let d_cov: f64 = dpts.iter().map(|p| (p.0 - d_mean_t) * (p.1 - d_mean_y)).sum();
            let d_var: f64 = dpts
                .iter()
                .map(|p| (p.0 - d_mean_t).powi(2))
                .sum::<f64>()
                .max(1e-6);
            let dec_slope_as_s = d_cov / d_var;
            self.report.dec_drift_arcsec_min = (dec_slope_as_s * 60.0).clamp(-30.0, 30.0);
            self.report.pa_error_arcmin = self.report.dec_drift_arcsec_min.abs() / 0.2625;
        }
        let n = pts.len() as f64;
        let mean_t = pts.iter().map(|p| p.0).sum::<f64>() / n;
        let mean_y = pts.iter().map(|p| p.1).sum::<f64>() / n;
        let cov_ty: f64 = pts.iter().map(|p| (p.0 - mean_t) * (p.1 - mean_y)).sum();
        let var_t: f64 = pts
            .iter()
            .map(|p| (p.0 - mean_t).powi(2))
            .sum::<f64>()
            .max(1e-6);
        let slope = cov_ty / var_t;

        let detrended: Vec<(f64, f64, f64)> = pts
            .iter()
            .enumerate()
            .map(|(i, &(t, y))| {
                let hann = 0.5 * (1.0 - (TAU * i as f64 / (n - 1.0).max(1.0)).cos());
                (t, y - (mean_y + slope * (t - mean_t)), hann)
            })
            .collect();
        let w_sum: f64 = detrended.iter().map(|d| d.2).sum::<f64>().max(1e-6);

        let mut best_fast_p = 12.2;
        let mut best_fast_amp = 0.0;
        let mut spectrum_amps = Vec::new();

        let mut p = 5.0;
        while p <= 35.0 {
            let w = TAU / p;
            let (mut s_sin, mut s_cos) = (0.0, 0.0);
            for &(t, y, hann) in &detrended {
                s_sin += hann * y * (w * t).sin();
                s_cos += hann * y * (w * t).cos();
            }
            let amp = (2.0 / w_sum) * s_sin.hypot(s_cos);
            spectrum_amps.push(amp);
            if amp > best_fast_amp {
                best_fast_amp = amp;
                best_fast_p = p;
            }
            p += 0.1;
        }

        let noise_floor = median_f64(&mut spectrum_amps).unwrap_or(0.05).max(0.02);
        let snr = best_fast_amp / noise_floor;
        let fast_valid = snr >= 2.2 && best_fast_amp >= 0.12;

        let span = pts.last().map(|p| p.0).unwrap_or(0.0) - pts[0].0;
        let (slow_p, slow_amp) = if span >= 520.0 {
            let mut bp = 480.0;
            let mut ba = 0.0;
            let mut sp = 120.0;
            while sp <= 600.0 {
                let w = TAU / sp;
                let (mut s_sin, mut s_cos) = (0.0, 0.0);
                for &(t, y) in pts {
                    let yc = y - mean_y;
                    s_sin += yc * (w * t).sin();
                    s_cos += yc * (w * t).cos();
                }
                let amp = (2.0 / n) * s_sin.hypot(s_cos);
                if amp > ba {
                    ba = amp;
                    bp = sp;
                }
                sp += 10.0;
            }
            (bp, ba)
        } else {
            let est_amp = (slope.abs() * (480.0 / TAU)).clamp(0.5, 15.0);
            (480.0, est_amp)
        };

        self.report.fast_pe_period_s = best_fast_p;
        self.report.fast_pe_amp_arcsec = best_fast_amp;
        self.report.fast_pe_snr = snr;
        self.report.fast_pe_valid = fast_valid;
        self.report.slow_pe_period_s = slow_p;
        self.report.slow_pe_amp_arcsec = slow_amp;
        self.report.slow_pe_valid = true;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, camera_looping: bool, mount_connected: bool) {
        ui.label(&self.status_msg);
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.add_enabled_ui(mount_connected && !self.is_running(), |ui| {
                if ui
                    .add(
                        egui::Button::new(t("🔄 Test Meridian Flip", "🔄 Meridian-Flip testen"))
                            .min_size(egui::vec2(170.0, 28.0)),
                    )
                    .clicked()
                {
                    self.flip_requested = true;
                }
            });
            if !mount_connected {
                ui.colored_label(
                    egui::Color32::from_rgb(235, 203, 139),
                    t(
                        "Connect the mount in the 'Hardware' tab for the calibration position & pier side",
                        "Für Kalibrier-Position & Pier-Seite Montierung im Reiter 'Hardware' verbinden",
                    ),
                );
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::Slider::new(&mut self.pe_scan_duration_s, 60.0..=300.0)
                    .step_by(10.0)
                    .text(t("PE min scan (s)", "PE-Mindestscan (s)")),
            );
            ui.add(
                egui::Slider::new(&mut self.cal_pulse_ms, 200..=2000)
                    .step_by(50.0)
                    .text(t("Calibration pulse (ms)", "Kalibrier-Puls (ms)")),
            );
        });
        ui.checkbox(
            &mut self.pe_auto_extend,
            t(
                "Continue learning after minimum duration (2 min) until mount curve converges (max 10 min, stoppable anytime)",
                "Nach Mindestzeit (2 Min.) automatisch weiterlernen, bis die Montierungskurve stabil sitzt (max. 10 Min., jederzeit abbrechbar)",
            ),
        );

        if self.phase == WizardPhase::PeriodicError {
            ui.add_space(6.0);
            let min_frac = (self.pe_elapsed_s / self.pe_scan_duration_s.max(1.0)).clamp(0.0, 1.0) as f32;
            let bar1_txt = if self.pe_elapsed_s < self.pe_scan_duration_s {
                l10n!(
                    "⏱ Baseline scan: {:.0} / {:.0} s ({:.0}%)",
                    "⏱ Basis-Scan: {:.0} / {:.0} s ({:.0}%)",
                    self.pe_elapsed_s,
                    self.pe_scan_duration_s,
                    min_frac * 100.0,
                )
            } else {
                l10n!(
                    "✔ Baseline scan ({:.0} s) done — total {:.0} s (fine-tuning active)",
                    "✔ Basis-Scan ({:.0} s) fertig — Gesamtzeit {:.0} s (Fein-Lernen aktiv)",
                    self.pe_scan_duration_s,
                    self.pe_elapsed_s,
                )
            };
            ui.add(egui::ProgressBar::new(min_frac).text(bar1_txt).animate(min_frac < 1.0));
            ui.add(
                egui::ProgressBar::new(self.pe_confidence)
                    .text(format!(
                        "{}: {:.0}%",
                        t("🧠 Mount confidence", "🧠 Montierungs-Sicherheit"),
                        self.pe_confidence * 100.0
                    ))
                    .animate(true),
            );
            ui.small(&self.pe_stability_note);
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if !self.is_running() {
                ui.add_enabled_ui(camera_looping, |ui| {
                    if ui
                        .add(
                            egui::Button::new(t(
                                "▶ Start Full 2D Calibration",
                                "▶ Vollständige 2D-Kalibrierung starten",
                            ))
                            .min_size(egui::vec2(260.0, 30.0)),
                        )
                        .clicked()
                    {
                        self.start_requested = true;
                    }
                });
            } else {
                if ui
                    .add(
                        egui::Button::new(t("■ Cancel", "■ Abbrechen"))
                            .min_size(egui::vec2(140.0, 30.0)),
                    )
                    .clicked()
                {
                    self.abort();
                }
                if self.phase == WizardPhase::PeriodicError && self.pe_elapsed_s >= self.pe_scan_duration_s {
                    if ui
                        .add(
                            egui::Button::new(t(
                                "✔ Accept Now & Finish Scan",
                                "✔ Jetzt übernehmen & Scan beenden",
                            ))
                            .fill(egui::Color32::from_rgb(44, 96, 68))
                            .min_size(egui::vec2(330.0, 30.0)),
                        )
                        .clicked()
                    {
                        self.finish_pe_scan_now(true);
                    }
                }
            }

            if self.phase == WizardPhase::Done {
                if ui
                    .add(
                        egui::Button::new(t("▶ Start Guiding", "▶ Guiding starten"))
                            .fill(egui::Color32::from_rgb(44, 96, 68))
                            .min_size(egui::vec2(200.0, 30.0)),
                    )
                    .on_hover_text(t(
                        "The calibration is already applied. Switches to the live view and starts guiding.",
                        "Die Kalibrierung ist bereits übernommen. Wechselt zur Live-Ansicht und startet das Guiding.",
                    ))
                    .clicked()
                {
                    self.guide_requested = true;
                }
            }
        });

        ui.separator();

        egui::Grid::new("wizard_results_grid")
            .num_columns(2)
            .spacing([24.0, 8.0])
            .striped(true)
            .show(ui, |ui| {
                ui.strong(t("1. Static Hot-Pixel Map", "1. Statische Hotpixel-Karte"));
                ui.label(l10n!(
                    "{} permanent hot pixels detected (removed live via median filter)",
                    "{} permanente Hotpixel erkannt (werden live per Median entfernt)",
                    self.report.hot_pixels.len(),
                ));
                ui.end_row();

                ui.strong(t("2. Current Seeing (Multi-Star)", "2. Heutiges Seeing (Mehrstern)"));
                ui.label(format!(
                    "{} | Jitter {:.2}\" → Min-Move {:.2}\", Agg RA {:.2} / DEC {:.2}",
                    self.report.seeing_label,
                    self.report.seeing_jitter_arcsec,
                    self.report.rec_min_move_arcsec,
                    self.report.rec_aggression_ra,
                    self.report.rec_aggression_dec,
                ));
                ui.end_row();

                ui.strong(t("3. 2D Matrix, Pier & Backlash", "3. 2D-Matrix, Pier & Getriebespiel"));
                let pier_lbl = if self.report.matrix.cal_pier_side == 0 {
                    t("East", "Ost")
                } else {
                    "West"
                };
                ui.label(l10n!(
                    "Rate {:.2}\"/s | Angle {:.1}° | Cal-Dec {:+.1}° | Pier {} | Backlash ~{:.0} ms",
                    "Rate {:.2}\"/s | Winkel {:.1}° | Cal-Dec {:+.1}° | Pier {} | Backlash ~{:.0} ms",
                    self.report.measured_guide_rate_as_s,
                    self.report.camera_angle_deg,
                    self.report.matrix.cal_dec_deg,
                    pier_lbl,
                    self.report.dec_backlash_ms,
                ));
                ui.end_row();
                if !self.report.dec_clear_ok {
                    ui.label("");
                    ui.colored_label(
                        egui::Color32::from_rgb(229, 192, 123),
                        l10n!(
                            "DEC backlash not cleared after {:.0} ms of North pulses: DEC rate and backlash may be too low. Check the DEC connection or use longer pulses.",
                            "DEC-Spiel nach {:.0} ms Nord-Pulsen nicht freigeräumt: DEC-Rate und Spiel können zu klein sein. DEC-Verbindung prüfen oder längere Pulse wählen.",
                            self.report.dec_clear_ms,
                        ),
                    );
                    ui.end_row();
                }

                ui.strong(t("4. Periodic Error (PPEC)", "4. Periodenfehler (PPEC)"));
                let fast_status = if self.report.fast_pe_valid {
                    format!(
                        "{:.1}s (±{:.2}\", SNR {:.1} — {})",
                        self.report.fast_pe_period_s,
                        self.report.fast_pe_amp_arcsec,
                        self.report.fast_pe_snr,
                        t("ACTIVE", "AKTIV")
                    )
                } else {
                    l10n!(
                        "no significant fast PE (SNR {:.1} — OFF)",
                        "kein signifikanter schneller PE (SNR {:.1} — AUS)",
                        self.report.fast_pe_snr,
                    )
                };
                ui.label(l10n!(
                    "Fast: {}  |  Slow: {:.0}s (~±{:.2}\")",
                    "Schnell: {}  |  Langsam: {:.0}s (~±{:.2}\")",
                    fast_status,
                    self.report.slow_pe_period_s,
                    self.report.slow_pe_amp_arcsec,
                ));
                ui.end_row();

                ui.strong(t("5. Polar Alignment Error", "5. Polfehler (Einnordung)"));
                let pa = self.report.pa_error_arcmin;
                let pa_rating = if pa < 2.0 {
                    t("✔ Excellent", "✔ Exzellent")
                } else if pa < 5.0 {
                    t("✔ Good", "✔ Gut")
                } else if pa < 15.0 {
                    t("⚠ Moderate (feed-forward helps)", "⚠ Mittel (Vorsteuerung hilft)")
                } else {
                    t("❌ High — refine polar alignment!", "❌ Stark — Einnordung nachjustieren!")
                };
                let rec_dec_str = if self.report.dec_drift_arcsec_min > 0.15 {
                    t("Recommended: South only", "Empfohlen: Nur Süd")
                } else if self.report.dec_drift_arcsec_min < -0.15 {
                    t("Recommended: North only", "Empfohlen: Nur Nord")
                } else {
                    t("Recommended: Both", "Empfohlen: Beide")
                };
                ui.label(l10n!(
                    "DEC drift {:+.2}\"/min → min polar error ~{:.1}' ({}) | {}",
                    "DEC-Drift {:+.2}\"/min → Mindest-Polfehler ~{:.1}' ({}) | {}",
                    self.report.dec_drift_arcsec_min,
                    pa,
                    pa_rating,
                    rec_dec_str,
                ));
                ui.end_row();
            });

        if self.report.pe_samples.len() >= 2 {
            ui.add_space(10.0);
            ui.strong(t(
                "Unguided Multi-Star RA Curve (Periodic Error Scan):",
                "Ungeführter Mehrstern-RA-Verlauf (Periodenfehler-Scan):",
            ));
            let avail = egui::vec2(ui.available_width().max(200.0), 170.0);
            let (rect, _) = ui.allocate_exact_size(avail, egui::Sense::hover());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 4.0, egui::Color32::from_rgb(20, 24, 34));

            let t0 = self.report.pe_samples[0].0;
            let t_span = (self.report.pe_samples.last().unwrap().0 - t0).max(1.0);
            // Gemeinsame Skala für RA und DEC, damit keine Kurve am Rand abgeschnitten wird
            // (bei starkem Polfehler driftet DEC weit weg). Etwas Rand oben und unten.
            let y_abs = self
                .report
                .pe_samples
                .iter()
                .chain(self.report.dec_samples.iter())
                .map(|p| p.1.abs())
                .fold(1.5_f64, f64::max)
                * 1.1;

            let pts: Vec<egui::Pos2> = self
                .report
                .pe_samples
                .iter()
                .map(|&(t, y)| {
                    let fx = ((t - t0) / t_span) as f32;
                    let fy = 0.5 - (y / (2.0 * y_abs)) as f32;
                    egui::pos2(rect.left() + fx * rect.width(), rect.top() + fy * rect.height())
                })
                .collect();

            let axis_font = egui::FontId::proportional(11.0);
            let axis_col = egui::Color32::from_rgb(140, 150, 170);
            painter.text(
                rect.left_top() + egui::vec2(6.0, 4.0),
                egui::Align2::LEFT_TOP,
                format!("+{y_abs:.1}\""),
                axis_font.clone(),
                axis_col,
            );
            painter.text(
                rect.left_bottom() + egui::vec2(6.0, -4.0),
                egui::Align2::LEFT_BOTTOM,
                format!("-{y_abs:.1}\""),
                axis_font.clone(),
                axis_col,
            );
            painter.text(
                rect.right_bottom() + egui::vec2(-6.0, -4.0),
                egui::Align2::RIGHT_BOTTOM,
                format!("{:.0} s", t_span),
                axis_font.clone(),
                axis_col,
            );
            painter.text(
                rect.right_top() + egui::vec2(-6.0, 4.0),
                egui::Align2::RIGHT_TOP,
                "RA",
                axis_font.clone(),
                egui::Color32::from_rgb(97, 175, 239),
            );
            painter.text(
                rect.right_top() + egui::vec2(-30.0, 4.0),
                egui::Align2::RIGHT_TOP,
                "DEC",
                axis_font,
                egui::Color32::from_rgb(224, 108, 117),
            );

            painter.line_segment(
                [
                    egui::pos2(rect.left(), rect.center().y),
                    egui::pos2(rect.right(), rect.center().y),
                ],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(50, 58, 76)),
            );
            painter.add(egui::Shape::line(
                pts,
                egui::Stroke::new(2.0, egui::Color32::from_rgb(97, 175, 239)),
            ));
            if self.report.dec_samples.len() >= 2 {
                let dpts: Vec<egui::Pos2> = self
                    .report
                    .dec_samples
                    .iter()
                    .map(|&(t, y)| {
                        let fx = ((t - t0) / t_span) as f32;
                        let fy = 0.5 - (y / (2.0 * y_abs)) as f32;
                        egui::pos2(rect.left() + fx * rect.width(), rect.top() + fy * rect.height())
                    })
                    .collect();
                painter.add(egui::Shape::line(
                    dpts,
                    egui::Stroke::new(1.8, egui::Color32::from_rgb(224, 108, 117)),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calib_matrix_mount_to_sensor_is_exact_inverse() {
        let ang = 37.0_f64.to_radians();
        let m = CalibMatrix {
            east_unit: (ang.cos(), ang.sin()),
            north_unit: (-ang.sin(), ang.cos()),
            cal_dec_deg: 20.0,
            cal_pier_side: 0,
            cal_rotator_deg: 15.0,
            valid: true,
        };
        for pier in [0, 1] {
            let (ra, dec) = m.sensor_to_mount(1.75, -0.85, pier, true);
            let (sx, sy) = m.mount_to_sensor(ra, dec, pier, true);
            assert!((sx - 1.75).abs() < 1e-9);
            assert!((sy - (-0.85)).abs() < 1e-9);
        }
        // OAG-Rotator-Rotation um +90° (15° -> 105°) prüfen:
        let m90 = m.rotated_for_oag(105.0, false);
        let (ra90, dec90) = m90.sensor_to_mount(1.75, -0.85, 0, true);
        let (sx90, sy90) = m90.mount_to_sensor(ra90, dec90, 0, true);
        assert!((sx90 - 1.75).abs() < 1e-9);
        assert!((sy90 - (-0.85)).abs() < 1e-9);
        // Basis-Rotation: (1, 0) um +90° -> (0, 1)
        let id = CalibMatrix {
            valid: true,
            ..Default::default()
        };
        let id90 = id.rotated_for_oag(90.0, false);
        assert!(id90.east_unit.0.abs() < 1e-9 && (id90.east_unit.1 - 1.0).abs() < 1e-9);
        let id90_rev = id.rotated_for_oag(90.0, true);
        assert!(id90_rev.east_unit.0.abs() < 1e-9 && (id90_rev.east_unit.1 + 1.0).abs() < 1e-9);
    }

    /// Achsen-Kalibrierung mit verzögert ankommender Bewegung: 60 % eines Pulses landen im
    /// nächsten Bild, 40 % im übernächsten (so verhielt sich der Simulator bei 1 s Belichtung).
    /// Guide-Geschwindigkeit und Getriebespiel müssen trotzdem stimmen. DEC-Spiel: bei jedem
    /// Richtungswechsel gehen `backlash_ms` Pulszeit verloren; `gear_south`: lief zuletzt nach Süd.
    fn run_mount_cal_with_lag(backlash_ms: f64, gear_south: bool) -> CalibrationReport {
        let (rep, phase, _) = run_mount_cal(1.0, backlash_ms, gear_south);
        assert_eq!(phase, WizardPhase::PeriodicError, "calibration did not finish");
        rep
    }

    /// Achsen-Kalibrierung mit 450-ms-Startpulsen; `speed` skaliert die Geschwindigkeit der
    /// Montierung (1.0 = 2 px RA bzw. 1.5 px DEC pro 450-ms-Puls). Liefert Bericht, Endphase und
    /// zuletzt verwendete Pulslänge.
    fn run_mount_cal(speed: f64, backlash_ms: f64, gear_south: bool) -> (CalibrationReport, WizardPhase, u32) {
        let (ra_px_per_ms, dec_px_per_ms) = (speed * 2.0 / 450.0, speed * 1.5 / 450.0);
        let base = [(100.0_f32, 100.0_f32), (300.0, 220.0), (520.0, 140.0), (240.0, 400.0)];
        let mut w = CalibrationWizard::new();
        w.cal_pulse_ms = 450;
        w.phase = WizardPhase::MountCal;
        let (mut pos, mut next, mut after) = ((0.0_f64, 0.0_f64), (0.0, 0.0), (0.0, 0.0));
        let (mut engaged, mut slack) = (if gear_south { 1u8 } else { 0u8 }, 0.0_f64);
        for _ in 0..3000 {
            if w.phase != WizardPhase::MountCal {
                break;
            }
            let stars: Vec<DetectedStar> = base
                .iter()
                .map(|b| DetectedStar {
                    x: b.0 + pos.0 as f32,
                    y: b.1 + pos.1 as f32,
                    peak: 1000.0,
                    snr: 20.0,
                    elongation: 1.0,
                })
                .collect();
            let pulse = w.step_mount_cal(&stars, 2.0, 0.0, 0);
            // Bewegung des eben gesendeten Pulses: 60 % im nächsten, 40 % im übernächsten Bild
            let mut mv = (0.0, 0.0);
            if let Some(p) = pulse {
                match p.ra_dir {
                    Some(2) => mv.0 += ra_px_per_ms * p.ra_ms as f64,
                    Some(3) => mv.0 -= ra_px_per_ms * p.ra_ms as f64,
                    _ => {}
                }
                if let Some(d) = p.dec_dir {
                    if d != engaged {
                        engaged = d;
                        slack = backlash_ms;
                    }
                    let lost = slack.min(p.dec_ms as f64);
                    slack -= lost;
                    let eff = dec_px_per_ms * (p.dec_ms as f64 - lost);
                    mv.1 += if d == 0 { eff } else { -eff };
                }
            }
            pos = (pos.0 + next.0, pos.1 + next.1);
            next = (after.0 + 0.6 * mv.0, after.1 + 0.6 * mv.1);
            after = (0.4 * mv.0, 0.4 * mv.1);
        }
        (w.report.clone(), w.phase, w.cal_pulse_ms)
    }

    #[test]
    fn mount_cal_restarts_with_longer_pulses_when_motion_is_short() {
        // 15-mal zu langsam: 30 Pulse x 0.13 px reichen nicht für die halbe Zielstrecke -> Neustart
        let (rep, phase, pulse_ms) = run_mount_cal(1.0 / 15.0, 0.0, false);
        assert_eq!(phase, WizardPhase::PeriodicError);
        assert!(pulse_ms > 450, "pulse {pulse_ms}");
        let ra_expected = 2.0 / 15.0 / 0.45;
        assert!((rep.cal_ra_px_per_s / ra_expected - 1.0).abs() < 0.02, "ra {}", rep.cal_ra_px_per_s);
        // 4 Sterne: Zielstrecke 12 px x 1.3
        assert!(rep.cal_ra_dist_px >= CAL_SHORT_FRACTION * 15.6, "dist {}", rep.cal_ra_dist_px);
    }

    #[test]
    fn mount_cal_fails_when_the_mount_does_not_move() {
        let (_, phase, pulse_ms) = run_mount_cal(0.0, 0.0, false);
        assert_eq!(phase, WizardPhase::Idle);
        assert_eq!(pulse_ms, CAL_RESTART_MAX_PULSE_MS);
    }

    #[test]
    fn mount_cal_is_robust_against_frame_lag() {
        let rep = run_mount_cal_with_lag(0.0, false);
        let ra_expected = 2.0 / 0.45;
        let dec_expected = 1.5 / 0.45;
        assert!((rep.cal_ra_px_per_s / ra_expected - 1.0).abs() < 0.01, "ra {}", rep.cal_ra_px_per_s);
        assert!((rep.cal_dec_px_per_s / dec_expected - 1.0).abs() < 0.01, "dec {}", rep.cal_dec_px_per_s);
        assert!(rep.dec_backlash_ms < 10.0, "backlash {}", rep.dec_backlash_ms);

        let rep_bl = run_mount_cal_with_lag(450.0, false);
        assert!((rep_bl.dec_backlash_ms - 450.0).abs() < 10.0, "backlash {}", rep_bl.dec_backlash_ms);
    }

    #[test]
    fn mount_cal_clears_dec_backlash_before_north() {
        // Getriebe lief zuletzt nach Süd: ohne Freiräumen verschluckt das Spiel die ersten Nord-Pulse,
        // bei 900 ms die Hälfte der Nord-Strecke. DEC-Rate und Spiel müssen trotzdem stimmen.
        let dec_expected = 1.5 / 0.45;
        for bl in [450.0, 900.0] {
            let rep = run_mount_cal_with_lag(bl, true);
            assert!(rep.dec_clear_ok, "backlash {bl}");
            assert!(rep.dec_clear_ms >= bl, "backlash {bl}: cleared after {} ms", rep.dec_clear_ms);
            assert!(
                (rep.cal_dec_px_per_s / dec_expected - 1.0).abs() < 0.01,
                "backlash {bl}: dec {}",
                rep.cal_dec_px_per_s
            );
            assert!((rep.dec_backlash_ms - bl).abs() < 10.0, "backlash {bl}: measured {}", rep.dec_backlash_ms);
            assert!(rep.matrix.north_unit.1 > 0.999, "north {:?}", rep.matrix.north_unit);
        }
    }

    #[test]
    fn pe_anchor_search_follows_drifting_stars() {
        // Ungeführte PE-Phase mit starkem Polfehler: die Sterne wandern 0,5 px pro Bild.
        // Ohne Vorhersage bricht die Suche bei 30 px ab (so blieb der Assistent bei 257 s stehen).
        let anchors = [(100.0_f32, 100.0_f32), (300.0, 200.0), (500.0, 120.0)];
        let star = |x: f32, y: f32| DetectedStar { x, y, peak: 1000.0, snr: 20.0, elongation: 1.0 };
        let mut predicted = (0.0, 0.0);
        for i in 1..=200 {
            let d = 0.5 * i as f32;
            let stars: Vec<DetectedStar> = anchors.iter().map(|a| star(a.0 + d, a.1 - 0.3 * d)).collect();
            let shift = CalibrationWizard::multi_star_median_shift(&anchors, &stars, 30.0, predicted)
                .unwrap_or_else(|| panic!("lost at frame {i}"));
            assert!((shift.0 - d as f64).abs() < 1e-3 && (shift.1 + 0.3 * d as f64).abs() < 1e-3);
            predicted = shift;
        }
        // Gegenprobe: ohne Vorhersage ist der Stern nach 100 px Drift nicht mehr auffindbar.
        let far: Vec<DetectedStar> = anchors.iter().map(|a| star(a.0 + 100.0, a.1 - 30.0)).collect();
        assert!(CalibrationWizard::multi_star_median_shift(&anchors, &far, 30.0, (0.0, 0.0)).is_none());
    }
}
