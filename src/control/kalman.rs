use crate::control::backlash::{BacklashEstimator, BacklashMode};
use crate::control::dec_gate::{DecAlgorithm, DecGate};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Kürzester Guide-Puls (ms), der tatsächlich an die Montierung geht. Kürzere Pulse werden
/// verworfen; Regler, Blind-Coasting und Pulsausgabe müssen dieselbe Grenze verwenden, sonst
/// rechnet der Kalman-Filter mit Korrekturen, die nie gesendet wurden.
pub const MIN_PULSE_MS: u32 = 15;

/// DEC-Nachführmodus (optional Ein-Richtungs-Guiding gegen extremes DEC-Getriebespiel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DecGuideMode {
    #[default]
    Both,
    NorthOnly,
    SouthOnly,
}

/// Prozessrauschen der Kalman-Filter: RA hat PE + Wind, DEC primär Drift + Wind.
pub const Q_POS_RA: f64 = 0.12;
pub const Q_VEL_RA: f64 = 0.008;
pub const Q_POS_DEC: f64 = 0.06;
pub const Q_VEL_DEC: f64 = 0.004;

/// 1D-Kalman-Filter für Position p (") und Drift-Geschwindigkeit v ("/s).
#[derive(Debug, Clone)]
pub struct AxisKalman {
    /// Geschätzte Position (")
    pub pos: f64,
    /// Geschätzte Drift-Geschwindigkeit ("/s)
    pub vel: f64,
    /// Innovation der letzten Messung (Messung minus Vorhersage, "); NaN beim ersten Bild
    pub last_innovation: f64,
    /// 2x2 Fehlerkovarianzmatrix P
    p00: f64,
    p01: f64,
    p10: f64,
    p11: f64,
    /// Zuletzt kommandierte Korrektur ("), wird im nächsten Predict-Schritt eingerechnet
    last_u_arcsec: f64,
    initialized: bool,
}

