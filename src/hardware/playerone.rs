use crate::hardware::{CameraBackend, CameraFrame, CameraInfo, DiscoveredNativeCamera};
use anyhow::{Context, Result, anyhow};
use libloading::Library;
use std::ffi::{CStr, c_char, c_int, c_long, c_uchar};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

// ==============================================================================
// OFFIZIELLE PLAYER ONE ASTRONOMY SDK C-ABI STRUKTUREN (PlayerOneCamera.h)
// ==============================================================================

const POA_OK: c_int = 0;
const POA_FALSE: c_int = 0;
const POA_TRUE: c_int = 1;

const POA_RAW8: c_int = 0;
const POA_RAW16: c_int = 1;
const POA_END: c_int = -1;

// enum POAConfig aus PlayerOneCamera.h
const POA_EXPOSURE: c_int = 0;
const POA_GAIN: c_int = 1;
const POA_TEMPERATURE: c_int = 3;
const POA_OFFSET: c_int = 7;
const POA_GUIDE_NORTH: c_int = 11;
const POA_GUIDE_SOUTH: c_int = 12;
const POA_GUIDE_EAST: c_int = 13;
const POA_GUIDE_WEST: c_int = 14;
const POA_USB_BANDWIDTH_LIMIT: c_int = 28;

#[repr(C)]
#[derive(Clone, Copy)]
struct PoaCameraProperties {
    camera_model_name: [c_char; 256],
    user_custom_id: [c_char; 16],
    camera_id: c_int,
    max_width: c_int,
    max_height: c_int,
    bit_depth: c_int,
    is_color_camera: c_int,
    is_has_st4_port: c_int,
    is_has_cooler: c_int,
    is_usb3_speed: c_int,
    bayer_pattern: c_int,
    pixel_size: f64,
    sn: [c_char; 64],
    sensor_model_name: [c_char; 32],
    local_path: [c_char; 256],
    bins: [c_int; 8],
    img_formats: [c_int; 8],
    is_support_hard_bin: c_int,
    p_id: c_int,
    reserved: [c_char; 248],
}

impl Default for PoaCameraProperties {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
union PoaConfigValue {
    int_value: c_long,
    float_value: f64,
    bool_value: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PoaConfigAttributes {
    is_support_auto: c_int,
    is_writable: c_int,
    is_readable: c_int,
    config_id: c_int,
    value_type: c_int,
    max_value: PoaConfigValue,
    min_value: PoaConfigValue,
    default_value: PoaConfigValue,
    sz_conf_name: [c_char; 64],
    sz_description: [c_char; 128],
    reserved: [c_char; 64],
}

impl Default for PoaConfigAttributes {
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

fn parse_bins(raw: &[c_int; 8]) -> Vec<u16> {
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

type FnGetCameraCount = unsafe extern "C" fn() -> c_int;
type FnGetCameraProperties = unsafe extern "C" fn(c_int, *mut PoaCameraProperties) -> c_int;
type FnOpenCamera = unsafe extern "C" fn(c_int) -> c_int;
type FnInitCamera = unsafe extern "C" fn(c_int) -> c_int;
type FnCloseCamera = unsafe extern "C" fn(c_int) -> c_int;
type FnGetConfigsCount = unsafe extern "C" fn(c_int, *mut c_int) -> c_int;
type FnGetConfigAttributes = unsafe extern "C" fn(c_int, c_int, *mut PoaConfigAttributes) -> c_int;
type FnSetConfig = unsafe extern "C" fn(c_int, c_int, PoaConfigValue, c_int) -> c_int;
type FnGetConfig = unsafe extern "C" fn(c_int, c_int, *mut PoaConfigValue, *mut c_int) -> c_int;
type FnSetImageStartPos = unsafe extern "C" fn(c_int, c_int, c_int) -> c_int;
type FnSetImageSize = unsafe extern "C" fn(c_int, c_int, c_int) -> c_int;
type FnSetImageBin = unsafe extern "C" fn(c_int, c_int) -> c_int;
type FnSetImageFormat = unsafe extern "C" fn(c_int, c_int) -> c_int;
type FnStartExposure = unsafe extern "C" fn(c_int, c_int) -> c_int;
type FnStopExposure = unsafe extern "C" fn(c_int) -> c_int;
type FnImageReady = unsafe extern "C" fn(c_int, *mut c_int) -> c_int;
type FnGetImageData = unsafe extern "C" fn(c_int, *mut c_uchar, c_long, c_int) -> c_int;

struct PoaSdk {
    _lib: Library,
    loaded_from: String,
    get_count: FnGetCameraCount,
    get_props: FnGetCameraProperties,
    open: FnOpenCamera,
    init: FnInitCamera,
    close: FnCloseCamera,
    get_cfg_count: FnGetConfigsCount,
    get_cfg_attr: FnGetConfigAttributes,
    set_cfg: FnSetConfig,
    get_cfg: FnGetConfig,
    set_start_pos: FnSetImageStartPos,
    set_size: FnSetImageSize,
    set_bin: FnSetImageBin,
    set_format: FnSetImageFormat,
    start_exp: FnStartExposure,
    stop_exp: FnStopExposure,
    image_ready: FnImageReady,
    get_data: FnGetImageData,
    io_lock: Mutex<()>,
}

unsafe impl Send for PoaSdk {}
unsafe impl Sync for PoaSdk {}

static GLOBAL_POA_SDK: OnceLock<Result<Arc<PoaSdk>, String>> = OnceLock::new();

fn candidate_library_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));

