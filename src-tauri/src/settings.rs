use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

use crate::capture;
use crate::panel;
use crate::state::AppState;
use crate::tray;

const SUMMON_DEFAULT: &str = "Alt+V";
const CAPTURE_DEFAULT: &str = "Alt+C";
static SETTINGS_UPDATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
static SHORTCUTS_AVAILABLE: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_shortcuts_available(ready: bool) {
    SHORTCUTS_AVAILABLE.store(ready, Ordering::SeqCst);
}

pub(crate) fn shortcuts_available() -> bool {
    SHORTCUTS_AVAILABLE.load(Ordering::SeqCst)
}

fn parse_hotkey(raw: &str) -> Result<Shortcut, String> {
    prepare_shortcut(raw)
        .parse::<Shortcut>()
        .map_err(|_| format!("无法识别快捷键 {raw}"))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub summon_shortcut: String,
    pub capture_shortcut: String,
    pub launch_at_login: bool,
    pub pause_recording: bool,
    pub theme: String,
    pub reduce_transparency: bool,
    pub ocr_auto: bool,
    /// 失焦后收起窗口。默认关着，窗口留在任务栏，用缩小和关闭来收起。
    pub auto_hide: bool,
    /// 窗口固定在其他窗口前面。失焦隐藏打开时会被关掉。
    pub pinned: bool,
    /// 已经看过或跳过首次教程。
    pub guide_seen: bool,
    /// 界面语言。zh-CN 或 en。
    pub language: String,
    /// 不记录这些程序的剪切板，按进程名比较，例如 `WeChat.exe`。
    pub ignored_apps: Vec<String>,
    /// 未收藏记录的保留条数。只能是 200、500 或 1000。
    pub history_limit: u32,
    /// 在列表和预览里显示复制来源。旧配置没有这一项时默认显示。
    #[serde(default = "default_show_source")]
    pub show_source: bool,
    /// 快捷键呼出时窗口的位置：cursor / center / bottom-right / remember。
    #[serde(default = "default_window_position")]
    pub window_position: String,
    /// 记住上次位置模式下保存的窗口坐标。
    pub last_window_x: Option<i32>,
    pub last_window_y: Option<i32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            summon_shortcut: SUMMON_DEFAULT.into(),
            capture_shortcut: CAPTURE_DEFAULT.into(),
            launch_at_login: false,
            pause_recording: false,
            theme: "system".into(),
            reduce_transparency: false,
            ocr_auto: true,
            auto_hide: false,
            pinned: false,
            guide_seen: false,
            language: "zh-CN".into(),
            ignored_apps: Vec::new(),
            history_limit: crate::watcher::HISTORY_LIMIT as u32,
            show_source: true,
            window_position: default_window_position(),
            last_window_x: None,
            last_window_y: None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsPatch {
    pub summon_shortcut: Option<String>,
    pub capture_shortcut: Option<String>,
    pub launch_at_login: Option<bool>,
    pub pause_recording: Option<bool>,
    pub theme: Option<String>,
    pub reduce_transparency: Option<bool>,
    pub ocr_auto: Option<bool>,
    pub auto_hide: Option<bool>,
    pub pinned: Option<bool>,
    pub guide_seen: Option<bool>,
    pub language: Option<String>,
    pub ignored_apps: Option<Vec<String>>,
    pub history_limit: Option<u32>,
    pub show_source: Option<bool>,
    pub window_position: Option<String>,
}

pub fn load() -> Settings {
    let path = match settings_path() {
        Ok(path) => path,
        Err(err) => {
            eprintln!("设置目录不可用，使用默认值: {err}");
            return Settings::default();
        }
    };
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Settings::default(),
        Err(err) => {
            eprintln!("设置文件无法读取，使用默认值: {err}");
            return Settings::default();
        }
    };
    match serde_json::from_str::<Settings>(&text) {
        Ok(settings) => normalize_loaded(settings),
        Err(err) => {
            eprintln!("设置文件无法解析，使用默认值: {err}");
            Settings::default()
        }
    }
}

