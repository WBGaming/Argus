//! Werkzeug und Prüfungen rund um die Sprachdateien.
//!
//! Durchsucht den Quellcode nach allen übersetzbaren Texten (`t(..)`, `tc(..)`, `l10n!(..)`,
//! `translate_in(..)` und statischen `("English", "Deutsch")`-Paaren wie in FAQ und Tour) und
//! - erzeugt daraus `src/ui/lang/template.toml` (ignorierter Test, gezielt aufrufen mit
//!   `cargo test --lib write_translation_template -- --ignored`),
//! - prüft, dass derselbe englische Text nirgends zwei verschiedene deutsche Übersetzungen hat
//!   (sonst braucht eine der Stellen `tc()` mit Kontext),
//! - prüft alle Sprachdateien in `src/ui/lang/` auf passende Platzhalter und darauf, dass sie
//!   in `BUILTIN_CATALOGS` eingebaut sind.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Str(String),
    Ident(String),
    Punct(char),
}

/// Minimaler Rust-Lexer: liefert Bezeichner, Zeichenketten (dekodiert) und Satzzeichen.
/// Kommentare, Zahlen und Zeichenliterale werden übersprungen.
fn lex(src: &str) -> Vec<(Tok, usize)> {
    let b: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1;
    while i < b.len() {
        let c = b[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            let mut depth = 0;
            while i < b.len() {
                if b[i] == '/' && b.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == '*' && b.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if b[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
        } else if c == 'r' && matches!(b.get(i + 1), Some('"') | Some('#')) && raw_start(&b, i + 1).is_some() {
            let (hashes, body_start) = raw_start(&b, i + 1).unwrap();
            let start_line = line;
            let mut j = body_start;
            let mut s = String::new();
            loop {
                if j >= b.len() {
                    break;
                }
                if b[j] == '"' && (0..hashes).all(|k| b.get(j + 1 + k) == Some(&'#')) {
                    j += 1 + hashes;
                    break;
                }
                if b[j] == '\n' {
                    line += 1;
                }
                s.push(b[j]);
                j += 1;
            }
            out.push((Tok::Str(s), start_line));
            i = j;
        } else if c == 'b' && b.get(i + 1) == Some(&'"') {
            // Byte-Strings sind nie UI-Text: überspringen
            let (_, j, nl) = read_str(&b, i + 2);
            line += nl;
            i = j;
        } else if c == '"' {
            let start_line = line;
            let (s, j, nl) = read_str(&b, i + 1);
            line += nl;
            out.push((Tok::Str(s), start_line));
            i = j;
        } else if c == '\'' {
            // Zeichenliteral ('x', '\n', '\u{..}') oder Lebensdauer ('a)
            if b.get(i + 1) == Some(&'\\') {
                let mut j = i + 2;
                while j < b.len() && b[j] != '\'' {
                    j += 1;
                }
                i = j + 1;
            } else if b.get(i + 2) == Some(&'\'') {
                i += 3;
            } else {
                i += 1;
                while i < b.len() && (b[i].is_alphanumeric() || b[i] == '_') {
                    i += 1;
                }
            }
        } else if c.is_alphabetic() || c == '_' {
            let mut j = i;
            while j < b.len() && (b[j].is_alphanumeric() || b[j] == '_') {
                j += 1;
            }
            out.push((Tok::Ident(b[i..j].iter().collect()), line));
            i = j;
        } else if c.is_ascii_digit() {
            while i < b.len() && (b[i].is_alphanumeric() || b[i] == '_' || b[i] == '.') {
                // "1..n" nicht als Zahl verschlucken
                if b[i] == '.' && b.get(i + 1) == Some(&'.') {
                    break;
                }
                i += 1;
            }
        } else {
            out.push((Tok::Punct(c), line));
            i += 1;
        }
    }
    out
}

/// `r"`, `r#"`, `r##"` ...: Anzahl der `#` und Beginn des Inhalts.
fn raw_start(b: &[char], mut i: usize) -> Option<(usize, usize)> {
    let mut hashes = 0;
    while b.get(i) == Some(&'#') {
        hashes += 1;
        i += 1;
    }
    (b.get(i) == Some(&'"')).then_some((hashes, i + 1))
}

/// Liest eine normale Zeichenkette ab `i` (nach dem öffnenden `"`) und dekodiert Escapes.
fn read_str(b: &[char], mut i: usize) -> (String, usize, usize) {
    let mut s = String::new();
    let mut nl = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            '"' => return (s, i + 1, nl),
            '\\' => {
                let e = b.get(i + 1).copied().unwrap_or('\\');
                i += 2;
                match e {
                    'n' => s.push('\n'),
                    't' => s.push('\t'),
                    'r' => s.push('\r'),
                    '0' => s.push('\0'),
                    '\\' => s.push('\\'),
                    '"' => s.push('"'),
                    '\'' => s.push('\''),
                    'x' => {
                        let hex: String = b[i..i + 2].iter().collect();
                        s.push(u8::from_str_radix(&hex, 16).map(char::from).unwrap_or('?'));
                        i += 2;
                    }
                    'u' => {
                        let end = (i..b.len()).find(|&k| b[k] == '}').unwrap_or(i);
                        let hex: String = b[i + 1..end].iter().collect();
                        s.push(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32).unwrap_or('?'));
                        i = end + 1;
                    }
                    '\n' => {
                        // Zeilenfortsetzung: Umbruch und führende Leerzeichen entfallen
                        nl += 1;
                        while i < b.len() && b[i].is_whitespace() {
                            if b[i] == '\n' {
                                nl += 1;
                            }
                            i += 1;
                        }
                    }
                    other => {
                        s.push('\\');
                        s.push(other);
                    }
                }
            }
            '\n' => {
                nl += 1;
                s.push(c);
                i += 1;
            }
            _ => {
                s.push(c);
                i += 1;
            }
        }
    }
    (s, i, nl)
}

