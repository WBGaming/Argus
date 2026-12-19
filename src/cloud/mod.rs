//! Argus Cloud-Anbindung:
//! 1. `model_crypto`: Transparentes Laden von `.onnx` und ChaCha20-Poly1305-verschlüsselten `.argusm`-Containern (RAM-only Entschlüsselung).
//! 2. `model_hub`: Asynchroner Download & SHA-256-Verifizierung gegen `https://models.argusguiding.com/manifest.json`.
//! 3. `training_upload`: Anonymisierter Opt-In-Sammler (`32×32` Stern-Patches + Telemetrie) mit ZIP-Upload an `https://upload.argusguiding.com/submit`.

use crate::ui::i18n::{l10n, t};
use anyhow::{anyhow, Context, Result};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

pub mod dataset;

pub const DEFAULT_MODEL_CDN_URL: &str = "https://models.argusguiding.com";
pub const DEFAULT_TRAINING_UPLOAD_URL: &str = "https://upload.argusguiding.com/submit";

/// Magic-Header für verschlüsselte Argus-Modelle (`.argusm`)
const ARGUSM_MAGIC: &[u8; 4] = b"ARGM";
const ARGUSM_VERSION: u8 = 1;

// ============================================================================
// 1. RAM-only Modell-Verschlüsselung (.argusm) & SHA-256
// ============================================================================

