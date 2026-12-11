use crate::types::LauncherConfig;
use regex::Regex;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

fn stream_budget_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(default|[1-9][0-9]{0,6})$").expect("valid stream_budget regex"))
}

fn preload_digits_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d+$").expect("valid preload_digits regex"))
}

fn frame_rate_line_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*frame_rate\s*=").expect("valid frame_rate regex"))
}

fn stream_budget_line_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*stream_budget\s*=").expect("valid stream_budget line regex"))
}

fn build_tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)LarpCity\s+(v[^\s]+)").expect("valid build_tag regex"))
}

/// Normalize hardware profile identifier to `"nvidia_rtx4060"` or `"amd_rx6750gre"`.
pub fn normalize_profile(profile: &str) -> &'static str {
    if profile.trim().eq_ignore_ascii_case("nvidia_rtx4060") {
        "nvidia_rtx4060"
    } else {
        "amd_rx6750gre"
    }
}

#[derive(Debug, Clone)]
pub struct GpuTierInfo {
    pub vendor: &'static str,       // "NVIDIA" | "AMD" | "INTEL"
    pub channel: crate::types::UpdateChannel,
    pub tier: &'static str,         // "flagship" | "high_mid" | "mainstream"
    pub tier_label: String,
    pub legacy_profile: &'static str,
}

/// Detect GPU vendor & VRAM tier automatically for universal single-binary tuning.
pub fn detect_gpu_tier(gpu_name: &str, vram_mb: f64) -> GpuTierInfo {
    let lower = gpu_name.to_ascii_lowercase();
    let vendor = if lower.contains("nvidia") || lower.contains("rtx") || lower.contains("geforce") {
        "NVIDIA"
    } else if lower.contains("intel") || lower.contains("arc") {
        "INTEL"
    } else {
        "AMD"
    };
    let channel = match vendor {
        "NVIDIA" => crate::types::UpdateChannel::Nvidia,
        "INTEL" => crate::types::UpdateChannel::IntelArc,
        _ => crate::types::UpdateChannel::Amd,
    };
    let is_flagship_name = lower.contains("4090")
        || lower.contains("5090")
        || lower.contains("4080")
        || lower.contains("5080")
        || lower.contains("7900")
        || lower.contains("9070 xt");
    let tier = if vram_mb >= 15000.0 || is_flagship_name {
        "flagship"
    } else if vram_mb >= 9500.0 || lower.contains("4070") || lower.contains("6750") || lower.contains("b580") {
        "high_mid"
    } else {
        "mainstream"
    };
    let legacy_profile = if vendor == "NVIDIA" {
        "nvidia_rtx4060"
    } else {
        "amd_rx6750gre"
    };
    let vram_gb = if vram_mb > 0.0 {
        format!("{:.0}GB", (vram_mb / 1024.0).round())
    } else {
        "Auto".to_string()
    };
    let tier_desc = match tier {
        "flagship" => "旗舰卡 2K/4K Series-X 通道",
        "high_mid" => "中高显存满血通道",
        _ => "主流 8GB 防爆显存通道",
    };
    GpuTierInfo {
        vendor,
        channel,
        tier,
        tier_label: format!("{vendor} {vram_gb} · {tier_desc}"),
        legacy_profile,
    }
}

