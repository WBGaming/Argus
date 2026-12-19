//! Hardware-Tab, Abschnitt "Multi-Exposure Dark Library" (innerhalb der Kamera-Gruppe).

use crate::calibration::darks::{DarkCaptureMethod, build_exposure_schedule};
use crate::ui::ArgusApp;
use crate::ui::helpers::choice_combo;
use crate::ui::i18n::{l10n, t};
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
                choice_combo(
                    ui,
                    "hw_dark_method",
                    &mut self.dark_cal.method,
                    &[
                        DarkCaptureMethod::MasterDarkAndBpm,
                        DarkCaptureMethod::SigmaClippedMean,
                        DarkCaptureMethod::BpmOnly,
                    ],
                    |m| m.label().to_string(),
                );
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
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!self.dark_cal.is_scanning(), |ui| {
                ui.label(t("Gains:", "Gains:"));
                let cur = self.cam_info.as_ref().and_then(|i| i.gain);
                let hint = match cur {
                    Some(g) => l10n!("empty = current gain ({g})", "leer = aktueller Gain ({g})", g = g),
                    None => t("empty = current gain", "leer = aktueller Gain").to_string(),
                };
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.dark_gains_text)
                        .hint_text(hint)
                        .desired_width(140.0),
                );
                if resp.changed() {
                    self.cfg.hardware.dark_gains = parse_gain_list(&self.dark_gains_text);
                }
                if let Some(g) = cur {
                    if !self.cfg.hardware.dark_gains.contains(&g)
                        && ui.small_button(format!("+ {g}")).on_hover_text(t("Add current gain", "Aktuellen Gain hinzufügen")).clicked()
                    {
                        self.cfg.hardware.dark_gains.push(g);
                        self.cfg.hardware.dark_gains.sort_unstable();
                        self.dark_gains_text = self
                            .cfg
                            .hardware
                            .dark_gains
                            .iter()
                            .map(|g| g.to_string())
                            .collect::<Vec<_>>()
                            .join(", ");
                    }
                }
                ui.separator();
                ui.label(t("Gain tolerance ±", "Gain-Toleranz ±"));
                if ui
                    .add(egui::DragValue::new(&mut self.cfg.hardware.dark_gain_tolerance).range(0..=500))
                    .on_hover_text(t(
                        "Darks within this gain difference are used without asking. For ZWO cameras 50 gain units are 5 dB, the dark signal differs by a factor of about 1.8.",
                        "Darks innerhalb dieser Gain-Abweichung werden ohne Nachfrage verwendet. Bei ZWO-Kameras sind 50 Gain-Einheiten 5 dB, das Dunkelsignal weicht dann um etwa Faktor 1,8 ab.",
                    ))
                    .changed()
                {
                    self.dark_checked_key = None;
                }
            });
        });
        if self.dark_multi_mode {
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!self.dark_cal.is_scanning(), |ui| {
                    ui.label(t("Min (s):", "Min (s):"));
                    ui.add(
                        egui::DragValue::new(&mut self.dark_min_exp_s)
                            .range(0.05..=5.0)
                            .speed(0.05)
                            .fixed_decimals(2),
                    );
                    ui.label(t("Max (s):", "Max (s):"));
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
            let n_gains = self.dark_scan_gains().len().max(1);
            ui.small(format!(
                "{}: {}  ({} × {} Gain, {} {})",
                t("Planned exposure tiers", "Geplante Belichtungsstufen"),
                sched_str.join("  →  "),
                preview.len(),
                n_gains,
                t("approx.", "ca."),
                self.dark_scan_duration_label(&preview, n_gains)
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
                self.restore_after_dark_scan();
            }
            if !self.dark_cal.library_entries.is_empty()
                && ui
                    .checkbox(&mut self.dark_cal.enabled, t("Master Dark / BPM enabled", "Master-Dark / BPM aktiv"))
                    .changed()
            {
                self.dark_checked_key = None;
            }
        });

        if self.dark_cal.is_scanning() {
            let (got, tot) = self.dark_cal.progress();
            let (s_idx, s_tot, s_exp) = self.dark_cal.sequence_progress();
            let gain_tag = self
                .dark_cal
                .current_step_gain()
                .map(|g| format!(" · Gain {g}"))
                .unwrap_or_default();
            let step_frac = (got as f32 / tot as f32).clamp(0.0, 1.0);
            let total_frac = (((s_idx.saturating_sub(1)) as f32 + step_frac) / s_tot as f32)
                .clamp(0.0, 1.0);
            if s_tot > 1 {
                ui.add(
                    egui::ProgressBar::new(total_frac)
                        .text(l10n!(
                            "📚 Full Library: Tier {s_idx}/{s_tot} ({s_exp:.2}s{gain_tag}) — {:.0}%",
                            "📚 Gesamt-Bibliothek: Stufe {s_idx}/{s_tot} ({s_exp:.2}s{gain_tag}) — {:.0}%",
                            total_frac * 100.0,
                            s_idx = s_idx,
                            s_tot = s_tot,
                            s_exp = s_exp,
                            gain_tag = gain_tag,
                        ))
                        .animate(true),
                );
            }
            ui.add(
                egui::ProgressBar::new(step_frac)
                    .text(l10n!(
                        "🌑 Current Tier ({s_exp:.2}s): {got}/{tot} frames ({:.0}%)",
                        "🌑 Aktuelle Stufe ({s_exp:.2}s): {got}/{tot} Bilder ({:.0}%)",
                        step_frac * 100.0,
                        s_exp = s_exp,
                        got = got,
                        tot = tot,
                    ))
                    .animate(true),
            );
        } else if let Some(ref prof) = self.dark_cal.profile {
            let gain_txt = prof
                .gain
                .map(|g| format!("Gain {g}"))
                .unwrap_or_else(|| t("gain unknown", "Gain unbekannt").into());
            let derived_txt = match prof.derived {
                Some(d) => l10n!(
                    " | converted from finer dark ({f}×{f}, {mode})",
                    " | aus Bin-1-Dark umgerechnet ({f}×{f}, {mode})",
                    f = d.factor,
                    mode = if d.summed { t("summed", "summiert") } else { t("averaged", "gemittelt") }
                ),
                None => String::new(),
            };
            ui.colored_label(
                egui::Color32::from_rgb(163, 190, 140),
                format!(
                    "✔ {}: {gain_txt} · {:.2}s [{}] ({}×{}, {} fr.) | Bias {:.1} | σ {:.2} ADU | {} HP | {} RTS{derived_txt}",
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
            let active = self.dark_active_path.clone();
            let entries = self.dark_cal.library_entries.clone();
            let mut to_delete: Option<std::path::PathBuf> = None;
            egui::Grid::new("dark_lib_grid")
                .striped(true)
                .spacing([12.0, 2.0])
                .show(ui, |ui| {
                    ui.small(t("Size", "Größe"));
                    ui.small(t("Gain", "Gain"));
                    ui.small(t("Exposure", "Belichtung"));
                    ui.small(t("Method", "Methode"));
                    ui.small(t("Frames", "Bilder"));
                    ui.small("σ (ADU)");
                    ui.small("BPM (HP+RTS)");
                    ui.small("");
                    ui.end_row();
                    for ent in &entries {
                        let is_active = active.as_deref() == Some(ent.path.as_path());
                        let size_lbl = format!(
                            "{}{}×{}",
                            if is_active { "▶ " } else { "" },
                            ent.width,
                            ent.height
                        );
                        if is_active {
                            ui.colored_label(egui::Color32::from_rgb(163, 190, 140), size_lbl);
                        } else {
                            ui.small(size_lbl);
                        }
                        ui.small(ent.gain.map(|g| g.to_string()).unwrap_or_else(|| "?".into()));
                        ui.small(format!("{:.2}s", ent.exposure_ms as f64 / 1000.0));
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
                            to_delete = Some(ent.path.clone());
                        }
                        ui.end_row();
                    }
                });
            if entries.iter().any(|e| e.gain.is_none()) {
                ui.small(t(
                    "? = recorded before Argus stored the gain. Such darks count as matching any gain.",
                    "? = aufgenommen, bevor Argus den Gain gespeichert hat. Solche Darks gelten für jeden Gain als passend.",
                ));
            }
            if let Some(path) = to_delete {
                self.dark_cal.delete_library_entry(self.dark_parent(), &path);
                self.dark_active_path = None;
                self.dark_checked_key = None;
            }
        }
    }

    /// Gains der geplanten Dark-Aufnahme (leer = aktueller Kamera-Gain).
    pub(in crate::ui) fn dark_scan_gains(&self) -> Vec<i32> {
        let mut g = self.cfg.hardware.dark_gains.clone();
        g.sort_unstable();
        g.dedup();
        g
    }

    /// Geschätzte Dauer der Dark-Aufnahme, z. B. "4 min".
    pub(in crate::ui) fn dark_scan_duration_label(&self, exposures_s: &[f64], n_gains: usize) -> String {
        // pro Stufe: Bilder + verworfene Übergangsbilder, plus ~0,3 s Auslesen je Bild
        let per_gain: f64 = exposures_s
            .iter()
            .map(|e| (self.dark_target_frames as f64 + 2.0) * (e + 0.3))
            .sum();
        let secs = per_gain * n_gains as f64;
        if secs < 90.0 {
            format!("{secs:.0} s")
        } else {
            format!("{:.0} min", secs / 60.0)
        }
    }
}

/// "100, 200 300" -> [100, 200, 300] (Komma, Semikolon oder Leerzeichen als Trenner).
fn parse_gain_list(text: &str) -> Vec<i32> {
    let mut v: Vec<i32> = text
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .filter_map(|p| p.trim().parse().ok())
        .filter(|g: &i32| *g >= 0)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}
