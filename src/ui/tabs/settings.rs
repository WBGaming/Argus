//! Tab "Einstellungen": allgemeine Programm-Einstellungen (Sprache, Farbschema).

use crate::ui::ArgusApp;
use crate::ui::i18n::{UiLanguage, t};
use crate::ui::theme::{self, UiTheme};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_settings_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(t("Settings", "Einstellungen"));
            ui.add_space(8.0);

            ui.group(|ui| {
                ui.strong(t("Language", "Sprache"));
                ui.add_space(4.0);
                let mut lang = self.cfg.language;
                ui.radio_value(&mut lang, UiLanguage::En, "English");
                ui.radio_value(&mut lang, UiLanguage::De, "Deutsch");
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
}
