use chrono::Local;
use csv::Writer;
use goblin::Object;
use nvml_wrapper::enum_wrappers::device::Clock;
use nvml_wrapper::enums::device::UsedGpuMemory;
use nvml_wrapper::Nvml;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessesToUpdate, System};
use tauri::{AppHandle, Emitter};
use wmi::{WMIConnection};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W,
    TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32,
};
use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{
    GetProcessAffinityMask, GetProcessIoCounters, GetPriorityClass, OpenProcess,
    IO_COUNTERS, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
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
    pub detected_hooks: Vec<String>,
    pub override_path: String,
    pub override_files: Vec<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveMetrics {
    pub timestamp: String,
    pub process_id: u32,
    pub fps: Option<f64>,
    pub average_fps: Option<f64>,
    pub low_1_fps: Option<f64>,
    pub frametime_ms: Option<f64>,
    pub cpu_total_percent: f64,
    pub process_cpu_percent: f64,
    pub max_core_percent: f64,
    pub working_set_mb: f64,
    pub private_bytes_mb: f64,
    pub gpu_percent: Option<f64>,
    pub gpu_vram_mb: Option<f64>,
    pub process_gpu_vram_mb: Option<f64>,
    pub gpu_clock_mhz: Option<f64>,
    pub disk_read_mb_s: f64,
    pub disk_write_mb_s: f64,
    pub page_faults_sec: f64,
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
    pub fps: f64,
    pub frametime_ms: f64,
    pub cpu_total_percent: f64,
    pub max_core_percent: f64,
    pub gpu_percent: Option<f64>,
    pub working_set_mb: f64,
    pub disk_read_mb_s: f64,
    pub disk_write_mb_s: f64,
    pub page_faults_sec: f64,
    pub reason: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingResult {
    pub report_path: String,
    pub metrics_path: String,
    pub analysis: String,
    pub stutters: usize,
    pub samples: usize,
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
    private_bytes_mb: f64,
    page_faults: u64,
    read_bytes: u64,
    write_bytes: u64,
    affinity: String,
    priority: String,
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
    private_peak: f64,
    read_peak: f64,
    write_peak: f64,
    page_faults_peak: f64,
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
            private_peak: 0.0,
            read_peak: 0.0,
            write_peak: 0.0,
            page_faults_peak: 0.0,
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
        self.private_peak = self.private_peak.max(m.private_bytes_mb);
        self.read_peak = self.read_peak.max(m.disk_read_mb_s);
        self.write_peak = self.write_peak.max(m.disk_write_mb_s);
        self.page_faults_peak = self.page_faults_peak.max(m.page_faults_sec);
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
    let mut system = System::new_all();
    system.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
    let process = system.process(Pid::from_u32(pid)).ok_or_else(|| "Процесс больше не запущен".to_string())?;
    let exe_path = process.exe().map(|p| p.to_path_buf()).unwrap_or_else(|| {
        module_paths(pid).first().map(PathBuf::from).unwrap_or_default()
    });
    let dlls = module_names(pid);
    let hooks = detect_hooks(&dlls);
    let override_path = exe_path.parent().unwrap_or(Path::new(".")).join("Data").join("Override");
    let override_files = scan_override(&override_path);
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

fn module_names(pid: u32) -> Vec<String> {
    let mut names = Vec::new();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
    if snapshot.is_null() || snapshot as isize == -1 {
        return names;
    }
    let mut entry: MODULEENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
    let mut ok = unsafe { Module32FirstW(snapshot, &mut entry) } != 0;
    while ok {
        let end = entry.szModule.iter().position(|v| *v == 0).unwrap_or(entry.szModule.len());
        let name = String::from_utf16_lossy(&entry.szModule[..end]);
        if !name.is_empty() {
            names.push(name);
        }
        ok = unsafe { Module32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    names.sort_by_key(|s| s.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

fn module_paths(pid: u32) -> Vec<String> {
    let mut paths = Vec::new();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
    if snapshot.is_null() || snapshot as isize == -1 {
        return paths;
    }
    let mut entry: MODULEENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
    let mut ok = unsafe { Module32FirstW(snapshot, &mut entry) } != 0;
    while ok {
        let end = entry.szExePath.iter().position(|v| *v == 0).unwrap_or(entry.szExePath.len());
        let path = String::from_utf16_lossy(&entry.szExePath[..end]);
        if !path.is_empty() {
            paths.push(path);
        }
        ok = unsafe { Module32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    paths
}

fn native_static(pid: u32) -> (String, String) {
    let Some(native) = native_sample(pid) else {
        return ("Недоступно".to_string(), "Недоступен".to_string());
    };
    (native.affinity, native.priority)
}

fn native_sample(pid: u32) -> Option<NativeSample> {
    let handle: HANDLE = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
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
    if !memory_ok {
        return None;
    }
    let working_set_mb = memory.WorkingSetSize as f64 / 1_048_576.0;
    let private_bytes_mb = memory.PrivateUsage as f64 / 1_048_576.0;
    let affinity = if affinity_ok { affinity_string(process_mask) } else { "Недоступно".to_string() };
    let priority = priority_name(priority_value);
    Some(NativeSample {
        working_set_mb,
        private_bytes_mb,
        page_faults: memory.PageFaultCount as u64,
        read_bytes: if io_ok { io.ReadTransferCount } else { 0 },
        write_bytes: if io_ok { io.WriteTransferCount } else { 0 },
        affinity,
        priority,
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

fn consume_presentmon(
    path: &Path,
    offset: &mut u64,
    pending: &mut String,
    header: &mut Option<Vec<String>>,
    frame_times: &mut VecDeque<f64>,
) -> Vec<f64> {
    let mut file = match File::open(path) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let length = match file.metadata() {
        Ok(v) => v.len(),
        Err(_) => return Vec::new(),
    };
    if length < *offset {
        *offset = 0;
        pending.clear();
        *header = None;
    }
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return Vec::new();
    }
    let mut chunk = String::new();
    if file.read_to_string(&mut chunk).is_err() || chunk.is_empty() {
        return Vec::new();
    }
    *offset = (*offset).saturating_add(chunk.len() as u64);
    let mut input = std::mem::take(pending);
    input.push_str(&chunk);
    let mut new_frames = Vec::new();
    let mut lines = input.split('\n').peekable();
    while let Some(raw_line) = lines.next() {
        let line = raw_line.trim_end_matches('\r').trim();
        if lines.peek().is_none() {
            if !line.is_empty() {
                *pending = line.to_string();
            }
            break;
        }
        if line.is_empty() {
            continue;
        }
        if header.is_none() {
            *header = Some(line.split(',').map(|v| v.trim().trim_matches('"').to_string()).collect());
            continue;
        }
        let headers = header.as_ref().unwrap();
        let Some(index) = headers.iter().position(|v| v.eq_ignore_ascii_case("MsBetweenPresents")) else {
            continue;
        };
        let values: Vec<&str> = line.split(',').collect();
        if let Some(value) = values.get(index) {
            if let Ok(ms) = value.trim().trim_matches('"').parse::<f64>() {
                if ms.is_finite() && ms > 0.0 && ms < 10000.0 {
                    frame_times.push_back(ms);
                    new_frames.push(ms);
                    while frame_times.len() > 1000 {
                        frame_times.pop_front();
                    }
                }
            }
        }
    }
    new_frames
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

fn median(values: &VecDeque<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted: Vec<f64> = values.iter().copied().collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    Some(sorted[sorted.len() / 2])
}

fn build_analysis(info: &StaticInfo, aggregate: &Aggregate, stutters: &[StutterEvent]) -> String {
    let average_gpu = aggregate.average_gpu();
    let high_single_core = aggregate.max_core_peak >= 90.0 && average_gpu.map(|v| v < 85.0).unwrap_or(true);
    let high_gpu = average_gpu.map(|v| v >= 90.0).unwrap_or(false);
    let disk_related = stutters.iter().any(|s| s.disk_read_mb_s >= 8.0 || s.disk_write_mb_s >= 8.0 || s.page_faults_sec >= 300.0)
        && (aggregate.read_peak >= 8.0 || aggregate.write_peak >= 8.0 || aggregate.page_faults_peak >= 300.0);
    let ram_limit = info.architecture == "32-bit"
        && ((info.large_address_aware == Some(false) && aggregate.private_peak >= 1500.0)
            || (info.large_address_aware == Some(true) && aggregate.private_peak >= 3000.0));
    let ram_pressure = aggregate.private_peak >= info.total_memory_mb * 0.85;
    let third_party = !info.detected_hooks.is_empty();
    let mut findings = Vec::new();
    if ram_limit {
        findings.push(format!("Основной риск: приближение к адресному лимиту 32-битного witcher.exe. Пиковый Private Bytes: {:.0} МБ; лимит: {}.", aggregate.private_peak, info.address_space_limit));
    } else if ram_pressure {
        findings.push(format!("Основной риск: высокий объём Private Bytes относительно установленной RAM. Пик: {:.0} МБ из {:.0} МБ.", aggregate.private_peak, info.total_memory_mb));
    }
    if high_single_core {
        findings.push(format!("Возможен упор в одно логическое ядро: максимальная загрузка ядра достигала {:.1}%, средняя загрузка GPU {:.1}%. Показатель ядра системный, а не привязанный к конкретному игровому потоку.", aggregate.max_core_peak, average_gpu.unwrap_or(0.0)));
    }
    if high_gpu {
        findings.push(format!("Возможен упор в GPU: средняя загрузка GPU по доступным замерам {:.1}%.", average_gpu.unwrap_or(0.0)));
    }
    if disk_related {
        findings.push(format!("Есть признаки подгрузок/памяти во время просадок: пик чтения {:.1} МБ/с, записи {:.1} МБ/с, Page Faults/sec {:.0}. Эти счётчики показывают корреляцию, но сами по себе не доказывают задержку диска.", aggregate.read_peak, aggregate.write_peak, aggregate.page_faults_peak));
    }
    if third_party {
        findings.push(format!("Обнаружены потенциальные графические/модовые перехватчики: {}. Их наличие не доказывает, что они вызывают статтеры; для проверки сравните запись с отключёнными хуками.", info.detected_hooks.join("; ")));
    }
    if findings.is_empty() {
        findings.push("По собранным данным явное узкое место не выделено. Сравните моменты просадок в CSV с загрузкой ядер, GPU, RAM, диском и DLL. Отсутствие корреляции не исключает задержки внутри движка или драйвера.".to_string());
    }
    if stutters.is_empty() {
        findings.push("За время записи не зарегистрированы кадры с интервалом выше 20 мс или более чем вдвое выше локальной медианы.".to_string());
    } else {
        findings.push(format!("Зарегистрировано статтеров: {}.", stutters.len()));
    }
    findings.join("\n")
}

fn format_report(info: &StaticInfo, aggregate: &Aggregate, stutters: &[StutterEvent], analysis: &str, note: &str, gpu_name: Option<&str>, started: &str, ended: &str) -> String {
    let mut report = String::new();
    report.push_str("WITCHER PROFILER — ОТЧЁТ ДИАГНОСТИКИ\n");
    report.push_str("====================================\n\n");
    report.push_str(&format!("Начало: {}\nОкончание: {}\n", started, ended));
    report.push_str(&format!("Процесс: {} (PID {})\nПуть: {}\n", info.process_name, info.process_id, info.exe_path));
    report.push_str(&format!("Система: {}\nCPU: {}\nЛогических ядер: {}\nRAM: {:.0} МБ\n", info.operating_system, info.cpu_name, info.logical_cores, info.total_memory_mb));
    report.push_str(&format!("GPU: {}\n", gpu_name.unwrap_or("Не определена / NVML недоступен")));
    report.push_str(&format!("Архитектура игры: {}\nLAA: {}\nАдресный лимит: {}\n", info.architecture, info.large_address_aware.map(|v| if v { "Включён" } else { "Выключен" }).unwrap_or("Не применимо/неизвестно"), info.address_space_limit));
    report.push_str(&format!("CPU Affinity: {}\nПриоритет: {}\n", info.affinity, info.priority));
    report.push_str(&format!("ETW/PresentMon: {}\n\n", note));
    report.push_str("СВОДКА ЗАМЕРОВ\n--------------\n");
    report.push_str(&format!("Количество точек: {}\nСредняя общая загрузка CPU: {:.1}%\nПиковая загрузка логического ядра: {:.1}%\nСредняя загрузка процесса CPU: {:.1}%\n", aggregate.samples, aggregate.average_cpu(), aggregate.max_core_peak, if aggregate.samples == 0 { 0.0 } else { aggregate.process_cpu_sum / aggregate.samples as f64 }));
    report.push_str(&format!("Средняя загрузка GPU: {}\nПик Working Set: {:.0} МБ\nПик Private Bytes: {:.0} МБ\nПик чтения: {:.2} МБ/с\nПик записи: {:.2} МБ/с\nПик Page Faults/sec: {:.0}\nЧисло статтеров: {}\n\n", average_optional(aggregate.average_gpu()), aggregate.working_set_peak, aggregate.private_peak, aggregate.read_peak, aggregate.write_peak, aggregate.page_faults_peak, stutters.len()));
    report.push_str("АНАЛИЗ\n------\n");
    report.push_str(analysis);
    report.push_str("\n\nЗАГРУЖЕННЫЕ DLL\n---------------\n");
    if info.dlls.is_empty() {
        report.push_str("Список DLL недоступен. Возможно, нет прав на чтение модулей процесса.\n");
    } else {
        for dll in &info.dlls {
            report.push_str(dll);
            report.push('\n');
        }
    }
    report.push_str("\nОБНАРУЖЕННЫЕ ХУКИ\n-----------------\n");
    if info.detected_hooks.is_empty() {
        report.push_str("Подозрительные имена DLL не обнаружены.\n");
    } else {
        for hook in &info.detected_hooks {
            report.push_str(hook);
            report.push('\n');
        }
    }
    report.push_str(&format!("\nDATA/OVERRIDE: {}\n----------------\n", info.override_path));
    if info.override_files.is_empty() {
        report.push_str("Файлы не найдены или папка отсутствует.\n");
    } else {
        for file in &info.override_files {
            report.push_str(file);
            report.push('\n');
        }
    }
    report.push_str("\nХРОНОЛОГИЯ СТАТТЕРОВ\n-------------------\n");
    if stutters.is_empty() {
        report.push_str("Статтеры не зарегистрированы.\n");
    } else {
        for (index, event) in stutters.iter().enumerate() {
            report.push_str(&format!(
                "{}. {} | {:.1} FPS | {:.2} мс | CPU {:.1}% | ядро {:.1}% | GPU {} | RAM {:.0} МБ | диск чтение {:.2} МБ/с запись {:.2} МБ/с | PF/s {:.0}\nПричина/контекст: {}\n",
                index + 1,
                event.timestamp,
                event.fps,
                event.frametime_ms,
                event.cpu_total_percent,
                event.max_core_percent,
                event.gpu_percent.map(|v| format!("{:.1}%", v)).unwrap_or_else(|| "н/д".to_string()),
                event.working_set_mb,
                event.disk_read_mb_s,
                event.disk_write_mb_s,
                event.page_faults_sec,
                event.reason
            ));
        }
    }
    report
}

fn average_optional(value: Option<f64>) -> String {
    value.map(|v| format!("{:.1}%", v)).unwrap_or_else(|| "н/д".to_string())
}

pub fn run_session(app: AppHandle, pid: u32, stop: Arc<AtomicBool>, result: Arc<Mutex<Option<RecordingResult>>>) {
    let info = match inspect_process(pid) {
        Ok(v) => v,
        Err(error) => {
            let _ = app.emit("recording_error", error);
            return;
        }
    };
    let logs_dir = match logs_path() {
        Ok(v) => v,
        Err(error) => {
            let _ = app.emit("recording_error", error);
            return;
        }
    };
    if let Err(error) = fs::create_dir_all(&logs_dir) {
        let _ = app.emit("recording_error", error.to_string());
        return;
    }
    let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let started = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let report_path = logs_dir.join(format!("report_{}.txt", stamp));
    let metrics_path = logs_dir.join(format!("metrics_{}.csv", stamp));
    let presentmon_path = logs_dir.join(format!(".presentmon_{}_{}.csv", pid, stamp));
    let session_name = format!("WitcherProfiler_{}_{}", pid, stamp.replace('-', "_"));
    let presentmon_exe = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("PresentMon.exe")));
    let mut presentmon: Option<Child> = None;
    let mut telemetry_note = String::new();
    if let Some(exe) = presentmon_exe.filter(|p| p.exists()) {
        let child = Command::new(exe)
            .arg("--process_id")
            .arg(pid.to_string())
            .arg("--output_file")
            .arg(&presentmon_path)
            .arg("--v2_metrics")
            .arg("--date_time")
            .arg("--no_console_stats")
            .arg("--session_name")
            .arg(&session_name)
            .arg("--terminate_on_proc_exit")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .spawn();
        match child {
            Ok(child) => {
                presentmon = Some(child);
                telemetry_note = "ETW capture запущен через PresentMon.".to_string();
            }
            Err(error) => telemetry_note = format!("Не удалось запустить PresentMon: {}", error),
        }
    } else {
        telemetry_note = "PresentMon.exe не найден рядом с приложением; FPS/frametime недоступны.".to_string();
    }
    let mut csv = match File::create(&metrics_path) {
        Ok(file) => Writer::from_writer(file),
        Err(error) => {
            let _ = app.emit("recording_error", error.to_string());
            return;
        }
    };
    let _ = csv.write_record([
        "timestamp", "process_id", "fps", "average_fps", "low_1_fps", "frametime_ms",
        "cpu_total_percent", "process_cpu_percent", "max_core_percent", "working_set_mb",
        "private_bytes_mb", "gpu_percent", "gpu_vram_mb", "process_gpu_vram_mb",
        "gpu_clock_mhz", "disk_read_mb_s", "disk_write_mb_s", "page_faults_sec",
        "affinity", "priority", "stutter_count", "stutter", "telemetry_note"
    ]);
    let nvml = Nvml::init().ok();
    let wmi = WMIConnection::new().ok();
    let mut system = System::new_all();
    let mut frames = VecDeque::new();
    let mut frame_offset = 0u64;
    let mut frame_pending = String::new();
    let mut frame_header: Option<Vec<String>> = None;
    let mut aggregate = Aggregate::new();
    let mut stutters = Vec::new();
    let mut previous_read = 0u64;
    let mut previous_write = 0u64;
    let mut previous_faults = 0u64;
    let mut previous_io_time = Instant::now();
    let mut last_gpu_query = Instant::now() - Duration::from_secs(5);
    let mut gpu = GpuSample { utilization: None, vram_mb: None, process_vram_mb: None, clock_mhz: None, name: None };
    let mut last_stutter: Option<Instant> = None;
    let mut previous_frames = VecDeque::new();
    let mut pm_exited = false;
    let mut pm_missing_since = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let tick = Instant::now();
        system.refresh_cpu_all();
        system.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
        let process = system.process(Pid::from_u32(pid));
        if process.is_none() {
            telemetry_note = "Процесс игры завершился во время записи.".to_string();
            break;
        }
        let process_cpu = process.map(|p| p.cpu_usage() as f64).unwrap_or(0.0);
        let cpu_total = system.global_cpu_usage() as f64;
        let max_core = system.cpus().iter().map(|c| c.cpu_usage() as f64).fold(0.0, f64::max);
        let native = native_sample(pid);
        let native = native.unwrap_or(NativeSample {
            working_set_mb: process.map(|p| p.memory() as f64 / 1_048_576.0).unwrap_or(0.0),
            private_bytes_mb: 0.0,
            page_faults: previous_faults,
            read_bytes: previous_read,
            write_bytes: previous_write,
            affinity: info.affinity.clone(),
            priority: info.priority.clone(),
        });
        let elapsed_io = previous_io_time.elapsed().as_secs_f64().max(0.001);
        let read_rate = native.read_bytes.saturating_sub(previous_read) as f64 / 1_048_576.0 / elapsed_io;
        let write_rate = native.write_bytes.saturating_sub(previous_write) as f64 / 1_048_576.0 / elapsed_io;
        let page_rate = native.page_faults.saturating_sub(previous_faults) as f64 / elapsed_io;
        previous_read = native.read_bytes;
        previous_write = native.write_bytes;
        previous_faults = native.page_faults;
        previous_io_time = Instant::now();
        if last_gpu_query.elapsed() >= Duration::from_secs(1) {
            gpu = gpu_sample(nvml.as_ref(), wmi.as_ref(), pid);
            last_gpu_query = Instant::now();
        }
        if let Some(path) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join(&presentmon_path))) {
            let new_frames = consume_presentmon(&path, &mut frame_offset, &mut frame_pending, &mut frame_header, &mut frames);
            for frame in new_frames {
                let baseline = median(&previous_frames).unwrap_or(10.0);
                if frame > 20.0 || frame > baseline * 2.0 {
                    let allowed = last_stutter.map(|t| t.elapsed() >= Duration::from_millis(700)).unwrap_or(true);
                    if allowed {
                        let time = Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
                        let fps = 1000.0 / frame;
                        let mut reasons = Vec::new();
                        if frame > 20.0 { reasons.push("frametime выше 20 мс".to_string()); }
                        if frame > baseline * 2.0 { reasons.push(format!("скачок относительно медианы {:.2} мс", baseline)); }
                        if max_core >= 90.0 { reasons.push("в момент события загружено логическое ядро".to_string()); }
                        if gpu.utilization.map(|v| v >= 90.0).unwrap_or(false) { reasons.push("высокая загрузка GPU".to_string()); }
                        if read_rate >= 8.0 || write_rate >= 8.0 { reasons.push("активность диска".to_string()); }
                        if page_rate >= 300.0 { reasons.push("рост Page Faults/sec".to_string()); }
                        if reasons.is_empty() { reasons.push("причина не определена по доступным счётчикам".to_string()); }
                        stutters.push(StutterEvent {
                            timestamp: time,
                            fps,
                            frametime_ms: frame,
                            cpu_total_percent: cpu_total,
                            max_core_percent: max_core,
                            gpu_percent: gpu.utilization,
                            working_set_mb: native.working_set_mb,
                            disk_read_mb_s: read_rate,
                            disk_write_mb_s: write_rate,
                            page_faults_sec: page_rate,
                            reason: reasons.join(", "),
                        });
                        last_stutter = Some(Instant::now());
                    }
                }
                previous_frames.push_back(frame);
                while previous_frames.len() > 120 {
                    previous_frames.pop_front();
                }
            }
        }
        if let Some(child) = presentmon.as_mut() {
            if !pm_exited {
                match child.try_wait() {
                    Ok(Some(_)) => {
                        pm_exited = true;
                        telemetry_note = "PresentMon завершился. Проверьте права ETW: запустите приложение от администратора или добавьте пользователя в Performance Log Users.".to_string();
                    }
                    Ok(None) => {}
                    Err(error) => {
                        pm_exited = true;
                        telemetry_note = format!("Не удалось проверить состояние PresentMon: {}", error);
                    }
                }
            }
        }
        let (fps, average_fps, low_1_fps) = frame_summary(&frames);
        let frametime = frames.back().copied();
        let live = LiveMetrics {
            timestamp: Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
            process_id: pid,
            fps,
            average_fps,
            low_1_fps,
            frametime_ms: frametime,
            cpu_total_percent: cpu_total,
            process_cpu_percent: process_cpu,
            max_core_percent: max_core,
            working_set_mb: native.working_set_mb,
            private_bytes_mb: native.private_bytes_mb,
            gpu_percent: gpu.utilization,
            gpu_vram_mb: gpu.vram_mb,
            process_gpu_vram_mb: gpu.process_vram_mb,
            gpu_clock_mhz: gpu.clock_mhz,
            disk_read_mb_s: read_rate,
            disk_write_mb_s: write_rate,
            page_faults_sec: page_rate,
            affinity: native.affinity,
            priority: native.priority,
            stutter_count: stutters.len(),
            stutter: last_stutter.map(|t| t.elapsed() < Duration::from_millis(700)).unwrap_or(false),
            telemetry_note: telemetry_note.clone(),
        };
        aggregate.add(&live);
        let _ = csv.serialize(&live);
        let _ = app.emit("metrics", &live);
        if !pm_exited && presentmon.is_none() && pm_missing_since.elapsed() > Duration::from_secs(2) {
            pm_exited = true;
        }
        let delay = Duration::from_millis(100).saturating_sub(tick.elapsed());
        thread::sleep(delay);
    }
    if let Some(mut child) = presentmon.take() {
        let _ = Command::new(
            std::env::current_exe().ok()
                .and_then(|p| p.parent().map(|d| d.join("PresentMon.exe")))
                .unwrap_or_else(|| PathBuf::from("PresentMon.exe"))
        )
        .arg("--session_name")
        .arg(&session_name)
        .arg("--terminate_existing_session")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn();
        thread::sleep(Duration::from_millis(350));
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
    let _ = csv.flush();
    drop(csv);
    let ended = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let analysis = build_analysis(&info, &aggregate, &stutters);
    let report = format_report(&info, &aggregate, &stutters, &analysis, &telemetry_note, gpu.name.as_deref(), &started, &ended);
    let _ = fs::write(&report_path, report);
    let _ = fs::remove_file(&presentmon_path);
    let session_result = RecordingResult {
        report_path: report_path.display().to_string(),
        metrics_path: metrics_path.display().to_string(),
        analysis,
        stutters: stutters.len(),
        samples: aggregate.samples,
    };
    if let Ok(mut guard) = result.lock() {
        *guard = Some(session_result.clone());
    }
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
