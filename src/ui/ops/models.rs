//! Modell-Hilfen: V3-Optik-Spezialisierung (Finetune) und Neuladen des aktiven Modells.

use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use crate::vision::v3_finetune::{V3OpticsSpec, find_cached_specialized};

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
