use crate::types::{CommitInfo, TelemetrySnapshot};
use libloading::Library;
use regex::Regex;
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::collections::VecDeque;
use std::ffi::{CStr, c_void};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::mem::{size_of, zeroed};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HMODULE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1, IDXGIAdapter3, IDXGIFactory1,
};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetSystemTimes, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_ACCESS_RIGHTS, WaitForSingleObject,
};
use windows::core::{Interface, w};

const AMD_FAMILY17_BIN: &[u8] = include_bytes!("../resources/AMDFamily17.bin");
const INTEL_MSR_BIN: &[u8] = include_bytes!("../resources/IntelMSR.bin");
const RYZEN_SMU_BIN: &[u8] = include_bytes!("../resources/RyzenSMU.bin");

pub type SnapshotListener = Arc<dyn Fn(&TelemetrySnapshot) + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub struct PlayLogMetrics {
    pub fps: Option<f64>,
    pub frame_ms: Option<f64>,
    pub larp_vram_mb: Option<f64>,
    pub vram_budget_mb: Option<f64>,
}

static STATIC_NAMES: OnceLock<(String, String, f64)> = OnceLock::new();

fn read_cpu_name_from_registry() -> Option<String> {
    let subkey = w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0");
    let value_name = w!("ProcessorNameString");
    let mut buf = [0u16; 256];
    let mut byte_len = (buf.len() * size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            value_name,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut byte_len),
        )
    };
    if status.is_err() || byte_len < 2 {
        return None;
    }
    let char_len = (byte_len as usize / 2).min(buf.len());
    let nul_pos = buf[..char_len].iter().position(|&c| c == 0).unwrap_or(char_len);
    let name = String::from_utf16_lossy(&buf[..nul_pos]).trim().to_string();
    if name.is_empty() { None } else { Some(name) }
}

fn is_virtual_or_basic_gpu(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("microsoft basic render")
        || lower.contains("virtual display")
        || lower.contains("gameviewer")
        || lower.contains("parsec")
        || lower.contains("iddcx")
}

fn is_known_discrete_or_igpu(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("nvidia")
        || lower.contains("radeon")
        || lower.contains("amd ")
        || lower.contains("geforce")
        || lower.contains("rtx")
        || lower.contains("gtx")
        || lower.contains("rx ")
        || lower.contains("intel")
        || lower.contains("arc")
}

fn pick_primary_dxgi_adapter(factory: &IDXGIFactory1) -> Option<(IDXGIAdapter1, String, f64)> {
    let mut best: Option<(IDXGIAdapter1, String, f64, i32)> = None;
    for index in 0..32u32 {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let nul_pos = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..nul_pos])
            .trim()
            .to_string();
        if name.is_empty() || name.eq_ignore_ascii_case("Microsoft Basic Render Driver") {
            continue;
        }
        let vram_mb = desc.DedicatedVideoMemory as f64 / (1024.0 * 1024.0);
        let mut score = 0i32;
        if desc.DedicatedVideoMemory > 0 {
            score += 100;
        }
        if is_known_discrete_or_igpu(&name) {
            score += 50;
        }
        if is_virtual_or_basic_gpu(&name) {
            score -= 80;
        }
        match &best {
            Some((_, _, _, best_score)) if *best_score >= score => {}
            _ => best = Some((adapter, name, vram_mb, score)),
        }
    }
    best.map(|(a, n, v, _)| (a, n, v))
}

/// Probes CPU name, primary GPU name, and GPU dedicated VRAM (MB) once and caches them.
pub fn probe_static_hardware_info() -> (String, String, f64) {
    STATIC_NAMES
        .get_or_init(|| {
            let cpu = read_cpu_name_from_registry().unwrap_or_else(|| "CPU".to_string());
            let (gpu, vram_mb) = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }
                .ok()
                .and_then(|f| pick_primary_dxgi_adapter(&f).map(|(_, name, vram)| (name, vram)))
                .unwrap_or_else(|| ("GPU".to_string(), 0.0));
            (cpu, gpu, vram_mb)
        })
        .clone()
}

/// Probes CPU and GPU names once and caches them for the process lifetime.
pub fn probe_static_hardware_names() -> (String, String) {
    let (cpu, gpu, _) = probe_static_hardware_info();
    (cpu, gpu)
}

/// Returns physical RAM and Windows commit/pagefile statistics.
pub fn get_system_commit_info() -> CommitInfo {
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_err() || mem.ullTotalPhys == 0 {
        return CommitInfo::default();
    }
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let ram_total_gb = mem.ullTotalPhys as f64 / GIB;
    let commit_limit_gb = mem.ullTotalPageFile as f64 / GIB;
    let commit_avail_gb = mem.ullAvailPageFile as f64 / GIB;
    let commit_used_gb = (commit_limit_gb - commit_avail_gb).max(0.0);
    let page_file_total_gb = (commit_limit_gb - ram_total_gb).max(0.0);
    let is_low_page_file = (ram_total_gb <= 18.0 && page_file_total_gb < 14.0)
        || (page_file_total_gb < 8.0 && commit_limit_gb < 44.0);
    CommitInfo {
        ram_total_gb,
        page_file_total_gb,
        commit_limit_gb,
        commit_used_gb,
        is_low_page_file,
    }
}

