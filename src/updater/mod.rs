//! Argus-Updater: prüft GitHub-Releases auf eine neuere Version und installiert sie unter
//! Windows (portable ZIP) nach ausdrücklicher Bestätigung.
//!
//! Sicherheitsmodell:
//! - Jedes Release enthält ein kleines Manifest (`argus-update-<plattform>.json`) mit Version,
//!   Plattform, Dateiname, Größe und SHA-256 der ZIP, plus eine Ed25519-Signatur dieser exakten
//!   Bytes (`.json.sig`). Signiert wird in der CI mit dem privaten Primary-Schlüssel.
//! - Argus vertraut nur den in [`trusted_keys`] eingebauten öffentlichen Schlüsseln. Ohne gültige
//!   Signatur, bei falscher Plattform, falscher oder nicht neuerer Version, falscher Größe oder
//!   falschem SHA-256 wird nichts installiert.
//! - Ein Manifest, das mit dem Offline-Recovery-Schlüssel signiert ist, darf andere Schlüssel
//!   sperren (`revoke_keys`), z. B. wenn der CI-Schlüssel kompromittiert wurde.
//! - Netzwerk nur auf Klick (oder per Opt-In beim Start), Installation nur auf Klick.
//! - Ersetzt wird ausschließlich `argus.exe`. Konfiguration, Modelle, Darks, Logs und
//!   Trainingsdaten bleiben unberührt.

pub mod trusted_keys;

use anyhow::{Context, Result, anyhow, bail};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const RELEASES_API: &str = "https://api.github.com/repos/WBGaming/Argus/releases?per_page=15";
pub const RELEASES_PAGE: &str = "https://github.com/WBGaming/Argus/releases";
/// Obergrenze für die Release-ZIP (Schutz gegen manipulierte Größenangaben)
const MAX_PACKAGE_BYTES: u64 = 300 * 1024 * 1024;
/// Obergrenze für Manifest und Signatur
const MAX_SMALL_BYTES: u64 = 64 * 1024;
/// Name der ausführbaren Datei in der Windows-ZIP
const PACKAGE_EXE: &str = "argus.exe";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRole {
    /// Signiert reguläre Releases (privater Schlüssel als GitHub-Secret)
    Primary,
    /// Offline-Notfallschlüssel: signiert Releases und darf andere Schlüssel sperren
    Recovery,
}

/// Plattform-Kennung, wie sie in den Manifest-Dateinamen steht.
pub fn platform_id() -> &'static str {
    if cfg!(all(windows, target_arch = "x86_64")) {
        "windows-x64"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "linux-arm64"
    } else if cfg!(target_os = "linux") {
        "linux-x64"
    } else if cfg!(target_os = "macos") {
        "macos-arm64"
    } else {
        "unknown"
    }
}

fn manifest_asset_name() -> String {
    format!("argus-update-{}.json", platform_id())
}

pub type Version = (u32, u32, u32);

/// `v0.9.5-beta` / `0.9.5` -> `(0, 9, 5)`; Vorabkennungen nach `-` oder `+` werden ignoriert.
pub fn parse_version(s: &str) -> Option<Version> {
    let core = s.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next()?;
    let mut it = core.split('.');
    let v = (
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
        it.next()?.parse().ok()?,
    );
    if it.next().is_some() { None } else { Some(v) }
}

pub fn current_version() -> Version {
    parse_version(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0))
}

pub fn format_version(v: Version) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

