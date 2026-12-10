use crate::types::{ControlsPayload, SixmHotkeys};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Tuple layout: `(key, label, xbox, cat, classic, modern, hint)`.
pub type KeyDef = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

pub const KEY_DEFS: [KeyDef; 44] = [
    // 移动与步态 (Left Stick)
    ("move_up", "向前移动 / 驾驶油门", "LS ↑", "move", "W", "W", "步行前移；开启键盘驾驶时兼作油门"),
    ("move_down", "向后移动 / 刹车倒车", "LS ↓", "move", "S", "S", "步行后退；开启键盘驾驶时兼作刹车倒车"),
    ("move_left", "向左平移 / 左转向", "LS ←", "move", "A", "A", "步行左移或驾驶车辆左转"),
    ("move_right", "向右平移 / 右转向", "LS →", "move", "D", "D", "步行右移或驾驶车辆右转"),
    ("walk", "按住慢走 (Walk)", "LS 轻推", "move", "G", "CAPSLOCK", "按住将左摇杆幅度按 walk_scale 缩放"),
    // 角色动作、战斗与交互 (Face Buttons / Bumpers / Triggers / System)
    ("sprint", "跳跃 / 确认 / 载具手刹", "Xbox A", "action", "SPACE", "SHIFT", "底层发 A 键：经典预设 Space，现代预设 Shift"),
    ("jump", "近战格斗 / 情景交互", "Xbox X", "action", "B", "SPACE", "底层发 X 键：徒手攻击/翻越，现代预设 Space"),
    ("reload", "下蹲 / 换弹 / 返回", "Xbox B", "action", "CTRL", "R", "底层发 B 键：潜行蹲伏或取消，现代预设 R"),
    ("crouch", "冲刺奔跑 / 载具鸣笛", "Xbox LS", "action", "SHIFT", "CTRL", "底层发 LS 左摇杆下压：奔跑/喇叭"),
    ("confirm", "菜单确认", "Xbox A", "action", "ENTER", "ENTER", "菜单与对话弹窗确认"),
    ("cancel", "菜单返回 / 取消", "Xbox B", "action", "BACKSPACE", "BACKSPACE", "菜单与界面取消返回"),
    ("enter_vehicle", "上车 / 抢车 / 下车", "Xbox Y", "action", "F, E", "F, E", "进入、抢夺或离开载具（兼容 Y 键全场景）"),
    ("interact", "独立交互 / 拾取", "Xbox X", "action", "none", "E", "可选独立交互键；设 E 兼发 D-Pad 右"),
    ("weapon_wheel", "武器与物品轮盘", "Xbox LB", "action", "TAB", "TAB", "按住打开武器轮；配合滚轮切换栏位"),
    ("cover", "进入掩体 / 切轮盘栏位", "Xbox RB", "action", "Q, MOUSE3", "Q, MOUSE3", "步行靠墙掩体、乘车射击或 TAB+滚轮切换栏"),
    ("look_behind", "回头查看", "Xbox RS", "action", "C", "C", "右摇杆下压向后看；未绑鼠标中键也可触发"),
    ("focus", "特殊能力 / 专注", "Xbox LS+RS", "action", "CAPSLOCK", "Z", "同时按压左右摇杆触发角色特殊技能"),
    ("view", "切换视角 / 全景地图", "View", "action", "V, M", "V, M", "循环切镜头距离或打开大地图"),
    ("menu", "打开暂停主菜单", "Menu", "action", "ESC", "ESC", "唤出游戏系统暂停菜单"),
    ("pause", "快捷暂停键", "Menu", "action", "P", "P", "备用系统暂停热键"),
    ("map", "独立大地图快捷键", "View", "action", "none", "M", "快速进入地图界面（可单独绑定）"),
    ("right_stick_mouse", "鼠标直控右摇杆辅助", "RS 摇杆", "action", "ALT", "ALT", "按住配合鼠标模拟 360° 右摇杆（小游戏用）"),
    ("aim_key", "键盘辅助瞄准 / 刹车", "Xbox LT", "action", "Z", "Z", "鼠标右键默认即为 LT 瞄准/倒车"),
    ("shoot_key", "键盘辅助开火 / 油门", "Xbox RT", "action", "X", "X", "鼠标左键默认即为 RT 射击/加速"),
    ("left_stick_drag", "谜题拖拽左摇杆", "谜题 LS", "action", "MOUSE4", "MOUSE4", "撬锁/滑动解谜时按住拖鼠标，松手自动归中"),
    ("right_stick_drag", "谜题拖拽右摇杆", "谜题 RS", "action", "R, MOUSE5", "T, MOUSE5", "屏幕提示右摇杆解谜时按住拖动鼠标"),
    // 地面载具与方向十字键 (Vehicle & D-Pad)
    ("handbrake", "驾驶手刹甩尾", "Xbox A", "vehicle", "SPACE", "SPACE", "汽车/摩托手刹；电影视角下让位自动巡航"),
    ("horn", "驾驶按喇叭", "Xbox LS", "vehicle", "G", "E", "需开启 keyboard_driving，车内替代原按键动作"),
    ("radio_wheel", "车载电台 / 转向灯菜单", "D-Pad ←", "vehicle", "Q", "Q", "驾驶时按住切换电台或车辆快捷菜单"),
    ("headlights", "切换车灯 / 车内低头", "Xbox X", "vehicle", "H", "H", "短按切远近光灯，长按车内俯身躲子弹"),
    ("dpad_up", "方向键 上 (掏出手机)", "D-Pad ↑", "vehicle", "UP, T", "UP, T", "打开主角手机 / 菜单上移"),
    ("dpad_down", "方向键 下 (切角色/缩放)", "D-Pad ↓", "vehicle", "DOWN", "DOWN", "角色切换轮盘 / 雷达缩放 / 菜单下移"),
    ("dpad_left", "方向键 左 (互动/电台)", "D-Pad ←", "vehicle", "LEFT", "LEFT", "情景功能 / 菜单左移"),
    ("dpad_right", "方向键 右 (环境互动)", "D-Pad →", "vehicle", "RIGHT", "RIGHT", "上下文互动 / 菜单右移"),
    // 飞行器驾驶舱 (飞机 / 直升机 10 键完整映射)
    ("flight_throttle_up", "飞机加油门 / 爬升", "飞行 RT", "flight", "NUMADD", "W, NUMADD", "固定翼加速 / 直升机升空（左键亦可）"),
    ("flight_throttle_down", "飞机收油门 / 降落", "飞行 LT", "flight", "NUMSUBTRACT", "S, NUMSUBTRACT", "固定翼减速 / 直升机下降（右键亦可）"),
    ("flight_yaw_left", "飞机左偏航 (尾舵)", "飞行 X", "flight", "Q, NUM7", "Q, NUM7", "方向舵左偏航"),
    ("flight_yaw_right", "飞机右偏航 (尾舵)", "飞行 B", "flight", "E, NUM9", "E, NUM9", "方向舵右偏航"),
    ("flight_pitch_down", "飞机压机头俯冲", "飞行 LS ↑", "flight", "W, NUM8", "UP, NUM8", "机头向下俯冲"),
    ("flight_pitch_up", "飞机拉机头爬升", "飞行 LS ↓", "flight", "S, NUM5", "DOWN, NUM5", "机头上仰拉升"),
    ("flight_roll_left", "飞机左滚转侧倾", "飞行 LS ←", "flight", "A, NUM4", "A, NUM4", "左翼压低左滚转"),
    ("flight_roll_right", "飞机右滚转侧倾", "飞行 LS →", "flight", "D, NUM6", "D, NUM6", "右翼压低右滚转"),
    ("flight_fire", "机载武器开火", "飞行 RB", "flight", "SPACE, NUM0", "SPACE, NUM0", "战斗机/武装直升机机炮导弹"),
    ("flight_gear", "收放起落架", "飞行 L3", "flight", "G", "G", "起飞或降落时收放机轮"),
];

