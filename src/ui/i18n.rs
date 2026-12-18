//! Leichtgewichtige, lock-freie Mehrsprachigkeit (EN / DE) für den gesamten Argus-Client.
//!
//! Standardsprache ist Englisch (`UiLanguage::En`). Über das Sprach-Dropdown in der Kopfzeile
//! lässt sich jederzeit live auf Deutsch (`UiLanguage::De`) und zurück umschalten.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UiLanguage {
    #[default]
    En,
    De,
}

impl UiLanguage {
    pub fn display_name(self) -> &'static str {
        match self {
            UiLanguage::En => "English",
            UiLanguage::De => "Deutsch",
        }
    }

    pub fn window_title(self) -> &'static str {
        match self {
            UiLanguage::En => "Argus — AI Multi-Star Autoguider",
            UiLanguage::De => "Argus — KI-Mehrstern-Autoguider",
        }
    }
}

static CURRENT_LANG: AtomicU8 = AtomicU8::new(0); // 0 = En, 1 = De

pub fn set_language(lang: UiLanguage) {
    let v = match lang {
        UiLanguage::En => 0,
        UiLanguage::De => 1,
    };
    CURRENT_LANG.store(v, Ordering::Relaxed);
}

#[inline]
pub fn is_de() -> bool {
    CURRENT_LANG.load(Ordering::Relaxed) == 1
}

/// Wählt ohne Allokation den passenden Text für die aktive UI-Sprache (EN zuerst, DE zweiter Parameter).
#[inline]
pub fn t<'a>(en: &'a str, de: &'a str) -> &'a str {
    if is_de() { de } else { en }
}

/// Formatierter Text in der aktiven UI-Sprache: `l10n!("EN {x}", "DE {x}", args...)`.
/// Beide Texte bekommen dieselben Argumente, daher müssen die Platzhalter übereinstimmen.
macro_rules! l10n {
    ($en:literal, $de:literal $(, $arg:expr)* $(,)?) => {
        if $crate::ui::i18n::is_de() {
            format!($de $(, $arg)*)
        } else {
            format!($en $(, $arg)*)
        }
    };
}
pub(crate) use l10n;

/// Ordnet einen Locale-Bezeichner (`de_DE.UTF-8`, `de-AT`, `en_US`, ...) einer UI-Sprache zu.
#[cfg(any(not(windows), test))]
fn language_from_locale(locale: &str) -> Option<UiLanguage> {
    let l = locale.trim().to_ascii_lowercase();
    if l.is_empty() || l == "c" || l == "posix" {
        return None;
    }
    if l.starts_with("de") {
        Some(UiLanguage::De)
    } else {
        Some(UiLanguage::En)
    }
}

/// Erkennt die Sprache des Betriebssystems (nur lokal, keine Netzwerkanfrage).
/// Deutsch bei deutscher Systemsprache, sonst Englisch.
pub fn detect_system_language() -> UiLanguage {
    #[cfg(windows)]
    {
        // LANGID: untere 10 Bit = Primärsprache, 0x07 = Deutsch (de-DE, de-AT, de-CH, ...)
        let lang_id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        if lang_id & 0x3ff == 0x07 {
            return UiLanguage::De;
        }
        UiLanguage::En
    }
    #[cfg(not(windows))]
    {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
            if let Ok(v) = std::env::var(var) {
                if let Some(lang) = language_from_locale(&v) {
                    return lang;
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            // GUI-Apps erben unter macOS meist kein LANG: Systemeinstellung direkt lesen
            if let Ok(out) = std::process::Command::new("defaults")
                .args(["read", "-g", "AppleLocale"])
                .output()
            {
                if let Some(lang) = language_from_locale(&String::from_utf8_lossy(&out.stdout)) {
                    return lang;
                }
            }
        }
        UiLanguage::En
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_switch_updates_t_immediately() {
        set_language(UiLanguage::En);
        assert_eq!(t("Start Guiding", "Guiding starten"), "Start Guiding");
        set_language(UiLanguage::De);
        assert_eq!(t("Start Guiding", "Guiding starten"), "Guiding starten");
        set_language(UiLanguage::En);
    }

    #[test]
    fn locale_strings_map_to_ui_language() {
        assert_eq!(language_from_locale("de_DE.UTF-8"), Some(UiLanguage::De));
        assert_eq!(language_from_locale("de-AT"), Some(UiLanguage::De));
        assert_eq!(language_from_locale("en_US.UTF-8"), Some(UiLanguage::En));
        assert_eq!(language_from_locale("fr_FR"), Some(UiLanguage::En));
        assert_eq!(language_from_locale("C"), None);
        assert_eq!(language_from_locale(""), None);
    }
}