// ============================================================================
// Manifest & Signatur
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateManifest {
    pub schema: u32,
    pub product: String,
    pub version: String,
    pub tag: String,
    pub platform: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default)]
    pub revoke_keys: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct VerifiedManifest {
    pub manifest: UpdateManifest,
    pub role: KeyRole,
    pub key_hex: String,
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Prüft die Signatur über die exakten Manifest-Bytes gegen die eingebauten Schlüssel.
pub fn verify_manifest(
    manifest_bytes: &[u8],
    sig_text: &str,
    trusted: &[(KeyRole, &str)],
    revoked: &[String],
) -> Result<VerifiedManifest> {
    let mut parts = sig_text.split_whitespace();
    let key_hex = parts
        .next()
        .ok_or_else(|| anyhow!("empty signature file"))?
        .to_ascii_lowercase();
    let sig_hex = parts.next().ok_or_else(|| anyhow!("signature missing"))?;

    let role = trusted
        .iter()
        .find(|(_, k)| k.eq_ignore_ascii_case(&key_hex))
        .map(|(r, _)| *r)
        .ok_or_else(|| anyhow!("signed with an unknown key ({key_hex})"))?;
    if revoked.iter().any(|r| r.eq_ignore_ascii_case(&key_hex)) {
        bail!("signed with a revoked key ({key_hex})");
    }

    let key_bytes: [u8; 32] = hex_decode(&key_hex)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| anyhow!("malformed public key"))?;
    let sig_bytes: [u8; 64] = hex_decode(sig_hex)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| anyhow!("malformed signature"))?;
    let vk = VerifyingKey::from_bytes(&key_bytes).map_err(|_| anyhow!("invalid public key"))?;
    vk.verify_strict(manifest_bytes, &Signature::from_bytes(&sig_bytes))
        .map_err(|_| anyhow!("signature does not match the manifest"))?;

    let manifest: UpdateManifest =
        serde_json::from_slice(manifest_bytes).context("manifest is not valid JSON")?;
    if manifest.schema != 1 || manifest.product != "argus" {
        bail!("manifest is not an Argus update (schema/product)");
    }
    if manifest.platform != platform_id() {
        bail!(
            "manifest is for platform {}, this is {}",
            manifest.platform,
            platform_id()
        );
    }
    if parse_version(&manifest.version).is_none() {
        bail!("manifest version is malformed");
    }
    Ok(VerifiedManifest {
        manifest,
        role,
        key_hex,
    })
}

// ============================================================================
// Prüfen (GitHub Releases)
// ============================================================================

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Warum ein gefundenes Update nicht per Klick installiert werden kann.
#[derive(Debug, Clone, PartialEq)]
pub enum InstallBlock {
    /// Linux/macOS: Update über Paketmanager bzw. Download-Seite
    PlatformManual,
    /// Dieser Build enthält noch keinen Update-Schlüssel
    NoTrustedKeys,
    /// Programmordner nicht beschreibbar (z. B. unter "Program Files")
    NotWritable,
    /// Entwicklungs-Build aus dem Quellcode
    DevBuild,
    /// Release ohne signiertes Manifest
    MissingSignature,
    /// Signatur oder Manifest ungültig: NICHT installieren
    BadSignature(String),
}

#[derive(Debug, Clone)]
pub struct SignedPackage {
    pub manifest: UpdateManifest,
    pub zip_url: String,
    pub role: KeyRole,
    pub key_hex: String,
}

#[derive(Debug, Clone)]
pub struct AvailableUpdate {
    pub version: String,
    pub tag: String,
    pub page_url: String,
    pub notes: String,
    pub install: std::result::Result<SignedPackage, InstallBlock>,
}

#[derive(Debug, Clone)]
pub enum CheckOutcome {
    UpToDate { latest: String },
    Available(AvailableUpdate),
}

fn http_client(timeout_s: u64) -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_s))
        .user_agent(format!("ArgusGuiding/{}", env!("CARGO_PKG_VERSION")))
        .build()?)
}

fn get_limited(client: &reqwest::blocking::Client, url: &str, max: u64) -> Result<Vec<u8>> {
    let resp = client.get(url).send().with_context(|| format!("GET {url}"))?;
    if !resp.status().is_success() {
        bail!("HTTP {} ({url})", resp.status());
    }
    let mut buf = Vec::new();
    resp.take(max + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max {
        bail!("response too large ({url})");
    }
    Ok(buf)
}

/// Kann sich diese Installation selbst aktualisieren? `None` = ja.
pub fn self_install_block() -> Option<InstallBlock> {
    if !cfg!(windows) {
        return Some(InstallBlock::PlatformManual);
    }
    if trusted_keys::TRUSTED_KEYS.is_empty() {
        return Some(InstallBlock::NoTrustedKeys);
    }
    let Ok(exe) = std::env::current_exe() else {
        return Some(InstallBlock::NotWritable);
    };
    let Some(dir) = exe.parent() else {
        return Some(InstallBlock::NotWritable);
    };
    if dir.ancestors().any(|p| p.join("Cargo.toml").exists()) {
        return Some(InstallBlock::DevBuild);
    }
    if !dir_writable(dir) {
        return Some(InstallBlock::NotWritable);
    }
    None
}

fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".argus_update_probe_{}", std::process::id()));
    let ok = std::fs::write(&probe, b"x").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Fragt die GitHub-Releases ab und sucht die neueste Version oberhalb der laufenden.
