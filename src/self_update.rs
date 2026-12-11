use crate::types::EventCallback;
use crate::version::{
    compare_version_tags, compute_file_sha256, get_string_with_github_mirror,
    stream_download_to_file, strip_markdown_inline, truncate_chars, VersionManager,
    GITHUB_MIRRORS,
};
use regex::Regex;
use serde_json::json;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub const LAUNCHER_REPO: &str = "kxbqn03/larpcity-launcher";
pub const LAUNCHER_VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const MIN_PE_BYTES: u64 = 512 * 1024;

/// Remote release metadata for the launcher binary itself.
#[derive(Debug, Clone, Default)]
pub struct LauncherUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub download_url: String,
    pub expected_sha256: String,
    pub release_url: String,
    pub notes_summary: String,
    pub notes_full: String,
    pub error: Option<String>,
}

/// Silently removes leftover `<exe>.old` left behind by an earlier atomic hot-swap.
pub fn cleanup_old_exe() {
    let Ok(cur) = env::current_exe() else {
        return;
    };
    let old = old_backup_path(&cur);
    if old.exists() {
        let _ = fs::remove_file(old);
    }
}

fn old_backup_path(exe_path: &Path) -> PathBuf {
    exe_path.with_extension("exe.old")
}

/// Checks GitHub Releases (`kxbqn03/larpcity-launcher`) for a newer launcher build.
pub fn check_launcher_update(proxy_setting: &str) -> LauncherUpdateInfo {
    let mut info = LauncherUpdateInfo {
        current_version: LAUNCHER_VERSION.to_string(),
        release_url: format!("https://github.com/{LAUNCHER_REPO}/releases"),
        ..Default::default()
    };

    let api_url = format!("https://api.github.com/repos/{LAUNCHER_REPO}/releases/latest");
    let timeout = Duration::from_secs(15);

    if let Ok(raw_json) = get_string_with_github_mirror(&api_url, proxy_setting, timeout)
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw_json)
        && let Some(tag) = v.get("tag_name").and_then(|t| t.as_str())
        && !tag.trim().is_empty()
        && (tag.trim().starts_with('v') || tag.trim().starts_with('V'))
    {
        info.latest_version = tag.trim().to_string();
        if let Some(html_url) = v.get("html_url").and_then(|u| u.as_str()) {
            info.release_url = html_url.to_string();
        }
        let body = v.get("body").and_then(|b| b.as_str()).unwrap_or("");
        populate_notes(&mut info, body);

        let mut sha_url = String::new();
        if let Some(assets) = v.get("assets").and_then(|a| a.as_array()) {
            for asset in assets {
                let name = asset.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let url = asset
                    .get("browser_download_url")
                    .and_then(|u| u.as_str())
                    .unwrap_or("");
                if name.eq_ignore_ascii_case("LarpCity-Launcher.exe") {
                    info.download_url = url.to_string();
                } else if name.eq_ignore_ascii_case("SHA256SUMS.txt") {
                    sha_url = url.to_string();
                }
            }
        }
        if info.download_url.is_empty() {
            info.download_url = format!(
                "https://github.com/{LAUNCHER_REPO}/releases/download/{}/LarpCity-Launcher.exe",
                info.latest_version
            );
        }
        if !sha_url.is_empty()
            && let Ok(sums) = get_string_with_github_mirror(&sha_url, proxy_setting, timeout)
            && let Some(hash) = extract_launcher_sha256(&sums)
        {
            info.expected_sha256 = hash;
        }
        info.has_update = compare_version_tags(&info.latest_version, LAUNCHER_VERSION).is_gt();
        return info;
    }

    // Fallback: HTML redirect/tag extraction if REST API is rate-limited
    let latest_html_url = format!("https://github.com/{LAUNCHER_REPO}/releases/latest");
    match get_string_with_github_mirror(&latest_html_url, proxy_setting, timeout) {
        Ok(html) => {
            if let Some(tag) = extract_latest_tag_from_html(&html) {
                info.latest_version = tag.clone();
                info.release_url = format!("https://github.com/{LAUNCHER_REPO}/releases/tag/{tag}");
                info.download_url = format!(
                    "https://github.com/{LAUNCHER_REPO}/releases/download/{tag}/LarpCity-Launcher.exe"
                );
                let sums_url = format!(
                    "https://github.com/{LAUNCHER_REPO}/releases/download/{tag}/SHA256SUMS.txt"
                );
                if let Ok(sums) = get_string_with_github_mirror(&sums_url, proxy_setting, timeout)
                    && let Some(hash) = extract_launcher_sha256(&sums)
                {
                    info.expected_sha256 = hash;
                }
                info.has_update =
                    compare_version_tags(&info.latest_version, LAUNCHER_VERSION).is_gt();
            } else {
                info.error = Some("仓库尚未发布 Release 版本".to_string());
            }
        }
        Err(e) => {
            info.error = Some(e);
        }
    }

    info
}