/// Detects NVIDIA Ada/Blackwell (RTX 40/50 series) cards with hardware Optical Flow FG.
pub fn is_rtx_40_or_50_gpu(gpu_name: &str) -> bool {
    let lower = gpu_name.to_ascii_lowercase();
    [
        "rtx 4050", "rtx 4060", "rtx 4070", "rtx 4080", "rtx 4090", "rtx 5050", "rtx 5060",
        "rtx 5070", "rtx 5080", "rtx 5090", "rtx 40", "rtx 50",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// Universal all-GPU auto preset tuner (RTX 4090 / 5090 / 4070 / 4060 / RX 9070 / 7900 / 6750 GRE / Intel Arc).
pub fn apply_universal_auto_preset(cfg: &mut LauncherConfig, gpu_name: &str, vram_mb: f64, preset_key: &str) {
    let info = detect_gpu_tier(gpu_name, vram_mb);
    apply_hardware_profile_preset(cfg, info.legacy_profile, preset_key);
    cfg.fg_launcher_override = false;
    cfg.stream_budget = "default".into();
    cfg.upscaler = match info.vendor {
        "NVIDIA" => "dlss".to_string(),
        _ => "fsr".to_string(),
    };
    let has_nv_hw_fg = info.vendor == "NVIDIA" && is_rtx_40_or_50_gpu(gpu_name);

    match info.tier {
        "flagship" => {
            cfg.console = "series-x".into();
            cfg.resolution = "2560x1440".into();
            cfg.display_mode = "fullscreen".into();
            cfg.frame_rate = "60".into();
            cfg.texture_detail = "default".into();
            cfg.kept_mips_mb = "1024".into();
            cfg.preload_threads = "8".into();
            cfg.upscaler_scale = "quality".into();
            if info.vendor == "NVIDIA" {
                cfg.sharpening = "0.25".into();
                cfg.frame_generator = if has_nv_hw_fg { "dlss".into() } else { "off".into() };
                cfg.frame_generation = if has_nv_hw_fg { "2x".into() } else { "off".into() };
            } else {
                cfg.sharpening = "0.4".into();
                cfg.frame_generator = "fsr".into();
                cfg.frame_generation = "2x".into();
            }
        }
        "high_mid" => {
            cfg.console = "series-s".into();
            cfg.resolution = "1920x1080".into();
            cfg.display_mode = "fullscreen_1k".into();
            cfg.frame_rate = "60".into();
            cfg.texture_detail = "default".into();
            cfg.kept_mips_mb = "512".into();
            cfg.preload_threads = "6".into();
            cfg.upscaler_scale = "quality".into();
            if info.vendor == "NVIDIA" {
                cfg.sharpening = "0.25".into();
                cfg.frame_generator = if has_nv_hw_fg { "dlss".into() } else { "off".into() };
                cfg.frame_generation = if has_nv_hw_fg { "2x".into() } else { "off".into() };
            } else {
                cfg.sharpening = "0.5".into();
                cfg.frame_generator = "fsr".into();
                cfg.frame_generation = "2x".into();
            }
        }
        _ => {
            cfg.console = "series-s".into();
            cfg.resolution = "1920x1080".into();
            cfg.display_mode = "fullscreen_1k".into();
            cfg.texture_detail = "1 level down".into();
            cfg.kept_mips_mb = "256".into();
            if info.vendor == "NVIDIA" {
                cfg.upscaler = "dlss".into();
                cfg.upscaler_scale = "quality".into();
                cfg.sharpening = "0.25".into();
                cfg.reflex = "on".into();
                cfg.preload_threads = "1".into();
                if has_nv_hw_fg {
                    cfg.frame_rate = "40".into();
                    cfg.frame_generator = "dlss".into();
                    cfg.frame_generation = "2x".into();
                } else {
                    cfg.frame_rate = "60".into();
                    cfg.frame_generator = "off".into();
                    cfg.frame_generation = "off".into();
                }
            } else {
                cfg.upscaler = "fsr".into();
                cfg.upscaler_scale = "balanced".into();
                cfg.sharpening = "0.4".into();
                cfg.preload_threads = "4".into();
                cfg.frame_rate = "40".into();
                cfg.frame_generator = "fsr".into();
                cfg.frame_generation = "2x".into();
            }
        }
    }
}

/// Infer the hardware profile identifier from a GPU adapter name string.
pub fn detect_profile_from_gpu_name(gpu_name: &str) -> &'static str {
    let lower = gpu_name.to_ascii_lowercase();
    if lower.contains("nvidia") || lower.contains("rtx") || lower.contains("geforce") {
        "nvidia_rtx4060"
    } else if lower.contains("amd") || lower.contains("radeon") {
        "amd_rx6750gre"
    } else {
        "amd_rx6750gre"
    }
}

/// Normalize `preload_threads` to an allowed keyword or integer string, defaulting to `"auto"`.
pub fn normalize_preload_threads(raw: &str) -> String {
    let t = raw.trim().to_ascii_lowercase();
    if t.is_empty() {
        return "auto".to_string();
    }
    match t.as_str() {
        "auto" | "default" | "max" | "high" | "medium" | "low" => t,
        _ if preload_digits_regex().is_match(&t) => t,
        _ => "auto".to_string(),
    }
}

/// Apply one of the built-in hardware profile presets (`cool_60`, `balanced_60`, `official`).
pub fn apply_hardware_profile_preset(cfg: &mut LauncherConfig, profile: &str, preset_key: &str) {
    let norm_profile = normalize_profile(profile);
    cfg.hardware_profile = norm_profile.to_string();
    cfg.active_preset = preset_key.to_string();

    if norm_profile == "nvidia_rtx4060" {
        match preset_key {
            "cool_60" => {
                cfg.console = "series-s".into();
                cfg.frame_rate = "30".into();
                cfg.stream_budget = "2000".into();
                cfg.display_mode = "windowed".into();
                cfg.resolution = "1920x1080".into();
                cfg.upscaler = "dlss".into();
                cfg.upscaler_scale = "quality".into();
                cfg.sharpening = "0.2".into();
                cfg.frame_generator = "dlss".into();
                cfg.frame_generation = "2x".into();
                cfg.fg_backend = "ngx".into();
                cfg.fg_launcher_override = false;
                cfg.mfg_unlocker = false;
                cfg.no_tearing = false;
                cfg.reflex = "on".into();
                cfg.texture_detail = "default".into();
                cfg.kept_mips_mb = "256".into();
                cfg.nvidia_shadow_replace = "auto".into();
                cfg.pipeline_wait_ms = "4".into();
                cfg.dstorage_staging_mb = "64".into();
                cfg.preload_threads = "1".into();
                cfg.pipeline_hold_priority = "below".into();
                cfg.keep_drawn_pipelines = false;
                cfg.keep_world_load = false;
                cfg.opt_copy_batch = false;
                cfg.pipeline_blobs_memory_mb = "128".into();
                cfg.audio_lock = true;
                cfg.d3d12_dred = false;
                cfg.byte_views_off = false;
                cfg.agility_off = false;
                cfg.skip_intro = true;
            }
            "official" => {
                cfg.console = "series-s".into();
                cfg.frame_rate = "60".into();
                cfg.stream_budget = "default".into();
                cfg.display_mode = "windowed".into();
                cfg.resolution = "1920x1080".into();
                cfg.upscaler = "f10".into();
                cfg.upscaler_scale = "f10".into();
                cfg.sharpening = "0.2".into();
                cfg.frame_generator = "f10".into();
                cfg.frame_generation = "f10".into();
                cfg.fg_backend = "ngx".into();
                cfg.fg_launcher_override = false;
                cfg.mfg_unlocker = false;
                cfg.no_tearing = false;
                cfg.reflex = "on".into();
                cfg.texture_detail = "default".into();
                cfg.kept_mips_mb = "default".into();
                cfg.nvidia_shadow_replace = "auto".into();
                cfg.pipeline_wait_ms = "0".into();
                cfg.dstorage_staging_mb = "32".into();
                cfg.preload_threads = "auto".into();
                cfg.pipeline_hold_priority = "below".into();
                cfg.keep_drawn_pipelines = false;
                cfg.keep_world_load = false;
                cfg.opt_copy_batch = false;
                cfg.pipeline_blobs_memory_mb = "128".into();
                cfg.audio_lock = true;
                cfg.d3d12_dred = false;
                cfg.byte_views_off = false;
                cfg.agility_off = false;
                cfg.skip_intro = true;
            }
            _ => {
                cfg.active_preset = "balanced_60".into();
                cfg.console = "series-s".into();
                cfg.frame_rate = "60".into();
                cfg.stream_budget = "2500".into();
                cfg.display_mode = "windowed".into();
                cfg.resolution = "1920x1080".into();
                cfg.upscaler = "dlss".into();
                cfg.upscaler_scale = "f10".into();
                cfg.sharpening = "0.2".into();
                cfg.frame_generator = "dlss".into();
                cfg.frame_generation = "f10".into();
                cfg.fg_backend = "ngx".into();
                cfg.fg_launcher_override = false;
                cfg.mfg_unlocker = false;
                cfg.no_tearing = false;
                cfg.reflex = "on".into();
                cfg.texture_detail = "default".into();
                cfg.kept_mips_mb = "256".into();
                cfg.nvidia_shadow_replace = "auto".into();
                cfg.pipeline_wait_ms = "8".into();
                cfg.dstorage_staging_mb = "64".into();
                cfg.preload_threads = "auto".into();
                cfg.pipeline_hold_priority = "below".into();
                cfg.keep_drawn_pipelines = false;
                cfg.keep_world_load = false;
                cfg.opt_copy_batch = false;
                cfg.pipeline_blobs_memory_mb = "128".into();
                cfg.audio_lock = true;
                cfg.d3d12_dred = false;
                cfg.byte_views_off = false;
                cfg.agility_off = false;
                cfg.skip_intro = true;
            }
        }
        return;
    }

    // AMD RX 6750 GRE 10GB
    match preset_key {
        "cool_60" => {
            cfg.console = "series-s".into();
            cfg.display_mode = "fullscreen_1k".into();
            cfg.resolution = "1920x1080".into();
            cfg.frame_rate = "30".into();
            cfg.stream_budget = "default".into();
            cfg.kept_mips_mb = "512".into();
            cfg.upscaler = "fsr".into();
            cfg.upscaler_scale = "f10".into();
            cfg.sharpening = "0.5".into();
            cfg.frame_generator = "fsr".into();
            cfg.frame_generation = "2x".into();
            cfg.fg_launcher_override = false;
            cfg.fg_external_mode = false;
            cfg.fsr_version = "3.1".into();
            cfg.fsr_fg_version = "auto".into();
            cfg.antilag2 = "default".into();
            cfg.no_tearing = false;
            cfg.even_pacing = false;
            cfg.pipeline_wait_ms = "8".into();
            cfg.dstorage_staging_mb = "64".into();
            cfg.preload_threads = "6".into();
            cfg.pipeline_hold_priority = "below".into();
            cfg.amd_no_live_quads = "all".into();
            cfg.opt_copy_batch = false;
            cfg.pipeline_blobs_memory_mb = "128".into();
            cfg.keep_drawn_pipelines = false;
            cfg.keep_world_load = false;
            cfg.quad_prewarm = false;
            cfg.audio_lock = true;
            cfg.d3d12_dred = false;
            cfg.skip_intro = true;
        }
        "balanced_60" => {
            cfg.frame_rate = "60".into();
            cfg.stream_budget = "3000".into();
            cfg.kept_mips_mb = "384".into();
            cfg.upscaler = "fsr".into();
            cfg.fsr_version = "3.1".into();
            cfg.sharpening = "0.3".into();
            cfg.frame_generator = "fsr".into();
            cfg.frame_generation = "off".into();
            cfg.fg_launcher_override = false;
            cfg.no_tearing = false;
            cfg.even_pacing = false;
            cfg.preload_threads = "10".into();
            cfg.pipeline_hold_priority = "normal".into();
            cfg.amd_no_live_quads = "all".into();
            cfg.opt_copy_batch = false;
            cfg.pipeline_blobs_memory_mb = "128".into();
            cfg.keep_drawn_pipelines = false;
            cfg.keep_world_load = false;
            cfg.quad_prewarm = false;
            cfg.audio_lock = true;
            cfg.d3d12_dred = false;
            cfg.skip_intro = true;
        }
        _ => {
            cfg.active_preset = "official".into();
            cfg.frame_rate = "60".into();
            cfg.stream_budget = "2500".into();
            cfg.kept_mips_mb = "256".into();
            cfg.upscaler = "fsr".into();
            cfg.fsr_version = "auto".into();
            cfg.frame_generator = "fsr".into();
            cfg.frame_generation = "f10".into();
            cfg.fg_launcher_override = false;
            cfg.no_tearing = false;
            cfg.even_pacing = false;
            cfg.preload_threads = "auto".into();
            cfg.pipeline_hold_priority = "below".into();
            cfg.amd_no_live_quads = "all".into();
            cfg.opt_copy_batch = false;
            cfg.pipeline_blobs_memory_mb = "default".into();
            cfg.keep_drawn_pipelines = false;
            cfg.keep_world_load = false;
            cfg.quad_prewarm = false;
            cfg.audio_lock = true;
            cfg.d3d12_dred = false;
            cfg.skip_intro = true;
        }
    }
}

fn load_json_file(path: &Path) -> LauncherConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        return LauncherConfig::default();
    };
    let trimmed = raw.trim_start_matches('\u{feff}');
    serde_json::from_str::<LauncherConfig>(trimmed).unwrap_or_default()
}

