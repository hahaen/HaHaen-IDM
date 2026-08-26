#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use chrono::Utc;
use futures_util::future::{select, Either, FutureExt};
use futures_util::stream::{FuturesUnordered, StreamExt};
use reqwest::header::{HeaderMap, ACCEPT_RANGES, CONNECTION, CONTENT_DISPOSITION, CONTENT_RANGE, ETAG, LAST_MODIFIED, RANGE};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, State};
use tauri::Emitter;
use tokio::time::sleep;
use url::Url;
use uuid::Uuid;

const DATA_FILE: &str = "tasks.json";

#[derive(Clone, Serialize, Deserialize)]
pub struct UrlInfo {
    pub file_name: String,
    pub total_bytes: Option<u64>,
    pub supports_range: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SegmentState {
    pub index: u32,
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
    pub completed: bool,
    #[serde(default = "default_segment_status")]
    pub status: String,
}

fn default_segment_status() -> String { "waiting".into() }

#[derive(Clone, Serialize, Deserialize)]
pub struct DownloadTask {
    pub id: String,
    pub url: String,
    pub file_name: String,
    pub save_dir: String,
    pub temp_dir: String,
    pub status: String,
    pub total_bytes: Option<u64>,
    pub downloaded_bytes: u64,
    pub speed_bps: u64,
    pub eta_seconds: Option<u64>,
    pub connections: u32,
    #[serde(default)]
    pub connection_mode: Option<String>,
    pub supports_range: Option<bool>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub segments: Vec<SegmentState>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub default_download_dir: String,
    pub default_connections: u32,
    pub max_active_tasks: u32,
    pub auto_start: bool,
    pub auto_verify: bool,
    pub open_folder_after_download: bool,
    pub send_notification: bool,
    pub speed_limit_bps: Option<u64>,
    pub timeout_seconds: u64,
    pub retry_count: u32,
    pub retry_interval_seconds: u64,
    pub theme: String,
}

#[derive(Serialize, Deserialize)]
struct PersistedStore {
    tasks: Vec<DownloadTask>,
    settings: Settings,
}

struct DownloadControl {
    paused: AtomicBool,
    cancelled: AtomicBool,
    delete_temp: AtomicBool,
    wake: tokio::sync::Notify,
    finished: AtomicBool,
    finished_notify: tokio::sync::Notify,
}

impl DownloadControl {
    fn new() -> Self {
        Self {
            paused: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            delete_temp: AtomicBool::new(false),
            wake: tokio::sync::Notify::new(),
            finished: AtomicBool::new(false),
            finished_notify: tokio::sync::Notify::new(),
        }
    }

    async fn wait_finished(&self) {
        while !self.finished.load(Ordering::SeqCst) {
            self.finished_notify.notified().await;
        }
    }
}

struct AppState {
    store: Arc<Mutex<PersistedStore>>,
    running: Arc<Mutex<HashMap<String, Arc<DownloadControl>>>>,
    data_dir: PathBuf,
}

struct ProgressTracker {
    last_bytes: AtomicU64,
    last_at: Mutex<Instant>,
}

#[derive(Clone)]
enum WorkerStop {
    Paused,
    Cancelled,
    Failed(String),
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_download_dir: default_download_dir(),
            // 0 表示自动根据文件大小和服务器 Range 能力选择连接数。
            default_connections: 0,
            max_active_tasks: 3,
            auto_start: true,
            auto_verify: true,
            open_folder_after_download: false,
            send_notification: true,
            speed_limit_bps: None,
            // 这是分段读取超时，不是整个文件的总下载时限。
            timeout_seconds: 600,
            retry_count: 3,
            retry_interval_seconds: 3,
            theme: "light".into(),
        }
    }
}

fn portable_root() -> PathBuf {
    std::env::current_exe().ok().and_then(|path| path.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."))
}

fn portable_data_dir() -> PathBuf {
    portable_root().join("data")
}

fn default_download_dir() -> String {
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")))
        .unwrap_or_else(portable_root)
        .to_string_lossy()
        .into_owned()
}

fn is_legacy_default_download_dir(path: &str) -> bool {
    dirs::home_dir()
        .map(|home| Path::new(path) == home.join("Desktop"))
        .unwrap_or(false)
}

fn load_store(data_dir: &Path) -> PersistedStore {
    let path = data_dir.join(DATA_FILE);
    if let Some(store) = fs::read_to_string(path).ok().and_then(|raw| serde_json::from_str::<PersistedStore>(&raw).ok()) {
        let mut store = store;
        if store.settings.default_download_dir.trim().is_empty()
            || is_legacy_default_download_dir(&store.settings.default_download_dir)
        {
            store.settings.default_download_dir = default_download_dir();
        }
        return store;
    }
    PersistedStore { tasks: Vec::new(), settings: Settings::default() }
}

fn persist_locked(store: &PersistedStore, data_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|error| format!("无法创建数据目录：{error}"))?;
    let path = data_dir.join(DATA_FILE);
    let temporary = data_dir.join("tasks.json.tmp");
    let contents = serde_json::to_string_pretty(store).map_err(|error| format!("无法序列化任务记录：{error}"))?;
    fs::write(&temporary, contents).map_err(|error| format!("无法写入任务记录：{error}"))?;
    fs::rename(temporary, path).map_err(|error| format!("无法保存任务记录：{error}"))
}

fn emit_task(app: &AppHandle, task: &DownloadTask) {
    let _ = app.emit("task-updated", task);
}

fn find_task(state: &AppState, id: &str) -> Result<DownloadTask, String> {
    let store = state.store.lock().map_err(|_| "任务数据锁定失败".to_string())?;
    store.tasks.iter().find(|task| task.id == id).cloned().ok_or_else(|| "找不到下载任务".to_string())
}

