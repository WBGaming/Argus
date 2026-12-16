//! Modell-Hilfen: V3-Optik-Spezialisierung (Finetune) und Neuladen des aktiven Modells.

use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use crate::vision::model_manager::ModelManager;
use crate::vision::v3_finetune::{V3OpticsSpec, find_cached_specialized};

/// Bevorzugte Stage-1-Modelle in absteigender Reihenfolge (Fallback, wenn das konfigurierte
/// Modell fehlt). V4.6 RealSky ersetzt V4.5 in allen Größen.
const PREFERRED_MODEL_IDS: &[&str] = &[
    "argus_v4_6_pro",
    "argus_v4_6_flash",
    "argus_v4_6_ultra",
    "argus_v4_6_flash_lite",
    "argus_v4_5_pro",
    "argus_v4_5_flash",
    "argus_v4_5_ultra",
    "argus_v4_5_flash_lite",
    "argus_v4_2_pro",
    "argus_v4_2_flash",
    "argus_v4_2_flash_lite",
    "argus_v4_1_seeing",
    "argus_v2",
];

/// Ältere Modellgenerationen, die bei vorhandenem Nachfolger gleicher Größe automatisch
/// angehoben werden (z. B. `argus_v4_5_pro` -> `argus_v4_6_pro`).
const UPGRADE_PREFIXES: &[(&str, &str)] = &[("argus_v4_5_", "argus_v4_6_")];

fn is_installed(mgr: &ModelManager, id: &str) -> bool {
    mgr.manifests().iter().any(|m| m.id == id)
}

/// Liefert den lokal vorhandenen Nachfolger gleicher Größe, falls `id` eine ältere Generation ist.
fn upgraded_model_id(mgr: &ModelManager, id: &str) -> Option<String> {
    UPGRADE_PREFIXES.iter().find_map(|(old, new)| {
        let size = id.strip_prefix(old)?;
        let candidate = format!("{new}{size}");
        is_installed(mgr, &candidate).then_some(candidate)
    })
}

/// Bestes lokal vorhandenes Stage-1-Modell (bevorzugte Liste, sonst das erste gefundene).
pub(in crate::ui) fn best_available_model_id(mgr: &ModelManager) -> Option<String> {
    PREFERRED_MODEL_IDS
        .iter()
        .find(|id| is_installed(mgr, id))
        .map(|s| (*s).to_string())
        .or_else(|| mgr.manifests().first().map(|m| m.id.clone()))
}

/// Hat das Modell `id` einen lokal installierten Nachfolger gleicher Größe?
pub(in crate::ui) fn has_newer_successor(mgr: &ModelManager, id: &str) -> bool {
    upgraded_model_id(mgr, id).is_some()
}

/// Modell, das geladen werden soll: Nachfolger der konfigurierten Generation (außer bei bewusst
/// angehefteter Auswahl), sonst die Konfiguration selbst, sonst das beste vorhandene Modell.
pub(in crate::ui) fn resolve_model_id(
    mgr: &ModelManager,
    configured: &str,
    pinned: bool,
) -> Option<String> {
    if !pinned {
        if let Some(up) = upgraded_model_id(mgr, configured) {
            return Some(up);
        }
    }
    if is_installed(mgr, configured) {
        return Some(configured.to_string());
    }
    best_available_model_id(mgr)
}

impl ArgusApp {
    pub(in crate::ui) fn current_v3_optics_spec(&self) -> V3OpticsSpec {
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

    pub(in crate::ui) fn trigger_v3_specialization(&mut self, arch: &str) {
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

    pub(in crate::ui) fn poll_v3_finetune(&mut self) {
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

    /// Lädt Stage-2 (Hive) und Stage-3 (Corrector) gemäß Auswahl in der Konfiguration
    /// (leer = jeweils die neueste installierte Generation).
    pub(in crate::ui) fn reload_stage23_models(&mut self) {
        let _ = self
            .orchestrator
            .hive
            .reload_variant(self.model_mgr.env(), &self.cfg.model.hive_variant);
        let _ = self
            .corrector
            .load_variant(self.model_mgr.env(), &self.cfg.model.corrector_variant);
    }

    pub(in crate::ui) fn reload_active_model(&mut self) {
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
}
