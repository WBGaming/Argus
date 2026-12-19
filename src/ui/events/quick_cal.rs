//! Achsen-Kalibrierung während des Guidings (QuickCal), wenn ohne Assistent gestartet wurde.
//! Misst die Pulswirkung über die fusionierte Ablage aller Sterne; Regler, PPEC und
//! Kalibrierungs-Überwachung ruhen so lange.

use crate::control::calib_check::CalibSummary;
use crate::control::quick_cal::{cal_target_for_stars, CalTrailPoint, QuickCal, QuickCalFailure, QuickCalStep};
use crate::ui::ArgusApp;
use crate::ui::tabs::CalViewSnapshot;
use crate::ui::helpers::{append_session_log, dec_rate_from_calibration};
use crate::ui::i18n::{l10n, t};
use crate::ui::wizard::CalibMatrix;

impl ArgusApp {
    /// Startet QuickCal, falls ohne gültige Kalibrierung geguidet wird und noch keine läuft.
    pub(in crate::ui) fn ensure_quick_cal(&mut self) {
        if self.calib_matrix.valid || self.quick_cal.is_some() {
            return;
        }
        // Wenige Sterne: Messrauschen größer, also längere Strecke
        let stars = self.orchestrator.slots.iter().filter(|s| !s.banned).count();
        let target_px = cal_target_for_stars(self.cfg.guiding.cal_target_px, stars);
        self.quick_cal = Some(QuickCal::new(
            self.wizard.cal_pulse_ms.clamp(100, 1600),
            target_px * self.plate_scale(),
        ));
        // Mini-Ansicht: Startposition des Hauptsterns
        self.quick_cal_center = self
            .orchestrator
            .slots
            .iter()
            .find(|s| !s.banned)
            .map(|s| (s.pred_x, s.pred_y));
        self.status_line = t(
            "Not calibrated: measuring the mount axes while guiding...",
            "Nicht kalibriert: Montierungsachsen werden beim Guiden vermessen...",
        )
        .into();
        append_session_log("CAL", "QuickCal started (guiding without calibration)");
    }

    /// Ein Bild für QuickCal. `dx_as`/`dy_as`: fusionierte Ablage auf dem Sensor in Bogensekunden.
    pub(in crate::ui) fn quick_cal_frame(&mut self, dx_as: f64, dy_as: f64) {
        let Some(qc) = self.quick_cal.as_mut() else {
            return;
        };
        let step = qc.feed(dx_as, dy_as);
        self.handle_quick_cal_step(step);
    }

    /// Bild ohne verwertbare Sterne: verzögert QuickCal, nach zu vielen Ausfällen Abbruch.
    pub(in crate::ui) fn quick_cal_missed_frame(&mut self) {
        let Some(qc) = self.quick_cal.as_mut() else {
            return;
        };
        let step = qc.missed_frame();
        self.handle_quick_cal_step(step);
    }

