//! Leichtgewichtige Mehrsprachigkeit für den gesamten Argus-Client.
//!
//! Englisch und Deutsch stehen direkt im Code: `t("English", "Deutsch")` und
//! `l10n!("English {n}", "Deutsch {n}", n = wert)`. Der englische Text ist zugleich der
//! Schlüssel für jede weitere Sprache. Weitere Sprachen kommen aus Sprachdateien (TOML), die
//! dem englischen Text die Übersetzung zuordnen:
//!
//! ```toml
//! [language]
//! code = "fr"
//! name = "Français"
//!
//! [strings]
//! "Low memory mode" = "Mode mémoire réduite"
//! "guiding state|Stop" = "Arrêté"        # mit Kontext, siehe `tc()`
//! ```
//!
//! Mitgelieferte Sprachdateien liegen in `src/ui/lang/` und werden eingebaut, zusätzliche
//! können im Datenordner unter `lang/` abgelegt werden (zum Testen einer Übersetzung ohne
//! Neubau). Fehlt eine Übersetzung, erscheint der englische Text. Eine Vorlage mit allen
//! Texten erzeugt `cargo test --lib write_translation_template -- --ignored`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

/// Eingebaute Sprachdateien (Inhalt von `src/ui/lang/*.toml`).
const BUILTIN_CATALOGS: &[&str] = &[];

/// Eine UI-Sprache: Index in die Sprachliste (0 = Englisch, 1 = Deutsch, ab 2 aus Sprachdateien).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UiLanguage(u8);

impl UiLanguage {
    pub const EN: UiLanguage = UiLanguage(0);
    pub const DE: UiLanguage = UiLanguage(1);

    /// Alle verfügbaren Sprachen: Englisch, Deutsch, dann die Sprachdateien nach Namen.
    pub fn all() -> impl Iterator<Item = UiLanguage> {
        (0..registry().len()).map(|i| UiLanguage(i as u8))
    }

    /// Sprache zu einem Kürzel wie `de` oder `pt-BR` (Groß-/Kleinschreibung egal).
    pub fn from_code(code: &str) -> Option<UiLanguage> {
        let code = code.trim();
        registry()
            .iter()
            .position(|c| c.code.eq_ignore_ascii_case(code))
            .map(|i| UiLanguage(i as u8))
    }

    pub fn code(self) -> &'static str {
        &catalog(self).code
    }

    /// Name der Sprache in der Sprache selbst ("Deutsch", "Français").
    pub fn display_name(self) -> &'static str {
        &catalog(self).name
    }

    pub fn window_title(self) -> String {
        translate_in(self, "Argus — AI Multi-Star Autoguider", "Argus — KI-Mehrstern-Autoguider").to_string()
    }
}

impl Serialize for UiLanguage {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.code())
    }
}

impl<'de> Deserialize<'de> for UiLanguage {
    /// Unbekannte Kürzel (z. B. eine entfernte Sprachdatei) fallen auf Englisch zurück.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let code = String::deserialize(d)?;
        Ok(UiLanguage::from_code(&code).unwrap_or(UiLanguage::EN))
    }
}

/// Eine Sprache mit ihren Übersetzungen (englischer Text, ggf. mit `kontext|` davor -> Übersetzung).
struct Catalog {
    code: String,
    name: String,
    thousands_separator: char,
    decimal_separator: char,
    strings: HashMap<String, String>,
}

#[derive(Deserialize)]
struct CatalogFile {
    language: CatalogMeta,
    #[serde(default)]
    strings: HashMap<String, String>,
}

#[derive(Deserialize)]
struct CatalogMeta {
    code: String,
    name: String,
    #[serde(default)]
    thousands_separator: Option<String>,
    #[serde(default)]
    decimal_separator: Option<String>,
}

impl Catalog {
    fn inline(code: &str, name: &str, thousands_separator: char, decimal_separator: char) -> Self {
        Self {
            code: code.into(),
            name: name.into(),
            thousands_separator,
            decimal_separator,
            strings: HashMap::new(),
        }
    }

