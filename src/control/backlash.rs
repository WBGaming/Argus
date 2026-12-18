//! DEC-Getriebespiel: fester Anteil (bisher) oder lernende Schätzung.
//!
//! Beim Richtungswechsel der DEC-Achse muss erst das Spiel im Getriebe durchfahren werden, bevor
//! sich der Stern bewegt. Argus gibt dafür einen Vorimpuls ("Kick").
//!
//! - [`BacklashMode::FixedFactor`]: Kick = fester Anteil des gemessenen Spiels (bisheriges Verhalten).
//! - [`BacklashMode::Adaptive`]: Das Spiel wird bei jedem Richtungswechsel nachgemessen und mit
//!   einem skalaren Kalman-Filter fortgeschrieben (wie PHD2s lernende Kompensation, aber mit
//!   Unsicherheit statt Regelbaum). Der Kick ist die vorsichtige Untergrenze `B - 1σ`: anfangs
//!   zurückhaltend, mit wachsender Sicherheit nahe am vollen Spiel.
//!
//! Messprinzip: Beim Wechsel muss der Leerweg `N = min(c, B)` durchfahren werden, wobei `c` die
//! seit dem letzten Wechsel in die alte Richtung gesendete Pulszeit ist (das Ritzel liegt nur so
//! weit im Spiel, wie es gefahren wurde). Nach Puls `p` und Kick `k` (plus weiteren Pulsen
//! derselben Richtung `q`) bewegt sich der Stern um `rate · (p + k + q − N)`. Gemessen wird,
//! sobald alle Pulse im Bild angekommen sind (frühestens 2 Bilder nach dem Wechsel); die Drift
//! wird über die Kalman-Geschwindigkeit herausgerechnet.
//! - Liegt das gemessene `N` klar unter `c`, ist es das Spiel `B` selbst.
//! - Liegt es bei `c` (oder bewegt sich der Stern gar nicht), ist es nur eine Untergrenze für B.
//!
//! Startpunkt ist die Messung im Wechselbild, und gemessen wird nur, wenn im Bild davor kein
//! DEC-Puls lief (sonst wäre dessen Bewegung noch unterwegs). Die verbleibende Verzerrung (der
//! Wechsel wird oft durch einen Rauschausschlag ausgelöst) lässt das Spiel eher etwas zu klein
//! erscheinen: Das ist die ungefährliche Seite, denn Überkompensation schaukelt die DEC-Achse auf.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BacklashMode {
    /// Fester Anteil des gemessenen Spiels (bisheriges Argus-Verhalten)
    #[default]
    FixedFactor,
    /// Lernende Schätzung aus jedem Richtungswechsel
    Adaptive,
}

/// Größtes Spiel, das die Schätzung annimmt (ms).
const MAX_BACKLASH_MS: f64 = 3000.0;
/// Zufallsbewegung der Schätzung pro Ereignis (ms): erlaubt langsames Nachführen (Temperatur, Last).
const PROCESS_SIGMA_MS: f64 = 15.0;
/// Längstes Beobachtungsfenster nach einem Wechsel (Bilder).
const MAX_WINDOW_FRAMES: u32 = 6;
/// Überschwing-Erkennung: so viele der letzten `OVERSHOOT_WINDOW` Wechsel mit Kick wurden sofort
/// (innerhalb von 2 Bildern) wieder umgekehrt -> Schätzung senken (wie PHD2: höchstens −20 %).
const OVERSHOOT_HITS: usize = 3;
const OVERSHOOT_WINDOW: usize = 8;

#[derive(Debug, Clone)]
struct Observation {
    /// Richtung der Sternbewegung, die der Wechsel-Puls bewirken soll (+1 / -1)
    dir: i8,
    start_err: f64,
    /// Puls + Kick des Wechsels plus spätere Pulse derselben Richtung (ms)
    sent_ms: f64,
    /// Vor dem Wechsel in die alte Richtung gefahrene Pulszeit (ms)
    committed_ms: f64,
    frames: u32,
    pulsed_last_frame: bool,
}

