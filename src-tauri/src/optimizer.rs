use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LUID};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, TOKEN_PRIVILEGES,
    SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, THREADENTRY32, TH32CS_SNAPTHREAD,
};
use windows_sys::Win32::System::Threading::{
    GetProcessAffinityMask, GetPriorityClass, OpenProcess, OpenProcessToken, OpenThread,
    SetProcessAffinityMask, SetPriorityClass, SetThreadIdealProcessor, SetThreadPriority,
    GetThreadPriority, GetCurrentProcess, HIGH_PRIORITY_CLASS, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_VM_READ,
    THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION,
};

#[derive(Clone, Serialize, Deserialize)]
struct ThreadBackup {
    thread_id: u32,
    priority: i32,
    ideal_processor: Option<u32>,
}

#[derive(Clone, Serialize, Deserialize)]
struct FileBackup {
    original_path: String,
    backup_path: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct SavedBackup {
    process_id: u32,
    exe_path: String,
    process_affinity_mask: u64,
    priority_class: u32,
    threads: Vec<ThreadBackup>,
    config_backups: Vec<FileBackup>,
    generated_files: Vec<String>,
    backup_created: String,
}

#[derive(Serialize, Deserialize)]
struct OptimizationProfile {
    version: u32,
    target_exe_path: String,
    game_root: String,
    process_id: u32,
    process_affinity_mask: u64,
    allowed_cores: Vec<u32>,
    process_priority: String,
    enginefix_fix2: bool,
    enginefix_fix8: bool,
    enginefix_fix9: bool,
    created_at: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OptimizationResult {
    pub message: String,
    pub allowed_cores: String,
    pub enginefix_status: String,
    pub profile_path: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OptimizationState {
    pub active: bool,
    pub profile_exists: bool,
    pub profile_path: String,
    pub message: String,
}

#[repr(C)]
struct LogicalProcessorInformation {
    processor_mask: usize,
    relationship: u32,
    reserved: [u64; 2],
}

fn app_directory() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    exe.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "Не удалось определить папку Witcher Profiler".to_string())
}

fn backup_path(pid: u32) -> Result<PathBuf, String> {
    Ok(app_directory()?.join(format!("optimization_backup_{}.json", pid)))
}

fn profile_path() -> Result<PathBuf, String> {
    Ok(app_directory()?.join("custom_profile.json"))
}

fn game_root(exe_path: &Path) -> Result<PathBuf, String> {
    exe_path
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "Не удалось определить корневую папку игры".to_string())
}

fn save_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, bytes).map_err(|e| e.to_string())?;
    fs::rename(&temp, path).map_err(|e| e.to_string())
}

pub fn enable_debug_privilege() -> Result<(), String> {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return Err(format!("OpenProcessToken: {}", GetLastError()));
        }
        let name: Vec<u16> = "SeDebugPrivilege\0".encode_utf16().collect();
        let mut luid: LUID = std::mem::zeroed();
        if LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) == 0 {
            let code = GetLastError();
            CloseHandle(token);
            return Err(format!("LookupPrivilegeValueW: {}", code));
        }
        let mut privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let ok = AdjustTokenPrivileges(
            token,
            0,
            &mut privileges,
            std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let code = GetLastError();
        CloseHandle(token);
        if ok == 0 {
            return Err(format!("AdjustTokenPrivileges: {}", code));
        }
        if code == 1300 {
            return Err("SeDebugPrivilege отсутствует в токене пользователя".to_string());
        }
    }
    Ok(())
}

fn process_handle(pid: u32) -> Result<HANDLE, String> {
    unsafe {
        let desired = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SET_INFORMATION;
        let handle = OpenProcess(desired, 0, pid);
        if !handle.is_null() {
            return Ok(handle);
        }
        let first = GetLastError();
        let fallback = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid);
        if !fallback.is_null() {
            CloseHandle(fallback);
            return Err(format!(
                "OpenProcess не выдал PROCESS_SET_INFORMATION; read-only fallback открыт. Код полного доступа: {}",
                first
            ));
        }
        Err(format!("OpenProcess: {} (fallback: {})", first, GetLastError()))
    }
}

