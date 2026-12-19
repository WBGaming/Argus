//! Hardware-Tab, Gruppe "Montierung" (PulseGuide & Teleskop-Telemetrie).

use crate::hardware::{DiscoveryCmd, MountConnectTarget, MountProtocol};
use crate::hardware::telescope::MountCmd;
use crate::ui::{ActiveTab, ArgusApp};
use crate::ui::helpers::choice_combo;
use crate::ui::i18n::t;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_hw_mount(&mut self, ui: &mut egui::Ui) {
        ui.strong(t(
            "🔭 Mount (PulseGuide & Telescope Telemetry)",
            "🔭 Montierung (PulseGuide & Teleskop-Telemetrie)",
        ));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(t("Protocol:", "Protokoll:"));
            ui.add_enabled_ui(!self.mount_state.connected, |ui| {
                choice_combo(
                    ui,
                    "hw_mount_protocol",
                    &mut self.mount_protocol,
                    &[
                        MountProtocol::Alpaca,
                        MountProtocol::AscomCom,
                        MountProtocol::Indi,
                        MountProtocol::OnCameraSt4,
                    ],
                    |p| p.label().to_string(),
                );
            });
        });
        ui.add_space(4.0);

        match self.mount_protocol {
            MountProtocol::Alpaca => {
                if !self.discovery.alpaca_mounts.is_empty() {
                    ui.horizontal(|ui| {
                        ui.label(t("Discovered Alpaca mounts:", "Gefundene Alpaca-Montierungen:"));
                        egui::ComboBox::from_id_salt("alpaca_mount_combo")
                            .selected_text(format!(
                                "#{} @ {}",
                                self.mount_device, self.mount_url
                            ))
                            .show_ui(ui, |ui| {
                                for d in &self.discovery.alpaca_mounts {
                                    let lbl = format!(
                                        "{} (#{} @ {})",
                                        d.name, d.device_number, d.url
                                    );
                                    let sel = self.mount_url == d.url
                                        && self.mount_device == d.device_number;
                                    if ui.selectable_label(sel, lbl).clicked() {
                                        self.mount_url = d.url.clone();
                                        self.mount_device = d.device_number;
                                    }
                                }
                            });
                    });
                }
                ui.horizontal(|ui| {
                    ui.label("Mount URL:");
                    ui.add_enabled(
                        !self.mount_state.connected,
                        egui::TextEdit::singleline(&mut self.mount_url)
                            .desired_width(240.0),
                    );
                    ui.label(t("Device #:", "Gerät #:"));
                    ui.add_enabled(
                        !self.mount_state.connected,
                        egui::DragValue::new(&mut self.mount_device).range(0..=15),
                    );
                });
            }
            MountProtocol::AscomCom => {
                ui.horizontal(|ui| {
                    ui.label(t("ASCOM COM mount:", "ASCOM COM Montierung:"));
                    ui.add_enabled_ui(!self.mount_state.connected, |ui| {
                        egui::ComboBox::from_id_salt("ascom_com_mount_combo")
                            .width(270.0)
                            .selected_text(
                                self.discovery
                                    .com_mounts
                                    .iter()
                                    .find(|d| {
                                        d.prog_id == self.cfg.hardware.ascom_mount_prog_id
                                    })
                                    .map(|d| d.description.as_str())
                                    .unwrap_or_else(|| {
                                        if self.cfg.hardware.ascom_mount_prog_id.is_empty()
                                        {
                                            t("— Select driver —", "— Treiber wählen —")
                                        } else {
                                            self.cfg.hardware.ascom_mount_prog_id.as_str()
                                        }
                                    }),
                            )
                            .show_ui(ui, |ui| {
                                for d in &self.discovery.com_mounts {
                                    let lbl = format!("{} ({})", d.description, d.prog_id);
                                    ui.selectable_value(
                                        &mut self.cfg.hardware.ascom_mount_prog_id,
                                        d.prog_id.clone(),
                                        lbl,
                                    );
                                }
                            });
                        if ui.button("⚙ ASCOM Chooser...").clicked() {
                            let _ = self.discovery_worker.tx.send(
                                DiscoveryCmd::OpenAscomChooser {
                                    device_type: "Telescope".into(),
                                    current_prog_id: self
                                        .cfg
                                        .hardware
                                        .ascom_mount_prog_id
                                        .clone(),
                                },
                            );
                        }
                        if ui
                            .add_enabled(
                                !self.cfg.hardware.ascom_mount_prog_id.is_empty(),
                                egui::Button::new(t("🔧 Driver Setup", "🔧 Treiber-Setup")),
                            )
                            .clicked()
                        {
                            let _ = self.discovery_worker.tx.send(
                                DiscoveryCmd::OpenAscomSetup {
                                    prog_id: self
                                        .cfg
                                        .hardware
                                        .ascom_mount_prog_id
                                        .clone(),
                                },
                            );
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.label("ProgID:");
                    ui.add_enabled(
                        !self.mount_state.connected,
                        egui::TextEdit::singleline(
                            &mut self.cfg.hardware.ascom_mount_prog_id,
                        )
                        .hint_text(t(
                            "e.g. EQMOD.Telescope or ASCOM.GS.Sky.Telescope",
                            "z. B. EQMOD.Telescope oder ASCOM.GS.Sky.Telescope",
                        ))
                        .desired_width(270.0),
                    );
                });
            }
            MountProtocol::Indi => {
                ui.horizontal(|ui| {
                    ui.label("INDI Host:");
                    ui.add_enabled(
                        !self.mount_state.connected,
                        egui::TextEdit::singleline(&mut self.cfg.hardware.indi_host)
                            .desired_width(160.0),
                    );
                    ui.label("Port:");
                    ui.add_enabled(
                        !self.mount_state.connected,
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
                    ui.label(t("INDI Mount:", "INDI Montierung:"));
                    ui.add_enabled_ui(!self.mount_state.connected, |ui| {
                        if !self.discovery.indi_mounts.is_empty() {
                            egui::ComboBox::from_id_salt("indi_mount_combo")
                                .width(210.0)
                                .selected_text(
                                    if self.cfg.hardware.indi_mount_device.is_empty() {
                                        t("— Select device —", "— Gerät wählen —")
                                    } else {
                                        self.cfg.hardware.indi_mount_device.as_str()
                                    },
                                )
                                .show_ui(ui, |ui| {
                                    for d in &self.discovery.indi_mounts {
                                        ui.selectable_value(
                                            &mut self.cfg.hardware.indi_mount_device,
                                            d.name.clone(),
                                            &d.name,
                                        );
                                    }
                                });
                        }
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.cfg.hardware.indi_mount_device,
                            )
                            .hint_text(t("e.g. EQMod Mount or ZWO AM5", "z. B. EQMod Mount oder ZWO AM5"))
                            .desired_width(220.0),
                        );
                    });
                });
            }
            MountProtocol::OnCameraSt4 => {
                let st4_ok = self
                    .cam_info
                    .as_ref()
                    .map(|i| i.can_pulse_guide)
                    .unwrap_or(false);
                ui.colored_label(
                    if st4_ok {
                        egui::Color32::from_rgb(163, 190, 140)
                    } else {
                        egui::Color32::from_rgb(235, 203, 139)
                    },
                    if st4_ok {
                        t(
                            "✔ On-Camera ST-4 ready — all PulseGuide commands go through the guide camera ST-4 port.",
                            "✔ On-Camera ST-4 bereit — alle PulseGuide-Befehle gehen über den ST-4-Port der Guide-Kamera.",
                        )
                    } else {
                        t(
                            "ℹ Connect a guide camera with an ST-4 port first (CanPulseGuide / TELESCOPE_TIMED_GUIDE). Auto-flip & cos(Dec) are inactive without telescope telemetry.",
                            "ℹ Verbinde zuerst eine Guide-Kamera mit ST-4-Port (CanPulseGuide / TELESCOPE_TIMED_GUIDE). Ohne Teleskop-Telemetrie sind Auto-Flip & cos(Dec) inaktiv.",
                        )
                    },
                );
            }
        }

        if self.mount_protocol != MountProtocol::OnCameraSt4 {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if !self.mount_state.connected {
                    if ui
                        .add(
                            egui::Button::new(t("🔭 Connect Mount", "🔭 Montierung verbinden"))
                                .min_size(egui::vec2(180.0, 26.0)),
                        )
                        .clicked()
                    {
                        self.last_error = None;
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
                        let _ = self.mount_worker.tx.send(MountCmd::Connect(target));
                    }
                } else if ui
                    .add(
                        egui::Button::new(t("✖ Disconnect Mount", "✖ Montierung trennen"))
                            .min_size(egui::vec2(180.0, 26.0)),
                    )
                    .clicked()
                {
                    let _ = self.mount_worker.tx.send(MountCmd::Disconnect);
                }
                if self.mount_state.connected {
                    let gr_s = self
                        .mount_state
                        .guide_rate_ra_as_s
                        .map(|g| format!(" | Rate {g:.1}\"/s"))
                        .unwrap_or_default();
                    ui.colored_label(
                        egui::Color32::from_rgb(163, 190, 140),
                        format!(
                            "✔ {} | RA {:.2}h | Dec {:+.1}° | Pier {}{}",
                            self.mount_state.name,
                            self.mount_state.ra_hours,
                            self.mount_state.dec_deg,
                            if self.mount_state.side_of_pier == 0 {
                                t("East", "Ost")
                            } else {
                                "West"
                            },
                            gr_s
                        ),
                    );
                }
            });
        }

        if self.mount_state.connected {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .button(t(
                        "🎯 Slew to Calibration Position",
                        "🎯 Zur Kalibrier-Position schwenken",
                    ))
                    .clicked()
                {
                    self.slew_to_calibration_position();
                    self.active_tab = ActiveTab::LiveViewport;
                }
                if ui.button(t("🔄 Test Meridian Flip", "🔄 Meridian-Flip testen")).clicked() {
                    let _ = self.mount_worker.tx.send(MountCmd::TriggerMeridianFlip);
                    self.active_tab = ActiveTab::LiveViewport;
                }
                if ui.button(t("⏹ Abort Slew", "⏹ Schwenk abbrechen")).clicked() {
                    let _ = self.mount_worker.tx.send(MountCmd::AbortSlew);
                }
            });
            let mut trk = self.mount_state.tracking;
            if ui
                .checkbox(&mut trk, t("Sidereal tracking enabled", "Siderische Nachführung aktiv"))
                .changed()
            {
                let _ = self.mount_worker.tx.send(MountCmd::SetTracking(trk));
            }
            ui.checkbox(
                &mut self.auto_pier_flip,
                t(
                    "Automatic 180° inversion after meridian flip (SideOfPier)",
                    "Automatische 180°-Inversion nach Meridian-Umschlag (SideOfPier)",
                ),
            );
        }
    }
}