/// Reads `HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers\TdrDelay` in seconds (`None` = Windows default 2s).
pub fn read_tdr_delay_seconds() -> Option<u32> {
    let subkey = w!("SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers");
    let value_name = w!("TdrDelay");
    let mut val: u32 = 0;
    let mut byte_len = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            value_name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut val as *mut u32).cast::<c_void>()),
            Some(&mut byte_len),
        )
    };
    if status.is_ok() && byte_len == size_of::<u32>() as u32 {
        Some(val)
    } else {
        None
    }
}

/// Parses the tail of `play.log` to extract the latest FPS, frame time, and game VRAM usage.
pub fn parse_play_log_metrics(log_path: &Path) -> PlayLogMetrics {
    let Ok(mut file) = File::open(log_path) else {
        return PlayLogMetrics::default();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        return PlayLogMetrics::default();
    }
    const TAIL_BYTES: u64 = 64 * 1024;
    if len > TAIL_BYTES {
        let _ = file.seek(SeekFrom::End(-(TAIL_BYTES as i64)));
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return PlayLogMetrics::default();
    }
    let text = String::from_utf8_lossy(&buf);
    parse_play_log_text(&text)
}

pub fn parse_play_log_text(text: &str) -> PlayLogMetrics {
    static FPS_RE: OnceLock<Regex> = OnceLock::new();
    static VRAM_RE: OnceLock<Regex> = OnceLock::new();
    let fps_re = FPS_RE.get_or_init(|| {
        Regex::new(r"([0-9]+(?:\.[0-9]+)?)\s+fps,\s+([0-9]+(?:\.[0-9]+)?)\s+ms/frame").unwrap()
    });
    let vram_re = VRAM_RE.get_or_init(|| {
        Regex::new(r"in use ([0-9]+)\s+MB of a budget of ([0-9]+)\s+MB").unwrap()
    });

    let mut out = PlayLogMetrics::default();
    for line in text.lines().rev() {
        if out.fps.is_none() && line.contains("fps, ") && line.contains("ms/frame") {
            if let Some(caps) = fps_re.captures(line) {
                out.fps = caps.get(1).and_then(|m| m.as_str().parse::<f64>().ok());
                out.frame_ms = caps.get(2).and_then(|m| m.as_str().parse::<f64>().ok());
            }
        }
        if out.larp_vram_mb.is_none() && line.contains("card memory, the system") {
            if let Some(caps) = vram_re.captures(line) {
                out.larp_vram_mb = caps.get(1).and_then(|m| m.as_str().parse::<f64>().ok());
                out.vram_budget_mb = caps.get(2).and_then(|m| m.as_str().parse::<f64>().ok());
            }
        }
        if out.fps.is_some() && out.larp_vram_mb.is_some() {
            break;
        }
    }
    out
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

type NvmlInitFn = unsafe extern "C" fn() -> i32;
type NvmlShutdownFn = unsafe extern "C" fn() -> i32;
type NvmlGetHandleFn = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type NvmlGetNameFn = unsafe extern "C" fn(*mut c_void, *mut u8, u32) -> i32;
type NvmlGetTempFn = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
type NvmlGetUtilFn = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type NvmlGetMemFn = unsafe extern "C" fn(*mut c_void, *mut NvmlMemory) -> i32;
type NvmlGetPowerFn = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type NvmlGetClockFn = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
type NvmlGetFanFn = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;

struct NvmlReader {
    _lib: Library,
    device: *mut c_void,
    shutdown: NvmlShutdownFn,
    get_name: Option<NvmlGetNameFn>,
    get_temp: Option<NvmlGetTempFn>,
    get_util: Option<NvmlGetUtilFn>,
    get_mem: Option<NvmlGetMemFn>,
    get_power: Option<NvmlGetPowerFn>,
    get_clock: Option<NvmlGetClockFn>,
    get_fan: Option<NvmlGetFanFn>,
}

unsafe impl Send for NvmlReader {}

impl NvmlReader {
    fn try_open() -> Option<Self> {
        let candidates = [
            "nvml.dll".to_string(),
            r"C:\Windows\System32\nvml.dll".to_string(),
            format!(
                r"{}\NVIDIA Corporation\NVSMI\nvml.dll",
                std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string())
            ),
        ];
        let lib = candidates
            .iter()
            .find_map(|p| unsafe { Library::new(p).ok() })?;

        unsafe {
            let init: NvmlInitFn = *lib.get(b"nvmlInit_v2\0").ok()?;
            let shutdown: NvmlShutdownFn = *lib.get(b"nvmlShutdown\0").ok()?;
            let get_handle: NvmlGetHandleFn = *lib.get(b"nvmlDeviceGetHandleByIndex_v2\0").ok()?;
            if init() != 0 {
                return None;
            }
            let mut device: *mut c_void = std::ptr::null_mut();
            if get_handle(0, &mut device) != 0 || device.is_null() {
                let _ = shutdown();
                return None;
            }
            let get_name = lib.get(b"nvmlDeviceGetName\0").ok().map(|s| *s);
            let get_temp = lib.get(b"nvmlDeviceGetTemperature\0").ok().map(|s| *s);
            let get_util = lib.get(b"nvmlDeviceGetUtilizationRates\0").ok().map(|s| *s);
            let get_mem = lib.get(b"nvmlDeviceGetMemoryInfo\0").ok().map(|s| *s);
            let get_power = lib.get(b"nvmlDeviceGetPowerUsage\0").ok().map(|s| *s);
            let get_clock = lib.get(b"nvmlDeviceGetClockInfo\0").ok().map(|s| *s);
            let get_fan = lib.get(b"nvmlDeviceGetFanSpeed\0").ok().map(|s| *s);

            Some(Self {
                _lib: lib,
                device,
                shutdown,
                get_name,
                get_temp,
                get_util,
                get_mem,
                get_power,
                get_clock,
                get_fan,
            })
        }
    }

    fn read_into(&self, snap: &mut TelemetrySnapshot) {
        if self.device.is_null() {
            return;
        }
        if let Some(f) = self.get_name {
            let mut buf = [0u8; 96];
            if unsafe { f(self.device, buf.as_mut_ptr(), buf.len() as u32) } == 0 {
                if let Ok(cstr) = CStr::from_bytes_until_nul(&buf) {
                    let s = cstr.to_string_lossy().trim().to_string();
                    if !s.is_empty() {
                        snap.gpu_name = s;
                    }
                }
            }
        }
        if let Some(f) = self.get_temp {
            let mut t = 0u32;
            if unsafe { f(self.device, 0, &mut t) } == 0 && t > 10 && t < 125 {
                snap.gpu_temp_c = Some(t as f64);
            }
        }
        if let Some(f) = self.get_util {
            let mut util = NvmlUtilization::default();
            if unsafe { f(self.device, &mut util) } == 0 && util.gpu <= 100 {
                snap.gpu_util_pct = Some(util.gpu as f64);
            }
        }
        if let Some(f) = self.get_mem {
            let mut mem = NvmlMemory::default();
            if unsafe { f(self.device, &mut mem) } == 0 && mem.total > 0 {
                snap.vram_used_mb = Some((mem.used as f64 / (1024.0 * 1024.0)).round());
                snap.vram_total_mb = Some((mem.total as f64 / (1024.0 * 1024.0)).round());
            }
        }
        if let Some(f) = self.get_power {
            let mut mw = 0u32;
            if unsafe { f(self.device, &mut mw) } == 0 && mw < 1_000_000 {
                snap.gpu_power_w = Some((mw as f64 / 1000.0).round());
            }
        }
        if let Some(f) = self.get_clock {
            let mut clk = 0u32;
            if unsafe { f(self.device, 0, &mut clk) } == 0 && clk > 0 {
                snap.gpu_clock_mhz = Some(clk as i32);
            }
        }
        if let Some(f) = self.get_fan {
            let mut fan = 0u32;
            if unsafe { f(self.device, &mut fan) } == 0 && fan <= 100 {
                snap.gpu_fan_pct = Some(fan as i32);
            }
        }
        if snap.gpu_temp_c.is_some() || snap.gpu_util_pct.is_some() {
            snap.gpu_source = "NVML".to_string();
        }
    }
}

