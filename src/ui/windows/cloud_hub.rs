//! Fenster "Argus Cloud Hub": Modell-Downloader und Opt-In-Trainingsdaten-Upload.

use crate::cloud::{
    LocalModelStatus, check_local_model_status, spawn_download_models, spawn_fetch_manifest,
    spawn_upload_training_samples,
};
use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use eframe::egui;
use std::path::{Path, PathBuf};

impl ArgusApp {
    /// Modales Fenster für den Argus Cloud Hub (KI-Modell-Downloader + Opt-In Trainings-Telemetrie).
    pub(in crate::ui) fn show_cloud_hub_window(&mut self, ctx: &egui::Context) {
        if !self.show_cloud_window {
            return;
        }
        let mut open = self.show_cloud_window;
        let snapshot = self.cloud_hub.lock().unwrap().clone();
        let models_dir = Path::new("models");

        egui::Window::new(t(
            "☁ Argus Cloud — AI Models & Telemetry",
            "☁ Argus Cloud — KI-Modelle & Telemetrie",
        ))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .vscroll(true)
            .default_width(640.0)
            .show(ctx, |ui| {
                // --- Sektion 0: Argus-Update (signiert, nur auf Klick) ---
                self.show_app_update_section(ui);
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // --- Sektion 1: KI-Modell-CDN ---
                ui.horizontal(|ui| {
                    ui.heading(t(
                        "🧠 AI Models (models.argusguiding.com)",
                        "🧠 KI-Modelle (models.argusguiding.com)",
                    ));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let refresh_enabled =
                            !snapshot.is_fetching_manifest && !snapshot.is_downloading;
                        if ui
                            .add_enabled(
                                refresh_enabled,
                                egui::Button::new(t("🔄 Check now", "🔄 Jetzt prüfen")),
                            )
                            .on_hover_text(t(
                                "Fetches the model list from models.argusguiding.com",
                                "Lädt die Modell-Liste von models.argusguiding.com",
                            ))
                            .clicked()
                        {
                            spawn_fetch_manifest(
                                self.cfg.cloud.model_cdn_url.clone(),
                                self.cloud_hub.clone(),
                            );
                        }
                    });
                });

                ui.label(
                    egui::RichText::new(t(
                        "Official Argus AI models are downloaded from the encrypted Argus CDN, verified via SHA-256, and decrypted strictly in RAM (.argusm containers).",
                        "Offizielle Argus-KI-Modelle werden direkt vom verschlüsselten Argus-CDN geladen, per SHA-256 geprüft und (bei .argusm-Containern) ausschließlich im Arbeitsspeicher entschlüsselt.",
                    ))
                    .small()
                    .color(egui::Color32::from_rgb(165, 180, 198)),
                );
                if ui
                    .checkbox(
                        &mut self.cfg.cloud.auto_check_updates,
                        t(
                            "Check for new models automatically at startup",
                            "Beim Start automatisch nach neuen Modellen suchen",
                        ),
                    )
                    .on_hover_text(t(
                        "Off by default: without this, Argus only connects to the CDN when you click.",
                        "Standardmäßig aus: ohne Haken verbindet sich Argus nur nach deinem Klick mit dem CDN.",
                    ))
                    .changed()
                {
                    self.save_config();
                }
                ui.add_space(6.0);

                if !snapshot.status_message.is_empty() {
                    ui.colored_label(
                        egui::Color32::from_rgb(136, 192, 208),
                        &snapshot.status_message,
                    );
                }
                if let Some(ref err) = snapshot.last_error {
                    ui.colored_label(egui::Color32::from_rgb(235, 110, 110), err);
                }

                if snapshot.is_downloading {
                    ui.add_space(4.0);
                    ui.label(&snapshot.active_download_label);
                    ui.add(
                        egui::ProgressBar::new(snapshot.progress)
                            .show_percentage()
                            .animate(true),
                    );
                }

                ui.add_space(6.0);
                if let Some(ref manifest) = snapshot.manifest {
                    // Ältere Generationen (tier "legacy") nur einzeln, nicht im Sammel-Download
                    let missing_or_outdated: Vec<_> = manifest
                        .models
                        .iter()
                        .filter(|m| {
                            m.tier != "legacy"
                                && check_local_model_status(models_dir, m)
                                    != LocalModelStatus::Installed
                        })
                        .cloned()
                        .collect();

                    if !missing_or_outdated.is_empty() {
                        let total_mb: f64 = missing_or_outdated
                            .iter()
                            .map(|m| m.size as f64 / (1024.0 * 1024.0))
                            .sum();
                        let dl_all_lbl = if is_de() {
                            format!(
                                "⬇ Alle fehlenden Modelle laden ({} Dateien, {:.1} MB)",
                                missing_or_outdated.len(),
                                total_mb
                            )
                        } else {
                            format!(
                                "⬇ Download all missing models ({} files, {:.1} MB)",
                                missing_or_outdated.len(),
                                total_mb
                            )
                        };
                        let btn = egui::Button::new(
                            egui::RichText::new(dl_all_lbl)
                                .strong()
                                .color(egui::Color32::from_rgb(15, 22, 32)),
                        )
                        .fill(egui::Color32::from_rgb(136, 192, 208));
                        if ui
                            .add_enabled(!snapshot.is_downloading, btn)
                            .clicked()
                        {
                            spawn_download_models(
                                missing_or_outdated,
                                PathBuf::from("models"),
                                self.cloud_hub.clone(),
                            );
                        }
                        ui.add_space(6.0);
                    }

                    egui::ScrollArea::vertical()
                        .id_salt("cloud_models_scroll")
                        .max_height(240.0)
                        .show(ui, |ui| {
                            for entry in &manifest.models {
                                let status = check_local_model_status(models_dir, entry);
                                egui::Frame::group(ui.style())
                                    .fill(egui::Color32::from_rgb(22, 29, 41))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                ui.horizontal(|ui| {
                                                    ui.strong(&entry.name);
                                                    let (badge_col, badge_txt) = match entry.tier.as_str() {
                                                        "recommended" => (egui::Color32::from_rgb(163, 190, 140), t("RECOMMENDED", "EMPFOHLEN")),
                                                        "fast" => (egui::Color32::from_rgb(136, 192, 208), t("FAST", "SCHNELL")),
                                                        "lite" => (egui::Color32::from_rgb(235, 203, 139), "LITE"),
                                                        "ultra" => (egui::Color32::from_rgb(215, 150, 245), "ULTRA"),
                                                        "legacy" => (egui::Color32::from_rgb(130, 140, 155), t("LEGACY", "ÄLTER")),
                                                        _ => (egui::Color32::from_rgb(180, 142, 173), t("CORE", "KERN")),
                                                    };
                                                    ui.colored_label(
                                                        badge_col,
                                                        egui::RichText::new(format!("[{badge_txt}]")).small().strong(),
                                                    );
                                                });
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "{}  •  {:.2} MB",
                                                        entry.desc,
                                                        entry.size as f64 / (1024.0 * 1024.0)
                                                    ))
                                                    .small()
                                                    .color(egui::Color32::from_rgb(170, 182, 196)),
                                                );
                                            });
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| match status {
                                                    LocalModelStatus::Installed => {
                                                        ui.colored_label(
                                                            egui::Color32::from_rgb(163, 190, 140),
                                                            t("✓ Installed", "✓ Installiert"),
                                                        );
                                                    }
                                                    LocalModelStatus::UpdateAvailable => {
                                                        if ui
                                                            .add_enabled(
                                                                !snapshot.is_downloading,
                                                                egui::Button::new(t("⬆ Update", "⬆ Aktualisieren")),
                                                            )
                                                            .clicked()
                                                        {
                                                            spawn_download_models(
                                                                vec![entry.clone()],
                                                                PathBuf::from("models"),
                                                                self.cloud_hub.clone(),
                                                            );
                                                        }
                                                    }
                                                    LocalModelStatus::Missing => {
                                                        if ui
                                                            .add_enabled(
                                                                !snapshot.is_downloading,
                                                                egui::Button::new(t("⬇ Download", "⬇ Laden")),
                                                            )
                                                            .clicked()
                                                        {
                                                            spawn_download_models(
                                                                vec![entry.clone()],
                                                                PathBuf::from("models"),
                                                                self.cloud_hub.clone(),
                                                            );
                                                        }
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(3.0);
                            }
                        });
                } else if snapshot.is_fetching_manifest {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(t(
                            "Connecting to models.argusguiding.com...",
                            "Verbinde mit models.argusguiding.com...",
                        ));
                    });
                } else {
                    ui.label(t(
                        "Argus has not contacted the CDN yet. Click 'Check now' above to see the available models.",
                        "Argus hat das CDN noch nicht kontaktiert. Klicke oben auf „Jetzt prüfen“, um die verfügbaren Modelle zu sehen.",
                    ));
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // --- Sektion 2: Opt-In Community-Trainingsdaten ---
                ui.heading(t(
                    "🔭 Community Training Data (Voluntary / Opt-In)",
                    "🔭 Community-Trainingsdaten (Freiwillig / Opt-In)",
                ));
                if ui
                    .checkbox(
                        &mut self.cfg.cloud.training_opt_in,
                        t(
                            "Collect anonymized 32×32 star patches during guiding",
                            "Anonymisierte 32×32-Stern-Ausschnitte während des Guidings sammeln",
                        ),
                    )
                    .changed()
                {
                    self.save_config();
                }
                ui.label(
                    egui::RichText::new(t(
                        "Privacy: Only small 32×32 px crops around guide stars plus FWHM/SNR/seeing metrics are collected. No sky coordinates (RA/Dec), no file paths, no serial numbers, and no upload without your explicit click.",
                        "Datenschutz: Es werden ausschließlich kleine 32×32 px Ausschnitte um einzelne Leitsterne sowie FWHM/SNR/Seeing-Werte gesammelt. Keine Himmelskoordinaten (RA/Dec), keine Dateipfade, keine Seriennummern und kein Versand ohne deinen Klick.",
                    ))
                    .small()
                    .color(egui::Color32::from_rgb(160, 175, 192)),
                );
                ui.add_space(6.0);
                let collected = self.training_collector.len();
                ui.horizontal(|ui| {
                    ui.label(if is_de() {
                        format!("Gesammelte Samples dieser Session: {collected}")
                    } else {
                        format!("Collected samples this session: {collected}")
                    });
                    let can_send = collected > 0 && !snapshot.is_uploading_training;
                    if ui
                        .add_enabled(
                            can_send,
                            egui::Button::new(t("📤 Send anonymized now", "📤 Jetzt anonymisiert senden")),
                        )
                        .clicked()
                    {
                        let batch = self.training_collector.snapshot_and_clear();
                        spawn_upload_training_samples(
                            self.cfg.cloud.training_upload_url.clone(),
                            batch,
                            self.cloud_hub.clone(),
                        );
                    }
                    if ui
                        .add_enabled(
                            collected > 0,
                            egui::Button::new(t("🗑 Discard", "🗑 Verwerfen")),
                        )
                        .clicked()
                    {
                        self.training_collector.clear();
                    }
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                // --- Sektion 3: Datensammel-Modus (alle Sterne, jedes Bild, volle Annotation) ---
                self.show_training_mode_section(ui, snapshot.is_uploading_training, snapshot.progress);
            });

        self.show_cloud_window = open;
    }
}