fn extract_latest_tag_from_html(html: &str) -> Option<String> {
    let re = Regex::new(r"/releases/tag/(v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)").ok()?;
    re.captures(html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn populate_notes(info: &mut LauncherUpdateInfo, body: &str) {
    let lines: Vec<String> = body
        .lines()
        .map(strip_markdown_inline)
        .filter(|l| !l.is_empty())
        .take(40)
        .collect();
    info.notes_full = lines.join("\n");
    let joined = lines.iter().take(4).cloned().collect::<Vec<_>>().join("；");
    info.notes_summary = if joined.is_empty() {
        format!(
            "GitHub Releases 自动编译版 {}（含 SHA-256 校验）",
            info.latest_version
        )
    } else {
        truncate_chars(&joined, 128)
    };
}

/// Extracts the uppercase SHA-256 hex digest for `LarpCity-Launcher.exe` from `SHA256SUMS.txt`.
pub fn extract_launcher_sha256(sums_text: &str) -> Option<String> {
    VersionManager::try_extract_sha256_for_file(sums_text, "LarpCity-Launcher.exe")
}

/// Verifies that `path` exists, exceeds minimum PE size (512 KiB), and begins with `"MZ"`.
pub fn validate_pe_exe(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("无法读取下载文件: {e}"))?;
    if !meta.is_file() || meta.len() < MIN_PE_BYTES {
        return Err(format!(
            "下载的可执行文件过小或损坏（{} B）",
            meta.len()
        ));
    }
    let mut f = fs::File::open(path).map_err(|e| format!("无法打开下载文件: {e}"))?;
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic)
        .map_err(|e| format!("读取 PE 文件头失败: {e}"))?;
    if &magic != b"MZ" {
        return Err("下载文件不是有效的 Windows PE 可执行文件（可能命中了镜像错误页）".to_string());
    }
    Ok(())
}

