use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use percent_encoding::percent_decode_str;
use serde_json::{json, Value};
use windows::Win32::Foundation::{GlobalFree, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

use crate::adaptive::{
    build_full_dyn_items, discover_env_vars, ensure_settings_ini_with_updates, read_options_ini,
    read_settings_ini, run_adaptive_roundtrip_self_test, run_launch_matrix_self_test,
    run_sync_self_check, save_dyn_items,
};
use crate::bridge::{
    get_primary_lan_ipv4, get_public_ipv6_address, parse_join_cmd_for_favorite,
    run_bridge_self_check, SixMLocalBridge, SixmFavoriteServer,
};
use crate::config::{
    apply_universal_auto_preset, config_to_opt_state, detect_gpu_tier, load_unified,
    opt_state_to_config, save_unified,
};
use crate::controls::{run_controls_roundtrip_self_test, ControlsIniManager, KEY_DEFS};
use crate::fg_addons;
use crate::game_runner::{
    apply_nv_profile_1024, apply_system_stability_fix, auto_bind_previous_pipeline_cache_if_cold,
    backup_saves_snapshot, check_nv_profile, compute_prewarm_pct, count_disk_blobs_in_cache,
    detect_previous_pipeline_caches, ensure_game_dir_auto_detected, export_saves_zip,
    import_saves_zip, inspect_cache_dir, install_builtin_save, is_larp_running, list_saves,
    normalize_cache_dir_selection, pack_logs_zip, parse_log_telemetry, read_game_dir,
    read_larp_version_label, read_log_tail_shared, resolve_effective_cache_dir, resolve_game_exe,
    restore_save_snapshot, run_crash_diag_self_check, seed_builtin_save_if_needed,
    spawn_larp_process, stop_larp_processes, write_game_dir, BlobScanState,
};
use crate::hardware::{
    get_system_commit_info, parse_play_log_metrics, probe_static_hardware_info,
    read_tdr_delay_seconds, HardwareMonitor,
};
use crate::osd::OsdOverlay;
use crate::self_update;
use crate::sixm::{run_sixm_self_check, start_server_process, SixMManager, SixmServerHandle};
use crate::translator::ConfigTranslator;
use crate::tunnel::{run_tunnel_self_check, SixMPublicTunnel};
use crate::types::{
    ControlsPayload, DynConfigItem, EventCallback, LauncherConfig, PipelineCacheCandidate,
    PipelineCacheStatus, ReleaseDetail, ReleaseSummary, SixmHotkeys, SysCheckItem, SysDiagReport,
    UpdateChannel,
};
use crate::version::{
    check_runtime_libs_status, compare_version_tags, read_current_build_info, VersionManager,
};

pub const EMBEDDED_HTML: &[u8] = include_bytes!("../resources/larpcity-liquid-glass.html");
const EMBEDDED_SLIDE_01: &[u8] = include_bytes!("../resources/slides/01-gta6-keyart.jpg");
const EMBEDDED_SLIDE_02: &[u8] = include_bytes!("../resources/slides/02-vice-city-sunset.jpg");
const EMBEDDED_SLIDE_03: &[u8] = include_bytes!("../resources/slides/03-vice-city-aerial.jpg");
const EMBEDDED_SLIDE_04: &[u8] = include_bytes!("../resources/slides/04-leonida-keys-highway.jpg");

#[derive(Debug, Clone)]
pub enum HostAction {
    EmitWebJson(String),
    RevealWindow,
    DragWindow,
    ResizeWindow(u32),
    MinimizeWindow,
    ToggleMaxWindow,
    CloseWindow,
}

pub type HostActionSender = Arc<dyn Fn(HostAction) + Send + Sync>;

pub struct AppCore {
    pub larp_root: PathBuf,
    pub cfg: Mutex<LauncherConfig>,
    pub version_mgr: Mutex<VersionManager>,
    pub sixm_mgr: SixMManager,
    pub sixm_bridge: Arc<SixMLocalBridge>,
    pub sixm_tunnel: Arc<SixMPublicTunnel>,
    pub easytier: Arc<crate::easytier::EasyTierManager>,
    pub translator: Mutex<ConfigTranslator>,
    pub controls: Mutex<ControlsIniManager>,
    pub hardware: Arc<HardwareMonitor>,
    pub osd: Mutex<Option<Arc<OsdOverlay>>>,
    pub blob_scan: Arc<BlobScanState>,
    pub sync_blob_count: AtomicUsize,
    pub pipeline_candidates: Mutex<Vec<PipelineCacheCandidate>>,
    pub releases: Mutex<Vec<ReleaseSummary>>,
    pub selected_detail: Mutex<Option<ReleaseDetail>>,
    pub launcher_update: Mutex<Option<self_update::LauncherUpdateInfo>>,
    pub has_remote_update: AtomicBool,
    pub prewarm_complete: AtomicBool,
    pub osd_manual_preview: AtomicBool,
    pub update_cancel: Mutex<Arc<AtomicBool>>,
    pub server_handle: Mutex<Option<SixmServerHandle>>,
    pub last_claim_url: Mutex<String>,
    pub last_public_addr: Mutex<String>,
    pub hero_slide_count: usize,
    pub emit: EventCallback,
    pub host_sender: HostActionSender,
}

impl AppCore {
    pub fn new(
        larp_root: PathBuf,
        skip_bg: bool,
        host_sender: HostActionSender,
    ) -> Arc<Self> {
        let mut cfg = load_unified(&larp_root);
        let has_any_cfg = larp_root.join("larpcity-ui-config.json").exists()
            || larp_root.join("rx6750gre-ui-config.json").exists()
            || larp_root.join("rtx4060-ui-config.json").exists();
        let (_, gpu, vram_mb) = probe_static_hardware_info();
        let tier_info = detect_gpu_tier(&gpu, vram_mb);
        if !has_any_cfg && !gpu.is_empty() && !cfg.unknown_fields.contains_key("manual_profile") {
            apply_universal_auto_preset(&mut cfg, &gpu, vram_mb, "cool_60");
        }
        let chan = if cfg.hardware_profile == "nvidia_rtx4060" {
            UpdateChannel::Nvidia
        } else if has_any_cfg {
            UpdateChannel::Amd
        } else {
            tier_info.channel
        };

        let sender_for_emit = host_sender.clone();
        let emit: EventCallback = Arc::new(move |event_name: &str, data: Value| {
            let payload = json!({ "type": event_name, "data": data });
            if let Ok(json_str) = serde_json::to_string(&payload) {
                sender_for_emit(HostAction::EmitWebJson(json_str));
            }
        });

        let hero_slide_count = count_hero_slides(&larp_root);
        let exe_dir = crate::logger::resolve_exe_dir();
        let detected_game = ensure_game_dir_auto_detected(&larp_root, &exe_dir, false);
        let auto_bound_cache = if !skip_bg {
            auto_bind_previous_pipeline_cache_if_cold(&larp_root, &exe_dir, &mut cfg, false)
        } else {
            None
        };
        let effective_cache_dir = resolve_effective_cache_dir(&larp_root, &cfg.custom_cache_dir);
        let initial_candidates =
            detect_previous_pipeline_caches(&larp_root, &exe_dir, &effective_cache_dir, false);
        let blob_scan = Arc::new(BlobScanState::new());
        let initial_blobs = if skip_bg {
            count_disk_blobs_in_cache(&effective_cache_dir)
        } else {
            0
        };
        let sixm_mgr = SixMManager::new(&larp_root);

        if !skip_bg {
            if let Err(e) = seed_builtin_save_if_needed(&larp_root) {
                crate::logger::log_warn(&format!("builtin save seed skipped: {e}"));
            }
        }
        crate::logger::log_info(&format!(
            "AppCore ready: gpu='{}', vram_mb={:.0}, gameDir='{}', cacheDir='{}' (auto_reused={}), sixm_installed={} ({}), saves={}",
            gpu,
            vram_mb,
            detected_game
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            effective_cache_dir.display(),
            auto_bound_cache.is_some(),
            sixm_mgr.is_client_installed(),
            sixm_mgr.read_installed_client_tag(),
            list_saves(&larp_root).len()
        ));

        let core = Arc::new(Self {
            larp_root: larp_root.clone(),
            cfg: Mutex::new(cfg.clone()),
            version_mgr: Mutex::new(VersionManager::new(&larp_root, chan)),
            sixm_mgr,
            sixm_bridge: Arc::new(SixMLocalBridge::new(&larp_root)),
            sixm_tunnel: Arc::new(SixMPublicTunnel::new(&larp_root)),
            easytier: Arc::new(crate::easytier::EasyTierManager::new(&larp_root)),
            translator: Mutex::new(ConfigTranslator::new(&larp_root)),
            controls: Mutex::new(ControlsIniManager::new(&larp_root)),
            hardware: Arc::new(HardwareMonitor::new()),
            osd: Mutex::new(None),
            blob_scan,
            sync_blob_count: AtomicUsize::new(initial_blobs),
            pipeline_candidates: Mutex::new(initial_candidates),
            releases: Mutex::new(Vec::new()),
            selected_detail: Mutex::new(None),
            launcher_update: Mutex::new(None),
            has_remote_update: AtomicBool::new(false),
            prewarm_complete: AtomicBool::new(false),
            osd_manual_preview: AtomicBool::new(false),
            update_cancel: Mutex::new(Arc::new(AtomicBool::new(false))),
            server_handle: Mutex::new(None),
            last_claim_url: Mutex::new(String::new()),
            last_public_addr: Mutex::new(String::new()),
            hero_slide_count,
            emit,
            host_sender,
        });

        if !skip_bg {
            core.start_background_services();
        }
        core
    }

    pub fn ensure_osd(&self) -> Arc<OsdOverlay> {
        let mut guard = self.osd.lock().unwrap();
        if let Some(o) = guard.as_ref() {
            return o.clone();
        }
        let cfg = self.cfg.lock().unwrap().clone();
        let o = Arc::new(OsdOverlay::new());
        o.apply_config(&cfg.osd_style, &cfg.osd_corner, cfg.osd_opacity);
        *guard = Some(o.clone());
        o
    }

    pub fn toggle_osd_from_hotkey(&self) {
        let enabled_now = {
            let mut cfg = self.cfg.lock().unwrap();
            cfg.osd_enabled = !cfg.osd_enabled;
            let _ = save_unified(&self.larp_root, &cfg);
            cfg.osd_enabled
        };
        self.osd_manual_preview.store(enabled_now, Ordering::Relaxed);
        let o = self.ensure_osd();
        o.update_telemetry(&self.hardware.latest_snapshot());
        o.set_visible(enabled_now);
        (self.emit)("toast", json!(if enabled_now { "性能浮窗已开启 (Alt+F12)" } else { "性能浮窗已隐藏" }));
    }

    fn start_background_services(self: &Arc<Self>) {
        // 1. Hardware snapshot listener -> updates OSD & pushes WebView2 1Hz telemetry
        let weak = Arc::downgrade(self);
        self.hardware.add_snapshot_listener(Arc::new(move |snap| {
            let Some(app) = weak.upgrade() else { return };
            let log_path = app.larp_root.join("logs").join("play.log");
            let lm = parse_play_log_metrics(&log_path);
            let tail_lines = read_log_tail_shared(&log_path, 40);
            let lt = parse_log_telemetry(&tail_lines);
            let running = is_larp_running();

            let mut snap_mut = snap.clone();
            snap_mut.fps = lm.fps.or(lt.fps);
            snap_mut.larp_vram_mb = lm.larp_vram_mb.or(lt.vram_used_mb);
            let srv_online = app
                .server_handle
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|h| h.is_running()))
                .unwrap_or(false);
            if srv_online {
                let players = app.sixm_mgr.read_online_players_snapshot();
                if let Some(best) = players
                    .iter()
                    .filter_map(|p| p.ping.map(|ms| (ms, p.loss.unwrap_or(0))))
                    .max_by_key(|(ms, _)| *ms)
                {
                    snap_mut.net_ping_ms = Some(best.0);
                    snap_mut.net_loss_pct = Some(best.1);
                }
            }
            if snap_mut.fps.is_some() {
                app.hardware.update_game_metrics(snap_mut.fps, snap_mut.larp_vram_mb);
            }
            if lt.prewarm_complete {
                app.prewarm_complete.store(true, Ordering::Relaxed);
            }

            // Update native Win32 OSD if active
            let osd_want = app.cfg.lock().map(|c| c.osd_enabled).unwrap_or(false) && running
                || app.osd_manual_preview.load(Ordering::Relaxed);
            if let Some(o) = app.osd.lock().unwrap().as_ref() {
                if osd_want {
                    o.update_telemetry(&snap_mut);
                    if !o.is_visible() {
                        o.set_visible(true);
                    }
                } else if o.is_visible() {
                    o.set_visible(false);
                }
            } else if osd_want {
                let o = app.ensure_osd();
                o.update_telemetry(&snap_mut);
                o.set_visible(true);
            }

            // Push telemetry to WebView2
            let gpu_t = snap_mut
                .gpu_temp_c
                .map(|t| format!("{t:.0}°C"))
                .unwrap_or_else(|| {
                    snap_mut
                        .cpu_temp_c
                        .map(|t| format!("{t:.0}°C"))
                        .unwrap_or_else(|| "--".into())
                });
            let vram_t = snap_mut
                .vram_used_mb
                .or(snap_mut.larp_vram_mb)
                .map(|mb| format!("{:.1}G", mb / 1024.0))
                .unwrap_or_else(|| format!("{:.1}G", snap_mut.ram_used_gb));
            let known_total = app.cfg.lock().map(|c| c.last_known_total_pipelines).unwrap_or(83912);
            let blobs = app.sync_blob_count.load(Ordering::Relaxed).max(app.blob_scan.disk_blob_count());
            let p_complete = app.prewarm_complete.load(Ordering::Relaxed);
            let cache_pct = format!("{:.1}%", compute_prewarm_pct(blobs, known_total, p_complete));
            let fps_text = snap_mut
                .fps
                .map(|f| format!("{f:.1} FPS"))
                .unwrap_or_else(|| "-- FPS".into());
            let tail = tail_lines.join("\n");

            (app.emit)(
                "telemetry",
                json!({
                    "gpuTemp": gpu_t,
                    "vramText": vram_t,
                    "cachePct": cache_pct,
                    "fpsText": fps_text,
                    "isGameRunning": running,
                    "playLogTail": tail,
                }),
            );
        }));
        self.hardware.start();

        // 2. Async blob scan & background full-drive game directory / pipeline cache search if needed
        let initial_cache_dir = {
            let cfg_snap = self.cfg.lock().unwrap();
            resolve_effective_cache_dir(&self.larp_root, &cfg_snap.custom_cache_dir)
        };
        self.blob_scan.trigger_async_scan_dir(
            initial_cache_dir.clone(),
            true,
            Some(self.emit.clone()),
        );
        if !inspect_cache_dir(&initial_cache_dir).is_warm {
            let weak = Arc::downgrade(self);
            thread::spawn(move || {
                let Some(app) = weak.upgrade() else { return };
                let exe_dir = crate::logger::resolve_exe_dir();
                let mut cfg_snap = app.cfg.lock().unwrap().clone();
                if let Some(best) = auto_bind_previous_pipeline_cache_if_cold(
                    &app.larp_root,
                    &exe_dir,
                    &mut cfg_snap,
                    true,
                ) {
                    {
                        let mut g = app.cfg.lock().unwrap();
                        g.custom_cache_dir = best.cache_dir.clone();
                    }
                    let eff = resolve_effective_cache_dir(&app.larp_root, &best.cache_dir);
                    let candidates =
                        detect_previous_pipeline_caches(&app.larp_root, &exe_dir, &eff, true);
                    *app.pipeline_candidates.lock().unwrap() = candidates;
                    app.blob_scan
                        .trigger_async_scan_dir(eff, true, Some(app.emit.clone()));
                    (app.emit)("stateSync", app.build_web_app_state());
                    (app.emit)(
                        "toast",
                        json!(format!(
                            "已自动检测到旧版管线缓存（{}），已零拷贝复用以减少重新编译",
                            best.source_version
                        )),
                    );
                } else {
                    let candidates = detect_previous_pipeline_caches(
                        &app.larp_root,
                        &exe_dir,
                        &initial_cache_dir,
                        true,
                    );
                    *app.pipeline_candidates.lock().unwrap() = candidates;
                    (app.emit)("stateSync", app.build_web_app_state());
                }
            });
        }
        if resolve_game_exe(&self.larp_root).is_none() {
            let weak = Arc::downgrade(self);
            thread::spawn(move || {
                let Some(app) = weak.upgrade() else { return };
                let exe_dir = crate::logger::resolve_exe_dir();
                if let Some(found) = ensure_game_dir_auto_detected(&app.larp_root, &exe_dir, true) {
                    (app.emit)("stateSync", app.build_web_app_state());
                    (app.emit)(
                        "toast",
                        json!(format!("已自动检测到游戏目录：{}", found.display())),
                    );
                }
            });
        }

        // 3. SixM local bridge + initial room list sync
        let bridge = self.sixm_bridge.clone();
        let sixm_mgr_root = self.larp_root.clone();
        let auto_check = self.cfg.lock().map(|c| c.auto_check_update).unwrap_or(true);
        let core_clone = Arc::clone(self);
        thread::spawn(move || {
            let mgr = SixMManager::new(&sixm_mgr_root);
            let mut cs = mgr.read_client_settings();
            if bridge.start() {
                if cs.use_local_bridge {
                    let _ = mgr.save_client_settings(&cs, Some(&bridge.base_url()));
                } else {
                    cs.use_local_bridge = true;
                    let _ = mgr.save_client_settings(&cs, Some(&bridge.base_url()));
                }
            }
            let (proxy, custom_list_url) = core_clone
                .cfg
                .lock()
                .map(|c| (c.update_proxy.clone(), c.custom_list_url.clone()))
                .unwrap_or_default();
            let list_url = if !custom_list_url.trim().is_empty() {
                custom_list_url
            } else {
                cs.api_url.clone()
            };
            let _ = bridge.refresh_remote_cache(&list_url, Some(&proxy));
            if auto_check {
                core_clone.silent_startup_update_check();
            } else {
                (core_clone.emit)("stateSync", core_clone.build_web_app_state());
            }
        });
    }

    fn silent_startup_update_check(&self) {
        let (inc_pre, proxy, cur_tag) = {
            let cfg = self.cfg.lock().unwrap();
            let cur = read_current_build_info(&self.larp_root).version_tag;
            (cfg.include_prerelease, cfg.update_proxy.clone(), cur)
        };
        let rels_res = {
            let vm = self.version_mgr.lock().unwrap();
            vm.fetch_releases(inc_pre, &proxy)
        };
        let mut larp_new = false;
        if let Ok(rels) = rels_res {
            if let Some(first) = rels.first() {
                let first_tag = first.tag.clone();
                larp_new = compare_version_tags(&first_tag, &cur_tag).is_gt();
                let detail = {
                    let vm = self.version_mgr.lock().unwrap();
                    vm.fetch_release_detail(&first_tag, &proxy).ok()
                };
                *self.releases.lock().unwrap() = rels;
                if let Some(d) = detail {
                    *self.selected_detail.lock().unwrap() = Some(d);
                }
            }
        }
        let mut sixm_new = false;
        if let Ok((latest_sixm, _, _)) = crate::sixm::check_remote_latest(Some(&proxy)) {
            let cur_sixm = self.sixm_mgr.read_installed_client_tag();
            if cur_sixm == "未安装" || crate::sixm::compare_sixm_tags(&latest_sixm, &cur_sixm).is_gt() {
                sixm_new = true;
            }
        }
        let lu = self_update::check_launcher_update(&proxy);
        let launcher_new = lu.has_update;
        *self.launcher_update.lock().unwrap() = Some(lu);
        self.has_remote_update.store(larp_new || sixm_new || launcher_new, Ordering::Relaxed);
        (self.emit)("stateSync", self.build_web_app_state());
    }

    pub fn build_web_app_state(&self) -> Value {
        let cfg = self.cfg.lock().unwrap().clone();
        let cur = read_current_build_info(&self.larp_root);
        let version_label = read_larp_version_label(&self.larp_root);
        let (cpu, gpu, vram_mb) = probe_static_hardware_info();
        let tier_info = detect_gpu_tier(&gpu, vram_mb);
        let snap = self.hardware.latest_snapshot();
        let commit = get_system_commit_info();

        let (dyn_list, settings_count) = {
            let tr = self.translator.lock().unwrap();
            let s_ini = read_settings_ini(&self.larp_root);
            let list = build_full_dyn_items(&self.larp_root, &cfg, &tr);
            (list, s_ini.len())
        };

        let _ = settings_count;
        let dyn_json: Vec<Value> = dyn_list
            .into_iter()
            .map(|d| {
                json!({
                    "sourceFile": d.source_file,
                    "section": d.section,
                    "key": d.key,
                    "value": d.value,
                    "allowed": d.allowed,
                    "title": d.title,
                    "desc": d.desc,
                    "envHint": d.env_hint,
                    "syncedWithOpt": d.synced_with_opt,
                })
            })
            .collect();

        let controls_payload = self.controls.lock().unwrap().load();
        let rooms = self.sixm_bridge.list_rooms();
        let client_cfg = self.sixm_mgr.read_client_settings();
        let srv_cfg = self.sixm_mgr.load_server_config();
        let (srv_running, srv_console, srv_live_fp) = {
            let mut g = self.server_handle.lock().unwrap();
            if let Some(h) = g.as_mut() {
                (h.is_running(), h.recent_lines().join("\n"), h.fingerprint())
            } else {
                (false, String::new(), String::new())
            }
        };
        let port = self.current_server_port(&srv_cfg);
        let cached_pub = self.last_public_addr.lock().unwrap().clone();
        let playit_addr = self.sixm_tunnel.last_tunnel_address();
        let server_public_addr = if !cached_pub.is_empty() {
            cached_pub
        } else if !srv_cfg.public_addr.trim().is_empty() {
            srv_cfg.public_addr.trim().to_string()
        } else {
            playit_addr.clone()
        };
        let server_lan_addr = format!("{}:{port}", get_primary_lan_ipv4());
        let server_fp = if !srv_live_fp.is_empty() {
            srv_live_fp
        } else {
            self.sixm_mgr.read_server_cert_fingerprint()
        };
        let playit_running = self.sixm_tunnel.is_running();
        let playit_claim = self.last_claim_url.lock().unwrap().clone();
        let saves = list_saves(&self.larp_root);
        let rels = self.releases.lock().unwrap().clone();
        let snaps = self.version_mgr.lock().unwrap().list_local_snapshots();
        let chan_name = self.version_mgr.lock().unwrap().channel_name().to_string();
        let sel_detail = self.selected_detail.lock().unwrap().clone();
        let lu = self
            .launcher_update
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| self_update::LauncherUpdateInfo {
                current_version: self_update::LAUNCHER_VERSION.to_string(),
                latest_version: self_update::LAUNCHER_VERSION.to_string(),
                release_url: format!("https://github.com/{}/releases", self_update::LAUNCHER_REPO),
                ..Default::default()
            });

        let ram_str = if snap.ram_total_gb > 0.0 {
            format!(" · {:.0} GB", snap.ram_total_gb)
        } else {
            String::new()
        };
        let hw_sub = format!(
            "统一引擎自动识别 · {} ({})",
            tier_info.tier_label,
            match chan_name.as_str() {
                "NVIDIA" => "NVIDIA RTX DX12",
                "INTEL_ARC" => "Intel Arc XeSS",
                _ => "AMD RDNA / Vulkan",
            }
        );

        let opt = config_to_opt_state(&cfg);
        let runtime_libs = check_runtime_libs_status(&self.larp_root, tier_info.channel);
        let tdr_delay_sec = read_tdr_delay_seconds();
        let upd_headline = if let Some(first) = rels.first() {
            format!("最新可选：{}", first.tag)
        } else {
            format!("当前运行：{}", cur.version_tag)
        };
        let upd_subline = if runtime_libs.needs_full_package {
            format!(
                "当前通道：{} · 检测到缺少完整运行库，已自动切换 FULL 完整包",
                chan_name
            )
        } else {
            format!(
                "当前通道：{} · 官方源 git.larpcity.xyz · 着色器缓存自动保护 · 逐行 SHA-256 校验",
                chan_name
            )
        };

        let sixm_status_meta = if self.sixm_mgr.is_client_installed() {
            format!(
                "客户端 {} · 私服 {}",
                self.sixm_mgr.read_installed_client_tag(),
                self.sixm_mgr.read_installed_server_tag()
            )
        } else {
            "尚未安装 SixM 客户端（更新页点击同步即可一键安装）".to_string()
        };

        let effective_cache_dir = resolve_effective_cache_dir(&self.larp_root, &cfg.custom_cache_dir);
        let cache_info = inspect_cache_dir(&effective_cache_dir);
        let is_custom_cache = effective_cache_dir != self.larp_root.join("cache");
        let cache_candidates = self.pipeline_candidates.lock().unwrap().clone();
        let pipeline_cache_status = PipelineCacheStatus {
            active_cache_dir: effective_cache_dir.to_string_lossy().into_owned(),
            is_custom: is_custom_cache,
            is_warm: cache_info.is_warm,
            blobs_dir_count: cache_info.blobs_dir_count,
            drawn_pipelines: cache_info.drawn_pipelines,
            pipelines_bin_mb: cache_info.pipelines_bin_mb,
            dstorage_mb: cache_info.dstorage_mb,
            has_shaders: cache_info.has_shaders,
            source_version: cache_info.source_version,
            candidates: cache_candidates,
        };
        let (mp_remote_ok, mp_remote_status) = self.sixm_bridge.remote_status();

        json!({
            "versionLabel": version_label,
            "currentVersion": cur.version_tag,
            "gameDir": read_game_dir(&self.larp_root).unwrap_or_default(),
            "pipelineCache": pipeline_cache_status,
            "updateProxy": cfg.update_proxy,
            "customListUrl": cfg.custom_list_url,
            "mpRemoteOk": mp_remote_ok,
            "mpRemoteStatus": mp_remote_status,
            "logFilePath": crate::logger::log_file_path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            "launcherVersion": self_update::LAUNCHER_VERSION,
            "launcherRepo": self_update::LAUNCHER_REPO,
            "launcherUpdate": {
                "currentVersion": lu.current_version,
                "latestVersion": lu.latest_version,
                "hasUpdate": lu.has_update,
                "downloadUrl": lu.download_url,
                "expectedSha256": lu.expected_sha256,
                "releaseUrl": lu.release_url,
                "notesSummary": lu.notes_summary,
                "notesFull": lu.notes_full,
                "error": lu.error,
            },
            "hasUpdate": self.has_remote_update.load(Ordering::Relaxed),
            "hardwareProfile": cfg.hardware_profile,
            "gpuVendor": tier_info.vendor,
            "vramGb": if vram_mb > 0.0 { (vram_mb / 1024.0 * 10.0).round() / 10.0 } else { 0.0 },
            "gpuTierLabel": tier_info.tier_label,
            "hwSummary": format!("{gpu} · {cpu}{ram_str}"),
            "hwSub": hw_sub,
            "commitInfo": {
                "ramTotalGb": (commit.ram_total_gb * 10.0).round() / 10.0,
                "pageFileTotalGb": (commit.page_file_total_gb * 10.0).round() / 10.0,
                "commitLimitGb": (commit.commit_limit_gb * 10.0).round() / 10.0,
                "commitUsedGb": (commit.commit_used_gb * 10.0).round() / 10.0,
                "isLowPageFile": commit.is_low_page_file,
            },
            "opt": opt,
            "runtimeLibs": runtime_libs,
            "tdrDelaySec": tdr_delay_sec,
            "fgAddons": fg_addons::probe_fg_addons(&self.larp_root, &cfg.lossless_exe_path),
            "multiplayerEnabled": cfg.multiplayer_enabled,
            "isGameRunning": is_larp_running(),
            "dynItems": dyn_json,
            "controls": controls_payload,
            "rooms": rooms,
            "playerName": client_cfg.player_name,
            "sixmStatusMeta": sixm_status_meta,
            "serverName": srv_cfg.list_name,
            "serverPort": port,
            "serverRunning": srv_running,
            "serverPlayers": if srv_running { self.sixm_mgr.read_online_players_snapshot() } else { Vec::new() },
            "serverPublicAddr": server_public_addr,
            "serverLanAddr": server_lan_addr,
            "serverFingerprint": server_fp,
            "serverPublicListing": srv_cfg.public_listing,
            "playitAutoStart": cfg.playit_auto_start,
            "roomPassword": cfg.room_password,
            "playitRunning": playit_running,
            "playitAddr": playit_addr,
            "playitClaimUrl": playit_claim,
            "srvConsole": srv_console,
            "saves": saves,
            "releases": rels.iter().map(|r| json!({
                "tag": r.tag,
                "label": r.label,
                "isPre": r.is_prerelease
            })).collect::<Vec<_>>(),
            "snapshots": snaps.iter().map(|s| json!({
                "folder": s.folder,
                "label": s.label
            })).collect::<Vec<_>>(),
            "updHeadline": upd_headline,
            "updSubline": upd_subline,
            "selectedDetail": sel_detail.map(|d| json!({
                "tag": d.tag,
                "preferredAsset": d.preferred_asset,
                "cacheImpact": d.cache_impact,
                "isCacheNone": d.is_cache_none,
                "expectedSha": d.expected_sha,
                "notesSummary": d.notes_summary,
                "notesFull": d.notes_full
            })),
            "sixmClientVer": self.sixm_mgr.read_installed_client_tag(),
        })
    }

    pub fn handle_rpc_json(self: &Arc<Self>, raw: &str) {
        let Ok(root) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let id = root.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let cmd = root.get("cmd").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let payload = root.get("payload").cloned().unwrap_or(Value::Null);

        if cmd == "ui.ready" {
            (self.host_sender)(HostAction::RevealWindow);
            if !id.is_empty() {
                self.send_rpc_ok(&id, json!({ "ok": true }));
            }
            return;
        }
        if cmd == "window.drag" {
            (self.host_sender)(HostAction::DragWindow);
            self.send_rpc_ok(&id, json!({ "ok": true }));
            return;
        }
        if cmd == "window.resize" {
            let dir = payload.get("dir").and_then(|v| v.as_str()).unwrap_or("");
            let ht: u32 = match dir {
                "w" => 10,   // HTLEFT
                "e" => 11,   // HTRIGHT
                "n" => 12,   // HTTOP
                "nw" => 13,  // HTTOPLEFT
                "ne" => 14,  // HTTOPRIGHT
                "s" => 15,   // HTBOTTOM
                "sw" => 16,  // HTBOTTOMLEFT
                "se" => 17,  // HTBOTTOMRIGHT
                _ => 0,
            };
            if ht != 0 {
                (self.host_sender)(HostAction::ResizeWindow(ht));
            }
            self.send_rpc_ok(&id, json!({ "ok": ht != 0 }));
            return;
        }
        if cmd == "window.min" {
            (self.host_sender)(HostAction::MinimizeWindow);
            self.send_rpc_ok(&id, json!({ "ok": true }));
            return;
        }
        if cmd == "window.max" {
            (self.host_sender)(HostAction::ToggleMaxWindow);
            self.send_rpc_ok(&id, json!({ "ok": true }));
            return;
        }
        if cmd == "window.close" {
            (self.host_sender)(HostAction::CloseWindow);
            self.send_rpc_ok(&id, json!({ "ok": true }));
            return;
        }

        let app = Arc::clone(self);
        thread::spawn(move || {
            let res = app.execute_command(&cmd, &payload);
            match res {
                Ok(val) => app.send_rpc_ok(&id, val),
                Err(err) => app.send_rpc_err(&id, &err),
            }
        });
    }

    fn send_rpc_ok(&self, id: &str, data: Value) {
        let msg = json!({ "type": "res", "id": id, "ok": true, "data": data });
        if let Ok(s) = serde_json::to_string(&msg) {
            (self.host_sender)(HostAction::EmitWebJson(s));
        }
    }

    fn send_rpc_err(&self, id: &str, err: &str) {
        crate::logger::log_error(&format!("RPC error [{id}]: {err}"));
        let msg = json!({ "type": "res", "id": id, "ok": false, "error": err });
        if let Ok(s) = serde_json::to_string(&msg) {
            (self.host_sender)(HostAction::EmitWebJson(s));
        }
    }

    fn current_server_port(&self, srv_cfg: &crate::types::SixmServerConfig) -> u16 {
        let saved = self.cfg.lock().unwrap().sixm_server_port;
        let fallback = if saved >= 1024 { saved } else { 30120 };
        crate::sixm::parse_port_from_bind(&srv_cfg.bind, fallback)
    }

    fn current_server_fingerprint(&self) -> String {
        let live = self
            .server_handle
            .lock()
            .unwrap()
            .as_ref()
            .map(|h| h.fingerprint())
            .unwrap_or_default();
        if !live.is_empty() {
            live
        } else {
            self.sixm_mgr.read_server_cert_fingerprint()
        }
    }

    fn apply_public_addr_and_sync(
        self: &Arc<Self>,
        addr: &str,
        restart_if_running: bool,
    ) -> Result<bool, String> {
        let clean = addr.trim().to_string();
        *self.last_public_addr.lock().unwrap() = clean.clone();
        let mut srv_cfg = self.sixm_mgr.load_server_config();
        let changed = srv_cfg.public_addr.trim() != clean;
        srv_cfg.public_addr = clean.clone();
        if !clean.is_empty() {
            srv_cfg.public_listing = true;
        }
        self.sixm_mgr.save_server_config(&srv_cfg)?;

        let mut restarted = false;
        let running_now = {
            let mut g = self.server_handle.lock().unwrap();
            if let Some(h) = g.as_mut() {
                h.is_running()
            } else {
                false
            }
        };

        if running_now && restart_if_running && changed {
            let old = { self.server_handle.lock().unwrap().take() };
            if let Some(h) = old {
                let _ = h.stop();
            }
            crate::sixm::kill_orphan_sixm_servers();
            std::thread::sleep(std::time::Duration::from_millis(150));
            let proxy = self.cfg.lock().unwrap().update_proxy.clone();
            let handle = start_server_process(&self.larp_root, Some(&proxy), self.emit.clone())?;
            let fp = handle.fingerprint();
            self.sixm_bridge
                .update_local_server(handle.is_running(), &srv_cfg, &fp, &get_primary_lan_ipv4());
            *self.server_handle.lock().unwrap() = Some(handle);
            restarted = true;
        } else {
            let fp = self.current_server_fingerprint();
            self.sixm_bridge
                .update_local_server(running_now, &srv_cfg, &fp, &get_primary_lan_ipv4());
        }
        Ok(restarted)
    }

    fn start_playit_with_sync(self: &Arc<Self>) -> Result<(Option<String>, Option<String>, String), String> {
        let proxy = self.cfg.lock().unwrap().update_proxy.clone();
        let srv_cfg = self.sixm_mgr.load_server_config();
        let port = self.current_server_port(&srv_cfg);
        let weak = Arc::downgrade(self);
        let on_ready: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |discovered| {
            if let Some(app) = weak.upgrade() {
                let _ = app.apply_public_addr_and_sync(&discovered, true);
                (app.emit)("toast", json!(format!("Playit 公网地址已自动生效：{discovered}")));
                (app.emit)("stateSync", app.build_web_app_state());
            }
        });
        let (claim, addr, status) = self.sixm_tunnel.start_playit(
            port,
            Some(&proxy),
            Some(self.emit.clone()),
            Some(on_ready),
        )?;
        if let Some(ref c) = claim {
            *self.last_claim_url.lock().unwrap() = c.clone();
            let _ = set_clipboard_text(c);
        }
        if let Some(ref a) = addr {
            let _ = self.apply_public_addr_and_sync(a, true);
        }
        Ok((claim, addr, status))
    }

    pub fn execute_command(self: &Arc<Self>, cmd: &str, p: &Value) -> Result<Value, String> {
        let get_str = |k: &str, def: &str| -> String {
            p.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or(def)
                .to_string()
        };
        let get_bool = |k: &str, def: bool| -> bool {
            p.get(k).and_then(|v| v.as_bool()).unwrap_or(def)
        };

        match cmd {
            "app.getState" => Ok(self.build_web_app_state()),

            "mp.toggle" => {
                let en = get_bool("enabled", false);
                let mut cfg = self.cfg.lock().unwrap();
                cfg.multiplayer_enabled = en;
                save_unified(&self.larp_root, &cfg)?;
                Ok(json!({ "ok": true, "enabled": en }))
            }

            "launch.start" => {
                let online = get_bool("online", true);
                let cfg_snap = {
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.multiplayer_enabled = online;
                    save_unified(&self.larp_root, &cfg)?;
                    cfg.clone()
                };
                let (_, gpu, _) = probe_static_hardware_info();
                if detect_gpu_tier(&gpu, 0.0).vendor == "NVIDIA" || cfg_snap.hardware_profile == "nvidia_rtx4060" {
                    let nv = check_nv_profile(&self.larp_root);
                    if nv.has_nvidia_driver && !nv.ok {
                        let _ = apply_nv_profile_1024(&self.larp_root);
                    }
                }
                spawn_larp_process(&self.larp_root, &cfg_snap, false, false, Some(self.emit.clone()))?;
                Ok(json!({
                    "ok": true,
                    "msg": if online { "正在以联机模式启动游戏..." } else { "正在以单人纯净模式启动..." }
                }))
            }

            "launch.prewarm" => {
                let cfg_snap = self.cfg.lock().unwrap().clone();
                spawn_larp_process(&self.larp_root, &cfg_snap, false, true, Some(self.emit.clone()))?;
                Ok(json!({ "ok": true, "msg": "已发起单人纯净管线预编译" }))
            }

            "launch.stop" => {
                let _ = stop_larp_processes();
                Ok(json!({ "ok": true, "msg": "已请求安全暂停游戏" }))
            }

            "launch.selectGameDir" => {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title("选择 GTA 6 / LarpCity 游戏根目录")
                    .set_directory(&self.larp_root)
                    .pick_folder()
                {
                    write_game_dir(&self.larp_root, &dir)?;
                    let gdir = dir.to_string_lossy().to_string();
                    crate::logger::log_info(&format!("user selected gameDir={gdir}"));
                    Ok(json!({ "ok": true, "gameDir": gdir, "state": self.build_web_app_state(), "msg": format!("已绑定游戏目录：{gdir}") }))
                } else {
                    Ok(json!({ "ok": false, "msg": "未更改游戏目录" }))
                }
            }

            "launch.autoDetectGameDir" => {
                let exe_dir = crate::logger::resolve_exe_dir();
                if let Some(found) = ensure_game_dir_auto_detected(&self.larp_root, &exe_dir, true) {
                    let gdir = found.to_string_lossy().to_string();
                    Ok(json!({
                        "ok": true,
                        "gameDir": gdir,
                        "state": self.build_web_app_state(),
                        "msg": format!("已自动识别并绑定游戏目录：{gdir}")
                    }))
                } else {
                    crate::logger::log_warn("autoDetectGameDir failed: game_scarlett_master.exe not found");
                    Ok(json!({
                        "ok": false,
                        "msg": "未自动搜索到 game_scarlett_master.exe，请手动点「选择目录」指定。"
                    }))
                }
            }

            "osd.toggle" => {
                let cur_on = self.cfg.lock().unwrap().osd_enabled;
                let en = get_bool("enabled", !cur_on);
                {
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.osd_enabled = en;
                    let _ = save_unified(&self.larp_root, &cfg);
                }
                self.osd_manual_preview.store(en, Ordering::Relaxed);
                let o = self.ensure_osd();
                o.update_telemetry(&self.hardware.latest_snapshot());
                o.set_visible(en);
                Ok(json!({ "ok": true }))
            }

            "opt.apply" => {
                let thermal = get_str("thermal", "smart");
                let display = get_str("display", "fs1k");
                let upscale = get_str("upscale", "fsr");
                let vram = get_str("vram", "full");
                let fg_override = get_bool("fgOverride", false);
                let fg = get_bool("fg", true);
                let fg_engine_raw = get_str("fgEngine", "");
                let fg_engine = if fg_engine_raw.trim().is_empty() {
                    if fg {
                        self.cfg.lock().unwrap().frame_generator.clone()
                    } else {
                        "off".to_string()
                    }
                } else {
                    fg_engine_raw
                };
                let fg_mult = get_str("fgMult", "2x");
                let mfg_unlocker = get_bool("mfgUnlocker", false);
                let weather = get_bool("weather", false);
                let auto_osd = get_bool("autoOsd", true);

                let (_, gpu, vram_mb) = probe_static_hardware_info();
                let tier_info = detect_gpu_tier(&gpu, vram_mb);
                let updated_cfg = {
                    let mut cfg = self.cfg.lock().unwrap();
                    if !gpu.is_empty() {
                        cfg.hardware_profile = tier_info.legacy_profile.to_string();
                    }
                    opt_state_to_config(
                        &mut cfg,
                        &thermal,
                        &display,
                        &upscale,
                        &vram,
                        fg_override,
                        &fg_engine,
                        &fg_mult,
                        mfg_unlocker,
                        weather,
                        auto_osd,
                    );
                    save_unified(&self.larp_root, &cfg)?;
                    cfg.clone()
                };

                if updated_cfg.fg_launcher_override && updated_cfg.fg_external_mode {
                    let _ = fg_addons::set_optiscaler_active(&self.larp_root, false);
                }
                if updated_cfg.fg_launcher_override
                    && updated_cfg.frame_generator.eq_ignore_ascii_case("ditto")
                    && fg_addons::probe_fg_addons(&self.larp_root, &updated_cfg.lossless_exe_path)
                        .ditto_installed
                {
                    let _ = fg_addons::ensure_dittosr_ini(&self.larp_root, true);
                }

                let settings_ini = self.larp_root.join("data").join("7952987A").join("settings.ini");
                let _ = sync_cfg_to_settings_ini(
                    &settings_ini,
                    &updated_cfg,
                    updated_cfg.fg_launcher_override,
                    Some(weather),
                    false,
                );
                Ok(json!({ "ok": true, "state": self.build_web_app_state() }))
            }

            "opt.resetAuto" => {
                let (_, gpu, vram_mb) = probe_static_hardware_info();
                let info = detect_gpu_tier(&gpu, vram_mb);
                {
                    let mut vm = self.version_mgr.lock().unwrap();
                    vm.set_channel(info.channel);
                }
                let updated_cfg = {
                    let mut cfg = self.cfg.lock().unwrap();
                    apply_universal_auto_preset(&mut cfg, &gpu, vram_mb, "cool_60");
                    cfg.fg_launcher_override = false;
                    cfg.no_tearing = false;
                    cfg.keep_drawn_pipelines = false;
                    cfg.keep_world_load = false;
                    cfg.opt_copy_batch = false;
                    cfg.d3d12_dred = false;
                    save_unified(&self.larp_root, &cfg)?;
                    cfg.clone()
                };
                let settings_ini = self.larp_root.join("data").join("7952987A").join("settings.ini");
                let _ = sync_cfg_to_settings_ini(&settings_ini, &updated_cfg, true, None, true);
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": format!("已按 {} 恢复最佳稳帧配置并写入 settings.ini", info.tier_label)
                }))
            }

            "fg.installDitto" => {
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                let cancel = Arc::new(AtomicBool::new(false));
                let ver = fg_addons::install_dittosr(&self.larp_root, &proxy, &cancel, Some(&self.emit))?;
                {
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.fg_launcher_override = true;
                    cfg.fg_external_mode = false;
                    cfg.frame_generator = "ditto".to_string();
                    cfg.frame_generation = "2x".to_string();
                    cfg.upscaler = "dittosr".to_string();
                    save_unified(&self.larp_root, &cfg)?;
                }
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": format!("DittoSR {ver} 已安装并切换为轻量插帧引擎")
                }))
            }

            "fg.installOptiscaler" => {
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                let cancel = Arc::new(AtomicBool::new(false));
                let ver = fg_addons::install_optiscaler(&self.larp_root, &proxy, &cancel, Some(&self.emit))?;
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": format!("OptiScaler {ver} 已安装并启用（进游戏按 Insert 打开面板）")
                }))
            }

            "fg.toggleOptiscaler" => {
                let active = get_bool("active", true);
                let msg = fg_addons::set_optiscaler_active(&self.larp_root, active)?;
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": msg
                }))
            }

            "fg.launchLossless" => {
                let custom = self.cfg.lock().unwrap().lossless_exe_path.clone();
                let msg = fg_addons::launch_lossless_scaling(&self.larp_root, &custom)?;
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": msg
                }))
            }

            "fg.selectLosslessPath" => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("选择本机 LosslessScaling.exe")
                    .add_filter("可执行文件", &["exe"])
                    .pick_file()
                {
                    let p_str = path.to_string_lossy().to_string();
                    {
                        let mut cfg = self.cfg.lock().unwrap();
                        cfg.lossless_exe_path = p_str.clone();
                        save_unified(&self.larp_root, &cfg)?;
                    }
                    Ok(json!({
                        "ok": true,
                        "state": self.build_web_app_state(),
                        "msg": format!("已绑定小黄鸭路径：{p_str}")
                    }))
                } else {
                    Ok(json!({ "ok": false, "msg": "未更改小黄鸭路径" }))
                }
            }

            "dyn.save" => {
                let mut dyn_items: Vec<DynConfigItem> = Vec::new();
                if let Some(arr) = p.get("items").and_then(|v| v.as_array()) {
                    for it in arr {
                        dyn_items.push(DynConfigItem {
                            source_file: it.get("sourceFile").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            section: it.get("section").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            key: it.get("key").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            value: it.get("value").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            allowed: Vec::new(),
                            title: String::new(),
                            desc: String::new(),
                            env_hint: String::new(),
                            synced_with_opt: false,
                        });
                    }
                    let mut cfg = self.cfg.lock().unwrap();
                    save_dyn_items(&self.larp_root, &mut cfg, &dyn_items)?;
                    save_unified(&self.larp_root, &cfg)?;
                }
                Ok(json!({ "ok": true, "msg": "INI 与环境变量已保存" }))
            }

            "dyn.addEnv" => {
                let name = get_str("name", "").trim().to_uppercase();
                let val = get_str("value", "").trim().to_string();
                if !name.is_empty() {
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.extra_env.insert(
                        name,
                        if val.is_empty() { "1".to_string() } else { val },
                    );
                    save_unified(&self.larp_root, &cfg)?;
                }
                Ok(json!({ "ok": true }))
            }

            "dyn.translateMissing" => {
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                let mut pairs = Vec::new();
                for e in read_options_ini(&self.larp_root) {
                    pairs.push((e.key.clone(), e.description.clone()));
                }
                for e in read_settings_ini(&self.larp_root) {
                    pairs.push((e.key.clone(), e.description.clone()));
                }
                let done = {
                    let mut tr = self.translator.lock().unwrap();
                    tr.translate_missing_batch(&pairs, Some(&proxy))
                };
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": if done == 0 { "全部条目已有中文解释".to_string() } else { format!("新增翻译 {done} 项") }
                }))
            }

            "dyn.openIni" => {
                let sp = self.larp_root.join("data").join("7952987A").join("settings.ini");
                let target = if sp.exists() { sp } else { self.larp_root.join("options.ini") };
                if target.exists() {
                    let _ = Command::new("notepad.exe").arg(target).spawn();
                }
                Ok(json!({ "ok": true }))
            }

            "keys.save" => {
                let mut payload = self.controls.lock().unwrap().load();
                payload.profile = get_str("profile", "classic");
                payload.sensitivity = get_str("sensitivity", "1.0");
                payload.ads_sensitivity = get_str("adsSensitivity", "1.0");
                payload.walk_scale = get_str("walkScale", "0.4");
                payload.stick_drag_range = get_str("stickDragRange", "400");
                payload.keyboard_driving = get_bool("keyboardDriving", true);
                payload.vehicle_auto_center = get_bool("vehicleAutoCenter", true);
                payload.invert_y = get_bool("invertY", false);
                payload.wheel_invert = get_bool("wheelInvert", false);
                payload.lmb_melee = get_bool("lmbMelee", false);
                payload.flight_mouse = get_bool("flightMouse", false);
                if let Some(obj) = p.get("bindings").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        payload.bindings.insert(k.clone(), v.as_str().unwrap_or("none").to_string());
                    }
                }
                if let Some(s_obj) = p.get("sixm").and_then(|v| v.as_object()) {
                    payload.sixm = SixmHotkeys {
                        menu_key: s_obj.get("menuKey").and_then(|v| v.as_str()).unwrap_or("INSERT").to_string(),
                        console_key: s_obj.get("consoleKey").and_then(|v| v.as_str()).unwrap_or("HOME").to_string(),
                        ride_key: s_obj.get("rideKey").and_then(|v| v.as_str()).unwrap_or("K").to_string(),
                    };
                }
                self.controls.lock().unwrap().save(&payload)?;
                ControlsIniManager::save_sixm_hotkeys(&payload.sixm)?;
                Ok(json!({ "ok": true, "msg": "controls.ini 与 SixM 热键已写入" }))
            }

            "keys.applyPreset" => {
                let preset = get_str("preset", "classic");
                let applied = {
                    let mgr = self.controls.lock().unwrap();
                    let pl = mgr.apply_preset(&preset);
                    mgr.save(&pl)?;
                    pl
                };
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": format!("已重置为 {} 预设", if applied.profile == "modern" { "现代 FPS" } else { "经典 PC" })
                }))
            }

            "keys.openIni" => {
                let mgr = self.controls.lock().unwrap();
                if !mgr.exists_on_disk() {
                    let pl = mgr.load();
                    let _ = mgr.save(&pl);
                }
                let _ = Command::new("notepad.exe").arg(mgr.controls_ini_path()).spawn();
                Ok(json!({ "ok": true }))
            }

            "mp.refreshRooms" => {
                let (proxy, custom_list_url) = {
                    let c = self.cfg.lock().unwrap();
                    (c.update_proxy.clone(), c.custom_list_url.clone())
                };
                let cs = self.sixm_mgr.read_client_settings();
                let list_url = if !custom_list_url.trim().is_empty() {
                    custom_list_url
                } else {
                    cs.api_url
                };
                let refresh_res = self.sixm_bridge.refresh_remote_cache(&list_url, Some(&proxy));
                let rooms = self.sixm_bridge.list_rooms();
                let msg = match refresh_res {
                    Ok(remote_count) => {
                        format!("已刷新 {} 个房间（含公网 {} 台）", rooms.len(), remote_count)
                    }
                    Err(_) if rooms.is_empty() => {
                        "公网大厅直连超时（国内访问 vercel.app 需代理），请开启代理后刷新，或直接粘贴好友房号加入"
                            .to_string()
                    }
                    Err(_) => {
                        format!(
                            "公网大厅直连超时，当前显示 {} 个本地/收藏房间（开代理可刷新全球大厅）",
                            rooms.len()
                        )
                    }
                };
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": msg
                }))
            }

            "mp.join" => {
                let target = get_str("target", "");
                if crate::easytier::is_invite(&target) {
                    return self.execute_command("et.join", &json!({ "invite": target }));
                }
                let written = self.sixm_mgr.write_pending_join(&target)?;
                if let Some((addr, fp)) = parse_join_cmd_for_favorite(&written) {
                    self.sixm_bridge.save_favorite(SixmFavoriteServer {
                        name: format!("好友房间 ({addr})"),
                        addr,
                        fingerprint: fp,
                        story: false,
                        description: "直连自动收藏（免刷大厅一键重连）".to_string(),
                    });
                }
                let menu_key = self.sixm_mgr.read_client_settings().menu_key;
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": format!("已写入直连目标：{written}（已自动收藏，启动游戏后自动直连或按 {menu_key} 打开）")
                }))
            }

            "mp.startHost" => {
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                if !self.sixm_mgr.is_server_installed() {
                    return Ok(json!({
                        "ok": false,
                        "msg": "尚未安装 SixM 私服程序，请先到更新页同步或下载私服包"
                    }));
                }
                let name = get_str("name", "LarpCity SixM Private Server");
                let is_pub = get_bool("isPublic", false);
                let pwd = get_str("password", "")
                    .chars()
                    .filter(|c| *c != '\r' && *c != '\n')
                    .collect::<String>()
                    .trim()
                    .to_string();
                let use_playit = if p.get("usePlayit").is_some() {
                    get_bool("usePlayit", false)
                } else {
                    self.cfg.lock().unwrap().playit_auto_start
                };

                {
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.room_password = pwd.clone();
                    cfg.playit_auto_start = use_playit;
                    save_unified(&self.larp_root, &cfg)?;
                }

                let pwd_active = self.sixm_mgr.sync_room_password_resource(&pwd)?;
                self.sixm_mgr.sync_cn_server_resources()?;

                let mut playit_note = String::new();
                if use_playit && !self.sixm_tunnel.is_running() {
                    match self.start_playit_with_sync() {
                        Ok((_, _, st)) => playit_note = format!(" | {st}"),
                        Err(e) => playit_note = format!(" | 穿透启动提示：{e}"),
                    }
                }

                let mut srv_cfg = self.sixm_mgr.load_server_config();
                srv_cfg.list_name = name;
                srv_cfg.public_listing = is_pub;
                if let Some(port_val) = parse_port_from_rpc(p)? {
                    srv_cfg.bind = format!("0.0.0.0:{port_val}");
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.sixm_server_port = port_val;
                    save_unified(&self.larp_root, &cfg)?;
                } else {
                    let saved_port = self.cfg.lock().unwrap().sixm_server_port;
                    if saved_port >= 1024 && !self.sixm_mgr.server_toml().exists() {
                        srv_cfg.bind = format!("0.0.0.0:{saved_port}");
                    }
                }
                let typed_pub = get_str("publicAddr", "")
                    .trim_start_matches("join ")
                    .trim_start_matches("connect ")
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if p.get("publicAddr").is_some() {
                    *self.last_public_addr.lock().unwrap() = typed_pub.clone();
                    srv_cfg.public_addr = typed_pub;
                } else {
                    let pa = self.last_public_addr.lock().unwrap().clone();
                    if !pa.is_empty() {
                        srv_cfg.public_addr = pa;
                    }
                }
                self.sixm_mgr.save_server_config(&srv_cfg)?;

                let old = { self.server_handle.lock().unwrap().take() };
                let was_running = old.is_some();
                if let Some(old_handle) = old {
                    let _ = old_handle.stop();
                }
                crate::sixm::kill_orphan_sixm_servers();
                std::thread::sleep(std::time::Duration::from_millis(150));

                let handle = start_server_process(&self.larp_root, Some(&proxy), self.emit.clone())?;
                std::thread::sleep(std::time::Duration::from_millis(150));
                let running = handle.is_running();
                if !running {
                    let last_line = handle.recent_lines().last().cloned().unwrap_or_default();
                    return Err(if last_line.is_empty() {
                        "sixm-server.exe 启动后提前退出，请检查控制台日志或端口占用".to_string()
                    } else {
                        format!("sixm-server.exe 启动后提前退出：{last_line}")
                    });
                }
                let port = self.current_server_port(&srv_cfg);
                let join_code = if srv_cfg.public_addr.trim().is_empty() {
                    format!("{}:{port}", get_primary_lan_ipv4())
                } else {
                    srv_cfg.public_addr.clone()
                };
                self.sixm_bridge.update_local_server(running, &srv_cfg, &handle.fingerprint(), &get_primary_lan_ipv4());
                *self.server_handle.lock().unwrap() = Some(handle);
                let pwd_tag = if pwd_active { "（已开启密码保护）" } else { "" };
                let restart_word = if was_running { "重新" } else { "" };
                Ok(json!({
                    "ok": running,
                    "running": running,
                    "joinCode": join_code,
                    "state": self.build_web_app_state(),
                    "msg": format!("私服已{restart_word}启动{pwd_tag}{playit_note}")
                }))
            }

            "mp.stopHost" => {
                let old = { self.server_handle.lock().unwrap().take() };
                if let Some(h) = old {
                    let _ = h.stop();
                }
                crate::sixm::kill_orphan_sixm_servers();
                let srv_cfg = self.sixm_mgr.load_server_config();
                self.sixm_bridge.update_local_server(false, &srv_cfg, "", &get_primary_lan_ipv4());
                Ok(json!({
                    "ok": true,
                    "running": false,
                    "state": self.build_web_app_state(),
                    "msg": "房间已关闭"
                }))
            }

            "mp.copyJoinCode" => {
                let mut code = get_str("code", "").trim().to_string();
                let srv_cfg = self.sixm_mgr.load_server_config();
                if code.is_empty() {
                    let pa = self.last_public_addr.lock().unwrap().clone();
                    if !pa.is_empty() {
                        code = pa;
                    } else if !srv_cfg.public_addr.trim().is_empty() {
                        code = srv_cfg.public_addr.trim().to_string();
                    } else {
                        let port = self.current_server_port(&srv_cfg);
                        code = format!("{}:{port}", get_primary_lan_ipv4());
                    }
                }
                let lower = code.to_ascii_lowercase();
                let fp = self.current_server_fingerprint();
                let txt = if lower.starts_with("join ") || lower.starts_with("connect ") {
                    code
                } else if !fp.is_empty() {
                    format!("join {code} {fp}")
                } else {
                    format!("connect {code}")
                };
                set_clipboard_text(&txt)?;
                Ok(json!({ "ok": true, "cmd": txt, "msg": format!("已复制直连指令：{txt}") }))
            }

            "mp.setPublicAddr" => {
                let raw = get_str("addr", "").trim().to_string();
                let cleaned = raw
                    .trim_start_matches("join ")
                    .trim_start_matches("connect ")
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let restarted = self.apply_public_addr_and_sync(&cleaned, true)?;
                let msg = if cleaned.is_empty() {
                    "已清空公网地址（恢复仅局域网模式）".to_string()
                } else if restarted {
                    format!("已绑定公网地址 {cleaned} 并自动重启私服上报公网列表")
                } else {
                    format!("已绑定公网地址：{cleaned}（一键开房时将自动上报公网）")
                };
                Ok(json!({ "ok": true, "state": self.build_web_app_state(), "msg": msg }))
            }

            "mp.openPlayitWeb" => {
                let claim = self.last_claim_url.lock().unwrap().clone();
                let url = if !claim.trim().is_empty() {
                    claim
                } else {
                    "https://playit.gg/account/tunnels".to_string()
                };
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    let _ = Command::new("cmd.exe")
                        .args(["/C", "start", "", &url])
                        .creation_flags(0x0800_0000)
                        .spawn();
                }
                Ok(json!({ "ok": true, "url": url, "msg": format!("已在浏览器打开 {url}") }))
            }

            "mp.openChmlFrpWeb" => {
                let url = "https://panel.chmlfrp.net/user";
                open_url_in_browser(url);
                Ok(json!({ "ok": true, "url": url, "msg": "已在浏览器打开 ChmlFrp 控制台（创建 UDP 隧道填写本机对应端口）" }))
            }

            "mp.setServerPort" => {
                let port = parse_port_from_rpc(p)?
                    .ok_or_else(|| "请输入 1024~65535 之间的端口号".to_string())?;
                {
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.sixm_server_port = port;
                    save_unified(&self.larp_root, &cfg)?;
                }
                let mut srv_cfg = self.sixm_mgr.load_server_config();
                let new_bind = format!("0.0.0.0:{port}");
                let changed = srv_cfg.bind.trim() != new_bind;
                srv_cfg.bind = new_bind;
                self.sixm_mgr.save_server_config(&srv_cfg)?;

                let running_now = {
                    let mut g = self.server_handle.lock().unwrap();
                    g.as_mut().is_some_and(|h| h.is_running())
                };
                let mut restarted = false;
                if running_now && changed {
                    let old = { self.server_handle.lock().unwrap().take() };
                    if let Some(h) = old {
                        let _ = h.stop();
                    }
                    crate::sixm::kill_orphan_sixm_servers();
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                    let handle = start_server_process(&self.larp_root, Some(&proxy), self.emit.clone())?;
                    let fp = handle.fingerprint();
                    self.sixm_bridge.update_local_server(
                        handle.is_running(),
                        &srv_cfg,
                        &fp,
                        &get_primary_lan_ipv4(),
                    );
                    *self.server_handle.lock().unwrap() = Some(handle);
                    restarted = true;
                } else {
                    let fp = self.current_server_fingerprint();
                    self.sixm_bridge.update_local_server(
                        running_now,
                        &srv_cfg,
                        &fp,
                        &get_primary_lan_ipv4(),
                    );
                }

                let msg = if restarted {
                    format!("本地私服端口已改为 UDP {port} 并自动重启（内网穿透请同步映射到 127.0.0.1:{port}）")
                } else {
                    format!("本地私服端口已设为 UDP {port}（一键开房时生效，ChmlFrp/Playit 请指向 127.0.0.1:{port}）")
                };
                Ok(json!({
                    "ok": true,
                    "port": port,
                    "restarted": restarted,
                    "state": self.build_web_app_state(),
                    "msg": msg
                }))
            }

            "mp.copyInvite" => {
                let mode = get_str("mode", "guide");
                let mut addr = get_str("addr", "").trim().to_string();
                let srv_cfg = self.sixm_mgr.load_server_config();
                if addr.is_empty() {
                    let pa = self.last_public_addr.lock().unwrap().clone();
                    if !pa.is_empty() {
                        addr = pa;
                    } else if !srv_cfg.public_addr.trim().is_empty() {
                        addr = srv_cfg.public_addr.trim().to_string();
                    } else {
                        let port = self.current_server_port(&srv_cfg);
                        addr = format!("{}:{port}", get_primary_lan_ipv4());
                    }
                }
                let fp = self.current_server_fingerprint();
                let cmd_txt = if !fp.is_empty() {
                    format!("join {addr} {fp}")
                } else {
                    format!("connect {addr}")
                };
                let text = if mode == "cmd" {
                    cmd_txt.clone()
                } else {
                    let rname = if srv_cfg.list_name.trim().is_empty() {
                        "LarpCity GTA 6 好友联机房"
                    } else {
                        srv_cfg.list_name.trim()
                    };
                    let pwd = self.cfg.lock().unwrap().room_password.trim().to_string();
                    let pwd_line = if pwd.is_empty() {
                        String::new()
                    } else {
                        format!("\n房间密码：{pwd}")
                    };
                    let pwd_step = if pwd.is_empty() {
                        String::new()
                    } else {
                        format!("\n3. 进房后按 T 或 HOME 输入密码解锁：/pass {pwd}")
                    };
                    format!(
                        "【LarpCity GTA6 联机邀请】\n房间名称：{rname}\n联机地址：{addr}{pwd_line}\n直连指令：\n{cmd_txt}\n\n加入方法：\n1. 打开 LarpCity 启动器 →「联机」→ 顶部输入框点「粘贴」→「进入房间」（无需梯子直连）；\n2. 或进游戏后按 HOME 打开控制台，Ctrl+V 粘贴上方指令回车即可。{pwd_step}"
                    )
                };
                set_clipboard_text(&text)?;
                Ok(json!({
                    "ok": true,
                    "cmd": cmd_txt,
                    "msg": if mode == "cmd" {
                        format!("已复制直连指令：{cmd_txt}")
                    } else {
                        format!("已复制好友联机邀请（地址：{addr}），直接微信/QQ 发给朋友即可")
                    }
                }))
            }

            "mp.diagnoseNet" => {
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                let mut srv_cfg = self.sixm_mgr.load_server_config();
                let port = self.current_server_port(&srv_cfg);
                let mut detail = self.sixm_tunnel.diagnose_network_detail(port, &srv_cfg, Some(&proxy));
                if detail.can_use_upnp_direct {
                    if let Ok(um) = crate::tunnel::try_map_upnp_udp_port(
                        &detail.upnp_control_url,
                        &detail.upnp_service_type,
                        &detail.lan_ipv4,
                        port,
                    ) {
                        detail.upnp_mapped = true;
                        detail.upnp_message = um;
                        if !detail.real_public_ipv4.is_empty() {
                            srv_cfg.public_addr = format!("{}:{port}", detail.real_public_ipv4);
                            srv_cfg.public_listing = true;
                            let _ = self.sixm_mgr.save_server_config(&srv_cfg);
                        }
                    }
                }
                let running = self
                    .server_handle
                    .lock()
                    .unwrap()
                    .as_mut()
                    .map(|h| h.is_running())
                    .unwrap_or(false);
                let report = detail.build_chinese_report(port, &srv_cfg, running);
                let summary = detail.summary();
                Ok(json!({ "ok": true, "report": report, "summary": summary }))
            }

            "mp.setPlayitSwitch" => {
                let enabled = get_bool("enabled", false);
                {
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.playit_auto_start = enabled;
                    save_unified(&self.larp_root, &cfg)?;
                }
                if !enabled {
                    self.sixm_tunnel.stop_playit();
                    return Ok(json!({
                        "ok": true,
                        "playitRunning": false,
                        "state": self.build_web_app_state(),
                        "msg": "已关闭 Playit 公网穿透"
                    }));
                }
                if self.sixm_tunnel.is_running() {
                    let addr = self.sixm_tunnel.last_tunnel_address();
                    let msg = if addr.is_empty() {
                        "Playit 穿透已处于开启状态".to_string()
                    } else {
                        format!("Playit 穿透在线：{addr}")
                    };
                    return Ok(json!({
                        "ok": true,
                        "playitRunning": true,
                        "publicAddr": addr,
                        "state": self.build_web_app_state(),
                        "msg": msg
                    }));
                }
                let (claim, addr, status) = self.start_playit_with_sync()?;
                Ok(json!({
                    "ok": self.sixm_tunnel.is_running(),
                    "playitRunning": self.sixm_tunnel.is_running(),
                    "publicAddr": addr.unwrap_or_default(),
                    "claimUrl": claim.unwrap_or_default(),
                    "state": self.build_web_app_state(),
                    "msg": status
                }))
            }

            "mp.startPlayit" => {
                if self.sixm_tunnel.is_running() {
                    self.sixm_tunnel.stop_playit();
                    return Ok(json!({
                        "ok": true,
                        "playitRunning": false,
                        "state": self.build_web_app_state(),
                        "msg": "已停止 Playit 穿透隧道"
                    }));
                }
                let (claim, addr, status) = self.start_playit_with_sync()?;
                Ok(json!({
                    "ok": self.sixm_tunnel.is_running(),
                    "playitRunning": self.sixm_tunnel.is_running(),
                    "publicAddr": addr.unwrap_or_default(),
                    "claimUrl": claim.unwrap_or_default(),
                    "state": self.build_web_app_state(),
                    "msg": status
                }))
            }

            "mp.openFirewall" => {
                let srv_cfg = self.sixm_mgr.load_server_config();
                let port = self.current_server_port(&srv_cfg);
                let msg = SixMPublicTunnel::open_firewall_rules(port)?;
                Ok(json!({ "ok": true, "msg": msg }))
            }

            "mp.savePlayerName" => {
                let mut name = get_str("name", "Player").trim().to_string();
                if name.is_empty() {
                    name = "Player".to_string();
                }
                let mut cs = self.sixm_mgr.read_client_settings();
                cs.player_name = name.clone();
                let bridge_url = if cs.use_local_bridge {
                    Some(self.sixm_bridge.base_url())
                } else {
                    None
                };
                self.sixm_mgr.save_client_settings(&cs, bridge_url.as_deref())?;
                Ok(json!({ "ok": true, "playerName": name, "msg": format!("已保存联机昵称：{name}") }))
            }

            "mp.copyIpv6Join" => {
                let srv_cfg = self.sixm_mgr.load_server_config();
                let port = self.current_server_port(&srv_cfg);
                let v6 = get_public_ipv6_address();
                let endpoint = if let Some(ref addr) = v6 {
                    format!("[{addr}]:{port}")
                } else {
                    format!("{}:{port}", get_primary_lan_ipv4())
                };
                let fp = self
                    .server_handle
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|h| h.fingerprint())
                    .unwrap_or_default();
                let cmd_txt = if fp.is_empty() {
                    format!("connect {endpoint}")
                } else {
                    format!("join {endpoint} {fp}")
                };
                set_clipboard_text(&cmd_txt)?;
                let kind = if v6.is_some() {
                    "公网 IPv6 免VPN直连指令"
                } else {
                    "局域网 IPv4 直连指令"
                };
                Ok(json!({ "ok": true, "cmd": cmd_txt, "msg": format!("已复制{kind}：{cmd_txt}") }))
            }

            "mp.sendCmd" => {
                let cmd_txt = get_str("cmd", "").trim().to_string();
                if cmd_txt.is_empty() {
                    return Ok(json!({ "ok": false, "msg": "指令不能为空" }));
                }
                let mut g = self.server_handle.lock().unwrap();
                let Some(h) = g.as_mut() else {
                    return Ok(json!({ "ok": false, "msg": "请先启动私服再发送指令" }));
                };
                if !h.is_running() {
                    return Ok(json!({ "ok": false, "msg": "私服未在运行" }));
                }
                h.send_cmd(&cmd_txt)?;
                (self.emit)("serverConsole", json!(format!("> {cmd_txt}")));
                Ok(json!({ "ok": true }))
            }

            "et.status" => Ok(json!({
                "ok": true,
                "status": self.easytier.status(),
                "lastJoinInvite": self.easytier.last_join_invite()
            })),

            "et.host" => {
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                let regenerate = get_bool("regenerate", false);
                let srv_cfg = self.sixm_mgr.load_server_config();
                let fallback_port = self.cfg.lock().unwrap().sixm_server_port.max(1024);
                let port = crate::sixm::parse_port_from_bind(&srv_cfg.bind, fallback_port);
                let st = self.easytier.start_host(Some(&proxy), Some(&self.emit), regenerate, port)?;
                let srv_running = self
                    .server_handle
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|h| h.is_running());
                let _ = set_clipboard_text(&build_et_invite_text(&st.invite));
                crate::logger::log_info("EasyTier host network started");
                Ok(json!({
                    "ok": true,
                    "status": st,
                    "msg": if srv_running {
                        "低延迟组网已开启，邀请码已复制，发给好友粘贴即可加入".to_string()
                    } else {
                        "低延迟组网已开启，邀请码已复制；别忘了点「一键开房」启动私服".to_string()
                    }
                }))
            }

            "et.join" => {
                let invite = get_str("invite", "");
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                let st = self.easytier.start_join(&invite, Some(&proxy), Some(&self.emit))?;
                let target = format!("connect {}", st.join_addr);
                let written = self.sixm_mgr.write_pending_join(&target)?;
                crate::logger::log_info(&format!("EasyTier joined network, pending join={written}"));
                Ok(json!({
                    "ok": true,
                    "status": st,
                    "joinAddr": st.join_addr,
                    "state": self.build_web_app_state(),
                    "msg": format!("已加入低延迟组网，启动游戏后自动连接房主（{}）", st.join_addr)
                }))
            }

            "et.stop" => {
                self.easytier.stop();
                Ok(json!({ "ok": true, "status": self.easytier.status(), "msg": "已关闭低延迟组网" }))
            }

            "et.copyInvite" => {
                let invite = self.easytier.status().invite;
                if invite.is_empty() {
                    return Ok(json!({ "ok": false, "msg": "请先点「开启组网」生成邀请码" }));
                }
                set_clipboard_text(&build_et_invite_text(&invite))?;
                Ok(json!({ "ok": true, "invite": invite, "msg": "邀请码已复制，发给好友即可" }))
            }

            "mp.getHostPlayers" => {
                let running = self
                    .server_handle
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|h| h.is_running());
                let players = if running {
                    self.sixm_mgr.read_online_players_snapshot()
                } else {
                    Vec::new()
                };
                Ok(json!({
                    "ok": true,
                    "running": running,
                    "players": players
                }))
            }

            "saves.backup" => {
                let bk = backup_saves_snapshot(&self.larp_root, "manual")?;
                crate::logger::log_info(&format!("manual save backup created: {bk}"));
                Ok(json!({ "ok": true, "state": self.build_web_app_state(), "msg": format!("已备份至 {bk}") }))
            }

            "saves.installBuiltin" => {
                install_builtin_save(&self.larp_root)?;
                let saves = list_saves(&self.larp_root);
                Ok(json!({
                    "ok": true,
                    "saves": saves,
                    "state": self.build_web_app_state(),
                    "msg": "已应用内置全通关男性存档（原存档已自动备份至 save-backups）"
                }))
            }

            "saves.restore" => {
                let name = get_str("name", "");
                restore_save_snapshot(&self.larp_root, &name)?;
                Ok(json!({ "ok": true, "state": self.build_web_app_state(), "msg": format!("已安全回档至 {name}") }))
            }

            "saves.exportZip" => {
                let default_name = format!("larp-saves-{}.zip", chrono::Local::now().format("%Y%m%d"));
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("导出 GTA 6 存档压缩包")
                    .set_file_name(&default_name)
                    .add_filter("ZIP 压缩包", &["zip"])
                    .save_file()
                {
                    export_saves_zip(&self.larp_root, &path)?;
                    Ok(json!({ "ok": true, "msg": format!("存档已导出到 {}", path.display()) }))
                } else {
                    Ok(json!({ "ok": false, "msg": "已取消导出" }))
                }
            }

            "saves.importZip" => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("选择要导入的存档 ZIP 压缩包")
                    .add_filter("ZIP 压缩包", &["zip"])
                    .pick_file()
                {
                    import_saves_zip(&self.larp_root, &path)?;
                    Ok(json!({ "ok": true, "state": self.build_web_app_state(), "msg": "存档已导入并安全生效" }))
                } else {
                    Ok(json!({ "ok": false, "msg": "已取消导入" }))
                }
            }

            "saves.openDir" => {
                let dir = self.larp_root.join("data").join("7952987A");
                let target = if dir.exists() { dir } else { self.larp_root.clone() };
                let _ = Command::new("explorer.exe").arg(target).spawn();
                Ok(json!({ "ok": true }))
            }

            "updates.checkAll" => {
                let (inc_pre, proxy, cur_tag) = {
                    let cfg = self.cfg.lock().unwrap();
                    let cur = read_current_build_info(&self.larp_root).version_tag;
                    (cfg.include_prerelease, cfg.update_proxy.clone(), cur)
                };
                let rels = {
                    let vm = self.version_mgr.lock().unwrap();
                    vm.fetch_releases(inc_pre, &proxy)?
                };
                let rel_count = rels.len();
                let mut detail_opt = None;
                let mut has_new = false;
                if let Some(first) = rels.first() {
                    let first_tag = first.tag.clone();
                    has_new = compare_version_tags(&first_tag, &cur_tag).is_gt();
                    detail_opt = self.version_mgr.lock().unwrap().fetch_release_detail(&first_tag, &proxy).ok();
                }
                *self.releases.lock().unwrap() = rels;
                *self.selected_detail.lock().unwrap() = detail_opt;
                let lu = self_update::check_launcher_update(&proxy);
                let launcher_new = lu.has_update;
                *self.launcher_update.lock().unwrap() = Some(lu);
                self.has_remote_update.store(has_new || launcher_new, Ordering::Relaxed);
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": if launcher_new {
                        format!("检测到 {rel_count} 个可选版本，且发现新版启动器可用")
                    } else if rel_count > 0 {
                        format!("检测到 {rel_count} 个可选版本")
                    } else {
                        "未获取到远程列表".to_string()
                    }
                }))
            }

            "updates.getDetail" => {
                let tag = get_str("tag", "");
                if tag.trim().is_empty() {
                    return Ok(json!({ "ok": false, "error": "缺少版本号" }));
                }
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                let d = self.version_mgr.lock().unwrap().fetch_release_detail(&tag, &proxy)?;
                *self.selected_detail.lock().unwrap() = Some(d.clone());
                Ok(json!({
                    "ok": true,
                    "detail": {
                        "tag": d.tag,
                        "preferredAsset": d.preferred_asset,
                        "cacheImpact": d.cache_impact,
                        "isCacheNone": d.is_cache_none,
                        "expectedSha": d.expected_sha,
                        "notesSummary": d.notes_summary,
                        "notesFull": d.notes_full
                    }
                }))
            }

            "updates.installLarp" => {
                if is_larp_running() {
                    return Ok(json!({ "ok": false, "msg": "请先停止运行中的 larp.exe 再升级" }));
                }
                let mut tag = get_str("tag", "");
                if tag.trim().is_empty() {
                    if let Some(first) = self.releases.lock().unwrap().first() {
                        tag = first.tag.clone();
                    }
                }
                if tag.trim().is_empty() {
                    return Ok(json!({ "ok": false, "msg": "请先检查更新获取可用版本" }));
                }
                let cancel = Arc::new(AtomicBool::new(false));
                {
                    let mut g = self.update_cancel.lock().unwrap();
                    g.store(true, Ordering::Relaxed);
                    *g = cancel.clone();
                }
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                let res = self.version_mgr.lock().unwrap().install_release(
                    &tag,
                    &proxy,
                    &cancel,
                    Some(&self.emit),
                );
                match res {
                    Ok(installed) => {
                        self.has_remote_update.store(false, Ordering::Relaxed);
                        Ok(json!({ "ok": true, "state": self.build_web_app_state(), "msg": format!("成功升级到 {installed}！") }))
                    }
                    Err(e) => {
                        (self.emit)("updateProgress", json!({ "percent": 0.0, "label": format!("更新失败：{e}") }));
                        Ok(json!({ "ok": false, "msg": format!("更新失败：{e}") }))
                    }
                }
            }

            "updates.cancelUpdate" => {
                self.update_cancel.lock().unwrap().store(true, Ordering::Relaxed);
                Ok(json!({ "ok": true }))
            }

            "updates.installLauncher" => {
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                let force = get_bool("force", false);
                let mut info_opt = self.launcher_update.lock().unwrap().clone();
                if info_opt.as_ref().is_none_or(|i| i.download_url.is_empty()) {
                    let fresh = self_update::check_launcher_update(&proxy);
                    *self.launcher_update.lock().unwrap() = Some(fresh.clone());
                    info_opt = Some(fresh);
                }
                let Some(info) = info_opt else {
                    return Ok(json!({ "ok": false, "msg": "无法获取启动器更新信息" }));
                };
                if let Some(ref err) = info.error
                    && info.download_url.is_empty()
                {
                    return Ok(json!({ "ok": false, "msg": format!("检查启动器版本失败：{err}") }));
                }
                if !info.has_update && !force {
                    return Ok(json!({
                        "ok": true,
                        "upToDate": true,
                        "msg": format!("当前启动器 {} 已是最新版本", info.current_version)
                    }));
                }
                let cancel = Arc::new(AtomicBool::new(false));
                {
                    let mut g = self.update_cancel.lock().unwrap();
                    g.store(true, Ordering::Relaxed);
                    *g = cancel.clone();
                }
                match self_update::download_and_apply_launcher_update(
                    &info,
                    &proxy,
                    &cancel,
                    Some(&self.emit),
                ) {
                    Ok(_) => {
                        (self.emit)("toast", json!("启动器已升级，正在自动重启..."));
                        let sender = self.host_sender.clone();
                        thread::spawn(move || {
                            thread::sleep(std::time::Duration::from_millis(450));
                            sender(HostAction::CloseWindow);
                        });
                        Ok(json!({
                            "ok": true,
                            "restarting": true,
                            "msg": "启动器升级完成，正在重启..."
                        }))
                    }
                    Err(e) => {
                        (self.emit)(
                            "updateProgress",
                            json!({ "percent": 0.0, "label": format!("启动器更新失败：{e}") }),
                        );
                        Ok(json!({ "ok": false, "msg": format!("启动器更新失败：{e}") }))
                    }
                }
            }

            "updates.installSixmClient" => {
                let proxy = self.cfg.lock().unwrap().update_proxy.clone();
                let tag = self.sixm_mgr.install_or_update_client(Some(&proxy), &self.emit)?;
                let msg = if self.sixm_mgr.is_cn_edition_installed() {
                    format!("SixM 客户端已更新至 {tag}（自动汉化版 + 联机插件已同步汉化）")
                } else {
                    format!("SixM 客户端已更新至 {tag}（已自动汉化聊天/玩家列表与刷车菜单插件）")
                };
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": msg
                }))
            }

            "updates.saveSnapshot" => {
                let tag = read_current_build_info(&self.larp_root).version_tag;
                let info = self.version_mgr.lock().unwrap().create_local_snapshot(&tag)?;
                Ok(json!({ "ok": true, "state": self.build_web_app_state(), "msg": format!("快照已保存：{}", info.folder) }))
            }

            "updates.rollbackSnapshot" => {
                let folder = get_str("folder", "");
                let info = self.version_mgr.lock().unwrap().rollback_snapshot(&folder)?;
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": format!("已无损回滚至 {}", info.version)
                }))
            }

            "updates.importLocalZip" => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("选择本地 LarpCity 官方 ZIP 更新包")
                    .add_filter("ZIP 压缩包", &["zip"])
                    .pick_file()
                {
                    let ver = self.version_mgr.lock().unwrap().import_local_zip(&path, None, Some(&self.emit))?;
                    Ok(json!({
                        "ok": true,
                        "state": self.build_web_app_state(),
                        "msg": format!("已从本地包更新至 {ver}")
                    }))
                } else {
                    Ok(json!({ "ok": false, "msg": "已取消本地导入" }))
                }
            }

            "logs.pack" => {
                let out = pack_logs_zip(&self.larp_root)?;
                Ok(json!({ "ok": true, "msg": format!("日志已打包至 {out}") }))
            }

            "sys.openVirtualMemory" => {
                Command::new("SystemPropertiesPerformance.exe")
                    .spawn()
                    .map_err(|e| format!("无法打开系统性能设置: {e}"))?;
                Ok(json!({ "ok": true, "msg": "已打开系统性能选项（高级 → 虚拟内存 → 更改）" }))
            }

            "sys.diagnose" => {
                let diag = self.build_sys_diag_report();
                Ok(json!({
                    "ok": true,
                    "diag": diag,
                    "state": self.build_web_app_state(),
                }))
            }

            "sys.autoOptimize" => {
                let exe_dir = crate::logger::resolve_exe_dir();
                let mut actions: Vec<String> = Vec::new();

                if resolve_game_exe(&self.larp_root).is_none()
                    && let Some(found) = ensure_game_dir_auto_detected(&self.larp_root, &exe_dir, true)
                {
                    actions.push(format!("已自动绑定游戏目录：{}", found.display()));
                }

                let mut cfg = self.cfg.lock().unwrap().clone();
                if let Some(best) =
                    auto_bind_previous_pipeline_cache_if_cold(&self.larp_root, &exe_dir, &mut cfg, true)
                {
                    let eff = PathBuf::from(&best.cache_dir);
                    let candidates =
                        detect_previous_pipeline_caches(&self.larp_root, &exe_dir, &eff, true);
                    *self.pipeline_candidates.lock().unwrap() = candidates;
                    self.blob_scan
                        .trigger_async_scan_dir(eff, true, Some(self.emit.clone()));
                    actions.push(format!("已零拷贝复用旧版管线缓存：{}", best.source_version));
                }

                {
                    let ctrl = self.controls.lock().unwrap();
                    if !ctrl.exists_on_disk() {
                        let pl = ctrl.load();
                        if ctrl.save(&pl).is_ok() {
                            actions.push("已生成默认 Xbox 键鼠映射 controls.ini".to_string());
                        }
                    }
                }

                let (_, gpu, vram_mb) = probe_static_hardware_info();
                let tier_info = detect_gpu_tier(&gpu, vram_mb);
                {
                    let mut vm = self.version_mgr.lock().unwrap();
                    vm.set_channel(tier_info.channel);
                }
                apply_universal_auto_preset(&mut cfg, &gpu, vram_mb, "cool_60");
                cfg.fg_launcher_override = false;
                cfg.no_tearing = false;
                cfg.keep_drawn_pipelines = false;
                cfg.keep_world_load = false;
                cfg.opt_copy_batch = false;
                cfg.d3d12_dred = false;
                save_unified(&self.larp_root, &cfg)?;
                *self.cfg.lock().unwrap() = cfg.clone();

                let settings_ini = self.larp_root.join("data").join("7952987A").join("settings.ini");
                let changed = sync_cfg_to_settings_ini(&settings_ini, &cfg, true, None, true);
                actions.push(format!(
                    "已按「{}」写入画质稳帧方案至 settings.ini（{} / {} / {} + {} 帧生成 / 纹理 {}，变更 {} 项）",
                    tier_info.tier_label,
                    cfg.resolution,
                    cfg.upscaler.to_ascii_uppercase(),
                    cfg.upscaler_scale,
                    cfg.frame_generation,
                    cfg.texture_detail,
                    changed
                ));

                if tier_info.vendor == "NVIDIA" {
                    let nv = check_nv_profile(&self.larp_root);
                    if nv.has_nvidia_driver && !nv.ok {
                        if apply_nv_profile_1024(&self.larp_root).is_ok() {
                            actions.push("已提权将 NVIDIA 着色器堆设至 1024 MiB".to_string());
                        } else {
                            actions.push("NVIDIA 着色器堆 < 1024 MiB（管理员提权未完成，启动游戏时将再次提示）".to_string());
                        }
                    }
                }

                let diag = self.build_sys_diag_report();
                let msg = if diag.needs_full_package {
                    format!("已完成画质与稳帧优化（健康分 {}）· 检测到缺少完整运行库，请在更新页一键补齐 FULL 包", diag.score)
                } else if diag.needs_elevated_fix {
                    format!("已完成画质与稳帧优化（健康分 {}）· 建议点「修复虚拟内存/防掉驱动」进一步防崩", diag.score)
                } else {
                    format!("一键系统优化完成（系统健康分 {}/100）", diag.score)
                };

                Ok(json!({
                    "ok": true,
                    "actions": actions,
                    "diag": diag,
                    "state": self.build_web_app_state(),
                    "msg": msg
                }))
            }

            "sys.fixStability" => {
                let commit = get_system_commit_info();
                let tdr = read_tdr_delay_seconds();
                let fix_pf = get_bool("fixPagefile", commit.is_low_page_file);
                let fix_tdr = get_bool("fixTdr", tdr.is_none_or(|v| v < 15));
                let msg = apply_system_stability_fix(fix_pf, fix_tdr)?;
                let diag = self.build_sys_diag_report();
                Ok(json!({
                    "ok": true,
                    "diag": diag,
                    "state": self.build_web_app_state(),
                    "msg": msg
                }))
            }

            "cache.autoDetect" => {
                let exe_dir = crate::logger::resolve_exe_dir();
                let mut cfg_snap = self.cfg.lock().unwrap().clone();
                let cur_eff = resolve_effective_cache_dir(&self.larp_root, &cfg_snap.custom_cache_dir);
                let cur_warm = inspect_cache_dir(&cur_eff).is_warm;
                let candidates =
                    detect_previous_pipeline_caches(&self.larp_root, &exe_dir, &cur_eff, true);
                *self.pipeline_candidates.lock().unwrap() = candidates.clone();

                let msg = if !cur_warm {
                    if let Some(best) = candidates.iter().find(|c| c.is_warm) {
                        cfg_snap.custom_cache_dir = best.cache_dir.clone();
                        save_unified(&self.larp_root, &cfg_snap)?;
                        *self.cfg.lock().unwrap() = cfg_snap;
                        let new_eff = PathBuf::from(&best.cache_dir);
                        let updated_candidates = detect_previous_pipeline_caches(
                            &self.larp_root,
                            &exe_dir,
                            &new_eff,
                            true,
                        );
                        *self.pipeline_candidates.lock().unwrap() = updated_candidates;
                        self.blob_scan
                            .trigger_async_scan_dir(new_eff, true, Some(self.emit.clone()));
                        format!(
                            "已自动检测并复用旧版管线缓存：{}（{} 条渲染管线 · 无需复制）",
                            best.source_version, best.drawn_pipelines
                        )
                    } else {
                        "未搜索到其他已预热的旧版管线缓存，可点「选择目录」手动指定旧版 Larp 文件夹"
                            .to_string()
                    }
                } else if !candidates.is_empty() {
                    format!(
                        "当前管线缓存已就绪，另检测到 {} 个历史版本缓存可在下方切换",
                        candidates.len()
                    )
                } else {
                    self.blob_scan
                        .trigger_async_scan_dir(cur_eff, true, Some(self.emit.clone()));
                    "当前本地管线缓存已处于已预热状态".to_string()
                };

                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": msg
                }))
            }

            "cache.useDir" => {
                let raw = get_str("path", "");
                let picked = PathBuf::from(raw.trim());
                let resolved = normalize_cache_dir_selection(&picked).ok_or_else(|| {
                    "所选目录未包含有效的 pipelines / shaders 管线缓存（请选择旧版 Larp 文件夹或 cache 目录）"
                        .to_string()
                })?;
                let resolved_str = resolved.to_string_lossy().to_string();
                {
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.custom_cache_dir = resolved_str.clone();
                    save_unified(&self.larp_root, &cfg)?;
                }
                let exe_dir = crate::logger::resolve_exe_dir();
                let candidates =
                    detect_previous_pipeline_caches(&self.larp_root, &exe_dir, &resolved, true);
                *self.pipeline_candidates.lock().unwrap() = candidates;
                self.blob_scan
                    .trigger_async_scan_dir(resolved.clone(), true, Some(self.emit.clone()));
                let info = inspect_cache_dir(&resolved);
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": format!(
                        "已切换复用管线缓存：{}（{} 条记录 · {:.1} MB）",
                        info.source_version, info.drawn_pipelines, info.pipelines_bin_mb
                    )
                }))
            }

            "cache.selectDir" => {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title("选择旧版 Larp 文件夹或 cache 缓存目录")
                    .set_directory(&self.larp_root)
                    .pick_folder()
                {
                    let resolved = normalize_cache_dir_selection(&dir).ok_or_else(|| {
                        format!(
                            "目录未包含有效的 pipelines / shaders 缓存：{}",
                            dir.display()
                        )
                    })?;
                    let resolved_str = resolved.to_string_lossy().to_string();
                    {
                        let mut cfg = self.cfg.lock().unwrap();
                        cfg.custom_cache_dir = resolved_str.clone();
                        save_unified(&self.larp_root, &cfg)?;
                    }
                    let exe_dir = crate::logger::resolve_exe_dir();
                    let candidates =
                        detect_previous_pipeline_caches(&self.larp_root, &exe_dir, &resolved, true);
                    *self.pipeline_candidates.lock().unwrap() = candidates;
                    self.blob_scan
                        .trigger_async_scan_dir(resolved.clone(), true, Some(self.emit.clone()));
                    let info = inspect_cache_dir(&resolved);
                    Ok(json!({
                        "ok": true,
                        "state": self.build_web_app_state(),
                        "msg": format!(
                            "已绑定管线缓存：{}（{} 条记录）",
                            info.source_version, info.drawn_pipelines
                        )
                    }))
                } else {
                    Ok(json!({ "ok": false, "msg": "已取消选择缓存目录" }))
                }
            }

            "cache.resetDefault" => {
                let default_cache = self.larp_root.join("cache");
                {
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.custom_cache_dir.clear();
                    save_unified(&self.larp_root, &cfg)?;
                }
                let exe_dir = crate::logger::resolve_exe_dir();
                let candidates =
                    detect_previous_pipeline_caches(&self.larp_root, &exe_dir, &default_cache, true);
                *self.pipeline_candidates.lock().unwrap() = candidates;
                self.blob_scan
                    .trigger_async_scan_dir(default_cache, true, Some(self.emit.clone()));
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": "已恢复使用当前安装目录默认 cache 文件夹"
                }))
            }

            "net.saveSettings" => {
                let raw_proxy = get_str("updateProxy", "auto").trim().to_string();
                let proxy = if raw_proxy.is_empty() {
                    "auto".to_string()
                } else {
                    raw_proxy
                };
                let raw_list_url = get_str("customListUrl", "").trim().trim_end_matches('/').to_string();
                if !raw_list_url.is_empty()
                    && !raw_list_url.starts_with("http://")
                    && !raw_list_url.starts_with("https://")
                {
                    return Err("自定义公网大厅中转地址必须以 http:// 或 https:// 开头，或留空使用官方源".to_string());
                }
                {
                    let mut cfg = self.cfg.lock().unwrap();
                    cfg.update_proxy = proxy.clone();
                    cfg.custom_list_url = raw_list_url.clone();
                    save_unified(&self.larp_root, &cfg)?;
                }
                Ok(json!({
                    "ok": true,
                    "state": self.build_web_app_state(),
                    "msg": if raw_list_url.is_empty() {
                        format!("网络配置已保存（代理：{proxy} · 公网大厅：官方默认）")
                    } else {
                        format!("网络配置已保存（代理：{proxy} · 自定义大厅：{raw_list_url}）")
                    }
                }))
            }

            _ => Err(format!("Unknown command: {cmd}")),
        }
    }

    pub fn run_self_test(&self) -> String {
        let cfg = load_unified(&self.larp_root);
        let version_label = read_larp_version_label(&self.larp_root);
        let blobs = self.sync_blob_count.load(Ordering::Relaxed).max(self.blob_scan.disk_blob_count());
        let known_total = cfg.last_known_total_pipelines.max(1000);
        let pct = compute_prewarm_pct(blobs, known_total, self.prewarm_complete.load(Ordering::Relaxed));

        let dyn_opt = read_options_ini(&self.larp_root);
        let dyn_set = read_settings_ini(&self.larp_root);
        let mut secs: Vec<String> = Vec::new();
        for item in &dyn_set {
            if !item.section.is_empty() && !secs.iter().any(|s| s.eq_ignore_ascii_case(&item.section)) {
                secs.push(item.section.clone());
            }
        }
        let discovered_envs = discover_env_vars(&self.larp_root, &cfg);
        let tr = self.translator.lock().unwrap();
        let full_dyn = build_full_dyn_items(&self.larp_root, &cfg, &tr);
        let translated_settings_count = full_dyn
            .iter()
            .filter(|d| d.source_file == "settings.ini" && !d.title.trim().is_empty())
            .count();
        let overridden_settings_count = full_dyn
            .iter()
            .filter(|d| d.source_file == "settings.ini" && !d.env_hint.trim().is_empty())
            .count();

        let ctrl_exists = self.controls.lock().unwrap().exists_on_disk();
        let saves = list_saves(&self.larp_root);
        let save_snaps = saves.iter().filter(|s| s.is_snapshot).count();
        let snaps = self.version_mgr.lock().unwrap().list_local_snapshots();
        let chan_name = self.version_mgr.lock().unwrap().channel_name().to_string();
        let commit = get_system_commit_info();

        let _ = (ControlsPayload::default(), ReleaseSummary::default());

        let mut out = String::new();
        let effective_cache_dir = resolve_effective_cache_dir(&self.larp_root, &cfg.custom_cache_dir);
        let cache_info = inspect_cache_dir(&effective_cache_dir);
        let candidates = self.pipeline_candidates.lock().unwrap().clone();
        let diag = self.build_sys_diag_report();

        out.push_str("UI_LOAD_OK\n");
        out.push_str(&format!("LarpRoot={}\n", self.larp_root.display()));
        out.push_str(&format!("EffectiveCacheDir={}\n", effective_cache_dir.display()));
        out.push_str(&format!("PipelineCacheWarm={}\n", fmt_bool(cache_info.is_warm)));
        out.push_str(&format!("PipelineCandidates={}\n", candidates.len()));
        out.push_str(&format!("RuntimeLibsNeedsFull={}\n", fmt_bool(diag.needs_full_package)));
        out.push_str(&format!("SysDiagScore={}\n", diag.score));
        out.push_str(&format!("HardwareProfile={}\n", cfg.hardware_profile));
        out.push_str(&format!("LarpVersion={version_label}\n"));
        out.push_str(&format!("ActivePreset={}\n", cfg.active_preset));
        out.push_str(&format!("DisplayMode={}\n", cfg.display_mode));
        out.push_str(&format!("Resolution={}\n", cfg.resolution));
        out.push_str(&format!("Console={}\n", cfg.console));
        out.push_str(&format!("FrameRate={}\n", cfg.frame_rate));
        out.push_str(&format!("Upscaler={}\n", cfg.upscaler));
        out.push_str(&format!("FrameGeneration={}\n", cfg.frame_generation));
        out.push_str(&format!("StreamBudget={}\n", cfg.stream_budget));
        out.push_str(&format!("KeptMipsMb={}\n", cfg.kept_mips_mb));
        out.push_str(&format!("PreloadThreads={}\n", cfg.preload_threads));
        out.push_str(&format!("AmdNoLiveQuads={}\n", cfg.amd_no_live_quads));
        out.push_str(&format!("FsrVersion={}\n", cfg.fsr_version));
        out.push_str(&format!("D3d12Dred={}\n", fmt_bool(cfg.d3d12_dred)));
        out.push_str(&format!("EvenPacing={}\n", fmt_bool(cfg.even_pacing)));
        out.push_str(&format!("NoTearing={}\n", fmt_bool(cfg.no_tearing)));
        out.push_str(&format!("OptCopyBatch={}\n", fmt_bool(cfg.opt_copy_batch)));
        out.push_str(&format!("PipelineBlobsMemoryMb={}\n", cfg.pipeline_blobs_memory_mb));
        out.push_str(&format!("MultiplayerEnabled={}\n", fmt_bool(cfg.multiplayer_enabled)));
        out.push_str("MultiplayerTabReady=True\n");
        out.push_str(&format!("SixmClientStatus={}\n", self.sixm_mgr.read_installed_client_tag()));
        out.push_str(&format!("SixmServerStatus={}\n", self.sixm_mgr.read_installed_server_tag()));
        out.push_str(&format!("SixmCnDllReady={}\n", fmt_bool(self.sixm_mgr.is_cn_edition_installed())));
        out.push_str(&format!("SixmBridgeSelfCheckOk={}\n", fmt_bool(run_bridge_self_check())));
        out.push_str(&format!("SixmTunnelSelfCheckOk={}\n", fmt_bool(run_tunnel_self_check())));
        out.push_str(&format!("SaveListCount={}\n", saves.len()));
        out.push_str(&format!("SaveSnapshotCount={save_snaps}\n"));
        out.push_str(&format!("DiskBlobCount={blobs}\n"));
        out.push_str(&format!("KnownTotalPipelines={known_total}\n"));
        out.push_str(&format!("PrewarmComplete={}\n", fmt_bool(self.prewarm_complete.load(Ordering::Relaxed))));
        out.push_str(&format!("PrewarmPercent={pct:.1}%\n"));
        out.push_str(&format!("UpdateChannel={chan_name}\n"));
        out.push_str(&format!("AutoCheckUpdate={}\n", fmt_bool(cfg.auto_check_update)));
        out.push_str(&format!("UpdateProxy={}\n", cfg.update_proxy));
        out.push_str("UpdateTabReady=True\n");
        out.push_str("DynamicTabReady=True\n");
        out.push_str(&format!("DynamicOptionsIniCount={}\n", dyn_opt.len()));
        out.push_str(&format!("DynamicSettingsIniCount={}\n", dyn_set.len()));
        out.push_str(&format!("DynamicSections={}\n", secs.join(",")));
        out.push_str(&format!("DiscoveredEnvCount={}\n", discovered_envs.len()));
        out.push_str(&format!("ExtraEnvCount={}\n", cfg.extra_env.len()));
        out.push_str(&format!("HeroSlidesCount={}\n", self.hero_slide_count));
        out.push_str(&format!("TranslatedSettingsCount={translated_settings_count}\n"));
        out.push_str(&format!("TranslatorCacheCount={}\n", tr.cached_count()));
        out.push_str(&format!("ManagedOptimizeCount={}\n", full_dyn.iter().filter(|d| d.synced_with_opt).count()));
        out.push_str(&format!("OverriddenSettingsCount={overridden_settings_count}\n"));
        out.push_str(&format!("AdaptiveRoundtripOk={}\n", fmt_bool(run_adaptive_roundtrip_self_test())));
        out.push_str(&format!("SyncSelfCheckOk={}\n", fmt_bool(run_sync_self_check())));
        out.push_str(&format!("SixmSelfCheckOk={}\n", fmt_bool(run_sixm_self_check())));
        out.push_str(&format!("VersionShaSelfCheckOk={}\n", fmt_bool(VersionManager::run_sha_self_check())));
        out.push_str(&format!("LaunchMatrixOk={}\n", fmt_bool(run_launch_matrix_self_test(&self.larp_root))));
        out.push_str(&format!("OsdEnabled={}\n", fmt_bool(cfg.osd_enabled)));
        out.push_str(&format!("OsdStyle={}\n", cfg.osd_style));
        out.push_str(&format!("OsdCorner={}\n", cfg.osd_corner));
        out.push_str("KeymapTabReady=True\n");
        out.push_str(&format!("ControlsIniExists={}\n", fmt_bool(ctrl_exists)));
        out.push_str(&format!("ControlsRoundtripOk={}\n", fmt_bool(run_controls_roundtrip_self_test())));
        out.push_str(&format!("ControlsXboxKeyCount={}\n", KEY_DEFS.len()));
        out.push_str(&format!("WebUiEmbeddedOk={}\n", fmt_bool(EMBEDDED_HTML.len() > 1000)));
        out.push_str(&format!("WebUiEmbeddedBytes={}\n", EMBEDDED_HTML.len()));
        out.push_str(&format!("CrashDiagSelfCheckOk={}\n", fmt_bool(run_crash_diag_self_check())));
        out.push_str(&format!("CommitInfoOk={}\n", fmt_bool(commit.ram_total_gb > 0.0)));
        out.push_str(&format!("LocalSnapshotCount={}\n", snaps.len()));
        out.push_str(&format!("LauncherVersion={}\n", self_update::LAUNCHER_VERSION));
        out.push_str(&format!("LauncherRepo={}\n", self_update::LAUNCHER_REPO));
        out
    }

    pub fn run_update_check_self_test(&self) -> String {
        let cfg = self.cfg.lock().unwrap().clone();
        let cur = read_current_build_info(&self.larp_root);
        let vm = self.version_mgr.lock().unwrap();
        let proxy_desc = VersionManager::resolve_proxy_description(&cfg.update_proxy);
        let rels = vm.fetch_releases(cfg.include_prerelease, &cfg.update_proxy);
        let mut out = String::new();
        match rels {
            Ok(list) if !list.is_empty() => {
                let first = &list[0];
                let detail = vm.fetch_release_detail(&first.tag, &cfg.update_proxy);
                out.push_str("UPDATE_CHECK_OK=True\n");
                out.push_str(&format!("HardwareProfile={}\n", cfg.hardware_profile));
                out.push_str(&format!("Channel={}\n", vm.channel_name()));
                out.push_str(&format!("CurrentVersion={}\n", cur.version_tag));
                out.push_str(&format!("ProxyResolved={proxy_desc}\n"));
                out.push_str(&format!("ReleaseCount={}\n", list.len()));
                out.push_str(&format!("LatestTag={}\n", first.tag));
                if let Ok(d) = detail {
                    out.push_str(&format!("PreferredAsset={}\n", d.preferred_asset));
                    out.push_str(&format!("PreferredAssetUrl={}\n", d.preferred_url));
                    out.push_str(&format!("CacheImpact={}\n", d.cache_impact));
                    out.push_str(&format!("ExpectedSha256={}\n", d.expected_sha));
                }
            }
            Ok(_) => {
                out.push_str("UPDATE_CHECK_OK=False\nError=Empty release list\n");
            }
            Err(e) => {
                out.push_str(&format!("UPDATE_CHECK_OK=False\nError={e}\n"));
            }
        }
        if let Ok((sixm_tag, cli_url, srv_url)) = crate::sixm::check_remote_latest(Some(&cfg.update_proxy)) {
            out.push_str(&format!("SixmClientInstalled={}\n", self.sixm_mgr.read_installed_client_tag()));
            out.push_str(&format!("SixmServerInstalled={}\n", self.sixm_mgr.read_installed_server_tag()));
            out.push_str(&format!("SixmLatestTag={sixm_tag}\n"));
            out.push_str(&format!("SixmClientAsset={cli_url}\n"));
            out.push_str(&format!("SixmServerAsset={srv_url}\n"));
        }
        let lu = self_update::check_launcher_update(&cfg.update_proxy);
        out.push_str(&format!("LauncherCurrentVersion={}\n", lu.current_version));
        out.push_str(&format!("LauncherLatestTag={}\n", lu.latest_version));
        out.push_str(&format!("LauncherHasUpdate={}\n", fmt_bool(lu.has_update)));
        out.push_str(&format!("LauncherExpectedSha256={}\n", lu.expected_sha256));
        out.push_str(&format!("LauncherDownloadUrl={}\n", lu.download_url));
        if let Some(err) = lu.error {
            out.push_str(&format!("LauncherCheckError={err}\n"));
        }
        out
    }

    pub fn run_osd_self_test_report(&self) -> String {
        let mut mon = HardwareMonitor::new();
        let mut snap = mon.collect_once();
        let lm = parse_play_log_metrics(&self.larp_root.join("logs").join("play.log"));
        snap.fps = lm.fps;
        snap.larp_vram_mb = lm.larp_vram_mb;
        let osd = self.ensure_osd();
        let ok = osd.run_osd_self_test(&snap);

        let mut out = String::new();
        out.push_str(&format!("OSD_MONITOR_OK={}\n", fmt_bool(ok)));
        out.push_str(&format!("CpuName={}\n", snap.cpu_name));
        out.push_str(&format!("GpuName={}\n", snap.gpu_name));
        out.push_str(&format!("CpuUtilPct={:.0}\n", snap.cpu_util_pct));
        out.push_str(&format!(
            "CpuTempC={}\n",
            snap.cpu_temp_c.map(|v| format!("{v:.0}")).unwrap_or_else(|| "NA".into())
        ));
        out.push_str(&format!("CpuTempSource={}\n", snap.cpu_temp_source));
        out.push_str(&format!(
            "CpuPowerW={}\n",
            snap.cpu_power_w.map(|v| format!("{v:.0}")).unwrap_or_else(|| "NA".into())
        ));
        out.push_str(&format!(
            "GpuUtilPct={}\n",
            snap.gpu_util_pct.map(|v| format!("{v:.0}")).unwrap_or_else(|| "NA".into())
        ));
        out.push_str(&format!(
            "GpuTempC={}\n",
            snap.gpu_temp_c.map(|v| format!("{v:.0}")).unwrap_or_else(|| "NA".into())
        ));
        out.push_str(&format!(
            "GpuHotspotC={}\n",
            snap.gpu_hotspot_c.map(|v| format!("{v:.0}")).unwrap_or_else(|| "NA".into())
        ));
        out.push_str(&format!(
            "GpuPowerW={}\n",
            snap.gpu_power_w.map(|v| format!("{v:.0}")).unwrap_or_else(|| "NA".into())
        ));
        out.push_str(&format!("GpuSource={}\n", snap.gpu_source));
        out.push_str(&format!(
            "VramUsedMb={}\n",
            snap.vram_used_mb.map(|v| format!("{v:.0}")).unwrap_or_else(|| "NA".into())
        ));
        out.push_str(&format!(
            "VramTotalMb={}\n",
            snap.vram_total_mb.map(|v| format!("{v:.0}")).unwrap_or_else(|| "NA".into())
        ));
        out.push_str(&format!("RamUsedGb={:.1}\n", snap.ram_used_gb));
        out.push_str(&format!("RamTotalGb={:.1}\n", snap.ram_total_gb));
        out.push_str(&format!("RamUtilPct={:.0}\n", snap.ram_util_pct));
        out
    }

    pub fn run_translate_self_test_report(&self) -> String {
        let mut tr = self.translator.lock().unwrap();
        let cfg = self.cfg.lock().unwrap();
        let entries = read_settings_ini(&self.larp_root);
        let pairs: Vec<(String, String)> = entries
            .iter()
            .take(5)
            .map(|e| (e.key.clone(), e.description.clone()))
            .collect();
        let n = tr.translate_missing_batch(&pairs, Some(&cfg.update_proxy));
        format!(
            "TRANSLATE_OK=True\nChecked={}\nTranslated={n}\nCacheCount={}\n",
            entries.len(),
            tr.cached_count()
        )
    }

    pub fn build_sys_diag_report(&self) -> SysDiagReport {
        let cfg = self.cfg.lock().unwrap().clone();
        let (_, gpu, vram_mb) = probe_static_hardware_info();
        let tier_info = detect_gpu_tier(&gpu, vram_mb);
        let rt_libs = check_runtime_libs_status(&self.larp_root, tier_info.channel);
        let commit = get_system_commit_info();
        let tdr = read_tdr_delay_seconds();
        let game_ok = resolve_game_exe(&self.larp_root).is_some();
        let eff_cache = resolve_effective_cache_dir(&self.larp_root, &cfg.custom_cache_dir);
        let cache_info = inspect_cache_dir(&eff_cache);
        let candidates = self.pipeline_candidates.lock().unwrap().clone();
        let settings_ini = self.larp_root.join("data").join("7952987A").join("settings.ini");
        let s_entries = read_settings_ini(&self.larp_root);
        let ctrl_exists = self.controls.lock().unwrap().exists_on_disk();

        let mut checks = Vec::new();
        checks.push(SysCheckItem {
            id: "gpu_preset".into(),
            title: "硬件与画质档位匹配".into(),
            status: "ok".into(),
            detail: format!(
                "{} · 建议超分 {} / 纹理 {} / 目标帧率 {} FPS",
                tier_info.tier_label,
                cfg.upscaler.to_ascii_uppercase(),
                cfg.texture_detail,
                cfg.frame_rate
            ),
            fixable: false,
        });

        checks.push(SysCheckItem {
            id: "runtime_libs".into(),
            title: "LarpCity FULL 运行库（DLSS / FSR / D3D12）".into(),
            status: if rt_libs.needs_full_package { "error" } else { "ok" }.into(),
            detail: if rt_libs.needs_full_package {
                format!(
                    "缺少：{}（缺少完整运行库会回退原生硬扛且易掉帧，请点「补齐 FULL 运行库」自动下载补全）",
                    rt_libs.missing_items.join("、")
                )
            } else {
                format!(
                    "完整运行库已就绪（D3D12={} · DLSS={} · FSR={}）",
                    rt_libs.has_d3d12, rt_libs.has_dlss, rt_libs.has_fsr
                )
            },
            fixable: rt_libs.needs_full_package,
        });

        checks.push(SysCheckItem {
            id: "page_file".into(),
            title: "系统虚拟内存与提交上限".into(),
            status: if commit.is_low_page_file { "error" } else { "ok" }.into(),
            detail: if commit.is_low_page_file {
                format!(
                    "物理 {:.1} GB + 虚拟内存 {:.1} GB = 提交上限 {:.1} GB（已用 {:.1} GB，接近上限易直接闪退，建议开启系统自动管理分页文件）",
                    commit.ram_total_gb, commit.page_file_total_gb, commit.commit_limit_gb, commit.commit_used_gb
                )
            } else {
                format!(
                    "提交上限充裕：{:.1} GB（物理 {:.1} GB + 虚拟内存 {:.1} GB）",
                    commit.commit_limit_gb, commit.ram_total_gb, commit.page_file_total_gb
                )
            },
            fixable: commit.is_low_page_file,
        });

        let tdr_low = tdr.is_none_or(|v| v < 15);
        checks.push(SysCheckItem {
            id: "tdr_delay".into(),
            title: "显卡驱动超时防掉驱动 (TdrDelay)".into(),
            status: if tdr_low { "warn" } else { "ok" }.into(),
            detail: match tdr {
                Some(sec) if sec >= 15 => format!("已设置为 {sec} 秒（抗高压防 Device Lost）"),
                Some(sec) => format!("当前仅 {sec} 秒，建议提至 15 秒防止复杂光影加载误判超时"),
                None => "使用系统默认 2 秒超时，建议提至 15 秒防止长时间游玩掉驱动".into(),
            },
            fixable: tdr_low,
        });

        if tier_info.vendor == "NVIDIA" {
            let nv = check_nv_profile(&self.larp_root);
            let nv_bad = nv.has_nvidia_driver && !nv.ok;
            checks.push(SysCheckItem {
                id: "nv_profile".into(),
                title: "NVIDIA 着色器堆 (nv-profile)".into(),
                status: if nv_bad { "error" } else { "ok" }.into(),
                detail: if nv_bad {
                    format!(
                        "当前 {} MiB（低于 1024 MiB，极易触发 0x887A0005 闪退，一键优化可自动修复）",
                        nv.heap_mb
                    )
                } else {
                    format!("已设为 {} MiB（≥ 1024 MiB 安全值）", nv.heap_mb.max(1024))
                },
                fixable: nv_bad,
            });
        }

        checks.push(SysCheckItem {
            id: "game_dir".into(),
            title: "GTA VI 游戏主程序定位".into(),
            status: if game_ok { "ok" } else { "error" }.into(),
            detail: if game_ok {
                format!("已绑定：{}", read_game_dir(&self.larp_root).unwrap_or_default())
            } else {
                "尚未绑定 game_scarlett_master.exe，点击一键优化可自动全盘识别".into()
            },
            fixable: !game_ok,
        });

        checks.push(SysCheckItem {
            id: "pipeline_cache".into(),
            title: "管线与着色器预热缓存".into(),
            status: if cache_info.is_warm { "ok" } else { "warn" }.into(),
            detail: if cache_info.is_warm {
                format!(
                    "已预热（{} · {} 条管线 · {:.1} MB）",
                    cache_info.source_version, cache_info.drawn_pipelines, cache_info.pipelines_bin_mb
                )
            } else if !candidates.is_empty() {
                format!(
                    "当前目录尚未预热，但扫描到 {} 个旧版缓存，一键优化可零拷贝直接复用",
                    candidates.len()
                )
            } else {
                "冷启动状态（首次进游戏建议先跑完主页⚡预编译以消除后期卡顿）".into()
            },
            fixable: !cache_info.is_warm && !candidates.is_empty(),
        });

        let upscaler_val = s_entries
            .iter()
            .find(|e| e.section.eq_ignore_ascii_case("picture") && e.key.eq_ignore_ascii_case("upscaler"))
            .map(|e| e.value.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let settings_optimized = settings_ini.is_file()
            && !matches!(upscaler_val.as_str(), "" | "default" | "off")
            && ctrl_exists;
        checks.push(SysCheckItem {
            id: "settings_opt".into(),
            title: "画质配置与键鼠映射 (settings.ini / controls.ini)".into(),
            status: if settings_optimized { "ok" } else { "warn" }.into(),
            detail: if settings_optimized {
                format!("已同步稳帧方案（upscaler={}）且 controls.ini 就绪", upscaler_val)
            } else {
                "当前使用原版默认设置或缺少 controls.ini，点击一键优化将自动写入黄金稳帧参数".into()
            },
            fixable: !settings_optimized,
        });

        let errors = checks.iter().filter(|c| c.status == "error").count() as u32;
        let warns = checks.iter().filter(|c| c.status == "warn").count() as u32;
        let score = 100u32.saturating_sub(errors * 18 + warns * 8).max(15);
        let can_auto_fix_count = checks
            .iter()
            .filter(|c| c.fixable && c.id != "runtime_libs" && c.id != "page_file" && c.id != "tdr_delay")
            .count();
        let needs_elevated_fix = commit.is_low_page_file || tdr_low;
        let summary = if errors == 0 && warns == 0 {
            "全部关键指标最佳：画质、帧率与长玩稳定性已调校到位".to_string()
        } else if rt_libs.needs_full_package {
            "检测到缺少完整运行库（DLSS/FSR/D3D12），建议先补齐 FULL 包再配合一键优化".to_string()
        } else {
            format!("发现 {errors} 项关键隐患 · {warns} 项可优化项，支持下方一键修复")
        };

        SysDiagReport {
            score,
            summary,
            gpu_tier: tier_info.tier_label,
            checks,
            can_auto_fix_count,
            needs_full_package: rt_libs.needs_full_package,
            needs_elevated_fix,
        }
    }
}

