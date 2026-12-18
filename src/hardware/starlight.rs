//! Starlight Xpress (Lodestar, Superstar, Ultrastar, CoStar, SXVR/SX-H): direkt über USB, ohne
//! Hersteller-DLL.
//!
//! Das Protokoll folgt SXMacLib (Copyright (c) 2003 David Schmenk, MIT-artige Lizenz), das PHD2
//! unter macOS und Linux nutzt: 8-Byte-Vendor-Kopf über den Bulk-Endpunkt 0x01, Antworten und
//! Pixel über 0x82. Bildaufbau (Halbbilder, CMOS-Bias-Spalten) wie in PHD2s `cam_sxv.cpp`.
//!
//! Plattformen: Linux (usbfs, udev-Rechte nötig), macOS (IOKit) und Windows. Unter Windows muss die
//! Kamera am WinUSB-Treiber hängen; mit einem anderen Treiber lässt sie sich nur über ASCOM nutzen.
//! PHD2 hat unter 64-Bit-Windows keine native SX-Unterstützung, weil es SXUSB.dll nur als
//! 32-Bit-Version gibt.

use crate::hardware::{CameraBackend, CameraFrame, CameraInfo, DiscoveredNativeCamera};
use anyhow::{Context, Result, anyhow};
use nusb::transfer::{Buffer, Bulk, In, Out};
use nusb::{Endpoint, Interface, MaybeFuture};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const SX_VID: u16 = 0x1278;
const SX_PID_FILTER_WHEEL: u16 = 0x0920;
const EP_OUT: u8 = 0x01;
const EP_IN: u8 = 0x82;

const REQ_VENDOR_OUT: u8 = 0x40;
const REQ_VENDOR_IN: u8 = 0xC0;

const CMD_CLEAR_PIXELS: u8 = 1;
const CMD_READ_PIXELS_DELAYED: u8 = 2;
const CMD_READ_PIXELS: u8 = 3;
const CMD_RESET: u8 = 6;
const CMD_GET_CCD: u8 = 8;
const CMD_SET_STAR2K: u8 = 9;
const CMD_CAMERA_MODEL: u8 = 14;

const FLAG_FIELD_ODD: u16 = 0x01;
const FLAG_FIELD_BOTH: u16 = 0x03;
const FLAG_NOWIPE_FRAME: u16 = 0x08;

/// CMOS-Guider (CoStar): jede Zeile beginnt mit 16 Bias-Spalten.
const MODEL_COSTAR: u16 = 39;
const COSTAR_BIAS_COLS: usize = 16;

const CMD_TIMEOUT: Duration = Duration::from_secs(3);
const READ_MARGIN: Duration = Duration::from_secs(10);

// ------------------------------------------------------------------------------------------------
// Protokoll (reine Funktionen, ohne Gerät testbar)
// ------------------------------------------------------------------------------------------------

/// Vendor-Kopf: Typ, Befehl, value (LE), index (LE), Länge der Nutzdaten (LE), dann die Nutzdaten.
/// Bei IN-Befehlen ist `len` die erwartete Antwortlänge, Nutzdaten gibt es keine.
fn setup(req_type: u8, cmd: u8, value: u16, index: u16, len: u16, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + data.len());
    v.extend_from_slice(&[req_type, cmd]);
    v.extend_from_slice(&value.to_le_bytes());
    v.extend_from_slice(&index.to_le_bytes());
    v.extend_from_slice(&len.to_le_bytes());
    v.extend_from_slice(data);
    v
}

fn frame_data(x: u16, y: u16, w: u16, h: u16, xbin: u16, ybin: u16) -> Vec<u8> {
    let mut d = Vec::with_capacity(14);
    for v in [x, y, w, h] {
        d.extend_from_slice(&v.to_le_bytes());
    }
    d.push(xbin as u8);
    d.push(ybin as u8);
    d
}

fn cmd_clear_pixels(flags: u16) -> Vec<u8> {
    setup(REQ_VENDOR_OUT, CMD_CLEAR_PIXELS, flags, 0, 0, &[])
}

/// Belichtung beenden und das Bild zum Auslesen bereitstellen (Koordinaten ungebinnt).
fn cmd_latch_pixels(flags: u16, x: u16, y: u16, w: u16, h: u16, xbin: u16, ybin: u16) -> Vec<u8> {
    let d = frame_data(x, y, w, h, xbin, ybin);
    setup(REQ_VENDOR_OUT, CMD_READ_PIXELS, flags, 0, d.len() as u16, &d)
}

