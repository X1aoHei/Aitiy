use std::ffi::c_void;
use std::time::Instant;

use windows::core::{Interface, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, FILETIME, HMODULE};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, MIB_IF_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{GetProcessHeap, HeapAlloc, HEAP_FLAGS};
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

/// Live snapshot of system hardware metrics sampled every ~1 second on a background thread.
#[derive(Debug, Clone, Default)]
pub struct HardwareSnapshot {
    /// Physical RAM used in bytes.
    pub ram_used_bytes: u64,
    /// Total physical RAM in bytes.
    pub ram_total_bytes: u64,
    /// Physical RAM usage percentage (`0.0..=100.0`).
    pub ram_usage_pct: f32,

    /// Dedicated GPU VRAM used in bytes.
    pub vram_used_bytes: u64,
    /// Dedicated GPU VRAM total in bytes.
    pub vram_total_bytes: u64,
    /// Dedicated GPU VRAM usage percentage (`0.0..=100.0`).
    pub vram_usage_pct: f32,
    /// Active primary GPU name (e.g. `RTX 5070 Ti`).
    pub gpu_name: String,

    /// Network download speed in bytes/sec across active physical/Wi-Fi adapters.
    pub net_down_bps: f64,
    /// Network upload speed in bytes/sec across active physical/Wi-Fi adapters.
    pub net_up_bps: f64,

    /// CPU utilization percentage (`0.0..=100.0`).
    pub cpu_usage_pct: f32,
    /// GPU core utilization percentage (`0.0..=100.0`), if available.
    pub gpu_usage_pct: Option<f32>,

    /// CPU temperature in °C (from PDH Thermal Zone / AMD ADL SoC / HWiNFO), if available.
    pub cpu_temp_c: Option<f32>,
    /// Short source hint for CPU temperature (e.g. `"SoC"` / `"ACPI"`).
    pub cpu_temp_source: &'static str,

    /// GPU temperature in °C (from NVIDIA NVML / AMD ADL), if available.
    pub gpu_temp_c: Option<f32>,
}

/// Formats a byte-per-second rate cleanly (`0 B/s`, `12.4 KB/s`, `3.82 MB/s`, `1.05 GB/s`).
pub fn format_net_speed(bps: f64) -> String {
    let v = if bps.is_finite() && bps > 0.0 {
        bps
    } else {
        0.0
    };
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if v >= GB {
        format!("{:.2} GB/s", v / GB)
    } else if v >= MB {
        if v >= 100.0 * MB {
            format!("{:.0} MB/s", v / MB)
        } else if v >= 10.0 * MB {
            format!("{:.1} MB/s", v / MB)
        } else {
            format!("{:.2} MB/s", v / MB)
        }
    } else if v >= KB {
        if v >= 100.0 * KB {
            format!("{:.0} KB/s", v / KB)
        } else {
            format!("{:.1} KB/s", v / KB)
        }
    } else {
        format!("{:.0} B/s", v)
    }
}

/// Formats gigabytes concisely (`12.4/32.0 GB`).
pub fn format_gb_pair(used_bytes: u64, total_bytes: u64) -> String {
    let div = 1024.0 * 1024.0 * 1024.0;
    let u = used_bytes as f64 / div;
    let t = total_bytes as f64 / div;
    if t >= 100.0 {
        format!("{u:.0}/{t:.0}G")
    } else {
        format!("{u:.1}/{t:.1}G")
    }
}

// ---------- NVIDIA NVML dynamic loader (zero admin, zero link dependency) ----------

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

type FnNvmlInit = unsafe extern "C" fn() -> i32;
type FnNvmlShutdown = unsafe extern "C" fn() -> i32;
type FnNvmlGetHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type FnNvmlGetTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
type FnNvmlGetMem = unsafe extern "C" fn(*mut c_void, *mut NvmlMemory) -> i32;
type FnNvmlGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type FnNvmlGetName = unsafe extern "C" fn(*mut c_void, *mut u8, u32) -> i32;

struct NvmlProbe {
    module: HMODULE,
    device: *mut c_void,
    gpu_name: String,
    shutdown: FnNvmlShutdown,
    get_temp: FnNvmlGetTemp,
    get_mem: FnNvmlGetMem,
    get_util: Option<FnNvmlGetUtil>,
}

/// RAII guard that automatically calls `FreeLibrary` on early return during DLL symbol probing.
struct HmoduleGuard(Option<HMODULE>);

