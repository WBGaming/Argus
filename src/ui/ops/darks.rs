//! Dark-Auswahl für die aktuellen Kamera-Einstellungen (Bildgröße/Binning, Gain, Belichtung).
//!
//! Pro Bild wird geprüft, ob sich eine der Einstellungen geändert hat. Dann wählt Argus das beste
//! Dark aus der Library: gleicher Gain innerhalb der Toleranz, nächste Belichtung, gleiche
//! Bildgröße oder aus einem feineren Binning abgeleitet. Passt nichts innerhalb der Toleranz,
//! fragt Argus einmal pro Einstellung nach: Darks aufnehmen, nächstliegende verwenden oder ohne.

use crate::calibration::darks::{DarkChoice, choose_dark};
use crate::hardware::CameraFrame;
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::is_de;

/// Entscheidung des Nutzers für eine Einstellung ohne passendes Dark (gilt für diese Sitzung).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum DarkDecision {
    /// Nächstliegendes Dark trotz Gain-Abweichung verwenden.
    UseNearest,
    /// Ohne Dark weiter (nur Hotpixel-Bereinigung).
    NoDarks,
}

/// Offene Nachfrage für eine Einstellung ohne passendes Dark.
#[derive(Debug, Clone)]
pub(in crate::ui) struct DarkPrompt {
    pub key: (usize, usize, Option<i32>),
    pub bin: u16,
    pub exposure_ms: u32,
    pub nearest: Option<DarkChoice>,
}

/// Kurzbeschreibung eines Library-Eintrags, z. B. "Gain 300 · 1936×1096 · 1.00 s".
pub(in crate::ui) fn dark_choice_label(c: &DarkChoice) -> String {
    let gain = match c.entry.gain {
        Some(g) => format!("Gain {g}"),
        None if is_de() => "Gain unbekannt".into(),
        None => "gain unknown".into(),
    };
    let derived = if c.bin_factor > 1 {
        if is_de() {
            format!(" (für Bin {} umgerechnet)", c.bin_factor)
        } else {
            format!(" (converted for bin {})", c.bin_factor)
        }
    } else {
        String::new()
    };
    format!(
        "{gain} · {}×{}{derived} · {:.2} s",
        c.entry.width,
        c.entry.height,
        c.entry.exposure_ms as f64 / 1000.0
    )
}

/// Median einer Stichprobe der Rohpixel (zur Erkennung, ob die Kamera beim Binning summiert).
fn sampled_median(frame: &CameraFrame) -> f32 {
    let step = (frame.pixels.len() / 4096).max(1);
    let mut v: Vec<u16> = frame.pixels.iter().step_by(step).copied().collect();
    if v.is_empty() {
        return 0.0;
    }
    let mid = v.len() / 2;
    *v.select_nth_unstable(mid).1 as f32
}

