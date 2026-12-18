//! Datensammel-Modus: Abschnitt im Cloud-Tab, Rückfrage-Fenster (Hochladen / Später / Löschen)
//! und die Optik-Angaben (Bauart, Öffnung), die in jede Annotation einfließen.

use crate::cloud::dataset::{self, DATASET_DIR};
use crate::ui::{ActiveTab, ArgusApp};
use crate::ui::i18n::{is_de, t};
use eframe::egui::{self, Color32, RichText};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const REC_RED: Color32 = Color32::from_rgb(235, 90, 90);
const MUTED: Color32 = Color32::from_rgb(160, 175, 192);

fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

impl ArgusApp {
    /// Lichtweg, Bauart und Öffnung der Optik vor der Guide-Kamera (Hardware-Tab und
    /// Datensammel-Modus). Der interne `telescope_type` folgt aus Lichtweg und Bauart.
    pub(in crate::ui) fn show_optics_detail_controls(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut oag = self.cfg.optics.uses_oag();
        ui.horizontal(|ui| {
            ui.label(t("Guide light path:", "Lichtweg zur Guide-Kamera:"));
            ui.selectable_value(&mut oag, false, t("Guide scope", "Leitrohr"))
                .on_hover_text(t(
                    "The guide camera sits on its own guide scope.",
                    "Die Guide-Kamera sitzt an einem eigenen Leitrohr.",
                ));
            ui.selectable_value(&mut oag, true, t("OAG (off-axis guider)", "OAG (Off-Axis-Guider)"))
                .on_hover_text(t(
                    "The guide camera looks through the main telescope via an off-axis guider. Then enter design and aperture of the main telescope below.",
                    "Die Guide-Kamera schaut über einen Off-Axis-Guider durch das Hauptteleskop. Dann unten Bauart und Öffnung des Hauptteleskops eintragen.",
                ));
        });
        if oag != self.cfg.optics.uses_oag() {
            self.cfg.optics.telescope_type = if oag { "oag".into() } else { "refractor".into() };
            self.cfg.optics.sync_telescope_type();
            changed = true;
        }
        ui.horizontal(|ui| {
            ui.label(t("Optical design:", "Bauart der Optik:"));
            let current = self.cfg.optics.optical_design.clone();
            let label = |id: &str| -> &'static str {
                match id {
                    "refractor_achromat" => t("Refractor: achromat", "Refraktor: Achromat"),
                    "refractor_ed" => t("Refractor: ED doublet", "Refraktor: ED-Dublett"),
                    "refractor_apo" => t("Refractor: apochromat (triplet)", "Refraktor: Apochromat (Triplett)"),
                    "refractor" => t("Refractor: lens type unknown", "Refraktor: Linsentyp unbekannt"),
                    "newton" => "Newton",
                    "sct" => "Schmidt-Cassegrain",
                    "rc" => "Ritchey-Chrétien",
                    "mak" => "Maksutov",
                    "other" => t("Other", "Andere"),
                    _ => t("Unknown", "Unbekannt"),
                }
            };
            egui::ComboBox::from_id_salt("optical_design_combo")
                .selected_text(label(&current))
                .show_ui(ui, |ui| {
                    for id in [
                        "",
                        "refractor_achromat",
                        "refractor_ed",
                        "refractor_apo",
                        "refractor",
                        "newton",
                        "sct",
                        "rc",
                        "mak",
                        "other",
                    ] {
                        if ui
                            .selectable_value(&mut self.cfg.optics.optical_design, id.to_string(), label(id))
                            .changed()
                        {
                            changed = true;
                        }
                    }
                })
                .response
                .on_hover_text(t(
                    "Design of the optics the guide camera looks through (for an OAG: the main telescope). For refractors the lens type matters: achromats without an IR-cut filter show a strong colour halo around the stars.",
                    "Bauart der Optik, durch die die Guide-Kamera schaut (beim OAG: das Hauptteleskop). Bei Refraktoren zählt der Linsentyp: Achromate ohne IR-Sperrfilter zeigen einen starken Farbsaum um die Sterne.",
                ));
        });
        if changed {
            self.cfg.optics.sync_telescope_type();
        }
        ui.horizontal(|ui| {
            ui.label(t("Aperture (mm):", "Öffnung (mm):"));
            if ui
                .add(
                    egui::DragValue::new(&mut self.cfg.optics.aperture_mm)
                        .range(0.0..=1000.0)
                        .speed(1.0)
                        .max_decimals(0),
                )
                .on_hover_text(t(
                    "Aperture of the optics the guide camera looks through (for an OAG: the main telescope). 0 = unknown.",
                    "Öffnung der Optik, durch die die Guide-Kamera schaut (beim OAG: das Hauptteleskop). 0 = unbekannt.",
                ))
                .changed()
            {
                changed = true;
            }
            if self.cfg.optics.aperture_mm > 0.0 {
                ui.label(
                    RichText::new(format!("f/{:.1}", self.cfg.optics.focal_length_mm / self.cfg.optics.aperture_mm))
                        .color(MUTED),
                );
            }
        });
        if changed {
            self.save_config();
        }
    }

    /// Brennweite und Pixelgröße (im Hardware-Tab als Schieberegler, hier kompakt für den
    /// Datensammel-Modus, damit alle Optik-Angaben an einer Stelle stehen).
    fn show_focal_pixel_controls(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label(t("Focal length (mm):", "Brennweite (mm):"));
            changed |= ui
                .add(
                    egui::DragValue::new(&mut self.cfg.optics.focal_length_mm)
                        .range(50.0..=2500.0)
                        .speed(1.0)
                        .max_decimals(0),
                )
                .on_hover_text(t(
                    "Effective focal length of the optics the guide camera looks through, including reducers or Barlows (for an OAG: the main telescope). Same value as in the Hardware tab.",
                    "Effektive Brennweite der Optik, durch die die Guide-Kamera schaut, inklusive Reducer oder Barlow (beim OAG: das Hauptteleskop). Derselbe Wert wie im Hardware-Tab.",
                ))
                .changed();
            ui.add_space(8.0);
            ui.label(t("Pixel size (µm):", "Pixelgröße (µm):"));
            // Liefert der Kameratreiber die Pixelgröße (inkl. Binning), gilt dieser Wert.
            let from_camera = self.cfg.hardware.auto_sync_hardware_optics
                && self.cam_info.as_ref().is_some_and(|i| i.pixel_size_um > 0.2);
            if from_camera {
                ui.label(format!("{:.2}", self.cfg.optics.pixel_size_um)).on_hover_text(t(
                    "Reported by the camera driver (including binning).",
                    "Vom Kameratreiber gemeldet (inklusive Binning).",
                ));
            } else {
                changed |= ui
                    .add(
                        egui::DragValue::new(&mut self.cfg.optics.pixel_size_um)
                            .range(1.0..=12.0)
                            .speed(0.01)
                            .max_decimals(2),
                    )
                    .on_hover_text(t(
                        "No camera connected or hardware sync off: enter manually.",
                        "Keine Kamera verbunden oder Hardware-Sync aus: von Hand eintragen.",
                    ))
                    .changed();
            }
            ui.label(RichText::new(format!("{:.2}\"/px", self.plate_scale())).color(MUTED));
        });
        if changed {
            self.save_config();
        }
    }

    /// Abschnitt "Datensammel-Modus" im Cloud-Tab.
    pub(in crate::ui) fn show_training_mode_section(&mut self, ui: &mut egui::Ui, uploading: bool, progress: f32) {
        // Ausstehende Daten alle paar Sekunden neu zählen (Dateisystem, nicht pro Frame)
        if self.training_pending_at.elapsed() > Duration::from_secs(3) {
            self.refresh_training_pending();
            self.training_pending_at = Instant::now();
        }

        ui.heading(t(
            "🛰 Training Data Mode (maximum collection)",
            "🛰 Datensammel-Modus (maximale Sammlung)",
        ));
        ui.label(
            RichText::new(t(
                "For clear nights: Argus stores every star of every frame as a 32x32 crop together with a full annotation, while you loop or guide as usual. Everything stays on this computer until you click upload.",
                "Für klare Nächte: Argus speichert jeden Stern aus jedem Bild als 32x32-Ausschnitt mit vollständiger Annotation, während du ganz normal loopst oder guidest. Alles bleibt auf diesem Rechner, bis du auf Hochladen klickst.",
            ))
            .small()
            .color(MUTED),
        );
        egui::CollapsingHeader::new(t("What exactly is recorded?", "Was genau wird aufgezeichnet?"))
            .id_salt("training_mode_details")
            .show(ui, |ui| {
                ui.label(
                    RichText::new(t(
                        "Per frame: all star crops (32x32 px, as seen by the AI after calibration), UTC time, exposure, gain, binning, sensor temperature, calibration status, sky background, sky position of the mount (RA/Dec, hour angle, pier side), rotator angle, guiding state, measured error, sent corrections, AI predictions with uncertainty and swarm weights, star brightness and size, a seeing estimate when Argus is confident about it, and every 10th frame the star-shape map (PSF) the AI uses. While the stars are lost (clouds), only every 10th frame is recorded.\nPer session: camera model and sensor values (ADC bits, electrons per ADU), optics (design, aperture, focal length, filter), mount model, the noise values of your dark library, Argus version and model.\nNever recorded: your location, serial numbers, user or computer names, file paths.",
                        "Pro Bild: alle Stern-Ausschnitte (32x32 px, so wie die KI sie nach der Kalibrierung sieht), UTC-Zeit, Belichtung, Gain, Binning, Sensortemperatur, Kalibrierstatus, Himmelshintergrund, Himmelsposition der Montierung (RA/Dec, Stundenwinkel, Pier-Seite), Rotatorwinkel, Guiding-Zustand, gemessene Abweichung, gesendete Korrekturen, KI-Vorhersagen mit Unsicherheit und Schwarm-Gewichten, Sternhelligkeit und -größe, eine Seeing-Schätzung, wenn Argus sich dabei sicher ist, und alle 10 Bilder die Sternform-Karte (PSF), mit der die KI arbeitet. Solange die Sterne verloren sind (Wolken), wird nur jedes 10. Bild aufgezeichnet.\nPro Sitzung: Kameramodell und Sensorwerte (ADC-Bits, Elektronen pro ADU), Optik (Bauart, Öffnung, Brennweite, Filter), Montierungsmodell, die Rauschwerte deiner Dark-Library, Argus-Version und Modell.\nNie aufgezeichnet: dein Standort, Seriennummern, Benutzer- oder Rechnernamen, Dateipfade.",
                    ))
                    .small(),
                );
            });
        ui.add_space(4.0);

        self.show_optics_detail_controls(ui);
        self.show_focal_pixel_controls(ui);
        if self.cfg.optics.aperture_mm <= 0.0
            || self.cfg.optics.optical_design.is_empty()
            || self.cfg.optics.optical_design == "refractor"
        {
            ui.colored_label(
                Color32::from_rgb(235, 203, 139),
                t(
                    "Tip: enter optical design (for refractors including the lens type) and aperture, they make the data much more valuable.",
                    "Tipp: Bauart (bei Refraktoren mit Linsentyp) und Öffnung eintragen, das macht die Daten deutlich wertvoller.",
                ),
            );
        }
        if self.training_mode_active() {
            ui.label(
                RichText::new(t(
                    "Changing the optics while recording closes the current session and starts a new one, so every session keeps the correct setup.",
                    "Änderst du die Optik während der Aufnahme, wird die laufende Sitzung abgeschlossen und eine neue begonnen, damit jede Sitzung das richtige Setup behält.",
                ))
                .small()
                .color(MUTED),
            );
        }
        ui.horizontal(|ui| {
            let mut changed = false;
            changed |= ui
                .add(
                    egui::Slider::new(&mut self.cfg.cloud.training_max_stars, 4..=64)
                        .text(t("stars per frame", "Sterne pro Bild")),
                )
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(&mut self.cfg.cloud.training_disk_cap_gb, 1.0..=200.0)
                        .logarithmic(true)
                        .max_decimals(0)
                        .text(t("GB max. on disk", "GB max. auf der Platte")),
                )
                .changed();
            if changed {
                self.save_config();
            }
        });
        ui.add_space(4.0);

        let active = self.training_mode_active();
        let btn_txt = if active {
            t("■ Stop data collection", "■ Datensammlung beenden")
        } else {
            t("● Start data collection", "● Datensammlung starten")
        };
        let btn = egui::Button::new(RichText::new(btn_txt).strong().color(Color32::from_rgb(15, 22, 32)))
            .fill(if active { Color32::from_rgb(235, 203, 139) } else { REC_RED })
            .min_size(egui::vec2(220.0, 28.0));
        if ui.add(btn).clicked() {
            if active {
                self.stop_training_mode();
            } else {
                self.start_training_mode();
            }
        }

        if let Some(rec) = self.dataset_recorder.as_ref() {
            let hours = (dataset::unix_ms_now().saturating_sub(rec.started_ms) as f64 / 3.6e6).max(1e-6);
            ui.colored_label(
                REC_RED,
                if is_de() {
                    format!(
                        "● Aufnahme läuft: {} Bilder, {} Sterne, {:.0} MB ({:.0} MB/h)",
                        rec.frames_total,
                        rec.patches_total,
                        mb(rec.bytes_total),
                        mb(rec.bytes_total) / hours
                    )
                } else {
                    format!(
                        "● Recording: {} frames, {} stars, {:.0} MB ({:.0} MB/h)",
                        rec.frames_total,
                        rec.patches_total,
                        mb(rec.bytes_total),
                        mb(rec.bytes_total) / hours
                    )
                },
            );
            let s = &rec.last_seeing;
            let seeing_txt = match (s.fwhm_arcsec, s.fwhm_px) {
                (Some(fa), _) => format!("{} {:.2}\" FWHM", t("Seeing estimate:", "Seeing-Schätzung:"), fa),
                (None, Some(fp)) => format!(
                    "{} {:.1} px FWHM ({}: {})",
                    t("Star size", "Sterngröße"),
                    fp,
                    t("no seeing value, reason", "kein Seeing-Wert, Grund"),
                    s.reason
                ),
                _ => t("Seeing estimate: waiting for clean stars", "Seeing-Schätzung: warte auf saubere Sterne").to_string(),
            };
            ui.label(RichText::new(seeing_txt).small().color(MUTED));
            if !self.looping {
                ui.colored_label(
                    Color32::from_rgb(235, 203, 139),
                    t("Start the loop to record frames.", "Starte den Loop, damit Bilder aufgezeichnet werden."),
                );
            }
        }
        if self.training_cap_reached {
            ui.colored_label(
                Color32::from_rgb(235, 203, 139),
                t(
                    "Disk limit reached, recording paused. Upload or delete data, or raise the limit.",
                    "Speichergrenze erreicht, Aufnahme pausiert. Daten hochladen oder löschen oder die Grenze erhöhen.",
                ),
            );
        }

        ui.add_space(6.0);
        let p = &self.training_pending;
        if p.frames > 0 {
            ui.label(if is_de() {
                format!(
                    "Bereit zum Hochladen: {} Bilder in {} Teil(en), {:.0} MB",
                    p.frames,
                    p.parts.len(),
                    mb(p.bytes)
                )
            } else {
                format!(
                    "Ready to upload: {} frames in {} part(s), {:.0} MB",
                    p.frames,
                    p.parts.len(),
                    mb(p.bytes)
                )
            });
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!uploading, egui::Button::new(t("📤 Upload now", "📤 Jetzt hochladen")))
                    .clicked()
                {
                    self.upload_training_data();
                }
                let del_txt = if self.training_delete_armed {
                    t("🗑 Really delete?", "🗑 Wirklich löschen?")
                } else {
                    t("🗑 Delete", "🗑 Löschen")
                };
                if ui.add_enabled(!uploading, egui::Button::new(del_txt)).clicked() {
                    if self.training_delete_armed {
                        self.delete_training_data();
                    } else {
                        self.training_delete_armed = true;
                    }
                }
            });
        } else if !active {
            ui.label(RichText::new(t("No recorded data on disk.", "Keine aufgezeichneten Daten auf der Platte.")).small().color(MUTED));
        }
        if uploading {
            ui.add(egui::ProgressBar::new(progress).show_percentage().animate(true));
        }
        ui.label(
            RichText::new(if is_de() {
                format!("Speicherort: {}", Path::new(DATASET_DIR).display())
            } else {
                format!("Location: {}", Path::new(DATASET_DIR).display())
            })
            .small()
            .color(MUTED),
        );
    }

    fn active_training_paths(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        match self.dataset_recorder.as_ref() {
            Some(r) => (Some(r.active_part_dir().to_path_buf()), Some(r.session_dir().to_path_buf())),
            None => (None, None),
        }
    }

    pub(in crate::ui) fn upload_training_data(&mut self) {
        let (part, session) = self.active_training_paths();
        dataset::spawn_upload_pending(
            self.cfg.cloud.training_upload_url.clone(),
            PathBuf::from(DATASET_DIR),
            part,
            session,
            self.cloud_hub.clone(),
        );
        self.training_delete_armed = false;
    }

    fn delete_training_data(&mut self) {
        let (part, session) = self.active_training_paths();
        dataset::delete_pending(Path::new(DATASET_DIR), part.as_deref(), session.as_deref());
        self.training_delete_armed = false;
        self.training_cap_reached = false;
        self.training_disk_base = dataset::total_disk_bytes(Path::new(DATASET_DIR))
            .saturating_sub(self.dataset_recorder.as_ref().map(|r| r.bytes_total).unwrap_or(0));
        self.refresh_training_pending();
    }

    /// Rückfrage nach einer Sitzung bzw. beim Start: Hochladen / Später / Löschen.
    pub(in crate::ui) fn show_training_prompt_window(&mut self, ctx: &egui::Context) {
        if !self.show_training_prompt || self.welcome.active {
            return;
        }
        let p = self.training_pending.clone();
        if p.frames == 0 {
            self.show_training_prompt = false;
            return;
        }
        let mut action = 0u8; // 1 = hochladen, 2 = später, 3 = löschen
        egui::Window::new(t("🛰 Training data ready", "🛰 Trainingsdaten bereit"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(440.0)
            .show(ctx, |ui| {
                ui.label(if is_de() {
                    format!(
                        "Auf der Platte liegen {} Bilder ({:.0} MB) aus {} Sitzung(en) im Datensammel-Modus. Möchtest du sie jetzt hochladen und Argus beim Lernen helfen?",
                        p.frames,
                        mb(p.bytes),
                        p.sessions
                    )
                } else {
                    format!(
                        "There are {} frames ({:.0} MB) from {} training data session(s) on disk. Would you like to upload them now and help Argus learn?",
                        p.frames,
                        mb(p.bytes),
                        p.sessions
                    )
                });
                ui.label(
                    RichText::new(t(
                        "Sent to upload.argusguiding.com in parts of under 25 MB. Uploaded parts are deleted locally. If you choose later, Argus asks again at the next start.",
                        "Wird in Teilen unter 25 MB an upload.argusguiding.com gesendet. Hochgeladene Teile werden lokal gelöscht. Bei „Später“ fragt Argus beim nächsten Start erneut.",
                    ))
                    .small()
                    .color(MUTED),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let up = egui::Button::new(
                        RichText::new(t("📤 Upload now", "📤 Jetzt hochladen")).strong().color(Color32::from_rgb(15, 22, 32)),
                    )
                    .fill(Color32::from_rgb(108, 182, 230));
                    if ui.add(up).clicked() {
                        action = 1;
                    }
                    if ui.button(t("Later", "Später")).clicked() {
                        action = 2;
                    }
                    let del_txt = if self.training_delete_armed {
                        t("🗑 Really delete?", "🗑 Wirklich löschen?")
                    } else {
                        t("🗑 Delete", "🗑 Löschen")
                    };
                    if ui.button(del_txt).clicked() {
                        if self.training_delete_armed {
                            action = 3;
                        } else {
                            self.training_delete_armed = true;
                        }
                    }
                });
            });
        match action {
            1 => {
                self.upload_training_data();
                self.show_training_prompt = false;
                self.active_tab = ActiveTab::Cloud;
            }
            2 => {
                self.show_training_prompt = false;
                self.training_delete_armed = false;
            }
            3 => {
                self.delete_training_data();
                self.show_training_prompt = false;
            }
            _ => {}
        }
    }
}
