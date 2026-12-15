//! AI-Engine-Tab, Gruppe "Per-Star Seeing Model & Constellation Mesh Guard".

use crate::ui::ArgusApp;
use crate::ui::i18n::t;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_ai_seeing_mesh(&mut self, ui: &mut egui::Ui) {
        ui.strong(t(
            "Per-Star Seeing Model & Constellation Mesh Guard",
            "Pro-Stern Seeing-Modell & Sternbild-Gitter-Schutz",
        ));
        ui.checkbox(
            &mut self.orchestrator.seeing_model_enabled,
            t("Per-star seeing model enabled", "Pro-Stern Seeing-Modell aktiv"),
        );
        ui.checkbox(
            &mut self.orchestrator.mesh_ban_enabled,
            t(
                "Constellation mesh check (ban drifting planets/asteroids)",
                "Sternbild-Gitter-Prüfung (wandernde Planeten/Asteroiden sperren)",
            ),
        );
        ui.add_enabled_ui(self.orchestrator.mesh_ban_enabled, |ui| {
            ui.add(
                egui::Slider::new(&mut self.orchestrator.mesh_ban_thresh_px, 0.5..=4.0)
                    .step_by(0.05)
                    .text(t("Mesh breakout threshold (px)", "Gitter-Ausbruch-Schwelle (px)")),
            );
        });
        ui.horizontal(|ui| {
            ui.label(format!(
                "{}: {}",
                t("Banned objects", "Gesperrte Objekte"),
                self.orchestrator.banned_objects.len()
            ));
            if !self.orchestrator.banned_objects.is_empty()
                && ui.button(t("Clear Ban List", "Sperrliste leeren")).clicked()
            {
                self.orchestrator.clear_banned_objects();
            }
        });
    }
}