fn update_task<F>(state: &AppState, id: &str, change: F) -> Result<DownloadTask, String>
where F: FnOnce(&mut DownloadTask),
{
    let mut store = state.store.lock().map_err(|_| "任务数据锁定失败".to_string())?;
    let task = store.tasks.iter_mut().find(|task| task.id == id).ok_or_else(|| "找不到下载任务".to_string())?;
    change(task);
    task.updated_at = Utc::now().to_rfc3339();
    let result = task.clone();
    persist_locked(&store, &state.data_dir)?;
    Ok(result)
}

fn sanitize_filename(input: &str) -> String {
    let mut value = input.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
    value = value.trim_matches([' ', '.']).to_string();
    if value.is_empty() || value == "." || value == ".." { "download.bin".into() } else { value.chars().take(180).collect() }
}

fn filename_from_headers(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(CONTENT_DISPOSITION)?.to_str().ok()?;
    let raw = value.split(';').find_map(|part| {
        let part = part.trim();
        if part.to_ascii_lowercase().starts_with("filename*=") { Some(part.split_once('=')?.1.trim_matches('"').trim_start_matches("UTF-8''")) }
        else if part.to_ascii_lowercase().starts_with("filename=") { Some(part.split_once('=')?.1.trim_matches('"')) }
        else { None }
    })?;
    Some(sanitize_filename(&percent_encoding::percent_decode_str(raw).decode_utf8_lossy()))
}

fn filename_from_url(url: &str) -> String {
    Url::parse(url).ok().and_then(|parsed| parsed.path_segments().and_then(|segments| segments.last()).map(|name| percent_encoding::percent_decode_str(name).decode_utf8_lossy().into_owned())).filter(|name| !name.is_empty()).map(|name| sanitize_filename(&name)).unwrap_or_else(|| "download.bin".into())
}

fn response_error(status: reqwest::StatusCode) -> String {
    match status.as_u16() {
        403 => "服务器拒绝访问（403），链接可能需要登录或已失效。".into(),
        404 => "服务器找不到文件（404），请检查下载地址。".into(),
        429 => "请求过于频繁（429），请稍后重试。".into(),
        500..=599 => format!("服务器暂时不可用（{}），稍后可重试。", status.as_u16()),
        _ => format!("服务器返回错误（{}）。", status.as_u16()),
    }
}

fn content_range_matches(value: &str, start: u64, end: u64) -> bool {
    let Some((range, total)) = value.strip_prefix("bytes ").and_then(|value| value.split_once('/')) else { return false; };
    if total == "*" { return false; }
    let Some((actual_start, actual_end)) = range.split_once('-') else { return false; };
    actual_start.parse::<u64>().ok() == Some(start) && actual_end.parse::<u64>().ok() == Some(end)
}

fn positive_size(value: Option<u64>) -> Option<u64> {
    value.filter(|size| *size > 0)
}

#[tauri::command]
async fn inspect_url(url: String) -> Result<UrlInfo, String> {
    let parsed = Url::parse(&url).map_err(|_| "下载地址格式不正确".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") { return Err("仅支持 HTTP 和 HTTPS 下载地址".into()); }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(8))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(10))
        .user_agent("HaHaen-IDM/0.1")
        .build()
        .map_err(|error| format!("网络客户端初始化失败：{error}"))?;

    // 优先用一次 Range 请求同时检测文件大小和服务器分段能力，避免 HEAD + Range 串行等待。
    let probe_result = client.get(parsed.clone()).header(RANGE, "bytes=0-0").send().await;
    let (headers, total, supports_range) = match probe_result {
        Ok(response) if response.status().as_u16() == 206 => {
            let headers = response.headers().clone();
            let total = headers.get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.rsplit('/').next())
                .and_then(|value| value.parse::<u64>().ok())
                .and_then(|value| positive_size(Some(value)));
            (headers, total, true)
        }
        Ok(response) if response.status().is_success() => {
            let headers = response.headers().clone();
            (headers, positive_size(response.content_length()), false)
        }
        Ok(response) => return Err(response_error(response.status())),
        Err(probe_error) => {
            // 少数代理或服务器拒绝 Range 时，用一次短超时 HEAD 兜底；不再重复发 Range 探测。
            let response = client.head(parsed).send().await.map_err(|head_error| {
                format!("无法连接服务器：{probe_error}（HEAD 请求也失败：{head_error}）")
            })?;
            if !response.status().is_success() { return Err(response_error(response.status())); }
            let headers = response.headers().clone();
            let supports_range = headers.get(ACCEPT_RANGES)
                .and_then(|value| value.to_str().ok())
                .map(|value| value.eq_ignore_ascii_case("bytes"))
                .unwrap_or(false);
            (headers, positive_size(response.content_length()), supports_range)
        }
    };
    Ok(UrlInfo { file_name: filename_from_headers(&headers).unwrap_or_else(|| filename_from_url(&url)), total_bytes: total, supports_range, etag: headers.get(ETAG).and_then(|value| value.to_str().ok()).map(String::from), last_modified: headers.get(LAST_MODIFIED).and_then(|value| value.to_str().ok()).map(String::from) })
}

