//! Tab "Live": Kamerabild mit Overlays (Stern-Slots, Drift-Objekte, Inspektor-Markierung).

use crate::ui::ArgusApp;
use crate::ui::i18n::l10n;
use crate::ui::star_tracking::{CometPhase, StarCandidateScan, StarVerdict};
use crate::ui::viewport::ViewportClick;
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_live_view_tab(&mut self, ui: &mut egui::Ui) {
        // Helligkeit / Glättung / Stretch sofort anwenden, nicht erst beim nächsten Kamerabild
        self.viewport.refresh_if_settings_changed(ui.ctx());
        if !self.viewport.has_image() {
            self.show_start_screen(ui);
            return;
        }
        let patch = self
            .model_mgr
            .active_manifest()
            .map(|m| m.patch_size)
            .unwrap_or(16);
        let scanning_now = self.star_scan.as_ref().map(|s| !s.done).unwrap_or(false);
        let ps_f32 = self.plate_scale() as f32;
        let mut drifters: Vec<(f32, f32, f32, f32, f32)> = self
            .orchestrator
            .banned_objects
            .iter()
            .filter_map(|b| {
                let spd_px = b.vx_px_per_s.hypot(b.vy_px_per_s);
                if spd_px < 0.015 {
                    return None; // Manuell gebannter stationärer Stern -> kein Bewegungs-Dreieck
                }
                let has_star_here = self
                    .detected_stars
                    .iter()
                    .any(|s| (s.x - b.x).hypot(s.y - b.y) < 16.0)
                    || self
                        .sky_tracks
                        .iter()
                        .any(|tr| tr.missed_frames == 0 && (tr.x - b.x).hypot(tr.y - b.y) < 16.0);
                if !has_star_here {
                    return None;
                }
                let spd = spd_px * ps_f32 * 60.0;
                Some((b.x, b.y, b.vx_px_per_s, b.vy_px_per_s, spd))
            })
            .collect();
        for tr in &self.sky_tracks {
            if tr.confirmed_drifter
                && tr.missed_frames == 0
                && !drifters.iter().any(|d| (d.0 - tr.x).hypot(d.1 - tr.y) < 16.0)
            {
                let vx = tr.vx_px_s as f32;
                let vy = tr.vy_px_s as f32;
                let spd = vx.hypot(vy) * ps_f32 * 60.0;
                drifters.push((tr.x, tr.y, vx, vy, spd));
            }
        }
        let comet_ov = self.comet_tracker.as_ref().map(|ct| {
            (
                ct.pos_x,
                ct.pos_y,
                ct.vx_px_s as f32,
                ct.vy_px_s as f32,
                ct.phase == CometPhase::VectorLocked,
            )
        });
        if let Some(click) = self.viewport.show(
            ui,
            &self.detected_stars,
            &self.orchestrator.slots,
            patch,
            self.inspected_pos,
            scanning_now,
            (
                self.orchestrator.last_fused_dx_px,
                self.orchestrator.last_fused_dy_px,
            ),
            &drifters,
            comet_ov,
        ) {
            match click {
                ViewportClick::Left(ix, iy) => {
                    self.star_scan = None;
                    // Prüfen, ob ein aktiver Schwarm-Slot angeklickt wurde
                    let hit_slot = self
                        .orchestrator
                        .slots
                        .iter()
                        .min_by(|a, b| {
                            let da = (a.pred_x - ix).hypot(a.pred_y - iy);
                            let db = (b.pred_x - ix).hypot(b.pred_y - iy);
                            da.total_cmp(&db)
                        })
                        .filter(|s| (s.pred_x - ix).hypot(s.pred_y - iy) <= 20.0)
                        .map(|s| (s.id, s.pred_x, s.pred_y));

                    if let Some((sid, sx, sy)) = hit_slot {
                        self.inspected_slot_id = Some(sid);
                        self.inspected_pos = Some((sx, sy));
                        self.status_line = l10n!(
                            "⭐ Inspecting swarm star #{sid}",
                            "⭐ Schwarm-Stern #{sid} inspiziert",
                            sid = sid,
                        );
                    } else {
                        self.inspected_slot_id = None;
                        // Zuerst auf ein proaktiv erkanntes △-Objekt snappen, dann auf erkannte Sterne!
                        let hit_drifter = self
                            .sky_tracks
                            .iter()
                            .filter(|tr| tr.confirmed_drifter)
                            .min_by(|a, b| {
                                let da = (a.x - ix).hypot(a.y - iy);
                                let db = (b.x - ix).hypot(b.y - iy);
                                da.total_cmp(&db)
                            })
                            .filter(|tr| (tr.x - ix).hypot(tr.y - iy) <= 24.0)
                            .map(|tr| (tr.x, tr.y));
                        let hit_det = self
                            .detected_stars
                            .iter()
                            .min_by(|a, b| {
                                let da = (a.x - ix).hypot(a.y - iy);
                                let db = (b.x - ix).hypot(b.y - iy);
                                da.total_cmp(&db)
                            })
                            .filter(|s| (s.x - ix).hypot(s.y - iy) <= 18.0)
                            .map(|s| (s.x, s.y));
                        self.inspected_pos =
                            Some(hit_drifter.or(hit_det).unwrap_or((ix, iy)));
                    }
                }
                ViewportClick::Right(ix, iy) => {
                    // Rechtsklick auf bestehenden Schwarm-Slot -> direkt im Inspektor zum Entfernen öffnen
                    let hit_slot = self
                        .orchestrator
                        .slots
                        .iter()
                        .min_by(|a, b| {
                            let da = (a.pred_x - ix).hypot(a.pred_y - iy);
                            let db = (b.pred_x - ix).hypot(b.pred_y - iy);
                            da.total_cmp(&db)
                        })
                        .filter(|s| (s.pred_x - ix).hypot(s.pred_y - iy) <= 20.0)
                        .map(|s| (s.id, s.pred_x, s.pred_y));

                    if let Some((sid, sx, sy)) = hit_slot {
                        self.star_scan = None;
                        self.inspected_slot_id = Some(sid);
                        self.inspected_pos = Some((sx, sy));
                        self.status_line = l10n!(
                            "Right-clicked star #{sid} — removable from swarm in the right panel",
                            "Rechtsklick auf Stern #{sid} — im rechten Panel aus Schwarm entfernbar",
                            sid = sid,
                        );
                    } else {
                        // Rechtsklick auf neuen/kleinen Stern -> 5-Frame-Scan starten!
                        self.inspected_slot_id = None;
                        self.inspected_pos = Some((ix, iy));
                        self.star_scan = Some(StarCandidateScan {
                            cx: ix,
                            cy: iy,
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
                        self.status_line = l10n!(
                            "🔍 Scanning star candidate at ({ix:.0}, {iy:.0}) over 5 frames...",
                            "🔍 Scanne Stern-Kandidat bei ({ix:.0}, {iy:.0}) über 5 Bilder...",
                            ix = ix,
                            iy = iy,
                        );
                    }
                }
            }
        }
    }
}
