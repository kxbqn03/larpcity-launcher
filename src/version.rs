use crate::types::{
    EventCallback, ReleaseAssetInfo, ReleaseDetail, ReleaseSummary, RuntimeLibsStatus,
    SnapshotInfo, UpdateChannel,
};
use chrono::Local;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use walkdir::WalkDir;
use zip::ZipArchive;

const PRIMARY_RELEASES_API_URL: &str =
    "https://git.larpcity.xyz/api/v1/repos/larpcity/larp/releases?limit=30";
const PRIMARY_RELEASE_BY_TAG_API_PREFIX: &str =
    "https://git.larpcity.xyz/api/v1/repos/larpcity/larp/releases/tags/";
const PRIMARY_TAGS_API_URL: &str =
    "https://git.larpcity.xyz/api/v1/repos/larpcity/larp/tags?limit=60";
const PRIMARY_RELEASES_URL: &str = "https://git.larpcity.xyz/larpcity/larp/releases";
const PRIMARY_RELEASE_TAG_PREFIX: &str = "https://git.larpcity.xyz/larpcity/larp/releases/tag/";
const PRIMARY_DOWNLOAD_PREFIX: &str = "https://git.larpcity.xyz/larpcity/larp/releases/download/";
const GITHUB_RELEASES_URL: &str = "https://github.com/larpcity/larp/releases";
pub(crate) const GITHUB_MIRRORS: [&str; 2] = ["https://ghfast.top/", "https://gh-proxy.com/"];
const AUTO_PROXY_PORTS: [u16; 4] = [7890, 7897, 10809, 10808];

const PROTECTED_TOP_DIRS: &[&str] = &[
    "data",
    "cache",
    "logs",
    "backups",
    "save-backups",
    "versions",
    "src",
    "_update_tmp",
    "_pub",
    "_pub_unified",
    "_pub_lg",
    "mods",
    "addons",
    "sixm-server",
    "sixm-src",
    "assets",
    ".git",
    "rust-launcher",
    "pack",
    "amd-sdk",
    "nvidia-sdk",
    "scripts",
    "target",
    "x64",
    "content",
    "common",
    "update",
    "docs",
];

const PROTECTED_TOP_FILES: &[&str] = &[
    "game-dir.txt",
    "options.ini",
    "controls.ini",
    "user.ps1",
    "user.env",
    "larpcity-ui-config.json",
    "rx6750gre-ui-config.json",
    "rtx4060-ui-config.json",
    "larpcity-liquid-glass.html",
    "file_preview.mp4",
    "translation-cache.json",
    "LarpCity-Launcher.exe",
    "RX6750GRE-Launcher.exe",
    "RTX4060-Launcher.exe",
    "1-Fix-NVIDIA-ShaderHeap-1024MB-Admin.cmd",
    "README-RTX4060.txt",
    "game_scarlett_master.exe",
    "larpcity-launcher.log",
    "larpcity-launcher.log.old",
];

const PROTECTED_BIN_FILES: &[&str] = &["launch-rx6750gre.ps1", "launch-rtx4060.ps1"];
const CLEAN_SYNC_BIN_SUBDIRS: &[&str] = &["shader-replace", "dlss", "fsr", "D3D12"];

/// Metadata read from `BUILD.txt` and `bin/larp.exe` in a Larp installation root.
#[derive(Debug, Clone, Default)]
pub struct BuildInfo {
    pub version_tag: String,
    pub commit: String,
    pub exe_sha256: String,
}

/// Manages version checking, downloads, snapshots, and lossless updates for LarpCity.
#[derive(Debug, Clone)]
pub struct VersionManager {
    larp_root: PathBuf,
    versions_dir: PathBuf,
    tmp_dir: PathBuf,
    channel: UpdateChannel,
}

impl VersionManager {
    /// Creates a new `VersionManager` bound to `larp_root` and `channel`.
    pub fn new(larp_root: &Path, channel: UpdateChannel) -> Self {
        Self {
            larp_root: larp_root.to_path_buf(),
            versions_dir: larp_root.join("versions"),
            tmp_dir: larp_root.join("_update_tmp"),
            channel,
        }
    }

    /// Returns the active update channel.
    pub fn channel(&self) -> UpdateChannel {
        self.channel
    }

    /// Updates the active update channel.
    pub fn set_channel(&mut self, channel: UpdateChannel) {
        self.channel = channel;
    }

