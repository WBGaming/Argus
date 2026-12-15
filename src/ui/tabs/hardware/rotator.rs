//! Hardware-Tab, Gruppe "Rotator & OAG-Kalibrier-Sync".

use crate::hardware::rotator::{RotatorCmd, RotatorConnectTarget, RotatorProtocol};
use crate::ui::ArgusApp;
use crate::ui::i18n::t;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_hw_rotator(&mut self, ui: &mut egui::Ui) {
        ui.strong(t(
            "🔄 Rotator & OAG Calibration Sync",
            "🔄 Rotator & OAG-Kalibrierungs-Sync",
        ));
        ui.checkbox(
            &mut self.cfg.hardware.oag_rotator_mode,
            t(
                "OAG Mode: Guide camera rotates with focuser/rotator (auto-rotate guiding calibration)",
                "OAG-Modus: Guide-Kamera dreht am Rotator mit (Guiding-Kalibrierung live mitdrehen)",
            ),
        )
        .on_hover_text(t(
            "Enable ONLY for Off-Axis Guiders mounted behind a rotator. Leave OFF for parallel guide scopes!",
            "NUR aktivieren bei Off-Axis-Guider hinter einem Rotator. Bei parallelem Leitfernrohr AUS lassen!",
        ));

        if self.cfg.hardware.oag_rotator_mode {
            ui.horizontal_wrapped(|ui| {
                ui.label(t("Rotator:", "Rotator:"));
                ui.add_enabled_ui(!self.rotator_state.connected, |ui| {
                    for p in [
                        RotatorProtocol::None,
                        RotatorProtocol::Alpaca,
                        RotatorProtocol::AscomCom,
                        RotatorProtocol::Manual,
                    ] {
                        ui.selectable_value(&mut self.rotator_protocol, p, p.label());
                    }
                });
            });

            match self.rotator_protocol {
                RotatorProtocol::None => {}
                RotatorProtocol::Alpaca => {
                    ui.horizontal(|ui| {
                        ui.label("URL:");
                        ui.add_enabled(
                            !self.rotator_state.connected,
                            egui::TextEdit::singleline(
                                &mut self.cfg.hardware.rotator_alpaca_url,
                            )
                            .desired_width(210.0),
                        );
                        ui.label(t("Dev #:", "Gerät #:"));
                        ui.add_enabled(
                            !self.rotator_state.connected,
                            egui::DragValue::new(
                                &mut self.cfg.hardware.rotator_device_number,
                            )
                            .range(0..=15),
                        );
                    });
                }
                RotatorProtocol::AscomCom => {
                    ui.horizontal(|ui| {
                        ui.label("ProgID:");
                        ui.add_enabled(
                            !self.rotator_state.connected,
                            egui::TextEdit::singleline(
                                &mut self.cfg.hardware.ascom_rotator_prog_id,
                            )
                            .hint_text("ASCOM.Simulator.Rotator")
                            .desired_width(220.0),
                        );
                        if !self.discovery.com_rotators.is_empty()
                            && !self.rotator_state.connected
                        {
                            egui::ComboBox::from_id_salt("ascom_rot_combo")
                                .selected_text(t("Detected...", "Erkannt..."))
                                .show_ui(ui, |ui| {
                                    for d in &self.discovery.com_rotators {
                                        ui.selectable_value(
                                            &mut self.cfg.hardware.ascom_rotator_prog_id,
                                            d.prog_id.clone(),
                                            format!("{} ({})", d.description, d.prog_id),
                                        );
                                    }
                                });
                        }
                    });
                }
                RotatorProtocol::Manual => {
                    ui.horizontal(|ui| {
                        ui.label(t("Manual rotator angle (°):", "Manueller Rotator-Winkel (°):"));
                        ui.add(
                            egui::DragValue::new(&mut self.cfg.hardware.manual_rotator_deg)
                                .range(0.0..=359.9)
                                .speed(0.5)
                                .fixed_decimals(1),
                        );
                    });
                }
            }

            if matches!(
                self.rotator_protocol,
                RotatorProtocol::Alpaca | RotatorProtocol::AscomCom
            ) {
                ui.horizontal(|ui| {
                    if !self.rotator_state.connected {
                        if ui
                            .button(t("🔌 Connect Rotator", "🔌 Rotator verbinden"))
                            .clicked()
                        {
                            self.save_config();
                            let target = match self.rotator_protocol {
                                RotatorProtocol::Alpaca => RotatorConnectTarget::Alpaca {
                                    url: self.cfg.hardware.rotator_alpaca_url.clone(),
                                    device: self.cfg.hardware.rotator_device_number,
                                },
                                RotatorProtocol::AscomCom => {
                                    RotatorConnectTarget::AscomCom {
                                        prog_id: self
                                            .cfg
                                            .hardware
                                            .ascom_rotator_prog_id
                                            .clone(),
                                    }
                                }
                                _ => unreachable!(),
                            };
                            let _ = self.rotator_worker.tx.send(RotatorCmd::Connect(target));
                        }
                    } else if ui
                        .button(t("✖ Disconnect Rotator", "✖ Rotator trennen"))
                        .clicked()
                    {
                        let _ = self.rotator_worker.tx.send(RotatorCmd::Disconnect);
                    }
                    if self.rotator_state.connected {
                        let delta = (self.rotator_state.position_deg
                            - self.calib_matrix.cal_rotator_deg)
                            .rem_euclid(360.0);
                        let signed_delta = if delta > 180.0 { delta - 360.0 } else { delta };
                        ui.colored_label(
                            egui::Color32::from_rgb(163, 190, 140),
                            format!(
                                "✔ {} | {:.1}° (Δ {:+.1}° vs. Cal){}",
                                self.rotator_state.name,
                                self.rotator_state.position_deg,
                                signed_delta,
                                if self.rotator_state.is_moving {
                                    t(" [ROTATING]", " [DREHT]")
                                } else {
                                    ""
                                }
                            ),
                        );
                    }
                });
            }

            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut self.cfg.hardware.rotator_reverse,
                    t(
                        "Reverse rotation sign (mirror/OAG parity)",
                        "Drehrichtung umkehren (Spiegel-/OAG-Parität)",
                    ),
                );
                if ui
                    .small_button(t("Set current angle as Cal-0°", "Aktuellen Winkel als Cal-Referenz"))
                    .clicked()
                {
                    self.calib_matrix.cal_rotator_deg = self.current_rotator_deg();
                }
            });
        }
    }
}
