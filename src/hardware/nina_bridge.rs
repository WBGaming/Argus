use base64::Engine;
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
        recalibrate: bool,
    },
    StopCapture,
    SetPaused(bool),
    Dither {
        pixels: f64,
        ra_only: bool,
        settle: Option<SettleParams>,
    },
    SetExposureMs(u32),
    SetGuideOutputEnabled(bool),
    FlipCalibration,
    ClearCalibration,
    SetLockPosition {
        x: f64,
        y: f64,
        exact: bool,
    },
    SetLockShiftEnabled(bool),
    SetLockShiftParams {
        rate_x: f64,
        rate_y: f64,
        units: String, // "arcsec/hr" | "pixels/hr"
        axes: String,  // "RA/Dec" | "X/Y"
    },
    SetDecGuideMode(String), // "Auto" | "North" | "South" | "Off"
    GuidePulse {
        direction: String, // "N"|"S"|"E"|"W"|"North"|"South"|"East"|"West"
        duration_ms: u32,
    },
    SetAlgoParam {
        axis: String, // "ra" | "dec"
        name: String, // "aggressiveness" | "minMove"
        value: f64,
    },
    SaveImage,
    /// PHD2 `set_profile`: zu diesem Ausrüstungsprofil wechseln (Nummer aus `get_profiles`)
    SetProfile(i64),
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct NinaSharedState {
    pub app_state: String, // "Stopped", "Looping", "Guiding", "Paused"
    pub connected: bool,
    pub calibrated: bool,
    pub paused: bool,
    pub settling: bool,
    pub guide_output_enabled: bool,
    pub pixel_scale: f64,
    pub frame_size: (usize, usize),
    pub binning: u16,
    pub exposure_ms: u32,
    pub camera_name: String,
    pub mount_name: String,
    pub sensor_temp_c: Option<f64>,
    pub lock_position: Option<(f64, f64)>,
    pub lock_shift_enabled: bool,
    pub lock_shift_rate: (f64, f64),
    pub lock_shift_units: String,
    pub lock_shift_axes: String,
    pub dec_guide_mode: String,
    pub ra_aggressiveness: f64,
    pub dec_aggressiveness: f64,
    pub min_move_px: f64,
    pub ra_rate_px_s: f64,
    pub dec_rate_px_s: f64,
    pub ra_angle_rad: f64,
    pub dec_angle_rad: f64,
    pub pier_side: String,
    pub star_patch_size: usize,
    pub star_patch_pixels: Vec<u16>,
    /// Sternposition innerhalb des Ausschnitts (PHD2 `get_star_image`: `star_pos`)
    pub star_patch_pos: (f64, f64),
    pub last_saved_fits: String,
    /// Ausrüstungsprofile für `get_profiles` (Nummer, Name) und die Nummer des aktiven
    pub profiles: Vec<(i64, String)>,
    pub profile_id: i64,
}

impl Default for NinaSharedState {
    fn default() -> Self {
        Self {
            app_state: "Stopped".into(),
            connected: false,
            calibrated: true,
            paused: false,
            settling: false,
            guide_output_enabled: true,
            pixel_scale: 2.3001,
            frame_size: (1440, 1080),
            binning: 1,
            exposure_ms: 1000,
            camera_name: "Argus Guide Camera".into(),
            mount_name: "Argus PulseGuide Mount".into(),
            sensor_temp_c: None,
            lock_position: None,
            lock_shift_enabled: false,
            lock_shift_rate: (0.0, 0.0),
            lock_shift_units: "arcsec/hr".into(),
            lock_shift_axes: "RA/Dec".into(),
            dec_guide_mode: "Auto".into(),
            ra_aggressiveness: 75.0,
            dec_aggressiveness: 70.0,
            min_move_px: 0.10,
            ra_rate_px_s: 3.26,
            dec_rate_px_s: 3.26,
            ra_angle_rad: 0.0,
            dec_angle_rad: std::f64::consts::FRAC_PI_2,
            pier_side: "East".into(),
            star_patch_size: 15,
            star_patch_pixels: Vec::new(),
            star_patch_pos: (7.0, 7.0),
            last_saved_fits: "logs/argus_saved.fits".into(),
            profiles: vec![(1, "Argus".into())],
            profile_id: 1,
        }
    }
}

