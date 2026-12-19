//! Guiding-Schritt pro Frame: Lock-Shift, Orchestrator-Messung, Regler/PPEC/Korrektor, Pulse, GuideLog,
//! sowie Wolken-Blindflug bzw. Star-Lost-Behandlung und Stern-Erkennung ohne aktives Guiding.

use crate::control::calib_health::CalibWarning;
use crate::control::corrector::{CorrectorInput, TemporalMode};
use crate::control::guidelog::GuideLogStep;
use crate::control::kalman::{FrameVerdict, MIN_PULSE_MS};
use crate::hardware::CameraFrame;
use crate::hardware::nina_bridge::GuideStarStats;
use crate::ui::star_tracking::measure_local_star;
use crate::orchestrator::fusion::GuideMeasurement;
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::{l10n, t};
use crate::ui::star_tracking::CometPhase;
use crate::vision::detector::detect_stars;
use std::time::Instant;

impl ArgusApp {
    pub(in crate::ui) fn handle_all_stars_lost(&mut self, frame: &CameraFrame) {
        // Alle Sterne durch Wolken verdeckt -> V4-Gedächtnis einfrieren & Blind-PPEC+Drift-Überbrückung!
        self.orchestrator.freeze_memory = true;
        self.calib_health.reset();
        // Wolken unterbrechen die Messung des Guiding Assistant: bisherige Daten auswerten
        if self.assistant.is_some() {
            self.finish_assistant();
        }
        if self.polar_run.is_some() {
            self.finish_polar_run();
        }
        let lost_t0 = *self.cloud_lost_since.get_or_insert_with(Instant::now);
        let cloud_s = lost_t0.elapsed().as_secs_f64();
        // Läuft gerade QuickCal: kein Blindflug mit unbekannten Achsen, Ausfall nur zählen
        let quick_cal_running = self.quick_cal.is_some();
        self.quick_cal_missed_frame();

        if let Some(ref mut st) = self.settling {
            st.total_frames += 1;
            st.dropped_frames += 1;
            st.in_range_since = None;
            self.nina_bridge.broadcast_settling(
                99.0,
                0.0,
                st.params.time_s,
                false,
            );
            if st.started_at.elapsed().as_secs_f64() >= st.params.timeout_s {
                let (tf, df) = (st.total_frames, st.dropped_frames);
                self.settling = None;
                self.nina_bridge.broadcast_settle_done_status(
                    1,
                    Some("Settling Timeout (Wolken / Sternverlust)"),
                    tf,
                    df,
                );
            }
        }

        if !self.paused
            && !self.sidereal_relock_active
            && !quick_cal_running
            && self.cloud_coasting_enabled
            && self.controller.params.enabled
        {
            let t_s = self.master_clock.elapsed().as_secs_f64();
            let ff_as = if self.ppec_enabled {
                self.ppec.predict_blind_feedforward(t_s, frame.exposure_s)
            } else {
                0.0
            };
            self.last_ppec_ff_arcsec = ff_as;
            let mut pulse = self.controller.blind_coast_step(
                ff_as,
                frame.exposure_s,
                cloud_s,
            );
            let cos_scale = if self.mount_state.connected {
                self.calib_matrix
                    .ra_cos_dec_scale(self.mount_state.dec_deg)
            } else {
                1.0
            };
            let max_ra = self.controller.params.max_ra_ms as f64;
            let scaled_ra_ms = ((pulse.ra_signed_ms as f64) * cos_scale)
                .round()
                .clamp(-max_ra, max_ra)
                as i32;
            if scaled_ra_ms.unsigned_abs() >= MIN_PULSE_MS {
                pulse.ra_dir =
                    Some(if scaled_ra_ms > 0 { 2 } else { 3 });
                pulse.ra_ms = scaled_ra_ms.unsigned_abs();
                pulse.ra_signed_ms = scaled_ra_ms;
            } else {
                pulse.ra_dir = None;
                pulse.ra_ms = 0;
                pulse.ra_signed_ms = 0;
            }

            if pulse.ra_dir.is_some() || pulse.dec_dir.is_some() {
                self.cloud_coasting_pulses += 1;
                self.send_pulse_logged(
                    "BLIND",
                    pulse.ra_dir,
                    pulse.ra_ms,
                    pulse.dec_dir,
                    pulse.dec_ms,
                    format!("Wolken-Coasting {:.0}s | PPEC {:+.2}\"", cloud_s, ff_as),
                );
            }
            self.status_line = if cloud_s <= 180.0 {
                l10n!(
                    "☁ Cloud Coasting (Blind PPEC + Drift, {:.0}s | {} pulses)",
                    "☁ Wolken-Überbrückung (Blind PPEC + Drift, {:.0}s | {} Pulse)",
                    cloud_s,
                    self.cloud_coasting_pulses,
                )
            } else {
                let err_msg = l10n!(
                    "Star-Lost Error: Clouds > 180s — blind coasting paused ({:.0}s)",
                    "Sternverlust-Fehler: Wolken > 180s — Überbrückung pausiert ({:.0}s)",
                    cloud_s,
                );
                if self.last_error.is_none() {
                    append_session_log("ERROR", &err_msg);
                    self.last_error = Some(err_msg.clone());
                }
                self.save_starlost_diagnostic(frame, cloud_s, &err_msg);
                format!("☁ {err_msg}")
            };
        } else {
            self.status_line = l10n!(
                "☁ All stars obscured ({:.0}s) — waiting for clear sky...",
                "☁ Alle Sterne verdeckt ({:.0}s) — warte auf klare Sicht...",
                cloud_s,
            );
            // Ohne Blind-Coasting: nach 8 s echtem Totalverlust in Error-State + 1× Diagnose-FITS!
            if cloud_s >= 8.0 && !self.paused && !self.sidereal_relock_active {
                let err_msg = l10n!(
                    "Star-Lost Error: All stars lost for {:.0}s (cloud coasting disabled)",
                    "Sternverlust-Fehler: Alle Sterne seit {:.0}s verloren (Wolken-Überbrückung aus)",
                    cloud_s,
                );
                if self.last_error.is_none() {
                    append_session_log("ERROR", &err_msg);
                    self.last_error = Some(err_msg.clone());
                }
                self.save_starlost_diagnostic(frame, cloud_s, &err_msg);
            }
        }
        self.nina_bridge
            .broadcast_star_lost(frame.frame_id, &self.status_line);
    }

