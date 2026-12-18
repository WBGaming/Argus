//! Kalibrier-Optionen unter dem Assistenten: Pulslänge nach Zielstrecke, Wiederherstellen beim
//! Start, Befunde der letzten Plausibilitätsprüfung.

use crate::control::calib_check::{CalAxis, CalIssue, pulse_for_distance};
use crate::control::quick_cal::CalDir;
use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

/// Kürzeste und längste Pulslänge des Assistenten (ms).
pub(in crate::ui) const CAL_PULSE_MIN_MS: u32 = 200;
pub(in crate::ui) const CAL_PULSE_MAX_MS: u32 = 2000;

/// Text eines Befunds der Kalibrier-Prüfung (EN/DE).
pub(in crate::ui) fn cal_issue_text(issue: &CalIssue) -> String {
    let axis = |a: &CalAxis| match a {
        CalAxis::Ra => "RA",
        CalAxis::Dec => "DEC",
    };
    match issue {
        CalIssue::ShortDistance { axis: a, px } => {
            if is_de() {
                format!(
                    "Kalibrierung: {} hat sich nur {px:.1} px bewegt. Längere Kalibrier-Pulse wählen.",
                    axis(a)
                )
            } else {
                format!(
                    "Calibration: {} moved only {px:.1} px. Choose longer calibration pulses.",
                    axis(a)
                )
            }
        }
        CalIssue::NotOrthogonal { error_deg } => {
            if is_de() {
                format!(
                    "Kalibrierung: RA und DEC stehen {error_deg:.0}° schief zueinander. Getriebespiel, Wind oder Polfehler-Drift? Neu kalibrieren."
                )
            } else {
                format!(
                    "Calibration: RA and DEC are {error_deg:.0}° off perpendicular. Backlash, wind or polar drift? Recalibrate."
                )
            }
        }
        CalIssue::RateRatio { expected_ra_as_s, measured_ra_as_s } => {
            if is_de() {
                format!(
                    "Kalibrierung: RA-Rate {measured_ra_as_s:.2}\"/s passt nicht zur DEC-Rate bei dieser Deklination (erwartet {expected_ra_as_s:.2}\"/s). Deklination der Montierung, DEC-Getriebespiel oder unterschiedliche Guide-Raten prüfen."
                )
            } else {
                format!(
                    "Calibration: RA rate {measured_ra_as_s:.2}\"/s does not fit the DEC rate at this declination (expected {expected_ra_as_s:.2}\"/s). Check the mount's declination, DEC backlash or different guide rates."
                )
            }
        }
        CalIssue::AngleChanged { deg } => {
            if is_de() {
                format!("Kalibrierung: Winkel weicht {deg:.1}° von der letzten Kalibrierung ab. Kamera verdreht?")
            } else {
                format!("Calibration: angle differs by {deg:.1}° from the last calibration. Camera rotated?")
            }
        }
        CalIssue::RateChanged { axis: a, pct } => {
            if is_de() {
                format!(
                    "Kalibrierung: {}-Rate weicht {pct:+.0} % von der letzten Kalibrierung ab. Guide-Rate der Montierung geändert?",
                    axis(a)
                )
            } else {
                format!(
                    "Calibration: {} rate differs by {pct:+.0} % from the last calibration. Mount guide rate changed?",
                    axis(a)
                )
            }
        }
    }
}

impl ArgusApp {
    pub(in crate::ui) fn show_calibration_options(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.group(|ui| {
            ui.strong(t("Calibration options", "Kalibrier-Optionen"));
            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::Slider::new(&mut self.cfg.guiding.cal_target_px, 4.0..=40.0)
                        .step_by(1.0)
                        .text(t("Target distance (px)", "Zielstrecke (px)")),
                );
                // Guide-Rate laut Montierung (ohne cos(Dec)); sonst die Reglerrate
                let rate = self
                    .mount_state
                    .guide_rate_ra_as_s
                    .filter(|r| *r > 0.0)
                    .unwrap_or(self.controller.params.guide_rate_arcsec_s);
                let dec = if self.mount_state.connected { self.mount_state.dec_deg } else { 0.0 };
                let ms = pulse_for_distance(
                    self.cfg.guiding.cal_target_px,
                    CalDir::East.pulses(),
                    self.plate_scale(),
                    rate,
                    dec,
                    CAL_PULSE_MIN_MS,
                    CAL_PULSE_MAX_MS,
                );
                if ui
                    .button(if is_de() {
                        format!("Pulslänge berechnen ({ms} ms)")
                    } else {
                        format!("Calculate pulse length ({ms} ms)")
                    })
                    .on_hover_text(t(
                        "Like PHD2's calibration step calculator: pulse length so that the calibration pulses move the star by the target distance (from focal length, pixel size, guide rate and declination).",
                        "Wie der Rechner für die Kalibrier-Schrittweite in PHD2: Pulslänge, mit der die Kalibrier-Pulse den Stern um die Zielstrecke bewegen (aus Brennweite, Pixelgröße, Guide-Rate und Deklination).",
                    ))
                    .clicked()
                {
                    self.wizard.cal_pulse_ms = ms;
                }
            });

            ui.checkbox(
                &mut self.cfg.guiding.restore_calibration,
                t(
                    "Restore the last calibration at startup (same focal length, pixel size and binning)",
                    "Letzte Kalibrierung beim Start wiederherstellen (gleiche Brennweite, Pixelgröße und Binning)",
                ),
            );

            if let Some(s) = self.stored_calibration.as_ref() {
                let angle = s.east_unit.1.atan2(s.east_unit.0).to_degrees().rem_euclid(360.0);
                ui.small(if is_de() {
                    format!(
                        "Gespeichert: Winkel {angle:.1}° | RA {:.2}\"/s | DEC {:.2}\"/s | {:.0} mm",
                        s.ra_rate_as_s, s.dec_rate_as_s, s.focal_length_mm
                    )
                } else {
                    format!(
                        "Stored: angle {angle:.1}° | RA {:.2}\"/s | DEC {:.2}\"/s | {:.0} mm",
                        s.ra_rate_as_s, s.dec_rate_as_s, s.focal_length_mm
                    )
                });
            }

            if self.calib_matrix.valid
                && ui
                    .small_button(t("Clear calibration", "Kalibrierung verwerfen"))
                    .on_hover_text(t(
                        "Argus calibrates again at the next guiding start. The stored file stays for comparison.",
                        "Argus kalibriert beim nächsten Guiding-Start neu. Die gespeicherte Datei bleibt zum Vergleich.",
                    ))
                    .clicked()
            {
                self.calib_matrix.valid = false;
                self.controller.params.guide_rate_dec_arcsec_s = 0.0;
                self.calib_issues.clear();
            }

            if !self.calib_issues.is_empty() {
                ui.add_space(4.0);
                for issue in &self.calib_issues {
                    ui.colored_label(
                        egui::Color32::from_rgb(235, 203, 139),
                        format!("⚠ {}", cal_issue_text(issue)),
                    );
                }
            }
        });
    }
}