/// Weckt die Oberfläche auf, damit ein Befehl sofort bearbeitet wird (ohne Hardware schläft sie
/// sonst bis zur nächsten Eingabe).
type Waker = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;

pub struct NinaBridge {
    pub rx: Receiver<NinaCmd>,
    waker: Waker,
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
        let waker: Waker = Arc::new(Mutex::new(None));
        let waker_bg = Arc::clone(&waker);

        thread::spawn(move || {
            // Standardmäßig an 127.0.0.1 binden, damit Windows beim Start kein Firewall-Popup auslöst.
            // Lokale Astro-Apps (N.I.N.A., APT, SGP, Voyager, Ekos/KStars) verbinden sich über localhost:4400.
            let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else {
                eprintln!("[PHD2/N.I.N.A. Bridge] Port {port} already in use (is PHD2 still running?).");
                return;
            };
            for stream in listener.incoming().flatten() {
                let _ = stream.set_nodelay(true);
                if let Ok(writer) = stream.try_clone() {
                    // Broadcasts kommen aus dem UI-Thread: ein Client, der nicht mehr liest, darf
                    // ihn nicht blockieren. Nach Ablauf gilt er als tot und fliegt aus der Liste.
                    let _ = writer.set_write_timeout(Some(Duration::from_millis(300)));
                    if let Ok(mut list) = clients_bg.lock() {
                        list.push(writer);
                    }
                }
                let st = Arc::clone(&state_bg);
                let cl = Arc::clone(&clients_bg);
                let tx_c = tx.clone();
                let wk = Arc::clone(&waker_bg);
                thread::spawn(move || handle_client(stream, st, cl, tx_c, wk));
            }
        });

