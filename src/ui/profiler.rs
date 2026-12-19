//! Laufzeit-Profiling pro Kamerabild: wie lange Auslesen, Kalibrierung, Sternverfolgung,
//! KI-Stufen, Regelung, Anzeige und Oberfläche dauern. Wird im Performance-Tab gezeigt.

use crate::ui::i18n::{l10n, t};
use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};
use std::collections::VecDeque;

/// Anzahl gespeicherter Bilder im Diagramm.
const HISTORY: usize = 120;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum Stage {
    /// Auslesen und Übertragen des Bildes von der Kamera (Kamera-Thread)
    Readout,
    /// Zeit zwischen fertigem Bild und Beginn der Verarbeitung
    Queue,
    /// Darks, Hotpixel, Bayer-Luminanz
    Calibration,
    /// Sternsuche bzw. Ausschnitte, Nachführung, Ausreißer-Logik (ohne KI)
    Tracking,
    /// Stufe 1: Positions-Netz für alle Sterne
    Stage1,
    /// Stufe 2: Hive-Schwarmfusion
    Stage2,
    /// Stufe 3 / Kalman, PPEC, Pulse, Logs
    Control,
    /// Viewport-Bild, Overlays, Stern-Inspektor
    Display,
    /// Zeichnen der Oberfläche (Mittel pro Oberflächen-Bild)
    Ui,
}

pub(in crate::ui) const STAGES: [Stage; 9] = [
    Stage::Readout,
    Stage::Queue,
    Stage::Calibration,
    Stage::Tracking,
    Stage::Stage1,
    Stage::Stage2,
    Stage::Control,
    Stage::Display,
    Stage::Ui,
];

impl Stage {
    fn idx(self) -> usize {
        STAGES.iter().position(|s| *s == self).unwrap_or(0)
    }

    fn label(self) -> &'static str {
        match self {
            Stage::Readout => t("Camera readout", "Kamera-Auslesen"),
            Stage::Queue => t("Waiting in queue", "Warteschlange"),
            Stage::Calibration => t("Calibration (darks, hot pixels)", "Kalibrierung (Darks, Hotpixel)"),
            Stage::Tracking => t("Star tracking & detection", "Sternverfolgung & Suche"),
            Stage::Stage1 => t("Stage 1 (position net)", "Stufe 1 (Positions-Netz)"),
            Stage::Stage2 => t("Stage 2 (Hive fusion)", "Stufe 2 (Hive-Fusion)"),
            Stage::Control => t("Control, PPEC & pulses", "Regelung, PPEC & Pulse"),
            Stage::Display => t("Image & overlays", "Bild & Overlays"),
            Stage::Ui => t("Drawing the interface", "Oberfläche zeichnen"),
        }
    }

    fn color(self) -> Color32 {
        match self {
            Stage::Readout => Color32::from_rgb(94, 129, 172),
            Stage::Queue => Color32::from_rgb(76, 86, 106),
            Stage::Calibration => Color32::from_rgb(180, 142, 173),
            Stage::Tracking => Color32::from_rgb(136, 192, 208),
            Stage::Stage1 => Color32::from_rgb(108, 182, 230),
            Stage::Stage2 => Color32::from_rgb(163, 190, 140),
            Stage::Control => Color32::from_rgb(235, 203, 139),
            Stage::Display => Color32::from_rgb(208, 135, 112),
            Stage::Ui => Color32::from_rgb(191, 97, 106),
        }
    }
}

#[derive(Default)]
pub(in crate::ui) struct Profiler {
    history: VecDeque<[f32; STAGES.len()]>,
    current: [f32; STAGES.len()],
    /// Gleitender Mittelwert der Oberflächen-Zeichenzeit
    ui_ms_avg: f32,
    pub paused: bool,
}