pub struct ControlsIniManager {
    larp_root: PathBuf,
    controls_ini_path: PathBuf,
    example_ini_path: PathBuf,
}

impl ControlsIniManager {
    pub fn new(larp_root: &Path) -> Self {
        Self {
            larp_root: larp_root.to_path_buf(),
            controls_ini_path: larp_root.join("controls.ini"),
            example_ini_path: larp_root.join("controls.example.ini"),
        }
    }

    pub fn larp_root(&self) -> &Path {
        &self.larp_root
    }

    pub fn controls_ini_path(&self) -> &Path {
        &self.controls_ini_path
    }

    pub fn example_ini_path(&self) -> &Path {
        &self.example_ini_path
    }

    pub fn exists_on_disk(&self) -> bool {
        self.controls_ini_path.is_file()
    }

    pub fn apply_preset(&self, preset: &str) -> ControlsPayload {
        let modern = preset.trim().eq_ignore_ascii_case("modern");
        let mut bindings = BTreeMap::new();
        for &(key, _, _, _, classic, modern_val, _) in &KEY_DEFS {
            bindings.insert(
                key.to_string(),
                if modern { modern_val } else { classic }.to_string(),
            );
        }

        ControlsPayload {
            profile: if modern { "modern" } else { "classic" }.to_string(),
            sensitivity: "1.0".to_string(),
            ads_sensitivity: "1.0".to_string(),
            walk_scale: "0.4".to_string(),
            stick_drag_range: "400".to_string(),
            keyboard_driving: true,
            vehicle_auto_center: true,
            invert_y: false,
            wheel_invert: false,
            lmb_melee: false,
            flight_mouse: false,
            bindings,
            sixm: Self::load_sixm_hotkeys(),
        }
    }

