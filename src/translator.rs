use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use ureq::{Agent, Proxy};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::w;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CachedTranslationItem {
    #[serde(rename = "EnSource", alias = "enSource", alias = "en_source")]
    pub en_source: String,
    #[serde(rename = "ZhTitle", alias = "zhTitle", alias = "zh_title")]
    pub zh_title: String,
    #[serde(rename = "ZhDesc", alias = "zhDesc", alias = "zh_desc")]
    pub zh_desc: String,
}

pub const BUILTIN_ENTRIES: &[(&str, &str, &str)] = &[
    // options.ini
    (
        "frame_rate",
        "目标帧率上限",
        "游戏每秒瞄准的目标帧数（30 / 40 / 60）。优先级高于 F10 菜单设定，设为 30 配合 2x 帧生成可实现低温静音稳 60。",
    ),
    (
        "stream_budget",
        "流式纹理显存预算 (MB)",
        "限制游戏动态加载纹理与几何体的显存预算（MB）。显存吃紧时设低可防爆显存（如 2500～3000），过低会引起远处贴图反复加载。",
    ),
    (
        "fsr_fg_version",
        "FSR 帧生成版本",
        "指定 AMD FSR 帧生成动态库版本（如 3.1 或 default 由兼容层自动挑选）。",
    ),
    // settings.ini [picture]
    (
        "language",
        "界面语言",
        "兼容层 F10 菜单、F9 性能浮窗与诊断提示的显示语言（立即生效，LARP_LANGUAGE 优先级更高）。",
    ),
    (
        "resolution",
        "输出分辨率",
        "游戏窗口与后备缓冲的输出尺寸；内部分辨率按超分比例缩放。修改后需下次启动生效。",
    ),
    (
        "upscaler",
        "超分辨率引擎",
        "替换原版 2/3 内置缩放：可选 NVIDIA DLSS、AMD FSR（自动选 FSR4 或 3.1）或 DittoSR；立即生效。",
    ),
    (
        "upscaler_mode",
        "超分渲染档位",
        "启用 DLSS / FSR / DittoSR 时的内部渲染比例：质量 66.7%、平衡 58%、性能 50%、超级性能 33.3%，原生 100% 仅作抗锯齿。",
    ),
    (
        "upscaler_sharpening",
        "超分锐化强度",
        "对超分画面施加的锐化力度（FSR 使用自带锐化，DLSS 使用 NIS 锐化）；0.2～0.3 清晰不过锐。",
    ),
    (
        "hud_placement",
        "超宽屏雷达位置",
        "实验性选项：超宽屏分辨率下小地图/HUD 的居中或贴边布局，立即生效。",
    ),
    (
        "hud_scale",
        "雷达 HUD 缩放比例",
        "实验性选项：调整左下角小地图 HUD 的缩放比例（50%～150%），立即生效。",
    ),
    (
        "exposure",
        "画面曝光偏移 (EV)",
        "实时微调成品画面的整体亮度/曝光偏移（-2.0 到 +2.0 EV），无需重启即可观察明暗变化。",
    ),
    (
        "frame_generation",
        "帧生成倍帧模式",
        "在真实渲染帧之间插入 1～5 帧合成帧（2x 到 6x；FSR/DittoSR 为 2x）。需先开启 DLSS、FSR 或 DittoSR 超分。",
    ),
    (
        "frame_generator",
        "帧生成引擎",
        "选择插帧驱动后端：NVIDIA DLSS 帧生成、AMD FSR 帧生成、MVFG（跨显卡通用，最高 6x）或 DittoSR。",
    ),
    (
        "reflex",
        "NVIDIA Reflex 低延迟",
        "延后每帧游戏 Tick 采样以压缩操作延迟，boost 档还会锁定显卡高频运行（仅 N 卡生效）。",
    ),
    (
        "antilag2",
        "AMD Anti-Lag 2 低延迟",
        "降低 AMD 显卡输入到显示的帧队列延迟；开启帧生成时会自动让位避免冲突。",
    ),
    (
        "texture_detail",
        "流式纹理精细度",
        "整体下调贴图 Mip 等级（full 完整 / 降 1 级 / 降 2 级）。每降 1 级可大幅减少近处高精度贴图显存占用。",
    ),
    (
        "nvapi_cvv",
        "NVAPI CPU 可见显存 (CVV)",
        "为支持 Resizable BAR 的 RTX 显卡在缺少 D3D12 GPU_UPLOAD 时启用 NVAPI 显存直传；重启生效。",
    ),
    (
        "first_person",
        "实验性第一人称视角",
        "切换步行与驾驶时的第一人称角色视角（按 F7 也可热切换，仅 1.0.2.1 有效）。",
    ),
    (
        "scaling_mode",
        "原生渲染缩放比",
        "关闭外置超分时游戏自带的内置渲染分辨率比例（1/2 ～ 1/1）；启用 DLSS/FSR 时由超分档位接管。",
    ),
    (
        "taa",
        "时间性抗锯齿 (TAA)",
        "控制游戏自带 TAA2（0 关，>0 开）。开启 DLSS/FSR/DittoSR 时会自动走 FidelityFX 路径，建议保持 default。",
    ),
    (
        "motion_blur",
        "动态模糊开关",
        "控制高速驾驶或转镜头时的动态模糊效果（off 关闭可让画面更干爽锐利）。",
    ),
    (
        "motion_blur_limit",
        "动态模糊最大长度",
        "限制动态模糊拖影的最大像素长度（默认 16），立即生效。",
    ),
    (
        "motion_blur_scale",
        "动态模糊强度系数",
        "控制动态模糊拖影强度的缩放倍率（默认 1），立即生效。",
    ),
    (
        "gamma",
        "画面伽马 (Gamma)",
        "调整整体画面伽马曲线；游戏默认值为 15（对应 2.4 标准伽马）。",
    ),
    (
        "sync_interval",
        "垂直同步间隔 (VSync)",
        "每个显示器刷新周期锁帧间隔（1～4）；仅当 frame_rate=0 时控制帧率。",
    ),
    // settings.ini [untested]
    (
        "desired_fps",
        "游戏内部期望帧率",
        "供标题内部读取的辅助目标帧率提示（实测主要仍受 frame_rate 控制）。",
    ),
    (
        "directional_shadow_quality",
        "太阳光影质量",
        "控制太阳实时方向阴影贴图与过滤精度（low 到 ultra），修改后立即重建渲染资源。",
    ),
    (
        "global_illumination_quality",
        "全局光照质量 (GI)",
        "控制场景间接光照与环境漫反射精细度（low 到 ultra），修改后立即生效。",
    ),
    (
        "graphics_quality_preset",
        "内置画质预设编号",
        "游戏自带预设编号（0～3），当前版本未发现直接读取逻辑。",
    ),
    (
        "lighting_quality",
        "综合光照质量",
        "控制场景综合光源渲染细节（low 到 ultra），立即生效。",
    ),
    (
        "local_shadow_quality",
        "局部光源阴影质量",
        "控制路灯、车灯、室内灯光等局部阴影分辨率（low 到 ultra）。",
    ),
    (
        "mirror_quality",
        "镜面反射质量",
        "控制后视镜与室内镜子的实时反射渲染精细度（low 到 ultra）。",
    ),
    (
        "particle_quality",
        "粒子特效质量",
        "控制烟雾、火花、尾气等粒子系统渲染密度与质量（low 到 ultra）。",
    ),
    (
        "reflection_quality",
        "综合反射质量",
        "控制水面、玻璃、车身油漆等场景反射精细度（low 到 ultra）。",
    ),
    (
        "subsurface_scatter_quality",
        "次表面散射质量 (SSS)",
        "控制人物皮肤、植被透光等次表面散射着色的精细度（low 到 ultra）。",
    ),
    (
        "tessellation",
        "曲面细分等级",
        "控制地面、植被等几何表面曲面细分细致度（low 到 ultra）。",
    ),
    (
        "texture_quality",
        "内置纹理质量",
        "标题内部纹理分级字段（目前显存控流主要由 stream_budget 与 texture_detail 控制）。",
    ),
    (
        "volumetrics_quality",
        "体积效果质量 (雾/丁达尔)",
        "控制体积雾、体积云与光柱（God Rays）采样精度的总档位（low 到 ultra）。",
    ),
    (
        "water_quality",
        "水体渲染质量",
        "控制海洋、泳池水体的总体渲染效果档位（low 到 ultra）。",
    ),
    (
        "async_compute_enabled",
        "异步计算队列",
        "允许引擎将兼容着色任务放到 GPU Async Compute 队列并行执行，可提升显卡利用率。",
    ),
    (
        "alpha_transmission",
        "半透/树叶透光质量",
        "控制树叶、布料等薄表面的光线透射着色质量（low 到 ultra）。",
    ),
    (
        "bvh_quality",
        "光追加速结构质量 (BVH)",
        "控制光追包围盒层次结构细节（low 到 ultra），直接影响光线追踪 CPU/GPU 构建开销。",
    ),
    (
        "damage_models_enabled",
        "载具与物体损伤模型",
        "控制碰撞后的车身形变与物体破损物理表现开关（on / off）。",
    ),
    (
        "decal_quality",
        "贴花渲染质量",
        "控制弹孔、轮胎印、墙面涂鸦与地面水渍贴花的密度与保留数（low 到 ultra）。",
    ),
    (
        "decoration_resolution_shift",
        "装饰贴图分辨率降采样",
        "将装饰性贴图按 2 的幂次降分辨率（0 原清 ～ 3 极简，可省显存）。",
    ),
    (
        "deepsurface_quality",
        "深层地表形变质量",
        "控制沙地、泥地、浅雪等可被轮胎/脚步压出凹痕的地表精细度（low 到 ultra）。",
    ),
    (
        "directional_screen_space_shadow_quality",
        "太阳屏幕空间阴影 (SSSS)",
        "控制太阳接触阴影与精细凹凸投影精度（0 到 3）。",
    ),
    (
        "fur_display_quality",
        "动物毛发显示质量",
        "控制猫狗等动物毛发渲染精度（low 到 ultra）。",
    ),
    (
        "grass_lod",
        "草地细节绘制距离",
        "倍率缩放草地渲染距离（0.25～4，1 为默认；大幅拉高会明显增加显卡负载）。",
    ),
    (
        "hair_gpu_memory_budget",
        "角色发丝显存预算",
        "分配给角色高精发丝系统（Strand Hair）的 GPU 显存档位（low 到 ultra）。",
    ),
    (
        "hair_simulation_quality",
        "发丝物理模拟质量",
        "控制风吹/跑动时头发物理摆动的模拟精细度（low 到 ultra）。",
    ),
    (
        "lod_scale",
        "全场景物体细节距离",
        "整体缩放建筑物与道具高精模型的切换距离（0.25～4）；飞天高空视距关键项。",
    ),
    (
        "tex_lod_scale_global",
        "全局贴图视距缩放",
        "整体缩放各类型贴图的清晰加载距离（0.25～4）。",
    ),
    (
        "tex_lod_scale_mat_high",
        "高精材质贴图视距",
        "缩放高精度材质贴图的加载距离比例（0.0625～1）。",
    ),
    (
        "tex_lod_scale_mat_med",
        "中精材质贴图视距",
        "缩放中等精度材质贴图的加载距离比例（0.125～2）。",
    ),
    (
        "tex_lod_scale_mat_low",
        "低精材质贴图视距",
        "缩放基础远景材质贴图的加载距离比例（0.25～4）。",
    ),
    (
        "tex_lod_scale_buildings",
        "建筑物贴图视距",
        "缩放城市大楼贴图清晰保持的距离（0.25～4）。",
    ),
    (
        "tex_lod_scale_objects",
        "地面道具贴图视距",
        "缩放街景道具、护栏、广告牌等贴图保持距离（0.25～4）。",
    ),
    (
        "tex_lod_scale_hd",
        "高清模型贴图视距",
        "缩放挂载在父物体上的高清模型贴图加载距离（0.25～4）。",
    ),
    (
        "tex_lod_scale_orphan_hd",
        "独立高清模型贴图视距",
        "缩放无父节点的独立高清模型贴图加载距离（0.25～4）。",
    ),
    (
        "tex_lod_scale_lod",
        "普通远景贴图视距",
        "缩放一般远景模型的贴图切换距离（0.5～8）。",
    ),
    (
        "tex_lod_scale_slod1",
        "极远景 Level 1 贴图视距",
        "缩放一级超远景（SLOD1）城市轮廓贴图加载距离（1～16）。",
    ),
    (
        "tex_lod_scale_slod2",
        "极远景 Level 2 贴图视距",
        "缩放二级超远景（SLOD2）城市贴图加载距离（2～32）。",
    ),
    (
        "tex_lod_scale_slod3",
        "极远景 Level 3 贴图视距",
        "缩放三级超远景（SLOD3）天际线贴图加载距离（4～64）。",
    ),
    (
        "tex_lod_scale_slod4",
        "极远景 Level 4 贴图视距",
        "缩放四级超远景（SLOD4）高空俯瞰贴图距离（8～128）。",
    ),
    (
        "small_cull_threshold",
        "小物体剔除阈值",
        "小于此屏幕尺寸的小碎石/杂物不予绘制（0 不剔除 ～ 4 积极剔除提帧）。",
    ),
    (
        "max_tex_upgrades_per_frame",
        "每帧最大贴图升级数",
        "限制纹理流系统每帧从低清升级到高清的最大数量（1～40，过大可能造成掉帧）。",
    ),
    (
        "texture_streaming_quality",
        "纹理流式加载质量",
        "控制贴图动态流式调度的积极程度（low 到 ultra）。",
    ),
    (
        "lens_flares_screen_res_div_exponent",
        "镜头光晕降采样指数",
        "以 2 的幂次降低镜头光晕计算分辨率（0 原分 ～ 4 极低消耗）。",
    ),
    (
        "ped_max_texture_quality",
        "NPC 人物最高纹理质量",
        "限制路人 NPC 皮肤与服饰的最大贴图清晰度（low 到 ultra）。",
    ),
    (
        "ped_prop_max_texture_quality",
        "人物配饰最高纹理质量",
        "限制路人眼镜、帽子、背包等配饰的贴图上限（low 到 ultra）。",
    ),
    (
        "pom_quality",
        "视差遮挡贴图质量 (POM)",
        "控制地面砖缝、凹凸墙面的 3D 视差贴图立体感等级（low 到 ultra）。",
    ),
    (
        "rt_directional_shadows",
        "光追太阳阴影",
        "控制光线追踪太阳方向阴影的精度（low 到 ultra）。",
    ),
    (
        "rt_local_shadows",
        "光追局部灯光阴影",
        "控制光线追踪霓虹灯、车灯等局部光源阴影精度（low 到 ultra）。",
    ),
    (
        "rt_lod_light_shadows",
        "远景光源光追阴影",
        "开关远距离灯光的 RT 光追阴影（开飞机高空夜景建议保持 default 开启以保震撼观感）。",
    ),
    (
        "rt_dynamic_shadows",
        "动态物体光追阴影",
        "控制行人、车辆等移动物体的光线追踪动态投影（on / off）。",
    ),
    (
        "shadow_alpha_shadow_quality",
        "半透表面阴影质量",
        "控制栅栏、树叶等镂空贴图的投影精细度（low 到 ultra）。",
    ),
    (
        "shadow_alpha_tinted_shadows",
        "彩色透明玻璃阴影",
        "控制彩色玻璃透射后在地面投射带颜色的阴影（on / off）。",
    ),
    (
        "shadow_grass_shadows",
        "草地投影质量",
        "控制阳光在草坪上的自阴影层次细节（low 到 ultra）。",
    ),
    (
        "shadow_long_shadows",
        "日出/日落拉长阴影",
        "开关黄昏与清晨低太阳角度产生的长影子效果（on / off）。",
    ),
    (
        "shadow_particle_shadows",
        "粒子投射阴影",
        "控制浓烟、火焰等粒子是否在周围环境投射阴影（on / off）。",
    ),
    (
        "shadow_soft_shadows",
        "软阴影过滤质量",
        "控制阴影边缘柔和过渡效果（low 到 ultra），修改后立即生效。",
    ),
    (
        "sharpen_intensity",
        "进阶锐化系数",
        "进阶画质字段（目前主要由上方的 upscaler_sharpening 控制）。",
    ),
    (
        "ssro_sample_count",
        "屏幕空间反射/AO 采样数",
        "SSR 反射与 SSAO 环境光遮蔽每像素采样数（1 / 2 / 4 / 8，越低越省 GPU）。",
    ),
    (
        "transfer_queues_enabled",
        "GPU 传输队列优化",
        "允许使用独立 Copy/Transfer Queue 异步搬运资源，减少渲染主队列阻塞。",
    ),
    (
        "tree_quality",
        "树木植被质量",
        "控制棕榈树、行道树模型与叶片细节（low 到 ultra）。",
    ),
    (
        "tree_tessellation_enabled",
        "树木曲面细分",
        "控制树干与树枝几何体的精细曲面细分开关（on / off）。",
    ),
    (
        "imposter_quality",
        "远景纸片替身质量",
        "控制极远处建筑物/树木平面立牌替身的切换与清晰度（low 到 ultra）。",
    ),
    (
        "vehicle_lod_bias",
        "载具细节距离偏移",
        "调整车辆细节切换偏置（负值更清晰，正值更早切换远景模型提帧）。",
    ),
    (
        "vehicle_max_texture_quality",
        "载具最高纹理质量",
        "限制汽车漆面、内饰贴图的最高档位（low 到 ultra）。",
    ),
    (
        "vehicle_hd_count",
        "同时高清载具数量上限",
        "同屏允许保留最高精度模型与物理的车辆数量上限（0～8）。",
    ),
    (
        "volumetrics_lighting_quality",
        "体积光照精细度",
        "控制大气散射、夜景灯雾与丁达尔光束光照精度（low 到 ultra）。",
    ),
    (
        "volumetrics_raymarch_resolution_unclamped",
        "全分辨率体积光线步进",
        "解锁体积光计算的分辨率上限（on 极致通透但重负载 / off 更省显卡）。",
    ),
    (
        "water_lighting_quality",
        "水体光照折射质量",
        "控制海水波纹反光、透射与水下光影计算精度（low 到 ultra）。",
    ),
    (
        "water_reflection_res_x",
        "水面反射横向分辨率",
        "海面与水洼倒影缓冲区的水平像素宽度（256～2048）。",
    ),
    (
        "water_reflection_res_y",
        "水面反射纵向分辨率",
        "海面与水洼倒影缓冲区的垂直像素高度（128～1024）。",
    ),
    (
        "water_reflection_ssr",
        "水面屏幕空间反射 (SSR)",
        "为水面开启实时屏幕空间倒影（on / off）。",
    ),
    (
        "water_simulation_quality",
        "海浪物理模拟质量",
        "控制海洋波浪、船只尾流与水花动态物理计算精度（low 到 ultra）。",
    ),
    (
        "water_surface_wave_sim_quality",
        "表面细波纹模拟质量",
        "控制浅滩与岸边细碎波纹的生成精细度（low 到 ultra）。",
    ),
    (
        "water_tessellation_quality",
        "水体网格细分等级",
        "控制3D海浪起伏密度的曲面细分精度（low 到 ultra）。",
    ),
    (
        "weapon_max_texture_quality",
        "武器最高纹理质量",
        "限制枪械金属纹理与配件的最高清晰度（low 到 ultra）。",
    ),
    (
        "world_height_shadow_quality",
        "地形高度图大阴影",
        "控制远处山脉与城市大型地形的大尺度遮蔽阴影等级（0～3）。",
    ),
    (
        "map_msaa",
        "小地图抗锯齿 (MSAA)",
        "开关 Pause 菜单与大地图界面的多重采样抗锯齿（on / off）。",
    ),
    (
        "vrs_enabled",
        "可变速率着色 (VRS)",
        "开启后屏幕边缘与静态区域降低着色倍率，在不掉肉眼观感的前提下明显省 GPU。",
    ),
    (
        "timecycle_quality",
        "昼夜气象与天空周期质量",
        "控制天空渐变、霓虹大气光色与天气过渡效果质量（low 到 ultra）。",
    ),
    (
        "manual_mip_bias",
        "纹理 Mip 清晰度偏置",
        "负值让超分下地面与标识更清晰（如 -0.5），正值更柔和省带宽。",
    ),
    // settings.ini [layer] & new env keys
    (
        "pipeline_cache_dir",
        "自定义管线缓存路径",
        "将编译好的着色器 Blob 与管线列表存放在自定义文件夹（路径不可含 ; 或 #），重启生效。",
    ),
    (
        "keep_graphics_pipelines",
        "系统内存常驻图形管线",
        "将全量图形管线锁入系统内存；仅建议 64 GB 以上物理内存开启，32 GB 机器请保持 default(关)。",
    ),
    (
        "weather_fix",
        "实验性动态天气修复",
        "v1.3.1-rc.2 新增（仅 1.0.2.1 有效）：自动释放脚本强制锁死的晴天/冬景天气状态，默认关闭，开启前建议先备份存档。",
    ),
    (
        "LARP_PROMPTS",
        "提示图标动态切换模式",
        "设为 auto 时可根据最近操作设备实时在键鼠 / Xbox / PlayStation 图标间自动切换（auto / xbox / ps / mnk）。",
    ),
    (
        "LARP_FP16_FULL",
        "原生 SM 6.2 FP16 半精度加速",
        "开启原生 16 位浮点指令路径（RDNA2 与 RTX 显卡均支持双倍速率），显著降低着色器负载与核心温度。",
    ),
    (
        "LARP_F16_RTZ_NATIVE",
        "NVIDIA 原生向零舍入 FP16 转换",
        "在支持原生 RTZ 的 RTX 显卡上简化 f32→f16 指令转换开销。",
    ),
    (
        "LARP_XMA_PRIORITY",
        "音频 XMA 解码线程优先级",
        "控制背景音频流解码线程优先级（normal / above / high）。",
    ),
    (
        "LARP_WEATHER_FIX",
        "实验性动态天气修复开关",
        "解除首章卡冬景或脚本固定晴天的限制（0 / 1）；默认关闭，开启前建议先备份存档。",
    ),
];

