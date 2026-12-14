use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, RegisterClassW,
    TranslateMessage, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE,
    WNDCLASSW,
};

use crate::clipboard::{self, ClipboardRead};
use crate::detect::Detection;
use crate::state::{self, AppState, Clip};

pub const HISTORY_LIMIT: usize = 200;
/// 连着复制时先在后台记完，界面大约每 50 毫秒合并刷新一次。
const FLUSH_AFTER: Duration = Duration::from_millis(50);

static APP: OnceLock<AppHandle> = OnceLock::new();
static CHANGES: OnceLock<Sender<ClipStep>> = OnceLock::new();

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ClipStep {
    clip: Clip,
    removed_ids: Vec<i64>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ClipsChanged {
    steps: Vec<ClipStep>,
}

pub fn start(app: AppHandle) {
    let (tx, rx) = mpsc::channel();
    let _ = CHANGES.set(tx);
    let emitter = app.clone();
    std::thread::spawn(move || flush_loop(emitter, rx));
    let _ = APP.set(app);
    std::thread::spawn(|| {
        if let Err(err) = unsafe { listen_loop() } {
            eprintln!("剪切板监听启动失败: {err}");
        }
    });
}

/// 记录马上做完。界面通知攒一小段时间，避免每来一条就把窗口重画一遍。
fn flush_loop(app: AppHandle, rx: Receiver<ClipStep>) {
    while let Ok(first) = rx.recv() {
        let mut steps = vec![first];
        let deadline = Instant::now() + FLUSH_AFTER;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match rx.recv_timeout(remaining) {
                Ok(step) => steps.push(step),
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    publish(&app, steps);
                    return;
                }
            }
        }
        publish(&app, steps);
    }
}

/// 发出去之前再读一次当前记录。识别可能在这几十毫秒里已经做完，不能把刚入库时的「正在识别」发出去；
/// 若某条记录在 50ms 批处理窗口内已被删除或清空，必须过滤掉，避免在界面里复活为幽灵记录。
fn publish(app: &AppHandle, steps: Vec<ClipStep>) {
    let (live_steps, orphan_removed) = if let Some(state) = app.try_state::<Mutex<AppState>>() {
        if let Ok(guard) = state.lock() {
            reconcile_steps(steps, &guard.clips)
        } else {
            (steps, Vec::new())
        }
    } else {
        (steps, Vec::new())
    };
    if !orphan_removed.is_empty() {
        crate::panel::notify_pruned(app, orphan_removed);
    }
    if !live_steps.is_empty() {
        let _ = app.emit("clips-changed", &ClipsChanged { steps: live_steps });
    }
}

fn reconcile_steps(steps: Vec<ClipStep>, current_clips: &[Clip]) -> (Vec<ClipStep>, Vec<i64>) {
    let mut live_steps = Vec::with_capacity(steps.len());
    let mut orphan_removed = Vec::new();
    for mut step in steps {
        if let Some(current) = current_clips.iter().find(|clip| clip.id == step.clip.id) {
            step.clip = current.clone();
            live_steps.push(step);
        } else {
            for id in step.removed_ids {
                if !current_clips.iter().any(|clip| clip.id == id) && !orphan_removed.contains(&id) {
                    orphan_removed.push(id);
                }
            }
        }
    }
    (live_steps, orphan_removed)
}

fn notify(step: ClipStep) {
    let Some(tx) = CHANGES.get() else {
        return;
    };
    let _ = tx.send(step);
}

