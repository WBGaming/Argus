//! Gespeicherte Kreuz-Kalibrierung (calibration.toml im Datenordner). Wird nach jeder Kalibrierung
//! geschrieben, dient als Vergleich für die nächste und kann beim Start wiederhergestellt werden,
//! wenn Brennweite, Pixelgröße und Binning noch passen (Option, Standard aus).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const CALIBRATION_FILE: &str = "calibration.toml";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StoredCalibration {
    pub east_unit: (f64, f64),
    pub north_unit: (f64, f64),
    pub cal_dec_deg: f64,
    pub cal_pier_side: i32,
    pub cal_rotator_deg: f64,
    /// Ob bei der Kalibrierung Montierungsdaten (Deklination) vorlagen
    #[serde(default)]
    pub dec_known: bool,
    pub ra_rate_as_s: f64,
    #[serde(default)]
    pub dec_rate_as_s: f64,
    #[serde(default)]
    pub ra_dist_px: f64,
    #[serde(default)]
    pub dec_dist_px: f64,
    #[serde(default)]
    pub dec_backlash_ms: f64,
    pub focal_length_mm: f64,
    pub pixel_size_um: f64,
    pub binning: u16,
    #[serde(default)]
    pub unix_time_s: u64,
}

fn unit_ok(v: (f64, f64)) -> bool {
    v.0.is_finite() && v.1.is_finite() && (v.0.hypot(v.1) - 1.0).abs() < 0.05
}

impl StoredCalibration {
    pub fn is_plausible(&self) -> bool {
        unit_ok(self.east_unit)
            && unit_ok(self.north_unit)
            && self.ra_rate_as_s.is_finite()
            && self.ra_rate_as_s > 0.0
            && self.dec_rate_as_s.is_finite()
            && self.dec_rate_as_s >= 0.0
            && self.cal_dec_deg.is_finite()
            && self.focal_length_mm > 0.0
            && self.pixel_size_um > 0.0
    }

    /// Gleiche Ausrüstung: Brennweite und Pixelgröße auf 1 % genau, gleiches Binning.
    pub fn matches_equipment(&self, focal_length_mm: f64, pixel_size_um: f64, binning: u16) -> bool {
        let close = |a: f64, b: f64| b > 0.0 && (a / b - 1.0).abs() <= 0.01;
        close(self.focal_length_mm, focal_length_mm)
            && close(self.pixel_size_um, pixel_size_um)
            && self.binning == binning
    }

    /// `None`, wenn die Datei fehlt, nicht lesbar oder unplausibel ist.
    pub fn load(path: impl AsRef<Path>) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let cal: Self = toml::from_str(&text).ok()?;
        cal.is_plausible().then_some(cal)
    }

    /// Schreibt zuerst eine temporäre Datei und benennt sie dann um: eine abgebrochene Sitzung
    /// hinterlässt keine halbe Kalibrierung.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let text = toml::to_string(self).context("serialize calibration")?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text.as_bytes()).with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> StoredCalibration {
        StoredCalibration {
            east_unit: (0.8, 0.6),
            north_unit: (-0.6, 0.8),
            cal_dec_deg: 25.0,
            cal_pier_side: 0,
            cal_rotator_deg: 0.0,
            dec_known: true,
            ra_rate_as_s: 6.8,
            dec_rate_as_s: 7.5,
            ra_dist_px: 11.0,
            dec_dist_px: 12.0,
            dec_backlash_ms: 320.0,
            focal_length_mm: 400.0,
            pixel_size_um: 3.75,
            binning: 1,
            unix_time_s: 1_800_000_000,
        }
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("argus_cal_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CALIBRATION_FILE);
        let cal = sample();
        cal.save(&path).unwrap();
        assert_eq!(StoredCalibration::load(&path), Some(cal));
        assert!(!dir.join("calibration.toml.tmp").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_missing_or_broken_files() {
        let dir = std::env::temp_dir().join(format!("argus_cal_bad_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(StoredCalibration::load(dir.join("missing.toml")), None);
        let bad = dir.join("bad.toml");
        std::fs::write(&bad, "east_unit = [0.0, 0.0]\n").unwrap();
        assert_eq!(StoredCalibration::load(&bad), None);
        let mut zero = sample();
        zero.east_unit = (0.0, 0.0);
        zero.save(&bad).unwrap();
        assert_eq!(StoredCalibration::load(&bad), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn equipment_must_match() {
        let cal = sample();
        assert!(cal.matches_equipment(402.0, 3.75, 1));
        assert!(!cal.matches_equipment(480.0, 3.75, 1));
        assert!(!cal.matches_equipment(400.0, 2.9, 1));
        assert!(!cal.matches_equipment(400.0, 3.75, 2));
    }
}
