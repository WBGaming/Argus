//! Hardware-Hilfen: Rotator/Kalibriermatrix, Reconnect, Watchdogs, Discovery-Scan, Star-Lost-Diagnose.

use crate::hardware::{
    CameraConnectTarget, CameraFrame, CameraProtocol, DiscoveryCmd, MountConnectTarget,
    MountProtocol,
};
use crate::hardware::alpaca::CameraCmd;
use crate::hardware::rotator::RotatorProtocol;
use crate::hardware::telescope::MountCmd;
use crate::ui::ArgusApp;
use crate::ui::helpers::{append_session_log, write_u16_fits};
use crate::ui::i18n::is_de;
use crate::ui::wizard::CalibMatrix;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

impl ArgusApp {
    /// Setzt den Kamera-Gain (Hardware-Menü und Seitenleisten-Regler): in den unterstützten Bereich
    /// begrenzen, Konfiguration und `cam_info` nachführen (der Trainingsdatensatz liest den Gain dort)
    /// und an die Kamera senden.
    pub(in crate::ui) fn apply_camera_gain(&mut self, gain: i32) {
        let gain = match self.cam_info.as_ref().map(|i| (i.gain_min, i.gain_max)) {
            Some((Some(lo), Some(hi))) => gain.clamp(lo, hi),
            _ => gain.max(0),
        };
        self.gain_input = gain;
        self.cfg.hardware.camera_gain = Some(gain);
        if let Some(info) = self.cam_info.as_mut() {
            info.gain = Some(gain);
            let _ = self.cam_worker.tx.send(CameraCmd::SetGain(gain));
        }
        self.gain_sent_at = Some(Instant::now());
    }

    pub(in crate::ui) fn current_rotator_deg(&self) -> f64 {
        match self.rotator_protocol {
            RotatorProtocol::Manual => self.cfg.hardware.manual_rotator_deg.rem_euclid(360.0),
            RotatorProtocol::Alpaca | RotatorProtocol::AscomCom if self.rotator_state.connected => {
                self.rotator_state.position_deg
            }
            _ => self.calib_matrix.cal_rotator_deg,
        }
    }

    /// Effektive Kalibrierungsmatrix: Bei aktivem OAG-Modus und verbundenem/manuellem Rotator
    /// werden `east_unit` und `north_unit` live um `Δθ = ±(cur_rotator - cal_rotator)` mitgedreht.
    /// Bei klassischem Leitfernrohr (OAG-Modus aus) bleibt die Matrix unverändert.
    pub(in crate::ui) fn active_calib_matrix(&self) -> CalibMatrix {
        if !self.cfg.hardware.oag_rotator_mode {
            return self.calib_matrix;
        }
        let has_angle = self.rotator_protocol == RotatorProtocol::Manual
            || (matches!(
                self.rotator_protocol,
                RotatorProtocol::Alpaca | RotatorProtocol::AscomCom
            ) && self.rotator_state.connected);
        if has_angle {
            self.calib_matrix.rotated_for_oag(
                self.current_rotator_deg(),
                self.cfg.hardware.rotator_reverse,
            )
        } else {
            self.calib_matrix
        }
    }