/// Ein übersetzbarer Text mit Fundstelle.
#[derive(Debug, Clone)]
struct Entry {
    key: String,
    de: String,
    at: String,
}

/// Sucht in einer Datei alle Text-Paare.
fn extract(tokens: &[(Tok, usize)], file: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let s = |k: usize| match tokens.get(k) {
        Some((Tok::Str(v), _)) => Some(v.clone()),
        _ => None,
    };
    let p = |k: usize, ch: char| matches!(tokens.get(k), Some((Tok::Punct(c), _)) if *c == ch);
    let ident = |k: usize| match tokens.get(k) {
        Some((Tok::Ident(v), _)) => Some(v.as_str()),
        _ => None,
    };
    for i in 0..tokens.len() {
        if !p(i, '(') {
            continue;
        }
        let line = tokens[i].1;
        let at = format!("{file}:{line}");
        let prev = i.checked_sub(1);
        let prev_ident = prev.and_then(ident);
        let after_bang_l10n = prev.is_some_and(|k| p(k, '!')) && i >= 2 && ident(i - 2) == Some("l10n");
        // tc("kontext", "English", "Deutsch")
        if prev_ident == Some("tc") {
            if let (Some(ctx), true, Some(en), true, Some(de)) = (s(i + 1), p(i + 2, ','), s(i + 3), p(i + 4, ','), s(i + 5)) {
                out.push(Entry { key: format!("{ctx}|{en}"), de, at });
            }
            continue;
        }
        let (Some(en), true, Some(de)) = (s(i + 1), p(i + 2, ','), s(i + 3)) else {
            continue;
        };
        let closes = p(i + 4, ')') || (p(i + 4, ',') && p(i + 5, ')'));
        let ok = match prev_ident {
            Some("t") | Some("translate_in") => true,
            // Statisches Paar `("English", "Deutsch")`: Klammer direkt nach einem Satzzeichen
            Some(_) => false,
            None if after_bang_l10n => true,
            None => closes && !prev.is_some_and(|k| p(k, '!')),
        };
        if ok {
            out.push(Entry { key: en, de, at });
        }
    }
    out
}

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            // Werkzeuge in src/bin/ sind nicht Teil der Oberfläche des Clients
            if p.file_name().is_some_and(|n| n == "bin") {
                continue;
            }
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Alle übersetzbaren Texte des Clients, nach englischem Schlüssel gruppiert.
fn collect_all() -> BTreeMap<String, Vec<Entry>> {
    let root = src_dir();
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    let mut map: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    for f in files {
        let name = f.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        // Die Tests der Sprachmodule übersetzen Beispieltexte, keine echte Oberfläche
        if name == "ui/i18n.rs" || name == "ui/i18n_catalog_tests.rs" {
            continue;
        }
        let src = std::fs::read_to_string(&f).unwrap();
        for e in extract(&lex(&src), &name) {
            map.entry(e.key.clone()).or_default().push(e);
        }
    }
    // Fenstertitel steht in i18n.rs selbst
    map.entry("Argus — AI Multi-Star Autoguider".into()).or_default().push(Entry {
        key: "Argus — AI Multi-Star Autoguider".into(),
        de: "Argus — KI-Mehrstern-Autoguider".into(),
        at: "ui/i18n.rs".into(),
    });
    map
}