    /// Returns the display name of the active update channel (`"AMD"` or `"NVIDIA"`).
    pub fn channel_name(&self) -> &'static str {
        self.channel.name()
    }

    /// Returns the Larp root path.
    pub fn larp_root(&self) -> &Path {
        &self.larp_root
    }

    /// Returns the snapshots directory (`<larp_root>/versions`).
    pub fn versions_dir(&self) -> &Path {
        &self.versions_dir
    }

    /// Checks whether `bin\D3D12`, `bin\dlss`, `bin\fsr` and `bin\SDL3.dll` are present.
    pub fn runtime_libs_status(&self) -> RuntimeLibsStatus {
        check_runtime_libs_status(&self.larp_root, self.channel)
    }

    /// Resolves a proxy URL from explicit settings, Windows Internet Settings, environment
    /// variables, or local proxy port probing (`127.0.0.1:{7890,7897,10809,10808}`).
    pub fn resolve_proxy(setting: &str) -> Option<String> {
        let trimmed = setting.trim();
        let s = if trimmed.is_empty() { "auto" } else { trimmed };

        if s.eq_ignore_ascii_case("direct") {
            return None;
        }
        if !s.eq_ignore_ascii_case("auto") {
            return Some(normalize_proxy_url(s));
        }

        let (reg_enabled, reg_server) = read_windows_registry_proxy();
        if reg_enabled && !reg_server.is_empty() {
            return Some(normalize_proxy_url(&reg_server));
        }

        for env_name in ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"] {
            if let Ok(val) = std::env::var(env_name) {
                let v = val.trim();
                if !v.is_empty() {
                    return Some(normalize_proxy_url(v));
                }
            }
        }

        if !reg_server.is_empty() && is_proxy_endpoint_alive(&reg_server) {
            return Some(normalize_proxy_url(&reg_server));
        }

        for port in AUTO_PROXY_PORTS {
            let candidate = format!("127.0.0.1:{port}");
            if is_proxy_endpoint_alive(&candidate) {
                return Some(format!("http://{candidate}"));
            }
        }

        None
    }

    /// Returns a human-readable Chinese description of the resolved proxy state.
    pub fn resolve_proxy_description(setting: &str) -> String {
        let trimmed = setting.trim();
        if trimmed.eq_ignore_ascii_case("direct") {
            return "直连（不使用代理）".to_string();
        }
        Self::resolve_proxy(setting).unwrap_or_else(|| "系统默认代理/直连".to_string())
    }

    /// Fetches available releases for the configured channel prioritizing the official
    /// `git.larpcity.xyz` Forgejo repository, falling back to `github.com/larpcity/larp`.
    pub fn fetch_releases(
        &self,
        include_prerelease: bool,
        proxy_setting: &str,
    ) -> Result<Vec<ReleaseSummary>, String> {
        let current_tag = read_current_build_info(&self.larp_root).version_tag;
        let mut seen: HashSet<String> = HashSet::new();
        let mut candidates: Vec<ReleaseSummary> = Vec::new();
        let mut any_source_ok = false;
        let mut last_err: Option<String> = None;

        // Source 1 (Primary): Forgejo Releases API
        match get_string_with_github_mirror(
            PRIMARY_RELEASES_API_URL,
            proxy_setting,
            Duration::from_secs(12),
        ) {
            Ok(json_str) => {
                if self.collect_releases_from_api_json(
                    &json_str,
                    include_prerelease,
                    &mut seen,
                    &mut candidates,
                ) {
                    any_source_ok = true;
                }
            }
            Err(e) => last_err = Some(e),
        }

        // Source 2 (Primary): Forgejo Releases HTML
        if candidates.is_empty() {
            match get_string_with_github_mirror(
                PRIMARY_RELEASES_URL,
                proxy_setting,
                Duration::from_secs(12),
            ) {
                Ok(html) => {
                    any_source_ok = true;
                    let re = Regex::new(r#"/larpcity/larp/releases/tag/([^"'<>\s?#]+)"#).unwrap();
                    self.collect_releases_from_html_links(
                        &html,
                        &re,
                        include_prerelease,
                        &mut seen,
                        &mut candidates,
                    );
                }
                Err(e) => last_err = Some(e),
            }
        }

        // Source 3 (Primary): Forgejo Tags API
        if candidates.is_empty() {
            match get_string_with_github_mirror(
                PRIMARY_TAGS_API_URL,
                proxy_setting,
                Duration::from_secs(12),
            ) {
                Ok(tags_json) => {
                    if self.collect_tags_from_api_json(
                        &tags_json,
                        include_prerelease,
                        &mut seen,
                        &mut candidates,
                    ) {
                        any_source_ok = true;
                    }
                }
                Err(e) => last_err = Some(e),
            }
        }

        // Source 4 (Fallback): GitHub Releases API
        if candidates.is_empty() {
            match get_string_with_github_mirror(
                "https://api.github.com/repos/larpcity/larp/releases?per_page=30",
                proxy_setting,
                Duration::from_secs(12),
            ) {
                Ok(json_str) => {
                    if self.collect_releases_from_api_json(
                        &json_str,
                        include_prerelease,
                        &mut seen,
                        &mut candidates,
                    ) {
                        any_source_ok = true;
                    }
                }
                Err(e) => last_err = Some(e),
            }
        }

        // Source 5 (Fallback): GitHub Releases HTML
        if candidates.is_empty() {
            match get_string_with_github_mirror(
                GITHUB_RELEASES_URL,
                proxy_setting,
                Duration::from_secs(12),
            ) {
                Ok(html) => {
                    any_source_ok = true;
                    let re = Regex::new(r#"/larpcity/larp/releases/tag/([^"'<>\s?#]+)"#).unwrap();
                    self.collect_releases_from_html_links(
                        &html,
                        &re,
                        include_prerelease,
                        &mut seen,
                        &mut candidates,
                    );
                }
                Err(e) => last_err = Some(e),
            }
        }

        // Source 6 (Fallback): GitHub Tags API + HTML /tags
        if candidates.is_empty() {
            let mut tags_api_ok = false;
            match get_string_with_github_mirror(
                "https://api.github.com/repos/larpcity/larp/tags?per_page=60",
                proxy_setting,
                Duration::from_secs(12),
            ) {
                Ok(tags_json) => {
                    if self.collect_tags_from_api_json(
                        &tags_json,
                        include_prerelease,
                        &mut seen,
                        &mut candidates,
                    ) {
                        any_source_ok = true;
                        tags_api_ok = true;
                    }
                }
                Err(e) => last_err = Some(e),
            }

            if !tags_api_ok || candidates.is_empty() {
                match get_string_with_github_mirror(
                    "https://github.com/larpcity/larp/tags",
                    proxy_setting,
                    Duration::from_secs(15),
                ) {
                    Ok(tags_html) => {
                        any_source_ok = true;
                        let re = Regex::new(
                            r#"/larpcity/larp/(?:releases/tag|tree)/([^"'<>\s?#]+)"#,
                        )
                        .unwrap();
                        self.collect_releases_from_html_links(
                            &tags_html,
                            &re,
                            include_prerelease,
                            &mut seen,
                            &mut candidates,
                        );
                    }
                    Err(e) => last_err = Some(e),
                }
            }
        }

        if candidates.is_empty() && !any_source_ok {
            return Err(last_err
                .unwrap_or_else(|| "无法连接官方仓库 (git.larpcity.xyz / GitHub) 获取版本列表".to_string()));
        }

        candidates.sort_by(|a, b| compare_version_tags(&b.tag, &a.tag));
        candidates.truncate(15);

        for (i, item) in candidates.iter_mut().enumerate() {
            let is_latest = i == 0;
            let is_current = item.tag.eq_ignore_ascii_case(&current_tag);
            item.label = format_release_label(&item.tag, is_latest, is_current, item.is_prerelease);
        }

        Ok(candidates)
    }

    fn collect_releases_from_api_json(
        &self,
        json_str: &str,
        include_prerelease: bool,
        seen: &mut HashSet<String>,
        candidates: &mut Vec<ReleaseSummary>,
    ) -> bool {
        let Ok(Value::Array(items)) = serde_json::from_str::<Value>(json_str) else {
            return false;
        };
        for item in items {
            if item.get("draft").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let tag = item
                .get("tag_name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(tag)
                .to_string();
            let pre = item.get("prerelease").and_then(Value::as_bool);
            let body = item
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let assets = parse_api_assets(&item);
            self.push_release_candidate(
                seen,
                candidates,
                include_prerelease,
                tag,
                pre,
                name,
                body,
                assets,
            );
        }
        true
    }

    fn collect_tags_from_api_json(
        &self,
        tags_json: &str,
        include_prerelease: bool,
        seen: &mut HashSet<String>,
        candidates: &mut Vec<ReleaseSummary>,
    ) -> bool {
        let Ok(Value::Array(items)) = serde_json::from_str::<Value>(tags_json) else {
            return false;
        };
        for item in items {
            let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
            self.push_release_candidate(
                seen,
                candidates,
                include_prerelease,
                name,
                None,
                name.to_string(),
                String::new(),
                Vec::new(),
            );
        }
        true
    }

    fn collect_releases_from_html_links(
        &self,
        html: &str,
        re: &Regex,
        include_prerelease: bool,
        seen: &mut HashSet<String>,
        candidates: &mut Vec<ReleaseSummary>,
    ) {
        for cap in re.captures_iter(html) {
            if let Some(m) = cap.get(1) {
                let tag = m.as_str().to_string();
                self.push_release_candidate(
                    seen,
                    candidates,
                    include_prerelease,
                    &tag,
                    None,
                    tag.clone(),
                    String::new(),
                    Vec::new(),
                );
            }
        }
    }

    /// Fetches release assets, notes, cache impact, and expected SHA-256 for `tag`,
    /// trying the official Forgejo repository first and falling back to GitHub.
    pub fn fetch_release_detail(
        &self,
        tag: &str,
        proxy_setting: &str,
    ) -> Result<ReleaseDetail, String> {
        let mut detail = ReleaseDetail {
            tag: tag.to_string(),
            cache_impact: "未知（请查看更新说明）".to_string(),
            ..Default::default()
        };
        let mut assets: Vec<ReleaseAssetInfo> = Vec::new();
        let mut clean_lines: Vec<String> = Vec::new();

        let encoded_tag = encode_uri_component(tag);

        // Step 1 (Primary): Forgejo Release-by-tag API
        let forgejo_api_url = format!("{PRIMARY_RELEASE_BY_TAG_API_PREFIX}{encoded_tag}");
        if let Ok(api_json) =
            get_string_with_github_mirror(&forgejo_api_url, proxy_setting, Duration::from_secs(12))
            && let Ok(root) = serde_json::from_str::<Value>(&api_json)
        {
            assets = parse_api_assets(&root);
            if let Some(body) = root.get("body").and_then(Value::as_str) {
                clean_lines = normalize_lines(body);
            }
        }

        // Step 2 (Primary): Forgejo Tag HTML fallback
        if assets.is_empty() || clean_lines.is_empty() {
            let forgejo_page_url = format!("{PRIMARY_RELEASE_TAG_PREFIX}{encoded_tag}");
            if let Ok(page_html) = get_string_with_github_mirror(
                &forgejo_page_url,
                proxy_setting,
                Duration::from_secs(15),
            ) {
                if assets.is_empty() {
                    extract_download_assets_from_html(
                        &page_html,
                        tag,
                        &encoded_tag,
                        PRIMARY_DOWNLOAD_PREFIX,
                        &mut assets,
                    );
                }
                if clean_lines.is_empty() {
                    clean_lines = extract_markdown_text_lines(&page_html);
                }
            }
        }

        // Step 3 (Fallback): GitHub Release-by-tag API + expanded_assets/tag HTML
        if assets.is_empty() || clean_lines.is_empty() {
            let gh_api_url =
                format!("https://api.github.com/repos/larpcity/larp/releases/tags/{encoded_tag}");
            if let Ok(api_json) =
                get_string_with_github_mirror(&gh_api_url, proxy_setting, Duration::from_secs(12))
                && let Ok(root) = serde_json::from_str::<Value>(&api_json)
            {
                if assets.is_empty() {
                    assets = parse_api_assets(&root);
                }
                if clean_lines.is_empty()
                    && let Some(body) = root.get("body").and_then(Value::as_str)
                {
                    clean_lines = normalize_lines(body);
                }
            }
        }

        if assets.is_empty() || clean_lines.is_empty() {
            let exp_url = format!(
                "https://github.com/larpcity/larp/releases/expanded_assets/{encoded_tag}"
            );
            let page_url = format!("https://github.com/larpcity/larp/releases/tag/{encoded_tag}");

            let (exp_res, page_res) = std::thread::scope(|s| {
                let h1 = s.spawn(|| {
                    get_string_with_github_mirror(&exp_url, proxy_setting, Duration::from_secs(15))
                });
                let h2 = s.spawn(|| {
                    get_string_with_github_mirror(&page_url, proxy_setting, Duration::from_secs(15))
                });
                (
                    h1.join().unwrap_or_else(|_| Err("线程异常".into())),
                    h2.join().unwrap_or_else(|_| Err("线程异常".into())),
                )
            });

            if assets.is_empty() {
                let exp_html = exp_res?;
                extract_download_assets_from_html(
                    &exp_html,
                    tag,
                    &encoded_tag,
                    "https://github.com/larpcity/larp/releases/download/",
                    &mut assets,
                );
            }

            if clean_lines.is_empty()
                && let Ok(page_html) = page_res
            {
                clean_lines = extract_markdown_text_lines(&page_html);
            }
        }

        let prefer_full = self.runtime_libs_status().needs_full_package;
        let (pref_name, pref_url, _) = pick_preferred_asset(&assets, prefer_full);
        detail.preferred_asset = pref_name;
        detail.preferred_url = pref_url;

        let cleaned_lines: Vec<String> = clean_lines
            .iter()
            .map(|l| strip_markdown_inline(l))
            .filter(|l| !l.is_empty())
            .collect();

        let summary_candidate = cleaned_lines
            .iter()
            .find(|l| contains_ascii_ci(l, "TL;DR") || contains_ascii_ci(l, "New in rc") || contains_ascii_ci(l, "Startup crash"))
            .or_else(|| cleaned_lines.iter().find(|l| !contains_ascii_ci(l, "Official builds") && !l.starts_with("LarpCity ")))
            .or_else(|| cleaned_lines.first())
            .cloned()
            .unwrap_or_default();
        detail.notes_summary = truncate_chars(&summary_candidate, 128);

        let full_lines: Vec<&str> = cleaned_lines.iter().take(60).map(String::as_str).collect();
        detail.notes_full = full_lines.join("\n");

        if let Some(cache_line) = cleaned_lines
            .iter()
            .find(|l| contains_ascii_ci(l, "Shader cache impact"))
        {
            detail.cache_impact = truncate_chars(cache_line, 110);
            let none_re = Regex::new(r"(?i)\bNONE\b").unwrap();
            detail.is_cache_none = none_re.is_match(cache_line);
        }

        if !detail.preferred_asset.is_empty() {
            let joined = clean_lines.join("\n");
            let mut sha = Self::try_extract_sha256_for_file(&joined, &detail.preferred_asset);
            if sha.is_none()
                && let Some(sha_asset) = assets.iter().find(|a| {
                    contains_ascii_ci(&a.name, "sha256") && ends_with_ascii_ci(&a.name, ".txt")
                })
                && let Ok(sha_txt) = get_string_with_github_mirror(
                    &sha_asset.url,
                    proxy_setting,
                    Duration::from_secs(15),
                )
            {
                sha = Self::try_extract_sha256_for_file(&sha_txt, &detail.preferred_asset);
            }
            if let Some(s) = sha {
                detail.expected_sha = s;
            }
        }

        Ok(detail)
    }

    /// Extracts a 64-hex SHA-256 hash matching `filename` strictly line-by-line so
    /// `FULL.zip` never collides with `UPDATE.zip`.
    pub fn try_extract_sha256_for_file(text: &str, filename: &str) -> Option<String> {
        if text.trim().is_empty() || filename.trim().is_empty() {
            return None;
        }
        let esc = regex::escape(filename);
        let sum_pat = format!(r"(?i)^\s*([A-Fa-f0-9]{{64}})[ \t]+\*?{esc}(?:$|\s)");
        let inline_pat = format!(r"(?i)(?:^|\s|`){esc}(?:`|[: \t|\-])+\`?([A-Fa-f0-9]{{64}})\b");
        let sum_re = Regex::new(&sum_pat).ok()?;
        let inline_re = Regex::new(&inline_pat).ok()?;

        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || !contains_ascii_ci(line, filename) {
                continue;
            }
            if let Some(cap) = sum_re.captures(line)
                && let Some(m) = cap.get(1)
            {
                return Some(m.as_str().to_ascii_uppercase());
            }
            if let Some(cap) = inline_re.captures(line)
                && let Some(m) = cap.get(1)
            {
                return Some(m.as_str().to_ascii_uppercase());
            }
        }
        None
    }

    /// Runs built-in self-checks for protected path lists and SHA-256 extraction.
    pub fn run_sha_self_check() -> bool {
        const H1: &str = "EB418AAACE1BD9C9B9ED25CD9A9465422B657FFC5D06D4134A32D69D6D3804A8";
        const H2: &str = "719B798AB20010E1EBFDEBB7470962D215EE1D2BF15016A155F549CA9CC6519E";
        let notes = format!(
            "larp-v1.3.1-amd-rc.3-windows-amd-FULL.zip     {H1}\nlarp-v1.3.1-amd-rc.3-windows-amd-UPDATE.zip   {H2}\n"
        );
        let sums = format!(
            "{H1}  larp-v1.3.1-amd-rc.3-windows-amd-FULL.zip\r\n{H2}  larp-v1.3.1-amd-rc.3-windows-amd-UPDATE.zip\r\n"
        );
        is_protected_top_dir("sixm-src")
            && is_protected_top_dir("assets")
            && is_protected_top_dir("rust-launcher")
            && is_protected_top_file("larpcity-liquid-glass.html")
            && is_protected_top_file("user.ps1")
            && Self::try_extract_sha256_for_file(
                &notes,
                "larp-v1.3.1-amd-rc.3-windows-amd-UPDATE.zip",
            )
            .as_deref()
                == Some(H2)
            && Self::try_extract_sha256_for_file(
                &sums,
                "larp-v1.3.1-amd-rc.3-windows-amd-UPDATE.zip",
            )
            .as_deref()
                == Some(H2)
            && Self::try_extract_sha256_for_file(
                &notes,
                "larp-v1.3.1-amd-rc.3-windows-amd-FULL.zip",
            )
            .as_deref()
                == Some(H1)
            && Self::try_extract_sha256_for_file(
                &sums,
                "larp-v1.3.1-amd-rc.3-windows-amd-FULL.zip",
            )
            .as_deref()
                == Some(H1)
    }

    /// Lists local version snapshots in `<larp_root>/versions`, sorted newest-first.
    pub fn list_local_snapshots(&self) -> Vec<SnapshotInfo> {
        let mut items: Vec<(SnapshotInfo, bool)> = Vec::new();
        let Ok(entries) = fs::read_dir(&self.versions_dir) else {
            return Vec::new();
        };
        let cur = read_current_build_info(&self.larp_root);

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let folder = entry.file_name().to_string_lossy().to_string();
            let meta_file = path.join("snapshot.txt");

            let mut version_tag = folder.clone();
            let mut commit = String::new();
            let mut exe_sha = String::new();
            let mut created_at = dir_created_at_string(&path);

            if meta_file.is_file() {
                if let Ok(content) = fs::read_to_string(&meta_file) {
                    for line in content.lines() {
                        if let Some((k, v)) = line.split_once('=') {
                            let k = k.trim();
                            let v = v.trim();
                            match k {
                                "VersionTag" => version_tag = v.to_string(),
                                "Commit" => commit = v.to_string(),
                                "LarpExeSha256" => exe_sha = v.to_string(),
                                "CreatedAt" => created_at = v.to_string(),
                                _ => {}
                            }
                        }
                    }
                }
            } else {
                let snap_info = read_current_build_info(&path);
                version_tag = snap_info.version_tag;
                commit = snap_info.commit;
                exe_sha = snap_info.exe_sha256;
            }

            let is_active = (!cur.exe_sha256.is_empty()
                && exe_sha.eq_ignore_ascii_case(&cur.exe_sha256))
                || version_tag.eq_ignore_ascii_case(&cur.version_tag);
            let label = format_snapshot_label(
                &version_tag,
                is_active,
                &commit,
                &exe_sha,
                &created_at,
            );
            items.push((
                SnapshotInfo {
                    folder,
                    label,
                    version: version_tag,
                    created_at,
                },
                is_active,
            ));
        }

        items.sort_by(|a, b| compare_version_tags(&b.0.version, &a.0.version));
        items.into_iter().map(|(s, _)| s).collect()
    }

    /// Creates a local runtime snapshot under `<larp_root>/versions/<sanitized_tag>`
    /// protecting user data, cache, logs, saves, and config files.
    pub fn create_local_snapshot(&self, tag: &str) -> Result<SnapshotInfo, String> {
        let info = read_current_build_info(&self.larp_root);
        let version_tag = if !tag.trim().is_empty() {
            tag.trim().to_string()
        } else {
            info.version_tag.clone()
        };

        if version_tag.is_empty() || version_tag == "未知版本" {
            return Err("未在 BUILD.txt 识别到有效版本号，无法创建快照。".to_string());
        }

        let folder = sanitize_tag_folder_name(&version_tag);
        if !is_safe_single_component(&folder) {
            return Err(format!("无效快照目录名称: {folder}"));
        }
        let dest_dir = self.versions_dir.join(&folder);
        if dest_dir.exists() {
            clear_readonly_recursive(&dest_dir);
            let _ = fs::remove_dir_all(&dest_dir);
        }
        fs::create_dir_all(&dest_dir)
            .map_err(|e| format!("创建快照目录失败 ({}): {e}", dest_dir.display()))?;

        copy_larp_snapshot_only(&self.larp_root, &dest_dir)?;

        let created_at = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let meta = format!(
            "VersionTag={version_tag}\r\nCommit={}\r\nLarpExeSha256={}\r\nCreatedAt={created_at}\r\n",
            info.commit, info.exe_sha256
        );
        fs::write(dest_dir.join("snapshot.txt"), meta.as_bytes())
            .map_err(|e| format!("写入 snapshot.txt 失败: {e}"))?;

        let label = format_snapshot_label(
            &version_tag,
            true,
            &info.commit,
            &info.exe_sha256,
            &created_at,
        );
        Ok(SnapshotInfo {
            folder,
            label,
            version: version_tag,
            created_at,
        })
    }

    /// Downloads `tag`'s preferred ZIP asset with cancelable progress events, verifies
    /// SHA-256 & ZIP header, backs up the current version, and installs losslessly.
    pub fn install_release(
        &self,
        tag: &str,
        proxy_setting: &str,
        cancel: &AtomicBool,
        emit: Option<&EventCallback>,
    ) -> Result<String, String> {
        if is_larp_running() {
            return Err("检测到 larp.exe 正在运行，请先停止游戏后再更新或切换版本。".to_string());
        }
        if cancel.load(AtomicOrdering::Relaxed) {
            emit_progress(emit, 0.0, "已取消更新");
            return Err("已取消下载更新".to_string());
        }

        emit_progress(
            emit,
            0.0,
            &format!("正在拉取 {tag} 下载地址与校验和..."),
        );
        let detail = self.fetch_release_detail(tag, proxy_setting)?;
        if detail.preferred_url.is_empty() {
            return Err(format!("版本 {tag} 未找到可下载附件"));
        }

        let asset_name = if detail.preferred_asset.is_empty() {
            format!("{}.zip", sanitize_tag_folder_name(tag))
        } else {
            detail.preferred_asset.clone()
        };
        let zip_dest = self.tmp_dir.join(&asset_name);

        self.download_asset(&detail.preferred_url, &zip_dest, proxy_setting, cancel, emit)?;
        self.install_zip_internal(&zip_dest, &detail.expected_sha, emit)
    }

    /// Streams `url` to `dest_zip_path` with direct/mirror fallbacks, cancellation support,
    /// and `"updateProgress"` emissions.
    pub fn download_asset(
        &self,
        url: &str,
        dest_zip_path: &Path,
        proxy_setting: &str,
        cancel: &AtomicBool,
        emit: Option<&EventCallback>,
    ) -> Result<PathBuf, String> {
        if let Some(parent) = dest_zip_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建临时下载目录失败: {e}"))?;
        }
        if dest_zip_path.exists() {
            let _ = clear_readonly(dest_zip_path);
            let _ = fs::remove_file(dest_zip_path);
        }

        let mut attempts: Vec<(String, String)> =
            vec![(url.to_string(), proxy_setting.to_string())];
        let trimmed_proxy = proxy_setting.trim();
        if (trimmed_proxy.is_empty() || trimmed_proxy.eq_ignore_ascii_case("auto"))
            && Self::resolve_proxy("auto").is_some()
        {
            attempts.push((url.to_string(), "direct".to_string()));
        }
        if starts_with_ascii_ci(url, "https://github.com/")
            || starts_with_ascii_ci(url, "https://raw.githubusercontent.com/")
        {
            for mirror in GITHUB_MIRRORS {
                attempts.push((format!("{mirror}{url}"), "direct".to_string()));
            }
        }

        let mut last_err: Option<String> = None;
        for (try_url, try_proxy) in attempts {
            if cancel.load(AtomicOrdering::Relaxed) {
                emit_progress(emit, 0.0, "已取消更新");
                return Err("已取消下载更新".to_string());
            }

            let stage_prefix = if try_url == url {
                "正在下载更新包..."
            } else {
                "免VPN镜像下载中..."
            };

            match stream_download_to_file(
                &try_url,
                &try_proxy,
                dest_zip_path,
                stage_prefix,
                cancel,
                emit,
            ) {
                Ok(()) => {
                    if ends_with_ascii_ci(&dest_zip_path.to_string_lossy(), ".zip")
                        && !is_valid_zip_file(dest_zip_path)
                    {
                        let _ = fs::remove_file(dest_zip_path);
                        last_err = Some(format!(
                            "下载内容并非有效 ZIP（可能为镜像校验/拦截页）：{try_url}"
                        ));
                        continue;
                    }
                    return Ok(dest_zip_path.to_path_buf());
                }
                Err(e) => {
                    let _ = fs::remove_file(dest_zip_path);
                    if cancel.load(AtomicOrdering::Relaxed) {
                        emit_progress(emit, 0.0, "已取消更新");
                        return Err("已取消下载更新".to_string());
                    }
                    last_err = Some(e);
                }
            }
        }

        let err_msg = last_err.unwrap_or_else(|| format!("下载失败：{url}"));
        emit_progress(emit, 0.0, &format!("更新失败：{err_msg}"));
        Err(err_msg)
    }

    /// Rolls back to a local snapshot folder under `<larp_root>/versions/<folder>`.
    pub fn rollback_snapshot(&self, folder: &str) -> Result<SnapshotInfo, String> {
        if is_larp_running() {
            return Err("检测到 larp.exe 正在运行，请先停止游戏后再切换版本。".to_string());
        }
        if !is_safe_single_component(folder) {
            return Err(format!("非法的快照目录名：{folder}"));
        }

        let snap_dir = self.versions_dir.join(folder);
        if !snap_dir.is_dir() || !snap_dir.join("bin").join("larp.exe").is_file() {
            return Err(format!(
                "快照目录缺失或缺少 bin\\larp.exe：{}",
                snap_dir.display()
            ));
        }

        let cur = read_current_build_info(&self.larp_root);
        if self.larp_root.join("bin").join("larp.exe").is_file()
            && !cur.version_tag.is_empty()
            && cur.version_tag != "未知版本"
        {
            self.create_local_snapshot(&cur.version_tag)?;
        }

        copy_runtime_tree(&snap_dir, &self.larp_root)?;

        self.list_local_snapshots()
            .into_iter()
            .find(|s| s.folder.eq_ignore_ascii_case(folder))
            .ok_or_else(|| "回滚已完成，但未能读取快照信息".to_string())
    }

    /// Deletes a non-active snapshot folder under `<larp_root>/versions`.
    pub fn delete_snapshot(&self, folder: &str) -> Result<(), String> {
        if !is_safe_single_component(folder) {
            return Err(format!("非法的快照目录名：{folder}"));
        }
        let cur = read_current_build_info(&self.larp_root);
        let snap_dir = self.versions_dir.join(folder);
        if !snap_dir.is_dir() {
            return Ok(());
        }
        let snap_info = read_current_build_info(&snap_dir);
        let is_active = (!cur.exe_sha256.is_empty()
            && snap_info.exe_sha256.eq_ignore_ascii_case(&cur.exe_sha256))
            || snap_info.version_tag.eq_ignore_ascii_case(&cur.version_tag);
        if is_active {
            return Err("无法删除当前正在使用的版本快照。".to_string());
        }
        clear_readonly_recursive(&snap_dir);
        fs::remove_dir_all(&snap_dir).map_err(|e| format!("删除快照失败: {e}"))
    }

    /// Installs an update or full package from a local `.zip` file.
    pub fn import_local_zip(
        &self,
        zip_path: &Path,
        expected_sha256: Option<&str>,
        emit: Option<&EventCallback>,
    ) -> Result<String, String> {
        self.install_zip_internal(zip_path, expected_sha256.unwrap_or(""), emit)
    }

    fn install_zip_internal(
        &self,
        zip_path: &Path,
        expected_sha256: &str,
        emit: Option<&EventCallback>,
    ) -> Result<String, String> {
        if is_larp_running() {
            return Err("检测到 larp.exe 正在运行，请先停止游戏后再更新或切换版本。".to_string());
        }
        if !zip_path.is_file() {
            return Err(format!("找不到安装包文件: {}", zip_path.display()));
        }

        let expected = expected_sha256.trim();
        if !expected.is_empty() {
            emit_progress(emit, 100.0, "正在校验 SHA-256...");
            let actual = compute_file_sha256(zip_path)?;
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(format!(
                    "SHA-256 校验失败！\n期望：{expected}\n实际：{actual}"
                ));
            }
        }

        emit_progress(emit, 100.0, "正在自动快照备份当前版本...");
        if self.larp_root.join("bin").join("larp.exe").is_file() {
            let cur = read_current_build_info(&self.larp_root);
            if !cur.version_tag.is_empty() && cur.version_tag != "未知版本" {
                self.create_local_snapshot(&cur.version_tag)?;
            }
        }

        let extract_dir = self.tmp_dir.join("extract");
        if extract_dir.exists() {
            clear_readonly_recursive(&extract_dir);
            fs::remove_dir_all(&extract_dir)
                .map_err(|e| format!("清理旧解压临时目录失败: {e}"))?;
        }
        fs::create_dir_all(&extract_dir).map_err(|e| format!("创建解压目录失败: {e}"))?;

        emit_progress(emit, 100.0, "正在解压并校验包结构...");
        extract_zip_safely(zip_path, &extract_dir)?;

        let mut source_root = extract_dir.clone();
        let nested_larp = extract_dir.join("Larp");
        if nested_larp.is_dir() && nested_larp.join("bin").join("larp.exe").is_file() {
            source_root = nested_larp;
        }

        if !source_root.join("bin").join("larp.exe").is_file() {
            return Err("压缩包内未找到 bin\\larp.exe，已中止覆盖以保护当前目录。".to_string());
        }

        let new_info = read_current_build_info(&source_root);
        let is_amd_pkg = contains_ascii_ci(&new_info.version_tag, "-amd");
        let is_arc_pkg = contains_ascii_ci(&new_info.version_tag, "-arc");
        match self.channel {
            UpdateChannel::Amd if !is_amd_pkg => {
                return Err(format!(
                    "当前为 AMD 通道，但该更新包版本为 {}，已拦截以防错装！",
                    new_info.version_tag
                ));
            }
            UpdateChannel::IntelArc if !is_arc_pkg => {
                return Err(format!(
                    "当前为 Intel Arc 通道，但该更新包版本为 {}，已拦截以防错装！",
                    new_info.version_tag
                ));
            }
            UpdateChannel::Nvidia if is_amd_pkg || is_arc_pkg => {
                return Err(format!(
                    "当前为 NVIDIA 通道，但该更新包为非 N 卡版本 ({})，已拦截以防错装！",
                    new_info.version_tag
                ));
            }
            _ => {}
        }

        emit_progress(
            emit,
            100.0,
            &format!("正在无损覆盖运行库 ({})...", new_info.version_tag),
        );
        copy_runtime_tree(&source_root, &self.larp_root)?;

        emit_progress(emit, 100.0, "正在记录新版本快照...");
        if !new_info.version_tag.is_empty() && new_info.version_tag != "未知版本" {
            self.create_local_snapshot(&new_info.version_tag)?;
        }

        if self.tmp_dir.exists() {
            clear_readonly_recursive(&self.tmp_dir);
            let _ = fs::remove_dir_all(&self.tmp_dir);
        }

        emit_progress(
            emit,
            100.0,
            &format!("已无损更新至 {}", new_info.version_tag),
        );
        Ok(new_info.version_tag)
    }

    fn is_tag_for_channel(&self, tag: &str, include_prerelease: bool) -> bool {
        let semver_re = Regex::new(r"(?i)^v\d{1,2}\.\d+\.\d+").unwrap();
        if !semver_re.is_match(tag) {
            return false;
        }
        let test_re = Regex::new(r"(?i)-test\d*$").unwrap();
        if contains_ascii_ci(tag, "-linux") || test_re.is_match(tag) {
            return false;
        }

        let has_amd = contains_ascii_ci(tag, "-amd");
        let has_arc = contains_ascii_ci(tag, "-arc");
        let has_rc = contains_ascii_ci(tag, "-rc");
        match self.channel {
            UpdateChannel::Amd => has_amd && !has_arc && (include_prerelease || !has_rc),
            UpdateChannel::IntelArc => has_arc && (include_prerelease || !has_rc),
            UpdateChannel::Nvidia => !has_amd && !has_arc && (include_prerelease || !has_rc),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_release_candidate(
        &self,
        seen: &mut HashSet<String>,
        candidates: &mut Vec<ReleaseSummary>,
        include_prerelease: bool,
        raw_tag: &str,
        api_pre: Option<bool>,
        name: String,
        body: String,
        assets: Vec<ReleaseAssetInfo>,
    ) {
        let tag = html_decode(raw_tag).trim().to_string();
        if tag.is_empty() || !self.is_tag_for_channel(&tag, include_prerelease) {
            return;
        }
        let key = tag.to_ascii_lowercase();
        if !seen.insert(key) {
            return;
        }
        let is_prerelease = api_pre.unwrap_or_else(|| contains_ascii_ci(&tag, "-rc"));
        let prefer_full = self.runtime_libs_status().needs_full_package;
        let (preferred_asset, preferred_url, _) = pick_preferred_asset(&assets, prefer_full);
        let expected_sha256 = if !preferred_asset.is_empty() && !body.is_empty() {
            Self::try_extract_sha256_for_file(&body, &preferred_asset).unwrap_or_default()
        } else {
            String::new()
        };
        candidates.push(ReleaseSummary {
            tag,
            name,
            label: String::new(),
            is_prerelease,
            body,
            preferred_asset,
            preferred_url,
            expected_sha256,
            assets,
        });
    }
}

/// Reads `BUILD.txt` and `bin/larp.exe` SHA-256 from `larp_root`.
pub fn read_current_build_info(larp_root: &Path) -> BuildInfo {
    let mut info = BuildInfo {
        version_tag: "未知版本".to_string(),
        commit: String::new(),
        exe_sha256: String::new(),
    };

    let build_file = larp_root.join("BUILD.txt");
    if let Ok(content) = fs::read_to_string(&build_file) {
        let ver_re = Regex::new(r"(?i)LarpCity\s+(v[^\s]+)").unwrap();
        let mut lines = content.lines();
        if let Some(first) = lines.next()
            && let Some(cap) = ver_re.captures(first.trim())
            && let Some(m) = cap.get(1)
        {
            info.version_tag = m.as_str().to_string();
        }
        for line in content.lines() {
            let trimmed = line.trim_start();
            if starts_with_ascii_ci(trimmed, "Commit:") {
                let c = trimmed["Commit:".len()..].trim();
                info.commit = c.chars().take(8).collect();
                break;
            }
        }
    }

    let exe_path = larp_root.join("bin").join("larp.exe");
    if exe_path.is_file()
        && let Ok(sha) = compute_file_sha256(&exe_path)
    {
        info.exe_sha256 = sha;
    }

    info
}

/// Computes the uppercase hexadecimal SHA-256 digest of a file.
pub fn compute_file_sha256(file_path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(file_path)
        .map_err(|e| format!("打开文件校验 SHA-256 失败 ({}): {e}", file_path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取文件校验 SHA-256 失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02X}")).collect())
}

/// Compares two semantic version tags (`v1.3.1-amd-rc.3` vs `v1.3.1`).
/// Stable releases (`rc == i32::MAX`) sort higher than RC releases of the same version.
pub fn compare_version_tags(a: &str, b: &str) -> Ordering {
    let pa = parse_tag(a);
    let pb = parse_tag(b);
    pa.cmp(&pb)
}

/// Replaces Windows-invalid filename characters in a tag with `'_'`.
pub fn sanitize_tag_folder_name(tag: &str) -> String {
    tag.chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (c as u32) < 32
            {
                '_'
            } else {
                c
            }
        })
        .collect()
}

