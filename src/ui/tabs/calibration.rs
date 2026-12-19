//! Kalibrier-Tab: Kalibrier-Position (Ampel, Ziel, Schwenk), Assistent, Kalibrier-Optionen
//! (Pulslänge nach Zielstrecke, Wiederherstellen beim Start, Befunde der Plausibilitätsprüfung)
//! und rechts die Mini-Ansicht.

use crate::control::cal_position::CalPosQuality;
use crate::control::calib_check::{CalAxis, CalGrade, CalIssue, CalRemark, pulse_for_distance};
use crate::control::quick_cal::CAL_NOMINAL_PULSES;
use crate::ui::ArgusApp;
use crate::ui::ops::CalSlewPhase;
use crate::ui::i18n::{l10n, t};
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
            l10n!(
                "Calibration: {} moved only {px:.1} px. Choose longer calibration pulses.",
                "Kalibrierung: {} hat sich nur {px:.1} px bewegt. Längere Kalibrier-Pulse wählen.",
                axis(a),
                px = px,
            )
        }
        CalIssue::NotOrthogonal { error_deg } => {
            l10n!(
                "Calibration: RA and DEC are {error_deg:.0}° off perpendicular. Backlash, wind or polar drift? Recalibrate.",
                "Kalibrierung: RA und DEC stehen {error_deg:.0}° schief zueinander. Getriebespiel, Wind oder Polfehler-Drift? Neu kalibrieren.",
                error_deg = error_deg,
            )
        }
        CalIssue::RateRatio { expected_ra_as_s, measured_ra_as_s } => {
            l10n!(
                "Calibration: RA rate {measured_ra_as_s:.2}\"/s does not fit the DEC rate at this declination (expected {expected_ra_as_s:.2}\"/s). Check the mount's declination, DEC backlash or different guide rates.",
                "Kalibrierung: RA-Rate {measured_ra_as_s:.2}\"/s passt nicht zur DEC-Rate bei dieser Deklination (erwartet {expected_ra_as_s:.2}\"/s). Deklination der Montierung, DEC-Getriebespiel oder unterschiedliche Guide-Raten prüfen.",
                measured_ra_as_s = measured_ra_as_s,
                expected_ra_as_s = expected_ra_as_s,
            )
        }
        CalIssue::AngleChanged { deg } => {
            l10n!(
                "Calibration: angle differs by {deg:.1}° from the last calibration. Camera rotated?",
                "Kalibrierung: Winkel weicht {deg:.1}° von der letzten Kalibrierung ab. Kamera verdreht?",
                deg = deg,
            )
        }
        CalIssue::RateChanged { axis: a, pct } => {
            l10n!(
                "Calibration: {} rate differs by {pct:+.0} % from the last calibration. Mount guide rate changed?",
                "Kalibrierung: {}-Rate weicht {pct:+.0} % von der letzten Kalibrierung ab. Guide-Rate der Montierung geändert?",
                axis(a),
                pct = pct,
            )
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
                    CAL_NOMINAL_PULSES,
                    self.plate_scale(),
                    rate,
                    dec,
                    CAL_PULSE_MIN_MS,
                    CAL_PULSE_MAX_MS,
                );
                if ui
                    .button(l10n!(
                        "Calculate pulse length ({ms} ms)",
                        "Pulslänge berechnen ({ms} ms)",
                        ms = ms,
                    ))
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
                ui.small(l10n!(
                    "Stored: angle {angle:.1}° | RA {:.2}\"/s | DEC {:.2}\"/s | {:.0} mm",
                    "Gespeichert: Winkel {angle:.1}° | RA {:.2}\"/s | DEC {:.2}\"/s | {:.0} mm",
                    s.ra_rate_as_s,
                    s.dec_rate_as_s,
                    s.focal_length_mm,
                    angle = angle,
                ));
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
                self.calib_quality = None;
            }
        });
    }

    /// Argus' eigenes Urteil über die letzte Kalibrierung: Ampel, Kennzahlen, Begründungen.
    fn show_calibration_quality(&mut self, ui: &mut egui::Ui) {
        let Some(q) = self.calib_quality.as_ref() else {
            return;
        };
        let (col, verdict) = match q.grade {
            CalGrade::Good => (
                egui::Color32::from_rgb(120, 200, 140),
                t("● Good: ready for guiding", "● Gut: bereit zum Guiden"),
            ),
            CalGrade::Fair => (
                egui::Color32::from_rgb(235, 203, 139),
                t("● Usable: guiding works, see notes", "● Brauchbar: Guiding funktioniert, siehe Hinweise"),
            ),
            CalGrade::Poor => (
                egui::Color32::from_rgb(235, 110, 110),
                t("● Poor: please recalibrate", "● Schlecht: bitte neu kalibrieren"),
            ),
        };
        ui.add_space(8.0);
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.strong(t("Calibration quality", "Kalibrier-Qualität"));
                ui.colored_label(col, egui::RichText::new(verdict).strong());
            });
            ui.label(l10n!(
                "Axes {ortho:.1}° from perpendicular | travel RA {ra:.1} px, DEC {dec:.1} px",
                "Achsen {ortho:.1}° vom rechten Winkel | Strecke RA {ra:.1} px, DEC {dec:.1} px",
                ortho = q.ortho_err_deg,
                ra = q.ra_dist_px,
                dec = q.dec_dist_px,
            ));
            let warn = egui::Color32::from_rgb(235, 203, 139);
            for issue in &self.calib_issues {
                ui.colored_label(warn, format!("⚠ {}", cal_issue_text(issue)));
            }
            for r in &q.remarks {
                ui.colored_label(warn, format!("• {}", cal_remark_text(r)));
            }
        });
    }
}