#[tauri::command]
fn list_tasks(state: State<'_, AppState>) -> Result<Vec<DownloadTask>, String> {
    let mut store = state.store.lock().map_err(|_| "任务数据锁定失败".to_string())?;
    let mut changed = false;
    for task in &mut store.tasks {
        if task.segments.is_empty() && task.status != "completed" {
            if task.connection_mode.as_deref() == Some("auto") {
                let recommended = auto_connections(task.total_bytes, task.supports_range == Some(true));
                if recommended != task.connections {
                    task.connections = recommended;
                }
            }
            if task.supports_range == Some(true) && task.total_bytes.unwrap_or(0) > 0 {
                task.segments = build_segments(task.total_bytes.unwrap(), task.connections);
                reconcile_temp_progress(task);
                changed = true;
            }
        }
    }
    if changed {
        persist_locked(&store, &state.data_dir)?;
    }
    Ok(store.tasks.clone())
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> Result<Settings, String> {
    let mut store = state.store.lock().map_err(|_| "任务数据锁定失败".to_string())?;
    if store.settings.default_download_dir.trim().is_empty() {
        store.settings.default_download_dir = default_download_dir();
        persist_locked(&store, &state.data_dir)?;
    }
    Ok(store.settings.clone())
}

#[tauri::command]
fn save_settings(state: State<'_, AppState>, settings: Settings) -> Result<Settings, String> {
    let mut store = state.store.lock().map_err(|_| "任务数据锁定失败".to_string())?;
    let mut next = settings;
    if next.default_download_dir.trim().is_empty() {
        next.default_download_dir = default_download_dir();
    }
    // 0 保留为“自动”，手动设置时限制在 1～32 个连接。
    next.default_connections = next.default_connections.clamp(0, 32);
    next.max_active_tasks = next.max_active_tasks.clamp(1, 8);
    next.timeout_seconds = next.timeout_seconds.clamp(5, 3600);
    store.settings = next.clone();
    persist_locked(&store, &state.data_dir)?;
    Ok(next)
}

fn auto_connections(total_bytes: Option<u64>, supports_range: bool) -> u32 {
    if !supports_range {
        return 1;
    }
    match total_bytes {
        Some(size) if size < 32 * 1024 * 1024 => 1,
        Some(size) if size < 128 * 1024 * 1024 => 2,
        Some(size) if size < 512 * 1024 * 1024 => 4,
        Some(_) => 8,
        // HEAD 或 Range 探测没有返回文件大小时，使用单连接，避免误判服务器能力。
        None => 1,
    }
}

fn initial_connections(target: u32, automatic: bool) -> u32 {
    if automatic { target.clamp(1, 2) } else { target.clamp(1, 32) }
}

fn resolved_save_dir(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() { default_download_dir() } else { trimmed.to_string() }
}

#[tauri::command]
fn create_task(state: State<'_, AppState>, url: String, file_name: String, save_dir: String, connections: u32, metadata: UrlInfo, conflict: String) -> Result<DownloadTask, String> {
    let parsed = Url::parse(&url).map_err(|_| "下载地址格式不正确".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") { return Err("仅支持 HTTP 和 HTTPS 下载地址".into()); }
    let save_dir = resolved_save_dir(&save_dir);
    let id = Uuid::new_v4().to_string();
    let mut clean_name = sanitize_filename(&file_name);
    let target = Path::new(&save_dir).join(&clean_name);
    if target.exists() {
        match conflict.as_str() {
            "cancel" => return Err("目标目录中已存在同名文件，任务已取消。".into()),
            "rename" => {
                let path = Path::new(&clean_name);
                let stem = path.file_stem().and_then(|value| value.to_str()).unwrap_or("download");
                let extension = path.extension().and_then(|value| value.to_str()).map(|value| format!(".{value}")).unwrap_or_default();
                for index in 1..10000 {
                    let candidate = format!("{stem} ({index}){extension}");
                    if !Path::new(&save_dir).join(&candidate).exists() { clean_name = candidate; break; }
                }
            }
            _ => {}
        }
    }
    let temp_dir = state.data_dir.join("temp").join(&id);
    fs::create_dir_all(&temp_dir).map_err(|error| format!("无法创建临时目录：{error}"))?;
    let now = Utc::now().to_rfc3339();
    let total_bytes = positive_size(metadata.total_bytes);
    let selected_connections = if connections == 0 { auto_connections(total_bytes, metadata.supports_range) } else { connections.clamp(1, 32) };
    let task = DownloadTask { id, url, file_name: clean_name, save_dir, temp_dir: temp_dir.to_string_lossy().to_string(), status: "waiting".into(), total_bytes, downloaded_bytes: 0, speed_bps: 0, eta_seconds: None, connections: selected_connections, connection_mode: Some(if connections == 0 { "auto".into() } else { "manual".into() }), supports_range: Some(metadata.supports_range), etag: metadata.etag, last_modified: metadata.last_modified, error: None, created_at: now.clone(), updated_at: now, segments: Vec::new() };
    let mut store = state.store.lock().map_err(|_| "任务数据锁定失败".to_string())?;
    store.tasks.push(task.clone());
    persist_locked(&store, &state.data_dir)?;
    Ok(task)
}

fn build_segments(total: u64, connections: u32) -> Vec<SegmentState> {
    let count = connections.max(1).min(32).min(total.max(1).min(32) as u32);
    let each = total / count as u64;
    (0..count).map(|index| {
        let start = index as u64 * each;
        let end = if index == count - 1 { total - 1 } else { start + each - 1 };
        SegmentState { index, start, end, downloaded: 0, completed: false, status: default_segment_status() }
    }).collect()
}

fn mark_incomplete_segments(segments: &mut [SegmentState], status: &str) {
    for segment in segments {
        if !segment.completed { segment.status = status.into(); }
    }
}

fn task_path(task: &DownloadTask) -> PathBuf { Path::new(&task.save_dir).join(sanitize_filename(&task.file_name)) }

#[tauri::command]
async fn start_task(app: AppHandle, state: State<'_, AppState>, task_id: String) -> Result<DownloadTask, String> {
    let task = find_task(&state, &task_id)?;
    if task.status == "completed" { return Ok(task); }
    let updated: DownloadTask;
    {
        let mut running = state.running.lock().map_err(|_| "下载控制锁定失败".to_string())?;
        if running.contains_key(&task_id) { return Ok(task); }
        let max_active = state.store.lock().map_err(|_| "任务数据锁定失败".to_string())?.settings.max_active_tasks as usize;
        if running.len() >= max_active { return Err(format!("已达到同时下载任务上限（{} 个），请等待其他任务完成。", max_active)); }
        // 先持久化“下载中”，避免后台线程启动后界面仍被旧的“等待中”状态覆盖。
        updated = update_task(&state, &task_id, |task| {
            task.status = "downloading".into();
            task.error = None;
            if task.supports_range == Some(true) && task.total_bytes.unwrap_or(0) > 0 && task.segments.is_empty() {
                task.segments = build_segments(task.total_bytes.unwrap(), task.connections);
            }
        })?;
        emit_task(&app, &updated);
        let control = Arc::new(DownloadControl::new());
        running.insert(task_id.clone(), control.clone());
        let state_ref = Arc::new(AppState { store: Arc::clone(&state.store), running: Arc::clone(&state.running), data_dir: state.data_dir.clone() });
        let task_id_clone = task_id.clone();
        let worker_app = app.clone();
        tauri::async_runtime::spawn(async move {
            let outcome = download_task(worker_app.clone(), Arc::clone(&state_ref), task_id_clone.clone(), Arc::clone(&control)).await;
            let status_update = match outcome {
                Ok(()) => update_task(&state_ref, &task_id_clone, |task| { task.status = "completed".into(); task.speed_bps = 0; task.eta_seconds = Some(0); task.error = None; }),
                Err(WorkerStop::Paused) => update_task(&state_ref, &task_id_clone, |task| {
                    task.status = "paused".into();
                    task.speed_bps = 0;
                    mark_incomplete_segments(&mut task.segments, "paused");
                }),
                Err(WorkerStop::Cancelled) => update_task(&state_ref, &task_id_clone, |task| {
                    task.status = "cancelled".into();
                    task.speed_bps = 0;
                    mark_incomplete_segments(&mut task.segments, "cancelled");
                }),
                Err(WorkerStop::Failed(error)) => update_task(&state_ref, &task_id_clone, |task| {
                    task.status = "failed".into();
                    task.speed_bps = 0;
                    task.error = Some(error);
                    mark_incomplete_segments(&mut task.segments, "failed");
                }),
            };
            if let Ok(task) = status_update { emit_task(&worker_app, &task); }
            if let Ok(mut running) = state_ref.running.lock() {
                let is_current = running.get(&task_id_clone).map(|current| Arc::ptr_eq(current, &control)).unwrap_or(false);
                if is_current { running.remove(&task_id_clone); }
            }
            control.finished.store(true, Ordering::SeqCst);
            control.finished_notify.notify_waiters();
        });
    }
    // 下载连接在后台建立，命令立即返回，避免被最慢的分段连接阻塞界面。
    Ok(updated)
}

#[tauri::command]
fn pause_task(app: AppHandle, state: State<'_, AppState>, task_id: String) -> Result<DownloadTask, String> {
    let control = state.running.lock().map_err(|_| "下载控制锁定失败".to_string())?.get(&task_id).cloned();
    if let Some(control) = control {
        control.paused.store(true, Ordering::SeqCst);
        control.wake.notify_waiters();
        let task = update_task(&state, &task_id, |task| {
            task.status = "paused".into();
            task.speed_bps = 0;
        })?;
        emit_task(&app, &task);
        Ok(task)
    } else {
        let task = update_task(&state, &task_id, |task| task.status = "paused".into())?;
        emit_task(&app, &task);
        Ok(task)
    }
}

#[tauri::command]
async fn resume_task(app: AppHandle, state: State<'_, AppState>, task_id: String) -> Result<DownloadTask, String> {
    let previous = state.running.lock().map_err(|_| "下载控制锁定失败".to_string())?.get(&task_id).cloned();
    if let Some(control) = previous {
        control.paused.store(true, Ordering::SeqCst);
        control.wake.notify_waiters();
        tokio::time::timeout(Duration::from_secs(10), control.wait_finished()).await
            .map_err(|_| "正在结束旧的下载连接，请稍后再试。".to_string())?;
    }
    start_task(app, state, task_id).await
}

#[tauri::command]
async fn cancel_task(app: AppHandle, state: State<'_, AppState>, task_id: String, delete_temp: bool) -> Result<(), String> {
    if let Some(control) = state.running.lock().map_err(|_| "下载控制锁定失败".to_string())?.get(&task_id) {
        control.delete_temp.store(delete_temp, Ordering::SeqCst);
        control.cancelled.store(true, Ordering::SeqCst);
        control.wake.notify_waiters();
    }
    else { let task = update_task(&state, &task_id, |task| task.status = "cancelled".into())?; if delete_temp { let _ = fs::remove_dir_all(&task.temp_dir); } emit_task(&app, &task); }
    Ok(())
}

#[tauri::command]
fn delete_task(state: State<'_, AppState>, task_id: String, delete_temp: bool) -> Result<(), String> {
    let task = find_task(&state, &task_id)?;
    if let Some(control) = state.running.lock().map_err(|_| "下载控制锁定失败".to_string())?.get(&task_id) {
        control.delete_temp.store(delete_temp, Ordering::SeqCst);
        control.cancelled.store(true, Ordering::SeqCst);
        control.wake.notify_waiters();
    }
    let mut store = state.store.lock().map_err(|_| "任务数据锁定失败".to_string())?;
    store.tasks.retain(|current| current.id != task_id);
    persist_locked(&store, &state.data_dir)?;
    if delete_temp { let _ = fs::remove_dir_all(&task.temp_dir); }
    Ok(())
}

#[tauri::command]
async fn choose_directory(initial_path: Option<String>) -> Result<Option<String>, String> {
    let dialog = rfd::FileDialog::new();
    let dialog = if let Some(path) = initial_path.filter(|path| !path.is_empty()) { dialog.set_directory(path) } else { dialog };
    Ok(dialog.pick_folder().map(|path| path.to_string_lossy().to_string()))
}

#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    if !Path::new(&path).exists() { return Err("目标目录不存在".into()); }
    #[cfg(target_os = "windows")]
    { std::process::Command::new("explorer.exe").arg(path).spawn().map_err(|error| format!("无法打开文件夹：{error}"))?; }
    Ok(())
}

#[tauri::command]
fn open_file(path: String) -> Result<(), String> {
    if !Path::new(&path).exists() { return Err("文件不存在或尚未下载完成".into()); }
    #[cfg(target_os = "windows")]
    { std::process::Command::new("explorer.exe").arg(path).spawn().map_err(|error| format!("无法打开文件：{error}"))?; }
    Ok(())
}

async fn download_task(
    app: AppHandle,
    state: Arc<AppState>,
    task_id: String,
    control: Arc<DownloadControl>,
) -> Result<(), WorkerStop> {
    let mut task = find_task(&state, &task_id).map_err(WorkerStop::Failed)?;
    // 兼容旧版本：旧任务没有记录连接来源，8 连接是旧版“自动”策略的默认结果。
    // 仅在任务尚未生成分段时迁移，手动设置的新任务不会被改动。
    let should_refresh_auto_connections = task.segments.is_empty()
        && (task.connection_mode.as_deref() == Some("auto")
            || (task.connection_mode.is_none() && task.connections == 8));
    if should_refresh_auto_connections {
        let recommended = auto_connections(task.total_bytes, task.supports_range == Some(true));
        if recommended != task.connections {
            task.connections = recommended;
            task.connection_mode = Some("auto".into());
            let migrated = update_task(&state, &task_id, |current| {
                current.connections = recommended;
                current.connection_mode = Some("auto".into());
            }).map_err(WorkerStop::Failed)?;
            emit_task(&app, &migrated);
            task = migrated;
        }
    }
    fs::create_dir_all(&task.save_dir).map_err(|error| WorkerStop::Failed(format!("无法创建保存目录：{error}")))?;
    fs::create_dir_all(&task.temp_dir).map_err(|error| WorkerStop::Failed(format!("无法创建临时目录：{error}")))?;
    if task.supports_range == Some(true) && task.total_bytes.unwrap_or(0) > 0 && task.segments.is_empty() {
        task.segments = build_segments(task.total_bytes.unwrap(), task.connections);
    }
    reconcile_temp_progress(&mut task);
    let reconciled = update_task(&state, &task_id, |current| {
        current.downloaded_bytes = task.downloaded_bytes;
        current.segments = task.segments.clone();
    }).map_err(WorkerStop::Failed)?;
    task = reconciled;
    emit_task(&app, &task);
    let settings = state.store.lock().map_err(|_| WorkerStop::Failed("任务数据锁定失败".into())).map(|store| store.settings.clone())?;
    let mut client_builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(8))
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(settings.timeout_seconds.clamp(5, 3600)))
        .user_agent("HaHaen-IDM/0.1");
    if task.supports_range == Some(true) && task.total_bytes.unwrap_or(0) > 0 {
        // 分段下载必须使用独立的 HTTP/1.1 连接，避免 HTTP/2 服务端把多个 Range 流串行化。
        client_builder = client_builder.http1_only().pool_max_idle_per_host(32);
    }
    let client = client_builder.build()
        .map_err(|error| WorkerStop::Failed(format!("网络客户端初始化失败：{error}")))?;
    if task.supports_range == Some(true) && task.total_bytes.unwrap_or(0) > 0 {
        let tracker = Arc::new(ProgressTracker { last_bytes: AtomicU64::new(task.downloaded_bytes), last_at: Mutex::new(Instant::now()) });

        let mut handles = FuturesUnordered::new();
        let mut pending_segments: Vec<_> = task.segments.clone().into_iter().filter(|segment| !segment.completed).collect();
        let automatic = task.connection_mode.as_deref() == Some("auto");
        let target_connections = task.connections.clamp(1, 32);
        let mut active_limit = initial_connections(target_connections, automatic);
        let mut ramp = tokio::time::interval(Duration::from_secs(2));
        let mut first_error = None;
        // interval 的第一次 tick 立即返回，先跳过它，避免任务刚启动就扩容。
        ramp.tick().await;

        loop {
            while handles.len() < active_limit as usize {
                let Some(segment) = pending_segments.pop() else { break; };
                handles.push(tauri::async_runtime::spawn(download_segment(
                    client.clone(),
                    app.clone(),
                    Arc::clone(&state),
                    task_id.clone(),
                    segment,
                    Arc::clone(&control),
                    Arc::clone(&tracker),
                )));
            }
            if handles.is_empty() { break; }

            if automatic && active_limit < target_connections {
                match select(handles.next().boxed(), ramp.tick().boxed()).await {
                    Either::Left((result, _)) => match result {
                        Some(Ok(Ok(()))) => {}
                        Some(Ok(Err(error))) if first_error.is_none() => first_error = Some(error),
                        Some(Ok(Err(_))) => {}
                        Some(Err(error)) if first_error.is_none() => first_error = Some(WorkerStop::Failed(format!("分段任务异常：{error}"))),
                        Some(Err(_)) => {}
                        None => break,
                    },
                    Either::Right((_, _)) => {
                        active_limit = (active_limit + 2).min(target_connections);
                        continue;
                    }
                }
            } else {
                match handles.next().await {
                    Some(Ok(Ok(()))) => {}
                    Some(Ok(Err(error))) if first_error.is_none() => first_error = Some(error),
                    Some(Ok(Err(_))) => {}
                    Some(Err(error)) if first_error.is_none() => first_error = Some(WorkerStop::Failed(format!("分段任务异常：{error}"))),
                    Some(Err(_)) => {}
                    None => break,
                }
            }
            if first_error.is_some() {
                control.cancelled.store(true, Ordering::SeqCst);
                control.wake.notify_waiters();
                while handles.next().await.is_some() {}
                break;
            }
        }

        if let Some(error) = first_error { return Err(error); }
        merge_segments(&state, &app, &task_id).await?;
    } else {
        download_single(client, app.clone(), Arc::clone(&state), task_id.clone(), Arc::clone(&control)).await?;
    }
    Ok(())
}

