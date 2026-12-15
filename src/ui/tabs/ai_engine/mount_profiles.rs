//! AI-Engine-Tab, Gruppe "Persistente Montierungs-Profile" (mounts/*.json).

use crate::control::ppec::MountProfile;
use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_ai_mount_profiles(&mut self, ui: &mut egui::Ui) {
        ui.strong(t("Persistent Mount Profiles (mounts/*.json)", "Persistente Montierungs-Profile (mounts/*.json)"));
        ui.checkbox(
            &mut self.hotpixel_clean_enabled,
            if is_de() {
                format!("Statischer Hotpixel-Filter ({} Pixel)", self.wizard.report.hot_pixels.len())
            } else {
                format!("Static hot-pixel filter ({} pixels)", self.wizard.report.hot_pixels.len())
            },
        );
        ui.horizontal(|ui| {
            ui.label(t("Profile name:", "Profilname:"));
            ui.text_edit_singleline(&mut self.profile_name);
            if ui.button(t("💾 Save", "💾 Speichern")).clicked() {
                let prof = self.ppec.export_profile(
                    &self.profile_name,
                    self.controller.params.guide_rate_arcsec_s,
                    self.wizard.report.dec_backlash_ms,
                    self.wizard.report.camera_angle_deg,
                    &self.wizard.report.hot_pixels,
                );
                match prof.save("mounts") {
                    Ok(path) => {
                        self.status_line = format!("{}: {path}", t("Profile saved", "Profil gespeichert"));
                        self.available_profiles = MountProfile::list_names("mounts");
                        self.last_error = None;
                    }
                    Err(e) => self.last_error = Some(format!("{}: {e}", t("Save error", "Speicherfehler"))),
                }
            }
            if ui.button(t("📂 Load", "📂 Laden")).clicked() {
                match MountProfile::load("mounts", &self.profile_name) {
                    Ok(prof) => {
                        self.ppec.import_profile(&prof);
                        self.controller.params.guide_rate_arcsec_s =
                            prof.guide_rate_arcsec_s;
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
                    Err(e) => self.last_error = Some(format!("{}: {e}", t("Load error", "Ladefehler"))),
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
