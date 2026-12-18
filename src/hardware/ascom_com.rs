use crate::hardware::{
    CameraBackend, CameraFrame, CameraInfo, DiscoveredComDriver, MountBackend,
    telescope::MountState,
};
use anyhow::{Result, anyhow};

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::collections::HashSet;
    use std::ffi::c_void;
    use std::thread;
    use std::time::{Duration, Instant};
    use windows::Win32::System::Com::{
        CLSCTX_ALL, CLSIDFromProgID, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET,
        DISPATCH_PROPERTYPUT, DISPPARAMS, EXCEPINFO, IDispatch, SAFEARRAY,
    };
    use windows::Win32::System::Ole::{
        DISPID_PROPERTYPUT, SafeArrayAccessData, SafeArrayGetDim, SafeArrayGetLBound,
        SafeArrayGetUBound, SafeArrayGetVartype, SafeArrayUnaccessData,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, RegCloseKey,
        RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::Win32::System::Variant::{
        VT_ARRAY, VT_BOOL, VT_I2, VT_I4, VT_R4, VT_R8, VT_UI1, VT_UI2, VT_UI4, VT_VARIANT,
    };
    use windows::core::{BSTR, GUID, PCWSTR, PWSTR, VARIANT};

    const LOCALE_USER_DEFAULT: u32 = 0x0409;

    /// RAII-Guard für STA-COM-Initialisierung auf Worker-Threads (zwingend für EQMOD, ZWO ASCOM, etc.).
    pub struct ComStaGuard {
        active: bool,
    }

    impl ComStaGuard {
        pub fn init() -> Self {
            unsafe {
                let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                Self { active: hr.is_ok() }
            }
        }
    }

    impl Drop for ComStaGuard {
        fn drop(&mut self) {
            if self.active {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn extract_excep(ex: &EXCEPINFO) -> String {
        let src = ex.bstrSource.to_string();
        let desc = ex.bstrDescription.to_string();
        if !desc.is_empty() && !src.is_empty() {
            format!("{src}: {desc}")
        } else if !desc.is_empty() {
            desc
        } else if !src.is_empty() {
            src
        } else {
            format!("COM Exception scode=0x{:08X}", ex.scode as u32)
        }
    }

    /// Minimalistischer, sicherer `IDispatch` Late-Binding Wrapper für beliebige ASCOM 6/7 COM-Treiber.
    struct ComObject {
        disp: IDispatch,
        prog_id: String,
    }

    impl ComObject {
        fn create(prog_id: &str) -> Result<Self> {
            let trimmed = prog_id.trim();
            if trimmed.is_empty() {
                return Err(anyhow!("Leere ASCOM ProgID"));
            }
            let wide = to_wide_null(trimmed);
            unsafe {
                let clsid = CLSIDFromProgID(PCWSTR(wide.as_ptr())).map_err(|e| {
                    anyhow!(crate::ui::i18n::l10n!(
                        "ASCOM driver '{trimmed}' is not registered (CLSIDFromProgID): {e}",
                        "ASCOM-Treiber '{trimmed}' nicht registriert (CLSIDFromProgID): {e}"
                    ))
                })?;
                let disp: IDispatch = CoCreateInstance(&clsid, None, CLSCTX_ALL).map_err(|e| {
                    anyhow!(crate::ui::i18n::l10n!(
                        "ASCOM driver '{trimmed}' could not be started: {e}",
                        "ASCOM-Treiber '{trimmed}' konnte nicht gestartet werden: {e}"
                    ))
                })?;
                Ok(Self {
                    disp,
                    prog_id: trimmed.to_string(),
                })
            }
        }

        fn dispid(&self, name: &str) -> Result<i32> {
            let wide = to_wide_null(name);
            let ptr = PCWSTR(wide.as_ptr());
            let mut id = 0i32;
            unsafe {
                self.disp
                    .GetIDsOfNames(&GUID::zeroed(), &ptr, 1, LOCALE_USER_DEFAULT, &mut id)
                    .map_err(|e| {
                        anyhow!(crate::ui::i18n::l10n!(
                            "ASCOM '{}' does not know property/method '{name}': {e}",
                            "ASCOM '{}' kennt Eigenschaft/Methode '{name}' nicht: {e}",
                            self.prog_id
                        ))
                    })?;
            }
            Ok(id)
        }

        fn invoke_raw(
            &self,
            name: &str,
            flags: DISPATCH_FLAGS,
            args_in_order: &[VARIANT],
        ) -> Result<VARIANT> {
            let id = self.dispid(name)?;
            // IDispatch erwartet Argumente in UMGEKEHRTER Reihenfolge!
            let mut rev_args: Vec<VARIANT> = args_in_order.iter().rev().cloned().collect();
            let mut named_put = DISPID_PROPERTYPUT;
            let is_put = (flags.0 & DISPATCH_PROPERTYPUT.0) != 0;

            let params = DISPPARAMS {
                rgvarg: if rev_args.is_empty() {
                    std::ptr::null_mut()
                } else {
                    rev_args.as_mut_ptr()
                },
                rgdispidNamedArgs: if is_put {
                    &mut named_put
                } else {
                    std::ptr::null_mut()
                },
                cArgs: rev_args.len() as u32,
                cNamedArgs: if is_put { 1 } else { 0 },
            };

            let mut result = VARIANT::default();
            let mut excep = EXCEPINFO::default();
            unsafe {
                let res = self.disp.Invoke(
                    id,
                    &GUID::zeroed(),
                    LOCALE_USER_DEFAULT,
                    flags,
                    &params,
                    if is_put { None } else { Some(&mut result) },
                    Some(&mut excep),
                    None,
                );
                if let Err(e) = res {
                    let detail = extract_excep(&excep);
                    return Err(anyhow!(crate::ui::i18n::l10n!(
                        "ASCOM '{}.{name}' failed: {detail} ({e})",
                        "ASCOM '{}.{name}' fehlgeschlagen: {detail} ({e})",
                        self.prog_id
                    )));
                }
            }
            Ok(result)
        }

        fn get_prop(&self, name: &str) -> Result<VARIANT> {
            self.invoke_raw(name, DISPATCH_PROPERTYGET, &[])
        }

        fn set_prop(&self, name: &str, val: VARIANT) -> Result<()> {
            let _ = self.invoke_raw(name, DISPATCH_PROPERTYPUT, &[val])?;
            Ok(())
        }

        fn call(&self, name: &str, args: &[VARIANT]) -> Result<VARIANT> {
            self.invoke_raw(name, DISPATCH_METHOD, args)
        }

        fn get_bool(&self, name: &str) -> Result<bool> {
            let v = self.get_prop(name)?;
            variant_to_bool(&v)
        }

        fn get_i32(&self, name: &str) -> Result<i32> {
            let v = self.get_prop(name)?;
            variant_to_i32(&v)
        }

        fn get_f64(&self, name: &str) -> Result<f64> {
            let v = self.get_prop(name)?;
            variant_to_f64(&v)
        }

        fn get_string(&self, name: &str) -> Result<String> {
            let v = self.get_prop(name)?;
            variant_to_string(&v)
        }
    }

    fn var_bool(b: bool) -> VARIANT {
        VARIANT::from(b)
    }

    fn var_i32(v: i32) -> VARIANT {
        VARIANT::from(v)
    }

    fn var_i16(v: i16) -> VARIANT {
        VARIANT::from(v)
    }

    fn var_f64(v: f64) -> VARIANT {
        VARIANT::from(v)
    }

    fn var_bstr(s: &str) -> VARIANT {
        VARIANT::from(BSTR::from(s))
    }

    fn variant_to_bool(v: &VARIANT) -> Result<bool> {
        if let Ok(b) = bool::try_from(v) {
            return Ok(b);
        }
        unsafe {
            let inner = &v.as_raw().Anonymous.Anonymous;
            match inner.vt {
                x if x == VT_BOOL.0 => Ok(inner.Anonymous.boolVal != 0),
                x if x == VT_I2.0 => Ok(inner.Anonymous.iVal != 0),
                x if x == VT_I4.0 => Ok(inner.Anonymous.lVal != 0),
                other => Err(anyhow!(crate::ui::i18n::l10n!(
                    "Cannot read VARIANT (vt={other}) as bool",
                    "Kann VARIANT (vt={other}) nicht als bool lesen"
                ))),
            }
        }
    }

    fn variant_to_i32(v: &VARIANT) -> Result<i32> {
        if let Ok(i) = i32::try_from(v) {
            return Ok(i);
        }
        if let Ok(i) = i16::try_from(v) {
            return Ok(i as i32);
        }
        if let Ok(f) = f64::try_from(v) {
            return Ok(f.round() as i32);
        }
        unsafe {
            let inner = &v.as_raw().Anonymous.Anonymous;
            match inner.vt {
                x if x == VT_I4.0 => Ok(inner.Anonymous.lVal),
                x if x == VT_I2.0 => Ok(inner.Anonymous.iVal as i32),
                x if x == VT_UI2.0 => Ok((inner.Anonymous.iVal as u16) as i32),
                x if x == VT_UI4.0 => Ok(inner.Anonymous.lVal),
                x if x == VT_UI1.0 => Ok(inner.Anonymous.bVal as i32),
                x if x == VT_R4.0 => Ok(inner.Anonymous.fltVal.round() as i32),
                x if x == VT_R8.0 => Ok(inner.Anonymous.dblVal.round() as i32),
                other => Err(anyhow!(crate::ui::i18n::l10n!(
                    "Cannot read VARIANT (vt={other}) as i32",
                    "Kann VARIANT (vt={other}) nicht als i32 lesen"
                ))),
            }
        }
    }

    fn variant_to_f64(v: &VARIANT) -> Result<f64> {
        if let Ok(f) = f64::try_from(v) {
            return Ok(f);
        }
        if let Ok(i) = i32::try_from(v) {
            return Ok(i as f64);
        }
        if let Ok(i) = i16::try_from(v) {
            return Ok(i as f64);
        }
        unsafe {
            let inner = &v.as_raw().Anonymous.Anonymous;
            match inner.vt {
                x if x == VT_R8.0 => Ok(inner.Anonymous.dblVal),
                x if x == VT_R4.0 => Ok(inner.Anonymous.fltVal as f64),
                x if x == VT_I4.0 => Ok(inner.Anonymous.lVal as f64),
                x if x == VT_I2.0 => Ok(inner.Anonymous.iVal as f64),
                x if x == VT_UI2.0 => Ok((inner.Anonymous.iVal as u16) as f64),
                x if x == VT_UI4.0 => Ok((inner.Anonymous.lVal as u32) as f64),
                x if x == VT_UI1.0 => Ok(inner.Anonymous.bVal as f64),
                other => Err(anyhow!(crate::ui::i18n::l10n!(
                    "Cannot read VARIANT (vt={other}) as f64",
                    "Kann VARIANT (vt={other}) nicht als f64 lesen"
                ))),
            }
        }
    }

    fn variant_to_string(v: &VARIANT) -> Result<String> {
        BSTR::try_from(v).map(|b| b.to_string()).map_err(|_| {
            anyhow!(crate::ui::i18n::l10n!(
                "VARIANT is not a string (BSTR)",
                "VARIANT ist kein String (BSTR)"
            ))
        })
    }

    struct SafeArrayLock {
        psa: *mut SAFEARRAY,
        data: *mut c_void,
    }

    impl SafeArrayLock {
        unsafe fn lock(psa: *mut SAFEARRAY) -> Result<Self> {
            let mut data: *mut c_void = std::ptr::null_mut();
            unsafe {
                SafeArrayAccessData(psa, &mut data).map_err(|e| {
                    anyhow!(crate::ui::i18n::l10n!(
                        "SafeArrayAccessData failed: {e}",
                        "SafeArrayAccessData fehlgeschlagen: {e}"
                    ))
                })?;
            }
            Ok(Self { psa, data })
        }
    }

    impl Drop for SafeArrayLock {
        fn drop(&mut self) {
            unsafe {
                let _ = SafeArrayUnaccessData(self.psa);
            }
        }
    }

    /// Extrahiert ein ASCOM `ImageArray` (`SAFEARRAY` 2D oder 3D) in row-major `Vec<u16>`.
    fn decode_ascom_safearray(
        var: &VARIANT,
        expected_w: usize,
        expected_h: usize,
    ) -> Result<(usize, usize, Vec<u16>)> {
        unsafe {
            let inner = &var.as_raw().Anonymous.Anonymous;
            if (inner.vt & VT_ARRAY.0) == 0 {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM ImageArray is not a SAFEARRAY (vt=0x{:X})",
                    "ASCOM ImageArray ist kein SAFEARRAY (vt=0x{:X})",
                    inner.vt
                )));
            }
            let psa = inner.Anonymous.parray as *mut SAFEARRAY;
            if psa.is_null() {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM ImageArray SAFEARRAY is NULL",
                    "ASCOM ImageArray SAFEARRAY ist NULL"
                )));
            }

            let dims = SafeArrayGetDim(psa);
            if dims != 2 && dims != 3 {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM ImageArray has unexpected dimensions: {dims} (expected 2 or 3)",
                    "ASCOM ImageArray hat unerwartete Dimensionen: {dims} (erwartet 2 oder 3)"
                )));
            }

            let lb1 = SafeArrayGetLBound(psa, 1)?;
            let ub1 = SafeArrayGetUBound(psa, 1)?;
            let lb2 = SafeArrayGetLBound(psa, 2)?;
            let ub2 = SafeArrayGetUBound(psa, 2)?;
            let d1 = (ub1 - lb1 + 1).max(0) as usize;
            let d2 = (ub2 - lb2 + 1).max(0) as usize;
            let d3 = if dims == 3 {
                let lb3 = SafeArrayGetLBound(psa, 3)?;
                let ub3 = SafeArrayGetUBound(psa, 3)?;
                (ub3 - lb3 + 1).max(1) as usize
            } else {
                1
            };

            if d1 == 0 || d2 == 0 {
                return Err(anyhow!("Leeres ASCOM ImageArray ({d1}x{d2})"));
            }

            let elem_vt = SafeArrayGetVartype(psa)?;
            let lock = SafeArrayLock::lock(psa)?;
            let total = d1 * d2 * d3;

            let read_at = |idx: usize| -> f64 {
                match elem_vt {
                    VT_I4 => *(lock.data as *const i32).add(idx) as f64,
                    VT_I2 => *(lock.data as *const i16).add(idx) as f64,
                    VT_UI2 => *(lock.data as *const u16).add(idx) as f64,
                    VT_UI4 => *(lock.data as *const u32).add(idx) as f64,
                    VT_UI1 => *(lock.data as *const u8).add(idx) as f64,
                    VT_R4 => *(lock.data as *const f32).add(idx) as f64,
                    VT_R8 => *(lock.data as *const f64).add(idx),
                    VT_VARIANT => {
                        let v_ptr = (lock.data as *const VARIANT).add(idx);
                        variant_to_f64(&*v_ptr).unwrap_or(0.0)
                    }
                    _ => 0.0,
                }
            };

            if !matches!(
                elem_vt,
                VT_I4 | VT_I2 | VT_UI2 | VT_UI4 | VT_UI1 | VT_R4 | VT_R8 | VT_VARIANT
            ) {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "Unsupported ASCOM ImageArray element type: vt={}",
                    "Nicht unterstützter ASCOM ImageArray Element-Typ: vt={}",
                    elem_vt.0
                )));
            }
            if total == 0 {
                return Err(anyhow!("Leeres ImageArray"));
            }

            // COM SAFEARRAY liegt in Fortran/Column-Major vor: dim 1 variiert am schnellsten.
            // Standard ASCOM [X, Y] => dim1 = width (X), dim2 = height (Y) => idx(x, y) = x + y * d1
            // Das ist bereits Row-Major! Falls ein Treiber [Y, X] liefert (d1 == expected_h && d2 == expected_w),
            // transponieren wir automatisch.
            let transposed = expected_w != expected_h && d1 == expected_h && d2 == expected_w;
            let (width, height) = if transposed { (d2, d1) } else { (d1, d2) };
            let mut out = vec![0u16; width * height];

            if d3 == 1 {
                if !transposed {
                    for i in 0..(width * height) {
                        out[i] = read_at(i).clamp(0.0, u16::MAX as f64) as u16;
                    }
                } else {
                    for y in 0..height {
                        for x in 0..width {
                            let v = read_at(y + x * height);
                            out[y * width + x] = v.clamp(0.0, u16::MAX as f64) as u16;
                        }
                    }
                }
            } else {
                // 3D OSC Farbkamera -> Kanäle zu 16-Bit Luminanz mitteln
                let plane_stride = d1 * d2;
                for y in 0..height {
                    for x in 0..width {
                        let base_xy = if !transposed {
                            x + y * width
                        } else {
                            y + x * height
                        };
                        let mut sum = 0.0;
                        for p in 0..d3 {
                            sum += read_at(base_xy + p * plane_stride);
                        }
                        out[y * width + x] = (sum / d3 as f64).clamp(0.0, u16::MAX as f64) as u16;
                    }
                }
            }

            // explizites Drop von lock vor Rückkehr
            drop(lock);
            Ok((width, height, out))
        }
    }

    // ==========================================================================
    // WINDOWS REGISTRY ENUMERATION FÜR INSTALLIERTE ASCOM 6/7 TREIBER
    // ==========================================================================

    fn read_reg_default_string(parent: HKEY, subkey: &str, wow_flag: u32) -> String {
        let wide = to_wide_null(subkey);
        let mut hkey = HKEY::default();
        unsafe {
            let flags = windows::Win32::System::Registry::REG_SAM_FLAGS(KEY_READ.0 | wow_flag);
            if RegOpenKeyExW(parent, PCWSTR(wide.as_ptr()), 0, flags, &mut hkey).is_err() {
                return String::new();
            }
            let mut buf = [0u16; 512];
            let mut byte_len = (buf.len() * 2) as u32;
            let ok = RegQueryValueExW(
                hkey,
                PCWSTR::null(),
                None,
                None,
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut byte_len),
            )
            .is_ok();
            let _ = RegCloseKey(hkey);
            if ok && byte_len >= 2 {
                let u16_len = (byte_len as usize / 2).min(buf.len());
                let end = buf[..u16_len]
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(u16_len);
                String::from_utf16_lossy(&buf[..end]).trim().to_string()
            } else {
                String::new()
            }
        }
    }

    fn scan_ascom_reg_view(
        device_type: &str,
        wow_flag: u32,
        seen: &mut HashSet<String>,
        out: &mut Vec<DiscoveredComDriver>,
    ) {
        let path = format!("SOFTWARE\\ASCOM\\{device_type} Drivers");
        let wide = to_wide_null(&path);
        let mut root = HKEY::default();
        unsafe {
            let flags = windows::Win32::System::Registry::REG_SAM_FLAGS(KEY_READ.0 | wow_flag);
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(wide.as_ptr()),
                0,
                flags,
                &mut root,
            )
            .is_err()
            {
                return;
            }

            let mut idx = 0u32;
            loop {
                let mut name_buf = [0u16; 256];
                let mut name_len = name_buf.len() as u32;
                let res = RegEnumKeyExW(
                    root,
                    idx,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                );
                if res.is_err() {
                    break;
                }
                idx += 1;
                let prog_id = String::from_utf16_lossy(&name_buf[..name_len as usize])
                    .trim()
                    .to_string();
                if prog_id.is_empty() {
                    continue;
                }
                let key_lower = prog_id.to_ascii_lowercase();
                if !seen.insert(key_lower) {
                    continue;
                }
                let desc = read_reg_default_string(root, &prog_id, wow_flag);
                out.push(DiscoveredComDriver {
                    description: if desc.is_empty() {
                        prog_id.clone()
                    } else {
                        desc
                    },
                    prog_id,
                });
            }

            let _ = RegCloseKey(root);
        }
    }

    pub fn enumerate_ascom_drivers(device_type: &str) -> Vec<DiscoveredComDriver> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        scan_ascom_reg_view(device_type, KEY_WOW64_32KEY.0, &mut seen, &mut out);
        scan_ascom_reg_view(device_type, KEY_WOW64_64KEY.0, &mut seen, &mut out);
        out.sort_by(|a, b| {
            a.description
                .to_ascii_lowercase()
                .cmp(&b.description.to_ascii_lowercase())
        });
        out
    }

    pub fn open_ascom_chooser(device_type: &str, current_prog_id: &str) -> Result<Option<String>> {
        let _sta = ComStaGuard::init();
        let chooser = ComObject::create("ASCOM.Utilities.Chooser")?;
        chooser.set_prop("DeviceType", var_bstr(device_type))?;
        let chosen = chooser.call("Choose", &[var_bstr(current_prog_id)])?;
        let prog_id = variant_to_string(&chosen).unwrap_or_default();
        let trimmed = prog_id.trim().to_string();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(trimmed))
        }
    }

    pub fn open_driver_setup_dialog(prog_id: &str) -> Result<()> {
        let _sta = ComStaGuard::init();
        let obj = ComObject::create(prog_id)?;
        let _ = obj.call("SetupDialog", &[])?;
        Ok(())
    }

    // ==========================================================================
    // ASCOM COM CAMERA BACKEND (ICameraV2 / V3 / V4)
    // ==========================================================================

    pub struct AscomComCamera {
        prog_id: String,
        desired_bin: u16,
        desired_gain: Option<i32>,
        obj: Option<ComObject>,
        sensor_width: usize,
        sensor_height: usize,
        info: Option<CameraInfo>,
    }

    impl AscomComCamera {
        pub fn new(prog_id: String, binning: u16, gain: Option<i32>) -> Result<Self> {
            if prog_id.trim().is_empty() {
                return Err(anyhow!(crate::ui::i18n::l10n!(
                    "Please select an ASCOM COM camera driver first.",
                    "Bitte zuerst einen ASCOM COM Kamera-Treiber wählen."
                )));
            }
            Ok(Self {
                prog_id: prog_id.trim().to_string(),
                desired_bin: binning.clamp(1, 4),
                desired_gain: gain,
                obj: None,
                sensor_width: 0,
                sensor_height: 0,
                info: None,
            })
        }

        fn apply_binning_and_roi(&mut self, bin: u16) -> (usize, usize, u16) {
            let Some(obj) = self.obj.as_ref() else {
                return (self.sensor_width.max(1), self.sensor_height.max(1), 1);
            };
            let max_bx = obj.get_i32("MaxBinX").unwrap_or(1).max(1) as u16;
            let max_by = obj.get_i32("MaxBinY").unwrap_or(1).max(1) as u16;
            let b = bin.clamp(1, max_bx.min(max_by).max(1));

            let ok_x = obj.set_prop("BinX", var_i16(b as i16)).is_ok()
                || obj.set_prop("BinX", var_i32(b as i32)).is_ok();
            let ok_y = obj.set_prop("BinY", var_i16(b as i16)).is_ok()
                || obj.set_prop("BinY", var_i32(b as i32)).is_ok();
            let eff_bin = if ok_x && ok_y { b } else { 1 };

            let eff_w = (self.sensor_width / eff_bin as usize).max(1);
            let eff_h = (self.sensor_height / eff_bin as usize).max(1);
            let _ = obj.set_prop("StartX", var_i32(0));
            let _ = obj.set_prop("StartY", var_i32(0));
            let _ = obj.set_prop("NumX", var_i32(eff_w as i32));
            let _ = obj.set_prop("NumY", var_i32(eff_h as i32));
            (eff_w, eff_h, eff_bin)
        }
    }

    impl CameraBackend for AscomComCamera {
        fn connect(&mut self) -> Result<CameraInfo> {
            let obj = ComObject::create(&self.prog_id)?;
            obj.set_prop("Connected", var_bool(true))?;

            let name = obj
                .get_string("Name")
                .unwrap_or_else(|_| self.prog_id.clone());
            let sensor_w = obj.get_i32("CameraXSize")?.max(1) as usize;
            let sensor_h = obj.get_i32("CameraYSize")?.max(1) as usize;
            let pixel_size_um = obj.get_f64("PixelSizeX").unwrap_or(2.9);
            let max_adu = obj.get_i32("MaxADU").unwrap_or(65535).max(255) as u32;
            let can_pulse_guide = obj.get_bool("CanPulseGuide").unwrap_or(false);
            let max_bin_x = obj.get_i32("MaxBinX").unwrap_or(4).clamp(1, 4) as u16;
            let max_bin_y = obj
                .get_i32("MaxBinY")
                .unwrap_or(max_bin_x as i32)
                .clamp(1, 4) as u16;
            let supported_bins: Vec<u16> = (1..=max_bin_x.min(max_bin_y)).collect();
            let gain_min = obj.get_i32("GainMin").ok();
            let gain_max = obj.get_i32("GainMax").ok();
            // ASCOM SensorType: 0 Mono, 1 Farbe (bereits entmosaikt), >= 2 rohes Mosaik (RGGB, CMYG, ...)
            let is_color = obj.get_i32("SensorType").map(|t| t >= 2).unwrap_or(false);

            self.sensor_width = sensor_w;
            self.sensor_height = sensor_h;
            self.obj = Some(obj);

            let (eff_w, eff_h, eff_bin) = self.apply_binning_and_roi(self.desired_bin);

            let obj_ref = self.obj.as_ref().unwrap();
            if let Some(g) = self.desired_gain {
                let clamped = match (gain_min, gain_max) {
                    (Some(lo), Some(hi)) => g.clamp(lo, hi),
                    _ => g,
                };
                let _ = obj_ref
                    .set_prop("Gain", var_i16(clamped as i16))
                    .or_else(|_| obj_ref.set_prop("Gain", var_i32(clamped)));
            }
            let gain = obj_ref.get_i32("Gain").ok();
            let sensor_temp_c = obj_ref.get_f64("CCDTemperature").ok();
            let e_per_adu = obj_ref
                .get_f64("ElectronsPerADU")
                .ok()
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| v as f32);

            let info = CameraInfo {
                name,
                driver_label: format!("ASCOM COM ({})", self.prog_id),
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
                    "ascom: ElectronsPerADU at connect"
                } else {
                    ""
                },
            };
            self.info = Some(info.clone());
            Ok(info)
        }

        fn disconnect(&mut self) {
            self.abort_exposure();
            if let Some(obj) = self.obj.take() {
                let _ = obj.set_prop("Connected", var_bool(false));
            }
            self.info = None;
        }

        fn abort_exposure(&mut self) {
            if let Some(obj) = self.obj.as_ref() {
                let _ = obj.call("AbortExposure", &[]);
            }
        }

        fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()> {
            if duration_ms == 0 {
                return Ok(());
            }
            let obj = self.obj.as_ref().ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM camera not connected",
                    "ASCOM Kamera nicht verbunden"
                ))
            })?;
            let _ = obj.call(
                "PulseGuide",
                &[var_i32(direction as i32), var_i32(duration_ms as i32)],
            )?;
            Ok(())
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
                "ASCOM camera not connected",
                "ASCOM Kamera nicht verbunden"
            )))
        }

        fn set_gain(&mut self, gain: i32) -> Result<Option<i32>> {
            let obj = self.obj.as_ref().ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM camera not connected",
                    "ASCOM Kamera nicht verbunden"
                ))
            })?;
            let clamped = if let Some(ref info) = self.info {
                match (info.gain_min, info.gain_max) {
                    (Some(lo), Some(hi)) => gain.clamp(lo, hi),
                    _ => gain,
                }
            } else {
                gain
            };
            obj.set_prop("Gain", var_i16(clamped as i16))
                .or_else(|_| obj.set_prop("Gain", var_i32(clamped)))?;
            let actual = obj.get_i32("Gain").ok().or(Some(clamped));
            if let Some(info) = self.info.as_mut() {
                info.gain = actual;
            }
            Ok(actual)
        }

        fn read_temperature(&mut self) -> Option<f64> {
            let t = self.obj.as_ref()?.get_f64("CCDTemperature").ok();
            if let Some(info) = self.info.as_mut() {
                info.sensor_temp_c = t;
            }
            t
        }

        fn capture_frame(&mut self, frame_id: u64, exposure_s: f64) -> Result<CameraFrame> {
            let obj = self.obj.as_ref().ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM camera not connected",
                    "ASCOM Kamera nicht verbunden"
                ))
            })?;

            let _ = obj.call("StartExposure", &[var_f64(exposure_s), var_bool(true)])?;

            let deadline = Instant::now() + Duration::from_secs_f64(exposure_s + 20.0);
            loop {
                if obj.get_bool("ImageReady")? {
                    break;
                }
                if Instant::now() > deadline {
                    let _ = obj.call("AbortExposure", &[]);
                    return Err(anyhow!(crate::ui::i18n::l10n!(
                        "ASCOM COM timeout waiting for ImageReady",
                        "ASCOM COM Timeout beim Warten auf ImageReady"
                    )));
                }
                thread::sleep(Duration::from_millis(12));
            }

            let t_read = Instant::now();
            let img_var = obj.get_prop("ImageArray")?;
            let readout_ms = t_read.elapsed().as_secs_f32() * 1000.0;

            let (exp_w, exp_h) = self
                .info
                .as_ref()
                .map(|i| (i.width, i.height))
                .unwrap_or((self.sensor_width, self.sensor_height));
            let (width, height, pixels) = decode_ascom_safearray(&img_var, exp_w, exp_h)?;
            // `img_var` ruft beim Drop automatisch `VariantClear` auf!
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

    // ==========================================================================
    // ASCOM COM TELESCOPE BACKEND (ITelescopeV3 / V4)
    // ==========================================================================

    pub struct AscomComMount {
        prog_id: String,
        obj: Option<ComObject>,
    }

    impl AscomComMount {
        pub fn new(prog_id: String) -> Self {
            Self {
                prog_id: prog_id.trim().to_string(),
                obj: None,
            }
        }
    }

    impl MountBackend for AscomComMount {
        fn connect(&mut self) -> Result<MountState> {
            let obj = ComObject::create(&self.prog_id)?;
            obj.set_prop("Connected", var_bool(true))?;

            let name = obj
                .get_string("Name")
                .unwrap_or_else(|_| self.prog_id.clone());
            let can_pg = obj.get_bool("CanPulseGuide").unwrap_or(true);
            let gr_ra = obj
                .get_f64("GuideRateRightAscension")
                .ok()
                .map(|d| d.abs() * 3600.0)
                .filter(|v| *v > 0.1 && *v < 60.0);
            let gr_dec = obj
                .get_f64("GuideRateDeclination")
                .ok()
                .map(|d| d.abs() * 3600.0)
                .filter(|v| *v > 0.1 && *v < 60.0);

            self.obj = Some(obj);
            let mut st = MountState {
                connected: true,
                name,
                driver_label: format!("ASCOM COM ({})", self.prog_id),
                can_pulse_guide: can_pg,
                guide_rate_ra_as_s: gr_ra,
                guide_rate_dec_as_s: gr_dec,
                ..MountState::default()
            };
            let _ = self.poll_state(&mut st);
            Ok(st)
        }

        fn disconnect(&mut self) {
            if let Some(obj) = self.obj.take() {
                let _ = obj.set_prop("Connected", var_bool(false));
            }
        }

        fn poll_state(&mut self, state: &mut MountState) -> Result<()> {
            let obj = self.obj.as_ref().ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM mount not connected",
                    "ASCOM Montierung nicht verbunden"
                ))
            })?;
            if let Ok(v) = obj.get_f64("RightAscension") {
                state.ra_hours = v;
            }
            if let Ok(v) = obj.get_f64("Declination") {
                state.dec_deg = v;
            }
            if let Ok(v) = obj.get_f64("SiderealTime") {
                state.sidereal_time_h = v;
            }
            if let Ok(v) = obj.get_i32("SideOfPier") {
                if v == 0 || v == 1 {
                    state.side_of_pier = v;
                }
            }
            if let Ok(v) = obj.get_bool("Slewing") {
                state.slewing = v;
            }
            if let Ok(v) = obj.get_bool("Tracking") {
                state.tracking = v;
            }
            if let Ok(v) = obj.get_bool("AtPark") {
                state.at_park = v;
            }
            if let Ok(v) = obj.get_bool("IsPulseGuiding") {
                state.is_pulse_guiding = v;
            }
            Ok(())
        }

        fn pulse_guide(
            &mut self,
            ra_dir: Option<u8>,
            ra_ms: u32,
            dec_dir: Option<u8>,
            dec_ms: u32,
        ) -> Result<()> {
            let obj = self.obj.as_ref().ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM mount not connected",
                    "ASCOM Montierung nicht verbunden"
                ))
            })?;
            if let Some(d) = ra_dir {
                if ra_ms > 0 {
                    let _ = obj.call("PulseGuide", &[var_i32(d as i32), var_i32(ra_ms as i32)])?;
                }
            }
            if let Some(d) = dec_dir {
                if dec_ms > 0 {
                    let _ = obj.call("PulseGuide", &[var_i32(d as i32), var_i32(dec_ms as i32)])?;
                }
            }
            Ok(())
        }

        fn slew_to(&mut self, ra_hours: f64, dec_deg: f64) -> Result<()> {
            let obj = self.obj.as_ref().ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM mount not connected",
                    "ASCOM Montierung nicht verbunden"
                ))
            })?;
            let _ = obj.call(
                "SlewToCoordinatesAsync",
                &[
                    var_f64(ra_hours.rem_euclid(24.0)),
                    var_f64(dec_deg.clamp(-89.9, 89.9)),
                ],
            )?;
            Ok(())
        }

        fn slew_to_calibration_spot(&mut self, state: &MountState) -> Result<String> {
            let lst = self
                .obj
                .as_ref()
                .and_then(|o| o.get_f64("SiderealTime").ok())
                .unwrap_or(state.sidereal_time_h);
            let target_ra = (lst + 0.25).rem_euclid(24.0);
            self.slew_to(target_ra, 0.0)?;
            Ok(crate::ui::i18n::l10n!(
                "ASCOM COM: slewing to calibration position (RA {target_ra:.2}h, Dec 0.0°)...",
                "ASCOM COM: Fahre zur Kalibrier-Position (RA {target_ra:.2}h, Dec 0.0°)..."
            ))
        }

        fn trigger_meridian_flip(&mut self, state: &MountState) -> Result<()> {
            let obj = self.obj.as_ref().ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM mount not connected",
                    "ASCOM Montierung nicht verbunden"
                ))
            })?;
            let next_pier = if state.side_of_pier == 0 { 1 } else { 0 };
            obj.set_prop("SideOfPier", var_i32(next_pier))?;
            Ok(())
        }

        fn set_tracking(&mut self, on: bool) -> Result<()> {
            let obj = self.obj.as_ref().ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM mount not connected",
                    "ASCOM Montierung nicht verbunden"
                ))
            })?;
            obj.set_prop("Tracking", var_bool(on))
        }

        fn abort_slew(&mut self) -> Result<()> {
            let obj = self.obj.as_ref().ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM mount not connected",
                    "ASCOM Montierung nicht verbunden"
                ))
            })?;
            let _ = obj.call("AbortSlew", &[])?;
            Ok(())
        }
    }

    pub struct AscomComRotator {
        prog_id: String,
        obj: Option<ComObject>,
    }

    impl AscomComRotator {
        pub fn new(prog_id: String) -> Self {
            Self { prog_id, obj: None }
        }

        pub fn connect(&mut self) -> Result<(String, f64, bool)> {
            let obj = ComObject::create(&self.prog_id)?;
            obj.set_prop("Connected", var_bool(true))?;
            let name = obj
                .get_string("Name")
                .unwrap_or_else(|_| self.prog_id.clone());
            let pos = obj.get_f64("Position").unwrap_or(0.0).rem_euclid(360.0);
            let moving = obj.get_bool("IsMoving").unwrap_or(false);
            self.obj = Some(obj);
            Ok((name, pos, moving))
        }

        pub fn poll(&self) -> Result<(f64, bool)> {
            let obj = self.obj.as_ref().ok_or_else(|| {
                anyhow!(crate::ui::i18n::l10n!(
                    "ASCOM Rotator not connected",
                    "ASCOM Rotator nicht verbunden"
                ))
            })?;
            let pos = obj.get_f64("Position")?.rem_euclid(360.0);
            let moving = obj.get_bool("IsMoving").unwrap_or(false);
            Ok((pos, moving))
        }

        pub fn disconnect(&mut self) {
            if let Some(obj) = self.obj.take() {
                let _ = obj.set_prop("Connected", var_bool(false));
            }
        }
    }
}

