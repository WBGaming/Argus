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
    pub fn code(self) -> &'static str {
        match self {
            UiLanguage::En => "EN",
            UiLanguage::De => "DE",
        }
    }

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
pub fn current_language() -> UiLanguage {
    if CURRENT_LANG.load(Ordering::Relaxed) == 1 {
        UiLanguage::De
    } else {
        UiLanguage::En
    }
}

#[inline]
pub fn is_de() -> bool {
    CURRENT_LANG.load(Ordering::Relaxed) == 1
}

/// Wählt ohne Allokation den passenden Text für die aktive UI-Sprache (EN zuerst, DE zweiter Parameter).
#[inline]
pub fn t<'a>(en: &'a str, de: &'a str) -> &'a str {
    if is_de() {
        de
    } else {
        en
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
}
