//! Aktiver Sensor-Dark-Scan (Kappe drauf): Frame in die Multi-Exposure-Library einspeisen.

use crate::calibration::darks::DarkFeedResult;
use crate::hardware::CameraFrame;
use crate::hardware::alpaca::CameraCmd;
use crate::ui::ArgusApp;
use crate::ui::i18n::is_de;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn feed_dark_scan_frame(&mut self, ctx: &egui::Context, frame: &CameraFrame) {
        let res = self.dark_cal.feed_frame_library(frame, "mounts");
        match res {
            DarkFeedResult::AdvanceExposure {
                finished_exp_ms,
                next_exp_s,
                step_index,
                total_steps,
            } => {
                self.exposure_s = next_exp_s;
                let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                    active: true,
                    exposure_s: next_exp_s,
                });
                self.sync_dark_hotpixels_to_map();
                self.status_line = if is_de() {
                    format!(
                        "🌑 Dunkelbild-Bibliothek: {:.2}s gespeichert -> starte Stufe {step_index}/{total_steps} ({next_exp_s:.2}s)...",
                        finished_exp_ms as f64 / 1000.0
                    )
                } else {
                    format!(
                        "🌑 Dark Library: {:.2}s saved -> starting tier {step_index}/{total_steps} ({next_exp_s:.2}s)...",
                        finished_exp_ms as f64 / 1000.0
                    )
                };
            }
            DarkFeedResult::FinishedAll { completed_steps } => {
                // Ursprüngliche Belichtungszeit wiederherstellen & passendes Dark laden
                self.exposure_s = self.dark_prev_exposure_s;
                let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                    active: true,
                    exposure_s: self.exposure_s,
                });
                let _ = self.dark_cal.try_load_for_exposure(
                    "mounts",
                    frame.width,
                    frame.height,
                    self.exposure_s,
                );
                self.sync_dark_hotpixels_to_map();
                self.dark_cap_remove_notice = true;
                if let Some(ref prof) = self.dark_cal.profile {
                    self.status_line = if is_de() {
                        format!(
                            "✅ Dunkelbild-Bibliothek fertig ({completed_steps} Stufe(n))! σ={:.2} ADU | {} HP | {} RTS — Kappe jetzt abnehmen!",
                            prof.read_noise_adu, prof.static_hp_count, prof.rts_pixel_count
                        )
                    } else {
                        format!(
                            "✅ Dark Library complete ({completed_steps} tier(s))! σ={:.2} ADU | {} HP | {} RTS — remove dust cap now!",
                            prof.read_noise_adu, prof.static_hp_count, prof.rts_pixel_count
                        )
                    };
                }
            }
            DarkFeedResult::Collecting | DarkFeedResult::Idle => {
                let (got, tot) = self.dark_cal.progress();
                let (s_idx, s_tot, s_exp) = self.dark_cal.sequence_progress();
                self.status_line = if is_de() {
                    format!("🌑 Dunkelbild-Bibliothek Stufe {s_idx}/{s_tot} ({s_exp:.2}s): {got}/{tot} Bilder...")
                } else {
                    format!("🌑 Dark Library tier {s_idx}/{s_tot} ({s_exp:.2}s): {got}/{tot} frames...")
                };
            }
        }
        self.viewport.update_frame(ctx, frame);
    }
}