fn whitespace_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").expect("valid whitespace regex"))
}

pub struct ConfigTranslator {
    cache_path: PathBuf,
    disk_cache: BTreeMap<String, CachedTranslationItem>,
}

impl ConfigTranslator {
    pub fn new(larp_root: &Path) -> Self {
        let mut translator = Self {
            cache_path: larp_root.join("translation-cache.json"),
            disk_cache: BTreeMap::new(),
        };
        translator.load_disk_cache();
        translator
    }

    pub fn cached_count(&self) -> usize {
        self.disk_cache.len()
    }

    pub fn lookup_builtin(&self, key: &str) -> Option<(&'static str, &'static str)> {
        let trimmed = key.trim();
        BUILTIN_ENTRIES
            .iter()
            .find(|(k, _, _)| k.eq_ignore_ascii_case(trimmed))
            .map(|(_, title, desc)| (*title, *desc))
    }

    pub fn lookup_cached(
        &self,
        source_file: &str,
        section: &str,
        key: &str,
        en_source: &str,
    ) -> Option<(&str, &str)> {
        let composite = Self::make_cache_key(source_file, section, key);
        if let Some((_, item)) = self
            .disk_cache
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&composite))
            && (en_source.is_empty() || item.en_source == en_source)
            && !item.zh_title.trim().is_empty()
        {
            return Some((item.zh_title.as_str(), item.zh_desc.as_str()));
        }

        if let Some((_, item)) = self
            .disk_cache
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            && (en_source.is_empty() || item.en_source == en_source)
            && !item.zh_title.trim().is_empty()
        {
            return Some((item.zh_title.as_str(), item.zh_desc.as_str()));
        }

        None
    }

    pub fn get_section_display_label(source_file: &str, section: &str) -> String {
        if source_file.eq_ignore_ascii_case("options.ini") {
            return "options.ini · 启动器核心配置".to_string();
        }
        match section.to_ascii_lowercase().as_str() {
            "picture" => "settings.ini [picture] · 画面、超分与显示核心".to_string(),
            "untested" => "settings.ini [untested] · 游戏进阶画质与视距控制".to_string(),
            "layer" => "settings.ini [layer] · 兼容层内存与路径设置".to_string(),
            "" => source_file.to_string(),
            _ => format!("settings.ini [{section}] · 新增扩展配置节"),
        }
    }

    pub fn load_disk_cache(&mut self) {
        if !self.cache_path.is_file() {
            return;
        }
        let Ok(raw) = fs::read_to_string(&self.cache_path) else {
            return;
        };
        let trimmed = raw.trim_start_matches('\u{feff}');
        if let Ok(parsed) = serde_json::from_str::<BTreeMap<String, CachedTranslationItem>>(trimmed)
        {
            self.disk_cache = parsed;
        }
    }

    fn save_disk_cache(&self) {
        if let Some(parent) = self.cache_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&self.disk_cache) {
            let _ = fs::write(&self.cache_path, format!("{json}\n"));
        }
    }

    pub fn make_cache_key(source_file: &str, section: &str, key: &str) -> String {
        format!("{source_file}|{section}|{key}")
    }

    /// Translate missing `(key, english_text)` pairs via disk cache and free translation APIs.
    /// Returns the number of newly translated and cached items.
    pub fn translate_missing_batch(
        &mut self,
        pairs: &[(String, String)],
        proxy: Option<&str>,
    ) -> usize {
        let mut newly_translated = 0usize;

        for (raw_key, en_text) in pairs {
            let key_for_builtin = raw_key.rsplit('|').next().unwrap_or(raw_key).trim();
            if self.lookup_builtin(key_for_builtin).is_some()
                || self.lookup_builtin(raw_key).is_some()
            {
                continue;
            }
            if en_text.trim().is_empty() {
                continue;
            }

            let already_cached = self
                .disk_cache
                .iter()
                .any(|(k, v)| {
                    k.eq_ignore_ascii_case(raw_key)
                        && v.en_source == *en_text
                        && !v.zh_title.trim().is_empty()
                });
            if already_cached {
                continue;
            }

            if let Some(zh_full) = translate_en_to_zh(en_text, proxy) {
                let zh_clean = zh_full.trim().to_string();
                if zh_clean.is_empty() {
                    continue;
                }
                let zh_title = summarize_zh_title(&zh_clean);
                // Replace case-insensitively if an older entry exists under a different casing.
                let existing_key = self
                    .disk_cache
                    .keys()
                    .find(|k| k.eq_ignore_ascii_case(raw_key))
                    .cloned();
                let store_key = existing_key.unwrap_or_else(|| raw_key.clone());
                self.disk_cache.insert(
                    store_key,
                    CachedTranslationItem {
                        en_source: en_text.clone(),
                        zh_title,
                        zh_desc: zh_clean,
                    },
                );
                newly_translated += 1;
            }
        }

        if newly_translated > 0 {
            self.save_disk_cache();
        }

        newly_translated
    }
}

