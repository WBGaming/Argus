use crate::hardware::CameraFrame;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const DARK_MAGIC_V1: &[u8; 8] = b"ARGUSDK1";
const DARK_MAGIC_V2: &[u8; 8] = b"ARGUSDK2";
/// V3 = V2 + Gain (i32, `GAIN_UNKNOWN` = unbekannt) direkt nach dem V2-Header.
const DARK_MAGIC_V3: &[u8; 8] = b"ARGUSDK3";
const GAIN_UNKNOWN: i32 = i32::MIN;
const HEADER_V3_LEN: usize = 52;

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
    /// Gain bei der Aufnahme (`None` = alte Datei ohne Gain-Angabe).
    pub gain: Option<i32>,
    pub bias_adu: f32,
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
    /// Aktuelle Stufe fertig & gespeichert -> Kamera auf neue Belichtungszeit (und ggf. Gain) umschalten!
    AdvanceExposure {
        finished_exp_ms: u32,
        next_exp_s: f64,
        /// Gain der nächsten Stufe (`None` = Gain nicht ändern).
        next_gain: Option<i32>,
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
    /// Gain bei der Aufnahme (`None` = alte Datei ohne Gain-Angabe).
    pub gain: Option<i32>,
    /// Gesetzt, wenn das Profil nicht aufgenommen, sondern aus einem feineren Binning abgeleitet wurde
    /// (nur im Speicher, wird nie gespeichert).
    pub derived: Option<DerivedBin>,
}

/// Herkunft eines abgeleiteten Darks: `factor`×`factor` Pixel des Quell-Darks zusammengefasst.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerivedBin {
    pub factor: usize,
    /// `true`: die Kamera summiert beim Binning, `false`: sie mittelt.
    pub summed: bool,
}

/// Ergebnis der Dark-Auswahl für die aktuellen Kamera-Einstellungen.
#[derive(Debug, Clone)]
pub struct DarkChoice {
    pub entry: DarkLibraryEntry,
    /// 1 = gleiche Bildgröße, 2..4 = wird aus dem feineren Dark abgeleitet.
    pub bin_factor: usize,
    /// Betrag der Gain-Abweichung (`None`, wenn ein Gain unbekannt ist).
    pub gain_delta: Option<i32>,
    /// Gain innerhalb der Toleranz (oder unbekannt).
    pub within_tolerance: bool,
}

/// Wählt das beste Dark für Bildgröße, Gain und Belichtung.
///
/// Reihenfolge: Gain innerhalb der Toleranz vor außerhalb, dann nächste Belichtung, dann gleiche
/// Bildgröße vor abgeleitet, dann kleinste Gain-Abweichung. Abgeleitet wird aus Darks, deren
/// Bildgröße geteilt durch 2, 3 oder 4 (abgerundet, Treiber runden die Breite auf Vielfache von 8)
/// die aktuelle Größe ergibt.
pub fn choose_dark(
    entries: &[DarkLibraryEntry],
    width: usize,
    height: usize,
    gain: Option<i32>,
    exposure_ms: u32,
    gain_tolerance: i32,
) -> Option<DarkChoice> {
    let bin_factor = |e: &DarkLibraryEntry| -> Option<usize> {
        if e.width == width && e.height == height {
            return Some(1);
        }
        (2..=4).find(|&k| {
            let (bw, bh) = (e.width / k, e.height / k);
            bw >= width && bw - width <= 7 && bh >= height && bh - height <= 7
        })
    };
    entries
        .iter()
        .filter_map(|e| {
            let k = bin_factor(e)?;
            let gain_delta = match (e.gain, gain) {
                (Some(a), Some(b)) => Some((a - b).abs()),
                _ => None,
            };
            let within_tolerance = gain_delta.is_none_or(|d| d <= gain_tolerance.max(0));
            Some(DarkChoice { entry: e.clone(), bin_factor: k, gain_delta, within_tolerance })
        })
        .min_by_key(|c| {
            let exp_diff = ((c.entry.exposure_ms.max(1) as f64 / exposure_ms.max(1) as f64).ln().abs()
                * 1000.0) as u32;
            (!c.within_tolerance, exp_diff, c.bin_factor != 1, c.gain_delta.unwrap_or(0))
        })
}

