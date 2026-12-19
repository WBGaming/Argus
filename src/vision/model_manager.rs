use anyhow::{Context, Result, anyhow};
use ndarray::{Array2, Array4, s};
use crate::memstat::Meter;
use ort::environment::Environment;
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::TensorRef;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

static SHARED_ORT_ENV: OnceLock<Environment> = OnceLock::new();

fn shared_ort_env() -> Result<&'static Environment> {
    if let Some(env) = SHARED_ORT_ENV.get() {
        return Ok(env);
    }
    let env = ort::init()
        .with_name("argus")
        .build()
        .context("Could not initialize the ONNX Runtime environment")?;
    let _ = SHARED_ORT_ENV.set(env);
    Ok(SHARED_ORT_ENV
        .get()
        .expect("SHARED_ORT_ENV was just initialized"))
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

/// Ergebnis eines Instanz-Vergleichs: gemessener nativer Speicher und Batch-Zeit.
#[derive(Debug, Clone, Copy)]
pub struct InstanceOption {
    pub instances: usize,
    /// Gemessen im Sparmodus (ohne ONNX-Speicherpool)
    pub low_memory: bool,
    pub ram_bytes: i64,
    pub batch_ms: f32,
}

pub struct ModelManager {
    env: &'static Environment,
    models_dir: PathBuf,
    manifests: Vec<ModelManifest>,
    active_idx: Option<usize>,
    sessions: Vec<Session>,
    pub worker_instances: usize,
    pub stars_per_instance: usize,
    /// Sparmodus: Sitzungen ohne ONNX-Speicherpool (Arena). Die Rechenpuffer werden dann nach
    /// jeder Inferenz freigegeben statt behalten: gemessen rund 120 MB weniger bei 32 Sternen,
    /// aber etwa 1,5x (8 Instanzen) bis 2,7x (1 Instanz) langsamer. Wirkt beim nächsten Laden.
    pub low_memory: bool,
    pub last_benchmark: Vec<BenchmarkPoint>,
    /// Größe der geladenen Modelldatei
    pub model_file_bytes: u64,
    /// Zählt Laden und Inferenz in den Speicher-Messern mit (aus für Messkopien im Hintergrund)
    metered: bool,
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
            low_memory: false,
            last_benchmark: Vec::new(),
            model_file_bytes: 0,
            metered: true,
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
            .ok_or_else(|| anyhow!("{}", crate::ui::i18n::l10n!("Model ID '{}' not found in models/", "Modell-ID '{}' nicht in models/ gefunden", id)))?;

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

        // Alte Sitzungen zuerst freigeben. Liegen alte und neue gleichzeitig im Speicher,
        // zerstückelt das den Prozess-Heap und Windows gibt danach nur einen Teil zurück
        // (gemessen: bis zu +150 MB nach mehreren Wechseln). Scheitert das Laden, wird das
        // bisherige Modell wiederhergestellt.
        let previous = self.active_idx.map(|i| self.manifests[i].id.clone());
        self.sessions = Vec::new();
        self.active_idx = None;
        self.last_benchmark.clear();
        if self.metered {
            crate::memstat::reset_meter(Meter::Stage1Infer);
        }

        let load_meter = self.metered.then(|| crate::memstat::Measure::set(Meter::Stage1Load));
        let low_memory = self.low_memory;
        let built: Result<Vec<Session>> = (0..n_inst)
            .map(|_| {
                let mut builder = Session::builder(self.env)?
                    .with_optimization_level(GraphOptimizationLevel::Level3)
                    .map_err(|e| anyhow!("{e}"))?
                    .with_intra_threads(intra)
                    .map_err(|e| anyhow!("{e}"))?;
                if low_memory {
                    builder = builder
                        .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
                        .map_err(|e| anyhow!("{e}"))?;
                }
                builder
                    .commit_from_memory(&model_bytes)
                    .with_context(|| crate::ui::i18n::l10n!("Error loading {}", "Fehler beim Laden von {}", actual_path.display()))
            })
            .collect();
        drop(load_meter);