/// Downloads the updated launcher EXE, verifies PE header + SHA-256, swaps atomically, and spawns the new process.
pub fn download_and_apply_launcher_update(
    info: &LauncherUpdateInfo,
    proxy_setting: &str,
    cancel: &AtomicBool,
    emit: Option<&EventCallback>,
) -> Result<PathBuf, String> {
    if info.download_url.trim().is_empty() {
        return Err("缺少启动器下载地址，请先检查更新".to_string());
    }

    let current_exe = env::current_exe().map_err(|e| format!("无法定位当前程序路径: {e}"))?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| "无法获取程序所在目录".to_string())?;
    let new_exe = exe_dir.join("LarpCity-Launcher.new.exe");
    let _ = fs::remove_file(&new_exe);

    let mut candidates: Vec<(String, String)> = vec![(info.download_url.clone(), proxy_setting.to_string())];
    let trimmed = proxy_setting.trim();
    if (trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto"))
        && VersionManager::resolve_proxy("auto").is_some()
    {
        candidates.push((info.download_url.clone(), "direct".to_string()));
    }
    for mirror in GITHUB_MIRRORS {
        candidates.push((format!("{mirror}{}", info.download_url), "direct".to_string()));
    }

    let mut downloaded = false;
    let mut last_err = String::from("下载失败");
    for (url, proxy) in candidates {
        match stream_download_to_file(
            &url,
            &proxy,
            &new_exe,
            "正在下载新版启动器...",
            cancel,
            emit,
        ) {
            Ok(()) => {
                downloaded = true;
                break;
            }
            Err(e) => {
                let _ = fs::remove_file(&new_exe);
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(e);
                }
                last_err = e;
            }
        }
    }
    if !downloaded {
        return Err(last_err);
    }

    if let Err(e) = validate_pe_exe(&new_exe) {
        let _ = fs::remove_file(&new_exe);
        return Err(e);
    }

    if !info.expected_sha256.trim().is_empty() {
        let actual = compute_file_sha256(&new_exe)?;
        if !actual.eq_ignore_ascii_case(info.expected_sha256.trim()) {
            let _ = fs::remove_file(&new_exe);
            return Err(format!(
                "启动器 SHA-256 校验失败：期望 {}，实际 {}",
                info.expected_sha256, actual
            ));
        }
    }

    if let Some(cb) = emit {
        cb(
            "updateProgress",
            json!({
                "percent": 100.0,
                "label": "启动器校验通过，正在无感替换并重启...",
            }),
        );
    }

    let old_exe = old_backup_path(&current_exe);
    if old_exe.exists() {
        let _ = fs::remove_file(&old_exe);
    }
    fs::rename(&current_exe, &old_exe)
        .map_err(|e| format!("重命名旧启动器失败（请确认无权限限制）: {e}"))?;

    if let Err(e) = fs::rename(&new_exe, &current_exe) {
        let _ = fs::rename(&old_exe, &current_exe);
        return Err(format!("写入新版启动器失败（已自动回退旧版）: {e}"));
    }

    let work_dir = env::current_dir().unwrap_or_else(|_| exe_dir.to_path_buf());
    Command::new(&current_exe)
        .current_dir(work_dir)
        .spawn()
        .map_err(|e| format!("新版启动器重启失败（请手动打开 {}）: {e}", current_exe.display()))?;

    Ok(current_exe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn launcher_version_compare_works() {
        assert!(compare_version_tags("v1.4.1", "v1.4.0").is_gt());
        assert!(compare_version_tags("v1.4.0", "v1.4.0").is_eq());
        assert!(compare_version_tags("v2.0.0", "v1.9.9").is_gt());
    }

    #[test]
    fn pe_validation_rejects_html_and_accepts_mz_binary() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = env::temp_dir().join(format!("larp_pe_test_{nonce}"));
        fs::create_dir_all(&tmp_dir).unwrap();

        let bad = tmp_dir.join("bad.exe");
        fs::write(&bad, vec![b'<'; 600 * 1024]).unwrap();
        assert!(validate_pe_exe(&bad).is_err());

        let small = tmp_dir.join("small.exe");
        fs::write(&small, b"MZhello").unwrap();
        assert!(validate_pe_exe(&small).is_err());

        let good = tmp_dir.join("good.exe");
        let mut f = fs::File::create(&good).unwrap();
        f.write_all(b"MZ").unwrap();
        f.write_all(&vec![0u8; 600 * 1024]).unwrap();
        assert!(validate_pe_exe(&good).is_ok());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn sha256sums_extracts_launcher_exe_hash() {
        let sums = "\
AABBCCDDEEFF00112233445566778899AABBCCDDEEFF00112233445566778899  OtherFile.zip
0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF  LarpCity-Launcher.exe
";
        assert_eq!(
            extract_launcher_sha256(sums).as_deref(),
            Some("0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF")
        );
    }
}
