//! Guiding-Hilfen: Config speichern, Regler-Reset, Auto-Exposure, Sky-Scanner, Pulse-Versand,
//! Dark-Sync, PHD2-Log-Session, Assistenten-Ergebnisse, Augen-Modus.

use crate::calibration::mount_cal::StoredCalibration;
use crate::control::calib_check::{self, CalibSummary};
use crate::control::focal_check::{FocalAxis, check_focal_length};
use crate::control::guidelog::GuideLogHeader;
use crate::hardware::alpaca::CameraCmd;
use crate::hardware::telescope::MountCmd;
use crate::hardware::{CameraFrame, MountProtocol};
use crate::ui::eye_icon::EyeMode;
use crate::ui::helpers::{
    append_session_log, dec_rate_from_calibration, format_clock_hms, format_pulse_dir,
    select_auto_exposure_step,
};
use crate::ui::i18n::{l10n, t};
use crate::ui::star_tracking::{CometPhase, SkyObjectTrack, fit_linear_velocity_2d};
use crate::ui::tabs::calibration::cal_issue_text;
use crate::ui::wizard::WizardPhase;
use crate::ui::{ArgusApp, PulseLogEntry};
use crate::vision::detector::{DetectedStar, detect_stars};
use std::collections::VecDeque;
use std::time::Instant;

impl ArgusApp {
    /// Speichert config.toml sofort (und merkt sich den Stand für das automatische Speichern).
    pub(in crate::ui) fn save_config(&mut self) {
        if self.profile_restart_pending {
            return;
        }
        self.sync_config_from_state();
        self.write_config();
    }

    /// Prüft höchstens einmal pro Sekunde, ob sich Einstellungen geändert haben, und speichert
    /// dann. So gehen Änderungen auch bei einem Absturz oder hartem Ausschalten nicht verloren.
    pub(in crate::ui) fn autosave_config(&mut self) {
        if self.profile_restart_pending || self.config_autosave_at.elapsed() < std::time::Duration::from_secs(1) {
            return;
        }
        self.config_autosave_at = Instant::now();
        self.sync_config_from_state();
        if toml::to_string_pretty(&self.cfg).is_ok_and(|s| s != self.config_saved_toml) {
            self.write_config();
        }
    }

    fn write_config(&mut self) {
        match self.cfg.save("config.toml") {
            Ok(written) => {
                self.config_saved_toml = written;
                self.write_active_profile();
            }
            Err(e) => {
                self.last_error = Some(format!(
                    "config.toml {}: {e}",
                    t("save error", "Speicherfehler")
                ))
            }
        }
    }

    /// Überträgt Werte, die nicht direkt in `cfg` bearbeitet werden, in die Konfiguration.
    fn sync_config_from_state(&mut self) {
        self.cfg.hardware.camera_driver = self.camera_protocol.as_str().into();
        self.cfg.hardware.mount_driver = self.mount_protocol.as_str().into();
        self.cfg.hardware.rotator_driver = self.rotator_protocol.as_str().into();
        self.cfg.hardware.mount_alpaca_url = self.mount_url.clone();
        self.cfg.hardware.mount_device_number = self.mount_device;
        self.cfg.guiding.dec_backlash_ms = self.controller.params.dec_backlash_ms;
        self.cfg.guiding.dec_backlash_comp_factor = self.controller.params.dec_backlash_comp_factor;
        self.cfg.guiding.dec_guide_mode = self.controller.params.dec_guide_mode;
        self.cfg.guiding.pa_drift_ff_enabled = self.controller.params.pa_drift_ff_enabled;
        self.cfg.guiding.pa_dec_drift_arcsec_min = self.controller.params.pa_dec_drift_arcsec_min;
        self.cfg.guiding.cloud_coasting_enabled = self.cloud_coasting_enabled;
        self.cfg.guiding.show_psf_preview = self.viewport.show_psf_preview;
        self.cfg.guiding.debug_ai_overlay = self.viewport.debug_ai_overlay;
        let p = &self.controller.params;
        let g = &mut self.cfg.guiding;
        g.min_move_arcsec = p.min_move_arcsec;
        g.aggression_ra = p.aggression_ra;
        g.aggression_dec = p.aggression_dec;
        g.drift_feedforward = p.drift_feedforward;
        g.max_ra_ms = p.max_ra_ms;
        g.max_dec_ms = p.max_dec_ms;
        g.use_kalman = self.use_kalman_pref;
        g.temporal_mode = self.temporal_mode;
        g.dec_algorithm = p.dec_algorithm;
        g.backlash_mode = p.backlash_mode;
        g.innovation_gate = p.innovation_gate;
    }

