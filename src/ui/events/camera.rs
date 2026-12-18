//! Kamera-Ereignisse: Verbindung, Temperatur, Fehler und die komplette Frame-Pipeline
//! (Dark-Scan, Assistent, Guiding-Schritt, Kometen-Tracker, Stern-Inspektor, Viewport).

use crate::hardware::MountProtocol;
use crate::hardware::alpaca::{CameraCmd, CameraEvent};
use crate::hardware::bayer_luma_inplace;
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::{is_de, t};
use crate::ui::ops::FramePrep;
use crate::ui::profiler::Stage;
use crate::vision::detector::detect_stars;
use eframe::egui;
use std::time::Instant;

impl ArgusApp {
    pub(in crate::ui) fn poll_camera_events(&mut self, ctx: &egui::Context) {
        if let Some(msg) = self.ppec.poll_refinement() {
            self.status_line = msg;
        }

        // Alles Wartende auf einmal abholen. Liegen mehrere Bilder an (UI kam nicht hinterher),
        // wird nur das neueste ausgewertet: Korrekturen aus veralteten Bildern wären falsch.
        let events: Vec<CameraEvent> = self.cam_worker.rx.try_iter().collect();
        let frames_waiting = events
            .iter()
            .filter(|e| matches!(e, CameraEvent::Frame(_)))
            .count();
        let mut frames_seen = 0usize;

        let dropped = self.cam_worker.dropped_frames();
        if dropped > self.cam_frames_dropped_logged {
            append_session_log(
                "WARN",
                &format!(
                    "{} Kamera-Bilder verworfen (Oberfläche kam nicht hinterher), insgesamt {dropped}.",
                    dropped - self.cam_frames_dropped_logged
                ),
            );
            self.cam_frames_dropped_logged = dropped;
        }

        for ev in events {
            match ev {
                CameraEvent::Connected(info) => {
                    if self.cfg.hardware.auto_sync_hardware_optics && info.pixel_size_um > 0.2 {
                        self.cfg.optics.pixel_size_um = info.pixel_size_um;
                    }
                    let mut warnings: Vec<String> = Vec::new();
                    let requested_bin = self.cfg.hardware.camera_binning;
                    if requested_bin != info.bin_x {
                        let bins_txt: Vec<String> = info
                            .supported_bins
                            .iter()
                            .map(|b| format!("{b}×{b}"))
                            .collect();
                        warnings.push(if is_de() {
                            format!(
                                "Bin {requested_bin}×{requested_bin} wird von {} nicht unterstützt (unterstützt: {}) — auf {}×{} gesetzt.",
                                info.name,
                                bins_txt.join(", "),
                                info.bin_x,
                                info.bin_y
                            )
                        } else {
                            format!(
                                "Bin {requested_bin}×{requested_bin} is not supported by {} (supported: {}) — reset to {}×{}.",
                                info.name,
                                bins_txt.join(", "),
                                info.bin_x,
                                info.bin_y
                            )
                        });
                        self.cfg.hardware.camera_binning = info.bin_x;
                    }
                    if let (Some(req_g), Some(lo), Some(hi)) =
                        (self.cfg.hardware.camera_gain, info.gain_min, info.gain_max)
                    {
                        if req_g < lo || req_g > hi {
                            let eff_g = info.gain.unwrap_or_else(|| req_g.clamp(lo, hi));
                            warnings.push(if is_de() {
                                format!(
                                    "Gain {req_g} außerhalb des Bereichs von {} (unterstützt: {lo}–{hi}) — auf {eff_g} begrenzt.",
                                    info.name
                                )
                            } else {
                                format!(
                                    "Gain {req_g} is outside {}'s supported range ({lo}–{hi}) — clamped to {eff_g}.",
                                    info.name
                                )
                            });
                        }
                    }
                    self.cam_param_warning = if warnings.is_empty() {
                        None
                    } else {
                        Some(warnings.join(" "))
                    };
                    if let Some(g) = info.gain {
                        self.gain_input = g;
                        self.cfg.hardware.camera_gain = Some(g);
                    }
                    // Passendes Dark wählt das erste Bild (Bildgröße, Gain, Belichtung).
                    self.dark_checked_key = None;
                    self.status_line = format!(
                        "{}: {} ({}×{}, {})",
                        t("Connected", "Verbunden"),
                        info.name,
                        info.width,
                        info.height,
                        info.driver_label,
                    );
                    self.cam_info = Some(info);
                    self.last_error = None;
                    self.on_camera_reconnected();
                }
                CameraEvent::InfoUpdated(info) => {
                    if self.cfg.hardware.auto_sync_hardware_optics && info.pixel_size_um > 0.2 {
                        self.cfg.optics.pixel_size_um = info.pixel_size_um;
                    }
                    self.cfg.hardware.camera_binning = info.bin_x;
                    if let Some(g) = info.gain {
                        self.gain_input = g;
                        self.cfg.hardware.camera_gain = Some(g);
                    }
                    self.dark_checked_key = None;
                    self.status_line = if is_de() {
                        format!(
                            "Kamera aktualisiert: {}×{} (Bin {}×{})",
                            info.width, info.height, info.bin_x, info.bin_y
                        )
                    } else {
                        format!(
                            "Camera updated: {}×{} (Bin {}×{})",
                            info.width, info.height, info.bin_x, info.bin_y
                        )
                    };
                    self.cam_info = Some(info);
                }
                CameraEvent::Temperature(temp) => {
                    if let Some(info) = self.cam_info.as_mut() {
                        info.sensor_temp_c = temp;
                    }
                }
                CameraEvent::Disconnected => {
                    self.cam_reconnect = None;
                    self.cam_info = None;
                    self.looping = false;
                    self.paused = false;
                    self.orchestrator.stop();
                    self.phd2_logger.end_session();
                    self.reset_temporal_state();
                    self.wizard.abort();
                    self.status_line = t("Camera disconnected", "Kamera getrennt").into();
                }
                CameraEvent::Frame(mut frame) => {
                    self.cam_worker.frame_received();
                    frames_seen += 1;
                    // Dark-Scan braucht jedes Bild; sonst veraltete Bilder überspringen
                    if frames_seen < frames_waiting && !self.dark_cal.is_scanning() {
                        continue;
                    }
                    self.last_frame_id = frame.frame_id;
                    self.last_readout_ms = frame.readout_ms;
                    self.last_cam_frame_at = Some(Instant::now());
                    if self.cam_watchdog_tripped {
                        self.cam_watchdog_tripped = false;
                        append_session_log("INFO", "Kamera-Frames wieder aktiv.");
                    }

                    // Aktiver Sensor-Dark-Scan (Kappe drauf!) -> Multi-Exposure Library + RTS-Maske
                    if self.dark_cal.is_scanning() {
                        self.feed_dark_scan_frame(ctx, &frame);
                        self.ack_camera_frame(frame.frame_id);
                        continue;
                    }

                    let ms = |t: Instant| t.elapsed().as_secs_f32() * 1000.0;
                    self.profiler
                        .begin_frame(frame.readout_ms, ms(frame.captured_at));
                    let t_cal = Instant::now();
                    let mut prep = FramePrep::default();
                    self.check_dark_for_frame(&frame);
                    if self.dark_cal.applies_to(frame.width, frame.height) {
                        self.dark_cal.apply(&mut frame);
                        prep.dark_calibrated = true;
                    } else if self.hotpixel_clean_enabled && !self.wizard.is_scanning_hotpixels() {
                        self.wizard.clean_hot_pixels(&mut frame);
                        prep.hotpixel_cleaned = true;
                    }

                    // Farbkamera (rohes Bayer-Mosaik, Bin 1): farbneutrale 3x3-Binomial-Luminanz nach der
                    // Kalibrierung, genau wie in den V4.6-Trainingsdaten. Hardware-Binning summiert 2x2-Zellen
                    // bereits farbneutral, dann bleibt der Frame unveraendert.
                    if self
                        .cam_info
                        .as_ref()
                        .is_some_and(|i| i.is_color && i.bin_x == 1 && i.bin_y == 1)
                    {
                        bayer_luma_inplace(&mut frame);
                        prep.bayer_luma = true;
                    }
                    self.profiler.add(Stage::Calibration, ms(t_cal));

                    if self.wizard.is_running() && !self.mount_state.slewing {
                        let t_wiz = Instant::now();
                        self.orchestrator.stop();
                        let raw_stars = detect_stars(&frame, 24);
                        self.detected_stars = self.orchestrator.filter_banned_stars(&raw_stars);
                        let plate_scale = self.plate_scale();
                        if let Some(wp) = self.wizard.on_frame(
                            &frame,
                            &self.detected_stars,
                            plate_scale,
                            self.master_clock,
                            self.mount_state.dec_deg,
                            self.mount_state.side_of_pier,
                        ) {
                            self.send_pulse_logged(
                                "WIZ",
                                wp.ra_dir,
                                wp.ra_ms,
                                wp.dec_dir,
                                wp.dec_ms,
                                t("Calibration step", "Kalibrier-Schritt").into(),
                            );
                        }
                        self.ack_camera_frame(frame.frame_id);
                        self.profiler.add(Stage::Tracking, ms(t_wiz));
                        let t_disp = Instant::now();
                        self.update_frame_overlays(ctx, &frame);
                        self.profiler.add(Stage::Display, ms(t_disp));
                        self.profiler.end_frame();
                        continue;
                    }

                    let t_step = Instant::now();
                    let guiding = self.orchestrator.active && !self.mount_state.slewing;
                    if guiding {
                        self.prof_process_ms = 0.0;
                        self.run_guiding_step(&frame);
                    } else {
                        self.detect_stars_without_guiding(&frame);
                    }
                    self.ack_camera_frame(frame.frame_id);
                    let step_ms = ms(t_step);
                    if guiding {
                        // process_frame = Verfolgung + Stufe 1 + Stufe 2, der Rest ist Regelung
                        let s1 = self.orchestrator.last_stage1_ms;
                        let s2 = self.orchestrator.last_stage2_ms;
                        let process = self.prof_process_ms;
                        self.profiler.add(Stage::Stage1, s1);
                        self.profiler.add(Stage::Stage2, s2);
                        self.profiler.add(Stage::Tracking, process - s1 - s2);
                        self.profiler.add(Stage::Control, step_ms - process);
                    } else {
                        self.profiler.add(Stage::Tracking, step_ms);
                    }

                    // Datensammel-Modus: alle Sterne dieses Frames + Annotation auf die Platte
                    let t_rec = Instant::now();
                    self.record_training_frame(&frame, prep);
                    self.profiler.add(Stage::Control, ms(t_rec));

                    let t_disp = Instant::now();
                    self.update_frame_overlays(ctx, &frame);
                    self.profiler.add(Stage::Display, ms(t_disp));
                    self.profiler.end_frame();
                }
                CameraEvent::Error(msg) => {
                    if let Some(rc) = self.cam_reconnect.as_mut() {
                        // Neuverbindung gescheitert: nächster Versuch nach Pause
                        rc.attempt_failed(Instant::now());
                        append_session_log("WARN", &msg);
                        self.status_line = format!("⚠ {msg}");
                    } else if !(self.looping
                        && self.cam_info.is_some()
                        && self.start_camera_reconnect(msg.clone()))
                    {
                        self.enter_camera_error_state(msg);
                    }
                }
                CameraEvent::Warning(msg) => {
                    // Guiding läuft weiter; nur melden
                    append_session_log("WARN", &msg);
                    self.status_line = format!("⚠ {msg}");
                    self.last_error = Some(msg);
                }
            }
        }
    }

    /// Bestätigt dem Kamera-Thread, dass Bild `frame_id` ausgewertet und ein nötiger Puls schon
    /// unterwegs ist. Laufen die Pulse über den ST-4-Port der Kamera, wartet der Thread vor der
    /// nächsten Belichtung darauf; sonst käme der Puls erst eine Belichtung später an.
    fn ack_camera_frame(&mut self, frame_id: u64) {
        let pulses_via_camera =
            self.mount_protocol == MountProtocol::OnCameraSt4 || !self.mount_state.connected;
        let sync_next = pulses_via_camera
            && self.cam_info.is_some()
            && (self.orchestrator.active || self.wizard.is_running());
        let _ = self.cam_worker.tx.send(CameraCmd::FrameDone {
            frame_id,
            sync_next,
        });
    }
}
