//! Speicheranzeige im Performance-Tab: gestapelte Balken (oder Linien) über die Zeit und eine
//! Aufschlüsselung nach Bausteinen in KB.
//!
//! Der privat zugesicherte Prozess-Speicher wird in Gruppen zerlegt: Rust-Heap (exakt gezählt),
//! Stufe-1-Modell, Hive und Corrector (jeweils beim Laden und während der Inferenz gemessen),
//! Startschritte (Fenster, OpenGL, ONNX Runtime, ...) und der Rest, den keine Messstelle erfasst.

use crate::memstat::{self, Meter, StartupStep};
use crate::ui::i18n::{decimal_separator, l10n, t, thousands_separator};
use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Ein Messpunkt alle 2 s, 10 Minuten Verlauf.
const HISTORY: usize = 300;
const SAMPLE_EVERY: Duration = Duration::from_secs(2);
/// Nach so vielen Logik-Durchläufen gilt der Start als abgeschlossen (erste Bilder gezeichnet).
const FIRST_FRAMES: u32 = 60;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum Group {
    RustHeap,
    Stage1,
    HiveCorrector,
    Startup,
    Unattributed,
}

const GROUPS: [Group; 5] = [
    Group::RustHeap,
    Group::Stage1,
    Group::HiveCorrector,
    Group::Startup,
    Group::Unattributed,
];

impl Group {
    fn idx(self) -> usize {
        GROUPS.iter().position(|g| *g == self).unwrap_or(0)
    }

    fn label(self) -> &'static str {
        match self {
            Group::RustHeap => t("Rust heap (Argus itself)", "Rust-Heap (Argus selbst)"),
            Group::Stage1 => t("Stage 1 model (ONNX)", "Stufe-1-Modell (ONNX)"),
            Group::HiveCorrector => t("Hive and Corrector (ONNX)", "Hive und Corrector (ONNX)"),
            Group::Startup => t("Startup: runtime, window, OpenGL, threads", "Start: Laufzeit, Fenster, OpenGL, Threads"),
            Group::Unattributed => t("Not attributed (driver, SDKs, later growth)", "Nicht zugeordnet (Treiber, SDKs, späterer Zuwachs)"),
        }
    }

    fn color(self) -> Color32 {
        match self {
            Group::RustHeap => Color32::from_rgb(235, 203, 139),
            Group::Stage1 => Color32::from_rgb(108, 182, 230),
            Group::HiveCorrector => Color32::from_rgb(163, 190, 140),
            Group::Startup => Color32::from_rgb(180, 142, 173),
            Group::Unattributed => Color32::from_rgb(94, 104, 122),
        }
    }
}

fn step_label(s: StartupStep) -> &'static str {
    match s {
        StartupStep::ProcessStart => t("Process start (runtime, loaded DLLs)", "Prozessstart (Laufzeit, geladene DLLs)"),
        StartupStep::Window => t("Window, OpenGL context, egui", "Fenster, OpenGL-Kontext, egui"),
        StartupStep::FontsTheme => t("Fonts, icons, theme", "Schriften, Symbole, Farbschema"),
        StartupStep::OnnxRuntime => t("ONNX Runtime environment", "ONNX-Runtime-Umgebung"),
        StartupStep::AppInit => t("Hardware threads, N.I.N.A. bridge, setup", "Hardware-Threads, N.I.N.A.-Brücke, Einrichtung"),
        StartupStep::FirstFrames => t("First frames drawn (graphics driver)", "Erste gezeichnete Bilder (Grafiktreiber)"),
    }
}

/// Positive Bytes (Messstellen können durch Freigaben negativ werden).
fn pos(v: i64) -> u64 {
    v.max(0) as u64
}

#[derive(Clone, Copy)]
struct Sample {
    private: u64,
    working_set: u64,
    groups: [u64; GROUPS.len()],
}

