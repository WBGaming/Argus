use crate::hardware::ascom_com::{AscomComRotator, ComStaGuard};
use anyhow::{Context, Result, anyhow};
use reqwest::blocking::Client;
use serde::Deserialize;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotatorProtocol {
    None,
    Alpaca,
    AscomCom,
    Manual,
}

impl RotatorProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Alpaca => "alpaca",
            Self::AscomCom => "ascom_com",
            Self::Manual => "manual",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "alpaca" => Self::Alpaca,
            "ascom_com" | "ascom" | "com" => Self::AscomCom,
            "manual" => Self::Manual,
            _ => Self::None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => crate::ui::i18n::t("Disabled", "Aus"),
            Self::Alpaca => "ASCOM Alpaca",
            Self::AscomCom => "ASCOM COM (Windows)",
            Self::Manual => crate::ui::i18n::t("Manual Angle", "Manueller Winkel"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RotatorState {
    pub connected: bool,
    pub name: String,
    pub position_deg: f64,
    pub is_moving: bool,
}

impl Default for RotatorState {
    fn default() -> Self {
        Self {
            connected: false,
            name: String::new(),
            position_deg: 0.0,
            is_moving: false,
        }
    }
}

#[derive(Debug, Clone)]
pub enum RotatorConnectTarget {
    Alpaca { url: String, device: u32 },
    AscomCom { prog_id: String },
}

pub enum RotatorCmd {
    Connect(RotatorConnectTarget),
    Disconnect,
}

pub enum RotatorEvent {
    State(RotatorState),
    Disconnected,
    Error(String),
}

#[derive(Deserialize)]
struct AlpacaResp<T> {
    #[serde(rename = "Value")]
    value: Option<T>,
    #[serde(rename = "ErrorNumber")]
    error_number: i32,
    #[serde(rename = "ErrorMessage")]
    error_message: String,
}

struct AlpacaRotator {
    client: Client,
    base_url: String,
    device: u32,
    tx_id: u32,
}

impl AlpacaRotator {
    fn new(url: String, device: u32) -> Result<Self> {
        let client = Client::builder().timeout(Duration::from_secs(3)).build()?;
        Ok(Self {
            client,
            base_url: url.trim_end_matches('/').to_string(),
            device,
            tx_id: 1,
        })
    }

    fn next_tx(&mut self) -> u32 {
        let id = self.tx_id;
        self.tx_id = self.tx_id.wrapping_add(1).max(1);
        id
    }

    fn get_val<T: for<'de> Deserialize<'de>>(&mut self, endpoint: &str) -> Result<T> {
        let tx = self.next_tx();
        let url = format!(
            "{}/api/v1/rotator/{}/{endpoint}?ClientID=42&ClientTransactionID={tx}",
            self.base_url, self.device
        );
        let resp: AlpacaResp<T> = self
            .client
            .get(&url)
            .send()
            .with_context(|| format!("Alpaca Rotator GET {url}"))?
            .json()?;
        if resp.error_number != 0 {
            return Err(anyhow!(crate::ui::i18n::l10n!(
                "Alpaca rotator error {}: {}",
                "Alpaca Rotator Fehler {}: {}",
                resp.error_number,
                resp.error_message
            )));
        }
        resp.value.ok_or_else(|| {
            anyhow!(crate::ui::i18n::l10n!(
                "Alpaca rotator: missing value for {endpoint}",
                "Alpaca Rotator: fehlender Wert für {endpoint}",
                endpoint = endpoint,
            ))
        })
    }

    fn put_connected(&mut self, on: bool) -> Result<()> {
        let tx = self.next_tx();
        let url = format!("{}/api/v1/rotator/{}/connected", self.base_url, self.device);
        let _ = self
            .client
            .put(&url)
            .form(&[
                ("Connected", if on { "true" } else { "false" }),
                ("ClientID", "42"),
                ("ClientTransactionID", &tx.to_string()),
            ])
            .send()?;
        Ok(())
    }

    fn connect(&mut self) -> Result<(String, f64, bool)> {
        self.put_connected(true)?;
        let name: String = self
            .get_val("name")
            .unwrap_or_else(|_| format!("Alpaca Rotator #{}", self.device));
        let pos: f64 = self
            .get_val::<f64>("position")
            .unwrap_or(0.0)
            .rem_euclid(360.0);
        let moving: bool = self.get_val("ismoving").unwrap_or(false);
        Ok((name, pos, moving))
    }

    fn poll(&mut self) -> Result<(f64, bool)> {
        let pos: f64 = self.get_val::<f64>("position")?.rem_euclid(360.0);
        let moving: bool = self.get_val("ismoving").unwrap_or(false);
        Ok((pos, moving))
    }

    fn disconnect(&mut self) {
        let _ = self.put_connected(false);
    }
}

enum ActiveRotator {
    Alpaca(AlpacaRotator),
    AscomCom(AscomComRotator),
}

pub struct RotatorWorker {
    pub tx: Sender<RotatorCmd>,
    pub rx: Receiver<RotatorEvent>,
}

impl RotatorWorker {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<RotatorCmd>();
        let (ev_tx, ev_rx) = mpsc::channel::<RotatorEvent>();

        thread::spawn(move || {
            let _com_guard = ComStaGuard::init();
            let mut active: Option<ActiveRotator> = None;
            let mut state = RotatorState::default();
            let mut last_poll = Instant::now();

            loop {
                let wait = if active.is_some() {
                    Duration::from_millis(200)
                } else {
                    Duration::from_millis(400)
                };
                match cmd_rx.recv_timeout(wait) {
                    Ok(RotatorCmd::Connect(target)) => {
                        if let Some(mut old) = active.take() {
                            match &mut old {
                                ActiveRotator::Alpaca(a) => a.disconnect(),
                                ActiveRotator::AscomCom(c) => c.disconnect(),
                            }
                        }
                        let res = match target {
                            RotatorConnectTarget::Alpaca { url, device } => {
                                AlpacaRotator::new(url, device).and_then(|mut a| {
                                    let (name, pos, moving) = a.connect()?;
                                    Ok((ActiveRotator::Alpaca(a), name, pos, moving))
                                })
                            }
                            RotatorConnectTarget::AscomCom { prog_id } => {
                                let mut c = AscomComRotator::new(prog_id);
                                c.connect().map(|(name, pos, moving)| {
                                    (ActiveRotator::AscomCom(c), name, pos, moving)
                                })
                            }
                        };
                        match res {
                            Ok((rot, name, pos, moving)) => {
                                active = Some(rot);
                                state = RotatorState {
                                    connected: true,
                                    name,
                                    position_deg: pos,
                                    is_moving: moving,
                                };
                                last_poll = Instant::now();
                                let _ = ev_tx.send(RotatorEvent::State(state.clone()));
                            }
                            Err(e) => {
                                let _ = ev_tx.send(RotatorEvent::Error(format!("{e:#}")));
                            }
                        }
                    }
                    Ok(RotatorCmd::Disconnect) => {
                        if let Some(mut old) = active.take() {
                            match &mut old {
                                ActiveRotator::Alpaca(a) => a.disconnect(),
                                ActiveRotator::AscomCom(c) => c.disconnect(),
                            }
                        }
                        state = RotatorState::default();
                        let _ = ev_tx.send(RotatorEvent::Disconnected);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }

                if let Some(rot) = active.as_mut() {
                    if last_poll.elapsed() >= Duration::from_millis(900) {
                        last_poll = Instant::now();
                        let poll_res = match rot {
                            ActiveRotator::Alpaca(a) => a.poll(),
                            ActiveRotator::AscomCom(c) => c.poll(),
                        };
                        if let Ok((pos, moving)) = poll_res {
                            state.position_deg = pos;
                            state.is_moving = moving;
                            let _ = ev_tx.send(RotatorEvent::State(state.clone()));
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
