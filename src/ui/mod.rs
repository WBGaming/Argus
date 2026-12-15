pub mod eye_icon;
pub mod graphs;
pub mod i18n;
pub mod settings;
pub mod viewport;
pub mod wizard;

use crate::calibration::darks::{
    DarkCaptureMethod, DarkFeedResult, SensorDarkCalibrator, build_exposure_schedule,
};
use crate::cloud::{
    CloudHubState, LocalModelStatus, TrainingCollector, check_local_model_status,
    spawn_download_models, spawn_fetch_manifest, spawn_upload_training_samples,
};
use crate::config::AppConfig;
use crate::control::corrector::{CorrectorInput, NeuralCorrector, TemporalMode};
use crate::control::guidelog::{GuideLogHeader, GuideLogStep, Phd2GuideLogger};
use crate::control::kalman::{DecGuideMode, GuideController};
use crate::control::ppec::{AdaptivePpec, MountProfile, PostSlewPeMode};
use crate::hardware::alpaca::{CameraCmd, CameraEvent, CameraWorker};
use crate::hardware::nina_bridge::{NinaBridge, NinaCmd, SettleParams};
use crate::hardware::rotator::{
    RotatorCmd, RotatorConnectTarget, RotatorEvent, RotatorProtocol, RotatorState, RotatorWorker,
};
use crate::hardware::telescope::{MountCmd, MountEvent, MountState, MountWorker};
use crate::hardware::{
    CameraConnectTarget, CameraFrame, CameraInfo, CameraProtocol, DiscoveryCmd, DiscoveryEvent,
    DiscoveryReport, HardwareDiscoveryWorker, MountConnectTarget, MountProtocol,
};
use crate::orchestrator::fusion::StarOrchestrator;
use crate::orchestrator::hive::FusionMode;
use crate::ui::eye_icon::{ArgusEyeController, EyeMode};
use crate::ui::graphs::GuidingGraphPanel;
use crate::ui::i18n::{UiLanguage, is_de, set_language, t};
use crate::ui::viewport::{LiveViewport, ViewportClick};
use crate::ui::wizard::{CalibMatrix, CalibrationWizard, WizardPhase};
use crate::vision::detector::{DetectedStar, detect_stars};
use crate::vision::model_manager::ModelManager;
use crate::vision::v3_finetune::{
    V3FinetuneWorker, V3OpticsSpec, detect_v3_flash_arch, find_cached_specialized,
    specialized_model_id,
};
use eframe::egui;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(PartialEq, Eq)]
enum ActiveTab {
    LiveViewport,
    Hardware,
    AiEngine,
    Wizard,
    Benchmark,
    PulseLog,
}

#[derive(Clone)]
struct PulseLogEntry {
    ts: String,
    source: &'static str,
    ra_dir: Option<u8>,
    ra_ms: u32,
    dec_dir: Option<u8>,
    dec_ms: u32,
    note: String,
}

fn format_clock_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let s = secs % 60;
    let m = (secs / 60) % 60;
    let h = (secs / 3600) % 24;
    format!("{h:02}:{m:02}:{s:02}")
}

/// Schreibt eine zeitgestempelte Zeile in `logs/argus_session.log` (für Beta-Fehleranalyse & Watchdogs).
fn append_session_log(level: &str, msg: &str) {
    use std::io::Write;
    let _ = std::fs::create_dir_all("logs");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("logs/argus_session.log")
    {
        let ts = format_clock_hms();
        let _ = writeln!(f, "[{ts}] [{level}] {msg}");
    }
}

/// Schreibt einen standardkonformen 16-Bit-FITS-Diagnose-Frame (`BITPIX=16`, `BZERO=32768`, 2880-Byte-Blöcke).
fn write_u16_fits(path: &std::path::Path, frame: &CameraFrame) -> std::io::Result<()> {
    let mut header = Vec::<u8>::with_capacity(2880);
    let mut push_card = |card: String| {
        let mut bytes = card.into_bytes();
        bytes.truncate(80);
        bytes.resize(80, b' ');
        header.extend_from_slice(&bytes);
    };
    push_card(format!("{:<8}= {:>20}", "SIMPLE", "T"));
    push_card(format!("{:<8}= {:>20}", "BITPIX", 16));
    push_card(format!("{:<8}= {:>20}", "NAXIS", 2));
    push_card(format!("{:<8}= {:>20}", "NAXIS1", frame.width));
    push_card(format!("{:<8}= {:>20}", "NAXIS2", frame.height));
    push_card(format!("{:<8}= {:>20}", "BZERO", 32768));
    push_card(format!("{:<8}= {:>20}", "BSCALE", 1));
    push_card(format!("{:<8}= {:>20.4}", "EXPTIME", frame.exposure_s));
    push_card(format!("{:<8}= {:>20}", "FRAMEID", frame.frame_id));
    push_card(format!("{:<8}= '{:<18}'", "CREATOR", "ARGUS-DIAG"));
    push_card("END".to_string());
    let pad_h = (2880 - (header.len() % 2880)) % 2880;
    header.resize(header.len() + pad_h, b' ');

    let data_bytes_len = frame.pixels.len() * 2;
    let pad_d = (2880 - (data_bytes_len % 2880)) % 2880;
    let mut out = Vec::with_capacity(header.len() + data_bytes_len + pad_d);
    out.extend_from_slice(&header);
    for &px in &frame.pixels {
        let signed = px.wrapping_sub(32768) as i16;
        out.extend_from_slice(&signed.to_be_bytes());
    }
    out.resize(out.len() + pad_d, 0u8);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, out)
}

/// Berechnet die nächste optimale Belichtungszeit für Fast-Track Auto-Exposure (mit Dark-Library-Snap).
fn select_auto_exposure_step(
    current_s: f64,
    min_s: f64,
    max_s: f64,
    target_snr: f32,
    med_stars: usize,
    med_snr: f32,
    dark_exposures_s: &[f64],
) -> Option<(f64, bool)> {
    let lo = min_s.clamp(0.05, 5.0);
    let hi = max_s.clamp(lo, 5.0);

    // 1) Stufenliste bauen: bevorzugt exakte Dark-Library-Stufen in [lo, hi] (Dark-Snap!)
    let mut dark_tiers: Vec<f64> = dark_exposures_s
        .iter()
        .copied()
        .filter(|&e| e >= lo - 0.01 && e <= hi + 0.01)
        .collect();
    dark_tiers.sort_by(|a, b| a.total_cmp(b));
    dark_tiers.dedup_by(|a, b| (*a - *b).abs() < 0.02);

    let (tiers, snapped_dark) = if dark_tiers.len() >= 2 {
        (dark_tiers, true)
    } else {
        const STD_STEPS: &[f64] = &[0.2, 0.3, 0.5, 0.8, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0];
        let mut std_t: Vec<f64> = STD_STEPS
            .iter()
            .copied()
            .filter(|&e| e >= lo - 1e-3 && e <= hi + 1e-3)
            .collect();
        if std_t.is_empty() {
            std_t.push(lo);
            if (hi - lo).abs() > 0.02 {
                std_t.push(hi);
            }
        }
        (std_t, false)
    };

    // Aktuellen nächstgelegenen Index bestimmen
    let mut cur_idx = 0usize;
    let mut best_diff = f64::MAX;
    for (i, &t) in tiers.iter().enumerate() {
        let d = (t - current_s).abs();
        if d < best_diff {
            best_diff = d;
            cur_idx = i;
        }
    }

    // Hysterese gegen Pendeln:
    // - Zu schwach / zu wenige Sterne -> 1 Stufe hoch
    // - Reichlich helle Sterne -> 1 Stufe runter (schnellere Guiding-Kadenz!)
    let next_idx = if med_stars < 4 || med_snr < target_snr * 0.72 {
        (cur_idx + 1).min(tiers.len() - 1)
    } else if med_stars >= 8 && med_snr > target_snr * 1.65 {
        cur_idx.saturating_sub(1)
    } else {
        cur_idx
    };

    let next_s = tiers[next_idx];
    if (next_s - current_s).abs() >= 0.03 {
        Some((next_s, snapped_dark))
    } else {
        None
    }
}

fn format_pulse_dir(dir: Option<u8>, ms: u32) -> String {
    match (dir, ms) {
        (Some(0), m) if m > 0 => format!("{} {m} ms", t("North", "Nord")),
        (Some(1), m) if m > 0 => format!("{} {m} ms", t("South", "Süd")),
        (Some(2), m) if m > 0 => format!("{} {m} ms", t("East", "Ost")),
        (Some(3), m) if m > 0 => format!("West {m} ms"),
        _ => "—".into(),
    }
}

struct SettlingState {
    params: SettleParams,
    started_at: Instant,
    in_range_since: Option<Instant>,
    total_frames: u32,
    dropped_frames: u32,
    last_dist_px: f64,
}

