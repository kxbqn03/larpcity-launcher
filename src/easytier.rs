//! EasyTier 免费 P2P 组网（低延迟联机通道，与 Playit 公网穿透并存）。
//!
//! 双方均以 `--no-tun` 模式运行 `easytier-core`：无需管理员权限、无需安装虚拟网卡驱动。
//! - 房主：虚拟 IP 固定 `10.126.126.1`，本机 SixM 私服监听 `0.0.0.0:30120` 即可被组网内好友访问。
//! - 好友：通过 `--port-forward udp://127.0.0.1:30121/10.126.126.1:30120` 把房主私服映射到本机，
//!   游戏内直连 `127.0.0.1:30121`。
//!
//! 双方都连接同一组国内社区共享节点完成发现，随后自动 UDP/TCP 打洞建立 P2P 直连；
//! 打洞失败时由共享节点中转。

use crate::sixm::{download_asset_with_progress, get_string_with_github_mirror};
use crate::types::EventCallback;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const EASYTIER_VERSION: &str = "v2.6.4";
const EASYTIER_ZIP_URL: &str = "https://github.com/EasyTier/EasyTier/releases/download/v2.6.4/easytier-windows-x86_64-v2.6.4.zip";
const COMMUNITY_NODES_URL: &str = "https://astral.fan/server.json";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 国内社区共享节点（实测可连通）。双方使用同一组节点，保证能互相发现。
pub const DEFAULT_NODES: &[&str] = &[
    "tcp://ros.scpsl.com.cn:11010",
    "tcp://et.gbc.moe:11010",
    "tcp://easytier.weiai.org.cn:11010",
    "tcp://boi.de5.net:11010",
];

pub const HOST_VIRTUAL_IP: &str = "10.126.126.1";
pub const GAME_PORT: u16 = 30120;
pub const LOCAL_FORWARD_PORT: u16 = 30125;
const RPC_PORTAL: &str = "127.0.0.1:15899";
const HOST_LISTEN_PORT: u16 = 11610;
const JOIN_LISTEN_PORT: u16 = 11611;
const INVITE_PREFIX: &str = "LCET1";

fn invite_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"LCET1-([a-z0-9]{6,32})-([A-Za-z0-9]{6,64})(?:-(\d{2,5}))?")
            .expect("valid invite regex")
    })
}