    pub(in crate::ui) fn reset_temporal_state(&mut self) {
        self.controller.reset();
        self.corrector.reset();
        self.ppec.reset_tracking_state();
        self.sidereal_relock_active = false;
        self.cloud_lost_since = None;
        self.cloud_coasting_pulses = 0;
        self.last_applied_ra_arcsec = 0.0;
        self.last_applied_dec_arcsec = 0.0;
        self.last_ppec_ff_arcsec = 0.0;
        self.sky_tracks.clear();
        self.diag_dumped_for_current_loss = false;
        self.calib_health.reset();
        self.quick_cal = None;
    }

    /// Sperrt die Sterne und startet eine Guiding-Session (Start-Knopf bzw. Dialog).
    pub(in crate::ui) fn start_guiding_session(&mut self) {
        let Some((seq_len, patch_size)) = self
            .model_mgr
            .active_manifest()
            .map(|m| (m.seq_len, m.patch_size))
        else {
            return;
        };
        self.graph_panel.clear();
        self.reset_temporal_state();
        self.assistant = None;
        self.polar_run = None;
        let mut combined = self.manual_preferred_stars.clone();
        for s in &self.detected_stars {
            if !combined.iter().any(|m| (m.x - s.x).hypot(m.y - s.y) < 12.0) {
                combined.push(s.clone());
            }
        }
        self.orchestrator.lock_stars(&combined, seq_len, patch_size);
        if self.orchestrator.active {
            self.begin_phd2_log_session();
            // PE-Kurve aus einem Profil bekannt, Phase nicht: nur die Phase suchen (ohne Feedforward,
            // bis sie eingerastet ist), statt die Perioden neu zu lernen
            let t_s = self.master_clock.elapsed().as_secs_f64();
            if self.ppec_enabled && self.ppec.begin_relock_if_phase_unknown(t_s) {
                self.status_line = self.ppec.relock_status().status_text;
                append_session_log("PPEC", "Phase re-lock started from loaded mount profile");
            }
        }
    }

    /// Fast-Track Auto-Exposure mit Hysterese & automatischem Dark-Library-Snap.
    pub(in crate::ui) fn evaluate_auto_exposure(&mut self, stars: &[DetectedStar]) {
        if !self.cfg.guiding.auto_exposure_enabled
            || !self.looping
            || self.dark_cal.is_scanning()
            || self.wizard.is_running()
            || self.mount_state.slewing
            || self.cloud_lost_since.is_some()
            || self.settling.is_some()
        {
            return;
        }
        let mut snrs: Vec<f32> = stars.iter().map(|s| s.snr).collect();
        snrs.sort_by(|a, b| b.total_cmp(a));
        let top_n = snrs.len().min(8);
        let top_med_snr = if top_n > 0 { snrs[top_n / 2] } else { 0.0 };

        if self.auto_exp_snr_hist.len() >= 5 {
            self.auto_exp_snr_hist.pop_front();
        }
        self.auto_exp_snr_hist.push_back((stars.len(), top_med_snr));

        if self.auto_exp_snr_hist.len() < 4
            || self.last_auto_exp_adjust.elapsed().as_secs_f64() < 5.0
        {
            return;
        }

        let mut cnts: Vec<usize> = self.auto_exp_snr_hist.iter().map(|p| p.0).collect();
        let mut s_vals: Vec<f32> = self.auto_exp_snr_hist.iter().map(|p| p.1).collect();
        cnts.sort_unstable();
        s_vals.sort_by(|a, b| a.total_cmp(b));
        let med_stars = cnts[cnts.len() / 2];
        let med_snr = s_vals[s_vals.len() / 2];

        let dark_exps = self.usable_dark_exposures();

        if let Some((next_s, snapped_dark)) = select_auto_exposure_step(
            self.exposure_s,
            self.cfg.guiding.auto_exposure_min_s,
            self.cfg.guiding.auto_exposure_max_s,
            self.cfg.guiding.auto_exposure_target_snr,
            med_stars,
            med_snr,
            &dark_exps,
        ) {
            let prev = self.exposure_s;
            self.exposure_s = next_s;
            self.last_auto_exp_adjust = Instant::now();
            self.last_cam_frame_at = Some(Instant::now());
            self.auto_exp_snr_hist.clear();
            self.sync_dark_for_current_exposure();
            let _ = self.cam_worker.tx.send(CameraCmd::SetLooping {
                active: true,
                exposure_s: self.exposure_s,
            });
            let tag = if snapped_dark {
                "Dark-Snap"
            } else {
                "Standard"
            };
            self.status_line = l10n!(
                "⚡ Auto-Exposure: {:.2}s → {:.2}s ({}★, SNR {:.1}, {tag})",
                "⚡ Auto-Belichtung: {:.2}s → {:.2}s ({}★, SNR {:.1}, {tag})",
                prev,
                next_s,
                med_stars,
                med_snr,
                tag = tag,
            );
        }
    }