    fn handle_quick_cal_step(&mut self, step: QuickCalStep) {
        self.last_applied_ra_arcsec = 0.0;
        self.last_applied_dec_arcsec = 0.0;
        self.last_ppec_ff_arcsec = 0.0;
        match step {
            QuickCalStep::Pulse(p) => {
                let pct = self.quick_cal.as_ref().map(|q| q.progress()).unwrap_or(0.0) * 100.0;
                let clearing = self.quick_cal.as_ref().and_then(|q| q.clearing());
                self.send_pulse_logged(
                    "CAL",
                    p.ra_dir,
                    p.ra_ms,
                    p.dec_dir,
                    p.dec_ms,
                    match clearing {
                        Some((n, max)) => format!("QuickCal DEC backlash clearing {n}/{max}"),
                        None => format!("QuickCal {pct:.0}%"),
                    },
                );
                self.status_line = match clearing {
                    Some((n, max)) => l10n!(
                        "Calibrating while guiding: clearing DEC backlash (North {n}/max. {max})",
                        "Kalibrierung beim Guiden: DEC-Getriebespiel freiräumen (Nord {n}/max. {max})",
                        n = n,
                        max = max
                    ),
                    None => l10n!(
                        "Calibrating while guiding: {pct:.0} %",
                        "Kalibrierung beim Guiden: {pct:.0} %",
                        pct = pct
                    ),
                };
            }
            QuickCalStep::Wait => {}
            QuickCalStep::Restarted { pulse_ms } => {
                append_session_log("CAL", &format!("QuickCal: too little motion, retry with {pulse_ms} ms pulses"));
                // Neu ab der aktuellen Position des Hauptsterns
                self.quick_cal_center = self
                    .orchestrator
                    .slots
                    .iter()
                    .find(|s| !s.banned)
                    .map(|s| (s.pred_x, s.pred_y));
                self.status_line = l10n!(
                    "Too little motion, recalibrating with {pulse_ms} ms pulses...",
                    "Zu wenig Bewegung, Kalibrierung neu mit {pulse_ms} ms Pulsen...",
                    pulse_ms = pulse_ms,
                );
            }
            QuickCalStep::Done(r) => {
                let ps = self.plate_scale().max(0.01);
                if let (Some(qc), Some(center)) = (self.quick_cal.take(), self.quick_cal_center.take()) {
                    let trail = qc
                        .trail()
                        .iter()
                        .map(|p| CalTrailPoint { x: p.x / ps, y: p.y / ps, seg: p.seg })
                        .collect();
                    let scale = |u: (f64, f64), d_as: f64| (u.0 * d_as / ps, u.1 * d_as / ps);
                    self.cal_view_last = Some(CalViewSnapshot {
                        center,
                        trail,
                        target_px: (qc.target_as() / ps) as f32,
                        axes: Some((scale(r.east_unit, r.ra_dist_as), scale(r.north_unit, r.dec_dist_as))),
                    });
                }
                self.calib_matrix = CalibMatrix {
                    east_unit: r.east_unit,
                    north_unit: r.north_unit,
                    cal_dec_deg: self.mount_state.dec_deg,
                    cal_pier_side: self.mount_state.side_of_pier,
                    cal_rotator_deg: self.current_rotator_deg(),
                    valid: true,
                };
                self.controller.params.guide_rate_arcsec_s = r.ra_as_per_s.clamp(1.5, 20.0);
                self.controller.params.guide_rate_dec_arcsec_s =
                    dec_rate_from_calibration(r.dec_as_per_s, self.controller.params.guide_rate_arcsec_s);
                self.reset_temporal_state();
                self.calib_health.clear_warning();
                let msg = format!(
                    "QuickCal done: angle {:.1} deg, RA {:.2}\"/s, DEC {:.2}\"/s, DEC backlash {} after {} ms North",
                    r.angle_deg,
                    r.ra_as_per_s,
                    r.dec_as_per_s,
                    if r.dec_clear_ok { "cleared" } else { "NOT cleared" },
                    r.dec_clear_ms
                );
                append_session_log(if r.dec_clear_ok { "CAL" } else { "WARN" }, &msg);
                self.status_line = l10n!(
                    "✅ Calibrated while guiding: angle {:.1}° | RA {:.2}\"/s | DEC {:.2}\"/s",
                    "✅ Beim Guiden kalibriert: Winkel {:.1}° | RA {:.2}\"/s | DEC {:.2}\"/s",
                    r.angle_deg,
                    r.ra_as_per_s,
                    r.dec_as_per_s,
                );
                self.finish_calibration(
                    CalibSummary {
                    east_unit: r.east_unit,
                    north_unit: r.north_unit,
                    ra_rate_as_s: r.ra_as_per_s,
                    dec_rate_as_s: r.dec_as_per_s,
                    ra_dist_px: r.ra_dist_as / ps,
                    dec_dist_px: r.dec_dist_as / ps,
                    dec_deg: self.mount_state.connected.then_some(self.mount_state.dec_deg),
                    pier_side: self.mount_state.side_of_pier,
                    },
                    r.dec_clear_ok,
                );
            }
            QuickCalStep::Failed(f) => {
                self.quick_cal = None;
                self.quick_cal_center = None;
                let reason = match f {
                    QuickCalFailure::NoMotion => t(
                        "the stars barely moved on guide pulses (check the guide cable / ST-4 or mount connection)",
                        "die Sterne bewegen sich bei Guide-Pulsen kaum (Guide-Kabel / ST-4 oder Montierungsverbindung prüfen)",
                    ),
                    QuickCalFailure::NotOrthogonal => t(
                        "RA and DEC moved in nearly the same direction (strong backlash or wind?)",
                        "RA und DEC bewegen sich fast in dieselbe Richtung (starkes Getriebespiel oder Wind?)",
                    ),
                    QuickCalFailure::StarsLost => t(
                        "the stars were lost for too long",
                        "die Sterne waren zu lange verloren",
                    ),
                };
                append_session_log("CAL", &format!("QuickCal failed: {reason}"));
                if let Some(st) = self.settling.take() {
                    self.nina_bridge.broadcast_settle_done_status(
                        1,
                        Some(t("Calibration failed", "Kalibrierung fehlgeschlagen")),
                        st.total_frames,
                        st.dropped_frames,
                    );
                }
                self.orchestrator.stop();
                self.phd2_logger.end_session();
                self.reset_temporal_state();
                self.status_line = l10n!(
                    "⚠ Guiding stopped: calibration failed, {reason}. Please use the Wizard.",
                    "⚠ Guiding gestoppt: Kalibrierung fehlgeschlagen, {reason}. Bitte den Assistenten nutzen.",
                    reason = reason,
                );
                self.last_error = Some(self.status_line.clone());
            }
        }
    }
}
