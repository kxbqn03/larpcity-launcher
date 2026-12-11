use crate::config;
use crate::translator::ConfigTranslator;
use crate::types::{DynConfigItem, LauncherConfig};
use regex::Regex;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default)]
pub struct IniOptionEntry {
    pub source_file: String,
    pub section: String,
    pub key: String,
    pub value: String,
    pub original_value: String,
    pub title: String,
    pub description: String,
    pub zh_title: String,
    pub zh_desc: String,
    pub env_var_hint: String,
    pub allowed_values: Vec<String>,
    pub line_index: usize,
}

impl IniOptionEntry {
    pub fn group_label(&self) -> String {
        if self.section.is_empty() {
            self.source_file.clone()
        } else {
            format!("{} [{}]", self.source_file, self.section)
        }
    }

    pub fn is_modified_from_default(&self) -> bool {
        if self.source_file.eq_ignore_ascii_case("settings.ini") {
            !self.value.eq_ignore_ascii_case("default")
        } else {
            !self.value.trim().is_empty()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DiscoveredEnvInfo {
    pub name: String,
    pub source_hint: String,
    pub suggested_values: String,
}

pub const KNOWN_ENV_CATALOG: &[(&str, &str, &str)] = &[
    (
        "LARP_PACK_COPIES",
        "v1.3.0-amd-rc.2 新增：<10GB AMD 显卡 256KiB 堆打包省约 430MB 显存（默认开）",
        "0 / 1",
    ),
    (
        "LARP_OWNED_SLAB",
        "v1.3.0-amd-rc.2 新增：显存增长长测排查开关（设为 0 可关闭 16MiB 共享堆）",
        "0 / 1",
    ),
    (
        "LARP_DSP_REVERB",
        "v1.3.0 新增：关闭 CPU 音频混响省 CPU 占用（设为 0 关闭）",
        "0 / 1",
    ),
    (
        "LARP_HOST_FLOAT",
        "v1.3.0 新增：NVIDIA 浮点兼容模式（可选实验）",
        "0 / 1",
    ),
    (
        "LARP_OPT_COPY_BATCH",
        "合并提交拷贝批处理降低 CPU 开销",
        "0 / 1",
    ),
    (
        "LARP_PIPELINE_BLOBS_MEMORY_MB",
        "管线 Blobs 内存上限 (MB)",
        "64 / 128 / 256 / 512",
    ),
    (
        "LARP_EVEN_PACING",
        "AMD 均匀帧节奏（补帧/掉帧时建议关，原生稳帧时开）",
        "0 / 1",
    ),
    (
        "LARP_NO_TEARING",
        "关闭 DXGI 画面撕裂（开启无撕裂垂直同步呈现，消除转视角横裂）",
        "0 / 1",
    ),
    ("LARP_DEFER_DISCARDS", "AMD 延迟丢弃优化", "0 / 1"),
    ("LARP_CORES", "Ryzen 双 CCD 绑定策略", "ccd"),
    ("LARP_HDR", "HDR10 输出实验开关", "0 / 1"),
    ("LARP_MFG_UNLOCKER", "实验性 MFG Unlocker 帧生成", "0 / 1"),
    ("LARP_NO_LIVE_QUADS", "AMD 着色器四像素兼容过滤", "all / 0"),
    (
        "LARP_KEEP_GRAPHICS_PIPELINES",
        "常驻图形管线到系统内存（建议 64GB+ 内存开启）",
        "0 / 1 / on / off",
    ),
    (
        "LARP_CVV",
        "NVIDIA NVAPI CPU 可见显存 (Resizable BAR)",
        "on / off",
    ),
    (
        "LARP_D3D12_DRED",
        "v1.3.0 NVIDIA 防闪退诊断：记录 GPU 故障命令与地址 (DRED)",
        "0 / 1",
    ),
    (
        "LARP_BYTE_VIEWS",
        "RTX 4060 顽固 0x887A0005 闪退排查：设为 0 禁用字节偏移视图",
        "0 / 1",
    ),
    (
        "LARP_AGILITY",
        "D3D12 Agility SDK 开关：设为 0 回退系统自带 D3D12 运行时",
        "0 / 1",
    ),
    ("LARP_REFLEX", "NVIDIA Reflex 低延迟模式", "on / off / f10"),
    (
        "LARP_FRAME_GENERATOR",
        "帧生成引擎 (dlss / fsr / off / f10)",
        "dlss / fsr / off",
    ),
    (
        "LARP_FG_BACKEND",
        "NVIDIA 帧生成后端 (ngx / sl / auto)",
        "ngx / sl / auto",
    ),
    (
        "LARP_TEXTURE_DETAIL",
        "纹理细节覆盖 (default / high / medium / low)",
        "default / high / medium",
    ),
    (
        "LARP_NVIDIA_SHADOW_REPLACE",
        "NVIDIA 阴影着色器替换开关",
        "auto / 0 / 1",
    ),
    (
        "LARP_NO_MODS",
        "Mods 加载隔离开关：1=纯单人禁 Mod，不设置则允许 mods\\ 加载（SixM 联机需要）",
        "1",
    ),
    (
        "LARP_PROMPTS",
        "v1.3.2+ 键鼠/手柄图标按最后触碰设备实时切换 (auto / xbox / ps / mnk)",
        "auto / xbox / ps / mnk",
    ),
    (
        "LARP_FP16_FULL",
        "v1.3.2+ SM 6.2 原生 FP16 半精度硬件加速（RDNA2/RTX 支持双倍速率降负载）",
        "0 / 1",
    ),
    (
        "LARP_F16_RTZ_NATIVE",
        "NVIDIA 原生向零舍入 f32→f16 着色器加速开关",
        "0 / 1",
    ),
    (
        "LARP_XMA_PRIORITY",
        "XMA 音频解码器线程优先级策略",
        "normal / above / high",
    ),
    (
        "LARP_WEATHER_FIX",
        "实验性动态天气修复开关（解除首章卡冬景/固定晴天，建议先备份存档）",
        "0 / 1",
    ),
];

const INTERNAL_PATH_ENV_VARS: &[&str] = &[
    "LARP_GAME_DIR",
    "LARP_CACHE_DIR",
    "LARP_DATA_DIR",
    "LARP_DLSS_PATH",
    "LARP_FSR_PATH",
    "LARP_DITTOSR_PATH",
    "LARP_PIPELINE_CACHE_DIR",
];

fn section_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*\[([^\]]+)\]\s*$").expect("valid section regex"))
}

fn env_var_wins_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(LARP_[A-Z0-9_]+)\s+wins\b").expect("valid wins regex"))
}