impl MasterDarkProfile {
    pub fn library_dir(dir: impl AsRef<Path>) -> PathBuf {
        dir.as_ref().join("darks")
    }

    pub fn file_path(
        dir: impl AsRef<Path>,
        width: usize,
        height: usize,
        exposure_ms: u32,
        gain: Option<i32>,
    ) -> PathBuf {
        let name = match gain {
            Some(g) => format!("dark_{width}x{height}_{exposure_ms}ms_g{g}.bin"),
            None => format!("dark_{width}x{height}_{exposure_ms}ms.bin"),
        };
        Self::library_dir(dir).join(name)
    }

    /// Fasst `factor`×`factor` Pixel zusammen (Mittel oder Summe, wie die Kamera beim Binning).
    /// Der Master-Offset ist relativ zum Bias und addiert sich linear; Hotpixel landen bei
    /// `(x / factor, y / factor)`.
    pub fn derive_binned(&self, factor: usize, width: usize, height: usize, summed: bool) -> Self {
        let k = factor.max(1);
        let scale = if summed { 1.0 } else { 1.0 / (k * k) as f32 };
        let mut master_offset = vec![0.0_f32; width * height];
        if !self.master_offset.is_empty() {
            for y in 0..height {
                for x in 0..width {
                    let mut acc = 0.0_f32;
                    for dy in 0..k {
                        let row = (y * k + dy).min(self.height - 1) * self.width;
                        for dx in 0..k {
                            acc += self.master_offset[row + (x * k + dx).min(self.width - 1)];
                        }
                    }
                    master_offset[y * width + x] = acc * scale;
                }
            }
        }
        let mut bad_pixels: Vec<(usize, usize)> = self
            .bad_pixels
            .iter()
            .map(|&(x, y)| (x / k, y / k))
            .filter(|&(x, y)| x > 0 && y > 0 && x + 1 < width && y + 1 < height)
            .collect();
        bad_pixels.sort_unstable();
        bad_pixels.dedup();
        let n = (k * k) as f32;
        Self {
            width,
            height,
            exposure_ms: self.exposure_ms,
            method: self.method,
            frames_used: self.frames_used,
            bias_adu: if summed { self.bias_adu * n } else { self.bias_adu },
            read_noise_adu: if summed { self.read_noise_adu * k as f32 } else { self.read_noise_adu / k as f32 },
            static_hp_count: bad_pixels.len().min(self.static_hp_count),
            rts_pixel_count: self.rts_pixel_count,
            master_offset,
            bad_pixels,
            gain: self.gain,
            derived: Some(DerivedBin { factor: k, summed }),
        }
    }

    pub fn save(&self, dir: impl AsRef<Path>) -> Result<PathBuf> {
        let lib_dir = Self::library_dir(dir.as_ref());
        fs::create_dir_all(&lib_dir)?;
        let path = Self::file_path(dir.as_ref(), self.width, self.height, self.exposure_ms, self.gain);
        let mut buf = Vec::with_capacity(
            HEADER_V3_LEN + self.bad_pixels.len() * 8 + self.master_offset.len() * 4,
        );
        buf.extend_from_slice(DARK_MAGIC_V3);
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
        buf.extend_from_slice(&self.gain.unwrap_or(GAIN_UNKNOWN).to_le_bytes());
        for &(x, y) in &self.bad_pixels {
            buf.extend_from_slice(&(x as u32).to_le_bytes());
            buf.extend_from_slice(&(y as u32).to_le_bytes());
        }
        for &v in &self.master_offset {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        fs::write(&path, buf).with_context(|| {
            crate::ui::i18n::l10n!("Could not save dark profile: {}", "Konnte Dark-Profil nicht speichern: {}", path.display())
        })?;
        Ok(path)
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let raw = fs::read(path.as_ref())?;
        let h = DarkHeader::parse(&raw)?;
        let rd_u32 = |off: usize| -> u32 {
            u32::from_le_bytes(raw[off..off + 4].try_into().unwrap())
        };
        let rd_f32 = |off: usize| -> f32 {
            f32::from_le_bytes(raw[off..off + 4].try_into().unwrap())
        };
        let DarkHeader {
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
            gain,
        } = h;

        let n_pix = width.saturating_mul(height);
        let expect_bytes = header_len + bad_len * 8 + n_pix * 4;
        if raw.len() < expect_bytes {
            bail!("{}", crate::ui::i18n::t("Dark file incomplete", "Dark-Datei unvollständig"));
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
            gain,
            derived: None,
        })
    }