fn parse_tag(tag: &str) -> (i32, i32, i32, i32, i32) {
    if tag.trim().is_empty() {
        return (0, 0, 0, 0, 0);
    }
    let re = Regex::new(r"(?i)v?(\d+)\.(\d+)\.(\d+)(?:-(?:amd|arc)(?:\.(\d+))?)?(?:-rc\.(\d+))?")
        .unwrap();
    let Some(cap) = re.captures(tag) else {
        return (0, 0, 0, 0, 0);
    };
    let maj = cap.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let min = cap.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let pat = cap.get(3).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let amd_rev = cap.get(4).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
    let rc = cap
        .get(5)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(i32::MAX);
    (maj, min, pat, amd_rev, rc)
}

fn build_http_agent(proxy_setting: &str, timeout: Duration) -> Result<Agent, String> {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::WebPki)
        .build();

    let mut builder = Agent::config_builder()
        .tls_config(tls)
        .user_agent("LarpLauncher-Updater/1.0")
        .timeout_global(Some(timeout));

    let resolved_proxy = VersionManager::resolve_proxy(proxy_setting);
    if let Some(proxy_url) = resolved_proxy {
        let proxy = ureq::Proxy::new(&proxy_url)
            .map_err(|e| format!("代理地址无效 ({proxy_url}): {e}"))?;
        builder = builder.proxy(Some(proxy));
    } else {
        builder = builder.proxy(None);
    }

    Ok(builder.build().into())
}