    pub fn load(&self) -> ControlsPayload {
        let mut payload = self.apply_preset("classic");
        let src = if self.controls_ini_path.is_file() {
            Some(&self.controls_ini_path)
        } else if self.example_ini_path.is_file() {
            Some(&self.example_ini_path)
        } else {
            None
        };

        if let Some(path) = src
            && let Ok(raw_text) = fs::read_to_string(path)
        {
            let clean = raw_text.trim_start_matches('\u{feff}');
            for raw in clean.lines() {
                let mut t = raw.trim();
                if t.is_empty() || t.starts_with(';') || t.starts_with('#') {
                    continue;
                }
                if let Some(semi) = t.find(';') {
                    t = t[..semi].trim();
                }
                let Some(eq) = t.find('=') else {
                    continue;
                };
                if eq == 0 {
                    continue;
                }
                let k = t[..eq].trim().to_ascii_lowercase();
                let v = t[eq + 1..].trim().to_string();
                match k.as_str() {
                    "profile" => payload.profile = v,
                    "sensitivity" => payload.sensitivity = v,
                    "ads_sensitivity" => payload.ads_sensitivity = v,
                    "walk_scale" => payload.walk_scale = v,
                    "stick_drag_range" => payload.stick_drag_range = v,
                    "invert_y" => {
                        payload.invert_y = v == "1" || v.eq_ignore_ascii_case("true");
                    }
                    "wheel_invert" => {
                        payload.wheel_invert = v == "1" || v.eq_ignore_ascii_case("true");
                    }
                    "vehicle_auto_center" => {
                        payload.vehicle_auto_center =
                            !(v == "0" || v.eq_ignore_ascii_case("false"));
                    }
                    "keyboard_driving" => {
                        payload.keyboard_driving =
                            !(v == "0" || v.eq_ignore_ascii_case("false"));
                    }
                    "lmb_melee" => {
                        payload.lmb_melee = v == "1" || v.eq_ignore_ascii_case("true");
                    }
                    "flight_mouse" => {
                        payload.flight_mouse = v == "1" || v.eq_ignore_ascii_case("true");
                    }
                    _ => {
                        payload.bindings.insert(k, v);
                    }
                }
            }
        }

        payload.sixm = Self::load_sixm_hotkeys();
        payload
    }

