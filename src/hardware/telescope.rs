use crate::hardware::{
    MountBackend, MountConnectTarget, ascom_com::AscomComMount, indi::IndiMount,
};
use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct MountState {
    pub connected: bool,
    pub name: String,
    pub driver_label: String,
    pub ra_hours: f64,
    pub dec_deg: f64,
    pub sidereal_time_h: f64,
    pub side_of_pier: i32, // 0 = East, 1 = West
    pub slewing: bool,
    pub tracking: bool,
    pub at_park: bool,
    pub can_pulse_guide: bool,
    pub is_pulse_guiding: bool,
    /// Gemessene/gemeldete Guide-Rate in Bogensekunden/Sekunde (falls vom Treiber unterstützt)
    pub guide_rate_ra_as_s: Option<f64>,
    pub guide_rate_dec_as_s: Option<f64>,
}

impl Default for MountState {
    fn default() -> Self {
        Self {
            connected: false,
            name: crate::ui::i18n::t("Not connected", "Nicht verbunden").into(),
            driver_label: String::new(),
            ra_hours: 0.0,
            dec_deg: 0.0,
            sidereal_time_h: 12.0,
            side_of_pier: 0,
            slewing: false,
            tracking: true,
            at_park: false,
            can_pulse_guide: true,
            is_pulse_guiding: false,
            guide_rate_ra_as_s: None,
            guide_rate_dec_as_s: None,
        }
    }
}

pub enum MountCmd {
    Connect(MountConnectTarget),
    Disconnect,
    SlewTo {
        ra_hours: f64,
        dec_deg: f64,
    },
    SlewToCalibrationSpot,
    TriggerMeridianFlip,
    SetTracking(bool),
    AbortSlew,
    PulseGuide {
        ra_dir: Option<u8>,
        ra_ms: u32,
        dec_dir: Option<u8>,
        dec_ms: u32,
    },
}

pub enum MountEvent {
    State(MountState),
    Status(String),
    Error(String),
}

pub struct MountWorker {
    pub tx: Sender<MountCmd>,
    pub rx: Receiver<MountEvent>,
}

fn parse_host_port(url: &str) -> (String, u16) {
    let trimmed = url
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let host_port = trimmed.split('/').next().unwrap_or("127.0.0.1:11111");
    if let Some((h, p)) = host_port.rsplit_once(':') {
        (h.to_string(), p.parse().unwrap_or(11111))
    } else {
        (host_port.to_string(), 11111)
    }
}

