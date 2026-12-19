//! Absturz-Erkennung und Absturzbericht.
//!
//! - Beim Start legt Argus `logs/argus_running.json` an (PID, Startzeit, Version) und löscht die
//!   Datei beim sauberen Beenden. Liegt sie beim nächsten Start noch da und läuft der Prozess
//!   nicht mehr, wurde Argus nicht sauber beendet (Absturz, Stromausfall, Task beendet).
//! - Ein Panic-Hook schreibt Rust-Abstürze mit Backtrace nach `logs/crash_<zeit>.txt`. Ohne ihn
//!   wären sie im Windows-Build unsichtbar (kein Konsolenfenster).
//! - Den Bericht schickt Argus nur nach einem Klick, bereinigt um Benutzer- und Rechnernamen,
//!   Benutzerordner und IP-Adressen. Abstürze in nativem Code (Kamera-SDK, Treiber) erkennt nur die
//!   Startmarkierung; einen Backtrace gibt es dafür nicht.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_REPORT_URL: &str = "https://upload.argusguiding.com/report";
const LOG_DIR: &str = "logs";
const MARKER_FILE: &str = "argus_running.json";
const SESSION_LOG: &str = "argus_session.log";
const CRASH_PREFIX: &str = "crash_";
/// Schon gezeigte Absturzdateien bekommen diese Endung und werden nicht erneut gemeldet.
const SEEN_SUFFIX: &str = ".seen.txt";
/// Höchstens so viel vom Ende des Session-Logs geht in den Bericht.
const LOG_TAIL_BYTES: usize = 256 * 1024;
const PANIC_MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Marker {
    pid: u32,
    started_unix: u64,
    version: String,
}

/// Was beim Start über die letzte Sitzung bekannt ist.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviousSession {
    /// Die letzte Sitzung endete nicht sauber
    pub unclean_exit: bool,
    pub started_unix: Option<u64>,
    pub version: Option<String>,
    /// Ungesehener Rust-Absturzbericht (auch aus Hintergrund-Threads einer sonst sauberen Sitzung)
    pub panic_file: Option<PathBuf>,
}

static STARTUP: OnceLock<Option<PreviousSession>> = OnceLock::new();

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs()
}

/// Beim Programmstart im Datenordner aufrufen (nach dem Warten auf eine alte Instanz).
pub fn on_startup() {
    let r = check_and_mark(Path::new("."), std::process::id());
    let _ = STARTUP.set(r);
}

/// Ergebnis von [`on_startup`]: `Some`, wenn der Nutzer gefragt werden sollte.
pub fn startup_report() -> Option<PreviousSession> {
    STARTUP.get().cloned().flatten()
}

/// Beim sauberen Beenden aufrufen.
pub fn mark_clean_exit() {
    clear_marker(Path::new("."), std::process::id());
}

fn check_and_mark(base: &Path, own_pid: u32) -> Option<PreviousSession> {
    let dir = base.join(LOG_DIR);
    let _ = std::fs::create_dir_all(&dir);
    let marker_path = dir.join(MARKER_FILE);
    let previous: Option<Marker> = std::fs::read_to_string(&marker_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let other_running = previous
        .as_ref()
        .is_some_and(|m| m.pid != own_pid && process_alive(m.pid));
    if other_running {
        // Eine zweite Instanz läuft im selben Datenordner: deren Markierung nicht anfassen
        return None;
    }
    // Eine unlesbare Markierung zählt ebenfalls als nicht sauber beendet
    let unclean = marker_path.exists();
    let mark = Marker { pid: own_pid, started_unix: now_unix(), version: env!("CARGO_PKG_VERSION").into() };
    if let Ok(text) = serde_json::to_string(&mark) {
        let _ = std::fs::write(&marker_path, text);
    }
    let panic_file = newest_unseen_panic(&dir);
    (unclean || panic_file.is_some()).then(|| PreviousSession {
        unclean_exit: unclean,
        started_unix: previous.as_ref().map(|m| m.started_unix),
        version: previous.map(|m| m.version),
        panic_file,
    })
}

fn clear_marker(base: &Path, own_pid: u32) {
    let path = base.join(LOG_DIR).join(MARKER_FILE);
    let ours = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<Marker>(&s).ok())
        .is_some_and(|m| m.pid == own_pid);
    if ours {
        let _ = std::fs::remove_file(path);
    }
}

