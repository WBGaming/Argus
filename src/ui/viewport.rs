use crate::hardware::CameraFrame;
use crate::orchestrator::fusion::TrackSlot;
use crate::ui::i18n::{l10n, t};
use crate::vision::detector::DetectedStar;
use eframe::egui;
use rayon::prelude::*;

#[derive(Debug, Clone, Copy)]
pub enum ViewportClick {
    Left(f32, f32),
    Right(f32, f32),
}

/// STF-Standard für die Hintergrundhelligkeit nach dem Auto-Stretch.
pub const DEFAULT_STRETCH_TARGET_BG: f32 = 0.14;

pub struct LiveViewport {
    texture: Option<egui::TextureHandle>,
    frame_size: [usize; 2],
    pub auto_stretch: bool,
    /// Nur Anzeige: 3x3-Glättung vor dem Stretch (drückt Pixelrauschen, Sterne bleiben sichtbar)
    pub display_smooth: bool,
    /// Nur Anzeige: Zielhelligkeit des Himmelshintergrunds im Auto-Stretch (0.14 = STF-Standard)
    pub stretch_target_bg: f32,
    pub show_psf_preview: bool,
    /// Entwickler-Debug-Ansicht: KI-X-Ray (Stern-Mesh, Hive-Strahlen, Vektoren, σ-Ellipsen & ML-Labels)
    pub debug_ai_overlay: bool,
    psf_mean_tex: Option<egui::TextureHandle>,
    psf_std_tex: Option<egui::TextureHandle>,
    psf_meta: Option<(usize, usize, usize)>,
    zoom_tex: Option<egui::TextureHandle>,
    /// Anteil gesättigter Pixel (>=98.5% Max-ADU) im letzten Frame (0.0..=1.0)
    last_saturated_frac: f32,
    /// Normalisierter Median-Helligkeitswert des letzten Frames (0.0..=1.0)
    last_median_norm: f32,
    /// Zuletzt angezeigtes Bild, damit Anzeige-Regler (Helligkeit, Glättung, Stretch) sofort
    /// wirken und nicht erst mit dem nächsten Kamerabild
    last_frame: Option<CameraFrame>,
    /// Anzeige-Einstellungen, mit denen die Textur zuletzt berechnet wurde
    rendered_settings: (bool, bool, f32),
}

impl LiveViewport {
    pub fn new() -> Self {
        Self {
            texture: None,
            frame_size: [0, 0],
            auto_stretch: true,
            display_smooth: true,
            stretch_target_bg: DEFAULT_STRETCH_TARGET_BG,
            show_psf_preview: true,
            debug_ai_overlay: false,
            psf_mean_tex: None,
            psf_std_tex: None,
            psf_meta: None,
            zoom_tex: None,
            last_saturated_frac: 0.0,
            last_median_norm: 0.0,
            last_frame: None,
            rendered_settings: (true, true, DEFAULT_STRETCH_TARGET_BG),
        }
    }

    /// (letztes Rohbild im RAM, Texturen in Bytes). Texturen liegen beim Grafiktreiber und werden
    /// mit 4 Byte pro Pixel (RGBA) gerechnet.
    pub fn memory_bytes(&self) -> (u64, u64) {
        let frame = self
            .last_frame
            .as_ref()
            .map(|f| crate::memstat::vec_bytes(&f.pixels))
            .unwrap_or(0);
        let tex = [&self.texture, &self.psf_mean_tex, &self.psf_std_tex, &self.zoom_tex]
            .into_iter()
            .flatten()
            .map(|t| {
                let [w, h] = t.resolution();
                (w * h * 4) as u64
            })
            .sum();
        (frame, tex)
    }

    fn display_settings(&self) -> (bool, bool, f32) {
        (self.auto_stretch, self.display_smooth, self.stretch_target_bg)
    }

    /// Rechnet die Anzeige aus dem letzten Bild neu, falls ein Anzeige-Regler verändert wurde.
    pub fn refresh_if_settings_changed(&mut self, ctx: &egui::Context) {
        if self.display_settings() == self.rendered_settings {
            return;
        }
        if let Some(frame) = self.last_frame.take() {
            self.render(ctx, &frame);
            self.last_frame = Some(frame);
        } else {
            self.rendered_settings = self.display_settings();
        }
    }

    pub fn update_star_zoom(
        &mut self,
        ctx: &egui::Context,
        frame: &CameraFrame,
        cx: f32,
        cy: f32,
        crop_size: usize,
    ) {
        let p = crop_size.clamp(16, 48);
        let half = (p / 2) as isize;
        let x0 = cx.round() as isize - half;
        let y0 = cy.round() as isize - half;
        let w = frame.width as isize;
        let h = frame.height as isize;

        let mut vals = Vec::with_capacity(p * p);
        for dy in 0..p as isize {
            let yy = (y0 + dy).clamp(0, (h - 1).max(0)) as usize;
            let row = yy * frame.width;
            for dx in 0..p as isize {
                let xx = (x0 + dx).clamp(0, (w - 1).max(0)) as usize;
                vals.push(frame.pixels[row + xx] as f32);
            }
        }
        let img = build_heatmap_image(&vals, p, false);
        if let Some(tex) = &mut self.zoom_tex {
            tex.set(img, egui::TextureOptions::NEAREST);
        } else {
            self.zoom_tex = Some(ctx.load_texture(
                "argus_star_zoom",
                img,
                egui::TextureOptions::NEAREST,
            ));
        }
    }

    /// Live-Bild als Textur mit Bildgröße (px), z. B. für die Mini-Ansicht der Kalibrierung.
    pub fn live_texture(&self) -> Option<(egui::TextureId, [usize; 2])> {
        self.texture.as_ref().map(|t| (t.id(), self.frame_size))
    }

