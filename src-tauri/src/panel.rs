use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Size, State};
use tauri_plugin_global_shortcut::GlobalShortcutExt;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::SetWindowRgn;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
};

use crate::paste;
use crate::state::{self, AppState};

static ESCAPE_WANTED: AtomicBool = AtomicBool::new(false);
static GUIDE_OPEN: AtomicBool = AtomicBool::new(false);
static VIEWER_OPEN: AtomicBool = AtomicBool::new(false);
static SETTINGS_OPEN: AtomicBool = AtomicBool::new(false);
static SEARCH_NONEMPTY: AtomicBool = AtomicBool::new(false);

#[tauri::command]
pub fn set_guide_open(open: bool) {
    GUIDE_OPEN.store(open, Ordering::SeqCst);
}

/// 首次引导层打开时，Esc 先关闭引导层，不直接隐藏整个窗口。
pub fn close_guide_if_open(app: &AppHandle) -> bool {
    if !GUIDE_OPEN.swap(false, Ordering::SeqCst) {
        return false;
    }
    let _ = app.emit("close-guide", ());
    true
}

pub fn set_viewer_open(open: bool) {
    VIEWER_OPEN.store(open, Ordering::SeqCst);
}

#[tauri::command]
pub fn set_settings_open(open: bool) {
    SETTINGS_OPEN.store(open, Ordering::SeqCst);
}

/// 设置页打开时，Esc 先返回历史页，不直接隐藏整个窗口。
pub fn close_settings_if_open(app: &AppHandle) -> bool {
    if !SETTINGS_OPEN.swap(false, Ordering::SeqCst) {
        return false;
    }
    let _ = app.emit("close-settings", ());
    true
}

#[tauri::command]
pub fn set_search_nonempty(value: bool) {
    SEARCH_NONEMPTY.store(value, Ordering::SeqCst);
}

/// 搜索框有内容时，Esc 先清空搜索词，不收起窗口。
pub fn clear_search_if_nonempty(app: &AppHandle) -> bool {
    if !SEARCH_NONEMPTY.swap(false, Ordering::SeqCst) {
        return false;
    }
    let _ = app.emit("clear-search", ());
    true
}

/// 图片查看层开着时，Esc 先关掉它，不收起窗口。
pub fn close_viewer_if_open(app: &AppHandle) -> bool {
    if !VIEWER_OPEN.swap(false, Ordering::SeqCst) {
        return false;
    }
    let _ = app.emit("close-image-viewer", ());
    true
}

static ESCAPE_WORKER: OnceLock<Arc<(Mutex<bool>, Condvar)>> = OnceLock::new();
static NUDGING: AtomicBool = AtomicBool::new(false);
static REFOCUS_ACTIVE: AtomicBool = AtomicBool::new(false);