    /// Proaktiver Himmels-Scanner: durchsucht jeden Live-Frame nach hellen Objekten (auch am Rand!),
    /// vergleicht ihre Bewegung differenziell mit dem starren Sternen-Mesh (inkl. Median-Drift-Abzug!)
    /// und markiert nur echt eigenbewegte Kometen/Asteroiden als △ — ohne Geister-Boxen nach Schwenks!
    pub(in crate::ui) fn update_proactive_sky_scanner(&mut self, frame: &CameraFrame) {
        let now = Instant::now();
        let in_post_slew_cooldown = self
            .slew_ended_at
            .is_some_and(|t| now.duration_since(t).as_secs_f64() < 2.5);
        if self.mount_state.slewing
            || in_post_slew_cooldown
            || self.cloud_lost_since.is_some()
            || self.sidereal_relock_active
            || self.settling.is_some()
            || self.wizard.is_running()
        {
            self.sky_tracks.clear();
            return;
        }
        let t_s = self.master_clock.elapsed().as_secs_f64();
        let all_objs = detect_stars(frame, 48);

        // Verwaiste Bewegungs-Bans im Orchestrator aufräumen, wenn dort kein Stern/Objekt mehr existiert
        self.orchestrator.banned_objects.retain(|b| {
            let moving = b.vx_px_per_s.hypot(b.vy_px_per_s) > 0.01;
            if !moving {
                return true; // Manuell vom Nutzer gebannter stationärer Stern bleibt gebannt
            }
            let dt = now.duration_since(b.last_seen).as_secs_f32().min(60.0);
            let px = b.x + b.vx_px_per_s * dt;
            let py = b.y + b.vy_px_per_s * dt;
            let still_visible = all_objs.iter().any(|o| (o.x - px).hypot(o.y - py) < 16.0);
            still_visible || dt < 1.5
        });

        let (mesh_dx, mesh_dy) = if self.orchestrator.active {
            (
                self.orchestrator.last_fused_dx_px as f64,
                self.orchestrator.last_fused_dy_px as f64,
            )
        } else {
            (0.0, 0.0)
        };

        let mut matched_tracks = vec![false; self.sky_tracks.len()];
        let mut new_tracks = Vec::new();
        let mut newly_found_msg: Option<String> = None;
        let ps = self.plate_scale();

        for obj in &all_objs {
            // Aktive stationäre Schwarm-Sterne nicht als neuen Drifter tracken
            let on_stationary_slot = self
                .orchestrator
                .slots
                .iter()
                .any(|s| !s.banned && (s.pred_x - obj.x).hypot(s.pred_y - obj.y) < 10.0);
            if on_stationary_slot {
                continue;
            }

            // Passenden bestehenden Track finden (enger 10px Radius verhindert falsche Sprünge)
            let mut best_ti: Option<usize> = None;
            let mut best_d = 10.0_f32;
            for (ti, tr) in self.sky_tracks.iter().enumerate() {
                if matched_tracks[ti] {
                    continue;
                }
                let dt = now
                    .duration_since(tr.last_seen)
                    .as_secs_f64()
                    .clamp(0.0, 3.0);
                let pred_x = tr.x + (tr.vx_px_s * dt) as f32;
                let pred_y = tr.y + (tr.vy_px_s * dt) as f32;
                let d = (pred_x - obj.x).hypot(pred_y - obj.y);
                if d < best_d {
                    best_d = d;
                    best_ti = Some(ti);
                }
            }

            let rel_x = obj.x as f64 - mesh_dx;
            let rel_y = obj.y as f64 - mesh_dy;

            if let Some(ti) = best_ti {
                matched_tracks[ti] = true;
                let tr = &mut self.sky_tracks[ti];
                tr.x = obj.x;
                tr.y = obj.y;
                tr.last_seen = now;
                tr.missed_frames = 0;
                if tr.samples.len() >= 25 {
                    tr.samples.pop_front();
                }
                tr.samples.push_back((t_s, rel_x, rel_y));
            } else {
                let mut samples = VecDeque::with_capacity(25);
                samples.push_back((t_s, rel_x, rel_y));
                new_tracks.push(SkyObjectTrack {
                    x: obj.x,
                    y: obj.y,
                    last_seen: now,
                    missed_frames: 0,
                    samples,
                    vx_px_s: 0.0,
                    vy_px_s: 0.0,
                    r2: 0.0,
                    confirmed_drifter: false,
                    announced: false,
                });
            }
        }

        // Nicht gesehene Tracks sofort als fehlend markieren und schnell aufräumen (keine Geister-Boxen!)
        for (ti, tr) in self.sky_tracks.iter_mut().enumerate() {
            if !matched_tracks[ti] {
                tr.missed_frames = tr.missed_frames.saturating_add(1);
            }
        }
        self.sky_tracks.retain(|tr| {
            tr.missed_frames < 2 && now.duration_since(tr.last_seen).as_secs_f64() < 2.5
        });

        // Lineare Geschwindigkeiten aller aktiven Tracks berechnen
        let mut raw_fits: Vec<Option<(f64, f64, f64, f64)>> = vec![None; self.sky_tracks.len()];
        let mut all_vx: Vec<f64> = Vec::new();
        let mut all_vy: Vec<f64> = Vec::new();
        for (ti, tr) in self.sky_tracks.iter().enumerate() {
            if tr.missed_frames == 0 && tr.samples.len() >= 5 {
                let span = tr.samples.back().unwrap().0 - tr.samples.front().unwrap().0;
                if span >= 3.0 {
                    let pts: Vec<(f64, f64, f64)> = tr.samples.iter().copied().collect();
                    if let Some((vx, vy, r2)) = fit_linear_velocity_2d(&pts) {
                        raw_fits[ti] = Some((vx, vy, r2, span));
                        all_vx.push(vx);
                        all_vy.push(vy);
                    }
                }
            }
        }

        // Common-Mode-Abzug (Median-Drift des gesamten Sternfelds, z. B. bei Rest-Schwenk / Wind / unguided PE!)
        let (med_vx, med_vy) = if all_vx.len() >= 3 {
            all_vx.sort_by(|a, b| a.total_cmp(b));
            all_vy.sort_by(|a, b| a.total_cmp(b));
            (all_vx[all_vx.len() / 2], all_vy[all_vy.len() / 2])
        } else {
            (0.0, 0.0)
        };

        // Zuerst zählen, wie viele Objekte stark abweichen — wenn ein ganzer Schwarm driftet, ist es die Montierung!
        let mut candidate_drifters = 0usize;
        let fitted_total = all_vx.len();
        for fit in raw_fits.iter().flatten() {
            let dvx = fit.0 - med_vx;
            let dvy = fit.1 - med_vy;
            let spd = dvx.hypot(dvy);
            if spd * fit.3 >= 1.1 && spd >= 0.04 && fit.2 >= 0.70 {
                candidate_drifters += 1;
            }
        }
        let field_is_shaking = fitted_total >= 4 && candidate_drifters > (fitted_total / 4).max(2);

        for (ti, tr) in self.sky_tracks.iter_mut().enumerate() {
            if let Some((vx, vy, r2, span)) = raw_fits[ti] {
                let dvx = vx - med_vx;
                let dvy = vy - med_vy;
                tr.vx_px_s = dvx;
                tr.vy_px_s = dvy;
                tr.r2 = r2;
                let spd_px_s = dvx.hypot(dvy);
                let shift_px = spd_px_s * span;
                if !field_is_shaking && shift_px >= 1.15 && spd_px_s >= 0.04 && r2 >= 0.72 {
                    tr.confirmed_drifter = true;
                    if !tr.announced {
                        tr.announced = true;
                        let spd_as_m = spd_px_s * ps * 60.0;
                        newly_found_msg = Some(l10n!(
                            "△ Moving object detected at ({:.0}, {:.0}), {:.1}\"/min. Click to track.",
                            "△ Bewegtes Objekt entdeckt bei ({:.0}, {:.0}), {:.1}\"/min. Anklicken zum Tracken.",
                            tr.x,
                            tr.y,
                            spd_as_m,
                        ));
                    }
                } else if field_is_shaking || shift_px < 0.45 {
                    tr.confirmed_drifter = false;
                }
            }
        }

        self.sky_tracks.extend(new_tracks);
        if self.sky_tracks.len() > 64 {
            self.sky_tracks.sort_by(|a, b| {
                b.confirmed_drifter
                    .cmp(&a.confirmed_drifter)
                    .then_with(|| b.samples.len().cmp(&a.samples.len()))
            });
            self.sky_tracks.truncate(64);
        }

        if let Some(msg) = newly_found_msg {
            self.status_line = msg;
        }
    }

