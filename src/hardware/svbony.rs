use crate::hardware::{CameraBackend, CameraFrame, CameraInfo, DiscoveredNativeCamera};
use anyhow::{Context, Result, anyhow};
use libloading::Library;
use std::ffi::{CStr, c_char, c_int, c_long, c_uchar};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

// ==============================================================================
// OFFIZIELLE SVBONY CAMERA SDK C-ABI STRUKTUREN (SVBCameraSDK.h)
// ==============================================================================

const SVB_SUCCESS: c_int = 0;
const SVB_FALSE: c_int = 0;

const SVB_IMG_RAW8: c_int = 0;
const SVB_IMG_RAW16: c_int = 4;
const SVB_IMG_END: c_int = -1;

const SVB_MODE_NORMAL: c_int = 0;
const SVB_MODE_TRIG_SOFT: c_int = 1;

const SVB_GAIN: c_int = 0;
const SVB_EXPOSURE: c_int = 1;
const SVB_FRAME_SPEED_MODE: c_int = 8;
const SVB_BLACK_LEVEL: c_int = 13;
const SVB_CURRENT_TEMPERATURE: c_int = 16;

#[repr(C)]
#[derive(Clone, Copy)]
struct SvbCameraInfo {
    friendly_name: [c_char; 32],
    camera_sn: [c_char; 32],
    port_type: [c_char; 32],
    device_id: u32,
    camera_id: c_int,
}

