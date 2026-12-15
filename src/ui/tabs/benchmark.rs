//! Tab "Benchmark": ONNX-Runtime-Batch-Benchmark des aktiven Modells.

use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_benchmark_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading(t("ONNX Runtime Batch Benchmark", "ONNX-Runtime Batch-Benchmark"));
        if let Some(m) = self.model_mgr.active_manifest() {
            ui.label(if is_de() {
                format!("Aktives Netz: {}  |  Patch: {}×{} px  |  Sequenz: {} Bilder", m.name, m.patch_size, m.patch_size, m.seq_len)
            } else {
                format!("Active Network: {}  |  Patch: {}×{} px  |  Sequence: {} frames", m.name, m.patch_size, m.patch_size, m.seq_len)
            });
        }
        ui.add_space(8.0);
        if !self.model_mgr.last_benchmark.is_empty() {
            egui::Grid::new("bench_grid").striped(true).show(ui, |ui| {
                ui.strong(t("Guide Stars", "Leitsterne"));
                ui.strong(t("Batch Time", "Batch-Zeit"));
                ui.strong(t("Per Star", "Pro Stern"));
                ui.strong("Status");
                ui.end_row();
                for pt in &self.model_mgr.last_benchmark {
                    let fits = pt.avg_ms <= self.cfg.model.frame_budget_ms;
                    ui.label(format!("{} {}", pt.stars, t("stars", "Sterne")));
                    ui.label(format!("{:.2} ms", pt.avg_ms));
                    ui.label(format!("{:.2} ms", pt.avg_ms / pt.stars as f32));
                    ui.colored_label(
                        if fits {
                            egui::Color32::from_rgb(163, 190, 140)
                        } else {
                            egui::Color32::from_rgb(191, 97, 106)
                        },
                        if fits {
                            t("within budget", "im Budget")
                        } else {
                            t("over budget", "über Budget")
                        },
                    );
                    ui.end_row();
                }
            });
        }
    }
}