impl HmoduleGuard {
    fn new(hmod: HMODULE) -> Self {
        Self(Some(hmod))
    }

    fn raw(&self) -> HMODULE {
        self.0.unwrap_or_default()
    }

    fn take(mut self) -> HMODULE {
        self.0.take().unwrap_or_default()
    }
}

impl Drop for HmoduleGuard {
    fn drop(&mut self) {
        if let Some(hmod) = self.0.take() {
            unsafe {
                let _ = FreeLibrary(hmod);
            }
        }
    }
}

impl NvmlProbe {
    fn try_open() -> Option<Self> {
        unsafe {
            let guard = HmoduleGuard::new(LoadLibraryW(&HSTRING::from("nvml.dll")).ok()?);
            let hmod = guard.raw();
            let init: FnNvmlInit =
                std::mem::transmute(GetProcAddress(hmod, PCSTR(b"nvmlInit_v2\0".as_ptr()))?);
            let shutdown: FnNvmlShutdown =
                std::mem::transmute(GetProcAddress(hmod, PCSTR(b"nvmlShutdown\0".as_ptr()))?);
            let get_handle: FnNvmlGetHandle = std::mem::transmute(GetProcAddress(
                hmod,
                PCSTR(b"nvmlDeviceGetHandleByIndex_v2\0".as_ptr()),
            )?);
            let get_temp: FnNvmlGetTemp = std::mem::transmute(GetProcAddress(
                hmod,
                PCSTR(b"nvmlDeviceGetTemperature\0".as_ptr()),
            )?);
            let get_mem: FnNvmlGetMem = std::mem::transmute(GetProcAddress(
                hmod,
                PCSTR(b"nvmlDeviceGetMemoryInfo\0".as_ptr()),
            )?);
            let get_util: Option<FnNvmlGetUtil> = GetProcAddress(
                hmod,
                PCSTR(b"nvmlDeviceGetUtilizationRates\0".as_ptr()),
            )
            .map(|p| std::mem::transmute(p));
            let get_name: Option<FnNvmlGetName> =
                GetProcAddress(hmod, PCSTR(b"nvmlDeviceGetName\0".as_ptr()))
                    .map(|p| std::mem::transmute(p));

            if init() != 0 {
                return None;
            }
            let mut dev: *mut c_void = std::ptr::null_mut();
            if get_handle(0, &mut dev) != 0 || dev.is_null() {
                shutdown();
                return None;
            }
            let mut gpu_name = "NVIDIA GPU".to_string();
            if let Some(f) = get_name {
                let mut buf = [0u8; 96];
                if f(dev, buf.as_mut_ptr(), buf.len() as u32) == 0 {
                    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                    if let Ok(s) = std::str::from_utf8(&buf[..end]) {
                        let trimmed = s.trim().trim_start_matches("NVIDIA GeForce ").trim();
                        if !trimmed.is_empty() {
                            gpu_name = trimmed.to_string();
                        }
                    }
                }
            }
            Some(Self {
                module: guard.take(),
                device: dev,
                gpu_name,
                shutdown,
                get_temp,
                get_mem,
                get_util,
            })
        }
    }

    fn read(&self) -> (Option<f32>, Option<(u64, u64)>, Option<f32>) {
        unsafe {
            let mut temp_u32 = 0u32;
            let temp = if (self.get_temp)(self.device, 0, &mut temp_u32) == 0 && temp_u32 > 0 {
                Some(temp_u32 as f32)
            } else {
                None
            };
            let mut mem = NvmlMemory::default();
            let vram = if (self.get_mem)(self.device, &mut mem) == 0 && mem.total > 0 {
                Some((mem.used, mem.total))
            } else {
                None
            };
            let util = self.get_util.and_then(|f| {
                let mut u = NvmlUtilization::default();
                if f(self.device, &mut u) == 0 {
                    Some(u.gpu.min(100) as f32)
                } else {
                    None
                }
            });
            (temp, vram, util)
        }
    }
}

impl Drop for NvmlProbe {
    fn drop(&mut self) {
        unsafe {
            (self.shutdown)();
            let _ = FreeLibrary(self.module);
        }
    }
}

// ---------- AMD ADL dynamic loader (for AMD GPU & Ryzen APU/SoC temperature, zero admin) ----------

