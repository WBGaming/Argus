use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy)]
pub struct SettleParams {
    pub pixels: f64,
    pub time_s: f64,
    pub timeout_s: f64,
}

impl Default for SettleParams {
    fn default() -> Self {
        Self {
            pixels: 1.5,
            time_s: 8.0,
            timeout_s: 60.0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum NinaCmd {
    StartLoop,
    StartGuide {
        settle: Option<SettleParams>,
    },
    StopCapture,
    SetPaused(bool),
    Dither {
        pixels: f64,
        ra_only: bool,
        settle: Option<SettleParams>,
    },
}

#[derive(Debug, Clone)]
pub struct NinaSharedState {
    pub app_state: String, // "Stopped", "Looping", "Guiding", "Paused"
    pub connected: bool,
    pub paused: bool,
    pub pixel_scale: f64,
    pub frame_size: (usize, usize),
    pub exposure_ms: u32,
}

impl Default for NinaSharedState {
    fn default() -> Self {
        Self {
            app_state: "Stopped".into(),
            connected: false,
            paused: false,
            pixel_scale: 2.3001,
            frame_size: (1440, 1080),
            exposure_ms: 1000,
        }
    }
}

pub struct NinaBridge {
    pub rx: Receiver<NinaCmd>,
    pub state: Arc<Mutex<NinaSharedState>>,
    clients: Arc<Mutex<Vec<TcpStream>>>,
    pub port: u16,
    pub enabled: bool,
}

impl NinaBridge {
    pub fn start(port: u16) -> Self {
        let (tx, rx) = mpsc::channel::<NinaCmd>();
        let state = Arc::new(Mutex::new(NinaSharedState::default()));
        let clients: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));

        let state_bg = Arc::clone(&state);
        let clients_bg = Arc::clone(&clients);

        thread::spawn(move || {
            let Ok(listener) = TcpListener::bind(("0.0.0.0", port)) else {
                eprintln!("[N.I.N.A. Bridge] Port {port} bereits belegt (läuft PHD2 noch?).");
                return;
            };
            for stream in listener.incoming().flatten() {
                let _ = stream.set_nodelay(true);
                if let Ok(writer) = stream.try_clone() {
                    if let Ok(mut list) = clients_bg.lock() {
                        list.push(writer);
                    }
                }
                let st = Arc::clone(&state_bg);
                let cl = Arc::clone(&clients_bg);
                let tx_c = tx.clone();
                thread::spawn(move || handle_client(stream, st, cl, tx_c));
            }
        });

        Self {
            rx,
            state,
            clients,
            port,
            enabled: true,
        }
    }

    pub fn client_count(&self) -> usize {
        self.clients.lock().map(|c| c.len()).unwrap_or(0)
    }

    pub fn sync_state(
        &self,
        connected: bool,
        looping: bool,
        guiding: bool,
        paused: bool,
        pixel_scale: f64,
        frame_size: (usize, usize),
        exposure_s: f64,
    ) {
        let new_state = if !looping {
            "Stopped"
        } else if paused {
            "Paused"
        } else if guiding {
            "Guiding"
        } else {
            "Looping"
        };

        let mut changed = false;
        if let Ok(mut st) = self.state.lock() {
            if st.app_state != new_state {
                st.app_state = new_state.into();
                changed = true;
            }
            st.connected = connected;
            st.paused = paused;
            st.pixel_scale = pixel_scale;
            st.frame_size = frame_size;
            st.exposure_ms = (exposure_s * 1000.0).round() as u32;
        }

        if changed && self.enabled {
            self.broadcast_json(&json!({
                "Event": "AppState",
                "Timestamp": unix_ts(),
                "Host": "localhost",
                "Inst": 1,
                "State": new_state
            }));
        }
    }

    /// Sendet einen PHD2-kompatiblen GuideStep an N.I.N.A.
    /// Hinweis: N.I.N.A. erwartet RADistanceRaw/DECDistanceRaw in PIXELN (skaliert selbst via get_pixel_scale).
    pub fn publish_guide_step(
        &self,
        frame: u64,
        ra_arcsec: f32,
        dec_arcsec: f32,
        pulse_ra_ms: i32,
        pulse_dec_ms: i32,
        pixel_scale: f64,
        used_stars: usize,
    ) {
        if !self.enabled || self.client_count() == 0 {
            return;
        }
        let scale = pixel_scale.max(0.01);
        let ra_px = ra_arcsec as f64 / scale;
        let dec_px = dec_arcsec as f64 / scale;
        let avg_dist = ra_px.hypot(dec_px);

        let evt = json!({
            "Event": "GuideStep",
            "Timestamp": unix_ts(),
            "Host": "localhost",
            "Inst": 1,
            "Frame": frame,
            "Time": frame as f64,
            "Mount": "Argus",
            "dx": ra_px,
            "dy": dec_px,
            "RADistanceRaw": ra_px,
            "DECDistanceRaw": dec_px,
            "RADistanceGuide": ra_px,
            "DECDistanceGuide": dec_px,
            "RADuration": pulse_ra_ms.unsigned_abs(),
            "RADirection": if pulse_ra_ms >= 0 { "East" } else { "West" },
            "DECDuration": pulse_dec_ms.unsigned_abs(),
            "DECDirection": if pulse_dec_ms >= 0 { "North" } else { "South" },
            "StarMass": (used_stars as f64) * 1500.0,
            "SNR": 35.0 + (used_stars as f64),
            "HFD": 2.4,
            "AvgDist": avg_dist
        });
        self.broadcast_json(&evt);
    }

    pub fn broadcast_start_guiding(&self) {
        if !self.enabled {
            return;
        }
        self.broadcast_json(&json!({
            "Event": "StartGuiding",
            "Timestamp": unix_ts(),
            "Host": "localhost",
            "Inst": 1
        }));
    }

    pub fn broadcast_settle_begin(&self) {
        if !self.enabled {
            return;
        }
        self.broadcast_json(&json!({
            "Event": "SettleBegin",
            "Timestamp": unix_ts(),
            "Host": "localhost",
            "Inst": 1
        }));
    }

    pub fn broadcast_settling(
        &self,
        distance_px: f64,
        time_s: f64,
        settle_time_s: f64,
        star_locked: bool,
    ) {
        if !self.enabled || self.client_count() == 0 {
            return;
        }
        self.broadcast_json(&json!({
            "Event": "Settling",
            "Timestamp": unix_ts(),
            "Host": "localhost",
            "Inst": 1,
            "Distance": distance_px,
            "Time": time_s,
            "SettleTime": settle_time_s,
            "StarLocked": star_locked
        }));
    }

    pub fn broadcast_settle_done_status(
        &self,
        status: i32,
        error: Option<&str>,
        total_frames: u32,
        dropped_frames: u32,
    ) {
        if !self.enabled {
            return;
        }
        let mut evt = json!({
            "Event": "SettleDone",
            "Timestamp": unix_ts(),
            "Host": "localhost",
            "Inst": 1,
            "Status": status,
            "TotalFrames": total_frames,
            "DroppedFrames": dropped_frames
        });
        if let Some(err_msg) = error {
            evt["Error"] = json!(err_msg);
        }
        self.broadcast_json(&evt);
    }

    pub fn broadcast_settle_done(&self) {
        self.broadcast_settle_done_status(0, None, 1, 0);
    }

    pub fn broadcast_star_lost(&self, frame: u64, status: &str) {
        if !self.enabled || self.client_count() == 0 {
            return;
        }
        self.broadcast_json(&json!({
            "Event": "StarLost",
            "Timestamp": unix_ts(),
            "Host": "localhost",
            "Inst": 1,
            "Frame": frame,
            "Time": frame as f64,
            "StarMass": 0.0,
            "SNR": 0.0,
            "AvgDist": 0.0,
            "ErrorCode": 2,
            "Status": status
        }));
    }

    fn broadcast_json(&self, val: &Value) {
        let mut line = val.to_string();
        line.push_str("\r\n");
        let bytes = line.as_bytes();
        if let Ok(mut list) = self.clients.lock() {
            list.retain_mut(|s| s.write_all(bytes).is_ok());
        }
    }
}

fn unix_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

fn send_line(stream: &mut TcpStream, val: &Value) {
    let mut line = val.to_string();
    line.push_str("\r\n");
    let _ = stream.write_all(line.as_bytes());
}

fn handle_client(
    mut stream: TcpStream,
    state: Arc<Mutex<NinaSharedState>>,
    _clients: Arc<Mutex<Vec<TcpStream>>>,
    tx: Sender<NinaCmd>,
) {
    // 1) PHD2-Handshake direkt nach Connect
    send_line(
        &mut stream,
        &json!({
            "Event": "Version",
            "Timestamp": unix_ts(),
            "Host": "localhost",
            "Inst": 1,
            "PHDVersion": "2.6.13",
            "PHDSubver": "Argus",
            "OverlapSupport": true,
            "MsgVersion": 1
        }),
    );
    let init_state = state
        .lock()
        .map(|s| s.app_state.clone())
        .unwrap_or_else(|_| "Stopped".into());
    send_line(
        &mut stream,
        &json!({
            "Event": "AppState",
            "Timestamp": unix_ts(),
            "Host": "localhost",
            "Inst": 1,
            "State": init_state
        }),
    );

    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let reader = BufReader::new(reader_stream);

    for line in reader.lines().map_while(Result::ok) {
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = req.get("id").cloned().unwrap_or(json!(1));
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let st = state.lock().map(|s| s.clone()).unwrap_or_default();

        let result: Value = match method {
            "get_app_state" => json!(st.app_state),
            "get_connected" => json!(st.connected),
            "set_connected" => json!(0),
            "get_calibrated" => json!(true),
            "get_paused" => json!(st.paused),
            "set_paused" => {
                let p = req
                    .get("params")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(|b| b.as_bool())
                    .unwrap_or(false);
                let _ = tx.send(NinaCmd::SetPaused(p));
                json!(0)
            }
            "get_pixel_scale" => json!(st.pixel_scale),
            "get_camera_frame_size" => json!([st.frame_size.0, st.frame_size.1]),
            "get_exposure" => json!(st.exposure_ms),
            "get_profile" => json!({"id": 1, "name": "Argus AI Guider"}),
            "get_profiles" => json!([{"id": 1, "name": "Argus AI Guider"}]),
            "get_current_equipment" => json!({
                "camera": {"name": "Argus Alpaca Cam", "connected": st.connected},
                "mount": {"name": "Argus PulseGuide", "connected": st.connected}
            }),
            "loop" => {
                let _ = tx.send(NinaCmd::StartLoop);
                json!(0)
            }
            "find_star" => json!([st.frame_size.0 as f64 * 0.5, st.frame_size.1 as f64 * 0.5]),
            "guide" => {
                let settle = parse_settle_params(&req, 0);
                let _ = tx.send(NinaCmd::StartGuide { settle });
                json!(0)
            }
            "dither" => {
                let px = req
                    .get("params")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(|n| n.as_f64())
                    .or_else(|| {
                        req.get("params")
                            .and_then(|v| v.get("amount"))
                            .and_then(|n| n.as_f64())
                    })
                    .unwrap_or(5.0);
                let ra_only = req
                    .get("params")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.get(1))
                    .and_then(|b| b.as_bool())
                    .or_else(|| {
                        req.get("params")
                            .and_then(|v| v.get("raOnly"))
                            .and_then(|b| b.as_bool())
                    })
                    .unwrap_or(false);
                let settle = parse_settle_params(&req, 2);
                let _ = tx.send(NinaCmd::Dither {
                    pixels: px,
                    ra_only,
                    settle,
                });
                json!(0)
            }
            "stop_capture" => {
                let _ = tx.send(NinaCmd::StopCapture);
                send_line(
                    &mut stream,
                    &json!({"Event": "GuidingStopped", "Timestamp": unix_ts(), "Host": "localhost", "Inst": 1}),
                );
                json!(0)
            }
            _ => json!(0),
        };

        send_line(
            &mut stream,
            &json!({"jsonrpc": "2.0", "result": result, "id": id}),
        );
    }
}

fn parse_settle_params(req: &Value, array_idx: usize) -> Option<SettleParams> {
    let params = req.get("params")?;
    let settle_obj = params
        .get("settle")
        .or_else(|| params.as_array().and_then(|a| a.get(array_idx)))?;
    if !settle_obj.is_object() {
        return None;
    }
    let def = SettleParams::default();
    Some(SettleParams {
        pixels: settle_obj
            .get("pixels")
            .and_then(|v| v.as_f64())
            .unwrap_or(def.pixels)
            .clamp(0.1, 20.0),
        time_s: settle_obj
            .get("time")
            .and_then(|v| v.as_f64())
            .unwrap_or(def.time_s)
            .clamp(1.0, 120.0),
        timeout_s: settle_obj
            .get("timeout")
            .and_then(|v| v.as_f64())
            .unwrap_or(def.timeout_s)
            .clamp(5.0, 300.0),
    })
}