fn env_var_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(LARP_[A-Z0-9_]+)\b").expect("valid env regex"))
}

fn int_range_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(\d+)\s+to\s+(\d+)$").expect("valid range regex"))
}

fn trailing_paren_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([^(]+?)\s*\([^)]*\)$").expect("valid paren regex"))
}

fn values_tail_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\.\s*(Takes effect|LARP_).*$").expect("valid values tail regex")
    })
}

fn is_internal_path_env(name: &str) -> bool {
    INTERNAL_PATH_ENV_VARS
        .iter()
        .any(|p| p.eq_ignore_ascii_case(name))
}

fn resolve_options_ini_path(root_or_file: &Path) -> PathBuf {
    let is_ini = root_or_file
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("ini"))
        .unwrap_or(false);
    if is_ini {
        root_or_file.to_path_buf()
    } else {
        root_or_file.join("options.ini")
    }
}

fn resolve_settings_ini_path(root_or_file: &Path) -> PathBuf {
    let is_ini = root_or_file
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("ini"))
        .unwrap_or(false);
    if is_ini {
        root_or_file.to_path_buf()
    } else {
        root_or_file.join("data").join("7952987A").join("settings.ini")
    }
}

/// Parse an INI file while extracting adjacent comments, allowed values, and `LARP_*` env hints.
pub fn parse_ini(file_path: &Path, source_label: &str) -> Vec<IniOptionEntry> {
    let mut result = Vec::new();
    if !file_path.is_file() {
        return result;
    }
    let Ok(raw_text) = fs::read_to_string(file_path) else {
        return result;
    };

    let clean_text = raw_text.trim_start_matches('\u{feff}');
    let mut current_section = String::new();
    let mut comments: Vec<String> = Vec::new();

    for (i, raw_line) in clean_text.lines().enumerate() {
        let raw = raw_line.trim_end_matches('\r');
        let trimmed = raw.trim();

        if trimmed.is_empty() {
            comments.clear();
            continue;
        }

        if trimmed.starts_with(';') || trimmed.starts_with('#') {
            let body = trimmed.trim_start_matches([';', '#']).trim();
            if !body.is_empty() {
                comments.push(body.to_string());
            }
            continue;
        }

        if let Some(caps) = section_regex().captures(trimmed) {
            current_section = caps
                .get(1)
                .map(|m| m.as_str().trim().to_string())
                .unwrap_or_default();
            comments.clear();
            continue;
        }

        let Some(eq) = raw.find('=') else {
            comments.clear();
            continue;
        };
        if eq == 0 {
            comments.clear();
            continue;
        }

        let key = raw[..eq].trim().to_string();
        let val = raw[eq + 1..].trim().to_string();
        if key.is_empty() {
            comments.clear();
            continue;
        }

        let mut entry = IniOptionEntry {
            source_file: source_label.to_string(),
            section: current_section.clone(),
            key,
            value: val.clone(),
            original_value: val.clone(),
            line_index: i,
            ..Default::default()
        };

        parse_comments_into_entry(&mut entry, &comments);

        if source_label.eq_ignore_ascii_case("options.ini")
            && entry.key.eq_ignore_ascii_case("frame_rate")
            && entry.allowed_values.is_empty()
        {
            entry
                .allowed_values
                .extend(["30".to_string(), "40".to_string(), "60".to_string()]);
        }

        if !entry.allowed_values.is_empty()
            && !entry
                .allowed_values
                .iter()
                .any(|v| v.eq_ignore_ascii_case(&val))
        {
            entry.allowed_values.insert(0, val);
        }

        result.push(entry);
        comments.clear();
    }

    result
}

fn parse_comments_into_entry(entry: &mut IniOptionEntry, comments: &[String]) {
    if comments.is_empty() {
        entry.title = entry.key.clone();
        return;
    }

    let mut desc_lines: Vec<&str> = Vec::new();
    let mut raw_values_part: Option<&str> = None;

    for c in comments {
        if let Some(caps) = env_var_wins_regex().captures(c)
            && let Some(m) = caps.get(1)
        {
            entry.env_var_hint = m.as_str().to_string();
        } else if entry.env_var_hint.is_empty()
            && let Some(caps) = env_var_regex().captures(c)
            && let Some(m) = caps.get(1)
            && !is_internal_path_env(m.as_str())
        {
            entry.env_var_hint = m.as_str().to_string();
        }

        if c.len() >= 7 && c[..7].eq_ignore_ascii_case("Values:") {
            raw_values_part = Some(c[7..].trim());
        } else {
            desc_lines.push(c.as_str());
        }
    }

    let mut full_desc = desc_lines.join(" ").trim().to_string();
    if full_desc.is_empty() {
        full_desc = comments.join(" ").trim().to_string();
    }

    entry.description = comments.join("\n");
    let dot_idx = full_desc.find(". ");
    let mut first_sentence = match dot_idx {
        Some(idx) if idx > 0 => full_desc[..idx].trim().to_string(),
        _ => full_desc.clone(),
    };
    if let Some(idx) = dot_idx
        && idx > 0
        && first_sentence.chars().count() > 48
    {
        let prefix: String = first_sentence.chars().take(48).collect();
        first_sentence = format!("{prefix}...");
    }
    entry.title = if first_sentence.is_empty() {
        entry.key.clone()
    } else {
        first_sentence
    };

    if let Some(raw_clause) = raw_values_part
        && !raw_clause.is_empty()
    {
        parse_values_clause(raw_clause, &mut entry.allowed_values);
    }
}