#[cfg(not(windows))]
mod non_win_impl {
    use super::*;

    pub struct ComStaGuard;
    impl ComStaGuard {
        pub fn init() -> Self {
            Self
        }
    }

    pub fn enumerate_ascom_drivers(_device_type: &str) -> Vec<DiscoveredComDriver> {
        Vec::new()
    }

    pub fn open_ascom_chooser(
        _device_type: &str,
        _current_prog_id: &str,
    ) -> Result<Option<String>> {
        Err(anyhow!(crate::ui::i18n::l10n!(
            "ASCOM COM is only available on Windows (on Linux/macOS use INDI or ASCOM Alpaca).",
            "ASCOM COM ist nur unter Windows verfügbar (unter Linux/macOS bitte INDI oder ASCOM Alpaca nutzen)."
        )))
    }

    pub fn open_driver_setup_dialog(_prog_id: &str) -> Result<()> {
        Err(anyhow!(crate::ui::i18n::l10n!(
            "ASCOM COM is only available on Windows.",
            "ASCOM COM ist nur unter Windows verfügbar."
        )))
    }

    pub struct AscomComCamera;
    impl AscomComCamera {
        pub fn new(_prog_id: String, _binning: u16, _gain: Option<i32>) -> Result<Self> {
            Err(anyhow!(crate::ui::i18n::l10n!(
                "ASCOM COM is only available on Windows.",
                "ASCOM COM ist nur unter Windows verfügbar."
            )))
        }
    }
    impl CameraBackend for AscomComCamera {
        fn connect(&mut self) -> Result<CameraInfo> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
        fn disconnect(&mut self) {}
        fn capture_frame(&mut self, _id: u64, _exp: f64) -> Result<CameraFrame> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
        fn pulse_guide(&mut self, _dir: u8, _ms: u32) -> Result<()> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
        fn set_binning(&mut self, _bin: u16) -> Result<CameraInfo> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
        fn set_gain(&mut self, _gain: i32) -> Result<Option<i32>> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
    }