type AdlAllocCb = unsafe extern "C" fn(i32) -> *mut c_void;
type FnAdlCreate = unsafe extern "C" fn(AdlAllocCb, i32, *mut *mut c_void) -> i32;
type FnAdlDestroy = unsafe extern "C" fn(*mut c_void) -> i32;
type FnAdlNumAdapters = unsafe extern "C" fn(*mut c_void, *mut i32) -> i32;
type FnAdlQueryPmLog = unsafe extern "C" fn(*mut c_void, i32, *mut u8) -> i32;

unsafe extern "C" fn adl_heap_alloc(size: i32) -> *mut c_void {
    if size <= 0 {
        return std::ptr::null_mut();
    }
    unsafe {
        match GetProcessHeap() {
            Ok(heap) => HeapAlloc(heap, HEAP_FLAGS(0), size as usize),
            Err(_) => std::ptr::null_mut(),
        }
    }
}

/// Official `ADL_PMLOG_SENSORS` indices (`adl_defines.h`).
const ADL_PMLOG_TEMPERATURE_EDGE: usize = 8;
const ADL_PMLOG_TEMPERATURE_HOTSPOT: usize = 27;
const ADL_PMLOG_TEMPERATURE_GFX: usize = 28;
const ADL_PMLOG_TEMPERATURE_SOC: usize = 29;

struct AdlProbe {
    module: HMODULE,
    ctx: *mut c_void,
    adapter_idx: i32,
    destroy: FnAdlDestroy,
    query_pmlog: FnAdlQueryPmLog,
}

impl AdlProbe {
    fn try_open() -> Option<Self> {
        unsafe {
            let guard = HmoduleGuard::new(LoadLibraryW(&HSTRING::from("atiadlxx.dll")).ok()?);
            let hmod = guard.raw();
            let create: FnAdlCreate = std::mem::transmute(GetProcAddress(
                hmod,
                PCSTR(b"ADL2_Main_Control_Create\0".as_ptr()),
            )?);
            let destroy: FnAdlDestroy = std::mem::transmute(GetProcAddress(
                hmod,
                PCSTR(b"ADL2_Main_Control_Destroy\0".as_ptr()),
            )?);
            let num_fn: FnAdlNumAdapters = std::mem::transmute(GetProcAddress(
                hmod,
                PCSTR(b"ADL2_Adapter_NumberOfAdapters_Get\0".as_ptr()),
            )?);
            let query_pmlog: FnAdlQueryPmLog = std::mem::transmute(GetProcAddress(
                hmod,
                PCSTR(b"ADL2_New_QueryPMLogData_Get\0".as_ptr()),
            )?);

            let mut ctx: *mut c_void = std::ptr::null_mut();
            if create(adl_heap_alloc, 1, &mut ctx) != 0 || ctx.is_null() {
                return None;
            }
            let mut num = 0i32;
            let _ = num_fn(ctx, &mut num);
            let mut best_idx = None;
            let mut buf_words = [0u64; 512]; // 4096 bytes, 8-byte aligned for ADLPMLogDataOutput
            for idx in 0..num.min(16) {
                buf_words.fill(0);
                if query_pmlog(ctx, idx, buf_words.as_mut_ptr() as *mut u8) == 0 {
                    let buf = std::slice::from_raw_parts(buf_words.as_ptr() as *const u8, 4096);
                    let has_temp = read_pmlog_sensor(buf, ADL_PMLOG_TEMPERATURE_SOC).is_some()
                        || read_pmlog_sensor(buf, ADL_PMLOG_TEMPERATURE_EDGE).is_some()
                        || read_pmlog_sensor(buf, ADL_PMLOG_TEMPERATURE_GFX).is_some();
                    if has_temp {
                        best_idx = Some(idx);
                        break;
                    }
                }
            }
            let Some(adapter_idx) = best_idx else {
                destroy(ctx);
                return None;
            };
            Some(Self {
                module: guard.take(),
                ctx,
                adapter_idx,
                destroy,
                query_pmlog,
            })
        }
    }

    /// Returns `(soc_temp_c, gpu_temp_c)` in °C.
    fn read_temps(&self) -> (Option<f32>, Option<f32>) {
        let mut buf_words = [0u64; 512];
        let rc = unsafe { (self.query_pmlog)(self.ctx, self.adapter_idx, buf_words.as_mut_ptr() as *mut u8) };
        if rc != 0 {
            return (None, None);
        }
        let buf = unsafe { std::slice::from_raw_parts(buf_words.as_ptr() as *const u8, 4096) };
        let soc = read_pmlog_sensor(buf, ADL_PMLOG_TEMPERATURE_SOC);
        let gpu = read_pmlog_sensor(buf, ADL_PMLOG_TEMPERATURE_EDGE)
            .or_else(|| read_pmlog_sensor(buf, ADL_PMLOG_TEMPERATURE_GFX))
            .or_else(|| read_pmlog_sensor(buf, ADL_PMLOG_TEMPERATURE_HOTSPOT));
        (soc, gpu)
    }
}