fn parse_values_clause(raw_clause: &str, target: &mut Vec<String>) {
    let cut = values_tail_regex()
        .replace(raw_clause, "")
        .trim()
        .trim_end_matches('.')
        .trim()
        .to_string();
    if cut.is_empty() {
        return;
    }

    for raw_tok in cut.split(',') {
        let mut tok = raw_tok.trim().to_string();
        if tok.is_empty() {
            continue;
        }

        if let Some(caps) = trailing_paren_regex().captures(&tok)
            && let Some(m) = caps.get(1)
        {
            tok = m.as_str().trim().to_string();
        }

        let lower_tok = tok.to_ascii_lowercase();
        if tok.contains('\'') || lower_tok.contains("folder") || lower_tok.contains("path") {
            continue;
        }

        if let Some(caps) = int_range_regex().captures(&tok)
            && let (Ok(start), Ok(end)) = (
                caps.get(1).unwrap().as_str().parse::<i32>(),
                caps.get(2).unwrap().as_str().parse::<i32>(),
            )
            && end >= start
            && (end - start) <= 40
        {
            for n in start..=end {
                let ns = n.to_string();
                if !target.iter().any(|x| x.eq_ignore_ascii_case(&ns)) {
                    target.push(ns);
                }
            }
            continue;
        }

        if tok.split_whitespace().count() > 3 {
            continue;
        }

        if !target.iter().any(|x| x.eq_ignore_ascii_case(&tok)) {
            target.push(tok);
        }
    }
}

/// Save modified INI entries while preserving all original comments, blank lines, and sections.
pub fn save_ini_preserving_comments(
    file_path: &Path,
    entries: &[IniOptionEntry],
) -> Result<usize, String> {
    let changed: Vec<&IniOptionEntry> = entries
        .iter()
        .filter(|e| e.value != e.original_value)
        .collect();
    if changed.is_empty() && file_path.is_file() {
        return Ok(0);
    }

    let mut lines: Vec<String> = if file_path.is_file() {
        let raw = fs::read_to_string(file_path)
            .map_err(|e| format!("读取 {} 失败: {e}", file_path.display()))?;
        raw.trim_start_matches('\u{feff}')
            .lines()
            .map(|l| l.trim_end_matches('\r').to_string())
            .collect()
    } else {
        Vec::new()
    };

    let mut pending_by_key: BTreeMap<String, &IniOptionEntry> = BTreeMap::new();
    for e in &changed {
        let lookup = format!("{}\0{}", e.section.to_ascii_lowercase(), e.key.to_ascii_lowercase());
        pending_by_key.insert(lookup, *e);
    }

    let mut matched_keys: HashSet<String> = HashSet::new();
    let mut current_section = String::new();

    for line in &mut lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if let Some(caps) = section_regex().captures(trimmed) {
            current_section = caps
                .get(1)
                .map(|m| m.as_str().trim().to_string())
                .unwrap_or_default();
            continue;
        }
        let Some(eq) = line.find('=') else {
            continue;
        };
        if eq == 0 {
            continue;
        }
        let key = line[..eq].trim();
        let lookup = format!(
            "{}\0{}",
            current_section.to_ascii_lowercase(),
            key.to_ascii_lowercase()
        );
        if let Some(entry) = pending_by_key.get(&lookup) {
            *line = format!("{} = {}", entry.key, entry.value);
            matched_keys.insert(lookup);
        }
    }

    for (lookup, entry) in &pending_by_key {
        if matched_keys.contains(lookup) {
            continue;
        }
        if !entry.section.is_empty() {
            let mut insert_at: Option<usize> = None;
            let mut sec_scan = String::new();
            for (i, line) in lines.iter().enumerate() {
                if let Some(caps) = section_regex().captures(line.trim()) {
                    if sec_scan.eq_ignore_ascii_case(&entry.section) {
                        insert_at = Some(i);
                        break;
                    }
                    sec_scan = caps
                        .get(1)
                        .map(|m| m.as_str().trim().to_string())
                        .unwrap_or_default();
                }
            }
            if let Some(idx) = insert_at {
                lines.insert(idx, format!("{} = {}", entry.key, entry.value));
            } else {
                if !sec_scan.eq_ignore_ascii_case(&entry.section) {
                    lines.push(format!("[{}]", entry.section));
                }
                lines.push(format!("{} = {}", entry.key, entry.value));
            }
        } else {
            lines.push(format!("{} = {}", entry.key, entry.value));
        }
    }

    if let Some(parent) = file_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {} 失败: {e}", parent.display()))?;
    }

    let output = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\r\n", lines.join("\r\n"))
    };
    fs::write(file_path, output)
        .map_err(|e| format!("写入 {} 失败: {e}", file_path.display()))?;

    Ok(changed.len())
}