    pub(in crate::ui) fn plate_scale(&self) -> f64 {
        206.265 * (self.cfg.optics.pixel_size_um / self.cfg.optics.focal_length_mm.max(1.0))
    }

    pub(in crate::ui) fn send_pulse_logged(
        &mut self,
        source: &'static str,
        ra_dir: Option<u8>,
        ra_ms: u32,
        dec_dir: Option<u8>,
        dec_ms: u32,
        note: String,
    ) {
        if self.mount_protocol != MountProtocol::OnCameraSt4 && self.mount_state.connected {
            let _ = self.mount_worker.tx.send(MountCmd::PulseGuide {
                ra_dir,
                ra_ms,
                dec_dir,
                dec_ms,
            });
        } else {
            let _ = self.cam_worker.tx.send(CameraCmd::PulseGuide {
                ra_dir,
                ra_ms,
                dec_dir,
                dec_ms,
            });
        }
        let ts = format_clock_hms();
        let ra_s = format_pulse_dir(ra_dir, ra_ms);
        let dec_s = format_pulse_dir(dec_dir, dec_ms);
        self.last_pulse_summary = format!(
            "[{ts} {source}] RA: {ra_s} | DEC: {dec_s}{}",
            if note.is_empty() {
                String::new()
            } else {
                format!(" ({note})")
            }
        );
        if self.pulse_log.len() >= 250 {
            self.pulse_log.pop_front();
        }
        self.pulse_log.push_back(PulseLogEntry {
            ts,
            source,
            ra_dir,
            ra_ms,
            dec_dir,
            dec_ms,
            note,
        });
    }

