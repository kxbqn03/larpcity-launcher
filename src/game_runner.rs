use crate::types::{
    CommitInfo, CrashDiagResult, EventCallback, LauncherConfig, PipelineCacheCandidate, SaveEntry,
};
use chrono::{DateTime, Local};
use regex::Regex;
use serde_json::json;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const EMBEDDED_BUILTIN_SAVE_ZIP: &[u8] = include_bytes!("../resources/builtin-cleared-save.zip");
pub const BUILTIN_SAVE_SNAPSHOT_NAME: &str = "BuiltIn-Cleared-Male-Save";
const GAME_MAIN_EXE: &str = "game_scarlett_master.exe";

static USER_STOPPING: AtomicBool = AtomicBool::new(false);
static LIVE_LOG_LINES: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();

fn live_lines_buf() -> &'static Mutex<VecDeque<String>> {
    LIVE_LOG_LINES.get_or_init(|| Mutex::new(VecDeque::with_capacity(128)))
}

/// Result of checking `bin/larp.exe nv-profile` for NVIDIA shader heap size.
#[derive(Debug, Clone, Default)]
pub struct NvProfileStatus {
    pub has_nvidia_driver: bool,
    pub heap_mb: i32,
    pub ok: bool,
    pub raw_output: String,
}

/// Telemetry and prewarm progress parsed from `play.log` lines.
#[derive(Debug, Clone, Default)]
pub struct LogTelemetry {
    pub listed_count: Option<i32>,
    pub queued_count: Option<i32>,
    pub being_made: Option<i32>,
    pub prewarm_complete: bool,
    pub completed_made_count: Option<i32>,
    pub fps: Option<f64>,
    pub frame_ms: Option<f64>,
    pub vram_used_mb: Option<f64>,
    pub vram_budget_mb: Option<f64>,
}

/// Shared state for throttled asynchronous pipeline blob scanning and speed/ETA estimation.
#[derive(Debug)]
pub struct BlobScanState {
    scanning: AtomicBool,
    inner: Mutex<BlobScanInner>,
}

#[derive(Debug)]
struct BlobScanInner {
    disk_blob_count: usize,
    last_scan: Option<Instant>,
    samples: VecDeque<(Instant, usize)>,
}

impl Default for BlobScanState {
    fn default() -> Self {
        Self::new()
    }
}

impl BlobScanState {
    /// Creates an empty `BlobScanState`.
    pub fn new() -> Self {
        Self {
            scanning: AtomicBool::new(false),
            inner: Mutex::new(BlobScanInner {
                disk_blob_count: 0,
                last_scan: None,
                samples: VecDeque::new(),
            }),
        }
    }

    /// Returns the latest scanned blob count.
    pub fn disk_blob_count(&self) -> usize {
        self.inner.lock().map(|g| g.disk_blob_count).unwrap_or(0)
    }

    /// Estimates compile speed (blobs/min) and remaining minutes if >= 2 samples exist.
    pub fn speed_and_eta(&self, known_total: i32) -> Option<(f64, i32)> {
        let guard = self.inner.lock().ok()?;
        let oldest = guard.samples.front()?;
        if guard.samples.len() < 2 {
            return None;
        }
        let mins = oldest.0.elapsed().as_secs_f64() / 60.0;
        let delta = guard.disk_blob_count as isize - oldest.1 as isize;
        if mins >= 0.08 && delta > 0 {
            let rate = delta as f64 / mins;
            let rem = (known_total as isize - guard.disk_blob_count as isize).max(0) as f64;
            let eta_min = (rem / rate).ceil() as i32;
            Some((rate, eta_min))
        } else {
            None
        }
    }

    /// Triggers a background blob scan under `<larp_root>/cache` if not already running and >= 4s elapsed (unless `force`).
    pub fn trigger_async_scan(self: &Arc<Self>, larp_root: PathBuf, force: bool, emit: Option<EventCallback>) {
        self.trigger_async_scan_dir(larp_root.join("cache"), force, emit);
    }

    /// Triggers a background blob scan for a specific resolved `cache_dir` if not already running and >= 4s elapsed (unless `force`).
    pub fn trigger_async_scan_dir(self: &Arc<Self>, cache_dir: PathBuf, force: bool, emit: Option<EventCallback>) {
        if self.scanning.load(Ordering::Acquire) {
            return;
        }
        if !force
            && let Ok(g) = self.inner.lock()
            && let Some(last) = g.last_scan
            && last.elapsed() < Duration::from_secs(4)
        {
            return;
        }
        if self
            .scanning
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        let state = Arc::clone(self);
        std::thread::spawn(move || {
            let count = count_disk_blobs_in_cache(&cache_dir);
            let now = Instant::now();
            if let Ok(mut g) = state.inner.lock() {
                g.disk_blob_count = count;
                g.last_scan = Some(now);
                g.samples.push_back((now, count));
                while g.samples.len() > 1
                    && g.samples
                        .front()
                        .is_some_and(|(t, _)| t.elapsed() > Duration::from_secs(60))
                {
                    g.samples.pop_front();
                }
            }
            state.scanning.store(false, Ordering::Release);
            if let Some(cb) = emit {
                cb(
                    "blobScan",
                    json!({
                        "diskBlobCount": count,
                        "isGameRunning": is_larp_running(),
                    }),
                );
            }
        });
    }
}

/// Reads the display version label from `<larp_root>/BUILD.txt`, falling back to `"LarpCity"`.
pub fn read_larp_version_label(larp_root: &Path) -> String {
    let build_file = larp_root.join("BUILD.txt");
    let Ok(content) = fs::read_to_string(&build_file) else {
        return "LarpCity".to_string();
    };
    let first_line = content.lines().next().unwrap_or("").trim();
    let re = Regex::new(r"(?i)^(LarpCity\s+v[^\s-]+(?:-[^\s-]+)*)").unwrap();
    re.captures(first_line)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| "LarpCity".to_string())
}

/// Reads the configured GTA VI directory from `<larp_root>/game-dir.txt`.
pub fn read_game_dir(larp_root: &Path) -> Option<String> {
    let content = fs::read_to_string(larp_root.join("game-dir.txt")).ok()?;
    let line = content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    Some(line.to_string())
}

/// Resolves `(game_dir, game_scarlett_master.exe)` when `game-dir.txt` points to a valid directory.
pub fn resolve_game_exe(larp_root: &Path) -> Option<(PathBuf, PathBuf)> {
    let dir_str = read_game_dir(larp_root)?;
    let dir = PathBuf::from(dir_str);
    let exe = dir.join("game_scarlett_master.exe");
    if exe.is_file() {
        Some((dir, exe))
    } else {
        None
    }
}

/// Validates that `dir` contains `game_scarlett_master.exe` and writes `<larp_root>/game-dir.txt`.
pub fn write_game_dir(larp_root: &Path, dir: &Path) -> Result<(), String> {
    let trimmed = dir.to_string_lossy().trim().to_string();
    let clean_dir = PathBuf::from(&trimmed);
    let exe = clean_dir.join(GAME_MAIN_EXE);
    if !exe.is_file() {
        return Err(format!("所选目录缺少 {GAME_MAIN_EXE}：\n{trimmed}"));
    }
    fs::create_dir_all(larp_root)
        .map_err(|e| format!("创建 Larp 根目录失败 ({}): {e}", larp_root.display()))?;
    fs::write(
        larp_root.join("game-dir.txt"),
        format!("{trimmed}\r\n").as_bytes(),
    )
    .map_err(|e| format!("写入 game-dir.txt 失败: {e}"))
}

fn has_game_main_exe(dir: &Path) -> bool {
    dir.join(GAME_MAIN_EXE).is_file()
}

fn is_skippable_scan_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "windows"
            | "$recycle.bin"
            | "system volume information"
            | "programdata"
            | "recovery"
            | "perflogs"
            | "msocache"
            | "appdata"
            | "node_modules"
            | ".git"
            | "cache"
            | "versions"
            | "backups"
            | "save-backups"
            | "logs"
            | "windowsapps"
            | "_update_tmp"
            | "rust-launcher"
            | "target"
    )
}

fn dir_priority_score(name: &str) -> i32 {
    let lower = name.to_ascii_lowercase();
    for kw in [
        "gta",
        "grand theft",
        "cyberleek",
        "larp",
        "7952987a",
        "scarlett",
        "game",
        "steam",
        "xbox",
        "baidu",
        "download",
    ] {
        if lower.contains(kw) {
            return 0;
        }
    }
    1
}