#[derive(Debug, Clone)]
struct LocalStarMetrics {
    cx: f32,
    cy: f32,
    peak_adu: f32,
    sat_ratio: f32,
    bg_adu: f32,
    bg_noise: f32,
    snr: f32,
    fwhm_px: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StarVerdict {
    Recommended,
    Marginal,
    NotRecommended,
}

#[derive(Debug, Clone)]
struct StarCandidateScan {
    cx: f32,
    cy: f32,
    target_frames: usize,
    samples: Vec<LocalStarMetrics>,
    done: bool,
    verdict: StarVerdict,
    reason: String,
    mean_snr: f32,
    mean_fwhm_px: f32,
    jitter_px: f32,
    max_sat: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CometPhase {
    Measuring,
    VectorLocked,
}

#[derive(Debug, Clone)]
struct CometVectorTracker {
    phase: CometPhase,
    /// Aktuelle Position des Kometen auf dem Sensor (während der Messphase nachgeführt)
    pos_x: f32,
    pos_y: f32,
    started_at: Instant,
    measure_duration_s: f64,
    /// Falls beim Messen kein Guiding aktiv ist: Referenz-Anker umliegender Sterne für Mesh-Subtraktion
    bg_anchors: Vec<(f32, f32)>,
    /// Samples: (t_s, x_rel_to_mesh_px, y_rel_to_mesh_px)
    samples: Vec<(f64, f64, f64)>,
    /// Gefitteter konstanter Geschwindigkeitsvektor im Sensor-System (px/s)
    vx_px_s: f64,
    vy_px_s: f64,
    /// Gefitteter konstanter Geschwindigkeitsvektor in Montierungs-Koordinaten ("/min)
    ra_as_min: f64,
    dec_as_min: f64,
    /// Lineare Regressions-Güte R² (0.0 .. 1.0)
    r2: f64,
}

/// Proaktiver Hintergrund-Objekt-Track für die automatische Erkennung von einfliegenden Kometen / Asteroiden (`△`).
#[derive(Debug, Clone)]
struct SkyObjectTrack {
    x: f32,
    y: f32,
    last_seen: Instant,
    missed_frames: u8,
    /// (t_s_since_master, x_rel_to_mesh, y_rel_to_mesh)
    samples: VecDeque<(f64, f64, f64)>,
    vx_px_s: f64,
    vy_px_s: f64,
    r2: f64,
    confirmed_drifter: bool,
    announced: bool,
}

/// Lineare Regression auf 2D-Zeitreihe `(t_s, x, y)` -> `(vx, vy, r2_combined)`.
fn fit_linear_velocity_2d(samples: &[(f64, f64, f64)]) -> Option<(f64, f64, f64)> {
    if samples.len() < 4 {
        return None;
    }
    let n = samples.len() as f64;
    let mt = samples.iter().map(|s| s.0).sum::<f64>() / n;
    let mx = samples.iter().map(|s| s.1).sum::<f64>() / n;
    let my = samples.iter().map(|s| s.2).sum::<f64>() / n;
    let mut var_t = 0.0;
    let mut cov_tx = 0.0;
    let mut cov_ty = 0.0;
    for &(t, x, y) in samples {
        let dt = t - mt;
        var_t += dt * dt;
        cov_tx += dt * (x - mx);
        cov_ty += dt * (y - my);
    }
    if var_t < 1e-3 {
        return None;
    }
    let vx = cov_tx / var_t;
    let vy = cov_ty / var_t;

    let mut ss_tot = 0.0;
    let mut ss_res = 0.0;
    for &(t, x, y) in samples {
        let dt = t - mt;
        let px = mx + vx * dt;
        let py = my + vy * dt;
        ss_tot += (x - mx).powi(2) + (y - my).powi(2);
        ss_res += (x - px).powi(2) + (y - py).powi(2);
    }
    let r2 = if ss_tot > 1e-6 {
        (1.0 - ss_res / ss_tot).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some((vx, vy, r2))
}

/// Vermisst einen einzelnen Stern (oder eine beliebige Klick-Position) direkt im Live-Frame.
/// Sucht im ±7px-Fenster das lokale Maximum, berechnet Hintergrund/MAD, SNR, Schwerpunkt & FWHM.
fn measure_local_star(frame: &CameraFrame, hint_x: f32, hint_y: f32) -> LocalStarMetrics {
    let w = frame.width as isize;
    let h = frame.height as isize;
    let hx = hint_x.round() as isize;
    let hy = hint_y.round() as isize;

    // 1) Lokales Maximum im ±7px Suchradius finden (fängt kleine Sterne punktgenau ein)
    let mut best_x = hx.clamp(1, (w - 2).max(1));
    let mut best_y = hy.clamp(1, (h - 2).max(1));
    let mut best_v = 0.0_f32;
    for dy in -7..=7 {
        let yy = hy + dy;
        if yy < 2 || yy >= h - 2 {
            continue;
        }
        let row = (yy as usize) * frame.width;
        for dx in -7..=7 {
            let xx = hx + dx;
            if xx < 2 || xx >= w - 2 {
                continue;
            }
            let v = frame.pixels[row + xx as usize] as f32;
            if v > best_v {
                best_v = v;
                best_x = xx;
                best_y = yy;
            }
        }
    }

    // 2) Hintergrund-Median & MAD-Rauschen im Ring r = 8..13 px
    let mut ring = Vec::with_capacity(256);
    for dy in -13..=13isize {
        let yy = best_y + dy;
        if yy < 0 || yy >= h {
            continue;
        }
        let row = (yy as usize) * frame.width;
        for dx in -13..=13isize {
            let r2 = dx * dx + dy * dy;
            if !(64..=169).contains(&r2) {
                continue;
            }
            let xx = best_x + dx;
            if xx < 0 || xx >= w {
                continue;
            }
            ring.push(frame.pixels[row + xx as usize] as f32);
        }
    }
    let (bg_adu, bg_noise) = if ring.is_empty() {
        (0.0, 5.0)
    } else {
        ring.sort_unstable_by(|a, b| a.total_cmp(b));
        let med = ring[ring.len() / 2];
        let mut dev: Vec<f32> = ring.iter().map(|&v| (v - med).abs()).collect();
        dev.sort_unstable_by(|a, b| a.total_cmp(b));
        let mad = (dev[dev.len() / 2] * 1.4826).max(1.5);
        (med, mad)
    };

    // 3) Fluss-gewichteter Schwerpunkt & 2. Moment (FWHM) im 5px-Kern
    let mut sum_w = 0.0_f64;
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    for dy in -5..=5isize {
        let yy = best_y + dy;
        if yy < 0 || yy >= h {
            continue;
        }
        let row = (yy as usize) * frame.width;
        for dx in -5..=5isize {
            let xx = best_x + dx;
            if xx < 0 || xx >= w {
                continue;
            }
            let flx = (frame.pixels[row + xx as usize] as f32 - bg_adu - 1.5 * bg_noise).max(0.0) as f64;
            sum_w += flx;
            sum_x += flx * (xx as f64);
            sum_y += flx * (yy as f64);
        }
    }
    let (cx, cy) = if sum_w > 1.0 {
        ((sum_x / sum_w) as f32, (sum_y / sum_w) as f32)
    } else {
        (best_x as f32, best_y as f32)
    };

    let mut m_rr = 0.0_f64;
    if sum_w > 1.0 {
        for dy in -5..=5isize {
            let yy = best_y + dy;
            if yy < 0 || yy >= h {
                continue;
            }
            let row = (yy as usize) * frame.width;
            for dx in -5..=5isize {
                let xx = best_x + dx;
                if xx < 0 || xx >= w {
                    continue;
                }
                let flx = (frame.pixels[row + xx as usize] as f32 - bg_adu - 1.5 * bg_noise).max(0.0) as f64;
                if flx > 0.0 {
                    let rx = xx as f64 - cx as f64;
                    let ry = yy as f64 - cy as f64;
                    m_rr += flx * (rx * rx + ry * ry);
                }
            }
        }
    }
    let sigma_px = if sum_w > 1.0 {
        ((m_rr / (2.0 * sum_w)).max(0.04)).sqrt() as f32
    } else {
        0.5
    };
    let fwhm_px = (2.355 * sigma_px).clamp(0.5, 25.0);
    let snr = ((best_v - bg_adu).max(0.0)) / bg_noise.max(1.0);
    let sat_ratio = (best_v / frame.max_adu.max(1) as f32).clamp(0.0, 1.0);

    LocalStarMetrics {
        cx,
        cy,
        peak_adu: best_v,
        sat_ratio,
        bg_adu,
        bg_noise,
        snr,
        fwhm_px,
    }
}

pub struct ArgusApp {
    cfg: AppConfig,
    model_mgr: ModelManager,
    orchestrator: StarOrchestrator,
    controller: GuideController,
    temporal_mode: TemporalMode,
    use_kalman_pref: bool,
    corrector: NeuralCorrector,
    ppec: AdaptivePpec,
    ppec_enabled: bool,
    master_clock: Instant,
    last_applied_ra_arcsec: f64,
    last_applied_dec_arcsec: f64,
    last_ppec_ff_arcsec: f64,
    calib_matrix: CalibMatrix,
    auto_pier_flip: bool,

    // Hardware-Protokolle & Multi-Protokoll-Erkennung (Alpaca, ASCOM COM, INDI, ST-4)
    camera_protocol: CameraProtocol,
    mount_protocol: MountProtocol,
    rotator_protocol: RotatorProtocol,
    rotator_worker: RotatorWorker,
    rotator_state: RotatorState,
    gain_input: i32,
    cam_param_warning: Option<String>,
    discovery_worker: HardwareDiscoveryWorker,
    discovery: DiscoveryReport,
    discovery_scanning: bool,

    // Montierungs-Anbindung (Alpaca / ASCOM COM / INDI)
    mount_worker: MountWorker,
    mount_url: String,
    mount_device: u32,
    mount_state: MountState,
    was_slewing: bool,
    /// Zeitpunkt, an dem der letzte Schwenk beendet wurde (Cooldown gegen Nachschwingen & Geister-Drifter)
    slew_ended_at: Option<Instant>,
    /// Wenn true, wartet Argus nach einem Schwenk im Sidereal-Modus, bis PPEC die neue Phase
    /// auf die bekannte Montierungs-Kurve gemappt hat (und wärmt V4 dabei gleich mit auf!).
    sidereal_relock_active: bool,
    /// Merkt sich, ob vor dem Schwenk Guiding aktiv war (für sauberen Auto-Relock danach)
    guiding_before_slew: bool,

    profile_name: String,
    available_profiles: Vec<String>,
    wizard: CalibrationWizard,
    dark_cal: SensorDarkCalibrator,
    dark_target_frames: usize,
    dark_min_exp_s: f64,
    dark_max_exp_s: f64,
    dark_exp_steps: usize,
    dark_multi_mode: bool,
    dark_cap_confirm_open: bool,
    dark_cap_remove_notice: bool,
    dark_prev_exposure_s: f64,
    hotpixel_clean_enabled: bool,
    phd2_logger: Phd2GuideLogger,
    graph_panel: GuidingGraphPanel,
    cam_worker: CameraWorker,
    nina_bridge: NinaBridge,
    cam_info: Option<CameraInfo>,
    looping: bool,
    paused: bool,
    exposure_s: f64,
    viewport: LiveViewport,
    detected_stars: Vec<DetectedStar>,
    last_frame_id: u64,
    last_readout_ms: f32,
    active_tab: ActiveTab,
    status_line: String,
    last_error: Option<String>,
    v3_finetune: V3FinetuneWorker,
    v3_auto_specialize: bool,
    /// Aktiver N.I.N.A.-Settling-Zustand nach Guide-Start oder Dither
    settling: Option<SettlingState>,
    /// Zeitpunkt, seit dem alle Sterne durch Wolken verdeckt sind (für Blind PPEC+Drift-Überbrückung)
    cloud_lost_since: Option<Instant>,
    cloud_coasting_enabled: bool,
    cloud_coasting_pulses: u32,
    /// Live-Log aller an die Montierung gesendeten PulseGuide-Befehle (wie PHD2-Statuszeile + Log)
    pulse_log: VecDeque<PulseLogEntry>,
    last_pulse_summary: String,
    /// Eingabefelder für den 2-Punkte Differential-Flexure-Rechner (Hauptkamera-Drift über T Min.)
    flex_calc_dra_as: f64,
    flex_calc_ddec_as: f64,
    flex_calc_minutes: f64,
    /// Interaktiver Stern-Inspektor (Linksklick = Stern-Info & Zoom, Rechtsklick = Scan / Schwarm ±)
    inspected_pos: Option<(f32, f32)>,
    inspected_slot_id: Option<usize>,
    inspected_metrics: Option<LocalStarMetrics>,
    star_scan: Option<StarCandidateScan>,
    /// Manuell vom Nutzer vorgemerkte Sterne (werden beim nächsten Guiding-Start mit gelockt)
    manual_preferred_stars: Vec<DetectedStar>,
    /// Kometen-/Objekt-Vektor-Tracker (misst konstanten Bewegungsvektor gegen das starre Sternen-Mesh!)
    comet_tracker: Option<CometVectorTracker>,
    comet_measure_secs: f64,
    /// Proaktiver Himmels-Scanner: erkennt automatisch neue bewegte Objekte (Kometen/Asteroiden) als △!
    sky_tracks: Vec<SkyObjectTrack>,
    /// Animiertes Argus-Panoptes-Auge (60-FPS Kopfzeile + Live-Taskleisten-Icon)
    eye: ArgusEyeController,
    /// Hardware-Watchdogs (Kamera & Montierung) + 1× Diagnose-FITS bei Star-Lost Error-State
    last_cam_frame_at: Option<Instant>,
    cam_watchdog_tripped: bool,
    last_mount_hb_at: Option<Instant>,
    mount_watchdog_tripped: bool,
    diag_dumped_for_current_loss: bool,
    /// Fast-Track Auto-Exposure (mit Dark-Library-Snap & Hysterese)
    last_auto_exp_adjust: Instant,
    auto_exp_snr_hist: VecDeque<(usize, f32)>,
    /// Argus Cloud Hub (CDN-Modell-Downloader + Opt-In Trainingsdaten-Sammler)
    cloud_hub: Arc<Mutex<CloudHubState>>,
    show_cloud_window: bool,
    training_collector: TrainingCollector,
}

impl ArgusApp {
    pub fn new(mut cfg: AppConfig) -> Self {
        let mut status_line = t("Initializing...", "Initialisiere...").to_string();
        let mut last_error = None;

        let mut model_mgr =
            ModelManager::new("models").expect("Konnte ONNX-Runtime nicht initialisieren");
        model_mgr.set_parallelism(cfg.model.worker_instances, cfg.model.stars_per_instance);

        let mut load_res = model_mgr.load_by_id(&cfg.model.active_id);
        if load_res.is_err() {
            // Automatischer Fallback auf bestes vorhandenes Modell (V4.1/V4.2 bevorzugt)
            let fallback_id = ["argus_v4_2_flash", "argus_v4_2_pro", "argus_v4_1_seeing", "argus_v2"]
                .iter()
                .find(|id| model_mgr.manifests().iter().any(|m| m.id == **id))
                .map(|s| (*s).to_string())
                .or_else(|| model_mgr.manifests().first().map(|m| m.id.clone()));
            if let Some(fb) = fallback_id {
                cfg.model.active_id = fb;
                load_res = model_mgr.load_by_id(&cfg.model.active_id);
            }
        }

        match load_res {
            Ok(()) => {
                if let Err(e) = model_mgr.run_budget_benchmark(cfg.model.max_stars) {
                    last_error = Some(format!("{}: {e}", t("Benchmark error", "Benchmark-Fehler")));
                } else {
                    status_line = if is_de() {
                        format!("Modell '{}' bereit", cfg.model.active_id)
                    } else {
                        format!("Model '{}' ready", cfg.model.active_id)
                    };
                }
            }
            Err(e) => {
                status_line = t("No active model loaded", "Kein aktives Modell geladen").into();
                last_error = Some(format!("{e}"));
            }
        }

        let mut orchestrator = StarOrchestrator::new();
        let _ = orchestrator.hive.reload(model_mgr.env());

        let mut corrector = NeuralCorrector::new();
        if corrector
            .load(model_mgr.env(), "models/corrector_v3.onnx")
            .is_err()
            && corrector
                .load(model_mgr.env(), "models/corrector_v2.onnx")
                .is_err()
        {
            let _ = corrector.load(model_mgr.env(), "models/corrector_v1.onnx");
        }

        let mut controller = GuideController::new();
        controller.params.dec_backlash_ms = cfg.guiding.dec_backlash_ms;
        controller.params.dec_backlash_comp_factor = cfg.guiding.dec_backlash_comp_factor;
        controller.params.dec_guide_mode = cfg.guiding.dec_guide_mode;
        controller.params.pa_drift_ff_enabled = cfg.guiding.pa_drift_ff_enabled;
        controller.seed_pa_drift(cfg.guiding.pa_dec_drift_arcsec_min);

        let mut viewport = LiveViewport::new();
        viewport.show_psf_preview = cfg.guiding.show_psf_preview;
        viewport.debug_ai_overlay = cfg.guiding.debug_ai_overlay;
        let cloud_coasting_enabled = cfg.guiding.cloud_coasting_enabled;

        let use_kalman_pref = controller.params.use_kalman;
        let mount_url = cfg.hardware.mount_alpaca_url.clone();
        let mount_device = cfg.hardware.mount_device_number;
        let camera_protocol = CameraProtocol::from_str_lossy(&cfg.hardware.camera_driver);
        let mount_protocol = MountProtocol::from_str_lossy(&cfg.hardware.mount_driver);
        let rotator_protocol = RotatorProtocol::from_str_lossy(&cfg.hardware.rotator_driver);
        let gain_input = cfg.hardware.camera_gain.unwrap_or(100);

        let cloud_hub = Arc::new(Mutex::new(CloudHubState::default()));
        let no_models_locally = !model_mgr.is_loaded();
        if cfg.cloud.auto_check_models || no_models_locally {
            spawn_fetch_manifest(cfg.cloud.model_cdn_url.clone(), cloud_hub.clone());
        }
        let show_cloud_window = no_models_locally;

        let discovery_worker = HardwareDiscoveryWorker::spawn();
        let _ = discovery_worker.tx.send(DiscoveryCmd::ScanAll {
            alpaca_hint_urls: vec![cfg.hardware.alpaca_url.clone(), mount_url.clone()],
            indi_host: cfg.hardware.indi_host.clone(),
            indi_port: cfg.hardware.indi_port,
        });

        Self {
            cfg,
            model_mgr,
            orchestrator,
            controller,
            temporal_mode: TemporalMode::ClassicKalman,
            use_kalman_pref,
            corrector,
            ppec: AdaptivePpec::new(12.2, 480.0),
            ppec_enabled: true,
            master_clock: Instant::now(),
            last_applied_ra_arcsec: 0.0,
            last_applied_dec_arcsec: 0.0,
            last_ppec_ff_arcsec: 0.0,
            calib_matrix: CalibMatrix::default(),
            auto_pier_flip: true,
            camera_protocol,
            mount_protocol,
            rotator_protocol,
            rotator_worker: RotatorWorker::spawn(),
            rotator_state: RotatorState::default(),
            gain_input,
            cam_param_warning: None,
            discovery_worker,
            discovery: DiscoveryReport::default(),
            discovery_scanning: true,
            mount_worker: MountWorker::spawn(),
            mount_url,
            mount_device,
            mount_state: MountState::default(),
            was_slewing: false,
            slew_ended_at: None,
            sidereal_relock_active: false,
            guiding_before_slew: false,
            profile_name: "NEQ6-R_Pro".into(),
            available_profiles: MountProfile::list_names("mounts"),
            wizard: CalibrationWizard::new(),
            dark_cal: SensorDarkCalibrator::new(),
            dark_target_frames: 15,
            dark_min_exp_s: 0.2,
            dark_max_exp_s: 3.0,
            dark_exp_steps: 5,
            dark_multi_mode: true,
            dark_cap_confirm_open: false,
            dark_cap_remove_notice: false,
            dark_prev_exposure_s: 1.0,
            hotpixel_clean_enabled: true,
            phd2_logger: Phd2GuideLogger::new("logs"),
            graph_panel: GuidingGraphPanel::new(),
            cam_worker: CameraWorker::spawn(),
            nina_bridge: NinaBridge::start(4400),
            cam_info: None,
            looping: false,
            paused: false,
            exposure_s: 1.0,
            viewport,
            detected_stars: Vec::new(),
            last_frame_id: 0,
            last_readout_ms: 0.0,
            active_tab: ActiveTab::LiveViewport,
            status_line,
            last_error,
            v3_finetune: V3FinetuneWorker::new(),
            v3_auto_specialize: true,
            settling: None,
            cloud_lost_since: None,
            cloud_coasting_enabled,
            cloud_coasting_pulses: 0,
            pulse_log: VecDeque::with_capacity(256),
            last_pulse_summary: t("No guiding command sent yet", "Noch kein Guiding-Befehl gesendet").into(),
            flex_calc_dra_as: 0.0,
            flex_calc_ddec_as: 0.0,
            flex_calc_minutes: 30.0,
            inspected_pos: None,
            inspected_slot_id: None,
            inspected_metrics: None,
            star_scan: None,
            manual_preferred_stars: Vec::new(),
            comet_tracker: None,
            comet_measure_secs: 20.0,
            sky_tracks: Vec::new(),
            eye: ArgusEyeController::new(),
            last_cam_frame_at: None,
            cam_watchdog_tripped: false,
            last_mount_hb_at: None,
            mount_watchdog_tripped: false,
            diag_dumped_for_current_loss: false,
            last_auto_exp_adjust: Instant::now(),
            auto_exp_snr_hist: VecDeque::with_capacity(8),
            cloud_hub,
            show_cloud_window,
            training_collector: TrainingCollector::default(),
        }
    }

    fn current_rotator_deg(&self) -> f64 {
        match self.rotator_protocol {
            RotatorProtocol::Manual => self.cfg.hardware.manual_rotator_deg.rem_euclid(360.0),
            RotatorProtocol::Alpaca | RotatorProtocol::AscomCom if self.rotator_state.connected => {
                self.rotator_state.position_deg
            }
            _ => self.calib_matrix.cal_rotator_deg,
        }
    }

    /// Effektive Kalibrierungsmatrix: Bei aktivem OAG-Modus und verbundenem/manuellem Rotator
    /// werden `east_unit` und `north_unit` live um `Δθ = ±(cur_rotator - cal_rotator)` mitgedreht.
    /// Bei klassischem Leitfernrohr (OAG-Modus aus) bleibt die Matrix unverändert.
    fn active_calib_matrix(&self) -> CalibMatrix {
        if !self.cfg.hardware.oag_rotator_mode {
            return self.calib_matrix;
        }
        let has_angle = self.rotator_protocol == RotatorProtocol::Manual
            || (matches!(
                self.rotator_protocol,
                RotatorProtocol::Alpaca | RotatorProtocol::AscomCom
            ) && self.rotator_state.connected);
        if has_angle {
            self.calib_matrix.rotated_for_oag(
                self.current_rotator_deg(),
                self.cfg.hardware.rotator_reverse,
            )
        } else {
            self.calib_matrix
        }
    }

    fn poll_rotator_events(&mut self) {
        while let Ok(ev) = self.rotator_worker.rx.try_recv() {
            match ev {
                RotatorEvent::State(st) => {
                    self.rotator_state = st;
                }
                RotatorEvent::Disconnected => {
                    self.rotator_state = RotatorState::default();
                }
                RotatorEvent::Error(e) => {
                    self.status_line = format!("Rotator: {e}");
                }
            }
        }
    }

    fn save_config(&mut self) {
        self.cfg.hardware.camera_driver = self.camera_protocol.as_str().into();
        self.cfg.hardware.mount_driver = self.mount_protocol.as_str().into();
        self.cfg.hardware.rotator_driver = self.rotator_protocol.as_str().into();
        self.cfg.hardware.mount_alpaca_url = self.mount_url.clone();
        self.cfg.hardware.mount_device_number = self.mount_device;
        self.cfg.guiding.dec_backlash_ms = self.controller.params.dec_backlash_ms;
        self.cfg.guiding.dec_backlash_comp_factor = self.controller.params.dec_backlash_comp_factor;
        self.cfg.guiding.dec_guide_mode = self.controller.params.dec_guide_mode;
        self.cfg.guiding.pa_drift_ff_enabled = self.controller.params.pa_drift_ff_enabled;
        self.cfg.guiding.pa_dec_drift_arcsec_min = self.controller.params.pa_dec_drift_arcsec_min;
        self.cfg.guiding.cloud_coasting_enabled = self.cloud_coasting_enabled;
        self.cfg.guiding.show_psf_preview = self.viewport.show_psf_preview;
        self.cfg.guiding.debug_ai_overlay = self.viewport.debug_ai_overlay;
        if let Err(e) = self.cfg.save("config.toml") {
            self.last_error = Some(format!(
                "config.toml {}: {e}",
                t("save error", "Speicherfehler")
            ));
        }
    }

    fn reset_temporal_state(&mut self) {
        self.controller.reset();
        self.corrector.reset();
        self.ppec.reset_tracking_state();
        self.sidereal_relock_active = false;
        self.cloud_lost_since = None;
        self.cloud_coasting_pulses = 0;
        self.last_applied_ra_arcsec = 0.0;
        self.last_applied_dec_arcsec = 0.0;
        self.last_ppec_ff_arcsec = 0.0;
        self.sky_tracks.clear();
        self.diag_dumped_for_current_loss = false;
    }

    fn reconnect_camera(&mut self) {
        self.last_error = None;
        self.cam_watchdog_tripped = false;
        self.last_cam_frame_at = Some(Instant::now());
        self.save_config();
        let target = match self.camera_protocol {
            CameraProtocol::Alpaca => CameraConnectTarget::Alpaca {
                url: self.cfg.hardware.alpaca_url.clone(),
                device: self.cfg.hardware.camera_device_number,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::AscomCom => CameraConnectTarget::AscomCom {
                prog_id: self.cfg.hardware.ascom_camera_prog_id.clone(),
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::Indi => CameraConnectTarget::Indi {
                host: self.cfg.hardware.indi_host.clone(),
                port: self.cfg.hardware.indi_port,
                device: self.cfg.hardware.indi_camera_device.clone(),
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::ZwoNative => CameraConnectTarget::ZwoNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::QhyNative => CameraConnectTarget::QhyNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::PlayerOneNative => CameraConnectTarget::PlayerOneNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::ToupTekNative => CameraConnectTarget::ToupTekNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
            CameraProtocol::SvbonyNative => CameraConnectTarget::SvbonyNative {
                camera_index: self.cfg.hardware.zwo_camera_index,
                binning: self.cfg.hardware.camera_binning,
                gain: self.cfg.hardware.camera_gain,
            },
        };
        let msg = if is_de() {
            format!("Verbinde Kamera neu ({})...", self.camera_protocol.label())
        } else {
            format!("Reconnecting camera ({})...", self.camera_protocol.label())
        };
        append_session_log("INFO", &msg);
        self.status_line = msg;
        let _ = self.cam_worker.tx.send(CameraCmd::Connect(target));
    }

    fn reconnect_mount(&mut self) {
        if self.mount_protocol == MountProtocol::OnCameraSt4 {
            return;
        }
        self.last_error = None;
        self.mount_watchdog_tripped = false;
        self.last_mount_hb_at = Some(Instant::now());
        self.save_config();
        let target = match self.mount_protocol {
            MountProtocol::Alpaca => MountConnectTarget::Alpaca {
                url: self.mount_url.clone(),
                device: self.mount_device,
            },
            MountProtocol::AscomCom => MountConnectTarget::AscomCom {
                prog_id: self.cfg.hardware.ascom_mount_prog_id.clone(),
            },
            MountProtocol::Indi => MountConnectTarget::Indi {
                host: self.cfg.hardware.indi_host.clone(),
                port: self.cfg.hardware.indi_port,
                device: self.cfg.hardware.indi_mount_device.clone(),
            },
            MountProtocol::OnCameraSt4 => unreachable!(),
        };
        let msg = if is_de() {
            format!("Verbinde Montierung neu ({})...", self.mount_protocol.label())
        } else {
            format!("Reconnecting mount ({})...", self.mount_protocol.label())
        };
        append_session_log("INFO", &msg);
        self.status_line = msg;
        let _ = self.mount_worker.tx.send(MountCmd::Connect(target));
    }

    /// Überwacht Kamera-Frames & Montierungs-Telemetrie auf USB-/Treiber-Hänger.
    fn check_hardware_watchdogs(&mut self) {
        let now = Instant::now();
        // 1) Kamera-Watchdog: wenn Loop aktiv ist, aber > max(3*Exp + 10s, 12s) kein Frame eintrifft
        if self.looping && self.cam_info.is_some() {
            let timeout_s = (self.exposure_s * 3.0 + 10.0).max(12.0);
            if let Some(last_t) = self.last_cam_frame_at {
                let stale_s = now.duration_since(last_t).as_secs_f64();
                if stale_s >= timeout_s && !self.cam_watchdog_tripped {
                    self.cam_watchdog_tripped = true;
                    let msg = if is_de() {
                        format!("Kamera-Watchdog: Seit {:.0} s kein Bild (USB/Treiber hängt?) — Neuverbindung empfohlen", stale_s)
                    } else {
                        format!("Camera Watchdog: No frame for {:.0} s (USB/driver hung?) — reconnect recommended", stale_s)
                    };
                    append_session_log("WATCHDOG_CAM", &msg);
                    self.last_error = Some(msg.clone());
                    self.status_line = format!("⚠ {msg}");
                }
            }
        }

        // 2) Montierungs-Watchdog: wenn verbunden (nicht ST-4), aber > 15 s keine Telemetrie mehr
        if self.mount_state.connected && self.mount_protocol != MountProtocol::OnCameraSt4 {
            if let Some(last_hb) = self.last_mount_hb_at {
                let stale_s = now.duration_since(last_hb).as_secs_f64();
                if stale_s >= 15.0 && !self.mount_watchdog_tripped {
                    self.mount_watchdog_tripped = true;
                    let msg = if is_de() {
                        format!("Montierungs-Watchdog: Seit {:.0} s keine Telemetrie — Verbindung prüfen", stale_s)
                    } else {
                        format!("Mount Watchdog: No telemetry for {:.0} s — check connection", stale_s)
                    };
                    append_session_log("WATCHDOG_MOUNT", &msg);
                    self.last_error = Some(msg.clone());
                    self.status_line = format!("⚠ {msg}");
                }
            }
        }
    }

    /// Speichert genau 1× pro Star-Lost-Fehlerfall einen 16-Bit Diagnose-FITS + Telemetrie-Sidecar.
    fn save_starlost_diagnostic(&mut self, frame: &CameraFrame, cloud_s: f64, reason: &str) {
        if !self.cfg.guiding.diag_dump_on_star_lost_error || self.diag_dumped_for_current_loss {
            return;
        }
        self.diag_dumped_for_current_loss = true;
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let fits_path = std::path::PathBuf::from(format!("logs/diag_starlost_{secs}.fits"));
        let txt_path = std::path::PathBuf::from(format!("logs/diag_starlost_{secs}.txt"));
        if let Err(e) = write_u16_fits(&fits_path, frame) {
            append_session_log("ERROR", &format!("Diagnose-FITS Schreibfehler: {e}"));
            return;
        }
        let sidecar = format!(
            "Argus Star-Lost Diagnose\nGrund: {reason}\nFrame-ID: {}\nGröße: {}x{}\nBelichtung: {:.3} s\nWolken-Dauer: {:.1} s\nAktives Modell: {}\nRA: {:.3} h | Dec: {:+.2}° | Pier: {}\nPlate-Scale: {:.3}\"/px\n",
            frame.frame_id,
            frame.width,
            frame.height,
            frame.exposure_s,
            cloud_s,
            self.cfg.model.active_id,
            self.mount_state.ra_hours,
            self.mount_state.dec_deg,
            self.mount_state.side_of_pier,
            self.plate_scale(),
        );
        let _ = std::fs::write(&txt_path, sidecar);
        append_session_log(
            "DIAG_DUMP",
            &format!("Star-Lost Diagnose-FITS gespeichert: {}", fits_path.display()),
        );
    }

    /// Fast-Track Auto-Exposure mit Hysterese & automatischem Dark-Library-Snap.
    fn evaluate_auto_exposure(&mut self, stars: &[DetectedStar]) {
        if !self.cfg.guiding.auto_exposure_enabled
            || !self.looping
            || self.dark_cal.is_scanning()
            || self.wizard.is_running()
            || self.mount_state.slewing
            || self.cloud_lost_since.is_some()
            || self.settling.is_some()
        {
            return;
        }
        let mut snrs: Vec<f32> = stars.iter().map(|s| s.snr).collect();
        snrs.sort_by(|a, b| b.total_cmp(a));
        let top_n = snrs.len().min(8);
        let top_med_snr = if top_n > 0 { snrs[top_n / 2] } else { 0.0 };

        if self.auto_exp_snr_hist.len() >= 5 {
            self.auto_exp_snr_hist.pop_front();
        }
        self.auto_exp_snr_hist.push_back((stars.len(), top_med_snr));

        if self.auto_exp_snr_hist.len() < 4 || self.last_auto_exp_adjust.elapsed().as_secs_f64() < 5.0
        {
            return;
        }

        let mut cnts: Vec<usize> = self.auto_exp_snr_hist.iter().map(|p| p.0).collect();
        let mut s_vals: Vec<f32> = self.auto_exp_snr_hist.iter().map(|p| p.1).collect();
        cnts.sort_unstable();
        s_vals.sort_by(|a, b| a.total_cmp(b));
        let med_stars = cnts[cnts.len() / 2];
        let med_snr = s_vals[s_vals.len() / 2];

        let dark_exps: Vec<f64> = self
            .dark_cal
            .library_entries
            .iter()
            .map(|e| e.exposure_ms as f64 / 1000.0)
            .collect();

        if let Some((next_s, snapped_dark)) = select_auto_exposure_step(
            self.exposure_s,
            self.cfg.guiding.auto_exposure_min_s,
            self.cfg.guiding.auto_exposure_max_s,
            self.cfg.guiding.auto_exposure_target_snr,
            med_stars,
            med_snr,
            &dark_exps,
        ) {
            let prev = self.exposure_s;
            self.exposure_s = next_s;
            self.last_auto_exp_adjust = Instant::now();
            self.last_cam_frame_at = Some(Instant::now());
            self.auto_exp_snr_hist.clear();
            self.sync_dark_for_current_exposure();
            let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                active: true,
                exposure_s: self.exposure_s,
            });
            let tag = if snapped_dark { "Dark-Snap" } else { "Standard" };
            self.status_line = if is_de() {
                format!("⚡ Auto-Belichtung: {:.2}s → {:.2}s ({}★, SNR {:.1}, {tag})", prev, next_s, med_stars, med_snr)
            } else {
                format!("⚡ Auto-Exposure: {:.2}s → {:.2}s ({}★, SNR {:.1}, {tag})", prev, next_s, med_stars, med_snr)
            };
        }
    }

    /// Proaktiver Himmels-Scanner: durchsucht jeden Live-Frame nach hellen Objekten (auch am Rand!),
    /// vergleicht ihre Bewegung differenziell mit dem starren Sternen-Mesh (inkl. Median-Drift-Abzug!)
    /// und markiert nur echt eigenbewegte Kometen/Asteroiden als △ — ohne Geister-Boxen nach Schwenks!
    fn update_proactive_sky_scanner(&mut self, frame: &CameraFrame) {
        let now = Instant::now();
        let in_post_slew_cooldown = self
            .slew_ended_at
            .is_some_and(|t| now.duration_since(t).as_secs_f64() < 2.5);
        if self.mount_state.slewing
            || in_post_slew_cooldown
            || self.cloud_lost_since.is_some()
            || self.sidereal_relock_active
            || self.settling.is_some()
            || self.wizard.is_running()
        {
            self.sky_tracks.clear();
            return;
        }
        let t_s = self.master_clock.elapsed().as_secs_f64();
        let all_objs = detect_stars(frame, 48);

        // Verwaiste Bewegungs-Bans im Orchestrator aufräumen, wenn dort kein Stern/Objekt mehr existiert
        self.orchestrator.banned_objects.retain(|b| {
            let moving = b.vx_px_per_s.hypot(b.vy_px_per_s) > 0.01;
            if !moving {
                return true; // Manuell vom Nutzer gebannter stationärer Stern bleibt gebannt
            }
            let dt = now.duration_since(b.last_seen).as_secs_f32().min(60.0);
            let px = b.x + b.vx_px_per_s * dt;
            let py = b.y + b.vy_px_per_s * dt;
            let still_visible = all_objs.iter().any(|o| (o.x - px).hypot(o.y - py) < 16.0);
            still_visible || dt < 1.5
        });

        let (mesh_dx, mesh_dy) = if self.orchestrator.active {
            (
                self.orchestrator.last_fused_dx_px as f64,
                self.orchestrator.last_fused_dy_px as f64,
            )
        } else {
            (0.0, 0.0)
        };

        let mut matched_tracks = vec![false; self.sky_tracks.len()];
        let mut new_tracks = Vec::new();
        let mut newly_found_msg: Option<String> = None;
        let ps = self.plate_scale();

        for obj in &all_objs {
            // Aktive stationäre Schwarm-Sterne nicht als neuen Drifter tracken
            let on_stationary_slot = self.orchestrator.slots.iter().any(|s| {
                !s.banned && (s.pred_x - obj.x).hypot(s.pred_y - obj.y) < 10.0
            });
            if on_stationary_slot {
                continue;
            }

            // Passenden bestehenden Track finden (enger 10px Radius verhindert falsche Sprünge)
            let mut best_ti: Option<usize> = None;
            let mut best_d = 10.0_f32;
            for (ti, tr) in self.sky_tracks.iter().enumerate() {
                if matched_tracks[ti] {
                    continue;
                }
                let dt = now.duration_since(tr.last_seen).as_secs_f64().clamp(0.0, 3.0);
                let pred_x = tr.x + (tr.vx_px_s * dt) as f32;
                let pred_y = tr.y + (tr.vy_px_s * dt) as f32;
                let d = (pred_x - obj.x).hypot(pred_y - obj.y);
                if d < best_d {
                    best_d = d;
                    best_ti = Some(ti);
                }
            }

            let rel_x = obj.x as f64 - mesh_dx;
            let rel_y = obj.y as f64 - mesh_dy;

            if let Some(ti) = best_ti {
                matched_tracks[ti] = true;
                let tr = &mut self.sky_tracks[ti];
                tr.x = obj.x;
                tr.y = obj.y;
                tr.last_seen = now;
                tr.missed_frames = 0;
                if tr.samples.len() >= 25 {
                    tr.samples.pop_front();
                }
                tr.samples.push_back((t_s, rel_x, rel_y));
            } else {
                let mut samples = VecDeque::with_capacity(25);
                samples.push_back((t_s, rel_x, rel_y));
                new_tracks.push(SkyObjectTrack {
                    x: obj.x,
                    y: obj.y,
                    last_seen: now,
                    missed_frames: 0,
                    samples,
                    vx_px_s: 0.0,
                    vy_px_s: 0.0,
                    r2: 0.0,
                    confirmed_drifter: false,
                    announced: false,
                });
            }
        }

        // Nicht gesehene Tracks sofort als fehlend markieren und schnell aufräumen (keine Geister-Boxen!)
        for (ti, tr) in self.sky_tracks.iter_mut().enumerate() {
            if !matched_tracks[ti] {
                tr.missed_frames = tr.missed_frames.saturating_add(1);
            }
        }
        self.sky_tracks
            .retain(|tr| tr.missed_frames < 2 && now.duration_since(tr.last_seen).as_secs_f64() < 2.5);

        // Lineare Geschwindigkeiten aller aktiven Tracks berechnen
        let mut raw_fits: Vec<Option<(f64, f64, f64, f64)>> = vec![None; self.sky_tracks.len()];
        let mut all_vx: Vec<f64> = Vec::new();
        let mut all_vy: Vec<f64> = Vec::new();
        for (ti, tr) in self.sky_tracks.iter().enumerate() {
            if tr.missed_frames == 0 && tr.samples.len() >= 5 {
                let span = tr.samples.back().unwrap().0 - tr.samples.front().unwrap().0;
                if span >= 3.0 {
                    let pts: Vec<(f64, f64, f64)> = tr.samples.iter().copied().collect();
                    if let Some((vx, vy, r2)) = fit_linear_velocity_2d(&pts) {
                        raw_fits[ti] = Some((vx, vy, r2, span));
                        all_vx.push(vx);
                        all_vy.push(vy);
                    }
                }
            }
        }

        // Common-Mode-Abzug (Median-Drift des gesamten Sternfelds, z. B. bei Rest-Schwenk / Wind / unguided PE!)
        let (med_vx, med_vy) = if all_vx.len() >= 3 {
            all_vx.sort_by(|a, b| a.total_cmp(b));
            all_vy.sort_by(|a, b| a.total_cmp(b));
            (all_vx[all_vx.len() / 2], all_vy[all_vy.len() / 2])
        } else {
            (0.0, 0.0)
        };

        // Zuerst zählen, wie viele Objekte stark abweichen — wenn ein ganzer Schwarm driftet, ist es die Montierung!
        let mut candidate_drifters = 0usize;
        let fitted_total = all_vx.len();
        for fit in raw_fits.iter().flatten() {
            let dvx = fit.0 - med_vx;
            let dvy = fit.1 - med_vy;
            let spd = dvx.hypot(dvy);
            if spd * fit.3 >= 1.1 && spd >= 0.04 && fit.2 >= 0.70 {
                candidate_drifters += 1;
            }
        }
        let field_is_shaking = fitted_total >= 4 && candidate_drifters > (fitted_total / 4).max(2);

        for (ti, tr) in self.sky_tracks.iter_mut().enumerate() {
            if let Some((vx, vy, r2, span)) = raw_fits[ti] {
                let dvx = vx - med_vx;
                let dvy = vy - med_vy;
                tr.vx_px_s = dvx;
                tr.vy_px_s = dvy;
                tr.r2 = r2;
                let spd_px_s = dvx.hypot(dvy);
                let shift_px = spd_px_s * span;
                if !field_is_shaking && shift_px >= 1.15 && spd_px_s >= 0.04 && r2 >= 0.72 {
                    tr.confirmed_drifter = true;
                    if !tr.announced {
                        tr.announced = true;
                        let spd_as_m = spd_px_s * ps * 60.0;
                        newly_found_msg = Some(format!(
                            "△ Bewegtes Objekt entdeckt bei ({:.0}, {:.0}) — {:.1}\"/min! Anklicken zum Tracken.",
                            tr.x, tr.y, spd_as_m
                        ));
                    }
                } else if field_is_shaking || shift_px < 0.45 {
                    tr.confirmed_drifter = false;
                }
            }
        }

        self.sky_tracks.extend(new_tracks);
        if self.sky_tracks.len() > 64 {
            self.sky_tracks.sort_by(|a, b| {
                b.confirmed_drifter
                    .cmp(&a.confirmed_drifter)
                    .then_with(|| b.samples.len().cmp(&a.samples.len()))
            });
            self.sky_tracks.truncate(64);
        }

        if let Some(msg) = newly_found_msg {
            self.status_line = msg;
        }
    }

    fn plate_scale(&self) -> f64 {
        206.265 * (self.cfg.optics.pixel_size_um / self.cfg.optics.focal_length_mm.max(1.0))
    }

    fn send_pulse_logged(
        &mut self,
        source: &'static str,
        ra_dir: Option<u8>,
        ra_ms: u32,
        dec_dir: Option<u8>,
        dec_ms: u32,
        note: String,
    ) {
        if self.mount_protocol != MountProtocol::OnCameraSt4 && self.mount_state.connected {
            let _ = self.mount_worker.tx.send(MountCmd::PulseGuide {
                ra_dir,
                ra_ms,
                dec_dir,
                dec_ms,
            });
        } else {
            let _ = self.cam_worker.tx.send(CameraCmd::PulseGuide {
                ra_dir,
                ra_ms,
                dec_dir,
                dec_ms,
            });
        }
        let ts = format_clock_hms();
        let ra_s = format_pulse_dir(ra_dir, ra_ms);
        let dec_s = format_pulse_dir(dec_dir, dec_ms);
        self.last_pulse_summary = format!(
            "[{ts} {source}] RA: {ra_s} | DEC: {dec_s}{}",
            if note.is_empty() {
                String::new()
            } else {
                format!(" ({note})")
            }
        );
        if self.pulse_log.len() >= 250 {
            self.pulse_log.pop_front();
        }
        self.pulse_log.push_back(PulseLogEntry {
            ts,
            source,
            ra_dir,
            ra_ms,
            dec_dir,
            dec_ms,
            note,
        });
    }

    fn sync_dark_hotpixels_to_map(&mut self) {
        if let Some(ref prof) = self.dark_cal.profile {
            self.wizard.report.hot_pixels = prof.bad_pixels.clone();
            self.hotpixel_clean_enabled = true;
        }
    }

    fn sync_dark_for_current_exposure(&mut self) {
        if let Some(ref info) = self.cam_info {
            let (w, h) = (info.width, info.height);
            if self
                .dark_cal
                .try_load_for_exposure("mounts", w, h, self.exposure_s)
            {
                self.sync_dark_hotpixels_to_map();
            }
        }
    }

    fn begin_phd2_log_session(&mut self) {
        let (cam_name, fw, fh, bin, gain) = self
            .cam_info
            .as_ref()
            .map(|c| (c.name.clone(), c.width, c.height, c.bin_x, c.gain))
            .unwrap_or_else(|| ("Camera".into(), 1440, 1080, 1, None));
        let mnt_name = if self.mount_state.connected {
            self.mount_state.name.clone()
        } else if self.mount_protocol == MountProtocol::OnCameraSt4 {
            "On-Camera ST-4".into()
        } else {
            "Mount".into()
        };
        let hdr = GuideLogHeader {
            profile_name: self.profile_name.clone(),
            camera_name: cam_name,
            mount_name: mnt_name,
            pixel_scale_as_px: self.plate_scale(),
            binning: bin,
            focal_length_mm: self.cfg.optics.focal_length_mm,
            pixel_size_um: self.cfg.optics.pixel_size_um,
            frame_width: fw,
            frame_height: fh,
            exposure_ms: (self.exposure_s * 1000.0).round() as u32,
            gain,
            has_dark: self.dark_cal.has_profile() && self.dark_cal.enabled,
            dark_exp_ms: self
                .dark_cal
                .profile
                .as_ref()
                .map(|p| p.exposure_ms)
                .unwrap_or(0),
            camera_angle_deg: self.wizard.report.camera_angle_deg,
            guide_rate_as_s: self.controller.params.guide_rate_arcsec_s,
            cal_dec_deg: self.calib_matrix.cal_dec_deg,
            ra_hours: self.mount_state.ra_hours,
            dec_deg: self.mount_state.dec_deg,
            pier_side: self.mount_state.side_of_pier,
            agg_ra: self.controller.params.aggression_ra,
            agg_dec: self.controller.params.aggression_dec,
            min_move_as: self.controller.params.min_move_arcsec,
            backlash_ms: self.controller.params.dec_backlash_ms,
        };
        let _ = self.phd2_logger.begin_session(&hdr);
    }

    fn apply_wizard_results(&mut self) {
        let rep = self.wizard.report.clone();
        self.controller.params.min_move_arcsec = rep.rec_min_move_arcsec;
        self.controller.params.aggression_ra = rep.rec_aggression_ra;
        self.controller.params.aggression_dec = rep.rec_aggression_dec;
        self.controller.params.guide_rate_arcsec_s = rep.measured_guide_rate_as_s;
        self.controller.params.dec_backlash_ms = rep.dec_backlash_ms;
        self.controller.seed_pa_drift(rep.dec_drift_arcsec_min);
        self.calib_matrix = rep.matrix;
        self.calib_matrix.cal_rotator_deg = self.current_rotator_deg();

        self.ppec
            .set_periods(rep.fast_pe_period_s, rep.slow_pe_period_s);
        self.ppec
            .seed_from_unguided(&rep.pe_samples, rep.fast_pe_valid, rep.slow_pe_valid);
        self.ppec_enabled = true;
        self.reset_temporal_state();
        self.hotpixel_clean_enabled = true;
        self.save_config();

        self.status_line = if is_de() {
            format!(
                "Kalibriert: Winkel {:.1}° | Backlash {:.0} ms | {} HP | PPEC {} & {:.0}s",
                rep.camera_angle_deg,
                rep.dec_backlash_ms,
                rep.hot_pixels.len(),
                if rep.fast_pe_valid { format!("{:.1}s", rep.fast_pe_period_s) } else { "aus".into() },
                rep.slow_pe_period_s
            )
        } else {
            format!(
                "Calibrated: Angle {:.1}° | Backlash {:.0} ms | {} HP | PPEC {} & {:.0}s",
                rep.camera_angle_deg,
                rep.dec_backlash_ms,
                rep.hot_pixels.len(),
                if rep.fast_pe_valid { format!("{:.1}s", rep.fast_pe_period_s) } else { "off".into() },
                rep.slow_pe_period_s
            )
        };
        self.active_tab = ActiveTab::LiveViewport;
    }

    fn current_v3_optics_spec(&self) -> V3OpticsSpec {
        V3OpticsSpec {
            focal_length_mm: self.cfg.optics.focal_length_mm,
            pixel_size_um: self.cfg.optics.pixel_size_um,
            telescope: self.cfg.optics.telescope_type.clone(),
            filter_type: self.cfg.optics.filter_type.clone(),
            seeing_min: 0.8,
            seeing_max: 4.2,
            steps: 800,
        }
    }

    fn trigger_v3_specialization(&mut self, arch: &str) {
        let spec = self.current_v3_optics_spec();
        if let Some(cached_id) = find_cached_specialized("models", arch, &spec) {
            let _ = self.model_mgr.scan_models();
            self.cfg.model.active_id = cached_id.clone();
            self.reload_active_model();
            self.status_line = if is_de() {
                format!("✨ V3 Flash aus Cache geladen: {cached_id}")
            } else {
                format!("✨ V3 Flash loaded from cache: {cached_id}")
            };
            return;
        }
        let orig_id = self.cfg.model.active_id.clone();
        self.status_line = if is_de() {
            format!("✨ V3 Flash {arch} wird auf {:.0}mm / {:.1}µm ({}) spezialisiert...", spec.focal_length_mm, spec.pixel_size_um, spec.telescope)
        } else {
            format!("✨ Specializing V3 Flash {arch} for {:.0}mm / {:.1}µm ({})...", spec.focal_length_mm, spec.pixel_size_um, spec.telescope)
        };
        self.v3_finetune
            .start_jobs("models".into(), vec![(orig_id, arch.to_string(), spec)]);
    }

    fn poll_v3_finetune(&mut self) {
        let snap = self.v3_finetune.snapshot();
        if snap.running && !snap.status_line.is_empty() {
            self.status_line = snap.status_line;
        }
        if let Some(done) = self.v3_finetune.take_finished() {
            if let Some(err) = done.error {
                self.last_error = Some(err);
            } else if let Some((_, spec_id)) = done.completed.last() {
                let _ = self.model_mgr.scan_models();
                self.cfg.model.active_id = spec_id.clone();
                self.reload_active_model();
                self.status_line = if is_de() {
                    format!("✨ V3 Flash spezialisiert & aktiv: {spec_id}")
                } else {
                    format!("✨ V3 Flash specialized & active: {spec_id}")
                };
            }
        }
    }

    fn reload_active_model(&mut self) {
        self.last_error = None;
        self.orchestrator.stop();
        self.reset_temporal_state();
        self.model_mgr.set_parallelism(
            self.cfg.model.worker_instances,
            self.cfg.model.stars_per_instance,
        );
        match self.model_mgr.load_by_id(&self.cfg.model.active_id) {
            Ok(()) => match self.model_mgr.run_budget_benchmark(self.cfg.model.max_stars) {
                Ok(_) => {
                    self.status_line = if is_de() {
                        format!("Modell '{}' aktiv", self.cfg.model.active_id)
                    } else {
                        format!("Model '{}' active", self.cfg.model.active_id)
                    };
                    self.save_config();
                }
                Err(e) => self.last_error = Some(format!("{}: {e}", t("Benchmark error", "Benchmark-Fehler"))),
            },
            Err(e) => {
                self.status_line = t("Load error", "Ladefehler").into();
                self.last_error = Some(format!("{e}"));
            }
        }
    }

    fn trigger_hardware_scan(&mut self) {
        self.discovery_scanning = true;
        let _ = self.discovery_worker.tx.send(DiscoveryCmd::ScanAll {
            alpaca_hint_urls: vec![self.cfg.hardware.alpaca_url.clone(), self.mount_url.clone()],
            indi_host: self.cfg.hardware.indi_host.clone(),
            indi_port: self.cfg.hardware.indi_port,
        });
    }

    fn poll_discovery_events(&mut self) {
        while let Ok(ev) = self.discovery_worker.rx.try_recv() {
            match ev {
                DiscoveryEvent::Report(rep) => {
                    self.discovery_scanning = false;
                    if self.cfg.hardware.ascom_camera_prog_id.is_empty() {
                        if let Some(first) = rep.com_cameras.first() {
                            self.cfg.hardware.ascom_camera_prog_id = first.prog_id.clone();
                        }
                    }
                    if self.cfg.hardware.ascom_mount_prog_id.is_empty() {
                        if let Some(first) = rep.com_mounts.first() {
                            self.cfg.hardware.ascom_mount_prog_id = first.prog_id.clone();
                        }
                    }
                    if self.cfg.hardware.indi_camera_device.is_empty() {
                        if let Some(first) = rep.indi_cameras.first() {
                            self.cfg.hardware.indi_camera_device = first.name.clone();
                        }
                    }
                    if self.cfg.hardware.indi_mount_device.is_empty() {
                        if let Some(first) = rep.indi_mounts.first() {
                            self.cfg.hardware.indi_mount_device = first.name.clone();
                        }
                    }
                    self.discovery = rep;
                }
                DiscoveryEvent::IndiDevices {
                    cameras,
                    mounts,
                    note,
                } => {
                    self.discovery_scanning = false;
                    if self.cfg.hardware.indi_camera_device.is_empty() {
                        if let Some(first) = cameras.first() {
                            self.cfg.hardware.indi_camera_device = first.name.clone();
                        }
                    }
                    if self.cfg.hardware.indi_mount_device.is_empty() {
                        if let Some(first) = mounts.first() {
                            self.cfg.hardware.indi_mount_device = first.name.clone();
                        }
                    }
                    self.discovery.indi_cameras = cameras;
                    self.discovery.indi_mounts = mounts;
                    self.status_line = note;
                }
                DiscoveryEvent::AscomChosen {
                    device_type,
                    prog_id,
                } => {
                    if device_type.eq_ignore_ascii_case("Camera") {
                        self.cfg.hardware.ascom_camera_prog_id = prog_id.clone();
                        self.status_line = if is_de() {
                            format!("ASCOM Kamera gewählt: {prog_id}")
                        } else {
                            format!("ASCOM camera selected: {prog_id}")
                        };
                    } else {
                        self.cfg.hardware.ascom_mount_prog_id = prog_id.clone();
                        self.status_line = if is_de() {
                            format!("ASCOM Montierung gewählt: {prog_id}")
                        } else {
                            format!("ASCOM mount selected: {prog_id}")
                        };
                    }
                    self.save_config();
                }
                DiscoveryEvent::Message(msg) => {
                    self.discovery_scanning = false;
                    self.status_line = msg;
                }
            }
        }
    }

    fn poll_mount_events(&mut self) {
        while let Ok(ev) = self.mount_worker.rx.try_recv() {
            match ev {
                MountEvent::State(st) => {
                    if st.connected {
                        self.last_mount_hb_at = Some(Instant::now());
                        if self.mount_watchdog_tripped {
                            self.mount_watchdog_tripped = false;
                            append_session_log("INFO", "Montierungs-Telemetrie wieder aktiv.");
                        }
                    }
                    // Bei neuer Verbindung Guide-Rate automatisch von der Montierung übernehmen
                    if st.connected
                        && !self.mount_state.connected
                        && self.cfg.hardware.auto_sync_hardware_optics
                    {
                        if let Some(gr) = st.guide_rate_ra_as_s {
                            self.controller.params.guide_rate_arcsec_s = gr.clamp(1.5, 30.0);
                        }
                    }
                    // Wenn ein Schwenk/Flip gerade gestartet ist -> Guiding sauber pausieren & alte Tracks/Bans löschen
                    if st.slewing && !self.was_slewing {
                        self.guiding_before_slew = self.orchestrator.active;
                        self.sidereal_relock_active = false;
                        self.sky_tracks.clear();
                        self.orchestrator.clear_banned_objects();
                        if self.orchestrator.active {
                            self.orchestrator.stop();
                            self.reset_temporal_state();
                        }
                        self.status_line = t(
                            "Mount slewing — guiding paused...",
                            "Montierung schwenkt — Guiding pausiert...",
                        )
                        .into();
                    }
                    if !st.slewing && self.was_slewing {
                        let t_s = self.master_clock.elapsed().as_secs_f64();
                        self.slew_ended_at = Some(Instant::now());
                        self.sky_tracks.clear();
                        self.orchestrator.clear_banned_objects();
                        self.ppec.notify_slew_finished(t_s);
                        let need_sidereal = self.ppec_enabled
                            && self.ppec.is_relocking()
                            && self.cfg.hardware.post_slew_pe_mode == PostSlewPeMode::RelockSidereal;
                        let pier_str = if st.side_of_pier == 0 {
                            t("East", "Ost")
                        } else {
                            "West"
                        };
                        if need_sidereal && (self.guiding_before_slew || self.looping) {
                            self.sidereal_relock_active = true;
                            self.status_line = if is_de() {
                                format!("Schwenk fertig (Pier {pier_str}) — Sidereal Phase-Re-Lock gestartet...")
                            } else {
                                format!("Slew finished (Pier {pier_str}) — Sidereal Phase Re-Lock started...")
                            };
                        } else {
                            self.sidereal_relock_active = false;
                            let suffix = if self.ppec.is_relocking() {
                                t(" | PPEC background phase re-lock active", " | PPEC Hintergrund-Phase-Re-Lock aktiv")
                            } else {
                                ""
                            };
                            self.status_line = if is_de() {
                                format!("Schwenk fertig: RA {:.2}h, Dec {:+.1}°, Pier {pier_str}{suffix}", st.ra_hours, st.dec_deg)
                            } else {
                                format!("Slew finished: RA {:.2}h, Dec {:+.1}°, Pier {pier_str}{suffix}", st.ra_hours, st.dec_deg)
                            };
                        }
                    }
                    self.was_slewing = st.slewing;
                    self.mount_state = st;
                }
                MountEvent::Status(msg) => {
                    self.status_line = msg;
                }
                MountEvent::Error(err) => {
                    self.last_error = Some(err);
                }
            }
        }
    }

    fn poll_nina_commands(&mut self, ctx: &egui::Context) {
        while let Ok(cmd) = self.nina_bridge.rx.try_recv() {
            match cmd {
                NinaCmd::StartLoop => {
                    if self.cam_info.is_some() && !self.looping {
                        self.looping = true;
                        let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                            active: true,
                            exposure_s: self.exposure_s,
                        });
                    }
                }
                NinaCmd::StartGuide {
                    settle,
                    recalibrate: _,
                } => {
                    self.paused = false;
                    if self.looping
                        && !self.mount_state.slewing
                        && !self.orchestrator.active
                        && !self.detected_stars.is_empty()
                    {
                        if let Some((seq_len, patch_size)) = self
                            .model_mgr
                            .active_manifest()
                            .map(|m| (m.seq_len, m.patch_size))
                        {
                            self.graph_panel.clear();
                            self.reset_temporal_state();
                            self.orchestrator
                                .lock_stars(&self.detected_stars, seq_len, patch_size);
                        }
                    }
                    if self.orchestrator.active {
                        self.begin_phd2_log_session();
                        self.nina_bridge.broadcast_start_guiding();
                        let sp = settle.unwrap_or_default();
                        self.nina_bridge.broadcast_settle_begin();
                        self.settling = Some(SettlingState {
                            params: sp,
                            started_at: Instant::now(),
                            in_range_since: None,
                            total_frames: 0,
                            dropped_frames: 0,
                            last_dist_px: 0.0,
                        });
                        self.status_line = if is_de() {
                            format!("N.I.N.A. Guide-Start — Beruhigung < {:.2} px für {:.0}s...", sp.pixels, sp.time_s)
                        } else {
                            format!("N.I.N.A. Guide Start — settling < {:.2} px for {:.0}s...", sp.pixels, sp.time_s)
                        };
                    } else {
                        self.nina_bridge.broadcast_settle_done_status(
                            1,
                            Some(t(
                                "Could not start guiding (loop off or no stars)",
                                "Guiding konnte nicht gestartet werden (Loop aus oder keine Sterne)",
                            )),
                            0,
                            0,
                        );
                    }
                }
                NinaCmd::StopCapture => {
                    if let Some(st) = self.settling.take() {
                        self.nina_bridge.broadcast_settle_done_status(
                            1,
                            Some(t("Guiding stopped", "Guiding gestoppt")),
                            st.total_frames,
                            st.dropped_frames,
                        );
                    }
                    self.orchestrator.stop();
                    self.phd2_logger.end_session();
                    self.reset_temporal_state();
                    self.looping = false;
                    let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                        active: false,
                        exposure_s: self.exposure_s,
                    });
                }
                NinaCmd::SetPaused(p) => {
                    self.paused = p;
                }
                NinaCmd::Dither {
                    pixels,
                    ra_only,
                    settle,
                } => {
                    if self.orchestrator.active {
                        let nanos = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.subsec_nanos())
                            .unwrap_or(1);
                        let (dx, dy) = if ra_only {
                            let sign = if nanos % 2 == 0 { 1.0 } else { -1.0 };
                            let ang = self.wizard.report.camera_angle_deg.to_radians();
                            (
                                (sign * pixels * ang.cos()) as f32,
                                (sign * pixels * ang.sin()) as f32,
                            )
                        } else {
                            let ang = (nanos as f64) * 0.000_006_283_185;
                            ((pixels * ang.cos()) as f32, (pixels * ang.sin()) as f32)
                        };
                        self.orchestrator.apply_dither(dx, dy);
                        self.phd2_logger
                            .log_info(&format!("Dither by {dx:.3}, {dy:.3}"));
                        self.controller.reset();
                        self.corrector.reset();
                        self.ppec.reset_tracking_state();
                        self.last_applied_ra_arcsec = 0.0;
                        self.last_applied_dec_arcsec = 0.0;
                        let sp = settle.unwrap_or_default();
                        self.nina_bridge.broadcast_settle_begin();
                        self.settling = Some(SettlingState {
                            params: sp,
                            started_at: Instant::now(),
                            in_range_since: None,
                            total_frames: 0,
                            dropped_frames: 0,
                            last_dist_px: pixels,
                        });
                        self.status_line = if is_de() {
                            format!("N.I.N.A. Dither ({dx:+.1}, {dy:+.1} px) — Beruhigung < {:.2} px für {:.0}s...", sp.pixels, sp.time_s)
                        } else {
                            format!("N.I.N.A. Dither ({dx:+.1}, {dy:+.1} px) — settling < {:.2} px for {:.0}s...", sp.pixels, sp.time_s)
                        };
                    } else {
                        self.nina_bridge.broadcast_settle_done_status(
                            1,
                            Some(t(
                                "Dither unavailable (guiding inactive)",
                                "Dither nicht möglich (Guiding inaktiv)",
                            )),
                            0,
                            0,
                        );
                    }
                }
                NinaCmd::SetExposureMs(ms) => {
                    self.exposure_s = (ms as f64 / 1000.0).clamp(0.001, 10.0);
                    self.sync_dark_for_current_exposure();
                    if self.looping {
                        let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                            active: true,
                            exposure_s: self.exposure_s,
                        });
                    }
                }
                NinaCmd::SetGuideOutputEnabled(en) => {
                    self.controller.params.enabled = en;
                }
                NinaCmd::FlipCalibration => {
                    self.calib_matrix.cal_pier_side =
                        if self.calib_matrix.cal_pier_side == 0 { 1 } else { 0 };
                    self.nina_bridge.broadcast_calibration_flipped();
                    self.status_line = t(
                        "PHD2 API: Calibration flipped for Meridian Flip",
                        "PHD2-API: Kalibrierung für Meridian-Flip gespiegelt",
                    )
                    .into();
                }
                NinaCmd::ClearCalibration => {
                    self.calib_matrix = CalibMatrix::default();
                    self.status_line = t(
                        "PHD2 API: Calibration cleared",
                        "PHD2-API: Kalibrierung zurückgesetzt",
                    )
                    .into();
                }
                NinaCmd::SetLockPosition { x, y, exact: _ } => {
                    if let Some(slot) = self.orchestrator.slots.first() {
                        let dx = x as f32 - slot.anchor_x;
                        let dy = y as f32 - slot.anchor_y;
                        self.orchestrator.apply_dither(dx, dy);
                    }
                }
                NinaCmd::SetLockShiftEnabled(en) => {
                    if !en {
                        self.comet_tracker = None;
                    }
                }
                NinaCmd::SetLockShiftParams {
                    rate_x,
                    rate_y,
                    units,
                    axes: _,
                } => {
                    // Konvertiert arcsec/hr oder pixels/hr direkt in px/s für Argus Comet Tracking
                    let ps = self.plate_scale().max(0.05);
                    let (vx_px_s, vy_px_s) = if units.to_ascii_lowercase().contains("pixel") {
                        (rate_x / 3600.0, rate_y / 3600.0)
                    } else {
                        ((rate_x / ps) / 3600.0, (rate_y / ps) / 3600.0)
                    };
                    if let Some(ref mut ct) = self.comet_tracker {
                        ct.vx_px_s = vx_px_s;
                        ct.vy_px_s = vy_px_s;
                    }
                    self.status_line = format!(
                        "PHD2 API Lock-Shift: ({vx_px_s:+.4}, {vy_px_s:+.4}) px/s"
                    );
                }
                NinaCmd::SetDecGuideMode(mode) => {
                    let m = mode.to_ascii_lowercase();
                    if m == "off" {
                        self.controller.params.aggression_dec = 0.0;
                    } else if self.controller.params.aggression_dec <= 0.01 {
                        self.controller.params.aggression_dec = 0.70;
                    }
                }
                NinaCmd::GuidePulse {
                    direction,
                    duration_ms,
                } => {
                    let dir = match direction.to_ascii_uppercase().as_str() {
                        "N" | "NORTH" => Some((false, 0u8)),
                        "S" | "SOUTH" => Some((false, 1u8)),
                        "E" | "EAST" => Some((true, 2u8)),
                        "W" | "WEST" => Some((true, 3u8)),
                        _ => None,
                    };
                    if let Some((is_ra, code)) = dir {
                        if self.mount_protocol == MountProtocol::OnCameraSt4 {
                            let _ = self.cam_worker.tx.send(CameraCmd::PulseGuide {
                                ra_dir: if is_ra { Some(code) } else { None },
                                ra_ms: if is_ra { duration_ms } else { 0 },
                                dec_dir: if !is_ra { Some(code) } else { None },
                                dec_ms: if !is_ra { duration_ms } else { 0 },
                            });
                        } else if self.mount_state.connected {
                            let _ = self.mount_worker.tx.send(MountCmd::PulseGuide {
                                ra_dir: if is_ra { Some(code) } else { None },
                                ra_ms: if is_ra { duration_ms } else { 0 },
                                dec_dir: if !is_ra { Some(code) } else { None },
                                dec_ms: if !is_ra { duration_ms } else { 0 },
                            });
                        }
                    }
                }
                NinaCmd::SetAlgoParam { axis, name, value } => {
                    if name.eq_ignore_ascii_case("aggressiveness") {
                        let frac = if value > 1.0 { value / 100.0 } else { value }.clamp(0.0, 1.0);
                        if axis == "dec" {
                            self.controller.params.aggression_dec = frac;
                        } else {
                            self.controller.params.aggression_ra = frac;
                        }
                    } else if name.eq_ignore_ascii_case("minmove") {
                        self.controller.params.min_move_arcsec =
                            (value * self.plate_scale()).clamp(0.02, 2.0);
                    }
                }
                NinaCmd::SaveImage => {
                    self.status_line = t(
                        "PHD2 API: save_image requested (logs/argus_saved.fits)",
                        "PHD2-API: save_image angefordert (logs/argus_saved.fits)",
                    )
                    .into();
                }
                NinaCmd::Shutdown => {
                    self.orchestrator.stop();
                    self.looping = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        let size = self
            .cam_info
            .as_ref()
            .map(|c| (c.width, c.height))
            .unwrap_or((1440, 1080));
        self.nina_bridge.sync_state(
            self.cam_info.is_some(),
            self.looping,
            self.orchestrator.active,
            self.paused,
            self.plate_scale(),
            size,
            self.exposure_s,
        );
        let cam_name = self
            .cam_info
            .as_ref()
            .map(|c| c.name.as_str())
            .unwrap_or("Argus Guide Camera");
        let mount_name = if self.mount_state.connected {
            self.mount_state.name.as_str()
        } else {
            "Argus PulseGuide"
        };
        let lock_pos = self
            .orchestrator
            .slots
            .first()
            .map(|s| (s.anchor_x as f64, s.anchor_y as f64));
        let pier = match self.mount_state.side_of_pier {
            1 => "West",
            _ => "East",
        };
        self.nina_bridge.sync_extended(
            self.calib_matrix.valid || self.orchestrator.active,
            self.settling.is_some(),
            self.controller.params.enabled,
            self.cam_info.as_ref().map(|c| c.bin_x).unwrap_or(1),
            cam_name,
            mount_name,
            self.cam_info.as_ref().and_then(|c| c.sensor_temp_c),
            lock_pos,
            self.controller.params.aggression_ra,
            self.controller.params.aggression_dec,
            self.controller.params.min_move_arcsec / self.plate_scale().max(0.05),
            pier,
        );
    }