        match built {
            Ok(sessions) => {
                self.model_file_bytes = model_bytes.len() as u64;
                self.sessions = sessions;
                self.active_idx = Some(idx);
                Ok(())
            }
            Err(e) => {
                if let Some(prev) = previous.filter(|p| p != id) {
                    let _ = self.load_by_id(&prev);
                }
                Err(e)
            }
        }
    }

    /// Führt gebatchte Inferenz für N Sterne (optional parallel über mehrere ONNX-Instanzen) aus.
    pub fn infer_batch(&mut self, input: &Array4<f32>) -> Result<(Vec<StarPrediction>, f32)> {
        let _mem = self.metered.then(|| crate::memstat::Measure::add(Meter::Stage1Infer));
        let manifest = self
            .active_manifest()
            .ok_or_else(|| anyhow!("{}", crate::ui::i18n::t("No active model loaded", "Kein aktives Modell geladen")))?
            .clone();
        if self.sessions.is_empty() {
            return Err(anyhow!("{}", crate::ui::i18n::t("ONNX session not loaded", "ONNX-Session nicht geladen")));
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
        let _mem = self.metered.then(|| crate::memstat::Measure::add(Meter::Stage1Infer));
        let manifest = self
            .active_manifest()
            .ok_or_else(|| anyhow!("{}", crate::ui::i18n::t("No active model loaded", "Kein aktives Modell geladen")))?
            .clone();
        if self.sessions.is_empty() {
            return Err(anyhow!("{}", crate::ui::i18n::t("ONNX session not loaded", "ONNX-Session nicht geladen")));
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
            .context("Could not shape mem_out into Array2")?;
        Ok((preds, mem_out, elapsed_ms))
    }

    /// Führt gebatchte V4.1/V4.2-Inferenz für N Sterne mit Kurzzeit-Fenster `[N, T, P, P]`
    /// und subpixel-zentrierter 2D-Langzeit-PSF-/Seeing-Karte `[N, 2, P, P]` parallel aus.
    pub fn infer_psf_map_batch(
        &mut self,
        frames_input: &Array4<f32>,
        psf_map_input: &Array4<f32>,
    ) -> Result<(Vec<StarPrediction>, f32)> {
        let _mem = self.metered.then(|| crate::memstat::Measure::add(Meter::Stage1Infer));
        let manifest = self
            .active_manifest()
            .ok_or_else(|| anyhow!("{}", crate::ui::i18n::t("No active model loaded", "Kein aktives Modell geladen")))?
            .clone();
        if self.sessions.is_empty() {
            return Err(anyhow!("{}", crate::ui::i18n::t("ONNX session not loaded", "ONNX-Session nicht geladen")));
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
            .ok_or_else(|| anyhow!("{}", crate::ui::i18n::t("No model loaded to benchmark", "Kein Modell zum Benchen geladen")))?
            .clone();

        let candidates = [1usize, 4, 8, 10, 12, 16, 20, 24, 32];
        let mut results = Vec::new();

        // 1x Warmup für stabile CPU-Caches & Thread-Pools
        self.bench_point(&manifest, 4, 1)?;

        for &n in &candidates {
            if n > max_stars.max(1) {
                continue;
            }
            results.push(BenchmarkPoint {
                stars: n,
                avg_ms: self.bench_point(&manifest, n, 10)?,
            });
        }

        self.last_benchmark = results;
        Ok(&self.last_benchmark)
    }

    /// Mittlere Batch-Zeit (ms) für `n` Sterne über `runs` Durchläufe mit Nullbildern.
    fn bench_point(&mut self, manifest: &ModelManifest, n: usize, runs: usize) -> Result<f32> {
        let p = manifest.patch_size;
        let mut sum_ms = 0.0_f32;
        if manifest.uses_psf_map {
            let df = Array4::<f32>::zeros((n, manifest.seq_len, p, p));
            let dm = Array4::<f32>::zeros((n, 2, p, p));
            for _ in 0..runs {
                sum_ms += self.infer_psf_map_batch(&df, &dm)?.1;
            }
        } else if manifest.stateful && manifest.memory_dim > 0 {
            let df = Array4::<f32>::zeros((n, 1, p, p));
            let dm = Array2::<f32>::zeros((n, manifest.memory_dim));
            for _ in 0..runs {
                sum_ms += self.infer_stateful_batch(&df, &dm)?.2;
            }
        } else {
            let d = Array4::<f32>::zeros((n, manifest.seq_len, p, p));
            for _ in 0..runs {
                sum_ms += self.infer_batch(&d)?.1;
            }
        }
        Ok(sum_ms / runs.max(1) as f32)
    }

    /// Ordner mit den Modelldateien
    pub fn models_dir(&self) -> &Path {
        &self.models_dir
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

/// Fortschritt und Ergebnis eines Instanz-Vergleichs im Hintergrund.
#[derive(Debug, Default, Clone)]
pub struct SweepProgress {
    pub total: usize,
    pub done: usize,
    /// Instanz-Zahl und Modus (Sparmodus ja/nein), die gerade gemessen werden
    pub current: Option<(usize, bool)>,
    pub results: Vec<InstanceOption>,
    pub finished: bool,
    pub error: Option<String>,
}

/// Misst auf einem eigenen Thread für mehrere Instanz-Zahlen nacheinander Speicher und
/// Batch-Zeit bei `stars` Sternen, jeweils normal und im Sparmodus. Jede Variante bekommt eine eigene, nicht mitgezählte
/// Modellkopie, die vor der nächsten wieder freigegeben wird: Oberfläche und aktives Modell
/// bleiben unberührt, und zusätzlich ist immer nur eine Variante geladen.
pub fn spawn_instance_sweep(
    models_dir: PathBuf,
    model_id: String,
    options: Vec<usize>,
    stars: usize,
    stars_per_instance: usize,
) -> Arc<Mutex<SweepProgress>> {
    let state = Arc::new(Mutex::new(SweepProgress {
        total: options.len() * 2,
        ..Default::default()
    }));
    let shared = Arc::clone(&state);
    let update = move |f: &dyn Fn(&mut SweepProgress)| {
        if let Ok(mut s) = shared.lock() {
            f(&mut s);
        }
    };
    let spawned = std::thread::Builder::new()
        .name("argus-instance-sweep".into())
        .spawn(move || {
            'outer: for &n in &options {
                for low in [false, true] {
                    update(&|s| s.current = Some((n, low)));
                    match measure_variant(&models_dir, &model_id, n, low, stars, stars_per_instance) {
                        Ok(opt) => update(&|s| {
                            s.results.push(opt);
                            s.done += 1;
                        }),
                        Err(e) => {
                            let msg = format!("{e:#}");
                            update(&|s| s.error = Some(msg.clone()));
                            break 'outer;
                        }
                    }
                }
            }
            update(&|s| {
                s.current = None;
                s.finished = true;
            });
        });
    if let Err(e) = spawned
        && let Ok(mut s) = state.lock()
    {
        s.error = Some(e.to_string());
        s.finished = true;
    }
    state
}

/// Lädt eine Variante, misst sie und gibt sie beim Verlassen wieder frei.
fn measure_variant(
    models_dir: &Path,
    model_id: &str,
    instances: usize,
    low_memory: bool,
    stars: usize,
    stars_per_instance: usize,
) -> Result<InstanceOption> {
    let private = || crate::memstat::process_memory().map(|m| m.private_bytes as i64);
    let before = private();
    let mut mgr = ModelManager::new(models_dir)?;
    mgr.metered = false;
    mgr.low_memory = low_memory;
    mgr.set_parallelism(instances, stars_per_instance);
    mgr.load_by_id(model_id)?;
    let manifest = mgr
        .active_manifest()
        .ok_or_else(|| anyhow!("{}", crate::ui::i18n::t("No active model loaded", "Kein aktives Modell geladen")))?
        .clone();
    mgr.bench_point(&manifest, 4, 1)?;
    let batch_ms = mgr.bench_point(&manifest, stars.max(1), 10)?;
    let ram_bytes = match (before, private()) {
        (Some(b), Some(a)) => a - b,
        _ => 0,
    };
    Ok(InstanceOption {
        instances: mgr.worker_instances,
        low_memory,
        ram_bytes,
        batch_ms,
    })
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