fn scan_subdirs_bounded(
    root: &Path,
    max_depth: usize,
    max_visits: usize,
    visited: &mut HashSet<PathBuf>,
) -> Option<PathBuf> {
    if !root.is_dir() {
        return None;
    }
    if has_game_main_exe(root) {
        return Some(root.to_path_buf());
    }
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if visited.insert(canon_root) {
        queue.push_back((root.to_path_buf(), 0));
    }
    let mut checks = 0usize;

    while let Some((dir, depth)) = queue.pop_front() {
        if depth >= max_depth || checks >= max_visits {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs: Vec<(i32, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || is_skippable_scan_dir(&name) {
                continue;
            }
            checks += 1;
            if has_game_main_exe(&p) {
                return Some(p);
            }
            let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if visited.insert(canon) {
                subdirs.push((dir_priority_score(&name), p));
            }
            if checks >= max_visits {
                break;
            }
        }
        subdirs.sort_by_key(|(score, _)| *score);
        for (_, sub) in subdirs {
            queue.push_back((sub, depth + 1));
        }
    }
    None
}

/// Auto-detects the GTA VI game directory (`game_scarlett_master.exe`), checking
/// `exe_dir`, `larp_root`, parent/sibling directories, and optionally all fixed drives.
pub fn auto_detect_game_dir(
    larp_root: &Path,
    exe_dir: &Path,
    scan_all_drives: bool,
) -> Option<PathBuf> {
    if let Some((existing, _)) = resolve_game_exe(larp_root) {
        return Some(existing);
    }

    let mut visited = HashSet::new();
    let mut roots: Vec<PathBuf> = vec![exe_dir.to_path_buf(), larp_root.to_path_buf()];
    if let Some(p) = larp_root.parent() {
        roots.push(p.to_path_buf());
    }
    if let Some(p) = exe_dir.parent() {
        roots.push(p.to_path_buf());
    }

    for r in roots {
        if let Some(found) = scan_subdirs_bounded(&r, 2, 400, &mut visited) {
            return Some(found);
        }
    }

    if scan_all_drives {
        for letter in b'C'..=b'Z' {
            let drive = PathBuf::from(format!("{}:\\", letter as char));
            if !drive.is_dir() {
                continue;
            }
            if let Some(found) = scan_subdirs_bounded(&drive, 3, 4000, &mut visited) {
                return Some(found);
            }
        }
    }

    None
}

/// Auto-detects `game_scarlett_master.exe` and writes `<larp_root>/game-dir.txt` when found.
pub fn ensure_game_dir_auto_detected(
    larp_root: &Path,
    exe_dir: &Path,
    scan_all_drives: bool,
) -> Option<PathBuf> {
    if let Some((existing, _)) = resolve_game_exe(larp_root) {
        return Some(existing);
    }
    let found = auto_detect_game_dir(larp_root, exe_dir, scan_all_drives)?;
    match write_game_dir(larp_root, &found) {
        Ok(()) => {
            crate::logger::log_info(&format!("auto-detected game_dir={}", found.display()));
            Some(found)
        }
        Err(e) => {
            crate::logger::log_warn(&format!("failed to persist auto-detected game_dir: {e}"));
            Some(found)
        }
    }
}

/// Resolves the effective `LARP_CACHE_DIR` (honoring an existing `custom_cache_dir` override, otherwise `<larp_root>/cache`).
pub fn resolve_effective_cache_dir(larp_root: &Path, custom_cache_dir: &str) -> PathBuf {
    let trimmed = custom_cache_dir.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if p.is_dir() {
            return p;
        }
    }
    larp_root.join("cache")
}

/// Validates and normalizes a user-picked folder (either `.../cache` directly or an old `Larp` folder containing `cache/`).
pub fn normalize_cache_dir_selection(picked: &Path) -> Option<PathBuf> {
    if !picked.is_dir() {
        return None;
    }
    if picked.join("pipelines").is_dir() || picked.join("shaders").is_dir() {
        return Some(picked.to_path_buf());
    }
    let sub = picked.join("cache");
    if sub.join("pipelines").is_dir() || sub.join("shaders").is_dir() {
        return Some(sub);
    }
    None
}

/// Counts cached shader pipeline blob files under `<cache_dir>/pipelines/blobs-*`.
pub fn count_disk_blobs_in_cache(cache_dir: &Path) -> usize {
    let pipe_dir = cache_dir.join("pipelines");
    let Ok(entries) = fs::read_dir(&pipe_dir) else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !starts_with_ascii_ci(&name, "blobs-") {
            continue;
        }
        for file_entry in WalkDir::new(&path).into_iter().flatten() {
            if file_entry.file_type().is_file() {
                count += 1;
            }
        }
    }
    count
}

/// Counts cached shader pipeline blob files under `<larp_root>/cache/pipelines/blobs-*`.
pub fn count_disk_blobs(larp_root: &Path) -> usize {
    count_disk_blobs_in_cache(&larp_root.join("cache"))
}

fn dir_has_any_entry(dir: &Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .and_then(|mut it| it.next())
        .is_some()
}

/// Inspects a `cache` folder quickly using only top-level metadata/file sizes (never walks `shaders/` or `blobs-*`).
pub fn inspect_cache_dir(cache_dir: &Path) -> PipelineCacheCandidate {
    let pipe_dir = cache_dir.join("pipelines");
    let mut blobs_dir_count = 0usize;
    if let Ok(entries) = fs::read_dir(&pipe_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir()
                && starts_with_ascii_ci(&entry.file_name().to_string_lossy(), "blobs-")
                && dir_has_any_entry(&p)
            {
                blobs_dir_count += 1;
            }
        }
    }

    let pipe_bin = pipe_dir.join("created-pipelines.bin");
    let pipe_bin_meta = fs::metadata(&pipe_bin).ok();
    let pipelines_bin_mb = pipe_bin_meta
        .as_ref()
        .map(|m| ((m.len() as f64 / (1024.0 * 1024.0)) * 10.0).round() / 10.0)
        .unwrap_or(0.0);

    let drawn_file = pipe_dir.join("drawn-pipelines.txt");
    let drawn_pipelines = if let Ok(m) = fs::metadata(&drawn_file)
        && m.is_file()
        && m.len() <= 4 * 1024 * 1024
        && let Ok(txt) = fs::read_to_string(&drawn_file)
    {
        txt.lines().filter(|l| !l.trim().is_empty()).count()
    } else {
        0
    };

    let dstorage_bin = cache_dir.join("dstorage").join("data.bin");
    let dstorage_mb = fs::metadata(&dstorage_bin)
        .map(|m| ((m.len() as f64 / (1024.0 * 1024.0)) * 10.0).round() / 10.0)
        .unwrap_or(0.0);

    let has_shaders = dir_has_any_entry(&cache_dir.join("shaders"));
    let is_warm =
        pipelines_bin_mb >= 0.1 || blobs_dir_count > 0 || drawn_pipelines > 0 || has_shaders;

    let is_cache_leaf = cache_dir
        .file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("cache"));
    let larp_dir = if is_cache_leaf {
        cache_dir.parent().unwrap_or(cache_dir).to_path_buf()
    } else {
        cache_dir.to_path_buf()
    };

    let build_label = read_larp_version_label(&larp_dir);
    let source_version = if build_label != "LarpCity" {
        build_label
    } else {
        larp_dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "未知版本".to_string())
    };

    let mtime_opt = pipe_bin_meta
        .and_then(|m| m.modified().ok())
        .or_else(|| fs::metadata(&pipe_dir).and_then(|m| m.modified()).ok());
    let modified_at = mtime_opt
        .map(|t| {
            let dt: DateTime<Local> = t.into();
            dt.format("%Y-%m-%d %H:%M").to_string()
        })
        .unwrap_or_default();

    let score = (if blobs_dir_count > 0 { 10_000 } else { 0 })
        + ((pipelines_bin_mb.max(0.0) as u64) * 100)
        + (drawn_pipelines as u64)
        + (if has_shaders { 5_000 } else { 0 })
        + (dstorage_mb.max(0.0) as u64);

    PipelineCacheCandidate {
        cache_dir: cache_dir.to_string_lossy().to_string(),
        larp_dir: larp_dir.to_string_lossy().to_string(),
        source_version,
        blobs_dir_count,
        drawn_pipelines,
        pipelines_bin_mb,
        dstorage_mb,
        has_shaders,
        is_warm,
        modified_at,
        score,
    }
}

