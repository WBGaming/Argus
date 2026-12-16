//! Bereich "Argus-Update" im Cloud-Fenster: nach neuer Version suchen, signiertes Update
//! installieren, Neustart. Netzwerk und Installation nur nach Klick.

use crate::ui::ArgusApp;
use crate::ui::i18n::{is_de, t};
use crate::updater::{
    CheckOutcome, InstallBlock, KeyRole, RELEASES_PAGE, restart_into_new_version, spawn_check,
    spawn_install,
};
use eframe::egui;

const OK_COL: egui::Color32 = egui::Color32::from_rgb(163, 190, 140);
const WARN_COL: egui::Color32 = egui::Color32::from_rgb(235, 203, 139);
const ERR_COL: egui::Color32 = egui::Color32::from_rgb(235, 110, 110);
const DIM_COL: egui::Color32 = egui::Color32::from_rgb(165, 180, 198);

impl ArgusApp {
    /// Übernimmt vom Recovery-Schlüssel angeordnete Schlüsselsperren in die Konfiguration.
    pub(in crate::ui) fn poll_app_update(&mut self) {
        let revoke = match self.app_update.lock() {
            Ok(mut st) if !st.revoke_request.is_empty() => std::mem::take(&mut st.revoke_request),
            _ => return,
        };
        let mut changed = false;
        for key in revoke {
            if !self.cfg.cloud.revoked_update_keys.contains(&key) {
                self.cfg.cloud.revoked_update_keys.push(key);
                changed = true;
            }
        }
        if changed {
            self.save_config();
            crate::ui::helpers::append_session_log(
                "WARN",
                "Update-Schlüssel per Recovery-Signatur gesperrt.",
            );
        }
    }

    /// Version für den Hinweis-Button in der Kopfzeile (neue Version gefunden oder installiert).
    pub(in crate::ui) fn app_update_badge(&self) -> Option<String> {
        let st = self.app_update.lock().ok()?;
        if let Some(ref v) = st.installed_version {
            return Some(v.clone());
        }
        match st.outcome {
            Some(CheckOutcome::Available(ref u)) => Some(u.version.clone()),
            _ => None,
        }
    }

    /// Guiding, Loop, Kalibrierung oder Dark-Scan aktiv? Dann weder installieren noch neu starten.
    fn guiding_busy(&self) -> bool {
        self.looping
            || self.orchestrator.active
            || self.wizard.is_running()
            || self.dark_cal.is_scanning()
    }

    pub(in crate::ui) fn show_app_update_section(&mut self, ui: &mut egui::Ui) {
        let snap = self.app_update.lock().map(|s| s.clone()).unwrap_or_default();
        let busy = self.guiding_busy();

        ui.horizontal(|ui| {
            ui.heading(t("⬆ Argus Update", "⬆ Argus-Update"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !snap.checking && !snap.installing,
                        egui::Button::new(t("🔄 Check for updates", "🔄 Nach Updates suchen")),
                    )
                    .on_hover_text(t(
                        "Asks GitHub once for the newest Argus release",
                        "Fragt GitHub einmal nach dem neuesten Argus-Release",
                    ))
                    .clicked()
                {
                    spawn_check(
                        self.app_update.clone(),
                        self.cfg.cloud.revoked_update_keys.clone(),
                    );
                }
            });
        });
        ui.label(format!(
            "{} v{}",
            t("Installed:", "Installiert:"),
            env!("CARGO_PKG_VERSION")
        ));
        if ui
            .checkbox(
                &mut self.cfg.cloud.auto_check_app_update,
                t(
                    "Check for a new Argus version at startup",
                    "Beim Start nach einer neuen Argus-Version suchen",
                ),
            )
            .on_hover_text(t(
                "Off by default. Even when on, Argus never installs anything without your click.",
                "Standardmäßig aus. Auch eingeschaltet installiert Argus nie etwas ohne deinen Klick.",
            ))
            .changed()
        {
            self.save_config();
        }