pub fn update(app: &AppHandle, patch: SettingsPatch) -> Result<Settings, String> {
    let _guard = SETTINGS_UPDATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (current, was_capturing) = {
        let state = app.state::<std::sync::Mutex<AppState>>();
        let guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
        (guard.settings.clone(), guard.shortcut_capture)
    };
    let next = merge(current.clone(), patch)?;

    let shortcuts_changed = next.summon_shortcut != current.summon_shortcut
        || next.capture_shortcut != current.capture_shortcut;
    let launch_changed = next.launch_at_login != current.launch_at_login;
    let effect_changed = next.reduce_transparency != current.reduce_transparency;
    let restore_previous_shortcuts = !was_capturing;

    if shortcuts_changed {
        sync_shortcuts(app, &current, &next, restore_previous_shortcuts)?;
    }
    if launch_changed {
        if let Err(err) = apply_launch(app, next.launch_at_login) {
            if shortcuts_changed {
                rollback_shortcuts(app, &current, &next, restore_previous_shortcuts);
            }
            return Err(err);
        }
    }
    if effect_changed {
        if let Err(err) = reapply_effect(app, next.reduce_transparency) {
            if shortcuts_changed {
                rollback_shortcuts(app, &current, &next, restore_previous_shortcuts);
            }
            if launch_changed {
                let _ = apply_launch(app, current.launch_at_login);
            }
            return Err(err);
        }
    }
    if let Err(err) = save(&next) {
        if shortcuts_changed {
            rollback_shortcuts(app, &current, &next, restore_previous_shortcuts);
        }
        if launch_changed {
            let _ = apply_launch(app, current.launch_at_login);
        }
        if effect_changed {
            let _ = reapply_effect(app, current.reduce_transparency);
        }
        return Err(err);
    }

    {
        let state = app.state::<std::sync::Mutex<AppState>>();
        let mut guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
        guard.settings = next.clone();
        if shortcuts_changed {
            guard.shortcut_capture = false;
        }
    }
    // 持久化与内存提交完成后即释放 SETTINGS_UPDATE，避免后续跨线程 UI 调用持锁。
    drop(_guard);

    tray::set_paused(next.pause_recording);
    if next.language != current.language {
        tray::apply_language(&next.language);
    }
    if next.history_limit < current.history_limit {
        crate::watcher::apply_history_limit(app);
    }
    if next.auto_hide != current.auto_hide || next.pinned != current.pinned {
        panel::apply_auto_hide(app, next.auto_hide);
    }
    let _ = app.emit("settings-changed", &next);
    Ok(next)
}

pub fn sync_launch(app: &AppHandle, enabled: bool) {
    if let Err(err) = apply_launch(app, enabled) {
        eprintln!("开机自启同步失败: {err}");
    }
}

pub fn register_user_shortcuts(app: &AppHandle, settings: &Settings) -> Result<(), String> {
    if !shortcuts_available() {
        return Err("全局快捷键服务未初始化".into());
    }
    let shortcuts = app.global_shortcut();
    for shortcut in [&settings.summon_shortcut, &settings.capture_shortcut] {
        let parsed = parse_hotkey(shortcut)?;
        if shortcuts.is_registered(parsed) {
            continue;
        }
        shortcuts
            .register(parsed)
            .map_err(|err| format!("{shortcut} 注册失败: {err}"))?;
    }
    Ok(())
}

pub fn begin_shortcut_capture(app: &AppHandle) -> Result<(), String> {
    let _guard = SETTINGS_UPDATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let settings = {
        let state = app.state::<std::sync::Mutex<AppState>>();
        let mut guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
        guard.shortcut_capture = true;
        guard.settings.clone()
    };
    unregister_user_shortcuts(app, &settings)
}

pub fn end_shortcut_capture(app: &AppHandle) -> Result<(), String> {
    let _guard = SETTINGS_UPDATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let settings = {
        let state = app.state::<std::sync::Mutex<AppState>>();
        let mut guard = state.lock().map_err(|_| "状态锁失败".to_string())?;
        guard.shortcut_capture = false;
        guard.settings.clone()
    };
    register_user_shortcuts(app, &settings)
}

