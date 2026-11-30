//! 区域截图与原位标注编辑器。
//! 启动时立即冻结整块虚拟屏幕，框选松手后在选区旁弹出悬浮工具栏，
//! 支持画笔、荧光笔、矩形、椭圆、箭头、马赛克、中文 IME 文字标注、颜色/粗细、撤销重做与选区微调，
//! 确认后再编码入库并写入剪贴板。

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, Manager};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    CreateRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, GetDC, GetDIBits,
    InvalidateRect, ReleaseDC, SelectClipRgn, SelectObject, SetBkColor, SetBkMode, SetTextColor,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_TOP, DT_VCENTER, DT_WORDBREAK, FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT,
    HGDIOBJ, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE, VK_PROCESSKEY,
    VK_RETURN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, LoadCursorW, MoveWindow, PostMessageW,
    PostQuitMessage, RegisterClassW, SendMessageW, SetCursor, SetForegroundWindow,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, CS_DBLCLKS, GWLP_USERDATA, GWLP_WNDPROC,
    IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE,
    IDC_SIZEWE, MSG, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SW_HIDE, SW_SHOW, WM_APP, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CHAR, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_ERASEBKGND, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN,
    WM_SETCURSOR, WM_SETFONT, WNDCLASSW, WNDPROC, WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::capture_draw::{
    self, Annotation, CanvasState, DragHandle, MonitorBox, RectI, Tool, ToolbarAction,
    ToolbarLayout, FONT_PRESETS, MAX_PIXELS, MIN_EDGE, MOSAIC_BLOCK_PRESETS, PALETTE,
    STROKE_PRESETS,
};
use crate::clipboard;
use crate::images;
use crate::panel;
use crate::watcher;

const WM_APP_TEXT_CANCEL: u32 = WM_APP + 1;
const WM_APP_TEXT_COMMIT: u32 = WM_APP + 2;

const EN_CHANGE_CODE: u32 = 0x0300;
const ES_MULTILINE_STYLE: u32 = 0x0004;
const ES_AUTOVSCROLL_STYLE: u32 = 0x0040;
const ES_AUTOHSCROLL_STYLE: u32 = 0x0080;
const ES_WANTRETURN_STYLE: u32 = 0x1000;

static BUSY: AtomicBool = AtomicBool::new(false);

struct CapturedImage {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

#[derive(Clone, Copy)]
struct RawMonitor {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: f32,
}

struct CapturePlan {
    on_screen: bool,
    auto_hide: bool,
    is_en: bool,
    monitors: Vec<RawMonitor>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Selecting { anchor: (i32, i32), cursor: (i32, i32) },
    Editing,
}

enum ActiveOp {
    None,
    Adjusting {
        handle: DragHandle,
        orig: RectI,
        start: (i32, i32),
    },
    Drawing(Annotation),
}

struct TextBoxState {
    hwnd: HWND,
    font: HFONT,
    bg_brush: HBRUSH,
    text_colorref: u32,
    bg_colorref: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    max_w: i32,
    max_h: i32,
    font_px: i32,
    color: [u8; 3],
    prev_proc: isize,
}

struct EditorState {
    phase: Phase,
    selection: Option<RectI>,
    tool: Tool,
    color_idx: usize,
    size_idx: usize,
    canvas: CanvasState,
    active_op: ActiveOp,
    toolbar: Option<ToolbarLayout>,
    hovered: Option<ToolbarAction>,
    committed_sel: Vec<u32>,
    text_box: Option<TextBoxState>,
    result: Option<CapturedImage>,
}

struct BackBuffer {
    ptr: *mut u32,
    len: usize,
}

impl BackBuffer {
    fn as_mut_slice(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

struct Overlay {
    width: i32,
    height: i32,
    is_en: bool,
    monitors: Vec<MonitorBox>,
    base_pixels: Vec<u32>,
    dim_pixels: Vec<u32>,
    back_dc: HDC,
    back_buf: RefCell<BackBuffer>,
    // 以下 4 个原子/Cell 字段供 WM_CTLCOLOREDIT 和子类 EDIT 直接读取，绝不触发 RefCell 重入借用。
    edit_hwnd: Cell<isize>,
    edit_prev_proc: Cell<isize>,
    edit_text_colorref: Cell<u32>,
    edit_bg_colorref: Cell<u32>,
    edit_bg_brush: Cell<isize>,
    ime_composing: Cell<bool>,
    state: RefCell<EditorState>,
}

#[tauri::command]
pub fn start_capture(app: AppHandle) {
    begin(&app);
}

pub fn begin(app: &AppHandle) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    thread::spawn(move || {
        let Some(plan) = prepare(&app) else {
            BUSY.store(false, Ordering::SeqCst);
            return;
        };
        if plan.on_screen {
            if plan.auto_hide {
                panel::hide(&app);
            } else {
                panel::hide_temporarily(&app);
            }
            // 等面板从桌面合成里消失，避免冻结画面里带上 Dogear 自己。
            thread::sleep(Duration::from_millis(60));
        }

        match unsafe { select_and_edit(&plan.monitors, plan.is_en) } {
            Ok(Some(captured)) => {
                if let Err(err) = encode_and_store(&app, &captured) {
                    eprintln!("截图保存失败: {err}");
                }
            }
            Ok(None) => {}
            Err(err) => eprintln!("截图失败: {err}"),
        }
        restore_panel(&app, &plan);
        BUSY.store(false, Ordering::SeqCst);
    });
}

/// 截图结束后面板怎么回来。
/// 开始时不在屏幕上：保持收起，避免盖住正在粘贴的窗口。
/// 自动隐藏开着且当时开着：按呼出打开。失焦本来就会收起，截完回到弹出层。
/// 自动隐藏关着且当时开着：原位置显示。失焦不该收起，藏起来只是为了不进画面。
#[derive(Debug, PartialEq, Eq)]
enum AfterCapture {
    StayHidden,
    Summon,
    RevealInPlace,
}

fn after_capture(on_screen: bool, auto_hide: bool) -> AfterCapture {
    if !on_screen {
        return AfterCapture::StayHidden;
    }
    if auto_hide {
        AfterCapture::Summon
    } else {
        AfterCapture::RevealInPlace
    }
}

fn prepare(app: &AppHandle) -> Option<CapturePlan> {
    let window = app.get_webview_window("main")?;
    let on_screen = window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false);
    let monitors = window
        .available_monitors()
        .unwrap_or_default()
        .into_iter()
        .map(|m| RawMonitor {
            x: m.position().x,
            y: m.position().y,
            w: m.size().width as i32,
            h: m.size().height as i32,
            scale: m.scale_factor() as f32,
        })
        .collect();
    let state = app.try_state::<std::sync::Mutex<crate::state::AppState>>()?;
    let mut guard = state.lock().ok()?;
    guard.capture_active = true;
    Some(CapturePlan {
        on_screen,
        auto_hide: guard.settings.auto_hide,
        is_en: guard.settings.language == "en",
        monitors,
    })
}

fn restore_panel(app: &AppHandle, plan: &CapturePlan) {
    match after_capture(plan.on_screen, plan.auto_hide) {
        AfterCapture::StayHidden => {}
        AfterCapture::Summon => panel::open(app),
        AfterCapture::RevealInPlace => panel::reveal_in_place(app),
    }
    let Some(state) = app.try_state::<std::sync::Mutex<crate::state::AppState>>() else {
        return;
    };
    let Ok(mut guard) = state.lock() else {
        return;
    };
    guard.capture_active = false;
    if plan.on_screen {
        // 截图层关掉时还会再送一次失焦，留出时间，避免弹出层刚回来又被收起。
        guard.ignore_blur_until = crate::state::now_ms() + 800;
    }
}

fn encode_and_store(app: &AppHandle, captured: &CapturedImage) -> Result<(), String> {
    let png = images::encode(captured.width, captured.height, &captured.bgra)?;
    let hash = images::hash(&png);
    // 先入库再写入剪切板。写入时打上自己的标记，监听器就不会把同一张图再记一遍。
    watcher::record_image(app, &png, &hash, None);
    if let Err(err) = clipboard::write_image(&png, &hash) {
        eprintln!("截图已保存，但没能放进剪切板: {err}");
    }
    Ok(())
}

unsafe fn select_and_edit(
    raw_monitors: &[RawMonitor],
    is_en: bool,
) -> Result<Option<CapturedImage>, String> {
    let origin_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
    let origin_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
    let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if width <= 0 || height <= 0 {
        return Err("读不到屏幕尺寸".into());
    }
    if i64::from(width) * i64::from(height) > MAX_PIXELS {
        return Err("屏幕太大，无法框选".into());
    }

    // 先冻结整屏画面，下拉菜单/悬浮提示不会因遮罩出现而消失，也支持原位实时编辑与零闪烁重绘。
    let base_pixels = capture_virtual_screen(origin_x, origin_y, width, height)?;
    let dim_pixels = capture_draw::dim_buffer(&base_pixels);

    let monitors: Vec<MonitorBox> = raw_monitors
        .iter()
        .map(|m| MonitorBox {
            x: m.x - origin_x,
            y: m.y - origin_y,
            w: m.w,
            h: m.h,
            scale: m.scale.clamp(1.0, 2.5),
        })
        .collect();

    let instance = GetModuleHandleW(None).map_err(|err| err.to_string())?;
    let class_name = w!("DogearCaptureOverlayV2");
    let window_class = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(wnd_proc),
        hInstance: instance.into(),
        lpszClassName: class_name,
        hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
        ..Default::default()
    };
    RegisterClassW(&window_class);

