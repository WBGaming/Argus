//! Guiding Assistant im Kalibrier-Tab: freie Sternbewegung messen (Pulsausgabe pausiert),
//! Ergebnis anzeigen und Empfehlungen übernehmen.

use crate::control::assistant::{GuidingAssistant, MAX_DURATION_S, MIN_DURATION_S};
use crate::control::kalman::DecGuideMode;
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

fn dec_mode_text(m: DecGuideMode) -> &'static str {
    match m {
        DecGuideMode::Both => t("both directions", "beide Richtungen"),
        DecGuideMode::NorthOnly => t("north only", "nur Nord"),
        DecGuideMode::SouthOnly => t("south only", "nur Süd"),
    }
}

impl ArgusApp {
    /// Beendet eine laufende Messung und wertet sie aus.
    pub(in crate::ui) fn finish_assistant(&mut self) {
        let Some(ga) = self.assistant.take() else { return };
        let dec = self.mount_state.connected.then_some(self.mount_state.dec_deg);
        self.assistant_report = ga.report(dec);
        // Der Regler hat die Ablage nur beobachtet: frisch einschwingen statt alter Geschwindigkeit
        self.controller.reset();
        self.corrector.reset();
        let msg = match &self.assistant_report {
            Some(r) => format!(
                "Guiding Assistant: {:.0} s, HF RA {:.2}\" DEC {:.2}\", DEC drift {:+.2}\"/min, min-move rec. {:.2}\"",
                r.duration_s, r.ra_hf_rms, r.dec_hf_rms, r.dec_drift_as_min, r.rec_min_move_as
            ),
            None => "Guiding Assistant: too few frames for an evaluation".to_string(),
        };
        append_session_log("INFO", &msg);
    }

