use crate::hardware::CameraFrame;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const DARK_MAGIC_V1: &[u8; 8] = b"ARGUSDK1";
const DARK_MAGIC_V2: &[u8; 8] = b"ARGUSDK2";

/// Aufnahmemethode für die Dark-Library (wie PHD2 + Argus-RTS-Erkennung).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DarkCaptureMethod {
    /// Standard: Online-Mittelwert (Master-Dark-Subtraktion + statische Hotpixel + RTS-Blinkpixel)
    #[default]
    MasterDarkAndBpm,
    /// Sigma-Clipped (2.5σ): Verworfene Cosmic Rays & Ausreißer während der Dark-Aufnahme + BPM
    SigmaClippedMean,
    /// Nur Bad-Pixel-Map (temperaturunabhängig: ersetzt nur Hotpixel + RTS-Pixel per 3×3-Median)
    BpmOnly,
}

impl DarkCaptureMethod {
    pub fn as_u8(self) -> u8 {
        match self {
            Self::MasterDarkAndBpm => 0,
            Self::SigmaClippedMean => 1,
            Self::BpmOnly => 2,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::SigmaClippedMean,
            2 => Self::BpmOnly,
            _ => Self::MasterDarkAndBpm,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MasterDarkAndBpm => crate::ui::i18n::t(
                "Master Dark + BPM (Default)",
                "Master-Dark + BPM (Standard)",
            ),
            Self::SigmaClippedMean => crate::ui::i18n::t(
                "Sigma-Clipped Master Dark (CR Guard)",
                "Sigma-Clipped Master-Dark (CR-Schutz)",
            ),
            Self::BpmOnly => crate::ui::i18n::t(
                "Bad Pixel Map Only (Temp-Independent)",
                "Nur Bad-Pixel-Map (Temp.-unabhängig)",
            ),
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::MasterDarkAndBpm => "Master+BPM",
            Self::SigmaClippedMean => "Sigma-Clip",
            Self::BpmOnly => crate::ui::i18n::t("BPM Only", "Nur BPM"),
        }
    }
}

/// Übersichtseintrag einer gespeicherten Belichtungsstufe in der Multi-Exposure Dark Library.
#[derive(Debug, Clone)]
pub struct DarkLibraryEntry {
    pub path: PathBuf,
    pub width: usize,
    pub height: usize,
    pub exposure_ms: u32,
    pub method: DarkCaptureMethod,
    pub frames_used: u32,
    pub read_noise_adu: f32,
    pub static_hp_count: usize,
    pub rts_pixel_count: usize,
}

/// Rückgabestatus beim Einspeisen eines Frames in den Multi-Exposure-Dark-Scanner.
#[derive(Debug, Clone, PartialEq)]
pub enum DarkFeedResult {
    Idle,
    Collecting,
    /// Aktuelle Belichtungsstufe fertig & gespeichert -> Kamera auf neue Belichtungszeit umschalten!
    AdvanceExposure {
        finished_exp_ms: u32,
        next_exp_s: f64,
        step_index: usize,
        total_steps: usize,
    },
    /// Komplette Einzel- oder Multi-Exposure-Aufnahme abgeschlossen!
    FinishedAll {
        completed_steps: usize,
    },
}

/// Gespeichertes Sensor-Dark-Profil (Master-Dark-Offset, Hotpixel + RTS-Blinkpixel, Read-Noise).
#[derive(Debug, Clone)]
pub struct MasterDarkProfile {
    pub width: usize,
    pub height: usize,
    pub exposure_ms: u32,
    pub method: DarkCaptureMethod,
    pub frames_used: u32,
    pub bias_adu: f32,
    pub read_noise_adu: f32,
    pub static_hp_count: usize,
    pub rts_pixel_count: usize,
    /// Pro-Pixel-Offset relativ zu `bias_adu` (entfernt Amp-Glow, FPN & statische Hotpixel)
    pub master_offset: Vec<f32>,
    /// Kombinierte Bad-Pixel-Liste (statische Hotpixel + flackernde RTS-Blinkpixel)
    pub bad_pixels: Vec<(usize, usize)>,
}

