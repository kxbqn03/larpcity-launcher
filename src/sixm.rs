use crate::types::{EventCallback, SixmClientSettings, SixmServerConfig};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use walkdir::WalkDir;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::PCWSTR;
use zip::ZipArchive;

pub const SIXM_RELEASES_URL: &str = "https://github.com/traidy2222/sixm/releases";
pub const LAUNCHER_SIXM_CN_REPO: &str = "kxbqn03/larpcity-launcher";
pub const DEFAULT_LIST_SITE: &str = "https://sixm-servers.vercel.app";
const GITHUB_MIRRORS: &[&str] = &["https://ghfast.top/", "https://gh-proxy.com/"];
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CONSOLE_RING_CAPACITY: usize = 250;

const CN_CHAT_RESOURCE_TOML: &str = include_str!("../resources/sixm-cn/chat/resource.toml");
const CN_CHAT_SERVER_LUAU: &str = include_str!("../resources/sixm-cn/chat/server.luau");
const CN_CHAT_CLIENT_LUAU: &str = include_str!("../resources/sixm-cn/chat/client.luau");

const PLAYERLIST_RESOURCE_TOML: &str =
    include_str!("../resources/sixm-cn/playerlist/resource.toml");
const PLAYERLIST_SERVER_LUAU: &str = include_str!("../resources/sixm-cn/playerlist/server.luau");
const PLAYERLIST_CLIENT_LUAU: &str = include_str!("../resources/sixm-cn/playerlist/client.luau");

#[derive(Debug, Clone, Default)]
pub struct SixmReleaseInfo {
    pub tag: String,
    pub client_asset_name: String,
    pub client_asset_url: String,
    pub client_is_cn_build: bool,
    pub server_asset_name: String,
    pub server_asset_url: String,
    pub notes_summary: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OnlinePlayerInfo {
    pub id: u32,
    pub name: String,
    #[serde(default)]
    pub zone: u32,
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    #[serde(default)]
    pub z: Option<f64>,
    #[serde(default)]
    pub ping: Option<u32>,
    #[serde(default)]
    pub jitter: Option<u32>,
    #[serde(default)]
    pub loss: Option<u32>,
}

fn tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)p(\d+)(?:\.(\d+))?").expect("valid tag regex"))
}

fn ansi_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\x1B\[[0-9;?]*[A-Za-z]").expect("valid ansi regex"))
}

fn fingerprint_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:sha256|fingerprint)\s*[:=]\s*([0-9a-f]{64})")
            .expect("valid fingerprint regex")
    })
}

fn release_tag_href_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"/traidy2222/sixm/releases/tag/([^"'<>\s]+)"#).expect("valid release tag regex")
    })
}

fn p_tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^p\d+").expect("valid p_tag regex"))
}

fn standalone_zip_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^sixm-standalone-p\d+\.zip$").expect("valid standalone zip regex")
    })
}

fn mod_zip_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^sixm-mod-p\d+\.zip$").expect("valid mod zip regex"))
}

fn server_zip_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^sixm-server-p\d+\.zip$").expect("valid server zip regex"))
}

/// Manages SixM client/server installation, configs, remote releases, and server runtime.
#[derive(Debug, Clone)]
pub struct SixMManager {
    larp_root: PathBuf,
    mods_dir: PathBuf,
    server_dir: PathBuf,
    tmp_dir: PathBuf,
}

impl SixMManager {
    pub fn new(larp_root: &Path) -> Self {
        let root = larp_root.to_path_buf();
        Self {
            mods_dir: root.join("mods"),
            server_dir: root.join("sixm-server"),
            tmp_dir: root.join("_update_tmp").join("sixm"),
            larp_root: root,
        }
    }

    pub fn larp_root(&self) -> &Path {
        &self.larp_root
    }

    pub fn mods_dir(&self) -> &Path {
        &self.mods_dir
    }

    pub fn server_dir(&self) -> &Path {
        &self.server_dir
    }

    pub fn sixm_host_dll(&self) -> PathBuf {
        self.mods_dir.join("sixm_host.dll")
    }

    pub fn sixm_core_dll(&self) -> PathBuf {
        self.mods_dir.join("sixm").join("sixm.dll")
    }

    pub fn sixm_freemode_dll(&self) -> PathBuf {
        self.mods_dir.join("sixm").join("larp_freemode.dll")
    }

    pub fn client_version_file(&self) -> PathBuf {
        self.mods_dir.join("sixm-version.txt")
    }

    pub fn server_exe(&self) -> PathBuf {
        self.server_dir.join("sixm-server.exe")
    }

    pub fn server_toml(&self) -> PathBuf {
        self.server_dir.join("server.toml")
    }

    pub fn server_version_file(&self) -> PathBuf {
        self.server_dir.join("sixm-version.txt")
    }