    /// Listet alle Darks der Library (alle Bildgrößen und Gains). Liest nur die Dateiköpfe.
    pub fn list_library(dir: impl AsRef<Path>) -> Vec<DarkLibraryEntry> {
        let mut out = Vec::new();
        // Library-Ordner plus altes Einzel-Dark-Format (V1) direkt im Datenordner
        let dirs = [Self::library_dir(dir.as_ref()), dir.as_ref().to_path_buf()];
        for rd in dirs.iter().filter_map(|d| fs::read_dir(d).ok()) {
            for ent in rd.flatten() {
                let path = ent.path();
                let is_dark = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("dark_") && n.ends_with(".bin"));
                if !is_dark {
                    continue;
                }
                let Ok(h) = DarkHeader::read(&path) else {
                    continue;
                };
                out.push(DarkLibraryEntry {
                    path,
                    width: h.width,
                    height: h.height,
                    exposure_ms: h.exposure_ms,
                    gain: h.gain,
                    bias_adu: h.bias_adu,
                    method: h.method,
                    frames_used: h.frames_used,
                    read_noise_adu: h.read_noise_adu,
                    static_hp_count: h.static_hp_count,
                    rts_pixel_count: h.rts_pixel_count,
                });
            }
        }
        out.sort_by_key(|e| (std::cmp::Reverse(e.width), e.gain.unwrap_or(GAIN_UNKNOWN), e.exposure_ms));
        out
    }
}

/// Ergebnis der Prüfung "Ist die Kappe wirklich drauf?" für ein Bild der Dark-Aufnahme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CapCheck {
    /// Erkannte Sterne mit echter Sternscheibe (Hotpixel zählen nicht).
    pub stars: usize,
    /// Bildmedian über der halben Vollaussteuerung (Tageslicht, Lampe, offene Optik).
    pub too_bright: bool,
}

impl CapCheck {
    /// Ab 3 Sternen oder bei sehr hellem Bild ist die Optik vermutlich offen.
    pub fn looks_open(&self) -> bool {
        self.stars >= 3 || self.too_bright
    }
}

/// Prüft ein Bild der Dark-Aufnahme auf Sterne. Einzelne Hotpixel lehnt schon der Detektor ab
/// (er verlangt helle Nachbarn); zusätzlich muss ein Treffer mindestens 3 Pixel über halber
/// Höhe haben, damit auch Hotpixel-Paare oder Übersprechen nicht als Stern zählen.
pub fn cap_check_frame(frame: &CameraFrame) -> CapCheck {
    let (w, h) = (frame.width, frame.height);
    let step = (frame.pixels.len() / 4096).max(1);
    let mut sample: Vec<u16> = frame.pixels.iter().step_by(step).copied().collect();
    let median = if sample.is_empty() {
        0.0
    } else {
        let mid = sample.len() / 2;
        *sample.select_nth_unstable(mid).1 as f32
    };
    let too_bright = median > frame.max_adu as f32 * 0.5;

    let stars = crate::vision::detector::detect_stars(frame, 24)
        .iter()
        .filter(|s| {
            let (cx, cy) = (s.x.round() as isize, s.y.round() as isize);
            let mut peak = 0.0_f32;
            let mut vals = Vec::with_capacity(49);
            for dy in -3..=3 {
                for dx in -3..=3 {
                    let (x, y) = (cx + dx, cy + dy);
                    if x < 0 || y < 0 || x >= w as isize || y >= h as isize {
                        continue;
                    }
                    let v = frame.pixels[y as usize * w + x as usize] as f32;
                    peak = peak.max(v);
                    vals.push(v);
                }
            }
            let half = median + 0.5 * (peak - median);
            vals.iter().filter(|&&v| v >= half).count() >= 3
        })
        .count();
    CapCheck { stars, too_bright }
}