/// 快捷键回调里不能同步注册，否则会卡在主线程上。
pub fn abort_shortcut_capture(app: &AppHandle) {
    let was_capturing = {
        let Some(state) = app.try_state::<std::sync::Mutex<AppState>>() else {
            return;
        };
        let Ok(mut guard) = state.lock() else {
            return;
        };
        if !guard.shortcut_capture {
            return;
        }
        guard.shortcut_capture = false;
        true
    };
    if !was_capturing {
        return;
    }
    let app = app.clone();
    thread::spawn(move || {
        let _guard = SETTINGS_UPDATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let current = app
            .try_state::<std::sync::Mutex<AppState>>()
            .and_then(|state| {
                state.lock().ok().and_then(|guard| {
                    if guard.shortcut_capture {
                        None
                    } else {
                        Some(guard.settings.clone())
                    }
                })
            });
        if let Some(settings) = current {
            if let Err(err) = register_user_shortcuts(&app, &settings) {
                eprintln!("恢复快捷键失败: {err}");
            }
            drop(_guard);
            let _ = app.emit("shortcut-capture-cancel", ());
        }
    });
}

pub fn on_global_shortcut(app: &AppHandle, shortcut: &Shortcut) {
    if shortcut.matches(Modifiers::empty(), Code::Escape) {
        let capturing = app
            .try_state::<std::sync::Mutex<AppState>>()
            .and_then(|state| state.lock().ok().map(|guard| guard.shortcut_capture))
            .unwrap_or(false);
        if capturing {
            abort_shortcut_capture(app);
            return;
        }
        if panel::close_guide_if_open(app) {
            return;
        }
        if panel::close_viewer_if_open(app) {
            return;
        }
        if panel::close_settings_if_open(app) {
            return;
        }
        if panel::clear_search_if_nonempty(app) {
            return;
        }
        panel::hide(app);
        return;
    }

    let Some((summon, capture_shortcut)) = configured_shortcuts(app) else {
        return;
    };
    if binds(shortcut, &summon) {
        panel::toggle(app);
    } else if binds(shortcut, &capture_shortcut) {
        capture::begin(app);
    }
}

fn configured_shortcuts(app: &AppHandle) -> Option<(String, String)> {
    let state = app.try_state::<std::sync::Mutex<AppState>>()?;
    let guard = state.lock().ok()?;
    Some((
        guard.settings.summon_shortcut.clone(),
        guard.settings.capture_shortcut.clone(),
    ))
}

fn merge(current: Settings, patch: SettingsPatch) -> Result<Settings, String> {
    let mut next = current;
    if let Some(language) = patch.language {
        next.language = normalize_language(&language)?;
    }
    if let Some(apps) = patch.ignored_apps {
        next.ignored_apps = normalize_ignored(apps);
    }
    if let Some(limit) = patch.history_limit {
        next.history_limit = require_history_limit(limit, &next.language)?;
    }
    if let Some(show) = patch.show_source {
        next.show_source = show;
    }
    if let Some(pos) = patch.window_position {
        next.window_position = normalize_window_position(&pos, &next.language)?;
    }
    let lang = next.language.clone();
    if let Some(shortcut) = patch.summon_shortcut {
        next.summon_shortcut = normalize_shortcut(&shortcut, &lang)?;
    }
    if let Some(shortcut) = patch.capture_shortcut {
        next.capture_shortcut = normalize_shortcut(&shortcut, &lang)?;
    }
    if let Some(value) = patch.launch_at_login {
        next.launch_at_login = value;
    }
    if let Some(value) = patch.pause_recording {
        next.pause_recording = value;
    }
    if let Some(theme) = patch.theme {
        next.theme = normalize_theme(&theme)?;
    }
    if let Some(value) = patch.reduce_transparency {
        next.reduce_transparency = value;
    }
    if let Some(value) = patch.ocr_auto {
        next.ocr_auto = value;
    }
    if let Some(value) = patch.auto_hide {
        next.auto_hide = value;
    }
    if let Some(value) = patch.pinned {
        next.pinned = value;
    }
    if let Some(value) = patch.guide_seen {
        next.guide_seen = value;
    }
    if next.auto_hide {
        next.pinned = false;
    }
    if next.summon_shortcut == next.capture_shortcut {
        return Err(say(&lang, "呼出和截图不能使用同一个快捷键", "Summon and screenshot cannot use the same shortcut"));
    }
    Ok(next)
}

