pub mod alpaca;
pub mod ascom_com;
pub mod indi;
pub mod moravian;
pub mod nina_bridge;
pub mod playerone;
pub mod qhyccd;
pub mod rotator;
pub mod starlight;
pub mod svbony;
pub mod telescope;
pub mod touptek;
pub mod zwo_asi;

use anyhow::Result;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraProtocol {
    Alpaca,
    AscomCom,
    Indi,
    ZwoNative,
    QhyNative,
    PlayerOneNative,
    ToupTekNative,
    SvbonyNative,
    StarlightNative,
    MoravianNative,
}

impl CameraProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alpaca => "alpaca",
            Self::AscomCom => "ascom_com",
            Self::Indi => "indi",
            Self::ZwoNative => "zwo_native",
            Self::QhyNative => "qhy_native",
            Self::PlayerOneNative => "playerone_native",
            Self::ToupTekNative => "touptek_native",
            Self::SvbonyNative => "svbony_native",
            Self::StarlightNative => "starlight_native",
            Self::MoravianNative => "moravian_native",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ascom_com" | "ascom" | "com" => Self::AscomCom,
            "indi" => Self::Indi,
            "zwo_native" | "zwo" | "asi" => Self::ZwoNative,
            "qhy_native" | "qhy" | "qhyccd" => Self::QhyNative,
            "playerone_native" | "playerone" | "poa" => Self::PlayerOneNative,
            "touptek_native" | "touptek" | "toupcam" | "omegon" | "altair" => Self::ToupTekNative,
            "svbony_native" | "svbony" | "svb" => Self::SvbonyNative,
            "starlight_native" | "starlight" | "sx" | "sxv" | "lodestar" => Self::StarlightNative,
            "moravian_native" | "moravian" | "gxusb" | "gxccd" => Self::MoravianNative,
            _ => Self::Alpaca,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Alpaca => "ASCOM Alpaca",
            Self::AscomCom => "ASCOM COM (Windows)",
            Self::Indi => "INDI (TCP/XML)",
            Self::ZwoNative => "ZWO ASI (USB)",
            Self::QhyNative => "QHYCCD (USB)",
            Self::PlayerOneNative => "Player One (USB)",
            Self::ToupTekNative => "ToupTek / Omegon / Altair",
            Self::SvbonyNative => "SVBONY (USB)",
            Self::StarlightNative => crate::ui::i18n::t(
                "Starlight Xpress (USB, experimental)",
                "Starlight Xpress (USB, experimentell)",
            ),
            Self::MoravianNative => crate::ui::i18n::t(
                "Moravian (USB, experimental)",
                "Moravian (USB, experimentell)",
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountProtocol {
    Alpaca,
    AscomCom,
    Indi,
    OnCameraSt4,
}

impl MountProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alpaca => "alpaca",
            Self::AscomCom => "ascom_com",
            Self::Indi => "indi",
            Self::OnCameraSt4 => "on_camera_st4",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ascom_com" | "ascom" | "com" => Self::AscomCom,
            "indi" => Self::Indi,
            "on_camera_st4" | "st4" | "oncamera" => Self::OnCameraSt4,
            _ => Self::Alpaca,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Alpaca => "ASCOM Alpaca",
            Self::AscomCom => "ASCOM COM (Windows)",
            Self::Indi => "INDI (TCP/XML)",
            Self::OnCameraSt4 => "On-Camera ST-4",
        }
    }
}

#[derive(Debug, Clone)]
pub enum CameraConnectTarget {
    Alpaca {
        url: String,
        device: u32,
        binning: u16,
        gain: Option<i32>,
    },
    AscomCom {
        prog_id: String,
        binning: u16,
        gain: Option<i32>,
    },
    Indi {
        host: String,
        port: u16,
        device: String,
        binning: u16,
        gain: Option<i32>,
    },
    ZwoNative {
        camera_index: u32,
        binning: u16,
        gain: Option<i32>,
    },
    QhyNative {
        camera_index: u32,
        binning: u16,
        gain: Option<i32>,
    },
    PlayerOneNative {
        camera_index: u32,
        binning: u16,
        gain: Option<i32>,
    },
    ToupTekNative {
        camera_index: u32,
        binning: u16,
        gain: Option<i32>,
    },
    SvbonyNative {
        camera_index: u32,
        binning: u16,
        gain: Option<i32>,
    },
    StarlightNative {
        camera_index: u32,
        binning: u16,
    },
    MoravianNative {
        camera_index: u32,
        binning: u16,
        gain: Option<i32>,
    },
}

