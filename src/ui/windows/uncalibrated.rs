//! Warnung beim Guiding-Start ohne Kalibrierung: erst kalibrieren oder beim Guiden kalibrieren lassen.

use crate::ui::{ActiveTab, ArgusApp};
use crate::ui::i18n::t;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_uncalibrated_dialog(&mut self, ctx: &egui::Context) {
        if !self.uncal_dialog_open {
            return;
        }
        // Zustand kann sich ändern, während der Dialog offen ist (Loop gestoppt, Schwenk, ...)
        if self.orchestrator.active || !self.looping || self.calib_matrix.valid {
            self.uncal_dialog_open = false;
            return;
        }
        egui::Window::new(t("Argus is not calibrated yet", "Argus ist noch nicht kalibriert"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(t(
                    "Argus does not know yet how your mount moves the stars on the sensor.\n\
                     Without that, guide pulses can go in the wrong direction.",
                    "Argus weiß noch nicht, wie deine Montierung die Sterne auf dem Sensor bewegt.\n\
                     Ohne das können Guide-Pulse in die falsche Richtung gehen.",
                ));
                ui.add_space(6.0);
                ui.label(t(
                    "Recommended: run the Wizard once. It also measures backlash, periodic error and hot pixels.\n\
                     Or start anyway: Argus then measures the mount axes during the first minute of guiding \
                     (a few short pulses in each direction) and only corrects after that.",
                    "Empfohlen: einmal den Assistenten laufen lassen. Er misst zusätzlich Getriebespiel, \
                     periodischen Fehler und Hotpixel.\n\
                     Oder trotzdem starten: Argus vermisst dann in der ersten Minute des Guidings die \
                     Montierungsachsen (ein paar kurze Pulse in jede Richtung) und korrigiert erst danach.",
                ));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button(t("Take me to calibration", "Zur Kalibrierung")).clicked() {
                        self.uncal_dialog_open = false;
                        self.active_tab = ActiveTab::Wizard;
                    }
                    if ui
                        .button(t("Guide anyway (calibrate while guiding)", "Trotzdem guiden (beim Guiden kalibrieren)"))
                        .clicked()
                    {
                        self.uncal_dialog_open = false;
                        self.start_guiding_session();
                    }
                    if ui.button(t("Cancel", "Abbrechen")).clicked() {
                        self.uncal_dialog_open = false;
                    }
                });
            });
    }
}
