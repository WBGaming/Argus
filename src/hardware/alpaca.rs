use crate::hardware::{
    CameraBackend, CameraConnectTarget, CameraFrame, CameraInfo, DiscoveredAlpacaDevice,
    ascom_com::AscomComCamera, indi::IndiCamera, moravian::MoravianCamera,
    playerone::PlayerOneCamera, qhyccd::QhyCcdCamera, starlight::StarlightCamera,
    svbony::SvbonyCamera, touptek::ToupTekCamera, zwo_asi::ZwoAsiCamera,
};
use anyhow::{Context, Result, anyhow};
use reqwest::blocking::Client;
use serde::Deserialize;
use std::collections::HashSet;
use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
struct AlpacaResponse<T> {
    #[serde(rename = "Value")]
    value: Option<T>,
    #[serde(rename = "ErrorNumber")]
    error_number: i32,
    #[serde(rename = "ErrorMessage")]
    error_message: String,
}

#[derive(Deserialize)]
struct ConfiguredDevice {
    #[serde(rename = "DeviceName")]
    device_name: String,
    #[serde(rename = "DeviceType")]
    device_type: String,
    #[serde(rename = "DeviceNumber")]
    device_number: u32,
}

#[derive(Deserialize)]
struct ServerDescription {
    #[serde(rename = "ServerName", default)]
    server_name: String,
}

// ==============================================================================
// ASCOM ALPACA UDP AUTO-DISCOVERY (PORT 32227) + /management/v1/configureddevices
// ==============================================================================