fn physical_core_zero_mask(system_mask: usize) -> usize {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalProcessorInformation(
            buffer: *mut LogicalProcessorInformation,
            returned_length: *mut u32,
        ) -> i32;
    }
    unsafe {
        let mut length = 0u32;
        GetLogicalProcessorInformation(std::ptr::null_mut(), &mut length);
        if length == 0 {
            return 1usize & system_mask;
        }
        let item_size = std::mem::size_of::<LogicalProcessorInformation>();
        let count = (length as usize + item_size - 1) / item_size;
        let mut records: Vec<LogicalProcessorInformation> =
            (0..count).map(|_| std::mem::zeroed()).collect();
        if GetLogicalProcessorInformation(records.as_mut_ptr(), &mut length) == 0 {
            return 1usize & system_mask;
        }
        records
            .iter()
            .filter(|record| record.relationship == 0 && record.processor_mask & 1 != 0)
            .map(|record| record.processor_mask & system_mask)
            .fold(0usize, |mask, item| mask | item)
            .max(1usize & system_mask)
    }
}

fn mask_cores(mask: usize) -> Vec<u32> {
    (0..usize::BITS)
        .filter(|bit| mask & (1usize << bit) != 0)
        .collect()
}

fn thread_ids(pid: u32) -> Vec<u32> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot.is_null() || snapshot as isize == -1 {
        return Vec::new();
    }
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut ids = Vec::new();
    let mut ok = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while ok {
        if entry.th32OwnerProcessID == pid {
            ids.push(entry.th32ThreadID);
        }
        ok = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn read_thread_backup(thread_id: u32) -> Option<ThreadBackup> {
    unsafe {
        let handle = OpenThread(
            THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION,
            0,
            thread_id,
        );
        if handle.is_null() {
            return None;
        }
        let priority = GetThreadPriority(handle);
        let ideal = SetThreadIdealProcessor(handle, usize::BITS as u32);
        CloseHandle(handle);
        if priority == i32::MAX {
            return None;
        }
        Some(ThreadBackup {
            thread_id,
            priority,
            ideal_processor: if ideal == u32::MAX { None } else { Some(ideal) },
        })
    }
}

fn insert_thread_backups(pid: u32, backup: &mut SavedBackup) {
    for thread_id in thread_ids(pid) {
        if backup.threads.iter().any(|entry| entry.thread_id == thread_id) {
            continue;
        }
        if let Some(thread) = read_thread_backup(thread_id) {
            backup.threads.push(thread);
        }
    }
}

fn update_enginefix_ini(path: &Path) -> Result<String, String> {
    let source = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let newline = if source.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = source.lines().map(|line| line.to_string()).collect();
    let section_start = lines
        .iter()
        .position(|line| line.trim().eq_ignore_ascii_case("[fixes]"));
    let mut status = Vec::new();
    if let Some(start) = section_start {
        let end = lines
            .iter()
            .enumerate()
            .skip(start + 1)
            .find(|(_, line)| {
                let value = line.trim();
                value.starts_with('[') && value.ends_with(']')
            })
            .map(|(index, _)| index)
            .unwrap_or(lines.len());
        let keys = [("fix2", "1"), ("fix8", "1"), ("fix9", "1")];
        for (key, value) in keys {
            let mut found = false;
            for line in lines.iter_mut().take(end).skip(start + 1) {
                let trimmed = line.trim_start();
                let Some((name, _)) = trimmed.split_once('=') else {
                    continue;
                };
                if name.trim().eq_ignore_ascii_case(key) {
                    let prefix_len = line.len() - trimmed.len();
                    *line = format!("{}{}={}", &line[..prefix_len], key, value);
                    found = true;
                }
            }
            if !found {
                lines.insert(end.min(lines.len()), format!("{}={}", key, value));
            }
            status.push(format!("{}=1", key));
        }
    } else {
        lines.push("[fixes]".to_string());
        lines.push("fix2=1".to_string());
        lines.push("fix8=1".to_string());
        lines.push("fix9=1".to_string());
        status.extend(["fix2=1".to_string(), "fix8=1".to_string(), "fix9=1".to_string()]);
    }
    let mut output = lines.join(newline);
    output.push_str(newline);
    fs::write(path, output).map_err(|e| e.to_string())?;
    Ok(status.join(", "))
}

fn write_profile_files(
    pid: u32,
    exe_path: &Path,
    root: &Path,
    affinity_mask: usize,
    allowed_cores: &[u32],
    enginefix: bool,
) -> Result<String, String> {
    let path = profile_path()?;
    let profile = OptimizationProfile {
        version: 1,
        target_exe_path: exe_path.display().to_string(),
        game_root: root.display().to_string(),
        process_id: pid,
        process_affinity_mask: affinity_mask as u64,
        allowed_cores: allowed_cores.to_vec(),
        process_priority: "HIGH_PRIORITY_CLASS".to_string(),
        enginefix_fix2: enginefix,
        enginefix_fix8: enginefix,
        enginefix_fix9: enginefix,
        created_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
    };
    save_json(&path, &profile)?;
    let config = format!(
        "version=1\ntarget_exe_path={}\nprocess_id={}\nprocess_affinity_mask={}\nallowed_cores={}\nprocess_priority=high\nenginefix_fix2={}\nenginefix_fix8={}\nenginefix_fix9={}\n",
        exe_path.display(),
        pid,
        affinity_mask,
        allowed_cores.iter().map(u32::to_string).collect::<Vec<_>>().join(","),
        if enginefix { 1 } else { 0 },
        if enginefix { 1 } else { 0 },
        if enginefix { 1 } else { 0 }
    );
    fs::write(root.join("witcher_opt.cfg"), config).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

pub fn apply_optimization(pid: u32, exe_path: &str) -> Result<OptimizationResult, String> {
    enable_debug_privilege()?;
    let exe = PathBuf::from(exe_path);
    let system_dir = exe
        .parent()
        .ok_or_else(|| "Не удалось определить папку System игры".to_string())?;
    let root = game_root(&exe)?;
    let handle = process_handle(pid)?;
    let mut process_mask = 0usize;
    let mut system_mask = 0usize;
    let affinity_ok =
        unsafe { GetProcessAffinityMask(handle, &mut process_mask, &mut system_mask) } != 0;
    if !affinity_ok {
        let code = unsafe { GetLastError() };
        unsafe { CloseHandle(handle) };
        return Err(format!("GetProcessAffinityMask: {}", code));
    }
    let original_priority = unsafe { GetPriorityClass(handle) };
    let excluded = physical_core_zero_mask(system_mask);
    let target_mask = system_mask & !excluded;
    if target_mask == 0 {
        unsafe { CloseHandle(handle) };
        return Err("Невозможно исключить CPU 0: не осталось доступных ядер".to_string());
    }
    let app_dir = app_directory()?;
    let backup_dir = app_dir
        .join("WitcherProfilerBackups")
        .join(Local::now().format("%Y%m%d_%H%M%S").to_string());
    fs::create_dir_all(&backup_dir).map_err(|e| e.to_string())?;
    let ini_path = system_dir.join("witcher_enginefix.ini");
    let profile_file = profile_path()?;
    let game_config_file = root.join("witcher_opt.cfg");
    let tracked_files = [ini_path.clone(), profile_file.clone(), game_config_file.clone()];
    let mut config_backups = Vec::new();
    let mut generated_files = Vec::new();
    for (index, original_path) in tracked_files.iter().enumerate() {
        if original_path.exists() {
            let name = original_path.file_name().and_then(|value| value.to_str()).unwrap_or("config");
            let backup_file = backup_dir.join(format!("{}_{}", index, name));
            fs::copy(original_path, &backup_file).map_err(|e| e.to_string())?;
            config_backups.push(FileBackup {
                original_path: original_path.display().to_string(),
                backup_path: backup_file.display().to_string(),
            });
        } else {
            generated_files.push(original_path.display().to_string());
        }
    }
    let mut backup = SavedBackup {
        process_id: pid,
        exe_path: exe.display().to_string(),
        process_affinity_mask: process_mask as u64,
        priority_class: original_priority,
        threads: Vec::new(),
        config_backups,
        generated_files,
        backup_created: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
    };
    insert_thread_backups(pid, &mut backup);
    let backup_file = backup_path(pid)?;
    save_json(&backup_file, &backup)?;
    let affinity_set = unsafe { SetProcessAffinityMask(handle, target_mask) } != 0;
    if !affinity_set {
        let code = unsafe { GetLastError() };
        unsafe { CloseHandle(handle) };
        return Err(format!("SetProcessAffinityMask: {}", code));
    }
    let priority_set = unsafe { SetPriorityClass(handle, HIGH_PRIORITY_CLASS) } != 0;
    if !priority_set {
        let code = unsafe { GetLastError() };
        let _ = unsafe { SetProcessAffinityMask(handle, process_mask) };
        unsafe { CloseHandle(handle) };
        return Err(format!("SetPriorityClass(HIGH): {}", code));
    }
    unsafe { CloseHandle(handle) };
    let enginefix_status = if ini_path.exists() {
        match update_enginefix_ini(&ini_path) {
            Ok(value) => format!("Настроен witcher_enginefix.ini: {}", value),
            Err(error) => {
                let _ = rollback_optimization(pid, exe_path);
                return Err(format!("Не удалось изменить witcher_enginefix.ini: {}", error));
            }
        }
    } else {
        "witcher_enginefix.ini не найден; конфиг игры не изменён".to_string()
    };
    let cores = mask_cores(target_mask);
    let profile = match write_profile_files(pid, &exe, &root, target_mask, &cores, ini_path.exists()) {
        Ok(value) => value,
        Err(error) => {
            let _ = rollback_optimization(pid, exe_path);
            return Err(format!("Не удалось сохранить профиль оптимизации: {}", error));
        }
    };
    Ok(OptimizationResult {
        message: "Оптимизация применена. Приоритет HIGH, CPU 0 исключён из affinity. Настройка потоков будет обновляться во время записи метрик.".to_string(),
        allowed_cores: cores.iter().map(u32::to_string).collect::<Vec<_>>().join(", "),
        enginefix_status,
        profile_path: profile,
    })
}

pub fn apply_thread_scheduling(pid: u32, top_thread_id: u32) -> Result<(), String> {
    let path = backup_path(pid)?;
    if !path.exists() {
        return Ok(());
    }
    enable_debug_privilege()?;
    let mut backup: SavedBackup =
        serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    insert_thread_backups(pid, &mut backup);
    save_json(&path, &backup)?;
    let handle = process_handle(pid)?;
    let mut process_mask = 0usize;
    let mut system_mask = 0usize;
    if unsafe { GetProcessAffinityMask(handle, &mut process_mask, &mut system_mask) } == 0 {
        let code = unsafe { GetLastError() };
        unsafe { CloseHandle(handle) };
        return Err(format!("GetProcessAffinityMask: {}", code));
    }
    unsafe { CloseHandle(handle) };
    let cores = mask_cores(process_mask & system_mask);
    if cores.is_empty() {
        return Ok(());
    }
    let original: HashMap<u32, ThreadBackup> = backup
        .threads
        .iter()
        .cloned()
        .map(|thread| (thread.thread_id, thread))
        .collect();
    let ids = thread_ids(pid);
    for (index, thread_id) in ids.iter().enumerate() {
        unsafe {
            let thread = OpenThread(
                THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION,
                0,
                *thread_id,
            );
            if thread.is_null() {
                continue;
            }
            let ideal = if *thread_id == top_thread_id {
                cores[0]
            } else {
                cores[(index + 1) % cores.len()]
            };
            let _ = SetThreadIdealProcessor(thread, ideal);
            if *thread_id == top_thread_id {
                let _ = SetThreadPriority(thread, 2);
            } else if let Some(saved) = original.get(thread_id) {
                let _ = SetThreadPriority(thread, saved.priority);
            }
            CloseHandle(thread);
        }
    }
    Ok(())
}

pub fn optimization_state(pid: u32, exe_path: &str, active: bool) -> OptimizationState {
    let profile = profile_path().unwrap_or_else(|_| PathBuf::from("custom_profile.json"));
    let exists = profile.exists();
    let matches = if exists {
        fs::read_to_string(&profile)
            .ok()
            .and_then(|value| serde_json::from_str::<OptimizationProfile>(&value).ok())
            .map(|value| value.target_exe_path.eq_ignore_ascii_case(exe_path))
            .unwrap_or(false)
    } else {
        false
    };
    OptimizationState {
        active: active && matches,
        profile_exists: matches,
        profile_path: profile.display().to_string(),
        message: if active && matches {
            "Оптимизация активна для выбранного процесса".to_string()
        } else if matches {
            "Для этого exe сохранён профиль; примените его кнопкой оптимизации".to_string()
        } else {
            "Профиль для выбранной игры ещё не создан".to_string()
        },
    }
}

pub fn rollback_optimization(pid: u32, exe_path: &str) -> Result<String, String> {
    let path = backup_path(pid)?;
    if !path.exists() {
        return Err("Резервная копия оптимизации не найдена для этого PID".to_string());
    }
    let backup: SavedBackup =
        serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    if !backup.exe_path.eq_ignore_ascii_case(exe_path) {
        return Err("Резервная копия относится к другому исполняемому файлу".to_string());
    }
    let mut restored_process = false;
    if let Ok(handle) = process_handle(pid) {
        unsafe {
            let mask = backup.process_affinity_mask as usize;
            let affinity_ok = SetProcessAffinityMask(handle, mask) != 0;
            let priority_ok = SetPriorityClass(handle, backup.priority_class) != 0;
            restored_process = affinity_ok && priority_ok;
            CloseHandle(handle);
        }
        for thread in &backup.threads {
            unsafe {
                let handle = OpenThread(
                    THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION,
                    0,
                    thread.thread_id,
                );
                if handle.is_null() {
                    continue;
                }
                let _ = SetThreadPriority(handle, thread.priority);
                if let Some(ideal) = thread.ideal_processor {
                    let _ = SetThreadIdealProcessor(handle, ideal);
                } else {
                    let _ = SetThreadIdealProcessor(handle, usize::BITS as u32);
                }
                CloseHandle(handle);
            }
        }
    }
    for config in &backup.config_backups {
        fs::copy(&config.backup_path, &config.original_path).map_err(|e| e.to_string())?;
    }
    for generated in &backup.generated_files {
        let generated_path = PathBuf::from(generated);
        if generated_path.exists() {
            fs::remove_file(generated_path).map_err(|e| e.to_string())?;
        }
    }
    fs::remove_file(path).map_err(|e| e.to_string())?;
    if restored_process {
        Ok("Настройки процесса и изменённый конфиг восстановлены из резервных копий".to_string())
    } else {
        Ok("Конфиг восстановлен. Процесс уже завершён или Win32 не разрешил восстановить его приоритет и affinity".to_string())
    }
}

pub fn backed_up_exe_path(pid: u32) -> Result<String, String> {
    let path = backup_path(pid)?;
    let backup: SavedBackup = serde_json::from_slice(&fs::read(path).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())?;
    Ok(backup.exe_path)
}