    pub(in crate::ui) fn sync_dark_hotpixels_to_map(&mut self) {
        if let Some(ref prof) = self.dark_cal.profile {
            self.wizard.report.hot_pixels = prof.bad_pixels.clone();
            self.hotpixel_clean_enabled = true;
        }
    }

    /// Nach Belichtungswechsel: beim nächsten Bild das passende Dark neu wählen.
    pub(in crate::ui) fn sync_dark_for_current_exposure(&mut self) {
        self.dark_checked_key = None;
    }

    pub(in crate::ui) fn begin_phd2_log_session(&mut self) {
        let (cam_name, fw, fh, bin, gain) = self
            .cam_info
            .as_ref()
            .map(|c| (c.name.clone(), c.width, c.height, c.bin_x, c.gain))
            .unwrap_or_else(|| ("Camera".into(), 1440, 1080, 1, None));
        let mnt_name = if self.mount_state.connected {
            self.mount_state.name.clone()
        } else if self.mount_protocol == MountProtocol::OnCameraSt4 {
            "On-Camera ST-4".into()
        } else {
            "Mount".into()
        };
        let profile_name = if self.profile_name.trim().is_empty() {
            mnt_name.clone()
        } else {
            self.profile_name.trim().to_string()
        };
        let hdr = GuideLogHeader {
            profile_name,
            camera_name: cam_name,
            mount_name: mnt_name,
            pixel_scale_as_px: self.plate_scale(),
            binning: bin,
            focal_length_mm: self.cfg.optics.focal_length_mm,
            pixel_size_um: self.cfg.optics.pixel_size_um,
            frame_width: fw,
            frame_height: fh,
            exposure_ms: (self.exposure_s * 1000.0).round() as u32,
            gain,
            has_dark: self.dark_cal.has_profile() && self.dark_cal.enabled,
            dark_exp_ms: self
                .dark_cal
                .profile
                .as_ref()
                .map(|p| p.exposure_ms)
                .unwrap_or(0),
            camera_angle_deg: self.wizard.report.camera_angle_deg,
            guide_rate_as_s: self.controller.params.guide_rate_arcsec_s,
            cal_dec_deg: self.calib_matrix.cal_dec_deg,
            ra_hours: self.mount_state.ra_hours,
            dec_deg: self.mount_state.dec_deg,
            pier_side: self.mount_state.side_of_pier,
            agg_ra: self.controller.params.aggression_ra,
            agg_dec: self.controller.params.aggression_dec,
            min_move_as: self.controller.params.min_move_arcsec,
            backlash_ms: self.controller.params.dec_backlash_ms,
        };
        let _ = self.phd2_logger.begin_session(&hdr);
    }

