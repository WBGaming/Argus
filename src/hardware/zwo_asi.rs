use crate::hardware::{CameraBackend, CameraFrame, CameraInfo, DiscoveredZwoCamera};
use anyhow::{Context, Result, anyhow};
use libloading::Library;
use std::ffi::{CStr, c_char, c_int, c_long, c_uchar};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

// ==============================================================================
// OFFIZIELLE ZWO ASI SDK C-ABI KONSTANTEN & STRUKTUREN (ASICamera2.h)
// ==============================================================================

const ASI_SUCCESS: c_int = 0;

const ASI_IMG_RAW8: c_int = 0;
const ASI_IMG_RAW16: c_int = 2;
const ASI_IMG_END: c_int = -1;

const ASI_GAIN: c_int = 0;
const ASI_EXPOSURE: c_int = 1;
const ASI_OFFSET: c_int = 5;
const ASI_BANDWIDTHOVERLOAD: c_int = 6;
const ASI_TEMPERATURE: c_int = 8;
const ASI_HIGH_SPEED_MODE: c_int = 14;

const ASI_EXP_WORKING: c_int = 1;
const ASI_EXP_SUCCESS: c_int = 2;
const ASI_EXP_FAILED: c_int = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct AsiCameraInfo {
    name: [c_char; 64],
    camera_id: c_int,
    max_height: c_long,
    max_width: c_long,
    is_color_cam: c_int,
    bayer_pattern: c_int,
    supported_bins: [c_int; 16],
    supported_video_format: [c_int; 8],
    pixel_size: f64,
    mechanical_shutter: c_int,
    st4_port: c_int,
    is_cooler_cam: c_int,
    is_usb3_host: c_int,
    is_usb3_camera: c_int,
    elec_per_adu: f32,
    bit_depth: c_int,
    is_trigger_cam: c_int,
    unused: [c_char; 16],
}