/// Belichtung mit dem Timer der Kamera, danach automatisch bereitstellen.
#[allow(clippy::too_many_arguments)]
fn cmd_expose_pixels(flags: u16, x: u16, y: u16, w: u16, h: u16, xbin: u16, ybin: u16, ms: u32) -> Vec<u8> {
    let mut d = frame_data(x, y, w, h, xbin, ybin);
    d.extend_from_slice(&ms.to_le_bytes());
    setup(REQ_VENDOR_OUT, CMD_READ_PIXELS_DELAYED, flags, 0, d.len() as u16, &d)
}

fn cmd_star2k(bits: u8) -> Vec<u8> {
    setup(REQ_VENDOR_OUT, CMD_SET_STAR2K, bits as u16, 0, 0, &[])
}

fn cmd_reset() -> Vec<u8> {
    setup(REQ_VENDOR_OUT, CMD_RESET, 0, 0, 0, &[])
}

fn cmd_get_model() -> Vec<u8> {
    setup(REQ_VENDOR_IN, CMD_CAMERA_MODEL, 0, 0, 2, &[])
}

fn cmd_get_params() -> Vec<u8> {
    setup(REQ_VENDOR_IN, CMD_GET_CCD, 0, 0, PARAMS_LEN as u16, &[])
}

const PARAMS_LEN: usize = 17;

/// Sensordaten laut Kamera. Bei Halbbild-Sensoren ist `height` die Höhe eines Halbbilds und
/// `pix_h` die Höhe des vertikal zusammengefassten Pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SxParams {
    pub width: u16,
    pub height: u16,
    pub pix_w: f32,
    pub pix_h: f32,
    pub color_matrix: u16,
    pub bits_per_pixel: u8,
    pub extra_caps: u8,
}

