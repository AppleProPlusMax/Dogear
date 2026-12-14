use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::effects::EffectState;
use crate::settings::Settings;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Clip {
    pub id: i64,
    pub content: String,
    pub created_at: i64,
    pub kind: String,
    pub language: Option<String>,
    /// 图片原图的本地路径，文本条目为空。
    #[serde(skip)]
    pub file_path: Option<String>,
    #[serde(skip)]
    pub thumb_path: Option<String>,
    /// 内容哈希，文字和图片都用来去重。
    #[serde(skip)]
    pub hash: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// none / pending / done / empty / failed
    pub ocr_status: String,
    pub ocr_text: Option<String>,
    pub ocr_lang: Option<String>,
    /// 收藏。收藏项不会被历史上限自动清掉。
    pub pinned: bool,
    /// 复制来源进程名，例如 `Code.exe`。
    pub source_app: Option<String>,
}

impl Clip {
    pub fn text(id: i64, content: String, created_at: i64, kind: String, language: Option<String>) -> Self {
        Self {
            id,
            content,
            created_at,
            kind,
            language,
            file_path: None,
            thumb_path: None,
            hash: None,
            width: None,
            height: None,
            ocr_status: "none".into(),
            ocr_text: None,
            ocr_lang: None,
            pinned: false,
            source_app: None,
        }
    }
}

pub struct AppState {
    pub clips: Vec<Clip>,
    pub next_id: i64,
    pub previous_hwnd: isize,
    pub ignore_blur_until: Option<Instant>,
    /// 顶部空白处开始拖动后的一小段时间。这段里的失焦来自系统拖动，不是点到了外面。
    pub drag_blur_until: Option<Instant>,
    pub effect: EffectState,
    pub settings: Settings,
    /// 正在录制新快捷键。这段时间里用户快捷键先卸掉，避免按下时把窗口关掉。
    pub shortcut_capture: bool,
    /// 正在框选截图。这段失焦来自截图层，不是用户点到了外面。
    pub capture_active: bool,
}

impl AppState {
    /// 只延长、不缩短失焦宽限期，避免较短窗口（如 400ms）覆盖较长窗口（如截图后 800ms）。
    pub fn extend_ignore_blur(&mut self, duration: Duration) {
        let target = Instant::now() + duration;
        self.ignore_blur_until = Some(match self.ignore_blur_until {
            Some(existing) => existing.max(target),
            None => target,
        });
    }

    pub fn blur_grace_active(&self) -> bool {
        self.ignore_blur_until
            .is_some_and(|until| Instant::now() < until)
    }

    pub fn extend_drag_blur(&mut self, duration: Duration) {
        let target = Instant::now() + duration;
        self.drag_blur_until = Some(match self.drag_blur_until {
            Some(existing) => existing.max(target),
            None => target,
        });
    }

    pub fn drag_blur_active(&self) -> bool {
        self.drag_blur_until
            .is_some_and(|until| Instant::now() < until)
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            clips: Vec::new(),
            next_id: 1,
            previous_hwnd: 0,
            ignore_blur_until: None,
            drag_blur_until: None,
            effect: EffectState::unknown(),
            settings: Settings::default(),
            shortcut_capture: false,
            capture_active: false,
        }
    }
}

/// 从候选图片哈希中筛出已不再被任何保留记录引用的去重列表（O(kept + candidates)）。
pub fn unused_image_hashes<'a>(
    kept: &[Clip],
    candidates: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let used: HashSet<&str> = kept
        .iter()
        .filter(|item| item.kind == "image")
        .filter_map(|item| item.hash.as_deref())
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for hash in candidates {
        if !used.contains(hash) && seen.insert(hash) {
            out.push(hash.to_string());
        }
    }
    out
}

pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extend_ignore_blur_never_shortens_active_window() {
        let mut state = AppState::default();
        assert!(!state.blur_grace_active());
        state.extend_ignore_blur(Duration::from_secs(10));
        let long_deadline = state.ignore_blur_until.unwrap();
        state.extend_ignore_blur(Duration::from_millis(50));
        assert_eq!(state.ignore_blur_until, Some(long_deadline));
        assert!(state.blur_grace_active());

        state.extend_drag_blur(Duration::from_secs(10));
        let long_drag = state.drag_blur_until.unwrap();
        state.extend_drag_blur(Duration::from_millis(10));
        assert_eq!(state.drag_blur_until, Some(long_drag));
        assert!(state.drag_blur_active());
    }

    #[test]
    fn unused_image_hashes_deduplicates_and_excludes_kept_images() {
        let mut img = Clip::text(1, String::new(), 1, "image".into(), None);
        img.hash = Some("kept_hash".into());
        let mut txt = Clip::text(2, "hi".into(), 2, "text".into(), None);
        txt.hash = Some("text_hash".into());
        let kept = vec![img, txt];
        let unused = unused_image_hashes(
            &kept,
            ["kept_hash", "gone_a", "gone_a", "text_hash", "gone_b"],
        );
        assert_eq!(unused, vec!["gone_a", "text_hash", "gone_b"]);
    }
}