fn reconcile_temp_progress(task: &mut DownloadTask) {
    if task.supports_range == Some(true) && task.total_bytes.unwrap_or(0) > 0 && !task.segments.is_empty() {
        for segment in &mut task.segments {
            let expected = segment.end.saturating_sub(segment.start).saturating_add(1);
            let path = Path::new(&task.temp_dir).join(format!("segment_{:03}.part", segment.index));
            segment.downloaded = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0).min(expected);
            segment.completed = segment.downloaded >= expected;
            segment.status = if segment.completed { "completed".into() } else { "waiting".into() };
        }
        task.downloaded_bytes = task.segments.iter().map(|segment| segment.downloaded).sum();
    } else {
        let path = Path::new(&task.temp_dir).join("single.part");
        let maximum = task.total_bytes.unwrap_or(u64::MAX);
        task.downloaded_bytes = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0).min(maximum);
    }
}

async fn download_segment(
    client: reqwest::Client,
    app: AppHandle,
    state: Arc<AppState>,
    task_id: String,
    segment: SegmentState,
    control: Arc<DownloadControl>,
    tracker: Arc<ProgressTracker>,
) -> Result<(), WorkerStop> {
    download_segment_inner(client, app, state, task_id, segment, control, tracker).await
}

async fn download_segment_inner(
    client: reqwest::Client,
    app: AppHandle,
    state: Arc<AppState>,
    task_id: String,
    segment: SegmentState,
    control: Arc<DownloadControl>,
    tracker: Arc<ProgressTracker>,
) -> Result<(), WorkerStop> {
    let task = find_task(&state, &task_id).map_err(WorkerStop::Failed)?;
    let segment_path = Path::new(&task.temp_dir).join(format!("segment_{:03}.part", segment.index));
    let expected = segment.end - segment.start + 1;
    let offset = fs::metadata(&segment_path).map(|meta| meta.len()).unwrap_or(0).min(expected);
    if offset >= expected {
        let _ = update_segment(&state, &app, &task_id, segment.index, expected, true, "completed", &tracker);
        return Ok(());
    }
    if offset != segment.downloaded { update_segment(&state, &app, &task_id, segment.index, offset, false, "waiting", &tracker).map_err(WorkerStop::Failed)?; }
    let range_start = segment.start + offset;
    let (retry_count, retry_interval) = state.store.lock().map(|store| (store.settings.retry_count, store.settings.retry_interval_seconds)).map_err(|_| WorkerStop::Failed("任务数据锁定失败".into()))?;
    let mut response = None;
    let mut last_error = String::from("未知网络错误");
    for attempt in 0..=retry_count {
        match client.get(&task.url)
            .header(RANGE, format!("bytes={range_start}-{}", segment.end))
            .header(CONNECTION, "close")
            .send().await {
            Ok(value) if value.status().as_u16() == 206 => {
                let valid_range = value.headers().get(CONTENT_RANGE)
                    .and_then(|header| header.to_str().ok())
                    .map(|value| content_range_matches(value, range_start, segment.end))
                    .unwrap_or(false);
                if valid_range {
                    response = Some(value);
                    break;
                }
                last_error = format!("服务器返回的分段范围无效（应为 bytes {range_start}-{}）", segment.end);
                break;
            }
            Ok(value) => {
                last_error = response_error(value.status());
                if !(value.status().as_u16() == 429 || value.status().is_server_error()) { break; }
            }
            Err(error) => { last_error = error.to_string(); }
        }
        if attempt < retry_count { sleep(Duration::from_secs(retry_interval.max(1))).await; }
    }
    let response = response.ok_or_else(|| WorkerStop::Failed(format!("分段 {} 连接失败：{}", segment.index + 1, last_error)))?;
    let mut file = OpenOptions::new().create(true).append(true).open(&segment_path).map_err(|error| WorkerStop::Failed(format!("无法写入临时分段：{error}")))?;
    update_segment(&state, &app, &task_id, segment.index, offset, false, "downloading", &tracker).map_err(WorkerStop::Failed)?;
    let mut downloaded = offset;
    let mut response = response;
    loop {
        if control.cancelled.load(Ordering::SeqCst) {
            if control.delete_temp.load(Ordering::SeqCst) { let _ = fs::remove_dir_all(&task.temp_dir); }
            let _ = update_segment(&state, &app, &task_id, segment.index, downloaded, false, "cancelled", &tracker);
            return Err(WorkerStop::Cancelled);
        }
        if control.paused.load(Ordering::SeqCst) {
            let _ = update_segment(&state, &app, &task_id, segment.index, downloaded, false, "paused", &tracker);
            return Err(WorkerStop::Paused);
        }
        let next_chunk = match select(response.chunk().boxed(), control.wake.notified().boxed()).await {
            Either::Left((chunk, _)) => chunk.map_err(|error| WorkerStop::Failed(format!("下载中断：{error}")))?,
            Either::Right((_, _)) => continue,
        };
        let Some(chunk) = next_chunk else { break; };
        if control.cancelled.load(Ordering::SeqCst) { if control.delete_temp.load(Ordering::SeqCst) { let _ = fs::remove_dir_all(&task.temp_dir); } let _ = update_segment(&state, &app, &task_id, segment.index, downloaded, false, "cancelled", &tracker); return Err(WorkerStop::Cancelled); }
        if control.paused.load(Ordering::SeqCst) { let _ = update_segment(&state, &app, &task_id, segment.index, downloaded, false, "paused", &tracker); return Err(WorkerStop::Paused); }
        file.write_all(&chunk).map_err(|error| WorkerStop::Failed(format!("写入分段失败：{error}")))?;
        downloaded += chunk.len() as u64;
        let completed = downloaded >= expected;
        update_segment(&state, &app, &task_id, segment.index, downloaded.min(expected), completed, if completed { "completed" } else { "downloading" }, &tracker).map_err(WorkerStop::Failed)?;
    }
    if downloaded < expected { return Err(WorkerStop::Failed(format!("分段 {} 内容不完整，请重试。", segment.index + 1))); }
    Ok(())
}

