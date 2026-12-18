//! Tab "Einstellungen": allgemeine Programm-Einstellungen (derzeit die Sprache).

use crate::ui::ArgusApp;
use crate::ui::i18n::{UiLanguage, t};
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
        });
    }
}
