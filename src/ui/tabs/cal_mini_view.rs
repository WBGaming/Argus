//! Mini-Ansicht der Kalibrierung: Ausschnitt des Live-Bilds um den Kalibrierstern mit der Spur
//! der gemessenen Positionen, Zielstrecke, erwarteter DEC-Richtung und am Ende den Achsen.

use crate::control::quick_cal::{CalSegment, CalTrailPoint};
use crate::ui::ArgusApp;
use crate::ui::i18n::{l10n, t};
use eframe::egui;

const COL_RA: egui::Color32 = egui::Color32::from_rgb(235, 160, 90);
const COL_DEC: egui::Color32 = egui::Color32::from_rgb(108, 182, 230);
const COL_CLEAR: egui::Color32 = egui::Color32::from_rgb(150, 150, 160);
const COL_GUIDE: egui::Color32 = egui::Color32::from_rgb(120, 125, 135);

/// Abgeschlossene Kalibrierung für die Anzeige (Stern, Spur in px, Achsen in px).
#[derive(Debug, Clone)]
pub(in crate::ui) struct CalViewSnapshot {
    pub center: (f32, f32),
    pub trail: Vec<CalTrailPoint>,
    /// Zielstrecke (px)
    pub target_px: f32,
    pub axes: Option<((f64, f64), (f64, f64))>,
}

fn seg_color(seg: CalSegment) -> egui::Color32 {
    match seg {
        CalSegment::East | CalSegment::West => COL_RA,
        CalSegment::North | CalSegment::South => COL_DEC,
        CalSegment::Clear => COL_CLEAR,
    }
}

fn seg_label(seg: CalSegment) -> &'static str {
    match seg {
        CalSegment::East => t("RA East", "RA Ost"),
        CalSegment::West => t("RA West (return)", "RA West (Rückfahrt)"),
        CalSegment::Clear => t("clearing DEC backlash", "DEC-Spiel freiräumen"),
        CalSegment::North => t("DEC North", "DEC Nord"),
        CalSegment::South => t("DEC South", "DEC Süd"),
    }
}

fn dashed(painter: &egui::Painter, a: egui::Pos2, b: egui::Pos2, color: egui::Color32) {
    painter.extend(egui::Shape::dashed_line(&[a, b], egui::Stroke::new(1.0, color), 5.0, 4.0));
}

impl ArgusApp {
    /// Aktuelle Kalibrierdaten für die Anzeige: (Snapshot, läuft gerade).
    fn cal_view_data(&self) -> Option<(CalViewSnapshot, bool)> {
        if let (Some(qc), Some(center)) = (self.quick_cal.as_ref(), self.quick_cal_center) {
            // QuickCal misst in Bogensekunden auf dem Sensor
            let ps = self.plate_scale().max(0.01);
            let trail = qc
                .trail()
                .iter()
                .map(|p| CalTrailPoint { x: p.x / ps, y: p.y / ps, seg: p.seg })
                .collect();
            let target_px = (qc.target_as() / ps) as f32;
            return Some((CalViewSnapshot { center, trail, target_px, axes: None }, true));
        }
        if let Some(s) = self.cal_view_last.as_ref() {
            return Some((s.clone(), false));
        }
        let center = self.wizard.cal_star()?;
        let running = self.wizard.is_calibrating_axes();
        let axes = self.wizard.cal_axes_px();
        if !running && axes.is_none() {
            return None;
        }
        Some((
            CalViewSnapshot {
                center,
                trail: self.wizard.cal_trail().to_vec(),
                target_px: self.wizard.cal_target_now() as f32,
                axes,
            },
            running,
        ))
    }

