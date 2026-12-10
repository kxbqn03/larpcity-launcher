<div align="center">

# LarpCity Launcher

**GTA 6 / LarpCity 原生 Rust + WebView2 Apple 液态玻璃全显卡统一控制台**

[![Release](https://img.shields.io/github/v/release/kxbqn03/larpcity-launcher?display_name=tag&style=for-the-badge&color=111111&labelColor=2b2d3c)](https://github.com/kxbqn03/larpcity-launcher/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/kxbqn03/larpcity-launcher/total?style=for-the-badge&color=2ea043&labelColor=2b2d3c)](https://github.com/kxbqn03/larpcity-launcher/releases)
[![Build CI](https://img.shields.io/github/actions/workflow/status/kxbqn03/larpcity-launcher/release.yml?branch=main&style=for-the-badge&label=CI%20Build&labelColor=2b2d3c)](https://github.com/kxbqn03/larpcity-launcher/actions/workflows/release.yml)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024%20%7C%20~3.1MB-orange?style=for-the-badge&logo=rust&labelColor=2b2d3c)](#本地编译与自动发版)
[![Platform](https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-0078D6?style=for-the-badge&logo=windows11&labelColor=2b2d3c)](https://github.com/kxbqn03/larpcity-launcher/releases/latest)

<p>
  零黑屏 <b>41 ms</b> 首帧冷启动 · 全显卡（NVIDIA / AMD / Intel Arc）自动分级 · Apple 液态玻璃无边框 UI · 游戏内实测 OSD 浮窗 · SixM 联机开房 / Playit 公网穿透 / 房间密码保护 · 44 项 Xbox 全键位映射 · 无损更新与本体一键热更
</p>

<img src="docs/screenshots/01-home.png" alt="LarpCity Launcher Home - Apple Liquid Glass UI" width="100%" />

</div>

---

## 核心特性 Highlights

| 模块 | 核心能力 |
| :--- | :--- |
| **原生极速内核** | 纯 Rust (`tao` + `wry` WebView2 + `ureq NativeTls`) 单文件约 `3.1 MB`，零黑屏 `41 ms` 首帧秒开；无边框支持 **四边/四角拉伸**、**全边沿与空白区拖拽移动** 及上沿双击最大化。 |
| **全显卡单端自适应** | 无需再区分 A 卡 / N 卡包！开机通过注册表 + DXGI 显存探测自动识别 **RTX 5090 / 4090 / 4070 / 4060、RX 9070 / 7900 / 6750 GRE / 6600、Intel Arc**，自动匹配 `DLSS / FSR 3.1 / XeSS`、显存流预算、`1K / 2K / 4K` 与 `#4585` 防闪退保护。 |
| **SixM 联机开房 + 加密房** | 内置 `SixM` 汉化防冲突桥接（`INSERT / HOME / K`），屏蔽 Clash TUN `198.18.0.1` 假 IP 精准读取真实局域网，支持 **Playit 公网穿透独立开关**（开启即连、一键开房自动拉起隧道、自动捕获 `.ply.gg:端口` 并热重载）、**`passguard` Luau 房间密码保护**（`/pass <密码>` 解锁 + 错误踢出）及一键复制含证书指纹的微信/QQ 好友邀请。 |
| **游戏内实测 OSD 浮窗** | `Alt+F12` 全局呼出 Win32 点击穿透悬浮窗：NVIDIA `NVML` + AMD `ADL2` + `PawnIO`（AMDFamily17 / IntelMSR / RyzenSMU）直读 CPU/GPU 温度、热点、功耗、实时帧率与显存。 |
| **44 项 Xbox 全键位映射** | 覆盖步行 / 载具 / 十字键 / 10 项飞行器操作与 3 项 SixM 热键，支持「经典 PC / 现代 FPS」预设切换、实时录制按键与多备用键追加写入 `controls.ini`。 |
| **无损更新与本体热更** | LarpCity 运行库更新自动快照保护 `data / cache / mods / sixm-server`，逐行正则核验官方 `SHA-256`；启动器本体直连本仓库 Releases，验签 `MZ` 头 + `SHA256SUMS.txt` 后原子 `.exe` 替换自动重启。 |

---

## 界面预览 Screenshots

<table>
  <tr>
    <td width="50%">
      <img src="docs/screenshots/02-multiplayer.png" alt="SixM 联机与开房加密" />
      <p align="center"><b>SixM 联机中心</b> · 房间密码、Playit 开关与好友一键邀请</p>
    </td>
    <td width="50%">
      <img src="docs/screenshots/03-config-optimize.png" alt="全显卡智能优化" />
      <p align="center"><b>全显卡优化矩阵</b> · 温控档位、1K/2K/4K 与满血显存策略</p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/screenshots/04-config-dynamic.png" alt="动态配置中心" />
      <p align="center"><b>动态配置中心</b> · `options.ini / settings.ini / LARP_*` 双语对照</p>
    </td>
    <td width="50%">
      <img src="docs/screenshots/05-config-keymap.png" alt="44项 Xbox GTA6 键位映射" />
      <p align="center"><b>Xbox 全键位映射</b> · 44 项动作/驾驶/飞行器键位实时录制</p>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/screenshots/06-updates.png" alt="无损更新与本体热更" />
      <p align="center"><b>无损更新与本体热更</b> · 缓存保护、版本快照回滚与本体自更新</p>
    </td>
    <td width="50%">
      <img src="docs/screenshots/01-home.png" alt="罪恶都市主页" />
      <p align="center"><b>Apple 液态玻璃主页</b> · 双层无闪轮播、单双人隔离与实时遥测</p>
    </td>
  </tr>
</table>

---

## 全显卡自动分级矩阵 Auto GPU Tiering

| 显存档位 | 典型显卡示例 | 自动推荐控制台 / 分辨率 | 默认超分通道 | 流预算 / Mips / 预加载线程 |
| :--- | :--- | :--- | :--- | :--- |
| **旗舰档 (`>= 15 GB`)** | RTX 5090 / 4090 / 4080、RX 7900 XTX / XT / 9070 XT | `series-x` · `2560×1440` | `DLSS` / `FSR 3.1` | `default` · `1024 MB` · `8 线程` |
| **中高档 (`>= 9.5 GB`)** | RX 6750 GRE 10GB / 6700 XT、RTX 4070 / 3080 | `series-s` · `1920×1080` | `DLSS` / `FSR 3.1` | `default` · `512 MB` · `6 线程` |
| **主流档 (`<= 8 GB`)** | RTX 4060 / 3060 Ti、RX 6600 XT、Intel Arc | `series-s` · `1920×1080` | `DLSS` / `FSR 3.1` / `XeSS` | 自适应守卫 · `256 MB` · N卡 `1` / A卡 `4` |

---

## 快速开始 Quick Start

1. 前往 [Releases 最新版本](https://github.com/kxbqn03/larpcity-launcher/releases/latest) 下载 `LarpCity-Launcher.exe`。
2. 放入你的 `Larp\` 游戏根目录（含 `bin\larp.exe`），直接双击运行。
3. 后续发布新版本时，打开顶部 **「更新 → 启动器本体 → 更新并重启」** 即可自动完成下载、SHA-256 校验并无感重启升级。

### 联机开房 & 房间加密 3 步指引

1. 在「联机」页填写 **房间名称** 与可选 **房间密码（留空公开）**。
2. 如无公网 IPv4：打开 **`公网穿透 (Playit)`** 开关，点 **`Playit网页`** 在 `playit.gg` 添加一条免费 **Other software → UDP → 本地端口 `30120`** 隧道（或在输入框直接填入 `.ply.gg:端口` 点 **`保存`**）。
3. 点击 **`一键开房`**，再点 **`邀请朋友`** 一键复制包含房间名、地址、`join ...` 指纹指令及密码的邀请文案发给好友；好友进房后若开启了加密，按 `T` 或 `HOME` 输入 `/pass <密码>` 即可解锁进入正常世界。

---

## 系统架构 Architecture

```mermaid
flowchart LR
    UI["WebView2 Apple 液态玻璃 UI<br/>(larpcity-liquid-glass.html)"] <-->|"__larpRecv 队列 / JSON IPC"| RPC["Rust 核心调度层<br/>(rpc.rs / main.rs / Win32 HTCAPTION)"]
    RPC --> CFG["全卡自适应 & 配置翻译<br/>(config / adaptive / translator / controls)"]
    RPC --> OSD["Win32 分层点击穿透 OSD<br/>(NVML / ADL2 / PawnIO)"]
    RPC --> SIXM["SixM 联机与隧道<br/>(bridge / sixm / passguard / playit)"]
    RPC --> UPD["版本管理与本体热更<br/>(version.rs / self_update.rs / SHA-256)"]
    UPD <-->|"HTTPS + 镜像回退"| GH["GitHub Releases<br/>(@kxbqn03/larpcity-launcher)"]
```

---

## 本地编译与自动发版

**环境要求**：Windows 10/11 + Rust 工具链（`stable`，支持 Edition 2024）+ Windows SDK（`rc.exe`）。

```powershell
# 运行全量单元测试
cargo test --bin LarpCity-Launcher

# 编译优化单文件 Release（产物：target/release/LarpCity-Launcher.exe）
cargo build --release
```

本仓库配置了 [`.github/workflows/release.yml`](.github/workflows/release.yml) 自动化流水线，推送任意 `v*` 标签即自动运行全量测试、编译 Windows x64 Release、生成 `SHA256SUMS.txt` 并发布 GitHub Release：

```powershell
git tag -a v1.4.3 -m "Release v1.4.3"
git push origin v1.4.3
```

---

## 致谢与关联仓库 Credits

本项目围绕并整合以下优秀的开源与社区项目构建，特此致谢：

- [@larpcity/larp](https://github.com/larpcity/larp) — LarpCity 核心运行库与官方版本发布源
- [@traidy2222/sixm](https://github.com/traidy2222/sixm) — SixM GTA 6 多人联机模组、Luau 脚本宿主与联机服务列表
- [@playit-cloud/playit-agent](https://github.com/playit-cloud/playit-agent) — 免公网 IP 的 Playit UDP 穿透客户端
- [@tauri-apps/wry](https://github.com/tauri-apps/wry) & [@tauri-apps/tao](https://github.com/tauri-apps/tao) — Rust 原生跨平台 WebView2 与桌面窗口框架
- [@namazso/PawnIO](https://github.com/namazso/PawnIO) — 安全低开销的硬件 CPU 传感器内核驱动支持
- [@kxbqn03/larpcity-launcher](https://github.com/kxbqn03/larpcity-launcher) — 本项目主仓库与自动化发版中心
