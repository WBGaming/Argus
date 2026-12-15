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

    pub fn reload(&mut self, env: &Environment) -> Result<()> {
        self.last_error = None;
        let preferred = if let Some(p) =
            crate::cloud::resolve_model_file(Path::new("models/argus_hive_v3.onnx"))
        {
            p
        } else if crate::cloud::resolve_model_file(Path::new("models/argus_hive_v2.onnx"))
            .is_some()
            && self.model_path == "models/argus_hive.onnx"
        {
            Path::new("models/argus_hive_v2.onnx").to_path_buf()
        } else if let Some(p) = crate::cloud::resolve_model_file(Path::new(&self.model_path)) {
            p
        } else if let Some(p) = crate::cloud::resolve_model_file(Path::new("models/argus_hive.onnx"))
        {
            p
        } else {
            self.session = None;
            let msg = format!("Datei nicht gefunden: {}", self.model_path);
            self.last_error = Some(msg.clone());
            anyhow::bail!(msg);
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

        let mut fdim = if resolved_path.contains("v2") { 12 } else { 7 };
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
        let sess = self
            .session
            .as_mut()
            .context("Argus Hive Modell ist nicht geladen")?;

        let fdim = self.feature_dim.max(7);
        let input = Tensor::from_array(([1usize, n_stars, fdim], features))
            .map_err(|e| anyhow::anyhow!("Hive Input-Tensor Fehler: {e}"))?;
        let outputs = sess
            .run(ort::inputs![input])
            .map_err(|e| anyhow::anyhow!("Hive Inferenz Fehler: {e}"))?;

        let (_, fused_slice) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow::anyhow!("Hive Output 0 Fehler: {e}"))?;
        let (_, weights_slice) = outputs[1]
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow::anyhow!("Hive Output 1 Fehler: {e}"))?;

        Ok(HiveOutput {
            dx_px: fused_slice[0],
            dy_px: fused_slice[1],
            sigma_x_px: (0.5 * fused_slice[2]).exp().max(0.01),
            sigma_y_px: (0.5 * fused_slice[3]).exp().max(0.01),
            weights: weights_slice.to_vec(),
        })
    }
}