pub fn read_options_ini(root_or_file: &Path) -> Vec<IniOptionEntry> {
    let path = resolve_options_ini_path(root_or_file);
    parse_ini(&path, "options.ini")
}

pub fn write_options_ini(
    root_or_file: &Path,
    entries: &[IniOptionEntry],
) -> Result<usize, String> {
    let path = resolve_options_ini_path(root_or_file);
    save_ini_preserving_comments(&path, entries)
}

pub fn read_settings_ini(root_or_file: &Path) -> Vec<IniOptionEntry> {
    let path = resolve_settings_ini_path(root_or_file);
    parse_ini(&path, "settings.ini")
}

pub fn write_settings_ini(
    root_or_file: &Path,
    entries: &[IniOptionEntry],
) -> Result<usize, String> {
    let path = resolve_settings_ini_path(root_or_file);
    save_ini_preserving_comments(&path, entries)
}

pub fn sync_concrete_keys_to_settings_ini(
    settings_ini_path: &Path,
    updates: &BTreeMap<String, String>,
) -> Result<usize, String> {
    if !settings_ini_path.is_file() || updates.is_empty() {
        return Ok(0);
    }

    let mut entries = parse_ini(settings_ini_path, "settings.ini");
    let mut touched = false;
    for e in &mut entries {
        if !e.section.eq_ignore_ascii_case("picture") {
            continue;
        }
        let Some((_, new_val)) = updates
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&e.key))
        else {
            continue;
        };
        if new_val.trim().is_empty()
            || new_val.eq_ignore_ascii_case("f10")
            || new_val.eq_ignore_ascii_case("auto")
        {
            continue;
        }
        if e.value != *new_val {
            e.value = new_val.clone();
            touched = true;
        }
    }

    if touched {
        save_ini_preserving_comments(settings_ini_path, &entries)
    } else {
        Ok(0)
    }
}

/// Discover all `LARP_*` environment variables from the built-in catalog, game scripts/docs,
/// `settings.ini`, and `cfg.extra_env`.
pub fn discover_env_vars(larp_root: &Path, cfg: &LauncherConfig) -> Vec<DiscoveredEnvInfo> {
    let mut map: BTreeMap<String, DiscoveredEnvInfo> = BTreeMap::new();

    for &(name, desc, vals) in KNOWN_ENV_CATALOG {
        map.insert(
            name.to_ascii_uppercase(),
            DiscoveredEnvInfo {
                name: name.to_string(),
                source_hint: desc.to_string(),
                suggested_values: vals.to_string(),
            },
        );
    }

    let settings_ini_path = larp_root.join("data").join("7952987A").join("settings.ini");
    let scan_files = [
        (larp_root.join("bin").join("launch.ps1"), "官方 launch.ps1"),
        (larp_root.join("BUILD.txt"), "BUILD.txt"),
        (larp_root.join("README.txt"), "README.txt"),
        (settings_ini_path, "settings.ini"),
    ];

    for (path, label) in &scan_files {
        if !path.is_file() {
            continue;
        }
        let Ok(txt) = fs::read_to_string(path) else {
            continue;
        };
        for caps in env_var_regex().captures_iter(&txt) {
            let Some(m) = caps.get(1) else {
                continue;
            };
            let name = m.as_str();
            if is_internal_path_env(name) {
                continue;
            }
            let key = name.to_ascii_uppercase();
            if let Some(existing) = map.get_mut(&key) {
                if !existing.source_hint.contains(label) {
                    existing.source_hint = format!("{} · {}", existing.source_hint, label);
                }
            } else {
                map.insert(
                    key,
                    DiscoveredEnvInfo {
                        name: name.to_string(),
                        source_hint: format!("扫描自 {label}"),
                        suggested_values: String::new(),
                    },
                );
            }
        }
    }

    for k in cfg.extra_env.keys() {
        let trimmed = k.trim();
        if trimmed.is_empty() {
            continue;
        }
        let upper = trimmed.to_ascii_uppercase();
        map.entry(upper).or_insert_with(|| DiscoveredEnvInfo {
            name: trimmed.to_string(),
            source_hint: "用户自定义环境变量 (extra_env)".to_string(),
            suggested_values: String::new(),
        });
    }

    let mut list: Vec<DiscoveredEnvInfo> = map.into_values().collect();
    list.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    list
}

fn apply_translator_to_entry(entry: &mut IniOptionEntry, translator: &ConfigTranslator) {
    if let Some((zh_title, zh_desc)) = translator.lookup_builtin(&entry.key) {
        entry.zh_title = zh_title.to_string();
        entry.zh_desc = zh_desc.to_string();
        return;
    }
    if let Some((zh_title, zh_desc)) = translator.lookup_cached(
        &entry.source_file,
        &entry.section,
        &entry.key,
        &entry.description,
    ) {
        entry.zh_title = zh_title.to_string();
        entry.zh_desc = zh_desc.to_string();
    }
}

fn is_synced_with_opt_key(source_file: &str, key: &str) -> bool {
    if source_file.eq_ignore_ascii_case("options.ini") {
        return key.eq_ignore_ascii_case("frame_rate")
            || key.eq_ignore_ascii_case("stream_budget");
    }
    if source_file.eq_ignore_ascii_case("settings.ini") {
        return [
            "language",
            "resolution",
            "frame_rate",
            "upscaler",
            "upscaler_sharpening",
            "upscaler_mode",
            "frame_generation",
            "antilag2",
            "weather_fix",
        ]
        .iter()
        .any(|k| k.eq_ignore_ascii_case(key));
    }
    false
}

