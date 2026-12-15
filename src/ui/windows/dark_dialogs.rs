//! Dialoge rund um die Dark-Library-Aufnahme: "Kappe auf der Optik?" und "Dark Library fertig".

use crate::calibration::darks::build_exposure_schedule;
use crate::hardware::alpaca::CameraCmd;
use crate::ui::ArgusApp;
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
                    let sched_txt: Vec<String> = sched.iter().map(|e| format!("{e:.2}s")).collect();
                    ui.small(if is_de() {
                        format!(
                            "Methode: {} | Stufen: {} | {} Bilder/Stufe",
                            self.dark_cal.method.label(),
                            sched_txt.join(", "),
                            self.dark_target_frames
                        )
                    } else {
                        format!(
                            "Method: {} | Tiers: {} | {} frames/tier",
                            self.dark_cal.method.label(),
                            sched_txt.join(", "),
                            self.dark_target_frames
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
                            let first_exp = self.dark_cal.start_library_scan(
                                sched,
                                self.dark_target_frames,
                                self.dark_cal.method,
                            );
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
}
