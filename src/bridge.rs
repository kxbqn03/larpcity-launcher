use crate::sixm::{DEFAULT_LIST_SITE, build_http_agent, parse_port_from_bind};
use crate::types::{RoomEntry, SixmServerConfig};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_BRIDGE_HTTP_PORT: u16 = 30129;
pub const LAN_BEACON_PORT: u16 = 30121;
const SIXM_PROTO_VERSION: u32 = 11;
const LAN_TTL: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SixmFavoriteServer {
    pub name: String,
    #[serde(alias = "address")]
    pub addr: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub story: bool,
    #[serde(default = "default_fav_desc")]
    pub description: String,
}

fn default_fav_desc() -> String {
    "收藏房间".to_string()
}

#[derive(Debug, Clone)]
struct LocalServerEntry {
    name: String,
    description: String,
    tags: Vec<String>,
    join_address: String,
    port: u16,
    max_players: u32,
    players: Vec<String>,
    fingerprint: String,
    version: u32,
    story: bool,
    last_seen: Instant,
}

struct BridgeState {
    favorites: Vec<SixmFavoriteServer>,
    lan_discovered: HashMap<String, LocalServerEntry>,
    remote_cached: Vec<LocalServerEntry>,
    local_private_server: Option<LocalServerEntry>,
    last_remote_status: String,
    remote_ok: bool,
}

/// Loopback HTTP server (`http://127.0.0.1:30129`) + LAN UDP beacon aggregator for zero-VPN SixM discovery.
pub struct SixMLocalBridge {
    larp_root: PathBuf,
    favorites_path: PathBuf,
    legacy_favorites_path: PathBuf,
    state: Arc<Mutex<BridgeState>>,
    port: Arc<AtomicU16>,
    running: Arc<AtomicBool>,
}

impl SixMLocalBridge {
    pub fn new(larp_root: &Path) -> Self {
        let root = larp_root.to_path_buf();
        let favorites_path = root.join("bridge-favorites.json");
        let legacy_favorites_path = root.join("sixm-favorites.json");
        let bridge = Self {
            larp_root: root,
            favorites_path,
            legacy_favorites_path,
            state: Arc::new(Mutex::new(BridgeState {
                favorites: Vec::new(),
                lan_discovered: HashMap::new(),
                remote_cached: Vec::new(),
                local_private_server: None,
                last_remote_status: "尚未同步官方公网".to_string(),
                remote_ok: false,
            })),
            port: Arc::new(AtomicU16::new(0)),
            running: Arc::new(AtomicBool::new(false)),
        };
        bridge.load_favorites();
        bridge
    }

    pub fn port(&self) -> u16 {
        let p = self.port.load(Ordering::Relaxed);
        if p > 0 { p } else { DEFAULT_BRIDGE_HTTP_PORT }
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port())
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn remote_status(&self) -> (bool, String) {
        self.state
            .lock()
            .map(|s| (s.remote_ok, s.last_remote_status.clone()))
            .unwrap_or((false, "状态不可用".to_string()))
    }

