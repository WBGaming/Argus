//! Kopfzeile: animiertes Auge, Tab-Leiste, Status, Cloud-Hub-Button, Sprachwahl.

use crate::ui::{ActiveTab, ArgusApp};
use crate::ui::i18n::{UiLanguage, set_language, t};
use crate::ui::star_tracking::CometPhase;
use crate::ui::windows::TourAnchor;
use eframe::egui;

impl ArgusApp {
    /// Wechselt die UI-Sprache live, passt den Fenstertitel an und speichert die Konfiguration.
    pub(in crate::ui) fn apply_language(&mut self, ctx: &egui::Context, lang: UiLanguage) {
        self.cfg.language = lang;
        set_language(lang);
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(lang.window_title().to_string()));
        self.save_config();
    }

    pub(in crate::ui) fn show_top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, cloud_busy: bool) {
        ui.horizontal(|ui| {
            let eye_resp = self.eye.paint_header_eye(ui, 42.0);
            self.welcome.set_anchor(TourAnchor::Eye, eye_resp.rect);
            if eye_resp.clicked() && self.last_error.is_some() {
                self.last_error = None;
            }
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new("ARGUS")
                    .size(22.0)
                    .strong()
                    .color(egui::Color32::from_rgb(232, 242, 250)),
            );
            ui.separator();
            ui.selectable_value(
                &mut self.active_tab,
                ActiveTab::LiveViewport,
                t("Live Viewport", "Live-Ansicht"),
            );
            let r = ui.selectable_value(&mut self.active_tab, ActiveTab::Hardware, "Hardware");
            self.welcome.set_anchor(TourAnchor::TabHardware, r.rect);
            let r = ui.selectable_value(
                &mut self.active_tab,
                ActiveTab::AiEngine,
                t("AI & Engine", "KI & Engine"),
            );
            self.welcome.set_anchor(TourAnchor::TabAi, r.rect);
            let r = ui.selectable_value(
                &mut self.active_tab,
                ActiveTab::Wizard,
                t("Wizard", "Assistent"),
            );
            self.welcome.set_anchor(TourAnchor::TabWizard, r.rect);
            ui.selectable_value(
                &mut self.active_tab,
                ActiveTab::Benchmark,
                t("CPU Benchmark", "CPU-Benchmark"),
            );
            ui.selectable_value(
                &mut self.active_tab,
                ActiveTab::PulseLog,
                format!("📜 {} ({})", t("Pulse Log", "Pulse-Log"), self.pulse_log.len()),
            );
            let r = ui.selectable_value(
                &mut self.active_tab,
                ActiveTab::Help,
                t("❓ Help", "❓ Hilfe"),
            );
            self.welcome.set_anchor(TourAnchor::TabHelp, r.rect);
            ui.separator();
            let cloud_btn_label = if !self.model_mgr.is_loaded() {
                t("☁ Download Models!", "☁ Modelle laden!")
            } else if cloud_busy {
                t("☁ Loading...", "☁ Lädt...")
            } else {
                "☁ Cloud"
            };
            let cloud_btn = if !self.model_mgr.is_loaded() {
                egui::Button::new(
                    egui::RichText::new(cloud_btn_label)
                        .strong()
                        .color(egui::Color32::from_rgb(16, 22, 32)),
                )
                .fill(egui::Color32::from_rgb(235, 203, 139))
            } else {
                egui::Button::new(cloud_btn_label)
            };
            let cloud_resp = ui.add(cloud_btn).on_hover_text(t(
                "Argus Cloud: Download AI models from CDN & optional training telemetry. Argus only goes online when you click.",
                "Argus Cloud: KI-Modelle vom CDN laden & optionale Trainings-Telemetrie. Argus geht nur nach deinem Klick online.",
            ));
            self.welcome.set_anchor(TourAnchor::Cloud, cloud_resp.rect);
            if cloud_resp.clicked() {
                // Nur Fenster öffnen: die Verbindung zum CDN startet erst mit „Jetzt prüfen“
                self.show_cloud_window = !self.show_cloud_window;
            }
            if let Some(ver) = self.app_update_badge() {
                // Neue Argus-Version gefunden (oder bereits installiert): Klick öffnet den Update-Bereich
                if ui
                    .add(egui::Button::new(
                        egui::RichText::new(format!("⬆ v{ver}"))
                            .strong()
                            .color(egui::Color32::from_rgb(235, 203, 139)),
                    ))
                    .on_hover_text(t(
                        "A new Argus version is available (click for details)",
                        "Eine neue Argus-Version ist verfügbar (Klick für Details)",
                    ))
                    .clicked()
                {
                    self.show_cloud_window = true;
                }
            }
            if let Some(rec) = self.dataset_recorder.as_ref() {
                // Blinkender Aufnahme-Punkt, Klick öffnet den Datensammel-Bereich im Cloud-Fenster
                let blink = (ctx.input(|i| i.time) * 2.0).sin() > -0.3;
                let col = if self.training_cap_reached {
                    egui::Color32::from_rgb(235, 203, 139)
                } else if blink {
                    egui::Color32::from_rgb(235, 90, 90)
                } else {
                    egui::Color32::from_rgb(120, 50, 50)
                };
                let rec_txt = format!("● REC {}", rec.frames_total);
                if ui
                    .add(egui::Button::new(egui::RichText::new(rec_txt).strong().color(col)).frame(false))
                    .on_hover_text(t(
                        "Training data mode is recording (click for details)",
                        "Datensammel-Modus nimmt auf (Klick für Details)",
                    ))
                    .clicked()
                {
                    self.show_cloud_window = true;
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
            ui.separator();
            ui.label(&self.status_line);

            if self.mount_state.connected {
                ui.separator();
                ui.colored_label(
                    if self.mount_state.slewing {
                        egui::Color32::from_rgb(235, 203, 139)
                    } else {
                        egui::Color32::from_rgb(136, 192, 208)
                    },
                    format!(
                        "RA {:.2}h | Dec {:+.1}° | Pier {}",
                        self.mount_state.ra_hours,
                        self.mount_state.dec_deg,
                        if self.mount_state.side_of_pier == 0 {
                            t("E", "O")
                        } else {
                            "W"
                        }
                    ),
                );
            }

            let nina_cnt = self.nina_bridge.client_count();
            if nina_cnt > 0 {
                ui.separator();
                ui.colored_label(
                    egui::Color32::from_rgb(163, 190, 140),
                    format!("N.I.N.A. ({nina_cnt})"),
                );
            }
            if self.viewport.debug_ai_overlay {
                ui.separator();
                ui.colored_label(
                    egui::Color32::from_rgb(215, 150, 245),
                    t("🧠 AI X-Ray", "🧠 KI-X-Ray"),
                );
            }
            if let Some(ref ct) = self.comet_tracker {
                ui.separator();
                let col = if ct.phase == CometPhase::VectorLocked {
                    egui::Color32::from_rgb(100, 235, 185)
                } else {
                    egui::Color32::from_rgb(255, 185, 95)
                };
                ui.colored_label(
                    col,
                    format!(
                        "☄ {} ({:+.1}, {:+.1}\"/m)",
                        if ct.phase == CometPhase::VectorLocked {
                            t("Vector Lock", "Vektor-Lock")
                        } else {
                            t("Measuring...", "Messe...")
                        },
                        ct.ra_as_min,
                        ct.dec_as_min
                    ),
                );
            }

            // Sprach-Dropdown ganz rechts in der Kopfzeile (EN Standard / DE umschaltbar)
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut lang = self.cfg.language;
                let combo = egui::ComboBox::from_id_salt("ui_lang_combo")
                    .width(64.0)
                    .selected_text(format!("🌐 {}", lang.code()))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut lang, UiLanguage::En, "🇬🇧 English");
                        ui.selectable_value(&mut lang, UiLanguage::De, "🇩🇪 Deutsch");
                    });
                self.welcome.set_anchor(TourAnchor::Language, combo.response.rect);
                if lang != self.cfg.language {
                    self.apply_language(ctx, lang);
                }
            });
        });
    }
}