pub(crate) fn get_string_with_github_mirror(
    url: &str,
    proxy_setting: &str,
    timeout: Duration,
) -> Result<String, String> {
    let mut try_proxies: Vec<String> = vec![proxy_setting.to_string()];
    let trimmed = proxy_setting.trim();
    if (trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto"))
        && VersionManager::resolve_proxy("auto").is_some()
    {
        try_proxies.push("direct".to_string());
    }

    let mut last_err: Option<String> = None;
    for p in try_proxies {
        let agent = match build_http_agent(&p, timeout) {
            Ok(a) => a,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        let mut req = agent.get(url);
        if starts_with_ascii_ci(url, "https://api.github.com/") {
            req = req.header("Accept", "application/vnd.github+json");
        }
        match req.call() {
            Ok(mut resp) => match resp.body_mut().read_to_string() {
                Ok(s) => return Ok(s),
                Err(e) => last_err = Some(format!("读取响应失败: {e}")),
            },
            Err(e) => last_err = Some(format!("请求失败 ({url}): {e}")),
        }
    }

    if should_use_github_mirror(url) {
        for mirror in GITHUB_MIRRORS {
            let mirror_url = format!("{mirror}{url}");
            if let Ok(agent) = build_http_agent("direct", timeout) {
                match agent.get(&mirror_url).call() {
                    Ok(mut resp) => match resp.body_mut().read_to_string() {
                        Ok(s) => return Ok(s),
                        Err(e) => last_err = Some(format!("读取镜像响应失败: {e}")),
                    },
                    Err(e) => last_err = Some(format!("镜像请求失败 ({mirror_url}): {e}")),
                }
            }
        }
    }

    Err(last_err.unwrap_or_else(|| format!("无法请求 {url}")))
}

pub(crate) fn stream_download_to_file(
    url: &str,
    proxy_setting: &str,
    dest_zip_path: &Path,
    stage_prefix: &str,
    cancel: &AtomicBool,
    emit: Option<&EventCallback>,
) -> Result<(), String> {
    let agent = build_http_agent(proxy_setting, Duration::from_secs(15 * 60))?;
    let mut resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("下载请求失败 ({url}): {e}"))?;

    let total: i64 = resp
        .headers()
        .get("Content-Length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(-1);

    let mut file = fs::File::create(dest_zip_path)
        .map_err(|e| format!("创建目标文件失败 ({}): {e}", dest_zip_path.display()))?;
    let mut reader = resp.body_mut().as_reader();
    let mut buf = vec![0u8; 65536];
    let mut downloaded: i64 = 0;
    let started = Instant::now();
    let mut last_report = Instant::now();

    loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            return Err("已取消下载更新".to_string());
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("下载流读取失败: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入更新包失败: {e}"))?;
        downloaded += n as i64;

        let finished = total > 0 && downloaded >= total;
        if last_report.elapsed() >= Duration::from_millis(120) || finished {
            last_report = Instant::now();
            let secs = started.elapsed().as_secs_f64().max(0.05);
            let mbps = (downloaded as f64 / (1024.0 * 1024.0)) / secs;
            let pct = if total > 0 {
                ((downloaded as f64) * 100.0 / (total as f64)).min(100.0)
            } else {
                0.0
            };
            let label = if mbps > 0.05 {
                format!("{stage_prefix} ({mbps:.1} MB/s)")
            } else {
                stage_prefix.to_string()
            };
            emit_progress(emit, pct, &label);
        }
    }

    file.flush().map_err(|e| format!("刷新下载文件失败: {e}"))?;
    Ok(())
}