/// Kopf einer Dark-Datei (V1, V2, V3).
struct DarkHeader {
    width: usize,
    height: usize,
    exposure_ms: u32,
    method: DarkCaptureMethod,
    frames_used: u32,
    bias_adu: f32,
    read_noise_adu: f32,
    static_hp_count: usize,
    rts_pixel_count: usize,
    bad_len: usize,
    header_len: usize,
    gain: Option<i32>,
}

impl DarkHeader {
    /// Liest nur den Dateikopf (für die Library-Liste, ohne die Pixeldaten zu laden).
    fn read(path: &Path) -> Result<Self> {
        use std::io::Read;
        let mut buf = vec![0u8; HEADER_V3_LEN];
        let mut f = fs::File::open(path)?;
        let n = f.read(&mut buf)?;
        buf.truncate(n);
        Self::parse(&buf)
    }

    fn parse(raw: &[u8]) -> Result<Self> {
        if raw.len() < 40 {
            bail!("{}", crate::ui::i18n::t("Dark file too short", "Dark-Datei zu kurz"));
        }
        let rd_u32 = |off: usize| u32::from_le_bytes(raw[off..off + 4].try_into().unwrap());
        let rd_f32 = |off: usize| f32::from_le_bytes(raw[off..off + 4].try_into().unwrap());
        let magic = &raw[0..8];
        if magic == DARK_MAGIC_V2 || magic == DARK_MAGIC_V3 {
            let v3 = magic == DARK_MAGIC_V3;
            let need = if v3 { HEADER_V3_LEN } else { 48 };
            if raw.len() < need {
                bail!("{}", crate::ui::i18n::t("Dark header incomplete", "Dark-Header unvollständig"));
            }
            let gain = if v3 {
                Some(i32::from_le_bytes(raw[48..52].try_into().unwrap())).filter(|&g| g != GAIN_UNKNOWN)
            } else {
                None
            };
            Ok(Self {
                width: rd_u32(8) as usize,
                height: rd_u32(12) as usize,
                exposure_ms: rd_u32(16),
                method: DarkCaptureMethod::from_u8(rd_u32(20) as u8),
                frames_used: rd_u32(24),
                bias_adu: rd_f32(28),
                read_noise_adu: rd_f32(32),
                static_hp_count: rd_u32(36) as usize,
                rts_pixel_count: rd_u32(40) as usize,
                bad_len: rd_u32(44) as usize,
                header_len: need,
                gain,
            })
        } else if magic == DARK_MAGIC_V1 {
            Ok(Self {
                width: rd_u32(8) as usize,
                height: rd_u32(12) as usize,
                exposure_ms: 1000,
                method: DarkCaptureMethod::MasterDarkAndBpm,
                frames_used: rd_u32(16),
                bias_adu: rd_f32(20),
                read_noise_adu: rd_f32(24),
                static_hp_count: rd_u32(28) as usize,
                rts_pixel_count: rd_u32(32) as usize,
                bad_len: rd_u32(36) as usize,
                header_len: 40,
                gain: None,
            })
        } else {
            bail!("{}", crate::ui::i18n::t("Invalid Argus dark file format", "Ungültiges Argus Dark-Dateiformat"));
        }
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
    /// Aufnahmeplan: (Gain, Belichtung in s). Gain `None` = aktuellen Kamera-Gain nicht ändern.
    schedule: Vec<(Option<i32>, f64)>,
    schedule_idx: usize,
    skip_frames: usize,
    target_frames: usize,
    collected: usize,
    current_exposure_ms: u32,
    current_gain: Option<i32>,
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
            schedule: Vec::new(),
            schedule_idx: 0,
            skip_frames: 0,
            target_frames: 20,
            collected: 0,
            current_exposure_ms: 1000,
            current_gain: None,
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
        let tot = self.schedule.len().max(1);
        let idx = (self.schedule_idx + 1).min(tot);
        let exp = self
            .schedule
            .get(self.schedule_idx)
            .map(|s| s.1)
            .unwrap_or(self.current_exposure_ms as f64 / 1000.0);
        (idx, tot, exp)
    }

