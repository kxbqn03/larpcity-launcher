# LarpCity Launcher

LarpCity (GTA 6) 原生 Rust + WebView2 全显卡统一启动器，支持自动识别 NVIDIA / AMD / Intel Arc 显卡并匹配显存与超分通道、Apple 液态玻璃界面、无边框 8 向缩放、游戏内 OSD 性能监控浮窗、44 项 Xbox 全键位映射、SixM 联机控制及启动器本体一键热更新。

## 本地编译

需要 Rust 工具链（`stable`）与 Windows 10/11 SDK（含 WebView2 Runtime）：

```powershell
cargo build --release
```

产物输出路径：`target/release/LarpCity-Launcher.exe`。

## 自动发布新版本

仓库已配置 `.github/workflows/release.yml` 工作流。推送语义化版本标签后将自动运行单元测试、编译 Release `.exe`、生成 `SHA256SUMS.txt` 并发布 GitHub Release；启动器内可直接点击检测并无感热更重启：

```powershell
git tag -a v1.4.0 -m "Release v1.4.0"
git push origin v1.4.0
```