/// Liefert den 32-Byte-Modellschlüssel.
///
/// Für offizielle Releases wird beim Kompilieren `ARGUS_MODEL_KEY_HEX` (64 Hex-Zeichen)
/// als Umgebungsvariable gesetzt — so bleibt der echte Release-Schlüssel komplett außerhalb
/// des Open-Source-Git-Repositories!
pub fn compile_time_model_key() -> [u8; 32] {
    if let Some(hex_str) = option_env!("ARGUS_MODEL_KEY_HEX") {
        if let Ok(k) = parse_hex_key_32(hex_str) {
            return k;
        }
    }
    // Deterministischer Dev-/Fallback-Schlüssel (nur wenn ohne ARGUS_MODEL_KEY_HEX gebaut)
    let mut hasher = Sha256::new();
    hasher.update(b"argus-guiding-dev-model-container-key-v1");
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn parse_hex_key_32(hex: &str) -> Result<[u8; 32]> {
    let s = hex.trim();
    if s.len() != 64 {
        anyhow::bail!("ARGUS_MODEL_KEY_HEX muss genau 64 Hex-Zeichen (32 Bytes) haben");
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
            .with_context(|| format!("Invalid hex byte at offset {}", i * 2))?;
    }
    Ok(out)
}

/// Verschlüsselt ONNX-Bytes in einen authentifizierten `.argusm`-Container (ChaCha20-Poly1305).
pub fn encrypt_model_bytes(plain_onnx: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    let cipher = ChaCha20Poly1305::new(key.into());
    // Deterministisch-eindeutige 12-Byte-Nonce aus Zeitstempel + Payload-Hash
    let mut nh = Sha256::new();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    nh.update(nanos.to_le_bytes());
    nh.update(plain_onnx);
    let nd = nh.finalize();
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes.copy_from_slice(&nd[..12]);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(nonce, plain_onnx)
        .map_err(|_| anyhow!("ChaCha20-Poly1305 encryption failed"))?;

    let mut out = Vec::with_capacity(4 + 1 + 12 + ciphertext.len());
    out.extend_from_slice(ARGUSM_MAGIC);
    out.push(ARGUSM_VERSION);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Entschlüsselt einen `.argusm`-Container im RAM (oder gibt unverschlüsselte `.onnx`-Bytes direkt zurück).
pub fn decrypt_model_bytes_if_needed(raw: &[u8], key: &[u8; 32]) -> Result<Vec<u8>> {
    if raw.len() >= 17 && &raw[0..4] == ARGUSM_MAGIC {
        let ver = raw[4];
        if ver != ARGUSM_VERSION {
            anyhow::bail!(
                "{}",
                crate::ui::i18n::l10n!(
                    "Unsupported .argusm container version: {ver}",
                    "Nicht unterstützte .argusm-Container-Version: {ver}",
                    ver = ver
                )
            );
        }
        let nonce = Nonce::from_slice(&raw[5..17]);
        let cipher = ChaCha20Poly1305::new(key.into());
        let plain = cipher.decrypt(nonce, &raw[17..]).map_err(|_| {
            anyhow!(
                "{}",
                crate::ui::i18n::t(
                    "Decryption failed (wrong build key or damaged .argusm file)",
                    "Entschlüsselung fehlgeschlagen (falscher Build-Schlüssel oder beschädigte .argusm-Datei)"
                )
            )
        })?;
        return Ok(plain);
    }
    Ok(raw.to_vec())
}

/// Sucht eine Modell-Datei (`.onnx` oder `.argusm`, bevorzugt existierende Datei),
/// liest sie ein und entschlüsselt sie bei Bedarf direkt im RAM.
pub fn resolve_model_file(preferred: &Path) -> Option<PathBuf> {
    if preferred.exists() {
        return Some(preferred.to_path_buf());
    }
    let alt = match preferred.extension().and_then(|e| e.to_str()) {
        Some("onnx") => preferred.with_extension("argusm"),
        Some("argusm") => preferred.with_extension("onnx"),
        _ => return None,
    };
    if alt.exists() {
        Some(alt)
    } else {
        None
    }
}

/// Lädt ONNX-Modellbytes von Platte (`.onnx` oder `.argusm`) und entschlüsselt `.argusm`
/// transparent im RAM — Klartext wird niemals auf die Festplatte geschrieben.
pub fn load_model_bytes(preferred_path: &Path) -> Result<(PathBuf, Vec<u8>)> {
    let actual = resolve_model_file(preferred_path).ok_or_else(|| {
        anyhow!(
            "{}",
            crate::ui::i18n::l10n!(
                "Model file not found: {} (not as .argusm either)",
                "Modell-Datei nicht gefunden: {} (auch nicht als .argusm)",
                preferred_path.display()
            )
        )
    })?;
    let raw = fs::read(&actual)
        .with_context(|| crate::ui::i18n::l10n!("Could not read model file: {}", "Konnte Modell-Datei nicht lesen: {}", actual.display()))?;
    let key = compile_time_model_key();
    let plain = decrypt_model_bytes_if_needed(&raw, &key)
        .with_context(|| crate::ui::i18n::l10n!("Error decrypting {}", "Fehler beim Entschlüsseln von {}", actual.display()))?;
    Ok((actual, plain))
}

pub fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let d = h.finalize();
    d.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let d = h.finalize();
    Ok(d.iter().map(|b| format!("{b:02x}")).collect())
}

// ============================================================================
// 2. Remote Model Hub (https://models.argusguiding.com)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteManifest {
    pub schema_version: u32,
    pub updated_utc: String,
    pub models: Vec<RemoteModelEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteModelEntry {
    pub id: String,
    pub name: String,
    pub tier: String,
    pub desc: String,
    pub file: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default)]
    pub has_meta: bool,
    #[serde(default)]
    pub meta_url: Option<String>,
    #[serde(default)]
    pub meta_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalModelStatus {
    Missing,
    Installed,
    UpdateAvailable,
}

pub fn check_local_model_status(models_dir: &Path, entry: &RemoteModelEntry) -> LocalModelStatus {
    let target = models_dir.join(&entry.file);
    let Some(actual) = resolve_model_file(&target) else {
        return LocalModelStatus::Missing;
    };
    // Wenn genau dieselbe Datei da ist, SHA-256 vergleichen
    if actual.file_name() == target.file_name() {
        if let Ok(local_hash) = sha256_file_hex(&actual) {
            if local_hash.eq_ignore_ascii_case(&entry.sha256) {
                return LocalModelStatus::Installed;
            }
            return LocalModelStatus::UpdateAvailable;
        }
    }
    // Alternative Endung (.argusm vs .onnx) existiert bereits lokal
    LocalModelStatus::Installed
}