fn sync_cfg_to_settings_ini(
    settings_ini_path: &Path,
    cfg: &LauncherConfig,
    include_fg: bool,
    weather_fix: Option<bool>,
    include_golden_picture: bool,
) -> usize {
    let mut updates = BTreeMap::new();
    updates.insert("language".to_string(), cfg.language.clone());
    updates.insert("resolution".to_string(), cfg.resolution.clone());
    updates.insert("frame_rate".to_string(), cfg.frame_rate.clone());
    updates.insert("upscaler".to_string(), cfg.upscaler.clone());
    if !matches!(cfg.upscaler_scale.as_str(), "" | "f10") {
        updates.insert("upscaler_mode".to_string(), cfg.upscaler_scale.clone());
    }
    if !cfg.sharpening.trim().is_empty() {
        updates.insert("upscaler_sharpening".to_string(), cfg.sharpening.clone());
    }
    if !cfg.texture_detail.trim().is_empty() && !cfg.texture_detail.eq_ignore_ascii_case("f10") {
        updates.insert("texture_detail".to_string(), cfg.texture_detail.clone());
    }
    if include_fg && !cfg.frame_generation.eq_ignore_ascii_case("f10") {
        updates.insert("frame_generation".to_string(), cfg.frame_generation.clone());
        if !cfg.frame_generation.eq_ignore_ascii_case("off")
            && !matches!(cfg.frame_generator.as_str(), "" | "f10" | "default")
        {
            updates.insert("frame_generator".to_string(), cfg.frame_generator.clone());
        }
    }
    if include_golden_picture {
        updates.insert("motion_blur".to_string(), "off".to_string());
    }
    if let Some(w) = weather_fix {
        updates.insert(
            "weather_fix".to_string(),
            if w { "on" } else { "off" }.to_string(),
        );
    }
    ensure_settings_ini_with_updates(settings_ini_path, &updates).unwrap_or(0)
}

