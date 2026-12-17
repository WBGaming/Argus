pub mod eye_icon;
pub mod graphs;
pub mod i18n;
pub mod settings;
pub mod viewport;
pub mod wizard;

mod events;
mod helpers;
mod ops;
mod panels;
mod star_tracking;
mod tabs;
mod windows;

use crate::calibration::darks::SensorDarkCalibrator;
use crate::cloud::dataset::{DATASET_DIR, DatasetRecorder, PendingSummary};
use crate::cloud::{CloudHubState, TrainingCollector, spawn_fetch_manifest};
use crate::config::AppConfig;
use crate::control::calib_health::CalibHealthMonitor;
use crate::control::focal_check::FocalCheck;
use crate::control::corrector::{NeuralCorrector, TemporalMode};
use crate::control::guidelog::Phd2GuideLogger;
use crate::control::kalman::GuideController;
use crate::control::ppec::{AdaptivePpec, MountProfile};
use crate::hardware::{
    CameraInfo, CameraProtocol, DiscoveryCmd, DiscoveryReport, HardwareDiscoveryWorker,
    MountProtocol,
};
use crate::hardware::alpaca::CameraWorker;
use crate::hardware::nina_bridge::NinaBridge;
use crate::hardware::rotator::{RotatorProtocol, RotatorState, RotatorWorker};
use crate::hardware::telescope::{MountCmd, MountState, MountWorker};
use crate::orchestrator::fusion::{GuideMeasurement, StarOrchestrator};
use crate::ui::eye_icon::ArgusEyeController;
use crate::ui::graphs::GuidingGraphPanel;
use crate::ui::i18n::{is_de, t};
use crate::ui::viewport::LiveViewport;
use crate::ui::windows::{TourAnchor, WelcomeTour};
use crate::ui::wizard::{CalibMatrix, CalibrationWizard};
use crate::updater::{UpdateState, spawn_check as spawn_update_check};
use crate::vision::detector::DetectedStar;
use crate::vision::model_manager::ModelManager;
use crate::vision::v3_finetune::V3FinetuneWorker;
use eframe::egui;
use star_tracking::{
    CometVectorTracker, LocalStarMetrics, SettlingState, SkyObjectTrack, StarCandidateScan,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(PartialEq, Eq)]
enum ActiveTab {
    LiveViewport,
    Hardware,
    AiEngine,
    Wizard,
    Benchmark,
    PulseLog,
    Help,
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
    /// Erkennt im Guiding eine nicht mehr passende Kalibrierung (Kamera gedreht, DEC vertauscht).
    calib_health: CalibHealthMonitor,
    /// Die Kalibrierung hat eine deutlich andere Brennweite gemessen als eingetragen.
    focal_warning: Option<FocalCheck>,
    auto_pier_flip: bool,

    // Hardware-Protokolle & Multi-Protokoll-Erkennung (Alpaca, ASCOM COM, INDI, ST-4)
    camera_protocol: CameraProtocol,
    mount_protocol: MountProtocol,
    rotator_protocol: RotatorProtocol,
    rotator_worker: RotatorWorker,
    rotator_state: RotatorState,
    gain_input: i32,
    /// Letztes Senden des Gains (Seitenleisten-Regler sendet beim Ziehen gedrosselt).
    gain_sent_at: Option<Instant>,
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
    /// (Breite, Höhe, Gain, Belichtung ms), für die zuletzt das passende Dark gewählt wurde.
    dark_checked_key: Option<(usize, usize, Option<i32>, u32)>,
    /// Hinweis, wenn kein passendes Dark wirkt (falsches Binning/Gain) oder eines außerhalb der Toleranz.
    dark_missing_warning: Option<String>,
    /// Pfad des Library-Eintrags, aus dem das aktive Dark stammt (Markierung in der Liste).
    dark_active_path: Option<std::path::PathBuf>,
    /// Entscheidungen des Nutzers pro (Breite, Höhe, Gain) für diese Sitzung.
    dark_decisions: std::collections::HashMap<(usize, usize, Option<i32>), ops::DarkDecision>,
    /// Offene Nachfrage "Darks aufnehmen oder vorhandene verwenden?".
    dark_prompt: Option<ops::DarkPrompt>,
    /// Gain vor der Dark-Aufnahme (wird danach wiederhergestellt).
    dark_prev_gain: Option<i32>,
    /// Kappen-Prüfung zu Beginn der Dark-Aufnahme: bestanden (oder vom Nutzer übergangen)?
    dark_cap_verified: bool,
    /// Bisher geprüfte Bilder: (unauffällig, mit Sternen oder zu hell).
    dark_cap_counts: (u32, u32),
    /// Gesetzt, wenn die Prüfung anschlägt: Aufnahme pausiert, Warnfenster offen.
    dark_cap_warning: Option<crate::calibration::darks::CapCheck>,
    /// Eingabefeld der Gain-Liste im Dark-Menü.
    dark_gains_text: String,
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
    /// Argus-Updater (Prüfen / signiertes Update installieren)
    app_update: Arc<Mutex<UpdateState>>,
    show_cloud_window: bool,
    training_collector: TrainingCollector,
    /// Willkommens-Tour beim ersten Start (über den Hilfe-Tab jederzeit neu startbar)
    welcome: WelcomeTour,
    /// Suchfeld im Hilfe-Tab
    help_query: String,
    /// Datensammel-Modus: aktive Aufnahme (None = aus), Speicherbelegung & ausstehende Daten
    dataset_recorder: Option<DatasetRecorder>,
    training_disk_base: u64,
    training_cap_reached: bool,
    training_pending: PendingSummary,
    show_training_prompt: bool,
    training_pending_at: Instant,
    training_delete_armed: bool,
    /// Optik während der Aufnahme geändert: neuer Setup-Schlüssel + Zeitpunkt (Entprellung vor neuer Sitzung)
    training_setup_pending: Option<(String, Instant)>,
    /// Letzte Guiding-Messung (für die Frame-Annotation im Datensammel-Modus)
    last_guide_meas: Option<GuideMeasurement>,
    /// Bereits ins Session-Log geschriebene Zahl verworfener Kamera-Bilder
    cam_frames_dropped_logged: u64,
}