struct FlagReset(&'static AtomicBool);

impl Drop for FlagReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// 面板可见时才占用 Esc。单后台线程合并同步，避免每次失焦/聚焦重复创建 OS 线程，也不阻塞主线程快捷键回调。
fn set_escape(app: &AppHandle, enabled: bool) {
    ESCAPE_WANTED.store(enabled, Ordering::SeqCst);
    if !crate::settings::shortcuts_available() {
        return;
    }
    let pair = ESCAPE_WORKER.get_or_init(|| {
        let pair = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_pair = Arc::clone(&pair);
        let app = app.clone();
        thread::spawn(move || loop {
            {
                let mut pending = worker_pair.0.lock().unwrap_or_else(|err| err.into_inner());
                while !*pending {
                    pending = worker_pair
                        .1
                        .wait(pending)
                        .unwrap_or_else(|err| err.into_inner());
                }
                *pending = false;
            }
            if !crate::settings::shortcuts_available() {
                continue;
            }
            let shortcuts = app.global_shortcut();
            let want = ESCAPE_WANTED.load(Ordering::SeqCst);
            let registered = shortcuts.is_registered("Escape");
            if want == registered {
                continue;
            }
            let result = if want {
                shortcuts.register("Escape")
            } else {
                shortcuts.unregister("Escape")
            };
            if let Err(err) = result {
                eprintln!("Esc 快捷键同步失败: {err}");
            }
        });
        pair
    });
    let mut pending = pair.0.lock().unwrap_or_else(|err| err.into_inner());
    *pending = true;
    pair.1.notify_one();
}

/// 窗口重新得到焦点（例如从任务栏还原）时重新占用 Esc。
pub fn release_escape(app: &AppHandle) { set_escape(app, false); }
pub fn hold_escape(app: &AppHandle) {
    set_escape(app, true);
}

pub fn capture_foreground(state: &Mutex<AppState>) {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 || pid == std::process::id() {
        return;
    }
    let class = window_class_name(hwnd);
    if is_shell_chrome_class(&class) {
        return;
    }
    if let Ok(mut guard) = state.lock() {
        guard.previous_hwnd = hwnd.0 as isize;
    }
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

/// 托盘或任务栏这类系统壳层窗口不是有效的粘贴目标，记录它们会覆盖用户刚才所在的应用。
fn is_shell_chrome_class(class: &str) -> bool {
    matches!(
        class,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Progman"
            | "WorkerW"
    )
}

fn is_capture_active(app: &AppHandle) -> bool {
    app.try_state::<Mutex<AppState>>()
        .and_then(|state| state.lock().ok().map(|guard| guard.capture_active))
        .unwrap_or(false)
}

pub fn toggle(app: &AppHandle) {
    if is_capture_active(app) {
        return;
    }
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.is_minimized().unwrap_or(false) {
        restore_minimized(app, &window);
        return;
    }
    if window.is_visible().unwrap_or(false) {
        hide(app);
        return;
    }
    show(app, &window);
}

/// 再次启动、托盘「打开」都走这里：已经显示就只聚焦，缩在任务栏里就还原，不会再藏起来。
pub fn open(app: &AppHandle) {
    if is_capture_active(app) {
        return;
    }
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.is_minimized().unwrap_or(false) {
        restore_minimized(app, &window);
        return;
    }
    if window.is_visible().unwrap_or(false) {
        focus_existing(app, &window);
        return;
    }
    show(app, &window);
}

/// 失焦隐藏只决定会不会收起、进不进任务栏。是否留在最前只看标题栏的固定按钮。
/// 重新打开自动隐藏时若正缩在任务栏，先收回托盘，避免任务栏按钮消失后窗口出不来。
pub fn apply_auto_hide(app: &AppHandle, auto_hide: bool) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if auto_hide && window.is_minimized().unwrap_or(false) {
        hide(app);
    }
    let pinned = app
        .try_state::<Mutex<AppState>>()
        .and_then(|state| state.lock().ok().map(|guard| guard.settings.pinned))
        .unwrap_or(false);
    let _ = window.set_always_on_top(pinned);
    let _ = window.set_skip_taskbar(auto_hide);
}

pub fn hide(app: &AppHandle) {
    let _ = close_viewer_if_open(app);
    let _ = close_settings_if_open(app);
    set_search_nonempty(false);
    hide_temporarily(app);
}

/// 为截图（常驻模式）或自动粘贴临时隐藏窗口：保留搜索框与设置页状态，恢复后 Esc 行为保持一致。
pub fn hide_temporarily(app: &AppHandle) {
    set_escape(app, false);
    if let Some(window) = app.get_webview_window("main") {
        save_visible_position(app, &window);
        let _ = window.hide();
    }
    crate::settings::abort_shortcut_capture(app);
}

fn save_visible_position(app: &AppHandle, window: &tauri::WebviewWindow) {
    if window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false) {
        if let Ok(pos) = window.outer_position() {
            crate::settings::save_window_position(app, pos.x, pos.y);
        }
    }
}

/// 粘贴没切到目标窗口时把面板叫回来。不绑定输入线程，也不重置搜索。
pub fn reveal_after_failed_paste(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if let Some(state) = app.try_state::<Mutex<AppState>>() {
        if let Ok(mut guard) = state.lock() {
            guard.extend_ignore_blur(Duration::from_millis(800));
        }
    }
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
    nudge_surface(&window);
    set_escape(app, true);
}