fn emit_progress(emit: Option<&EventCallback>, percent: f64, label: &str) {
    if let Some(cb) = emit {
        cb(
            "updateProgress",
            json!({
                "percent": percent,
                "label": label,
            }),
        );
    }
}

fn is_valid_zip_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() < 1024 {
        return false;
    }
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut hdr = [0u8; 2];
    f.read_exact(&mut hdr).is_ok() && hdr == [0x50, 0x4B]
}

fn extract_zip_safely(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path)
        .map_err(|e| format!("打开 ZIP 失败 ({}): {e}", zip_path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("解析 ZIP 失败: {e}"))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取 ZIP 条目失败: {e}"))?;
        let Some(rel_path) = entry.enclosed_name() else {
            return Err(format!("检测到不安全的 ZIP 路径: {}", entry.name()));
        };
        let out_path = dest_dir.join(rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("创建解压目录失败 ({}): {e}", out_path.display()))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("创建解压父目录失败: {e}"))?;
            }
            if out_path.exists() {
                clear_readonly(&out_path);
            }
            let mut out_file = fs::File::create(&out_path)
                .map_err(|e| format!("创建解压文件失败 ({}): {e}", out_path.display()))?;
            std::io::copy(&mut entry, &mut out_file)
                .map_err(|e| format!("解压文件写入失败 ({}): {e}", out_path.display()))?;
        }
    }
    Ok(())
}