    /// Start the non-blocking loopback TCP/HTTP server and UDP LAN discovery listener.
    pub fn start(&self) -> bool {
        if self.running.load(Ordering::SeqCst) {
            return true;
        }

        let mut bound: Option<(TcpListener, u16)> = None;
        for p in DEFAULT_BRIDGE_HTTP_PORT..=(DEFAULT_BRIDGE_HTTP_PORT + 6) {
            if let Ok(listener) = TcpListener::bind(("127.0.0.1", p))
                && listener.set_nonblocking(true).is_ok()
            {
                bound = Some((listener, p));
                break;
            }
        }

        let Some((listener, chosen_port)) = bound else {
            return false;
        };

        self.port.store(chosen_port, Ordering::SeqCst);
        self.running.store(true, Ordering::SeqCst);

        let http_running = Arc::clone(&self.running);
        let http_state = Arc::clone(&self.state);
        let _ = std::thread::Builder::new()
            .name("sixm-bridge-http".to_string())
            .spawn(move || accept_http_loop(listener, http_running, http_state));

        self.start_lan_discovery();
        true
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    fn start_lan_discovery(&self) {
        let Ok(udp) = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], LAN_BEACON_PORT))) else {
            return;
        };
        let _ = udp.set_broadcast(true);
        let _ = udp.set_nonblocking(true);

        let udp_running = Arc::clone(&self.running);
        let udp_state = Arc::clone(&self.state);
        let _ = std::thread::Builder::new()
            .name("sixm-bridge-udp".to_string())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                while udp_running.load(Ordering::Relaxed) {
                    match udp.recv_from(&mut buf) {
                        Ok((n, src)) => {
                            if let Ok(text) = std::str::from_utf8(&buf[..n])
                                && let Ok(root) = serde_json::from_str::<Value>(text)
                                && root.get("sixm_lan").is_some()
                            {
                                let name = root
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("局域网房间");
                                let port = root
                                    .get("port")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(30120)
                                    .clamp(1, 65535) as u16;
                                let max_p = root
                                    .get("max_players")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(32)
                                    .clamp(1, 128) as u32;
                                let fp = root
                                    .get("fingerprint")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let story = root
                                    .get("story")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);

                                let join_addr = format!("{}:{}", src.ip(), port);
                                let entry = LocalServerEntry {
                                    name: if story {
                                        format!("{name} [局域网直连] (story mode)")
                                    } else {
                                        format!("{name} [局域网直连]")
                                    },
                                    description: "免VPN 局域网/虚拟组网自动发现".to_string(),
                                    tags: vec!["lan".to_string(), "cn".to_string()],
                                    join_address: join_addr.clone(),
                                    port,
                                    max_players: max_p,
                                    players: Vec::new(),
                                    fingerprint: fp,
                                    version: SIXM_PROTO_VERSION,
                                    story,
                                    last_seen: Instant::now(),
                                };
                                if let Ok(mut guard) = udp_state.lock() {
                                    guard
                                        .lan_discovered
                                        .insert(join_addr.to_ascii_lowercase(), entry);
                                }
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(120));
                        }
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(300));
                        }
                    }
                }
            });
    }

    pub fn broadcast_lan_presence_once(
        &self,
        cfg: &SixmServerConfig,
        fingerprint: &str,
        lan_ip: &str,
    ) {
        let port = parse_port_from_bind(&cfg.bind, 30120);
        let name = if cfg.list_name.trim().is_empty() {
            "LarpCity 私服"
        } else {
            cfg.list_name.trim()
        };
        let payload = json!({
            "sixm_lan": 1,
            "name": name,
            "port": port,
            "max_players": cfg.players_max.clamp(1, 128),
            "fingerprint": fingerprint,
            "story": false,
            "lan_ip": lan_ip,
        })
        .to_string();

        let parsed_lan = lan_ip.trim().parse::<std::net::Ipv4Addr>().ok().filter(|ip| is_valid_lan_ipv4(*ip));
        let sock_res = if let Some(v4) = parsed_lan {
            UdpSocket::bind((v4, 0)).or_else(|_| UdpSocket::bind("0.0.0.0:0"))
        } else {
            UdpSocket::bind("0.0.0.0:0")
        };

        if let Ok(sock) = sock_res {
            let _ = sock.set_broadcast(true);
            let _ = sock.send_to(
                payload.as_bytes(),
                SocketAddr::from(([255, 255, 255, 255], LAN_BEACON_PORT)),
            );
            if let Some(v4) = parsed_lan {
                let o = v4.octets();
                let _ = sock.send_to(
                    payload.as_bytes(),
                    SocketAddr::from(([o[0], o[1], o[2], 255], LAN_BEACON_PORT)),
                );
            }
        }
    }

    pub fn update_local_server(
        &self,
        running: bool,
        cfg: &SixmServerConfig,
        fingerprint: &str,
        lan_ip: &str,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            if !running {
                guard.local_private_server = None;
            } else {
                let port = parse_port_from_bind(&cfg.bind, 30120);
                let base_name = if cfg.list_name.trim().is_empty() {
                    "LarpCity 本地私服"
                } else {
                    cfg.list_name.trim()
                };
                let addr = if cfg.public_addr.trim().is_empty() {
                    format!("{lan_ip}:{port}")
                } else {
                    cfg.public_addr.trim().to_string()
                };
                let desc = if cfg.public_addr.trim().is_empty() {
                    format!("局域网: {lan_ip}:{port} (尚未绑定公网地址)")
                } else {
                    format!("公网: {} | 局域网: {lan_ip}:{port}", cfg.public_addr.trim())
                };
                guard.local_private_server = Some(LocalServerEntry {
                    name: format!("{base_name} [本机私服]"),
                    description: desc,
                    tags: vec!["local".to_string(), "cn".to_string()],
                    join_address: addr,
                    port,
                    max_players: cfg.players_max.clamp(1, 128),
                    players: Vec::new(),
                    fingerprint: fingerprint.to_string(),
                    version: SIXM_PROTO_VERSION,
                    story: false,
                    last_seen: Instant::now(),
                });
            }
        }

        if running {
            self.broadcast_lan_presence_once(cfg, fingerprint, lan_ip);
        }
    }

    pub fn load_favorites(&self) -> Vec<SixmFavoriteServer> {
        let mut loaded = Vec::new();
        let read_path = if self.favorites_path.is_file() {
            Some(&self.favorites_path)
        } else if self.legacy_favorites_path.is_file() {
            Some(&self.legacy_favorites_path)
        } else {
            None
        };

        if let Some(p) = read_path
            && let Ok(raw) = fs::read_to_string(p)
            && let Ok(items) = serde_json::from_str::<Vec<SixmFavoriteServer>>(&raw)
        {
            loaded = items;
        }

        if let Ok(mut guard) = self.state.lock() {
            guard.favorites = loaded.clone();
        }
        loaded
    }

    pub fn save_favorite(&self, mut fav: SixmFavoriteServer) {
        let addr = fav.addr.trim().to_string();
        if addr.is_empty() {
            return;
        }
        fav.addr = addr.clone();

        if let Ok(mut guard) = self.state.lock() {
            let existing = guard
                .favorites
                .iter()
                .find(|f| f.addr.eq_ignore_ascii_case(&addr))
                .cloned();
            if fav.name.trim().is_empty() {
                fav.name = existing
                    .as_ref()
                    .map(|e| e.name.clone())
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| format!("好友房间 ({addr})"));
            } else if fav.name.starts_with("直连房间 (") || fav.name.starts_with("好友房间 (") {
                if let Some(ref ex) = existing
                    && !ex.name.trim().is_empty()
                    && !ex.name.starts_with("直连房间 (")
                    && !ex.name.starts_with("好友房间 (")
                {
                    fav.name = ex.name.clone();
                }
            }
            if fav.fingerprint.trim().is_empty()
                && let Some(ref ex) = existing
                && !ex.fingerprint.trim().is_empty()
            {
                fav.fingerprint = ex.fingerprint.clone();
            }
            guard
                .favorites
                .retain(|f| !f.addr.eq_ignore_ascii_case(&addr));
            guard.favorites.insert(0, fav);
            let _ = self.persist_favorites_locked(&guard.favorites);
        }
    }

    pub fn remove_favorite(&self, addr: &str) -> bool {
        let Ok(mut guard) = self.state.lock() else {
            return false;
        };
        let before = guard.favorites.len();
        guard
            .favorites
            .retain(|f| !f.addr.eq_ignore_ascii_case(addr.trim()));
        let removed = guard.favorites.len() < before;
        if removed {
            let _ = self.persist_favorites_locked(&guard.favorites);
        }
        removed
    }

    fn persist_favorites_locked(&self, favs: &[SixmFavoriteServer]) -> Result<(), String> {
        fs::create_dir_all(&self.larp_root)
            .map_err(|e| format!("创建收藏目录失败: {e}"))?;
        let json = serde_json::to_string_pretty(favs)
            .map_err(|e| format!("序列化收藏列表失败: {e}"))?;
        fs::write(&self.favorites_path, json.as_bytes())
            .map_err(|e| format!("写入 bridge-favorites.json 失败: {e}"))
    }

    pub fn refresh_remote_cache(
        &self,
        upstream_site_url: &str,
        proxy: Option<&str>,
    ) -> Result<usize, String> {
        let mut base = if upstream_site_url.trim().is_empty() {
            DEFAULT_LIST_SITE.to_string()
        } else {
            upstream_site_url.trim().trim_end_matches('/').to_string()
        };
        let lower = base.to_ascii_lowercase();
        if lower.starts_with("http://127.0.0.1") || lower.starts_with("http://localhost") {
            base = DEFAULT_LIST_SITE.to_string();
        }
        let api_url = format!("{base}/api/servers");

        let fetch_res: Result<Vec<LocalServerEntry>, String> = (|| {
            let agent = build_http_agent(proxy, Duration::from_secs(12))?;
            let mut resp = agent
                .get(&api_url)
                .call()
                .map_err(|e| format!("请求公网列表失败: {e}"))?;
            let body = resp
                .body_mut()
                .read_to_string()
                .map_err(|e| format!("读取公网列表失败: {e}"))?;
            parse_remote_server_list(&body)
        })();

        match fetch_res {
            Ok(converted) => {
                let count = converted.len();
                if let Ok(mut guard) = self.state.lock() {
                    guard.remote_cached = converted;
                    guard.remote_ok = true;
                    guard.last_remote_status = format!(
                        "已同步公网 {count} 台（无代理时自动使用本地/局域网列表）"
                    );
                }
                Ok(count)
            }
            Err(err) => {
                if let Ok(mut guard) = self.state.lock() {
                    guard.remote_ok = false;
                    guard.last_remote_status =
                        format!("公网未连接（已启用免VPN本地/局域网列表：{err}）");
                }
                Err(err)
            }
        }
    }

    pub fn list_rooms(&self) -> Vec<RoomEntry> {
        let merged = self.build_merged_entries();
        merged
            .into_iter()
            .map(|e| {
                let mode = if e.story { "故事模式" } else { "自由漫游" };
                let cap = format!("{}/{}人", e.players.len(), e.max_players);
                let desc = if e.description.trim().is_empty() {
                    String::new()
                } else {
                    format!(" · {}", e.description.trim())
                };
                let join_cmd = if e.fingerprint.trim().is_empty() {
                    format!("connect {}", e.join_address)
                } else {
                    format!("join {} {}", e.join_address, e.fingerprint)
                };
                RoomEntry {
                    name: e.name,
                    addr: e.join_address,
                    meta: format!("[{cap} · {mode}]{desc}"),
                    join_cmd,
                }
            })
            .collect()
    }

    pub fn build_servers_json(&self) -> String {
        build_servers_json_from_state(&self.state)
    }

    fn build_merged_entries(&self) -> Vec<LocalServerEntry> {
        build_merged_entries_from_state(&self.state)
    }

    pub fn get_primary_lan_ipv4() -> String {
        get_primary_lan_ipv4()
    }

    pub fn get_public_ipv6_address() -> Option<String> {
        get_public_ipv6_address()
    }
}