/// TOML-Zeichenkette in Anführungszeichen.
fn toml_quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            '\r' => o.push_str("\\r"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => o.push_str(&format!("\\u{:04X}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Platzhalter einer Vorlage als sortierte Liste ("0", "1", "name" ...); `{{`/`}}` zählen nicht.
fn placeholders(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    let mut next_pos = 0;
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
            }
            '{' => {
                let mut inner = String::new();
                for d in chars.by_ref() {
                    if d == '}' {
                        break;
                    }
                    inner.push(d);
                }
                let name = inner.split(':').next().unwrap_or("").trim().to_string();
                if name.is_empty() {
                    out.push(next_pos.to_string());
                    next_pos += 1;
                } else {
                    out.push(name);
                }
            }
            _ => {}
        }
    }
    out.sort();
    out
}

fn lang_dir() -> PathBuf {
    src_dir().join("ui").join("lang")
}

/// Sprachdateien in src/ui/lang (ohne die Vorlage).
fn shipped_catalogs() -> Vec<PathBuf> {
    let Ok(dir) = std::fs::read_dir(lang_dir()) else {
        return Vec::new();
    };
    let mut v: Vec<_> = dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml") && !p.file_name().is_some_and(|n| n == "template.toml"))
        .collect();
    v.sort();
    v
}

#[test]
fn extractor_finds_calls_tuples_and_context() {
    let src = r#"
        let a = t("Start", "Starten");
        let b = tc("guiding state", "Stop", "Gestoppt");
        let c = l10n!("{n} stars", "{n} Sterne", n = n);
        let d = crate::ui::i18n::l10n!("Line one \
                 continued", "Zeile eins \
                 weiter");
        const FAQ: &[(&str, &str)] = &[("Question?", "Frage?")];
        let e = s.replace("a", "b"); // kein Text-Paar
        let f = format!("{}", 'x');
    "#;
    let got: Vec<(String, String)> = extract(&lex(src), "x.rs").into_iter().map(|e| (e.key, e.de)).collect();
    assert_eq!(
        got,
        vec![
            ("Start".into(), "Starten".into()),
            ("guiding state|Stop".into(), "Gestoppt".into()),
            ("{n} stars".into(), "{n} Sterne".into()),
            ("Line one continued".into(), "Zeile eins weiter".into()),
            ("Question?".into(), "Frage?".into()),
        ]
    );
}