/// Text eines Hinweises zur Kalibrier-Qualität (EN/DE).
fn cal_remark_text(r: &CalRemark) -> String {
    match r {
        CalRemark::SlightlySkewed { error_deg } => l10n!(
            "Axes slightly skewed ({error_deg:.1}°). Often light wind or DEC backlash; guiding compensates.",
            "Achsen leicht schief ({error_deg:.1}°). Oft leichter Wind oder DEC-Spiel; das Guiding gleicht es aus.",
            error_deg = error_deg,
        ),
        CalRemark::ShortishDistance { axis, px } => l10n!(
            "{} travel is short ({px:.1} px). Longer calibration pulses give a more accurate angle.",
            "{}-Strecke ist kurz ({px:.1} px). Längere Kalibrier-Pulse ergeben einen genaueren Winkel.",
            match axis {
                CalAxis::Ra => "RA",
                CalAxis::Dec => "DEC",
            },
            px = px,
        ),
        CalRemark::DecBacklashNotCleared => t(
            "DEC backlash could not be cleared. DEC rate may be underestimated.",
            "DEC-Getriebespiel ließ sich nicht freiräumen. Die DEC-Rate ist evtl. zu klein gemessen.",
        )
        .to_string(),
        CalRemark::HighDeclination { dec_deg } => l10n!(
            "Calibrated at Dec {dec_deg:+.0}°: RA is measured less accurately this close to the pole. Near Dec 0° is better.",
            "Bei Dec {dec_deg:+.0}° kalibriert: so nah am Pol wird RA ungenauer gemessen. Nahe Dec 0° ist besser.",
            dec_deg = dec_deg,
        ),
    }
}

/// Farbe und Text der Ampel.
fn quality_chip(q: CalPosQuality) -> (egui::Color32, &'static str) {
    match q {
        CalPosQuality::Good => (egui::Color32::from_rgb(120, 200, 140), t("● good for calibration", "● gut zum Kalibrieren")),
        CalPosQuality::Fair => (egui::Color32::from_rgb(235, 203, 139), t("● usable, less accurate", "● brauchbar, ungenauer")),
        CalPosQuality::Poor => (egui::Color32::from_rgb(235, 110, 110), t("● poor for calibration", "● ungünstig zum Kalibrieren")),
    }
}

/// Stundenwinkel als Text: "15 min östlich" / "1.2 h westlich".
fn ha_text(ha_h: f64) -> String {
    let side = if ha_h < 0.0 { t("east", "östlich") } else { t("west", "westlich") };
    let a = ha_h.abs();
    if a < 1.0 {
        format!("{:.0} min {side}", a * 60.0)
    } else {
        format!("{a:.1} h {side}")
    }
}