fn scan_dirs_for_warm_caches(
    root: &Path,
    max_depth: usize,
    max_visits: usize,
    visited_dirs: &mut HashSet<PathBuf>,
    excluded_caches: &HashSet<PathBuf>,
    seen_caches: &mut HashSet<PathBuf>,
    out: &mut Vec<PipelineCacheCandidate>,
) {
    if !root.is_dir() {
        return;
    }

    let mut check_dir_cache = |dir: &Path| {
        let candidate_cache = dir.join("cache");
        if !candidate_cache.is_dir() {
            return;
        }
        let canon = fs::canonicalize(&candidate_cache).unwrap_or_else(|_| candidate_cache.clone());
        if excluded_caches.contains(&canon) || !seen_caches.insert(canon) {
            return;
        }
        let info = inspect_cache_dir(&candidate_cache);
        if info.is_warm {
            out.push(info);
        }
    };

    check_dir_cache(root);

    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if visited_dirs.insert(canon_root) {
        queue.push_back((root.to_path_buf(), 0));
    }
    let mut checks = 0usize;

    while let Some((dir, depth)) = queue.pop_front() {
        if depth >= max_depth || checks >= max_visits {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs: Vec<(i32, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || is_skippable_scan_dir(&name) {
                continue;
            }
            checks += 1;
            check_dir_cache(&p);
            let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if visited_dirs.insert(canon) {
                subdirs.push((dir_priority_score(&name), p));
            }
            if checks >= max_visits {
                break;
            }
        }
        subdirs.sort_by_key(|(score, _)| *score);
        for (_, sub) in subdirs {
            queue.push_back((sub, depth + 1));
        }
    }
}

/// Scans sibling folders, user folders, and optionally fixed drives for existing warm LarpCity pipeline caches.
pub fn detect_previous_pipeline_caches(
    larp_root: &Path,
    exe_dir: &Path,
    active_cache_dir: &Path,
    scan_all_drives: bool,
) -> Vec<PipelineCacheCandidate> {
    let mut excluded_caches = HashSet::new();
    for p in [larp_root.join("cache"), active_cache_dir.to_path_buf()] {
        let canon = fs::canonicalize(&p).unwrap_or(p);
        excluded_caches.insert(canon);
    }

    let mut visited_dirs = HashSet::new();
    let mut seen_caches = HashSet::new();
    let mut out = Vec::new();

    let mut roots: Vec<PathBuf> = vec![exe_dir.to_path_buf()];
    if let Some(p) = exe_dir.parent() {
        roots.push(p.to_path_buf());
    }
    if let Some(p) = larp_root.parent() {
        roots.push(p.to_path_buf());
        if let Some(gp) = p.parent() {
            roots.push(gp.to_path_buf());
        }
    }
    if let Some(gd) = read_game_dir(larp_root) {
        let gp = PathBuf::from(gd);
        if let Some(parent) = gp.parent() {
            roots.push(parent.to_path_buf());
        }
        roots.push(gp);
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let up = PathBuf::from(profile);
        for sub in ["Desktop", "Downloads", "Documents"] {
            roots.push(up.join(sub));
        }
    }

    for r in roots {
        scan_dirs_for_warm_caches(
            &r,
            2,
            400,
            &mut visited_dirs,
            &excluded_caches,
            &mut seen_caches,
            &mut out,
        );
    }

    if scan_all_drives {
        for letter in b'C'..=b'Z' {
            let drive = PathBuf::from(format!("{}:\\", letter as char));
            if !drive.is_dir() {
                continue;
            }
            scan_dirs_for_warm_caches(
                &drive,
                2,
                2500,
                &mut visited_dirs,
                &excluded_caches,
                &mut seen_caches,
                &mut out,
            );
        }
    }

    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.modified_at.cmp(&a.modified_at))
    });
    out.truncate(8);
    out
}

/// Auto-binds the highest-scoring previous warm pipeline cache ONLY when current local cache is cold.
pub fn auto_bind_previous_pipeline_cache_if_cold(
    larp_root: &Path,
    exe_dir: &Path,
    cfg: &mut LauncherConfig,
    scan_all_drives: bool,
) -> Option<PipelineCacheCandidate> {
    let custom = cfg.custom_cache_dir.trim();
    if !custom.is_empty() && inspect_cache_dir(Path::new(custom)).is_warm {
        return None;
    }
    let default_cache = larp_root.join("cache");
    if inspect_cache_dir(&default_cache).is_warm {
        return None;
    }

    let candidates =
        detect_previous_pipeline_caches(larp_root, exe_dir, &default_cache, scan_all_drives);
    let best = candidates.into_iter().find(|c| c.is_warm)?;
    cfg.custom_cache_dir = best.cache_dir.clone();
    if let Err(e) = crate::config::save_unified(larp_root, cfg) {
        crate::logger::log_warn(&format!(
            "failed to persist auto-bound custom_cache_dir: {e}"
        ));
    } else {
        crate::logger::log_info(&format!(
            "auto-bound previous pipeline cache: {} (ver='{}', drawn={}, bin_mb={:.1})",
            best.cache_dir, best.source_version, best.drawn_pipelines, best.pipelines_bin_mb
        ));
    }
    Some(best)
}

/// Computes prewarm completion percentage (`100.0` when complete, otherwise capped at `99.9`).
pub fn compute_prewarm_pct(disk_blobs: usize, known_total: i32, prewarm_complete: bool) -> f64 {
    if prewarm_complete && disk_blobs > 0 {
        return 100.0;
    }
    if known_total <= 0 {
        return 0.0;
    }
    ((disk_blobs as f64) * 100.0 / (known_total as f64)).min(99.9)
}

