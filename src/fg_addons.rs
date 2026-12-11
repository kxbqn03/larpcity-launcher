use crate::types::EventCallback;
use crate::version::{
    GITHUB_MIRRORS, VersionManager, get_string_with_github_mirror, stream_download_to_file,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use walkdir::WalkDir;
use zip::ZipArchive;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DITTOSR_LATEST_API: &str = "https://api.github.com/repos/Vancete/DittoSR/releases/latest";
const DITTOSR_FALLBACK_TAG: &str = "v0.7.1";
const DITTOSR_FALLBACK_URL: &str =
    "https://github.com/Vancete/DittoSR/releases/download/v0.7.1/DittoSR.zip";
const OPTISCALER_LATEST_API: &str =
    "https://api.github.com/repos/optiscaler/OptiScaler/releases/latest";
const OPTISCALER_FALLBACK_TAG: &str = "v0.9.5";
const OPTISCALER_FALLBACK_URL: &str =
    "https://github.com/optiscaler/OptiScaler/releases/download/v0.9.5/Optiscaler_0.9.5-final.20261116.7z";

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FgAddonsStatus {
    pub mvfg_ready: bool,
    pub fsr_ready: bool,
    pub dlss_ready: bool,
    pub ditto_installed: bool,
    pub ditto_version: String,
    pub optiscaler_installed: bool,
    pub optiscaler_active: bool,
    pub optiscaler_version: String,
    pub lossless_path: String,
}

fn addons_optiscaler_dir(larp_root: &Path) -> PathBuf {
    larp_root.join("addons").join("optiscaler")
}

fn manifest_path(larp_root: &Path) -> PathBuf {
    addons_optiscaler_dir(larp_root).join("deployed_manifest.json")
}

fn find_first_matching_file<F>(dir: &Path, mut pred: F) -> Option<PathBuf>
where
    F: FnMut(&Path) -> bool,
{
    if !dir.is_dir() {
        return None;
    }
    for entry in WalkDir::new(dir).max_depth(3).into_iter().flatten() {
        let p = entry.path();
        if entry.file_type().is_file() && pred(p) {
            return Some(p.to_path_buf());
        }
    }
    None
}

fn find_lossless_exe(larp_root: &Path, custom_path: &str) -> Option<PathBuf> {
    let trimmed = custom_path.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\Lossless Scaling\LosslessScaling.exe"),
        PathBuf::from(r"C:\Program Files\Steam\steamapps\common\Lossless Scaling\LosslessScaling.exe"),
        PathBuf::from(r"D:\SteamLibrary\steamapps\common\Lossless Scaling\LosslessScaling.exe"),
        PathBuf::from(r"E:\SteamLibrary\steamapps\common\Lossless Scaling\LosslessScaling.exe"),
        PathBuf::from(r"F:\SteamLibrary\steamapps\common\Lossless Scaling\LosslessScaling.exe"),
        larp_root.join("addons").join("lossless").join("LosslessScaling.exe"),
    ];
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("Lossless Scaling").join("LosslessScaling.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Inspect availability of all built-in and optional frame-generation engines.
pub fn probe_fg_addons(larp_root: &Path, custom_lossless: &str) -> FgAddonsStatus {
    let bin = larp_root.join("bin");
    let mvfg_ready = bin.join("larp.exe").is_file();
    let fsr_ready = bin
        .join("fsr")
        .join("amd_fidelityfx_framegeneration_dx12.dll")
        .is_file();
    let dlss_ready = bin.join("dlss").join("nvngx_dlssg.dll").is_file();

    let ditto_dir = bin.join("dittosr");
    let ditto_installed = find_first_matching_file(&ditto_dir, |p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("dll"))
    })
    .is_some();
    let ditto_version = if ditto_installed {
        fs::read_to_string(ditto_dir.join("version.txt"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "installed".to_string())
    } else {
        String::new()
    };

    let opti_dir = addons_optiscaler_dir(larp_root);
    let opti_dll = find_first_matching_file(&opti_dir, |p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("OptiScaler.dll"))
    });
    let optiscaler_installed = opti_dll.is_some() || bin.join("OptiScaler.ini").is_file();
    let optiscaler_active = bin.join("dxgi.dll").is_file()
        && (bin.join("OptiScaler.ini").is_file() || manifest_path(larp_root).is_file());
    let optiscaler_version = if optiscaler_installed {
        fs::read_to_string(opti_dir.join("version.txt"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "installed".to_string())
    } else {
        String::new()
    };

    let lossless_path = find_lossless_exe(larp_root, custom_lossless)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();

    FgAddonsStatus {
        mvfg_ready,
        fsr_ready,
        dlss_ready,
        ditto_installed,
        ditto_version,
        optiscaler_installed,
        optiscaler_active,
        optiscaler_version,
        lossless_path,
    }
}