    pub fn mods_data_root() -> PathBuf {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(|p| PathBuf::from(p).join("AppData").join("Local"))
            })
            .unwrap_or_else(std::env::temp_dir);
        local_app_data.join("larp").join("mods-data")
    }

    pub fn sixm_data_dir() -> PathBuf {
        Self::mods_data_root().join("sixm")
    }

    pub fn freemode_data_dir() -> PathBuf {
        Self::mods_data_root().join("larp_freemode")
    }

    pub fn is_client_installed(&self) -> bool {
        self.find_installed_client_dlls().is_some()
    }

    /// Locates `(sixm_host.dll, sixm.dll)` across both flat (`p11.117+`) and legacy nested layouts
    /// in `mods\` and `bin\mods\`.
    pub fn find_installed_client_dlls(&self) -> Option<(PathBuf, PathBuf)> {
        let bin_mods = self.larp_root.join("bin").join("mods");
        let candidates = [
            (self.mods_dir.join("sixm_host.dll"), self.mods_dir.join("sixm.dll")),
            (
                self.mods_dir.join("sixm_host.dll"),
                self.mods_dir.join("sixm").join("sixm.dll"),
            ),
            (bin_mods.join("sixm_host.dll"), bin_mods.join("sixm.dll")),
            (
                bin_mods.join("sixm_host.dll"),
                bin_mods.join("sixm").join("sixm.dll"),
            ),
        ];
        candidates
            .into_iter()
            .find(|(host, core)| host.is_file() && core.is_file())
    }

    pub fn is_server_installed(&self) -> bool {
        self.server_exe().is_file()
    }

    pub fn is_cn_edition_installed(&self) -> bool {
        Self::sixm_data_dir().join("cn-edition.txt").is_file()
            || self
                .read_installed_client_tag()
                .to_ascii_lowercase()
                .contains("-cn")
    }

    pub fn read_installed_client_tag(&self) -> String {
        if !self.is_client_installed() {
            return "未安装".to_string();
        }
        let ver_candidates = [
            self.client_version_file(),
            self.larp_root
                .join("bin")
                .join("mods")
                .join("sixm-version.txt"),
        ];
        for vf in ver_candidates {
            if let Ok(raw) = fs::read_to_string(vf) {
                let trimmed = raw.trim_start_matches('\u{feff}').trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
        "已安装".to_string()
    }

    pub fn read_installed_server_tag(&self) -> String {
        if !self.is_server_installed() {
            return "未安装".to_string();
        }
        if let Ok(raw) = fs::read_to_string(self.server_version_file()) {
            let trimmed = raw.trim_start_matches('\u{feff}').trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        "已安装(未知版本)".to_string()
    }

    pub fn read_client_settings(&self) -> SixmClientSettings {
        let data_dir = Self::sixm_data_dir();
        let mut settings = SixmClientSettings {
            player_name: "Player".to_string(),
            api_url: DEFAULT_LIST_SITE.to_string(),
            use_local_bridge: true,
            menu_key: "INSERT".to_string(),
            console_key: "HOME".to_string(),
            ride_key: "K".to_string(),
        };

        if let Ok(name) = fs::read_to_string(data_dir.join("name.txt")) {
            let n = name.trim();
            if !n.is_empty() {
                settings.player_name = n.to_string();
            }
        }

        let site_file = data_dir.join("site.txt");
        let upstream_file = data_dir.join("upstream-site.txt");
        let read_upstream = || -> String {
            fs::read_to_string(&upstream_file)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_LIST_SITE.to_string())
        };

        if let Ok(raw_url) = fs::read_to_string(&site_file) {
            let url = raw_url.trim();
            let lower = url.to_ascii_lowercase();
            if lower.starts_with("http://127.0.0.1:") || lower.starts_with("http://localhost:") {
                settings.use_local_bridge = true;
                settings.api_url = read_upstream();
            } else if !url.is_empty() {
                settings.use_local_bridge = false;
                settings.api_url = url.to_string();
            }
        } else {
            settings.use_local_bridge = true;
            settings.api_url = read_upstream();
        }

        if let Ok(keys_raw) = fs::read_to_string(data_dir.join("keys.txt")) {
            for line in keys_raw.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim().to_ascii_uppercase();
                    if val.is_empty() {
                        continue;
                    }
                    match key.as_str() {
                        "menu" => settings.menu_key = val,
                        "console" => settings.console_key = val,
                        "ride" => settings.ride_key = val,
                        _ => {}
                    }
                }
            }
        }

        settings
    }

    pub fn save_client_settings(
        &self,
        settings: &SixmClientSettings,
        bridge_url: Option<&str>,
    ) -> Result<(), String> {
        let data_dir = Self::sixm_data_dir();
        let freemode_dir = Self::freemode_data_dir();
        fs::create_dir_all(&data_dir).map_err(|e| format!("创建 SixM 数据目录失败: {e}"))?;
        fs::create_dir_all(&freemode_dir)
            .map_err(|e| format!("创建 Freemode 数据目录失败: {e}"))?;

        let clean_name = if settings.player_name.trim().is_empty() {
            "Player".to_string()
        } else {
            settings.player_name.trim().to_string()
        };
        fs::write(data_dir.join("name.txt"), clean_name.as_bytes())
            .map_err(|e| format!("写入 name.txt 失败: {e}"))?;

        let mut upstream = if settings.api_url.trim().is_empty() {
            DEFAULT_LIST_SITE.to_string()
        } else {
            settings.api_url.trim().trim_end_matches('/').to_string()
        };
        if upstream.to_ascii_lowercase().starts_with("http://127.0.0.1:") {
            upstream = DEFAULT_LIST_SITE.to_string();
        }
        fs::write(data_dir.join("upstream-site.txt"), upstream.as_bytes())
            .map_err(|e| format!("写入 upstream-site.txt 失败: {e}"))?;

        let site_file = data_dir.join("site.txt");
        if settings.use_local_bridge {
            let b_url = bridge_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "http://127.0.0.1:30129".to_string());
            fs::write(&site_file, b_url.as_bytes())
                .map_err(|e| format!("写入 site.txt 失败: {e}"))?;
        } else if upstream.eq_ignore_ascii_case(DEFAULT_LIST_SITE) {
            if site_file.exists() {
                let _ = fs::remove_file(&site_file);
            }
        } else {
            fs::write(&site_file, upstream.as_bytes())
                .map_err(|e| format!("写入 site.txt 失败: {e}"))?;
        }

        let menu = if settings.menu_key.trim().is_empty() {
            "INSERT".to_string()
        } else {
            settings.menu_key.trim().to_ascii_uppercase()
        };
        let console = if settings.console_key.trim().is_empty() {
            "HOME".to_string()
        } else {
            settings.console_key.trim().to_ascii_uppercase()
        };
        let ride = if settings.ride_key.trim().is_empty() {
            "K".to_string()
        } else {
            settings.ride_key.trim().to_ascii_uppercase()
        };

        if menu.eq_ignore_ascii_case(&console)
            || menu.eq_ignore_ascii_case(&ride)
            || console.eq_ignore_ascii_case(&ride)
        {
            return Err("联机菜单、控制台与搭车快捷键不能设为同一个按键。".to_string());
        }

        let keys_content = format!("menu={menu}\nconsole={console}\nride={ride}\n");
        fs::write(data_dir.join("keys.txt"), keys_content.as_bytes())
            .map_err(|e| format!("写入 keys.txt 失败: {e}"))?;

        Ok(())
    }

    pub fn load_server_config(&self) -> SixmServerConfig {
        let mut cfg = SixmServerConfig {
            bind: "0.0.0.0:30120".to_string(),
            list_name: "LarpCity SixM Private Server".to_string(),
            public_listing: false,
            list_url: String::new(),
            public_addr: String::new(),
            players_max: 32,
        };

        let Ok(raw) = fs::read_to_string(self.server_toml()) else {
            return cfg;
        };

        if let Ok(doc) = toml::from_str::<toml::Value>(&raw) {
            if let Some(bind) = doc.get("bind").and_then(|v| v.as_str()) {
                cfg.bind = bind.to_string();
            }
            if let Some(mp) = doc.get("max_players").and_then(|v| v.as_integer()) {
                cfg.players_max = mp.clamp(1, 128) as u32;
            }
            if let Some(list) = doc.get("list").and_then(|v| v.as_table()) {
                if let Some(en) = list.get("enabled").and_then(|v| v.as_bool()) {
                    cfg.public_listing = en;
                }
                if let Some(name) = list.get("name").and_then(|v| v.as_str()) {
                    cfg.list_name = name.to_string();
                }
                if let Some(public) = list.get("public").and_then(|v| v.as_str()) {
                    cfg.public_addr = public.to_string();
                }
                if let Some(site) = list
                    .get("site")
                    .or_else(|| list.get("url"))
                    .or_else(|| list.get("list_url"))
                    .and_then(|v| v.as_str())
                {
                    cfg.list_url = site.to_string();
                }
            }
            return cfg;
        }

        // Fallback line parser if server.toml has malformed non-standard TOML lines.
        let mut in_list = false;
        for line_raw in raw.lines() {
            let line = strip_toml_comment(line_raw).trim().to_string();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let section = line.trim_matches(|c| c == '[' || c == ']' || c == ' ');
                in_list = section.eq_ignore_ascii_case("list");
                continue;
            }
            if let Some((k_raw, v_raw)) = line.split_once('=') {
                let k = k_raw.trim().to_ascii_lowercase();
                let v = unquote_toml(v_raw.trim());
                if !in_list {
                    match k.as_str() {
                        "bind" => cfg.bind = v,
                        "max_players" => {
                            if let Ok(mp) = v.parse::<u32>() {
                                cfg.players_max = mp.clamp(1, 128);
                            }
                        }
                        _ => {}
                    }
                } else {
                    match k.as_str() {
                        "enabled" => cfg.public_listing = v.eq_ignore_ascii_case("true"),
                        "name" => cfg.list_name = v,
                        "public" => cfg.public_addr = v,
                        "site" | "url" | "list_url" => cfg.list_url = v,
                        _ => {}
                    }
                }
            }
        }
        cfg
    }

    /// Compute lowercase SHA-256 hex digest of `sixm-server.cert` if present on disk.
    pub fn read_server_cert_fingerprint(&self) -> String {
        let cert_path = self.server_dir.join("sixm-server.cert");
        let Ok(bytes) = fs::read(cert_path) else {
            return String::new();
        };
        let digest = Sha256::digest(&bytes);
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Create or remove the managed `resources/passguard` Luau password-protection resource.
    /// Returns `Ok(true)` when a non-empty password is active, or `Ok(false)` when cleared.
    pub fn sync_room_password_resource(&self, password: &str) -> Result<bool, String> {
        let res_dir = self.server_dir.join("resources").join("passguard");
        let clean_pwd: String = password
            .chars()
            .filter(|c| *c != '\r' && *c != '\n')
            .collect::<String>()
            .trim()
            .to_string();
        if clean_pwd.is_empty() {
            if res_dir.exists() {
                fs::remove_dir_all(&res_dir)
                    .map_err(|e| format!("清理房间密码插件失败: {e}"))?;
            }
            return Ok(false);
        }

        fs::create_dir_all(&res_dir)
            .map_err(|e| format!("创建 passguard 资源目录失败: {e}"))?;

        let resource_toml = "\
description = \"LarpCity Room Password Guard\"\r\n\
version = \"1.0\"\r\n\
server_scripts = [\"server.luau\"]\r\n\
autostart = true\r\n";
        fs::write(res_dir.join("resource.toml"), resource_toml.as_bytes())
            .map_err(|e| format!("写入 passguard resource.toml 失败: {e}"))?;

        let pass_token: String = Sha256::digest(format!("larpcity-passguard:{clean_pwd}").as_bytes())
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect();
        let escaped_pwd = clean_pwd.replace('\\', "\\\\").replace('"', "\\\"");

        let lua_src = format!(
r#"-- Managed by LarpCity-Launcher (do not edit manually)
local ROOM_PASSWORD = "{escaped_pwd}"
local PASS_TOKEN = "{pass_token}"
local ISOLATED_ZONE = 9999
local MAX_TRIES = 3

local pending: {{ [number]: {{ tries: number, warn_timer: number?, kick_timer: number? }} }} = {{}}

local function clear_timers(id: number)
	local st = pending[id]
	if st == nil then
		return
	end
	if st.warn_timer ~= nil then
		clear_timer(st.warn_timer)
	end
	if st.kick_timer ~= nil then
		clear_timer(st.kick_timer)
	end
	pending[id] = nil
end

on("player_joined", function(p)
	if is_admin(p.id) then
		return
	end
	if store.get("ok_" .. p.key) == PASS_TOKEN then
		notice(p.id, "密码缓存已自动验证，欢迎回到房间！")
		return
	end
	set_zone(p.id, ISOLATED_ZONE)
	notice(p.id, "【房间加密】本房间已设置密码，请按 T 或 HOME 输入：/pass <密码>（45秒内未验证将自动请出）")
	local warn_id = set_timeout(20000, function()
		if pending[p.id] ~= nil then
			notice(p.id, "【验证提醒】请输入 /pass <密码> 解锁正常世界，剩余 25 秒。")
		end
	end)
	local kick_id = set_timeout(45000, function()
		if pending[p.id] ~= nil then
			pending[p.id] = nil
			kick(p.id, "未在规定时间内输入正确房间密码 (/pass <密码>)")
		end
	end)
	pending[p.id] = {{ tries = 0, warn_timer = warn_id, kick_timer = kick_id }}
end)

on("player_left", function(p)
	clear_timers(p.id)
end)

on("impact", function(from: number, _imp)
	if pending[from] ~= nil then
		return false
	end
	return true
end)

local function handle_pass(src: number, args: {{ string }})
	if src == 0 then
		return
	end
	if pending[src] == nil then
		notice(src, "你已通过房间密码验证。")
		return
	end
	local entered = table.concat(args, " "):match("^%s*(.-)%s*$") or ""
	if entered == ROOM_PASSWORD then
		local p = player(src)
		clear_timers(src)
		set_zone(src, 0)
		if p ~= nil then
			store.set("ok_" .. p.key, PASS_TOKEN)
		end
		notice(src, "密码验证通过，已进入正常房间世界，祝游玩愉快！")
		return
	end
	local st = pending[src]
	st.tries += 1
	if st.tries >= MAX_TRIES then
		clear_timers(src)
		kick(src, "房间密码错误次数过多")
		return
	end
	notice(src, "密码错误，请重试 (/pass <密码>)，还剩 " .. tostring(MAX_TRIES - st.tries) .. " 次机会。")
end

register_command("pass", handle_pass, {{ help = "输入房间密码解锁: /pass <密码>" }})
register_command("pwd", handle_pass, {{ help = "同 /pass <密码>" }})
"#);

        fs::write(res_dir.join("server.luau"), lua_src.as_bytes())
            .map_err(|e| format!("写入 passguard server.luau 失败: {e}"))?;
        Ok(true)
    }

    /// Create or update the managed `resources/playerlist` Luau resource (`END` key radar & teleport).
    pub fn sync_playerlist_resource(&self) -> Result<(), String> {
        let res_dir = self.server_dir.join("resources").join("playerlist");
        fs::create_dir_all(&res_dir)
            .map_err(|e| format!("创建 playerlist 资源目录失败: {e}"))?;
        fs::write(res_dir.join("resource.toml"), PLAYERLIST_RESOURCE_TOML.as_bytes())
            .map_err(|e| format!("写入 playerlist resource.toml 失败: {e}"))?;
        fs::write(res_dir.join("server.luau"), PLAYERLIST_SERVER_LUAU.as_bytes())
            .map_err(|e| format!("写入 playerlist server.luau 失败: {e}"))?;
        fs::write(res_dir.join("client.luau"), PLAYERLIST_CLIENT_LUAU.as_bytes())
            .map_err(|e| format!("写入 playerlist client.luau 失败: {e}"))?;
        Ok(())
    }

    /// Ensure server-side Luau resources (`chat`, `playerlist`, and optional `peds`) are localized in Chinese.
    /// Called automatically after server updates, client updates (when server exists), and before hosting.
    pub fn sync_cn_server_resources(&self) -> Result<(), String> {
        self.sync_playerlist_resource()?;

        let chat_dir = self.server_dir.join("resources").join("chat");
        fs::create_dir_all(&chat_dir)
            .map_err(|e| format!("创建 chat 资源目录失败: {e}"))?;
        fs::write(chat_dir.join("resource.toml"), CN_CHAT_RESOURCE_TOML.as_bytes())
            .map_err(|e| format!("写入汉化 chat resource.toml 失败: {e}"))?;
        fs::write(chat_dir.join("server.luau"), CN_CHAT_SERVER_LUAU.as_bytes())
            .map_err(|e| format!("写入汉化 chat server.luau 失败: {e}"))?;
        fs::write(chat_dir.join("client.luau"), CN_CHAT_CLIENT_LUAU.as_bytes())
            .map_err(|e| format!("写入汉化 chat client.luau 失败: {e}"))?;

        let peds_client = self
            .server_dir
            .join("resources")
            .join("peds")
            .join("client.luau");
        if peds_client.is_file()
            && let Ok(src) = fs::read_to_string(&peds_client)
        {
            let localized = localize_peds_client_luau(&src);
            if localized != src {
                let _ = fs::write(&peds_client, localized.as_bytes());
            }
        }
        Ok(())
    }

    /// Reads the live online player roster saved by `resources/playerlist/server.luau`.
    pub fn read_online_players_snapshot(&self) -> Vec<OnlinePlayerInfo> {
        let store_path = self
            .server_dir
            .join("resources")
            .join("playerlist")
            .join("store.json");
        let Ok(raw) = fs::read_to_string(&store_path) else {
            return Vec::new();
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            return Vec::new();
        };
        let Some(arr) = val.get("online").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in arr {
            if let Ok(p) = serde_json::from_value::<OnlinePlayerInfo>(item.clone()) {
                out.push(p);
            }
        }
        out.sort_by_key(|p| p.id);
        out
    }

    pub fn save_server_config(&self, cfg: &SixmServerConfig) -> Result<(), String> {
        fs::create_dir_all(&self.server_dir)
            .map_err(|e| format!("创建 sixm-server 目录失败: {e}"))?;

        let bind_val = if cfg.bind.trim().is_empty() {
            "0.0.0.0:30120"
        } else {
            cfg.bind.trim()
        };
        let players_val = cfg.players_max.clamp(1, 128);
        let list_name_val = if cfg.list_name.trim().is_empty() {
            "LarpCity SixM Private Server"
        } else {
            cfg.list_name.trim()
        };
        let public_val = cfg.public_addr.trim();
        let site_val = cfg.list_url.trim();

        let root_updates: Vec<(&str, String)> = vec![
            ("bind", quote_toml(bind_val)),
            ("max_players", players_val.to_string()),
        ];
        let list_updates: Vec<(&str, String)> = vec![
            (
                "enabled",
                if cfg.public_listing { "true" } else { "false" }.to_string(),
            ),
            ("name", quote_toml(list_name_val)),
            ("public", quote_toml(public_val)),
            ("site", quote_toml(site_val)),
        ];

        let toml_path = self.server_toml();
        if !toml_path.exists() {
            let mut out = Vec::new();
            out.push("# Managed by LarpCity-Launcher".to_string());
            out.push(format!("bind = {}", quote_toml(bind_val)));
            out.push(format!("max_players = {players_val}"));
            out.push("time = \"12:00\"".to_string());
            out.push("minute_ms = 2000".to_string());
            out.push("weather = \"\"".to_string());
            out.push("ambient = true".to_string());
            out.push(String::new());
            out.push("[list]".to_string());
            out.push(format!(
                "enabled = {}",
                if cfg.public_listing { "true" } else { "false" }
            ));
            out.push(format!("name = {}", quote_toml(list_name_val)));
            out.push("description = \"\"".to_string());
            out.push("story = false".to_string());
            out.push(format!("public = {}", quote_toml(public_val)));
            if !site_val.is_empty() {
                out.push(format!("site = {}", quote_toml(site_val)));
            }
            let text = out.join("\r\n") + "\r\n";
            fs::write(&toml_path, text.as_bytes())
                .map_err(|e| format!("写入 server.toml 失败: {e}"))?;
            return Ok(());
        }

        let existing = fs::read_to_string(&toml_path)
            .map_err(|e| format!("读取 server.toml 失败: {e}"))?;
        let mut lines: Vec<String> = existing.lines().map(ToString::to_string).collect();

        let root_map: HashMap<&str, &str> = root_updates
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect();
        let list_map: HashMap<&str, &str> = list_updates
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect();

        let mut written_root: HashSet<String> = HashSet::new();
        let mut written_list: HashSet<String> = HashSet::new();
        let mut in_list = false;
        let mut list_section_idx: Option<usize> = None;
        let mut first_section_idx: Option<usize> = None;

        for (i, line) in lines.iter_mut().enumerate() {
            let trim = line.trim();
            if trim.starts_with('[') && trim.ends_with(']') {
                if first_section_idx.is_none() {
                    first_section_idx = Some(i);
                }
                let sec_name = trim.trim_matches(|c| c == '[' || c == ']' || c == ' ');
                in_list = sec_name.eq_ignore_ascii_case("list");
                if in_list && list_section_idx.is_none() {
                    list_section_idx = Some(i);
                }
                continue;
            }
            if trim.is_empty() {
                continue;
            }

            let mut probe = trim.to_string();
            if trim.starts_with('#') {
                let uncommented = trim.trim_start_matches('#').trim();
                let should_uncomment = in_list
                    && ((uncommented.to_ascii_lowercase().starts_with("public")
                        && !public_val.is_empty())
                        || (uncommented.to_ascii_lowercase().starts_with("site")
                            && !site_val.is_empty()));
                if !should_uncomment {
                    continue;
                }
                probe = uncommented.to_string();
            }

            let probe_no_comment = strip_toml_comment(&probe);
            let Some((k_raw, _)) = probe_no_comment.split_once('=') else {
                continue;
            };
            let key_lower = k_raw.trim().to_ascii_lowercase();

            if !in_list {
                if let Some(rv) = root_map.get(key_lower.as_str()) {
                    *line = format!("{key_lower} = {rv}");
                    written_root.insert(key_lower);
                }
            } else if let Some(lv) = list_map.get(key_lower.as_str()) {
                *line = format!("{key_lower} = {lv}");
                written_list.insert(key_lower);
            }
        }

        let mut root_insert_pos = first_section_idx.unwrap_or(lines.len());
        for (k, v) in &root_updates {
            if written_root.contains(*k) {
                continue;
            }
            lines.insert(root_insert_pos, format!("{k} = {v}"));
            root_insert_pos += 1;
            if let Some(idx) = &mut list_section_idx {
                *idx += 1;
            }
        }

        let list_hdr_idx = match list_section_idx {
            Some(idx) => idx,
            None => {
                if !lines.is_empty() && !lines.last().unwrap().is_empty() {
                    lines.push(String::new());
                }
                lines.push("[list]".to_string());
                lines.len() - 1
            }
        };

        let mut list_insert_pos = list_hdr_idx + 1;
        while list_insert_pos < lines.len() && !lines[list_insert_pos].trim().starts_with('[') {
            list_insert_pos += 1;
        }
        // Keep new `[list]` entries before trailing blank lines separating `[list]` from `[other]`.
        while list_insert_pos > list_hdr_idx + 1 && lines[list_insert_pos - 1].trim().is_empty() {
            list_insert_pos -= 1;
        }

        for (k, v) in &list_updates {
            if written_list.contains(*k) {
                continue;
            }
            if *k == "public" && public_val.is_empty() {
                continue;
            }
            if *k == "site" && site_val.is_empty() {
                continue;
            }
            lines.insert(list_insert_pos, format!("{k} = {v}"));
            list_insert_pos += 1;
        }

        let text = lines.join("\r\n") + "\r\n";
        fs::write(&toml_path, text.as_bytes())
            .map_err(|e| format!("写入 server.toml 失败: {e}"))?;
        Ok(())
    }

    pub fn parse_port_from_bind(bind: &str, default_port: u16) -> u16 {
        parse_port_from_bind(bind, default_port)
    }

    pub fn check_remote_latest(proxy: Option<&str>) -> Result<(String, String, String), String> {
        check_remote_latest(proxy)
    }

    /// Download and install/update the SixM client, backing up CN edition `sixm.dll` first.
    pub fn install_or_update_client(
        &self,
        proxy: Option<&str>,
        on_progress: &EventCallback,
    ) -> Result<String, String> {
        if is_process_running("larp.exe") {
            return Err(
                "检测到 larp.exe 正在运行，请先停止游戏后再安装/更新 SixM 客户端。".to_string(),
            );
        }

        on_progress(
            "updateProgress",
            json!({ "percent": 0.0, "label": "正在查询 SixM 最新版本..." }),
        );
        let release = fetch_latest_release(proxy)?;
        if release.client_asset_url.is_empty() {
            return Err(format!("版本 {} 未包含 SixM 客户端安装包。", release.tag));
        }

        let asset_name = if release.client_asset_name.trim().is_empty() {
            "sixm-client.zip".to_string()
        } else {
            release.client_asset_name.clone()
        };
        let dest_path = self.tmp_dir.join(&asset_name);

        let result: Result<String, String> = (|| {
            download_asset_with_progress(&release.client_asset_url, &dest_path, proxy, Some(on_progress))?;

            // Preserve CN edition backup before overwriting
            let active_core = self
                .find_installed_client_dlls()
                .map(|(_, c)| c)
                .unwrap_or_else(|| self.sixm_core_dll());
            if self.is_cn_edition_installed() && active_core.is_file() {
                let _ = fs::copy(&active_core, self.sixm_core_dll().with_file_name("sixm.dll.cn.bak"));
            }

            if asset_name.to_ascii_lowercase().ends_with(".dll") {
                if !self.sixm_host_dll().is_file() {
                    return Err(
                        "当前缺少 sixm_host.dll，请保留原有 mods\\sixm_host.dll 后再更新 standalone DLL。"
                            .to_string(),
                    );
                }
                let flat_core = self.mods_dir.join("sixm.dll");
                fs::copy(&dest_path, &flat_core)
                    .map_err(|e| format!("复制 sixm.dll 失败: {e}"))?;
            } else {
                let extract_dir = self.tmp_dir.join("client_extract");
                if extract_dir.exists() {
                    let _ = fs::remove_dir_all(&extract_dir);
                }
                fs::create_dir_all(&extract_dir)
                    .map_err(|e| format!("创建解压目录失败: {e}"))?;

                on_progress(
                    "updateProgress",
                    json!({ "percent": 100.0, "label": "正在解压 SixM 客户端..." }),
                );
                extract_zip_to_dir(&dest_path, &extract_dir)?;

                let host_found = find_file_recursive(&extract_dir, "sixm_host.dll");
                let dll_found = find_file_recursive(&extract_dir, "sixm.dll").ok_or_else(|| {
                    "下载的压缩包结构不完整（缺少 sixm.dll）。".to_string()
                })?;

                if let Some(host_path) = host_found {
                    let src_mods = host_path
                        .parent()
                        .ok_or_else(|| "无效的 sixm_host.dll 路径".to_string())?;
                    fs::create_dir_all(&self.mods_dir)
                        .map_err(|e| format!("创建 mods 目录失败: {e}"))?;
                    copy_dir_overwrite(src_mods, &self.mods_dir)?;
                    if dll_found.parent() == Some(src_mods) {
                        let legacy_nested = self.sixm_core_dll();
                        if legacy_nested.is_file() {
                            let _ = fs::remove_file(&legacy_nested);
                        }
                    }
                } else {
                    if !self.sixm_host_dll().is_file() {
                        return Err(
                            "该官方更新包仅含核心 DLL 且缺少 sixm_host.dll，请保留原 mods\\sixm_host.dll。"
                                .to_string(),
                        );
                    }
                    let flat_core = self.mods_dir.join("sixm.dll");
                    fs::copy(&dll_found, &flat_core)
                        .map_err(|e| format!("复制 sixm.dll 失败: {e}"))?;
                }
            }

            fs::write(
                self.client_version_file(),
                format!("{}\n", release.tag).as_bytes(),
            )
            .map_err(|e| format!("写入版本文件失败: {e}"))?;
            crate::logger::log_info(&format!(
                "installed SixM client tag={} installed={}",
                release.tag,
                self.is_client_installed()
            ));

            let cn_marker = Self::sixm_data_dir().join("cn-edition.txt");
            if release.client_is_cn_build {
                let _ = fs::create_dir_all(Self::sixm_data_dir());
                let _ = fs::write(&cn_marker, format!("{}-cn\n", release.tag).as_bytes());
            } else if cn_marker.exists() {
                let _ = fs::remove_file(&cn_marker);
            }

            if self.server_dir.exists() {
                let _ = self.sync_cn_server_resources();
            }

            let cn_hint = if release.client_is_cn_build {
                "已更新至自动汉化版"
            } else {
                "已更新官方版并自动汉化联机插件"
            };
            on_progress(
                "updateProgress",
                json!({ "percent": 100.0, "label": format!("SixM 客户端 {}（{cn_hint}）", release.tag) }),
            );
            Ok(release.tag)
        })();

        let _ = fs::remove_dir_all(&self.tmp_dir);
        result
    }

    pub fn install_or_update_server(
        &self,
        proxy: Option<&str>,
        on_progress: Option<&EventCallback>,
    ) -> Result<String, String> {
        if is_process_running("sixm-server.exe") {
            return Err("检测到 sixm-server.exe 正在运行，请先停止私服后再更新。".to_string());
        }

        let release = fetch_latest_release(proxy)?;
        if release.server_asset_url.is_empty() {
            return Err(format!("版本 {} 未包含 sixm-server 安装包。", release.tag));
        }

        let asset_name = if release.server_asset_name.trim().is_empty() {
            "sixm-server.zip".to_string()
        } else {
            release.server_asset_name.clone()
        };
        let zip_dest = self.tmp_dir.join(&asset_name);

        let result: Result<String, String> = (|| {
            download_asset_with_progress(&release.server_asset_url, &zip_dest, proxy, on_progress)?;

            let extract_dir = self.tmp_dir.join("server_extract");
            if extract_dir.exists() {
                let _ = fs::remove_dir_all(&extract_dir);
            }
            fs::create_dir_all(&extract_dir)
                .map_err(|e| format!("创建解压目录失败: {e}"))?;

            if let Some(cb) = on_progress {
                cb(
                    "updateProgress",
                    json!({ "percent": 100.0, "label": "正在解压 SixM 私服程序..." }),
                );
            }
            extract_zip_to_dir(&zip_dest, &extract_dir)?;

            let exe_hit = find_file_recursive(&extract_dir, "sixm-server.exe")
                .ok_or_else(|| "压缩包内未找到 sixm-server.exe。".to_string())?;
            let src_root = exe_hit
                .parent()
                .ok_or_else(|| "无效的 sixm-server.exe 路径".to_string())?;

            fs::create_dir_all(&self.server_dir)
                .map_err(|e| format!("创建 sixm-server 目录失败: {e}"))?;
            copy_server_preserving_user_data(src_root, &self.server_dir)?;
            self.sync_cn_server_resources()?;
            fs::write(
                self.server_version_file(),
                format!("{}\n", release.tag).as_bytes(),
            )
            .map_err(|e| format!("写入私服版本文件失败: {e}"))?;
            Ok(release.tag)
        })();

        let _ = fs::remove_dir_all(&self.tmp_dir);
        result
    }

    /// Ensure `sixm-server.exe` is present locally, downloading the latest release if missing.
    pub fn ensure_server_installed(&self, proxy: Option<&str>) -> Result<PathBuf, String> {
        if self.is_server_installed() {
            return Ok(self.server_exe());
        }
        self.install_or_update_server(proxy, None)?;
        if self.is_server_installed() {
            Ok(self.server_exe())
        } else {
            Err("安装完成后仍未检测到 sixm-server.exe。".to_string())
        }
    }

    pub fn write_pending_join(&self, raw_input: &str) -> Result<String, String> {
        let cmd = normalize_room_join_command(raw_input).ok_or_else(|| {
            "未识别为有效房间指令（请粘贴 IP:端口、join IP:端口 指纹 或 connect IP:端口）。"
                .to_string()
        })?;
        let data_dir = Self::sixm_data_dir();
        fs::create_dir_all(&data_dir).map_err(|e| format!("创建 SixM 数据目录失败: {e}"))?;
        let path = data_dir.join("pending-join.txt");
        let tmp = data_dir.join("pending-join.txt.tmp");
        fs::write(&tmp, format!("{cmd}\n").as_bytes())
            .map_err(|e| format!("写入 pending-join.txt.tmp 失败: {e}"))?;
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        fs::rename(&tmp, &path).map_err(|e| format!("替换 pending-join.txt 失败: {e}"))?;
        Ok(cmd)
    }
}

/// Handle to a running `sixm-server.exe` child process with console ring buffer and stdin control.
pub struct SixmServerHandle {
    pid: u32,
    child: Arc<Mutex<Option<Child>>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    lines: Arc<Mutex<VecDeque<String>>>,
    running: Arc<AtomicBool>,
    fingerprint: Arc<Mutex<String>>,
    on_event: EventCallback,
}

impl SixmServerHandle {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn is_running(&self) -> bool {
        if !self.running.load(Ordering::SeqCst) {
            return false;
        }
        if let Ok(mut guard) = self.child.lock() {
            if let Some(child) = guard.as_mut() {
                match child.try_wait() {
                    Ok(Some(_)) => {
                        self.running.store(false, Ordering::SeqCst);
                        return false;
                    }
                    Ok(None) => return true,
                    Err(_) => {}
                }
            } else {
                self.running.store(false, Ordering::SeqCst);
                return false;
            }
        }
        self.running.load(Ordering::SeqCst)
    }

    pub fn send_cmd(&self, cmd: &str) -> Result<(), String> {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if !self.is_running() {
            return Err("私服未在运行中。".to_string());
        }
        {
            let mut guard = self
                .stdin
                .lock()
                .map_err(|_| "获取私服 stdin 锁失败".to_string())?;
            let stdin = guard
                .as_mut()
                .ok_or_else(|| "私服标准输入不可用。".to_string())?;
            writeln!(stdin, "{trimmed}")
                .and_then(|_| stdin.flush())
                .map_err(|e| format!("发送私服命令失败: {e}"))?;
        }
        let echo = format!("> {trimmed}");
        push_console_line(&self.lines, &echo);
        (self.on_event)("serverConsole", Value::String(echo));
        Ok(())
    }

    pub fn stop(&self) -> Result<(), String> {
        self.running.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.stdin.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        Ok(())
    }

    pub fn recent_lines(&self) -> Vec<String> {
        self.lines
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn fingerprint(&self) -> String {
        self.fingerprint
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }
}

impl Drop for SixmServerHandle {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Terminates any orphaned `sixm-server.exe` processes so UDP 30120 is cleanly released.
pub fn kill_orphan_sixm_servers() {
    let out = Command::new("taskkill.exe")
        .args(["/F", "/IM", "sixm-server.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    if let Ok(o) = out
        && o.status.success()
    {
        std::thread::sleep(Duration::from_millis(120));
    }
}

/// Spawn `sixm-server.exe` with proxy env injection and stdout/stderr capture.
pub fn start_server_process(
    larp_root: &Path,
    proxy: Option<&str>,
    on_event: EventCallback,
) -> Result<SixmServerHandle, String> {
    let mgr = SixMManager::new(larp_root);
    let exe = mgr.server_exe();
    if !exe.is_file() {
        return Err("尚未安装 SixM 私服程序（缺少 sixm-server.exe）。".to_string());
    }

    let cfg = mgr.load_server_config();
    let _ = mgr.save_server_config(&cfg);
    let resolved_proxy = resolve_proxy_url(proxy);

    let mut cmd = Command::new(&exe);
    cmd.current_dir(mgr.server_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(ref proxy_url) = resolved_proxy {
        cmd.env("HTTPS_PROXY", proxy_url);
        cmd.env("HTTP_PROXY", proxy_url);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 sixm-server.exe 失败: {e}"))?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let lines = Arc::new(Mutex::new(VecDeque::with_capacity(CONSOLE_RING_CAPACITY)));
    let running = Arc::new(AtomicBool::new(true));
    let initial_fp = mgr.read_server_cert_fingerprint();
    let fingerprint = Arc::new(Mutex::new(initial_fp));
    let child_arc = Arc::new(Mutex::new(Some(child)));

    if let Some(ref proxy_url) = resolved_proxy {
        let msg = format!("[启动器] 已为私服心跳注入代理：{proxy_url}");
        push_console_line(&lines, &msg);
        on_event("serverConsole", Value::String(msg));
    }
    if cfg.public_listing && cfg.public_addr.trim().is_empty() {
        let tip = "[提示] 提示：已勾选公开列表但穿透地址为空；若在路由器/双重NAT后外网无法直连，建议点「公网诊断/UPnP」或「公网穿透(Playit)」。".to_string();
        push_console_line(&lines, &tip);
        on_event("serverConsole", Value::String(tip));
    }

    if let Some(out) = stdout {
        spawn_console_reader(
            out,
            Arc::clone(&lines),
            Arc::clone(&fingerprint),
            Arc::clone(&on_event),
            Some((Arc::clone(&child_arc), Arc::clone(&running))),
        );
    }
    if let Some(err) = stderr {
        spawn_console_reader(
            err,
            Arc::clone(&lines),
            Arc::clone(&fingerprint),
            Arc::clone(&on_event),
            None,
        );
    }

    Ok(SixmServerHandle {
        pid,
        child: child_arc,
        stdin: Arc::new(Mutex::new(stdin)),
        lines,
        running,
        fingerprint,
        on_event,
    })
}

fn spawn_console_reader<R: Read + Send + 'static>(
    reader: R,
    lines: Arc<Mutex<VecDeque<String>>>,
    fingerprint: Arc<Mutex<String>>,
    on_event: EventCallback,
    wait_on_eof: Option<(Arc<Mutex<Option<Child>>>, Arc<AtomicBool>)>,
) {
    std::thread::spawn(move || {
        let mut br = BufReader::new(reader);
        let mut buf = Vec::with_capacity(512);
        loop {
            buf.clear();
            match br.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let raw = String::from_utf8_lossy(&buf);
                    let trimmed = raw.trim_end_matches(&['\r', '\n'][..]);
                    let clean = ansi_regex().replace_all(trimmed, "").to_string();
                    if let Some(caps) = fingerprint_regex().captures(&clean)
                        && let Some(m) = caps.get(1)
                        && let Ok(mut fp) = fingerprint.lock()
                    {
                        *fp = m.as_str().to_ascii_lowercase();
                    }
                    push_console_line(&lines, &clean);
                    on_event("serverConsole", Value::String(clean));
                }
            }
        }
        if let Some((child_arc, running)) = wait_on_eof {
            if let Ok(mut guard) = child_arc.lock()
                && let Some(child) = guard.as_mut()
            {
                let _ = child.wait();
            }
            running.store(false, Ordering::SeqCst);
        }
    });
}

fn push_console_line(lines: &Arc<Mutex<VecDeque<String>>>, line: &str) {
    if let Ok(mut q) = lines.lock() {
        q.push_back(line.to_string());
        while q.len() > CONSOLE_RING_CAPACITY {
            q.pop_front();
        }
    }
}

/// Extract UDP/TCP port from `"host:port"` or `"[ipv6]:port"`, returning `default_port` on failure.
pub fn parse_port_from_bind(bind: &str, default_port: u16) -> u16 {
    let trimmed = bind.trim();
    if trimmed.is_empty() {
        return default_port;
    }
    if let Some((_, port_str)) = trimmed.rsplit_once(':')
        && let Ok(port) = port_str.trim().parse::<u16>()
        && port > 0
    {
        return port;
    }
    default_port
}

/// Compare two SixM release tags (e.g. `"p11.31"` vs `"p11.30"`, `"p12.0"` vs `"p11.99"`).
pub fn compare_sixm_tags(a: &str, b: &str) -> std::cmp::Ordering {
    let pa = parse_sixm_tag(a);
    let pb = parse_sixm_tag(b);
    pa.0.cmp(&pb.0).then_with(|| pa.1.cmp(&pb.1))
}

fn parse_sixm_tag(tag: &str) -> (u32, u32) {
    if let Some(caps) = tag_regex().captures(tag.trim()) {
        let proto = caps
            .get(1)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .unwrap_or(0);
        let build = caps
            .get(2)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .unwrap_or(0);
        return (proto, build);
    }
    (0, 0)
}

/// Check GitHub `traidy2222/sixm` latest release.
/// Returns `(tag, client_asset_url, server_asset_url)`.
pub fn check_remote_latest(proxy: Option<&str>) -> Result<(String, String, String), String> {
    let rel = fetch_latest_release(proxy)?;
    Ok((rel.tag, rel.client_asset_url, rel.server_asset_url))
}

/// Fetch full `SixmReleaseInfo` from GitHub API with HTML scraping fallback.
pub fn fetch_latest_release(proxy: Option<&str>) -> Result<SixmReleaseInfo, String> {
    if let Ok(json_str) = get_string_with_github_mirror(
        "https://api.github.com/repos/traidy2222/sixm/releases/latest",
        proxy,
        Duration::from_secs(12),
    ) && let Ok(root) = serde_json::from_str::<Value>(&json_str)
        && let Some(tag) = root
            .get("tag_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let mut info = SixmReleaseInfo {
            tag: tag.to_string(),
            ..Default::default()
        };
        let mut client_prio = 0;
        if let Some(assets) = root.get("assets").and_then(|v| v.as_array()) {
            for a in assets {
                let name = a
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                let url = a
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if !name.is_empty() && !url.is_empty() {
                    apply_sixm_asset_candidate(&mut info, name, url, &mut client_prio);
                }
            }
        }
        let body = root.get("body").and_then(|v| v.as_str()).unwrap_or("");
        info.notes_summary = summarize_lines(body);
        if let Some((cn_name, cn_url)) = try_fetch_cn_client_asset(&info.tag, proxy) {
            info.client_asset_name = cn_name;
            info.client_asset_url = cn_url;
            info.client_is_cn_build = true;
        }
        return Ok(info);
    }

    // Fallback: GitHub releases HTML scraping
    let html = get_string_with_github_mirror(SIXM_RELEASES_URL, proxy, Duration::from_secs(15))?;
    let mut latest_tag: Option<String> = None;
    for caps in release_tag_href_regex().captures_iter(&html) {
        if let Some(m) = caps.get(1) {
            let candidate = html_decode_basic(m.as_str().trim());
            if p_tag_regex().is_match(&candidate) {
                latest_tag = Some(candidate);
                break;
            }
        }
    }
    let tag = latest_tag.ok_or_else(|| "未在 GitHub Releases 找到可用的 SixM 协议版本。".to_string())?;
    let encoded_tag = percent_encode_segment(&tag);

    let assets_url =
        format!("https://github.com/traidy2222/sixm/releases/expanded_assets/{encoded_tag}");
    let page_url = format!("https://github.com/traidy2222/sixm/releases/tag/{encoded_tag}");
    let assets_html = get_string_with_github_mirror(&assets_url, proxy, Duration::from_secs(15))?;
    let page_html =
        get_string_with_github_mirror(&page_url, proxy, Duration::from_secs(15)).unwrap_or_default();

    let mut fb_info = SixmReleaseInfo {
        tag: tag.clone(),
        ..Default::default()
    };
    let mut fb_prio = 0;
    let dl_pattern = format!(
        r#"/traidy2222/sixm/releases/download/{}/([^"'<>\s]+)"#,
        regex::escape(&tag)
    );
    if let Ok(dl_re) = Regex::new(&dl_pattern) {
        for caps in dl_re.captures_iter(&assets_html) {
            if let Some(m) = caps.get(1) {
                let file_name = html_decode_basic(m.as_str().trim());
                let file_enc = percent_encode_segment(&file_name);
                let url = format!(
                    "https://github.com/traidy2222/sixm/releases/download/{encoded_tag}/{file_enc}"
                );
                apply_sixm_asset_candidate(&mut fb_info, &file_name, &url, &mut fb_prio);
            }
        }
    }
    fb_info.notes_summary = extract_release_notes(&page_html);
    if let Some((cn_name, cn_url)) = try_fetch_cn_client_asset(&fb_info.tag, proxy) {
        fb_info.client_asset_name = cn_name;
        fb_info.client_asset_url = cn_url;
        fb_info.client_is_cn_build = true;
    }
    Ok(fb_info)
}

/// Checks if our automated cloud CN workflow has published a localized build `sixm-cn-<tag>`
/// for the given upstream protocol tag on `kxbqn03/larpcity-launcher`.
fn try_fetch_cn_client_asset(tag: &str, proxy: Option<&str>) -> Option<(String, String)> {
    let clean_tag = tag.trim();
    if clean_tag.is_empty() {
        return None;
    }
    let cn_tag = format!("sixm-cn-{clean_tag}");
    let api_url = format!(
        "https://api.github.com/repos/{LAUNCHER_SIXM_CN_REPO}/releases/tags/{}",
        percent_encode_segment(&cn_tag)
    );
    let raw = get_string_with_github_mirror(&api_url, proxy, Duration::from_secs(5)).ok()?;
    let root = serde_json::from_str::<Value>(&raw).ok()?;
    let assets = root.get("assets")?.as_array()?;
    for a in assets {
        let name = a.get("name")?.as_str()?.trim();
        let url = a.get("browser_download_url")?.as_str()?.trim();
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".zip") && lower.contains("sixm") && !url.is_empty() {
            return Some((name.to_string(), url.to_string()));
        }
    }
    None
}

fn localize_peds_client_luau(src: &str) -> String {
    let mut out = src.to_string();
    for (en, zh) in [
        (r#"title = "Spawn""#, r#"title = "刷出菜单""#),
        (r#"enter("Vehicles", vehicles)"#, r#"enter("载具列表", vehicles)"#),
        (r#"label = "Vehicles""#, r#"label = "载具列表""#),
        (r#"label = "Remove my vehicle""#, r#"label = "移除当前载具""#),
        (r#"label = "Be yourself again""#, r#"label = "恢复默认角色""#),
        (r#"Enter pick  Bksp back  F3 close"#, r#"Enter确认 Bksp返回 F3关闭"#),
        (r#""Spawning " .. name"#, r#""正在生成 " .. name"#),
        (r#""Becoming " .. name"#, r#""已切换外观: " .. name"#),
    ] {
        out = out.replace(en, zh);
    }
    out
}

fn apply_sixm_asset_candidate(
    info: &mut SixmReleaseInfo,
    file_name: &str,
    url: &str,
    client_priority: &mut i32,
) {
    let prio = if standalone_zip_regex().is_match(file_name) {
        3
    } else if mod_zip_regex().is_match(file_name) {
        2
    } else if file_name.eq_ignore_ascii_case("sixm.dll") {
        1
    } else {
        0
    };

    if prio > *client_priority {
        *client_priority = prio;
        info.client_asset_name = file_name.to_string();
        info.client_asset_url = url.to_string();
    } else if info.server_asset_url.is_empty() && server_zip_regex().is_match(file_name) {
        info.server_asset_name = file_name.to_string();
        info.server_asset_url = url.to_string();
    }
}

/// Resolve proxy description for display (`"直连（不使用代理）"`, `"http://..."`, or `"系统默认代理/直连"`).
pub fn resolve_proxy_description(proxy_setting: Option<&str>) -> String {
    let s = proxy_setting.unwrap_or("auto").trim();
    if s.eq_ignore_ascii_case("direct") {
        return "直连（不使用代理）".to_string();
    }
    if !s.eq_ignore_ascii_case("auto") && !s.is_empty() {
        return normalize_proxy_scheme(s);
    }

    let (enabled, reg_server) = read_windows_inet_proxy();
    if enabled == 1 && !reg_server.is_empty() {
        return normalize_proxy_scheme(&reg_server);
    }

    for env_name in ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"] {
        if let Ok(val) = std::env::var(env_name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return normalize_proxy_scheme(trimmed);
            }
        }
    }

    if !reg_server.is_empty() && is_proxy_endpoint_alive(&reg_server) {
        return normalize_proxy_scheme(&reg_server);
    }

    if is_proxy_endpoint_alive("127.0.0.1:7890") {
        return "http://127.0.0.1:7890".to_string();
    }

    "系统默认代理/直连".to_string()
}

/// Resolve an HTTP proxy URL suitable for `ureq::Proxy::new` and `HTTPS_PROXY` env injection.
pub fn resolve_proxy_url(proxy_setting: Option<&str>) -> Option<String> {
    let desc = resolve_proxy_description(proxy_setting);
    if desc.to_ascii_lowercase().starts_with("http") {
        Some(desc)
    } else {
        None
    }
}

/// Build a `ureq::Agent` configured with optional proxy and global timeout.
pub fn build_http_agent(proxy_setting: Option<&str>, timeout: Duration) -> Result<ureq::Agent, String> {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    let mut builder = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(timeout))
        .user_agent("LarpLauncher-Updater/1.0");

    if let Some(proxy_url) = resolve_proxy_url(proxy_setting) {
        let p = ureq::Proxy::new(&proxy_url)
            .map_err(|e| format!("代理地址无效 ({proxy_url}): {e}"))?;
        builder = builder.proxy(Some(p));
    }

    Ok(builder.build().new_agent())
}

/// Fetch UTF-8 text from a URL, falling back to direct connection and GitHub mirrors for raw/release assets.
pub fn get_string_with_github_mirror(
    url: &str,
    proxy_setting: Option<&str>,
    timeout: Duration,
) -> Result<String, String> {
    let mut try_proxies: Vec<Option<&str>> = vec![proxy_setting];
    let is_auto = proxy_setting
        .map(str::trim)
        .unwrap_or("auto")
        .eq_ignore_ascii_case("auto");
    if is_auto && resolve_proxy_url(Some("auto")).is_some() {
        try_proxies.push(Some("direct"));
    }

    let mut last_err = String::new();
    for p in try_proxies {
        match build_http_agent(p, timeout) {
            Ok(agent) => {
                let mut req = agent.get(url);
                if url
                    .to_ascii_lowercase()
                    .starts_with("https://api.github.com/")
                {
                    req = req.header("Accept", "application/vnd.github+json");
                }
                match req.call() {
                    Ok(mut resp) => match resp.body_mut().read_to_string() {
                        Ok(text) => return Ok(text),
                        Err(e) => last_err = e.to_string(),
                    },
                    Err(e) => last_err = e.to_string(),
                }
            }
            Err(e) => last_err = e,
        }
    }

    let lower = url.to_ascii_lowercase();
    let can_mirror = lower.contains("/releases/download/")
        || lower.starts_with("https://raw.githubusercontent.com/");
    if can_mirror {
        for mirror in GITHUB_MIRRORS {
            let mirror_url = format!("{mirror}{url}");
            if let Ok(agent) = build_http_agent(Some("direct"), timeout)
                && let Ok(mut resp) = agent.get(&mirror_url).call()
                && let Ok(text) = resp.body_mut().read_to_string()
            {
                return Ok(text);
            }
        }
    }

    Err(if last_err.is_empty() {
        format!("无法请求 {url}")
    } else {
        last_err
    })
}

/// Stream-download an asset to `dest_path` using proxy, direct fallback, and GitHub mirrors.
pub fn download_asset_with_progress(
    url: &str,
    dest_path: &Path,
    proxy_setting: Option<&str>,
    on_progress: Option<&EventCallback>,
) -> Result<(), String> {
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建下载目录失败: {e}"))?;
    }
    if dest_path.exists() {
        let _ = fs::remove_file(dest_path);
    }

    let mut attempts: Vec<(String, Option<&str>)> = vec![(url.to_string(), proxy_setting)];
    let is_auto = proxy_setting
        .map(str::trim)
        .unwrap_or("auto")
        .eq_ignore_ascii_case("auto");
    if is_auto && resolve_proxy_url(Some("auto")).is_some() {
        attempts.push((url.to_string(), Some("direct")));
    }

    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://github.com/")
        || lower.starts_with("https://raw.githubusercontent.com/")
    {
        for mirror in GITHUB_MIRRORS {
            attempts.push((format!("{mirror}{url}"), Some("direct")));
        }
    }

    let is_zip_target = dest_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"));

    let mut last_err = String::new();
    for (try_url, try_proxy) in attempts {
        let stage_prefix = if try_url == url {
            "正在下载更新包..."
        } else {
            "免VPN镜像下载中..."
        };

        let agent = match build_http_agent(try_proxy, Duration::from_secs(900)) {
            Ok(a) => a,
            Err(e) => {
                last_err = e;
                continue;
            }
        };

        match agent.get(&try_url).call() {
            Ok(mut resp) => {
                let total = resp.body().content_length().unwrap_or(0);
                let mut reader = resp.body_mut().as_reader();
                let mut file = File::create(dest_path)
                    .map_err(|e| format!("创建目标文件失败: {e}"))?;

                let mut buf = vec![0u8; 64 * 1024];
                let mut downloaded: u64 = 0;
                let start = Instant::now();
                let mut last_report = Instant::now() - Duration::from_secs(1);

                let mut read_err: Option<String> = None;
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Err(e) = file.write_all(&buf[..n]) {
                                read_err = Some(format!("写入文件失败: {e}"));
                                break;
                            }
                            downloaded += n as u64;
                            if let Some(cb) = on_progress
                                && (last_report.elapsed() >= Duration::from_millis(120)
                                    || (total > 0 && downloaded == total))
                            {
                                last_report = Instant::now();
                                let pct = if total > 0 {
                                    ((downloaded as f64) * 100.0 / (total as f64)).min(100.0)
                                } else {
                                    0.0
                                };
                                let sec = start.elapsed().as_secs_f64().max(0.05);
                                let mbps = (downloaded as f64 / (1024.0 * 1024.0)) / sec;
                                cb(
                                    "updateProgress",
                                    json!({
                                        "percent": pct,
                                        "downloadedBytes": downloaded,
                                        "totalBytes": total,
                                        "speedMbps": mbps,
                                        "label": format!("{stage_prefix} ({pct:.0}%)")
                                    }),
                                );
                            }
                        }
                        Err(e) => {
                            read_err = Some(format!("读取网络流失败: {e}"));
                            break;
                        }
                    }
                }
                drop(file);

                if let Some(err) = read_err {
                    last_err = err;
                    let _ = fs::remove_file(dest_path);
                    continue;
                }

                if is_zip_target && !is_valid_zip_file(dest_path) {
                    last_err = format!("下载内容并非有效 ZIP（可能为镜像校验/拦截页）：{try_url}");
                    let _ = fs::remove_file(dest_path);
                    continue;
                }

                return Ok(());
            }
            Err(e) => {
                last_err = e.to_string();
                let _ = fs::remove_file(dest_path);
            }
        }
    }

    Err(if last_err.is_empty() {
        format!("下载失败：{url}")
    } else {
        last_err
    })
}

/// Normalize user room join input (`IP:port`, `join IP:port fp`, `connect ...`, `sixm://...`) into a console command.
pub fn normalize_room_join_command(raw: &str) -> Option<String> {
    let first_line = raw
        .lines()
        .map(|l| l.trim().trim_matches(&['"', '\'', '`'][..]))
        .find(|l| !l.is_empty())?;

    let mut line = first_line.to_string();
    if line.to_ascii_lowercase().starts_with("sixm://") {
        let rest = line[7..].trim_matches('/');
        let segs: Vec<&str> = rest.split('/').collect();
        if segs.len() >= 3 && segs[0].eq_ignore_ascii_case("join") && is_hex64(segs[2]) {
            return Some(format!(
                "join {} {}",
                segs[1],
                segs[2].to_ascii_lowercase()
            ));
        }
        if segs.len() >= 2
            && segs[0].eq_ignore_ascii_case("connect")
            && !segs[1].trim().is_empty()
        {
            return Some(format!("connect {}", segs[1]));
        }
    }

    if let Some(stripped) = line.strip_prefix('/') {
        line = stripped.trim_start().to_string();
    }

    let parts: Vec<&str> = line.split_whitespace().collect();
    match parts.as_slice() {
        [cmd, id] if cmd.eq_ignore_ascii_case("join") && id.parse::<i64>().is_ok() => {
            Some(format!("join {id}"))
        }
        [cmd, addr, fp] if cmd.eq_ignore_ascii_case("join") && is_hex64(fp) => {
            Some(format!("join {addr} {}", fp.to_ascii_lowercase()))
        }
        [cmd, addr] if cmd.eq_ignore_ascii_case("connect") && !addr.trim().is_empty() => {
            Some(format!("connect {addr}"))
        }
        [addr, fp] if looks_like_endpoint(addr) && is_hex64(fp) => {
            Some(format!("join {addr} {}", fp.to_ascii_lowercase()))
        }
        [addr] if looks_like_endpoint(addr) => Some(format!("connect {addr}")),
        _ => None,
    }
}

/// Detect key conflicts between SixM hotkeys and LarpCity / game built-in bindings.
pub fn get_key_conflict_reason(settings: &SixmClientSettings) -> Option<String> {
    let checks = [
        ("选服键", settings.menu_key.as_str()),
        ("控制台键", settings.console_key.as_str()),
        ("搭车键", settings.ride_key.as_str()),
    ];
    let mut issues = Vec::new();
    for (label, raw) in checks {
        let u = raw.trim().to_ascii_uppercase();
        match u.as_str() {
            "F8" => issues.push(format!("{label}(F8) 与 LarpCity 车辆视角回正热键冲突")),
            "F9" | "F10" => issues.push(format!("{label}({u}) 与 LarpCity F9/F10 内置菜单冲突")),
            "F12" => issues.push(format!("{label}(F12) 接近 Alt+F12 性能浮窗热键")),
            "H" => issues.push(format!("{label}(H) 与游戏车灯/喇叭按键冲突")),
            _ => {}
        }
    }
    if issues.is_empty() {
        None
    } else {
        Some(issues.join("；"))
    }
}

/// Run offline deterministic self-checks for `sixm.rs`.
pub fn run_sixm_self_check() -> bool {
    if compare_sixm_tags("p11.31", "p11.30") != std::cmp::Ordering::Greater {
        return false;
    }
    if compare_sixm_tags("p12.0", "p11.99") != std::cmp::Ordering::Greater {
        return false;
    }
    if parse_port_from_bind("0.0.0.0:30121", 30120) != 30121 {
        return false;
    }

    let tmp = std::env::temp_dir().join(format!(
        "sixm-selftest-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));

    let ok = (|| -> bool {
        let mgr = SixMManager::new(&tmp);
        if fs::create_dir_all(mgr.server_dir()).is_err() {
            return false;
        }
        let sample_toml = "bind = \"0.0.0.0:30120\"\r\n[list]\r\nenabled = false\r\n# public = \"\"\r\n[other]\r\nx = 1\r\n";
        if fs::write(mgr.server_toml(), sample_toml.as_bytes()).is_err() {
            return false;
        }
        let mut sc = mgr.load_server_config();
        sc.public_listing = true;
        sc.list_name = "TestRoom".to_string();
        sc.public_addr = "test.example.com:30120".to_string();
        sc.list_url = "https://custom.example.com".to_string();
        sc.players_max = 64;
        if mgr.save_server_config(&sc).is_err() {
            return false;
        }

        let reloaded = mgr.load_server_config();
        if !(reloaded.public_listing
            && reloaded.list_name == "TestRoom"
            && reloaded.public_addr == "test.example.com:30120"
            && reloaded.list_url == "https://custom.example.com"
            && reloaded.players_max == 64)
        {
            return false;
        }

        let saved_raw = fs::read_to_string(mgr.server_toml()).unwrap_or_default();
        if !saved_raw.contains("[other]\r\nx = 1") {
            return false;
        }

        let fp = "a".repeat(64);
        if normalize_room_join_command(&format!("192.168.1.10:30120 {fp}"))
            != Some(format!("join 192.168.1.10:30120 {fp}"))
        {
            return false;
        }
        if normalize_room_join_command("192.168.1.10:30120")
            != Some("connect 192.168.1.10:30120".to_string())
        {
            return false;
        }
        if normalize_room_join_command("[240e::1]:30120")
            != Some("connect [240e::1]:30120".to_string())
        {
            return false;
        }
        if normalize_room_join_command(&format!("sixm://join/host.gg:30120/{fp}"))
            != Some(format!("join host.gg:30120 {fp}"))
        {
            return false;
        }

        let clean_keys = SixmClientSettings {
            menu_key: "INSERT".into(),
            console_key: "HOME".into(),
            ride_key: "K".into(),
            ..Default::default()
        };
        let conflict_keys = SixmClientSettings {
            console_key: "F8".into(),
            ..clean_keys
        };
        get_key_conflict_reason(&SixmClientSettings::default()).is_none()
            && get_key_conflict_reason(&conflict_keys).is_some()
    })();

    let _ = fs::remove_dir_all(&tmp);
    ok
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn looks_like_endpoint(s: &str) -> bool {
    if s.starts_with('[') {
        if let Some(idx) = s.rfind("]:")
            && idx > 1
        {
            return s[idx + 2..].parse::<u16>().is_ok_and(|p| p > 0);
        }
        return false;
    }
    if let Some((host, port_s)) = s.rsplit_once(':')
        && !s.contains('/')
        && !host.contains(':')
    {
        return port_s.parse::<u16>().is_ok_and(|p| p > 0);
    }
    s.parse::<std::net::IpAddr>().is_ok()
}

fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_quotes = false;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_quotes = !in_quotes;
        } else if b == b'#' && !in_quotes {
            return &line[..i];
        }
    }
    line
}

fn unquote_toml(val: &str) -> String {
    if val.len() >= 2
        && ((val.starts_with('"') && val.ends_with('"'))
            || (val.starts_with('\'') && val.ends_with('\'')))
    {
        val[1..val.len() - 1].to_string()
    } else {
        val.to_string()
    }
}

fn quote_toml(val: &str) -> String {
    let escaped = val.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn normalize_proxy_scheme(raw: &str) -> String {
    let t = raw.trim();
    if t.contains("://") {
        t.to_string()
    } else {
        format!("http://{t}")
    }
}

fn read_windows_inet_proxy() -> (u32, String) {
    let subkey: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_READ,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return (0, String::new());
    }

    let enabled = read_reg_dword(hkey, "ProxyEnable").unwrap_or(0);
    let mut server = read_reg_sz(hkey, "ProxyServer").unwrap_or_default();
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if server.contains('=') {
        let parts: Vec<&str> = server.split(';').collect();
        let hit = parts
            .iter()
            .find(|p| p.to_ascii_lowercase().starts_with("https="))
            .or_else(|| {
                parts
                    .iter()
                    .find(|p| p.to_ascii_lowercase().starts_with("http="))
            });
        if let Some(h) = hit
            && let Some((_, addr)) = h.split_once('=')
        {
            server = addr.trim().to_string();
        }
    }
    (enabled, server)
}

fn read_reg_dword(hkey: HKEY, name: &str) -> Option<u32> {
    let wname: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut val_type = REG_VALUE_TYPE::default();
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wname.as_ptr()),
            None,
            Some(&mut val_type),
            Some((&mut data as *mut u32).cast::<u8>()),
            Some(&mut size),
        )
    };
    if rc == ERROR_SUCCESS && val_type == REG_DWORD {
        Some(data)
    } else {
        None
    }
}

