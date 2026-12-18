//! AI-Engine-Tab, Gruppe "Persistente Montierungs-Profile" (mounts/*.json).

use crate::control::ppec::MountProfile;
use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_ai_mount_profiles(&mut self, ui: &mut egui::Ui) {
        ui.strong(t(
            "Persistent Mount Profiles (mounts/*.json)",
            "Persistente Montierungs-Profile (mounts/*.json)",
        ));
        ui.checkbox(
            &mut self.hotpixel_clean_enabled,
            if is_de() {
                format!(
                    "Statischer Hotpixel-Filter ({} Pixel)",
                    self.wizard.report.hot_pixels.len()
                )
            } else {
                format!(
                    "Static hot-pixel filter ({} pixels)",
                    self.wizard.report.hot_pixels.len()
                )
            },
        );
        let auto_was = self.cfg.hardware.auto_mount_profile;
        ui.checkbox(
            &mut self.cfg.hardware.auto_mount_profile,
            t("Automatic profile per mount", "Automatisches Profil je Montierung"),
        )
        .on_hover_text(t(
            "When the mount connects, Argus loads its stored PE curve and DEC backlash. At guiding start it then only searches the current worm phase (about 15 to 45 s, no PE correction until the phase is found) instead of learning the periods again. The profile is updated when guiding stops, the mount disconnects or Argus closes. The mount is recognised by driver type and device name: ASCOM, Alpaca and INDI report no serial number, so two identical mounts on the same driver share one profile.",
            "Beim Verbinden lädt Argus die gespeicherte PE-Kurve und das DEC-Spiel dieser Montierung. Beim Guiding-Start sucht es dann nur die aktuelle Schneckenphase (etwa 15 bis 45 s, bis dahin keine PE-Korrektur), statt die Perioden neu zu lernen. Das Profil wird aktualisiert, wenn das Guiding stoppt, die Montierung getrennt oder Argus beendet wird. Erkannt wird die Montierung an Treiberart und Gerätename: ASCOM, Alpaca und INDI melden keine Seriennummer, zwei baugleiche Montierungen am selben Treiber teilen sich daher ein Profil.",
        ));
        if self.cfg.hardware.auto_mount_profile != auto_was {
            if self.cfg.hardware.auto_mount_profile {
                self.auto_load_mount_profile();
            }
            self.save_config();
        }
        if self.cfg.hardware.auto_mount_profile {
            match self.mount_profile_key.clone() {
                Some(k) => ui.small(format!("{}: {k}", t("Mount", "Montierung"))),
                None => ui.small(t("No mount connected.", "Keine Montierung verbunden.")),
            };
            if !self.mount_profile_note.is_empty() {
                ui.small(self.mount_profile_note.clone());
            }
        }
        ui.horizontal(|ui| {
            ui.label(t("Profile name:", "Profilname:"));
            ui.text_edit_singleline(&mut self.profile_name);
            let has_name = !self.profile_name.trim().is_empty();
            if ui
                .add_enabled(has_name, egui::Button::new(t("💾 Save", "💾 Speichern")))
                .clicked()
            {
                let mut prof = self.ppec.export_profile(
                    &self.profile_name,
                    self.controller.params.guide_rate_arcsec_s,
                    self.wizard.report.dec_backlash_ms,
                    self.wizard.report.camera_angle_deg,
                    &self.wizard.report.hot_pixels,
                );
                prof.guide_rate_dec_arcsec_s = self.controller.params.guide_rate_dec_arcsec_s;
                match prof.save("mounts") {
                    Ok(path) => {
                        self.status_line =
                            format!("{}: {path}", t("Profile saved", "Profil gespeichert"));
                        self.available_profiles = MountProfile::list_names("mounts");
                        self.last_error = None;
                    }
                    Err(e) => {
                        self.last_error =
                            Some(format!("{}: {e}", t("Save error", "Speicherfehler")))
                    }
                }
            }
            if ui
                .add_enabled(has_name, egui::Button::new(t("📂 Load", "📂 Laden")))
                .clicked()
            {
                match MountProfile::load("mounts", &self.profile_name) {
                    Ok(prof) => {
                        self.ppec.import_profile(&prof);
                        self.controller.params.guide_rate_arcsec_s = prof.guide_rate_arcsec_s;
                        self.controller.params.guide_rate_dec_arcsec_s =
                            prof.guide_rate_dec_arcsec_s.max(0.0);
                        self.controller.params.dec_backlash_ms = prof.dec_backlash_ms;
                        self.wizard.report.dec_backlash_ms = prof.dec_backlash_ms;
                        self.wizard.report.camera_angle_deg = prof.camera_angle_deg;
                        if !prof.hot_pixels.is_empty() {
                            self.wizard.report.hot_pixels = prof.hot_pixels;
                            self.hotpixel_clean_enabled = true;
                        }
                        self.status_line = if is_de() {
                            format!("Profil '{}' geladen", prof.name)
                        } else {
                            format!("Profile '{}' loaded", prof.name)
                        };
                        self.last_error = None;
                    }
                    Err(e) => {
                        self.last_error = Some(format!("{}: {e}", t("Load error", "Ladefehler")))
                    }
                }
            }
        });
        if !self.available_profiles.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(t("Saved:", "Gespeichert:"));
                for name in self.available_profiles.clone() {
                    if ui.small_button(&name).clicked() {
                        self.profile_name = name;
                    }
                }
            });
        }
    }
}
