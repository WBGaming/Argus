//! Bedien-Icons: Phosphor-Glyphen (MIT, siehe `LICENSE-Phosphor.txt`) auf den Codepunkten der
//! Emojis im Quelltext. Strings bleiben lesbar (`"⚠ Fehler"`), Logs behalten das Zeichen, und
//! egui zeichnet statt des bunten Emojis ein Linien-Icon in der Textfarbe.
//!
//! Neues Icon: Zeichen in `infra/build_icon_font.py` eintragen und das Skript ausführen.

mod map;

pub use map::MAPPED_CHARS;

use eframe::egui;

const FONT: &[u8] = include_bytes!("argus_icons.ttf");

/// Hängt die Icon-Schrift vor allen anderen Schriften ein. Sie enthält nur die zugeordneten
/// Zeichen, alles andere zeichnen weiterhin die normalen Schriften.
pub fn install(ctx: &egui::Context) {
    // Wie egui-phosphor: Ersatzschriften sitzen auf der Grundlinie des Textes, das hebt die
    // Icons etwas an; der Versatz setzt sie mittig neben den Text.
    let data = egui::FontData::from_static(FONT).tweak(egui::FontTweak {
        y_offset_factor: 0.1,
        ..Default::default()
    });
    let families = [egui::FontFamily::Proportional, egui::FontFamily::Monospace]
        .into_iter()
        .map(|family| egui::InsertFontFamily {
            family,
            priority: egui::FontPriority::Highest,
        })
        .collect();
    ctx.add_font(egui::FontInsert::new("argus_icons", data, families));
}

#[cfg(test)]
mod tests {
    use super::MAPPED_CHARS;
    use std::path::Path;

    /// Emoji und Symbole, die egui sonst aus seiner bunten Emoji-Schrift zeichnen würde.
    fn is_pictograph(c: char) -> bool {
        matches!(c as u32,
            0x1F000..=0x1FAFF | 0x2300..=0x23FF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0x25A0 | 0x25B6)
    }

    fn scan(dir: &Path, missing: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                // Die Arenen (src/bin) sind eigene Programme ohne die Icon-Schrift
                if path.file_name().is_some_and(|n| n == "bin") {
                    continue;
                }
                scan(&path, missing);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                for (i, line) in text.lines().enumerate() {
                    if line.trim_start().starts_with("//") {
                        continue;
                    }
                    for c in line.chars().filter(|&c| is_pictograph(c) && !MAPPED_CHARS.contains(c)) {
                        missing.push(format!("{}:{}: {c} (U+{:04X})", path.display(), i + 1, c as u32));
                    }
                }
            }
        }
    }

    #[test]
    fn every_ui_emoji_has_an_icon() {
        let mut missing = Vec::new();
        scan(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut missing);
        assert!(
            missing.is_empty(),
            "Zeichen ohne Icon (in infra/build_icon_font.py eintragen):\n{}",
            missing.join("\n")
        );
    }
}
