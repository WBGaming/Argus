use serde::{Deserialize, Serialize};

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

/// 1D-Kalman-Filter für Position p (") und Drift-Geschwindigkeit v ("/s).
#[derive(Debug, Clone)]
pub struct AxisKalman {
    /// Geschätzte Position (")
    pub pos: f64,
    /// Geschätzte Drift-Geschwindigkeit ("/s)
    pub vel: f64,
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
            self.initialized = true;
            return (self.pos, self.vel);
        }

        // 1) Predict: x^- = F * x + B * u
        let pos_pred = self.pos + self.vel * dt + self.last_u_arcsec;
        let vel_pred = self.vel;

        // P^- = F * P * F^T + Q
        let p00 = self.p00 + dt * (self.p10 + self.p01) + dt * dt * self.p11 + q_pos * dt;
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
}

#[derive(Debug, Clone)]
pub struct GuideParams {
    pub enabled: bool,
    pub use_kalman: bool,
    /// Guide-Rate der Montierung ("/s), im Simulator 7.5 "/s (0.5x siderisch)
    pub guide_rate_arcsec_s: f64,
    /// Aggressivität (0.1 .. 1.0)
    pub aggression_ra: f64,
    pub aggression_dec: f64,
    /// Anteil der geschätzten Driftgeschwindigkeit als Feed-Forward (0.0 .. 1.0)
    pub drift_feedforward: f64,
    /// Min-Move-Totzone (")
    pub min_move_arcsec: f64,
    /// Maximaler Puls pro Step (ms)
    pub max_pulse_ms: u32,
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
}

