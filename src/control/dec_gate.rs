//! DEC-Richtungsentscheid: wann darf die DEC-Korrektur die Richtung wechseln?
//!
//! Jeder Richtungswechsel kostet bei Getriebespiel einen Leerweg, und Seeing lässt den Stern
//! ständig um die Sollposition zappeln. Ein guter Entscheid wechselt die Richtung nur, wenn die
//! Ablage auf der Gegenseite wirklich besteht, reagiert aber schnell auf große Fehler.
//!
//! Drei wählbare Verfahren:
//! - [`DecAlgorithm::ArgusClassic`]: das bisherige Argus-Verhalten (unterdrückt bei gemessenem
//!   Getriebespiel einen einzelnen Wechsel; die Logik dazu liegt im Regler).
//! - [`DecAlgorithm::ResistSwitch`]: Nachbau des PHD2-Algorithmus "Resist Switch"
//!   (Mehrheitsentscheid über die letzten 10 Bilder, "wird nicht besser"-Prüfung, Schnellwechsel).
//! - [`DecAlgorithm::Sequential`]: sequenzieller Test (CUSUM, Page 1954) mit der gemessenen
//!   Unsicherheit pro Bild. Ein verrauschtes Bild zählt weniger als ein scharfes.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DecAlgorithm {
    /// Bisheriges Argus-Verhalten (Standard)
    #[default]
    ArgusClassic,
    /// PHD2 "Resist Switch"
    ResistSwitch,
    /// Sequenzieller Test mit Unsicherheit pro Bild: weniger Richtungswechsel
    Sequential,
}

/// Fensterlänge des Resist-Switch (wie PHD2).
pub const RESIST_HISTORY: usize = 10;
/// Entscheidungsschwelle des sequenziellen Tests (Log-Likelihood). Werte aus dem Simulator
/// (`sequential_tuning_sweep`): gegenüber Argus klassisch etwa 30 % weniger Richtungswechsel bei
/// etwa 10 % höherem DEC-RMS. Strengere Werte sparen mehr Wechsel, kosten aber deutlich RMS.
pub const SEQ_THRESHOLD: f64 = 2.5;
/// Mindestgröße der gesuchten Ablage in Einheiten des Messrauschens.
pub const SEQ_DELTA_SIGMA: f64 = 1.0;
/// Ab dieser Ablage (in σ) auf der Gegenseite wird sofort gewechselt.
pub const SEQ_FAST_SIGMA: f64 = 1.5;

#[derive(Debug, Clone)]
pub struct DecGate {
    /// Seite der Ablage, die gerade korrigiert wird (+1 / -1), 0 = noch keine.
    side: i8,
    history: VecDeque<f64>,
    cusum_pos: f64,
    cusum_neg: f64,
    /// δ = max(Min-Move, Faktor · σ) und Entscheidungsschwelle des sequenziellen Tests
    pub(crate) seq_delta_sigma: f64,
    pub(crate) seq_threshold: f64,
    pub(crate) seq_fast_sigma: f64,
}

impl Default for DecGate {
    fn default() -> Self {
        Self::new()
    }
}

fn sign(x: f64) -> i8 {
    if x > 0.0 {
        1
    } else if x < 0.0 {
        -1
    } else {
        0
    }
}

impl DecGate {
    pub fn new() -> Self {
        Self {
            side: 0,
            history: VecDeque::from(vec![0.0; RESIST_HISTORY]),
            cusum_pos: 0.0,
            cusum_neg: 0.0,
            seq_delta_sigma: SEQ_DELTA_SIGMA,
            seq_threshold: SEQ_THRESHOLD,
            seq_fast_sigma: SEQ_FAST_SIGMA,
        }
    }

    pub fn reset(&mut self) {
        let (f, h, q) = (self.seq_delta_sigma, self.seq_threshold, self.seq_fast_sigma);
        *self = Self::new();
        self.seq_delta_sigma = f;
        self.seq_threshold = h;
        self.seq_fast_sigma = q;
    }

    /// Seite der Ablage, die korrigiert werden darf (+1 / -1), 0 = keine.
    pub fn side(&self) -> i8 {
        self.side
    }