impl Default for AsiCameraInfo {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AsiControlCaps {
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

impl Default for AsiControlCaps {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

fn c_name_to_string(buf: &[c_char]) -> String {
    unsafe {
        CStr::from_ptr(buf.as_ptr())
            .to_string_lossy()
            .trim()
            .to_string()
    }
}

fn asi_err_name(code: c_int) -> &'static str {
    match code {
        0 => "ASI_SUCCESS",
        1 => "ASI_ERROR_INVALID_INDEX",
        2 => "ASI_ERROR_INVALID_ID",
        3 => "ASI_ERROR_INVALID_CONTROL_TYPE",
        4 => "ASI_ERROR_CAMERA_CLOSED",
        5 => "ASI_ERROR_CAMERA_REMOVED",
        6 => "ASI_ERROR_INVALID_PATH",
        7 => "ASI_ERROR_INVALID_FILEFORMAT",
        8 => "ASI_ERROR_INVALID_SIZE",
        9 => "ASI_ERROR_INVALID_IMGTYPE",
        10 => "ASI_ERROR_OUTOF_BOUNDARY",
        11 => "ASI_ERROR_TIMEOUT",
        12 => "ASI_ERROR_INVALID_SEQUENCE",
        13 => "ASI_ERROR_BUFFER_TOO_SMALL",
        14 => "ASI_ERROR_VIDEO_MODE_ACTIVE",
        15 => "ASI_ERROR_EXPOSURE_IN_PROGRESS",
        16 => "ASI_ERROR_GENERAL_ERROR",
        17 => "ASI_ERROR_INVALID_MODE",
        _ => "ASI_ERROR_UNKNOWN",
    }
}

// ==============================================================================
// DYNAMISCHER SDK-LOADER (FINDET ASICamera2.dll / libASICamera2.so AUTOMATISCH)
// ==============================================================================

type FnGetNumCameras = unsafe extern "C" fn() -> c_int;
type FnGetCameraProperty = unsafe extern "C" fn(*mut AsiCameraInfo, c_int) -> c_int;
type FnOpenCamera = unsafe extern "C" fn(c_int) -> c_int;
type FnInitCamera = unsafe extern "C" fn(c_int) -> c_int;
type FnCloseCamera = unsafe extern "C" fn(c_int) -> c_int;
type FnGetNumOfControls = unsafe extern "C" fn(c_int, *mut c_int) -> c_int;
type FnGetControlCaps = unsafe extern "C" fn(c_int, c_int, *mut AsiControlCaps) -> c_int;
type FnGetControlValue = unsafe extern "C" fn(c_int, c_int, *mut c_long, *mut c_int) -> c_int;
type FnSetControlValue = unsafe extern "C" fn(c_int, c_int, c_long, c_int) -> c_int;
type FnSetRoiFormat = unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_int) -> c_int;
type FnSetStartPos = unsafe extern "C" fn(c_int, c_int, c_int) -> c_int;
type FnStartExposure = unsafe extern "C" fn(c_int, c_int) -> c_int;
type FnStopExposure = unsafe extern "C" fn(c_int) -> c_int;
type FnGetExpStatus = unsafe extern "C" fn(c_int, *mut c_int) -> c_int;
type FnGetDataAfterExp = unsafe extern "C" fn(c_int, *mut c_uchar, c_long) -> c_int;
type FnPulseGuideOn = unsafe extern "C" fn(c_int, c_int) -> c_int;
type FnPulseGuideOff = unsafe extern "C" fn(c_int, c_int) -> c_int;

struct AsiSdk {
    _lib: Library,
    loaded_from: String,
    get_num_cameras: FnGetNumCameras,
    get_camera_property: FnGetCameraProperty,
    open_camera: FnOpenCamera,
    init_camera: FnInitCamera,
    close_camera: FnCloseCamera,
    get_num_of_controls: FnGetNumOfControls,
    get_control_caps: FnGetControlCaps,
    get_control_value: FnGetControlValue,
    set_control_value: FnSetControlValue,
    set_roi_format: FnSetRoiFormat,
    set_start_pos: FnSetStartPos,
    start_exposure: FnStartExposure,
    stop_exposure: FnStopExposure,
    get_exp_status: FnGetExpStatus,
    get_data_after_exp: FnGetDataAfterExp,
    pulse_guide_on: FnPulseGuideOn,
    pulse_guide_off: FnPulseGuideOff,
    /// Serialisiert ST-4 / USB-Zugriffe sicher zwischen Belichtungs- & ST-4-Timer-Threads
    io_lock: Mutex<()>,
}

unsafe impl Send for AsiSdk {}
unsafe impl Sync for AsiSdk {}

static GLOBAL_ASI_SDK: OnceLock<Result<Arc<AsiSdk>, String>> = OnceLock::new();

fn candidate_library_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));

    #[cfg(windows)]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("ASICamera2.dll"));
            paths.push(d.join("drivers").join("ASICamera2.dll"));
        }
        paths.push(PathBuf::from("ASICamera2.dll"));
        paths.push(PathBuf::from("drivers\\ASICamera2.dll"));
        // Typische Installationspfade von N.I.N.A., PHD2, ASIStudio & SharpCap (64-Bit!)
        for p in [
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\ASI\ASICamera2.dll",
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\ASICamera2.dll",
            r"C:\Program Files\ASIStudio\ASICamera2.dll",
            r"C:\Program Files\ZWO Design\ASIStudio\ASICamera2.dll",
            r"C:\Program Files\PHDGuiding2\ASICamera2.dll",
            r"C:\Program Files\SharpCap 4.1 (64 bit)\ASICamera2.dll",
            r"C:\Program Files\SharpCap 4.0 (64 bit)\ASICamera2.dll",
            r"C:\Program Files\Common Files\ASCOM\Camera\ASICamera2.dll",
        ] {
            paths.push(PathBuf::from(p));
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("libASICamera2.so"));
        }
        paths.push(PathBuf::from("libASICamera2.so"));
        paths.push(PathBuf::from("/usr/lib/libASICamera2.so"));
        paths.push(PathBuf::from("/usr/local/lib/libASICamera2.so"));
        paths.push(PathBuf::from("/usr/lib/x86_64-linux-gnu/libASICamera2.so"));
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("libASICamera2.dylib"));
        }
        paths.push(PathBuf::from("libASICamera2.dylib"));
        paths.push(PathBuf::from("/usr/local/lib/libASICamera2.dylib"));
    }

    paths
}