#[derive(Debug, Clone, Default)]
pub struct CloudHubState {
    pub manifest: Option<RemoteManifest>,
    pub is_fetching_manifest: bool,
    pub is_downloading: bool,
    pub active_download_label: String,
    pub progress: f32,
    pub status_message: String,
    pub last_error: Option<String>,
    /// Wird auf `true` gesetzt, sobald ein Download erfolgreich beendet wurde (UI triggert Rescan/Reload).
    pub needs_model_reload: bool,
    pub is_uploading_training: bool,
    pub last_upload_id: Option<String>,
}

/// Lädt `manifest.json` vom Argus-CDN.
pub fn fetch_manifest(base_url: &str) -> Result<RemoteManifest> {
    let url = format!("{}/manifest.json", base_url.trim_end_matches('/'));
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(format!("ArgusGuiding/{}", env!("CARGO_PKG_VERSION")))
        .build()?;
    let resp = client.get(&url).send().with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        anyhow::bail!(
            "{} HTTP {} ({url})",
            t("CDN returned", "CDN antwortete mit"),
            resp.status()
        );
    }
    let raw_text = resp
        .text()
        .with_context(|| format!("Read {url}"))?;
    let clean_text = raw_text.trim_start_matches('\u{FEFF}').trim();
    let manifest: RemoteManifest = serde_json::from_str(clean_text).with_context(|| {
        format!(
            "{} {url}",
            t("Invalid manifest.json from", "Ungültiges manifest.json von")
        )
    })?;
    Ok(manifest)
}

/// Startet den Manifest-Abruf im Hintergrund-Thread.
pub fn spawn_fetch_manifest(base_url: String, state: Arc<Mutex<CloudHubState>>) {
    {
        let mut st = state.lock().unwrap();
        if st.is_fetching_manifest {
            return;
        }
        st.is_fetching_manifest = true;
        st.last_error = None;
        st.status_message = t(
            "Checking Argus Cloud models...",
            "Prüfe Argus Cloud-Modelle...",
        )
        .into();
    }
    std::thread::spawn(move || {
        let res = fetch_manifest(&base_url);
        let mut st = state.lock().unwrap();
        st.is_fetching_manifest = false;
        match res {
            Ok(m) => {
                let n = m.models.len();
                st.manifest = Some(m);
                st.status_message = l10n!(
                    "{n} models available on Argus CDN.",
                    "{n} Modelle im Argus-CDN verfügbar.",
                    n = n,
                );
                st.last_error = None;
            }
            Err(e) => {
                st.last_error = Some(l10n!(
                    "CDN unreachable: {e}",
                    "CDN nicht erreichbar: {e}",
                    e = e,
                ));
                st.status_message = t(
                    "Offline mode (local models only).",
                    "Offline-Modus (nur lokale Modelle).",
                )
                .into();
            }
        }
    });
}