fn read_reg_sz(hkey: HKEY, name: &str) -> Option<String> {
    let wname: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut val_type = REG_VALUE_TYPE::default();
    let mut size: u32 = 0;
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wname.as_ptr()),
            None,
            Some(&mut val_type),
            None,
            Some(&mut size),
        )
    };
    if rc != ERROR_SUCCESS || size == 0 || val_type != REG_SZ {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let rc2 = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(wname.as_ptr()),
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
    };
    if rc2 != ERROR_SUCCESS {
        return None;
    }
    let u16s: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&w| w != 0)
        .collect();
    Some(String::from_utf16_lossy(&u16s).trim().to_string())
}

fn is_proxy_endpoint_alive(endpoint: &str) -> bool {
    let clean = endpoint
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/');
    let Ok(addr) = clean.parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

fn is_valid_zip_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() < 1024 {
        return false;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut hdr = [0u8; 2];
    f.read_exact(&mut hdr).is_ok() && hdr == [0x50, 0x4B]
}

fn extract_zip_to_dir(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = File::open(zip_path).map_err(|e| format!("打开压缩包失败: {e}"))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("解析 ZIP 失败: {e}"))?;
    archive
        .extract(dest_dir)
        .map_err(|e| format!("解压 ZIP 失败: {e}"))
}