fn read_pmlog_sensor(buf: &[u8], sensor_idx: usize) -> Option<f32> {
    let base = 4 + sensor_idx * 8;
    if base + 8 > buf.len() {
        return None;
    }
    let supported = i32::from_le_bytes(buf[base..base + 4].try_into().ok()?);
    let value = i32::from_le_bytes(buf[base + 4..base + 8].try_into().ok()?);
    if supported != 0 && (5..=125).contains(&value) {
        Some(value as f32)
    } else {
        None
    }
}

impl Drop for AdlProbe {
    fn drop(&mut self) {
        unsafe {
            (self.destroy)(self.ctx);
            let _ = FreeLibrary(self.module);
        }
    }
}

// ---------- Windows PDH Thermal Zone probe (Intel / laptop ACPI without admin) ----------

struct PdhThermalProbe {
    query: PDH_HQUERY,
    counter_hp: Option<PDH_HCOUNTER>,
    counter_std: Option<PDH_HCOUNTER>,
}

impl PdhThermalProbe {
    fn try_open() -> Option<Self> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let mut counter_hp = PDH_HCOUNTER::default();
            let mut counter_std = PDH_HCOUNTER::default();
            let hp_ok = PdhAddEnglishCounterW(
                query,
                &HSTRING::from(r"\Thermal Zone Information(*)\High Precision Temperature"),
                0,
                &mut counter_hp,
            ) == 0;
            let std_ok = PdhAddEnglishCounterW(
                query,
                &HSTRING::from(r"\Thermal Zone Information(*)\Temperature"),
                0,
                &mut counter_std,
            ) == 0;
            if !hp_ok && !std_ok {
                let _ = PdhCloseQuery(query);
                return None;
            }
            let _ = PdhCollectQueryData(query);
            Some(Self {
                query,
                counter_hp: hp_ok.then_some(counter_hp),
                counter_std: std_ok.then_some(counter_std),
            })
        }
    }

    fn read_temp_c(&self) -> Option<f32> {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            if let Some(c_hp) = self.counter_hp {
                if let Some(t) = read_pdh_temp_array(c_hp, true) {
                    return Some(t);
                }
            }
            if let Some(c_std) = self.counter_std {
                if let Some(t) = read_pdh_temp_array(c_std, false) {
                    return Some(t);
                }
            }
            None
        }
    }
}

unsafe fn read_pdh_temp_array(counter: PDH_HCOUNTER, high_precision: bool) -> Option<f32> {
    let mut buf_size = 0u32;
    let mut item_count = 0u32;
    let _ = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut item_count,
            None,
        )
    };
    if buf_size == 0 || item_count == 0 {
        return None;
    }
    let words = (buf_size as usize).div_ceil(std::mem::size_of::<u64>());
    let mut raw = vec![0u64; words];
    let status = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut item_count,
            Some(raw.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W),
        )
    };
    if status != 0 {
        return None;
    }
    let items = unsafe {
        std::slice::from_raw_parts(
            raw.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
            item_count as usize,
        )
    };
    let mut best: Option<f32> = None;
    for item in items {
        if item.FmtValue.CStatus != 0 {
            continue;
        }
        let val = unsafe { item.FmtValue.Anonymous.doubleValue };
        let c = if high_precision {
            // High Precision Temperature is reported in tenths of Kelvin (e.g. 3150 -> 41.85 C)
            (val / 10.0) - 273.15
        } else {
            // Temperature is reported in Kelvin (e.g. 315 -> 41.85 C)
            val - 273.15
        };
        if (15.0..=115.0).contains(&c) {
            let cf = c as f32;
            best = Some(match best {
                Some(prev) => prev.max(cf),
                None => cf,
            });
        }
    }
    best
}

