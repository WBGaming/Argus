//! Datensammel-Modus ("Training Data Mode"): schreibt während Loop/Guiding pro Frame alle
//! Stern-Ausschnitte (32×32, u16) plus eine vollständige Annotation auf die Platte.
//!
//! Layout im Datenverzeichnis:
//! ```text
//! training_data/<session_id>/session.json            Setup der Sitzung (Kamera, Optik, Montierung, Modell)
//! training_data/<session_id>/part_0001/frames.jsonl  eine JSON-Zeile pro Frame (inkl. Sternliste)
//! training_data/<session_id>/part_0001/patches_u16_le.bin  32×32 u16-LE-Patches, Index = `patch_index`
//! training_data/<session_id>/part_0001/psf_f16_le.bin      PSF-Karten der Pipeline (Schema 3), Index = `psf_index`
//! ```
//! Ein Teil wird bei ~16 MiB Patch-Daten abgeschlossen, damit jedes Upload-ZIP unter dem
//! 25-MiB-Limit von `upload.argusguiding.com` bleibt. Hochgeladen wird ausschließlich nach Klick;
//! erfolgreich gesendete Teile werden lokal gelöscht, der Rest bleibt für den nächsten Start liegen.

use super::CloudHubState;
use crate::ui::i18n::{l10n, t};
use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

pub const DATASET_DIR: &str = "training_data";
pub const PATCH_SIDE: usize = 32;
/// 2: `peak`/`snr`/`saturated` nur noch im Patch-Zentrum gemessen, neues Feld `hot_pixel`,
///    im Zustand "cloud" nur jedes 10. Bild aufgezeichnet.
/// 3: PSF-Karten der Pipeline (`psf_f16_le.bin`, `psf_index`/`psf_frames` pro Stern), Sensor-Kennwerte
///    der Kamera (`adc_bits`, `e_per_adu_sdk`), Dark-Rauschtabelle pro Sitzung und
///    `dark_read_noise_adu` pro Frame.
pub const DATASET_SCHEMA_VERSION: u32 = 3;
/// Bei Sternverlust (Wolken) nur jedes n-te Bild aufzeichnen.
pub const CLOUD_RECORD_EVERY: u64 = 10;
/// Patch-Bytes pro Teil (16 MiB = 8192 Patches); ZIP inkl. Annotation bleibt sicher < 25 MiB.
const PART_MAX_PATCH_BYTES: u64 = 16 * 1024 * 1024;
const FRAMES_FILE: &str = "frames.jsonl";
const PATCHES_FILE: &str = "patches_u16_le.bin";
const PSF_FILE: &str = "psf_f16_le.bin";
/// PSF-Karte eines Sterns (Slots) höchstens alle n Frames speichern. Die Karte ist ein gleitendes
/// Mittel über ~83 Frames und ändert sich zwischen zwei Schnappschüssen kaum.
pub const PSF_RECORD_EVERY: u64 = 10;
/// Bytes eines PSF-Datensatzes: `psf_mean` und `psf_std`, je 32×32 f16.
const PSF_RECORD_BYTES: u64 = (2 * PATCH_SIDE * PATCH_SIDE * 2) as u64;
const SESSION_FILE: &str = "session.json";

// ---------------------------------------------------------------------------
// Annotation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct CameraSetup {
    pub name: String,
    pub driver: String,
    pub width: usize,
    pub height: usize,
    pub pixel_size_um: f64,
    pub max_adu: u32,
    pub bin: u16,
    pub is_color: bool,
    /// Auflösung des A/D-Wandlers laut Kamera-SDK (z. B. 12 bei der ASI290). Die Patches sind auf
    /// 16 bit hochskaliert, ein natives ADU entspricht also `2^(16 - adc_bits)` Patch-Einheiten.
    pub adc_bits: Option<u8>,
    /// Elektronen pro ADU laut Treiber; Bedeutung siehe `e_per_adu_note`.
    pub e_per_adu_sdk: Option<f32>,
    /// Woher `e_per_adu_sdk` stammt und wofür er gilt (z. B. "zwo: gain 0, native ADU").
    pub e_per_adu_note: String,
}