    let screen_dc = GetDC(None);
    if screen_dc.is_invalid() {
        return Err("无法读取屏幕".into());
    }
    let back_dc = CreateCompatibleDC(Some(screen_dc));
    if back_dc.is_invalid() {
        ReleaseDC(None, screen_dc);
        return Err("无法准备截图画布".into());
    }
    let header = dib_header(width, height);
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let dib = CreateDIBSection(
        Some(back_dc),
        &header,
        DIB_RGB_COLORS,
        &mut bits,
        None,
        0,
    );
    if dib.is_err() || bits.is_null() {
        let _ = DeleteDC(back_dc);
        ReleaseDC(None, screen_dc);
        return Err("无法创建截图画布".into());
    }
    let dib = dib.unwrap_or_default();
    let prev_bmp = SelectObject(back_dc, HGDIOBJ(dib.0));

    let back_pixels = bits as *mut u32;
    let total_pixels = (width as usize) * (height as usize);
    std::slice::from_raw_parts_mut(back_pixels, total_pixels).copy_from_slice(&dim_pixels);

    let overlay = Box::new(Overlay {
        width,
        height,
        is_en,
        monitors,
        base_pixels,
        dim_pixels,
        back_dc,
        back_buf: RefCell::new(BackBuffer {
            ptr: back_pixels,
            len: total_pixels,
        }),
        edit_hwnd: Cell::new(0),
        edit_prev_proc: Cell::new(0),
        edit_text_colorref: Cell::new(0),
        edit_bg_colorref: Cell::new(0),
        edit_bg_brush: Cell::new(0),
        ime_composing: Cell::new(false),
        state: RefCell::new(EditorState {
            phase: Phase::Idle,
            selection: None,
            tool: Tool::Select,
            color_idx: 0,
            size_idx: 1,
            canvas: CanvasState::default(),
            active_op: ActiveOp::None,
            toolbar: None,
            hovered: None,
            committed_sel: Vec::new(),
            text_box: None,
            result: None,
        }),
    });
    let overlay_ptr = Box::into_raw(overlay);

    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        class_name,
        w!(""),
        WS_POPUP | WS_CLIPCHILDREN,
        origin_x,
        origin_y,
        width,
        height,
        None,
        None,
        Some(instance.into()),
        None,
    );
    let hwnd = match hwnd {
        Ok(hwnd) => hwnd,
        Err(err) => {
            let _ = Box::from_raw(overlay_ptr);
            SelectObject(back_dc, prev_bmp);
            let _ = DeleteObject(HGDIOBJ(dib.0));
            let _ = DeleteDC(back_dc);
            ReleaseDC(None, screen_dc);
            return Err(err.to_string());
        }
    };

    SetWindowLongPtrW(hwnd, GWLP_USERDATA, overlay_ptr as isize);
    let _ = ShowWindow(hwnd, SW_SHOW);
    take_foreground(hwnd);
    let _ = SetFocus(Some(hwnd));
    let _ = InvalidateRect(Some(hwnd), None, false);

    let mut message = MSG::default();
    while GetMessageW(&mut message, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&message);
        DispatchMessageW(&message);
    }

    // 退出前先销毁可能残留的子文本框与 GDI 资源。
    (*overlay_ptr).destroy_text_box(false);
    let _ = ShowWindow(hwnd, SW_HIDE);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    let _ = DestroyWindow(hwnd);
    let overlay = Box::from_raw(overlay_ptr);
    let result = overlay.state.into_inner().result;
    SelectObject(back_dc, prev_bmp);
    let _ = DeleteObject(HGDIOBJ(dib.0));
    let _ = DeleteDC(back_dc);
    ReleaseDC(None, screen_dc);
    Ok(result)
}

impl Overlay {
    fn with_back_buf<R>(&self, f: impl FnOnce(&mut [u32]) -> R) -> Option<R> {
        let mut guard = self.back_buf.try_borrow_mut().ok()?;
        Some(f(guard.as_mut_slice()))
    }

    fn current_scale(&self, sel: RectI) -> f32 {
        capture_draw::monitor_for_rect(sel, &self.monitors, self.width, self.height)
            .scale
            .clamp(1.0, 2.5)
    }

    fn copy_rect_from_base(&self, sel: RectI) {
        let stride = self.width as usize;
        let x0 = sel.x.max(0) as usize;
        let x1 = sel.right().min(self.width) as usize;
        let y0 = sel.y.max(0) as usize;
        let y1 = sel.bottom().min(self.height) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.with_back_buf(|buf| {
            for y in y0..y1 {
                let start = y * stride + x0;
                let end = y * stride + x1;
                buf[start..end].copy_from_slice(&self.base_pixels[start..end]);
            }
        });
    }

    fn copy_sel_to_vec(&self, sel: RectI, out: &mut Vec<u32>) {
        let stride = self.width as usize;
        let w = sel.w.max(0) as usize;
        let h = sel.h.max(0) as usize;
        out.clear();
        out.reserve(w * h);
        self.with_back_buf(|buf| {
            for dy in 0..h {
                let y = (sel.y as usize) + dy;
                let start = y * stride + (sel.x as usize);
                out.extend_from_slice(&buf[start..start + w]);
            }
        });
    }

    fn copy_vec_to_sel(&self, sel: RectI, src: &[u32]) {
        let w = sel.w.max(0) as usize;
        let h = sel.h.max(0) as usize;
        if src.len() < w * h {
            return;
        }
        let stride = self.width as usize;
        self.with_back_buf(|buf| {
            for dy in 0..h {
                let y = (sel.y as usize) + dy;
                let dst_start = y * stride + (sel.x as usize);
                let src_start = dy * w;
                buf[dst_start..dst_start + w].copy_from_slice(&src[src_start..src_start + w]);
            }
        });
    }