    /// Echter 31×31-Ausschnitt um den ersten aktiven Stern für N.I.N.A. (`get_star_image`).
    fn publish_nina_star_thumbnail(&self, frame: &CameraFrame) {
        const SIDE: usize = 31;
        if self.nina_bridge.client_count() == 0 || frame.width < SIDE || frame.height < SIDE {
            return;
        }
        let Some(slot) = self
            .orchestrator
            .slots
            .iter()
            .find(|s| !s.banned && !s.gated_out)
        else {
            return;
        };
        let half = (SIDE / 2) as f32;
        let x0 = (slot.pred_x - half).round().clamp(0.0, (frame.width - SIDE) as f32) as usize;
        let y0 = (slot.pred_y - half).round().clamp(0.0, (frame.height - SIDE) as f32) as usize;
        let mut pixels = Vec::with_capacity(SIDE * SIDE);
        for y in y0..y0 + SIDE {
            pixels.extend_from_slice(&frame.pixels[y * frame.width + x0..y * frame.width + x0 + SIDE]);
        }
        self.nina_bridge.update_star_thumbnail(
            SIDE,
            pixels,
            (slot.pred_x - x0 as f32) as f64,
            (slot.pred_y - y0 as f32) as f64,
        );
    }

    pub(in crate::ui) fn apply_guide_measurement(&mut self, frame: &CameraFrame, plate_scale: f64, mut meas: GuideMeasurement) {
        self.diag_dumped_for_current_loss = false;
        let star = self.primary_star_stats(frame);
        if self.cfg.guiding.auto_exposure_enabled {
            let ae_stars = detect_stars(frame, 16);
            self.evaluate_auto_exposure(&ae_stars);
        }
        // Opt-In anonymisierte Trainingsdaten (32×32 Stern-Patch alle 10s, nur wenn Nutzer zugestimmt hat)
        if self.cfg.cloud.training_opt_in && !self.paused && self.settling.is_none() {
            if let Some(slot) = self
                .orchestrator
                .slots
                .iter()
                .find(|s| !s.banned && !s.gated_out)
            {
                let seeing_as = slot.seeing_rms_px * plate_scale as f32;
                let fwhm_est = (slot.seeing_rms_px * 2.355).max(1.0);
                let snr_est = (1.0 / slot.sigma_x.hypot(slot.sigma_y).max(0.01)).min(250.0);
                self.training_collector.maybe_capture_star_patch(
                    &frame.pixels,
                    frame.width,
                    frame.height,
                    slot.pred_x,
                    slot.pred_y,
                    fwhm_est,
                    snr_est,
                    slot.pred_x - slot.anchor_x,
                    slot.pred_y - slot.anchor_y,
                    seeing_as,
                    frame.exposure_s,
                    plate_scale,
                    &self.cfg.optics.telescope_type,
                    &self.cfg.optics.filter_type,
                );
            }
        }
        self.publish_nina_star_thumbnail(frame);
        if self.cloud_lost_since.take().is_some() {
            self.cloud_coasting_pulses = 0;
            self.controller.recover_from_cloud();
            self.status_line = t(
                "☀ Stars returned — optical guiding active again",
                "☀ Sterne zurück — Optisches Guiding wieder aktiv",
            )
            .into();
        }

        // Rohe Sensor-Ablage für QuickCal, bevor die Matrix sie dreht
        let (sensor_dx, sensor_dy) = (meas.ra_arcsec as f64, meas.dec_arcsec as f64);
        // Ohne Kalibrierung misst QuickCal die Achsen beim Guiden (nicht in Pause / Re-Lock)
        if self.paused || self.sidereal_relock_active {
            self.quick_cal = None;
        } else {
            self.ensure_quick_cal();
        }
        let quick_cal_running = self.quick_cal.is_some();

        // Sensor-(dx, dy) über 2D-Kalibrierungsmatrix & Pier-Seite auf RA/DEC drehen!
        let (ra_m, dec_m) = self.active_calib_matrix().sensor_to_mount(
            meas.ra_arcsec as f64,
            meas.dec_arcsec as f64,
            self.mount_state.side_of_pier,
            self.auto_pier_flip,
        );
        meas.ra_arcsec = ra_m as f32;
        meas.dec_arcsec = dec_m as f32;

        // Echtes N.I.N.A.-Settling überwachen (pixels / time / timeout). Während QuickCal
        // läuft die Uhr nicht: erst kalibrieren, dann beruhigen.
        if quick_cal_running {
            if let Some(ref mut st) = self.settling {
                st.total_frames += 1;
                st.started_at = Instant::now();
                st.in_range_since = None;
                self.nina_bridge.broadcast_settling(
                    ra_m.hypot(dec_m) / plate_scale.max(0.01),
                    0.0,
                    st.params.time_s,
                    true,
                );
            }
        } else if let Some(ref mut st) = self.settling {
            let now = Instant::now();
            let dist_px = ra_m.hypot(dec_m) / plate_scale.max(0.01);
            st.total_frames += 1;
            st.last_dist_px = dist_px;
            if dist_px <= st.params.pixels {
                st.in_range_since.get_or_insert(now);
            } else {
                st.in_range_since = None;
            }
            let in_range_s = st
                .in_range_since
                .map(|t| now.duration_since(t).as_secs_f64())
                .unwrap_or(0.0);
            let elapsed_s = now.duration_since(st.started_at).as_secs_f64();
            self.nina_bridge.broadcast_settling(
                dist_px,
                in_range_s,
                st.params.time_s,
                true,
            );
            if in_range_s >= st.params.time_s {
                let (tf, df) = (st.total_frames, st.dropped_frames);
                self.settling = None;
                self.nina_bridge
                    .broadcast_settle_done_status(0, None, tf, df);
                self.status_line = t(
                    "✅ N.I.N.A. settling complete",
                    "✅ N.I.N.A. Beruhigung abgeschlossen",
                )
                .into();
            } else if elapsed_s >= st.params.timeout_s {
                let (tf, df) = (st.total_frames, st.dropped_frames);
                self.settling = None;
                self.nina_bridge.broadcast_settle_done_status(
                    1,
                    Some(t("Settling timeout exceeded", "Beruhigungs-Timeout überschritten")),
                    tf,
                    df,
                );
                self.status_line =
                    "⚠ N.I.N.A. Settling Timeout".into();
            }
        }

        // Beim Dithern / Settling springt der Lock-Punkt absichtlich: dann kein Ausreißer-Test
        self.controller.gate_suspended = self.settling.is_some();

        if quick_cal_running {
            self.quick_cal_frame(sensor_dx, sensor_dy);
        } else if !self.paused
            && !self.sidereal_relock_active
            // Der KI-Korrektor glättet die Messung vor dem Kalman: dort passt der Test nicht
            && self.temporal_mode == TemporalMode::ClassicKalman
            && self.controller.screen(
                ra_m,
                dec_m,
                meas.sigma_ra_arcsec as f64,
                meas.sigma_dec_arcsec as f64,
                frame.exposure_s,
            ) == FrameVerdict::Reject
        {
            // Messung passt nicht zur Vorhersage (Satellit, Hotpixel, Windstoß im Bild):
            // Filter nur fortschreiben, keinen Puls senden
            self.controller.skip_frame(frame.exposure_s);
            self.last_applied_ra_arcsec = 0.0;
            self.last_applied_dec_arcsec = 0.0;
            self.last_ppec_ff_arcsec = 0.0;
            append_session_log(
                "INFO",
                &format!("Frame rejected (outlier): RA {ra_m:+.2}\" DEC {dec_m:+.2}\""),
            );
        } else if self.sidereal_relock_active {
            // Modus "Sidereal Phase-Re-Lock": Montierung läuft frei auf Sidereal Rate,
            // V4 wärmt sich auf den neuen Sternen auf UND PPEC mappt die reine Himmelskurve
            // auf die bekannte Montierungs-Signatur!
            let t_s = self.master_clock.elapsed().as_secs_f64();
            let locked = self.ppec.feed_relock_sample(t_s, ra_m);
            self.last_applied_ra_arcsec = 0.0;
            self.last_applied_dec_arcsec = 0.0;
            self.last_ppec_ff_arcsec = 0.0;
            if locked {
                self.sidereal_relock_active = false;
                self.orchestrator.rezero_anchors_to_current();
                self.controller.reset();
                self.corrector.reset();
                let st = self.ppec.relock_status();
                self.status_line = format!("✅ {}", st.status_text);
            }
        } else if !self.paused {
            // Guiding Assistant: Ablage mitschreiben, Pulsausgabe nur für dieses Bild pausieren
            // (am Ende des Zweigs wiederhergestellt, kann also nicht hängen bleiben)
            let output_enabled = self.controller.params.enabled;
            if let Some(ga) = self.assistant.as_mut() {
                ga.push(self.master_clock.elapsed().as_secs_f64(), ra_m, dec_m);
                self.controller.params.enabled = false;
            }
            // Polausrichtung: DEC-Drift frei laufen lassen, RA weiter führen. Ein Dither
            // verschiebt den Lock-Punkt und würde die Gerade zerreißen: dann abbrechen.
            if self.polar_run.is_some() && self.settling.is_some() {
                self.cancel_polar_run(t("dither during the measurement", "Dither während der Messung"));
            }
            if let Some(run) = self.polar_run.as_mut() {
                run.run.push(self.master_clock.elapsed().as_secs_f64(), dec_m);
            }
            self.controller.dec_output_paused = self.polar_run.is_some();
            // Umschaltbare zeitliche Korrektur: Klassisch (Kalman) vs. Stage-3 KI-Korrektor
            let (eff_ra, eff_dec) = match self.temporal_mode {
                TemporalMode::ClassicKalman => {
                    self.controller.params.use_kalman =
                        self.use_kalman_pref;
                    (ra_m, dec_m)
                }
                TemporalMode::NeuralCorrector => {
                    // Stage-3 KI entstört die Messung und arbeitet MIT Kalman zusammen!
                    self.controller.params.use_kalman =
                        self.use_kalman_pref;
                    self.corrector.correct(CorrectorInput {
                        meas_ra: ra_m,
                        meas_dec: dec_m,
                        sigma_ra: meas.sigma_ra_arcsec as f64,
                        sigma_dec: meas.sigma_dec_arcsec as f64,
                        prev_pulse_ra: self.last_applied_ra_arcsec,
                        prev_pulse_dec: self.last_applied_dec_arcsec,
                        ppec_ff_ra: self.last_ppec_ff_arcsec,
                        dt_s: frame.exposure_s,
                        used_ratio: meas.used_slots as f64
                            / meas.total_slots.max(1) as f64,
                        ppec_active: self.ppec_enabled,
                    })
                }
            };

            let mut pulse = self.controller.step(
                eff_ra,
                eff_dec,
                meas.sigma_ra_arcsec as f64,
                meas.sigma_dec_arcsec as f64,
                frame.exposure_s,
            );

            // cos(Dec)-Skalierung für RA-Pulse
            let cos_scale = if self.mount_state.connected {
                self.calib_matrix
                    .ra_cos_dec_scale(self.mount_state.dec_deg)
            } else {
                1.0
            };

            let mut ff_as = 0.0;
            let mut ff_ms = 0_i32;
            if self.ppec_enabled && self.controller.params.enabled {
                let t_s = self.master_clock.elapsed().as_secs_f64();
                ff_as = self.ppec.update_and_predict(
                    t_s,
                    frame.exposure_s,
                    ra_m,
                    self.last_applied_ra_arcsec,
                );
                let rate =
                    self.controller.params.guide_rate_arcsec_s.max(0.5);
                ff_ms = (ff_as / rate * 1000.0).round() as i32;
                pulse.ra_signed_ms += ff_ms;
            }
            self.last_ppec_ff_arcsec = ff_as;

            // Maximalpuls gilt für den fertigen Puls (Regler + PPEC, nach cos(Dec))
            let max_ra = self.controller.params.max_ra_ms as f64;
            let ra_unclamped = ((pulse.ra_signed_ms as f64) * cos_scale).round();
            if ra_unclamped.abs() > max_ra {
                self.controller.last_ra_limited = true;
            }
            let scaled_ra_ms = ra_unclamped.clamp(-max_ra, max_ra) as i32;
            pulse.ra_signed_ms = scaled_ra_ms;
            let ra_sent = scaled_ra_ms.unsigned_abs() >= MIN_PULSE_MS;
            if ra_sent {
                pulse.ra_dir =
                    Some(if scaled_ra_ms > 0 { 2 } else { 3 });
                pulse.ra_ms = scaled_ra_ms.unsigned_abs();
            } else {
                // Zu kurz -> nicht gesendet. Auch der vorzeichenbehaftete Wert muss 0 sein, sonst
                // rechnen PPEC, Stage-3 und Graph mit einem Puls, der nie stattgefunden hat.
                pulse.ra_dir = None;
                pulse.ra_ms = 0;
                pulse.ra_signed_ms = 0;
            }

            // Effektive Himmels-Verschiebung in RA & DEC für PPEC / Stage-3 rückrechnen
            let guide_rate = self.controller.params.guide_rate_arcsec_s;
            self.last_applied_ra_arcsec =
                (pulse.ra_signed_ms as f64 / 1000.0) * guide_rate / cos_scale;
            // Kalman bekommt nur den gesendeten Regler-Anteil: der PPEC-Anteil hebt den
            // (nicht modellierten) periodischen Fehler auf und bewegt den Stern netto nicht.
            let ff_sent_as = if ra_sent {
                ff_ms as f64 / 1000.0 * guide_rate
            } else {
                0.0
            };
            self.controller
                .commit_applied_ra(self.last_applied_ra_arcsec - ff_sent_as);
            self.last_applied_dec_arcsec =
                (pulse.dec_signed_ms as f64 / 1000.0)
                    * self.controller.params.dec_rate();

            meas.pulse_ra_ms = pulse.ra_signed_ms;
            meas.pulse_dec_ms = pulse.dec_signed_ms;

            // Wie PHD2: Liegen Pulse mehrmals in Folge am Maximum, reicht die Grenze nicht.
            // Beim Dithern sind lange Pulse gewollt, dann zählt die Serie nicht.
            let (ra_lim, dec_lim) = if self.settling.is_some() {
                (false, false)
            } else {
                (self.controller.last_ra_limited, self.controller.last_dec_limited)
            };
            if let Some(w) = self.controller.note_limits(ra_lim, dec_lim)
                && self.last_limit_warning.is_none_or(|t| t.elapsed().as_secs() >= 30)
            {
                self.last_limit_warning = Some(Instant::now());
                let msg = limit_warning_text(
                    w.ra,
                    w.dec,
                    self.controller.params.max_ra_ms,
                    self.controller.params.max_dec_ms,
                );
                append_session_log("WARN", &msg);
                self.status_line = format!("⚠ {msg}");
            }

            // Passt die Kalibrierung noch? Beim Dithern springt der Lock-Punkt, das ist keine
            // Wirkung der Pulse: dann die Historie verwerfen.
            if self.settling.is_some() {
                self.calib_health.reset();
            } else if let Some(w) = self.calib_health.push(
                ra_m,
                dec_m,
                self.last_applied_ra_arcsec,
                self.last_applied_dec_arcsec,
            ) {
                let msg = calib_warning_text(w);
                append_session_log("WARN", &msg);
                self.status_line = format!("⚠ {msg}");
            }

            // PHD2-kompatibles GuideLog mitschreiben (Distanzen in Pixeln!)
            let inv_ps = 1.0 / plate_scale.max(0.01);
            let avg_snr = self
                .detected_stars
                .iter()
                .take(meas.used_slots.max(1))
                .map(|s| s.snr as f64)
                .sum::<f64>()
                / meas.used_slots.max(1) as f64;
            self.phd2_logger.log_step(GuideLogStep {
                frame: frame.frame_id,
                time_s: 0.0,
                dx_px: ra_m * inv_ps,
                dy_px: dec_m * inv_ps,
                ra_raw_px: ra_m * inv_ps,
                dec_raw_px: dec_m * inv_ps,
                ra_guide_px: eff_ra * inv_ps,
                dec_guide_px: eff_dec * inv_ps,
                ra_ms: pulse.ra_ms,
                ra_dir: pulse.ra_dir,
                dec_ms: pulse.dec_ms,
                dec_dir: pulse.dec_dir,
                star_mass: star.mass.round().clamp(0.0, u32::MAX as f64) as u32,
                snr: if star.snr > 0.0 { star.snr.clamp(1.0, 999.0) } else { avg_snr.clamp(1.0, 999.0) },
                error_code: 0,
            });

            if pulse.ra_dir.is_some() || pulse.dec_dir.is_some() {
                let bl_tag = if self.controller.last_backlash_kick_ms > 0 {
                    format!(" | BL +{}ms", self.controller.last_backlash_kick_ms)
                } else {
                    String::new()
                };
                let note = format!(
                    "RA {:+.2}\" DEC {:+.2}\" | PPEC {:+.2}\"{}",
                    ra_m, dec_m, ff_as, bl_tag
                );
                let src = if self.settling.is_some() {
                    "SETTLE"
                } else {
                    "GUIDE"
                };
                self.send_pulse_logged(
                    src,
                    pulse.ra_dir,
                    pulse.ra_ms,
                    pulse.dec_dir,
                    pulse.dec_ms,
                    note,
                );
            }
            self.controller.params.enabled = output_enabled;
            if self
                .assistant
                .as_ref()
                .is_some_and(|ga| ga.duration_s() >= crate::control::assistant::MAX_DURATION_S)
            {
                self.finish_assistant();
            }
            if self.polar_run.as_ref().is_some_and(|r| {
                r.run.duration_s() >= crate::control::polar_drift::MAX_DURATION_S
            }) {
                self.finish_polar_run();
            }
        } else {
            self.last_applied_ra_arcsec = 0.0;
            self.last_applied_dec_arcsec = 0.0;
            self.last_ppec_ff_arcsec = 0.0;
        }

        self.nina_bridge.publish_guide_step(
            meas.frame_id,
            meas.ra_arcsec,
            meas.dec_arcsec,
            meas.pulse_ra_ms,
            meas.pulse_dec_ms,
            plate_scale,
            star,
        );
        self.last_guide_meas = Some(meas);
        self.graph_panel.push(meas);
    }

