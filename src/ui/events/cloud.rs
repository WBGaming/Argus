//! Status des Cloud-Hubs (Manifest, Modell-Download, Trainings-Upload) abfragen.

use crate::ui::ArgusApp;
use crate::ui::i18n::is_de;
use crate::ui::ops::resolve_model_id;

impl ArgusApp {
    /// Prüft, ob ein Hintergrund-Download aus dem Argus-CDN abgeschlossen wurde und lädt Modelle heiß nach.
    pub(in crate::ui) fn poll_cloud_hub(&mut self) {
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
        // Neu geladene Nachfolger (z. B. V4.6 statt V4.5) direkt übernehmen; läuft gerade
        // Guiding mit einem noch vorhandenen Modell, wird nicht mitten in der Session gewechselt.
        let configured = self.cfg.model.active_id.clone();
        let target_id = if self.orchestrator.active && self.model_mgr.is_loaded() {
            None
        } else {
            resolve_model_id(&self.model_mgr, &configured, self.cfg.model.pinned)
                .filter(|id| *id != configured || !self.model_mgr.is_loaded())
        };
        if let Some(id) = target_id {
            if self.model_mgr.load_by_id(&id).is_ok() {
                self.cfg.model.active_id = id.clone();
                let _ = self.model_mgr.run_budget_benchmark(self.cfg.model.max_stars);
                self.status_line = if is_de() {
                    format!("☁ Modell '{id}' aus Argus-CDN geladen")
                } else {
                    format!("☁ Model '{id}' loaded from Argus CDN")
                };
                self.last_error = None;
                self.save_config();
            }
        }
        let _ = self.orchestrator.hive.reload(self.model_mgr.env());
        // Bester vorhandener Stage-3-Corrector (V3 vor V2 vor V1)
        for path in [
            "models/corrector_v3.onnx",
            "models/corrector_v2.onnx",
            "models/corrector_v1.onnx",
        ] {
            if self.corrector.load(self.model_mgr.env(), path).is_ok() {
                break;
            }
        }
    }
}