    /// 按严格 Z 序把原图 + 所有已提交标注（含 ClearType 中文文字）合成到 `committed_sel`。
    fn rebuild_committed(&self) {
        let Ok(mut st) = self.state.try_borrow_mut() else {
            return;
        };
        let Some(sel) = st.selection else {
            st.committed_sel.clear();
            return;
        };
        self.copy_rect_from_base(sel);
        for ann in &st.canvas.items {
            match ann {
                Annotation::Text {
                    x,
                    y,
                    max_w,
                    text,
                    color,
                    font_px,
                } => unsafe {
                    draw_gdi_text(
                        self.back_dc,
                        sel,
                        *x,
                        *y,
                        *max_w,
                        text,
                        *color,
                        *font_px,
                    );
                },
                other => {
                    self.with_back_buf(|buf| {
                        capture_draw::render_non_text_annotation(
                            buf,
                            self.width,
                            self.height,
                            sel,
                            other,
                        );
                    });
                }
            }
        }
        let mut snap = std::mem::take(&mut st.committed_sel);
        self.copy_sel_to_vec(sel, &mut snap);
        st.committed_sel = snap;
    }

    /// 整屏合成到离屏 backbuffer 并请求刷新。
    fn render_full(&self, hwnd: HWND) {
        {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            self.with_back_buf(|buf| buf.copy_from_slice(&self.dim_pixels));

            match st.phase {
                Phase::Idle => {}
                Phase::Selecting { anchor, cursor } => {
                    if let Some(raw) = RectI::from_points(anchor, cursor) {
                        if let Some(sel) = raw.clamp_to_bounds(self.width, self.height) {
                            let scale = self.current_scale(sel);
                            self.copy_rect_from_base(sel);
                            let layout = capture_draw::compute_toolbar(
                                sel,
                                Tool::Select,
                                &self.monitors,
                                self.width,
                                self.height,
                            );
                            let full = RectI::new(0, 0, self.width, self.height);
                            self.with_back_buf(|buf| {
                                capture_draw::draw_selection_chrome(
                                    buf,
                                    self.width,
                                    self.height,
                                    sel,
                                    scale,
                                    false,
                                );
                                capture_draw::draw_rounded_rect_fill(
                                    buf,
                                    self.width,
                                    self.height,
                                    full,
                                    layout.size_badge,
                                    6.0 * scale,
                                    [20, 22, 28],
                                    0.88,
                                );
                                capture_draw::draw_rounded_rect_stroke(
                                    buf,
                                    self.width,
                                    self.height,
                                    full,
                                    layout.size_badge,
                                    6.0 * scale,
                                    1.0,
                                    [68, 72, 88],
                                    0.85,
                                );
                            });
                            unsafe {
                                draw_badge_text(
                                    self.back_dc,
                                    layout.size_badge,
                                    &format!("{} × {}", sel.w, sel.h),
                                    scale,
                                );
                            }
                        }
                    }
                }
                Phase::Editing => {
                    if let Some(sel) = st.selection {
                        let scale = self.current_scale(sel);
                        if st.committed_sel.len() == (sel.w as usize) * (sel.h as usize) {
                            self.copy_vec_to_sel(sel, &st.committed_sel);
                        } else {
                            self.copy_rect_from_base(sel);
                        }
                        if let ActiveOp::Drawing(ref live) = st.active_op {
                            self.with_back_buf(|buf| {
                                capture_draw::render_non_text_annotation(
                                    buf,
                                    self.width,
                                    self.height,
                                    sel,
                                    live,
                                );
                            });
                        }
                        let show_handles = st.tool == Tool::Select && st.text_box.is_none();
                        let layout = capture_draw::compute_toolbar(
                            sel,
                            st.tool,
                            &self.monitors,
                            self.width,
                            self.height,
                        );
                        self.with_back_buf(|buf| {
                            capture_draw::draw_selection_chrome(
                                buf,
                                self.width,
                                self.height,
                                sel,
                                scale,
                                show_handles,
                            );
                            if let Some(ref tb) = st.text_box {
                                let frame = RectI::new(tb.x - 2, tb.y - 2, tb.w + 4, tb.h + 4);
                                capture_draw::draw_rounded_rect_stroke(
                                    buf,
                                    self.width,
                                    self.height,
                                    RectI::new(0, 0, self.width, self.height),
                                    frame,
                                    3.0 * scale,
                                    (1.5 * scale).max(1.2),
                                    [74, 90, 240],
                                    0.95,
                                );
                            }
                            capture_draw::draw_toolbar(
                                buf,
                                self.width,
                                self.height,
                                &layout,
                                st.tool,
                                st.color_idx,
                                st.size_idx,
                                st.canvas.can_undo(),
                                st.canvas.can_redo(),
                                st.hovered,
                            );
                        });
                        unsafe {
                            draw_badge_text(
                                self.back_dc,
                                layout.size_badge,
                                &format!("{} × {}", sel.w, sel.h),
                                layout.scale,
                            );
                            if matches!(st.active_op, ActiveOp::None) {
                                if let Some(action) = st.hovered {
                                    self.draw_hover_tooltip(&layout, action, sel);
                                }
                            }
                        }
                        st.toolbar = Some(layout);
                    }
                }
            }
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// 涂鸦拖拽热路径：仅重绘选区内部（< 1ms），避免每帧拷贝 4K 整屏。
    fn render_live_stroke(&self, hwnd: HWND) {
        let dirty = {
            let Ok(st) = self.state.try_borrow() else {
                return;
            };
            let Some(sel) = st.selection else {
                return;
            };
            let scale = self.current_scale(sel);
            self.copy_vec_to_sel(sel, &st.committed_sel);
            self.with_back_buf(|buf| {
                if let ActiveOp::Drawing(ref live) = st.active_op {
                    capture_draw::render_non_text_annotation(
                        buf,
                        self.width,
                        self.height,
                        sel,
                        live,
                    );
                }
                capture_draw::draw_selection_chrome(buf, self.width, self.height, sel, scale, false);
            });
            let mut region = sel.expand((10.0 * scale).ceil() as i32, self.width, self.height);
            // 若全屏选区时工具栏叠在选区内部，顺手补画工具栏避免被笔迹盖住。
            if let Some(ref layout) = st.toolbar {
                let tb_bounds = layout.bounds();
                let overlaps = tb_bounds.x < sel.right()
                    && tb_bounds.right() > sel.x
                    && tb_bounds.y < sel.bottom()
                    && tb_bounds.bottom() > sel.y;
                if overlaps {
                    self.with_back_buf(|buf| {
                        capture_draw::draw_toolbar(
                            buf,
                            self.width,
                            self.height,
                            layout,
                            st.tool,
                            st.color_idx,
                            st.size_idx,
                            st.canvas.can_undo(),
                            st.canvas.can_redo(),
                            st.hovered,
                        );
                    });
                    unsafe {
                        draw_badge_text(
                            self.back_dc,
                            layout.size_badge,
                            &format!("{} × {}", sel.w, sel.h),
                            layout.scale,
                        );
                    }
                    region = region.union(tb_bounds.expand(4, self.width, self.height));
                }
            }
            region
        };
        let win_rect = RECT {
            left: dirty.x,
            top: dirty.y,
            right: dirty.right(),
            bottom: dirty.bottom(),
        };
        unsafe {
            let _ = InvalidateRect(Some(hwnd), Some(&win_rect), false);
        }
    }

    unsafe fn draw_hover_tooltip(&self, layout: &ToolbarLayout, action: ToolbarAction, sel: RectI) {
        let Some(btn) = layout.buttons.iter().find(|b| b.action == action) else {
            return;
        };
        let label = capture_draw::button_tooltip(action, self.is_en);
        let s = layout.scale;
        let font_px = (12.0 * s).round().max(11.0) as i32;
        let Some(font) = create_ui_font(font_px, false) else {
            return;
        };
        let old = SelectObject(self.back_dc, HGDIOBJ(font.0));
        let mut wide = to_wide(label);
        let mut measure = RECT::default();
        DrawTextW(
            self.back_dc,
            &mut wide,
            &mut measure,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
        let pad_x = (8.0 * s).round() as i32;
        let pad_y = (4.0 * s).round() as i32;
        let tip_w = (measure.right - measure.left) + pad_x * 2;
        let tip_h = (measure.bottom - measure.top) + pad_y * 2;

        let mon = capture_draw::monitor_for_rect(sel, &self.monitors, self.width, self.height);
        let margin = (6.0 * s).round() as i32;
        let cx = btn.rect.x + btn.rect.w / 2;
        let tip_x = (cx - tip_w / 2).clamp(mon.x + margin, (mon.right() - margin - tip_w).max(mon.x + margin));
        let in_sub = layout.sub_bar.is_some_and(|sub| sub.contains(cx, btn.rect.y + 1));
        let gap = (6.0 * s).round() as i32;
        let tip_y = if in_sub {
            let sub = layout.sub_bar.unwrap();
            let below = sub.bottom() + gap;
            if below + tip_h <= mon.bottom() - margin {
                below
            } else {
                (sub.y - gap - tip_h).max(mon.y + margin)
            }
        } else {
            let above = layout.main_bar.y - gap - tip_h;
            if above >= mon.y + margin
                && !layout.sub_bar.is_some_and(|sub| sub.contains(cx, above + tip_h / 2))
            {
                above
            } else {
                (layout.main_bar.bottom() + gap).min((mon.bottom() - margin - tip_h).max(mon.y + margin))
            }
        };
        let tip_rect = RectI::new(tip_x, tip_y, tip_w, tip_h);
        let full = RectI::new(0, 0, self.width, self.height);
        self.with_back_buf(|buf| {
            capture_draw::draw_rounded_rect_fill(
                buf,
                self.width,
                self.height,
                full,
                tip_rect,
                5.0 * s,
                [18, 20, 26],
                0.94,
            );
            capture_draw::draw_rounded_rect_stroke(
                buf,
                self.width,
                self.height,
                full,
                tip_rect,
                5.0 * s,
                1.0,
                [74, 79, 98],
                0.9,
            );
        });

        let _ = SetBkMode(self.back_dc, TRANSPARENT);
        SetTextColor(self.back_dc, COLORREF(0x00F2F4F8));
        let mut draw_rc = RECT {
            left: tip_rect.x,
            top: tip_rect.y,
            right: tip_rect.right(),
            bottom: tip_rect.bottom(),
        };
        DrawTextW(
            self.back_dc,
            &mut wide,
            &mut draw_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(self.back_dc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }

    /// 打开支持中文 IME 的原生子输入框。
    fn open_text_box(&self, parent: HWND, click_x: i32, click_y: i32) {
        self.destroy_text_box(true);
        let (sel, color, size_idx) = {
            let Ok(st) = self.state.try_borrow() else {
                return;
            };
            let Some(sel) = st.selection else {
                return;
            };
            (sel, PALETTE[st.color_idx], st.size_idx)
        };
        let scale = self.current_scale(sel);
        let font_px = (FONT_PRESETS[size_idx] as f32 * scale).round().max(14.0) as i32;
        let min_w = (120.0 * scale).round() as i32;
        let min_h = (font_px as f32 * 1.45).round() as i32;
        let pad = (4.0 * scale).round() as i32;
        let x = click_x.clamp(sel.x + pad, (sel.right() - min_w.min(sel.w)).max(sel.x));
        let y = click_y.clamp(sel.y + pad, (sel.bottom() - min_h.min(sel.h)).max(sel.y));
        let max_w = (sel.right() - x - pad).max(40).min(sel.w.max(40));
        let max_h = (sel.bottom() - y - pad).max(min_h).min(sel.h.max(min_h));
        let init_w = min_w.min(max_w);
        let init_h = min_h.min(max_h);

        // 白字配深色输入底，其余颜色配浅色输入底，输入时始终清晰可见。
        let is_light_text = color[0] > 210 && color[1] > 210 && color[2] > 210;
        let bg_rgb = if is_light_text { [28u8, 30, 38] } else { [250u8, 250, 252] };
        let text_colorref = rgb_to_colorref(color);
        let bg_colorref = rgb_to_colorref(bg_rgb);

        unsafe {
            let Some(font) = create_ui_font(font_px, false) else {
                return;
            };
            let bg_brush = CreateSolidBrush(COLORREF(bg_colorref));
            let instance = GetModuleHandleW(None).unwrap_or_default();
            let style = windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | ES_MULTILINE_STYLE
                    | ES_AUTOVSCROLL_STYLE
                    | ES_AUTOHSCROLL_STYLE
                    | ES_WANTRETURN_STYLE,
            );
            let Ok(edit_hwnd) = CreateWindowExW(
                Default::default(),
                w!("EDIT"),
                w!(""),
                style,
                x,
                y,
                init_w,
                init_h,
                Some(parent),
                None,
                Some(instance.into()),
                None,
            ) else {
                let _ = DeleteObject(HGDIOBJ(bg_brush.0));
                let _ = DeleteObject(HGDIOBJ(font.0));
                return;
            };

            self.edit_hwnd.set(edit_hwnd.0 as isize);
            self.edit_text_colorref.set(text_colorref);
            self.edit_bg_colorref.set(bg_colorref);
            self.edit_bg_brush.set(bg_brush.0 as isize);
            self.ime_composing.set(false);

            let prev_proc = SetWindowLongPtrW(
                edit_hwnd,
                GWLP_WNDPROC,
                edit_subclass_proc as *const () as usize as isize,
            );
            self.edit_prev_proc.set(prev_proc);
            SetWindowLongPtrW(edit_hwnd, GWLP_USERDATA, self as *const Overlay as isize);

            SendMessageW(
                edit_hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );

            if let Ok(mut st) = self.state.try_borrow_mut() {
                st.text_box = Some(TextBoxState {
                    hwnd: edit_hwnd,
                    font,
                    bg_brush,
                    text_colorref,
                    bg_colorref,
                    x,
                    y,
                    w: init_w,
                    h: init_h,
                    max_w,
                    max_h,
                    font_px,
                    color,
                    prev_proc,
                });
            }
            let _ = SetFocus(Some(edit_hwnd));
        }
        self.render_full(parent);
    }

    /// 销毁当前子输入框；若 `commit == true` 且非空，则提交为一条文字标注。
    fn destroy_text_box(&self, commit: bool) -> bool {
        let taken = self
            .state
            .try_borrow_mut()
            .ok()
            .and_then(|mut st| st.text_box.take());
        let Some(tb) = taken else {
            return false;
        };

        let text = if commit {
            unsafe { read_window_text(tb.hwnd) }
        } else {
            String::new()
        };

        self.edit_hwnd.set(0);
        self.edit_prev_proc.set(0);
        self.edit_bg_brush.set(0);
        self.ime_composing.set(false);

        unsafe {
            SetWindowLongPtrW(tb.hwnd, GWLP_USERDATA, 0);
            if tb.prev_proc != 0 {
                SetWindowLongPtrW(tb.hwnd, GWLP_WNDPROC, tb.prev_proc);
            }
            let _ = DestroyWindow(tb.hwnd);
            let _ = DeleteObject(HGDIOBJ(tb.font.0));
            let _ = DeleteObject(HGDIOBJ(tb.bg_brush.0));
        }

        if commit && !text.trim().is_empty() {
            if let Ok(mut st) = self.state.try_borrow_mut() {
                st.canvas.push(Annotation::Text {
                    x: tb.x,
                    y: tb.y,
                    max_w: tb.w.max(tb.max_w),
                    text,
                    color: tb.color,
                    font_px: tb.font_px,
                });
            }
            self.rebuild_committed();
        }
        true
    }

    /// 根据输入内容动态撑开文字输入框尺寸。
    fn resize_text_box_to_content(&self, parent: HWND) {
        let resize_info = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            let Some(ref mut tb) = st.text_box else {
                return;
            };
            let text = unsafe { read_window_text(tb.hwnd) };
            let sample = if text.is_empty() { "W" } else { text.as_str() };
            let (measured_w, measured_h) = unsafe {
                let old = SelectObject(self.back_dc, HGDIOBJ(tb.font.0));
                let mut wide = to_wide(sample);
                let mut rc = RECT {
                    left: 0,
                    top: 0,
                    right: tb.max_w,
                    bottom: 0,
                };
                DrawTextW(
                    self.back_dc,
                    &mut wide,
                    &mut rc,
                    DT_CALCRECT | DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX,
                );
                SelectObject(self.back_dc, old);
                (rc.right - rc.left, rc.bottom - rc.top)
            };
            let min_w = (tb.font_px * 5).max(100);
            let min_h = (tb.font_px as f32 * 1.45).round() as i32;
            let new_w = (measured_w + tb.font_px + 12).clamp(min_w.min(tb.max_w), tb.max_w);
            let extra_line = if text.ends_with('\n') { tb.font_px } else { 0 };
            let new_h = (measured_h + extra_line + 12).clamp(min_h.min(tb.max_h), tb.max_h);
            if new_w == tb.w && new_h == tb.h {
                return;
            }
            tb.w = new_w;
            tb.h = new_h;
            (tb.hwnd, tb.x, tb.y, tb.w, tb.h)
        };
        unsafe {
            let _ = MoveWindow(
                resize_info.0,
                resize_info.1,
                resize_info.2,
                resize_info.3,
                resize_info.4,
                true,
            );
        }
        self.render_full(parent);
    }

    /// 切换文字颜色或字号时，实时同步到打开中的文本框。
    fn sync_open_text_box_style(&self, parent: HWND) {
        let updated = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            let color = PALETTE[st.color_idx];
            let size_idx = st.size_idx;
            let sel = st.selection;
            let Some(ref mut tb) = st.text_box else {
                return;
            };
            let scale = sel
                .map(|s| self.current_scale(s))
                .unwrap_or(1.0);
            let font_px = (FONT_PRESETS[size_idx] as f32 * scale).round().max(14.0) as i32;
            let is_light_text = color[0] > 210 && color[1] > 210 && color[2] > 210;
            let bg_rgb = if is_light_text { [28u8, 30, 38] } else { [250u8, 250, 252] };
            let text_cr = rgb_to_colorref(color);
            let bg_cr = rgb_to_colorref(bg_rgb);

            unsafe {
                let new_brush = CreateSolidBrush(COLORREF(bg_cr));
                let old_brush = tb.bg_brush;
                tb.bg_brush = new_brush;
                tb.color = color;
                tb.text_colorref = text_cr;
                tb.bg_colorref = bg_cr;
                self.edit_text_colorref.set(text_cr);
                self.edit_bg_colorref.set(bg_cr);
                self.edit_bg_brush.set(new_brush.0 as isize);
                let _ = DeleteObject(HGDIOBJ(old_brush.0));

                if font_px != tb.font_px {
                    if let Some(new_font) = create_ui_font(font_px, false) {
                        let old_font = tb.font;
                        tb.font = new_font;
                        tb.font_px = font_px;
                        SendMessageW(
                            tb.hwnd,
                            WM_SETFONT,
                            Some(WPARAM(new_font.0 as usize)),
                            Some(LPARAM(1)),
                        );
                        let _ = DeleteObject(HGDIOBJ(old_font.0));
                    }
                }
                let _ = InvalidateRect(Some(tb.hwnd), None, true);
            }
            true
        };
        if updated {
            self.resize_text_box_to_content(parent);
            let raw_edit = self.edit_hwnd.get();
            if raw_edit != 0 {
                unsafe {
                    let _ = SetFocus(Some(HWND(raw_edit as *mut core::ffi::c_void)));
                }
            }
        }
    }

    fn undo(&self, hwnd: HWND) {
        if self.destroy_text_box(false) {
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
            self.render_full(hwnd);
            return;
        }
        let changed = self
            .state
            .try_borrow_mut()
            .map(|mut st| st.canvas.undo())
            .unwrap_or(false);
        if changed {
            self.rebuild_committed();
            self.render_full(hwnd);
        }
    }

    fn redo(&self, hwnd: HWND) {
        let changed = self
            .state
            .try_borrow_mut()
            .map(|mut st| st.canvas.redo())
            .unwrap_or(false);
        if changed {
            self.rebuild_committed();
            self.render_full(hwnd);
        }
    }

    fn confirm(&self) {
        self.destroy_text_box(true);
        self.rebuild_committed();
        if let Ok(mut st) = self.state.try_borrow_mut() {
            if let Some(sel) = st.selection {
                if sel.w >= MIN_EDGE && sel.h >= MIN_EDGE {
                    let mut bgra = Vec::with_capacity((sel.w as usize) * (sel.h as usize) * 4);
                    for &px in &st.committed_sel {
                        let [b, g, r, _] = px.to_le_bytes();
                        bgra.extend_from_slice(&[b, g, r, 255]);
                    }
                    st.result = Some(CapturedImage {
                        width: sel.w as u32,
                        height: sel.h as u32,
                        bgra,
                    });
                }
            }
        }
        unsafe {
            PostQuitMessage(0);
        }
    }

    fn cancel(&self) {
        self.destroy_text_box(false);
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.result = None;
        }
        unsafe {
            PostQuitMessage(0);
        }
    }

    fn handle_toolbar_action(&self, hwnd: HWND, action: ToolbarAction) {
        match action {
            ToolbarAction::Tool(tool) => {
                if self.destroy_text_box(true) {
                    unsafe {
                        let _ = SetFocus(Some(hwnd));
                    }
                }
                if let Ok(mut st) = self.state.try_borrow_mut() {
                    st.tool = if st.tool == tool { Tool::Select } else { tool };
                }
                self.render_full(hwnd);
            }
            ToolbarAction::StrokeSize(idx) => {
                if let Ok(mut st) = self.state.try_borrow_mut() {
                    st.size_idx = idx.min(STROKE_PRESETS.len() - 1);
                }
                self.sync_open_text_box_style(hwnd);
                self.render_full(hwnd);
            }
            ToolbarAction::Color(idx) => {
                if let Ok(mut st) = self.state.try_borrow_mut() {
                    st.color_idx = idx.min(PALETTE.len() - 1);
                }
                self.sync_open_text_box_style(hwnd);
                self.render_full(hwnd);
            }
            ToolbarAction::Undo => self.undo(hwnd),
            ToolbarAction::Redo => self.redo(hwnd),
            ToolbarAction::Cancel => self.cancel(),
            ToolbarAction::Confirm => self.confirm(),
        }
    }

    fn update_cursor(&self, px: i32, py: i32) {
        let cursor_id = {
            let Ok(st) = self.state.try_borrow() else {
                return;
            };
            match st.phase {
                Phase::Idle | Phase::Selecting { .. } => IDC_CROSS,
                Phase::Editing => {
                    if let Some(ref tb) = st.toolbar {
                        if tb.hit(px, py).is_some() {
                            IDC_HAND
                        } else if tb.hit_bar(px, py) {
                            IDC_ARROW
                        } else if let Some(sel) = st.selection {
                            let scale = self.current_scale(sel);
                            if st.tool == Tool::Select {
                                match capture_draw::hit_handle(sel, px, py, scale, true) {
                                    Some(DragHandle::NW | DragHandle::SE) => IDC_SIZENWSE,
                                    Some(DragHandle::NE | DragHandle::SW) => IDC_SIZENESW,
                                    Some(DragHandle::N | DragHandle::S) => IDC_SIZENS,
                                    Some(DragHandle::E | DragHandle::W) => IDC_SIZEWE,
                                    Some(DragHandle::Move) => IDC_SIZEALL,
                                    None => IDC_ARROW,
                                }
                            } else if sel.contains(px, py) {
                                if st.tool == Tool::Text {
                                    IDC_IBEAM
                                } else {
                                    IDC_CROSS
                                }
                            } else {
                                IDC_ARROW
                            }
                        } else {
                            IDC_CROSS
                        }
                    } else {
                        IDC_CROSS
                    }
                }
            }
        };
        unsafe {
            let _ = SetCursor(Some(LoadCursorW(None, cursor_id).unwrap_or_default()));
        }
    }
}

unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Overlay;
    if raw.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let overlay = &*raw;
    let prev = overlay.edit_prev_proc.get();