fn default_game_port() -> u16 {
    GAME_PORT
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EtNetwork {
    pub name: String,
    pub secret: String,
    #[serde(default = "default_game_port")]
    pub game_port: u16,
}

impl EtNetwork {
    pub fn effective_port(&self) -> u16 {
        if self.game_port == 0 {
            GAME_PORT
        } else {
            self.game_port
        }
    }

    pub fn invite_code(&self) -> String {
        let port = self.effective_port();
        if port == GAME_PORT {
            format!("{INVITE_PREFIX}-{}-{}", self.name, self.secret)
        } else {
            format!("{INVITE_PREFIX}-{}-{}-{port}", self.name, self.secret)
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct EtSavedConfig {
    #[serde(default)]
    host_network: Option<EtNetwork>,
    #[serde(default)]
    last_join_invite: String,
    #[serde(default)]
    custom_nodes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EtPeer {
    pub hostname: String,
    pub ipv4: String,
    pub cost: String,
    pub lat_ms: Option<f64>,
    pub loss: String,
    pub tunnel: String,
    pub is_p2p: bool,
    pub is_public_server: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EtStatus {
    pub installed: bool,
    pub running: bool,
    pub mode: String,
    pub invite: String,
    pub virtual_ip: String,
    pub join_addr: String,
    pub node_connected: bool,
    pub friends: Vec<EtPeer>,
    pub summary: String,
}

#[derive(Debug, Clone, Default)]
struct EtSession {
    mode: String,
    network: EtNetwork,
    virtual_ip: String,
}

/// 管理 EasyTier 的下载安装、组网进程与状态查询。
pub struct EasyTierManager {
    dir: PathBuf,
    core_exe: PathBuf,
    cli_exe: PathBuf,
    cfg_path: PathBuf,
    pid_path: PathBuf,
    child: Mutex<Option<Child>>,
    session: Mutex<EtSession>,
}

impl EasyTierManager {
    pub fn new(larp_root: &Path) -> Self {
        let dir = larp_root.join("easytier");
        Self {
            core_exe: dir.join("easytier-core.exe"),
            cli_exe: dir.join("easytier-cli.exe"),
            cfg_path: dir.join("lc-easytier.json"),
            pid_path: dir.join("easytier.pid"),
            dir,
            child: Mutex::new(None),
            session: Mutex::new(EtSession::default()),
        }
    }

    pub fn is_installed(&self) -> bool {
        is_valid_pe(&self.core_exe) && is_valid_pe(&self.cli_exe)
    }

    pub fn is_running(&self) -> bool {
        let Ok(mut guard) = self.child.lock() else {
            return false;
        };
        match guard.as_mut().map(|c| c.try_wait()) {
            Some(Ok(None)) => true,
            Some(_) => {
                *guard = None;
                false
            }
            None => false,
        }
    }

    fn load_cfg(&self) -> EtSavedConfig {
        fs::read_to_string(&self.cfg_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save_cfg(&self, cfg: &EtSavedConfig) {
        let _ = fs::create_dir_all(&self.dir);
        if let Ok(s) = serde_json::to_string_pretty(cfg) {
            let _ = fs::write(&self.cfg_path, s);
        }
    }

    /// 已保存的房主邀请码（保持稳定，好友下次可直接复用）。
    pub fn saved_host_invite(&self) -> String {
        self.load_cfg()
            .host_network
            .map(|n| n.invite_code())
            .unwrap_or_default()
    }

    pub fn last_join_invite(&self) -> String {
        self.load_cfg().last_join_invite
    }

    /// 下载并解压 easytier-core / easytier-cli（约 32MB，仅首次）。
    pub fn ensure_installed(
        &self,
        proxy: Option<&str>,
        emit: Option<&EventCallback>,
    ) -> Result<(), String> {
        if self.is_installed() {
            return Ok(());
        }
        fs::create_dir_all(&self.dir).map_err(|e| format!("创建 easytier 目录失败: {e}"))?;
        if let Some(cb) = emit {
            cb("toast", json!("正在下载 EasyTier 组网组件（约 32MB，仅首次）..."));
        }
        let zip_path = self.dir.join("easytier-download.zip");
        download_asset_with_progress(EASYTIER_ZIP_URL, &zip_path, proxy, emit)?;
        let res = extract_selected(&zip_path, &self.dir, &["easytier-core.exe", "easytier-cli.exe", "Packet.dll"]);
        let _ = fs::remove_file(&zip_path);
        res?;
        if !self.is_installed() {
            return Err("EasyTier 组件解压后校验失败，请重试或检查杀毒软件拦截。".to_string());
        }
        crate::logger::log_info(&format!("installed EasyTier {EASYTIER_VERSION} into {}", self.dir.display()));
        Ok(())
    }

    /// 内置节点 + 自定义节点 + 社区列表（尽力获取，失败不影响）。
    fn resolve_nodes(&self, proxy: Option<&str>) -> Vec<String> {
        let mut nodes: Vec<String> = DEFAULT_NODES.iter().map(|s| s.to_string()).collect();
        for n in self.load_cfg().custom_nodes {
            push_unique(&mut nodes, normalize_node(&n));
        }
        if let Ok(text) = get_string_with_github_mirror(COMMUNITY_NODES_URL, proxy, Duration::from_secs(4))
            && let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&text)
        {
            for item in arr.iter().take(12) {
                if let Some(url) = item.get("url").and_then(Value::as_str) {
                    push_unique(&mut nodes, normalize_node(url));
                }
            }
        }
        nodes.retain(|n| !n.is_empty());
        nodes
    }

    /// 房主开启组网，返回邀请码。`regenerate` 为 true 时生成全新网络（旧邀请码失效）。
    pub fn start_host(
        &self,
        proxy: Option<&str>,
        emit: Option<&EventCallback>,
        regenerate: bool,
        game_port: u16,
    ) -> Result<EtStatus, String> {
        self.ensure_installed(proxy, emit)?;
        let port = if game_port == 0 { GAME_PORT } else { game_port };
        let mut cfg = self.load_cfg();
        let network = match (cfg.host_network.take(), regenerate) {
            (Some(mut n), false) => {
                if n.game_port != port {
                    n.game_port = port;
                    cfg.host_network = Some(n.clone());
                    self.save_cfg(&cfg);
                } else {
                    cfg.host_network = Some(n.clone());
                }
                n
            }
            _ => {
                let n = generate_network(port);
                cfg.host_network = Some(n.clone());
                self.save_cfg(&cfg);
                n
            }
        };
        let nodes = self.resolve_nodes(proxy);
        let mut args = base_args(&network, HOST_VIRTUAL_IP, "lc-host", "LarpCity-Host", HOST_LISTEN_PORT);
        for n in &nodes {
            args.push("-p".into());
            args.push(n.clone());
        }
        self.spawn(args)?;
        *self.session.lock().unwrap() = EtSession {
            mode: "host".into(),
            network,
            virtual_ip: HOST_VIRTUAL_IP.into(),
        };
        Ok(self.status())
    }

    /// 好友凭邀请码加入，返回状态（`join_addr` 即游戏内直连地址）。
    pub fn start_join(
        &self,
        invite_text: &str,
        proxy: Option<&str>,
        emit: Option<&EventCallback>,
    ) -> Result<EtStatus, String> {
        let network = parse_invite(invite_text)
            .ok_or_else(|| "未识别到 EasyTier 邀请码（格式：LCET1-xxxx-xxxx），请让房主重新复制。".to_string())?;
        self.ensure_installed(proxy, emit)?;
        let mut cfg = self.load_cfg();
        cfg.last_join_invite = network.invite_code();
        self.save_cfg(&cfg);

        let vip = derive_join_ip(&network);
        let remote_port = network.effective_port();
        let nodes = self.resolve_nodes(proxy);
        let mut args = base_args(&network, &vip, "lc-join", "LarpCity-Friend", JOIN_LISTEN_PORT);
        args.push("--port-forward".into());
        args.push(format!("udp://127.0.0.1:{LOCAL_FORWARD_PORT}/{HOST_VIRTUAL_IP}:{remote_port}"));
        for n in &nodes {
            args.push("-p".into());
            args.push(n.clone());
        }
        self.spawn(args)?;
        *self.session.lock().unwrap() = EtSession {
            mode: "join".into(),
            network,
            virtual_ip: vip,
        };
        Ok(self.status())
    }

    fn spawn(&self, args: Vec<String>) -> Result<(), String> {
        self.stop();
        let child = Command::new(&self.core_exe)
            .args(&args)
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动 EasyTier 失败: {e}"))?;
        let pid = child.id();
        let _ = fs::write(&self.pid_path, pid.to_string());
        *self.child.lock().unwrap() = Some(child);
        std::thread::sleep(Duration::from_millis(600));
        if !self.is_running() {
            return Err("EasyTier 启动后立即退出（端口 11610/11611/15899 可能被占用，或被杀毒软件拦截）。".to_string());
        }
        crate::logger::log_info(&format!("EasyTier started pid={pid}"));
        Ok(())
    }

    /// 停止本启动器拉起的 EasyTier（含上次异常退出遗留的同一进程）。
    pub fn stop(&self) {
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut c) = guard.take()
        {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Ok(pid_text) = fs::read_to_string(&self.pid_path) {
            if let Ok(pid) = pid_text.trim().parse::<u32>() {
                kill_pid_if_easytier(pid);
            }
            let _ = fs::remove_file(&self.pid_path);
        }
        if let Ok(mut s) = self.session.lock() {
            *s = EtSession::default();
        }
    }

    pub fn status(&self) -> EtStatus {
        let installed = self.is_installed();
        let running = self.is_running();
        let sess = self.session.lock().map(|s| s.clone()).unwrap_or_default();
        let mut st = EtStatus {
            installed,
            running,
            mode: if running { sess.mode.clone() } else { String::new() },
            invite: if running && sess.mode == "host" {
                sess.network.invite_code()
            } else {
                self.saved_host_invite()
            },
            virtual_ip: if running { sess.virtual_ip.clone() } else { String::new() },
            join_addr: if running && sess.mode == "join" {
                format!("127.0.0.1:{LOCAL_FORWARD_PORT}")
            } else {
                String::new()
            },
            ..Default::default()
        };
        if !running {
            st.summary = if installed { "未开启".into() } else { "未安装（首次开启自动下载）".into() };
            return st;
        }
        let peers = self.query_peers();
        st.node_connected = peers.iter().any(|p| p.is_public_server);
        st.friends = peers
            .into_iter()
            .filter(|p| !p.is_public_server && p.cost != "Local" && !p.ipv4.is_empty())
            .collect();
        st.summary = summarize(&st);
        st
    }

    fn query_peers(&self) -> Vec<EtPeer> {
        let Some(out) = run_with_timeout(
            &self.cli_exe,
            &["-p", RPC_PORTAL, "-o", "json", "peer"],
            Duration::from_secs(3),
        ) else {
            return Vec::new();
        };
        parse_peer_json(&out)
    }
}

impl Drop for EasyTierManager {
    fn drop(&mut self) {
        self.stop();
    }
}

fn base_args(net: &EtNetwork, vip: &str, instance: &str, hostname: &str, listen_port: u16) -> Vec<String> {
    vec![
        "--network-name".into(),
        net.name.clone(),
        "--network-secret".into(),
        net.secret.clone(),
        "-i".into(),
        vip.into(),
        "--no-tun".into(),
        "--bind-device".into(),
        "false".into(),
        "--latency-first".into(),
        "-l".into(),
        format!("tcp://0.0.0.0:{listen_port}"),
        "-l".into(),
        format!("udp://0.0.0.0:{listen_port}"),
        "--rpc-portal".into(),
        RPC_PORTAL.into(),
        "-m".into(),
        instance.into(),
        "--hostname".into(),
        hostname.into(),
        "--console-log-level".into(),
        "error".into(),
    ]
}

fn summarize(st: &EtStatus) -> String {
    let link = |p: &EtPeer| -> String {
        let lat = p.lat_ms.map(|l| format!("{l:.0}ms")).unwrap_or_else(|| "--".into());
        format!("{} {}", if p.is_p2p { "P2P直连" } else { "节点中转" }, lat)
    };
    match st.mode.as_str() {
        "host" => {
            if st.friends.is_empty() {
                if st.node_connected {
                    "组网已就绪 · 等待好友用邀请码加入".into()
                } else {
                    "正在连接共享节点...".into()
                }
            } else {
                format!("已连接 {} 位好友 · {}", st.friends.len(), link(&st.friends[0]))
            }
        }
        "join" => match st.friends.iter().find(|p| p.ipv4 == HOST_VIRTUAL_IP) {
            Some(h) => format!("已连上房主 · {}", link(h)),
            None if st.node_connected => "已连上共享节点 · 正在寻找房主（确认房主已开启组网）".into(),
            None => "正在连接共享节点...".into(),
        },
        _ => String::new(),
    }
}

pub fn parse_peer_json(raw: &str) -> Vec<EtPeer> {
    let start = raw.find('[').unwrap_or(0);
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw[start..]) else {
        return Vec::new();
    };
    arr.iter()
        .map(|v| {
            let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let hostname = s("hostname");
            let cost = s("cost");
            let ipv4 = s("ipv4");
            EtPeer {
                is_public_server: ipv4.is_empty() && cost != "Local",
                is_p2p: cost.eq_ignore_ascii_case("p2p"),
                lat_ms: s("lat_ms").parse::<f64>().ok(),
                loss: s("loss_rate"),
                tunnel: s("tunnel_proto"),
                hostname,
                ipv4,
                cost,
            }
        })
        .collect()
}

pub fn parse_invite(text: &str) -> Option<EtNetwork> {
    let caps = invite_regex().captures(text.trim())?;
    let game_port = caps
        .get(3)
        .and_then(|m| m.as_str().parse::<u16>().ok())
        .filter(|p| *p >= 1)
        .unwrap_or(GAME_PORT);
    Some(EtNetwork {
        name: caps.get(1)?.as_str().to_string(),
        secret: caps.get(2)?.as_str().to_string(),
        game_port,
    })
}

pub fn is_invite(text: &str) -> bool {
    parse_invite(text).is_some()
}

fn random_hex(len: usize, salt: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seed = format!("{nanos}:{}:{salt}:{:?}", std::process::id(), Instant::now());
    let hex: String = Sha256::digest(seed.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    hex[..len.min(hex.len())].to_string()
}

fn generate_network(game_port: u16) -> EtNetwork {
    EtNetwork {
        name: format!("lc{}", random_hex(10, "name")),
        secret: random_hex(16, "secret"),
        game_port: if game_port == 0 { GAME_PORT } else { game_port },
    }
}

/// 好友虚拟 IP：10.126.126.10~249，按本机信息派生，避免多人冲突。
fn derive_join_ip(net: &EtNetwork) -> String {
    let host = std::env::var("COMPUTERNAME").unwrap_or_default();
    let seed = format!("{}:{host}:{}", net.name, random_hex(8, "ip"));
    let b = Sha256::digest(seed.as_bytes());
    format!("10.126.126.{}", 10 + (b[0] as u16 % 240))
}

fn normalize_node(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.contains("://") {
        t.to_string()
    } else {
        format!("tcp://{t}")
    }
}

fn push_unique(v: &mut Vec<String>, item: String) {
    if !item.is_empty() && !v.iter().any(|x| x.eq_ignore_ascii_case(&item)) {
        v.push(item);
    }
}

fn is_valid_pe(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut hdr = [0u8; 2];
    f.read_exact(&mut hdr).is_ok() && hdr == *b"MZ" && f.metadata().map(|m| m.len() > 512 * 1024).unwrap_or(false)
}

fn extract_selected(zip_path: &Path, dest: &Path, names: &[&str]) -> Result<(), String> {
    let file = File::open(zip_path).map_err(|e| format!("打开 EasyTier 压缩包失败: {e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("解析 EasyTier 压缩包失败: {e}"))?;
    let mut found = 0usize;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| format!("读取压缩包条目失败: {e}"))?;
        let Some(fname) = Path::new(entry.name()).file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&fname)) {
            continue;
        }
        let out_path = dest.join(&fname);
        let tmp = dest.join(format!("{fname}.tmp"));
        let mut out = File::create(&tmp).map_err(|e| format!("写入 {fname} 失败: {e}"))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| format!("解压 {fname} 失败: {e}"))?;
        drop(out);
        if out_path.exists() {
            let _ = fs::remove_file(&out_path);
        }
        fs::rename(&tmp, &out_path).map_err(|e| format!("安装 {fname} 失败: {e}"))?;
        found += 1;
    }
    if found < 2 {
        return Err("EasyTier 压缩包内缺少 easytier-core.exe / easytier-cli.exe".to_string());
    }
    Ok(())
}

fn run_with_timeout(exe: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    Some(out)
}

fn kill_pid_if_easytier(pid: u32) {
    let filter = format!("PID eq {pid}");
    let Ok(out) = Command::new("tasklist")
        .args(["/FI", &filter, "/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return;
    };
    if String::from_utf8_lossy(&out.stdout)
        .to_ascii_lowercase()
        .contains("easytier-core.exe")
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_roundtrip_and_extraction_from_chat_text() {
        let net = generate_network(GAME_PORT);
        let code = net.invite_code();
        assert!(code.starts_with("LCET1-lc"));
        assert_eq!(parse_invite(&code), Some(net.clone()));
        let pasted = format!("快来联机！邀请码：{code} （复制到启动器）");
        assert_eq!(parse_invite(&pasted), Some(net));
        assert!(parse_invite("connect 1.2.3.4:30120").is_none());

        let custom = generate_network(25565);
        let c_code = custom.invite_code();
        assert!(c_code.ends_with("-25565"));
        assert_eq!(parse_invite(&c_code), Some(custom));
    }

    #[test]
    fn join_ip_stays_in_friend_range() {
        let net = generate_network(GAME_PORT);
        let ip = derive_join_ip(&net);
        let last: u16 = ip.rsplit('.').next().unwrap().parse().unwrap();
        assert!(ip.starts_with("10.126.126."));
        assert!((10..250).contains(&last));
    }

    #[test]
    fn parses_cli_peer_json_and_classifies_links() {
        let raw = r#"[
          {"cidr":"10.126.126.77/24","ipv4":"10.126.126.77","hostname":"LarpCity-Friend","cost":"Local","lat_ms":"-","loss_rate":"-","tunnel_proto":"-"},
          {"cidr":"","ipv4":"","hostname":"PublicServer_debian","cost":"p2p","lat_ms":"46.41","loss_rate":"0.0%","tunnel_proto":"tcp"},
          {"cidr":"10.126.126.1/24","ipv4":"10.126.126.1","hostname":"LarpCity-Host","cost":"relay(2)","lat_ms":"88.5","loss_rate":"0.0%","tunnel_proto":""}
        ]"#;
        let peers = parse_peer_json(raw);
        assert_eq!(peers.len(), 3);
        assert!(peers[1].is_public_server);
        assert!(!peers[2].is_p2p);
        assert_eq!(peers[2].lat_ms, Some(88.5));

        let st = EtStatus {
            running: true,
            mode: "join".into(),
            node_connected: true,
            friends: peers.into_iter().filter(|p| !p.is_public_server && p.cost != "Local").collect(),
            ..Default::default()
        };
        assert!(summarize(&st).contains("节点中转"));
    }

    #[test]
    fn normalize_node_adds_tcp_scheme() {
        assert_eq!(normalize_node("et.gbc.moe:11010"), "tcp://et.gbc.moe:11010");
        assert_eq!(normalize_node("udp://1.2.3.4:11010"), "udp://1.2.3.4:11010");
    }
}
