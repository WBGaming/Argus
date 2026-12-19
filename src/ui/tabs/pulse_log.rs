//! Tab "Pulse Log": Tabelle der gesendeten Guide-Pulse.

use crate::ui::ArgusApp;
use crate::ui::helpers::format_pulse_dir;
use crate::ui::i18n::t;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_pulse_log_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(t(
                "📜 Live Guiding Command Log & PHD2-Compatible GuideLog",
                "📜 Live-Guiding-Befehlslog & PHD2-kompatibles GuideLog",
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(t("💾 Export Pulses CSV", "💾 Pulse als CSV")).clicked() {
                    let mut csv = String::from("time,source,ra_cmd,dec_cmd,note\n");
                    for e in &self.pulse_log {
                        csv.push_str(&format!(
                            "{},{},\"{}\",\"{}\",\"{}\"\n",
                            e.ts,
                            e.source,
                            format_pulse_dir(e.ra_dir, e.ra_ms),
                            format_pulse_dir(e.dec_dir, e.dec_ms),
                            e.note
                        ));
                    }
                    if let Ok(()) = std::fs::write("argus_pulse_log.csv", csv) {
                        self.status_line = t(
                            "Pulse log exported: argus_pulse_log.csv",
                            "Pulse-Log exportiert: argus_pulse_log.csv",
                        )
                        .into();
                    }
                }
                if ui.button(t("🗑 Clear", "🗑 Leeren")).clicked() {
                    self.pulse_log.clear();
                }
            });
        });
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut self.phd2_logger.enabled,
                t(
                    "📄 Auto-record PHD2 Log Viewer compatible GuideLog (logs/PHD2_GuideLog_*.txt)",
                    "📄 PHD2-Log-Viewer-kompatibles GuideLog automatisch mitschreiben (logs/PHD2_GuideLog_*.txt)",
                ),
            );
            if let Some(p) = self.phd2_logger.current_path() {
                ui.colored_label(
                    egui::Color32::from_rgb(163, 190, 140),
                    format!("{}: {}", t("Active", "Aktiv"), p.display()),
                );
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
            egui::Grid::new("pulse_log_grid")
                .striped(true)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    ui.strong(t("Time", "Zeit"));
                    ui.strong(t("Mode", "Modus"));
                    ui.strong(t("RA Command", "RA-Befehl"));
                    ui.strong(t("DEC Command", "DEC-Befehl"));
                    ui.strong(t("Details", "Details"));
                    ui.end_row();
                    for e in self.pulse_log.iter().rev() {
                        ui.monospace(&e.ts);
                        let sc = match e.source {
                            "BLIND" => egui::Color32::from_rgb(235, 203, 139),
                            "WIZ" => egui::Color32::from_rgb(198, 120, 221),
                            "SETTLE" => egui::Color32::from_rgb(163, 190, 140),
                            _ => egui::Color32::from_rgb(136, 192, 208),
                        };
                        ui.colored_label(sc, e.source);
                        ui.monospace(format_pulse_dir(e.ra_dir, e.ra_ms));
                        ui.monospace(format_pulse_dir(e.dec_dir, e.dec_ms));
                        ui.small(&e.note);
                        ui.end_row();
                    }
                });
        });
    }
}