    #[cfg(windows)]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("PlayerOneCamera.dll"));
            paths.push(d.join("drivers").join("PlayerOneCamera.dll"));
        }
        paths.push(PathBuf::from("PlayerOneCamera.dll"));
        paths.push(PathBuf::from("drivers\\PlayerOneCamera.dll"));
        for p in [
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\PlayerOne\PlayerOneCamera.dll",
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\PlayerOneCamera.dll",
            r"C:\Program Files\PHDGuiding2\PlayerOneCamera.dll",
            r"C:\Program Files\SharpCap 4.1 (64 bit)\PlayerOneCamera.dll",
            r"C:\Program Files\SharpCap 4.0 (64 bit)\PlayerOneCamera.dll",
            r"C:\Program Files\Common Files\ASCOM\Camera\PlayerOneCamera.dll",
        ] {
            paths.push(PathBuf::from(p));
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("libPlayerOneCamera.so"));
        }
        paths.push(PathBuf::from("libPlayerOneCamera.so"));
        paths.push(PathBuf::from("/usr/lib/libPlayerOneCamera.so"));
        paths.push(PathBuf::from("/usr/local/lib/libPlayerOneCamera.so"));
        paths.push(PathBuf::from(
            "/usr/lib/x86_64-linux-gnu/libPlayerOneCamera.so",
        ));
        paths.push(PathBuf::from(
            "/usr/lib/aarch64-linux-gnu/libPlayerOneCamera.so",
        ));
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("libPlayerOneCamera.dylib"));
        }
        paths.push(PathBuf::from("libPlayerOneCamera.dylib"));
        paths.push(PathBuf::from("/usr/local/lib/libPlayerOneCamera.dylib"));
    }

    paths
}

