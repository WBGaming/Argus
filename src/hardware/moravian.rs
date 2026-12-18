//! Moravian Instruments (C1/C2/C3/C4/G0-G4, auch die C1x-Guider) über `gXusb.dll`, das 64-Bit-SDK von
//! Moravian, zur Laufzeit geladen. Schnittstelle nach `gxusb.h` (in PHD2 unter `cameras/moravian`).
//!
//! Nur Windows: Für Linux und macOS gibt Moravian `libgxccd` als statische Bibliothek heraus, die sich
//! nicht nachladen lässt. Dort führt der Weg über INDI (`indi_gxccd`), so wie auch bei PHD2.

use crate::hardware::{CameraBackend, CameraFrame, CameraInfo, DiscoveredNativeCamera};
use anyhow::{Context, Result, anyhow};
use libloading::Library;
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

// Indizes laut gxusb.h (identisch mit gxccd.h)
const GB_GUIDE: u32 = 7;
const GB_GAIN: u32 = 13;
const GB_READ_MODES: u32 = 2;
const GB_RGB: u32 = 128;
const GB_CMY: u32 = 129;
const GB_CMYG: u32 = 130;
const GI_CHIP_W: u32 = 1;
const GI_CHIP_D: u32 = 2;
const GI_PIXEL_W: u32 = 3;
const GI_PIXEL_D: u32 = 4;
const GI_MAX_BINNING_X: u32 = 5;
const GI_MAX_BINNING_Y: u32 = 6;
const GI_MAXIMAL_MOVE_TIME: u32 = 11;
const GI_DEFAULT_READ_MODE: u32 = 12;
const GI_MAX_GAIN: u32 = 16;
const GI_MAX_PIXEL_VALUE: u32 = 17;
const GS_CAMERA_DESCRIPTION: u32 = 0;
const GV_CHIP_TEMPERATURE: u32 = 0;
const GV_ADC_GAIN: u32 = 20;

type Cam = *mut c_void;
type EnumCallback = extern "C" fn(u32);
type FnEnumerate = unsafe extern "C" fn(EnumCallback);
type FnInitialize = unsafe extern "C" fn(u32) -> Cam;
type FnRelease = unsafe extern "C" fn(Cam);
type FnGetBoolean = unsafe extern "C" fn(Cam, u32, *mut u8) -> u8;
type FnGetInteger = unsafe extern "C" fn(Cam, u32, *mut u32) -> u8;
type FnGetString = unsafe extern "C" fn(Cam, u32, u32, *mut c_char) -> u8;
type FnGetValue = unsafe extern "C" fn(Cam, u32, *mut f32) -> u8;
type FnSetBinning = unsafe extern "C" fn(Cam, u32, u32) -> u8;
type FnSetU32 = unsafe extern "C" fn(Cam, u32) -> u8;
type FnGetImageExposure16b = unsafe extern "C" fn(Cam, f64, u8, i32, i32, i32, i32, u32, *mut c_void) -> u8;
type FnMoveTelescope = unsafe extern "C" fn(Cam, i16, i16) -> u8;
type FnMoveInProgress = unsafe extern "C" fn(Cam, *mut u8) -> u8;
type FnGetLastError = unsafe extern "C" fn(Cam, u32, *mut c_char);

struct GxSdk {
    _lib: Library,
    loaded_from: String,
    enumerate: FnEnumerate,
    initialize: FnInitialize,
    release: FnRelease,
    get_boolean: FnGetBoolean,
    get_integer: FnGetInteger,
    get_string: FnGetString,
    get_value: FnGetValue,
    set_binning: FnSetBinning,
    set_read_mode: FnSetU32,
    set_gain: FnSetU32,
    get_image_exposure_16b: FnGetImageExposure16b,
    move_telescope: FnMoveTelescope,
    move_in_progress: FnMoveInProgress,
    get_last_error: FnGetLastError,
    io_lock: Mutex<()>,
}

unsafe impl Send for GxSdk {}
unsafe impl Sync for GxSdk {}

static GLOBAL_GX_SDK: OnceLock<Result<Arc<GxSdk>, String>> = OnceLock::new();
/// Ziel der Enumerate-Rückrufe (nur unter `io_lock` benutzt)
static ENUM_IDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

