//! argus_sign: Schlüsselerzeugung und Signatur für den Argus-Updater (Ed25519).
//!
//! Befehle:
//!   keygen   --out-dir <Ordner außerhalb jedes Git-Repos> [--rust-out <trusted_keys.rs>]
//!   manifest --version <0.9.5> --tag <v0.9.5-beta> --platform <windows-x64> --file <zip>
//!            --out <json> [--revoke <pubkey-hex>]...
//!   sign     --in <json> --out <sig> [--key-env <VAR> | --key-file <Datei>]
//!   verify   --in <json> --sig <sig> [--pub <pubkey-hex>]
//!
//! Der private Schlüssel wird nie ausgegeben. Die Signatur deckt die exakten Bytes des
//! Manifests ab (Produkt, Version, Plattform, Dateiname, Größe, SHA-256 der ZIP).

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: argus_sign <keygen|manifest|sign|verify> [options] (see source header)";
const DEFAULT_KEY_ENV: &str = "ARGUS_UPDATE_SIGNING_KEY";
const PRIMARY_FILE: &str = "argus_update_primary.key";
const RECOVERY_FILE: &str = "argus_update_recovery.key";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("argus_sign: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or(&[]);
    match args.first().map(String::as_str) {
        Some("keygen") => keygen(rest),
        Some("manifest") => manifest(rest),
        Some("sign") => sign(rest),
        Some("verify") => verify(rest),
        _ => Err(USAGE.into()),
    }
}

// ---------------------------------------------------------------------------
// Argumente & Hex
// ---------------------------------------------------------------------------

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn opt_all(args: &[String], name: &str) -> Vec<String> {
    args.windows(2)
        .filter(|w| w[0] == name)
        .map(|w| w[1].clone())
        .collect()
}

fn req(args: &[String], name: &str) -> Result<String, String> {
    opt(args, name).ok_or_else(|| format!("missing {name}"))
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(s: &str) -> Result<Vec<u8>, String> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return Err("hex string has odd length".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| "invalid hex".to_string()))
        .collect()
}

fn hex32(s: &str) -> Result<[u8; 32], String> {
    from_hex(s)?
        .try_into()
        .map_err(|_| "expected 32 bytes (64 hex characters)".to_string())
}

// ---------------------------------------------------------------------------
// keygen
// ---------------------------------------------------------------------------

/// Liegt `dir` (oder ein Elternordner) in einem Git-Repository?
fn inside_git_repo(dir: &Path) -> bool {
    let abs = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    abs.ancestors().any(|p| p.join(".git").exists())
}

fn new_signing_key() -> Result<SigningKey, String> {
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).map_err(|e| format!("OS random source failed: {e}"))?;
    Ok(SigningKey::from_bytes(&seed))
}