fn update_segment(state: &AppState, app: &AppHandle, task_id: &str, index: u32, downloaded: u64, completed: bool, status: &str, tracker: &ProgressTracker) -> Result<(), String> {
    let mut store = state.store.lock().map_err(|_| "任务数据锁定失败".to_string())?;
    let task = store.tasks.iter_mut().find(|task| task.id == task_id).ok_or_else(|| "找不到下载任务".to_string())?;
    if let Some(segment) = task.segments.iter_mut().find(|segment| segment.index == index) { segment.downloaded = downloaded; segment.completed = completed; segment.status = status.into(); }
    task.downloaded_bytes = task.segments.iter().map(|segment| segment.downloaded).sum();
    let elapsed = tracker.last_at.lock().ok().and_then(|mut last| {
        let elapsed = last.elapsed();
        if elapsed >= Duration::from_millis(350) { *last = Instant::now(); Some(elapsed) } else { None }
    });
    let should_emit = elapsed.is_some() || completed;
    if should_emit {
        let elapsed = elapsed.map(|value| value.as_secs_f64().max(0.001)).unwrap_or(0.001);
        let current = task.downloaded_bytes;
        let previous = tracker.last_bytes.swap(current, Ordering::SeqCst);
        task.speed_bps = ((current.saturating_sub(previous)) as f64 / elapsed) as u64;
        task.eta_seconds = task.total_bytes.and_then(|total| task.speed_bps.checked_div(1).filter(|speed| *speed > 0).map(|speed| total.saturating_sub(current) / speed));
        task.updated_at = Utc::now().to_rfc3339();
        let snapshot = task.clone();
        persist_locked(&store, &state.data_dir)?;
        emit_task(app, &snapshot);
    }
    Ok(())
}

