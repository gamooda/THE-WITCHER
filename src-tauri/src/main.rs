mod optimizer;
mod profiler;

use chrono::Local;
use serde::Serialize;
use optimizer::{apply_optimization, backed_up_exe_path, optimization_state, rollback_optimization, OptimizationResult, OptimizationState};
use profiler::{inspect_process, list_processes, logs_path, run_session, ProcessEntry, RecordingResult, StaticInfo};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use tauri::{Emitter, Manager, State};

#[derive(Default)]
struct AppState {
    active: Mutex<Option<SessionControl>>,
    optimized_pids: Mutex<Vec<u32>>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OptimizationMarkerEvent {
    sample_index: usize,
    timestamp: String,
}

struct SessionControl {
    pid: u32,
    stop: Arc<AtomicBool>,
    result: Arc<Mutex<Option<RecordingResult>>>,
    sample_index: Arc<AtomicUsize>,
    optimization_marker: Arc<Mutex<Option<usize>>>,
    optimization_active: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

#[tauri::command]
fn get_processes() -> Vec<ProcessEntry> {
    list_processes()
}

#[tauri::command]
fn inspect_target(pid: u32) -> Result<StaticInfo, String> {
    inspect_process(pid)
}

#[tauri::command]
fn get_logs_folder() -> Result<String, String> {
    let path = logs_path()?;
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

#[tauri::command]
fn open_logs_folder() -> Result<(), String> {
    let path = logs_path()?;
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    Command::new("explorer.exe").arg(path).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn start_recording(app: tauri::AppHandle, state: State<'_, AppState>, pid: u32) -> Result<String, String> {
    let mut active = state.active.lock().map_err(|e| e.to_string())?;
    if active.is_some() {
        return Err("Запись уже выполняется".to_string());
    }
    inspect_process(pid)?;
    let optimized = state.optimized_pids.lock().map_err(|e| e.to_string())?.contains(&pid);
    let stop = Arc::new(AtomicBool::new(false));
    let result = Arc::new(Mutex::new(None));
    let sample_index = Arc::new(AtomicUsize::new(0));
    let optimization_marker = Arc::new(Mutex::new(None));
    let optimization_active = Arc::new(AtomicBool::new(optimized));
    let worker_stop = stop.clone();
    let worker_result = result.clone();
    let worker_sample_index = sample_index.clone();
    let worker_optimization_marker = optimization_marker.clone();
    let worker_optimization_active = optimization_active.clone();
    let handle = std::thread::Builder::new()
        .name(format!("witcher-profiler-{}", pid))
        .spawn(move || run_session(app, pid, worker_stop, worker_result, worker_sample_index, worker_optimization_marker, optimized, worker_optimization_active))
        .map_err(|e| e.to_string())?;
    *active = Some(SessionControl {
        pid,
        stop,
        result,
        sample_index,
        optimization_marker,
        optimization_active,
        handle: Some(handle),
    });
    Ok("Запись запущена. Метрики обновляются в фоновом потоке.".to_string())
}

#[tauri::command]
fn stop_recording(state: State<'_, AppState>) -> Result<RecordingResult, String> {
    let mut active = state.active.lock().map_err(|e| e.to_string())?;
    let mut session = active.take().ok_or_else(|| "Активная запись не найдена".to_string())?;
    session.stop.store(true, Ordering::Relaxed);
    drop(active);
    if let Some(handle) = session.handle.take() {
        handle.join().map_err(|_| "Поток записи завершился с ошибкой".to_string())?;
    }
    let result = session.result.lock().map_err(|e| e.to_string())?.clone();
    result.ok_or_else(|| "Отчёт не был создан. Проверьте права на папку приложения.".to_string())
}

#[tauri::command]
fn optimize_process(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    pid: u32,
    sample_index: Option<usize>,
) -> Result<OptimizationResult, String> {
    let info = inspect_process(pid)?;
    let recording_marker = {
        let active = state.active.lock().map_err(|e| e.to_string())?;
        active.as_ref()
            .filter(|session| session.pid == pid)
            .map(|session| session.sample_index.load(Ordering::Acquire))
    };
    let marker_index = recording_marker.or(sample_index);
    let marker_timestamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
    let result = apply_optimization(pid, &info.exe_path)?;
    {
        let mut optimized = state.optimized_pids.lock().map_err(|e| e.to_string())?;
        if !optimized.contains(&pid) {
            optimized.push(pid);
        }
    }
    if let Some(session) = state.active.lock().map_err(|e| e.to_string())?.as_ref().filter(|session| session.pid == pid) {
        session.optimization_active.store(true, Ordering::Release);
    }
    if let Some(index) = marker_index {
        if let Some(session) = state.active.lock().map_err(|e| e.to_string())?.as_ref() {
            if session.pid == pid {
                let mut marker = session.optimization_marker.lock().map_err(|e| e.to_string())?;
                if marker.is_none() {
                    *marker = Some(index);
                }
            }
        }
        let event = OptimizationMarkerEvent {
            sample_index: index,
            timestamp: marker_timestamp,
        };
        let _ = app.emit("optimization_marker", event);
    }
    Ok(result)
}

#[tauri::command]
fn rollback_process_optimization(state: State<'_, AppState>, pid: u32) -> Result<String, String> {
    let exe_path = inspect_process(pid)
        .map(|info| info.exe_path)
        .or_else(|_| backed_up_exe_path(pid))?;
    let result = rollback_optimization(pid, &exe_path)?;
    state.optimized_pids.lock().map_err(|e| e.to_string())?.retain(|value| *value != pid);
    if let Some(session) = state.active.lock().map_err(|e| e.to_string())?.as_ref().filter(|session| session.pid == pid) {
        session.optimization_active.store(false, Ordering::Release);
    }
    Ok(result)
}

#[tauri::command]
fn get_optimization_state(state: State<'_, AppState>, pid: u32) -> Result<OptimizationState, String> {
    let info = inspect_process(pid)?;
    let active = state.optimized_pids.lock().map_err(|e| e.to_string())?.contains(&pid);
    Ok(optimization_state(pid, &info.exe_path, active))
}

fn shutdown_app(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    let session = state.active.lock().ok().and_then(|mut active| active.take());
    if let Some(mut session) = session {
        session.optimization_active.store(false, Ordering::Release);
        session.stop.store(true, Ordering::Release);
        if let Some(handle) = session.handle.take() {
            let _ = handle.join();
        }
    }
    let pids = state.optimized_pids.lock().map(|mut optimized| std::mem::take(&mut *optimized)).unwrap_or_default();
    for pid in pids {
        let exe_path = inspect_process(pid)
            .map(|info| info.exe_path)
            .or_else(|_| backed_up_exe_path(pid));
        if let Ok(exe_path) = exe_path {
            let _ = rollback_optimization(pid, &exe_path);
        }
    }
}

fn main() {
    let app = tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            get_processes,
            inspect_target,
            get_logs_folder,
            open_logs_folder,
            start_recording,
            stop_recording,
            optimize_process,
            rollback_process_optimization,
            get_optimization_state
        ])
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                shutdown_app(window.app_handle());
            }
        })
        .build(tauri::generate_context!())
        .expect("Witcher Profiler failed to start");
    app.run(|app_handle, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            shutdown_app(app_handle);
        }
    });
}