impl Default for SvbCameraInfo {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SvbCameraProperty {
    max_height: c_long,
    max_width: c_long,
    is_color_cam: c_int,
    bayer_pattern: c_int,
    supported_bins: [c_int; 16],
    supported_video_format: [c_int; 8],
    max_bit_depth: c_int,
    is_trigger_cam: c_int,
}

impl Default for SvbCameraProperty {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SvbControlCaps {
    name: [c_char; 64],
    description: [c_char; 128],
    max_value: c_long,
    min_value: c_long,
    default_value: c_long,
    is_auto_supported: c_int,
    is_writable: c_int,
    control_type: c_int,
    unused: [c_char; 32],
}

impl Default for SvbControlCaps {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

fn c_str(buf: &[c_char]) -> String {
    unsafe {
        CStr::from_ptr(buf.as_ptr())
            .to_string_lossy()
            .trim()
            .to_string()
    }
}

fn parse_bins(raw: &[c_int; 16]) -> Vec<u16> {
    let mut out = Vec::new();
    for &b in raw {
        if b <= 0 {
            break;
        }
        if b <= 8 {
            let bu = b as u16;
            if !out.contains(&bu) {
                out.push(bu);
            }
        }
    }
    if out.is_empty() {
        out.push(1);
    }
    out.sort_unstable();
    out
}

type FnGetNumCameras = unsafe extern "C" fn() -> c_int;
type FnGetCameraInfo = unsafe extern "C" fn(*mut SvbCameraInfo, c_int) -> c_int;
type FnGetCameraProperty = unsafe extern "C" fn(c_int, *mut SvbCameraProperty) -> c_int;
type FnOpenCamera = unsafe extern "C" fn(c_int) -> c_int;
type FnCloseCamera = unsafe extern "C" fn(c_int) -> c_int;
type FnGetNumOfControls = unsafe extern "C" fn(c_int, *mut c_int) -> c_int;
type FnGetControlCaps = unsafe extern "C" fn(c_int, c_int, *mut SvbControlCaps) -> c_int;
type FnGetControlValue = unsafe extern "C" fn(c_int, c_int, *mut c_long, *mut c_int) -> c_int;
type FnSetControlValue = unsafe extern "C" fn(c_int, c_int, c_long, c_int) -> c_int;
type FnSetOutputImageType = unsafe extern "C" fn(c_int, c_int) -> c_int;
type FnSetRoiFormat = unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_int, c_int) -> c_int;
type FnStartVideoCapture = unsafe extern "C" fn(c_int) -> c_int;
type FnStopVideoCapture = unsafe extern "C" fn(c_int) -> c_int;
type FnGetVideoData = unsafe extern "C" fn(c_int, *mut c_uchar, c_long, c_int) -> c_int;
type FnSetCameraMode = unsafe extern "C" fn(c_int, c_int) -> c_int;
type FnSendSoftTrigger = unsafe extern "C" fn(c_int) -> c_int;
type FnPulseGuide = unsafe extern "C" fn(c_int, c_int, c_int) -> c_int;
type FnCanPulseGuide = unsafe extern "C" fn(c_int, *mut c_int) -> c_int;
type FnGetSensorPixelSize = unsafe extern "C" fn(c_int, *mut f32) -> c_int;

struct SvbSdk {
    _lib: Library,
    loaded_from: String,
    get_num: FnGetNumCameras,
    get_info: FnGetCameraInfo,
    get_prop: FnGetCameraProperty,
    open: FnOpenCamera,
    close: FnCloseCamera,
    get_num_ctrl: FnGetNumOfControls,
    get_ctrl_caps: FnGetControlCaps,
    get_ctrl_val: FnGetControlValue,
    set_ctrl_val: FnSetControlValue,
    set_img_type: FnSetOutputImageType,
    set_roi: FnSetRoiFormat,
    start_cap: FnStartVideoCapture,
    stop_cap: FnStopVideoCapture,
    get_data: FnGetVideoData,
    set_mode: Option<FnSetCameraMode>,
    soft_trigger: Option<FnSendSoftTrigger>,
    pulse_guide: Option<FnPulseGuide>,
    can_pulse_guide: Option<FnCanPulseGuide>,
    get_pixel_size: Option<FnGetSensorPixelSize>,
    io_lock: Mutex<()>,
}

unsafe impl Send for SvbSdk {}
unsafe impl Sync for SvbSdk {}

static GLOBAL_SVB_SDK: OnceLock<Result<Arc<SvbSdk>, String>> = OnceLock::new();

fn candidate_library_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));

    #[cfg(windows)]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("SVBCameraSDK.dll"));
            paths.push(d.join("drivers").join("SVBCameraSDK.dll"));
        }
        paths.push(PathBuf::from("SVBCameraSDK.dll"));
        paths.push(PathBuf::from("drivers\\SVBCameraSDK.dll"));
        for p in [
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\SVBony\SVBCameraSDK.dll",
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\SVBCameraSDK.dll",
            r"C:\Program Files\PHDGuiding2\SVBCameraSDK.dll",
            r"C:\Program Files\SharpCap 4.1 (64 bit)\SVBCameraSDK.dll",
            r"C:\Program Files\SharpCap 4.0 (64 bit)\SVBCameraSDK.dll",
            r"C:\Program Files\Common Files\ASCOM\Camera\SVBCameraSDK.dll",
        ] {
            paths.push(PathBuf::from(p));
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("libSVBCameraSDK.so"));
        }
        paths.push(PathBuf::from("libSVBCameraSDK.so"));
        paths.push(PathBuf::from("/usr/lib/libSVBCameraSDK.so"));
        paths.push(PathBuf::from("/usr/local/lib/libSVBCameraSDK.so"));
        paths.push(PathBuf::from(
            "/usr/lib/x86_64-linux-gnu/libSVBCameraSDK.so",
        ));
        paths.push(PathBuf::from(
            "/usr/lib/aarch64-linux-gnu/libSVBCameraSDK.so",
        ));
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("libSVBCameraSDK.dylib"));
        }
        paths.push(PathBuf::from("libSVBCameraSDK.dylib"));
        paths.push(PathBuf::from("/usr/local/lib/libSVBCameraSDK.dylib"));
    }

    paths
}