fn newest_unseen_panic(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.starts_with(CRASH_PREFIX) && n.ends_with(".txt") && !n.ends_with(SEEN_SUFFIX)
            })
        })
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

/// Alle ungesehenen Absturzdateien als gesehen markieren (nach Senden oder Ablehnen).
pub fn mark_panics_seen() {
    let dir = Path::new(LOG_DIR);
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for p in rd.flatten().map(|e| e.path()) {
        let Some(name) = p.file_name().and_then(|n| n.to_str()).map(str::to_owned) else { continue };
        if name.starts_with(CRASH_PREFIX) && name.ends_with(".txt") && !name.ends_with(SEEN_SUFFIX) {
            let seen = format!("{}{SEEN_SUFFIX}", name.trim_end_matches(".txt"));
            let _ = std::fs::rename(&p, dir.join(seen));
        }
    }
}

/// Schreibt Rust-Abstürze (alle Threads) mit Backtrace in `logs/crash_<zeit>.txt`.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".into());
        let location = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let bt = std::backtrace::Backtrace::force_capture();
        let text = format!(
            "Argus {} panic\nos: {} {}\nthread: {}\nmessage: {msg}\nlocation: {location}\n\nbacktrace:\n{bt}\n",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            thread.name().unwrap_or("unnamed"),
        );
        let dir = Path::new(LOG_DIR);
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(dir.join(format!("{CRASH_PREFIX}{}.txt", now_unix())), &text);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(SESSION_LOG)) {
            let _ = writeln!(f, "[panic] [ERROR] thread {}: {msg} at {location}", thread.name().unwrap_or("unnamed"));
        }
        previous(info);
    }));
}

/// Entfernt, was auf Person oder Rechner schließen lässt: Benutzerordner, Benutzer- und
/// Rechnername, IPv4-Adressen (außer localhost).
pub fn sanitize(text: &str) -> String {
    let mut out = text.to_string();
    for var in ["USERPROFILE", "HOME"] {
        if let Ok(home) = std::env::var(var)
            && home.len() >= 3
        {
            out = out.replace(&home, "~").replace(&home.replace('\\', "/"), "~");
        }
    }
    for (var, repl) in [("USERNAME", "<user>"), ("USER", "<user>"), ("COMPUTERNAME", "<host>"), ("HOSTNAME", "<host>")] {
        if let Ok(v) = std::env::var(var)
            && v.len() >= 3
        {
            out = replace_ignore_case(&out, &v, repl);
        }
    }
    mask_ipv4(&out)
}