    fn parse(src: &str) -> Result<Self, String> {
        let file: CatalogFile = toml::from_str(src).map_err(|e| e.to_string())?;
        if file.language.code.trim().is_empty() || file.language.name.trim().is_empty() {
            return Err("[language] code and name must not be empty".into());
        }
        Ok(Self {
            code: file.language.code.trim().to_string(),
            name: file.language.name.trim().to_string(),
            thousands_separator: file
                .language
                .thousands_separator
                .and_then(|s| s.chars().next())
                .unwrap_or(','),
            decimal_separator: file
                .language
                .decimal_separator
                .and_then(|s| s.chars().next())
                .unwrap_or('.'),
            // Leere Einträge (aus der Vorlage) zählen als "noch nicht übersetzt"
            strings: file.strings.into_iter().filter(|(_, v)| !v.is_empty()).collect(),
        })
    }
}

fn add_catalog(list: &mut Vec<Catalog>, c: Catalog) {
    // Englisch und Deutsch stehen im Code und werden nicht überschrieben
    if c.code.eq_ignore_ascii_case("en") || c.code.eq_ignore_ascii_case("de") || list.len() >= 255 {
        return;
    }
    match list.iter_mut().find(|x| x.code.eq_ignore_ascii_case(&c.code)) {
        Some(existing) => *existing = c,
        None => list.push(c),
    }
}

fn load_registry() -> Vec<Catalog> {
    let mut list = vec![
        Catalog::inline("en", "English", ',', '.'),
        Catalog::inline("de", "Deutsch", '.', ','),
    ];
    let mut extra = Vec::new();
    #[cfg(test)]
    extra.push(Catalog::parse(tests::TEST_CATALOG).expect("Testsprache"));
    for src in BUILTIN_CATALOGS {
        if let Ok(c) = Catalog::parse(src) {
            extra.push(c);
        }
    }
    // Sprachdateien im Datenordner ergänzen oder ersetzen eingebaute gleicher Sprache
    if let Ok(dir) = std::fs::read_dir("lang") {
        let mut paths: Vec<_> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml")))
            .collect();
        paths.sort();
        for p in paths {
            match std::fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|s| Catalog::parse(&s)) {
                Ok(c) => extra.push(c),
                Err(e) => eprintln!("Sprachdatei {} ignoriert: {e}", p.display()),
            }
        }
    }
    for c in extra {
        add_catalog(&mut list, c);
    }
    list[2..].sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    list
}

fn registry() -> &'static [Catalog] {
    static REGISTRY: OnceLock<Vec<Catalog>> = OnceLock::new();
    REGISTRY.get_or_init(load_registry)
}

fn catalog(lang: UiLanguage) -> &'static Catalog {
    let r = registry();
    r.get(lang.0 as usize).unwrap_or(&r[0])
}

static CURRENT_LANG: AtomicU8 = AtomicU8::new(0);

#[doc(hidden)]
pub const SLOT_EN: u8 = 0;
#[doc(hidden)]
pub const SLOT_DE: u8 = 1;

pub fn set_language(lang: UiLanguage) {
    let i = if (lang.0 as usize) < registry().len() { lang.0 } else { 0 };
    CURRENT_LANG.store(i, Ordering::Relaxed);
}

pub fn current_language() -> UiLanguage {
    UiLanguage(CURRENT_LANG.load(Ordering::Relaxed))
}

#[doc(hidden)]
#[inline]
pub fn active_slot() -> u8 {
    CURRENT_LANG.load(Ordering::Relaxed)
}

/// Nur für Fälle, die wirklich an Deutsch hängen. Für Texte immer `t()` oder `l10n!` nehmen,
/// sonst sehen andere Sprachen dort Englisch.
#[inline]
pub fn is_de() -> bool {
    active_slot() == SLOT_DE
}

/// Tausendertrennzeichen der aktiven Sprache ("12,345" in Englisch, "12.345" in Deutsch).
pub fn thousands_separator() -> char {
    catalog(current_language()).thousands_separator
}

/// Dezimaltrennzeichen der aktiven Sprache ("12.3" in Englisch, "12,3" in Deutsch).
pub fn decimal_separator() -> char {
    catalog(current_language()).decimal_separator
}

fn lookup(slot: u8, key: &str) -> Option<&'static str> {
    registry().get(slot as usize)?.strings.get(key).map(String::as_str)
}