/// Normalize requested frame generation multiplier according to engine capabilities.
pub fn normalize_fg_multiplier(engine: &str, requested: &str) -> String {
    let eng = engine.trim().to_ascii_lowercase();
    let req = requested.trim().to_ascii_lowercase();
    match eng.as_str() {
        "off" | "external" => "off".to_string(),
        "fsr" | "ditto" => {
            if req == "off" {
                "off".to_string()
            } else {
                "2x".to_string()
            }
        }
        "dlss" => match req.as_str() {
            "2x" | "3x" | "4x" => req,
            _ => "2x".to_string(),
        },
        "mvfg" => match req.as_str() {
            "2x" | "3x" | "4x" | "5x" | "6x" => req,
            _ => "2x".to_string(),
        },
        _ => "2x".to_string(),
    }
}

/// Ensure `<larp_root>/bin/dittosr/dittosr.ini` exists and sets `frame_gen = 1/0` without
/// clobbering unrelated options.
pub fn ensure_dittosr_ini(larp_root: &Path, enable_fg: bool) -> Result<(), String> {
    let dir = larp_root.join("bin").join("dittosr");
    fs::create_dir_all(&dir).map_err(|e| format!("创建 dittosr 目录失败: {e}"))?;
    let ini_path = dir.join("dittosr.ini");
    let fg_val = if enable_fg { "1" } else { "0" };

    if ini_path.is_file() {
        let existing = fs::read_to_string(&ini_path).unwrap_or_default();
        let mut lines: Vec<String> = Vec::new();
        let mut updated = false;
        for line in existing.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("frame_gen")
                && trimmed
                    .split('=')
                    .next()
                    .is_some_and(|k| k.trim().eq_ignore_ascii_case("frame_gen"))
            {
                lines.push(format!("frame_gen = {fg_val}"));
                updated = true;
            } else {
                lines.push(line.to_string());
            }
        }
        if !updated {
            lines.push(format!("frame_gen = {fg_val}"));
        }
        let body = format!("{}\r\n", lines.join("\r\n"));
        fs::write(&ini_path, body.as_bytes()).map_err(|e| format!("写入 dittosr.ini 失败: {e}"))
    } else {
        let body = format!(
            "; Managed by LarpCity-Launcher\r\nframe_gen = {fg_val}\r\nsharpness = 0.3\r\n"
        );
        fs::write(&ini_path, body.as_bytes()).map_err(|e| format!("创建 dittosr.ini 失败: {e}"))
    }
}

fn fetch_latest_github_asset<F>(
    api_url: &str,
    fallback_tag: &str,
    fallback_url: &str,
    proxy: &str,
    mut pick_asset: F,
) -> (String, String)
where
    F: FnMut(&str) -> bool,
{
    if let Ok(raw) = get_string_with_github_mirror(api_url, proxy, Duration::from_secs(12))
        && let Ok(v) = serde_json::from_str::<Value>(&raw)
        && let Some(tag) = v.get("tag_name").and_then(|t| t.as_str())
    {
        if let Some(assets) = v.get("assets").and_then(|a| a.as_array()) {
            for asset in assets {
                let name = asset.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let url = asset
                    .get("browser_download_url")
                    .and_then(|u| u.as_str())
                    .unwrap_or("");
                if !url.is_empty() && pick_asset(name) {
                    return (tag.trim().to_string(), url.to_string());
                }
            }
        }
    }
    (fallback_tag.to_string(), fallback_url.to_string())
}

