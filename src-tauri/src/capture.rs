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
    CreateRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, GdiFlush, GetDC,
    GetDIBits, InvalidateRect, ReleaseDC, SelectClipRgn, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, UpdateWindow, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER,
    DT_EDITCONTROL, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DT_VCENTER, DT_WORDBREAK,
    FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE, VK_RETURN,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, LoadCursorW,
    MoveWindow, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW, SendMessageW,
    SetCursor, SetWindowLongPtrW, ShowWindow, TranslateMessage, CS_DBLCLKS, GWLP_USERDATA,
    GWLP_WNDPROC, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS,
    IDC_SIZENWSE, IDC_SIZEWE, MSG, PM_NOREMOVE, PM_REMOVE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOW, WM_APP, WM_CANCELMODE,
    WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND,
    WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WM_SETFONT, WNDCLASSW,
    WNDPROC, WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::capture_draw::{
    self, Annotation, CanvasState, DragHandle, MonitorBox, RectI, Tool, ToolbarAction,
    ToolbarLayout, FONT_PRESETS, MAX_PIXELS, MIN_EDGE, MOSAIC_BLOCK_PRESETS, PALETTE,
    STROKE_PRESETS,
};
use crate::clipboard;
use crate::images;
use crate::panel;
use crate::paste;
use crate::watcher;

const WM_APP_TEXT_CANCEL: u32 = WM_APP + 1;
const WM_APP_TEXT_COMMIT: u32 = WM_APP + 2;

const EN_CHANGE_CODE: u32 = 0x0300;
const ES_MULTILINE_STYLE: u32 = 0x0004;
const ES_AUTOVSCROLL_STYLE: u32 = 0x0040;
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

#[derive(Clone, Copy)]
struct SelectFrameState {
    sel: RectI,
    border_outer: RectI,
    badge_dirty: RectI,
}

#[derive(Clone, Copy)]
struct AdjustFrameState {
    sel_outer: RectI,
    main_bar: RectI,
    sub_bar: Option<RectI>,
    size_badge: RectI,
    tooltip: Option<RectI>,
}

impl AdjustFrameState {
    fn union_bounds(self) -> RectI {
        let mut r = self.sel_outer.union(self.main_bar).union(self.size_badge);
        if let Some(sub) = self.sub_bar {
            r = r.union(sub);
        }
        if let Some(tip) = self.tooltip {
            r = r.union(tip);
        }
        r
    }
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
    prev_select: Option<SelectFrameState>,
    prev_adjust: Option<AdjustFrameState>,
    prev_live_dirty: Option<RectI>,
    live_stroke_mask: Vec<f32>,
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
    // 缓存尺寸徽章与悬停提示字体句柄 `(font_px, HFONT)`，避免高频拖拽/悬停每帧重复 CreateFontW/DeleteObject。
    badge_font: Cell<(i32, isize)>,
    tooltip_font: Cell<(i32, isize)>,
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
    // 先释放 capture_active 再唤回面板，避免 panel::open 的截图期守卫拦截本次恢复。
    if let Some(state) = app.try_state::<std::sync::Mutex<crate::state::AppState>>() {
        if let Ok(mut guard) = state.lock() {
            guard.capture_active = false;
            if plan.on_screen {
                // 截图层关掉时还会再送一次失焦，留出时间，避免弹出层刚回来又被收起。
                guard.ignore_blur_until = crate::state::now_ms() + 800;
            }
        }
    }
    match after_capture(plan.on_screen, plan.auto_hide) {
        AfterCapture::StayHidden => {}
        AfterCapture::Summon => panel::open(app),
        AfterCapture::RevealInPlace => panel::reveal_in_place(app),
    }
}