    pub fn zoom_texture(&self) -> Option<egui::TextureId> {
        self.zoom_tex.as_ref().map(|t| t.id())
    }

    pub fn psf_textures(&self) -> Option<(egui::TextureId, egui::TextureId, usize, usize, usize)> {
        let (slot_id, p, frames) = self.psf_meta?;
        let m = self.psf_mean_tex.as_ref()?.id();
        let s = self.psf_std_tex.as_ref()?.id();
        Some((m, s, slot_id, p, frames))
    }

    pub fn update_psf_preview(
        &mut self,
        ctx: &egui::Context,
        preview: Option<(usize, usize, usize, &[f32], &[f32])>,
    ) {
        let Some((slot_id, p, frames, mean, var)) = preview else {
            self.psf_meta = None;
            return;
        };
        if p == 0 || mean.len() != p * p || var.len() != p * p {
            self.psf_meta = None;
            return;
        }
        let mean_img = build_heatmap_image(mean, p, false);
        let std_vals: Vec<f32> = var.iter().map(|&v| v.max(0.0).sqrt()).collect();
        let std_img = build_heatmap_image(&std_vals, p, true);

        if let Some(tex) = &mut self.psf_mean_tex {
            tex.set(mean_img, egui::TextureOptions::NEAREST);
        } else {
            self.psf_mean_tex = Some(ctx.load_texture(
                "argus_psf_mean",
                mean_img,
                egui::TextureOptions::NEAREST,
            ));
        }
        if let Some(tex) = &mut self.psf_std_tex {
            tex.set(std_img, egui::TextureOptions::NEAREST);
        } else {
            self.psf_std_tex = Some(ctx.load_texture(
                "argus_psf_std",
                std_img,
                egui::TextureOptions::NEAREST,
            ));
        }
        self.psf_meta = Some((slot_id, p, frames));
    }

    pub fn update_frame(&mut self, ctx: &egui::Context, frame: &CameraFrame) {
        self.render(ctx, frame);
        // Kopie für sofortiges Neuzeichnen bei Regler-Änderung; vorhandenen Puffer wiederverwenden
        match &mut self.last_frame {
            Some(f) => f.clone_from(frame),
            None => self.last_frame = Some(frame.clone()),
        }
    }

    fn render(&mut self, ctx: &egui::Context, frame: &CameraFrame) {
        let (color_img, sat_frac, med_norm) =
            build_color_image(frame, self.auto_stretch, self.display_smooth, self.stretch_target_bg);
        self.rendered_settings = self.display_settings();
        self.frame_size = [frame.width, frame.height];
        self.last_saturated_frac = sat_frac;
        self.last_median_norm = med_norm;

        if let Some(tex) = &mut self.texture {
            tex.set(color_img, egui::TextureOptions::LINEAR);
        } else {
            self.texture = Some(ctx.load_texture(
                "argus_live_frame",
                color_img,
                egui::TextureOptions::LINEAR,
            ));
        }
    }

    /// Ob schon ein Kamerabild angezeigt werden kann.
    pub fn has_image(&self) -> bool {
        self.texture.is_some()
    }