    pub fn save(&self, payload: &ControlsPayload) -> Result<(), String> {
        let non_empty_or = |val: &str, default: &str| -> String {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                default.to_string()
            } else {
                trimmed.to_string()
            }
        };

        let mut ordered_keys: Vec<(String, String)> = vec![
            ("profile".into(), non_empty_or(&payload.profile, "classic")),
            ("sensitivity".into(), non_empty_or(&payload.sensitivity, "1.0")),
            ("ads_sensitivity".into(), non_empty_or(&payload.ads_sensitivity, "1.0")),
            ("walk_scale".into(), non_empty_or(&payload.walk_scale, "0.4")),
            ("stick_drag_range".into(), non_empty_or(&payload.stick_drag_range, "400")),
            ("invert_y".into(), if payload.invert_y { "1" } else { "0" }.into()),
            ("wheel_invert".into(), if payload.wheel_invert { "1" } else { "0" }.into()),
            (
                "vehicle_auto_center".into(),
                if payload.vehicle_auto_center { "1" } else { "0" }.into(),
            ),
            (
                "keyboard_driving".into(),
                if payload.keyboard_driving { "1" } else { "0" }.into(),
            ),
            ("lmb_melee".into(), if payload.lmb_melee { "1" } else { "0" }.into()),
            ("flight_mouse".into(), if payload.flight_mouse { "1" } else { "0" }.into()),
        ];

        let mut all_values: BTreeMap<String, String> = ordered_keys.iter().cloned().collect();
        for (k, v) in &payload.bindings {
            let norm_k = k.trim().to_ascii_lowercase();
            if norm_k.is_empty() {
                continue;
            }
            let norm_v = non_empty_or(v, "none");
            if !all_values.contains_key(&norm_k) {
                ordered_keys.push((norm_k.clone(), norm_v.clone()));
            }
            all_values.insert(norm_k, norm_v);
        }

        let template_path = if self.controls_ini_path.is_file() {
            Some(&self.controls_ini_path)
        } else if self.example_ini_path.is_file() {
            Some(&self.example_ini_path)
        } else {
            None
        };

        let mut out_lines: Vec<String> = Vec::new();
        let mut written: HashSet<String> = HashSet::new();

        if let Some(tpl) = template_path
            && let Ok(raw_text) = fs::read_to_string(tpl)
        {
            for raw in raw_text.trim_start_matches('\u{feff}').lines() {
                let raw_clean = raw.trim_end_matches('\r');
                let trim = raw_clean.trim();
                let mut commented = false;
                let mut probe = trim;
                if trim.starts_with(';') {
                    commented = true;
                    probe = trim.trim_start_matches(';').trim();
                }
                if let Some(eq) = probe.find('=')
                    && eq > 0
                {
                    let k = probe[..eq].trim().to_ascii_lowercase();
                    if let Some(mapped) = all_values.get(&k) {
                        let allow_uncomment = !commented
                            || matches!(
                                k.as_str(),
                                "ads_sensitivity"
                                    | "walk_scale"
                                    | "lmb_melee"
                                    | "stick_drag_range"
                                    | "flight_mouse"
                            )
                            || k.starts_with("flight_");
                        if allow_uncomment {
                            out_lines.push(format!("{k} = {mapped}"));
                            written.insert(k);
                            continue;
                        }
                    }
                }
                out_lines.push(raw_clean.to_string());
            }
        } else {
            out_lines.push("; Custom Keyboard & Mouse Configuration for LarpCity (controls.ini)".into());
        }

        for (k, _) in &ordered_keys {
            if !written.contains(k)
                && let Some(v) = all_values.get(k)
            {
                out_lines.push(format!("{k} = {v}"));
                written.insert(k.clone());
            }
        }

