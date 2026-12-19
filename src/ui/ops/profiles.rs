//! Ausrüstungsprofile in der App: Pfade des aktiven Profils, Speichern, Anlegen, Umbenennen,
//! Löschen und Wechseln. Ein Wechsel startet Argus neu, damit Hardware, Regler, Kalibrierung und
//! Darks vollständig aus dem neuen Profil aufgebaut werden (kein halb übernommener Zustand).

use crate::config::AppConfig;
use crate::profiles::{self, EquipmentProfile};
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::{l10n, t};
use eframe::egui;
use std::path::{Path, PathBuf};

fn data_dir() -> &'static Path {
    Path::new(".")
}

impl ArgusApp {
    /// Kalibrierdatei des aktiven Profils.
    pub(in crate::ui) fn calibration_file(&self) -> PathBuf {
        profiles::active_calibration_path(data_dir(), &self.cfg.active_profile)
    }

    /// Ordner, unter dem die Dark-Library des aktiven Profils liegt.
    pub(in crate::ui) fn dark_parent(&self) -> PathBuf {
        profiles::dark_parent(data_dir(), &self.cfg.active_profile)
    }

    /// Name des aktiven Profils für die Anzeige.
    pub(in crate::ui) fn active_profile_name(&self) -> String {
        self.profile_list
            .iter()
            .find(|e| e.id == self.cfg.active_profile)
            .map(|e| e.name.clone())
            .unwrap_or_else(|| self.cfg.active_profile.clone())
    }

    /// Aktuelle Ausrüstungseinstellungen in `profile.toml` des aktiven Profils schreiben.
    pub(in crate::ui) fn write_active_profile(&mut self) {
        if !profiles::exists(data_dir(), &self.cfg.active_profile) {
            return;
        }
        let name = self.active_profile_name();
        let p = EquipmentProfile::from_config(&name, &self.cfg);
        if let Err(e) = profiles::save(data_dir(), &self.cfg.active_profile, &p) {
            self.last_error = Some(format!("{}: {e:#}", t("Saving the profile failed", "Profil speichern fehlgeschlagen")));
        }
    }

    pub(in crate::ui) fn refresh_profile_list(&mut self) {
        self.profile_list = profiles::list(data_dir());
        self.publish_profiles_to_nina();
    }

    /// Profil-Nummern für die PHD2-Schnittstelle: Position nach Ordnername, damit Umbenennen
    /// die Nummern nicht verschiebt.
    fn profile_rpc_ids(&self) -> Vec<(i64, String, String)> {
        let mut by_id: Vec<_> = self.profile_list.iter().collect();
        by_id.sort_by(|a, b| a.id.cmp(&b.id));
        by_id.into_iter().enumerate().map(|(i, e)| (i as i64 + 1, e.id.clone(), e.name.clone())).collect()
    }

    pub(in crate::ui) fn publish_profiles_to_nina(&self) {
        let ids = self.profile_rpc_ids();
        let active = ids.iter().find(|(_, id, _)| *id == self.cfg.active_profile).map(|(n, _, _)| *n).unwrap_or(0);
        self.nina_bridge.set_profiles(ids.into_iter().map(|(n, _, name)| (n, name)).collect(), active);
    }

    /// PHD2 `set_profile` mit der Nummer aus `get_profiles`.
    pub(in crate::ui) fn switch_profile_by_rpc_id(&mut self, ctx: &egui::Context, rpc_id: i64) {
        let Some((_, id, name)) = self.profile_rpc_ids().into_iter().find(|(n, _, _)| *n == rpc_id) else {
            return;
        };
        append_session_log("PROFILE", &format!("PHD2 API: set_profile {rpc_id} ({name})"));
        self.switch_profile(ctx, &id);
    }

