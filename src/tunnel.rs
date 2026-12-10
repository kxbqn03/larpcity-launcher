use crate::bridge::{get_primary_lan_ipv4, get_public_ipv6_address};
use crate::sixm::{
    DEFAULT_LIST_SITE, SixMManager, build_http_agent, download_asset_with_progress,
    get_string_with_github_mirror, resolve_proxy_description,
};
use crate::types::{EventCallback, SixmServerConfig};
use regex::Regex;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

pub const FALLBACK_PLAYIT_URL: &str = "https://github.com/playit-cloud/playit-agent/releases/download/v2.1.0/playit-windows-x86_64-signed.exe";
const PLAYIT_LATEST_API: &str =
    "https://api.github.com/repos/playit-cloud/playit-agent/releases/latest";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn ipv4_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(\d{1,3}(?:\.\d{1,3}){3})\b").expect("valid ipv4 regex"))
}

fn claim_url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)https://playit\.gg/claim/[A-Za-z0-9_\-]+").expect("valid claim regex")
    })
}

fn tunnel_addr_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b([A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)*\.ply\.gg:\d{2,5})\b")
            .expect("valid tunnel addr regex")
    })
}

fn tunnel_joinmc_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b([A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)*\.joinmc\.link:\d{2,5})\b")
            .expect("valid joinmc regex")
    })
}

fn tunnel_forward_ip_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(\d{1,3}(?:\.\d{1,3}){3}:\d{2,5})\s*(?:=>|->)\s*(?:127\.0\.0\.1|localhost|0\.0\.0\.0):\d{2,5}\b",
        )
        .expect("valid forward ip regex")
    })
}

fn service_block_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)<service\b[^>]*>(.*?)</service>").expect("valid service block regex")
    })
}

fn service_type_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)<serviceType\b[^>]*>(.*?)</serviceType>").expect("valid serviceType regex")
    })
}

fn control_url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)<controlURL\b[^>]*>(.*?)</controlURL>").expect("valid controlURL regex")
    })
}

fn ext_ip_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)<NewExternalIPAddress>([^<]+)</NewExternalIPAddress>")
            .expect("valid ext ip regex")
    })
}

#[derive(Debug, Clone, Default)]
pub struct NetworkDiagnosisResult {
    pub lan_ipv4: String,
    pub public_ipv6: Option<String>,
    pub real_public_ipv4: String,
    pub upnp_external_ip: String,
    pub upnp_control_url: String,
    pub upnp_service_type: String,
    pub is_double_nat_or_cgnat: bool,
    pub can_use_upnp_direct: bool,
    pub list_site_reachable: bool,
    pub list_site_status: String,
    pub proxy_used: String,
    pub upnp_mapped: bool,
    pub upnp_message: String,
}

impl NetworkDiagnosisResult {
    pub fn has_upnp_igd(&self) -> bool {
        !self.upnp_control_url.is_empty() && !self.upnp_service_type.is_empty()
    }

    pub fn summary(&self) -> String {
        if self.is_double_nat_or_cgnat {
            "双重 NAT · 建议用 Playit".to_string()
        } else if self.upnp_mapped {
            "UPnP 已打通".to_string()
        } else if self.public_ipv6.is_some() {
            "IPv6 公网直连可用".to_string()
        } else {
            "诊断完成".to_string()
        }
    }

