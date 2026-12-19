//! Kalibrier-Position: aktuelle Position bewerten, auf Wunsch vor der Kalibrierung dorthin
//! schwenken, beruhigen lassen, kalibrieren und danach zur Ausgangsposition zurückfahren.

use crate::control::cal_position::{self, CalPosQuality};
use crate::hardware::MountProtocol;
use crate::hardware::telescope::MountCmd;
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::{l10n, t};
use std::time::{Duration, Instant};

/// Längste Schwenkdauer, danach gilt der Schwenk als gescheitert.
const SLEW_TIMEOUT: Duration = Duration::from_secs(300);
/// Meldet die Montierung nach dieser Zeit noch keinen Schwenk, wird die Position geprüft.
const SLEW_START_GRACE: Duration = Duration::from_secs(8);
/// Ziel gilt als erreicht innerhalb dieses Abstands (°).
const ARRIVED_DEG: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::ui) enum CalSlewPhase {
    /// Hinschwenk läuft
    Slewing,
    /// Montierung steht, Bilder beruhigen sich bis zu diesem Zeitpunkt
    Settling(Instant),
    /// Assistent läuft
    Calibrating,
    /// Rückschwenk zur Ausgangsposition läuft
    Returning,
}

#[derive(Debug, Clone)]
pub(in crate::ui) struct CalSlew {
    pub phase: CalSlewPhase,
    phase_since: Instant,
    seen_slewing: bool,
    /// Ausgangsposition (RA h, Dec °) für den Rückschwenk
    origin: (f64, f64),
    target: (f64, f64),
    return_after: bool,
}

impl ArgusApp {
    /// Aktuelle Position als (Stundenwinkel h, Dec °, Bewertung); None ohne Montierung.
    pub(in crate::ui) fn cal_position_status(&self) -> Option<(f64, f64, CalPosQuality)> {
        if !self.mount_state.connected || self.mount_protocol == MountProtocol::OnCameraSt4 {
            return None;
        }
        let ha = cal_position::hour_angle_h(self.mount_state.sidereal_time_h, self.mount_state.ra_hours);
        let dec = self.mount_state.dec_deg;
        Some((ha, dec, cal_position::assess(ha, dec)))
    }

