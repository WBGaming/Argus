//! Tab "Performance": Laufzeit-Profiling pro Bild, CPU-Parallelisierung & Zeitbudget und der
//! ONNX-Batch-Benchmark des aktiven Modells.

use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_performance_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("Performance");
            ui.add_space(8.0);

            ui.group(|ui| {
                ui.strong(t("Where the time goes (per camera frame)", "Wohin die Zeit geht (pro Kamerabild)"));
                ui.add_space(4.0);
                self.profiler.show(ui);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_cpu_settings(ui);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_onnx_benchmark(ui);
            });
        });
    }

    /// CPU-Parallelisierung & Zeitbudget (vorher im KI-Engine-Tab).
    fn show_cpu_settings(&mut self, ui: &mut egui::Ui) {
        ui.strong(t("CPU Parallelism & Frame Budget", "CPU-Parallelisierung & Zeitbudget"));
        ui.horizontal(|ui| {
            ui.label(t("Frame budget (ms):", "Bild-Zeitbudget (ms):"));
            ui.add(
                egui::DragValue::new(&mut self.cfg.model.frame_budget_ms)
                    .range(0.5..=2000.0)
                    .speed(0.5)
                    .suffix(" ms"),
            );
            ui.label(t("Max stars:", "Max. Sterne:"));
            ui.add(egui::DragValue::new(&mut self.cfg.model.max_stars).range(1..=32));
        });
        let budget_warn_ms = ((self.exposure_s * 500.0) as f32).clamp(80.0, 400.0);
        if self.cfg.model.frame_budget_ms > budget_warn_ms {
            ui.colored_label(
                egui::Color32::from_rgb(235, 203, 139),
                if is_de() {
                    format!("⚠ Hohes Zeitbudget ({:.1} ms) — bei {:.2}s Belichtung droht Bildraten-Verlust!", self.cfg.model.frame_budget_ms, self.exposure_s)
                } else {
                    format!("⚠ High frame budget ({:.1} ms) — risk of dropped frames at {:.2}s exposure!", self.cfg.model.frame_budget_ms, self.exposure_s)
                },
            );
        }

        let max_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        ui.horizontal(|ui| {
            ui.label(if is_de() {
                format!("ONNX-Instanzen / CPU-Kerne (1..{max_cores}):")
            } else {
                format!("ONNX instances / CPU cores (1..{max_cores}):")
            });
            ui.add(
                egui::DragValue::new(&mut self.cfg.model.worker_instances)
                    .range(1..=max_cores),
            );
        });
        ui.horizontal(|ui| {
            ui.label(t("Stars per ONNX instance (0 = Auto):", "Sterne pro ONNX-Instanz (0 = Auto):"));
            ui.add(
                egui::DragValue::new(&mut self.cfg.model.stars_per_instance).range(0..=32),
            );
            if ui.button(t("⚡ Apply & Benchmark", "⚡ Übernehmen & benchen")).clicked() {
                self.reload_active_model();
            }
        });
        let sample_ranges = crate::vision::model_manager::split_star_ranges(
            self.cfg.model.max_stars,
            self.cfg.model.worker_instances,
            self.cfg.model.stars_per_instance,
        );
        let plan_desc: Vec<String> = sample_ranges
            .iter()
            .map(|(lo, hi)| format!("{}", hi - lo))
            .collect();
        ui.small(if is_de() {
            format!(
                "Aktiv geladen: {} Instanz(en) | Aufteilung bei {} Sternen: [{}] Sterne parallel",
                self.model_mgr.active_instance_count(),
                self.cfg.model.max_stars,
                plan_desc.join(" + ")
            )
        } else {
            format!(
                "Loaded: {} instance(s) | Split for {} stars: [{}] stars in parallel",
                self.model_mgr.active_instance_count(),
                self.cfg.model.max_stars,
                plan_desc.join(" + ")
            )
        });
    }

    /// ONNX-Runtime-Batch-Benchmark des aktiven Modells.
    fn show_onnx_benchmark(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong(t("ONNX Runtime Batch Benchmark", "ONNX-Runtime Batch-Benchmark"));
            if ui.button(t("Re-Benchmark", "Neu benchen")).clicked() && self.model_mgr.is_loaded() {
                if let Err(e) =
                    self.model_mgr.run_budget_benchmark(self.cfg.model.max_stars)
                {
                    self.last_error = Some(format!("{}: {e}", t("Benchmark error", "Benchmark-Fehler")));
                }
            }
        });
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