impl Profiler {
    /// Beginnt ein neues Kamerabild.
    pub fn begin_frame(&mut self, readout_ms: f32, queue_ms: f32) {
        self.current = [0.0; STAGES.len()];
        self.current[Stage::Readout.idx()] = readout_ms.max(0.0);
        self.current[Stage::Queue.idx()] = queue_ms.max(0.0);
    }

    pub fn add(&mut self, stage: Stage, ms: f32) {
        self.current[stage.idx()] += ms.max(0.0);
    }

    /// Schließt das Kamerabild ab und legt es in die Historie.
    pub fn end_frame(&mut self) {
        if self.paused {
            return;
        }
        self.current[Stage::Ui.idx()] = self.ui_ms_avg;
        if self.history.len() >= HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(self.current);
    }

    pub fn note_ui_ms(&mut self, ms: f32) {
        self.ui_ms_avg = if self.ui_ms_avg <= 0.0 { ms } else { self.ui_ms_avg * 0.9 + ms * 0.1 };
    }

    pub fn clear(&mut self) {
        self.history.clear();
    }

    /// Heap des Verlaufspuffers in Bytes.
    pub fn heap_bytes(&self) -> u64 {
        crate::memstat::deque_bytes(&self.history)
    }

    /// Diagramm (gestapelte Balken pro Bild) plus Tabelle mit Mittel, Maximum und Anteil.
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.paused, t("Pause", "Anhalten"));
            if ui.button(t("Clear", "Leeren")).clicked() {
                self.clear();
            }
            ui.small(l10n!(
                "Last {} camera frames",
                "Letzte {} Kamerabilder",
                self.history.len(),
            ));
        });

        if self.history.is_empty() {
            ui.label(t(
                "No frames yet. Start the loop to see where the time goes.",
                "Noch keine Bilder. Starte den Loop, um zu sehen, wohin die Zeit geht.",
            ));
            return;
        }

        self.draw_chart(ui);
        ui.add_space(6.0);
        self.draw_table(ui);
    }

    fn draw_chart(&self, ui: &mut egui::Ui) {
        let width = ui.available_width().max(200.0);
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 200.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, Color32::from_rgb(17, 21, 29));

        let totals: Vec<f32> = self.history.iter().map(|f| f.iter().sum()).collect();
        let peak = totals.iter().cloned().fold(1.0_f32, f32::max);
        let y_max = nice_ceiling(peak * 1.1);
        let plot = Rect::from_min_max(rect.min + Vec2::new(44.0, 8.0), rect.max - Vec2::new(6.0, 18.0));

        // Gitterlinien mit Beschriftung
        let grid = Color32::from_rgb(40, 48, 62);
        for i in 0..=4 {
            let v = y_max * i as f32 / 4.0;
            let y = plot.bottom() - plot.height() * i as f32 / 4.0;
            painter.line_segment([Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)], Stroke::new(1.0, grid));
            painter.text(
                Pos2::new(plot.left() - 4.0, y),
                egui::Align2::RIGHT_CENTER,
                format!("{v:.0} ms"),
                egui::FontId::proportional(10.0),
                Color32::from_rgb(128, 140, 160),
            );
        }

        let n = self.history.len();
        let slot = plot.width() / HISTORY as f32;
        let bar_w = (slot - 1.0).max(1.0);
        // Rechtsbündig: das neueste Bild steht ganz rechts
        let x0 = plot.right() - n as f32 * slot;
        for (i, f) in self.history.iter().enumerate() {
            let x = x0 + i as f32 * slot;
            let mut y = plot.bottom();
            for s in STAGES {
                let h = f[s.idx()] / y_max * plot.height();
                if h <= 0.0 {
                    continue;
                }
                let r = Rect::from_min_max(Pos2::new(x, (y - h).max(plot.top())), Pos2::new(x + bar_w, y));
                painter.rect_filled(r, 0.0, s.color());
                y -= h;
            }
        }
        painter.text(
            Pos2::new(plot.left(), rect.bottom() - 2.0),
            egui::Align2::LEFT_BOTTOM,
            t("older", "älter"),
            egui::FontId::proportional(10.0),
            Color32::from_rgb(128, 140, 160),
        );
        painter.text(
            Pos2::new(plot.right(), rect.bottom() - 2.0),
            egui::Align2::RIGHT_BOTTOM,
            t("newest", "neuestes"),
            egui::FontId::proportional(10.0),
            Color32::from_rgb(128, 140, 160),
        );

        // Tooltip: Aufschlüsselung des Bildes unter der Maus
        if let Some(pos) = resp.hover_pos() {
            let i = ((pos.x - x0) / slot).floor();
            if i >= 0.0 && (i as usize) < n {
                let f = self.history[i as usize];
                resp.on_hover_ui_at_pointer(|ui| {
                    for s in STAGES.iter().rev() {
                        let v = f[s.idx()];
                        if v > 0.0 {
                            ui.colored_label(s.color(), format!("{}: {:.2} ms", s.label(), v));
                        }
                    }
                    ui.strong(format!("{}: {:.2} ms", t("Total", "Gesamt"), f.iter().sum::<f32>()));
                });
            }
        }
    }

    fn draw_table(&self, ui: &mut egui::Ui) {
        let n = self.history.len() as f32;
        let mut avg = [0.0_f32; STAGES.len()];
        let mut max = [0.0_f32; STAGES.len()];
        for f in &self.history {
            for (k, v) in f.iter().enumerate() {
                avg[k] += v / n;
                max[k] = max[k].max(*v);
            }
        }
        let total: f32 = avg.iter().sum::<f32>().max(1e-6);
        egui::Grid::new("profiler_table").striped(true).show(ui, |ui| {
            ui.strong(t("Step", "Schritt"));
            ui.strong(t("Average", "Mittel"));
            ui.strong(t("Max", "Max"));
            ui.strong(t("Share", "Anteil"));
            ui.end_row();
            for s in STAGES.iter().rev() {
                let k = s.idx();
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                    ui.painter().rect_filled(r, 2.0, s.color());
                    ui.label(s.label());
                });
                ui.label(format!("{:.2} ms", avg[k]));
                ui.label(format!("{:.2} ms", max[k]));
                ui.label(format!("{:.0} %", avg[k] / total * 100.0));
                ui.end_row();
            }
            ui.strong(t("Total per frame", "Gesamt pro Bild"));
            ui.strong(format!("{total:.2} ms"));
            ui.label("");
            ui.label("");
            ui.end_row();
        });
        ui.small(t(
            "Camera readout runs in its own thread while Argus processes the previous frame. \
             Interface drawing is averaged per screen refresh, not per camera frame.",
            "Das Kamera-Auslesen läuft in einem eigenen Thread, während Argus das vorige Bild verarbeitet. \
             Das Zeichnen der Oberfläche ist pro Bildschirm-Aktualisierung gemittelt, nicht pro Kamerabild.",
        ));
    }
}

/// Rundet auf eine glatte Achsen-Obergrenze (1, 2, 5 × 10^n).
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
    fn nice_ceiling_rounds_up() {
        assert_eq!(nice_ceiling(0.3), 1.0);
        assert_eq!(nice_ceiling(13.0), 20.0);
        assert_eq!(nice_ceiling(42.0), 50.0);
        assert_eq!(nice_ceiling(100.0), 100.0);
    }

    #[test]
    fn frames_are_capped_and_ui_time_is_attached() {
        let mut p = Profiler::default();
        p.note_ui_ms(4.0);
        for _ in 0..(HISTORY + 10) {
            p.begin_frame(20.0, 1.0);
            p.add(Stage::Stage1, 5.0);
            p.add(Stage::Stage1, 2.0);
            p.end_frame();
        }
        assert_eq!(p.history.len(), HISTORY);
        let f = p.history.back().unwrap();
        assert_eq!(f[Stage::Stage1.idx()], 7.0);
        assert_eq!(f[Stage::Ui.idx()], 4.0);
    }
}