unsafe fn listen_loop() -> Result<(), String> {
    let instance = GetModuleHandleW(None).map_err(|err| err.to_string())?;
    let class_name = w!("DogearClipboardListener");
    let window_class = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: instance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassW(&window_class);
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        class_name,
        w!(""),
        WINDOW_STYLE::default(),
        0,
        0,
        0,
        0,
        Some(HWND_MESSAGE),
        None,
        Some(instance.into()),
        None,
    )
    .map_err(|err| err.to_string())?;
    struct ListenerGuard(HWND);
    impl Drop for ListenerGuard {
        fn drop(&mut self) {
            clipboard::set_owner_hwnd(0);
            unsafe {
                let _ = RemoveClipboardFormatListener(self.0);
                let _ = DestroyWindow(self.0);
            }
        }
    }

    if let Err(err) = AddClipboardFormatListener(hwnd) {
        let _ = DestroyWindow(hwnd);
        return Err(err.to_string());
    }
    let _guard = ListenerGuard(hwnd);
    clipboard::set_owner_hwnd(hwnd.0 as isize);

    let mut message = MSG::default();
    while GetMessageW(&mut message, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&message);
        DispatchMessageW(&message);
    }
    Ok(())
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        if let Some(app) = APP.get() {
            on_clipboard(app);
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn on_clipboard(app: &AppHandle) {
    if clipboard::is_own_clipboard_sequence() || recording_paused(app) {
        return;
    }
    // 在读取和慢速 PNG 编码之前先采来源进程，避免期间切换窗口导致忽略名单失效或归属错位。
    let source = clipboard::source_exe();
    if source.as_deref().is_some_and(|name| source_ignored(app, name)) {
        return;
    }
    match clipboard::read() {
        ClipboardRead::Text(text) => record_text(app, text, source),
        ClipboardRead::Image(image) => {
            if clipboard::is_self_image(&image.hash) {
                return;
            }
            record_image_unchecked(app, &image.png, &image.hash, source);
        }
        ClipboardRead::Ignored => {
            eprintln!("已跳过一条剪切板内容（敏感标记或超出长度上限），未记录正文");
        }
        ClipboardRead::Empty => {}
    }
}

pub(crate) fn record_image(app: &AppHandle, png: &[u8], hash: &str, source: Option<String>) {
    if source.as_deref().is_some_and(|name| source_ignored(app, name)) {
        return;
    }
    record_image_unchecked(app, png, hash, source);
}

fn record_image_unchecked(app: &AppHandle, png: &[u8], hash: &str, source: Option<String>) {
    let Some(state) = app.try_state::<Mutex<AppState>>() else {
        return;
    };
    let now = state::now_ms();

    // 整个图片保存、状态更新、落库与淘汰删除在 MUTATION 内串行化，防止并发删除误删刚落盘的图片。
    let _mutation = crate::storage::lock_mutation();
    let touched = {
        let Ok(mut guard) = state.lock() else {
            return;
        };
        touch_existing_image(&mut guard, hash, now, source.as_deref())
    };
    if let Some(updated) = touched {
        let file_ok = updated
            .file_path
            .as_deref()
            .is_some_and(|p| std::path::Path::new(p).is_file());
        let thumb_ok = updated
            .thumb_path
            .as_deref()
            .is_some_and(|p| std::path::Path::new(p).is_file());
        if !file_ok || !thumb_ok {
            if let Err(err) = crate::images::save(app, png, hash) {
                eprintln!("补写缺失的剪切板图片失败: {err}");
            }
        }
        crate::storage::touch_clip(updated.id, now, updated.source_app.as_deref());
        drop(_mutation);
        eprintln!("剪切板图片已存在，挪到最前");
        notify(ClipStep {
            clip: updated,
            removed_ids: Vec::new(),
        });
        return;
    }

    let saved = match crate::images::save(app, png, hash) {
        Ok(saved) => saved,
        Err(err) => {
            eprintln!("剪切板图片落盘失败: {err}");
            return;
        }
    };

    let Ok(mut guard) = state.lock() else {
        return;
    };
    let id = guard.next_id;
    let ocr_auto = guard.settings.ocr_auto;
    guard.next_id += 1;
    guard.clips.insert(
        0,
        Clip {
            id,
            content: String::new(),
            created_at: now,
            kind: "image".into(),
            language: None,
            file_path: Some(saved.path.to_string_lossy().into_owned()),
            thumb_path: Some(saved.thumb_path.to_string_lossy().into_owned()),
            hash: Some(hash.to_string()),
            width: Some(saved.width),
            height: Some(saved.height),
            ocr_status: if ocr_auto { "pending" } else { "none" }.into(),
            ocr_text: None,
            ocr_lang: None,
            pinned: false,
            source_app: source,
        },
    );
    let (removed_ids, evicted_hashes) = trim_history(&mut guard);
    let clip = guard.clips.first().cloned();
    drop(guard);

    eprintln!("已记录剪切板图片，{}×{}", saved.width, saved.height);
    if let Some(clip) = clip {
        crate::storage::save_step(&clip, &removed_ids);
        crate::images::remove_hashes(app, &evicted_hashes);
        drop(_mutation);
        notify(ClipStep { clip, removed_ids });
    }
    if ocr_auto {
        crate::ocr::enqueue(id);
    }
}

fn touch_existing_image(
    guard: &mut AppState,
    hash: &str,
    now: i64,
    source: Option<&str>,
) -> Option<Clip> {
    let index = guard
        .clips
        .iter()
        .position(|clip| clip.kind == "image" && clip.hash.as_deref() == Some(hash))?;
    {
        let existing = &mut guard.clips[index];
        existing.created_at = now;
        if let Some(name) = source {
            existing.source_app = Some(name.to_string());
        }
    }
    if index > 0 {
        guard.clips[..=index].rotate_right(1);
    }
    guard.clips.first().cloned()
}

fn record_text(app: &AppHandle, text: String, source: Option<String>) {
    if clipboard::is_self_write(&text) {
        return;
    }
    let Some(state) = app.try_state::<Mutex<AppState>>() else {
        return;
    };
    // 哈希和类型判断放在拿锁之前，避免窗口线程为了读列表干等。
    let digest = crate::images::hash(text.as_bytes());
    let detected = crate::detect::classify(&text);
    let now = state::now_ms();
    let _mutation = crate::storage::lock_mutation();
    let Ok(mut guard) = state.lock() else {
        return;
    };
    let (step, evicted_hashes, is_duplicate) =
        insert_text(&mut guard, text, now, digest, detected, source);
    let chars = step.clip.content.chars().count();
    let kind = step.clip.kind.clone();
    drop(guard);
    if is_duplicate {
        crate::storage::touch_clip(step.clip.id, now, step.clip.source_app.as_deref());
    } else {
        crate::storage::save_step(&step.clip, &step.removed_ids);
        crate::images::remove_hashes(app, &evicted_hashes);
    }
    drop(_mutation);
    eprintln!("已记录剪切板文本，长度 {chars} 字，类型 {kind}");
    notify(step);
}

fn insert_text(
    guard: &mut AppState,
    text: String,
    now: i64,
    digest: String,
    detected: Detection,
    source: Option<String>,
) -> (ClipStep, Vec<String>, bool) {
    if let Some(index) = guard.clips.iter().position(|clip| {
        clip.kind != "image" && clip.hash.as_deref() == Some(digest.as_str()) && clip.content == text
    }) {
        {
            let existing = &mut guard.clips[index];
            existing.created_at = now;
            if source.is_some() {
                existing.source_app = source;
            }
        }
        if index > 0 {
            guard.clips[..=index].rotate_right(1);
        }
        let clip = guard.clips[0].clone();
        return (
            ClipStep {
                clip,
                removed_ids: Vec::new(),
            },
            Vec::new(),
            true,
        );
    }
    let mut clip = Clip::text(
        guard.next_id,
        text,
        now,
        detected.kind.to_string(),
        detected.language.map(str::to_string),
    );
    clip.hash = Some(digest);
    clip.source_app = source;
    guard.next_id += 1;
    guard.clips.insert(0, clip.clone());
    let (removed_ids, evicted_hashes) = trim_history(guard);
    (ClipStep { clip, removed_ids }, evicted_hashes, false)
}

fn source_ignored(app: &AppHandle, exe: &str) -> bool {
    let ignored = app
        .try_state::<Mutex<AppState>>()
        .and_then(|state| {
            state
                .lock()
                .ok()
                .map(|guard| crate::settings::is_ignored_app(&guard.settings.ignored_apps, exe))
        })
        .unwrap_or(false);
    if ignored {
        eprintln!("已跳过忽略名单中的程序: {exe}");
    }
    ignored
}

fn recording_paused(app: &AppHandle) -> bool {
    app.try_state::<Mutex<AppState>>()
        .and_then(|state| state.lock().ok().map(|guard| guard.settings.pause_recording))
        .unwrap_or(false)
}

fn trim_history(guard: &mut AppState) -> (Vec<i64>, Vec<String>) {
    let limit = guard.settings.history_limit as usize;
    let unpinned_count = guard.clips.iter().filter(|clip| !clip.pinned).count();
    let mut need = unpinned_count.saturating_sub(limit);
    if need == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut removed = Vec::new();
    let mut index = guard.clips.len();
    while index > 0 && need > 0 {
        index -= 1;
        if guard.clips[index].pinned {
            continue;
        }
        removed.push(guard.clips.remove(index));
        need -= 1;
    }
    let removed_ids: Vec<i64> = removed.iter().map(|clip| clip.id).collect();
    let evicted_hashes = state::unused_image_hashes(
        &guard.clips,
        removed
            .iter()
            .filter(|clip| clip.kind == "image")
            .filter_map(|clip| clip.hash.as_deref()),
    );
    (removed_ids, evicted_hashes)
}

/// 把上限调小之后，丢掉多出来的未收藏记录。
pub(crate) fn apply_history_limit(app: &AppHandle) {
    let Some(state) = app.try_state::<Mutex<AppState>>() else {
        return;
    };
    let _mutation = crate::storage::lock_mutation();
    let Ok(mut guard) = state.lock() else {
        return;
    };
    let (removed_ids, hashes) = trim_history(&mut guard);
    drop(guard);
    if removed_ids.is_empty() {
        return;
    }
    crate::storage::delete_saved(&removed_ids);
    crate::images::remove_hashes(app, &hashes);
    drop(_mutation);
    crate::panel::notify_pruned(app, removed_ids);
}

#[cfg(test)]
mod tests {
    use super::{insert_text, trim_history, HISTORY_LIMIT};
    use crate::detect::classify;
    use crate::images::hash;
    use crate::state::{AppState, Clip};

    fn store(guard: &mut AppState, text: &str, now: i64) -> i64 {
        let (step, _, _) = insert_text(
            guard,
            text.to_string(),
            now,
            hash(text.as_bytes()),
            classify(text),
            None,
        );
        step.clip.id
    }

    #[test]
    fn duplicate_text_moves_to_front_and_keeps_id() {
        let mut guard = AppState::default();
        let first = store(&mut guard, "alpha", 1);
        let second = store(&mut guard, "beta", 2);
        let again = store(&mut guard, "alpha", 3);
        assert_eq!(again, first);
        assert_eq!(guard.clips[0].id, first);
        assert_eq!(guard.clips[0].created_at, 3);
        assert_eq!(guard.clips[1].id, second);
        assert_eq!(guard.clips.len(), 2);
    }

    #[test]
    fn history_drops_the_oldest_past_the_limit() {
        let mut guard = AppState::default();
        let mut oldest = 0;
        for index in 0..HISTORY_LIMIT {
            let id = store(&mut guard, &format!("item-{index}"), index as i64);
            if index == 0 {
                oldest = id;
            }
        }
        let removed = {
            let digest = hash(b"newer");
            let (step, _, _) =
                insert_text(&mut guard, "newer".into(), 999, digest, classify("newer"), None);
            step.removed_ids
        };
        assert_eq!(removed, vec![oldest]);
        assert_eq!(guard.clips.len(), HISTORY_LIMIT);
        assert_eq!(guard.clips[0].content, "newer");
        assert!(guard.clips.iter().all(|clip: &Clip| clip.id != oldest));
        assert!(trim_history(&mut guard).0.is_empty());
    }

    #[test]
    fn evicting_image_reports_its_hash_for_cleanup() {
        let mut guard = AppState::default();
        guard.clips.push(Clip {
            id: 1,
            content: String::new(),
            created_at: 1,
            kind: "image".into(),
            language: None,
            file_path: Some("old.png".into()),
            thumb_path: Some("old-thumb.png".into()),
            hash: Some("old-img-hash".into()),
            width: Some(10),
            height: Some(10),
            ocr_status: "none".into(),
            ocr_text: None,
            ocr_lang: None,
            pinned: false,
            source_app: None,
        });
        guard.next_id = 2;
        for index in 1..HISTORY_LIMIT {
            store(&mut guard, &format!("item-{index}"), index as i64);
        }
        let digest = hash(b"overflow");
        let (step, evicted_hashes, is_dup) =
            insert_text(&mut guard, "overflow".into(), 999, digest, classify("overflow"), None);
        assert!(!is_dup);
        assert_eq!(step.removed_ids, vec![1]);
        assert_eq!(evicted_hashes, vec!["old-img-hash".to_string()]);
    }

    #[test]
    fn smaller_limit_drops_the_oldest_unpinned_item() {
        let mut guard = AppState::default();
        guard.settings.history_limit = 2;
        let oldest = store(&mut guard, "oldest", 1);
        let kept = store(&mut guard, "kept", 2);
        guard
            .clips
            .iter_mut()
            .find(|clip| clip.id == kept)
            .unwrap()
            .pinned = true;
        // 收藏不占未收藏上限：此时未收藏为 oldest、newest（共 2 条），均保留。
        let newest = store(&mut guard, "newest", 3);
        let ids: Vec<i64> = guard.clips.iter().map(|clip| clip.id).collect();
        assert!(ids.contains(&oldest));
        assert!(ids.contains(&kept));
        assert!(ids.contains(&newest));

        // 再新增第 3 条未收藏记录，应仅淘汰最早的未收藏 oldest，收藏 kept 保持不变。
        let third = store(&mut guard, "third", 4);
        let ids: Vec<i64> = guard.clips.iter().map(|clip| clip.id).collect();
        assert!(!ids.contains(&oldest));
        assert!(ids.contains(&kept));
        assert!(ids.contains(&newest));
        assert!(ids.contains(&third));
        assert!(guard.clips.iter().any(|clip| clip.id == kept && clip.pinned));
    }

    #[test]
    fn reconcile_steps_drops_deleted_clips_and_keeps_evicted_ids() {
        let alive = Clip::text(2, "alive".into(), 20, "text".into(), None);
        let mut updated_alive = alive.clone();
        updated_alive.ocr_status = "done".into();
        let deleted = Clip::text(3, "deleted".into(), 30, "text".into(), None);
        let steps = vec![
            super::ClipStep {
                clip: alive,
                removed_ids: vec![],
            },
            super::ClipStep {
                clip: deleted,
                removed_ids: vec![1],
            },
        ];
        let (live, orphan_removed) = super::reconcile_steps(steps, &[updated_alive]);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].clip.id, 2);
        assert_eq!(live[0].clip.ocr_status, "done");
        assert_eq!(orphan_removed, vec![1]);
    }
}
