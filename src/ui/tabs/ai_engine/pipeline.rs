//! AI-Engine-Tab, Gruppe "Stage-1 CNN, Stage-2 Schwarm-Fusion & Stage-3 Korrektor" inkl. CPU-Parallelisierung.

use crate::control::corrector::{CORRECTOR_VARIANTS, TemporalMode, installed_corrector_variants};
use crate::orchestrator::hive::{FusionMode, HIVE_VARIANTS, installed_hive_variants};
use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use crate::ui::ops::has_newer_successor;
use crate::vision::v3_finetune::{
    detect_v3_flash_arch, find_cached_specialized, specialized_model_id,
};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_ai_pipeline(&mut self, ui: &mut egui::Ui) {
        ui.strong(t(
            "Stage-1 CNN, Stage-2 Swarm Fusion & Stage-3 Corrector",
            "Stufe-1 CNN, Stufe-2 Schwarm-Fusion & Stufe-3 Korrektor",
        ));
        let manifests: Vec<(String, String)> = self
            .model_mgr
            .manifests()
            .iter()
            .map(|m| (m.id.clone(), m.name.clone()))
            .collect();

        let mut changed_model = false;
        egui::ComboBox::from_label(t("Stage-1 Patch CNN", "Stufe-1 Patch-CNN"))
            .selected_text(&self.cfg.model.active_id)
            .show_ui(ui, |ui| {
                for (id, name) in &manifests {
                    if ui
                        .selectable_value(
                            &mut self.cfg.model.active_id,
                            id.clone(),
                            format!("{id} — {name}"),
                        )
                        .changed()
                    {
                        changed_model = true;
                    }
                }
            });
        if changed_model {
            // Bewusste Wahl einer älteren Generation merken (kein Auto-Anheben beim nächsten Start)
            self.cfg.model.pinned =
                has_newer_successor(&self.model_mgr, &self.cfg.model.active_id);
            if self.v3_auto_specialize {
                if let Some(arch) = detect_v3_flash_arch(&self.cfg.model.active_id) {
                    let spec = self.current_v3_optics_spec();
                    let expected = specialized_model_id(arch, &spec);
                    if self.cfg.model.active_id != expected {
                        self.trigger_v3_specialization(arch);
                    } else {
                        self.reload_active_model();
                    }
                } else {
                    self.reload_active_model();
                }
            } else {
                self.reload_active_model();
            }
        }

        let has_v3_model = manifests
            .iter()
            .any(|(id, _)| detect_v3_flash_arch(id).is_some());
        if has_v3_model {
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut self.v3_auto_specialize,
                    t(
                        "✨ V3-Flash Auto Optics Fine-Tuning (automatically specializes for your setup & caches in models/)",
                        "✨ V3-Flash Auto-Optik-Finetuning (spezialisiert automatisch auf dein Setup & speichert in models/)",
                    ),
                );
            });
        }
        if let Some(arch) = detect_v3_flash_arch(&self.cfg.model.active_id) {
            let ft_snap = self.v3_finetune.snapshot();
            let spec = self.current_v3_optics_spec();
            ui.horizontal(|ui| {
                let cached = find_cached_specialized("models", arch, &spec).is_some();
                let btn_lbl = if ft_snap.running {
                    t("⏳ Specialization running...", "⏳ Spezialisierung läuft...")
                } else if cached {
                    t("✨ Load Cached Optics Specialization", "✨ Gespeicherte Optik-Spezialisierung laden")
                } else {
                    t("✨ Fine-Tune for Current Optics Now", "✨ Jetzt auf aktuelle Optik feinabstimmen")
                };
                if ui
                    .add_enabled(!ft_snap.running, egui::Button::new(btn_lbl))
                    .clicked()
                {
                    self.trigger_v3_specialization(arch);
                }
                ui.small(format!(
                    "{}: {:.0}mm, {:.1}µm, {}, {}",
                    t("Target", "Ziel"),
                    spec.focal_length_mm,
                    spec.pixel_size_um,
                    spec.telescope,
                    spec.filter_type
                ));
            });
            if ft_snap.running {
                ui.add(
                    egui::ProgressBar::new(ft_snap.overall_progress)
                        .text(format!(
                            "✨ {} {} — {:.0}%",
                            t("Fine-tuning", "Feinabgleich"),
                            ft_snap.current_arch,
                            ft_snap.overall_progress * 100.0
                        ))
                        .animate(true),
                );
                ui.colored_label(
                    egui::Color32::from_rgb(235, 203, 139),
                    &ft_snap.status_line,
                );
            }
        }

        ui.horizontal(|ui| {
            ui.label(t("Stage-2 Fusion:", "Stufe-2 Fusion:"));
            ui.selectable_value(
                &mut self.orchestrator.fusion_mode,
                FusionMode::Classic,
                t("Classic (1/σ²)", "Klassisch (1/σ²)"),
            );
            let hive_ready = self.orchestrator.hive.is_loaded();
            ui.add_enabled_ui(hive_ready, |ui| {
                ui.selectable_value(
                    &mut self.orchestrator.fusion_mode,
                    FusionMode::Hive,
                    t("Argus Hive (AI)", "Argus Hive (KI)"),
                );
            });
        });

        ui.horizontal(|ui| {
            ui.label(t("Stage-3 Temporal:", "Stufe-3 Temporal:"));
            ui.selectable_value(
                &mut self.temporal_mode,
                TemporalMode::ClassicKalman,
                t("Classic (Kalman)", "Klassisch (Kalman)"),
            );
            ui.add_enabled_ui(self.corrector.is_loaded(), |ui| {
                ui.selectable_value(
                    &mut self.temporal_mode,
                    TemporalMode::NeuralCorrector,
                    t("AI Corrector (Stage-3)", "KI-Korrektor (Stufe-3)"),
                );
            });
        });

        self.show_stage23_variant_pickers(ui);

        ui.horizontal(|ui| {
            if ui.button(t("Scan Folder", "Ordner scannen")).clicked() {
                let _ = self.model_mgr.scan_models();
                self.reload_stage23_models();
            }
            if ui.button(t("Re-Benchmark", "Neu benchen")).clicked() && self.model_mgr.is_loaded() {
                if let Err(e) =
                    self.model_mgr.run_budget_benchmark(self.cfg.model.max_stars)
                {
                    self.last_error = Some(format!("{}: {e}", t("Benchmark error", "Benchmark-Fehler")));
                }
            }
        });

        ui.separator();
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

    /// Auswahl der Stage-2- (Hive) und Stage-3-Generation (Corrector): Auto oder feste Version.
    fn show_stage23_variant_pickers(&mut self, ui: &mut egui::Ui) {
        let auto = t("Auto (newest)", "Automatisch (neueste)");

        let hives = installed_hive_variants();
        let hive_loaded = self
            .orchestrator
            .hive
            .loaded_variant_name()
            .unwrap_or(t("not loaded", "nicht geladen"));
        let mut hive_sel = self.cfg.model.hive_variant.clone();
        let hive_text = variant_label(&hive_sel, HIVE_VARIANTS, auto);
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("hive_variant")
                .selected_text(hive_text)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut hive_sel, String::new(), auto);
                    for (id, name) in &hives {
                        ui.selectable_value(&mut hive_sel, id.to_string(), *name);
                    }
                });
            ui.label(format!("{} {hive_loaded}", t("Stage-2 model, active:", "Stufe-2-Modell, aktiv:")));
        });

        let correctors = installed_corrector_variants();
        let corr_loaded = self
            .corrector
            .loaded_variant_name()
            .unwrap_or(t("not loaded", "nicht geladen"));
        let mut corr_sel = self.cfg.model.corrector_variant.clone();
        let corr_text = variant_label(&corr_sel, CORRECTOR_VARIANTS, auto);
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("corrector_variant")
                .selected_text(corr_text)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut corr_sel, String::new(), auto);
                    for (id, name) in &correctors {
                        ui.selectable_value(&mut corr_sel, id.to_string(), *name);
                    }
                });
            ui.label(format!("{} {corr_loaded}", t("Stage-3 model, active:", "Stufe-3-Modell, aktiv:")));
        });

        if hive_sel != self.cfg.model.hive_variant {
            self.cfg.model.hive_variant = hive_sel;
            if let Err(e) = self
                .orchestrator
                .hive
                .reload_variant(self.model_mgr.env(), &self.cfg.model.hive_variant)
            {
                self.last_error = Some(format!("Hive: {e}"));
            }
            self.save_config();
        }
        if corr_sel != self.cfg.model.corrector_variant {
            self.cfg.model.corrector_variant = corr_sel;
            if let Err(e) = self
                .corrector
                .load_variant(self.model_mgr.env(), &self.cfg.model.corrector_variant)
            {
                self.last_error = Some(format!("{}: {e}", t("Corrector", "Korrektor")));
            }
            self.save_config();
        }
    }
}

fn variant_label(sel: &str, variants: &[(&str, &'static str)], auto: &'static str) -> &'static str {
    variants
        .iter()
        .find(|(id, _)| *id == sel)
        .map(|(_, name)| *name)
        .unwrap_or(auto)
}