/// Reads the trailing `max_lines` of a log file (up to last 64 KiB) with shared read access
/// and strips ANSI escape sequences.
pub fn read_log_tail_shared(path: &Path, max_lines: usize) -> Vec<String> {
    if max_lines == 0 || !path.is_file() {
        return Vec::new();
    }
    let Ok(mut file) = OpenOptions::new().read(true).open(path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    const MAX_BYTES: u64 = 65536;
    if meta.len() > MAX_BYTES && file.seek(SeekFrom::Start(meta.len() - MAX_BYTES)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let raw = String::from_utf8_lossy(&buf);
    let ansi_re = ansi_regex();
    let lines: Vec<String> = raw
        .lines()
        .map(|l| ansi_re.replace_all(l, "").into_owned())
        .collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].to_vec()
}

/// Returns a snapshot of buffered live stdout/stderr lines from the current launcher-managed run.
pub fn read_live_log_lines(max_lines: usize) -> Vec<String> {
    let Ok(guard) = live_lines_buf().lock() else {
        return Vec::new();
    };
    let start = guard.len().saturating_sub(max_lines);
    guard.iter().skip(start).cloned().collect()
}

/// Parses FPS, VRAM, and pipeline prewarm markers from `play.log` lines.
pub fn parse_log_telemetry(lines: &[String]) -> LogTelemetry {
    let mut t = LogTelemetry::default();
    let listed_queued_re = Regex::new(r"listed=([0-9]+)\s+queued=([0-9]+)").unwrap();
    let being_made_re = Regex::new(r"\(([0-9]+) being made\)").unwrap();
    let every_queued_re = Regex::new(r"every queued one is made.*made=([0-9]+)").unwrap();
    let preload_done_re =
        Regex::new(r"preload done, leaving made=([0-9]+)\s+blobs_not_written=0").unwrap();
    let fps_re = Regex::new(r"([0-9.]+)\s+fps,\s+([0-9.]+)\s+ms/frame").unwrap();
    let vram_re = Regex::new(r"in use ([0-9]+)\s+MB of a budget of ([0-9]+)\s+MB").unwrap();

    for l in lines {
        if let Some(c) = listed_queued_re.captures(l)
            && let (Ok(lc), Ok(qc)) = (c[1].parse::<i32>(), c[2].parse::<i32>())
        {
            t.listed_count = Some(lc);
            t.queued_count = Some(qc);
            t.prewarm_complete = false;
        }
        if let Some(c) = being_made_re.captures(l)
            && let Ok(bm) = c[1].parse::<i32>()
        {
            t.being_made = Some(bm);
            if bm > 0 {
                t.prewarm_complete = false;
            }
        }
        if let Some(c) = every_queued_re.captures(l)
            && let Ok(made) = c[1].parse::<i32>()
            && made > 0
        {
            t.prewarm_complete = true;
            t.completed_made_count = Some(made);
            t.being_made = Some(0);
        }
        if let Some(c) = preload_done_re.captures(l)
            && let Ok(made) = c[1].parse::<i32>()
            && made > 0
        {
            t.prewarm_complete = true;
            t.completed_made_count = Some(made);
            t.being_made = Some(0);
        }
    }

    if let Some(fps_line) = lines
        .iter()
        .rev()
        .find(|l| l.contains("fps, ") && l.contains("ms/frame"))
        && let Some(c) = fps_re.captures(fps_line)
    {
        t.fps = c[1].parse::<f64>().ok();
        t.frame_ms = c[2].parse::<f64>().ok();
    }

    if let Some(mem_line) = lines
        .iter()
        .rev()
        .find(|l| l.contains("card memory, the system"))
        && let Some(c) = vram_re.captures(mem_line)
    {
        t.vram_used_mb = c[1].parse::<f64>().ok();
        t.vram_budget_mb = c[2].parse::<f64>().ok();
    }

    t
}

/// Lists active save files (up to 6) and save-backup snapshots (up to 12).
pub fn list_saves(larp_root: &Path) -> Vec<SaveEntry> {
    let mut out = Vec::new();
    let data_title = larp_root.join("data").join("7952987A");
    let active_saves = data_title.join("saves");

    if active_saves.is_dir() {
        let mut files: Vec<PathBuf> = WalkDir::new(&active_saves)
            .into_iter()
            .filter_map(|e| e.ok())
            .map(|e| e.into_path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        for path in files.into_iter().take(24) {
            let rel = path
                .strip_prefix(&active_saves)
                .ok()
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|| {
                    path.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default()
                });
            let (kb, mtime) = match fs::metadata(&path) {
                Ok(m) => {
                    let kb = m.len() as f64 / 1024.0;
                    let dt_str = m
                        .modified()
                        .ok()
                        .map(|t| {
                            let dt: DateTime<Local> = t.into();
                            dt.format("%Y-%m-%d %H:%M").to_string()
                        })
                        .unwrap_or_default();
                    (kb, dt_str)
                }
                Err(_) => (0.0, String::new()),
            };
            out.push(SaveEntry {
                title: format!("{rel} · 当前生效存档"),
                subtitle: format!("{kb:.1} KB · 修改于 {mtime}"),
                name: rel,
                is_snapshot: false,
            });
        }
    }

    let sb_root = larp_root.join("save-backups");
    if let Ok(entries) = fs::read_dir(&sb_root) {
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        for dir in dirs.into_iter().take(12) {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let ctime = fs::metadata(&dir)
                .ok()
                .and_then(|m| m.created().or_else(|_| m.modified()).ok())
                .map(|t| {
                    let dt: DateTime<Local> = t.into();
                    dt.format("%Y-%m-%d %H:%M").to_string()
                })
                .unwrap_or_default();
            out.push(SaveEntry {
                title: format!("快照 · {name}"),
                subtitle: format!("创建于 {ctime}"),
                name,
                is_snapshot: true,
            });
        }
    }

    out
}

/// Creates a backup snapshot of `data/7952987A/{saves,storage}` under `save-backups/<prefix>-<timestamp>`.
pub fn backup_saves_snapshot(larp_root: &Path, prefix: &str) -> Result<String, String> {
    let data_title = larp_root.join("data").join("7952987A");
    if !data_title.is_dir() {
        return Err("尚未生成存档目录".to_string());
    }
    let clean_prefix = if prefix.trim().is_empty() {
        "manual"
    } else {
        prefix.trim()
    };
    let snap_name = format!(
        "{clean_prefix}-{}",
        Local::now().format("%Y%m%d-%H%M%S")
    );
    let dest = larp_root.join("save-backups").join(&snap_name);
    fs::create_dir_all(&dest).map_err(|e| format!("创建存档快照目录失败: {e}"))?;

    let src_saves = data_title.join("saves");
    let src_storage = data_title.join("storage");
    if src_saves.is_dir() {
        copy_dir_recursive(&src_saves, &dest.join("saves"))?;
    }
    if src_storage.is_dir() {
        copy_dir_recursive(&src_storage, &dest.join("storage"))?;
    }
    Ok(snap_name)
}

/// Restores `saves` and `storage` from `save-backups/<name>`, automatically creating a
/// `before-restore-*` backup first and never overwriting `settings.ini`.
pub fn restore_save_snapshot(larp_root: &Path, name: &str) -> Result<(), String> {
    if is_larp_running() {
        return Err("请先停止运行中的游戏再恢复存档。".to_string());
    }
    if !is_safe_single_component(name) {
        return Err(format!("非法的快照名称：{name}"));
    }
    let snap_dir = larp_root.join("save-backups").join(name);
    if !snap_dir.is_dir() {
        return Err("快照不存在".to_string());
    }

    let data_title = larp_root.join("data").join("7952987A");
    let dst_saves = data_title.join("saves");
    let dst_storage = data_title.join("storage");

    if dst_saves.is_dir() || dst_storage.is_dir() {
        backup_saves_snapshot(larp_root, "before-restore")?;
    }
    if dst_saves.is_dir() {
        fs::remove_dir_all(&dst_saves).map_err(|e| format!("清理旧 saves 目录失败: {e}"))?;
    }
    if dst_storage.is_dir() {
        fs::remove_dir_all(&dst_storage).map_err(|e| format!("清理旧 storage 目录失败: {e}"))?;
    }

    let src_saves = snap_dir.join("saves");
    let src_storage = snap_dir.join("storage");
    if src_saves.is_dir() {
        copy_dir_recursive(&src_saves, &dst_saves)?;
    }
    if src_storage.is_dir() {
        copy_dir_recursive(&src_storage, &dst_storage)?;
    }
    Ok(())
}

/// Deletes a save-backup snapshot under `save-backups/<name>`.
pub fn delete_save_snapshot(larp_root: &Path, name: &str) -> Result<(), String> {
    if !is_safe_single_component(name) {
        return Err(format!("非法的快照名称：{name}"));
    }
    let snap_dir = larp_root.join("save-backups").join(name);
    if snap_dir.is_dir() {
        fs::remove_dir_all(&snap_dir).map_err(|e| format!("删除存档快照失败: {e}"))?;
    }
    Ok(())
}

/// Exports `data/7952987A/{saves,storage}` to `out_zip` (excluding `settings.ini`).
pub fn export_saves_zip(larp_root: &Path, out_zip: &Path) -> Result<(), String> {
    let data_title = larp_root.join("data").join("7952987A");
    if !data_title.is_dir() {
        return Err("当前尚未生成存档目录 data\\7952987A。".to_string());
    }
    let src_saves = data_title.join("saves");
    let src_storage = data_title.join("storage");
    if !src_saves.is_dir() && !src_storage.is_dir() {
        return Err("当前存档目录内没有 saves 或 storage 数据可导出。".to_string());
    }

    if let Some(parent) = out_zip.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("创建导出目录失败: {e}"))?;
    }

    let file = File::create(out_zip)
        .map_err(|e| format!("创建导出 ZIP 失败 ({}): {e}", out_zip.display()))?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    if src_saves.is_dir() {
        add_dir_to_zip(&mut zip, &src_saves, "saves", opts)?;
    }
    if src_storage.is_dir() {
        add_dir_to_zip(&mut zip, &src_storage, "storage", opts)?;
    }

    zip.finish().map_err(|e| format!("完成导出 ZIP 失败: {e}"))?;
    Ok(())
}

/// Imports `saves` and `storage` from `in_zip` (supporting `saves/...` or `7952987A/saves/...`),
/// backing up existing saves to `before-import-*` first and never touching `settings.ini`.
pub fn import_saves_zip(larp_root: &Path, in_zip: &Path) -> Result<(), String> {
    if is_larp_running() {
        return Err("请先停止运行中的游戏再导入存档。".to_string());
    }
    if !in_zip.is_file() {
        return Err(format!("找不到存档压缩包：{}", in_zip.display()));
    }

    let file = File::open(in_zip)
        .map_err(|e| format!("打开存档 ZIP 失败 ({}): {e}", in_zip.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("解析存档 ZIP 失败: {e}"))?;
    let has_root_saves = validate_save_zip_structure(&mut archive)?;

    let data_title = larp_root.join("data").join("7952987A");
    fs::create_dir_all(&data_title).map_err(|e| format!("创建存档目录失败: {e}"))?;

    let dst_saves = data_title.join("saves");
    let dst_storage = data_title.join("storage");
    if dst_saves.is_dir() || dst_storage.is_dir() {
        backup_saves_snapshot(larp_root, "before-import")?;
    }
    if dst_saves.is_dir() {
        fs::remove_dir_all(&dst_saves).map_err(|e| format!("清理旧 saves 目录失败: {e}"))?;
    }
    if dst_storage.is_dir() {
        fs::remove_dir_all(&dst_storage).map_err(|e| format!("清理旧 storage 目录失败: {e}"))?;
    }

    extract_save_zip_archive(&mut archive, &data_title, has_root_saves)
}

fn validate_save_zip_structure<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
) -> Result<bool, String> {
    let mut has_root_saves = false;
    let mut has_nested_saves = false;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("读取 ZIP 条目失败: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(format!("检测到不安全的 ZIP 路径: {}", entry.name()));
        };
        let norm = rel.to_string_lossy().replace('\\', "/");
        if starts_with_ascii_ci(&norm, "saves/") && !entry.is_dir() {
            has_root_saves = true;
        } else if starts_with_ascii_ci(&norm, "7952987A/saves/") && !entry.is_dir() {
            has_nested_saves = true;
        }
    }
    if !has_root_saves && !has_nested_saves {
        return Err("所选压缩包内未找到 saves 目录。".to_string());
    }
    Ok(has_root_saves)
}

fn extract_save_zip_archive<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    dest_root: &Path,
    has_root_saves: bool,
) -> Result<(), String> {
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取 ZIP 条目失败: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let norm = rel.to_string_lossy().replace('\\', "/");
        let sub_rel: Option<&str> = if has_root_saves {
            if starts_with_ascii_ci(&norm, "saves/") || starts_with_ascii_ci(&norm, "storage/") {
                Some(norm.as_str())
            } else {
                None
            }
        } else if starts_with_ascii_ci(&norm, "7952987A/saves/")
            || starts_with_ascii_ci(&norm, "7952987A/storage/")
        {
            Some(&norm["7952987A/".len()..])
        } else {
            None
        };

        let Some(target_rel) = sub_rel else {
            continue;
        };
        if target_rel.eq_ignore_ascii_case("settings.ini") {
            continue;
        }
        let out_path = dest_root.join(target_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建存档子目录失败: {e}"))?;
        }
        let mut out_file = File::create(&out_path)
            .map_err(|e| format!("写入存档文件失败 ({}): {e}", out_path.display()))?;
        std::io::copy(&mut entry, &mut out_file)
            .map_err(|e| format!("复制存档数据失败: {e}"))?;
    }
    Ok(())
}

