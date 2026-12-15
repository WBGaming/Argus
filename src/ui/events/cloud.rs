//! Status des Cloud-Hubs (Manifest, Modell-Download, Trainings-Upload) abfragen.

use crate::ui::ArgusApp;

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
}