    pub fn show(
        &self,
        ui: &mut egui::Ui,
        detected_stars: &[DetectedStar],
        tracked_slots: &[TrackSlot],
        patch_size: usize,
        selected_pos: Option<(f32, f32)>,
        scanning_active: bool,
        fused_delta_px: (f32, f32),
        drifters: &[(f32, f32, f32, f32, f32)],
        comet_overlay: Option<(f32, f32, f32, f32, bool)>,
    ) -> Option<ViewportClick> {
        let Some(tex) = &self.texture else {
            ui.centered_and_justified(|ui| {
                ui.label(t(
                    "No camera image yet — connect on the left and click 'Start Loop'.",
                    "Noch kein Kamerabild — links verbinden und 'Loop starten' klicken.",
                ));
            });
            return None;
        };

        let avail = ui.available_size();
        let img_w = self.frame_size[0].max(1) as f32;
        let img_h = self.frame_size[1].max(1) as f32;
        let scale = (avail.x / img_w).min(avail.y / img_h).max(0.05);
        let draw_size = egui::vec2(img_w * scale, img_h * scale);

        let (rect, resp) = ui.allocate_exact_size(draw_size, egui::Sense::click());
        let painter = ui.painter_at(rect);

        let mut click_ev = None;
        if resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let ix = ((pos.x - rect.min.x) / scale).clamp(0.0, img_w - 1.0);
                let iy = ((pos.y - rect.min.y) / scale).clamp(0.0, img_h - 1.0);
                click_ev = Some(ViewportClick::Left(ix, iy));
            }
        } else if resp.secondary_clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let ix = ((pos.x - rect.min.x) / scale).clamp(0.0, img_w - 1.0);
                let iy = ((pos.y - rect.min.y) / scale).clamp(0.0, img_h - 1.0);
                click_ev = Some(ViewportClick::Right(ix, iy));
            }
        }

        painter.image(
            tex.id(),
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );

        let half = (patch_size as f32 * 0.5) * scale;

        if !tracked_slots.is_empty() {
            // ==================================================================
            // ENTWICKLER-DEBUG: KI-X-RAY OVERLAY (MESH, HIVE-STRAHLEN, VEKTOREN, σ)
            // ==================================================================
            if self.debug_ai_overlay {
                draw_ai_xray_overlay(&painter, rect, scale, half, tracked_slots, fused_delta_px);
            } else {
                // Standard-Ansicht: Saubere ArgusNet-Slots (Cyan = aktiv, Rot = 3σ-Outlier)
                for slot in tracked_slots {
                    let cx = rect.min.x + slot.pred_x * scale;
                    let cy = rect.min.y + slot.pred_y * scale;
                    let box_rect = egui::Rect::from_center_size(
                        egui::pos2(rect.min.x + slot.roi_x * scale, rect.min.y + slot.roi_y * scale),
                        egui::vec2(half * 2.0, half * 2.0),
                    );
                    let col = if slot.gated_out {
                        egui::Color32::from_rgb(224, 108, 117)
                    } else {
                        egui::Color32::from_rgb(136, 192, 208)
                    };
                    painter.rect_stroke(
                        box_rect,
                        0.0,
                        egui::Stroke::new(1.4, col),
                        egui::StrokeKind::Outside,
                    );

                    // 2σ-Unsicherheitskreis um die ArgusNet-Vorhersage
                    let sig_r = (slot.sigma_x.hypot(slot.sigma_y) * 2.0 * scale).clamp(2.5, half);
                    painter.circle_stroke(
                        egui::pos2(cx, cy),
                        sig_r,
                        egui::Stroke::new(1.0, egui::Color32::from_rgb(235, 203, 139)),
                    );
                }
            }
        } else {
            // Ungelockte Vorschau der erkannten Kandidaten
            let stroke = egui::Stroke::new(1.1, egui::Color32::from_rgb(136, 192, 208));
            for (i, star) in detected_stars.iter().enumerate() {
                let cx = rect.min.x + star.x * scale;
                let cy = rect.min.y + star.y * scale;
                let box_rect = egui::Rect::from_center_size(
                    egui::pos2(cx, cy),
                    egui::vec2(half * 2.0, half * 2.0),
                );
                painter.rect_stroke(box_rect, 0.0, stroke, egui::StrokeKind::Outside);

                if i < 5 {
                    painter.text(
                        egui::pos2(box_rect.max.x + 3.0, box_rect.min.y),
                        egui::Align2::LEFT_TOP,
                        format!("#{} ({:.0})", i + 1, star.snr),
                        egui::FontId::monospace(10.0),
                        egui::Color32::from_rgb(163, 190, 140),
                    );
                }
            }
        }

        // Proaktiv erkannte bewegte Objekte / Kometen / Mesh-Drifter als leuchtendes oranges Dreieck △ markieren!
        for &(dx, dy, vx_px_s, vy_px_s, speed_as_min) in drifters {
            let p_scr = egui::pos2(rect.min.x + dx * scale, rect.min.y + dy * scale);
            let tr_r = (half * 1.25).max(13.0);
            draw_triangle(
                &painter,
                p_scr,
                tr_r,
                egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 165, 55)),
            );
            let v_len = vx_px_s.hypot(vy_px_s);
            if v_len > 1e-4 {
                let draw_len = (v_len * 60.0 * scale).clamp(18.0, 65.0);
                let end = egui::pos2(
                    p_scr.x + (vx_px_s / v_len) * draw_len,
                    p_scr.y + (vy_px_s / v_len) * draw_len,
                );
                draw_arrow(
                    &painter,
                    p_scr,
                    end,
                    egui::Stroke::new(1.6, egui::Color32::from_rgb(255, 185, 85)),
                );
            }
            let lbl = if speed_as_min > 0.5 {
                format!("△ DRIFT {:.0}\"/m", speed_as_min)
            } else {
                "△ DRIFT".into()
            };
            painter.text(
                egui::pos2(p_scr.x, p_scr.y + tr_r + 3.0),
                egui::Align2::CENTER_TOP,
                lbl,
                egui::FontId::monospace(9.5),
                egui::Color32::from_rgb(255, 190, 95),
            );
        }

        // Aktiver / eingemessener Kometen-Vektor (△ + Bewegungsvektor-Pfeil)
        if let Some((cx, cy, vx_px_s, vy_px_s, is_tracking)) = comet_overlay {
            let p_scr = egui::pos2(rect.min.x + cx * scale, rect.min.y + cy * scale);
            let col = if is_tracking {
                egui::Color32::from_rgb(100, 235, 185)
            } else {
                egui::Color32::from_rgb(255, 185, 65)
            };
            let tr_r = (half * 1.35).max(14.0);
            draw_triangle(&painter, p_scr, tr_r, egui::Stroke::new(2.2, col));
            let v_len = vx_px_s.hypot(vy_px_s);
            if v_len > 1e-4 {
                // Bewegungsvektor für die nächsten ~120s (oder mind. 28px für gute Sichtbarkeit)
                let draw_len = (v_len * 120.0 * scale).clamp(26.0, 95.0);
                let end = egui::pos2(
                    p_scr.x + (vx_px_s / v_len) * draw_len,
                    p_scr.y + (vy_px_s / v_len) * draw_len,
                );
                draw_arrow(&painter, p_scr, end, egui::Stroke::new(2.0, col));
            }
            painter.text(
                egui::pos2(p_scr.x, p_scr.y - tr_r - 12.0),
                egui::Align2::CENTER_TOP,
                if is_tracking {
                    t("☄ VECTOR LOCK", "☄ VEKTOR-LOCK")
                } else {
                    t("☄ MEASURING VECTOR...", "☄ MESSE VEKTOR...")
                },
                egui::FontId::monospace(9.5),
                col,
            );
        }

        // Markierung des aktuell inspizierten / gescannten Sterns
        if let Some((sx, sy)) = selected_pos {
            let p_screen = egui::pos2(rect.min.x + sx * scale, rect.min.y + sy * scale);
            let sel_col = if scanning_active {
                egui::Color32::from_rgb(255, 175, 75)
            } else {
                egui::Color32::from_rgb(235, 203, 139)
            };
            let r = (half * 1.35).max(12.0);
            painter.circle_stroke(p_screen, r, egui::Stroke::new(2.0, sel_col));
            let gap = (r * 0.45).max(4.0);
            let arm = r + 7.0;
            painter.line_segment(
                [egui::pos2(p_screen.x - arm, p_screen.y), egui::pos2(p_screen.x - gap, p_screen.y)],
                egui::Stroke::new(1.5, sel_col),
            );
            painter.line_segment(
                [egui::pos2(p_screen.x + gap, p_screen.y), egui::pos2(p_screen.x + arm, p_screen.y)],
                egui::Stroke::new(1.5, sel_col),
            );
            painter.line_segment(
                [egui::pos2(p_screen.x, p_screen.y - arm), egui::pos2(p_screen.x, p_screen.y - gap)],
                egui::Stroke::new(1.5, sel_col),
            );
            painter.line_segment(
                [egui::pos2(p_screen.x, p_screen.y + gap), egui::pos2(p_screen.x, p_screen.y + arm)],
                egui::Stroke::new(1.5, sel_col),
            );
        }

        // Warnhinweis bei überbelichtetem / gesättigtem Sensor (z.B. Tageslicht-Test ohne Kappe)
        if self.last_saturated_frac >= 0.25 || self.last_median_norm >= 0.88 {
            let pct = (self.last_saturated_frac * 100.0).round().clamp(0.0, 100.0);
            let warn_txt = l10n!(
                "⚠ Sensor saturated ({pct:.0}% clipped) — reduce exposure or gain",
                "⚠ Sensor überbelichtet ({pct:.0} % geclippt) — Belichtung oder Gain reduzieren",
                pct = pct,
            );
            let pill_w = 430.0_f32.min((rect.width() - 16.0).max(180.0));
            let pill_rect = egui::Rect::from_center_size(
                egui::pos2(rect.center().x, rect.min.y + 44.0),
                egui::vec2(pill_w, 24.0),
            );
            painter.rect_filled(
                pill_rect,
                5.0,
                egui::Color32::from_rgba_unmultiplied(45, 28, 10, 220),
            );
            painter.rect_stroke(
                pill_rect,
                5.0,
                egui::Stroke::new(1.0, egui::Color32::from_rgb(235, 180, 75)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                pill_rect.center(),
                egui::Align2::CENTER_CENTER,
                warn_txt,
                egui::FontId::proportional(11.5),
                egui::Color32::from_rgb(255, 215, 120),
            );
        }

        // Dezenter Bedienhinweis oben links
        painter.rect_filled(
            egui::Rect::from_min_size(egui::pos2(rect.min.x + 8.0, rect.min.y + 8.0), egui::vec2(355.0, 20.0)),
            4.0,
            egui::Color32::from_rgba_unmultiplied(15, 19, 27, 175),
        );
        painter.text(
            egui::pos2(rect.min.x + 14.0, rect.min.y + 18.0),
            egui::Align2::LEFT_CENTER,
            t(
                "🖱 Left-click: Star Info & Zoom  |  Right-click: Scan / Swarm ±",
                "🖱 Linksklick: Stern-Info & Zoom  |  Rechtsklick: Scannen / Schwarm ±",
            ),
            egui::FontId::proportional(11.0),
            egui::Color32::from_rgb(185, 200, 220),
        );

        // Live 2D-PSF- & Seeing-Varianzkarten-Overlay (für Argus V4.1 / V4.2)
        if self.show_psf_preview && rect.width() > 250.0 && rect.height() > 170.0 {
            if let (Some((slot_id, p, frames)), Some(t_mean), Some(t_std)) =
                (self.psf_meta, &self.psf_mean_tex, &self.psf_std_tex)
            {
                let tile = 84.0_f32;
                let pad = 8.0_f32;
                let gap = 8.0_f32;
                let card_w = pad * 2.0 + tile * 2.0 + gap;
                let card_h = pad * 2.0 + 18.0 + tile + 14.0;
                let card_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.max.x - card_w - 10.0, rect.max.y - card_h - 10.0),
                    egui::vec2(card_w, card_h),
                );
                painter.rect_filled(
                    card_rect,
                    6.0,
                    egui::Color32::from_rgba_unmultiplied(18, 22, 30, 215),
                );
                painter.rect_stroke(
                    card_rect,
                    6.0,
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(90, 130, 165)),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    egui::pos2(card_rect.min.x + pad, card_rect.min.y + pad - 1.0),
                    egui::Align2::LEFT_TOP,
                    l10n!(
                        "🗺 2D Seeing Map (#{slot_id} · {frames} fr.)",
                        "🗺 2D-Seeing-Karte (#{slot_id} · {frames} Fr.)",
                        slot_id = slot_id,
                        frames = frames,
                    ),
                    egui::FontId::proportional(11.0),
                    egui::Color32::from_rgb(200, 220, 240),
                );

                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                let r_mean = egui::Rect::from_min_size(
                    egui::pos2(card_rect.min.x + pad, card_rect.min.y + pad + 18.0),
                    egui::vec2(tile, tile),
                );
                let r_std = egui::Rect::from_min_size(
                    egui::pos2(r_mean.max.x + gap, r_mean.min.y),
                    egui::vec2(tile, tile),
                );

                painter.image(t_mean.id(), r_mean, uv, egui::Color32::WHITE);
                painter.image(t_std.id(), r_std, uv, egui::Color32::WHITE);

                let cross_col = egui::Color32::from_rgba_unmultiplied(255, 255, 255, 70);
                for tr in [r_mean, r_std] {
                    painter.rect_stroke(
                        tr,
                        0.0,
                        egui::Stroke::new(1.0, egui::Color32::from_rgb(70, 80, 95)),
                        egui::StrokeKind::Outside,
                    );
                    let c = tr.center();
                    painter.line_segment(
                        [egui::pos2(tr.min.x, c.y), egui::pos2(tr.max.x, c.y)],
                        egui::Stroke::new(0.7, cross_col),
                    );
                    painter.line_segment(
                        [egui::pos2(c.x, tr.min.y), egui::pos2(c.x, tr.max.y)],
                        egui::Stroke::new(0.7, cross_col),
                    );
                }

                painter.text(
                    egui::pos2(r_mean.center().x, r_mean.max.y + 2.0),
                    egui::Align2::CENTER_TOP,
                    format!("{} ({p}×{p})", t("Mean PSF", "PSF-Mittel")),
                    egui::FontId::monospace(9.5),
                    egui::Color32::from_rgb(136, 192, 208),
                );
                painter.text(
                    egui::pos2(r_std.center().x, r_std.max.y + 2.0),
                    egui::Align2::CENTER_TOP,
                    t("Seeing Variance σ", "Seeing-Varianz σ"),
                    egui::FontId::monospace(9.5),
                    egui::Color32::from_rgb(235, 203, 139),
                );
            }
        }

        click_ev
    }
}