    pub(in crate::ui) fn reconnect_camera(&mut self) {
        self.last_error = None;
        self.cam_watchdog_tripped = false;
        self.last_cam_frame_at = Some(Instant::now());
        self.save_config();
        let target = match self.camera_protocol {
            CameraProtocol::Alpaca => CameraConnectTarget::Alpaca {
                url: self.cfg.hardware.alpaca_url.clone(),
                device: self.cfg.hardware.camera_device_number,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::AscomCom => CameraConnectTarget::AscomCom {
                prog_id: self.cfg.hardware.ascom_camera_prog_id.clone(),
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::Indi => CameraConnectTarget::Indi {
                host: self.cfg.hardware.indi_host.clone(),
                port: self.cfg.hardware.indi_port,
                device: self.cfg.hardware.indi_camera_device.clone(),
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::ZwoNative => CameraConnectTarget::ZwoNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::QhyNative => CameraConnectTarget::QhyNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::PlayerOneNative => CameraConnectTarget::PlayerOneNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::ToupTekNative => CameraConnectTarget::ToupTekNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::SvbonyNative => CameraConnectTarget::SvbonyNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::StarlightNative => CameraConnectTarget::StarlightNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
            },
            CameraProtocol::MoravianNative => CameraConnectTarget::MoravianNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
        };
        let msg = if is_de() {
            format!("Verbinde Kamera neu ({})...", self.camera_protocol.label())
        } else {
            format!("Reconnecting camera ({})...", self.camera_protocol.label())
        };
        append_session_log("INFO", &msg);
        self.status_line = msg;
        let _ = self.cam_worker.tx.send(CameraCmd::Connect(target));
    }

    pub(in crate::ui) fn reconnect_mount(&mut self) {
        if self.mount_protocol == MountProtocol::OnCameraSt4 {
            return;
        }
        self.last_error = None;
        self.mount_watchdog_tripped = false;
        self.last_mount_hb_at = Some(Instant::now());
        self.save_config();
        let target = match self.mount_protocol {
            MountProtocol::Alpaca => MountConnectTarget::Alpaca {
                url: self.mount_url.clone(),
                device: self.mount_device,
            },
            MountProtocol::AscomCom => MountConnectTarget::AscomCom {
                prog_id: self.cfg.hardware.ascom_mount_prog_id.clone(),
            },
            MountProtocol::Indi => MountConnectTarget::Indi {
                host: self.cfg.hardware.indi_host.clone(),
                port: self.cfg.hardware.indi_port,
                device: self.cfg.hardware.indi_mount_device.clone(),
            },
            MountProtocol::OnCameraSt4 => unreachable!(),
        };
        let msg = if is_de() {
            format!("Verbinde Montierung neu ({})...", self.mount_protocol.label())
        } else {
            format!("Reconnecting mount ({})...", self.mount_protocol.label())
        };
        append_session_log("INFO", &msg);
        self.status_line = msg;
        let _ = self.mount_worker.tx.send(MountCmd::Connect(target));
    }

    /// Überwacht Kamera-Frames & Montierungs-Telemetrie auf USB-/Treiber-Hänger.
    pub(in crate::ui) fn check_hardware_watchdogs(&mut self) {
        let now = Instant::now();
        // 1) Kamera-Watchdog: wenn Loop aktiv ist, aber > max(3*Exp + 10s, 12s) kein Frame eintrifft
        if self.looping && self.cam_info.is_some() && self.cam_reconnect.is_none() {
            let timeout_s = (self.exposure_s * 3.0 + 10.0).max(12.0);
            if let Some(last_t) = self.last_cam_frame_at {
                let stale_s = now.duration_since(last_t).as_secs_f64();
                if stale_s >= timeout_s && !self.cam_watchdog_tripped {
                    self.cam_watchdog_tripped = true;
                    let msg = if is_de() {
                        format!("Kamera-Watchdog: Seit {:.0} s kein Bild (USB/Treiber hängt?) — Neuverbindung empfohlen", stale_s)
                    } else {
                        format!("Camera Watchdog: No frame for {:.0} s (USB/driver hung?) — reconnect recommended", stale_s)
                    };
                    append_session_log("WATCHDOG_CAM", &msg);
                    let reason = if is_de() {
                        format!("seit {stale_s:.0} s kein Bild")
                    } else {
                        format!("no frame for {stale_s:.0} s")
                    };
                    if !self.start_camera_reconnect(reason) {
                        self.last_error = Some(msg.clone());
                        self.status_line = format!("⚠ {msg}");
                    }
                }
            }
        }

        // 2) Montierungs-Watchdog: wenn verbunden (nicht ST-4), aber > 15 s keine Telemetrie mehr
        if self.mount_state.connected
            && self.mount_protocol != MountProtocol::OnCameraSt4
            && self.mount_reconnect.is_none()
        {
            if let Some(last_hb) = self.last_mount_hb_at {
                let stale_s = now.duration_since(last_hb).as_secs_f64();
                if stale_s >= 15.0 && !self.mount_watchdog_tripped {
                    self.mount_watchdog_tripped = true;
                    let msg = if is_de() {
                        format!("Montierungs-Watchdog: Seit {:.0} s keine Telemetrie — Verbindung prüfen", stale_s)
                    } else {
                        format!("Mount Watchdog: No telemetry for {:.0} s — check connection", stale_s)
                    };
                    append_session_log("WATCHDOG_MOUNT", &msg);
                    let reason = if is_de() {
                        format!("seit {stale_s:.0} s keine Telemetrie")
                    } else {
                        format!("no telemetry for {stale_s:.0} s")
                    };
                    if !self.start_mount_reconnect(reason) {
                        self.last_error = Some(msg.clone());
                        self.status_line = format!("⚠ {msg}");
                    }
                }
            }
        }
    }

    pub(in crate::ui) fn trigger_hardware_scan(&mut self) {
        self.discovery_scanning = true;
        let _ = self.discovery_worker.tx.send(DiscoveryCmd::ScanAll {
            alpaca_hint_urls: vec![self.cfg.hardware.alpaca_url.clone(), self.mount_url.clone()],
            indi_host: self.cfg.hardware.indi_host.clone(),
            indi_port: self.cfg.hardware.indi_port,
        });
    }

    /// Speichert genau 1× pro Star-Lost-Fehlerfall einen 16-Bit Diagnose-FITS + Telemetrie-Sidecar.
    pub(in crate::ui) fn save_starlost_diagnostic(&mut self, frame: &CameraFrame, cloud_s: f64, reason: &str) {
        if !self.cfg.guiding.diag_dump_on_star_lost_error || self.diag_dumped_for_current_loss {
            return;
        }
        self.diag_dumped_for_current_loss = true;
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let fits_path = std::path::PathBuf::from(format!("logs/diag_starlost_{secs}.fits"));
        let txt_path = std::path::PathBuf::from(format!("logs/diag_starlost_{secs}.txt"));
        if let Err(e) = write_u16_fits(&fits_path, frame) {
            append_session_log("ERROR", &format!("Diagnose-FITS Schreibfehler: {e}"));
            return;
        }
        let sidecar = format!(
            "Argus Star-Lost Diagnose\nGrund: {reason}\nFrame-ID: {}\nGröße: {}x{}\nBelichtung: {:.3} s\nWolken-Dauer: {:.1} s\nAktives Modell: {}\nRA: {:.3} h | Dec: {:+.2}° | Pier: {}\nPlate-Scale: {:.3}\"/px\n",
            frame.frame_id,
            frame.width,
            frame.height,
            frame.exposure_s,
            cloud_s,
            self.cfg.model.active_id,
            self.mount_state.ra_hours,
            self.mount_state.dec_deg,
            self.mount_state.side_of_pier,
            self.plate_scale(),
        );
        let _ = std::fs::write(&txt_path, sidecar);
        append_session_log(
            "DIAG_DUMP",
            &format!("Star-Lost Diagnose-FITS gespeichert: {}", fits_path.display()),
        );
    }
}