fn copy_runtime_tree(src_root: &Path, dst_root: &Path) -> Result<(), String> {
    fs::create_dir_all(dst_root)
        .map_err(|e| format!("创建目标目录失败 ({}): {e}", dst_root.display()))?;

    let entries = fs::read_dir(src_root)
        .map_err(|e| format!("读取源目录失败 ({}): {e}", src_root.display()))?;

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();

        if path.is_file() {
            if is_protected_top_file(&name) || name.eq_ignore_ascii_case("snapshot.txt") {
                continue;
            }
            copy_file_overwrite(&path, &dst_root.join(&name))?;
        } else if path.is_dir() {
            if is_protected_top_dir(&name) {
                continue;
            }
            if name.eq_ignore_ascii_case("bin") {
                let dst_bin = dst_root.join("bin");
                fs::create_dir_all(&dst_bin)
                    .map_err(|e| format!("创建 bin 目录失败: {e}"))?;
                let bin_entries = fs::read_dir(&path)
                    .map_err(|e| format!("读取 bin 目录失败: {e}"))?;
                for be in bin_entries.flatten() {
                    let bpath = be.path();
                    let bname = be.file_name().to_string_lossy().to_string();
                    if bpath.is_file() {
                        if is_protected_bin_file(&bname) {
                            continue;
                        }
                        copy_file_overwrite(&bpath, &dst_bin.join(&bname))?;
                    } else if bpath.is_dir() {
                        if bname.eq_ignore_ascii_case("mods") {
                            continue;
                        }
                        let dst_sub = dst_bin.join(&bname);
                        if is_clean_sync_bin_subdir(&bname) && dst_sub.exists() {
                            clear_readonly_recursive(&dst_sub);
                            fs::remove_dir_all(&dst_sub)
                                .map_err(|e| format!("清理旧目录失败 ({}): {e}", dst_sub.display()))?;
                        }
                        copy_all_recursive(&bpath, &dst_sub)?;
                    }
                }
            } else {
                copy_all_recursive(&path, &dst_root.join(&name))?;
            }
        }
    }
    Ok(())
}

