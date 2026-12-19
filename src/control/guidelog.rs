use anyhow::{Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Metadaten für einen PHD2-kompatiblen Guiding-Session-Header.
#[derive(Debug, Clone)]
pub struct GuideLogHeader {
    pub profile_name: String,
    pub camera_name: String,
    pub mount_name: String,
    pub pixel_scale_as_px: f64,
    pub binning: u16,
    pub focal_length_mm: f64,
    pub pixel_size_um: f64,
    pub frame_width: usize,
    pub frame_height: usize,
    pub exposure_ms: u32,
    pub gain: Option<i32>,
    pub has_dark: bool,
    pub dark_exp_ms: u32,
    pub camera_angle_deg: f64,
    pub guide_rate_as_s: f64,
    pub cal_dec_deg: f64,
    pub ra_hours: f64,
    pub dec_deg: f64,
    pub pier_side: i32,
    pub agg_ra: f64,
    pub agg_dec: f64,
    pub min_move_as: f64,
    pub backlash_ms: f64,
}

/// Einzelne Zeile im PHD2-GuideLog (18 Spalten, Distanzen in Pixeln wie in PHD2!).
#[derive(Debug, Clone)]
pub struct GuideLogStep {
    pub frame: u64,
    pub time_s: f64,
    pub dx_px: f64,
    pub dy_px: f64,
    pub ra_raw_px: f64,
    pub dec_raw_px: f64,
    pub ra_guide_px: f64,
    pub dec_guide_px: f64,
    pub ra_ms: u32,
    pub ra_dir: Option<u8>, // 2 = E, 3 = W
    pub dec_ms: u32,
    pub dec_dir: Option<u8>, // 0 = N, 1 = S
    pub star_mass: u32,
    pub snr: f64,
    pub error_code: u32, // 0 = OK, 1 = Star Lost / Cloud
}

/// Konvertiert Unix-Sekunden (UTC) exakt in (Jahr, Monat, Tag, Stunde, Minute, Sekunde).
pub fn civil_datetime_utc(unix_secs: u64) -> (i32, u32, u32, u32, u32, u32) {
    let sec = (unix_secs % 60) as u32;
    let min = ((unix_secs / 60) % 60) as u32;
    let hour = ((unix_secs / 3600) % 24) as u32;
    let z = (unix_secs / 86400) as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32; // [1, 12]
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (year, m, d, hour, min, sec)
}

fn now_datetime_strings() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, mo, d, h, mi, s) = civil_datetime_utc(secs);
    (
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}"),
        format!("{y:04}-{mo:02}-{d:02}_{h:02}{mi:02}{s:02}"),
    )
}

/// Schreibt live ein 100% PHD2-Log-Viewer-kompatibles GuideLog (`PHD2_GuideLog_*.txt`).
pub struct Phd2GuideLogger {
    pub enabled: bool,
    log_dir: PathBuf,
    file_path: Option<PathBuf>,
    file: Option<File>,
    session_active: bool,
    session_start: Instant,
    step_counter: u64,
}

impl Phd2GuideLogger {
    pub fn new(log_dir: impl Into<PathBuf>) -> Self {
        Self {
            enabled: true,
            log_dir: log_dir.into(),
            file_path: None,
            file: None,
            session_active: false,
            session_start: Instant::now(),
            step_counter: 0,
        }
    }

    pub fn current_path(&self) -> Option<&Path> {
        self.file_path.as_deref()
    }