/// Zeichnet die vollständige Entwickler-KI-X-Ray-Ansicht direkt über das Kamerabild:
/// - Räumliches Sternen-Mesh (k-Nearest-Neighbors, farbcodiert nach Mesh-Konsistenz)
/// - Hive-V2-Attention-Strahlen vom gewichteten Schwarm-Zentrum zu jedem Stern (Dicke ~ Gewicht)
/// - Anisotrope 1σ- & 2σ-Fehlerellipsen + Seeing-RMS-Ring + verstärkte Wackel-Vektoren (×18)
/// - Nackte ML-Daten-Labels direkt unter jedem Stern + Live-KI-HUD oben rechts
fn draw_ai_xray_overlay(
    painter: &egui::Painter,
    rect: egui::Rect,
    scale: f32,
    half: f32,
    slots: &[TrackSlot],
    fused_delta_px: (f32, f32),
) {
    let active_idx: Vec<usize> = slots
        .iter()
        .enumerate()
        .filter_map(|(i, s)| if !s.banned && !s.gated_out { Some(i) } else { None })
        .collect();

    // 1) Sternen-Mesh (k=2 nächste Nachbarn pro aktivem Stern) — zeigt das starre Sternfeld-Netz
    for &i in &active_idx {
        let si = &slots[i];
        let mut dists: Vec<(usize, f32)> = active_idx
            .iter()
            .copied()
            .filter(|&j| j != i)
            .map(|j| {
                let sj = &slots[j];
                (j, (si.pred_x - sj.pred_x).hypot(si.pred_y - sj.pred_y))
            })
            .collect();
        dists.sort_by(|a, b| a.1.total_cmp(&b.1));
        for &(j, _) in dists.iter().take(2) {
            if j < i {
                continue;
            }
            let sj = &slots[j];
            let p1 = egui::pos2(rect.min.x + si.pred_x * scale, rect.min.y + si.pred_y * scale);
            let p2 = egui::pos2(rect.min.x + sj.pred_x * scale, rect.min.y + sj.pred_y * scale);
            let max_mesh = si.mesh_offset_px.max(sj.mesh_offset_px);
            let col = if max_mesh > 0.6 {
                egui::Color32::from_rgba_unmultiplied(235, 110, 110, 120)
            } else if max_mesh > 0.25 {
                egui::Color32::from_rgba_unmultiplied(235, 203, 139, 95)
            } else {
                egui::Color32::from_rgba_unmultiplied(80, 210, 195, 75)
            };
            painter.line_segment([p1, p2], egui::Stroke::new(1.0, col));
        }
    }

    // 2) Gewichtetes Hive-Schwarm-Zentrum + Attention-Strahlen zu jedem Stern
    let (mut hub_x, mut hub_y, mut sum_w) = (0.0_f32, 0.0_f32, 0.0_f32);
    let mut max_w = 0.0_f32;
    let mut top_id = 0usize;
    let mut sum_sx = 0.0_f32;
    let mut sum_sy = 0.0_f32;
    for &i in &active_idx {
        let s = &slots[i];
        let w = s.hive_weight.max(0.001);
        hub_x += s.pred_x * w;
        hub_y += s.pred_y * w;
        sum_w += w;
        sum_sx += s.sigma_x;
        sum_sy += s.sigma_y;
        if s.hive_weight > max_w {
            max_w = s.hive_weight;
            top_id = s.id;
        }
    }
    if sum_w > 0.0 && active_idx.len() >= 2 {
        hub_x /= sum_w;
        hub_y /= sum_w;
        let hub_p = egui::pos2(rect.min.x + hub_x * scale, rect.min.y + hub_y * scale);

        for &i in &active_idx {
            let s = &slots[i];
            let sp = egui::pos2(rect.min.x + s.pred_x * scale, rect.min.y + s.pred_y * scale);
            let rel_w = (s.hive_weight / max_w.max(0.01)).clamp(0.1, 1.0);
            let alpha = (30.0 + rel_w * 115.0) as u8;
            let thick = 0.7 + rel_w * 1.9;
            painter.line_segment(
                [hub_p, sp],
                egui::Stroke::new(thick, egui::Color32::from_rgba_unmultiplied(198, 120, 221, alpha)),
            );
        }

        // Hive-Zentrum Raute + verstärkter Konsens-Bewegungsvektor (×28)
        let d = 6.0_f32;
        let diamond = vec![
            egui::pos2(hub_p.x, hub_p.y - d),
            egui::pos2(hub_p.x + d, hub_p.y),
            egui::pos2(hub_p.x, hub_p.y + d),
            egui::pos2(hub_p.x - d, hub_p.y),
        ];
        painter.add(egui::Shape::closed_line(
            diamond,
            egui::Stroke::new(1.8, egui::Color32::from_rgb(215, 140, 245)),
        ));
        let vec_end = egui::pos2(
            hub_p.x + fused_delta_px.0 * 28.0 * scale,
            hub_p.y + fused_delta_px.1 * 28.0 * scale,
        );
        draw_arrow(
            painter,
            hub_p,
            vec_end,
            egui::Stroke::new(2.2, egui::Color32::from_rgb(255, 110, 240)),
        );
    }

    // 3) Pro-Stern: Box, anisotrope 1σ/2σ-Ellipse, Seeing-Ring, Wackel-Vektor & nacktes ML-Label
    for slot in slots {
        let px = rect.min.x + slot.pred_x * scale;
        let py = rect.min.y + slot.pred_y * scale;
        let ax = rect.min.x + slot.anchor_x * scale;
        let ay = rect.min.y + slot.anchor_y * scale;
        let p_pred = egui::pos2(px, py);
        let p_anc = egui::pos2(ax, ay);

        let box_rect = egui::Rect::from_center_size(
            egui::pos2(rect.min.x + slot.roi_x * scale, rect.min.y + slot.roi_y * scale),
            egui::vec2(half * 2.0, half * 2.0),
        );

        let box_col = if slot.gated_out {
            egui::Color32::from_rgb(224, 108, 117)
        } else if slot.form_anomaly > 0.45 {
            egui::Color32::from_rgb(235, 170, 90)
        } else {
            let rel_w = (slot.hive_weight / max_w.max(0.01)).clamp(0.0, 1.0);
            egui::Color32::from_rgb(
                (90.0 + (1.0 - rel_w) * 60.0) as u8,
                (170.0 + rel_w * 70.0) as u8,
                (210.0 - rel_w * 50.0) as u8,
            )
        };
        painter.rect_stroke(
            box_rect,
            0.0,
            egui::Stroke::new(if slot.gated_out { 1.6 } else { 1.2 }, box_col),
            egui::StrokeKind::Outside,
        );

        // Anisotrope 1σ- (inner) & 2σ- (outer) Fehlerellipsen direkt aus CNN (sigma_x, sigma_y)
        let rx1 = (slot.sigma_x * 6.0 * scale).clamp(2.5, half * 1.4);
        let ry1 = (slot.sigma_y * 6.0 * scale).clamp(2.5, half * 1.4);
        draw_ellipse(
            painter,
            p_pred,
            rx1,
            ry1,
            egui::Stroke::new(1.1, egui::Color32::from_rgba_unmultiplied(163, 190, 140, 210)),
        );
        draw_ellipse(
            painter,
            p_pred,
            (rx1 * 2.0).min(half * 2.0),
            (ry1 * 2.0).min(half * 2.0),
            egui::Stroke::new(0.9, egui::Color32::from_rgba_unmultiplied(235, 203, 139, 155)),
        );

        // Lokaler Seeing-RMS-Ring (wie stark dieser Stern im Seeing tanzt)
        let see_r = (slot.seeing_rms_px * 6.0 * scale).clamp(2.0, half * 1.6);
        painter.circle_stroke(
            p_anc,
            see_r,
            egui::Stroke::new(0.8, egui::Color32::from_rgba_unmultiplied(136, 192, 208, 120)),
        );

        // Live-Wackel-Vektor (Anchor -> Pred, ×18 verstärkt)
        let dx_px = slot.pred_x - slot.anchor_x;
        let dy_px = slot.pred_y - slot.anchor_y;
        let v_end = egui::pos2(
            p_anc.x + (dx_px * 18.0 * scale).clamp(-45.0, 45.0),
            p_anc.y + (dy_px * 18.0 * scale).clamp(-45.0, 45.0),
        );
        let v_col = if slot.gated_out {
            egui::Color32::from_rgb(245, 95, 105)
        } else {
            egui::Color32::from_rgb(100, 240, 220)
        };
        draw_arrow(painter, p_anc, v_end, egui::Stroke::new(1.5, v_col));

        // Nacktes ML-Daten-Label direkt unter dem Stern
        let line1 = if slot.gated_out {
            format!("⛔ #{} GATED (W:0%)", slot.id)
        } else {
            format!(
                "#{} W:{:.0}% σ:{:.2}/{:.2}",
                slot.id,
                slot.hive_weight * 100.0,
                slot.sigma_x,
                slot.sigma_y
            )
        };
        let line2 = format!(
            "Δ{:+.2},{:+.2} S:{:.2} M:{:.2}",
            dx_px, dy_px, slot.seeing_rms_px, slot.mesh_offset_px
        );
        let tag_pos = egui::pos2(box_rect.center().x, box_rect.max.y + 2.0);
        let tag_rect = egui::Rect::from_center_size(
            egui::pos2(tag_pos.x, tag_pos.y + 11.0),
            egui::vec2(126.0, 22.0),
        );
        painter.rect_filled(
            tag_rect,
            3.0,
            egui::Color32::from_rgba_unmultiplied(12, 16, 24, 195),
        );
        painter.text(
            egui::pos2(tag_rect.min.x + 3.0, tag_rect.min.y + 1.0),
            egui::Align2::LEFT_TOP,
            line1,
            egui::FontId::monospace(8.5),
            if slot.gated_out {
                egui::Color32::from_rgb(245, 115, 120)
            } else {
                egui::Color32::from_rgb(215, 235, 245)
            },
        );
        painter.text(
            egui::pos2(tag_rect.min.x + 3.0, tag_rect.min.y + 11.0),
            egui::Align2::LEFT_TOP,
            line2,
            egui::FontId::monospace(8.0),
            egui::Color32::from_rgb(155, 180, 200),
        );
    }

    // 4) Live KI-X-Ray HUD oben rechts im Viewport
    if rect.width() > 380.0 && rect.height() > 160.0 {
        let n_act = active_idx.len();
        let n_tot = slots.len();
        let n_gated = n_tot.saturating_sub(n_act);
        let avg_sx = if n_act > 0 { sum_sx / n_act as f32 } else { 0.0 };
        let avg_sy = if n_act > 0 { sum_sy / n_act as f32 } else { 0.0 };
        let hud_rect = egui::Rect::from_min_size(
            egui::pos2(rect.max.x - 255.0, rect.min.y + 8.0),
            egui::vec2(247.0, 84.0),
        );
        painter.rect_filled(
            hud_rect,
            5.0,
            egui::Color32::from_rgba_unmultiplied(14, 18, 28, 215),
        );
        painter.rect_stroke(
            hud_rect,
            5.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(180, 120, 220)),
            egui::StrokeKind::Inside,
        );
        painter.text(
            egui::pos2(hud_rect.min.x + 8.0, hud_rect.min.y + 6.0),
            egui::Align2::LEFT_TOP,
            t("🧠 AI X-RAY (DEVELOPER MODE)", "🧠 KI-X-RAY (ENTWICKLER-MODUS)"),
            egui::FontId::monospace(10.0),
            egui::Color32::from_rgb(215, 150, 245),
        );
        painter.text(
            egui::pos2(hud_rect.min.x + 8.0, hud_rect.min.y + 21.0),
            egui::Align2::LEFT_TOP,
            l10n!(
                "Slots: {n_act}/{n_tot} active ({n_gated} gated)\nAvg CNN σ: {avg_sx:.3} / {avg_sy:.3} px\nHive Consensus: Δ({:+.2}, {:+.2}) px\nTop Weight: #{top_id} ({:.0}%)",
                "Slots: {n_act}/{n_tot} aktiv ({n_gated} gated)\nØ CNN σ: {avg_sx:.3} / {avg_sy:.3} px\nHive Konsens: Δ({:+.2}, {:+.2}) px\nTop-Gewicht: #{top_id} ({:.0}%)",
                fused_delta_px.0,
                fused_delta_px.1,
                max_w * 100.0,
                n_act = n_act,
                n_tot = n_tot,
                n_gated = n_gated,
                avg_sx = avg_sx,
                avg_sy = avg_sy,
                top_id = top_id,
            ),
            egui::FontId::monospace(9.5),
            egui::Color32::from_rgb(205, 220, 235),
        );
        painter.text(
            egui::pos2(hud_rect.min.x + 8.0, hud_rect.max.y - 12.0),
            egui::Align2::LEFT_TOP,
            t(
                "━Mesh  ━Hive  →Δ×18  ◯1σ/2σ  ⛔Outlier",
                "━Gitter  ━Hive  →Δ×18  ◯1σ/2σ  ⛔Ausreißer",
            ),
            egui::FontId::monospace(8.0),
            egui::Color32::from_rgb(140, 165, 190),
        );
    }
}