    pub(in crate::ui) fn apply_wizard_results(&mut self) {
        let rep = self.wizard.report.clone();
        self.controller.params.min_move_arcsec = rep.rec_min_move_arcsec;
        self.controller.params.aggression_ra = rep.rec_aggression_ra;
        self.controller.params.aggression_dec = rep.rec_aggression_dec;
        self.controller.params.guide_rate_arcsec_s = rep.measured_guide_rate_as_s;
        self.controller.params.guide_rate_dec_arcsec_s = dec_rate_from_calibration(
            rep.cal_dec_px_per_s * self.plate_scale(),
            rep.measured_guide_rate_as_s,
        );
        self.controller.params.dec_backlash_ms = rep.dec_backlash_ms;
        append_session_log(
            if rep.dec_clear_ok { "CAL" } else { "WARN" },
            &format!(
                "DEC backlash clearing: {} after {:.0} ms North",
                if rep.dec_clear_ok {
                    "cleared"
                } else {
                    "NOT cleared"
                },
                rep.dec_clear_ms
            ),
        );
        self.controller.seed_pa_drift(rep.dec_drift_arcsec_min);
        self.calib_matrix = rep.matrix;
        self.calib_matrix.cal_rotator_deg = self.current_rotator_deg();
        self.calib_health.clear_warning();
        self.run_focal_check(&rep);

        self.ppec
            .set_periods(rep.fast_pe_period_s, rep.slow_pe_period_s);
        self.ppec
            .seed_from_unguided(&rep.pe_samples, rep.fast_pe_valid, rep.slow_pe_valid);
        self.ppec_enabled = true;
        self.reset_temporal_state();
        self.hotpixel_clean_enabled = true;
        self.save_config();

        let fast_pe = if rep.fast_pe_valid {
            format!("{:.1}s", rep.fast_pe_period_s)
        } else {
            t("off", "aus").to_string()
        };
        self.status_line = l10n!(
            "Calibrated: Angle {:.1}° | Backlash {:.0} ms | {} HP | PPEC {} & {:.0}s",
            "Kalibriert: Winkel {:.1}° | Backlash {:.0} ms | {} HP | PPEC {} & {:.0}s",
            rep.camera_angle_deg,
            rep.dec_backlash_ms,
            rep.hot_pixels.len(),
            fast_pe,
            rep.slow_pe_period_s
        );
        let summary = CalibSummary {
            east_unit: rep.matrix.east_unit,
            north_unit: rep.matrix.north_unit,
            ra_rate_as_s: rep.measured_guide_rate_as_s,
            dec_rate_as_s: rep.cal_dec_px_per_s * self.plate_scale(),
            ra_dist_px: rep.cal_ra_dist_px,
            dec_dist_px: rep.cal_dec_dist_px,
            dec_deg: self.mount_state.connected.then_some(rep.matrix.cal_dec_deg),
            pier_side: rep.matrix.cal_pier_side,
        };
        self.finish_calibration(summary, rep.dec_clear_ok);
    }