pub fn open_settings(app: &AppHandle) {
    if is_capture_active(app) {
        return;
    }
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.is_minimized().unwrap_or(false) {
        restore_minimized(app, &window);
    } else if !window.is_visible().unwrap_or(false) {
        present(app, &window, false);
    } else {
        focus_existing(app, &window);
    }
    SETTINGS_OPEN.store(true, Ordering::SeqCst);
    let _ = app.emit("open-settings", ());
}

fn show(app: &AppHandle, window: &tauri::WebviewWindow) {
    present(app, window, true);
}

/// 常驻窗口为了不进截图而临时藏起之后，在原位置显示。不挪到光标，也不重置搜索。
pub fn reveal_in_place(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.is_minimized().unwrap_or(false) {
        return;
    }
    if let Some(state) = app.try_state::<Mutex<AppState>>() {
        if let Ok(mut guard) = state.lock() {
            guard.extend_ignore_blur(Duration::from_millis(400));
        }
    }
    let _ = window.show();
    focus_window(&window);
    let _ = window.set_focus();
    nudge_surface(&window);
    set_escape(app, true);
}

fn restore_minimized(app: &AppHandle, window: &tauri::WebviewWindow) {
    arm_blur_grace(app);
    let _ = window.unminimize();
    let _ = window.show();
    focus_window(window);
    let _ = window.set_focus();
    nudge_surface(window);
    set_escape(app, true);
}

fn focus_existing(app: &AppHandle, window: &tauri::WebviewWindow) {
    arm_blur_grace(app);
    focus_window(window);
    let _ = window.set_focus();
    set_escape(app, true);
}

fn arm_blur_grace(app: &AppHandle) {
    if let Some(state) = app.try_state::<Mutex<AppState>>() {
        capture_foreground(&state);
        if let Ok(mut guard) = state.lock() {
            guard.extend_ignore_blur(Duration::from_millis(400));
        }
    }
}

/// 窗口创建时是隐藏的。部分机器上 WebView2 显示后仍停在空的毛玻璃上，改一次尺寸才会把页面画出来。
pub fn nudge_surface(window: &tauri::WebviewWindow) {
    if NUDGING.swap(true, Ordering::SeqCst) {
        return;
    }
    let window = window.clone();
    thread::spawn(move || {
        let _reset = FlagReset(&NUDGING);
        thread::sleep(Duration::from_millis(48));
        if !window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
            return;
        }
        let Ok(size) = window.inner_size() else {
            return;
        };
        if size.width < 32 || size.height < 32 {
            return;
        }
        let bumped = PhysicalSize {
            width: size.width + 1,
            height: size.height,
        };
        let _ = window.set_size(Size::Physical(bumped));
        let _ = window.set_size(Size::Physical(size));
    });
}

fn focus_window(window: &tauri::WebviewWindow) {
    if let Ok(hwnd) = window.hwnd() {
        unsafe { paste::focus_window(HWND(hwnd.0)) };
    }
}

fn present(app: &AppHandle, window: &tauri::WebviewWindow, announce_history: bool) {
    arm_blur_grace(app);
    position_window(app, window);
    let _ = window.show();
    focus_window(window);
    let _ = window.set_focus();
    apply_system_corners(window);
    nudge_surface(window);
    set_escape(app, true);
    if announce_history {
        let _ = app.emit("window-shown", ());
    }
}

/// 交给 Windows 11 画圆角。半径与 `tokens.css` 的 `--r-panel: 8px` 对齐。
pub fn apply_system_corners(window: &tauri::WebviewWindow) {
    let Ok(raw) = window.hwnd() else {
        return;
    };
    let hwnd = HWND(raw.0);
    unsafe {
        let _ = SetWindowRgn(hwnd, None, true);
        let preference = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &preference as *const _ as *const _,
            std::mem::size_of_val(&preference) as u32,
        );
        let border = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const _ as *const _,
            std::mem::size_of_val(&border) as u32,
        );
    }
}

#[tauri::command]
pub fn set_image_viewer(open: bool) {
    set_viewer_open(open);
}

#[tauri::command]
pub fn hide_panel(app: AppHandle) -> Result<(), String> {
    hide(&app);
    Ok(())
}

