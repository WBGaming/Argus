//! Hardware-Tab, Abschnitt "Multi-Exposure Dark Library" (innerhalb der Kamera-Gruppe).

use crate::calibration::darks::{DarkCaptureMethod, build_exposure_schedule};
use crate::hardware::alpaca::CameraCmd;
use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_hw_dark_library(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.separator();
        ui.strong(t(
            "🌑 Multi-Exposure Dark Library (Master Dark + RTS Blink Pixels + Read Noise)",
            "🌑 Mehrstufige Dunkelbild-Bibliothek (Master-Dark + RTS-Blinkpixel + Ausleserauschen)",
        ));
        ui.horizontal(|ui| {
            ui.label(t("Capture method:", "Aufnahmemethode:"));
            ui.add_enabled_ui(!self.dark_cal.is_scanning(), |ui| {
                for m in [
                    DarkCaptureMethod::MasterDarkAndBpm,
                    DarkCaptureMethod::SigmaClippedMean,
                    DarkCaptureMethod::BpmOnly,
                ] {
                    ui.selectable_value(&mut self.dark_cal.method, m, m.label());
                }
            });
        });
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!self.dark_cal.is_scanning(), |ui| {
                ui.selectable_value(
                    &mut self.dark_multi_mode,
                    true,
                    t("📚 Multi-Exposure Library", "📚 Mehrstufige Bibliothek"),
                );
                ui.selectable_value(
                    &mut self.dark_multi_mode,
                    false,
                    t("📷 Current exposure only", "📷 Nur aktuelle Belichtung"),
                );
            });
            ui.separator();
            ui.label(t("Frames/tier:", "Bilder/Stufe:"));
            ui.add_enabled(
                !self.dark_cal.is_scanning(),
                egui::DragValue::new(&mut self.dark_target_frames).range(6..=80),
            );
        });
        if self.dark_multi_mode {
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!self.dark_cal.is_scanning(), |ui| {
                    ui.label("Min (s):");
                    ui.add(
                        egui::DragValue::new(&mut self.dark_min_exp_s)
                            .range(0.05..=5.0)
                            .speed(0.05)
                            .fixed_decimals(2),
                    );
                    ui.label("Max (s):");
                    ui.add(
                        egui::DragValue::new(&mut self.dark_max_exp_s)
                            .range(0.1..=10.0)
                            .speed(0.1)
                            .fixed_decimals(2),
                    );
                    if self.dark_max_exp_s < self.dark_min_exp_s {
                        self.dark_max_exp_s = self.dark_min_exp_s;
                    }
                    ui.label(t("Tiers:", "Stufen:"));
                    ui.add(egui::DragValue::new(&mut self.dark_exp_steps).range(2..=10));
                });
            });
            let preview = build_exposure_schedule(
                self.dark_min_exp_s,
                self.dark_max_exp_s,
                self.dark_exp_steps,
            );
            let sched_str: Vec<String> =
                preview.iter().map(|e| format!("{e:.2}s")).collect();
            ui.small(format!(
                "{}: {}",
                t("Planned exposure tiers", "Geplante Belichtungsstufen"),
                sched_str.join("  →  ")
            ));
        }

        ui.horizontal(|ui| {
            if !self.dark_cal.is_scanning() {
                let btn_lbl = if self.dark_multi_mode {
                    t("🌑 Capture Dark Library (Cap On!)", "🌑 Dunkelbild-Bibliothek aufnehmen (Kappe drauf!)")
                } else {
                    t("🌑 Capture Single Dark (Cap On!)", "🌑 Einzel-Dunkelbild aufnehmen (Kappe drauf!)")
                };
                if ui
                    .add_enabled(self.looping, egui::Button::new(btn_lbl))
                    .clicked()
                {
                    self.dark_cap_confirm_open = true;
                }
            } else if ui.button(t("⏹ Abort Dark Capture", "⏹ Dunkelbild-Aufnahme abbrechen")).clicked() {
                self.dark_cal.abort_scan();
                self.exposure_s = self.dark_prev_exposure_s;
                let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                    active: true,
                    exposure_s: self.exposure_s,
                });
            }
            if self.dark_cal.has_profile() {
                ui.checkbox(&mut self.dark_cal.enabled, t("Master Dark / BPM enabled", "Master-Dark / BPM aktiv"));
            }
        });

        if self.dark_cal.is_scanning() {
            let (got, tot) = self.dark_cal.progress();
            let (s_idx, s_tot, s_exp) = self.dark_cal.sequence_progress();
            let step_frac = (got as f32 / tot as f32).clamp(0.0, 1.0);
            let total_frac = (((s_idx.saturating_sub(1)) as f32 + step_frac) / s_tot as f32)
                .clamp(0.0, 1.0);
            if s_tot > 1 {
                ui.add(
                    egui::ProgressBar::new(total_frac)
                        .text(if is_de() {
                            format!("📚 Gesamt-Bibliothek: Stufe {s_idx}/{s_tot} ({s_exp:.2}s) — {:.0}%", total_frac * 100.0)
                        } else {
                            format!("📚 Full Library: Tier {s_idx}/{s_tot} ({s_exp:.2}s) — {:.0}%", total_frac * 100.0)
                        })
                        .animate(true),
                );
            }
            ui.add(
                egui::ProgressBar::new(step_frac)
                    .text(if is_de() {
                        format!("🌑 Aktuelle Stufe ({s_exp:.2}s): {got}/{tot} Bilder ({:.0}%)", step_frac * 100.0)
                    } else {
                        format!("🌑 Current Tier ({s_exp:.2}s): {got}/{tot} frames ({:.0}%)", step_frac * 100.0)
                    })
                    .animate(true),
            );
        } else if let Some(ref prof) = self.dark_cal.profile {
            ui.colored_label(
                egui::Color32::from_rgb(163, 190, 140),
                format!(
                    "✔ {}: {:.2}s [{}] ({}×{}, {} fr.) | Bias {:.1} | σ {:.2} ADU | {} HP | {} RTS",
                    t("Active", "Aktiv"),
                    prof.exposure_ms as f64 / 1000.0,
                    prof.method.short_label(),
                    prof.width,
                    prof.height,
                    prof.frames_used,
                    prof.bias_adu,
                    prof.read_noise_adu,
                    prof.static_hp_count,
                    prof.rts_pixel_count
                ),
            );
        }

        if !self.dark_cal.library_entries.is_empty() {
            ui.add_space(4.0);
            let active_exp_ms = self.dark_cal.profile.as_ref().map(|p| p.exposure_ms);
            let entries = self.dark_cal.library_entries.clone();
            let mut to_delete: Option<(std::path::PathBuf, usize, usize)> = None;
            egui::Grid::new("dark_lib_grid")
                .striped(true)
                .spacing([12.0, 2.0])
                .show(ui, |ui| {
                    ui.small(t("Exposure", "Belichtung"));
                    ui.small(t("Method", "Methode"));
                    ui.small(t("Frames", "Bilder"));
                    ui.small("σ (ADU)");
                    ui.small("BPM (HP+RTS)");
                    ui.small("");
                    ui.end_row();
                    for ent in &entries {
                        let is_active = active_exp_ms == Some(ent.exposure_ms);
                        let exp_lbl = format!(
                            "{}{:.2}s",
                            if is_active { "▶ " } else { "" },
                            ent.exposure_ms as f64 / 1000.0
                        );
                        if is_active {
                            ui.colored_label(
                                egui::Color32::from_rgb(163, 190, 140),
                                exp_lbl,
                            );
                        } else {
                            ui.small(exp_lbl);
                        }
                        ui.small(ent.method.short_label());
                        ui.small(format!("{}", ent.frames_used));
                        ui.small(format!("{:.2}", ent.read_noise_adu));
                        ui.small(format!(
                            "{} ({}+{})",
                            ent.static_hp_count + ent.rts_pixel_count,
                            ent.static_hp_count,
                            ent.rts_pixel_count
                        ));
                        if ui.small_button("🗑").clicked() {
                            to_delete = Some((ent.path.clone(), ent.width, ent.height));
                        }
                        ui.end_row();
                    }
                });
            if let Some((path, w, h)) = to_delete {
                self.dark_cal.delete_library_entry("mounts", &path, w, h);
                self.sync_dark_hotpixels_to_map();
            }
        }
    }
}