fn translate_in<'a>(lang: UiLanguage, en: &'a str, de: &'a str) -> &'a str {
    match lang.0 {
        SLOT_EN => en,
        SLOT_DE => de,
        slot => lookup(slot, en).unwrap_or(en),
    }
}

/// Text in der aktiven UI-Sprache (EN zuerst, DE zweiter Parameter). Weitere Sprachen
/// schlagen den englischen Text in ihrer Sprachdatei nach.
#[inline]
pub fn t<'a>(en: &'a str, de: &'a str) -> &'a str {
    translate_in(current_language(), en, de)
}

/// Wie `t()`, aber mit Kontext für den seltenen Fall, dass derselbe englische Text an zwei
/// Stellen verschieden übersetzt werden muss (z. B. "Stop" als Knopf und als Zustand).
/// Schlüssel in der Sprachdatei: `"kontext|English"`; fehlt er, gilt der Eintrag ohne Kontext.
pub fn tc<'a>(context: &str, en: &'a str, de: &'a str) -> &'a str {
    tc_in(current_language(), context, en, de)
}

fn tc_in<'a>(lang: UiLanguage, context: &str, en: &'a str, de: &'a str) -> &'a str {
    match lang.0 {
        SLOT_EN => en,
        SLOT_DE => de,
        slot => lookup(slot, &format!("{context}|{en}"))
            .or_else(|| lookup(slot, en))
            .unwrap_or(en),
    }
}

#[doc(hidden)]
pub fn lookup_template(en: &str) -> Option<&'static str> {
    match active_slot() {
        SLOT_EN | SLOT_DE => None,
        slot => lookup(slot, en),
    }
}

/// Setzt die Werte zur Laufzeit in eine übersetzte Vorlage ein. Klappt das nicht (unbekannter
/// Platzhalter), wird die englische Vorlage benutzt.
#[doc(hidden)]
pub fn format_runtime(template: &str, en: &str, positional: &[&dyn Display], named: &[(&str, &dyn Display)]) -> String {
    render(template, positional, named)
        .or_else(|| render(en, positional, named))
        .unwrap_or_else(|| en.to_string())
}

/// Einfacher Formatierer für `{}`, `{0}`, `{name}` mit `[[fill]align][+][0][width][.precision]`.
fn render(template: &str, positional: &[&dyn Display], named: &[(&str, &dyn Display)]) -> Option<String> {
    let mut out = String::with_capacity(template.len() + 16);
    let mut chars = template.chars().peekable();
    let mut next_pos = 0usize;
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '}' => return None,
            '{' => {
                let mut inner = String::new();
                loop {
                    match chars.next()? {
                        '}' => break,
                        ch => inner.push(ch),
                    }
                }
                let (arg, spec) = inner.split_once(':').unwrap_or((inner.as_str(), ""));
                let arg = arg.trim();
                let value: &dyn Display = if arg.is_empty() {
                    let v = *positional.get(next_pos)?;
                    next_pos += 1;
                    v
                } else if let Ok(i) = arg.parse::<usize>() {
                    *positional.get(i)?
                } else {
                    named.iter().find(|(n, _)| *n == arg)?.1
                };
                out.push_str(&apply_spec(value, spec)?);
            }
            _ => out.push(c),
        }
    }
    Some(out)
}

/// Größte Breite bzw. Genauigkeit in einem Platzhalter einer Sprachdatei.
const MAX_SPEC_DIGITS_VALUE: usize = 64;

