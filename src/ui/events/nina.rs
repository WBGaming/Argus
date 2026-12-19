//! Befehle der N.I.N.A.-/PHD2-JSON-RPC-Brücke (Port 4400) ausführen.

use crate::hardware::MountProtocol;
use crate::hardware::alpaca::CameraCmd;
use crate::hardware::nina_bridge::NinaCmd;
use crate::hardware::telescope::MountCmd;
use crate::ui::ArgusApp;
use crate::ui::i18n::{l10n, t};
use crate::ui::star_tracking::SettlingState;
use crate::ui::wizard::CalibMatrix;
use eframe::egui;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

impl ArgusApp {
    pub(in crate::ui) fn poll_nina_commands(&mut self, ctx: &egui::Context) {
        while let Ok(cmd) = self.nina_bridge.rx.try_recv() {
            match cmd {
                NinaCmd::StartLoop => {
                    if self.cam_info.is_some() && !self.looping {
                        self.looping = true;
                        let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                            active: true,
                            exposure_s: self.exposure_s,
                        });
                    }
                }
                NinaCmd::StartGuide { settle, recalibrate } => {
                    self.paused = false;
                    // PHD2-Semantik: recalibrate erzwingt eine neue Kalibrierung. Ohne gültige
                    // Kalibrierung misst QuickCal die Achsen beim Guiden (kein Dialog, unbeaufsichtigt).
                    if recalibrate && !self.orchestrator.active {
                        self.calib_matrix.valid = false;
                    }
                    if self.looping
                        && !self.mount_state.slewing
                        && !self.orchestrator.active
                        && !self.detected_stars.is_empty()
                    {
                        self.start_guiding_session();
                    }
                    if self.orchestrator.active {
                        self.nina_bridge.broadcast_start_guiding();
                        let sp = settle.unwrap_or_default();
                        self.nina_bridge.broadcast_settle_begin();
                        self.settling = Some(SettlingState {
                            params: sp,
                            started_at: Instant::now(),
                            in_range_since: None,
                            total_frames: 0,
                            dropped_frames: 0,
                            last_dist_px: 0.0,
                        });
                        self.status_line = l10n!(
                            "N.I.N.A. Guide Start — settling < {:.2} px for {:.0}s...",
                            "N.I.N.A. Guide-Start — Beruhigung < {:.2} px für {:.0}s...",
                            sp.pixels,
                            sp.time_s,
                        );
                    } else {
                        self.nina_bridge.broadcast_settle_done_status(
                            1,
                            Some(t(
                                "Could not start guiding (loop off or no stars)",
                                "Guiding konnte nicht gestartet werden (Loop aus oder keine Sterne)",
                            )),
                            0,
                            0,
                        );
                    }
                }
                NinaCmd::StopCapture => {
                    if let Some(st) = self.settling.take() {
                        self.nina_bridge.broadcast_settle_done_status(
                            1,
                            Some(t("Guiding stopped", "Guiding gestoppt")),
                            st.total_frames,
                            st.dropped_frames,
                        );
                    }
                    self.orchestrator.stop();
                    self.phd2_logger.end_session();
                    self.reset_temporal_state();
                    self.looping = false;
                    let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                        active: false,
                        exposure_s: self.exposure_s,
                    });
                }
                NinaCmd::SetPaused(p) => {
                    self.paused = p;
                }
                NinaCmd::Dither {
                    pixels,
                    ra_only,
                    settle,
                } => {
                    if self.orchestrator.active {
                        let nanos = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.subsec_nanos())
                            .unwrap_or(1);
                        let (dx, dy) = if ra_only {
                            let sign = if nanos % 2 == 0 { 1.0 } else { -1.0 };
                            let ang = self.wizard.report.camera_angle_deg.to_radians();
                            (
                                (sign * pixels * ang.cos()) as f32,
                                (sign * pixels * ang.sin()) as f32,
                            )
                        } else {
                            let ang = (nanos as f64) * 0.000_006_283_185;
                            ((pixels * ang.cos()) as f32, (pixels * ang.sin()) as f32)
                        };
                        self.orchestrator.apply_dither(dx, dy);
                        self.phd2_logger
                            .log_info(&format!("Dither by {dx:.3}, {dy:.3}"));
                        // Nur die Lage springt: Drift, DEC-Getriebezustand und Rauschmaß bleiben.
                        // Die TCN-Historie enthielte den Sprung, deshalb dort neu beginnen.
                        self.controller.on_dither();
                        self.corrector.reset();
                        self.ppec.reset_tracking_state();
                        self.last_applied_ra_arcsec = 0.0;
                        self.last_applied_dec_arcsec = 0.0;
                        let sp = settle.unwrap_or_default();
                        self.nina_bridge.broadcast_settle_begin();
                        self.settling = Some(SettlingState {
                            params: sp,
                            started_at: Instant::now(),
                            in_range_since: None,
                            total_frames: 0,
                            dropped_frames: 0,
                            last_dist_px: pixels,
                        });
                        self.status_line = l10n!(
                            "N.I.N.A. Dither ({dx:+.1}, {dy:+.1} px) — settling < {:.2} px for {:.0}s...",
                            "N.I.N.A. Dither ({dx:+.1}, {dy:+.1} px) — Beruhigung < {:.2} px für {:.0}s...",
                            sp.pixels,
                            sp.time_s,
                            dx = dx,
                            dy = dy,
                        );
                    } else {
                        self.nina_bridge.broadcast_settle_done_status(
                            1,
                            Some(t(
                                "Dither unavailable (guiding inactive)",
                                "Dither nicht möglich (Guiding inaktiv)",
                            )),
                            0,
                            0,
                        );
                    }
                }
                NinaCmd::SetExposureMs(ms) => {
                    self.exposure_s = (ms as f64 / 1000.0).clamp(0.001, 10.0);
                    self.sync_dark_for_current_exposure();
                    if self.looping {
                        let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                            active: true,
                            exposure_s: self.exposure_s,
                        });
                    }
                }
                NinaCmd::SetGuideOutputEnabled(en) => {
                    self.controller.params.enabled = en;
                }
                NinaCmd::FlipCalibration => {
                    self.calib_matrix.cal_pier_side =
                        if self.calib_matrix.cal_pier_side == 0 { 1 } else { 0 };
                    self.nina_bridge.broadcast_calibration_flipped();
                    self.status_line = t(
                        "PHD2 API: Calibration flipped for Meridian Flip",
                        "PHD2-API: Kalibrierung für Meridian-Flip gespiegelt",
                    )
                    .into();
                }
                NinaCmd::ClearCalibration => {
                    self.calib_matrix = CalibMatrix::default();
                    self.status_line = t(
                        "PHD2 API: Calibration cleared",
                        "PHD2-API: Kalibrierung zurückgesetzt",
                    )
                    .into();
                }
                NinaCmd::SetLockPosition { x, y, exact } => {
                    // Bezug ist der Stern, der (x, y) am nächsten liegt. exact = false (PHD2):
                    // auf diesen Stern dort locken, wo er gerade steht.
                    let nearest = self
                        .orchestrator
                        .slots
                        .iter()
                        .filter(|s| !s.banned)
                        .min_by(|a, b| {
                            let da = (a.pred_x as f64 - x).hypot(a.pred_y as f64 - y);
                            let db = (b.pred_x as f64 - x).hypot(b.pred_y as f64 - y);
                            da.total_cmp(&db)
                        });
                    if let Some(slot) = nearest {
                        let (tx, ty) = if exact {
                            (x as f32, y as f32)
                        } else {
                            (slot.pred_x, slot.pred_y)
                        };
                        let (dx, dy) = (tx - slot.anchor_x, ty - slot.anchor_y);
                        self.orchestrator.apply_dither(dx, dy);
                    }
                }
                NinaCmd::SetLockShiftEnabled(en) => {
                    self.api_lock_shift.enabled = en;
                }
                NinaCmd::SetLockShiftParams {
                    rate_x,
                    rate_y,
                    units,
                    axes,
                } => {
                    let pixels = units.to_ascii_lowercase().contains("pixel");
                    let sensor_axes = axes.to_ascii_lowercase().replace(' ', "") == "x/y";
                    self.api_lock_shift.rate_x = rate_x;
                    self.api_lock_shift.rate_y = rate_y;
                    self.api_lock_shift.pixels = pixels;
                    self.api_lock_shift.sensor_axes = sensor_axes;
                    self.status_line = format!(
                        "PHD2 API Lock-Shift: ({rate_x:+.2}, {rate_y:+.2}) {} {}",
                        if pixels { "px/h" } else { "\"/h" },
                        if sensor_axes { "X/Y" } else { "RA/Dec" }
                    );
                }
                NinaCmd::SetDecGuideMode(mode) => {
                    let m = mode.to_ascii_lowercase();
                    if m == "off" {
                        self.controller.params.aggression_dec = 0.0;
                    } else if self.controller.params.aggression_dec <= 0.01 {
                        self.controller.params.aggression_dec = 0.70;
                    }
                }
                NinaCmd::GuidePulse {
                    direction,
                    duration_ms,
                } => {
                    let dir = match direction.to_ascii_uppercase().as_str() {
                        "N" | "NORTH" => Some((false, 0u8)),
                        "S" | "SOUTH" => Some((false, 1u8)),
                        "E" | "EAST" => Some((true, 2u8)),
                        "W" | "WEST" => Some((true, 3u8)),
                        _ => None,
                    };
                    if let Some((is_ra, code)) = dir {
                        if self.mount_protocol == MountProtocol::OnCameraSt4 {
                            let _ = self.cam_worker.tx.send(CameraCmd::PulseGuide {
                                ra_dir: if is_ra { Some(code) } else { None },
                                ra_ms: if is_ra { duration_ms } else { 0 },
                                dec_dir: if !is_ra { Some(code) } else { None },
                                dec_ms: if !is_ra { duration_ms } else { 0 },
                            });
                        } else if self.mount_state.connected {
                            let _ = self.mount_worker.tx.send(MountCmd::PulseGuide {
                                ra_dir: if is_ra { Some(code) } else { None },
                                ra_ms: if is_ra { duration_ms } else { 0 },
                                dec_dir: if !is_ra { Some(code) } else { None },
                                dec_ms: if !is_ra { duration_ms } else { 0 },
                            });
                        }
                    }
                }
                NinaCmd::SetAlgoParam { axis, name, value } => {
                    if name.eq_ignore_ascii_case("aggressiveness") {
                        let frac = if value > 1.0 { value / 100.0 } else { value }.clamp(0.0, 1.0);
                        if axis == "dec" {
                            self.controller.params.aggression_dec = frac;
                        } else {
                            self.controller.params.aggression_ra = frac;
                        }
                    } else if name.eq_ignore_ascii_case("minmove") {
                        self.controller.params.min_move_arcsec =
                            (value * self.plate_scale()).clamp(0.02, 2.0);
                    }
                }
                NinaCmd::SaveImage => {
                    self.status_line = t(
                        "PHD2 API: save_image requested (logs/argus_saved.fits)",
                        "PHD2-API: save_image angefordert (logs/argus_saved.fits)",
                    )
                    .into();
                }
                NinaCmd::SetProfile(rpc_id) => self.switch_profile_by_rpc_id(ctx, rpc_id),
                NinaCmd::Shutdown => {
                    self.orchestrator.stop();
                    self.looping = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        let size = self
            .cam_info
            .as_ref()
            .map(|c| (c.width, c.height))
            .unwrap_or((1440, 1080));
        self.nina_bridge.sync_state(
            self.cam_info.is_some(),
            self.looping,
            self.orchestrator.active,
            self.paused,
            self.plate_scale(),
            size,
            self.exposure_s,
        );
        let cam_name = self
            .cam_info
            .as_ref()
            .map(|c| c.name.as_str())
            .unwrap_or("Argus Guide Camera");
        let mount_name = if self.mount_state.connected {
            self.mount_state.name.as_str()
        } else {
            "Argus PulseGuide"
        };
        let lock_pos = self
            .orchestrator
            .slots
            .first()
            .map(|s| (s.anchor_x as f64, s.anchor_y as f64));
        let pier = match self.mount_state.side_of_pier {
            1 => "West",
            _ => "East",
        };
        self.nina_bridge.sync_extended(
            self.calib_matrix.valid || self.orchestrator.active,
            self.settling.is_some(),
            self.controller.params.enabled,
            self.cam_info.as_ref().map(|c| c.bin_x).unwrap_or(1),
            cam_name,
            mount_name,
            self.cam_info.as_ref().and_then(|c| c.sensor_temp_c),
            lock_pos,
            self.controller.params.aggression_ra,
            self.controller.params.aggression_dec,
            self.controller.params.min_move_arcsec / self.plate_scale().max(0.05),
            pier,
        );
    }
}