fn keygen(args: &[String]) -> Result<(), String> {
    let out_dir = PathBuf::from(req(args, "--out-dir")?);
    fs::create_dir_all(&out_dir).map_err(|e| format!("create {}: {e}", out_dir.display()))?;
    if inside_git_repo(&out_dir) {
        return Err(format!(
            "{} is inside a git repository. Private keys must never be stored there. Choose a folder outside, e.g. %USERPROFILE%\\ArgusSigningKeys",
            out_dir.display()
        ));
    }
    let primary_path = out_dir.join(PRIMARY_FILE);
    let recovery_path = out_dir.join(RECOVERY_FILE);
    for p in [&primary_path, &recovery_path] {
        if p.exists() {
            return Err(format!("{} already exists, refusing to overwrite", p.display()));
        }
    }

    let primary = new_signing_key()?;
    let recovery = new_signing_key()?;
    fs::write(&primary_path, format!("{}\n", to_hex(&primary.to_bytes())))
        .map_err(|e| format!("write {}: {e}", primary_path.display()))?;
    fs::write(&recovery_path, format!("{}\n", to_hex(&recovery.to_bytes())))
        .map_err(|e| format!("write {}: {e}", recovery_path.display()))?;

    let primary_pub = to_hex(primary.verifying_key().as_bytes());
    let recovery_pub = to_hex(recovery.verifying_key().as_bytes());

    if let Some(rust_out) = opt(args, "--rust-out") {
        let src = format!(
            "//! Vertrauenswürdige öffentliche Update-Schlüssel (Ed25519), erzeugt mit\n\
             //! `tools/argus_sign keygen`. Öffentliche Schlüssel dürfen öffentlich sein: Mit ihnen\n\
             //! lassen sich Signaturen nur prüfen, nicht erzeugen. Die privaten Schlüssel liegen\n\
             //! ausschließlich beim Herausgeber (Primary: GitHub-Secret, Recovery: offline).\n\
             \n\
             use super::KeyRole;\n\
             \n\
             pub const TRUSTED_KEYS: &[(KeyRole, &str)] = &[\n    \
                 (KeyRole::Primary, \"{primary_pub}\"),\n    \
                 (KeyRole::Recovery, \"{recovery_pub}\"),\n\
             ];\n"
        );
        fs::write(&rust_out, src).map_err(|e| format!("write {rust_out}: {e}"))?;
        println!("Wrote public keys to {rust_out}");
    }

    println!("Primary  public key: {primary_pub}");
    println!("Recovery public key: {recovery_pub}");
    println!("Private keys written to:");
    println!("  {}  -> GitHub secret {DEFAULT_KEY_ENV}", primary_path.display());
    println!("  {}  -> keep OFFLINE (USB stick), never upload", recovery_path.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// manifest
// ---------------------------------------------------------------------------

fn manifest(args: &[String]) -> Result<(), String> {
    let version = req(args, "--version")?;
    let tag = req(args, "--tag")?;
    let platform = req(args, "--platform")?;
    let file = PathBuf::from(req(args, "--file")?);
    let out = PathBuf::from(req(args, "--out")?);
    let revoke: Vec<String> = opt_all(args, "--revoke")
        .into_iter()
        .map(|k| k.trim().to_ascii_lowercase())
        .collect();
    for k in &revoke {
        hex32(k)?;
    }
    if version.split('.').count() != 3 || version.split('.').any(|p| p.parse::<u32>().is_err()) {
        return Err(format!("--version must be MAJOR.MINOR.PATCH, got {version}"));
    }

    let bytes = fs::read(&file).map_err(|e| format!("read {}: {e}", file.display()))?;
    let sha = to_hex(&Sha256::digest(&bytes));
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid --file name")?
        .to_string();

    let doc = serde_json::json!({
        "schema": 1,
        "product": "argus",
        "version": version,
        "tag": tag,
        "platform": platform,
        "file": name,
        "size": bytes.len(),
        "sha256": sha,
        "revoke_keys": revoke,
    });
    let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())? + "\n";
    fs::write(&out, text).map_err(|e| format!("write {}: {e}", out.display()))?;
    println!("Manifest {} ({} bytes, sha256 {sha})", out.display(), bytes.len());
    Ok(())
}

// ---------------------------------------------------------------------------
// sign / verify
// ---------------------------------------------------------------------------

fn load_signing_key(args: &[String]) -> Result<SigningKey, String> {
    let raw = if let Some(path) = opt(args, "--key-file") {
        fs::read_to_string(&path).map_err(|e| format!("read key file {path}: {e}"))?
    } else {
        let var = opt(args, "--key-env").unwrap_or_else(|| DEFAULT_KEY_ENV.to_string());
        env::var(&var).map_err(|_| format!("environment variable {var} is not set"))?
    };
    Ok(SigningKey::from_bytes(&hex32(&raw)?))
}

fn sign(args: &[String]) -> Result<(), String> {
    let input = PathBuf::from(req(args, "--in")?);
    let out = PathBuf::from(req(args, "--out")?);
    let key = load_signing_key(args)?;
    let msg = fs::read(&input).map_err(|e| format!("read {}: {e}", input.display()))?;
    let sig = key.sign(&msg);
    let vk = key.verifying_key();
    vk.verify_strict(&msg, &sig)
        .map_err(|_| "self-check of the fresh signature failed".to_string())?;
    let pub_hex = to_hex(vk.as_bytes());
    fs::write(&out, format!("{pub_hex} {}\n", to_hex(&sig.to_bytes())))
        .map_err(|e| format!("write {}: {e}", out.display()))?;
    println!("Signed {} with public key {pub_hex}", input.display());
    Ok(())
}

fn verify(args: &[String]) -> Result<(), String> {
    let input = PathBuf::from(req(args, "--in")?);
    let sig_path = PathBuf::from(req(args, "--sig")?);
    let msg = fs::read(&input).map_err(|e| format!("read {}: {e}", input.display()))?;
    let sig_text = fs::read_to_string(&sig_path).map_err(|e| format!("read {}: {e}", sig_path.display()))?;
    let mut parts = sig_text.split_whitespace();
    let pub_hex = parts.next().ok_or("empty signature file")?.to_ascii_lowercase();
    let sig_hex = parts.next().ok_or("signature missing")?;
    if let Some(expected) = opt(args, "--pub") {
        if expected.trim().to_ascii_lowercase() != pub_hex {
            return Err("signature was made with a different key than --pub".into());
        }
    }
    let vk = VerifyingKey::from_bytes(&hex32(&pub_hex)?).map_err(|_| "invalid public key")?;
    let sig_bytes: [u8; 64] = from_hex(sig_hex)?
        .try_into()
        .map_err(|_| "signature must be 64 bytes")?;
    vk.verify_strict(&msg, &Signature::from_bytes(&sig_bytes))
        .map_err(|_| "SIGNATURE INVALID".to_string())?;
    println!("OK: valid signature by {pub_hex}");
    Ok(())
}