    fn poll_camera_events(&mut self, ctx: &egui::Context) {
        if let Some(msg) = self.ppec.poll_refinement() {
            self.status_line = msg;
        }

        while let Ok(ev) = self.cam_worker.rx.try_recv() {
            match ev {
                CameraEvent::Connected(info) => {
                    if self.cfg.hardware.auto_sync_hardware_optics && info.pixel_size_um > 0.2 {
                        self.cfg.optics.pixel_size_um = info.pixel_size_um;
                    }
                    let mut warnings: Vec<String> = Vec::new();
                    let requested_bin = self.cfg.hardware.camera_binning;
                    if requested_bin != info.bin_x {
                        let bins_txt: Vec<String> = info
                            .supported_bins
                            .iter()
                            .map(|b| format!("{b}×{b}"))
                            .collect();
                        warnings.push(if is_de() {
                            format!(
                                "Bin {requested_bin}×{requested_bin} wird von {} nicht unterstützt (unterstützt: {}) — auf {}×{} gesetzt.",
                                info.name,
                                bins_txt.join(", "),
                                info.bin_x,
                                info.bin_y
                            )
                        } else {
                            format!(
                                "Bin {requested_bin}×{requested_bin} is not supported by {} (supported: {}) — reset to {}×{}.",
                                info.name,
                                bins_txt.join(", "),
                                info.bin_x,
                                info.bin_y
                            )
                        });
                        self.cfg.hardware.camera_binning = info.bin_x;
                    }
                    if let (Some(req_g), Some(lo), Some(hi)) =
                        (self.cfg.hardware.camera_gain, info.gain_min, info.gain_max)
                    {
                        if req_g < lo || req_g > hi {
                            let eff_g = info.gain.unwrap_or_else(|| req_g.clamp(lo, hi));
                            warnings.push(if is_de() {
                                format!(
                                    "Gain {req_g} außerhalb des Bereichs von {} (unterstützt: {lo}–{hi}) — auf {eff_g} begrenzt.",
                                    info.name
                                )
                            } else {
                                format!(
                                    "Gain {req_g} is outside {}'s supported range ({lo}–{hi}) — clamped to {eff_g}.",
                                    info.name
                                )
                            });
                        }
                    }
                    self.cam_param_warning = if warnings.is_empty() {
                        None
                    } else {
                        Some(warnings.join(" "))
                    };
                    if let Some(g) = info.gain {
                        self.gain_input = g;
                        self.cfg.hardware.camera_gain = Some(g);
                    }
                    let loaded_dark = self.dark_cal.try_load_for_exposure(
                        "mounts",
                        info.width,
                        info.height,
                        self.exposure_s,
                    );
                    if loaded_dark {
                        self.sync_dark_hotpixels_to_map();
                    }
                    self.status_line = format!(
                        "{}: {} ({}×{}, {}){}",
                        t("Connected", "Verbunden"),
                        info.name,
                        info.width,
                        info.height,
                        info.driver_label,
                        if loaded_dark {
                            t(" | Master Dark + BPM loaded", " | Master-Dark + BPM geladen")
                        } else {
                            ""
                        }
                    );
                    self.cam_info = Some(info);
                    self.last_error = None;
                }
                CameraEvent::InfoUpdated(info) => {
                    if self.cfg.hardware.auto_sync_hardware_optics && info.pixel_size_um > 0.2 {
                        self.cfg.optics.pixel_size_um = info.pixel_size_um;
                    }
                    self.cfg.hardware.camera_binning = info.bin_x;
                    if let Some(g) = info.gain {
                        self.gain_input = g;
                        self.cfg.hardware.camera_gain = Some(g);
                    }
                    if self.dark_cal.try_load_for_exposure(
                        "mounts",
                        info.width,
                        info.height,
                        self.exposure_s,
                    ) {
                        self.sync_dark_hotpixels_to_map();
                    }
                    self.status_line = if is_de() {
                        format!("Kamera aktualisiert: {}×{} (Bin {}×{})", info.width, info.height, info.bin_x, info.bin_y)
                    } else {
                        format!("Camera updated: {}×{} (Bin {}×{})", info.width, info.height, info.bin_x, info.bin_y)
                    };
                    self.cam_info = Some(info);
                }
                CameraEvent::Temperature(temp) => {
                    if let Some(info) = self.cam_info.as_mut() {
                        info.sensor_temp_c = temp;
                    }
                }
                CameraEvent::Disconnected => {
                    self.cam_info = None;
                    self.looping = false;
                    self.paused = false;
                    self.orchestrator.stop();
                    self.phd2_logger.end_session();
                    self.reset_temporal_state();
                    self.wizard.abort();
                    self.status_line = t("Camera disconnected", "Kamera getrennt").into();
                }
                CameraEvent::Frame(mut frame) => {
                    self.last_frame_id = frame.frame_id;
                    self.last_readout_ms = frame.readout_ms;
                    self.last_cam_frame_at = Some(Instant::now());
                    if self.cam_watchdog_tripped {
                        self.cam_watchdog_tripped = false;
                        append_session_log("INFO", "Kamera-Frames wieder aktiv.");
                    }

                    // Aktiver Sensor-Dark-Scan (Kappe drauf!) -> Multi-Exposure Library + RTS-Maske
                    if self.dark_cal.is_scanning() {
                        let res = self.dark_cal.feed_frame_library(&frame, "mounts");
                        match res {
                            DarkFeedResult::AdvanceExposure {
                                finished_exp_ms,
                                next_exp_s,
                                step_index,
                                total_steps,
                            } => {
                                self.exposure_s = next_exp_s;
                                let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                                    active: true,
                                    exposure_s: next_exp_s,
                                });
                                self.sync_dark_hotpixels_to_map();
                                self.status_line = if is_de() {
                                    format!(
                                        "🌑 Dunkelbild-Bibliothek: {:.2}s gespeichert -> starte Stufe {step_index}/{total_steps} ({next_exp_s:.2}s)...",
                                        finished_exp_ms as f64 / 1000.0
                                    )
                                } else {
                                    format!(
                                        "🌑 Dark Library: {:.2}s saved -> starting tier {step_index}/{total_steps} ({next_exp_s:.2}s)...",
                                        finished_exp_ms as f64 / 1000.0
                                    )
                                };
                            }
                            DarkFeedResult::FinishedAll { completed_steps } => {
                                // Ursprüngliche Belichtungszeit wiederherstellen & passendes Dark laden
                                self.exposure_s = self.dark_prev_exposure_s;
                                let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                                    active: true,
                                    exposure_s: self.exposure_s,
                                });
                                let _ = self.dark_cal.try_load_for_exposure(
                                    "mounts",
                                    frame.width,
                                    frame.height,
                                    self.exposure_s,
                                );
                                self.sync_dark_hotpixels_to_map();
                                self.dark_cap_remove_notice = true;
                                if let Some(ref prof) = self.dark_cal.profile {
                                    self.status_line = if is_de() {
                                        format!(
                                            "✅ Dunkelbild-Bibliothek fertig ({completed_steps} Stufe(n))! σ={:.2} ADU | {} HP | {} RTS — Kappe jetzt abnehmen!",
                                            prof.read_noise_adu, prof.static_hp_count, prof.rts_pixel_count
                                        )
                                    } else {
                                        format!(
                                            "✅ Dark Library complete ({completed_steps} tier(s))! σ={:.2} ADU | {} HP | {} RTS — remove dust cap now!",
                                            prof.read_noise_adu, prof.static_hp_count, prof.rts_pixel_count
                                        )
                                    };
                                }
                            }
                            DarkFeedResult::Collecting | DarkFeedResult::Idle => {
                                let (got, tot) = self.dark_cal.progress();
                                let (s_idx, s_tot, s_exp) = self.dark_cal.sequence_progress();
                                self.status_line = if is_de() {
                                    format!("🌑 Dunkelbild-Bibliothek Stufe {s_idx}/{s_tot} ({s_exp:.2}s): {got}/{tot} Bilder...")
                                } else {
                                    format!("🌑 Dark Library tier {s_idx}/{s_tot} ({s_exp:.2}s): {got}/{tot} frames...")
                                };
                            }
                        }
                        self.viewport.update_frame(ctx, &frame);
                        continue;
                    }

                    if self.dark_cal.has_profile() && self.dark_cal.enabled {
                        self.dark_cal.apply(&mut frame);
                    } else if self.hotpixel_clean_enabled && !self.wizard.is_scanning_hotpixels() {
                        self.wizard.clean_hot_pixels(&mut frame);
                    }

                    if self.wizard.is_running() && !self.mount_state.slewing {
                        self.orchestrator.stop();
                        let raw_stars = detect_stars(&frame, 24);
                        self.detected_stars = self.orchestrator.filter_banned_stars(&raw_stars);
                        let plate_scale = self.plate_scale();
                        if let Some(wp) = self.wizard.on_frame(
                            &frame,
                            &self.detected_stars,
                            plate_scale,
                            self.master_clock,
                            self.mount_state.dec_deg,
                            self.mount_state.side_of_pier,
                        ) {
                            self.send_pulse_logged(
                                "WIZ",
                                wp.ra_dir,
                                wp.ra_ms,
                                wp.dec_dir,
                                wp.dec_ms,
                                t("Calibration step", "Kalibrier-Schritt").into(),
                            );
                        }
                        // Proaktiver Hintergrund-Scanner nach einfliegenden Kometen / bewegten Objekten (△)
                    self.update_proactive_sky_scanner(&frame);

                    // Kometen-Vektor-Messung (relativ zum starren Sternen-Mesh -> immun gegen Montierungs-PE & Seeing!)
                    let comet_ps = self.plate_scale();
                    let comet_cal = self.active_calib_matrix();
                    if let Some(ref mut ct) = self.comet_tracker {
                        if ct.phase == CometPhase::Measuring && !self.mount_state.slewing {
                            let m = measure_local_star(&frame, ct.pos_x, ct.pos_y);
                            if m.snr >= 2.5 {
                                ct.pos_x = m.cx;
                                ct.pos_y = m.cy;
                            }
                            self.inspected_pos = Some((ct.pos_x, ct.pos_y));
                            self.inspected_metrics = Some(m.clone());

                            // Aktuelle Verschiebung des starren Hintergrund-Sternen-Meshes bestimmen
                            let (mesh_dx, mesh_dy) = if self.orchestrator.active {
                                (
                                    self.orchestrator.last_fused_dx_px as f64,
                                    self.orchestrator.last_fused_dy_px as f64,
                                )
                            } else {
                                // Ohne aktives Guiding: Median-Versatz der Hintergrundsterne gegen t=0
                                let mut dxs = Vec::new();
                                let mut dys = Vec::new();
                                for &(ax, ay) in &ct.bg_anchors {
                                    if let Some(best) = self
                                        .detected_stars
                                        .iter()
                                        .min_by(|a, b| {
                                            let da = (a.x - ax).hypot(a.y - ay);
                                            let db = (b.x - ax).hypot(b.y - ay);
                                            da.total_cmp(&db)
                                        })
                                        .filter(|s| (s.x - ax).hypot(s.y - ay) < 18.0)
                                    {
                                        dxs.push((best.x - ax) as f64);
                                        dys.push((best.y - ay) as f64);
                                    }
                                }
                                if dxs.is_empty() {
                                    (0.0, 0.0)
                                } else {
                                    dxs.sort_by(|a, b| a.total_cmp(b));
                                    dys.sort_by(|a, b| a.total_cmp(b));
                                    (dxs[dxs.len() / 2], dys[dys.len() / 2])
                                }
                            };

                            let t_rel = ct.started_at.elapsed().as_secs_f64();
                            let rel_x = ct.pos_x as f64 - mesh_dx;
                            let rel_y = ct.pos_y as f64 - mesh_dy;
                            ct.samples.push((t_rel, rel_x, rel_y));

                            if let Some((vx, vy, r2)) = fit_linear_velocity_2d(&ct.samples) {
                                ct.vx_px_s = vx;
                                ct.vy_px_s = vy;
                                ct.r2 = r2;
                                let (ra_m, dec_m) = comet_cal.sensor_to_mount(
                                    vx * comet_ps * 60.0,
                                    vy * comet_ps * 60.0,
                                    self.mount_state.side_of_pier,
                                    self.auto_pier_flip,
                                );
                                ct.ra_as_min = ra_m.clamp(-180.0, 180.0);
                                ct.dec_as_min = dec_m.clamp(-180.0, 180.0);
                            }

                            if t_rel >= ct.measure_duration_s && ct.samples.len() >= 6 {
                                ct.phase = CometPhase::VectorLocked;
                                self.phd2_logger.log_info(&format!(
                                    "Comet vector locked: RA {:+.2}\"/min, DEC {:+.2}\"/min (R2={:.2})",
                                    ct.ra_as_min, ct.dec_as_min, ct.r2
                                ));
                                self.status_line = if is_de() {
                                    format!(
                                        "☄ Kometen-Vektor verriegelt! RA {:+.2}\"/min, DEC {:+.2}\"/min (R² {:.0}%) — 20 Sterne führen jetzt exakt mit!",
                                        ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                                    )
                                } else {
                                    format!(
                                        "☄ Comet vector locked! RA {:+.2}\"/min, DEC {:+.2}\"/min (R² {:.0}%) — 20 stars tracking smoothly!",
                                        ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                                    )
                                };
                            } else {
                                self.status_line = if is_de() {
                                    format!(
                                        "☄ Messe Kometen-Vektor gegen Sternen-Gitter: {:.0}/{:.0}s | ({:+.1}, {:+.1}) \"/min (R² {:.0}%)",
                                        t_rel, ct.measure_duration_s, ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                                    )
                                } else {
                                    format!(
                                        "☄ Measuring comet vector against star mesh: {:.0}/{:.0}s | ({:+.1}, {:+.1}) \"/min (R² {:.0}%)",
                                        t_rel, ct.measure_duration_s, ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                                    )
                                };
                            }
                        }
                    }

                    // Interaktiver Stern-Inspektor & Rechtsklick-Kandidaten-Scan auf dem Live-Frame aktualisieren
                    if let Some(ref mut scan) = self.star_scan {
                        let m = measure_local_star(&frame, scan.cx, scan.cy);
                        self.inspected_pos = Some((m.cx, m.cy));
                        self.inspected_metrics = Some(m.clone());
                        if !scan.done {
                            // Schwerpunkt sanft nachführen, falls es einen klaren Peak gibt
                            if m.snr >= 3.5 {
                                scan.cx = m.cx;
                                scan.cy = m.cy;
                            }
                            scan.samples.push(m);
                            if scan.samples.len() >= scan.target_frames {
                                let nf = scan.samples.len() as f32;
                                let mean_x = scan.samples.iter().map(|s| s.cx).sum::<f32>() / nf;
                                let mean_y = scan.samples.iter().map(|s| s.cy).sum::<f32>() / nf;
                                let var_pos = scan
                                    .samples
                                    .iter()
                                    .map(|s| (s.cx - mean_x).powi(2) + (s.cy - mean_y).powi(2))
                                    .sum::<f32>()
                                    / nf;
                                scan.jitter_px = var_pos.sqrt();
                                scan.mean_snr = scan.samples.iter().map(|s| s.snr).sum::<f32>() / nf;
                                scan.mean_fwhm_px =
                                    scan.samples.iter().map(|s| s.fwhm_px).sum::<f32>() / nf;
                                scan.max_sat = scan
                                    .samples
                                    .iter()
                                    .map(|s| s.sat_ratio)
                                    .fold(0.0_f32, f32::max);
                                scan.cx = mean_x;
                                scan.cy = mean_y;
                                scan.done = true;

                                // Argus-Empfehlung berechnen
                                if scan.mean_snr < 4.5 {
                                    scan.verdict = StarVerdict::NotRecommended;
                                    scan.reason = if is_de() {
                                        format!("Zu schwach / kein klarer Stern (SNR {:.1} < 4.5) — hohes Rauschrisiko.", scan.mean_snr)
                                    } else {
                                        format!("Too faint / no clear star (SNR {:.1} < 4.5) — high noise risk.", scan.mean_snr)
                                    };
                                } else if scan.mean_fwhm_px < 1.15 {
                                    scan.verdict = StarVerdict::NotRecommended;
                                    scan.reason = if is_de() {
                                        format!("Hotpixel-Verdacht (FWHM {:.2} px < 1.15 px — zu punktförmig für echten Stern).", scan.mean_fwhm_px)
                                    } else {
                                        format!("Suspected hot pixel (FWHM {:.2} px < 1.15 px — too sharp for a real star).", scan.mean_fwhm_px)
                                    };
                                } else if scan.max_sat >= 0.98 {
                                    scan.verdict = StarVerdict::NotRecommended;
                                    scan.reason = t(
                                        "Heavily saturated (≥ 98% max ADU, flat-top) — inaccurate centroid.",
                                        "Stark gesättigt (≥ 98 % Max-ADU, abgeflacht) — ungenauer Schwerpunkt.",
                                    )
                                    .into();
                                } else if scan.mean_snr >= 9.0
                                    && scan.jitter_px <= 0.70
                                    && scan.max_sat < 0.92
                                {
                                    scan.verdict = StarVerdict::Recommended;
                                    scan.reason = if is_de() {
                                        format!("Stabiler Stern (SNR {:.1}, Jitter {:.2} px, FWHM {:.2} px) — ideal für V4.2 + Hive!", scan.mean_snr, scan.jitter_px, scan.mean_fwhm_px)
                                    } else {
                                        format!("Stable star (SNR {:.1}, jitter {:.2} px, FWHM {:.2} px) — ideal for V4.2 + Hive!", scan.mean_snr, scan.jitter_px, scan.mean_fwhm_px)
                                    };
                                } else {
                                    scan.verdict = StarVerdict::Marginal;
                                    scan.reason = if is_de() {
                                        format!("Bedingt geeignet (SNR {:.1}, Jitter {:.2} px, Sätt. {:.0}%) — V4.2 schafft das, aber etwas unruhiger.", scan.mean_snr, scan.jitter_px, scan.max_sat * 100.0)
                                    } else {
                                        format!("Marginal candidate (SNR {:.1}, jitter {:.2} px, sat. {:.0}%) — usable by V4.2, slightly noisier.", scan.mean_snr, scan.jitter_px, scan.max_sat * 100.0)
                                    };
                                }
                            }
                        }
                    } else if let Some(slot_id) = self.inspected_slot_id {
                        if let Some(slot) = self.orchestrator.slot_by_id(slot_id) {
                            let (sx, sy) = (slot.pred_x, slot.pred_y);
                            self.inspected_pos = Some((sx, sy));
                            self.inspected_metrics = Some(measure_local_star(&frame, sx, sy));
                        } else {
                            self.inspected_slot_id = None;
                        }
                    } else if let Some((ix, iy)) = self.inspected_pos {
                        let m = measure_local_star(&frame, ix, iy);
                        self.inspected_metrics = Some(m);
                    }

                    if let Some((zx, zy)) = self.inspected_pos {
                        self.viewport.update_star_zoom(ctx, &frame, zx, zy, 32);
                    }

                    self.viewport.update_frame(ctx, &frame);
                    let psf_prev = self
                        .inspected_slot_id
                        .and_then(|id| self.orchestrator.psf_map_preview_for_slot(id))
                        .or_else(|| self.orchestrator.best_psf_map_preview());
                    self.viewport.update_psf_preview(ctx, psf_prev);
                        continue;
                    }