impl Drop for NvmlReader {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.shutdown)();
        }
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AdlSingleSensorData {
    supported: i32,
    value: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AdlPmLogDataOutput {
    size: i32,
    sensors: [AdlSingleSensorData; 256],
}

impl Default for AdlPmLogDataOutput {
    fn default() -> Self {
        Self {
            size: size_of::<Self>() as i32,
            sensors: [AdlSingleSensorData::default(); 256],
        }
    }
}

static ADL_ALLOCS: OnceLock<Mutex<Vec<(usize, usize)>>> = OnceLock::new();

unsafe extern "C" fn adl_malloc(size: i32) -> *mut c_void {
    if size <= 0 {
        return std::ptr::null_mut();
    }
    let sz = size as usize;
    let Ok(layout) = Layout::from_size_align(sz, 16) else {
        return std::ptr::null_mut();
    };
    let ptr = unsafe { alloc_zeroed(layout) };
    if !ptr.is_null() {
        let store = ADL_ALLOCS.get_or_init(|| Mutex::new(Vec::new()));
        if let Ok(mut guard) = store.lock() {
            guard.push((ptr as usize, sz));
        }
    }
    ptr.cast::<c_void>()
}

type AdlAllocFn = unsafe extern "C" fn(i32) -> *mut c_void;
type Adl2MainControlCreateFn = unsafe extern "C" fn(AdlAllocFn, i32, *mut *mut c_void) -> i32;
type Adl2MainControlDestroyFn = unsafe extern "C" fn(*mut c_void) -> i32;
#[repr(C)]
#[derive(Clone, Copy)]
struct AdlMemoryInfo {
    memory_size: i64,
    memory_type: [u8; 256],
    memory_bandwidth: i64,
}

impl Default for AdlMemoryInfo {
    fn default() -> Self {
        Self {
            memory_size: 0,
            memory_type: [0u8; 256],
            memory_bandwidth: 0,
        }
    }
}

type Adl2QueryPmLogFn = unsafe extern "C" fn(*mut c_void, i32, *mut AdlPmLogDataOutput) -> i32;
type Adl2DedicatedVramFn = unsafe extern "C" fn(*mut c_void, i32, *mut i32) -> i32;
type Adl2MemoryInfoFn = unsafe extern "C" fn(*mut c_void, i32, *mut AdlMemoryInfo) -> i32;

struct AdlReader {
    _lib: Library,
    context: *mut c_void,
    adapter_index: i32,
    destroy: Adl2MainControlDestroyFn,
    query_pmlog: Adl2QueryPmLogFn,
    dedicated_vram_usage: Option<Adl2DedicatedVramFn>,
    memory_info: Option<Adl2MemoryInfoFn>,
}

unsafe impl Send for AdlReader {}

impl AdlReader {
    fn try_open() -> Option<Self> {
        let lib = unsafe { Library::new("atiadlxx.dll").ok()? };
        unsafe {
            let create: Adl2MainControlCreateFn = *lib.get(b"ADL2_Main_Control_Create\0").ok()?;
            let destroy: Adl2MainControlDestroyFn = *lib.get(b"ADL2_Main_Control_Destroy\0").ok()?;
            let query_pmlog: Adl2QueryPmLogFn =
                *lib.get(b"ADL2_New_QueryPMLogData_Get\0").ok()?;
            let dedicated_vram_usage = lib
                .get(b"ADL2_Adapter_DedicatedVRAMUsage_Get\0")
                .ok()
                .map(|s| *s);
            let memory_info = lib.get(b"ADL2_Adapter_MemoryInfo_Get\0").ok().map(|s| *s);

            let mut context: *mut c_void = std::ptr::null_mut();
            if create(adl_malloc, 1, &mut context) != 0 || context.is_null() {
                return None;
            }

            let mut adapter_index = 0;
            for idx in 0..8 {
                let mut pm = AdlPmLogDataOutput::default();
                if query_pmlog(context, idx, &mut pm) == 0
                    && (pm.sensors[8].supported != 0
                        || pm.sensors[19].supported != 0
                        || pm.sensors[27].supported != 0)
                {
                    adapter_index = idx;
                    break;
                }
            }

            Some(Self {
                _lib: lib,
                context,
                adapter_index,
                destroy,
                query_pmlog,
                dedicated_vram_usage,
                memory_info,
            })
        }
    }

    fn read_into(&self, snap: &mut TelemetrySnapshot) {
        if self.context.is_null() {
            return;
        }
        let mut pm = AdlPmLogDataOutput::default();
        if unsafe { (self.query_pmlog)(self.context, self.adapter_index, &mut pm) } != 0 {
            return;
        }
        if pm.sensors[8].supported != 0 && pm.sensors[8].value > 0 && pm.sensors[8].value < 130 {
            snap.gpu_temp_c = Some(pm.sensors[8].value as f64);
        }
        if pm.sensors[27].supported != 0 && pm.sensors[27].value > 0 && pm.sensors[27].value < 135 {
            snap.gpu_hotspot_c = Some(pm.sensors[27].value as f64);
        }
        if pm.sensors[19].supported != 0 && pm.sensors[19].value >= 0 && pm.sensors[19].value <= 100
        {
            snap.gpu_util_pct = Some(pm.sensors[19].value as f64);
        }
        if pm.sensors[23].supported != 0 && pm.sensors[23].value >= 0 && pm.sensors[23].value < 1000
        {
            snap.gpu_power_w = Some(pm.sensors[23].value as f64);
        }
        if pm.sensors[1].supported != 0 && pm.sensors[1].value > 0 {
            snap.gpu_clock_mhz = Some(pm.sensors[1].value);
        }
        if pm.sensors[15].supported != 0
            && pm.sensors[15].value >= 0
            && pm.sensors[15].value <= 100
        {
            snap.gpu_fan_pct = Some(pm.sensors[15].value);
        } else if pm.sensors[14].supported != 0 && pm.sensors[14].value >= 0 {
            snap.gpu_fan_pct = Some(pm.sensors[14].value);
        }
        if snap.vram_used_mb.is_none()
            && let Some(get_vram) = self.dedicated_vram_usage
        {
            let mut used_mb = 0i32;
            if unsafe { get_vram(self.context, self.adapter_index, &mut used_mb) } == 0
                && used_mb > 0
            {
                snap.vram_used_mb = Some(used_mb as f64);
            }
        }
        if snap.vram_total_mb.is_none()
            && let Some(get_mi) = self.memory_info
        {
            let mut mi = AdlMemoryInfo::default();
            if unsafe { get_mi(self.context, self.adapter_index, &mut mi) } == 0
                && mi.memory_size > 0
            {
                snap.vram_total_mb = Some((mi.memory_size as f64 / (1024.0 * 1024.0)).round());
            }
        }
        if snap.gpu_temp_c.is_some() || snap.gpu_util_pct.is_some() {
            snap.gpu_source = "ADL2".to_string();
        }
    }
}

impl Drop for AdlReader {
    fn drop(&mut self) {
        if !self.context.is_null() {
            unsafe {
                let _ = (self.destroy)(self.context);
            }
            self.context = std::ptr::null_mut();
        }
        if let Some(store) = ADL_ALLOCS.get() {
            if let Ok(mut guard) = store.lock() {
                for (addr, sz) in guard.drain(..) {
                    if let Ok(layout) = Layout::from_size_align(sz, 16) {
                        unsafe { dealloc(addr as *mut u8, layout) };
                    }
                }
            }
        }
    }
}

struct DxgiVramProber {
    adapter3: IDXGIAdapter3,
    dedicated_vram_mb: f64,
}

unsafe impl Send for DxgiVramProber {}

impl DxgiVramProber {
    fn try_open() -> Option<Self> {
        let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>().ok()? };
        let (adapter1, _, dedicated_vram_mb) = pick_primary_dxgi_adapter(&factory)?;
        let adapter3: IDXGIAdapter3 = adapter1.cast().ok()?;
        Some(Self {
            adapter3,
            dedicated_vram_mb,
        })
    }

    fn read_vram_mb(&self) -> Option<(f64, f64)> {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        unsafe {
            self.adapter3
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
                .ok()?;
        }
        let used_mb = (info.CurrentUsage as f64 / (1024.0 * 1024.0)).round();
        let budget_mb = (info.Budget as f64 / (1024.0 * 1024.0)).round();
        let total_mb = if self.dedicated_vram_mb > 0.0 {
            self.dedicated_vram_mb.round()
        } else {
            budget_mb
        };
        if total_mb > 0.0 {
            Some((used_mb, total_mb))
        } else {
            None
        }
    }
}

