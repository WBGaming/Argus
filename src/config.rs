use crate::control::backlash::BacklashMode;
use crate::control::corrector::TemporalMode;
use crate::control::dec_gate::DecAlgorithm;
use crate::control::kalman::{DecGuideMode, GuideParams};
use crate::control::ppec::PostSlewPeMode;
use crate::ui::i18n::UiLanguage;
use crate::ui::theme::UiTheme;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub language: UiLanguage,
    #[serde(default)]
    pub theme: UiTheme,
    pub model: ModelConfig,
    pub optics: OpticsConfig,
    pub hardware: HardwareConfig,
    #[serde(default)]
    pub guiding: GuidingConfig,
    #[serde(default)]
    pub cloud: CloudConfig,
    /// Willkommens-Tour abgeschlossen. Fehlt der Schlüssel (Konfiguration einer älteren Version),
    /// startet die Tour einmal, genau wie bei einer frischen Installation.
    #[serde(default)]
    pub welcome_done: bool,
    /// Kennung des aktiven Ausrüstungsprofils (Ordner unter `profiles/`). Leer = Konfiguration
    /// einer älteren Version; beim Start wird daraus das Profil "Default".
    #[serde(default)]
    pub active_profile: String,
}

fn default_cdn_url() -> String {
    crate::cloud::DEFAULT_MODEL_CDN_URL.to_string()
}

