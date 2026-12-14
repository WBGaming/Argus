use anyhow::{Context, Result, anyhow};
use ndarray::{Array2, Array4, s};
use ort::environment::Environment;
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::TensorRef;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

static SHARED_ORT_ENV: OnceLock<Environment> = OnceLock::new();

fn shared_ort_env() -> Result<&'static Environment> {
    if let Some(env) = SHARED_ORT_ENV.get() {
        return Ok(env);
    }
    let env = ort::init()
        .with_name("argus")
        .build()
        .context("Konnte ONNX-Runtime-Environment nicht initialisieren")?;
    let _ = SHARED_ORT_ENV.set(env);
    Ok(SHARED_ORT_ENV
        .get()
        .expect("SHARED_ORT_ENV wurde gerade initialisiert"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelManifest {
    pub id: String,
    pub name: String,
    pub onnx_file: String,
    pub patch_size: usize,
    pub seq_len: usize,
    pub input_name: String,
    #[serde(default)]
    pub expects_dt: bool,
    #[serde(default = "default_plate_scale")]
    pub plate_scale_ref: f64,
    /// Argus V4: Zustandsbehaftetes Modell mit Pro-Stern-Langzeitgedächtnis (mem_in -> mem_out)
    #[serde(default)]
    pub stateful: bool,
    /// Dimension D des Pro-Stern-Gedächtnisvektors (z. B. 64 Floats = 256 Bytes/Stern)
    #[serde(default)]
    pub memory_dim: usize,
    /// ONNX-Eingangsname für den Gedächtnisvektor
    #[serde(default = "default_memory_input_name")]
    pub memory_input_name: String,
    /// Argus V4.1: Nutzt subpixel-zentrierte 2D-Langzeit-PSF- & Seeing-Varianzkarte [N, 2, P, P]
    #[serde(default)]
    pub uses_psf_map: bool,
    /// ONNX-Eingangsname für die 2D-PSF-/Seeing-Karte
    #[serde(default = "default_psf_map_input_name")]
    pub psf_map_input_name: String,
}

fn default_plate_scale() -> f64 {
    2.3001
}

fn default_memory_input_name() -> String {
    "mem_in".to_string()
}

fn default_psf_map_input_name() -> String {
    "psf_map".to_string()
}

#[derive(Debug, Clone, Copy)]
pub struct StarPrediction {
    pub x: f32,
    pub y: f32,
    pub sigma_x: f32,
    pub sigma_y: f32,
}

#[derive(Debug, Clone)]
pub struct BenchmarkPoint {
    pub stars: usize,
    pub avg_ms: f32,
}

pub struct ModelManager {
    env: &'static Environment,
    models_dir: PathBuf,
    manifests: Vec<ModelManifest>,
    active_idx: Option<usize>,
    sessions: Vec<Session>,
    pub worker_instances: usize,
    pub stars_per_instance: usize,
    pub last_benchmark: Vec<BenchmarkPoint>,
}

/// Berechnet gleichmäßige `(start, end)`-Bereiche, um `batch` Sterne auf bis zu `max_workers`
/// parallele ONNX-Instanzen aufzuteilen (`stars_per_instance == 0` => automatisch auf alle Instanzen).
pub fn split_star_ranges(
    batch: usize,
    max_workers: usize,
    stars_per_instance: usize,
) -> Vec<(usize, usize)> {
    if batch == 0 {
        return Vec::new();
    }
    let w = max_workers.max(1);
    if w == 1 || batch <= 1 {
        return vec![(0, batch)];
    }
    let chunks = if stars_per_instance > 0 {
        batch.div_ceil(stars_per_instance).clamp(1, w)
    } else {
        w.min(batch)
    };
    let base = batch / chunks;
    let rem = batch % chunks;
    let mut out = Vec::with_capacity(chunks);
    let mut off = 0;
    for i in 0..chunks {
        let len = base + usize::from(i < rem);
        if len > 0 {
            out.push((off, off + len));
            off += len;
        }
    }
    out
}

impl ModelManager {
    pub fn new(models_dir: impl AsRef<Path>) -> Result<Self> {
        let env = shared_ort_env()?;

        let mut mgr = Self {
            env,
            models_dir: models_dir.as_ref().to_path_buf(),
            manifests: Vec::new(),
            active_idx: None,
            sessions: Vec::new(),
            worker_instances: 1,
            stars_per_instance: 0,
            last_benchmark: Vec::new(),
        };
        mgr.scan_models()?;
        Ok(mgr)
    }

    pub fn env(&self) -> &Environment {
        self.env
    }

    /// Liest alle *.json-Manifeste aus models/ ein.
    pub fn scan_models(&mut self) -> Result<()> {
        self.manifests.clear();
        if !self.models_dir.exists() {
            return Ok(());
        }

        for entry in fs::read_dir(&self.models_dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                let raw = fs::read_to_string(&path)?;
                if let Ok(manifest) = serde_json::from_str::<ModelManifest>(&raw) {
                    self.manifests.push(manifest);
                }
            }
        }
        self.manifests.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(())
    }

    pub fn manifests(&self) -> &[ModelManifest] {
        &self.manifests
    }

    pub fn active_manifest(&self) -> Option<&ModelManifest> {
        self.active_idx.and_then(|i| self.manifests.get(i))
    }

    pub fn is_loaded(&self) -> bool {
        !self.sessions.is_empty()
    }

    pub fn active_instance_count(&self) -> usize {
        self.sessions.len()
    }

    /// Konfiguriert die Anzahl paralleler ONNX-Instanzen (CPU-Kerne) und Sterne pro Instanz (`0 = Auto`).
    /// Danach `load_by_id` aufrufen, damit der Worker-Pool neu aufgebaut wird.
    pub fn set_parallelism(&mut self, worker_instances: usize, stars_per_instance: usize) {
        let max_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        self.worker_instances = worker_instances.clamp(1, max_cores);
        self.stars_per_instance = stars_per_instance;
    }

    /// Lädt oder wechselt das aktive ONNX-Modell im laufenden Betrieb (Hot-Swap) und erstellt den Worker-Pool.
    pub fn load_by_id(&mut self, id: &str) -> Result<()> {
        let idx = self
            .manifests
            .iter()
            .position(|m| m.id == id)
            .ok_or_else(|| anyhow!("Modell-ID '{}' nicht in models/ gefunden", id))?;

        let onnx_path = self.models_dir.join(&self.manifests[idx].onnx_file);
        let (actual_path, model_bytes) = crate::cloud::load_model_bytes(&onnx_path)?;

        let max_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let n_inst = self.worker_instances.clamp(1, max_cores);
        let intra = if n_inst == 1 {
            max_cores.clamp(2, 6)
        } else {
            1
        };

        let mut sessions = Vec::with_capacity(n_inst);
        for _ in 0..n_inst {
            let session = Session::builder(self.env)?
                .with_optimization_level(GraphOptimizationLevel::Level3)
                .map_err(|e| anyhow!("{e}"))?
                .with_intra_threads(intra)
                .map_err(|e| anyhow!("{e}"))?
                .commit_from_memory(&model_bytes)
                .with_context(|| format!("Fehler beim Laden von {}", actual_path.display()))?;
            sessions.push(session);
        }

        self.sessions = sessions;
        self.active_idx = Some(idx);
        self.last_benchmark.clear();
        Ok(())
    }

    /// Führt gebatchte Inferenz für N Sterne (optional parallel über mehrere ONNX-Instanzen) aus.
    pub fn infer_batch(&mut self, input: &Array4<f32>) -> Result<(Vec<StarPrediction>, f32)> {
        let manifest = self
            .active_manifest()
            .ok_or_else(|| anyhow!("Kein aktives Modell geladen"))?
            .clone();
        if self.sessions.is_empty() {
            return Err(anyhow!("ONNX-Session nicht geladen"));
        }

        let batch = input.shape()[0];
        let ranges = split_star_ranges(batch, self.sessions.len(), self.stars_per_instance);
        let t0 = Instant::now();

        let preds = if ranges.len() <= 1 {
            let outputs = self.sessions[0].run(ort::inputs![
                manifest.input_name.as_str() => TensorRef::from_array_view(input)?
            ])?;
            let (_, data) = outputs[0].try_extract_tensor::<f32>()?;
            parse_preds(data, batch)
        } else {
            let k = ranges.len();
            let input_name = manifest.input_name.as_str();
            let parts: Result<Vec<Vec<StarPrediction>>> = self.sessions[..k]
                .par_iter_mut()
                .zip(ranges.par_iter())
                .map(|(sess, &(lo, hi))| {
                    let sub = input.slice(s![lo..hi, .., .., ..]);
                    let outputs = sess.run(ort::inputs![
                        input_name => TensorRef::from_array_view(sub)?
                    ])?;
                    let (_, data) = outputs[0].try_extract_tensor::<f32>()?;
                    Ok(parse_preds(data, hi - lo))
                })
                .collect();
            parts?.into_iter().flatten().collect()
        };

        let elapsed_ms = t0.elapsed().as_secs_f32() * 1000.0;
        Ok((preds, elapsed_ms))
    }

    /// Führt gebatchte zustandsbehaftete Inferenz (Argus V4) für N Sterne aus:
    /// Eingang: aktuelles Einzelbild [N, 1, P, P] + Pro-Stern-Gedächtnis [N, D]
    /// Ausgang: Vorhersagen [N], aktualisiertes Gedächtnis [N, D] und Latenz (ms).
    pub fn infer_stateful_batch(
        &mut self,
        frame_input: &Array4<f32>,
        mem_input: &Array2<f32>,
    ) -> Result<(Vec<StarPrediction>, Array2<f32>, f32)> {
        let manifest = self
            .active_manifest()
            .ok_or_else(|| anyhow!("Kein aktives Modell geladen"))?
            .clone();
        if self.sessions.is_empty() {
            return Err(anyhow!("ONNX-Session nicht geladen"));
        }

        let batch = frame_input.shape()[0];
        let mem_dim = mem_input.shape()[1];
        let ranges = split_star_ranges(batch, self.sessions.len(), self.stars_per_instance);
        let t0 = Instant::now();

        let (preds, mem_flat) = if ranges.len() <= 1 {
            let outputs = self.sessions[0].run(ort::inputs![
                manifest.input_name.as_str() => TensorRef::from_array_view(frame_input)?,
                manifest.memory_input_name.as_str() => TensorRef::from_array_view(mem_input)?
            ])?;
            let (_, pred_data) = outputs[0].try_extract_tensor::<f32>()?;
            let (_, mem_data) = outputs[1].try_extract_tensor::<f32>()?;
            let needed = batch * mem_dim;
            if mem_data.len() < needed {
                return Err(anyhow!(
                    "Stateful ONNX mem_out zu klein: {} < {}",
                    mem_data.len(),
                    needed
                ));
            }
            (parse_preds(pred_data, batch), mem_data[..needed].to_vec())
        } else {
            let k = ranges.len();
            let in_name = manifest.input_name.as_str();
            let mem_name = manifest.memory_input_name.as_str();
            let parts: Result<Vec<(Vec<StarPrediction>, Vec<f32>)>> = self.sessions[..k]
                .par_iter_mut()
                .zip(ranges.par_iter())
                .map(|(sess, &(lo, hi))| {
                    let sub_f = frame_input.slice(s![lo..hi, .., .., ..]);
                    let sub_m = mem_input.slice(s![lo..hi, ..]);
                    let outputs = sess.run(ort::inputs![
                        in_name => TensorRef::from_array_view(sub_f)?,
                        mem_name => TensorRef::from_array_view(sub_m)?
                    ])?;
                    let (_, pred_data) = outputs[0].try_extract_tensor::<f32>()?;
                    let (_, mem_data) = outputs[1].try_extract_tensor::<f32>()?;
                    let need = (hi - lo) * mem_dim;
                    if mem_data.len() < need {
                        return Err(anyhow!("Stateful ONNX mem_out zu klein"));
                    }
                    Ok((parse_preds(pred_data, hi - lo), mem_data[..need].to_vec()))
                })
                .collect();
            let mut all_p = Vec::with_capacity(batch);
            let mut all_m = Vec::with_capacity(batch * mem_dim);
            for (p, m) in parts? {
                all_p.extend(p);
                all_m.extend(m);
            }
            (all_p, all_m)
        };

        let elapsed_ms = t0.elapsed().as_secs_f32() * 1000.0;
        let mem_out = Array2::from_shape_vec((batch, mem_dim), mem_flat)
            .context("Konnte mem_out nicht in Array2 formen")?;
        Ok((preds, mem_out, elapsed_ms))
    }

    /// Führt gebatchte V4.1/V4.2-Inferenz für N Sterne mit Kurzzeit-Fenster `[N, T, P, P]`
    /// und subpixel-zentrierter 2D-Langzeit-PSF-/Seeing-Karte `[N, 2, P, P]` parallel aus.
    pub fn infer_psf_map_batch(
        &mut self,
        frames_input: &Array4<f32>,
        psf_map_input: &Array4<f32>,
    ) -> Result<(Vec<StarPrediction>, f32)> {
        let manifest = self
            .active_manifest()
            .ok_or_else(|| anyhow!("Kein aktives Modell geladen"))?
            .clone();
        if self.sessions.is_empty() {
            return Err(anyhow!("ONNX-Session nicht geladen"));
        }

        let batch = frames_input.shape()[0];
        let ranges = split_star_ranges(batch, self.sessions.len(), self.stars_per_instance);
        let t0 = Instant::now();

        let preds = if ranges.len() <= 1 {
            let outputs = self.sessions[0].run(ort::inputs![
                manifest.input_name.as_str() => TensorRef::from_array_view(frames_input)?,
                manifest.psf_map_input_name.as_str() => TensorRef::from_array_view(psf_map_input)?
            ])?;
            let (_, data) = outputs[0].try_extract_tensor::<f32>()?;
            parse_preds(data, batch)
        } else {
            let k = ranges.len();
            let in_name = manifest.input_name.as_str();
            let pm_name = manifest.psf_map_input_name.as_str();
            let parts: Result<Vec<Vec<StarPrediction>>> = self.sessions[..k]
                .par_iter_mut()
                .zip(ranges.par_iter())
                .map(|(sess, &(lo, hi))| {
                    let sub_f = frames_input.slice(s![lo..hi, .., .., ..]);
                    let sub_p = psf_map_input.slice(s![lo..hi, .., .., ..]);
                    let outputs = sess.run(ort::inputs![
                        in_name => TensorRef::from_array_view(sub_f)?,
                        pm_name => TensorRef::from_array_view(sub_p)?
                    ])?;
                    let (_, data) = outputs[0].try_extract_tensor::<f32>()?;
                    Ok(parse_preds(data, hi - lo))
                })
                .collect();
            parts?.into_iter().flatten().collect()
        };

        let elapsed_ms = t0.elapsed().as_secs_f32() * 1000.0;
        Ok((preds, elapsed_ms))
    }

    /// Misst die reale Batch-Latenz für verschiedene Stern-Anzahlen auf dieser CPU.
    pub fn run_budget_benchmark(&mut self, max_stars: usize) -> Result<&[BenchmarkPoint]> {
        let manifest = self
            .active_manifest()
            .ok_or_else(|| anyhow!("Kein Modell zum Benchen geladen"))?
            .clone();

        let candidates = [1usize, 4, 8, 10, 12, 16, 20, 24, 32];
        let mut results = Vec::new();
        let is_stateful = manifest.stateful && manifest.memory_dim > 0;
        let uses_psf_map = manifest.uses_psf_map;

        // 1x Warmup für stabile CPU-Caches & Thread-Pools
        if uses_psf_map {
            let wf = Array4::<f32>::zeros((4, manifest.seq_len, manifest.patch_size, manifest.patch_size));
            let wm = Array4::<f32>::zeros((4, 2, manifest.patch_size, manifest.patch_size));
            let _ = self.infer_psf_map_batch(&wf, &wm)?;
        } else if is_stateful {
            let warmup_f = Array4::<f32>::zeros((4, 1, manifest.patch_size, manifest.patch_size));
            let warmup_m = Array2::<f32>::zeros((4, manifest.memory_dim));
            let _ = self.infer_stateful_batch(&warmup_f, &warmup_m)?;
        } else {
            let warmup = Array4::<f32>::zeros((
                4,
                manifest.seq_len,
                manifest.patch_size,
                manifest.patch_size,
            ));
            let _ = self.infer_batch(&warmup)?;
        }

        for &n in &candidates {
            if n > max_stars.max(1) {
                continue;
            }
            let runs = 10;
            let mut sum_ms = 0.0_f32;
            if uses_psf_map {
                let df = Array4::<f32>::zeros((n, manifest.seq_len, manifest.patch_size, manifest.patch_size));
                let dm = Array4::<f32>::zeros((n, 2, manifest.patch_size, manifest.patch_size));
                for _ in 0..runs {
                    let (_, ms) = self.infer_psf_map_batch(&df, &dm)?;
                    sum_ms += ms;
                }
            } else if is_stateful {
                let dummy_f =
                    Array4::<f32>::zeros((n, 1, manifest.patch_size, manifest.patch_size));
                let dummy_m = Array2::<f32>::zeros((n, manifest.memory_dim));
                for _ in 0..runs {
                    let (_, _, ms) = self.infer_stateful_batch(&dummy_f, &dummy_m)?;
                    sum_ms += ms;
                }
            } else {
                let dummy = Array4::<f32>::zeros((
                    n,
                    manifest.seq_len,
                    manifest.patch_size,
                    manifest.patch_size,
                ));
                for _ in 0..runs {
                    let (_, ms) = self.infer_batch(&dummy)?;
                    sum_ms += ms;
                }
            }
            results.push(BenchmarkPoint {
                stars: n,
                avg_ms: sum_ms / runs as f32,
            });
        }

        self.last_benchmark = results;
        Ok(&self.last_benchmark)
    }

    /// Liefert die maximale Stern-Anzahl, die noch ins ms-Budget passt.
    pub fn recommended_stars_for_budget(&self, budget_ms: f32) -> Option<(usize, f32)> {
        self.last_benchmark
            .iter()
            .filter(|p| p.avg_ms <= budget_ms)
            .last()
            .map(|p| (p.stars, p.avg_ms))
    }
}

fn parse_preds(data: &[f32], batch: usize) -> Vec<StarPrediction> {
    let mut preds = Vec::with_capacity(batch);
    for chunk in data.chunks_exact(4).take(batch) {
        preds.push(StarPrediction {
            x: chunk[0],
            y: chunk[1],
            sigma_x: (0.5 * chunk[2]).exp(),
            sigma_y: (0.5 * chunk[3]).exp(),
        });
    }
    preds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_star_ranges_balances_across_worker_instances() {
        assert_eq!(split_star_ranges(10, 1, 0), vec![(0, 10)]);
        assert_eq!(split_star_ranges(10, 2, 0), vec![(0, 5), (5, 10)]);
        assert_eq!(split_star_ranges(10, 4, 5), vec![(0, 5), (5, 10)]);
        assert_eq!(split_star_ranges(20, 4, 0), vec![(0, 5), (5, 10), (10, 15), (15, 20)]);
    }
}