async fn merge_segments(state: &AppState, app: &AppHandle, task_id: &str) -> Result<(), WorkerStop> {
    let task = update_task(state, task_id, |task| { task.status = "merging".into(); task.speed_bps = 0; }).map_err(WorkerStop::Failed)?;
    emit_task(app, &task);
    let final_path = task_path(&task);
    let mut output = File::create(&final_path).map_err(|error| WorkerStop::Failed(format!("无法创建最终文件：{error}")))?;
    for segment in &task.segments {
        let path = Path::new(&task.temp_dir).join(format!("segment_{:03}.part", segment.index));
        let mut input = File::open(&path).map_err(|error| WorkerStop::Failed(format!("无法读取分段文件：{error}")))?;
        std::io::copy(&mut input, &mut output).map_err(|error| WorkerStop::Failed(format!("合并文件失败：{error}")))?;
    }
    output.flush().map_err(|error| WorkerStop::Failed(format!("写入最终文件失败：{error}")))?;
    let actual = fs::metadata(&final_path).map_err(|error| WorkerStop::Failed(format!("无法校验最终文件：{error}")))?.len();
    if task.total_bytes != Some(actual) { return Err(WorkerStop::Failed(format!("文件校验失败：期望 {}，实际 {}。", task.total_bytes.map(|value| value.to_string()).unwrap_or_else(|| "未知".into()), actual))); }
    update_task(state, task_id, |task| { task.downloaded_bytes = actual; task.status = "verifying".into(); }).map_err(WorkerStop::Failed).map(|updated| emit_task(app, &updated))?;
    let _ = fs::remove_dir_all(&task.temp_dir);
    Ok(())
}