fn load_sdk_from(path: &Path) -> Result<AsiSdk> {
    unsafe {
        let lib = Library::new(path).with_context(|| {
            crate::ui::i18n::l10n!(
                "Could not load ZWO SDK '{}'",
                "Konnte ZWO SDK '{}' nicht laden",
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

        let get_num_cameras = sym!(b"ASIGetNumOfConnectedCameras\0", FnGetNumCameras);
        let get_camera_property = sym!(b"ASIGetCameraProperty\0", FnGetCameraProperty);
        let open_camera = sym!(b"ASIOpenCamera\0", FnOpenCamera);
        let init_camera = sym!(b"ASIInitCamera\0", FnInitCamera);
        let close_camera = sym!(b"ASICloseCamera\0", FnCloseCamera);
        let get_num_of_controls = sym!(b"ASIGetNumOfControls\0", FnGetNumOfControls);
        let get_control_caps = sym!(b"ASIGetControlCaps\0", FnGetControlCaps);
        let get_control_value = sym!(b"ASIGetControlValue\0", FnGetControlValue);
        let set_control_value = sym!(b"ASISetControlValue\0", FnSetControlValue);
        let set_roi_format = sym!(b"ASISetROIFormat\0", FnSetRoiFormat);
        let set_start_pos = sym!(b"ASISetStartPos\0", FnSetStartPos);
        let start_exposure = sym!(b"ASIStartExposure\0", FnStartExposure);
        let stop_exposure = sym!(b"ASIStopExposure\0", FnStopExposure);
        let get_exp_status = sym!(b"ASIGetExpStatus\0", FnGetExpStatus);
        let get_data_after_exp = sym!(b"ASIGetDataAfterExp\0", FnGetDataAfterExp);
        let pulse_guide_on = sym!(b"ASIPulseGuideOn\0", FnPulseGuideOn);
        let pulse_guide_off = sym!(b"ASIPulseGuideOff\0", FnPulseGuideOff);

        Ok(AsiSdk {
            _lib: lib,
            loaded_from: path.display().to_string(),
            get_num_cameras,
            get_camera_property,
            open_camera,
            init_camera,
            close_camera,
            get_num_of_controls,
            get_control_caps,
            get_control_value,
            set_control_value,
            set_roi_format,
            set_start_pos,
            start_exposure,
            stop_exposure,
            get_exp_status,
            get_data_after_exp,
            pulse_guide_on,
            pulse_guide_off,
            io_lock: Mutex::new(()),
        })
    }
}

fn get_sdk() -> Result<Arc<AsiSdk>> {
    let cached = GLOBAL_ASI_SDK.get_or_init(|| {
        let mut last_err = String::new();
        for p in candidate_library_paths() {
            // Für explizite Pfade erst prüfen ob Datei existiert; Bare-Name ("ASICamera2.dll") immer über PATH testen
            let is_bare = p.components().count() == 1;
            if !is_bare && !p.exists() {
                continue;
            }
            match load_sdk_from(&p) {
                Ok(sdk) => return Ok(Arc::new(sdk)),
                Err(e) => {
                    last_err = format!("{e:#}");
                }
            }
        }
        Err(crate::ui::i18n::l10n!("64-bit ZWO ASICamera2.dll not found. Place 'ASICamera2.dll' (x64) from the ZWO SDK or N.I.N.A./ASIStudio next to argus.exe or in 'drivers/'. ({last_err})", "64-Bit ZWO ASICamera2.dll nicht gefunden. Bitte 'ASICamera2.dll' (x64) aus dem ZWO SDK oder N.I.N.A./ASIStudio neben argus.exe oder in 'drivers/' ablegen. ({last_err})",
last_err = last_err,
        ))
    });

    match cached {
        Ok(sdk) => Ok(Arc::clone(sdk)),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

/// Ob das ZWO-SDK geladen werden konnte.
pub fn sdk_loaded() -> bool {
    get_sdk().is_ok()
}

pub fn sdk_status_label() -> String {
    match get_sdk() {
        Ok(sdk) => crate::ui::i18n::l10n!(
            "ZWO SDK loaded ({})",
            "ZWO SDK geladen ({})",
            sdk.loaded_from
        ),
        Err(_) => crate::ui::i18n::t(
            "ASICamera2.dll (x64) not found, place it next to argus.exe or in drivers/",
            "ASICamera2.dll (x64) nicht gefunden — neben argus.exe oder in drivers/ ablegen",
        )
        .into(),
    }
}

fn parse_supported_bins(raw: &[c_int; 16]) -> Vec<u16> {
    let mut bins = Vec::new();
    for &sb in raw {
        if sb <= 0 {
            break;
        }
        if sb <= 8 {
            let b = sb as u16;
            if !bins.contains(&b) {
                bins.push(b);
            }
        }
    }
    if bins.is_empty() {
        bins.push(1);
    }
    bins.sort_unstable();
    bins
}

/// Durchsucht alle nativ über USB angeschlossenen ZWO ASI Kameras (ASI120MM Mini, 290MM, 220MM, 174MM, etc.).
pub fn enumerate_zwo_cameras() -> Result<Vec<DiscoveredZwoCamera>> {
    let sdk = get_sdk()?;
    let _guard = sdk.io_lock.lock().ok();
    let count = unsafe { (sdk.get_num_cameras)() }.max(0);
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let mut prop = AsiCameraInfo::default();
        let rc = unsafe { (sdk.get_camera_property)(&mut prop, idx) };
        if rc == ASI_SUCCESS {
            out.push(DiscoveredZwoCamera {
                index: idx as u32,
                camera_id: prop.camera_id,
                name: c_name_to_string(&prop.name),
                width: prop.max_width.max(0) as usize,
                height: prop.max_height.max(0) as usize,
                pixel_size_um: prop.pixel_size,
                has_st4: prop.st4_port != 0,
                is_color: prop.is_color_cam != 0,
                is_usb3: prop.is_usb3_camera != 0,
                supported_bins: parse_supported_bins(&prop.supported_bins),
            });
        }
    }
    Ok(out)
}

// ==============================================================================
// NATIVES ZWO ASI KAMERA-BACKEND (CameraBackend)
// ==============================================================================

pub struct ZwoAsiCamera {
    camera_index: u32,
    desired_bin: u16,
    desired_gain: Option<i32>,
    sdk: Option<Arc<AsiSdk>>,
    camera_id: Option<c_int>,
    prop: AsiCameraInfo,
    use_raw16: bool,
    info: Option<CameraInfo>,
}

impl ZwoAsiCamera {
    pub fn new(camera_index: u32, binning: u16, gain: Option<i32>) -> Self {
        Self {
            camera_index,
            desired_bin: binning.clamp(1, 4),
            desired_gain: gain,
            sdk: None,
            camera_id: None,
            prop: AsiCameraInfo::default(),
            use_raw16: true,
            info: None,
        }
    }

    fn supports_bin(&self, b: u16) -> bool {
        let bi = b as c_int;
        for &sb in &self.prop.supported_bins {
            if sb == 0 {
                break;
            }
            if sb == bi {
                return true;
            }
        }
        b == 1
    }

    fn supports_img_type(&self, img_type: c_int) -> bool {
        for &ft in &self.prop.supported_video_format {
            if ft == ASI_IMG_END {
                break;
            }
            if ft == img_type {
                return true;
            }
        }
        false
    }

    fn apply_roi_and_binning(&mut self, bin: u16) -> Result<(usize, usize, u16)> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ZWO SDK not initialized",
                "ZWO SDK nicht initialisiert"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ZWO camera not open",
                "ZWO Kamera nicht geöffnet"
            ))
        })?;

        let eff_bin = if self.supports_bin(bin) { bin } else { 1 };
        // ZWO-Hardware-Pflicht: Breite durch 8 teilbar, Höhe durch 2 teilbar!
        let max_w = self.prop.max_width.max(8) as usize;
        let max_h = self.prop.max_height.max(2) as usize;
        let eff_w = ((max_w / eff_bin as usize) & !7).max(8);
        let eff_h = ((max_h / eff_bin as usize) & !1).max(2);

        let img_type = if self.supports_img_type(ASI_IMG_RAW16) {
            self.use_raw16 = true;
            ASI_IMG_RAW16
        } else {
            self.use_raw16 = false;
            ASI_IMG_RAW8
        };

        let _guard = sdk.io_lock.lock().ok();
        let rc = unsafe {
            (sdk.set_roi_format)(
                cid,
                eff_w as c_int,
                eff_h as c_int,
                eff_bin as c_int,
                img_type,
            )
        };
        if rc != ASI_SUCCESS {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "ASISetROIFormat({eff_w}x{eff_h}, bin={eff_bin}) failed: {} ({rc})",
                "ASISetROIFormat({eff_w}x{eff_h}, bin={eff_bin}) fehlgeschlagen: {} ({rc})",
                asi_err_name(rc),
                eff_w = eff_w,
                eff_h = eff_h,
                eff_bin = eff_bin,
                rc = rc,
            )));
        }
        let _ = unsafe { (sdk.set_start_pos)(cid, 0, 0) };
        Ok((eff_w, eff_h, eff_bin))
    }
}