fn load_sdk_from(path: &Path) -> Result<PoaSdk> {
    unsafe {
        let lib = Library::new(path).with_context(|| {
            crate::ui::i18n::l10n!(
                "Could not load Player One SDK '{}'",
                "Konnte Player One SDK '{}' nicht laden",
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

        Ok(PoaSdk {
            get_count: sym!(b"POAGetCameraCount\0", FnGetCameraCount),
            get_props: sym!(b"POAGetCameraProperties\0", FnGetCameraProperties),
            open: sym!(b"POAOpenCamera\0", FnOpenCamera),
            init: sym!(b"POAInitCamera\0", FnInitCamera),
            close: sym!(b"POACloseCamera\0", FnCloseCamera),
            get_cfg_count: sym!(b"POAGetConfigsCount\0", FnGetConfigsCount),
            get_cfg_attr: sym!(b"POAGetConfigAttributes\0", FnGetConfigAttributes),
            set_cfg: sym!(b"POASetConfig\0", FnSetConfig),
            get_cfg: sym!(b"POAGetConfig\0", FnGetConfig),
            set_start_pos: sym!(b"POASetImageStartPos\0", FnSetImageStartPos),
            set_size: sym!(b"POASetImageSize\0", FnSetImageSize),
            set_bin: sym!(b"POASetImageBin\0", FnSetImageBin),
            set_format: sym!(b"POASetImageFormat\0", FnSetImageFormat),
            start_exp: sym!(b"POAStartExposure\0", FnStartExposure),
            stop_exp: sym!(b"POAStopExposure\0", FnStopExposure),
            image_ready: sym!(b"POAImageReady\0", FnImageReady),
            get_data: sym!(b"POAGetImageData\0", FnGetImageData),
            loaded_from: path.display().to_string(),
            _lib: lib,
            io_lock: Mutex::new(()),
        })
    }
}

fn get_sdk() -> Result<Arc<PoaSdk>> {
    let cached = GLOBAL_POA_SDK.get_or_init(|| {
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
            "PlayerOneCamera.dll / libPlayerOneCamera.so not found ({last_err})",
            "PlayerOneCamera.dll / libPlayerOneCamera.so nicht gefunden ({last_err})",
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
        Ok(sdk) => format!("Player One SDK ({})", sdk.loaded_from),
        Err(_) => "PlayerOneCamera.dll / libPlayerOneCamera.so not found".into(),
    }
}

pub fn enumerate_poa_cameras() -> Result<Vec<DiscoveredNativeCamera>> {
    let sdk = get_sdk()?;
    let _g = sdk.io_lock.lock().ok();
    let count = unsafe { (sdk.get_count)() }.max(0);
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let mut prop = PoaCameraProperties::default();
        if unsafe { (sdk.get_props)(idx, &mut prop) } == POA_OK {
            out.push(DiscoveredNativeCamera {
                index: idx as u32,
                name: c_str(&prop.camera_model_name),
                width: prop.max_width.max(0) as usize,
                height: prop.max_height.max(0) as usize,
                pixel_size_um: prop.pixel_size,
                has_st4: prop.is_has_st4_port != 0,
                supported_bins: parse_bins(&prop.bins),
            });
        }
    }
    Ok(out)
}

pub struct PlayerOneCamera {
    camera_index: u32,
    desired_bin: u16,
    desired_gain: Option<i32>,
    sdk: Option<Arc<PoaSdk>>,
    camera_id: Option<c_int>,
    prop: PoaCameraProperties,
    use_raw16: bool,
    info: Option<CameraInfo>,
}

impl PlayerOneCamera {
    pub fn new(camera_index: u32, binning: u16, gain: Option<i32>) -> Self {
        Self {
            camera_index,
            desired_bin: binning.clamp(1, 4),
            desired_gain: gain,
            sdk: None,
            camera_id: None,
            prop: PoaCameraProperties::default(),
            use_raw16: true,
            info: None,
        }
    }

    fn supports_format(&self, fmt: c_int) -> bool {
        for &f in &self.prop.img_formats {
            if f == POA_END {
                break;
            }
            if f == fmt {
                return true;
            }
        }
        false
    }

    fn apply_roi_and_bin(&mut self, bin: u16) -> Result<(usize, usize, u16)> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "Player One SDK not initialized",
                "Player One SDK nicht initialisiert"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "Player One camera not open",
                "Player One Kamera nicht geöffnet"
            ))
        })?;
        let bins = parse_bins(&self.prop.bins);
        let eff_bin = if bins.contains(&bin) {
            bin
        } else {
            bins.first().copied().unwrap_or(1)
        };
        let eff_w = ((self.prop.max_width.max(8) as usize / eff_bin as usize) & !7).max(8);
        let eff_h = ((self.prop.max_height.max(2) as usize / eff_bin as usize) & !1).max(2);

        let fmt = if self.supports_format(POA_RAW16) {
            self.use_raw16 = true;
            POA_RAW16
        } else {
            self.use_raw16 = false;
            POA_RAW8
        };

        let _g = sdk.io_lock.lock().ok();
        let _ = unsafe { (sdk.set_bin)(cid, eff_bin as c_int) };
        let rc = unsafe { (sdk.set_size)(cid, eff_w as c_int, eff_h as c_int) };
        if rc != POA_OK {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "POASetImageSize({eff_w}x{eff_h}, bin={eff_bin}) failed (rc={rc})",
                "POASetImageSize({eff_w}x{eff_h}, bin={eff_bin}) fehlgeschlagen (rc={rc})",
                eff_w = eff_w,
                eff_h = eff_h,
                eff_bin = eff_bin,
                rc = rc,
            )));
        }
        let _ = unsafe { (sdk.set_start_pos)(cid, 0, 0) };
        let _ = unsafe { (sdk.set_format)(cid, fmt) };
        Ok((eff_w, eff_h, eff_bin))
    }
}