fn normalize_loaded(mut settings: Settings) -> Settings {
    settings.summon_shortcut = normalize_shortcut(&settings.summon_shortcut, "zh-CN").unwrap_or_else(|_| SUMMON_DEFAULT.into());
    settings.capture_shortcut = normalize_shortcut(&settings.capture_shortcut, "zh-CN").unwrap_or_else(|_| CAPTURE_DEFAULT.into());
    if settings.summon_shortcut == settings.capture_shortcut {
        settings.summon_shortcut = SUMMON_DEFAULT.into();
        settings.capture_shortcut = CAPTURE_DEFAULT.into();
    }
    if normalize_theme(&settings.theme).is_err() {
        settings.theme = "system".into();
    }
    if normalize_window_position(&settings.window_position, "zh-CN").is_err() {
        settings.window_position = default_window_position();
    }
    if normalize_language(&settings.language).is_err() {
        settings.language = "zh-CN".into();
    }
    settings.ignored_apps = normalize_ignored(std::mem::take(&mut settings.ignored_apps));
    if !matches!(settings.history_limit, 200 | 500 | 1000) {
        settings.history_limit = 200;
    }
    if settings.auto_hide {
        settings.pinned = false;
    }
    settings
}

fn normalize_theme(theme: &str) -> Result<String, String> {
    match theme {
        "system" | "light" | "dark" => Ok(theme.to_string()),
        _ => Err("主题只能是跟随系统、浅色或深色".into()),
    }
}

fn default_show_source() -> bool {
    true
}

fn default_window_position() -> String {
    "center".into()
}

fn normalize_window_position(position: &str, lang: &str) -> Result<String, String> {
    match position {
        "cursor" | "center" | "bottom-right" | "remember" => Ok(position.to_string()),
        _ => Err(say(
            lang,
            "呼出位置只能是跟随鼠标、屏幕居中、屏幕右下角或记住上次位置",
            "Window position must be cursor, center, bottom-right, or remember",
        )),
    }
}

/// 在隐藏窗口时调用（可能在主 UI 线程）。绝不在调用线程等待 SETTINGS_UPDATE，
/// 而是把落盘交给后台线程串行执行，避免与 settings::update 的跨线程 UI 调用死锁。
pub fn save_window_position(app: &AppHandle, x: i32, y: i32) {
    let should_save = app
        .try_state::<std::sync::Mutex<AppState>>()
        .and_then(|state| {
            state.lock().ok().map(|guard| {
                guard.settings.window_position == "remember"
                    && (guard.settings.last_window_x != Some(x)
                        || guard.settings.last_window_y != Some(y))
            })
        })
        .unwrap_or(false);
    if !should_save {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _lock = SETTINGS_UPDATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(state) = app.try_state::<std::sync::Mutex<AppState>>() else {
            return;
        };
        let updated = {
            let Ok(mut guard) = state.lock() else {
                return;
            };
            if guard.settings.window_position != "remember" {
                return;
            }
            if guard.settings.last_window_x == Some(x) && guard.settings.last_window_y == Some(y) {
                return;
            }
            guard.settings.last_window_x = Some(x);
            guard.settings.last_window_y = Some(y);
            guard.settings.clone()
        };
        if let Err(err) = save(&updated) {
            eprintln!("窗口位置保存失败: {err}");
        }
    });
}

fn require_history_limit(value: u32, lang: &str) -> Result<u32, String> {
    match value {
        200 | 500 | 1000 => Ok(value),
        _ => Err(say(
            lang,
            "保留条数只能是 200、500 或 1000",
            "History size must be 200, 500, or 1000",
        )),
    }
}