pub fn handle_custom_protocol_request(larp_root: &Path, uri_str: &str) -> (u16, &'static str, &'static str, Vec<u8>) {
    let path_part = uri_str
        .split_once("://")
        .map(|(_, rest)| rest.split_once('/').map(|(_, p)| p).unwrap_or(""))
        .unwrap_or("");
    let clean_rel = path_part.split('?').next().unwrap_or("").trim_start_matches('/');
    if clean_rel.is_empty() || clean_rel.eq_ignore_ascii_case("app.html") {
        return (200, "text/html; charset=utf-8", "no-store", EMBEDDED_HTML.to_vec());
    }

    let decoded = percent_decode_str(clean_rel).decode_utf8_lossy().replace('/', "\\");
    if let (Ok(root_canon), Ok(cand_canon)) = (
        fs::canonicalize(larp_root),
        fs::canonicalize(larp_root.join(&decoded)),
    ) {
        if cand_canon.starts_with(&root_canon) && cand_canon.is_file() {
            if let Ok(bytes) = fs::read(&cand_canon) {
                let mime = match cand_canon.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
                    "png" => "image/png",
                    "jpg" | "jpeg" => "image/jpeg",
                    "webp" => "image/webp",
                    "svg" => "image/svg+xml",
                    "css" => "text/css; charset=utf-8",
                    "js" => "application/javascript; charset=utf-8",
                    _ => "application/octet-stream",
                };
                return (200, mime, "max-age=3600", bytes);
            }
        }
    }
    if let Some((mime, bytes)) = embedded_asset_fallback(clean_rel) {
        return (200, mime, "max-age=86400", bytes.to_vec());
    }
    (404, "text/plain; charset=utf-8", "no-store", b"Not Found".to_vec())
}