impl Drop for SixMLocalBridge {
    fn drop(&mut self) {
        self.stop();
    }
}

fn build_merged_entries_from_state(state: &Arc<Mutex<BridgeState>>) -> Vec<LocalServerEntry> {
    let mut list = Vec::new();
    let mut seen_join: HashSet<String> = HashSet::new();

    let Ok(mut guard) = state.lock() else {
        return list;
    };

    if let Some(ref local) = guard.local_private_server
        && seen_join.insert(local.join_address.to_ascii_lowercase())
    {
        list.push(local.clone());
    }

    for fav in &guard.favorites {
        if !seen_join.insert(fav.addr.to_ascii_lowercase()) {
            continue;
        }
        list.push(LocalServerEntry {
            name: if fav.story {
                format!("{} [收藏] (story mode)", fav.name)
            } else {
                format!("{} [收藏]", fav.name)
            },
            description: fav.description.clone(),
            tags: vec!["fav".to_string(), "cn".to_string()],
            join_address: fav.addr.clone(),
            port: parse_port_from_bind(&fav.addr, 30120),
            max_players: 32,
            players: Vec::new(),
            fingerprint: fav.fingerprint.clone(),
            version: SIXM_PROTO_VERSION,
            story: fav.story,
            last_seen: Instant::now(),
        });
    }

    let now = Instant::now();
    guard
        .lan_discovered
        .retain(|_, v| now.duration_since(v.last_seen) <= LAN_TTL);
    for entry in guard.lan_discovered.values() {
        if seen_join.insert(entry.join_address.to_ascii_lowercase()) {
            list.push(entry.clone());
        }
    }

    for entry in &guard.remote_cached {
        if seen_join.insert(entry.join_address.to_ascii_lowercase()) {
            list.push(entry.clone());
        }
    }

    list
}