impl ArgusApp {
    /// Wählt beim ersten Bild nach jeder Änderung von Bildgröße, Gain oder Belichtung das passende
    /// Dark (vor der Kalibrierung des Bildes aufrufen).
    pub(in crate::ui) fn check_dark_for_frame(&mut self, frame: &CameraFrame) {
        let (w, h) = (frame.width, frame.height);
        let gain = self.cam_info.as_ref().and_then(|c| c.gain);
        let exp_ms = (frame.exposure_s * 1000.0).round().max(1.0) as u32;
        let key = (w, h, gain, exp_ms);
        if self.dark_checked_key == Some(key) {
            return;
        }
        let size_changed = self.dark_checked_key.is_some_and(|k| (k.0, k.1) != (w, h));
        self.dark_checked_key = Some(key);
        if size_changed {
            // Hotpixel-Liste (aus Dark oder Assistent) bezieht sich auf die alte Bildgröße.
            self.wizard.report.hot_pixels.clear();
        }

        self.dark_cal.refresh_library_list("mounts");
        self.dark_missing_warning = None;
        if !self.dark_cal.enabled || self.dark_cal.library_entries.is_empty() {
            self.dark_cal.profile = None;
            self.dark_active_path = None;
            return;
        }

        let tol = self.cfg.hardware.dark_gain_tolerance;
        let choice = choose_dark(&self.dark_cal.library_entries, w, h, gain, exp_ms, tol);
        let decision = self.dark_decisions.get(&(w, h, gain)).copied();
        let usable = match (&choice, decision) {
            (_, Some(DarkDecision::NoDarks)) => None,
            (Some(c), _) if c.within_tolerance => Some(c.clone()),
            (Some(c), Some(DarkDecision::UseNearest)) => Some(c.clone()),
            _ => None,
        };

        let Some(c) = usable else {
            self.dark_cal.profile = None;
            self.dark_active_path = None;
            let bin = self.cam_info.as_ref().map(|c| c.bin_x).unwrap_or(1);
            let gain_txt = gain.map(|g| g.to_string()).unwrap_or_else(|| "?".into());
            let msg = if is_de() {
                format!("Kein passendes Dark für Gain {gain_txt} · Bin {bin} · {w}×{h}. Hotpixel werden bereinigt, Amp-Glow nicht abgezogen.")
            } else {
                format!("No matching dark for gain {gain_txt} · bin {bin} · {w}×{h}. Hot pixels are cleaned, amp glow is not removed.")
            };
            append_session_log("WARN", &msg);
            self.dark_missing_warning = Some(msg);
            if decision.is_none() && !self.dark_cal.is_scanning() && !self.wizard.is_running() {
                self.dark_prompt = Some(DarkPrompt {
                    key: (w, h, gain),
                    bin,
                    exposure_ms: exp_ms,
                    nearest: choice,
                });
            }
            return;
        };

        // Summiert die Kamera beim Binning, liegt der Bildpegel beim Vielfachen des Bin-1-Bias.
        let k2 = (c.bin_factor * c.bin_factor) as f32;
        let summed = c.bin_factor > 1 && sampled_median(frame) > c.entry.bias_adu * 0.6 * k2;
        match self.dark_cal.load_choice(&c, w, h, summed) {
            Ok(()) => {
                self.sync_dark_hotpixels_to_map();
                self.dark_active_path = Some(c.entry.path.clone());
                let mode = match (c.bin_factor > 1, summed) {
                    (false, _) => "",
                    (true, false) => " [binned: mean]",
                    (true, true) => " [binned: sum]",
                };
                append_session_log("INFO", &format!("Dark loaded: {}{mode}", dark_choice_label(&c)));
                if !c.within_tolerance {
                    let gain_txt = gain.map(|g| g.to_string()).unwrap_or_else(|| "?".into());
                    self.dark_missing_warning = Some(if is_de() {
                        format!(
                            "Dark außerhalb der Gain-Toleranz in Gebrauch ({}, aktuell Gain {gain_txt}).",
                            dark_choice_label(&c)
                        )
                    } else {
                        format!(
                            "Using a dark outside the gain tolerance ({}, current gain {gain_txt}).",
                            dark_choice_label(&c)
                        )
                    });
                }
            }
            Err(e) => {
                self.dark_cal.profile = None;
                self.dark_active_path = None;
                append_session_log("WARN", &format!("Dark could not be loaded: {e:#}"));
            }
        }
    }

    /// Belichtungsstufen der Library, die bei aktueller Bildgröße und aktuellem Gain nutzbar sind
    /// (für das Einrasten der Belichtungsautomatik).
    pub(in crate::ui) fn usable_dark_exposures(&self) -> Vec<f64> {
        let Some(info) = self.cam_info.as_ref() else {
            return Vec::new();
        };
        let tol = self.cfg.hardware.dark_gain_tolerance;
        let mut out: Vec<f64> = self
            .dark_cal
            .library_entries
            .iter()
            .filter(|e| {
                choose_dark(std::slice::from_ref(*e), info.width, info.height, info.gain, e.exposure_ms, tol)
                    .is_some_and(|c| c.within_tolerance)
            })
            .map(|e| e.exposure_ms as f64 / 1000.0)
            .collect();
        out.sort_by(|a, b| a.total_cmp(b));
        out.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
        out
    }
}