fn current_groups(private: u64) -> [u64; GROUPS.len()] {
    let heap = memstat::heap_bytes().unwrap_or(0);
    let stage1 = pos(memstat::meter(Meter::Stage1Load) + memstat::meter(Meter::Stage1Infer));
    let hive_corr = pos(
        memstat::meter(Meter::HiveLoad)
            + memstat::meter(Meter::HiveInfer)
            + memstat::meter(Meter::CorrectorLoad)
            + memstat::meter(Meter::CorrectorInfer),
    );
    let startup = pos(memstat::startup_ledger().iter().map(|(_, b)| *b).sum());
    let known = heap + stage1 + hive_corr + startup;
    [heap, stage1, hive_corr, startup, private.saturating_sub(known)]
}

/// Eine Zeile der Aufschlüsselung.
pub(in crate::ui) struct MemRow {
    pub label: String,
    pub bytes: u64,
    pub note: String,
}

#[derive(Default)]
pub(in crate::ui) struct MemoryMonitor {
    history: VecDeque<Sample>,
    last_sample: Option<Instant>,
    logic_calls: u32,
    pub paused: bool,
    /// Linien statt gestapelter Balken
    pub lines: bool,
}

impl MemoryMonitor {
    /// Einmal pro Logik-Durchlauf aufrufen (läuft auch bei minimiertem Fenster).
    pub fn tick(&mut self) {
        if self.logic_calls < FIRST_FRAMES {
            self.logic_calls += 1;
            if self.logic_calls == FIRST_FRAMES {
                memstat::startup_mark(StartupStep::FirstFrames);
            }
        }
        if self.paused || self.last_sample.is_some_and(|t| t.elapsed() < SAMPLE_EVERY) {
            return;
        }
        self.last_sample = Some(Instant::now());
        let Some(p) = memstat::process_memory() else {
            return;
        };
        if self.history.len() >= HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(Sample {
            private: p.private_bytes,
            working_set: p.working_set_bytes,
            groups: current_groups(p.private_bytes),
        });
    }

    pub fn heap_bytes(&self) -> u64 {
        memstat::deque_bytes(&self.history)
    }