impl Drop for PdhThermalProbe {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

// ---------- DXGI VRAM fallback (AMD/Intel GPUs when NVML is absent) ----------

struct DxgiVramProbe {
    adapter: IDXGIAdapter3,
    gpu_name: String,
}

impl DxgiVramProbe {
    fn try_open() -> Option<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut best: Option<(u64, IDXGIAdapter3, String)> = None;
            for i in 0..16u32 {
                let Ok(adapter) = factory.EnumAdapters1(i) else {
                    break;
                };
                let Ok(desc) = adapter.GetDesc1() else {
                    continue;
                };
                // Skip software/virtual adapters with 0 dedicated video memory
                let dedicated = desc.DedicatedVideoMemory as u64;
                if dedicated == 0 {
                    continue;
                }
                if let Ok(a3) = adapter.cast::<IDXGIAdapter3>() {
                    let end = desc
                        .Description
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(desc.Description.len());
                    let name = String::from_utf16_lossy(&desc.Description[..end])
                        .trim()
                        .to_string();
                    if best.as_ref().is_none_or(|(b, _, _)| dedicated > *b) {
                        best = Some((dedicated, a3, name));
                    }
                }
            }
            best.map(|(_, adapter, gpu_name)| Self { adapter, gpu_name })
        }
    }

    fn read_vram(&self) -> Option<(u64, u64)> {
        unsafe {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            if self
                .adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
                .is_ok()
                && info.Budget > 0
            {
                Some((info.CurrentUsage, info.Budget))
            } else {
                None
            }
        }
    }
}

// ---------- Main Native Hardware Telemetry Sampler ----------

pub struct SystemMonitorSampler {
    nvml: Option<NvmlProbe>,
    adl: Option<AdlProbe>,
    pdh_thermal: Option<PdhThermalProbe>,
    dxgi_vram: Option<DxgiVramProbe>,
    prev_net: Option<(Instant, u64, u64)>,
    prev_cpu: Option<(u64, u64, u64)>,
}

impl SystemMonitorSampler {
    pub fn new() -> Self {
        let nvml = NvmlProbe::try_open();
        let adl = AdlProbe::try_open();
        let pdh_thermal = PdhThermalProbe::try_open();
        let dxgi_vram = if nvml.is_none() {
            DxgiVramProbe::try_open()
        } else {
            None
        };
        let mut s = Self {
            nvml,
            adl,
            pdh_thermal,
            dxgi_vram,
            prev_net: None,
            prev_cpu: None,
        };
        // Prime initial deltas for network & CPU%
        let _ = s.sample();
        s
    }