/// Lädt eine Liste von Modellen nacheinander im Hintergrund-Thread herunter,
/// prüft SHA-256 und speichert atomar nach `models_dir`.
pub fn spawn_download_models(
    entries: Vec<RemoteModelEntry>,
    models_dir: PathBuf,
    state: Arc<Mutex<CloudHubState>>,
) {
    if entries.is_empty() {
        return;
    }
    {
        let mut st = state.lock().unwrap();
        if st.is_downloading {
            return;
        }
        st.is_downloading = true;
        st.progress = 0.0;
        st.last_error = None;
        st.active_download_label = l10n!(
            "Starting download ({} models)...",
            "Starte Download ({} Modelle)...",
            entries.len(),
        );
    }

    std::thread::spawn(move || {
        let res = (|| -> Result<usize> {
            fs::create_dir_all(&models_dir).with_context(|| {
                let abs = std::env::current_dir()
                    .map(|c| c.join(&models_dir))
                    .unwrap_or_else(|_| models_dir.clone());
                crate::ui::i18n::l10n!("Cannot create model folder ({})", "Kann Modell-Ordner nicht erstellen ({})", abs.display())
            })?;
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(120))
                .user_agent(format!("ArgusGuiding/{}", env!("CARGO_PKG_VERSION")))
                .build()?;

            let total_bytes: u64 = entries.iter().map(|e| e.size.max(1)).sum();
            let mut done_bytes: u64 = 0;

            for (idx, entry) in entries.iter().enumerate() {
                {
                    let mut st = state.lock().unwrap();
                    st.active_download_label = l10n!(
                        "[{}/{}] Downloading {} ({:.2} MB)...",
                        "[{}/{}] Lade {} ({:.2} MB)...",
                        idx + 1,
                        entries.len(),
                        entry.name,
                        entry.size as f64 / (1024.0 * 1024.0),
                    );
                }

                // 1) Haupt-Modell laden (streaming für exakten Fortschritt)
                let mut resp = client
                    .get(&entry.url)
                    .send()
                    .with_context(|| format!("Download fehlgeschlagen: {}", entry.url))?;
                if !resp.status().is_success() {
                    anyhow::bail!("HTTP {} bei {}", resp.status(), entry.url);
                }

                let mut data = Vec::with_capacity(entry.size as usize);
                let mut hasher = Sha256::new();
                let mut chunk = [0u8; 32768];
                loop {
                    let n = resp.read(&mut chunk)?;
                    if n == 0 {
                        break;
                    }
                    data.extend_from_slice(&chunk[..n]);
                    hasher.update(&chunk[..n]);
                    done_bytes = done_bytes.saturating_add(n as u64);
                    let p = (done_bytes as f32 / total_bytes.max(1) as f32).clamp(0.0, 0.99);
                    if let Ok(mut st) = state.lock() {
                        st.progress = p;
                    }
                }

                // SHA-256 Integrität prüfen
                let actual_hash: String =
                    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
                if !actual_hash.eq_ignore_ascii_case(&entry.sha256) {
                    anyhow::bail!(
                        "{}",
                        crate::ui::i18n::l10n!(
                            "SHA-256 checksum mismatch for {} (expected {}, got {})",
                            "SHA-256 Prüfsumme ungültig für {} (erwartet {}, erhalten {})",
                            entry.file,
                            &entry.sha256[..12.min(entry.sha256.len())],
                            &actual_hash[..12]
                        )
                    );
                }

                // Atomar schreiben (.tmp -> final, mit Windows-Defender-Retry gegen os error 5)
                let final_path = models_dir.join(&entry.file);
                let tmp_path = models_dir.join(format!("{}.tmp", entry.file));
                write_file_atomic(&tmp_path, &final_path, &data)?;

                // 2) Optionale .json-Metadatei laden
                if entry.has_meta {
                    if let Some(ref meta_url) = entry.meta_url {
                        let mresp = client
                            .get(meta_url)
                            .send()
                            .with_context(|| format!("Meta-Download fehlgeschlagen: {meta_url}"))?;
                        if !mresp.status().is_success() {
                            anyhow::bail!("HTTP {} bei {}", mresp.status(), meta_url);
                        }
                        let mbytes = mresp.bytes()?;
                        if let Some(ref expected_meta_sha) = entry.meta_sha256 {
                            let mhash = sha256_bytes_hex(&mbytes);
                            if !mhash.eq_ignore_ascii_case(expected_meta_sha) {
                                anyhow::bail!(
                                    "{}",
                                    crate::ui::i18n::l10n!("Meta SHA-256 mismatch for {}", "Meta-SHA-256 ungültig für {}", entry.id)
                                );
                            }
                        }
                        let meta_path = final_path.with_extension("json");
                        let meta_tmp = models_dir.join(format!("{}.json.tmp", entry.id));
                        write_file_atomic(&meta_tmp, &meta_path, &mbytes)?;
                    }
                }
            }
            Ok(entries.len())
        })();

        let mut st = state.lock().unwrap();
        st.is_downloading = false;
        match res {
            Ok(n) => {
                st.progress = 1.0;
                st.active_download_label.clear();
                st.status_message = l10n!(
                    "✓ {n} model(s) verified & installed!",
                    "✓ {n} Modell(e) verifiziert & installiert!",
                    n = n,
                );
                st.last_error = None;
                st.needs_model_reload = true;
            }
            Err(e) => {
                st.active_download_label.clear();
                st.last_error = Some(l10n!(
                    "Download error: {e}",
                    "Download-Fehler: {e}",
                    e = e,
                ));
                st.status_message = t("Download cancelled.", "Download abgebrochen.").into();
            }
        }
    });
}