        if snap.checking {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t("Contacting GitHub...", "Verbinde mit GitHub..."));
            });
        }
        if let Some(ref err) = snap.error {
            ui.colored_label(ERR_COL, format!("{} {err}", t("Update error:", "Update-Fehler:")));
        }

        if let Some(ref v) = snap.installed_version {
            ui.colored_label(
                OK_COL,
                if is_de() {
                    format!("✓ Version {v} ist installiert und startet beim nächsten Programmstart.")
                } else {
                    format!("✓ Version {v} is installed and starts with the next launch.")
                },
            );
            let restart = ui
                .add_enabled(!busy, egui::Button::new(t("🔄 Restart now", "🔄 Jetzt neu starten")))
                .on_disabled_hover_text(t(
                    "Stop looping/guiding first",
                    "Zuerst Loop/Guiding beenden",
                ));
            if restart.clicked() {
                match restart_into_new_version() {
                    Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                    Err(e) => {
                        self.last_error = Some(format!("{}: {e:#}", t("Restart failed", "Neustart fehlgeschlagen")))
                    }
                }
            }
            return;
        }

        match snap.outcome {
            None => {
                if !snap.checking {
                    ui.label(
                        egui::RichText::new(t(
                            "Argus has not checked for updates yet.",
                            "Argus hat noch nicht nach Updates gesucht.",
                        ))
                        .color(DIM_COL),
                    );
                }
            }
            Some(CheckOutcome::UpToDate { ref latest }) => {
                ui.colored_label(
                    OK_COL,
                    if is_de() {
                        format!("✓ Aktuell (neuestes Release: v{latest})")
                    } else {
                        format!("✓ Up to date (latest release: v{latest})")
                    },
                );
            }
            Some(CheckOutcome::Available(ref u)) => {
                ui.colored_label(
                    WARN_COL,
                    if is_de() {
                        format!("Neue Version verfügbar: v{} ({})", u.version, u.tag)
                    } else {
                        format!("New version available: v{} ({})", u.version, u.tag)
                    },
                );
                ui.hyperlink_to(t("Release notes on GitHub", "Versionshinweise auf GitHub"), &u.page_url);
                if !u.notes.trim().is_empty() {
                    egui::CollapsingHeader::new(t("What's new", "Was ist neu"))
                        .id_salt("app_update_notes")
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                                ui.label(egui::RichText::new(&u.notes).small());
                            });
                        });
                }
                match u.install {
                    Ok(ref pkg) => {
                        let who = if pkg.role == KeyRole::Primary {
                            t("Argus release key", "Argus-Release-Schlüssel")
                        } else {
                            t("Argus recovery key", "Argus-Notfallschlüssel")
                        };
                        ui.colored_label(
                            OK_COL,
                            format!("✓ {} {who}", t("Signature verified:", "Signatur geprüft:")),
                        );
                        if snap.installing {
                            ui.add(
                                egui::ProgressBar::new(snap.progress)
                                    .show_percentage()
                                    .animate(true),
                            );
                        } else if ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(if is_de() {
                                    format!("⬇ v{} herunterladen und installieren", u.version)
                                } else {
                                    format!("⬇ Download and install v{}", u.version)
                                }),
                            )
                            .on_hover_text(t(
                                "Replaces only argus.exe. Settings, models, darks, logs and training data stay untouched.",
                                "Ersetzt nur argus.exe. Einstellungen, Modelle, Darks, Logs und Trainingsdaten bleiben unberührt.",
                            ))
                            .on_disabled_hover_text(t(
                                "Stop looping/guiding first",
                                "Zuerst Loop/Guiding beenden",
                            ))
                            .clicked()
                        {
                            spawn_install(self.app_update.clone(), pkg.clone());
                        }
                    }
                    Err(ref block) => {
                        let (col, msg) = install_block_text(block);
                        ui.colored_label(col, msg);
                        ui.hyperlink_to(t("Open download page", "Download-Seite öffnen"), RELEASES_PAGE);
                    }
                }
            }
        }
    }
}

fn install_block_text(block: &InstallBlock) -> (egui::Color32, String) {
    let de = is_de();
    let s = |en: &str, de_s: &str| if de { de_s.to_string() } else { en.to_string() };
    match block {
        InstallBlock::PlatformManual => {
            let msg = if cfg!(target_os = "macos") {
                s(
                    "Download the new .dmg from the release page.",
                    "Lade die neue .dmg von der Release-Seite.",
                )
            } else {
                s(
                    "Debian/Ubuntu/Raspberry Pi: sudo apt update && sudo apt upgrade argus. AppImage: download the new file from the release page.",
                    "Debian/Ubuntu/Raspberry Pi: sudo apt update && sudo apt upgrade argus. AppImage: neue Datei von der Release-Seite laden.",
                )
            };
            (DIM_COL, msg)
        }
        InstallBlock::NoTrustedKeys => (
            DIM_COL,
            s(
                "This build cannot install updates itself yet. Please download manually.",
                "Dieser Build kann Updates noch nicht selbst installieren. Bitte manuell laden.",
            ),
        ),
        InstallBlock::NotWritable => (
            WARN_COL,
            s(
                "The Argus folder is not writable (e.g. inside Program Files). Download manually or move Argus to a user folder.",
                "Der Argus-Ordner ist nicht beschreibbar (z. B. unter Programme). Manuell laden oder Argus in einen Benutzerordner verschieben.",
            ),
        ),
        InstallBlock::DevBuild => (
            DIM_COL,
            s(
                "Development build from source: update via git and cargo.",
                "Entwicklungs-Build aus dem Quellcode: Update über git und cargo.",
            ),
        ),
        InstallBlock::MissingSignature => (
            WARN_COL,
            s(
                "This release has no signed update package. Download manually.",
                "Dieses Release hat kein signiertes Update-Paket. Bitte manuell laden.",
            ),
        ),
        InstallBlock::BadSignature(e) => (
            ERR_COL,
            if de {
                format!("Signaturprüfung FEHLGESCHLAGEN, es wird nichts installiert: {e}. Bitte melden.")
            } else {
                format!("Signature check FAILED, nothing will be installed: {e}. Please report this.")
            },
        ),
    }
}