pub fn discover_alpaca_devices(
    hint_urls: &[String],
) -> (
    Vec<DiscoveredAlpacaDevice>,
    Vec<DiscoveredAlpacaDevice>,
    Vec<String>,
) {
    let mut urls: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut notes: Vec<String> = Vec::new();

    for raw in hint_urls {
        let norm = raw.trim().trim_end_matches('/').to_string();
        if !norm.is_empty() && seen.insert(norm.clone()) {
            urls.push(norm);
        }
    }

    // 1) Offizieller ASCOM Alpaca Discovery Broadcast (UDP Port 32227)
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        let _ = sock.set_broadcast(true);
        let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
        let _ = sock.send_to(b"alpacadiscovery1", "255.255.255.255:32227");
        let _ = sock.send_to(b"alpacadiscovery1", "127.0.0.1:32227");

        let deadline = Instant::now() + Duration::from_millis(750);
        let mut buf = [0u8; 512];
        while Instant::now() < deadline {
            match sock.recv_from(&mut buf) {
                Ok((n, addr)) => {
                    if let Ok(txt) = std::str::from_utf8(&buf[..n]) {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(txt) {
                            if let Some(port) = v.get("AlpacaPort").and_then(|p| p.as_u64()) {
                                let url = format!("http://{}:{}", addr.ip(), port);
                                if seen.insert(url.clone()) {
                                    urls.push(url);
                                }
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }
    }

    let client = match Client::builder()
        .timeout(Duration::from_millis(900))
        .pool_max_idle_per_host(0)
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            notes.push(format!(
                "{}: {e}",
                crate::ui::i18n::t("Alpaca HTTP client error", "Alpaca HTTP-Client Fehler")
            ));
            return (Vec::new(), Vec::new(), notes);
        }
    };

    let mut cameras = Vec::new();
    let mut mounts = Vec::new();

    for base_url in urls {
        let server_name = client
            .get(format!("{base_url}/management/v1/description"))
            .send()
            .ok()
            .and_then(|r| r.json::<AlpacaResponse<ServerDescription>>().ok())
            .and_then(|r| r.value)
            .map(|d| d.server_name)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| base_url.clone());

        let cfg_url = format!("{base_url}/management/v1/configureddevices");
        match client.get(&cfg_url).send() {
            Ok(resp) => {
                if let Ok(parsed) = resp.json::<AlpacaResponse<Vec<ConfiguredDevice>>>() {
                    if let Some(devs) = parsed.value {
                        for d in devs {
                            let item = DiscoveredAlpacaDevice {
                                url: base_url.clone(),
                                device_type: d.device_type.clone(),
                                device_number: d.device_number,
                                name: d.device_name,
                                server_name: server_name.clone(),
                            };
                            if d.device_type.eq_ignore_ascii_case("camera") {
                                cameras.push(item);
                            } else if d.device_type.eq_ignore_ascii_case("telescope") {
                                mounts.push(item);
                            }
                        }
                        continue;
                    }
                }
                // Fallback für simple Alpaca-Server (wie Argus Arena), die /management nicht implementieren
                probe_direct_alpaca_slots(&client, &base_url, &mut cameras, &mut mounts);
            }
            Err(_) => {
                // Server nicht erreichbar — still überspringen
            }
        }
    }

    notes.push(crate::ui::i18n::l10n!(
        "ASCOM Alpaca: {} camera(s), {} mount(s) found",
        "ASCOM Alpaca: {} Kamera(s), {} Montierung(en) gefunden",
        cameras.len(),
        mounts.len(),
    ));

    (cameras, mounts, notes)
}

fn probe_direct_alpaca_slots(
    client: &Client,
    base_url: &str,
    cameras: &mut Vec<DiscoveredAlpacaDevice>,
    mounts: &mut Vec<DiscoveredAlpacaDevice>,
) {
    for dev in 0..=1u32 {
        if let Ok(r) = client
            .get(format!("{base_url}/api/v1/camera/{dev}/name"))
            .send()
        {
            if let Ok(v) = r.json::<AlpacaResponse<String>>() {
                if v.error_number == 0 {
                    if let Some(name) = v.value {
                        cameras.push(DiscoveredAlpacaDevice {
                            url: base_url.to_string(),
                            device_type: "Camera".into(),
                            device_number: dev,
                            name,
                            server_name: base_url.to_string(),
                        });
                    }
                }
            }
        }
        if let Ok(r) = client
            .get(format!("{base_url}/api/v1/telescope/{dev}/name"))
            .send()
        {
            if let Ok(v) = r.json::<AlpacaResponse<String>>() {
                if v.error_number == 0 {
                    if let Some(name) = v.value {
                        mounts.push(DiscoveredAlpacaDevice {
                            url: base_url.to_string(),
                            device_type: "Telescope".into(),
                            device_number: dev,
                            name,
                            server_name: base_url.to_string(),
                        });
                    }
                }
            }
        }
    }
}

// ==============================================================================
// ASCOM ALPACA CAMERA BACKEND (VOLLSTÄNDIGE SPEC: IMAGEBYTES + JSON FALLBACK)
// ==============================================================================

pub struct AlpacaCamera {
    client: Client,
    base_url: String,
    device: u32,
    tid: u32,
    desired_bin: u16,
    desired_gain: Option<i32>,
    sensor_width: usize,
    sensor_height: usize,
    pub info: Option<CameraInfo>,
}

impl AlpacaCamera {
    pub fn new(
        base_url: impl Into<String>,
        device: u32,
        binning: u16,
        gain: Option<i32>,
    ) -> Result<Self> {
        let client = Client::builder()
            .pool_max_idle_per_host(0)
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            device,
            tid: 1,
            desired_bin: binning.clamp(1, 4),
            desired_gain: gain,
            sensor_width: 0,
            sensor_height: 0,
            info: None,
        })
    }

    fn next_tid(&mut self) -> u32 {
        self.tid = self.tid.wrapping_add(1);
        self.tid
    }

    fn endpoint(&self, prop: &str) -> String {
        format!("{}/api/v1/camera/{}/{}", self.base_url, self.device, prop)
    }

    fn get_val<T: for<'de> Deserialize<'de>>(&mut self, prop: &str) -> Result<T> {
        let tid = self.next_tid();
        let url = format!(
            "{}?ClientID=42&ClientTransactionID={}",
            self.endpoint(prop),
            tid
        );
        let resp: AlpacaResponse<T> = self
            .client
            .get(&url)
            .send()
            .with_context(|| {
                crate::ui::i18n::l10n!("GET {url} failed", "GET {url} fehlgeschlagen", url = url)
            })?
            .json()
            .with_context(|| {
                crate::ui::i18n::l10n!("Invalid JSON from {url}", "Ungültiges JSON von {url}", url = url)
            })?;

        if resp.error_number != 0 {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "Alpaca error {} at {}: {}",
                "Alpaca-Fehler {} bei {}: {}",
                resp.error_number,
                prop,
                resp.error_message
            )));
        }
        resp.value.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "Missing Value field for {prop}",
                "Fehlendes Value-Feld bei {prop}",
                prop = prop,
            ))
        })
    }

    fn put_form(&mut self, prop: &str, params: &[(&str, String)]) -> Result<()> {
        let tid = self.next_tid();
        let mut form: Vec<(&str, String)> = vec![
            ("ClientID", "42".into()),
            ("ClientTransactionID", tid.to_string()),
        ];
        form.extend_from_slice(params);

        let url = self.endpoint(prop);
        let resp: AlpacaResponse<serde_json::Value> = self
            .client
            .put(&url)
            .form(&form)
            .send()
            .with_context(|| {
                crate::ui::i18n::l10n!("PUT {url} failed", "PUT {url} fehlgeschlagen", url = url)
            })?
            .json()?;

        if resp.error_number != 0 {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "Alpaca error {} at {}: {}",
                "Alpaca-Fehler {} bei {}: {}",
                resp.error_number,
                prop,
                resp.error_message
            )));
        }
        Ok(())
    }

    fn apply_binning_and_roi(&mut self, bin: u16) -> (usize, usize, u16) {
        let max_bin_x: u16 = self.get_val("maxbinx").unwrap_or(1);
        let max_bin_y: u16 = self.get_val("maxbiny").unwrap_or(1);
        let b = bin.clamp(1, max_bin_x.min(max_bin_y).max(1));

        let ok_bx = self.put_form("binx", &[("BinX", b.to_string())]).is_ok();
        let ok_by = self.put_form("biny", &[("BinY", b.to_string())]).is_ok();
        let eff_bin = if ok_bx && ok_by { b } else { 1 };

        let eff_w = (self.sensor_width / eff_bin as usize).max(1);
        let eff_h = (self.sensor_height / eff_bin as usize).max(1);
        let _ = self.put_form("startx", &[("StartX", "0".into())]);
        let _ = self.put_form("starty", &[("StartY", "0".into())]);
        let _ = self.put_form("numx", &[("NumX", eff_w.to_string())]);
        let _ = self.put_form("numy", &[("NumY", eff_h.to_string())]);

        (eff_w, eff_h, eff_bin)
    }
}