#[derive(Debug, Clone)]
pub enum MountConnectTarget {
    Alpaca {
        url: String,
        device: u32,
    },
    AscomCom {
        prog_id: String,
    },
    Indi {
        host: String,
        port: u16,
        device: String,
    },
}

#[derive(Debug, Clone)]
pub struct CameraInfo {
    pub name: String,
    pub driver_label: String,
    pub width: usize,
    pub height: usize,
    pub pixel_size_um: f64,
    pub max_adu: u32,
    pub bin_x: u16,
    pub bin_y: u16,
    pub supported_bins: Vec<u16>,
    pub gain: Option<i32>,
    pub gain_min: Option<i32>,
    pub gain_max: Option<i32>,
    pub sensor_temp_c: Option<f64>,
    pub can_pulse_guide: bool,
    /// Farbsensor, der ein rohes Bayer-/CFA-Mosaik liefert (OSC). Argus wandelt solche Frames bei Bin 1
    /// mit `bayer_luma_inplace` in ein farbneutrales Luminanzbild um, bevor Sterne gemessen werden.
    pub is_color: bool,
    /// Auflösung des A/D-Wandlers laut SDK (`None` = unbekannt).
    pub adc_bits: Option<u8>,
    /// Elektronen pro ADU laut Treiber (`None` = unbekannt); wofür der Wert gilt, steht in `e_per_adu_note`.
    pub e_per_adu: Option<f32>,
    pub e_per_adu_note: &'static str,
}

/// 3x3-Binomial-Luminanz `[1,2,1] x [1,2,1] / 16` fuer rohe Bayer-Mosaike (beliebige 2x2-Phase).
///
/// Jedes Ausgabepixel enthaelt R, G und B im festen Verhaeltnis 1:2:1, egal auf welcher Farbe es liegt.
/// Damit verschwindet das Schachbrettmuster des Farbfilters, ohne dass Sternschwerpunkte verschoben
/// werden (symmetrischer Kern) und ohne Debayering-Interpolation. Raender werden repliziert.
/// Identisch zur Trainingsdaten-Erzeugung von Argus V4.6 (`training/sim_v4_6.py`).
pub fn bayer_luma_inplace(frame: &mut CameraFrame) {
    let (w, h) = (frame.width, frame.height);
    if w < 2 || h < 2 || frame.pixels.len() != w * h {
        return;
    }
    let src = &frame.pixels;
    // Horizontaler Durchgang [1,2,1] (Summe <= 4 * 65535 passt in u32)
    let mut tmp = vec![0u32; w * h];
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        for x in 0..w {
            let l = row[x.saturating_sub(1)] as u32;
            let r = row[(x + 1).min(w - 1)] as u32;
            tmp[y * w + x] = l + 2 * row[x] as u32 + r;
        }
    }
    // Vertikaler Durchgang [1,2,1], /16 mit Rundung
    let mut out = vec![0u16; w * h];
    for y in 0..h {
        let up = y.saturating_sub(1) * w;
        let mid = y * w;
        let dn = (y + 1).min(h - 1) * w;
        for x in 0..w {
            let s = tmp[up + x] + 2 * tmp[mid + x] + tmp[dn + x];
            out[mid + x] = ((s + 8) / 16).min(u16::MAX as u32) as u16;
        }
    }
    frame.pixels = out;
}

#[cfg(test)]
mod bayer_luma_tests {
    use super::*;

    fn frame(w: usize, h: usize, f: impl Fn(usize, usize) -> u16) -> CameraFrame {
        CameraFrame {
            frame_id: 0,
            width: w,
            height: h,
            max_adu: 65535,
            pixels: (0..w * h).map(|i| f(i % w, i / w)).collect(),
            exposure_s: 1.0,
            readout_ms: 0.0,
            captured_at: Instant::now(),
        }
    }

