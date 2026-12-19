//! Automatisches Wiederverbinden von Kamera und Montierung: bis zu 3 Versuche mit wachsender
//! Pause, jeder mit eigener Frist (ein hängender Treiber antwortet gar nicht), danach
//! Fehlerzustand. Abschaltbar über `hardware.auto_reconnect`.

use crate::hardware::MountProtocol;
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::{l10n, t};
use std::time::{Duration, Instant};

/// Höchstzahl automatischer Neuverbindungen pro Ausfall.
pub(in crate::ui) const MAX_RECONNECT_ATTEMPTS: u32 = 3;
/// Pause vor Versuch 1, 2, 3 (s).
const RETRY_DELAYS_S: [u64; MAX_RECONNECT_ATTEMPTS as usize] = [2, 5, 10];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum ReconnectAction {
    None,
    /// Versuch Nummer n (1-basiert) jetzt starten.
    Try(u32),
    /// Alle Versuche gescheitert.
    GiveUp,
}

/// Ablauf eines Ausfalls. `deadline = Some` heißt: ein Versuch läuft, Antwort steht aus.
#[derive(Debug, Clone)]
pub(in crate::ui) struct AutoReconnect {
    pub attempt: u32,
    next_try_at: Instant,
    deadline: Option<Instant>,
    /// Lief vor dem Ausfall die Belichtungsschleife bzw. das Guiding?
    pub resume_looping: bool,
    pub resume_guiding: bool,
    /// Auslöser (für Log und Fehlermeldung).
    pub reason: String,
}

impl AutoReconnect {
    pub(in crate::ui) fn new(now: Instant, reason: String, resume_looping: bool, resume_guiding: bool) -> Self {
        Self {
            attempt: 0,
            next_try_at: now + Duration::from_secs(RETRY_DELAYS_S[0]),
            deadline: None,
            resume_looping,
            resume_guiding,
            reason,
        }
    }

    /// Laufender Versuch gescheitert (Fehlermeldung oder Frist abgelaufen).
    pub(in crate::ui) fn attempt_failed(&mut self, now: Instant) {
        if self.deadline.take().is_some() {
            let pause = RETRY_DELAYS_S.get(self.attempt as usize).copied().unwrap_or(0);
            self.next_try_at = now + Duration::from_secs(pause);
        }
    }

    /// Einmal pro Durchlauf: Frist prüfen, nächsten Versuch starten oder aufgeben.
    pub(in crate::ui) fn poll(&mut self, now: Instant, attempt_timeout: Duration) -> ReconnectAction {
        if let Some(d) = self.deadline {
            if now < d {
                return ReconnectAction::None;
            }
            self.attempt_failed(now);
        }
        if now < self.next_try_at {
            return ReconnectAction::None;
        }
        if self.attempt >= MAX_RECONNECT_ATTEMPTS {
            return ReconnectAction::GiveUp;
        }
        self.attempt += 1;
        self.deadline = Some(now + attempt_timeout);
        ReconnectAction::Try(self.attempt)
    }
}

/// " (Versuch n/3)"; leer, wenn die Verbindung schon vor dem ersten Versuch zurückkam.
fn attempt_note(attempt: u32) -> String {
    if attempt == 0 {
        String::new()
    } else {
        l10n!(
            " (attempt {attempt}/{max})",
            " (Versuch {attempt}/{max})",
            attempt = attempt,
            max = MAX_RECONNECT_ATTEMPTS,
        )
    }
}

impl ArgusApp {
    /// Kamera antwortet nicht mehr (Auslesefehler oder Watchdog). Liefert `false`, wenn kein
    /// automatisches Wiederverbinden stattfindet (abgeschaltet); dann gilt der Fehlerzustand.
    pub(in crate::ui) fn start_camera_reconnect(&mut self, reason: String) -> bool {
        if !self.cfg.hardware.auto_reconnect {
            return false;
        }
        if self.cam_reconnect.is_some() {
            return true;
        }
        // Kalibrierung lässt sich nicht über eine Lücke fortsetzen
        self.wizard.abort();
        let msg = l10n!(
            "Camera not responding ({reason}). Reconnecting automatically, up to {max} attempts...",
            "Kamera antwortet nicht ({reason}). Automatisches Neuverbinden, bis zu {max} Versuche...",
            reason = reason,
            max = MAX_RECONNECT_ATTEMPTS,
        );
        append_session_log("WARN", &msg);
        self.status_line = format!("⚠ {msg}");
        self.cam_reconnect = Some(AutoReconnect::new(
            Instant::now(),
            reason,
            self.looping,
            self.orchestrator.active,
        ));
        true
    }

