//! Ausrüstungsprofile: mehrere komplette Setups (Kamera, Montierung, Optik, Guiding-Parameter,
//! Kalibrierung, Dark-Library), zwischen denen man umschaltet. Wie die Profile in PHD2.
//!
//! Ablage im Datenordner:
//! ```text
//! profiles/<kennung>/profile.toml      Name + Abschnitte [optics], [hardware], [guiding]
//! profiles/<kennung>/calibration.toml  letzte Kalibrierung dieses Setups
//! profiles/<kennung>/darks/            Dark-Library dieses Setups
//! ```
//! `config.toml` bleibt die Arbeitskopie des aktiven Profils (`active_profile`) und enthält
//! zusätzlich die globalen Einstellungen (Sprache, Farbschema, KI-Modell, Cloud), die für alle
//! Profile gelten. Montierungsprofile (`mounts/*.json`, PE-Kurve und DEC-Spiel je Montierung)
//! bleiben profilübergreifend, weil sie zur Montierung gehören.
//!
//! Beim ersten Start mit dieser Version wird aus der bisherigen Konfiguration das Profil
//! "Default" angelegt; `calibration.toml` und `mounts/darks/` ziehen dorthin um.

use crate::calibration::mount_cal::CALIBRATION_FILE;
use crate::config::{AppConfig, GuidingConfig, HardwareConfig, OpticsConfig};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const PROFILES_DIR: &str = "profiles";
pub const PROFILE_FILE: &str = "profile.toml";
/// Kennung des beim Umstieg angelegten Profils.
pub const DEFAULT_PROFILE_ID: &str = "default";
/// Bisheriger Ort der Dark-Library (vor den Profilen).
pub const LEGACY_DARK_PARENT: &str = "mounts";
/// Längster Profilname.
pub const MAX_NAME_LEN: usize = 48;

/// Inhalt von `profile.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquipmentProfile {
    pub name: String,
    pub optics: OpticsConfig,
    pub hardware: HardwareConfig,
    #[serde(default)]
    pub guiding: GuidingConfig,
}

impl EquipmentProfile {
    /// Profil aus den ausrüstungsbezogenen Abschnitten einer Konfiguration.
    pub fn from_config(name: &str, cfg: &AppConfig) -> Self {
        Self {
            name: clean_name(name),
            optics: cfg.optics.clone(),
            hardware: cfg.hardware.clone(),
            guiding: cfg.guiding.clone(),
        }
    }

    /// Ausrüstungsabschnitte in die Konfiguration übernehmen; globale Einstellungen bleiben.
    pub fn apply_to(&self, cfg: &mut AppConfig) {
        cfg.optics = self.optics.clone();
        cfg.optics.sync_telescope_type();
        cfg.hardware = self.hardware.clone();
        cfg.guiding = self.guiding.clone();
    }
}

/// Eintrag der Profilliste.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileEntry {
    pub id: String,
    pub name: String,
}

/// Profilname ohne Steuerzeichen und überflüssige Leerzeichen, höchstens [`MAX_NAME_LEN`] Zeichen.
pub fn clean_name(name: &str) -> String {
    let cleaned: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_NAME_LEN).collect()
}

/// Ordnername aus dem Profilnamen: Kleinbuchstaben, Ziffern und Bindestriche.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        let mapped = match c {
            'ä' => "ae",
            'ö' => "oe",
            'ü' => "ue",
            'ß' => "ss",
            c if c.is_ascii_alphanumeric() => {
                out.push(c);
                continue;
            }
            _ => "-",
        };
        out.push_str(mapped);
    }
    let parts: Vec<&str> = out.split('-').filter(|p| !p.is_empty()).collect();
    let s: String = parts.join("-").chars().take(32).collect();
    let s = s.trim_end_matches('-').to_string();
    if s.is_empty() { "profile".into() } else { s }
}

pub fn profile_dir(base: &Path, id: &str) -> PathBuf {
    base.join(PROFILES_DIR).join(id)
}

/// Pfad der gespeicherten Kalibrierung eines Profils.
pub fn calibration_path(base: &Path, id: &str) -> PathBuf {
    profile_dir(base, id).join(CALIBRATION_FILE)
}

/// Ordner, in dem die Dark-Library des Profils liegt (`<Ordner>/darks/`); ohne gültiges Profil
/// der alte Ort `mounts/`.
pub fn dark_parent(base: &Path, id: &str) -> PathBuf {
    if valid_id(id) { profile_dir(base, id) } else { base.join(LEGACY_DARK_PARENT) }
}

/// Kalibrierdatei des Profils; ohne gültiges Profil der alte Ort im Datenordner.
pub fn active_calibration_path(base: &Path, id: &str) -> PathBuf {
    if valid_id(id) { calibration_path(base, id) } else { base.join(CALIBRATION_FILE) }
}

/// Gültige Kennung (nur Zeichen, die [`slug`] erzeugt): schützt vor Pfaden wie "..".
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub fn exists(base: &Path, id: &str) -> bool {
    valid_id(id) && profile_dir(base, id).join(PROFILE_FILE).is_file()
}

