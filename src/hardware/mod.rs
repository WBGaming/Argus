pub mod alpaca;
pub mod ascom_com;
pub mod indi;
pub mod nina_bridge;
pub mod playerone;
pub mod qhyccd;
pub mod rotator;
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

/// Einheitliches Kameratreiber-Interface fÃ¼r Alpaca, ASCOM COM und INDI.
pub trait CameraBackend {
    fn connect(&mut self) -> Result<CameraInfo>;
    fn disconnect(&mut self);
    fn capture_frame(&mut self, frame_id: u64, exposure_s: f64) -> Result<CameraFrame>;
    fn pulse_guide(&mut self, direction: u8, duration_ms: u32) -> Result<()>;
    fn set_binning(&mut self, bin: u16) -> Result<CameraInfo>;
    fn set_gain(&mut self, gain: i32) -> Result<Option<i32>>;
    fn read_temperature(&mut self) -> Option<f64> {
        None
    }
    fn abort_exposure(&mut self) {}
}

/// Einheitliches Montierungstreiber-Interface fÃ¼r Alpaca, ASCOM COM und INDI.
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
    fn slew_to_calibration_spot(&mut self, state: &telescope::MountState) -> Result<String>;
    fn trigger_meridian_flip(&mut self, state: &telescope::MountState) -> Result<()>;
    fn set_tracking(&mut self, on: bool) -> Result<()>;
    fn abort_slew(&mut self) -> Result<()>;
}

// ==============================================================================
// ASYNCHRONE GERÃ„TE-ERKENNUNG (ALPACA UDP + ASCOM COM REGISTRY + INDI SERVER)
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
    pub qhy_cameras: Vec<DiscoveredNativeCamera>,
    pub qhy_sdk_status: String,
    pub poa_cameras: Vec<DiscoveredNativeCamera>,
    pub poa_sdk_status: String,
    pub touptek_cameras: Vec<DiscoveredNativeCamera>,
    pub touptek_sdk_status: String,
    pub svb_cameras: Vec<DiscoveredNativeCamera>,
    pub svb_sdk_status: String,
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

                        // 2b) Native USB-SDKs (ZWO ASI, QHYCCD, Player One, ToupTek/Omegon/Altair, SVBONY)
                        report.zwo_sdk_status = zwo_asi::sdk_status_label();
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

                        // 3) INDI TCP Server (kurzer Timeout, falls kein Server lÃ¤uft)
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
                                report.notes.push(format!(
                                    "INDI {indi_host}:{indi_port}: {count} GerÃ¤t(e) gefunden"
                                ));
                            }
                            Err(e) => {
                                report.notes.push(format!(
                                    "INDI {indi_host}:{indi_port}: nicht erreichbar ({e})"
                                ));
                            }
                        }

                        let _ = ev_tx.send(DiscoveryEvent::Report(report));
                    }
                    DiscoveryCmd::ScanIndiOnly {
                        indi_host,
                        indi_port,
                    } => match indi::discover_indi_devices(&indi_host, indi_port, 2000) {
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
                            let note = format!(
                                "INDI {indi_host}:{indi_port}: {} Kamera(s), {} Montierung(en)",
                                cameras.len(),
                                mounts.len()
                            );
                            let _ = ev_tx.send(DiscoveryEvent::IndiDevices {
                                cameras,
                                mounts,
                                note,
                            });
                        }
                        Err(e) => {
                            let _ = ev_tx.send(DiscoveryEvent::Message(format!(
                                "INDI-Scan fehlgeschlagen ({indi_host}:{indi_port}): {e}"
                            )));
                        }
                    },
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
                                "ASCOM Chooser abgebrochen.".into(),
                            ));
                        }
                        Err(e) => {
                            let _ = ev_tx.send(DiscoveryEvent::Message(format!(
                                "ASCOM Chooser Fehler: {e:#}"
                            )));
                        }
                    },
                    DiscoveryCmd::OpenAscomSetup { prog_id } => {
                        match ascom_com::open_driver_setup_dialog(&prog_id) {
                            Ok(()) => {
                                let _ = ev_tx.send(DiscoveryEvent::Message(format!(
                                    "ASCOM Setup-Dialog fÃ¼r '{prog_id}' geschlossen."
                                )));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(DiscoveryEvent::Message(format!(
                                    "ASCOM Setup-Dialog Fehler ({prog_id}): {e:#}"
                                )));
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
