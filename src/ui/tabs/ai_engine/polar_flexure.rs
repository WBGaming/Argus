//! AI-Engine-Tab, Gruppe "Polar-Drift & differentielle Flexure" (Lock-Shift).

use crate::control::kalman::DecGuideMode;
use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_ai_polar_flexure(&mut self, ui: &mut egui::Ui) {
        ui.strong(t(
            "🧭 Polar Alignment Drift & Differential Flexure (Lock-Shift)",
            "🧭 Polfehler-Korrektur (Einnordung) & Differential-Flexure (Lock-Shift)",
        ));
        ui.add_space(4.0);

        let live_drift = self.controller.live_dec_drift_arcsec_min();
        let live_pa = self.controller.live_pa_error_arcmin();
        let rec_mode = self.controller.recommended_dec_mode();
        let pa_col = if live_pa < 3.0 {
            egui::Color32::from_rgb(163, 190, 140)
        } else if live_pa < 10.0 {
            egui::Color32::from_rgb(235, 203, 139)
        } else {
            egui::Color32::from_rgb(224, 108, 117)
        };
        ui.horizontal(|ui| {
            ui.colored_label(
                pa_col,
                if is_de() {
                    format!("Live DEC-Polardrift: {:+.2}\"/min  |  Mindest-Polfehler: ~{:.1}'", live_drift, live_pa)
                } else {
                    format!("Live DEC polar drift: {:+.2}\"/min  |  Min polar error: ~{:.1}'", live_drift, live_pa)
                },
            );
            if rec_mode != self.controller.params.dec_guide_mode
                && rec_mode != DecGuideMode::Both
            {
                let lbl = match rec_mode {
                    DecGuideMode::NorthOnly => t("⚡ Apply Recommendation: North Only", "⚡ Empfehlung anwenden: Nur Nord"),
                    DecGuideMode::SouthOnly => t("⚡ Apply Recommendation: South Only", "⚡ Empfehlung anwenden: Nur Süd"),
                    DecGuideMode::Both => t("Both", "Beide"),
                };
                if ui.small_button(lbl).clicked() {
                    self.controller.params.dec_guide_mode = rec_mode;
                    self.save_config();
                }
            }
        });

        ui.checkbox(
            &mut self.controller.params.pa_drift_ff_enabled,
            t(
                "Proactive polar-drift DEC feed-forward active (compensates drift before Min-Move)",
                "Proaktive Polfehler-DEC-Vorsteuerung aktiv (kompensiert Polardrift schon vor Min-Move)",
            ),
        );
        ui.horizontal(|ui| {
            ui.label(t("Baseline DEC polar drift (\"/min):", "Basis-DEC-Polardrift (\"/min):"));
            let mut d_in = self.controller.params.pa_dec_drift_arcsec_min;
            if ui
                .add(
                    egui::DragValue::new(&mut d_in)
                        .range(-30.0..=30.0)
                        .speed(0.05)
                        .fixed_decimals(2),
                )
                .changed()
            {
                self.controller.seed_pa_drift(d_in);
            }
            if ui.small_button(t("Set to 0", "Auf 0 setzen")).clicked() {
                self.controller.seed_pa_drift(0.0);
            }
        });

        ui.add_space(6.0);
        ui.separator();
        ui.checkbox(
            &mut self.cfg.guiding.flexure_enabled,
            t(
                "Differential Flexure / Lock-Shift active (continuous anchor shift for main scope / comets)",
                "Differential-Flexure / Lock-Shift aktiv (kontinuierliche Anker-Verschiebung für Hauptoptik / Kometen)",
            ),
        );
        ui.horizontal(|ui| {
            ui.label("RA-Shift (\"/min):");
            ui.add(
                egui::DragValue::new(&mut self.cfg.guiding.flexure_ra_arcsec_min)
                    .range(-30.0..=30.0)
                    .speed(0.01)
                    .fixed_decimals(3),
            );
            ui.label("DEC-Shift (\"/min):");
            ui.add(
                egui::DragValue::new(&mut self.cfg.guiding.flexure_dec_arcsec_min)
                    .range(-30.0..=30.0)
                    .speed(0.01)
                    .fixed_decimals(3),
            );
            if ui.small_button(t("Reset", "Zurücksetzen")).clicked() {
                self.cfg.guiding.flexure_ra_arcsec_min = 0.0;
                self.cfg.guiding.flexure_dec_arcsec_min = 0.0;
            }
        });
        ui.small(t(
            "2-Point Flexure Calculator (enter drift measured on main camera frames over T minutes):",
            "2-Punkte-Flexure-Rechner (Drift aus Hauptkamera-Bildern über T Minuten eingeben):",
        ));
        ui.horizontal(|ui| {
            ui.label("ΔRA (\"):");
            ui.add(
                egui::DragValue::new(&mut self.flex_calc_dra_as)
                    .range(-600.0..=600.0)
                    .speed(0.1)
                    .fixed_decimals(2),
            );
            ui.label("ΔDEC (\"):");
            ui.add(
                egui::DragValue::new(&mut self.flex_calc_ddec_as)
                    .range(-600.0..=600.0)
                    .speed(0.1)
                    .fixed_decimals(2),
            );
            ui.label(t("Time (min):", "Zeit (Min):"));
            ui.add(
                egui::DragValue::new(&mut self.flex_calc_minutes)
                    .range(1.0..=480.0)
                    .speed(1.0)
                    .fixed_decimals(1),
            );
            if ui.button(t("📐 Compute & Enable", "📐 Berechnen & aktivieren")).clicked() {
                let t_m = self.flex_calc_minutes.max(1.0);
                // Gegenläufig zum gemessenen Hauptkamera-Drift verschieben!
                self.cfg.guiding.flexure_ra_arcsec_min = (-self.flex_calc_dra_as / t_m).clamp(-30.0, 30.0);
                self.cfg.guiding.flexure_dec_arcsec_min = (-self.flex_calc_ddec_as / t_m).clamp(-30.0, 30.0);
                self.cfg.guiding.flexure_enabled = true;
                self.save_config();
                self.status_line = format!(
                    "{}: RA {:+.3}\"/min, DEC {:+.3}\"/min",
                    t("Flexure Lock-Shift active", "Flexure Lock-Shift aktiv"),
                    self.cfg.guiding.flexure_ra_arcsec_min,
                    self.cfg.guiding.flexure_dec_arcsec_min
                );
            }
        });
    }
}
