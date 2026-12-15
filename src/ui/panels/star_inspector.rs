//! Rechter Stern-Inspektor: Live-Zoom, PSF-Karte, Kandidaten-Scan, Kometen-Tracker, Boresight.

use crate::hardware::telescope::MountCmd;
use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use crate::ui::star_tracking::{CometPhase, CometVectorTracker, StarCandidateScan, StarVerdict};
use crate::vision::detector::DetectedStar;
use eframe::egui;
use std::time::Instant;

impl ArgusApp {
    pub(in crate::ui) fn show_star_inspector(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading(t("⭐ Star Inspector", "⭐ Stern-Inspektor"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("✖").clicked() {
                        self.inspected_pos = None;
                        self.inspected_slot_id = None;
                        self.inspected_metrics = None;
                        self.star_scan = None;
                    }
                });
            });
            ui.separator();

            // Live-Vergrößerungsansicht (32×32 Crop um genau diesen Stern)
            if let Some(tex_id) = self.viewport.zoom_texture() {
                let sz = egui::vec2(170.0, 170.0);
                ui.vertical_centered(|ui| {
                    let (zrect, _) = ui.allocate_exact_size(sz, egui::Sense::hover());
                    let p = ui.painter_at(zrect);
                    p.image(
                        tex_id,
                        zrect,
                        egui::Rect::from_min_max(
                            egui::pos2(0.0, 0.0),
                            egui::pos2(1.0, 1.0),
                        ),
                        egui::Color32::WHITE,
                    );
                    p.rect_stroke(
                        zrect,
                        0.0,
                        egui::Stroke::new(1.2, egui::Color32::from_rgb(136, 192, 208)),
                        egui::StrokeKind::Outside,
                    );
                    let c = zrect.center();
                    let cc = egui::Color32::from_rgba_unmultiplied(235, 203, 139, 130);
                    p.line_segment(
                        [egui::pos2(zrect.min.x, c.y), egui::pos2(zrect.max.x, c.y)],
                        egui::Stroke::new(0.8, cc),
                    );
                    p.line_segment(
                        [egui::pos2(c.x, zrect.min.y), egui::pos2(c.x, zrect.max.y)],
                        egui::Stroke::new(0.8, cc),
                    );
                });
                ui.small(t(
                    "Live Zoom (32×32 px around selected star)",
                    "Live-Zoom (32×32 px um gewählten Stern)",
                ));
            }

            ui.add_space(6.0);

            // Fall 1: Aktiver / abgeschlossener Rechtsklick-Scan für neuen Stern
            if let Some(scan) = self.star_scan.clone() {
                ui.group(|ui| {
                    ui.strong(t("🔍 Star Candidate Scan", "🔍 Stern-Kandidaten-Scan"));
                    if !scan.done {
                        let got = scan.samples.len();
                        let tot = scan.target_frames.max(1);
                        let frac = (got as f32 / tot as f32).clamp(0.0, 1.0);
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(if is_de() {
                                    format!("Analysiere Stern: {got}/{tot} Bilder...")
                                } else {
                                    format!("Analyzing star: {got}/{tot} frames...")
                                })
                                .animate(true),
                        );
                        ui.small(t(
                            "Argus checks SNR, FWHM, saturation and position stability...",
                            "Argus prüft SNR, FWHM, Sättigung und Positions-Stabilität...",
                        ));
                    } else {
                        let (v_lbl, v_col) = match scan.verdict {
                            StarVerdict::Recommended => (
                                t("✅ Argus Verdict: RECOMMENDED", "✅ Argus-Empfehlung: EMPFOHLEN"),
                                egui::Color32::from_rgb(163, 190, 140),
                            ),
                            StarVerdict::Marginal => (
                                t("⚠ Argus Verdict: MARGINAL", "⚠ Argus-Empfehlung: BEDINGT GEEIGNET"),
                                egui::Color32::from_rgb(235, 203, 139),
                            ),
                            StarVerdict::NotRecommended => (
                                t("❌ Argus Verdict: NOT RECOMMENDED", "❌ Argus-Empfehlung: NICHT EMPFOHLEN"),
                                egui::Color32::from_rgb(224, 108, 117),
                            ),
                        };
                        ui.colored_label(v_col, v_lbl);
                        ui.small(&scan.reason);
                        ui.add_space(4.0);
                        ui.monospace(if is_de() {
                            format!(
                                "Pos: ({:.1}, {:.1}) px\nØ SNR: {:.1} | FWHM: {:.2} px\nJitter: {:.2} px | Sätt.: {:.0}%",
                                scan.cx, scan.cy, scan.mean_snr, scan.mean_fwhm_px, scan.jitter_px, scan.max_sat * 100.0
                            )
                        } else {
                            format!(
                                "Pos: ({:.1}, {:.1}) px\nAvg SNR: {:.1} | FWHM: {:.2} px\nJitter: {:.2} px | Sat: {:.0}%",
                                scan.cx, scan.cy, scan.mean_snr, scan.mean_fwhm_px, scan.jitter_px, scan.max_sat * 100.0
                            )
                        });
                        ui.add_space(6.0);
                        let add_txt = if scan.verdict == StarVerdict::NotRecommended {
                            t("➕ Add to Swarm Anyway", "➕ Trotzdem zum Schwarm hinzufügen")
                        } else {
                            t("➕ Add to Swarm", "➕ Zum Schwarm hinzufügen")
                        };
                        if ui
                            .add(egui::Button::new(add_txt).min_size(egui::vec2(230.0, 26.0)))
                            .clicked()
                        {
                            if self.orchestrator.active {
                                if let Some(new_id) = self.orchestrator.add_manual_star(
                                    scan.cx,
                                    scan.cy,
                                    scan.mean_snr,
                                ) {
                                    self.inspected_slot_id = Some(new_id);
                                    self.status_line = if is_de() {
                                        format!("➕ Stern #{new_id} manuell zum Schwarm hinzugefügt ({:.0}, {:.0})", scan.cx, scan.cy)
                                    } else {
                                        format!("➕ Star #{new_id} manually added to swarm ({:.0}, {:.0})", scan.cx, scan.cy)
                                    };
                                }
                            } else {
                                self.manual_preferred_stars.push(DetectedStar {
                                    x: scan.cx,
                                    y: scan.cy,
                                    peak: 0.0,
                                    snr: scan.mean_snr,
                                    elongation: 1.0,
                                });
                                self.status_line = if is_de() {
                                    format!("➕ Stern ({:.0}, {:.0}) für nächsten Guiding-Start vorgemerkt", scan.cx, scan.cy)
                                } else {
                                    format!("➕ Star ({:.0}, {:.0}) queued for next guiding start", scan.cx, scan.cy)
                                };
                            }
                            self.star_scan = None;
                        }
                        if ui.button(t("✖ Discard", "✖ Verwerfen")).clicked() {
                            self.star_scan = None;
                        }
                    }
                });
            }

            // Fall 2: Stern ist bereits aktiver Slot im Schwarm
            if let Some(slot_id) = self.inspected_slot_id {
                if let Some(slot) = self.orchestrator.slot_by_id(slot_id).cloned() {
                    ui.add_space(4.0);
                    ui.group(|ui| {
                        ui.strong(format!("🛰 {} #{}", t("Swarm Star", "Schwarm-Stern"), slot.id));
                        let st_txt = if slot.gated_out {
                            (
                                t("⚠ Temporarily gated out (outlier)", "⚠ Temporär ausgeblendet (Ausreißer)"),
                                egui::Color32::from_rgb(224, 108, 117),
                            )
                        } else {
                            (
                                t("✔ Active in Hive Swarm", "✔ Aktiv im Hive-Schwarm"),
                                egui::Color32::from_rgb(163, 190, 140),
                            )
                        };
                        ui.colored_label(st_txt.1, st_txt.0);
                        let ps = self.plate_scale() as f32;
                        ui.monospace(if is_de() {
                            format!(
                                "Pos: ({:.2}, {:.2}) px\nAnker: ({:.2}, {:.2}) px\nKI-σ: ±{:.3} / ±{:.3} px\n      (±{:.2}\" / ±{:.2}\")\nSeeing-RMS: {:.2} px\nPSF-Karte: {} Bilder",
                                slot.pred_x, slot.pred_y, slot.anchor_x, slot.anchor_y,
                                slot.sigma_x, slot.sigma_y, slot.sigma_x * ps, slot.sigma_y * ps,
                                slot.seeing_rms_px, slot.psf_frames
                            )
                        } else {
                            format!(
                                "Pos: ({:.2}, {:.2}) px\nAnchor: ({:.2}, {:.2}) px\nAI-σ: ±{:.3} / ±{:.3} px\n      (±{:.2}\" / ±{:.2}\")\nSeeing RMS: {:.2} px\nPSF Map: {} frames",
                                slot.pred_x, slot.pred_y, slot.anchor_x, slot.anchor_y,
                                slot.sigma_x, slot.sigma_y, slot.sigma_x * ps, slot.sigma_y * ps,
                                slot.seeing_rms_px, slot.psf_frames
                            )
                        });
                        ui.add_space(6.0);
                        if ui
                            .add(
                                egui::Button::new(t("✖ Remove from Swarm", "✖ Aus Schwarm entfernen"))
                                    .min_size(egui::vec2(230.0, 24.0)),
                            )
                            .clicked()
                        {
                            self.orchestrator.remove_slot(slot_id, false);
                            self.inspected_slot_id = None;
                            self.status_line = if is_de() {
                                format!("Stern #{slot_id} aus Schwarm entfernt.")
                            } else {
                                format!("Star #{slot_id} removed from swarm.")
                            };
                        }
                        if ui
                            .add(
                                egui::Button::new(t(
                                    "🚫 Remove & Ignore Permanently",
                                    "🚫 Entfernen & dauerhaft ignorieren",
                                ))
                                .min_size(egui::vec2(230.0, 24.0)),
                            )
                            .clicked()
                        {
                            self.orchestrator.remove_slot(slot_id, true);
                            self.inspected_slot_id = None;
                            self.status_line = if is_de() {
                                format!("Stern #{slot_id} entfernt & dauerhaft ignoriert.")
                            } else {
                                format!("Star #{slot_id} removed & permanently ignored.")
                            };
                        }
                    });

                    // Wenn eine 2D-Seeing-Karte für genau diesen Slot existiert, auch im Panel zeigen!
                    if let Some((t_mean, t_std, sid, p, frames)) =
                        self.viewport.psf_textures()
                    {
                        if sid == slot_id {
                            ui.add_space(4.0);
                            ui.group(|ui| {
                                ui.small(if is_de() {
                                    format!("🗺 2D-Seeing-Karte #{sid} ({p}×{p}, {frames} Fr.)")
                                } else {
                                    format!("🗺 2D Seeing Map #{sid} ({p}×{p}, {frames} fr.)")
                                });
                                ui.horizontal(|ui| {
                                    let uv = egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    );
                                    let (r1, _) = ui.allocate_exact_size(
                                        egui::vec2(108.0, 108.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter_at(r1).image(
                                        t_mean,
                                        r1,
                                        uv,
                                        egui::Color32::WHITE,
                                    );
                                    let (r2, _) = ui.allocate_exact_size(
                                        egui::vec2(108.0, 108.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter_at(r2).image(
                                        t_std,
                                        r2,
                                        uv,
                                        egui::Color32::WHITE,
                                    );
                                });
                            });
                        }
                    }
                }
            }

            // Live-Sensor-Metriken des gewählten Sterns (auch für nicht-getrackte Sterne!)
            if let Some(ref m) = self.inspected_metrics {
                ui.add_space(4.0);
                ui.group(|ui| {
                    ui.strong(t("📊 Live Star Metrics", "📊 Live-Stern-Messung"));
                    ui.monospace(if is_de() {
                        format!(
                            "Zentrum: ({:.1}, {:.1}) px\nSNR: {:.1} | FWHM: {:.2} px\nSpitze: {:.0} ADU ({:.0}% Sätt.)\nHintergrund: {:.0} ± {:.1} ADU",
                            m.cx, m.cy, m.snr, m.fwhm_px, m.peak_adu, m.sat_ratio * 100.0, m.bg_adu, m.bg_noise
                        )
                    } else {
                        format!(
                            "Center: ({:.1}, {:.1}) px\nSNR: {:.1} | FWHM: {:.2} px\nPeak: {:.0} ADU ({:.0}% sat.)\nBackground: {:.0} ± {:.1} ADU",
                            m.cx, m.cy, m.snr, m.fwhm_px, m.peak_adu, m.sat_ratio * 100.0, m.bg_adu, m.bg_noise
                        )
                    });
                    if self.inspected_slot_id.is_none() && self.star_scan.is_none() {
                        ui.add_space(4.0);
                        if ui
                            .add(
                                egui::Button::new(t(
                                    "🔍 Scan & Evaluate for Swarm",
                                    "🔍 Scannen & für Schwarm prüfen",
                                ))
                                .min_size(egui::vec2(230.0, 24.0)),
                            )
                            .clicked()
                        {
                            self.star_scan = Some(StarCandidateScan {
                                cx: m.cx,
                                cy: m.cy,
                                target_frames: 5,
                                samples: Vec::with_capacity(5),
                                done: false,
                                verdict: StarVerdict::Marginal,
                                reason: String::new(),
                                mean_snr: 0.0,
                                mean_fwhm_px: 0.0,
                                jitter_px: 0.0,
                                max_sat: 0.0,
                            });
                        }
                    }
                });
            }

            // Kometen-Vektor-Tracking & Hauptoptik-Zentrierung (Boresight)
            ui.add_space(4.0);
            ui.group(|ui| {
                ui.strong(t("☄ Comet Vector & Main Scope", "☄ Kometen-Vektor & Hauptoptik"));
                if let Some(ct) = self.comet_tracker.clone() {
                    if ct.phase == CometPhase::Measuring {
                        let el = ct.started_at.elapsed().as_secs_f64();
                        let frac = (el / ct.measure_duration_s.max(1.0)).clamp(0.0, 1.0) as f32;
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(if is_de() {
                                    format!("☄ Messe Vektor: {:.0}/{:.0}s ({} Samples)", el, ct.measure_duration_s, ct.samples.len())
                                } else {
                                    format!("☄ Measuring vector: {:.0}/{:.0}s ({} samples)", el, ct.measure_duration_s, ct.samples.len())
                                })
                                .animate(true),
                        );
                        ui.monospace(if is_de() {
                            format!("Live-Rate:\nRA  {:+.2} \"/min\nDEC {:+.2} \"/min\nGüte R²: {:.0}%", ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0)
                        } else {
                            format!("Live Rate:\nRA  {:+.2} \"/min\nDEC {:+.2} \"/min\nFit R²: {:.0}%", ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0)
                        });
                        ui.horizontal(|ui| {
                            if ct.samples.len() >= 4
                                && ui.button(t("⚡ Lock Now", "⚡ Jetzt locken")).clicked()
                            {
                                if let Some(ref mut live_ct) = self.comet_tracker {
                                    live_ct.phase = CometPhase::VectorLocked;
                                }
                            }
                            if ui.button(t("⏹ Cancel", "⏹ Abbrechen")).clicked() {
                                self.comet_tracker = None;
                            }
                        });
                    } else {
                        ui.colored_label(
                            egui::Color32::from_rgb(100, 235, 185),
                            t("✔ Locked onto constant velocity vector!", "✔ Auf konstantem Bewegungsvektor verriegelt!"),
                        );
                        ui.small(t(
                            "Noisy comet coma is ignored — the 20-star mesh shifts smoothly at the exact comet vector.",
                            "Wackeliges Kometenbild wird ignoriert — das 20-Sterne-Gitter verschiebt sich exakt mit dem Kometen-Vektor.",
                        ));
                        ui.monospace(if is_de() {
                            format!("RA-Rate:  {:+.2} \"/min\nDEC-Rate: {:+.2} \"/min\nTempo:    {:.2} \"/min | R² {:.0}%", ct.ra_as_min, ct.dec_as_min, ct.ra_as_min.hypot(ct.dec_as_min), ct.r2 * 100.0)
                        } else {
                            format!("RA Rate:  {:+.2} \"/min\nDEC Rate: {:+.2} \"/min\nSpeed:    {:.2} \"/min | R² {:.0}%", ct.ra_as_min, ct.dec_as_min, ct.ra_as_min.hypot(ct.dec_as_min), ct.r2 * 100.0)
                        });
                        if ui
                            .add(
                                egui::Button::new(t("⏹ Stop Comet Vector Tracking", "⏹ Kometen-Nachführung stoppen"))
                                    .min_size(egui::vec2(230.0, 24.0)),
                            )
                            .clicked()
                        {
                            self.comet_tracker = None;
                            self.status_line = t(
                                "Comet vector tracking stopped — normal star guiding.",
                                "Kometen-Nachführung beendet — normales Stern-Guiding.",
                            )
                            .into();
                        }
                    }
                } else if let Some((ix, iy)) = self.inspected_pos {
                    // Prüfen, ob an dieser Position schon ein proaktiv erkannter △-Drifter sitzt!
                    let pro_hit = self
                        .sky_tracks
                        .iter()
                        .find(|tr| {
                            tr.confirmed_drifter && (tr.x - ix).hypot(tr.y - iy) < 22.0
                        })
                        .cloned();
                    if let Some(tr) = pro_hit {
                        let ps = self.plate_scale();
                        let (ra_m, dec_m) = self.active_calib_matrix().sensor_to_mount(
                            tr.vx_px_s * ps * 60.0,
                            tr.vy_px_s * ps * 60.0,
                            self.mount_state.side_of_pier,
                            self.auto_pier_flip,
                        );
                        ui.colored_label(
                            egui::Color32::from_rgb(255, 185, 85),
                            if is_de() {
                                format!("△ Proaktiv erkannt: RA {:+.1} / DEC {:+.1}\"/min (R² {:.0}%)", ra_m, dec_m, tr.r2 * 100.0)
                            } else {
                                format!("△ Auto-detected drift: RA {:+.1} / DEC {:+.1}\"/min (R² {:.0}%)", ra_m, dec_m, tr.r2 * 100.0)
                            },
                        );
                        if ui
                            .add(
                                egui::Button::new(t(
                                    "⚡ Lock Directly onto Detected Vector",
                                    "⚡ Direkt auf erkannten Vektor locken",
                                ))
                                .min_size(egui::vec2(230.0, 26.0)),
                            )
                            .clicked()
                        {
                            self.star_scan = None;
                            self.comet_tracker = Some(CometVectorTracker {
                                phase: CometPhase::VectorLocked,
                                pos_x: tr.x,
                                pos_y: tr.y,
                                started_at: Instant::now(),
                                measure_duration_s: self.comet_measure_secs,
                                bg_anchors: Vec::new(),
                                samples: tr.samples.iter().copied().collect(),
                                vx_px_s: tr.vx_px_s,
                                vy_px_s: tr.vy_px_s,
                                ra_as_min: ra_m.clamp(-180.0, 180.0),
                                dec_as_min: dec_m.clamp(-180.0, 180.0),
                                r2: tr.r2,
                            });
                            self.status_line = if is_de() {
                                format!("☄ Sofort auf erkannten Kometen-Vektor gelockt: RA {:+.1}, DEC {:+.1}\"/min", ra_m, dec_m)
                            } else {
                                format!("☄ Locked immediately onto comet vector: RA {:+.1}, DEC {:+.1}\"/min", ra_m, dec_m)
                            };
                        }
                    }
                    ui.horizontal(|ui| {
                        ui.small(t("Measure duration (s):", "Messdauer (s):"));
                        ui.add(
                            egui::DragValue::new(&mut self.comet_measure_secs)
                                .range(8.0..=60.0)
                                .speed(1.0),
                        );
                    });
                    if ui
                        .add(
                            egui::Button::new(t("☄ Measure Comet Vector", "☄ Kometen-Vektor einmessen"))
                                .min_size(egui::vec2(230.0, 26.0)),
                        )
                        .clicked()
                    {
                        let bg_anchors: Vec<(f32, f32)> = self
                            .detected_stars
                            .iter()
                            .filter(|s| (s.x - ix).hypot(s.y - iy) > 25.0)
                            .take(16)
                            .map(|s| (s.x, s.y))
                            .collect();
                        self.star_scan = None;
                        self.comet_tracker = Some(CometVectorTracker {
                            phase: CometPhase::Measuring,
                            pos_x: ix,
                            pos_y: iy,
                            started_at: Instant::now(),
                            measure_duration_s: self.comet_measure_secs,
                            bg_anchors,
                            samples: Vec::new(),
                            vx_px_s: 0.0,
                            vy_px_s: 0.0,
                            ra_as_min: 0.0,
                            dec_as_min: 0.0,
                            r2: 0.0,
                        });
                        self.status_line = if is_de() {
                            format!("☄ Messe Kometen-Vektor bei ({ix:.0}, {iy:.0}) gegen Sternen-Gitter...")
                        } else {
                            format!("☄ Measuring comet vector at ({ix:.0}, {iy:.0}) against star mesh...")
                        };
                    }
                }

                // Hauptoptik-Zentrierung über 2D-Matrix + Boresight-Offset (ohne externen Plate-Solver!)
                if let (Some((ix, iy)), Some(info)) = (self.inspected_pos, &self.cam_info) {
                    ui.add_space(4.0);
                    ui.separator();
                    let ps = self.plate_scale();
                    let dx_as = (ix as f64 - info.width as f64 * 0.5) * ps;
                    let dy_as = (iy as f64 - info.height as f64 * 0.5) * ps;
                    let (obj_ra_as, obj_dec_as) = self.active_calib_matrix().sensor_to_mount(
                        dx_as,
                        dy_as,
                        self.mount_state.side_of_pier,
                        self.auto_pier_flip,
                    );
                    ui.small(format!(
                        "Boresight Offset: RA {:+.0}\", DEC {:+.0}\"",
                        self.cfg.guiding.boresight_ra_as,
                        self.cfg.guiding.boresight_dec_as
                    ));
                    if self.mount_state.connected {
                        if ui
                            .add(
                                egui::Button::new(t(
                                    "🎯 Center Object in Main Scope (Slew)",
                                    "🎯 Objekt in Hauptoptik zentrieren (Schwenk)",
                                ))
                                .min_size(egui::vec2(230.0, 24.0)),
                            )
                            .clicked()
                        {
                            let cos_dec = self
                                .mount_state
                                .dec_deg
                                .to_radians()
                                .cos()
                                .abs()
                                .max(0.15);
                            let net_ra_as =
                                obj_ra_as - self.cfg.guiding.boresight_ra_as;
                            let net_dec_as =
                                obj_dec_as - self.cfg.guiding.boresight_dec_as;
                            let target_ra_h = (self.mount_state.ra_hours
                                + net_ra_as / (15.0 * 3600.0 * cos_dec))
                                .rem_euclid(24.0);
                            let target_dec_d = (self.mount_state.dec_deg
                                + net_dec_as / 3600.0)
                                .clamp(-89.5, 89.5);
                            let _ = self.mount_worker.tx.send(MountCmd::SlewTo {
                                ra_hours: target_ra_h,
                                dec_deg: target_dec_d,
                            });
                            self.status_line = if is_de() {
                                format!("🎯 Zentriere Objekt in Hauptoptik (RA {target_ra_h:.3}h, Dec {target_dec_d:+.2}°)...")
                            } else {
                                format!("🎯 Centering object in main scope (RA {target_ra_h:.3}h, Dec {target_dec_d:+.2}°)...")
                            };
                        }
                    }
                    if ui
                        .small_button(t(
                            "📐 Save This Star as Main Scope Center (Boresight)",
                            "📐 Diesen Stern als Hauptoptik-Mitte merken",
                        ))
                        .clicked()
                    {
                        self.cfg.guiding.boresight_ra_as = obj_ra_as;
                        self.cfg.guiding.boresight_dec_as = obj_dec_as;
                        self.save_config();
                        self.status_line = if is_de() {
                            format!("📐 Boresight gespeichert: RA {:+.1}\", DEC {:+.1}\"", obj_ra_as, obj_dec_as)
                        } else {
                            format!("📐 Boresight saved: RA {:+.1}\", DEC {:+.1}\"", obj_ra_as, obj_dec_as)
                        };
                    }
                }
            });
        });
    }
}