#[derive(Debug, Clone)]
pub struct BacklashEstimator {
    /// Geschätztes Spiel (ms)
    pub estimate_ms: f64,
    /// Unsicherheit der Schätzung (1σ, ms)
    pub sigma_ms: f64,
    /// Ausgewertete Richtungswechsel
    pub events: u32,
    /// Wert, den der Regler zuletzt in `params.dec_backlash_ms` geschrieben hat (erkennt Änderungen
    /// von außen, z. B. Schieberegler oder Kalibrierung).
    published_ms: f64,
    obs: Option<Observation>,
    /// Letzte Messung: (gemessenes Spiel bzw. Untergrenze ms, Bewegung ", gesendete ms, Untergrenze?)
    pub last_measurement: Option<(f64, f64, f64, bool)>,
    /// Letzte Wechsel mit Kick: wurde der jeweils sofort wieder umgekehrt?
    recent_reversals: std::collections::VecDeque<bool>,
}

impl Default for BacklashEstimator {
    fn default() -> Self {
        Self::new(0.0)
    }
}

impl BacklashEstimator {
    pub fn new(seed_ms: f64) -> Self {
        let mut e = Self {
            estimate_ms: 0.0,
            sigma_ms: 0.0,
            events: 0,
            published_ms: 0.0,
            obs: None,
            last_measurement: None,
            recent_reversals: std::collections::VecDeque::with_capacity(OVERSHOOT_WINDOW),
        };
        e.seed(seed_ms);
        e
    }

    /// Startwert setzen (Kalibrierung, Schieberegler). Unsicherheit 30 % + 40 ms.
    pub fn seed(&mut self, ms: f64) {
        let ms = ms.clamp(0.0, MAX_BACKLASH_MS);
        self.estimate_ms = ms;
        self.sigma_ms = 0.3 * ms + 40.0;
        self.events = 0;
        self.published_ms = ms;
        self.obs = None;
        self.recent_reversals.clear();
    }

    /// Prüft, ob der Wert von außen geändert wurde, und übernimmt ihn dann als neuen Startwert.
    pub fn sync_external(&mut self, param_ms: f64) {
        if (param_ms - self.published_ms).abs() > 0.5 {
            self.seed(param_ms);
        }
    }

    /// Wert für `params.dec_backlash_ms` (gerundet auf ganze ms).
    pub fn publish(&mut self) -> f64 {
        self.published_ms = self.estimate_ms.round();
        self.published_ms
    }

    /// Kick beim Richtungswechsel: vorsichtige Untergrenze, höchstens der tatsächlich auf der
    /// anderen Flanke verbrauchte Weg `committed_ms`.
    pub fn kick_ms(&self, committed_ms: f64) -> f64 {
        (self.estimate_ms - self.sigma_ms).max(0.0).min(committed_ms.max(0.0))
    }

    /// Ein Wechsel mit Kick ist abgeschlossen: `quick` = er wurde innerhalb von 2 Bildern wieder
    /// umgekehrt. Häufen sich solche Ping-Pong-Wechsel, ist der Kick zu groß: Schätzung senken.
    /// Liefert `true`, wenn gesenkt wurde.
    pub fn note_reversal_outcome(&mut self, quick: bool) -> bool {
        if self.recent_reversals.len() >= OVERSHOOT_WINDOW {
            self.recent_reversals.pop_front();
        }
        self.recent_reversals.push_back(quick);
        let hits = self.recent_reversals.iter().filter(|&&q| q).count();
        if hits >= OVERSHOOT_HITS && self.estimate_ms > 0.0 {
            let step = (0.2 * self.estimate_ms).max(20.0).min(self.estimate_ms);
            self.estimate_ms -= step;
            self.sigma_ms = self.sigma_ms.max(0.3 * self.estimate_ms + 40.0);
            self.events += 1;
            self.recent_reversals.clear();
            return true;
        }
        false
    }

    pub fn cancel_observation(&mut self) {
        self.obs = None;
    }

    /// Wechsel-Puls gesendet: Beobachtung beginnen. `err`: DEC-Ablage im Wechselbild ("),
    /// `dir`: Vorzeichen der beabsichtigten Sternbewegung, `sent_ms`: Puls + Kick,
    /// `committed_ms`: vorher in die alte Richtung gefahrene Pulszeit.
    pub fn begin(&mut self, err: f64, dir: i8, sent_ms: f64, committed_ms: f64) {
        self.obs = Some(Observation {
            dir,
            start_err: err,
            sent_ms,
            committed_ms,
            frames: 0,
            pulsed_last_frame: true,
        });
    }

