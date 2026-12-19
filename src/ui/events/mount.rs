//! Ereignisse von Montierungs- und Rotator-Worker.

use crate::control::ppec::PostSlewPeMode;
use crate::hardware::rotator::{RotatorEvent, RotatorState};
use crate::hardware::telescope::MountEvent;
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::{l10n, t};
use std::time::Instant;

impl ArgusApp {
    pub(in crate::ui) fn poll_mount_events(&mut self) {
        while let Ok(ev) = self.mount_worker.rx.try_recv() {
            match ev {
                MountEvent::State(st) => {
                    // PPEC braucht die Deklination für die erwartete cos(Dec)-Skala beim Phase-Re-Lock
                    self.ppec
                        .set_declination_deg(st.connected.then_some(st.dec_deg));
                    if st.connected {
                        self.last_mount_hb_at = Some(Instant::now());
                        self.on_mount_reconnected();
                        if self.mount_watchdog_tripped {
                            self.mount_watchdog_tripped = false;
                            append_session_log("INFO", "Montierungs-Telemetrie wieder aktiv.");
                        }
                    }
                    // Automatisches Montierungsprofil: beim Verbinden laden, beim Trennen sichern
                    if st.connected && !self.mount_state.connected {
                        self.on_mount_connected_profile(&st);
                    } else if !st.connected && self.mount_state.connected {
                        self.on_mount_disconnected_profile();
                    }
                    // Bei neuer Verbindung Guide-Rate automatisch von der Montierung übernehmen
                    if st.connected
                        && !self.mount_state.connected
                        && self.cfg.hardware.auto_sync_hardware_optics
                    {
                        // Gemessene Kalibrierwerte haben Vorrang vor der Montierungsangabe: die
                        // gemessene RA-Rate enthält cos(Dec) der Kalibrierung, die der Montierung nicht
                        if let Some(gr) = st.guide_rate_ra_as_s
                            && !self.calib_matrix.valid
                        {
                            self.controller.params.guide_rate_arcsec_s = gr.clamp(1.5, 30.0);
                        }
                        if let Some(gr) = st.guide_rate_dec_as_s
                            && !self.calib_matrix.valid
                        {
                            self.controller.params.guide_rate_dec_arcsec_s = gr.clamp(1.5, 30.0);
                        }
                    }
                    // Wenn ein Schwenk/Flip gerade gestartet ist -> Guiding sauber pausieren & alte Tracks/Bans löschen
                    if st.slewing && !self.was_slewing {
                        self.guiding_before_slew = self.orchestrator.active;
                        self.sidereal_relock_active = false;
                        self.sky_tracks.clear();
                        self.orchestrator.clear_banned_objects();
                        if self.orchestrator.active {
                            self.orchestrator.stop();
                            self.reset_temporal_state();
                        }
                        self.status_line = t(
                            "Mount slewing — guiding paused...",
                            "Montierung schwenkt — Guiding pausiert...",
                        )
                        .into();
                    }
                    if !st.slewing && self.was_slewing {
                        let t_s = self.master_clock.elapsed().as_secs_f64();
                        self.slew_ended_at = Some(Instant::now());
                        self.sky_tracks.clear();
                        self.orchestrator.clear_banned_objects();
                        self.ppec.notify_slew_finished(t_s);
                        let need_sidereal = self.ppec_enabled
                            && self.ppec.is_relocking()
                            && self.cfg.hardware.post_slew_pe_mode == PostSlewPeMode::RelockSidereal;
                        let pier_str = if st.side_of_pier == 0 {
                            t("East", "Ost")
                        } else {
                            "West"
                        };
                        if need_sidereal && (self.guiding_before_slew || self.looping) {
                            self.sidereal_relock_active = true;
                            self.status_line = l10n!(
                                "Slew finished (Pier {pier_str}) — Sidereal Phase Re-Lock started...",
                                "Schwenk fertig (Pier {pier_str}) — Sidereal Phase-Re-Lock gestartet...",
                                pier_str = pier_str,
                            );
                        } else {
                            self.sidereal_relock_active = false;
                            let suffix = if self.ppec.is_relocking() {
                                t(" | PPEC background phase re-lock active", " | PPEC Hintergrund-Phase-Re-Lock aktiv")
                            } else {
                                ""
                            };
                            self.status_line = l10n!(
                                "Slew finished: RA {:.2}h, Dec {:+.1}°, Pier {pier_str}{suffix}",
                                "Schwenk fertig: RA {:.2}h, Dec {:+.1}°, Pier {pier_str}{suffix}",
                                st.ra_hours,
                                st.dec_deg,
                                pier_str = pier_str,
                                suffix = suffix,
                            );
                        }
                    }
                    self.was_slewing = st.slewing;
                    self.mount_state = st;
                }
                MountEvent::Status(msg) => {
                    self.status_line = msg;
                }
                MountEvent::Error(err) => {
                    if let Some(rc) = self.mount_reconnect.as_mut() {
                        rc.attempt_failed(Instant::now());
                        append_session_log("WARN", &err);
                    }
                    self.last_error = Some(err);
                }
            }
        }
    }

    pub(in crate::ui) fn poll_rotator_events(&mut self) {
        while let Ok(ev) = self.rotator_worker.rx.try_recv() {
            match ev {
                RotatorEvent::State(st) => {
                    self.rotator_state = st;
                }
                RotatorEvent::Disconnected => {
                    self.rotator_state = RotatorState::default();
                }
                RotatorEvent::Error(e) => {
                    self.status_line = format!("Rotator: {e}");
                }
            }
        }
    }
}
