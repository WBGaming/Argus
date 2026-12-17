//! Seitenleiste, Abschnitt "Regler (Temporal + PPEC)".

use crate::control::corrector::TemporalMode;
use crate::control::kalman::DecGuideMode;
use crate::control::ppec::PostSlewPeMode;
use crate::hardware::MountProtocol;
use crate::ui::events::guiding_step::calib_warning_text;
use crate::ui::{ActiveTab, ArgusApp};
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_sidebar_controller(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t("Controller (Temporal + PPEC)", "Regler (Temporal + PPEC)"));
        ui.checkbox(
            &mut self.controller.params.enabled,
            t("PulseGuide output active", "PulseGuide-Ausgabe aktiv"),
        );

        ui.horizontal(|ui| {
            ui.label("Temporal:");
            ui.selectable_value(
                &mut self.temporal_mode,
                TemporalMode::ClassicKalman,
                t("Classic", "Klassisch"),
            );
            ui.add_enabled_ui(self.corrector.is_loaded(), |ui| {
                ui.selectable_value(
                    &mut self.temporal_mode,
                    TemporalMode::NeuralCorrector,
                    self.corrector
                        .loaded_variant_name()
                        .map(|n| format!("{} ({n})", t("AI Corrector", "KI-Korrektor")))
                        .unwrap_or_else(|| t("AI Corrector", "KI-Korrektor").to_string()),
                );
            });
        });

        match self.temporal_mode {
            TemporalMode::ClassicKalman => {
                if ui
                    .checkbox(
                        &mut self.use_kalman_pref,
                        t("Kalman + Drift Feed-Forward", "Kalman + Drift-Vorsteuerung"),
                    )
                    .changed()
                {
                    self.controller.params.use_kalman = self.use_kalman_pref;
                }
            }
            TemporalMode::NeuralCorrector => {
                ui.small(format!(
                    "Stage-3 Δ: RA {:+.2}\" | DEC {:+.2}\"",
                    self.corrector.last_delta_ra, self.corrector.last_delta_dec
                ));
                ui.add(
                    egui::Slider::new(
                        &mut self.corrector.max_correction_as,
                        0.2..=2.5,
                    )
                    .step_by(0.1)
                    .text(t("Max AI corr. (\")", "Max. KI-Korr. (\")")),
                );
            }
        }

        if !self.corrector.is_loaded()
            && ui
                .small_button(t("🔄 Load AI corrector", "🔄 KI-Korrektor laden"))
                .clicked()
        {
            let res = self
                .corrector
                .load_variant(self.model_mgr.env(), &self.cfg.model.corrector_variant);
            match res {
                Ok(()) => {
                    self.status_line = t(
                        "Stage-3 AI Corrector loaded",
                        "Stufe-3 KI-Korrektor geladen",
                    )
                    .into();
                    self.last_error = None;
                }
                Err(e) => self.last_error = Some(format!("{}: {e}", t("Corrector", "Korrektor"))),
            }
        }

        ui.checkbox(&mut self.ppec_enabled, t("PPEC (Periodic Error)", "PPEC (Periodenfehler)"));
        if self.ppec_enabled {
            ui.add(
                egui::Slider::new(&mut self.ppec.predictive_weight, 0.0..=1.0)
                    .step_by(0.05)
                    .text(t("PPEC weight", "PPEC-Gewicht")),
            );
            ui.horizontal(|ui| {
                ui.small(t("Post-slew:", "Nach Schwenk:"));
                ui.selectable_value(
                    &mut self.cfg.hardware.post_slew_pe_mode,
                    PostSlewPeMode::RelockSidereal,
                    t("Phase re-lock", "Phase einlernen"),
                );
                ui.selectable_value(
                    &mut self.cfg.hardware.post_slew_pe_mode,
                    PostSlewPeMode::GuideImmediately,
                    t("Guide immediately", "Sofort guiden"),
                );
            });
            if self.ppec.is_relocking() {
                let rs = self.ppec.relock_status();
                let mode_lbl = if self.sidereal_relock_active {
                    "🛰 Sidereal Phase Re-Lock"
                } else {
                    "🔄 BG Phase Re-Lock"
                };
                ui.add(
                    egui::ProgressBar::new(rs.confidence)
                        .text(format!(
                            "{mode_lbl}: {:.0}% ({:.0}s)",
                            rs.confidence * 100.0,
                            rs.elapsed_s
                        ))
                        .animate(true),
                );
                ui.small(&rs.status_text);
                if ui
                    .small_button(t("⏭ Skip / Guide immediately", "⏭ Überspringen / Sofort guiden"))
                    .clicked()
                {
                    self.ppec.force_finish_relock();
                    if self.sidereal_relock_active {
                        self.sidereal_relock_active = false;
                        self.orchestrator.rezero_anchors_to_current();
                        self.controller.reset();
                        self.corrector.reset();
                    }
                }
            }
            ui.small(format!(
                "PPEC: {:.2}s (±{:.2}\") | {:.0}s (±{:.2}\")",
                self.ppec.fast_period_s,
                self.ppec.fast_amplitude_arcsec(),
                self.ppec.slow_period_s,
                self.ppec.slow_amplitude_arcsec(),
            ));
        }
        ui.add(
            egui::Slider::new(&mut self.controller.params.aggression_ra, 0.1..=1.0)
                .step_by(0.05)
                .text(t("RA Aggression", "RA-Aggressivität")),
        );
        ui.add(
            egui::Slider::new(&mut self.controller.params.aggression_dec, 0.1..=1.0)
                .step_by(0.05)
                .text(t("DEC Aggression", "DEC-Aggressivität")),
        );
        ui.add(
            egui::Slider::new(&mut self.controller.params.min_move_arcsec, 0.0..=0.5)
                .step_by(0.02)
                .text("Min-Move (\")"),
        );
        ui.horizontal(|ui| {
            ui.small("DEC:");
            ui.selectable_value(
                &mut self.controller.params.dec_guide_mode,
                DecGuideMode::Both,
                t("Both", "Beide"),
            );
            ui.selectable_value(
                &mut self.controller.params.dec_guide_mode,
                DecGuideMode::NorthOnly,
                t("North", "Nord"),
            );
            ui.selectable_value(
                &mut self.controller.params.dec_guide_mode,
                DecGuideMode::SouthOnly,
                t("South", "Süd"),
            );
        });
        ui.add(
            egui::Slider::new(&mut self.controller.params.dec_backlash_ms, 0.0..=1200.0)
                .step_by(10.0)
                .text(t("DEC Backlash (ms)", "DEC-Getriebespiel (ms)")),
        );
        if self.controller.params.dec_backlash_ms > 15.0 {
            ui.add(
                egui::Slider::new(
                    &mut self.controller.params.dec_backlash_comp_factor,
                    0.0..=1.0,
                )
                .step_by(0.05)
                .text(t("Backlash comp.", "Spiel-Komp.")),
            );
            if self.controller.last_backlash_kick_ms > 0 {
                ui.small(if is_de() {
                    format!("⚡ Letzter Backlash-Kick: +{} ms", self.controller.last_backlash_kick_ms)
                } else {
                    format!("⚡ Last backlash kick: +{} ms", self.controller.last_backlash_kick_ms)
                });
            }
        }

        ui.separator();
        ui.horizontal(|ui| {
            if ui.small_button(t("💾 Save Config", "💾 Konfiguration speichern")).clicked() {
                self.save_config();
                self.status_line = t(
                    "Settings saved to config.toml",
                    "Einstellungen in config.toml gespeichert",
                )
                .into();
            }
        });
        let hp_label = if let Some(ref prof) = self.dark_cal.profile {
            format!(
                "{} ({} HP + {} RTS)",
                prof.bad_pixels.len(),
                prof.static_hp_count,
                prof.rts_pixel_count
            )
        } else {
            format!("{}", self.wizard.report.hot_pixels.len())
        };
        ui.small(format!(
            "2D-Matrix: {} | BPM: {} | Bans: {}",
            if self.calib_matrix.valid {
                t("ACTIVE", "AKTIV")
            } else {
                t("0° Default", "0° Std")
            },
            hp_label,
            self.orchestrator.banned_objects.len()
        ));

        if let Some(msg) = self.dark_missing_warning.clone() {
            ui.colored_label(egui::Color32::from_rgb(235, 203, 139), format!("⚠ {msg}"));
            if ui.small_button(t("Open dark library", "Dark-Library öffnen")).clicked() {
                self.active_tab = ActiveTab::Hardware;
            }
        }

        if let Some(w) = self.calib_health.warning() {
            ui.colored_label(
                egui::Color32::from_rgb(235, 203, 139),
                format!("⚠ {}", calib_warning_text(w)),
            );
            ui.horizontal_wrapped(|ui| {
                if ui.small_button(t("Open calibration", "Kalibrierung öffnen")).clicked() {
                    self.active_tab = ActiveTab::Wizard;
                }
                if ui.small_button(t("✖ Dismiss", "✖ Quittieren")).clicked() {
                    self.calib_health.clear_warning();
                }
            });
        }

        if let Some(c) = self.focal_warning {
            ui.colored_label(
                egui::Color32::from_rgb(235, 203, 139),
                if is_de() {
                    format!(
                        "⚠ Brennweite passt nicht: die Kalibrierung misst {:.0} mm, eingetragen sind {:.0} mm ({:+.1} %). Reducer, Barlow oder den Wert im Hardware-Tab prüfen.",
                        c.measured_mm,
                        c.configured_mm,
                        c.deviation() * 100.0
                    )
                } else {
                    format!(
                        "⚠ Focal length mismatch: calibration measures {:.0} mm, entered is {:.0} mm ({:+.1} %). Check reducer, Barlow or the value in the Hardware tab.",
                        c.measured_mm,
                        c.configured_mm,
                        c.deviation() * 100.0
                    )
                },
            );
            ui.horizontal_wrapped(|ui| {
                let label = if is_de() {
                    format!("{:.0} mm übernehmen", c.measured_mm.round())
                } else {
                    format!("Use {:.0} mm", c.measured_mm.round())
                };
                if ui.small_button(label).clicked() {
                    self.apply_measured_focal_length();
                }
                if ui.small_button(t("✖ Ignore", "✖ Ignorieren")).clicked() {
                    self.focal_warning = None;
                }
            });
        }

        if let Some(err) = self.last_error.clone() {
            ui.separator();
            ui.colored_label(egui::Color32::from_rgb(235, 110, 110), &err);
            ui.horizontal_wrapped(|ui| {
                if self.cam_watchdog_tripped
                    && ui
                        .small_button(t("🔄 Reconnect Camera", "🔄 Kamera neu verbinden"))
                        .clicked()
                {
                    self.reconnect_camera();
                }
                if self.mount_watchdog_tripped
                    && self.mount_protocol != MountProtocol::OnCameraSt4
                    && ui
                        .small_button(t("🔄 Reconnect Mount", "🔄 Montierung neu verbinden"))
                        .clicked()
                {
                    self.reconnect_mount();
                }
                if ui.small_button(t("✖ Dismiss", "✖ Quittieren")).clicked() {
                    self.last_error = None;
                }
            });
        }
    }
}
