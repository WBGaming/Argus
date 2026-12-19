use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Debug, Clone)]
pub struct V3OpticsSpec {
    pub focal_length_mm: f64,
    pub pixel_size_um: f64,
    pub telescope: String,   // "refractor" | "newton" | "oag" | "any"
    pub filter_type: String, // "ir685" | "uvir" | "any"
    pub seeing_min: f64,
    pub seeing_max: f64,
    pub steps: u32,
}

impl Default for V3OpticsSpec {
    fn default() -> Self {
        Self {
            focal_length_mm: 260.0,
            pixel_size_um: 2.9,
            telescope: "refractor".into(),
            filter_type: "ir685".into(),
            seeing_min: 0.8,
            seeing_max: 4.2,
            steps: 800,
        }
    }
}

/// Erkennt, ob eine Modell-ID zur V3-Flash-Familie gehört und liefert den Arch-Key ("50k" | "100k" | "500k").
pub fn detect_v3_flash_arch(model_id: &str) -> Option<&'static str> {
    if model_id.starts_with("argus_v3_flash_50k") {
        Some("50k")
    } else if model_id.starts_with("argus_v3_flash_100k") {
        Some("100k")
    } else if model_id.starts_with("argus_v3_flash_500k") {
        Some("500k")
    } else {
        None
    }
}

/// Deterministischer Cache-Tag für genau dieses Optik-Setup (z. B. `260mm_29um_refractor_ir685`).
pub fn specialized_tag(spec: &V3OpticsSpec) -> String {
    let fl = spec.focal_length_mm.round().max(10.0) as u32;
    let px10 = (spec.pixel_size_um * 10.0).round().max(1.0) as u32;
    let tel: String = spec
        .telescope
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let flt: String = spec
        .filter_type
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    format!("{fl}mm_{px10}um_{tel}_{flt}")
}

pub fn specialized_model_id(arch: &str, spec: &V3OpticsSpec) -> String {
    format!("argus_v3_flash_{arch}_{}", specialized_tag(spec))
}

/// Prüft, ob das auf genau diese Optik spezialisierte V3-Flash-Modell bereits in `models/` gecacht ist.
pub fn find_cached_specialized(models_dir: &str, arch: &str, spec: &V3OpticsSpec) -> Option<String> {
    let id = specialized_model_id(arch, spec);
    let onnx = Path::new(models_dir).join(format!("{id}.onnx"));
    let json = Path::new(models_dir).join(format!("{id}.json"));
    if onnx.exists() && json.exists() {
        Some(id)
    } else {
        None
    }
}

#[derive(Debug, Clone, Default)]
pub struct V3FinetuneProgress {
    pub running: bool,
    pub finished: bool,
    pub total_jobs: usize,
    pub current_job: usize,
    pub current_arch: String,
    pub step_cur: u32,
    pub step_total: u32,
    /// Gesamtfortschritt über alle Jobs in [0.0, 1.0]
    pub overall_progress: f32,
    pub status_line: String,
    /// (original_model_id, specialized_model_id)
    pub completed: Vec<(String, String)>,
    pub error: Option<String>,
}

pub struct V3FinetuneWorker {
    pub state: Arc<Mutex<V3FinetuneProgress>>,
}

