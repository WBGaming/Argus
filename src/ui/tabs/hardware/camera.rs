//! Hardware-Tab, Gruppe "Guide-Kamera": Protokollwahl, Verbindung, Binning/Gain, Belichtung.

use crate::hardware::{CameraConnectTarget, CameraProtocol, DiscoveryCmd};
use crate::hardware::alpaca::CameraCmd;
use crate::ui::ArgusApp;
use crate::ui::helpers::choice_combo;
use crate::ui::i18n::{l10n, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_hw_camera(&mut self, ui: &mut egui::Ui) {
        ui.strong(t("📷 Guide Camera", "📷 Guide-Kamera"));
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(t("Protocol:", "Protokoll:"));
            ui.add_enabled_ui(self.cam_info.is_none(), |ui| {
                choice_combo(
                    ui,
                    "hw_camera_protocol",
                    &mut self.camera_protocol,
                    &[
                        CameraProtocol::ZwoNative,
                        CameraProtocol::QhyNative,
                        CameraProtocol::PlayerOneNative,
                        CameraProtocol::ToupTekNative,
                        CameraProtocol::SvbonyNative,
                        CameraProtocol::StarlightNative,
                        CameraProtocol::MoravianNative,
                        CameraProtocol::Alpaca,
                        CameraProtocol::AscomCom,
                        CameraProtocol::Indi,
                    ],
                    |p| p.label().to_string(),
                );
            });
        });
        ui.add_space(4.0);

        match self.camera_protocol {
            CameraProtocol::Alpaca => {
                if !self.discovery.alpaca_cameras.is_empty() {
                    ui.horizontal(|ui| {
                        ui.label(t("Discovered Alpaca cameras:", "Gefundene Alpaca-Kameras:"));
                        egui::ComboBox::from_id_salt("alpaca_cam_combo")
                            .selected_text(format!(
                                "#{} @ {}",
                                self.cfg.hardware.camera_device_number,
                                self.cfg.hardware.alpaca_url
                            ))
                            .show_ui(ui, |ui| {
                                for d in &self.discovery.alpaca_cameras {
                                    let lbl = format!(
                                        "{} (#{} @ {})",
                                        d.name, d.device_number, d.url
                                    );
                                    let sel = self.cfg.hardware.alpaca_url == d.url
                                        && self.cfg.hardware.camera_device_number
                                            == d.device_number;
                                    if ui.selectable_label(sel, lbl).clicked() {
                                        self.cfg.hardware.alpaca_url = d.url.clone();
                                        self.cfg.hardware.camera_device_number =
                                            d.device_number;
                                    }
                                }
                            });
                    });
                }
                ui.horizontal(|ui| {
                    ui.label("Alpaca URL:");
                    ui.add_enabled(
                        self.cam_info.is_none(),
                        egui::TextEdit::singleline(&mut self.cfg.hardware.alpaca_url)
                            .desired_width(240.0),
                    );
                    ui.label(t("Device #:", "Gerät #:"));
                    ui.add_enabled(
                        self.cam_info.is_none(),
                        egui::DragValue::new(&mut self.cfg.hardware.camera_device_number)
                            .range(0..=15),
                    );
                });
            }
            CameraProtocol::AscomCom => {
                ui.horizontal(|ui| {
                    ui.label(t("ASCOM COM driver:", "ASCOM COM Treiber:"));
                    ui.add_enabled_ui(self.cam_info.is_none(), |ui| {
                        egui::ComboBox::from_id_salt("ascom_com_cam_combo")
                            .width(270.0)
                            .selected_text(
                                self.discovery
                                    .com_cameras
                                    .iter()
                                    .find(|d| {
                                        d.prog_id == self.cfg.hardware.ascom_camera_prog_id
                                    })
                                    .map(|d| d.description.as_str())
                                    .unwrap_or_else(|| {
                                        if self.cfg.hardware.ascom_camera_prog_id.is_empty()
                                        {
                                            t("— Select driver —", "— Treiber wählen —")
                                        } else {
                                            self.cfg.hardware.ascom_camera_prog_id.as_str()
                                        }
                                    }),
                            )
                            .show_ui(ui, |ui| {
                                for d in &self.discovery.com_cameras {
                                    let lbl = format!("{} ({})", d.description, d.prog_id);
                                    ui.selectable_value(
                                        &mut self.cfg.hardware.ascom_camera_prog_id,
                                        d.prog_id.clone(),
                                        lbl,
                                    );
                                }
                            });
                        if ui.button("⚙ ASCOM Chooser...").clicked() {
                            let _ = self.discovery_worker.tx.send(
                                DiscoveryCmd::OpenAscomChooser {
                                    device_type: "Camera".into(),
                                    current_prog_id: self
                                        .cfg
                                        .hardware
                                        .ascom_camera_prog_id
                                        .clone(),
                                },
                            );
                        }
                        if ui
                            .add_enabled(
                                !self.cfg.hardware.ascom_camera_prog_id.is_empty(),
                                egui::Button::new(t("🔧 Driver Setup", "🔧 Treiber-Setup")),
                            )
                            .clicked()
                        {
                            let _ = self.discovery_worker.tx.send(
                                DiscoveryCmd::OpenAscomSetup {
                                    prog_id: self
                                        .cfg
                                        .hardware
                                        .ascom_camera_prog_id
                                        .clone(),
                                },
                            );
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label("ProgID:");
                    ui.add_enabled(
                        self.cam_info.is_none(),
                        egui::TextEdit::singleline(
                            &mut self.cfg.hardware.ascom_camera_prog_id,
                        )
                        .hint_text(t("e.g. ASCOM.ASICamera2.Camera", "z. B. ASCOM.ASICamera2.Camera"))
                        .desired_width(270.0),
                    );
                });
            }
            CameraProtocol::Indi => {
                ui.horizontal(|ui| {
                    ui.label("INDI Host:");
                    ui.add_enabled(
                        self.cam_info.is_none(),
                        egui::TextEdit::singleline(&mut self.cfg.hardware.indi_host)
                            .desired_width(160.0),
                    );
                    ui.label("Port:");
                    ui.add_enabled(
                        self.cam_info.is_none(),
                        egui::DragValue::new(&mut self.cfg.hardware.indi_port)
                            .range(1..=65535),
                    );
                    if ui.button(t("🔍 Scan INDI", "🔍 INDI scannen")).clicked() {
                        self.discovery_scanning = true;
                        let _ = self.discovery_worker.tx.send(
                            DiscoveryCmd::ScanIndiOnly {
                                indi_host: self.cfg.hardware.indi_host.clone(),
                                indi_port: self.cfg.hardware.indi_port,
                            },
                        );
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(t("INDI Camera:", "INDI Kamera:"));
                    ui.add_enabled_ui(self.cam_info.is_none(), |ui| {
                        if !self.discovery.indi_cameras.is_empty() {
                            egui::ComboBox::from_id_salt("indi_cam_combo")
                                .width(210.0)
                                .selected_text(
                                    if self.cfg.hardware.indi_camera_device.is_empty() {
                                        t("— Select device —", "— Gerät wählen —")
                                    } else {
                                        self.cfg.hardware.indi_camera_device.as_str()
                                    },
                                )
                                .show_ui(ui, |ui| {
                                    for d in &self.discovery.indi_cameras {
                                        let lbl = if d.has_st4 {
                                            format!("{} (ST-4 ✔)", d.name)
                                        } else {
                                            d.name.clone()
                                        };
                                        ui.selectable_value(
                                            &mut self.cfg.hardware.indi_camera_device,
                                            d.name.clone(),
                                            lbl,
                                        );
                                    }
                                });
                        }
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.cfg.hardware.indi_camera_device,
                            )
                            .hint_text(t("e.g. ZWO CCD ASI120MM Mini", "z. B. ZWO CCD ASI120MM Mini"))
                            .desired_width(220.0),
                        );
                    });
                });
            }
            CameraProtocol::ZwoNative => {
                let sdk_txt = if self.discovery.zwo_sdk_status.is_empty() {
                    t("Scanning ZWO ASICamera2.dll...", "Scanne ZWO ASICamera2.dll...")
                } else {
                    self.discovery.zwo_sdk_status.as_str()
                };
                let sdk_ok = self.discovery.zwo_sdk_ok;
                ui.colored_label(
                    if sdk_ok {
                        egui::Color32::from_rgb(163, 190, 140)
                    } else {
                        egui::Color32::from_rgb(235, 203, 139)
                    },
                    format!("{} {sdk_txt}", if sdk_ok { "✔" } else { "ℹ" }),
                );
                ui.horizontal(|ui| {
                    ui.label(t("ZWO USB Camera:", "ZWO USB-Kamera:"));
                    ui.add_enabled_ui(self.cam_info.is_none(), |ui| {
                        if !self.discovery.zwo_cameras.is_empty() {
                            let sel_txt = self
                                .discovery
                                .zwo_cameras
                                .iter()
                                .find(|c| c.index == self.cfg.hardware.zwo_camera_index)
                                .map(|c| {
                                    format!(
                                        "#{} {} ({}×{}, {:.2}µm{})",
                                        c.index,
                                        c.name,
                                        c.width,
                                        c.height,
                                        c.pixel_size_um,
                                        if c.has_st4 { ", ST-4" } else { "" }
                                    )
                                })
                                .unwrap_or_else(|| {
                                    format!("{} #{}", t("Camera", "Kamera"), self.cfg.hardware.zwo_camera_index)
                                });
                            egui::ComboBox::from_id_salt("zwo_native_cam_combo")
                                .width(300.0)
                                .selected_text(sel_txt)
                                .show_ui(ui, |ui| {
                                    for c in &self.discovery.zwo_cameras {
                                        let lbl = format!(
                                            "#{} {} ({}×{}, {:.2}µm, {}{})",
                                            c.index,
                                            c.name,
                                            c.width,
                                            c.height,
                                            c.pixel_size_um,
                                            if c.is_usb3 { "USB3" } else { "USB2" },
                                            if c.has_st4 { ", ST-4 ✔" } else { "" }
                                        );
                                        ui.selectable_value(
                                            &mut self.cfg.hardware.zwo_camera_index,
                                            c.index,
                                            lbl,
                                        );
                                    }
                                });
                        } else {
                            ui.small(t("No ZWO USB camera detected (index):", "Keine ZWO USB-Kamera erkannt (Index):"));
                            ui.add(
                                egui::DragValue::new(&mut self.cfg.hardware.zwo_camera_index)
                                    .range(0..=7),
                            );
                        }
                    });
                });
            }
            CameraProtocol::QhyNative
            | CameraProtocol::PlayerOneNative
            | CameraProtocol::ToupTekNative
            | CameraProtocol::SvbonyNative
            | CameraProtocol::StarlightNative
            | CameraProtocol::MoravianNative => {
                let (vendor, dll_hint, sdk_status, cams, combo_id) =
                    match self.camera_protocol {
                        CameraProtocol::QhyNative => (
                            "QHYCCD",
                            "qhyccd.dll / libqhyccd.so",
                            self.discovery.qhy_sdk_status.as_str(),
                            &self.discovery.qhy_cameras,
                            "qhy_native_cam_combo",
                        ),
                        CameraProtocol::PlayerOneNative => (
                            "Player One",
                            "PlayerOneCamera.dll / libPlayerOneCamera.so",
                            self.discovery.poa_sdk_status.as_str(),
                            &self.discovery.poa_cameras,
                            "poa_native_cam_combo",
                        ),
                        CameraProtocol::ToupTekNative => (
                            "ToupTek / Omegon / Altair",
                            "toupcam.dll / libtoupcam.so",
                            self.discovery.touptek_sdk_status.as_str(),
                            &self.discovery.touptek_cameras,
                            "touptek_native_cam_combo",
                        ),
                        CameraProtocol::StarlightNative => (
                            "Starlight Xpress",
                            "USB",
                            self.discovery.sx_status.as_str(),
                            &self.discovery.sx_cameras,
                            "sx_native_cam_combo",
                        ),
                        CameraProtocol::MoravianNative => (
                            "Moravian",
                            "gXusb.dll",
                            self.discovery.moravian_sdk_status.as_str(),
                            &self.discovery.moravian_cameras,
                            "moravian_native_cam_combo",
                        ),
                        _ => (
                            "SVBONY",
                            "SVBCameraSDK.dll / libSVBCameraSDK.so",
                            self.discovery.svb_sdk_status.as_str(),
                            &self.discovery.svb_cameras,
                            "svb_native_cam_combo",
                        ),
                    };
                let sdk_ok = !sdk_status.is_empty() && !sdk_status.contains("not found");
                let show_txt = if sdk_status.is_empty() {
                    format!("Scanning {dll_hint}...")
                } else if sdk_ok {
                    sdk_status.to_string()
                } else {
                    l10n!(
                        "{dll_hint} not found — place next to argus.exe or in drivers/ (auto-detected from N.I.N.A./SharpCap)",
                        "{dll_hint} nicht gefunden — neben argus.exe oder in drivers/ ablegen (oder N.I.N.A./SharpCap nutzen)",
                        dll_hint = dll_hint,
                    )
                };
                ui.colored_label(
                    if sdk_ok {
                        egui::Color32::from_rgb(163, 190, 140)
                    } else {
                        egui::Color32::from_rgb(235, 203, 139)
                    },
                    format!("{} {show_txt}", if sdk_ok { "✔" } else { "ℹ" }),
                );
                if self.camera_protocol == CameraProtocol::StarlightNative && cams.is_empty() {
                    ui.small(if cfg!(windows) {
                        t(
                            "Argus talks to SX cameras directly over USB. On Windows this needs the WinUSB driver for the camera (e.g. installed with Zadig). With the regular SX driver, use the SX ASCOM driver instead.",
                            "Argus spricht SX-Kameras direkt über USB an. Unter Windows braucht die Kamera dafür den WinUSB-Treiber (z. B. mit Zadig installiert). Mit dem normalen SX-Treiber stattdessen den SX-ASCOM-Treiber verwenden.",
                        )
                    } else {
                        t(
                            "Argus talks to SX cameras directly over USB. On Linux your user needs write access to the camera (udev rule for vendor 1278).",
                            "Argus spricht SX-Kameras direkt über USB an. Unter Linux braucht dein Benutzer Schreibrechte auf die Kamera (udev-Regel für Hersteller 1278).",
                        )
                    });
                }
                if self.camera_protocol == CameraProtocol::MoravianNative && !cfg!(windows) {
                    ui.small(t(
                        "Moravian's library for Linux and macOS cannot be loaded at runtime. Use INDI (indi_gxccd) there.",
                        "Moravians Bibliothek für Linux und macOS lässt sich nicht zur Laufzeit laden. Dort INDI (indi_gxccd) verwenden.",
                    ));
                }
                ui.horizontal(|ui| {
                    ui.label(format!("{vendor} USB:"));
                    ui.add_enabled_ui(self.cam_info.is_none(), |ui| {
                        if !cams.is_empty() {
                            let sel_txt = cams
                                .iter()
                                .find(|c| c.index == self.cfg.hardware.zwo_camera_index)
                                .map(|c| {
                                    if c.width > 0 {
                                        format!(
                                            "#{} {} ({}×{}, {:.2}µm{})",
                                            c.index,
                                            c.name,
                                            c.width,
                                            c.height,
                                            c.pixel_size_um,
                                            if c.has_st4 { ", ST-4" } else { "" }
                                        )
                                    } else {
                                        format!("#{} {}", c.index, c.name)
                                    }
                                })
                                .unwrap_or_else(|| {
                                    format!(
                                        "{} #{}",
                                        t("Camera", "Kamera"),
                                        self.cfg.hardware.zwo_camera_index
                                    )
                                });
                            egui::ComboBox::from_id_salt(combo_id)
                                .width(300.0)
                                .selected_text(sel_txt)
                                .show_ui(ui, |ui| {
                                    for c in cams {
                                        let lbl = if c.width > 0 {
                                            format!(
                                                "#{} {} ({}×{}, {:.2}µm{})",
                                                c.index,
                                                c.name,
                                                c.width,
                                                c.height,
                                                c.pixel_size_um,
                                                if c.has_st4 { ", ST-4 ✔" } else { "" }
                                            )
                                        } else {
                                            format!("#{} {}", c.index, c.name)
                                        };
                                        ui.selectable_value(
                                            &mut self.cfg.hardware.zwo_camera_index,
                                            c.index,
                                            lbl,
                                        );
                                    }
                                });
                        } else {
                            ui.small(l10n!(
                                "No {vendor} USB camera detected (index):",
                                "Keine {vendor} USB-Kamera erkannt (Index):",
                                vendor = vendor,
                            ));
                            ui.add(
                                egui::DragValue::new(&mut self.cfg.hardware.zwo_camera_index)
                                    .range(0..=7),
                            );
                        }
                    });
                });
            }
        }

        // Binning & Gain (nur unterstützte Kamera-Binnings + explizite Gain-Bereichsprüfung!)
        let available_bins: Vec<u16> = if let Some(info) = &self.cam_info {
            if info.supported_bins.is_empty() {
                vec![1]
            } else {
                info.supported_bins.clone()
            }
        } else if self.camera_protocol == CameraProtocol::ZwoNative {
            self.discovery
                .zwo_cameras
                .iter()
                .find(|c| c.index == self.cfg.hardware.zwo_camera_index)
                .filter(|c| !c.supported_bins.is_empty())
                .map(|c| c.supported_bins.clone())
                .unwrap_or_else(|| vec![1, 2, 3, 4])
        } else if matches!(
            self.camera_protocol,
            CameraProtocol::QhyNative
                | CameraProtocol::PlayerOneNative
                | CameraProtocol::ToupTekNative
                | CameraProtocol::SvbonyNative
                | CameraProtocol::StarlightNative
                | CameraProtocol::MoravianNative
        ) {
            let list = match self.camera_protocol {
                CameraProtocol::QhyNative => &self.discovery.qhy_cameras,
                CameraProtocol::PlayerOneNative => &self.discovery.poa_cameras,
                CameraProtocol::ToupTekNative => &self.discovery.touptek_cameras,
                CameraProtocol::StarlightNative => &self.discovery.sx_cameras,
                CameraProtocol::MoravianNative => &self.discovery.moravian_cameras,
                _ => &self.discovery.svb_cameras,
            };
            list.iter()
                .find(|c| c.index == self.cfg.hardware.zwo_camera_index)
                .filter(|c| !c.supported_bins.is_empty())
                .map(|c| c.supported_bins.clone())
                .unwrap_or_else(|| vec![1, 2, 3, 4])
        } else {
            vec![1, 2, 3, 4]
        };
        if !available_bins.contains(&self.cfg.hardware.camera_binning) {
            self.cfg.hardware.camera_binning = available_bins[0];
        }

        let gain_limits: Option<(i32, i32)> = self
            .cam_info
            .as_ref()
            .and_then(|i| match (i.gain_min, i.gain_max) {
                (Some(lo), Some(hi)) => Some((lo, hi)),
                _ => None,
            });

        ui.horizontal(|ui| {
            ui.label(t("Binning:", "Binning:"));
            let prev_bin = self.cfg.hardware.camera_binning;
            for &b in &available_bins {
                ui.selectable_value(
                    &mut self.cfg.hardware.camera_binning,
                    b,
                    format!("{b}×{b}"),
                );
            }
            if self.cfg.hardware.camera_binning != prev_bin && self.cam_info.is_some() {
                self.cam_param_warning = None;
                let _ = self
                    .cam_worker
                    .tx
                    .send(CameraCmd::SetBinning(self.cfg.hardware.camera_binning));
            }
            ui.separator();
            let gain_label = match gain_limits {
                Some((lo, hi)) => format!("Gain ({lo}–{hi}):"),
                None => "Gain:".to_string(),
            };
            ui.label(gain_label);
            let resp = ui.add(
                egui::DragValue::new(&mut self.gain_input)
                    .range(0..=10000)
                    .speed(1.0),
            );
            let gain_out_of_range = gain_limits
                .map(|(lo, hi)| self.gain_input < lo || self.gain_input > hi)
                .unwrap_or(false);
            if resp.changed() {
                self.cfg.hardware.camera_gain = Some(self.gain_input);
                if !gain_out_of_range {
                    self.cam_param_warning = None;
                }
            }
            let apply_clicked = self.cam_info.is_some()
                && (ui.small_button(t("Apply", "Anwenden")).clicked()
                    || (resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))));
            if apply_clicked {
                if let Some((lo, hi)) = gain_limits {
                    if self.gain_input < lo || self.gain_input > hi {
                        let requested = self.gain_input;
                        let clamped = requested.clamp(lo, hi);
                        let cam_name = self
                            .cam_info
                            .as_ref()
                            .map(|i| i.name.as_str())
                            .unwrap_or("Camera");
                        self.cam_param_warning = Some(l10n!(
                            "Gain {requested} not supported by {cam_name} (only {lo}–{hi}) — clamped to {clamped}.",
                            "Gain {requested} nicht unterstützt von {cam_name} (nur {lo}–{hi}) — auf {clamped} begrenzt.",
                            requested = requested,
                            cam_name = cam_name,
                            lo = lo,
                            hi = hi,
                            clamped = clamped,
                        ));
                        self.gain_input = clamped;
                    } else {
                        self.cam_param_warning = None;
                    }
                }
                self.apply_camera_gain(self.gain_input);
            }
            if let Some((lo, hi)) = gain_limits {
                if gain_out_of_range {
                    ui.colored_label(
                        egui::Color32::from_rgb(235, 190, 90),
                        l10n!(
                            "⚠ Supported range: {lo}–{hi}",
                            "⚠ Unterstützt nur {lo}–{hi}",
                            lo = lo,
                            hi = hi,
                        ),
                    );
                }
            }
        });
        if let Some(warn) = &self.cam_param_warning {
            ui.colored_label(
                egui::Color32::from_rgb(235, 190, 90),
                format!("⚠ {warn}"),
            );
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if self.cam_info.is_none() {
                if ui
                    .add(
                        egui::Button::new(t("🔌 Connect Camera", "🔌 Kamera verbinden"))
                            .min_size(egui::vec2(160.0, 26.0)),
                    )
                    .clicked()
                {
                    self.last_error = None;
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
                    self.status_line = l10n!(
                        "Connecting camera ({})...",
                        "Verbinde Kamera ({})...",
                        self.camera_protocol.label(),
                    );
                    let _ = self.cam_worker.tx.send(CameraCmd::Connect(target));
                }
            } else if ui
                .add(
                    egui::Button::new(t("✖ Disconnect Camera", "✖ Kamera trennen"))
                        .min_size(egui::vec2(160.0, 26.0)),
                )
                .clicked()
            {
                let _ = self.cam_worker.tx.send(CameraCmd::Disconnect);
            }
            if let Some(info) = &self.cam_info {
                let temp_s = info
                    .sensor_temp_c
                    .map(|t| format!(" | {t:.1} °C"))
                    .unwrap_or_default();
                let st4_s = if info.can_pulse_guide {
                    " | ST-4 ✔"
                } else {
                    ""
                };
                ui.colored_label(
                    egui::Color32::from_rgb(163, 190, 140),
                    format!(
                        "✔ {} ({}×{}, Bin {}×{}, {:.2} µm{}{})",
                        info.name,
                        info.width,
                        info.height,
                        info.bin_x,
                        info.bin_y,
                        info.pixel_size_um,
                        temp_s,
                        st4_s
                    ),
                );
            }
        });
    }
}