fn build_servers_json_from_state(state: &Arc<Mutex<BridgeState>>) -> String {
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let merged = build_merged_entries_from_state(state);
    let servers: Vec<Value> = merged
        .into_iter()
        .map(|s| {
            let host_only = split_host_from_join(&s.join_address);
            let key = stable_key_hex(&format!("{}|{}", s.join_address, s.name));
            json!({
                "name": s.name,
                "description": s.description,
                "tags": s.tags,
                "address": host_only,
                "port": s.port,
                "players": s.players,
                "max_players": s.max_players,
                "fingerprint": s.fingerprint,
                "version": s.version,
                "key": key,
                "join": s.join_address,
                "seen": now_unix,
            })
        })
        .collect();
    json!({ "servers": servers }).to_string()
}

fn split_host_from_join(join_addr: &str) -> &str {
    if join_addr.starts_with('[')
        && let Some(idx) = join_addr.rfind("]:")
    {
        return &join_addr[..idx + 1];
    }
    if let Some((host, _)) = join_addr.rsplit_once(':') {
        host
    } else {
        join_addr
    }
}

fn stable_key_hex(seed: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn accept_http_loop(
    listener: TcpListener,
    running: Arc<AtomicBool>,
    state: Arc<Mutex<BridgeState>>,
) {
    while running.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let st = Arc::clone(&state);
                std::thread::spawn(move || handle_http_client(stream, st));
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn handle_http_client(mut stream: TcpStream, state: Arc<Mutex<BridgeState>>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let mut buf = [0u8; 4096];
    let Ok(n) = stream.read(&mut buf) else {
        return;
    };
    if n == 0 {
        return;
    }

    let req_text = String::from_utf8_lossy(&buf[..n]);
    let first_line = req_text.lines().next().unwrap_or("").trim();
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let path = parts.next().unwrap_or("/");
    let path_lower = path.to_ascii_lowercase();

    let body = if path_lower.starts_with("/api/servers") {
        build_servers_json_from_state(&state)
    } else if method.eq_ignore_ascii_case("POST") && path_lower.starts_with("/api/heartbeat") {
        r#"{"ok":true,"bridge":"local"}"#.to_string()
    } else {
        r#"{"service":"LarpCity-SixM-Bridge","ok":true}"#.to_string()
    };

    let body_bytes = body.as_bytes();
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body_bytes.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body_bytes);
    let _ = stream.flush();
}

/// Parses normalized `join <addr> <fp>` or `connect <addr>` into `(addr, fp)` for auto-favoriting, skipping loopback targets.
pub fn parse_join_cmd_for_favorite(cmd: &str) -> Option<(String, String)> {
    let mut parts = cmd.split_whitespace();
    let verb = parts.next()?.to_ascii_lowercase();
    if verb != "join" && verb != "connect" {
        return None;
    }
    let addr = parts.next()?.trim().to_string();
    if addr.is_empty() {
        return None;
    }
    let host_low = split_host_from_join(&addr)
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    if host_low == "127.0.0.1" || host_low == "localhost" || host_low == "::1" || host_low == "0.0.0.0" {
        return None;
    }
    let fp = parts.next().unwrap_or("").trim().to_string();
    Some((addr, fp))
}

/// Rejects loopback, APIPA (169.254.0.0/16), unspecified, and Clash/Mihomo TUN fake-IP (198.18.0.0/15).
pub fn is_valid_lan_ipv4(ip: std::net::Ipv4Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || ip.is_multicast() {
        return false;
    }
    let o = ip.octets();
    // 198.18.0.0/15 is reserved for benchmarking / Clash fake-IP TUN adapters
    !(o[0] == 198 && (o[1] == 18 || o[1] == 19))
}

/// Determine primary outbound LAN IPv4 address via routing-table UDP connect (no packets sent).
pub fn get_primary_lan_ipv4() -> String {
    let probes = [
        "192.168.1.1:65530",
        "192.168.0.1:65530",
        "192.168.10.1:65530",
        "10.0.0.1:65530",
        "172.16.0.1:65530",
        "8.8.8.8:65530",
    ];
    for target in probes {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(target).is_ok()
            && let Ok(local) = sock.local_addr()
            && let IpAddr::V4(v4) = local.ip()
            && is_valid_lan_ipv4(v4)
        {
            return v4.to_string();
        }
    }
    "127.0.0.1".to_string()
}

fn parse_remote_server_list(body: &str) -> Result<Vec<LocalServerEntry>, String> {
    let doc: Value =
        serde_json::from_str(body).map_err(|e| format!("解析公网列表 JSON 失败: {e}"))?;

    let arr = if doc.is_array() {
        doc.as_array()
    } else {
        doc.get("servers").and_then(|v| v.as_array())
    };

    let mut out = Vec::new();
    if let Some(items) = arr {
        for el in items {
            let Some(obj) = el.as_object() else {
                continue;
            };
            let name = read_json_str(obj, "name")
                .or_else(|| read_json_str(obj, "title"))
                .unwrap_or_else(|| "Unnamed Server".to_string());
            let port = read_json_u32(obj, "port", 30120).clamp(1, 65535);
            let mut addr = read_json_str(obj, "join").unwrap_or_default();
            if addr.is_empty() {
                let raw_addr = read_json_str(obj, "address")
                    .or_else(|| read_json_str(obj, "addr"))
                    .or_else(|| read_json_str(obj, "endpoint"))
                    .unwrap_or_default();
                if !raw_addr.is_empty() {
                    addr = if raw_addr.contains(':') {
                        raw_addr
                    } else {
                        format!("{raw_addr}:{port}")
                    };
                }
            }
            if addr.is_empty() {
                let host = read_json_str(obj, "host")
                    .or_else(|| read_json_str(obj, "ip"))
                    .unwrap_or_default();
                if !host.is_empty() {
                    addr = format!("{host}:{port}");
                }
            }
            if addr.is_empty() {
                continue;
            }
            let players: Vec<String> = match obj.get("players") {
                Some(Value::Array(arr)) => arr
                    .iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect(),
                _ => {
                    let count = read_json_u32(obj, "players", read_json_u32(obj, "online", 0));
                    (1..=count).map(|i| format!("Player{i}")).collect()
                }
            };
            let max_players =
                read_json_u32(obj, "max_players", read_json_u32(obj, "maxPlayers", 32)).max(1);
            let fingerprint = read_json_str(obj, "fingerprint")
                .or_else(|| read_json_str(obj, "cert"))
                .or_else(|| read_json_str(obj, "sha256"))
                .unwrap_or_default();
            let story = read_json_bool(obj, "story");
            let desc = read_json_str(obj, "description").unwrap_or_default();

            out.push(LocalServerEntry {
                name,
                description: if desc.trim().is_empty() {
                    "官方公网列表".to_string()
                } else {
                    desc
                },
                tags: vec!["public".to_string()],
                port: parse_port_from_bind(&addr, port as u16),
                join_address: addr,
                max_players,
                players,
                fingerprint,
                version: SIXM_PROTO_VERSION,
                story,
                last_seen: Instant::now(),
            });
        }
    }
    Ok(out)
}

/// Determine public global unicast IPv6 address if IPv6 internet routing is available.
pub fn get_public_ipv6_address() -> Option<String> {
    let sock = UdpSocket::bind("[::]:0").ok()?;
    sock.connect("[2001:4860:4860::8888]:80").ok()?;
    let local = sock.local_addr().ok()?;
    if let IpAddr::V6(v6) = local.ip()
        && is_public_ipv6(v6)
    {
        return Some(v6.to_string());
    }
    None
}

fn is_public_ipv6(addr: Ipv6Addr) -> bool {
    if addr.is_loopback() || addr.is_unspecified() || addr.is_multicast() {
        return false;
    }
    let seg = addr.segments();
    let is_link_local = (seg[0] & 0xffc0) == 0xfe80;
    let is_site_local = (seg[0] & 0xffc0) == 0xfec0;
    let is_ula = (seg[0] & 0xfe00) == 0xfc00;
    let is_teredo = seg[0] == 0x2001 && seg[1] == 0x0000;
    !(is_link_local || is_site_local || is_ula || is_teredo)
}

fn read_json_str(obj: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

fn read_json_u32(obj: &serde_json::Map<String, Value>, key: &str, fallback: u32) -> u32 {
    match obj.get(key) {
        Some(Value::Number(n)) => n.as_u64().map(|v| v as u32).unwrap_or(fallback),
        Some(Value::String(s)) => s.trim().parse::<u32>().unwrap_or(fallback),
        _ => fallback,
    }
}

fn read_json_bool(obj: &serde_json::Map<String, Value>, key: &str) -> bool {
    match obj.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// Run offline deterministic self-checks for `bridge.rs`.
pub fn run_bridge_self_check() -> bool {
    let tmp = std::env::temp_dir().join(format!(
        "sixm-bridge-test-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    if fs::create_dir_all(&tmp).is_err() {
        return false;
    }

    let ok = (|| -> bool {
        let bridge = SixMLocalBridge::new(&tmp);
        if !bridge.start() {
            return false;
        }

        bridge.save_favorite(SixmFavoriteServer {
            name: "测试中文收藏房".to_string(),
            addr: "192.168.1.99:30120".to_string(),
            fingerprint: String::new(),
            story: false,
            description: "测试房间".to_string(),
        });

        let fav_file = tmp.join("bridge-favorites.json");
        if !fav_file.is_file() {
            return false;
        }

        bridge.update_local_server(
            true,
            &SixmServerConfig {
                bind: "0.0.0.0:30120".to_string(),
                list_name: "LarpCity测试私服".to_string(),
                players_max: 16,
                ..Default::default()
            },
            "",
            "192.168.1.50",
        );

        if bridge.list_rooms().len() < 2 {
            return false;
        }

        // Verify persistence across reload and removal
        let reloaded_favs = SixMLocalBridge::new(&tmp);
        if reloaded_favs.load_favorites().len() != 1 {
            return false;
        }
        if !reloaded_favs.remove_favorite("192.168.1.99:30120") {
            return false;
        }
        if !SixMLocalBridge::new(&tmp).load_favorites().is_empty() {
            return false;
        }

        let Ok(mut tcp) = TcpStream::connect(("127.0.0.1", bridge.port())) else {
            return false;
        };
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(3)));
        let req = b"GET /api/servers HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
        if tcp.write_all(req).is_err() {
            return false;
        }
        let mut raw = String::new();
        if tcp.read_to_string(&mut raw).is_err() {
            return false;
        }
        let Some((_, body)) = raw.split_once("\r\n\r\n") else {
            return false;
        };
        let Ok(doc) = serde_json::from_str::<Value>(body) else {
            return false;
        };
        let count = doc
            .get("servers")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        if count < 2 {
            return false;
        }
        if !(body.contains("LarpCity测试私服") && body.contains("测试中文收藏房")) {
            return false;
        }

        // Verify POST /api/heartbeat endpoint as well
        let Ok(mut hb_tcp) = TcpStream::connect(("127.0.0.1", bridge.port())) else {
            return false;
        };
        let _ = hb_tcp.set_read_timeout(Some(Duration::from_secs(3)));
        let hb_req = b"POST /api/heartbeat HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        if hb_tcp.write_all(hb_req).is_err() {
            return false;
        }
        let mut hb_raw = String::new();
        if hb_tcp.read_to_string(&mut hb_raw).is_err() {
            return false;
        }
        hb_raw.contains(r#""ok":true"#)
    })();

    let _ = fs::remove_dir_all(&tmp);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn self_check_passes() {
        assert!(run_bridge_self_check());
    }

    #[test]
    fn is_valid_lan_ipv4_rejects_clash_tun_and_apipa() {
        assert!(!is_valid_lan_ipv4(Ipv4Addr::new(198, 18, 0, 1)));
        assert!(!is_valid_lan_ipv4(Ipv4Addr::new(198, 19, 10, 5)));
        assert!(!is_valid_lan_ipv4(Ipv4Addr::new(169, 254, 1, 2)));
        assert!(!is_valid_lan_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(is_valid_lan_ipv4(Ipv4Addr::new(192, 168, 10, 104)));
        assert!(is_valid_lan_ipv4(Ipv4Addr::new(10, 0, 0, 5)));
    }

    #[test]
    fn parse_remote_server_json_handles_join_and_players_array() {
        let sample = r#"{
            "servers": [
                {
                    "name": "zzq测试",
                    "description": "",
                    "address": null,
                    "port": 30120,
                    "players": ["Alice", "Bob"],
                    "max_players": 32,
                    "fingerprint": "2036e6526776da95",
                    "join": "103.151.173.197:30120",
                    "story": false
                }
            ]
        }"#;
        let list = parse_remote_server_list(sample).expect("valid JSON");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].join_address, "103.151.173.197:30120");
        assert_eq!(list[0].players, vec!["Alice", "Bob"]);
        assert_eq!(list[0].fingerprint, "2036e6526776da95");
    }

    #[test]
    fn test_parse_join_cmd_for_favorite() {
        assert_eq!(
            parse_join_cmd_for_favorite("join lr-magnets.tun.ply.gg:59507 abc123"),
            Some(("lr-magnets.tun.ply.gg:59507".to_string(), "abc123".to_string()))
        );
        assert_eq!(
            parse_join_cmd_for_favorite("connect 147.185.221.220:59507"),
            Some(("147.185.221.220:59507".to_string(), String::new()))
        );
        assert_eq!(parse_join_cmd_for_favorite("connect 127.0.0.1:30120"), None);
        assert_eq!(parse_join_cmd_for_favorite("connect [::1]:30120"), None);
        assert_eq!(parse_join_cmd_for_favorite("invalid cmd"), None);
    }
}