fn apply_spec(v: &dyn Display, spec: &str) -> Option<String> {
    let mut s: Vec<char> = spec.chars().collect();
    // Typ am Ende: nur Display bzw. Debug (wird wie Display behandelt)
    if s.last() == Some(&'?') {
        s.pop();
    }
    let mut i = 0;
    let (mut fill, mut align) = (' ', None);
    if s.len() >= 2 && matches!(s[1], '<' | '>' | '^') {
        fill = s[0];
        align = Some(s[1]);
        i = 2;
    } else if !s.is_empty() && matches!(s[0], '<' | '>' | '^') {
        align = Some(s[0]);
        i = 1;
    }
    let plus = s.get(i) == Some(&'+');
    if plus {
        i += 1;
    }
    let zero = s.get(i) == Some(&'0');
    if zero {
        i += 1;
    }
    let mut width = 0usize;
    while let Some(d) = s.get(i).and_then(|c| c.to_digit(10)) {
        width = width * 10 + d as usize;
        i += 1;
        // Sprachdateien kommen von außen: absurde Breiten nicht ausführen
        if width > MAX_SPEC_DIGITS_VALUE {
            return None;
        }
    }
    let mut precision = None;
    if s.get(i) == Some(&'.') {
        i += 1;
        let mut p = 0usize;
        let start = i;
        while let Some(d) = s.get(i).and_then(|c| c.to_digit(10)) {
            p = p * 10 + d as usize;
            i += 1;
            if p > MAX_SPEC_DIGITS_VALUE {
                return None;
            }
        }
        if i == start {
            return None;
        }
        precision = Some(p);
    }
    if i != s.len() {
        return None;
    }
    let base = match (plus, precision) {
        (false, None) => format!("{v}"),
        (true, None) => format!("{v:+}"),
        (false, Some(p)) => format!("{v:.p$}"),
        (true, Some(p)) => format!("{v:+.p$}"),
    };
    let len = base.chars().count();
    if len >= width {
        return Some(base);
    }
    let pad = width - len;
    if zero && align.is_none() {
        let (sign, digits) = match base.chars().next() {
            Some(c @ ('+' | '-')) => (c.to_string(), &base[1..]),
            _ => (String::new(), base.as_str()),
        };
        return Some(format!("{sign}{}{digits}", "0".repeat(pad)));
    }
    let numeric = base.trim().parse::<f64>().is_ok();
    let fill_str = |n: usize| fill.to_string().repeat(n);
    Some(match align.unwrap_or(if numeric { '>' } else { '<' }) {
        '>' => format!("{}{base}", fill_str(pad)),
        '^' => format!("{}{base}{}", fill_str(pad / 2), fill_str(pad - pad / 2)),
        _ => format!("{base}{}", fill_str(pad)),
    })
}

/// Formatierter Text in der aktiven UI-Sprache:
/// `l10n!("Saved {n} stars in {}", "{n} Sterne gespeichert in {}", path.display(), n = count)`.
///
/// Englisch und Deutsch werden wie `format!` behandelt (auch direkt eingesetzte Variablen wie
/// `{count}`). Für weitere Sprachen setzt Argus die Werte zur Laufzeit ein: Variablen, die im
/// Text stehen, müssen dafür als `name = wert` übergeben werden; positionale Werte (`{}`) gehen
/// immer. Alle Werte müssen `Display` können.
macro_rules! l10n {
    ($en:literal, $de:literal $(,)?) => {
        $crate::ui::i18n::__l10n_impl!(@go $en, $de, [], [])
    };
    ($en:literal, $de:literal, $($rest:tt)+) => {
        $crate::ui::i18n::__l10n_impl!(
            @munch $en, $de, [], [],
            [__a0 __a1 __a2 __a3 __a4 __a5 __a6 __a7 __a8 __a9 __a10 __a11 __a12 __a13 __a14 __a15],
            $($rest)+
        )
    };
}
pub(crate) use l10n;