                    if self.orchestrator.active && !self.mount_state.slewing {
                        let plate_scale = self.plate_scale();
                        // Differential Flexure / Kometen-Vektor Lock-Shift:
                        // Verschiebt alle 20 Stern-Anker kontinuierlich subpixel-genau gegen das starre Mesh!
                        let (mut shift_ra_as_min, mut shift_dec_as_min) =
                            if self.cfg.guiding.flexure_enabled {
                                (
                                    self.cfg.guiding.flexure_ra_arcsec_min,
                                    self.cfg.guiding.flexure_dec_arcsec_min,
                                )
                            } else {
                                (0.0, 0.0)
                            };
                        if let Some(ref ct) = self.comet_tracker {
                            if ct.phase == CometPhase::VectorLocked {
                                // Komet bewegt sich (+ra, +dec) relativ zu Sternen -> Stern-Anker laufen (-ra, -dec)!
                                shift_ra_as_min -= ct.ra_as_min;
                                shift_dec_as_min -= ct.dec_as_min;
                            }
                        }
                        if !self.paused
                            && self.settling.is_none()
                            && self.cloud_lost_since.is_none()
                            && (shift_ra_as_min.abs() > 1e-4 || shift_dec_as_min.abs() > 1e-4)
                        {
                            let dt_min = frame.exposure_s.clamp(0.05, 15.0) / 60.0;
                            let d_ra_as = shift_ra_as_min * dt_min;
                            let d_dec_as = shift_dec_as_min * dt_min;
                            let (dx_as, dy_as) = self.active_calib_matrix().mount_to_sensor(
                                d_ra_as,
                                d_dec_as,
                                self.mount_state.side_of_pier,
                                self.auto_pier_flip,
                            );
                            let inv_ps = 1.0 / plate_scale.max(0.01);
                            self.orchestrator
                                .apply_lock_shift((dx_as * inv_ps) as f32, (dy_as * inv_ps) as f32);
                        }
                        // V4 Pause- & Dither-Schutz: Bei aktiver Pause (Autofokus) oder Settling-Bewegung
                        // wird die 2D-PSF-Karte eingefroren, damit keine Bewegungsstriche sie verunreinigen!
                        self.orchestrator.freeze_memory = self.paused || self.settling.is_some();
                        match self.orchestrator.process_frame(
                            &frame,
                            &mut self.model_mgr,
                            plate_scale,
                        ) {
                            Ok(Some(mut meas)) => {
                                self.diag_dumped_for_current_loss = false;
                                if self.cfg.guiding.auto_exposure_enabled {
                                    let ae_stars = detect_stars(&frame, 16);
                                    self.evaluate_auto_exposure(&ae_stars);
                                }
                                // Opt-In anonymisierte Trainingsdaten (32×32 Stern-Patch alle 10s, nur wenn Nutzer zugestimmt hat)
                                if self.cfg.cloud.training_opt_in && !self.paused && self.settling.is_none() {
                                    if let Some(slot) = self
                                        .orchestrator
                                        .slots
                                        .iter()
                                        .find(|s| !s.banned && !s.gated_out)
                                    {
                                        let seeing_as = slot.seeing_rms_px * plate_scale as f32;
                                        let fwhm_est = (slot.seeing_rms_px * 2.355).max(1.0);
                                        let snr_est = (1.0 / slot.sigma_x.hypot(slot.sigma_y).max(0.01)).min(250.0);
                                        self.training_collector.maybe_capture_star_patch(
                                            &frame.pixels,
                                            frame.width,
                                            frame.height,
                                            slot.pred_x,
                                            slot.pred_y,
                                            fwhm_est,
                                            snr_est,
                                            slot.pred_x - slot.anchor_x,
                                            slot.pred_y - slot.anchor_y,
                                            seeing_as,
                                            frame.exposure_s,
                                            plate_scale,
                                            &self.cfg.optics.telescope_type,
                                            &self.cfg.optics.filter_type,
                                        );
                                    }
                                }
                                if self.cloud_lost_since.take().is_some() {
                                    self.cloud_coasting_pulses = 0;
                                    self.controller.recover_from_cloud();
                                    self.status_line = t(
                                        "☀ Stars returned — optical guiding active again",
                                        "☀ Sterne zurück — Optisches Guiding wieder aktiv",
                                    )
                                    .into();
                                }

                                // Sensor-(dx, dy) über 2D-Kalibrierungsmatrix & Pier-Seite auf RA/DEC drehen!
                                let (ra_m, dec_m) = self.active_calib_matrix().sensor_to_mount(
                                    meas.ra_arcsec as f64,
                                    meas.dec_arcsec as f64,
                                    self.mount_state.side_of_pier,
                                    self.auto_pier_flip,
                                );
                                meas.ra_arcsec = ra_m as f32;
                                meas.dec_arcsec = dec_m as f32;

                                // Echtes N.I.N.A.-Settling überwachen (pixels / time / timeout)
                                if let Some(ref mut st) = self.settling {
                                    let now = Instant::now();
                                    let dist_px = ra_m.hypot(dec_m) / plate_scale.max(0.01);
                                    st.total_frames += 1;
                                    st.last_dist_px = dist_px;
                                    if dist_px <= st.params.pixels {
                                        st.in_range_since.get_or_insert(now);
                                    } else {
                                        st.in_range_since = None;
                                    }
                                    let in_range_s = st
                                        .in_range_since
                                        .map(|t| now.duration_since(t).as_secs_f64())
                                        .unwrap_or(0.0);
                                    let elapsed_s = now.duration_since(st.started_at).as_secs_f64();
                                    self.nina_bridge.broadcast_settling(
                                        dist_px,
                                        in_range_s,
                                        st.params.time_s,
                                        true,
                                    );
                                    if in_range_s >= st.params.time_s {
                                        let (tf, df) = (st.total_frames, st.dropped_frames);
                                        self.settling = None;
                                        self.nina_bridge
                                            .broadcast_settle_done_status(0, None, tf, df);
                                        self.status_line = t(
                                            "✅ N.I.N.A. settling complete",
                                            "✅ N.I.N.A. Beruhigung abgeschlossen",
                                        )
                                        .into();
                                    } else if elapsed_s >= st.params.timeout_s {
                                        let (tf, df) = (st.total_frames, st.dropped_frames);
                                        self.settling = None;
                                        self.nina_bridge.broadcast_settle_done_status(
                                            1,
                                            Some(t("Settling timeout exceeded", "Beruhigungs-Timeout überschritten")),
                                            tf,
                                            df,
                                        );
                                        self.status_line =
                                            "⚠ N.I.N.A. Settling Timeout".into();
                                    }
                                }

                                if self.sidereal_relock_active {
                                    // Modus "Sidereal Phase-Re-Lock": Montierung läuft frei auf Sidereal Rate,
                                    // V4 wärmt sich auf den neuen Sternen auf UND PPEC mappt die reine Himmelskurve
                                    // auf die bekannte Montierungs-Signatur!
                                    let t_s = self.master_clock.elapsed().as_secs_f64();
                                    let locked = self.ppec.feed_relock_sample(t_s, ra_m);
                                    self.last_applied_ra_arcsec = 0.0;
                                    self.last_applied_dec_arcsec = 0.0;
                                    self.last_ppec_ff_arcsec = 0.0;
                                    if locked {
                                        self.sidereal_relock_active = false;
                                        self.orchestrator.rezero_anchors_to_current();
                                        self.controller.reset();
                                        self.corrector.reset();
                                        let st = self.ppec.relock_status();
                                        self.status_line = format!("✅ {}", st.status_text);
                                    }
                                } else if !self.paused {
                                    // Umschaltbare zeitliche Korrektur: Klassisch (Kalman) vs. Stage-3 KI-Korrektor
                                    let (eff_ra, eff_dec) = match self.temporal_mode {
                                        TemporalMode::ClassicKalman => {
                                            self.controller.params.use_kalman =
                                                self.use_kalman_pref;
                                            (ra_m, dec_m)
                                        }
                                        TemporalMode::NeuralCorrector => {
                                            // Stage-3 KI entstört die Messung und arbeitet MIT Kalman zusammen!
                                            self.controller.params.use_kalman =
                                                self.use_kalman_pref;
                                            self.corrector.correct(CorrectorInput {
                                                meas_ra: ra_m,
                                                meas_dec: dec_m,
                                                sigma_ra: meas.sigma_ra_arcsec as f64,
                                                sigma_dec: meas.sigma_dec_arcsec as f64,
                                                prev_pulse_ra: self.last_applied_ra_arcsec,
                                                prev_pulse_dec: self.last_applied_dec_arcsec,
                                                ppec_ff_ra: self.last_ppec_ff_arcsec,
                                                dt_s: frame.exposure_s,
                                                used_ratio: meas.used_slots as f64
                                                    / meas.total_slots.max(1) as f64,
                                                ppec_active: self.ppec_enabled,
                                            })
                                        }
                                    };

                                    let mut pulse = self.controller.step(
                                        eff_ra,
                                        eff_dec,
                                        meas.sigma_ra_arcsec as f64,
                                        meas.sigma_dec_arcsec as f64,
                                        frame.exposure_s,
                                    );

                                    // cos(Dec)-Skalierung für RA-Pulse
                                    let cos_scale = if self.mount_state.connected {
                                        self.calib_matrix
                                            .ra_cos_dec_scale(self.mount_state.dec_deg)
                                    } else {
                                        1.0
                                    };

                                    let mut ff_as = 0.0;
                                    if self.ppec_enabled && self.controller.params.enabled {
                                        let t_s = self.master_clock.elapsed().as_secs_f64();
                                        ff_as = self.ppec.update_and_predict(
                                            t_s,
                                            frame.exposure_s,
                                            ra_m,
                                            self.last_applied_ra_arcsec,
                                        );
                                        let rate =
                                            self.controller.params.guide_rate_arcsec_s.max(0.5);
                                        let ff_ms = (ff_as / rate * 1000.0).round() as i32;
                                        pulse.ra_signed_ms =
                                            (pulse.ra_signed_ms + ff_ms).clamp(-1500, 1500);
                                    }
                                    self.last_ppec_ff_arcsec = ff_as;

                                    let scaled_ra_ms = ((pulse.ra_signed_ms as f64) * cos_scale)
                                        .round()
                                        .clamp(-1500.0, 1500.0)
                                        as i32;
                                    pulse.ra_signed_ms = scaled_ra_ms;
                                    if scaled_ra_ms.abs() >= 15 {
                                        pulse.ra_dir =
                                            Some(if scaled_ra_ms > 0 { 2 } else { 3 });
                                        pulse.ra_ms = scaled_ra_ms.unsigned_abs();
                                    } else {
                                        pulse.ra_dir = None;
                                        pulse.ra_ms = 0;
                                    }

                                    // Effektive Himmels-Verschiebung in RA & DEC für PPEC / Stage-3 rückrechnen
                                    self.last_applied_ra_arcsec =
                                        (pulse.ra_signed_ms as f64 / 1000.0)
                                            * self.controller.params.guide_rate_arcsec_s
                                            / cos_scale;
                                    self.last_applied_dec_arcsec =
                                        (pulse.dec_signed_ms as f64 / 1000.0)
                                            * self.controller.params.guide_rate_arcsec_s;

                                    meas.pulse_ra_ms = pulse.ra_signed_ms;
                                    meas.pulse_dec_ms = pulse.dec_signed_ms;

                                    // PHD2-kompatibles GuideLog mitschreiben (Distanzen in Pixeln!)
                                    let inv_ps = 1.0 / plate_scale.max(0.01);
                                    let avg_snr = self
                                        .detected_stars
                                        .iter()
                                        .take(meas.used_slots.max(1))
                                        .map(|s| s.snr as f64)
                                        .sum::<f64>()
                                        / meas.used_slots.max(1) as f64;
                                    self.phd2_logger.log_step(GuideLogStep {
                                        frame: frame.frame_id,
                                        time_s: 0.0,
                                        dx_px: ra_m * inv_ps,
                                        dy_px: dec_m * inv_ps,
                                        ra_raw_px: ra_m * inv_ps,
                                        dec_raw_px: dec_m * inv_ps,
                                        ra_guide_px: eff_ra * inv_ps,
                                        dec_guide_px: eff_dec * inv_ps,
                                        ra_ms: pulse.ra_ms,
                                        ra_dir: pulse.ra_dir,
                                        dec_ms: pulse.dec_ms,
                                        dec_dir: pulse.dec_dir,
                                        star_mass: (meas.used_slots as u32) * 2500,
                                        snr: avg_snr.clamp(1.0, 999.0),
                                        error_code: 0,
                                    });

                                    if pulse.ra_dir.is_some() || pulse.dec_dir.is_some() {
                                        let bl_tag = if self.controller.last_backlash_kick_ms > 0 {
                                            format!(" | BL +{}ms", self.controller.last_backlash_kick_ms)
                                        } else {
                                            String::new()
                                        };
                                        let note = format!(
                                            "RA {:+.2}\" DEC {:+.2}\" | PPEC {:+.2}\"{}",
                                            ra_m, dec_m, ff_as, bl_tag
                                        );
                                        let src = if self.settling.is_some() {
                                            "SETTLE"
                                        } else {
                                            "GUIDE"
                                        };
                                        self.send_pulse_logged(
                                            src,
                                            pulse.ra_dir,
                                            pulse.ra_ms,
                                            pulse.dec_dir,
                                            pulse.dec_ms,
                                            note,
                                        );
                                    }
                                } else {
                                    self.last_applied_ra_arcsec = 0.0;
                                    self.last_applied_dec_arcsec = 0.0;
                                    self.last_ppec_ff_arcsec = 0.0;
                                }

                                self.nina_bridge.publish_guide_step(
                                    meas.frame_id,
                                    meas.ra_arcsec,
                                    meas.dec_arcsec,
                                    meas.pulse_ra_ms,
                                    meas.pulse_dec_ms,
                                    plate_scale,
                                    meas.used_slots,
                                );
                                self.graph_panel.push(meas);
                            }
                            Ok(None) => {
                                // Alle Sterne durch Wolken verdeckt -> V4-Gedächtnis einfrieren & Blind-PPEC+Drift-Überbrückung!
                                self.orchestrator.freeze_memory = true;
                                let lost_t0 = *self.cloud_lost_since.get_or_insert_with(Instant::now);
                                let cloud_s = lost_t0.elapsed().as_secs_f64();

                                if let Some(ref mut st) = self.settling {
                                    st.total_frames += 1;
                                    st.dropped_frames += 1;
                                    st.in_range_since = None;
                                    self.nina_bridge.broadcast_settling(
                                        99.0,
                                        0.0,
                                        st.params.time_s,
                                        false,
                                    );
                                    if st.started_at.elapsed().as_secs_f64() >= st.params.timeout_s {
                                        let (tf, df) = (st.total_frames, st.dropped_frames);
                                        self.settling = None;
                                        self.nina_bridge.broadcast_settle_done_status(
                                            1,
                                            Some("Settling Timeout (Wolken / Sternverlust)"),
                                            tf,
                                            df,
                                        );
                                    }
                                }

                                if !self.paused
                                    && !self.sidereal_relock_active
                                    && self.cloud_coasting_enabled
                                    && self.controller.params.enabled
                                {
                                    let t_s = self.master_clock.elapsed().as_secs_f64();
                                    let ff_as = if self.ppec_enabled {
                                        self.ppec.predict_blind_feedforward(t_s, frame.exposure_s)
                                    } else {
                                        0.0
                                    };
                                    self.last_ppec_ff_arcsec = ff_as;
                                    let mut pulse = self.controller.blind_coast_step(
                                        ff_as,
                                        frame.exposure_s,
                                        cloud_s,
                                    );
                                    let cos_scale = if self.mount_state.connected {
                                        self.calib_matrix
                                            .ra_cos_dec_scale(self.mount_state.dec_deg)
                                    } else {
                                        1.0
                                    };
                                    let scaled_ra_ms = ((pulse.ra_signed_ms as f64) * cos_scale)
                                        .round()
                                        .clamp(-1200.0, 1200.0)
                                        as i32;
                                    if scaled_ra_ms.abs() >= 15 {
                                        pulse.ra_dir =
                                            Some(if scaled_ra_ms > 0 { 2 } else { 3 });
                                        pulse.ra_ms = scaled_ra_ms.unsigned_abs();
                                        pulse.ra_signed_ms = scaled_ra_ms;
                                    } else {
                                        pulse.ra_dir = None;
                                        pulse.ra_ms = 0;
                                        pulse.ra_signed_ms = 0;
                                    }

                                    if pulse.ra_dir.is_some() || pulse.dec_dir.is_some() {
                                        self.cloud_coasting_pulses += 1;
                                        self.send_pulse_logged(
                                            "BLIND",
                                            pulse.ra_dir,
                                            pulse.ra_ms,
                                            pulse.dec_dir,
                                            pulse.dec_ms,
                                            format!("Wolken-Coasting {:.0}s | PPEC {:+.2}\"", cloud_s, ff_as),
                                        );
                                    }
                                    self.status_line = if cloud_s <= 180.0 {
                                        if is_de() {
                                            format!("☁ Wolken-Überbrückung (Blind PPEC + Drift, {:.0}s | {} Pulse)", cloud_s, self.cloud_coasting_pulses)
                                        } else {
                                            format!("☁ Cloud Coasting (Blind PPEC + Drift, {:.0}s | {} pulses)", cloud_s, self.cloud_coasting_pulses)
                                        }
                                    } else {
                                        let err_msg = if is_de() {
                                            format!("Sternverlust-Fehler: Wolken > 180s — Überbrückung pausiert ({:.0}s)", cloud_s)
                                        } else {
                                            format!("Star-Lost Error: Clouds > 180s — blind coasting paused ({:.0}s)", cloud_s)
                                        };
                                        if self.last_error.is_none() {
                                            append_session_log("ERROR", &err_msg);
                                            self.last_error = Some(err_msg.clone());
                                        }
                                        self.save_starlost_diagnostic(&frame, cloud_s, &err_msg);
                                        format!("☁ {err_msg}")
                                    };
                                } else {
                                    self.status_line = if is_de() {
                                        format!("☁ Alle Sterne verdeckt ({:.0}s) — warte auf klare Sicht...", cloud_s)
                                    } else {
                                        format!("☁ All stars obscured ({:.0}s) — waiting for clear sky...", cloud_s)
                                    };
                                    // Ohne Blind-Coasting: nach 8 s echtem Totalverlust in Error-State + 1× Diagnose-FITS!
                                    if cloud_s >= 8.0 && !self.paused && !self.sidereal_relock_active {
                                        let err_msg = if is_de() {
                                            format!("Sternverlust-Fehler: Alle Sterne seit {:.0}s verloren (Wolken-Überbrückung aus)", cloud_s)
                                        } else {
                                            format!("Star-Lost Error: All stars lost for {:.0}s (cloud coasting disabled)", cloud_s)
                                        };
                                        if self.last_error.is_none() {
                                            append_session_log("ERROR", &err_msg);
                                            self.last_error = Some(err_msg.clone());
                                        }
                                        self.save_starlost_diagnostic(&frame, cloud_s, &err_msg);
                                    }
                                }
                                self.nina_bridge
                                    .broadcast_star_lost(frame.frame_id, &self.status_line);
                            }
                            Err(e) => {
                                self.last_error = Some(format!("{}: {e:#}", t("Inference error", "Inferenz-Fehler")));
                            }
                        }
                    } else {
                        let target_stars = self
                            .model_mgr
                            .recommended_stars_for_budget(self.cfg.model.frame_budget_ms)
                            .map(|(n, _)| n)
                            .unwrap_or(10)
                            .min(self.cfg.model.max_stars);
                        let raw_stars = detect_stars(&frame, target_stars);
                        self.detected_stars = self.orchestrator.filter_banned_stars(&raw_stars);
                        self.evaluate_auto_exposure(&self.detected_stars.clone());

                        // Auto-Lock für Sidereal Phase-Re-Lock direkt auf dem ersten sauberen Bild nach dem Schwenk
                        if self.sidereal_relock_active
                            && !self.mount_state.slewing
                            && !self.detected_stars.is_empty()
                        {
                            if let Some((seq_len, patch_size)) = self
                                .model_mgr
                                .active_manifest()
                                .map(|m| (m.seq_len, m.patch_size))
                            {
                                self.graph_panel.clear();
                                self.controller.reset();
                                self.corrector.reset();
                                self.orchestrator.lock_stars(
                                    &self.detected_stars,
                                    seq_len,
                                    patch_size,
                                );
                            }
                        }
                    }

                    // Proaktiver Hintergrund-Scanner nach einfliegenden Kometen / bewegten Objekten (△)
                    self.update_proactive_sky_scanner(&frame);

                    // Kometen-Vektor-Messung (relativ zum starren Sternen-Mesh -> immun gegen Montierungs-PE & Seeing!)
                    let comet_ps = self.plate_scale();
                    let comet_cal = self.active_calib_matrix();
                    if let Some(ref mut ct) = self.comet_tracker {
                        if ct.phase == CometPhase::Measuring && !self.mount_state.slewing {
                            let m = measure_local_star(&frame, ct.pos_x, ct.pos_y);
                            if m.snr >= 2.5 {
                                ct.pos_x = m.cx;
                                ct.pos_y = m.cy;
                            }
                            self.inspected_pos = Some((ct.pos_x, ct.pos_y));
                            self.inspected_metrics = Some(m.clone());

                            // Aktuelle Verschiebung des starren Hintergrund-Sternen-Meshes bestimmen
                            let (mesh_dx, mesh_dy) = if self.orchestrator.active {
                                (
                                    self.orchestrator.last_fused_dx_px as f64,
                                    self.orchestrator.last_fused_dy_px as f64,
                                )
                            } else {
                                // Ohne aktives Guiding: Median-Versatz der Hintergrundsterne gegen t=0
                                let mut dxs = Vec::new();
                                let mut dys = Vec::new();
                                for &(ax, ay) in &ct.bg_anchors {
                                    if let Some(best) = self
                                        .detected_stars
                                        .iter()
                                        .min_by(|a, b| {
                                            let da = (a.x - ax).hypot(a.y - ay);
                                            let db = (b.x - ax).hypot(b.y - ay);
                                            da.total_cmp(&db)
                                        })
                                        .filter(|s| (s.x - ax).hypot(s.y - ay) < 18.0)
                                    {
                                        dxs.push((best.x - ax) as f64);
                                        dys.push((best.y - ay) as f64);
                                    }
                                }
                                if dxs.is_empty() {
                                    (0.0, 0.0)
                                } else {
                                    dxs.sort_by(|a, b| a.total_cmp(b));
                                    dys.sort_by(|a, b| a.total_cmp(b));
                                    (dxs[dxs.len() / 2], dys[dys.len() / 2])
                                }
                            };

                            let t_rel = ct.started_at.elapsed().as_secs_f64();
                            let rel_x = ct.pos_x as f64 - mesh_dx;
                            let rel_y = ct.pos_y as f64 - mesh_dy;
                            ct.samples.push((t_rel, rel_x, rel_y));

                            if let Some((vx, vy, r2)) = fit_linear_velocity_2d(&ct.samples) {
                                ct.vx_px_s = vx;
                                ct.vy_px_s = vy;
                                ct.r2 = r2;
                                let (ra_m, dec_m) = comet_cal.sensor_to_mount(
                                    vx * comet_ps * 60.0,
                                    vy * comet_ps * 60.0,
                                    self.mount_state.side_of_pier,
                                    self.auto_pier_flip,
                                );
                                ct.ra_as_min = ra_m.clamp(-180.0, 180.0);
                                ct.dec_as_min = dec_m.clamp(-180.0, 180.0);
                            }

                            if t_rel >= ct.measure_duration_s && ct.samples.len() >= 6 {
                                ct.phase = CometPhase::VectorLocked;
                                self.phd2_logger.log_info(&format!(
                                    "Comet vector locked: RA {:+.2}\"/min, DEC {:+.2}\"/min (R2={:.2})",
                                    ct.ra_as_min, ct.dec_as_min, ct.r2
                                ));
                                self.status_line = if is_de() {
                                    format!(
                                        "☄ Kometen-Vektor verriegelt! RA {:+.2}\"/min, DEC {:+.2}\"/min (R² {:.0}%) — 20 Sterne führen jetzt exakt mit!",
                                        ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                                    )
                                } else {
                                    format!(
                                        "☄ Comet vector locked! RA {:+.2}\"/min, DEC {:+.2}\"/min (R² {:.0}%) — 20 stars tracking smoothly!",
                                        ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                                    )
                                };
                            } else {
                                self.status_line = if is_de() {
                                    format!(
                                        "☄ Messe Kometen-Vektor gegen Sternen-Gitter: {:.0}/{:.0}s | ({:+.1}, {:+.1}) \"/min (R² {:.0}%)",
                                        t_rel, ct.measure_duration_s, ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                                    )
                                } else {
                                    format!(
                                        "☄ Measuring comet vector against star mesh: {:.0}/{:.0}s | ({:+.1}, {:+.1}) \"/min (R² {:.0}%)",
                                        t_rel, ct.measure_duration_s, ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                                    )
                                };
                            }
                        }
                    }

                    // Interaktiver Stern-Inspektor & Rechtsklick-Kandidaten-Scan auf dem Live-Frame aktualisieren
                    if let Some(ref mut scan) = self.star_scan {
                        let m = measure_local_star(&frame, scan.cx, scan.cy);
                        self.inspected_pos = Some((m.cx, m.cy));
                        self.inspected_metrics = Some(m.clone());
                        if !scan.done {
                            // Schwerpunkt sanft nachführen, falls es einen klaren Peak gibt
                            if m.snr >= 3.5 {
                                scan.cx = m.cx;
                                scan.cy = m.cy;
                            }
                            scan.samples.push(m);
                            if scan.samples.len() >= scan.target_frames {
                                let nf = scan.samples.len() as f32;
                                let mean_x = scan.samples.iter().map(|s| s.cx).sum::<f32>() / nf;
                                let mean_y = scan.samples.iter().map(|s| s.cy).sum::<f32>() / nf;
                                let var_pos = scan
                                    .samples
                                    .iter()
                                    .map(|s| (s.cx - mean_x).powi(2) + (s.cy - mean_y).powi(2))
                                    .sum::<f32>()
                                    / nf;
                                scan.jitter_px = var_pos.sqrt();
                                scan.mean_snr = scan.samples.iter().map(|s| s.snr).sum::<f32>() / nf;
                                scan.mean_fwhm_px =
                                    scan.samples.iter().map(|s| s.fwhm_px).sum::<f32>() / nf;
                                scan.max_sat = scan
                                    .samples
                                    .iter()
                                    .map(|s| s.sat_ratio)
                                    .fold(0.0_f32, f32::max);
                                scan.cx = mean_x;
                                scan.cy = mean_y;
                                scan.done = true;

                                // Argus-Empfehlung berechnen
                                if scan.mean_snr < 4.5 {
                                    scan.verdict = StarVerdict::NotRecommended;
                                    scan.reason = if is_de() {
                                        format!("Zu schwach / kein klarer Stern (SNR {:.1} < 4.5) — hohes Rauschrisiko.", scan.mean_snr)
                                    } else {
                                        format!("Too faint / no clear star (SNR {:.1} < 4.5) — high noise risk.", scan.mean_snr)
                                    };
                                } else if scan.mean_fwhm_px < 1.15 {
                                    scan.verdict = StarVerdict::NotRecommended;
                                    scan.reason = if is_de() {
                                        format!("Hotpixel-Verdacht (FWHM {:.2} px < 1.15 px — zu punktförmig für echten Stern).", scan.mean_fwhm_px)
                                    } else {
                                        format!("Suspected hot pixel (FWHM {:.2} px < 1.15 px — too sharp for a real star).", scan.mean_fwhm_px)
                                    };
                                } else if scan.max_sat >= 0.98 {
                                    scan.verdict = StarVerdict::NotRecommended;
                                    scan.reason = t(
                                        "Heavily saturated (≥ 98% max ADU, flat-top) — inaccurate centroid.",
                                        "Stark gesättigt (≥ 98 % Max-ADU, abgeflacht) — ungenauer Schwerpunkt.",
                                    )
                                    .into();
                                } else if scan.mean_snr >= 9.0
                                    && scan.jitter_px <= 0.70
                                    && scan.max_sat < 0.92
                                {
                                    scan.verdict = StarVerdict::Recommended;
                                    scan.reason = if is_de() {
                                        format!("Stabiler Stern (SNR {:.1}, Jitter {:.2} px, FWHM {:.2} px) — ideal für V4.2 + Hive!", scan.mean_snr, scan.jitter_px, scan.mean_fwhm_px)
                                    } else {
                                        format!("Stable star (SNR {:.1}, jitter {:.2} px, FWHM {:.2} px) — ideal for V4.2 + Hive!", scan.mean_snr, scan.jitter_px, scan.mean_fwhm_px)
                                    };
                                } else {
                                    scan.verdict = StarVerdict::Marginal;
                                    scan.reason = if is_de() {
                                        format!("Bedingt geeignet (SNR {:.1}, Jitter {:.2} px, Sätt. {:.0}%) — V4.2 schafft das, aber etwas unruhiger.", scan.mean_snr, scan.jitter_px, scan.max_sat * 100.0)
                                    } else {
                                        format!("Marginal candidate (SNR {:.1}, jitter {:.2} px, sat. {:.0}%) — usable by V4.2, slightly noisier.", scan.mean_snr, scan.jitter_px, scan.max_sat * 100.0)
                                    };
                                }
                            }
                        }
                    } else if let Some(slot_id) = self.inspected_slot_id {
                        if let Some(slot) = self.orchestrator.slot_by_id(slot_id) {
                            let (sx, sy) = (slot.pred_x, slot.pred_y);
                            self.inspected_pos = Some((sx, sy));
                            self.inspected_metrics = Some(measure_local_star(&frame, sx, sy));
                        } else {
                            self.inspected_slot_id = None;
                        }
                    } else if let Some((ix, iy)) = self.inspected_pos {
                        let m = measure_local_star(&frame, ix, iy);
                        self.inspected_metrics = Some(m);
                    }

                    if let Some((zx, zy)) = self.inspected_pos {
                        self.viewport.update_star_zoom(ctx, &frame, zx, zy, 32);
                    }