impl V3FinetuneWorker {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(V3FinetuneProgress::default())),
        }
    }

    pub fn is_running(&self) -> bool {
        self.state.lock().map(|s| s.running).unwrap_or(false)
    }

    pub fn snapshot(&self) -> V3FinetuneProgress {
        self.state
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    /// Nimmt ein fertiges Ergebnis einmalig entgegen (setzt `finished = false`).
    pub fn take_finished(&self) -> Option<V3FinetuneProgress> {
        let mut g = self.state.lock().ok()?;
        if g.finished {
            g.finished = false;
            Some(g.clone())
        } else {
            None
        }
    }

    /// Startet das On-the-Fly Optik-Finetuning für eine Liste aus `(orig_model_id, arch, spec)` im Hintergrund.
    /// Bereits in `models/` gecachte Modelle werden sofort übersprungen und direkt als fertig gemeldet.
    pub fn start_jobs(&self, models_dir: String, jobs: Vec<(String, String, V3OpticsSpec)>) {
        if self.is_running() || jobs.is_empty() {
            return;
        }
        let state = Arc::clone(&self.state);
        {
            if let Ok(mut g) = state.lock() {
                *g = V3FinetuneProgress {
                    running: true,
                    finished: false,
                    total_jobs: jobs.len(),
                    current_job: 0,
                    current_arch: String::new(),
                    step_cur: 0,
                    step_total: 1,
                    overall_progress: 0.0,
                    status_line: "Starte V3-Flash Optik-Spezialisierung...".into(),
                    completed: Vec::new(),
                    error: None,
                };
            }
        }

        thread::spawn(move || {
            let total_jobs = jobs.len().max(1);
            for (idx, (orig_id, arch, spec)) in jobs.into_iter().enumerate() {
                let target_id = specialized_model_id(&arch, &spec);
                let tag = specialized_tag(&spec);

                if let Ok(mut g) = state.lock() {
                    g.current_job = idx + 1;
                    g.current_arch = arch.clone();
                    g.step_cur = 0;
                    g.step_total = spec.steps.max(1);
                    g.overall_progress = idx as f32 / total_jobs as f32;
                }

                // Bereits für genau diese Optik im Cache vorhanden?
                if let Some(cached_id) = find_cached_specialized(&models_dir, &arch, &spec) {
                    if let Ok(mut g) = state.lock() {
                        g.status_line = format!("Cache-Treffer: {cached_id}");
                        g.overall_progress = (idx + 1) as f32 / total_jobs as f32;
                        g.completed.push((orig_id, cached_id));
                    }
                    continue;
                }

                if let Ok(mut g) = state.lock() {
                    g.status_line = format!(
                        "Spezialisiere V3 Flash {arch} ({}/{}) auf {:.0}mm / {:.1}µm ({})...",
                        idx + 1,
                        total_jobs,
                        spec.focal_length_mm,
                        spec.pixel_size_um,
                        spec.telescope
                    );
                }

                let mut cmd = Command::new("python");
                cmd.env("PYTHONIOENCODING", "utf-8")
                    .env("PYTHONUNBUFFERED", "1")
                    .args([
                        "training/distill_argus_v3_flash.py",
                        "--mode",
                        "finetune",
                        "--arch",
                        &arch,
                        "--focal-length-mm",
                        &format!("{:.1}", spec.focal_length_mm),
                        "--pixel-size-um",
                        &format!("{:.2}", spec.pixel_size_um),
                        "--telescope",
                        &spec.telescope,
                        "--filter",
                        // Das Distill-Skript kennt nur ir685 | uvir | any; "ohne Filter" = breitbandig inkl. IR
                        if spec.filter_type == "none" { "any" } else { &spec.filter_type },
                        "--seeing-min",
                        &format!("{:.2}", spec.seeing_min),
                        "--seeing-max",
                        &format!("{:.2}", spec.seeing_max),
                        "--steps",
                        &spec.steps.to_string(),
                        "--reuse-d4",
                        "2",
                        "--eval-every",
                        &spec.steps.to_string(),
                        "--profile-tag",
                        &tag,
                        "--models-dir",
                        &models_dir,
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());

                match cmd.spawn() {
                    Ok(mut child) => {
                        let stderr_handle = child.stderr.take().map(|se| {
                            thread::spawn(move || {
                                let mut last_lines = Vec::new();
                                for l in BufReader::new(se).lines().map_while(Result::ok) {
                                    if !l.trim().is_empty() {
                                        last_lines.push(l);
                                        if last_lines.len() > 6 {
                                            last_lines.remove(0);
                                        }
                                    }
                                }
                                last_lines.join(" | ")
                            })
                        });

                        if let Some(stdout) = child.stdout.take() {
                            let reader = BufReader::new(stdout);
                            for line in reader.lines().map_while(Result::ok) {
                                let trimmed = line.trim();
                                if let Some(pos) = trimmed.find("PROGRESS ") {
                                    let rest = &trimmed[pos + 9..];
                                    if let Some(frac_part) = rest.split_whitespace().next() {
                                        if let Some((c_s, t_s)) = frac_part.split_once('/') {
                                            if let (Ok(cur), Ok(tot)) =
                                                (c_s.parse::<u32>(), t_s.parse::<u32>())
                                            {
                                                let job_f = (cur as f32 / tot.max(1) as f32)
                                                    .clamp(0.0, 1.0);
                                                if let Ok(mut g) = state.lock() {
                                                    g.step_cur = cur;
                                                    g.step_total = tot.max(1);
                                                    g.overall_progress = (idx as f32 + job_f)
                                                        / total_jobs as f32;
                                                    g.status_line = format!(
                                                        "V3 Flash {arch} ({}/{}) — Step {cur}/{tot}",
                                                        idx + 1,
                                                        total_jobs
                                                    );
                                                }
                                            }
                                        }
                                    }
                                } else if trimmed.contains("[Finetune-Val]")
                                    || trimmed.contains("[Export]")
                                    || trimmed.contains("Fertig:")
                                {
                                    if let Ok(mut g) = state.lock() {
                                        g.status_line = format!("V3 Flash {arch}: {trimmed}");
                                    }
                                }
                            }
                        }

                        let stderr_tail = stderr_handle
                            .and_then(|h| h.join().ok())
                            .unwrap_or_default();

                        match child.wait() {
                            Ok(status) if status.success() => {
                                if let Ok(mut g) = state.lock() {
                                    g.overall_progress = (idx + 1) as f32 / total_jobs as f32;
                                    g.completed.push((orig_id, target_id.clone()));
                                    g.status_line =
                                        format!("Spezialisiert & gespeichert: {target_id}");
                                }
                            }
                            Ok(status) => {
                                if let Ok(mut g) = state.lock() {
                                    g.error = Some(format!(
                                        "Finetuning {arch} fehlgeschlagen ({status}): {stderr_tail}"
                                    ));
                                }
                            }
                            Err(e) => {
                                if let Ok(mut g) = state.lock() {
                                    g.error = Some(crate::ui::i18n::l10n!("Error waiting for fine-tuning: {e}", "Warte-Fehler bei Finetuning: {e}", e = e));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if let Ok(mut g) = state.lock() {
                            g.error = Some(crate::ui::i18n::l10n!(
                                "Could not start Python fine-tuning ({e}). Is 'python' on the PATH?",
                                "Konnte Python-Finetuning nicht starten ({e}). Ist 'python' im PATH?",
                                e = e
                            ));
                        }
                        break;
                    }
                }
            }

            if let Ok(mut g) = state.lock() {
                g.running = false;
                g.finished = true;
            }
        });
    }
}