    /// Nach jeder Kalibrierung (Assistent oder QuickCal): gegen die gespeicherte prüfen, Befunde
    /// melden und die neue als calibration.toml speichern.
    pub(in crate::ui) fn finish_calibration(&mut self, cur: CalibSummary, dec_backlash_cleared: bool) {
        let (focal, pixel, bin) = (
            self.cfg.optics.focal_length_mm,
            self.cfg.optics.pixel_size_um,
            self.cfg.hardware.camera_binning,
        );
        let prev = self
            .stored_calibration
            .filter(|s| s.matches_equipment(focal, pixel, bin))
            .map(|s| CalibSummary {
                east_unit: s.east_unit,
                north_unit: s.north_unit,
                ra_rate_as_s: s.ra_rate_as_s,
                dec_rate_as_s: s.dec_rate_as_s,
                ra_dist_px: s.ra_dist_px,
                dec_dist_px: s.dec_dist_px,
                dec_deg: s.dec_known.then_some(s.cal_dec_deg),
                pier_side: s.cal_pier_side,
            });
        self.calib_issues = calib_check::check(&cur, prev.as_ref());
        for issue in &self.calib_issues {
            append_session_log("WARN", &cal_issue_text(issue));
        }
        let quality = calib_check::assess(&cur, &self.calib_issues, dec_backlash_cleared);
        append_session_log(
            "CAL",
            &format!(
                "Calibration quality: {:?} (axes {:.1} deg off perpendicular, RA {:.1} px, DEC {:.1} px)",
                quality.grade, quality.ortho_err_deg, quality.ra_dist_px, quality.dec_dist_px
            ),
        );
        self.calib_quality = Some(quality);
        if let Some(first) = self.calib_issues.first() {
            self.status_line = format!("⚠ {}", cal_issue_text(first));
        }

        let stored = StoredCalibration {
            east_unit: self.calib_matrix.east_unit,
            north_unit: self.calib_matrix.north_unit,
            cal_dec_deg: self.calib_matrix.cal_dec_deg,
            cal_pier_side: self.calib_matrix.cal_pier_side,
            cal_rotator_deg: self.calib_matrix.cal_rotator_deg,
            dec_known: cur.dec_deg.is_some(),
            ra_rate_as_s: self.controller.params.guide_rate_arcsec_s,
            dec_rate_as_s: cur.dec_rate_as_s.max(0.0),
            ra_dist_px: cur.ra_dist_px,
            dec_dist_px: cur.dec_dist_px,
            dec_backlash_ms: self.controller.params.dec_backlash_ms,
            focal_length_mm: focal,
            pixel_size_um: pixel,
            binning: bin,
            unix_time_s: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        };
        if !stored.is_plausible() {
            return;
        }
        match stored.save(self.calibration_file()) {
            Ok(()) => self.stored_calibration = Some(stored),
            Err(e) => append_session_log("WARN", &format!("calibration.toml: {e}")),
        }
    }

    /// Vergleicht die eingetragene Brennweite mit der aus der Kalibrierung gemessenen
    /// (Guide-Rate laut Montierung gegen Sterngeschwindigkeit in Pixeln).
    fn run_focal_check(&mut self, rep: &crate::ui::wizard::CalibrationReport) {
        let positive = |v: f64| (v > 0.0).then_some(v);
        let check = check_focal_length(
            positive(rep.cal_ra_px_per_s),
            positive(rep.cal_dec_px_per_s),
            rep.matrix.cal_dec_deg,
            self.mount_state.guide_rate_ra_as_s,
            self.mount_state.guide_rate_dec_as_s,
            self.cfg.optics.pixel_size_um,
            self.cfg.optics.focal_length_mm,
        );
        let Some(c) = check else {
            self.focal_warning = None;
            append_session_log(
                "INFO",
                "Focal length check not possible (mount reports no guide rate, or too little star motion).",
            );
            return;
        };
        let axis = match c.axis {
            FocalAxis::Ra => "RA".to_string(),
            FocalAxis::Dec => "DEC".to_string(),
            FocalAxis::Both => format!(
                "RA {:.0} mm, DEC {:.0} mm",
                c.ra_mm.unwrap_or(0.0),
                c.dec_mm.unwrap_or(0.0)
            ),
        };
        append_session_log(
            if c.is_significant() { "WARN" } else { "INFO" },
            &format!(
                "Focal length check ({axis}): measured {:.0} mm, configured {:.0} mm, deviation {:+.1} %",
                c.measured_mm,
                c.configured_mm,
                c.deviation() * 100.0
            ),
        );
        self.focal_warning = c.is_significant().then_some(c);
    }