impl Default for GuideParams {
    fn default() -> Self {
        Self {
            enabled: true,
            use_kalman: true,
            guide_rate_arcsec_s: 7.5,
            aggression_ra: 0.75,
            aggression_dec: 0.70,
            drift_feedforward: 0.55,
            min_move_arcsec: 0.10,
            max_pulse_ms: 1200,
            invert_ra: false,
            invert_dec: false,
            dec_backlash_ms: 0.0,
            dec_backlash_comp_factor: 0.60,
            dec_guide_mode: DecGuideMode::Both,
            pa_drift_ff_enabled: true,
            pa_dec_drift_arcsec_min: 0.0,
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

pub struct GuideController {
    pub params: GuideParams,
    pub kalman_ra: AxisKalman,
    pub kalman_dec: AxisKalman,
    /// Letzte kommandierte DEC-Richtung (+1 = Nord, -1 = Süd, 0 = unbekannt) für Backlash-Kompensation
    last_dec_dir: i8,
    /// Wie viele Frames in Folge DEC in die Gegenrichtung drückt (Resist-Switch gegen Seeing-Ping-Pong!)
    dec_rev_streak: u8,
    /// Wie weit die DEC-Achse in `last_dec_dir` tatsächlich ins Getriebespiel gefahren ist (ms)
    dec_committed_ms: f64,
    /// Zuletzt injizierter Backlash-Vorimpuls (ms) für Telemetrie
    pub last_backlash_kick_ms: u32,
    /// Langsam gefilterte Polfehler-DEC-Driftrate ("/s) für proaktive Vorsteuerung & Live-PA-Anzeige
    live_dec_drift_as_s: f64,
    pa_drift_samples: u32,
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
    }

    /// Übernimmt eine bekannte/gemessene Polfehler-DEC-Drift ("/min) direkt in die Vorsteuerung.
    pub fn seed_pa_drift(&mut self, dec_drift_arcsec_min: f64) {
        self.params.pa_dec_drift_arcsec_min = dec_drift_arcsec_min.clamp(-30.0, 30.0);
        self.live_dec_drift_as_s = self.params.pa_dec_drift_arcsec_min / 60.0;
        self.kalman_dec.vel = self.live_dec_drift_as_s;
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
        let d = self.live_dec_drift_arcsec_min();
        if d > 0.15 {
            // Stern driftet nach Nord (+DEC) -> Korrektur muss nach Süd
            DecGuideMode::SouthOnly
        } else if d < -0.15 {
            // Stern driftet nach Süd (-DEC) -> Korrektur muss nach Nord
            DecGuideMode::NorthOnly
        } else {
            DecGuideMode::Both
        }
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
        let rate = self.params.guide_rate_arcsec_s.max(0.5);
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

        let ra_ms = ((cmd_ra.abs() / rate) * 1000.0).round() as u32;
        if ra_ms >= MIN_PULSE_MS {
            let pos_dir = if self.params.invert_ra {
                cmd_ra < 0.0
            } else {
                cmd_ra > 0.0
            };
            out.ra_dir = Some(if pos_dir { 2 } else { 3 });
            out.ra_ms = ra_ms.min(self.params.max_pulse_ms);
            out.ra_signed_ms = if cmd_ra > 0.0 {
                out.ra_ms as i32
            } else {
                -(out.ra_ms as i32)
            };
        }

        let dec_ms = ((cmd_dec.abs() / rate) * 1000.0).round() as u32;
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
                out.dec_ms = dec_ms.min(self.params.max_pulse_ms);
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
        // Prozessrauschen: RA hat PE + Wind, DEC primär Drift + Wind
        let (est_ra, vel_ra) = self.kalman_ra.update(ra_arcsec, sigma_ra, dt, 0.12, 0.008);
        let (est_dec, vel_dec) = self.kalman_dec.update(dec_arcsec, sigma_dec, dt, 0.06, 0.004);

        // Langsamer EMA-Schätzer (~35 s Zeitkonstante) für konstante Polfehler-DEC-Drift
        self.pa_drift_samples = self.pa_drift_samples.saturating_add(1);
        if self.pa_drift_samples >= 4 {
            let alpha = (dt / 35.0).clamp(0.005, 0.12);
            self.live_dec_drift_as_s =
                (1.0 - alpha) * self.live_dec_drift_as_s + alpha * vel_dec.clamp(-0.5, 0.5);
        }

        if !self.params.enabled {
            return PulseCommand::default();
        }

        let rate = self.params.guide_rate_arcsec_s.max(0.5);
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
        let mut cmd_dec_arcsec = if pos_dec.abs() >= self.params.min_move_arcsec {
            -(self.params.aggression_dec * pos_dec + dec_ff_term)
        } else {
            -dec_ff_term
        };

        // Maximalpuls begrenzen
        let max_arcsec = rate * (self.params.max_pulse_ms as f64 / 1000.0);
        cmd_ra_arcsec = cmd_ra_arcsec.clamp(-max_arcsec, max_arcsec);
        cmd_dec_arcsec = cmd_dec_arcsec.clamp(-max_arcsec, max_arcsec);

        let mut out = PulseCommand::default();

        // RA-Puls (Mindestpuls, damit Relais/Motoren sauber reagieren)
        let ra_ms = ((cmd_ra_arcsec.abs() / rate) * 1000.0).round() as u32;
        if ra_ms >= MIN_PULSE_MS {
            let applied = cmd_ra_arcsec.signum() * (ra_ms as f64 / 1000.0) * rate;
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
        let dec_ms = ((cmd_dec_arcsec.abs() / rate) * 1000.0).round() as u32;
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

                // Resist-Switch bei aktivem Backlash: ignoriert 1-Frame Seeing-Hüpfer in Gegenrichtung!
                let mut suppress_reversal = false;
                if is_reversal && self.params.dec_backlash_ms > 30.0 {
                    self.dec_rev_streak = self.dec_rev_streak.saturating_add(1);
                    let fast_switch_thresh = (self.params.min_move_arcsec * 3.0).max(0.45);
                    if self.dec_rev_streak < 2 && pos_dec.abs() < fast_switch_thresh {
                        suppress_reversal = true;
                    }
                } else {
                    self.dec_rev_streak = 0;
                }

                if !suppress_reversal {
                    // Nur den effektiven optischen Anteil an Kalman melden (Backlash-Leerweg bewegt den Stern nicht!)
                    let applied = cmd_dec_arcsec.signum() * (dec_ms as f64 / 1000.0) * rate;
                    self.kalman_dec.record_control(applied);

                    let kick_ms = if is_reversal && self.params.dec_backlash_ms > 15.0 {
                        // Nur den tatsächlich verbrauchten Flanken-Leerweg kompensieren (verhindert Ping-Pong!)
                        let eff_slack = self.dec_committed_ms.min(self.params.dec_backlash_ms);
                        self.dec_rev_streak = 0;
                        self.dec_committed_ms = dec_ms as f64;
                        (eff_slack * self.params.dec_backlash_comp_factor.clamp(0.0, 1.0))
                            .round()
                            .clamp(0.0, 500.0) as u32
                    } else {
                        self.dec_committed_ms = (self.dec_committed_ms + dec_ms as f64)
                            .min(self.params.dec_backlash_ms.max(1200.0));
                        0
                    };
                    self.last_dec_dir = new_dir;

                    let total_dec_ms = (dec_ms + kick_ms).min(self.params.max_pulse_ms.max(dec_ms));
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

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dec_backlash_kick_uses_resist_switch_and_slack_tracking() {
        let mut ctrl = GuideController::new();
        ctrl.params.use_kalman = false;
        ctrl.params.dec_backlash_ms = 400.0;
        ctrl.params.dec_backlash_comp_factor = 0.70;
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
}