/// Schreibt Daten atomar über eine temporäre Datei ins Ziel — robust unter Windows gegen
/// kurze Defender-Scan-Locks auf `.tmp` und gegen bestehende Zieldateien (`os error 5`).
fn write_file_atomic(tmp_path: &Path, final_path: &Path, data: &[u8]) -> Result<()> {
    fs::write(tmp_path, data).with_context(|| {
        crate::ui::i18n::l10n!(
            "Cannot write temporary file ({})",
            "Kann temporäre Datei nicht schreiben ({})",
            tmp_path.display()
        )
    })?;

    let mut last_err = None;
    for attempt in 0..6 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(60 * attempt as u64));
        }
        match fs::rename(tmp_path, final_path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // Auf Windows kann rename fehlschlagen, wenn Ziel existiert oder Defender kurz scannt
                let _ = fs::remove_file(final_path);
                last_err = Some(e);
            }
        }
    }

    // Fallback: direkt schreiben und .tmp aufräumen
    let _ = fs::remove_file(tmp_path);
    fs::write(final_path, data).with_context(|| {
        crate::ui::i18n::l10n!(
            "Cannot save file ({}) [rename error: {}]",
            "Kann Datei nicht speichern ({}) [rename-Fehler: {}]",
            final_path.display(),
            format!("{last_err:?}")
        )
    })?;
    Ok(())
}

// ============================================================================
// 3. Opt-In Anonymisierter Trainingsdaten-Sammler & Uploader
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrainingSampleMeta {
    pub seq: u32,
    pub fwhm_px: f32,
    pub snr: f32,
    pub dx_px: f32,
    pub dy_px: f32,
    pub seeing_arcsec: f32,
    pub exposure_s: f64,
    pub pixel_scale_as: f64,
    pub telescope_type: String,
    pub filter_type: String,
    pub patch_side: u16,
}

#[derive(Debug, Clone)]
pub struct TrainingSample {
    pub meta: TrainingSampleMeta,
    /// Kompaktes 32×32 u16 Stern-Ausschnittsbild (2048 Bytes) — keinerlei Himmelskoordinaten/PII.
    pub patch_u16: Vec<u16>,
}

/// Sammelt während einer Guiding-Session anonymisierte 32×32-Stern-Patches im RAM (Ringbuffer).
/// Aktiviert sich NUR bei explizitem Nutzer-Opt-In (`cloud.training_opt_in == true`).
pub struct TrainingCollector {
    samples: VecDeque<TrainingSample>,
    max_samples: usize,
    next_seq: u32,
    last_capture_unix_s: u64,
    min_interval_s: u64,
}

impl Default for TrainingCollector {
    fn default() -> Self {
        Self::new(400, 10)
    }
}

impl TrainingCollector {
    /// Heap der gesammelten Stern-Ausschnitte in Bytes.
    pub fn heap_bytes(&self) -> u64 {
        crate::memstat::deque_bytes(&self.samples)
            + self
                .samples
                .iter()
                .map(|s| {
                    crate::memstat::vec_bytes(&s.patch_u16)
                        + (s.meta.telescope_type.capacity() + s.meta.filter_type.capacity()) as u64
                })
                .sum::<u64>()
    }

