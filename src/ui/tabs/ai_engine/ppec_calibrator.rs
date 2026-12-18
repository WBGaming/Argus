//! AI-Engine-Tab, Gruppe "Continuous Background Calibrator" (rollierender PPEC).

use crate::control::ppec::PostSlewPeMode;
use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;

impl ArgusApp {
    pub(in crate::ui) fn show_ai_ppec_calibrator(&mut self, ui: &mut egui::Ui) {
        ui.strong(t(
            "Continuous Background Calibrator (30–60 Min Rolling PPEC)",
            "Kontinuierlicher Dauer-Kalibrierer (30–60 Min. Rolling PPEC)",
        ));
        ui.checkbox(
            &mut self.ppec.bg_calibrator_enabled,
            t("Background spectral analysis enabled (every 30 s)", "Hintergrund-Spektralanalyse aktiv (alle 30 s)"),
        );
        ui.checkbox(
            &mut self.ppec.empirical_enabled,
            t("Phase-folded worm-tooth PEC (120 bins)", "Phasen-gefaltete Zahnlücken-PEC (120 Bins)"),
        );
        ui.add(
            egui::Slider::new(&mut self.ppec.bg_window_minutes, 10.0..=60.0)
                .step_by(5.0)
                .text(t("Analysis window (minutes)", "Analyse-Fenster (Minuten)")),
        );
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.ppec.fast_enabled, t("Fast PE", "Schneller PE"));
            ui.checkbox(&mut self.ppec.slow_enabled, t("Main worm PE", "Großer Schnecken-PE"));
            if ui
                .add_enabled(
                    !self.ppec.is_refining(),
                    egui::Button::new(t("🔄 Refine Now", "🔄 Jetzt verfeinern")),
                )
                .clicked()
            {
                self.ppec.trigger_background_refine();
            }
            if ui.button(t("Reset PPEC", "PPEC leeren")).clicked() {
                self.ppec.reset();
            }
        });
        ui.label(if is_de() {
            format!(
                "Puffer: {:.1}/{:.0} Min. | Verfeinerungen: {} | 120-Bin PEC: {} | Signatur: {}",
                self.ppec.buffer_span_minutes(),
                self.ppec.bg_window_minutes,
                self.ppec.refinement_count(),
                if self.ppec.empirical_ready() { "AKTIV" } else { "sammelt" },
                if self.ppec.has_mount_signature() { "GESPEICHERT" } else { "noch offen" }
            )
        } else {
            format!(
                "Buffer: {:.1}/{:.0} min | Refinements: {} | 120-Bin PEC: {} | Signature: {}",
                self.ppec.buffer_span_minutes(),
                self.ppec.bg_window_minutes,
                self.ppec.refinement_count(),
                if self.ppec.empirical_ready() { "ACTIVE" } else { "collecting" },
                if self.ppec.has_mount_signature() { "SAVED" } else { "pending" }
            )
        });
        if self.ppec.refinement_count() > 0 {
            // Signal/Rausch-Verhältnis der letzten Spektralanalyse (gilt ab 2.4 schnell bzw. 2.0 langsam als echt)
            ui.small(if is_de() {
                format!(
                    "Signal/Rauschen der Perioden: schnell {:.1} (zuverlässig ab 2,4) | langsam {:.1} (ab 2,0)",
                    self.ppec.fast_snr(),
                    self.ppec.slow_snr()
                )
            } else {
                format!(
                    "Period signal-to-noise: fast {:.1} (reliable from 2.4) | slow {:.1} (from 2.0)",
                    self.ppec.fast_snr(),
                    self.ppec.slow_snr()
                )
            });
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(t("Post-slew (PPEC phase):", "Nach Schwenk (PPEC-Phase):"));
            ui.selectable_value(
                &mut self.cfg.hardware.post_slew_pe_mode,
                PostSlewPeMode::RelockSidereal,
                t("🛰 Re-lock phase first (Sidereal)", "🛰 Erst Phase einlernen (Sidereal)"),
            );
            ui.selectable_value(
                &mut self.cfg.hardware.post_slew_pe_mode,
                PostSlewPeMode::GuideImmediately,
                t("▶ Guide immediately (BG re-lock)", "▶ Sofort guiden (Hintergrund-Lock)"),
            );
        });
        ui.small(match self.cfg.hardware.post_slew_pe_mode {
            PostSlewPeMode::RelockSidereal => t(
                "After a GoTo/flip the mount tracks briefly at sidereal rate while Argus locks onto your mount's worm signature (and warms up V4), then full guiding starts.",
                "Nach GoTo/Umschlag läuft die Montierung kurz frei auf Sterngeschwindigkeit; Argus rastet auf deine Montierungs-Signatur ein (und wärmt V4 auf), danach startet volles Guiding.",
            ),
            PostSlewPeMode::GuideImmediately => t(
                "After a GoTo/flip guiding starts immediately (PPEC temporarily 0% until the phase locks cleanly in the background).",
                "Nach GoTo/Umschlag startet Guiding sofort (PPEC vorübergehend 0 %, bis die Phase im Hintergrund sicher eingerastet ist).",
            ),
        });
        ui.checkbox(
            &mut self.viewport.debug_ai_overlay,
            t(
                "🧠 Developer Debug: AI X-Ray Overlay (star mesh, Hive rays, vectors & σ ellipses)",
                "🧠 Entwickler-Ansicht: KI-X-Ray-Überlagerung (Stern-Gitter, Hive-Strahlen, Vektoren & σ-Ellipsen)",
            ),
        );
        ui.checkbox(
            &mut self.cfg.guiding.diag_dump_on_star_lost_error,
            t(
                "💾 Save diagnostic FITS on Star-Lost error (max 1× per incident in logs/)",
                "💾 Diagnose-FITS bei Sternverlust-Fehler speichern (max. 1× pro Vorfall in logs/)",
            ),
        );
    }
}