fn alpaca_req(host: &str, port: u16, method: &str, path: &str, body: &str) -> Result<Value> {
    let mut stream = TcpStream::connect((host, port)).with_context(|| {
        if crate::ui::i18n::is_de() {
            format!("Alpaca-Verbindung zu {host}:{port} fehlgeschlagen")
        } else {
            format!("Alpaca connection to {host}:{port} failed")
        }
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let req = if method == "PUT" {
        format!(
            "PUT {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    } else {
        format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n")
    };
    stream.write_all(req.as_bytes())?;

    let mut resp = String::new();
    stream.read_to_string(&mut resp)?;
    let (_, json_part) = resp.split_once("\r\n\r\n").ok_or_else(|| {
        anyhow!(crate::ui::i18n::l10n!(
            "Invalid HTTP response from Alpaca",
            "Ungültige HTTP-Antwort von Alpaca"
        ))
    })?;
    let v: Value = serde_json::from_str(json_part.trim())?;
    let err_num = v.get("ErrorNumber").and_then(|e| e.as_i64()).unwrap_or(0);
    if err_num != 0 {
        let msg = v
            .get("ErrorMessage")
            .and_then(|m| m.as_str())
            .unwrap_or(crate::ui::i18n::t("Alpaca error", "Alpaca-Fehler"));
        return Err(anyhow!("Alpaca #{err_num}: {msg}"));
    }
    Ok(v.get("Value").cloned().unwrap_or(Value::Null))
}

pub struct AlpacaMount {
    host: String,
    port: u16,
    device: u32,
    url_display: String,
}

impl AlpacaMount {
    pub fn new(url: &str, device: u32) -> Self {
        let (host, port) = parse_host_port(url);
        Self {
            host,
            port,
            device,
            url_display: url.trim().trim_end_matches('/').to_string(),
        }
    }

    fn base(&self) -> String {
        format!("/api/v1/telescope/{}", self.device)
    }
}

impl MountBackend for AlpacaMount {
    fn connect(&mut self) -> Result<MountState> {
        let base = self.base();
        alpaca_req(
            &self.host,
            self.port,
            "PUT",
            &format!("{base}/connected"),
            "Connected=true",
        )?;
        let name = alpaca_req(&self.host, self.port, "GET", &format!("{base}/name"), "")
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| format!("Alpaca Mount #{}", self.device));
        let can_pg = alpaca_req(
            &self.host,
            self.port,
            "GET",
            &format!("{base}/canpulseguide"),
            "",
        )
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

        // ASCOM liefert GuideRate in Grad/Sekunde -> * 3600 = Bogensekunden/Sekunde
        let gr_ra = alpaca_req(
            &self.host,
            self.port,
            "GET",
            &format!("{base}/guideraterightascension"),
            "",
        )
        .ok()
        .and_then(|v| v.as_f64())
        .map(|deg_s| deg_s.abs() * 3600.0)
        .filter(|v| *v > 0.1 && *v < 60.0);

        let gr_dec = alpaca_req(
            &self.host,
            self.port,
            "GET",
            &format!("{base}/guideratedeclination"),
            "",
        )
        .ok()
        .and_then(|v| v.as_f64())
        .map(|deg_s| deg_s.abs() * 3600.0)
        .filter(|v| *v > 0.1 && *v < 60.0);

        let mut st = MountState {
            connected: true,
            name,
            driver_label: format!("Alpaca #{} @ {}", self.device, self.url_display),
            can_pulse_guide: can_pg,
            guide_rate_ra_as_s: gr_ra,
            guide_rate_dec_as_s: gr_dec,
            ..MountState::default()
        };
        let _ = self.poll_state(&mut st);
        Ok(st)
    }

    fn disconnect(&mut self) {
        let base = self.base();
        let _ = alpaca_req(
            &self.host,
            self.port,
            "PUT",
            &format!("{base}/connected"),
            "Connected=false",
        );
    }

    fn poll_state(&mut self, state: &mut MountState) -> Result<()> {
        let base = self.base();
        if let Ok(v) = alpaca_req(
            &self.host,
            self.port,
            "GET",
            &format!("{base}/rightascension"),
            "",
        ) {
            if let Some(f) = v.as_f64() {
                state.ra_hours = f;
            }
        }
        if let Ok(v) = alpaca_req(
            &self.host,
            self.port,
            "GET",
            &format!("{base}/declination"),
            "",
        ) {
            if let Some(f) = v.as_f64() {
                state.dec_deg = f;
            }
        }
        if let Ok(v) = alpaca_req(
            &self.host,
            self.port,
            "GET",
            &format!("{base}/siderealtime"),
            "",
        ) {
            if let Some(f) = v.as_f64() {
                state.sidereal_time_h = f;
            }
        }
        if let Ok(v) = alpaca_req(
            &self.host,
            self.port,
            "GET",
            &format!("{base}/sideofpier"),
            "",
        ) {
            if let Some(i) = v.as_i64() {
                state.side_of_pier = i as i32;
            }
        }
        if let Ok(v) = alpaca_req(&self.host, self.port, "GET", &format!("{base}/slewing"), "") {
            if let Some(b) = v.as_bool() {
                state.slewing = b;
            }
        }
        if let Ok(v) = alpaca_req(
            &self.host,
            self.port,
            "GET",
            &format!("{base}/tracking"),
            "",
        ) {
            if let Some(b) = v.as_bool() {
                state.tracking = b;
            }
        }
        if let Ok(v) = alpaca_req(&self.host, self.port, "GET", &format!("{base}/atpark"), "") {
            if let Some(b) = v.as_bool() {
                state.at_park = b;
            }
        }
        if let Ok(v) = alpaca_req(
            &self.host,
            self.port,
            "GET",
            &format!("{base}/ispulseguiding"),
            "",
        ) {
            if let Some(b) = v.as_bool() {
                state.is_pulse_guiding = b;
            }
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
        let path = format!("{}/pulseguide", self.base());
        if let Some(d) = ra_dir {
            if ra_ms > 0 {
                alpaca_req(
                    &self.host,
                    self.port,
                    "PUT",
                    &path,
                    &format!("Direction={d}&Duration={ra_ms}"),
                )?;
            }
        }
        if let Some(d) = dec_dir {
            if dec_ms > 0 {
                alpaca_req(
                    &self.host,
                    self.port,
                    "PUT",
                    &path,
                    &format!("Direction={d}&Duration={dec_ms}"),
                )?;
            }
        }
        Ok(())
    }

    fn slew_to(&mut self, ra_hours: f64, dec_deg: f64) -> Result<()> {
        let body = format!(
            "RightAscension={:.6}&Declination={:.6}",
            ra_hours.rem_euclid(24.0),
            dec_deg.clamp(-89.9, 89.9)
        );
        alpaca_req(
            &self.host,
            self.port,
            "PUT",
            &format!("{}/slewtocoordinatesasync", self.base()),
            &body,
        )?;
        Ok(())
    }

    fn slew_to_calibration_spot(&mut self, state: &MountState) -> Result<String> {
        let base = self.base();
        let lst = alpaca_req(
            &self.host,
            self.port,
            "GET",
            &format!("{base}/siderealtime"),
            "",
        )
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(state.sidereal_time_h);
        let target_ra = (lst + 0.25).rem_euclid(24.0);
        self.slew_to(target_ra, 0.0)?;
        Ok(crate::ui::i18n::l10n!(
            "Slewing to calibration position (RA {target_ra:.2}h, Dec 0.0°)...",
            "Fahre zur Kalibrier-Position (RA {target_ra:.2}h, Dec 0.0°)..."
        ))
    }

    fn trigger_meridian_flip(&mut self, state: &MountState) -> Result<()> {
        let next_pier = if state.side_of_pier == 0 { 1 } else { 0 };
        alpaca_req(
            &self.host,
            self.port,
            "PUT",
            &format!("{}/sideofpier", self.base()),
            &format!("SideOfPier={next_pier}"),
        )?;
        Ok(())
    }

    fn set_tracking(&mut self, on: bool) -> Result<()> {
        alpaca_req(
            &self.host,
            self.port,
            "PUT",
            &format!("{}/tracking", self.base()),
            if on {
                "Tracking=true"
            } else {
                "Tracking=false"
            },
        )?;
        Ok(())
    }

    fn abort_slew(&mut self) -> Result<()> {
        alpaca_req(
            &self.host,
            self.port,
            "PUT",
            &format!("{}/abortslew", self.base()),
            "",
        )?;
        Ok(())
    }
}

impl MountWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<MountCmd>();
        let (ev_tx, ev_rx) = mpsc::channel::<MountEvent>();

        thread::spawn(move || {
            // STA-COM-Initialisierung auf Windows für ASCOM COM Montierungen (EQMOD, GS Server, AM5, etc.)
            let _com_guard = crate::hardware::ascom_com::ComStaGuard::init();

            let mut backend: Option<Box<dyn MountBackend>> = None;
            let mut state = MountState::default();
            let mut last_poll = Instant::now() - Duration::from_secs(10);

            loop {
                while let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
                        MountCmd::Connect(target) => {
                            if let Some(mut old) = backend.take() {
                                old.disconnect();
                            }
                            let mut new_backend: Box<dyn MountBackend> = match target {
                                MountConnectTarget::Alpaca { url, device } => {
                                    Box::new(AlpacaMount::new(&url, device))
                                }
                                MountConnectTarget::AscomCom { prog_id } => {
                                    Box::new(AscomComMount::new(prog_id))
                                }
                                MountConnectTarget::Indi { host, port, device } => {
                                    Box::new(IndiMount::new(host, port, device))
                                }
                            };
                            match new_backend.connect() {
                                Ok(new_state) => {
                                    let name = new_state.name.clone();
                                    let drv = new_state.driver_label.clone();
                                    state = new_state;
                                    backend = Some(new_backend);
                                    last_poll = Instant::now();
                                    let _ = ev_tx.send(MountEvent::State(state.clone()));
                                    let _ = ev_tx.send(MountEvent::Status(format!(
                                        "{}: {name} ({drv})",
                                        crate::ui::i18n::t(
                                            "Mount connected",
                                            "Montierung verbunden"
                                        )
                                    )));
                                }
                                Err(e) => {
                                    state = MountState::default();
                                    let _ = ev_tx.send(MountEvent::State(state.clone()));
                                    let _ = ev_tx
                                        .send(MountEvent::Error(format!("Mount-Connect: {e:#}")));
                                }
                            }
                        }
                        MountCmd::Disconnect => {
                            if let Some(mut old) = backend.take() {
                                old.disconnect();
                            }
                            state = MountState::default();
                            let _ = ev_tx.send(MountEvent::State(state.clone()));
                        }
                        MountCmd::SlewTo { ra_hours, dec_deg } => {
                            if let Some(b) = backend.as_mut() {
                                match b.slew_to(ra_hours, dec_deg) {
                                    Ok(()) => {
                                        let _ = ev_tx.send(MountEvent::Status(format!(
                                            "{} RA {ra_hours:.2}h / Dec {dec_deg:+.1}°...",
                                            crate::ui::i18n::t("Slewing to", "Schwenke zu")
                                        )));
                                    }
                                    Err(e) => {
                                        let _ = ev_tx.send(MountEvent::Error(format!(
                                            "{}: {e:#}",
                                            crate::ui::i18n::t("Slew error", "Slew-Fehler")
                                        )));
                                    }
                                }
                            }
                        }
                        MountCmd::SlewToCalibrationSpot => {
                            if let Some(b) = backend.as_mut() {
                                match b.slew_to_calibration_spot(&state) {
                                    Ok(msg) => {
                                        let _ = ev_tx.send(MountEvent::Status(msg));
                                    }
                                    Err(e) => {
                                        let _ = ev_tx.send(MountEvent::Error(format!(
                                            "{}: {e:#}",
                                            crate::ui::i18n::t(
                                                "Calibration slew",
                                                "Kalibrier-Slew"
                                            )
                                        )));
                                    }
                                }
                            }
                        }
                        MountCmd::TriggerMeridianFlip => {
                            if let Some(b) = backend.as_mut() {
                                match b.trigger_meridian_flip(&state) {
                                    Ok(()) => {
                                        let _ = ev_tx.send(MountEvent::Status(
                                            crate::ui::i18n::t(
                                                "Meridian flip triggered...",
                                                "Meridian-Flip ausgelöst...",
                                            )
                                            .into(),
                                        ));
                                    }
                                    Err(e) => {
                                        let _ = ev_tx.send(MountEvent::Error(format!(
                                            "Meridian-Flip: {e:#}"
                                        )));
                                    }
                                }
                            }
                        }
                        MountCmd::SetTracking(on) => {
                            if let Some(b) = backend.as_mut() {
                                if let Err(e) = b.set_tracking(on) {
                                    let _ = ev_tx.send(MountEvent::Error(crate::ui::i18n::l10n!(
                                        "Tracking error: {e:#}",
                                        "Tracking-Fehler: {e:#}"
                                    )));
                                }
                            }
                        }
                        MountCmd::AbortSlew => {
                            if let Some(b) = backend.as_mut() {
                                if let Err(e) = b.abort_slew() {
                                    let _ = ev_tx.send(MountEvent::Error(crate::ui::i18n::l10n!(
                                        "Abort slew error: {e:#}",
                                        "Abort-Slew-Fehler: {e:#}"
                                    )));
                                }
                            }
                        }
                        MountCmd::PulseGuide {
                            ra_dir,
                            ra_ms,
                            dec_dir,
                            dec_ms,
                        } => {
                            if let Some(b) = backend.as_mut() {
                                if let Err(e) = b.pulse_guide(ra_dir, ra_ms, dec_dir, dec_ms) {
                                    let _ = ev_tx.send(MountEvent::Error(format!(
                                        "Mount-PulseGuide: {e:#}"
                                    )));
                                }
                            }
                        }
                    }
                }

                // Montierungs-Telemetrie @ 4 Hz abfragen
                if let Some(b) = backend.as_mut() {
                    if last_poll.elapsed() >= Duration::from_millis(250) {
                        last_poll = Instant::now();
                        let _ = b.poll_state(&mut state);
                        let _ = ev_tx.send(MountEvent::State(state.clone()));
                    }
                }

                thread::sleep(Duration::from_millis(15));
            }
        });

        Self {
            tx: cmd_tx,
            rx: ev_rx,
        }
    }
}