        if let Some(parent) = self.controls_ini_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败: {e}", parent.display()))?;
        }
        let body = format!("{}\r\n", out_lines.join("\r\n"));
        fs::write(&self.controls_ini_path, body)
            .map_err(|e| format!("写入 {} 失败: {e}", self.controls_ini_path.display()))?;
        Ok(())
    }

    pub fn load_sixm_hotkeys() -> SixmHotkeys {
        let mut cfg = SixmHotkeys {
            menu_key: "INSERT".to_string(),
            console_key: "HOME".to_string(),
            ride_key: "K".to_string(),
        };
        let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") else {
            return cfg;
        };
        let keys_file = PathBuf::from(local_app_data)
            .join("larp")
            .join("mods-data")
            .join("sixm")
            .join("keys.txt");
        let Ok(raw_text) = fs::read_to_string(keys_file) else {
            return cfg;
        };
        for raw in raw_text.lines() {
            let Some((k, v)) = raw.split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_ascii_uppercase();
            if val.is_empty() {
                continue;
            }
            match key.as_str() {
                "menu" => cfg.menu_key = val,
                "console" => cfg.console_key = val,
                "ride" => cfg.ride_key = val,
                _ => {}
            }
        }
        cfg
    }

    pub fn save_sixm_hotkeys(hotkeys: &SixmHotkeys) -> Result<(), String> {
        let menu = if hotkeys.menu_key.trim().is_empty() {
            "INSERT".to_string()
        } else {
            hotkeys.menu_key.trim().to_ascii_uppercase()
        };
        let console = if hotkeys.console_key.trim().is_empty() {
            "HOME".to_string()
        } else {
            hotkeys.console_key.trim().to_ascii_uppercase()
        };
        let ride = if hotkeys.ride_key.trim().is_empty() {
            "K".to_string()
        } else {
            hotkeys.ride_key.trim().to_ascii_uppercase()
        };
        if menu == console || menu == ride || console == ride {
            return Err("联机菜单、控制台与搭车快捷键不能设为同一个按键。".to_string());
        }
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| "无法获取 LOCALAPPDATA 环境变量".to_string())?;
        let sixm_dir = PathBuf::from(local_app_data)
            .join("larp")
            .join("mods-data")
            .join("sixm");
        fs::create_dir_all(&sixm_dir)
            .map_err(|e| format!("创建目录 {} 失败: {e}", sixm_dir.display()))?;
        let content = format!("menu={menu}\nconsole={console}\nride={ride}\n");
        let path = sixm_dir.join("keys.txt");
        fs::write(&path, content)
            .map_err(|e| format!("写入 {} 失败: {e}", path.display()))
    }
}

pub fn run_controls_roundtrip_self_test() -> bool {
    if KEY_DEFS.len() != 44 || KEY_DEFS.iter().any(|d| d.2.trim().is_empty()) {
        return false;
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_dir =
        std::env::temp_dir().join(format!("LarpCtrlTest_{}_{nanos}", std::process::id()));

    let ok = (|| {
        fs::create_dir_all(&tmp_dir).ok()?;
        let mgr = ControlsIniManager::new(&tmp_dir);
        let mut payload = mgr.apply_preset("modern");
        payload.walk_scale = "0.55".to_string();
        payload
            .bindings
            .insert("sprint".to_string(), "SHIFT".to_string());
        payload
            .bindings
            .insert("jump".to_string(), "SPACE".to_string());
        mgr.save(&payload).ok()?;

        let reloaded_mgr = ControlsIniManager::new(&tmp_dir);
        let reloaded = reloaded_mgr.load();
        Some(
            reloaded_mgr.exists_on_disk()
                && reloaded.profile == "modern"
                && reloaded.walk_scale == "0.55"
                && reloaded.bindings.get("sprint").map(String::as_str) == Some("SHIFT")
                && reloaded.bindings.get("jump").map(String::as_str) == Some("SPACE"),
        )
    })()
    .unwrap_or(false);

    let _ = fs::remove_dir_all(&tmp_dir);
    ok
}