/// 收到任务栏。只在关掉自动隐藏时由标题栏按钮调用。
#[tauri::command]
pub fn minimize_panel(app: AppHandle) -> Result<(), String> {
    let window = app.get_webview_window("main").ok_or("缺少主窗口".to_string())?;
    save_visible_position(&app, &window);
    crate::settings::abort_shortcut_capture(&app);
    set_escape(&app, false);
    window.minimize().map_err(|err| format!("无法缩小窗口: {err}"))
}

/// 拖动开始前由前端调用。Windows 用标题栏拖动时会先 ReleaseCapture，窗口会误报失焦。
#[tauri::command]
pub fn arm_window_drag(state: State<'_, Mutex<AppState>>) -> Result<(), String> {
    let mut guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
    guard.extend_drag_blur(Duration::from_millis(800));
    Ok(())
}

pub fn drag_blur_active(state: &Mutex<AppState>) -> bool {
    state
        .lock()
        .map(|guard| guard.drag_blur_active())
        .unwrap_or(false)
}

/// 鼠标还按在窗口里：失焦是拖动，不是点到了别的程序。
pub fn pointer_is_dragging(window: &tauri::WebviewWindow) -> bool {
    if !left_button_down() {
        return false;
    }
    let Ok(raw) = window.hwnd() else {
        return false;
    };
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(HWND(raw.0), &mut rect) }.is_err() {
        return false;
    }
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        return false;
    }
    point.x >= rect.left
        && point.x < rect.right
        && point.y >= rect.top
        && point.y < rect.bottom
}

/// 拖动结束后把焦点还给面板，否则之后点外面不会再触发隐藏。
pub fn refocus_after_drag(app: AppHandle) {
    if REFOCUS_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }
    thread::spawn(move || {
        let _reset = FlagReset(&REFOCUS_ACTIVE);
        let started = Instant::now();
        while left_button_down() && started.elapsed() < Duration::from_secs(30) {
            thread::sleep(Duration::from_millis(16));
        }
        thread::sleep(Duration::from_millis(32));
        if let Some(state) = app.try_state::<Mutex<AppState>>() {
            if let Ok(mut guard) = state.lock() {
                guard.drag_blur_until = None;
            }
        }
        if is_capture_active(&app) {
            return;
        }
        let Some(window) = app.get_webview_window("main") else {
            return;
        };
        if !window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
            return;
        }
        if let Ok(hwnd) = window.hwnd() {
            unsafe { paste::focus_window(HWND(hwnd.0)) };
        }
        let _ = window.set_focus();
    });
}

pub fn is_left_button_down() -> bool {
    left_button_down()
}

fn left_button_down() -> bool {
    unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0 }
}

#[tauri::command]
pub async fn list_clips(state: State<'_, Mutex<AppState>>) -> Result<Vec<crate::state::Clip>, String> {
    let guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
    Ok(guard.clips.clone())
}

/// 图片原图的 data URL。路径不交给前端，避免 webview 直接访问文件系统。
#[tauri::command]
pub async fn clip_image(state: State<'_, Mutex<AppState>>, id: i64) -> Result<String, String> {
    let path = clip_file(&state, id)?;
    tauri::async_runtime::spawn_blocking(move || crate::images::read_as_data_url(&path))
        .await
        .map_err(|_| "读取图片被中断".to_string())?
}

#[tauri::command]
pub async fn clip_thumb(state: State<'_, Mutex<AppState>>, id: i64) -> Result<String, String> {
    let (file_path, thumb_path) = {
        let guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
        let clip = guard
            .clips
            .iter()
            .find(|clip| clip.id == id)
            .ok_or("记录不存在")?;
        let thumb = clip
            .thumb_path
            .as_ref()
            .map(std::path::PathBuf::from)
            .ok_or_else(|| "这条记录没有图片".to_string())?;
        let file = clip.file_path.as_ref().map(std::path::PathBuf::from);
        (file, thumb)
    };
    tauri::async_runtime::spawn_blocking(move || {
        if !thumb_path.is_file() {
            if let Some(file) = file_path.as_deref().filter(|path| path.is_file()) {
                let _ = crate::images::ensure_thumbnail(file, &thumb_path);
            }
        }
        crate::images::read_as_data_url(&thumb_path)
    })
    .await
    .map_err(|_| "读取缩略图被中断".to_string())?
}