    /// Neues Bild, bevor der Regler den nächsten Puls berechnet. `err`: gemessene DEC-Ablage ("),
    /// `drift_as`: erwartete Driftbewegung seit dem letzten Bild ("), `rate`: DEC-Rate ("/s),
    /// `noise`: Rauschen einer Einzelmessung (").
    pub fn on_frame(&mut self, err: f64, drift_as: f64, rate: f64, noise: f64) {
        let Some(o) = self.obs.as_mut() else { return };
        o.frames += 1;
        o.start_err += drift_as; // Drift aus der Messung herausrechnen
        if o.frames >= 2 && !o.pulsed_last_frame {
            let o = self.obs.take().expect("observation");
            self.finish(o, err, rate, noise);
            return;
        }
        if o.frames > MAX_WINDOW_FRAMES {
            self.obs = None;
            return;
        }
        o.pulsed_last_frame = false;
    }

    /// Nach `on_frame`: der Regler hat einen DEC-Puls gesendet (`dir` wie bei `begin`, ms ohne Kick).
    pub fn note_pulse(&mut self, dir: i8, ms: f64) {
        let Some(o) = self.obs.as_mut() else { return };
        if dir != o.dir {
            // Gegenpuls während der Messung: Ergebnis wäre nicht eindeutig
            self.obs = None;
            return;
        }
        o.sent_ms += ms;
        o.pulsed_last_frame = true;
    }