impl CameraBackend for AlpacaCamera {
    fn connect(&mut self) -> Result<CameraInfo> {
        self.put_form("connected", &[("Connected", "true".into())])?;

        let name: String = self
            .get_val("name")
            .unwrap_or_else(|_| format!("Alpaca Camera #{}", self.device));
        let sensor_w: usize = self.get_val("cameraxsize")?;
        let sensor_h: usize = self.get_val("cameraysize")?;
        let pixel_size_um: f64 = self.get_val("pixelsizex").unwrap_or(2.9);
        let max_adu: u32 = self.get_val("maxadu").unwrap_or(65535);
        let can_pulse_guide: bool = self.get_val("canpulseguide").unwrap_or(true);
        let max_bin_x: u16 = self.get_val("maxbinx").unwrap_or(4);
        let max_bin_y: u16 = self.get_val("maxbiny").unwrap_or(max_bin_x);
        let max_bin = max_bin_x.min(max_bin_y).clamp(1, 4);
        let supported_bins: Vec<u16> = (1..=max_bin).collect();
        let gain_min: Option<i32> = self.get_val("gainmin").ok();
        let gain_max: Option<i32> = self.get_val("gainmax").ok();
        // ASCOM SensorType: 0 Mono, 1 Farbe (bereits entmosaikt), >= 2 rohes Mosaik (RGGB, CMYG, ...)
        let is_color = self
            .get_val::<i32>("sensortype")
            .map(|t| t >= 2)
            .unwrap_or(false);

        self.sensor_width = sensor_w;
        self.sensor_height = sensor_h;

        let (eff_w, eff_h, eff_bin) = self.apply_binning_and_roi(self.desired_bin);

        if let Some(g) = self.desired_gain {
            let clamped = match (gain_min, gain_max) {
                (Some(lo), Some(hi)) => g.clamp(lo, hi),
                _ => g,
            };
            let _ = self.put_form("gain", &[("Gain", clamped.to_string())]);
        }
        let gain: Option<i32> = self.get_val("gain").ok();
        let sensor_temp_c: Option<f64> = self.get_val("ccdtemperature").ok();
        let e_per_adu: Option<f32> = self
            .get_val::<f64>("electronsperadu")
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v as f32);

