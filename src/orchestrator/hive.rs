use anyhow::{Context, Result};
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FusionMode {
    Classic,
    Hive,
}

/// Bekannte Hive-Generationen, neueste zuerst: (Modell-ID, Anzeigename).
pub const HIVE_VARIANTS: &[(&str, &str)] = &[
    ("argus_hive_v3", "Hive V3"),
    ("argus_hive_v2", "Hive V2 (Legacy)"),
    ("argus_hive", "Hive V1 (Legacy)"),
];

fn variant_path(id: &str) -> std::path::PathBuf {
    Path::new("models").join(format!("{id}.onnx"))
}

/// Installierte Hive-Generationen (`.onnx` oder `.argusm`), neueste zuerst.
pub fn installed_hive_variants() -> Vec<(&'static str, &'static str)> {
    HIVE_VARIANTS
        .iter()
        .copied()
        .filter(|(id, _)| crate::cloud::resolve_model_file(&variant_path(id)).is_some())
        .collect()
}

#[derive(Debug, Clone)]
pub struct HiveOutput {
    pub dx_px: f32,
    pub dy_px: f32,
    pub sigma_x_px: f32,
    pub sigma_y_px: f32,
    pub weights: Vec<f32>,
}

pub struct HiveEngine {
    session: Option<Session>,
    pub model_path: String,
    pub feature_dim: usize,
    pub last_error: Option<String>,
}

impl HiveEngine {
    pub fn new(path: &str) -> Self {
        Self {
            session: None,
            model_path: path.to_string(),
            feature_dim: 7,
            last_error: None,
        }
    }

    pub fn is_loaded(&self) -> bool {
        self.session.is_some()
    }

    /// Anzeigename der aktuell geladenen Generation (z. B. "Hive V3").
    pub fn loaded_variant_name(&self) -> Option<&'static str> {
        self.session.as_ref()?;
        let stem = Path::new(&self.model_path).file_stem()?.to_str()?;
        HIVE_VARIANTS
            .iter()
            .find(|(id, _)| *id == stem)
            .map(|(_, name)| *name)
    }

    /// Lädt eine bestimmte Hive-Generation (`variant` = Modell-ID aus [`HIVE_VARIANTS`]).
    /// Leer oder nicht installiert: automatisch die neueste vorhandene.
    pub fn reload_variant(&mut self, env: &Environment, variant: &str) -> Result<()> {
        let _mem = crate::memstat::Measure::set(crate::memstat::Meter::HiveLoad);
        crate::memstat::reset_meter(crate::memstat::Meter::HiveInfer);
        self.last_error = None;
        let chosen = HIVE_VARIANTS
            .iter()
            .find(|(id, _)| *id == variant)
            .and_then(|(id, _)| crate::cloud::resolve_model_file(&variant_path(id)));
        let preferred = match chosen.or_else(|| {
            HIVE_VARIANTS
                .iter()
                .find_map(|(id, _)| crate::cloud::resolve_model_file(&variant_path(id)))
        }) {
            Some(p) => p,
            None => {
                self.session = None;
                let msg = crate::ui::i18n::t("File not found: models/argus_hive_v3.onnx", "Datei nicht gefunden: models/argus_hive_v3.onnx").to_string();
                self.last_error = Some(msg.clone());
                anyhow::bail!(msg);
            }
        };

        let (actual_path, model_bytes) = match crate::cloud::load_model_bytes(&preferred) {
            Ok(v) => v,
            Err(e) => {
                self.session = None;
                self.last_error = Some(format!("{e}"));
                return Err(e);
            }
        };
        let resolved_path = actual_path.to_string_lossy().to_string();

        let mut fdim = if resolved_path.contains("_v2") || resolved_path.contains("_v3") {
            12
        } else {
            7
        };
        let json_path = actual_path.with_extension("json");
        if let Ok(txt) = std::fs::read_to_string(&json_path) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) {
                if let Some(d) = val.get("feature_dim").and_then(|v| v.as_u64()) {
                    fdim = d as usize;
                }
            }
        }

        let res = (|| -> Result<Session> {
            let sess = Session::builder(env)
                .map_err(|e| anyhow::anyhow!("Builder: {e}"))?
                .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)
                .map_err(|e| anyhow::anyhow!("Opt: {e}"))?
                .with_intra_threads(2)
                .map_err(|e| anyhow::anyhow!("Threads: {e}"))?
                .commit_from_memory(&model_bytes)
                .map_err(|e| anyhow::anyhow!("Load {}: {e}", resolved_path))?;
            Ok(sess)
        })();

        match res {
            Ok(sess) => {
                self.model_path = resolved_path;
                self.feature_dim = fdim;
                self.session = Some(sess);
                Ok(())
            }
            Err(e) => {
                self.session = None;
                self.last_error = Some(format!("{e}"));
                Err(e)
            }
        }
    }

    pub fn infer(&mut self, n_stars: usize, features: Vec<f32>) -> Result<HiveOutput> {
        let _mem = crate::memstat::Measure::add(crate::memstat::Meter::HiveInfer);
        let sess = self
            .session
            .as_mut()
            .context(crate::ui::i18n::t("Argus Hive model is not loaded", "Argus Hive Modell ist nicht geladen"))?;

        let fdim = self.feature_dim.max(7);
        let input = Tensor::from_array(([1usize, n_stars, fdim], features))
            .map_err(|e| anyhow::anyhow!("Hive input tensor error: {e}"))?;
        let outputs = sess
            .run(ort::inputs![input])
            .map_err(|e| anyhow::anyhow!("Hive inference error: {e}"))?;

        let (_, fused_slice) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow::anyhow!("Hive output 0 error: {e}"))?;
        let (_, weights_slice) = outputs[1]
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow::anyhow!("Hive output 1 error: {e}"))?;

        Ok(HiveOutput {
            dx_px: fused_slice[0],
            dy_px: fused_slice[1],
            sigma_x_px: (0.5 * fused_slice[2]).exp().max(0.01),
            sigma_y_px: (0.5 * fused_slice[3]).exp().max(0.01),
            weights: weights_slice.to_vec(),
        })
    }
}