    pub fn build_chinese_report(
        &self,
        udp_port: u16,
        cfg: &SixmServerConfig,
        server_running: bool,
    ) -> String {
        let mut lines = Vec::new();
        lines.push("【SixM 公网开服与网络环境诊断】".to_string());
        lines.push(format!(
            "• 私服状态：{} | 绑定：{} (UDP {}) | 公开列表：{}",
            if server_running { "运行中" } else { "未启动" },
            if cfg.bind.trim().is_empty() {
                "0.0.0.0:30120"
            } else {
                cfg.bind.trim()
            },
            udp_port,
            if cfg.public_listing { "已开启" } else { "未开启" }
        ));
        lines.push(format!("• 本机局域网 IPv4：{}", self.lan_ipv4));
        lines.push(format!(
            "• 公网真实 IPv4（直连出口）：{}",
            if self.real_public_ipv4.is_empty() {
                "探测失败".to_string()
            } else {
                self.real_public_ipv4.clone()
            }
        ));
        lines.push(format!(
            "• 本机公网 IPv6：{}",
            match &self.public_ipv6 {
                Some(v6) => format!("[{v6}]:{udp_port}"),
                None => "未分配（仅内网或路由未开 IPv6）".to_string(),
            }
        ));
        if self.has_upnp_igd() {
            lines.push(format!(
                "• 路由器 UPnP WAN IP：{}",
                if self.upnp_external_ip.is_empty() {
                    "未返回"
                } else {
                    &self.upnp_external_ip
                }
            ));
        } else {
            lines.push("• 路由器 UPnP IGD：未发现（路由器未开启 UPnP 或无响应）".to_string());
        }
        let site_label = if cfg.list_url.trim().is_empty() {
            "sixm-servers.vercel.app"
        } else {
            cfg.list_url.trim()
        };
        lines.push(format!(
            "• 公网列表服务 ({site_label})：{} | 当前代理：{}",
            if self.list_site_reachable {
                format!("可达 ({})", self.list_site_status)
            } else {
                format!("不可达 ({})", self.list_site_status)
            },
            self.proxy_used
        ));
        lines.push(String::new());

        if self.is_double_nat_or_cgnat {
            lines.push("结论：检测到【双重 NAT / 光猫内网 / 运营商 CGNAT】！".to_string());
            if !self.upnp_external_ip.is_empty() && !self.real_public_ipv4.is_empty() {
                lines.push(format!(
                    "（你的路由器 WAN 口是内网地址 {}，与外网真实 IP {} 不一致）",
                    self.upnp_external_ip, self.real_public_ipv4
                ));
            }
            lines.push("→ 这正是你开启「公开到服务器列表」后外网玩家依然连不进来的根本原因！即使路由器里做了端口映射，外网流量也会被上层光猫/运营商 NAT 拦截。".to_string());
            lines.push(String::new());
            lines.push("解决办法：".to_string());
            lines.push(format!(
                "1. 【推荐 · 零公网IP免改光猫】点击「公网穿透(Playit)」，绑定 UDP 127.0.0.1:{udp_port} 获取 *.ply.gg:端口 后，会自动写入穿透地址并上架公网。"
            ));
            lines.push(format!(
                "2. 【仅好友直连】安装 EasyTier / ZeroTier 虚拟局域网，或把光猫改为桥接由路由器拨号后再做 UDP {udp_port} 转发。"
            ));
        } else if self.can_use_upnp_direct {
            lines.push("结论：本机路由器 WAN 口即为公网 IP，支持 UPnP 自动转发！".to_string());
            if self.upnp_mapped {
                lines.push(format!(
                    "→ 已成功通过 UPnP 映射 UDP {udp_port} -> {}:{udp_port}，且已自动将 {}:{udp_port} 填入穿透地址（若未改动防火墙，请顺手点一下「放行 UDP 端口」）。",
                    self.lan_ipv4, self.real_public_ipv4
                ));
            } else {
                lines.push(format!(
                    "→ 尝试自动 UPnP 映射未成功（{}），请在路由器手动设置端口转发 UDP {udp_port} -> {}:{udp_port}，或改用「公网穿透(Playit)」。",
                    self.upnp_message, self.lan_ipv4
                ));
            }
        } else {
            lines.push("结论：当前未检测到可自动 UPnP 映射的直连公网 IP。".to_string());
            lines.push(format!(
                "→ 若要全网玩家从公网列表连入，最稳方案是直接点击「公网穿透(Playit)」绑定本地 UDP 127.0.0.1:{udp_port}。"
            ));
        }

        lines.join("\r\n")
    }
}

/// Manages network diagnostics, UPnP port mapping, Windows firewall rules, and Playit UDP tunneling.
pub struct SixMPublicTunnel {
    larp_root: PathBuf,
    playit_dir: PathBuf,
    playit_exe: PathBuf,
    secret_path: PathBuf,
    proc_handle: Arc<Mutex<Option<Child>>>,
    last_claim_url: Arc<Mutex<String>>,
    last_tunnel_addr: Arc<Mutex<String>>,
}

