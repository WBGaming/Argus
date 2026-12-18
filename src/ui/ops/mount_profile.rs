//! Automatisches Montierungsprofil (Option, Standard aus): beim Verbinden die gespeicherte
//! PE-Kurve und das DEC-Spiel dieser Montierung laden, am Sitzungsende aktualisieren.
//! Die Schneckenphase wird nicht gespeichert (die meisten Montierungen vergessen sie beim
//! Ausschalten), sondern beim Guiding-Start per Phase-Re-Lock gesucht.

use crate::control::ppec::MountProfile;
use crate::hardware::telescope::MountState;
use crate::ui::ArgusApp;
use crate::ui::helpers::{append_session_log, mount_profile_key};
use crate::ui::i18n::{is_de, t};

pub(in crate::ui) const MOUNTS_DIR: &str = "mounts";

impl ArgusApp {
    /// Neue Montierungsverbindung: Kennung merken und, wenn gewünscht, das passende Profil laden.
    pub(in crate::ui) fn on_mount_connected_profile(&mut self, st: &MountState) {
        self.mount_profile_key = mount_profile_key(st);
        // Vorschlag für den Profilnamen: der Name der Montierung
        if self.profile_name.trim().is_empty() && !st.name.trim().is_empty() {
            self.profile_name = st.name.trim().to_string();
        }
        if self.cfg.hardware.auto_mount_profile {
            self.auto_load_mount_profile();
        }
    }

    /// Montierung getrennt: Profil sichern, Kennung vergessen.
    pub(in crate::ui) fn on_mount_disconnected_profile(&mut self) {
        self.auto_save_mount_profile();
        self.mount_profile_key = None;
    }

    /// Lädt das automatische Profil der verbundenen Montierung (einmal pro Programmlauf, damit ein
    /// Wiederverbinden mitten in der Nacht nichts Gelerntes überschreibt).
    pub(in crate::ui) fn auto_load_mount_profile(&mut self) {
        let Some(key) = self.mount_profile_key.clone() else {
            return;
        };
        if self.mount_profile_loaded.as_deref() == Some(key.as_str()) {
            return;
        }
        let Some(prof) = MountProfile::load_auto(MOUNTS_DIR, &key) else {
            self.mount_profile_note = if is_de() {
                format!("Noch kein Profil für '{key}': es wird am Ende der Sitzung angelegt.")
            } else {
                format!("No profile for '{key}' yet: it will be created at the end of the session.")
            };
            return;
        };
        self.mount_profile_loaded = Some(key.clone());

        let mut parts: Vec<String> = Vec::new();
        // PE-Kurve nur in einen frischen PPEC: eine laufende Sitzung behält ihre eingerastete Phase
        if prof.has_pe_curve() && self.ppec.is_fresh() {
            self.ppec.import_profile(&prof);
            parts.push(t("PE curve", "PE-Kurve").to_string());
        }
        if prof.dec_backlash_ms > 0.0 {
            self.controller.set_dec_backlash(prof.dec_backlash_ms);
            parts.push(if is_de() {
                format!("DEC-Spiel {:.0} ms", prof.dec_backlash_ms)
            } else {
                format!("DEC backlash {:.0} ms", prof.dec_backlash_ms)
            });
        }
        self.mount_profile_note = if parts.is_empty() {
            if is_de() {
                format!("Profil '{key}' gefunden, aber nichts übernommen (PPEC hat schon gelernt).")
            } else {
                format!("Profile '{key}' found, nothing applied (PPEC has already learned).")
            }
        } else if is_de() {
            format!(
                "Profil '{key}' geladen: {}. Die Schneckenphase wird beim Guiding-Start gesucht.",
                parts.join(", ")
            )
        } else {
            format!(
                "Profile '{key}' loaded: {}. The worm phase is searched at guiding start.",
                parts.join(", ")
            )
        };
        self.status_line = self.mount_profile_note.clone();
        append_session_log("PROFILE", &format!("Auto mount profile loaded: {key}"));
    }

    /// Schreibt das automatische Profil der verbundenen Montierung (Guiding-Stopp, Trennen,
    /// Beenden). Was in dieser Sitzung nicht gelernt wurde, bleibt aus dem alten Profil erhalten.
    pub(in crate::ui) fn auto_save_mount_profile(&mut self) {
        if !self.cfg.hardware.auto_mount_profile {
            return;
        }
        let Some(key) = self.mount_profile_key.clone() else {
            return;
        };
        let existing = MountProfile::load_auto(MOUNTS_DIR, &key);
        let mut prof = self.ppec.export_profile(
            &MountProfile::auto_name(&key),
            self.controller.params.guide_rate_arcsec_s,
            self.controller.params.dec_backlash_ms,
            0.0,
            &[],
        );
        prof.mount_key = key.clone();
        prof.guide_rate_dec_arcsec_s = self.controller.params.guide_rate_dec_arcsec_s;

        // PE-Kurve nur übernehmen, wenn PPEC sie als Signatur bestätigt hat
        if !(self.ppec.has_mount_signature() && prof.has_pe_curve()) {
            match &existing {
                Some(old) => prof.copy_pe_from(old),
                None => prof.clear_pe_curve(),
            }
        }
        if prof.dec_backlash_ms <= 0.0
            && let Some(old) = &existing
        {
            prof.dec_backlash_ms = old.dec_backlash_ms;
        }
        if !prof.has_pe_curve() && prof.dec_backlash_ms <= 0.0 {
            return; // nichts Gelerntes, kein leeres Profil anlegen
        }

        match prof.save(MOUNTS_DIR) {
            Ok(_) => {
                self.mount_profile_loaded = Some(key.clone());
                self.available_profiles = MountProfile::list_names(MOUNTS_DIR);
                self.mount_profile_note = if is_de() {
                    format!("Profil '{key}' gespeichert.")
                } else {
                    format!("Profile '{key}' saved.")
                };
                append_session_log("PROFILE", &format!("Auto mount profile saved: {key}"));
            }
            Err(e) => {
                self.mount_profile_note =
                    format!("{}: {e}", t("Profile save error", "Profil-Speicherfehler"));
            }
        }
    }
}