fn read_build_version_tag(larp_root: &Path) -> String {
    let build_file = larp_root.join("BUILD.txt");
    let Ok(content) = fs::read_to_string(build_file) else {
        return String::new();
    };
    if let Some(first_line) = content.lines().next()
        && let Some(caps) = build_tag_regex().captures(first_line.trim())
        && let Some(tag) = caps.get(1)
    {
        return tag.as_str().to_string();
    }
    String::new()
}

fn apply_options_ini_fallback(larp_root: &Path, cfg: &mut LauncherConfig) {
    let options_path = larp_root.join("options.ini");
    let Ok(content) = fs::read_to_string(options_path) else {
        return;
    };
    for raw in content.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key.eq_ignore_ascii_case("frame_rate") && matches!(val, "30" | "40" | "60") {
            cfg.frame_rate = val.to_string();
        } else if key.eq_ignore_ascii_case("stream_budget") && stream_budget_regex().is_match(val) {
            cfg.stream_budget = val.to_string();
        }
    }
}

/// Load `larpcity-ui-config.json`, falling back to legacy GPU configs, `BUILD.txt`, and `options.ini`.
pub fn load_unified(larp_root: &Path) -> LauncherConfig {
    let unified = larp_root.join("larpcity-ui-config.json");
    if unified.is_file() {
        let mut cfg = load_json_file(&unified);
        cfg.hardware_profile = normalize_profile(&cfg.hardware_profile).to_string();
        return cfg;
    }

    let amd_legacy = larp_root.join("rx6750gre-ui-config.json");
    if amd_legacy.is_file() {
        let mut cfg = load_json_file(&amd_legacy);
        cfg.hardware_profile = "amd_rx6750gre".to_string();
        return cfg;
    }

    let nv_legacy = larp_root.join("rtx4060-ui-config.json");
    if nv_legacy.is_file() {
        let mut cfg = load_json_file(&nv_legacy);
        cfg.hardware_profile = "nvidia_rtx4060".to_string();
        return cfg;
    }

    let mut def = LauncherConfig::default();
    let version_tag = read_build_version_tag(larp_root);
    let detected_profile = if version_tag.to_ascii_lowercase().contains("-amd") {
        "amd_rx6750gre"
    } else {
        "nvidia_rtx4060"
    };
    apply_hardware_profile_preset(&mut def, detected_profile, "cool_60");
    apply_options_ini_fallback(larp_root, &mut def);
    def
}