    fn ensure_file_open(&mut self) -> Result<()> {
        if self.file.is_some() {
            return Ok(());
        }
        fs::create_dir_all(&self.log_dir)?;
        let (ts_human, ts_file) = now_datetime_strings();
        let path = self
            .log_dir
            .join(format!("PHD2_GuideLog_{ts_file}_Argus.txt"));
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| crate::ui::i18n::l10n!("Could not open PHD2 guide log: {}", "Konnte PHD2-GuideLog nicht öffnen: {}", path.display()))?;
        writeln!(
            f,
            "PHD2 version 2.6.11 [Argus AI Autoguider], Log version 2.5. Log enabled at {ts_human}\n"
        )?;
        f.flush()?;
        self.file_path = Some(path);
        self.file = Some(f);
        Ok(())
    }

    pub fn begin_session(&mut self, hdr: &GuideLogHeader) -> Result<PathBuf> {
        if !self.enabled {
            return Ok(self.log_dir.clone());
        }
        if self.session_active {
            self.end_session();
        }
        self.ensure_file_open()?;
        let (ts_human, _) = now_datetime_strings();
        self.session_start = Instant::now();
        self.step_counter = 0;
        self.session_active = true;

        let rate_px_s = hdr.guide_rate_as_s / hdr.pixel_scale_as_px.max(0.05);
        let y_angle = (hdr.camera_angle_deg + 90.0).rem_euclid(360.0);
        let pier_str = if hdr.pier_side == 0 { "East" } else { "West" };
        let dark_str = if hdr.has_dark {
            format!("have dark, dark dur = {} ms", hdr.dark_exp_ms)
        } else {
            "no dark".into()
        };
        let gain_str = hdr
            .gain
            .map(|g| format!(", gain = {g}"))
            .unwrap_or_default();

        if let Some(f) = self.file.as_mut() {
            writeln!(f, "Guiding Begins at {ts_human}")?;
            writeln!(
                f,
                "Dither = both axes, Dither scale = 1.000, Image noise reduction = none, Guide-frame time lapse = 0, Server enabled"
            )?;
            writeln!(
                f,
                "Pixel scale = {:.2} arc-sec/px, Binning = {}, Focal length = {:.0} mm",
                hdr.pixel_scale_as_px, hdr.binning, hdr.focal_length_mm
            )?;
            writeln!(f, "Search region = 24 px, Star mass tolerance disabled")?;
            writeln!(f, "Equipment Profile = {}", hdr.profile_name)?;
            writeln!(
                f,
                "Camera = {}{}, full size = {} x {}, {}, pixel size = {:.2} um",
                hdr.camera_name,
                gain_str,
                hdr.frame_width,
                hdr.frame_height,
                dark_str,
                hdr.pixel_size_um
            )?;
            writeln!(f, "Exposure = {} ms", hdr.exposure_ms)?;
            writeln!(
                f,
                "Mount = {}, connected, guiding enabled, xAngle = {:.1}, xRate = {:.3}, yAngle = {:.1}, yRate = {:.3}, parity = +/+",
                hdr.mount_name, hdr.camera_angle_deg, rate_px_s, y_angle, rate_px_s
            )?;
            writeln!(
                f,
                "X guide algorithm = Argus Kalman+PPEC, Aggressiveness = {:.0}, Minimum move = {:.2}",
                hdr.agg_ra * 100.0,
                hdr.min_move_as
            )?;
            writeln!(
                f,
                "Y guide algorithm = Argus Kalman+PA, Aggressiveness = {:.0}, Minimum move = {:.2}",
                hdr.agg_dec * 100.0,
                hdr.min_move_as
            )?;
            writeln!(
                f,
                "Backlash comp = {}, pulse = {:.0} ms",
                if hdr.backlash_ms > 5.0 { "enabled" } else { "disabled" },
                hdr.backlash_ms
            )?;
            writeln!(
                f,
                "RA Guide Speed = {:.1} a-s/s, Dec Guide Speed = {:.1} a-s/s, Cal Dec = {:.1}, Last Cal Issue = None, Timestamp = {}",
                hdr.guide_rate_as_s, hdr.guide_rate_as_s, hdr.cal_dec_deg, ts_human
            )?;
            writeln!(
                f,
                "RA = {:.2} hr, Dec = {:.1} deg, Hour angle = 0.00 hr, Pier side = {}, Rotator pos = N/A, Alt = 45.0 deg, Az = 180.0 deg",
                hdr.ra_hours, hdr.dec_deg, pier_str
            )?;
            writeln!(
                f,
                "Lock position = {:.3}, {:.3}, Star position = {:.3}, {:.3}, HFD = 2.50 px",
                hdr.frame_width as f64 * 0.5,
                hdr.frame_height as f64 * 0.5,
                hdr.frame_width as f64 * 0.5,
                hdr.frame_height as f64 * 0.5
            )?;
            writeln!(
                f,
                "Frame,Time,mount,dx,dy,RARawDistance,DECRawDistance,RAGuideDistance,DECGuideDistance,RADuration,RADirection,DECDuration,DECDirection,XStep,YStep,StarMass,SNR,ErrorCode"
            )?;
            f.flush()?;
        }

        Ok(self.file_path.clone().unwrap_or_else(|| self.log_dir.clone()))
    }

    pub fn log_step(&mut self, mut step: GuideLogStep) {
        if !self.enabled || !self.session_active {
            return;
        }
        self.step_counter += 1;
        if step.frame == 0 {
            step.frame = self.step_counter;
        }
        if step.time_s <= 0.0 {
            step.time_s = self.session_start.elapsed().as_secs_f64();
        }
        let ra_dir_s = match (step.ra_dir, step.ra_ms) {
            (Some(2), m) if m > 0 => "E",
            (Some(3), m) if m > 0 => "W",
            _ => "",
        };
        let dec_dir_s = match (step.dec_dir, step.dec_ms) {
            (Some(0), m) if m > 0 => "N",
            (Some(1), m) if m > 0 => "S",
            _ => "",
        };
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(
                f,
                "{},{:.3},\"Mount\",{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{},{},{},{},,,{},{:.2},{}",
                step.frame,
                step.time_s,
                step.dx_px,
                step.dy_px,
                step.ra_raw_px,
                step.dec_raw_px,
                step.ra_guide_px,
                step.dec_guide_px,
                step.ra_ms,
                ra_dir_s,
                step.dec_ms,
                dec_dir_s,
                step.star_mass,
                step.snr,
                step.error_code
            );
        }
    }

    pub fn log_info(&mut self, msg: &str) {
        if !self.enabled || !self.session_active {
            return;
        }
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "INFO: {msg}");
        }
    }

    pub fn end_session(&mut self) {
        if !self.session_active {
            return;
        }
        self.session_active = false;
        let (ts_human, _) = now_datetime_strings();
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "Guiding Ends at {ts_human}\n");
            let _ = f.flush();
        }
    }
}