    if msg == WM_IME_STARTCOMPOSITION {
        overlay.ime_composing.set(true);
    } else if msg == WM_IME_ENDCOMPOSITION {
        overlay.ime_composing.set(false);
    } else if msg == WM_KEYDOWN {
        if wparam.0 == VK_PROCESSKEY.0 as usize {
            overlay.ime_composing.set(true);
        } else if !overlay.ime_composing.get() {
            if wparam.0 == VK_ESCAPE.0 as usize {
                if let Ok(parent) = windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd) {
                    let _ = PostMessageW(Some(parent), WM_APP_TEXT_CANCEL, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            if wparam.0 == VK_RETURN.0 as usize {
                let shift_down = GetAsyncKeyState(VK_SHIFT.0 as i32) < 0;
                if !shift_down {
                    if let Ok(parent) = windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd) {
                        let _ =
                            PostMessageW(Some(parent), WM_APP_TEXT_COMMIT, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                }
            }
        }
    } else if msg == WM_CHAR && !overlay.ime_composing.get() {
        let ch = wparam.0 as u32;
        if ch == 0x1B || (ch == 0x0D && GetAsyncKeyState(VK_SHIFT.0 as i32) >= 0) {
            return LRESULT(0);
        }
    }

    if prev != 0 {
        let proc: WNDPROC = std::mem::transmute(prev);
        CallWindowProcW(proc, hwnd, msg, wparam, lparam)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Overlay;
    if raw.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let overlay = &*raw;

    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let x = ps.rcPaint.left;
            let y = ps.rcPaint.top;
            let w = ps.rcPaint.right - ps.rcPaint.left;
            let h = ps.rcPaint.bottom - ps.rcPaint.top;
            if w > 0 && h > 0 {
                let _ = BitBlt(hdc, x, y, w, h, Some(overlay.back_dc), x, y, SRCCOPY);
            }
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_CTLCOLOREDIT => {
            let brush = overlay.edit_bg_brush.get();
            if brush != 0 {
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                SetTextColor(hdc, COLORREF(overlay.edit_text_colorref.get()));
                SetBkColor(hdc, COLORREF(overlay.edit_bg_colorref.get()));
                return LRESULT(brush);
            }
        }
        WM_COMMAND => {
            let notify = (wparam.0 >> 16) as u32;
            if notify == EN_CHANGE_CODE && lparam.0 == overlay.edit_hwnd.get() {
                overlay.resize_text_box_to_content(hwnd);
                return LRESULT(0);
            }
        }
        WM_APP_TEXT_CANCEL => {
            overlay.destroy_text_box(false);
            let _ = SetFocus(Some(hwnd));
            overlay.render_full(hwnd);
            return LRESULT(0);
        }
        WM_APP_TEXT_COMMIT => {
            overlay.destroy_text_box(true);
            let _ = SetFocus(Some(hwnd));
            overlay.render_full(hwnd);
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            if wparam.0 as isize != 0 && wparam.0 as isize == overlay.edit_hwnd.get() {
                let _ = SetCursor(Some(LoadCursorW(None, IDC_IBEAM).unwrap_or_default()));
                return LRESULT(1);
            }
            let mut pt = windows::Win32::Foundation::POINT::default();
            if windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok() {
                let origin_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let origin_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
                overlay.update_cursor(pt.x - origin_x, pt.y - origin_y);
                return LRESULT(1);
            }
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                if overlay.destroy_text_box(false) {
                    let _ = SetFocus(Some(hwnd));
                    overlay.render_full(hwnd);
                    return LRESULT(0);
                }
                let cancelled_op = overlay
                    .state
                    .try_borrow_mut()
                    .map(|mut st| {
                        if matches!(st.active_op, ActiveOp::Drawing(_)) {
                            st.active_op = ActiveOp::None;
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if cancelled_op {
                    let _ = ReleaseCapture();
                    overlay.render_full(hwnd);
                    return LRESULT(0);
                }
                overlay.cancel();
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 {
                let in_edit = overlay
                    .state
                    .try_borrow()
                    .is_ok_and(|st| st.phase == Phase::Editing);
                if in_edit {
                    overlay.confirm();
                    return LRESULT(0);
                }
            }
            let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
            if ctrl && vk == b'Z' as u16 {
                let shift = GetAsyncKeyState(VK_SHIFT.0 as i32) < 0;
                if shift {
                    overlay.redo(hwnd);
                } else {
                    overlay.undo(hwnd);
                }
                return LRESULT(0);
            }
            if ctrl && vk == b'Y' as u16 {
                overlay.redo(hwnd);
                return LRESULT(0);
            }
        }
        WM_RBUTTONDOWN => {
            if overlay.destroy_text_box(false) {
                let _ = SetFocus(Some(hwnd));
                overlay.render_full(hwnd);
                return LRESULT(0);
            }
            let cancelled_op = overlay
                .state
                .try_borrow_mut()
                .map(|mut st| {
                    if matches!(st.active_op, ActiveOp::Drawing(_)) {
                        st.active_op = ActiveOp::None;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if cancelled_op {
                let _ = ReleaseCapture();
                overlay.render_full(hwnd);
                return LRESULT(0);
            }
            overlay.cancel();
            return LRESULT(0);
        }
        WM_LBUTTONDBLCLK => {
            let (px, py) = client_point(lparam);
            let should_confirm = overlay.state.try_borrow().is_ok_and(|st| {
                st.phase == Phase::Editing
                    && st.tool == Tool::Select
                    && st.text_box.is_none()
                    && !st.toolbar.as_ref().is_some_and(|tb| tb.hit_bar(px, py))
                    && st.selection.is_some_and(|sel| sel.contains(px, py))
            });
            if should_confirm {
                overlay.confirm();
                return LRESULT(0);
            }
        }
        WM_LBUTTONDOWN => {
            let (px, py) = client_point(lparam);
            let phase = overlay
                .state
                .try_borrow()
                .map(|st| st.phase)
                .unwrap_or(Phase::Idle);

            if phase == Phase::Idle {
                if let Ok(mut st) = overlay.state.try_borrow_mut() {
                    st.phase = Phase::Selecting {
                        anchor: (px, py),
                        cursor: (px, py),
                    };
                }
                let _ = SetCapture(hwnd);
                overlay.render_full(hwnd);
                return LRESULT(0);
            }

            if phase == Phase::Editing {
                let toolbar_hit = overlay
                    .state
                    .try_borrow()
                    .ok()
                    .and_then(|st| st.toolbar.as_ref().and_then(|tb| tb.hit(px, py)));
                if let Some(action) = toolbar_hit {
                    overlay.handle_toolbar_action(hwnd, action);
                    return LRESULT(0);
                }
                let on_bar = overlay
                    .state
                    .try_borrow()
                    .ok()
                    .is_some_and(|st| st.toolbar.as_ref().is_some_and(|tb| tb.hit_bar(px, py)));
                if on_bar {
                    return LRESULT(0);
                }

                // 若当前打开着文字框，点在外部先提交文字。
                let had_text_box = overlay.destroy_text_box(true);
                if had_text_box {
                    let _ = SetFocus(Some(hwnd));
                    overlay.render_full(hwnd);
                    // 如果仍处于文字工具且点在选区内，紧接着在新位置再开一个文本框；否则只提交。
                    let reopen_text = overlay.state.try_borrow().is_ok_and(|st| {
                        st.tool == Tool::Text
                            && st.selection.is_some_and(|sel| sel.contains(px, py))
                    });
                    if reopen_text {
                        overlay.open_text_box(hwnd, px, py);
                    }
                    return LRESULT(0);
                }

                let (tool, sel, color, size_idx) = {
                    let Ok(st) = overlay.state.try_borrow() else {
                        return LRESULT(0);
                    };
                    (st.tool, st.selection, PALETTE[st.color_idx], st.size_idx)
                };
                let Some(sel) = sel else {
                    return LRESULT(0);
                };
                let scale = overlay.current_scale(sel);

                if tool == Tool::Select {
                    if let Some(handle) = capture_draw::hit_handle(sel, px, py, scale, true) {
                        if let Ok(mut st) = overlay.state.try_borrow_mut() {
                            st.active_op = ActiveOp::Adjusting {
                                handle,
                                orig: sel,
                                start: (px, py),
                            };
                        }
                        let _ = SetCapture(hwnd);
                    }
                    return LRESULT(0);
                }

                if !sel.contains(px, py) {
                    return LRESULT(0);
                }

                if tool == Tool::Text {
                    overlay.open_text_box(hwnd, px, py);
                    return LRESULT(0);
                }

                let stroke = (STROKE_PRESETS[size_idx] as f32 * scale).round().max(1.0) as i32;
                let block = (MOSAIC_BLOCK_PRESETS[size_idx] as f32 * scale).round().max(4.0) as i32;
                let mosaic_r = (block as f32 * 1.45).round() as i32;
                let live = match tool {
                    Tool::Brush => Annotation::Brush {
                        points: vec![(px, py)],
                        color,
                        width: stroke,
                    },
                    Tool::Highlighter => Annotation::Highlighter {
                        points: vec![(px, py)],
                        color,
                        width: stroke,
                    },
                    Tool::Rect => Annotation::Rect {
                        x0: px,
                        y0: py,
                        x1: px,
                        y1: py,
                        color,
                        width: stroke,
                    },
                    Tool::Ellipse => Annotation::Ellipse {
                        x0: px,
                        y0: py,
                        x1: px,
                        y1: py,
                        color,
                        width: stroke,
                    },
                    Tool::Arrow => Annotation::Arrow {
                        x0: px,
                        y0: py,
                        x1: px,
                        y1: py,
                        color,
                        width: stroke,
                    },
                    Tool::Mosaic => Annotation::Mosaic {
                        points: vec![(px, py)],
                        radius: mosaic_r,
                        block,
                    },
                    Tool::Select | Tool::Text => return LRESULT(0),
                };
                if let Ok(mut st) = overlay.state.try_borrow_mut() {
                    st.active_op = ActiveOp::Drawing(live);
                }
                let _ = SetCapture(hwnd);
                overlay.render_live_stroke(hwnd);
                return LRESULT(0);
            }
        }
        WM_MOUSEMOVE => {
            let (px, py) = client_point(lparam);
            enum MoveAction {
                None,
                FullRender,
                LiveStroke,
            }
            let action = if let Ok(mut st) = overlay.state.try_borrow_mut() {
                match st.phase {
                    Phase::Selecting { anchor, .. } => {
                        st.phase = Phase::Selecting {
                            anchor,
                            cursor: (px, py),
                        };
                        MoveAction::FullRender
                    }
                    Phase::Editing => {
                        let current_sel = st.selection;
                        let mut updated_sel = None;
                        let op_result = match st.active_op {
                            ActiveOp::Adjusting {
                                handle,
                                orig,
                                start,
                            } => {
                                updated_sel = Some(capture_draw::apply_handle_drag(
                                    orig,
                                    handle,
                                    px - start.0,
                                    py - start.1,
                                    overlay.width,
                                    overlay.height,
                                ));
                                Some(MoveAction::FullRender)
                            }
                            ActiveOp::Drawing(ref mut ann) => {
                                if let Some(sel) = current_sel {
                                    let cx = px.clamp(sel.x, (sel.right() - 1).max(sel.x));
                                    let cy = py.clamp(sel.y, (sel.bottom() - 1).max(sel.y));
                                    match ann {
                                        Annotation::Brush { points, .. }
                                        | Annotation::Highlighter { points, .. }
                                        | Annotation::Mosaic { points, .. } => {
                                            if points.last() != Some(&(cx, cy)) {
                                                points.push((cx, cy));
                                            }
                                        }
                                        Annotation::Rect { x1, y1, .. }
                                        | Annotation::Ellipse { x1, y1, .. }
                                        | Annotation::Arrow { x1, y1, .. } => {
                                            *x1 = cx;
                                            *y1 = cy;
                                        }
                                        Annotation::Text { .. } => {}
                                    }
                                }
                                Some(MoveAction::LiveStroke)
                            }
                            ActiveOp::None => None,
                        };
                        if let Some(next_sel) = updated_sel {
                            st.selection = Some(next_sel);
                        }
                        if let Some(act) = op_result {
                            act
                        } else {
                            let new_hover = st.toolbar.as_ref().and_then(|tb| tb.hit(px, py));
                            if new_hover != st.hovered {
                                st.hovered = new_hover;
                                MoveAction::FullRender
                            } else {
                                MoveAction::None
                            }
                        }
                    }
                    Phase::Idle => MoveAction::None,
                }
            } else {
                MoveAction::None
            };

            match action {
                MoveAction::FullRender => {
                    let adjusting = overlay
                        .state
                        .try_borrow()
                        .is_ok_and(|st| matches!(st.active_op, ActiveOp::Adjusting { .. }));
                    if adjusting {
                        overlay.rebuild_committed();
                    }
                    overlay.render_full(hwnd);
                }
                MoveAction::LiveStroke => overlay.render_live_stroke(hwnd),
                MoveAction::None => {}
            }
            overlay.update_cursor(px, py);
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let (px, py) = client_point(lparam);
            enum UpAction {
                None,
                RebuildAndRender,
                FullRender,
            }
            let up_action = if let Ok(mut st) = overlay.state.try_borrow_mut() {
                match st.phase {
                    Phase::Selecting { anchor, .. } => {
                        let valid = RectI::from_points(anchor, (px, py))
                            .and_then(|r| r.clamp_to_bounds(overlay.width, overlay.height));
                        if let Some(sel) = valid {
                            st.selection = Some(sel);
                            st.phase = Phase::Editing;
                            UpAction::RebuildAndRender
                        } else {
                            st.phase = Phase::Idle;
                            UpAction::FullRender
                        }
                    }
                    Phase::Editing => {
                        let op = std::mem::replace(&mut st.active_op, ActiveOp::None);
                        match op {
                            ActiveOp::Adjusting { .. } => UpAction::RebuildAndRender,
                            ActiveOp::Drawing(ann) => {
                                let keep = match &ann {
                                    Annotation::Rect { x0, y0, x1, y1, .. }
                                    | Annotation::Ellipse { x0, y0, x1, y1, .. }
                                    | Annotation::Arrow { x0, y0, x1, y1, .. } => {
                                        (x1 - x0).abs() >= 3 || (y1 - y0).abs() >= 3
                                    }
                                    Annotation::Brush { points, .. }
                                    | Annotation::Highlighter { points, .. }
                                    | Annotation::Mosaic { points, .. } => !points.is_empty(),
                                    Annotation::Text { .. } => false,
                                };
                                if keep {
                                    st.canvas.push(ann);
                                }
                                UpAction::RebuildAndRender
                            }
                            ActiveOp::None => UpAction::None,
                        }
                    }
                    Phase::Idle => UpAction::None,
                }
            } else {
                UpAction::None
            };

            let _ = ReleaseCapture();
            match up_action {
                UpAction::RebuildAndRender => {
                    overlay.rebuild_committed();
                    overlay.render_full(hwnd);
                }
                UpAction::FullRender => overlay.render_full(hwnd),
                UpAction::None => {}
            }
            return LRESULT(0);
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            let needs_render = overlay
                .state
                .try_borrow_mut()
                .map(|mut st| {
                    if matches!(st.phase, Phase::Selecting { .. }) {
                        st.phase = Phase::Idle;
                        true
                    } else if !matches!(st.active_op, ActiveOp::None) {
                        st.active_op = ActiveOp::None;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if needs_render {
                overlay.rebuild_committed();
                overlay.render_full(hwnd);
                return LRESULT(0);
            }
        }
        _ => {}
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn client_point(lparam: LPARAM) -> (i32, i32) {
    let value = lparam.0 as u32;
    (value as i16 as i32, (value >> 16) as i16 as i32)
}

fn rgb_to_colorref(rgb: [u8; 3]) -> u32 {
    u32::from(rgb[0]) | (u32::from(rgb[1]) << 8) | (u32::from(rgb[2]) << 16)
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn read_window_text(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = GetWindowTextW(hwnd, &mut buf);
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize]).replace("\r\n", "\n")
}

unsafe fn create_ui_font(pixel_height: i32, semibold: bool) -> Option<HFONT> {
    let face = to_wide_null("Microsoft YaHei UI");
    let weight = if semibold { FW_SEMIBOLD.0 } else { FW_NORMAL.0 } as i32;
    let font = CreateFontW(
        -pixel_height.max(10),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR(face.as_ptr()),
    );
    if font.is_invalid() {
        None
    } else {
        Some(font)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_gdi_text(
    dc: HDC,
    clip: RectI,
    x: i32,
    y: i32,
    max_w: i32,
    text: &str,
    color: [u8; 3],
    font_px: i32,
) {
    if text.is_empty() {
        return;
    }
    let Some(font) = create_ui_font(font_px, false) else {
        return;
    };
    let rgn = CreateRectRgn(clip.x, clip.y, clip.right(), clip.bottom());
    let _ = SelectClipRgn(dc, Some(rgn));
    let old_font = SelectObject(dc, HGDIOBJ(font.0));
    let _ = SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(rgb_to_colorref(color)));
    let mut wide = to_wide(text);
    let mut rc = RECT {
        left: x,
        top: y,
        right: (x + max_w.max(40)).min(clip.right()),
        bottom: clip.bottom(),
    };
    DrawTextW(
        dc,
        &mut wide,
        &mut rc,
        DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX,
    );
    SelectObject(dc, old_font);
    let _ = SelectClipRgn(dc, None);
    let _ = DeleteObject(HGDIOBJ(rgn.0));
    let _ = DeleteObject(HGDIOBJ(font.0));
}

unsafe fn draw_badge_text(dc: HDC, badge: RectI, text: &str, scale: f32) {
    let font_px = (12.0 * scale.clamp(1.0, 2.5)).round().max(11.0) as i32;
    let Some(font) = create_ui_font(font_px, true) else {
        return;
    };
    let old = SelectObject(dc, HGDIOBJ(font.0));
    let _ = SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(0x00F4F6FA));
    let mut wide = to_wide(text);
    let mut rc = RECT {
        left: badge.x,
        top: badge.y,
        right: badge.right(),
        bottom: badge.bottom(),
    };
    DrawTextW(
        dc,
        &mut wide,
        &mut rc,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(font.0));
}

fn take_foreground(hwnd: HWND) {
    unsafe {
        let foreground = GetForegroundWindow();
        let their_thread = GetWindowThreadProcessId(foreground, None);
        let our_thread = GetCurrentThreadId();
        if their_thread != 0 && their_thread != our_thread {
            let _ = windows::Win32::System::Threading::AttachThreadInput(
                their_thread,
                our_thread,
                true,
            );
            let _ = SetForegroundWindow(hwnd);
            let _ = windows::Win32::System::Threading::AttachThreadInput(
                their_thread,
                our_thread,
                false,
            );
        } else {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

fn dib_header(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

unsafe fn capture_virtual_screen(
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
) -> Result<Vec<u32>, String> {
    let screen = GetDC(None);
    if screen.is_invalid() {
        return Err("无法读取屏幕".into());
    }
    let mem = CreateCompatibleDC(Some(screen));
    if mem.is_invalid() {
        ReleaseDC(None, screen);
        return Err("无法准备截图".into());
    }
    let bitmap = CreateCompatibleBitmap(screen, width, height);
    if bitmap.is_invalid() {
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        return Err("无法创建截图位图".into());
    }
    let previous = SelectObject(mem, HGDIOBJ(bitmap.0));
    let copied = BitBlt(
        mem,
        0,
        0,
        width,
        height,
        Some(screen),
        origin_x,
        origin_y,
        SRCCOPY,
    );
    if copied.is_err() {
        SelectObject(mem, previous);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        return Err("无法复制屏幕".into());
    }

    let mut header = dib_header(width, height);
    let mut pixels = vec![0u32; (width as usize) * (height as usize)];
    let lines = GetDIBits(
        mem,
        bitmap,
        0,
        height as u32,
        Some(pixels.as_mut_ptr() as *mut _),
        &mut header,
        DIB_RGB_COLORS,
    );
    SelectObject(mem, previous);
    let _ = DeleteObject(HGDIOBJ(bitmap.0));
    let _ = DeleteDC(mem);
    ReleaseDC(None, screen);
    if lines == 0 {
        return Err("读不到截图像素".into());
    }
    for px in &mut pixels {
        *px |= 0xFF00_0000;
    }
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::{after_capture, AfterCapture};

    #[test]
    fn blur_hide_only_changes_how_an_open_panel_returns() {
        assert_eq!(after_capture(true, true), AfterCapture::Summon);
        assert_eq!(after_capture(true, false), AfterCapture::RevealInPlace);
        assert_eq!(after_capture(false, true), AfterCapture::StayHidden);
        assert_eq!(after_capture(false, false), AfterCapture::StayHidden);
    }
}