impl ArgusApp {
    /// Ganzer Kalibrier-Tab: links Einstellungen und Assistent, rechts die Mini-Ansicht.
    pub(in crate::ui) fn show_calibration_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(
            "Calibration & Alignment Wizard",
            "Kalibrierungs- & Ausrichtungs-Assistent",
        ));
        ui.add_space(4.0);
        const SIDE: f32 = 280.0;
        let avail = ui.available_width();
        if avail >= 760.0 {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(avail - SIDE - 24.0, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| self.show_calibration_main(ui),
                );
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.set_width(SIDE);
                    self.show_cal_mini_view(ui, SIDE);
                });
            });
        } else {
            self.show_calibration_main(ui);
            ui.add_space(8.0);
            self.show_cal_mini_view(ui, SIDE.min(avail));
        }
    }

    fn show_calibration_main(&mut self, ui: &mut egui::Ui) {
        self.show_calibration_position(ui);
        ui.add_space(6.0);
        self.wizard.show(ui, self.looping, self.mount_state.connected);
        self.show_calibration_quality(ui);
        self.show_calibration_options(ui);
        self.show_guiding_assistant(ui);
        self.show_polar_alignment(ui);
    }

    /// Kalibrier-Position: aktuelle Lage mit Ampel, Ziel, Schwenk-Optionen und Empfehlung.
    fn show_calibration_position(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.strong(t("Calibration position", "Kalibrier-Position"));
            ui.add_space(4.0);
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_max_width(430.0);
                    match self.cal_position_status() {
                        Some((ha, dec, q)) => {
                            let (col, txt) = quality_chip(q);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(l10n!(
                                    "Current: hour angle {}, Dec {dec:+.1}°",
                                    "Aktuell: Stundenwinkel {}, Dec {dec:+.1}°",
                                    ha_text(ha),
                                    dec = dec,
                                ));
                                ui.colored_label(col, txt);
                            });
                        }
                        None => {
                            ui.label(t(
                                "Current: no mount connected (position unknown)",
                                "Aktuell: keine Montierung verbunden (Position unbekannt)",
                            ));
                        }
                    }

                    let g = &mut self.cfg.guiding;
                    let mut changed = false;
                    ui.horizontal_wrapped(|ui| {
                        ui.label(t("Target: Dec", "Ziel: Dec"));
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut g.cal_target_dec_deg)
                                    .range(-85.0..=85.0)
                                    .speed(0.5)
                                    .suffix("°"),
                            )
                            .changed();
                        if g.cal_target_side_auto {
                            ui.label(t("distance from the meridian", "Abstand zum Meridian"));
                            let mut ha_min = g.cal_target_ha_h.abs() * 60.0;
                            if ui
                                .add(egui::DragValue::new(&mut ha_min).range(0.0..=180.0).speed(1.0).suffix(" min"))
                                .on_hover_text(t(
                                    "On the side of the meridian the telescope points to right now.",
                                    "Auf der Seite des Meridians, auf die das Teleskop gerade zeigt.",
                                ))
                                .changed()
                            {
                                g.cal_target_ha_h = -ha_min / 60.0;
                                changed = true;
                            }
                        } else {
                            ui.label(t("hour angle", "Stundenwinkel"));
                            let mut ha_min = g.cal_target_ha_h * 60.0;
                            if ui
                                .add(
                                    egui::DragValue::new(&mut ha_min)
                                        .range(-180.0..=180.0)
                                        .speed(1.0)
                                        .suffix(" min"),
                                )
                                .on_hover_text(t(
                                    "Negative = east of the meridian, positive = west.",
                                    "Negativ = östlich des Meridians, positiv = westlich.",
                                ))
                                .changed()
                            {
                                g.cal_target_ha_h = ha_min / 60.0;
                                changed = true;
                            }
                        }
                        if ui.small_button(t("Default", "Standard")).clicked() {
                            g.cal_target_dec_deg = 0.0;
                            g.cal_target_ha_h = crate::control::cal_position::DEFAULT_TARGET_HA_H;
                            g.cal_target_side_auto = true;
                            changed = true;
                        }
                    });
                    changed |= ui
                        .checkbox(
                            &mut g.cal_target_side_auto,
                            t(
                                "Choose the side of the meridian automatically (the one the telescope points to, no meridian flip)",
                                "Seite des Meridians automatisch wählen (die, auf die das Teleskop zeigt, kein Meridian-Flip)",
                            ),
                        )
                        .changed();

                    changed |= ui
                        .checkbox(
                            &mut g.cal_slew,
                            t(
                                "Slew there when calibration starts (only if the current position is not good)",
                                "Beim Start der Kalibrierung dorthin schwenken (nur wenn die aktuelle Position nicht gut ist)",
                            ),
                        )
                        .changed();
                    ui.add_enabled_ui(g.cal_slew, |ui| {
                        ui.indent("cal_slew_opts", |ui| {
                            changed |= ui
                                .checkbox(&mut g.cal_slew_confirm, t("Ask before slewing", "Vor dem Schwenk nachfragen"))
                                .changed();
                            changed |= ui
                                .checkbox(
                                    &mut g.cal_return_after,
                                    t(
                                        "Slew back to the start position afterwards",
                                        "Danach zur Ausgangsposition zurückschwenken",
                                    ),
                                )
                                .changed();
                        });
                    });
                    if changed {
                        self.save_config();
                    }

                    ui.horizontal_wrapped(|ui| {
                        let blocker = self.cal_slew_blocker();
                        let busy = self.cal_slew.is_some() || self.wizard.is_running();
                        let resp = ui.add_enabled(
                            blocker.is_none() && !busy,
                            egui::Button::new(t("🎯 Only slew there", "🎯 Nur hinschwenken")),
                        );
                        let resp = match blocker {
                            Some(why) => resp.on_disabled_hover_text(why),
                            None => resp,
                        };
                        if resp.clicked() {
                            self.slew_to_calibration_position();
                        }
                        let (ra, dec) = self.calibration_target();
                        if self.mount_state.connected {
                            let side = if self.calibration_target_ha_h() < 0.0 {
                                t("east of the meridian", "östlich des Meridians")
                            } else {
                                t("west of the meridian", "westlich des Meridians")
                            };
                            ui.small(format!("→ RA {ra:.2} h, Dec {dec:+.1}°, {side}"));
                            if self.calibration_slew_flips() {
                                ui.colored_label(
                                    egui::Color32::from_rgb(235, 120, 110),
                                    t("⚠ meridian flip", "⚠ Meridian-Flip"),
                                );
                            }
                        }
                    });

                    if let Some(phase) = self.cal_slew.as_ref().map(|cs| cs.phase) {
                        let txt = match phase {
                            CalSlewPhase::Slewing => t("Slewing to the calibration position...", "Schwenke zur Kalibrier-Position..."),
                            CalSlewPhase::Settling(_) => t("Mount settling...", "Montierung beruhigt sich..."),
                            CalSlewPhase::Calibrating => t(
                                "Calibrating at the calibration position",
                                "Kalibriere an der Kalibrier-Position",
                            ),
                            CalSlewPhase::Returning => t("Slewing back to the start position...", "Schwenke zurück zur Ausgangsposition..."),
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(egui::Color32::from_rgb(108, 182, 230), txt);
                            if !matches!(phase, CalSlewPhase::Calibrating)
                                && ui.small_button(t("■ Cancel slew", "■ Schwenk abbrechen")).clicked()
                            {
                                self.abort_calibration_slew();
                            }
                        });
                    }
                });

                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.weak(t(
                        "Recommended: Dec between -20° and +20° and within about 1.5 h of the meridian, on the side the telescope points to (like PHD2), so the mount does not flip on the way and no flip happens during calibration.\n\
                         Why: near the celestial equator a RA pulse moves the star furthest and both axes separate cleanly. Argus then scales the calibration with cos(Dec) to any target.\n\
                         The target must be above the horizon and free of obstacles. Check cables, dew shield and pier clearance.",
                        "Empfehlung: Dec zwischen -20° und +20° und höchstens etwa 1,5 h vom Meridian, auf der Seite, auf die das Teleskop zeigt (wie PHD2), damit die Montierung auf dem Weg nicht flippt und während der Kalibrierung kein Flip kommt.\n\
                         Warum: Nahe dem Himmelsäquator bewegt ein RA-Puls den Stern am weitesten, und beide Achsen trennen sich sauber. Argus rechnet die Kalibrierung danach über cos(Dec) auf jedes Ziel um.\n\
                         Das Ziel muss über dem Horizont liegen und frei von Hindernissen sein. Kabel, Taukappe und Abstand zum Pier prüfen.",
                    ));
                });
            });
        });
    }
}