impl MasterDarkProfile {
    pub fn legacy_file_path(dir: impl AsRef<Path>, width: usize, height: usize) -> PathBuf {
        dir.as_ref().join(format!("dark_{width}x{height}.bin"))
    }

    pub fn library_dir(dir: impl AsRef<Path>) -> PathBuf {
        dir.as_ref().join("darks")
    }

    pub fn file_path(
        dir: impl AsRef<Path>,
        width: usize,
        height: usize,
        exposure_ms: u32,
    ) -> PathBuf {
        Self::library_dir(dir).join(format!("dark_{width}x{height}_{exposure_ms}ms.bin"))
    }

    pub fn save(&self, dir: impl AsRef<Path>) -> Result<PathBuf> {
        let lib_dir = Self::library_dir(dir.as_ref());
        fs::create_dir_all(&lib_dir)?;
        let path = Self::file_path(dir.as_ref(), self.width, self.height, self.exposure_ms);
        let mut buf = Vec::with_capacity(
            48 + self.bad_pixels.len() * 8 + self.master_offset.len() * 4,
        );
        buf.extend_from_slice(DARK_MAGIC_V2);
        buf.extend_from_slice(&(self.width as u32).to_le_bytes());
        buf.extend_from_slice(&(self.height as u32).to_le_bytes());
        buf.extend_from_slice(&self.exposure_ms.to_le_bytes());
        buf.extend_from_slice(&(self.method.as_u8() as u32).to_le_bytes());
        buf.extend_from_slice(&self.frames_used.to_le_bytes());
        buf.extend_from_slice(&self.bias_adu.to_le_bytes());
        buf.extend_from_slice(&self.read_noise_adu.to_le_bytes());
        buf.extend_from_slice(&(self.static_hp_count as u32).to_le_bytes());
        buf.extend_from_slice(&(self.rts_pixel_count as u32).to_le_bytes());
        buf.extend_from_slice(&(self.bad_pixels.len() as u32).to_le_bytes());
        for &(x, y) in &self.bad_pixels {
            buf.extend_from_slice(&(x as u32).to_le_bytes());
            buf.extend_from_slice(&(y as u32).to_le_bytes());
        }
        for &v in &self.master_offset {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        fs::write(&path, buf).with_context(|| {
            format!("Konnte Dark-Profil nicht speichern: {}", path.display())
        })?;
        Ok(path)
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let raw = fs::read(path.as_ref())?;
        if raw.len() < 40 {
            bail!("Dark-Datei zu kurz");
        }
        let rd_u32 = |off: usize| -> u32 {
            u32::from_le_bytes(raw[off..off + 4].try_into().unwrap())
        };
        let rd_f32 = |off: usize| -> f32 {
            f32::from_le_bytes(raw[off..off + 4].try_into().unwrap())
        };

        let (
            width,
            height,
            exposure_ms,
            method,
            frames_used,
            bias_adu,
            read_noise_adu,
            static_hp_count,
            rts_pixel_count,
            bad_len,
            header_len,
        ) = if &raw[0..8] == DARK_MAGIC_V2 {
            if raw.len() < 48 {
                bail!("ARGUSDK2 Header unvollständig");
            }
            (
                rd_u32(8) as usize,
                rd_u32(12) as usize,
                rd_u32(16),
                DarkCaptureMethod::from_u8(rd_u32(20) as u8),
                rd_u32(24),
                rd_f32(28),
                rd_f32(32),
                rd_u32(36) as usize,
                rd_u32(40) as usize,
                rd_u32(44) as usize,
                48usize,
            )
        } else if &raw[0..8] == DARK_MAGIC_V1 {
            (
                rd_u32(8) as usize,
                rd_u32(12) as usize,
                1000u32,
                DarkCaptureMethod::MasterDarkAndBpm,
                rd_u32(16),
                rd_f32(20),
                rd_f32(24),
                rd_u32(28) as usize,
                rd_u32(32) as usize,
                rd_u32(36) as usize,
                40usize,
            )
        } else {
            bail!("Ungültiges Argus Dark-Dateiformat");
        };

        let n_pix = width.saturating_mul(height);
        let expect_bytes = header_len + bad_len * 8 + n_pix * 4;
        if raw.len() < expect_bytes {
            bail!("Dark-Datei unvollständig");
        }

        let mut off = header_len;
        let mut bad_pixels = Vec::with_capacity(bad_len);
        for _ in 0..bad_len {
            let x = rd_u32(off) as usize;
            let y = rd_u32(off + 4) as usize;
            bad_pixels.push((x, y));
            off += 8;
        }
        let mut master_offset = Vec::with_capacity(n_pix);
        for _ in 0..n_pix {
            master_offset.push(rd_f32(off));
            off += 4;
        }

        Ok(Self {
            width,
            height,
            exposure_ms,
            method,
            frames_used,
            bias_adu,
            read_noise_adu,
            static_hp_count,
            rts_pixel_count,
            master_offset,
            bad_pixels,
        })
    }

    /// Listet alle gespeicherten Belichtungsstufen in der Multi-Exposure Dark Library für (width, height).
    pub fn list_library_for_size(
        dir: impl AsRef<Path>,
        width: usize,
        height: usize,
    ) -> Vec<DarkLibraryEntry> {
        let mut out = Vec::new();
        let lib_dir = Self::library_dir(dir.as_ref());
        let prefix = format!("dark_{width}x{height}_");
        if let Ok(rd) = fs::read_dir(&lib_dir) {
            for ent in rd.flatten() {
                let path = ent.path();
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                if !fname.starts_with(&prefix) || !fname.ends_with(".bin") {
                    continue;
                }
                if let Ok(prof) = Self::load(&path) {
                    if prof.width == width && prof.height == height {
                        out.push(DarkLibraryEntry {
                            path,
                            width: prof.width,
                            height: prof.height,
                            exposure_ms: prof.exposure_ms,
                            method: prof.method,
                            frames_used: prof.frames_used,
                            read_noise_adu: prof.read_noise_adu,
                            static_hp_count: prof.static_hp_count,
                            rts_pixel_count: prof.rts_pixel_count,
                        });
                    }
                }
            }
        }
        out.sort_by_key(|e| e.exposure_ms);
        out
    }

    /// Lädt das exakt passende oder nächstgelegene Master-Dark aus der Library (inkl. V1-Fallback).
    pub fn load_nearest(
        dir: impl AsRef<Path>,
        width: usize,
        height: usize,
        target_exp_ms: u32,
    ) -> Option<Self> {
        let entries = Self::list_library_for_size(dir.as_ref(), width, height);
        if let Some(best) = entries
            .iter()
            .min_by_key(|e| e.exposure_ms.abs_diff(target_exp_ms))
        {
            if let Ok(prof) = Self::load(&best.path) {
                return Some(prof);
            }
        }
        // Fallback auf altes Single-Exposure-Format
        let legacy = Self::legacy_file_path(dir.as_ref(), width, height);
        if legacy.exists() {
            return Self::load(&legacy).ok();
        }
        None
    }
}

/// Erzeugt eine saubere logarithmische Belichtungs-Staffel (z. B. 0.2s, 0.5s, 1.0s, 2.0s, 3.0s).
pub fn build_exposure_schedule(min_exp_s: f64, max_exp_s: f64, steps: usize) -> Vec<f64> {
    let lo = min_exp_s.clamp(0.05, 30.0);
    let hi = max_exp_s.clamp(lo, 30.0);
    let n = steps.clamp(1, 12);
    if n == 1 || (hi - lo).abs() < 1e-3 {
        return vec![(lo * 20.0).round() / 20.0];
    }
    let mut out = Vec::with_capacity(n);
    let ratio = (hi / lo).powf(1.0 / (n - 1) as f64);
    for i in 0..n {
        let raw = lo * ratio.powi(i as i32);
        // Auf sinnvolle 50ms-Schritte runden (oder 100ms ab >= 1.0s)
        let rounded = if raw >= 1.0 {
            (raw * 10.0).round() / 10.0
        } else {
            (raw * 20.0).round() / 20.0
        };
        let clamped = rounded.clamp(0.05, 30.0);
        if out
            .last()
            .map(|&prev: &f64| (prev - clamped).abs() >= 0.025)
            .unwrap_or(true)
        {
            out.push(clamped);
        }
    }
    out
}

/// Multi-Exposure Online-Dark-Kalibrierer (Master-Dark, Sigma-Clipping, BPM-Only & RTS-Blinkpixel).
pub struct SensorDarkCalibrator {
    pub enabled: bool,
    pub method: DarkCaptureMethod,
    pub profile: Option<MasterDarkProfile>,
    pub library_entries: Vec<DarkLibraryEntry>,
    scanning: bool,
    schedule_s: Vec<f64>,
    schedule_idx: usize,
    skip_frames: usize,
    target_frames: usize,
    collected: usize,
    current_exposure_ms: u32,
    width: usize,
    height: usize,
    mean: Vec<f32>,
    m2: Vec<f32>,
    /// Nur für `SigmaClippedMean` genutzt (Zwischenspeicher der Rohframes einer Stufe)
    clip_frames: Vec<Vec<u16>>,
}

impl SensorDarkCalibrator {
    pub fn new() -> Self {
        Self {
            enabled: true,
            method: DarkCaptureMethod::MasterDarkAndBpm,
            profile: None,
            library_entries: Vec::new(),
            scanning: false,
            schedule_s: Vec::new(),
            schedule_idx: 0,
            skip_frames: 0,
            target_frames: 20,
            collected: 0,
            current_exposure_ms: 1000,
            width: 0,
            height: 0,
            mean: Vec::new(),
            m2: Vec::new(),
            clip_frames: Vec::new(),
        }
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning
    }