    /// Gain der laufenden Aufnahmestufe (`None` = unverändert / unbekannt).
    pub fn current_step_gain(&self) -> Option<i32> {
        self.current_gain
    }

    pub fn has_profile(&self) -> bool {
        self.profile.is_some()
    }

    /// Ist ein Profil geladen, aktiv und passt es zur Bildgröße? Nur dann wirkt `apply`.
    pub fn applies_to(&self, width: usize, height: usize) -> bool {
        self.enabled
            && self
                .profile
                .as_ref()
                .is_some_and(|p| p.width == width && p.height == height)
    }

    /// Heap in Bytes: (aktives Master-Dark inkl. Bad-Pixel-Liste, Scan-Puffer, Bibliotheksliste).
    pub fn heap_bytes(&self) -> (u64, u64, u64) {
        use crate::memstat::vec_bytes;
        let profile = self
            .profile
            .as_ref()
            .map(|p| vec_bytes(&p.master_offset) + vec_bytes(&p.bad_pixels))
            .unwrap_or(0);
        let scan = vec_bytes(&self.mean)
            + vec_bytes(&self.m2)
            + vec_bytes(&self.clip_frames)
            + self.clip_frames.iter().map(vec_bytes).sum::<u64>();
        (profile, scan, vec_bytes(&self.library_entries))
    }

    pub fn refresh_library_list(&mut self, dir: impl AsRef<Path>) {
        self.library_entries = MasterDarkProfile::list_library(dir);
    }

    /// Lädt das gewählte Dark und leitet es bei Bedarf auf die aktuelle Bildgröße ab.
    pub fn load_choice(
        &mut self,
        choice: &DarkChoice,
        width: usize,
        height: usize,
        summed: bool,
    ) -> Result<()> {
        let prof = MasterDarkProfile::load(&choice.entry.path)?;
        self.profile = Some(if choice.bin_factor > 1 {
            prof.derive_binned(choice.bin_factor, width, height, summed)
        } else {
            prof
        });
        Ok(())
    }

    /// Startet einen Einzel-Dark-Scan auf der aktuellen Belichtungszeit (nur für Unit-Tests).
    #[cfg(test)]
    pub fn start_scan(&mut self, target_frames: usize) {
        self.start_library_scan(vec![1.0], &[], target_frames, self.method);
        self.skip_frames = 0; // kein Belichtungswechsel bei Einzel-Scan
    }

    /// Startet eine Dark-Library-Aufnahme für alle Kombinationen aus `gains` × `exposures_s`
    /// (Gain-weise sortiert, damit die Kamera den Gain möglichst selten wechselt). Leere `gains` =
    /// aktueller Kamera-Gain. Gibt (Gain, Belichtung) der ersten Stufe zurück.
    pub fn start_library_scan(
        &mut self,
        exposures_s: Vec<f64>,
        gains: &[i32],
        frames_per_step: usize,
        method: DarkCaptureMethod,
    ) -> (Option<i32>, f64) {
        let exps = if exposures_s.is_empty() {
            vec![1.0]
        } else {
            exposures_s
        };
        let gain_list: Vec<Option<i32>> = if gains.is_empty() {
            vec![None]
        } else {
            gains.iter().copied().map(Some).collect()
        };
        let sched: Vec<(Option<i32>, f64)> = gain_list
            .iter()
            .flat_map(|&g| exps.iter().map(move |&e| (g, e)))
            .collect();
        let (first_gain, first_exp) = sched[0];
        self.method = method;
        self.schedule = sched;
        self.schedule_idx = 0;
        self.skip_frames = 1; // 1 Übergangsframe nach Belichtungswechsel verwerfen
        self.scanning = true;
        self.target_frames = frames_per_step.clamp(5, 120);
        self.current_exposure_ms = (first_exp * 1000.0).round() as u32;
        self.current_gain = first_gain;
        self.skip_frames = if first_gain.is_some() { 2 } else { 1 };
        self.reset_step_buffers();
        (first_gain, first_exp)
    }



