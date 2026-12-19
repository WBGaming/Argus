use crate::hardware::{CameraBackend, CameraFrame, CameraInfo, DiscoveredNativeCamera};
use anyhow::{Context, Result, anyhow};
use libloading::Library;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

// ==============================================================================
// OFFIZIELLE QHYCCD SDK C-ABI KONSTANTEN (qhyccdstruct.h / qhyccd.h)
// ==============================================================================

const QHYCCD_SUCCESS: u32 = 0;

// enum CONTROL_ID aus qhyccdstruct.h
const CONTROL_GAIN: c_int = 6;
const CONTROL_OFFSET: c_int = 7;
const CONTROL_EXPOSURE: c_int = 8;
const CONTROL_TRANSFERBIT: c_int = 10;
const CONTROL_USBTRAFFIC: c_int = 12;
const CONTROL_CURTEMP: c_int = 14;
const CONTROL_ST4PORT: c_int = 19;
const CAM_BIN1X1MODE: c_int = 21;
const CAM_BIN2X2MODE: c_int = 22;
const CAM_BIN3X3MODE: c_int = 23;
const CAM_BIN4X4MODE: c_int = 24;
const CAM_16BITS: c_int = 35;
const CAM_IS_COLOR: c_int = 59;

type QhyHandle = *mut c_void;

type FnInitResource = unsafe extern "system" fn() -> u32;
type FnScanQhyccd = unsafe extern "system" fn() -> u32;
type FnGetQhyccdId = unsafe extern "system" fn(u32, *mut c_char) -> u32;
type FnOpenQhyccd = unsafe extern "system" fn(*mut c_char) -> QhyHandle;
type FnCloseQhyccd = unsafe extern "system" fn(QhyHandle) -> u32;
type FnSetStreamMode = unsafe extern "system" fn(QhyHandle, u8) -> u32;
type FnInitQhyccd = unsafe extern "system" fn(QhyHandle) -> u32;
type FnGetChipInfo = unsafe extern "system" fn(
    QhyHandle,
    *mut f64,
    *mut f64,
    *mut u32,
    *mut u32,
    *mut f64,
    *mut f64,
    *mut u32,
) -> u32;
type FnIsControlAvailable = unsafe extern "system" fn(QhyHandle, c_int) -> u32;
type FnGetParamMinMaxStep =
    unsafe extern "system" fn(QhyHandle, c_int, *mut f64, *mut f64, *mut f64) -> u32;
type FnGetParam = unsafe extern "system" fn(QhyHandle, c_int) -> f64;
type FnSetParam = unsafe extern "system" fn(QhyHandle, c_int, f64) -> u32;
type FnSetBitsMode = unsafe extern "system" fn(QhyHandle, u32) -> u32;
type FnSetBinMode = unsafe extern "system" fn(QhyHandle, u32, u32) -> u32;
type FnSetResolution = unsafe extern "system" fn(QhyHandle, u32, u32, u32, u32) -> u32;
type FnExpSingleFrame = unsafe extern "system" fn(QhyHandle) -> u32;
type FnGetSingleFrame =
    unsafe extern "system" fn(QhyHandle, *mut u32, *mut u32, *mut u32, *mut u32, *mut u8) -> u32;
type FnCancelExposing = unsafe extern "system" fn(QhyHandle) -> u32;
type FnControlGuide = unsafe extern "system" fn(QhyHandle, u32, u16) -> u32;

struct QhySdk {
    _lib: Library,
    loaded_from: String,
    scan: FnScanQhyccd,
    get_id: FnGetQhyccdId,
    open: FnOpenQhyccd,
    close: FnCloseQhyccd,
    set_stream_mode: FnSetStreamMode,
    init_cam: FnInitQhyccd,
    get_chip_info: FnGetChipInfo,
    is_ctrl_avail: FnIsControlAvailable,
    get_min_max_step: FnGetParamMinMaxStep,
    get_param: FnGetParam,
    set_param: FnSetParam,
    set_bits_mode: FnSetBitsMode,
    set_bin_mode: FnSetBinMode,
    set_resolution: FnSetResolution,
    exp_single: FnExpSingleFrame,
    get_single: FnGetSingleFrame,
    cancel_exp: Option<FnCancelExposing>,
    control_guide: Option<FnControlGuide>,
    io_lock: Mutex<()>,
}

