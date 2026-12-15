//! Linke Seitenleiste (scrollbar): Aufnahme & Guiding sowie Regler.

mod capture;
mod controller;

use crate::ui::ArgusApp;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_sidebar(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            self.show_sidebar_capture(ui);

            self.show_sidebar_controller(ui);
        });
    }
}