    /// Ein Bild auswerten. `err`: DEC-Ablage ("), `sigma`: Rauschen einer Einzelmessung ("),
    /// `min_move`: Totzone ("). Liefert, ob eine Positionskorrektur in Richtung `-sign(err)`
    /// erlaubt ist. Für `ArgusClassic` immer `true` (die Logik sitzt im Regler).
    pub fn evaluate(&mut self, algo: DecAlgorithm, err: f64, sigma: f64, min_move: f64) -> bool {
        match algo {
            DecAlgorithm::ArgusClassic => true,
            DecAlgorithm::ResistSwitch => self.resist_switch(err, min_move),
            DecAlgorithm::Sequential => self.sequential(err, sigma, min_move),
        }
    }

    /// PHD2 `GuideAlgorithmResistSwitch::result`: Rückgabe, ob der Eingang weitergegeben wird.
    fn resist_switch(&mut self, input: f64, min_move: f64) -> bool {
        self.history.push_back(input);
        while self.history.len() > RESIST_HISTORY {
            self.history.pop_front();
        }
        if input.abs() < min_move {
            return false;
        }
        // Schnellwechsel bei großem Fehler in Gegenrichtung (z. B. nach zu starker Spielkompensation)
        let fast_thresh = 3.0 * min_move;
        if sign(input) != self.side && input.abs() > fast_thresh {
            self.side = 0;
            let n = self.history.len();
            for (i, h) in self.history.iter_mut().enumerate() {
                *h = if i < n - 3 { 0.0 } else { input };
            }
        }
        let dec_history: i32 = self
            .history
            .iter()
            .filter(|h| h.abs() > min_move)
            .map(|&h| sign(h) as i32)
            .sum();
        if self.side == 0 || self.side as i32 == -dec_history.signum() {
            if dec_history.abs() < 3 {
                return false; // nicht überzeugend genug
            }
            let n = self.history.len();
            let oldest: f64 = self.history.iter().take(3).sum();
            let newest: f64 = self.history.iter().skip(n - 3).sum();
            if newest.abs() <= oldest.abs() {
                return false; // wird nicht schlechter
            }
            self.side = dec_history.signum() as i8;
        }
        // Gegen die aktuelle Seite: muss ein Überschwinger sein, kein Puls
        self.side == sign(input)
    }