    pub fn new(max_samples: usize, min_interval_s: u64) -> Self {
        Self {
            samples: VecDeque::with_capacity(max_samples.min(512)),
            max_samples,
            next_seq: 0,
            last_capture_unix_s: 0,
            min_interval_s,
        }
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Extrahiert alle `min_interval_s` Sekunden ein anonymisiertes `32×32` Patch um `(cx, cy)`.
    #[allow(clippy::too_many_arguments)]
    pub fn maybe_capture_star_patch(
        &mut self,
        frame_u16: &[u16],
        width: usize,
        height: usize,
        cx: f32,
        cy: f32,
        fwhm_px: f32,
        snr: f32,
        dx_px: f32,
        dy_px: f32,
        seeing_arcsec: f32,
        exposure_s: f64,
        pixel_scale_as: f64,
        telescope_type: &str,
        filter_type: &str,
    ) {
        let now_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if now_s.saturating_sub(self.last_capture_unix_s) < self.min_interval_s {
            return;
        }
        const SIDE: usize = 32;
        let half = (SIDE / 2) as isize;
        let ix = cx.round() as isize;
        let iy = cy.round() as isize;
        if ix < half
            || iy < half
            || ix + half > width as isize
            || iy + half > height as isize
            || frame_u16.len() < width * height
        {
            return;
        }

        let mut patch = Vec::with_capacity(SIDE * SIDE);
        for dy in -half..half {
            let row = (iy + dy) as usize * width;
            let start = row + (ix - half) as usize;
            patch.extend_from_slice(&frame_u16[start..start + SIDE]);
        }

        self.last_capture_unix_s = now_s;
        self.next_seq = self.next_seq.wrapping_add(1);
        if self.samples.len() >= self.max_samples {
            self.samples.pop_front();
        }
        self.samples.push_back(TrainingSample {
            meta: TrainingSampleMeta {
                seq: self.next_seq,
                fwhm_px,
                snr,
                dx_px,
                dy_px,
                seeing_arcsec,
                exposure_s,
                pixel_scale_as,
                telescope_type: telescope_type.to_string(),
                filter_type: filter_type.to_string(),
                patch_side: SIDE as u16,
            },
            patch_u16: patch,
        });
    }

    pub fn snapshot_and_clear(&mut self) -> Vec<TrainingSample> {
        self.samples.drain(..).collect()
    }
}

/// Erzeugt ein anonymisiertes ZIP-Archiv (im RAM) mit `session_meta.json`, `samples.jsonl` und `patches_u16_le.bin`.
pub fn build_training_zip(samples: &[TrainingSample], app_version: &str) -> Result<Vec<u8>> {
    if samples.is_empty() {
        anyhow::bail!("{}", crate::ui::i18n::t("No training samples to package", "Keine Trainings-Samples zum Verpacken vorhanden"));
    }
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        // 1) session_meta.json
        let session_meta = serde_json::json!({
            "schema_version": 1,
            "app_version": app_version,
            "sample_count": samples.len(),
            "patch_side": 32,
            "pixel_format": "u16_le",
            "anonymous": true,
        });
        zip.start_file("session_meta.json", opts)?;
        zip.write_all(serde_json::to_string_pretty(&session_meta)?.as_bytes())?;

        // 2) samples.jsonl
        zip.start_file("samples.jsonl", opts)?;
        for s in samples {
            let line = serde_json::to_string(&s.meta)?;
            zip.write_all(line.as_bytes())?;
            zip.write_all(b"\n")?;
        }

        // 3) patches_u16_le.bin
        zip.start_file("patches_u16_le.bin", opts)?;
        let mut raw = Vec::with_capacity(samples.len() * 32 * 32 * 2);
        for s in samples {
            for &px in &s.patch_u16 {
                raw.extend_from_slice(&px.to_le_bytes());
            }
        }
        zip.write_all(&raw)?;
        zip.finish()?;
    }
    Ok(cursor.into_inner())
}