type PawnIoOpenFn = unsafe extern "system" fn(*mut HANDLE) -> i32;
type PawnIoLoadFn = unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32;
type PawnIoExecuteFn = unsafe extern "system" fn(
    HANDLE,
    *const u8,
    *const u64,
    usize,
    *mut u64,
    usize,
    *mut usize,
) -> i32;
type PawnIoCloseFn = unsafe extern "system" fn(HANDLE) -> i32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CpuVendor {
    Amd,
    Intel,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PawnIoBackend {
    AmdFamily17,
    RyzenSmu,
    IntelMsr,
}

struct PawnIoReader {
    _lib: Library,
    handle: HANDLE,
    backend: PawnIoBackend,
    execute: PawnIoExecuteFn,
    close: PawnIoCloseFn,
    pci_mutex: Option<HANDLE>,
    tctl_offset_c: f64,
    prev_energy: Option<(u64, Instant, f64)>,
}

unsafe impl Send for PawnIoReader {}

fn detect_cpu_vendor() -> CpuVendor {
    #[cfg(target_arch = "x86_64")]
    {
        let res = unsafe { core::arch::x86_64::__cpuid(0) };
        let mut bytes = [0u8; 12];
        bytes[0..4].copy_from_slice(&res.ebx.to_le_bytes());
        bytes[4..8].copy_from_slice(&res.edx.to_le_bytes());
        bytes[8..12].copy_from_slice(&res.ecx.to_le_bytes());
        return match &bytes {
            b"AuthenticAMD" => CpuVendor::Amd,
            b"GenuineIntel" => CpuVendor::Intel,
            _ => CpuVendor::Other,
        };
    }
    #[cfg(not(target_arch = "x86_64"))]
    CpuVendor::Other
}

fn amd_tctl_offset_for_name(cpu_name: &str) -> f64 {
    if cpu_name.contains("1600X") || cpu_name.contains("1700X") || cpu_name.contains("1800X") {
        20.0
    } else if cpu_name.contains("2700X") {
        10.0
    } else if cpu_name.contains("Threadripper 19") || cpu_name.contains("Threadripper 29") {
        27.0
    } else {
        0.0
    }
}

impl PawnIoReader {
    fn try_open(cpu_name: &str) -> Option<Self> {
        let vendor = detect_cpu_vendor();
        if vendor == CpuVendor::Other {
            return None;
        }

        let candidates = [
            r"C:\Program Files\PawnIO\PawnIOLib.dll",
            "PawnIOLib.dll",
        ];
        let lib = candidates
            .iter()
            .find_map(|p| unsafe { Library::new(p).ok() })?;

        unsafe {
            let open: PawnIoOpenFn = *lib.get(b"pawnio_open\0").ok()?;
            let load: PawnIoLoadFn = *lib.get(b"pawnio_load\0").ok()?;
            let execute: PawnIoExecuteFn = *lib.get(b"pawnio_execute\0").ok()?;
            let close: PawnIoCloseFn = *lib.get(b"pawnio_close\0").ok()?;

            let (backend, blob): (PawnIoBackend, &[u8]) = match vendor {
                CpuVendor::Amd => {
                    let mut h = HANDLE::default();
                    if open(&mut h) >= 0 && !h.is_invalid() {
                        if load(h, AMD_FAMILY17_BIN.as_ptr(), AMD_FAMILY17_BIN.len()) >= 0 {
                            let pci_mutex = OpenMutexW(
                                SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0001),
                                false,
                                w!("Global\\Access_PCI"),
                            )
                            .ok();
                            return Some(Self {
                                _lib: lib,
                                handle: h,
                                backend: PawnIoBackend::AmdFamily17,
                                execute,
                                close,
                                pci_mutex,
                                tctl_offset_c: amd_tctl_offset_for_name(cpu_name),
                                prev_energy: None,
                            });
                        }
                        let _ = close(h);
                    }
                    (PawnIoBackend::RyzenSmu, RYZEN_SMU_BIN)
                }
                CpuVendor::Intel => (PawnIoBackend::IntelMsr, INTEL_MSR_BIN),
                CpuVendor::Other => return None,
            };

            let mut handle = HANDLE::default();
            if open(&mut handle) < 0 || handle.is_invalid() {
                return None;
            }
            if load(handle, blob.as_ptr(), blob.len()) < 0 {
                let _ = close(handle);
                return None;
            }
            let pci_mutex = if backend == PawnIoBackend::RyzenSmu {
                OpenMutexW(
                    SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0001),
                    false,
                    w!("Global\\Access_PCI"),
                )
                .ok()
            } else {
                None
            };
            Some(Self {
                _lib: lib,
                handle,
                backend,
                execute,
                close,
                pci_mutex,
                tctl_offset_c: amd_tctl_offset_for_name(cpu_name),
                prev_energy: None,
            })
        }
    }

    fn exec_u64(&self, ioctl_nul: &[u8], arg: u64) -> Option<u64> {
        let mut out = [0u64; 1];
        let mut ret_size = 0usize;
        let locked = self
            .pci_mutex
            .is_some_and(|m| unsafe { WaitForSingleObject(m, 10) } == WAIT_OBJECT_0);
        let hr = unsafe {
            (self.execute)(
                self.handle,
                ioctl_nul.as_ptr(),
                &arg,
                1,
                out.as_mut_ptr(),
                1,
                &mut ret_size,
            )
        };
        if locked {
            if let Some(m) = self.pci_mutex {
                let _ = unsafe { ReleaseMutex(m) };
            }
        }
        if hr >= 0 && ret_size >= 1 {
            Some(out[0])
        } else {
            None
        }
    }

    fn read_cpu_telemetry(&mut self) -> (Option<f64>, Option<f64>, &'static str) {
        match self.backend {
            PawnIoBackend::AmdFamily17 | PawnIoBackend::RyzenSmu => {
                let ioctl = if self.backend == PawnIoBackend::AmdFamily17 {
                    b"ioctl_read_smn\0".as_slice()
                } else {
                    b"ioctl_read_smu_register\0".as_slice()
                };
                let src = if self.backend == PawnIoBackend::AmdFamily17 {
                    "PawnIO/AMDFamily17"
                } else {
                    "PawnIO/RyzenSMU"
                };

                let temp = self.exec_u64(ioctl, 0x0005_9800).and_then(|val| {
                    let raw = val as u32;
                    let mut t = ((raw >> 21) & 0x7FF) as f64 * 0.125;
                    if (raw & 0x8_0000) != 0 {
                        t -= 49.0;
                    }
                    t -= self.tctl_offset_c;
                    if t > 10.0 && t < 115.0 {
                        Some(t.round())
                    } else {
                        None
                    }
                });

                let power = if self.backend == PawnIoBackend::AmdFamily17 {
                    self.read_rapl_power(0xC001_0299, 0xC001_029B)
                } else {
                    None
                };

                (temp, power, if temp.is_some() { src } else { "none" })
            }
            PawnIoBackend::IntelMsr => {
                let tj_max = self
                    .exec_u64(b"ioctl_read_msr\0", 0x1A2)
                    .map(|v| {
                        let t = ((v >> 16) & 0xFF) as f64;
                        if (50.0..=125.0).contains(&t) { t } else { 100.0 }
                    })
                    .unwrap_or(100.0);

                let read_dts = |msr: u64| -> Option<f64> {
                    let val = self.exec_u64(b"ioctl_read_msr\0", msr)?;
                    if (val & 0x8000_0000) == 0 {
                        return None;
                    }
                    let readout = ((val >> 16) & 0x7F) as f64;
                    let t = tj_max - readout;
                    if t > 10.0 && t < 115.0 {
                        Some(t.round())
                    } else {
                        None
                    }
                };

                let temp = read_dts(0x1B1).or_else(|| read_dts(0x19C));
                let power = self.read_rapl_power(0x606, 0x611);
                (
                    temp,
                    power,
                    if temp.is_some() {
                        "PawnIO/IntelMSR"
                    } else {
                        "none"
                    },
                )
            }
        }
    }

    fn read_rapl_power(&mut self, unit_msr: u64, energy_msr: u64) -> Option<f64> {
        let unit_raw = self.exec_u64(b"ioctl_read_msr\0", unit_msr)?;
        let esu = ((unit_raw >> 8) & 0x1F) as u32;
        if esu >= 32 {
            return None;
        }
        let energy_unit_j = 0.5f64.powi(esu as i32);
        let raw_energy = self.exec_u64(b"ioctl_read_msr\0", energy_msr)? & 0xFFFF_FFFF;
        let now = Instant::now();
        let watts = if let Some((prev_raw, prev_at, _)) = self.prev_energy {
            let dt = now.duration_since(prev_at).as_secs_f64();
            if dt > 0.05 && dt < 30.0 {
                let delta_raw = raw_energy.wrapping_sub(prev_raw) & 0xFFFF_FFFF;
                let w = (delta_raw as f64 * energy_unit_j) / dt;
                if (0.0..500.0).contains(&w) {
                    Some(w.round())
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        self.prev_energy = Some((raw_energy, now, energy_unit_j));
        watts
    }
}

impl Drop for PawnIoReader {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = (self.close)(self.handle);
            }
            self.handle = HANDLE::default();
        }
        if let Some(m) = self.pci_mutex.take() {
            if !m.is_invalid() {
                unsafe {
                    let _ = CloseHandle(m);
                }
            }
        }
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn read_ram_usage() -> (f64, f64, f64) {
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_err() || mem.ullTotalPhys == 0 {
        return (0.0, 0.0, 0.0);
    }
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let total_gb = mem.ullTotalPhys as f64 / GIB;
    let used_gb = mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys) as f64 / GIB;
    let pct = (used_gb * 100.0) / total_gb;
    (
        (used_gb * 10.0).round() / 10.0,
        (total_gb * 10.0).round() / 10.0,
        pct.round(),
    )
}