fn parse_params(b: &[u8]) -> Option<SxParams> {
    if b.len() < PARAMS_LEN {
        return None;
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    Some(SxParams {
        width: u16_at(2),
        height: u16_at(6),
        pix_w: u16_at(8) as f32 / 256.0,
        pix_h: u16_at(10) as f32 / 256.0,
        color_matrix: u16_at(12),
        bits_per_pixel: b[14],
        extra_caps: b[16],
    })
}

/// Guide-Port-Bits (STAR2000): West 1, Nord 2, Süd 4, Ost 8. Richtung wie PulseGuide:
/// 0 = Nord, 1 = Süd, 2 = Ost, 3 = West.
fn star2k_bit(direction: u8) -> Option<u8> {
    match direction {
        0 => Some(2),
        1 => Some(4),
        2 => Some(8),
        3 => Some(1),
        _ => None,
    }
}

fn is_interlaced(model: u16) -> bool {
    model & 0x40 != 0 && (model & 0x1F) != 25
}

fn is_color(model: u16) -> bool {
    model & 0x80 != 0
}

fn model_name(model: u16) -> String {
    let n = match model {
        0x46 => "SX Lodestar",
        MODEL_COSTAR => "SX CoStar",
        0x3A | 0x19 => "SX Superstar",
        0x3C | 0xBC => "SX Ultrastar",
        0x05 => "SX-H5",
        0x85 => "SX-H5C",
        0x09 => "SX-H9",
        0x89 => "SX-H9C",
        0x39 => "SX-LS9",
        0x99 => "SX-SX9C",
        0x10 => "SX-H16",
        0x90 => "SX-H16C",
        0x11 => "SX-H17",
        0x91 => "SX-H17C",
        0x12 => "SX-H18",
        0x92 => "SX-H18C",
        0x23 => "SX-H35",
        0xB3 => "SX-H35C",
        0x24 => "SX-H36",
        0xB4 => "SX-H36C",
        0x56 => "SX-H674",
        0xB6 => "SX-H674C",
        0x57 => "SX-H694",
        0xB7 => "SX-H694C",
        0x28 => "SX-H814",
        0xA8 => "SX-H814C",
        0x29 => "SX-H834",
        0xA9 => "SX-H834C",
        0x3B => "SX-H825",
        0xBB => "SX-H825C",
        0x45 => "SX-MX5",
        0x84 => "SX-MX5C",
        0x47 => "SX-MX7",
        0xC7 => "SX-MX7C",
        0x48 => "SX-MX8",
        0xC8 => "SX-MX8C",
        0x49 => "SX-MX9",
        0x59 => "SX-M25",
        0x5A => "SX-M26",
        _ => return format!("SX camera model 0x{model:02X}"),
    };
    n.to_string()
}

/// Name aus der USB-Produkt-ID, ohne die Kamera zu öffnen (für die Geräteliste).
fn pid_name(pid: u16) -> String {
    let n = match pid {
        0x0507 => "Lodestar",
        0x0509 => "Superstar",
        0x0517 => "CoStar",
        0x0525 => "Ultrastar",
        0x0398 => "H814C",
        0x0198 => "H814",
        0x0105 => "SXVF-M5",
        0x0305 => "SXVF-M5C",
        0x0107 => "SXVF-M7",
        0x0308 => "SXVF-M8C",
        0x0109 => "SXVF-M9",
        0x0325 => "SXVR-M25C",
        0x0326 => "SXVR-M26C",
        0x0128 => "SXVR-H18",
        0x0126 => "SXVR-H16",
        0x0135 => "SXVR-H35",
        0x0136 => "SXVR-H36",
        0x0119 => "SXVR-H9",
        0x0319 => "SXVR-H9C",
        0x0194 => "SX-694",
        0x0374 => "SXVR-H674",
        _ => return format!("Starlight Xpress (PID 0x{pid:04X})"),
    };
    format!("Starlight Xpress {n}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Assemble {
    /// Zeilen so übernehmen, wie sie kommen.
    Progressive,
    /// Halbbild-Sensor bei Bin 1: Zeilen verdoppeln, Zwischenzeilen interpolieren (fast quadratisch).
    InterlacedDouble,
    /// CoStar: 16 Bias-Spalten pro Zeile abziehen und abschneiden.
    CmosGuider,
}

/// Aufnahmegeometrie: was angefordert und gelesen wird und was als Bild herauskommt.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Geometry {
    xbin: u16,
    ybin: u16,
    /// Gelesene Pixel pro Zeile und Zeilen (gebinnt)
    read_w: usize,
    read_h: usize,
    out_w: usize,
    out_h: usize,
    assemble: Assemble,
    /// Kantenlänge eines Ausgabepixels (µm, kleinere Seite bei nicht ganz quadratischen Pixeln)
    pixel_um: f64,
}

impl Geometry {
    fn new(p: &SxParams, model: u16, bin: u16) -> Self {
        let (pw, ph) = (p.pix_w as f64, p.pix_h as f64);
        let (w, h) = (p.width as usize, p.height as usize);
        if model == MODEL_COSTAR {
            return Self {
                xbin: 1,
                ybin: 1,
                read_w: w,
                read_h: h,
                out_w: w.saturating_sub(COSTAR_BIAS_COLS),
                out_h: h,
                assemble: Assemble::CmosGuider,
                pixel_um: pw.min(ph),
            };
        }
        let bin = bin.clamp(1, 2);
        if is_interlaced(model) {
            // Halbbild-Modus: vertikal fasst die Kamera schon zwei Zeilen zusammen
            let read_w = w / bin as usize;
            if bin == 1 {
                Self {
                    xbin: 1,
                    ybin: 1,
                    read_w,
                    read_h: h,
                    out_w: read_w,
                    out_h: 2 * h,
                    assemble: Assemble::InterlacedDouble,
                    pixel_um: pw.min(ph / 2.0),
                }
            } else {
                Self {
                    xbin: bin,
                    ybin: 1,
                    read_w,
                    read_h: h,
                    out_w: read_w,
                    out_h: h,
                    assemble: Assemble::Progressive,
                    pixel_um: (pw * bin as f64).min(ph),
                }
            }
        } else {
            let (rw, rh) = (w / bin as usize, h / bin as usize);
            Self {
                xbin: bin,
                ybin: bin,
                read_w: rw,
                read_h: rh,
                out_w: rw,
                out_h: rh,
                assemble: Assemble::Progressive,
                pixel_um: pw.min(ph) * bin as f64,
            }
        }
    }

    fn read_pixels(&self) -> usize {
        self.read_w * self.read_h
    }

    /// Angeforderter Bereich in ungebinnten Koordinaten (x, y, Breite, Höhe).
    fn request(&self) -> (u16, u16, u16, u16) {
        (
            0,
            0,
            (self.read_w * self.xbin as usize) as u16,
            (self.read_h * self.ybin as usize) as u16,
        )
    }

    fn assemble(&self, raw: &[u16]) -> Vec<u16> {
        match self.assemble {
            Assemble::Progressive => raw.to_vec(),
            Assemble::InterlacedDouble => interlaced_double(raw, self.read_w, self.read_h),
            Assemble::CmosGuider => cmos_guider(raw, self.read_w, self.read_h),
        }
    }
}

/// Halbbild mit `h` Zeilen zu `2h` Zeilen: gerade Zeilen direkt, ungerade aus den Nachbarn gemittelt,
/// die letzte Zeile dupliziert (wie PHD2 `InitImgInterlacedInterp`).
fn interlaced_double(raw: &[u16], w: usize, h: usize) -> Vec<u16> {
    let mut out = vec![0u16; w * 2 * h];
    for y in 0..2 * h {
        let src = y / 2;
        let dst = &mut out[y * w..(y + 1) * w];
        if y % 2 == 0 || src + 1 >= h {
            dst.copy_from_slice(&raw[src * w..(src + 1) * w]);
        } else {
            let (a, b) = (&raw[src * w..(src + 1) * w], &raw[(src + 1) * w..(src + 2) * w]);
            for x in 0..w {
                dst[x] = ((a[x] as u32 + b[x] as u32) / 2) as u16;
            }
        }
    }
    out
}

/// CoStar: Die ersten 16 Werte jeder Zeile sind Bias (abwechselnd gerade/ungerade Spalten). Ihr
/// Mittel minus 1000 wird abgezogen, damit der Hintergrund nicht auf 0 fällt (wie PHD2).
fn cmos_guider(raw: &[u16], read_w: usize, h: usize) -> Vec<u16> {
    let out_w = read_w.saturating_sub(COSTAR_BIAS_COLS);
    let mut out = Vec::with_capacity(out_w * h);
    for y in 0..h {
        let row = &raw[y * read_w..(y + 1) * read_w];
        let (mut even, mut odd) = (0i32, 0i32);
        for pair in row[..COSTAR_BIAS_COLS].chunks_exact(2) {
            even += pair[0] as i32;
            odd += pair[1] as i32;
        }
        let bias = [even / 8 - 1000, odd / 8 - 1000];
        for (x, &v) in row[COSTAR_BIAS_COLS..].iter().enumerate() {
            out.push((v as i32 - bias[x % 2]).clamp(0, 65535) as u16);
        }
    }
    out
}

fn decode_le16(bytes: &[u8]) -> Vec<u16> {
    bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

// ------------------------------------------------------------------------------------------------
// USB
// ------------------------------------------------------------------------------------------------

struct SxIo {
    out: Endpoint<Bulk, Out>,
    inp: Endpoint<Bulk, In>,
    _iface: Interface,
}

impl SxIo {
    fn write(&mut self, data: Vec<u8>) -> Result<()> {
        let len = data.len();
        let c = self.out.transfer_blocking(Buffer::from(data), CMD_TIMEOUT);
        c.status.map_err(|e| anyhow!("SX USB write: {e}"))?;
        if c.actual_len != len {
            return Err(anyhow!("SX USB write: {} of {len} bytes", c.actual_len));
        }
        Ok(())
    }

    /// Liest genau `len` Bytes. Der Endpunkt liefert in Paketen; Anfragen müssen ein Vielfaches der
    /// Paketgröße sein, ein kurzes Paket beendet eine Anfrage vorzeitig.
    fn read(&mut self, len: usize, timeout: Duration) -> Result<Vec<u8>> {
        let mps = self.inp.max_packet_size().max(1);
        let deadline = Instant::now() + timeout;
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(anyhow!("SX USB read: timeout after {} of {len} bytes", out.len()));
            }
            let remaining = len - out.len();
            let req = remaining.min(1 << 20).div_ceil(mps) * mps;
            let c = self.inp.transfer_blocking(Buffer::new(req), left);
            c.status.map_err(|e| anyhow!("SX USB read: {e} ({} of {len} bytes)", out.len()))?;
            let n = c.actual_len.min(remaining);
            out.extend_from_slice(&c.buffer[..n]);
        }
        Ok(out)
    }

    fn query(&mut self, cmd: Vec<u8>, len: usize) -> Result<Vec<u8>> {
        self.write(cmd)?;
        self.read(len, CMD_TIMEOUT)
    }
}

