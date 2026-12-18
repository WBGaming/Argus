//! Tab "Hardware": Guide-Kamera, Dark Library, Montierung, Rotator, Optik & N.I.N.A.-Brücke.

mod camera;
mod dark_library;
mod mount;
mod optics_nina;
mod rotator;

use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_hardware_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading(t(
                    "Hardware — ZWO Native, ASCOM Alpaca, ASCOM COM & INDI",
                    "Hardware — ZWO Nativ, ASCOM Alpaca, ASCOM COM & INDI",
                ));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.discovery_scanning,
                            egui::Button::new(if self.discovery_scanning {
                                t("⏳ Scanning...", "⏳ Scanne...")
                            } else {
                                t("🔍 Scan All Drivers & Network", "🔍 Alle Treiber & Netzwerk scannen")
                            }),
                        )
                        .clicked()
                    {
                        self.trigger_hardware_scan();
                    }
                });
            });
            if !self.discovery.notes.is_empty() {
                ui.small(if is_de() {
                    format!(
                        "Erkannt: {} | ASCOM COM: {} Kamera(s), {} Montierung(en)",
                        self.discovery.notes.join(" • "),
                        self.discovery.com_cameras.len(),
                        self.discovery.com_mounts.len()
                    )
                } else {
                    format!(
                        "Detected: {} | ASCOM COM: {} camera(s), {} mount(s)",
                        self.discovery.notes.join(" • "),
                        self.discovery.com_cameras.len(),
                        self.discovery.com_mounts.len()
                    )
                });
            }
            if ui
                .checkbox(
                    &mut self.cfg.hardware.auto_reconnect,
                    t(
                        "Reconnect automatically when camera or mount stops responding (up to 3 attempts)",
                        "Automatisch neu verbinden, wenn Kamera oder Montierung nicht mehr antworten (bis zu 3 Versuche)",
                    ),
                )
                .on_hover_text(t(
                    "After 3 failed reads, a frame timeout or lost mount telemetry, Argus reconnects after 2, 5 and 10 s. Guiding resumes and re-acquires the star. If all attempts fail, guiding stops with an error.",
                    "Nach 3 Auslesefehlern, ausbleibenden Bildern oder fehlender Montierungs-Telemetrie verbindet Argus nach 2, 5 und 10 s neu. Das Guiding läuft weiter und fängt den Stern neu ein. Scheitern alle Versuche, stoppt das Guiding mit Fehlermeldung.",
                ))
                .changed()
            {
                // Ein bereits laufender Ablauf endet regulär (Erfolg oder Fehlerzustand)
                self.save_config();
            }
            ui.add_space(6.0);

            // ==================================================================
            // 1. GUIDE-KAMERA (ZWO / ALPACA / ASCOM COM / INDI)
            // ==================================================================
            ui.group(|ui| {
                self.show_hw_camera(ui);

                self.show_hw_dark_library(ui);
            });

            // ==================================================================
            // 2. MONTIERUNG (ALPACA / ASCOM COM / INDI / ON-CAMERA ST-4)
            // ==================================================================
            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_hw_mount(ui);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_hw_rotator(ui);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_hw_optics_nina(ui);
            });
        });
    }
}