/// Ein Eintrag der Dark-Bibliothek, aus dem sich das Ausleserauschen je Gain und Belichtung ablesen lässt.
#[derive(Debug, Clone, Serialize)]
pub struct DarkNoisePoint {
    pub width: usize,
    pub height: usize,
    pub gain: Option<i32>,
    pub exposure_ms: u32,
    pub bias_adu: f32,
    /// Median der zeitlichen Streuung pro Pixel über die Dark-Frames (ADU, wie in den Patches):
    /// Ausleserauschen plus Dunkelstrom-Rauschen dieser Belichtung.
    pub read_noise_adu: f32,
    pub frames: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpticsSetup {
    /// Lichtweg zur Guide-Kamera: "refractor" (Leitrohr), "newton", "oag"
    pub guide_path: String,
    /// Bauart der Optik vor der Guide-Kamera oder leer = unbekannt: refractor_achromat,
    /// refractor_ed, refractor_apo, refractor (Linsentyp unbekannt), newton, sct, rc, mak, other
    pub optical_design: String,
    pub aperture_mm: Option<f64>,
    pub focal_length_mm: f64,
    pub f_ratio: Option<f64>,
    pub filter: String,
    pub plate_scale_as_px: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MountSetup {
    pub connected: bool,
    pub name: String,
    pub driver: String,
    pub guide_rate_as_s: f64,
    pub oag_rotator_mode: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub schema_version: u32,
    pub app_version: String,
    pub session_id: String,
    pub started_utc: String,
    pub model_id: String,
    pub patch_side: usize,
    pub pixel_format: &'static str,
    /// Bilddaten der Patches: nach Dark/Hotpixel-Kalibrierung und Bayer-Luminanz, also genau das,
    /// was die Pipeline sieht (die Flags pro Frame sagen, was angewendet wurde).
    pub pixel_stage: &'static str,
    pub camera: CameraSetup,
    pub optics: OpticsSetup,
    pub mount: MountSetup,
    /// Format von `psf_f16_le.bin`: pro Datensatz `psf_mean` (32×32) und danach `psf_std` (32×32),
    /// f16 little endian, zeilenweise. Das ist die PSF-Eingabe des Modells (`psf_map`, normierte
    /// Einheiten), und zwar der Stand nach diesem Frame, also die Eingabe für den nächsten Frame.
    pub psf_format: &'static str,
    /// Dark-Bibliothek beim Sitzungsstart (Rauschen je Größe, Gain und Belichtung).
    pub dark_noise_table: Vec<DarkNoisePoint>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MountSnapshot {
    pub connected: bool,
    pub ra_hours: Option<f64>,
    pub dec_deg: Option<f64>,
    pub hour_angle_h: Option<f64>,
    /// 0 = Ost, 1 = West
    pub pier_side: Option<i32>,
    pub tracking: bool,
    pub rotator_deg: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GuideSnapshot {
    /// "looping" | "guiding" | "settling" | "paused" | "cloud" | "relock"
    pub state: &'static str,
    pub ra_as: Option<f32>,
    pub dec_as: Option<f32>,
    pub sigma_ra_as: Option<f32>,
    pub sigma_dec_as: Option<f32>,
    pub used_stars: Option<usize>,
    pub total_stars: Option<usize>,
    pub infer_ms: Option<f32>,
    /// Gesendete Pulse (ms, vorzeichenbehaftet: RA + = Ost, DEC + = Nord)
    pub pulse_ra_ms: Option<i32>,
    pub pulse_dec_ms: Option<i32>,
    pub ppec_ff_as: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SeeingSnapshot {
    /// Median-FWHM der vermessenen Sterne in px (Seeing + Optik + Fokus)
    pub fwhm_px: Option<f32>,
    /// Nur gesetzt, wenn die Schätzung belastbar ist (siehe `confident`)
    pub fwhm_arcsec: Option<f32>,
    /// Zeitliches Zittern der Sternpositionen (Median über Sterne, Bogensekunden RMS)
    pub jitter_rms_as: Option<f32>,
    pub confident: bool,
    /// Grund, warum die Schätzung (nicht) belastbar ist
    pub reason: &'static str,
    pub stars_used: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct StarRecord {
    /// Index des Patches im `patches_u16_le.bin` dieses Teils
    pub patch_index: u64,
    /// Linke obere Ecke des Patches im Vollbild (px)
    pub x0: i32,
    pub y0: i32,
    /// Bester bekannter Sternort im Vollbild (Modellvorhersage beim Guiding, sonst Detektor)
    pub x: f32,
    pub y: f32,
    pub source: &'static str,
    pub background: f32,
    pub noise: f32,
    pub peak: f32,
    pub snr: f32,
    pub fwhm_px: Option<f32>,
    pub saturated: bool,
    /// Hellster Zentrumspixel ist eine Einzelpixel-Spitze (Hotpixel / Cosmic), kein Stern
    pub hot_pixel: bool,
    // Pipeline-Felder (nur beim Guiding)
    pub slot_id: Option<usize>,
    pub anchor_x: Option<f32>,
    pub anchor_y: Option<f32>,
    pub sigma_x: Option<f32>,
    pub sigma_y: Option<f32>,
    pub hive_weight: Option<f32>,
    pub gated_out: Option<bool>,
    pub banned: Option<bool>,
    pub form_anomaly: Option<f32>,
    pub seeing_rms_px: Option<f32>,
    pub elongation: Option<f32>,
    /// Index des PSF-Datensatzes in `psf_f16_le.bin` dieses Teils (nur alle `PSF_RECORD_EVERY`
    /// Frames pro Stern; dazwischen gilt der letzte Datensatz desselben `slot_id`).
    pub psf_index: Option<u64>,
    /// Wie viele Frames in diese PSF-Karte eingeflossen sind.
    pub psf_frames: Option<usize>,
}

/// PSF-Karte eines Slots für die Aufzeichnung (`std` = Wurzel der Seeing-Varianzkarte).
#[derive(Debug, Clone)]
pub struct PsfSnapshot {
    pub frames: usize,
    pub mean: Vec<f32>,
    pub std: Vec<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FrameRecord {
    pub frame_index: u64,
    pub frame_id: u64,
    pub t_unix_ms: u64,
    pub exposure_s: f64,
    pub gain: Option<i32>,
    pub bin: u16,
    pub sensor_temp_c: Option<f64>,
    pub readout_ms: f32,
    pub width: usize,
    pub height: usize,
    pub dark_calibrated: bool,
    /// Ausleserauschen des angewendeten Darks (ADU), falls eines abgezogen wurde.
    pub dark_read_noise_adu: Option<f32>,
    pub hotpixel_cleaned: bool,
    pub bayer_luma: bool,
    pub sky_median_adu: f32,
    pub sky_noise_adu: f32,
    pub model_id: String,
    pub mount: MountSnapshot,
    pub guide: GuideSnapshot,
    pub seeing: SeeingSnapshot,
    pub stars: Vec<StarRecord>,
}

/// Ein auszuwertender Stern (Mittelpunkt + optionale Pipeline-Felder), vom Aufrufer gefüllt.
#[derive(Debug, Clone)]
pub struct StarInput {
    pub x: f32,
    pub y: f32,
    pub source: &'static str,
    pub slot_id: Option<usize>,
    pub anchor: Option<(f32, f32)>,
    pub sigma: Option<(f32, f32)>,
    pub hive_weight: Option<f32>,
    pub gated_out: Option<bool>,
    pub banned: Option<bool>,
    pub form_anomaly: Option<f32>,
    pub seeing_rms_px: Option<f32>,
    pub elongation: Option<f32>,
    /// PSF-Karte des Slots, nur gesetzt, wenn sie in diesem Frame fällig ist (`DatasetRecorder::psf_due`).
    pub psf: Option<PsfSnapshot>,
}

// ---------------------------------------------------------------------------
// Bildmessungen
// ---------------------------------------------------------------------------

fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mid = v.len() / 2;
    v.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    v[mid]
}

/// Robuster Himmelshintergrund des Vollbilds (Median und 1.4826·MAD auf einem Pixelgitter).
pub fn sky_stats(pixels: &[u16], width: usize, height: usize) -> (f32, f32) {
    let step = 7;
    let mut v: Vec<f32> = Vec::with_capacity(pixels.len() / (step * step) + 1);
    let mut y = 0;
    while y < height {
        let mut x = 0;
        while x < width {
            v.push(pixels[y * width + x] as f32);
            x += step;
        }
        y += step;
    }
    let med = median(&mut v);
    let mut dev: Vec<f32> = v.iter().map(|p| (p - med).abs()).collect();
    (med, 1.4826 * median(&mut dev))
}

/// Schneidet einen 32×32-Patch aus; `None`, wenn er nicht vollständig im Bild liegt.
pub fn extract_patch(pixels: &[u16], width: usize, height: usize, cx: f32, cy: f32) -> Option<(i32, i32, Vec<u16>)> {
    let half = (PATCH_SIDE / 2) as i32;
    let x0 = cx.round() as i32 - half;
    let y0 = cy.round() as i32 - half;
    if x0 < 0 || y0 < 0 || x0 as usize + PATCH_SIDE > width || y0 as usize + PATCH_SIDE > height {
        return None;
    }
    let mut out = Vec::with_capacity(PATCH_SIDE * PATCH_SIDE);
    for r in 0..PATCH_SIDE {
        let start = (y0 as usize + r) * width + x0 as usize;
        out.extend_from_slice(&pixels[start..start + PATCH_SIDE]);
    }
    Some((x0, y0, out))
}

/// Kennzahlen eines Stern-Patches.
#[derive(Debug, Clone, Copy)]
pub struct PatchMetrics {
    /// Hintergrund (Median des Patch-Rands)
    pub background: f32,
    /// Rauschen (MAD des Patch-Rands)
    pub noise: f32,
    /// Hellster Pixel im Zentrum
    pub peak: f32,
    pub snr: f32,
    /// Halbwertsbreite aus der Fläche über halbem Maximum (nur bei klarem Stern)
    pub fwhm_px: Option<f32>,
    pub saturated: bool,
    /// Einzelpixel-Spitze statt Stern (Hotpixel, Cosmic)
    pub hot_pixel: bool,
}

/// Der Patch ist um den Sternort zentriert (Stern bei ~15.5..16.5). Peak, SNR und Sättigung
/// werden nur in diesem Zentrum gemessen, damit Hotpixel oder Nachbarsterne am Rand den Wert
/// nicht verfälschen; die Halbwertsfläche zählt im inneren 20x20-Bereich.
const CENTER: std::ops::Range<usize> = 11..21;
const FWHM_AREA: std::ops::Range<usize> = 6..26;

pub fn patch_metrics(patch: &[u16], max_adu: u32) -> PatchMetrics {
    let n = PATCH_SIDE;
    let mut border: Vec<f32> = Vec::with_capacity(4 * n);
    for i in 0..n {
        for &(x, y) in &[(i, 0), (i, n - 1), (0, i), (n - 1, i)] {
            border.push(patch[y * n + x] as f32);
        }
    }
    let bg = median(&mut border.clone());
    let mut dev: Vec<f32> = border.iter().map(|p| (p - bg).abs()).collect();
    let noise = (1.4826 * median(&mut dev)).max(0.5);

    let (mut peak_raw, mut px, mut py) = (0u16, CENTER.start, CENTER.start);
    for y in CENTER {
        for x in CENTER {
            let v = patch[y * n + x];
            if v > peak_raw {
                (peak_raw, px, py) = (v, x, y);
            }
        }
    }
    let saturated = max_adu > 0 && peak_raw as f64 >= max_adu as f64 * 0.95;
    let amp = peak_raw as f32 - bg;
    let snr = amp / noise;

    // Einzelpixel-Spitze: kein direkter Nachbar kommt über 10 % der Amplitude bzw. 2.5 σ.
    // Ein echter Stern (auch stark unterabgetastet, FWHM ~1.2 px) hat hellere Nachbarn.
    let mut neighbour = f32::MIN;
    for y in py - 1..=py + 1 {
        for x in px - 1..=px + 1 {
            if (x, y) != (px, py) {
                neighbour = neighbour.max(patch[y * n + x] as f32);
            }
        }
    }
    let hot_pixel = snr >= 5.0 && !saturated && neighbour - bg < (0.1 * amp).max(2.5 * noise);

    let fwhm_px = if snr >= 8.0 && !saturated && !hot_pixel {
        let half = bg + 0.5 * amp;
        let area = FWHM_AREA
            .flat_map(|y| FWHM_AREA.map(move |x| (x, y)))
            .filter(|&(x, y)| patch[y * n + x] as f32 >= half)
            .count() as f32;
        Some(2.0 * (area / std::f32::consts::PI).sqrt())
    } else {
        None
    };
    PatchMetrics { background: bg, noise, peak: peak_raw as f32, snr, fwhm_px, saturated, hot_pixel }
}

/// Seeing-Schätzung, nur wenn genug saubere, ausreichend abgetastete Sterne übereinstimmen.
pub fn estimate_seeing(stars: &[StarRecord], plate_scale: f64, stable: bool) -> SeeingSnapshot {
    let mut fwhms: Vec<f32> = stars
        .iter()
        .filter(|s| !s.saturated && !s.hot_pixel && s.snr >= 15.0 && s.elongation.is_none_or(|e| e < 1.5))
        .filter_map(|s| s.fwhm_px)
        .collect();
    let mut jit: Vec<f32> = stars
        .iter()
        .filter(|s| s.gated_out != Some(true) && s.banned != Some(true))
        .filter_map(|s| s.seeing_rms_px)
        .collect();
    let jitter_rms_as = (!jit.is_empty()).then(|| median(&mut jit) * plate_scale as f32);
    let n = fwhms.len();
    if n == 0 {
        return SeeingSnapshot { jitter_rms_as, reason: "no_clean_stars", ..Default::default() };
    }
    let med = median(&mut fwhms);
    let mut dev: Vec<f32> = fwhms.iter().map(|f| (f - med).abs()).collect();
    let rel_spread = 1.4826 * median(&mut dev) / med.max(1e-3);
    let reason = if !stable {
        "unstable_state"
    } else if n < 5 {
        "too_few_stars"
    } else if med < 1.5 {
        "undersampled"
    } else if rel_spread > 0.2 {
        "inconsistent_stars"
    } else {
        "ok"
    };
    let confident = reason == "ok";
    SeeingSnapshot {
        fwhm_px: Some(med),
        fwhm_arcsec: confident.then(|| med * plate_scale as f32),
        jitter_rms_as,
        confident,
        reason,
        stars_used: n,
    }
}

// ---------------------------------------------------------------------------
// Zeit & IDs
// ---------------------------------------------------------------------------

pub fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// UTC-Zeitstempel `YYYY-MM-DDTHH:MM:SSZ` ohne externe Zeit-Crate (Howard Hinnant, civil_from_days).
pub fn utc_iso(unix_s: u64) -> String {
    let days = (unix_s / 86_400) as i64;
    let sod = unix_s % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

fn new_session_id() -> String {
    let ms = unix_ms_now();
    let iso = utc_iso(ms / 1000);
    let compact: String = iso.chars().filter(|c| c.is_ascii_digit()).collect();
    let nonce = super::sha256_bytes_hex(format!("{ms}-{}", std::process::id()).as_bytes());
    format!("{}_{}_{}", &compact[..8], &compact[8..14], &nonce[..6])
}

/// Eine PSF-Karte wird nur in voller Patch-Größe gespeichert (die Modelle nutzen 32×32).
fn psf_valid(p: &PsfSnapshot) -> bool {
    p.mean.len() == PATCH_SIDE * PATCH_SIDE && p.std.len() == PATCH_SIDE * PATCH_SIDE
}

/// f32 -> IEEE-754-Halbgenauigkeit (Runden auf nächsten Wert, Überlauf -> ±Inf, NaN bleibt NaN).
pub fn f32_to_f16_bits(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let man = bits & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        // Subnormal: Mantisse inkl. impliziter 1 passend verschieben, kaufmännisch runden
        let m = man | 0x80_0000;
        let shift = (14 - e) as u32;
        let half = 1u32 << (shift - 1);
        let mut r = m >> shift;
        if (m & ((1 << shift) - 1)) > half || ((m & ((1 << shift) - 1)) == half && (r & 1) == 1) {
            r += 1;
        }
        return sign | r as u16;
    }
    let mut out = ((e as u32) << 10) | (man >> 13);
    let rest = man & 0x1fff;
    if rest > 0x1000 || (rest == 0x1000 && (out & 1) == 1) {
        out += 1; // kann bis Inf überlaufen, das ist korrekt
    }
    sign | out as u16
}

// ---------------------------------------------------------------------------
// Recorder
// ---------------------------------------------------------------------------

pub struct DatasetRecorder {
    session_dir: PathBuf,
    part_idx: u32,
    part_dir: PathBuf,
    frames_out: BufWriter<File>,
    patches_out: BufWriter<File>,
    psf_out: BufWriter<File>,
    part_patches: u64,
    part_psf: u64,
    /// Frame (`frames_total`), in dem die PSF-Karte eines Slots zuletzt gespeichert wurde (pro Teil).
    psf_last: HashMap<usize, u64>,
    pub session_id: String,
    pub frames_total: u64,
    pub patches_total: u64,
    pub bytes_total: u64,
    pub last_seeing: SeeingSnapshot,
    pub started_ms: u64,
    /// Vom Aufrufer gesetzter Fingerabdruck des Setups (Optik, Pixelgröße), für das in
    /// `session.json` steht. Ändert er sich, beginnt der Aufrufer eine neue Sitzung.
    pub setup_key: String,
}

fn open_append(path: &Path) -> Result<BufWriter<File>> {
    let f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| crate::ui::i18n::l10n!("Cannot open {}", "Kann {} nicht öffnen", path.display()))?;
    Ok(BufWriter::with_capacity(256 * 1024, f))
}

impl DatasetRecorder {
    /// Startet eine neue Sitzung unter `base/<session_id>/` und schreibt `session.json`.
    pub fn start(base: &Path, mut info: SessionInfo) -> Result<Self> {
        let session_id = new_session_id();
        info.session_id = session_id.clone();
        info.schema_version = DATASET_SCHEMA_VERSION;
        info.started_utc = utc_iso(unix_ms_now() / 1000);
        let session_dir = base.join(&session_id);
        fs::create_dir_all(&session_dir)?;
        fs::write(session_dir.join(SESSION_FILE), serde_json::to_vec_pretty(&info)?)?;
        let (part_dir, frames_out, patches_out, psf_out) = Self::open_part(&session_dir, 1)?;
        Ok(Self {
            session_dir,
            part_idx: 1,
            part_dir,
            frames_out,
            patches_out,
            psf_out,
            part_patches: 0,
            part_psf: 0,
            psf_last: HashMap::new(),
            session_id,
            frames_total: 0,
            patches_total: 0,
            bytes_total: 0,
            last_seeing: SeeingSnapshot::default(),
            started_ms: unix_ms_now(),
            setup_key: String::new(),
        })
    }

    #[allow(clippy::type_complexity)]
    fn open_part(session_dir: &Path, idx: u32) -> Result<(PathBuf, BufWriter<File>, BufWriter<File>, BufWriter<File>)> {
        let dir = session_dir.join(format!("part_{idx:04}"));
        fs::create_dir_all(&dir)?;
        let frames = open_append(&dir.join(FRAMES_FILE))?;
        let patches = open_append(&dir.join(PATCHES_FILE))?;
        let psf = open_append(&dir.join(PSF_FILE))?;
        Ok((dir, frames, patches, psf))
    }

    /// Soll die PSF-Karte dieses Slots im nächsten Frame mitgeschrieben werden? Jeder Teil beginnt
    /// mit einem frischen Schnappschuss, damit er allein auswertbar bleibt.
    pub fn psf_due(&self, slot_id: usize) -> bool {
        self.psf_last
            .get(&slot_id)
            .is_none_or(|&last| self.frames_total >= last + PSF_RECORD_EVERY)
    }

    fn part_bytes(&self) -> u64 {
        self.part_patches * (PATCH_SIDE * PATCH_SIDE * 2) as u64 + self.part_psf * PSF_RECORD_BYTES
    }

    /// Teil, in den gerade geschrieben wird (wird beim Upload ausgelassen).
    pub fn active_part_dir(&self) -> &Path {
        &self.part_dir
    }

    pub fn session_dir(&self) -> &Path {
        &self.session_dir
    }

    /// Schreibt einen Frame: `patches[i]` und `psfs[i]` gehören zu `rec.stars[i]`; `patch_index` und
    /// `psf_index` werden hier vergeben. `psfs` darf kürzer sein (fehlende = keine PSF-Karte).
    pub fn write_frame(&mut self, mut rec: FrameRecord, patches: &[Vec<u16>], psfs: &[Option<PsfSnapshot>]) -> Result<()> {
        let psf_count = psfs.iter().filter(|p| p.as_ref().is_some_and(psf_valid)).count() as u64;
        let need = (patches.len() * PATCH_SIDE * PATCH_SIDE * 2) as u64 + psf_count * PSF_RECORD_BYTES;
        if self.part_patches > 0 && self.part_bytes() + need > PART_MAX_PATCH_BYTES {
            self.frames_out.flush()?;
            self.patches_out.flush()?;
            self.psf_out.flush()?;
            self.part_idx += 1;
            let (dir, f, p, q) = Self::open_part(&self.session_dir, self.part_idx)?;
            self.part_dir = dir;
            self.frames_out = f;
            self.patches_out = p;
            self.psf_out = q;
            self.part_patches = 0;
            self.part_psf = 0;
            self.psf_last.clear();
        }
        rec.frame_index = self.frames_total;
        let mut raw = Vec::with_capacity((patches.len() * PATCH_SIDE * PATCH_SIDE * 2) as usize);
        let mut psf_raw = Vec::with_capacity((psf_count * PSF_RECORD_BYTES) as usize);
        for (i, (star, patch)) in rec.stars.iter_mut().zip(patches).enumerate() {
            star.patch_index = self.part_patches;
            self.part_patches += 1;
            for &px in patch {
                raw.extend_from_slice(&px.to_le_bytes());
            }
            if let Some(psf) = psfs.get(i).and_then(|p| p.as_ref()).filter(|p| psf_valid(p)) {
                star.psf_index = Some(self.part_psf);
                star.psf_frames = Some(psf.frames);
                self.part_psf += 1;
                for &v in psf.mean.iter().chain(psf.std.iter()) {
                    psf_raw.extend_from_slice(&f32_to_f16_bits(v).to_le_bytes());
                }
                if let Some(id) = star.slot_id {
                    self.psf_last.insert(id, self.frames_total);
                }
            }
        }
        let line = serde_json::to_vec(&rec)?;
        self.patches_out.write_all(&raw)?;
        self.psf_out.write_all(&psf_raw)?;
        self.frames_out.write_all(&line)?;
        self.frames_out.write_all(b"\n")?;
        // Pro Frame flushen: bei Absturz oder Stromausfall bleibt alles bis zum letzten Bild lesbar
        self.patches_out.flush()?;
        self.psf_out.flush()?;
        self.frames_out.flush()?;
        self.frames_total += 1;
        self.patches_total += patches.len() as u64;
        self.bytes_total += raw.len() as u64 + psf_raw.len() as u64 + line.len() as u64 + 1;
        self.last_seeing = rec.seeing.clone();
        Ok(())
    }

    pub fn finish(mut self) {
        let _ = self.frames_out.flush();
        let _ = self.patches_out.flush();
        let _ = self.psf_out.flush();
        // Leere Teile/Sitzungen (keine Frames) direkt wegräumen
        if self.part_patches == 0 && self.frames_total == 0 {
            let _ = fs::remove_dir_all(&self.session_dir);
        } else if self.part_patches == 0 {
            let _ = fs::remove_dir_all(&self.part_dir);
        }
    }
}

// ---------------------------------------------------------------------------
// Ausstehende Daten, Upload, Löschen
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct PendingSummary {
    pub parts: Vec<PathBuf>,
    pub bytes: u64,
    pub frames: u64,
    pub sessions: usize,
}

fn dir_size(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

fn count_lines(path: &Path) -> u64 {
    fs::read(path)
        .map(|b| b.iter().filter(|&&c| c == b'\n').count() as u64)
        .unwrap_or(0)
}

/// Alle abgeschlossenen Teile mit Daten (ohne den gerade beschriebenen Teil `active`).
pub fn scan_pending(base: &Path, active: Option<&Path>) -> PendingSummary {
    let mut out = PendingSummary::default();
    let Ok(sessions) = fs::read_dir(base) else {
        return out;
    };
    let mut session_dirs: Vec<PathBuf> = sessions.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    session_dirs.sort();
    for s in session_dirs {
        let Ok(parts) = fs::read_dir(&s) else { continue };
        let mut part_dirs: Vec<PathBuf> = parts
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join(FRAMES_FILE).exists())
            .filter(|p| active.is_none_or(|a| a != p.as_path()))
            .collect();
        part_dirs.sort();
        let mut any = false;
        for p in part_dirs {
            let frames = count_lines(&p.join(FRAMES_FILE));
            if frames == 0 {
                continue;
            }
            any = true;
            out.bytes += dir_size(&p);
            out.frames += frames;
            out.parts.push(p);
        }
        if any {
            out.sessions += 1;
        }
    }
    out
}

/// Gesamtbelegung des Datensammel-Ordners (inkl. aktiver Sitzung).
pub fn total_disk_bytes(base: &Path) -> u64 {
    let Ok(sessions) = fs::read_dir(base) else { return 0 };
    sessions
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .map(|s| {
            fs::read_dir(&s)
                .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).map(|p| dir_size(&p)).sum::<u64>())
                .unwrap_or(0)
        })
        .sum()
}

/// Entfernt Sitzungsordner, die keine Teile mehr enthalten.
fn prune_empty_sessions(base: &Path, active_session: Option<&Path>) {
    let Ok(sessions) = fs::read_dir(base) else { return };
    for s in sessions.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        if active_session.is_some_and(|a| a == s.as_path()) {
            continue;
        }
        let has_parts = fs::read_dir(&s)
            .map(|rd| rd.flatten().any(|e| e.path().is_dir()))
            .unwrap_or(false);
        if !has_parts {
            let _ = fs::remove_dir_all(&s);
        }
    }
}

/// Löscht alle abgeschlossenen Teile (die aktive Aufnahme bleibt unberührt).
pub fn delete_pending(base: &Path, active_part: Option<&Path>, active_session: Option<&Path>) -> usize {
    let pending = scan_pending(base, active_part);
    let n = pending.parts.len();
    for p in pending.parts {
        let _ = fs::remove_dir_all(p);
    }
    prune_empty_sessions(base, active_session);
    n
}

/// Packt einen Teil als ZIP: `session.json`, `part_meta.json`, `frames.jsonl`, `patches_u16_le.bin`
/// und, falls vorhanden, `psf_f16_le.bin`.
pub fn build_part_zip(part_dir: &Path) -> Result<Vec<u8>> {
    let session_json = part_dir
        .parent()
        .map(|s| s.join(SESSION_FILE))
        .and_then(|p| fs::read(p).ok())
        .unwrap_or_else(|| b"{}".to_vec());
    let frames = fs::read(part_dir.join(FRAMES_FILE))?;
    let patches = fs::read(part_dir.join(PATCHES_FILE)).unwrap_or_default();
    let psf = fs::read(part_dir.join(PSF_FILE)).unwrap_or_default();
    let part_name = part_dir.file_name().and_then(|n| n.to_str()).unwrap_or("part");
    let meta = serde_json::json!({
        "schema_version": DATASET_SCHEMA_VERSION,
        "kind": "argus_training_mode",
        "part": part_name,
        "frames": frames.iter().filter(|&&c| c == b'\n').count(),
        "patches": patches.len() / (PATCH_SIDE * PATCH_SIDE * 2),
        "patch_side": PATCH_SIDE,
        "pixel_format": "u16_le",
        "psf_records": psf.len() as u64 / PSF_RECORD_BYTES,
    });
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file(SESSION_FILE, opts)?;
        zip.write_all(&session_json)?;
        zip.start_file("part_meta.json", opts)?;
        zip.write_all(serde_json::to_string_pretty(&meta)?.as_bytes())?;
        zip.start_file(FRAMES_FILE, opts)?;
        zip.write_all(&frames)?;
        zip.start_file(PATCHES_FILE, opts)?;
        zip.write_all(&patches)?;
        if !psf.is_empty() {
            zip.start_file(PSF_FILE, opts)?;
            zip.write_all(&psf)?;
        }
        zip.finish()?;
    }
    Ok(cursor.into_inner())
}

/// Lädt alle abgeschlossenen Teile nacheinander hoch (Hintergrund-Thread). Jeder erfolgreich
/// gesendete Teil wird lokal gelöscht; bei einem Fehler bleibt der Rest für später liegen.
pub fn spawn_upload_pending(
    upload_url: String,
    base: PathBuf,
    active_part: Option<PathBuf>,
    active_session: Option<PathBuf>,
    state: Arc<Mutex<CloudHubState>>,
) {
    let pending = scan_pending(&base, active_part.as_deref());
    if pending.parts.is_empty() {
        return;
    }
    {
        let mut st = state.lock().unwrap();
        if st.is_uploading_training {
            return;
        }
        st.is_uploading_training = true;
        st.last_error = None;
        st.progress = 0.0;
    }
    std::thread::spawn(move || {
        let ver = env!("CARGO_PKG_VERSION");
        let total = pending.parts.len();
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(300))
            .user_agent(format!("ArgusGuiding/{ver}"))
            .build();
        let mut sent = 0usize;
        let mut error: Option<String> = None;
        match client {
            Err(e) => error = Some(e.to_string()),
            Ok(client) => {
                for (i, part) in pending.parts.iter().enumerate() {
                    {
                        let mut st = state.lock().unwrap();
                        st.progress = i as f32 / total as f32;
                        st.status_message = l10n!(
                            "Uploading training data: part {}/{}...",
                            "Sende Trainingsdaten: Teil {}/{}...",
                            i + 1,
                            total,
                        );
                    }
                    let res = (|| -> Result<()> {
                        let body = build_part_zip(part)?;
                        let resp = client
                            .post(&upload_url)
                            .header("Content-Type", "application/zip")
                            .header("X-Argus-Version", ver)
                            .header("X-Argus-Kind", "training-mode")
                            .body(body)
                            .send()
                            .with_context(|| format!("Upload fehlgeschlagen: {upload_url}"))?;
                        if !resp.status().is_success() {
                            let code = resp.status();
                            anyhow::bail!("HTTP {code}: {}", resp.text().unwrap_or_default());
                        }
                        Ok(())
                    })();
                    match res {
                        Ok(()) => {
                            let _ = fs::remove_dir_all(part);
                            sent += 1;
                        }
                        Err(e) => {
                            error = Some(format!("{e:#}"));
                            break;
                        }
                    }
                }
            }
        }
        prune_empty_sessions(&base, active_session.as_deref());
        let mut st = state.lock().unwrap();
        st.is_uploading_training = false;
        st.progress = 1.0;
        match error {
            None => {
                st.status_message = l10n!(
                    "✓ Thank you! {sent} training data part(s) uploaded.",
                    "✓ Danke! {sent} Teil(e) Trainingsdaten gesendet.",
                    sent = sent,
                );
                st.last_error = None;
            }
            Some(e) => {
                st.status_message = l10n!(
                    "{sent}/{total} parts uploaded, the rest stays on disk.",
                    "{sent}/{total} Teile gesendet, Rest bleibt lokal gespeichert.",
                    sent = sent,
                    total = total,
                );
                st.last_error = Some(format!("{}: {e}", t("Upload error", "Upload-Fehler")));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gaussian_patch(sigma: f32, amp: f32, bg: f32) -> Vec<u16> {
        let n = PATCH_SIDE as f32;
        let c = (n - 1.0) / 2.0;
        (0..PATCH_SIDE * PATCH_SIDE)
            .map(|i| {
                let x = (i % PATCH_SIDE) as f32 - c;
                let y = (i / PATCH_SIDE) as f32 - c;
                (bg + amp * (-(x * x + y * y) / (2.0 * sigma * sigma)).exp()) as u16
            })
            .collect()
    }

    #[test]
    fn utc_iso_matches_known_dates() {
        assert_eq!(utc_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_iso(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc_iso(1_798_761_599), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn fwhm_from_half_max_area_is_close_to_gaussian() {
        let sigma = 2.0;
        let p = gaussian_patch(sigma, 3000.0, 500.0);
        let m = patch_metrics(&p, 65535);
        assert!((m.background - 500.0).abs() < 2.0);
        assert!(m.snr > 100.0);
        assert!(!m.saturated);
        assert!(!m.hot_pixel);
        let f = m.fwhm_px.expect("fwhm");
        assert!((f - 2.3548 * sigma).abs() < 0.5, "fwhm {f}");
    }

    /// Leichtes, deterministisches Pseudo-Rauschen (±~20 ADU) um `bg`.
    fn noisy_background(bg: f32) -> Vec<u16> {
        let mut s: u32 = 12345;
        (0..PATCH_SIDE * PATCH_SIDE)
            .map(|_| {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (bg + ((s >> 16) % 41) as f32 - 20.0) as u16
            })
            .collect()
    }

    #[test]
    fn hot_pixel_off_center_does_not_raise_snr() {
        // Leerer Patch (Stern hinter Wolken) mit Hotpixel am Rand: kein Stern, kleines SNR
        let mut p = noisy_background(1000.0);
        p[4 * PATCH_SIDE + 27] = 9000;
        let m = patch_metrics(&p, 65535);
        assert!(m.snr < 5.0, "snr {}", m.snr);
        assert!(m.fwhm_px.is_none());
    }

    #[test]
    fn hot_pixel_in_center_is_flagged_but_undersampled_star_is_not() {
        let mut p = noisy_background(1000.0);
        p[16 * PATCH_SIDE + 15] = 9000;
        let m = patch_metrics(&p, 65535);
        assert!(m.hot_pixel);
        assert!(m.fwhm_px.is_none());

        // Stark unterabgetasteter Stern (FWHM ~1.2 px), genau auf einem Pixel zentriert
        // (ungünstigster Fall: Nachbarn nur ~13 % des Peaks) bleibt ein Stern
        let star: Vec<u16> = (0..PATCH_SIDE * PATCH_SIDE)
            .map(|i| {
                let x = (i % PATCH_SIDE) as f32 - 16.0;
                let y = (i / PATCH_SIDE) as f32 - 16.0;
                (1000.0 + 7000.0 * (-(x * x + y * y) / (2.0 * 0.5 * 0.5)).exp()) as u16
            })
            .collect();
        let m = patch_metrics(&star, 65535);
        assert!(!m.hot_pixel, "undersampled star flagged as hot pixel");
    }

    #[test]
    fn recorder_writes_parts_and_zip_roundtrip() {
        let base = std::env::temp_dir().join(format!("argus_ds_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let info = SessionInfo {
            schema_version: 0,
            app_version: "test".into(),
            session_id: String::new(),
            started_utc: String::new(),
            model_id: "m".into(),
            patch_side: PATCH_SIDE,
            pixel_format: "u16_le",
            pixel_stage: "calibrated_luma",
            camera: CameraSetup {
                name: "c".into(), driver: "d".into(), width: 64, height: 64, pixel_size_um: 2.9, max_adu: 65535, bin: 1, is_color: false,
                adc_bits: Some(12), e_per_adu_sdk: Some(3.6), e_per_adu_note: "test".into(),
            },
            optics: OpticsSetup { guide_path: "refractor".into(), optical_design: String::new(), aperture_mm: Some(60.0), focal_length_mm: 240.0, f_ratio: Some(4.0), filter: "uvir".into(), plate_scale_as_px: 2.5 },
            mount: MountSetup { connected: false, name: String::new(), driver: String::new(), guide_rate_as_s: 7.5, oag_rotator_mode: false },
            psf_format: "f16_le",
            dark_noise_table: Vec::new(),
        };
        let mut rec = DatasetRecorder::start(&base, info).expect("start");
        let patch = gaussian_patch(2.0, 2000.0, 300.0);
        let star = StarRecord {
            patch_index: 0, x0: 0, y0: 0, x: 16.0, y: 16.0, source: "detector", background: 300.0, noise: 1.0, peak: 2300.0,
            snr: 50.0, fwhm_px: Some(4.7), saturated: false, hot_pixel: false, slot_id: None, anchor_x: None, anchor_y: None, sigma_x: None,
            sigma_y: None, hive_weight: None, gated_out: None, banned: None, form_anomaly: None, seeing_rms_px: None, elongation: None,
            psf_index: None, psf_frames: None,
        };
        let mut slotted = star.clone();
        slotted.slot_id = Some(7);
        let frame = FrameRecord {
            frame_index: 0, frame_id: 1, t_unix_ms: 0, exposure_s: 1.0, gain: None, bin: 1, sensor_temp_c: None, readout_ms: 0.0,
            width: 64, height: 64, dark_calibrated: false, dark_read_noise_adu: None, hotpixel_cleaned: false, bayer_luma: false, sky_median_adu: 300.0,
            sky_noise_adu: 1.0, model_id: "m".into(), mount: MountSnapshot::default(), guide: GuideSnapshot::default(),
            seeing: SeeingSnapshot::default(), stars: vec![slotted, star],
        };
        let psf = PsfSnapshot { frames: 40, mean: vec![0.5; PATCH_SIDE * PATCH_SIDE], std: vec![0.25; PATCH_SIDE * PATCH_SIDE] };
        // Frame 1: PSF fällig -> gespeichert; Frame 2: noch nicht wieder fällig
        assert!(rec.psf_due(7));
        rec.write_frame(frame.clone(), &[patch.clone(), patch.clone()], &[Some(psf), None]).expect("w1");
        assert!(!rec.psf_due(7));
        rec.write_frame(frame, &[patch.clone(), patch], &[]).expect("w2");
        assert_eq!(rec.frames_total, 2);
        assert_eq!(rec.patches_total, 4);
        let active = rec.active_part_dir().to_path_buf();
        // Aktiver Teil zählt nicht als ausstehend, nach finish schon
        assert!(scan_pending(&base, Some(&active)).parts.is_empty());
        rec.finish();
        let pending = scan_pending(&base, None);
        assert_eq!(pending.parts.len(), 1);
        assert_eq!(pending.frames, 2);
        let zip = build_part_zip(&pending.parts[0]).expect("zip");
        assert_eq!(&zip[0..2], b"PK");
        let mut archive = zip::ZipArchive::new(Cursor::new(zip)).expect("archive");
        let mut names: Vec<String> = (0..archive.len()).map(|i| archive.by_index(i).unwrap().name().to_string()).collect();
        names.sort();
        assert_eq!(names, vec!["frames.jsonl", "part_meta.json", "patches_u16_le.bin", "psf_f16_le.bin", "session.json"]);
        let patches_len = archive.by_name(PATCHES_FILE).unwrap().size();
        assert_eq!(patches_len, 4 * 32 * 32 * 2);
        let mut psf_bytes = Vec::new();
        std::io::Read::read_to_end(&mut archive.by_name(PSF_FILE).unwrap(), &mut psf_bytes).unwrap();
        assert_eq!(psf_bytes.len() as u64, PSF_RECORD_BYTES);
        assert_eq!(u16::from_le_bytes([psf_bytes[0], psf_bytes[1]]), 0x3800); // 0.5
        assert_eq!(u16::from_le_bytes([psf_bytes[2048], psf_bytes[2049]]), 0x3400); // 0.25
        let mut frames_txt = String::new();
        std::io::Read::read_to_string(&mut archive.by_name(FRAMES_FILE).unwrap(), &mut frames_txt).unwrap();
        let first: serde_json::Value = serde_json::from_str(frames_txt.lines().next().unwrap()).unwrap();
        assert_eq!(first["stars"][0]["psf_index"], 0);
        assert_eq!(first["stars"][0]["psf_frames"], 40);
        assert!(first["stars"][1]["psf_index"].is_null());
        assert_eq!(delete_pending(&base, None, None), 1);
        assert!(scan_pending(&base, None).parts.is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn f16_conversion_matches_ieee() {
        assert_eq!(f32_to_f16_bits(0.0), 0x0000);
        assert_eq!(f32_to_f16_bits(-0.0), 0x8000);
        assert_eq!(f32_to_f16_bits(1.0), 0x3c00);
        assert_eq!(f32_to_f16_bits(-2.0), 0xc000);
        assert_eq!(f32_to_f16_bits(65504.0), 0x7bff);
        assert_eq!(f32_to_f16_bits(1.0e6), 0x7c00);
        assert_eq!(f32_to_f16_bits(f32::NAN) & 0x7c00, 0x7c00);
        assert_eq!(f32_to_f16_bits(6.103_515_6e-5), 0x0400); // kleinste normale Zahl
        assert_eq!(f32_to_f16_bits(5.960_464_5e-8), 0x0001); // kleinste subnormale Zahl
        assert_eq!(f32_to_f16_bits(1.0e-9), 0x0000);
        // 1 + 2^-11 liegt genau zwischen zwei f16-Werten -> auf gerade Mantisse (1.0) runden
        assert_eq!(f32_to_f16_bits(1.0 + 1.0 / 2048.0), 0x3c00);
        assert_eq!(f32_to_f16_bits(3.141_592_7), 0x4248);
    }
}