/// Zustand der Guide-Ausgänge. Jede Richtung hat einen Zähler, damit ein alter Abschalt-Timer
/// keinen neueren Puls derselben Richtung beendet.
#[derive(Default)]
struct GuideState {
    mask: u8,
    generation: [u64; 4],
}

/// Sperr-Reihenfolge immer erst `guide`, dann `io`.
struct SxShared {
    io: Mutex<SxIo>,
    guide: Mutex<GuideState>,
}

impl SxShared {
    fn send_mask(&self, mask: u8) -> Result<()> {
        let mut io = self.io.lock().map_err(|_| anyhow!("SX USB lock poisoned"))?;
        io.write(cmd_star2k(mask))
    }
}

fn sx_devices() -> Result<Vec<nusb::DeviceInfo>> {
    let list = nusb::list_devices().wait().context("USB device list")?;
    Ok(list
        .filter(|d| d.vendor_id() == SX_VID && d.product_id() != SX_PID_FILTER_WHEEL)
        .collect())
}

pub fn sdk_status_label() -> String {
    if cfg!(windows) {
        "Starlight Xpress USB (direct, no SDK; needs the WinUSB driver)".into()
    } else {
        "Starlight Xpress USB (direct, no SDK)".into()
    }
}

pub fn enumerate_sx_cameras() -> Result<Vec<DiscoveredNativeCamera>> {
    Ok(sx_devices()?
        .iter()
        .enumerate()
        .map(|(i, d)| DiscoveredNativeCamera {
            index: i as u32,
            name: pid_name(d.product_id()),
            width: 0,
            height: 0,
            pixel_size_um: 0.0,
            has_st4: true,
            supported_bins: if d.product_id() == 0x0517 { vec![1] } else { vec![1, 2] },
        })
        .collect())
}

