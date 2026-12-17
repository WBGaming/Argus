//! Hardware-Tab, Gruppe "Optik & N.I.N.A.-Brücke".

use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_hw_optics_nina(&mut self, ui: &mut egui::Ui) {
        ui.strong(t("Optics & N.I.N.A. Bridge", "Optik & N.I.N.A.-Brücke"));
        ui.checkbox(
            &mut self.cfg.hardware.auto_sync_hardware_optics,
            t(
                "Automatically sync pixel size & guide rate from camera / mount",
                "Pixelgröße & Guide-Rate automatisch von Kamera / Montierung übernehmen",
            ),
        );
        ui.add(
            egui::Slider::new(&mut self.cfg.optics.focal_length_mm, 50.0..=2500.0)
                .step_by(5.0)
                .text(t("Guide focal length (mm)", "Leitfernrohr-Brennweite (mm)")),
        );
        ui.add(
            egui::Slider::new(&mut self.cfg.optics.pixel_size_um, 1.0..=12.0)
                .step_by(0.1)
                .text(t("Pixel size (µm)", "Pixelgröße (µm)")),
        );
        ui.label(format!("{}: {:.3} \"/px", t("Plate Scale", "Abbildungsmaßstab"), self.plate_scale()));
        ui.horizontal(|ui| {
            ui.label(t("Telescope type:", "Teleskop-Typ:"));
            ui.selectable_value(
                &mut self.cfg.optics.telescope_type,
                "refractor".into(),
                t("Refractor / Guide Scope", "Refraktor / Leitfernrohr"),
            );
            ui.selectable_value(
                &mut self.cfg.optics.telescope_type,
                "newton".into(),
                "Newton / RC",
            );
            ui.selectable_value(
                &mut self.cfg.optics.telescope_type,
                "oag".into(),
                "OAG (Off-Axis)",
            );
        });
        self.show_optics_detail_controls(ui);
        ui.horizontal(|ui| {
            ui.label("Filter:");
            ui.selectable_value(
                &mut self.cfg.optics.filter_type,
                "ir685".into(),
                "685nm IR-Pass",
            );
            ui.selectable_value(
                &mut self.cfg.optics.filter_type,
                "uvir".into(),
                t("UV/IR-Cut Broadband", "UV/IR-Cut Breitband"),
            );
            ui.selectable_value(
                &mut self.cfg.optics.filter_type,
                "none".into(),
                t("No filter", "Kein Filter"),
            );
        });
        ui.add(
            egui::Slider::new(&mut self.controller.params.guide_rate_arcsec_s, 1.5..=15.0)
                .step_by(0.25)
                .text(t("Guide rate (\"/s)", "Guide-Rate (\"/s)")),
        );
        ui.separator();
        ui.checkbox(
            &mut self.nina_bridge.enabled,
            if is_de() {
                format!("N.I.N.A. TCP-Brücke aktiv (Port {})", self.nina_bridge.port)
            } else {
                format!("N.I.N.A. TCP Bridge active (Port {})", self.nina_bridge.port)
            },
        );
        ui.small(if is_de() {
            format!(
                "Verbundene N.I.N.A.-Clients: {} (in N.I.N.A. ggf. lokale LAN-IP statt 127.0.0.1 nutzen)",
                self.nina_bridge.client_count()
            )
        } else {
            format!(
                "Connected N.I.N.A. clients: {} (use localhost or local LAN IP on port 4400 in N.I.N.A.)",
                self.nina_bridge.client_count()
            )
        });
    }
}