/// Alle Profile, nach Namen sortiert. Unlesbare Profile werden übersprungen.
pub fn list(base: &Path) -> Vec<ProfileEntry> {
    let Ok(rd) = fs::read_dir(base.join(PROFILES_DIR)) else {
        return Vec::new();
    };
    let mut out: Vec<ProfileEntry> = rd
        .flatten()
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            if !valid_id(&id) {
                return None;
            }
            load(base, &id).ok().map(|p| ProfileEntry { id, name: p.name })
        })
        .collect();
    out.sort_by_key(|e| e.name.to_lowercase());
    out
}

pub fn load(base: &Path, id: &str) -> Result<EquipmentProfile> {
    if !valid_id(id) {
        bail!("invalid profile id {id:?}");
    }
    let path = profile_dir(base, id).join(PROFILE_FILE);
    let text = fs::read_to_string(&path).with_context(|| format!("{}", path.display()))?;
    let mut p: EquipmentProfile = toml::from_str(&text).with_context(|| format!("{}", path.display()))?;
    if p.name.trim().is_empty() {
        p.name = id.to_string();
    }
    Ok(p)
}

/// Schreibt `profile.toml` atomar (temporäre Datei, dann umbenennen).
pub fn save(base: &Path, id: &str, profile: &EquipmentProfile) -> Result<()> {
    if !valid_id(id) {
        bail!("invalid profile id {id:?}");
    }
    let dir = profile_dir(base, id);
    fs::create_dir_all(&dir)?;
    let path = dir.join(PROFILE_FILE);
    let text = toml::to_string_pretty(profile)?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, &text)?;
    if fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
        fs::write(&path, &text)?;
    }
    Ok(())
}

/// Ist der Name schon vergeben (ohne Groß-/Kleinschreibung)? `except`: eigene Kennung beim Umbenennen.
pub fn name_taken(base: &Path, name: &str, except: Option<&str>) -> bool {
    let name = clean_name(name).to_lowercase();
    list(base).iter().any(|e| e.name.to_lowercase() == name && Some(e.id.as_str()) != except)
}

/// Legt ein neues Profil an und liefert seine Kennung. Ohne Kalibrierung und ohne Darks.
pub fn create(base: &Path, profile: &EquipmentProfile) -> Result<String> {
    let name = clean_name(&profile.name);
    if name.is_empty() {
        bail!("empty profile name");
    }
    if name_taken(base, &name, None) {
        bail!("profile name already exists");
    }
    let stem = slug(&name);
    let mut id = stem.clone();
    let mut n = 2;
    while profile_dir(base, &id).exists() {
        id = format!("{stem}-{n}");
        n += 1;
    }
    let mut p = profile.clone();
    p.name = name;
    save(base, &id, &p)?;
    Ok(id)
}

/// Nur der Anzeigename ändert sich; Ordner und Kennung bleiben.
pub fn rename(base: &Path, id: &str, new_name: &str) -> Result<()> {
    let name = clean_name(new_name);
    if name.is_empty() {
        bail!("empty profile name");
    }
    if name_taken(base, &name, Some(id)) {
        bail!("profile name already exists");
    }
    let mut p = load(base, id)?;
    p.name = name;
    save(base, id, &p)
}

/// Löscht ein Profil samt Kalibrierung und Darks.
pub fn delete(base: &Path, id: &str) -> Result<()> {
    if !exists(base, id) {
        bail!("profile {id:?} not found");
    }
    fs::remove_dir_all(profile_dir(base, id))?;
    Ok(())
}

/// Ergebnis des Umstiegs auf Profile.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Migration {
    pub id: String,
    pub moved_calibration: bool,
    pub moved_darks: bool,
    /// Probleme beim Verschieben (Dateien bleiben dann am alten Ort)
    pub warnings: Vec<String>,
}

/// Stellt sicher, dass das aktive Profil existiert. Ohne Profile (Konfiguration einer älteren
/// Version) wird "Default" aus der Konfiguration angelegt, und Kalibrierung und Darks ziehen
/// dorthin um. Fehlt nur das eingetragene Profil (gelöscht, oder config.toml wurde gelöscht),
/// wird das erste vorhandene aktiv. Setzt `cfg.active_profile`.
pub fn ensure_active(base: &Path, cfg: &mut AppConfig) -> Result<Option<Migration>> {
    if exists(base, &cfg.active_profile) {
        return Ok(None);
    }
    if let Some(first) = list(base).first() {
        cfg.active_profile = first.id.clone();
        load(base, &first.id)?.apply_to(cfg);
        return Ok(None);
    }
    let legacy = cfg.active_profile.is_empty();
    let mut id = DEFAULT_PROFILE_ID.to_string();
    let mut n = 2;
    while profile_dir(base, &id).exists() {
        id = format!("{DEFAULT_PROFILE_ID}-{n}");
        n += 1;
    }
    save(base, &id, &EquipmentProfile::from_config("Default", cfg))?;
    let mut m = Migration { id: id.clone(), ..Default::default() };
    if legacy {
        let dir = profile_dir(base, &id);
        let old_cal = base.join(CALIBRATION_FILE);
        if old_cal.is_file() {
            match move_path(&old_cal, &dir.join(CALIBRATION_FILE)) {
                Ok(()) => m.moved_calibration = true,
                Err(e) => m.warnings.push(format!("{CALIBRATION_FILE}: {e}")),
            }
        }
        let old_darks = base.join(LEGACY_DARK_PARENT).join("darks");
        if old_darks.is_dir() {
            match move_path(&old_darks, &dir.join("darks")) {
                Ok(()) => m.moved_darks = true,
                Err(e) => m.warnings.push(format!("darks: {e}")),
            }
        }
    }
    cfg.active_profile = id;
    Ok(Some(m))
}