    pub fn progress(&self) -> (usize, usize) {
        (self.collected, self.target_frames.max(1))
    }

    /// (aktueller_schritt_1basiert, gesamt_schritte, aktuelle_belichtung_s)
    pub fn sequence_progress(&self) -> (usize, usize, f64) {
        let tot = self.schedule_s.len().max(1);
        let idx = (self.schedule_idx + 1).min(tot);
        let exp = self
            .schedule_s
            .get(self.schedule_idx)
            .copied()
            .unwrap_or(self.current_exposure_ms as f64 / 1000.0);
        (idx, tot, exp)
    }

    pub fn has_profile(&self) -> bool {
        self.profile.is_some()
    }

    pub fn refresh_library_list(&mut self, dir: impl AsRef<Path>, width: usize, height: usize) {
        self.library_entries = MasterDarkProfile::list_library_for_size(dir, width, height);
    }

    /// Startet einen Einzel-Dark-Scan auf der aktuellen Belichtungszeit.
    pub fn start_scan(&mut self, target_frames: usize) {
        self.start_library_scan(vec![1.0], target_frames, self.method);
        self.skip_frames = 0; // kein Belichtungswechsel bei Einzel-Scan
    }

    /// Startet eine Multi-Exposure Dark Library Aufnahme über alle Belichtungsstufen in `exposures_s`.
    /// Gibt die erste Belichtungszeit (s) zurück, auf die die Kamera gestellt werden soll.
    pub fn start_library_scan(
        &mut self,
        exposures_s: Vec<f64>,
        frames_per_step: usize,
        method: DarkCaptureMethod,
    ) -> f64 {
        let sched = if exposures_s.is_empty() {
            vec![1.0]
        } else {
            exposures_s
        };
        let first_exp = sched[0];
        self.method = method;
        self.schedule_s = sched;
        self.schedule_idx = 0;
        self.skip_frames = 1; // 1 Übergangsframe nach Belichtungswechsel verwerfen
        self.scanning = true;
        self.target_frames = frames_per_step.clamp(5, 120);
        self.current_exposure_ms = (first_exp * 1000.0).round() as u32;
        self.reset_step_buffers();
        first_exp
    }

