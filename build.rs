//! Embeds the Windows icon and version resource into rhema-desktop.exe.
//! The NSIS installer already brands the shortcuts and Add/Remove entry;
//! this brands the installed executable itself for Explorer, Task Manager
//! and the file properties dialog.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=packaging/windows/rhema-desktop.rc");
    println!("cargo:rerun-if-changed=assets/app-icon.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo"),
    );
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let version = env!("CARGO_PKG_VERSION");
    let quad = version_quad(version);

    let template = fs::read_to_string(manifest_dir.join("packaging/windows/rhema-desktop.rc"))
        .expect("the Windows resource template is readable");
    let rc_text = template
        .replace("@VERSIONQUAD@", &quad)
        .replace("@VERSION@", version);
    let rc_path = out_dir.join("rhema-desktop.rc");
    fs::write(&rc_path, rc_text).expect("the generated Windows resource script is writable");
    fs::copy(
        manifest_dir.join("assets/app-icon.ico"),
        out_dir.join("app-icon.ico"),
    )
    .expect("the Windows icon is readable");

    let target = env::var("TARGET").expect("TARGET is set by Cargo");
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    if target_env == "msvc" {
        let mut candidates = Vec::new();
        if let Some(rc) = env::var_os("RC").filter(|value| !value.is_empty()) {
            candidates.push(rc);
        }
        candidates.push(OsString::from("llvm-rc"));
        candidates.extend(sdk_resource_compilers(&arch));
        candidates.push(OsString::from("rc.exe"));
        candidates.push(OsString::from("rc"));
        let res = compile_msvc(&candidates, &rc_path, &out_dir);
        println!("cargo:rustc-link-arg={}", res.display());
    } else {
        let mut candidates = Vec::new();
        if let Some(windres) = env::var_os("WINDRES").filter(|value| !value.is_empty()) {
            candidates.push(windres);
        }
        candidates.push(OsString::from(format!("{target}-windres")));
        candidates.push(OsString::from(format!("{arch}-w64-mingw32-windres")));
        candidates.push(OsString::from("windres"));
        candidates.push(OsString::from("llvm-windres"));
        let obj = compile_gnu(&candidates, &rc_path, &out_dir);
        println!("cargo:rustc-link-arg={}", obj.display());
    }
}

fn version_quad(version: &str) -> String {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = core.split('.').map(|part| part.parse::<u16>().unwrap_or(0));
    let numbers = [
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    ];
    format!(
        "{},{},{},{}",
        numbers[0], numbers[1], numbers[2], numbers[3]
    )
}

fn compile_gnu(candidates: &[OsString], rc: &Path, out_dir: &Path) -> PathBuf {
    let obj = out_dir.join("rhema-desktop.res.o");
    let mut failures = Vec::new();
    for compiler in candidates {
        match Command::new(compiler)
            .arg("--input")
            .arg(rc)
            .arg("--output")
            .arg(&obj)
            .arg("--output-format=coff")
            .current_dir(out_dir)
            .output()
        {
            Ok(output) if output.status.success() => return obj,
            Ok(output) => failures.push(format!(
                "{}: {}",
                compiler.to_string_lossy(),
                String::from_utf8_lossy(&output.stderr).trim()
            )),
            Err(err) => failures.push(format!("{}: {err}", compiler.to_string_lossy())),
        }
    }
    panic!(
        "could not compile the Windows resource with windres:\n{}",
        failures.join("\n")
    );
}

fn sdk_resource_compilers(arch: &str) -> Vec<OsString> {
    let arch_dir = match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        "arm" => "arm",
        _ => return Vec::new(),
    };
    let mut roots = Vec::new();
    if let Some(dir) = env::var_os("WindowsSdkVerBinPath") {
        roots.push(PathBuf::from(dir));
    }
    if let Some(dir) = env::var_os("WindowsSdkDir") {
        let base = PathBuf::from(dir);
        if let Some(version) = env::var_os("WindowsSDKVersion") {
            let version = version.to_string_lossy();
            roots.push(base.join("bin").join(version.trim_end_matches('\\')));
        }
        roots.push(base.join("bin"));
    }
    if let Some(dir) = env::var_os("ProgramFiles(x86)") {
        roots.push(
            PathBuf::from(dir)
                .join("Windows Kits")
                .join("10")
                .join("bin"),
        );
    }

    let mut found = Vec::new();
    for root in roots {
        let direct = root.join(arch_dir).join("rc.exe");
        if direct.is_file() {
            found.push(direct.into_os_string());
        }
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        let mut versions = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect::<Vec<_>>();
        versions.sort();
        versions.reverse();
        for version in versions {
            let candidate = version.join(arch_dir).join("rc.exe");
            if candidate.is_file() {
                found.push(candidate.into_os_string());
                break;
            }
        }
    }
    found
}

fn compile_msvc(candidates: &[OsString], rc: &Path, out_dir: &Path) -> PathBuf {
    let res = out_dir.join("rhema-desktop.res");
    let mut failures = Vec::new();
    for compiler in candidates {
        let llvm = compiler.to_string_lossy().contains("llvm-rc");
        let out_flag = if llvm { "/FO" } else { "/fo" };
        match Command::new(compiler)
            .arg(out_flag)
            .arg(&res)
            .arg(rc)
            .current_dir(out_dir)
            .output()
        {
            Ok(output) if output.status.success() => return res,
            Ok(output) => failures.push(format!(
                "{}: {}",
                compiler.to_string_lossy(),
                String::from_utf8_lossy(&output.stderr).trim()
            )),
            Err(err) => failures.push(format!("{}: {err}", compiler.to_string_lossy())),
        }
    }
    panic!(
        "could not compile the Windows resource with rc:\n{}",
        failures.join("\n")
    );
}