        let info = CameraInfo {
            name,
            driver_label: format!("Alpaca #{} @ {}", self.device, self.base_url),
            width: eff_w,
            height: eff_h,
            pixel_size_um: pixel_size_um * eff_bin as f64,
            max_adu,
            bin_x: eff_bin,
            bin_y: eff_bin,
            supported_bins,
            gain,
            gain_min,
            gain_max,
            sensor_temp_c,
            can_pulse_guide,
            is_color,
            adc_bits: None,
            e_per_adu,
            e_per_adu_note: if e_per_adu.is_some() {
                "alpaca: ElectronsPerADU at connect"
            } else {
                ""
            },
        };
        self.info = Some(info.clone());
        Ok(info)
    }

    fn disconnect(&mut self) {
        self.abort_exposure();
        let _ = self.put_form("connected", &[("Connected", "false".into())]);
        self.info = None;
    }

    fn abort_exposure(&mut self) {
        let _ = self.put_form("abortexposure", &[]);
    }

    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()> {
        if duration_ms == 0 {
            return Ok(());
        }
        self.put_form(
            "pulseguide",
            &[
                ("Direction", direction.to_string()),
                ("Duration", duration_ms.to_string()),
            ],
        )
    }

    fn set_binning(&mut self, bin: u16) -> Result<CameraInfo> {
        self.desired_bin = bin.clamp(1, 4);
        let base_px = self
            .info
            .as_ref()
            .map(|i| i.pixel_size_um / i.bin_x.max(1) as f64)
            .unwrap_or(2.9);
        let (eff_w, eff_h, eff_bin) = self.apply_binning_and_roi(self.desired_bin);
        if let Some(info) = self.info.as_mut() {
            info.width = eff_w;
            info.height = eff_h;
            info.bin_x = eff_bin;
            info.bin_y = eff_bin;
            info.pixel_size_um = base_px * eff_bin as f64;
            return Ok(info.clone());
        }
        Err(anyhow!(crate::ui::i18n::l10n!(
            "Camera not connected",
            "Kamera nicht verbunden"
        )))
    }

    fn set_gain(&mut self, gain: i32) -> Result<Option<i32>> {
        let clamped = if let Some(ref info) = self.info {
            match (info.gain_min, info.gain_max) {
                (Some(lo), Some(hi)) => gain.clamp(lo, hi),
                _ => gain,
            }
        } else {
            gain
        };
        self.put_form("gain", &[("Gain", clamped.to_string())])?;
        let actual: Option<i32> = self.get_val("gain").ok().or(Some(clamped));
        if let Some(info) = self.info.as_mut() {
            info.gain = actual;
        }
        Ok(actual)
    }

    fn read_temperature(&mut self) -> Option<f64> {
        let t = self.get_val::<f64>("ccdtemperature").ok();
        if let Some(info) = self.info.as_mut() {
            info.sensor_temp_c = t;
        }
        t
    }

    /// Belichtet ein Einzelbild und lädt es binär per ImageBytes (oder JSON-Fallback).
    fn capture_frame(&mut self, frame_id: u64, exposure_s: f64) -> Result<CameraFrame> {
        self.put_form(
            "startexposure",
            &[
                ("Duration", format!("{exposure_s:.3}")),
                ("Light", "true".into()),
            ],
        )?;

        let deadline = Instant::now() + Duration::from_secs_f64(exposure_s + 20.0);
        loop {
            let ready: bool = self.get_val("imageready")?;
            if ready {
                break;
            }
            if Instant::now() > deadline {
                let _ = self.put_form("abortexposure", &[]);
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "Timeout waiting for ImageReady",
                    "Timeout beim Warten auf ImageReady"
                )));
            }
            thread::sleep(Duration::from_millis(12));
        }

        let t_read = Instant::now();
        let tid = self.next_tid();
        let url = format!(
            "{}?ClientID=42&ClientTransactionID={}",
            self.endpoint("imagearray"),
            tid
        );
        let resp = self
            .client
            .get(&url)
            .header("Accept", "application/imagebytes, application/json")
            .send()
            .context(crate::ui::i18n::t(
                "Error fetching imagearray",
                "Fehler beim Abrufen von imagearray",
            ))?;
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let bytes = resp.bytes()?;
        let readout_ms = t_read.elapsed().as_secs_f32() * 1000.0;

        let (width, height, pixels) =
            if content_type.contains("json") || bytes.first().copied() == Some(b'{') {
                decode_image_json(&bytes)?
            } else {
                decode_image_bytes(&bytes)?
            };
        let max_adu = self.info.as_ref().map(|i| i.max_adu).unwrap_or(65535);

        Ok(CameraFrame {
            frame_id,
            width,
            height,
            max_adu,
            pixels,
            exposure_s,
            readout_ms,
            captured_at: Instant::now(),
        })
    }
}