impl Drop for Phd2GuideLogger {
    fn drop(&mut self) {
        self.end_session();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phd2_guidelog_writes_valid_18_column_format() {
        let dir = std::env::temp_dir().join("argus_phd2_log_test");
        let _ = fs::remove_dir_all(&dir);
        let mut logger = Phd2GuideLogger::new(&dir);
        let hdr = GuideLogHeader {
            profile_name: "TestRig".into(),
            camera_name: "ASI120MM".into(),
            mount_name: "EQ6-R".into(),
            pixel_scale_as_px: 2.30,
            binning: 1,
            focal_length_mm: 260.0,
            pixel_size_um: 2.9,
            frame_width: 1280,
            frame_height: 960,
            exposure_ms: 1000,
            gain: Some(100),
            has_dark: true,
            dark_exp_ms: 1000,
            camera_angle_deg: 12.5,
            guide_rate_as_s: 7.5,
            cal_dec_deg: 0.0,
            ra_hours: 12.0,
            dec_deg: 20.0,
            pier_side: 0,
            agg_ra: 0.75,
            agg_dec: 0.70,
            min_move_as: 0.12,
            backlash_ms: 250.0,
        };
        let path = logger.begin_session(&hdr).unwrap();
        logger.log_step(GuideLogStep {
            frame: 1,
            time_s: 1.0,
            dx_px: 0.25,
            dy_px: -0.15,
            ra_raw_px: 0.25,
            dec_raw_px: -0.15,
            ra_guide_px: 0.20,
            dec_guide_px: -0.10,
            ra_ms: 45,
            ra_dir: Some(3),
            dec_ms: 25,
            dec_dir: Some(0),
            star_mass: 15000,
            snr: 32.4,
            error_code: 0,
        });
        logger.log_info("Dither by 3.000, -1.500");
        logger.end_session();

        let txt = fs::read_to_string(&path).unwrap();
        assert!(txt.contains("PHD2 version 2.6.11"));
        assert!(txt.contains("Guiding Begins at "));
        assert!(txt.contains("Pixel scale = 2.30 arc-sec/px"));
        assert!(txt.contains("Guiding Ends at "));
        let data_line = txt.lines().find(|l| l.starts_with("1,1.000,")).unwrap();
        assert_eq!(data_line.split(',').count(), 18);
        assert!(data_line.contains(",45,W,25,N,"));
        let _ = fs::remove_dir_all(&dir);
    }
}