    fn finish(&mut self, o: Observation, err: f64, rate: f64, noise: f64) {
        let rate = rate.max(0.5);
        let moved_as = (err - o.start_err) * o.dir as f64;
        let sigma_y = (noise.max(0.02)) * std::f64::consts::SQRT_2;
        let var_prior = self.sigma_ms.powi(2) + PROCESS_SIGMA_MS.powi(2);
        let max_step = (0.2 * self.estimate_ms).max(40.0);

        let margin_ms = 1000.0 * 2.0 * sigma_y / rate;
        // Nötiger Leerweg N = min(c, B); Messung nur, wenn er klar unter c lag
        let needed = if moved_as < 2.0 * sigma_y {
            o.sent_ms // keine sichere Bewegung: N mindestens so groß wie alle Pulse
        } else {
            (o.sent_ms - 1000.0 * moved_as / rate).max(0.0)
        };
        let is_bound = moved_as < 2.0 * sigma_y || needed > o.committed_ms - margin_ms;
        if is_bound {
            // Nur Untergrenze für B: anheben, falls die Schätzung darunter liegt
            let lower = needed - margin_ms;
            self.last_measurement = Some((lower.max(0.0), moved_as, o.sent_ms, true));
            if lower > self.estimate_ms {
                let step = (0.5 * (lower - self.estimate_ms)).min(max_step);
                self.estimate_ms = (self.estimate_ms + step).min(MAX_BACKLASH_MS);
                self.sigma_ms = var_prior.sqrt();
                self.events += 1;
            }
            return;
        }

        let b_obs = needed;
        self.last_measurement = Some((b_obs, moved_as, o.sent_ms, false));
        let var_obs = (1000.0 * sigma_y / rate).powi(2);
        let gain = var_prior / (var_prior + var_obs);
        let step = (gain * (b_obs - self.estimate_ms)).clamp(-max_step, max_step);
        self.estimate_ms = (self.estimate_ms + step).clamp(0.0, MAX_BACKLASH_MS);
        self.sigma_ms = ((1.0 - gain) * var_prior).sqrt().max(5.0);
        self.events += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Montierung mit Spiel `b_true` ms: Ein Wechsel mit Puls p und Kick k bewegt den Stern um
    /// rate·(p + k − b). Ein Puls kommt zu 60 % im nächsten, zu 40 % im übernächsten Bild an.
    fn run_reversals(b_true: f64, seed: f64, events: usize) -> BacklashEstimator {
        let rate = 7.5;
        let mut est = BacklashEstimator::new(seed);
        for i in 0..events {
            let p = 300.0;
            let k = est.kick_ms(2000.0);
            let moved = rate * ((p + k - b_true).max(0.0)) / 1000.0;
            let noise = 0.05 * ((i as f64 * 2.3).sin());
            let dir: i8 = if i % 2 == 0 { 1 } else { -1 };
            let start = 0.0;
            est.begin(start, dir, p + k, 2000.0);
            est.on_frame(start + dir as f64 * moved * 0.6, 0.0, rate, 0.1);
            est.on_frame(start + dir as f64 * moved + noise, 0.0, rate, 0.1);
        }
        est
    }

    #[test]
    fn learns_larger_backlash_from_small_seed() {
        let est = run_reversals(600.0, 200.0, 40);
        assert!((est.estimate_ms - 600.0).abs() < 60.0, "estimate {}", est.estimate_ms);
        assert!(est.sigma_ms < 60.0, "sigma {}", est.sigma_ms);
    }

    #[test]
    fn learns_smaller_backlash_from_large_seed() {
        let est = run_reversals(150.0, 800.0, 40);
        assert!((est.estimate_ms - 150.0).abs() < 60.0, "estimate {}", est.estimate_ms);
    }

    #[test]
    fn kick_stays_below_estimate_and_committed_travel() {
        let est = BacklashEstimator::new(500.0);
        let k = est.kick_ms(2000.0);
        assert!(k < 500.0 && k > 0.0, "kick {k}");
        assert_eq!(est.kick_ms(100.0), 100.0);
    }

    #[test]
    fn counter_pulse_cancels_observation() {
        let mut est = BacklashEstimator::new(400.0);
        est.begin(0.0, 1, 500.0, 2000.0);
        est.on_frame(0.1, 0.0, 7.5, 0.1);
        est.note_pulse(-1, 200.0);
        est.on_frame(0.0, 0.0, 7.5, 0.1);
        assert_eq!(est.events, 0);
        assert_eq!(est.estimate_ms, 400.0);
    }

    #[test]
    fn follow_up_pulses_extend_the_window() {
        // Spiel 400 ms, Wechsel mit 300 + 140 Kick, im nächsten Bild noch 200 ms nach:
        // Bewegung = 7.5 * (300 + 140 + 200 - 400) / 1000 = 1.8"
        let mut est = BacklashEstimator::new(400.0);
        est.sigma_ms = 260.0; // Kick = 140
        assert_eq!(est.kick_ms(2000.0), 140.0);
        est.begin(0.0, 1, 440.0, 2000.0);
        est.on_frame(0.0, 0.0, 7.5, 0.05);
        est.note_pulse(1, 200.0);
        est.on_frame(0.9, 0.0, 7.5, 0.05); // Fenster läuft weiter (Puls im letzten Bild)
        assert_eq!(est.events, 0);
        est.on_frame(1.8, 0.0, 7.5, 0.05);
        assert_eq!(est.events, 1);
        assert!((est.estimate_ms - 400.0).abs() < 5.0, "estimate {}", est.estimate_ms);
    }

    #[test]
    fn external_change_reseeds() {
        let mut est = BacklashEstimator::new(300.0);
        est.estimate_ms = 350.0;
        let published = est.publish();
        est.sync_external(published);
        assert_eq!(est.estimate_ms, 350.0);
        est.sync_external(600.0);
        assert_eq!(est.estimate_ms, 600.0);
    }

    #[test]
    fn short_travel_is_only_a_lower_bound() {
        // Nur 200 ms in die alte Richtung gefahren: Wechsel mit 300 ms bewegt den Stern um
        // 100 ms Pulszeit (N = 200). Das sagt nur "B >= 200", nicht "B = 200".
        let mut est = BacklashEstimator::new(600.0);
        est.begin(0.0, 1, 300.0, 200.0);
        est.on_frame(0.45, 0.0, 7.5, 0.05);
        est.on_frame(0.75, 0.0, 7.5, 0.05);
        assert_eq!(est.estimate_ms, 600.0, "Untergrenze darf eine größere Schätzung nicht senken");
        let m = est.last_measurement.expect("measurement");
        assert!(m.3, "als Untergrenze markiert");
    }

    #[test]
    fn repeated_ping_pong_lowers_the_estimate() {
        let mut est = BacklashEstimator::new(700.0);
        assert!(!est.note_reversal_outcome(true));
        assert!(!est.note_reversal_outcome(false));
        assert!(!est.note_reversal_outcome(true));
        assert!(est.note_reversal_outcome(true));
        assert_eq!(est.estimate_ms, 560.0);
        // Einzelne schnelle Wechsel zwischen vielen normalen senken nichts
        for i in 0..20 {
            assert!(!est.note_reversal_outcome(i % 4 == 0));
        }
    }
}