    #[test]
    fn flat_bayer_field_becomes_flat() {
        // RGGB-Mosaik eines grauen Himmels mit Kanalgewinnen R=1000, G=2000, B=600 -> ueberall (1000+2*2000+600)/4
        let mut f = frame(12, 10, |x, y| match (x % 2, y % 2) {
            (0, 0) => 1000,
            (1, 1) => 600,
            _ => 2000,
        });
        bayer_luma_inplace(&mut f);
        let inner: Vec<u16> = (1..9)
            .flat_map(|y| (1..11).map(move |x| (x, y)))
            .map(|(x, y)| f.pixels[y * 12 + x])
            .collect();
        assert!(inner.iter().all(|&v| v == 1400), "{inner:?}");
    }

    #[test]
    fn symmetric_star_keeps_its_centroid() {
        let (cx, cy) = (8.3_f64, 7.6_f64);
        let star = |bayer: bool| {
            frame(17, 16, move |x, y| {
                let r2 = (x as f64 - cx).powi(2) + (y as f64 - cy).powi(2);
                let gain = if !bayer {
                    (0.7 + 2.0 * 1.0 + 0.4) / 4.0
                } else {
                    match (x % 2, y % 2) {
                        (0, 0) => 0.7,
                        (1, 1) => 0.4,
                        _ => 1.0,
                    }
                };
                (100.0 + 20000.0 * gain * (-r2 / (2.0 * 1.6_f64.powi(2))).exp()) as u16
            })
        };
        let mut f = star(true);
        let mut mono = star(false);
        bayer_luma_inplace(&mut mono);
        let centroid = |f: &CameraFrame| {
            let (mut s, mut sx, mut sy) = (0.0, 0.0, 0.0);
            for (i, &p) in f.pixels.iter().enumerate() {
                let v = (p as f64 - 100.0).max(0.0);
                s += v;
                sx += v * (i % f.width) as f64;
                sy += v * (i / f.width) as f64;
            }
            (sx / s, sy / s)
        };
        let before = centroid(&f);
        bayer_luma_inplace(&mut f);
        let after = centroid(&f);
        assert!(
            (after.0 - before.0).abs() < 0.02 && (after.1 - before.1).abs() < 0.02,
            "{before:?} -> {after:?}"
        );
        // Das Schachbrett ist weg: das Bild gleicht dem desselben Sterns auf einem Mono-Sensor
        let peak = *mono.pixels.iter().max().unwrap() as f64 - 100.0;
        let worst = f
            .pixels
            .iter()
            .zip(&mono.pixels)
            .map(|(&a, &b)| (a as f64 - b as f64).abs())
            .fold(0.0, f64::max);
        assert!(
            worst < 0.05 * peak,
            "Restmuster {worst:.0} ADU bei Peak {peak:.0} ADU"
        );
    }
}

#[derive(Debug, Clone)]
pub struct CameraFrame {
    pub frame_id: u64,
    pub width: usize,
    pub height: usize,
    pub max_adu: u32,
    /// Row-major (y * width + x), 16-Bit Rohdaten
    pub pixels: Vec<u16>,
    pub exposure_s: f64,
    pub readout_ms: f32,
    pub captured_at: Instant,
}

