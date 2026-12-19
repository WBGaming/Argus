//! Tab "Performance": Laufzeit-Profiling pro Bild, CPU-Parallelisierung & Zeitbudget und der
//! ONNX-Batch-Benchmark des aktiven Modells.

use crate::memstat::{self, Meter, deque_bytes};
use crate::ui::ArgusApp;
use crate::ui::i18n::{l10n, t};
use crate::ui::memory_view::{MemRow, fmt_mb};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_performance_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading(t("Performance", "Performance"));
            ui.add_space(8.0);

            ui.group(|ui| {
                ui.strong(t("Where the time goes (per camera frame)", "Wohin die Zeit geht (pro Kamerabild)"));
                ui.add_space(4.0);
                self.profiler.show(ui);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                ui.strong(t("Where the memory goes", "Wohin der Arbeitsspeicher geht"));
                ui.add_space(4.0);
                let (heap_rows, native_rows) = self.memory_rows();
                self.mem_monitor.show(ui, &heap_rows, &native_rows);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_cpu_settings(ui);
            });

            ui.add_space(10.0);
            ui.group(|ui| {
                self.show_onnx_benchmark(ui);
            });
        });
    }

    /// Aufschlüsselung für die Speicheranzeige: (Teile des Rust-Heaps, bekannte Teile außerhalb).
    fn memory_rows(&self) -> (Vec<MemRow>, Vec<MemRow>) {
        let (frame_b, tex_b) = self.viewport.memory_bytes();
        let (dark_b, dark_scan_b, dark_list_b) = self.dark_cal.heap_bytes();
        let (slots_b, bans_b) = self.orchestrator.heap_bytes();
        let pulse_b = deque_bytes(&self.pulse_log)
            + self
                .pulse_log
                .iter()
                .map(|e| (e.ts.capacity() + e.note.capacity()) as u64)
                .sum::<u64>();
        let logs_b = pulse_b + self.graph_panel.heap_bytes() + self.profiler.heap_bytes() + self.mem_monitor.heap_bytes();
        // Drei Schreibpuffer à 256 KB, solange eine Datensatz-Sitzung offen ist
        let recorder_b = if self.dataset_recorder.is_some() { 3 * 256 * 1024 } else { 0 };
        let n_slots = self.orchestrator.slots.len();

        let row = |label: &str, bytes: u64, note: String| MemRow {
            label: label.to_string(),
            bytes,
            note,
        };
        let heap = vec![
            row(
                t("Last camera frame", "Letztes Kamerabild"),
                frame_b,
                self.cam_info
                    .as_ref()
                    .map(|c| format!("{}×{} × 2 Byte", c.width, c.height))
                    .unwrap_or_default(),
            ),
            row(
                t("Active master dark", "Aktives Master-Dark"),
                dark_b,
                t("one master in RAM, the library stays on disk", "ein Master im RAM, die Bibliothek bleibt auf der Platte").into(),
            ),
            row(
                t("Dark capture buffers", "Dark-Aufnahmepuffer"),
                dark_scan_b + dark_list_b,
                t("only while capturing, plus library list", "nur während der Aufnahme, plus Bibliotheksliste").into(),
            ),
            row(
                t("Star swarm", "Stern-Schwarm"),
                slots_b,
                l10n!(
                    "{n_slots} stars: patch history, PSF maps, memory",
                    "{n_slots} Sterne: Patch-Verlauf, PSF-Karten, Gedächtnis",
                    n_slots = n_slots,
                ),
            ),
            row(
                t("Ban list", "Bann-Liste"),
                bans_b,
                format!("{}", self.orchestrator.banned_objects.len()),
            ),
            row(
                t("Training samples (opt-in)", "Trainings-Ausschnitte (Opt-in)"),
                self.training_collector.heap_bytes(),
                String::new(),
            ),
            row(
                t("Dataset recorder", "Datensatz-Recorder"),
                recorder_b,
                t("write buffers while recording", "Schreibpuffer während der Aufnahme").into(),
            ),
            row(
                t("Logs and graphs", "Logs und Graphen"),
                logs_b,
                t("pulse log, guiding graph, profiler, this chart", "Pulse-Log, Guiding-Graph, Profiler, dieser Verlauf").into(),
            ),
        ];

        let native = vec![row(
            t("of which image textures (estimated)", "davon Bild-Texturen (geschätzt)"),
            tex_b,
            t("live image, zoom and seeing map at the graphics driver, 4 bytes per pixel", "Livebild, Zoom und Seeing-Karte beim Grafiktreiber, 4 Byte pro Pixel").into(),
        )];
        (heap, native)
    }

    /// Rechenpuffer von Stufe 1 (normal, Sparmodus): der aktive Modus ist gemessen, der andere aus
    /// Messungen auf dem Entwicklungsrechner geschätzt (mit Speicherpool rund 3,8 MB pro Stern,
    /// ohne rund 0,2 MB pro Stern).
    fn stage1_buffer_estimates(&self) -> (u64, u64) {
        let measured = memstat::meter(Meter::Stage1Infer).max(0) as u64;
        let stars = self.cfg.model.max_stars.max(1) as u64;
        if self.model_mgr.low_memory {
            (stars * 3_800_000, measured)
        } else {
            (measured, stars * 200_000)
        }
    }

    /// Speicher und Tempo je Zahl der ONNX-Instanzen, normal und im Sparmodus: Schätzung aus der
    /// aktuellen Messung, auf Knopfdruck für alle Varianten im Hintergrund wirklich gemessen.
    fn show_instance_estimate(&mut self, ui: &mut egui::Ui, max_cores: usize) {
        // Ergebnisse des Hintergrund-Vergleichs übernehmen (auch Zwischenstände)
        let progress = self.instance_sweep_job.as_ref().and_then(|j| j.lock().ok().map(|s| s.clone()));
        if let Some(p) = &progress {
            self.instance_sweep = p.results.clone();
            if p.finished {
                if let Some(e) = &p.error {
                    self.last_error = Some(format!("{}: {e}", t("Measurement failed", "Messung fehlgeschlagen")));
                }
                self.instance_sweep_job = None;
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            }
        }
        let running = self.instance_sweep_job.is_some();

        let n_cur = self.model_mgr.active_instance_count().max(1);
        let low_active = self.model_mgr.low_memory;
        // Gemessen: die Rechenpuffer wachsen mit der Zahl der Sterne pro Batch, nicht mit der
        // Zahl der Instanzen (32 Sterne auf 1 Instanz brauchen so viel wie 4 x 8 Sterne).
        // Pro Instanz kommt nur die Sitzung selbst dazu (Gewichte, Graph).
        let per_inst = memstat::meter(Meter::Stage1Load).max(0) as u64 / n_cur as u64;
        let (buf_normal, buf_low) = self.stage1_buffer_estimates();
        // Mehr als 12 Instanzen war in allen Messungen langsamer und braucht viel RAM.
        let mut options: Vec<usize> = [1, 2, 4, 6, 8, 12]
            .into_iter()
            .filter(|&n| n <= max_cores)
            .chain([n_cur, self.cfg.model.worker_instances.min(max_cores)])
            .collect();
        options.sort_unstable();
        options.dedup();
        let cur_ms = self.model_mgr.last_benchmark.last().map(|b| b.avg_ms);
        let stars = if self.instance_sweep.is_empty() {
            self.model_mgr.last_benchmark.last().map(|b| b.stars).unwrap_or(self.cfg.model.max_stars)
        } else {
            self.instance_sweep_stars
        };

        ui.add_space(6.0);
        ui.strong(t("Memory and speed per instance count", "Speicher und Tempo je Instanz-Zahl"));
        ui.small(l10n!(
            "Each instance is its own copy of the model: measured {} per instance. On top come compute buffers, \
                 which grow with the star count, hardly with the instance count: {} normally, {} in low memory mode. \
                 More instances process stars in parallel, but more instances than free cores get slower again. \
                 Estimate (≈) = instances x model + buffers.",
            "Jede Instanz ist eine eigene Kopie des Modells: gemessen {} pro Instanz. Dazu kommen Rechenpuffer, \
                 die mit der Sternzahl wachsen, kaum mit der Instanz-Zahl: normal {}, im Sparmodus {}. Mehr Instanzen \
                 rechnen die Sterne parallel, aber mehr Instanzen als freie Kerne werden wieder langsamer. \
                 Schätzung (≈) = Instanzen x Modell + Puffer.",
            fmt_mb(per_inst),
            fmt_mb(buf_normal),
            fmt_mb(buf_low),
        ));
        egui::Grid::new("instance_estimate").striped(true).show(ui, |ui| {
            ui.strong(t("Instances", "Instanzen"));
            ui.strong(t("RAM", "RAM"));
            ui.strong(l10n!(
                "Batch ({stars} stars)",
                "Batch ({stars} Sterne)",
                stars = stars,
            ));
            ui.strong(t("RAM, low memory", "RAM, Sparmodus"));
            ui.strong(t("Batch, low memory", "Batch, Sparmodus"));
            ui.end_row();
            for &n in &options {
                ui.label(if n == n_cur {
                    format!("{n}  ({})", t("active", "aktiv"))
                } else {
                    n.to_string()
                });
                for (low, buf) in [(false, buf_normal), (true, buf_low)] {
                    let measured = self.instance_sweep.iter().find(|o| o.instances == n && o.low_memory == low);
                    match measured {
                        Some(o) => ui.label(format!("{} ({})", fmt_mb(o.ram_bytes.max(0) as u64), t("measured", "gemessen"))),
                        None => ui.label(format!("≈ {}", fmt_mb(per_inst * n as u64 + buf))),
                    };
                    match (measured, cur_ms) {
                        (Some(o), _) => ui.label(format!("{:.2} ms", o.batch_ms)),
                        (None, Some(ms)) if n == n_cur && low == low_active => ui.label(format!("{ms:.2} ms")),
                        _ => ui.label("-"),
                    };
                }
                ui.end_row();
            }
        });
        if !self.instance_sweep.is_empty() {
            ui.small(t(
                "Measured RAM is the growth of process memory per variant. Windows reuses memory freed by the previous variant, so small variants can read a bit too low.",
                "Gemessener RAM ist der Zuwachs des Prozessspeichers je Variante. Windows verwendet Speicher der vorigen Variante wieder, kleine Varianten können daher etwas zu niedrig erscheinen.",
            ));
        }
        // Empfehlung erst nach vollständiger Messung: die kleinste Instanz-Zahl, die höchstens 25 %
        // langsamer ist als die schnellste (weniger Instanzen = weniger RAM; bei Belichtungen ab
        // etwa 1 s fallen ein paar Millisekunden nicht ins Gewicht). Bezieht sich auf den Normalmodus.
        let normal = || self.instance_sweep.iter().filter(|o| !o.low_memory && o.batch_ms > 0.0);
        let best = normal().map(|o| o.batch_ms).filter(|_| !running).reduce(f32::min);
        if let Some(rec) = best.and_then(|best| normal().filter(|o| o.batch_ms <= best * 1.25).min_by_key(|o| o.instances)) {
            ui.small(l10n!(
                "Recommendation for this computer: {} instances ({:.1} ms, at most 25 % slower than the fastest variant, but less RAM).",
                "Empfehlung für diesen Rechner: {} Instanzen ({:.1} ms, höchstens 25 % langsamer als die schnellste Variante, aber weniger RAM).",
                rec.instances,
                rec.batch_ms,
            ));
        }
        let guiding = self.orchestrator.active;
        let largest = options.last().copied().unwrap_or(1) as u64;
        ui.horizontal(|ui| {
            let btn = ui.add_enabled(
                !guiding && !running && self.model_mgr.is_loaded(),
                egui::Button::new(t("Measure all variants", "Alle Varianten messen")),
            );
            if btn.clicked()
                && let Some(id) = self.model_mgr.active_manifest().map(|m| m.id.clone())
            {
                self.instance_sweep.clear();
                self.instance_sweep_stars = self.cfg.model.max_stars;
                self.instance_sweep_job = Some(crate::vision::model_manager::spawn_instance_sweep(
                    self.model_mgr.models_dir().to_path_buf(),
                    id,
                    options.clone(),
                    self.cfg.model.max_stars,
                    self.model_mgr.stars_per_instance,
                ));
            }
            match &progress {
                Some(p) if !p.finished => {
                    let (n, low) = p.current.unwrap_or((0, false));
                    let mode = if low { t("low memory", "Sparmodus") } else { t("normal", "normal") };
                    ui.spinner();
                    ui.small(l10n!(
                        "Measuring {n} instances, {mode} ({}/{}) in the background, Argus stays responsive",
                        "Messe {n} Instanzen, {mode} ({}/{}) im Hintergrund, Argus bleibt bedienbar",
                        (p.done + 1).min(p.total),
                        p.total,
                        n = n,
                        mode = mode,
                    ));
                }
                _ if guiding => {
                    ui.small(t(
                        "not while guiding (the measurement uses the CPU fully)",
                        "nicht während des Guidings (die Messung lastet die CPU aus)",
                    ));
                }
                _ => {
                    ui.small(l10n!(
                        "runs in the background, one variant at a time, normal and low memory; briefly needs up to {} extra",
                        "läuft im Hintergrund, eine Variante nach der anderen, normal und im Sparmodus; braucht kurzzeitig bis zu {} zusätzlich",
                        fmt_mb(per_inst * largest + buf_normal),
                    ));
                }
            }
        });
    }

    /// Umschalter Sparmodus mit Warnung: wie viel RAM er spart und wie viel langsamer Stufe 1 wird.
    fn show_low_memory_toggle(&mut self, ui: &mut egui::Ui) {
        let guiding = self.orchestrator.active;
        let mut low = self.cfg.model.low_memory;
        let resp = ui
            .add_enabled(!guiding, egui::Checkbox::new(&mut low, t("Low memory mode", "Sparmodus Arbeitsspeicher")))
            .on_disabled_hover_text(t(
                "Can't be switched while guiding (reloads the model)",
                "Nicht während des Guidings umschaltbar (lädt das Modell neu)",
            ));
        if resp.changed() {
            self.cfg.model.low_memory = low;
            self.reload_active_model();
        }

        let (buf_normal, buf_low) = self.stage1_buffer_estimates();
        let saving = buf_normal.saturating_sub(buf_low);
        let n = self.model_mgr.active_instance_count().max(1);
        let pair = (
            self.instance_sweep.iter().find(|o| o.instances == n && !o.low_memory),
            self.instance_sweep.iter().find(|o| o.instances == n && o.low_memory),
        );
        let text = match pair {
            (Some(a), Some(b)) if a.batch_ms > 0.0 => {
                let saved = (a.ram_bytes - b.ram_bytes).max(0) as u64;
                l10n!(
                    "Saves {} RAM at {n} instances, but a batch takes {:.1} instead of {:.1} ms ({:.1}x slower, measured).",
                    "Spart bei {n} Instanzen {} RAM, dafür dauert ein Batch {:.1} statt {:.1} ms ({:.1}x langsamer, gemessen).",
                    fmt_mb(saved),
                    b.batch_ms,
                    a.batch_ms,
                    b.batch_ms / a.batch_ms,
                    n = n,
                )
            }
            _ => {
                l10n!(
                    "Saves about {} because the compute buffers are freed after every inference. In exchange stage 1 gets slower: \
                         1.5x with 8 instances and 2.7x with 1 instance in our tests. \"Measure all variants\" measures it on this computer.",
                    "Spart etwa {}, weil die Rechenpuffer nach jeder Inferenz freigegeben werden. Dafür wird Stufe 1 langsamer: \
                         in unseren Tests 1,5x mit 8 Instanzen und 2,7x mit 1 Instanz. \"Alle Varianten messen\" misst es auf diesem Rechner.",
                    fmt_mb(saving),
                )
            }
        };
        if self.cfg.model.low_memory {
            ui.colored_label(egui::Color32::from_rgb(235, 203, 139), egui::RichText::new(text).small());
        } else {
            ui.small(text);
        }
    }

    /// CPU-Parallelisierung & Zeitbudget (vorher im KI-Engine-Tab).
    fn show_cpu_settings(&mut self, ui: &mut egui::Ui) {
        ui.strong(t("CPU Parallelism & Frame Budget", "CPU-Parallelisierung & Zeitbudget"));
        ui.horizontal(|ui| {
            ui.label(t("Frame budget (ms):", "Bild-Zeitbudget (ms):"));
            ui.add(
                egui::DragValue::new(&mut self.cfg.model.frame_budget_ms)
                    .range(0.5..=2000.0)
                    .speed(0.5)
                    .suffix(" ms"),
            );
            ui.label(t("Max stars:", "Max. Sterne:"));
            ui.add(egui::DragValue::new(&mut self.cfg.model.max_stars).range(1..=32));
        });
        let budget_warn_ms = ((self.exposure_s * 500.0) as f32).clamp(80.0, 400.0);
        if self.cfg.model.frame_budget_ms > budget_warn_ms {
            ui.colored_label(
                egui::Color32::from_rgb(235, 203, 139),
                l10n!(
                    "⚠ High frame budget ({:.1} ms) — risk of dropped frames at {:.2}s exposure!",
                    "⚠ Hohes Zeitbudget ({:.1} ms) — bei {:.2}s Belichtung droht Bildraten-Verlust!",
                    self.cfg.model.frame_budget_ms,
                    self.exposure_s,
                ),
            );
        }

        let max_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        ui.horizontal(|ui| {
            ui.label(l10n!(
                "ONNX instances / CPU cores (1..{max_cores}):",
                "ONNX-Instanzen / CPU-Kerne (1..{max_cores}):",
                max_cores = max_cores,
            ));
            ui.add(
                egui::DragValue::new(&mut self.cfg.model.worker_instances)
                    .range(1..=max_cores),
            );
        });
        ui.horizontal(|ui| {
            ui.label(t("Stars per ONNX instance (0 = Auto):", "Sterne pro ONNX-Instanz (0 = Auto):"));
            ui.add(
                egui::DragValue::new(&mut self.cfg.model.stars_per_instance).range(0..=32),
            );
            if ui.button(t("⚡ Apply & Benchmark", "⚡ Übernehmen & benchen")).clicked() {
                self.reload_active_model();
            }
        });
        self.show_low_memory_toggle(ui);
        let sample_ranges = crate::vision::model_manager::split_star_ranges(
            self.cfg.model.max_stars,
            self.cfg.model.worker_instances,
            self.cfg.model.stars_per_instance,
        );
        let plan_desc: Vec<String> = sample_ranges
            .iter()
            .map(|(lo, hi)| format!("{}", hi - lo))
            .collect();
        ui.small(l10n!(
            "Loaded: {} instance(s) | Split for {} stars: [{}] stars in parallel",
            "Aktiv geladen: {} Instanz(en) | Aufteilung bei {} Sternen: [{}] Sterne parallel",
            self.model_mgr.active_instance_count(),
            self.cfg.model.max_stars,
            plan_desc.join(" + "),
        ));
        self.show_instance_estimate(ui, max_cores);
    }

    /// ONNX-Runtime-Batch-Benchmark des aktiven Modells.
    fn show_onnx_benchmark(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong(t("ONNX Runtime Batch Benchmark", "ONNX-Runtime Batch-Benchmark"));
            if ui.button(t("Re-Benchmark", "Neu benchen")).clicked() && self.model_mgr.is_loaded() {
                if let Err(e) =
                    self.model_mgr.run_budget_benchmark(self.cfg.model.max_stars)
                {
                    self.last_error = Some(format!("{}: {e}", t("Benchmark error", "Benchmark-Fehler")));
                }
            }
        });
        if let Some(m) = self.model_mgr.active_manifest() {
            ui.label(l10n!(
                "Active Network: {}  |  Patch: {}×{} px  |  Sequence: {} frames",
                "Aktives Netz: {}  |  Patch: {}×{} px  |  Sequenz: {} Bilder",
                m.name,
                m.patch_size,
                m.patch_size,
                m.seq_len,
            ));
        }
        ui.add_space(8.0);
        if !self.model_mgr.last_benchmark.is_empty() {
            egui::Grid::new("bench_grid").striped(true).show(ui, |ui| {
                ui.strong(t("Guide Stars", "Leitsterne"));
                ui.strong(t("Batch Time", "Batch-Zeit"));
                ui.strong(t("Per Star", "Pro Stern"));
                ui.strong(t("Status", "Status"));
                ui.end_row();
                for pt in &self.model_mgr.last_benchmark {
                    let fits = pt.avg_ms <= self.cfg.model.frame_budget_ms;
                    ui.label(format!("{} {}", pt.stars, t("stars", "Sterne")));
                    ui.label(format!("{:.2} ms", pt.avg_ms));
                    ui.label(format!("{:.2} ms", pt.avg_ms / pt.stars as f32));
                    ui.colored_label(
                        if fits {
                            egui::Color32::from_rgb(163, 190, 140)
                        } else {
                            egui::Color32::from_rgb(191, 97, 106)
                        },
                        if fits {
                            t("within budget", "im Budget")
                        } else {
                            t("over budget", "über Budget")
                        },
                    );
                    ui.end_row();
                }
            });
        }
    }
}