impl SixMPublicTunnel {
    pub fn new(larp_root: &Path) -> Self {
        let root = larp_root.to_path_buf();
        let playit_dir = root.join("sixm-server").join("playit");
        let playit_exe = playit_dir.join("playit.exe");
        let secret_path = playit_dir.join("playit.toml");
        Self {
            larp_root: root,
            playit_dir,
            playit_exe,
            secret_path,
            proc_handle: Arc::new(Mutex::new(None)),
            last_claim_url: Arc::new(Mutex::new(String::new())),
            last_tunnel_addr: Arc::new(Mutex::new(String::new())),
        }
    }

    pub fn playit_dir(&self) -> &Path {
        &self.playit_dir
    }

    pub fn playit_exe(&self) -> &Path {
        &self.playit_exe
    }

    pub fn secret_path(&self) -> &Path {
        &self.secret_path
    }

    pub fn is_installed(&self) -> bool {
        is_valid_pe_executable(&self.playit_exe)
    }

    pub fn is_running(&self) -> bool {
        let Ok(mut guard) = self.proc_handle.lock() else {
            return false;
        };
        if let Some(child) = guard.as_mut() {
            match child.try_wait() {
                Ok(Some(_)) => {
                    *guard = None;
                    false
                }
                Ok(None) => true,
                Err(_) => false,
            }
        } else {
            false
        }
    }