fn open_device(index: u32) -> Result<SxIo> {
    let devs = sx_devices()?;
    if devs.is_empty() {
        return Err(anyhow!("No Starlight Xpress camera found on USB."));
    }
    let info = devs
        .get(index as usize)
        .or_else(|| devs.first())
        .ok_or_else(|| anyhow!("SX camera #{index} not found"))?;
    let hint = if cfg!(windows) {
        " On Windows the camera must use the WinUSB driver (otherwise use the SX ASCOM driver)."
    } else if cfg!(target_os = "linux") {
        " On Linux the user needs write access to the USB device (udev rule)."
    } else {
        ""
    };
    let device = info
        .open()
        .wait()
        .map_err(|e| anyhow!("Opening {} failed: {e}.{hint}", pid_name(info.product_id())))?;
    if device.active_configuration().is_err() {
        // macOS setzt bei Vendor-Geräten keine Konfiguration von selbst
        let _ = device.set_configuration(1).wait();
    }
    let iface = device
        .detach_and_claim_interface(0)
        .wait()
        .map_err(|e| anyhow!("Claiming the SX USB interface failed: {e}.{hint}"))?;
    let out = iface.endpoint::<Bulk, Out>(EP_OUT).context("SX bulk OUT endpoint")?;
    let inp = iface.endpoint::<Bulk, In>(EP_IN).context("SX bulk IN endpoint")?;
    Ok(SxIo { out, inp, _iface: iface })
}

// ------------------------------------------------------------------------------------------------
// Kamera
// ------------------------------------------------------------------------------------------------

pub struct StarlightCamera {
    camera_index: u32,
    desired_bin: u16,
    shared: Option<Arc<SxShared>>,
    model: u16,
    params: SxParams,
    geom: Option<Geometry>,
    info: Option<CameraInfo>,
}

impl StarlightCamera {
    pub fn new(camera_index: u32, binning: u16) -> Self {
        Self {
            camera_index,
            desired_bin: binning.clamp(1, 2),
            shared: None,
            model: 0,
            params: SxParams::default(),
            geom: None,
            info: None,
        }
    }

    fn supported_bins(&self) -> Vec<u16> {
        if self.model == MODEL_COSTAR { vec![1] } else { vec![1, 2] }
    }