pub fn check_for_update(revoked: &[String]) -> Result<CheckOutcome> {
    let client = http_client(20)?;
    let raw = get_limited(&client, RELEASES_API, 4 * 1024 * 1024)?;
    let releases: Vec<GhRelease> =
        serde_json::from_slice(&raw).context("unexpected answer from GitHub")?;

    let current = current_version();
    let newest = releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| parse_version(&r.tag_name).map(|v| (v, r)))
        .max_by_key(|(v, _)| *v);
    let Some((version, release)) = newest else {
        return Ok(CheckOutcome::UpToDate {
            latest: format_version(current),
        });
    };
    if version <= current {
        return Ok(CheckOutcome::UpToDate {
            latest: format_version(version),
        });
    }

    let install = match self_install_block() {
        Some(block) => Err(block),
        None => resolve_signed_package(&client, &release, version, revoked),
    };
    let notes: String = release.body.unwrap_or_default().chars().take(4000).collect();
    Ok(CheckOutcome::Available(AvailableUpdate {
        version: format_version(version),
        tag: release.tag_name,
        page_url: release.html_url,
        notes,
        install,
    }))
}

fn resolve_signed_package(
    client: &reqwest::blocking::Client,
    release: &GhRelease,
    version: Version,
    revoked: &[String],
) -> std::result::Result<SignedPackage, InstallBlock> {
    let manifest_name = manifest_asset_name();
    let sig_name = format!("{manifest_name}.sig");
    let find = |name: &str| release.assets.iter().find(|a| a.name == name);
    let (Some(m_asset), Some(s_asset)) = (find(&manifest_name), find(&sig_name)) else {
        return Err(InstallBlock::MissingSignature);
    };
    let bad = |e: anyhow::Error| InstallBlock::BadSignature(format!("{e:#}"));

    let m_bytes = get_limited(client, &m_asset.browser_download_url, MAX_SMALL_BYTES).map_err(bad)?;
    let s_bytes = get_limited(client, &s_asset.browser_download_url, MAX_SMALL_BYTES).map_err(bad)?;
    let sig_text = String::from_utf8_lossy(&s_bytes);
    let verified =
        verify_manifest(&m_bytes, &sig_text, trusted_keys::TRUSTED_KEYS, revoked).map_err(bad)?;

    let m = &verified.manifest;
    if parse_version(&m.version) != Some(version) || m.tag != release.tag_name {
        return Err(InstallBlock::BadSignature(format!(
            "manifest describes {} ({}), release is {}",
            m.version, m.tag, release.tag_name
        )));
    }
    if m.size == 0 || m.size > MAX_PACKAGE_BYTES {
        return Err(InstallBlock::BadSignature("implausible package size".into()));
    }
    let Some(zip_asset) = find(&m.file) else {
        return Err(InstallBlock::BadSignature(format!("package {} missing in release", m.file)));
    };
    Ok(SignedPackage {
        manifest: verified.manifest.clone(),
        zip_url: zip_asset.browser_download_url.clone(),
        role: verified.role,
        key_hex: verified.key_hex,
    })
}

// ============================================================================
// Installieren
// ============================================================================

