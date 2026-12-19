#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Alle Module kommen aus der Bibliothek (src/lib.rs), damit sie nur einmal kompiliert werden
use argus::{config, ui, updater};

use eframe::egui;

/// Zählt den Rust-Heap für die Speicheranzeige im Performance-Tab.
#[global_allocator]
static ALLOC: argus::memstat::CountingAlloc = argus::memstat::CountingAlloc;

/// Prüft, ob ein Verzeichnis wirklich beschreibbar ist (schützt gegen `Program Files`,
/// `System32` oder schreibgeschützte Ordner mit `os error 5 / Zugriff verweigert`).
#[cfg(windows)]
fn is_dir_writable(dir: &std::path::Path) -> bool {
    let probe = dir.join(format!(".argus_write_probe_{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Stellt sicher, dass das Arbeitsverzeichnis für `config.toml`, `models/`, `mounts/`
/// und `logs/` immer beschreibbar ist:
/// - Im Dev-Repo (`Cargo.toml` vorhanden): bleibt im Repo-Ordner.
/// - Unter Windows: wechselt zuerst in den Ordner der `argus.exe` (falls portable & beschreibbar,
///   nicht in `Program Files` / `Windows` / temporären Archiv-Ordnern) — so schadet es nie,
///   wenn ein Link/Launcher `cwd = C:\Windows\System32` übergibt. Andernfalls sauber nach
///   `%LOCALAPPDATA%\Argus`.
/// - Unter Linux (`.deb` / `.AppImage`): sauber nach `~/.local/share/argus`.
fn init_data_dir() {
    if std::path::Path::new("Cargo.toml").exists() {
        return;
    }

    #[cfg(windows)]
    {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                let lower = exe_dir.to_string_lossy().to_ascii_lowercase();
                let is_protected_or_temp = lower.contains("\\program files")
                    || lower.contains("\\windows\\")
                    || lower.contains("\\temp\\rar$")
                    || lower.contains("\\temp\\7z")
                    || lower.contains("\\temp\\wzse");
                if !is_protected_or_temp && is_dir_writable(exe_dir) {
                    let _ = std::env::set_current_dir(exe_dir);
                    return;
                }
            }
        }
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(|h| std::path::PathBuf::from(h).join("AppData").join("Local"))
            });
        if let Some(dir) = base.map(|b| b.join("Argus")) {
            let _ = std::fs::create_dir_all(dir.join("models"));
            let _ = std::fs::create_dir_all(dir.join("mounts"));
            let _ = std::fs::create_dir_all(dir.join("logs"));
            let _ = std::env::set_current_dir(&dir);
        }
    }

    #[cfg(target_os = "linux")]
    {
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

    #[cfg(target_os = "macos")]
    {
        let base = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| {
                std::path::PathBuf::from(h)
                    .join("Library")
                    .join("Application Support")
            });
        if let Some(dir) = base.map(|b| b.join("Argus")) {
            let _ = std::fs::create_dir_all(dir.join("models"));
            let _ = std::fs::create_dir_all(dir.join("mounts"));
            let _ = std::fs::create_dir_all(dir.join("logs"));
            let _ = std::env::set_current_dir(&dir);
        }
    }
}

fn main() -> anyhow::Result<()> {
    argus::memstat::startup_mark(argus::memstat::StartupStep::ProcessStart);
    init_data_dir();
    // Rust-Abstürze mit Backtrace in logs/crash_*.txt festhalten (Release hat kein Konsolenfenster)
    argus::crash_guard::install_panic_hook();
    // Nach einem Update: auf das Ende der alten Instanz warten und Reste aufräumen
    updater::on_startup();
    // Startmarkierung: bleibt sie nach einem Absturz liegen, fragt Argus beim nächsten Start nach
    argus::crash_guard::on_startup();

    let first_run = !std::path::Path::new("config.toml").exists();
    let mut cfg = config::AppConfig::load_or_default("config.toml")?;
    if first_run {
        // Erstinstallation: Systemsprache übernehmen (in der Willkommens-Tour änderbar)
        cfg.language = ui::i18n::detect_system_language();
    }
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
            argus::memstat::startup_mark(argus::memstat::StartupStep::Window);
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            ui::icons::install(&cc.egui_ctx);
            ui::theme::install(&cc.egui_ctx);
            ui::theme::apply(cfg.theme);
            argus::memstat::startup_mark(argus::memstat::StartupStep::FontsTheme);
            let app = ui::ArgusApp::new(cfg);
            argus::memstat::startup_mark(argus::memstat::StartupStep::AppInit);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))?;

    Ok(())
}