use crate::orchestrator::fusion::GuideMeasurement;
use crate::ui::i18n::t;
use eframe::egui::{self, Color32, FontId, Pos2, Rect, Shape, Stroke, Vec2};
use std::collections::VecDeque;

const MAX_BUFFER: usize = 300;

// Moderne PHD2-inspirierte Dark-Mode-Palette
const COL_BG: Color32 = Color32::from_rgb(17, 20, 27);
const COL_GRID: Color32 = Color32::from_rgb(38, 44, 58);
const COL_ZERO: Color32 = Color32::from_rgb(86, 98, 122);
const COL_RA: Color32 = Color32::from_rgb(97, 175, 239);      // Klassisches PHD2-RA-Blau (modern)
const COL_DEC: Color32 = Color32::from_rgb(224, 108, 117);    // Klassisches PHD2-DEC-Rot (modern)
const COL_SIGMA_FILL: Color32 = Color32::from_rgba_premultiplied(136, 192, 208, 22);
const COL_SIGMA_LINE: Color32 = Color32::from_rgba_premultiplied(136, 192, 208, 95);
const COL_TEXT_DIM: Color32 = Color32::from_rgb(154, 165, 184);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum YScale {
    Arc1,
    Arc2,
    Arc4,
    Auto,
}

pub struct GuidingGraphPanel {
    history: VecDeque<GuideMeasurement>,
    pub y_scale: YScale,
    pub window_len: usize,
    pub show_sigma_band: bool,
    pub show_pulses: bool,
}

impl GuidingGraphPanel {
    pub fn new() -> Self {
        Self {
            history: VecDeque::with_capacity(MAX_BUFFER),
            y_scale: YScale::Arc2,
            window_len: 100,
            show_sigma_band: false,
            show_pulses: true,
        }
    }

    pub fn push(&mut self, m: GuideMeasurement) {
        if self.history.len() >= MAX_BUFFER {
            self.history.pop_front();
        }
        self.history.push_back(m);
    }

    pub fn clear(&mut self) {
        self.history.clear();
    }

    /// Heap des Verlaufspuffers in Bytes.
    pub fn heap_bytes(&self) -> u64 {
        crate::memstat::deque_bytes(&self.history)
    }

    fn compute_rms(&self) -> (f32, f32, f32, f32) {
        let n = self.history.len().min(self.window_len);
        if n == 0 {
            return (0.0, 0.0, 0.0, 0.0);
        }
        let slice = self.history.iter().rev().take(n);
        let mut s_ra = 0.0_f32;
        let mut s_dec = 0.0_f32;
        let mut s_sig = 0.0_f32;
        for m in slice {
            s_ra += m.ra_arcsec * m.ra_arcsec;
            s_dec += m.dec_arcsec * m.dec_arcsec;
            s_sig += m.sigma_ra_arcsec.hypot(m.sigma_dec_arcsec);
        }
        let nf = n as f32;
        let rms_ra = (s_ra / nf).sqrt();
        let rms_dec = (s_dec / nf).sqrt();
        let rms_tot = rms_ra.hypot(rms_dec);
        let avg_sig = s_sig / nf;
        (rms_ra, rms_dec, rms_tot, avg_sig)
    }