fn extract_save_zip_reader<R: Read + Seek>(reader: R, dest_root: &Path) -> Result<(), String> {
    let mut archive = ZipArchive::new(reader).map_err(|e| format!("解析存档 ZIP 失败: {e}"))?;
    let has_root_saves = validate_save_zip_structure(&mut archive)?;
    extract_save_zip_archive(&mut archive, dest_root, has_root_saves)
}

/// Returns `true` when `data/7952987A/saves` contains at least one non-empty save file.
pub fn has_active_save_files(larp_root: &Path) -> bool {
    let saves_dir = larp_root.join("data").join("7952987A").join("saves");
    if !saves_dir.is_dir() {
        return false;
    }
    WalkDir::new(saves_dir)
        .into_iter()
        .flatten()
        .any(|e| e.file_type().is_file() && e.metadata().map(|m| m.len() > 0).unwrap_or(false))
}

/// Ensures the bundled cleared male save snapshot exists in `save-backups/BuiltIn-Cleared-Male-Save`
/// and auto-extracts it into `data/7952987A` ONLY if the user has no active saves yet.
pub fn seed_builtin_save_if_needed(larp_root: &Path) -> Result<(bool, bool), String> {
    let snap_dir = larp_root
        .join("save-backups")
        .join(BUILTIN_SAVE_SNAPSHOT_NAME);
    let mut seeded_snapshot = false;
    if !snap_dir.join("saves").is_dir() {
        fs::create_dir_all(&snap_dir).map_err(|e| format!("创建内置存档快照目录失败: {e}"))?;
        extract_save_zip_reader(Cursor::new(EMBEDDED_BUILTIN_SAVE_ZIP), &snap_dir)?;
        seeded_snapshot = true;
    }

    let mut seeded_active = false;
    if !has_active_save_files(larp_root) {
        let data_title = larp_root.join("data").join("7952987A");
        fs::create_dir_all(&data_title).map_err(|e| format!("创建存档目录失败: {e}"))?;
        extract_save_zip_reader(Cursor::new(EMBEDDED_BUILTIN_SAVE_ZIP), &data_title)?;
        seeded_active = true;
    }

    if seeded_snapshot || seeded_active {
        crate::logger::log_info(&format!(
            "builtin cleared save seeded: snapshot={seeded_snapshot}, active={seeded_active}"
        ));
    }
    Ok((seeded_snapshot, seeded_active))
}

/// Installs the bundled cleared male save as the active save after backing up existing saves.
pub fn install_builtin_save(larp_root: &Path) -> Result<(), String> {
    if is_larp_running() {
        return Err("请先停止运行中的游戏再应用内置通关存档。".to_string());
    }
    let data_title = larp_root.join("data").join("7952987A");
    fs::create_dir_all(&data_title).map_err(|e| format!("创建存档目录失败: {e}"))?;

    let dst_saves = data_title.join("saves");
    let dst_storage = data_title.join("storage");
    if dst_saves.is_dir() || dst_storage.is_dir() {
        backup_saves_snapshot(larp_root, "before-builtin")?;
    }
    if dst_saves.is_dir() {
        fs::remove_dir_all(&dst_saves).map_err(|e| format!("清理旧 saves 目录失败: {e}"))?;
    }
    if dst_storage.is_dir() {
        fs::remove_dir_all(&dst_storage).map_err(|e| format!("清理旧 storage 目录失败: {e}"))?;
    }

    extract_save_zip_reader(Cursor::new(EMBEDDED_BUILTIN_SAVE_ZIP), &data_title)?;
    crate::logger::log_info("installed built-in cleared male save into active slot");
    Ok(())
}

/// Packs all log files under `<larp_root>/logs` (plus `BUILD.txt` and `options.ini` if present)
/// into `<larp_root>/logs/larp-logs-<timestamp>.zip` and returns the ZIP path string.
pub fn pack_logs_zip(larp_root: &Path) -> Result<String, String> {
    let logs_dir = larp_root.join("logs");
    fs::create_dir_all(&logs_dir).map_err(|e| format!("创建日志目录失败: {e}"))?;

    let zip_name = format!("larp-logs-{}.zip", Local::now().format("%Y%m%d-%H%M%S"));
    let out_zip = logs_dir.join(&zip_name);

    let file = File::create(&out_zip)
        .map_err(|e| format!("创建日志压缩包失败 ({}): {e}", out_zip.display()))?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    for entry in WalkDir::new(&logs_dir).into_iter().flatten() {
        let p = entry.path();
        if !entry.file_type().is_file() {
            continue;
        }
        let is_zip = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
        if is_zip || p == out_zip {
            continue;
        }
        if let Ok(rel) = p.strip_prefix(&logs_dir) {
            let name_in_zip = format!("logs/{}", rel.to_string_lossy().replace('\\', "/"));
            add_file_to_zip(&mut zip, p, &name_in_zip, opts)?;
        }
    }

    for extra_name in ["BUILD.txt", "options.ini"] {
        let extra_path = larp_root.join(extra_name);
        if extra_path.is_file() {
            add_file_to_zip(&mut zip, &extra_path, extra_name, opts)?;
        }
    }

    zip.finish().map_err(|e| format!("封包日志 ZIP 失败: {e}"))?;
    Ok(out_zip.to_string_lossy().to_string())
}

/// Builds the complete `LARP_*` environment map for launching `bin/larp.exe`, enforcing
/// `LARP_NO_MODS=1` in singleplayer or preload mode and omitting it in SixM multiplayer mode.
pub fn build_launch_env(
    larp_root: &Path,
    cfg: &LauncherConfig,
    is_translate: bool,
    preload: bool,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let bin_dir = larp_root.join("bin");
    let cache_dir = resolve_effective_cache_dir(larp_root, &cfg.custom_cache_dir);
    let data_dir = larp_root.join("data");
    let game_dir = read_game_dir(larp_root).unwrap_or_default();

    env.insert("NO_COLOR".to_string(), "1".to_string());
    env.insert("LARP_GAME_DIR".to_string(), game_dir);
    env.insert(
        "LARP_CACHE_DIR".to_string(),
        cache_dir.to_string_lossy().to_string(),
    );
    env.insert(
        "LARP_DATA_DIR".to_string(),
        data_dir.to_string_lossy().to_string(),
    );

    if is_translate {
        return env;
    }

    let is_nv = cfg
        .hardware_profile
        .eq_ignore_ascii_case("nvidia_rtx4060");

    env.insert(
        "LARP_DLSS_PATH".to_string(),
        bin_dir.join("dlss").to_string_lossy().to_string(),
    );
    env.insert(
        "LARP_FSR_PATH".to_string(),
        bin_dir.join("fsr").to_string_lossy().to_string(),
    );
    let dittosr_dir = bin_dir.join("dittosr");
    if dittosr_dir.is_dir() {
        env.insert(
            "LARP_DITTOSR_PATH".to_string(),
            dittosr_dir.to_string_lossy().to_string(),
        );
    }

    env.insert("LARP_DS_TRIGGERS".to_string(), "1".to_string());
    env.insert("LARP_PROMPTS".to_string(), "auto".to_string());
    env.insert("LARP_TRAINER".to_string(), "1".to_string());

    let eff_mode = match cfg.display_mode.as_str() {
        "fullscreen_1k" | "borderless" => "borderless",
        other => other,
    };
    env.insert("LARP_DISPLAY_MODE".to_string(), eff_mode.to_string());

    if cfg.skip_intro {
        env.insert("LARP_SKIP_INTRO".to_string(), "1".to_string());
    }

    let controls_ini = larp_root.join("controls.ini");
    if controls_ini.is_file() {
        env.insert(
            "LARP_CONTROLS_INI".to_string(),
            controls_ini.to_string_lossy().to_string(),
        );
    }

    if is_nv && cfg.fg_launcher_override && cfg.mfg_unlocker {
        env.insert("LARP_MFG_UNLOCKER".to_string(), "1".to_string());
    }

    if preload {
        env.insert("LARP_PRELOAD".to_string(), "1".to_string());
        env.insert("LARP_PRELOAD_FLUSH_S".to_string(), "120".to_string());
        let eff_threads = normalize_preload_threads(&cfg.preload_threads);
        if !matches!(eff_threads.as_str(), "" | "auto" | "default") {
            env.insert("LARP_PRELOAD_THREADS".to_string(), eff_threads);
        }
    }

    for (k, v) in &cfg.extra_env {
        let tk = k.trim();
        let vt = v.trim();
        if starts_with_ascii_ci(tk, "LARP_") && !vt.is_empty() {
            env.insert(tk.to_string(), vt.to_string());
        }
    }

    // Mod isolation gate: singleplayer & preload always enforce LARP_NO_MODS=1;
    // SixM multiplayer removes it.
    if preload || !cfg.multiplayer_enabled {
        env.insert("LARP_NO_MODS".to_string(), "1".to_string());
    } else {
        env.remove("LARP_NO_MODS");
    }

    env
}