    fn apply_geometry(&mut self, bin: u16) -> CameraInfo {
        let g = Geometry::new(&self.params, self.model, bin);
        self.geom = Some(g);
        let eff_bin = g.xbin.max(1);
        let info = CameraInfo {
            name: model_name(self.model),
            driver_label: "Starlight Xpress USB (native)".into(),
            width: g.out_w,
            height: g.out_h,
            pixel_size_um: g.pixel_um,
            max_adu: 65535,
            bin_x: eff_bin,
            bin_y: eff_bin,
            supported_bins: self.supported_bins(),
            gain: None,
            gain_min: None,
            gain_max: None,
            sensor_temp_c: None,
            can_pulse_guide: true,
            is_color: is_color(self.model),
            adc_bits: Some(16),
            e_per_adu: None,
            e_per_adu_note: "",
        };
        self.info = Some(info.clone());
        info
    }

    fn shared(&self) -> Result<&Arc<SxShared>> {
        self.shared.as_ref().ok_or_else(|| anyhow!("Starlight Xpress camera not connected"))
    }

    /// Wartet, bis kein Guide-Puls mehr läuft (höchstens `max`).
    fn wait_guide_idle(shared: &SxShared, max: Duration) {
        let t0 = Instant::now();
        while t0.elapsed() < max {
            if shared.guide.lock().map(|g| g.mask == 0).unwrap_or(true) {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl CameraBackend for StarlightCamera {
    fn connect(&mut self) -> Result<CameraInfo> {
        let mut io = open_device(self.camera_index)?;
        let model_raw = io.query(cmd_get_model(), 2)?;
        let model = u16::from_le_bytes([model_raw[0], model_raw[1]]);
        if model == 0xFFFF {
            return Err(anyhow!("SX camera did not report a model"));
        }
        let params = parse_params(&io.query(cmd_get_params(), PARAMS_LEN)?)
            .ok_or_else(|| anyhow!("SX camera parameters incomplete"))?;
        if params.width == 0 || params.height == 0 || params.pix_w <= 0.0 || params.pix_h <= 0.0 {
            return Err(anyhow!("SX camera reported an invalid sensor size: {params:?}"));
        }
        let _ = io.write(cmd_star2k(0));
        self.model = model;
        self.params = params;
        self.shared = Some(Arc::new(SxShared {
            io: Mutex::new(io),
            guide: Mutex::new(GuideState::default()),
        }));
        Ok(self.apply_geometry(self.desired_bin))
    }

    fn disconnect(&mut self) {
        if let Some(shared) = self.shared.take() {
            if let Ok(mut g) = shared.guide.lock() {
                g.mask = 0;
                for counter in g.generation.iter_mut() {
                    *counter += 1;
                }
            }
            if let Ok(mut io) = shared.io.lock() {
                let _ = io.write(cmd_star2k(0));
                let _ = io.write(cmd_reset());
            }
        }
        self.info = None;
        self.geom = None;
    }

    fn capture_frame(&mut self, frame_id: u64, exposure_s: f64) -> Result<CameraFrame> {
        let shared = Arc::clone(self.shared()?);
        let g = self.geom.ok_or_else(|| anyhow!("SX camera geometry missing"))?;
        let ms = (exposure_s * 1000.0).round().clamp(1.0, 3_600_000.0) as u32;
        let (x, y, w, h) = g.request();
        let n_bytes = g.read_pixels() * 2;

        let raw = if self.model == MODEL_COSTAR {
            // CoStar belichtet mit dem eigenen Timer; die USB-Leitung ist dann bis zum Bild belegt.
            // Deshalb erst laufende Guide-Pulse fertig werden lassen.
            Self::wait_guide_idle(&shared, Duration::from_secs(5));
            let mut io = shared.io.lock().map_err(|_| anyhow!("SX USB lock poisoned"))?;
            io.write(cmd_clear_pixels(FLAG_NOWIPE_FRAME))?;
            io.write(cmd_expose_pixels(FLAG_FIELD_ODD, x, y, w, h, g.xbin, g.ybin, ms))?;
            let t_read = Instant::now();
            let bytes = io.read(n_bytes, Duration::from_millis(ms as u64) + READ_MARGIN)?;
            (bytes, t_read)
        } else {
            // CCD: löschen, ohne USB-Sperre warten (Guide-Pulse laufen parallel), dann bereitstellen und lesen
            {
                let mut io = shared.io.lock().map_err(|_| anyhow!("SX USB lock poisoned"))?;
                io.write(cmd_clear_pixels(0))?;
            }
            thread::sleep(Duration::from_millis(ms as u64));
            let mut io = shared.io.lock().map_err(|_| anyhow!("SX USB lock poisoned"))?;
            io.write(cmd_latch_pixels(FLAG_FIELD_BOTH, x, y, w, h, g.xbin, g.ybin))?;
            let t_read = Instant::now();
            let bytes = io.read(n_bytes, READ_MARGIN)?;
            (bytes, t_read)
        };
        let (bytes, t_read) = raw;
        let readout_ms = t_read.elapsed().as_secs_f32() * 1000.0;
        let pixels = g.assemble(&decode_le16(&bytes));
        Ok(CameraFrame {
            frame_id,
            width: g.out_w,
            height: g.out_h,
            max_adu: 65535,
            pixels,
            exposure_s,
            readout_ms,
            captured_at: Instant::now(),
        })
    }

    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()> {
        let Some(bit) = star2k_bit(direction) else {
            return Ok(());
        };
        if duration_ms == 0 {
            return Ok(());
        }
        let shared = Arc::clone(self.shared()?);
        let generation = {
            let mut g = shared.guide.lock().map_err(|_| anyhow!("SX guide lock poisoned"))?;
            g.mask |= bit;
            g.generation[direction as usize] += 1;
            shared.send_mask(g.mask)?;
            g.generation[direction as usize]
        };
        // Abschalten im Hintergrund: RA und DEC laufen gleichzeitig, die Belichtung wird nicht blockiert
        let dur = Duration::from_millis(duration_ms.min(5000) as u64);
        thread::spawn(move || {
            thread::sleep(dur);
            if let Ok(mut g) = shared.guide.lock() {
                if g.generation[direction as usize] == generation {
                    g.mask &= !bit;
                    let _ = shared.send_mask(g.mask);
                }
            }
        });
        Ok(())
    }

    fn set_binning(&mut self, bin: u16) -> Result<CameraInfo> {
        self.shared()?;
        self.desired_bin = bin.clamp(1, 2);
        Ok(self.apply_geometry(self.desired_bin))
    }

    fn set_gain(&mut self, _gain: i32) -> Result<Option<i32>> {
        // SX-CCDs haben keine einstellbare Verstärkung
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lodestar laut PHD2: 752 x 290 Halbbildzeilen, Pixel 8.6 x 16.6 µm (vertikal zusammengefasst).
    fn lodestar() -> SxParams {
        SxParams { width: 752, height: 290, pix_w: 8.6, pix_h: 16.6, color_matrix: 0x0FFF, bits_per_pixel: 16, extra_caps: 1 }
    }

    #[test]
    fn commands_match_the_sxmaclib_byte_layout() {
        assert_eq!(cmd_clear_pixels(0x08), vec![0x40, 1, 0x08, 0, 0, 0, 0, 0]);
        assert_eq!(cmd_star2k(2 | 8), vec![0x40, 9, 10, 0, 0, 0, 0, 0]);
        assert_eq!(cmd_get_model(), vec![0xC0, 14, 0, 0, 0, 0, 2, 0]);
        assert_eq!(cmd_get_params(), vec![0xC0, 8, 0, 0, 0, 0, 17, 0]);
        assert_eq!(
            cmd_latch_pixels(3, 0, 0, 752, 290, 1, 1),
            vec![0x40, 3, 3, 0, 0, 0, 10, 0, 0, 0, 0, 0, 0xF0, 0x02, 0x22, 0x01, 1, 1]
        );
        let e = cmd_expose_pixels(1, 2, 3, 640, 480, 2, 2, 0x0102_0304);
        assert_eq!(e.len(), 22);
        assert_eq!(&e[..8], &[0x40, 2, 1, 0, 0, 0, 14, 0]);
        assert_eq!(&e[8..12], &[2, 0, 3, 0]);
        assert_eq!(&e[16..22], &[2, 2, 4, 3, 2, 1]);
    }

    #[test]
    fn parses_camera_parameters() {
        let mut b = [0u8; 17];
        b[2..4].copy_from_slice(&752u16.to_le_bytes());
        b[6..8].copy_from_slice(&290u16.to_le_bytes());
        b[8..10].copy_from_slice(&((8.6f32 * 256.0) as u16).to_le_bytes());
        b[10..12].copy_from_slice(&((16.6f32 * 256.0) as u16).to_le_bytes());
        b[14] = 16;
        b[16] = 0x21;
        let p = parse_params(&b).unwrap();
        assert_eq!((p.width, p.height, p.bits_per_pixel, p.extra_caps), (752, 290, 16, 0x21));
        assert!((p.pix_w - 8.6).abs() < 0.01 && (p.pix_h - 16.6).abs() < 0.01);
        assert!(parse_params(&b[..16]).is_none());
    }

    #[test]
    fn guide_bits_follow_the_st4_port_layout() {
        assert_eq!([0, 1, 2, 3].map(|d| star2k_bit(d).unwrap()), [2, 4, 8, 1]);
        assert_eq!(star2k_bit(7), None);
    }

    #[test]
    fn model_flags() {
        assert!(is_interlaced(0x46) && !is_color(0x46)); // Lodestar
        assert!(!is_interlaced(0x3C)); // Ultrastar
        assert!(!is_interlaced(MODEL_COSTAR));
        assert!(!is_interlaced(0x59)); // M25C: Untertyp 25 ist progressiv
        assert!(is_interlaced(0xC7) && is_color(0xC7)); // MX7C
        assert_eq!(model_name(0x46), "SX Lodestar");
    }

    #[test]
    fn lodestar_geometry_restores_square_pixels() {
        let g1 = Geometry::new(&lodestar(), 0x46, 1);
        assert_eq!((g1.read_w, g1.read_h, g1.out_w, g1.out_h), (752, 290, 752, 580));
        assert_eq!((g1.xbin, g1.ybin), (1, 1));
        assert_eq!(g1.request(), (0, 0, 752, 290));
        assert!((g1.pixel_um - 8.3).abs() < 0.01, "{}", g1.pixel_um);

        let g2 = Geometry::new(&lodestar(), 0x46, 2);
        assert_eq!((g2.read_w, g2.read_h, g2.out_w, g2.out_h), (376, 290, 376, 290));
        assert_eq!((g2.xbin, g2.ybin), (2, 1));
        assert_eq!(g2.request(), (0, 0, 752, 290));
        assert!((g2.pixel_um - 16.6).abs() < 0.01, "{}", g2.pixel_um);
    }

    #[test]
    fn progressive_and_costar_geometry() {
        let p = SxParams { width: 1392, height: 1040, pix_w: 6.45, pix_h: 6.45, ..Default::default() };
        let g = Geometry::new(&p, 0x3C, 2);
        assert_eq!((g.read_w, g.read_h, g.xbin, g.ybin), (696, 520, 2, 2));
        assert_eq!(g.request(), (0, 0, 1392, 1040));
        assert!((g.pixel_um - 12.9).abs() < 1e-4, "{}", g.pixel_um);

        let c = SxParams { width: 1296, height: 960, pix_w: 3.75, pix_h: 3.75, ..Default::default() };
        let gc = Geometry::new(&c, MODEL_COSTAR, 2);
        assert_eq!((gc.xbin, gc.read_w, gc.out_w, gc.out_h), (1, 1296, 1280, 960));
        assert_eq!(gc.assemble, Assemble::CmosGuider);
    }

    #[test]
    fn interlaced_rows_are_doubled_and_interpolated() {
        let raw = [10, 20, 30, 40, 50, 60]; // 2 x 3
        let out = interlaced_double(&raw, 2, 3);
        assert_eq!(out, vec![10, 20, 20, 30, 30, 40, 40, 50, 50, 60, 50, 60]);
    }

    #[test]
    fn costar_bias_columns_are_removed() {
        // 16 Bias-Werte (gerade 1200, ungerade 1400), dann 4 Bildpixel
        let mut row: Vec<u16> = (0..16).map(|i| if i % 2 == 0 { 1200 } else { 1400 }).collect();
        row.extend_from_slice(&[1300, 1500, 1200, 100]);
        let out = cmos_guider(&row, 20, 1);
        // Bias gerade = 1200 - 1000 = 200, ungerade = 400
        assert_eq!(out, vec![1100, 1100, 1000, 0]);
    }

    #[test]
    fn decodes_little_endian_pixels() {
        assert_eq!(decode_le16(&[0x34, 0x12, 0xFF, 0x00]), vec![0x1234, 0x00FF]);
    }

    #[test]
    fn enumeration_does_not_crash_without_camera() {
        let _ = enumerate_sx_cameras();
        assert!(!sdk_status_label().is_empty());
    }
}