fn default_upload_url() -> String {
    crate::cloud::DEFAULT_TRAINING_UPLOAD_URL.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudConfig {
    /// Basis-URL des Argus Modell-CDN (Cloudflare + Backblaze B2)
    #[serde(default = "default_cdn_url")]
    pub model_cdn_url: String,
    /// Endpoint für anonymisierte Opt-In Trainingsdaten-ZIPs
    #[serde(default = "default_upload_url")]
    pub training_upload_url: String,
    /// Freiwillige Teilnahme an anonymisierten Stern-Trainingsdaten (Standard: AUS)
    #[serde(default)]
    pub training_opt_in: bool,
    /// Beim Start automatisch beim CDN nach neuen Modellen fragen (Opt-In, Standard: AUS).
    /// Ohne Haken baut Argus nur nach einem Klick eine Verbindung auf. Der frühere Schlüssel
    /// `auto_check_models` (Standard an, ohne UI) wird bewusst ignoriert.
    #[serde(default)]
    pub auto_check_updates: bool,
    /// Beim Start nach einer neuen Argus-Version suchen (Opt-In, Standard: AUS). Installiert
    /// wird nie automatisch, nur nach Klick.
    #[serde(default)]
    pub auto_check_app_update: bool,
    /// Vom Offline-Recovery-Schlüssel gesperrte Update-Schlüssel (öffentliche Schlüssel, hex)
    #[serde(default)]
    pub revoked_update_keys: Vec<String>,
    /// Datensammel-Modus: maximale Sterne pro Frame (je 2 KiB Patch)
    #[serde(default = "default_training_max_stars")]
    pub training_max_stars: usize,
    /// Datensammel-Modus: Obergrenze für lokal gespeicherte Daten (GB), danach pausiert die Aufnahme
    #[serde(default = "default_training_disk_cap_gb")]
    pub training_disk_cap_gb: f64,
}

fn default_training_max_stars() -> usize {
    24
}

fn default_training_disk_cap_gb() -> f64 {
    20.0
}

impl Default for CloudConfig {
    fn default() -> Self {
        Self {
            model_cdn_url: default_cdn_url(),
            training_upload_url: default_upload_url(),
            training_opt_in: false,
            auto_check_updates: false,
            auto_check_app_update: false,
            revoked_update_keys: Vec::new(),
            training_max_stars: default_training_max_stars(),
            training_disk_cap_gb: default_training_disk_cap_gb(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_backlash_comp() -> f64 {
    0.70
}

fn default_auto_exp_min() -> f64 {
    0.2
}

fn default_auto_exp_max() -> f64 {
    2.0
}

fn default_auto_exp_snr() -> f32 {
    18.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuidingConfig {
    #[serde(default)]
    pub dec_backlash_ms: f64,
    #[serde(default = "default_backlash_comp")]
    pub dec_backlash_comp_factor: f64,
    #[serde(default)]
    pub dec_guide_mode: DecGuideMode,
    #[serde(default = "default_true")]
    pub cloud_coasting_enabled: bool,
    #[serde(default = "default_true")]
    pub show_psf_preview: bool,
    /// Proaktive Polfehler-DEC-Drift-Vorsteuerung aktiv
    #[serde(default = "default_true")]
    pub pa_drift_ff_enabled: bool,
    /// Bekannte/gemessene Polfehler-DEC-Drift ("/min)
    #[serde(default)]
    pub pa_dec_drift_arcsec_min: f64,
    /// Differential-Flexure / Lock-Shift-Kompensation aktiv
    #[serde(default)]
    pub flexure_enabled: bool,
    /// Kontinuierliche Lock-Shift-Rate in RA ("/min) gegen Differential Flexure (oder Kometen-Drift)
    #[serde(default)]
    pub flexure_ra_arcsec_min: f64,
    /// Kontinuierliche Lock-Shift-Rate in DEC ("/min) gegen Differential Flexure (oder Kometen-Drift)
    #[serde(default)]
    pub flexure_dec_arcsec_min: f64,
    /// Entwickler-Debug-Ansicht (KI-X-Ray: Stern-Mesh, Vektoren, σ-Ellipsen & Hive-Gewichte im Viewport)
    #[serde(default)]
    pub debug_ai_overlay: bool,
    /// Boresight-Offset (") zwischen Guidecam-Mitte und Hauptteleskop-Mitte (für 1-Klick-Kometen-Zentrierung)
    #[serde(default)]
    pub boresight_ra_as: f64,
    #[serde(default)]
    pub boresight_dec_as: f64,
    /// Fast-Track Auto-Exposure (mit automatischem Dark-Library-Snap)
    #[serde(default)]
    pub auto_exposure_enabled: bool,
    #[serde(default = "default_auto_exp_min")]
    pub auto_exposure_min_s: f64,
    #[serde(default = "default_auto_exp_max")]
    pub auto_exposure_max_s: f64,
    #[serde(default = "default_auto_exp_snr")]
    pub auto_exposure_target_snr: f32,
    /// Diagnose-FITS + Telemetrie nur bei echtem Star-Lost Error-State speichern (1× pro Vorfall)
    #[serde(default = "default_true")]
    pub diag_dump_on_star_lost_error: bool,
    /// Reglerparameter (fehlen sie in einer älteren config.toml, gelten die Standardwerte)
    #[serde(default = "default_min_move")]
    pub min_move_arcsec: f64,
    #[serde(default = "default_aggression_ra")]
    pub aggression_ra: f64,
    #[serde(default = "default_aggression_dec")]
    pub aggression_dec: f64,
    #[serde(default = "default_drift_feedforward")]
    pub drift_feedforward: f64,
    #[serde(default = "default_max_ra_ms")]
    pub max_ra_ms: u32,
    #[serde(default = "default_max_dec_ms")]
    pub max_dec_ms: u32,
    #[serde(default = "default_true")]
    pub use_kalman: bool,
    #[serde(default)]
    pub temporal_mode: TemporalMode,
    #[serde(default)]
    pub dec_algorithm: DecAlgorithm,
    #[serde(default)]
    pub backlash_mode: BacklashMode,
    #[serde(default)]
    pub innovation_gate: bool,
    /// Letzte Kalibrierung beim Start wiederherstellen (wenn die Ausrüstung passt)
    #[serde(default)]
    pub restore_calibration: bool,
    /// Zielstrecke (px) für den Pulslängen-Rechner der Kalibrierung
    #[serde(default = "default_cal_target_px")]
    pub cal_target_px: f64,
    /// Vor dem Kalibrieren zur Kalibrier-Position schwenken (nur wenn die aktuelle nicht gut ist)
    #[serde(default = "default_true")]
    pub cal_slew: bool,
    /// Vor dem Schwenk nachfragen
    #[serde(default = "default_true")]
    pub cal_slew_confirm: bool,
    /// Nach der Kalibrierung zur Ausgangsposition zurückfahren
    #[serde(default = "default_true")]
    pub cal_return_after: bool,
    /// Kalibrier-Position: Deklination (°)
    #[serde(default)]
    pub cal_target_dec_deg: f64,
    /// Kalibrier-Position: Stundenwinkel (h, negativ = östlich des Meridians)
    #[serde(default = "default_cal_target_ha_h")]
    pub cal_target_ha_h: f64,
    /// Seite des Meridians automatisch wählen (die, auf die das Teleskop gerade zeigt, kein
    /// Meridian-Flip); `cal_target_ha_h` gibt dann nur den Abstand zum Meridian an.
    #[serde(default = "default_true")]
    pub cal_target_side_auto: bool,
}

fn default_cal_target_px() -> f64 {
    12.0
}

fn default_cal_target_ha_h() -> f64 {
    crate::control::cal_position::DEFAULT_TARGET_HA_H
}

fn default_min_move() -> f64 {
    GuideParams::default().min_move_arcsec
}

fn default_aggression_ra() -> f64 {
    GuideParams::default().aggression_ra
}

fn default_aggression_dec() -> f64 {
    GuideParams::default().aggression_dec
}

fn default_drift_feedforward() -> f64 {
    GuideParams::default().drift_feedforward
}

fn default_max_ra_ms() -> u32 {
    GuideParams::default().max_ra_ms
}

fn default_max_dec_ms() -> u32 {
    GuideParams::default().max_dec_ms
}

impl Default for GuidingConfig {
    fn default() -> Self {
        Self {
            dec_backlash_ms: 0.0,
            dec_backlash_comp_factor: default_backlash_comp(),
            dec_guide_mode: DecGuideMode::Both,
            cloud_coasting_enabled: true,
            show_psf_preview: true,
            pa_drift_ff_enabled: true,
            pa_dec_drift_arcsec_min: 0.0,
            flexure_enabled: false,
            flexure_ra_arcsec_min: 0.0,
            flexure_dec_arcsec_min: 0.0,
            debug_ai_overlay: false,
            boresight_ra_as: 0.0,
            boresight_dec_as: 0.0,
            auto_exposure_enabled: false,
            auto_exposure_min_s: default_auto_exp_min(),
            auto_exposure_max_s: default_auto_exp_max(),
            auto_exposure_target_snr: default_auto_exp_snr(),
            diag_dump_on_star_lost_error: true,
            min_move_arcsec: default_min_move(),
            aggression_ra: default_aggression_ra(),
            aggression_dec: default_aggression_dec(),
            drift_feedforward: default_drift_feedforward(),
            max_ra_ms: default_max_ra_ms(),
            max_dec_ms: default_max_dec_ms(),
            use_kalman: true,
            temporal_mode: TemporalMode::default(),
            dec_algorithm: DecAlgorithm::default(),
            backlash_mode: BacklashMode::default(),
            innovation_gate: false,
            restore_calibration: false,
            cal_target_px: default_cal_target_px(),
            cal_slew: true,
            cal_slew_confirm: true,
            cal_return_after: true,
            cal_target_dec_deg: 0.0,
            cal_target_ha_h: default_cal_target_ha_h(),
            cal_target_side_auto: true,
        }
    }
}

fn default_worker_instances() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(1, 4))
        .unwrap_or(2)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub active_id: String,
    pub frame_budget_ms: f32,
    pub max_stars: usize,
    /// Anzahl paralleler ONNX-Instanzen (= dedizierte CPU-Kerne, 1 = klassischer Einzel-Batch)
    #[serde(default = "default_worker_instances")]
    pub worker_instances: usize,
    /// Ziel-Sterne pro ONNX-Instanz (0 = automatisch gleichmäßig auf alle Instanzen aufteilen)
    #[serde(default)]
    pub stars_per_instance: usize,
    /// Sparmodus: Stufe 1 ohne ONNX-Speicherpool (deutlich weniger RAM, langsamere Inferenz)
    #[serde(default)]
    pub low_memory: bool,
    /// Vom Nutzer bewusst gewählte ältere Generation (z. B. V4.5 trotz installiertem V4.6):
    /// dann kein automatisches Anheben auf den Nachfolger beim Start.
    #[serde(default)]
    pub pinned: bool,
    /// Gewählte Stage-2-Generation (z. B. "argus_hive_v2"); leer = automatisch die neueste.
    #[serde(default)]
    pub hive_variant: String,
    /// Gewählte Stage-3-Generation (z. B. "corrector_v2"); leer = automatisch die neueste.
    #[serde(default)]
    pub corrector_variant: String,
}

fn default_telescope_type() -> String {
    "refractor".into()
}

fn default_filter_type() -> String {
    "ir685".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpticsConfig {
    pub focal_length_mm: f64,
    pub pixel_size_um: f64,
    #[serde(default = "default_telescope_type")]
    pub telescope_type: String,
    #[serde(default = "default_filter_type")]
    pub filter_type: String,
    /// Öffnung der Optik vor der Guide-Kamera in mm (0 = unbekannt; beim OAG die Hauptoptik)
    #[serde(default)]
    pub aperture_mm: f64,
    /// Bauart der Optik vor der Guide-Kamera: refractor | newton | sct | rc | mak | other ("" = unbekannt)
    #[serde(default)]
    pub optical_design: String,
}

impl OpticsConfig {
    /// Lichtweg zur Guide-Kamera: über einen OAG statt über ein eigenes Leitrohr.
    pub fn uses_oag(&self) -> bool {
        self.telescope_type == "oag"
    }

    /// Hält den internen `telescope_type` (refractor | newton | oag, für V3-Spezialisierung und
    /// Trainingsdaten) passend zur Bauart. Beim OAG bleibt "oag"; bei unbekannter oder anderer
    /// Bauart bleibt der bisherige Wert stehen.
    pub fn sync_telescope_type(&mut self) {
        if self.uses_oag() {
            return;
        }
        match self.optical_design.as_str() {
            "newton" | "sct" | "rc" | "mak" => self.telescope_type = "newton".into(),
            d if d.starts_with("refractor") => self.telescope_type = "refractor".into(),
            _ => {}
        }
    }
}

fn default_dark_gain_tolerance() -> i32 {
    50
}

fn default_mount_driver() -> String {
    "alpaca".into()
}

fn default_mount_alpaca_url() -> String {
    "http://127.0.0.1:11111".into()
}

fn default_mount_device_number() -> u32 {
    1
}

fn default_camera_binning() -> u16 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareConfig {
    /// "alpaca" | "ascom_com" | "indi" | "zwo_native"
    pub camera_driver: String,
    pub alpaca_url: String,
    pub camera_device_number: u32,
    #[serde(default)]
    pub zwo_camera_index: u32,
    /// "alpaca" | "ascom_com" | "indi" | "on_camera_st4"
    #[serde(default = "default_mount_driver")]
    pub mount_driver: String,
    #[serde(default = "default_mount_alpaca_url")]
    pub mount_alpaca_url: String,
    #[serde(default = "default_mount_device_number")]
    pub mount_device_number: u32,
    #[serde(default)]
    pub ascom_camera_prog_id: String,
    #[serde(default)]
    pub ascom_mount_prog_id: String,
    pub indi_host: String,
    pub indi_port: u16,
    #[serde(default)]
    pub indi_camera_device: String,
    #[serde(default)]
    pub indi_mount_device: String,
    #[serde(default = "default_camera_binning")]
    pub camera_binning: u16,
    #[serde(default)]
    pub camera_gain: Option<i32>,
    #[serde(default = "default_true")]
    pub auto_sync_hardware_optics: bool,
    /// Kamera / Montierung antworten nicht mehr: bis zu 3 automatische Neuverbindungen,
    /// danach Fehlerzustand.
    #[serde(default = "default_true")]
    pub auto_reconnect: bool,
    /// Gains, für die die Dark-Library aufgenommen wird (leer = aktueller Kamera-Gain).
    #[serde(default)]
    pub dark_gains: Vec<i32>,
    /// Darks gelten bis zu dieser Gain-Abweichung als passend.
    #[serde(default = "default_dark_gain_tolerance")]
    pub dark_gain_tolerance: i32,
    #[serde(default)]
    pub post_slew_pe_mode: PostSlewPeMode,
    /// OAG-Modus: Guide-Kamera sitzt hinter dem Rotator und dreht mit (Kalibrierungsmatrix rotiert live mit)
    #[serde(default)]
    pub oag_rotator_mode: bool,
    /// Rotator-Drehrichtung umkehren (bei OAG-Umlenkprisma / Spiegelparität)
    #[serde(default)]
    pub rotator_reverse: bool,
    /// "none" | "alpaca" | "ascom_com" | "manual"
    #[serde(default)]
    pub rotator_driver: String,
    #[serde(default = "default_mount_alpaca_url")]
    pub rotator_alpaca_url: String,
    #[serde(default)]
    pub rotator_device_number: u32,
    #[serde(default)]
    pub ascom_rotator_prog_id: String,
    #[serde(default)]
    pub manual_rotator_deg: f64,
    /// Beim Verbinden das Profil dieser Montierung (PE-Kurve, DEC-Spiel) automatisch laden und
    /// am Sitzungsende aktualisieren (mounts/auto_*.json, Standard: aus)
    #[serde(default)]
    pub auto_mount_profile: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            language: UiLanguage::EN,
            theme: UiTheme::Dark,
            model: ModelConfig {
                active_id: "argus_v4_6_pro".into(),
                frame_budget_ms: 15.0,
                max_stars: 20,
                worker_instances: default_worker_instances(),
                stars_per_instance: 0,
                low_memory: false,
                pinned: false,
                hive_variant: String::new(),
                corrector_variant: String::new(),
            },
            optics: OpticsConfig {
                focal_length_mm: 260.0,
                pixel_size_um: 2.9,
                telescope_type: default_telescope_type(),
                filter_type: default_filter_type(),
                aperture_mm: 0.0,
                optical_design: String::new(),
            },
            hardware: HardwareConfig {
                camera_driver: "alpaca".into(),
                alpaca_url: "http://127.0.0.1:11111".into(),
                camera_device_number: 0,
                zwo_camera_index: 0,
                mount_driver: default_mount_driver(),
                mount_alpaca_url: default_mount_alpaca_url(),
                mount_device_number: default_mount_device_number(),
                ascom_camera_prog_id: String::new(),
                ascom_mount_prog_id: String::new(),
                indi_host: "127.0.0.1".into(),
                indi_port: 7624,
                indi_camera_device: String::new(),
                indi_mount_device: String::new(),
                camera_binning: default_camera_binning(),
                camera_gain: None,
                auto_sync_hardware_optics: true,
                auto_reconnect: true,
                dark_gains: Vec::new(),
                dark_gain_tolerance: default_dark_gain_tolerance(),
                post_slew_pe_mode: PostSlewPeMode::RelockSidereal,
                oag_rotator_mode: false,
                rotator_reverse: false,
                rotator_driver: "none".into(),
                rotator_alpaca_url: default_mount_alpaca_url(),
                rotator_device_number: 0,
                ascom_rotator_prog_id: String::new(),
                manual_rotator_deg: 0.0,
                auto_mount_profile: false,
            },
            guiding: GuidingConfig::default(),
            cloud: CloudConfig::default(),
            welcome_done: false,
            active_profile: String::new(),
        }
    }
}

impl AppConfig {
    pub fn load_or_default(path: impl AsRef<Path>) -> Result<Self> {
        let p = path.as_ref();
        if p.exists() {
            let content = fs::read_to_string(p)?;
            let mut cfg: Self = toml::from_str(&content)?;
            // Ältere Konfigurationen: Typ und Bauart konnten sich widersprechen (z. B. Refraktor + SCT)
            cfg.optics.sync_telescope_type();
            Ok(cfg)
        } else {
            Ok(Self::default())
        }
    }

    /// Schreibt die Konfiguration über eine temporäre Datei, damit ein Absturz mitten im
    /// Schreiben keine halbe config.toml hinterlässt. Gibt den geschriebenen Text zurück.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<String> {
        let path = path.as_ref();
        let toml_str = toml::to_string_pretty(self)?;
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, &toml_str)?;
        if fs::rename(&tmp, path).is_err() {
            // z. B. kurz von einem Virenscanner gesperrt: direkt schreiben
            let _ = fs::remove_file(&tmp);
            fs::write(path, &toml_str)?;
        }
        Ok(toml_str)
    }
}