struct NetTrafficTracker {
    prev_in: u64,
    prev_out: u64,
    prev_at: Option<Instant>,
}

impl NetTrafficTracker {
    fn new() -> Self {
        Self {
            prev_in: 0,
            prev_out: 0,
            prev_at: None,
        }
    }

    fn sample_kbps(&mut self) -> (Option<f64>, Option<f64>) {
        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if unsafe { GetIfTable2(&mut table_ptr) }.is_err() || table_ptr.is_null() {
            return (None, None);
        }
        let mut total_in = 0u64;
        let mut total_out = 0u64;
        unsafe {
            let num = (*table_ptr).NumEntries as usize;
            let rows = std::slice::from_raw_parts((*table_ptr).Table.as_ptr(), num);
            for row in rows {
                if row.OperStatus != IfOperStatusUp || row.Type == 24 || row.Type == 131 {
                    continue;
                }
                total_in = total_in.saturating_add(row.InOctets);
                total_out = total_out.saturating_add(row.OutOctets);
            }
            FreeMibTable(table_ptr as *const c_void);
        }
        let now = Instant::now();
        let res = if let Some(prev) = self.prev_at {
            let dt = now.duration_since(prev).as_secs_f64();
            if dt >= 0.2 {
                let d_in = total_in.saturating_sub(self.prev_in) as f64;
                let d_out = total_out.saturating_sub(self.prev_out) as f64;
                (Some(d_in / dt / 1024.0), Some(d_out / dt / 1024.0))
            } else {
                (None, None)
            }
        } else {
            (Some(0.0), Some(0.0))
        };
        self.prev_in = total_in;
        self.prev_out = total_out;
        self.prev_at = Some(now);
        res
    }
}