fn encode_and_store(app: &AppHandle, captured: &CapturedImage) -> Result<(), String> {
    let png = images::encode(captured.width, captured.height, &captured.bgra)?;
    let hash = images::hash(&png);
    // 先入库再写入剪切板；直接传入已有 BGRA 避免把刚编好的 PNG 再完整解码一次。
    watcher::record_image(app, &png, &hash, None);
    if let Err(err) = clipboard::write_image_with_bgra(
        &png,
        captured.width,
        captured.height,
        &captured.bgra,
        &hash,
    ) {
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
        badge_font: Cell::new((0, 0)),
        tooltip_font: Cell::new((0, 0)),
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
            prev_select: None,
            prev_adjust: None,
            prev_live_dirty: None,
            live_stroke_mask: Vec::new(),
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
    Overlay::present_rect(hwnd, None);

    let mut message = MSG::default();
    while GetMessageW(&mut message, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&message);
        DispatchMessageW(&message);
    }

    // 退出前先销毁可能残留的子文本框与 GDI 资源。
    (*overlay_ptr).destroy_text_box(false);
    (*overlay_ptr).release_cached_fonts();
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

    fn copy_rect_from_dim(&self, rect: RectI) {
        let stride = self.width as usize;
        let x0 = rect.x.max(0) as usize;
        let x1 = rect.right().min(self.width) as usize;
        let y0 = rect.y.max(0) as usize;
        let y1 = rect.bottom().min(self.height) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.with_back_buf(|buf| {
            for y in y0..y1 {
                let start = y * stride + x0;
                let end = y * stride + x1;
                buf[start..end].copy_from_slice(&self.dim_pixels[start..end]);
            }
        });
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

    fn restore_sel_subrect(&self, sel: RectI, sub: RectI, committed: &[u32]) {
        let sw = sel.w.max(0) as usize;
        let sh = sel.h.max(0) as usize;
        if committed.len() < sw * sh {
            return;
        }
        let Some(clipped) = sub.intersect(sel) else {
            return;
        };
        let stride = self.width as usize;
        let dx0 = (clipped.x - sel.x) as usize;
        let w = clipped.w as usize;
        self.with_back_buf(|buf| {
            for y in clipped.y..clipped.bottom() {
                let dst_start = (y as usize) * stride + (clipped.x as usize);
                let src_start = ((y - sel.y) as usize) * sw + dx0;
                buf[dst_start..dst_start + w]
                    .copy_from_slice(&committed[src_start..src_start + w]);
            }
        });
    }

    /// 立即请求并同步刷新脏矩形（InvalidateRect + UpdateWindow），彻底杜绝高回报率鼠标下 WM_PAINT 饥饿。
    fn present_rect(hwnd: HWND, dirty: Option<RectI>) {
        unsafe {
            match dirty {
                Some(r) if r.w > 0 && r.h > 0 => {
                    let win_rect = RECT {
                        left: r.x,
                        top: r.y,
                        right: r.right(),
                        bottom: r.bottom(),
                    };
                    let _ = InvalidateRect(Some(hwnd), Some(&win_rect), false);
                }
                None => {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                _ => return,
            }
            let _ = UpdateWindow(hwnd);
        }
    }

    /// 框选拖拽专用：只向屏幕 BitBlt 实际变化的小边带，避免 4K 选区拖拽时整块重复上传。
    fn present_strips(&self, hwnd: HWND, strips: &[RectI]) {
        if strips.is_empty() {
            return;
        }
        let full = RectI::new(0, 0, self.width, self.height);
        unsafe {
            let hdc = GetDC(Some(hwnd));
            if !hdc.is_invalid() {
                for &raw in strips {
                    if let Some(r) = raw.intersect(full) {
                        let _ = BitBlt(
                            hdc,
                            r.x,
                            r.y,
                            r.w,
                            r.h,
                            Some(self.back_dc),
                            r.x,
                            r.y,
                            SRCCOPY,
                        );
                    }
                }
                ReleaseDC(Some(hwnd), hdc);
            } else {
                Self::present_rect(hwnd, None);
            }
        }
    }

    unsafe fn draw_badge_text_cached(&self, badge: RectI, text: &str, scale: f32) {
        let font_px = (12.0 * scale.clamp(1.0, 2.5)).round().max(11.0) as i32;
        let (cached_px, cached_raw) = self.badge_font.get();
        let font = if cached_px == font_px && cached_raw != 0 {
            HFONT(cached_raw as *mut core::ffi::c_void)
        } else {
            if cached_raw != 0 {
                let _ = DeleteObject(HGDIOBJ(cached_raw as *mut core::ffi::c_void));
                self.badge_font.set((0, 0));
            }
            let Some(new_font) = create_ui_font(font_px, true) else {
                return;
            };
            self.badge_font.set((font_px, new_font.0 as isize));
            new_font
        };
        let old = SelectObject(self.back_dc, HGDIOBJ(font.0));
        let _ = SetBkMode(self.back_dc, TRANSPARENT);
        SetTextColor(self.back_dc, COLORREF(0x00F4F6FA));
        let mut wide = to_wide(text);
        let mut rc = RECT {
            left: badge.x,
            top: badge.y,
            right: badge.right(),
            bottom: badge.bottom(),
        };
        DrawTextW(
            self.back_dc,
            &mut wide,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(self.back_dc, old);
        let _ = GdiFlush();
    }

    unsafe fn release_cached_fonts(&self) {
        for cell in [&self.badge_font, &self.tooltip_font] {
            let (_, raw) = cell.replace((0, 0));
            if raw != 0 {
                let _ = DeleteObject(HGDIOBJ(raw as *mut core::ffi::c_void));
            }
        }
    }

    fn draw_size_badge(&self, badge: RectI, sel: RectI, scale: f32) {
        let full = RectI::new(0, 0, self.width, self.height);
        self.with_back_buf(|buf| {
            capture_draw::draw_rounded_rect_fill(
                buf,
                self.width,
                self.height,
                full,
                badge,
                6.0 * scale,
                [20, 22, 28],
                0.88,
            );
            capture_draw::draw_rounded_rect_stroke(
                buf,
                self.width,
                self.height,
                full,
                badge,
                6.0 * scale,
                1.0,
                [68, 72, 88],
                0.85,
            );
        });
        unsafe {
            self.draw_badge_text_cached(badge, &format!("{} × {}", sel.w, sel.h), scale);
        }
    }

    fn render_annotations_into_back(&self, sel: RectI, items: &[Annotation]) {
        for ann in items {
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
    }

    /// 补画与选区重叠的悬浮条前，先还原其背后的干净底图与当前实时标注，
    /// 避免半透明阴影和工具栏底板在连续拖拽帧里越叠越黑。
    fn restore_toolbar_bg(&self, st: &EditorState, sel: RectI, rect: RectI) {
        let mut touched_outside = false;
        for outside in rect.subtract(sel) {
            self.copy_rect_from_dim(outside);
            touched_outside = true;
        }
        if touched_outside {
            let scale = self.current_scale(sel);
            let show_handles = st.tool == Tool::Select
                && st.text_box.is_none()
                && matches!(st.active_op, ActiveOp::None);
            self.with_back_buf(|buf| {
                capture_draw::draw_selection_chrome(
                    buf,
                    self.width,
                    self.height,
                    sel,
                    scale,
                    show_handles,
                );
            });
        }
        let Some(inside) = rect.intersect(sel) else {
            return;
        };
        match &st.active_op {
            ActiveOp::Drawing(Annotation::Brush {
                points,
                color,
                width,
            }) => {
                let style = capture_draw::StrokeStyle::Brush {
                    color: *color,
                    width: *width,
                };
                self.with_back_buf(|buf| {
                    let _ = capture_draw::restore_stroke_mask_rect(
                        buf,
                        &st.committed_sel,
                        &st.live_stroke_mask,
                        self.width,
                        self.height,
                        sel,
                        inside,
                        points,
                        style,
                    );
                });
            }
            ActiveOp::Drawing(Annotation::Highlighter {
                points,
                color,
                width,
            }) => {
                let style = capture_draw::StrokeStyle::Highlighter {
                    color: *color,
                    width: *width,
                };
                self.with_back_buf(|buf| {
                    let _ = capture_draw::restore_stroke_mask_rect(
                        buf,
                        &st.committed_sel,
                        &st.live_stroke_mask,
                        self.width,
                        self.height,
                        sel,
                        inside,
                        points,
                        style,
                    );
                });
            }
            ActiveOp::Drawing(Annotation::Mosaic {
                points,
                radius,
                block,
            }) => {
                self.with_back_buf(|buf| {
                    capture_draw::restore_mosaic_rect(
                        buf,
                        &st.committed_sel,
                        self.width,
                        self.height,
                        sel,
                        inside,
                        points,
                        *radius,
                        *block,
                    );
                });
            }
            ActiveOp::Drawing(live) => {
                self.restore_sel_subrect(sel, inside, &st.committed_sel);
                self.with_back_buf(|buf| {
                    capture_draw::render_non_text_annotation(
                        buf,
                        self.width,
                        self.height,
                        inside,
                        live,
                    );
                });
            }
            _ => {
                self.restore_sel_subrect(sel, inside, &st.committed_sel);
            }
        }
    }

    /// 仅当本次绘制的局部脏区实际碰到主工具栏、次级条或尺寸徽章（全屏选区等叠加场景）时才补画，
    /// 且按栏位分别还原背景后单次绘制，避免阴影与徽章文字反复叠画变黑。
    fn redraw_overlapping_toolbar_parts(
        &self,
        st: &EditorState,
        sel: RectI,
        dirty: RectI,
    ) -> RectI {
        let mut out = dirty;
        let Some(ref layout) = st.toolbar else {
            return out;
        };
        let bar_pad = (4.0 * layout.scale).ceil() as i32 + 2;
        let main_exp = layout.main_bar.expand(bar_pad, self.width, self.height);
        let sub_exp = layout
            .sub_bar
            .map(|r| r.expand(bar_pad, self.width, self.height));
        let badge_exp = layout.size_badge.expand(3, self.width, self.height);

        let hits_bars = main_exp.intersect(dirty).is_some()
            || sub_exp.is_some_and(|sub| sub.intersect(dirty).is_some());
        let hits_badge = badge_exp.intersect(dirty).is_some();

        if hits_bars {
            self.restore_toolbar_bg(st, sel, main_exp);
            if let Some(sub) = sub_exp {
                self.restore_toolbar_bg(st, sel, sub);
            }
            self.with_back_buf(|buf| {
                capture_draw::draw_toolbar_bars(
                    buf,
                    self.width,
                    self.height,
                    layout,
                    st.tool,
                    st.color_idx,
                    st.size_idx,
                    st.canvas.can_undo(),
                    st.canvas.can_redo(),
                    None,
                );
            });
            out = out.union(main_exp);
            if let Some(sub) = sub_exp {
                out = out.union(sub);
            }
        }
        if hits_badge {
            self.restore_toolbar_bg(st, sel, badge_exp);
            self.draw_size_badge(layout.size_badge, sel, layout.scale);
            out = out.union(badge_exp);
        }
        out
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
        self.render_annotations_into_back(sel, &st.canvas.items);
        let mut snap = std::mem::take(&mut st.committed_sel);
        self.copy_sel_to_vec(sel, &mut snap);
        st.committed_sel = snap;
    }

    /// 增量提交最新一条标注到 `committed_sel`，避免松手提交时每笔都 O(N) 重绘所有历史标注。
    fn commit_last_annotation(&self) {
        let Ok(mut st) = self.state.try_borrow_mut() else {
            return;
        };
        let Some(sel) = st.selection else {
            st.committed_sel.clear();
            return;
        };
        let expected_len = (sel.w as usize) * (sel.h as usize);
        if st.committed_sel.len() != expected_len {
            drop(st);
            self.rebuild_committed();
            return;
        }
        let Some(last) = st.canvas.items.last() else {
            return;
        };
        self.copy_vec_to_sel(sel, &st.committed_sel);
        self.render_annotations_into_back(sel, std::slice::from_ref(last));
        let mut snap = std::mem::take(&mut st.committed_sel);
        self.copy_sel_to_vec(sel, &mut snap);
        st.committed_sel = snap;
    }

    /// 整屏合成到离屏 backbuffer 并同步刷新屏幕。
    fn render_full(&self, hwnd: HWND) {
        {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            st.prev_select = None;
            st.prev_adjust = None;
            st.prev_live_dirty = None;
            st.live_stroke_mask.clear();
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
                            self.with_back_buf(|buf| {
                                capture_draw::draw_selection_chrome(
                                    buf,
                                    self.width,
                                    self.height,
                                    sel,
                                    scale,
                                    false,
                                );
                            });
                            self.draw_size_badge(layout.size_badge, sel, scale);
                            let border = (2.0 * scale).round().max(2.0) as i32;
                            st.prev_select = Some(SelectFrameState {
                                sel,
                                border_outer: sel.expand(border + 1, self.width, self.height),
                                badge_dirty: layout.size_badge.expand(2, self.width, self.height),
                            });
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
                        let tooltip_dirty = unsafe {
                            self.draw_badge_text_cached(
                                layout.size_badge,
                                &format!("{} × {}", sel.w, sel.h),
                                layout.scale,
                            );
                            if matches!(st.active_op, ActiveOp::None) {
                                st.hovered
                                    .and_then(|action| self.draw_hover_tooltip(&layout, action, sel))
                            } else {
                                None
                            }
                        };
                        let handle_pad = (10.0 * scale).ceil() as i32;
                        let bar_pad = (4.0 * layout.scale).ceil() as i32 + 2;
                        st.prev_adjust = Some(AdjustFrameState {
                            sel_outer: sel.expand(handle_pad, self.width, self.height),
                            main_bar: layout.main_bar.expand(bar_pad, self.width, self.height),
                            sub_bar: layout
                                .sub_bar
                                .map(|r| r.expand(bar_pad, self.width, self.height)),
                            size_badge: layout.size_badge.expand(3, self.width, self.height),
                            tooltip: tooltip_dirty,
                        });
                        st.toolbar = Some(layout);
                    }
                }
            }
        }
        Self::present_rect(hwnd, None);
    }

    /// 框选拖拽极速热路径：通过矩形差集仅更新新露/收缩边带、边框与尺寸标签，再同步局部 BitBlt。
    fn render_selecting_fast(&self, hwnd: HWND) {
        let dirty_strips = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            let Phase::Selecting { anchor, cursor } = st.phase else {
                return;
            };
            let next = RectI::from_points(anchor, cursor)
                .and_then(|r| r.clamp_to_bounds(self.width, self.height))
                .map(|sel| {
                    let scale = self.current_scale(sel);
                    let border = (2.0 * scale).round().max(2.0) as i32;
                    let badge = capture_draw::compute_size_badge(
                        sel,
                        &self.monitors,
                        self.width,
                        self.height,
                    );
                    let frame = SelectFrameState {
                        sel,
                        border_outer: sel.expand(border + 1, self.width, self.height),
                        badge_dirty: badge.expand(2, self.width, self.height),
                    };
                    (frame, badge, scale)
                });
            let prev = st.prev_select;
            let mut strips = Vec::with_capacity(16);

            match (prev, next) {
                (None, None) => return,
                (Some(p), None) => {
                    self.copy_rect_from_dim(p.border_outer);
                    self.copy_rect_from_dim(p.badge_dirty);
                    strips.push(p.border_outer);
                    strips.push(p.badge_dirty);
                }
                (None, Some((n, badge, scale))) => {
                    self.copy_rect_from_base(n.sel);
                    self.with_back_buf(|buf| {
                        capture_draw::draw_selection_chrome(
                            buf,
                            self.width,
                            self.height,
                            n.sel,
                            scale,
                            false,
                        );
                    });
                    self.draw_size_badge(badge, n.sel, scale);
                    strips.push(n.border_outer);
                    strips.push(n.badge_dirty);
                }
                (Some(p), Some((n, badge, scale))) => {
                    if p.sel == n.sel && p.badge_dirty == n.badge_dirty {
                        return;
                    }
                    for r in p.border_outer.subtract(n.sel) {
                        self.copy_rect_from_dim(r);
                        strips.push(r);
                    }
                    for r in p.badge_dirty.subtract(n.sel) {
                        self.copy_rect_from_dim(r);
                        strips.push(r);
                    }
                    for r in n.sel.subtract(p.sel) {
                        self.copy_rect_from_base(r);
                        strips.push(r);
                    }
                    if let Some(overlap) = p.badge_dirty.intersect(n.sel) {
                        self.copy_rect_from_base(overlap);
                        strips.push(overlap);
                    }
                    self.with_back_buf(|buf| {
                        capture_draw::draw_selection_chrome(
                            buf,
                            self.width,
                            self.height,
                            n.sel,
                            scale,
                            false,
                        );
                    });
                    for r in n.border_outer.subtract(n.sel) {
                        strips.push(r);
                    }
                    self.draw_size_badge(badge, n.sel, scale);
                    strips.push(n.badge_dirty);
                }
            }
            st.prev_select = next.map(|(n, _, _)| n);
            strips
        };
        self.present_strips(hwnd, &dirty_strips);
    }

    /// 选区移动/缩放拖拽热路径：仅恢复旧脏区并局部重绘新选区与工具栏，不在拖拽过程中反复拷贝 committed_sel。
    fn render_adjusting_fast(&self, hwnd: HWND) {
        let dirty = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            let Some(sel) = st.selection else {
                return;
            };
            let prev = st.prev_adjust.take();
            if let Some(p) = prev {
                for r in p.sel_outer.subtract(sel) {
                    self.copy_rect_from_dim(r);
                }
                self.copy_rect_from_dim(p.main_bar);
                if let Some(sub) = p.sub_bar {
                    self.copy_rect_from_dim(sub);
                }
                self.copy_rect_from_dim(p.size_badge);
                if let Some(tip) = p.tooltip {
                    self.copy_rect_from_dim(tip);
                }
            } else {
                self.with_back_buf(|buf| buf.copy_from_slice(&self.dim_pixels));
            }

            let scale = self.current_scale(sel);
            self.copy_rect_from_base(sel);
            if !st.canvas.items.is_empty() {
                self.render_annotations_into_back(sel, &st.canvas.items);
            }
            let layout = capture_draw::compute_toolbar(
                sel,
                st.tool,
                &self.monitors,
                self.width,
                self.height,
            );
            self.with_back_buf(|buf| {
                capture_draw::draw_selection_chrome(buf, self.width, self.height, sel, scale, true);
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
                    None,
                );
            });
            unsafe {
                self.draw_badge_text_cached(
                    layout.size_badge,
                    &format!("{} × {}", sel.w, sel.h),
                    layout.scale,
                );
            }
            let handle_pad = (10.0 * scale).ceil() as i32;
            let bar_pad = (4.0 * layout.scale).ceil() as i32 + 2;
            let next_adj = AdjustFrameState {
                sel_outer: sel.expand(handle_pad, self.width, self.height),
                main_bar: layout.main_bar.expand(bar_pad, self.width, self.height),
                sub_bar: layout
                    .sub_bar
                    .map(|r| r.expand(bar_pad, self.width, self.height)),
                size_badge: layout.size_badge.expand(3, self.width, self.height),
                tooltip: None,
            };
            let frame_dirty = prev.map(|p| p.union_bounds().union(next_adj.union_bounds()));
            st.toolbar = Some(layout);
            st.prev_adjust = Some(next_adj);
            frame_dirty
        };
        Self::present_rect(hwnd, dirty);
    }

    /// 画笔 / 荧光笔增量光滑曲线热路径：中点二次贝塞尔 + 选区级覆盖率蒙版单次混合，消除接头锯齿。
    fn render_live_smooth_stroke(&self, hwnd: HWND, old_len: usize) {
        let dirty = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            let Some(sel) = st.selection else {
                return;
            };
            let prev_tail = st.prev_live_dirty;
            let st_ref: &mut EditorState = &mut st;
            let (style, points): (capture_draw::StrokeStyle, &[(i32, i32)]) =
                match &st_ref.active_op {
                    ActiveOp::Drawing(Annotation::Brush {
                        points,
                        color,
                        width,
                    }) => (
                        capture_draw::StrokeStyle::Brush {
                            color: *color,
                            width: *width,
                        },
                        points.as_slice(),
                    ),
                    ActiveOp::Drawing(Annotation::Highlighter {
                        points,
                        color,
                        width,
                    }) => (
                        capture_draw::StrokeStyle::Highlighter {
                            color: *color,
                            width: *width,
                        },
                        points.as_slice(),
                    ),
                    _ => return,
                };
            let committed = &st_ref.committed_sel;
            let mask = &mut st_ref.live_stroke_mask;
            let Some((frame_dirty, next_tail)) = self.with_back_buf(|buf| {
                capture_draw::stamp_stroke_incremental(
                    buf,
                    committed,
                    mask,
                    self.width,
                    self.height,
                    sel,
                    points,
                    old_len,
                    prev_tail,
                    style,
                )
            }) else {
                return;
            };
            st_ref.prev_live_dirty = next_tail;
            frame_dirty.map(|d| self.redraw_overlapping_toolbar_parts(st_ref, sel, d))
        };
        if let Some(r) = dirty {
            Self::present_rect(hwnd, Some(r));
        }
    }

    /// 马赛克增量绘制热路径：直接从干净的 `committed_sel` 采样网格均色，绝不把叠加工具栏混进马赛克。
    fn render_live_mosaic_segments(&self, hwnd: HWND, seg_pts: &[(i32, i32)]) {
        if seg_pts.len() < 2 {
            return;
        }
        let dirty = {
            let Ok(st) = self.state.try_borrow() else {
                return;
            };
            let Some(sel) = st.selection else {
                return;
            };
            let ActiveOp::Drawing(Annotation::Mosaic { radius, block, .. }) = st.active_op else {
                return;
            };

            let mut acc_dirty: Option<RectI> = None;
            self.with_back_buf(|buf| {
                for pair in seg_pts.windows(2) {
                    if let Some(d) = capture_draw::stamp_mosaic_segment(
                        buf,
                        &st.committed_sel,
                        self.width,
                        self.height,
                        sel,
                        pair[0],
                        pair[1],
                        radius,
                        block,
                    ) {
                        acc_dirty = Some(acc_dirty.map_or(d, |a| a.union(d)));
                    }
                }
            });
            acc_dirty.map(|d| self.redraw_overlapping_toolbar_parts(&st, sel, d))
        };
        if let Some(r) = dirty {
            Self::present_rect(hwnd, Some(r));
        }
    }

    /// 悬停按钮切换局部刷新：仅重绘工具栏与旧/新 Tooltip 脏区，避免每次悬停切换都拷贝整块 4K 画面。
    fn render_hover_fast(&self, hwnd: HWND) {
        let fallback_full = self
            .state
            .try_borrow()
            .is_ok_and(|st| st.text_box.is_some() || st.toolbar.is_none());
        if fallback_full {
            self.render_full(hwnd);
            return;
        }
        let dirty = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            let Some(sel) = st.selection else {
                return;
            };
            let Some(layout) = st.toolbar.clone() else {
                return;
            };
            let bar_pad = (4.0 * layout.scale).ceil() as i32 + 2;
            let main_exp = layout.main_bar.expand(bar_pad, self.width, self.height);
            let sub_exp = layout
                .sub_bar
                .map(|r| r.expand(bar_pad, self.width, self.height));
            let old_tip = st.prev_adjust.and_then(|adj| adj.tooltip);

            let mut dirty = main_exp;
            if let Some(tip) = old_tip {
                self.restore_toolbar_bg(&st, sel, tip);
                dirty = dirty.union(tip);
            }
            self.restore_toolbar_bg(&st, sel, main_exp);
            if let Some(sub) = sub_exp {
                self.restore_toolbar_bg(&st, sel, sub);
                dirty = dirty.union(sub);
            }
            self.with_back_buf(|buf| {
                capture_draw::draw_toolbar_bars(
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
            // 若旧 Tooltip 曾盖到尺寸徽章，顺手补画尺寸徽章避免缺角。
            let badge_exp = layout.size_badge.expand(3, self.width, self.height);
            if old_tip.is_some_and(|tip| tip.intersect(badge_exp).is_some()) {
                self.restore_toolbar_bg(&st, sel, badge_exp);
                self.draw_size_badge(layout.size_badge, sel, layout.scale);
                dirty = dirty.union(badge_exp);
            }
            let new_tip = unsafe {
                st.hovered
                    .and_then(|action| self.draw_hover_tooltip(&layout, action, sel))
            };
            if let Some(tip) = new_tip {
                dirty = dirty.union(tip);
            }
            if let Some(ref mut adj) = st.prev_adjust {
                adj.tooltip = new_tip;
            }
            Some(dirty)
        };
        if let Some(r) = dirty {
            Self::present_rect(hwnd, Some(r));
        }
    }

    /// 矩形 / 椭圆 / 箭头拖拽热路径：仅恢复上一帧图形脏区，再用 O(周长) 光栅化器重绘并同步刷新。
    fn render_live_shape_fast(&self, hwnd: HWND) {
        let dirty = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return;
            };
            let Some(sel) = st.selection else {
                return;
            };
            let prev_dirty = st.prev_live_dirty;
            if let Some(old) = prev_dirty {
                self.restore_sel_subrect(sel, old, &st.committed_sel);
            }
            let new_dirty = if let ActiveOp::Drawing(ref live) = st.active_op {
                self.with_back_buf(|buf| {
                    capture_draw::render_non_text_annotation(
                        buf,
                        self.width,
                        self.height,
                        sel,
                        live,
                    );
                });
                capture_draw::annotation_dirty_rect(live, self.width, self.height)
                    .and_then(|r| r.intersect(sel))
            } else {
                None
            };
            st.prev_live_dirty = new_dirty;

            let combined = match (prev_dirty, new_dirty) {
                (Some(a), Some(b)) => Some(a.union(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            combined.map(|d| self.redraw_overlapping_toolbar_parts(&st, sel, d))
        };
        if let Some(r) = dirty {
            Self::present_rect(hwnd, Some(r));
        }
    }

    unsafe fn draw_hover_tooltip(
        &self,
        layout: &ToolbarLayout,
        action: ToolbarAction,
        sel: RectI,
    ) -> Option<RectI> {
        let btn = layout.buttons.iter().find(|b| b.action == action)?;
        let label = capture_draw::button_tooltip(action, self.is_en);
        let s = layout.scale;
        let font_px = (12.0 * s).round().max(11.0) as i32;
        let (cached_px, cached_raw) = self.tooltip_font.get();
        let font = if cached_px == font_px && cached_raw != 0 {
            HFONT(cached_raw as *mut core::ffi::c_void)
        } else {
            if cached_raw != 0 {
                let _ = DeleteObject(HGDIOBJ(cached_raw as *mut core::ffi::c_void));
                self.tooltip_font.set((0, 0));
            }
            let new_font = create_ui_font(font_px, false)?;
            self.tooltip_font.set((font_px, new_font.0 as isize));
            new_font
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
            let sub_above_main = sub.bottom() <= layout.main_bar.y;
            if sub_above_main {
                let above_sub = sub.y - gap - tip_h;
                if above_sub >= mon.y + margin {
                    above_sub
                } else {
                    (layout.main_bar.bottom() + gap)
                        .min((mon.bottom() - margin - tip_h).max(mon.y + margin))
                }
            } else {
                let below = sub.bottom() + gap;
                if below + tip_h <= mon.bottom() - margin {
                    below
                } else {
                    (layout.main_bar.y - gap - tip_h).max(mon.y + margin)
                }
            }
        } else {
            let above = layout.main_bar.y - gap - tip_h;
            let above_hits_sub = layout.sub_bar.is_some_and(|sub| {
                RectI::new(tip_x, above, tip_w, tip_h)
                    .intersect(sub)
                    .is_some()
            });
            if above >= mon.y + margin && !above_hits_sub {
                above
            } else {
                let below = layout.main_bar.bottom() + gap;
                let below_hits_sub = layout.sub_bar.is_some_and(|sub| {
                    RectI::new(tip_x, below, tip_w, tip_h)
                        .intersect(sub)
                        .is_some()
                });
                if below + tip_h <= mon.bottom() - margin && !below_hits_sub {
                    below
                } else if let Some(sub) = layout.sub_bar {
                    if sub.bottom() <= layout.main_bar.y {
                        (sub.y - gap - tip_h).max(mon.y + margin)
                    } else {
                        (sub.bottom() + gap)
                            .min((mon.bottom() - margin - tip_h).max(mon.y + margin))
                    }
                } else {
                    below.min((mon.bottom() - margin - tip_h).max(mon.y + margin))
                }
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
        let _ = GdiFlush();
        Some(tip_rect.expand(2, self.width, self.height))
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
        let (x, y, init_w, init_h, max_w, max_h) =
            clamp_text_box_rect(sel, click_x, click_y, font_px, scale);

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
            // 不设 ES_AUTOHSCROLL，让 Win32 多行 EDIT 在输入期就按宽度自动换行，与提交时 DT_WORDBREAK 保持一致。
            let style = windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | ES_MULTILINE_STYLE
                    | ES_AUTOVSCROLL_STYLE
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
            self.commit_last_annotation();
        }
        true
    }

    /// 根据输入内容动态撑开文字输入框尺寸；若实际移动或缩放了窗口并已触发刷新则返回 `true`。
    fn resize_text_box_to_content(&self, parent: HWND) -> bool {
        let resize_info = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return false;
            };
            let Some(ref mut tb) = st.text_box else {
                return false;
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
                    DT_CALCRECT | DT_LEFT | DT_TOP | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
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
                return false;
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
        true
    }

    /// 切换文字颜色或字号时，实时同步到打开中的文本框（含字号变化时重算可用高度边界）。
    fn sync_open_text_box_style(&self, parent: HWND) -> bool {
        let mut moved_box = None;
        let updated = {
            let Ok(mut st) = self.state.try_borrow_mut() else {
                return false;
            };
            let color = PALETTE[st.color_idx];
            let size_idx = st.size_idx;
            let sel = st.selection;
            let Some(ref mut tb) = st.text_box else {
                return false;
            };
            let scale = sel.map(|s| self.current_scale(s)).unwrap_or(1.0);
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
                        if let Some(s_rect) = sel {
                            let (nx, ny, _, _, nmax_w, nmax_h) =
                                clamp_text_box_rect(s_rect, tb.x, tb.y, font_px, scale);
                            if nx != tb.x || ny != tb.y {
                                tb.x = nx;
                                tb.y = ny;
                                moved_box = Some((tb.hwnd, tb.x, tb.y, tb.w, tb.h));
                            }
                            tb.max_w = nmax_w;
                            tb.max_h = nmax_h;
                        }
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
            let resized = self.resize_text_box_to_content(parent);
            if !resized {
                if let Some((h, x, y, w, bh)) = moved_box {
                    unsafe {
                        let _ = MoveWindow(h, x, y, w, bh, true);
                    }
                }
            }
            let raw_edit = self.edit_hwnd.get();
            if raw_edit != 0 {
                unsafe {
                    let _ = SetFocus(Some(HWND(raw_edit as *mut core::ffi::c_void)));
                }
            }
            return resized;
        }
        false
    }

    fn undo(&self, hwnd: HWND) {
        if self
            .state
            .try_borrow()
            .is_ok_and(|st| !matches!(st.active_op, ActiveOp::None))
        {
            return;
        }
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
        if self
            .state
            .try_borrow()
            .is_ok_and(|st| !matches!(st.active_op, ActiveOp::None))
        {
            return;
        }
        if self.destroy_text_box(false) {
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
        }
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
                if !self.sync_open_text_box_style(hwnd) {
                    self.render_full(hwnd);
                }
            }
            ToolbarAction::Color(idx) => {
                if let Ok(mut st) = self.state.try_borrow_mut() {
                    st.color_idx = idx.min(PALETTE.len() - 1);
                }
                if !self.sync_open_text_box_style(hwnd) {
                    self.render_full(hwnd);
                }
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
    } else if msg == WM_KEYDOWN && !overlay.ime_composing.get() {
        // 不在 VK_PROCESSKEY 上置位 ime_composing：中文输入法按 Shift 切中英或输标点时
        // 会发 VK_PROCESSKEY 但不会配对 WM_IME_ENDCOMPOSITION，否则会永久锁死 Enter/Esc。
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
                    let _ = PostMessageW(Some(parent), WM_APP_TEXT_COMMIT, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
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
        WM_CLOSE => {
            overlay.cancel();
            return LRESULT(0);
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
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
                            st.prev_live_dirty = None;
                            st.live_stroke_mask.clear();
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
                        st.prev_live_dirty = None;
                        st.live_stroke_mask.clear();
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
                    st.prev_select = None;
                }
                let _ = SetCapture(hwnd);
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
                    // 如果仍处于文字工具且点在选区内，紧接着在新位置再开一个文本框（open_text_box 内会刷新）；否则只提交并刷新一次。
                    let reopen_text = overlay.state.try_borrow().is_ok_and(|st| {
                        st.tool == Tool::Text
                            && st.selection.is_some_and(|sel| sel.contains(px, py))
                    });
                    if reopen_text {
                        overlay.open_text_box(hwnd, px, py);
                    } else {
                        overlay.render_full(hwnd);
                    }
                    return LRESULT(0);
                }

                let (tool, sel, color, size_idx, needs_commit, had_hover) = {
                    let Ok(st) = overlay.state.try_borrow() else {
                        return LRESULT(0);
                    };
                    let needs = st.selection.is_some_and(|s| {
                        st.committed_sel.len() != (s.w as usize) * (s.h as usize)
                    });
                    (
                        st.tool,
                        st.selection,
                        PALETTE[st.color_idx],
                        st.size_idx,
                        needs,
                        st.hovered.is_some(),
                    )
                };
                let Some(sel) = sel else {
                    return LRESULT(0);
                };
                let scale = overlay.current_scale(sel);

                if tool == Tool::Select {
                    if let Some(handle) = capture_draw::hit_handle(sel, px, py, scale, true) {
                        if let Ok(mut st) = overlay.state.try_borrow_mut() {
                            st.hovered = None;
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

                if needs_commit {
                    overlay.rebuild_committed();
                }
                // 若此前鼠标刚从悬停出 Tooltip 的按钮快速移入选区并点击，先清掉残留气泡再开始局部增量绘制。
                if had_hover {
                    if let Ok(mut st) = overlay.state.try_borrow_mut() {
                        st.hovered = None;
                    }
                    overlay.render_full(hwnd);
                }

                let stroke = (STROKE_PRESETS[size_idx] as f32 * scale).round().max(1.0) as i32;
                let block = (MOSAIC_BLOCK_PRESETS[size_idx] as f32 * scale).round().max(4.0) as i32;
                let mosaic_r = (block as f32 * 1.45).round() as i32;
                let is_smooth_stroke = matches!(tool, Tool::Brush | Tool::Highlighter);
                let is_mosaic = tool == Tool::Mosaic;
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
                    st.hovered = None;
                    st.prev_live_dirty = None;
                    if is_smooth_stroke {
                        let needed = (sel.w as usize) * (sel.h as usize);
                        st.live_stroke_mask.clear();
                        st.live_stroke_mask.resize(needed, 0.0);
                    } else {
                        st.live_stroke_mask.clear();
                    }
                    st.active_op = ActiveOp::Drawing(live);
                }
                let _ = SetCapture(hwnd);
                if is_smooth_stroke {
                    overlay.render_live_smooth_stroke(hwnd, 0);
                } else if is_mosaic {
                    overlay.render_live_mosaic_segments(hwnd, &[(px, py), (px, py)]);
                } else {
                    overlay.render_live_shape_fast(hwnd);
                }
                return LRESULT(0);
            }
        }
        WM_MOUSEMOVE => {
            let (px, py) = client_point(lparam);
            // 若队列里没有待处理的鼠标按下/松开消息，合并堆积的 WM_MOUSEMOVE，
            // 避免高回报率鼠标下滞后，同时保留画笔全部中间轨迹点。
            let mut move_pts = Vec::with_capacity(8);
            move_pts.push((px, py));
            let mut probe = MSG::default();
            if !PeekMessageW(&mut probe, Some(hwnd), WM_LBUTTONDOWN, WM_LBUTTONUP, PM_NOREMOVE)
                .as_bool()
            {
                let mut extra = MSG::default();
                for _ in 0..256 {
                    if !PeekMessageW(&mut extra, Some(hwnd), WM_MOUSEMOVE, WM_MOUSEMOVE, PM_REMOVE)
                        .as_bool()
                    {
                        break;
                    }
                    move_pts.push(client_point(extra.lParam));
                }
            }
            let (last_x, last_y) = *move_pts.last().unwrap_or(&(px, py));

            enum MoveAction {
                None,
                SelectingFast,
                AdjustingFast,
                LiveSmoothStroke(usize),
                LiveMosaic(Vec<(i32, i32)>),
                LiveShape,
                HoverFast,
            }
            let action = if let Ok(mut st) = overlay.state.try_borrow_mut() {
                match st.phase {
                    Phase::Selecting { anchor, .. } => {
                        st.phase = Phase::Selecting {
                            anchor,
                            cursor: (last_x, last_y),
                        };
                        MoveAction::SelectingFast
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
                                let next_sel = capture_draw::apply_handle_drag(
                                    orig,
                                    handle,
                                    last_x - start.0,
                                    last_y - start.1,
                                    overlay.width,
                                    overlay.height,
                                );
                                if current_sel != Some(next_sel) {
                                    updated_sel = Some(next_sel);
                                    Some(MoveAction::AdjustingFast)
                                } else {
                                    Some(MoveAction::None)
                                }
                            }
                            ActiveOp::Drawing(ref mut ann) => {
                                if let Some(sel) = current_sel {
                                    let max_x = (sel.right() - 1).max(sel.x);
                                    let max_y = (sel.bottom() - 1).max(sel.y);
                                    match ann {
                                        Annotation::Brush { points, .. }
                                        | Annotation::Highlighter { points, .. } => {
                                            let scale = overlay.current_scale(sel);
                                            let old_len = points.len();
                                            for &(mx, my) in &move_pts {
                                                let cx = mx.clamp(sel.x, max_x);
                                                let cy = my.clamp(sel.y, max_y);
                                                if points.last().is_none_or(|&prev| {
                                                    capture_draw::should_append_stroke_point(
                                                        prev,
                                                        (cx, cy),
                                                        scale,
                                                    )
                                                }) {
                                                    points.push((cx, cy));
                                                }
                                            }
                                            if points.len() > old_len {
                                                Some(MoveAction::LiveSmoothStroke(old_len))
                                            } else {
                                                Some(MoveAction::None)
                                            }
                                        }
                                        Annotation::Mosaic { points, .. } => {
                                            let mut seg_pts =
                                                Vec::with_capacity(move_pts.len() + 1);
                                            if let Some(&prev) = points.last() {
                                                seg_pts.push(prev);
                                            }
                                            for &(mx, my) in &move_pts {
                                                let cx = mx.clamp(sel.x, max_x);
                                                let cy = my.clamp(sel.y, max_y);
                                                if points.last() != Some(&(cx, cy)) {
                                                    points.push((cx, cy));
                                                    seg_pts.push((cx, cy));
                                                }
                                            }
                                            if seg_pts.len() >= 2 {
                                                Some(MoveAction::LiveMosaic(seg_pts))
                                            } else {
                                                Some(MoveAction::None)
                                            }
                                        }
                                        Annotation::Rect { x1, y1, .. }
                                        | Annotation::Ellipse { x1, y1, .. }
                                        | Annotation::Arrow { x1, y1, .. } => {
                                            let cx = last_x.clamp(sel.x, max_x);
                                            let cy = last_y.clamp(sel.y, max_y);
                                            if *x1 != cx || *y1 != cy {
                                                *x1 = cx;
                                                *y1 = cy;
                                                Some(MoveAction::LiveShape)
                                            } else {
                                                Some(MoveAction::None)
                                            }
                                        }
                                        Annotation::Text { .. } => Some(MoveAction::None),
                                    }
                                } else {
                                    Some(MoveAction::None)
                                }
                            }
                            ActiveOp::None => None,
                        };
                        if let Some(next_sel) = updated_sel {
                            st.selection = Some(next_sel);
                        }
                        if let Some(act) = op_result {
                            act
                        } else {
                            let new_hover = st.toolbar.as_ref().and_then(|tb| tb.hit(last_x, last_y));
                            if new_hover != st.hovered {
                                st.hovered = new_hover;
                                MoveAction::HoverFast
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
                MoveAction::SelectingFast => overlay.render_selecting_fast(hwnd),
                MoveAction::AdjustingFast => overlay.render_adjusting_fast(hwnd),
                MoveAction::LiveSmoothStroke(old_len) => {
                    overlay.render_live_smooth_stroke(hwnd, old_len);
                }
                MoveAction::LiveMosaic(seg_pts) => {
                    overlay.render_live_mosaic_segments(hwnd, &seg_pts);
                }
                MoveAction::LiveShape => overlay.render_live_shape_fast(hwnd),
                MoveAction::HoverFast => overlay.render_hover_fast(hwnd),
                MoveAction::None => {}
            }
            overlay.update_cursor(last_x, last_y);
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let (px, py) = client_point(lparam);
            enum UpAction {
                None,
                RebuildAndRender,
                CommitLastAndRender,
                FullRender,
            }
            let up_action = if let Ok(mut st) = overlay.state.try_borrow_mut() {
                match st.phase {
                    Phase::Selecting { anchor, .. } => {
                        st.prev_select = None;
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
                        st.prev_live_dirty = None;
                        st.live_stroke_mask.clear();
                        match op {
                            ActiveOp::Adjusting { orig, .. } => {
                                if st.selection == Some(orig) {
                                    UpAction::None
                                } else {
                                    UpAction::RebuildAndRender
                                }
                            }
                            ActiveOp::Drawing(mut ann) => {
                                if let Some(sel) = st.selection {
                                    let cx = px.clamp(sel.x, (sel.right() - 1).max(sel.x));
                                    let cy = py.clamp(sel.y, (sel.bottom() - 1).max(sel.y));
                                    match &mut ann {
                                        Annotation::Rect { x1, y1, .. }
                                        | Annotation::Ellipse { x1, y1, .. }
                                        | Annotation::Arrow { x1, y1, .. } => {
                                            *x1 = cx;
                                            *y1 = cy;
                                        }
                                        Annotation::Brush { points, .. }
                                        | Annotation::Highlighter { points, .. }
                                        | Annotation::Mosaic { points, .. } => {
                                            if points.last() != Some(&(cx, cy)) {
                                                points.push((cx, cy));
                                            }
                                        }
                                        Annotation::Text { .. } => {}
                                    }
                                }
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
                                    UpAction::CommitLastAndRender
                                } else {
                                    UpAction::FullRender
                                }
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
                UpAction::CommitLastAndRender => {
                    overlay.commit_last_annotation();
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
                    st.prev_select = None;
                    st.prev_live_dirty = None;
                    st.live_stroke_mask.clear();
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

/// 安全计算子输入框位置与最大尺寸，保证极窄/极矮选区（甚至 8×8 最小选区）绝不触发 `Ord::clamp` panic。
fn clamp_text_box_rect(
    sel: RectI,
    click_x: i32,
    click_y: i32,
    font_px: i32,
    scale: f32,
) -> (i32, i32, i32, i32, i32, i32) {
    let min_w = (120.0 * scale).round() as i32;
    let min_h = (font_px as f32 * 1.45).round() as i32;
    let pad = (4.0 * scale).round() as i32;
    let pad_x = pad.min((sel.w - 1).max(0) / 2);
    let pad_y = pad.min((sel.h - 1).max(0) / 2);
    let min_x = sel.x + pad_x;
    let max_x = (sel.right() - min_w.min(sel.w)).max(min_x);
    let min_y = sel.y + pad_y;
    let max_y = (sel.bottom() - min_h.min(sel.h)).max(min_y);
    let x = click_x.clamp(min_x, max_x);
    let y = click_y.clamp(min_y, max_y);
    let avail_w = (sel.right() - x - pad_x).max(16);
    let avail_h = (sel.bottom() - y - pad_y).max(16);
    let max_w = avail_w.min(sel.w.max(16));
    let max_h = avail_h.max(min_h.min(sel.h.max(16))).min(sel.h.max(16));
    let init_w = min_w.min(max_w);
    let init_h = min_h.min(max_h);
    (x, y, init_w, init_h, max_w, max_h)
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
        right: (x + max_w.max(16)).min(clip.right()),
        bottom: clip.bottom(),
    };
    DrawTextW(
        dc,
        &mut wide,
        &mut rc,
        DT_LEFT | DT_TOP | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
    );
    SelectObject(dc, old_font);
    let _ = SelectClipRgn(dc, None);
    let _ = DeleteObject(HGDIOBJ(rgn.0));
    let _ = DeleteObject(HGDIOBJ(font.0));
    let _ = GdiFlush();
}

fn take_foreground(hwnd: HWND) {
    unsafe {
        paste::focus_window(hwnd);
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
    use super::{after_capture, clamp_text_box_rect, AfterCapture};
    use crate::capture_draw::RectI;

    #[test]
    fn blur_hide_only_changes_how_an_open_panel_returns() {
        assert_eq!(after_capture(true, true), AfterCapture::Summon);
        assert_eq!(after_capture(true, false), AfterCapture::RevealInPlace);
        assert_eq!(after_capture(false, true), AfterCapture::StayHidden);
        assert_eq!(after_capture(false, false), AfterCapture::StayHidden);
    }

    #[test]
    fn clamp_text_box_rect_never_panics_on_tiny_selections_or_high_dpi() {
        let cases = [
            (RectI::new(100, 100, 8, 8), 104, 104, 24, 1.0),
            (RectI::new(100, 100, 20, 15), 110, 105, 42, 2.5),
            (RectI::new(0, 0, 50, 300), 48, 290, 28, 2.0),
            (RectI::new(10, 10, 400, 20), 395, 18, 24, 1.5),
            (RectI::new(50, 50, 500, 400), 120, 120, 20, 1.0),
        ];
        for (sel, cx, cy, font_px, scale) in cases {
            let (x, y, init_w, init_h, max_w, max_h) =
                clamp_text_box_rect(sel, cx, cy, font_px, scale);
            assert!(x >= sel.x && x < sel.right());
            assert!(y >= sel.y && y < sel.bottom());
            assert!(init_w >= 1 && init_w <= max_w);
            assert!(init_h >= 1 && init_h <= max_h);
        }
    }
}