/// Build the full dynamic configuration list (options.ini + settings.ini + extra_env + discovered envs)
/// enriched with built-in and cached Chinese translations.
pub fn build_full_dyn_items(
    larp_root: &Path,
    cfg: &LauncherConfig,
    translator: &ConfigTranslator,
) -> Vec<DynConfigItem> {
    let mut result = Vec::new();

    let mut options_entries = read_options_ini(larp_root);
    for e in &mut options_entries {
        apply_translator_to_entry(e, translator);
        result.push(DynConfigItem {
            source_file: e.source_file.clone(),
            section: "options".to_string(),
            key: e.key.clone(),
            value: e.value.clone(),
            allowed: e.allowed_values.clone(),
            title: if e.zh_title.trim().is_empty() {
                e.title.clone()
            } else {
                e.zh_title.clone()
            },
            desc: if e.zh_desc.trim().is_empty() {
                e.description.clone()
            } else {
                e.zh_desc.clone()
            },
            env_hint: e.env_var_hint.clone(),
            synced_with_opt: is_synced_with_opt_key(&e.source_file, &e.key),
        });
    }

    let mut settings_entries = read_settings_ini(larp_root);
    for e in &mut settings_entries {
        apply_translator_to_entry(e, translator);
        let section = if e.section.is_empty() {
            "picture".to_string()
        } else {
            e.section.clone()
        };
        result.push(DynConfigItem {
            source_file: e.source_file.clone(),
            section,
            key: e.key.clone(),
            value: e.value.clone(),
            allowed: e.allowed_values.clone(),
            title: if e.zh_title.trim().is_empty() {
                e.title.clone()
            } else {
                e.zh_title.clone()
            },
            desc: if e.zh_desc.trim().is_empty() {
                e.description.clone()
            } else {
                e.zh_desc.clone()
            },
            env_hint: e.env_var_hint.clone(),
            synced_with_opt: is_synced_with_opt_key(&e.source_file, &e.key),
        });
    }

    let discovered = discover_env_vars(larp_root, cfg);
    for (k, v) in &cfg.extra_env {
        let known = discovered
            .iter()
            .find(|x| x.name.eq_ignore_ascii_case(k));
        let builtin = translator.lookup_builtin(k);
        let title = builtin
            .map(|(t, _)| t.to_string())
            .unwrap_or_else(|| format!("环境变量 ({k})"));
        let desc = builtin
            .map(|(_, d)| d.to_string())
            .or_else(|| known.map(|x| x.source_hint.clone()))
            .unwrap_or_else(|| "附加至启动器进程上下文的 LARP_* 环境变量。".to_string());
        result.push(DynConfigItem {
            source_file: "env".to_string(),
            section: "Env".to_string(),
            key: k.clone(),
            value: v.clone(),
            allowed: Vec::new(),
            title,
            desc,
            env_hint: k.clone(),
            synced_with_opt: k.eq_ignore_ascii_case("LARP_WEATHER_FIX"),
        });
    }

    for env_info in &discovered {
        if cfg
            .extra_env
            .keys()
            .any(|k| k.eq_ignore_ascii_case(&env_info.name))
        {
            continue;
        }
        let builtin = translator.lookup_builtin(&env_info.name);
        let title = builtin
            .map(|(t, _)| t.to_string())
            .unwrap_or_else(|| format!("可选变量 ({})", env_info.name));
        let desc = builtin
            .map(|(_, d)| d.to_string())
            .unwrap_or_else(|| env_info.source_hint.clone());
        result.push(DynConfigItem {
            source_file: "env".to_string(),
            section: "Env".to_string(),
            key: env_info.name.clone(),
            value: String::new(),
            allowed: Vec::new(),
            title,
            desc,
            env_hint: env_info.name.clone(),
            synced_with_opt: env_info.name.eq_ignore_ascii_case("LARP_WEATHER_FIX"),
        });
    }

    result
}

/// Persist edited dynamic config items back to `options.ini`, `settings.ini`, and `cfg.extra_env`.
pub fn save_dyn_items(
    larp_root: &Path,
    cfg: &mut LauncherConfig,
    items: &[DynConfigItem],
) -> Result<(), String> {
    let mut options_entries = read_options_ini(larp_root);
    let mut settings_entries = read_settings_ini(larp_root);

    for item in items {
        if item.source_file.eq_ignore_ascii_case("options.ini") {
            if let Some(m) = options_entries
                .iter_mut()
                .find(|x| x.key.eq_ignore_ascii_case(&item.key))
            {
                m.value = item.value.clone();
            } else {
                options_entries.push(IniOptionEntry {
                    source_file: "options.ini".to_string(),
                    section: String::new(),
                    key: item.key.clone(),
                    value: item.value.clone(),
                    original_value: String::new(),
                    ..Default::default()
                });
            }
            if item.key.eq_ignore_ascii_case("frame_rate") && !item.value.trim().is_empty() {
                cfg.frame_rate = item.value.trim().to_string();
            } else if item.key.eq_ignore_ascii_case("stream_budget")
                && !item.value.trim().is_empty()
            {
                cfg.stream_budget = item.value.trim().to_string();
            }
        } else if item.source_file.eq_ignore_ascii_case("settings.ini") {
            if let Some(m) = settings_entries.iter_mut().find(|x| {
                x.key.eq_ignore_ascii_case(&item.key)
                    && (item.section.is_empty() || x.section.eq_ignore_ascii_case(&item.section))
            }) {
                m.value = item.value.clone();
            } else {
                settings_entries.push(IniOptionEntry {
                    source_file: "settings.ini".to_string(),
                    section: if item.section.is_empty() {
                        "picture".to_string()
                    } else {
                        item.section.clone()
                    },
                    key: item.key.clone(),
                    value: item.value.clone(),
                    original_value: String::new(),
                    ..Default::default()
                });
            }
        } else if item.source_file.eq_ignore_ascii_case("env") {
            let existing: Vec<String> = cfg
                .extra_env
                .keys()
                .filter(|k| k.eq_ignore_ascii_case(&item.key))
                .cloned()
                .collect();
            for old_k in existing {
                cfg.extra_env.remove(&old_k);
            }
            let trimmed_val = item.value.trim();
            if !trimmed_val.is_empty() {
                cfg.extra_env
                    .insert(item.key.trim().to_string(), trimmed_val.to_string());
            }
        }
    }

    if !options_entries.is_empty() {
        write_options_ini(larp_root, &options_entries)?;
    }
    if !settings_entries.is_empty() || resolve_settings_ini_path(larp_root).is_file() {
        write_settings_ini(larp_root, &settings_entries)?;
    }
    config::save_unified(larp_root, cfg)?;
    Ok(())
}