/// Sammelt die Werte: positionale bekommen der Reihe nach interne Namen aus dem Vorrat
/// (`__a0`, `__a1`, ...), damit sie ausgewertet sind, bevor benannte Werte gebunden werden.
/// Sonst würde `l10n!("{} {rc}", .., name(rc), rc = rc)` in `name(rc)` schon die Referenz sehen.
#[doc(hidden)]
macro_rules! __l10n_impl {
    (@munch $en:literal, $de:literal, [$($pi:ident = $pe:expr,)*], [$($n:ident = $v:expr,)*], [$($pool:ident)*],
        $name:ident = $val:expr $(, $($rest:tt)*)?) => {
        $crate::ui::i18n::__l10n_impl!(@munch $en, $de, [$($pi = $pe,)*], [$($n = $v,)* $name = $val,], [$($pool)*], $($($rest)*)?)
    };
    (@munch $en:literal, $de:literal, [$($pi:ident = $pe:expr,)*], [$($n:ident = $v:expr,)*], [$next:ident $($pool:ident)*],
        $val:expr $(, $($rest:tt)*)?) => {
        $crate::ui::i18n::__l10n_impl!(@munch $en, $de, [$($pi = $pe,)* $next = $val,], [$($n = $v,)*], [$($pool)*], $($($rest)*)?)
    };
    (@munch $en:literal, $de:literal, [$($pi:ident = $pe:expr,)*], [$($n:ident = $v:expr,)*], [$($pool:ident)*] $(,)?) => {
        $crate::ui::i18n::__l10n_impl!(@go $en, $de, [$($pi = $pe,)*], [$($n = $v,)*])
    };
    (@go $en:literal, $de:literal, [$($pi:ident = $pe:expr,)*], [$($n:ident = $v:expr,)*]) => {
        match ($(&$pe,)*) {
            ($($pi,)*) => {
                $( let $n = &$v; )*
                match $crate::ui::i18n::active_slot() {
                    $crate::ui::i18n::SLOT_EN => format!($en $(, $pi)*),
                    $crate::ui::i18n::SLOT_DE => format!($de $(, $pi)*),
                    _ => match $crate::ui::i18n::lookup_template($en) {
                        Some(tpl) => $crate::ui::i18n::format_runtime(
                            tpl,
                            $en,
                            &[$($pi as &dyn ::std::fmt::Display),*],
                            &[$((stringify!($n), $n as &dyn ::std::fmt::Display)),*],
                        ),
                        None => format!($en $(, $pi)*),
                    },
                }
            }
        }
    };
}pub(crate) use __l10n_impl;

/// ISO-Sprachkürzel (zwei Buchstaben) einer Locale wie `de_DE.UTF-8` oder `pt-BR`.
#[cfg(any(not(windows), test))]
fn code_from_locale(locale: &str) -> Option<String> {
    let l = locale.trim().to_ascii_lowercase();
    if l.is_empty() || l == "c" || l == "posix" {
        return None;
    }
    let code: String = l.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    (code.len() >= 2).then_some(code)
}