impl AxisKalman {
    pub fn new() -> Self {
        Self {
            pos: 0.0,
            vel: 0.0,
            last_innovation: f64::NAN,
            p00: 1.0,
            p01: 0.0,
            p10: 0.0,
            p11: 0.1,
            last_u_arcsec: 0.0,
            initialized: false,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Vorhersage für das nächste Bild: (Position, P00) nach `dt` inkl. vermerkter Korrektur.
    fn predict(&self, dt: f64, q_pos: f64) -> (f64, f64) {
        let pos_pred = self.pos + self.vel * dt + self.last_u_arcsec;
        let p00 = self.p00 + dt * (self.p10 + self.p01) + dt * dt * self.p11 + q_pos * dt;
        (pos_pred, p00)
    }

    /// Innovation einer Messung `z`, ohne den Zustand zu ändern: (z − Vorhersage, P00 der Vorhersage).
    pub fn predicted_innovation(&self, z_arcsec: f64, dt: f64, q_pos: f64) -> (f64, f64) {
        let (pos_pred, p00) = self.predict(dt.clamp(0.05, 10.0), q_pos);
        (z_arcsec - pos_pred, p00)
    }

    /// Bild ohne verwertbare Messung (verworfen): Zustand nur fortschreiben.
    pub fn predict_only(&mut self, dt: f64, q_pos: f64, q_vel: f64) {
        if !self.initialized {
            return;
        }
        let dt = dt.clamp(0.05, 10.0);
        let (pos_pred, p00) = self.predict(dt, q_pos);
        let p01 = self.p01 + dt * self.p11;
        let p10 = self.p10 + dt * self.p11;
        self.pos = pos_pred;
        self.p00 = p00;
        self.p01 = p01;
        self.p10 = p10;
        self.p11 += q_vel * dt;
        self.last_u_arcsec = 0.0;
    }

    /// Aktualisiert Zustand mit Messung z (") und ArgusNet-Standardabweichung sigma (").
    pub fn update(&mut self, z_arcsec: f64, sigma_arcsec: f64, dt: f64, q_pos: f64, q_vel: f64) -> (f64, f64) {
        let dt = dt.clamp(0.05, 10.0);

        if !self.initialized {
            self.pos = z_arcsec;
            // Vorbelegte Drift-Geschwindigkeit (z. B. aus Polfehler-Messung) erhalten!
            self.p00 = (sigma_arcsec * sigma_arcsec).max(0.01);
            self.p01 = 0.0;
            self.p10 = 0.0;
            self.p11 = 0.05;
            self.last_u_arcsec = 0.0;
            self.last_innovation = f64::NAN;
            self.initialized = true;
            return (self.pos, self.vel);
        }

        // 1) Predict: x^- = F * x + B * u ; P^- = F * P * F^T + Q
        let (pos_pred, p00) = self.predict(dt, q_pos);
        let vel_pred = self.vel;
        let p01 = self.p01 + dt * self.p11;
        let p10 = self.p10 + dt * self.p11;
        let p11 = self.p11 + q_vel * dt;

        // 2) Update mit kalibrierter ArgusNet-Varianz R = sigma^2
        let r = (sigma_arcsec * sigma_arcsec).max(0.0025);
        let y = z_arcsec - pos_pred;
        let s = p00 + r;
        let k0 = p00 / s;
        let k1 = p10 / s;

        self.pos = pos_pred + k0 * y;
        self.vel = (vel_pred + k1 * y).clamp(-3.0, 3.0);

        self.p00 = ((1.0 - k0) * p00).max(1e-6);
        self.p01 = (1.0 - k0) * p01;
        self.p10 = p10 - k1 * p00;
        self.p11 = (p11 - k1 * p01).max(1e-6);

        self.last_u_arcsec = 0.0;
        self.last_innovation = y;
        (self.pos, self.vel)
    }

    /// Registriert den tatsächlich gesendeten Montierungs-Puls (in Bogensekunden, vorzeichenbehaftet).
    pub fn record_control(&mut self, applied_arcsec: f64) {
        self.last_u_arcsec = applied_arcsec;
    }

    /// Nach einer Wolkenlücke: Positions-Unsicherheit aufblähen, gelernte Drift-Rate aber leicht gedämpft behalten!
    pub fn recover_from_cloud(&mut self) {
        self.p00 = self.p00.max(4.0);
        self.p01 = 0.0;
        self.p10 = 0.0;
        self.vel *= 0.75;
        self.last_u_arcsec = 0.0;
    }

    /// Bestätigter Sprung (z. B. Montierung angestoßen): neue Position schnell übernehmen,
    /// gelernte Drift behalten.
    pub fn accept_jump(&mut self) {
        self.p00 = self.p00.max(4.0);
        self.p01 = 0.0;
        self.p10 = 0.0;
    }
}

#[derive(Debug, Clone)]
pub struct GuideParams {
    pub enabled: bool,
    pub use_kalman: bool,
    /// RA-Guide-Rate ("/s Sternbewegung pro Sekunde Pulszeit) bei der Kalibrier-Deklination,
    /// im Simulator 7.5 "/s (0.5x siderisch). Abseits davon skaliert `ra_cos_dec_scale`.
    pub guide_rate_arcsec_s: f64,
    /// DEC-Guide-Rate ("/s). Getrennt von RA: Die gemessene RA-Rate enthält cos(Dec) der
    /// Kalibrierung, und manche Montierungen fahren RA und DEC mit verschiedener Guide-Rate.
    pub guide_rate_dec_arcsec_s: f64,
    /// Aggressivität (0.1 .. 1.0)
    pub aggression_ra: f64,
    pub aggression_dec: f64,
    /// Anteil der geschätzten Driftgeschwindigkeit als Feed-Forward (0.0 .. 1.0)
    pub drift_feedforward: f64,
    /// Min-Move-Totzone (")
    pub min_move_arcsec: f64,
    /// Längster RA-Puls pro Bild (ms), gilt für den fertigen Puls inkl. PPEC und cos(Dec)
    pub max_ra_ms: u32,
    /// Längster DEC-Puls pro Bild (ms), inkl. Backlash-Kick
    pub max_dec_ms: u32,
    /// Achs-Invertierung (für echte Kameradrehung / Spiegelung)
    pub invert_ra: bool,
    pub invert_dec: bool,
    /// Gemessenes DEC-Getriebespiel (ms) — z. B. automatisch vom Kalibrierungs-Assistenten übernommen
    pub dec_backlash_ms: f64,
    /// Konservativer Anteil (0.0 .. 1.0) des gemessenen Backlash, der bei Richtungswechsel als Vorimpuls gegeben wird
    pub dec_backlash_comp_factor: f64,
    /// DEC-Guide-Richtungsmodus (Beide / Nur Nord / Nur Süd)
    pub dec_guide_mode: DecGuideMode,
    /// Proaktive Polfehler-DEC-Drift-Vorsteuerung aktiv (kompensiert konstante Polardrift schon vor Min-Move)
    pub pa_drift_ff_enabled: bool,
    /// Bekannte/vom Assistenten gemessene Polfehler-DEC-Drift ("/min)
    pub pa_dec_drift_arcsec_min: f64,
    /// DEC-Richtungsentscheid (Argus klassisch / PHD2 Resist Switch / sequenzieller Test)
    pub dec_algorithm: DecAlgorithm,
    /// Getriebespiel-Kompensation: fester Anteil oder lernend
    pub backlash_mode: BacklashMode,
    /// Ausreißer-Bilder per χ²-Test gegen die Kalman-Vorhersage verwerfen
    pub innovation_gate: bool,
}

impl GuideParams {
    /// Wirksame DEC-Rate ("/s): eigene DEC-Rate, sonst die RA-Rate (0 = wie RA, bisheriges
    /// Verhalten, bis Kalibrierung / Montierung eine eigene DEC-Rate liefern).
    pub fn dec_rate(&self) -> f64 {
        if self.guide_rate_dec_arcsec_s > 0.0 {
            self.guide_rate_dec_arcsec_s
        } else {
            self.guide_rate_arcsec_s
        }
    }
}

impl Default for GuideParams {
    fn default() -> Self {
        Self {
            enabled: true,
            use_kalman: true,
            guide_rate_arcsec_s: 7.5,
            guide_rate_dec_arcsec_s: 0.0,
            aggression_ra: 0.75,
            aggression_dec: 0.70,
            drift_feedforward: 0.55,
            min_move_arcsec: 0.10,
            max_ra_ms: 1200,
            max_dec_ms: 1200,
            invert_ra: false,
            invert_dec: false,
            dec_backlash_ms: 0.0,
            dec_backlash_comp_factor: 0.60,
            dec_guide_mode: DecGuideMode::Both,
            pa_drift_ff_enabled: true,
            pa_dec_drift_arcsec_min: 0.0,
            dec_algorithm: DecAlgorithm::default(),
            backlash_mode: BacklashMode::default(),
            innovation_gate: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PulseCommand {
    /// ASCOM PulseGuide Richtung: 2 = East (+X), 3 = West (-X)
    pub ra_dir: Option<u8>,
    pub ra_ms: u32,
    /// Vorzeichenbehaftet für den Graph (+ = East/+X, - = West/-X)
    pub ra_signed_ms: i32,

    /// ASCOM PulseGuide Richtung: 0 = North (+Y), 1 = South (-Y)
    pub dec_dir: Option<u8>,
    pub dec_ms: u32,
    /// Vorzeichenbehaftet für den Graph (+ = North/+Y, - = South/-Y)
    pub dec_signed_ms: i32,
}

/// χ²-Schwelle für 2 Freiheitsgrade bei 99.9 %: Innovations-Gate des Bild-Filters.
pub const CHI2_2DOF_999: f64 = 13.82;
/// So viele Bilder in Folge über der Schwelle gelten als echter Sprung statt Ausreißer.
const JUMP_CONFIRM_FRAMES: u32 = 3;
/// Bilder, bevor das Innovations-Gate greift (Rauschschätzung muss sich erst einschwingen).
const GATE_WARMUP_FRAMES: u32 = 15;
/// Fenster der robusten Innovations-Streuung (Bilder).
const INNOV_WINDOW: usize = 60;
/// So viele gekappte Pulse in Folge lösen eine Warnung aus (wie PHD2).
pub const LIMIT_WARN_STREAK: u32 = 5;

/// Ergebnis der Bildprüfung vor dem Regler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameVerdict {
    Accept,
    /// Ausreißer: Bild nicht verwenden, keine Korrektur
    Reject,
    /// Mehrere Bilder in Folge abseits der Vorhersage: echter Sprung, wird übernommen
    AcceptJump,
}

/// Achse(n), deren Puls wiederholt am Maximum gekappt wurde.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitWarning {
    pub ra: bool,
    pub dec: bool,
}

fn signum_i8(x: f64) -> i8 {
    if x > 0.0 {
        1
    } else if x < 0.0 {
        -1
    } else {
        0
    }
}

pub struct GuideController {
    pub params: GuideParams,
    pub kalman_ra: AxisKalman,
    pub kalman_dec: AxisKalman,
    /// Letzte kommandierte DEC-Richtung (+1 = Nord, -1 = Süd, 0 = unbekannt) für Backlash-Kompensation
    last_dec_dir: i8,
    /// Wie viele Frames in Folge DEC in die Gegenrichtung drückt (klassischer Argus-Resist-Switch)
    dec_rev_streak: u8,
    /// Wie weit die DEC-Achse in `last_dec_dir` tatsächlich ins Getriebespiel gefahren ist (ms)
    dec_committed_ms: f64,
    /// Zuletzt injizierter Backlash-Vorimpuls (ms) für Telemetrie
    pub last_backlash_kick_ms: u32,
    /// Langsam gefilterte Polfehler-DEC-Driftrate ("/s) für proaktive Vorsteuerung & Live-PA-Anzeige
    live_dec_drift_as_s: f64,
    pa_drift_samples: u32,
    /// DEC-Richtungsentscheid (Resist-Switch / sequenzieller Test)
    pub dec_gate: DecGate,
    /// Getriebespiel-Schätzung (Modus "lernend")
    pub backlash: BacklashEstimator,
    /// Robust geschätzte Varianz der Kalman-Innovation pro Achse ("²)
    innov_var_ra: f64,
    innov_var_dec: f64,
    innov_samples: u32,
    innov_hist_ra: VecDeque<f64>,
    innov_hist_dec: VecDeque<f64>,
    outlier_streak: u32,
    /// Seit dem letzten Reset verworfene Bilder (Innovations-Gate)
    pub rejected_frames: u64,
    /// Innovations-Gate vorübergehend aus (Dithern / Settling / Kalibrierung)
    pub gate_suspended: bool,
    /// Wurde im letzten `step` der RA- bzw. DEC-Puls am Maximum gekappt?
    pub last_ra_limited: bool,
    pub last_dec_limited: bool,
    limit_streak_ra: u32,
    limit_streak_dec: u32,
    /// Wurde im letzten Bild ein DEC-Puls gesendet? (Spiel-Messung nur ohne laufende Bewegung)
    dec_pulsed_last_frame: bool,
    /// Letzter DEC-Wechsel mit Kick: (Bilder seitdem, Richtung der Sternbewegung); None = keiner offen
    frames_since_kicked_reversal: Option<(u32, i8)>,
    /// DEC-Pulse aussetzen, RA weiter führen (Drift-Messung der Polausrichtung). Die App setzt
    /// das vor jedem Schritt; das Spiel wird in dieser Zeit nicht beobachtet.
    pub dec_output_paused: bool,
}

impl GuideController {
    pub fn new() -> Self {
        Self {
            params: GuideParams::default(),
            kalman_ra: AxisKalman::new(),
            kalman_dec: AxisKalman::new(),
            last_dec_dir: 0,
            dec_rev_streak: 0,
            dec_committed_ms: 0.0,
            last_backlash_kick_ms: 0,
            live_dec_drift_as_s: 0.0,
            pa_drift_samples: 0,
            dec_gate: DecGate::new(),
            backlash: BacklashEstimator::new(0.0),
            innov_var_ra: 0.0,
            innov_var_dec: 0.0,
            innov_samples: 0,
            innov_hist_ra: VecDeque::with_capacity(INNOV_WINDOW),
            innov_hist_dec: VecDeque::with_capacity(INNOV_WINDOW),
            outlier_streak: 0,
            rejected_frames: 0,
            dec_output_paused: false,
            gate_suspended: false,
            last_ra_limited: false,
            last_dec_limited: false,
            limit_streak_ra: 0,
            limit_streak_dec: 0,
            dec_pulsed_last_frame: false,
            frames_since_kicked_reversal: None,
        }
    }

    pub fn reset(&mut self) {
        self.kalman_ra.reset();
        self.kalman_dec.reset();
        self.last_dec_dir = 0;
        self.dec_rev_streak = 0;
        self.dec_committed_ms = 0.0;
        self.last_backlash_kick_ms = 0;
        self.live_dec_drift_as_s = self.params.pa_dec_drift_arcsec_min / 60.0;
        self.kalman_dec.vel = self.live_dec_drift_as_s;
        self.pa_drift_samples = 0;
        self.dec_gate.reset();
        // Gelerntes Spiel gehört zur Montierung und bleibt; nur eine laufende Messung verfällt
        self.backlash.cancel_observation();
        self.innov_var_ra = 0.0;
        self.innov_var_dec = 0.0;
        self.innov_samples = 0;
        self.innov_hist_ra.clear();
        self.innov_hist_dec.clear();
        self.outlier_streak = 0;
        self.rejected_frames = 0;
        self.last_ra_limited = false;
        self.last_dec_limited = false;
        self.limit_streak_ra = 0;
        self.limit_streak_dec = 0;
        self.dec_pulsed_last_frame = false;
        self.frames_since_kicked_reversal = None;
    }

    /// Dither oder Lock-Verschiebung: Der Lock-Punkt springt absichtlich. Nur die Lage wird
    /// neu übernommen (Kovarianz aufgebläht); gelernte Drift, DEC-Getrieberichtung und
    /// -stellung, Spiel und Rauschstatistik bleiben. Der DEC-Richtungsentscheid beginnt neu
    /// (wie PHD2 `GuidingDithered` beim Resist-Switch).
    pub fn on_dither(&mut self) {
        self.kalman_ra.accept_jump();
        self.kalman_dec.accept_jump();
        self.dec_rev_streak = 0;
        self.dec_gate.reset();
        self.backlash.cancel_observation();
        self.frames_since_kicked_reversal = None;
        self.last_backlash_kick_ms = 0;
        self.outlier_streak = 0;
        self.limit_streak_ra = 0;
        self.limit_streak_dec = 0;
    }

    /// Übernimmt eine bekannte/gemessene Polfehler-DEC-Drift ("/min) direkt in die Vorsteuerung.
    pub fn seed_pa_drift(&mut self, dec_drift_arcsec_min: f64) {
        self.params.pa_dec_drift_arcsec_min = dec_drift_arcsec_min.clamp(-30.0, 30.0);
        self.live_dec_drift_as_s = self.params.pa_dec_drift_arcsec_min / 60.0;
        self.kalman_dec.vel = self.live_dec_drift_as_s;
    }

    /// Neues gemessenes / eingestelltes DEC-Spiel (Kalibrierung, Profil, Schieberegler).
    pub fn set_dec_backlash(&mut self, ms: f64) {
        self.params.dec_backlash_ms = ms.clamp(0.0, 3000.0);
        self.backlash.seed(self.params.dec_backlash_ms);
    }

    /// Aktuell geschätzte Polfehler-DEC-Drift in Bogensekunden pro Minute.
    pub fn live_dec_drift_arcsec_min(&self) -> f64 {
        self.live_dec_drift_as_s * 60.0
    }

    /// Mindest-Polfehler in Bogenminuten nach Scheiner-Formel (1' PA -> max. 0.2625 "/min DEC-Drift).
    pub fn live_pa_error_arcmin(&self) -> f64 {
        (self.live_dec_drift_arcsec_min().abs()) / 0.2625
    }

    /// Empfohlener Ein-Richtungs-DEC-Modus gegen Getriebespiel anhand der aktuellen Polardrift.
    pub fn recommended_dec_mode(&self) -> DecGuideMode {
        recommended_dec_mode_for(self.live_dec_drift_arcsec_min())
    }

    /// Meldet dem RA-Kalman die Himmelsverschiebung, die der tatsächlich gesendete Regler-Anteil
    /// des Pulses bewirkt (nach PPEC-Addition, cos(Dec)-Skalierung, Rundung und Mindestpuls).
    /// Überschreibt den in `step` vorläufig vermerkten Wert.
    pub fn commit_applied_ra(&mut self, sky_shift_arcsec: f64) {
        self.kalman_ra.record_control(sky_shift_arcsec);
    }

    /// Sanfter Wiedereinstieg nach Wolken-Überbrückung: Position neu fangen, gelernte Polardrift behalten.
    pub fn recover_from_cloud(&mut self) {
        self.kalman_ra.recover_from_cloud();
        self.kalman_dec.recover_from_cloud();
        self.last_backlash_kick_ms = 0;
        self.backlash.cancel_observation();
        self.outlier_streak = 0;
    }

    /// Rauschen einer DEC-Einzelmessung ("). Die Innovation ist im Wesentlichen die Differenz
    /// zweier Messungen (der Filter folgt der Messung eng), daher Streuung / √2.
    pub fn dec_noise_arcsec(&self, sigma_meas: f64) -> f64 {
        if self.innov_samples >= 5 {
            (self.innov_var_dec.sqrt() / std::f64::consts::SQRT_2).max(sigma_meas).max(0.02)
        } else {
            sigma_meas.max(0.15)
        }
    }

    /// Rauschen einer RA-Einzelmessung (").
    pub fn ra_noise_arcsec(&self, sigma_meas: f64) -> f64 {
        if self.innov_samples >= 5 {
            (self.innov_var_ra.sqrt() / std::f64::consts::SQRT_2).max(sigma_meas).max(0.02)
        } else {
            sigma_meas.max(0.15)
        }
    }

    /// Prüft eine Messung vor Korrektor und Regler gegen die Kalman-Vorhersage (χ²-Test über
    /// beide Achsen). Ersetzt die Sprungprüfung von PHD2 ("2× geglätteter Fehler") durch eine
    /// Schwelle aus der tatsächlich gemessenen Streuung.
    pub fn screen(&mut self, ra: f64, dec: f64, sigma_ra: f64, sigma_dec: f64, dt: f64) -> FrameVerdict {
        if !self.params.innovation_gate
            || self.gate_suspended
            || self.innov_samples < GATE_WARMUP_FRAMES
            || !self.kalman_ra.is_initialized()
            || !self.kalman_dec.is_initialized()
        {
            self.outlier_streak = 0;
            return FrameVerdict::Accept;
        }
        let (nu_ra, p_ra) = self.kalman_ra.predicted_innovation(ra, dt, Q_POS_RA);
        let (nu_dec, p_dec) = self.kalman_dec.predicted_innovation(dec, dt, Q_POS_DEC);
        let s_ra = (p_ra + sigma_ra * sigma_ra).max(self.innov_var_ra).max(1e-4);
        let s_dec = (p_dec + sigma_dec * sigma_dec).max(self.innov_var_dec).max(1e-4);
        let d2 = nu_ra * nu_ra / s_ra + nu_dec * nu_dec / s_dec;
        if !d2.is_finite() || d2 <= CHI2_2DOF_999 {
            self.outlier_streak = 0;
            return FrameVerdict::Accept;
        }
        self.outlier_streak += 1;
        if self.outlier_streak >= JUMP_CONFIRM_FRAMES {
            self.outlier_streak = 0;
            self.kalman_ra.accept_jump();
            self.kalman_dec.accept_jump();
            self.backlash.cancel_observation();
            FrameVerdict::AcceptJump
        } else {
            self.rejected_frames += 1;
            FrameVerdict::Reject
        }
    }

    /// Verworfenes Bild: Filter nur fortschreiben, keine Korrektur.
    pub fn skip_frame(&mut self, dt: f64) {
        self.kalman_ra.predict_only(dt, Q_POS_RA, Q_VEL_RA);
        self.kalman_dec.predict_only(dt, Q_POS_DEC, Q_VEL_DEC);
        self.backlash.cancel_observation();
        self.last_backlash_kick_ms = 0;
        self.dec_pulsed_last_frame = false;
    }

    /// Gekappte Pulse mitzählen (nach dem endgültigen Puls). Liefert eine Warnung, sobald eine
    /// Achse [`LIMIT_WARN_STREAK`]-mal in Folge am Maximum lag (und danach alle weiteren 5-mal).
    pub fn note_limits(&mut self, ra_limited: bool, dec_limited: bool) -> Option<LimitWarning> {
        self.limit_streak_ra = if ra_limited { self.limit_streak_ra + 1 } else { 0 };
        self.limit_streak_dec = if dec_limited { self.limit_streak_dec + 1 } else { 0 };
        let hit = |s: u32| s >= LIMIT_WARN_STREAK && s % LIMIT_WARN_STREAK == 0;
        let w = LimitWarning {
            ra: hit(self.limit_streak_ra),
            dec: hit(self.limit_streak_dec),
        };
        (w.ra || w.dec).then_some(w)
    }

    fn update_innovation_stats(&mut self) {
        let (nr, nd) = (self.kalman_ra.last_innovation, self.kalman_dec.last_innovation);
        // Beim Settling (Dither) springt die Lage absichtlich: kein Beitrag zum Rauschmaß
        if self.gate_suspended || !nr.is_finite() || !nd.is_finite() {
            return;
        }
        // Robuste Streuung (1.4826 · Median |ν|) über ein gleitendes Fenster: einzelne große
        // Innovationen (Ausreißer, Pulsverzögerung) verzerren die Schätzung nicht.
        fn robust_var(hist: &mut VecDeque<f64>, nu: f64) -> f64 {
            if hist.len() >= INNOV_WINDOW {
                hist.pop_front();
            }
            hist.push_back(nu.abs());
            let mut v: Vec<f64> = hist.iter().copied().collect();
            v.sort_by(|a, b| a.total_cmp(b));
            let n = v.len();
            let med = if n % 2 == 1 { v[n / 2] } else { 0.5 * (v[n / 2 - 1] + v[n / 2]) };
            (1.4826 * med).powi(2)
        }
        self.innov_var_ra = robust_var(&mut self.innov_hist_ra, nr);
        self.innov_var_dec = robust_var(&mut self.innov_hist_dec, nd);
        self.innov_samples = self.innov_samples.saturating_add(1);
    }

    /// Wolken-Überbrückung (Blind Coasting): Wenn alle Sterne weg sind, führt Argus rein über
    /// das bekannte PPEC-Montierungsmodell (RA) + gedämpfte Polardrift (DEC) weiter!
    pub fn blind_coast_step(
        &self,
        ppec_ff_ra_as: f64,
        dt: f64,
        cloud_elapsed_s: f64,
    ) -> PulseCommand {
        if !self.params.enabled || cloud_elapsed_s > 180.0 {
            return PulseCommand::default();
        }
        let rate_ra = self.params.guide_rate_arcsec_s.max(0.5);
        let rate_dec = self.params.dec_rate().max(0.5);
        let dt = dt.clamp(0.05, 5.0);
        // Drift-Rate klingt über ~60s sanft ab (kein Weglaufen), PPEC bleibt bis ~3 Min stabil
        let vel_decay = (-cloud_elapsed_s / 60.0).exp();
        let pe_decay = (-cloud_elapsed_s / 180.0).exp();

        let cmd_ra = (ppec_ff_ra_as * pe_decay - self.kalman_ra.vel * dt * 0.55 * vel_decay)
            .clamp(-1.2, 1.2);
        let dec_vel_eff = if self.params.pa_drift_ff_enabled && self.live_dec_drift_as_s.abs() > 1e-4 {
            self.live_dec_drift_as_s
        } else {
            self.kalman_dec.vel
        };
        let cmd_dec = (-dec_vel_eff * dt * 0.75 * vel_decay).clamp(-0.6, 0.6);

        let mut out = PulseCommand::default();

        let ra_ms = ((cmd_ra.abs() / rate_ra) * 1000.0).round() as u32;
        if ra_ms >= MIN_PULSE_MS {
            let pos_dir = if self.params.invert_ra {
                cmd_ra < 0.0
            } else {
                cmd_ra > 0.0
            };
            out.ra_dir = Some(if pos_dir { 2 } else { 3 });
            out.ra_ms = ra_ms.min(self.params.max_ra_ms);
            out.ra_signed_ms = if cmd_ra > 0.0 {
                out.ra_ms as i32
            } else {
                -(out.ra_ms as i32)
            };
        }

        let dec_ms = ((cmd_dec.abs() / rate_dec) * 1000.0).round() as u32;
        if dec_ms >= MIN_PULSE_MS {
            let pos_dir = if self.params.invert_dec {
                cmd_dec < 0.0
            } else {
                cmd_dec > 0.0
            };
            let allowed = match self.params.dec_guide_mode {
                DecGuideMode::Both => true,
                DecGuideMode::NorthOnly => pos_dir,
                DecGuideMode::SouthOnly => !pos_dir,
            };
            if allowed {
                out.dec_dir = Some(if pos_dir { 0 } else { 1 });
                out.dec_ms = dec_ms.min(self.params.max_dec_ms);
                out.dec_signed_ms = if cmd_dec > 0.0 {
                    out.dec_ms as i32
                } else {
                    -(out.dec_ms as i32)
                };
            }
        }

        out
    }

    /// Berechnet aus der ArgusNet-Messung die RA- und DEC-Korrekturpulse.
    pub fn step(
        &mut self,
        ra_arcsec: f64,
        dec_arcsec: f64,
        sigma_ra: f64,
        sigma_dec: f64,
        dt: f64,
    ) -> PulseCommand {
        // Rauschen einer Einzelmessung vor dieser Messung (für Richtungsentscheid & Spiel-Messung)
        let dec_noise = self.dec_noise_arcsec(sigma_dec);

        let (est_ra, vel_ra) = self.kalman_ra.update(ra_arcsec, sigma_ra, dt, Q_POS_RA, Q_VEL_RA);
        let (est_dec, vel_dec) = self.kalman_dec.update(dec_arcsec, sigma_dec, dt, Q_POS_DEC, Q_VEL_DEC);
        self.update_innovation_stats();

        // Langsamer EMA-Schätzer (~35 s Zeitkonstante) für konstante Polfehler-DEC-Drift
        self.pa_drift_samples = self.pa_drift_samples.saturating_add(1);
        if self.pa_drift_samples >= 4 {
            let alpha = (dt / 35.0).clamp(0.005, 0.12);
            self.live_dec_drift_as_s =
                (1.0 - alpha) * self.live_dec_drift_as_s + alpha * vel_dec.clamp(-0.5, 0.5);
        }

        let rate_ra = self.params.guide_rate_arcsec_s.max(0.5);
        let rate_dec = self.params.dec_rate().max(0.5);
        let dt_c = dt.clamp(0.05, 10.0);

        // Lernendes Spiel: Änderungen von außen übernehmen, laufende Messung mit diesem Bild fortführen
        let adaptive_bl = self.params.backlash_mode == BacklashMode::Adaptive;
        if adaptive_bl && !self.dec_output_paused {
            self.backlash.sync_external(self.params.dec_backlash_ms);
            // Drift über die langsam geglättete DEC-Drift (nicht die Kalman-Geschwindigkeit: die
            // springt mit genau dem Rauschausschlag mit, der den Wechsel ausgelöst hat)
            self.backlash
                .on_frame(dec_arcsec, self.live_dec_drift_as_s * dt_c, rate_dec, dec_noise);
        }

        // Überschwing-Erkennung: Wechsel mit Kick, der nicht sofort umgekehrt wurde, gilt als gut
        if let Some((f, _)) = self.frames_since_kicked_reversal.as_mut() {
            *f += 1;
            if *f > 2 {
                self.frames_since_kicked_reversal = None;
                if adaptive_bl {
                    self.backlash.note_reversal_outcome(false);
                }
            }
        }

        // DEC-Richtungsentscheid auf der Rohmessung (wie PHD2), Seite gilt für die Korrektur
        let algo = self.params.dec_algorithm;
        self.dec_gate
            .evaluate(algo, dec_arcsec, dec_noise, self.params.min_move_arcsec);
        let gate_side = self.dec_gate.side();

        if !self.params.enabled {
            self.last_ra_limited = false;
            self.last_dec_limited = false;
            if adaptive_bl {
                self.params.dec_backlash_ms = self.backlash.publish();
            }
            return PulseCommand::default();
        }

        let ff = if self.params.use_kalman {
            self.params.drift_feedforward
        } else {
            0.0
        };

        let (pos_ra, pos_dec) = if self.params.use_kalman {
            (est_ra, est_dec)
        } else {
            (ra_arcsec, dec_arcsec)
        };

        // Proaktive Polfehler-Vorsteuerung (ohne Doppelzählung mit Kalman-vel_dec!)
        let pa_ff_as_s = if self.params.pa_drift_ff_enabled {
            self.live_dec_drift_as_s
        } else {
            0.0
        };
        let dec_ff_term = (pa_ff_as_s + ff * (vel_dec - pa_ff_as_s)) * dt;

        // Gewünschte Verschiebung in Bildkoordinaten (negativ zur Abweichung -> zurück auf 0)
        let mut cmd_ra_arcsec = if pos_ra.abs() >= self.params.min_move_arcsec {
            -(self.params.aggression_ra * pos_ra + ff * vel_ra * dt)
        } else {
            -(ff * vel_ra * dt)
        };

        let mut cmd_dec_arcsec = if algo == DecAlgorithm::ArgusClassic {
            if pos_dec.abs() >= self.params.min_move_arcsec {
                -(self.params.aggression_dec * pos_dec + dec_ff_term)
            } else {
                -dec_ff_term
            }
        } else {
            // Positionskorrektur nur auf der freigegebenen Seite; Vorsteuerung nur, wenn sie nicht
            // gegen die freigegebene Seite arbeitet (sonst Ping-Pong durch die Hintertür)
            let pos_ok = pos_dec.abs() >= self.params.min_move_arcsec
                && gate_side != 0
                && signum_i8(pos_dec) == gate_side;
            let ff_ok = gate_side == 0 || signum_i8(dec_ff_term) == gate_side || dec_ff_term == 0.0;
            let pos_term = if pos_ok { self.params.aggression_dec * pos_dec } else { 0.0 };
            let ff_term = if ff_ok { dec_ff_term } else { 0.0 };
            -(pos_term + ff_term)
        };

        // Maximalpuls begrenzen
        let max_ra_as = rate_ra * (self.params.max_ra_ms as f64 / 1000.0);
        let max_dec_as = rate_dec * (self.params.max_dec_ms as f64 / 1000.0);
        self.last_ra_limited = cmd_ra_arcsec.abs() > max_ra_as;
        self.last_dec_limited = cmd_dec_arcsec.abs() > max_dec_as;
        cmd_ra_arcsec = cmd_ra_arcsec.clamp(-max_ra_as, max_ra_as);
        cmd_dec_arcsec = cmd_dec_arcsec.clamp(-max_dec_as, max_dec_as);
        if self.dec_output_paused {
            cmd_dec_arcsec = 0.0;
            self.last_dec_limited = false;
        }

        let mut out = PulseCommand::default();

        // RA-Puls (Mindestpuls, damit Relais/Motoren sauber reagieren)
        let ra_ms = ((cmd_ra_arcsec.abs() / rate_ra) * 1000.0).round() as u32;
        if ra_ms >= MIN_PULSE_MS {
            let applied = cmd_ra_arcsec.signum() * (ra_ms as f64 / 1000.0) * rate_ra;
            self.kalman_ra.record_control(applied);

            let pos_dir = if self.params.invert_ra {
                cmd_ra_arcsec < 0.0
            } else {
                cmd_ra_arcsec > 0.0
            };
            // ASCOM: 2 = East (+X), 3 = West (-X)
            out.ra_dir = Some(if pos_dir { 2 } else { 3 });
            out.ra_ms = ra_ms;
            out.ra_signed_ms = if cmd_ra_arcsec > 0.0 {
                ra_ms as i32
            } else {
                -(ra_ms as i32)
            };
        }

        // DEC-Puls inkl. Richtungsmodus, Resist-Switch & Slack-Tracking-Backlash-Kompensation
        self.last_backlash_kick_ms = 0;
        let committed_cap = (self.params.dec_backlash_ms * 2.0).max(2500.0);
        let dec_ms = ((cmd_dec_arcsec.abs() / rate_dec) * 1000.0).round() as u32;
        if dec_ms >= MIN_PULSE_MS {
            let pos_dir = if self.params.invert_dec {
                cmd_dec_arcsec < 0.0
            } else {
                cmd_dec_arcsec > 0.0
            };
            let allowed = match self.params.dec_guide_mode {
                DecGuideMode::Both => true,
                DecGuideMode::NorthOnly => pos_dir,
                DecGuideMode::SouthOnly => !pos_dir,
            };
            if allowed {
                let new_dir: i8 = if pos_dir { 1 } else { -1 };
                let is_reversal = self.last_dec_dir != 0 && new_dir == -self.last_dec_dir;
                let star_dir = signum_i8(cmd_dec_arcsec);

                // Klassischer Argus-Resist-Switch bei aktivem Backlash: ignoriert 1-Frame-Hüpfer
                let mut suppress_reversal = false;
                if algo == DecAlgorithm::ArgusClassic {
                    if is_reversal && self.params.dec_backlash_ms > 30.0 {
                        self.dec_rev_streak = self.dec_rev_streak.saturating_add(1);
                        let fast_switch_thresh = (self.params.min_move_arcsec * 3.0).max(0.45);
                        if self.dec_rev_streak < 2 && pos_dec.abs() < fast_switch_thresh {
                            suppress_reversal = true;
                        }
                    } else {
                        self.dec_rev_streak = 0;
                    }
                }

                if !suppress_reversal {
                    // Nur den effektiven optischen Anteil an Kalman melden (Backlash-Leerweg bewegt den Stern nicht!)
                    let applied = cmd_dec_arcsec.signum() * (dec_ms as f64 / 1000.0) * rate_dec;
                    self.kalman_dec.record_control(applied);

                    let kick_ms = if is_reversal {
                        let committed = self.dec_committed_ms;
                        self.dec_rev_streak = 0;
                        self.dec_committed_ms = dec_ms as f64;
                        match self.params.backlash_mode {
                            BacklashMode::FixedFactor if self.params.dec_backlash_ms > 15.0 => {
                                // Nur den tatsächlich verbrauchten Flanken-Leerweg kompensieren (verhindert Ping-Pong!)
                                let eff_slack = committed.min(self.params.dec_backlash_ms);
                                (eff_slack * self.params.dec_backlash_comp_factor.clamp(0.0, 1.0))
                                    .round()
                                    .clamp(0.0, 500.0) as u32
                            }
                            BacklashMode::FixedFactor => 0,
                            BacklashMode::Adaptive => {
                                let kick = self.backlash.kick_ms(committed).round() as u32;
                                let kick = kick.min(self.params.max_dec_ms.saturating_sub(dec_ms));
                                // Messen nur, wenn im Bild davor kein DEC-Puls lief (sonst ist
                                // dessen Bewegung noch unterwegs); Start = Messung im Wechselbild
                                if self.dec_pulsed_last_frame {
                                    self.backlash.cancel_observation();
                                } else {
                                    // Start = Rohmessung (Versuche mit der Kalman-Vorhersage als Start
                                    // haben im Sim zu Überkompensation geführt)
                                    self.backlash.begin(
                                        dec_arcsec,
                                        star_dir,
                                        (dec_ms + kick) as f64,
                                        committed,
                                    );
                                }
                                kick
                            }
                        }
                    } else {
                        self.dec_committed_ms =
                            (self.dec_committed_ms + dec_ms as f64).min(committed_cap);
                        if adaptive_bl {
                            self.backlash.note_pulse(star_dir, dec_ms as f64);
                        }
                        0
                    };
                    self.last_dec_dir = new_dir;

                    if is_reversal {
                        // Folgt dieser Wechsel binnen 2 Bildern auf einen Wechsel mit Kick, und liegt
                        // der Stern dabei deutlich jenseits des Ziels in Kick-Richtung, war der Kick
                        // zu groß (Überschwinger). Rausch-Wechsel ohne Überschießen zählen als gut.
                        if let Some((_, kick_dir)) = self.frames_since_kicked_reversal.take() {
                            if adaptive_bl {
                                let overshot = signum_i8(dec_arcsec) == kick_dir
                                    && dec_arcsec.abs() > 2.0 * dec_noise;
                                self.backlash.note_reversal_outcome(overshot);
                            }
                        }
                        if kick_ms > 0 {
                            self.frames_since_kicked_reversal = Some((0, star_dir));
                        }
                    }

                    let max_dec = self.params.max_dec_ms.max(dec_ms);
                    if dec_ms + kick_ms > max_dec {
                        self.last_dec_limited = true;
                    }
                    let total_dec_ms = (dec_ms + kick_ms).min(max_dec);
                    self.last_backlash_kick_ms = total_dec_ms.saturating_sub(dec_ms);

                    // ASCOM: 0 = North (+Y), 1 = South (-Y)
                    out.dec_dir = Some(if pos_dir { 0 } else { 1 });
                    out.dec_ms = total_dec_ms;
                    out.dec_signed_ms = if cmd_dec_arcsec > 0.0 {
                        total_dec_ms as i32
                    } else {
                        -(total_dec_ms as i32)
                    };
                }
            }
        } else {
            self.dec_rev_streak = 0;
        }

        self.dec_pulsed_last_frame = out.dec_ms > 0;

        if adaptive_bl {
            self.params.dec_backlash_ms = self.backlash.publish();
        }

        out
    }
}

/// Ein-Richtungs-DEC-Empfehlung aus einer DEC-Drift ("/min): Stern driftet nach Nord (+DEC)
/// -> Korrektur nur nach Süd, und umgekehrt.
pub fn recommended_dec_mode_for(dec_drift_arcsec_min: f64) -> DecGuideMode {
    if dec_drift_arcsec_min > 0.15 {
        DecGuideMode::SouthOnly
    } else if dec_drift_arcsec_min < -0.15 {
        DecGuideMode::NorthOnly
    } else {
        DecGuideMode::Both
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_dec_output_keeps_ra_guiding() {
        let mut ctrl = GuideController::new();
        ctrl.params.use_kalman = false;
        ctrl.dec_output_paused = true;
        let p = ctrl.step(1.5, 2.0, 0.1, 0.1, 1.0);
        assert!(p.ra_dir.is_some());
        assert_eq!((p.dec_dir, p.dec_ms, p.dec_signed_ms), (None, 0, 0));
        ctrl.dec_output_paused = false;
        assert!(ctrl.step(1.5, 2.0, 0.1, 0.1, 1.0).dec_dir.is_some());
    }

    #[test]
    fn dec_backlash_kick_uses_resist_switch_and_slack_tracking() {
        let mut ctrl = GuideController::new();
        ctrl.params.use_kalman = false;
        ctrl.params.dec_backlash_ms = 400.0;
        ctrl.params.dec_backlash_comp_factor = 0.70;
        ctrl.params.dec_algorithm = DecAlgorithm::ArgusClassic;
        ctrl.params.aggression_dec = 1.0;

        // 1) Zwei Pulse nach Süd (je 200 ms -> volle 400 ms Flanke aufgebaut): kein Kick
        let p1 = ctrl.step(0.0, 1.5, 0.1, 0.1, 1.0);
        assert_eq!(p1.dec_dir, Some(1));
        assert_eq!(ctrl.last_backlash_kick_ms, 0);
        let p2 = ctrl.step(0.0, 1.5, 0.1, 0.1, 1.0);
        assert_eq!(p2.dec_dir, Some(1));
        assert_eq!(ctrl.last_backlash_kick_ms, 0);

        // 2) Kleiner 1-Frame Seeing-Hüpfer nach Nord (-0.25"): Resist-Switch blockiert Ping-Pong!
        let p_bounce = ctrl.step(0.0, -0.25, 0.1, 0.1, 1.0);
        assert_eq!(p_bounce.dec_dir, None);

        // 3) Zweiter Frame in Folge nach Nord (-0.25") -> echter Richtungswechsel + 280 ms Kick!
        let p3 = ctrl.step(0.0, -0.25, 0.1, 0.1, 1.0);
        assert_eq!(p3.dec_dir, Some(0));
        assert_eq!(ctrl.last_backlash_kick_ms, 280);
    }

    #[test]
    fn dither_keeps_learned_drift_and_dec_direction() {
        let mut ctrl = GuideController::new();
        // Konstante RA-Drift von 0.2 "/s lernen (Stern läuft ungeregelt weg)
        for i in 0..40 {
            let _ = ctrl.step(0.2 * i as f64, 1.5, 0.1, 0.1, 1.0);
        }
        let vel_before = ctrl.kalman_ra.vel;
        let dir_before = ctrl.last_dec_dir;
        assert!(vel_before > 0.1, "Drift nicht gelernt: {vel_before}");
        assert_ne!(dir_before, 0);

        ctrl.on_dither();
        assert_eq!(ctrl.kalman_ra.vel, vel_before);
        assert_eq!(ctrl.last_dec_dir, dir_before);

        // Erste Messung nach dem Dither 10" daneben: Lage wird übernommen, Drift kaum gestört
        let _ = ctrl.step(8.0 + 10.0, 11.5, 0.1, 0.1, 1.0);
        assert!((ctrl.kalman_ra.pos - 18.0).abs() < 0.5, "pos {}", ctrl.kalman_ra.pos);
        assert!((ctrl.kalman_ra.vel - vel_before).abs() < 0.05, "vel {}", ctrl.kalman_ra.vel);
    }

    #[test]
    fn blind_coast_sends_ppec_and_dec_drift_and_tapers_off() {
        let mut ctrl = GuideController::new();
        ctrl.kalman_dec.vel = 0.25; // +0.25 "/s DEC-Polardrift
        let p_early = ctrl.blind_coast_step(-0.6, 1.0, 5.0);
        assert!(p_early.ra_dir.is_some());
        assert!(p_early.dec_dir.is_some());

        // Nach > 180s Wolken schaltet Blind-Coasting sicher ab
        let p_late = ctrl.blind_coast_step(-0.6, 1.0, 200.0);
        assert!(p_late.ra_dir.is_none());
        assert!(p_late.dec_dir.is_none());
    }

    #[test]
    fn polar_alignment_drift_feedforward_and_arcmin_estimate() {
        let mut ctrl = GuideController::new();
        ctrl.params.pa_drift_ff_enabled = true;
        ctrl.params.guide_rate_arcsec_s = 7.5;
        // 2.625 "/min DEC-Drift entspricht exakt 10.0' Mindest-Polfehler
        ctrl.seed_pa_drift(2.625);
        assert!((ctrl.live_pa_error_arcmin() - 10.0).abs() < 0.05);
        assert_eq!(ctrl.recommended_dec_mode(), DecGuideMode::SouthOnly);

        // Auch bei 0.0" aktueller Ablage (innerhalb Min-Move!) feuert die proaktive Vorsteuerung!
        let p = ctrl.step(0.0, 0.0, 0.1, 0.1, 4.0);
        assert_eq!(p.dec_dir, Some(1)); // Süd gegen +DEC-Drift
        assert!(p.dec_ms >= 15);
    }

    /// Simulierte DEC-Achse: wahre Position x ("), Seeing als Messrauschen, Drift, Getriebespiel
    /// `backlash_ms` als Leerweg im Getriebe (Ritzelstellung `gear_ms` zwischen 0 und Spiel: erst
    /// wenn der Leerweg in Pulsrichtung durchfahren ist, bewegt sich der Stern), Pulswirkung zu
    /// 60 % im nächsten und 40 % im übernächsten Bild.
    pub(crate) struct DecSim {
        pub x: f64,
        pending: f64,
        gear_ms: f64,
        pub backlash_ms: f64,
        pub rate: f64,
        pub drift_as_s: f64,
        pub seeing: f64,
        noise: crate::control::dec_gate::tests::Noise,
    }

    impl DecSim {
        pub(crate) fn new(backlash_ms: f64, drift_as_s: f64, seeing: f64, seed: u64) -> Self {
            Self {
                x: 0.0,
                pending: 0.0,
                gear_ms: 0.0,
                backlash_ms,
                rate: 7.5,
                drift_as_s,
                seeing,
                noise: crate::control::dec_gate::tests::Noise::new(seed),
            }
        }

        /// Puls in Sternrichtung `dir` (+1 / -1) mit `ms`; liefert die wirksame Bewegung (").
        fn pulse(&mut self, dir: i8, ms: f64) -> f64 {
            // gear_ms = 0: an der Minus-Flanke eingekuppelt, = backlash_ms: an der Plus-Flanke
            let travel = if dir > 0 {
                ms.min(self.backlash_ms - self.gear_ms)
            } else {
                ms.min(self.gear_ms)
            };
            self.gear_ms += dir as f64 * travel;
            dir as f64 * (ms - travel) / 1000.0 * self.rate
        }

        /// Ein Bild: Bewegung anwenden, Messung liefern.
        pub(crate) fn frame(&mut self, dt: f64) -> f64 {
            self.x += self.pending + self.drift_as_s * dt;
            self.pending = 0.0;
            self.x + self.seeing * self.noise.gauss()
        }

        pub(crate) fn apply(&mut self, cmd: &PulseCommand) {
            if cmd.dec_ms == 0 {
                return;
            }
            let dir = if cmd.dec_signed_ms > 0 { 1 } else { -1 };
            let mv = self.pulse(dir, cmd.dec_ms as f64);
            self.x += 0.6 * mv;
            self.pending += 0.4 * mv;
        }
    }

    /// (RMS der wahren Position, Anzahl Richtungswechsel, Anzahl DEC-Pulse) über `frames` Bilder.
    pub(crate) fn run_dec_loop(
        ctrl: &mut GuideController,
        sim: &mut DecSim,
        frames: usize,
    ) -> (f64, usize, usize) {
        let dt = 2.0;
        let mut sum_sq = 0.0;
        let mut reversals = 0;
        let mut pulses = 0;
        let mut last = 0i32;
        for i in 0..frames {
            let z = sim.frame(dt);
            let cmd = ctrl.step(0.0, z, 0.05, 0.05, dt);
            sim.apply(&cmd);
            if cmd.dec_ms > 0 {
                pulses += 1;
                let s = cmd.dec_signed_ms.signum();
                if last != 0 && s != last {
                    reversals += 1;
                }
                last = s;
            }
            if i >= 50 {
                sum_sq += sim.x * sim.x;
            }
        }
        ((sum_sq / (frames - 50) as f64).sqrt(), reversals, pulses)
    }

    fn controller_with(algo: DecAlgorithm, min_move: f64, backlash_ms: f64) -> GuideController {
        let mut ctrl = GuideController::new();
        ctrl.params.min_move_arcsec = min_move;
        ctrl.params.dec_algorithm = algo;
        ctrl.params.pa_drift_ff_enabled = false;
        ctrl.set_dec_backlash(backlash_ms);
        ctrl
    }

    #[test]
    #[ignore = "Messlauf: cargo test --lib dec_algorithm_report -- --ignored --nocapture"]
    fn dec_algorithm_report() {
        for &(bl, drift, seeing, mm) in &[
            (0.0, 0.0, 0.3, 0.08),
            (0.0, 0.01, 0.3, 0.08),
            (400.0, 0.0, 0.3, 0.08),
            (400.0, 0.02, 0.3, 0.08),
            (400.0, 0.02, 0.3, 0.30),
            (800.0, 0.01, 0.5, 0.15),
        ] {
            for algo in [DecAlgorithm::ArgusClassic, DecAlgorithm::ResistSwitch, DecAlgorithm::Sequential] {
                for mode in [BacklashMode::FixedFactor, BacklashMode::Adaptive] {
                    let (mut rms_sum, mut rev_sum, mut pul_sum) = (0.0, 0, 0);
                    let mut est_last = 0.0;
                    for seed in 0..5 {
                        let mut ctrl = controller_with(algo, mm, bl);
                        ctrl.params.backlash_mode = mode;
                        let mut sim = DecSim::new(bl, drift, seeing, 11 + seed);
                        let (r, rev, p) = run_dec_loop(&mut ctrl, &mut sim, 800);
                        est_last = ctrl.params.dec_backlash_ms;
                        rms_sum += r;
                        rev_sum += rev;
                        pul_sum += p;
                    }
                    println!(
                        "BL {bl:4.0} drift {drift:.2} seeing {seeing:.1} mm {mm:.2} | {algo:?}/{mode:?}: RMS {:.3}\" rev {} pulses {} | BL-Schätzung {:.0} ms",
                        rms_sum / 5.0,
                        rev_sum / 5,
                        pul_sum / 5,
                        est_last
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "Messlauf: cargo test --lib sequential_tuning_sweep -- --ignored --nocapture"]
    fn sequential_tuning_sweep() {
        let scenarios = [
            (0.0, 0.0, 0.3, 0.08),
            (400.0, 0.0, 0.3, 0.08),
            (400.0, 0.02, 0.3, 0.08),
            (400.0, 0.02, 0.3, 0.30),
            (800.0, 0.01, 0.5, 0.15),
            (150.0, 0.005, 0.2, 0.10),
        ];
        let eval = |algo: DecAlgorithm, f: f64, h: f64| {
            let (mut rms, mut rev) = (0.0, 0usize);
            for &(bl, drift, seeing, mm) in &scenarios {
                for seed in 0..4 {
                    let mut ctrl = controller_with(algo, mm, bl);
                    ctrl.params.backlash_mode = BacklashMode::Adaptive;
                    ctrl.dec_gate.seq_delta_sigma = f;
                    ctrl.dec_gate.seq_threshold = h;
                    let mut sim = DecSim::new(bl, drift, seeing, 101 + seed);
                    let (r, rv, _) = run_dec_loop(&mut ctrl, &mut sim, 800);
                    rms += r / seeing;
                    rev += rv;
                }
            }
            (rms / (scenarios.len() * 4) as f64, rev / (scenarios.len() * 4))
        };
        let eval_q = |f: f64, h: f64, q: f64| {
            let (mut rms, mut rev) = (0.0, 0usize);
            for &(bl, drift, seeing, mm) in &scenarios {
                for seed in 0..4 {
                    let mut ctrl = controller_with(DecAlgorithm::Sequential, mm, bl);
                    ctrl.params.backlash_mode = BacklashMode::Adaptive;
                    ctrl.dec_gate.seq_delta_sigma = f;
                    ctrl.dec_gate.seq_threshold = h;
                    ctrl.dec_gate.seq_fast_sigma = q;
                    let mut sim = DecSim::new(bl, drift, seeing, 101 + seed);
                    let (r, rv, _) = run_dec_loop(&mut ctrl, &mut sim, 800);
                    rms += r / seeing;
                    rev += rv;
                }
            }
            (rms / (scenarios.len() * 4) as f64, rev / (scenarios.len() * 4))
        };
        let (r, v) = eval(DecAlgorithm::ArgusClassic, 1.0, 4.6);
        println!("Classic: rel RMS {r:.3} rev {v}");
        let (r, v) = eval(DecAlgorithm::ResistSwitch, 1.0, 4.6);
        println!("ResistSwitch: rel RMS {r:.3} rev {v}");
        for q in [3.0, 2.0, 1.5] {
            for f in [0.5, 1.0] {
                for h in [1.0, 2.5] {
                    let (r, v) = eval_q(f, h, q);
                    println!("Sequential f {f:.2} h {h:.1} fast {q:.1}: rel RMS {r:.3} rev {v}");
                }
            }
        }
    }

    /// Lernende Spielkompensation im geschlossenen Regelkreis (simulierte Montierung mit echtem
    /// Getriebe-Leerweg). Unterschätzen ist die ungefährliche Seite (kostet im Simulator kaum RMS),
    /// Überkompensation schaukelt die DEC-Achse auf: Daher asymmetrische Grenzen.
    #[test]
    fn adaptive_backlash_learns_in_closed_loop() {
        for algo in [DecAlgorithm::ArgusClassic, DecAlgorithm::ResistSwitch] {
            for (true_bl, seed_bl) in [(500.0, 150.0), (200.0, 700.0), (900.0, 300.0)] {
                let mut ctrl = controller_with(algo, 0.1, seed_bl);
                ctrl.params.backlash_mode = BacklashMode::Adaptive;
                let mut sim = DecSim::new(true_bl, 0.01, 0.2, 5);
                run_dec_loop(&mut ctrl, &mut sim, 4000);
                let est = ctrl.params.dec_backlash_ms;
                println!("{algo:?} true {true_bl} seed {seed_bl}: estimate {est} ({} events)", ctrl.backlash.events);
                if seed_bl > true_bl {
                    assert!(est < 1.3 * true_bl, "{algo:?} true {true_bl} seed {seed_bl}: lernt nicht herunter ({est})");
                } else {
                    assert!(est <= 1.15 * true_bl, "{algo:?} true {true_bl} seed {seed_bl}: zu hoch ({est})");
                    // ResistSwitch schickt kleine Pulse: bei großem Spiel bleibt die Messung im Rauschen,
                    // die Schätzung darf dann nur nicht wegdriften (Unterkompensation ist die sichere Seite)
                    let floor = if algo == DecAlgorithm::ArgusClassic { 0.8 * true_bl } else { 0.8 * seed_bl };
                    assert!(est >= floor, "{algo:?} true {true_bl} seed {seed_bl}: zu niedrig ({est})");
                }
            }
        }
    }

    /// Geschlossener Regelkreis mit Bildprüfung wie in der App: verworfene Bilder schreiben den
    /// Filter nur fort. `disturb(i, sim)` darf Messung oder Stern verändern (Ausreißer / Sprung).
    fn run_gated(
        ctrl: &mut GuideController,
        sim: &mut DecSim,
        frames: usize,
        mut disturb: impl FnMut(usize, &mut DecSim) -> f64,
    ) -> Vec<FrameVerdict> {
        let dt = 2.0;
        let mut ra_noise = crate::control::dec_gate::tests::Noise::new(99);
        let mut verdicts = Vec::with_capacity(frames);
        for i in 0..frames {
            let z = sim.frame(dt) + disturb(i, sim);
            let ra = sim.seeing * ra_noise.gauss();
            let v = ctrl.screen(ra, z, 0.05, 0.05, dt);
            verdicts.push(v);
            if v == FrameVerdict::Reject {
                ctrl.skip_frame(dt);
                continue;
            }
            let cmd = ctrl.step(ra, z, 0.05, 0.05, dt);
            ctrl.commit_applied_ra(0.0);
            sim.apply(&cmd);
        }
        verdicts
    }

    fn gated_controller(backlash_ms: f64) -> GuideController {
        let mut ctrl = controller_with(DecAlgorithm::ArgusClassic, 0.1, backlash_ms);
        ctrl.params.innovation_gate = true;
        ctrl
    }

    #[test]
    fn innovation_gate_is_off_by_default() {
        assert!(!GuideParams::default().innovation_gate);
        let mut ctrl = GuideController::new();
        let mut sim = DecSim::new(0.0, 0.0, 0.3, 3);
        let v = run_gated(&mut ctrl, &mut sim, 400, |i, _| if i == 300 { 5.0 } else { 0.0 });
        assert!(v.iter().all(|&v| v == FrameVerdict::Accept));
    }

    #[test]
    fn innovation_gate_rarely_rejects_clean_frames() {
        for bl in [0.0, 400.0] {
            let mut ctrl = gated_controller(bl);
            let mut sim = DecSim::new(bl, 0.01, 0.3, 11);
            let v = run_gated(&mut ctrl, &mut sim, 1500, |_, _| 0.0);
            let rejected = v.iter().filter(|&&v| v == FrameVerdict::Reject).count();
            assert!(rejected <= 15, "Spiel {bl} ms: {rejected} von 1500 sauberen Bildern verworfen");
        }
    }

    #[test]
    fn innovation_gate_rejects_single_outlier() {
        let mut ctrl = gated_controller(0.0);
        let mut sim = DecSim::new(0.0, 0.0, 0.3, 5);
        let mut x_before = 0.0;
        let v = run_gated(&mut ctrl, &mut sim, 330, |i, sim| {
            if i == 300 {
                x_before = sim.x;
                4.0
            } else {
                0.0
            }
        });
        assert_eq!(v[300], FrameVerdict::Reject);
        assert_eq!(v[301], FrameVerdict::Accept);
        // Kein Korrekturpuls auf den Ausreißer: der Stern bleibt, wo er war
        assert!((sim.x - x_before).abs() < 1.0, "Stern bei {:.2}\"", sim.x);
    }

    #[test]
    fn innovation_gate_accepts_real_jump_after_confirmation() {
        let mut ctrl = gated_controller(0.0);
        let mut sim = DecSim::new(0.0, 0.0, 0.3, 7);
        let v = run_gated(&mut ctrl, &mut sim, 360, |i, sim| {
            if i == 300 {
                sim.x += 4.0; // Stoß an die Montierung: der Stern steht wirklich woanders
            }
            0.0
        });
        // Der Stoß wirkt ab der Messung des folgenden Bildes
        // Spätestens im dritten Bild übernommen: als bestätigter Sprung, oder regulär, weil die
        // Vorhersage nach zwei übersprungenen Bildern unsicherer ist und der Sprung ins Gate passt
        assert_eq!(&v[301..303], &[FrameVerdict::Reject, FrameVerdict::Reject]);
        assert_ne!(v[303], FrameVerdict::Reject);
        assert!(sim.x.abs() < 1.0, "nach dem Sprung nicht zurückgeführt: {:.2}\"", sim.x);
    }
}