    fn reset_step_buffers(&mut self) {
        self.collected = 0;
        self.width = 0;
        self.height = 0;
        // Speicher wirklich freigeben (`clear` behielte die Kapazität): die nächste Stufe legt die
        // Puffer ohnehin neu an, und nach dem Scan sollen keine ~12 MB Akkumulatoren liegen bleiben.
        self.mean = Vec::new();
        self.m2 = Vec::new();
        self.clip_frames = Vec::new();
    }

    pub fn abort_scan(&mut self) {
        self.scanning = false;
        self.schedule.clear();
        self.schedule_idx = 0;
        self.reset_step_buffers();
    }

    /// Löscht einen Library-Eintrag. War er das aktive Dark (oder dessen Quelle), wird das Profil
    /// verworfen; die App wählt beim nächsten Bild neu.
    pub fn delete_library_entry(&mut self, dir: impl AsRef<Path>, path: &Path) {
        let _ = fs::remove_file(path);
        self.refresh_library_list(dir.as_ref());
        self.profile = None;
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
            if self.schedule.len() <= 1 {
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
        }
        self.refresh_library_list(save_dir.as_ref());

        self.schedule_idx += 1;
        if self.schedule_idx < self.schedule.len() {
            let (next_gain, next_exp) = self.schedule[self.schedule_idx];
            let gain_changed = next_gain.is_some() && next_gain != self.current_gain;
            self.current_exposure_ms = (next_exp * 1000.0).round() as u32;
            self.current_gain = next_gain.or(self.current_gain);
            // Nach Belichtungswechsel 1 Bild verwerfen, nach Gain-Wechsel 2 (ein Bild kann noch
            // mit dem alten Gain belichtet worden sein).
            self.skip_frames = if gain_changed { 2 } else { 1 };
            self.reset_step_buffers();
            DarkFeedResult::AdvanceExposure {
                finished_exp_ms,
                next_exp_s: next_exp,
                next_gain: if gain_changed { next_gain } else { None },
                step_index: self.schedule_idx + 1,
                total_steps: self.schedule.len(),
            }
        } else {
            let completed = self.schedule.len().max(1);
            self.scanning = false;
            self.schedule.clear();
            self.schedule_idx = 0;
            self.reset_step_buffers();
            DarkFeedResult::FinishedAll {
                completed_steps: completed,
            }
        }
    }

