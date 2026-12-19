use crate::hardware::{CameraBackend, CameraFrame, CameraInfo, DiscoveredNativeCamera};
use anyhow::{Context, Result, anyhow};
use libloading::Library;
use std::ffi::{c_int, c_short, c_uint, c_ushort, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

// ==============================================================================
// OFFIZIELLE TOUPTEK / OMEGON / ALTAIR / OGMA / RISINGCAM SDK (toupcam.h)
// ==============================================================================

const TOUPCAM_MAX: usize = 128;
const TOUPCAM_FLAG_MONO: u64 = 0x0000_0010;
const TOUPCAM_FLAG_ST4: u64 = 0x0000_0200;

const TOUPCAM_EVENT_IMAGE: c_uint = 0x0004;

const TOUPCAM_OPTION_RAW: c_uint = 0x04;
const TOUPCAM_OPTION_BITDEPTH: c_uint = 0x06;
const TOUPCAM_OPTION_TRIGGER: c_uint = 0x0b;
const TOUPCAM_OPTION_BINNING: c_uint = 0x17;

type HToupcam = *mut c_void;
type HResult = i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct ToupcamResolution {
    width: c_uint,
    height: c_uint,
}

#[cfg(windows)]
type ToupChar = u16;
#[cfg(not(windows))]
type ToupChar = std::ffi::c_char;

#[repr(C)]
#[derive(Clone, Copy)]
struct ToupcamModelV2 {
    name: *const ToupChar,
    flag: u64,
    maxspeed: c_uint,
    preview: c_uint,
    still: c_uint,
    maxfanspeed: c_uint,
    ioctrol: c_uint,
    xpixsz: f32,
    ypixsz: f32,
    res: [ToupcamResolution; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ToupcamDeviceV2 {
    displayname: [ToupChar; 64],
    id: [ToupChar; 64],
    model: *const ToupcamModelV2,
}

impl Default for ToupcamDeviceV2 {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ToupcamFrameInfoV2 {
    width: c_uint,
    height: c_uint,
    flag: c_uint,
    seq: c_uint,
    timestamp: u64,
}

#[cfg(windows)]
fn toup_str_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

#[cfg(not(windows))]
fn toup_str_to_string(buf: &[std::ffi::c_char]) -> String {
    unsafe {
        std::ffi::CStr::from_ptr(buf.as_ptr())
            .to_string_lossy()
            .trim()
            .to_string()
    }
}

type FnEventCallback = unsafe extern "system" fn(c_uint, *mut c_void);

type FnEnumV2 = unsafe extern "system" fn(*mut ToupcamDeviceV2) -> c_uint;
type FnOpen = unsafe extern "system" fn(*const ToupChar) -> HToupcam;
type FnClose = unsafe extern "system" fn(HToupcam);
type FnStartPullCb = unsafe extern "system" fn(HToupcam, FnEventCallback, *mut c_void) -> HResult;
type FnStop = unsafe extern "system" fn(HToupcam) -> HResult;
type FnPullImageV2 =
    unsafe extern "system" fn(HToupcam, *mut c_void, c_int, *mut ToupcamFrameInfoV2) -> HResult;
type FnTrigger = unsafe extern "system" fn(HToupcam, c_ushort) -> HResult;
type FnGetSize = unsafe extern "system" fn(HToupcam, *mut c_int, *mut c_int) -> HResult;
type FnPutAutoExpo = unsafe extern "system" fn(HToupcam, c_int) -> HResult;
type FnPutExpoTime = unsafe extern "system" fn(HToupcam, c_uint) -> HResult;
type FnGetExpoAGain = unsafe extern "system" fn(HToupcam, *mut c_ushort) -> HResult;
type FnPutExpoAGain = unsafe extern "system" fn(HToupcam, c_ushort) -> HResult;
type FnGetExpoAGainRange =
    unsafe extern "system" fn(HToupcam, *mut c_ushort, *mut c_ushort, *mut c_ushort) -> HResult;
type FnGetMaxBitDepth = unsafe extern "system" fn(HToupcam) -> HResult;
type FnGetTemperature = unsafe extern "system" fn(HToupcam, *mut c_short) -> HResult;
type FnPutOption = unsafe extern "system" fn(HToupcam, c_uint, c_int) -> HResult;
type FnSt4Guide = unsafe extern "system" fn(HToupcam, c_uint, c_uint) -> HResult;

struct ToupSdk {
    _lib: Library,
    loaded_from: String,
    enum_v2: FnEnumV2,
    open: FnOpen,
    close: FnClose,
    start_pull_cb: FnStartPullCb,
    stop: FnStop,
    pull_v2: FnPullImageV2,
    trigger: FnTrigger,
    get_size: FnGetSize,
    put_auto_expo: FnPutAutoExpo,
    put_expo_time: FnPutExpoTime,
    get_gain: FnGetExpoAGain,
    put_gain: FnPutExpoAGain,
    get_gain_range: FnGetExpoAGainRange,
    get_max_bit_depth: Option<FnGetMaxBitDepth>,
    get_temp: Option<FnGetTemperature>,
    put_option: FnPutOption,
    st4_guide: Option<FnSt4Guide>,
    io_lock: Mutex<()>,
}

unsafe impl Send for ToupSdk {}
unsafe impl Sync for ToupSdk {}

static GLOBAL_TOUP_SDK: OnceLock<Result<Arc<ToupSdk>, String>> = OnceLock::new();

fn candidate_library_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));

    #[cfg(windows)]
    {
        for dll in [
            "toupcam.dll",
            "omegonprocam.dll",
            "altaircam.dll",
            "ogmacam.dll",
        ] {
            if let Some(ref d) = exe_dir {
                paths.push(d.join(dll));
                paths.push(d.join("drivers").join(dll));
            }
            paths.push(PathBuf::from(dll));
            paths.push(PathBuf::from(format!("drivers\\{dll}")));
        }
        for p in [
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\Touptek\toupcam.dll",
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\Omegon\omegonprocam.dll",
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\Altair\altaircam.dll",
            r"C:\Program Files\N.I.N.A. - Nighttime Imaging 'N' Astronomy\External\x64\Ogma\ogmacam.dll",
            r"C:\Program Files\PHDGuiding2\toupcam.dll",
            r"C:\Program Files\SharpCap 4.1 (64 bit)\toupcam.dll",
            r"C:\Program Files\SharpCap 4.0 (64 bit)\toupcam.dll",
        ] {
            paths.push(PathBuf::from(p));
        }
    }

    #[cfg(target_os = "linux")]
    {
        for so in [
            "libtoupcam.so",
            "libomegonprocam.so",
            "libaltaircam.so",
            "libogmacam.so",
        ] {
            if let Some(ref d) = exe_dir {
                paths.push(d.join(so));
            }
            paths.push(PathBuf::from(so));
            paths.push(PathBuf::from(format!("/usr/lib/{so}")));
            paths.push(PathBuf::from(format!("/usr/local/lib/{so}")));
            paths.push(PathBuf::from(format!("/usr/lib/x86_64-linux-gnu/{so}")));
            paths.push(PathBuf::from(format!("/usr/lib/aarch64-linux-gnu/{so}")));
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(ref d) = exe_dir {
            paths.push(d.join("libtoupcam.dylib"));
        }
        paths.push(PathBuf::from("libtoupcam.dylib"));
        paths.push(PathBuf::from("/usr/local/lib/libtoupcam.dylib"));
    }

    paths
}

fn load_sdk_from(path: &Path) -> Result<ToupSdk> {
    unsafe {
        let lib = Library::new(path).with_context(|| {
            crate::ui::i18n::l10n!(
                "Could not load ToupTek SDK '{}'",
                "Konnte ToupTek SDK '{}' nicht laden",
                path.display()
            )
        })?;

        // Unterstützt sowohl Toupcam_* als auch Omegonprocam_* / Altaircam_* / Ogmacam_* Präfixe
        let prefix = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.trim_start_matches("lib").to_ascii_lowercase())
            .unwrap_or_else(|| "toupcam".into());
        let cap_prefix = match prefix.as_str() {
            "omegonprocam" => "Omegonprocam",
            "altaircam" => "Altaircam",
            "ogmacam" => "Ogmacam",
            _ => "Toupcam",
        };

        macro_rules! sym {
            ($suffix:literal, $ty:ty) => {{
                let full = format!("{cap_prefix}_{}\0", $suffix);
                let s: libloading::Symbol<'_, $ty> = lib
                    .get(full.as_bytes())
                    .or_else(|_| lib.get(format!("Toupcam_{}\0", $suffix).as_bytes()))
                    .with_context(|| {
                        crate::ui::i18n::l10n!(
                            "Symbol {cap_prefix}_{} missing in {}",
                            "Symbol {cap_prefix}_{} fehlt in {}",
                            $suffix,
                            path.display(),
                            cap_prefix = cap_prefix,
                        )
                    })?;
                *s
            }};
        }

        let opt_sym = |suffix: &str| -> Option<Vec<u8>> {
            Some(format!("{cap_prefix}_{suffix}\0").into_bytes())
        };
        let get_max_bit_depth = opt_sym("get_MaxBitDepth")
            .and_then(|b| lib.get::<FnGetMaxBitDepth>(&b).ok().map(|s| *s));
        let get_temp = opt_sym("get_Temperature")
            .and_then(|b| lib.get::<FnGetTemperature>(&b).ok().map(|s| *s));
        let st4_guide =
            opt_sym("ST4PlusGuide").and_then(|b| lib.get::<FnSt4Guide>(&b).ok().map(|s| *s));

        Ok(ToupSdk {
            enum_v2: sym!("EnumV2", FnEnumV2),
            open: sym!("Open", FnOpen),
            close: sym!("Close", FnClose),
            start_pull_cb: sym!("StartPullModeWithCallback", FnStartPullCb),
            stop: sym!("Stop", FnStop),
            pull_v2: sym!("PullImageV2", FnPullImageV2),
            trigger: sym!("Trigger", FnTrigger),
            get_size: sym!("get_Size", FnGetSize),
            put_auto_expo: sym!("put_AutoExpoEnable", FnPutAutoExpo),
            put_expo_time: sym!("put_ExpoTime", FnPutExpoTime),
            get_gain: sym!("get_ExpoAGain", FnGetExpoAGain),
            put_gain: sym!("put_ExpoAGain", FnPutExpoAGain),
            get_gain_range: sym!("get_ExpoAGainRange", FnGetExpoAGainRange),
            get_max_bit_depth,
            get_temp,
            put_option: sym!("put_Option", FnPutOption),
            st4_guide,
            loaded_from: path.display().to_string(),
            _lib: lib,
            io_lock: Mutex::new(()),
        })
    }
}

fn get_sdk() -> Result<Arc<ToupSdk>> {
    let cached = GLOBAL_TOUP_SDK.get_or_init(|| {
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
            "toupcam.dll / libtoupcam.so not found ({last_err})",
            "toupcam.dll / libtoupcam.so nicht gefunden ({last_err})",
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
        Ok(sdk) => format!("ToupTek SDK ({})", sdk.loaded_from),
        Err(_) => "toupcam.dll / libtoupcam.so not found".into(),
    }
}

pub fn enumerate_touptek_cameras() -> Result<Vec<DiscoveredNativeCamera>> {
    let sdk = get_sdk()?;
    let _g = sdk.io_lock.lock().ok();
    let mut arr = [ToupcamDeviceV2::default(); TOUPCAM_MAX];
    let cnt = unsafe { (sdk.enum_v2)(arr.as_mut_ptr()) } as usize;
    let mut out = Vec::with_capacity(cnt.min(TOUPCAM_MAX));
    for (idx, dev) in arr.iter().take(cnt.min(TOUPCAM_MAX)).enumerate() {
        let (w, h, px, st4) = if !dev.model.is_null() {
            let m = unsafe { &*dev.model };
            (
                m.res[0].width as usize,
                m.res[0].height as usize,
                m.xpixsz as f64,
                (m.flag & TOUPCAM_FLAG_ST4) != 0,
            )
        } else {
            (0, 0, 2.9, true)
        };
        out.push(DiscoveredNativeCamera {
            index: idx as u32,
            name: toup_str_to_string(&dev.displayname),
            width: w,
            height: h,
            pixel_size_um: px,
            has_st4: st4,
            supported_bins: vec![1, 2, 3, 4],
        });
    }
    Ok(out)
}

struct FrameSignal {
    ready: Mutex<u64>,
    cvar: Condvar,
}

unsafe extern "system" fn toup_event_callback(event: c_uint, ctx: *mut c_void) {
    if event == TOUPCAM_EVENT_IMAGE && !ctx.is_null() {
        let sig = unsafe { &*(ctx as *const FrameSignal) };
        if let Ok(mut seq) = sig.ready.lock() {
            *seq = seq.wrapping_add(1);
            sig.cvar.notify_all();
        }
    }
}

pub struct ToupTekCamera {
    camera_index: u32,
    desired_bin: u16,
    desired_gain: Option<i32>,
    sdk: Option<Arc<ToupSdk>>,
    handle: Option<HToupcam>,
    signal: Option<Box<FrameSignal>>,
    base_width: usize,
    base_height: usize,
    base_pixel_um: f64,
    use_16bit: bool,
    info: Option<CameraInfo>,
}

unsafe impl Send for ToupTekCamera {}

impl ToupTekCamera {
    pub fn new(camera_index: u32, binning: u16, gain: Option<i32>) -> Self {
        Self {
            camera_index,
            desired_bin: binning.clamp(1, 4),
            desired_gain: gain,
            sdk: None,
            handle: None,
            signal: None,
            base_width: 0,
            base_height: 0,
            base_pixel_um: 2.9,
            use_16bit: true,
            info: None,
        }
    }

    fn apply_binning(&mut self, bin: u16) -> Result<(usize, usize, u16)> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek SDK not loaded",
                "ToupTek SDK nicht geladen"
            ))
        })?;
        let h = self.handle.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek camera not open",
                "ToupTek Kamera nicht geöffnet"
            ))
        })?;
        let eff_bin = bin.clamp(1, 4);
        // 0x01 = kein Binning, 0x80 | n = Average n×n Binning (erhält Bittiefe & Linearität)
        let opt_val: c_int = if eff_bin <= 1 {
            0x01
        } else {
            (0x80 | eff_bin as c_int) as c_int
        };
        let _g = sdk.io_lock.lock().ok();
        let _ = unsafe { (sdk.put_option)(h, TOUPCAM_OPTION_BINNING, opt_val) };
        let eff_w = ((self.base_width / eff_bin as usize) & !1).max(8);
        let eff_h = ((self.base_height / eff_bin as usize) & !1).max(8);
        Ok((eff_w, eff_h, eff_bin))
    }
}