    pub fn last_claim_url(&self) -> String {
        self.last_claim_url
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn last_tunnel_address(&self) -> String {
        self.last_tunnel_addr
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    /// Run full network diagnosis (IPv4/IPv6, Dual NAT, UPnP SSDP + SOAP AddPortMapping, list reachability).
    /// Returns `(summary, full_chinese_report)`.
    pub fn diagnose_network(
        &self,
        port: u16,
        cfg: &SixmServerConfig,
        server_running: bool,
    ) -> (String, String) {
        let diag = self.diagnose_network_detail(port, cfg, None);
        let summary = diag.summary();
        let report = diag.build_chinese_report(port, cfg, server_running);
        (summary, report)
    }

    pub fn diagnose_network_detail(
        &self,
        port: u16,
        cfg: &SixmServerConfig,
        proxy: Option<&str>,
    ) -> NetworkDiagnosisResult {
        let mut res = NetworkDiagnosisResult {
            lan_ipv4: get_primary_lan_ipv4(),
            public_ipv6: get_public_ipv6_address(),
            proxy_used: resolve_proxy_description(proxy),
            upnp_message: "未尝试".to_string(),
            ..Default::default()
        };

        let list_base = if cfg.list_url.trim().is_empty() {
            DEFAULT_LIST_SITE
        } else {
            cfg.list_url.trim().trim_end_matches('/')
        };

        let (real_ip, upnp_probe, list_probe) = std::thread::scope(|s| {
            let h1 = s.spawn(probe_direct_public_ipv4);
            let h2 = s.spawn(probe_upnp_igd);
            let h3 = s.spawn(|| probe_list_site(list_base, proxy));
            (
                h1.join().unwrap_or_default(),
                h2.join().unwrap_or_default(),
                h3.join().unwrap_or((false, "探测异常".to_string())),
            )
        });

        res.real_public_ipv4 = real_ip;
        res.upnp_control_url = upnp_probe.0;
        res.upnp_service_type = upnp_probe.1;
        res.upnp_external_ip = upnp_probe.2;
        res.list_site_reachable = list_probe.0;
        res.list_site_status = list_probe.1;

        if !res.upnp_external_ip.is_empty() {
            if is_private_or_cgnat_ipv4(&res.upnp_external_ip)
                || (!res.real_public_ipv4.is_empty()
                    && res.upnp_external_ip != res.real_public_ipv4)
            {
                res.is_double_nat_or_cgnat = true;
            } else if res.has_upnp_igd() {
                res.can_use_upnp_direct = true;
            }
        } else if !res.real_public_ipv4.is_empty() {
            res.is_double_nat_or_cgnat = true;
        }

        if res.can_use_upnp_direct {
            match try_map_upnp_udp_port(
                &res.upnp_control_url,
                &res.upnp_service_type,
                &res.lan_ipv4,
                port,
            ) {
                Ok(msg) => {
                    res.upnp_mapped = true;
                    res.upnp_message = msg;
                    if !res.real_public_ipv4.is_empty() {
                        let mgr = SixMManager::new(&self.larp_root);
                        let mut updated = cfg.clone();
                        updated.public_addr = format!("{}:{port}", res.real_public_ipv4);
                        updated.public_listing = true;
                        let _ = mgr.save_server_config(&updated);
                    }
                }
                Err(msg) => {
                    res.upnp_mapped = false;
                    res.upnp_message = msg;
                }
            }
        }

        res
    }

    pub fn open_firewall_rules(port: u16) -> Result<String, String> {
        open_firewall_rules(port)
    }

    pub fn ensure_playit_installed(&self, proxy: Option<&str>) -> Result<(), String> {
        if self.is_installed() {
            return Ok(());
        }
        fs::create_dir_all(&self.playit_dir)
            .map_err(|e| format!("创建 playit 目录失败: {e}"))?;

        let mut download_url = FALLBACK_PLAYIT_URL.to_string();
        if let Ok(json_str) =
            get_string_with_github_mirror(PLAYIT_LATEST_API, proxy, Duration::from_secs(10))
            && let Ok(doc) = serde_json::from_str::<Value>(&json_str)
            && let Some(assets) = doc.get("assets").and_then(|v| v.as_array())
        {
            let mut signed = None;
            let mut plain = None;
            for a in assets {
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let url = a
                    .get("browser_download_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if name.eq_ignore_ascii_case("playit-windows-x86_64-signed.exe") && !url.is_empty()
                {
                    signed = Some(url.to_string());
                } else if name.eq_ignore_ascii_case("playit-windows-x86_64.exe") && !url.is_empty() {
                    plain = Some(url.to_string());
                }
            }
            if let Some(u) = signed.or(plain) {
                download_url = u;
            }
        }

        let tmp_exe = self.playit_dir.join("playit.download.tmp");
        download_asset_with_progress(&download_url, &tmp_exe, proxy, None)?;
        if !is_valid_pe_executable(&tmp_exe) {
            let _ = fs::remove_file(&tmp_exe);
            return Err("下载的 playit.exe 文件头校验失败（非有效 PE 可执行文件）。".to_string());
        }
        if self.playit_exe.exists() {
            let _ = fs::remove_file(&self.playit_exe);
        }
        fs::rename(&tmp_exe, &self.playit_exe)
            .map_err(|e| format!("安装 playit.exe 失败: {e}"))?;
        Ok(())
    }

    /// Fetch (if missing) and spawn `playit.exe --stdout`, extracting claim URL or tunnel address,
    /// streaming non-secret output to UI console, and invoking `on_tunnel_ready` once discovered.
    /// Returns `(claim_url, public_addr, status_message)`.
    pub fn start_playit(
        &self,
        port: u16,
        proxy: Option<&str>,
        on_event: Option<EventCallback>,
        on_tunnel_ready: Option<Arc<dyn Fn(String) + Send + Sync>>,
    ) -> Result<(Option<String>, Option<String>, String), String> {
        if self.is_running() {
            let claim = non_empty_opt(self.last_claim_url());
            let addr = non_empty_opt(self.last_tunnel_address());
            let msg = match (&addr, &claim) {
                (Some(a), _) => format!("Playit 穿透已上线：{a}"),
                (None, Some(_)) => "请在浏览器完成 Playit 认领后，添加 Custom UDP → 30120 隧道".to_string(),
                (None, None) => format!("Playit 穿透正在运行中（本地 UDP {port}），如未配置请前往 playit.gg 添加 Custom UDP → {port}"),
            };
            return Ok((claim, addr, msg));
        }

        self.ensure_playit_installed(proxy)?;
        // Terminate orphaned background playit.exe instances left over from crashes/restarts
        let _ = Command::new("taskkill.exe")
            .args(["/F", "/IM", "playit.exe"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        std::thread::sleep(Duration::from_millis(180));

        if let Ok(mut s) = self.last_claim_url.lock() {
            s.clear();
        }
        if let Ok(mut s) = self.last_tunnel_addr.lock() {
            s.clear();
        }
        fs::create_dir_all(&self.playit_dir)
            .map_err(|e| format!("创建 playit 目录失败: {e}"))?;

        let mut child = Command::new(&self.playit_exe)
            .arg("--stdout")
            .current_dir(&self.playit_dir)
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("启动 playit.exe 失败: {e}"))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        if let Ok(mut guard) = self.proc_handle.lock() {
            *guard = Some(child);
        }

        enum PlayitSignal {
            Claim(String),
            Tunnel(String),
            Exited,
        }
        let (tx, rx) = mpsc::channel::<PlayitSignal>();

        let spawn_reader = |pipe: Box<dyn Read + Send>, send_exit: bool| {
            let tx_c = tx.clone();
            let claim_arc = Arc::clone(&self.last_claim_url);
            let addr_arc = Arc::clone(&self.last_tunnel_addr);
            let root = self.larp_root.clone();
            let ev_cb = on_event.clone();
            let ready_cb = on_tunnel_ready.clone();
            std::thread::spawn(move || {
                let mut br = BufReader::new(pipe);
                let mut buf = Vec::with_capacity(512);
                loop {
                    buf.clear();
                    match br.read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buf);
                            let clean = line.trim();
                            if !clean.is_empty()
                                && !clean.to_ascii_lowercase().contains("secret_key")
                                && !clean.to_ascii_lowercase().contains("secret=")
                                && let Some(ref cb) = ev_cb
                            {
                                cb("serverConsole", json!(format!("[Playit] {clean}")));
                            }
                            if let Some(claim) = try_extract_playit_claim_url(&line) {
                                let changed = claim_arc
                                    .lock()
                                    .map(|mut cur| {
                                        if *cur != claim {
                                            *cur = claim.clone();
                                            true
                                        } else {
                                            false
                                        }
                                    })
                                    .unwrap_or(false);
                                if changed {
                                    let _ = tx_c.send(PlayitSignal::Claim(claim));
                                }
                            }
                            if let Some(addr) = try_extract_playit_tunnel_address(&line) {
                                let changed = addr_arc
                                    .lock()
                                    .map(|mut cur| {
                                        if !cur.eq_ignore_ascii_case(&addr) {
                                            *cur = addr.clone();
                                            true
                                        } else {
                                            false
                                        }
                                    })
                                    .unwrap_or(false);
                                if changed {
                                    persist_public_addr_to_server_toml(&root, &addr);
                                    if let Some(ref cb) = ready_cb {
                                        cb(addr.clone());
                                    }
                                    let _ = tx_c.send(PlayitSignal::Tunnel(addr));
                                }
                            }
                        }
                    }
                }
                if send_exit {
                    let _ = tx_c.send(PlayitSignal::Exited);
                }
            });
        };

        if let Some(out) = stdout {
            spawn_reader(Box::new(out), true);
        }
        if let Some(err) = stderr {
            spawn_reader(Box::new(err), false);
        }
        drop(tx);

        let deadline = Instant::now() + Duration::from_millis(6000);
        let mut found_claim: Option<String> = None;
        let mut found_addr: Option<String> = None;

        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(remaining.min(Duration::from_millis(250))) {
                Ok(PlayitSignal::Tunnel(addr)) => {
                    found_addr = Some(addr);
                    break;
                }
                Ok(PlayitSignal::Claim(claim)) => {
                    found_claim = Some(claim);
                    break;
                }
                Ok(PlayitSignal::Exited) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        if found_claim.is_none() {
            found_claim = non_empty_opt(self.last_claim_url());
        }
        if found_addr.is_none() {
            found_addr = non_empty_opt(self.last_tunnel_address());
        }

        if let Some(ref addr) = found_addr {
            persist_public_addr_to_server_toml(&self.larp_root, addr);
        }

        if !self.is_running() && found_addr.is_none() && found_claim.is_none() {
            return Err("playit.exe 启动后提前退出，未能获取穿透地址。".to_string());
        }

        let has_saved_secret = std::env::var_os("LOCALAPPDATA")
            .map(|d| PathBuf::from(d).join("playit_gg").join("playit.toml").is_file())
            .unwrap_or(false)
            || self.secret_path.is_file();

        let msg = if let Some(ref addr) = found_addr {
            format!("Playit 穿透已上线：{addr}")
        } else if found_claim.is_some() {
            "请在打开的链接认领 Playit 设备并添加 Custom UDP → 30120 隧道".to_string()
        } else if has_saved_secret {
            format!("Playit 已登录但尚未配置隧道：请点击「Playit网页」前往 playit.gg 添加 Custom UDP（本地端口 {port}），添加后会自动捕获地址")
        } else {
            format!("Playit 后台穿透运行中（目标端口 {port}）")
        };

        Ok((found_claim, found_addr, msg))
    }

    pub fn stop_playit(&self) {
        if let Ok(mut guard) = self.proc_handle.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for SixMPublicTunnel {
    fn drop(&mut self) {
        self.stop_playit();
    }
}

/// Add Windows Firewall inbound UDP allow rule for `port` (elevating via UAC when required).
pub fn open_firewall_rules(port: u16) -> Result<String, String> {
    let rule_name = format!("LarpCity SixM Server UDP {port}");
    let args = [
        "advfirewall",
        "firewall",
        "add",
        "rule",
        &format!("name=\"{rule_name}\""),
        "dir=in",
        "action=allow",
        "protocol=UDP",
        &format!("localport={port}"),
    ];

    if let Ok(out) = Command::new("netsh.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        && out.status.success()
    {
        return Ok(format!("已放行 UDP {port} 入站防火墙规则"));
    }

    let ps_cmd = format!(
        "$p = Start-Process -FilePath 'netsh.exe' -ArgumentList 'advfirewall firewall add rule name=\"{rule_name}\" dir=in action=allow protocol=UDP localport={port}' -Verb RunAs -Wait -PassThru; exit $p.ExitCode"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("调用提权防火墙配置失败: {e}"))?;

    if out.status.success() {
        Ok(format!("已通过管理员权限放行 UDP {port}"))
    } else {
        Err("未完成 UAC 防火墙放行".to_string())
    }
}

pub fn is_private_or_cgnat_ipv4(ip: &str) -> bool {
    let Ok(parsed) = ip.trim().parse::<IpAddr>() else {
        return true;
    };
    let IpAddr::V4(v4) = parsed else {
        return false;
    };
    is_private_or_cgnat_v4(v4)
}

fn is_private_or_cgnat_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 10
        || o[0] == 127
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 100 && (64..=127).contains(&o[1]))
}

pub fn try_extract_playit_claim_url(line: &str) -> Option<String> {
    if line.trim().is_empty() {
        return None;
    }
    claim_url_regex()
        .find(line)
        .map(|m| m.as_str().to_string())
}

pub fn try_extract_playit_tunnel_address(line: &str) -> Option<String> {
    if line.trim().is_empty() {
        return None;
    }
    tunnel_addr_regex()
        .captures(line)
        .or_else(|| tunnel_joinmc_regex().captures(line))
        .or_else(|| tunnel_forward_ip_regex().captures(line))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

pub fn parse_upnp_igd_service(igd_xml: &str, location_url: &str) -> Option<(String, String)> {
    for caps in service_block_regex().captures_iter(igd_xml) {
        let block = caps.get(1)?.as_str();
        let st = service_type_regex()
            .captures(block)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim().to_string())
            .unwrap_or_default();
        let cu = control_url_regex()
            .captures(block)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().trim().to_string())
            .unwrap_or_default();

        if st.is_empty() || cu.is_empty() {
            continue;
        }
        let st_lower = st.to_ascii_lowercase();
        if st_lower.contains("wanipconnection") || st_lower.contains("wanpppconnection") {
            let abs_ctrl = resolve_relative_url(location_url, &cu);
            return Some((st, abs_ctrl));
        }
    }
    None
}

fn resolve_relative_url(base_url: &str, relative: &str) -> String {
    let rel_lower = relative.to_ascii_lowercase();
    if rel_lower.starts_with("http://") || rel_lower.starts_with("https://") {
        return relative.to_string();
    }
    let Some(scheme_end) = base_url.find("://") else {
        return relative.to_string();
    };
    let after_scheme = &base_url[scheme_end + 3..];
    let authority_end = after_scheme
        .find('/')
        .map(|i| scheme_end + 3 + i)
        .unwrap_or(base_url.len());
    let origin = &base_url[..authority_end];
    if relative.starts_with('/') {
        format!("{origin}{relative}")
    } else {
        let dir = match base_url[authority_end..].rfind('/') {
            Some(pos) => &base_url[..authority_end + pos + 1],
            None => return format!("{origin}/{relative}"),
        };
        format!("{dir}{relative}")
    }
}

fn probe_direct_public_ipv4() -> String {
    let endpoints = [
        "http://myip.ipip.net",
        "https://api-ipv4.ip.sb/ip",
        "http://ip-api.com/line/?fields=query",
    ];
    let Ok(agent) = build_http_agent(Some("direct"), Duration::from_secs(5)) else {
        return String::new();
    };
    for ep in endpoints {
        if let Ok(mut resp) = agent.get(ep).call()
            && let Ok(body) = resp.body_mut().read_to_string()
            && let Some(caps) = ipv4_regex().captures(&body)
            && let Some(m) = caps.get(1)
            && let Ok(ip) = m.as_str().parse::<Ipv4Addr>()
        {
            return ip.to_string();
        }
    }
    String::new()
}

fn probe_upnp_igd() -> (String, String, String) {
    let Some(location) = discover_igd_location() else {
        return (String::new(), String::new(), String::new());
    };
    let Ok(agent) = build_http_agent(Some("direct"), Duration::from_secs(4)) else {
        return (String::new(), String::new(), String::new());
    };
    let Ok(mut resp) = agent.get(&location).call() else {
        return (String::new(), String::new(), String::new());
    };
    let Ok(igd_xml) = resp.body_mut().read_to_string() else {
        return (String::new(), String::new(), String::new());
    };
    let Some((service_type, ctrl_url)) = parse_upnp_igd_service(&igd_xml, &location) else {
        return (String::new(), String::new(), String::new());
    };

    let soap = format!(
        "<?xml version=\"1.0\"?>\r\n\
        <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\r\n\
          <s:Body><u:GetExternalIPAddress xmlns:u=\"{service_type}\"/></s:Body>\r\n\
        </s:Envelope>"
    );
    let action = format!("\"{service_type}#GetExternalIPAddress\"");
    let ext_ip = match agent
        .post(&ctrl_url)
        .header("SOAPAction", &action)
        .header("Content-Type", "text/xml; charset=utf-8")
        .send(&soap)
    {
        Ok(mut r) => {
            let body = r.body_mut().read_to_string().unwrap_or_default();
            ext_ip_regex()
                .captures(&body)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().trim().to_string())
                .unwrap_or_default()
        }
        Err(_) => String::new(),
    };

    (ctrl_url, service_type, ext_ip)
}

fn discover_igd_location() -> Option<String> {
    let udp = UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = udp.set_read_timeout(Some(Duration::from_millis(1800)));
    let query = concat!(
        "M-SEARCH * HTTP/1.1\r\n",
        "HOST: 239.255.255.250:1900\r\n",
        "MAN: \"ssdp:discover\"\r\n",
        "MX: 1\r\n",
        "ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n"
    );
    udp.send_to(query.as_bytes(), "239.255.255.250:1900").ok()?;

    let mut buf = [0u8; 4096];
    let (n, _) = udp.recv_from(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.len() >= 9 && trimmed[..9].eq_ignore_ascii_case("LOCATION:") {
            return Some(trimmed[9..].trim().to_string());
        }
    }
    None
}

fn probe_list_site(base_url: &str, proxy: Option<&str>) -> (bool, String) {
    let agent = match build_http_agent(proxy, Duration::from_secs(6)) {
        Ok(a) => a,
        Err(e) => return (false, e),
    };
    let url = format!("{base_url}/api/servers");
    match agent.get(&url).call() {
        Ok(mut resp) => {
            if !resp.status().is_success() {
                return (false, format!("HTTP {}", resp.status().as_u16()));
            }
            let body = resp.body_mut().read_to_string().unwrap_or_default();
            let count = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| {
                    v.get("servers")
                        .and_then(|s| s.as_array())
                        .map(|a| a.len())
                })
                .unwrap_or(0);
            (true, format!("在线房间 {count} 个"))
        }
        Err(e) => (false, e.to_string()),
    }
}