    /// Warum jetzt nicht gewechselt (oder gelöscht) werden kann; `None` = möglich.
    pub(in crate::ui) fn profile_switch_blocker(&self) -> Option<&'static str> {
        if self.orchestrator.active {
            Some(t("Stop guiding first.", "Zuerst das Guiding beenden."))
        } else if self.looping {
            Some(t("Stop the camera loop first.", "Zuerst die Belichtungsschleife beenden."))
        } else if self.wizard.is_running() || self.cal_slew.is_some() || self.quick_cal.is_some() {
            Some(t("Wait until the calibration has finished.", "Warten, bis die Kalibrierung fertig ist."))
        } else if self.dark_cal.is_scanning() {
            Some(t("Wait until the dark library is recorded.", "Warten, bis die Dark-Library aufgenommen ist."))
        } else if self.profile_restart_pending {
            Some(t("Argus is restarting.", "Argus startet neu."))
        } else {
            None
        }
    }

    /// Neues Profil anlegen: aus den aktuellen Einstellungen oder mit Standardwerten. Kalibrierung
    /// und Darks fängt ein neues Profil leer an.
    pub(in crate::ui) fn create_profile(&mut self, name: &str, from_current: bool) -> bool {
        self.save_config();
        let p = if from_current {
            EquipmentProfile::from_config(name, &self.cfg)
        } else {
            EquipmentProfile::from_config(name, &AppConfig::default())
        };
        match profiles::create(data_dir(), &p) {
            Ok(id) => {
                append_session_log("PROFILE", &format!("Created profile '{}' ({id})", p.name));
                self.refresh_profile_list();
                self.status_line = l10n!(
                    "Profile \"{name}\" created.",
                    "Profil \"{name}\" angelegt.",
                    name = p.name,
                );
                true
            }
            Err(e) => {
                self.last_error = Some(if profiles::name_taken(data_dir(), name, None) {
                    t("A profile with this name already exists.", "Ein Profil mit diesem Namen gibt es schon.").into()
                } else {
                    format!("{}: {e:#}", t("Creating the profile failed", "Profil anlegen fehlgeschlagen"))
                });
                false
            }
        }
    }

    pub(in crate::ui) fn rename_profile(&mut self, id: &str, name: &str) -> bool {
        match profiles::rename(data_dir(), id, name) {
            Ok(()) => {
                self.refresh_profile_list();
                true
            }
            Err(e) => {
                self.last_error = Some(if profiles::name_taken(data_dir(), name, Some(id)) {
                    t("A profile with this name already exists.", "Ein Profil mit diesem Namen gibt es schon.").into()
                } else {
                    format!("{}: {e:#}", t("Renaming the profile failed", "Profil umbenennen fehlgeschlagen"))
                });
                false
            }
        }
    }

    /// Löscht ein anderes als das aktive Profil (samt Kalibrierung und Darks).
    pub(in crate::ui) fn delete_profile(&mut self, id: &str) {
        if id == self.cfg.active_profile {
            return;
        }
        match profiles::delete(data_dir(), id) {
            Ok(()) => {
                append_session_log("PROFILE", &format!("Deleted profile {id}"));
                self.refresh_profile_list();
            }
            Err(e) => {
                self.last_error = Some(format!("{}: {e:#}", t("Deleting the profile failed", "Profil löschen fehlgeschlagen")))
            }
        }
    }

    /// Zu einem anderen Profil wechseln: aktuelles speichern, neues in config.toml schreiben,
    /// Argus neu starten.
    pub(in crate::ui) fn switch_profile(&mut self, ctx: &egui::Context, id: &str) {
        if id == self.cfg.active_profile {
            return;
        }
        if let Some(why) = self.profile_switch_blocker() {
            self.status_line = format!("⚠ {why}");
            return;
        }
        let target = match profiles::load(data_dir(), id) {
            Ok(p) => p,
            Err(e) => {
                self.last_error = Some(format!("{}: {e:#}", t("Loading the profile failed", "Profil laden fehlgeschlagen")));
                return;
            }
        };
        // Aktuelles Profil sichern (inklusive Werten, die nur im Programmzustand stehen)
        self.save_config();
        self.auto_save_mount_profile();

        let mut next = self.cfg.clone();
        target.apply_to(&mut next);
        next.active_profile = id.to_string();
        if let Err(e) = next.save("config.toml") {
            self.last_error = Some(format!("config.toml {}: {e}", t("save error", "Speicherfehler")));
            return;
        }
        append_session_log(
            "PROFILE",
            &format!("Switching from profile {} to {id}, restarting", self.cfg.active_profile),
        );
        self.profile_restart_pending = true;
        match crate::updater::restart_into_new_version() {
            Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(e) => {
                self.last_error = Some(l10n!(
                    "Profile \"{name}\" is set. Restart Argus to load it ({err}).",
                    "Profil \"{name}\" ist eingestellt. Argus neu starten, um es zu laden ({err}).",
                    name = target.name,
                    err = format!("{e:#}"),
                ));
            }
        }
    }
}
