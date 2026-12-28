use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=windows/app.manifest");
    println!("cargo:rerun-if-changed=windows/app.rc");
    println!("cargo:rerun-if-changed=windows/instrumentarium.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let res_obj = out_dir.join("app_res.o");
    let rc_path = PathBuf::from("windows/app.rc");

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" {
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
    }
}