impl ArgusApp {
    pub fn new(mut cfg: AppConfig) -> Self {
        let mut status_line = t("Initializing...", "Initialisiere...").to_string();
        let mut last_error = None;

        let mut model_mgr =
            ModelManager::new("models").expect("Konnte ONNX-Runtime nicht initialisieren");
        model_mgr.set_parallelism(cfg.model.worker_instances, cfg.model.stars_per_instance);

        // Konfiguriertes Modell laden; ältere Generation (V4.5) wird auf den lokal vorhandenen
        // Nachfolger gleicher Größe (V4.6) angehoben, fehlende Modelle fallen auf das beste vorhandene zurück.
        if let Some(id) =
            ops::resolve_model_id(&model_mgr, &cfg.model.active_id, cfg.model.pinned)
        {
            cfg.model.active_id = id;
        }
        let mut load_res = model_mgr.load_by_id(&cfg.model.active_id);
        if load_res.is_err() {
            if let Some(fb) = ops::best_available_model_id(&model_mgr) {
                if fb != cfg.model.active_id {
                    cfg.model.active_id = fb;
                    load_res = model_mgr.load_by_id(&cfg.model.active_id);
                }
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
        let _ = orchestrator
            .hive
            .reload_variant(model_mgr.env(), &cfg.model.hive_variant);

        let mut corrector = NeuralCorrector::new();
        let _ = corrector.load_variant(model_mgr.env(), &cfg.model.corrector_variant);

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
        let dark_gains_text = cfg
            .hardware
            .dark_gains
            .iter()
            .map(|g| g.to_string())
            .collect::<Vec<_>>()
            .join(", ");

        // Netzwerkzugriff nur nach ausdrücklichem Opt-In: ohne Haken fragt Argus das CDN erst
        // nach einem Klick im Cloud-Fenster (Standard: manuell).
        let cloud_hub = Arc::new(Mutex::new(CloudHubState::default()));
        let no_models_locally = !model_mgr.is_loaded();
        if cfg.cloud.auto_check_updates {
            spawn_fetch_manifest(cfg.cloud.model_cdn_url.clone(), cloud_hub.clone());
        }
        // Argus-Update: ebenfalls nur per Opt-In beim Start prüfen, installiert wird nie automatisch
        let app_update = Arc::new(Mutex::new(UpdateState::default()));
        if cfg.cloud.auto_check_app_update {
            spawn_update_check(app_update.clone(), cfg.cloud.revoked_update_keys.clone());
        }
        // Bei der Erstinstallation übernimmt die Willkommens-Tour den Hinweis auf den Cloud-Button
        let show_cloud_window = no_models_locally && cfg.welcome_done;
        let show_welcome = !cfg.welcome_done;
        let welcome = WelcomeTour::new(show_welcome);
        // Liegen noch Trainingsdaten aus früheren Nächten auf der Platte? Dann beim Start nachfragen.
        let training_pending =
            crate::cloud::dataset::scan_pending(std::path::Path::new(DATASET_DIR), None);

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
            calib_health: CalibHealthMonitor::new(),
            focal_warning: None,
            auto_pier_flip: true,
            camera_protocol,
            mount_protocol,
            rotator_protocol,
            rotator_worker: RotatorWorker::spawn(),
            rotator_state: RotatorState::default(),
            gain_input,
            gain_sent_at: None,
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
            dark_checked_key: None,
            dark_missing_warning: None,
            dark_active_path: None,
            dark_decisions: std::collections::HashMap::new(),
            dark_prompt: None,
            dark_prev_gain: None,
            dark_cap_verified: false,
            dark_cap_counts: (0, 0),
            dark_cap_warning: None,
            dark_gains_text,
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
            app_update,
            show_cloud_window,
            training_collector: TrainingCollector::default(),
            welcome,
            help_query: String::new(),
            dataset_recorder: None,
            training_disk_base: 0,
            training_cap_reached: false,
            show_training_prompt: training_pending.frames > 0 && !show_welcome,
            training_pending,
            training_pending_at: Instant::now(),
            training_delete_armed: false,
            training_setup_pending: None,
            last_guide_meas: None,
            cam_frames_dropped_logged: 0,
        }
    }

    /// Läuft gerade ein Manifest-Abruf, Modell-Download oder Trainingsdaten-Upload?
    fn cloud_busy(&self) -> bool {
        let cloud = self
            .cloud_hub
            .lock()
            .map(|st| st.is_fetching_manifest || st.is_downloading || st.is_uploading_training)
            .unwrap_or(false);
        let update = self
            .app_update
            .lock()
            .map(|st| st.checking || st.installing)
            .unwrap_or(false);
        cloud || update
    }

}

impl eframe::App for ArgusApp {
    /// Hardware-, Guiding- und Hintergrund-Logik. eframe ruft das vor jedem `ui()` auf und
    /// zusätzlich, wenn das Fenster minimiert ist (dann läuft `ui()` gar nicht). Deshalb steht
    /// hier alles, was ohne sichtbares Fenster weiterlaufen muss: Bilder abholen, guiden,
    /// N.I.N.A.-Befehle beantworten, Datensammlung.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.poll_discovery_events();
        self.poll_mount_events();
        self.poll_rotator_events();
        self.poll_nina_commands(ctx);
        self.poll_camera_events(ctx);
        self.poll_v3_finetune();
        self.check_hardware_watchdogs();
        self.poll_cloud_hub();
        self.poll_app_update();