fn draw_triangle(painter: &egui::Painter, center: egui::Pos2, r: f32, stroke: egui::Stroke) {
    let pts = vec![
        egui::pos2(center.x, center.y - r),
        egui::pos2(center.x + r * 0.866, center.y + r * 0.55),
        egui::pos2(center.x - r * 0.866, center.y + r * 0.55),
    ];
    painter.add(egui::Shape::closed_line(pts, stroke));
}

fn draw_ellipse(
    painter: &egui::Painter,
    center: egui::Pos2,
    rx: f32,
    ry: f32,
    stroke: egui::Stroke,
) {
    const N: usize = 20;
    let mut pts = Vec::with_capacity(N);
    for i in 0..N {
        let a = (i as f32 / N as f32) * std::f32::consts::TAU;
        pts.push(egui::pos2(center.x + rx * a.cos(), center.y + ry * a.sin()));
    }
    painter.add(egui::Shape::closed_line(pts, stroke));
}

fn draw_arrow(painter: &egui::Painter, from: egui::Pos2, to: egui::Pos2, stroke: egui::Stroke) {
    let dx = to.x - from.x;
    let dy = to.y - from.y;
    let len = dx.hypot(dy);
    if len < 1.5 {
        return;
    }
    painter.line_segment([from, to], stroke);
    let ux = dx / len;
    let uy = dy / len;
    let head = (len * 0.35).clamp(3.0, 6.5);
    let left = egui::pos2(
        to.x - head * (ux * 0.8 + uy * 0.5),
        to.y - head * (uy * 0.8 - ux * 0.5),
    );
    let right = egui::pos2(
        to.x - head * (ux * 0.8 - uy * 0.5),
        to.y - head * (uy * 0.8 + ux * 0.5),
    );
    painter.line_segment([to, left], stroke);
    painter.line_segment([to, right], stroke);
}

