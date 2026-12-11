use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

pub type EventCallback = Arc<dyn Fn(&str, Value) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateChannel {
    Amd,
    Nvidia,
    IntelArc,
}

impl UpdateChannel {
    pub fn name(&self) -> &'static str {
        match self {
            UpdateChannel::Amd => "AMD",
            UpdateChannel::Nvidia => "NVIDIA",
            UpdateChannel::IntelArc => "INTEL_ARC",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub hardware_profile: String,
    pub console: String,
    pub display_mode: String,
    pub resolution: String,
    pub frame_rate: String,
    pub stream_budget: String,
    pub upscaler: String,
    pub upscaler_scale: String,
    pub sharpening: String,
    pub frame_generation: String,
    pub fsr_fg_version: String,
    pub antilag2: String,
    pub kept_mips_mb: String,
    pub pipeline_wait_ms: String,
    pub dstorage_staging_mb: String,
    pub preload_threads: String,
    pub pipeline_hold_priority: String,
    pub amd_no_live_quads: String,
    pub keep_drawn_pipelines: bool,
    pub keep_world_load: bool,
    pub quad_prewarm: bool,
    pub audio_lock: bool,
    pub skip_intro: bool,
    pub perf_overlay: String,
    pub language: String,
    pub last_known_total_pipelines: i32,
    pub auto_check_update: bool,
    pub include_prerelease: bool,
    pub update_proxy: String,
    pub fsr_version: String,
    pub even_pacing: bool,
    pub no_tearing: bool,
    pub opt_copy_batch: bool,
    pub pipeline_blobs_memory_mb: String,
    pub active_preset: String,
    pub osd_enabled: bool,
    pub osd_style: String,
    pub osd_corner: String,
    pub osd_opacity: f64,
    pub frame_generator: String,
    pub fg_backend: String,
    pub mfg_unlocker: bool,
    #[serde(default)]
    pub fg_external_mode: bool,
    #[serde(default)]
    pub fg_launcher_override: bool,
    #[serde(default)]
    pub lossless_exe_path: String,
    pub reflex: String,
    pub texture_detail: String,
    pub nvidia_shadow_replace: String,
    pub d3d12_dred: bool,
    pub byte_views_off: bool,
    pub agility_off: bool,
    pub multiplayer_enabled: bool,
    pub sixm_auto_check: bool,
    pub sixm_server_port: u16,
    #[serde(default)]
    pub playit_auto_start: bool,
    #[serde(default)]
    pub room_password: String,
    #[serde(default)]
    pub custom_cache_dir: String,
    #[serde(default)]
    pub custom_list_url: String,
    pub extra_env: BTreeMap<String, String>,
    #[serde(flatten)]
    pub unknown_fields: BTreeMap<String, Value>,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            hardware_profile: "amd_rx6750gre".into(),
            console: "series-s".into(),
            display_mode: "windowed".into(),
            resolution: "1920x1080".into(),
            frame_rate: "40".into(),
            stream_budget: "3000".into(),
            upscaler: "fsr".into(),
            upscaler_scale: "f10".into(),
            sharpening: "0.3".into(),
            frame_generation: "off".into(),
            fsr_fg_version: "auto".into(),
            antilag2: "default".into(),
            kept_mips_mb: "384".into(),
            pipeline_wait_ms: "8".into(),
            dstorage_staging_mb: "64".into(),
            preload_threads: "6".into(),
            pipeline_hold_priority: "below".into(),
            amd_no_live_quads: "all".into(),
            keep_drawn_pipelines: true,
            keep_world_load: true,
            quad_prewarm: false,
            audio_lock: true,
            skip_intro: true,
            perf_overlay: "f10".into(),
            language: "zh-CN".into(),
            last_known_total_pipelines: 59821,
            auto_check_update: true,
            include_prerelease: true,
            update_proxy: "auto".into(),
            fsr_version: "3.1".into(),
            even_pacing: false,
            no_tearing: true,
            opt_copy_batch: true,
            pipeline_blobs_memory_mb: "128".into(),
            active_preset: "cool_60".into(),
            osd_enabled: true,
            osd_style: "bar".into(),
            osd_corner: "top-left".into(),
            osd_opacity: 0.82,
            frame_generator: "mvfg".into(),
            fg_backend: "ngx".into(),
            mfg_unlocker: false,
            fg_external_mode: false,
            fg_launcher_override: false,
            lossless_exe_path: String::new(),
            reflex: "on".into(),
            texture_detail: "default".into(),
            nvidia_shadow_replace: "auto".into(),
            d3d12_dred: true,
            byte_views_off: false,
            agility_off: false,
            multiplayer_enabled: false,
            sixm_auto_check: true,
            sixm_server_port: 30120,
            playit_auto_start: false,
            room_password: String::new(),
            custom_cache_dir: String::new(),
            custom_list_url: String::new(),
            extra_env: BTreeMap::new(),
            unknown_fields: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TelemetrySnapshot {
    pub cpu_name: String,
    pub gpu_name: String,
    pub cpu_util_pct: f64,
    pub cpu_temp_c: Option<f64>,
    pub cpu_power_w: Option<f64>,
    pub cpu_temp_source: String,
    pub gpu_util_pct: Option<f64>,
    pub gpu_temp_c: Option<f64>,
    pub gpu_hotspot_c: Option<f64>,
    pub gpu_power_w: Option<f64>,
    pub gpu_clock_mhz: Option<i32>,
    pub gpu_fan_pct: Option<i32>,
    pub vram_used_mb: Option<f64>,
    pub vram_total_mb: Option<f64>,
    pub gpu_source: String,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub ram_util_pct: f64,
    pub fps: Option<f64>,
    pub larp_vram_mb: Option<f64>,
    pub net_down_kbps: Option<f64>,
    pub net_up_kbps: Option<f64>,
    pub net_ping_ms: Option<u32>,
    pub net_loss_pct: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CommitInfo {
    pub ram_total_gb: f64,
    pub page_file_total_gb: f64,
    pub commit_limit_gb: f64,
    pub commit_used_gb: f64,
    pub is_low_page_file: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CrashDiagResult {
    pub title: String,
    pub code: String,
    pub cause: String,
    pub suggestion: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseAssetInfo {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseSummary {
    pub tag: String,
    pub name: String,
    pub label: String,
    pub is_prerelease: bool,
    pub body: String,
    pub preferred_asset: String,
    pub preferred_url: String,
    pub expected_sha256: String,
    pub assets: Vec<ReleaseAssetInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseDetail {
    pub tag: String,
    pub preferred_asset: String,
    pub preferred_url: String,
    pub cache_impact: String,
    pub is_cache_none: bool,
    pub expected_sha: String,
    pub notes_summary: String,
    #[serde(default)]
    pub notes_full: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInfo {
    pub folder: String,
    pub label: String,
    pub version: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SaveEntry {
    pub name: String,
    pub title: String,
    pub subtitle: String,
    pub is_snapshot: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RoomEntry {
    pub name: String,
    pub addr: String,
    pub meta: String,
    pub join_cmd: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DynConfigItem {
    pub source_file: String,
    pub section: String,
    pub key: String,
    pub value: String,
    pub allowed: Vec<String>,
    pub title: String,
    pub desc: String,
    pub env_hint: String,
    pub synced_with_opt: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SixmHotkeys {
    pub menu_key: String,
    pub console_key: String,
    pub ride_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ControlsPayload {
    pub profile: String,
    pub sensitivity: String,
    pub ads_sensitivity: String,
    pub walk_scale: String,
    pub stick_drag_range: String,
    pub keyboard_driving: bool,
    pub vehicle_auto_center: bool,
    pub invert_y: bool,
    pub wheel_invert: bool,
    pub lmb_melee: bool,
    pub flight_mouse: bool,
    pub bindings: BTreeMap<String, String>,
    pub sixm: SixmHotkeys,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SixmClientSettings {
    pub player_name: String,
    pub api_url: String,
    pub use_local_bridge: bool,
    pub menu_key: String,
    pub console_key: String,
    pub ride_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SixmServerConfig {
    pub bind: String,
    pub list_name: String,
    pub public_listing: bool,
    pub list_url: String,
    pub public_addr: String,
    pub players_max: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PipelineCacheCandidate {
    pub cache_dir: String,
    pub larp_dir: String,
    pub source_version: String,
    pub blobs_dir_count: usize,
    pub drawn_pipelines: usize,
    pub pipelines_bin_mb: f64,
    pub dstorage_mb: f64,
    pub has_shaders: bool,
    pub is_warm: bool,
    pub modified_at: String,
    pub score: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PipelineCacheStatus {
    pub active_cache_dir: String,
    pub is_custom: bool,
    pub is_warm: bool,
    pub blobs_dir_count: usize,
    pub drawn_pipelines: usize,
    pub pipelines_bin_mb: f64,
    pub dstorage_mb: f64,
    pub has_shaders: bool,
    pub source_version: String,
    pub candidates: Vec<PipelineCacheCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLibsStatus {
    pub has_d3d12: bool,
    pub has_dlss: bool,
    pub has_fsr: bool,
    pub has_sdl3: bool,
    pub needs_full_package: bool,
    pub missing_items: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SysCheckItem {
    pub id: String,
    pub title: String,
    pub status: String,
    pub detail: String,
    pub fixable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SysDiagReport {
    pub score: u32,
    pub summary: String,
    pub gpu_tier: String,
    pub checks: Vec<SysCheckItem>,
    pub can_auto_fix_count: usize,
    pub needs_full_package: bool,
    pub needs_elevated_fix: bool,
}