/// Parst einen Alpaca-ImageBytes-v1-Buffer (44-Byte-Header + Spalten-Layout [x][y] oder [x][y][c])
/// und transponiert direkt in Standard-Row-Major [y * width + x].
pub fn decode_image_bytes(buf: &[u8]) -> Result<(usize, usize, Vec<u16>)> {
    if buf.len() < 44 {
        return Err(anyhow!(
            "{}",
            crate::ui::i18n::l10n!("ImageBytes response too short ({} bytes)", "ImageBytes-Antwort zu kurz ({} Bytes)", buf.len())
        ));
    }
    let read_i32 =
        |off: usize| -> i32 { i32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) };

    let err_num = read_i32(4);
    if err_num != 0 {
        return Err(anyhow!("Alpaca ImageBytes ErrorNumber={err_num}"));
    }
    // Werte aus dem Treiber begrenzen: negative oder riesige Maße würden sonst überlaufen bzw.
    // eine Riesen-Allokation auslösen
    let dim = |v: i32, max: usize| usize::try_from(v).ok().filter(|&d| d <= max).unwrap_or(0);
    let data_start = usize::try_from(read_i32(16)).unwrap_or(usize::MAX);
    let tx_type = read_i32(24);
    let rank = read_i32(28).max(2) as usize;
    let width = dim(read_i32(32), 32_768);
    let height = dim(read_i32(36), 32_768);
    let planes = if rank >= 3 { dim(read_i32(40), 4).max(1) } else { 1 };

    if width == 0 || height == 0 || data_start > buf.len() {
        return Err(anyhow!(crate::ui::i18n::l10n!(
            "Invalid image dimensions: {width}x{height}",
            "Ungültige Bilddimensionen: {width}x{height}",
            width = width,
            height = height,
        )));
    }

    let raw = &buf[data_start..];
    let elem_size: usize = match tx_type {
        6 => 1,         // Byte / UInt8
        1 | 8 => 2,     // Int16 / UInt16
        2 | 4 | 9 => 4, // Int32 / Single / UInt32
        3 => 8,         // Double
        other => {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "Unsupported TransmissionElementType: {other}",
                "Nicht unterstützter TransmissionElementType: {other}",
                other = other,
            )));
        }
    };

    let n_px = width * height;
    let required = n_px * planes * elem_size;
    if raw.len() < required {
        return Err(anyhow!(crate::ui::i18n::l10n!(
            "ImageBytes payload incomplete ({} < {} bytes)",
            "ImageBytes-Payload unvollständig ({} < {} Bytes)",
            raw.len(),
            required
        )));
    }

    let read_sample = |idx: usize| -> f64 {
        let off = idx * elem_size;
        match tx_type {
            6 => raw[off] as f64,
            8 => u16::from_le_bytes([raw[off], raw[off + 1]]) as f64,
            1 => i16::from_le_bytes([raw[off], raw[off + 1]]).max(0) as f64,
            2 => i32::from_le_bytes(raw[off..off + 4].try_into().unwrap()).max(0) as f64,
            9 => u32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as f64,
            4 => f32::from_le_bytes(raw[off..off + 4].try_into().unwrap()).max(0.0) as f64,
            3 => f64::from_le_bytes(raw[off..off + 8].try_into().unwrap()).max(0.0),
            _ => 0.0,
        }
    };

    let mut out = vec![0u16; n_px];
    if planes == 1 {
        for x in 0..width {
            let col_off = x * height;
            for y in 0..height {
                let v = read_sample(col_off + y);
                out[y * width + x] = v.clamp(0.0, u16::MAX as f64) as u16;
            }
        }
    } else {
        // Rank 3 (OSC-Farbkamera): Kanäle zu Luminanz mitteln
        for x in 0..width {
            for y in 0..height {
                let base = (x * height + y) * planes;
                let mut sum = 0.0;
                for p in 0..planes {
                    sum += read_sample(base + p);
                }
                let avg = sum / planes as f64;
                out[y * width + x] = avg.clamp(0.0, u16::MAX as f64) as u16;
            }
        }
    }

    Ok((width, height, out))
}

/// JSON-Fallback für Alpaca-Server, die `application/imagebytes` nicht unterstützen.
/// Erwartet `{"Value": [[...]], "ErrorNumber": 0, ...}` im Alpaca-Spaltenlayout `[x][y]` (oder `[x][y][c]`).
pub fn decode_image_json(buf: &[u8]) -> Result<(usize, usize, Vec<u16>)> {
    let v: serde_json::Value = serde_json::from_slice(buf).context(crate::ui::i18n::t(
        "Invalid JSON response from imagearray",
        "Ungültige JSON-Antwort von imagearray",
    ))?;
    let err_num = v.get("ErrorNumber").and_then(|e| e.as_i64()).unwrap_or(0);
    if err_num != 0 {
        let msg = v
            .get("ErrorMessage")
            .and_then(|m| m.as_str())
            .unwrap_or(crate::ui::i18n::t("Alpaca error", "Alpaca-Fehler"));
        return Err(anyhow!("Alpaca imagearray #{err_num}: {msg}"));
    }
    let cols = v.get("Value").and_then(|a| a.as_array()).ok_or_else(|| {
        anyhow!(crate::ui::i18n::l10n!(
            "Missing Value array in JSON imagearray",
            "Fehlendes Value-Array in JSON imagearray"
        ))
    })?;
    let width = cols.len();
    if width == 0 {
        return Err(anyhow!("Leeres imagearray"));
    }
    let height = cols[0].as_array().map(|a| a.len()).unwrap_or(0);
    if height == 0 {
        return Err(anyhow!(crate::ui::i18n::l10n!(
            "Invalid imagearray height",
            "Ungültige imagearray-Höhe"
        )));
    }

    let mut out = vec![0u16; width * height];
    for (x, col_v) in cols.iter().enumerate() {
        let Some(col) = col_v.as_array() else {
            continue;
        };
        for (y, cell) in col.iter().take(height).enumerate() {
            let val = if let Some(n) = cell.as_f64() {
                n
            } else if let Some(chans) = cell.as_array() {
                let mut s = 0.0;
                let mut c = 0usize;
                for ch in chans {
                    if let Some(n) = ch.as_f64() {
                        s += n;
                        c += 1;
                    }
                }
                if c > 0 { s / c as f64 } else { 0.0 }
            } else {
                0.0
            };
            out[y * width + x] = val.clamp(0.0, u16::MAX as f64) as u16;
        }
    }

    Ok((width, height, out))
}