    /// Übernimmt die gemessene Brennweite. Die gemessene Guide-Rate wurde mit dem alten Maßstab in
    /// Bogensekunden umgerechnet und wird mitskaliert, damit die Pulslängen unverändert stimmen.
    pub(in crate::ui) fn apply_measured_focal_length(&mut self) {
        let Some(c) = self.focal_warning.take() else {
            return;
        };
        let old = self.cfg.optics.focal_length_mm.max(1.0);
        let new = c.measured_mm.round().max(1.0);
        self.cfg.optics.focal_length_mm = new;
        self.controller.params.guide_rate_arcsec_s *= old / new;
        self.controller.params.guide_rate_dec_arcsec_s *= old / new;
        self.save_config();
        append_session_log(
            "INFO",
            &format!("Brennweite übernommen: {old:.0} mm -> {new:.0} mm"),
        );
        self.status_line = l10n!(
            "Focal length set to {new:.0} mm. Recalibrate for exact PPEC values.",
            "Brennweite auf {new:.0} mm gesetzt. Für exakte PPEC-Werte neu kalibrieren.",
            new = new,
        );
    }

    /// Bestimmt den aktuellen Live-Zustand des Argus-Auges (Kopfzeile + Windows-Taskleiste).
    pub(in crate::ui) fn current_eye_mode(&self) -> EyeMode {
        // 0) Willkommens-Tour: freundlich offenes Auge, das dem Nutzer die Oberfläche zeigt
        //    (auch wenn bei der Erstinstallation noch "kein Modell" als Fehler ansteht)
        if self.welcome.active {
            return EyeMode::Guiding;
        }
        if self.last_error.is_some() {
            return EyeMode::Error;
        }
        // 1) Einrichtungs-Assistent (exakt 4 Phasen -> 4 Iris-Bögen + fließende Sinuswelle)
        if self.wizard.is_running() {
            let step = match self.wizard.phase {
                WizardPhase::HotPixels => 1,
                WizardPhase::Seeing => 2,
                WizardPhase::MountCal => 3,
                WizardPhase::PeriodicError => 4,
                _ => 1,
            };
            return EyeMode::Learning { step };
        }
        // 2) Post-Slew PPEC Phase-Re-Lock
        if self.sidereal_relock_active {
            let st = self.ppec.relock_status();
            let frac = (st.elapsed_s / st.max_s.max(1.0)).clamp(0.0, 1.0);
            let step = ((frac * 4.0).ceil() as u8).clamp(1, 4);
            return EyeMode::Learning { step };
        }
        // 3) Dark-Library / Sensor-Rausch-Scan
        if self.dark_cal.is_scanning() {
            let (got, tot) = self.dark_cal.progress();
            let frac = got as f64 / tot.max(1) as f64;
            let step = ((frac * 4.0).ceil() as u8).clamp(1, 4);
            return EyeMode::Learning { step };
        }
        // 4) Optik-Finetuning
        if self.v3_finetune.is_running() {
            return EyeMode::Learning { step: 2 };
        }
        // 5) Wolken-Blindflug oder Schwenk bei aktivem Guiding
        if (self.orchestrator.active && self.cloud_lost_since.is_some())
            || (self.mount_state.slewing && (self.guiding_before_slew || self.orchestrator.active))
        {
            return EyeMode::Blind;
        }
        // 6) Rechtsklick-Stern-Kandidaten-Analyse (Argus schaut neugierig rüber zum Inspektor!)
        if self.star_scan.as_ref().is_some_and(|s| !s.done) {
            return EyeMode::Scanning { glance_right: true };
        }
        // 7) Kometen-Vektor-Messung (kein kurzes Aufzucken mehr beim bloßen Loop-Start vor Frame #1)
        if self
            .comet_tracker
            .as_ref()
            .is_some_and(|ct| ct.phase == CometPhase::Measuring)
        {
            return EyeMode::Scanning {
                glance_right: false,
            };
        }
        // 8) Kometen-/Asteroiden-Vektor gelockt -> Sternschnuppen-Pupille!
        if self.orchestrator.active
            && !self.paused
            && self
                .comet_tracker
                .as_ref()
                .is_some_and(|ct| ct.phase == CometPhase::VectorLocked)
        {
            return EyeMode::Comet;
        }
        // 9) KI-X-Ray Entwickler-Debugging aktiv
        if self.viewport.debug_ai_overlay {
            return EyeMode::Debug;
        }
        // 10) Normales aktives Guiding -> offenes Eisblau-Auge mit Leitstern
        if self.orchestrator.active && !self.paused {
            return EyeMode::Guiding;
        }
        // 11) Standard: Standby / Pause -> geschlossenes Auge
        EyeMode::Standby
    }
}