    /// Diagramm, Prozess-Übersicht und Aufschlüsselung. `heap_rows` sind Teile des Rust-Heaps,
    /// `extra_rows` Hinweise zu Teilen außerhalb (z. B. geschätzte Texturen).
    pub fn show(&mut self, ui: &mut egui::Ui, heap_rows: &[MemRow], extra_rows: &[MemRow]) {
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.paused, t("Pause", "Anhalten"));
            if ui.button(t("Clear", "Leeren")).clicked() {
                self.history.clear();
            }
            ui.selectable_value(&mut self.lines, false, t("Bars", "Balken"));
            ui.selectable_value(&mut self.lines, true, t("Lines", "Linien"));
            ui.small(l10n!(
                "{} samples, every 2 s",
                "{} Messpunkte, alle 2 s",
                self.history.len(),
            ));
        });

        let Some(now) = self.history.back().copied() else {
            ui.label(t(
                "Memory readings are not available on this system.",
                "Speicherwerte sind auf diesem System nicht verfügbar.",
            ));
            return;
        };
        if self.lines {
            self.draw_lines(ui);
        } else {
            self.draw_bars(ui);
        }
        ui.add_space(6.0);
        self.draw_table(ui, now, heap_rows, extra_rows);
    }

    fn chart_frame(&self, ui: &mut egui::Ui, y_max_bytes: u64) -> (Rect, Rect, egui::Response, f32) {
        let width = ui.available_width().max(200.0);
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 200.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, Color32::from_rgb(17, 21, 29));
        let plot = Rect::from_min_max(rect.min + Vec2::new(56.0, 8.0), rect.max - Vec2::new(6.0, 18.0));
        let y_max = nice_ceiling(y_max_bytes as f32 / 1_048_576.0 * 1.1);
        let grid = Color32::from_rgb(40, 48, 62);
        let dim = Color32::from_rgb(128, 140, 160);
        for i in 0..=4 {
            let v = y_max * i as f32 / 4.0;
            let y = plot.bottom() - plot.height() * i as f32 / 4.0;
            painter.line_segment([Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)], Stroke::new(1.0, grid));
            painter.text(
                Pos2::new(plot.left() - 4.0, y),
                egui::Align2::RIGHT_CENTER,
                format!("{v:.0} MB"),
                egui::FontId::proportional(10.0),
                dim,
            );
        }
        painter.text(
            Pos2::new(plot.left(), rect.bottom() - 2.0),
            egui::Align2::LEFT_BOTTOM,
            t("10 min ago", "vor 10 min"),
            egui::FontId::proportional(10.0),
            dim,
        );
        painter.text(
            Pos2::new(plot.right(), rect.bottom() - 2.0),
            egui::Align2::RIGHT_BOTTOM,
            t("now", "jetzt"),
            egui::FontId::proportional(10.0),
            dim,
        );
        (rect, plot, resp, y_max)
    }

    fn draw_bars(&self, ui: &mut egui::Ui) {
        let peak = self.history.iter().map(|s| s.private).max().unwrap_or(1);
        let (_, plot, resp, y_max) = self.chart_frame(ui, peak);
        let painter = ui.painter_at(plot.expand(1.0));
        let slot = plot.width() / HISTORY as f32;
        let bar_w = (slot - 1.0).max(1.0);
        let n = self.history.len();
        let x0 = plot.right() - n as f32 * slot;
        for (i, s) in self.history.iter().enumerate() {
            let x = x0 + i as f32 * slot;
            let mut y = plot.bottom();
            for g in GROUPS {
                let h = s.groups[g.idx()] as f32 / 1_048_576.0 / y_max * plot.height();
                if h <= 0.0 {
                    continue;
                }
                let r = Rect::from_min_max(Pos2::new(x, (y - h).max(plot.top())), Pos2::new(x + bar_w, y));
                painter.rect_filled(r, 0.0, g.color());
                y -= h;
            }
        }
        if let Some(p) = resp.hover_pos() {
            let i = ((p.x - x0) / slot).floor();
            if i >= 0.0 && (i as usize) < n {
                let s = self.history[i as usize];
                let ago = (n - 1 - i as usize) as u64 * SAMPLE_EVERY.as_secs();
                resp.on_hover_ui_at_pointer(|ui| {
                    ui.label(l10n!(
                        "{ago} s ago",
                        "vor {ago} s",
                        ago = ago,
                    ));
                    for g in GROUPS.iter().rev() {
                        ui.colored_label(g.color(), format!("{}: {}", g.label(), fmt_kb(s.groups[g.idx()])));
                    }
                    ui.strong(format!("{}: {}", t("Private total", "Privat gesamt"), fmt_kb(s.private)));
                });
            }
        }
    }

    fn draw_lines(&self, ui: &mut egui::Ui) {
        let peak = self.history.iter().map(|s| s.private.max(s.working_set)).max().unwrap_or(1);
        let (_, plot, resp, y_max) = self.chart_frame(ui, peak);
        let painter = ui.painter_at(plot.expand(2.0));
        let step = plot.width() / (HISTORY - 1) as f32;
        let n = self.history.len();
        let x0 = plot.right() - n.saturating_sub(1) as f32 * step;
        let to_y = |b: u64| plot.bottom() - (b as f32 / 1_048_576.0 / y_max) * plot.height();
        let col_total = Color32::from_rgb(220, 224, 232);
        let col_ws = Color32::from_rgb(136, 192, 208);
        let draw = |get: &dyn Fn(&Sample) -> u64, col: Color32, w: f32| {
            let pts: Vec<Pos2> = self
                .history
                .iter()
                .enumerate()
                .map(|(i, s)| Pos2::new(x0 + i as f32 * step, to_y(get(s))))
                .collect();
            if pts.len() >= 2 {
                painter.add(egui::Shape::line(pts, Stroke::new(w, col)));
            }
        };
        draw(&|s| s.private, col_total, 2.0);
        draw(&|s| s.working_set, col_ws, 1.5);
        for g in GROUPS {
            draw(&move |s| s.groups[g.idx()], g.color(), 1.2);
        }
        if let Some(p) = resp.hover_pos() {
            let i = ((p.x - x0) / step).round();
            if i >= 0.0 && (i as usize) < n {
                let s = self.history[i as usize];
                let ago = (n - 1 - i as usize) as u64 * SAMPLE_EVERY.as_secs();
                resp.on_hover_ui_at_pointer(|ui| {
                    ui.label(l10n!(
                        "{ago} s ago",
                        "vor {ago} s",
                        ago = ago,
                    ));
                    ui.colored_label(col_total, format!("{}: {}", t("Private total", "Privat gesamt"), fmt_kb(s.private)));
                    ui.colored_label(col_ws, format!("{}: {}", t("In RAM (working set)", "Im RAM (Working Set)"), fmt_kb(s.working_set)));
                    for g in GROUPS.iter().rev() {
                        ui.colored_label(g.color(), format!("{}: {}", g.label(), fmt_kb(s.groups[g.idx()])));
                    }
                });
            }
        }
    }

    fn draw_table(&self, ui: &mut egui::Ui, now: Sample, heap_rows: &[MemRow], extra_rows: &[MemRow]) {
        let heap_total = now.groups[Group::RustHeap.idx()];
        let heap_parts: u64 = heap_rows.iter().map(|r| r.bytes).sum();
        let m = memstat::meter;
        egui::Grid::new("memory_table").striped(true).num_columns(3).show(ui, |ui| {
            ui.strong(t("Part", "Baustein"));
            ui.strong("KB");
            ui.strong(t("Note", "Hinweis"));
            ui.end_row();

            let white = Color32::from_rgb(220, 224, 232);
            row(
                ui,
                white,
                t("Process, private (committed)", "Prozess, privat (zugesichert)"),
                now.private,
                t(
                    "includes memory drivers reserved but never touched",
                    "enthält auch Speicher, den Treiber nur reservieren und nie benutzen"
                ),
                true,
            );
            row(
                ui,
                Color32::from_rgb(136, 192, 208),
                t("Process, in RAM (working set)", "Prozess, im RAM (Working Set)"),
                now.working_set,
                t("what Task Manager roughly shows", "ungefähr das, was der Task-Manager zeigt"),
                false,
            );

            // Rust-Heap
            group_header(ui, Group::RustHeap, heap_total);
            if memstat::heap_bytes().is_none() {
                ui.label(t("  counter not active in this build", "  Zähler in diesem Build nicht aktiv"));
                ui.end_row();
            }
            for r in heap_rows {
                row(ui, Group::RustHeap.color(), &format!("    {}", r.label), r.bytes, &r.note, false);
            }
            row(
                ui,
                Group::RustHeap.color(),
                &format!("    {}", t("Rest (interface, fonts, config, small buffers)", "Rest (Oberfläche, Schriften, Konfiguration, kleine Puffer)")),
                heap_total.saturating_sub(heap_parts),
                "",
                false,
            );

            // Stufe 1
            group_header(ui, Group::Stage1, now.groups[Group::Stage1.idx()]);
            row(ui, Group::Stage1.color(), &format!("    {}", t("Sessions (at load)", "Sitzungen (beim Laden)")), pos(m(Meter::Stage1Load)), "", false);
            row(
                ui,
                Group::Stage1.color(),
                &format!("    {}", t("Inference buffers", "Rechenpuffer der Inferenz")),
                pos(m(Meter::Stage1Infer)),
                t("growth during inference since loading", "Zuwachs während der Inferenz seit dem Laden"),
                false,
            );

            // Hive und Corrector
            group_header(ui, Group::HiveCorrector, now.groups[Group::HiveCorrector.idx()]);
            row(ui, Group::HiveCorrector.color(), &format!("    {}", t("Hive, at load", "Hive, beim Laden")), pos(m(Meter::HiveLoad)), "", false);
            row(ui, Group::HiveCorrector.color(), &format!("    {}", t("Hive, inference", "Hive, Inferenz")), pos(m(Meter::HiveInfer)), "", false);
            row(ui, Group::HiveCorrector.color(), &format!("    {}", t("Corrector, at load", "Corrector, beim Laden")), pos(m(Meter::CorrectorLoad)), "", false);
            row(ui, Group::HiveCorrector.color(), &format!("    {}", t("Corrector, inference", "Corrector, Inferenz")), pos(m(Meter::CorrectorInfer)), "", false);

            // Startschritte
            group_header(ui, Group::Startup, now.groups[Group::Startup.idx()]);
            for (step, b) in memstat::startup_ledger() {
                row(ui, Group::Startup.color(), &format!("    {}", step_label(step)), pos(b), "", false);
            }

            // Rest
            group_header(ui, Group::Unattributed, now.groups[Group::Unattributed.idx()]);
            for r in extra_rows {
                row(ui, Group::Unattributed.color(), &format!("    {}", r.label), r.bytes, &r.note, false);
            }
        });
        ui.small(t(
            "The Rust heap is counted exactly. Everything else is measured as the growth of native memory \
             during each step (loading, inference, startup), so concurrent activity of other threads can blur it slightly. \
             The interface is redrawn every frame and keeps no pages in memory.",
            "Den Rust-Heap zählt Argus exakt. Alles andere ist der Zuwachs an nativem Speicher während des jeweiligen \
             Schritts (Laden, Inferenz, Start); gleichzeitige Arbeit anderer Threads kann die Werte leicht verwischen. \
             Die Oberfläche wird jedes Bild neu gezeichnet und hält keine Seiten im Speicher.",
        ));
    }
}