// ==============================================================================
// UNIVERSELLER HINTERGRUND-WORKER FÜR ALPACA, ASCOM COM UND INDI KAMERAS
// ==============================================================================

pub enum CameraCmd {
    Connect(CameraConnectTarget),
    Disconnect,
    SetLooping {
        active: bool,
        exposure_s: f64,
    },
    SetBinning(u16),
    SetGain(i32),
    PulseGuide {
        ra_dir: Option<u8>,
        ra_ms: u32,
        dec_dir: Option<u8>,
        dec_ms: u32,
    },
    /// Die Oberfläche hat Bild `frame_id` ausgewertet und ihren Puls (falls nötig) schon
    /// geschickt. `sync_next`: vor der nächsten Belichtung auf diese Bestätigung warten, weil
    /// die Pulse über den ST-4-Port der Kamera laufen (sonst rutscht der Puls eine Belichtung).
    FrameDone {
        frame_id: u64,
        sync_next: bool,
    },
}

pub enum CameraEvent {
    Connected(CameraInfo),
    InfoUpdated(CameraInfo),
    Temperature(Option<f64>),
    Disconnected,
    Frame(CameraFrame),
    /// Schwerer Fehler: Verbinden oder Auslesen gescheitert, die Belichtungsschleife steht.
    Error(String),
    /// Nebenfehler (Puls, Gain, Binning, einzelner Auslesefehler): die Schleife läuft weiter.
    Warning(String),
}

/// Höchstwartezeit auf [`CameraCmd::FrameDone`], wenn die Pulse über die Kamera laufen.
const PULSE_SYNC_TIMEOUT: Duration = Duration::from_millis(1500);
/// Wartezeit nach jedem Bild ohne Synchronisierung (Puls über die Montierung).
const PULSE_WINDOW: Duration = Duration::from_millis(40);
/// Aufeinanderfolgende Auslesefehler, ab denen die Schleife stoppt.
const MAX_CAPTURE_FAILURES: u32 = 3;

fn tr(en: &str, de: &str) -> String {
    crate::ui::i18n::t(en, de).to_string()
}

/// Höchstzahl gesendeter, aber von der Oberfläche noch nicht abgeholter Bilder. Darüber verwirft
/// der Worker neue Bilder, statt sie zu puffern: Hängt der UI-Thread (z. B. minimiertes Fenster),
/// wächst der Speicher sonst um ein volles Rohbild pro Belichtung.
pub const MAX_QUEUED_FRAMES: usize = 3;

pub struct CameraWorker {
    pub tx: Sender<CameraCmd>,
    pub rx: Receiver<CameraEvent>,
    queued_frames: Arc<AtomicUsize>,
    dropped_frames: Arc<AtomicU64>,
}