/// 手动重新识别（Ctrl+O 或预览区按钮）。
#[tauri::command]
pub async fn retry_ocr(app: AppHandle, id: i64) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Mutex<AppState>>();
        let _mutation = crate::storage::lock_mutation();
        {
            let mut guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
            let clip = guard
                .clips
                .iter_mut()
                .find(|clip| clip.id == id)
                .ok_or("记录不存在")?;
            if clip.kind != "image" {
                return Err("只有图片可以识别文字".into());
            }
            clip.ocr_status = "pending".into();
            clip.ocr_text = None;
            clip.ocr_lang = None;
        }
        crate::storage::update_ocr(id, "pending", None, None);
        drop(_mutation);
        crate::ocr::enqueue(id);
        Ok(())
    })
    .await
    .map_err(|_| "重试识别被中断".to_string())?
}

#[tauri::command]
pub async fn toggle_clip_pin(app: AppHandle, id: i64) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Mutex<AppState>>();
        let _mutation = crate::storage::lock_mutation();
        let pinned = {
            let mut guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
            let clip = guard
                .clips
                .iter_mut()
                .find(|clip| clip.id == id)
                .ok_or("记录不存在")?;
            clip.pinned = !clip.pinned;
            clip.pinned
        };
        crate::storage::set_pinned(id, pinned);
        Ok(pinned)
    })
    .await
    .map_err(|_| "收藏操作被中断".to_string())?
}

#[tauri::command]
pub async fn delete_clip(app: AppHandle, id: i64) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Mutex<AppState>>();
        let _mutation = crate::storage::lock_mutation();
        let hashes = {
            let mut guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
            let index = guard
                .clips
                .iter()
                .position(|clip| clip.id == id)
                .ok_or("记录不存在")?;
            let removed = guard.clips.remove(index);
            let candidate = (removed.kind == "image")
                .then_some(removed.hash.as_deref())
                .flatten();
            state::unused_image_hashes(&guard.clips, candidate)
        };
        crate::storage::delete_saved(&[id]);
        crate::images::remove_hashes(&app, &hashes);
        drop(_mutation);
        Ok(())
    })
    .await
    .map_err(|_| "删除记录被中断".to_string())?
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageUsage {
    pub total: u64,
    pub kept: u64,
}

#[tauri::command]
pub async fn storage_usage(app: AppHandle, state: State<'_, Mutex<AppState>>) -> Result<StorageUsage, String> {
    let clips = {
        let guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
        guard
            .clips
            .iter()
            .map(|clip| crate::images::Footprint {
                pinned: clip.pinned,
                hash: if clip.kind == "image" {
                    clip.hash.clone()
                } else {
                    None
                },
                text_bytes: (clip.content.len() + clip.ocr_text.as_ref().map(String::len).unwrap_or(0)) as u64,
            })
            .collect::<Vec<_>>()
    };
    let (total, kept) = tauri::async_runtime::spawn_blocking(move || crate::images::usage(&app, &clips))
        .await
        .map_err(|_| "无法统计占用".to_string())?;
    Ok(StorageUsage { total, kept })
}

#[tauri::command]
pub async fn clear_clips(app: AppHandle) -> Result<(), String> {
    let app_for_task = app.clone();
    let removed_ids = tauri::async_runtime::spawn_blocking(move || -> Result<Vec<i64>, String> {
        let state = app_for_task.state::<Mutex<AppState>>();
        let _mutation = crate::storage::lock_mutation();
        let (removed_ids, hashes) = {
            let mut guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
            let mut removed_ids = Vec::new();
            let mut removed_hashes = Vec::new();
            guard.clips.retain(|clip| {
                if clip.pinned {
                    return true;
                }
                removed_ids.push(clip.id);
                if clip.kind == "image" {
                    if let Some(hash) = clip.hash.clone() {
                        removed_hashes.push(hash);
                    }
                }
                false
            });
            let hashes = state::unused_image_hashes(
                &guard.clips,
                removed_hashes.iter().map(String::as_str),
            );
            (removed_ids, hashes)
        };
        crate::storage::delete_saved(&removed_ids);
        crate::images::remove_hashes(&app_for_task, &hashes);
        drop(_mutation);
        Ok(removed_ids)
    })
    .await
    .map_err(|_| "清空历史被中断".to_string())??;
    notify_pruned(&app, removed_ids);
    Ok(())
}