/// Checks NVIDIA shader heap via `bin/larp.exe nv-profile`.
pub fn check_nv_profile(larp_root: &Path) -> NvProfileStatus {
    let larp_exe = larp_root.join("bin").join("larp.exe");
    if !larp_exe.is_file() {
        return NvProfileStatus::default();
    }

    let mut cmd = Command::new(&larp_exe);
    cmd.arg("nv-profile")
        .current_dir(larp_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(output) = cmd.output() else {
        return NvProfileStatus::default();
    };
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let low = combined.to_ascii_lowercase();
    if low.contains("nvapi64.dll") || low.contains("no nvidia driver") {
        return NvProfileStatus {
            has_nvidia_driver: false,
            heap_mb: 0,
            ok: true,
            raw_output: combined,
        };
    }

    let mb_re = Regex::new(r"(?i)(\d+)\s*Mi?B").unwrap();
    let heap_mb = mb_re
        .captures(&combined)
        .and_then(|c| c[1].parse::<i32>().ok())
        .unwrap_or(0);
    let ok = output.status.success() && heap_mb >= 1024;
    NvProfileStatus {
        has_nvidia_driver: true,
        heap_mb,
        ok,
        raw_output: combined,
    }
}

/// Applies the 1024 MiB NVIDIA shader heap profile via elevated `larp.exe nv-profile --mb 1024`.
pub fn apply_nv_profile_1024(larp_root: &Path) -> Result<(), String> {
    let larp_exe = larp_root.join("bin").join("larp.exe");
    if !larp_exe.is_file() {
        return Err(format!("未找到 {}", larp_exe.display()));
    }
    let ps_cmd = format!(
        "Start-Process -FilePath '{}' -ArgumentList 'nv-profile','--mb','1024' -WorkingDirectory '{}' -Verb RunAs -Wait",
        larp_exe.display().to_string().replace('\'', "''"),
        larp_root.display().to_string().replace('\'', "''"),
    );
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-Command", &ps_cmd]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let status = cmd
        .status()
        .map_err(|e| format!("提权应用 nv-profile 失败: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("未能完成管理员提权修复".to_string())
    }
}

/// Applies elevated Windows stability fixes: system-managed pagefile and/or `TdrDelay = 15`.
pub fn apply_system_stability_fix(fix_pagefile: bool, fix_tdr: bool) -> Result<String, String> {
    if !fix_pagefile && !fix_tdr {
        return Ok("当前虚拟内存与显卡 TDR 超时均已处于安全状态，无需修改。".to_string());
    }
    let mut parts: Vec<&str> = Vec::new();
    let mut inner_cmds: Vec<&str> = Vec::new();
    if fix_pagefile {
        inner_cmds.push(
            "$cs = Get-CimInstance Win32_ComputerSystem -ErrorAction SilentlyContinue; if ($cs -and -not $cs.AutomaticManagedPagefile) { $cs | Set-CimInstance -Property @{ AutomaticManagedPagefile = $true } | Out-Null }",
        );
        parts.push("系统自动管理虚拟内存分页文件");
    }
    if fix_tdr {
        inner_cmds.push(
            "$k = 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers'; if (-not (Test-Path $k)) { New-Item -Path $k -Force | Out-Null }; Set-ItemProperty -Path $k -Name TdrDelay -Value 15 -Type DWord; Set-ItemProperty -Path $k -Name TdrDdiDelay -Value 15 -Type DWord",
        );
        parts.push("显卡 TdrDelay/TdrDdiDelay 15 秒防掉驱动");
    }
    let script = inner_cmds.join("; ");
    let encoded_script = script.replace('\'', "''");
    let launch_cmd = format!(
        "Start-Process -FilePath 'powershell.exe' -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-Command','{encoded_script}' -Verb RunAs -Wait"
    );

    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-Command", &launch_cmd]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let status = cmd
        .status()
        .map_err(|e| format!("提权执行系统稳定性修复失败: {e}"))?;
    if status.success() {
        crate::logger::log_info(&format!(
            "applied system stability fix: pagefile={}, tdr={}",
            fix_pagefile, fix_tdr
        ));
        Ok(format!(
            "已写入：{}（建议重启一次电脑使其完全生效）",
            parts.join(" + ")
        ))
    } else {
        Err("已取消管理员权限授权，未修改系统设置。".to_string())
    }
}

/// Spawns `bin/larp.exe` (normal, preload, or translate), streams ANSI-stripped stdout/stderr
/// to `logs/play.log` or `logs/translate.log`, and watches exit code to emit `"crashDiag"` on
/// unexpected non-zero exit.
pub fn spawn_larp_process(
    larp_root: &Path,
    cfg: &LauncherConfig,
    is_translate: bool,
    preload: bool,
    emit: Option<EventCallback>,
) -> Result<u32, String> {
    if is_larp_running() {
        return Err("larp.exe 已在运行中，请先停止当前实例。".to_string());
    }

    let larp_exe = larp_root.join("bin").join("larp.exe");
    if !larp_exe.is_file() {
        return Err(format!("未找到 {}", larp_exe.display()));
    }

    if resolve_game_exe(larp_root).is_none() {
        let _ = ensure_game_dir_auto_detected(larp_root, &crate::logger::resolve_exe_dir(), true);
    }
    let Some((game_dir, game_exe)) = resolve_game_exe(larp_root) else {
        return Err(
            "未找到有效的 GTA VI 游戏文件 (game_scarlett_master.exe)，请将启动器放在游戏根目录或点击「自动检测/选择目录」。"
                .to_string(),
        );
    };
    crate::logger::log_info(&format!(
        "spawning larp.exe: larp_root={}, game_dir={}, preload={}, mp={}",
        larp_root.display(),
        game_dir.display(),
        preload,
        cfg.multiplayer_enabled
    ));

    let is_nv = cfg
        .hardware_profile
        .eq_ignore_ascii_case("nvidia_rtx4060");
    if !preload && !is_translate && is_nv {
        let nv = check_nv_profile(larp_root);
        if nv.has_nvidia_driver && !nv.ok {
            if let Some(cb) = &emit {
                cb(
                    "nvProfileWarning",
                    json!({
                        "heapMb": nv.heap_mb,
                        "recommendedMb": 1024,
                        "message": format!(
                            "检测到本机 NVIDIA 显存着色器堆当前为 {}（低于 1024 MiB），RTX 4060 直接启动极易触发 0x887A0005 / -2005270523 闪退。",
                            if nv.heap_mb > 0 { format!("{} MiB", nv.heap_mb) } else { "默认 512 MiB".to_string() }
                        ),
                    }),
                );
            }
        }
    }

    let cache_dir = resolve_effective_cache_dir(larp_root, &cfg.custom_cache_dir);
    let data_title = larp_root.join("data").join("7952987A");
    let logs_dir = larp_root.join("logs");
    fs::create_dir_all(&cache_dir).map_err(|e| format!("创建 cache 目录失败: {e}"))?;
    fs::create_dir_all(&data_title).map_err(|e| format!("创建 data 目录失败: {e}"))?;
    fs::create_dir_all(&logs_dir).map_err(|e| format!("创建 logs 目录失败: {e}"))?;

    let log_path = if is_translate {
        logs_dir.join("translate.log")
    } else {
        logs_dir.join("play.log")
    };
    let log_file = File::create(&log_path)
        .map_err(|e| format!("创建日志文件失败 ({}): {e}", log_path.display()))?;
    let log_writer = Arc::new(Mutex::new(BufWriter::new(log_file)));

    if let Ok(mut live) = live_lines_buf().lock() {
        live.clear();
    }
    USER_STOPPING.store(false, Ordering::Release);

    let mut cmd = Command::new(&larp_exe);
    cmd.current_dir(larp_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    for (k, _) in std::env::vars() {
        if starts_with_ascii_ci(&k, "LARP_") {
            cmd.env_remove(&k);
        }
    }

    let env_map = build_launch_env(larp_root, cfg, is_translate, preload);
    for (k, v) in env_map {
        cmd.env(k, v);
    }

    if is_translate {
        cmd.args(["translate", "--pipelines", "--list", "--jobs", "12"]);
        cmd.arg(&game_dir);
    } else {
        cmd.arg("run");
        cmd.arg(&game_exe);
        cmd.args(["--execute", "--console", &cfg.console]);
        if cfg.stream_budget != "default" {
            cmd.args(["--stream-budget", &cfg.stream_budget]);
        }
        cmd.arg("--");
        if cfg.skip_intro {
            cmd.arg("-skipToIIS");
        }
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 larp.exe 失败: {e}"))?;
    let pid = child.id();

    let stdout_handle = child.stdout.take().map(|out| {
        let writer = Arc::clone(&log_writer);
        std::thread::spawn(move || pump_log_stream(out, writer))
    });
    let stderr_handle = child.stderr.take().map(|err| {
        let writer = Arc::clone(&log_writer);
        std::thread::spawn(move || pump_log_stream(err, writer))
    });

    let play_log_path = logs_dir.join("play.log");
    std::thread::spawn(move || {
        let status = child.wait();
        if let Some(h) = stdout_handle {
            let _ = h.join();
        }
        if let Some(h) = stderr_handle {
            let _ = h.join();
        }
        if let Ok(mut w) = log_writer.lock() {
            let _ = w.flush();
        }

        let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
        let stopped_by_user = USER_STOPPING.swap(false, Ordering::AcqRel);

        if let Some(cb) = &emit {
            cb(
                "processExited",
                json!({
                    "pid": pid,
                    "exitCode": code,
                    "isTranslate": is_translate,
                    "preload": preload,
                }),
            );
        }

        if !is_translate && !preload && !stopped_by_user && code != 0 {
            let tail = read_log_tail_shared(&play_log_path, 80);
            let commit_info = get_system_commit_info();
            let diag = analyze_larp_crash(code, &tail, &commit_info);
            if let Some(cb) = &emit {
                cb(
                    "crashDiag",
                    json!({
                        "title": diag.title,
                        "code": diag.code,
                        "cause": diag.cause,
                        "suggestion": diag.suggestion,
                    }),
                );
            }
        }
    });

    Ok(pid)
}

/// Gracefully requests all running `larp.exe` processes to close (waiting up to 5 seconds
/// so compiled shader pipeline caches flush to disk), then forcefully terminates any remainder.
/// Returns the number of processes stopped.
pub fn stop_larp_processes() -> Result<usize, String> {
    let pids = list_larp_pids();
    if pids.is_empty() {
        return Ok(0);
    }

    USER_STOPPING.store(true, Ordering::Release);
    let stopped_count = pids.len();

    for pid in pids {
        stop_single_pid_gracefully(pid);
    }

    Ok(stopped_count)
}

/// Returns `true` if any `larp.exe` process is currently running.
pub fn is_larp_running() -> bool {
    !list_larp_pids().is_empty()
}

/// Lists PIDs of all currently running `larp.exe` processes.
pub fn list_larp_pids() -> Vec<u32> {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("tasklist");
        cmd.args(["/FI", "IMAGENAME eq larp.exe", "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW);
        let Ok(out) = cmd.output() else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let mut pids = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if !trimmed.starts_with('"') {
                continue;
            }
            let cols: Vec<&str> = trimmed.split("\",\"").collect();
            if cols.len() >= 2 {
                let image = cols[0].trim_matches('"');
                if image.eq_ignore_ascii_case("larp.exe")
                    && let Ok(pid) = cols[1].trim_matches('"').parse::<u32>()
                {
                    pids.push(pid);
                }
            }
        }
        pids
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Reads Windows physical memory, pagefile, and system commit limit via `GlobalMemoryStatusEx`.
pub fn get_system_commit_info() -> CommitInfo {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        let mut mem = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let ok = unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok();
        if ok && mem.ullTotalPhys > 0 {
            const GB: f64 = 1024.0 * 1024.0 * 1024.0;
            let ram_gb = mem.ullTotalPhys as f64 / GB;
            let commit_limit_gb = mem.ullTotalPageFile as f64 / GB;
            let commit_avail_gb = mem.ullAvailPageFile as f64 / GB;
            let commit_used_gb = (commit_limit_gb - commit_avail_gb).max(0.0);
            let page_file_gb = (commit_limit_gb - ram_gb).max(0.0);
            let is_low_page_file = ram_gb <= 18.0 && commit_limit_gb < ram_gb + 14.0;
            return CommitInfo {
                ram_total_gb: ram_gb,
                page_file_total_gb: page_file_gb,
                commit_limit_gb,
                commit_used_gb,
                is_low_page_file,
            };
        }
    }
    CommitInfo::default()
}

/// Analyzes an unexpected `larp.exe` exit code and log tail against known crash signatures.
pub fn analyze_larp_crash(
    exit_code: i32,
    log_lines: &[String],
    commit_info: &CommitInfo,
) -> CrashDiagResult {
    let joined_lower = log_lines.join("\n").to_ascii_lowercase();

    if exit_code == -2005270523
        || joined_lower.contains("-2005270523")
        || joined_lower.contains("0x887a0005")
        || joined_lower.contains("device_removed")
    {
        return CrashDiagResult {
            title: "显卡驱动超时 / Device Removed".to_string(),
            code: format!("退出码 {exit_code} (0x887A0005)"),
            cause: "GPU 渲染管线响应超时或显存突发超限导致 Windows 重置显卡驱动。常见于 RTX 4060 / 8-10GB 显卡高负载场景。".to_string(),
            suggestion: "建议：切回「低温静音」或「智能 60」档，确认已开 TdrDelay>=15s，并在「配置 → 优化配置」开启 6G/默认显存控制。".to_string(),
        };
    }

    if joined_lower.contains("+0x2473e88") {
        return CrashDiagResult {
            title: "渲染目标 Alias Pool 溢出".to_string(),
            code: format!("偏移 +0x2473e88 (退出码 {exit_code})"),
            cause: "4K 全极高画质下渲染目标池超过 2 GiB 保留上限导致启动阶段秒退 (#4585)。".to_string(),
            suggestion: "建议：升级至 LarpCity v1.3.1-rc.3 及以上版本（已扩容至 4 GiB），或将显示分辨率调回 1K / 1440P。".to_string(),
        };
    }

    if joined_lower.contains("+0x2279daa") {
        return CrashDiagResult {
            title: "流式纹理预算枯竭卡死".to_string(),
            code: format!("偏移 +0x2279daa (退出码 {exit_code})"),
            cause: "stream_budget 设置过低导致流式加载等待超时并在剧情切换处触发断点退出。".to_string(),
            suggestion: "建议：进入「配置 → 优化配置」，将显存流预算改回「官方自动 / default」（不要手填过小数值）。".to_string(),
        };
    }

    if joined_lower.contains("outofmemory")
        || joined_lower.contains("commit")
        || commit_info.is_low_page_file
    {
        return CrashDiagResult {
            title: "系统虚拟内存 / 提交上限不足".to_string(),
            code: format!(
                "退出码 {exit_code} (Commit {:.1}/{:.1} GB)",
                commit_info.commit_used_gb, commit_info.commit_limit_gb
            ),
            cause: "Windows 将所有显存计入系统提交总量；物理内存 16GB 且虚拟内存过小时分配将失败并闪退。".to_string(),
            suggestion: "建议：在系统高级设置中将虚拟内存设为「系统管理的大小」或固定至少 16 GB，所在盘保持在 SSD 上并留足空间。".to_string(),
        };
    }

    CrashDiagResult {
        title: "游戏异常退出诊断".to_string(),
        code: format!("退出码 {exit_code} (0x{:08X})", exit_code as u32),
        cause: "未命中已知特定偏移；可能与模组脚本冲突、超分插件或显卡驱动瞬态异常有关。".to_string(),
        suggestion: "建议：检查右侧抽屉内 play.log 末尾日志，或点击「打包日志」保存完整运行报告。".to_string(),
    }
}

/// Runs built-in self-checks for `analyze_larp_crash`.
pub fn run_crash_diag_self_check() -> bool {
    let empty_commit = CommitInfo::default();
    let d1 = analyze_larp_crash(-2005270523, &[], &empty_commit);
    let d2 = analyze_larp_crash(
        0x8000_0003_u32 as i32,
        &["fault at +0x2473e88".to_string()],
        &empty_commit,
    );
    let d3 = analyze_larp_crash(
        0x8000_0003_u32 as i32,
        &["crash +0x2279daa stream wait".to_string()],
        &empty_commit,
    );
    let low_commit = CommitInfo {
        ram_total_gb: 16.0,
        page_file_total_gb: 4.0,
        commit_limit_gb: 20.0,
        commit_used_gb: 18.5,
        is_low_page_file: true,
    };
    let d4 = analyze_larp_crash(-1, &[], &low_commit);

    d1.title.contains("Device Removed")
        && d2.code.contains("+0x2473e88")
        && d3.code.contains("+0x2279daa")
        && d4.title.contains("虚拟内存")
}

fn pump_log_stream<R: Read>(reader: R, writer: Arc<Mutex<BufWriter<File>>>) {
    let ansi_re = ansi_regex();
    let buf_reader = BufReader::new(reader);
    for line_res in buf_reader.lines() {
        let Ok(line) = line_res else {
            break;
        };
        let clean = ansi_re.replace_all(&line, "").into_owned();
        if let Ok(mut w) = writer.lock() {
            let _ = writeln!(w, "{clean}");
            let _ = w.flush();
        }
        if let Ok(mut live) = live_lines_buf().lock() {
            live.push_back(clean);
            while live.len() > 120 {
                live.pop_front();
            }
        }
    }
}

#[cfg(windows)]
fn stop_single_pid_gracefully(pid: u32) {
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let target_pid = lparam.0 as u32;
        let mut win_pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
            if win_pid == target_pid {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(pid as isize));
    }

    let Ok(handle) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) })
    else {
        return;
    };

    // Wait up to 5000 ms for WAIT_OBJECT_0 (0)
    let wait_res = unsafe { WaitForSingleObject(handle, 5000) };
    if wait_res.0 != 0 {
        unsafe {
            let _ = TerminateProcess(handle, 1);
            let _ = WaitForSingleObject(handle, 1500);
        }
    }
    unsafe {
        let _ = CloseHandle(handle);
    }
}

#[cfg(not(windows))]
fn stop_single_pid_gracefully(_pid: u32) {}

fn normalize_preload_threads(raw: &str) -> String {
    let t = raw.trim().to_ascii_lowercase();
    if t.is_empty() {
        return "auto".to_string();
    }
    if matches!(
        t.as_str(),
        "auto" | "default" | "max" | "high" | "medium" | "low"
    ) || t.bytes().all(|b| b.is_ascii_digit())
    {
        t
    } else {
        "auto".to_string()
    }
}

fn copy_dir_recursive(src_dir: &Path, dst_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dst_dir)
        .map_err(|e| format!("创建目录失败 ({}): {e}", dst_dir.display()))?;
    let entries = fs::read_dir(src_dir)
        .map_err(|e| format!("读取目录失败 ({}): {e}", src_dir.display()))?;
    for entry in entries.flatten() {
        let src_path = entry.path();
        let dst_path = dst_dir.join(entry.file_name());
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if src_path.is_file() {
            if dst_path.exists() {
                if let Ok(meta) = fs::metadata(&dst_path) {
                    let mut p = meta.permissions();
                    if p.readonly() {
                        p.set_readonly(false);
                        let _ = fs::set_permissions(&dst_path, p);
                    }
                }
            }
            fs::copy(&src_path, &dst_path).map_err(|e| {
                format!(
                    "复制文件失败 ({} -> {}): {e}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }
    Ok(())
}

fn add_dir_to_zip(
    zip: &mut ZipWriter<File>,
    src_dir: &Path,
    prefix_in_zip: &str,
    opts: SimpleFileOptions,
) -> Result<(), String> {
    for entry in WalkDir::new(src_dir).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(src_dir) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str.eq_ignore_ascii_case("settings.ini") {
            continue;
        }
        let zip_name = format!("{prefix_in_zip}/{rel_str}");
        add_file_to_zip(zip, path, &zip_name, opts)?;
    }
    Ok(())
}

fn add_file_to_zip(
    zip: &mut ZipWriter<File>,
    file_path: &Path,
    name_in_zip: &str,
    opts: SimpleFileOptions,
) -> Result<(), String> {
    zip.start_file(name_in_zip, opts)
        .map_err(|e| format!("写入 ZIP 条目失败 ({name_in_zip}): {e}"))?;
    let mut f = File::open(file_path)
        .map_err(|e| format!("读取文件失败 ({}): {e}", file_path.display()))?;
    std::io::copy(&mut f, zip).map_err(|e| format!("压缩文件失败 ({name_in_zip}): {e}"))?;
    Ok(())
}

fn ansi_regex() -> &'static Regex {
    static ANSI_RE: OnceLock<Regex> = OnceLock::new();
    ANSI_RE.get_or_init(|| Regex::new(r"\x1B\[[0-9;]*[A-Za-z]").unwrap())
}

fn is_safe_single_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
}

fn starts_with_ascii_ci(haystack: &str, prefix: &str) -> bool {
    haystack
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(prefix.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn auto_detect_finds_game_in_same_exe_root_and_sibling() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("larp_autodetect_test_{nonce}"));

        // Case 1: exe_dir itself IS the game root (same root directory)
        let same_root = base.join("same_root");
        let larp1 = same_root.join("Larp");
        fs::create_dir_all(&larp1).unwrap();
        fs::write(same_root.join(GAME_MAIN_EXE), b"MZ").unwrap();
        let found1 = ensure_game_dir_auto_detected(&larp1, &same_root, false);
        assert_eq!(found1.as_deref(), Some(same_root.as_path()));
        assert!(resolve_game_exe(&larp1).is_some());

        // Case 2: sibling game folder under shared parent
        let shared = base.join("shared_parent");
        let larp2 = shared.join("Larp");
        let sib_game = shared.join("GTA6.Xbox.CYBERLEEK");
        fs::create_dir_all(&larp2).unwrap();
        fs::create_dir_all(&sib_game).unwrap();
        fs::write(sib_game.join(GAME_MAIN_EXE), b"MZ").unwrap();
        let found2 = ensure_game_dir_auto_detected(&larp2, &larp2, false);
        assert_eq!(found2.as_deref(), Some(sib_game.as_path()));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn builtin_save_seeds_empty_root_and_preserves_existing_saves() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("larp_builtin_save_test_{nonce}"));

        // 1. Empty root gets both snapshot and active cleared save (without settings.ini)
        let empty_root = base.join("empty");
        fs::create_dir_all(&empty_root).unwrap();
        let (snap1, act1) = seed_builtin_save_if_needed(&empty_root).unwrap();
        assert!(snap1);
        assert!(act1);
        assert!(has_active_save_files(&empty_root));
        assert!(empty_root
            .join("save-backups")
            .join(BUILTIN_SAVE_SNAPSHOT_NAME)
            .join("saves")
            .is_dir());
        assert!(!empty_root
            .join("data")
            .join("7952987A")
            .join("settings.ini")
            .exists());

        // 2. Existing user save is preserved on auto-seed, and backed up before explicit install
        let custom_root = base.join("existing");
        let custom_save = custom_root
            .join("data")
            .join("7952987A")
            .join("saves")
            .join("custom_slot.bin");
        fs::create_dir_all(custom_save.parent().unwrap()).unwrap();
        fs::write(&custom_save, b"user_save_data").unwrap();
        let (snap2, act2) = seed_builtin_save_if_needed(&custom_root).unwrap();
        assert!(snap2);
        assert!(!act2);
        assert_eq!(fs::read(&custom_save).unwrap(), b"user_save_data");

        install_builtin_save(&custom_root).unwrap();
        assert!(!custom_save.exists());
        assert!(has_active_save_files(&custom_root));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_resolve_effective_cache_dir_and_normalize() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("larp_cache_norm_test_{nonce}"));
        let root = base.join("Larp");
        let old_larp = base.join("OldLarp");
        let old_cache = old_larp.join("cache");
        fs::create_dir_all(old_cache.join("pipelines")).unwrap();
        fs::create_dir_all(&root).unwrap();

        assert_eq!(resolve_effective_cache_dir(&root, ""), root.join("cache"));
        assert_eq!(
            resolve_effective_cache_dir(&root, &base.join("nonexistent").to_string_lossy()),
            root.join("cache")
        );
        assert_eq!(
            resolve_effective_cache_dir(&root, &old_cache.to_string_lossy()),
            old_cache
        );

        assert_eq!(
            normalize_cache_dir_selection(&old_larp).as_deref(),
            Some(old_cache.as_path())
        );
        assert_eq!(
            normalize_cache_dir_selection(&old_cache).as_deref(),
            Some(old_cache.as_path())
        );
        assert!(normalize_cache_dir_selection(&root).is_none());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_inspect_and_auto_bind_previous_pipeline_cache_cold_vs_warm() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("larp_cache_autobind_{nonce}"));

        // Old Larp folder with warm pipeline cache
        let old_larp = base.join("LarpOld");
        let old_pipe = old_larp.join("cache").join("pipelines");
        fs::create_dir_all(old_pipe.join("blobs-windows-v1-test")).unwrap();
        fs::write(old_pipe.join("blobs-windows-v1-test").join("01.bin"), b"blob").unwrap();
        fs::write(old_pipe.join("drawn-pipelines.txt"), b"p1\np2\np3\n").unwrap();
        fs::write(old_pipe.join("created-pipelines.bin"), vec![0u8; 256 * 1024]).unwrap();
        fs::write(old_larp.join("BUILD.txt"), b"LarpCity v1.3.1-amd-rc.3 - Test\n").unwrap();

        let inspected = inspect_cache_dir(&old_larp.join("cache"));
        assert!(inspected.is_warm);
        assert_eq!(inspected.blobs_dir_count, 1);
        assert_eq!(inspected.drawn_pipelines, 3);
        assert!(inspected.pipelines_bin_mb >= 0.2);

        // Cold new Larp folder auto-binds the warm sibling cache
        let cold_larp = base.join("LarpNew");
        fs::create_dir_all(&cold_larp).unwrap();
        let mut cfg_cold = LauncherConfig::default();
        let bound = auto_bind_previous_pipeline_cache_if_cold(&cold_larp, &cold_larp, &mut cfg_cold, false);
        assert!(bound.is_some());
        assert_eq!(
            PathBuf::from(&cfg_cold.custom_cache_dir),
            old_larp.join("cache")
        );

        // Warm target Larp folder must NOT be overwritten
        let warm_larp = base.join("LarpAlreadyWarm");
        let warm_pipe = warm_larp.join("cache").join("pipelines");
        fs::create_dir_all(&warm_pipe).unwrap();
        fs::write(warm_pipe.join("drawn-pipelines.txt"), b"existing_pipeline\n").unwrap();
        let mut cfg_warm = LauncherConfig::default();
        let bound_warm = auto_bind_previous_pipeline_cache_if_cold(&warm_larp, &warm_larp, &mut cfg_warm, false);
        assert!(bound_warm.is_none());
        assert!(cfg_warm.custom_cache_dir.is_empty());

        let _ = fs::remove_dir_all(&base);
    }
}