    /// Kann Argus die Montierung jetzt schwenken? Liefert sonst den Grund.
    pub(in crate::ui) fn cal_slew_blocker(&self) -> Option<&'static str> {
        if !self.mount_state.connected || self.mount_protocol == MountProtocol::OnCameraSt4 {
            Some(t("no mount connected (ST-4 cannot slew)", "keine Montierung verbunden (ST-4 kann nicht schwenken)"))
        } else if self.mount_state.at_park {
            Some(t("mount is parked", "Montierung ist geparkt"))
        } else if !self.mount_state.tracking {
            Some(t("mount is not tracking", "Montierung führt nicht nach"))
        } else if self.mount_state.slewing {
            Some(t("mount is already slewing", "Montierung schwenkt bereits"))
        } else if self.orchestrator.active {
            Some(t("guiding is running", "Guiding läuft"))
        } else {
            None
        }
    }

    /// Seite des Meridians, auf die das Teleskop zeigt (-1 Ost, +1 West); `None` ohne Montierung.
    pub(in crate::ui) fn current_pointing_side(&self) -> Option<f64> {
        self.cal_position_status()
            .map(|(ha, _, _)| cal_position::pointing_side(self.mount_state.side_of_pier, ha))
    }

    /// Stundenwinkel des Ziels (h): bei automatischer Seitenwahl auf der Seite, auf die das
    /// Teleskop gerade zeigt, sonst wie eingestellt.
    pub(in crate::ui) fn calibration_target_ha_h(&self) -> f64 {
        let g = &self.cfg.guiding;
        match self.current_pointing_side() {
            Some(side) if g.cal_target_side_auto => cal_position::target_ha_on_side(g.cal_target_ha_h, side),
            _ => g.cal_target_ha_h,
        }
    }

    /// Führt der Schwenk zum Ziel über den Meridian (nur bei manueller Seitenwahl möglich)?
    pub(in crate::ui) fn calibration_slew_flips(&self) -> bool {
        self.current_pointing_side()
            .is_some_and(|side| cal_position::crosses_meridian(side, self.calibration_target_ha_h()))
    }

    /// Zielkoordinaten der Kalibrier-Position (RA h, Dec °) zur aktuellen Sternzeit.
    pub(in crate::ui) fn calibration_target(&self) -> (f64, f64) {
        (
            cal_position::target_ra_h(self.mount_state.sidereal_time_h, self.calibration_target_ha_h()),
            self.cfg.guiding.cal_target_dec_deg.clamp(-85.0, 85.0),
        )
    }

    fn send_slew(&mut self, (ra, dec): (f64, f64)) {
        let _ = self.mount_worker.tx.send(MountCmd::SlewTo { ra_hours: ra, dec_deg: dec });
    }

    /// Nur schwenken (Knöpfe in Seitenleiste und Hardware-Tab), ohne Kalibrierung.
    pub(in crate::ui) fn slew_to_calibration_position(&mut self) {
        if let Some(why) = self.cal_slew_blocker() {
            self.status_line = format!("⚠ {}: {why}", t("No slew", "Kein Schwenk"));
            return;
        }
        let target = self.calibration_target();
        self.send_slew(target);
        self.status_line = l10n!(
            "Slewing to calibration position (RA {:.2} h, Dec {:+.1}°)...",
            "Schwenke zur Kalibrier-Position (RA {:.2} h, Dec {:+.1}°)...",
            target.0,
            target.1,
        );
    }

    /// "Kalibrierung starten": je nach Position und Einstellung erst schwenken (ggf. mit
    /// Rückfrage) oder direkt starten.
    /// Assistent starten; die Mini-Ansicht zeigt ab jetzt dessen Spur.
    pub(in crate::ui) fn start_wizard_calibration(&mut self) {
        self.cal_view_last = None;
        self.wizard.cal_target_px = self.cfg.guiding.cal_target_px;
        self.wizard.start();
    }

    pub(in crate::ui) fn request_calibration_start(&mut self) {
        if self.cal_slew.is_some() || self.cal_slew_confirm_open {
            return;
        }
        let needs_slew = self.cfg.guiding.cal_slew
            && self
                .cal_position_status()
                .is_some_and(|(_, _, q)| q != CalPosQuality::Good);
        if !needs_slew {
            self.start_wizard_calibration();
            return;
        }
        if let Some(why) = self.cal_slew_blocker() {
            self.status_line = format!(
                "⚠ {}: {why}",
                t("Calibrating here without slew", "Kalibriere hier ohne Schwenk")
            );
            self.start_wizard_calibration();
            return;
        }
        if self.cfg.guiding.cal_slew_confirm {
            self.cal_slew_confirm_open = true;
        } else {
            self.start_calibration_slew();
        }
    }

    /// Hinschwenk starten; die Kalibrierung beginnt, sobald die Montierung steht.
    pub(in crate::ui) fn start_calibration_slew(&mut self) {
        let target = self.calibration_target();
        let origin = (self.mount_state.ra_hours, self.mount_state.dec_deg);
        self.send_slew(target);
        self.cal_slew = Some(CalSlew {
            phase: CalSlewPhase::Slewing,
            phase_since: Instant::now(),
            seen_slewing: false,
            origin,
            target,
            return_after: self.cfg.guiding.cal_return_after,
        });
        let msg = format!(
            "Calibration slew to RA {:.2} h, Dec {:+.1} deg, hour angle {:+.0} min{} (from RA {:.2} h, Dec {:+.1} deg, pier side {})",
            target.0,
            target.1,
            self.calibration_target_ha_h() * 60.0,
            if self.calibration_slew_flips() { ", crosses the meridian" } else { "" },
            origin.0,
            origin.1,
            self.mount_state.side_of_pier
        );
        append_session_log("CAL", &msg);
        self.status_line = l10n!(
            "Slewing to calibration position (RA {:.2} h, Dec {:+.1}°)...",
            "Schwenke zur Kalibrier-Position (RA {:.2} h, Dec {:+.1}°)...",
            target.0,
            target.1,
        );
    }

    /// Ablauf abbrechen; ein laufender Schwenk wird gestoppt.
    pub(in crate::ui) fn abort_calibration_slew(&mut self) {
        if let Some(cs) = self.cal_slew.take()
            && matches!(cs.phase, CalSlewPhase::Slewing | CalSlewPhase::Returning)
        {
            let _ = self.mount_worker.tx.send(MountCmd::AbortSlew);
        }
        self.status_line = t("Calibration slew cancelled.", "Kalibrier-Schwenk abgebrochen.").into();
    }

    /// Einmal pro `logic()`-Durchlauf.
    pub(in crate::ui) fn poll_calibration_slew(&mut self) {
        let Some(cs) = self.cal_slew.as_mut() else {
            return;
        };
        let now = Instant::now();
        if !self.mount_state.connected {
            self.cal_slew = None;
            self.status_line = t(
                "⚠ Calibration slew stopped: mount disconnected.",
                "⚠ Kalibrier-Schwenk beendet: Montierung getrennt.",
            )
            .into();
            return;
        }
        let slewing = self.mount_state.slewing;
        cs.seen_slewing |= slewing;
        let elapsed = now.duration_since(cs.phase_since);
        let here = (self.mount_state.ra_hours, self.mount_state.dec_deg);
        let slew_done = |cs: &CalSlew, goal: (f64, f64)| {
            !slewing
                && (cs.seen_slewing
                    || (elapsed >= SLEW_START_GRACE
                        && cal_position::separation_deg(here.0, here.1, goal.0, goal.1) <= ARRIVED_DEG))
        };

        match cs.phase {
            CalSlewPhase::Slewing => {
                if slew_done(cs, cs.target) {
                    // Nachschwingen der Montierung und Bilder, die noch während des Schwenks belichtet wurden
                    let settle = Duration::from_secs_f64(3.0 + 2.0 * self.exposure_s);
                    cs.phase = CalSlewPhase::Settling(now + settle);
                    cs.phase_since = now;
                    self.status_line = t(
                        "Calibration position reached, letting the mount settle...",
                        "Kalibrier-Position erreicht, Montierung beruhigt sich...",
                    )
                    .into();
                } else if elapsed >= SLEW_TIMEOUT
                    || (!slewing && !cs.seen_slewing && elapsed >= SLEW_START_GRACE * 2)
                {
                    self.cal_slew = None;
                    let msg = t(
                        "⚠ Calibration slew did not reach the target. Calibration not started.",
                        "⚠ Kalibrier-Schwenk hat das Ziel nicht erreicht. Kalibrierung nicht gestartet.",
                    );
                    append_session_log("WARN", msg);
                    self.status_line = msg.into();
                    self.last_error = Some(msg.into());
                }
            }
            CalSlewPhase::Settling(until) => {
                if now >= until {
                    if self.looping {
                        cs.phase = CalSlewPhase::Calibrating;
                        cs.phase_since = now;
                        self.start_wizard_calibration();
                    } else {
                        self.cal_slew = None;
                        self.status_line = t(
                            "⚠ Camera loop stopped: calibration not started.",
                            "⚠ Belichtungsschleife gestoppt: Kalibrierung nicht gestartet.",
                        )
                        .into();
                    }
                }
            }
            CalSlewPhase::Calibrating => {
                if !self.wizard.is_running() {
                    if cs.return_after {
                        let origin = cs.origin;
                        cs.phase = CalSlewPhase::Returning;
                        cs.phase_since = now;
                        cs.seen_slewing = false;
                        self.send_slew(origin);
                        append_session_log("CAL", "Calibration finished, slewing back to the start position");
                        self.status_line = t(
                            "Calibration finished, slewing back to the start position...",
                            "Kalibrierung fertig, schwenke zurück zur Ausgangsposition...",
                        )
                        .into();
                    } else {
                        self.cal_slew = None;
                    }
                }
            }
            CalSlewPhase::Returning => {
                if slew_done(cs, cs.origin) {
                    self.cal_slew = None;
                    self.status_line = t(
                        "Back at the start position. Ready to guide.",
                        "Zurück auf der Ausgangsposition. Bereit zum Guiden.",
                    )
                    .into();
                } else if elapsed >= SLEW_TIMEOUT {
                    self.cal_slew = None;
                    self.status_line = t(
                        "⚠ Slew back to the start position did not finish.",
                        "⚠ Rückschwenk zur Ausgangsposition nicht abgeschlossen.",
                    )
                    .into();
                }
            }
        }
    }
}