/// Umbenennen; klappt das nicht (anderes Laufwerk, kurz gesperrt), bei Dateien kopieren und löschen.
fn move_path(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        bail!("{} already exists", to.display());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    if from.is_file() {
        fs::copy(from, to)?;
        let _ = fs::remove_file(from);
        return Ok(());
    }
    bail!("cannot move {}", from.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("argus_profiles_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn slug_and_name_cleanup() {
        assert_eq!(slug("Refraktor 60 mm"), "refraktor-60-mm");
        assert_eq!(slug("Größe/../x"), "groesse-x");
        assert_eq!(slug("  "), "profile");
        assert_eq!(clean_name("  OAG\tC8  "), "OAG C8");
        assert!(!valid_id(".."));
        assert!(!valid_id("a/b"));
    }

    #[test]
    fn create_list_rename_delete() {
        let base = tmp("crud");
        let mut cfg = AppConfig::default();
        cfg.optics.focal_length_mm = 400.0;
        let a = create(&base, &EquipmentProfile::from_config("Guide scope 60", &cfg)).unwrap();
        cfg.optics.focal_length_mm = 2000.0;
        let b = create(&base, &EquipmentProfile::from_config("OAG C8", &cfg)).unwrap();
        assert!(create(&base, &EquipmentProfile::from_config("oag c8", &cfg)).is_err());
        let names: Vec<_> = list(&base).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["Guide scope 60", "OAG C8"]);
        assert_eq!(load(&base, &a).unwrap().optics.focal_length_mm, 400.0);

        rename(&base, &b, "C8 OAG").unwrap();
        assert_eq!(load(&base, &b).unwrap().name, "C8 OAG");
        assert!(rename(&base, &a, "c8 oag").is_err());

        delete(&base, &a).unwrap();
        assert_eq!(list(&base).len(), 1);
        assert!(delete(&base, "..").is_err());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn apply_keeps_global_settings() {
        let mut cfg = AppConfig::default();
        cfg.optics.focal_length_mm = 1234.0;
        cfg.guiding.cal_target_px = 20.0;
        let p = EquipmentProfile::from_config("X", &cfg);
        let mut other = AppConfig::default();
        other.welcome_done = true;
        other.model.max_stars = 7;
        p.apply_to(&mut other);
        assert_eq!(other.optics.focal_length_mm, 1234.0);
        assert_eq!(other.guiding.cal_target_px, 20.0);
        assert!(other.welcome_done);
        assert_eq!(other.model.max_stars, 7);
    }

    #[test]
    fn legacy_config_migrates_calibration_and_darks() {
        let base = tmp("migrate");
        fs::write(base.join(CALIBRATION_FILE), "x = 1\n").unwrap();
        let darks = base.join(LEGACY_DARK_PARENT).join("darks");
        fs::create_dir_all(&darks).unwrap();
        fs::write(darks.join("dark_1.bin"), [1u8, 2, 3]).unwrap();

        let mut cfg = AppConfig::default();
        let m = ensure_active(&base, &mut cfg).unwrap().unwrap();
        assert_eq!(cfg.active_profile, DEFAULT_PROFILE_ID);
        assert!(m.moved_calibration && m.moved_darks && m.warnings.is_empty());
        let dir = profile_dir(&base, DEFAULT_PROFILE_ID);
        assert!(dir.join(CALIBRATION_FILE).is_file());
        assert!(dir.join("darks").join("dark_1.bin").is_file());
        assert!(!base.join(CALIBRATION_FILE).exists());

        // Zweiter Start: nichts mehr zu tun
        assert_eq!(ensure_active(&base, &mut cfg).unwrap(), None);

        // Aktives Profil gelöscht: auf ein vorhandenes ausweichen
        let other = create(&base, &EquipmentProfile::from_config("Other", &cfg)).unwrap();
        delete(&base, DEFAULT_PROFILE_ID).unwrap();
        assert_eq!(ensure_active(&base, &mut cfg).unwrap(), None);
        assert_eq!(cfg.active_profile, other);
        let _ = fs::remove_dir_all(&base);
    }
}