fn summarize_zh_title(zh_text: &str) -> String {
    let first_line = zh_text.lines().next().unwrap_or(zh_text).trim();
    let sentence_end = first_line
        .find(['。', '.', '；', ';'])
        .unwrap_or(first_line.len());
    let head = first_line[..sentence_end].trim();
    let base = if head.is_empty() { first_line } else { head };
    let mut chars = base.chars();
    let collected: String = chars.by_ref().take(48).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

fn is_proxy_endpoint_alive(url_or_host_port: &str) -> bool {
    let stripped = url_or_host_port
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/');
    let host_port = stripped.split('/').next().unwrap_or(stripped);
    let Ok(addr) = host_port.parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(180)).is_ok()
}

fn read_windows_system_proxy() -> Option<(bool, String)> {
    let mut hkey = HKEY::default();
    let open_err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings"),
            None,
            KEY_READ,
            &mut hkey,
        )
    };
    if open_err.0 != 0 {
        return None;
    }

    let mut proxy_enable = 0u32;
    let mut dword_type = REG_VALUE_TYPE::default();
    let mut dword_size = std::mem::size_of::<u32>() as u32;
    let enable_err = unsafe {
        RegQueryValueExW(
            hkey,
            w!("ProxyEnable"),
            None,
            Some(&mut dword_type),
            Some(&mut proxy_enable as *mut u32 as *mut u8),
            Some(&mut dword_size),
        )
    };
    let enabled = enable_err.0 == 0 && dword_type == REG_DWORD && proxy_enable == 1;

    let mut buf = [0u16; 512];
    let mut str_type = REG_VALUE_TYPE::default();
    let mut str_bytes = (buf.len() * 2) as u32;
    let srv_err = unsafe {
        RegQueryValueExW(
            hkey,
            w!("ProxyServer"),
            None,
            Some(&mut str_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut str_bytes),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    let mut reg_server = String::new();
    if srv_err.0 == 0 && str_type == REG_SZ && str_bytes >= 2 {
        let len = (str_bytes as usize / 2).min(buf.len());
        let slice = &buf[..len];
        let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        reg_server = String::from_utf16_lossy(&slice[..nul_pos]).trim().to_string();
        if reg_server.contains('=') {
            let mut picked = None;
            for part in reg_server.split(';') {
                let p = part.trim();
                if p.len() >= 6 && p[..6].eq_ignore_ascii_case("https=") {
                    picked = Some(p[6..].trim().to_string());
                    break;
                }
                if picked.is_none() && p.len() >= 5 && p[..5].eq_ignore_ascii_case("http=") {
                    picked = Some(p[5..].trim().to_string());
                }
            }
            if let Some(p) = picked {
                reg_server = p;
            }
        }
    }

    Some((enabled, reg_server))
}

fn normalize_proxy_url(raw: &str) -> String {
    let s = raw.trim();
    if s.contains("://") {
        s.to_string()
    } else {
        format!("http://{s}")
    }
}

pub fn resolve_proxy_url(proxy_setting: Option<&str>) -> Option<String> {
    let s = proxy_setting.unwrap_or("auto").trim();
    if s.eq_ignore_ascii_case("direct") {
        return None;
    }
    if !s.eq_ignore_ascii_case("auto") && !s.is_empty() {
        return Some(normalize_proxy_url(s));
    }

    let reg = read_windows_system_proxy();
    if let Some((enabled, ref server)) = reg
        && enabled
        && !server.is_empty()
    {
        return Some(normalize_proxy_url(server));
    }

    for env_name in ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"] {
        if let Ok(val) = std::env::var(env_name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(normalize_proxy_url(trimmed));
            }
        }
    }

    if let Some((_, ref server)) = reg
        && !server.is_empty()
        && is_proxy_endpoint_alive(server)
    {
        return Some(normalize_proxy_url(server));
    }

    if is_proxy_endpoint_alive("127.0.0.1:7890") {
        return Some("http://127.0.0.1:7890".to_string());
    }

    None
}