fn download_with_mirrors_to_file(
    url: &str,
    proxy: &str,
    dest: &Path,
    stage_prefix: &str,
    cancel: &AtomicBool,
    emit: Option<&EventCallback>,
) -> Result<(), String> {
    let mut candidates: Vec<(String, String)> = vec![(url.to_string(), proxy.to_string())];
    let trimmed = proxy.trim();
    if (trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto"))
        && VersionManager::resolve_proxy("auto").is_some()
    {
        candidates.push((url.to_string(), "direct".to_string()));
    }
    for mirror in GITHUB_MIRRORS {
        candidates.push((format!("{mirror}{url}"), "direct".to_string()));
    }

    let mut last_err = String::from("下载失败");
    for (cand_url, cand_proxy) in candidates {
        let _ = fs::remove_file(dest);
        match stream_download_to_file(&cand_url, &cand_proxy, dest, stage_prefix, cancel, emit) {
            Ok(()) => {
                if let Ok(meta) = fs::metadata(dest)
                    && meta.len() >= 1024
                {
                    return Ok(());
                }
                last_err = "下载文件过小或为空".to_string();
            }
            Err(e) => last_err = e,
        }
    }
    let _ = fs::remove_file(dest);
    Err(last_err)
}

fn extract_zip_archive(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let f = File::open(zip_path).map_err(|e| format!("打开 ZIP 失败: {e}"))?;
    let mut archive = ZipArchive::new(f).map_err(|e| format!("无效 ZIP 归档: {e}"))?;
    fs::create_dir_all(dest_dir).map_err(|e| format!("创建目标目录失败: {e}"))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取 ZIP 条目失败: {e}"))?;
        let Some(rel) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let out_path = dest_dir.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|e| format!("创建目录失败: {e}"))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建父目录失败: {e}"))?;
            }
            let mut out = File::create(&out_path).map_err(|e| format!("写入文件失败: {e}"))?;
            std::io::copy(&mut entry, &mut out).map_err(|e| format!("解压写入失败: {e}"))?;
        }
    }
    Ok(())
}

fn flatten_single_subdir(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let items: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    if items.len() != 1 || !items[0].is_dir() {
        return;
    }
    let inner = items[0].clone();
    if let Ok(sub_entries) = fs::read_dir(&inner) {
        for sub in sub_entries.flatten() {
            let src = sub.path();
            let dst = dir.join(sub.file_name());
            if dst.exists() {
                continue;
            }
            let _ = fs::rename(&src, &dst);
        }
    }
    let _ = fs::remove_dir_all(&inner);
}

