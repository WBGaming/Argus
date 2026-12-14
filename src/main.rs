mod calibration;
mod cloud;
mod config;
mod control;
mod hardware;
mod orchestrator;
mod ui;
mod vision;

use eframe::egui;

fn main() -> anyhow::Result<()> {
    let cfg = config::AppConfig::load_or_default("config.toml")?;
    ui::i18n::set_language(cfg.language);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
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
    .map_err(|e| anyhow::anyhow!("eframe Fehler: {e}"))?;

    Ok(())
}