/// Copies only LarpCity runtime files (`bin/` excluding `bin/mods/` and protected scripts,
/// plus small top-level LarpCity text/script files) for local version snapshots.
/// Never copies unrelated game root directories such as `pack/`, `target/`, `amd-sdk/`, or large binaries.
fn copy_larp_snapshot_only(src_root: &Path, dst_root: &Path) -> Result<(), String> {
    const MAX_SNAPSHOT_TOP_FILE_BYTES: u64 = 2 * 1024 * 1024;
    const ALLOWED_TOP_EXTS: &[&str] = &["txt", "md", "cmd", "bat", "ps1", "ini", "env"];

    fs::create_dir_all(dst_root)
        .map_err(|e| format!("创建目标目录失败 ({}): {e}", dst_root.display()))?;

    let src_bin = src_root.join("bin");
    if src_bin.is_dir() {
        let dst_bin = dst_root.join("bin");
        fs::create_dir_all(&dst_bin)
            .map_err(|e| format!("创建 bin 目录失败: {e}"))?;
        let bin_entries = fs::read_dir(&src_bin)
            .map_err(|e| format!("读取 bin 目录失败: {e}"))?;
        for be in bin_entries.flatten() {
            let bpath = be.path();
            let bname = be.file_name().to_string_lossy().to_string();
            let bname_lower = bname.to_ascii_lowercase();
            if bpath.is_file() {
                if is_protected_bin_file(&bname)
                    || bname_lower.ends_with(".log")
                    || bname_lower.ends_with(".log.old")
                {
                    continue;
                }
                copy_file_overwrite(&bpath, &dst_bin.join(&bname))?;
            } else if bpath.is_dir() {
                if bname.eq_ignore_ascii_case("mods") {
                    continue;
                }
                copy_all_recursive(&bpath, &dst_bin.join(&bname))?;
            }
        }
    }

    let entries = fs::read_dir(src_root)
        .map_err(|e| format!("读取源目录失败 ({}): {e}", src_root.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let name_lower = name.to_ascii_lowercase();
        if is_protected_top_file(&name)
            || name.eq_ignore_ascii_case("snapshot.txt")
            || name_lower.ends_with(".log")
            || name_lower.ends_with(".log.old")
        {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !ALLOWED_TOP_EXTS.iter().any(|allowed| *allowed == ext) {
            continue;
        }
        if let Ok(meta) = fs::metadata(&path) {
            if meta.len() > MAX_SNAPSHOT_TOP_FILE_BYTES {
                continue;
            }
        }
        copy_file_overwrite(&path, &dst_root.join(&name))?;
    }

    Ok(())
}

fn copy_all_recursive(src_dir: &Path, dst_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dst_dir)
        .map_err(|e| format!("创建目录失败 ({}): {e}", dst_dir.display()))?;
    let entries = fs::read_dir(src_dir)
        .map_err(|e| format!("读取目录失败 ({}): {e}", src_dir.display()))?;
    for entry in entries.flatten() {
        let src_path = entry.path();
        let dst_path = dst_dir.join(entry.file_name());
        if src_path.is_dir() {
            copy_all_recursive(&src_path, &dst_path)?;
        } else if src_path.is_file() {
            copy_file_overwrite(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

fn copy_file_overwrite(src: &Path, dst: &Path) -> Result<(), String> {
    if dst.exists() {
        clear_readonly(dst);
    }
    fs::copy(src, dst).map_err(|e| {
        format!(
            "复制文件失败 ({} -> {}): {e}",
            src.display(),
            dst.display()
        )
    })?;
    Ok(())
}

fn clear_readonly(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn clear_readonly_recursive(dir: &Path) {
    for entry in WalkDir::new(dir).into_iter().flatten() {
        clear_readonly(entry.path());
    }
}

fn is_protected_top_dir(name: &str) -> bool {
    PROTECTED_TOP_DIRS
        .iter()
        .any(|p| p.eq_ignore_ascii_case(name))
}

fn is_protected_top_file(name: &str) -> bool {
    PROTECTED_TOP_FILES
        .iter()
        .any(|p| p.eq_ignore_ascii_case(name))
}

fn is_protected_bin_file(name: &str) -> bool {
    PROTECTED_BIN_FILES
        .iter()
        .any(|p| p.eq_ignore_ascii_case(name))
}

fn is_clean_sync_bin_subdir(name: &str) -> bool {
    CLEAN_SYNC_BIN_SUBDIRS
        .iter()
        .any(|p| p.eq_ignore_ascii_case(name))
}

fn is_safe_single_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
}

fn parse_api_assets(root: &Value) -> Vec<ReleaseAssetInfo> {
    let mut out = Vec::new();
    let Some(arr) = root.get("assets").and_then(Value::as_array) else {
        return out;
    };
    for a in arr {
        let name = a
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let url = a
            .get("browser_download_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let size = a.get("size").and_then(Value::as_u64).unwrap_or(0);
        if !name.is_empty() && !url.is_empty() {
            out.push(ReleaseAssetInfo { name, url, size });
        }
    }
    out
}

fn dir_has_dll(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let p = e.path();
        p.is_file()
            && p.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
    })
}

/// Checks whether essential LarpCity FULL-package runtime DLL folders exist under `<larp_root>/bin`.
pub fn check_runtime_libs_status(larp_root: &Path, channel: UpdateChannel) -> RuntimeLibsStatus {
    let bin = larp_root.join("bin");
    let has_d3d12 = bin.join("D3D12").join("D3D12Core.dll").is_file();
    let has_dlss = dir_has_dll(&bin.join("dlss"));
    let has_fsr = dir_has_dll(&bin.join("fsr"));
    let has_sdl3 = bin.join("SDL3.dll").is_file();

    let mut missing_items = Vec::new();
    if !has_d3d12 {
        missing_items.push("bin\\D3D12 (Agility SDK)".to_string());
    }
    if channel == UpdateChannel::Nvidia {
        if !has_dlss {
            missing_items.push("bin\\dlss (DLSS 超分/帧生成)".to_string());
        }
    } else if !has_fsr {
        missing_items.push("bin\\fsr (FSR 3.1/4)".to_string());
    }
    if !has_dlss && !has_fsr && missing_items.iter().all(|s| !s.contains("dlss") && !s.contains("fsr")) {
        missing_items.push("bin\\dlss 或 bin\\fsr (超分辨率运行库)".to_string());
    }

    let needs_full_package = !has_d3d12
        || (channel == UpdateChannel::Nvidia && !has_dlss)
        || (channel != UpdateChannel::Nvidia && !has_fsr)
        || (!has_dlss && !has_fsr);

    RuntimeLibsStatus {
        has_d3d12,
        has_dlss,
        has_fsr,
        has_sdl3,
        needs_full_package,
        missing_items,
    }
}

fn pick_preferred_asset(assets: &[ReleaseAssetInfo], prefer_full: bool) -> (String, String, String) {
    let upd = assets
        .iter()
        .find(|a| ends_with_ascii_ci(&a.name, ".zip") && contains_ascii_ci(&a.name, "UPDATE"));
    let full = assets
        .iter()
        .find(|a| ends_with_ascii_ci(&a.name, ".zip") && contains_ascii_ci(&a.name, "FULL"));
    let any_zip = assets.iter().find(|a| ends_with_ascii_ci(&a.name, ".zip"));
    let chosen = if prefer_full {
        full.or(upd).or(any_zip)
    } else {
        upd.or(full).or(any_zip)
    };
    (
        chosen.map(|a| a.name.clone()).unwrap_or_default(),
        chosen.map(|a| a.url.clone()).unwrap_or_default(),
        full.map(|a| a.url.clone()).unwrap_or_default(),
    )
}

pub(crate) fn strip_markdown_inline(raw: &str) -> String {
    let mut s = raw
        .trim()
        .trim_start_matches(['#', '>', '-', '*', ' '])
        .replace("**", "")
        .replace('`', "");
    while s.contains("  ") {
        s = s.replace("  ", " ");
    }
    s.trim().to_string()
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars).collect();
    format!("{prefix}…")
}

fn normalize_lines(text: &str) -> Vec<String> {
    let ws_re = Regex::new(r"\s+").unwrap();
    text.split(['\r', '\n'])
        .map(|l| ws_re.replace_all(l, " ").trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn extract_markdown_text_lines(html: &str) -> Vec<String> {
    let body_re = Regex::new(r#"(?s)data-test-selector="body-content"[^>]*>(.*?)</div>\s*</div>"#)
        .unwrap();
    let md_re = Regex::new(r#"(?s)class="markdown-body[^"]*">(.*?)</div>"#).unwrap();
    let raw = body_re
        .captures(html)
        .or_else(|| md_re.captures(html))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let Some(mut text) = raw else {
        return Vec::new();
    };

    text = Regex::new(r"(?i)<br\s*/?>")
        .unwrap()
        .replace_all(&text, "\n")
        .into_owned();
    text = Regex::new(r"(?i)</(p|li|h[1-6]|tr|div)>")
        .unwrap()
        .replace_all(&text, "\n")
        .into_owned();
    text = Regex::new(r"(?i)<td[^>]*>")
        .unwrap()
        .replace_all(&text, " ")
        .into_owned();
    text = Regex::new(r"<[^>]+>")
        .unwrap()
        .replace_all(&text, "")
        .into_owned();
    text = html_decode(&text);
    normalize_lines(&text)
}

fn format_release_label(tag: &str, is_latest: bool, is_current: bool, is_pre: bool) -> String {
    let mut badges: Vec<&str> = Vec::new();
    if is_latest {
        badges.push("最新");
    }
    if is_current {
        badges.push("当前");
    }
    if is_pre {
        badges.push("RC");
    }
    if badges.is_empty() {
        tag.to_string()
    } else {
        format!("{tag}  [{}]", badges.join(" · "))
    }
}

fn format_snapshot_label(
    version_tag: &str,
    is_active: bool,
    commit: &str,
    exe_sha: &str,
    created_at: &str,
) -> String {
    let active = if is_active { " [当前运行]" } else { "" };
    let sha = if exe_sha.len() >= 8 {
        &exe_sha[..8]
    } else {
        "-"
    };
    let c = if commit.is_empty() { "-" } else { commit };
    let time = if created_at.is_empty() {
        String::new()
    } else {
        format!(" · {created_at}")
    };
    format!("{version_tag}{active} | Commit:{c} | SHA:{sha}{time}")
}

fn dir_created_at_string(dir: &Path) -> String {
    let Ok(meta) = fs::metadata(dir) else {
        return String::new();
    };
    let Ok(time) = meta.created().or_else(|_| meta.modified()) else {
        return String::new();
    };
    let dt: chrono::DateTime<Local> = time.into();
    dt.format("%Y-%m-%d %H:%M").to_string()
}

fn normalize_proxy_url(raw: &str) -> String {
    let s = raw.trim();
    if s.contains("://") {
        s.to_string()
    } else {
        format!("http://{s}")
    }
}

fn is_proxy_endpoint_alive(url_or_host_port: &str) -> bool {
    let stripped = url_or_host_port
        .trim()
        .split("://")
        .last()
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("");
    let Some((host, port_str)) = stripped.rsplit_once(':') else {
        return false;
    };
    let Ok(port) = port_str.parse::<u16>() else {
        return false;
    };
    let host = host.trim_matches(['[', ']']);
    if host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" {
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        return TcpStream::connect_timeout(&addr, Duration::from_millis(180)).is_ok();
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_millis(180))
            .is_ok();
    }
    use std::net::ToSocketAddrs;
    if let Ok(mut addrs) = (host, port).to_socket_addrs()
        && let Some(addr) = addrs.next()
    {
        return TcpStream::connect_timeout(&addr, Duration::from_millis(180)).is_ok();
    }
    false
}

#[cfg(windows)]
fn read_windows_registry_proxy() -> (bool, String) {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
        RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::PCWSTR;

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    let subkey = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if status.is_err() {
        return (false, String::new());
    }

    let mut enabled = false;
    let enable_name = to_wide_null("ProxyEnable");
    let mut val_type = REG_VALUE_TYPE::default();
    let mut dword_buf = [0u8; 4];
    let mut cb_data = dword_buf.len() as u32;
    let res_en = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(enable_name.as_ptr()),
            None,
            Some(&mut val_type),
            Some(dword_buf.as_mut_ptr()),
            Some(&mut cb_data),
        )
    };
    if res_en.is_ok() && val_type == REG_DWORD && cb_data == 4 {
        enabled = u32::from_le_bytes(dword_buf) == 1;
    }

    let mut server = String::new();
    let srv_name = to_wide_null("ProxyServer");
    let mut srv_type = REG_VALUE_TYPE::default();
    let mut srv_len: u32 = 0;
    let res_len = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(srv_name.as_ptr()),
            None,
            Some(&mut srv_type),
            None,
            Some(&mut srv_len),
        )
    };
    if res_len.is_ok() && srv_type == REG_SZ && srv_len > 0 && srv_len <= 4096 {
        let mut buf = vec![0u8; srv_len as usize];
        let res_val = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(srv_name.as_ptr()),
                None,
                Some(&mut srv_type),
                Some(buf.as_mut_ptr()),
                Some(&mut srv_len),
            )
        };
        if res_val.is_ok() {
            let u16s: Vec<u16> = buf[..srv_len as usize]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&w| w != 0)
                .collect();
            server = String::from_utf16_lossy(&u16s).trim().to_string();
        }
    }

    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if server.contains('=') {
        let parts: Vec<&str> = server.split(';').collect();
        let hit = parts
            .iter()
            .find(|p| starts_with_ascii_ci(p.trim(), "https="))
            .or_else(|| parts.iter().find(|p| starts_with_ascii_ci(p.trim(), "http=")));
        if let Some(h) = hit
            && let Some((_, addr)) = h.split_once('=')
        {
            server = addr.trim().to_string();
        }
    }

    (enabled, server)
}