fn normalize_language(language: &str) -> Result<String, String> {
    match language {
        "zh-CN" | "en" => Ok(language.to_string()),
        _ => Err("语言只能是简体中文或英语".into()),
    }
}

pub(crate) fn is_ignored_app(list: &[String], exe: &str) -> bool {
    let key = exe_key(exe);
    !key.is_empty() && list.iter().any(|name| exe_key(name) == key)
}

fn normalize_ignored(names: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for name in names {
        let name = name.trim();
        if name.is_empty()
            || exe_key(name).is_empty()
            || name.chars().any(|ch| ch.is_control() || matches!(ch, '\\' | '/' | ':' | '*'))
        {
            continue;
        }
        let stored = if name.to_ascii_lowercase().ends_with(".exe") {
            name.to_string()
        } else {
            format!("{name}.exe")
        };
        if out.iter().any(|item: &String| exe_key(item) == exe_key(&stored)) {
            continue;
        }
        out.push(stored);
    }
    out
}

fn exe_key(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

fn say(lang: &str, zh: &str, en: &str) -> String {
    if lang == "en" { en.to_string() } else { zh.to_string() }
}

fn normalize_shortcut(raw: &str, lang: &str) -> Result<String, String> {
    let prepared = prepare_shortcut(raw);
    let shortcut: Shortcut = prepared
        .parse()
        .map_err(|_| say(lang, &format!("无法识别快捷键 {raw}"), &format!("Could not read shortcut {raw}")))?;
    if shortcut.mods.is_empty() {
        return Err(say(lang, "请至少带上 Ctrl、Alt、Shift 或 Win", "Include Ctrl, Alt, Shift, or Win"));
    }
    if shortcut.key == Code::Escape {
        return Err(say(lang, "Esc 用来关闭窗口，不能用作快捷键", "Esc closes the window and cannot be a shortcut"));
    }
    Ok(friendly(&shortcut))
}

fn prepare_shortcut(raw: &str) -> String {
    raw.split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| match part.to_ascii_lowercase().as_str() {
            "win" | "windows" | "meta" | "super" => "Super".to_string(),
            "ctrl" | "control" => "Ctrl".to_string(),
            "alt" | "option" => "Alt".to_string(),
            "shift" => "Shift".to_string(),
            _ => part.to_string(),
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn friendly(shortcut: &Shortcut) -> String {
    let mut parts = Vec::new();
    if shortcut.mods.contains(Modifiers::CONTROL) {
        parts.push("Ctrl".to_string());
    }
    if shortcut.mods.contains(Modifiers::ALT) {
        parts.push("Alt".to_string());
    }
    if shortcut.mods.contains(Modifiers::SHIFT) {
        parts.push("Shift".to_string());
    }
    if shortcut.mods.contains(Modifiers::SUPER) {
        parts.push("Win".to_string());
    }
    parts.push(key_label(shortcut.key));
    parts.join("+")
}

fn key_label(key: Code) -> String {
    let short = match key {
        Code::ArrowUp => "Up",
        Code::ArrowDown => "Down",
        Code::ArrowLeft => "Left",
        Code::ArrowRight => "Right",
        Code::Escape => "Esc",
        Code::KeyA => "A",
        Code::KeyB => "B",
        Code::KeyC => "C",
        Code::KeyD => "D",
        Code::KeyE => "E",
        Code::KeyF => "F",
        Code::KeyG => "G",
        Code::KeyH => "H",
        Code::KeyI => "I",
        Code::KeyJ => "J",
        Code::KeyK => "K",
        Code::KeyL => "L",
        Code::KeyM => "M",
        Code::KeyN => "N",
        Code::KeyO => "O",
        Code::KeyP => "P",
        Code::KeyQ => "Q",
        Code::KeyR => "R",
        Code::KeyS => "S",
        Code::KeyT => "T",
        Code::KeyU => "U",
        Code::KeyV => "V",
        Code::KeyW => "W",
        Code::KeyX => "X",
        Code::KeyY => "Y",
        Code::KeyZ => "Z",
        Code::Digit0 => "0",
        Code::Digit1 => "1",
        Code::Digit2 => "2",
        Code::Digit3 => "3",
        Code::Digit4 => "4",
        Code::Digit5 => "5",
        Code::Digit6 => "6",
        Code::Digit7 => "7",
        Code::Digit8 => "8",
        Code::Digit9 => "9",
        Code::F1 => "F1",
        Code::F2 => "F2",
        Code::F3 => "F3",
        Code::F4 => "F4",
        Code::F5 => "F5",
        Code::F6 => "F6",
        Code::F7 => "F7",
        Code::F8 => "F8",
        Code::F9 => "F9",
        Code::F10 => "F10",
        Code::F11 => "F11",
        Code::F12 => "F12",
        Code::Space => "Space",
        Code::Tab => "Tab",
        Code::Enter => "Enter",
        Code::Backspace => "Backspace",
        Code::Delete => "Delete",
        Code::Minus => "Minus",
        Code::Equal => "Equal",
        _ => "",
    };
    if short.is_empty() {
        key.to_string()
    } else {
        short.to_string()
    }
}

fn binds(shortcut: &Shortcut, configured: &str) -> bool {
    let Ok(wanted) = prepare_shortcut(configured).parse::<Shortcut>() else {
        return false;
    };
    shortcut.mods == wanted.mods && shortcut.key == wanted.key
}

fn sync_shortcuts(
    app: &AppHandle,
    previous: &Settings,
    next: &Settings,
    restore_previous: bool,
) -> Result<(), String> {
    if !shortcuts_available() {
        return Err("全局快捷键服务未初始化".into());
    }
    let keep = [&next.summon_shortcut, &next.capture_shortcut];
    let shortcuts = app.global_shortcut();
    for old in [&previous.summon_shortcut, &previous.capture_shortcut] {
        if keep.contains(&old) {
            continue;
        }
        let Ok(parsed) = parse_hotkey(old) else {
            continue;
        };
        if shortcuts.is_registered(parsed) {
            shortcuts
                .unregister(parsed)
                .map_err(|err| format!("无法取消 {old}: {err}"))?;
        }
    }
    if let Err(err) = register_user_shortcuts(app, next) {
        rollback_shortcuts(app, previous, next, restore_previous);
        return Err(err);
    }
    Ok(())
}

fn rollback_shortcuts(
    app: &AppHandle,
    previous: &Settings,
    next: &Settings,
    restore_previous: bool,
) {
    if !shortcuts_available() {
        return;
    }
    let shortcuts = app.global_shortcut();
    let prev = [&previous.summon_shortcut, &previous.capture_shortcut];
    for added in [&next.summon_shortcut, &next.capture_shortcut] {
        let Ok(parsed) = parse_hotkey(added) else {
            continue;
        };
        if (!restore_previous || !prev.contains(&added)) && shortcuts.is_registered(parsed) {
            let _ = shortcuts.unregister(parsed);
        }
    }
    if restore_previous {
        let _ = register_user_shortcuts(app, previous);
    }
}

fn unregister_user_shortcuts(app: &AppHandle, settings: &Settings) -> Result<(), String> {
    if !shortcuts_available() {
        return Ok(());
    }
    let shortcuts = app.global_shortcut();
    for shortcut in [&settings.summon_shortcut, &settings.capture_shortcut] {
        let Ok(parsed) = parse_hotkey(shortcut) else {
            continue;
        };
        if shortcuts.is_registered(parsed) {
            shortcuts
                .unregister(parsed)
                .map_err(|err| format!("无法取消 {shortcut}: {err}"))?;
        }
    }
    Ok(())
}

fn apply_launch(app: &AppHandle, enabled: bool) -> Result<(), String> {
    if cfg!(debug_assertions) {
        let _ = (app, enabled);
        return Ok(());
    }
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey(AUTOSTART_RUN_KEY)
        .map_err(|err| format!("开机自启设置失败: {err}"))?;
    let names = autostart_value_names(&app.package_info().name);
    if enabled {
        let exe = std::env::current_exe().map_err(|err| format!("无法定位程序: {err}"))?;
        let command = autostart_command(&exe.display().to_string());
        key.set_value(&names.write, &command)
            .map_err(|err| format!("开机自启设置失败: {err}"))?;
    } else if let Err(err) = key.delete_value(&names.write) {
        if err.kind() != std::io::ErrorKind::NotFound {
            return Err(format!("开机自启设置失败: {err}"));
        }
    }
    for name in names.remove {
        if let Err(err) = key.delete_value(name) {
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("开机自启设置失败: {err}"));
            }
        }
    }
    Ok(())
}

const AUTOSTART_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

struct AutostartNames {
    write: String,
    remove: Vec<&'static str>,
}

/// 写入名和插件用的产品名一致。大小写不同的旧名字在 Windows 上是同一项，不能写完再删。
fn autostart_value_names(primary: &str) -> AutostartNames {
    let remove = ["dogear", "Dogear"]
        .into_iter()
        .filter(|name| !name.eq_ignore_ascii_case(primary))
        .collect();
    AutostartNames {
        write: primary.to_string(),
        remove,
    }
}

/// 路径加引号，再带 `--autostart`。否则 `C:\Program Files\...` 会被空格拆开，开机起不来。
pub(crate) fn autostart_command(exe: &str) -> String {
    format!("\"{exe}\" --autostart")
}

fn reapply_effect(app: &AppHandle, reduce_transparency: bool) -> Result<(), String> {
    let Some(window) = app.get_webview_window("main") else {
        return Err("缺少主窗口".into());
    };
    let effect = crate::effects::apply(&window, reduce_transparency);
    if let Some(state) = app.try_state::<std::sync::Mutex<AppState>>() {
        if let Ok(mut guard) = state.lock() {
            guard.effect = effect.clone();
        }
    }
    let _ = app.emit("effect-changed", &effect);
    Ok(())
}

fn save(settings: &Settings) -> Result<(), String> {
    let path = settings_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("无法创建设置目录: {err}"))?;
    }
    let text = serde_json::to_string_pretty(settings).map_err(|err| format!("无法保存设置: {err}"))?;
    crate::images::write_atomic(&path, text.as_bytes()).map_err(|err| format!("无法写入设置: {err}"))
}

