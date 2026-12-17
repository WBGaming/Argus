//! Aktiver Sensor-Dark-Scan (Kappe drauf): Frame in die Multi-Exposure-Library einspeisen.

use crate::calibration::darks::{DarkFeedResult, cap_check_frame};
use crate::hardware::CameraFrame;
use crate::hardware::alpaca::CameraCmd;
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::is_de;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn feed_dark_scan_frame(&mut self, ctx: &egui::Context, frame: &CameraFrame) {
        if !self.dark_cap_verified && !self.cap_check_passes(frame) {
            self.viewport.update_frame(ctx, frame);
            return;
        }
        let res = self.dark_cal.feed_frame_library(frame, "mounts");
        match res {
            DarkFeedResult::AdvanceExposure {
                finished_exp_ms,
                next_exp_s,
                next_gain,
                step_index,
                total_steps,
            } => {
                if let Some(g) = next_gain {
                    self.apply_camera_gain(g);
                }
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
                // Ursprünglichen Gain und Belichtung wiederherstellen; das nächste Bild wählt das Dark.
                self.restore_after_dark_scan();
                self.sync_dark_hotpixels_to_map();
                // Neue Darks: frühere "ohne Darks"/"nächstliegende"-Entscheidungen neu stellen.
                self.dark_decisions.clear();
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

    /// Nach Ende oder Abbruch einer Dark-Aufnahme: Gain und Belichtung von vorher zurück.
    pub(in crate::ui) fn restore_after_dark_scan(&mut self) {
        if let Some(g) = self.dark_prev_gain.take() {
            if self.cam_info.as_ref().and_then(|i| i.gain) != Some(g) {
                self.apply_camera_gain(g);
            }
        }
        self.exposure_s = self.dark_prev_exposure_s;
        let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
            active: true,
            exposure_s: self.exposure_s,
        });
        self.dark_checked_key = None;
    }

    /// Kappen-Prüfung der ersten Bilder: unauffällige Bilder gehen normal in die Aufnahme,
    /// Bilder mit Sternen werden verworfen. Zwei unauffällige Bilder: bestanden. Zwei auffällige:
    /// Aufnahme pausieren und nachfragen (ein einzelner Treffer, etwa ein Satellit oder ein
    /// kosmisches Teilchen, reicht nicht).
    fn cap_check_passes(&mut self, frame: &CameraFrame) -> bool {
        if self.dark_cap_warning.is_some() {
            return false;
        }
        let check = cap_check_frame(frame);
        if check.looks_open() {
            self.dark_cap_counts.1 += 1;
            if self.dark_cap_counts.1 >= 2 {
                append_session_log(
                    "WARN",
                    &format!("Dark capture paused: {} stars, too bright = {}", check.stars, check.too_bright),
                );
                self.dark_cap_warning = Some(check);
            }
            false
        } else {
            self.dark_cap_counts.0 += 1;
            if self.dark_cap_counts.0 >= 2 {
                self.dark_cap_verified = true;
            }
            true
        }
    }
}