                    self.viewport.update_frame(ctx, &frame);
                    let psf_prev = self
                        .inspected_slot_id
                        .and_then(|id| self.orchestrator.psf_map_preview_for_slot(id))
                        .or_else(|| self.orchestrator.best_psf_map_preview());
                    self.viewport.update_psf_preview(ctx, psf_prev);
                }
                CameraEvent::Error(msg) => {
                    self.looping = false;
                    self.orchestrator.stop();
                    self.phd2_logger.end_session();
                    self.reset_temporal_state();
                    self.wizard.abort();
                    self.last_error = Some(msg);
                }
            }
        }
    }

    fn show_hardware_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading(t(
                    "Hardware — ZWO Native, ASCOM Alpaca, ASCOM COM & INDI",
                    "Hardware — ZWO Nativ, ASCOM Alpaca, ASCOM COM & INDI",
                ));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.discovery_scanning,
                            egui::Button::new(if self.discovery_scanning {
                                t("⏳ Scanning...", "⏳ Scanne...")
                            } else {
                                t("🔍 Scan All Drivers & Network", "🔍 Alle Treiber & Netzwerk scannen")
                            }),
                        )
                        .clicked()
                    {
                        self.trigger_hardware_scan();
                    }
                });
            });
            if !self.discovery.notes.is_empty() {
                ui.small(if is_de() {
                    format!(
                        "Erkannt: {} | ASCOM COM: {} Kamera(s), {} Montierung(en)",
                        self.discovery.notes.join(" • "),
                        self.discovery.com_cameras.len(),
                        self.discovery.com_mounts.len()
                    )
                } else {
                    format!(
                        "Detected: {} | ASCOM COM: {} camera(s), {} mount(s)",
                        self.discovery.notes.join(" • "),
                        self.discovery.com_cameras.len(),
                        self.discovery.com_mounts.len()
                    )
                });
            }
            ui.add_space(6.0);

            // ==================================================================
            // 1. GUIDE-KAMERA (ZWO / ALPACA / ASCOM COM / INDI)
            // ==================================================================
            ui.group(|ui| {
                ui.strong(t("📷 Guide Camera", "📷 Guide-Kamera"));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(t("Protocol:", "Protokoll:"));
                    ui.add_enabled_ui(self.cam_info.is_none(), |ui| {
                        for proto in [
                            CameraProtocol::ZwoNative,
                            CameraProtocol::QhyNative,
                            CameraProtocol::PlayerOneNative,
                            CameraProtocol::ToupTekNative,
                            CameraProtocol::SvbonyNative,
                            CameraProtocol::Alpaca,
                            CameraProtocol::AscomCom,
                            CameraProtocol::Indi,
                        ] {
                            ui.selectable_value(&mut self.camera_protocol, proto, proto.label());
                        }
                    });
                });
                ui.add_space(4.0);

                match self.camera_protocol {
                    CameraProtocol::Alpaca => {
                        if !self.discovery.alpaca_cameras.is_empty() {
                            ui.horizontal(|ui| {
                                ui.label(t("Discovered Alpaca cameras:", "Gefundene Alpaca-Kameras:"));
                                egui::ComboBox::from_id_salt("alpaca_cam_combo")
                                    .selected_text(format!(
                                        "#{} @ {}",
                                        self.cfg.hardware.camera_device_number,
                                        self.cfg.hardware.alpaca_url
                                    ))
                                    .show_ui(ui, |ui| {
                                        for d in &self.discovery.alpaca_cameras {
                                            let lbl = format!(
                                                "{} (#{} @ {})",
                                                d.name, d.device_number, d.url
                                            );
                                            let sel = self.cfg.hardware.alpaca_url == d.url
                                                && self.cfg.hardware.camera_device_number
                                                    == d.device_number;
                                            if ui.selectable_label(sel, lbl).clicked() {
                                                self.cfg.hardware.alpaca_url = d.url.clone();
                                                self.cfg.hardware.camera_device_number =
                                                    d.device_number;
                                            }
                                        }
                                    });
                            });
                        }
                        ui.horizontal(|ui| {
                            ui.label("Alpaca URL:");
                            ui.add_enabled(
                                self.cam_info.is_none(),
                                egui::TextEdit::singleline(&mut self.cfg.hardware.alpaca_url)
                                    .desired_width(240.0),
                            );
                            ui.label("Device #:");
                            ui.add_enabled(
                                self.cam_info.is_none(),
                                egui::DragValue::new(&mut self.cfg.hardware.camera_device_number)
                                    .range(0..=15),
                            );
                        });
                    }
                    CameraProtocol::AscomCom => {
                        ui.horizontal(|ui| {
                            ui.label(t("ASCOM COM driver:", "ASCOM COM Treiber:"));
                            ui.add_enabled_ui(self.cam_info.is_none(), |ui| {
                                egui::ComboBox::from_id_salt("ascom_com_cam_combo")
                                    .width(270.0)
                                    .selected_text(
                                        self.discovery
                                            .com_cameras
                                            .iter()
                                            .find(|d| {
                                                d.prog_id == self.cfg.hardware.ascom_camera_prog_id
                                            })
                                            .map(|d| d.description.as_str())
                                            .unwrap_or_else(|| {
                                                if self.cfg.hardware.ascom_camera_prog_id.is_empty()
                                                {
                                                    t("— Select driver —", "— Treiber wählen —")
                                                } else {
                                                    self.cfg.hardware.ascom_camera_prog_id.as_str()
                                                }
                                            }),
                                    )
                                    .show_ui(ui, |ui| {
                                        for d in &self.discovery.com_cameras {
                                            let lbl = format!("{} ({})", d.description, d.prog_id);
                                            ui.selectable_value(
                                                &mut self.cfg.hardware.ascom_camera_prog_id,
                                                d.prog_id.clone(),
                                                lbl,
                                            );
                                        }
                                    });
                                if ui.button("⚙ ASCOM Chooser...").clicked() {
                                    let _ = self.discovery_worker.tx.send(
                                        DiscoveryCmd::OpenAscomChooser {
                                            device_type: "Camera".into(),
                                            current_prog_id: self
                                                .cfg
                                                .hardware
                                                .ascom_camera_prog_id
                                                .clone(),
                                        },
                                    );
                                }
                                if ui
                                    .add_enabled(
                                        !self.cfg.hardware.ascom_camera_prog_id.is_empty(),
                                        egui::Button::new(t("🔧 Driver Setup", "🔧 Treiber-Setup")),
                                    )
                                    .clicked()
                                {
                                    let _ = self.discovery_worker.tx.send(
                                        DiscoveryCmd::OpenAscomSetup {
                                            prog_id: self
                                                .cfg
                                                .hardware
                                                .ascom_camera_prog_id
                                                .clone(),
                                        },
                                    );
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            ui.label("ProgID:");
                            ui.add_enabled(
                                self.cam_info.is_none(),
                                egui::TextEdit::singleline(
                                    &mut self.cfg.hardware.ascom_camera_prog_id,
                                )
                                .hint_text(t("e.g. ASCOM.ASICamera2.Camera", "z. B. ASCOM.ASICamera2.Camera"))
                                .desired_width(270.0),
                            );
                        });
                    }
                    CameraProtocol::Indi => {
                        ui.horizontal(|ui| {
                            ui.label("INDI Host:");
                            ui.add_enabled(
                                self.cam_info.is_none(),
                                egui::TextEdit::singleline(&mut self.cfg.hardware.indi_host)
                                    .desired_width(160.0),
                            );
                            ui.label("Port:");
                            ui.add_enabled(
                                self.cam_info.is_none(),
                                egui::DragValue::new(&mut self.cfg.hardware.indi_port)
                                    .range(1..=65535),
                            );
                            if ui.button(t("🔍 Scan INDI", "🔍 INDI scannen")).clicked() {
                                self.discovery_scanning = true;
                                let _ = self.discovery_worker.tx.send(
                                    DiscoveryCmd::ScanIndiOnly {
                                        indi_host: self.cfg.hardware.indi_host.clone(),
                                        indi_port: self.cfg.hardware.indi_port,
                                    },
                                );
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label(t("INDI Camera:", "INDI Kamera:"));
                            ui.add_enabled_ui(self.cam_info.is_none(), |ui| {
                                if !self.discovery.indi_cameras.is_empty() {
                                    egui::ComboBox::from_id_salt("indi_cam_combo")
                                        .width(210.0)
                                        .selected_text(
                                            if self.cfg.hardware.indi_camera_device.is_empty() {
                                                t("— Select device —", "— Gerät wählen —")
                                            } else {
                                                self.cfg.hardware.indi_camera_device.as_str()
                                            },
                                        )
                                        .show_ui(ui, |ui| {
                                            for d in &self.discovery.indi_cameras {
                                                let lbl = if d.has_st4 {
                                                    format!("{} (ST-4 ✔)", d.name)
                                                } else {
                                                    d.name.clone()
                                                };
                                                ui.selectable_value(
                                                    &mut self.cfg.hardware.indi_camera_device,
                                                    d.name.clone(),
                                                    lbl,
                                                );
                                            }
                                        });
                                }
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.cfg.hardware.indi_camera_device,
                                    )
                                    .hint_text(t("e.g. ZWO CCD ASI120MM Mini", "z. B. ZWO CCD ASI120MM Mini"))
                                    .desired_width(220.0),
                                );
                            });
                        });
                    }
                    CameraProtocol::ZwoNative => {
                        let sdk_txt = if self.discovery.zwo_sdk_status.is_empty() {
                            t("Scanning ZWO ASICamera2.dll...", "Scanne ZWO ASICamera2.dll...")
                        } else {
                            self.discovery.zwo_sdk_status.as_str()
                        };
                        let sdk_ok = sdk_txt.contains("geladen") || sdk_txt.contains("loaded");
                        ui.colored_label(
                            if sdk_ok {
                                egui::Color32::from_rgb(163, 190, 140)
                            } else {
                                egui::Color32::from_rgb(235, 203, 139)
                            },
                            format!("{} {sdk_txt}", if sdk_ok { "✔" } else { "ℹ" }),
                        );
                        ui.horizontal(|ui| {
                            ui.label(t("ZWO USB Camera:", "ZWO USB-Kamera:"));
                            ui.add_enabled_ui(self.cam_info.is_none(), |ui| {
                                if !self.discovery.zwo_cameras.is_empty() {
                                    let sel_txt = self
                                        .discovery
                                        .zwo_cameras
                                        .iter()
                                        .find(|c| c.index == self.cfg.hardware.zwo_camera_index)
                                        .map(|c| {
                                            format!(
                                                "#{} {} ({}×{}, {:.2}µm{})",
                                                c.index,
                                                c.name,
                                                c.width,
                                                c.height,
                                                c.pixel_size_um,
                                                if c.has_st4 { ", ST-4" } else { "" }
                                            )
                                        })
                                        .unwrap_or_else(|| {
                                            format!("{} #{}", t("Camera", "Kamera"), self.cfg.hardware.zwo_camera_index)
                                        });
                                    egui::ComboBox::from_id_salt("zwo_native_cam_combo")
                                        .width(300.0)
                                        .selected_text(sel_txt)
                                        .show_ui(ui, |ui| {
                                            for c in &self.discovery.zwo_cameras {
                                                let lbl = format!(
                                                    "#{} {} ({}×{}, {:.2}µm, {}{})",
                                                    c.index,
                                                    c.name,
                                                    c.width,
                                                    c.height,
                                                    c.pixel_size_um,
                                                    if c.is_usb3 { "USB3" } else { "USB2" },
                                                    if c.has_st4 { ", ST-4 ✔" } else { "" }
                                                );
                                                ui.selectable_value(
                                                    &mut self.cfg.hardware.zwo_camera_index,
                                                    c.index,
                                                    lbl,
                                                );
                                            }
                                        });
                                } else {
                                    ui.small(t("No ZWO USB camera detected (index):", "Keine ZWO USB-Kamera erkannt (Index):"));
                                    ui.add(
                                        egui::DragValue::new(&mut self.cfg.hardware.zwo_camera_index)
                                            .range(0..=7),
                                    );
                                }
                            });
                        });
                    }
                    CameraProtocol::QhyNative
                    | CameraProtocol::PlayerOneNative
                    | CameraProtocol::ToupTekNative
                    | CameraProtocol::SvbonyNative => {
                        let (vendor, dll_hint, sdk_status, cams, combo_id) =
                            match self.camera_protocol {
                                CameraProtocol::QhyNative => (
                                    "QHYCCD",
                                    "qhyccd.dll / libqhyccd.so",
                                    self.discovery.qhy_sdk_status.as_str(),
                                    &self.discovery.qhy_cameras,
                                    "qhy_native_cam_combo",
                                ),
                                CameraProtocol::PlayerOneNative => (
                                    "Player One",
                                    "PlayerOneCamera.dll / libPlayerOneCamera.so",
                                    self.discovery.poa_sdk_status.as_str(),
                                    &self.discovery.poa_cameras,
                                    "poa_native_cam_combo",
                                ),
                                CameraProtocol::ToupTekNative => (
                                    "ToupTek / Omegon / Altair",
                                    "toupcam.dll / libtoupcam.so",
                                    self.discovery.touptek_sdk_status.as_str(),
                                    &self.discovery.touptek_cameras,
                                    "touptek_native_cam_combo",
                                ),
                                _ => (
                                    "SVBONY",
                                    "SVBCameraSDK.dll / libSVBCameraSDK.so",
                                    self.discovery.svb_sdk_status.as_str(),
                                    &self.discovery.svb_cameras,
                                    "svb_native_cam_combo",
                                ),
                            };
                        let sdk_ok = !sdk_status.is_empty() && !sdk_status.contains("not found");
                        let show_txt = if sdk_status.is_empty() {
                            format!("Scanning {dll_hint}...")
                        } else if sdk_ok {
                            sdk_status.to_string()
                        } else if is_de() {
                            format!("{dll_hint} nicht gefunden — neben argus.exe oder in drivers/ ablegen (oder N.I.N.A./SharpCap nutzen)")
                        } else {
                            format!("{dll_hint} not found — place next to argus.exe or in drivers/ (auto-detected from N.I.N.A./SharpCap)")
                        };
                        ui.colored_label(
                            if sdk_ok {
                                egui::Color32::from_rgb(163, 190, 140)
                            } else {
                                egui::Color32::from_rgb(235, 203, 139)
                            },
                            format!("{} {show_txt}", if sdk_ok { "✔" } else { "ℹ" }),
                        );
                        ui.horizontal(|ui| {
                            ui.label(format!("{vendor} USB:"));
                            ui.add_enabled_ui(self.cam_info.is_none(), |ui| {
                                if !cams.is_empty() {
                                    let sel_txt = cams
                                        .iter()
                                        .find(|c| c.index == self.cfg.hardware.zwo_camera_index)
                                        .map(|c| {
                                            if c.width > 0 {
                                                format!(
                                                    "#{} {} ({}×{}, {:.2}µm{})",
                                                    c.index,
                                                    c.name,
                                                    c.width,
                                                    c.height,
                                                    c.pixel_size_um,
                                                    if c.has_st4 { ", ST-4" } else { "" }
                                                )
                                            } else {
                                                format!("#{} {}", c.index, c.name)
                                            }
                                        })
                                        .unwrap_or_else(|| {
                                            format!(
                                                "{} #{}",
                                                t("Camera", "Kamera"),
                                                self.cfg.hardware.zwo_camera_index
                                            )
                                        });
                                    egui::ComboBox::from_id_salt(combo_id)
                                        .width(300.0)
                                        .selected_text(sel_txt)
                                        .show_ui(ui, |ui| {
                                            for c in cams {
                                                let lbl = if c.width > 0 {
                                                    format!(
                                                        "#{} {} ({}×{}, {:.2}µm{})",
                                                        c.index,
                                                        c.name,
                                                        c.width,
                                                        c.height,
                                                        c.pixel_size_um,
                                                        if c.has_st4 { ", ST-4 ✔" } else { "" }
                                                    )
                                                } else {
                                                    format!("#{} {}", c.index, c.name)
                                                };
                                                ui.selectable_value(
                                                    &mut self.cfg.hardware.zwo_camera_index,
                                                    c.index,
                                                    lbl,
                                                );
                                            }
                                        });
                                } else {
                                    ui.small(if is_de() {
                                        format!("Keine {vendor} USB-Kamera erkannt (Index):")
                                    } else {
                                        format!("No {vendor} USB camera detected (index):")
                                    });
                                    ui.add(
                                        egui::DragValue::new(&mut self.cfg.hardware.zwo_camera_index)
                                            .range(0..=7),
                                    );
                                }
                            });
                        });
                    }
                }

                // Binning & Gain (nur unterstützte Kamera-Binnings + explizite Gain-Bereichsprüfung!)
                let available_bins: Vec<u16> = if let Some(info) = &self.cam_info {
                    if info.supported_bins.is_empty() {
                        vec![1]
                    } else {
                        info.supported_bins.clone()
                    }
                } else if self.camera_protocol == CameraProtocol::ZwoNative {
                    self.discovery
                        .zwo_cameras
                        .iter()
                        .find(|c| c.index == self.cfg.hardware.zwo_camera_index)
                        .filter(|c| !c.supported_bins.is_empty())
                        .map(|c| c.supported_bins.clone())
                        .unwrap_or_else(|| vec![1, 2, 3, 4])
                } else if matches!(
                    self.camera_protocol,
                    CameraProtocol::QhyNative
                        | CameraProtocol::PlayerOneNative
                        | CameraProtocol::ToupTekNative
                        | CameraProtocol::SvbonyNative
                ) {
                    let list = match self.camera_protocol {
                        CameraProtocol::QhyNative => &self.discovery.qhy_cameras,
                        CameraProtocol::PlayerOneNative => &self.discovery.poa_cameras,
                        CameraProtocol::ToupTekNative => &self.discovery.touptek_cameras,
                        _ => &self.discovery.svb_cameras,
                    };
                    list.iter()
                        .find(|c| c.index == self.cfg.hardware.zwo_camera_index)
                        .filter(|c| !c.supported_bins.is_empty())
                        .map(|c| c.supported_bins.clone())
                        .unwrap_or_else(|| vec![1, 2, 3, 4])
                } else {
                    vec![1, 2, 3, 4]
                };
                if !available_bins.contains(&self.cfg.hardware.camera_binning) {
                    self.cfg.hardware.camera_binning = available_bins[0];
                }

                let gain_limits: Option<(i32, i32)> = self
                    .cam_info
                    .as_ref()
                    .and_then(|i| match (i.gain_min, i.gain_max) {
                        (Some(lo), Some(hi)) => Some((lo, hi)),
                        _ => None,
                    });

                ui.horizontal(|ui| {
                    ui.label("Binning:");
                    let prev_bin = self.cfg.hardware.camera_binning;
                    for &b in &available_bins {
                        ui.selectable_value(
                            &mut self.cfg.hardware.camera_binning,
                            b,
                            format!("{b}×{b}"),
                        );
                    }
                    if self.cfg.hardware.camera_binning != prev_bin && self.cam_info.is_some() {
                        self.cam_param_warning = None;
                        let _ = self
                            .cam_worker
                            .tx
                            .send(CameraCmd::SetBinning(self.cfg.hardware.camera_binning));
                    }
                    ui.separator();
                    let gain_label = match gain_limits {
                        Some((lo, hi)) => format!("Gain ({lo}–{hi}):"),
                        None => "Gain:".to_string(),
                    };
                    ui.label(gain_label);
                    let resp = ui.add(
                        egui::DragValue::new(&mut self.gain_input)
                            .range(0..=10000)
                            .speed(1.0),
                    );
                    let gain_out_of_range = gain_limits
                        .map(|(lo, hi)| self.gain_input < lo || self.gain_input > hi)
                        .unwrap_or(false);
                    if resp.changed() {
                        self.cfg.hardware.camera_gain = Some(self.gain_input);
                        if !gain_out_of_range {
                            self.cam_param_warning = None;
                        }
                    }
                    let apply_clicked = self.cam_info.is_some()
                        && (ui.small_button(t("Apply", "Anwenden")).clicked()
                            || (resp.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter))));
                    if apply_clicked {
                        if let Some((lo, hi)) = gain_limits {
                            if self.gain_input < lo || self.gain_input > hi {
                                let requested = self.gain_input;
                                let clamped = requested.clamp(lo, hi);
                                let cam_name = self
                                    .cam_info
                                    .as_ref()
                                    .map(|i| i.name.as_str())
                                    .unwrap_or("Camera");
                                self.cam_param_warning = Some(if is_de() {
                                    format!(
                                        "Gain {requested} nicht unterstützt von {cam_name} (nur {lo}–{hi}) — auf {clamped} begrenzt."
                                    )
                                } else {
                                    format!(
                                        "Gain {requested} not supported by {cam_name} (only {lo}–{hi}) — clamped to {clamped}."
                                    )
                                });
                                self.gain_input = clamped;
                            } else {
                                self.cam_param_warning = None;
                            }
                        }
                        self.cfg.hardware.camera_gain = Some(self.gain_input);
                        let _ = self.cam_worker.tx.send(CameraCmd::SetGain(self.gain_input));
                    }
                    if let Some((lo, hi)) = gain_limits {
                        if gain_out_of_range {
                            ui.colored_label(
                                egui::Color32::from_rgb(235, 190, 90),
                                if is_de() {
                                    format!("⚠ Unterstützt nur {lo}–{hi}")
                                } else {
                                    format!("⚠ Supported range: {lo}–{hi}")
                                },
                            );
                        }
                    }
                });
                if let Some(warn) = &self.cam_param_warning {
                    ui.colored_label(
                        egui::Color32::from_rgb(235, 190, 90),
                        format!("⚠ {warn}"),
                    );
                }

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if self.cam_info.is_none() {
                        if ui
                            .add(
                                egui::Button::new(t("🔌 Connect Camera", "🔌 Kamera verbinden"))
                                    .min_size(egui::vec2(160.0, 26.0)),
                            )
                            .clicked()
                        {
                            self.last_error = None;
                            self.save_config();
                            let target = match self.camera_protocol {
                                CameraProtocol::Alpaca => CameraConnectTarget::Alpaca {
                                    url: self.cfg.hardware.alpaca_url.clone(),
                                    device: self.cfg.hardware.camera_device_number,
                                    binning: self.cfg.hardware.camera_binning,
                                    gain: self.cfg.hardware.camera_gain,
                                },
                                CameraProtocol::AscomCom => CameraConnectTarget::AscomCom {
                                    prog_id: self.cfg.hardware.ascom_camera_prog_id.clone(),
                                    binning: self.cfg.hardware.camera_binning,
                                    gain: self.cfg.hardware.camera_gain,
                                },
                                CameraProtocol::Indi => CameraConnectTarget::Indi {
                                    host: self.cfg.hardware.indi_host.clone(),
                                    port: self.cfg.hardware.indi_port,
                                    device: self.cfg.hardware.indi_camera_device.clone(),
                                    binning: self.cfg.hardware.camera_binning,
                                    gain: self.cfg.hardware.camera_gain,
                                },
                                CameraProtocol::ZwoNative => CameraConnectTarget::ZwoNative {
                                    camera_index: self.cfg.hardware.zwo_camera_index,
                                    binning: self.cfg.hardware.camera_binning,
                                    gain: self.cfg.hardware.camera_gain,
                                },
                                CameraProtocol::QhyNative => CameraConnectTarget::QhyNative {
                                    camera_index: self.cfg.hardware.zwo_camera_index,
                                    binning: self.cfg.hardware.camera_binning,
                                    gain: self.cfg.hardware.camera_gain,
                                },
                                CameraProtocol::PlayerOneNative => CameraConnectTarget::PlayerOneNative {
                                    camera_index: self.cfg.hardware.zwo_camera_index,
                                    binning: self.cfg.hardware.camera_binning,
                                    gain: self.cfg.hardware.camera_gain,
                                },
                                CameraProtocol::ToupTekNative => CameraConnectTarget::ToupTekNative {
                                    camera_index: self.cfg.hardware.zwo_camera_index,
                                    binning: self.cfg.hardware.camera_binning,
                                    gain: self.cfg.hardware.camera_gain,
                                },
                                CameraProtocol::SvbonyNative => CameraConnectTarget::SvbonyNative {
                                    camera_index: self.cfg.hardware.zwo_camera_index,
                                    binning: self.cfg.hardware.camera_binning,
                                    gain: self.cfg.hardware.camera_gain,
                                },
                            };
                            self.status_line = if is_de() {
                                format!("Verbinde Kamera ({})...", self.camera_protocol.label())
                            } else {
                                format!("Connecting camera ({})...", self.camera_protocol.label())
                            };
                            let _ = self.cam_worker.tx.send(CameraCmd::Connect(target));
                        }
                    } else if ui
                        .add(
                            egui::Button::new(t("✖ Disconnect Camera", "✖ Kamera trennen"))
                                .min_size(egui::vec2(160.0, 26.0)),
                        )
                        .clicked()
                    {
                        let _ = self.cam_worker.tx.send(CameraCmd::Disconnect);
                    }
                    if let Some(info) = &self.cam_info {
                        let temp_s = info
                            .sensor_temp_c
                            .map(|t| format!(" | {t:.1} °C"))
                            .unwrap_or_default();
                        let st4_s = if info.can_pulse_guide {
                            " | ST-4 ✔"
                        } else {
                            ""
                        };
                        ui.colored_label(
                            egui::Color32::from_rgb(163, 190, 140),
                            format!(
                                "✔ {} ({}×{}, Bin {}×{}, {:.2} µm{}{})",
                                info.name,
                                info.width,
                                info.height,
                                info.bin_x,
                                info.bin_y,
                                info.pixel_size_um,
                                temp_s,
                                st4_s
                            ),
                        );
                    }
                });

                ui.add_space(6.0);
                ui.separator();
                ui.strong(t(
                    "🌑 Multi-Exposure Dark Library (Master Dark + RTS Blink Pixels + Read Noise)",
                    "🌑 Mehrstufige Dunkelbild-Bibliothek (Master-Dark + RTS-Blinkpixel + Ausleserauschen)",
                ));
                ui.horizontal(|ui| {
                    ui.label(t("Capture method:", "Aufnahmemethode:"));
                    ui.add_enabled_ui(!self.dark_cal.is_scanning(), |ui| {
                        for m in [
                            DarkCaptureMethod::MasterDarkAndBpm,
                            DarkCaptureMethod::SigmaClippedMean,
                            DarkCaptureMethod::BpmOnly,
                        ] {
                            ui.selectable_value(&mut self.dark_cal.method, m, m.label());
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!self.dark_cal.is_scanning(), |ui| {
                        ui.selectable_value(
                            &mut self.dark_multi_mode,
                            true,
                            t("📚 Multi-Exposure Library", "📚 Mehrstufige Bibliothek"),
                        );
                        ui.selectable_value(
                            &mut self.dark_multi_mode,
                            false,
                            t("📷 Current exposure only", "📷 Nur aktuelle Belichtung"),
                        );
                    });
                    ui.separator();
                    ui.label(t("Frames/tier:", "Bilder/Stufe:"));
                    ui.add_enabled(
                        !self.dark_cal.is_scanning(),
                        egui::DragValue::new(&mut self.dark_target_frames).range(6..=80),
                    );
                });
                if self.dark_multi_mode {
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!self.dark_cal.is_scanning(), |ui| {
                            ui.label("Min (s):");
                            ui.add(
                                egui::DragValue::new(&mut self.dark_min_exp_s)
                                    .range(0.05..=5.0)
                                    .speed(0.05)
                                    .fixed_decimals(2),
                            );
                            ui.label("Max (s):");
                            ui.add(
                                egui::DragValue::new(&mut self.dark_max_exp_s)
                                    .range(0.1..=10.0)
                                    .speed(0.1)
                                    .fixed_decimals(2),
                            );
                            if self.dark_max_exp_s < self.dark_min_exp_s {
                                self.dark_max_exp_s = self.dark_min_exp_s;
                            }
                            ui.label(t("Tiers:", "Stufen:"));
                            ui.add(egui::DragValue::new(&mut self.dark_exp_steps).range(2..=10));
                        });
                    });
                    let preview = build_exposure_schedule(
                        self.dark_min_exp_s,
                        self.dark_max_exp_s,
                        self.dark_exp_steps,
                    );
                    let sched_str: Vec<String> =
                        preview.iter().map(|e| format!("{e:.2}s")).collect();
                    ui.small(format!(
                        "{}: {}",
                        t("Planned exposure tiers", "Geplante Belichtungsstufen"),
                        sched_str.join("  →  ")
                    ));
                }

                ui.horizontal(|ui| {
                    if !self.dark_cal.is_scanning() {
                        let btn_lbl = if self.dark_multi_mode {
                            t("🌑 Capture Dark Library (Cap On!)", "🌑 Dunkelbild-Bibliothek aufnehmen (Kappe drauf!)")
                        } else {
                            t("🌑 Capture Single Dark (Cap On!)", "🌑 Einzel-Dunkelbild aufnehmen (Kappe drauf!)")
                        };
                        if ui
                            .add_enabled(self.looping, egui::Button::new(btn_lbl))
                            .clicked()
                        {
                            self.dark_cap_confirm_open = true;
                        }
                    } else if ui.button(t("⏹ Abort Dark Capture", "⏹ Dunkelbild-Aufnahme abbrechen")).clicked() {
                        self.dark_cal.abort_scan();
                        self.exposure_s = self.dark_prev_exposure_s;
                        let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                            active: true,
                            exposure_s: self.exposure_s,
                        });
                    }
                    if self.dark_cal.has_profile() {
                        ui.checkbox(&mut self.dark_cal.enabled, t("Master Dark / BPM enabled", "Master-Dark / BPM aktiv"));
                    }
                });

                if self.dark_cal.is_scanning() {
                    let (got, tot) = self.dark_cal.progress();
                    let (s_idx, s_tot, s_exp) = self.dark_cal.sequence_progress();
                    let step_frac = (got as f32 / tot as f32).clamp(0.0, 1.0);
                    let total_frac = (((s_idx.saturating_sub(1)) as f32 + step_frac) / s_tot as f32)
                        .clamp(0.0, 1.0);
                    if s_tot > 1 {
                        ui.add(
                            egui::ProgressBar::new(total_frac)
                                .text(if is_de() {
                                    format!("📚 Gesamt-Bibliothek: Stufe {s_idx}/{s_tot} ({s_exp:.2}s) — {:.0}%", total_frac * 100.0)
                                } else {
                                    format!("📚 Full Library: Tier {s_idx}/{s_tot} ({s_exp:.2}s) — {:.0}%", total_frac * 100.0)
                                })
                                .animate(true),
                        );
                    }
                    ui.add(
                        egui::ProgressBar::new(step_frac)
                            .text(if is_de() {
                                format!("🌑 Aktuelle Stufe ({s_exp:.2}s): {got}/{tot} Bilder ({:.0}%)", step_frac * 100.0)
                            } else {
                                format!("🌑 Current Tier ({s_exp:.2}s): {got}/{tot} frames ({:.0}%)", step_frac * 100.0)
                            })
                            .animate(true),
                    );
                } else if let Some(ref prof) = self.dark_cal.profile {
                    ui.colored_label(
                        egui::Color32::from_rgb(163, 190, 140),
                        format!(
                            "✔ {}: {:.2}s [{}] ({}×{}, {} fr.) | Bias {:.1} | σ {:.2} ADU | {} HP | {} RTS",
                            t("Active", "Aktiv"),
                            prof.exposure_ms as f64 / 1000.0,
                            prof.method.short_label(),
                            prof.width,
                            prof.height,
                            prof.frames_used,
                            prof.bias_adu,
                            prof.read_noise_adu,
                            prof.static_hp_count,
                            prof.rts_pixel_count
                        ),
                    );
                }

                if !self.dark_cal.library_entries.is_empty() {
                    ui.add_space(4.0);
                    let active_exp_ms = self.dark_cal.profile.as_ref().map(|p| p.exposure_ms);
                    let entries = self.dark_cal.library_entries.clone();
                    let mut to_delete: Option<(std::path::PathBuf, usize, usize)> = None;
                    egui::Grid::new("dark_lib_grid")
                        .striped(true)
                        .spacing([12.0, 2.0])
                        .show(ui, |ui| {
                            ui.small(t("Exposure", "Belichtung"));
                            ui.small(t("Method", "Methode"));
                            ui.small(t("Frames", "Bilder"));
                            ui.small("σ (ADU)");
                            ui.small("BPM (HP+RTS)");
                            ui.small("");
                            ui.end_row();
                            for ent in &entries {
                                let is_active = active_exp_ms == Some(ent.exposure_ms);
                                let exp_lbl = format!(
                                    "{}{:.2}s",
                                    if is_active { "▶ " } else { "" },
                                    ent.exposure_ms as f64 / 1000.0
                                );
                                if is_active {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(163, 190, 140),
                                        exp_lbl,
                                    );
                                } else {
                                    ui.small(exp_lbl);
                                }
                                ui.small(ent.method.short_label());
                                ui.small(format!("{}", ent.frames_used));
                                ui.small(format!("{:.2}", ent.read_noise_adu));
                                ui.small(format!(
                                    "{} ({}+{})",
                                    ent.static_hp_count + ent.rts_pixel_count,
                                    ent.static_hp_count,
                                    ent.rts_pixel_count
                                ));
                                if ui.small_button("🗑").clicked() {
                                    to_delete = Some((ent.path.clone(), ent.width, ent.height));
                                }
                                ui.end_row();
                            }
                        });
                    if let Some((path, w, h)) = to_delete {
                        self.dark_cal.delete_library_entry("mounts", &path, w, h);
                        self.sync_dark_hotpixels_to_map();
                    }
                }
            });

            // ==================================================================
            // 2. MONTIERUNG (ALPACA / ASCOM COM / INDI / ON-CAMERA ST-4)
            // ==================================================================
            ui.add_space(10.0);
            ui.group(|ui| {
                ui.strong(t(
                    "🔭 Mount (PulseGuide & Telescope Telemetry)",
                    "🔭 Montierung (PulseGuide & Teleskop-Telemetrie)",
                ));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(t("Protocol:", "Protokoll:"));
                    ui.add_enabled_ui(!self.mount_state.connected, |ui| {
                        for proto in [
                            MountProtocol::Alpaca,
                            MountProtocol::AscomCom,
                            MountProtocol::Indi,
                            MountProtocol::OnCameraSt4,
                        ] {
                            ui.selectable_value(&mut self.mount_protocol, proto, proto.label());
                        }
                    });
                });
                ui.add_space(4.0);

                match self.mount_protocol {
                    MountProtocol::Alpaca => {
                        if !self.discovery.alpaca_mounts.is_empty() {
                            ui.horizontal(|ui| {
                                ui.label(t("Discovered Alpaca mounts:", "Gefundene Alpaca-Montierungen:"));
                                egui::ComboBox::from_id_salt("alpaca_mount_combo")
                                    .selected_text(format!(
                                        "#{} @ {}",
                                        self.mount_device, self.mount_url
                                    ))
                                    .show_ui(ui, |ui| {
                                        for d in &self.discovery.alpaca_mounts {
                                            let lbl = format!(
                                                "{} (#{} @ {})",
                                                d.name, d.device_number, d.url
                                            );
                                            let sel = self.mount_url == d.url
                                                && self.mount_device == d.device_number;
                                            if ui.selectable_label(sel, lbl).clicked() {
                                                self.mount_url = d.url.clone();
                                                self.mount_device = d.device_number;
                                            }
                                        }
                                    });
                            });
                        }
                        ui.horizontal(|ui| {
                            ui.label("Mount URL:");
                            ui.add_enabled(
                                !self.mount_state.connected,
                                egui::TextEdit::singleline(&mut self.mount_url)
                                    .desired_width(240.0),
                            );
                            ui.label("Device #:");
                            ui.add_enabled(
                                !self.mount_state.connected,
                                egui::DragValue::new(&mut self.mount_device).range(0..=15),
                            );
                        });
                    }
                    MountProtocol::AscomCom => {
                        ui.horizontal(|ui| {
                            ui.label(t("ASCOM COM mount:", "ASCOM COM Montierung:"));
                            ui.add_enabled_ui(!self.mount_state.connected, |ui| {
                                egui::ComboBox::from_id_salt("ascom_com_mount_combo")
                                    .width(270.0)
                                    .selected_text(
                                        self.discovery
                                            .com_mounts
                                            .iter()
                                            .find(|d| {
                                                d.prog_id == self.cfg.hardware.ascom_mount_prog_id
                                            })
                                            .map(|d| d.description.as_str())
                                            .unwrap_or_else(|| {
                                                if self.cfg.hardware.ascom_mount_prog_id.is_empty()
                                                {
                                                    t("— Select driver —", "— Treiber wählen —")
                                                } else {
                                                    self.cfg.hardware.ascom_mount_prog_id.as_str()
                                                }
                                            }),
                                    )
                                    .show_ui(ui, |ui| {
                                        for d in &self.discovery.com_mounts {
                                            let lbl = format!("{} ({})", d.description, d.prog_id);
                                            ui.selectable_value(
                                                &mut self.cfg.hardware.ascom_mount_prog_id,
                                                d.prog_id.clone(),
                                                lbl,
                                            );
                                        }
                                    });
                                if ui.button("⚙ ASCOM Chooser...").clicked() {
                                    let _ = self.discovery_worker.tx.send(
                                        DiscoveryCmd::OpenAscomChooser {
                                            device_type: "Telescope".into(),
                                            current_prog_id: self
                                                .cfg
                                                .hardware
                                                .ascom_mount_prog_id
                                                .clone(),
                                        },
                                    );
                                }
                                if ui
                                    .add_enabled(
                                        !self.cfg.hardware.ascom_mount_prog_id.is_empty(),
                                        egui::Button::new(t("🔧 Driver Setup", "🔧 Treiber-Setup")),
                                    )
                                    .clicked()
                                {
                                    let _ = self.discovery_worker.tx.send(
                                        DiscoveryCmd::OpenAscomSetup {
                                            prog_id: self
                                                .cfg
                                                .hardware
                                                .ascom_mount_prog_id
                                                .clone(),
                                        },
                                    );
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            ui.label("ProgID:");
                            ui.add_enabled(
                                !self.mount_state.connected,
                                egui::TextEdit::singleline(
                                    &mut self.cfg.hardware.ascom_mount_prog_id,
                                )
                                .hint_text(t(
                                    "e.g. EQMOD.Telescope or ASCOM.GS.Sky.Telescope",
                                    "z. B. EQMOD.Telescope oder ASCOM.GS.Sky.Telescope",
                                ))
                                .desired_width(270.0),
                            );
                        });
                    }
                    MountProtocol::Indi => {
                        ui.horizontal(|ui| {
                            ui.label("INDI Host:");
                            ui.add_enabled(
                                !self.mount_state.connected,
                                egui::TextEdit::singleline(&mut self.cfg.hardware.indi_host)
                                    .desired_width(160.0),
                            );
                            ui.label("Port:");
                            ui.add_enabled(
                                !self.mount_state.connected,
                                egui::DragValue::new(&mut self.cfg.hardware.indi_port)
                                    .range(1..=65535),
                            );
                            if ui.button(t("🔍 Scan INDI", "🔍 INDI scannen")).clicked() {
                                self.discovery_scanning = true;
                                let _ = self.discovery_worker.tx.send(
                                    DiscoveryCmd::ScanIndiOnly {
                                        indi_host: self.cfg.hardware.indi_host.clone(),
                                        indi_port: self.cfg.hardware.indi_port,
                                    },
                                );
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label(t("INDI Mount:", "INDI Montierung:"));
                            ui.add_enabled_ui(!self.mount_state.connected, |ui| {
                                if !self.discovery.indi_mounts.is_empty() {
                                    egui::ComboBox::from_id_salt("indi_mount_combo")
                                        .width(210.0)
                                        .selected_text(
                                            if self.cfg.hardware.indi_mount_device.is_empty() {
                                                t("— Select device —", "— Gerät wählen —")
                                            } else {
                                                self.cfg.hardware.indi_mount_device.as_str()
                                            },
                                        )
                                        .show_ui(ui, |ui| {
                                            for d in &self.discovery.indi_mounts {
                                                ui.selectable_value(
                                                    &mut self.cfg.hardware.indi_mount_device,
                                                    d.name.clone(),
                                                    &d.name,
                                                );
                                            }
                                        });
                                }
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.cfg.hardware.indi_mount_device,
                                    )
                                    .hint_text(t("e.g. EQMod Mount or ZWO AM5", "z. B. EQMod Mount oder ZWO AM5"))
                                    .desired_width(220.0),
                                );
                            });
                        });
                    }
                    MountProtocol::OnCameraSt4 => {
                        let st4_ok = self
                            .cam_info
                            .as_ref()
                            .map(|i| i.can_pulse_guide)
                            .unwrap_or(false);
                        ui.colored_label(
                            if st4_ok {
                                egui::Color32::from_rgb(163, 190, 140)
                            } else {
                                egui::Color32::from_rgb(235, 203, 139)
                            },
                            if st4_ok {
                                t(
                                    "✔ On-Camera ST-4 ready — all PulseGuide commands go through the guide camera ST-4 port.",
                                    "✔ On-Camera ST-4 bereit — alle PulseGuide-Befehle gehen über den ST-4-Port der Guide-Kamera.",
                                )
                            } else {
                                t(
                                    "ℹ Connect a guide camera with an ST-4 port first (CanPulseGuide / TELESCOPE_TIMED_GUIDE). Auto-flip & cos(Dec) are inactive without telescope telemetry.",
                                    "ℹ Verbinde zuerst eine Guide-Kamera mit ST-4-Port (CanPulseGuide / TELESCOPE_TIMED_GUIDE). Ohne Teleskop-Telemetrie sind Auto-Flip & cos(Dec) inaktiv.",
                                )
                            },
                        );
                    }
                }

                if self.mount_protocol != MountProtocol::OnCameraSt4 {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if !self.mount_state.connected {
                            if ui
                                .add(
                                    egui::Button::new(t("🔭 Connect Mount", "🔭 Montierung verbinden"))
                                        .min_size(egui::vec2(180.0, 26.0)),
                                )
                                .clicked()
                            {
                                self.last_error = None;
                                self.save_config();
                                let target = match self.mount_protocol {
                                    MountProtocol::Alpaca => MountConnectTarget::Alpaca {
                                        url: self.mount_url.clone(),
                                        device: self.mount_device,
                                    },
                                    MountProtocol::AscomCom => MountConnectTarget::AscomCom {
                                        prog_id: self.cfg.hardware.ascom_mount_prog_id.clone(),
                                    },
                                    MountProtocol::Indi => MountConnectTarget::Indi {
                                        host: self.cfg.hardware.indi_host.clone(),
                                        port: self.cfg.hardware.indi_port,
                                        device: self.cfg.hardware.indi_mount_device.clone(),
                                    },
                                    MountProtocol::OnCameraSt4 => unreachable!(),
                                };
                                let _ = self.mount_worker.tx.send(MountCmd::Connect(target));
                            }
                        } else if ui
                            .add(
                                egui::Button::new(t("✖ Disconnect Mount", "✖ Montierung trennen"))
                                    .min_size(egui::vec2(180.0, 26.0)),
                            )
                            .clicked()
                        {
                            let _ = self.mount_worker.tx.send(MountCmd::Disconnect);
                        }
                        if self.mount_state.connected {
                            let gr_s = self
                                .mount_state
                                .guide_rate_ra_as_s
                                .map(|g| format!(" | Rate {g:.1}\"/s"))
                                .unwrap_or_default();
                            ui.colored_label(
                                egui::Color32::from_rgb(163, 190, 140),
                                format!(
                                    "✔ {} | RA {:.2}h | Dec {:+.1}° | Pier {}{}",
                                    self.mount_state.name,
                                    self.mount_state.ra_hours,
                                    self.mount_state.dec_deg,
                                    if self.mount_state.side_of_pier == 0 {
                                        t("East", "Ost")
                                    } else {
                                        "West"
                                    },
                                    gr_s
                                ),
                            );
                        }
                    });
                }

                if self.mount_state.connected {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(t(
                                "🎯 Slew to Calibration Spot (Equator)",
                                "🎯 Zur Kalibrier-Position schwenken (Äquator)",
                            ))
                            .clicked()
                        {
                            let _ = self.mount_worker.tx.send(MountCmd::SlewToCalibrationSpot);
                            self.active_tab = ActiveTab::LiveViewport;
                        }
                        if ui.button(t("🔄 Test Meridian Flip", "🔄 Meridian-Flip testen")).clicked() {
                            let _ = self.mount_worker.tx.send(MountCmd::TriggerMeridianFlip);
                            self.active_tab = ActiveTab::LiveViewport;
                        }
                        if ui.button(t("⏹ Abort Slew", "⏹ Schwenk abbrechen")).clicked() {
                            let _ = self.mount_worker.tx.send(MountCmd::AbortSlew);
                        }
                    });
                    let mut trk = self.mount_state.tracking;
                    if ui
                        .checkbox(&mut trk, t("Sidereal tracking enabled", "Siderische Nachführung aktiv"))
                        .changed()
                    {
                        let _ = self.mount_worker.tx.send(MountCmd::SetTracking(trk));
                    }
                    ui.checkbox(
                        &mut self.auto_pier_flip,
                        t(
                            "Automatic 180° inversion after meridian flip (SideOfPier)",
                            "Automatische 180°-Inversion nach Meridian-Umschlag (SideOfPier)",
                        ),
                    );
                }
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                ui.strong(t(
                    "🔄 Rotator & OAG Calibration Sync",
                    "🔄 Rotator & OAG-Kalibrierungs-Sync",
                ));
                ui.checkbox(
                    &mut self.cfg.hardware.oag_rotator_mode,
                    t(
                        "OAG Mode: Guide camera rotates with focuser/rotator (auto-rotate guiding calibration)",
                        "OAG-Modus: Guide-Kamera dreht am Rotator mit (Guiding-Kalibrierung live mitdrehen)",
                    ),
                )
                .on_hover_text(t(
                    "Enable ONLY for Off-Axis Guiders mounted behind a rotator. Leave OFF for parallel guide scopes!",
                    "NUR aktivieren bei Off-Axis-Guider hinter einem Rotator. Bei parallelem Leitfernrohr AUS lassen!",
                ));

                if self.cfg.hardware.oag_rotator_mode {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(t("Rotator:", "Rotator:"));
                        ui.add_enabled_ui(!self.rotator_state.connected, |ui| {
                            for p in [
                                RotatorProtocol::None,
                                RotatorProtocol::Alpaca,
                                RotatorProtocol::AscomCom,
                                RotatorProtocol::Manual,
                            ] {
                                ui.selectable_value(&mut self.rotator_protocol, p, p.label());
                            }
                        });
                    });

                    match self.rotator_protocol {
                        RotatorProtocol::None => {}
                        RotatorProtocol::Alpaca => {
                            ui.horizontal(|ui| {
                                ui.label("URL:");
                                ui.add_enabled(
                                    !self.rotator_state.connected,
                                    egui::TextEdit::singleline(
                                        &mut self.cfg.hardware.rotator_alpaca_url,
                                    )
                                    .desired_width(210.0),
                                );
                                ui.label(t("Dev #:", "Gerät #:"));
                                ui.add_enabled(
                                    !self.rotator_state.connected,
                                    egui::DragValue::new(
                                        &mut self.cfg.hardware.rotator_device_number,
                                    )
                                    .range(0..=15),
                                );
                            });
                        }
                        RotatorProtocol::AscomCom => {
                            ui.horizontal(|ui| {
                                ui.label("ProgID:");
                                ui.add_enabled(
                                    !self.rotator_state.connected,
                                    egui::TextEdit::singleline(
                                        &mut self.cfg.hardware.ascom_rotator_prog_id,
                                    )
                                    .hint_text("ASCOM.Simulator.Rotator")
                                    .desired_width(220.0),
                                );
                                if !self.discovery.com_rotators.is_empty()
                                    && !self.rotator_state.connected
                                {
                                    egui::ComboBox::from_id_salt("ascom_rot_combo")
                                        .selected_text(t("Detected...", "Erkannt..."))
                                        .show_ui(ui, |ui| {
                                            for d in &self.discovery.com_rotators {
                                                ui.selectable_value(
                                                    &mut self.cfg.hardware.ascom_rotator_prog_id,
                                                    d.prog_id.clone(),
                                                    format!("{} ({})", d.description, d.prog_id),
                                                );
                                            }
                                        });
                                }
                            });
                        }
                        RotatorProtocol::Manual => {
                            ui.horizontal(|ui| {
                                ui.label(t("Manual rotator angle (°):", "Manueller Rotator-Winkel (°):"));
                                ui.add(
                                    egui::DragValue::new(&mut self.cfg.hardware.manual_rotator_deg)
                                        .range(0.0..=359.9)
                                        .speed(0.5)
                                        .fixed_decimals(1),
                                );
                            });
                        }
                    }

                    if matches!(
                        self.rotator_protocol,
                        RotatorProtocol::Alpaca | RotatorProtocol::AscomCom
                    ) {
                        ui.horizontal(|ui| {
                            if !self.rotator_state.connected {
                                if ui
                                    .button(t("🔌 Connect Rotator", "🔌 Rotator verbinden"))
                                    .clicked()
                                {
                                    self.save_config();
                                    let target = match self.rotator_protocol {
                                        RotatorProtocol::Alpaca => RotatorConnectTarget::Alpaca {
                                            url: self.cfg.hardware.rotator_alpaca_url.clone(),
                                            device: self.cfg.hardware.rotator_device_number,
                                        },
                                        RotatorProtocol::AscomCom => {
                                            RotatorConnectTarget::AscomCom {
                                                prog_id: self
                                                    .cfg
                                                    .hardware
                                                    .ascom_rotator_prog_id
                                                    .clone(),
                                            }
                                        }
                                        _ => unreachable!(),
                                    };
                                    let _ = self.rotator_worker.tx.send(RotatorCmd::Connect(target));
                                }
                            } else if ui
                                .button(t("✖ Disconnect Rotator", "✖ Rotator trennen"))
                                .clicked()
                            {
                                let _ = self.rotator_worker.tx.send(RotatorCmd::Disconnect);
                            }
                            if self.rotator_state.connected {
                                let delta = (self.rotator_state.position_deg
                                    - self.calib_matrix.cal_rotator_deg)
                                    .rem_euclid(360.0);
                                let signed_delta = if delta > 180.0 { delta - 360.0 } else { delta };
                                ui.colored_label(
                                    egui::Color32::from_rgb(163, 190, 140),
                                    format!(
                                        "✔ {} | {:.1}° (Δ {:+.1}° vs. Cal){}",
                                        self.rotator_state.name,
                                        self.rotator_state.position_deg,
                                        signed_delta,
                                        if self.rotator_state.is_moving {
                                            t(" [ROTATING]", " [DREHT]")
                                        } else {
                                            ""
                                        }
                                    ),
                                );
                            }
                        });
                    }

                    ui.horizontal(|ui| {
                        ui.checkbox(
                            &mut self.cfg.hardware.rotator_reverse,
                            t(
                                "Reverse rotation sign (mirror/OAG parity)",
                                "Drehrichtung umkehren (Spiegel-/OAG-Parität)",
                            ),
                        );
                        if ui
                            .small_button(t("Set current angle as Cal-0°", "Aktuellen Winkel als Cal-Referenz"))
                            .clicked()
                        {
                            self.calib_matrix.cal_rotator_deg = self.current_rotator_deg();
                        }
                    });
                }
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                ui.strong(t("Optics & N.I.N.A. Bridge", "Optik & N.I.N.A.-Brücke"));
                ui.checkbox(
                    &mut self.cfg.hardware.auto_sync_hardware_optics,
                    t(
                        "Automatically sync pixel size & guide rate from camera / mount",
                        "Pixelgröße & Guide-Rate automatisch von Kamera / Montierung übernehmen",
                    ),
                );
                ui.add(
                    egui::Slider::new(&mut self.cfg.optics.focal_length_mm, 50.0..=2500.0)
                        .step_by(5.0)
                        .text(t("Guide focal length (mm)", "Leitfernrohr-Brennweite (mm)")),
                );
                ui.add(
                    egui::Slider::new(&mut self.cfg.optics.pixel_size_um, 1.0..=12.0)
                        .step_by(0.1)
                        .text(t("Pixel size (µm)", "Pixelgröße (µm)")),
                );
                ui.label(format!("{}: {:.3} \"/px", t("Plate Scale", "Abbildungsmaßstab"), self.plate_scale()));
                ui.horizontal(|ui| {
                    ui.label(t("Telescope type:", "Teleskop-Typ:"));
                    ui.selectable_value(
                        &mut self.cfg.optics.telescope_type,
                        "refractor".into(),
                        t("Refractor / Guide Scope", "Refraktor / Leitfernrohr"),
                    );
                    ui.selectable_value(
                        &mut self.cfg.optics.telescope_type,
                        "newton".into(),
                        "Newton / RC",
                    );
                    ui.selectable_value(
                        &mut self.cfg.optics.telescope_type,
                        "oag".into(),
                        "OAG (Off-Axis)",
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Filter:");
                    ui.selectable_value(
                        &mut self.cfg.optics.filter_type,
                        "ir685".into(),
                        "685nm IR-Pass",
                    );
                    ui.selectable_value(
                        &mut self.cfg.optics.filter_type,
                        "uvir".into(),
                        t("UV/IR-Cut Broadband", "UV/IR-Cut Breitband"),
                    );
                });
                ui.add(
                    egui::Slider::new(&mut self.controller.params.guide_rate_arcsec_s, 1.5..=15.0)
                        .step_by(0.25)
                        .text(t("Guide rate (\"/s)", "Guide-Rate (\"/s)")),
                );
                ui.separator();
                ui.checkbox(
                    &mut self.nina_bridge.enabled,
                    if is_de() {
                        format!("N.I.N.A. TCP-Brücke aktiv (Port {})", self.nina_bridge.port)
                    } else {
                        format!("N.I.N.A. TCP Bridge active (Port {})", self.nina_bridge.port)
                    },
                );
                ui.small(if is_de() {
                    format!(
                        "Verbundene N.I.N.A.-Clients: {} (in N.I.N.A. ggf. lokale LAN-IP statt 127.0.0.1 nutzen)",
                        self.nina_bridge.client_count()
                    )
                } else {
                    format!(
                        "Connected N.I.N.A. clients: {} (use localhost or local LAN IP on port 4400 in N.I.N.A.)",
                        self.nina_bridge.client_count()
                    )
                });
            });
        });
    }

    fn show_ai_engine_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(t(
                "AI Engine, Continuous PPEC Calibrator & Mount Profiles",
                "KI-Engine, Dauer-Kalibrierer & Montierungs-Profile",
            ));
            ui.add_space(8.0);

            ui.group(|ui| {
                ui.strong(t(
                    "Stage-1 CNN, Stage-2 Swarm Fusion & Stage-3 Corrector",
                    "Stufe-1 CNN, Stufe-2 Schwarm-Fusion & Stufe-3 Korrektor",
                ));
                let manifests: Vec<(String, String)> = self
                    .model_mgr
                    .manifests()
                    .iter()
                    .map(|m| (m.id.clone(), m.name.clone()))
                    .collect();

                let mut changed_model = false;
                egui::ComboBox::from_label(t("Stage-1 Patch CNN", "Stufe-1 Patch-CNN"))
                    .selected_text(&self.cfg.model.active_id)
                    .show_ui(ui, |ui| {
                        for (id, name) in &manifests {
                            if ui
                                .selectable_value(
                                    &mut self.cfg.model.active_id,
                                    id.clone(),
                                    format!("{id} — {name}"),
                                )
                                .changed()
                            {
                                changed_model = true;
                            }
                        }
                    });
                if changed_model {
                    if self.v3_auto_specialize {
                        if let Some(arch) = detect_v3_flash_arch(&self.cfg.model.active_id) {
                            let spec = self.current_v3_optics_spec();
                            let expected = specialized_model_id(arch, &spec);
                            if self.cfg.model.active_id != expected {
                                self.trigger_v3_specialization(arch);
                            } else {
                                self.reload_active_model();
                            }
                        } else {
                            self.reload_active_model();
                        }
                    } else {
                        self.reload_active_model();
                    }
                }

                let has_v3_model = manifests
                    .iter()
                    .any(|(id, _)| detect_v3_flash_arch(id).is_some());
                if has_v3_model {
                    ui.horizontal(|ui| {
                        ui.checkbox(
                            &mut self.v3_auto_specialize,
                            t(
                                "✨ V3-Flash Auto Optics Fine-Tuning (automatically specializes for your setup & caches in models/)",
                                "✨ V3-Flash Auto-Optik-Finetuning (spezialisiert automatisch auf dein Setup & speichert in models/)",
                            ),
                        );
                    });
                }
                if let Some(arch) = detect_v3_flash_arch(&self.cfg.model.active_id) {
                    let ft_snap = self.v3_finetune.snapshot();
                    let spec = self.current_v3_optics_spec();
                    ui.horizontal(|ui| {
                        let cached = find_cached_specialized("models", arch, &spec).is_some();
                        let btn_lbl = if ft_snap.running {
                            t("⏳ Specialization running...", "⏳ Spezialisierung läuft...")
                        } else if cached {
                            t("✨ Load Cached Optics Specialization", "✨ Gespeicherte Optik-Spezialisierung laden")
                        } else {
                            t("✨ Fine-Tune for Current Optics Now", "✨ Jetzt auf aktuelle Optik feinabstimmen")
                        };
                        if ui
                            .add_enabled(!ft_snap.running, egui::Button::new(btn_lbl))
                            .clicked()
                        {
                            self.trigger_v3_specialization(arch);
                        }
                        ui.small(format!(
                            "{}: {:.0}mm, {:.1}µm, {}, {}",
                            t("Target", "Ziel"),
                            spec.focal_length_mm,
                            spec.pixel_size_um,
                            spec.telescope,
                            spec.filter_type
                        ));
                    });
                    if ft_snap.running {
                        ui.add(
                            egui::ProgressBar::new(ft_snap.overall_progress)
                                .text(format!(
                                    "✨ {} {} — {:.0}%",
                                    t("Fine-tuning", "Feinabgleich"),
                                    ft_snap.current_arch,
                                    ft_snap.overall_progress * 100.0
                                ))
                                .animate(true),
                        );
                        ui.colored_label(
                            egui::Color32::from_rgb(235, 203, 139),
                            &ft_snap.status_line,
                        );
                    }
                }

                ui.horizontal(|ui| {
                    ui.label(t("Stage-2 Fusion:", "Stufe-2 Fusion:"));
                    ui.selectable_value(
                        &mut self.orchestrator.fusion_mode,
                        FusionMode::Classic,
                        t("Classic (1/σ²)", "Klassisch (1/σ²)"),
                    );
                    let hive_ready = self.orchestrator.hive.is_loaded();
                    ui.add_enabled_ui(hive_ready, |ui| {
                        ui.selectable_value(
                            &mut self.orchestrator.fusion_mode,
                            FusionMode::Hive,
                            t("Argus Hive (AI)", "Argus Hive (KI)"),
                        );
                    });
                });

                ui.horizontal(|ui| {
                    ui.label(t("Stage-3 Temporal:", "Stufe-3 Temporal:"));
                    ui.selectable_value(
                        &mut self.temporal_mode,
                        TemporalMode::ClassicKalman,
                        t("Classic (Kalman)", "Klassisch (Kalman)"),
                    );
                    ui.add_enabled_ui(self.corrector.is_loaded(), |ui| {
                        ui.selectable_value(
                            &mut self.temporal_mode,
                            TemporalMode::NeuralCorrector,
                            t("AI Corrector (Stage-3 v2)", "KI-Korrektor (Stufe-3 v2)"),
                        );
                    });
                });

                ui.horizontal(|ui| {
                    if ui.button(t("Scan Folder", "Ordner scannen")).clicked() {
                        let _ = self.model_mgr.scan_models();
                        let _ = self.orchestrator.hive.reload(self.model_mgr.env());
                        if self
                            .corrector
                            .load(self.model_mgr.env(), "models/corrector_v2.onnx")
                            .is_err()
                        {
                            let _ = self
                                .corrector
                                .load(self.model_mgr.env(), "models/corrector_v1.onnx");
                        }
                    }
                    if ui.button(t("Re-Benchmark", "Neu benchen")).clicked() && self.model_mgr.is_loaded() {
                        if let Err(e) =
                            self.model_mgr.run_budget_benchmark(self.cfg.model.max_stars)
                        {
                            self.last_error = Some(format!("{}: {e}", t("Benchmark error", "Benchmark-Fehler")));
                        }
                    }
                });

                ui.separator();
                ui.strong(t("CPU Parallelism & Frame Budget", "CPU-Parallelisierung & Zeitbudget"));
                ui.horizontal(|ui| {
                    ui.label(t("Frame budget (ms):", "Bild-Zeitbudget (ms):"));
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.model.frame_budget_ms)
                            .range(0.5..=2000.0)
                            .speed(0.5)
                            .suffix(" ms"),
                    );
                    ui.label(t("Max stars:", "Max. Sterne:"));
                    ui.add(egui::DragValue::new(&mut self.cfg.model.max_stars).range(1..=32));
                });
                let budget_warn_ms = ((self.exposure_s * 500.0) as f32).clamp(80.0, 400.0);
                if self.cfg.model.frame_budget_ms > budget_warn_ms {
                    ui.colored_label(
                        egui::Color32::from_rgb(235, 203, 139),
                        if is_de() {
                            format!("⚠ Hohes Zeitbudget ({:.1} ms) — bei {:.2}s Belichtung droht Bildraten-Verlust!", self.cfg.model.frame_budget_ms, self.exposure_s)
                        } else {
                            format!("⚠ High frame budget ({:.1} ms) — risk of dropped frames at {:.2}s exposure!", self.cfg.model.frame_budget_ms, self.exposure_s)
                        },
                    );
                }

                let max_cores = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4);
                ui.horizontal(|ui| {
                    ui.label(if is_de() {
                        format!("ONNX-Instanzen / CPU-Kerne (1..{max_cores}):")
                    } else {
                        format!("ONNX instances / CPU cores (1..{max_cores}):")
                    });
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.model.worker_instances)
                            .range(1..=max_cores),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(t("Stars per ONNX instance (0 = Auto):", "Sterne pro ONNX-Instanz (0 = Auto):"));
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.model.stars_per_instance).range(0..=32),
                    );
                    if ui.button(t("⚡ Apply & Benchmark", "⚡ Übernehmen & benchen")).clicked() {
                        self.reload_active_model();
                    }
                });
                let sample_ranges = crate::vision::model_manager::split_star_ranges(
                    self.cfg.model.max_stars,
                    self.cfg.model.worker_instances,
                    self.cfg.model.stars_per_instance,
                );
                let plan_desc: Vec<String> = sample_ranges
                    .iter()
                    .map(|(lo, hi)| format!("{}", hi - lo))
                    .collect();
                ui.small(if is_de() {
                    format!(
                        "Aktiv geladen: {} Instanz(en) | Aufteilung bei {} Sternen: [{}] Sterne parallel",
                        self.model_mgr.active_instance_count(),
                        self.cfg.model.max_stars,
                        plan_desc.join(" + ")
                    )
                } else {
                    format!(
                        "Loaded: {} instance(s) | Split for {} stars: [{}] stars in parallel",
                        self.model_mgr.active_instance_count(),
                        self.cfg.model.max_stars,
                        plan_desc.join(" + ")
                    )
                });
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                ui.strong(t(
                    "Per-Star Seeing Model & Constellation Mesh Guard",
                    "Pro-Stern Seeing-Modell & Sternbild-Gitter-Schutz",
                ));
                ui.checkbox(
                    &mut self.orchestrator.seeing_model_enabled,
                    t("Per-star seeing model enabled", "Pro-Stern Seeing-Modell aktiv"),
                );
                ui.checkbox(
                    &mut self.orchestrator.mesh_ban_enabled,
                    t(
                        "Constellation mesh check (ban drifting planets/asteroids)",
                        "Sternbild-Gitter-Prüfung (wandernde Planeten/Asteroiden sperren)",
                    ),
                );
                ui.add_enabled_ui(self.orchestrator.mesh_ban_enabled, |ui| {
                    ui.add(
                        egui::Slider::new(&mut self.orchestrator.mesh_ban_thresh_px, 0.5..=4.0)
                            .step_by(0.05)
                            .text(t("Mesh breakout threshold (px)", "Gitter-Ausbruch-Schwelle (px)")),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "{}: {}",
                        t("Banned objects", "Gesperrte Objekte"),
                        self.orchestrator.banned_objects.len()
                    ));
                    if !self.orchestrator.banned_objects.is_empty()
                        && ui.button(t("Clear Ban List", "Sperrliste leeren")).clicked()
                    {
                        self.orchestrator.clear_banned_objects();
                    }
                });
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                ui.strong(t(
                    "Continuous Background Calibrator (30–60 Min Rolling PPEC)",
                    "Kontinuierlicher Dauer-Kalibrierer (30–60 Min. Rolling PPEC)",
                ));
                ui.checkbox(
                    &mut self.ppec.bg_calibrator_enabled,
                    t("Background spectral analysis enabled (every 30 s)", "Hintergrund-Spektralanalyse aktiv (alle 30 s)"),
                );
                ui.checkbox(
                    &mut self.ppec.empirical_enabled,
                    t("Phase-folded worm-tooth PEC (120 bins)", "Phasen-gefaltete Zahnlücken-PEC (120 Bins)"),
                );
                ui.add(
                    egui::Slider::new(&mut self.ppec.bg_window_minutes, 10.0..=60.0)
                        .step_by(5.0)
                        .text(t("Analysis window (minutes)", "Analyse-Fenster (Minuten)")),
                );
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.ppec.fast_enabled, t("Fast PE", "Schneller PE"));
                    ui.checkbox(&mut self.ppec.slow_enabled, t("Main worm PE", "Großer Schnecken-PE"));
                    if ui
                        .add_enabled(
                            !self.ppec.is_refining(),
                            egui::Button::new(t("🔄 Refine Now", "🔄 Jetzt verfeinern")),
                        )
                        .clicked()
                    {
                        self.ppec.trigger_background_refine();
                    }
                    if ui.button(t("Reset PPEC", "PPEC leeren")).clicked() {
                        self.ppec.reset();
                    }
                });
                ui.label(if is_de() {
                    format!(
                        "Puffer: {:.1}/{:.0} Min. | Verfeinerungen: {} | 120-Bin PEC: {} | Signatur: {}",
                        self.ppec.buffer_span_minutes(),
                        self.ppec.bg_window_minutes,
                        self.ppec.refinement_count(),
                        if self.ppec.empirical_ready() { "AKTIV" } else { "sammelt" },
                        if self.ppec.has_mount_signature() { "GESPEICHERT" } else { "noch offen" }
                    )
                } else {
                    format!(
                        "Buffer: {:.1}/{:.0} min | Refinements: {} | 120-Bin PEC: {} | Signature: {}",
                        self.ppec.buffer_span_minutes(),
                        self.ppec.bg_window_minutes,
                        self.ppec.refinement_count(),
                        if self.ppec.empirical_ready() { "ACTIVE" } else { "collecting" },
                        if self.ppec.has_mount_signature() { "SAVED" } else { "pending" }
                    )
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(t("Post-slew (PPEC phase):", "Nach Schwenk (PPEC-Phase):"));
                    ui.selectable_value(
                        &mut self.cfg.hardware.post_slew_pe_mode,
                        PostSlewPeMode::RelockSidereal,
                        t("🛰 Re-lock phase first (Sidereal)", "🛰 Erst Phase einlernen (Sidereal)"),
                    );
                    ui.selectable_value(
                        &mut self.cfg.hardware.post_slew_pe_mode,
                        PostSlewPeMode::GuideImmediately,
                        t("▶ Guide immediately (BG re-lock)", "▶ Sofort guiden (Hintergrund-Lock)"),
                    );
                });
                ui.small(match self.cfg.hardware.post_slew_pe_mode {
                    PostSlewPeMode::RelockSidereal => t(
                        "After a GoTo/flip the mount tracks briefly at sidereal rate while Argus locks onto your mount's worm signature (and warms up V4), then full guiding starts.",
                        "Nach GoTo/Umschlag läuft die Montierung kurz frei auf Sterngeschwindigkeit; Argus rastet auf deine Montierungs-Signatur ein (und wärmt V4 auf), danach startet volles Guiding.",
                    ),
                    PostSlewPeMode::GuideImmediately => t(
                        "After a GoTo/flip guiding starts immediately (PPEC temporarily 0% until the phase locks cleanly in the background).",
                        "Nach GoTo/Umschlag startet Guiding sofort (PPEC vorübergehend 0 %, bis die Phase im Hintergrund sicher eingerastet ist).",
                    ),
                });
                ui.checkbox(
                    &mut self.viewport.debug_ai_overlay,
                    t(
                        "🧠 Developer Debug: AI X-Ray Overlay (star mesh, Hive rays, vectors & σ ellipses)",
                        "🧠 Entwickler-Ansicht: KI-X-Ray-Überlagerung (Stern-Gitter, Hive-Strahlen, Vektoren & σ-Ellipsen)",
                    ),
                );
                ui.checkbox(
                    &mut self.cfg.guiding.diag_dump_on_star_lost_error,
                    t(
                        "💾 Save diagnostic FITS on Star-Lost error (max 1× per incident in logs/)",
                        "💾 Diagnose-FITS bei Sternverlust-Fehler speichern (max. 1× pro Vorfall in logs/)",
                    ),
                );
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                ui.strong(t(
                    "🧭 Polar Alignment Drift & Differential Flexure (Lock-Shift)",
                    "🧭 Polfehler-Korrektur (Einnordung) & Differential-Flexure (Lock-Shift)",
                ));
                ui.add_space(4.0);

                let live_drift = self.controller.live_dec_drift_arcsec_min();
                let live_pa = self.controller.live_pa_error_arcmin();
                let rec_mode = self.controller.recommended_dec_mode();
                let pa_col = if live_pa < 3.0 {
                    egui::Color32::from_rgb(163, 190, 140)
                } else if live_pa < 10.0 {
                    egui::Color32::from_rgb(235, 203, 139)
                } else {
                    egui::Color32::from_rgb(224, 108, 117)
                };
                ui.horizontal(|ui| {
                    ui.colored_label(
                        pa_col,
                        if is_de() {
                            format!("Live DEC-Polardrift: {:+.2}\"/min  |  Mindest-Polfehler: ~{:.1}'", live_drift, live_pa)
                        } else {
                            format!("Live DEC polar drift: {:+.2}\"/min  |  Min polar error: ~{:.1}'", live_drift, live_pa)
                        },
                    );
                    if rec_mode != self.controller.params.dec_guide_mode
                        && rec_mode != DecGuideMode::Both
                    {
                        let lbl = match rec_mode {
                            DecGuideMode::NorthOnly => t("⚡ Apply Recommendation: North Only", "⚡ Empfehlung anwenden: Nur Nord"),
                            DecGuideMode::SouthOnly => t("⚡ Apply Recommendation: South Only", "⚡ Empfehlung anwenden: Nur Süd"),
                            DecGuideMode::Both => t("Both", "Beide"),
                        };
                        if ui.small_button(lbl).clicked() {
                            self.controller.params.dec_guide_mode = rec_mode;
                            self.save_config();
                        }
                    }
                });

                ui.checkbox(
                    &mut self.controller.params.pa_drift_ff_enabled,
                    t(
                        "Proactive polar-drift DEC feed-forward active (compensates drift before Min-Move)",
                        "Proaktive Polfehler-DEC-Vorsteuerung aktiv (kompensiert Polardrift schon vor Min-Move)",
                    ),
                );
                ui.horizontal(|ui| {
                    ui.label(t("Baseline DEC polar drift (\"/min):", "Basis-DEC-Polardrift (\"/min):"));
                    let mut d_in = self.controller.params.pa_dec_drift_arcsec_min;
                    if ui
                        .add(
                            egui::DragValue::new(&mut d_in)
                                .range(-30.0..=30.0)
                                .speed(0.05)
                                .fixed_decimals(2),
                        )
                        .changed()
                    {
                        self.controller.seed_pa_drift(d_in);
                    }
                    if ui.small_button(t("Set to 0", "Auf 0 setzen")).clicked() {
                        self.controller.seed_pa_drift(0.0);
                    }
                });

                ui.add_space(6.0);
                ui.separator();
                ui.checkbox(
                    &mut self.cfg.guiding.flexure_enabled,
                    t(
                        "Differential Flexure / Lock-Shift active (continuous anchor shift for main scope / comets)",
                        "Differential-Flexure / Lock-Shift aktiv (kontinuierliche Anker-Verschiebung für Hauptoptik / Kometen)",
                    ),
                );
                ui.horizontal(|ui| {
                    ui.label("RA-Shift (\"/min):");
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.guiding.flexure_ra_arcsec_min)
                            .range(-30.0..=30.0)
                            .speed(0.01)
                            .fixed_decimals(3),
                    );
                    ui.label("DEC-Shift (\"/min):");
                    ui.add(
                        egui::DragValue::new(&mut self.cfg.guiding.flexure_dec_arcsec_min)
                            .range(-30.0..=30.0)
                            .speed(0.01)
                            .fixed_decimals(3),
                    );
                    if ui.small_button(t("Reset", "Zurücksetzen")).clicked() {
                        self.cfg.guiding.flexure_ra_arcsec_min = 0.0;
                        self.cfg.guiding.flexure_dec_arcsec_min = 0.0;
                    }
                });
                ui.small(t(
                    "2-Point Flexure Calculator (enter drift measured on main camera frames over T minutes):",
                    "2-Punkte-Flexure-Rechner (Drift aus Hauptkamera-Bildern über T Minuten eingeben):",
                ));
                ui.horizontal(|ui| {
                    ui.label("ΔRA (\"):");
                    ui.add(
                        egui::DragValue::new(&mut self.flex_calc_dra_as)
                            .range(-600.0..=600.0)
                            .speed(0.1)
                            .fixed_decimals(2),
                    );
                    ui.label("ΔDEC (\"):");
                    ui.add(
                        egui::DragValue::new(&mut self.flex_calc_ddec_as)
                            .range(-600.0..=600.0)
                            .speed(0.1)
                            .fixed_decimals(2),
                    );
                    ui.label(t("Time (min):", "Zeit (Min):"));
                    ui.add(
                        egui::DragValue::new(&mut self.flex_calc_minutes)
                            .range(1.0..=480.0)
                            .speed(1.0)
                            .fixed_decimals(1),
                    );
                    if ui.button(t("📐 Compute & Enable", "📐 Berechnen & aktivieren")).clicked() {
                        let t_m = self.flex_calc_minutes.max(1.0);
                        // Gegenläufig zum gemessenen Hauptkamera-Drift verschieben!
                        self.cfg.guiding.flexure_ra_arcsec_min = (-self.flex_calc_dra_as / t_m).clamp(-30.0, 30.0);
                        self.cfg.guiding.flexure_dec_arcsec_min = (-self.flex_calc_ddec_as / t_m).clamp(-30.0, 30.0);
                        self.cfg.guiding.flexure_enabled = true;
                        self.save_config();
                        self.status_line = format!(
                            "{}: RA {:+.3}\"/min, DEC {:+.3}\"/min",
                            t("Flexure Lock-Shift active", "Flexure Lock-Shift aktiv"),
                            self.cfg.guiding.flexure_ra_arcsec_min,
                            self.cfg.guiding.flexure_dec_arcsec_min
                        );
                    }
                });
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                ui.strong(t("Persistent Mount Profiles (mounts/*.json)", "Persistente Montierungs-Profile (mounts/*.json)"));
                ui.checkbox(
                    &mut self.hotpixel_clean_enabled,
                    if is_de() {
                        format!("Statischer Hotpixel-Filter ({} Pixel)", self.wizard.report.hot_pixels.len())
                    } else {
                        format!("Static hot-pixel filter ({} pixels)", self.wizard.report.hot_pixels.len())
                    },
                );
                ui.horizontal(|ui| {
                    ui.label(t("Profile name:", "Profilname:"));
                    ui.text_edit_singleline(&mut self.profile_name);
                    if ui.button(t("💾 Save", "💾 Speichern")).clicked() {
                        let prof = self.ppec.export_profile(
                            &self.profile_name,
                            self.controller.params.guide_rate_arcsec_s,
                            self.wizard.report.dec_backlash_ms,
                            self.wizard.report.camera_angle_deg,
                            &self.wizard.report.hot_pixels,
                        );
                        match prof.save("mounts") {
                            Ok(path) => {
                                self.status_line = format!("{}: {path}", t("Profile saved", "Profil gespeichert"));
                                self.available_profiles = MountProfile::list_names("mounts");
                                self.last_error = None;
                            }
                            Err(e) => self.last_error = Some(format!("{}: {e}", t("Save error", "Speicherfehler"))),
                        }
                    }
                    if ui.button(t("📂 Load", "📂 Laden")).clicked() {
                        match MountProfile::load("mounts", &self.profile_name) {
                            Ok(prof) => {
                                self.ppec.import_profile(&prof);
                                self.controller.params.guide_rate_arcsec_s =
                                    prof.guide_rate_arcsec_s;
                                self.controller.params.dec_backlash_ms = prof.dec_backlash_ms;
                                self.wizard.report.dec_backlash_ms = prof.dec_backlash_ms;
                                self.wizard.report.camera_angle_deg = prof.camera_angle_deg;
                                if !prof.hot_pixels.is_empty() {
                                    self.wizard.report.hot_pixels = prof.hot_pixels;
                                    self.hotpixel_clean_enabled = true;
                                }
                                self.status_line = if is_de() {
                                    format!("Profil '{}' geladen", prof.name)
                                } else {
                                    format!("Profile '{}' loaded", prof.name)
                                };
                                self.last_error = None;
                            }
                            Err(e) => self.last_error = Some(format!("{}: {e}", t("Load error", "Ladefehler"))),
                        }
                    }
                });
                if !self.available_profiles.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(t("Saved:", "Gespeichert:"));
                        for name in self.available_profiles.clone() {
                            if ui.small_button(&name).clicked() {
                                self.profile_name = name;
                            }
                        }
                    });
                }
            });
        });
    }
    /// Bestimmt den aktuellen Live-Zustand des Argus-Auges (Kopfzeile + Windows-Taskleiste).
    fn current_eye_mode(&self) -> EyeMode {
        if self.last_error.is_some() {
            return EyeMode::Error;
        }
        // 1) Einrichtungs-Assistent (exakt 4 Phasen -> 4 Iris-Bögen + fließende Sinuswelle)
        if self.wizard.is_running() {
            let step = match self.wizard.phase {
                WizardPhase::HotPixels => 1,
                WizardPhase::Seeing => 2,
                WizardPhase::MountCal => 3,
                WizardPhase::PeriodicError => 4,
                _ => 1,
            };
            return EyeMode::Learning { step };
        }
        // 2) Post-Slew PPEC Phase-Re-Lock
        if self.sidereal_relock_active {
            let st = self.ppec.relock_status();
            let frac = (st.elapsed_s / st.max_s.max(1.0)).clamp(0.0, 1.0);
            let step = ((frac * 4.0).ceil() as u8).clamp(1, 4);
            return EyeMode::Learning { step };
        }
        // 3) Dark-Library / Sensor-Rausch-Scan
        if self.dark_cal.is_scanning() {
            let (got, tot) = self.dark_cal.progress();
            let frac = got as f64 / tot.max(1) as f64;
            let step = ((frac * 4.0).ceil() as u8).clamp(1, 4);
            return EyeMode::Learning { step };
        }
        // 4) Optik-Finetuning
        if self.v3_finetune.is_running() {
            return EyeMode::Learning { step: 2 };
        }
        // 5) Wolken-Blindflug oder Schwenk bei aktivem Guiding
        if (self.orchestrator.active && self.cloud_lost_since.is_some())
            || (self.mount_state.slewing && (self.guiding_before_slew || self.orchestrator.active))
        {
            return EyeMode::Blind;
        }
        // 6) Rechtsklick-Stern-Kandidaten-Analyse (Argus schaut neugierig rüber zum Inspektor!)
        if self.star_scan.as_ref().is_some_and(|s| !s.done) {
            return EyeMode::Scanning { glance_right: true };
        }
        // 7) Kometen-Vektor-Messung (kein kurzes Aufzucken mehr beim bloßen Loop-Start vor Frame #1)
        if self
            .comet_tracker
            .as_ref()
            .is_some_and(|ct| ct.phase == CometPhase::Measuring)
        {
            return EyeMode::Scanning {
                glance_right: false,
            };
        }
        // 8) Kometen-/Asteroiden-Vektor gelockt -> Sternschnuppen-Pupille!
        if self.orchestrator.active
            && !self.paused
            && self
                .comet_tracker
                .as_ref()
                .is_some_and(|ct| ct.phase == CometPhase::VectorLocked)
        {
            return EyeMode::Comet;
        }
        // 9) KI-X-Ray Entwickler-Debugging aktiv
        if self.viewport.debug_ai_overlay {
            return EyeMode::Debug;
        }
        // 10) Normales aktives Guiding -> offenes Eisblau-Auge mit Leitstern
        if self.orchestrator.active && !self.paused {
            return EyeMode::Guiding;
        }
        // 11) Standard: Standby / Pause -> geschlossenes Auge
        EyeMode::Standby
    }

    /// Prüft, ob ein Hintergrund-Download aus dem Argus-CDN abgeschlossen wurde und lädt Modelle heiß nach.
    fn poll_cloud_hub(&mut self) {
        let should_reload = {
            let mut st = self.cloud_hub.lock().unwrap();
            if st.needs_model_reload {
                st.needs_model_reload = false;
                true
            } else {
                false
            }
        };
        if !should_reload {
            return;
        }
        let _ = self.model_mgr.scan_models();
        let target_id = if self
            .model_mgr
            .manifests()
            .iter()
            .any(|m| m.id == self.cfg.model.active_id)
        {
            Some(self.cfg.model.active_id.clone())
        } else {
            ["argus_v4_2_pro", "argus_v4_2_flash", "argus_v4_2_flash_lite"]
                .iter()
                .find(|id| self.model_mgr.manifests().iter().any(|m| m.id == **id))
                .map(|s| (*s).to_string())
                .or_else(|| self.model_mgr.manifests().first().map(|m| m.id.clone()))
        };
        if let Some(id) = target_id {
            if self.model_mgr.load_by_id(&id).is_ok() {
                self.cfg.model.active_id = id.clone();
                let _ = self.model_mgr.run_budget_benchmark(self.cfg.model.max_stars);
                self.status_line = format!("☁ Modell '{id}' aus Argus-CDN geladen");
                self.last_error = None;
            }
        }
        let _ = self.orchestrator.hive.reload(self.model_mgr.env());
        let _ = self
            .corrector
            .load(self.model_mgr.env(), "models/corrector_v2.onnx");
    }

    /// Modales Fenster für den Argus Cloud Hub (KI-Modell-Downloader + Opt-In Trainings-Telemetrie).
    fn show_cloud_hub_window(&mut self, ctx: &egui::Context) {
        if !self.show_cloud_window {
            return;
        }
        let mut open = self.show_cloud_window;
        let snapshot = self.cloud_hub.lock().unwrap().clone();
        let models_dir = Path::new("models");

        egui::Window::new(t(
            "☁ Argus Cloud — AI Models & Telemetry",
            "☁ Argus Cloud — KI-Modelle & Telemetrie",
        ))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(640.0)
            .show(ctx, |ui| {
                // --- Sektion 1: KI-Modell-CDN ---
                ui.horizontal(|ui| {
                    ui.heading(t(
                        "🧠 AI Models (models.argusguiding.com)",
                        "🧠 KI-Modelle (models.argusguiding.com)",
                    ));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let refresh_enabled =
                            !snapshot.is_fetching_manifest && !snapshot.is_downloading;
                        if ui
                            .add_enabled(
                                refresh_enabled,
                                egui::Button::new(t("🔄 Refresh", "🔄 Aktualisieren")),
                            )
                            .clicked()
                        {
                            spawn_fetch_manifest(
                                self.cfg.cloud.model_cdn_url.clone(),
                                self.cloud_hub.clone(),
                            );
                        }
                    });
                });

                ui.label(
                    egui::RichText::new(t(
                        "Official Argus AI models are downloaded from the encrypted Argus CDN, verified via SHA-256, and decrypted strictly in RAM (.argusm containers).",
                        "Offizielle Argus-KI-Modelle werden direkt vom verschlüsselten Argus-CDN geladen, per SHA-256 geprüft und (bei .argusm-Containern) ausschließlich im Arbeitsspeicher entschlüsselt.",
                    ))
                    .small()
                    .color(egui::Color32::from_rgb(165, 180, 198)),
                );
                ui.add_space(6.0);

                if !snapshot.status_message.is_empty() {
                    ui.colored_label(
                        egui::Color32::from_rgb(136, 192, 208),
                        &snapshot.status_message,
                    );
                }
                if let Some(ref err) = snapshot.last_error {
                    ui.colored_label(egui::Color32::from_rgb(235, 110, 110), err);
                }

                if snapshot.is_downloading {
                    ui.add_space(4.0);
                    ui.label(&snapshot.active_download_label);
                    ui.add(
                        egui::ProgressBar::new(snapshot.progress)
                            .show_percentage()
                            .animate(true),
                    );
                }

                ui.add_space(6.0);
                if let Some(ref manifest) = snapshot.manifest {
                    let missing_or_outdated: Vec<_> = manifest
                        .models
                        .iter()
                        .filter(|m| {
                            check_local_model_status(models_dir, m) != LocalModelStatus::Installed
                        })
                        .cloned()
                        .collect();

                    if !missing_or_outdated.is_empty() {
                        let total_mb: f64 = missing_or_outdated
                            .iter()
                            .map(|m| m.size as f64 / (1024.0 * 1024.0))
                            .sum();
                        let dl_all_lbl = if is_de() {
                            format!(
                                "⬇ Alle fehlenden Modelle laden ({} Dateien, {:.1} MB)",
                                missing_or_outdated.len(),
                                total_mb
                            )
                        } else {
                            format!(
                                "⬇ Download all missing models ({} files, {:.1} MB)",
                                missing_or_outdated.len(),
                                total_mb
                            )
                        };
                        let btn = egui::Button::new(
                            egui::RichText::new(dl_all_lbl)
                                .strong()
                                .color(egui::Color32::from_rgb(15, 22, 32)),
                        )
                        .fill(egui::Color32::from_rgb(136, 192, 208));
                        if ui
                            .add_enabled(!snapshot.is_downloading, btn)
                            .clicked()
                        {
                            spawn_download_models(
                                missing_or_outdated,
                                PathBuf::from("models"),
                                self.cloud_hub.clone(),
                            );
                        }
                        ui.add_space(6.0);
                    }

                    egui::ScrollArea::vertical()
                        .id_salt("cloud_models_scroll")
                        .max_height(240.0)
                        .show(ui, |ui| {
                            for entry in &manifest.models {
                                let status = check_local_model_status(models_dir, entry);
                                egui::Frame::group(ui.style())
                                    .fill(egui::Color32::from_rgb(22, 29, 41))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                ui.horizontal(|ui| {
                                                    ui.strong(&entry.name);
                                                    let (badge_col, badge_txt) = match entry.tier.as_str() {
                                                        "recommended" => (egui::Color32::from_rgb(163, 190, 140), t("RECOMMENDED", "EMPFOHLEN")),
                                                        "fast" => (egui::Color32::from_rgb(136, 192, 208), t("FAST", "SCHNELL")),
                                                        "lite" => (egui::Color32::from_rgb(235, 203, 139), "LITE"),
                                                        _ => (egui::Color32::from_rgb(180, 142, 173), t("CORE", "KERN")),
                                                    };
                                                    ui.colored_label(
                                                        badge_col,
                                                        egui::RichText::new(format!("[{badge_txt}]")).small().strong(),
                                                    );
                                                });
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "{}  •  {:.2} MB",
                                                        entry.desc,
                                                        entry.size as f64 / (1024.0 * 1024.0)
                                                    ))
                                                    .small()
                                                    .color(egui::Color32::from_rgb(170, 182, 196)),
                                                );
                                            });
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| match status {
                                                    LocalModelStatus::Installed => {
                                                        ui.colored_label(
                                                            egui::Color32::from_rgb(163, 190, 140),
                                                            t("✓ Installed", "✓ Installiert"),
                                                        );
                                                    }
                                                    LocalModelStatus::UpdateAvailable => {
                                                        if ui
                                                            .add_enabled(
                                                                !snapshot.is_downloading,
                                                                egui::Button::new(t("⬆ Update", "⬆ Aktualisieren")),
                                                            )
                                                            .clicked()
                                                        {
                                                            spawn_download_models(
                                                                vec![entry.clone()],
                                                                PathBuf::from("models"),
                                                                self.cloud_hub.clone(),
                                                            );
                                                        }
                                                    }
                                                    LocalModelStatus::Missing => {
                                                        if ui
                                                            .add_enabled(
                                                                !snapshot.is_downloading,
                                                                egui::Button::new(t("⬇ Download", "⬇ Laden")),
                                                            )
                                                            .clicked()
                                                        {
                                                            spawn_download_models(
                                                                vec![entry.clone()],
                                                                PathBuf::from("models"),
                                                                self.cloud_hub.clone(),
                                                            );
                                                        }
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(3.0);
                            }
                        });
                } else if snapshot.is_fetching_manifest {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(t(
                            "Connecting to models.argusguiding.com...",
                            "Verbinde mit models.argusguiding.com...",
                        ));
                    });
                } else {
                    ui.label(t(
                        "No manifest loaded yet. Click 'Refresh' above.",
                        "Noch kein Verzeichnis geladen. Klicke oben auf „Aktualisieren“.",
                    ));
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // --- Sektion 2: Opt-In Community-Trainingsdaten ---
                ui.heading(t(
                    "🔭 Community Training Data (Voluntary / Opt-In)",
                    "🔭 Community-Trainingsdaten (Freiwillig / Opt-In)",
                ));
                if ui
                    .checkbox(
                        &mut self.cfg.cloud.training_opt_in,
                        t(
                            "Collect anonymized 32×32 star patches during guiding",
                            "Anonymisierte 32×32-Stern-Ausschnitte während des Guidings sammeln",
                        ),
                    )
                    .changed()
                {
                    self.save_config();
                }
                ui.label(
                    egui::RichText::new(t(
                        "Privacy: Only small 32×32 px crops around guide stars plus FWHM/SNR/seeing metrics are collected. No sky coordinates (RA/Dec), no file paths, no serial numbers, and no upload without your explicit click.",
                        "Datenschutz: Es werden ausschließlich kleine 32×32 px Ausschnitte um einzelne Leitsterne sowie FWHM/SNR/Seeing-Werte gesammelt. Keine Himmelskoordinaten (RA/Dec), keine Dateipfade, keine Seriennummern und kein Versand ohne deinen Klick.",
                    ))
                    .small()
                    .color(egui::Color32::from_rgb(160, 175, 192)),
                );
                ui.add_space(6.0);
                let collected = self.training_collector.len();
                ui.horizontal(|ui| {
                    ui.label(if is_de() {
                        format!("Gesammelte Samples dieser Session: {collected}")
                    } else {
                        format!("Collected samples this session: {collected}")
                    });
                    let can_send = collected > 0 && !snapshot.is_uploading_training;
                    if ui
                        .add_enabled(
                            can_send,
                            egui::Button::new(t("📤 Send anonymized now", "📤 Jetzt anonymisiert senden")),
                        )
                        .clicked()
                    {
                        let batch = self.training_collector.snapshot_and_clear();
                        spawn_upload_training_samples(
                            self.cfg.cloud.training_upload_url.clone(),
                            batch,
                            self.cloud_hub.clone(),
                        );
                    }
                    if ui
                        .add_enabled(
                            collected > 0,
                            egui::Button::new(t("🗑 Discard", "🗑 Verwerfen")),
                        )
                        .clicked()
                    {
                        self.training_collector.clear();
                    }
                });
            });

        self.show_cloud_window = open;
    }
}

