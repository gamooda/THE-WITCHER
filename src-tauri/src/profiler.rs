use chrono::Local;
use csv::WriterBuilder;
use goblin::Object;
use nvml_wrapper::enum_wrappers::device::Clock;
use nvml_wrapper::enums::device::UsedGpuMemory;
use nvml_wrapper::Nvml;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessesToUpdate, System};
use tauri::{AppHandle, Emitter};
use wmi::{WMIConnection};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HMODULE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, THREADENTRY32, TH32CS_SNAPTHREAD,
};
use windows_sys::Win32::System::ProcessStatus::{
    EnumProcessModulesEx, GetModuleFileNameExW, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    PROCESS_MEMORY_COUNTERS_EX, LIST_MODULES_ALL,
};
use windows_sys::Win32::System::Threading::{
    GetProcessAffinityMask, GetProcessIoCounters, GetPriorityClass, GetThreadTimes, OpenProcess,
    OpenThread, IO_COUNTERS, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_INFORMATION, PROCESS_VM_READ, THREAD_QUERY_INFORMATION,
};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessEntry {
    pub pid: u32,
    pub name: String,
    pub exe_path: String,
    pub is_witcher: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StaticInfo {
    pub process_id: u32,
    pub process_name: String,
    pub exe_path: String,
    pub architecture: String,
    pub large_address_aware: Option<bool>,
    pub address_space_limit: String,
    pub affinity: String,
    pub priority: String,
    pub operating_system: String,
    pub cpu_name: String,
    pub logical_cores: usize,
    pub total_memory_mb: f64,
    pub dlls: Vec<String>,
    pub dll_paths: Vec<String>,
    pub non_system_dll_paths: Vec<String>,
    pub detected_hooks: Vec<String>,
    pub override_path: String,
    pub override_files: Vec<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveMetrics {
    pub timestamp: String,
    pub elapsed_ms: f64,
    pub process_id: u32,
    pub fps: Option<f64>,
    pub average_fps: Option<f64>,
    pub low_1_fps: Option<f64>,
    pub frametime_ms: Option<f64>,
    pub present_mode: Option<String>,
    pub display_interval_ms: Option<f64>,
    pub cpu_total_percent: f64,
    pub process_cpu_percent: f64,
    pub max_core_percent: f64,
    pub top_thread_id: Option<u32>,
    pub top_thread_cpu_percent: Option<f64>,
    pub working_set_mb: f64,
    pub private_bytes_mb: Option<f64>,
    pub gpu_percent: Option<f64>,
    pub gpu_vram_mb: Option<f64>,
    pub process_gpu_vram_mb: Option<f64>,
    pub gpu_clock_mhz: Option<f64>,
    pub disk_read_mb_s: Option<f64>,
    pub disk_write_mb_s: Option<f64>,
    pub page_faults_sec: Option<f64>,
    pub affinity: String,
    pub priority: String,
    pub stutter_count: usize,
    pub stutter: bool,
    pub telemetry_note: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StutterEvent {
    pub timestamp: String,
    pub sample_index: usize,
    pub fps: f64,
    pub frametime_ms: f64,
    pub cpu_total_percent: f64,
    pub max_core_percent: f64,
    pub gpu_percent: Option<f64>,
    pub working_set_mb: f64,
    pub disk_read_mb_s: Option<f64>,
    pub disk_write_mb_s: Option<f64>,
    pub page_faults_sec: Option<f64>,
    pub top_thread_id: Option<u32>,
    pub top_thread_cpu_percent: Option<f64>,
    pub reason: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameMetrics {
    pub frame_count: usize,
    pub current_fps: Option<f64>,
    pub average_fps: Option<f64>,
    pub low_1_fps: Option<f64>,
    pub average_frametime_ms: Option<f64>,
    pub current_frametime_ms: Option<f64>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingResult {
    pub report_path: String,
    pub metrics_path: String,
    pub analysis: String,
    pub stutters: usize,
    pub samples: usize,
    pub report_text: String,
    pub frame_metrics: FrameMetrics,
    pub before_frame_metrics: Option<FrameMetrics>,
    pub after_frame_metrics: Option<FrameMetrics>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct GpuEngineCounter {
    Name: Option<String>,
    UtilizationPercentage: Option<f64>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct GpuMemoryCounter {
    Name: Option<String>,
    DedicatedUsage: Option<u64>,
    SharedUsage: Option<u64>,
}

struct NativeSample {
    working_set_mb: f64,
    private_bytes_mb: Option<f64>,
    page_faults: Option<u64>,
    read_bytes: Option<u64>,
    write_bytes: Option<u64>,
    affinity: String,
    priority: String,
}

enum PresentMonMessage {
    Output(String),
    Error(String),
}

struct PresentMonFrame {
    relative_time_ms: Option<f64>,
    frametime_ms: Option<f64>,
    present_mode: Option<String>,
    display_interval_ms: Option<f64>,
}

#[derive(Clone)]
struct TimedFrame {
    relative_time_ms: f64,
    frametime_ms: f64,
}

struct GpuSample {
    utilization: Option<f64>,
    vram_mb: Option<f64>,
    process_vram_mb: Option<f64>,
    clock_mhz: Option<f64>,
    name: Option<String>,
}

struct Aggregate {
    samples: usize,
    cpu_sum: f64,
    process_cpu_sum: f64,
    gpu_sum: f64,
    gpu_samples: usize,
    max_core_peak: f64,
    working_set_peak: f64,
    private_peak: Option<f64>,
    read_peak: Option<f64>,
    write_peak: Option<f64>,
    page_faults_peak: Option<f64>,
    private_samples: usize,
    read_samples: usize,
    write_samples: usize,
    page_fault_samples: usize,
    top_thread_cpu_peak: Option<f64>,
    top_thread_cpu_sum: f64,
    top_thread_cpu_samples: usize,
    frames: usize,
}

impl Aggregate {
    fn new() -> Self {
        Self {
            samples: 0,
            cpu_sum: 0.0,
            process_cpu_sum: 0.0,
            gpu_sum: 0.0,
            gpu_samples: 0,
            max_core_peak: 0.0,
            working_set_peak: 0.0,
            private_peak: None,
            read_peak: None,
            write_peak: None,
            page_faults_peak: None,
            private_samples: 0,
            read_samples: 0,
            write_samples: 0,
            page_fault_samples: 0,
            top_thread_cpu_peak: None,
            top_thread_cpu_sum: 0.0,
            top_thread_cpu_samples: 0,
            frames: 0,
        }
    }

    fn add(&mut self, m: &LiveMetrics) {
        self.samples += 1;
        self.cpu_sum += m.cpu_total_percent;
        self.process_cpu_sum += m.process_cpu_percent;
        if let Some(gpu) = m.gpu_percent {
            self.gpu_sum += gpu;
            self.gpu_samples += 1;
        }
        self.max_core_peak = self.max_core_peak.max(m.max_core_percent);
        self.working_set_peak = self.working_set_peak.max(m.working_set_mb);
        if let Some(value) = m.private_bytes_mb {
            self.private_peak = Some(self.private_peak.unwrap_or(0.0).max(value));
            self.private_samples += 1;
        }
        if let Some(value) = m.disk_read_mb_s {
            self.read_peak = Some(self.read_peak.unwrap_or(0.0).max(value));
            self.read_samples += 1;
        }
        if let Some(value) = m.disk_write_mb_s {
            self.write_peak = Some(self.write_peak.unwrap_or(0.0).max(value));
            self.write_samples += 1;
        }
        if let Some(value) = m.page_faults_sec {
            self.page_faults_peak = Some(self.page_faults_peak.unwrap_or(0.0).max(value));
            self.page_fault_samples += 1;
        }
        if let Some(value) = m.top_thread_cpu_percent {
            self.top_thread_cpu_peak = Some(self.top_thread_cpu_peak.unwrap_or(0.0).max(value));
            self.top_thread_cpu_sum += value;
            self.top_thread_cpu_samples += 1;
        }
    }

    fn average_cpu(&self) -> f64 {
        if self.samples == 0 { 0.0 } else { self.cpu_sum / self.samples as f64 }
    }

    fn average_gpu(&self) -> Option<f64> {
        if self.gpu_samples == 0 { None } else { Some(self.gpu_sum / self.gpu_samples as f64) }
    }
}

pub fn list_processes() -> Vec<ProcessEntry> {
    let mut system = System::new_all();
    system.refresh_processes(ProcessesToUpdate::All, true);
    let mut entries: Vec<ProcessEntry> = system
        .processes()
        .iter()
        .map(|(pid, process)| {
            let name = process.name().to_string_lossy().to_string();
            let exe_path = process.exe().map(|path| path.display().to_string()).unwrap_or_default();
            let is_witcher = name.eq_ignore_ascii_case("witcher.exe")
                || Path::new(&exe_path).file_name().map(|n| n.to_string_lossy().eq_ignore_ascii_case("witcher.exe")).unwrap_or(false);
            ProcessEntry {
                pid: pid.as_u32(),
                name,
                exe_path,
                is_witcher,
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_witcher.cmp(&a.is_witcher)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    entries
}

pub fn logs_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let parent = exe.parent().ok_or_else(|| "Не удалось определить папку приложения".to_string())?;
    Ok(parent.join("logs"))
}

pub fn inspect_process(pid: u32) -> Result<StaticInfo, String> {
    let _ = crate::optimizer::enable_debug_privilege();
    let mut system = System::new_all();
    system.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
    let process = system.process(Pid::from_u32(pid)).ok_or_else(|| "Процесс больше не запущен".to_string())?;
    let exe_path = process.exe().map(|p| p.to_path_buf()).unwrap_or_else(|| {
        module_paths(pid).first().map(PathBuf::from).unwrap_or_default()
    });
    let dll_paths = module_paths(pid);
    let dlls: Vec<String> = dll_paths.iter()
        .filter_map(|path| Path::new(path).file_name().map(|name| name.to_string_lossy().to_string()))
        .collect();
    let non_system_dll_paths: Vec<String> = dll_paths.iter()
        .filter(|path| {
            !is_windows_system_module(path)
                && (path.to_ascii_lowercase().ends_with(".dll")
                    || path.to_ascii_lowercase().ends_with(".asi"))
        })
        .cloned()
        .collect();
    let non_system_dlls: Vec<String> = non_system_dll_paths.iter()
        .filter_map(|path| Path::new(path).file_name().map(|name| name.to_string_lossy().to_string()))
        .collect();
    let hooks = detect_hooks(&non_system_dlls);
    let game_root = exe_path.parent().and_then(Path::parent).unwrap_or(Path::new("."));
    let override_path = game_root.join("Data").join("Override");
    let mut override_files = scan_override(&override_path);
    let mut system_files = scan_override(exe_path.parent().unwrap_or(Path::new(".")));
    system_files.retain(|file| file.to_ascii_lowercase().ends_with(".ini") || file.to_ascii_lowercase().ends_with(".dll") || file.to_ascii_lowercase().ends_with(".asi"));
    for file in system_files {
        let entry = format!("System\\{}", file);
        if !override_files.contains(&entry) {
            override_files.push(entry);
        }
    }
    override_files.sort();
    let (architecture, large_address_aware, address_space_limit) = inspect_pe(&exe_path);
    let (affinity, priority) = native_static(pid);
    let cpu_name = system.cpus().first().map(|c| c.brand().trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "Не определён".to_string());
    let logical_cores = system.cpus().len();
    let operating_system = format!(
        "{} {}",
        System::name().unwrap_or_else(|| "Windows".to_string()),
        System::os_version().unwrap_or_default()
    ).trim().to_string();
    Ok(StaticInfo {
        process_id: pid,
        process_name: process.name().to_string_lossy().to_string(),
        exe_path: exe_path.display().to_string(),
        architecture,
        large_address_aware,
        address_space_limit,
        affinity,
        priority,
        operating_system,
        cpu_name,
        logical_cores,
        total_memory_mb: system.total_memory() as f64 / 1_048_576.0,
        dlls,
        dll_paths,
        non_system_dll_paths,
        detected_hooks: hooks,
        override_path: override_path.display().to_string(),
        override_files,
    })
}

fn inspect_pe(path: &Path) -> (String, Option<bool>, String) {
    let bytes = match fs::read(path) {
        Ok(v) => v,
        Err(_) => return ("Не удалось прочитать PE".to_string(), None, "Неизвестно".to_string()),
    };
    match Object::parse(&bytes) {
        Ok(Object::PE(pe)) => {
            if pe.is_64 {
                ("64-bit".to_string(), None, "Практически без 2/4 ГБ ограничения".to_string())
            } else {
                let laa = pe.header.coff_header.characteristics & 0x0020 != 0;
                let limit = if laa { "До 4 ГБ на 64-битной Windows (LAA)".to_string() } else { "Около 2 ГБ (LAA выключен)".to_string() };
                ("32-bit".to_string(), Some(laa), limit)
            }
        }
        _ => ("Неизвестно".to_string(), None, "Неизвестно".to_string()),
    }
}

fn scan_override(root: &Path) -> Vec<String> {
    if !root.exists() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(v) => v,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if found.len() >= 5000 {
                return found;
            }
            let path = entry.path();
            if path.is_dir() && depth < 4 {
                pending.push((path, depth + 1));
            } else if path.is_file() {
                found.push(path.strip_prefix(root).unwrap_or(&path).display().to_string());
            }
        }
    }
    found.sort();
    found
}

fn is_windows_system_module(path: &str) -> bool {
    let normalized = path.replace('/', "\\").to_ascii_lowercase();
    normalized.starts_with("c:\\windows\\")
        || normalized.starts_with("\\\\?\\c:\\windows\\")
}

fn detect_hooks(dlls: &[String]) -> Vec<String> {
    let mut hooks = Vec::new();
    for dll in dlls {
        let name = dll.to_lowercase();
        let label = if name == "d3d9.dll" {
            Some("d3d9.dll: Direct3D 9 runtime или подмена рендера")
        } else if name == "dxgi.dll" {
            Some("dxgi.dll: DXGI/DXVK/графический перехват")
        } else if name == "dinput8.dll" {
            Some("dinput8.dll: возможный EngineFix/ASI loader")
        } else if name == "d3d11.dll" {
            Some("d3d11.dll: Direct3D 11 или графический хук")
        } else if name == "reshade64.dll" || name == "reshade32.dll" {
            Some("ReShade: постобработка/перехват графики")
        } else if name == "d3d9on12.dll" {
            Some("d3d9on12.dll: слой трансляции D3D9 → D3D12")
        } else if name == "ddraw.dll" {
            Some("ddraw.dll: возможный перехват DirectDraw")
        } else if name == "winmm.dll" {
            Some("winmm.dll: возможный системный/модовый прокси")
        } else {
            None
        };
        if let Some(value) = label {
            hooks.push(value.to_string());
        }
    }
    hooks
}

fn open_process_read(pid: u32) -> HANDLE {
    unsafe {
        let access = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SET_INFORMATION;
        let primary = OpenProcess(access, 0, pid);
        if !primary.is_null() {
            return primary;
        }
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid)
    }
}

fn enum_module_paths(pid: u32) -> Vec<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
    if handle.is_null() {
        return Vec::new();
    }
    let mut needed = 0u32;
    let first = unsafe { EnumProcessModulesEx(handle, std::ptr::null_mut(), 0, &mut needed, LIST_MODULES_ALL) } != 0;
    if !first || needed == 0 {
        unsafe { CloseHandle(handle) };
        return Vec::new();
    }
    let count = (needed as usize + std::mem::size_of::<HMODULE>() - 1) / std::mem::size_of::<HMODULE>();
    let mut modules: Vec<HMODULE> = vec![std::ptr::null_mut(); count];
    let second = unsafe { EnumProcessModulesEx(handle, modules.as_mut_ptr(), (modules.len() * std::mem::size_of::<HMODULE>()) as u32, &mut needed, LIST_MODULES_ALL) } != 0;
    if !second {
        unsafe { CloseHandle(handle) };
        return Vec::new();
    }
    modules.truncate((needed as usize / std::mem::size_of::<HMODULE>()).min(modules.len()));
    let mut paths = Vec::new();
    for module in modules {
        let mut buffer = vec![0u16; 32768];
        let length = unsafe { GetModuleFileNameExW(handle, module, buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        if length > 0 {
            paths.push(String::from_utf16_lossy(&buffer[..length.min(buffer.len())]));
        }
    }
    unsafe { CloseHandle(handle) };
    paths.sort_by_key(|path| path.to_lowercase());
    paths.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    paths
}

fn module_names(pid: u32) -> Vec<String> {
    enum_module_paths(pid)
        .iter()
        .filter_map(|path| Path::new(path).file_name().map(|name| name.to_string_lossy().to_string()))
        .collect()
}

fn module_paths(pid: u32) -> Vec<String> {
    enum_module_paths(pid)
}

fn native_static(pid: u32) -> (String, String) {
    match native_sample(pid) {
        Some(native) => (native.affinity, native.priority),
        None => ("Недоступно".to_string(), "Недоступен".to_string()),
    }
}

fn native_sample(pid: u32) -> Option<NativeSample> {
    static DEBUG_PRIVILEGE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    let _ = DEBUG_PRIVILEGE.get_or_init(crate::optimizer::enable_debug_privilege);
    let handle: HANDLE = open_process_read(pid);
    if handle.is_null() {
        return None;
    }
    let mut memory: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    memory.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let memory_ok = unsafe {
        GetProcessMemoryInfo(
            handle,
            (&mut memory as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            memory.cb,
        )
    } != 0;
    let mut io: IO_COUNTERS = unsafe { std::mem::zeroed() };
    let io_ok = unsafe { GetProcessIoCounters(handle, &mut io) } != 0;
    let mut process_mask: usize = 0;
    let mut system_mask: usize = 0;
    let affinity_ok = unsafe { GetProcessAffinityMask(handle, &mut process_mask, &mut system_mask) } != 0;
    let priority_value = unsafe { GetPriorityClass(handle) };
    unsafe { CloseHandle(handle) };
    Some(NativeSample {
        working_set_mb: if memory_ok { memory.WorkingSetSize as f64 / 1_048_576.0 } else { 0.0 },
        private_bytes_mb: if memory_ok { Some(memory.PrivateUsage as f64 / 1_048_576.0) } else { None },
        page_faults: if memory_ok { Some(memory.PageFaultCount as u64) } else { None },
        read_bytes: if io_ok { Some(io.ReadTransferCount) } else { None },
        write_bytes: if io_ok { Some(io.WriteTransferCount) } else { None },
        affinity: if affinity_ok { affinity_string(process_mask) } else { "Недоступно".to_string() },
        priority: priority_name(priority_value),
    })
}

fn affinity_string(mask: usize) -> String {
    let cores: Vec<String> = (0..usize::BITS)
        .filter(|bit| mask & (1usize << bit) != 0)
        .map(|bit| bit.to_string())
        .collect();
    if cores.is_empty() { "Недоступно".to_string() } else { cores.join(", ") }
}

fn priority_name(value: u32) -> String {
    match value {
        0x00000040 => "Idle",
        0x00004000 => "Below Normal",
        0x00000020 => "Normal",
        0x00008000 => "Above Normal",
        0x00000080 => "High",
        0x00000100 => "Realtime",
        0 => "Недоступен",
        _ => "Неизвестен",
    }.to_string()
}

fn gpu_sample(nvml: Option<&Nvml>, wmi: Option<&WMIConnection>, pid: u32) -> GpuSample {
    let mut utilization = None;
    let mut vram_mb = None;
    let mut process_vram_mb = None;
    let mut clock_mhz = None;
    let mut name = None;
    let pid_marker = format!("pid_{}_", pid).to_lowercase();
    if let Some(connection) = wmi {
        let engines: Vec<GpuEngineCounter> = connection.raw_query(
            "SELECT Name, UtilizationPercentage FROM Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine"
        ).unwrap_or_default();
        let per_process: f64 = engines.iter()
            .filter(|row| row.Name.as_deref().unwrap_or("").to_lowercase().contains(&pid_marker))
            .filter_map(|row| row.UtilizationPercentage)
            .sum();
        if engines.iter().any(|row| row.Name.as_deref().unwrap_or("").to_lowercase().contains(&pid_marker)) {
            utilization = Some(per_process.min(100.0));
        }
        let memory: Vec<GpuMemoryCounter> = connection.raw_query(
            "SELECT Name, DedicatedUsage, SharedUsage FROM Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory"
        ).unwrap_or_default();
        let process_memory: u64 = memory.iter()
            .filter(|row| row.Name.as_deref().unwrap_or("").to_lowercase().contains(&pid_marker))
            .map(|row| row.DedicatedUsage.unwrap_or(0).saturating_add(row.SharedUsage.unwrap_or(0)))
            .sum();
        if memory.iter().any(|row| row.Name.as_deref().unwrap_or("").to_lowercase().contains(&pid_marker)) {
            process_vram_mb = Some(process_memory as f64 / 1_048_576.0);
        }
    }
    if let Some(manager) = nvml {
        if let Ok(device) = manager.device_by_index(0) {
            name = device.name().ok();
            if let Ok(rates) = device.utilization_rates() {
                if utilization.is_none() {
                    utilization = Some(rates.gpu as f64);
                }
            }
            if let Ok(memory) = device.memory_info() {
                vram_mb = Some(memory.used as f64 / 1_048_576.0);
            }
            if let Ok(clock) = device.clock_info(Clock::Graphics) {
                clock_mhz = Some(clock as f64);
            }
            if process_vram_mb.is_none() {
                if let Ok(processes) = device.running_graphics_processes() {
                    for process in processes {
                        if process.pid == pid {
                            if let UsedGpuMemory::Used(bytes) = process.used_gpu_memory {
                                process_vram_mb = Some(bytes as f64 / 1_048_576.0);
                            }
                        }
                    }
                }
            }
        }
    }
    GpuSample { utilization, vram_mb, process_vram_mb, clock_mhz, name }
}

fn normalize_presentmon_header(value: &str) -> String {
    value.trim_start_matches('\u{feff}').trim().trim_start_matches('\u{feff}').trim().to_lowercase()
}

fn parse_presentmon_line(
    line: &str,
    header: &mut Option<Vec<String>>,
    previous_time: &mut Option<f64>,
    first_row_time_ms: &mut Option<f64>,
) -> Option<PresentMonFrame> {
    let normalized_line = line.trim_start_matches('\u{feff}').trim_start();
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(normalized_line.as_bytes());
    let record = reader.records().next()?.ok()?;
    let values: Vec<String> = record.iter()
        .map(|value| value.trim().trim_start_matches('\u{feff}').trim().to_string())
        .collect();
    let normalized: Vec<String> = values.iter()
        .map(|value| normalize_presentmon_header(value))
        .collect();

    let is_header = normalized.iter().any(|value| {
        matches!(
            value.as_str(),
            "timeinseconds"
                | "timeinms"
                | "cpustarttime"
                | "cpustarttimeinms"
                | "cpustarttimeinseconds"
                | "msbetweenpresents"
                | "msbetweendisplaychange"
                | "msgpubusy"
                | "mscpubusy"
                | "frametime"
                | "msbetweenappstart"
                | "presentmode"
                | "dropped"
                | "syncinterval"
        )
    });
    if is_header {
        *header = Some(normalized);
        *previous_time = None;
        *first_row_time_ms = None;
        return None;
    }

    let headers = header.as_ref()?;
    let find_column = |names: &[&str]| {
        names.iter().find_map(|name| {
            let normalized_name = name.to_lowercase();
            headers.iter().position(|value| value == &normalized_name)
        })
    };

    let dropped_index = find_column(&["Dropped"]);
    if let Some(index) = dropped_index {
        let dropped = values.get(index).map(|value| value.to_lowercase());
        if matches!(dropped.as_deref(), Some("1" | "true" | "yes" | "dropped")) {
            return None;
        }
    }

    let time_index = find_column(&[
        "TimeInMs",
        "TimeInSeconds",
        "CPUStartTimeInMs",
        "CPUStartTimeInSeconds",
        "CPUStartTime",
    ]);
    let current_time_seconds = time_index.and_then(|index| {
        let raw_time = values.get(index)?.parse::<f64>().ok()?;
        if !raw_time.is_finite() {
            return None;
        }
        let column = headers.get(index).map(String::as_str).unwrap_or("");
        let time_in_seconds = if matches!(column, "timeinms" | "cpustarttimeinms" | "cpustarttime") {
            raw_time / 1000.0
        } else {
            raw_time
        };
        Some(time_in_seconds)
    });

    let present_mode = find_column(&["PresentMode"])
        .and_then(|index| values.get(index))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let display_interval_ms = find_column(&["MsBetweenDisplayChange"])
        .and_then(|index| values.get(index))
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0 && *value < 10000.0);
    let frametime_ms = find_column(&["MsBetweenPresents"])
        .and_then(|index| values.get(index))
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0 && *value < 10000.0);

    let resolved_frametime = if let Some(frame) = frametime_ms {
        if let Some(time) = current_time_seconds {
            *previous_time = Some(time);
        }
        Some(frame)
    } else if let Some(time) = current_time_seconds {
        let frame = previous_time.map(|previous| (time - previous) * 1000.0);
        *previous_time = Some(time);
        frame.filter(|value| value.is_finite() && *value > 0.0 && *value < 10000.0)
    } else {
        None
    };

    let relative_time_ms = if resolved_frametime.is_some() {
        current_time_seconds.map(|time| {
            let row_time_ms = time * 1000.0;
            let first_time_ms = first_row_time_ms.get_or_insert(row_time_ms);
            (row_time_ms - *first_time_ms).max(0.0)
        })
    } else {
        None
    };

    if resolved_frametime.is_none() && present_mode.is_none() && display_interval_ms.is_none() && current_time_seconds.is_none() {
        return None;
    }

    Some(PresentMonFrame {
        relative_time_ms,
        frametime_ms: resolved_frametime,
        present_mode,
        display_interval_ms,
    })
}

fn is_dwm_composed_30fps(present_mode: Option<&str>, display_interval_ms: Option<f64>) -> bool {
    present_mode
        .map(|value| value.to_ascii_lowercase().contains("composed: copy"))
        .unwrap_or(false)
        && display_interval_ms
            .map(|value| (30.0..=36.7).contains(&value))
            .unwrap_or(false)
}

struct PresentMonCsvReader {
    path: PathBuf,
    offset: u64,
    pending: String,
    header: Option<Vec<String>>,
    previous_time: Option<f64>,
    first_row_time_ms: Option<f64>,
}

impl PresentMonCsvReader {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: 0,
            pending: String::new(),
            header: None,
            previous_time: None,
            first_row_time_ms: None,
        }
    }

    fn read_available(&mut self) -> Vec<PresentMonFrame> {
        if let Ok(mut file) = File::open(&self.path) {
            if file.seek(SeekFrom::Start(self.offset)).is_ok() {
                let mut chunk = String::new();
                if file.read_to_string(&mut chunk).is_ok() && !chunk.is_empty() {
                    self.offset += chunk.len() as u64;
                    self.pending.push_str(&chunk);
                }
            }
        }
        self.take_complete_lines()
    }

    fn finish(&mut self) -> Vec<PresentMonFrame> {
        let mut frames = self.read_available();
        let trailing = std::mem::take(&mut self.pending);
        if !trailing.trim().is_empty() {
            if let Some(frame) = parse_presentmon_line(
                trailing.trim_end_matches(['\r', '\n']),
                &mut self.header,
                &mut self.previous_time,
                &mut self.first_row_time_ms,
            ) {
                frames.push(frame);
            }
        }
        frames
    }

    fn take_complete_lines(&mut self) -> Vec<PresentMonFrame> {
        let mut frames = Vec::new();
        while let Some(position) = self.pending.find('\n') {
            let line = self.pending[..position].to_string();
            self.pending.drain(..=position);
            if let Some(frame) = parse_presentmon_line(
                line.trim_end_matches('\r'),
                &mut self.header,
                &mut self.previous_time,
                &mut self.first_row_time_ms,
            ) {
                frames.push(frame);
            }
        }
        frames
    }
}

fn presentmon_probe(exe: &Path) -> (String, Vec<String>, Vec<String>, String) {
    match Command::new(exe)
        .arg("--help")
        .creation_flags(0x08000000)
        .output()
    {
        Ok(output) => {
            let stdout: Vec<String> = String::from_utf8_lossy(&output.stdout)
                .lines()
                .take(3)
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
            let stderr: Vec<String> = String::from_utf8_lossy(&output.stderr)
                .lines()
                .take(3)
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
            let version = stdout.iter().chain(stderr.iter())
                .find(|line| line.to_ascii_lowercase().contains("presentmon"))
                .cloned()
                .unwrap_or_else(|| "Не удалось определить по --help".to_string());
            let status = output.status.code()
                .map(|code| format!("код {}", code))
                .unwrap_or_else(|| "завершён сигналом".to_string());
            (version, stdout, stderr, status)
        }
        Err(error) => (
            "Не удалось определить".to_string(),
            Vec::new(),
            vec![format!("Ошибка запуска --help: {}", error)],
            format!("ошибка: {}", error),
        ),
    }
}

fn terminate_presentmon_session(exe: &Path, session_name: &str) -> String {
    match Command::new(exe)
        .arg("--session_name")
        .arg(session_name)
        .arg("--terminate_existing_session")
        .creation_flags(0x08000000)
        .output()
    {
        Ok(output) => format!(
            "terminate_existing_session: код {}",
            output.status.code().map(|code| code.to_string()).unwrap_or_else(|| "н/д".to_string())
        ),
        Err(error) => format!("terminate_existing_session: {}", error),
    }
}


struct PresentMonProcess {
    child: Option<Child>,
    exe: PathBuf,
    session_name: String,
}

impl PresentMonProcess {
    fn new(child: Child, exe: PathBuf, session_name: String) -> Self {
        Self {
            child: Some(child),
            exe,
            session_name,
        }
    }

    fn request_shutdown(&self) -> String {
        terminate_presentmon_session(&self.exe, &self.session_name)
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    fn kill(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
        }
    }

    fn wait(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
    }
}

impl Drop for PresentMonProcess {
    fn drop(&mut self) {
        if self.child.is_none() {
            return;
        }
        let _ = self.request_shutdown();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match self.try_wait() {
                Ok(Some(_)) => {
                    self.wait();
                    return;
                }
                Ok(None) => thread::sleep(Duration::from_millis(100)),
                Err(_) => break,
            }
        }
        self.kill();
        self.wait();
    }
}

fn quote_command_argument(value: &str) -> String {
    if value.chars().any(char::is_whitespace) || value.contains('"') {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

fn presentmon_csv_preview(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .map(|content| content.lines().take(3).map(str::to_string).collect())
        .unwrap_or_else(|error| vec![format!("Не удалось прочитать временный CSV: {}", error)])
}

fn filetime_value(value: FILETIME) -> u64 {
    ((value.dwHighDateTime as u64) << 32) | value.dwLowDateTime as u64
}

fn sample_top_thread(pid: u32, previous: &mut HashMap<u32, u64>, elapsed: Duration) -> (Option<u32>, Option<f64>) {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot.is_null() || snapshot as isize == -1 { return (None, None); }
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let elapsed_seconds = elapsed.as_secs_f64().max(0.001);
    let mut active = HashSet::new();
    let mut top_thread = None;
    let mut top_percent = None;
    let mut ok = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while ok {
        if entry.th32OwnerProcessID == pid {
            let thread_id = entry.th32ThreadID;
            let handle = unsafe { OpenThread(THREAD_QUERY_INFORMATION, 0, thread_id) };
            if !handle.is_null() {
                let mut creation: FILETIME = unsafe { std::mem::zeroed() };
                let mut exit: FILETIME = unsafe { std::mem::zeroed() };
                let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
                let mut user: FILETIME = unsafe { std::mem::zeroed() };
                if unsafe { GetThreadTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } != 0 {
                    active.insert(thread_id);
                    let total = filetime_value(kernel).saturating_add(filetime_value(user));
                    if let Some(previous_total) = previous.insert(thread_id, total) {
                        let delta = total.saturating_sub(previous_total) as f64;
                        let percent = (delta / 10_000_000.0 / elapsed_seconds * 100.0).clamp(0.0, 100.0);
                        if top_percent.map(|current| percent > current).unwrap_or(true) {
                            top_thread = Some(thread_id);
                            top_percent = Some(percent);
                        }
                    }
                }
                unsafe { CloseHandle(handle) };
            }
        }
        ok = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    previous.retain(|thread_id, _| active.contains(thread_id));
    (top_thread, top_percent)
}

fn frame_summary(frame_times: &VecDeque<f64>) -> (Option<f64>, Option<f64>, Option<f64>) {
    if frame_times.is_empty() {
        return (None, None, None);
    }
    let values: Vec<f64> = frame_times.iter().copied().collect();
    let average = values.iter().sum::<f64>() / values.len() as f64;
    let current = values.last().map(|v| 1000.0 / v);
    let average_fps = if average > 0.0 { Some(1000.0 / average) } else { None };
    let mut slowest = values;
    slowest.sort_by(|a, b| b.total_cmp(a));
    let count = ((slowest.len() as f64 * 0.01).ceil() as usize).max(1);
    let low_average = slowest.iter().take(count).sum::<f64>() / count as f64;
    let low_1 = if low_average > 0.0 { Some(1000.0 / low_average) } else { None };
    (current, average_fps, low_1)
}

fn store_presentmon_frame(
    relative_time_ms: Option<f64>,
    frametime_ms: Option<f64>,
    all_frames: &mut Vec<TimedFrame>,
    recent_frames: &mut VecDeque<f64>,
) -> Option<(f64, f64)> {
    let frametime = frametime_ms.filter(|value| value.is_finite() && *value > 0.0 && *value < 10000.0)?;
    let relative_time = relative_time_ms
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or_else(|| {
            all_frames
                .last()
                .map(|previous| previous.relative_time_ms + frametime)
                .unwrap_or(0.0)
        });
    all_frames.push(TimedFrame {
        relative_time_ms: relative_time,
        frametime_ms: frametime,
    });
    recent_frames.push_back(frametime);
    while recent_frames.len() > 1000 {
        recent_frames.pop_front();
    }
    Some((relative_time, frametime))
}

fn calculate_frame_metrics(frames: &[TimedFrame]) -> FrameMetrics {
    let mut ordered: Vec<&TimedFrame> = frames
        .iter()
        .filter(|frame| {
            frame.relative_time_ms.is_finite()
                && frame.relative_time_ms >= 0.0
                && frame.frametime_ms.is_finite()
                && frame.frametime_ms > 0.0
                && frame.frametime_ms < 10000.0
        })
        .collect();
    ordered.sort_by(|left, right| left.relative_time_ms.total_cmp(&right.relative_time_ms));
    if ordered.is_empty() {
        return FrameMetrics {
            frame_count: 0,
            current_fps: None,
            average_fps: None,
            low_1_fps: None,
            average_frametime_ms: None,
            current_frametime_ms: None,
        };
    }
    let frametimes: Vec<f64> = ordered.iter().map(|frame| frame.frametime_ms).collect();
    let average_frametime = frametimes.iter().sum::<f64>() / frametimes.len() as f64;
    let current_frametime = frametimes.last().copied();
    let current_fps = current_frametime.map(|value| 1000.0 / value);
    let average_fps = if average_frametime > 0.0 {
        Some(1000.0 / average_frametime)
    } else {
        None
    };
    let mut slowest = frametimes;
    slowest.sort_by(|left, right| right.total_cmp(left));
    let slow_count = ((slowest.len() as f64 * 0.01).ceil() as usize).max(1);
    let slow_average = slowest.iter().take(slow_count).sum::<f64>() / slow_count as f64;
    let low_1_fps = if slow_average > 0.0 {
        Some(1000.0 / slow_average)
    } else {
        None
    };
    FrameMetrics {
        frame_count: ordered.len(),
        current_fps,
        average_fps,
        low_1_fps,
        average_frametime_ms: Some(average_frametime),
        current_frametime_ms: current_frametime,
    }
}

fn split_frame_metrics(
    frames: &[TimedFrame],
    marker_elapsed_ms: Option<f64>,
) -> Option<(FrameMetrics, FrameMetrics)> {
    let marker = marker_elapsed_ms?;
    let before: Vec<TimedFrame> = frames
        .iter()
        .filter(|frame| frame.relative_time_ms < marker)
        .cloned()
        .collect();
    let after: Vec<TimedFrame> = frames
        .iter()
        .filter(|frame| frame.relative_time_ms >= marker)
        .cloned()
        .collect();
    Some((calculate_frame_metrics(&before), calculate_frame_metrics(&after)))
}

fn median(values: &VecDeque<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted: Vec<f64> = values.iter().copied().collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    Some(sorted[sorted.len() / 2])
}

fn build_analysis(
    info: &StaticInfo,
    aggregate: &Aggregate,
    stutters: &[StutterEvent],
    present_mode: Option<&str>,
    display_interval_ms: Option<f64>,
) -> String {
    let average_gpu = aggregate.average_gpu();
    let high_single_core = aggregate.top_thread_cpu_peak.map(|value| value >= 90.0).unwrap_or(false)
        && average_gpu.map(|value| value < 85.0).unwrap_or(true);
    let high_gpu = average_gpu.map(|v| v >= 90.0).unwrap_or(false);
    let disk_related = stutters.iter().any(|s| s.disk_read_mb_s.unwrap_or(0.0) >= 8.0 || s.disk_write_mb_s.unwrap_or(0.0) >= 8.0 || s.page_faults_sec.unwrap_or(0.0) >= 300.0)
        && (aggregate.read_peak.unwrap_or(0.0) >= 8.0 || aggregate.write_peak.unwrap_or(0.0) >= 8.0 || aggregate.page_faults_peak.unwrap_or(0.0) >= 300.0);
    let ram_limit = info.architecture == "32-bit"
        && aggregate.private_peak.map(|value| {
            (info.large_address_aware == Some(false) && value >= 1500.0)
                || (info.large_address_aware == Some(true) && value >= 3000.0)
        }).unwrap_or(false);
    let ram_pressure = aggregate.private_peak.map(|value| value >= info.total_memory_mb * 0.85).unwrap_or(false);
    let third_party = !info.detected_hooks.is_empty();
    let mut findings = Vec::new();
    if ram_limit {
        findings.push(format!("Основной риск: приближение к адресному лимиту 32-битного witcher.exe. Пиковый Private Bytes: {:.0} МБ; лимит: {}.", aggregate.private_peak.unwrap_or(0.0), info.address_space_limit));
    } else if ram_pressure {
        findings.push(format!("Основной риск: высокий объём Private Bytes относительно установленной RAM. Пик: {:.0} МБ из {:.0} МБ.", aggregate.private_peak.unwrap_or(0.0), info.total_memory_mb));
    }
    if high_single_core {
        findings.push(format!("Возможен упор в главный поток игры: максимальная загрузка одного потока witcher.exe достигала {:.1}% при средней загрузке GPU {:.1}%.", aggregate.top_thread_cpu_peak.unwrap_or(0.0), average_gpu.unwrap_or(0.0)));
    }
    if high_gpu {
        findings.push(format!("Возможен упор в GPU: средняя загрузка GPU по доступным замерам {:.1}%.", average_gpu.unwrap_or(0.0)));
    }
    if disk_related {
        findings.push(format!("Есть признаки подгрузок/памяти во время просадок: пик чтения {:.1} МБ/с, записи {:.1} МБ/с, Page Faults/sec {:.0}. Эти счётчики показывают корреляцию, но сами по себе не доказывают задержку диска.", aggregate.read_peak.unwrap_or(0.0), aggregate.write_peak.unwrap_or(0.0), aggregate.page_faults_peak.unwrap_or(0.0)));
    }
    if third_party {
        findings.push(format!("Обнаружены потенциальные графические/модовые перехватчики: {}. Их наличие не доказывает, что они вызывают статтеры; для проверки сравните запись с отключёнными хуками.", info.detected_hooks.join("; ")));
    }
    if findings.is_empty() {
        findings.push("По собранным данным явное узкое место не выделено. Сравните моменты просадок в CSV с загрузкой ядер, GPU, RAM, диском и DLL. Отсутствие корреляции не исключает задержки внутри движка или драйвера.".to_string());
    }
    if stutters.is_empty() {
        if aggregate.frames == 0 {
            findings.push("PresentMon не передал данные кадров. Отсутствие статтеров не подтверждено.".to_string());
        } else {
            findings.push("За время записи не зарегистрированы кадры с интервалом выше 20 мс или более чем вдвое выше локальной медианы.".to_string());
        }
    } else {
        findings.push(format!("Зарегистрировано статтеров: {}.", stutters.len()));
    }
    findings.push(format!(
        "PresentMode: {} | MsBetweenDisplayChange: {} ms.",
        present_mode.unwrap_or("н/д"),
        display_interval_ms.map(|value| format!("{:.2}", value)).unwrap_or_else(|| "н/д".to_string())
    ));
    if is_dwm_composed_30fps(present_mode, display_interval_ms) {
        findings.push("ПРЕДУПРЕЖДЕНИЕ: Composed: Copy и MsBetweenDisplayChange около 33,3 мс указывают на оконный вывод через композитор DWM с жёстким ограничением около 30 FPS. Проверьте полноэкранный режим, V-Sync и частоту обновления дисплея.".to_string());
    }
    findings.join("\n")
}

fn metric_values<F>(samples: &[LiveMetrics], selector: F) -> Vec<f64>
where
    F: Fn(&LiveMetrics) -> Option<f64>,
{
    samples.iter().filter_map(selector).filter(|value| value.is_finite()).collect()
}

fn percentile_value(values: &[f64], percentile: f64) -> f64 {
    if values.len() == 1 {
        return values[0];
    }
    let position = (values.len() - 1) as f64 * percentile;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    if lower == upper {
        values[lower]
    } else {
        values[lower] + (values[upper] - values[lower]) * (position - lower as f64)
    }
}

fn percentile_summary(mut values: Vec<f64>) -> String {
    if values.is_empty() {
        return "н/д".to_string();
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let min = values[0];
    let p1 = percentile_value(&values, 0.01);
    let p5 = percentile_value(&values, 0.05);
    let median = percentile_value(&values, 0.5);
    let average = values.iter().sum::<f64>() / values.len() as f64;
    let max = *values.last().unwrap_or(&average);
    format!("{:.2} / {:.2} / {:.2} / {:.2} / {:.2} / {:.2}", min, p1, p5, median, average, max)
}

fn average_metric<F>(samples: &[LiveMetrics], selector: F) -> Option<f64>
where
    F: Fn(&LiveMetrics) -> Option<f64>,
{
    let values = metric_values(samples, selector);
    if values.is_empty() {
        None
    } else {
        Some(values.iter().sum::<f64>() / values.len() as f64)
    }
}

fn phase_stutter_count(stutters: &[StutterEvent], start: usize, end: usize) -> usize {
    stutters.iter().filter(|event| event.sample_index >= start && event.sample_index < end).count()
}

fn comparison_delta(before: Option<f64>, after: Option<f64>, suffix: &str) -> String {
    match (before, after) {
        (Some(before), Some(after)) => {
            let delta = after - before;
            let percent = if before.abs() > f64::EPSILON {
                format!("{:+.1}%", delta / before.abs() * 100.0)
            } else {
                "процент н/д".to_string()
            };
            format!("{:+.2}{} ({})", delta, suffix, percent)
        }
        _ => "н/д".to_string(),
    }
}

fn comparison_line(label: &str, before: Option<f64>, after: Option<f64>, suffix: &str) -> String {
    let before_text = before.map(|value| format!("{:.2}{}", value, suffix)).unwrap_or_else(|| "н/д".to_string());
    let after_text = after.map(|value| format!("{:.2}{}", value, suffix)).unwrap_or_else(|| "н/д".to_string());
    let delta = comparison_delta(before, after, suffix);
    format!("{:<20} | {:>10} | {:>10} | {:>24}\n", label, before_text, after_text, delta)
}

fn comparison_count_line(label: &str, before: usize, after: usize) -> String {
    let delta = after as i64 - before as i64;
    let percent = if before > 0 {
        format!("{:+.1}%", delta as f64 / before as f64 * 100.0)
    } else {
        "процент н/д".to_string()
    };
    format!("{:<20} | {:>10} | {:>10} | {:>24}\n", label, before, after, format!("{:+} ({})", delta, percent))
}

fn format_report(
    info: &StaticInfo,
    aggregate: &Aggregate,
    stutters: &[StutterEvent],
    samples: &[LiveMetrics],
    frame_samples: &[TimedFrame],
    frame_metrics: &FrameMetrics,
    phase_frame_metrics: Option<&(FrameMetrics, FrameMetrics)>,
    marker_elapsed_ms: Option<f64>,
    optimization_marker: Option<usize>,
    analysis: &str,
    note: &str,
    pm_diagnostics: &str,
    gpu_name: Option<&str>,
    present_mode: Option<&str>,
    display_interval_ms: Option<f64>,
    optimization_was_active: bool,
    started: &str,
    ended: &str,
) -> String {
    let mut report = String::new();
    report.push_str("WITCHER PROFILER | AI PERFORMANCE REPORT\n");
    report.push_str("=========================================\n");
    report.push_str(&format!("Период: {} — {}\n", started, ended));
    report.push_str(&format!("Процесс: {} | PID: {}\nПуть: {}\n", info.process_name, info.process_id, info.exe_path));
    report.push_str(&format!("ОС: {} | CPU: {} | Ядер: {} | RAM: {:.0} МБ\n", info.operating_system, info.cpu_name, info.logical_cores, info.total_memory_mb));
    report.push_str(&format!("GPU: {}\nАрхитектура: {} | LAA: {} | Адресный лимит: {}\n", gpu_name.unwrap_or("н/д"), info.architecture, info.large_address_aware.map(|value| if value { "Включён" } else { "Выключен" }).unwrap_or("н/д"), info.address_space_limit));
    report.push_str(&format!("Приоритет: {} | Affinity: {}\n", info.priority, info.affinity));
    report.push_str(&format!("Точек телеметрии: {} | Кадров PresentMon: {} | FPS avg: {} | 1% Low: {} | Frametime avg: {} мс | Статтеров: {}\n", aggregate.samples, aggregate.frames, frame_metrics.average_fps.map(|value| format!("{:.2}", value)).unwrap_or_else(|| "н/д".to_string()), frame_metrics.low_1_fps.map(|value| format!("{:.2}", value)).unwrap_or_else(|| "н/д".to_string()), frame_metrics.average_frametime_ms.map(|value| format!("{:.2}", value)).unwrap_or_else(|| "н/д".to_string()), stutters.len()));
    report.push_str(&format!("PresentMon: {}\n", note));
    report.push_str(&format!(
        "PresentMode: {} | MsBetweenDisplayChange: {} ms\n\n",
        present_mode.unwrap_or("н/д"),
        display_interval_ms.map(|value| format!("{:.2}", value)).unwrap_or_else(|| "н/д".to_string())
    ));

    report.push_str("НЕСИСТЕМНЫЕ DLL / МОДЫ\n----------------------\n");
    if info.non_system_dll_paths.is_empty() {
        report.push_str("Не обнаружены или список модулей недоступен.\n");
    } else {
        for path in info.non_system_dll_paths.iter().take(40) {
            report.push_str(path);
            report.push('\n');
        }
        if info.non_system_dll_paths.len() > 40 {
            report.push_str(&format!("... ещё {} модулей\n", info.non_system_dll_paths.len() - 40));
        }
    }
    report.push_str(&format!("Хуки: {}\n", if info.detected_hooks.is_empty() { "нет".to_string() } else { info.detected_hooks.join("; ") }));
    let override_files: Vec<&String> = info.override_files.iter()
        .filter(|path| !path.starts_with("System\\") && !path.starts_with("System/"))
        .collect();
    report.push_str(&format!("Data/Override: {} файлов | путь: {}\n", override_files.len(), info.override_path));
    for path in override_files.iter().take(12) {
        report.push_str(&format!("  {}\n", path));
    }
    if override_files.len() > 12 {
        report.push_str(&format!("  ... ещё {} файлов\n", override_files.len() - 12));
    }
    report.push('\n');

    report.push_str("ДО / ПОСЛЕ ОПТИМИЗАЦИИ\n----------------------\n");
    if let Some(marker) = optimization_marker {
        let split = marker.min(samples.len());
        let before = &samples[..split];
        let after = &samples[split..];
        report.push_str(&format!("{:<20} | {:>10} | {:>10} | {:>24}\n", "Метрика", "ДО", "ПОСЛЕ", "ИЗМЕНЕНИЕ"));
        report.push_str("---------------------+------------+------------+--------------------------\n");
        report.push_str(&format!("Маркер сэмпла: {} | Время кадра: {} мс\n", marker, marker_elapsed_ms.map(|value| format!("{:.1}", value)).unwrap_or_else(|| "н/д".to_string())));
        let before_frames = phase_frame_metrics.map(|value| &value.0);
        let after_frames = phase_frame_metrics.map(|value| &value.1);
        report.push_str(&comparison_line("Средний FPS", before_frames.and_then(|value| value.average_fps), after_frames.and_then(|value| value.average_fps), ""));
        report.push_str(&comparison_line("1% Low FPS", before_frames.and_then(|value| value.low_1_fps), after_frames.and_then(|value| value.low_1_fps), ""));
        report.push_str(&comparison_line("Frametime avg", before_frames.and_then(|value| value.average_frametime_ms), after_frames.and_then(|value| value.average_frametime_ms), " ms"));
        report.push_str(&comparison_line("Main thread avg", average_metric(before, |s| s.top_thread_cpu_percent), average_metric(after, |s| s.top_thread_cpu_percent), "%"));
        report.push_str(&comparison_line("Peak core avg", average_metric(before, |s| Some(s.max_core_percent)), average_metric(after, |s| Some(s.max_core_percent)), "%"));
        report.push_str(&comparison_line("GPU avg", average_metric(before, |s| s.gpu_percent), average_metric(after, |s| s.gpu_percent), "%"));
        let disk_before = average_metric(before, |s| Some(s.disk_read_mb_s.unwrap_or(0.0) + s.disk_write_mb_s.unwrap_or(0.0)));
        let disk_after = average_metric(after, |s| Some(s.disk_read_mb_s.unwrap_or(0.0) + s.disk_write_mb_s.unwrap_or(0.0)));
        report.push_str(&comparison_line("Disk R+W avg", disk_before, disk_after, " MB/s"));
        report.push_str(&comparison_count_line("Stutters", phase_stutter_count(stutters, 0, split), phase_stutter_count(stutters, split, samples.len())));
    } else if optimization_was_active {
        report.push_str("Оптимизация была активна до начала записи; фаза ДО отсутствует. Для сравнения начните запись до применения оптимизации.\n");
    } else {
        report.push_str("Нажмите «Оптимизировать» во время активной записи, чтобы сравнить показатели до и после.\n");
    }
    report.push('\n');

    report.push_str("ПЕРЦЕНТИЛИ МЕТРИК\n-----------------\n");
    report.push_str("Формат: Min / P1 / P5 / Median / Avg / Max\n");
    let frame_fps_values: Vec<f64> = frame_samples
        .iter()
        .filter(|frame| frame.frametime_ms.is_finite() && frame.frametime_ms > 0.0)
        .map(|frame| 1000.0 / frame.frametime_ms)
        .collect();
    let frame_low_values: Vec<f64> = frame_metrics.low_1_fps.into_iter().collect();
    let frame_frametime_values: Vec<f64> = frame_samples.iter().map(|frame| frame.frametime_ms).collect();
    let rows = [
        ("FPS", frame_fps_values, ""),
        ("1% Low FPS", frame_low_values, ""),
        ("Frametime ms", frame_frametime_values, ""),
        ("Main thread %", metric_values(samples, |s| s.top_thread_cpu_percent), ""),
        ("Peak core %", metric_values(samples, |s| Some(s.max_core_percent)), ""),
        ("Total CPU %", metric_values(samples, |s| Some(s.cpu_total_percent)), ""),
        ("Process CPU %", metric_values(samples, |s| Some(s.process_cpu_percent)), ""),
        ("GPU %", metric_values(samples, |s| s.gpu_percent), ""),
        ("Working set MB", metric_values(samples, |s| Some(s.working_set_mb)), ""),
        ("Private bytes MB", metric_values(samples, |s| s.private_bytes_mb), ""),
        ("GPU VRAM MB", metric_values(samples, |s| s.gpu_vram_mb), ""),
        ("Process VRAM MB", metric_values(samples, |s| s.process_gpu_vram_mb), ""),
        ("Disk read MB/s", metric_values(samples, |s| s.disk_read_mb_s), ""),
        ("Disk write MB/s", metric_values(samples, |s| s.disk_write_mb_s), ""),
        ("Page faults/s", metric_values(samples, |s| s.page_faults_sec), ""),
    ];
    for (label, values, _) in rows {
        report.push_str(&format!("{:<20} {}\n", label, percentile_summary(values)));
    }
    report.push('\n');

    report.push_str("ПЕРВИЧНЫЙ ВЕРДИКТ\n-----------------\n");
    report.push_str(analysis);
    report.push_str("\n\nТОП-15 СТАТТЕРОВ | САМЫЕ ТЯЖЁЛЫЕ\n--------------------------------\n");
    let mut ranked: Vec<&StutterEvent> = stutters.iter().collect();
    ranked.sort_by(|a, b| b.frametime_ms.total_cmp(&a.frametime_ms));
    if ranked.is_empty() {
        report.push_str("Статтеры не зарегистрированы.\n");
    } else {
        for (index, event) in ranked.iter().take(15).enumerate() {
            report.push_str(&format!(
                "{:02}. {} | FPS {:.1} | {:.2} ms | Thread {:.1}% (TID {}) | Core {:.1}% | GPU {} | Disk R/W {}/{} MB/s | PF/s {} | {}\n",
                index + 1,
                event.timestamp,
                event.fps,
                event.frametime_ms,
                event.top_thread_cpu_percent.unwrap_or(0.0),
                event.top_thread_id.map(|value| value.to_string()).unwrap_or_else(|| "н/д".to_string()),
                event.max_core_percent,
                event.gpu_percent.map(|value| format!("{:.1}%", value)).unwrap_or_else(|| "н/д".to_string()),
                event.disk_read_mb_s.map(|value| format!("{:.2}", value)).unwrap_or_else(|| "н/д".to_string()),
                event.disk_write_mb_s.map(|value| format!("{:.2}", value)).unwrap_or_else(|| "н/д".to_string()),
                event.page_faults_sec.map(|value| format!("{:.0}", value)).unwrap_or_else(|| "н/д".to_string()),
                event.reason
            ));
        }
    }
    report.push_str("\nPRESENTMON DIAGNOSTICS\n---------------------\n");
    report.push_str(&format!("{}\n", pm_diagnostics));
    let max_chars = 14500usize;
    let mut chars = report.chars();
    let compact: String = chars.by_ref().take(max_chars - 55).collect();
    if chars.next().is_some() {
        format!("{}...\n[Отчёт сокращён до лимита 14500 символов]\n", compact)
    } else {
        report
    }
}

fn average_optional(value: Option<f64>) -> String {
    value.map(|v| format!("{:.1}%", v)).unwrap_or_else(|| "н/д".to_string())
}

pub fn run_session(
    app: AppHandle,
    pid: u32,
    stop: Arc<AtomicBool>,
    result: Arc<Mutex<Option<RecordingResult>>>,
    sample_index: Arc<AtomicUsize>,
    optimization_marker: Arc<Mutex<Option<usize>>>,
    optimized: bool,
) {
    let info = match inspect_process(pid) {
        Ok(value) => value,
        Err(error) => { let _ = app.emit("recording_error", error); return; }
    };
    let privilege_note = crate::optimizer::enable_debug_privilege().err().map(|error| format!("SeDebugPrivilege: {}", error));
    let logs_dir = match logs_path() {
        Ok(value) => value,
        Err(error) => { let _ = app.emit("recording_error", error); return; }
    };
    if let Err(error) = fs::create_dir_all(&logs_dir) {
        let _ = app.emit("recording_error", error.to_string());
        return;
    }
    let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let started = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let report_path = logs_dir.join(format!("report_{}.txt", stamp));
    let metrics_path = logs_dir.join(format!("metrics_{}.csv", stamp));
    let session_name = format!("WitcherProfiler_{}_{}", pid, Local::now().format("%Y%m%d%H%M%S%f"));
    let presentmon_exe = std::env::current_exe().ok().and_then(|path| path.parent().map(|dir| dir.join("PresentMon.exe")));
    let presentmon_csv_path = logs_dir.join(format!("presentmon_{}.csv", stamp));
    let _ = fs::remove_file(&presentmon_csv_path);
    let mut presentmon_csv = PresentMonCsvReader::new(presentmon_csv_path.clone());
    let mut presentmon: Option<PresentMonProcess> = None;
    let (pm_sender, pm_receiver) = mpsc::channel();
    let mut pm_readers = Vec::new();
    let mut pm_stdout = Vec::new();
    let mut pm_stderr = Vec::new();
    let mut pm_version = "PresentMon не запущен".to_string();
    let mut pm_probe_stdout = Vec::new();
    let mut pm_probe_stderr = Vec::new();
    let mut pm_probe_status = "не выполнялась".to_string();
    let stale_session_log = vec![format!("Глобальные ETW-сессии не затрагивались; используется отдельная сессия {}", session_name)];
    let mut pm_shutdown_status = "PresentMon не запускался".to_string();
    let mut pm_arguments: Vec<String> = Vec::new();
    let mut telemetry_note: String;
    if let Some(exe) = presentmon_exe.as_ref().filter(|path| path.exists()) {
        let (version, probe_stdout, probe_stderr, probe_status) = presentmon_probe(exe);
        pm_version = version;
        pm_probe_stdout = probe_stdout;
        pm_probe_stderr = probe_stderr;
        pm_probe_status = probe_status;
        pm_arguments = vec![
            "--process_id".to_string(),
            pid.to_string(),
            "--output_file".to_string(),
            presentmon_csv_path.display().to_string(),
            "--session_name".to_string(),
            session_name.clone(),
            "--stop_existing_session".to_string(),
            "--no_console_stats".to_string(),
            "--no_track_input".to_string(),
        ];
        let child = Command::new(exe)
            .args(&pm_arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(0x08000000)
            .spawn();
        match child {
            Ok(mut child) => {
                if let Some(stdout) = child.stdout.take() {
                    let sender = pm_sender.clone();
                    pm_readers.push(thread::spawn(move || {
                        for line in BufReader::new(stdout).lines() {
                            match line {
                                Ok(value) => { let _ = sender.send(PresentMonMessage::Output(value)); }
                                Err(error) => { let _ = sender.send(PresentMonMessage::Error(format!("stdout: {}", error))); break; }
                            }
                        }
                    }));
                }
                if let Some(stderr) = child.stderr.take() {
                    let sender = pm_sender.clone();
                    pm_readers.push(thread::spawn(move || {
                        for line in BufReader::new(stderr).lines() {
                            match line {
                                Ok(value) => { let _ = sender.send(PresentMonMessage::Error(value)); }
                                Err(error) => { let _ = sender.send(PresentMonMessage::Error(format!("stderr: {}", error))); break; }
                            }
                        }
                    }));
                }
                presentmon = Some(PresentMonProcess::new(child, exe.clone(), session_name.clone()));
                telemetry_note = match privilege_note.as_deref() {
                    Some(note) => format!("PresentMon запущен: ETW capture, CSV: {}; {}", presentmon_csv_path.display(), note),
                    None => format!("PresentMon запущен: ETW capture, CSV: {}.", presentmon_csv_path.display()),
                };
            }
            Err(error) => {
                telemetry_note = format!(
                    "Не удалось запустить PresentMon.exe: {}; код ОС: {}; {}",
                    error,
                    error.raw_os_error().map(|code| code.to_string()).unwrap_or_else(|| "н/д".to_string()),
                    privilege_note.as_deref().unwrap_or("SeDebugPrivilege доступен")
                );
            }
        }
    } else {
        telemetry_note = format!(
            "PresentMon.exe не найден рядом с профайлером: {}; {}",
            presentmon_exe.as_ref().map(|path| path.display().to_string()).unwrap_or_else(|| "путь приложения недоступен".to_string()),
            privilege_note.as_deref().unwrap_or("SeDebugPrivilege доступен")
        );
    }
    let file = match File::create(&metrics_path) {
        Ok(file) => file,
        Err(error) => { let _ = app.emit("recording_error", error.to_string()); return; }
    };
    let mut csv = WriterBuilder::new().has_headers(false).from_writer(file);
    if let Err(error) = csv.write_record([
        "timestamp", "elapsedMs", "processId", "fps", "averageFps", "low1Fps", "frametimeMs", "presentMode", "displayIntervalMs",
        "cpuTotalPercent", "processCpuPercent", "maxCorePercent", "topThreadId",
        "topThreadCpuPercent", "workingSetMb", "privateBytesMb", "gpuPercent",
        "gpuVramMb", "processGpuVramMb", "gpuClockMhz", "diskReadMbS", "diskWriteMbS",
        "pageFaultsSec", "affinity", "priority", "stutterCount", "stutter", "telemetryNote"
    ]) {
        let _ = app.emit("recording_error", error.to_string());
        return;
    }
    let nvml = Nvml::init().ok();
    let wmi = WMIConnection::new().ok();
    let mut system = System::new_all();
    let mut frames = VecDeque::new();
    let mut frame_samples: Vec<TimedFrame> = Vec::new();
    let mut aggregate = Aggregate::new();
    let mut stutters = Vec::new();
    let mut session_samples: Vec<LiveMetrics> = Vec::new();
    let mut previous_read: Option<u64> = None;
    let mut previous_write: Option<u64> = None;
    let mut previous_faults: Option<u64> = None;
    let mut previous_io_time = Instant::now();
    let mut last_gpu_query = Instant::now() - Duration::from_secs(5);
    let mut gpu = GpuSample { utilization: None, vram_mb: None, process_vram_mb: None, clock_mhz: None, name: None };
    let mut last_stutter: Option<Instant> = None;
    let mut latest_present_mode: Option<String> = None;
    let mut latest_display_interval_ms: Option<f64> = None;
    let mut previous_frames = VecDeque::new();
    let mut previous_thread_times = HashMap::new();
    let mut previous_thread_time = Instant::now();
    let mut presentmon_exited = false;
    let mut last_presentmon_poll = Instant::now() - Duration::from_millis(500);
    let mut latest_presentmon_time_ms: Option<f64> = None;
    let mut last_presentmon_time_update: Option<Instant> = None;
    let recording_started_at = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) { break; }
        let tick = Instant::now();
        system.refresh_cpu_all();
        system.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
        let process = system.process(Pid::from_u32(pid));
        if process.is_none() {
            telemetry_note = "Процесс игры завершился во время записи.".to_string();
            break;
        }
        let process_cpu = process.map(|value| value.cpu_usage() as f64).unwrap_or(0.0);
        let fallback_working_set = process.map(|value| value.memory() as f64 / 1_048_576.0).unwrap_or(0.0);
        let cpu_total = system.global_cpu_usage() as f64;
        let max_core = system.cpus().iter().map(|cpu| cpu.cpu_usage() as f64).fold(0.0, f64::max);
        let native = native_sample(pid);
        let working_set = native.as_ref().map(|value| if value.working_set_mb > 0.0 { value.working_set_mb } else { fallback_working_set }).unwrap_or(fallback_working_set);
        let elapsed_io = previous_io_time.elapsed().as_secs_f64().max(0.001);
        let read_total = native.as_ref().and_then(|value| value.read_bytes);
        let write_total = native.as_ref().and_then(|value| value.write_bytes);
        let faults_total = native.as_ref().and_then(|value| value.page_faults);
        let read_rate = read_total.and_then(|total| {
            let rate = previous_read.map(|previous| total.saturating_sub(previous) as f64 / 1_048_576.0 / elapsed_io);
            previous_read = Some(total);
            rate
        });
        let write_rate = write_total.and_then(|total| {
            let rate = previous_write.map(|previous| total.saturating_sub(previous) as f64 / 1_048_576.0 / elapsed_io);
            previous_write = Some(total);
            rate
        });
        let page_rate = faults_total.and_then(|total| {
            let rate = previous_faults.map(|previous| total.saturating_sub(previous) as f64 / elapsed_io);
            previous_faults = Some(total);
            rate
        });
        previous_io_time = Instant::now();
        let private_bytes = native.as_ref().and_then(|value| value.private_bytes_mb);
        let (top_thread_id, top_thread_cpu) = sample_top_thread(pid, &mut previous_thread_times, previous_thread_time.elapsed());
        previous_thread_time = Instant::now();
        if last_gpu_query.elapsed() >= Duration::from_secs(1) {
            gpu = gpu_sample(nvml.as_ref(), wmi.as_ref(), pid);
            last_gpu_query = Instant::now();
        }
        loop {
            match pm_receiver.try_recv() {
                Ok(PresentMonMessage::Output(line)) => {
                    if pm_stdout.len() < 3 && !line.trim().is_empty() {
                        pm_stdout.push(line);
                    }
                }
                Ok(PresentMonMessage::Error(line)) => {
                    if pm_stderr.len() < 3 && !line.trim().is_empty() {
                        pm_stderr.push(line);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        if last_presentmon_poll.elapsed() >= Duration::from_millis(500) {
            let poll_time = Instant::now();
            let new_frames = presentmon_csv.read_available();
            for presentmon_frame in new_frames {
                if let Some(mode) = presentmon_frame.present_mode {
                    latest_present_mode = Some(mode);
                }
                if let Some(interval) = presentmon_frame.display_interval_ms {
                    latest_display_interval_ms = Some(interval);
                }
                let Some((relative_time, frame)) = store_presentmon_frame(
                    presentmon_frame.relative_time_ms,
                    presentmon_frame.frametime_ms,
                    &mut frame_samples,
                    &mut frames,
                ) else { continue; };
                latest_presentmon_time_ms = Some(relative_time);
                last_presentmon_time_update = Some(poll_time);
                aggregate.frames += 1;
                let baseline = median(&previous_frames).unwrap_or(10.0);
                if frame > 20.0 || frame > baseline * 2.0 {
                    let allowed = last_stutter.map(|time| time.elapsed() >= Duration::from_millis(700)).unwrap_or(true);
                    if allowed {
                        let time = Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
                        let fps = 1000.0 / frame;
                        let mut reasons = Vec::new();
                        if frame > 20.0 { reasons.push("frametime выше 20 мс".to_string()); }
                        if frame > baseline * 2.0 { reasons.push(format!("скачок относительно медианы {:.2} мс", baseline)); }
                        if max_core >= 90.0 { reasons.push("в момент события загружено логическое ядро системы".to_string()); }
                        if top_thread_cpu.map(|value| value >= 90.0).unwrap_or(false) { reasons.push("перегружен поток игры".to_string()); }
                        if gpu.utilization.map(|value| value >= 90.0).unwrap_or(false) { reasons.push("высокая загрузка GPU".to_string()); }
                        if read_rate.map(|value| value >= 8.0).unwrap_or(false) || write_rate.map(|value| value >= 8.0).unwrap_or(false) { reasons.push("активность диска".to_string()); }
                        if page_rate.map(|value| value >= 300.0).unwrap_or(false) { reasons.push("рост Page Faults/sec".to_string()); }
                        if reasons.is_empty() { reasons.push("причина не определена по доступным счётчикам".to_string()); }
                        stutters.push(StutterEvent {
                            timestamp: time,
                            sample_index: session_samples.len(),
                            fps,
                            frametime_ms: frame,
                            cpu_total_percent: cpu_total,
                            max_core_percent: max_core,
                            gpu_percent: gpu.utilization,
                            working_set_mb: working_set,
                            disk_read_mb_s: read_rate,
                            disk_write_mb_s: write_rate,
                            page_faults_sec: page_rate,
                            top_thread_id,
                            top_thread_cpu_percent: top_thread_cpu,
                            reason: reasons.join(", "),
                        });
                        last_stutter = Some(Instant::now());
                    }
                }
                previous_frames.push_back(frame);
                while previous_frames.len() > 120 { previous_frames.pop_front(); }
            }
            last_presentmon_poll = poll_time;
        }
        if !presentmon_exited {
            if let Some(child) = presentmon.as_mut() {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        presentmon_exited = true;
                        let code = status.code().map(|value| value.to_string()).unwrap_or_else(|| "процесс завершён сигналом".to_string());
                        let stderr = if pm_stderr.is_empty() { "stderr пуст".to_string() } else { pm_stderr.iter().cloned().collect::<Vec<_>>().join(" | ") };
                        telemetry_note = format!("PresentMon завершился; код возврата: {}; stderr: {}", code, stderr);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        presentmon_exited = true;
                        telemetry_note = format!("Ошибка проверки PresentMon: {}; код ОС: {}; stderr: {}", error, error.raw_os_error().map(|value| value.to_string()).unwrap_or_else(|| "н/д".to_string()), pm_stderr.iter().cloned().collect::<Vec<_>>().join(" | "));
                    }
                }
            }
        }
        let (fps, average_fps, low_1_fps) = frame_summary(&frames);
        let frametime = frames.back().copied();
        let elapsed_ms = latest_presentmon_time_ms
            .map(|value| value + last_presentmon_time_update.map(|time| time.elapsed().as_secs_f64() * 1000.0).unwrap_or(0.0))
            .unwrap_or_else(|| recording_started_at.elapsed().as_secs_f64() * 1000.0);
        let live = LiveMetrics {
            timestamp: Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
            elapsed_ms,
            process_id: pid,
            fps,
            average_fps,
            low_1_fps,
            frametime_ms: frametime,
            present_mode: latest_present_mode.clone(),
            display_interval_ms: latest_display_interval_ms,
            cpu_total_percent: cpu_total,
            process_cpu_percent: process_cpu,
            max_core_percent: max_core,
            top_thread_id,
            top_thread_cpu_percent: top_thread_cpu,
            working_set_mb: working_set,
            private_bytes_mb: private_bytes,
            gpu_percent: gpu.utilization,
            gpu_vram_mb: gpu.vram_mb,
            process_gpu_vram_mb: gpu.process_vram_mb,
            gpu_clock_mhz: gpu.clock_mhz,
            disk_read_mb_s: read_rate,
            disk_write_mb_s: write_rate,
            page_faults_sec: page_rate,
            affinity: native.as_ref().map(|value| value.affinity.clone()).unwrap_or_else(|| info.affinity.clone()),
            priority: native.as_ref().map(|value| value.priority.clone()).unwrap_or_else(|| info.priority.clone()),
            stutter_count: stutters.len(),
            stutter: last_stutter.map(|time| time.elapsed() < Duration::from_millis(700)).unwrap_or(false),
            telemetry_note: telemetry_note.clone(),
        };
        aggregate.add(&live);
        session_samples.push(live.clone());
        sample_index.store(session_samples.len(), Ordering::Relaxed);
        if let Err(error) = csv.serialize(&live) { telemetry_note = format!("Ошибка записи CSV: {}", error); }
        let _ = app.emit("metrics", &live);
        thread::sleep(Duration::from_millis(100).saturating_sub(tick.elapsed()));
    }
    if let Some(mut child) = presentmon.take() {
        pm_shutdown_status = child.request_shutdown();
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            for presentmon_frame in presentmon_csv.read_available() {
                if let Some(mode) = presentmon_frame.present_mode {
                    latest_present_mode = Some(mode);
                }
                if let Some(interval) = presentmon_frame.display_interval_ms {
                    latest_display_interval_ms = Some(interval);
                }
                if let Some((relative_time, _)) = store_presentmon_frame(
                    presentmon_frame.relative_time_ms,
                    presentmon_frame.frametime_ms,
                    &mut frame_samples,
                    &mut frames,
                ) {
                    latest_presentmon_time_ms = Some(relative_time);
                    last_presentmon_time_update = Some(Instant::now());
                    aggregate.frames += 1;
                }
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    pm_shutdown_status.push_str(&format!(
                        "; процесс завершён, код {}",
                        status.code().map(|code| code.to_string()).unwrap_or_else(|| "сигнал".to_string())
                    ));
                    break;
                }
                Ok(None) => thread::sleep(Duration::from_millis(100)),
                Err(error) => {
                    pm_shutdown_status.push_str(&format!("; ошибка ожидания: {}", error));
                    break;
                }
            }
        }
        if child.try_wait().ok().flatten().is_none() {
            child.kill();
            pm_shutdown_status.push_str("; процесс принудительно завершён после ожидания сброса CSV");
        }
        child.wait();
    }
    for reader in pm_readers {
        let _ = reader.join();
    }
    loop {
        match pm_receiver.try_recv() {
            Ok(PresentMonMessage::Output(line)) => {
                if pm_stdout.len() < 3 && !line.trim().is_empty() {
                    pm_stdout.push(line);
                }
            }
            Ok(PresentMonMessage::Error(line)) => {
                if pm_stderr.len() < 3 && !line.trim().is_empty() {
                    pm_stderr.push(line);
                }
            }
            Err(_) => break,
        }
    }
    for presentmon_frame in presentmon_csv.finish() {
        if let Some(mode) = presentmon_frame.present_mode {
            latest_present_mode = Some(mode);
        }
        if let Some(interval) = presentmon_frame.display_interval_ms {
            latest_display_interval_ms = Some(interval);
        }
        if let Some((relative_time, _)) = store_presentmon_frame(
            presentmon_frame.relative_time_ms,
            presentmon_frame.frametime_ms,
            &mut frame_samples,
            &mut frames,
        ) {
            latest_presentmon_time_ms = Some(relative_time);
            last_presentmon_time_update = Some(Instant::now());
            aggregate.frames += 1;
        }
    }
    if aggregate.frames == 0 && telemetry_note.contains("PresentMon запущен") {
        let stderr = if pm_stderr.is_empty() { "stderr пуст".to_string() } else { pm_stderr.join(" | ") };
        telemetry_note = format!("PresentMon не передал ни одного кадра. stderr: {}; временный CSV: {}", stderr, presentmon_csv_path.display());
    }
    let frame_metrics = calculate_frame_metrics(&frame_samples);
    let marker = optimization_marker.lock().ok().and_then(|value| *value);
    let marker_elapsed_ms = marker.and_then(|index| {
        session_samples
            .get(index.min(session_samples.len().saturating_sub(1)))
            .map(|sample| sample.elapsed_ms)
    });
    let phase_frame_metrics = split_frame_metrics(&frame_samples, marker_elapsed_ms);
    let _ = csv.flush();
    drop(csv);
    let ended = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let analysis = build_analysis(
        &info,
        &aggregate,
        &stutters,
        latest_present_mode.as_deref(),
        latest_display_interval_ms,
    );
    let pm_exe_text = presentmon_exe.as_ref().map(|path| path.display().to_string()).unwrap_or_else(|| "недоступен".to_string());
    let pm_arguments_text = if pm_arguments.is_empty() {
        "PresentMon не запускался".to_string()
    } else {
        format!(
            "{} {}",
            quote_command_argument(&pm_exe_text),
            pm_arguments.iter().map(|argument| quote_command_argument(argument)).collect::<Vec<_>>().join(" ")
        )
    };
    let pm_csv_lines = presentmon_csv_preview(&presentmon_csv_path);
    let pm_diagnostics = format!(
        "Версия: {}\nПуть: {}\nАргументы запуска: {}\nПроверка версии (--help): {}\nВывод --help stdout: {}\nВывод --help stderr: {}\nСтарые ETW-сессии: {}\nЗавершение PresentMon: {}\nПервые 3 строки stdout: {}\nПервые 3 строки stderr: {}\nПервые 3 строки временного CSV: {}\n",
        pm_version,
        pm_exe_text,
        pm_arguments_text,
        pm_probe_status,
        if pm_probe_stdout.is_empty() { "пусто".to_string() } else { pm_probe_stdout.join(" | ") },
        if pm_probe_stderr.is_empty() { "пусто".to_string() } else { pm_probe_stderr.join(" | ") },
        if stale_session_log.is_empty() { "не выполнялась".to_string() } else { stale_session_log.join(" | ") },
        pm_shutdown_status,
        if pm_stdout.is_empty() { "пусто".to_string() } else { pm_stdout.join(" | ") },
        if pm_stderr.is_empty() { "пусто".to_string() } else { pm_stderr.join(" | ") },
        pm_csv_lines.join(" | ")
    );
    let report = format_report(
        &info,
        &aggregate,
        &stutters,
        &session_samples,
        &frame_samples,
        &frame_metrics,
        phase_frame_metrics.as_ref(),
        marker_elapsed_ms,
        marker,
        &analysis,
        &telemetry_note,
        &pm_diagnostics,
        gpu.name.as_deref(),
        latest_present_mode.as_deref(),
        latest_display_interval_ms,
        optimized,
        &started,
        &ended,
    );
    let _ = fs::write(&report_path, &report);
    let session_result = RecordingResult {
        report_path: report_path.display().to_string(),
        metrics_path: metrics_path.display().to_string(),
        analysis,
        stutters: stutters.len(),
        samples: aggregate.samples,
        report_text: report,
        frame_metrics,
        before_frame_metrics: phase_frame_metrics.as_ref().map(|value| value.0.clone()),
        after_frame_metrics: phase_frame_metrics.as_ref().map(|value| value.1.clone()),
    };
    if let Ok(mut guard) = result.lock() { *guard = Some(session_result.clone()); }
    let _ = app.emit("recording_finished", &session_result);
}

trait CommandCreationFlags {
    fn creation_flags(&mut self, flags: u32) -> &mut Self;
}

#[cfg(windows)]
impl CommandCreationFlags for Command {
    fn creation_flags(&mut self, flags: u32) -> &mut Self {
        use std::os::windows::process::CommandExt;
        CommandExt::creation_flags(self, flags)
    }
}


#[cfg(test)]
mod tests {
    use super::{calculate_frame_metrics, is_dwm_composed_30fps, parse_presentmon_line, split_frame_metrics, TimedFrame};

    #[test]
    fn parses_presentmon_261_bom_whitespace_and_pascal_case_columns() {
        let mut header = None;
        let mut previous_time = None;
        let mut first_row_time_ms = None;
        let parsed = parse_presentmon_line(
            "\u{feff} Application, ProcessID, PresentMode, MsBetweenPresents, MsBetweenDisplayChange, MsGPUBusy, MsCPUBusy, TimeInMs",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        );
        assert!(parsed.is_none());
        let row = parse_presentmon_line(
            "witcher.exe,123,Hardware: Independent Flip,16.67,33.33,2.1,4.0,5339.34",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        ).unwrap();
        assert!((row.frametime_ms.unwrap() - 16.67).abs() < 0.001);
        assert_eq!(row.present_mode.as_deref(), Some("Hardware: Independent Flip"));
        assert!((row.display_interval_ms.unwrap() - 33.33).abs() < 0.001);
        assert_eq!(row.relative_time_ms, Some(0.0));
    }

    #[test]
    fn normalizes_time_in_ms_to_first_valid_frame() {
        let mut header = None;
        let mut previous_time = None;
        let mut first_row_time_ms = None;
        parse_presentmon_line(
            "Application,ProcessID,Dropped,TimeInMs,MsBetweenPresents",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        );
        assert!(parse_presentmon_line(
            "witcher.exe,123,1,5000.0,16.67",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        ).is_none());
        let no_frame = parse_presentmon_line(
            "witcher.exe,123,0,5200.0,",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        ).unwrap();
        assert!(no_frame.frametime_ms.is_none());
        assert_eq!(no_frame.relative_time_ms, None);
        let first = parse_presentmon_line(
            "witcher.exe,123,0,5339.34,16.67",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        ).unwrap();
        let second = parse_presentmon_line(
            "witcher.exe,123,0,5355.99,16.65",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        ).unwrap();
        assert_eq!(first.relative_time_ms, Some(0.0));
        assert!((second.relative_time_ms.unwrap() - 16.65).abs() < 0.001);
    }

    #[test]
    fn frametime_comes_from_ms_between_presents_for_composed_copy() {
        let mut header = None;
        let mut previous_time = None;
        let mut first_row_time_ms = None;
        parse_presentmon_line(
            "\u{feff}Application,ProcessID,PresentMode,MsBetweenPresents,MsBetweenDisplayChange,TimeInMs",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        );
        let row = parse_presentmon_line(
            "witcher.exe,123,Composed: Copy,16.67,33.33,1000.0",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        ).unwrap();
        assert!((row.frametime_ms.unwrap() - 16.67).abs() < 0.001);
        assert_eq!(row.relative_time_ms, Some(0.0));
        assert!(is_dwm_composed_30fps(row.present_mode.as_deref(), row.display_interval_ms));
    }

    #[test]
    fn normalizes_time_in_ms_to_seconds_for_fallback() {
        let mut header = None;
        let mut previous_time = None;
        let mut first_row_time_ms = None;
        parse_presentmon_line(
            "Application,TimeInMs",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        );
        let first = parse_presentmon_line(
            "witcher.exe,1000.0",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        ).unwrap();
        assert!(first.frametime_ms.is_none());
        assert_eq!(first.relative_time_ms, Some(0.0));
        let second = parse_presentmon_line(
            "witcher.exe,1016.67",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        ).unwrap();
        assert!((second.frametime_ms.unwrap() - 16.67).abs() < 0.001);
        assert!((second.relative_time_ms.unwrap() - 16.67).abs() < 0.001);
    }

    #[test]
    fn supports_time_in_seconds_and_cpu_start_time_in_ms() {
        let mut header = None;
        let mut previous_time = None;
        let mut first_row_time_ms = None;
        parse_presentmon_line(
            "Application,TimeInSeconds",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        );
        parse_presentmon_line(
            "witcher.exe,2.0",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        );
        let seconds = parse_presentmon_line(
            "witcher.exe,2.01667",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        ).unwrap();
        assert!((seconds.frametime_ms.unwrap() - 16.67).abs() < 0.001);
        assert!((seconds.relative_time_ms.unwrap() - 16.67).abs() < 0.001);

        let mut header = None;
        let mut previous_time = None;
        let mut first_row_time_ms = None;
        parse_presentmon_line(
            "Application,CPUStartTimeInMs",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        );
        parse_presentmon_line(
            "witcher.exe,1000.0",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        );
        let cpu_start = parse_presentmon_line(
            "witcher.exe,1016.67",
            &mut header,
            &mut previous_time,
            &mut first_row_time_ms,
        ).unwrap();
        assert!((cpu_start.frametime_ms.unwrap() - 16.67).abs() < 0.001);
        assert!((cpu_start.relative_time_ms.unwrap() - 16.67).abs() < 0.001);
    }

    #[test]
    fn only_flags_composed_copy_near_thirty_fps() {
        assert!(is_dwm_composed_30fps(Some("Composed: Copy"), Some(33.33)));
        assert!(is_dwm_composed_30fps(Some("composed: copy"), Some(33.0)));
        assert!(!is_dwm_composed_30fps(Some("Hardware: Independent Flip"), Some(33.33)));
        assert!(!is_dwm_composed_30fps(Some("Composed: Copy"), Some(16.67)));
    }

    #[test]
    fn calculates_metrics_from_all_presentmon_frames_without_telemetry_samples() {
        let frames: Vec<TimedFrame> = (0..1467)
            .map(|index| TimedFrame {
                relative_time_ms: index as f64 * 16.67,
                frametime_ms: 16.67,
            })
            .collect();
        let metrics = calculate_frame_metrics(&frames);
        assert_eq!(metrics.frame_count, 1467);
        assert!((metrics.current_fps.unwrap() - 1000.0 / 16.67).abs() < 0.001);
        assert!((metrics.average_fps.unwrap() - 1000.0 / 16.67).abs() < 0.001);
        assert!((metrics.low_1_fps.unwrap() - 1000.0 / 16.67).abs() < 0.001);
        assert!((metrics.average_frametime_ms.unwrap() - 16.67).abs() < 0.001);
        assert!((metrics.current_frametime_ms.unwrap() - 16.67).abs() < 0.001);
    }

    #[test]
    fn splits_frame_metrics_by_presentmon_relative_time() {
        let frames = vec![
            TimedFrame { relative_time_ms: 0.0, frametime_ms: 16.67 },
            TimedFrame { relative_time_ms: 16.67, frametime_ms: 16.67 },
            TimedFrame { relative_time_ms: 33.34, frametime_ms: 33.33 },
            TimedFrame { relative_time_ms: 66.67, frametime_ms: 33.33 },
        ];
        let (before, after) = split_frame_metrics(&frames, Some(33.34)).unwrap();
        assert_eq!(before.frame_count, 2);
        assert_eq!(after.frame_count, 2);
        assert!((before.average_fps.unwrap() - 1000.0 / 16.67).abs() < 0.001);
        assert!((after.average_fps.unwrap() - 1000.0 / 33.33).abs() < 0.001);
    }

}