fn build_agent(proxy_url: Option<&str>, timeout_secs: u64) -> Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    let mut builder = Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .http_status_as_error(true);
    if let Some(p) = proxy_url.and_then(|u| Proxy::new(u).ok()) {
        builder = builder.proxy(Some(p));
    } else {
        builder = builder.proxy(None);
    }
    builder.build().into()
}

pub fn translate_en_to_zh(english_text: &str, proxy: Option<&str>) -> Option<String> {
    if english_text.trim().is_empty() {
        return None;
    }

    let normalized = whitespace_regex()
        .replace_all(english_text.trim(), " ")
        .into_owned();
    let truncated: String = normalized.chars().take(900).collect();
    let encoded = utf8_percent_encode(&truncated, NON_ALPHANUMERIC).to_string();

    let resolved_proxy = resolve_proxy_url(proxy);
    let proxy_ref = resolved_proxy.as_deref();

    // 1. Primary: Google clients5 (via proxy when available)
    {
        let agent = build_agent(proxy_ref, 8);
        let url = format!(
            "https://clients5.google.com/translate_a/t?client=dict-chrome-ex&sl=en&tl=zh-CN&q={encoded}"
        );
        if let Ok(mut resp) = agent
            .get(&url)
            .header(
                "User-Agent",
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
            )
            .call()
            && let Ok(body) = resp.body_mut().read_to_string()
            && let Some(parsed) = extract_google_clients5_text(&body)
        {
            return Some(parsed);
        }
    }

    // 2. Fallback 1: MyMemory DIRECT (bypasses proxy IP rate limits)
    {
        let direct_agent = build_agent(None, 8);
        let url = format!("https://api.mymemory.translated.net/get?q={encoded}&langpair=en|zh-CN");
        if let Ok(mut resp) = direct_agent
            .get(&url)
            .header("User-Agent", "LarpCity-Launcher/1.0")
            .call()
            && let Ok(body) = resp.body_mut().read_to_string()
            && let Ok(doc) = serde_json::from_str::<Value>(&body)
            && let Some(txt) = doc
                .get("responseData")
                .and_then(|rd| rd.get("translatedText"))
                .and_then(|tt| tt.as_str())
                .map(str::trim)
            && !txt.is_empty()
            && !txt.to_ascii_uppercase().contains("MYMEMORY WARNING")
            && !txt.to_ascii_uppercase().contains("PLEASE SELECT")
        {
            return Some(txt.to_string());
        }
    }

    // 3. Fallback 2: Google gtx (via proxy if configured)
    {
        let agent = build_agent(proxy_ref, 8);
        let url = format!(
            "https://translate.googleapis.com/translate_a/single?client=gtx&sl=en&tl=zh-CN&dt=t&q={encoded}"
        );
        if let Ok(mut resp) = agent.get(&url).header("User-Agent", "Mozilla/5.0").call()
            && let Ok(body) = resp.body_mut().read_to_string()
            && let Some(parsed) = extract_google_gtx_text(&body)
        {
            return Some(parsed);
        }
    }

    // 4. Fallback 3: LibreTranslate public endpoint
    {
        let agent = build_agent(proxy_ref, 8);
        let payload = json!({
            "q": truncated,
            "source": "en",
            "target": "zh",
            "format": "text"
        });
        if let Ok(mut resp) = agent
            .post("https://libretranslate.com/translate")
            .header("User-Agent", "LarpCity-Launcher/1.0")
            .send_json(&payload)
            && let Ok(body) = resp.body_mut().read_to_string()
            && let Ok(doc) = serde_json::from_str::<Value>(&body)
            && let Some(txt) = doc
                .get("translatedText")
                .and_then(|v| v.as_str())
                .map(str::trim)
            && !txt.is_empty()
        {
            return Some(txt.to_string());
        }
    }

    None
}

fn extract_google_clients5_text(raw: &str) -> Option<String> {
    let val = serde_json::from_str::<Value>(raw).ok()?;
    match val {
        Value::String(s) => {
            let t = s.trim().to_string();
            if t.is_empty() { None } else { Some(t) }
        }
        Value::Array(arr) if !arr.is_empty() => match &arr[0] {
            Value::String(s) => {
                let t = s.trim().to_string();
                if t.is_empty() { None } else { Some(t) }
            }
            Value::Array(inner) if !inner.is_empty() => inner[0]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            _ => None,
        },
        _ => None,
    }
}

fn extract_google_gtx_text(raw: &str) -> Option<String> {
    let val = serde_json::from_str::<Value>(raw).ok()?;
    let outer = val.as_array()?;
    let segments = outer.first()?.as_array()?;
    let mut out = String::new();
    for seg in segments {
        if let Some(arr) = seg.as_array()
            && let Some(piece) = arr.first().and_then(|v| v.as_str())
        {
            out.push_str(piece);
        }
    }
    let trimmed = out.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}