fn find_file_recursive(root: &Path, target_name: &str) -> Option<PathBuf> {
    for entry in WalkDir::new(root).into_iter().flatten() {
        if entry.file_type().is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(target_name))
        {
            return Some(entry.path().to_path_buf());
        }
    }
    None
}

fn copy_dir_overwrite(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("创建目录失败: {e}"))?;
    for entry in fs::read_dir(src).map_err(|e| format!("读取目录失败: {e}"))? {
        let entry = entry.map_err(|e| format!("遍历目录项失败: {e}"))?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_overwrite(&path, &target)?;
        } else {
            fs::copy(&path, &target).map_err(|e| format!("复制文件失败: {e}"))?;
        }
    }
    Ok(())
}

fn copy_server_preserving_user_data(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("创建目录失败: {e}"))?;
    for entry in fs::read_dir(src).map_err(|e| format!("读取目录失败: {e}"))? {
        let entry = entry.map_err(|e| format!("遍历目录项失败: {e}"))?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let target = dst.join(&name);

        if path.is_dir() {
            if name_str.eq_ignore_ascii_case("resources") {
                copy_resources_preserving_stores(&path, &target)?;
            } else {
                copy_dir_overwrite(&path, &target)?;
            }
        } else {
            let lower = name_str.to_ascii_lowercase();
            let preserve = lower == "server.toml"
                || lower == "admins.txt"
                || lower.ends_with(".key")
                || lower.ends_with(".cert");
            if preserve && target.exists() {
                continue;
            }
            fs::copy(&path, &target).map_err(|e| format!("复制私服文件失败: {e}"))?;
        }
    }
    Ok(())
}