    /// Einzel-Scan ohne Disk-Save, nur für Unit-Tests.
    #[cfg(test)]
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
            gain: self.current_gain,
            derived: None,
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
                // v >= 0: +0.5 und abschneiden rundet wie round(), lässt sich aber vektorisieren
                // (round() ist ein Funktionsaufruf pro Pixel und kostete ein Vielfaches)
                *px = (v + 0.5) as u16;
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
        let (first_gain, first) =
            cal.start_library_scan(vec![0.5, 2.0], &[], 6, DarkCaptureMethod::SigmaClippedMean);
        assert!(first_gain.is_none());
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
        let p500 = pick(&dir, w, h, None, 500);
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
        assert_eq!(pick(&dir, w, h, None, 1800).exposure_ms, 2000);
        assert_eq!(pick(&dir, w, h, None, 700).exposure_ms, 500);
        let _ = fs::remove_dir_all(&dir);
    }

    fn pick(dir: &Path, w: usize, h: usize, gain: Option<i32>, exp_ms: u32) -> MasterDarkProfile {
        let entries = MasterDarkProfile::list_library(dir);
        let c = choose_dark(&entries, w, h, gain, exp_ms, 50).expect("no dark");
        MasterDarkProfile::load(&c.entry.path).unwrap()
    }

    /// Dark-Frame mit Amp-Glow-Gradient von links nach rechts und Hotpixel bei (9, 5).
    fn glow_frame(id: u64, w: usize, h: usize, glow: f32) -> CameraFrame {
        let mut pixels = vec![0u16; w * h];
        for y in 0..h {
            for x in 0..w {
                pixels[y * w + x] = (100.0 + glow * x as f32) as u16;
            }
        }
        pixels[5 * w + 9] = 3000;
        CameraFrame {
            frame_id: id,
            width: w,
            height: h,
            max_adu: 4095,
            pixels,
            exposure_s: 1.0,
            readout_ms: 1.0,
            captured_at: Instant::now(),
        }
    }

    #[test]
    fn gain_aware_library_tolerance_and_binned_derivation() {
        let dir = std::env::temp_dir().join("argus_dark_gain_test");
        let _ = fs::remove_dir_all(&dir);
        let (w, h) = (32usize, 16usize);
        let mut cal = SensorDarkCalibrator::new();
        let (g0, _) = cal.start_library_scan(vec![1.0], &[100, 300], 5, DarkCaptureMethod::MasterDarkAndBpm);
        assert_eq!(g0, Some(100));
        let mut gain_switches = Vec::new();
        let mut finished = false;
        for i in 0..20u64 {
            // Gain 300 erzeugt dreimal so viel Amp-Glow
            let glow = if cal.current_step_gain() == Some(300) { 3.0 } else { 1.0 };
            match cal.feed_frame_library(&glow_frame(i, w, h, glow), &dir) {
                DarkFeedResult::AdvanceExposure { next_gain, .. } => gain_switches.push(next_gain),
                DarkFeedResult::FinishedAll { completed_steps } => {
                    assert_eq!(completed_steps, 2);
                    finished = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(finished);
        assert_eq!(gain_switches, vec![Some(300)]);
        let entries = MasterDarkProfile::list_library(&dir);
        let mut gains: Vec<Option<i32>> = entries.iter().map(|e| e.gain).collect();
        gains.sort();
        assert_eq!(gains, vec![Some(100), Some(300)]);
        assert!(entries.iter().all(|e| e.path.to_string_lossy().contains("_g")));

        // Toleranz: Gain 140 nimmt das Gain-100-Dark, Gain 200 liegt außerhalb von ±50.
        let c = choose_dark(&entries, w, h, Some(140), 1000, 50).unwrap();
        assert_eq!((c.entry.gain, c.within_tolerance, c.bin_factor), (Some(100), true, 1));
        let c = choose_dark(&entries, w, h, Some(200), 1000, 50).unwrap();
        assert!(!c.within_tolerance);
        assert_eq!(c.gain_delta, Some(100));

        // Bin 2 (Treiber rundet die Breite auf Vielfache von 8): aus Bin 1 ableiten, gemittelt.
        let (w2, h2) = (16usize, 8usize);
        let c = choose_dark(&entries, w2, h2, Some(300), 1000, 50).unwrap();
        assert_eq!((c.entry.gain, c.bin_factor), (Some(300), 2));
        cal.load_choice(&c, w2, h2, false).unwrap();
        assert!(cal.applies_to(w2, h2));
        let prof = cal.profile.as_ref().unwrap();
        assert_eq!(prof.derived, Some(DerivedBin { factor: 2, summed: false }));
        // Gradient 3 ADU/px bei Bin 1 -> 6 ADU pro Bin-2-Pixel, Mittel aus x=2,3 bzw. x=4,5 usw.
        let d = prof.master_offset[2 * w2 + 3] - prof.master_offset[2 * w2 + 2];
        assert!((d - 6.0).abs() < 0.5, "gradient {d}");
        assert!(prof.bad_pixels.contains(&(4, 2)), "{:?}", prof.bad_pixels);

        // Summierende Kamera: viermal der Offset des gemittelten.
        cal.load_choice(&c, w2, h2, true).unwrap();
        let ds = cal.profile.as_ref().unwrap().master_offset[2 * w2 + 3]
            - cal.profile.as_ref().unwrap().master_offset[2 * w2 + 2];
        assert!((ds - 24.0).abs() < 2.0, "summed gradient {ds}");

        // Keine passende Größe (z. B. Bin 3 einer ganz anderen Kamera)
        assert!(choose_dark(&entries, 50, 50, Some(100), 1000, 50).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_v2_dark_without_gain_still_loads() {
        let dir = std::env::temp_dir().join("argus_dark_v2_test");
        let _ = fs::remove_dir_all(&dir);
        let (w, h) = (16usize, 8usize);
        let mut cal = SensorDarkCalibrator::new();
        cal.start_library_scan(vec![1.0], &[], 5, DarkCaptureMethod::MasterDarkAndBpm);
        for i in 0..6u64 {
            cal.feed_frame_library(&glow_frame(i, w, h, 1.0), &dir);
        }
        // Als V2-Datei umschreiben (ohne Gain-Feld, alter Dateiname)
        let entries = MasterDarkProfile::list_library(&dir);
        assert_eq!(entries.len(), 1);
        let mut raw = fs::read(&entries[0].path).unwrap();
        raw[0..8].copy_from_slice(DARK_MAGIC_V2);
        raw.drain(48..52);
        fs::remove_file(&entries[0].path).unwrap();
        let legacy = MasterDarkProfile::library_dir(&dir).join(format!("dark_{w}x{h}_1000ms.bin"));
        fs::write(&legacy, raw).unwrap();

        let entries = MasterDarkProfile::list_library(&dir);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].gain, None);
        // Unbekannter Gain gilt als passend
        let c = choose_dark(&entries, w, h, Some(250), 1000, 50).unwrap();
        assert!(c.within_tolerance);
        let p = MasterDarkProfile::load(&legacy).unwrap();
        assert_eq!((p.width, p.height, p.gain), (w, h, None));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Rauschbild mit festem Muster (deterministisch) als Grundlage.
    fn noise_frame(w: usize, h: usize, seed: u64) -> CameraFrame {
        let mut st = seed;
        let pixels = (0..w * h)
            .map(|_| {
                st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (800 + ((st >> 33) % 40) as u16) as u16
            })
            .collect();
        CameraFrame {
            frame_id: seed,
            width: w,
            height: h,
            max_adu: 65535,
            pixels,
            exposure_s: 1.0,
            readout_ms: 1.0,
            captured_at: Instant::now(),
        }
    }

    #[test]
    fn cap_check_ignores_hot_pixels_but_finds_stars() {
        let (w, h) = (200usize, 150usize);
        // Dark mit Kappe: Rauschen, 30 einzelne Hotpixel und ein Hotpixel-Paar
        let mut dark = noise_frame(w, h, 1);
        for i in 0..30 {
            let (x, y) = (40 + (i * 37) % 120, 40 + (i * 53) % 70);
            dark.pixels[y * w + x] = 20000;
        }
        dark.pixels[60 * w + 60] = 15000;
        dark.pixels[60 * w + 61] = 15000;
        let c = cap_check_frame(&dark);
        assert!(!c.looks_open(), "{c:?}");

        // Gleiches Bild mit 5 Gauß-Sternen (FWHM ~2,4 px)
        let mut sky = dark.clone();
        for (k, &(sx, sy)) in [(50.0, 50.0), (90.0, 70.0), (130.0, 55.0), (70.0, 100.0), (150.0, 95.0)]
            .iter()
            .enumerate()
        {
            let amp = 3000.0 + 500.0 * k as f32;
            for y in 0..h {
                for x in 0..w {
                    let r2 = (x as f32 - sx).powi(2) + (y as f32 - sy).powi(2);
                    if r2 < 64.0 {
                        let v = sky.pixels[y * w + x] as f32 + amp * (-r2 / 2.0).exp();
                        sky.pixels[y * w + x] = v.min(65535.0) as u16;
                    }
                }
            }
        }
        let c = cap_check_frame(&sky);
        assert!(c.stars >= 3 && c.looks_open(), "{c:?}");

        // Tageslicht: Median über halber Aussteuerung
        let mut day = noise_frame(w, h, 2);
        day.pixels.iter_mut().for_each(|p| *p = p.saturating_add(40000));
        assert!(cap_check_frame(&day).too_bright);
    }
}
