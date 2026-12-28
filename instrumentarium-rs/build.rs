use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn find_windows_kit_rc() -> Option<PathBuf> {
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let preferred_arch_dir = match target_arch.as_str() {
        "aarch64" => ["arm64", "x64"],
        _ => ["x64", "arm64"],
    };
    let kits_bin = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = fs::read_dir(&kits_bin).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions.reverse();
    for ver_dir in versions {
        for arch_dir in preferred_arch_dir {
            let rc = ver_dir.join(arch_dir).join("rc.exe");
            if rc.is_file() {
                return Some(rc);
            }
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=windows/app.manifest");
    println!("cargo:rerun-if-changed=windows/app.rc");
    println!("cargo:rerun-if-changed=windows/instrumentarium.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let rc_path = PathBuf::from("windows/app.rc");
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_env == "gnu" {
        let res_obj = out_dir.join("app_res.o");
        let windres_candidates = ["x86_64-w64-mingw32-windres", "windres"];
        let mut compiled = false;
        for bin in windres_candidates {
            if let Ok(status) = Command::new(bin)
                .args([
                    "-I",
                    "windows",
                    rc_path.to_str().unwrap(),
                    "-O",
                    "coff",
                    "-o",
                    res_obj.to_str().unwrap(),
                ])
                .status()
            {
                if status.success() {
                    println!("cargo:rustc-link-arg={}", res_obj.display());
                    compiled = true;
                    break;
                }
            }
        }
        if !compiled {
            panic!("Failed to compile windows/app.rc with windres for Windows GNU target");
        }
    } else if target_env == "msvc" {
        let res_file = out_dir.join("app.res");
        let mut rc_candidates: Vec<PathBuf> = vec![PathBuf::from("rc.exe")];
        if let Some(kit_rc) = find_windows_kit_rc() {
            rc_candidates.push(kit_rc);
        }
        let mut compiled = false;
        for rc_bin in rc_candidates {
            if let Ok(status) = Command::new(&rc_bin)
                .args([
                    "/nologo",
                    "/I",
                    "windows",
                    "/fo",
                    res_file.to_str().unwrap(),
                    rc_path.to_str().unwrap(),
                ])
                .status()
            {
                if status.success() {
                    println!("cargo:rustc-link-arg={}", res_file.display());
                    compiled = true;
                    break;
                }
            }
        }
        if !compiled {
            panic!("Failed to compile windows/app.rc with rc.exe for Windows MSVC target");
        }
    }
}