/// Download and install DittoSR (`Vancete/DittoSR`) into `<larp_root>/bin/dittosr/`.
pub fn install_dittosr(
    larp_root: &Path,
    proxy: &str,
    cancel: &AtomicBool,
    emit: Option<&EventCallback>,
) -> Result<String, String> {
    let (tag, url) = fetch_latest_github_asset(
        DITTOSR_LATEST_API,
        DITTOSR_FALLBACK_TAG,
        DITTOSR_FALLBACK_URL,
        proxy,
        |name| name.to_ascii_lowercase().ends_with(".zip"),
    );

    let tmp_dir = larp_root.join("_update_tmp");
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("创建临时目录失败: {e}"))?;
    let archive_path = tmp_dir.join("dittosr.zip");

    download_with_mirrors_to_file(
        &url,
        proxy,
        &archive_path,
        &format!("正在下载 DittoSR {tag}..."),
        cancel,
        emit,
    )?;

    let stage_dir = tmp_dir.join("dittosr_stage");
    let _ = fs::remove_dir_all(&stage_dir);
    extract_zip_archive(&archive_path, &stage_dir)?;
    flatten_single_subdir(&stage_dir);
    let _ = fs::remove_file(&archive_path);

    let dest_dir = larp_root.join("bin").join("dittosr");
    fs::create_dir_all(&dest_dir).map_err(|e| format!("创建 bin/dittosr 失败: {e}"))?;
    for entry in WalkDir::new(&stage_dir).into_iter().flatten() {
        let p = entry.path();
        let Ok(rel) = p.strip_prefix(&stage_dir) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest_dir.join(rel);
        if entry.file_type().is_dir() {
            let _ = fs::create_dir_all(&target);
        } else {
            if let Some(parent) = target.parent() {
                let _ = fs::create_dir_all(parent);
            }
            fs::copy(p, &target).map_err(|e| format!("部署 DittoSR 文件失败: {e}"))?;
        }
    }
    let _ = fs::remove_dir_all(&stage_dir);
    let _ = fs::write(dest_dir.join("version.txt"), format!("{tag}\r\n").as_bytes());
    ensure_dittosr_ini(larp_root, true)?;

    if let Some(cb) = emit {
        cb(
            "updateProgress",
            json!({ "percent": 100.0, "label": format!("DittoSR {tag} 安装完成") }),
        );
    }
    Ok(tag)
}

/// Download and install OptiScaler (`optiscaler/OptiScaler`) into `<larp_root>/addons/optiscaler/`
/// and activate its proxy into `<larp_root>/bin/`.
pub fn install_optiscaler(
    larp_root: &Path,
    proxy: &str,
    cancel: &AtomicBool,
    emit: Option<&EventCallback>,
) -> Result<String, String> {
    let (tag, url) = fetch_latest_github_asset(
        OPTISCALER_LATEST_API,
        OPTISCALER_FALLBACK_TAG,
        OPTISCALER_FALLBACK_URL,
        proxy,
        |name| {
            let l = name.to_ascii_lowercase();
            (l.ends_with(".7z") || l.ends_with(".zip")) && !l.contains("symbols")
        },
    );

    let is_zip = url.to_ascii_lowercase().ends_with(".zip");
    let tmp_dir = larp_root.join("_update_tmp");
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("创建临时目录失败: {e}"))?;
    let archive_path = tmp_dir.join(if is_zip { "optiscaler.zip" } else { "optiscaler.7z" });

    download_with_mirrors_to_file(
        &url,
        proxy,
        &archive_path,
        &format!("正在下载 OptiScaler {tag}..."),
        cancel,
        emit,
    )?;

    let stage_dir = tmp_dir.join("optiscaler_stage");
    let _ = fs::remove_dir_all(&stage_dir);
    fs::create_dir_all(&stage_dir).map_err(|e| format!("创建暂存目录失败: {e}"))?;

    if is_zip {
        extract_zip_archive(&archive_path, &stage_dir)?;
    } else {
        let out = Command::new("tar.exe")
            .args(["-xf", &archive_path.to_string_lossy(), "-C", &stage_dir.to_string_lossy()])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("调用 tar.exe 解压 OptiScaler 失败: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("tar.exe 解压 OptiScaler 失败: {}", stderr.trim()));
        }
    }
    let _ = fs::remove_file(&archive_path);
    flatten_single_subdir(&stage_dir);

    let dest_dir = addons_optiscaler_dir(larp_root);
    let old_manifest = manifest_path(larp_root);
    let _ = set_optiscaler_active(larp_root, false);
    if dest_dir.exists() {
        let _ = fs::remove_dir_all(&dest_dir);
    }
    let _ = fs::remove_file(old_manifest);
    fs::create_dir_all(&dest_dir).map_err(|e| format!("创建 addons/optiscaler 失败: {e}"))?;

    for entry in WalkDir::new(&stage_dir).into_iter().flatten() {
        let p = entry.path();
        let Ok(rel) = p.strip_prefix(&stage_dir) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest_dir.join(rel);
        if entry.file_type().is_dir() {
            let _ = fs::create_dir_all(&target);
        } else {
            if let Some(parent) = target.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::copy(p, &target);
        }
    }
    let _ = fs::remove_dir_all(&stage_dir);
    let _ = fs::write(dest_dir.join("version.txt"), format!("{tag}\r\n").as_bytes());
    let _ = set_optiscaler_active(larp_root, true)?;

    if let Some(cb) = emit {
        cb(
            "updateProgress",
            json!({ "percent": 100.0, "label": format!("OptiScaler {tag} 已安装并激活") }),
        );
    }
    Ok(tag)
}