/// Einheitliches Kameratreiber-Interface für Alpaca, ASCOM COM und INDI.
pub trait CameraBackend {
    fn connect(&mut self) -> Result<CameraInfo>;
    fn disconnect(&mut self);
    fn capture_frame(&mut self, frame_id: u64, exposure_s: f64) -> Result<CameraFrame>;
    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()>;
    /// RA- und DEC-Puls (Richtung, ms) eines Guide-Schritts. Standard: nacheinander über `pulse_guide`;
    /// Kameras, deren SDK beide Achsen in einem Aufruf fährt, überschreiben das.
    fn pulse_guide_axes(&mut self, ra: Option<(u8, u32)>, dec: Option<(u8, u32)>) -> Result<()> {
        let mut errs = Vec::new();
        if let Some((dir, ms)) = ra {
            if let Err(e) = self.pulse_guide(dir, ms) {
                errs.push(format!("RA: {e:#}"));
            }
        }
        if let Some((dir, ms)) = dec {
            if let Err(e) = self.pulse_guide(dir, ms) {
                errs.push(format!("DEC: {e:#}"));
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(anyhow::anyhow!(errs.join("; ")))
        }
    }
    fn set_binning(&mut self, bin: u16) -> Result<CameraInfo>;
    fn set_gain(&mut self, gain: i32) -> Result<Option<i32>>;
    fn read_temperature(&mut self) -> Option<f64> {
        None
    }
    fn abort_exposure(&mut self) {}
}

/// Einheitliches Montierungstreiber-Interface für Alpaca, ASCOM COM und INDI.
pub trait MountBackend {
    fn connect(&mut self) -> Result<telescope::MountState>;
    fn disconnect(&mut self);
    fn poll_state(&mut self, state: &mut telescope::MountState) -> Result<()>;
    fn pulse_guide(
        &mut self,
        ra_dir: Option<u8>,
        ra_ms: u32,
        dec_dir: Option<u8>,
        dec_ms: u32,
    ) -> Result<()>;
    fn slew_to(&mut self, ra_hours: f64, dec_deg: f64) -> Result<()>;
    fn trigger_meridian_flip(&mut self, state: &telescope::MountState) -> Result<()>;
    fn set_tracking(&mut self, on: bool) -> Result<()>;
    fn abort_slew(&mut self) -> Result<()>;
}

// ==============================================================================
// ASYNCHRONE GERÄTE-ERKENNUNG (ALPACA UDP + ASCOM COM REGISTRY + INDI SERVER)
// ==============================================================================

#[derive(Debug, Clone)]
pub struct DiscoveredAlpacaDevice {
    pub url: String,
    pub device_type: String, // "Camera" | "Telescope"
    pub device_number: u32,
    pub name: String,
    pub server_name: String,
}

#[derive(Debug, Clone)]
pub struct DiscoveredComDriver {
    pub prog_id: String,
    pub description: String,
}

#[derive(Debug, Clone)]
pub struct DiscoveredIndiDevice {
    pub name: String,
    pub is_camera: bool,
    pub is_mount: bool,
    pub has_st4: bool,
}

#[derive(Debug, Clone)]
pub struct DiscoveredZwoCamera {
    pub index: u32,
    pub camera_id: i32,
    pub name: String,
    pub width: usize,
    pub height: usize,
    pub pixel_size_um: f64,
    pub has_st4: bool,
    pub is_color: bool,
    pub is_usb3: bool,
    pub supported_bins: Vec<u16>,
}

#[derive(Debug, Clone)]
pub struct DiscoveredNativeCamera {
    pub index: u32,
    pub name: String,
    pub width: usize,
    pub height: usize,
    pub pixel_size_um: f64,
    pub has_st4: bool,
    pub supported_bins: Vec<u16>,
}

#[derive(Debug, Clone, Default)]
pub struct DiscoveryReport {
    pub alpaca_cameras: Vec<DiscoveredAlpacaDevice>,
    pub alpaca_mounts: Vec<DiscoveredAlpacaDevice>,
    pub com_cameras: Vec<DiscoveredComDriver>,
    pub com_mounts: Vec<DiscoveredComDriver>,
    pub com_rotators: Vec<DiscoveredComDriver>,
    pub indi_cameras: Vec<DiscoveredIndiDevice>,
    pub indi_mounts: Vec<DiscoveredIndiDevice>,
    pub zwo_cameras: Vec<DiscoveredZwoCamera>,
    pub zwo_sdk_status: String,
    pub zwo_sdk_ok: bool,
    pub qhy_cameras: Vec<DiscoveredNativeCamera>,
    pub qhy_sdk_status: String,
    pub poa_cameras: Vec<DiscoveredNativeCamera>,
    pub poa_sdk_status: String,
    pub touptek_cameras: Vec<DiscoveredNativeCamera>,
    pub touptek_sdk_status: String,
    pub svb_cameras: Vec<DiscoveredNativeCamera>,
    pub svb_sdk_status: String,
    pub sx_cameras: Vec<DiscoveredNativeCamera>,
    pub sx_status: String,
    pub moravian_cameras: Vec<DiscoveredNativeCamera>,
    pub moravian_sdk_status: String,
    pub notes: Vec<String>,
}

pub enum DiscoveryCmd {
    ScanAll {
        alpaca_hint_urls: Vec<String>,
        indi_host: String,
        indi_port: u16,
    },
    ScanIndiOnly {
        indi_host: String,
        indi_port: u16,
    },
    OpenAscomChooser {
        device_type: String, // "Camera" | "Telescope"
        current_prog_id: String,
    },
    OpenAscomSetup {
        prog_id: String,
    },
}

pub enum DiscoveryEvent {
    Report(DiscoveryReport),
    IndiDevices {
        cameras: Vec<DiscoveredIndiDevice>,
        mounts: Vec<DiscoveredIndiDevice>,
        note: String,
    },
    AscomChosen {
        device_type: String,
        prog_id: String,
    },
    Message(String),
}

pub struct HardwareDiscoveryWorker {
    pub tx: Sender<DiscoveryCmd>,
    pub rx: Receiver<DiscoveryEvent>,
}

impl HardwareDiscoveryWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<DiscoveryCmd>();
        let (ev_tx, ev_rx) = mpsc::channel::<DiscoveryEvent>();