extern "C" fn enum_callback(id: u32) {
    if let Ok(mut ids) = ENUM_IDS.lock() {
        ids.push(id);
    }
}

fn candidate_library_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(windows)]
    {
        if let Some(d) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
            paths.push(d.join("gXusb.dll"));
            paths.push(d.join("drivers").join("gXusb.dll"));
        }
        paths.push(PathBuf::from("gXusb.dll"));
        for p in [
            r"C:\Program Files\PHDGuiding2\gXusb.dll",
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\Moravian\gXusb.dll",
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\gXusb.dll",
            r"C:\Program Files\Moravian Instruments\gXusb.dll",
            r"C:\Program Files\SIPS\gXusb.dll",
        ] {
            paths.push(PathBuf::from(p));
        }
    }
    paths
}

fn load_sdk_from(path: &Path) -> Result<GxSdk> {
    unsafe {
        let lib = Library::new(path).with_context(|| format!("Could not load '{}'", path.display()))?;
        // Aktuelle Namen ("camera..."), sonst die älteren aus derselben DLL
        macro_rules! sym {
            ($new:literal, $old:literal, $ty:ty) => {{
                let s: libloading::Symbol<'_, $ty> = lib
                    .get($new)
                    .or_else(|_| lib.get($old))
                    .with_context(|| format!("Symbol {:?} missing in {}", $new, path.display()))?;
                *s
            }};
        }
        Ok(GxSdk {
            enumerate: sym!(b"cameraEnumerate\0", b"Enumerate\0", FnEnumerate),
            initialize: sym!(b"cameraInitialize\0", b"Initialize\0", FnInitialize),
            release: sym!(b"cameraRelease\0", b"Release\0", FnRelease),
            get_boolean: sym!(b"cameraGetBoolean\0", b"GetBooleanParameter\0", FnGetBoolean),
            get_integer: sym!(b"cameraGetInteger\0", b"GetIntegerParameter\0", FnGetInteger),
            get_string: sym!(b"cameraGetString\0", b"GetStringParameter\0", FnGetString),
            get_value: sym!(b"cameraGetValue\0", b"GetValue\0", FnGetValue),
            set_binning: sym!(b"cameraSetBinning\0", b"SetBinning\0", FnSetBinning),
            set_read_mode: sym!(b"cameraSetReadMode\0", b"SetReadMode\0", FnSetU32),
            set_gain: sym!(b"cameraSetGain\0", b"SetGain\0", FnSetU32),
            get_image_exposure_16b: sym!(
                b"cameraGetImageExposure16b\0",
                b"GetImageExposure16b\0",
                FnGetImageExposure16b
            ),
            move_telescope: sym!(b"cameraMoveTelescope\0", b"MoveTelescope\0", FnMoveTelescope),
            move_in_progress: sym!(b"cameraMoveInProgress\0", b"MoveInProgress\0", FnMoveInProgress),
            get_last_error: sym!(b"cameraGetLastErrorString\0", b"GetLastErrorString\0", FnGetLastError),
            loaded_from: path.display().to_string(),
            _lib: lib,
            io_lock: Mutex::new(()),
        })
    }
}