impl CameraBackend for ZwoAsiCamera {
    fn connect(&mut self) -> Result<CameraInfo> {
        let sdk = get_sdk()?;
        let num = {
            let _g = sdk.io_lock.lock().ok();
            unsafe { (sdk.get_num_cameras)() }
        };
        if num <= 0 {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "No ZWO ASI camera found on USB (ASI120MM / 290MM / 220MM connected?).",
                "Keine ZWO ASI Kamera per USB gefunden (ASI120MM / 290MM / 220MM angeschlossen?)."
            )));
        }
        let idx = (self.camera_index as c_int).min(num - 1);
        let mut prop = AsiCameraInfo::default();
        {
            let _g = sdk.io_lock.lock().ok();
            let rc = unsafe { (sdk.get_camera_property)(&mut prop, idx) };
            if rc != ASI_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ASIGetCameraProperty({idx}) failed: {} ({rc})",
                    "ASIGetCameraProperty({idx}) fehlgeschlagen: {} ({rc})",
                    asi_err_name(rc),
                    idx = idx,
                    rc = rc,
                )));
            }
            let rc_open = unsafe { (sdk.open_camera)(prop.camera_id) };
            if rc_open != ASI_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ASIOpenCamera({}) failed: {} ({rc_open})",
                    "ASIOpenCamera({}) fehlgeschlagen: {} ({rc_open})",
                    prop.camera_id,
                    asi_err_name(rc_open),
                    rc_open = rc_open,
                )));
            }
            let rc_init = unsafe { (sdk.init_camera)(prop.camera_id) };
            if rc_init != ASI_SUCCESS {
                let _ = unsafe { (sdk.close_camera)(prop.camera_id) };
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ASIInitCamera({}) failed: {} ({rc_init})",
                    "ASIInitCamera({}) fehlgeschlagen: {} ({rc_init})",
                    prop.camera_id,
                    asi_err_name(rc_init),
                    rc_init = rc_init,
                )));
            }
        }

        let cid = prop.camera_id;
        self.prop = prop;
        self.camera_id = Some(cid);
        self.sdk = Some(Arc::clone(&sdk));

        // Controls abfragen: Gain-Grenzen + USB-Bandbreite konservativ für ASI120MM Mini setzen
        let mut gain_min: Option<i32> = None;
        let mut gain_max: Option<i32> = None;
        {
            let _g = sdk.io_lock.lock().ok();
            let mut n_ctrl: c_int = 0;
            if unsafe { (sdk.get_num_of_controls)(cid, &mut n_ctrl) } == ASI_SUCCESS {
                for i in 0..n_ctrl {
                    let mut caps = AsiControlCaps::default();
                    if unsafe { (sdk.get_control_caps)(cid, i, &mut caps) } == ASI_SUCCESS {
                        if caps.control_type == ASI_GAIN {
                            gain_min = Some(caps.min_value as i32);
                            gain_max = Some(caps.max_value as i32);
                        } else if caps.control_type == ASI_BANDWIDTHOVERLOAD
                            && caps.is_writable != 0
                        {
                            // Stabiler USB-Traffic (verhindert Hänger bei USB-2.0 ASI120MM Mini!)
                            let safe_bw = (caps.min_value.max(40)).min(caps.max_value);
                            let _ = unsafe {
                                (sdk.set_control_value)(cid, ASI_BANDWIDTHOVERLOAD, safe_bw, 0)
                            };
                        } else if caps.control_type == ASI_HIGH_SPEED_MODE && caps.is_writable != 0
                        {
                            // 12-Bit voller Dynamikumfang statt 10-Bit High-Speed-Kompression
                            let _ =
                                unsafe { (sdk.set_control_value)(cid, ASI_HIGH_SPEED_MODE, 0, 0) };
                        } else if caps.control_type == ASI_OFFSET && caps.is_writable != 0 {
                            let _ = unsafe {
                                (sdk.set_control_value)(cid, ASI_OFFSET, caps.default_value, 0)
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
                let _ = unsafe { (sdk.set_control_value)(cid, ASI_GAIN, clamped as c_long, 0) };
            }
        }

        let (eff_w, eff_h, eff_bin) = self.apply_roi_and_binning(self.desired_bin)?;

        let (gain, sensor_temp_c) = {
            let _g = sdk.io_lock.lock().ok();
            let mut g_val: c_long = 0;
            let mut is_auto: c_int = 0;
            let g = if unsafe { (sdk.get_control_value)(cid, ASI_GAIN, &mut g_val, &mut is_auto) }
                == ASI_SUCCESS
            {
                Some(g_val as i32)
            } else {
                None
            };
            let mut t_val: c_long = 0;
            let t = if unsafe {
                (sdk.get_control_value)(cid, ASI_TEMPERATURE, &mut t_val, &mut is_auto)
            } == ASI_SUCCESS
            {
                Some(t_val as f64 / 10.0)
            } else {
                None
            };
            (g, t)
        };

        let cam_name = c_name_to_string(&prop.name);
        let max_adu = if self.use_raw16 { 65535 } else { 255 };
        let px_um = if prop.pixel_size > 0.1 {
            prop.pixel_size
        } else {
            2.9
        };

        let info = CameraInfo {
            name: cam_name,
            driver_label: format!(
                "ZWO Native ({}, {})",
                if self.use_raw16 { "RAW16" } else { "RAW8" },
                if prop.is_usb3_camera != 0 {
                    "USB3"
                } else {
                    "USB2"
                }
            ),
            width: eff_w,
            height: eff_h,
            pixel_size_um: px_um * eff_bin as f64,
            max_adu,
            bin_x: eff_bin,
            bin_y: eff_bin,
            supported_bins: parse_supported_bins(&prop.supported_bins),
            gain,
            gain_min,
            gain_max,
            sensor_temp_c,
            can_pulse_guide: prop.st4_port != 0,
            is_color: prop.is_color_cam != 0,
            adc_bits: u8::try_from(prop.bit_depth)
                .ok()
                .filter(|b| (8..=16).contains(b)),
            e_per_adu: (prop.elec_per_adu.is_finite() && prop.elec_per_adu > 0.0)
                .then_some(prop.elec_per_adu),
            // Laut ZWO-SDK der Wert bei Gain 0 in nativen ADU; bei Gain g (0,1 dB) gilt e0 / 10^(g/200)
            e_per_adu_note: "zwo: gain 0, native ADU",
        };
        self.info = Some(info.clone());
        Ok(info)
    }

    fn disconnect(&mut self) {
        self.abort_exposure();
        if let (Some(sdk), Some(cid)) = (self.sdk.as_ref(), self.camera_id.take()) {
            let _g = sdk.io_lock.lock().ok();
            // Sicherheit: Alle 4 ST-4-Richtungen abschalten, damit Montierung nie wegläuft!
            for dir in 0..4 {
                let _ = unsafe { (sdk.pulse_guide_off)(cid, dir) };
            }
            let _ = unsafe { (sdk.close_camera)(cid) };
        }
        self.info = None;
    }

    fn abort_exposure(&mut self) {
        if let (Some(sdk), Some(cid)) = (self.sdk.as_ref(), self.camera_id) {
            let _g = sdk.io_lock.lock().ok();
            let _ = unsafe { (sdk.stop_exposure)(cid) };
        }
    }

    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()> {
        if duration_ms == 0 || direction > 3 {
            return Ok(());
        }
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ZWO camera not connected",
                "ZWO Kamera nicht verbunden"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ZWO camera not open",
                "ZWO Kamera nicht geöffnet"
            ))
        })?;

        {
            let _g = sdk.io_lock.lock().ok();
            let rc = unsafe { (sdk.pulse_guide_on)(cid, direction as c_int) };
            if rc != ASI_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ASIPulseGuideOn({direction}) failed: {} ({rc})",
                    "ASIPulseGuideOn({direction}) fehlgeschlagen: {} ({rc})",
                    asi_err_name(rc),
                    direction = direction,
                    rc = rc,
                )));
            }
        }

        // Non-blocking Abschalt-Timer -> gleichzeitige RA + DEC ST-4 Pulse ohne Blockierung der Belichtung!
        let sdk_bg = Arc::clone(sdk);
        let dir_i = direction as c_int;
        let dur = Duration::from_millis(duration_ms.min(5000) as u64);
        thread::spawn(move || {
            thread::sleep(dur);
            let _g = sdk_bg.io_lock.lock().ok();
            let _ = unsafe { (sdk_bg.pulse_guide_off)(cid, dir_i) };
        });
        Ok(())
    }

    fn set_binning(&mut self, bin: u16) -> Result<CameraInfo> {
        self.desired_bin = bin.clamp(1, 4);
        let base_px = if self.prop.pixel_size > 0.1 {
            self.prop.pixel_size
        } else {
            2.9
        };
        let (eff_w, eff_h, eff_bin) = self.apply_roi_and_binning(self.desired_bin)?;
        if let Some(info) = self.info.as_mut() {
            info.width = eff_w;
            info.height = eff_h;
            info.bin_x = eff_bin;
            info.bin_y = eff_bin;
            info.pixel_size_um = base_px * eff_bin as f64;
            return Ok(info.clone());
        }
        Err(anyhow!(crate::ui::i18n::l10n!(
            "ZWO camera not connected",
            "ZWO Kamera nicht verbunden"
        )))
    }

    fn set_gain(&mut self, gain: i32) -> Result<Option<i32>> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ZWO camera not connected",
                "ZWO Kamera nicht verbunden"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ZWO camera not open",
                "ZWO Kamera nicht geöffnet"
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
        let rc = unsafe { (sdk.set_control_value)(cid, ASI_GAIN, clamped as c_long, 0) };
        if rc != ASI_SUCCESS {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "ASISetControlValue(GAIN={clamped}) failed: {} ({rc})",
                "ASISetControlValue(GAIN={clamped}) fehlgeschlagen: {} ({rc})",
                asi_err_name(rc),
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
        let mut t_val: c_long = 0;
        let mut is_auto: c_int = 0;
        let t =
            if unsafe { (sdk.get_control_value)(cid, ASI_TEMPERATURE, &mut t_val, &mut is_auto) }
                == ASI_SUCCESS
            {
                Some(t_val as f64 / 10.0)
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
                "ZWO camera not connected",
                "ZWO Kamera nicht verbunden"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ZWO camera not open",
                "ZWO Kamera nicht geöffnet"
            ))
        })?;
        let (width, height, max_adu) = self
            .info
            .as_ref()
            .map(|i| (i.width, i.height, i.max_adu))
            .ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ZWO camera info missing",
                "ZWO Kamera-Info fehlt"
            ))
        })?;

        let exp_us = (exposure_s * 1_000_000.0).round().clamp(32.0, 60_000_000.0) as c_long;
        {
            let _g = sdk.io_lock.lock().ok();
            let rc_exp = unsafe { (sdk.set_control_value)(cid, ASI_EXPOSURE, exp_us, 0) };
            if rc_exp != ASI_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ASISetControlValue(EXPOSURE) failed: {} ({rc_exp})",
                    "ASISetControlValue(EXPOSURE) fehlgeschlagen: {} ({rc_exp})",
                    asi_err_name(rc_exp),
                    rc_exp = rc_exp,
                )));
            }
            let rc_start = unsafe { (sdk.start_exposure)(cid, 0) };
            if rc_start != ASI_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ASIStartExposure failed: {} ({rc_start})",
                    "ASIStartExposure fehlgeschlagen: {} ({rc_start})",
                    asi_err_name(rc_start),
                    rc_start = rc_start,
                )));
            }
        }

        let deadline = Instant::now() + Duration::from_secs_f64(exposure_s + 15.0);
        loop {
            let status = {
                let _g = sdk.io_lock.lock().ok();
                let mut st: c_int = ASI_EXP_WORKING;
                let rc = unsafe { (sdk.get_exp_status)(cid, &mut st) };
                if rc != ASI_SUCCESS {
                    return Err(anyhow!(crate::ui::i18n::l10n!(
                        "ASIGetExpStatus failed: {} ({rc})",
                        "ASIGetExpStatus fehlgeschlagen: {} ({rc})",
                        asi_err_name(rc),
                        rc = rc,
                    )));
                }
                st
            };
            if status == ASI_EXP_SUCCESS {
                break;
            }
            if status == ASI_EXP_FAILED {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ZWO exposure failed (ASI_EXP_FAILED)",
                    "ZWO Belichtung fehlgeschlagen (ASI_EXP_FAILED)"
                )));
            }
            if Instant::now() > deadline {
                self.abort_exposure();
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ZWO timeout waiting for end of exposure",
                    "ZWO Timeout beim Warten auf Belichtungsende"
                )));
            }
            thread::sleep(Duration::from_millis(8));
        }

        let t_read = Instant::now();
        let n_px = width * height;
        let bytes_per_px = if self.use_raw16 { 2 } else { 1 };
        let mut raw = vec![0u8; n_px * bytes_per_px];
        {
            let _g = sdk.io_lock.lock().ok();
            let rc =
                unsafe { (sdk.get_data_after_exp)(cid, raw.as_mut_ptr(), raw.len() as c_long) };
            if rc != ASI_SUCCESS {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ASIGetDataAfterExp failed: {} ({rc})",
                    "ASIGetDataAfterExp fehlgeschlagen: {} ({rc})",
                    asi_err_name(rc),
                    rc = rc,
                )));
            }
        }
        let readout_ms = t_read.elapsed().as_secs_f32() * 1000.0;

        let pixels = decode_zwo_raw_buffer(&raw, self.use_raw16);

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