fn load_sdk_from(path: &Path) -> Result<SvbSdk> {
    unsafe {
        let lib = Library::new(path).with_context(|| {
            crate::ui::i18n::l10n!(
                "Could not load SVBONY SDK '{}'",
                "Konnte SVBONY SDK '{}' nicht laden",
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

        let set_mode = lib
            .get::<FnSetCameraMode>(b"SVBSetCameraMode\0")
            .ok()
            .map(|s| *s);
        let soft_trigger = lib
            .get::<FnSendSoftTrigger>(b"SVBSendSoftTrigger\0")
            .ok()
            .map(|s| *s);
        let pulse_guide = lib.get::<FnPulseGuide>(b"SVBPulseGuide\0").ok().map(|s| *s);
        let can_pulse_guide = lib
            .get::<FnCanPulseGuide>(b"SVBCanPulseGuide\0")
            .ok()
            .map(|s| *s);
        let get_pixel_size = lib
            .get::<FnGetSensorPixelSize>(b"SVBGetSensorPixelSize\0")
            .ok()
            .map(|s| *s);

        Ok(SvbSdk {
            get_num: sym!(b"SVBGetNumOfConnectedCameras\0", FnGetNumCameras),
            get_info: sym!(b"SVBGetCameraInfo\0", FnGetCameraInfo),
            get_prop: sym!(b"SVBGetCameraProperty\0", FnGetCameraProperty),
            open: sym!(b"SVBOpenCamera\0", FnOpenCamera),
            close: sym!(b"SVBCloseCamera\0", FnCloseCamera),
            get_num_ctrl: sym!(b"SVBGetNumOfControls\0", FnGetNumOfControls),
            get_ctrl_caps: sym!(b"SVBGetControlCaps\0", FnGetControlCaps),
            get_ctrl_val: sym!(b"SVBGetControlValue\0", FnGetControlValue),
            set_ctrl_val: sym!(b"SVBSetControlValue\0", FnSetControlValue),
            set_img_type: sym!(b"SVBSetOutputImageType\0", FnSetOutputImageType),
            set_roi: sym!(b"SVBSetROIFormat\0", FnSetRoiFormat),
            start_cap: sym!(b"SVBStartVideoCapture\0", FnStartVideoCapture),
            stop_cap: sym!(b"SVBStopVideoCapture\0", FnStopVideoCapture),
            get_data: sym!(b"SVBGetVideoData\0", FnGetVideoData),
            set_mode,
            soft_trigger,
            pulse_guide,
            can_pulse_guide,
            get_pixel_size,
            loaded_from: path.display().to_string(),
            _lib: lib,
            io_lock: Mutex::new(()),
        })
    }
}

fn get_sdk() -> Result<Arc<SvbSdk>> {
    let cached = GLOBAL_SVB_SDK.get_or_init(|| {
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
            "SVBCameraSDK.dll / libSVBCameraSDK.so not found ({last_err})",
            "SVBCameraSDK.dll / libSVBCameraSDK.so nicht gefunden ({last_err})",
            last_err = last_err,
        ))
    });
    match cached {
        Ok(sdk) => Ok(Arc::clone(sdk)),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

pub fn sdk_status_label() -> String {
    match get_sdk() {
        Ok(sdk) => format!("SVBONY SDK ({})", sdk.loaded_from),
        Err(_) => "SVBCameraSDK.dll / libSVBCameraSDK.so not found".into(),
    }
}

pub fn enumerate_svb_cameras() -> Result<Vec<DiscoveredNativeCamera>> {
    let sdk = get_sdk()?;
    let _g = sdk.io_lock.lock().ok();
    let count = unsafe { (sdk.get_num)() }.max(0);
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let mut ci = SvbCameraInfo::default();
        if unsafe { (sdk.get_info)(&mut ci, idx) } == SVB_SUCCESS {
            out.push(DiscoveredNativeCamera {
                index: idx as u32,
                name: c_str(&ci.friendly_name),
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

pub struct SvbonyCamera {
    camera_index: u32,
    desired_bin: u16,
    desired_gain: Option<i32>,
    sdk: Option<Arc<SvbSdk>>,
    camera_id: Option<c_int>,
    prop: SvbCameraProperty,
    base_pixel_um: f64,
    use_raw16: bool,
    use_soft_trigger: bool,
    capturing: bool,
    info: Option<CameraInfo>,
}

impl SvbonyCamera {
    pub fn new(camera_index: u32, binning: u16, gain: Option<i32>) -> Self {
        Self {
            camera_index,
            desired_bin: binning.clamp(1, 4),
            desired_gain: gain,
            sdk: None,
            camera_id: None,
            prop: SvbCameraProperty::default(),
            base_pixel_um: 2.9,
            use_raw16: true,
            use_soft_trigger: false,
            capturing: false,
            info: None,
        }
    }

    fn supports_img_type(&self, img_type: c_int) -> bool {
        for &ft in &self.prop.supported_video_format {
            if ft == SVB_IMG_END {
                break;
            }
            if ft == img_type {
                return true;
            }
        }
        false
    }

    fn apply_roi_and_bin(&mut self, bin: u16) -> Result<(usize, usize, u16)> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "SVBONY SDK not initialized",
                "SVBONY SDK nicht initialisiert"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "SVBONY camera not open",
                "SVBONY Kamera nicht geöffnet"
            ))
        })?;

        let bins = parse_bins(&self.prop.supported_bins);
        let eff_bin = if bins.contains(&bin) {
            bin
        } else {
            bins.first().copied().unwrap_or(1)
        };
        let eff_w = ((self.prop.max_width.max(8) as usize / eff_bin as usize) & !7).max(8);
        let eff_h = ((self.prop.max_height.max(2) as usize / eff_bin as usize) & !1).max(2);

        let img_type = if self.supports_img_type(SVB_IMG_RAW16) {
            self.use_raw16 = true;
            SVB_IMG_RAW16
        } else {
            self.use_raw16 = false;
            SVB_IMG_RAW8
        };

        let _g = sdk.io_lock.lock().ok();
        if self.capturing {
            let _ = unsafe { (sdk.stop_cap)(cid) };
            self.capturing = false;
        }
        let rc =
            unsafe { (sdk.set_roi)(cid, 0, 0, eff_w as c_int, eff_h as c_int, eff_bin as c_int) };
        if rc != SVB_SUCCESS {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "SVBSetROIFormat({eff_w}x{eff_h}, bin={eff_bin}) failed (rc={rc})",
                "SVBSetROIFormat({eff_w}x{eff_h}, bin={eff_bin}) fehlgeschlagen (rc={rc})",
                eff_w = eff_w,
                eff_h = eff_h,
                eff_bin = eff_bin,
                rc = rc,
            )));
        }
        let _ = unsafe { (sdk.set_img_type)(cid, img_type) };
        let rc_cap = unsafe { (sdk.start_cap)(cid) };
        if rc_cap == SVB_SUCCESS {
            self.capturing = true;
        }
        Ok((eff_w, eff_h, eff_bin))
    }
}