unsafe impl Send for QhySdk {}
unsafe impl Sync for QhySdk {}

static GLOBAL_QHY_SDK: OnceLock<Result<Arc<QhySdk>, String>> = OnceLock::new();

fn candidate_library_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));

    #[cfg(windows)]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("qhyccd.dll"));
            paths.push(d.join("drivers").join("qhyccd.dll"));
        }
        paths.push(PathBuf::from("qhyccd.dll"));
        paths.push(PathBuf::from("drivers\\qhyccd.dll"));
        for p in [
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\QHYCCD\qhyccd.dll",
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\qhyccd.dll",
            r"C:\Program Files\QHYCCD\AllInOne\qhyccd.dll",
            r"C:\Program Files\PHDGuiding2\qhyccd.dll",
            r"C:\Program Files\SharpCap 4.1 (64 bit)\qhyccd.dll",
            r"C:\Program Files\SharpCap 4.0 (64 bit)\qhyccd.dll",
            r"C:\Program Files\Common Files\ASCOM\Camera\qhyccd.dll",
        ] {
            paths.push(PathBuf::from(p));
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("libqhyccd.so"));
        }
        paths.push(PathBuf::from("libqhyccd.so"));
        paths.push(PathBuf::from("/usr/lib/libqhyccd.so"));
        paths.push(PathBuf::from("/usr/local/lib/libqhyccd.so"));
        paths.push(PathBuf::from("/usr/lib/x86_64-linux-gnu/libqhyccd.so"));
        paths.push(PathBuf::from("/usr/lib/aarch64-linux-gnu/libqhyccd.so"));
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("libqhyccd.dylib"));
        }
        paths.push(PathBuf::from("libqhyccd.dylib"));
        paths.push(PathBuf::from("/usr/local/lib/libqhyccd.dylib"));
    }

    paths
}

fn load_sdk_from(path: &Path) -> Result<QhySdk> {
    unsafe {
        let lib = Library::new(path).with_context(|| {
            crate::ui::i18n::l10n!(
                "Could not load QHYCCD SDK '{}'",
                "Konnte QHYCCD SDK '{}' nicht laden",
                path.display()
            )
        })?;

        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let s: libloading::Symbol<'_, $ty> = lib.get($name).with_context(|| {
                    crate::ui::i18n::l10n!(
                        "Symbol '{}' missing in {}",
                        "Symbol '{}' fehlt in {}",
                        String::from_utf8_lossy($name).trim_end_matches('\0'),
                        path.display()
                    )
                })?;
                *s
            }};
        }

        let init_res: FnInitResource = sym!(b"InitQHYCCDResource\0", FnInitResource);
        let _ = init_res();

        let scan = sym!(b"ScanQHYCCD\0", FnScanQhyccd);
        let get_id = sym!(b"GetQHYCCDId\0", FnGetQhyccdId);
        let open = sym!(b"OpenQHYCCD\0", FnOpenQhyccd);
        let close = sym!(b"CloseQHYCCD\0", FnCloseQhyccd);
        let set_stream_mode = sym!(b"SetQHYCCDStreamMode\0", FnSetStreamMode);
        let init_cam = sym!(b"InitQHYCCD\0", FnInitQhyccd);
        let get_chip_info = sym!(b"GetQHYCCDChipInfo\0", FnGetChipInfo);
        let is_ctrl_avail = sym!(b"IsQHYCCDControlAvailable\0", FnIsControlAvailable);
        let get_min_max_step = sym!(b"GetQHYCCDParamMinMaxStep\0", FnGetParamMinMaxStep);
        let get_param = sym!(b"GetQHYCCDParam\0", FnGetParam);
        let set_param = sym!(b"SetQHYCCDParam\0", FnSetParam);
        let set_bits_mode = sym!(b"SetQHYCCDBitsMode\0", FnSetBitsMode);
        let set_bin_mode = sym!(b"SetQHYCCDBinMode\0", FnSetBinMode);
        let set_resolution = sym!(b"SetQHYCCDResolution\0", FnSetResolution);
        let exp_single = sym!(b"ExpQHYCCDSingleFrame\0", FnExpSingleFrame);
        let get_single = sym!(b"GetQHYCCDSingleFrame\0", FnGetSingleFrame);
        let cancel_exp = lib
            .get::<FnCancelExposing>(b"CancelQHYCCDExposingAndReadout\0")
            .or_else(|_| lib.get::<FnCancelExposing>(b"CancelQHYCCDExposing\0"))
            .ok()
            .map(|s| *s);
        let control_guide = lib
            .get::<FnControlGuide>(b"ControlQHYCCDGuide\0")
            .ok()
            .map(|s| *s);

        Ok(QhySdk {
            _lib: lib,
            loaded_from: path.display().to_string(),
            scan,
            get_id,
            open,
            close,
            set_stream_mode,
            init_cam,
            get_chip_info,
            is_ctrl_avail,
            get_min_max_step,
            get_param,
            set_param,
            set_bits_mode,
            set_bin_mode,
            set_resolution,
            exp_single,
            get_single,
            cancel_exp,
            control_guide,
            io_lock: Mutex::new(()),
        })
    }
}

