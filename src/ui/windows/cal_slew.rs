//! Rückfrage vor dem Schwenk zur Kalibrier-Position.

use crate::control::cal_position::CalPosQuality;
use crate::ui::ArgusApp;
use crate::ui::i18n::{l10n, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_cal_slew_dialog(&mut self, ctx: &egui::Context) {
        if !self.cal_slew_confirm_open {
            return;
        }
        // Zustand kann sich ändern, während der Dialog offen ist
        if self.cal_slew_blocker().is_some() || self.wizard.is_running() || !self.looping {
            self.cal_slew_confirm_open = false;
            return;
        }
        let Some((ha, dec, q)) = self.cal_position_status() else {
            self.cal_slew_confirm_open = false;
            return;
        };
        let (ra_t, dec_t) = self.calibration_target();
        let ha_t_min = self.calibration_target_ha_h() * 60.0;
        let flips = self.calibration_slew_flips();
        let back = self.cfg.guiding.cal_return_after;

        egui::Window::new(t("Slew to the calibration position?", "Zur Kalibrier-Position schwenken?"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let quality = match q {
                    CalPosQuality::Fair => t("only usable", "nur brauchbar"),
                    _ => t("poor", "ungünstig"),
                };
                let after = if back {
                    t(" and then slews back to the start position", " und fährt danach zur Ausgangsposition zurück")
                } else {
                    t(" and stays there", " und bleibt dort")
                };
                ui.label(l10n!(
                    "The current position is {quality} for calibration (hour angle {:+.0} min, Dec {dec:+.1}°).\n\
                     Argus slews the mount to RA {ra_t:.2} h, Dec {dec_t:+.1}° (hour angle {ha_t_min:+.0} min), \
                     calibrates there{}.",
                    "Die aktuelle Position ist zum Kalibrieren {quality} (Stundenwinkel {:+.0} min, Dec {dec:+.1}°).\n\
                     Argus schwenkt die Montierung zu RA {ra_t:.2} h, Dec {dec_t:+.1}° (Stundenwinkel {ha_t_min:+.0} min), \
                     kalibriert dort{}.",
                    ha * 60.0,
                    after,
                    quality = quality,
                    dec = dec,
                    ra_t = ra_t,
                    dec_t = dec_t,
                    ha_t_min = ha_t_min
                ));
                if flips {
                    ui.add_space(4.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(235, 120, 110),
                        t(
                            "MERIDIAN FLIP: the target is on the other side of the meridian, so the mount will flip. Check cables and clearance especially carefully. To avoid this, switch on \"Choose the side of the meridian automatically\" in the Wizard tab.",
                            "MERIDIAN-FLIP: Das Ziel liegt auf der anderen Seite des Meridians, die Montierung flippt also. Kabel und Freiraum besonders sorgfältig prüfen. Vermeiden lässt sich das mit \"Seite des Meridians automatisch wählen\" im Tab Assistent.",
                        ),
                    );
                }
                ui.add_space(4.0);
                ui.colored_label(
                    egui::Color32::from_rgb(235, 203, 139),
                    t(
                        "Check first: cables, dew shield and pier clearance; the target must be above the horizon.",
                        "Vorher prüfen: Kabel, Taukappe und Abstand zum Pier; das Ziel muss über dem Horizont liegen.",
                    ),
                );
                ui.add_space(6.0);
                let mut dont_ask = !self.cfg.guiding.cal_slew_confirm;
                if ui.checkbox(&mut dont_ask, t("Don't ask again", "Nicht mehr fragen")).changed() {
                    self.cfg.guiding.cal_slew_confirm = !dont_ask;
                    self.save_config();
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Slew and calibrate", "Schwenken und kalibrieren")).clicked() {
                        self.cal_slew_confirm_open = false;
                        self.start_calibration_slew();
                    }
                    if ui.button(t("Calibrate here", "Hier kalibrieren")).clicked() {
                        self.cal_slew_confirm_open = false;
                        self.start_wizard_calibration();
                    }
                    if ui.button(t("Cancel", "Abbrechen")).clicked() {
                        self.cal_slew_confirm_open = false;
                    }
                });
            });
    }
}