    fn reset_step_buffers(&mut self) {
        self.collected = 0;
        self.width = 0;
        self.height = 0;
        self.mean.clear();
        self.m2.clear();
        self.clip_frames.clear();
    }

    pub fn abort_scan(&mut self) {
        self.scanning = false;
        self.schedule_s.clear();
        self.schedule_idx = 0;
        self.reset_step_buffers();
    }

    pub fn clear_profile(&mut self, dir: impl AsRef<Path>) {
        if let Some(ref p) = self.profile {
            let _ = fs::remove_file(MasterDarkProfile::file_path(
                dir.as_ref(),
                p.width,
                p.height,
                p.exposure_ms,
            ));
            let _ = fs::remove_file(MasterDarkProfile::legacy_file_path(
                dir.as_ref(),
                p.width,
                p.height,
            ));
            let (w, h) = (p.width, p.height);
            self.profile = None;
            self.refresh_library_list(dir, w, h);
        } else {
            self.profile = None;
        }
    }

    pub fn delete_library_entry(&mut self, dir: impl AsRef<Path>, path: &Path, width: usize, height: usize) {
        let _ = fs::remove_file(path);
        self.refresh_library_list(dir.as_ref(), width, height);
        if let Some(ref p) = self.profile {
            let active_path = MasterDarkProfile::file_path(dir.as_ref(), p.width, p.height, p.exposure_ms);
            if active_path == path {
                self.profile = MasterDarkProfile::load_nearest(dir, width, height, p.exposure_ms);
            }
        }
    }

