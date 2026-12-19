//! Seitenleiste, Abschnitt "Regler (Temporal + PPEC)".

use crate::control::backlash::BacklashMode;
use crate::control::corrector::TemporalMode;
use crate::control::dec_gate::DecAlgorithm;
use crate::control::kalman::DecGuideMode;
use crate::control::ppec::PostSlewPeMode;
use crate::hardware::MountProtocol;
use crate::ui::events::guiding_step::calib_warning_text;
use crate::ui::tabs::calibration::cal_issue_text;
use crate::ui::{ActiveTab, ArgusApp};
use crate::ui::i18n::{l10n, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_sidebar_controller(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t("Controller (Temporal + PPEC)", "Regler (Temporal + PPEC)"));
        ui.checkbox(
            &mut self.controller.params.enabled,
            t("PulseGuide output active", "PulseGuide-Ausgabe aktiv"),
        );

        ui.horizontal(|ui| {
            ui.label(t("Temporal:", "Temporal:"));
            ui.selectable_value(
                &mut self.temporal_mode,
                TemporalMode::ClassicKalman,
                t("Classic", "Klassisch"),
            );
            ui.add_enabled_ui(self.corrector.is_loaded(), |ui| {
                ui.selectable_value(
                    &mut self.temporal_mode,
                    TemporalMode::NeuralCorrector,
                    self.corrector
                        .loaded_variant_name()
                        .map(|n| format!("{} ({n})", t("AI Corrector", "KI-Korrektor")))
                        .unwrap_or_else(|| t("AI Corrector", "KI-Korrektor").to_string()),
                );
            });
        });

        match self.temporal_mode {
            TemporalMode::ClassicKalman => {
                if ui
                    .checkbox(
                        &mut self.use_kalman_pref,
                        t("Kalman + Drift Feed-Forward", "Kalman + Drift-Vorsteuerung"),
                    )
                    .changed()
                {
                    self.controller.params.use_kalman = self.use_kalman_pref;
                }
            }
            TemporalMode::NeuralCorrector => {
                ui.small(format!(
                    "Stage-3 Δ: RA {:+.2}\" | DEC {:+.2}\"",
                    self.corrector.last_delta_ra, self.corrector.last_delta_dec
                ));
            }
        }

        if !self.corrector.is_loaded()
            && ui
                .small_button(t("🔄 Load AI corrector", "🔄 KI-Korrektor laden"))
                .clicked()
        {
            let res = self
                .corrector
                .load_variant(self.model_mgr.env(), &self.cfg.model.corrector_variant);
            match res {
                Ok(()) => {
                    self.status_line = t(
                        "Stage-3 AI Corrector loaded",
                        "Stufe-3 KI-Korrektor geladen",
                    )
                    .into();
                    self.last_error = None;
                }
                Err(e) => self.last_error = Some(format!("{}: {e}", t("Corrector", "Korrektor"))),
            }
        }

        ui.checkbox(&mut self.ppec_enabled, t("PPEC (Periodic Error)", "PPEC (Periodenfehler)"));
        if self.ppec_enabled {
            if self.ppec.is_relocking() {
                let rs = self.ppec.relock_status();
                let mode_lbl = if self.sidereal_relock_active {
                    "🛰 Sidereal Phase Re-Lock"
                } else {
                    "🔄 BG Phase Re-Lock"
                };
                ui.add(
                    egui::ProgressBar::new(rs.confidence)
                        .text(format!(
                            "{mode_lbl}: {:.0}% ({:.0}s)",
                            rs.confidence * 100.0,
                            rs.elapsed_s
                        ))
                        .animate(true),
                );
                ui.small(&rs.status_text);
                if ui
                    .small_button(t("⏭ Skip / Guide immediately", "⏭ Überspringen / Sofort guiden"))
                    .clicked()
                {
                    self.ppec.force_finish_relock();
                    if self.sidereal_relock_active {
                        self.sidereal_relock_active = false;
                        self.orchestrator.rezero_anchors_to_current();
                        self.controller.reset();
                        self.corrector.reset();
                    }
                }
            }
            ui.small(format!(
                "PPEC: {:.2}s (±{:.2}\") | {:.0}s (±{:.2}\")",
                self.ppec.fast_period_s,
                self.ppec.fast_amplitude_arcsec(),
                self.ppec.slow_period_s,
                self.ppec.slow_amplitude_arcsec(),
            ));
        }
        ui.horizontal(|ui| {
            ui.small("DEC:");
            ui.selectable_value(
                &mut self.controller.params.dec_guide_mode,
                DecGuideMode::Both,
                t("Both", "Beide"),
            );
            ui.selectable_value(
                &mut self.controller.params.dec_guide_mode,
                DecGuideMode::NorthOnly,
                t("North", "Nord"),
            );
            ui.selectable_value(
                &mut self.controller.params.dec_guide_mode,
                DecGuideMode::SouthOnly,
                t("South", "Süd"),
            );
        });

        self.show_sidebar_advanced(ui);

        ui.separator();
        if let Some(qc) = self.quick_cal.as_ref() {
            ui.add(
                egui::ProgressBar::new(qc.progress())
                    .text(format!(
                        "{} ({} ms)",
                        t("Calibrating while guiding", "Kalibrierung beim Guiden"),
                        qc.pulse_ms()
                    )),
            );
        } else if !self.calib_matrix.valid {
            ui.colored_label(
                egui::Color32::from_rgb(235, 203, 139),
                t(
                    "⚠ Not calibrated: Argus calibrates when guiding starts",
                    "⚠ Nicht kalibriert: Argus kalibriert beim Guiding-Start",
                ),
            );
        }

        if let Some(msg) = self.dark_missing_warning.clone() {
            ui.colored_label(egui::Color32::from_rgb(235, 203, 139), format!("⚠ {msg}"));
            if ui.small_button(t("Open dark library", "Dark-Library öffnen")).clicked() {
                self.active_tab = ActiveTab::Hardware;
            }
        }

        if let Some(w) = self.calib_health.warning() {
            ui.colored_label(
                egui::Color32::from_rgb(235, 203, 139),
                format!("⚠ {}", calib_warning_text(w)),
            );
            ui.horizontal_wrapped(|ui| {
                if ui.small_button(t("Open calibration", "Kalibrierung öffnen")).clicked() {
                    self.active_tab = ActiveTab::Wizard;
                }
                if ui.small_button(t("✖ Dismiss", "✖ Quittieren")).clicked() {
                    self.calib_health.clear_warning();
                }
            });
        }

        if let Some(issue) = self.calib_issues.first() {
            ui.colored_label(
                egui::Color32::from_rgb(235, 203, 139),
                format!("⚠ {}", cal_issue_text(issue)),
            );
            ui.horizontal_wrapped(|ui| {
                if ui.small_button(t("Open calibration", "Kalibrierung öffnen")).clicked() {
                    self.active_tab = ActiveTab::Wizard;
                }
                if ui.small_button(t("✖ Dismiss", "✖ Quittieren")).clicked() {
                    self.calib_issues.clear();
                }
            });
        }

        if let Some(c) = self.focal_warning {
            ui.colored_label(
                egui::Color32::from_rgb(235, 203, 139),
                l10n!(
                    "⚠ Focal length mismatch: calibration measures {:.0} mm, entered is {:.0} mm ({:+.1} %). Check reducer, Barlow or the value in the Hardware tab.",
                    "⚠ Brennweite passt nicht: die Kalibrierung misst {:.0} mm, eingetragen sind {:.0} mm ({:+.1} %). Reducer, Barlow oder den Wert im Hardware-Tab prüfen.",
                    c.measured_mm,
                    c.configured_mm,
                    c.deviation() * 100.0,
                ),
            );
            ui.horizontal_wrapped(|ui| {
                let label = l10n!(
                    "Use {:.0} mm",
                    "{:.0} mm übernehmen",
                    c.measured_mm.round(),
                );
                if ui.small_button(label).clicked() {
                    self.apply_measured_focal_length();
                }
                if ui.small_button(t("✖ Ignore", "✖ Ignorieren")).clicked() {
                    self.focal_warning = None;
                }
            });
        }

        if let Some(err) = self.last_error.clone() {
            ui.separator();
            ui.colored_label(egui::Color32::from_rgb(235, 110, 110), &err);
            ui.horizontal_wrapped(|ui| {
                if self.cam_watchdog_tripped
                    && ui
                        .small_button(t("🔄 Reconnect Camera", "🔄 Kamera neu verbinden"))
                        .clicked()
                {
                    self.reconnect_camera();
                }
                if self.mount_watchdog_tripped
                    && self.mount_protocol != MountProtocol::OnCameraSt4
                    && ui
                        .small_button(t("🔄 Reconnect Mount", "🔄 Montierung neu verbinden"))
                        .clicked()
                {
                    self.reconnect_mount();
                }
                if ui.small_button(t("✖ Dismiss", "✖ Quittieren")).clicked() {
                    self.last_error = None;
                }
            });
        }
    }

    /// Aufklappbarer Bereich mit den wählbaren Verfahren (Standard = bisheriges Argus-Verhalten).
    fn show_sidebar_advanced(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new(t("Advanced guiding", "Erweitertes Guiding"))
            .id_salt("sidebar_advanced_guiding")
            .default_open(false)
            .show(ui, |ui| {
                ui.small(t(
                    "Fine tuning (the calibration wizard sets these values):",
                    "Feinabstimmung (der Kalibrier-Assistent setzt diese Werte):",
                ));
                ui.add(
                    egui::Slider::new(&mut self.controller.params.aggression_ra, 0.1..=1.0)
                        .step_by(0.05)
                        .text(t("RA Aggression", "RA-Aggressivität")),
                );
                ui.add(
                    egui::Slider::new(&mut self.controller.params.aggression_dec, 0.1..=1.0)
                        .step_by(0.05)
                        .text(t("DEC Aggression", "DEC-Aggressivität")),
                );
                ui.add(
                    egui::Slider::new(&mut self.controller.params.min_move_arcsec, 0.0..=0.5)
                        .step_by(0.02)
                        .text("Min-Move (\")"),
                );
                ui.add(
                    egui::Slider::new(&mut self.controller.params.dec_backlash_ms, 0.0..=1200.0)
                        .step_by(10.0)
                        .text(t("DEC Backlash (ms)", "DEC-Getriebespiel (ms)")),
                );
                if self.controller.params.dec_backlash_ms > 15.0 {
                    if self.controller.params.backlash_mode == BacklashMode::FixedFactor {
                        ui.add(
                            egui::Slider::new(
                                &mut self.controller.params.dec_backlash_comp_factor,
                                0.0..=1.0,
                            )
                            .step_by(0.05)
                            .text(t("Backlash comp.", "Spiel-Komp.")),
                        );
                    }
                    if self.controller.last_backlash_kick_ms > 0 {
                        ui.small(l10n!(
                            "⚡ Last backlash kick: +{} ms",
                            "⚡ Letzter Backlash-Kick: +{} ms",
                            self.controller.last_backlash_kick_ms,
                        ));
                    }
                }
                if self.ppec_enabled {
                    ui.add(
                        egui::Slider::new(&mut self.ppec.predictive_weight, 0.0..=1.0)
                            .step_by(0.05)
                            .text(t("PPEC weight", "PPEC-Gewicht")),
                    );
                    ui.horizontal(|ui| {
                        ui.small(t("Post-slew:", "Nach Schwenk:"));
                        ui.selectable_value(
                            &mut self.cfg.hardware.post_slew_pe_mode,
                            PostSlewPeMode::RelockSidereal,
                            t("Phase re-lock", "Phase einlernen"),
                        );
                        ui.selectable_value(
                            &mut self.cfg.hardware.post_slew_pe_mode,
                            PostSlewPeMode::GuideImmediately,
                            t("Guide immediately", "Sofort guiden"),
                        );
                    });
                }
                if self.temporal_mode == TemporalMode::NeuralCorrector {
                    ui.add(
                        egui::Slider::new(
                            &mut self.corrector.max_correction_as,
                            0.2..=2.5,
                        )
                        .step_by(0.1)
                        .text(t("Max AI corr. (\")", "Max. KI-Korr. (\")")),
                    );
                }
                let hp_label = if let Some(ref prof) = self.dark_cal.profile {
                    format!(
                        "{} ({} HP + {} RTS)",
                        prof.bad_pixels.len(),
                        prof.static_hp_count,
                        prof.rts_pixel_count
                    )
                } else {
                    format!("{}", self.wizard.report.hot_pixels.len())
                };
                ui.small(format!(
                    "2D-Matrix: {} | BPM: {} | Bans: {}",
                    if self.calib_matrix.valid {
                        t("ACTIVE", "AKTIV")
                    } else {
                        t("0° Default", "0° Std")
                    },
                    hp_label,
                    self.orchestrator.banned_objects.len()
                ));
                ui.separator();

                let p = &mut self.controller.params;

                ui.small(t("DEC direction decision:", "DEC-Richtungsentscheid:"));
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut p.dec_algorithm, DecAlgorithm::ArgusClassic, "Argus")
                        .on_hover_text(t(
                            "Default: Kalman estimate with hysteresis.",
                            "Standard: Kalman-Schätzung mit Hysterese.",
                        ));
                    ui.selectable_value(&mut p.dec_algorithm, DecAlgorithm::ResistSwitch, "Resist Switch")
                        .on_hover_text(t(
                            "Like PHD2: switches direction only after several frames agree, large jumps immediately.",
                            "Wie PHD2: Richtungswechsel erst, wenn mehrere Bilder übereinstimmen, große Sprünge sofort.",
                        ));
                    ui.selectable_value(&mut p.dec_algorithm, DecAlgorithm::Sequential, t("Sequential", "Sequenziell"))
                        .on_hover_text(t(
                            "Statistical test (CUSUM) against the measured noise: fewest direction changes, slightly higher RMS.",
                            "Statistischer Test (CUSUM) gegen das gemessene Rauschen: die wenigsten Richtungswechsel, etwas höherer RMS.",
                        ));
                });

                ui.small(t("Backlash compensation:", "Spiel-Kompensation:"));
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut p.backlash_mode, BacklashMode::FixedFactor, t("Fixed factor", "Fester Anteil"))
                        .on_hover_text(t(
                            "Default: a fixed share of the measured backlash on each DEC reversal.",
                            "Standard: fester Anteil des gemessenen Spiels bei jedem DEC-Richtungswechsel.",
                        ));
                    ui.selectable_value(&mut p.backlash_mode, BacklashMode::Adaptive, t("Adaptive", "Lernend"))
                        .on_hover_text(t(
                            "Learns the backlash from the star motion after each reversal and lowers it when the kick overshoots.",
                            "Lernt das Spiel aus der Sternbewegung nach jedem Wechsel und senkt es, wenn der Kick überschießt.",
                        ));
                });
                if p.backlash_mode == BacklashMode::Adaptive {
                    let b = &self.controller.backlash;
                    ui.small(l10n!(
                        "Learned: {:.0} ± {:.0} ms ({} measurements)",
                        "Gelernt: {:.0} ± {:.0} ms ({} Messungen)",
                        b.estimate_ms,
                        b.sigma_ms,
                        b.events,
                    ));
                }

                let p = &mut self.controller.params;
                ui.checkbox(
                    &mut p.innovation_gate,
                    t("Reject outlier frames", "Ausreißer-Bilder verwerfen"),
                )
                .on_hover_text(t(
                    "Skips a frame whose measurement does not fit the Kalman prediction (chi-square test). Three in a row count as a real jump. Classic temporal mode only.",
                    "Überspringt ein Bild, dessen Messung nicht zur Kalman-Vorhersage passt (Chi-Quadrat-Test). Drei in Folge gelten als echter Sprung. Nur im klassischen Temporal-Modus.",
                ));
                if p.innovation_gate && self.controller.rejected_frames > 0 {
                    ui.small(l10n!(
                        "Rejected: {} frames",
                        "Verworfen: {} Bilder",
                        self.controller.rejected_frames,
                    ));
                }

                let p = &mut self.controller.params;
                ui.add(
                    egui::Slider::new(&mut p.max_ra_ms, 100..=3000)
                        .step_by(50.0)
                        .text(t("Max RA pulse (ms)", "Max. RA-Puls (ms)")),
                );
                ui.add(
                    egui::Slider::new(&mut p.max_dec_ms, 100..=3000)
                        .step_by(50.0)
                        .text(t("Max DEC pulse (ms)", "Max. DEC-Puls (ms)")),
                );
                ui.add(
                    egui::Slider::new(&mut p.guide_rate_dec_arcsec_s, 0.0..=15.0)
                        .step_by(0.25)
                        .text(t("DEC guide rate (\"/s)", "DEC-Guide-Rate (\"/s)")),
                )
                .on_hover_text(t(
                    "0 = same as RA. Set by calibration and mount.",
                    "0 = wie RA. Wird von Kalibrierung und Montierung gesetzt.",
                ));
            });
    }
}
