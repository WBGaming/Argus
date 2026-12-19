//! Polausrichtung per Drift im Kalibrier-Tab: an ein bis zwei Positionen die freie DEC-Drift
//! messen (RA wird weiter geführt), daraus Höhen- und Azimutfehler mit Drehrichtung ableiten.

use crate::control::cal_position;
use crate::control::polar_drift::{
    self, DriftRun, MAX_DURATION_S, MIN_DURATION_S, MIN_HA_SPREAD_H, PolarSolution,
};
use crate::hardware::telescope::MountCmd;
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::{l10n, t};
use eframe::egui;

/// Laufende Drift-Messung mit der Position beim Start.
#[derive(Debug, Clone)]
pub(in crate::ui) struct PolarRun {
    pub run: DriftRun,
    ha_start_h: f64,
}

/// Siderische Stunden pro Sonnensekunde.
const SIDEREAL_H_PER_S: f64 = 1.002_737_9 / 3600.0;

impl ArgusApp {
    /// Breitengrad aus der Montierung, falls gemeldet.
    fn polar_latitude(&self) -> Option<f64> {
        self.mount_state.connected.then_some(self.mount_state.site_latitude_deg).flatten()
    }

    fn polar_south(&self) -> bool {
        match self.polar_latitude() {
            Some(lat) => lat < 0.0,
            None => self.polar_south_manual,
        }
    }

    /// Beendet die laufende Messung und speichert sie, wenn sie lang genug war.
    pub(in crate::ui) fn finish_polar_run(&mut self) {
        let Some(run) = self.polar_run.take() else { return };
        // Kein Regler-Reset: der DEC-Filter hat die freie Drift ohne Pulse konsistent verfolgt,
        // RA wurde normal geführt. Bei Wolken braucht die Überbrückung genau diesen Zustand.
        self.controller.dec_output_paused = false;
        let ha_mid = run.ha_start_h + run.run.duration_s() * 0.5 * SIDEREAL_H_PER_S;
        match run.run.finish(ha_mid, self.mount_state.dec_deg) {
            Some(m) => {
                append_session_log(
                    "INFO",
                    &format!(
                        "Polar drift: HA {:+.2} h, Dec {:+.1}°, DEC drift {:+.2} ± {:.2}\"/min over {:.0} s",
                        m.ha_h,
                        m.dec_deg,
                        m.rate_as_min(),
                        m.sigma_as_s * 60.0,
                        m.duration_s
                    ),
                );
                self.polar_measurements.push(m);
                self.log_polar_solution();
            }
            None => {
                self.status_line = t(
                    "Polar drift: measurement too short, nothing stored",
                    "Polardrift: Messung zu kurz, nichts gespeichert",
                )
                .into();
                append_session_log("INFO", "Polar drift: measurement too short, discarded");
            }
        }
    }

    pub(in crate::ui) fn cancel_polar_run(&mut self, reason: &str) {
        if self.polar_run.take().is_some() {
            self.controller.dec_output_paused = false;
            self.status_line = format!("⚠ {}: {reason}", t("Polar drift cancelled", "Polardrift abgebrochen"));
            append_session_log("WARN", &format!("Polar drift cancelled: {reason}"));
        }
    }

    fn log_polar_solution(&self) {
        let msg = match polar_drift::solve(&self.polar_measurements, self.polar_south()) {
            PolarSolution::Full { alt, az } => format!(
                "Polar drift result: altitude {:+.1} ± {:.1}', azimuth {:+.1} ± {:.1}' (positive = too high / too far east)",
                alt.arcmin, alt.sigma_arcmin, az.arcmin, az.sigma_arcmin
            ),
            PolarSolution::AzimuthOnly(az) => {
                format!("Polar drift result: azimuth {:+.1} ± {:.1}' (altitude not measured)", az.arcmin, az.sigma_arcmin)
            }
            PolarSolution::AltitudeOnly(alt) => {
                format!("Polar drift result: altitude {:+.1} ± {:.1}' (azimuth not measured)", alt.arcmin, alt.sigma_arcmin)
            }
            PolarSolution::NeedSecondPosition => "Polar drift: second position needed".to_string(),
        };
        append_session_log("INFO", &msg);
    }