fn is_protected_bin_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "larp.exe"
            | "configure.ps1"
            | "launch.ps1"
            | "launch-rx6750gre.ps1"
            | "launch-rtx4060.ps1"
            | "update-from-old-folder.ps1"
            | "msvcp140.dll"
            | "vcruntime140.dll"
            | "vcruntime140_1.dll"
    )
}

/// Enable or disable OptiScaler DLL proxy injection inside `<larp_root>/bin/`.
/// Tracked files are recorded in `deployed_manifest.json` so toggling off removes only OptiScaler files.
pub fn set_optiscaler_active(larp_root: &Path, active: bool) -> Result<String, String> {
    let bin = larp_root.join("bin");
    let opti_dir = addons_optiscaler_dir(larp_root);
    let mpath = manifest_path(larp_root);

    if !active {
        if mpath.is_file() {
            if let Ok(raw) = fs::read_to_string(&mpath)
                && let Ok(list) = serde_json::from_str::<Vec<String>>(&raw)
            {
                for rel in list {
                    if is_protected_bin_entry(&rel) {
                        continue;
                    }
                    let p = bin.join(&rel);
                    if p.is_file() {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
            let _ = fs::remove_file(&mpath);
        }
        for known in ["dxgi.dll", "OptiScaler.ini", "nvngx.ini"] {
            let p = bin.join(known);
            if p.is_file() {
                let _ = fs::remove_file(&p);
            }
        }
        return Ok("已停用 OptiScaler（已清理 bin/ 代理文件）".to_string());
    }

    let opti_dll = find_first_matching_file(&opti_dir, |p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("OptiScaler.dll"))
    })
    .ok_or_else(|| "尚未安装 OptiScaler，请先点击安装 OptiScaler".to_string())?;

    let src_base = opti_dll
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| opti_dir.clone());
    fs::create_dir_all(&bin).map_err(|e| format!("创建 bin 目录失败: {e}"))?;

    let mut deployed: Vec<String> = Vec::new();
    let dxgi_dst = bin.join("dxgi.dll");
    fs::copy(&opti_dll, &dxgi_dst).map_err(|e| format!("部署 OptiScaler dxgi.dll 失败: {e}"))?;
    deployed.push("dxgi.dll".to_string());

    if let Ok(entries) = fs::read_dir(&src_base) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_string();
            let lower = fname.to_ascii_lowercase();
            if lower == "optiscaler.dll" || lower == "version.txt" || lower == "deployed_manifest.json" {
                continue;
            }
            if is_protected_bin_entry(&fname) {
                continue;
            }
            let allowed_ext = lower.ends_with(".ini") || lower.ends_with(".dll") || lower.ends_with(".asi");
            if !allowed_ext || lower.contains("setup") {
                continue;
            }
            let dst = bin.join(&fname);
            if dst.exists() {
                continue;
            }
            if fs::copy(&p, &dst).is_ok() {
                deployed.push(fname);
            }
        }
    }

    fs::create_dir_all(&opti_dir).ok();
    let manifest_json =
        serde_json::to_string_pretty(&deployed).map_err(|e| format!("序列化清单失败: {e}"))?;
    fs::write(&mpath, manifest_json.as_bytes()).map_err(|e| format!("写入清单失败: {e}"))?;

    Ok(format!("OptiScaler 已启用（已注入 {} 项）", deployed.len()))
}

