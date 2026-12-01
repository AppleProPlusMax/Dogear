use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, Manager, State};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    keybd_event, GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RMENU, VK_RSHIFT,
    VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
    IsIconic, IsWindow, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL,
};

use crate::clipboard;
use crate::state::AppState;

/// 同一次只允许一个复制或粘贴去动剪切板和键盘，避免两下叠在一起卡住。
static CLIPBOARD_ACTION: Mutex<()> = Mutex::new(());

fn try_clipboard_action() -> Result<std::sync::MutexGuard<'static, ()>, String> {
    CLIPBOARD_ACTION
        .try_lock()
        .map_err(|_| "上一次复制或粘贴还没结束".to_string())
}

/// 图片条目放原图，其余放原文。`as_text` 为真时图片放识别出的文字。
enum Payload {
    Text(String),
    Image { png: Vec<u8>, hash: String },
}

struct ClipSource {
    kind: String,
    content: String,
    language: Option<String>,
    ocr_text: Option<String>,
    file_path: Option<String>,
    hash: Option<String>,
    as_text: bool,
    view: String,
}

fn load_clip_source(
    state: &State<'_, Mutex<AppState>>,
    id: i64,
    as_text: bool,
    view: String,
) -> Result<(ClipSource, isize), String> {
    let guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
    let clip = guard
        .clips
        .iter()
        .find(|clip| clip.id == id)
        .ok_or("记录不存在")?;
    let source = ClipSource {
        kind: clip.kind.clone(),
        content: clip.content.clone(),
        language: clip.language.clone(),
        ocr_text: clip.ocr_text.clone(),
        file_path: clip.file_path.clone(),
        hash: clip.hash.clone(),
        as_text,
        view,
    };
    Ok((source, guard.previous_hwnd))
}

fn resolve_payload(source: ClipSource) -> Result<Payload, String> {
    if source.kind != "image" {
        let text = if source.kind == "code" {
            crate::detect::present_code(&source.content, source.language.as_deref(), &source.view)
        } else {
            source.content
        };
        return Ok(Payload::Text(text));
    }
    if source.as_text {
        let text = source
            .ocr_text
            .filter(|text| !text.trim().is_empty())
            .ok_or("这张图还没有识别出文字")?;
        return Ok(Payload::Text(text));
    }
    let path = source.file_path.ok_or("这条记录没有图片")?;
    let hash = source.hash.ok_or("这条记录没有图片")?;
    let png = std::fs::read(&path).map_err(|err| format!("无法读取图片: {err}"))?;
    Ok(Payload::Image { png, hash })
}

fn write_payload(payload: &Payload) -> Result<(), String> {
    match payload {
        Payload::Text(text) => clipboard::write_text(text),
        Payload::Image { png, hash } => clipboard::write_image(png, hash),
    }
}

#[tauri::command]
pub async fn open_link(state: State<'_, Mutex<AppState>>, id: i64) -> Result<(), String> {
    let content = {
        let guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
        let clip = guard
            .clips
            .iter()
            .find(|clip| clip.id == id)
            .ok_or("记录不存在")?;
        if clip.kind != "link" {
            return Err("这不是链接".into());
        }
        clip.content.clone()
    };
    let url = crate::detect::browser_url(&content).ok_or("这条链接打不开")?;
    tauri::async_runtime::spawn_blocking(move || open_in_browser(&url))
        .await
        .map_err(|_| "打开链接被中断".to_string())?
}

