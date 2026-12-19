//! Kopfzeile: animiertes Auge mit Info-Kasten links, Tabs rechts (inkl. Cloud und Einstellungen).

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
        // Texte, die beim Start noch in der alten Sprache gesetzt wurden und seitdem
        // unverändert sind (z. B. Sprachwahl in der Willkommens-Tour), neu setzen.
        fn relabel(s: &mut String, en: &str, de: &str) {
            if s == en || s == de {
                *s = t(en, de).into();
            }
        }
        relabel(&mut self.last_pulse_summary, "No guiding command sent yet", "Noch kein Guiding-Befehl gesendet");
        relabel(
            &mut self.wizard.status_msg,
            "Ready. Connect camera & mount, check the calibration position, then start.",
            "Bereit. Kamera & Montierung verbinden, Kalibrier-Position prüfen, dann starten.",
        );
        relabel(&mut self.wizard.report.seeing_label, "Not measured yet", "Noch nicht gemessen");
        let id = &self.cfg.model.active_id;
        let (ready_en, ready_de) = (format!("Model '{id}' ready"), format!("Modell '{id}' bereit"));
        relabel(&mut self.status_line, &ready_en, &ready_de);
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(lang.window_title().to_string()));
        self.save_config();
    }

    /// Tab der Kopfzeile als echter Button (Rahmen + Fläche), der aktive Tab hervorgehoben.
    /// Vorher waren die Tabs reine `selectable_value`-Felder und sahen nicht klickbar aus.
    fn tab_button(&mut self, ui: &mut egui::Ui, tab: ActiveTab, label: &str) -> egui::Response {
        let active = self.active_tab == tab;
        let (fill, stroke, text) = if active {
            (
                egui::Color32::from_rgb(30, 58, 84),
                egui::Color32::from_rgb(108, 182, 230),
                egui::Color32::from_rgb(232, 242, 250),
            )
        } else {
            (
                egui::Color32::from_rgb(24, 30, 41),
                egui::Color32::from_rgb(47, 59, 82),
                egui::Color32::from_rgb(190, 204, 220),
            )
        };
        let mut rich = egui::RichText::new(label).color(text);
        if active {
            rich = rich.strong();
        }
        // Rahmen über den Stil statt `Button::stroke`: egui 0.38 gleicht nur Stil-Rahmen im
        // Innenabstand aus. Mit `.stroke()` wäre der Knopf in Ruhe 2 px größer als beim Hovern,
        // und die ganze Tab-Reihe springt, sobald die Maus darüber fährt.
        let hover_stroke = egui::Color32::from_rgb(108, 182, 230);
        let resp = ui
            .scope(|ui| {
                let w = &mut ui.visuals_mut().widgets;
                w.inactive.bg_stroke = egui::Stroke::new(1.0, stroke);
                w.hovered.bg_stroke = egui::Stroke::new(1.0, hover_stroke);
                w.active.bg_stroke = egui::Stroke::new(1.0, hover_stroke);
                ui.add(
                    egui::Button::new(rich)
                        .fill(fill)
                        .corner_radius(5.0)
                        .min_size(egui::vec2(0.0, 26.0)),
                )
            })
            .inner;
        if resp.clicked() {
            self.active_tab = tab;
        }
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    }

    pub(in crate::ui) fn show_top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, cloud_busy: bool) {
        ui.horizontal(|ui| {
            // Links: Auge und Schriftzug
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
            ui.add_space(8.0);

            // Rechts die Tabs (von rechts nach links gesetzt), dazwischen der Info-Kasten
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.show_top_bar_tabs(ui, cloud_busy);
                ui.add_space(10.0);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    self.show_status_box(ui, ctx);
                });
            });
        });
    }

    /// Tab-Knöpfe. Achtung: Das Layout läuft von rechts nach links, also umgekehrte Reihenfolge.
    fn show_top_bar_tabs(&mut self, ui: &mut egui::Ui, cloud_busy: bool) {
        let r = self.tab_button(ui, ActiveTab::Settings, t("⚙ Settings", "⚙ Einstellungen"));
        self.welcome.set_anchor(TourAnchor::Settings, r.rect);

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
                self.active_tab = ActiveTab::Cloud;
            }
        }

        let cloud_btn_label = if !self.model_mgr.is_loaded() {
            t("☁ Download Models!", "☁ Modelle laden!")
        } else if cloud_busy {
            t("☁ Loading...", "☁ Lädt...")
        } else {
            "☁ Cloud"
        };
        let cloud_hover = t(
            "Argus Cloud: Download AI models from CDN & optional training telemetry. Argus only goes online when you click.",
            "Argus Cloud: KI-Modelle vom CDN laden & optionale Trainings-Telemetrie. Argus geht nur nach deinem Klick online.",
        );
        let cloud_resp = if !self.model_mgr.is_loaded() {
            // Ohne Modelle bleibt der Knopf gelb hervorgehoben
            let r = ui
                .add(
                    egui::Button::new(
                        egui::RichText::new(cloud_btn_label)
                            .strong()
                            .color(egui::Color32::from_rgb(16, 22, 32)),
                    )
                    .fill(egui::Color32::from_rgb(235, 203, 139))
                    .corner_radius(5.0)
                    .min_size(egui::vec2(0.0, 26.0)),
                )
                .on_hover_text(cloud_hover);
            if r.clicked() {
                // Nur den Tab öffnen: die Verbindung zum CDN startet erst mit „Jetzt prüfen“
                self.active_tab = ActiveTab::Cloud;
            }
            r
        } else {
            self.tab_button(ui, ActiveTab::Cloud, cloud_btn_label)
                .on_hover_text(cloud_hover)
        };
        self.welcome.set_anchor(TourAnchor::Cloud, cloud_resp.rect);

        ui.separator();
        let r = self.tab_button(ui, ActiveTab::Help, t("❓ Help", "❓ Hilfe"));
        self.welcome.set_anchor(TourAnchor::TabHelp, r.rect);
        let pulse_label = format!("📜 {} ({})", t("Pulse Log", "Pulse-Log"), self.pulse_log.len());
        self.tab_button(ui, ActiveTab::PulseLog, &pulse_label);
        self.tab_button(ui, ActiveTab::Performance, "Performance");
        let r = self.tab_button(ui, ActiveTab::Wizard, t("Wizard", "Assistent"));
        self.welcome.set_anchor(TourAnchor::TabWizard, r.rect);
        let r = self.tab_button(ui, ActiveTab::AiEngine, t("AI & Engine", "KI & Engine"));
        self.welcome.set_anchor(TourAnchor::TabAi, r.rect);
        let r = self.tab_button(ui, ActiveTab::Hardware, "Hardware");
        self.welcome.set_anchor(TourAnchor::TabHardware, r.rect);
        self.tab_button(ui, ActiveTab::LiveViewport, t("Live Viewport", "Live-Ansicht"));
    }

    /// Kompakter Info-Kasten neben dem Auge: Statuszeile oben, darunter Montierung,
    /// N.I.N.A., Kometen-Tracker, KI-X-Ray und Datensammel-Aufnahme.
    fn show_status_box(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let width = ui.available_width();
        if width < 80.0 {
            return;
        }
        egui::Frame::new()
            .fill(egui::Color32::from_rgb(17, 21, 29))
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(47, 59, 82)))
            .corner_radius(6.0)
            .inner_margin(egui::Margin::symmetric(8, 3))
            .show(ui, |ui| {
                ui.set_width(width - 18.0);
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.vertical(|ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&self.status_line)
                                .size(12.5)
                                .color(egui::Color32::from_rgb(220, 230, 240)),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&self.status_line);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        self.show_status_chips(ui, ctx);
                    });
                });
            });
    }

    fn show_status_chips(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let small = |s: String, c: egui::Color32| egui::RichText::new(s).size(11.5).color(c);
        if self.mount_state.connected {
            let col = if self.mount_state.slewing {
                egui::Color32::from_rgb(235, 203, 139)
            } else {
                egui::Color32::from_rgb(136, 192, 208)
            };
            ui.label(small(
                format!(
                    "RA {:.2}h | Dec {:+.1}° | Pier {}",
                    self.mount_state.ra_hours,
                    self.mount_state.dec_deg,
                    if self.mount_state.side_of_pier == 0 { t("E", "O") } else { "W" }
                ),
                col,
            ));
        } else {
            ui.label(small(
                t("No mount connected", "Keine Montierung verbunden").into(),
                egui::Color32::from_rgb(128, 140, 160),
            ));
        }

        let nina_cnt = self.nina_bridge.client_count();
        if nina_cnt > 0 {
            ui.label(small(format!("N.I.N.A. ({nina_cnt})"), egui::Color32::from_rgb(163, 190, 140)));
        }
        if self.viewport.debug_ai_overlay {
            ui.label(small(t("🧠 AI X-Ray", "🧠 KI-X-Ray").into(), egui::Color32::from_rgb(215, 150, 245)));
        }
        if let Some(ref ct) = self.comet_tracker {
            let locked = ct.phase == CometPhase::VectorLocked;
            let col = if locked {
                egui::Color32::from_rgb(100, 235, 185)
            } else {
                egui::Color32::from_rgb(255, 185, 95)
            };
            ui.label(small(
                format!(
                    "☄ {} ({:+.1}, {:+.1}\"/m)",
                    if locked { t("Vector Lock", "Vektor-Lock") } else { t("Measuring...", "Messe...") },
                    ct.ra_as_min,
                    ct.dec_as_min
                ),
                col,
            ));
        }
        if let Some(rec) = self.dataset_recorder.as_ref() {
            // Blinkender Aufnahme-Punkt, Klick öffnet den Datensammel-Bereich im Cloud-Tab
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
                .add(egui::Button::new(small(rec_txt, col).strong()).frame(false))
                .on_hover_text(t(
                    "Training data mode is recording (click for details)",
                    "Datensammel-Modus nimmt auf (Klick für Details)",
                ))
                .clicked()
            {
                self.active_tab = ActiveTab::Cloud;
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }
}