async fn download_single(client: reqwest::Client, app: AppHandle, state: Arc<AppState>, task_id: String, control: Arc<DownloadControl>) -> Result<(), WorkerStop> {
    let task = find_task(&state, &task_id).map_err(WorkerStop::Failed)?;
    let path = Path::new(&task.temp_dir).join("single.part");
    let existing = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    let mut request = client.get(&task.url);
    if existing > 0 && task.supports_range == Some(true) { request = request.header(RANGE, format!("bytes={existing}-")); }
    let settings = state.store.lock().map(|store| (store.settings.retry_count, store.settings.retry_interval_seconds)).map_err(|_| WorkerStop::Failed("任务数据锁定失败".into()))?;
    let mut response = None;
    let mut last_error = String::from("未知网络错误");
    for attempt in 0..=settings.0 {
        match request.try_clone().ok_or_else(|| WorkerStop::Failed("无法创建下载请求".into()))?.send().await {
            Ok(value) if value.status().is_success() || value.status().as_u16() == 206 => { response = Some(value); break; }
            Ok(value) => {
                last_error = response_error(value.status());
                if !(value.status().as_u16() == 429 || value.status().is_server_error()) { break; }
            }
            Err(error) => { last_error = error.to_string(); }
        }
        if attempt < settings.0 { sleep(Duration::from_secs(settings.1.max(1))).await; }
    }
    let response = response.ok_or_else(|| WorkerStop::Failed(format!("下载连接失败：{last_error}")))?;
    let resumed = existing > 0 && response.status().as_u16() == 206;
    if !response.status().is_success() && response.status().as_u16() != 206 { return Err(WorkerStop::Failed(response_error(response.status()))); }
    let response_total = response.headers().get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit('/').next())
        .and_then(|value| value.parse::<u64>().ok())
        .and_then(|value| positive_size(Some(value)))
        .or_else(|| positive_size(response.content_length()).map(|length| if resumed { existing.saturating_add(length) } else { length }));
    let mut file_options = OpenOptions::new(); file_options.create(true).write(true);
    if resumed { file_options.append(true); } else { file_options.truncate(true); }
    let mut file = file_options.open(&path).map_err(|error| WorkerStop::Failed(format!("无法写入临时文件：{error}")))?;
    let mut downloaded = if resumed { existing } else { 0 };
    let initial = update_task(&state, &task_id, |current| {
        current.downloaded_bytes = downloaded;
        if current.total_bytes.unwrap_or(0) == 0 { current.total_bytes = response_total; }
    }).map_err(WorkerStop::Failed)?;
    emit_task(&app, &initial);
    let started_at = Instant::now();
    let mut response = response;
    loop {
        if control.cancelled.load(Ordering::SeqCst) {
            if control.delete_temp.load(Ordering::SeqCst) { let _ = fs::remove_dir_all(&task.temp_dir); }
            return Err(WorkerStop::Cancelled);
        }
        if control.paused.load(Ordering::SeqCst) { return Err(WorkerStop::Paused); }
        let next_chunk = match select(response.chunk().boxed(), control.wake.notified().boxed()).await {
            Either::Left((chunk, _)) => chunk.map_err(|error| WorkerStop::Failed(format!("下载中断：{error}")))?,
            Either::Right((_, _)) => continue,
        };
        let Some(chunk) = next_chunk else { break; };
        if control.cancelled.load(Ordering::SeqCst) { if control.delete_temp.load(Ordering::SeqCst) { let _ = fs::remove_dir_all(&task.temp_dir); } return Err(WorkerStop::Cancelled); }
        if control.paused.load(Ordering::SeqCst) { return Err(WorkerStop::Paused); }
        file.write_all(&chunk).map_err(|error| WorkerStop::Failed(format!("写入文件失败：{error}")))?;
        downloaded += chunk.len() as u64;
        let speed = (downloaded as f64 / started_at.elapsed().as_secs_f64().max(0.001)) as u64;
        let updated = update_task(&state, &task_id, |task| { task.downloaded_bytes = downloaded; task.speed_bps = speed; task.eta_seconds = task.total_bytes.and_then(|total| if speed > 0 { Some(total.saturating_sub(downloaded) / speed) } else { None }); }).map_err(WorkerStop::Failed)?;
        emit_task(&app, &updated);
    }
    let final_path = task_path(&task);
    fs::copy(&path, &final_path).map_err(|error| WorkerStop::Failed(format!("保存最终文件失败：{error}")))?;
    let actual = fs::metadata(&final_path).map_err(|error| WorkerStop::Failed(format!("无法校验文件：{error}")))?.len();
    let expected_total = task.total_bytes.filter(|value| *value > 0).or(response_total);
    if expected_total.is_some() && expected_total != Some(actual) { return Err(WorkerStop::Failed("文件大小校验失败，文件可能已被服务器更换。".into())); }
    update_task(&state, &task_id, |task| { task.downloaded_bytes = actual; if task.total_bytes.unwrap_or(0) == 0 { task.total_bytes = Some(actual); } task.status = "verifying".into(); }).map_err(WorkerStop::Failed).map(|updated| emit_task(&app, &updated))?;
    let _ = fs::remove_dir_all(&task.temp_dir);
    Ok(())
}