    /// Montierung liefert keine Telemetrie mehr.
    pub(in crate::ui) fn start_mount_reconnect(&mut self, reason: String) -> bool {
        if !self.cfg.hardware.auto_reconnect || self.mount_protocol == MountProtocol::OnCameraSt4 {
            return false;
        }
        if self.mount_reconnect.is_some() {
            return true;
        }
        let msg = l10n!(
            "Mount not responding ({reason}). Reconnecting automatically, up to {max} attempts...",
            "Montierung antwortet nicht ({reason}). Automatisches Neuverbinden, bis zu {max} Versuche...",
            reason = reason,
            max = MAX_RECONNECT_ATTEMPTS,
        );
        append_session_log("WARN", &msg);
        self.status_line = format!("⚠ {msg}");
        self.mount_reconnect = Some(AutoReconnect::new(Instant::now(), reason, false, self.orchestrator.active));
        true
    }

    /// Kamera-Fehlerzustand: Schleife und Guiding stoppen, Fehler anzeigen.
    pub(in crate::ui) fn enter_camera_error_state(&mut self, msg: String) {
        self.cam_reconnect = None;
        self.looping = false;
        self.orchestrator.stop();
        self.phd2_logger.end_session();
        self.reset_temporal_state();
        self.wizard.abort();
        append_session_log("ERROR", &msg);
        self.last_error = Some(msg);
    }

    /// Kamera-Verbindung steht wieder: Schleife fortsetzen, Guiding fängt den Stern neu ein.
    pub(in crate::ui) fn on_camera_reconnected(&mut self) {
        let Some(rc) = self.cam_reconnect.take() else {
            return;
        };
        self.last_cam_frame_at = Some(Instant::now());
        self.cam_watchdog_tripped = false;
        // Hat der Nutzer die Schleife inzwischen selbst gestoppt, bleibt sie aus
        if rc.resume_looping && self.looping {
            let _ = self.cam_worker.tx.send(crate::hardware::alpaca::CameraCmd::SetLooping {
                active: true,
                exposure_s: self.exposure_s,
            });
        }
        let guiding = rc.resume_guiding && self.orchestrator.active;
        if guiding {
            // Lücke im Bildstrom: Lage neu übernehmen, gelernte Drift und Getriebezustand behalten
            self.controller.on_dither();
            self.corrector.reset();
            self.ppec.reset_tracking_state();
        }
        let msg = format!(
            "{}{}{}",
            t("Camera reconnected", "Kamera wieder verbunden"),
            attempt_note(rc.attempt),
            if guiding {
                t(", guiding continues.", ", Guiding läuft weiter.")
            } else {
                "."
            }
        );
        append_session_log("INFO", &msg);
        self.status_line = msg;
    }

    /// Montierung liefert wieder Telemetrie.
    pub(in crate::ui) fn on_mount_reconnected(&mut self) {
        let Some(rc) = self.mount_reconnect.take() else {
            return;
        };
        let msg = format!(
            "{}{}.",
            t("Mount reconnected", "Montierung wieder verbunden"),
            attempt_note(rc.attempt)
        );
        append_session_log("INFO", &msg);
        self.status_line = msg;
    }