    /// Ohne Grund `None`: eine Messung kann starten.
    fn polar_start_blocker(&self) -> Option<&'static str> {
        if !self.orchestrator.active {
            Some(t("start guiding on a star first", "zuerst Guiding auf einem Stern starten"))
        } else if !self.calib_matrix.valid {
            Some(t("needs a valid calibration", "braucht eine gültige Kalibrierung"))
        } else if self.cal_position_status().is_none() {
            Some(t(
                "needs a connected mount that reports its position (not ST-4 only)",
                "braucht eine verbundene Montierung, die ihre Position meldet (nicht nur ST-4)",
            ))
        } else if self.assistant.is_some() {
            Some(t("the Guiding Assistant is running", "der Guiding-Assistent läuft"))
        } else if self.quick_cal.is_some() || self.paused || self.settling.is_some() {
            Some(t("guiding is not settled", "Guiding ist nicht ruhig"))
        } else {
            None
        }
    }

    pub(in crate::ui) fn show_polar_alignment(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.group(|ui| {
            ui.strong(t("Polar alignment (drift method)", "Polausrichtung (Drift-Methode)"));
            ui.small(t(
                "No view of the pole and no plate solving needed: Argus measures how fast the guide star drifts in declination while DEC pulses are paused (RA keeps guiding). Near the meridian the drift shows the azimuth error, about 3 h east or west of it the altitude error. Two positions give both.",
                "Ohne Blick auf den Pol und ohne Plate-Solving: Argus misst, wie schnell der Leitstern in Deklination wegläuft, während die DEC-Pulse ruhen (RA wird weiter geführt). Nahe dem Meridian zeigt die Drift den Azimutfehler, etwa 3 h östlich oder westlich davon den Höhenfehler. Zwei Positionen ergeben beide.",
            ));
            ui.add_space(4.0);

            match self.polar_latitude() {
                Some(lat) => {
                    ui.small(l10n!(
                        "Site latitude {lat:+.1}° (reported by the mount).",
                        "Breitengrad {lat:+.1}° (von der Montierung gemeldet).",
                        lat = lat,
                    ));
                }
                None => {
                    ui.checkbox(
                        &mut self.polar_south_manual,
                        t(
                            "Southern hemisphere (the mount does not report a latitude)",
                            "Südhalbkugel (die Montierung meldet keinen Breitengrad)",
                        ),
                    );
                }
            }

            let position = self.cal_position_status();
            if let Some((ha, dec, _)) = position {
                let sees = if ha.abs() < 1.5 {
                    t("mainly the azimuth error", "vor allem den Azimutfehler")
                } else if ha.abs() > 4.5 {
                    t("mainly the altitude error", "vor allem den Höhenfehler")
                } else {
                    t("both errors mixed", "beide Fehler gemischt")
                };
                ui.label(l10n!(
                    "Position now: hour angle {ha:+.2} h, Dec {dec:+.1}°: a measurement here sees {sees}.",
                    "Position jetzt: Stundenwinkel {ha:+.2} h, Dec {dec:+.1}°: eine Messung hier sieht {sees}.",
                    ha = ha,
                    dec = dec,
                    sees = sees,
                ));
            }

            if let Some(run) = self.polar_run.as_ref() {
                let d = run.run.duration_s();
                let live = run.run.fit().map(|(r, s)| (r * 60.0, s * 60.0));
                ui.add(
                    egui::ProgressBar::new((d / MIN_DURATION_S).clamp(0.0, 1.0) as f32)
                        .text(l10n!(
                            "{d:.0} s measured ({} frames), DEC pulses paused",
                            "{d:.0} s gemessen ({} Bilder), DEC-Pulse pausiert",
                            run.run.frames(),
                            d = d,
                        ))
                        .animate(true),
                );
                if let Some((r, s)) = live {
                    ui.small(l10n!(
                        "DEC drift so far {r:+.2} ± {s:.2}\"/min",
                        "DEC-Drift bisher {r:+.2} ± {s:.2}\"/min",
                        r = r,
                        s = s,
                    ));
                }
                ui.horizontal(|ui| {
                    let label = if d >= MIN_DURATION_S {
                        t("Stop and evaluate", "Beenden und auswerten")
                    } else {
                        t("Stop early", "Vorzeitig beenden")
                    };
                    if ui.button(label).clicked() {
                        self.finish_polar_run();
                    }
                    if ui.button(t("Cancel", "Abbrechen")).clicked() {
                        self.cancel_polar_run(t("cancelled by the user", "vom Benutzer abgebrochen"));
                    }
                });
                ui.small(l10n!(
                    "Stops by itself after {:.0} minutes. Shorter than {:.0} s is not stored.",
                    "Endet nach {:.0} Minuten von selbst. Kürzer als {:.0} s wird nicht gespeichert.",
                    MAX_DURATION_S / 60.0,
                    MIN_DURATION_S * 0.5,
                ));
            } else {
                let blocker = self.polar_start_blocker();
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(blocker.is_none(), |ui| {
                        if ui.button(t("Measure drift here", "Drift hier messen")).clicked()
                            && let Some((ha, _, _)) = position
                        {
                            self.polar_run = Some(PolarRun { run: DriftRun::new(), ha_start_h: ha });
                            append_session_log("INFO", "Polar drift started (DEC pulses paused, RA guided)");
                        }
                    });
                    if !self.polar_measurements.is_empty()
                        && ui
                            .button(t("Clear measurements", "Messungen löschen"))
                            .on_hover_text(t(
                                "After turning the altitude or azimuth knobs the old measurements no longer apply.",
                                "Nach dem Drehen an Höhen- oder Azimutschraube gelten die alten Messungen nicht mehr.",
                            ))
                            .clicked()
                    {
                        self.polar_measurements.clear();
                    }
                });
                if let Some(why) = blocker {
                    ui.small(why);
                }
            }

            if !self.polar_measurements.is_empty() {
                ui.add_space(4.0);
                egui::Grid::new("polar_meas").num_columns(4).striped(true).show(ui, |ui| {
                    ui.small(t("Hour angle", "Stundenwinkel"));
                    ui.small("Dec");
                    ui.small(t("DEC drift", "DEC-Drift"));
                    ui.small(t("Duration", "Dauer"));
                    ui.end_row();
                    for m in &self.polar_measurements {
                        ui.label(format!("{:+.2} h", m.ha_h));
                        ui.label(format!("{:+.1}°", m.dec_deg));
                        ui.label(format!("{:+.2} ± {:.2}\"/min", m.rate_as_min(), m.sigma_as_s * 60.0));
                        ui.label(format!("{:.0} s", m.duration_s));
                        ui.end_row();
                    }
                });
                self.show_polar_result(ui);
            }

            self.show_polar_next_position(ui, position);
        });
    }

    fn show_polar_result(&self, ui: &mut egui::Ui) {
        let south = self.polar_south();
        let lat = self.polar_latitude().unwrap_or(if south { -35.0 } else { 50.0 });
        let alt_text = |a: polar_drift::Axis| {
            if a.arcmin.abs() < 2.0 * a.sigma_arcmin {
                l10n!(
                    "Altitude: within the measurement accuracy ({:+.1} ± {:.1}').",
                    "Höhe: innerhalb der Messgenauigkeit ({:+.1} ± {:.1}').",
                    a.arcmin,
                    a.sigma_arcmin,
                )
            } else if a.arcmin > 0.0 {
                l10n!(
                    "Altitude: axis {:.1}' too high (± {:.1}'): lower it.",
                    "Höhe: Achse {:.1}' zu hoch (± {:.1}'): absenken.",
                    a.arcmin,
                    a.sigma_arcmin,
                )
            } else {
                l10n!(
                    "Altitude: axis {:.1}' too low (± {:.1}'): raise it.",
                    "Höhe: Achse {:.1}' zu tief (± {:.1}'): anheben.",
                    -a.arcmin,
                    a.sigma_arcmin,
                )
            }
        };
        let az_text = |a: polar_drift::Axis| {
            let knob = a.az_knob_arcmin(lat).abs();
            // Zum sichtbaren Pol blickend liegt Westen im Norden links, im Süden rechts
            let (west, east) = if south {
                (t("right", "rechts"), t("left", "links"))
            } else {
                (t("left", "links"), t("right", "rechts"))
            };
            if a.arcmin.abs() < 2.0 * a.sigma_arcmin {
                l10n!(
                    "Azimuth: within the measurement accuracy ({:+.1} ± {:.1}').",
                    "Azimut: innerhalb der Messgenauigkeit ({:+.1} ± {:.1}').",
                    a.arcmin,
                    a.sigma_arcmin,
                )
            } else if a.arcmin > 0.0 {
                l10n!(
                    "Azimuth: axis points {:.1}' too far east (± {:.1}'): turn it west by about {knob:.1}' on the azimuth scale ({west} when facing the pole).",
                    "Azimut: Achse zeigt {:.1}' zu weit nach Osten (± {:.1}'): um etwa {knob:.1}' auf der Azimutskala nach Westen drehen ({west}, zum Pol blickend).",
                    a.arcmin,
                    a.sigma_arcmin,
                    knob = knob,
                    west = west,
                )
            } else {
                l10n!(
                    "Azimuth: axis points {:.1}' too far west (± {:.1}'): turn it east by about {knob:.1}' on the azimuth scale ({east} when facing the pole).",
                    "Azimut: Achse zeigt {:.1}' zu weit nach Westen (± {:.1}'): um etwa {knob:.1}' auf der Azimutskala nach Osten drehen ({east}, zum Pol blickend).",
                    -a.arcmin,
                    a.sigma_arcmin,
                    knob = knob,
                    east = east,
                )
            }
        };

        ui.add_space(4.0);
        match polar_drift::solve(&self.polar_measurements, south) {
            PolarSolution::Full { alt, az } => {
                ui.strong(l10n!(
                    "Polar alignment error about {:.1}'",
                    "Polfehler etwa {:.1}'",
                    alt.arcmin.hypot(az.arcmin),
                ));
                ui.label(alt_text(alt));
                ui.label(az_text(az));
            }
            PolarSolution::AzimuthOnly(az) => {
                ui.label(az_text(az));
                ui.small(t(
                    "Only one axis so far (the altitude error is assumed to be zero here). Measure a second position about 3 h from the meridian for both axes.",
                    "Bisher nur eine Achse (der Höhenfehler wird hier als null angenommen). Für beide Achsen eine zweite Position etwa 3 h vom Meridian messen.",
                ));
            }
            PolarSolution::AltitudeOnly(alt) => {
                ui.label(alt_text(alt));
                ui.small(t(
                    "Only one axis so far (the azimuth error is assumed to be zero here). Measure a second position near the meridian for both axes.",
                    "Bisher nur eine Achse (der Azimutfehler wird hier als null angenommen). Für beide Achsen eine zweite Position nahe dem Meridian messen.",
                ));
            }
            PolarSolution::NeedSecondPosition => {
                ui.small(l10n!(
                    "This position sees both errors mixed. Measure a second position at least {spread:.1} h of hour angle away.",
                    "Diese Position sieht beide Fehler gemischt. Eine zweite Position mit mindestens {spread:.1} h Abstand im Stundenwinkel messen.",
                    spread = MIN_HA_SPREAD_H,
                ));
            }
        }
        ui.small(t(
            "After turning the knobs: clear the measurements and measure again. The drift method does not show the change live.",
            "Nach dem Drehen: Messungen löschen und neu messen. Die Drift-Methode zeigt die Änderung nicht live.",
        ));
    }

    /// Empfohlene nächste Position mit Schwenk-Knopf (nur ohne laufendes Guiding).
    fn show_polar_next_position(&mut self, ui: &mut egui::Ui, position: Option<(f64, f64, cal_position::CalPosQuality)>) {
        let Some((_, dec, _)) = position else { return };
        if self.polar_run.is_some() {
            return;
        }
        let side = self.current_pointing_side().unwrap_or(1.0);
        let target_ha = polar_drift::next_ha_h(&self.polar_measurements, side);
        let target_dec = dec.clamp(-40.0, 40.0);
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let blocker = self.cal_slew_blocker();
            let label = l10n!(
                "Slew to hour angle {target_ha:+.1} h, Dec {target_dec:+.0}°",
                "Schwenk zu Stundenwinkel {target_ha:+.1} h, Dec {target_dec:+.0}°",
                target_ha = target_ha,
                target_dec = target_dec,
            );
            let resp = ui.add_enabled(blocker.is_none(), egui::Button::new(label));
            if let Some(why) = blocker {
                resp.on_disabled_hover_text(why);
            } else if resp.clicked() {
                let ra = cal_position::target_ra_h(self.mount_state.sidereal_time_h, target_ha);
                let _ = self.mount_worker.tx.send(MountCmd::SlewTo { ra_hours: ra, dec_deg: target_dec });
                self.status_line = l10n!(
                    "Slewing for the polar drift measurement (RA {ra:.2} h, Dec {target_dec:+.1}°)...",
                    "Schwenke für die Polardrift-Messung (RA {ra:.2} h, Dec {target_dec:+.1}°)...",
                    ra = ra,
                    target_dec = target_dec,
                );
            }
        });
        ui.small(t(
            "Stays on the current side of the meridian. Stop guiding before slewing, then start guiding on a new star and measure again.",
            "Bleibt auf der aktuellen Seite des Meridians. Vor dem Schwenk Guiding beenden, danach auf einem neuen Stern Guiding starten und erneut messen.",
        ));
    }
}