    /// Lädt das passende (oder nächstgelegene) Dark-Profil für `(width, height, exposure_s)`.
    pub fn try_load_for_exposure(
        &mut self,
        dir: impl AsRef<Path>,
        width: usize,
        height: usize,
        exposure_s: f64,
    ) -> bool {
        self.refresh_library_list(dir.as_ref(), width, height);
        let exp_ms = (exposure_s * 1000.0).round() as u32;
        if let Some(prof) = MasterDarkProfile::load_nearest(dir, width, height, exp_ms) {
            self.profile = Some(prof);
            return true;
        }
        false
    }

    pub fn try_load_for_size(&mut self, dir: impl AsRef<Path>, width: usize, height: usize) -> bool {
        self.try_load_for_exposure(dir, width, height, 1.0)
    }

    /// Speist einen Dark-Frame (mit Kappe drauf!) ein.
    /// Speichert abgeschlossene Belichtungsstufen direkt in `save_dir` und schaltet bei Multi-Exposure weiter.
    pub fn feed_frame_library(
        &mut self,
        frame: &CameraFrame,
        save_dir: impl AsRef<Path>,
    ) -> DarkFeedResult {
        if !self.scanning {
            return DarkFeedResult::Idle;
        }
        if self.skip_frames > 0 {
            self.skip_frames -= 1;
            return DarkFeedResult::Collecting;
        }

        let n_pix = frame.width * frame.height;
        if self.collected == 0 || self.width != frame.width || self.height != frame.height {
            self.width = frame.width;
            self.height = frame.height;
            self.collected = 0;
            self.mean = vec![0.0_f32; n_pix];
            self.m2 = vec![0.0_f32; n_pix];
            self.clip_frames.clear();
            if self.schedule_s.len() <= 1 {
                self.current_exposure_ms = (frame.exposure_s * 1000.0).round().max(10.0) as u32;
            }
        }

        if self.method == DarkCaptureMethod::SigmaClippedMean {
            self.clip_frames.push(frame.pixels.clone());
        }

        self.collected += 1;
        let inv_n = 1.0 / (self.collected as f32);
        for (i, &px) in frame.pixels.iter().enumerate() {
            let x = px as f32;
            let delta = x - self.mean[i];
            self.mean[i] += delta * inv_n;
            let delta2 = x - self.mean[i];
            self.m2[i] += delta * delta2;
        }

        if self.collected < self.target_frames {
            return DarkFeedResult::Collecting;
        }

        // Aktuelle Belichtungsstufe finalisieren & speichern!
        self.finalize_profile();
        let finished_exp_ms = self.current_exposure_ms;
        if let Some(ref prof) = self.profile {
            let _ = prof.save(save_dir.as_ref());
            self.refresh_library_list(save_dir.as_ref(), prof.width, prof.height);
        }

        self.schedule_idx += 1;
        if self.schedule_idx < self.schedule_s.len() {
            let next_exp = self.schedule_s[self.schedule_idx];
            self.current_exposure_ms = (next_exp * 1000.0).round() as u32;
            self.skip_frames = 1; // 1 Frame nach Belichtungswechsel abwarten
            self.reset_step_buffers();
            DarkFeedResult::AdvanceExposure {
                finished_exp_ms,
                next_exp_s: next_exp,
                step_index: self.schedule_idx + 1,
                total_steps: self.schedule_s.len(),
            }
        } else {
            let completed = self.schedule_s.len().max(1);
            self.scanning = false;
            self.schedule_s.clear();
            self.schedule_idx = 0;
            self.reset_step_buffers();
            DarkFeedResult::FinishedAll {
                completed_steps: completed,
            }
        }
    }

