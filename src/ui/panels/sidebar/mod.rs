//! Linke Seitenleiste (scrollbar): Aufnahme & Guiding sowie Regler.

mod capture;
mod controller;

use crate::ui::ArgusApp;
use crate::ui::windows::TourAnchor;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_sidebar(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            let capture = ui.scope(|ui| self.show_sidebar_capture(ui));
            self.welcome
                .set_anchor(TourAnchor::SidebarCapture, capture.response.rect);

            self.show_sidebar_controller(ui);
        });
    }
}