    pub(in crate::ui) fn detect_stars_without_guiding(&mut self, frame: &CameraFrame) {
        let target_stars = self
            .model_mgr
            .recommended_stars_for_budget(self.cfg.model.frame_budget_ms)
            .map(|(n, _)| n)
            .unwrap_or(10)
            .min(self.cfg.model.max_stars);
        let raw_stars = detect_stars(frame, target_stars);
        self.detected_stars = self.orchestrator.filter_banned_stars(&raw_stars);
        self.evaluate_auto_exposure(&self.detected_stars.clone());

        // Auto-Lock für Sidereal Phase-Re-Lock direkt auf dem ersten sauberen Bild nach dem Schwenk
        if self.sidereal_relock_active
            && !self.mount_state.slewing
            && !self.detected_stars.is_empty()
        {
            if let Some((seq_len, patch_size)) = self
                .model_mgr
                .active_manifest()
                .map(|m| (m.seq_len, m.patch_size))
            {
                self.graph_panel.clear();
                self.controller.reset();
                self.corrector.reset();
                self.orchestrator.lock_stars(
                    &self.detected_stars,
                    seq_len,
                    patch_size,
                );
            }
        }
    }

    pub(in crate::ui) fn run_guiding_step(&mut self, frame: &CameraFrame) {
        let plate_scale = self.plate_scale();
        // Differential Flexure / Kometen-Vektor Lock-Shift:
        // Verschiebt alle 20 Stern-Anker kontinuierlich subpixel-genau gegen das starre Mesh!
        let (mut shift_ra_as_min, mut shift_dec_as_min) =
            if self.cfg.guiding.flexure_enabled {
                (
                    self.cfg.guiding.flexure_ra_arcsec_min,
                    self.cfg.guiding.flexure_dec_arcsec_min,
                )
            } else {
                (0.0, 0.0)
            };
        if let Some(ref ct) = self.comet_tracker {
            if ct.phase == CometPhase::VectorLocked {
                // Komet bewegt sich (+ra, +dec) relativ zu Sternen -> Stern-Anker laufen (-ra, -dec)!
                shift_ra_as_min -= ct.ra_as_min;
                shift_dec_as_min -= ct.dec_as_min;
            }
        }
        // PHD2-API-Lock-Shift (N.I.N.A.): die Lock-Position wandert mit der Rate, die Anker mit ihr
        let inv_ps = 1.0 / plate_scale.max(0.01);
        let (mut sensor_dx_px_min, mut sensor_dy_px_min) = (0.0, 0.0);
        let ls = self.api_lock_shift;
        if ls.enabled {
            let to_as = if ls.pixels { plate_scale } else { 1.0 };
            if ls.sensor_axes {
                sensor_dx_px_min = ls.rate_x * to_as * inv_ps / 60.0;
                sensor_dy_px_min = ls.rate_y * to_as * inv_ps / 60.0;
            } else {
                shift_ra_as_min += ls.rate_x * to_as / 60.0;
                shift_dec_as_min += ls.rate_y * to_as / 60.0;
            }
        }
        if !self.paused
            && self.settling.is_none()
            && self.cloud_lost_since.is_none()
            && self.quick_cal.is_none()
            && (shift_ra_as_min.abs() > 1e-4
                || shift_dec_as_min.abs() > 1e-4
                || sensor_dx_px_min.abs() > 1e-6
                || sensor_dy_px_min.abs() > 1e-6)
        {
            let dt_min = frame.exposure_s.clamp(0.05, 15.0) / 60.0;
            let d_ra_as = shift_ra_as_min * dt_min;
            let d_dec_as = shift_dec_as_min * dt_min;
            let (dx_as, dy_as) = self.active_calib_matrix().mount_to_sensor(
                d_ra_as,
                d_dec_as,
                self.mount_state.side_of_pier,
                self.auto_pier_flip,
            );
            self.orchestrator.apply_lock_shift(
                (dx_as * inv_ps + sensor_dx_px_min * dt_min) as f32,
                (dy_as * inv_ps + sensor_dy_px_min * dt_min) as f32,
            );
        }
        // V4 Pause- & Dither-Schutz: Bei aktiver Pause (Autofokus) oder Settling-Bewegung
        // wird die 2D-PSF-Karte eingefroren, damit keine Bewegungsstriche sie verunreinigen!
        self.orchestrator.freeze_memory = self.paused || self.settling.is_some();
        let t_process = Instant::now();
        let result = self.orchestrator.process_frame(
            frame,
            &mut self.model_mgr,
            plate_scale,
        );
        self.prof_process_ms = t_process.elapsed().as_secs_f32() * 1000.0;
        match result {
            Ok(Some(meas)) => {
                self.apply_guide_measurement(frame, plate_scale, meas);
            }
            Ok(None) => {
                self.handle_all_stars_lost(frame);
            }
            Err(e) => {
                self.last_error = Some(format!("{}: {e:#}", t("Inference error", "Inferenz-Fehler")));
            }
        }
    }
}

