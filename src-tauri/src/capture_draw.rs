//! 截图原位标注的数据模型、悬浮工具栏布局、命中检测与抗锯齿软件光栅化器。
//! 本模块保持纯 Rust 无 Win32 句柄依赖，便于完整单元测试。

pub const MIN_EDGE: i32 = 8;
pub use crate::images::MAX_PIXELS;

/// 6 种高辨识度标注颜色（RGB）。
pub const PALETTE: [[u8; 3]; 6] = [
    [240, 68, 56],   // 红
    [247, 144, 9],   // 橙黄
    [23, 178, 106],  // 绿
    [74, 90, 240],   // 蓝（Dogear 强调色）
    [255, 255, 255], // 白
    [29, 29, 31],    // 深炭黑
];

/// 3 档逻辑线宽（像素，运行时按屏幕 DPI 缩放）。
pub const STROKE_PRESETS: [i32; 3] = [2, 4, 8];

/// 3 档逻辑文字字号（像素，运行时按屏幕 DPI 缩放）。
pub const FONT_PRESETS: [i32; 3] = [16, 22, 32];

/// 3 档马赛克格子逻辑边长（像素，运行时按屏幕 DPI 缩放）。
pub const MOSAIC_BLOCK_PRESETS: [i32; 3] = [8, 12, 18];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RectI {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl RectI {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn right(self) -> i32 {
        self.x + self.w
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.h
    }

    pub const fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    pub fn from_points(a: (i32, i32), b: (i32, i32)) -> Option<Self> {
        let x0 = a.0.min(b.0);
        let y0 = a.1.min(b.1);
        let w = (a.0 - b.0).abs();
        let h = (a.1 - b.1).abs();
        if w < 1 || h < 1 {
            return None;
        }
        Some(Self::new(x0, y0, w, h))
    }

    pub fn clamp_to_bounds(self, bounds_w: i32, bounds_h: i32) -> Option<Self> {
        let x0 = self.x.max(0);
        let y0 = self.y.max(0);
        let x1 = self.right().min(bounds_w);
        let y1 = self.bottom().min(bounds_h);
        let w = x1 - x0;
        let h = y1 - y0;
        if w < MIN_EDGE || h < MIN_EDGE {
            return None;
        }
        Some(Self::new(x0, y0, w, h))
    }

    pub fn expand(self, margin: i32, bounds_w: i32, bounds_h: i32) -> Self {
        let x0 = (self.x - margin).max(0);
        let y0 = (self.y - margin).max(0);
        let x1 = (self.right() + margin).min(bounds_w);
        let y1 = (self.bottom() + margin).min(bounds_h);
        Self::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }

    pub fn union(self, other: Self) -> Self {
        if self.w <= 0 || self.h <= 0 {
            return other;
        }
        if other.w <= 0 || other.h <= 0 {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::new(x0, y0, x1 - x0, y1 - y0)
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            None
        } else {
            Some(Self::new(x0, y0, x1 - x0, y1 - y0))
        }
    }

    /// 计算 `self \ cut` 的不相交矩形差集（最多 4 条边带），用于框选拖拽零冗余增量重绘。
    pub fn subtract(self, cut: Self) -> Vec<Self> {
        if self.w <= 0 || self.h <= 0 {
            return Vec::new();
        }
        let Some(c) = self.intersect(cut) else {
            return vec![self];
        };
        let mut out = Vec::with_capacity(4);
        if c.y > self.y {
            out.push(Self::new(self.x, self.y, self.w, c.y - self.y));
        }
        if self.bottom() > c.bottom() {
            out.push(Self::new(
                self.x,
                c.bottom(),
                self.w,
                self.bottom() - c.bottom(),
            ));
        }
        if c.x > self.x {
            out.push(Self::new(self.x, c.y, c.x - self.x, c.h));
        }
        if self.right() > c.right() {
            out.push(Self::new(
                c.right(),
                c.y,
                self.right() - c.right(),
                c.h,
            ));
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorBox {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub scale: f32,
}

impl MonitorBox {
    pub const fn right(self) -> i32 {
        self.x + self.w
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Rect,
    Ellipse,
    Arrow,
    Brush,
    Highlighter,
    Mosaic,
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragHandle {
    Move,
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarAction {
    Tool(Tool),
    Undo,
    Redo,
    Cancel,
    Confirm,
    StrokeSize(usize),
    Color(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolbarButton {
    pub rect: RectI,
    pub action: ToolbarAction,
}

#[derive(Clone, Debug)]
pub struct ToolbarLayout {
    pub main_bar: RectI,
    pub sub_bar: Option<RectI>,
    pub size_badge: RectI,
    pub buttons: Vec<ToolbarButton>,
    pub separators: Vec<(i32, i32, i32)>,
    pub scale: f32,
}

impl ToolbarLayout {
    pub fn hit(&self, px: i32, py: i32) -> Option<ToolbarAction> {
        self.buttons
            .iter()
            .find(|btn| btn.rect.contains(px, py))
            .map(|btn| btn.action)
    }

    pub fn hit_bar(&self, px: i32, py: i32) -> bool {
        self.main_bar.contains(px, py)
            || self.sub_bar.is_some_and(|bar| bar.contains(px, py))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Annotation {
    Brush {
        points: Vec<(i32, i32)>,
        color: [u8; 3],
        width: i32,
    },
    Highlighter {
        points: Vec<(i32, i32)>,
        color: [u8; 3],
        width: i32,
    },
    Rect {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: [u8; 3],
        width: i32,
    },
    Ellipse {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: [u8; 3],
        width: i32,
    },
    Arrow {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: [u8; 3],
        width: i32,
    },
    Mosaic {
        points: Vec<(i32, i32)>,
        radius: i32,
        block: i32,
    },
    Text {
        x: i32,
        y: i32,
        max_w: i32,
        text: String,
        color: [u8; 3],
        font_px: i32,
    },
}

#[derive(Clone, Debug, Default)]
pub struct CanvasState {
    pub items: Vec<Annotation>,
    pub undone: Vec<Annotation>,
}

impl CanvasState {
    pub fn push(&mut self, ann: Annotation) {
        self.undone.clear();
        self.items.push(ann);
    }

    pub fn undo(&mut self) -> bool {
        let Some(last) = self.items.pop() else {
            return false;
        };
        self.undone.push(last);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.undone.pop() else {
            return false;
        };
        self.items.push(next);
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.items.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.undone.is_empty()
    }
}

pub fn monitor_for_rect(
    rect: RectI,
    monitors: &[MonitorBox],
    bounds_w: i32,
    bounds_h: i32,
) -> MonitorBox {
    let cx = rect.x + rect.w / 2;
    let cy = rect.y + rect.h / 2;
    if let Some(mon) = monitors
        .iter()
        .find(|m| cx >= m.x && cx < m.right() && cy >= m.y && cy < m.bottom())
    {
        return *mon;
    }
    let mut best: Option<(i64, MonitorBox)> = None;
    for mon in monitors {
        let ox = (rect.right().min(mon.right()) - rect.x.max(mon.x)).max(0) as i64;
        let oy = (rect.bottom().min(mon.bottom()) - rect.y.max(mon.y)).max(0) as i64;
        let area = ox * oy;
        if area > best.map(|(a, _)| a).unwrap_or(-1) {
            best = Some((area, *mon));
        }
    }
    best.map(|(_, m)| m).unwrap_or(MonitorBox {
        x: 0,
        y: 0,
        w: bounds_w,
        h: bounds_h,
        scale: 1.0,
    })
}

pub fn hit_handle(
    sel: RectI,
    px: i32,
    py: i32,
    scale: f32,
    allow_move: bool,
) -> Option<DragHandle> {
    let r = (7.0 * scale.clamp(1.0, 2.5)).round() as i32;
    let mx = sel.x + sel.w / 2;
    let my = sel.y + sel.h / 2;
    let handles = [
        (sel.x, sel.y, DragHandle::NW),
        (sel.right(), sel.y, DragHandle::NE),
        (sel.x, sel.bottom(), DragHandle::SW),
        (sel.right(), sel.bottom(), DragHandle::SE),
        (mx, sel.y, DragHandle::N),
        (mx, sel.bottom(), DragHandle::S),
        (sel.x, my, DragHandle::W),
        (sel.right(), my, DragHandle::E),
    ];
    for (hx, hy, kind) in handles {
        if (px - hx).abs() <= r && (py - hy).abs() <= r {
            return Some(kind);
        }
    }
    if allow_move && sel.contains(px, py) {
        return Some(DragHandle::Move);
    }
    None
}

pub fn apply_handle_drag(
    orig: RectI,
    handle: DragHandle,
    dx: i32,
    dy: i32,
    bounds_w: i32,
    bounds_h: i32,
) -> RectI {
    if handle == DragHandle::Move {
        let max_x = (bounds_w - orig.w).max(0);
        let max_y = (bounds_h - orig.h).max(0);
        return RectI::new(
            (orig.x + dx).clamp(0, max_x),
            (orig.y + dy).clamp(0, max_y),
            orig.w,
            orig.h,
        );
    }

    let mut x0 = orig.x;
    let mut y0 = orig.y;
    let mut x1 = orig.right();
    let mut y1 = orig.bottom();

    match handle {
        DragHandle::NW => {
            x0 += dx;
            y0 += dy;
        }
        DragHandle::N => {
            y0 += dy;
        }
        DragHandle::NE => {
            x1 += dx;
            y0 += dy;
        }
        DragHandle::E => {
            x1 += dx;
        }
        DragHandle::SE => {
            x1 += dx;
            y1 += dy;
        }
        DragHandle::S => {
            y1 += dy;
        }
        DragHandle::SW => {
            x0 += dx;
            y1 += dy;
        }
        DragHandle::W => {
            x0 += dx;
        }
        DragHandle::Move => unreachable!(),
    }

    let left = x0.min(x1).clamp(0, (bounds_w - MIN_EDGE).max(0));
    let right = x0.max(x1).clamp(left + MIN_EDGE, bounds_w);
    let top = y0.min(y1).clamp(0, (bounds_h - MIN_EDGE).max(0));
    let bottom = y0.max(y1).clamp(top + MIN_EDGE, bounds_h);
    RectI::new(left, top, right - left, bottom - top)
}

pub fn compute_toolbar(
    sel: RectI,
    active_tool: Tool,
    monitors: &[MonitorBox],
    bounds_w: i32,
    bounds_h: i32,
) -> ToolbarLayout {
    let mon = monitor_for_rect(sel, monitors, bounds_w, bounds_h);
    let scale = mon.scale.clamp(1.0, 2.5);
    let s = |v: f32| -> i32 { (v * scale).round().max(1.0) as i32 };

    let pad = s(6.0);
    let gap = s(3.0);
    let btn = s(30.0);
    let confirm_w = s(38.0);
    let sep_w = s(9.0);
    let bar_h = btn + pad * 2;
    let bar_gap = s(8.0);
    let sub_gap = s(6.0);
    let edge_margin = s(8.0);

    // 主工具栏：7 工具 + 分隔 + 撤销/重做 + 分隔 + 取消/完成
    let main_w = pad * 2 + btn * 10 + confirm_w + gap * 10 + sep_w * 2;

    // 次级工具栏：粗细(3) [+ 分隔 + 颜色(6)]
    let has_sub = active_tool != Tool::Select;
    let has_colors = has_sub && active_tool != Tool::Mosaic;
    let dot_btn = s(26.0);
    let sub_h = dot_btn + s(10.0);
    let sub_w = if has_colors {
        pad * 2 + dot_btn * 9 + gap * 8 + sep_w
    } else if has_sub {
        pad * 2 + dot_btn * 3 + gap * 2
    } else {
        0
    };

    let total_stack_h = if has_sub {
        bar_h + sub_gap + sub_h
    } else {
        bar_h
    };

    let mon_left = mon.x + edge_margin;
    let mon_right = (mon.right() - edge_margin).max(mon_left + main_w);
    let mon_top = mon.y + edge_margin;
    let mon_bottom = (mon.bottom() - edge_margin).max(mon_top + total_stack_h);

    let below_y = sel.bottom() + bar_gap;
    let above_main_y = sel.y - bar_gap - bar_h;
    let above_stack_top = if has_sub {
        above_main_y - sub_gap - sub_h
    } else {
        above_main_y
    };

    let (main_y, sub_y) = if below_y + total_stack_h <= mon_bottom {
        (below_y, has_sub.then_some(below_y + bar_h + sub_gap))
    } else if above_stack_top >= mon_top {
        (above_main_y, has_sub.then_some(above_stack_top))
    } else {
        let inside_main_y = (sel.bottom() - edge_margin - bar_h)
            .clamp(mon_top, (mon_bottom - bar_h).max(mon_top));
        let inside_sub = has_sub.then(|| {
            let above_inside = inside_main_y - sub_gap - sub_h;
            if above_inside >= mon_top {
                above_inside
            } else {
                (inside_main_y + bar_h + sub_gap).min((mon_bottom - sub_h).max(mon_top))
            }
        });
        (inside_main_y, inside_sub)
    };

    let main_x = (sel.right() - main_w).clamp(mon_left, (mon_right - main_w).max(mon_left));
    let main_bar = RectI::new(main_x, main_y, main_w, bar_h);

    let mut buttons = Vec::with_capacity(20);
    let mut separators = Vec::with_capacity(3);

    let mut cx = main_bar.x + pad;
    let cy = main_bar.y + pad;
    let tool_list = [
        Tool::Rect,
        Tool::Ellipse,
        Tool::Arrow,
        Tool::Brush,
        Tool::Highlighter,
        Tool::Mosaic,
        Tool::Text,
    ];
    for (idx, tool) in tool_list.iter().enumerate() {
        buttons.push(ToolbarButton {
            rect: RectI::new(cx, cy, btn, btn),
            action: ToolbarAction::Tool(*tool),
        });
        cx += btn;
        if idx + 1 < tool_list.len() {
            cx += gap;
        }
    }

    // 分隔线 1
    let sep1_x = cx + sep_w / 2;
    separators.push((sep1_x, cy + s(5.0), cy + btn - s(5.0)));
    cx += sep_w;

    buttons.push(ToolbarButton {
        rect: RectI::new(cx, cy, btn, btn),
        action: ToolbarAction::Undo,
    });
    cx += btn + gap;
    buttons.push(ToolbarButton {
        rect: RectI::new(cx, cy, btn, btn),
        action: ToolbarAction::Redo,
    });
    cx += btn;

    // 分隔线 2
    let sep2_x = cx + sep_w / 2;
    separators.push((sep2_x, cy + s(5.0), cy + btn - s(5.0)));
    cx += sep_w;

    buttons.push(ToolbarButton {
        rect: RectI::new(cx, cy, btn, btn),
        action: ToolbarAction::Cancel,
    });
    cx += btn + gap;
    buttons.push(ToolbarButton {
        rect: RectI::new(cx, cy, confirm_w, btn),
        action: ToolbarAction::Confirm,
    });

    let sub_bar = sub_y.map(|sy| {
        let sx = main_bar
            .x
            .clamp(mon_left, (mon_right - sub_w).max(mon_left));
        let bar = RectI::new(sx, sy, sub_w, sub_h);
        let mut bx = bar.x + pad;
        let by = bar.y + (sub_h - dot_btn) / 2;
        for idx in 0..STROKE_PRESETS.len() {
            buttons.push(ToolbarButton {
                rect: RectI::new(bx, by, dot_btn, dot_btn),
                action: ToolbarAction::StrokeSize(idx),
            });
            bx += dot_btn;
            if idx + 1 < STROKE_PRESETS.len() {
                bx += gap;
            }
        }
        if has_colors {
            let sep_x = bx + sep_w / 2;
            separators.push((sep_x, by + s(5.0), by + dot_btn - s(5.0)));
            bx += sep_w;
            for idx in 0..PALETTE.len() {
                buttons.push(ToolbarButton {
                    rect: RectI::new(bx, by, dot_btn, dot_btn),
                    action: ToolbarAction::Color(idx),
                });
                bx += dot_btn;
                if idx + 1 < PALETTE.len() {
                    bx += gap;
                }
            }
        }
        bar
    });

    // 选区尺寸标签：用完整矩形相交避让主工具栏和次级条，避免尺寸文字盖住按钮图标
    let badge_w = s(86.0);
    let badge_h = s(24.0);
    let badge_x = sel
        .x
        .clamp(mon_left, (mon_right - badge_w).max(mon_left));
    let bars_bounds = sub_bar.map_or(main_bar, |sub| main_bar.union(sub));
    let overlaps_bars = |r: RectI| {
        r.intersect(main_bar).is_some()
            || sub_bar.is_some_and(|sub| r.intersect(sub).is_some())
    };
    let in_mon = |r: RectI| {
        r.x >= mon_left && r.y >= mon_top && r.right() <= mon_right && r.bottom() <= mon_bottom
    };
    let candidates = [
        // 1. 选区左上外侧（首选）
        RectI::new(badge_x, sel.y - s(6.0) - badge_h, badge_w, badge_h),
        // 2. 选区左上内侧
        RectI::new(badge_x, sel.y + s(6.0), badge_w, badge_h),
        // 3. 选区左侧/右侧（极矮贴顶选区）
        RectI::new(sel.right() + s(8.0), sel.y, badge_w, badge_h),
        RectI::new(sel.x - s(8.0) - badge_w, sel.y, badge_w, badge_h),
        // 4. 工具栏组下方或上方
        RectI::new(badge_x, bars_bounds.bottom() + s(6.0), badge_w, badge_h),
        RectI::new(badge_x, bars_bounds.y - s(6.0) - badge_h, badge_w, badge_h),
        // 5. 工具栏组右侧或左侧
        RectI::new(bars_bounds.right() + s(6.0), bars_bounds.y, badge_w, badge_h),
        RectI::new(bars_bounds.x - s(6.0) - badge_w, bars_bounds.y, badge_w, badge_h),
    ];
    let size_badge = candidates
        .into_iter()
        .find(|&cand| in_mon(cand) && !overlaps_bars(cand))
        .unwrap_or_else(|| {
            let fallback_y = (sel.y + s(6.0)).clamp(mon_top, (mon_bottom - badge_h).max(mon_top));
            RectI::new(badge_x, fallback_y, badge_w, badge_h)
        });

    ToolbarLayout {
        main_bar,
        sub_bar,
        size_badge,
        buttons,
        separators,
        scale,
    }
}

/// 仅计算框选阶段所需的尺寸标签矩形（零堆分配），用于框选拖拽热路径。
pub fn compute_size_badge(
    sel: RectI,
    monitors: &[MonitorBox],
    bounds_w: i32,
    bounds_h: i32,
) -> RectI {
    let mon = monitor_for_rect(sel, monitors, bounds_w, bounds_h);
    let scale = mon.scale.clamp(1.0, 2.5);
    let s = |v: f32| (v * scale).round() as i32;
    let edge_margin = s(8.0);
    let badge_w = s(86.0);
    let badge_h = s(24.0);
    let mon_left = mon.x + edge_margin;
    let mon_right = (mon.right() - edge_margin).max(mon_left + badge_w);
    let mon_top = mon.y + edge_margin;
    let mon_bottom = (mon.bottom() - edge_margin).max(mon_top + badge_h);
    let badge_x = sel
        .x
        .clamp(mon_left, (mon_right - badge_w).max(mon_left));
    let badge_above_y = sel.y - s(6.0) - badge_h;
    let badge_y = if badge_above_y >= mon_top {
        badge_above_y
    } else {
        (sel.y + s(6.0)).min((mon_bottom - badge_h).max(mon_top))
    };
    RectI::new(badge_x, badge_y, badge_w, badge_h)
}

pub fn button_tooltip(action: ToolbarAction, is_en: bool) -> &'static str {
    if is_en {
        match action {
            ToolbarAction::Tool(Tool::Select) => "Move / Resize",
            ToolbarAction::Tool(Tool::Rect) => "Rectangle",
            ToolbarAction::Tool(Tool::Ellipse) => "Ellipse",
            ToolbarAction::Tool(Tool::Arrow) => "Arrow",
            ToolbarAction::Tool(Tool::Brush) => "Brush",
            ToolbarAction::Tool(Tool::Highlighter) => "Highlighter",
            ToolbarAction::Tool(Tool::Mosaic) => "Mosaic",
            ToolbarAction::Tool(Tool::Text) => "Text",
            ToolbarAction::Undo => "Undo (Ctrl+Z)",
            ToolbarAction::Redo => "Redo (Ctrl+Y)",
            ToolbarAction::Cancel => "Cancel (Esc)",
            ToolbarAction::Confirm => "Done (Enter)",
            ToolbarAction::StrokeSize(0) => "Small",
            ToolbarAction::StrokeSize(1) => "Medium",
            ToolbarAction::StrokeSize(_) => "Large",
            ToolbarAction::Color(0) => "Red",
            ToolbarAction::Color(1) => "Amber",
            ToolbarAction::Color(2) => "Green",
            ToolbarAction::Color(3) => "Blue",
            ToolbarAction::Color(4) => "White",
            ToolbarAction::Color(_) => "Black",
        }
    } else {
        match action {
            ToolbarAction::Tool(Tool::Select) => "调整选区",
            ToolbarAction::Tool(Tool::Rect) => "矩形",
            ToolbarAction::Tool(Tool::Ellipse) => "椭圆",
            ToolbarAction::Tool(Tool::Arrow) => "箭头",
            ToolbarAction::Tool(Tool::Brush) => "画笔",
            ToolbarAction::Tool(Tool::Highlighter) => "荧光笔",
            ToolbarAction::Tool(Tool::Mosaic) => "马赛克",
            ToolbarAction::Tool(Tool::Text) => "文字",
            ToolbarAction::Undo => "撤销 (Ctrl+Z)",
            ToolbarAction::Redo => "重做 (Ctrl+Y)",
            ToolbarAction::Cancel => "取消 (Esc)",
            ToolbarAction::Confirm => "完成截图 (Enter)",
            ToolbarAction::StrokeSize(0) => "细",
            ToolbarAction::StrokeSize(1) => "中",
            ToolbarAction::StrokeSize(_) => "粗",
            ToolbarAction::Color(0) => "红色",
            ToolbarAction::Color(1) => "橙黄色",
            ToolbarAction::Color(2) => "绿色",
            ToolbarAction::Color(3) => "蓝色",
            ToolbarAction::Color(4) => "白色",
            ToolbarAction::Color(_) => "深黑色",
        }
    }
}

#[inline]
pub fn rgb_to_bgra(rgb: [u8; 3]) -> u32 {
    u32::from_le_bytes([rgb[2], rgb[1], rgb[0], 255])
}

/// 生成整屏压暗底图，选区外直接拷贝，单帧无需重新乘算 800 万像素。
pub fn dim_buffer(base: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(base.len());
    for &px in base {
        let b = ((px & 0xFF) * 115) >> 8;
        let g = (((px >> 8) & 0xFF) * 115) >> 8;
        let r = (((px >> 16) & 0xFF) * 115) >> 8;
        out.push(b | (g << 8) | (r << 16) | 0xFF00_0000);
    }
    out
}

/// 1.25px 宽三次 Hermite smoothstep 抗锯齿滤波核，消除 1px 线性截断带来的边缘“串珠感”。
const AA_FEATHER: f32 = 1.25;

#[inline]
fn aa_coverage(dist: f32, radius: f32) -> f32 {
    let t = ((radius + AA_FEATHER * 0.5 - dist) / AA_FEATHER).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn aa_signed_coverage(signed_inside: f32) -> f32 {
    let t = ((signed_inside + AA_FEATHER * 0.5) / AA_FEATHER).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub fn blend_pixel(dst: &mut u32, rgb: [u8; 3], alpha: f32) {
    if alpha <= 0.001 {
        return;
    }
    if alpha >= 0.999 {
        *dst = rgb_to_bgra(rgb);
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    let db = (*dst & 0xFF) as f32;
    let dg = ((*dst >> 8) & 0xFF) as f32;
    let dr = ((*dst >> 16) & 0xFF) as f32;
    let ob = (rgb[2] as f32 * a + db * inv).round().clamp(0.0, 255.0) as u32;
    let og = (rgb[1] as f32 * a + dg * inv).round().clamp(0.0, 255.0) as u32;
    let or = (rgb[0] as f32 * a + dr * inv).round().clamp(0.0, 255.0) as u32;
    *dst = ob | (og << 8) | (or << 16) | 0xFF00_0000;
}

/// 光学近似 Gamma 2.0 混合：让抗锯齿边缘在亮底与暗底上都呈现接近矢量渲染的均匀过渡。
#[inline]
fn blend_pixel_gamma(dst: &mut u32, rgb: [u8; 3], alpha: f32) {
    if alpha <= 0.001 {
        return;
    }
    if alpha >= 0.999 {
        *dst = rgb_to_bgra(rgb);
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    let db = (*dst & 0xFF) as f32;
    let dg = ((*dst >> 8) & 0xFF) as f32;
    let dr = ((*dst >> 16) & 0xFF) as f32;
    let sb = rgb[2] as f32;
    let sg = rgb[1] as f32;
    let sr = rgb[0] as f32;
    let ob = (sb * sb * a + db * db * inv)
        .sqrt()
        .round()
        .clamp(0.0, 255.0) as u32;
    let og = (sg * sg * a + dg * dg * inv)
        .sqrt()
        .round()
        .clamp(0.0, 255.0) as u32;
    let or = (sr * sr * a + dr * dr * inv)
        .sqrt()
        .round()
        .clamp(0.0, 255.0) as u32;
    *dst = ob | (og << 8) | (or << 16) | 0xFF00_0000;
}

/// 荧光笔采用正片叠底混合，让白底黑字高亮后依然清晰可读，不发灰泛白。
#[inline]
fn blend_highlighter_pixel(dst: &mut u32, rgb: [u8; 3], coverage: f32) {
    if coverage <= 0.001 {
        return;
    }
    let a = (coverage * 0.42).clamp(0.0, 1.0);
    let db = (*dst & 0xFF) as f32;
    let dg = ((*dst >> 8) & 0xFF) as f32;
    let dr = ((*dst >> 16) & 0xFF) as f32;
    let mb = (db * rgb[2] as f32) / 255.0;
    let mg = (dg * rgb[1] as f32) / 255.0;
    let mr = (dr * rgb[0] as f32) / 255.0;
    // 在暗底上也可见：70% 正片叠底 + 30% 柔和叠加
    let tb = mb * 0.72 + rgb[2] as f32 * 0.28;
    let tg = mg * 0.72 + rgb[1] as f32 * 0.28;
    let tr = mr * 0.72 + rgb[0] as f32 * 0.28;
    let inv = 1.0 - a;
    let ob = (tb * a + db * inv).round().clamp(0.0, 255.0) as u32;
    let og = (tg * a + dg * inv).round().clamp(0.0, 255.0) as u32;
    let or = (tr * a + dr * inv).round().clamp(0.0, 255.0) as u32;
    *dst = ob | (og << 8) | (or << 16) | 0xFF00_0000;
}

#[inline]
fn dist_point_to_segment_sq(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-6 {
        let ex = px - x0;
        let ey = py - y0;
        return ex * ex + ey * ey;
    }
    let t = (((px - x0) * dx + (py - y0) * dy) / len_sq).clamp(0.0, 1.0);
    let ex = px - (x0 + t * dx);
    let ey = py - (y0 + t * dy);
    ex * ex + ey * ey
}

#[inline]
fn dist_point_to_segment(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    dist_point_to_segment_sq(px, py, x0, y0, x1, y1).sqrt()
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn segment_row_x_span(
    fy: f32,
    x0: f32,
    y0: f32,
    dx: f32,
    dy: f32,
    len: f32,
    expand: f32,
    min_x: i32,
    max_x: i32,
) -> (i32, i32) {
    let abs_dy = dy.abs();
    if abs_dy <= 2.0 || len <= 1e-3 {
        return (min_x, max_x);
    }
    let x_center = x0 + (fy - y0) * (dx / dy);
    let half_x = expand * len / abs_dy;
    let sx0 = ((x_center - half_x).floor() as i32).max(min_x);
    let sx1 = ((x_center + half_x).ceil() as i32).min(max_x);
    (sx0, sx1)
}

#[allow(clippy::too_many_arguments)]
pub fn draw_aa_segment(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    radius: f32,
    rgb: [u8; 3],
    alpha: f32,
) {
    let pad = radius.ceil() as i32 + 2;
    let min_x = (x0.min(x1).floor() as i32 - pad).max(clip.x).max(0);
    let max_x = (x0.max(x1).ceil() as i32 + pad)
        .min(clip.right() - 1)
        .min(stride - 1);
    let min_y = (y0.min(y1).floor() as i32 - pad).max(clip.y).max(0);
    let max_y = (y0.max(y1).ceil() as i32 + pad)
        .min(clip.bottom() - 1)
        .min(height - 1);
    if min_x > max_x || min_y > max_y {
        return;
    }
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = (dx * dx + dy * dy).sqrt();
    let expand = radius + AA_FEATHER + 0.5;
    let max_r = radius + AA_FEATHER;
    let max_r_sq = max_r * max_r;
    for y in min_y..=max_y {
        let row = (y * stride) as usize;
        let fy = y as f32 + 0.5;
        let (sx0, sx1) = segment_row_x_span(fy, x0, y0, dx, dy, len, expand, min_x, max_x);
        if sx0 > sx1 {
            continue;
        }
        for x in sx0..=sx1 {
            let fx = x as f32 + 0.5;
            let d_sq = dist_point_to_segment_sq(fx, fy, x0, y0, x1, y1);
            if d_sq >= max_r_sq {
                continue;
            }
            let cov = aa_coverage(d_sq.sqrt(), radius);
            if cov > 0.001 {
                blend_pixel_gamma(&mut buf[row + x as usize], rgb, cov * alpha);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_aa_disc(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    cx: f32,
    cy: f32,
    radius: f32,
    rgb: [u8; 3],
    alpha: f32,
) {
    draw_aa_segment(buf, stride, height, clip, cx, cy, cx, cy, radius, rgb, alpha);
}

/// 返回非文字标注可能触及的屏幕局部包围盒，用于实时拖拽脏区恢复与局部刷新。
pub fn annotation_dirty_rect(ann: &Annotation, bounds_w: i32, bounds_h: i32) -> Option<RectI> {
    match ann {
        Annotation::Rect {
            x0,
            y0,
            x1,
            y1,
            width,
            ..
        }
        | Annotation::Ellipse {
            x0,
            y0,
            x1,
            y1,
            width,
            ..
        } => {
            let pad = (*width).max(1) + 4;
            let lx = (*x0).min(*x1) - pad;
            let ty = (*y0).min(*y1) - pad;
            let rx = (*x0).max(*x1) + pad + 1;
            let by = (*y0).max(*y1) + pad + 1;
            RectI::new(lx, ty, rx - lx, by - ty).intersect(RectI::new(0, 0, bounds_w, bounds_h))
        }
        Annotation::Arrow {
            x0,
            y0,
            x1,
            y1,
            width,
            ..
        } => {
            let head_pad = (((*width).max(2) as f32 * 3.6).clamp(11.0, 34.0).ceil() as i32) + 4;
            let lx = (*x0).min(*x1) - head_pad;
            let ty = (*y0).min(*y1) - head_pad;
            let rx = (*x0).max(*x1) + head_pad + 1;
            let by = (*y0).max(*y1) + head_pad + 1;
            RectI::new(lx, ty, rx - lx, by - ty).intersect(RectI::new(0, 0, bounds_w, bounds_h))
        }
        Annotation::Brush { points, width, .. } => {
            points_bounds(points, (*width).max(1) + 4, bounds_w, bounds_h)
        }
        Annotation::Highlighter { points, width, .. } => {
            points_bounds(points, (*width).max(2) * 2 + 4, bounds_w, bounds_h)
        }
        Annotation::Mosaic {
            points,
            radius,
            block,
        } => points_bounds(points, *radius + *block + 4, bounds_w, bounds_h),
        Annotation::Text { .. } => None,
    }
}

fn points_bounds(points: &[(i32, i32)], pad: i32, bounds_w: i32, bounds_h: i32) -> Option<RectI> {
    if points.is_empty() {
        return None;
    }
    let mut min_x = i32::MAX;
    let mut max_x = i32::MIN;
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;
    for &(x, y) in points {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    RectI::new(
        min_x - pad,
        min_y - pad,
        (max_x - min_x) + pad * 2 + 1,
        (max_y - min_y) + pad * 2 + 1,
    )
    .intersect(RectI::new(0, 0, bounds_w, bounds_h))
}

/// 画笔 / 荧光笔采样点最小间距过滤，消除低速拖动时的 1px 整数阶梯抖动。
#[inline]
pub fn should_append_stroke_point(prev: (i32, i32), next: (i32, i32), scale: f32) -> bool {
    let min_step = (2.2 * scale.clamp(1.0, 2.5)).max(2.0);
    let min_sq = (min_step * min_step).round() as i32;
    let dx = next.0 - prev.0;
    let dy = next.1 - prev.1;
    dx * dx + dy * dy >= min_sq
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrokeStyle {
    Brush { color: [u8; 3], width: i32 },
    Highlighter { color: [u8; 3], width: i32 },
}

impl StrokeStyle {
    #[inline]
    fn radius(self) -> f32 {
        match self {
            Self::Brush { width, .. } => (width.max(1) as f32) * 0.5,
            Self::Highlighter { width, .. } => (width.max(2) as f32) * 2.0,
        }
    }

    #[inline]
    fn composite(self, base_px: u32, cov: f32) -> u32 {
        let mut px = base_px;
        match self {
            Self::Brush { color, .. } => blend_pixel_gamma(&mut px, color, cov),
            Self::Highlighter { color, .. } => blend_highlighter_pixel(&mut px, color, cov),
        }
        px
    }
}

#[inline]
fn pt_f32(p: (i32, i32)) -> (f32, f32) {
    (p.0 as f32 + 0.5, p.1 as f32 + 0.5)
}

#[inline]
fn mid_f32(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5)
}

type SegF = ((f32, f32), (f32, f32));

/// 将中点二次贝塞尔曲线 `Q(a, ctrl, b)` 自适应细分为亚像素折线段（弦高误差 < 0.2px）。
fn append_quad_bezier_segments(a: (f32, f32), ctrl: (f32, f32), b: (f32, f32), out: &mut Vec<SegF>) {
    let l1 = ((ctrl.0 - a.0).powi(2) + (ctrl.1 - a.1).powi(2)).sqrt();
    let l2 = ((b.0 - ctrl.0).powi(2) + (b.1 - ctrl.1).powi(2)).sqrt();
    let chord = l1 + l2;
    if chord <= 1e-3 {
        return;
    }
    let mid = mid_f32(a, b);
    let dev = 0.5 * ((ctrl.0 - mid.0).powi(2) + (ctrl.1 - mid.1).powi(2)).sqrt();
    let steps = if dev < 0.12 {
        1
    } else {
        let flat_steps = (dev / 0.18).sqrt().ceil() as usize;
        let len_steps = (chord / 2.5).ceil() as usize;
        flat_steps.max(len_steps).clamp(2, 28)
    };
    let mut prev = a;
    let inv_steps = 1.0 / steps as f32;
    for k in 1..=steps {
        let t = if k == steps { 1.0 } else { k as f32 * inv_steps };
        let u = 1.0 - t;
        let x = u * u * a.0 + 2.0 * u * t * ctrl.0 + t * t * b.0;
        let y = u * u * a.1 + 2.0 * u * t * ctrl.1 + t * t * b.1;
        let curr = (x, y);
        out.push((prev, curr));
        prev = curr;
    }
}

fn collect_smooth_stroke_segments(points: &[(i32, i32)]) -> Vec<SegF> {
    let mut out = Vec::with_capacity(points.len() * 3);
    match points.len() {
        0 => {}
        1 => {
            let p0 = pt_f32(points[0]);
            out.push((p0, p0));
        }
        2 => {
            let p0 = pt_f32(points[0]);
            let p1 = pt_f32(points[1]);
            let m0 = mid_f32(p0, p1);
            out.push((p0, m0));
            out.push((m0, p1));
        }
        n => {
            let p0 = pt_f32(points[0]);
            let p1 = pt_f32(points[1]);
            out.push((p0, mid_f32(p0, p1)));
            for i in 1..n - 1 {
                let prev = pt_f32(points[i - 1]);
                let curr = pt_f32(points[i]);
                let next = pt_f32(points[i + 1]);
                append_quad_bezier_segments(
                    mid_f32(prev, curr),
                    curr,
                    mid_f32(curr, next),
                    &mut out,
                );
            }
            let p_prev = pt_f32(points[n - 2]);
            let p_last = pt_f32(points[n - 1]);
            out.push((mid_f32(p_prev, p_last), p_last));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn stamp_segment_onto_sel(
    buf: &mut [u32],
    committed_sel: &[u32],
    stroke_mask: &mut [f32],
    stride: i32,
    height: i32,
    sel: RectI,
    a: (f32, f32),
    b: (f32, f32),
    radius: f32,
    pad: i32,
    expand: f32,
    style: StrokeStyle,
    write_mask: bool,
) -> Option<RectI> {
    let sw = sel.w.max(0) as usize;
    let x0 = (a.0.min(b.0).floor() as i32 - pad).max(sel.x).max(0);
    let x1 = (a.0.max(b.0).ceil() as i32 + pad)
        .min(sel.right() - 1)
        .min(stride - 1);
    let y0 = (a.1.min(b.1).floor() as i32 - pad).max(sel.y).max(0);
    let y1 = (a.1.max(b.1).ceil() as i32 + pad)
        .min(sel.bottom() - 1)
        .min(height - 1);
    if x0 > x1 || y0 > y1 {
        return None;
    }
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len = (dx * dx + dy * dy).sqrt();
    let max_r = radius + AA_FEATHER;
    let max_r_sq = max_r * max_r;
    for y in y0..=y1 {
        let row = (y * stride) as usize;
        let sel_row = (y - sel.y) as usize * sw;
        let fy = y as f32 + 0.5;
        let (sx0, sx1) = segment_row_x_span(fy, a.0, a.1, dx, dy, len, expand, x0, x1);
        if sx0 > sx1 {
            continue;
        }
        for x in sx0..=sx1 {
            let fx = x as f32 + 0.5;
            let d_sq = dist_point_to_segment_sq(fx, fy, a.0, a.1, b.0, b.1);
            if d_sq >= max_r_sq {
                continue;
            }
            let cov = aa_coverage(d_sq.sqrt(), radius);
            if cov <= 0.001 {
                continue;
            }
            let s_idx = sel_row + (x - sel.x) as usize;
            if cov > stroke_mask[s_idx] {
                if write_mask {
                    stroke_mask[s_idx] = cov;
                }
                buf[row + x as usize] = style.composite(committed_sel[s_idx], cov);
            }
        }
    }
    Some(RectI::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1))
}

/// 将局部子矩形 `sub ∩ sel` 恢复为 `committed_sel` 与当前实时笔画（已定型蒙版 + 可选末端短尾）的干净合成结果。
#[allow(clippy::too_many_arguments)]
pub fn restore_stroke_mask_rect(
    buf: &mut [u32],
    committed_sel: &[u32],
    stroke_mask: &[f32],
    stride: i32,
    height: i32,
    sel: RectI,
    sub: RectI,
    tail_points: &[(i32, i32)],
    style: StrokeStyle,
) -> Option<RectI> {
    let sw = sel.w.max(0) as usize;
    let sh = sel.h.max(0) as usize;
    if committed_sel.len() < sw * sh || stroke_mask.len() < sw * sh {
        return None;
    }
    let clipped = sub
        .intersect(sel)?
        .intersect(RectI::new(0, 0, stride, height))?;
    let radius = style.radius();
    let tail_seg = if tail_points.len() >= 2 {
        let p_prev = pt_f32(tail_points[tail_points.len() - 2]);
        let p_last = pt_f32(tail_points[tail_points.len() - 1]);
        let a = mid_f32(p_prev, p_last);
        let pad = (radius + AA_FEATHER).ceil() as i32 + 2;
        let tail_box = RectI::new(
            a.0.min(p_last.0).floor() as i32 - pad,
            a.1.min(p_last.1).floor() as i32 - pad,
            (a.0.max(p_last.0).ceil() as i32 - a.0.min(p_last.0).floor() as i32) + pad * 2 + 1,
            (a.1.max(p_last.1).ceil() as i32 - a.1.min(p_last.1).floor() as i32) + pad * 2 + 1,
        );
        tail_box.intersect(clipped).map(|_| (a, p_last))
    } else {
        None
    };

    for y in clipped.y..clipped.bottom() {
        let row = (y * stride) as usize;
        let sel_row = (y - sel.y) as usize * sw;
        let fy = y as f32 + 0.5;
        for x in clipped.x..clipped.right() {
            let s_idx = sel_row + (x - sel.x) as usize;
            let mut cov = stroke_mask[s_idx];
            if let Some((ta, tb)) = tail_seg {
                let fx = x as f32 + 0.5;
                let tail_cov = aa_coverage(dist_point_to_segment(fx, fy, ta.0, ta.1, tb.0, tb.1), radius);
                if tail_cov > cov {
                    cov = tail_cov;
                }
            }
            let base = committed_sel[s_idx];
            buf[row + x as usize] = if cov > 0.001 {
                style.composite(base, cov)
            } else {
                base
            };
        }
    }
    Some(clipped)
}

/// 画笔 / 荧光笔增量光滑渲染：
/// 1. 恢复上一帧临时尾部区域到已定型贝塞尔曲线；
/// 2. 将新增定型的中点二次贝塞尔曲线写入选区级 max-coverage 蒙版并单次混合；
/// 3. 实时预览末端短尾（不污染蒙版），既跟手又与松手后的最终提交逐像素一致。
///
/// 返回 `(本次局部脏矩形, 下次需擦除的临时尾部脏矩形)`。
#[allow(clippy::too_many_arguments)]
pub fn stamp_stroke_incremental(
    buf: &mut [u32],
    committed_sel: &[u32],
    stroke_mask: &mut [f32],
    stride: i32,
    height: i32,
    sel: RectI,
    points: &[(i32, i32)],
    old_len: usize,
    prev_tail_dirty: Option<RectI>,
    style: StrokeStyle,
) -> (Option<RectI>, Option<RectI>) {
    let sw = sel.w.max(0) as usize;
    let sh = sel.h.max(0) as usize;
    if points.is_empty() || committed_sel.len() < sw * sh || stroke_mask.len() < sw * sh {
        return (None, prev_tail_dirty);
    }
    let radius = style.radius();
    let pad = (radius + AA_FEATHER).ceil() as i32 + 2;
    let expand = radius + AA_FEATHER + 0.5;
    let mut frame_dirty: Option<RectI> = None;

    if let Some(old_tail) = prev_tail_dirty {
        if let Some(restored) = restore_stroke_mask_rect(
            buf,
            committed_sel,
            stroke_mask,
            stride,
            height,
            sel,
            old_tail,
            &[],
            style,
        ) {
            frame_dirty = Some(restored);
        }
    }

    let mut finalized = Vec::with_capacity(16);
    if points.len() == 1 {
        if old_len == 0 {
            let p0 = pt_f32(points[0]);
            finalized.push((p0, p0));
        }
    } else {
        if old_len <= 1 {
            let p0 = pt_f32(points[0]);
            let p1 = pt_f32(points[1]);
            finalized.push((p0, mid_f32(p0, p1)));
        }
        let start_i = old_len.saturating_sub(1).max(1);
        for i in start_i..points.len() - 1 {
            let p_prev = pt_f32(points[i - 1]);
            let p_curr = pt_f32(points[i]);
            let p_next = pt_f32(points[i + 1]);
            append_quad_bezier_segments(
                mid_f32(p_prev, p_curr),
                p_curr,
                mid_f32(p_curr, p_next),
                &mut finalized,
            );
        }
    }

    for (a, b) in finalized {
        if let Some(d) = stamp_segment_onto_sel(
            buf,
            committed_sel,
            stroke_mask,
            stride,
            height,
            sel,
            a,
            b,
            radius,
            pad,
            expand,
            style,
            true,
        ) {
            frame_dirty = Some(frame_dirty.map_or(d, |acc| acc.union(d)));
        }
    }

    let next_tail_dirty = if points.len() >= 2 {
        let p_prev = pt_f32(points[points.len() - 2]);
        let p_last = pt_f32(points[points.len() - 1]);
        let tail_a = mid_f32(p_prev, p_last);
        let tail_dirty = stamp_segment_onto_sel(
            buf,
            committed_sel,
            stroke_mask,
            stride,
            height,
            sel,
            tail_a,
            p_last,
            radius,
            pad,
            expand,
            style,
            false,
        );
        if let Some(d) = tail_dirty {
            frame_dirty = Some(frame_dirty.map_or(d, |acc| acc.union(d)));
        }
        tail_dirty
    } else {
        None
    };

    (frame_dirty, next_tail_dirty)
}

/// 从干净的 `committed_sel` 采样并增量应用一段马赛克（绝不把叠加工具栏像素平均进画面），返回脏矩形。
#[allow(clippy::too_many_arguments)]
pub fn stamp_mosaic_segment(
    buf: &mut [u32],
    committed_sel: &[u32],
    stride: i32,
    height: i32,
    sel: RectI,
    p0: (i32, i32),
    p1: (i32, i32),
    radius: i32,
    block: i32,
) -> Option<RectI> {
    let one = [p0];
    let two = [p0, p1];
    let pts: &[(i32, i32)] = if p0 == p1 { &one } else { &two };
    apply_mosaic_from_committed(
        buf,
        committed_sel,
        stride,
        height,
        sel,
        sel,
        pts,
        radius,
        block,
    );
    let b = block.max(4);
    let pad = radius.max(b) + b + 2;
    let lx = p0.0.min(p1.0) - pad;
    let ty = p0.1.min(p1.1) - pad;
    let rx = p0.0.max(p1.0) + pad + 1;
    let by = p0.1.max(p1.1) + pad + 1;
    RectI::new(lx, ty, rx - lx, by - ty).intersect(sel)
}

/// 还原 `sub ∩ sel` 区域内的干净底图并按原图网格重算当前马赛克笔画，保留同笔此前已打码的网格且不错色。
#[allow(clippy::too_many_arguments)]
pub fn restore_mosaic_rect(
    buf: &mut [u32],
    committed_sel: &[u32],
    stride: i32,
    height: i32,
    sel: RectI,
    sub: RectI,
    points: &[(i32, i32)],
    radius: i32,
    block: i32,
) {
    let sw = sel.w.max(0) as usize;
    let sh = sel.h.max(0) as usize;
    if committed_sel.len() < sw * sh {
        return;
    }
    let Some(clipped) = sub
        .intersect(sel)
        .and_then(|r| r.intersect(RectI::new(0, 0, stride, height)))
    else {
        return;
    };
    let dx0 = (clipped.x - sel.x) as usize;
    let w = clipped.w as usize;
    let stride_u = stride as usize;
    for y in clipped.y..clipped.bottom() {
        let dst_start = (y as usize) * stride_u + (clipped.x as usize);
        let src_start = ((y - sel.y) as usize) * sw + dx0;
        buf[dst_start..dst_start + w].copy_from_slice(&committed_sel[src_start..src_start + w]);
    }
    apply_mosaic_from_committed(
        buf,
        committed_sel,
        stride,
        height,
        sel,
        clipped,
        points,
        radius,
        block,
    );
}

/// 从 `committed_sel` 求对齐网格块均色并写入 `buf` 的 `write_clip` 范围内，保证跨栏交界处网格均值完全一致。
#[allow(clippy::too_many_arguments)]
fn apply_mosaic_from_committed(
    buf: &mut [u32],
    committed_sel: &[u32],
    stride: i32,
    height: i32,
    sel: RectI,
    write_clip: RectI,
    points: &[(i32, i32)],
    radius: i32,
    block: i32,
) {
    let sw = sel.w.max(0) as usize;
    let sh = sel.h.max(0) as usize;
    if committed_sel.len() < sw * sh {
        return;
    }
    apply_mosaic_blocks(
        buf,
        Some(committed_sel),
        stride,
        height,
        sel,
        write_clip,
        points,
        radius,
        block,
    );
}

/// 统一的 O(N) 马赛克光栅化器：按段遍历局部网格块并用 visited 表去重，避免长笔画 O(面积×点数) 卡顿。
#[allow(clippy::too_many_arguments)]
fn apply_mosaic_blocks(
    buf: &mut [u32],
    committed_sel: Option<&[u32]>,
    stride: i32,
    height: i32,
    sel: RectI,
    write_clip: RectI,
    points: &[(i32, i32)],
    radius: i32,
    block: i32,
) {
    if points.is_empty() {
        return;
    }
    let Some(wclip) = write_clip
        .intersect(sel)
        .and_then(|r| r.intersect(RectI::new(0, 0, stride, height)))
    else {
        return;
    };
    let sw = sel.w.max(0) as usize;
    let b = block.max(4);
    let r = radius.max(b) as f32;
    let r_sq = r * r;
    let pad = r.ceil() as i32 + b;

    let mut min_x = i32::MAX;
    let mut max_x = i32::MIN;
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;
    for &(x, y) in points {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    if max_x + pad < wclip.x
        || min_x - pad >= wclip.right()
        || max_y + pad < wclip.y
        || min_y - pad >= wclip.bottom()
    {
        return;
    }
    let grid_bx0 = ((min_x - pad).max(wclip.x).max(0) / b) * b;
    let grid_bx1 = ((max_x + pad).min(wclip.right() - 1).min(stride - 1) / b) * b;
    let grid_by0 = ((min_y - pad).max(wclip.y).max(0) / b) * b;
    let grid_by1 = ((max_y + pad).min(wclip.bottom() - 1).min(height - 1) / b) * b;
    if grid_bx0 > grid_bx1 || grid_by0 > grid_by1 {
        return;
    }

    let cols = ((grid_bx1 - grid_bx0) / b + 1) as usize;
    let rows = ((grid_by1 - grid_by0) / b + 1) as usize;
    let mut visited = vec![false; cols * rows];

    let seg_count = if points.len() == 1 { 1 } else { points.len() - 1 };
    for seg_idx in 0..seg_count {
        let p0 = points[seg_idx];
        let p1 = if points.len() == 1 {
            points[0]
        } else {
            points[seg_idx + 1]
        };
        let smin_x = p0.0.min(p1.0) - pad;
        let smax_x = p0.0.max(p1.0) + pad;
        let smin_y = p0.1.min(p1.1) - pad;
        let smax_y = p0.1.max(p1.1) + pad;
        if smax_x < grid_bx0
            || smin_x > grid_bx1 + b
            || smax_y < grid_by0
            || smin_y > grid_by1 + b
        {
            continue;
        }
        let seg_bx0 = (smin_x.max(grid_bx0) / b) * b;
        let seg_bx1 = (smax_x.min(grid_bx1) / b) * b;
        let seg_by0 = (smin_y.max(grid_by0) / b) * b;
        let seg_by1 = (smax_y.min(grid_by1) / b) * b;

        let ax = p0.0 as f32 + 0.5;
        let ay = p0.1 as f32 + 0.5;
        let bx_f = p1.0 as f32 + 0.5;
        let by_f = p1.1 as f32 + 0.5;

        let mut by = seg_by0;
        while by <= seg_by1 {
            let cy = by as f32 + b as f32 * 0.5;
            let row_idx = ((by - grid_by0) / b) as usize * cols;
            let mut bx = seg_bx0;
            while bx <= seg_bx1 {
                let cell_idx = row_idx + ((bx - grid_bx0) / b) as usize;
                if !visited[cell_idx] {
                    let cx = bx as f32 + b as f32 * 0.5;
                    if dist_point_to_segment_sq(cx, cy, ax, ay, bx_f, by_f) <= r_sq {
                        visited[cell_idx] = true;
                        // 采样始终按完整选区 `sel` 内的对齐网格块计算，保证与整笔提交颜色完全一致。
                        let sx0 = bx.max(sel.x).max(0);
                        let sx1 = (bx + b).min(sel.right()).min(stride);
                        let sy0 = by.max(sel.y).max(0);
                        let sy1 = (by + b).min(sel.bottom()).min(height);
                        let wx0 = sx0.max(wclip.x);
                        let wx1 = sx1.min(wclip.right());
                        let wy0 = sy0.max(wclip.y);
                        let wy1 = sy1.min(wclip.bottom());
                        if sx0 < sx1 && sy0 < sy1 && wx0 < wx1 && wy0 < wy1 {
                            let mut sum_b = 0u64;
                            let mut sum_g = 0u64;
                            let mut sum_r = 0u64;
                            let mut count = 0u64;
                            if let Some(committed) = committed_sel {
                                for y in sy0..sy1 {
                                    let srow = (y - sel.y) as usize * sw;
                                    for x in sx0..sx1 {
                                        let px = committed[srow + (x - sel.x) as usize];
                                        sum_b += u64::from(px & 0xFF);
                                        sum_g += u64::from((px >> 8) & 0xFF);
                                        sum_r += u64::from((px >> 16) & 0xFF);
                                        count += 1;
                                    }
                                }
                            } else {
                                for y in sy0..sy1 {
                                    let row = (y * stride) as usize;
                                    for x in sx0..sx1 {
                                        let px = buf[row + x as usize];
                                        sum_b += u64::from(px & 0xFF);
                                        sum_g += u64::from((px >> 8) & 0xFF);
                                        sum_r += u64::from((px >> 16) & 0xFF);
                                        count += 1;
                                    }
                                }
                            }
                            if let (Some(avg_b), Some(avg_g), Some(avg_r)) = (
                                sum_b.checked_div(count),
                                sum_g.checked_div(count),
                                sum_r.checked_div(count),
                            ) {
                                let avg = (avg_b as u32)
                                    | ((avg_g as u32) << 8)
                                    | ((avg_r as u32) << 16)
                                    | 0xFF00_0000;
                                for y in wy0..wy1 {
                                    let row = (y * stride) as usize;
                                    buf[row + wx0 as usize..row + wx1 as usize].fill(avg);
                                }
                            }
                        }
                    }
                }
                bx += b;
            }
            by += b;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_rounded_rect_fill(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    rect: RectI,
    radius: f32,
    rgb: [u8; 3],
    alpha: f32,
) {
    let min_x = rect.x.max(clip.x).max(0);
    let max_x = (rect.right() - 1).min(clip.right() - 1).min(stride - 1);
    let min_y = rect.y.max(clip.y).max(0);
    let max_y = (rect.bottom() - 1).min(clip.bottom() - 1).min(height - 1);
    if min_x > max_x || min_y > max_y {
        return;
    }
    let hw = rect.w as f32 * 0.5;
    let hh = rect.h as f32 * 0.5;
    let cx = rect.x as f32 + hw;
    let cy = rect.y as f32 + hh;
    let r = radius.min(hw).min(hh).max(0.0);
    let r_ceil = r.ceil() as i32 + 1;
    let inner_y0 = rect.y + r_ceil;
    let inner_y1 = rect.bottom() - 1 - r_ceil;
    let inner_x0 = rect.x + r_ceil;
    let inner_x1 = rect.right() - 1 - r_ceil;
    let bx = hw - r;
    let by = hh - r;
    let solid = alpha >= 0.999;
    let solid_px = rgb_to_bgra(rgb);

    for y in min_y..=max_y {
        let row = (y * stride) as usize;
        if y >= inner_y0 && y <= inner_y1 {
            if solid {
                buf[row + min_x as usize..=row + max_x as usize].fill(solid_px);
            } else {
                for x in min_x..=max_x {
                    blend_pixel(&mut buf[row + x as usize], rgb, alpha);
                }
            }
            continue;
        }
        let dy = ((y as f32 + 0.5) - cy).abs() - by;
        for x in min_x..=max_x {
            if x >= inner_x0 && x <= inner_x1 {
                if solid {
                    buf[row + x as usize] = solid_px;
                } else {
                    blend_pixel(&mut buf[row + x as usize], rgb, alpha);
                }
                continue;
            }
            let dx = ((x as f32 + 0.5) - cx).abs() - bx;
            let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
            let inside = dx.max(dy).min(0.0);
            let sd = outside + inside - r;
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(&mut buf[row + x as usize], rgb, cov * alpha);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_rounded_rect_stroke(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    rect: RectI,
    radius: f32,
    thickness: f32,
    rgb: [u8; 3],
    alpha: f32,
) {
    let pad = thickness.ceil() as i32 + 1;
    let min_x = (rect.x - pad).max(clip.x).max(0);
    let max_x = (rect.right() + pad).min(clip.right() - 1).min(stride - 1);
    let min_y = (rect.y - pad).max(clip.y).max(0);
    let max_y = (rect.bottom() + pad).min(clip.bottom() - 1).min(height - 1);
    if min_x > max_x || min_y > max_y {
        return;
    }
    let hw = rect.w as f32 * 0.5;
    let hh = rect.h as f32 * 0.5;
    let cx = rect.x as f32 + hw;
    let cy = rect.y as f32 + hh;
    let r = radius.min(hw).min(hh).max(0.0);
    let bx = hw - r;
    let by = hh - r;
    let half_t = thickness * 0.5;
    let skip_x0 = rect.x + pad + (r.ceil() as i32);
    let skip_x1 = rect.right() - 1 - pad - (r.ceil() as i32);
    let skip_y0 = rect.y + pad + (r.ceil() as i32);
    let skip_y1 = rect.bottom() - 1 - pad - (r.ceil() as i32);

    for y in min_y..=max_y {
        let row = (y * stride) as usize;
        let dy = ((y as f32 + 0.5) - cy).abs() - by;
        let in_mid_y = y > skip_y0 && y < skip_y1 && skip_x0 < skip_x1;
        let mut x = min_x;
        while x <= max_x {
            if in_mid_y && x == skip_x0 {
                x = skip_x1;
                if x > max_x {
                    break;
                }
            }
            let dx = ((x as f32 + 0.5) - cx).abs() - bx;
            let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
            let inside = dx.max(dy).min(0.0);
            let sd = (outside + inside - r).abs() - half_t;
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(&mut buf[row + x as usize], rgb, cov * alpha);
            }
            x += 1;
        }
    }
}

/// 矩形空心描边：仅填充 4 条边带（O(周长) 而非 O(面积)），大框拖拽快 100 倍以上。
#[allow(clippy::too_many_arguments)]
fn draw_rect_outline(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    width: i32,
    rgb: [u8; 3],
) {
    let lx = x0.min(x1);
    let rx = x0.max(x1);
    let ty = y0.min(y1);
    let by = y0.max(y1);
    let w = (rx - lx).max(1);
    let h = (by - ty).max(1);
    let t = width.max(1);
    let half = t / 2;
    let ox = lx - half;
    let oy = ty - half;
    let ow = w + t;
    let oh = h + t;

    let paint_bar = |buf: &mut [u32], bar: RectI| {
        let Some(r) = bar.intersect(clip) else {
            return;
        };
        fill_solid(buf, stride, height, r, rgb);
    };

    if ow <= t * 2 || oh <= t * 2 {
        paint_bar(buf, RectI::new(ox, oy, ow, oh));
        return;
    }
    paint_bar(buf, RectI::new(ox, oy, ow, t));
    paint_bar(buf, RectI::new(ox, oy + oh - t, ow, t));
    paint_bar(buf, RectI::new(ox, oy + t, t, oh - t * 2));
    paint_bar(buf, RectI::new(ox + ow - t, oy + t, t, oh - t * 2));
}

/// 椭圆空心描边：按扫描线解析内外边界区间，只算环带像素（O(周长) 而非 O(面积)），同时保留平滑抗锯齿。
#[allow(clippy::too_many_arguments)]
fn draw_ellipse_outline(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    width: i32,
    rgb: [u8; 3],
) {
    let lx = x0.min(x1) as f32;
    let rx_end = x0.max(x1) as f32;
    let ty = y0.min(y1) as f32;
    let by = y0.max(y1) as f32;
    let rx = ((rx_end - lx) * 0.5).max(1.0);
    let ry = ((by - ty) * 0.5).max(1.0);
    let cx = (lx + rx_end) * 0.5;
    let cy = (ty + by) * 0.5;
    let half_w = width.max(1) as f32 * 0.5;
    let pad = half_w.ceil() as i32 + 2;

    let min_x = (lx.floor() as i32 - pad).max(clip.x).max(0);
    let max_x = (rx_end.ceil() as i32 + pad)
        .min(clip.right() - 1)
        .min(stride - 1);
    let min_y = (ty.floor() as i32 - pad).max(clip.y).max(0);
    let max_y = (by.ceil() as i32 + pad)
        .min(clip.bottom() - 1)
        .min(height - 1);
    if min_x > max_x || min_y > max_y {
        return;
    }

    let inv_rx2 = 1.0 / (rx * rx);
    let inv_ry2 = 1.0 / (ry * ry);
    let outer_rx = rx + half_w + AA_FEATHER + 1.0;
    let outer_ry = ry + half_w + AA_FEATHER + 1.0;
    let inner_rx = (rx - half_w - AA_FEATHER - 1.0).max(0.0);
    let inner_ry = (ry - half_w - AA_FEATHER - 1.0).max(0.0);

    for y in min_y..=max_y {
        let row = (y * stride) as usize;
        let dy = (y as f32 + 0.5) - cy;
        let out_norm = dy / outer_ry;
        if out_norm.abs() >= 1.0 {
            continue;
        }
        let span_out = outer_rx * (1.0 - out_norm * out_norm).sqrt();
        let ox0 = ((cx - span_out).floor() as i32).max(min_x);
        let ox1 = ((cx + span_out).ceil() as i32).min(max_x);
        if ox0 > ox1 {
            continue;
        }

        let dy_term = dy * dy * inv_ry2;
        let gy = 2.0 * dy * inv_ry2;

        let hole = if inner_rx > 1.0 && inner_ry > 1.0 {
            let in_norm = dy / inner_ry;
            if in_norm.abs() < 1.0 {
                let span_in = inner_rx * (1.0 - in_norm * in_norm).sqrt();
                let ix0 = (cx - span_in).ceil() as i32;
                let ix1 = (cx + span_in).floor() as i32;
                if ix0 <= ix1 {
                    Some((ix0, ix1))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let mut paint_span = |sx0: i32, sx1: i32| {
            let a = sx0.max(min_x);
            let b = sx1.min(max_x);
            if a > b {
                return;
            }
            for x in a..=b {
                let dx = (x as f32 + 0.5) - cx;
                let f = dx * dx * inv_rx2 + dy_term;
                let gx = 2.0 * dx * inv_rx2;
                let grad = (gx * gx + gy * gy).sqrt().max(1e-5);
                let approx_dist = (f - 1.0).abs() / grad;
                let cov = aa_coverage(approx_dist, half_w);
                if cov > 0.001 {
                    blend_pixel_gamma(&mut buf[row + x as usize], rgb, cov);
                }
            }
        };

        if let Some((ix0, ix1)) = hole {
            paint_span(ox0, ix0);
            paint_span(ix1, ox1);
        } else {
            paint_span(ox0, ox1);
        }
    }
}

/// 箭头光栅化：杆身与三角尖端在箭头包围盒内按最大覆盖率合并，单次伽马矫正混合，消除接缝重影。
#[allow(clippy::too_many_arguments)]
fn draw_arrow(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    width: i32,
    rgb: [u8; 3],
) {
    let fx0 = x0 as f32 + 0.5;
    let fy0 = y0 as f32 + 0.5;
    let fx1 = x1 as f32 + 0.5;
    let fy1 = y1 as f32 + 0.5;
    let dx = fx1 - fx0;
    let dy = fy1 - fy0;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 2.0 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;

    let stroke = width.max(2) as f32;
    let shaft_r = stroke * 0.5;
    let head_len = (stroke * 3.6).clamp(11.0, 34.0).min(len * 0.65);
    let head_half_w = head_len * 0.44;
    let shaft_end_x = fx1 - ux * (head_len * 0.72);
    let shaft_end_y = fy1 - uy * (head_len * 0.72);

    let base_x = fx1 - ux * head_len;
    let base_y = fy1 - uy * head_len;
    let p0 = (fx1, fy1);
    let p1 = (base_x + px * head_half_w, base_y + py * head_half_w);
    let p2 = (base_x - px * head_half_w, base_y - py * head_half_w);

    let hx0 = (p0.0.min(p1.0).min(p2.0).floor() as i32 - 2)
        .max(clip.x)
        .max(0);
    let hx1 = (p0.0.max(p1.0).max(p2.0).ceil() as i32 + 2)
        .min(clip.right() - 1)
        .min(stride - 1);
    let hy0 = (p0.1.min(p1.1).min(p2.1).floor() as i32 - 2)
        .max(clip.y)
        .max(0);
    let hy1 = (p0.1.max(p1.1).max(p2.1).ceil() as i32 + 2)
        .min(clip.bottom() - 1)
        .min(height - 1);
    let has_head_box = hx0 <= hx1 && hy0 <= hy1;

    // 1. 绘制箭头包围盒之外的杆身像素
    let s_pad = (shaft_r + AA_FEATHER).ceil() as i32 + 2;
    let s_min_x = (fx0.min(shaft_end_x).floor() as i32 - s_pad)
        .max(clip.x)
        .max(0);
    let s_max_x = (fx0.max(shaft_end_x).ceil() as i32 + s_pad)
        .min(clip.right() - 1)
        .min(stride - 1);
    let s_min_y = (fy0.min(shaft_end_y).floor() as i32 - s_pad)
        .max(clip.y)
        .max(0);
    let s_max_y = (fy0.max(shaft_end_y).ceil() as i32 + s_pad)
        .min(clip.bottom() - 1)
        .min(height - 1);
    if s_min_x <= s_max_x && s_min_y <= s_max_y {
        let sdx = shaft_end_x - fx0;
        let sdy = shaft_end_y - fy0;
        let slen = (sdx * sdx + sdy * sdy).sqrt();
        let s_expand = shaft_r + AA_FEATHER + 0.5;
        for y in s_min_y..=s_max_y {
            let row = (y * stride) as usize;
            let fy = y as f32 + 0.5;
            let (rx0, rx1) =
                segment_row_x_span(fy, fx0, fy0, sdx, sdy, slen, s_expand, s_min_x, s_max_x);
            if rx0 > rx1 {
                continue;
            }
            let in_head_y = has_head_box && y >= hy0 && y <= hy1;
            for x in rx0..=rx1 {
                if in_head_y && x >= hx0 && x <= hx1 {
                    continue;
                }
                let fx = x as f32 + 0.5;
                let d = dist_point_to_segment(fx, fy, fx0, fy0, shaft_end_x, shaft_end_y);
                let cov = aa_coverage(d, shaft_r);
                if cov > 0.001 {
                    blend_pixel_gamma(&mut buf[row + x as usize], rgb, cov);
                }
            }
        }
    }

    // 2. 在箭头包围盒内把杆身与三角尖端覆盖率取 max 后单次混合
    if !has_head_box {
        return;
    }
    let edge = |ax: f32, ay: f32, bx: f32, by: f32, qx: f32, qy: f32| -> f32 {
        (qx - ax) * (by - ay) - (qy - ay) * (bx - ax)
    };
    let area = edge(p0.0, p0.1, p1.0, p1.1, p2.0, p2.1);
    let sign = if area >= 0.0 { 1.0 } else { -1.0 };
    let valid_tri = area.abs() >= 1e-4;
    let l01 = ((p1.0 - p0.0).powi(2) + (p1.1 - p0.1).powi(2))
        .sqrt()
        .max(1e-4);
    let l12 = ((p2.0 - p1.0).powi(2) + (p2.1 - p1.1).powi(2))
        .sqrt()
        .max(1e-4);
    let l20 = ((p0.0 - p2.0).powi(2) + (p0.1 - p2.1).powi(2))
        .sqrt()
        .max(1e-4);

    for y in hy0..=hy1 {
        let row = (y * stride) as usize;
        let qy = y as f32 + 0.5;
        for x in hx0..=hx1 {
            let qx = x as f32 + 0.5;
            let tri_cov = if valid_tri {
                let d0 = sign * edge(p0.0, p0.1, p1.0, p1.1, qx, qy) / l01;
                let d1 = sign * edge(p1.0, p1.1, p2.0, p2.1, qx, qy) / l12;
                let d2 = sign * edge(p2.0, p2.1, p0.0, p0.1, qx, qy) / l20;
                aa_signed_coverage(d0.min(d1).min(d2))
            } else {
                0.0
            };
            let shaft_cov = aa_coverage(
                dist_point_to_segment(qx, qy, fx0, fy0, shaft_end_x, shaft_end_y),
                shaft_r,
            );
            let cov = tri_cov.max(shaft_cov);
            if cov > 0.001 {
                blend_pixel_gamma(&mut buf[row + x as usize], rgb, cov);
            }
        }
    }
}

/// 整笔合并覆盖率后单次混合（画笔 / 荧光笔统一使用中点二次贝塞尔平滑路径），
/// 既避免相邻线段接头把抗锯齿叠坏成硬像素块，也保证与实时增量渲染逐像素一致。
fn draw_stroke_masked(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    points: &[(i32, i32)],
    style: StrokeStyle,
) {
    if points.is_empty() {
        return;
    }
    let radius = style.radius();
    let pad = (radius + AA_FEATHER).ceil() as i32 + 2;
    let mut min_x = i32::MAX;
    let mut max_x = i32::MIN;
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;
    for &(x, y) in points {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let x0 = (min_x - pad).max(clip.x).max(0);
    let x1 = (max_x + pad).min(clip.right() - 1).min(stride - 1);
    let y0 = (min_y - pad).max(clip.y).max(0);
    let y1 = (max_y + pad).min(clip.bottom() - 1).min(height - 1);
    if x0 > x1 || y0 > y1 {
        return;
    }
    let mw = (x1 - x0 + 1) as usize;
    let mh = (y1 - y0 + 1) as usize;
    let mut mask = vec![0f32; mw * mh];
    let expand = radius + AA_FEATHER + 0.5;
    let max_r = radius + AA_FEATHER;
    let max_r_sq = max_r * max_r;

    for (a, b) in collect_smooth_stroke_segments(points) {
        let sx0 = (a.0.min(b.0).floor() as i32 - pad).max(x0);
        let sx1 = (a.0.max(b.0).ceil() as i32 + pad).min(x1);
        let sy0 = (a.1.min(b.1).floor() as i32 - pad).max(y0);
        let sy1 = (a.1.max(b.1).ceil() as i32 + pad).min(y1);
        if sx0 > sx1 || sy0 > sy1 {
            continue;
        }
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len = (dx * dx + dy * dy).sqrt();
        for y in sy0..=sy1 {
            let my = (y - y0) as usize * mw;
            let fy = y as f32 + 0.5;
            let (rx0, rx1) = segment_row_x_span(fy, a.0, a.1, dx, dy, len, expand, sx0, sx1);
            if rx0 > rx1 {
                continue;
            }
            for x in rx0..=rx1 {
                let fx = x as f32 + 0.5;
                let d_sq = dist_point_to_segment_sq(fx, fy, a.0, a.1, b.0, b.1);
                if d_sq >= max_r_sq {
                    continue;
                }
                let cov = aa_coverage(d_sq.sqrt(), radius);
                let idx = my + (x - x0) as usize;
                if cov > mask[idx] {
                    mask[idx] = cov;
                }
            }
        }
    }

    for y in y0..=y1 {
        let row = (y * stride) as usize;
        let my = (y - y0) as usize * mw;
        for x in x0..=x1 {
            let cov = mask[my + (x - x0) as usize];
            if cov > 0.001 {
                buf[row + x as usize] = style.composite(buf[row + x as usize], cov);
            }
        }
    }
}

fn draw_brush_stroke(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    points: &[(i32, i32)],
    width: i32,
    rgb: [u8; 3],
) {
    draw_stroke_masked(
        buf,
        stride,
        height,
        clip,
        points,
        StrokeStyle::Brush { color: rgb, width },
    );
}

fn draw_highlighter_stroke(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    points: &[(i32, i32)],
    width: i32,
    rgb: [u8; 3],
) {
    draw_stroke_masked(
        buf,
        stride,
        height,
        clip,
        points,
        StrokeStyle::Highlighter { color: rgb, width },
    );
}

/// 按笔刷覆盖的对齐网格块求平均色，实现马赛克打码。
fn apply_mosaic_stroke(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    points: &[(i32, i32)],
    radius: i32,
    block: i32,
) {
    apply_mosaic_blocks(buf, None, stride, height, clip, clip, points, radius, block);
}

/// 渲染除文字之外的全部标注（文字由 capture.rs 借助 Windows GDI ClearType 绘制）。
pub fn render_non_text_annotation(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    ann: &Annotation,
) {
    match ann {
        Annotation::Brush {
            points,
            color,
            width,
        } => draw_brush_stroke(buf, stride, height, clip, points, *width, *color),
        Annotation::Highlighter {
            points,
            color,
            width,
        } => draw_highlighter_stroke(buf, stride, height, clip, points, *width, *color),
        Annotation::Rect {
            x0,
            y0,
            x1,
            y1,
            color,
            width,
        } => draw_rect_outline(buf, stride, height, clip, *x0, *y0, *x1, *y1, *width, *color),
        Annotation::Ellipse {
            x0,
            y0,
            x1,
            y1,
            color,
            width,
        } => draw_ellipse_outline(buf, stride, height, clip, *x0, *y0, *x1, *y1, *width, *color),
        Annotation::Arrow {
            x0,
            y0,
            x1,
            y1,
            color,
            width,
        } => draw_arrow(buf, stride, height, clip, *x0, *y0, *x1, *y1, *width, *color),
        Annotation::Mosaic {
            points,
            radius,
            block,
        } => apply_mosaic_stroke(buf, stride, height, clip, points, *radius, *block),
        Annotation::Text { .. } => {}
    }
}

/// 绘制选区蓝色边框与 8 个可拖动控制点。
pub fn draw_selection_chrome(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    sel: RectI,
    scale: f32,
    show_handles: bool,
) {
    let full = RectI::new(0, 0, stride, height);
    let accent = [74, 90, 240];
    let border = (2.0 * scale.clamp(1.0, 2.5)).round().max(2.0) as i32;

    fill_solid(buf, stride, height, RectI::new(sel.x - border, sel.y - border, sel.w + border * 2, border), accent);
    fill_solid(buf, stride, height, RectI::new(sel.x - border, sel.bottom(), sel.w + border * 2, border), accent);
    fill_solid(buf, stride, height, RectI::new(sel.x - border, sel.y, border, sel.h), accent);
    fill_solid(buf, stride, height, RectI::new(sel.right(), sel.y, border, sel.h), accent);

    if !show_handles {
        return;
    }
    let hr = (3.8 * scale.clamp(1.0, 2.5)).max(3.5);
    let mx = sel.x + sel.w / 2;
    let my = sel.y + sel.h / 2;
    let pts = [
        (sel.x, sel.y),
        (sel.right(), sel.y),
        (sel.x, sel.bottom()),
        (sel.right(), sel.bottom()),
        (mx, sel.y),
        (mx, sel.bottom()),
        (sel.x, my),
        (sel.right(), my),
    ];
    for (hx, hy) in pts {
        draw_aa_disc(buf, stride, height, full, hx as f32, hy as f32, hr + 1.2, accent, 1.0);
        draw_aa_disc(buf, stride, height, full, hx as f32, hy as f32, hr - 0.3, [255, 255, 255], 1.0);
    }
}

fn fill_solid(buf: &mut [u32], stride: i32, height: i32, rect: RectI, rgb: [u8; 3]) {
    let x0 = rect.x.max(0);
    let y0 = rect.y.max(0);
    let x1 = rect.right().min(stride);
    let y1 = rect.bottom().min(height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let color = rgb_to_bgra(rgb);
    for y in y0..y1 {
        let row = (y * stride) as usize;
        buf[row + x0 as usize..row + x1 as usize].fill(color);
    }
}

/// 绘制悬浮工具栏、次级参数条与选区尺寸徽章底板（文字部分由 GDI 绘制）。
#[allow(clippy::too_many_arguments)]
pub fn draw_toolbar(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    layout: &ToolbarLayout,
    active_tool: Tool,
    color_idx: usize,
    size_idx: usize,
    can_undo: bool,
    can_redo: bool,
    hovered: Option<ToolbarAction>,
) {
    let full = RectI::new(0, 0, stride, height);
    let s = layout.scale;
    // 尺寸徽章底板
    draw_rounded_rect_fill(
        buf,
        stride,
        height,
        full,
        layout.size_badge,
        6.0 * s,
        [20, 22, 28],
        0.88,
    );
    draw_rounded_rect_stroke(
        buf,
        stride,
        height,
        full,
        layout.size_badge,
        6.0 * s,
        1.0,
        [68, 72, 88],
        0.85,
    );
    draw_toolbar_bars(
        buf,
        stride,
        height,
        layout,
        active_tool,
        color_idx,
        size_idx,
        can_undo,
        can_redo,
        hovered,
    );
}

/// 仅绘制主工具栏与次级参数条（不含尺寸徽章），供全屏局部重绘按实际相交区域单独补画。
#[allow(clippy::too_many_arguments)]
pub fn draw_toolbar_bars(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    layout: &ToolbarLayout,
    active_tool: Tool,
    color_idx: usize,
    size_idx: usize,
    can_undo: bool,
    can_redo: bool,
    hovered: Option<ToolbarAction>,
) {
    let full = RectI::new(0, 0, stride, height);
    let s = layout.scale;
    let radius = 9.0 * s;
    let bar_bg = [30, 32, 40];
    let bar_border = [68, 72, 88];
    let hover_bg = [52, 56, 72];
    let accent = [74, 90, 240];
    let confirm_bg = [23, 178, 106];
    let confirm_hover = [34, 197, 122];
    let danger_hover = [229, 72, 77];
    let icon_fg = [238, 240, 246];
    let icon_dim = [112, 118, 134];

    // 主工具栏 & 次级工具栏底板（含柔和阴影）
    for bar in std::iter::once(layout.main_bar).chain(layout.sub_bar) {
        let shadow = RectI::new(bar.x, bar.y + (2.0 * s).round() as i32, bar.w, bar.h);
        draw_rounded_rect_fill(buf, stride, height, full, shadow, radius, [0, 0, 0], 0.34);
        draw_rounded_rect_fill(buf, stride, height, full, bar, radius, bar_bg, 0.95);
        draw_rounded_rect_stroke(buf, stride, height, full, bar, radius, 1.0, bar_border, 0.9);
    }

    // 分隔线
    for &(sx, y0, y1) in &layout.separators {
        fill_solid(
            buf,
            stride,
            height,
            RectI::new(sx, y0, (1.0 * s).round().max(1.0) as i32, (y1 - y0).max(1)),
            [68, 72, 88],
        );
    }

    // 各个按钮与图标
    let btn_r = 6.0 * s;
    for button in &layout.buttons {
        let is_hover = hovered == Some(button.action);
        match button.action {
            ToolbarAction::Tool(tool) => {
                let active = active_tool == tool;
                if active {
                    draw_rounded_rect_fill(buf, stride, height, full, button.rect, btn_r, accent, 1.0);
                } else if is_hover {
                    draw_rounded_rect_fill(buf, stride, height, full, button.rect, btn_r, hover_bg, 1.0);
                }
                let fg = if active { [255, 255, 255] } else { icon_fg };
                draw_tool_icon(buf, stride, height, full, button.rect, tool, fg, s);
            }
            ToolbarAction::Undo => {
                if can_undo && is_hover {
                    draw_rounded_rect_fill(buf, stride, height, full, button.rect, btn_r, hover_bg, 1.0);
                }
                draw_undo_redo_icon(
                    buf,
                    stride,
                    height,
                    full,
                    button.rect,
                    false,
                    if can_undo { icon_fg } else { icon_dim },
                    s,
                );
            }
            ToolbarAction::Redo => {
                if can_redo && is_hover {
                    draw_rounded_rect_fill(buf, stride, height, full, button.rect, btn_r, hover_bg, 1.0);
                }
                draw_undo_redo_icon(
                    buf,
                    stride,
                    height,
                    full,
                    button.rect,
                    true,
                    if can_redo { icon_fg } else { icon_dim },
                    s,
                );
            }
            ToolbarAction::Cancel => {
                if is_hover {
                    draw_rounded_rect_fill(buf, stride, height, full, button.rect, btn_r, danger_hover, 0.92);
                }
                let fg = if is_hover { [255, 255, 255] } else { icon_fg };
                draw_cancel_icon(buf, stride, height, full, button.rect, fg, s);
            }
            ToolbarAction::Confirm => {
                let bg = if is_hover { confirm_hover } else { confirm_bg };
                draw_rounded_rect_fill(buf, stride, height, full, button.rect, btn_r, bg, 1.0);
                draw_confirm_icon(buf, stride, height, full, button.rect, [255, 255, 255], s);
            }
            ToolbarAction::StrokeSize(idx) => {
                let active = size_idx == idx;
                if active {
                    draw_rounded_rect_fill(buf, stride, height, full, button.rect, btn_r, hover_bg, 1.0);
                } else if is_hover {
                    draw_rounded_rect_fill(buf, stride, height, full, button.rect, btn_r, hover_bg, 0.55);
                }
                let cx = button.rect.x as f32 + button.rect.w as f32 * 0.5;
                let cy = button.rect.y as f32 + button.rect.h as f32 * 0.5;
                let dot_r = match idx {
                    0 => 2.6 * s,
                    1 => 4.2 * s,
                    _ => 6.0 * s,
                };
                let fg = if active { accent } else { icon_fg };
                draw_aa_disc(buf, stride, height, full, cx, cy, dot_r, fg, 1.0);
            }
            ToolbarAction::Color(idx) => {
                let rgb = PALETTE[idx.min(PALETTE.len() - 1)];
                let active = color_idx == idx;
                let cx = button.rect.x as f32 + button.rect.w as f32 * 0.5;
                let cy = button.rect.y as f32 + button.rect.h as f32 * 0.5;
                let r = 6.5 * s;
                if active {
                    draw_aa_disc(buf, stride, height, full, cx, cy, r + 2.6 * s, [255, 255, 255], 0.95);
                    draw_aa_disc(buf, stride, height, full, cx, cy, r + 1.1 * s, bar_bg, 1.0);
                } else if is_hover {
                    draw_aa_disc(buf, stride, height, full, cx, cy, r + 2.0 * s, [255, 255, 255], 0.45);
                }
                if idx == 5 {
                    draw_aa_disc(buf, stride, height, full, cx, cy, r + 0.6 * s, [130, 136, 154], 0.9);
                }
                draw_aa_disc(buf, stride, height, full, cx, cy, r, rgb, 1.0);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tool_icon(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    rect: RectI,
    tool: Tool,
    fg: [u8; 3],
    s: f32,
) {
    let cx = rect.x as f32 + rect.w as f32 * 0.5;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;
    let st = (1.5 * s).max(1.2);
    match tool {
        Tool::Rect => {
            let rw = (13.0 * s).round() as i32;
            let rh = (10.0 * s).round() as i32;
            let box_r = RectI::new(
                (cx - rw as f32 * 0.5).round() as i32,
                (cy - rh as f32 * 0.5).round() as i32,
                rw,
                rh,
            );
            draw_rounded_rect_stroke(buf, stride, height, clip, box_r, 1.5 * s, st, fg, 1.0);
        }
        Tool::Ellipse => {
            let rx = (6.8 * s).round() as i32;
            let ry = (5.2 * s).round() as i32;
            draw_ellipse_outline(
                buf,
                stride,
                height,
                clip,
                cx.round() as i32 - rx,
                cy.round() as i32 - ry,
                cx.round() as i32 + rx,
                cy.round() as i32 + ry,
                st.round().max(1.0) as i32,
                fg,
            );
        }
        Tool::Arrow => {
            let d = 5.6 * s;
            let x0 = cx - d;
            let y0 = cy + d;
            let x1 = cx + d;
            let y1 = cy - d;
            draw_aa_segment(buf, stride, height, clip, x0, y0, x1 - 1.5 * s, y1 + 1.5 * s, st * 0.55, fg, 1.0);
            draw_aa_segment(buf, stride, height, clip, x1, y1, x1 - 5.2 * s, y1, st * 0.55, fg, 1.0);
            draw_aa_segment(buf, stride, height, clip, x1, y1, x1, y1 + 5.2 * s, st * 0.55, fg, 1.0);
        }
        Tool::Brush => {
            // 简洁画笔斜杆 + 笔尖
            let r = st * 0.55;
            draw_aa_segment(buf, stride, height, clip, cx - 5.2 * s, cy + 5.2 * s, cx + 4.8 * s, cy - 4.8 * s, r, fg, 1.0);
            draw_aa_segment(buf, stride, height, clip, cx - 6.0 * s, cy + 6.0 * s, cx - 2.6 * s, cy + 5.2 * s, r, fg, 1.0);
            draw_aa_segment(buf, stride, height, clip, cx - 6.0 * s, cy + 6.0 * s, cx - 5.2 * s, cy + 2.6 * s, r, fg, 1.0);
            draw_aa_segment(buf, stride, height, clip, cx + 2.2 * s, cy - 5.2 * s, cx + 5.2 * s, cy - 2.2 * s, r, fg, 1.0);
        }
        Tool::Highlighter => {
            // 粗斜笔 + 底部高亮横线
            draw_aa_segment(buf, stride, height, clip, cx - 2.5 * s, cy + 2.2 * s, cx + 3.8 * s, cy - 4.5 * s, 2.3 * s, fg, 0.9);
            draw_aa_segment(buf, stride, height, clip, cx - 5.8 * s, cy + 5.5 * s, cx + 5.5 * s, cy + 5.5 * s, 1.3 * s, [247, 198, 52], 1.0);
        }
        Tool::Mosaic => {
            // 3x3 棋盘马赛克图标
            let cell = (3.4 * s).round().max(2.0) as i32;
            let gap_c = (1.2 * s).round().max(1.0) as i32;
            let total = cell * 3 + gap_c * 2;
            let ox = (cx - total as f32 * 0.5).round() as i32;
            let oy = (cy - total as f32 * 0.5).round() as i32;
            for r_i in 0..3 {
                for c_i in 0..3 {
                    let a = if (r_i + c_i) % 2 == 0 { 1.0 } else { 0.36 };
                    let cr = RectI::new(
                        ox + c_i * (cell + gap_c),
                        oy + r_i * (cell + gap_c),
                        cell,
                        cell,
                    );
                    draw_rounded_rect_fill(buf, stride, height, clip, cr, 0.8 * s, fg, a);
                }
            }
        }
        Tool::Text => {
            // 清晰大号「T」图标
            let r = st * 0.58;
            let w = 5.4 * s;
            let h = 5.8 * s;
            draw_aa_segment(buf, stride, height, clip, cx - w, cy - h, cx + w, cy - h, r, fg, 1.0);
            draw_aa_segment(buf, stride, height, clip, cx, cy - h, cx, cy + h, r, fg, 1.0);
            draw_aa_segment(buf, stride, height, clip, cx - 2.4 * s, cy + h, cx + 2.4 * s, cy + h, r, fg, 1.0);
        }
        Tool::Select => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_undo_redo_icon(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    rect: RectI,
    redo: bool,
    fg: [u8; 3],
    s: f32,
) {
    let cx = rect.x as f32 + rect.w as f32 * 0.5;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;
    let dir = if redo { 1.0 } else { -1.0 };
    let r = (0.85 * s).max(0.8);
    // 顶部横杆 + 箭头 + 弯回底部
    let tip_x = cx + dir * 5.2 * s;
    let back_x = cx - dir * 4.5 * s;
    let top_y = cy - 2.2 * s;
    let bot_y = cy + 4.4 * s;
    draw_aa_segment(buf, stride, height, clip, tip_x, top_y, back_x, top_y, r, fg, 1.0);
    draw_aa_segment(buf, stride, height, clip, tip_x, top_y, tip_x - dir * 3.2 * s, top_y - 3.0 * s, r, fg, 1.0);
    draw_aa_segment(buf, stride, height, clip, tip_x, top_y, tip_x - dir * 3.2 * s, top_y + 3.0 * s, r, fg, 1.0);
    draw_aa_segment(buf, stride, height, clip, back_x, top_y, back_x - dir * 1.4 * s, cy + 1.2 * s, r, fg, 1.0);
    draw_aa_segment(buf, stride, height, clip, back_x - dir * 1.4 * s, cy + 1.2 * s, back_x + dir * 0.8 * s, bot_y, r, fg, 1.0);
    draw_aa_segment(buf, stride, height, clip, back_x + dir * 0.8 * s, bot_y, cx + dir * 3.0 * s, bot_y, r, fg, 1.0);
}

fn draw_cancel_icon(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    rect: RectI,
    fg: [u8; 3],
    s: f32,
) {
    let cx = rect.x as f32 + rect.w as f32 * 0.5;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;
    let d = 4.6 * s;
    let r = (0.9 * s).max(0.85);
    draw_aa_segment(buf, stride, height, clip, cx - d, cy - d, cx + d, cy + d, r, fg, 1.0);
    draw_aa_segment(buf, stride, height, clip, cx + d, cy - d, cx - d, cy + d, r, fg, 1.0);
}

fn draw_confirm_icon(
    buf: &mut [u32],
    stride: i32,
    height: i32,
    clip: RectI,
    rect: RectI,
    fg: [u8; 3],
    s: f32,
) {
    let cx = rect.x as f32 + rect.w as f32 * 0.5;
    let cy = rect.y as f32 + rect.h as f32 * 0.5;
    let r = (1.05 * s).max(0.95);
    draw_aa_segment(buf, stride, height, clip, cx - 5.2 * s, cy + 0.4 * s, cx - 1.4 * s, cy + 4.4 * s, r, fg, 1.0);
    draw_aa_segment(buf, stride, height, clip, cx - 1.4 * s, cy + 4.4 * s, cx + 5.8 * s, cy - 4.0 * s, r, fg, 1.0);
}

#[cfg(test)]
mod tests {
    use super::{
        annotation_dirty_rect, apply_handle_drag, button_tooltip, compute_size_badge,
        compute_toolbar, dim_buffer, draw_selection_chrome, draw_toolbar, draw_toolbar_bars,
        hit_handle, render_non_text_annotation, restore_mosaic_rect, restore_stroke_mask_rect,
        rgb_to_bgra, should_append_stroke_point, stamp_mosaic_segment, stamp_stroke_incremental,
        Annotation, CanvasState, DragHandle, MonitorBox, RectI, StrokeStyle, Tool, ToolbarAction,
        PALETTE,
    };

    #[test]
    fn rect_clamping_rejects_tiny_and_preserves_right_edge_on_negative_start() {
        let small = RectI::from_points((10, 10), (14, 30)).unwrap();
        assert!(small.clamp_to_bounds(100, 100).is_none());
        let neg = RectI::new(-10, -5, 40, 30);
        assert_eq!(neg.clamp_to_bounds(100, 100), Some(RectI::new(0, 0, 30, 25)));
        let edge = RectI::new(80, 90, 40, 40);
        assert_eq!(edge.clamp_to_bounds(100, 100), Some(RectI::new(80, 90, 20, 10)));
    }

    #[test]
    fn canvas_undo_redo_and_branch_clear_work() {
        let mut canvas = CanvasState::default();
        assert!(!canvas.can_undo());
        assert!(!canvas.can_redo());

        let a1 = Annotation::Brush {
            points: vec![(1, 1), (10, 10)],
            color: PALETTE[0],
            width: 4,
        };
        let a2 = Annotation::Rect {
            x0: 2,
            y0: 2,
            x1: 20,
            y1: 20,
            color: PALETTE[3],
            width: 2,
        };
        canvas.push(a1.clone());
        canvas.push(a2.clone());
        assert!(canvas.can_undo());
        assert!(!canvas.can_redo());
        assert!(canvas.undo());
        assert_eq!(canvas.items.len(), 1);
        assert!(canvas.can_redo());
        assert!(canvas.redo());
        assert_eq!(canvas.items, vec![a1.clone(), a2]);

        assert!(canvas.undo());
        canvas.push(Annotation::Arrow {
            x0: 0,
            y0: 0,
            x1: 30,
            y1: 30,
            color: PALETTE[1],
            width: 4,
        });
        assert!(!canvas.can_redo());
        assert_eq!(canvas.items.len(), 2);
    }

    #[test]
    fn handle_hit_and_drag_resize_or_move_within_bounds() {
        let sel = RectI::new(100, 100, 200, 150);
        assert_eq!(hit_handle(sel, 100, 100, 1.0, true), Some(DragHandle::NW));
        assert_eq!(hit_handle(sel, 300, 250, 1.0, true), Some(DragHandle::SE));
        assert_eq!(hit_handle(sel, 200, 100, 1.0, true), Some(DragHandle::N));
        assert_eq!(hit_handle(sel, 180, 180, 1.0, true), Some(DragHandle::Move));
        assert_eq!(hit_handle(sel, 180, 180, 1.0, false), None);

        let moved = apply_handle_drag(sel, DragHandle::Move, 900, -200, 500, 400);
        assert_eq!(moved, RectI::new(300, 0, 200, 150));

        let resized = apply_handle_drag(sel, DragHandle::SE, 50, -30, 500, 400);
        assert_eq!(resized, RectI::new(100, 100, 250, 120));

        // 拖过对边应平滑翻转且保持最小尺寸
        let flipped = apply_handle_drag(sel, DragHandle::NW, 260, 0, 500, 400);
        assert_eq!(flipped, RectI::new(300, 100, 60, 150));
    }

    #[test]
    fn toolbar_places_inside_monitor_and_toggles_subbar_by_tool() {
        let mon = [MonitorBox {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
            scale: 1.0,
        }];
        let sel = RectI::new(200, 200, 400, 300);
        let select_tb = compute_toolbar(sel, Tool::Select, &mon, 1920, 1080);
        assert!(select_tb.sub_bar.is_none());
        assert!(select_tb.main_bar.y >= sel.bottom());
        assert!(select_tb.main_bar.right() <= 1920);

        let brush_tb = compute_toolbar(sel, Tool::Brush, &mon, 1920, 1080);
        let sub = brush_tb.sub_bar.expect("画笔应显示粗细与颜色二级栏");
        assert!(sub.y >= brush_tb.main_bar.bottom());
        assert!(brush_tb.buttons.iter().any(|b| b.action == ToolbarAction::Color(0)));
        assert!(brush_tb.buttons.iter().any(|b| b.action == ToolbarAction::StrokeSize(2)));

        let mosaic_tb = compute_toolbar(sel, Tool::Mosaic, &mon, 1920, 1080);
        assert!(mosaic_tb.sub_bar.is_some());
        assert!(!mosaic_tb.buttons.iter().any(|b| matches!(b.action, ToolbarAction::Color(_))));

        // 全屏选区时工具栏回落到选区内部右下角且不越界
        let full_tb = compute_toolbar(RectI::new(0, 0, 1920, 1080), Tool::Brush, &mon, 1920, 1080);
        assert!(full_tb.main_bar.y >= 0 && full_tb.main_bar.bottom() <= 1080);
        let full_sub = full_tb.sub_bar.unwrap();
        assert!(full_sub.y >= 0 && full_sub.bottom() <= 1080);
    }

    #[test]
    fn annotations_render_inside_clip_and_mosaic_averages_blocks() {
        let w = 80;
        let h = 80;
        let clip = RectI::new(10, 10, 60, 60);
        let white = rgb_to_bgra([255, 255, 255]);
        let mut buf = vec![white; (w * h) as usize];

        // 画笔落在裁剪区外时不污染外部像素
        render_non_text_annotation(
            &mut buf,
            w,
            h,
            clip,
            &Annotation::Brush {
                points: vec![(0, 0), (40, 40)],
                color: PALETTE[0],
                width: 6,
            },
        );
        assert_eq!(buf[0], white);
        assert_eq!(buf[(40 * w + 40) as usize], rgb_to_bgra(PALETTE[0]));

        // 荧光笔保持柔和半透明混合，不覆盖成纯色
        let mut hl_buf = vec![white; (w * h) as usize];
        render_non_text_annotation(
            &mut hl_buf,
            w,
            h,
            clip,
            &Annotation::Highlighter {
                points: vec![(20, 30), (50, 30)],
                color: PALETTE[1],
                width: 4,
            },
        );
        let hl_px = hl_buf[(30 * w + 35) as usize];
        assert_ne!(hl_px, white);
        assert_ne!(hl_px, rgb_to_bgra(PALETTE[1]));

        // 矩形、椭圆、箭头均能正常光栅化
        for ann in [
            Annotation::Rect {
                x0: 15,
                y0: 15,
                x1: 55,
                y1: 55,
                color: PALETTE[3],
                width: 3,
            },
            Annotation::Ellipse {
                x0: 18,
                y0: 18,
                x1: 52,
                y1: 52,
                color: PALETTE[2],
                width: 3,
            },
            Annotation::Arrow {
                x0: 20,
                y0: 50,
                x1: 55,
                y1: 20,
                color: PALETTE[0],
                width: 3,
            },
        ] {
            let mut b = vec![white; (w * h) as usize];
            render_non_text_annotation(&mut b, w, h, clip, &ann);
            assert!(b.iter().any(|&px| px != white));
        }

        // 马赛克把黑白棋盘格平均成灰色块
        let mut mos = vec![0u32; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let c = if (x + y) % 2 == 0 { [255, 255, 255] } else { [0, 0, 0] };
                mos[(y * w + x) as usize] = rgb_to_bgra(c);
            }
        }
        render_non_text_annotation(
            &mut mos,
            w,
            h,
            clip,
            &Annotation::Mosaic {
                points: vec![(32, 32)],
                radius: 12,
                block: 8,
            },
        );
        let cell_px = mos[(32 * w + 32) as usize];
        let [b, g, r, a] = cell_px.to_le_bytes();
        assert_eq!(a, 255);
        assert!((110..=145).contains(&b));
        assert_eq!(b, g);
        assert_eq!(g, r);
        assert_eq!(mos[(33 * w + 33) as usize], cell_px);

        // 工具栏和选区装饰绘制不越界崩溃
        let dimmed = dim_buffer(&[white]);
        assert!(dimmed[0] != white);
        let mut ui = vec![white; 800 * 600];
        let sel = RectI::new(100, 100, 300, 200);
        let tb = compute_toolbar(sel, Tool::Brush, &[], 800, 600);
        draw_selection_chrome(&mut ui, 800, 600, sel, 1.0, true);
        draw_toolbar(&mut ui, 800, 600, &tb, Tool::Brush, 0, 1, true, false, Some(ToolbarAction::Confirm));
        assert_eq!(button_tooltip(ToolbarAction::Tool(Tool::Brush), false), "画笔");
        assert_eq!(button_tooltip(ToolbarAction::Tool(Tool::Brush), true), "Brush");
    }

    #[test]
    fn rect_subtract_partitions_exact_difference() {
        let cases = [
            // 不相交
            (RectI::new(10, 10, 20, 20), RectI::new(40, 40, 10, 10)),
            // 完全覆盖
            (RectI::new(15, 15, 10, 10), RectI::new(10, 10, 30, 30)),
            // 内部挖洞（4 条边带）
            (RectI::new(5, 5, 40, 40), RectI::new(15, 15, 20, 20)),
            // 右下角部分重叠（2 条边带）
            (RectI::new(5, 5, 30, 30), RectI::new(20, 20, 30, 30)),
            // 仅向左扩边（1 条边带）
            (RectI::new(10, 10, 30, 20), RectI::new(18, 10, 22, 20)),
        ];
        for (a, b) in cases {
            let strips = a.subtract(b);
            for y in 0..60 {
                for x in 0..60 {
                    let expected = a.contains(x, y) && !b.contains(x, y);
                    let hit_count = strips.iter().filter(|r| r.contains(x, y)).count();
                    assert_eq!(
                        hit_count,
                        usize::from(expected),
                        "pixel ({x},{y}) mismatch for a={a:?}, b={b:?}, strips={strips:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn incremental_stroke_stamps_match_full_render_and_stay_within_dirty_rect() {
        let w = 120;
        let h = 120;
        let sel = RectI::new(10, 10, 100, 100);
        let white = rgb_to_bgra([255, 255, 255]);
        let committed_sel = vec![white; (sel.w * sel.h) as usize];

        // 1. 采样点最小间距过滤：屏蔽 1px 阶梯抖动，保留真实移动
        assert!(!should_append_stroke_point((50, 50), (51, 50), 1.0));
        assert!(!should_append_stroke_point((50, 50), (51, 51), 1.0));
        assert!(should_append_stroke_point((50, 50), (53, 50), 1.0));
        assert!(!should_append_stroke_point((50, 50), (53, 50), 2.0));
        assert!(should_append_stroke_point((50, 50), (55, 50), 2.0));

        // 2. 画笔逐点增量 + 批量合并增量，结果均与松手后的全量贝塞尔渲染逐像素完全一致
        let curve_pts = [(20, 25), (45, 22), (72, 35), (86, 68), (58, 92), (32, 82)];
        let brush_style = StrokeStyle::Brush {
            color: PALETTE[0],
            width: 4,
        };
        let mut full_brush = vec![white; (w * h) as usize];
        render_non_text_annotation(
            &mut full_brush,
            w,
            h,
            sel,
            &Annotation::Brush {
                points: curve_pts.to_vec(),
                color: PALETTE[0],
                width: 4,
            },
        );
        // 模拟逐点流入 & 批量合并流入两种轨迹
        for batches in [vec![1usize, 2, 3, 4, 5, 6], vec![1, 4, 6]] {
            let mut inc_brush = vec![white; (w * h) as usize];
            let mut mask = vec![0.0f32; (sel.w * sel.h) as usize];
            let mut prev_tail = None;
            let mut old_len = 0usize;
            let mut total_dirty: Option<RectI> = None;
            for next_len in batches {
                let (d, tail) = stamp_stroke_incremental(
                    &mut inc_brush,
                    &committed_sel,
                    &mut mask,
                    w,
                    h,
                    sel,
                    &curve_pts[..next_len],
                    old_len,
                    prev_tail,
                    brush_style,
                );
                if let Some(dr) = d {
                    total_dirty = Some(total_dirty.map_or(dr, |a| a.union(dr)));
                }
                prev_tail = tail;
                old_len = next_len;
            }
            assert_eq!(inc_brush, full_brush);
            let dirty = total_dirty.expect("brush dirty rect");
            for y in 0..h {
                for x in 0..w {
                    if inc_brush[(y * w + x) as usize] != white {
                        assert!(dirty.contains(x, y));
                    }
                }
            }
        }

        // 3. 密集采样点不把边缘抗锯齿叠成硬纯色块，且直角折线被贝塞尔平滑过渡
        let dense_line: Vec<(i32, i32)> = (0..20).map(|i| (20 + i * 3, 50)).collect();
        let mut dense_buf = vec![white; (w * h) as usize];
        render_non_text_annotation(
            &mut dense_buf,
            w,
            h,
            sel,
            &Annotation::Brush {
                points: dense_line,
                color: PALETTE[0],
                width: 4,
            },
        );
        let solid_red = rgb_to_bgra(PALETTE[0]);
        assert_eq!(dense_buf[(50 * w + 50) as usize], solid_red);
        // 距离中心线 2.0px 处（半径恰好等于 2.0）应保持柔和中间抗锯齿色，既非纯白也非硬纯红
        let edge_px = dense_buf[(52 * w + 50) as usize];
        assert_ne!(edge_px, white);
        assert_ne!(edge_px, solid_red);

        let mut corner_buf = vec![white; (w * h) as usize];
        render_non_text_annotation(
            &mut corner_buf,
            w,
            h,
            sel,
            &Annotation::Brush {
                points: vec![(20, 20), (80, 20), (80, 80)],
                color: PALETTE[3],
                width: 4,
            },
        );
        // 二次贝塞尔平滑 Q((50,20),(80,20),(80,50)) 在 t=0.5 处顶点为 (72.5, 27.5)，尖角顶点 (80, 20) 被平滑圆角带过
        assert_ne!(corner_buf[(27 * w + 72) as usize], white);
        assert_eq!(corner_buf[(20 * w + 80) as usize], white);

        // 4. 增量荧光笔来回重叠绘制不叠色变暗，与整笔渲染像素完全一致
        let hl_pts = [(25, 40), (80, 40), (50, 40), (80, 75)];
        let hl_style = StrokeStyle::Highlighter {
            color: PALETTE[1],
            width: 4,
        };
        let mut hl_mask = vec![0.0f32; (sel.w * sel.h) as usize];
        let mut inc_hl = vec![white; (w * h) as usize];
        let mut prev_tail = None;
        let mut total_dirty: Option<RectI> = None;
        for next_len in 1..=hl_pts.len() {
            let (d, tail) = stamp_stroke_incremental(
                &mut inc_hl,
                &committed_sel,
                &mut hl_mask,
                w,
                h,
                sel,
                &hl_pts[..next_len],
                next_len - 1,
                prev_tail,
                hl_style,
            );
            if let Some(dr) = d {
                total_dirty = Some(total_dirty.map_or(dr, |a| a.union(dr)));
            }
            prev_tail = tail;
        }
        let mut full_hl = vec![white; (w * h) as usize];
        render_non_text_annotation(
            &mut full_hl,
            w,
            h,
            sel,
            &Annotation::Highlighter {
                points: hl_pts.to_vec(),
                color: PALETTE[1],
                width: 4,
            },
        );
        assert_eq!(inc_hl, full_hl);
        let hl_dirty = total_dirty.expect("highlighter dirty rect");
        for y in 0..h {
            for x in 0..w {
                if inc_hl[(y * w + x) as usize] != white {
                    assert!(hl_dirty.contains(x, y));
                }
            }
        }

        // 5. 增量马赛克重复扫过同一网格保持幂等，且跨工具栏局部还原后与整笔渲染逐像素一致
        let mut mos = vec![0u32; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let c = if (x + y) % 2 == 0 { [240, 240, 240] } else { [20, 20, 20] };
                mos[(y * w + x) as usize] = rgb_to_bgra(c);
            }
        }
        let mut mos_committed = vec![0u32; (sel.w * sel.h) as usize];
        for y in 0..sel.h {
            let src_start = ((sel.y + y) * w + sel.x) as usize;
            let dst_start = (y * sel.w) as usize;
            mos_committed[dst_start..dst_start + sel.w as usize]
                .copy_from_slice(&mos[src_start..src_start + sel.w as usize]);
        }
        let d_mos = stamp_mosaic_segment(
            &mut mos,
            &mos_committed,
            w,
            h,
            sel,
            (30, 30),
            (70, 50),
            12,
            8,
        )
        .expect("mosaic dirty rect");
        assert!(d_mos.w > 0 && d_mos.h > 0);
        let after_first = mos.clone();
        let _ = stamp_mosaic_segment(
            &mut mos,
            &mos_committed,
            w,
            h,
            sel,
            (30, 30),
            (70, 50),
            12,
            8,
        );
        assert_eq!(mos, after_first);
    }

    #[test]
    fn size_badge_never_overlaps_toolbar_and_fast_badge_stays_in_bounds() {
        let mon = [MonitorBox {
            x: 0,
            y: 0,
            w: 800,
            h: 600,
            scale: 1.0,
        }];
        let cases = [
            RectI::new(0, 0, 800, 600),
            RectI::new(0, 0, 420, 110),
            RectI::new(200, 520, 360, 75),
            RectI::new(30, 20, 120, 80),
            RectI::new(10, 10, 8, 8),
        ];
        for sel in cases {
            let tb = compute_toolbar(sel, Tool::Brush, &mon, 800, 600);
            assert!(
                tb.size_badge.intersect(tb.main_bar).is_none(),
                "badge {:?} intersected main_bar {:?} for sel {:?}",
                tb.size_badge,
                tb.main_bar,
                sel
            );
            if let Some(sub) = tb.sub_bar {
                assert!(
                    tb.size_badge.intersect(sub).is_none(),
                    "badge {:?} intersected sub_bar {:?} for sel {:?}",
                    tb.size_badge,
                    sub,
                    sel
                );
            }
            let fast_badge = compute_size_badge(sel, &mon, 800, 600);
            assert!(fast_badge.x >= 0 && fast_badge.y >= 0);
            assert!(fast_badge.right() <= 800 && fast_badge.bottom() <= 600);
        }
    }

    #[test]
    fn restore_mosaic_rect_matches_full_render_across_partial_overlap() {
        let w = 120;
        let h = 120;
        let sel = RectI::new(10, 10, 100, 100);
        let mut base = vec![0u32; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 5 + y * 3) % 256) as u8;
                let g = ((x * 7 + y * 11) % 256) as u8;
                let b = ((x * 13 + y * 2) % 256) as u8;
                base[(y * w + x) as usize] = rgb_to_bgra([r, g, b]);
            }
        }
        let mut committed_sel = vec![0u32; (sel.w * sel.h) as usize];
        for y in 0..sel.h {
            let src = ((sel.y + y) * w + sel.x) as usize;
            let dst = (y * sel.w) as usize;
            committed_sel[dst..dst + sel.w as usize]
                .copy_from_slice(&base[src..src + sel.w as usize]);
        }
        let pts = vec![(20, 25), (50, 45), (85, 75)];
        let mut full = base.clone();
        render_non_text_annotation(
            &mut full,
            w,
            h,
            sel,
            &Annotation::Mosaic {
                points: pts.clone(),
                radius: 12,
                block: 10,
            },
        );
        // 模拟部分区域被工具栏覆盖后局部还原（故意把 sub 边界落在网格块中间）
        let mut live = base;
        for pair in pts.windows(2) {
            let _ = stamp_mosaic_segment(&mut live, &committed_sel, w, h, sel, pair[0], pair[1], 12, 10);
        }
        let overlap = RectI::new(33, 31, 37, 29);
        for y in overlap.y..overlap.bottom() {
            let row = (y * w) as usize;
            live[row + overlap.x as usize..row + overlap.right() as usize].fill(0xFF12_3456);
        }
        restore_mosaic_rect(&mut live, &committed_sel, w, h, sel, overlap, &pts, 12, 10);
        assert_eq!(live, full);
    }

    #[test]
    fn fast_shape_outlines_keep_interior_clean_and_respect_dirty_rect() {
        let w = 140;
        let h = 120;
        let sel = RectI::new(10, 10, 120, 100);
        let white = rgb_to_bgra([255, 255, 255]);

        // 矩形空心描边：内部中心保持白底，四条边着色，脏矩形完整覆盖修改区域
        let rect_ann = Annotation::Rect {
            x0: 25,
            y0: 20,
            x1: 105,
            y1: 90,
            color: PALETTE[3],
            width: 4,
        };
        let mut rect_buf = vec![white; (w * h) as usize];
        render_non_text_annotation(&mut rect_buf, w, h, sel, &rect_ann);
        assert_eq!(rect_buf[(55 * w + 65) as usize], white);
        assert_eq!(rect_buf[(20 * w + 65) as usize], rgb_to_bgra(PALETTE[3]));
        assert_eq!(rect_buf[(90 * w + 65) as usize], rgb_to_bgra(PALETTE[3]));
        assert_eq!(rect_buf[(55 * w + 25) as usize], rgb_to_bgra(PALETTE[3]));
        assert_eq!(rect_buf[(55 * w + 105) as usize], rgb_to_bgra(PALETTE[3]));
        let rect_dirty = annotation_dirty_rect(&rect_ann, w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                if rect_buf[(y * w + x) as usize] != white {
                    assert!(rect_dirty.contains(x, y));
                }
            }
        }

        // 椭圆扫描线环带描边：内部中心保持白底，上下左右顶点着色，脏矩形完整覆盖
        let ellipse_ann = Annotation::Ellipse {
            x0: 25,
            y0: 20,
            x1: 105,
            y1: 90,
            color: PALETTE[2],
            width: 4,
        };
        let mut ell_buf = vec![white; (w * h) as usize];
        render_non_text_annotation(&mut ell_buf, w, h, sel, &ellipse_ann);
        assert_eq!(ell_buf[(55 * w + 65) as usize], white);
        assert_ne!(ell_buf[(20 * w + 65) as usize], white);
        assert_ne!(ell_buf[(90 * w + 65) as usize], white);
        assert_ne!(ell_buf[(55 * w + 25) as usize], white);
        assert_ne!(ell_buf[(55 * w + 105) as usize], white);
        let ell_dirty = annotation_dirty_rect(&ellipse_ann, w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                if ell_buf[(y * w + x) as usize] != white {
                    assert!(ell_dirty.contains(x, y));
                }
            }
        }

        // 斜向箭头：杆身中点与箭头尖端着色，远离斜线的角落保持干净，脏矩形完整覆盖
        let arrow_ann = Annotation::Arrow {
            x0: 20,
            y0: 20,
            x1: 110,
            y1: 95,
            color: PALETTE[0],
            width: 4,
        };
        let mut arrow_buf = vec![white; (w * h) as usize];
        render_non_text_annotation(&mut arrow_buf, w, h, sel, &arrow_ann);
        assert_ne!(arrow_buf[(57 * w + 65) as usize], white);
        assert_ne!(arrow_buf[(94 * w + 109) as usize], white);
        assert_eq!(arrow_buf[(95 * w + 20) as usize], white);
        let arrow_dirty = annotation_dirty_rect(&arrow_ann, w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                if arrow_buf[(y * w + x) as usize] != white {
                    assert!(arrow_dirty.contains(x, y));
                }
            }
        }
    }

    #[test]
    fn toolbar_bars_redraw_after_mask_restore_never_overdarkens_or_touches_badge() {
        let w = 800;
        let h = 600;
        let sel = RectI::new(0, 0, w, h);
        let white = rgb_to_bgra([255, 255, 255]);
        let committed_sel = vec![white; (w * h) as usize];
        let mut mask = vec![0.0f32; (w * h) as usize];
        let style = StrokeStyle::Brush {
            color: PALETTE[0],
            width: 4,
        };
        let mon = [MonitorBox {
            x: 0,
            y: 0,
            w,
            h,
            scale: 1.0,
        }];
        let tb = compute_toolbar(sel, Tool::Brush, &mon, w, h);
        let bar_pad = (4.0 * tb.scale).ceil() as i32 + 2;
        let main_exp = tb.main_bar.expand(bar_pad, w, h);
        let sub_exp = tb.sub_bar.expect("brush sub bar").expand(bar_pad, w, h);

        // 先画一笔穿过工具栏区域的画笔轨迹
        let mut buf = vec![white; (w * h) as usize];
        let pts = [
            (tb.main_bar.x - 10, tb.main_bar.y + 10),
            (tb.main_bar.x + 80, tb.main_bar.y + 10),
        ];
        let _ = stamp_stroke_incremental(
            &mut buf,
            &committed_sel,
            &mut mask,
            w,
            h,
            sel,
            &pts,
            0,
            None,
            style,
        );

        // 单次绘制工具栏条（不碰 size_badge）
        draw_toolbar_bars(&mut buf, w, h, &tb, Tool::Brush, 0, 1, true, false, None);
        let after_one_draw = buf.clone();
        // 验证 draw_toolbar_bars 不会修改远处的 size_badge 像素
        let badge_cx = tb.size_badge.x + tb.size_badge.w / 2;
        let badge_cy = tb.size_badge.y + tb.size_badge.h / 2;
        assert_eq!(after_one_draw[(badge_cy * w + badge_cx) as usize], white);

        // 连续模拟 5 帧“还原背景 + 重画工具栏条”，阴影与底板像素必须与单次绘制完全一致，不越叠越黑
        for _ in 0..5 {
            let _ = restore_stroke_mask_rect(
                &mut buf,
                &committed_sel,
                &mask,
                w,
                h,
                sel,
                main_exp,
                &pts,
                style,
            );
            let _ = restore_stroke_mask_rect(
                &mut buf,
                &committed_sel,
                &mask,
                w,
                h,
                sel,
                sub_exp,
                &pts,
                style,
            );
            draw_toolbar_bars(&mut buf, w, h, &tb, Tool::Brush, 0, 1, true, false, None);
        }
        assert_eq!(buf, after_one_draw);
    }

    #[test]
    fn mosaic_multi_segment_averages_cells_and_is_idempotent() {
        let w = 64;
        let h = 64;
        let sel = RectI::new(0, 0, w, h);
        // Checkerboard so any cell average differs from both endpoints
        let mut committed = vec![0u32; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                committed[(y * w + x) as usize] = if (x + y) % 2 == 0 {
                    rgb_to_bgra([20, 40, 60])
                } else {
                    rgb_to_bgra([220, 200, 180])
                };
            }
        }
        let pts = [(12, 12), (28, 12), (28, 28), (12, 12)];
        let mut once = committed.clone();
        super::apply_mosaic_from_committed(&mut once, &committed, w, h, sel, sel, &pts, 8, 8);
        // Applying again over the same committed source produces bit-identical output
        let mut twice = once.clone();
        super::apply_mosaic_from_committed(&mut twice, &committed, w, h, sel, sel, &pts, 8, 8);
        assert_eq!(once, twice);
        // Touched block around (12, 12) should be uniform averaged color (~120, 120, 120)
        let avg = once[(12 * w + 12) as usize];
        assert_eq!(avg, once[(13 * w + 12) as usize]);
        assert_eq!(avg, rgb_to_bgra([120, 120, 120]));
        // Untouched corner stays original checkerboard
        assert_eq!(once[((h - 1) * w + (w - 1)) as usize], committed[((h - 1) * w + (w - 1)) as usize]);
    }
}