    pub fn sample(&mut self) -> HardwareSnapshot {
        let mut snap = HardwareSnapshot::default();

        // 1. Physical RAM via GlobalMemoryStatusEx
        let mut ms = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        unsafe {
            if GlobalMemoryStatusEx(&mut ms).is_ok() && ms.ullTotalPhys > 0 {
                snap.ram_total_bytes = ms.ullTotalPhys;
                snap.ram_used_bytes = ms.ullTotalPhys.saturating_sub(ms.ullAvailPhys);
                snap.ram_usage_pct =
                    ((snap.ram_used_bytes as f64 / ms.ullTotalPhys as f64) * 100.0).clamp(0.0, 100.0)
                        as f32;
            }
        }

        // 2. CPU utilization via GetSystemTimes delta
        if let Some((idle, kernel, user)) = read_system_times() {
            if let Some((pi, pk, pu)) = self.prev_cpu {
                let d_idle = idle.saturating_sub(pi);
                let d_total = kernel.saturating_sub(pk) + user.saturating_sub(pu);
                if d_total > 0 {
                    let busy = d_total.saturating_sub(d_idle);
                    snap.cpu_usage_pct =
                        ((busy as f64 / d_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
                }
            }
            self.prev_cpu = Some((idle, kernel, user));
        }

        // 3. Network Upload & Download speed via 64-bit GetIfTable2
        if let Some((in_octets, out_octets)) = read_network_octets() {
            let now = Instant::now();
            if let Some((prev_t, prev_in, prev_out)) = self.prev_net {
                let dt = now.duration_since(prev_t).as_secs_f64();
                if dt >= 0.05 {
                    snap.net_down_bps = in_octets.saturating_sub(prev_in) as f64 / dt;
                    snap.net_up_bps = out_octets.saturating_sub(prev_out) as f64 / dt;
                }
            }
            self.prev_net = Some((now, in_octets, out_octets));
        }

        // 4. GPU VRAM & GPU Temperature (NVML primary, DXGI/ADL fallback)
        if let Some(ref nvml) = self.nvml {
            snap.gpu_name = nvml.gpu_name.clone();
            let (temp, vram, util) = nvml.read();
            snap.gpu_temp_c = temp;
            snap.gpu_usage_pct = util;
            if let Some((used, total)) = vram {
                snap.vram_used_bytes = used;
                snap.vram_total_bytes = total;
                snap.vram_usage_pct =
                    ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32;
            }
        } else if let Some(ref dxgi) = self.dxgi_vram {
            snap.gpu_name = dxgi.gpu_name.clone();
            if let Some((used, total)) = dxgi.read_vram() {
                snap.vram_used_bytes = used;
                snap.vram_total_bytes = total;
                snap.vram_usage_pct =
                    ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32;
            }
        }

        // 5. CPU Temperature (+ AMD discrete GPU temp fallback)
        let adl_temps = self.adl.as_ref().map(|a| a.read_temps());
        if snap.gpu_temp_c.is_none() {
            if let Some((_, Some(amd_gpu_t))) = adl_temps {
                snap.gpu_temp_c = Some(amd_gpu_t);
            }
        }

        if let Some(pdh_t) = self.pdh_thermal.as_ref().and_then(|p| p.read_temp_c()) {
            snap.cpu_temp_c = Some(pdh_t);
            snap.cpu_temp_source = "ACPI";
        } else if let Some((Some(soc_t), _)) = adl_temps {
            snap.cpu_temp_c = Some(soc_t);
            snap.cpu_temp_source = "SoC";
        }

        snap
    }
}

impl Default for SystemMonitorSampler {
    fn default() -> Self {
        Self::new()
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn read_system_times() -> Option<(u64, u64, u64)> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() {
            Some((
                filetime_to_u64(idle),
                filetime_to_u64(kernel),
                filetime_to_u64(user),
            ))
        } else {
            None
        }
    }
}

fn read_network_octets() -> Option<(u64, u64)> {
    unsafe {
        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table_ptr).is_err() || table_ptr.is_null() {
            return None;
        }
        let count = (*table_ptr).NumEntries as usize;
        let rows = std::slice::from_raw_parts((*table_ptr).Table.as_ptr(), count);
        let mut total_in = 0u64;
        let mut total_out = 0u64;
        for row in rows {
            if row.OperStatus != IfOperStatusUp {
                continue;
            }
            if row.Type == IF_TYPE_SOFTWARE_LOOPBACK || row.Type == IF_TYPE_TUNNEL {
                continue;
            }
            // Bit 1 of InterfaceAndOperStatusFlags is FilterInterface; bit 0 is HardwareInterface.
            let flags = row.InterfaceAndOperStatusFlags._bitfield;
            let is_hw = (flags & 0x01) != 0;
            let is_filter = (flags & 0x02) != 0;
            if is_filter || !is_hw {
                continue;
            }
            total_in = total_in.saturating_add(row.InOctets);
            total_out = total_out.saturating_add(row.OutOctets);
        }
        FreeMibTable(table_ptr as *const c_void);
        Some((total_in, total_out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_network_speeds_and_gb_cleanly() {
        assert_eq!(format_net_speed(0.0), "0 B/s");
        assert_eq!(format_net_speed(512.0), "512 B/s");
        assert_eq!(format_net_speed(15.5 * 1024.0), "15.5 KB/s");
        assert_eq!(format_net_speed(3.45 * 1024.0 * 1024.0), "3.45 MB/s");
        assert_eq!(
            format_gb_pair(8 * 1024 * 1024 * 1024, 32 * 1024 * 1024 * 1024),
            "8.0/32.0G"
        );
    }

    #[test]
    fn sampler_reads_live_ram_and_sensors() {
        let mut sampler = SystemMonitorSampler::new();
        std::thread::sleep(std::time::Duration::from_millis(120));
        let snap = sampler.sample();
        println!(
            "LIVE_SAMPLE: RAM={:.1}% ({}) VRAM={:.1}% ({}, {}) NET=down:{} up:{} CPU_T={:?}({}) GPU_T={:?} CPU%={:.1}%",
            snap.ram_usage_pct,
            format_gb_pair(snap.ram_used_bytes, snap.ram_total_bytes),
            snap.vram_usage_pct,
            format_gb_pair(snap.vram_used_bytes, snap.vram_total_bytes),
            snap.gpu_name,
            format_net_speed(snap.net_down_bps),
            format_net_speed(snap.net_up_bps),
            snap.cpu_temp_c,
            snap.cpu_temp_source,
            snap.gpu_temp_c,
            snap.cpu_usage_pct
        );
        assert!(snap.ram_total_bytes > 0);
        assert!(snap.ram_usage_pct > 0.0 && snap.ram_usage_pct <= 100.0);
    }
}