struct CollectorInner {
    initialized: bool,
    cpu_name: String,
    gpu_name: String,
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    has_prev_cpu: bool,
    net_tracker: NetTrafficTracker,
    nvml: Option<NvmlReader>,
    adl: Option<AdlReader>,
    dxgi_vram: Option<DxgiVramProber>,
    pawnio: Option<PawnIoReader>,
}

impl CollectorInner {
    fn new() -> Self {
        Self {
            initialized: false,
            cpu_name: "CPU".to_string(),
            gpu_name: "GPU".to_string(),
            prev_idle: 0,
            prev_kernel: 0,
            prev_user: 0,
            has_prev_cpu: false,
            net_tracker: NetTrafficTracker::new(),
            nvml: None,
            adl: None,
            dxgi_vram: None,
            pawnio: None,
        }
    }

    fn ensure_initialized(&mut self) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        let (cpu_name, gpu_name) = probe_static_hardware_names();
        self.cpu_name = cpu_name;
        self.gpu_name = gpu_name;
        let _ = self.read_cpu_util_pct();
        self.nvml = NvmlReader::try_open();
        self.adl = AdlReader::try_open();
        self.dxgi_vram = DxgiVramProber::try_open();
        self.pawnio = PawnIoReader::try_open(&self.cpu_name);
    }

    fn read_cpu_util_pct(&mut self) -> f64 {
        let mut idle_ft = unsafe { zeroed::<FILETIME>() };
        let mut kernel_ft = unsafe { zeroed::<FILETIME>() };
        let mut user_ft = unsafe { zeroed::<FILETIME>() };
        if unsafe { GetSystemTimes(Some(&mut idle_ft), Some(&mut kernel_ft), Some(&mut user_ft)) }
            .is_err()
        {
            return 0.0;
        }
        let idle = filetime_to_u64(idle_ft);
        let kernel = filetime_to_u64(kernel_ft);
        let user = filetime_to_u64(user_ft);
        if !self.has_prev_cpu {
            self.prev_idle = idle;
            self.prev_kernel = kernel;
            self.prev_user = user;
            self.has_prev_cpu = true;
            return 0.0;
        }
        let d_idle = idle.saturating_sub(self.prev_idle);
        let d_total = kernel
            .saturating_sub(self.prev_kernel)
            .saturating_add(user.saturating_sub(self.prev_user));
        self.prev_idle = idle;
        self.prev_kernel = kernel;
        self.prev_user = user;
        if d_total == 0 {
            return 0.0;
        }
        let busy = (d_total.saturating_sub(d_idle) as f64) * 100.0 / (d_total as f64);
        busy.clamp(0.0, 100.0).round()
    }

    fn collect(&mut self, game_fps: Option<f64>, game_vram_mb: Option<f64>) -> TelemetrySnapshot {
        self.ensure_initialized();
        let cpu_util_pct = self.read_cpu_util_pct();
        let (ram_used_gb, ram_total_gb, ram_util_pct) = read_ram_usage();
        let (net_down_kbps, net_up_kbps) = self.net_tracker.sample_kbps();

        let mut snap = TelemetrySnapshot {
            cpu_name: self.cpu_name.clone(),
            gpu_name: self.gpu_name.clone(),
            cpu_util_pct,
            cpu_temp_source: "none".to_string(),
            gpu_source: "none".to_string(),
            ram_used_gb,
            ram_total_gb,
            ram_util_pct,
            fps: game_fps,
            larp_vram_mb: game_vram_mb,
            net_down_kbps,
            net_up_kbps,
            ..Default::default()
        };

        if let Some(nvml) = &self.nvml {
            nvml.read_into(&mut snap);
        }
        if let Some(adl) = &self.adl {
            adl.read_into(&mut snap);
        }
        if (snap.vram_used_mb.is_none() || snap.vram_total_mb.is_none())
            && let Some(dxgi) = &self.dxgi_vram
            && let Some((used, total)) = dxgi.read_vram_mb()
        {
            snap.vram_used_mb.get_or_insert(used);
            snap.vram_total_mb.get_or_insert(total);
        }
        if let Some(pawnio) = &mut self.pawnio {
            let (temp, power, src) = pawnio.read_cpu_telemetry();
            snap.cpu_temp_c = temp;
            snap.cpu_power_w = power;
            snap.cpu_temp_source = src.to_string();
        }
        snap
    }
}