/// Erkennt die Sprache des Betriebssystems (nur lokal, keine Netzwerkanfrage). Gibt es dafür
/// keine Sprache in Argus, wird Englisch gewählt.
pub fn detect_system_language() -> UiLanguage {
    #[cfg(windows)]
    {
        // LANGID: untere 10 Bit = Primärsprache
        let lang_id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        let code = match lang_id & 0x3ff {
            0x07 => "de",
            0x0c => "fr",
            0x0a => "es",
            0x10 => "it",
            0x13 => "nl",
            0x15 => "pl",
            0x16 => "pt",
            0x19 => "ru",
            0x22 => "uk",
            0x05 => "cs",
            0x1d => "sv",
            0x06 => "da",
            0x14 => "nb",
            0x0b => "fi",
            0x0e => "hu",
            0x1f => "tr",
            0x04 => "zh",
            0x11 => "ja",
            0x12 => "ko",
            _ => "en",
        };
        UiLanguage::from_code(code).unwrap_or(UiLanguage::EN)
    }
    #[cfg(not(windows))]
    {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
            if let Ok(v) = std::env::var(var) {
                if let Some(code) = code_from_locale(&v) {
                    return UiLanguage::from_code(&code).unwrap_or(UiLanguage::EN);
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
                if let Some(code) = code_from_locale(&String::from_utf8_lossy(&out.stdout)) {
                    return UiLanguage::from_code(&code).unwrap_or(UiLanguage::EN);
                }
            }
        }
        UiLanguage::EN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Testsprache, die nur in Tests geladen wird (Kürzel "xx").
    pub(super) const TEST_CATALOG: &str = r#"
        [language]
        code = "xx"
        name = "Testsprache"

        [strings]
        "Stop" = "Halt"
        "guiding state|Stop" = "Angehalten"
        "Saved {n} stars in {}" = "In {} wurden {n} Sterne gesichert"
        "Broken {nope}" = "Kaputt {nope} {unknown}"
    "#;

    #[test]
    fn translation_files_translate_with_context_and_fallback() {
        let xx = UiLanguage::from_code("xx").expect("Testsprache geladen");
        assert_eq!(xx.display_name(), "Testsprache");
        assert_eq!(translate_in(xx, "Stop", "Stopp"), "Halt");
        assert_eq!(translate_in(xx, "Not translated", "Nicht übersetzt"), "Not translated");
        assert_eq!(tc_in(xx, "guiding state", "Stop", "Gestoppt"), "Angehalten");
        assert_eq!(tc_in(xx, "other context", "Stop", "Stopp"), "Halt");
        let tpl = lookup(xx.0, "Saved {n} stars in {}").unwrap();
        let n = 5;
        assert_eq!(
            format_runtime(tpl, "Saved {n} stars in {}", &[&"C:/x"], &[("n", &n)]),
            "In C:/x wurden 5 Sterne gesichert"
        );
        // Unbekannter Platzhalter in der Übersetzung: englische Vorlage statt kaputtem Text
        let tpl = lookup(xx.0, "Broken {nope}").unwrap();
        assert_eq!(format_runtime(tpl, "Broken {nope}", &[], &[("nope", &1)]), "Broken 1");
    }

    #[test]
    fn language_switch_updates_t_immediately() {
        set_language(UiLanguage::EN);
        assert_eq!(t("Start Guiding", "Guiding starten"), "Start Guiding");
        set_language(UiLanguage::DE);
        assert_eq!(t("Start Guiding", "Guiding starten"), "Guiding starten");
        set_language(UiLanguage::EN);
    }

    #[test]
    fn locale_strings_map_to_codes() {
        assert_eq!(code_from_locale("de_DE.UTF-8").as_deref(), Some("de"));
        assert_eq!(code_from_locale("de-AT").as_deref(), Some("de"));
        assert_eq!(code_from_locale("pt_BR").as_deref(), Some("pt"));
        assert_eq!(code_from_locale("C"), None);
        assert_eq!(code_from_locale(""), None);
    }

    #[test]
    fn language_codes_round_trip_through_config() {
        #[derive(Serialize, Deserialize)]
        struct Cfg {
            language: UiLanguage,
        }
        let s = toml::to_string(&Cfg { language: UiLanguage::DE }).unwrap();
        assert!(s.contains("\"de\""));
        let back: Cfg = toml::from_str(&s).unwrap();
        assert_eq!(back.language, UiLanguage::DE);
        let unknown: Cfg = toml::from_str("language = \"xx-removed\"").unwrap();
        assert_eq!(unknown.language, UiLanguage::EN);
    }

    #[test]
    fn runtime_formatter_handles_positional_named_and_specs() {
        let x = 3.14159_f32;
        let n = 7;
        let out = render("{} | {n} | {x:.2} | {x:+.1} | {n:>4} | {n:04} | {{lit}}", &[&"a"], &[("n", &n), ("x", &x)]);
        assert_eq!(out.as_deref(), Some("a | 7 | 3.14 | +3.1 |    7 | 0007 | {lit}"));
        assert_eq!(render("{missing}", &[], &[]), None);
        assert_eq!(render("{}", &[], &[]), None);
        assert_eq!(render("{x:e}", &[], &[("x", &x)]), None);
        // Absurde Breite oder Genauigkeit aus einer Sprachdatei: abgelehnt statt ausgeführt
        assert_eq!(render("{n:99999999999999999999999}", &[], &[("n", &n)]), None);
        assert_eq!(render("{x:.100000}", &[], &[("x", &x)]), None);
        // format_runtime fällt dann auf den englischen Text zurück
        assert_eq!(format_runtime("{n:9999}", "n={n}", &[], &[("n", &n)]), "n=7");
    }

    #[test]
    fn catalog_file_parses_and_skips_empty_entries() {
        let c = Catalog::parse(
            r#"
            [language]
            code = "fr"
            name = "Français"
            thousands_separator = " "
            decimal_separator = ","

            [strings]
            "Low memory mode" = "Mode mémoire réduite"
            "Untranslated" = ""
            "guiding state|Stop" = "Arrêté"
            "#,
        )
        .unwrap();
        assert_eq!(c.code, "fr");
        assert_eq!(c.thousands_separator, ' ');
        assert_eq!(c.decimal_separator, ',');
        assert_eq!(c.strings.get("Low memory mode").map(String::as_str), Some("Mode mémoire réduite"));
        assert!(!c.strings.contains_key("Untranslated"));
        assert!(c.strings.contains_key("guiding state|Stop"));
    }
}