    pub(in crate::ui) fn show_guiding_assistant(&mut self, ui: &mut egui::Ui) {
        // Guiding wurde beendet: Messung auswerten, statt eine Lücke mitzumessen
        if self.assistant.is_some() && !self.orchestrator.active {
            self.finish_assistant();
        }

        ui.add_space(8.0);
        ui.group(|ui| {
            ui.strong("Guiding Assistant");
            ui.small(t(
                "Measures the free star motion for a few minutes while guide pulses are paused (like PHD2): seeing, polar drift and periodic error, then recommends settings.",
                "Misst einige Minuten die freie Sternbewegung bei pausierten Guide-Pulsen (wie PHD2): Seeing, Polardrift und Periodenfehler, und empfiehlt danach Einstellungen.",
            ));
            ui.add_space(4.0);

            if let Some(ga) = self.assistant.as_ref() {
                let d = ga.duration_s();
                ui.add(
                    egui::ProgressBar::new((d / MIN_DURATION_S).clamp(0.0, 1.0) as f32)
                        .text(if is_de() {
                            format!("{d:.0} s gemessen ({} Bilder), Pulse pausiert", ga.frames())
                        } else {
                            format!("{d:.0} s measured ({} frames), pulses paused", ga.frames())
                        })
                        .animate(true),
                );
                ui.horizontal(|ui| {
                    let label = if d >= MIN_DURATION_S {
                        t("Stop and evaluate", "Beenden und auswerten")
                    } else {
                        t("Stop early", "Vorzeitig beenden")
                    };
                    if ui.button(label).clicked() {
                        self.finish_assistant();
                    }
                    if ui.button(t("Cancel", "Abbrechen")).clicked() {
                        self.assistant = None;
                        self.controller.reset();
                        self.corrector.reset();
                    }
                });
                ui.small(if is_de() {
                    format!("Endet spätestens nach {:.0} Minuten von selbst.", MAX_DURATION_S / 60.0)
                } else {
                    format!("Stops by itself after {:.0} minutes at the latest.", MAX_DURATION_S / 60.0)
                });
            } else {
                let ready = self.orchestrator.active
                    && self.calib_matrix.valid
                    && self.quick_cal.is_none()
                    && !self.paused;
                ui.add_enabled_ui(ready, |ui| {
                    if ui.button(t("Start measurement", "Messung starten")).clicked() {
                        self.assistant = Some(GuidingAssistant::new());
                        self.assistant_report = None;
                        append_session_log("INFO", "Guiding Assistant started (guide pulses paused)");
                    }
                });
                if !ready {
                    ui.small(t(
                        "Requires active guiding with a valid calibration.",
                        "Setzt laufendes Guiding mit gültiger Kalibrierung voraus.",
                    ));
                }
            }

            if let Some(r) = self.assistant_report {
                ui.add_space(6.0);
                egui::Grid::new("ga_report").num_columns(2).striped(true).show(ui, |ui| {
                    ui.label(t("Duration", "Dauer"));
                    ui.label(format!("{:.0} s ({} {})", r.duration_s, r.frames, t("frames", "Bilder")));
                    ui.end_row();
                    ui.label(t("Seeing per frame RA / DEC", "Seeing pro Bild RA / DEC"));
                    ui.label(format!("{:.2}\" / {:.2}\"", r.ra_hf_rms, r.dec_hf_rms));
                    ui.end_row();
                    ui.label(t("RA peak-to-peak", "RA Spitze-Spitze"));
                    ui.label(format!("{:.1}\"", r.ra_peak_to_peak));
                    ui.end_row();
                    if r.ra_max_drift_as_min > 0.0 {
                        ui.label(t("Max RA drift rate", "Max. RA-Driftrate"));
                        ui.label(format!("{:.2}\"/min", r.ra_max_drift_as_min));
                        ui.end_row();
                    }
                    ui.label(t("DEC drift", "DEC-Drift"));
                    ui.label(format!("{:+.2}\"/min", r.dec_drift_as_min));
                    ui.end_row();
                    if let Some(pa) = r.pa_error_arcmin {
                        ui.label(t("Polar alignment error", "Polfehler"));
                        ui.label(format!("{pa:.1}'"));
                        ui.end_row();
                    }
                    ui.label(t("Best averaging time", "Beste Mittelungszeit"));
                    ui.label(format!("{:.1} s", r.best_averaging_s));
                    ui.end_row();
                });

                ui.add_space(4.0);
                ui.label(if is_de() {
                    format!(
                        "Empfehlung: Min-Move {:.2}\" (jetzt {:.2}\"), DEC {} (jetzt {}).",
                        r.rec_min_move_as,
                        self.controller.params.min_move_arcsec,
                        dec_mode_text(r.rec_dec_mode),
                        dec_mode_text(self.controller.params.dec_guide_mode)
                    )
                } else {
                    format!(
                        "Recommendation: min-move {:.2}\" (now {:.2}\"), DEC {} (now {}).",
                        r.rec_min_move_as,
                        self.controller.params.min_move_arcsec,
                        dec_mode_text(r.rec_dec_mode),
                        dec_mode_text(self.controller.params.dec_guide_mode)
                    )
                });
                let exp = self.exposure_s;
                if r.best_averaging_s > exp * 1.5 && r.best_averaging_s >= 2.0 {
                    ui.small(if is_de() {
                        format!(
                            "Die Streuung sinkt bis etwa {:.1} s Mittelungszeit: eine längere Belichtung als {exp:.1} s mittelt mehr Seeing aus.",
                            r.best_averaging_s
                        )
                    } else {
                        format!(
                            "Scatter keeps falling up to about {:.1} s of averaging: an exposure longer than {exp:.1} s averages out more seeing.",
                            r.best_averaging_s
                        )
                    });
                }
                if r.pa_error_arcmin.is_some_and(|pa| pa > 10.0) {
                    ui.small(t(
                        "Large polar alignment error: improve the alignment, otherwise DEC needs constant corrections.",
                        "Großer Polfehler: Einnordung verbessern, sonst braucht DEC ständig Korrekturen.",
                    ));
                }
                if ui.button(t("Apply recommendations", "Empfehlungen übernehmen")).clicked() {
                    self.controller.params.min_move_arcsec = r.rec_min_move_as;
                    self.controller.params.dec_guide_mode = r.rec_dec_mode;
                    self.controller.seed_pa_drift(r.dec_drift_as_min);
                    self.save_config();
                    self.status_line = t(
                        "Guiding Assistant recommendations applied",
                        "Empfehlungen des Guiding Assistant übernommen",
                    )
                    .into();
                }
            }
        });
    }
}