pub(crate) fn notify_pruned(app: &AppHandle, removed_ids: Vec<i64>) {
    if removed_ids.is_empty() {
        return;
    }
    let _ = app.emit(
        "history-pruned",
        serde_json::json!({ "removedIds": removed_ids }),
    );
}

fn clip_file(
    state: &State<'_, Mutex<AppState>>,
    id: i64,
) -> Result<std::path::PathBuf, String> {
    let guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
    let clip = guard
        .clips
        .iter()
        .find(|clip| clip.id == id)
        .ok_or("记录不存在")?;
    clip.file_path
        .as_ref()
        .map(std::path::PathBuf::from)
        .ok_or_else(|| "这条记录没有图片".into())
}

fn cursor_pos() -> Option<POINT> {
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_ok() {
        Some(point)
    } else {
        None
    }
}

fn active_monitor(window: &tauri::WebviewWindow) -> Option<tauri::Monitor> {
    if let Some(point) = cursor_pos() {
        if let Ok(Some(monitor)) = window.monitor_from_point(point.x as f64, point.y as f64) {
            return Some(monitor);
        }
    }
    window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())
}

fn target_window_size(window: &tauri::WebviewWindow, monitor: &tauri::Monitor) -> PhysicalSize<u32> {
    let win = window
        .outer_size()
        .unwrap_or(tauri::PhysicalSize::new(780, 640));
    let from_scale = window.scale_factor().unwrap_or(1.0);
    let to_scale = monitor.scale_factor();
    scale_window_size(win.width, win.height, from_scale, to_scale)
}

fn scale_window_size(width: u32, height: u32, from_scale: f64, to_scale: f64) -> PhysicalSize<u32> {
    if from_scale <= 0.0 || to_scale <= 0.0 || (from_scale - to_scale).abs() < 0.01 {
        return PhysicalSize::new(width, height);
    }
    let ratio = to_scale / from_scale;
    PhysicalSize::new(
        ((width as f64) * ratio).round().max(1.0) as u32,
        ((height as f64) * ratio).round().max(1.0) as u32,
    )
}

fn clamp_to_work_area(
    monitor: &tauri::Monitor,
    win: PhysicalSize<u32>,
    x: i32,
    y: i32,
) -> (i32, i32) {
    let area = monitor.work_area();
    let max_x = area.position.x + area.size.width as i32 - win.width as i32;
    let max_y = area.position.y + area.size.height as i32 - win.height as i32;
    (
        x.clamp(area.position.x, max_x.max(area.position.x)),
        y.clamp(area.position.y, max_y.max(area.position.y)),
    )
}

fn clamp_to_monitor(
    window: &tauri::WebviewWindow,
    monitor: Option<tauri::Monitor>,
    x: i32,
    y: i32,
) -> (i32, i32) {
    let Some(monitor) = monitor else {
        return (x, y);
    };
    let win = target_window_size(window, &monitor);
    clamp_to_work_area(&monitor, win, x, y)
}

fn center_in_monitor(window: &tauri::WebviewWindow, monitor: Option<tauri::Monitor>) {
    let Some(monitor) = monitor else {
        let _ = window.center();
        return;
    };
    let area = monitor.work_area();
    let win = target_window_size(window, &monitor);
    let raw_x = area.position.x + (area.size.width as i32 - win.width as i32) / 2;
    let raw_y = area.position.y + (area.size.height as i32 - win.height as i32) / 2;
    let (x, y) = clamp_to_work_area(&monitor, win, raw_x, raw_y);
    let _ = window.set_position(PhysicalPosition::new(x, y));
}