        thread::spawn(move || {
            while let Ok(cmd) = cmd_rx.recv() {
                match cmd {
                    DiscoveryCmd::ScanAll {
                        alpaca_hint_urls,
                        indi_host,
                        indi_port,
                    } => {
                        let mut report = DiscoveryReport::default();

                        // 1) ASCOM Alpaca UDP Broadcast + konfigurierte Hinweis-URLs
                        let (a_cams, a_mounts, a_notes) =
                            alpaca::discover_alpaca_devices(&alpaca_hint_urls);
                        report.alpaca_cameras = a_cams;
                        report.alpaca_mounts = a_mounts;
                        report.notes.extend(a_notes);

                        // 2) Windows ASCOM COM Registry
                        report.com_cameras = ascom_com::enumerate_ascom_drivers("Camera");
                        report.com_mounts = ascom_com::enumerate_ascom_drivers("Telescope");
                        report.com_rotators = ascom_com::enumerate_ascom_drivers("Rotator");

                        // 2b) Native USB-SDKs (ZWO ASI, QHYCCD, Player One, ToupTek/Omegon/Altair, SVBONY,
                        //     Starlight Xpress direkt über USB, Moravian gXusb)
                        report.zwo_sdk_status = zwo_asi::sdk_status_label();
                        report.zwo_sdk_ok = zwo_asi::sdk_loaded();
                        if let Ok(zwo) = zwo_asi::enumerate_zwo_cameras() {
                            report
                                .notes
                                .push(format!("ZWO Native: {} camera(s)", zwo.len()));
                            report.zwo_cameras = zwo;
                        }
                        report.qhy_sdk_status = qhyccd::sdk_status_label();
                        if let Ok(qhy) = qhyccd::enumerate_qhy_cameras() {
                            report
                                .notes
                                .push(format!("QHYCCD Native: {} camera(s)", qhy.len()));
                            report.qhy_cameras = qhy;
                        }
                        report.poa_sdk_status = playerone::sdk_status_label();
                        if let Ok(poa) = playerone::enumerate_poa_cameras() {
                            report
                                .notes
                                .push(format!("Player One Native: {} camera(s)", poa.len()));
                            report.poa_cameras = poa;
                        }
                        report.touptek_sdk_status = touptek::sdk_status_label();
                        if let Ok(tt) = touptek::enumerate_touptek_cameras() {
                            report
                                .notes
                                .push(format!("ToupTek Native: {} camera(s)", tt.len()));
                            report.touptek_cameras = tt;
                        }
                        report.svb_sdk_status = svbony::sdk_status_label();
                        if let Ok(svb) = svbony::enumerate_svb_cameras() {
                            report
                                .notes
                                .push(format!("SVBONY Native: {} camera(s)", svb.len()));
                            report.svb_cameras = svb;
                        }
                        report.sx_status = starlight::sdk_status_label();
                        match starlight::enumerate_sx_cameras() {
                            Ok(sx) => {
                                if !sx.is_empty() {
                                    report.notes.push(format!(
                                        "Starlight Xpress USB: {} camera(s)",
                                        sx.len()
                                    ));
                                }
                                report.sx_cameras = sx;
                            }
                            Err(e) => report.notes.push(format!("Starlight Xpress USB: {e:#}")),
                        }
                        report.moravian_sdk_status = moravian::sdk_status_label();
                        if let Ok(mv) = moravian::enumerate_moravian_cameras() {
                            report
                                .notes
                                .push(format!("Moravian Native: {} camera(s)", mv.len()));
                            report.moravian_cameras = mv;
                        }

                        // 3) INDI TCP Server (kurzer Timeout, falls kein Server läuft)
                        match indi::discover_indi_devices(&indi_host, indi_port, 1200) {
                            Ok(devs) => {
                                let count = devs.len();
                                for d in devs {
                                    if d.is_camera {
                                        report.indi_cameras.push(d.clone());
                                    }
                                    if d.is_mount {
                                        report.indi_mounts.push(d);
                                    }
                                }
                                report.notes.push(crate::ui::i18n::l10n!(
                                    "INDI {indi_host}:{indi_port}: {count} device(s) found",
                                    "INDI {indi_host}:{indi_port}: {count} Gerät(e) gefunden",
                                    indi_host = indi_host,
                                    indi_port = indi_port,
                                    count = count,
                                ));
                            }
                            Err(e) => {
                                report.notes.push(crate::ui::i18n::l10n!(
                                    "INDI {indi_host}:{indi_port}: unreachable ({e})",
                                    "INDI {indi_host}:{indi_port}: nicht erreichbar ({e})",
                                    indi_host = indi_host,
                                    indi_port = indi_port,
                                    e = e,
                                ));
                            }
                        }

                        let _ = ev_tx.send(DiscoveryEvent::Report(report));
                    }
                    DiscoveryCmd::ScanIndiOnly {
                        indi_host,
                        indi_port,
                    } => {
                        match indi::discover_indi_devices(&indi_host, indi_port, 2000) {
                            Ok(devs) => {
                                let mut cameras = Vec::new();
                                let mut mounts = Vec::new();
                                for d in &devs {
                                    if d.is_camera {
                                        cameras.push(d.clone());
                                    }
                                    if d.is_mount {
                                        mounts.push(d.clone());
                                    }
                                }
                                let note = crate::ui::i18n::l10n!(
                                    "INDI {indi_host}:{indi_port}: {} camera(s), {} mount(s)",
                                    "INDI {indi_host}:{indi_port}: {} Kamera(s), {} Montierung(en)",
                                    cameras.len(),
                                    mounts.len(),
                                    indi_host = indi_host,
                                    indi_port = indi_port,
                                );
                                let _ = ev_tx.send(DiscoveryEvent::IndiDevices {
                                    cameras,
                                    mounts,
                                    note,
                                });
                            }
                            Err(e) => {
                                let _ = ev_tx.send(DiscoveryEvent::Message(crate::ui::i18n::l10n!(
                                    "INDI scan failed ({indi_host}:{indi_port}): {e}",
                                    "INDI-Scan fehlgeschlagen ({indi_host}:{indi_port}): {e}",
                                    indi_host = indi_host,
                                    indi_port = indi_port,
                                    e = e,
                                )));
                            }
                        }
                    }
                    DiscoveryCmd::OpenAscomChooser {
                        device_type,
                        current_prog_id,
                    } => match ascom_com::open_ascom_chooser(&device_type, &current_prog_id) {
                        Ok(Some(prog_id)) => {
                            let _ = ev_tx.send(DiscoveryEvent::AscomChosen {
                                device_type,
                                prog_id,
                            });
                        }
                        Ok(None) => {
                            let _ = ev_tx.send(DiscoveryEvent::Message(
                                crate::ui::i18n::t(
                                    "ASCOM Chooser cancelled.",
                                    "ASCOM Chooser abgebrochen.",
                                )
                                .into(),
                            ));
                        }
                        Err(e) => {
                            let _ = ev_tx.send(DiscoveryEvent::Message(format!(
                                "{}: {e:#}",
                                crate::ui::i18n::t("ASCOM Chooser error", "ASCOM Chooser Fehler")
                            )));
                        }
                    },
                    DiscoveryCmd::OpenAscomSetup { prog_id } => {
                        match ascom_com::open_driver_setup_dialog(&prog_id) {
                            Ok(()) => {
                                let _ = ev_tx.send(DiscoveryEvent::Message(
                                    crate::ui::i18n::l10n!(
                                        "ASCOM setup dialog for '{prog_id}' closed.",
                                        "ASCOM Setup-Dialog für '{prog_id}' geschlossen.",
                                        prog_id = prog_id,
                                    ),
                                ));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(DiscoveryEvent::Message(
                                    crate::ui::i18n::l10n!(
                                        "ASCOM setup dialog error ({prog_id}): {e:#}",
                                        "ASCOM Setup-Dialog Fehler ({prog_id}): {e:#}",
                                        prog_id = prog_id,
                                        e = e,
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
        });

        Self {
            tx: cmd_tx,
            rx: ev_rx,
        }
    }
}
