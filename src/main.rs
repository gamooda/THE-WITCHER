mod profiler;

use profiler::{inspect_process, list_processes, logs_path, run_session, ProcessEntry, RecordingResult, StaticInfo};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use tauri::State;

#[derive(Default)]
struct AppState {
    active: Mutex<Option<SessionControl>>,
}

struct SessionControl {
    stop: Arc<AtomicBool>,
    result: Arc<Mutex<Option<RecordingResult>>>,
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
    let stop = Arc::new(AtomicBool::new(false));
    let result = Arc::new(Mutex::new(None));
    let worker_stop = stop.clone();
    let worker_result = result.clone();
    let handle = std::thread::Builder::new()
        .name(format!("witcher-profiler-{}", pid))
        .spawn(move || run_session(app, pid, worker_stop, worker_result))
        .map_err(|e| e.to_string())?;
    *active = Some(SessionControl {
        stop,
        result,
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

fn main() {
    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            get_processes,
            inspect_target,
            get_logs_folder,
            open_logs_folder,
            start_recording,
            stop_recording
        ])
        .run(tauri::generate_context!())
        .expect("Witcher Profiler failed to start");
}