pub(crate) fn open_in_browser(url: &str) -> Result<(), String> {
    let operation = wide("open");
    let target = wide(url);
    let code = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(operation.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (code.0 as isize) <= 32 {
        return Err("无法在浏览器中打开".into());
    }
    Ok(())
}

fn wide(text: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[tauri::command]
pub async fn clip_colors(state: State<'_, Mutex<AppState>>, id: i64) -> Result<Vec<crate::detect::FoundColor>, String> {
    let content = {
        let guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
        let clip = guard
            .clips
            .iter()
            .find(|clip| clip.id == id)
            .ok_or("记录不存在")?;
        if clip.kind != "text" && clip.kind != "code" {
            return Ok(Vec::new());
        }
        clip.content.clone()
    };
    tauri::async_runtime::spawn_blocking(move || crate::detect::find_colors(&content))
        .await
        .map_err(|_| "颜色识别被中断".to_string())
}

#[tauri::command]
pub async fn copy_plain(text: String) -> Result<(), String> {
    if text.chars().count() > 80 {
        return Err("只能复制较短的颜色值".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _gate = try_clipboard_action()?;
        clipboard::write_text(&text)
    })
    .await
    .map_err(|_| "复制被中断".to_string())?
}

#[tauri::command]
pub async fn preview_code(state: State<'_, Mutex<AppState>>, id: i64, view: String) -> Result<String, String> {
    let (content, language) = {
        let guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
        let clip = guard
            .clips
            .iter()
            .find(|clip| clip.id == id)
            .ok_or("记录不存在")?;
        (clip.content.clone(), clip.language.clone())
    };
    tauri::async_runtime::spawn_blocking(move || {
        crate::detect::present_code(&content, language.as_deref(), &view)
    })
    .await
    .map_err(|_| "代码格式化被中断".to_string())
}

#[tauri::command]
pub async fn copy_clip(state: State<'_, Mutex<AppState>>, id: i64, as_text: bool, view: Option<String>) -> Result<(), String> {
    let (source, _) = load_clip_source(&state, id, as_text, view.unwrap_or_else(|| "raw".into()))?;
    tauri::async_runtime::spawn_blocking(move || {
        let data = resolve_payload(source)?;
        let _gate = try_clipboard_action()?;
        write_payload(&data)
    })
    .await
    .map_err(|_| "复制被中断".to_string())?
}

#[tauri::command]
pub async fn paste_clip(
    app: AppHandle,
    state: State<'_, Mutex<AppState>>,
    id: i64,
    as_text: bool,
    view: Option<String>,
) -> Result<(), String> {
    let (source, hwnd) = load_clip_source(&state, id, as_text, view.unwrap_or_else(|| "raw".into()))?;
    tauri::async_runtime::spawn_blocking(move || {
        let data = resolve_payload(source)?;
        paste_into(app, data, hwnd)
    })
    .await
    .map_err(|_| "粘贴被中断".to_string())?
}

fn paste_into(app: AppHandle, data: Payload, hwnd: isize) -> Result<(), String> {
    let _gate = try_clipboard_action()?;
    write_payload(&data)?;
    let pid = target_pid(hwnd);
    if !can_auto_paste(hwnd, pid, std::process::id(), window_exists(hwnd)) {
        return Err("已复制，请手动粘贴".into());
    }
    // 趁本窗口仍持有前景锁时把前景权移交给目标进程，再临时藏起面板，避免先隐藏后失权导致跨窗粘贴失败。
    if let Some(state) = app.try_state::<Mutex<AppState>>() {
        if let Ok(mut guard) = state.lock() {
            guard.ignore_blur_until = crate::state::now_ms() + 500;
        }
    }
    let target = HWND(hwnd as *mut std::ffi::c_void);
    unsafe {
        let _ = AllowSetForegroundWindow(pid);
        focus_window(target);
    }
    crate::panel::hide_temporarily(&app);
    thread::sleep(Duration::from_millis(40));
    let focused = unsafe { GetForegroundWindow() == target || focus_for_paste(target) };
    if !focused {
        crate::panel::reveal_after_failed_paste(&app);
        return Err("已复制，请手动粘贴".into());
    }
    if let Err(err) = unsafe { send_ctrl_v() } {
        crate::panel::reveal_after_failed_paste(&app);
        return Err(format!("已复制，请手动粘贴（{err}）"));
    }
    Ok(())
}

fn can_auto_paste(hwnd: isize, target_pid: u32, our_pid: u32, window_exists: bool) -> bool {
    hwnd != 0 && window_exists && target_pid != 0 && target_pid != our_pid
}

fn window_exists(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { IsWindow(Some(HWND(hwnd as *mut std::ffi::c_void))).as_bool() }
}

fn target_pid(hwnd: isize) -> u32 {
    if hwnd == 0 {
        return 0;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(HWND(hwnd as *mut std::ffi::c_void), Some(&mut pid));
        pid
    }
}

/// 切到目标窗口。不用 AttachThreadInput：那会和界面线程的消息循环卡在一起。
unsafe fn focus_for_paste(target: HWND) -> bool {
    let show = show_command(IsIconic(target).as_bool());
    let _ = ShowWindow(target, show);
    // 只松开 Alt，不按下。按下一整下会打开目标程序的菜单。
    for tap in foreground_unlock_taps() {
        let flags = if tap.key_up { KEYEVENTF_KEYUP } else { Default::default() };
        keybd_event(tap.vk, 0, flags, 0);
    }
    let _ = SetForegroundWindow(target);
    let _ = BringWindowToTop(target);
    thread::sleep(Duration::from_millis(40));
    if GetForegroundWindow() == target {
        return true;
    }
    let _ = SetForegroundWindow(target);
    thread::sleep(Duration::from_millis(40));
    GetForegroundWindow() == target
}

fn show_command(is_minimized: bool) -> windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD {
    if is_minimized { SW_RESTORE } else { SW_SHOW }
}

struct KeyTap {
    vk: u8,
    key_up: bool,
}

fn foreground_unlock_taps() -> &'static [KeyTap] {
    &[KeyTap { vk: 0x12, key_up: true }]
}

pub(crate) unsafe fn focus_window(target: HWND) {
    // 和粘贴切焦点同一条路：只显示、只松开 Alt，不把输入线程绑在一起。
    let show = show_command(IsIconic(target).as_bool());
    let _ = ShowWindow(target, show);
    for tap in foreground_unlock_taps() {
        let flags = if tap.key_up { KEYEVENTF_KEYUP } else { Default::default() };
        keybd_event(tap.vk, 0, flags, 0);
    }
    let _ = SetForegroundWindow(target);
    let _ = BringWindowToTop(target);
}

const PASTE_MODIFIERS_TO_RELEASE: &[u16] = &[
    VK_LSHIFT.0,
    VK_RSHIFT.0,
    VK_SHIFT.0,
    VK_LMENU.0,
    VK_RMENU.0,
    VK_LWIN.0,
    VK_RWIN.0,
];

fn build_paste_inputs(held_modifiers: &[u16]) -> Vec<INPUT> {
    let mut inputs = Vec::with_capacity(held_modifiers.len() + 4);
    for &vk in held_modifiers {
        inputs.push(key_input(vk, KEYEVENTF_KEYUP));
    }
    inputs.push(key_input(VK_CONTROL.0, Default::default()));
    inputs.push(key_input(b'V' as u16, Default::default()));
    inputs.push(key_input(b'V' as u16, KEYEVENTF_KEYUP));
    inputs.push(key_input(VK_CONTROL.0, KEYEVENTF_KEYUP));
    inputs
}

unsafe fn send_ctrl_v() -> Result<(), String> {
    // 例如用户按 Shift+Enter 纯文本粘贴时，手指可能仍按着 Shift；先松开残留修饰键再发 Ctrl+V。
    let held: Vec<u16> = PASTE_MODIFIERS_TO_RELEASE
        .iter()
        .copied()
        .filter(|&vk| GetAsyncKeyState(vk as i32) < 0)
        .collect();
    let inputs = build_paste_inputs(&held);
    let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    if sent == inputs.len() as u32 {
        Ok(())
    } else {
        Err(format!("SendInput 只发送了 {sent} 个事件"))
    }
}

fn key_input(vk: u16, flags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_paste_inputs, can_auto_paste, foreground_unlock_taps, show_command, KEYEVENTF_KEYUP,
        VK_CONTROL, VK_LSHIFT,
    };
    use super::{SW_RESTORE, SW_SHOW};

    #[test]
    fn paste_skips_missing_and_own_windows() {
        assert!(!can_auto_paste(0, 10, 20, true));
        assert!(!can_auto_paste(5, 20, 20, true));
        assert!(!can_auto_paste(5, 10, 20, false));
        assert!(can_auto_paste(5, 10, 20, true));
    }

    #[test]
    fn maximized_windows_stay_maximized_and_alt_is_only_released() {
        assert_eq!(show_command(false), SW_SHOW);
        assert_eq!(show_command(true), SW_RESTORE);
        let taps = foreground_unlock_taps();
        assert!(taps.iter().all(|tap| tap.key_up));
        assert!(taps.iter().any(|tap| tap.vk == 0x12));
    }

    #[test]
    fn paste_releases_held_shift_before_sending_ctrl_v() {
        let inputs = build_paste_inputs(&[VK_LSHIFT.0]);
        assert_eq!(inputs.len(), 5);
        unsafe {
            assert_eq!(inputs[0].Anonymous.ki.wVk, VK_LSHIFT);
            assert_eq!(inputs[0].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
            assert_eq!(inputs[1].Anonymous.ki.wVk, VK_CONTROL);
            assert_eq!(inputs[2].Anonymous.ki.wVk.0, b'V' as u16);
        }
    }
}