fn main() {
    let data_dir = portable_data_dir();
    let _ = fs::create_dir_all(data_dir.join("temp"));
    let store = load_store(&data_dir);
    tauri::Builder::default()
        .setup(move |app| {
            app.manage(AppState { store: Arc::new(Mutex::new(store)), running: Arc::new(Mutex::new(HashMap::new())), data_dir: data_dir.clone() });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![inspect_url, list_tasks, get_settings, save_settings, create_task, start_task, pause_task, resume_task, cancel_task, delete_task, choose_directory, open_folder, open_file])
        .run(tauri::generate_context!())
        .expect("HaHaen-IDM 启动失败");
}

#[cfg(test)]
mod tests {
    use super::{auto_connections, build_segments, default_download_dir, initial_connections, mark_incomplete_segments, resolved_save_dir, sanitize_filename};

    #[test]
    fn default_download_dir_is_resolved() {
        assert!(!default_download_dir().trim().is_empty());
    }

    #[test]
    fn empty_save_dir_uses_system_download_dir() {
        assert_eq!(resolved_save_dir("  "), default_download_dir());
        assert_eq!(resolved_save_dir("D:\\Files"), "D:\\Files");
    }

    #[test]
    fn filename_is_safe_for_windows() {
        let safe = sanitize_filename("..\\secret:?*.zip");
        assert!(!safe.chars().any(|character| "\\:?*".contains(character)));
        assert!(!safe.starts_with('.'));
        assert_eq!(sanitize_filename("..."), "download.bin");
    }

    #[test]
    fn segments_cover_file_without_gaps() {
        let segments = build_segments(100, 8);
        assert_eq!(segments.len(), 8);
        assert_eq!(segments.first().unwrap().start, 0);
        assert_eq!(segments.last().unwrap().end, 99);
        for pair in segments.windows(2) { assert_eq!(pair[0].end + 1, pair[1].start); }
    }

    #[test]
    fn automatic_connections_are_not_fixed_at_eight() {
        assert_eq!(auto_connections(Some(16_u64 * 1024 * 1024), true), 1);
        assert_eq!(auto_connections(Some(64_u64 * 1024 * 1024), true), 2);
        assert_eq!(auto_connections(Some(768_u64 * 1024 * 1024), true), 8);
        assert_eq!(auto_connections(Some(1536_u64 * 1024 * 1024), true), 8);
        assert_eq!(auto_connections(None, true), 1);
        assert_eq!(auto_connections(Some(1536_u64 * 1024 * 1024), false), 1);
    }

    #[test]
    fn automatic_connections_ramp_from_two() {
        assert_eq!(initial_connections(1, true), 1);
        assert_eq!(initial_connections(8, true), 2);
        assert_eq!(initial_connections(32, false), 32);
    }

    #[test]
    fn content_range_must_match_requested_segment() {
        assert!(super::content_range_matches("bytes 100-199/1000", 100, 199));
        assert!(!super::content_range_matches("bytes 0-199/1000", 100, 199));
        assert!(!super::content_range_matches("bytes 100-199/*", 100, 199));
    }

    #[test]
    fn startup_status_only_changes_incomplete_segments() {
        let mut segments = build_segments(100, 2);
        segments[0].completed = true;
        segments[0].status = "completed".into();

        mark_incomplete_segments(&mut segments, "downloading");

        assert_eq!(segments[0].status, "completed");
        assert_eq!(segments[1].status, "downloading");
    }
}
