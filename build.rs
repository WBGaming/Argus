use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/argus.ico");
    println!("cargo:rerun-if-changed=assets/argus.rc");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "macos" {
        link_clang_runtime_macos();
        return;
    }
    if target_os != "windows" {
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let rc_file = manifest_dir.join("assets").join("argus.rc");
    let ico_file = manifest_dir.join("assets").join("argus.ico");
    if !rc_file.exists() || !ico_file.exists() {
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=rc.exe nicht gefunden — Windows .exe-Icon übersprungen");
        return;
    };

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let res_file = out_dir.join("argus.res");

    let status = Command::new(rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();

    match status {
        Ok(s) if s.success() && res_file.exists() => {
            println!("cargo:rustc-link-arg-bin=argus={}", res_file.display());
        }
        _ => {
            println!("cargo:warning=rc.exe konnte argus.rc nicht kompilieren");
        }
    }
}

/// Die vorkompilierte ONNX Runtime (CoreML-Teil, Objective-C `@available`) ruft
/// `___isPlatformVersionAtLeast` aus der Clang-Laufzeit `libclang_rt.osx.a` auf. rustc linkt mit
/// `-nodefaultlibs`, daher fehlt diese Bibliothek sonst ("Undefined symbols for architecture arm64").
fn link_clang_runtime_macos() {
    let resource_dir = Command::new("xcrun")
        .args(["clang", "-print-resource-dir"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .or_else(|| {
            Command::new("clang")
                .arg("-print-resource-dir")
                .output()
                .ok()
                .filter(|o| o.status.success())
        })
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));

    let Some(dir) = resource_dir else {
        println!("cargo:warning=clang nicht gefunden, libclang_rt.osx.a wird nicht gelinkt");
        return;
    };
    let lib = dir.join("lib").join("darwin").join("libclang_rt.osx.a");
    if lib.exists() {
        println!("cargo:rustc-link-arg={}", lib.display());
    } else {
        println!("cargo:warning={} nicht gefunden", lib.display());
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits_root = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(kits_root)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path().join("x64").join("rc.exe")))
        .filter(|p| p.exists())
        .collect();
    candidates.sort();
    candidates.pop()
}