    pub(in crate::ui) fn show_cal_mini_view(&mut self, ui: &mut egui::Ui, side: f32) {
        ui.strong(t("Calibration view", "Kalibrier-Ansicht"));
        let Some((tex, [w, h])) = self.viewport.live_texture() else {
            ui.small(t(
                "Start the camera loop. During calibration this view shows the calibration star and its path.",
                "Belichtungsschleife starten. Während der Kalibrierung zeigt diese Ansicht den Kalibrierstern und seine Spur.",
            ));
            return;
        };
        let (w, h) = (w.max(1) as f32, h.max(1) as f32);

        let Some((snap, running)) = self.cal_view_data() else {
            // Noch keine Kalibrierung: ganzes Bild verkleinert
            let scale = (side / w).min(side / h);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(w * scale, h * scale), egui::Sense::hover());
            ui.painter().image(
                tex,
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            ui.small(t(
                "Live image. During calibration the view zooms in on the calibration star and draws each measured step.",
                "Live-Bild. Während der Kalibrierung zoomt die Ansicht auf den Kalibrierstern und zeichnet jeden gemessenen Schritt.",
            ));
            return;
        };

        // Ausschnitt: Zielstrecke und Spur sollen hineinpassen
        let target_px = snap.target_px;
        let reach = snap
            .trail
            .iter()
            .map(|p| (p.x as f32).hypot(p.y as f32))
            .fold(0.0_f32, f32::max);
        let half = (target_px * 1.25).max(reach * 1.15 + 4.0).max(10.0);
        let clamp_axis = |c: f32, size: f32| {
            if size > 2.0 * half {
                c.clamp(half, size - half)
            } else {
                size * 0.5
            }
        };
        let win_c = (clamp_axis(snap.center.0, w), clamp_axis(snap.center.1, h));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let uv = egui::Rect::from_min_max(
            egui::pos2((win_c.0 - half) / w, (win_c.1 - half) / h),
            egui::pos2((win_c.0 + half) / w, (win_c.1 + half) / h),
        );
        painter.image(tex, rect, uv, egui::Color32::WHITE);
        let k = side / (2.0 * half);
        let to_screen = |x: f32, y: f32| {
            egui::pos2(
                rect.min.x + (x - (win_c.0 - half)) * k,
                rect.min.y + (y - (win_c.1 - half)) * k,
            )
        };
        let start = to_screen(snap.center.0, snap.center.1);
        let pt = |p: &CalTrailPoint| to_screen(snap.center.0 + p.x as f32, snap.center.1 + p.y as f32);

        // Zielstrecke um den Start
        painter.circle_stroke(start, target_px * k, egui::Stroke::new(1.0, COL_GUIDE));

        // Erwartete DEC-Richtung: senkrecht zur gemessenen Ost-Strecke durch den Startpunkt
        let east_end = snap.trail.iter().rev().find(|p| p.seg == CalSegment::East);
        let ra_done = snap.trail.iter().any(|p| p.seg != CalSegment::East);
        if let (Some(e), true) = (east_end, ra_done) {
            let len = (e.x.hypot(e.y)) as f32;
            if len > 0.5 {
                let (nx, ny) = (-(e.y as f32) / len, (e.x as f32) / len);
                let r = half * 1.5 * k;
                dashed(
                    &painter,
                    start + egui::vec2(nx, ny) * r,
                    start - egui::vec2(nx, ny) * r,
                    COL_GUIDE,
                );
            }
        }

        // Spur
        for pair in snap.trail.windows(2) {
            painter.line_segment([pt(&pair[0]), pt(&pair[1])], egui::Stroke::new(1.5, seg_color(pair[1].seg)));
        }
        for p in &snap.trail {
            painter.circle_filled(pt(p), 2.5, seg_color(p.seg));
        }
        painter.circle_stroke(start, 4.0, egui::Stroke::new(1.5, egui::Color32::WHITE));
        if running && let Some(last) = snap.trail.last() {
            let c = pt(last);
            let s = egui::Stroke::new(1.0, egui::Color32::WHITE);
            painter.line_segment([c - egui::vec2(7.0, 0.0), c + egui::vec2(7.0, 0.0)], s);
            painter.line_segment([c - egui::vec2(0.0, 7.0), c + egui::vec2(0.0, 7.0)], s);
        }

        // Ergebnis: gemessene Achsen
        let mut result_txt = None;
        if let Some((e, n)) = snap.axes {
            let (el, nl) = (e.0.hypot(e.1), n.0.hypot(n.1));
            if el > 1e-3 && nl > 1e-3 {
                for (v, col, lbl) in [(e, COL_RA, t("E", "O")), (n, COL_DEC, "N")] {
                    let tip = to_screen(snap.center.0 + v.0 as f32, snap.center.1 + v.1 as f32);
                    painter.arrow(start, tip - start, egui::Stroke::new(2.0, col));
                    painter.text(
                        tip + (tip - start).normalized() * 9.0,
                        egui::Align2::CENTER_CENTER,
                        lbl,
                        egui::FontId::proportional(12.0),
                        col,
                    );
                }
                let angle = e.1.atan2(e.0).to_degrees().rem_euclid(360.0);
                let cos = ((e.0 * n.0 + e.1 * n.1) / (el * nl)).clamp(-1.0, 1.0);
                let ortho = (cos.acos().to_degrees() - 90.0).abs();
                result_txt = Some(l10n!(
                    "Angle {angle:.1}° | deviation from right angle {ortho:.1}°",
                    "Winkel {angle:.1}° | Abweichung vom rechten Winkel {ortho:.1}°",
                    angle = angle,
                    ortho = ortho,
                ));
            }
        }

        // Textzeilen
        if let Some(txt) = result_txt {
            ui.small(txt);
        } else if let Some(last) = snap.trail.last() {
            let dist = last.x.hypot(last.y);
            ui.small(l10n!(
                "{}: {dist:.1} px from start (target {target_px:.0} px)",
                "{}: {dist:.1} px vom Start (Ziel {target_px:.0} px)",
                seg_label(last.seg),
                dist = dist,
                target_px = target_px,
            ));
        }
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(COL_RA, "● RA");
            ui.colored_label(COL_DEC, "● DEC");
            ui.colored_label(COL_CLEAR, t("● backlash", "● Spiel"));
            ui.colored_label(COL_GUIDE, t("○ target  - - expected DEC", "○ Ziel  - - erwartete DEC"));
        });
    }
}