    /// Einmal pro `logic()`-Durchlauf: laufende Neuverbindungen vorantreiben.
    pub(in crate::ui) fn poll_auto_reconnect(&mut self) {
        let now = Instant::now();

        // Verbindungsaufbau kann bei ASCOM/USB dauern; danach gilt der Versuch als gescheitert
        let cam_timeout = Duration::from_secs_f64(30.0 + self.exposure_s * 2.0);
        if let Some(rc) = self.cam_reconnect.as_mut() {
            match rc.poll(now, cam_timeout) {
                ReconnectAction::None => {}
                ReconnectAction::Try(n) => {
                    self.reconnect_camera();
                    self.status_line = l10n!(
                        "Camera: reconnect {n}/{max}...",
                        "Kamera: Neuverbindung {n}/{max}...",
                        n = n,
                        max = MAX_RECONNECT_ATTEMPTS,
                    );
                }
                ReconnectAction::GiveUp => {
                    let reason = rc.reason.clone();
                    let msg = l10n!(
                        "Camera not responding ({reason}), {max} reconnects failed. Guiding stopped.",
                        "Kamera antwortet nicht ({reason}), {max} Neuverbindungen gescheitert. Guiding gestoppt.",
                        reason = reason,
                        max = MAX_RECONNECT_ATTEMPTS,
                    );
                    self.enter_camera_error_state(msg);
                    self.cam_watchdog_tripped = true;
                }
            }
        }

        if let Some(rc) = self.mount_reconnect.as_mut() {
            match rc.poll(now, Duration::from_secs(20)) {
                ReconnectAction::None => {}
                ReconnectAction::Try(n) => {
                    self.reconnect_mount();
                    self.status_line = l10n!(
                        "Mount: reconnect {n}/{max}...",
                        "Montierung: Neuverbindung {n}/{max}...",
                        n = n,
                        max = MAX_RECONNECT_ATTEMPTS,
                    );
                }
                ReconnectAction::GiveUp => {
                    let reason = rc.reason.clone();
                    self.mount_reconnect = None;
                    // Ohne Montierung wirken keine Korrekturen: Guiding stoppen, Bilder laufen weiter
                    if self.orchestrator.active {
                        self.orchestrator.stop();
                        self.phd2_logger.end_session();
                        self.reset_temporal_state();
                    }
                    let msg = l10n!(
                        "Mount not responding ({reason}), {max} reconnects failed. Guiding stopped.",
                        "Montierung antwortet nicht ({reason}), {max} Neuverbindungen gescheitert. Guiding gestoppt.",
                        reason = reason,
                        max = MAX_RECONNECT_ATTEMPTS,
                    );
                    append_session_log("ERROR", &msg);
                    self.last_error = Some(msg);
                    self.mount_watchdog_tripped = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Duration = Duration::from_secs(30);

    #[test]
    fn three_attempts_with_growing_pause_then_give_up() {
        let t0 = Instant::now();
        let mut rc = AutoReconnect::new(t0, "test".into(), true, true);
        assert_eq!(rc.poll(t0, T), ReconnectAction::None);
        let mut t = t0 + Duration::from_secs(2);
        assert_eq!(rc.poll(t, T), ReconnectAction::Try(1));
        assert!(rc.deadline.is_some());

        // Versuch 1 scheitert mit Fehlermeldung: 5 s Pause
        rc.attempt_failed(t);
        assert_eq!(rc.poll(t + Duration::from_secs(4), T), ReconnectAction::None);
        t += Duration::from_secs(5);
        assert_eq!(rc.poll(t, T), ReconnectAction::Try(2));

        // Versuch 2 hängt: Frist läuft ab, dann 10 s Pause
        t += T;
        assert_eq!(rc.poll(t, T), ReconnectAction::None);
        t += Duration::from_secs(10);
        assert_eq!(rc.poll(t, T), ReconnectAction::Try(3));

        // Versuch 3 scheitert: sofort aufgeben
        rc.attempt_failed(t);
        assert_eq!(rc.poll(t, T), ReconnectAction::GiveUp);
    }

    #[test]
    fn stray_failure_without_running_attempt_is_ignored() {
        let t0 = Instant::now();
        let mut rc = AutoReconnect::new(t0, "test".into(), false, false);
        rc.attempt_failed(t0);
        assert_eq!(rc.attempt, 0);
        assert_eq!(rc.poll(t0 + Duration::from_secs(2), T), ReconnectAction::Try(1));
    }
}