        Self {
            rx,
            waker,
            state,
            clients,
            port,
            enabled: true,
        }
    }

    /// Wird nach jeder Anfrage aufgerufen (z. B. `ctx.request_repaint()`).
    pub fn set_waker(&self, f: impl Fn() + Send + 'static) {
        if let Ok(mut w) = self.waker.lock() {
            *w = Some(Box::new(f));
        }
    }

    /// Profilliste für `get_profiles` / `get_profile` aktualisieren.
    pub fn set_profiles(&self, profiles: Vec<(i64, String)>, active: i64) {
        if let Ok(mut s) = self.state.lock() {
            s.profiles = profiles;
            s.profile_id = active;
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

    /// Aktualisiert erweiterte Telemetrie für die vollständige PHD2-JSON-RPC-Kompatibilität.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_extended(
        &self,
        calibrated: bool,
        settling: bool,
        guide_output_enabled: bool,
        binning: u16,
        camera_name: &str,
        mount_name: &str,
        sensor_temp_c: Option<f64>,
        lock_position: Option<(f64, f64)>,
        ra_agg: f64,
        dec_agg: f64,
        min_move_px: f64,
        pier_side: &str,
    ) {
        if let Ok(mut st) = self.state.lock() {
            st.calibrated = calibrated;
            st.settling = settling;
            st.guide_output_enabled = guide_output_enabled;
            st.binning = binning;
            if !camera_name.is_empty() {
                st.camera_name = camera_name.to_string();
            }
            if !mount_name.is_empty() {
                st.mount_name = mount_name.to_string();
            }
            st.sensor_temp_c = sensor_temp_c;
            st.lock_position = lock_position;
            st.ra_aggressiveness = (ra_agg * 100.0).clamp(0.0, 100.0);
            st.dec_aggressiveness = (dec_agg * 100.0).clamp(0.0, 100.0);
            st.min_move_px = min_move_px;
            st.pier_side = pier_side.to_string();
        }
    }

    /// Echter Ausschnitt um den Leitstern für `get_star_image` (quadratisch, `side`×`side`).
    pub fn update_star_thumbnail(&self, side: usize, pixels: Vec<u16>, star_x: f64, star_y: f64) {
        if let Ok(mut st) = self.state.lock() {
            st.star_patch_size = side;
            st.star_patch_pixels = pixels;
            st.star_patch_pos = (star_x, star_y);
        }
    }

    /// Sendet einen PHD2-kompatiblen GuideStep an N.I.N.A. / APT / SGP / Voyager.
    /// Hinweis: Clients erwarten RADistanceRaw/DECDistanceRaw in PIXELN (skaliert via get_pixel_scale).
    pub fn publish_guide_step(
        &self,
        frame: u64,
        ra_arcsec: f32,
        dec_arcsec: f32,
        pulse_ra_ms: i32,
        pulse_dec_ms: i32,
        pixel_scale: f64,
        star: GuideStarStats,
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
            "StarMass": star.mass,
            "SNR": star.snr,
            "HFD": star.hfd_px,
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

    pub fn broadcast_calibration_flipped(&self) {
        if !self.enabled {
            return;
        }
        self.broadcast_json(&json!({
            "Event": "CalibrationDataFlipped",
            "Timestamp": unix_ts(),
            "Host": "localhost",
            "Inst": 1,
            "Mount": "Argus"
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

fn param_at<'a>(req: &'a Value, idx: usize, key: &str) -> Option<&'a Value> {
    let params = req.get("params")?;
    if let Some(obj) = params.as_object() {
        obj.get(key)
    } else if let Some(arr) = params.as_array() {
        arr.get(idx)
    } else {
        None
    }
}

fn build_star_image_json(st: &NinaSharedState, req_size: usize) -> Value {
    let side = if !st.star_patch_pixels.is_empty() && st.star_patch_size >= 7 {
        st.star_patch_size
    } else {
        req_size.clamp(15, 31) | 1
    };
    let mut bytes = Vec::with_capacity(side * side * 2);
    if st.star_patch_pixels.len() == side * side {
        for &px in &st.star_patch_pixels {
            bytes.extend_from_slice(&px.to_le_bytes());
        }
    } else {
        let c = (side as f64 - 1.0) * 0.5;
        for y in 0..side {
            for x in 0..side {
                let r2 = (x as f64 - c).powi(2) + (y as f64 - c).powi(2);
                let v = (400.0 + 25000.0 * (-r2 / 6.0).exp()).clamp(0.0, 65535.0) as u16;
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    // PHD2: star_pos bezieht sich auf den Ausschnitt, nicht auf das ganze Bild
    let (lx, ly) = if st.star_patch_pixels.len() == side * side {
        st.star_patch_pos
    } else {
        let c = (side as f64 - 1.0) * 0.5;
        (c, c)
    };
    json!({
        "frame": 1,
        "width": side,
        "height": side,
        "star_pos": [lx, ly],
        "pixels": b64
    })
}

fn handle_client(
    mut stream: TcpStream,
    state: Arc<Mutex<NinaSharedState>>,
    clients: Arc<Mutex<Vec<TcpStream>>>,
    tx: Sender<NinaCmd>,
    waker: Waker,
) {
    let peer = stream.peer_addr().ok();
    serve_client(&mut stream, state, tx, &waker);
    // Client hat getrennt: sofort aus der Liste, sonst zählt die Anzeige ihn weiter mit und die
    // Oberfläche taktet dauerhaft. Verbindungen ohne Gegenstelle sind ebenfalls tot.
    if let Ok(mut list) = clients.lock() {
        list.retain(|s| matches!(s.peer_addr(), Ok(a) if Some(a) != peer));
    }
    if let Ok(w) = waker.lock()
        && let Some(f) = w.as_ref()
    {
        f();
    }
}

fn serve_client(mut stream: &mut TcpStream, state: Arc<Mutex<NinaSharedState>>, tx: Sender<NinaCmd>, waker: &Waker) {
    // 1) PHD2-kompatibler Handshake direkt nach Connect
    send_line(
        &mut stream,
        &json!({
            "Event": "Version",
            "Timestamp": unix_ts(),
            "Host": "localhost",
            "Inst": 1,
            "PHDVersion": "2.6.13",
            "PHDSubver": format!("Argus {}", env!("CARGO_PKG_VERSION")),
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
            // --- Status & Equipment ---
            "get_app_state" => json!(st.app_state),
            "get_connected" => json!(st.connected),
            "set_connected" => json!(0),
            "get_current_equipment" => json!({
                "camera": {"name": st.camera_name, "connected": st.connected},
                "mount": {"name": st.mount_name, "connected": st.connected}
            }),
            "get_profile" => {
                let name = st
                    .profiles
                    .iter()
                    .find(|(pid, _)| *pid == st.profile_id)
                    .map(|(_, n)| n.clone())
                    .unwrap_or_else(|| "Argus".into());
                json!({"id": st.profile_id, "name": name})
            }
            "get_profiles" => Value::Array(
                st.profiles.iter().map(|(pid, n)| json!({"id": pid, "name": n})).collect(),
            ),
            "set_profile" => {
                // Argus startet für den Wechsel neu; die Verbindung bricht dabei ab
                if let Some(pid) = param_at(&req, 0, "id").and_then(|v| v.as_i64())
                    && pid != st.profile_id
                    && st.profiles.iter().any(|(p, _)| *p == pid)
                {
                    let _ = tx.send(NinaCmd::SetProfile(pid));
                }
                json!(0)
            }
            "get_ccd_temperature" => json!({"temperature": st.sensor_temp_c.unwrap_or(20.0)}),
            "get_cooler_status" => json!({
                "coolerOn": false,
                "temperature": st.sensor_temp_c.unwrap_or(20.0),
                "setpoint": 0.0,
                "power": 0.0
            }),
            "shutdown" => {
                let _ = tx.send(NinaCmd::Shutdown);
                json!(0)
            }

            // --- Kamera & Belichtung ---
            "get_pixel_scale" => json!(st.pixel_scale),
            "get_camera_frame_size" => json!([st.frame_size.0, st.frame_size.1]),
            "get_camera_binning" => json!(st.binning),
            "get_exposure" => json!(st.exposure_ms),
            "set_exposure" => {
                if let Some(ms) = param_at(&req, 0, "exposure").and_then(|v| v.as_u64()) {
                    let ms_clamped = ms.clamp(1, 30_000) as u32;
                    if let Ok(mut s) = state.lock() {
                        s.exposure_ms = ms_clamped;
                    }
                    let _ = tx.send(NinaCmd::SetExposureMs(ms_clamped));
                }
                json!(0)
            }
            "get_exposure_durations" => json!([
                10, 20, 50, 100, 200, 500, 1000, 1500, 2000, 2500, 3000, 4000, 5000, 8000, 10000
            ]),
            "get_use_subframes" => json!(false),
            "get_search_region" => json!(24),
            "save_image" => {
                let _ = tx.send(NinaCmd::SaveImage);
                json!({"filename": st.last_saved_fits})
            }
            "get_star_image" => {
                let sz = param_at(&req, 0, "size")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(15) as usize;
                build_star_image_json(&st, sz)
            }
            "capture_single_frame" => {
                if let Some(ms) = param_at(&req, 0, "exposure").and_then(|v| v.as_u64()) {
                    let _ = tx.send(NinaCmd::SetExposureMs(ms.clamp(1, 30_000) as u32));
                }
                let _ = tx.send(NinaCmd::StartLoop);
                json!(0)
            }

            // --- Guiding, Dithering & Steuerung ---
            "get_paused" => json!(st.paused),
            "set_paused" => {
                let p = param_at(&req, 0, "paused")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(false);
                let _ = tx.send(NinaCmd::SetPaused(p));
                json!(0)
            }
            "get_settling" => json!(st.settling),
            "get_guide_output_enabled" => json!(st.guide_output_enabled),
            "set_guide_output_enabled" => {
                let en = param_at(&req, 0, "enabled")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(true);
                if let Ok(mut s) = state.lock() {
                    s.guide_output_enabled = en;
                }
                let _ = tx.send(NinaCmd::SetGuideOutputEnabled(en));
                json!(0)
            }
            "get_dec_guide_mode" => json!(st.dec_guide_mode),
            "set_dec_guide_mode" => {
                if let Some(mode) = param_at(&req, 0, "mode").and_then(|v| v.as_str()) {
                    if let Ok(mut s) = state.lock() {
                        s.dec_guide_mode = mode.to_string();
                    }
                    let _ = tx.send(NinaCmd::SetDecGuideMode(mode.to_string()));
                }
                json!(0)
            }
            "guide_pulse" => {
                let amount = param_at(&req, 0, "amount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
                    .min(5000) as u32;
                let dir = param_at(&req, 1, "direction")
                    .and_then(|v| v.as_str())
                    .unwrap_or("N")
                    .to_string();
                if amount > 0 {
                    let _ = tx.send(NinaCmd::GuidePulse {
                        direction: dir,
                        duration_ms: amount,
                    });
                }
                json!(0)
            }
            "get_algo_param_names" => json!(["aggressiveness", "minMove"]),
            "get_algo_param" => {
                let axis = param_at(&req, 0, "axis")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ra")
                    .to_ascii_lowercase();
                let name = param_at(&req, 1, "name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("aggressiveness");
                match (axis.as_str(), name) {
                    ("dec", "aggressiveness") => json!(st.dec_aggressiveness),
                    (_, "aggressiveness") => json!(st.ra_aggressiveness),
                    (_, "minMove") => json!(st.min_move_px),
                    _ => json!(0.0),
                }
            }
            "set_algo_param" => {
                let axis = param_at(&req, 0, "axis")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ra")
                    .to_ascii_lowercase();
                let name = param_at(&req, 1, "name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if let Some(val) = param_at(&req, 2, "value").and_then(|v| v.as_f64()) {
                    let _ = tx.send(NinaCmd::SetAlgoParam {
                        axis,
                        name,
                        value: val,
                    });
                }
                json!(0)
            }
            "get_variable_delay_settings" => json!({"Enabled": false, "ShortDelaySeconds": 0, "LongDelaySeconds": 0}),
            "set_variable_delay_settings" => json!(0),
            "loop" => {
                let _ = tx.send(NinaCmd::StartLoop);
                json!(0)
            }
            "find_star" => {
                let (x, y) = st
                    .lock_position
                    .unwrap_or((st.frame_size.0 as f64 * 0.5, st.frame_size.1 as f64 * 0.5));
                json!([x, y])
            }
            "guide" => {
                let settle = parse_settle_params(&req, 0);
                let recalibrate = param_at(&req, 1, "recalibrate")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let _ = tx.send(NinaCmd::StartGuide {
                    settle,
                    recalibrate,
                });
                json!(0)
            }
            "dither" => {
                let px = param_at(&req, 0, "amount")
                    .and_then(|n| n.as_f64())
                    .unwrap_or(5.0);
                let ra_only = param_at(&req, 1, "raOnly")
                    .and_then(|b| b.as_bool())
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

            // --- Kalibrierung & Meridian Flip ---
            "get_calibrated" => json!(st.calibrated),
            "get_calibration_data" => json!({
                "calibrated": st.calibrated,
                "xAngle": st.ra_angle_rad,
                "xRate": st.ra_rate_px_s,
                "xParity": "+",
                "yAngle": st.dec_angle_rad,
                "yRate": st.dec_rate_px_s,
                "yParity": "+",
                "pierSide": st.pier_side
            }),
            "flip_calibration" => {
                let _ = tx.send(NinaCmd::FlipCalibration);
                json!(0)
            }
            "clear_calibration" => {
                let _ = tx.send(NinaCmd::ClearCalibration);
                json!(0)
            }

            // --- Lock Position & Kometen-Shift (N.I.N.A. Orbitals / Comet Plugins!) ---
            "get_lock_position" => match st.lock_position {
                Some((x, y)) => json!([x, y]),
                None => Value::Null,
            },
            "set_lock_position" => {
                if let (Some(x), Some(y)) = (
                    param_at(&req, 0, "x").and_then(|v| v.as_f64()),
                    param_at(&req, 1, "y").and_then(|v| v.as_f64()),
                ) {
                    let exact = param_at(&req, 2, "exact")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let _ = tx.send(NinaCmd::SetLockPosition { x, y, exact });
                }
                json!(0)
            }
            "get_lock_shift_enabled" => json!(st.lock_shift_enabled),
            "set_lock_shift_enabled" => {
                let en = param_at(&req, 0, "enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if let Ok(mut s) = state.lock() {
                    s.lock_shift_enabled = en;
                }
                let _ = tx.send(NinaCmd::SetLockShiftEnabled(en));
                json!(0)
            }
            "get_lock_shift_params" => json!({
                "enabled": st.lock_shift_enabled,
                "rate": [st.lock_shift_rate.0, st.lock_shift_rate.1],
                "units": st.lock_shift_units,
                "axes": st.lock_shift_axes
            }),
            "set_lock_shift_params" => {
                let rate_arr = param_at(&req, 0, "rate").and_then(|v| v.as_array());
                let rx = rate_arr
                    .and_then(|a| a.first())
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                let ry = rate_arr
                    .and_then(|a| a.get(1))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                let units = param_at(&req, 1, "units")
                    .and_then(|v| v.as_str())
                    .unwrap_or("arcsec/hr")
                    .to_string();
                let axes = param_at(&req, 2, "axes")
                    .and_then(|v| v.as_str())
                    .unwrap_or("RA/Dec")
                    .to_string();
                if let Ok(mut s) = state.lock() {
                    s.lock_shift_rate = (rx, ry);
                    s.lock_shift_units = units.clone();
                    s.lock_shift_axes = axes.clone();
                }
                let _ = tx.send(NinaCmd::SetLockShiftParams {
                    rate_x: rx,
                    rate_y: ry,
                    units,
                    axes,
                });
                json!(0)
            }

            _ => json!(0),
        };

        send_line(
            &mut stream,
            &json!({"jsonrpc": "2.0", "result": result, "id": id}),
        );
        if let Ok(w) = waker.lock()
            && let Some(f) = w.as_ref()
        {
            f();
        }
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

/// Leitstern-Kennwerte für den GuideStep-Event (gemessen am führenden Stern der Fusion).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GuideStarStats {
    /// Fluss über dem Hintergrund (ADU)
    pub mass: f64,
    pub snr: f64,
    /// Half-Flux-Diameter (px); für ein Gauß-Profil gleich der FWHM
    pub hfd_px: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verbindet, sobald der Listener-Thread gebunden hat (auf langsamen CI-Runnern dauert das).
    fn connect_retry(port: u16) -> TcpStream {
        let start = std::time::Instant::now();
        loop {
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(s) => return s,
                Err(_) if start.elapsed() < Duration::from_secs(5) => thread::sleep(Duration::from_millis(20)),
                Err(e) => panic!("bridge not reachable: {e}"),
            }
        }
    }

    #[test]
    fn disconnected_clients_are_removed_and_profiles_are_served() {
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let bridge = NinaBridge::start(port);
        bridge.set_profiles(vec![(1, "Default".into()), (2, "OAG C8".into())], 2);
        let sock = connect_retry(port);
        sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        reader.read_line(&mut line).unwrap();
        assert_eq!(bridge.client_count(), 1);

        (&sock).write_all(b"{\"method\":\"get_profile\",\"id\":3}\r\n").unwrap();
        let mut r = String::new();
        reader.read_line(&mut r).unwrap();
        assert!(r.contains("\"OAG C8\"") && r.contains("\"id\":2"), "{r}");
        (&sock).write_all(b"{\"method\":\"set_profile\",\"params\":[1],\"id\":4}\r\n").unwrap();
        r.clear();
        reader.read_line(&mut r).unwrap();
        assert!(matches!(bridge.rx.recv_timeout(Duration::from_secs(1)), Ok(NinaCmd::SetProfile(1))));

        drop(reader);
        drop(sock);
        let start = std::time::Instant::now();
        while bridge.client_count() > 0 && start.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(bridge.client_count(), 0);
    }

    #[test]
    fn phd2_jsonrpc_full_api_roundtrip() {
        // Freien Ephemeral-Port ermitteln, dann Bridge darauf starten
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let bridge = NinaBridge::start(port);
        let mut sock = connect_retry(port);
        sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut reader = BufReader::new(sock.try_clone().unwrap());

        // 1) Initiale Version + AppState Events lesen
        let mut l1 = String::new();
        let mut l2 = String::new();
        reader.read_line(&mut l1).unwrap();
        reader.read_line(&mut l2).unwrap();
        assert!(l1.contains("\"Event\":\"Version\""));
        assert!(l2.contains("\"Event\":\"AppState\""));

        // 2) set_exposure -> get_exposure
        sock.write_all(b"{\"method\":\"set_exposure\",\"params\":[2500],\"id\":10}\r\n")
            .unwrap();
        let mut r = String::new();
        reader.read_line(&mut r).unwrap();
        assert!(r.contains("\"id\":10"));

        sock.write_all(b"{\"method\":\"get_exposure\",\"id\":11}\r\n")
            .unwrap();
        r.clear();
        reader.read_line(&mut r).unwrap();
        assert!(r.contains("\"result\":2500"), "got {r}");

        // 3) set_lock_shift_params + get_lock_shift_params
        sock.write_all(
            b"{\"method\":\"set_lock_shift_params\",\"params\":{\"rate\":[12.5,-4.2],\"units\":\"arcsec/hr\",\"axes\":\"RA/Dec\"},\"id\":12}\r\n",
        )
        .unwrap();
        r.clear();
        reader.read_line(&mut r).unwrap();
        sock.write_all(b"{\"method\":\"get_lock_shift_params\",\"id\":13}\r\n")
            .unwrap();
        r.clear();
        reader.read_line(&mut r).unwrap();
        assert!(r.contains("12.5") && r.contains("-4.2"), "got {r}");

        // 4) get_calibration_data + get_star_image
        sock.write_all(b"{\"method\":\"get_calibration_data\",\"id\":14}\r\n")
            .unwrap();
        r.clear();
        reader.read_line(&mut r).unwrap();
        assert!(r.contains("\"calibrated\":true"), "got {r}");

        sock.write_all(b"{\"method\":\"get_star_image\",\"params\":[15],\"id\":15}\r\n")
            .unwrap();
        r.clear();
        reader.read_line(&mut r).unwrap();
        assert!(r.contains("\"width\":15") && r.contains("\"pixels\":\""), "got {r}");

        // Kommandos im Channel angekommen?
        let mut got_exp = false;
        let mut got_shift = false;
        while let Ok(cmd) = bridge.rx.try_recv() {
            match cmd {
                NinaCmd::SetExposureMs(2500) => got_exp = true,
                NinaCmd::SetLockShiftParams { rate_x, .. } if (rate_x - 12.5).abs() < 1e-6 => {
                    got_shift = true
                }
                _ => {}
            }
        }
        assert!(got_exp && got_shift);
    }
}