fn embedded_asset_fallback(clean_rel: &str) -> Option<(&'static str, &'static [u8])> {
    let norm = clean_rel.replace('\\', "/").to_ascii_lowercase();
    match norm.as_str() {
        "assets/slides/01-gta6-keyart.png" | "assets/slides/01-gta6-keyart.jpg" => {
            Some(("image/jpeg", EMBEDDED_SLIDE_01))
        }
        "assets/slides/02-vice-city-sunset.jpg" => Some(("image/jpeg", EMBEDDED_SLIDE_02)),
        "assets/slides/03-vice-city-aerial.jpg" => Some(("image/jpeg", EMBEDDED_SLIDE_03)),
        "assets/slides/04-leonida-keys-highway.jpg" => Some(("image/jpeg", EMBEDDED_SLIDE_04)),
        _ => None,
    }
}

fn count_hero_slides(larp_root: &Path) -> usize {
    let dir = larp_root.join("assets").join("slides");
    if let Ok(entries) = fs::read_dir(dir) {
        let c = entries
            .filter_map(|e| e.ok())
            .filter(|e| {
                matches!(
                    e.path().extension().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
                    Some("png" | "jpg" | "jpeg" | "webp")
                )
            })
            .count();
        if c >= 4 {
            return c;
        }
    }
    4
}

