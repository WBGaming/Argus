//! Seitenleiste, Abschnitt "Aufnahme & Guiding": Loop/Guiding, Belichtung, Auto-Exposure, Anzeige-Optionen.

use crate::hardware::alpaca::CameraCmd;
use crate::hardware::telescope::MountCmd;
use crate::ui::{ActiveTab, ArgusApp};
use crate::ui::i18n::{is_de, t};
use eframe::egui;
use std::time::Instant;

impl ArgusApp {
    pub(in crate::ui) fn show_sidebar_capture(&mut self, ui: &mut egui::Ui) {
        ui.heading(t("Capture & Guiding", "Aufnahme & Guiding"));
        ui.add_space(4.0);

        if self.cam_info.is_none() {
            if ui
                .add(
                    egui::Button::new(t("🔌 Connect Hardware", "🔌 Hardware verbinden"))
                        .min_size(egui::vec2(250.0, 26.0)),
                )
                .clicked()
            {
                self.active_tab = ActiveTab::Hardware;
            }
        } else {
            let lbl = if self.looping {
                t("⏹ Stop Loop", "⏹ Loop stoppen")
            } else {
                t("▶ Start Loop", "▶ Loop starten")
            };
            if ui
                .add(egui::Button::new(lbl).min_size(egui::vec2(250.0, 26.0)))
                .clicked()
            {
                self.looping = !self.looping;
                if self.looping {
                    self.last_cam_frame_at = Some(Instant::now());
                    self.cam_watchdog_tripped = false;
                } else {
                    self.last_cam_frame_at = None;
                    self.cam_watchdog_tripped = false;
                    self.orchestrator.stop();
                    self.reset_temporal_state();
                    self.wizard.abort();
                }
                let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                    active: self.looping,
                    exposure_s: self.exposure_s,
                });
            }
        }

        ui.add_space(4.0);
        let can_track = self.looping
            && !self.mount_state.slewing
            && !self.wizard.is_running()
            && self.model_mgr.is_loaded()
            && (!self.detected_stars.is_empty() || self.orchestrator.active);
        ui.add_enabled_ui(can_track, |ui| {
            let btn_txt = if self.orchestrator.active {
                t("■ Stop Guiding", "■ Guiding stoppen")
            } else {
                t("▶ Start Guiding (Lock)", "▶ Guiding starten (Lock)")
            };
            if ui
                .add(egui::Button::new(btn_txt).min_size(egui::vec2(250.0, 28.0)))
                .clicked()
            {
                if self.orchestrator.active {
                    self.orchestrator.stop();
                    self.phd2_logger.end_session();
                    self.reset_temporal_state();
                } else if let Some((seq_len, patch_size)) = self
                    .model_mgr
                    .active_manifest()
                    .map(|m| (m.seq_len, m.patch_size))
                {
                    self.graph_panel.clear();
                    self.reset_temporal_state();
                    let mut combined = self.manual_preferred_stars.clone();
                    for s in &self.detected_stars {
                        if !combined
                            .iter()
                            .any(|m| (m.x - s.x).hypot(m.y - s.y) < 12.0)
                        {
                            combined.push(s.clone());
                        }
                    }
                    self.orchestrator.lock_stars(
                        &combined,
                        seq_len,
                        patch_size,
                    );
                    if self.orchestrator.active {
                        self.begin_phd2_log_session();
                    }
                }
            }
        });

        if self.mount_state.connected {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.small_button(t("🎯 Equator", "🎯 Äquator")).clicked() {
                    let _ = self.mount_worker.tx.send(MountCmd::SlewToCalibrationSpot);
                }
                if ui.small_button("🔄 Flip").clicked() {
                    let _ = self.mount_worker.tx.send(MountCmd::TriggerMeridianFlip);
                }
            });
        }

        ui.add_space(6.0);
        if ui
            .add(
                egui::Slider::new(&mut self.exposure_s, 0.001..=10.0)
                    .logarithmic(true)
                    .max_decimals(3)
                    .text(t("Exposure (s)", "Belichtung (s)")),
            )
            .changed()
        {
            self.last_cam_frame_at = Some(Instant::now());
            self.sync_dark_for_current_exposure();
            if self.looping {
                let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                    active: true,
                    exposure_s: self.exposure_s,
                });
            }
        }
        self.show_sidebar_gain_slider(ui);
        ui.checkbox(
            &mut self.cfg.guiding.auto_exposure_enabled,
            t("⚡ Auto-Exposure (Dark Snap)", "⚡ Belichtungsautomatik (Dark-Raster)"),
        );
        if self.cfg.guiding.auto_exposure_enabled {
            ui.indent("auto_exp_cfg", |ui| {
                ui.add(
                    egui::Slider::new(
                        &mut self.cfg.guiding.auto_exposure_min_s,
                        0.1..=2.0,
                    )
                    .step_by(0.1)
                    .text("Min (s)"),
                );
                let min_e = self.cfg.guiding.auto_exposure_min_s;
                if self.cfg.guiding.auto_exposure_max_s < min_e {
                    self.cfg.guiding.auto_exposure_max_s = min_e;
                }
                ui.add(
                    egui::Slider::new(
                        &mut self.cfg.guiding.auto_exposure_max_s,
                        min_e..=5.0,
                    )
                    .step_by(0.1)
                    .text("Max (s)"),
                );
                ui.add(
                    egui::Slider::new(
                        &mut self.cfg.guiding.auto_exposure_target_snr,
                        8.0..=50.0,
                    )
                    .step_by(1.0)
                    .text(t("Target SNR", "Ziel-SNR")),
                );
                let dark_cnt = self.usable_dark_exposures().len();
                ui.small(if dark_cnt >= 2 {
                    if is_de() {
                        format!("Dunkelbild-Raster aktiv ({dark_cnt} Stufen)")
                    } else {
                        format!("Dark Library Snap active ({dark_cnt} tiers)")
                    }
                } else {
                    t(
                        "Standard tiers (0.2–5.0s; Dark Library optional)",
                        "Standard-Stufen (0.2–5.0s; Dunkelbilder optional)",
                    )
                    .into()
                });
            });
        }
        ui.checkbox(&mut self.viewport.auto_stretch, "STF Auto-Stretch");
        if self.viewport.auto_stretch {
            ui.indent("stretch_cfg", |ui| {
                ui.add(
                    egui::Slider::new(&mut self.viewport.stretch_target_bg, 0.03..=0.40)
                        .step_by(0.01)
                        .text(t("Brightness", "Helligkeit")),
                )
                .on_hover_text(t(
                    "Brightness of the sky background in the live view. Display only, the AI always sees the unchanged image.",
                    "Helligkeit des Himmelshintergrunds in der Live-Ansicht. Nur Anzeige, die KI sieht immer das unveränderte Bild.",
                ));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.viewport.display_smooth, t("Smooth noise", "Rauschen glätten"))
                        .on_hover_text(t(
                            "Softens pixel noise for your eyes so faint stars stand out. Display only, the AI always sees the unchanged image.",
                            "Glättet das Pixelrauschen fürs Auge, damit schwache Sterne hervortreten. Nur Anzeige, die KI sieht immer das unveränderte Bild.",
                        ));
                    if ui.small_button(t("Reset", "Zurücksetzen")).clicked() {
                        self.viewport.stretch_target_bg = crate::ui::viewport::DEFAULT_STRETCH_TARGET_BG;
                        self.viewport.display_smooth = true;
                    }
                });
            });
        }
        ui.checkbox(
            &mut self.viewport.show_psf_preview,
            t("🗺 2D PSF/Seeing Preview", "🗺 2D-PSF/Seeing-Vorschau"),
        );
        ui.checkbox(
            &mut self.cloud_coasting_enabled,
            t("☁ Cloud Coasting (Blind PPEC+Drift)", "☁ Wolken-Überbrückung (Blind PPEC+Drift)"),
        );

        if let Some(t0) = self.cloud_lost_since {
            let cs = t0.elapsed().as_secs_f64();
            ui.colored_label(
                egui::Color32::from_rgb(235, 203, 139),
                if is_de() {
                    format!("☁ Wolken-Überbrückung aktiv ({:.0}s | {} Pulse)", cs, self.cloud_coasting_pulses)
                } else {
                    format!("☁ Cloud coasting active ({:.0}s | {} pulses)", cs, self.cloud_coasting_pulses)
                },
            );
        }
        if let Some(ref st) = self.settling {
            let in_s = st
                .in_range_since
                .map(|t| t.elapsed().as_secs_f64())
                .unwrap_or(0.0);
            let frac = (in_s / st.params.time_s.max(0.1)).clamp(0.0, 1.0) as f32;
            ui.add(
                egui::ProgressBar::new(frac)
                    .text(format!(
                        "🎯 N.I.N.A. Settling: {:.2}/{:.2} px ({:.1}/{:.0}s)",
                        st.last_dist_px, st.params.pixels, in_s, st.params.time_s
                    ))
                    .animate(true),
            );
        }
    }

    /// Gain direkt neben dem Live-Bild: beim Ziehen alle 250 ms an die Kamera, beim Loslassen
    /// sofort, damit die Wirkung im nächsten Bild sichtbar ist.
    fn show_sidebar_gain_slider(&mut self, ui: &mut egui::Ui) {
        let Some((lo, hi)) = self.cam_info.as_ref().and_then(|i| match (i.gain_min, i.gain_max) {
            (Some(lo), Some(hi)) if hi > lo => Some((lo, hi)),
            _ => None,
        }) else {
            return;
        };
        let mut g = self.gain_input.clamp(lo, hi);
        let resp = ui
            .add(egui::Slider::new(&mut g, lo..=hi).text("Gain"))
            .on_hover_text(t(
                "Camera gain, applied live. Darks are gain-specific: after a large change, capture a matching dark library.",
                "Kamera-Gain, wirkt live. Darks gelten pro Gain: nach größerer Änderung passende Dark-Library aufnehmen.",
            ));
        let throttled = self
            .gain_sent_at
            .is_none_or(|at| at.elapsed() >= std::time::Duration::from_millis(250));
        if resp.changed() {
            self.gain_input = g;
            self.cfg.hardware.camera_gain = Some(g);
            if !resp.dragged() || throttled {
                self.apply_camera_gain(g);
            }
        }
        // Letzten Wert nach dem Ziehen sicher senden (er kann in der Drosselpause gelegen haben).
        if resp.drag_stopped() && self.cam_info.as_ref().and_then(|i| i.gain) != Some(self.gain_input) {
            self.apply_camera_gain(self.gain_input);
        }
    }
}