fn settings_path() -> Result<PathBuf, String> {
    let appdata = std::env::var("APPDATA").map_err(|_| "找不到 APPDATA".to_string())?;
    Ok(PathBuf::from(appdata).join("Dogear").join("settings.json"))
}

#[cfg(test)]
mod tests {
    use super::{
        autostart_command, autostart_value_names, is_ignored_app, merge, normalize_ignored,
        normalize_loaded, normalize_shortcut, parse_hotkey, Settings, SettingsPatch,
    };
    use tauri_plugin_global_shortcut::{Code, Modifiers};

    #[test]
    fn normalizes_modifier_order_and_case() {
        assert_eq!(normalize_shortcut("shift+alt+v", "zh-CN").unwrap(), "Alt+Shift+V");
        assert_eq!(normalize_shortcut("win+c", "zh-CN").unwrap(), "Win+C");
        let parsed = parse_hotkey("Win+Shift+V").expect("Win 修饰键必须能转为可注册热键");
        assert!(parsed.mods.contains(Modifiers::SUPER));
        assert!(parsed.mods.contains(Modifiers::SHIFT));
        assert_eq!(parsed.key, Code::KeyV);
    }

    #[test]
    fn rejects_bare_keys_escape_and_duplicates() {
        assert!(normalize_shortcut("V", "zh-CN").is_err());
        assert!(normalize_shortcut("Ctrl+Esc", "zh-CN").is_err());
        let current = Settings::default();
        let err = merge(
            current,
            SettingsPatch {
                capture_shortcut: Some("Alt+V".into()),
                ..SettingsPatch::default()
            },
        );
        assert!(err.is_err());
    }