    pub fn show(&mut self, ui: &mut egui::Ui, guide_rate_arcsec_s: f32, guide_rate_dec_arcsec_s: f32) {
        let (rms_ra, rms_dec, rms_tot, avg_sig) = self.compute_rms();
        let latest = self.history.back().copied();

        // 1) Kopfzeile: RMS-Pillen & PHD2-Steuerelemente
        ui.horizontal(|ui| {
            ui.strong(t("Guiding", "Guiding"));
            ui.separator();

            rms_badge(ui, "RA RMS", &format!("{rms_ra:.2}\""), COL_RA);
            rms_badge(ui, "DEC RMS", &format!("{rms_dec:.2}\""), COL_DEC);
            rms_badge(
                ui,
                t("TOTAL", "TOTAL"),
                &format!("{rms_tot:.2}\""),
                Color32::from_rgb(163, 190, 140),
            );
            // Unsicherheit des Netzes: nur zusammen mit dem σ-Band (Standard aus)
            if self.show_sigma_band {
                rms_badge(
                    ui,
                    "Argus σ",
                    &format!("±{avg_sig:.2}\""),
                    Color32::from_rgb(235, 203, 139),
                );
            }

            if let Some(m) = latest {
                ui.separator();
                ui.colored_label(
                    COL_TEXT_DIM,
                    format!(
                        "{}/{}★ | {:.2} ms",
                        m.used_slots, m.total_slots, m.infer_ms
                    ),
                );
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button(t("Reset", "Zurücksetzen")).clicked() {
                    self.clear();
                }
                ui.checkbox(&mut self.show_pulses, t("Pulses", "Pulse"));
                ui.checkbox(&mut self.show_sigma_band, t("±1σ Band", "±1σ-Band"))
                    .on_hover_text(t(
                        "Shows how certain the neural network is about each star position: a band around the curve, the 'Argus σ' value and a circle in the target view. Wide band = uncertain measurement (e.g. clouds, poor seeing).",
                        "Zeigt, wie sicher sich das neuronale Netz bei den Sternpositionen ist: ein Band um die Kurve, den Wert 'Argus σ' und einen Kreis in der Zielansicht. Breites Band = unsichere Messung (z. B. Wolken, schlechtes Seeing).",
                    ));
                ui.separator();

                for (lbl, len) in [("200", 200usize), ("100", 100), ("50", 50)] {
                    ui.selectable_value(&mut self.window_len, len, lbl);
                }
                ui.colored_label(COL_TEXT_DIM, "x:");

                ui.separator();
                for (lbl, sc) in [
                    (t("Auto", "Auto"), YScale::Auto),
                    ("±4\"", YScale::Arc4),
                    ("±2\"", YScale::Arc2),
                    ("±1\"", YScale::Arc1),
                ] {
                    ui.selectable_value(&mut self.y_scale, sc, lbl);
                }
                ui.colored_label(COL_TEXT_DIM, "y:");
            });
        });

        ui.add_space(4.0);

        // 2) Hauptfläche: Links PHD2-Zeitverlauf, rechts modernes Bullseye
        let avail = ui.available_size();
        let bullseye_w = (avail.y.min(210.0)).max(130.0);
        let graph_w = (avail.x - bullseye_w - 10.0).max(200.0);
        let h = avail.y.max(110.0);