    pub struct AscomComMount;
    impl AscomComMount {
        pub fn new(_prog_id: String) -> Self {
            Self
        }
    }
    impl MountBackend for AscomComMount {
        fn connect(&mut self) -> Result<MountState> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
        fn disconnect(&mut self) {}
        fn poll_state(&mut self, _state: &mut MountState) -> Result<()> {
            Ok(())
        }
        fn pulse_guide(&mut self, _: Option<u8>, _: u32, _: Option<u8>, _: u32) -> Result<()> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
        fn slew_to(&mut self, _: f64, _: f64) -> Result<()> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
        fn slew_to_calibration_spot(&mut self, _: &MountState) -> Result<String> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
        fn trigger_meridian_flip(&mut self, _: &MountState) -> Result<()> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
        fn set_tracking(&mut self, _: bool) -> Result<()> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
        fn abort_slew(&mut self) -> Result<()> {
            Err(anyhow!("ASCOM COM nur unter Windows"))
        }
    }

    pub struct AscomComRotator;
    impl AscomComRotator {
        pub fn new(_prog_id: String) -> Self {
            Self
        }
        pub fn connect(&mut self) -> Result<(String, f64, bool)> {
            Err(anyhow!(crate::ui::i18n::l10n!(
                "ASCOM COM rotator is only available on Windows.",
                "ASCOM COM Rotator ist nur unter Windows verfügbar."
            )))
        }
        pub fn poll(&self) -> Result<(f64, bool)> {
            Err(anyhow!(crate::ui::i18n::l10n!(
                "ASCOM COM rotator is only available on Windows.",
                "ASCOM COM Rotator ist nur unter Windows verfügbar."
            )))
        }
        pub fn disconnect(&mut self) {}
    }
}

#[cfg(not(windows))]
pub use non_win_impl::*;
#[cfg(windows)]
pub use win_impl::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_enumeration_runs_cleanly() {
        let cams = enumerate_ascom_drivers("Camera");
        let mounts = enumerate_ascom_drivers("Telescope");
        // Darf auf jedem Windows-System (mit oder ohne installierter ASCOM-Plattform) nie crashen
        let _ = (cams.len(), mounts.len());
    }
}