impl CameraBackend for SvbonyCamera {
    fn connect(&mut self) -> Result<CameraInfo> {
        let sdk = get_sdk()?;
        let (ci, prop) = {
            let _g = sdk.io_lock.lock().ok();
            let count = unsafe { (sdk.get_num)() };
            if count <= 0 {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "No SVBONY camera found on USB.",
                    "Keine SVBONY-Kamera per USB gefunden."
                )));
            }
            let idx = (self.camera_index as c_int).min(count - 1);
            let mut info_s = SvbCameraInfo::default();
            let rc = unsafe { (sdk.get_info)(&mut info_s, idx) };
            if rc != SVB_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "SVBGetCameraInfo({idx}) failed (rc={rc})",
                    "SVBGetCameraInfo({idx}) fehlgeschlagen (rc={rc})",
                    idx = idx,
                    rc = rc,
                )));
            }
            let rc_open = unsafe { (sdk.open)(info_s.camera_id) };
            if rc_open != SVB_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "SVBOpenCamera({}) failed (rc={rc_open})",
                    "SVBOpenCamera({}) fehlgeschlagen (rc={rc_open})",
                    info_s.camera_id,
                    rc_open = rc_open,
                )));
            }
            let mut p = SvbCameraProperty::default();
            let rc_p = unsafe { (sdk.get_prop)(info_s.camera_id, &mut p) };
            if rc_p != SVB_SUCCESS {
                let _ = unsafe { (sdk.close)(info_s.camera_id) };
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "SVBGetCameraProperty failed (rc={rc_p})",
                    "SVBGetCameraProperty fehlgeschlagen (rc={rc_p})",
                    rc_p = rc_p,
                )));
            }
            (info_s, p)
        };

        let cid = ci.camera_id;
        self.prop = prop;
        self.camera_id = Some(cid);
        self.sdk = Some(Arc::clone(&sdk));

        let (mut gain_min, mut gain_max) = (None, None);
        let (px_um, can_st4) = {
            let _g = sdk.io_lock.lock().ok();
            let mut n_ctrl: c_int = 0;
            if unsafe { (sdk.get_num_ctrl)(cid, &mut n_ctrl) } == SVB_SUCCESS {
                for i in 0..n_ctrl {
                    let mut caps = SvbControlCaps::default();
                    if unsafe { (sdk.get_ctrl_caps)(cid, i, &mut caps) } == SVB_SUCCESS {
                        if caps.control_type == SVB_GAIN {
                            gain_min = Some(caps.min_value as i32);
                            gain_max = Some(caps.max_value as i32);
                        } else if caps.control_type == SVB_BLACK_LEVEL && caps.is_writable != 0 {
                            let _ = unsafe {
                                (sdk.set_ctrl_val)(
                                    cid,
                                    SVB_BLACK_LEVEL,
                                    caps.default_value,
                                    SVB_FALSE,
                                )
                            };
                        } else if caps.control_type == SVB_FRAME_SPEED_MODE && caps.is_writable != 0
                        {
                            // Mittlere Auslesegeschwindigkeit für stabilen USB-Betrieb
                            let _ = unsafe {
                                (sdk.set_ctrl_val)(cid, SVB_FRAME_SPEED_MODE, 1, SVB_FALSE)
                            };
                        }
                    }
                }
            }
            if let Some(g) = self.desired_gain {
                let clamped = match (gain_min, gain_max) {
                    (Some(lo), Some(hi)) => g.clamp(lo, hi),
                    _ => g.max(0),
                };
                let _ = unsafe { (sdk.set_ctrl_val)(cid, SVB_GAIN, clamped as c_long, SVB_FALSE) };
            }

            // Soft-Trigger aktivieren falls unterstützt (saubere Einzelbilder ohne alte Buffer-Frames)
            self.use_soft_trigger = false;
            if prop.is_trigger_cam != 0 {
                if let (Some(set_mode), Some(_)) = (sdk.set_mode, sdk.soft_trigger) {
                    if unsafe { set_mode(cid, SVB_MODE_TRIG_SOFT) } == SVB_SUCCESS {
                        self.use_soft_trigger = true;
                    }
                }
            } else if let Some(set_mode) = sdk.set_mode {
                let _ = unsafe { set_mode(cid, SVB_MODE_NORMAL) };
            }

            let mut px = 2.9f32;
            if let Some(f) = sdk.get_pixel_size {
                let _ = unsafe { f(cid, &mut px) };
            }
            let mut st4 = SVB_FALSE;
            if let Some(f) = sdk.can_pulse_guide {
                let _ = unsafe { f(cid, &mut st4) };
            }
            (
                if px > 0.1 { px as f64 } else { 2.9 },
                st4 != SVB_FALSE && sdk.pulse_guide.is_some(),
            )
        };
        self.base_pixel_um = px_um;

        let (eff_w, eff_h, eff_bin) = self.apply_roi_and_bin(self.desired_bin)?;

        let (gain, temp_c) = {
            let _g = sdk.io_lock.lock().ok();
            let mut gv: c_long = 0;
            let mut is_auto = SVB_FALSE;
            let g = if unsafe { (sdk.get_ctrl_val)(cid, SVB_GAIN, &mut gv, &mut is_auto) }
                == SVB_SUCCESS
            {
                Some(gv as i32)
            } else {
                None
            };
            let mut tv: c_long = 0;
            let t = if unsafe {
                (sdk.get_ctrl_val)(cid, SVB_CURRENT_TEMPERATURE, &mut tv, &mut is_auto)
            } == SVB_SUCCESS
            {
                Some(tv as f64 / 10.0)
            } else {
                None
            };
            (g, t)
        };

        let info = CameraInfo {
            name: c_str(&ci.friendly_name),
            driver_label: format!(
                "SVBONY Native ({})",
                if self.use_raw16 { "RAW16" } else { "RAW8" }
            ),
            width: eff_w,
            height: eff_h,
            pixel_size_um: self.base_pixel_um * eff_bin as f64,
            max_adu: if self.use_raw16 { 65535 } else { 255 },
            bin_x: eff_bin,
            bin_y: eff_bin,
            supported_bins: parse_bins(&prop.supported_bins),
            gain,
            gain_min,
            gain_max,
            sensor_temp_c: temp_c,
            can_pulse_guide: can_st4,
            is_color: prop.is_color_cam != 0,
            adc_bits: u8::try_from(prop.max_bit_depth)
                .ok()
                .filter(|b| (8..=16).contains(b)),
            e_per_adu: None,
            e_per_adu_note: "",
        };
        self.info = Some(info.clone());
        Ok(info)
    }

    fn disconnect(&mut self) {
        if let (Some(sdk), Some(cid)) = (self.sdk.as_ref(), self.camera_id.take()) {
            let _g = sdk.io_lock.lock().ok();
            if self.capturing {
                let _ = unsafe { (sdk.stop_cap)(cid) };
                self.capturing = false;
            }
            let _ = unsafe { (sdk.close)(cid) };
        }
        self.info = None;
    }

    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()> {
        if duration_ms == 0 || direction > 3 {
            return Ok(());
        }
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "SVBONY not connected",
                "SVBONY nicht verbunden"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "SVBONY not open",
                "SVBONY nicht geöffnet"
            ))
        })?;
        let guide_fn = sdk.pulse_guide.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "SVBONY SDK does not support SVBPulseGuide",
                "SVBONY SDK unterstützt SVBPulseGuide nicht"
            ))
        })?;
        let dur = duration_ms.min(5000) as c_int;
        let _g = sdk.io_lock.lock().ok();
        let rc = unsafe { guide_fn(cid, direction as c_int, dur) };
        if rc != SVB_SUCCESS {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "SVBPulseGuide(dir={direction}, {dur}ms) failed (rc={rc})",
                "SVBPulseGuide(dir={direction}, {dur}ms) fehlgeschlagen (rc={rc})",
                direction = direction,
                dur = dur,
                rc = rc,
            )));
        }
        Ok(())
    }

    fn set_binning(&mut self, bin: u16) -> Result<CameraInfo> {
        self.desired_bin = bin.clamp(1, 4);
        let (eff_w, eff_h, eff_bin) = self.apply_roi_and_bin(self.desired_bin)?;
        if let Some(info) = self.info.as_mut() {
            info.width = eff_w;
            info.height = eff_h;
            info.bin_x = eff_bin;
            info.bin_y = eff_bin;
            info.pixel_size_um = self.base_pixel_um * eff_bin as f64;
            return Ok(info.clone());
        }
        Err(anyhow!(crate::ui::i18n::l10n!(
            "SVBONY not connected",
            "SVBONY nicht verbunden"
        )))
    }

    fn set_gain(&mut self, gain: i32) -> Result<Option<i32>> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "SVBONY not connected",
                "SVBONY nicht verbunden"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "SVBONY not open",
                "SVBONY nicht geöffnet"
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
        let rc = unsafe { (sdk.set_ctrl_val)(cid, SVB_GAIN, clamped as c_long, SVB_FALSE) };
        if rc != SVB_SUCCESS {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "SVBSetControlValue(GAIN={clamped}) failed (rc={rc})",
                "SVBSetControlValue(GAIN={clamped}) fehlgeschlagen (rc={rc})",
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
        let cid = self.camera_id?;
        let _g = sdk.io_lock.lock().ok();
        let mut tv: c_long = 0;
        let mut is_auto = SVB_FALSE;
        let t =
            if unsafe { (sdk.get_ctrl_val)(cid, SVB_CURRENT_TEMPERATURE, &mut tv, &mut is_auto) }
                == SVB_SUCCESS
            {
                Some(tv as f64 / 10.0)
            } else {
                None
            };
        if let Some(info) = self.info.as_mut() {
            info.sensor_temp_c = t;
        }
        t
    }

    fn capture_frame(&mut self, frame_id: u64, exposure_s: f64) -> Result<CameraFrame> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "SVBONY not connected",
                "SVBONY nicht verbunden"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "SVBONY not open",
                "SVBONY nicht geöffnet"
            ))
        })?;
        let (width, height, max_adu) = self
            .info
            .as_ref()
            .map(|i| (i.width, i.height, i.max_adu))
            .ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "SVBONY camera info missing",
                "SVBONY Kamera-Info fehlt"
            ))
        })?;

        let exp_us = (exposure_s * 1_000_000.0)
            .round()
            .clamp(100.0, 60_000_000.0) as c_long;
        let wait_ms = ((exposure_s * 1000.0) as i32 + 5000).clamp(1500, 65_000);
        let bytes_per_px = if self.use_raw16 { 2 } else { 1 };
        let mut raw = vec![0u8; width * height * bytes_per_px];

        let t_read = Instant::now();
        {
            let _g = sdk.io_lock.lock().ok();
            let _ = unsafe { (sdk.set_ctrl_val)(cid, SVB_EXPOSURE, exp_us, SVB_FALSE) };
            if self.use_soft_trigger {
                if let Some(trig) = sdk.soft_trigger {
                    let _ = unsafe { trig(cid) };
                }
            }
            let rc = unsafe { (sdk.get_data)(cid, raw.as_mut_ptr(), raw.len() as c_long, wait_ms) };
            if rc != SVB_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "SVBGetVideoData failed (rc={rc})",
                    "SVBGetVideoData fehlgeschlagen (rc={rc})",
                    rc = rc,
                )));
            }
        }
        let readout_ms = t_read.elapsed().as_secs_f32() * 1000.0;
        let pixels = crate::hardware::zwo_asi::decode_zwo_raw_buffer(&raw, self.use_raw16);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svb_sdk_enumeration_does_not_crash() {
        let lbl = sdk_status_label();
        let _ = enumerate_svb_cameras();
        assert!(!lbl.is_empty());
    }
}