#[derive(Default)]
struct SharedState {
    latest: TelemetrySnapshot,
    game_fps: Option<f64>,
    larp_vram_mb: Option<f64>,
    listeners: Vec<SnapshotListener>,
}

/// Polls CPU/GPU/VRAM/RAM telemetry on a 1000ms background thread and tracks `play.log` metrics.
pub struct HardwareMonitor {
    collector: Arc<Mutex<CollectorInner>>,
    shared: Arc<Mutex<SharedState>>,
    stop_flag: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Default for HardwareMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareMonitor {
    pub fn new() -> Self {
        Self {
            collector: Arc::new(Mutex::new(CollectorInner::new())),
            shared: Arc::new(Mutex::new(SharedState::default())),
            stop_flag: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
        }
    }

    /// Starts the 1000ms background polling thread (no-op if already running).
    pub fn start(&self) {
        let Ok(mut guard) = self.worker.lock() else {
            return;
        };
        if guard.is_some() {
            return;
        }
        self.stop_flag.store(false, Ordering::Release);
        let collector = Arc::clone(&self.collector);
        let shared = Arc::clone(&self.shared);
        let stop_flag = Arc::clone(&self.stop_flag);

        let handle = thread::Builder::new()
            .name("larp-hw-monitor".to_string())
            .spawn(move || {
                if let Ok(mut c) = collector.lock() {
                    c.ensure_initialized();
                }
                thread::sleep(Duration::from_millis(200));

                while !stop_flag.load(Ordering::Acquire) {
                    let (fps, vram) = shared
                        .lock()
                        .map(|s| (s.game_fps, s.larp_vram_mb))
                        .unwrap_or((None, None));

                    let snap = collector
                        .lock()
                        .map(|mut c| c.collect(fps, vram))
                        .unwrap_or_default();

                    let listeners = if let Ok(mut s) = shared.lock() {
                        s.latest = snap.clone();
                        s.listeners.clone()
                    } else {
                        Vec::new()
                    };

                    for cb in listeners {
                        cb(&snap);
                    }

                    for _ in 0..10 {
                        if stop_flag.load(Ordering::Acquire) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            })
            .ok();

        *guard = handle;
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Ok(mut guard) = self.worker.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }

    pub fn latest_snapshot(&self) -> TelemetrySnapshot {
        self.shared
            .lock()
            .map(|s| s.latest.clone())
            .unwrap_or_default()
    }

    /// Performs a synchronous sample immediately and updates `latest_snapshot()`.
    pub fn collect_once(&mut self) -> TelemetrySnapshot {
        let need_prime = self
            .collector
            .lock()
            .map(|c| !c.has_prev_cpu)
            .unwrap_or(false);
        if need_prime {
            if let Ok(mut c) = self.collector.lock() {
                c.ensure_initialized();
            }
            thread::sleep(Duration::from_millis(200));
        }

        let (fps, vram) = self
            .shared
            .lock()
            .map(|s| (s.game_fps, s.larp_vram_mb))
            .unwrap_or((None, None));

        let snap = self
            .collector
            .lock()
            .map(|mut c| c.collect(fps, vram))
            .unwrap_or_default();

        let listeners = if let Ok(mut s) = self.shared.lock() {
            s.latest = snap.clone();
            s.listeners.clone()
        } else {
            Vec::new()
        };
        for cb in listeners {
            cb(&snap);
        }
        snap
    }

    pub fn set_snapshot_listener(&self, listener: SnapshotListener) {
        if let Ok(mut s) = self.shared.lock() {
            s.listeners.clear();
            s.listeners.push(listener);
        }
    }

    pub fn add_snapshot_listener(&self, listener: SnapshotListener) {
        if let Ok(mut s) = self.shared.lock() {
            s.listeners.push(listener);
        }
    }

    pub fn update_game_metrics(&self, fps: Option<f64>, larp_vram_mb: Option<f64>) {
        if let Ok(mut s) = self.shared.lock() {
            s.game_fps = fps;
            s.larp_vram_mb = larp_vram_mb;
            s.latest.fps = fps;
            s.latest.larp_vram_mb = larp_vram_mb;
        }
    }

    pub fn update_from_play_log(&self, log_path: &Path) -> PlayLogMetrics {
        let metrics = parse_play_log_metrics(log_path);
        self.update_game_metrics(metrics.fps, metrics.larp_vram_mb);
        metrics
    }
}

impl Drop for HardwareMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

// Keep unused imports clean if HMODULE/VecDeque are referenced in future extensions.
const _: Option<HMODULE> = None;
const _: Option<VecDeque<u8>> = None;