/// Persist `LauncherConfig` to `larpcity-ui-config.json` and sync `frame_rate`/`stream_budget` in `options.ini`.
pub fn save_unified(larp_root: &Path, cfg: &LauncherConfig) -> Result<(), String> {
    fs::create_dir_all(larp_root)
        .map_err(|e| format!("无法创建根目录 {}: {e}", larp_root.display()))?;

    let json_path = larp_root.join("larpcity-ui-config.json");
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("序列化配置 JSON 失败: {e}"))?;
    fs::write(&json_path, format!("{json}\n"))
        .map_err(|e| format!("写入 {} 失败: {e}", json_path.display()))?;

    let fr = match cfg.frame_rate.as_str() {
        "30" | "40" | "60" => cfg.frame_rate.as_str(),
        _ => "60",
    };
    let sb = if stream_budget_regex().is_match(&cfg.stream_budget) {
        cfg.stream_budget.as_str()
    } else {
        "2500"
    };

    let options_ini_path = larp_root.join("options.ini");
    if options_ini_path.is_file() {
        let raw = fs::read_to_string(&options_ini_path)
            .map_err(|e| format!("读取 {} 失败: {e}", options_ini_path.display()))?;
        let mut lines: Vec<String> = raw.lines().map(|l| l.trim_end_matches('\r').to_string()).collect();
        let mut saw_fr = false;
        let mut saw_sb = false;
        for line in &mut lines {
            if frame_rate_line_regex().is_match(line) {
                *line = format!("frame_rate = {fr}");
                saw_fr = true;
            } else if stream_budget_line_regex().is_match(line) {
                *line = format!("stream_budget = {sb}");
                saw_sb = true;
            }
        }
        if !saw_fr {
            lines.push(format!("frame_rate = {fr}"));
        }
        if !saw_sb {
            lines.push(format!("stream_budget = {sb}"));
        }
        let out = format!("{}\r\n", lines.join("\r\n"));
        fs::write(&options_ini_path, out)
            .map_err(|e| format!("写入 {} 失败: {e}", options_ini_path.display()))?;
    } else {
        let ini = format!("; Managed by LarpCity-Launcher\r\nframe_rate = {fr}\r\nstream_budget = {sb}\r\n");
        fs::write(&options_ini_path, ini)
            .map_err(|e| format!("创建 {} 失败: {e}", options_ini_path.display()))?;
    }

    Ok(())
}

