use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(out) = Command::new("where").arg("rc.exe").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            if let Some(first) = s.lines().next() {
                let p = PathBuf::from(first.trim());
                if p.exists() {
                    return Some(p);
                }
            }
        }
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = fs::read_dir(kits) {
        let mut candidates: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path().join("x64").join("rc.exe"))
            .filter(|p| p.exists())
            .collect();
        candidates.sort();
        if let Some(last) = candidates.pop() {
            return Some(last);
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=resources/app.ico");
    println!("cargo:rerun-if-changed=../src/app.ico");
    println!("cargo:rerun-if-changed=resources/larpcity-liquid-glass.html");
    println!("cargo:rerun-if-changed=resources/AMDFamily17.bin");
    println!("cargo:rerun-if-changed=resources/IntelMSR.bin");
    println!("cargo:rerun-if-changed=resources/RyzenSMU.bin");

    let res_ico = Path::new("resources/app.ico");
    let legacy_ico = Path::new("../src/app.ico");
    let ico = if res_ico.exists() {
        res_ico
    } else if legacy_ico.exists() {
        legacy_ico
    } else {
        return;
    };
    let Some(rc_exe) = find_rc_exe() else {
        return;
    };
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_file = out_dir.join("app.rc");
    let res_file = out_dir.join("app.res");
    let abs_ico = fs::canonicalize(ico).unwrap_or_else(|_| ico.to_path_buf());
    let ico_escaped = abs_ico
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "\\\\");
    let rc_content = format!("1 ICON \"{ico_escaped}\"\n");
    if fs::write(&rc_file, rc_content).is_err() {
        return;
    }
    let status = Command::new(rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status();
    if let Ok(st) = status {
        if st.success() && res_file.exists() {
            println!("cargo:rustc-link-arg={}", res_file.display());
        }
    }
}