        // Argus-Auge inkl. Taskleisten-Icon: auch minimiert die einzige Statusanzeige
        if let Some(ref ct) = self.comet_tracker {
            self.eye
                .set_comet_velocity(ct.vx_px_s as f32, ct.vy_px_s as f32);
        }
        let eye_mode = self.current_eye_mode();
        // Während der Willkommens-Tour blickt das Auge auf das gerade erklärte Element
        self.eye.set_gaze_override(self.welcome.eye_gaze());
        self.eye.update(ctx, frame, eye_mode);

        // Weiter takten, solange Hardware oder Hintergrundarbeit aktiv ist. Bei minimiertem
        // Fenster drosselt eframe auf etwa 10 Aufrufe pro Sekunde, das reicht fürs Guiding.
        if self.cam_info.is_some()
            || self.mount_state.connected
            || self.nina_bridge.client_count() > 0
            || self.v3_finetune.is_running()
            || self.discovery_scanning
            || self.cloud_busy()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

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

        let cloud_busy = self.cloud_busy();

        egui::Panel::top("top_bar").show(ui, |ui| {
            self.show_top_bar(ui, &ctx, cloud_busy);
        });

        let graph_panel = egui::Panel::bottom("guiding_graph")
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
        self.welcome
            .set_anchor(TourAnchor::Graph, graph_panel.response.rect);

        egui::Panel::left("sidebar")
            .default_size(275.0)
            .show(ui, |ui| {
                self.show_sidebar(ui);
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
                    self.show_star_inspector(ui);
                });
        }

        egui::CentralPanel::default().show(ui, |ui| match self.active_tab {
            ActiveTab::LiveViewport => self.show_live_view_tab(ui),
            ActiveTab::Hardware => self.show_hardware_tab(ui),
            ActiveTab::AiEngine => self.show_ai_engine_tab(ui),
            ActiveTab::Wizard => {
                self.wizard
                    .show(ui, self.looping, self.mount_state.connected);
            }
            ActiveTab::Benchmark => self.show_benchmark_tab(ui),
            ActiveTab::PulseLog => self.show_pulse_log_tab(ui),
            ActiveTab::Help => self.show_help_tab(ui),
        });

        self.show_dark_dialogs(&ctx);

        // Argus Cloud Hub Modal (KI-Modell-Downloader & Opt-In Trainingsdaten-Upload)
        self.show_cloud_hub_window(&ctx);

        // Datensammel-Modus: Rückfrage Hochladen / Später / Löschen
        self.show_training_prompt_window(&ctx);

        // Willkommens-Tour als oberste Ebene (abgedunkelter Hintergrund + Erklär-Karte)
        self.show_welcome_tour(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Aufnahme sauber abschließen; die Daten bleiben für die Nachfrage beim nächsten Start liegen
        if let Some(rec) = self.dataset_recorder.take() {
            rec.finish();
        }
        self.phd2_logger.end_session();
        self.save_config();
    }
}