impl CameraBackend for ToupTekCamera {
    fn connect(&mut self) -> Result<CameraInfo> {
        let sdk = get_sdk()?;
        let (h, name, base_w, base_h, px_um, has_st4, is_mono) = {
            let _g = sdk.io_lock.lock().ok();
            let mut arr = [ToupcamDeviceV2::default(); TOUPCAM_MAX];
            let cnt = unsafe { (sdk.enum_v2)(arr.as_mut_ptr()) } as usize;
            if cnt == 0 {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "No ToupTek / Omegon / Altair / Ogma camera found on USB.",
                    "Keine ToupTek / Omegon / Altair / Ogma Kamera per USB gefunden."
                )));
            }
            let idx = (self.camera_index as usize).min(cnt - 1);
            let dev = arr[idx];
            let handle = unsafe { (sdk.open)(dev.id.as_ptr()) };
            if handle.is_null() {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "Toupcam_Open('{}') failed",
                    "Toupcam_Open('{}') fehlgeschlagen",
                    toup_str_to_string(&dev.displayname)
                )));
            }
            let (mut w, mut hh) = (0i32, 0i32);
            let _ = unsafe { (sdk.get_size)(handle, &mut w, &mut hh) };
            let (px, st4, mono) = if !dev.model.is_null() {
                let m = unsafe { &*dev.model };
                (
                    if m.xpixsz > 0.1 { m.xpixsz as f64 } else { 2.9 },
                    (m.flag & TOUPCAM_FLAG_ST4) != 0,
                    (m.flag & TOUPCAM_FLAG_MONO) != 0,
                )
            } else {
                (2.9, true, true)
            };
            (
                handle,
                toup_str_to_string(&dev.displayname),
                w.max(8) as usize,
                hh.max(8) as usize,
                px,
                st4,
                mono,
            )
        };

        self.sdk = Some(Arc::clone(&sdk));
        self.handle = Some(h);
        self.base_width = base_w;
        self.base_height = base_h;
        self.base_pixel_um = px_um;

        let (gain_min, gain_max, gain_cur, max_bits) = {
            let _g = sdk.io_lock.lock().ok();
            let _ = unsafe { (sdk.put_auto_expo)(h, 0) };
            let _ = unsafe { (sdk.put_option)(h, TOUPCAM_OPTION_RAW, 1) };
            let max_b = sdk.get_max_bit_depth.map(|f| unsafe { f(h) }).unwrap_or(12);
            self.use_16bit = max_b > 8;
            let _ = unsafe {
                (sdk.put_option)(
                    h,
                    TOUPCAM_OPTION_BITDEPTH,
                    if self.use_16bit { 1 } else { 0 },
                )
            };
            // Software-Trigger-Modus (1) für saubere Einzelbelichtungen
            let _ = unsafe { (sdk.put_option)(h, TOUPCAM_OPTION_TRIGGER, 1) };

            let (mut mn, mut mx, mut def) = (100u16, 1000u16, 100u16);
            let (g_min, g_max) =
                if unsafe { (sdk.get_gain_range)(h, &mut mn, &mut mx, &mut def) } >= 0 {
                    (Some(mn as i32), Some(mx as i32))
                } else {
                    (None, None)
                };
            if let Some(g) = self.desired_gain {
                let clamped = match (g_min, g_max) {
                    (Some(lo), Some(hi)) => g.clamp(lo, hi),
                    _ => g.max(0),
                };
                let _ = unsafe { (sdk.put_gain)(h, clamped as c_ushort) };
            }
            let mut cur = 0u16;
            let g_cur = if unsafe { (sdk.get_gain)(h, &mut cur) } >= 0 {
                Some(cur as i32)
            } else {
                None
            };
            (g_min, g_max, g_cur, max_b)
        };

        let (eff_w, eff_h, eff_bin) = self.apply_binning(self.desired_bin)?;

        // Pull-Mode Callback mit stabilem Heap-Pointer starten
        let sig = Box::new(FrameSignal {
            ready: Mutex::new(0),
            cvar: Condvar::new(),
        });
        let sig_ptr = (&*sig as *const FrameSignal) as *mut c_void;
        {
            let _g = sdk.io_lock.lock().ok();
            let hr = unsafe { (sdk.start_pull_cb)(h, toup_event_callback, sig_ptr) };
            if hr < 0 {
                let _ = unsafe { (sdk.close)(h) };
                self.handle = None;
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "Toupcam_StartPullModeWithCallback failed (hr=0x{:08x})",
                    "Toupcam_StartPullModeWithCallback fehlgeschlagen (hr=0x{:08x})",
                    hr as u32
                )));
            }
        }
        self.signal = Some(sig);

        let temp_c = self.read_temperature();
        let max_adu = if self.use_16bit {
            ((1u32 << (max_bits.clamp(8, 16) as u32)) - 1).min(65535)
        } else {
            255
        };

        let info = CameraInfo {
            name,
            driver_label: format!(
                "ToupTek Native (RAW{}, {})",
                if self.use_16bit { 16 } else { 8 },
                if is_mono { "Mono" } else { "OSC" }
            ),
            width: eff_w,
            height: eff_h,
            pixel_size_um: self.base_pixel_um * eff_bin as f64,
            max_adu,
            bin_x: eff_bin,
            bin_y: eff_bin,
            supported_bins: vec![1, 2, 3, 4],
            gain: gain_cur,
            gain_min,
            gain_max,
            sensor_temp_c: temp_c,
            can_pulse_guide: has_st4 && sdk.st4_guide.is_some(),
            is_color: !is_mono,
            adc_bits: u8::try_from(max_bits).ok().filter(|b| (8..=16).contains(b)),
            e_per_adu: None,
            e_per_adu_note: "",
        };
        self.info = Some(info.clone());
        Ok(info)
    }

    fn disconnect(&mut self) {
        if let (Some(sdk), Some(h)) = (self.sdk.as_ref(), self.handle.take()) {
            let _g = sdk.io_lock.lock().ok();
            let _ = unsafe { (sdk.stop)(h) };
            unsafe { (sdk.close)(h) };
        }
        self.signal = None;
        self.info = None;
    }

    fn abort_exposure(&mut self) {
        if let (Some(sdk), Some(h)) = (self.sdk.as_ref(), self.handle) {
            let _g = sdk.io_lock.lock().ok();
            let _ = unsafe { (sdk.trigger)(h, 0) };
        }
    }

    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()> {
        if duration_ms == 0 || direction > 3 {
            return Ok(());
        }
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek not connected",
                "ToupTek nicht verbunden"
            ))
        })?;
        let h = self.handle.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek not open",
                "ToupTek nicht geöffnet"
            ))
        })?;
        let guide_fn = sdk.st4_guide.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek SDK does not support ST4PlusGuide",
                "ToupTek SDK unterstützt ST4PlusGuide nicht"
            ))
        })?;
        // ToupCam ST4: 0=North, 1=South, 2=East, 3=West (exakt wie Argus!)
        let dur = duration_ms.min(5000) as c_uint;
        let _g = sdk.io_lock.lock().ok();
        let hr = unsafe { guide_fn(h, direction as c_uint, dur) };
        if hr < 0 {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "Toupcam_ST4PlusGuide(dir={direction}, {dur}ms) failed (hr=0x{:08x})",
                "Toupcam_ST4PlusGuide(dir={direction}, {dur}ms) fehlgeschlagen (hr=0x{:08x})",
                hr as u32,
                direction = direction,
                dur = dur,
            )));
        }
        Ok(())
    }

    fn set_binning(&mut self, bin: u16) -> Result<CameraInfo> {
        self.desired_bin = bin.clamp(1, 4);
        let (eff_w, eff_h, eff_bin) = self.apply_binning(self.desired_bin)?;
        if let Some(info) = self.info.as_mut() {
            info.width = eff_w;
            info.height = eff_h;
            info.bin_x = eff_bin;
            info.bin_y = eff_bin;
            info.pixel_size_um = self.base_pixel_um * eff_bin as f64;
            return Ok(info.clone());
        }
        Err(anyhow!(crate::ui::i18n::l10n!(
            "ToupTek not connected",
            "ToupTek nicht verbunden"
        )))
    }

    fn set_gain(&mut self, gain: i32) -> Result<Option<i32>> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek not connected",
                "ToupTek nicht verbunden"
            ))
        })?;
        let h = self.handle.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek not open",
                "ToupTek nicht geöffnet"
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
        let hr = unsafe { (sdk.put_gain)(h, clamped as c_ushort) };
        if hr < 0 {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "Toupcam_put_ExpoAGain({clamped}) failed (hr=0x{:08x})",
                "Toupcam_put_ExpoAGain({clamped}) fehlgeschlagen (hr=0x{:08x})",
                hr as u32,
                clamped = clamped,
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
        let f = sdk.get_temp?;
        let _g = sdk.io_lock.lock().ok();
        let mut raw_t: c_short = 0;
        if unsafe { f(h, &mut raw_t) } >= 0 {
            let t = raw_t as f64 / 10.0;
            if let Some(info) = self.info.as_mut() {
                info.sensor_temp_c = Some(t);
            }
            Some(t)
        } else {
            None
        }
    }

    fn capture_frame(&mut self, frame_id: u64, exposure_s: f64) -> Result<CameraFrame> {
        let sdk = self.sdk.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek not connected",
                "ToupTek nicht verbunden"
            ))
        })?;
        let h = self.handle.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek not open",
                "ToupTek nicht geöffnet"
            ))
        })?;
        let sig = self.signal.as_ref().ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek event signal not initialized",
                "ToupTek Event-Signal nicht initialisiert"
            ))
        })?;
        let (width, height, max_adu) = self
            .info
            .as_ref()
            .map(|i| (i.width, i.height, i.max_adu))
            .ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "ToupTek camera info missing",
                "ToupTek Kamera-Info fehlt"
            ))
        })?;

        let exp_us = (exposure_s * 1_000_000.0)
            .round()
            .clamp(100.0, 60_000_000.0) as c_uint;
        let prev_seq = *sig.ready.lock().unwrap();
        {
            let _g = sdk.io_lock.lock().ok();
            let hr_e = unsafe { (sdk.put_expo_time)(h, exp_us) };
            if hr_e < 0 {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "Toupcam_put_ExpoTime failed (hr=0x{:08x})",
                    "Toupcam_put_ExpoTime fehlgeschlagen (hr=0x{:08x})",
                    hr_e as u32
                )));
            }
            let hr_t = unsafe { (sdk.trigger)(h, 1) };
            if hr_t < 0 {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "Toupcam_Trigger(1) failed (hr=0x{:08x})",
                    "Toupcam_Trigger(1) fehlgeschlagen (hr=0x{:08x})",
                    hr_t as u32
                )));
            }
        }

        let timeout = Duration::from_secs_f64(exposure_s + 10.0);
        let deadline = Instant::now() + timeout;
        {
            let mut seq = sig.ready.lock().unwrap();
            while *seq == prev_seq {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(anyhow!(crate::ui::i18n::l10n!(
                        "ToupTek timeout waiting for image callback",
                        "ToupTek Timeout beim Warten auf Bild-Callback"
                    )));
                };
                let (guard, res) = sig.cvar.wait_timeout(seq, rem).unwrap();
                seq = guard;
                if res.timed_out() && *seq == prev_seq {
                    return Err(anyhow!(crate::ui::i18n::l10n!(
                        "ToupTek timeout waiting for image callback",
                        "ToupTek Timeout beim Warten auf Bild-Callback"
                    )));
                }
            }
        }

        let t_read = Instant::now();
        let bytes_per_px = if self.use_16bit { 2 } else { 1 };
        let mut raw = vec![
            0u8;
            (width * height * bytes_per_px)
                .max(self.base_width * self.base_height * bytes_per_px)
        ];
        let mut fi = ToupcamFrameInfoV2::default();
        {
            let _g = sdk.io_lock.lock().ok();
            let bits = if self.use_16bit { 16 } else { 8 };
            let hr = unsafe { (sdk.pull_v2)(h, raw.as_mut_ptr() as *mut c_void, bits, &mut fi) };
            if hr < 0 {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "Toupcam_PullImageV2 failed (hr=0x{:08x})",
                    "Toupcam_PullImageV2 fehlgeschlagen (hr=0x{:08x})",
                    hr as u32
                )));
            }
        }
        let readout_ms = t_read.elapsed().as_secs_f32() * 1000.0;
        let out_w = (fi.width as usize).max(1);
        let out_h = (fi.height as usize).max(1);
        let used_bytes = (out_w * out_h * bytes_per_px).min(raw.len());
        let pixels =
            crate::hardware::zwo_asi::decode_zwo_raw_buffer(&raw[..used_bytes], self.use_16bit);

        Ok(CameraFrame {
            frame_id,
            width: out_w,
            height: out_h,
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
    fn touptek_sdk_enumeration_does_not_crash() {
        let lbl = sdk_status_label();
        let _ = enumerate_touptek_cameras();
        assert!(!lbl.is_empty());
    }
}