fn fmt_bool(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

fn parse_port_from_rpc(p: &Value) -> Result<Option<u16>, String> {
    let Some(raw_val) = p.get("port") else {
        return Ok(None);
    };
    let parsed: u64 = if let Some(n) = raw_val.as_u64() {
        n
    } else if let Some(s) = raw_val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        trimmed
            .parse::<u64>()
            .map_err(|_| "端口号格式无效，请填写 1024~65535 的整数".to_string())?
    } else {
        return Err("端口号格式无效，请填写 1024~65535 的整数".to_string());
    };
    validate_custom_port(parsed).map(Some)
}

fn validate_custom_port(raw: u64) -> Result<u16, String> {
    if !(1024..=65535).contains(&raw) {
        return Err("自定义端口范围需在 1024 ~ 65535 之间（避免系统保留端口）".to_string());
    }
    let port = raw as u16;
    if matches!(port, 11610 | 11611 | 15899 | 30121 | 30125 | 30129..=30135) {
        return Err(format!(
            "端口 {port} 为启动器内置桥接/组网保留端口，请换用其他端口（如 30120、25565、40120）"
        ));
    }
    Ok(port)
}

fn open_url_in_browser(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("cmd.exe")
            .args(["/C", "start", "", url])
            .creation_flags(0x0800_0000)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = url;
    }
}