/// Map quick-optimize WebUI selections back onto `LauncherConfig`.
#[allow(clippy::too_many_arguments)]
pub fn opt_state_to_config(
    cfg: &mut LauncherConfig,
    thermal: &str,
    display: &str,
    upscale: &str,
    vram: &str,
    fg_override: bool,
    fg_engine: &str,
    fg_mult: &str,
    mfg_unlocker: bool,
    weather: bool,
    osd: bool,
) {
    let is_nv = normalize_profile(&cfg.hardware_profile) == "nvidia_rtx4060";
    cfg.active_preset = match thermal {
        "quiet" => "cool_60",
        "max" => "official",
        _ => "balanced_60",
    }
    .to_string();
    cfg.frame_rate = if thermal == "quiet" { "30" } else { "60" }.to_string();
    cfg.display_mode = match display {
        "win1k" => "windowed",
        "fs1k" => "fullscreen_1k",
        _ => "fullscreen",
    }
    .to_string();
    cfg.resolution = match display {
        "2k" => "2560x1440",
        "4k" => "3840x2160",
        _ => "1920x1080",
    }
    .to_string();

    cfg.fg_launcher_override = fg_override;
    let fg_active = if fg_override {
        let eng = fg_engine.trim().to_ascii_lowercase();
        let norm_fg = crate::fg_addons::normalize_fg_multiplier(&eng, fg_mult);
        match eng.as_str() {
            "off" => {
                cfg.fg_external_mode = false;
                cfg.frame_generation = "off".to_string();
                cfg.mfg_unlocker = false;
            }
            "external" => {
                cfg.fg_external_mode = true;
                cfg.frame_generation = "off".to_string();
                cfg.mfg_unlocker = false;
                if cfg.display_mode == "fullscreen" {
                    cfg.display_mode = "fullscreen_1k".to_string();
                }
            }
            "mvfg" | "fsr" | "ditto" | "dlss" => {
                cfg.fg_external_mode = false;
                cfg.frame_generator = eng.clone();
                cfg.frame_generation = norm_fg;
                cfg.mfg_unlocker = eng == "dlss" && mfg_unlocker;
            }
            _ => {
                cfg.fg_external_mode = false;
                cfg.frame_generation = "2x".to_string();
            }
        }
        !cfg.frame_generation.eq_ignore_ascii_case("off")
    } else {
        cfg.fg_external_mode = false;
        false
    };

    if upscale.eq_ignore_ascii_case("dittosr") {
        cfg.upscaler = "dittosr".to_string();
    } else if upscale.eq_ignore_ascii_case("native") {
        if fg_active {
            // LarpCity requires DLSS, FSR, or DittoSR upscaler enabled for FG; native 1:1 is kept via upscaler_scale.
            cfg.upscaler = if cfg.frame_generator.eq_ignore_ascii_case("ditto") {
                "dittosr".to_string()
            } else if is_nv {
                "dlss".to_string()
            } else {
                "fsr".to_string()
            };
            cfg.upscaler_scale = "native".to_string();
        } else {
            cfg.upscaler = "off".to_string();
        }
    } else if upscale.eq_ignore_ascii_case("taa") {
        cfg.upscaler = if fg_active {
            if is_nv { "dlss".to_string() } else { "fsr".to_string() }
        } else {
            "taa".to_string()
        };
    } else {
        cfg.upscaler = if fg_override && cfg.frame_generator.eq_ignore_ascii_case("ditto") {
            "dittosr".to_string()
        } else if is_nv {
            "dlss".to_string()
        } else {
            "fsr".to_string()
        };
        if cfg.upscaler_scale == "native" {
            cfg.upscaler_scale = "f10".to_string();
        }
    }

    cfg.stream_budget = match vram {
        "safe" => "2500",
        "full" => "default",
        _ => "3000",
    }
    .to_string();
    cfg.osd_enabled = osd;

    // Keep LARP_WEATHER_FIX synchronized inside extra_env when toggled through quick-optimize.
    let existing_keys: Vec<String> = cfg
        .extra_env
        .keys()
        .filter(|k| k.eq_ignore_ascii_case("LARP_WEATHER_FIX"))
        .cloned()
        .collect();
    for k in existing_keys {
        cfg.extra_env.remove(&k);
    }
    if weather {
        cfg.extra_env.insert("LARP_WEATHER_FIX".into(), "1".into());
    }
}

