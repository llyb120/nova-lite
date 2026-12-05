use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-env-changed=YY_THUNKS_OBJ");
    println!("cargo:rerun-if-env-changed=VC_LTL_LIB_DIR");
    println!("cargo:rerun-if-env-changed=NOVA_CONSOLE_SUBSYSTEM");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-env-changed=NOVA_BUILD_SHA");
    println!("cargo:rerun-if-env-changed=NOVA_BUILD_TIME");
    println!("cargo:rustc-check-cfg=cfg(nova_console_subsystem)");

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    emit_build_metadata(&manifest_dir);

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
    let manifest_path = manifest_dir.join("app.manifest");

    match target_env.as_str() {
        "msvc" => configure_msvc(&manifest_path, console_mode),
        "gnu" => configure_gnu(&manifest_path),
        _ => {}
    }
}

fn emit_build_metadata(manifest_dir: &Path) {
    let git_head = manifest_dir.join("..").join(".git").join("HEAD");
    if git_head.is_file() {
        println!("cargo:rerun-if-changed={}", git_head.display());
    }

    let build_sha = env::var("NOVA_BUILD_SHA")
        .ok()
        .or_else(|| env::var("GITHUB_SHA").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(manifest_dir)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "dev".to_string());

    let build_time = env::var("NOVA_BUILD_TIME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(utc_iso8601_now);

    println!("cargo:rustc-env=NOVA_BUILD_SHA={build_sha}");
    println!("cargo:rustc-env=NOVA_BUILD_TIME={build_time}");
}

/// Format current UTC timestamp as ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`) with zero external crates.
fn utc_iso8601_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil_from_days algorithm (exact proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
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