    #[test]
    fn auto_hide_turns_pin_off() {
        let current = Settings { pinned: true, ..Settings::default() };

        let next = merge(
            current,
            SettingsPatch {
                auto_hide: Some(true),
                ..SettingsPatch::default()
            },
        )
        .unwrap();
        assert!(next.auto_hide);
        assert!(!next.pinned);

        assert!(!normalize_loaded(Settings { auto_hide: true, pinned: true, ..Settings::default() }).pinned);



    }

    #[test]
    fn missing_auto_hide_stays_off() {
        let settings: Settings = serde_json::from_str(r#"{"theme":"dark"}"#).unwrap();
        assert!(!settings.auto_hide);
        assert!(!settings.pinned);
        assert!(!settings.guide_seen);
        assert_eq!(settings.theme, "dark");
        assert!(settings.show_source);
    }

    #[test]
    fn ignored_apps_match_exe_names() {
        let list = normalize_ignored(vec![
            "WeChat".into(),
            "wechat.exe".into(),
            "Code.EXE".into(),
            ".exe".into(),
            "  .EXE  ".into(),
            r"C:\Program Files\App\a.exe".into(),
        ]);
        assert_eq!(list, vec!["WeChat.exe".to_string(), "Code.EXE".to_string()]);
        assert!(is_ignored_app(&list, "wechat.exe"));
        assert!(is_ignored_app(&list, "CODE.exe"));
        assert!(!is_ignored_app(&list, "notepad.exe"));
    }

    #[test]
    fn history_limit_only_allows_three_sizes() {
        let err = merge(
            Settings::default(),
            SettingsPatch {
                history_limit: Some(300),
                ..SettingsPatch::default()
            },
        );
        assert!(err.is_err());
        let next = merge(
            Settings::default(),
            SettingsPatch {
                history_limit: Some(500),
                ..SettingsPatch::default()
            },
        )
        .unwrap();
        assert_eq!(next.history_limit, 500);
        assert!(!normalize_loaded(Settings { auto_hide: true, pinned: true, ..Settings::default() }).pinned);
        let loaded = Settings { history_limit: 0, ..Settings::default() };
        assert_eq!(normalize_loaded(loaded).history_limit, 200);
    }

    #[test]
    fn autostart_command_quotes_paths_that_contain_spaces() {
        let command = autostart_command(r"C:\Program Files\Dogear\dogear.exe");
        assert_eq!(command, r#""C:\Program Files\Dogear\dogear.exe" --autostart"#);
        assert!(command.starts_with('"'));
        assert!(command.contains("--autostart"));
        assert!(!command.starts_with(r"C:\Program "));
    }

    #[test]
    fn autostart_name_matches_the_product_and_does_not_delete_itself() {
        let dogear = autostart_value_names("dogear");
        assert_eq!(dogear.write, "dogear");
        assert!(dogear.remove.iter().all(|name| !name.eq_ignore_ascii_case("dogear")));

        let product = autostart_value_names("Dogear");
        assert_eq!(product.write, "Dogear");
        assert!(product.remove.iter().all(|name| !name.eq_ignore_ascii_case("Dogear")));
    }

    #[test]
    fn window_position_only_allows_supported_modes() {
        let missing: Settings = serde_json::from_str(r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(missing.window_position, "center");

        let err = merge(
            Settings::default(),
            SettingsPatch {
                window_position: Some("top-left".into()),
                ..SettingsPatch::default()
            },
        );
        assert!(err.is_err());

        for mode in ["cursor", "center", "bottom-right", "remember"] {
            let next = merge(
                Settings::default(),
                SettingsPatch {
                    window_position: Some(mode.into()),
                    ..SettingsPatch::default()
                },
            )
            .unwrap();
            assert_eq!(next.window_position, mode);
        }

        let invalid_loaded = Settings {
            window_position: "unknown".into(),
            ..Settings::default()
        };
        assert_eq!(normalize_loaded(invalid_loaded).window_position, "center");
    }
}