pub fn try_map_upnp_udp_port(
    control_url: &str,
    service_type: &str,
    lan_ip: &str,
    udp_port: u16,
) -> Result<String, String> {
    let soap = format!(
        "<?xml version=\"1.0\"?>\r\n\
        <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\r\n\
          <s:Body><u:AddPortMapping xmlns:u=\"{service_type}\">\r\n\
            <NewRemoteHost></NewRemoteHost>\r\n\
            <NewExternalPort>{udp_port}</NewExternalPort>\r\n\
            <NewProtocol>UDP</NewProtocol>\r\n\
            <NewInternalPort>{udp_port}</NewInternalPort>\r\n\
            <NewInternalClient>{}</NewInternalClient>\r\n\
            <NewEnabled>1</NewEnabled>\r\n\
            <NewPortMappingDescription>LarpCity SixM Server</NewPortMappingDescription>\r\n\
            <NewLeaseDuration>0</NewLeaseDuration>\r\n\
          </u:AddPortMapping></s:Body>\r\n\
        </s:Envelope>",
        xml_escape(lan_ip)
    );
    let agent = build_http_agent(Some("direct"), Duration::from_secs(5))?;
    let action = format!("\"{service_type}#AddPortMapping\"");
    match agent
        .post(control_url)
        .header("SOAPAction", &action)
        .header("Content-Type", "text/xml; charset=utf-8")
        .send(&soap)
    {
        Ok(mut resp) => {
            if resp.status().is_success() {
                Ok(format!("UDP {udp_port} -> {lan_ip}:{udp_port}"))
            } else {
                let err = resp.body_mut().read_to_string().unwrap_or_default();
                Err(format!("HTTP {} {err}", resp.status().as_u16()))
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

fn persist_public_addr_to_server_toml(larp_root: &Path, addr: &str) {
    let mgr = SixMManager::new(larp_root);
    let mut cfg = mgr.load_server_config();
    cfg.public_addr = addr.trim().to_string();
    cfg.public_listing = true;
    let _ = mgr.save_server_config(&cfg);
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn is_valid_pe_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() < 1_000_000 {
        return false;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut hdr = [0u8; 2];
    f.read_exact(&mut hdr).is_ok() && hdr == [0x4D, 0x5A]
}

fn non_empty_opt(s: String) -> Option<String> {
    if s.trim().is_empty() { None } else { Some(s) }
}

/// Run offline deterministic self-checks for `tunnel.rs`.
pub fn run_tunnel_self_check() -> bool {
    if !is_private_or_cgnat_ipv4("192.168.1.3") {
        return false;
    }
    if !is_private_or_cgnat_ipv4("100.64.10.1") {
        return false;
    }
    if is_private_or_cgnat_ipv4("218.58.32.10") {
        return false;
    }

    if try_extract_playit_claim_url("Visit link to setup https://playit.gg/claim/abc123-XYZ")
        != Some("https://playit.gg/claim/abc123-XYZ".to_string())
    {
        return false;
    }
    if try_extract_playit_tunnel_address(
        "tunnel running: mcgraw-snacks.tun.ply.gg:50538 => 127.0.0.1:30120",
    ) != Some("mcgraw-snacks.tun.ply.gg:50538".to_string())
    {
        return false;
    }

    let sample_igd = r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <device><deviceList><device><serviceList>
    <service>
      <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
      <controlURL>/ipc</controlURL>
    </service>
  </serviceList></device></deviceList></device>
</root>"#;

    let parsed = parse_upnp_igd_service(sample_igd, "http://192.168.10.1:1900/igd.xml");
    parsed
        == Some((
            "urn:schemas-upnp-org:service:WANIPConnection:1".to_string(),
            "http://192.168.10.1:1900/ipc".to_string(),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_check_passes() {
        assert!(run_tunnel_self_check());
        assert_eq!(
            try_extract_playit_tunnel_address("ready: foo.gl.at.ply.gg:45123 -> 127.0.0.1:30120"),
            Some("foo.gl.at.ply.gg:45123".to_string())
        );
        assert_eq!(
            try_extract_playit_tunnel_address("tunnel 147.185.221.22:48219 => 127.0.0.1:30120"),
            Some("147.185.221.22:48219".to_string())
        );
    }
}
