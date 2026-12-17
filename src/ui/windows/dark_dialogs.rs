//! Dialoge rund um die Dark-Library-Aufnahme: "Kappe auf der Optik?" und "Dark Library fertig".

use crate::calibration::darks::build_exposure_schedule;
use crate::hardware::alpaca::CameraCmd;
use crate::ui::ArgusApp;
use crate::ui::ops::{DarkDecision, dark_choice_label};
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_dark_dialogs(&mut self, ctx: &egui::Context) {
        // Bestätigungs-Modal: "🧢 Kappe auf der Optik?" vor Start der Dark-Library-Aufnahme
        if self.dark_cap_confirm_open {
            egui::Window::new(t("🧢 Dust Cap on Scope?", "🧢 Kappe auf der Optik?"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(t(
                        "Please put the dust cap onto your guide scope now\n(or click '🧢 Cap On' in the 3D simulator).",
                        "Bitte setze jetzt die Staubschutzkappe auf dein Leitfernrohr\n(oder drücke im 3D-Simulator auf '🧢 Kappe drauf').",
                    ));
                    ui.add_space(6.0);
                    let sched = if self.dark_multi_mode {
                        build_exposure_schedule(
                            self.dark_min_exp_s,
                            self.dark_max_exp_s,
                            self.dark_exp_steps,
                        )
                    } else {
                        vec![self.exposure_s]
                    };
                    let gains = self.dark_scan_gains();
                    let sched_txt: Vec<String> = sched.iter().map(|e| format!("{e:.2}s")).collect();
                    let gains_txt = if gains.is_empty() {
                        t("current", "aktuell").to_string()
                    } else {
                        gains.iter().map(|g| g.to_string()).collect::<Vec<_>>().join(", ")
                    };
                    ui.small(if is_de() {
                        format!(
                            "Methode: {} | Gain: {gains_txt} | Stufen: {} | {} Bilder/Stufe | ca. {}",
                            self.dark_cal.method.label(),
                            sched_txt.join(", "),
                            self.dark_target_frames,
                            self.dark_scan_duration_label(&sched, gains.len().max(1)),
                        )
                    } else {
                        format!(
                            "Method: {} | Gain: {gains_txt} | Tiers: {} | {} frames/tier | approx. {}",
                            self.dark_cal.method.label(),
                            sched_txt.join(", "),
                            self.dark_target_frames,
                            self.dark_scan_duration_label(&sched, gains.len().max(1)),
                        )
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(t(
                                "✔ Yes, Cap is On — Start Capture",
                                "✔ Ja, Kappe ist drauf — Aufnahme starten",
                            ))
                            .clicked()
                        {
                            self.dark_cap_confirm_open = false;
                            self.orchestrator.stop();
                            self.phd2_logger.end_session();
                            self.dark_prev_exposure_s = self.exposure_s;
                            self.dark_prev_gain = self.cam_info.as_ref().and_then(|i| i.gain);
                            self.dark_cap_verified = false;
                            self.dark_cap_counts = (0, 0);
                            self.dark_cap_warning = None;
                            // Ohne Gain-Liste: mit dem aktuellen Gain aufnehmen und ihn im Dark vermerken.
                            let gains = if gains.is_empty() {
                                self.dark_prev_gain.into_iter().collect()
                            } else {
                                gains
                            };
                            let (first_gain, first_exp) = self.dark_cal.start_library_scan(
                                sched,
                                &gains,
                                self.dark_target_frames,
                                self.dark_cal.method,
                            );
                            if let Some(g) = first_gain {
                                if Some(g) != self.dark_prev_gain {
                                    self.apply_camera_gain(g);
                                }
                            }
                            self.exposure_s = first_exp;
                            let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                                active: true,
                                exposure_s: first_exp,
                            });
                            self.status_line = if is_de() {
                                format!("🌑 Dunkelbild-Bibliothek gestartet ({first_exp:.2}s) — Kappe drauf lassen...")
                            } else {
                                format!("🌑 Dark Library started ({first_exp:.2}s) — keep dust cap on...")
                            };
                        }
                        if ui.button(t("Cancel", "Abbrechen")).clicked() {
                            self.dark_cap_confirm_open = false;
                        }
                    });
                });
        }

        self.show_dark_prompt(ctx);
        self.show_dark_cap_warning(ctx);

        // Hinweis-Modal nach Abschluss der Dark-Library: Kappe wieder abnehmen!
        if self.dark_cap_remove_notice {
            egui::Window::new(t("✅ Dark Library Complete!", "✅ Dunkelbild-Bibliothek fertig!"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(t(
                        "All dark exposure tiers have been saved and the hot-pixel / RTS map was updated.\nPlease remove the dust cap from your guide scope now!",
                        "Alle Dunkelbild-Stufen wurden gespeichert und die Hotpixel-/RTS-Karte aktualisiert.\nBitte nimm jetzt die Staubschutzkappe wieder von der Optik ab!",
                    ));
                    ui.add_space(8.0);
                    if ui
                        .button(t("👍 Cap Removed — Continue", "👍 Kappe abgenommen — weiter"))
                        .clicked()
                    {
                        self.dark_cap_remove_notice = false;
                    }
                });
        }
    }

    /// Einmalige Nachfrage, wenn für die aktuellen Einstellungen kein Dark innerhalb der
    /// Gain-Toleranz existiert.
    fn show_dark_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.dark_prompt.clone() else {
            return;
        };
        let (w, h, gain) = prompt.key;
        let gain_txt = gain.map(|g| g.to_string()).unwrap_or_else(|| "?".into());
        let tol = self.cfg.hardware.dark_gain_tolerance;
        let mut decision: Option<DarkDecision> = None;
        let mut capture = false;
        egui::Window::new(t("Darks for these settings?", "Darks für diese Einstellungen?"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(if is_de() {
                    format!(
                        "Für Gain {gain_txt} · Bin {} · {w}×{h} · {:.2} s gibt es kein Dark innerhalb der Gain-Toleranz (±{tol}).",
                        prompt.bin,
                        prompt.exposure_ms as f64 / 1000.0
                    )
                } else {
                    format!(
                        "There is no dark within the gain tolerance (±{tol}) for gain {gain_txt} · bin {} · {w}×{h} · {:.2} s.",
                        prompt.bin,
                        prompt.exposure_ms as f64 / 1000.0
                    )
                });
                if let Some(ref n) = prompt.nearest {
                    ui.label(if is_de() {
                        format!(
                            "Nächstliegendes: {} (Gain-Abweichung {}).",
                            dark_choice_label(n),
                            n.gain_delta.map(|d| d.to_string()).unwrap_or_else(|| "?".into())
                        )
                    } else {
                        format!(
                            "Nearest: {} (gain difference {}).",
                            dark_choice_label(n),
                            n.gain_delta.map(|d| d.to_string()).unwrap_or_else(|| "?".into())
                        )
                    });
                } else {
                    ui.label(t(
                        "None of the existing darks fits this image size.",
                        "Keines der vorhandenen Darks passt zu dieser Bildgröße.",
                    ));
                }
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button(t("Capture darks for these settings", "Darks für diese Einstellungen aufnehmen")).clicked() {
                        capture = true;
                    }
                    if prompt.nearest.is_some() && ui.button(t("Use nearest", "Nächstliegendes verwenden")).clicked() {
                        decision = Some(DarkDecision::UseNearest);
                    }
                    if ui.button(t("Continue without darks", "Ohne Darks weiter")).clicked() {
                        decision = Some(DarkDecision::NoDarks);
                    }
                });
                ui.small(t(
                    "Asked once per setting and session. Tolerance in the dark library menu.",
                    "Wird pro Einstellung einmal je Sitzung gefragt. Toleranz im Dark-Menü.",
                ));
            });
        if capture {
            // Nur diesen Gain aufnehmen; Belichtungsstufen wie im Dark-Menü eingestellt.
            if let Some(g) = gain {
                self.cfg.hardware.dark_gains = vec![g];
                self.dark_gains_text = g.to_string();
            }
            self.dark_prompt = None;
            self.dark_cap_confirm_open = true;
        } else if let Some(d) = decision {
            self.dark_decisions.insert(prompt.key, d);
            self.dark_prompt = None;
            self.dark_checked_key = None;
        }
    }

    /// Warnung, wenn zu Beginn der Dark-Aufnahme Sterne (oder ein sehr helles Bild) zu sehen sind.
    /// Die Aufnahme ist so lange pausiert; der Nutzer kann neu prüfen, übergehen oder abbrechen.
    fn show_dark_cap_warning(&mut self, ctx: &egui::Context) {
        let Some(check) = self.dark_cap_warning else {
            return;
        };
        if !self.dark_cal.is_scanning() {
            self.dark_cap_warning = None;
            return;
        }
        let mut action = 0u8; // 1 = neu prüfen, 2 = trotzdem, 3 = abbrechen
        egui::Window::new(t("Is the dust cap on?", "Ist die Kappe drauf?"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(if check.too_bright {
                    t(
                        "The image is very bright. Light is reaching the sensor (dust cap off, daylight or a lamp?).",
                        "Das Bild ist sehr hell. Es fällt Licht auf den Sensor (Kappe ab, Tageslicht oder Lampe?).",
                    )
                    .to_string()
                } else if is_de() {
                    format!(
                        "Argus sieht noch {} Sterne im Bild. Darks müssen ohne Licht aufgenommen werden, sonst landen Sterne im Dark und werden später vom Bild abgezogen.",
                        check.stars
                    )
                } else {
                    format!(
                        "Argus still sees {} stars in the image. Darks must be captured without light, otherwise stars end up in the dark and are subtracted from later images.",
                        check.stars
                    )
                });
                ui.small(t(
                    "Capture is paused. Look at the live view to check.",
                    "Die Aufnahme ist pausiert. Zur Kontrolle siehst du das Live-Bild.",
                ));
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button(t("Cap is on now, check again", "Kappe ist jetzt drauf, erneut prüfen")).clicked() {
                        action = 1;
                    }
                    if ui.button(t("Capture anyway", "Trotzdem aufnehmen")).clicked() {
                        action = 2;
                    }
                    if ui.button(t("Cancel capture", "Aufnahme abbrechen")).clicked() {
                        action = 3;
                    }
                });
            });
        match action {
            1 => {
                self.dark_cap_counts = (0, 0);
                self.dark_cap_warning = None;
            }
            2 => {
                crate::ui::helpers::append_session_log("WARN", "Dark capture: cap check overridden by user");
                self.dark_cap_verified = true;
                self.dark_cap_warning = None;
            }
            3 => {
                self.dark_cal.abort_scan();
                self.restore_after_dark_scan();
                self.dark_cap_warning = None;
            }
            _ => {}
        }
    }
}