fn build_heatmap_image(vals: &[f32], p: usize, variance_palette: bool) -> egui::ColorImage {
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for &v in vals {
        if v.is_finite() {
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    if !lo.is_finite() || !hi.is_finite() || (hi - lo) < 1e-6 {
        lo = 0.0;
        hi = 1.0;
    } else if !variance_palette {
        lo = lo.max(0.0);
        if hi <= lo + 1e-5 {
            hi = lo + 1.0;
        }
    }
    let inv = 1.0 / (hi - lo);
    let mut pixels = Vec::with_capacity(p * p);
    for &v in vals {
        let t = ((v - lo) * inv).clamp(0.0, 1.0).powf(0.75);
        let col = if variance_palette {
            // Plasma/Amber-Palette für 2D-Seeing-Varianz (dunkelviolett -> magent -> orange -> hellgelb)
            let r = (20.0 + 235.0 * (t * 1.35).min(1.0)) as u8;
            let g = (14.0 + 220.0 * t.powf(1.45)) as u8;
            let b = (42.0 + 125.0 * (1.0 - (2.0 * t - 0.7).abs()).clamp(0.0, 1.0)) as u8;
            egui::Color32::from_rgb(r, g, b)
        } else {
            // Cyan/Gold-Astropalette für zentriertes 2D-PSF-Profil (tiefblau -> cyan -> weißgold)
            let r = (12.0 + 243.0 * t.powf(1.6)) as u8;
            let g = (22.0 + 228.0 * t.powf(0.95)) as u8;
            let b = (44.0 + 205.0 * (t * 1.25).min(1.0)) as u8;
            egui::Color32::from_rgb(r, g, b)
        };
        pixels.push(col);
    }
    egui::ColorImage::new([p, p], pixels)
}

/// Separierbare 3x3-Glättung [1 2 1] x [1 2 1] / 16, normiert auf 0..1 (nur für die Anzeige).
/// Senkt das Pixelrauschen etwa auf ein Drittel, während Sterne mit FWHM >= 2 px nur leicht
/// an Spitzenhelligkeit verlieren: im gestreckten Bild heben sie sich deutlich besser ab.
fn smooth_121(px: &[u16], w: usize, h: usize, inv_max: f32) -> Vec<f32> {
    let mut tmp = vec![0.0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let src = &px[y * w..(y + 1) * w];
        for x in 0..w {
            let l = src[x.saturating_sub(1)] as f32;
            let c = src[x] as f32;
            let r = src[(x + 1).min(w - 1)] as f32;
            row[x] = (l + 2.0 * c + r) * 0.25 * inv_max;
        }
    });
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let up = &tmp[y.saturating_sub(1) * w..][..w];
        let mid = &tmp[y * w..][..w];
        let dn = &tmp[(y + 1).min(h - 1) * w..][..w];
        for x in 0..w {
            row[x] = ((up[x] + 2.0 * mid[x] + dn[x]) * 0.25).clamp(0.0, 1.0);
        }
    });
    out
}