fn build_et_invite_text(invite: &str) -> String {
    format!(
        "【LarpCity 低延迟联机邀请】\r\n邀请码：{invite}\r\n用法：打开 LarpCity 启动器 → 联机 → 把邀请码粘贴到顶部输入框 → 点「进入房间」，再启动游戏即可自动连接（免费 P2P 直连，无需管理员权限）。"
    )
}

pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * 2;
    unsafe {
        if OpenClipboard(Some(HWND::default())).is_err() {
            return Err("无法打开系统剪贴板".into());
        }
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len).map_err(|e| format!("GlobalAlloc failed: {e}"))?;
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = CloseClipboard();
            return Err("GlobalLock failed".into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
        const CF_UNICODETEXT: u32 = 13;
        if SetClipboardData(CF_UNICODETEXT, Some(windows::Win32::Foundation::HANDLE(hmem.0))).is_err() {
            let _ = CloseClipboard();
            let _ = GlobalFree(Some(HGLOBAL(hmem.0)));
            return Err("SetClipboardData failed".into());
        }
        let _ = CloseClipboard();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    #[test]
    fn mp_stop_host_does_not_deadlock() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_root = std::env::temp_dir().join(format!("larp_rpc_stop_test_{nonce}"));
        fs::create_dir_all(&tmp_root).unwrap();

        let noop: HostActionSender = Arc::new(|_| {});
        let core = AppCore::new(tmp_root.clone(), true, noop);

        let (tx, rx) = mpsc::channel();
        let core_worker = Arc::clone(&core);
        thread::spawn(move || {
            let res = core_worker.execute_command("mp.stopHost", &json!({}));
            let _ = tx.send(res);
        });

        let res = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("mp.stopHost deadlocked or timed out");
        let val = res.expect("mp.stopHost returned Err");
        assert_eq!(val.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(val.get("running").and_then(|v| v.as_bool()), Some(false));

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn embedded_hero_slides_fallback_when_disk_assets_missing() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_root = std::env::temp_dir().join(format!("larp_slides_fallback_{nonce}"));
        fs::create_dir_all(&tmp_root).unwrap();

        let uris = [
            "https://larpcity.localhost/assets/slides/01-gta6-keyart.png",
            "https://larpcity.localhost/assets/slides/02-vice-city-sunset.jpg",
            "https://larpcity.localhost/assets/slides/03-vice-city-aerial.jpg",
            "https://larpcity.localhost/assets/slides/04-leonida-keys-highway.jpg",
        ];
        for uri in uris {
            let (status, mime, _, bytes) = handle_custom_protocol_request(&tmp_root, uri);
            assert_eq!(status, 200, "unexpected status for {uri}");
            assert_eq!(mime, "image/jpeg", "unexpected mime for {uri}");
            assert!(bytes.len() > 10_000, "slide payload too small for {uri}");
            assert!(
                bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
                "missing JPEG header for {uri}"
            );
        }

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn run_self_test_and_sys_diag_do_not_deadlock() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_root = std::env::temp_dir().join(format!("larp_rpc_diag_test_{nonce}"));
        fs::create_dir_all(&tmp_root).unwrap();

        let noop: HostActionSender = Arc::new(|_| {});
        let core = AppCore::new(tmp_root.clone(), true, noop);

        let (tx, rx) = mpsc::channel();
        let core_worker = Arc::clone(&core);
        thread::spawn(move || {
            let report = core_worker.run_self_test();
            let diag = core_worker.execute_command("sys.diagnose", &json!({}));
            let _ = tx.send((report, diag));
        });

        let (report, diag_res) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("run_self_test or sys.diagnose deadlocked");
        assert!(report.contains("UI_LOAD_OK"));
        assert!(report.contains("SysDiagScore="));
        let val = diag_res.expect("sys.diagnose returned Err");
        assert_eq!(val.get("ok").and_then(|v| v.as_bool()), Some(true));

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn mp_set_server_port_persists_bind_and_rejects_reserved() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_root = std::env::temp_dir().join(format!("larp_rpc_port_test_{nonce}"));
        fs::create_dir_all(&tmp_root).unwrap();

        let noop: HostActionSender = Arc::new(|_| {});
        let core = AppCore::new(tmp_root.clone(), true, noop);

        let ok_res = core
            .execute_command("mp.setServerPort", &json!({ "port": 25565 }))
            .expect("valid custom port should succeed");
        assert_eq!(ok_res.get("port").and_then(|v| v.as_u64()), Some(25565));
        assert_eq!(core.sixm_mgr.load_server_config().bind, "0.0.0.0:25565");
        assert_eq!(core.cfg.lock().unwrap().sixm_server_port, 25565);

        assert!(core.execute_command("mp.setServerPort", &json!({ "port": 80 })).is_err());
        assert!(core.execute_command("mp.setServerPort", &json!({ "port": 30129 })).is_err());

        let _ = fs::remove_dir_all(&tmp_root);
    }
}