        ui.horizontal(|ui| {
            self.draw_time_series(ui, Vec2::new(graph_w, h), guide_rate_arcsec_s, guide_rate_dec_arcsec_s);
            ui.add_space(6.0);
            self.draw_bullseye(ui, Vec2::new(bullseye_w, h));
        });
    }

    fn effective_y_limit(&self) -> f32 {
        match self.y_scale {
            YScale::Arc1 => 1.0,
            YScale::Arc2 => 2.0,
            YScale::Arc4 => 4.0,
            YScale::Auto => {
                let max_v = self
                    .history
                    .iter()
                    .rev()
                    .take(self.window_len)
                    .map(|m| m.ra_arcsec.abs().max(m.dec_arcsec.abs()))
                    .fold(0.8_f32, f32::max);
                (max_v * 1.25).clamp(0.8, 10.0)
            }
        }
    }

    fn draw_time_series(
        &self,
        ui: &mut egui::Ui,
        size: Vec2,
        guide_rate_arcsec_s: f32,
        guide_rate_dec_arcsec_s: f32,
    ) {
        let (rect, _resp) = ui.allocate_exact_size(size, egui::Sense::hover());
        let painter = ui.painter_at(rect);

        // Moderner abgerundeter dunkler Hintergrund
        painter.rect_filled(rect, 6.0, COL_BG);
        painter.rect_stroke(
            rect,
            6.0,
            Stroke::new(1.0, COL_GRID),
            egui::StrokeKind::Inside,
        );

        let pad_l = 42.0;
        let pad_r = 10.0;
        let pad_tb = 10.0;
        let plot = Rect::from_min_max(
            Pos2::new(rect.min.x + pad_l, rect.min.y + pad_tb),
            Pos2::new(rect.max.x - pad_r, rect.max.y - pad_tb),
        );

        let y_lim = self.effective_y_limit();
        let val_to_y = |v: f32| -> f32 {
            let norm = (v / y_lim).clamp(-1.05, 1.05);
            plot.center().y - norm * (plot.height() * 0.5)
        };

        // Horizontale Gitterlinien (+y_lim, +y_lim/2, 0, -y_lim/2, -y_lim)
        let ticks = [y_lim, y_lim * 0.5, 0.0, -y_lim * 0.5, -y_lim];
        for &tv in &ticks {
            let y = val_to_y(tv);
            let stroke = if tv == 0.0 {
                Stroke::new(1.2, COL_ZERO)
            } else {
                Stroke::new(0.8, COL_GRID)
            };
            painter.line_segment([Pos2::new(plot.min.x, y), Pos2::new(plot.max.x, y)], stroke);
            painter.text(
                Pos2::new(plot.min.x - 5.0, y),
                egui::Align2::RIGHT_CENTER,
                format!("{tv:+.1}\""),
                FontId::monospace(10.0),
                COL_TEXT_DIM,
            );
        }

        // Vertikale Gitterlinien (alle 20 Frames)
        let n_slots = self.window_len.max(10);
        let step_x = plot.width() / (n_slots - 1) as f32;
        for i in (0..n_slots).step_by(20) {
            let x = plot.min.x + i as f32 * step_x;
            painter.line_segment(
                [Pos2::new(x, plot.min.y), Pos2::new(x, plot.max.y)],
                Stroke::new(0.6, COL_GRID),
            );
        }

        let visible: Vec<&GuideMeasurement> = {
            let skip = self.history.len().saturating_sub(n_slots);
            self.history.iter().skip(skip).collect()
        };

        if visible.is_empty() {
            painter.text(
                plot.center(),
                egui::Align2::CENTER_CENTER,
                t(
                    "Waiting for guiding start (click 'Start Guiding' on the left)...",
                    "Warte auf Guiding-Start (links 'Guiding starten' klicken)...",
                ),
                FontId::proportional(12.0),
                COL_TEXT_DIM,
            );
            return;
        }

        // Optional: ±1σ ArgusNet Unsicherheitsband um die Null-Linie
        if self.show_sigma_band && visible.len() >= 2 {
            let mut upper = Vec::with_capacity(visible.len());
            let mut lower = Vec::with_capacity(visible.len());
            for (i, m) in visible.iter().enumerate() {
                let x = plot.min.x + i as f32 * step_x;
                let s = m.sigma_ra_arcsec.hypot(m.sigma_dec_arcsec);
                upper.push(Pos2::new(x, val_to_y(s)));
                lower.push(Pos2::new(x, val_to_y(-s)));
            }
            for i in 0..(upper.len() - 1) {
                let poly = vec![upper[i], upper[i + 1], lower[i + 1], lower[i]];
                painter.add(Shape::convex_polygon(poly, COL_SIGMA_FILL, Stroke::NONE));
            }
            painter.add(Shape::line(upper, Stroke::new(1.0, COL_SIGMA_LINE)));
            painter.add(Shape::line(lower, Stroke::new(1.0, COL_SIGMA_LINE)));
        }

        // Klassische PHD2-Korrekturbalken (skaliert in Bogensekunden)
        if self.show_pulses {
            let y0 = val_to_y(0.0);
            let bar_w = (step_x * 0.28).clamp(2.0, 5.0);
            let col_p_ra = Color32::from_rgba_unmultiplied(97, 175, 239, 135);
            let col_p_dec = Color32::from_rgba_unmultiplied(224, 108, 117, 135);

            for (i, m) in visible.iter().enumerate() {
                let x = plot.min.x + i as f32 * step_x;
                if m.pulse_ra_ms != 0 {
                    let p_arc = (m.pulse_ra_ms as f32 / 1000.0) * guide_rate_arcsec_s;
                    let y1 = val_to_y(p_arc);
                    let r = Rect::from_min_max(
                        Pos2::new(x - bar_w, y0.min(y1)),
                        Pos2::new(x, y0.max(y1)),
                    );
                    painter.rect_filled(r, 1.0, col_p_ra);
                }
                if m.pulse_dec_ms != 0 {
                    let p_arc = (m.pulse_dec_ms as f32 / 1000.0) * guide_rate_dec_arcsec_s;
                    let y1 = val_to_y(p_arc);
                    let r = Rect::from_min_max(
                        Pos2::new(x, y0.min(y1)),
                        Pos2::new(x + bar_w, y0.max(y1)),
                    );
                    painter.rect_filled(r, 1.0, col_p_dec);
                }
            }
        }

        // RA- und DEC-Kurven zeichnen
        let mut pts_ra = Vec::with_capacity(visible.len());
        let mut pts_dec = Vec::with_capacity(visible.len());
        for (i, m) in visible.iter().enumerate() {
            let x = plot.min.x + i as f32 * step_x;
            pts_ra.push(Pos2::new(x, val_to_y(m.ra_arcsec)));
            pts_dec.push(Pos2::new(x, val_to_y(m.dec_arcsec)));
        }

        if pts_ra.len() >= 2 {
            painter.add(Shape::line(pts_ra.clone(), Stroke::new(2.0, COL_RA)));
            painter.add(Shape::line(pts_dec.clone(), Stroke::new(2.0, COL_DEC)));
        }

        // Aktuellster Messpunkt hervorgehoben
        if let (Some(&last_ra), Some(&last_dec)) = (pts_ra.last(), pts_dec.last()) {
            painter.circle_filled(last_ra, 3.2, COL_RA);
            painter.circle_filled(last_dec, 3.2, COL_DEC);
        }
    }

    fn draw_bullseye(&self, ui: &mut egui::Ui, size: Vec2) {
        let (rect, _resp) = ui.allocate_exact_size(size, egui::Sense::hover());
        let painter = ui.painter_at(rect);

        painter.rect_filled(rect, 6.0, COL_BG);
        painter.rect_stroke(
            rect,
            6.0,
            Stroke::new(1.0, COL_GRID),
            egui::StrokeKind::Inside,
        );

        let center = rect.center();
        let radius = (rect.width().min(rect.height()) * 0.44).max(20.0);
        let max_arcsec = self.effective_y_limit();

        // Konzentrische Ringe (50% und 100% der Skala)
        painter.circle_stroke(center, radius, Stroke::new(1.0, COL_GRID));
        painter.circle_stroke(center, radius * 0.5, Stroke::new(0.8, COL_GRID));
        painter.line_segment(
            [
                Pos2::new(center.x - radius, center.y),
                Pos2::new(center.x + radius, center.y),
            ],
            Stroke::new(0.8, COL_ZERO),
        );
        painter.line_segment(
            [
                Pos2::new(center.x, center.y - radius),
                Pos2::new(center.x, center.y + radius),
            ],
            Stroke::new(0.8, COL_ZERO),
        );

        painter.text(
            Pos2::new(rect.min.x + 6.0, rect.min.y + 4.0),
            egui::Align2::LEFT_TOP,
            format!("{} ±{max_arcsec:.1}\"", t("Target", "Ziel")),
            FontId::monospace(9.5),
            COL_TEXT_DIM,
        );

        // Letzte 40 Positionen als verblendender Scatter-Plot
        let recent: Vec<&GuideMeasurement> = self.history.iter().rev().take(40).collect();
        let total = recent.len().max(1) as f32;
        for (rev_idx, m) in recent.iter().enumerate().rev() {
            let age_frac = 1.0 - (rev_idx as f32 / total); // 0 = alt, 1 = neu
            let px = center.x + (m.ra_arcsec / max_arcsec).clamp(-1.0, 1.0) * radius;
            let py = center.y - (m.dec_arcsec / max_arcsec).clamp(-1.0, 1.0) * radius;
            let alpha = (35.0 + age_frac * 210.0) as u8;
            let col = if rev_idx == 0 {
                Color32::from_rgb(136, 192, 208)
            } else {
                Color32::from_rgba_unmultiplied(163, 190, 140, alpha)
            };
            let dot_r = if rev_idx == 0 { 3.2 } else { 2.0 };
            painter.circle_filled(Pos2::new(px, py), dot_r, col);
        }

        // Live 2σ-Kreis um den neuesten Punkt (gehört zur σ-Anzeige)
        if let Some(last) = self.history.back().filter(|_| self.show_sigma_band) {
            let px = center.x + (last.ra_arcsec / max_arcsec).clamp(-1.0, 1.0) * radius;
            let py = center.y - (last.dec_arcsec / max_arcsec).clamp(-1.0, 1.0) * radius;
            let sig_r = (last.sigma_ra_arcsec.hypot(last.sigma_dec_arcsec) * 2.0 / max_arcsec)
                * radius;
            painter.circle_stroke(
                Pos2::new(px, py),
                sig_r.clamp(3.0, radius),
                Stroke::new(1.2, Color32::from_rgb(235, 203, 139)),
            );
        }
    }
}

fn rms_badge(ui: &mut egui::Ui, label: &str, value: &str, accent: Color32) {
    egui::Frame::new()
        .fill(Color32::from_rgb(26, 30, 41))
        .stroke(Stroke::new(1.0, Color32::from_rgb(46, 52, 68)))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.colored_label(COL_TEXT_DIM, egui::RichText::new(label).size(10.5));
                ui.colored_label(
                    accent,
                    egui::RichText::new(value).strong().monospace().size(11.5),
                );
            });
        });
}