/// Gemeinsamer Zustand zwischen Oberfläche und Hintergrund-Threads.
#[derive(Debug, Clone, Default)]
pub struct UpdateState {
    pub checking: bool,
    pub outcome: Option<CheckOutcome>,
    pub error: Option<String>,
    pub installing: bool,
    pub progress: f32,
    /// Neue Version liegt als argus.exe bereit, wird beim nächsten Start aktiv
    pub installed_version: Option<String>,
    /// Vom Recovery-Schlüssel angeordnete Sperrungen (Oberfläche übernimmt sie in die Konfiguration)
    pub revoke_request: Vec<String>,
}

pub fn spawn_check(state: Arc<Mutex<UpdateState>>, revoked: Vec<String>) {
    if let Ok(mut st) = state.lock() {
        if st.checking || st.installing {
            return;
        }
        st.checking = true;
        st.error = None;
    }
    std::thread::spawn(move || {
        let res = check_for_update(&revoked);
        if let Ok(mut st) = state.lock() {
            st.checking = false;
            match res {
                Ok(outcome) => {
                    if let CheckOutcome::Available(AvailableUpdate {
                        install: Ok(ref pkg),
                        ..
                    }) = outcome
                    {
                        if pkg.role == KeyRole::Recovery {
                            st.revoke_request = pkg
                                .manifest
                                .revoke_keys
                                .iter()
                                .filter(|k| !k.eq_ignore_ascii_case(&pkg.key_hex))
                                .map(|k| k.to_ascii_lowercase())
                                .collect();
                        }
                    }
                    st.outcome = Some(outcome);
                }
                Err(e) => st.error = Some(format!("{e:#}")),
            }
        }
    });
}

pub fn spawn_install(state: Arc<Mutex<UpdateState>>, pkg: SignedPackage) {
    if let Ok(mut st) = state.lock() {
        if st.installing || st.installed_version.is_some() {
            return;
        }
        st.installing = true;
        st.progress = 0.0;
        st.error = None;
    }
    std::thread::spawn(move || {
        let res = download_and_install(&pkg, &state);
        if let Ok(mut st) = state.lock() {
            st.installing = false;
            match res {
                Ok(()) => st.installed_version = Some(pkg.manifest.version.clone()),
                Err(e) => st.error = Some(format!("{e:#}")),
            }
        }
    });
}

fn download_and_install(pkg: &SignedPackage, state: &Arc<Mutex<UpdateState>>) -> Result<()> {
    if let Some(block) = self_install_block() {
        bail!("self-update not possible here ({block:?})");
    }
    let client = http_client(600)?;
    let mut resp = client
        .get(&pkg.zip_url)
        .send()
        .with_context(|| format!("GET {}", pkg.zip_url))?;
    if !resp.status().is_success() {
        bail!("HTTP {} while downloading the update", resp.status());
    }
    let expected = pkg.manifest.size;
    let mut data = Vec::with_capacity(expected as usize);
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = resp.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        if data.len() as u64 > expected {
            bail!("download is larger than the signed size");
        }
        if let Ok(mut st) = state.lock() {
            st.progress = data.len() as f32 / expected as f32;
        }
    }
    if data.len() as u64 != expected {
        bail!("download incomplete ({} of {expected} bytes)", data.len());
    }
    let sha: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if !sha.eq_ignore_ascii_case(pkg.manifest.sha256.trim()) {
        bail!("SHA-256 of the download does not match the signed manifest");
    }

    let exe_bytes = extract_exe(&data)?;
    let current = std::env::current_exe()?;
    let staged = sibling(&current, "new");
    std::fs::write(&staged, &exe_bytes)
        .with_context(|| format!("write {}", staged.display()))?;
    swap_executable(&current, &staged)
}

/// Holt `argus.exe` aus der ZIP und prüft, dass es eine Windows-Programmdatei ist.
fn extract_exe(zip_bytes: &[u8]) -> Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes)).context("update is not a valid ZIP")?;
    let mut entry = archive
        .by_name(PACKAGE_EXE)
        .map_err(|_| anyhow!("{PACKAGE_EXE} not found in the update package"))?;
    if entry.size() > MAX_PACKAGE_BYTES {
        bail!("{PACKAGE_EXE} in the package is implausibly large");
    }
    let mut out = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut out)?;
    if out.len() < 1024 || &out[..2] != b"MZ" {
        bail!("{PACKAGE_EXE} in the package is not a Windows executable");
    }
    Ok(out)
}

fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| PACKAGE_EXE.to_string());
    exe.with_file_name(format!("{name}.{suffix}"))
}

/// Tauscht die laufende Programmdatei gegen die bereitgelegte. Windows erlaubt das Umbenennen
/// einer laufenden .exe; der laufende Prozess bleibt unberührt, die neue Version startet beim
/// nächsten Aufruf. Schlägt ein Schritt fehl, wird der alte Zustand wiederhergestellt.
pub fn swap_executable(current: &Path, staged: &Path) -> Result<()> {
    let old = sibling(current, "old");
    if old.exists() {
        std::fs::remove_file(&old)
            .with_context(|| format!("cannot remove leftover {}", old.display()))?;
    }
    std::fs::rename(current, &old)
        .with_context(|| format!("cannot move {} aside", current.display()))?;
    if let Err(e) = std::fs::rename(staged, current) {
        let _ = std::fs::rename(&old, current);
        return Err(anyhow!(e).context("cannot put the new version in place (rolled back)"));
    }
    Ok(())
}

/// Startet die (neue) Programmdatei; sie wartet, bis dieser Prozess beendet ist. Auch für den
/// Neustart nach einem Profilwechsel.
pub fn restart_into_new_version() -> Result<()> {
    // AppImage: current_exe liegt im eingehängten Abbild, das mit diesem Prozess verschwindet
    let exe = match std::env::var_os("APPIMAGE") {
        Some(p) if cfg!(target_os = "linux") && !p.is_empty() => std::path::PathBuf::from(p),
        _ => std::env::current_exe()?,
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("--wait-pid").arg(std::process::id().to_string());
    // Im Datenordner bleiben (das Arbeitsverzeichnis nach init_data_dir). Der Programmordner wäre
    // im Entwickler-Repo ein anderer Datenordner; für Nutzer bestimmt init_data_dir ihn ohnehin neu.
    match std::env::current_dir() {
        Ok(dir) => {
            cmd.current_dir(dir);
        }
        Err(_) => {
            if let Some(dir) = exe.parent() {
                cmd.current_dir(dir);
            }
        }
    }
    cmd.spawn().context("cannot start the new version")?;
    Ok(())
}

/// Beim Start: Wurde Argus vom Updater neu gestartet, auf das Ende der alten Instanz warten
/// (Konfiguration gespeichert, N.I.N.A.-Port frei), dann die zur Seite gelegte Datei aufräumen.
pub fn on_startup() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pid) = args
        .iter()
        .position(|a| a == "--wait-pid")
        .and_then(|i| args.get(i + 1))
        .and_then(|p| p.parse::<u32>().ok())
    {
        wait_for_process_exit(pid, 20_000);
    }
    if let Ok(exe) = std::env::current_exe() {
        let old = sibling(&exe, "old");
        if old.exists() {
            let _ = std::fs::remove_file(&old);
        }
        let staged = sibling(&exe, "new");
        if staged.exists() {
            let _ = std::fs::remove_file(&staged);
        }
    }
}

#[cfg(windows)]
fn wait_for_process_exit(pid: u32, timeout_ms: u32) {
    use windows::Win32::Foundation::{BOOL, CloseHandle};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, BOOL(0), pid) {
            let _ = WaitForSingleObject(h, timeout_ms);
            let _ = CloseHandle(h);
        }
    }
}