fn get_sdk() -> Result<Arc<GxSdk>> {
    let cached = GLOBAL_GX_SDK.get_or_init(|| {
        if !cfg!(windows) {
            return Err("Moravian native: Windows only (Linux/macOS: use INDI indi_gxccd)".into());
        }
        let mut last_err = String::new();
        for p in candidate_library_paths() {
            let is_bare = p.components().count() == 1;
            if !is_bare && !p.exists() {
                continue;
            }
            match load_sdk_from(&p) {
                Ok(sdk) => return Ok(Arc::new(sdk)),
                Err(e) => last_err = format!("{e:#}"),
            }
        }
        Err(format!("gXusb.dll not found ({last_err})"))
    });
    match cached {
        Ok(sdk) => Ok(Arc::clone(sdk)),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

pub fn sdk_status_label() -> String {
    match get_sdk() {
        Ok(sdk) => format!("Moravian gXusb ({})", sdk.loaded_from),
        Err(_) if !cfg!(windows) => "Moravian native: Windows only, not found (use INDI)".into(),
        Err(_) => "gXusb.dll not found".into(),
    }
}

fn enumerate_ids(sdk: &GxSdk) -> Vec<u32> {
    if let Ok(mut ids) = ENUM_IDS.lock() {
        ids.clear();
    }
    unsafe { (sdk.enumerate)(enum_callback) };
    ENUM_IDS.lock().map(|ids| ids.clone()).unwrap_or_default()
}

/// Geöffnete Kamera; wird beim Fallenlassen freigegeben.
struct GxCamera {
    sdk: Arc<GxSdk>,
    cam: Cam,
}

unsafe impl Send for GxCamera {}

impl GxCamera {
    fn open(sdk: &Arc<GxSdk>, id: u32) -> Option<Self> {
        let cam = unsafe { (sdk.initialize)(id) };
        (!cam.is_null()).then(|| Self { sdk: Arc::clone(sdk), cam })
    }

    fn boolean(&self, idx: u32) -> bool {
        let mut v = 0u8;
        unsafe { (self.sdk.get_boolean)(self.cam, idx, &mut v) != 0 && v != 0 }
    }

    fn integer(&self, idx: u32) -> Option<u32> {
        let mut v = 0u32;
        (unsafe { (self.sdk.get_integer)(self.cam, idx, &mut v) } != 0).then_some(v)
    }

    fn value(&self, idx: u32) -> Option<f32> {
        let mut v = 0f32;
        (unsafe { (self.sdk.get_value)(self.cam, idx, &mut v) } != 0).then_some(v)
    }

    fn string(&self, idx: u32) -> Option<String> {
        let mut buf = [0 as c_char; 128];
        let ok = unsafe { (self.sdk.get_string)(self.cam, idx, (buf.len() - 1) as u32, buf.as_mut_ptr()) } != 0;
        ok.then(|| unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().trim().to_string())
    }

    fn last_error(&self) -> String {
        let mut buf = [0 as c_char; 256];
        unsafe { (self.sdk.get_last_error)(self.cam, (buf.len() - 1) as u32, buf.as_mut_ptr()) };
        unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().trim().to_string()
    }

    fn check(&self, ok: u8, what: &str) -> Result<()> {
        if ok != 0 { Ok(()) } else { Err(anyhow!("Moravian {what}: {}", self.last_error())) }
    }
}

impl Drop for GxCamera {
    fn drop(&mut self) {
        let _g = self.sdk.io_lock.lock().ok();
        unsafe { (self.sdk.release)(self.cam) };
    }
}

pub fn enumerate_moravian_cameras() -> Result<Vec<DiscoveredNativeCamera>> {
    let sdk = get_sdk()?;
    let ids = {
        let _g = sdk.io_lock.lock().ok();
        enumerate_ids(&sdk)
    };
    let mut out = Vec::with_capacity(ids.len());
    for (i, &id) in ids.iter().enumerate() {
        // Zum Auslesen des Namens kurz öffnen; ist die Kamera schon in Benutzung, bleibt es bei der ID.
        // Die Kamera wird erst nach dem Block freigegeben, wenn die Sperre schon gelöst ist.
        let probe = {
            let _g = sdk.io_lock.lock().ok();
            GxCamera::open(&sdk, id).map(|c| {
                let px = c.integer(GI_PIXEL_W).zip(c.integer(GI_PIXEL_D)).map(|(a, b)| a.min(b) as f64 / 1000.0);
                let r = (
                    c.string(GS_CAMERA_DESCRIPTION).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("Moravian #{id}")),
                    c.integer(GI_CHIP_W).unwrap_or(0) as usize,
                    c.integer(GI_CHIP_D).unwrap_or(0) as usize,
                    px.unwrap_or(0.0),
                    c.boolean(GB_GUIDE),
                );
                (c, r)
            })
        };
        let (name, w, h, px, st4) = match probe {
            Some((c, r)) => {
                drop(c);
                r
            }
            None => (format!("Moravian #{id}"), 0, 0, 0.0, true),
        };
        out.push(DiscoveredNativeCamera {
            index: i as u32,
            name,
            width: w,
            height: h,
            pixel_size_um: px,
            has_st4: st4,
            supported_bins: vec![1, 2],
        });
    }
    Ok(out)
}

/// Guide-Richtung (0 = Nord, 1 = Süd, 2 = Ost, 3 = West) in die Vorzeichen von MoveTelescope:
/// RA positiv = Ost, DEC positiv = Nord (wie PHD2). Gekappt auf die maximale Pulszeit der Kamera.
fn move_durations(ra: Option<(u8, u32)>, dec: Option<(u8, u32)>, max_ms: u32) -> (i16, i16) {
    let cap = max_ms.clamp(1, i16::MAX as u32);
    let signed = |ms: u32, positive: bool| {
        let v = ms.min(cap) as i16;
        if positive { v } else { -v }
    };
    let ra_ms = match ra {
        Some((2, ms)) => signed(ms, true),
        Some((3, ms)) => signed(ms, false),
        _ => 0,
    };
    let dec_ms = match dec {
        Some((0, ms)) => signed(ms, true),
        Some((1, ms)) => signed(ms, false),
        _ => 0,
    };
    (ra_ms, dec_ms)
}

pub struct MoravianCamera {
    camera_index: u32,
    desired_bin: u16,
    desired_gain: Option<i32>,
    cam: Option<GxCamera>,
    chip_w: usize,
    chip_h: usize,
    base_pixel_um: f64,
    max_bin: u16,
    max_move_ms: u32,
    info: Option<CameraInfo>,
}

impl MoravianCamera {
    pub fn new(camera_index: u32, binning: u16, gain: Option<i32>) -> Self {
        Self {
            camera_index,
            desired_bin: binning.clamp(1, 4),
            desired_gain: gain,
            cam: None,
            chip_w: 0,
            chip_h: 0,
            base_pixel_um: 0.0,
            max_bin: 1,
            max_move_ms: 0,
            info: None,
        }
    }

    fn cam(&self) -> Result<&GxCamera> {
        self.cam.as_ref().ok_or_else(|| anyhow!("Moravian camera not connected"))
    }

    fn apply_binning(&mut self, bin: u16) -> Result<(usize, usize, u16)> {
        let bin = bin.clamp(1, self.max_bin.max(1));
        let c = self.cam()?;
        let _g = c.sdk.io_lock.lock().ok();
        c.check(unsafe { (c.sdk.set_binning)(c.cam, bin as u32, bin as u32) }, "SetBinning")?;
        Ok((self.chip_w / bin as usize, self.chip_h / bin as usize, bin))
    }

    /// Wartet, bis ein laufender Guide-Puls der Kamera fertig ist (höchstens 5 s).
    fn wait_move_done(c: &GxCamera) {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(5) {
            let mut moving = 0u8;
            let ok = {
                let _g = c.sdk.io_lock.lock().ok();
                unsafe { (c.sdk.move_in_progress)(c.cam, &mut moving) }
            };
            if ok == 0 || moving == 0 {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl CameraBackend for MoravianCamera {
    fn connect(&mut self) -> Result<CameraInfo> {
        let sdk = get_sdk()?;
        let cam = {
            let _g = sdk.io_lock.lock().ok();
            let ids = enumerate_ids(&sdk);
            if ids.is_empty() {
                return Err(anyhow!("No Moravian camera found on USB."));
            }
            let id = ids.get(self.camera_index as usize).copied().unwrap_or(ids[0]);
            let cam = unsafe { (sdk.initialize)(id) };
            if cam.is_null() {
                return Err(anyhow!("Moravian camera {id} could not be opened (in use by another program?)"));
            }
            GxCamera { sdk: Arc::clone(&sdk), cam }
        };

        let (name, chip_w, chip_h, px, max_bin, guide, max_move, color, max_gain, max_adu, has_gain, read_modes, dflt_mode) = {
            let _g = sdk.io_lock.lock().ok();
            (
                cam.string(GS_CAMERA_DESCRIPTION).filter(|s| !s.is_empty()).unwrap_or_else(|| "Moravian camera".into()),
                cam.integer(GI_CHIP_W).unwrap_or(0) as usize,
                cam.integer(GI_CHIP_D).unwrap_or(0) as usize,
                cam.integer(GI_PIXEL_W).zip(cam.integer(GI_PIXEL_D)).map(|(a, b)| a.min(b) as f64 / 1000.0),
                cam.integer(GI_MAX_BINNING_X)
                    .zip(cam.integer(GI_MAX_BINNING_Y))
                    .map(|(x, y)| x.min(y).clamp(1, 4) as u16)
                    .unwrap_or(1),
                cam.boolean(GB_GUIDE),
                cam.integer(GI_MAXIMAL_MOVE_TIME).unwrap_or(0),
                cam.boolean(GB_RGB) || cam.boolean(GB_CMY) || cam.boolean(GB_CMYG),
                cam.integer(GI_MAX_GAIN).unwrap_or(0),
                cam.integer(GI_MAX_PIXEL_VALUE).filter(|v| *v > 0).unwrap_or(65535),
                cam.boolean(GB_GAIN),
                cam.boolean(GB_READ_MODES),
                cam.integer(GI_DEFAULT_READ_MODE),
            )
        };
        if chip_w == 0 || chip_h == 0 {
            return Err(anyhow!("Moravian camera reported no sensor size"));
        }
        {
            let _g = sdk.io_lock.lock().ok();
            if read_modes {
                // Moravian: Fehler beim Setzen ignorieren (manche Modelle melden Lesemodi, die sie nicht annehmen)
                if let Some(m) = dflt_mode {
                    unsafe { (sdk.set_read_mode)(cam.cam, m) };
                }
            }
        }
        let (gain_min, gain_max) = if max_gain > 0 { (Some(0), Some(max_gain as i32)) } else { (None, None) };
        let gain = match (self.desired_gain, gain_max) {
            (Some(g), Some(hi)) => {
                let g = g.clamp(0, hi);
                let _g = sdk.io_lock.lock().ok();
                cam.check(unsafe { (sdk.set_gain)(cam.cam, g as u32) }, "SetGain")?;
                Some(g)
            }
            _ => None,
        };
        let (temp, e_per_adu) = {
            let _g = sdk.io_lock.lock().ok();
            (
                cam.value(GV_CHIP_TEMPERATURE).map(|v| v as f64),
                if has_gain { cam.value(GV_ADC_GAIN).filter(|v| *v > 0.0) } else { None },
            )
        };

        self.chip_w = chip_w;
        self.chip_h = chip_h;
        self.base_pixel_um = px.filter(|p| *p > 0.1).unwrap_or(4.5);
        self.max_bin = max_bin;
        self.max_move_ms = if guide { max_move.max(1) } else { 0 };
        self.cam = Some(cam);
        let (w, h, bin) = self.apply_binning(self.desired_bin)?;

        let info = CameraInfo {
            name,
            driver_label: "Moravian gXusb (native)".into(),
            width: w,
            height: h,
            pixel_size_um: self.base_pixel_um * bin as f64,
            max_adu,
            bin_x: bin,
            bin_y: bin,
            supported_bins: (1..=max_bin).collect(),
            gain,
            gain_min,
            gain_max,
            sensor_temp_c: temp,
            can_pulse_guide: guide,
            is_color: color,
            adc_bits: Some(16),
            e_per_adu,
            e_per_adu_note: "gXusb ADC gain",
        };
        self.info = Some(info.clone());
        Ok(info)
    }

    fn disconnect(&mut self) {
        self.cam = None;
        self.info = None;
    }

    fn capture_frame(&mut self, frame_id: u64, exposure_s: f64) -> Result<CameraFrame> {
        let (w, h, max_adu) = self
            .info
            .as_ref()
            .map(|i| (i.width, i.height, i.max_adu))
            .ok_or_else(|| anyhow!("Moravian camera info missing"))?;
        let c = self.cam()?;
        let mut buf = vec![0u16; w * h];
        let t0 = Instant::now();
        {
            let _g = c.sdk.io_lock.lock().ok();
            let ok = unsafe {
                (c.sdk.get_image_exposure_16b)(
                    c.cam,
                    exposure_s.max(0.001),
                    0,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    (buf.len() * 2) as u32,
                    buf.as_mut_ptr() as *mut c_void,
                )
            };
            c.check(ok, "GetImageExposure16b")?;
        }
        // Die Belichtung ist im Aufruf enthalten; Auslesezeit = Rest
        let readout_ms = (t0.elapsed().as_secs_f64() * 1000.0 - exposure_s * 1000.0).max(0.0) as f32;
        Ok(CameraFrame {
            frame_id,
            width: w,
            height: h,
            max_adu,
            pixels: buf,
            exposure_s,
            readout_ms,
            captured_at: Instant::now(),
        })
    }

    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()> {
        match direction {
            0 | 1 => self.pulse_guide_axes(None, Some((direction, duration_ms))),
            2 | 3 => self.pulse_guide_axes(Some((direction, duration_ms)), None),
            _ => Ok(()),
        }
    }

    /// RA und DEC in einem Aufruf: die Kamera fährt beide Ausgänge gleichzeitig.
    fn pulse_guide_axes(&mut self, ra: Option<(u8, u32)>, dec: Option<(u8, u32)>) -> Result<()> {
        if self.max_move_ms == 0 {
            return Err(anyhow!("Moravian camera has no guide port"));
        }
        let (ra_ms, dec_ms) = move_durations(ra, dec, self.max_move_ms);
        if ra_ms == 0 && dec_ms == 0 {
            return Ok(());
        }
        let c = self.cam()?;
        Self::wait_move_done(c);
        let _g = c.sdk.io_lock.lock().ok();
        c.check(unsafe { (c.sdk.move_telescope)(c.cam, ra_ms, dec_ms) }, "MoveTelescope")
    }

    fn set_binning(&mut self, bin: u16) -> Result<CameraInfo> {
        self.desired_bin = bin.clamp(1, 4);
        let (w, h, eff) = self.apply_binning(self.desired_bin)?;
        let base = self.base_pixel_um;
        let info = self.info.as_mut().ok_or_else(|| anyhow!("Moravian camera not connected"))?;
        info.width = w;
        info.height = h;
        info.bin_x = eff;
        info.bin_y = eff;
        info.pixel_size_um = base * eff as f64;
        Ok(info.clone())
    }

    fn set_gain(&mut self, gain: i32) -> Result<Option<i32>> {
        let Some(hi) = self.info.as_ref().and_then(|i| i.gain_max) else {
            return Ok(None);
        };
        let g = gain.clamp(0, hi);
        let c = self.cam()?;
        {
            let _l = c.sdk.io_lock.lock().ok();
            c.check(unsafe { (c.sdk.set_gain)(c.cam, g as u32) }, "SetGain")?;
        }
        if let Some(info) = self.info.as_mut() {
            info.gain = Some(g);
        }
        Ok(Some(g))
    }

    fn read_temperature(&mut self) -> Option<f64> {
        let c = self.cam.as_ref()?;
        let t = {
            let _g = c.sdk.io_lock.lock().ok();
            c.value(GV_CHIP_TEMPERATURE).map(|v| v as f64)
        };
        if let Some(info) = self.info.as_mut() {
            info.sensor_temp_c = t;
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_directions_map_to_signed_move_times() {
        assert_eq!(move_durations(Some((2, 300)), None, 5000), (300, 0)); // Ost
        assert_eq!(move_durations(Some((3, 300)), None, 5000), (-300, 0)); // West
        assert_eq!(move_durations(None, Some((0, 250)), 5000), (0, 250)); // Nord
        assert_eq!(move_durations(None, Some((1, 250)), 5000), (0, -250)); // Süd
        assert_eq!(move_durations(Some((3, 400)), Some((0, 200)), 5000), (-400, 200));
        // Falsche Achse wird ignoriert, Kappung auf die Kamera-Grenze und i16
        assert_eq!(move_durations(Some((0, 400)), Some((2, 200)), 5000), (0, 0));
        assert_eq!(move_durations(Some((2, 9000)), None, 2500), (2500, 0));
        assert_eq!(move_durations(Some((2, 90_000)), None, 100_000), (i16::MAX, 0));
    }

    #[test]
    fn sdk_lookup_does_not_crash() {
        assert!(!sdk_status_label().is_empty());
        let _ = enumerate_moravian_cameras();
    }
}
