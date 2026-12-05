use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-env-changed=YY_THUNKS_OBJ");
    println!("cargo:rerun-if-env-changed=VC_LTL_LIB_DIR");
    println!("cargo:rerun-if-env-changed=NOVA_CONSOLE_SUBSYSTEM");
    println!("cargo:rustc-check-cfg=cfg(nova_console_subsystem)");

    let console_mode = matches!(
        env::var("NOVA_CONSOLE_SUBSYSTEM").ok().as_deref(),
        Some("1" | "true" | "TRUE" | "yes")
    );
    if console_mode {
        println!("cargo:rustc-cfg=nova_console_subsystem");
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let manifest_path = manifest_dir.join("app.manifest");

    match target_env.as_str() {
        "msvc" => configure_msvc(&manifest_path, console_mode),
        "gnu" => configure_gnu(&manifest_path),
        _ => {}
    }
}

fn configure_msvc(manifest_path: &Path, console_mode: bool) {
    // 1. Embed app.manifest (Common Controls v6 + Win7-Win11 supportedOS + DPI aware)
    //    for all binaries AND test executables so rfd/TaskDialogIndirect never fails.
    if manifest_path.is_file() {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTINPUT:{}",
            manifest_path.display()
        );
    }

    // 2. Optional VC-LTL5 static/system CRT override (eliminates api-ms-win-crt-* & vcruntime140.dll)
    if let Ok(vc_ltl_dir) = env::var("VC_LTL_LIB_DIR") {
        let dir = vc_ltl_dir.trim();
        if !dir.is_empty() {
            let p = Path::new(dir);
            if p.is_dir() {
                println!("cargo:rustc-link-search=native={}", p.display());
                // Also prepend /LIBPATH so link.exe resolves VC-LTL's ucrt/vcruntime before MSVC SDK.
                println!("cargo:rustc-link-arg=/LIBPATH:{}", p.display());
            } else {
                println!(
                    "cargo:warning=VC_LTL_LIB_DIR is set to '{}' but directory does not exist",
                    p.display()
                );
            }
        }
    }

    // 3. Optional YY-Thunks object injection (thunks std WaitOnAddress/GetSystemTimePreciseAsFileTime/GetHostNameW)
    //    and explicit Windows 7 (6.01) subsystem header version.
    let mut enable_win7_subsystem = false;
    if let Ok(thunks_obj) = env::var("YY_THUNKS_OBJ") {
        let obj = thunks_obj.trim();
        if !obj.is_empty() {
            let p = Path::new(obj);
            if p.is_file() {
                // Apply to binaries and tests so both release exe and integration tests link cleanly.
                println!("cargo:rustc-link-arg={}", p.display());
                enable_win7_subsystem = true;
            } else {
                panic!(
                    "YY_THUNKS_OBJ is set to '{}' but file does not exist",
                    p.display()
                );
            }
        }
    }

    if enable_win7_subsystem {
        // Only apply /SUBSYSTEM:...,6.01 to the main application binary, not libtest harnesses.
        if console_mode {
            println!("cargo:rustc-link-arg-bins=/SUBSYSTEM:CONSOLE,6.01");
        } else {
            println!("cargo:rustc-link-arg-bins=/SUBSYSTEM:WINDOWS,6.01");
            println!("cargo:rustc-link-arg-bins=/ENTRY:mainCRTStartup");
        }
    }
}

fn configure_gnu(manifest_path: &Path) {
    if !manifest_path.is_file() {
        return;
    }
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let rc_path = out_dir.join("nova_lite_manifest.rc");
    let obj_path = out_dir.join("nova_lite_manifest.o");

    // Escape backslashes for windres resource script syntax.
    let escaped = manifest_path.display().to_string().replace('\\', "\\\\");
    let rc_content = format!("1 24 \"{escaped}\"\n");
    if fs::write(&rc_path, rc_content).is_err() {
        return;
    }

    let windres = env::var("WINDRES").unwrap_or_else(|_| "windres".to_string());
    let status = Command::new(&windres)
        .args([
            "-i",
            &rc_path.to_string_lossy(),
            "-o",
            &obj_path.to_string_lossy(),
            "-O",
            "coff",
        ])
        .status();

    match status {
        Ok(s) if s.success() && obj_path.is_file() => {
            println!("cargo:rustc-link-arg-bins={}", obj_path.display());
        }
        _ => {
            println!(
                "cargo:warning=windres unavailable or failed; app.manifest was not embedded for GNU build"
            );
        }
    }
}