    /// Abwärtskompatible Methode für Einzel-Scans ohne Disk-Save (z. B. Unit-Tests).
    pub fn feed_frame(&mut self, frame: &CameraFrame) -> bool {
        if !self.scanning {
            return false;
        }
        let n_pix = frame.width * frame.height;
        if self.collected == 0 || self.width != frame.width || self.height != frame.height {
            self.width = frame.width;
            self.height = frame.height;
            self.collected = 0;
            self.mean = vec![0.0_f32; n_pix];
            self.m2 = vec![0.0_f32; n_pix];
            self.clip_frames.clear();
            self.current_exposure_ms = (frame.exposure_s * 1000.0).round().max(10.0) as u32;
        }
        if self.method == DarkCaptureMethod::SigmaClippedMean {
            self.clip_frames.push(frame.pixels.clone());
        }
        self.collected += 1;
        let inv_n = 1.0 / (self.collected as f32);
        for (i, &px) in frame.pixels.iter().enumerate() {
            let x = px as f32;
            let delta = x - self.mean[i];
            self.mean[i] += delta * inv_n;
            let delta2 = x - self.mean[i];
            self.m2[i] += delta * delta2;
        }
        if self.collected >= self.target_frames {
            self.finalize_profile();
            self.scanning = false;
            return true;
        }
        false
    }

    fn finalize_profile(&mut self) {
        let n_pix = self.width * self.height;
        if n_pix == 0 || self.collected < 2 {
            return;
        }
        let denom = (self.collected - 1) as f32;

        // Bei Sigma-Clipped Mean: Robustes Median/MAD Sigma-Clipping (PixInsight-Style, wirft Cosmic Rays sicher raus!)
        let mut final_mean = self.mean.clone();
        if self.method == DarkCaptureMethod::SigmaClippedMean && self.clip_frames.len() >= 4 {
            let nf = self.clip_frames.len();
            let mut vals = Vec::with_capacity(nf);
            let mut devs = Vec::with_capacity(nf);
            for i in 0..n_pix {
                vals.clear();
                for f in &self.clip_frames {
                    vals.push(f[i] as f32);
                }
                vals.sort_unstable_by(|a, b| a.total_cmp(b));
                let med = vals[nf / 2];
                devs.clear();
                for &v in &vals {
                    devs.push((v - med).abs());
                }
                devs.sort_unstable_by(|a, b| a.total_cmp(b));
                let mad_sigma = (1.4826 * devs[nf / 2]).max(2.0);
                let lim = 2.5 * mad_sigma;
                let mut sum = 0.0_f32;
                let mut cnt = 0u32;
                for &v in &vals {
                    if (v - med).abs() <= lim {
                        sum += v;
                        cnt += 1;
                    }
                }
                if cnt > 0 {
                    final_mean[i] = sum / cnt as f32;
                }
            }
        }

        // Robuste Schätzung von Basis-Bias & Read-Noise per Stichprobe
        let step = (n_pix / 8192).max(1);
        let mut m_samp = Vec::with_capacity(n_pix / step + 1);
        let mut s_samp = Vec::with_capacity(n_pix / step + 1);
        for i in (0..n_pix).step_by(step) {
            m_samp.push(final_mean[i]);
            s_samp.push((self.m2[i] / denom).max(0.0).sqrt());
        }
        m_samp.sort_unstable_by(|a, b| a.total_cmp(b));
        s_samp.sort_unstable_by(|a, b| a.total_cmp(b));
        let bias_adu = m_samp[m_samp.len() / 2];
        let read_noise_adu = s_samp[s_samp.len() / 2].max(0.25);

        let hp_thresh = bias_adu + (8.0 * read_noise_adu).max(35.0);
        let rts_thresh = (read_noise_adu * 3.8).max(12.0);

        let mut static_hp_count = 0usize;
        let mut rts_pixel_count = 0usize;
        let mut bad_pixels = Vec::new();
        let mut master_offset = vec![0.0_f32; n_pix];

        for y in 0..self.height {
            let row = y * self.width;
            for x in 0..self.width {
                let idx = row + x;
                let m = final_mean[idx];
                let sd = (self.m2[idx] / denom).max(0.0).sqrt();
                master_offset[idx] = if self.method == DarkCaptureMethod::BpmOnly {
                    0.0
                } else {
                    m - bias_adu
                };

                if x > 0 && x + 1 < self.width && y > 0 && y + 1 < self.height {
                    let is_hp = m > hp_thresh;
                    let is_rts = sd > rts_thresh;
                    if is_rts {
                        rts_pixel_count += 1;
                    } else if is_hp {
                        static_hp_count += 1;
                    }
                    if is_hp || is_rts {
                        bad_pixels.push((x, y));
                    }
                }
            }
        }

        self.profile = Some(MasterDarkProfile {
            width: self.width,
            height: self.height,
            exposure_ms: self.current_exposure_ms,
            method: self.method,
            frames_used: self.collected as u32,
            bias_adu,
            read_noise_adu,
            static_hp_count,
            rts_pixel_count,
            master_offset,
            bad_pixels,
        });
    }