fn copy_resources_preserving_stores(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("创建 resources 目录失败: {e}"))?;
    for entry in fs::read_dir(src).map_err(|e| format!("读取 resources 目录失败: {e}"))? {
        let entry = entry.map_err(|e| format!("遍历 resources 失败: {e}"))?;
        let path = entry.path();
        let name = entry.file_name();
        let target = dst.join(&name);
        if path.is_dir() {
            copy_resources_preserving_stores(&path, &target)?;
        } else if !(name.to_string_lossy().eq_ignore_ascii_case("store.json") && target.exists()) {
            fs::copy(&path, &target).map_err(|e| format!("复制资源文件失败: {e}"))?;
        }
    }
    Ok(())
}

fn is_process_running(image_name: &str) -> bool {
    let filter = format!("IMAGENAME eq {image_name}");
    let Ok(output) = Command::new("tasklist.exe")
        .args(["/FI", &filter, "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    text.contains(&image_name.to_ascii_lowercase())
}

fn summarize_lines(raw: &str) -> String {
    let ws = Regex::new(r"\s+").expect("valid ws regex");
    raw.lines()
        .map(|l| ws.replace_all(l, " ").trim().to_string())
        .filter(|l| !l.is_empty())
        .take(16)
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn extract_release_notes(html: &str) -> String {
    let body_re = Regex::new(r#"(?s)data-test-selector="body-content"[^>]*>(.*?)</div>\s*</div>"#)
        .expect("valid body regex");
    let md_re =
        Regex::new(r#"(?s)class="markdown-body[^"]*">(.*?)</div>"#).expect("valid md regex");
    let raw = body_re
        .captures(html)
        .or_else(|| md_re.captures(html))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .unwrap_or("");
    if raw.is_empty() {
        return String::new();
    }
    let br_re = Regex::new(r"(?i)<br\s*/?>").expect("valid br regex");
    let block_re = Regex::new(r"(?i)</(p|li|h[1-6]|tr|div)>").expect("valid block regex");
    let tag_re = Regex::new(r"<[^>]+>").expect("valid html tag regex");

    let s1 = br_re.replace_all(raw, "\n");
    let s2 = block_re.replace_all(&s1, "\n");
    let s3 = tag_re.replace_all(&s2, "");
    let decoded = html_decode_basic(&s3);
    summarize_lines(&decoded)
}

fn html_decode_basic(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn percent_encode_segment(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_check_passes() {
        assert!(run_sixm_self_check());
    }

    #[test]
    fn passguard_resource_sync_and_cleanup_works() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("larp_passguard_{nonce}"));
        let mgr = SixMManager::new(&tmp);

        assert!(mgr.sync_room_password_resource(r#"a"b\c123"#).unwrap());
        let res_dir = tmp.join("sixm-server").join("resources").join("passguard");
        assert!(res_dir.join("resource.toml").is_file());
        let lua = fs::read_to_string(res_dir.join("server.luau")).unwrap();
        assert!(lua.contains(r#"local ROOM_PASSWORD = "a\"b\\c123""#));
        assert!(lua.contains(r#"register_command("pass""#));

        assert!(!mgr.sync_room_password_resource("   ").unwrap());
        assert!(!res_dir.exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sixm_client_detection_supports_flat_nested_and_bin_mods_layouts() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("larp_sixm_layouts_{nonce}"));

        // 1. Flat mods layout (sixm-mod-p11.117)
        let r1 = tmp.join("flat");
        fs::create_dir_all(r1.join("mods")).unwrap();
        fs::write(r1.join("mods").join("sixm_host.dll"), b"h").unwrap();
        fs::write(r1.join("mods").join("sixm.dll"), b"c").unwrap();
        let m1 = SixMManager::new(&r1);
        assert!(m1.is_client_installed());
        assert_ne!(m1.read_installed_client_tag(), "未安装");

        // 2. Nested mods layout (legacy/CN)
        let r2 = tmp.join("nested");
        fs::create_dir_all(r2.join("mods").join("sixm")).unwrap();
        fs::write(r2.join("mods").join("sixm_host.dll"), b"h").unwrap();
        fs::write(r2.join("mods").join("sixm").join("sixm.dll"), b"c").unwrap();
        let m2 = SixMManager::new(&r2);
        assert!(m2.is_client_installed());

        // 3. Official bin\mods flat layout
        let r3 = tmp.join("bin_mods");
        fs::create_dir_all(r3.join("bin").join("mods")).unwrap();
        fs::write(r3.join("bin").join("mods").join("sixm_host.dll"), b"h").unwrap();
        fs::write(r3.join("bin").join("mods").join("sixm.dll"), b"c").unwrap();
        let m3 = SixMManager::new(&r3);
        assert!(m3.is_client_installed());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn playerlist_and_cn_resources_sync_and_snapshot_read_work() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("larp_playerlist_cn_{nonce}"));
        let peds_dir = tmp.join("sixm-server").join("resources").join("peds");
        fs::create_dir_all(&peds_dir).unwrap();
        fs::write(
            peds_dir.join("client.luau"),
            "label = \"Vehicles\"\nEnter pick  Bksp back  F3 close\n",
        )
        .unwrap();

        let mgr = SixMManager::new(&tmp);
        mgr.sync_cn_server_resources().unwrap();

        let chat_dir = tmp.join("sixm-server").join("resources").join("chat");
        assert!(chat_dir.join("resource.toml").is_file());
        assert!(chat_dir.join("server.luau").is_file());
        let chat_cli = fs::read_to_string(chat_dir.join("client.luau")).unwrap();
        assert!(chat_cli.contains("联机聊天"));

        let pl_dir = tmp.join("sixm-server").join("resources").join("playerlist");
        assert!(pl_dir.join("resource.toml").is_file());
        assert!(pl_dir.join("server.luau").is_file());
        let pl_cli = fs::read_to_string(pl_dir.join("client.luau")).unwrap();
        assert!(pl_cli.contains(r#"input.pressed("end")"#));
        assert!(pl_cli.contains(r#"ui.show("hud""#));
        assert!(pl_cli.contains("playerlist:ping"));
        assert!(pl_cli.contains(r#"register_command("net""#));

        let peds_cli = fs::read_to_string(peds_dir.join("client.luau")).unwrap();
        assert!(peds_cli.contains("载具列表"));
        assert!(peds_cli.contains("F3关闭"));

        fs::write(
            pl_dir.join("store.json"),
            r#"{"online":[{"id":2,"name":"好友B","zone":0,"x":10.5,"y":20.0,"z":5.0,"ping":145,"jitter":12,"loss":2},{"id":1,"name":"房主A","zone":1}]}"#,
        )
        .unwrap();
        let snap = mgr.read_online_players_snapshot();
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].id, 1);
        assert_eq!(snap[0].name, "房主A");
        assert_eq!(snap[0].zone, 1);
        assert_eq!(snap[1].id, 2);
        assert_eq!(snap[1].x, Some(10.5));
        assert_eq!(snap[1].ping, Some(145));
        assert_eq!(snap[1].loss, Some(2));

        let _ = fs::remove_dir_all(&tmp);
    }
}