/// Gleicher englischer Text mit verschiedenen deutschen Übersetzungen: in einer weiteren Sprache
/// könnte nur eine der beiden Bedeutungen stimmen. Eine der Stellen braucht dann `tc()`.
#[test]
fn same_english_text_has_one_german_translation() {
    let mut conflicts = Vec::new();
    for (key, entries) in collect_all() {
        let germans: BTreeSet<&str> = entries.iter().map(|e| e.de.as_str()).collect();
        if germans.len() > 1 {
            let places: Vec<String> = entries.iter().map(|e| format!("    {} -> {:?}", e.at, e.de)).collect();
            conflicts.push(format!("{key:?}:\n{}", places.join("\n")));
        }
    }
    assert!(
        conflicts.is_empty(),
        "Gleicher englischer Text, verschiedene deutsche Übersetzung (tc() mit Kontext verwenden):\n{}",
        conflicts.join("\n")
    );
}

/// Englisch und Deutsch müssen dieselben Platzhalter nutzen.
#[test]
fn english_and_german_use_the_same_placeholders() {
    let mut bad = Vec::new();
    for (key, entries) in collect_all() {
        for e in entries {
            // Ein Kontext (`kontext|`) enthält nie Platzhalter, daher reicht der ganze Schlüssel
            if placeholders(&key) != placeholders(&e.de) {
                bad.push(format!("{}: {:?} / {:?}", e.at, key, e.de));
            }
        }
    }
    assert!(bad.is_empty(), "Platzhalter unterschiedlich:\n{}", bad.join("\n"));
}

/// Jede mitgelieferte Sprachdatei ist gültig, eingebaut und verwendet die Platzhalter des
/// englischen Originals.
#[test]
fn shipped_catalogs_are_valid_and_built_in() {
    let i18n_src = std::fs::read_to_string(src_dir().join("ui").join("i18n.rs")).unwrap();
    for path in shipped_catalogs() {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        assert!(
            i18n_src.contains(&format!("include_str!(\"lang/{name}\")")),
            "{name} fehlt in BUILTIN_CATALOGS (src/ui/i18n.rs)"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        let doc: toml::Table = toml::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let strings = doc.get("strings").and_then(|v| v.as_table()).cloned().unwrap_or_default();
        let mut bad = Vec::new();
        for (key, value) in strings {
            let value = value.as_str().unwrap_or("");
            if value.is_empty() {
                continue;
            }
            if placeholders(&key) != placeholders(value) {
                bad.push(format!("  {key:?} -> {value:?}"));
            }
        }
        assert!(bad.is_empty(), "{name}: Platzhalter passen nicht zum Englischen:\n{}", bad.join("\n"));
    }
}

/// Schreibt `src/ui/lang/template.toml` mit allen Texten. Gezielt aufrufen mit
/// `cargo test --lib write_translation_template -- --ignored`.
#[test]
#[ignore]
fn write_translation_template() {
    let all = collect_all();
    let mut out = String::new();
    out.push_str(
        "# Argus translation template, generated by\n\
         #   cargo test --lib write_translation_template -- --ignored\n\
         # Do not edit this file. Copy it to <code>.toml (for example fr.toml), fill in\n\
         # [language] and translate the values. Empty values fall back to English.\n\
         # Keep placeholders like {n} or {:.1} exactly as they are.\n\
         # Keys of the form \"context|English\" are only needed where the same English text\n\
         # must be translated differently; otherwise translate the plain key.\n\n\
         [language]\n\
         code = \"\"\n\
         name = \"\"\n\
         # thousands_separator = \",\"\n\
         # decimal_separator = \".\"\n\n\
         [strings]\n",
    );
    for (key, entries) in &all {
        let de = &entries[0].de;
        let hint = de.replace('\n', "\\n");
        out.push_str(&format!("# de: {hint}\n{} = \"\"\n", toml_quote(key)));
    }
    std::fs::create_dir_all(lang_dir()).unwrap();
    std::fs::write(lang_dir().join("template.toml"), out).unwrap();
    // Die Vorlage selbst muss gültiges TOML sein
    let text = std::fs::read_to_string(lang_dir().join("template.toml")).unwrap();
    toml::from_str::<toml::Table>(&text).expect("Vorlage ist kein gültiges TOML");
    println!("{} Texte in src/ui/lang/template.toml geschrieben", all.len());
}