    /// Wendet das gelernte Master-Dark (falls nicht `BpmOnly`) + Bad-Pixel-Median (Hotpixel + RTS)
    /// direkt in-place auf jeden eingehenden Live-Frame an.
    pub fn apply(&self, frame: &mut CameraFrame) {
        if !self.enabled {
            return;
        }
        let Some(ref prof) = self.profile else {
            return;
        };
        if prof.width != frame.width || prof.height != frame.height {
            return;
        }

        // 1) Master-Dark-Offset subtrahieren (entfernt Amp-Glow & FPN), außer bei BpmOnly
        if prof.method != DarkCaptureMethod::BpmOnly {
            let max_v = frame.max_adu.min(u16::MAX as u32) as f32;
            for (px, &off) in frame.pixels.iter_mut().zip(prof.master_offset.iter()) {
                let v = (*px as f32 - off).clamp(0.0, max_v);
                *px = v.round() as u16;
            }
        }

        // 2) Alle statischen Hotpixel & flackernden RTS-Blinkpixel durch 8-Nachbar-Median ersetzen
        let w = frame.width;
        let h = frame.height;
        let mut neigh = [0u16; 8];
        for &(x, y) in &prof.bad_pixels {
            if x == 0 || y == 0 || x + 1 >= w || y + 1 >= h {
                continue;
            }
            neigh[0] = frame.pixels[(y - 1) * w + (x - 1)];
            neigh[1] = frame.pixels[(y - 1) * w + x];
            neigh[2] = frame.pixels[(y - 1) * w + (x + 1)];
            neigh[3] = frame.pixels[y * w + (x - 1)];
            neigh[4] = frame.pixels[y * w + (x + 1)];
            neigh[5] = frame.pixels[(y + 1) * w + (x - 1)];
            neigh[6] = frame.pixels[(y + 1) * w + x];
            neigh[7] = frame.pixels[(y + 1) * w + (x + 1)];
            neigh.sort_unstable();
            frame.pixels[y * w + x] = ((neigh[3] as u32 + neigh[4] as u32) / 2) as u16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn dark_calibrator_detects_static_hotpixel_and_blinking_rts_pixel() {
        let mut cal = SensorDarkCalibrator::new();
        cal.start_scan(16);
        let w = 32usize;
        let h = 32usize;

        for i in 0..16u64 {
            let mut pixels = vec![100u16; w * h];
            // Leichter Amp-Glow in Ecke + statisches Hotpixel bei (10,10) + RTS-Blinkpixel bei (20,20)
            pixels[10 * w + 10] = 950;
            pixels[20 * w + 20] = if i % 2 == 0 { 100 } else { 320 };
            let frame = CameraFrame {
                frame_id: i,
                width: w,
                height: h,
                max_adu: 4095,
                pixels,
                exposure_s: 1.0,
                readout_ms: 1.0,
                captured_at: Instant::now(),
            };
            let done = cal.feed_frame(&frame);
            if i == 15 {
                assert!(done);
            }
        }

        let prof = cal.profile.as_ref().expect("Profil muss existieren");
        assert!(prof.static_hp_count >= 1);
        assert!(prof.rts_pixel_count >= 1);
        assert!(prof.bad_pixels.contains(&(10, 10)));
        assert!(prof.bad_pixels.contains(&(20, 20)));

        // Anwendung muss beide Defektpixel sauber auf den Hintergrund (~100 ADU) zurücksetzen
        let mut test_frame = CameraFrame {
            frame_id: 99,
            width: w,
            height: h,
            max_adu: 4095,
            pixels: vec![100u16; w * h],
            exposure_s: 1.0,
            readout_ms: 1.0,
            captured_at: Instant::now(),
        };
        test_frame.pixels[10 * w + 10] = 950;
        test_frame.pixels[20 * w + 20] = 320;
        cal.apply(&mut test_frame);
        assert!((test_frame.pixels[10 * w + 10] as i32 - 100).abs() <= 2);
        assert!((test_frame.pixels[20 * w + 20] as i32 - 100).abs() <= 2);
    }

    #[test]
    fn multi_exposure_library_and_sigma_clip_rejects_cosmic_ray() {
        let dir = std::env::temp_dir().join("argus_multi_dark_test");
        let _ = fs::remove_dir_all(&dir);
        let sched = build_exposure_schedule(0.2, 2.0, 3);
        assert_eq!(sched.len(), 3);

        let mut cal = SensorDarkCalibrator::new();
        let w = 16usize;
        let h = 16usize;
        let first = cal.start_library_scan(vec![0.5, 2.0], 6, DarkCaptureMethod::SigmaClippedMean);
        assert!((first - 0.5).abs() < 1e-6);

        // Stufe 1 (0.5s): 1 skip + 6 Frames mit 1 Cosmic-Ray-Ausreißer bei (5,5)
        let mut advanced = false;
        for i in 0..7u64 {
            let mut pixels = vec![120u16; w * h];
            if i == 3 {
                pixels[5 * w + 5] = 4000; // Cosmic Ray in einem einzigen Frame!
            }
            let f = CameraFrame {
                frame_id: i,
                width: w,
                height: h,
                max_adu: 4095,
                pixels,
                exposure_s: 0.5,
                readout_ms: 1.0,
                captured_at: Instant::now(),
            };
            if let DarkFeedResult::AdvanceExposure { next_exp_s, .. } =
                cal.feed_frame_library(&f, &dir)
            {
                assert!((next_exp_s - 2.0).abs() < 1e-6);
                advanced = true;
            }
        }
        assert!(advanced);
        // Sigma-Clipping muss den einzelnen Cosmic-Ray bei (5,5) aus dem Master-Offset geworfen haben!
        let p500 = MasterDarkProfile::load_nearest(&dir, w, h, 500).unwrap();
        assert_eq!(p500.exposure_ms, 500);
        assert!(p500.master_offset[5 * w + 5].abs() < 5.0);

        // Stufe 2 (2.0s): 1 skip + 6 Frames
        let mut finished = false;
        for i in 0..7u64 {
            let f = CameraFrame {
                frame_id: 20 + i,
                width: w,
                height: h,
                max_adu: 4095,
                pixels: vec![130u16; w * h],
                exposure_s: 2.0,
                readout_ms: 1.0,
                captured_at: Instant::now(),
            };
            if let DarkFeedResult::FinishedAll { completed_steps } =
                cal.feed_frame_library(&f, &dir)
            {
                assert_eq!(completed_steps, 2);
                finished = true;
            }
        }
        assert!(finished);

        // Nearest-Lookup für 1.8s muss 2000ms wählen, für 0.7s muss 500ms wählen
        assert_eq!(
            MasterDarkProfile::load_nearest(&dir, w, h, 1800)
                .unwrap()
                .exposure_ms,
            2000
        );
        assert_eq!(
            MasterDarkProfile::load_nearest(&dir, w, h, 700)
                .unwrap()
                .exposure_ms,
            500
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