/// Project `LauncherConfig` into the WebUI quick-optimize state JSON object.
pub fn config_to_opt_state(cfg: &LauncherConfig) -> Value {
    let thermal = if cfg.active_preset == "cool_60" || cfg.frame_rate == "30" {
        "quiet"
    } else if cfg.active_preset == "official" {
        "max"
    } else {
        "smart"
    };
    let display = if cfg.display_mode == "windowed" {
        "win1k"
    } else if cfg.resolution.contains("3840") {
        "4k"
    } else if cfg.resolution.contains("2560") {
        "2k"
    } else {
        "fs1k"
    };
    let upscale = if cfg.upscaler.eq_ignore_ascii_case("dittosr") {
        "dittosr"
    } else if cfg.upscaler.eq_ignore_ascii_case("off")
        || cfg.upscaler_scale.eq_ignore_ascii_case("native")
    {
        "native"
    } else if cfg.upscaler.eq_ignore_ascii_case("taa") {
        "taa"
    } else {
        "fsr"
    };
    let vram = if matches!(cfg.stream_budget.as_str(), "2000" | "2500") {
        "safe"
    } else if cfg.stream_budget.eq_ignore_ascii_case("default") {
        "full"
    } else {
        "auto"
    };
    let fg = !cfg.frame_generation.eq_ignore_ascii_case("off");
    let fg_engine = if cfg.fg_external_mode {
        "external".to_string()
    } else if !fg {
        "off".to_string()
    } else {
        match cfg.frame_generator.trim().to_ascii_lowercase().as_str() {
            "mvfg" | "fsr" | "ditto" | "dlss" => cfg.frame_generator.trim().to_ascii_lowercase(),
            _ => {
                if normalize_profile(&cfg.hardware_profile) == "nvidia_rtx4060" {
                    "dlss".to_string()
                } else {
                    "fsr".to_string()
                }
            }
        }
    };
    let fg_mult = crate::fg_addons::normalize_fg_multiplier(&fg_engine, &cfg.frame_generation);
    let weather = cfg
        .extra_env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("LARP_WEATHER_FIX"))
        .map(|(_, v)| {
            let t = v.trim();
            t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
        })
        .unwrap_or(false);

    json!({
        "thermal": thermal,
        "display": display,
        "upscale": upscale,
        "vram": vram,
        "fg": fg,
        "fgOverride": cfg.fg_launcher_override,
        "fgEngine": fg_engine,
        "fgMult": if fg_mult == "off" { "2x" } else { &fg_mult },
        "mfgUnlocker": cfg.mfg_unlocker,
        "crashFix": true,
        "weather": weather,
        "autoOsd": cfg.osd_enabled
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn universal_gpu_tier_matrix_works() {
        let mut c4090 = LauncherConfig::default();
        apply_universal_auto_preset(&mut c4090, "NVIDIA GeForce RTX 4090", 24564.0, "balanced_60");
        assert_eq!(c4090.console, "series-x");
        assert_eq!(c4090.resolution, "2560x1440");
        assert_eq!(c4090.kept_mips_mb, "1024");
        assert_eq!(c4090.upscaler, "dlss");

        let mut c6750 = LauncherConfig::default();
        apply_universal_auto_preset(&mut c6750, "AMD Radeon RX 6750 GRE 10GB", 10224.0, "cool_60");
        assert_eq!(c6750.console, "series-s");
        assert_eq!(c6750.kept_mips_mb, "512");
        assert_eq!(c6750.upscaler, "fsr");

        let mut c4060 = LauncherConfig::default();
        apply_universal_auto_preset(&mut c4060, "NVIDIA GeForce RTX 4060", 8188.0, "cool_60");
        assert_eq!(c4060.console, "series-s");
        assert_eq!(c4060.kept_mips_mb, "256");
        assert_eq!(c4060.upscaler, "dlss");
        assert_eq!(c4060.upscaler_scale, "quality");
        assert_eq!(c4060.texture_detail, "1 level down");
        assert_eq!(c4060.frame_rate, "40");
        assert_eq!(c4060.frame_generator, "dlss");
        assert_eq!(c4060.frame_generation, "2x");
        assert!(!c4060.fg_launcher_override);

        let arc = detect_gpu_tier("Intel(R) Arc(TM) B580 Graphics", 12288.0);
        assert_eq!(arc.vendor, "INTEL");
        assert_eq!(arc.channel, crate::types::UpdateChannel::IntelArc);
    }
}