fn set_env_ci(env: &mut BTreeMap<String, String>, key: &str, val: &str) {
    let existing: Vec<String> = env
        .keys()
        .filter(|k| k.eq_ignore_ascii_case(key))
        .cloned()
        .collect();
    for k in existing {
        env.remove(&k);
    }
    env.insert(key.to_string(), val.to_string());
}

fn remove_env_ci(env: &mut BTreeMap<String, String>, key: &str) {
    let existing: Vec<String> = env
        .keys()
        .filter(|k| k.eq_ignore_ascii_case(key))
        .cloned()
        .collect();
    for k in existing {
        env.remove(&k);
    }
}

/// Build the launch environment variable map matching `MainWindow.PopulateRunEnvironment`.
pub fn populate_run_environment(
    cfg: &LauncherConfig,
    game_dir: &Path,
    bin_dir: &Path,
    cache_dir: &Path,
    data_dir: &Path,
    controls_ini_path: Option<&Path>,
    preload: bool,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let is_nv = config::normalize_profile(&cfg.hardware_profile) == "nvidia_rtx4060";

    env.insert("NO_COLOR".into(), "1".into());
    env.insert(
        "LARP_GAME_DIR".into(),
        game_dir.to_string_lossy().into_owned(),
    );
    env.insert(
        "LARP_CACHE_DIR".into(),
        cache_dir.to_string_lossy().into_owned(),
    );
    env.insert(
        "LARP_DATA_DIR".into(),
        data_dir.to_string_lossy().into_owned(),
    );
    env.insert(
        "LARP_DLSS_PATH".into(),
        bin_dir.join("dlss").to_string_lossy().into_owned(),
    );
    env.insert(
        "LARP_FSR_PATH".into(),
        bin_dir.join("fsr").to_string_lossy().into_owned(),
    );
    let fr = match cfg.frame_rate.as_str() {
        "30" | "40" | "60" => cfg.frame_rate.as_str(),
        _ => "60",
    };
    env.insert("LARP_FRAME_RATE".into(), fr.into());
    env.insert("LARP_DS_TRIGGERS".into(), "1".into());
    env.insert("LARP_PROMPTS".into(), "auto".into());
    env.insert("LARP_TRAINER".into(), "1".into());

    env.insert("LARP_LANGUAGE".into(), cfg.language.clone());
    let eff_mode = if cfg.display_mode == "fullscreen_1k" {
        "borderless"
    } else {
        cfg.display_mode.as_str()
    };
    let eff_res = if cfg.display_mode == "fullscreen_1k" {
        "1920x1080"
    } else {
        cfg.resolution.as_str()
    };
    env.insert("LARP_DISPLAY_MODE".into(), eff_mode.into());
    env.insert("LARP_RESOLUTION".into(), eff_res.into());
    if cfg.skip_intro {
        env.insert("LARP_SKIP_INTRO".into(), "1".into());
    }
    if let Some(ctrl) = controls_ini_path {
        let s = ctrl.to_string_lossy();
        if !s.trim().is_empty() {
            env.insert("LARP_CONTROLS_INI".into(), s.into_owned());
        }
    }

    if !matches!(cfg.upscaler.as_str(), "" | "f10" | "default") {
        env.insert("LARP_UPSCALER".into(), cfg.upscaler.clone());
    }
    if !matches!(
        cfg.upscaler_scale.as_str(),
        "" | "f10" | "default" | "native"
    ) {
        env.insert("LARP_UPSCALER_SCALE".into(), cfg.upscaler_scale.clone());
    }
    if !matches!(cfg.sharpening.as_str(), "" | "default") {
        env.insert("LARP_SHARPENING".into(), cfg.sharpening.clone());
    }
    if cfg.fg_launcher_override {
        if !matches!(cfg.frame_generation.as_str(), "" | "f10" | "default") {
            env.insert("LARP_FRAME_GENERATION".into(), cfg.frame_generation.clone());
        }
        if !matches!(cfg.frame_generation.as_str(), "off")
            && !matches!(cfg.frame_generator.as_str(), "" | "f10" | "default")
        {
            env.insert("LARP_FRAME_GENERATOR".into(), cfg.frame_generator.clone());
        }
    }
    let dittosr_dir = bin_dir.join("dittosr");
    if dittosr_dir.is_dir()
        && (cfg.upscaler.eq_ignore_ascii_case("dittosr")
            || (cfg.fg_launcher_override && cfg.frame_generator.eq_ignore_ascii_case("ditto")))
    {
        env.insert(
            "LARP_DITTOSR_PATH".into(),
            dittosr_dir.to_string_lossy().into_owned(),
        );
    }

    if is_nv {
        if cfg.fg_launcher_override {
            if !matches!(cfg.fg_backend.as_str(), "" | "auto" | "default") {
                env.insert("LARP_FG_BACKEND".into(), cfg.fg_backend.clone());
            }
            if cfg.mfg_unlocker {
                env.insert("LARP_MFG_UNLOCKER".into(), "1".into());
            }
        }
        if !matches!(cfg.reflex.as_str(), "" | "f10" | "default") {
            env.insert("LARP_REFLEX".into(), cfg.reflex.clone());
        }
        if !matches!(cfg.texture_detail.as_str(), "" | "f10" | "default") {
            env.insert("LARP_TEXTURE_DETAIL".into(), cfg.texture_detail.clone());
        }
        if !matches!(cfg.nvidia_shadow_replace.as_str(), "" | "auto") {
            env.insert(
                "LARP_NVIDIA_SHADOW_REPLACE".into(),
                cfg.nvidia_shadow_replace.clone(),
            );
        }
        if cfg.d3d12_dred {
            env.insert("LARP_D3D12_DRED".into(), "1".into());
        }
        if cfg.byte_views_off {
            env.insert("LARP_BYTE_VIEWS".into(), "0".into());
        }
        if cfg.agility_off {
            env.insert("LARP_AGILITY".into(), "0".into());
        }
    } else {
        if !matches!(cfg.fsr_version.as_str(), "" | "auto" | "default") {
            env.insert("LARP_FSR_VERSION".into(), cfg.fsr_version.clone());
        }
        if !matches!(cfg.fsr_fg_version.as_str(), "" | "auto" | "default") {
            env.insert("LARP_FSR_FG_VERSION".into(), cfg.fsr_fg_version.clone());
        }
        if !matches!(cfg.antilag2.as_str(), "" | "default") {
            env.insert("LARP_ANTILAG2".into(), cfg.antilag2.clone());
        }
        if cfg.no_tearing {
            env.insert("LARP_NO_TEARING".into(), "1".into());
        }
        if cfg.even_pacing {
            env.insert("LARP_EVEN_PACING".into(), "1".into());
        }
        if cfg.keep_world_load {
            env.insert("LARP_KEEP_WORLD_LOAD".into(), "1".into());
        }
        if cfg.quad_prewarm {
            env.insert("LARP_QUAD_PREWARM".into(), "1".into());
        }
        if cfg.amd_no_live_quads == "short3" {
            env.insert(
                "LARP_NO_LIVE_QUADS".into(),
                "43fc2af1f70920f1,59b1ba494f18c894,c10e7d95d8266d2a".into(),
            );
        } else if cfg.amd_no_live_quads == "off" {
            env.insert("LARP_NO_LIVE_QUADS".into(), "0".into());
        }
    }

    if !matches!(cfg.kept_mips_mb.as_str(), "" | "default") {
        env.insert("LARP_KEPT_MIPS_MB".into(), cfg.kept_mips_mb.clone());
    }
    env.insert("LARP_PIPELINE_WAIT_MS".into(), cfg.pipeline_wait_ms.clone());
    env.insert(
        "LARP_DSTORAGE_STAGING_MB".into(),
        cfg.dstorage_staging_mb.clone(),
    );
    let eff_threads = config::normalize_preload_threads(&cfg.preload_threads);
    if !matches!(eff_threads.as_str(), "" | "auto" | "default") {
        env.insert("LARP_PRELOAD_THREADS".into(), eff_threads);
    }
    if matches!(cfg.pipeline_hold_priority.as_str(), "below" | "normal") {
        env.insert(
            "LARP_PIPELINE_HOLD_PRIORITY".into(),
            cfg.pipeline_hold_priority.clone(),
        );
    }
    if cfg.opt_copy_batch {
        env.insert("LARP_OPT_COPY_BATCH".into(), "1".into());
    }
    if !matches!(cfg.pipeline_blobs_memory_mb.as_str(), "" | "default") {
        env.insert(
            "LARP_PIPELINE_BLOBS_MEMORY_MB".into(),
            cfg.pipeline_blobs_memory_mb.clone(),
        );
    }
    env.insert(
        "LARP_KEEP_DRAWN_PIPELINES".into(),
        if cfg.keep_drawn_pipelines { "1" } else { "0" }.into(),
    );
    env.insert(
        "LARP_AUDIO_LOCK".into(),
        if cfg.audio_lock { "1" } else { "0" }.into(),
    );
    if !matches!(cfg.perf_overlay.as_str(), "" | "f10" | "default") {
        env.insert("LARP_PERF_OVERLAY".into(), cfg.perf_overlay.clone());
    }

    if preload {
        env.insert("LARP_PRELOAD".into(), "1".into());
        env.insert("LARP_PRELOAD_FLUSH_S".into(), "120".into());
    }

    for (k, v) in &cfg.extra_env {
        let tk = k.trim();
        let tv = v.trim();
        if !tk.is_empty()
            && tk.len() >= 5
            && tk[..5].eq_ignore_ascii_case("LARP_")
            && !tv.is_empty()
        {
            set_env_ci(&mut env, tk, tv);
        }
    }

    if preload || !cfg.multiplayer_enabled {
        set_env_ci(&mut env, "LARP_NO_MODS", "1");
    } else {
        remove_env_ci(&mut env, "LARP_NO_MODS");
    }

    env
}