fn build_color_image(
    frame: &CameraFrame,
    auto_stretch: bool,
    smooth: bool,
    target_bg: f32,
) -> (egui::ColorImage, f32, f32) {
    let inv_max = 1.0 / (frame.max_adu.max(1) as f32);
    let (w, h) = (frame.width, frame.height);
    let smoothed = (smooth && auto_stretch && w >= 3 && h >= 3 && frame.pixels.len() == w * h)
        .then(|| smooth_121(&frame.pixels, w, h, inv_max));

    let mut s = Vec::with_capacity(frame.pixels.len() / 64 + 1);
    let mut sat_count = 0usize;
    for &px in frame.pixels.iter().step_by(64) {
        let v = (px as f32 * inv_max).clamp(0.0, 1.0);
        if v >= 0.985 {
            sat_count += 1;
        }
        s.push(v);
    }
    let sat_frac = if s.is_empty() {
        0.0
    } else {
        sat_count as f32 / s.len() as f32
    };
    s.sort_unstable_by(|a, b| a.total_cmp(b));
    let med = if s.is_empty() { 0.0 } else { s[s.len() / 2] };

    // Bei stark überbelichteten / komplett gesättigten Bildern (z.B. Tageslicht-Test ohne Kappe)
    // darf STF den Median (1.0 = Weiß) NICHT auf target_bg (0.14 = Dunkelgrau) herunterdrücken!
    let effective_stretch = auto_stretch && med < 0.85 && sat_frac < 0.45;

    let (c0, m) = if effective_stretch {
        // Stretch-Statistik aus dem Bild, das auch angezeigt wird (geglättet: kleineres Rauschen)
        let (smed, mut dev) = match &smoothed {
            Some(sm) => {
                let mut ss: Vec<f32> = sm.iter().step_by(64).copied().collect();
                ss.sort_unstable_by(|a, b| a.total_cmp(b));
                let smed = ss[ss.len() / 2];
                let dev: Vec<f32> = ss.iter().map(|&v| (v - smed).abs()).collect();
                (smed, dev)
            }
            None => (med, s.iter().map(|&v| (v - med).abs()).collect()),
        };
        dev.sort_unstable_by(|a, b| a.total_cmp(b));
        let mad = (dev[dev.len() / 2] * 1.4826).max(1e-4);

        let c0 = (smed - 2.5 * mad).clamp(0.0, 0.99);
        let ms = ((smed - c0) / (1.0 - c0).max(1e-6)).clamp(1e-4, 0.999);
        let target_bg = target_bg.clamp(0.02, 0.5);
        let m = ((ms * (target_bg - 1.0)) / (ms * (2.0 * target_bg - 1.0) - target_bg))
            .clamp(1e-4, 0.9999);
        (c0, m)
    } else {
        (0.0, 0.5)
    };

    let inv_range = 1.0 / (1.0 - c0).max(1e-6);
    let map = |norm: f32| -> egui::Color32 {
        let out = if effective_stretch {
            let x = ((norm - c0) * inv_range).clamp(0.0, 1.0);
            (((m - 1.0) * x) / ((2.0 * m - 1.0) * x - m)).clamp(0.0, 1.0)
        } else {
            norm
        };
        egui::Color32::from_gray((out * 255.0) as u8)
    };

    let pixels: Vec<egui::Color32> = match &smoothed {
        Some(sm) if effective_stretch => sm.par_iter().map(|&v| map(v)).collect(),
        _ => frame
            .pixels
            .par_iter()
            .map(|&px| map((px as f32 * inv_max).clamp(0.0, 1.0)))
            .collect(),
    };

    (
        egui::ColorImage::new([frame.width, frame.height], pixels),
        sat_frac,
        med,
    )
}