/// Hinweistext zur Kalibrierungs-Warnung (Statuszeile, Log und Seitenleiste).
pub(in crate::ui) fn calib_warning_text(w: CalibWarning) -> String {
    match w {
        CalibWarning::Rotated { angle_deg } => {
            l10n!(
                "Camera rotation detected: corrections act about {angle_deg:+.0}° off. Was the camera rotated or remounted? Please recalibrate.",
                "Kamera-Drehung erkannt: Korrekturen wirken um etwa {angle_deg:+.0}° verdreht. Wurde die Kamera gedreht oder umgebaut? Bitte neu kalibrieren.",
                angle_deg = angle_deg,
            )
        }
        CalibWarning::Mirrored => t(
            "DEC corrections act in the wrong direction (e.g. after a meridian flip or a changed mount setting). Please recalibrate.",
            "DEC-Korrekturen wirken in die falsche Richtung (z. B. nach Meridian-Flip oder geänderter Montierungseinstellung). Bitte neu kalibrieren.",
        )
        .into(),
    }
}

/// Text der Warnung "Puls am Maximum" (EN/DE).
pub(in crate::ui) fn limit_warning_text(ra: bool, dec: bool, max_ra: u32, max_dec: u32) -> String {
    let axes = match (ra, dec) {
        (true, true) => format!("RA ({max_ra} ms) / DEC ({max_dec} ms)"),
        (true, false) => format!("RA ({max_ra} ms)"),
        _ => format!("DEC ({max_dec} ms)"),
    };
    l10n!(
        "{axes}: pulses repeatedly hit the maximum. Raise the max pulse or check guide rate and calibration.",
        "{axes}: Pulse liegen wiederholt am Maximum. Maximalpuls erhöhen oder Guide-Rate und Kalibrierung prüfen.",
        axes = axes,
    )
}

impl ArgusApp {
    /// Kennwerte des führenden Sterns (höchstes Hive-Gewicht unter den genutzten Sternen) im
    /// Rohbild: Fluss, SNR und HFD für GuideLog und N.I.N.A.
    pub(in crate::ui) fn primary_star_stats(&self, frame: &CameraFrame) -> GuideStarStats {
        let Some(slot) = self
            .orchestrator
            .slots
            .iter()
            .filter(|s| !s.banned && !s.gated_out && s.pred_x.is_finite() && s.pred_y.is_finite())
            .max_by(|a, b| a.hive_weight.total_cmp(&b.hive_weight))
        else {
            return GuideStarStats::default();
        };
        let m = measure_local_star(frame, slot.pred_x, slot.pred_y);
        GuideStarStats {
            mass: m.mass as f64,
            snr: m.snr as f64,
            hfd_px: m.fwhm_px as f64,
        }
    }
}
