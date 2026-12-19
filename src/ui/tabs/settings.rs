//! Tab "Einstellungen": Ausrüstungsprofile und allgemeine Programm-Einstellungen (Sprache, Farbschema).

use crate::ui::ArgusApp;
use crate::ui::i18n::{UiLanguage, t};
use crate::ui::theme::{self, UiTheme};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_settings_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(t("Settings", "Einstellungen"));
            ui.add_space(8.0);

            self.show_profiles_group(ui);
            ui.add_space(8.0);

            ui.group(|ui| {
                ui.strong(t("Language", "Sprache"));
                ui.add_space(4.0);
                let mut lang = self.cfg.language;
                for l in UiLanguage::all() {
                    ui.radio_value(&mut lang, l, l.display_name());
                }
                if lang != self.cfg.language {
                    let ctx = ui.ctx().clone();
                    self.apply_language(&ctx, lang);
                }
                ui.add_space(4.0);
                ui.small(t(
                    "Takes effect immediately and is saved.",
                    "Wirkt sofort und wird gespeichert.",
                ));
            });

            ui.add_space(8.0);
            ui.group(|ui| {
                ui.strong(t("Theme", "Farbschema"));
                ui.add_space(4.0);
                let mut th = self.cfg.theme;
                ui.radio_value(&mut th, UiTheme::Dark, t("Dark (default)", "Dunkel (Standard)"));
                ui.radio_value(&mut th, UiTheme::NightRed, t("Night red", "Nachtrot"));
                if th != self.cfg.theme {
                    self.cfg.theme = th;
                    theme::apply(th);
                    self.save_config();
                    ui.ctx().request_repaint();
                }
                ui.add_space(4.0);
                ui.small(t(
                    "Night red shows the whole window in deep red, including the live image, so the screen disturbs the eyes' dark adaptation as little as possible. Turn the screen brightness down as well: that matters at least as much as the color.",
                    "Nachtrot zeigt das ganze Fenster in tiefem Rot, auch das Live-Bild, damit der Bildschirm die Dunkeladaption der Augen möglichst wenig stört. Zusätzlich die Bildschirmhelligkeit herunterregeln: Das macht mindestens so viel aus wie die Farbe.",
                ));
            });
        });
    }

    fn show_profiles_group(&mut self, ui: &mut egui::Ui) {
        ui.group(|ui| {
            ui.strong(t("Equipment profiles", "Ausrüstungsprofile"));
            ui.add_space(2.0);
            ui.small(t(
                "One profile per setup: camera, mount, optics, guiding settings, calibration and dark library. Language, theme, AI model and cloud settings apply to all profiles. Switching restarts Argus so that everything is loaded cleanly from the new profile.",
                "Ein Profil pro Setup: Kamera, Montierung, Optik, Guiding-Einstellungen, Kalibrierung und Dark-Library. Sprache, Farbschema, KI-Modell und Cloud-Einstellungen gelten für alle Profile. Ein Wechsel startet Argus neu, damit alles sauber aus dem neuen Profil geladen wird.",
            ));
            ui.add_space(6.0);

            let blocker = self.profile_switch_blocker();
            let active = self.cfg.active_profile.clone();
            let ctx = ui.ctx().clone();
            let mut switch_to = None;
            let mut rename_done = None;
            let mut delete_id = None;
            let entries = self.profile_list.clone();
            egui::Grid::new("profiles_grid").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
                for e in &entries {
                    let is_active = e.id == active;
                    let editing = self.profile_rename.as_ref().is_some_and(|(id, _)| *id == e.id);
                    if editing {
                        if let Some((_, buf)) = self.profile_rename.as_mut() {
                            let r = ui.add(egui::TextEdit::singleline(buf).desired_width(200.0));
                            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                rename_done = Some((e.id.clone(), buf.clone()));
                            }
                        }
                    } else if is_active {
                        ui.label(egui::RichText::new(format!("● {}", e.name)).strong());
                    } else {
                        ui.label(format!("○ {}", e.name));
                    }

                    ui.horizontal(|ui| {
                        if editing {
                            if ui.button(t("Save", "Speichern")).clicked() {
                                rename_done = self.profile_rename.clone();
                            }
                            if ui.button(t("Cancel", "Abbrechen")).clicked() {
                                self.profile_rename = None;
                            }
                            return;
                        }
                        if is_active {
                            ui.label(egui::RichText::new(t("active", "aktiv")).weak());
                        } else if ui
                            .add_enabled(blocker.is_none(), egui::Button::new(t("Switch (restarts)", "Wechseln (Neustart)")))
                            .on_disabled_hover_text(blocker.unwrap_or_default())
                            .clicked()
                        {
                            switch_to = Some(e.id.clone());
                        }
                        if ui.small_button(t("Rename", "Umbenennen")).clicked() {
                            self.profile_rename = Some((e.id.clone(), e.name.clone()));
                        }
                    });

                    ui.horizontal(|ui| {
                        if is_active || editing {
                            return;
                        }
                        if self.profile_delete_confirm.as_deref() == Some(e.id.as_str()) {
                            ui.label(t("Delete with calibration and darks?", "Mit Kalibrierung und Darks löschen?"));
                            if ui.small_button(t("Yes, delete", "Ja, löschen")).clicked() {
                                delete_id = Some(e.id.clone());
                            }
                            if ui.small_button(t("No", "Nein")).clicked() {
                                self.profile_delete_confirm = None;
                            }
                        } else if ui.small_button(t("Delete", "Löschen")).clicked() {
                            self.profile_delete_confirm = Some(e.id.clone());
                        }
                    });
                    ui.end_row();
                }
            });

            if let Some((id, name)) = rename_done
                && self.rename_profile(&id, &name)
            {
                self.profile_rename = None;
            }
            if let Some(id) = delete_id {
                self.profile_delete_confirm = None;
                self.delete_profile(&id);
            }

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(t("New profile:", "Neues Profil:"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.profile_new_name)
                        .hint_text(t("e.g. OAG on the C8", "z. B. OAG am C8"))
                        .desired_width(200.0),
                );
                ui.radio_value(&mut self.profile_new_from_current, true, t("copy of the current settings", "Kopie der aktuellen Einstellungen"));
                ui.radio_value(&mut self.profile_new_from_current, false, t("default values", "Standardwerte"));
                let name = self.profile_new_name.trim().to_string();
                if ui.add_enabled(!name.is_empty(), egui::Button::new(t("Create", "Anlegen"))).clicked()
                    && self.create_profile(&name, self.profile_new_from_current)
                {
                    self.profile_new_name.clear();
                }
            });
            ui.small(t(
                "A new profile starts without calibration and without darks. Switch to it, then connect the equipment and calibrate.",
                "Ein neues Profil beginnt ohne Kalibrierung und ohne Darks. Dorthin wechseln, dann Ausrüstung verbinden und kalibrieren.",
            ));

            if let Some(id) = switch_to {
                self.switch_profile(&ctx, &id);
            }
        });
    }
}
