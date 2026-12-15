//! Ergebnisse der Hardware-Auto-Discovery übernehmen.

use crate::hardware::DiscoveryEvent;
use crate::ui::ArgusApp;
use crate::ui::i18n::is_de;

impl ArgusApp {
    pub(in crate::ui) fn poll_discovery_events(&mut self) {
        while let Ok(ev) = self.discovery_worker.rx.try_recv() {
            match ev {
                DiscoveryEvent::Report(rep) => {
                    self.discovery_scanning = false;
                    if self.cfg.hardware.ascom_camera_prog_id.is_empty() {
                        if let Some(first) = rep.com_cameras.first() {
                            self.cfg.hardware.ascom_camera_prog_id = first.prog_id.clone();
                        }
                    }
                    if self.cfg.hardware.ascom_mount_prog_id.is_empty() {
                        if let Some(first) = rep.com_mounts.first() {
                            self.cfg.hardware.ascom_mount_prog_id = first.prog_id.clone();
                        }
                    }
                    if self.cfg.hardware.indi_camera_device.is_empty() {
                        if let Some(first) = rep.indi_cameras.first() {
                            self.cfg.hardware.indi_camera_device = first.name.clone();
                        }
                    }
                    if self.cfg.hardware.indi_mount_device.is_empty() {
                        if let Some(first) = rep.indi_mounts.first() {
                            self.cfg.hardware.indi_mount_device = first.name.clone();
                        }
                    }
                    self.discovery = rep;
                }
                DiscoveryEvent::IndiDevices {
                    cameras,
                    mounts,
                    note,
                } => {
                    self.discovery_scanning = false;
                    if self.cfg.hardware.indi_camera_device.is_empty() {
                        if let Some(first) = cameras.first() {
                            self.cfg.hardware.indi_camera_device = first.name.clone();
                        }
                    }
                    if self.cfg.hardware.indi_mount_device.is_empty() {
                        if let Some(first) = mounts.first() {
                            self.cfg.hardware.indi_mount_device = first.name.clone();
                        }
                    }
                    self.discovery.indi_cameras = cameras;
                    self.discovery.indi_mounts = mounts;
                    self.status_line = note;
                }
                DiscoveryEvent::AscomChosen {
                    device_type,
                    prog_id,
                } => {
                    if device_type.eq_ignore_ascii_case("Camera") {
                        self.cfg.hardware.ascom_camera_prog_id = prog_id.clone();
                        self.status_line = if is_de() {
                            format!("ASCOM Kamera gewählt: {prog_id}")
                        } else {
                            format!("ASCOM camera selected: {prog_id}")
                        };
                    } else {
                        self.cfg.hardware.ascom_mount_prog_id = prog_id.clone();
                        self.status_line = if is_de() {
                            format!("ASCOM Montierung gewählt: {prog_id}")
                        } else {
                            format!("ASCOM mount selected: {prog_id}")
                        };
                    }
                    self.save_config();
                }
                DiscoveryEvent::Message(msg) => {
                    self.discovery_scanning = false;
                    self.status_line = msg;
                }
            }
        }
    }
}