fn position_near_cursor(window: &tauri::WebviewWindow) {
    let Some(point) = cursor_pos() else {
        return;
    };
    let monitor = window
        .monitor_from_point(point.x as f64, point.y as f64)
        .ok()
        .flatten()
        .or_else(|| {
            window
                .current_monitor()
                .ok()
                .flatten()
                .or_else(|| window.primary_monitor().ok().flatten())
        });
    let scale = monitor.as_ref().map(|m| m.scale_factor()).unwrap_or(1.0);
    let offset_y = (12.0 * scale).round() as i32;
    let raw_x = point.x;
    let raw_y = point.y + offset_y;
    let (x, y) = clamp_to_monitor(window, monitor, raw_x, raw_y);
    let _ = window.set_position(PhysicalPosition::new(x, y));
}

fn position_bottom_right(window: &tauri::WebviewWindow) {
    let Some(monitor) = active_monitor(window) else {
        return;
    };
    let area = monitor.work_area();
    let win = target_window_size(window, &monitor);
    let edge_margin = (16.0 * monitor.scale_factor()).round() as i32;
    let raw_x = area.position.x + area.size.width as i32 - win.width as i32 - edge_margin;
    let raw_y = area.position.y + area.size.height as i32 - win.height as i32 - edge_margin;
    let (x, y) = clamp_to_work_area(&monitor, win, raw_x, raw_y);
    let _ = window.set_position(PhysicalPosition::new(x, y));
}

fn position_remembered(
    window: &tauri::WebviewWindow,
    saved: (Option<i32>, Option<i32>),
) {
    let (Some(raw_x), Some(raw_y)) = saved else {
        center_in_monitor(window, active_monitor(window));
        return;
    };
    let win = window
        .outer_size()
        .unwrap_or(PhysicalSize::new(780, 640));
    let cx = raw_x + (win.width as i32) / 2;
    let cy = raw_y + (win.height as i32) / 2;
    let monitor = window
        .monitor_from_point(raw_x as f64, raw_y as f64)
        .ok()
        .flatten()
        .or_else(|| window.monitor_from_point(cx as f64, cy as f64).ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten());
    let (x, y) = clamp_to_monitor(window, monitor, raw_x, raw_y);
    let _ = window.set_position(PhysicalPosition::new(x, y));
}

fn position_window(app: &AppHandle, window: &tauri::WebviewWindow) {
    let (mode, last_x, last_y) = app
        .try_state::<Mutex<AppState>>()
        .and_then(|state| {
            state.lock().ok().map(|guard| {
                (
                    guard.settings.window_position.clone(),
                    guard.settings.last_window_x,
                    guard.settings.last_window_y,
                )
            })
        })
        .unwrap_or_else(|| ("center".into(), None, None));

    match mode.as_str() {
        "center" => center_in_monitor(window, active_monitor(window)),
        "bottom-right" => position_bottom_right(window),
        "remember" => position_remembered(window, (last_x, last_y)),
        _ => position_near_cursor(window),
    }
}

#[cfg(test)]
mod tests {
    use super::{is_shell_chrome_class, scale_window_size};

    #[test]
    fn shell_chrome_classes_are_ignored_as_paste_targets() {
        assert!(is_shell_chrome_class("Shell_TrayWnd"));
        assert!(is_shell_chrome_class("Shell_SecondaryTrayWnd"));
        assert!(is_shell_chrome_class("NotifyIconOverflowWindow"));
        assert!(is_shell_chrome_class("TopLevelWindowForOverflowXamlIsland"));
        assert!(is_shell_chrome_class("Progman"));
        assert!(is_shell_chrome_class("WorkerW"));
        assert!(!is_shell_chrome_class("Notepad"));
        assert!(!is_shell_chrome_class("Chrome_WidgetWin_1"));
    }

    #[test]
    fn window_size_scales_across_mixed_dpi_monitors() {
        let up = scale_window_size(780, 640, 1.0, 2.0);
        assert_eq!((up.width, up.height), (1560, 1280));
        let down = scale_window_size(1560, 1280, 2.0, 1.0);
        assert_eq!((down.width, down.height), (780, 640));
        let same = scale_window_size(780, 640, 1.5, 1.5);
        assert_eq!((same.width, same.height), (780, 640));
    }
}