/// Launch installed `LosslessScaling.exe` or open Steam Store page if not found.
pub fn launch_lossless_scaling(larp_root: &Path, custom_path: &str) -> Result<String, String> {
    if let Some(exe) = find_lossless_exe(larp_root, custom_path) {
        Command::new(&exe)
            .current_dir(exe.parent().unwrap_or(larp_root))
            .spawn()
            .map_err(|e| format!("启动 Lossless Scaling 失败: {e}"))?;
        return Ok(format!("已启动小黄鸭 (Lossless Scaling)：{}", exe.display()));
    }
    let url = "https://store.steampowered.com/app/993090/Lossless_Scaling/";
    let _ = Command::new("cmd.exe")
        .args(["/C", "start", "", url])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    Ok("未在本机检测到小黄鸭，请点「定位小黄鸭」手动指定已安装的 LosslessScaling.exe，或从 Steam 正版商店获取".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn normalize_fg_multiplier_respects_engine_limits() {
        assert_eq!(normalize_fg_multiplier("off", "4x"), "off");
        assert_eq!(normalize_fg_multiplier("external", "6x"), "off");
        assert_eq!(normalize_fg_multiplier("fsr", "4x"), "2x");
        assert_eq!(normalize_fg_multiplier("ditto", "6x"), "2x");
        assert_eq!(normalize_fg_multiplier("dlss", "3x"), "3x");
        assert_eq!(normalize_fg_multiplier("dlss", "6x"), "2x");
        assert_eq!(normalize_fg_multiplier("mvfg", "6x"), "6x");
        assert_eq!(normalize_fg_multiplier("mvfg", "invalid"), "2x");
    }

    #[test]
    fn ensure_dittosr_ini_creates_and_updates_preserving_other_keys() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("larp_ditto_test_{nonce}"));
        let dir = root.join("bin").join("dittosr");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("dittosr.ini"), "sharpness = 0.75\r\nframe_gen = 0\r\n").unwrap();

        ensure_dittosr_ini(&root, true).unwrap();
        let text = fs::read_to_string(dir.join("dittosr.ini")).unwrap();
        assert!(text.contains("sharpness = 0.75"));
        assert!(text.contains("frame_gen = 1"));
        assert!(!text.contains("frame_gen = 0"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn optiscaler_deploy_and_manifest_cleanup_preserves_larp_bin() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("larp_opti_test_{nonce}"));
        let bin = root.join("bin");
        let opti = addons_optiscaler_dir(&root);
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&opti).unwrap();

        fs::write(bin.join("larp.exe"), b"MZ_CORE").unwrap();
        fs::write(opti.join("OptiScaler.dll"), b"OPTI_DLL").unwrap();
        fs::write(opti.join("OptiScaler.ini"), b"[Menu]\nShortcutKey=Insert\n").unwrap();

        let msg = set_optiscaler_active(&root, true).unwrap();
        assert!(msg.contains("已启用"));
        assert!(bin.join("dxgi.dll").is_file());
        assert!(bin.join("OptiScaler.ini").is_file());
        assert!(manifest_path(&root).is_file());

        let status = probe_fg_addons(&root, "");
        assert!(status.optiscaler_installed);
        assert!(status.optiscaler_active);

        let off_msg = set_optiscaler_active(&root, false).unwrap();
        assert!(off_msg.contains("已停用"));
        assert!(!bin.join("dxgi.dll").exists());
        assert!(!bin.join("OptiScaler.ini").exists());
        assert!(bin.join("larp.exe").is_file());

        let _ = fs::remove_dir_all(&root);
    }
}