fn replace_ignore_case(text: &str, needle: &str, repl: &str) -> String {
    let lower = text.to_lowercase();
    let n = needle.to_lowercase();
    // Nur wenn die Kleinschreibung die Längen nicht verändert, sonst stimmen die Indizes nicht
    if lower.len() != text.len() || n.is_empty() {
        return text.replace(needle, repl);
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(pos) = lower[i..].find(&n) {
        out.push_str(&text[i..i + pos]);
        out.push_str(repl);
        i += pos + n.len();
    }
    out.push_str(&text[i..]);
    out
}

fn mask_ipv4(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut last = 0;
    while i < b.len() {
        let starts = b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_digit() || b[i - 1] == b'.'));
        if starts {
            let mut j = i;
            let mut parts = 0;
            loop {
                let s = j;
                while j < b.len() && b[j].is_ascii_digit() && j - s < 3 {
                    j += 1;
                }
                if j == s {
                    break;
                }
                parts += 1;
                if parts == 4 || j >= b.len() || b[j] != b'.' || !b.get(j + 1).is_some_and(u8::is_ascii_digit) {
                    break;
                }
                j += 1;
            }
            // Keine IP, wenn es danach weitergeht ("1.2.3.4.5", "1.2.3.4567")
            let ends_clean = j >= b.len()
                || !(b[j].is_ascii_digit() || (b[j] == b'.' && b.get(j + 1).is_some_and(u8::is_ascii_digit)));
            if parts == 4 && ends_clean {
                let ip = &text[i..j];
                if ip != "127.0.0.1" && ip != "0.0.0.0" {
                    out.push_str(&text[last..i]);
                    out.push_str("x.x.x.x");
                    last = j;
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    out
}

/// Ende einer Textdatei (höchstens `max` Bytes, ab einem Zeilenanfang).
fn read_tail(path: &Path, max: usize) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let start = bytes.len().saturating_sub(max);
    let mut slice = &bytes[start..];
    if start > 0
        && let Some(nl) = slice.iter().position(|&c| c == b'\n')
    {
        slice = &slice[nl + 1..];
    }
    Some(String::from_utf8_lossy(slice).into_owned())
}

/// Inhalt des Berichts, genau so, wie er gesendet wird.
#[derive(Debug, Clone)]
pub struct Report {
    pub report_json: String,
    pub panic: Option<String>,
    pub log_tail: String,
}

impl Report {
    pub fn collect(prev: &PreviousSession) -> Self {
        let panic = prev.panic_file.as_ref().and_then(|p| read_tail(p, PANIC_MAX_BYTES)).map(|s| sanitize(&s));
        let log_tail = read_tail(&Path::new(LOG_DIR).join(SESSION_LOG), LOG_TAIL_BYTES)
            .map(|s| sanitize(&s))
            .unwrap_or_default();
        let report_json = serde_json::to_string_pretty(&serde_json::json!({
            "argus_version": env!("CARGO_PKG_VERSION"),
            "previous_version": prev.version,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "unclean_exit": prev.unclean_exit,
            "had_panic": panic.is_some(),
            "previous_started_unix": prev.started_unix,
            "reported_unix": now_unix(),
        }))
        .unwrap_or_default();
        Self { report_json, panic, log_tail }
    }

    /// Vorschau für den Dialog.
    pub fn preview(&self) -> String {
        let mut s = format!("== report.json ==\n{}\n", self.report_json);
        if let Some(p) = &self.panic {
            s.push_str(&format!("\n== panic.txt ==\n{p}\n"));
        }
        s.push_str(&format!("\n== session_log_tail.txt ==\n{}", self.log_tail));
        s
    }

    pub fn to_zip(&self) -> Result<Vec<u8>> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zip.start_file("report.json", opts)?;
            zip.write_all(self.report_json.as_bytes())?;
            if let Some(p) = &self.panic {
                zip.start_file("panic.txt", opts)?;
                zip.write_all(p.as_bytes())?;
            }
            zip.start_file("session_log_tail.txt", opts)?;
            zip.write_all(self.log_tail.as_bytes())?;
            zip.finish()?;
        }
        Ok(buf.into_inner())
    }
}

/// Sendet den Bericht (blockierend, im Hintergrund-Thread aufrufen). Liefert die Bericht-ID.
pub fn upload(url: &str, zip: Vec<u8>) -> Result<String> {
    let ver = env!("CARGO_PKG_VERSION");
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(format!("ArgusGuiding/{ver}"))
        .build()?;
    let resp = client
        .post(url)
        .header("Content-Type", "application/zip")
        .body(zip)
        .send()
        .with_context(|| format!("upload to {url} failed"))?;
    if !resp.status().is_success() {
        let code = resp.status();
        let txt: String = resp.text().unwrap_or_default().chars().take(200).collect();
        anyhow::bail!("HTTP {code}: {txt}");
    }
    let val: serde_json::Value = resp.json().unwrap_or_default();
    Ok(val.get("id").and_then(|v| v.as_str()).unwrap_or("ok").to_string())
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{BOOL, CloseHandle};
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: Handle wird nur bei Erfolg benutzt und danach geschlossen.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, BOOL(0), pid) else {
            return false;
        };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE;
        let _ = CloseHandle(h);
        alive
    }
}