pub fn decode_zwo_raw_buffer(raw: &[u8], raw16: bool) -> Vec<u16> {
    if raw16 {
        raw.chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect()
    } else {
        raw.iter().map(|&b| b as u16).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zwo_raw16_and_raw8_decode_cleanly() {
        let b16 = [0x10u8, 0x04, 0xFF, 0xFF, 0x00, 0x00];
        assert_eq!(decode_zwo_raw_buffer(&b16, true), vec![0x0410, 65535, 0]);
        let b8 = [10u8, 128, 255];
        assert_eq!(decode_zwo_raw_buffer(&b8, false), vec![10, 128, 255]);
        // Struct-Größe sanity check (muss mit ASICamera2.h kompatibel bleiben)
        assert!(std::mem::size_of::<AsiCameraInfo>() >= 200);
        assert!(std::mem::size_of::<AsiControlCaps>() >= 240);
    }

    #[test]
    fn zwo_sdk_dynamic_enumeration_does_not_crash() {
        // Lädt echte 64-Bit ASICamera2.dll falls vorhanden (z.B. aus N.I.N.A./ASIStudio)
        // und darf auch ohne angeschlossene Kamera nie crashen!
        let status = sdk_status_label();
        let _ = enumerate_zwo_cameras();
        assert!(!status.is_empty());
    }
}
