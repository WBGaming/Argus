mod calibration;
mod cloud;
mod config;
mod control;
mod hardware;
mod orchestrator;
mod ui;
mod vision;

use eframe::egui;

/// Unter Linux (`.deb` in `/usr/bin/argus` oder `.AppImage`) liegt das Binary in einem
/// schreibgeschützten Verzeichnis. Wenn wir nicht im lokalen Repo-Ordner laufen (`Cargo.toml`),
/// wechseln wir sauber ins XDG-Nutzerverzeichnis (`~/.local/share/argus`), damit `config.toml`,
/// `models/`, `mounts/` und `logs/` problemlos geschrieben werden können.
#[cfg(target_os = "linux")]
fn init_linux_data_dir() {
    if std::path::Path::new("Cargo.toml").exists() {
        return;
    }
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share"))
        });
    if let Some(dir) = base.map(|b| b.join("argus")) {
        let _ = std::fs::create_dir_all(dir.join("models"));
        let _ = std::fs::create_dir_all(dir.join("mounts"));
        let _ = std::fs::create_dir_all(dir.join("logs"));
        let _ = std::env::set_current_dir(&dir);
    }
}

fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    init_linux_data_dir();

    let cfg = config::AppConfig::load_or_default("config.toml")?;
    ui::i18n::set_language(cfg.language);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("argus")
            .with_inner_size(egui::vec2(1280.0, 800.0))
            .with_title(cfg.language.window_title())
            .with_icon(ui::eye_icon::initial_window_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "Argus",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(ui::ArgusApp::new(cfg)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))?;

    Ok(())
}