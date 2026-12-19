//! Nachfrage nach einem Absturz: Bericht ansehen und freiwillig senden.

use crate::crash_guard::{self, PreviousSession, Report};
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::{l10n, t};
use eframe::egui;
use std::sync::mpsc::{Receiver, TryRecvError};

enum SendState {
    Idle,
    Sending(Receiver<Result<String, String>>),
    Done(String),
    Failed(String),
}

pub(in crate::ui) struct CrashDialog {
    prev: PreviousSession,
    report: Report,
    preview: String,
    state: SendState,
}

impl CrashDialog {
    pub(in crate::ui) fn new(prev: PreviousSession) -> Self {
        let report = Report::collect(&prev);
        let preview = report.preview();
        Self { prev, report, preview, state: SendState::Idle }
    }
}

impl ArgusApp {
    pub(in crate::ui) fn show_crash_dialog(&mut self, ctx: &egui::Context) {
        let Some(dlg) = self.crash_dialog.as_mut() else { return };
        if let SendState::Sending(rx) = &dlg.state {
            match rx.try_recv() {
                Ok(Ok(id)) => {
                    append_session_log("INFO", &format!("Crash report sent, id {id}"));
                    dlg.state = SendState::Done(id);
                }
                Ok(Err(e)) => {
                    append_session_log("WARN", &format!("Crash report upload failed: {e}"));
                    dlg.state = SendState::Failed(e);
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(200)),
                Err(TryRecvError::Disconnected) => dlg.state = SendState::Failed("upload thread ended".into()),
            }
        }
        let mut close = false;
        egui::Window::new(t("Argus did not close properly last time", "Argus wurde beim letzten Mal nicht richtig beendet"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_max_width(560.0);
                if dlg.prev.panic_file.is_some() {
                    ui.label(t(
                        "Argus ran into an internal error and wrote an error report.",
                        "Argus ist auf einen internen Fehler gestoßen und hat einen Fehlerbericht geschrieben.",
                    ));
                } else {
                    ui.label(t(
                        "The last session ended without a normal exit: a crash, a frozen driver, a power cut \
                         or the process was ended in the task manager.",
                        "Die letzte Sitzung endete ohne normales Beenden: ein Absturz, ein hängender Treiber, \
                         ein Stromausfall oder der Prozess wurde im Task-Manager beendet.",
                    ));
                }
                ui.add_space(6.0);
                ui.label(t(
                    "You can send a short report to help fix the cause. It contains the Argus version, the \
                     operating system, the error report (if any) and the end of the session log. Your user \
                     name, computer name, home folder and IP addresses are removed. Nothing is sent unless \
                     you click Send.",
                    "Du kannst einen kurzen Bericht senden, damit sich die Ursache beheben lässt. Er enthält \
                     die Argus-Version, das Betriebssystem, den Fehlerbericht (falls vorhanden) und das Ende \
                     des Session-Logs. Benutzername, Rechnername, Benutzerordner und IP-Adressen werden \
                     entfernt. Gesendet wird nur, wenn du auf Senden klickst.",
                ));
                ui.add_space(6.0);
                egui::CollapsingHeader::new(t("Show exactly what is sent", "Genau anzeigen, was gesendet wird"))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut dlg.preview.as_str())
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    });
                ui.add_space(8.0);
                match &dlg.state {
                    SendState::Idle => {
                        ui.horizontal(|ui| {
                            if ui.button(t("Send report", "Bericht senden")).clicked() {
                                match dlg.report.to_zip() {
                                    Ok(zip) => {
                                        let (tx, rx) = std::sync::mpsc::channel();
                                        std::thread::spawn(move || {
                                            let r = crash_guard::upload(crash_guard::DEFAULT_REPORT_URL, zip)
                                                .map_err(|e| format!("{e:#}"));
                                            let _ = tx.send(r);
                                        });
                                        dlg.state = SendState::Sending(rx);
                                    }
                                    Err(e) => dlg.state = SendState::Failed(format!("{e:#}")),
                                }
                                crash_guard::mark_panics_seen();
                            }
                            if ui.button(t("Not now", "Nicht jetzt")).clicked() {
                                crash_guard::mark_panics_seen();
                                close = true;
                            }
                        });
                        ui.small(t(
                            "The full logs stay in the logs folder next to your Argus data.",
                            "Die vollständigen Logs bleiben im Ordner logs bei deinen Argus-Daten.",
                        ));
                    }
                    SendState::Sending(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(t("Sending...", "Wird gesendet..."));
                        });
                    }
                    SendState::Done(id) => {
                        ui.label(l10n!(
                            "Thank you. Report sent (ID {id}).",
                            "Danke. Bericht gesendet (ID {id}).",
                            id = id,
                        ));
                        if ui.button(t("Close", "Schließen")).clicked() {
                            close = true;
                        }
                    }
                    SendState::Failed(e) => {
                        ui.colored_label(
                            egui::Color32::from_rgb(230, 120, 90),
                            l10n!("Sending failed: {err}", "Senden fehlgeschlagen: {err}", err = e),
                        );
                        if ui.button(t("Close", "Schließen")).clicked() {
                            close = true;
                        }
                    }
                }
            });
        if close {
            self.crash_dialog = None;
        }
    }
}