fn unique_temp_path(prefix: &str, ext: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("{prefix}-{}-{nanos}.{ext}", std::process::id()))
}

pub fn run_adaptive_roundtrip_self_test() -> bool {
    let tmp = unique_temp_path("larp-adaptive-check", "ini");
    let sample = "; Comment must stay\r\n[future_v2]\r\n\r\n; Test adaptive switch. Adaptive test flag.\r\n; Values: default, normal, turbo. Takes effect at once. LARP_FUTURE_TEST wins over it.\r\ntest_future_flag = turbo\r\n";
    let ok = (|| {
        fs::write(&tmp, sample).ok()?;
        let mut parsed = parse_ini(&tmp, "settings.ini");
        if parsed.len() != 1 {
            return Some(false);
        }
        let e = &mut parsed[0];
        if e.section != "future_v2"
            || e.key != "test_future_flag"
            || e.env_var_hint != "LARP_FUTURE_TEST"
            || e.allowed_values.len() != 3
        {
            return Some(false);
        }
        e.value = "normal".to_string();
        let saved = save_ini_preserving_comments(&tmp, &parsed).ok()?;
        if saved != 1 {
            return Some(false);
        }
        let after = fs::read_to_string(&tmp).ok()?;
        Some(
            after.contains("; Comment must stay")
                && after.contains("test_future_flag = normal")
                && after.contains("; Values: default, normal, turbo."),
        )
    })()
    .unwrap_or(false);
    let _ = fs::remove_file(&tmp);
    ok
}