fn get_sdk() -> Result<Arc<QhySdk>> {
    let cached = GLOBAL_QHY_SDK.get_or_init(|| {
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
        Err(crate::ui::i18n::l10n!(
            "qhyccd.dll / libqhyccd.so not found ({last_err})",
            "qhyccd.dll / libqhyccd.so nicht gefunden ({last_err})",
            last_err = last_err,
        ))
    });
    match cached {
        Ok(sdk) => Ok(Arc::clone(sdk)),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

/// USB-Hersteller-IDs von QHYCCD (aktuelle Kameras 0x1618, sehr alte QHY5 0x16C0).
const QHY_USB_VIDS: [u16; 2] = [0x1618, 0x16C0];

/// Schon das Laden der qhyccd.dll reserviert rund 120 MB (gemessen mit der DLL aus N.I.N.A.),
/// die bis zum Programmende bleiben. Das SDK wird daher nur geladen, wenn ein QHY-Gerät am USB
/// hängt oder die USB-Liste nicht lesbar ist.
fn qhy_device_present() -> bool {
    use nusb::MaybeFuture;
    if GLOBAL_QHY_SDK.get().is_some() {
        return true;
    }
    match nusb::list_devices().wait() {
        Ok(mut list) => list.any(|d| QHY_USB_VIDS.contains(&d.vendor_id())),
        Err(_) => true,
    }
}

pub fn sdk_status_label() -> String {
    if !qhy_device_present() {
        return crate::ui::i18n::l10n!(
            "QHYCCD SDK not loaded (no QHY device on USB)",
            "QHYCCD SDK nicht geladen (kein QHY-Gerät am USB)"
        );
    }
    match get_sdk() {
        Ok(sdk) => format!("QHYCCD SDK ({})", sdk.loaded_from),
        Err(_) => "qhyccd.dll / libqhyccd.so not found".into(),
    }
}

/// Durchsucht alle nativ über USB angeschlossenen QHYCCD-Kameras.
pub fn enumerate_qhy_cameras() -> Result<Vec<DiscoveredNativeCamera>> {
    if !qhy_device_present() {
        return Ok(Vec::new());
    }
    let sdk = get_sdk()?;
    let _g = sdk.io_lock.lock().ok();
    let count = unsafe { (sdk.scan)() };
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let mut id_buf = [0 as c_char; 64];
        let rc = unsafe { (sdk.get_id)(idx, id_buf.as_mut_ptr()) };
        if rc == QHYCCD_SUCCESS {
            let id_str = unsafe {
                CStr::from_ptr(id_buf.as_ptr())
                    .to_string_lossy()
                    .trim()
                    .to_string()
            };
            out.push(DiscoveredNativeCamera {
                index: idx,
                name: if id_str.is_empty() {
                    format!("QHYCCD #{idx}")
                } else {
                    id_str
                },
                width: 0,
                height: 0,
                pixel_size_um: 0.0,
                has_st4: true,
                supported_bins: vec![1, 2],
            });
        }
    }
    Ok(out)
}

pub struct QhyCcdCamera {
    camera_index: u32,
    desired_bin: u16,
    desired_gain: Option<i32>,
    sdk: Option<Arc<QhySdk>>,
    handle: Option<QhyHandle>,
    max_width: usize,
    max_height: usize,
    base_pixel_um: f64,
    use_16bit: bool,
    supported_bins: Vec<u16>,
    info: Option<CameraInfo>,
}

// QhyHandle ist nur über den mutex-geschützten CameraWorker-Thread erreichbar.
unsafe impl Send for QhyCcdCamera {}

impl QhyCcdCamera {
    pub fn new(camera_index: u32, binning: u16, gain: Option<i32>) -> Self {
        Self {
            camera_index,
            desired_bin: binning.clamp(1, 4),
            desired_gain: gain,
            sdk: None,
            handle: None,
            max_width: 0,
            max_height: 0,
            base_pixel_um: 2.9,
            use_16bit: true,
            supported_bins: vec![1],
            info: None,
        }
    }

    fn apply_binning_and_roi(&mut self, bin: u16) -> Result<(usize, usize, u16)> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "QHYCCD SDK not loaded",
                "QHYCCD SDK nicht geladen"
            ))
        })?;
        let h = self.handle.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "QHYCCD camera not open",
                "QHYCCD Kamera nicht geöffnet"
            ))
        })?;
        let eff_bin = if self.supported_bins.contains(&bin) {
            bin
        } else {
            self.supported_bins.first().copied().unwrap_or(1)
        };
        let eff_w = (self.max_width / eff_bin as usize).max(8);
        let eff_h = (self.max_height / eff_bin as usize).max(8);

        let _g = sdk.io_lock.lock().ok();
        let _ = unsafe { (sdk.set_bin_mode)(h, eff_bin as u32, eff_bin as u32) };
        let rc = unsafe { (sdk.set_resolution)(h, 0, 0, eff_w as u32, eff_h as u32) };
        if rc != QHYCCD_SUCCESS {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "SetQHYCCDResolution({eff_w}x{eff_h}, bin={eff_bin}) failed (rc={rc})",
                "SetQHYCCDResolution({eff_w}x{eff_h}, bin={eff_bin}) fehlgeschlagen (rc={rc})",
                eff_w = eff_w,
                eff_h = eff_h,
                eff_bin = eff_bin,
                rc = rc,
            )));
        }
        Ok((eff_w, eff_h, eff_bin))
    }
}