#[cfg(target_os = "linux")]
fn process_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn process_alive(pid: u32) -> bool {
    std::process::Command::new("ps")
        .args(["-p", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("argus_crash_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn clean_exit_is_not_reported_and_unclean_is() {
        let base = tmp("marker");
        // Erster Start: nichts zu melden
        assert_eq!(check_and_mark(&base, 4_000_001), None);
        clear_marker(&base, 4_000_001);
        assert_eq!(check_and_mark(&base, 4_000_002), None);
        // Ohne sauberes Beenden: beim nächsten Start gemeldet (PID läuft nicht mehr)
        let r = check_and_mark(&base, 4_000_003).expect("unclean exit");
        assert!(r.unclean_exit);
        assert_eq!(r.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
        // Eine fremde Markierung räumt clear_marker nicht weg
        clear_marker(&base, 999);
        assert!(base.join(LOG_DIR).join(MARKER_FILE).exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn running_instance_is_not_a_crash() {
        let base = tmp("alive");
        let me = std::process::id();
        let m = Marker { pid: me, started_unix: 1, version: "x".into() };
        std::fs::create_dir_all(base.join(LOG_DIR)).unwrap();
        std::fs::write(base.join(LOG_DIR).join(MARKER_FILE), serde_json::to_string(&m).unwrap()).unwrap();
        // Eine andere (zweite) Instanz sieht die laufende: keine Meldung, Markierung bleibt
        assert_eq!(check_and_mark(&base, me.wrapping_add(1)), None);
        let kept: Marker = serde_json::from_str(&std::fs::read_to_string(base.join(LOG_DIR).join(MARKER_FILE)).unwrap()).unwrap();
        assert_eq!(kept.pid, me);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn panic_file_is_reported_once() {
        let base = tmp("panic");
        let logs = base.join(LOG_DIR);
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("crash_123.txt"), "boom").unwrap();
        let r = check_and_mark(&base, 4_000_010).expect("panic report");
        assert!(!r.unclean_exit);
        assert!(r.panic_file.is_some());
        std::fs::rename(logs.join("crash_123.txt"), logs.join("crash_123.seen.txt")).unwrap();
        clear_marker(&base, 4_000_010);
        assert_eq!(check_and_mark(&base, 4_000_011), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sanitize_masks_ips_and_names() {
        let s = mask_ipv4("Alpaca @ http://192.168.1.20:11111, local 127.0.0.1, version 0.9.9, 10.0.0.5.");
        assert_eq!(s, "Alpaca @ http://x.x.x.x:11111, local 127.0.0.1, version 0.9.9, x.x.x.x.");
        assert_eq!(mask_ipv4("1.2.3.4.5"), "1.2.3.4.5");
        assert_eq!(replace_ignore_case("C:\\Users\\Jan\\x jan", "jan", "<user>"), "C:\\Users\\<user>\\x <user>");
        if let Ok(home) = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
            let out = sanitize(&format!("cannot read {home}\\models\\a.onnx"));
            assert!(!out.contains(&home), "{out}");
        }
    }

    #[test]
    fn report_zip_has_only_known_files() {
        let r = Report { report_json: "{}".into(), panic: Some("p".into()), log_tail: "l".into() };
        let zip = r.to_zip().unwrap();
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(zip)).unwrap();
        let names: Vec<String> = (0..z.len()).map(|i| z.by_index(i).unwrap().name().to_string()).collect();
        assert_eq!(names, ["report.json", "panic.txt", "session_log_tail.txt"]);
        assert!(r.preview().contains("== panic.txt =="));
    }
}