pub fn run_sync_self_check() -> bool {
    let tmp = unique_temp_path("larp-sync-check", "ini");
    let sample = "; Header comment preserved\r\n[picture]\r\n; Lang comment\r\nlanguage = default\r\n; Upscaler comment\r\nupscaler = default\r\n; Mode comment\r\nupscaler_mode = balanced\r\n";
    let ok = (|| {
        fs::write(&tmp, sample).ok()?;
        let mut updates = BTreeMap::new();
        updates.insert("language".to_string(), "zh-CN".to_string());
        updates.insert("upscaler".to_string(), "fsr".to_string());
        updates.insert("upscaler_mode".to_string(), "f10".to_string());
        let cnt = sync_concrete_keys_to_settings_ini(&tmp, &updates).ok()?;
        if cnt != 2 {
            return Some(false);
        }
        let after = fs::read_to_string(&tmp).ok()?;
        Some(
            after.contains("; Header comment preserved")
                && after.contains("language = zh-CN")
                && after.contains("upscaler = fsr")
                && after.contains("upscaler_mode = balanced"),
        )
    })()
    .unwrap_or(false);
    let _ = fs::remove_file(&tmp);
    ok
}

pub fn run_launch_matrix_self_test(larp_root: &Path) -> bool {
    let bin_dir = larp_root.join("bin");
    let cache_dir = larp_root.join("cache");
    let data_dir = larp_root.join("data");
    let controls_path = data_dir.join("controls.ini");
    let game_dir = Path::new(r"C:\Game");

    let build_case = |profile: &str, preset: &str, multiplayer: bool, preload: bool, fg_override: bool| {
        let mut c = LauncherConfig::default();
        config::apply_hardware_profile_preset(&mut c, profile, preset);
        c.display_mode = "fullscreen_1k".to_string();
        c.multiplayer_enabled = multiplayer;
        c.fg_launcher_override = fg_override;
        populate_run_environment(
            &c,
            game_dir,
            &bin_dir,
            &cache_dir,
            &data_dir,
            Some(&controls_path),
            preload,
        )
    };

    let amd_sp = build_case("amd_rx6750gre", "cool_60", false, false, true);
    let amd_mp = build_case("amd_rx6750gre", "cool_60", true, false, true);
    let no_override = build_case("amd_rx6750gre", "cool_60", false, false, false);
    let nv_sp = build_case("nvidia_rtx4060", "cool_60", false, false, true);
    let nv_mp = build_case("nvidia_rtx4060", "cool_60", true, false, true);
    let preload = build_case("nvidia_rtx4060", "cool_60", true, true, true);

    let expected_controls = controls_path.to_string_lossy().into_owned();

    amd_sp.get("LARP_NO_MODS").map(String::as_str) == Some("1")
        && !amd_mp.contains_key("LARP_NO_MODS")
        && amd_sp.get("LARP_NO_TEARING").map(String::as_str) == Some("1")
        && amd_sp.get("LARP_FRAME_GENERATOR").map(String::as_str) == Some("mvfg")
        && amd_sp.get("LARP_FRAME_GENERATION").map(String::as_str) == Some("2x")
        && !no_override.contains_key("LARP_FRAME_GENERATOR")
        && !no_override.contains_key("LARP_FRAME_GENERATION")
        && !amd_sp.contains_key("LARP_D3D12_DRED")
        && amd_sp.get("LARP_DISPLAY_MODE").map(String::as_str) == Some("borderless")
        && amd_sp.get("LARP_RESOLUTION").map(String::as_str) == Some("1920x1080")
        && amd_sp.get("LARP_CONTROLS_INI").map(String::as_str) == Some(expected_controls.as_str())
        && nv_sp.get("LARP_NO_MODS").map(String::as_str) == Some("1")
        && !nv_mp.contains_key("LARP_NO_MODS")
        && nv_sp.get("LARP_D3D12_DRED").map(String::as_str) == Some("1")
        && nv_sp.get("LARP_FRAME_GENERATOR").map(String::as_str) == Some("dlss")
        && !nv_sp.contains_key("LARP_NO_TEARING")
        && preload.get("LARP_PRELOAD").map(String::as_str) == Some("1")
        && preload.get("LARP_NO_MODS").map(String::as_str) == Some("1")
}
