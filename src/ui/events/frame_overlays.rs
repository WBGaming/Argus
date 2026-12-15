//! Pro Frame: Sky-Scanner, Kometen-Vektor-Messung, Stern-Inspektor/Kandidaten-Scan und Viewport-Update.

use crate::hardware::CameraFrame;
use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use crate::ui::star_tracking::{CometPhase, StarVerdict, fit_linear_velocity_2d, measure_local_star};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn update_frame_overlays(&mut self, ctx: &egui::Context, frame: &CameraFrame) {
        // Proaktiver Hintergrund-Scanner nach einfliegenden Kometen / bewegten Objekten (△)
        self.update_proactive_sky_scanner(frame);

        // Kometen-Vektor-Messung (relativ zum starren Sternen-Mesh -> immun gegen Montierungs-PE & Seeing!)
        let comet_ps = self.plate_scale();
        let comet_cal = self.active_calib_matrix();
        if let Some(ref mut ct) = self.comet_tracker {
            if ct.phase == CometPhase::Measuring && !self.mount_state.slewing {
                let m = measure_local_star(frame, ct.pos_x, ct.pos_y);
                if m.snr >= 2.5 {
                    ct.pos_x = m.cx;
                    ct.pos_y = m.cy;
                }
                self.inspected_pos = Some((ct.pos_x, ct.pos_y));
                self.inspected_metrics = Some(m.clone());

                // Aktuelle Verschiebung des starren Hintergrund-Sternen-Meshes bestimmen
                let (mesh_dx, mesh_dy) = if self.orchestrator.active {
                    (
                        self.orchestrator.last_fused_dx_px as f64,
                        self.orchestrator.last_fused_dy_px as f64,
                    )
                } else {
                    // Ohne aktives Guiding: Median-Versatz der Hintergrundsterne gegen t=0
                    let mut dxs = Vec::new();
                    let mut dys = Vec::new();
                    for &(ax, ay) in &ct.bg_anchors {
                        if let Some(best) = self
                            .detected_stars
                            .iter()
                            .min_by(|a, b| {
                                let da = (a.x - ax).hypot(a.y - ay);
                                let db = (b.x - ax).hypot(b.y - ay);
                                da.total_cmp(&db)
                            })
                            .filter(|s| (s.x - ax).hypot(s.y - ay) < 18.0)
                        {
                            dxs.push((best.x - ax) as f64);
                            dys.push((best.y - ay) as f64);
                        }
                    }
                    if dxs.is_empty() {
                        (0.0, 0.0)
                    } else {
                        dxs.sort_by(|a, b| a.total_cmp(b));
                        dys.sort_by(|a, b| a.total_cmp(b));
                        (dxs[dxs.len() / 2], dys[dys.len() / 2])
                    }
                };

                let t_rel = ct.started_at.elapsed().as_secs_f64();
                let rel_x = ct.pos_x as f64 - mesh_dx;
                let rel_y = ct.pos_y as f64 - mesh_dy;
                ct.samples.push((t_rel, rel_x, rel_y));

                if let Some((vx, vy, r2)) = fit_linear_velocity_2d(&ct.samples) {
                    ct.vx_px_s = vx;
                    ct.vy_px_s = vy;
                    ct.r2 = r2;
                    let (ra_m, dec_m) = comet_cal.sensor_to_mount(
                        vx * comet_ps * 60.0,
                        vy * comet_ps * 60.0,
                        self.mount_state.side_of_pier,
                        self.auto_pier_flip,
                    );
                    ct.ra_as_min = ra_m.clamp(-180.0, 180.0);
                    ct.dec_as_min = dec_m.clamp(-180.0, 180.0);
                }

                if t_rel >= ct.measure_duration_s && ct.samples.len() >= 6 {
                    ct.phase = CometPhase::VectorLocked;
                    self.phd2_logger.log_info(&format!(
                        "Comet vector locked: RA {:+.2}\"/min, DEC {:+.2}\"/min (R2={:.2})",
                        ct.ra_as_min, ct.dec_as_min, ct.r2
                    ));
                    self.status_line = if is_de() {
                        format!(
                            "☄ Kometen-Vektor verriegelt! RA {:+.2}\"/min, DEC {:+.2}\"/min (R² {:.0}%) — 20 Sterne führen jetzt exakt mit!",
                            ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                        )
                    } else {
                        format!(
                            "☄ Comet vector locked! RA {:+.2}\"/min, DEC {:+.2}\"/min (R² {:.0}%) — 20 stars tracking smoothly!",
                            ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                        )
                    };
                } else {
                    self.status_line = if is_de() {
                        format!(
                            "☄ Messe Kometen-Vektor gegen Sternen-Gitter: {:.0}/{:.0}s | ({:+.1}, {:+.1}) \"/min (R² {:.0}%)",
                            t_rel, ct.measure_duration_s, ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                        )
                    } else {
                        format!(
                            "☄ Measuring comet vector against star mesh: {:.0}/{:.0}s | ({:+.1}, {:+.1}) \"/min (R² {:.0}%)",
                            t_rel, ct.measure_duration_s, ct.ra_as_min, ct.dec_as_min, ct.r2 * 100.0
                        )
                    };
                }
            }
        }

        // Interaktiver Stern-Inspektor & Rechtsklick-Kandidaten-Scan auf dem Live-Frame aktualisieren
        if let Some(ref mut scan) = self.star_scan {
            let m = measure_local_star(frame, scan.cx, scan.cy);
            self.inspected_pos = Some((m.cx, m.cy));
            self.inspected_metrics = Some(m.clone());
            if !scan.done {
                // Schwerpunkt sanft nachführen, falls es einen klaren Peak gibt
                if m.snr >= 3.5 {
                    scan.cx = m.cx;
                    scan.cy = m.cy;
                }
                scan.samples.push(m);
                if scan.samples.len() >= scan.target_frames {
                    let nf = scan.samples.len() as f32;
                    let mean_x = scan.samples.iter().map(|s| s.cx).sum::<f32>() / nf;
                    let mean_y = scan.samples.iter().map(|s| s.cy).sum::<f32>() / nf;
                    let var_pos = scan
                        .samples
                        .iter()
                        .map(|s| (s.cx - mean_x).powi(2) + (s.cy - mean_y).powi(2))
                        .sum::<f32>()
                        / nf;
                    scan.jitter_px = var_pos.sqrt();
                    scan.mean_snr = scan.samples.iter().map(|s| s.snr).sum::<f32>() / nf;
                    scan.mean_fwhm_px =
                        scan.samples.iter().map(|s| s.fwhm_px).sum::<f32>() / nf;
                    scan.max_sat = scan
                        .samples
                        .iter()
                        .map(|s| s.sat_ratio)
                        .fold(0.0_f32, f32::max);
                    scan.cx = mean_x;
                    scan.cy = mean_y;
                    scan.done = true;

                    // Argus-Empfehlung berechnen
                    if scan.mean_snr < 4.5 {
                        scan.verdict = StarVerdict::NotRecommended;
                        scan.reason = if is_de() {
                            format!("Zu schwach / kein klarer Stern (SNR {:.1} < 4.5) — hohes Rauschrisiko.", scan.mean_snr)
                        } else {
                            format!("Too faint / no clear star (SNR {:.1} < 4.5) — high noise risk.", scan.mean_snr)
                        };
                    } else if scan.mean_fwhm_px < 1.15 {
                        scan.verdict = StarVerdict::NotRecommended;
                        scan.reason = if is_de() {
                            format!("Hotpixel-Verdacht (FWHM {:.2} px < 1.15 px — zu punktförmig für echten Stern).", scan.mean_fwhm_px)
                        } else {
                            format!("Suspected hot pixel (FWHM {:.2} px < 1.15 px — too sharp for a real star).", scan.mean_fwhm_px)
                        };
                    } else if scan.max_sat >= 0.98 {
                        scan.verdict = StarVerdict::NotRecommended;
                        scan.reason = t(
                            "Heavily saturated (≥ 98% max ADU, flat-top) — inaccurate centroid.",
                            "Stark gesättigt (≥ 98 % Max-ADU, abgeflacht) — ungenauer Schwerpunkt.",
                        )
                        .into();
                    } else if scan.mean_snr >= 9.0
                        && scan.jitter_px <= 0.70
                        && scan.max_sat < 0.92
                    {
                        scan.verdict = StarVerdict::Recommended;
                        scan.reason = if is_de() {
                            format!("Stabiler Stern (SNR {:.1}, Jitter {:.2} px, FWHM {:.2} px) — ideal für V4.2 + Hive!", scan.mean_snr, scan.jitter_px, scan.mean_fwhm_px)
                        } else {
                            format!("Stable star (SNR {:.1}, jitter {:.2} px, FWHM {:.2} px) — ideal for V4.2 + Hive!", scan.mean_snr, scan.jitter_px, scan.mean_fwhm_px)
                        };
                    } else {
                        scan.verdict = StarVerdict::Marginal;
                        scan.reason = if is_de() {
                            format!("Bedingt geeignet (SNR {:.1}, Jitter {:.2} px, Sätt. {:.0}%) — V4.2 schafft das, aber etwas unruhiger.", scan.mean_snr, scan.jitter_px, scan.max_sat * 100.0)
                        } else {
                            format!("Marginal candidate (SNR {:.1}, jitter {:.2} px, sat. {:.0}%) — usable by V4.2, slightly noisier.", scan.mean_snr, scan.jitter_px, scan.max_sat * 100.0)
                        };
                    }
                }
            }
        } else if let Some(slot_id) = self.inspected_slot_id {
            if let Some(slot) = self.orchestrator.slot_by_id(slot_id) {
                let (sx, sy) = (slot.pred_x, slot.pred_y);
                self.inspected_pos = Some((sx, sy));
                self.inspected_metrics = Some(measure_local_star(frame, sx, sy));
            } else {
                self.inspected_slot_id = None;
            }
        } else if let Some((ix, iy)) = self.inspected_pos {
            let m = measure_local_star(frame, ix, iy);
            self.inspected_metrics = Some(m);
        }

        if let Some((zx, zy)) = self.inspected_pos {
            self.viewport.update_star_zoom(ctx, frame, zx, zy, 32);
        }

        self.viewport.update_frame(ctx, frame);
        let psf_prev = self
            .inspected_slot_id
            .and_then(|id| self.orchestrator.psf_map_preview_for_slot(id))
            .or_else(|| self.orchestrator.best_psf_map_preview());
        self.viewport.update_psf_preview(ctx, psf_prev);
    }
}