impl CameraBackend for PlayerOneCamera {
    fn connect(&mut self) -> Result<CameraInfo> {
        let sdk = get_sdk()?;
        let prop = {
            let _g = sdk.io_lock.lock().ok();
            let count = unsafe { (sdk.get_count)() };
            if count <= 0 {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "No Player One camera found on USB.",
                    "Keine Player One Kamera per USB gefunden."
                )));
            }
            let idx = (self.camera_index as c_int).min(count - 1);
            let mut p = PoaCameraProperties::default();
            let rc = unsafe { (sdk.get_props)(idx, &mut p) };
            if rc != POA_OK {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "POAGetCameraProperties({idx}) failed (rc={rc})",
                    "POAGetCameraProperties({idx}) fehlgeschlagen (rc={rc})",
                    idx = idx,
                    rc = rc,
                )));
            }
            let rc_open = unsafe { (sdk.open)(p.camera_id) };
            if rc_open != POA_OK {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "POAOpenCamera({}) failed (rc={rc_open})",
                    "POAOpenCamera({}) fehlgeschlagen (rc={rc_open})",
                    p.camera_id,
                    rc_open = rc_open,
                )));
            }
            let rc_init = unsafe { (sdk.init)(p.camera_id) };
            if rc_init != POA_OK {
                let _ = unsafe { (sdk.close)(p.camera_id) };
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "POAInitCamera({}) failed (rc={rc_init})",
                    "POAInitCamera({}) fehlgeschlagen (rc={rc_init})",
                    p.camera_id,
                    rc_init = rc_init,
                )));
            }
            p
        };

        let cid = prop.camera_id;
        self.prop = prop;
        self.camera_id = Some(cid);
        self.sdk = Some(Arc::clone(&sdk));

        let (mut gain_min, mut gain_max) = (None, None);
        {
            let _g = sdk.io_lock.lock().ok();
            let mut n_cfg: c_int = 0;
            if unsafe { (sdk.get_cfg_count)(cid, &mut n_cfg) } == POA_OK {
                for i in 0..n_cfg {
                    let mut attr = PoaConfigAttributes::default();
                    if unsafe { (sdk.get_cfg_attr)(cid, i, &mut attr) } == POA_OK {
                        if attr.config_id == POA_GAIN {
                            unsafe {
                                gain_min = Some(attr.min_value.int_value as i32);
                                gain_max = Some(attr.max_value.int_value as i32);
                            }
                        } else if attr.config_id == POA_OFFSET && attr.is_writable != 0 {
                            let _ = unsafe {
                                (sdk.set_cfg)(cid, POA_OFFSET, attr.default_value, POA_FALSE)
                            };
                        } else if attr.config_id == POA_USB_BANDWIDTH_LIMIT && attr.is_writable != 0
                        {
                            let bw = unsafe {
                                attr.default_value
                                    .int_value
                                    .clamp(attr.min_value.int_value, attr.max_value.int_value)
                            };
                            let _ = unsafe {
                                (sdk.set_cfg)(
                                    cid,
                                    POA_USB_BANDWIDTH_LIMIT,
                                    PoaConfigValue { int_value: bw },
                                    POA_FALSE,
                                )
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
                let _ = unsafe {
                    (sdk.set_cfg)(
                        cid,
                        POA_GAIN,
                        PoaConfigValue {
                            int_value: clamped as c_long,
                        },
                        POA_FALSE,
                    )
                };
            }
        }

        let (eff_w, eff_h, eff_bin) = self.apply_roi_and_bin(self.desired_bin)?;

        let (gain, temp_c) = {
            let _g = sdk.io_lock.lock().ok();
            let mut gv = PoaConfigValue { int_value: 0 };
            let mut is_auto = POA_FALSE;
            let g = if unsafe { (sdk.get_cfg)(cid, POA_GAIN, &mut gv, &mut is_auto) } == POA_OK {
                Some(unsafe { gv.int_value } as i32)
            } else {
                None
            };
            let mut tv = PoaConfigValue { float_value: 0.0 };
            let t = if unsafe { (sdk.get_cfg)(cid, POA_TEMPERATURE, &mut tv, &mut is_auto) }
                == POA_OK
            {
                let v = unsafe { tv.float_value };
                if v.is_finite() { Some(v) } else { None }
            } else {
                None
            };
            (g, t)
        };

        let px_um = if prop.pixel_size > 0.1 {
            prop.pixel_size
        } else {
            2.9
        };
        let info = CameraInfo {
            name: c_str(&prop.camera_model_name),
            driver_label: format!(
                "Player One Native ({}, {})",
                if self.use_raw16 { "RAW16" } else { "RAW8" },
                if prop.is_usb3_speed != 0 {
                    "USB3"
                } else {
                    "USB2"
                }
            ),
            width: eff_w,
            height: eff_h,
            pixel_size_um: px_um * eff_bin as f64,
            max_adu: if self.use_raw16 { 65535 } else { 255 },
            bin_x: eff_bin,
            bin_y: eff_bin,
            supported_bins: parse_bins(&prop.bins),
            gain,
            gain_min,
            gain_max,
            sensor_temp_c: temp_c,
            can_pulse_guide: prop.is_has_st4_port != 0,
            is_color: prop.is_color_camera != 0,
            adc_bits: u8::try_from(prop.bit_depth)
                .ok()
                .filter(|b| (8..=16).contains(b)),
            e_per_adu: None,
            e_per_adu_note: "",
        };
        self.info = Some(info.clone());
        Ok(info)
    }

    fn disconnect(&mut self) {
        self.abort_exposure();
        if let (Some(sdk), Some(cid)) = (self.sdk.as_ref(), self.camera_id.take()) {
            let _g = sdk.io_lock.lock().ok();
            for cfg in [
                POA_GUIDE_NORTH,
                POA_GUIDE_SOUTH,
                POA_GUIDE_EAST,
                POA_GUIDE_WEST,
            ] {
                let _ = unsafe {
                    (sdk.set_cfg)(
                        cid,
                        cfg,
                        PoaConfigValue {
                            bool_value: POA_FALSE,
                        },
                        POA_FALSE,
                    )
                };
            }
            let _ = unsafe { (sdk.close)(cid) };
        }
        self.info = None;
    }

    fn abort_exposure(&mut self) {
        if let (Some(sdk), Some(cid)) = (self.sdk.as_ref(), self.camera_id) {
            let _g = sdk.io_lock.lock().ok();
            let _ = unsafe { (sdk.stop_exp)(cid) };
        }
    }

    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()> {
        if duration_ms == 0 || direction > 3 {
            return Ok(());
        }
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "Player One not connected",
                "Player One nicht verbunden"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "Player One not open",
                "Player One nicht geöffnet"
            ))
        })?;
        let cfg_id = match direction {
            0 => POA_GUIDE_NORTH,
            1 => POA_GUIDE_SOUTH,
            2 => POA_GUIDE_EAST,
            _ => POA_GUIDE_WEST,
        };
        {
            let _g = sdk.io_lock.lock().ok();
            let rc = unsafe {
                (sdk.set_cfg)(
                    cid,
                    cfg_id,
                    PoaConfigValue {
                        bool_value: POA_TRUE,
                    },
                    POA_FALSE,
                )
            };
            if rc != POA_OK {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "Player One ST-4 guide failed (rc={rc})",
                    "Player One ST-4 Guide fehlgeschlagen (rc={rc})",
                    rc = rc,
                )));
            }
        }
        let sdk_bg = Arc::clone(sdk);
        let dur = Duration::from_millis(duration_ms.min(5000) as u64);
        thread::spawn(move || {
            thread::sleep(dur);
            let _g = sdk_bg.io_lock.lock().ok();
            let _ = unsafe {
                (sdk_bg.set_cfg)(
                    cid,
                    cfg_id,
                    PoaConfigValue {
                        bool_value: POA_FALSE,
                    },
                    POA_FALSE,
                )
            };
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
        let (eff_w, eff_h, eff_bin) = self.apply_roi_and_bin(self.desired_bin)?;
        if let Some(info) = self.info.as_mut() {
            info.width = eff_w;
            info.height = eff_h;
            info.bin_x = eff_bin;
            info.bin_y = eff_bin;
            info.pixel_size_um = base_px * eff_bin as f64;
            return Ok(info.clone());
        }
        Err(anyhow!(crate::ui::i18n::l10n!(
            "Player One not connected",
            "Player One nicht verbunden"
        )))
    }

    fn set_gain(&mut self, gain: i32) -> Result<Option<i32>> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "Player One not connected",
                "Player One nicht verbunden"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "Player One not open",
                "Player One nicht geöffnet"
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
        let rc = unsafe {
            (sdk.set_cfg)(
                cid,
                POA_GAIN,
                PoaConfigValue {
                    int_value: clamped as c_long,
                },
                POA_FALSE,
            )
        };
        if rc != POA_OK {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "POASetConfig(GAIN={clamped}) failed (rc={rc})",
                "POASetConfig(GAIN={clamped}) fehlgeschlagen (rc={rc})",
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
        let mut tv = PoaConfigValue { float_value: 0.0 };
        let mut is_auto = POA_FALSE;
        let t = if unsafe { (sdk.get_cfg)(cid, POA_TEMPERATURE, &mut tv, &mut is_auto) } == POA_OK {
            let v = unsafe { tv.float_value };
            if v.is_finite() { Some(v) } else { None }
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
                "Player One not connected",
                "Player One nicht verbunden"
            ))
        })?;
        let cid = self.camera_id.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "Player One not open",
                "Player One nicht geöffnet"
            ))
        })?;
        let (width, height, max_adu) = self
            .info
            .as_ref()
            .map(|i| (i.width, i.height, i.max_adu))
            .ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "Player One camera info missing",
                "Player One Kamera-Info fehlt"
            ))
        })?;

        let exp_us = (exposure_s * 1_000_000.0).round().clamp(10.0, 60_000_000.0) as c_long;
        {
            let _g = sdk.io_lock.lock().ok();
            let rc_exp = unsafe {
                (sdk.set_cfg)(
                    cid,
                    POA_EXPOSURE,
                    PoaConfigValue { int_value: exp_us },
                    POA_FALSE,
                )
            };
            if rc_exp != POA_OK {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "POASetConfig(EXPOSURE) failed (rc={rc_exp})",
                    "POASetConfig(EXPOSURE) fehlgeschlagen (rc={rc_exp})",
                    rc_exp = rc_exp,
                )));
            }
            let rc_start = unsafe { (sdk.start_exp)(cid, POA_TRUE) };
            if rc_start != POA_OK {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "POAStartExposure failed (rc={rc_start})",
                    "POAStartExposure fehlgeschlagen (rc={rc_start})",
                    rc_start = rc_start,
                )));
            }
        }

        let deadline = Instant::now() + Duration::from_secs_f64(exposure_s + 15.0);
        loop {
            let ready = {
                let _g = sdk.io_lock.lock().ok();
                let mut r = POA_FALSE;
                let rc = unsafe { (sdk.image_ready)(cid, &mut r) };
                if rc != POA_OK {
                    return Err(anyhow!(crate::ui::i18n::l10n!(
                        "POAImageReady failed (rc={rc})",
                        "POAImageReady fehlgeschlagen (rc={rc})",
                        rc = rc,
                    )));
                }
                r != POA_FALSE
            };
            if ready {
                break;
            }
            if Instant::now() > deadline {
                self.abort_exposure();
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "Player One timeout waiting for end of exposure",
                    "Player One Timeout beim Warten auf Belichtungsende"
                )));
            }
            thread::sleep(Duration::from_millis(8));
        }

        let t_read = Instant::now();
        let bytes_per_px = if self.use_raw16 { 2 } else { 1 };
        let mut raw = vec![0u8; width * height * bytes_per_px];
        {
            let _g = sdk.io_lock.lock().ok();
            let rc = unsafe { (sdk.get_data)(cid, raw.as_mut_ptr(), raw.len() as c_long, 2000) };
            if rc != POA_OK {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "POAGetImageData failed (rc={rc})",
                    "POAGetImageData fehlgeschlagen (rc={rc})",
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
    fn poa_sdk_enumeration_does_not_crash() {
        let lbl = sdk_status_label();
        let _ = enumerate_poa_cameras();
        assert!(!lbl.is_empty());
    }
}