impl eframe::App for ArgusApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_discovery_events();
        self.poll_mount_events();
        self.poll_rotator_events();
        self.poll_nina_commands(&ctx);
        self.poll_camera_events(&ctx);
        self.poll_v3_finetune();
        self.check_hardware_watchdogs();
        self.poll_cloud_hub();

        if let Some(ref ct) = self.comet_tracker {
            self.eye
                .set_comet_velocity(ct.vx_px_s as f32, ct.vy_px_s as f32);
        }
        let eye_mode = self.current_eye_mode();
        self.eye.update(&ctx, frame, eye_mode);

        if self.wizard.apply_requested {
            self.wizard.apply_requested = false;
            self.apply_wizard_results();
        }
        if self.wizard.slew_to_cal_requested {
            self.wizard.slew_to_cal_requested = false;
            let _ = self.mount_worker.tx.send(MountCmd::SlewToCalibrationSpot);
            self.active_tab = ActiveTab::LiveViewport;
        }
        if self.wizard.flip_requested {
            self.wizard.flip_requested = false;
            let _ = self.mount_worker.tx.send(MountCmd::TriggerMeridianFlip);
            self.active_tab = ActiveTab::LiveViewport;
        }

        let cloud_busy = self
            .cloud_hub
            .lock()
            .map(|st| st.is_fetching_manifest || st.is_downloading || st.is_uploading_training)
            .unwrap_or(false);
        if self.cam_info.is_some()
            || self.mount_state.connected
            || self.nina_bridge.client_count() > 0
            || self.v3_finetune.is_running()
            || self.discovery_scanning
            || cloud_busy
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }

        egui::Panel::top("top_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let eye_resp = self.eye.paint_header_eye(ui, 42.0);
                if eye_resp.clicked() && self.last_error.is_some() {
                    self.last_error = None;
                }
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new("ARGUS")
                        .size(22.0)
                        .strong()
                        .color(egui::Color32::from_rgb(232, 242, 250)),
                );
                ui.separator();
                ui.selectable_value(
                    &mut self.active_tab,
                    ActiveTab::LiveViewport,
                    t("Live Viewport", "Live-Ansicht"),
                );
                ui.selectable_value(&mut self.active_tab, ActiveTab::Hardware, "Hardware");
                ui.selectable_value(
                    &mut self.active_tab,
                    ActiveTab::AiEngine,
                    t("AI & Engine", "KI & Engine"),
                );
                ui.selectable_value(
                    &mut self.active_tab,
                    ActiveTab::Wizard,
                    t("Wizard", "Assistent"),
                );
                ui.selectable_value(
                    &mut self.active_tab,
                    ActiveTab::Benchmark,
                    t("CPU Benchmark", "CPU-Benchmark"),
                );
                ui.selectable_value(
                    &mut self.active_tab,
                    ActiveTab::PulseLog,
                    format!("📜 {} ({})", t("Pulse Log", "Pulse-Log"), self.pulse_log.len()),
                );
                ui.separator();
                let cloud_btn_label = if !self.model_mgr.is_loaded() {
                    t("☁ Download Models!", "☁ Modelle laden!")
                } else if cloud_busy {
                    t("☁ Loading...", "☁ Lädt...")
                } else {
                    "☁ Cloud"
                };
                let cloud_btn = if !self.model_mgr.is_loaded() {
                    egui::Button::new(
                        egui::RichText::new(cloud_btn_label)
                            .strong()
                            .color(egui::Color32::from_rgb(16, 22, 32)),
                    )
                    .fill(egui::Color32::from_rgb(235, 203, 139))
                } else {
                    egui::Button::new(cloud_btn_label)
                };
                if ui
                    .add(cloud_btn)
                    .on_hover_text(t(
                        "Argus Cloud: Download AI models from CDN & optional training telemetry",
                        "Argus Cloud: KI-Modelle vom CDN laden & optionale Trainings-Telemetrie",
                    ))
                    .clicked()
                {
                    self.show_cloud_window = !self.show_cloud_window;
                    if self.show_cloud_window {
                        let has_manifest = self
                            .cloud_hub
                            .lock()
                            .map(|st| st.manifest.is_some())
                            .unwrap_or(false);
                        if !has_manifest {
                            spawn_fetch_manifest(
                                self.cfg.cloud.model_cdn_url.clone(),
                                self.cloud_hub.clone(),
                            );
                        }
                    }
                }
                ui.separator();
                ui.label(&self.status_line);

                if self.mount_state.connected {
                    ui.separator();
                    ui.colored_label(
                        if self.mount_state.slewing {
                            egui::Color32::from_rgb(235, 203, 139)
                        } else {
                            egui::Color32::from_rgb(136, 192, 208)
                        },
                        format!(
                            "RA {:.2}h | Dec {:+.1}° | Pier {}",
                            self.mount_state.ra_hours,
                            self.mount_state.dec_deg,
                            if self.mount_state.side_of_pier == 0 {
                                t("E", "O")
                            } else {
                                "W"
                            }
                        ),
                    );
                }

                let nina_cnt = self.nina_bridge.client_count();
                if nina_cnt > 0 {
                    ui.separator();
                    ui.colored_label(
                        egui::Color32::from_rgb(163, 190, 140),
                        format!("N.I.N.A. ({nina_cnt})"),
                    );
                }
                if self.viewport.debug_ai_overlay {
                    ui.separator();
                    ui.colored_label(
                        egui::Color32::from_rgb(215, 150, 245),
                        t("🧠 AI X-Ray", "🧠 KI-X-Ray"),
                    );
                }
                if let Some(ref ct) = self.comet_tracker {
                    ui.separator();
                    let col = if ct.phase == CometPhase::VectorLocked {
                        egui::Color32::from_rgb(100, 235, 185)
                    } else {
                        egui::Color32::from_rgb(255, 185, 95)
                    };
                    ui.colored_label(
                        col,
                        format!(
                            "☄ {} ({:+.1}, {:+.1}\"/m)",
                            if ct.phase == CometPhase::VectorLocked {
                                t("Vector Lock", "Vektor-Lock")
                            } else {
                                t("Measuring...", "Messe...")
                            },
                            ct.ra_as_min,
                            ct.dec_as_min
                        ),
                    );
                }

                // Sprach-Dropdown ganz rechts in der Kopfzeile (EN Standard / DE umschaltbar)
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let prev_lang = self.cfg.language;
                    egui::ComboBox::from_id_salt("ui_lang_combo")
                        .width(64.0)
                        .selected_text(format!("🌐 {}", self.cfg.language.code()))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.cfg.language, UiLanguage::En, "🇬🇧 English");
                            ui.selectable_value(&mut self.cfg.language, UiLanguage::De, "🇩🇪 Deutsch");
                        });
                    if self.cfg.language != prev_lang {
                        set_language(self.cfg.language);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                            self.cfg.language.window_title().to_string(),
                        ));
                        self.save_config();
                    }
                });
            });
        });

        egui::Panel::bottom("guiding_graph")
            .resizable(true)
            .default_size(250.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        egui::Color32::from_rgb(136, 192, 208),
                        format!("⚡ {}", self.last_pulse_summary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button(t("📜 Open Log", "📜 Log öffnen")).clicked() {
                            self.active_tab = ActiveTab::PulseLog;
                        }
                    });
                });
                ui.separator();
                self.graph_panel
                    .show(ui, self.controller.params.guide_rate_arcsec_s as f32);
            });

        egui::Panel::left("sidebar")
            .default_size(275.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading(t("Capture & Guiding", "Aufnahme & Guiding"));
                    ui.add_space(4.0);

                    if self.cam_info.is_none() {
                        if ui
                            .add(
                                egui::Button::new(t("🔌 Connect Hardware", "🔌 Hardware verbinden"))
                                    .min_size(egui::vec2(250.0, 26.0)),
                            )
                            .clicked()
                        {
                            self.active_tab = ActiveTab::Hardware;
                        }
                    } else {
                        let lbl = if self.looping {
                            t("⏹ Stop Loop", "⏹ Loop stoppen")
                        } else {
                            t("▶ Start Loop", "▶ Loop starten")
                        };
                        if ui
                            .add(egui::Button::new(lbl).min_size(egui::vec2(250.0, 26.0)))
                            .clicked()
                        {
                            self.looping = !self.looping;
                            if self.looping {
                                self.last_cam_frame_at = Some(Instant::now());
                                self.cam_watchdog_tripped = false;
                            } else {
                                self.last_cam_frame_at = None;
                                self.cam_watchdog_tripped = false;
                                self.orchestrator.stop();
                                self.reset_temporal_state();
                                self.wizard.abort();
                            }
                            let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                                active: self.looping,
                                exposure_s: self.exposure_s,
                            });
                        }
                    }

                    ui.add_space(4.0);
                    let can_track = self.looping
                        && !self.mount_state.slewing
                        && !self.wizard.is_running()
                        && self.model_mgr.is_loaded()
                        && (!self.detected_stars.is_empty() || self.orchestrator.active);
                    ui.add_enabled_ui(can_track, |ui| {
                        let btn_txt = if self.orchestrator.active {
                            t("■ Stop Guiding", "■ Guiding stoppen")
                        } else {
                            t("▶ Start Guiding (Lock)", "▶ Guiding starten (Lock)")
                        };
                        if ui
                            .add(egui::Button::new(btn_txt).min_size(egui::vec2(250.0, 28.0)))
                            .clicked()
                        {
                            if self.orchestrator.active {
                                self.orchestrator.stop();
                                self.phd2_logger.end_session();
                                self.reset_temporal_state();
                            } else if let Some((seq_len, patch_size)) = self
                                .model_mgr
                                .active_manifest()
                                .map(|m| (m.seq_len, m.patch_size))
                            {
                                self.graph_panel.clear();
                                self.reset_temporal_state();
                                let mut combined = self.manual_preferred_stars.clone();
                                for s in &self.detected_stars {
                                    if !combined
                                        .iter()
                                        .any(|m| (m.x - s.x).hypot(m.y - s.y) < 12.0)
                                    {
                                        combined.push(s.clone());
                                    }
                                }
                                self.orchestrator.lock_stars(
                                    &combined,
                                    seq_len,
                                    patch_size,
                                );
                                if self.orchestrator.active {
                                    self.begin_phd2_log_session();
                                }
                            }
                        }
                    });

                    if self.mount_state.connected {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui.small_button(t("🎯 Equator", "🎯 Äquator")).clicked() {
                                let _ = self.mount_worker.tx.send(MountCmd::SlewToCalibrationSpot);
                            }
                            if ui.small_button("🔄 Flip").clicked() {
                                let _ = self.mount_worker.tx.send(MountCmd::TriggerMeridianFlip);
                            }
                        });
                    }

                    ui.add_space(6.0);
                    if ui
                        .add(
                            egui::Slider::new(&mut self.exposure_s, 0.001..=10.0)
                                .logarithmic(true)
                                .max_decimals(3)
                                .text(t("Exposure (s)", "Belichtung (s)")),
                        )
                        .changed()
                    {
                        self.last_cam_frame_at = Some(Instant::now());
                        self.sync_dark_for_current_exposure();
                        if self.looping {
                            let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                                active: true,
                                exposure_s: self.exposure_s,
                            });
                        }
                    }
                    ui.checkbox(
                        &mut self.cfg.guiding.auto_exposure_enabled,
                        t("⚡ Auto-Exposure (Dark Snap)", "⚡ Belichtungsautomatik (Dark-Raster)"),
                    );
                    if self.cfg.guiding.auto_exposure_enabled {
                        ui.indent("auto_exp_cfg", |ui| {
                            ui.add(
                                egui::Slider::new(
                                    &mut self.cfg.guiding.auto_exposure_min_s,
                                    0.1..=2.0,
                                )
                                .step_by(0.1)
                                .text("Min (s)"),
                            );
                            let min_e = self.cfg.guiding.auto_exposure_min_s;
                            if self.cfg.guiding.auto_exposure_max_s < min_e {
                                self.cfg.guiding.auto_exposure_max_s = min_e;
                            }
                            ui.add(
                                egui::Slider::new(
                                    &mut self.cfg.guiding.auto_exposure_max_s,
                                    min_e..=5.0,
                                )
                                .step_by(0.1)
                                .text("Max (s)"),
                            );
                            ui.add(
                                egui::Slider::new(
                                    &mut self.cfg.guiding.auto_exposure_target_snr,
                                    8.0..=50.0,
                                )
                                .step_by(1.0)
                                .text(t("Target SNR", "Ziel-SNR")),
                            );
                            let dark_cnt = self.dark_cal.library_entries.len();
                            ui.small(if dark_cnt >= 2 {
                                if is_de() {
                                    format!("Dunkelbild-Raster aktiv ({dark_cnt} Stufen)")
                                } else {
                                    format!("Dark Library Snap active ({dark_cnt} tiers)")
                                }
                            } else {
                                t(
                                    "Standard tiers (0.2–5.0s; Dark Library optional)",
                                    "Standard-Stufen (0.2–5.0s; Dunkelbilder optional)",
                                )
                                .into()
                            });
                        });
                    }
                    ui.checkbox(&mut self.viewport.auto_stretch, "STF Auto-Stretch");
                    ui.checkbox(
                        &mut self.viewport.show_psf_preview,
                        t("🗺 2D PSF/Seeing Preview", "🗺 2D-PSF/Seeing-Vorschau"),
                    );
                    ui.checkbox(
                        &mut self.cloud_coasting_enabled,
                        t("☁ Cloud Coasting (Blind PPEC+Drift)", "☁ Wolken-Überbrückung (Blind PPEC+Drift)"),
                    );

                    if let Some(t0) = self.cloud_lost_since {
                        let cs = t0.elapsed().as_secs_f64();
                        ui.colored_label(
                            egui::Color32::from_rgb(235, 203, 139),
                            if is_de() {
                                format!("☁ Wolken-Überbrückung aktiv ({:.0}s | {} Pulse)", cs, self.cloud_coasting_pulses)
                            } else {
                                format!("☁ Cloud coasting active ({:.0}s | {} pulses)", cs, self.cloud_coasting_pulses)
                            },
                        );
                    }
                    if let Some(ref st) = self.settling {
                        let in_s = st
                            .in_range_since
                            .map(|t| t.elapsed().as_secs_f64())
                            .unwrap_or(0.0);
                        let frac = (in_s / st.params.time_s.max(0.1)).clamp(0.0, 1.0) as f32;
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(format!(
                                    "🎯 N.I.N.A. Settling: {:.2}/{:.2} px ({:.1}/{:.0}s)",
                                    st.last_dist_px, st.params.pixels, in_s, st.params.time_s
                                ))
                                .animate(true),
                        );
                    }

                    ui.separator();
                    ui.heading(t("Controller (Temporal + PPEC)", "Regler (Temporal + PPEC)"));
                    ui.checkbox(
                        &mut self.controller.params.enabled,
                        t("PulseGuide output active", "PulseGuide-Ausgabe aktiv"),
                    );

                    ui.horizontal(|ui| {
                        ui.label("Temporal:");
                        ui.selectable_value(
                            &mut self.temporal_mode,
                            TemporalMode::ClassicKalman,
                            t("Classic", "Klassisch"),
                        );
                        ui.add_enabled_ui(self.corrector.is_loaded(), |ui| {
                            ui.selectable_value(
                                &mut self.temporal_mode,
                                TemporalMode::NeuralCorrector,
                                t("AI Corrector", "KI-Korrektor"),
                            );
                        });
                    });

                    match self.temporal_mode {
                        TemporalMode::ClassicKalman => {
                            if ui
                                .checkbox(
                                    &mut self.use_kalman_pref,
                                    t("Kalman + Drift Feed-Forward", "Kalman + Drift-Vorsteuerung"),
                                )
                                .changed()
                            {
                                self.controller.params.use_kalman = self.use_kalman_pref;
                            }
                        }
                        TemporalMode::NeuralCorrector => {
                            ui.small(format!(
                                "Stage-3 Δ: RA {:+.2}\" | DEC {:+.2}\"",
                                self.corrector.last_delta_ra, self.corrector.last_delta_dec
                            ));
                            ui.add(
                                egui::Slider::new(
                                    &mut self.corrector.max_correction_as,
                                    0.2..=2.5,
                                )
                                .step_by(0.1)
                                .text(t("Max AI corr. (\")", "Max. KI-Korr. (\")")),
                            );
                        }
                    }

                    if !self.corrector.is_loaded()
                        && ui
                            .small_button(t(
                                "🔄 Load models/corrector_v2.onnx",
                                "🔄 models/corrector_v2.onnx laden",
                            ))
                            .clicked()
                    {
                        let res = self
                            .corrector
                            .load(self.model_mgr.env(), "models/corrector_v2.onnx")
                            .or_else(|_| {
                                self.corrector
                                    .load(self.model_mgr.env(), "models/corrector_v1.onnx")
                            });
                        match res {
                            Ok(()) => {
                                self.status_line = t(
                                    "Stage-3 AI Corrector loaded",
                                    "Stufe-3 KI-Korrektor geladen",
                                )
                                .into();
                                self.last_error = None;
                            }
                            Err(e) => self.last_error = Some(format!("{}: {e}", t("Corrector", "Korrektor"))),
                        }
                    }

                    ui.checkbox(&mut self.ppec_enabled, t("PPEC (Periodic Error)", "PPEC (Periodenfehler)"));
                    if self.ppec_enabled {
                        ui.add(
                            egui::Slider::new(&mut self.ppec.predictive_weight, 0.0..=1.0)
                                .step_by(0.05)
                                .text(t("PPEC weight", "PPEC-Gewicht")),
                        );
                        ui.horizontal(|ui| {
                            ui.small(t("Post-slew:", "Nach Schwenk:"));
                            ui.selectable_value(
                                &mut self.cfg.hardware.post_slew_pe_mode,
                                PostSlewPeMode::RelockSidereal,
                                t("Phase re-lock", "Phase einlernen"),
                            );
                            ui.selectable_value(
                                &mut self.cfg.hardware.post_slew_pe_mode,
                                PostSlewPeMode::GuideImmediately,
                                t("Guide immediately", "Sofort guiden"),
                            );
                        });
                        if self.ppec.is_relocking() {
                            let rs = self.ppec.relock_status();
                            let mode_lbl = if self.sidereal_relock_active {
                                "🛰 Sidereal Phase Re-Lock"
                            } else {
                                "🔄 BG Phase Re-Lock"
                            };
                            ui.add(
                                egui::ProgressBar::new(rs.confidence)
                                    .text(format!(
                                        "{mode_lbl}: {:.0}% ({:.0}s)",
                                        rs.confidence * 100.0,
                                        rs.elapsed_s
                                    ))
                                    .animate(true),
                            );
                            ui.small(&rs.status_text);
                            if ui
                                .small_button(t("⏭ Skip / Guide immediately", "⏭ Überspringen / Sofort guiden"))
                                .clicked()
                            {
                                self.ppec.force_finish_relock();
                                if self.sidereal_relock_active {
                                    self.sidereal_relock_active = false;
                                    self.orchestrator.rezero_anchors_to_current();
                                    self.controller.reset();
                                    self.corrector.reset();
                                }
                            }
                        }
                        ui.small(format!(
                            "PPEC: {:.2}s (±{:.2}\") | {:.0}s (±{:.2}\")",
                            self.ppec.fast_period_s,
                            self.ppec.fast_amplitude_arcsec(),
                            self.ppec.slow_period_s,
                            self.ppec.slow_amplitude_arcsec(),
                        ));
                    }
                    ui.add(
                        egui::Slider::new(&mut self.controller.params.aggression_ra, 0.1..=1.0)
                            .step_by(0.05)
                            .text(t("RA Aggression", "RA-Aggressivität")),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.controller.params.aggression_dec, 0.1..=1.0)
                            .step_by(0.05)
                            .text(t("DEC Aggression", "DEC-Aggressivität")),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.controller.params.min_move_arcsec, 0.0..=0.5)
                            .step_by(0.02)
                            .text("Min-Move (\")"),
                    );
                    ui.horizontal(|ui| {
                        ui.small("DEC:");
                        ui.selectable_value(
                            &mut self.controller.params.dec_guide_mode,
                            DecGuideMode::Both,
                            t("Both", "Beide"),
                        );
                        ui.selectable_value(
                            &mut self.controller.params.dec_guide_mode,
                            DecGuideMode::NorthOnly,
                            t("North", "Nord"),
                        );
                        ui.selectable_value(
                            &mut self.controller.params.dec_guide_mode,
                            DecGuideMode::SouthOnly,
                            t("South", "Süd"),
                        );
                    });
                    ui.add(
                        egui::Slider::new(&mut self.controller.params.dec_backlash_ms, 0.0..=1200.0)
                            .step_by(10.0)
                            .text(t("DEC Backlash (ms)", "DEC-Getriebespiel (ms)")),
                    );
                    if self.controller.params.dec_backlash_ms > 15.0 {
                        ui.add(
                            egui::Slider::new(
                                &mut self.controller.params.dec_backlash_comp_factor,
                                0.0..=1.0,
                            )
                            .step_by(0.05)
                            .text(t("Backlash comp.", "Spiel-Komp.")),
                        );
                        if self.controller.last_backlash_kick_ms > 0 {
                            ui.small(if is_de() {
                                format!("⚡ Letzter Backlash-Kick: +{} ms", self.controller.last_backlash_kick_ms)
                            } else {
                                format!("⚡ Last backlash kick: +{} ms", self.controller.last_backlash_kick_ms)
                            });
                        }
                    }

                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.small_button(t("💾 Save Config", "💾 Konfiguration speichern")).clicked() {
                            self.save_config();
                            self.status_line = t(
                                "Settings saved to config.toml",
                                "Einstellungen in config.toml gespeichert",
                            )
                            .into();
                        }
                    });
                    let hp_label = if let Some(ref prof) = self.dark_cal.profile {
                        format!(
                            "{} ({} HP + {} RTS)",
                            prof.bad_pixels.len(),
                            prof.static_hp_count,
                            prof.rts_pixel_count
                        )
                    } else {
                        format!("{}", self.wizard.report.hot_pixels.len())
                    };
                    ui.small(format!(
                        "2D-Matrix: {} | BPM: {} | Bans: {}",
                        if self.calib_matrix.valid {
                            t("ACTIVE", "AKTIV")
                        } else {
                            t("0° Default", "0° Std")
                        },
                        hp_label,
                        self.orchestrator.banned_objects.len()
                    ));

                    if let Some(err) = self.last_error.clone() {
                        ui.separator();
                        ui.colored_label(egui::Color32::from_rgb(235, 110, 110), &err);
                        ui.horizontal_wrapped(|ui| {
                            if self.cam_watchdog_tripped
                                && ui
                                    .small_button(t("🔄 Reconnect Camera", "🔄 Kamera neu verbinden"))
                                    .clicked()
                            {
                                self.reconnect_camera();
                            }
                            if self.mount_watchdog_tripped
                                && self.mount_protocol != MountProtocol::OnCameraSt4
                                && ui
                                    .small_button(t("🔄 Reconnect Mount", "🔄 Montierung neu verbinden"))
                                    .clicked()
                            {
                                self.reconnect_mount();
                            }
                            if ui.small_button(t("✖ Dismiss", "✖ Quittieren")).clicked() {
                                self.last_error = None;
                            }
                        });
                    }
                });
            });

        // Rechter Stern-Inspektor (sichtbar bei Linksklick / Rechtsklick oder aktivem Kometen-Tracking)
        if self.active_tab == ActiveTab::LiveViewport
            && (self.inspected_pos.is_some()
                || self.star_scan.is_some()
                || self.comet_tracker.is_some())
        {
            egui::Panel::right("star_inspector")
                .resizable(true)
                .default_size(275.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.heading(t("⭐ Star Inspector", "⭐ Stern-Inspektor"));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("✖").clicked() {
                                    self.inspected_pos = None;
                                    self.inspected_slot_id = None;
                                    self.inspected_metrics = None;
                                    self.star_scan = None;
                                }
                            });
                        });
                        ui.separator();

                        // Live-Vergrößerungsansicht (32×32 Crop um genau diesen Stern)
                        if let Some(tex_id) = self.viewport.zoom_texture() {
                            let sz = egui::vec2(170.0, 170.0);
                            ui.vertical_centered(|ui| {
                                let (zrect, _) = ui.allocate_exact_size(sz, egui::Sense::hover());
                                let p = ui.painter_at(zrect);
                                p.image(
                                    tex_id,
                                    zrect,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );
                                p.rect_stroke(
                                    zrect,
                                    0.0,
                                    egui::Stroke::new(1.2, egui::Color32::from_rgb(136, 192, 208)),
                                    egui::StrokeKind::Outside,
                                );
                                let c = zrect.center();
                                let cc = egui::Color32::from_rgba_unmultiplied(235, 203, 139, 130);
                                p.line_segment(
                                    [egui::pos2(zrect.min.x, c.y), egui::pos2(zrect.max.x, c.y)],
                                    egui::Stroke::new(0.8, cc),
                                );
                                p.line_segment(
                                    [egui::pos2(c.x, zrect.min.y), egui::pos2(c.x, zrect.max.y)],
                                    egui::Stroke::new(0.8, cc),
                                );
                            });
                            ui.small(t(
                                "Live Zoom (32×32 px around selected star)",
                                "Live-Zoom (32×32 px um gewählten Stern)",
                            ));
                        }

                        ui.add_space(6.0);

                        // Fall 1: Aktiver / abgeschlossener Rechtsklick-Scan für neuen Stern
                        if let Some(scan) = self.star_scan.clone() {
                            ui.group(|ui| {
                                ui.strong(t("🔍 Star Candidate Scan", "🔍 Stern-Kandidaten-Scan"));
                                if !scan.done {
                                    let got = scan.samples.len();
                                    let tot = scan.target_frames.max(1);
                                    let frac = (got as f32 / tot as f32).clamp(0.0, 1.0);
                                    ui.add(
                                        egui::ProgressBar::new(frac)
                                            .text(if is_de() {
                                                format!("Analysiere Stern: {got}/{tot} Bilder...")
                                            } else {
                                                format!("Analyzing star: {got}/{tot} frames...")
                                            })
                                            .animate(true),
                                    );
                                    ui.small(t(
                                        "Argus checks SNR, FWHM, saturation and position stability...",
                                        "Argus prüft SNR, FWHM, Sättigung und Positions-Stabilität...",
                                    ));
                                } else {
                                    let (v_lbl, v_col) = match scan.verdict {
                                        StarVerdict::Recommended => (
                                            t("✅ Argus Verdict: RECOMMENDED", "✅ Argus-Empfehlung: EMPFOHLEN"),
                                            egui::Color32::from_rgb(163, 190, 140),
                                        ),
                                        StarVerdict::Marginal => (
                                            t("⚠ Argus Verdict: MARGINAL", "⚠ Argus-Empfehlung: BEDINGT GEEIGNET"),
                                            egui::Color32::from_rgb(235, 203, 139),
                                        ),
                                        StarVerdict::NotRecommended => (
                                            t("❌ Argus Verdict: NOT RECOMMENDED", "❌ Argus-Empfehlung: NICHT EMPFOHLEN"),
                                            egui::Color32::from_rgb(224, 108, 117),
                                        ),
                                    };
                                    ui.colored_label(v_col, v_lbl);
                                    ui.small(&scan.reason);
                                    ui.add_space(4.0);
                                    ui.monospace(if is_de() {
                                        format!(
                                            "Pos: ({:.1}, {:.1}) px\nØ SNR: {:.1} | FWHM: {:.2} px\nJitter: {:.2} px | Sätt.: {:.0}%",
                                            scan.cx, scan.cy, scan.mean_snr, scan.mean_fwhm_px, scan.jitter_px, scan.max_sat * 100.0
                                        )
                                    } else {
                                        format!(
                                            "Pos: ({:.1}, {:.1}) px\nAvg SNR: {:.1} | FWHM: {:.2} px\nJitter: {:.2} px | Sat: {:.0}%",
                                            scan.cx, scan.cy, scan.mean_snr, scan.mean_fwhm_px, scan.jitter_px, scan.max_sat * 100.0
                                        )
                                    });
                                    ui.add_space(6.0);
                                    let add_txt = if scan.verdict == StarVerdict::NotRecommended {
                                        t("➕ Add to Swarm Anyway", "➕ Trotzdem zum Schwarm hinzufügen")
                                    } else {
                                        t("➕ Add to Swarm", "➕ Zum Schwarm hinzufügen")
                                    };
                                    if ui
                                        .add(egui::Button::new(add_txt).min_size(egui::vec2(230.0, 26.0)))
                                        .clicked()
                                    {
                                        if self.orchestrator.active {
                                            if let Some(new_id) = self.orchestrator.add_manual_star(
                                                scan.cx,
                                                scan.cy,
                                                scan.mean_snr,
                                            ) {
                                                self.inspected_slot_id = Some(new_id);
                                                self.status_line = if is_de() {
                                                    format!("➕ Stern #{new_id} manuell zum Schwarm hinzugefügt ({:.0}, {:.0})", scan.cx, scan.cy)
                                                } else {
                                                    format!("➕ Star #{new_id} manually added to swarm ({:.0}, {:.0})", scan.cx, scan.cy)
                                                };
                                            }
                                        } else {
                                            self.manual_preferred_stars.push(DetectedStar {
                                                x: scan.cx,
                                                y: scan.cy,
                                                peak: 0.0,
                                                snr: scan.mean_snr,
                                                elongation: 1.0,
                                            });
                                            self.status_line = if is_de() {
                                                format!("➕ Stern ({:.0}, {:.0}) für nächsten Guiding-Start vorgemerkt", scan.cx, scan.cy)
                                            } else {
                                                format!("➕ Star ({:.0}, {:.0}) queued for next guiding start", scan.cx, scan.cy)
                                            };
                                        }
                                        self.star_scan = None;
                                    }
                                    if ui.button(t("✖ Discard", "✖ Verwerfen")).clicked() {
                                        self.star_scan = None;
                                    }
                                }
                            });
                        }

                        // Fall 2: Stern ist bereits aktiver Slot im Schwarm
                        if let Some(slot_id) = self.inspected_slot_id {
                            if let Some(slot) = self.orchestrator.slot_by_id(slot_id).cloned() {
                                ui.add_space(4.0);
                                ui.group(|ui| {
                                    ui.strong(format!("🛰 {} #{}", t("Swarm Star", "Schwarm-Stern"), slot.id));
                                    let st_txt = if slot.gated_out {
                                        (
                                            t("⚠ Temporarily gated out (outlier)", "⚠ Temporär ausgeblendet (Ausreißer)"),
                                            egui::Color32::from_rgb(224, 108, 117),
                                        )
                                    } else {
                                        (
                                            t("✔ Active in Hive Swarm", "✔ Aktiv im Hive-Schwarm"),
                                            egui::Color32::from_rgb(163, 190, 140),
                                        )
                                    };
                                    ui.colored_label(st_txt.1, st_txt.0);
                                    let ps = self.plate_scale() as f32;
                                    ui.monospace(if is_de() {
                                        format!(
                                            "Pos: ({:.2}, {:.2}) px\nAnker: ({:.2}, {:.2}) px\nKI-σ: ±{:.3} / ±{:.3} px\n      (±{:.2}\" / ±{:.2}\")\nSeeing-RMS: {:.2} px\nPSF-Karte: {} Bilder",
                                            slot.pred_x, slot.pred_y, slot.anchor_x, slot.anchor_y,
                                            slot.sigma_x, slot.sigma_y, slot.sigma_x * ps, slot.sigma_y * ps,
                                            slot.seeing_rms_px, slot.psf_frames
                                        )
                                    } else {
                                        format!(
                                            "Pos: ({:.2}, {:.2}) px\nAnchor: ({:.2}, {:.2}) px\nAI-σ: ±{:.3} / ±{:.3} px\n      (±{:.2}\" / ±{:.2}\")\nSeeing RMS: {:.2} px\nPSF Map: {} frames",
                                            slot.pred_x, slot.pred_y, slot.anchor_x, slot.anchor_y,
                                            slot.sigma_x, slot.sigma_y, slot.sigma_x * ps, slot.sigma_y * ps,
                                            slot.seeing_rms_px, slot.psf_frames
                                        )
                                    });
                                    ui.add_space(6.0);
                                    if ui
                                        .add(
                                            egui::Button::new(t("✖ Remove from Swarm", "✖ Aus Schwarm entfernen"))
                                                .min_size(egui::vec2(230.0, 24.0)),
                                        )
                                        .clicked()
                                    {
                                        self.orchestrator.remove_slot(slot_id, false);
                                        self.inspected_slot_id = None;
                                        self.status_line = if is_de() {
                                            format!("Stern #{slot_id} aus Schwarm entfernt.")
                                        } else {
                                            format!("Star #{slot_id} removed from swarm.")
                                        };
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(t(
                                                "🚫 Remove & Ignore Permanently",
                                                "🚫 Entfernen & dauerhaft ignorieren",
                                            ))
                                            .min_size(egui::vec2(230.0, 24.0)),
                                        )
                                        .clicked()
                                    {
                                        self.orchestrator.remove_slot(slot_id, true);
                                        self.inspected_slot_id = None;
                                        self.status_line = if is_de() {
                                            format!("Stern #{slot_id} entfernt & dauerhaft ignoriert.")
                                        } else {
                                            format!("Star #{slot_id} removed & permanently ignored.")
                                        };
                                    }
                                });

                                // Wenn eine 2D-Seeing-Karte für genau diesen Slot existiert, auch im Panel zeigen!
                                if let Some((t_mean, t_std, sid, p, frames)) =
                                    self.viewport.psf_textures()
                                {
                                    if sid == slot_id {
                                        ui.add_space(4.0);
                                        ui.group(|ui| {
                                            ui.small(if is_de() {
                                                format!("🗺 2D-Seeing-Karte #{sid} ({p}×{p}, {frames} Fr.)")
                                            } else {
                                                format!("🗺 2D Seeing Map #{sid} ({p}×{p}, {frames} fr.)")
                                            });
                                            ui.horizontal(|ui| {
                                                let uv = egui::Rect::from_min_max(
                                                    egui::pos2(0.0, 0.0),
                                                    egui::pos2(1.0, 1.0),
                                                );
                                                let (r1, _) = ui.allocate_exact_size(
                                                    egui::vec2(108.0, 108.0),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter_at(r1).image(
                                                    t_mean,
                                                    r1,
                                                    uv,
                                                    egui::Color32::WHITE,
                                                );
                                                let (r2, _) = ui.allocate_exact_size(
                                                    egui::vec2(108.0, 108.0),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter_at(r2).image(
                                                    t_std,
                                                    r2,
                                                    uv,
                                                    egui::Color32::WHITE,
                                                );
                                            });
                                        });
                                    }
                                }
                            }
                        }

                        // Live-Sensor-Metriken des gewählten Sterns (auch für nicht-getrackte Sterne!)
                        if let Some(ref m) = self.inspected_metrics {
                            ui.add_space(4.0);
                            ui.group(|ui| {
                                ui.strong(t("📊 Live Star Metrics", "📊 Live-Stern-Messung"));
                                ui.monospace(if is_de() {
                                    format!(
                                        "Zentrum: ({:.1}, {:.1}) px\nSNR: {:.1} | FWHM: {:.2} px\nSpitze: {:.0} ADU ({:.0}% Sätt.)\nHintergrund: {:.0} ± {:.1} ADU",
                                        m.cx, m.cy, m.snr, m.fwhm_px, m.peak_adu, m.sat_ratio * 100.0, m.bg_adu, m.bg_noise
                                    )
                                } else {
                                    format!(
                                        "Center: ({:.1}, {:.1}) px\nSNR: {:.1} | FWHM: {:.2} px\nPeak: {:.0} ADU ({:.0}% sat.)\nBackground: {:.0} ± {:.1} ADU",
                                        m.cx, m.cy, m.snr, m.fwhm_px, m.peak_adu, m.sat_ratio * 100.0, m.bg_adu, m.bg_noise
                                    )
                                });
                                if self.inspected_slot_id.is_none() && self.star_scan.is_none() {
                                    ui.add_space(4.0);
                                    if ui
                                        .add(
                                            egui::Button::new(t(
                                                "🔍 Scan & Evaluate for Swarm",
                                                "🔍 Scannen & für Schwarm prüfen",
                                            ))
                                            .min_size(egui::vec2(230.0, 24.0)),
                                        )
                                        .clicked()
                                    {
                                        self.star_scan = Some(StarCandidateScan {
                                            cx: m.cx,
                                            cy: m.cy,
                                            target_frames: 5,
                                            samples: Vec::with_capacity(5),
                                            done: false,
                                            verdict: StarVerdict::Marginal,
                                            reason: String::new(),
                                            mean_snr: 0.0,
                                            mean_fwhm_px: 0.0,
                                            jitter_px: 0.0,
                                            max_sat: 0.0,
                                        });
                                    }
                                }
                            });
                        }

                        // Kometen-Vektor-Tracking & Hauptoptik-Zentrierung (Boresight)
                        ui.add_space(4.0);
                        ui.group(|ui| {
                            ui.strong(t("☄ Comet Vector & Main Scope", "☄ Kometen-Vektor & Hauptoptik"));
                            if let Some(ct) = self.comet_tracker.clone() {
                                if ct.phase == CometPhase::Measuring {
                                    let el = ct.started_at.elapsed().as_secs_f64();
                                    let frac = (el / ct.measure_duration_s.max(1.0)).clamp(0.0, 1.0) as f32;
                                    ui.add(
                                        egui::ProgressBar::new(frac)
                                            .text(if is_de() {
                                                format!("☄ Messe Vektor: {:.0}/{:.0}s ({} Samples)", el, ct.measure_duration_s, ct.samples.len())
                                            } else {
                                                format!("☄ Measuring vector: {:.0}/{:.0}s ({} samples)", el, ct.measure_duration_s, ct.samples.len())
                                            })
                                            .animate(true),
                                    );
                                    ui.monospace(if is_de() {
                                        format!("Live-Rate:\nRA  {:+.2} \"/min\nDEC {:+.2} \"/min\nGüte R²: {:.0}%", ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0)
                                    } else {
                                        format!("Live Rate:\nRA  {:+.2} \"/min\nDEC {:+.2} \"/min\nFit R²: {:.0}%", ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0)
                                    });
                                    ui.horizontal(|ui| {
                                        if ct.samples.len() >= 4
                                            && ui.button(t("⚡ Lock Now", "⚡ Jetzt locken")).clicked()
                                        {
                                            if let Some(ref mut live_ct) = self.comet_tracker {
                                                live_ct.phase = CometPhase::VectorLocked;
                                            }
                                        }
                                        if ui.button(t("⏹ Cancel", "⏹ Abbrechen")).clicked() {
                                            self.comet_tracker = None;
                                        }
                                    });
                                } else {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(100, 235, 185),
                                        t("✔ Locked onto constant velocity vector!", "✔ Auf konstantem Bewegungsvektor verriegelt!"),
                                    );
                                    ui.small(t(
                                        "Noisy comet coma is ignored — the 20-star mesh shifts smoothly at the exact comet vector.",
                                        "Wackeliges Kometenbild wird ignoriert — das 20-Sterne-Gitter verschiebt sich exakt mit dem Kometen-Vektor.",
                                    ));
                                    ui.monospace(if is_de() {
                                        format!("RA-Rate:  {:+.2} \"/min\nDEC-Rate: {:+.2} \"/min\nTempo:    {:.2} \"/min | R² {:.0}%", ct.ra_as_min, ct.dec_as_min, ct.ra_as_min.hypot(ct.dec_as_min), ct.r2 * 100.0)
                                    } else {
                                        format!("RA Rate:  {:+.2} \"/min\nDEC Rate: {:+.2} \"/min\nSpeed:    {:.2} \"/min | R² {:.0}%", ct.ra_as_min, ct.dec_as_min, ct.ra_as_min.hypot(ct.dec_as_min), ct.r2 * 100.0)
                                    });
                                    if ui
                                        .add(
                                            egui::Button::new(t("⏹ Stop Comet Vector Tracking", "⏹ Kometen-Nachführung stoppen"))
                                                .min_size(egui::vec2(230.0, 24.0)),
                                        )
                                        .clicked()
                                    {
                                        self.comet_tracker = None;
                                        self.status_line = t(
                                            "Comet vector tracking stopped — normal star guiding.",
                                            "Kometen-Nachführung beendet — normales Stern-Guiding.",
                                        )
                                        .into();
                                    }
                                }
                            } else if let Some((ix, iy)) = self.inspected_pos {
                                // Prüfen, ob an dieser Position schon ein proaktiv erkannter △-Drifter sitzt!
                                let pro_hit = self
                                    .sky_tracks
                                    .iter()
                                    .find(|tr| {
                                        tr.confirmed_drifter && (tr.x - ix).hypot(tr.y - iy) < 22.0
                                    })
                                    .cloned();
                                if let Some(tr) = pro_hit {
                                    let ps = self.plate_scale();
                                    let (ra_m, dec_m) = self.active_calib_matrix().sensor_to_mount(
                                        tr.vx_px_s * ps * 60.0,
                                        tr.vy_px_s * ps * 60.0,
                                        self.mount_state.side_of_pier,
                                        self.auto_pier_flip,
                                    );
                                    ui.colored_label(
                                        egui::Color32::from_rgb(255, 185, 85),
                                        if is_de() {
                                            format!("△ Proaktiv erkannt: RA {:+.1} / DEC {:+.1}\"/min (R² {:.0}%)", ra_m, dec_m, tr.r2 * 100.0)
                                        } else {
                                            format!("△ Auto-detected drift: RA {:+.1} / DEC {:+.1}\"/min (R² {:.0}%)", ra_m, dec_m, tr.r2 * 100.0)
                                        },
                                    );
                                    if ui
                                        .add(
                                            egui::Button::new(t(
                                                "⚡ Lock Directly onto Detected Vector",
                                                "⚡ Direkt auf erkannten Vektor locken",
                                            ))
                                            .min_size(egui::vec2(230.0, 26.0)),
                                        )
                                        .clicked()
                                    {
                                        self.star_scan = None;
                                        self.comet_tracker = Some(CometVectorTracker {
                                            phase: CometPhase::VectorLocked,
                                            pos_x: tr.x,
                                            pos_y: tr.y,
                                            started_at: Instant::now(),
                                            measure_duration_s: self.comet_measure_secs,
                                            bg_anchors: Vec::new(),
                                            samples: tr.samples.iter().copied().collect(),
                                            vx_px_s: tr.vx_px_s,
                                            vy_px_s: tr.vy_px_s,
                                            ra_as_min: ra_m.clamp(-180.0, 180.0),
                                            dec_as_min: dec_m.clamp(-180.0, 180.0),
                                            r2: tr.r2,
                                        });
                                        self.status_line = if is_de() {
                                            format!("☄ Sofort auf erkannten Kometen-Vektor gelockt: RA {:+.1}, DEC {:+.1}\"/min", ra_m, dec_m)
                                        } else {
                                            format!("☄ Locked immediately onto comet vector: RA {:+.1}, DEC {:+.1}\"/min", ra_m, dec_m)
                                        };
                                    }
                                }
                                ui.horizontal(|ui| {
                                    ui.small(t("Measure duration (s):", "Messdauer (s):"));
                                    ui.add(
                                        egui::DragValue::new(&mut self.comet_measure_secs)
                                            .range(8.0..=60.0)
                                            .speed(1.0),
                                    );
                                });
                                if ui
                                    .add(
                                        egui::Button::new(t("☄ Measure Comet Vector", "☄ Kometen-Vektor einmessen"))
                                            .min_size(egui::vec2(230.0, 26.0)),
                                    )
                                    .clicked()
                                {
                                    let bg_anchors: Vec<(f32, f32)> = self
                                        .detected_stars
                                        .iter()
                                        .filter(|s| (s.x - ix).hypot(s.y - iy) > 25.0)
                                        .take(16)
                                        .map(|s| (s.x, s.y))
                                        .collect();
                                    self.star_scan = None;
                                    self.comet_tracker = Some(CometVectorTracker {
                                        phase: CometPhase::Measuring,
                                        pos_x: ix,
                                        pos_y: iy,
                                        started_at: Instant::now(),
                                        measure_duration_s: self.comet_measure_secs,
                                        bg_anchors,
                                        samples: Vec::new(),
                                        vx_px_s: 0.0,
                                        vy_px_s: 0.0,
                                        ra_as_min: 0.0,
                                        dec_as_min: 0.0,
                                        r2: 0.0,
                                    });
                                    self.status_line = if is_de() {
                                        format!("☄ Messe Kometen-Vektor bei ({ix:.0}, {iy:.0}) gegen Sternen-Gitter...")
                                    } else {
                                        format!("☄ Measuring comet vector at ({ix:.0}, {iy:.0}) against star mesh...")
                                    };
                                }
                            }

                            // Hauptoptik-Zentrierung über 2D-Matrix + Boresight-Offset (ohne externen Plate-Solver!)
                            if let (Some((ix, iy)), Some(info)) = (self.inspected_pos, &self.cam_info) {
                                ui.add_space(4.0);
                                ui.separator();
                                let ps = self.plate_scale();
                                let dx_as = (ix as f64 - info.width as f64 * 0.5) * ps;
                                let dy_as = (iy as f64 - info.height as f64 * 0.5) * ps;
                                let (obj_ra_as, obj_dec_as) = self.active_calib_matrix().sensor_to_mount(
                                    dx_as,
                                    dy_as,
                                    self.mount_state.side_of_pier,
                                    self.auto_pier_flip,
                                );
                                ui.small(format!(
                                    "Boresight Offset: RA {:+.0}\", DEC {:+.0}\"",
                                    self.cfg.guiding.boresight_ra_as,
                                    self.cfg.guiding.boresight_dec_as
                                ));
                                if self.mount_state.connected {
                                    if ui
                                        .add(
                                            egui::Button::new(t(
                                                "🎯 Center Object in Main Scope (Slew)",
                                                "🎯 Objekt in Hauptoptik zentrieren (Schwenk)",
                                            ))
                                            .min_size(egui::vec2(230.0, 24.0)),
                                        )
                                        .clicked()
                                    {
                                        let cos_dec = self
                                            .mount_state
                                            .dec_deg
                                            .to_radians()
                                            .cos()
                                            .abs()
                                            .max(0.15);
                                        let net_ra_as =
                                            obj_ra_as - self.cfg.guiding.boresight_ra_as;
                                        let net_dec_as =
                                            obj_dec_as - self.cfg.guiding.boresight_dec_as;
                                        let target_ra_h = (self.mount_state.ra_hours
                                            + net_ra_as / (15.0 * 3600.0 * cos_dec))
                                            .rem_euclid(24.0);
                                        let target_dec_d = (self.mount_state.dec_deg
                                            + net_dec_as / 3600.0)
                                            .clamp(-89.5, 89.5);
                                        let _ = self.mount_worker.tx.send(MountCmd::SlewTo {
                                            ra_hours: target_ra_h,
                                            dec_deg: target_dec_d,
                                        });
                                        self.status_line = if is_de() {
                                            format!("🎯 Zentriere Objekt in Hauptoptik (RA {target_ra_h:.3}h, Dec {target_dec_d:+.2}°)...")
                                        } else {
                                            format!("🎯 Centering object in main scope (RA {target_ra_h:.3}h, Dec {target_dec_d:+.2}°)...")
                                        };
                                    }
                                }
                                if ui
                                    .small_button(t(
                                        "📐 Save This Star as Main Scope Center (Boresight)",
                                        "📐 Diesen Stern als Hauptoptik-Mitte merken",
                                    ))
                                    .clicked()
                                {
                                    self.cfg.guiding.boresight_ra_as = obj_ra_as;
                                    self.cfg.guiding.boresight_dec_as = obj_dec_as;
                                    self.save_config();
                                    self.status_line = if is_de() {
                                        format!("📐 Boresight gespeichert: RA {:+.1}\", DEC {:+.1}\"", obj_ra_as, obj_dec_as)
                                    } else {
                                        format!("📐 Boresight saved: RA {:+.1}\", DEC {:+.1}\"", obj_ra_as, obj_dec_as)
                                    };
                                }
                            }
                        });
                    });
                });
        }

        egui::CentralPanel::default().show(ui, |ui| match self.active_tab {
            ActiveTab::LiveViewport => {
                let patch = self
                    .model_mgr
                    .active_manifest()
                    .map(|m| m.patch_size)
                    .unwrap_or(16);
                let scanning_now = self.star_scan.as_ref().map(|s| !s.done).unwrap_or(false);
                let ps_f32 = self.plate_scale() as f32;
                let mut drifters: Vec<(f32, f32, f32, f32, f32)> = self
                    .orchestrator
                    .banned_objects
                    .iter()
                    .filter_map(|b| {
                        let spd_px = b.vx_px_per_s.hypot(b.vy_px_per_s);
                        if spd_px < 0.015 {
                            return None; // Manuell gebannter stationärer Stern -> kein Bewegungs-Dreieck
                        }
                        let has_star_here = self
                            .detected_stars
                            .iter()
                            .any(|s| (s.x - b.x).hypot(s.y - b.y) < 16.0)
                            || self
                                .sky_tracks
                                .iter()
                                .any(|tr| tr.missed_frames == 0 && (tr.x - b.x).hypot(tr.y - b.y) < 16.0);
                        if !has_star_here {
                            return None;
                        }
                        let spd = spd_px * ps_f32 * 60.0;
                        Some((b.x, b.y, b.vx_px_per_s, b.vy_px_per_s, spd))
                    })
                    .collect();
                for tr in &self.sky_tracks {
                    if tr.confirmed_drifter
                        && tr.missed_frames == 0
                        && !drifters.iter().any(|d| (d.0 - tr.x).hypot(d.1 - tr.y) < 16.0)
                    {
                        let vx = tr.vx_px_s as f32;
                        let vy = tr.vy_px_s as f32;
                        let spd = vx.hypot(vy) * ps_f32 * 60.0;
                        drifters.push((tr.x, tr.y, vx, vy, spd));
                    }
                }
                let comet_ov = self.comet_tracker.as_ref().map(|ct| {
                    (
                        ct.pos_x,
                        ct.pos_y,
                        ct.vx_px_s as f32,
                        ct.vy_px_s as f32,
                        ct.phase == CometPhase::VectorLocked,
                    )
                });
                if let Some(click) = self.viewport.show(
                    ui,
                    &self.detected_stars,
                    &self.orchestrator.slots,
                    patch,
                    self.inspected_pos,
                    scanning_now,
                    (
                        self.orchestrator.last_fused_dx_px,
                        self.orchestrator.last_fused_dy_px,
                    ),
                    &drifters,
                    comet_ov,
                ) {
                    match click {
                        ViewportClick::Left(ix, iy) => {
                            self.star_scan = None;
                            // Prüfen, ob ein aktiver Schwarm-Slot angeklickt wurde
                            let hit_slot = self
                                .orchestrator
                                .slots
                                .iter()
                                .min_by(|a, b| {
                                    let da = (a.pred_x - ix).hypot(a.pred_y - iy);
                                    let db = (b.pred_x - ix).hypot(b.pred_y - iy);
                                    da.total_cmp(&db)
                                })
                                .filter(|s| (s.pred_x - ix).hypot(s.pred_y - iy) <= 20.0)
                                .map(|s| (s.id, s.pred_x, s.pred_y));

                            if let Some((sid, sx, sy)) = hit_slot {
                                self.inspected_slot_id = Some(sid);
                                self.inspected_pos = Some((sx, sy));
                                self.status_line = if is_de() {
                                    format!("⭐ Schwarm-Stern #{sid} inspiziert")
                                } else {
                                    format!("⭐ Inspecting swarm star #{sid}")
                                };
                            } else {
                                self.inspected_slot_id = None;
                                // Zuerst auf ein proaktiv erkanntes △-Objekt snappen, dann auf erkannte Sterne!
                                let hit_drifter = self
                                    .sky_tracks
                                    .iter()
                                    .filter(|tr| tr.confirmed_drifter)
                                    .min_by(|a, b| {
                                        let da = (a.x - ix).hypot(a.y - iy);
                                        let db = (b.x - ix).hypot(b.y - iy);
                                        da.total_cmp(&db)
                                    })
                                    .filter(|tr| (tr.x - ix).hypot(tr.y - iy) <= 24.0)
                                    .map(|tr| (tr.x, tr.y));
                                let hit_det = self
                                    .detected_stars
                                    .iter()
                                    .min_by(|a, b| {
                                        let da = (a.x - ix).hypot(a.y - iy);
                                        let db = (b.x - ix).hypot(b.y - iy);
                                        da.total_cmp(&db)
                                    })
                                    .filter(|s| (s.x - ix).hypot(s.y - iy) <= 18.0)
                                    .map(|s| (s.x, s.y));
                                self.inspected_pos =
                                    Some(hit_drifter.or(hit_det).unwrap_or((ix, iy)));
                            }
                        }
                        ViewportClick::Right(ix, iy) => {
                            // Rechtsklick auf bestehenden Schwarm-Slot -> direkt im Inspektor zum Entfernen öffnen
                            let hit_slot = self
                                .orchestrator
                                .slots
                                .iter()
                                .min_by(|a, b| {
                                    let da = (a.pred_x - ix).hypot(a.pred_y - iy);
                                    let db = (b.pred_x - ix).hypot(b.pred_y - iy);
                                    da.total_cmp(&db)
                                })
                                .filter(|s| (s.pred_x - ix).hypot(s.pred_y - iy) <= 20.0)
                                .map(|s| (s.id, s.pred_x, s.pred_y));

                            if let Some((sid, sx, sy)) = hit_slot {
                                self.star_scan = None;
                                self.inspected_slot_id = Some(sid);
                                self.inspected_pos = Some((sx, sy));
                                self.status_line = if is_de() {
                                    format!("Rechtsklick auf Stern #{sid} — im rechten Panel aus Schwarm entfernbar")
                                } else {
                                    format!("Right-clicked star #{sid} — removable from swarm in the right panel")
                                };
                            } else {
                                // Rechtsklick auf neuen/kleinen Stern -> 5-Frame-Scan starten!
                                self.inspected_slot_id = None;
                                self.inspected_pos = Some((ix, iy));
                                self.star_scan = Some(StarCandidateScan {
                                    cx: ix,
                                    cy: iy,
                                    target_frames: 5,
                                    samples: Vec::with_capacity(5),
                                    done: false,
                                    verdict: StarVerdict::Marginal,
                                    reason: String::new(),
                                    mean_snr: 0.0,
                                    mean_fwhm_px: 0.0,
                                    jitter_px: 0.0,
                                    max_sat: 0.0,
                                });
                                self.status_line = if is_de() {
                                    format!("🔍 Scanne Stern-Kandidat bei ({ix:.0}, {iy:.0}) über 5 Bilder...")
                                } else {
                                    format!("🔍 Scanning star candidate at ({ix:.0}, {iy:.0}) over 5 frames...")
                                };
                            }
                        }
                    }
                }
            }
            ActiveTab::Hardware => self.show_hardware_tab(ui),
            ActiveTab::AiEngine => self.show_ai_engine_tab(ui),
            ActiveTab::Wizard => {
                self.wizard
                    .show(ui, self.looping, self.mount_state.connected);
            }
            ActiveTab::Benchmark => {
                ui.heading(t("ONNX Runtime Batch Benchmark", "ONNX-Runtime Batch-Benchmark"));
                if let Some(m) = self.model_mgr.active_manifest() {
                    ui.label(if is_de() {
                        format!("Aktives Netz: {}  |  Patch: {}×{} px  |  Sequenz: {} Bilder", m.name, m.patch_size, m.patch_size, m.seq_len)
                    } else {
                        format!("Active Network: {}  |  Patch: {}×{} px  |  Sequence: {} frames", m.name, m.patch_size, m.patch_size, m.seq_len)
                    });
                }
                ui.add_space(8.0);
                if !self.model_mgr.last_benchmark.is_empty() {
                    egui::Grid::new("bench_grid").striped(true).show(ui, |ui| {
                        ui.strong(t("Guide Stars", "Leitsterne"));
                        ui.strong(t("Batch Time", "Batch-Zeit"));
                        ui.strong(t("Per Star", "Pro Stern"));
                        ui.strong("Status");
                        ui.end_row();
                        for pt in &self.model_mgr.last_benchmark {
                            let fits = pt.avg_ms <= self.cfg.model.frame_budget_ms;
                            ui.label(format!("{} {}", pt.stars, t("stars", "Sterne")));
                            ui.label(format!("{:.2} ms", pt.avg_ms));
                            ui.label(format!("{:.2} ms", pt.avg_ms / pt.stars as f32));
                            ui.colored_label(
                                if fits {
                                    egui::Color32::from_rgb(163, 190, 140)
                                } else {
                                    egui::Color32::from_rgb(191, 97, 106)
                                },
                                if fits {
                                    t("within budget", "im Budget")
                                } else {
                                    t("over budget", "über Budget")
                                },
                            );
                            ui.end_row();
                        }
                    });
                }
            }
            ActiveTab::PulseLog => {
                ui.horizontal(|ui| {
                    ui.heading(t(
                        "📜 Live Guiding Command Log & PHD2-Compatible GuideLog",
                        "📜 Live-Guiding-Befehlslog & PHD2-kompatibles GuideLog",
                    ));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(t("💾 Export Pulses CSV", "💾 Pulse als CSV")).clicked() {
                            let mut csv = String::from("time,source,ra_cmd,dec_cmd,note\n");
                            for e in &self.pulse_log {
                                csv.push_str(&format!(
                                    "{},{},\"{}\",\"{}\",\"{}\"\n",
                                    e.ts,
                                    e.source,
                                    format_pulse_dir(e.ra_dir, e.ra_ms),
                                    format_pulse_dir(e.dec_dir, e.dec_ms),
                                    e.note
                                ));
                            }
                            if let Ok(()) = std::fs::write("argus_pulse_log.csv", csv) {
                                self.status_line = t(
                                    "Pulse log exported: argus_pulse_log.csv",
                                    "Pulse-Log exportiert: argus_pulse_log.csv",
                                )
                                .into();
                            }
                        }
                        if ui.button(t("🗑 Clear", "🗑 Leeren")).clicked() {
                            self.pulse_log.clear();
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.checkbox(
                        &mut self.phd2_logger.enabled,
                        t(
                            "📄 Auto-record PHD2 Log Viewer compatible GuideLog (logs/PHD2_GuideLog_*.txt)",
                            "📄 PHD2-Log-Viewer-kompatibles GuideLog automatisch mitschreiben (logs/PHD2_GuideLog_*.txt)",
                        ),
                    );
                    if let Some(p) = self.phd2_logger.current_path() {
                        ui.colored_label(
                            egui::Color32::from_rgb(163, 190, 140),
                            format!("{}: {}", t("Active", "Aktiv"), p.display()),
                        );
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                    egui::Grid::new("pulse_log_grid")
                        .striped(true)
                        .spacing([16.0, 4.0])
                        .show(ui, |ui| {
                            ui.strong(t("Time", "Zeit"));
                            ui.strong(t("Mode", "Modus"));
                            ui.strong(t("RA Command", "RA-Befehl"));
                            ui.strong(t("DEC Command", "DEC-Befehl"));
                            ui.strong("Details");
                            ui.end_row();
                            for e in self.pulse_log.iter().rev() {
                                ui.monospace(&e.ts);
                                let sc = match e.source {
                                    "BLIND" => egui::Color32::from_rgb(235, 203, 139),
                                    "WIZ" => egui::Color32::from_rgb(198, 120, 221),
                                    "SETTLE" => egui::Color32::from_rgb(163, 190, 140),
                                    _ => egui::Color32::from_rgb(136, 192, 208),
                                };
                                ui.colored_label(sc, e.source);
                                ui.monospace(format_pulse_dir(e.ra_dir, e.ra_ms));
                                ui.monospace(format_pulse_dir(e.dec_dir, e.dec_ms));
                                ui.small(&e.note);
                                ui.end_row();
                            }
                        });
                });
            }
        });

        // Bestätigungs-Modal: "🧢 Kappe auf der Optik?" vor Start der Dark-Library-Aufnahme
        if self.dark_cap_confirm_open {
            egui::Window::new(t("🧢 Dust Cap on Scope?", "🧢 Kappe auf der Optik?"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(&ctx, |ui| {
                    ui.label(t(
                        "Please put the dust cap onto your guide scope now\n(or click '🧢 Cap On' in the 3D simulator).",
                        "Bitte setze jetzt die Staubschutzkappe auf dein Leitfernrohr\n(oder drücke im 3D-Simulator auf '🧢 Kappe drauf').",
                    ));
                    ui.add_space(6.0);
                    let sched = if self.dark_multi_mode {
                        build_exposure_schedule(
                            self.dark_min_exp_s,
                            self.dark_max_exp_s,
                            self.dark_exp_steps,
                        )
                    } else {
                        vec![self.exposure_s]
                    };
                    let sched_txt: Vec<String> = sched.iter().map(|e| format!("{e:.2}s")).collect();
                    ui.small(if is_de() {
                        format!(
                            "Methode: {} | Stufen: {} | {} Bilder/Stufe",
                            self.dark_cal.method.label(),
                            sched_txt.join(", "),
                            self.dark_target_frames
                        )
                    } else {
                        format!(
                            "Method: {} | Tiers: {} | {} frames/tier",
                            self.dark_cal.method.label(),
                            sched_txt.join(", "),
                            self.dark_target_frames
                        )
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(t(
                                "✔ Yes, Cap is On — Start Capture",
                                "✔ Ja, Kappe ist drauf — Aufnahme starten",
                            ))
                            .clicked()
                        {
                            self.dark_cap_confirm_open = false;
                            self.orchestrator.stop();
                            self.phd2_logger.end_session();
                            self.dark_prev_exposure_s = self.exposure_s;
                            let first_exp = self.dark_cal.start_library_scan(
                                sched,
                                self.dark_target_frames,
                                self.dark_cal.method,
                            );
                            self.exposure_s = first_exp;
                            let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                                active: true,
                                exposure_s: first_exp,
                            });
                            self.status_line = if is_de() {
                                format!("🌑 Dunkelbild-Bibliothek gestartet ({first_exp:.2}s) — Kappe drauf lassen...")
                            } else {
                                format!("🌑 Dark Library started ({first_exp:.2}s) — keep dust cap on...")
                            };
                        }
                        if ui.button(t("Cancel", "Abbrechen")).clicked() {
                            self.dark_cap_confirm_open = false;
                        }
                    });
                });
        }

        // Hinweis-Modal nach Abschluss der Dark-Library: Kappe wieder abnehmen!
        if self.dark_cap_remove_notice {
            egui::Window::new(t("✅ Dark Library Complete!", "✅ Dunkelbild-Bibliothek fertig!"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(&ctx, |ui| {
                    ui.label(t(
                        "All dark exposure tiers have been saved and the hot-pixel / RTS map was updated.\nPlease remove the dust cap from your guide scope now!",
                        "Alle Dunkelbild-Stufen wurden gespeichert und die Hotpixel-/RTS-Karte aktualisiert.\nBitte nimm jetzt die Staubschutzkappe wieder von der Optik ab!",
                    ));
                    ui.add_space(8.0);
                    if ui
                        .button(t("👍 Cap Removed — Continue", "👍 Kappe abgenommen — weiter"))
                        .clicked()
                    {
                        self.dark_cap_remove_notice = false;
                    }
                });
        }

        // Argus Cloud Hub Modal (KI-Modell-Downloader & Opt-In Trainingsdaten-Upload)
        self.show_cloud_hub_window(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.phd2_logger.end_session();
        self.save_config();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comet_linear_velocity_regression_recovers_exact_vector() {
        // Komet bewegt sich exakt mit (+0.25 px/s, -0.10 px/s) gegen das starre Sternen-Mesh
        let samples: Vec<(f64, f64, f64)> = (0..20)
            .map(|i| {
                let t = i as f64;
                (t, 400.0 + 0.25 * t, 300.0 - 0.10 * t)
            })
            .collect();
        let (vx, vy, r2) = fit_linear_velocity_2d(&samples).unwrap();
        assert!((vx - 0.25).abs() < 1e-9);
        assert!((vy - (-0.10)).abs() < 1e-9);
        assert!(r2 > 0.9999);
    }

    #[test]
    fn fits_diagnostic_writer_outputs_valid_2880_aligned_fits() {
        let frame = CameraFrame {
            width: 32,
            height: 24,
            pixels: (0..(32 * 24)).map(|i| (i * 50) as u16).collect(),
            max_adu: 65535,
            exposure_s: 0.5,
            readout_ms: 4.0,
            frame_id: 42,
            captured_at: Instant::now(),
        };
        let path = std::env::temp_dir().join("argus_test_diag.fits");
        write_u16_fits(&path, &frame).expect("FITS schreiben");
        let bytes = std::fs::read(&path).expect("FITS lesen");
        let _ = std::fs::remove_file(&path);
        assert_eq!(bytes.len() % 2880, 0, "FITS muss auf 2880-Byte-Blöcke ausgerichtet sein");
        let hdr = String::from_utf8_lossy(&bytes[..2880]);
        assert!(hdr.contains("SIMPLE  =                    T"));
        assert!(hdr.contains("BITPIX  =                   16"));
        assert!(hdr.contains("NAXIS1  =                   32"));
        assert!(hdr.contains("NAXIS2  =                   24"));
        assert!(hdr.contains("BZERO   =                32768"));
    }

    #[test]
    fn auto_exposure_snaps_to_dark_library_tiers() {
        let darks = [0.2, 0.5, 1.0, 2.0];
        // Sehr hell -> 1 Stufe kürzer (1.0s -> 0.5s, exakt auf Dark-Library!)
        let down = select_auto_exposure_step(1.0, 0.2, 2.0, 18.0, 14, 42.0, &darks);
        assert_eq!(down, Some((0.5, true)));
        // Zu schwach -> 1 Stufe länger (0.5s -> 1.0s)
        let up = select_auto_exposure_step(0.5, 0.2, 2.0, 18.0, 3, 9.0, &darks);
        assert_eq!(up, Some((1.0, true)));
        // Im grünen Bereich -> keine Änderung (Hysterese!)
        let hold = select_auto_exposure_step(1.0, 0.2, 2.0, 18.0, 10, 22.0, &darks);
        assert_eq!(hold, None);
    }
}