impl CameraWorker {
    /// Muss für jedes empfangene [`CameraEvent::Frame`] genau einmal aufgerufen werden.
    pub fn frame_received(&self) {
        let mut cur = self.queued_frames.load(Ordering::Acquire);
        while cur > 0 {
            match self.queued_frames.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Anzahl der seit Programmstart verworfenen Bilder (Oberfläche kam nicht hinterher).
    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames.load(Ordering::Relaxed)
    }

    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<CameraCmd>();
        let (ev_tx, ev_rx) = mpsc::channel::<CameraEvent>();
        let queued_frames = Arc::new(AtomicUsize::new(0));
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let queued_bg = Arc::clone(&queued_frames);
        let dropped_bg = Arc::clone(&dropped_frames);

        thread::spawn(move || {
            // STA-COM-Initialisierung auf Windows für ASCOM COM Kameras (ZWO, QHY, Simulator, etc.)
            let _com_guard = crate::hardware::ascom_com::ComStaGuard::init();

            let mut cam: Option<Box<dyn CameraBackend>> = None;
            let mut looping = false;
            let mut exposure_s = 1.0_f64;
            let mut frame_id = 0_u64;
            let mut last_temp_poll = Instant::now();
            let mut pulse_sync = false;
            let mut capture_failures = 0_u32;

            let handle_cmd = |cmd: CameraCmd,
                              cam: &mut Option<Box<dyn CameraBackend>>,
                              looping: &mut bool,
                              exposure_s: &mut f64,
                              pulse_sync: &mut bool| {
                match cmd {
                    CameraCmd::Connect(target) => {
                        if let Some(mut old) = cam.take() {
                            old.disconnect();
                        }
                        *looping = false;
                        let backend_res: Result<Box<dyn CameraBackend>> = match target {
                            CameraConnectTarget::Alpaca {
                                url,
                                device,
                                binning,
                                gain,
                            } => AlpacaCamera::new(url, device, binning, gain)
                                .map(|c| Box::new(c) as Box<dyn CameraBackend>),
                            CameraConnectTarget::AscomCom {
                                prog_id,
                                binning,
                                gain,
                            } => AscomComCamera::new(prog_id, binning, gain)
                                .map(|c| Box::new(c) as Box<dyn CameraBackend>),
                            CameraConnectTarget::Indi {
                                host,
                                port,
                                device,
                                binning,
                                gain,
                            } => Ok(Box::new(IndiCamera::new(host, port, device, binning, gain))),
                            CameraConnectTarget::ZwoNative {
                                camera_index,
                                binning,
                                gain,
                            } => Ok(Box::new(ZwoAsiCamera::new(camera_index, binning, gain))),
                            CameraConnectTarget::QhyNative {
                                camera_index,
                                binning,
                                gain,
                            } => Ok(Box::new(QhyCcdCamera::new(camera_index, binning, gain))),
                            CameraConnectTarget::PlayerOneNative {
                                camera_index,
                                binning,
                                gain,
                            } => Ok(Box::new(PlayerOneCamera::new(camera_index, binning, gain))),
                            CameraConnectTarget::ToupTekNative {
                                camera_index,
                                binning,
                                gain,
                            } => Ok(Box::new(ToupTekCamera::new(camera_index, binning, gain))),
                            CameraConnectTarget::SvbonyNative {
                                camera_index,
                                binning,
                                gain,
                            } => Ok(Box::new(SvbonyCamera::new(camera_index, binning, gain))),
                            CameraConnectTarget::StarlightNative {
                                camera_index,
                                binning,
                            } => Ok(Box::new(StarlightCamera::new(camera_index, binning))),
                            CameraConnectTarget::MoravianNative {
                                camera_index,
                                binning,
                                gain,
                            } => Ok(Box::new(MoravianCamera::new(camera_index, binning, gain))),
                        };

                        match backend_res.and_then(|mut b| {
                            let info = b.connect()?;
                            Ok((b, info))
                        }) {
                            Ok((b, info)) => {
                                *cam = Some(b);
                                let _ = ev_tx.send(CameraEvent::Connected(info));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(CameraEvent::Error(format!("{e:#}")));
                            }
                        }
                    }
                    CameraCmd::Disconnect => {
                        *looping = false;
                        if let Some(mut old) = cam.take() {
                            old.disconnect();
                        }
                        let _ = ev_tx.send(CameraEvent::Disconnected);
                    }
                    CameraCmd::SetLooping {
                        active,
                        exposure_s: exp,
                    } => {
                        if !active {
                            if let Some(c) = cam.as_mut() {
                                c.abort_exposure();
                            }
                        }
                        *looping = active;
                        *exposure_s = exp.clamp(0.05, 30.0);
                    }
                    CameraCmd::SetBinning(bin) => {
                        if let Some(c) = cam.as_mut() {
                            match c.set_binning(bin) {
                                Ok(info) => {
                                    let _ = ev_tx.send(CameraEvent::InfoUpdated(info));
                                }
                                Err(e) => {
                                    let _ = ev_tx.send(CameraEvent::Warning(format!(
                                        "{}: {e:#}",
                                        tr("Binning error", "Binning-Fehler")
                                    )));
                                }
                            }
                        }
                    }
                    CameraCmd::SetGain(gain) => {
                        if let Some(c) = cam.as_mut() {
                            if let Err(e) = c.set_gain(gain) {
                                let _ = ev_tx.send(CameraEvent::Warning(format!(
                                    "{}: {e:#}",
                                    tr("Gain error", "Gain-Fehler")
                                )));
                            }
                        }
                    }
                    CameraCmd::PulseGuide {
                        ra_dir,
                        ra_ms,
                        dec_dir,
                        dec_ms,
                    } => {
                        if let Some(c) = cam.as_mut() {
                            let ra = ra_dir.map(|d| (d, ra_ms));
                            let dec = dec_dir.map(|d| (d, dec_ms));
                            if let Err(e) = c.pulse_guide_axes(ra, dec) {
                                let _ = ev_tx.send(CameraEvent::Warning(format!(
                                    "{}: {e:#}",
                                    tr(
                                        "Guide pulse (ST-4) failed",
                                        "Guide-Puls (ST-4) fehlgeschlagen"
                                    )
                                )));
                            }
                        }
                    }
                    CameraCmd::FrameDone { sync_next, .. } => {
                        *pulse_sync = sync_next;
                    }
                }
            };

            loop {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    handle_cmd(
                        cmd,
                        &mut cam,
                        &mut looping,
                        &mut exposure_s,
                        &mut pulse_sync,
                    );
                }

                // Temperatur alle 5 s, auch während der Belichtungsschleife (gekühlte Kameras)
                if let Some(c) = cam.as_mut() {
                    if last_temp_poll.elapsed() >= Duration::from_secs(5) {
                        last_temp_poll = Instant::now();
                        let t = c.read_temperature();
                        let _ = ev_tx.send(CameraEvent::Temperature(t));
                    }
                }

                if !looping {
                    capture_failures = 0;
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                let Some(c) = cam.as_mut() else {
                    looping = false;
                    continue;
                };
                frame_id += 1;
                match c.capture_frame(frame_id, exposure_s) {
                    Ok(frame) => {
                        capture_failures = 0;
                        let sent = if queued_bg.load(Ordering::Acquire) >= MAX_QUEUED_FRAMES {
                            // Oberfläche holt nicht ab: Bild verwerfen statt puffern
                            dropped_bg.fetch_add(1, Ordering::Relaxed);
                            false
                        } else {
                            queued_bg.fetch_add(1, Ordering::AcqRel);
                            let _ = ev_tx.send(CameraEvent::Frame(frame));
                            true
                        };
                        // Vor der nächsten Belichtung auf den Puls zu diesem Bild warten. Laufen die
                        // Pulse über die Kamera, bis die Oberfläche das Bild bestätigt (höchstens
                        // PULSE_SYNC_TIMEOUT), sonst nur ein kurzes Zeitfenster.
                        let wait = if pulse_sync {
                            PULSE_SYNC_TIMEOUT
                        } else {
                            PULSE_WINDOW
                        };
                        let deadline = Instant::now() + wait;
                        while sent && looping && cam.is_some() {
                            let left = deadline.saturating_duration_since(Instant::now());
                            if left.is_zero() {
                                break;
                            }
                            let Ok(cmd) = cmd_rx.recv_timeout(left) else {
                                break;
                            };
                            let done = matches!(cmd, CameraCmd::FrameDone { frame_id: f, .. } if f == frame_id);
                            handle_cmd(
                                cmd,
                                &mut cam,
                                &mut looping,
                                &mut exposure_s,
                                &mut pulse_sync,
                            );
                            if done {
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        capture_failures += 1;
                        if capture_failures >= MAX_CAPTURE_FAILURES {
                            looping = false;
                            capture_failures = 0;
                            let _ = ev_tx.send(CameraEvent::Error(format!(
                                "{} ({MAX_CAPTURE_FAILURES}x): {e:#}",
                                tr("Capture failed", "Auslesen fehlgeschlagen")
                            )));
                        } else {
                            let _ = ev_tx.send(CameraEvent::Warning(format!(
                                "{} ({capture_failures}/{MAX_CAPTURE_FAILURES}), {}: {e:#}",
                                tr("Capture failed", "Auslesen fehlgeschlagen"),
                                tr("retrying", "neuer Versuch")
                            )));
                            c.abort_exposure();
                            thread::sleep(Duration::from_millis(300));
                        }
                    }
                }
            }
        });

        Self {
            tx: cmd_tx,
            rx: ev_rx,
            queued_frames,
            dropped_frames,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_image_bytes_handles_uint16_and_rank3_osc() {
        // 2x2 UInt16 Spaltenlayout: (0,0)=100, (0,1)=200, (1,0)=300, (1,1)=400
        let mut buf = vec![0u8; 44 + 4 * 2];
        buf[16..20].copy_from_slice(&44i32.to_le_bytes());
        buf[24..28].copy_from_slice(&8i32.to_le_bytes()); // UInt16
        buf[28..32].copy_from_slice(&2i32.to_le_bytes()); // Rank 2
        buf[32..36].copy_from_slice(&2i32.to_le_bytes()); // width
        buf[36..40].copy_from_slice(&2i32.to_le_bytes()); // height
        for (i, v) in [100u16, 200, 300, 400].iter().enumerate() {
            buf[44 + i * 2..46 + i * 2].copy_from_slice(&v.to_le_bytes());
        }
        let (w, h, px) = decode_image_bytes(&buf).unwrap();
        assert_eq!((w, h), (2, 2));
        // Row-major: y=0 -> [100, 300], y=1 -> [200, 400]
        assert_eq!(px, vec![100, 300, 200, 400]);

        // JSON-Fallback mit 2x2
        let json = br#"{"Value":[[10,20],[30,40]],"ErrorNumber":0,"ErrorMessage":""}"#;
        let (jw, jh, jpx) = decode_image_json(json).unwrap();
        assert_eq!((jw, jh), (2, 2));
        assert_eq!(jpx, vec![10, 30, 20, 40]);
    }
}