    /// Zwei einseitige CUSUM-Tests: H0 "Ablage 0" gegen H1 "Ablage ±δ" mit δ = max(Min-Move, σ).
    /// Inkrement = (δ/σ²)·(±e − δ/2); unter H0 im Mittel negativ, bei echter Ablage positiv.
    fn sequential(&mut self, err: f64, sigma: f64, min_move: f64) -> bool {
        let sigma = sigma.max(0.02);
        let h = self.seq_threshold;
        let delta = min_move.max(self.seq_delta_sigma * sigma).max(0.03);
        let k = delta / (sigma * sigma);
        // Ein Einzelbild entscheidet höchstens zur Hälfte, außer beim Schnellwechsel
        let cap = 0.6 * h;
        let inc_pos = (k * (err - 0.5 * delta)).clamp(-cap, cap);
        let inc_neg = (k * (-err - 0.5 * delta)).clamp(-cap, cap);
        self.cusum_pos = (self.cusum_pos + inc_pos).max(0.0);
        self.cusum_neg = (self.cusum_neg + inc_neg).max(0.0);

        let fast = err.abs() > (3.0 * min_move).max(self.seq_fast_sigma * sigma);
        let s = sign(err);
        if fast && s != 0 && s != self.side {
            self.side = s;
            self.cusum_pos = 0.0;
            self.cusum_neg = 0.0;
        } else if self.side != 1 && self.cusum_pos >= h {
            self.side = 1;
            self.cusum_pos = 0.0;
            self.cusum_neg = 0.0;
        } else if self.side != -1 && self.cusum_neg >= h {
            self.side = -1;
            self.cusum_pos = 0.0;
            self.cusum_neg = 0.0;
        }
        err.abs() >= min_move && self.side == s
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Deterministisches Rauschen (Box-Muller über einfachen LCG), reproduzierbar ohne rand-Crate.
    pub(crate) struct Noise(u64);
    impl Noise {
        pub(crate) fn new(seed: u64) -> Self {
            Self(seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407))
        }
        fn uniform(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
        pub(crate) fn gauss(&mut self) -> f64 {
            let (u1, u2) = (self.uniform(), self.uniform());
            (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
        }
    }

    fn count_side_changes(algo: DecAlgorithm, errs: &[f64], sigma: f64, mm: f64) -> usize {
        let mut g = DecGate::new();
        let mut changes = 0;
        let mut last = 0;
        for &e in errs {
            g.evaluate(algo, e, sigma, mm);
            if g.side() != 0 && last != 0 && g.side() != last {
                changes += 1;
            }
            if g.side() != 0 {
                last = g.side();
            }
        }
        changes
    }

    #[test]
    fn noise_around_zero_rarely_switches() {
        let mut n = Noise::new(7);
        let errs: Vec<f64> = (0..600).map(|_| 0.3 * n.gauss()).collect();
        // Min-Move deutlich unter dem Rauschen: der sequenzielle Test nutzt σ, der Resist-Switch nicht
        let seq = count_side_changes(DecAlgorithm::Sequential, &errs, 0.3, 0.1);
        let rs = count_side_changes(DecAlgorithm::ResistSwitch, &errs, 0.3, 0.1);
        assert!(seq <= 45, "sequential {seq}");
        assert!(seq * 2 < rs, "sequential {seq} vs resist switch {rs}");
        // Mit Min-Move in Höhe des Rauschens (so wird PHD2 eingestellt) bleibt auch der Resist-Switch ruhig
        let rs_tuned = count_side_changes(DecAlgorithm::ResistSwitch, &errs, 0.3, 0.3);
        assert!(rs_tuned <= 25, "resist switch tuned {rs_tuned}");
    }

    #[test]
    fn real_offset_is_followed_within_a_few_frames() {
        for algo in [DecAlgorithm::Sequential, DecAlgorithm::ResistSwitch] {
            let mut g = DecGate::new();
            let mut n = Noise::new(3);
            // Zunächst echte Ablage +0.8" ...
            for _ in 0..15 {
                g.evaluate(algo, 0.8 + 0.2 * n.gauss(), 0.2, 0.15);
            }
            assert_eq!(g.side(), 1, "{algo:?}");
            // ... dann dauerhaft -0.5" (Drift hat gedreht): spätestens nach 8 Bildern folgen
            let mut frames = 0;
            while g.side() != -1 {
                g.evaluate(algo, -0.5 + 0.2 * n.gauss(), 0.2, 0.15);
                frames += 1;
                assert!(frames <= 8, "{algo:?} braucht zu lange");
            }
        }
    }

    #[test]
    fn large_jump_switches_immediately() {
        for algo in [DecAlgorithm::Sequential, DecAlgorithm::ResistSwitch] {
            let mut g = DecGate::new();
            for _ in 0..10 {
                g.evaluate(algo, 0.6, 0.15, 0.15);
            }
            assert_eq!(g.side(), 1);
            assert!(g.evaluate(algo, -2.0, 0.15, 0.15), "{algo:?}");
            assert_eq!(g.side(), -1, "{algo:?}");
        }
    }

    #[test]
    fn overshoot_is_vetoed() {
        for algo in [DecAlgorithm::Sequential, DecAlgorithm::ResistSwitch] {
            let mut g = DecGate::new();
            for _ in 0..10 {
                g.evaluate(algo, 0.5, 0.15, 0.15);
            }
            // Einzelner kleiner Ausschlag auf die Gegenseite: kein Puls
            assert!(!g.evaluate(algo, -0.3, 0.15, 0.15), "{algo:?}");
            assert_eq!(g.side(), 1);
        }
    }

    #[test]
    fn classic_never_vetoes_here() {
        let mut g = DecGate::new();
        assert!(g.evaluate(DecAlgorithm::ArgusClassic, -0.3, 0.1, 0.1));
        assert!(g.evaluate(DecAlgorithm::ArgusClassic, 0.3, 0.1, 0.1));
    }
}