#[cfg(target_os = "linux")]
fn wait_for_process_exit(pid: u32, timeout_ms: u32) {
    // Neustart nach einem Profilwechsel: warten, bis /proc/<pid> verschwindet
    let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
    let start = std::time::Instant::now();
    while proc.exists() && start.elapsed() < Duration::from_millis(u64::from(timeout_ms)) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn wait_for_process_exit(_pid: u32, timeout_ms: u32) {
    // Ohne /proc: kurz warten, bis die alte Instanz Konfiguration und Port freigegeben hat
    std::thread::sleep(Duration::from_millis(u64::from(timeout_ms.min(3000))));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn signed(key: &SigningKey, manifest: &str) -> String {
        format!(
            "{} {}\n",
            hex(key.verifying_key().as_bytes()),
            hex(&key.sign(manifest.as_bytes()).to_bytes())
        )
    }

    fn manifest_json(version: &str, platform: &str) -> String {
        format!(
            r#"{{"schema":1,"product":"argus","version":"{version}","tag":"v{version}-beta","platform":"{platform}","file":"a.zip","size":10,"sha256":"00","revoke_keys":[]}}"#
        )
    }

    #[test]
    fn version_parsing() {
        assert_eq!(parse_version("v0.9.5-beta"), Some((0, 9, 5)));
        assert_eq!(parse_version("1.10.0"), Some((1, 10, 0)));
        assert_eq!(parse_version("v1.2"), None);
        assert_eq!(parse_version("v1.2.3.4"), None);
        assert!(parse_version("v0.10.0").unwrap() > parse_version("v0.9.9").unwrap());
    }

    #[test]
    fn signature_checks() {
        let primary = SigningKey::from_bytes(&[7u8; 32]);
        let recovery = SigningKey::from_bytes(&[9u8; 32]);
        let stranger = SigningKey::from_bytes(&[3u8; 32]);
        let p_hex = hex(primary.verifying_key().as_bytes());
        let r_hex = hex(recovery.verifying_key().as_bytes());
        let trusted = [(KeyRole::Primary, p_hex.as_str()), (KeyRole::Recovery, r_hex.as_str())];
        let m = manifest_json("9.9.9", platform_id());

        let ok = verify_manifest(m.as_bytes(), &signed(&primary, &m), &trusted, &[]).unwrap();
        assert_eq!(ok.role, KeyRole::Primary);
        let rec = verify_manifest(m.as_bytes(), &signed(&recovery, &m), &trusted, &[]).unwrap();
        assert_eq!(rec.role, KeyRole::Recovery);

        // Unbekannter Schlüssel, manipuliertes Manifest, gesperrter Schlüssel, falsche Plattform
        assert!(verify_manifest(m.as_bytes(), &signed(&stranger, &m), &trusted, &[]).is_err());
        let tampered = m.replace("9.9.9", "9.9.8");
        assert!(verify_manifest(tampered.as_bytes(), &signed(&primary, &m), &trusted, &[]).is_err());
        assert!(verify_manifest(m.as_bytes(), &signed(&primary, &m), &trusted, &[p_hex.clone()]).is_err());
        let other = manifest_json("9.9.9", "plan9-mips");
        assert!(verify_manifest(other.as_bytes(), &signed(&primary, &other), &trusted, &[]).is_err());
        // Ohne eingebaute Schlüssel wird nichts akzeptiert
        assert!(verify_manifest(m.as_bytes(), &signed(&primary, &m), &[], &[]).is_err());
    }

    #[test]
    fn swap_and_rollback() {
        let dir = std::env::temp_dir().join(format!("argus_swap_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("argus.exe");
        let staged = dir.join("argus.exe.new");
        std::fs::write(&cur, b"old").unwrap();
        std::fs::write(&staged, b"new").unwrap();
        swap_executable(&cur, &staged).unwrap();
        assert_eq!(std::fs::read(&cur).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("argus.exe.old")).unwrap(), b"old");

        // Fehlende neue Datei: alter Zustand muss wiederhergestellt werden
        let missing = dir.join("does_not_exist.new");
        assert!(swap_executable(&cur, &missing).is_err());
        assert_eq!(std::fs::read(&cur).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Live gegen GitHub (nur manuell: `cargo test --lib live_github_check -- --ignored --nocapture`)
    #[test]
    #[ignore]
    fn live_github_check() {
        let outcome = check_for_update(&[]).expect("GitHub check");
        println!("{outcome:?}");
    }

    #[test]
    fn extract_rejects_non_exe() {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            w.start_file(PACKAGE_EXE, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut w, &[0u8; 2048]).unwrap();
            w.finish().unwrap();
        }
        assert!(extract_exe(buf.get_ref()).is_err());
    }
}