#[cfg(not(windows))]
fn read_windows_registry_proxy() -> (bool, String) {
    (false, String::new())
}

fn is_larp_running() -> bool {
    crate::game_runner::is_larp_running()
}

fn encode_uri_component(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn html_decode(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn starts_with_ascii_ci(haystack: &str, prefix: &str) -> bool {
    haystack
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn ends_with_ascii_ci(haystack: &str, suffix: &str) -> bool {
    let h = haystack.as_bytes();
    let s = suffix.as_bytes();
    h.len() >= s.len() && h[h.len() - s.len()..].eq_ignore_ascii_case(s)
}

fn should_use_github_mirror(url: &str) -> bool {
    (starts_with_ascii_ci(url, "https://github.com/")
        && contains_ascii_ci(url, "/releases/download/"))
        || starts_with_ascii_ci(url, "https://raw.githubusercontent.com/")
}

fn extract_download_assets_from_html(
    html: &str,
    tag: &str,
    encoded_tag: &str,
    download_prefix: &str,
    assets: &mut Vec<ReleaseAssetInfo>,
) {
    let pat = format!(
        r#"/larpcity/larp/releases/download/{}/([^"'<>\s]+)"#,
        regex::escape(tag)
    );
    let Ok(re) = Regex::new(&pat) else {
        return;
    };
    let mut seen = HashSet::new();
    for cap in re.captures_iter(html) {
        if let Some(m) = cap.get(1) {
            let file_name = html_decode(m.as_str()).trim().to_string();
            if seen.insert(file_name.to_ascii_lowercase()) {
                let encoded_file = encode_uri_component(&file_name);
                let dl = format!("{download_prefix}{encoded_tag}/{encoded_file}");
                assets.push(ReleaseAssetInfo {
                    name: file_name,
                    url: dl,
                    size: 0,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_version_tags_orders_rc4_above_rc3_for_all_channels() {
        assert_eq!(
            compare_version_tags("v1.3.1-amd-rc.4", "v1.3.1-amd-rc.3"),
            Ordering::Greater
        );
        assert_eq!(
            compare_version_tags("v1.3.1-arc-rc.4", "v1.3.1-arc-rc.3"),
            Ordering::Greater
        );
        assert_eq!(
            compare_version_tags("v1.3.1-rc.4", "v1.3.1-rc.3"),
            Ordering::Greater
        );
        assert_eq!(
            compare_version_tags("v1.3.1", "v1.3.1-rc.4"),
            Ordering::Greater
        );
    }

    #[test]
    fn extract_sha256_matches_forgejo_sha256sums_format() {
        let sums = "\
5453B8E75DF84B4E25277DEA33FD084BF4BB545E7C658F2EDBDEF4AE75C962CF  larp-v1.3.1-amd-rc.4-windows-amd-FULL.zip
05931C2D04E75AA10ED5EFC415105B8BA940924842F8DEE44F32176C858BDDA4  larp-v1.3.1-amd-rc.4-windows-amd-UPDATE.zip
D648B88DFF2D9A256729E9F67BC9484F4E87877487EDE52251FF145EEAB6931A  larp.exe (inside both zips)
";
        assert_eq!(
            VersionManager::try_extract_sha256_for_file(
                sums,
                "larp-v1.3.1-amd-rc.4-windows-amd-UPDATE.zip"
            )
            .as_deref(),
            Some("05931C2D04E75AA10ED5EFC415105B8BA940924842F8DEE44F32176C858BDDA4")
        );
        assert_eq!(
            VersionManager::try_extract_sha256_for_file(
                sums,
                "larp-v1.3.1-amd-rc.4-windows-amd-FULL.zip"
            )
            .as_deref(),
            Some("5453B8E75DF84B4E25277DEA33FD084BF4BB545E7C658F2EDBDEF4AE75C962CF")
        );
    }

    #[test]
    fn github_mirror_disabled_for_git_larpcity_xyz() {
        assert!(!should_use_github_mirror(
            "https://git.larpcity.xyz/larpcity/larp/releases/download/v1.3.1-amd-rc.4/SHA256SUMS.txt"
        ));
        assert!(should_use_github_mirror(
            "https://github.com/larpcity/larp/releases/download/v1.3.1-amd-rc.3/SHA256SUMS.txt"
        ));
    }

    #[test]
    fn test_runtime_libs_status_and_full_asset_selection() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("larp_rt_libs_test_{nonce}"));
        let bin = tmp.join("bin");
        fs::create_dir_all(&bin).unwrap();

        let cold_nv = check_runtime_libs_status(&tmp, UpdateChannel::Nvidia);
        assert!(!cold_nv.has_d3d12);
        assert!(!cold_nv.has_dlss);
        assert!(cold_nv.needs_full_package);
        assert!(cold_nv.missing_items.len() >= 2);

        let assets = vec![
            ReleaseAssetInfo {
                name: "larp-v1.3.1-rc.4-windows-UPDATE.zip".into(),
                url: "https://example.com/update.zip".into(),
                size: 100,
            },
            ReleaseAssetInfo {
                name: "larp-v1.3.1-rc.4-windows-FULL.zip".into(),
                url: "https://example.com/full.zip".into(),
                size: 200,
            },
        ];
        let (name_full, _, _) = pick_preferred_asset(&assets, cold_nv.needs_full_package);
        assert!(name_full.contains("FULL.zip"));

        fs::create_dir_all(bin.join("D3D12")).unwrap();
        fs::write(bin.join("D3D12").join("D3D12Core.dll"), b"MZ").unwrap();
        fs::create_dir_all(bin.join("dlss")).unwrap();
        fs::write(bin.join("dlss").join("nvngx_dlss.dll"), b"MZ").unwrap();

        let warm_nv = check_runtime_libs_status(&tmp, UpdateChannel::Nvidia);
        assert!(warm_nv.has_d3d12);
        assert!(warm_nv.has_dlss);
        assert!(!warm_nv.needs_full_package);
        let (name_upd, _, _) = pick_preferred_asset(&assets, warm_nv.needs_full_package);
        assert!(name_upd.contains("UPDATE.zip"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_create_local_snapshot_ignores_game_root_pack_and_exe() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("larp_snapshot_whitelist_test_{nonce}"));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("bin").join("D3D12")).unwrap();
        fs::create_dir_all(tmp.join("bin").join("mods")).unwrap();
        fs::create_dir_all(tmp.join("pack")).unwrap();
        fs::create_dir_all(tmp.join("target")).unwrap();
        fs::create_dir_all(tmp.join("amd-sdk")).unwrap();

        fs::write(tmp.join("BUILD.txt"), "tag: v1.3.1-rc.4\ncommit: abcdef12\n").unwrap();
        fs::write(tmp.join("series-s.cmd"), "@echo off\n").unwrap();
        fs::write(tmp.join("options.ini"), "preset=high\n").unwrap();
        fs::write(tmp.join("game_scarlett_master.exe"), b"MZ-GAME").unwrap();
        fs::write(tmp.join("larpcity-launcher.log"), "log-line\n").unwrap();
        fs::write(tmp.join("pack").join("huge.rpf"), b"RPF-DATA").unwrap();
        fs::write(tmp.join("target").join("artifact.bin"), b"BIN").unwrap();
        fs::write(tmp.join("amd-sdk").join("sdk.dll"), b"DLL").unwrap();
        fs::write(tmp.join("bin").join("larp.exe"), b"MZ-LARP").unwrap();
        fs::write(tmp.join("bin").join("D3D12").join("D3D12Core.dll"), b"MZ-DX12").unwrap();
        fs::write(tmp.join("bin").join("mods").join("sixm.dll"), b"MZ-SIXM").unwrap();

        // Pre-seed a bloated leftover snapshot folder to verify automatic cleanup.
        let stale_snap = tmp.join("versions").join("v1.3.1-rc.4");
        fs::create_dir_all(stale_snap.join("pack")).unwrap();
        fs::write(stale_snap.join("pack").join("leftover.rpf"), b"OLD").unwrap();

        let vm = VersionManager::new(&tmp, UpdateChannel::Nvidia);
        let info = vm.create_local_snapshot("v1.3.1-rc.4").unwrap();
        let snap = tmp.join("versions").join(&info.folder);

        assert!(snap.join("bin").join("larp.exe").is_file());
        assert!(snap.join("bin").join("D3D12").join("D3D12Core.dll").is_file());
        assert!(snap.join("BUILD.txt").is_file());
        assert!(snap.join("series-s.cmd").is_file());
        assert!(snap.join("snapshot.txt").is_file());

        assert!(!snap.join("pack").exists());
        assert!(!snap.join("target").exists());
        assert!(!snap.join("amd-sdk").exists());
        assert!(!snap.join("game_scarlett_master.exe").exists());
        assert!(!snap.join("options.ini").exists());
        assert!(!snap.join("larpcity-launcher.log").exists());
        assert!(!snap.join("bin").join("mods").exists());

        let _ = fs::remove_dir_all(&tmp);
    }
}