fn group_header(ui: &mut egui::Ui, g: Group, bytes: u64) {
    row(ui, g.color(), g.label(), bytes, "", true);
}

fn row(ui: &mut egui::Ui, col: Color32, label: &str, bytes: u64, note: &str, strong: bool) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
        ui.painter().rect_filled(r, 2.0, col);
        if strong {
            ui.strong(label);
        } else {
            ui.label(label);
        }
    });
    if strong {
        ui.strong(fmt_kb(bytes));
    } else {
        ui.label(fmt_kb(bytes));
    }
    ui.small(note);
    ui.end_row();
}

/// "12,345 KB" bzw. "12.345 KB" (aufgerundet auf ganze KB).
pub(in crate::ui) fn fmt_kb(bytes: u64) -> String {
    fmt_kb_sep(bytes, thousands_separator())
}

/// "12.3 MB" bzw. "12,3 MB".
pub(in crate::ui) fn fmt_mb(bytes: u64) -> String {
    let s = format!("{:.1} MB", bytes as f64 / 1_048_576.0);
    match decimal_separator() {
        '.' => s,
        sep => s.replace('.', &sep.to_string()),
    }
}

fn fmt_kb_sep(bytes: u64, sep: char) -> String {
    let kb = bytes.div_ceil(1024);
    let digits = kb.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(sep);
        }
        out.push(c);
    }
    out.push_str(" KB");
    out
}