impl CameraBackend for QhyCcdCamera {
    fn connect(&mut self) -> Result<CameraInfo> {
        let sdk = get_sdk()?;
        let (h, cam_id_str) = {
            let _g = sdk.io_lock.lock().ok();
            let count = unsafe { (sdk.scan)() };
            if count == 0 {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "No QHYCCD camera found on USB.",
                    "Keine QHYCCD-Kamera per USB gefunden."
                )));
            }
            let idx = self.camera_index.min(count - 1);
            let mut id_buf = [0 as c_char; 64];
            let rc = unsafe { (sdk.get_id)(idx, id_buf.as_mut_ptr()) };
            if rc != QHYCCD_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "GetQHYCCDId({idx}) failed (rc={rc})",
                    "GetQHYCCDId({idx}) fehlgeschlagen (rc={rc})",
                    idx = idx,
                    rc = rc,
                )));
            }
            let id_str = unsafe {
                CStr::from_ptr(id_buf.as_ptr())
                    .to_string_lossy()
                    .trim()
                    .to_string()
            };
            let c_id = CString::new(id_str.as_str())?;
            let handle = unsafe { (sdk.open)(c_id.as_ptr() as *mut c_char) };
            if handle.is_null() {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "OpenQHYCCD('{id_str}') failed",
                    "OpenQHYCCD('{id_str}') fehlgeschlagen",
                    id_str = id_str,
                )));
            }
            // Single-Frame-Modus (0)
            let _ = unsafe { (sdk.set_stream_mode)(handle, 0) };
            let rc_init = unsafe { (sdk.init_cam)(handle) };
            if rc_init != QHYCCD_SUCCESS {
                let _ = unsafe { (sdk.close)(handle) };
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "InitQHYCCD('{id_str}') failed (rc={rc_init})",
                    "InitQHYCCD('{id_str}') fehlgeschlagen (rc={rc_init})",
                    id_str = id_str,
                    rc_init = rc_init,
                )));
            }
            (handle, id_str)
        };

        self.sdk = Some(Arc::clone(&sdk));
        self.handle = Some(h);

        let (max_w, max_h, px_um, gain_min, gain_max, gain_cur, temp_c, has_st4, is_color) = {
            let _g = sdk.io_lock.lock().ok();
            let (mut cw, mut ch, mut pw, mut ph) = (0.0f64, 0.0f64, 2.9f64, 2.9f64);
            let (mut iw, mut ih, mut bpp) = (1280u32, 960u32, 16u32);
            let _ = unsafe {
                (sdk.get_chip_info)(
                    h, &mut cw, &mut ch, &mut iw, &mut ih, &mut pw, &mut ph, &mut bpp,
                )
            };

            let mut bins = Vec::new();
            for (b, cid) in [
                (1u16, CAM_BIN1X1MODE),
                (2u16, CAM_BIN2X2MODE),
                (3u16, CAM_BIN3X3MODE),
                (4u16, CAM_BIN4X4MODE),
            ] {
                if unsafe { (sdk.is_ctrl_avail)(h, cid) } == QHYCCD_SUCCESS {
                    bins.push(b);
                }
            }
            if bins.is_empty() {
                bins.push(1);
            }
            self.supported_bins = bins;

            let can_16 = unsafe { (sdk.is_ctrl_avail)(h, CAM_16BITS) } == QHYCCD_SUCCESS;
            self.use_16bit = can_16;
            let bits = if can_16 { 16u32 } else { 8u32 };
            let _ = unsafe { (sdk.set_bits_mode)(h, bits) };
            let _ = unsafe { (sdk.set_param)(h, CONTROL_TRANSFERBIT, bits as f64) };

            // Konservativer USB-Traffic für stabile Auslese
            if unsafe { (sdk.is_ctrl_avail)(h, CONTROL_USBTRAFFIC) } == QHYCCD_SUCCESS {
                let (mut mn, mut mx, mut st) = (0.0, 0.0, 1.0);
                if unsafe {
                    (sdk.get_min_max_step)(h, CONTROL_USBTRAFFIC, &mut mn, &mut mx, &mut st)
                } == QHYCCD_SUCCESS
                {
                    let safe_bw = 30.0_f64.clamp(mn, mx);
                    let _ = unsafe { (sdk.set_param)(h, CONTROL_USBTRAFFIC, safe_bw) };
                }
            }

            // Offset leicht positiv halten (verhindert Clipping bei 0 ADU)
            if unsafe { (sdk.is_ctrl_avail)(h, CONTROL_OFFSET) } == QHYCCD_SUCCESS {
                let (mut mn, mut mx, mut st) = (0.0, 0.0, 1.0);
                if unsafe { (sdk.get_min_max_step)(h, CONTROL_OFFSET, &mut mn, &mut mx, &mut st) }
                    == QHYCCD_SUCCESS
                {
                    let _ = unsafe { (sdk.set_param)(h, CONTROL_OFFSET, 10.0_f64.clamp(mn, mx)) };
                }
            }

            let (mut g_min, mut g_max) = (None, None);
            if unsafe { (sdk.is_ctrl_avail)(h, CONTROL_GAIN) } == QHYCCD_SUCCESS {
                let (mut mn, mut mx, mut st) = (0.0, 0.0, 1.0);
                if unsafe { (sdk.get_min_max_step)(h, CONTROL_GAIN, &mut mn, &mut mx, &mut st) }
                    == QHYCCD_SUCCESS
                {
                    g_min = Some(mn.round() as i32);
                    g_max = Some(mx.round() as i32);
                }
                if let Some(g) = self.desired_gain {
                    let clamped = match (g_min, g_max) {
                        (Some(lo), Some(hi)) => g.clamp(lo, hi),
                        _ => g.max(0),
                    };
                    let _ = unsafe { (sdk.set_param)(h, CONTROL_GAIN, clamped as f64) };
                }
            }
            let g_cur = if unsafe { (sdk.is_ctrl_avail)(h, CONTROL_GAIN) } == QHYCCD_SUCCESS {
                let v = unsafe { (sdk.get_param)(h, CONTROL_GAIN) };
                if v.is_finite() {
                    Some(v.round() as i32)
                } else {
                    None
                }
            } else {
                None
            };
            let temp = if unsafe { (sdk.is_ctrl_avail)(h, CONTROL_CURTEMP) } == QHYCCD_SUCCESS {
                let t = unsafe { (sdk.get_param)(h, CONTROL_CURTEMP) };
                if t.is_finite() && t > -100.0 && t < 100.0 {
                    Some(t)
                } else {
                    None
                }
            } else {
                None
            };
            let st4 = unsafe { (sdk.is_ctrl_avail)(h, CONTROL_ST4PORT) } == QHYCCD_SUCCESS;
            let color = unsafe { (sdk.is_ctrl_avail)(h, CAM_IS_COLOR) } != u32::MAX;
            (
                iw.max(8) as usize,
                ih.max(8) as usize,
                if pw > 0.1 { pw } else { 2.9 },
                g_min,
                g_max,
                g_cur,
                temp,
                st4,
                color,
            )
        };

        self.max_width = max_w;
        self.max_height = max_h;
        self.base_pixel_um = px_um;
        let (eff_w, eff_h, eff_bin) = self.apply_binning_and_roi(self.desired_bin)?;

        let info = CameraInfo {
            name: cam_id_str,
            driver_label: format!(
                "QHYCCD Native ({}, {})",
                if self.use_16bit { "16-bit" } else { "8-bit" },
                if is_color { "OSC" } else { "Mono" }
            ),
            width: eff_w,
            height: eff_h,
            pixel_size_um: self.base_pixel_um * eff_bin as f64,
            max_adu: if self.use_16bit { 65535 } else { 255 },
            bin_x: eff_bin,
            bin_y: eff_bin,
            supported_bins: self.supported_bins.clone(),
            gain: gain_cur,
            gain_min,
            gain_max,
            sensor_temp_c: temp_c,
            can_pulse_guide: has_st4 && sdk.control_guide.is_some(),
            is_color,
            adc_bits: None,
            e_per_adu: None,
            e_per_adu_note: "",
        };
        self.info = Some(info.clone());
        Ok(info)
    }

    fn disconnect(&mut self) {
        self.abort_exposure();
        if let (Some(sdk), Some(h)) = (self.sdk.as_ref(), self.handle.take()) {
            let _g = sdk.io_lock.lock().ok();
            let _ = unsafe { (sdk.close)(h) };
        }
        self.info = None;
    }

    fn abort_exposure(&mut self) {
        if let (Some(sdk), Some(h)) = (self.sdk.as_ref(), self.handle) {
            if let Some(cancel) = sdk.cancel_exp {
                let _g = sdk.io_lock.lock().ok();
                let _ = unsafe { cancel(h) };
            }
        }
    }

    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()> {
        if duration_ms == 0 || direction > 3 {
            return Ok(());
        }
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "QHYCCD not connected",
                "QHYCCD nicht verbunden"
            ))
        })?;
        let h = self.handle.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "QHYCCD not open",
                "QHYCCD nicht geöffnet"
            ))
        })?;
        let guide_fn = sdk.control_guide.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "QHYCCD SDK does not support ControlQHYCCDGuide",
                "QHYCCD SDK unterstützt ControlQHYCCDGuide nicht"
            ))
        })?;
        // Argus direction: 0=North, 1=South, 2=East, 3=West
        // QHYCCD ControlQHYCCDGuide: 0=East, 1=North, 2=South, 3=West
        let qhy_dir: u32 = match direction {
            0 => 1, // North
            1 => 2, // South
            2 => 0, // East
            _ => 3, // West
        };
        let dur = duration_ms.min(5000) as u16;
        let _g = sdk.io_lock.lock().ok();
        let rc = unsafe { guide_fn(h, qhy_dir, dur) };
        if rc != QHYCCD_SUCCESS {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "ControlQHYCCDGuide(dir={qhy_dir}, {dur}ms) failed (rc={rc})",
                "ControlQHYCCDGuide(dir={qhy_dir}, {dur}ms) fehlgeschlagen (rc={rc})",
                qhy_dir = qhy_dir,
                dur = dur,
                rc = rc,
            )));
        }
        Ok(())
    }

    fn set_binning(&mut self, bin: u16) -> Result<CameraInfo> {
        self.desired_bin = bin.clamp(1, 4);
        let (eff_w, eff_h, eff_bin) = self.apply_binning_and_roi(self.desired_bin)?;
        if let Some(info) = self.info.as_mut() {
            info.width = eff_w;
            info.height = eff_h;
            info.bin_x = eff_bin;
            info.bin_y = eff_bin;
            info.pixel_size_um = self.base_pixel_um * eff_bin as f64;
            return Ok(info.clone());
        }
        Err(anyhow!(crate::ui::i18n::l10n!(
            "QHYCCD not connected",
            "QHYCCD nicht verbunden"
        )))
    }

    fn set_gain(&mut self, gain: i32) -> Result<Option<i32>> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "QHYCCD not connected",
                "QHYCCD nicht verbunden"
            ))
        })?;
        let h = self.handle.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "QHYCCD not open",
                "QHYCCD nicht geöffnet"
            ))
        })?;
        let clamped = if let Some(ref info) = self.info {
            match (info.gain_min, info.gain_max) {
                (Some(lo), Some(hi)) => gain.clamp(lo, hi),
                _ => gain.max(0),
            }
        } else {
            gain.max(0)
        };
        let _g = sdk.io_lock.lock().ok();
        let rc = unsafe { (sdk.set_param)(h, CONTROL_GAIN, clamped as f64) };
        if rc != QHYCCD_SUCCESS {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "SetQHYCCDParam(GAIN={clamped}) failed (rc={rc})",
                "SetQHYCCDParam(GAIN={clamped}) fehlgeschlagen (rc={rc})",
                clamped = clamped,
                rc = rc,
            )));
        }
        if let Some(info) = self.info.as_mut() {
            info.gain = Some(clamped);
        }
        Ok(Some(clamped))
    }

    fn read_temperature(&mut self) -> Option<f64> {
        let sdk = self.sdk.as_ref()?;
        let h = self.handle?;
        let _g = sdk.io_lock.lock().ok();
        if unsafe { (sdk.is_ctrl_avail)(h, CONTROL_CURTEMP) } != QHYCCD_SUCCESS {
            return None;
        }
        let t = unsafe { (sdk.get_param)(h, CONTROL_CURTEMP) };
        let valid = if t.is_finite() && t > -100.0 && t < 100.0 {
            Some(t)
        } else {
            None
        };
        if let Some(info) = self.info.as_mut() {
            info.sensor_temp_c = valid;
        }
        valid
    }

    fn capture_frame(&mut self, frame_id: u64, exposure_s: f64) -> Result<CameraFrame> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "QHYCCD not connected",
                "QHYCCD nicht verbunden"
            ))
        })?;
        let h = self.handle.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "QHYCCD not open",
                "QHYCCD nicht geöffnet"
            ))
        })?;
        let (width, height, max_adu) = self
            .info
            .as_ref()
            .map(|i| (i.width, i.height, i.max_adu))
            .ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "QHYCCD camera info missing",
                "QHYCCD Kamera-Info fehlt"
            ))
        })?;

        let exp_us = (exposure_s * 1_000_000.0).clamp(100.0, 60_000_000.0);
        {
            let _g = sdk.io_lock.lock().ok();
            let rc_exp = unsafe { (sdk.set_param)(h, CONTROL_EXPOSURE, exp_us) };
            if rc_exp != QHYCCD_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "SetQHYCCDParam(EXPOSURE) failed (rc={rc_exp})",
                    "SetQHYCCDParam(EXPOSURE) fehlgeschlagen (rc={rc_exp})",
                    rc_exp = rc_exp,
                )));
            }
            let rc_start = unsafe { (sdk.exp_single)(h) };
            if rc_start != QHYCCD_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ExpQHYCCDSingleFrame failed (rc={rc_start})",
                    "ExpQHYCCDSingleFrame fehlgeschlagen (rc={rc_start})",
                    rc_start = rc_start,
                )));
            }
        }

        // Kurz warten, damit USB-Lock während der Belichtung für ST-4 frei bleibt
        let wait_ms = ((exposure_s * 1000.0) * 0.85).clamp(5.0, 55_000.0) as u64;
        thread::sleep(Duration::from_millis(wait_ms));

        let t_read = Instant::now();
        let bytes_per_px = if self.use_16bit { 2 } else { 1 };
        let mut raw = vec![0u8; width * height * bytes_per_px * 3]; // Sicherheitsreserve für 3-Kanal-OSC
        let (mut w, mut hh, mut bpp, mut channels) = (0u32, 0u32, 0u32, 1u32);
        {
            let _g = sdk.io_lock.lock().ok();
            let rc = unsafe {
                (sdk.get_single)(
                    h,
                    &mut w,
                    &mut hh,
                    &mut bpp,
                    &mut channels,
                    raw.as_mut_ptr(),
                )
            };
            if rc != QHYCCD_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "GetQHYCCDSingleFrame failed (rc={rc})",
                    "GetQHYCCDSingleFrame fehlgeschlagen (rc={rc})",
                    rc = rc,
                )));
            }
        }
        let readout_ms = t_read.elapsed().as_secs_f32() * 1000.0;

        let out_w = (w as usize).max(1);
        let out_h = (hh as usize).max(1);
        let ch = (channels as usize).max(1);
        let n_px = out_w * out_h;
        let is_16 = bpp > 8;
        let mut pixels = Vec::with_capacity(n_px);
        if is_16 {
            let stride = ch * 2;
            for i in 0..n_px {
                let base = i * stride;
                if base + 1 < raw.len() {
                    pixels.push(u16::from_le_bytes([raw[base], raw[base + 1]]));
                } else {
                    pixels.push(0);
                }
            }
        } else {
            for i in 0..n_px {
                let base = i * ch;
                pixels.push(raw.get(base).copied().unwrap_or(0) as u16);
            }
        }

        Ok(CameraFrame {
            frame_id,
            width: out_w,
            height: out_h,
            max_adu: if is_16 { 65535 } else { max_adu.min(255) },
            pixels,
            exposure_s,
            readout_ms,
            captured_at: Instant::now(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qhy_sdk_enumeration_does_not_crash() {
        let lbl = sdk_status_label();
        let _ = enumerate_qhy_cameras();
        assert!(!lbl.is_empty());
    }
}