/// Lädt die gesammelten Samples im Hintergrund-Thread als ZIP an `https://upload.argusguiding.com/submit` hoch.
pub fn spawn_upload_training_samples(
    upload_url: String,
    samples: Vec<TrainingSample>,
    state: Arc<Mutex<CloudHubState>>,
) {
    if samples.is_empty() {
        return;
    }
    {
        let mut st = state.lock().unwrap();
        if st.is_uploading_training {
            return;
        }
        st.is_uploading_training = true;
        st.last_error = None;
        st.status_message = l10n!(
            "Packing & uploading {} anonymized star samples...",
            "Packe & sende {} anonymisierte Stern-Samples...",
            samples.len(),
        );
    }

    std::thread::spawn(move || {
        let res = (|| -> Result<String> {
            let ver = env!("CARGO_PKG_VERSION");
            let zip_bytes = build_training_zip(&samples, ver)?;
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(60))
                .user_agent(format!("ArgusGuiding/{ver}"))
                .build()?;
            let resp = client
                .post(&upload_url)
                .header("Content-Type", "application/zip")
                .header("X-Argus-Version", ver)
                .body(zip_bytes)
                .send()
                .with_context(|| format!("Upload fehlgeschlagen: {upload_url}"))?;
            if !resp.status().is_success() {
                let code = resp.status();
                let txt = resp.text().unwrap_or_default();
                anyhow::bail!("Upload-Server HTTP {code}: {txt}");
            }
            let val: serde_json::Value = resp.json().unwrap_or_default();
            let id = val
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("ok")
                .to_string();
            Ok(id)
        })();

        let mut st = state.lock().unwrap();
        st.is_uploading_training = false;
        match res {
            Ok(id) => {
                st.last_upload_id = Some(id.clone());
                st.status_message = l10n!(
                    "✓ Thank you! Training ZIP uploaded (ID: {id})",
                    "✓ Danke! Trainings-ZIP gesendet (ID: {id})",
                    id = id,
                );
                st.last_error = None;
            }
            Err(e) => {
                st.last_error = Some(l10n!(
                    "Upload error: {e}",
                    "Upload-Fehler: {e}",
                    e = e,
                ));
                st.status_message = t("Training upload failed.", "Trainings-Upload fehlgeschlagen.").into();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argusm_roundtrip_encrypt_decrypt() {
        let key = compile_time_model_key();
        let fake_onnx = b"ONNX-TEST-PAYLOAD-1234567890-ARGUS-V4.2";
        let enc = encrypt_model_bytes(fake_onnx, &key).expect("encrypt");
        assert_eq!(&enc[0..4], b"ARGM");
        assert_ne!(&enc[17..], fake_onnx);

        let dec = decrypt_model_bytes_if_needed(&enc, &key).expect("decrypt");
        assert_eq!(dec.as_slice(), fake_onnx);

        // Falsches Key-Byte muss Auth-Tag-Fehler werfen
        let mut bad_key = key;
        bad_key[0] ^= 0xFF;
        assert!(decrypt_model_bytes_if_needed(&enc, &bad_key).is_err());
    }

    #[test]
    fn training_zip_builds_valid_archive() {
        let sample = TrainingSample {
            meta: TrainingSampleMeta {
                seq: 1,
                fwhm_px: 2.8,
                snr: 42.0,
                dx_px: 0.12,
                dy_px: -0.05,
                seeing_arcsec: 2.1,
                exposure_s: 1.5,
                pixel_scale_as: 1.55,
                telescope_type: "refractor".into(),
                filter_type: "ir685".into(),
                patch_side: 32,
            },
            patch_u16: vec![1200u16; 32 * 32],
        };
        let bytes = build_training_zip(&[sample], "0.1.0").expect("zip");
        assert_eq!(&bytes[0..2], b"PK");
        assert!(bytes.len() > 100);
    }
}
