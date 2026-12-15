//! Tab "AI Engine": Modelle, Seeing-Mesh, PPEC-Kalibrator, Polar-Drift/Flexure, Montierungs-Profile.

mod mount_profiles;
mod pipeline;
mod polar_flexure;
mod ppec_calibrator;
mod seeing_mesh;

use crate::ui::ArgusApp;
use crate::ui::i18n::t;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_ai_engine_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(t(
                "AI Engine, Continuous PPEC Calibrator & Mount Profiles",
                "KI-Engine, Dauer-Kalibrierer & Montierungs-Profile",
            ));
            ui.add_space(8.0);

            ui.group(|ui| {
                self.show_ai_pipeline(ui);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_ai_seeing_mesh(ui);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_ai_ppec_calibrator(ui);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_ai_polar_flexure(ui);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_ai_mount_profiles(ui);
            });
        });
    }
}