fn nice_ceiling(v: f32) -> f32 {
    let v = v.max(1.0);
    let mag = 10f32.powf(v.log10().floor());
    for m in [1.0, 2.0, 5.0, 10.0] {
        if v <= m * mag {
            return m * mag;
        }
    }
    10.0 * mag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kb_formatting_groups_thousands() {
        assert_eq!(fmt_kb_sep(0, ','), "0 KB");
        assert_eq!(fmt_kb_sep(1, ','), "1 KB");
        assert_eq!(fmt_kb_sep(1024 * 999, ','), "999 KB");
        assert_eq!(fmt_kb_sep(1024 * 12_345, ','), "12,345 KB");
        assert_eq!(fmt_kb_sep(1024 * 1_234_567, '.'), "1.234.567 KB");
    }

    #[test]
    fn groups_add_up_to_private_total() {
        let private = 500 * 1_048_576;
        let g = current_groups(private);
        // Der Rest füllt bis zum Gesamtwert auf; nur wenn die Messstellen mehr zeigen, liegt die Summe darüber
        assert!(g.iter().sum::<u64>() >= private);
    }

    #[test]
    fn history_is_capped() {
        let mut m = MemoryMonitor::default();
        for _ in 0..(HISTORY + 5) {
            m.last_sample = None;
            m.tick();
        }
        if memstat::process_memory().is_some() {
            assert_eq!(m.history.len(), HISTORY);
        }
    }
}
