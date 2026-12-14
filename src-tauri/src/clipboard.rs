use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyImage, GetForegroundWindow, GetWindowThreadProcessId, IMAGE_BITMAP,
};

const CF_UNICODETEXT: u32 = 13;
const CF_BITMAP: u32 = 2;
const CF_DIB: u32 = 8;
const CF_DIBV5: u32 = 17;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

const MAX_CHARS: usize = 1_000_000;
use crate::images::MAX_PIXELS;

static FMT_PNG: AtomicU32 = AtomicU32::new(0);
static FMT_EXCLUDE_MONITOR: AtomicU32 = AtomicU32::new(0);
static FMT_VIEWER_IGNORE: AtomicU32 = AtomicU32::new(0);
static FMT_CAN_INCLUDE_HISTORY: AtomicU32 = AtomicU32::new(0);

unsafe fn cached_clipboard_format(slot: &AtomicU32, name: PCWSTR) -> u32 {
    let existing = slot.load(Ordering::Relaxed);
    if existing != 0 {
        return existing;
    }
    let fmt = RegisterClipboardFormatW(name);
    if fmt != 0 {
        slot.store(fmt, Ordering::Relaxed);
    }
    fmt
}

unsafe fn png_format() -> u32 {
    cached_clipboard_format(&FMT_PNG, w!("PNG"))
}

struct OwnedGlobal(HGLOBAL);

impl OwnedGlobal {
    unsafe fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(|err| err.to_string())?;
        let owned = Self(handle);
        let locked = GlobalLock(owned.0);
        if locked.is_null() {
            return Err("无法锁定剪切板内存".into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), locked as *mut u8, bytes.len());
        let _ = GlobalUnlock(owned.0);
        Ok(owned)
    }

    fn as_handle(&self) -> HANDLE {
        HANDLE(self.0 .0)
    }

    fn disarm(&mut self) {
        self.0 = HGLOBAL::default();
    }
}

impl Drop for OwnedGlobal {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = GlobalFree(Some(self.0));
            }
        }
    }
}

/// 串行化所有剪切板写入（粘贴、复制、截图回写），避免并发抢占剪切板。
static CLIPBOARD_WRITE: Mutex<()> = Mutex::new(());
/// 最近一次由本进程写入剪切板后的系统序号，用于精准跳过自己的 WM_CLIPBOARDUPDATE。
static LAST_OWN_SEQ: AtomicU32 = AtomicU32::new(0);
/// 隐藏监听窗口的句柄，供 EmptyClipboard 拥有正确的剪切板 owner。
static OWNER_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn set_owner_hwnd(hwnd: isize) {
    OWNER_HWND.store(hwnd, Ordering::SeqCst);
}

fn owner_hwnd() -> Option<HWND> {
    let raw = OWNER_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        None
    } else {
        Some(HWND(raw as *mut core::ffi::c_void))
    }
}

pub fn is_own_clipboard_sequence() -> bool {
    let current = unsafe { GetClipboardSequenceNumber() };
    let own = LAST_OWN_SEQ.load(Ordering::SeqCst);
    let matched = current != 0 && own != 0 && current == own;
    if matched {
        clear_self_markers();
    }
    matched
}

fn clear_self_markers() {
    if let Ok(mut guard) = LAST_WRITE.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = LAST_IMAGE.lock() {
        *guard = None;
    }
}

unsafe fn open_clipboard_retry(owner: Option<HWND>) -> bool {
    for attempt in 0..8 {
        if OpenClipboard(owner).is_ok() {
            return true;
        }
        if attempt < 7 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    false
}

struct SelfWrite {
    text: String,
    at: Instant,
}

static LAST_WRITE: Mutex<Option<SelfWrite>> = Mutex::new(None);
static LAST_IMAGE: Mutex<Option<SelfWrite>> = Mutex::new(None);

pub struct ImageData {
    pub png: Vec<u8>,
    pub hash: String,
}

pub enum ClipboardRead {
    Empty,
    Ignored,
    Text(String),
    Image(ImageData),
}

/// Remember text this process just placed on the clipboard so the listener
/// does not record our own paste.
pub fn mark_self_write(text: &str) {
    if let Ok(mut guard) = LAST_WRITE.lock() {
        *guard = Some(SelfWrite {
            text: text.to_string(),
            at: Instant::now(),
        });
    }
}

pub fn is_self_write(text: &str) -> bool {
    let Ok(mut guard) = LAST_WRITE.lock() else {
        return false;
    };
    let matched = guard.as_ref().is_some_and(|write| {
        write.text == text && write.at.elapsed() < Duration::from_secs(2)
    });
    if matched {
        *guard = None;
    }
    matched
}

fn mark_self_image(hash: &str) {
    if let Ok(mut guard) = LAST_IMAGE.lock() {
        *guard = Some(SelfWrite {
            text: hash.to_string(),
            at: Instant::now(),
        });
    }
}

pub fn is_self_image(hash: &str) -> bool {
    let Ok(mut guard) = LAST_IMAGE.lock() else {
        return false;
    };
    let matched = guard.as_ref().is_some_and(|write| {
        write.text == hash && write.at.elapsed() < Duration::from_secs(4)
    });
    if matched {
        *guard = None;
    }
    matched
}

/// 复制来源的进程名，例如 `Code.exe`。剪切板所有者优先，没有再看前台窗口。
/// WebView2 的所有者是 `msedgewebview2.exe`，再往上找到宿主程序。
/// `svchost.exe` 等系统宿主会占住剪切板，但不是用户正在复制的程序，这时改用前台窗口。
pub fn source_exe() -> Option<String> {
    unsafe {
        let owner = window_exe(GetClipboardOwner().unwrap_or_default());
        // 仅当剪切板所有者缺失或是系统代理进程时才查询前台窗口，避免常见路径多做一次进程查询。
        let needs_fg = match owner.as_deref() {
            Some(name) if name.eq_ignore_ascii_case("dogear.exe") => false,
            Some(name) => is_system_broker(name),
            None => true,
        };
        let foreground = if needs_fg {
            window_exe(GetForegroundWindow())
        } else {
            None
        };
        pick_source(owner.as_deref(), foreground.as_deref())
    }
}

/// 系统进程会成为剪切板所有者，却不是用户复制时所在的程序。
fn is_system_broker(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "svchost.exe" | "runtimebroker.exe" | "dllhost.exe"
    )
}

/// 所有者是普通程序时用它。所有者是系统宿主或空时，改用前台程序。
fn pick_source(owner: Option<&str>, foreground: Option<&str>) -> Option<String> {
    let usable = |name: &str| !is_system_broker(name) && !name.eq_ignore_ascii_case("dogear.exe");
    match owner {
        Some(name) if name.eq_ignore_ascii_case("dogear.exe") => None,
        Some(name) if usable(name) => Some(name.to_string()),
        _ => foreground.filter(|name| usable(name)).map(str::to_string),
    }
}

unsafe fn window_exe(hwnd: windows::Win32::Foundation::HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let mut name = process_exe(pid)?;
    if !name.eq_ignore_ascii_case("msedgewebview2.exe") {
        return Some(name);
    }
    let parents = process_parent_map()?;
    let mut current = pid;
    for _ in 0..4 {
        if !name.eq_ignore_ascii_case("msedgewebview2.exe") {
            break;
        }
        let Some(&parent) = parents.get(&current) else {
            break;
        };
        if parent == 0 || parent == current {
            break;
        }
        let Some(parent_name) = process_exe(parent) else {
            break;
        };
        current = parent;
        name = parent_name;
    }
    Some(name)
}

unsafe fn process_exe(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buffer = [0u16; 1024];
    let mut len = buffer.len() as u32;
    let queried = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_WIN32,
        windows::core::PWSTR(buffer.as_mut_ptr()),
        &mut len,
    );
    let _ = CloseHandle(handle);
    queried.ok()?;
    let path = String::from_utf16_lossy(&buffer[..len as usize]);
    std::path::Path::new(&path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
}

unsafe fn process_parent_map() -> Option<std::collections::HashMap<u32, u32>> {
    let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
    let mut entry: PROCESSENTRY32W = std::mem::zeroed();
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut parents = std::collections::HashMap::new();
    if Process32FirstW(snap, &mut entry).is_ok() {
        loop {
            parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            if Process32NextW(snap, &mut entry).is_err() {
                break;
            }
        }
    }
    let _ = CloseHandle(snap);
    Some(parents)
}

pub fn read() -> ClipboardRead {
    unsafe {
        if !open_clipboard_retry(None) {
            return ClipboardRead::Empty;
        }
        if exclude_format_present_locked() {
            let _ = CloseClipboard();
            return ClipboardRead::Ignored;
        }
        // 文字优先：带文字的复制更常见，而且图文混合时文字才是用户要的。
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok() {
            let outcome = read_unicode();
            if matches!(outcome, ClipboardRead::Empty) && image_format_present() {
                let grabbed = grab_image();
                let _ = CloseClipboard();
                return finish_grab(grabbed);
            }
            let _ = CloseClipboard();
            return outcome;
        }
        if !image_format_present() {
            let _ = CloseClipboard();
            return ClipboardRead::Empty;
        }
        let grabbed = grab_image();
        let _ = CloseClipboard();
        finish_grab(grabbed)
    }
}

pub fn write_text(text: &str) -> Result<(), String> {
    let _write_guard = CLIPBOARD_WRITE
        .lock()
        .map_err(|_| "剪切板写入锁失败".to_string())?;
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let raw_bytes = unsafe {
        std::slice::from_raw_parts(
            wide.as_ptr() as *const u8,
            wide.len() * std::mem::size_of::<u16>(),
        )
    };
    unsafe {
        let mut owned = OwnedGlobal::from_bytes(raw_bytes)?;
        if !open_clipboard_retry(owner_hwnd()) {
            return Err("无法打开剪切板".into());
        }
        if EmptyClipboard().is_err() {
            let _ = CloseClipboard();
            return Err("无法清空剪切板".into());
        }
        mark_self_write(text);
        let set = SetClipboardData(CF_UNICODETEXT, Some(owned.as_handle()));
        if set.is_ok() {
            owned.disarm();
        }
        let seq = GetClipboardSequenceNumber();
        LAST_OWN_SEQ.store(seq, Ordering::SeqCst);
        let _ = CloseClipboard();
        if let Err(err) = set {
            if let Ok(mut guard) = LAST_WRITE.lock() {
                *guard = None;
            }
            return Err(err.to_string());
        }
    }
    Ok(())
}

/// 同时放 PNG 与 CF_DIB：新软件认 PNG（保留透明），老软件认 DIB。
pub fn write_image(png: &[u8], hash: &str) -> Result<(), String> {
    let decoded = crate::images::decode(png)?;
    write_image_with_bgra(png, decoded.width, decoded.height, &decoded.bgra, hash)
}

/// 已有现成 BGRA 像素时直接构造 CF_DIB 并写入剪切板，避免把刚编码的 PNG 再完整解码一次。
pub fn write_image_with_bgra(
    png: &[u8],
    width: u32,
    height: u32,
    bgra: &[u8],
    hash: &str,
) -> Result<(), String> {
    let _write_guard = CLIPBOARD_WRITE
        .lock()
        .map_err(|_| "剪切板写入锁失败".to_string())?;
    let dib = build_dib(width, height, bgra)?;
    unsafe {
        let png_fmt = png_format();
        let mut png_owned = if png_fmt != 0 {
            Some(OwnedGlobal::from_bytes(png)?)
        } else {
            None
        };
        let mut dib_owned = OwnedGlobal::from_bytes(&dib)?;

        if !open_clipboard_retry(owner_hwnd()) {
            return Err("无法打开剪切板".into());
        }
        if EmptyClipboard().is_err() {
            let _ = CloseClipboard();
            return Err("无法清空剪切板".into());
        }
        mark_self_image(hash);
        let mut wrote_any = false;
        if let Some(ref mut owned) = png_owned {
            if SetClipboardData(png_fmt, Some(owned.as_handle())).is_ok() {
                owned.disarm();
                wrote_any = true;
            }
        }
        let set = SetClipboardData(CF_DIB, Some(dib_owned.as_handle()));
        if set.is_ok() {
            dib_owned.disarm();
            wrote_any = true;
        }
        let seq = GetClipboardSequenceNumber();
        LAST_OWN_SEQ.store(seq, Ordering::SeqCst);
        let _ = CloseClipboard();
        if let Err(err) = set {
            if !wrote_any {
                if let Ok(mut guard) = LAST_IMAGE.lock() {
                    *guard = None;
                }
            }
            return Err(err.to_string());
        }
    }
    Ok(())
}

/// CF_DIB 的 alpha 通道在各家软件里表现不一致，所以先把半透明合成到白底。
fn build_dib(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("图片尺寸为 0".into());
    }
    let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let row = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| "图片尺寸溢出".to_string())?;
    let pixel_bytes = row
        .checked_mul(height as usize)
        .ok_or_else(|| "图片尺寸溢出".to_string())?;
    if bgra.len() < pixel_bytes {
        return Err("图片像素数据不完整".into());
    }
    let total_size = header_size
        .checked_add(pixel_bytes)
        .ok_or_else(|| "图片尺寸溢出".to_string())?;
    let mut out = vec![0u8; total_size];

    let header = BITMAPINFOHEADER {
        biSize: header_size as u32,
        biWidth: width as i32,
        biHeight: height as i32, // 正数表示自下而上，兼容性最好
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    unsafe {
        std::ptr::copy_nonoverlapping(
            &header as *const _ as *const u8,
            out.as_mut_ptr(),
            header_size,
        );
    }

    for y in 0..height as usize {
        let src = y * row;
        let dst = header_size + (height as usize - 1 - y) * row;
        let src_row = &bgra[src..src + row];
        let dst_row = &mut out[dst..dst + row];
        let (src_px, _) = src_row.as_chunks::<4>();
        // 截屏等不透明行直接整行拷贝，避免 4K 图上千万次逐通道除法。
        if src_px.iter().all(|px| px[3] == 255) {
            dst_row.copy_from_slice(src_row);
            continue;
        }
        let (dst_px, _) = dst_row.as_chunks_mut::<4>();
        for (sp, dp) in src_px.iter().zip(dst_px.iter_mut()) {
            let alpha = sp[3] as u32;
            if alpha == 255 {
                *dp = *sp;
            } else if alpha == 0 {
                *dp = [255, 255, 255, 255];
            } else {
                let inv = 255 * (255 - alpha);
                dp[0] = ((sp[0] as u32 * alpha + inv) / 255) as u8;
                dp[1] = ((sp[1] as u32 * alpha + inv) / 255) as u8;
                dp[2] = ((sp[2] as u32 * alpha + inv) / 255) as u8;
                dp[3] = 255;
            }
        }
    }
    Ok(out)
}

/// 必须在已持有 OpenClipboard 锁时调用，避免检查与读取之间发生 TOCTOU 竞态。
unsafe fn exclude_format_present_locked() -> bool {
    let monitor_fmt = cached_clipboard_format(
        &FMT_EXCLUDE_MONITOR,
        w!("ExcludeClipboardContentFromMonitorProcessing"),
    );
    if monitor_fmt != 0 && IsClipboardFormatAvailable(monitor_fmt).is_ok() {
        return true;
    }
    let viewer_ignore = cached_clipboard_format(&FMT_VIEWER_IGNORE, w!("Clipboard Viewer Ignore"));
    if viewer_ignore != 0 && IsClipboardFormatAvailable(viewer_ignore).is_ok() {
        return true;
    }
    let history_fmt = cached_clipboard_format(
        &FMT_CAN_INCLUDE_HISTORY,
        w!("CanIncludeInClipboardHistory"),
    );
    if history_fmt != 0 && IsClipboardFormatAvailable(history_fmt).is_ok() {
        if let Some(bytes) = read_global(history_fmt, 64) {
            if can_include_in_history_flag_is_denied(&bytes) {
                return true;
            }
        }
    }
    false
}

fn can_include_in_history_flag_is_denied(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == 0
}

unsafe fn image_format_present() -> bool {
    let png = png_format();
    (png != 0 && IsClipboardFormatAvailable(png).is_ok())
        || IsClipboardFormatAvailable(CF_DIBV5).is_ok()
        || IsClipboardFormatAvailable(CF_DIB).is_ok()
        || IsClipboardFormatAvailable(CF_BITMAP).is_ok()
}

enum ImageGrab {
    Done(ClipboardRead),
    /// 像素先拿走，等剪切板关掉后再编码，避免大图占着剪切板。
    Pixels { width: u32, height: u32, bgra: Vec<u8> },
    OwnedBitmap(HBITMAP),
}

const MAX_DIB_BYTES: usize = 260 * 1024 * 1024;

enum GlobalRead {
    Data(Vec<u8>),
    TooLarge,
    Empty,
}

fn dib_exceeds_max_pixels(bytes: &[u8]) -> bool {
    if bytes.len() < 40 {
        return false;
    }
    let width = i32::from_le_bytes(bytes[4..8].try_into().unwrap_or([0; 4]));
    let height = i32::from_le_bytes(bytes[8..12].try_into().unwrap_or([0; 4]));
    width > 0 && height != 0 && i64::from(width) * i64::from(height.unsigned_abs()) > MAX_PIXELS
}

unsafe fn grab_image() -> ImageGrab {
    let png_fmt = png_format();
    if png_fmt != 0 && IsClipboardFormatAvailable(png_fmt).is_ok() {
        match read_global_checked(png_fmt, crate::images::MAX_PNG_BYTES) {
            GlobalRead::TooLarge => return ImageGrab::Done(ClipboardRead::Ignored),
            GlobalRead::Data(bytes) => {
                if let Some((w, h)) = crate::images::png_dimensions(&bytes) {
                    if i64::from(w) * i64::from(h) > MAX_PIXELS {
                        return ImageGrab::Done(ClipboardRead::Ignored);
                    }
                    let hash = crate::images::hash(&bytes);
                    return ImageGrab::Done(ClipboardRead::Image(ImageData { png: bytes, hash }));
                }
            }
            GlobalRead::Empty => {}
        }
    }
    for format in [CF_DIBV5, CF_DIB] {
        if IsClipboardFormatAvailable(format).is_err() {
            continue;
        }
        match read_global_checked(format, MAX_DIB_BYTES) {
            GlobalRead::TooLarge => return ImageGrab::Done(ClipboardRead::Ignored),
            GlobalRead::Data(bytes) => {
                if dib_exceeds_max_pixels(&bytes) {
                    return ImageGrab::Done(ClipboardRead::Ignored);
                }
                if let Some((width, height, bgra)) = decode_dib(&bytes) {
                    return ImageGrab::Pixels { width, height, bgra };
                }
            }
            GlobalRead::Empty => {}
        }
    }
    match duplicate_clipboard_bitmap() {
        Ok(Some(bitmap)) => ImageGrab::OwnedBitmap(bitmap),
        Ok(None) => ImageGrab::Done(ClipboardRead::Ignored),
        Err(err) => {
            eprintln!("剪切板图片读取失败: {err}");
            ImageGrab::Done(ClipboardRead::Empty)
        }
    }
}

unsafe fn finish_grab(grab: ImageGrab) -> ClipboardRead {
    match grab {
        ImageGrab::Done(read) => read,
        ImageGrab::Pixels { width, height, bgra } => image_from_bgra(width, height, &bgra),
        ImageGrab::OwnedBitmap(bitmap) => {
            let outcome = match pixels_from_bitmap(bitmap) {
                Ok(Some((width, height, bgra))) => image_from_bgra(width, height, &bgra),
                Ok(None) => ClipboardRead::Ignored,
                Err(err) => {
                    eprintln!("剪切板图片读取失败: {err}");
                    ClipboardRead::Empty
                }
            };
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            outcome
        }
    }
}

fn image_from_bgra(width: u32, height: u32, bgra: &[u8]) -> ClipboardRead {
    match crate::images::encode(width, height, bgra) {
        Ok(png) => {
            let hash = crate::images::hash(&png);
            ClipboardRead::Image(ImageData { png, hash })
        }
        Err(err) => {
            eprintln!("剪切板图片编码失败: {err}");
            ClipboardRead::Empty
        }
    }
}

/// 把 CF_DIB / CF_DIBV5 的像素读成自上而下的 BGRA。不调用 GDI。
fn decode_dib(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.len() < 40 {
        return None;
    }
    let header = u32::from_le_bytes(bytes[0..4].try_into().ok()?) as usize;
    if header < 40 || bytes.len() < header {
        return None;
    }
    let width = i32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let height = i32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let planes = u16::from_le_bytes(bytes[12..14].try_into().ok()?);
    let bit_count = u16::from_le_bytes(bytes[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
    let clr_used = u32::from_le_bytes(bytes[32..36].try_into().ok()?) as usize;
    if planes != 1 || width <= 0 || height == 0 || (bit_count != 24 && bit_count != 32) {
        return None;
    }
    // BI_RGB = 0，BI_BITFIELDS = 3（仅 32bpp 有效）。
    if compression != 0 && !(compression == 3 && bit_count == 32) {
        return None;
    }
    let abs_height = height.unsigned_abs();
    let width_u = width as u32;
    if i64::from(width_u) * i64::from(abs_height) > MAX_PIXELS {
        return None;
    }
    let masks_bytes = if compression == 3 && header == 40 { 12usize } else { 0usize };
    let palette_bytes = clr_used.checked_mul(4)?;
    let pixel_offset = header.checked_add(masks_bytes)?.checked_add(palette_bytes)?;
    let bitfields = if compression == 3 && bit_count == 32 && bytes.len() >= 52 {
        let r_mask = u32::from_le_bytes(bytes[40..44].try_into().ok()?);
        let g_mask = u32::from_le_bytes(bytes[44..48].try_into().ok()?);
        let b_mask = u32::from_le_bytes(bytes[48..52].try_into().ok()?);
        if r_mask != 0 && g_mask != 0 && b_mask != 0 {
            Some((r_mask, g_mask, b_mask))
        } else {
            None
        }
    } else {
        None
    };
    let row_bytes = (bit_count as usize)
        .checked_mul(width as usize)?
        .div_ceil(32)
        .checked_mul(4)?;
    let needed = pixel_offset.checked_add(row_bytes.checked_mul(abs_height as usize)?)?;
    if bytes.len() < needed {
        return None;
    }
    let mut bgra = vec![0u8; width as usize * abs_height as usize * 4];
    let bottom_up = height > 0;
    for y in 0..abs_height as usize {
        let src_y = if bottom_up { abs_height as usize - 1 - y } else { y };
        let src = pixel_offset + src_y * row_bytes;
        let dst = y * width as usize * 4;
        if bit_count == 32 {
            if let Some((r_mask, g_mask, b_mask)) = bitfields {
                for x in 0..width as usize {
                    let from = src + x * 4;
                    let to = dst + x * 4;
                    let px = u32::from_le_bytes([
                        bytes[from],
                        bytes[from + 1],
                        bytes[from + 2],
                        bytes[from + 3],
                    ]);
                    bgra[to] = extract_mask_channel(px, b_mask);
                    bgra[to + 1] = extract_mask_channel(px, g_mask);
                    bgra[to + 2] = extract_mask_channel(px, r_mask);
                    bgra[to + 3] = 255;
                }
            } else {
                for x in 0..width as usize {
                    let from = src + x * 4;
                    let to = dst + x * 4;
                    bgra[to..to + 3].copy_from_slice(&bytes[from..from + 3]);
                    bgra[to + 3] = 255;
                }
            }
        } else {
            for x in 0..width as usize {
                let from = src + x * 3;
                let to = dst + x * 4;
                bgra[to] = bytes[from];
                bgra[to + 1] = bytes[from + 1];
                bgra[to + 2] = bytes[from + 2];
                bgra[to + 3] = 255;
            }
        }
    }
    Some((width_u, abs_height, bgra))
}

fn extract_mask_channel(pixel: u32, mask: u32) -> u8 {
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    if max_val == 0 {
        return 0;
    }
    let raw = (pixel & mask) >> shift;
    if max_val == 255 {
        raw as u8
    } else {
        ((u64::from(raw) * 255 + u64::from(max_val) / 2) / u64::from(max_val)) as u8
    }
}

unsafe fn duplicate_clipboard_bitmap() -> Result<Option<HBITMAP>, String> {
    let handle = GetClipboardData(CF_BITMAP).map_err(|err| err.to_string())?;
    if handle.is_invalid() {
        return Err("剪切板没有位图".into());
    }
    let bitmap = HBITMAP(handle.0);
    let mut info = BITMAP::default();
    let read = GetObjectW(
        HGDIOBJ(bitmap.0),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut info as *mut _ as *mut _),
    );
    if read == 0 || info.bmWidth <= 0 || info.bmHeight == 0 {
        return Err("无法读取位图尺寸".into());
    }
    let abs_height = info.bmHeight.unsigned_abs();
    if i64::from(info.bmWidth) * i64::from(abs_height) > MAX_PIXELS {
        return Ok(None);
    }
    let Ok(height) = i32::try_from(abs_height) else {
        return Ok(None);
    };
    // 先复制出自己的位图再关剪切板。拿着剪切板调用 GetDIBits 会卡住。
    let copied = CopyImage(
        HANDLE(bitmap.0),
        IMAGE_BITMAP,
        info.bmWidth,
        height,
        windows::Win32::UI::WindowsAndMessaging::IMAGE_FLAGS(0x00002000),
    )
    .map_err(|err| err.to_string())?;
    if copied.is_invalid() {
        return Err("无法复制剪切板位图".into());
    }
    Ok(Some(HBITMAP(copied.0)))
}

unsafe fn pixels_from_bitmap(bitmap: HBITMAP) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
    let mut info = BITMAP::default();
    let read = GetObjectW(
        HGDIOBJ(bitmap.0),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut info as *mut _ as *mut _),
    );
    if read == 0 || info.bmWidth <= 0 || info.bmHeight == 0 {
        return Err("无法读取位图尺寸".into());
    }
    let width = info.bmWidth;
    let abs_height = info.bmHeight.unsigned_abs();
    if i64::from(width) * i64::from(abs_height) > MAX_PIXELS {
        return Ok(None);
    }
    let Ok(height) = i32::try_from(abs_height) else {
        return Ok(None);
    };

    let mut header = BITMAPINFO {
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
    };

    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return Err("无法创建设备上下文".into());
    }
    let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
    let lines = GetDIBits(
        dc,
        bitmap,
        0,
        height as u32,
        Some(pixels.as_mut_ptr() as *mut _),
        &mut header,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(dc);
    if lines == 0 {
        return Err("GetDIBits 返回 0 行".into());
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    Ok(Some((width as u32, height as u32, pixels)))
}

unsafe fn read_global(format: u32, max_bytes: usize) -> Option<Vec<u8>> {
    match read_global_checked(format, max_bytes) {
        GlobalRead::Data(bytes) => Some(bytes),
        GlobalRead::TooLarge | GlobalRead::Empty => None,
    }
}

unsafe fn read_global_checked(format: u32, max_bytes: usize) -> GlobalRead {
    let Ok(handle) = GetClipboardData(format) else {
        return GlobalRead::Empty;
    };
    if handle.is_invalid() {
        return GlobalRead::Empty;
    }
    let global = HGLOBAL(handle.0);
    let size = windows::Win32::System::Memory::GlobalSize(global);
    if size == 0 {
        return GlobalRead::Empty;
    }
    if size > max_bytes {
        return GlobalRead::TooLarge;
    }
    let locked = GlobalLock(global);
    if locked.is_null() {
        return GlobalRead::Empty;
    }
    let bytes = std::slice::from_raw_parts(locked as *const u8, size).to_vec();
    let _ = GlobalUnlock(global);
    GlobalRead::Data(bytes)
}

fn decode_unicode_units(units: &[u16]) -> ClipboardRead {
    let mut len = 0usize;
    while len < units.len() && units[len] != 0 {
        len += 1;
        if len > MAX_CHARS {
            return ClipboardRead::Ignored;
        }
    }
    if len == 0 {
        return ClipboardRead::Empty;
    }
    let text = String::from_utf16_lossy(&units[..len]);
    if text.is_empty() {
        ClipboardRead::Empty
    } else {
        ClipboardRead::Text(text)
    }
}

unsafe fn read_unicode() -> ClipboardRead {
    let Ok(handle) = GetClipboardData(CF_UNICODETEXT) else {
        return ClipboardRead::Empty;
    };
    if handle.is_invalid() {
        return ClipboardRead::Empty;
    }
    let global = HGLOBAL(handle.0);
    let byte_size = windows::Win32::System::Memory::GlobalSize(global);
    let unit_cap = byte_size / std::mem::size_of::<u16>();
    if unit_cap == 0 {
        return ClipboardRead::Empty;
    }
    let locked = GlobalLock(global);
    if locked.is_null() {
        return ClipboardRead::Empty;
    }
    let units = std::slice::from_raw_parts(locked as *const u16, unit_cap);
    let result = decode_unicode_units(units);
    let _ = GlobalUnlock(global);
    result
}

#[cfg(test)]
mod tests {
    use super::{
        build_dib, can_include_in_history_flag_is_denied, decode_dib, decode_unicode_units,
        dib_exceeds_max_pixels, pick_source, ClipboardRead, MAX_CHARS,
    };

    #[test]
    fn system_broker_is_not_the_copy_source() {
        assert_eq!(
            pick_source(Some("svchost.exe"), Some("Notepad.exe")).as_deref(),
            Some("Notepad.exe")
        );
        assert_eq!(
            pick_source(Some("RuntimeBroker.exe"), Some("Code.exe")).as_deref(),
            Some("Code.exe")
        );
        assert_eq!(pick_source(Some("svchost.exe"), Some("svchost.exe")), None);
        assert_eq!(pick_source(Some("svchost.exe"), Some("dogear.exe")), None);
        assert_eq!(pick_source(Some("svchost.exe"), None), None);
    }

    #[test]
    fn real_owner_wins_over_the_foreground_window() {
        assert_eq!(
            pick_source(Some("Code.exe"), Some("svchost.exe")).as_deref(),
            Some("Code.exe")
        );
        assert_eq!(pick_source(Some("dogear.exe"), Some("Notepad.exe")), None);
        assert_eq!(
            pick_source(None, Some("explorer.exe")).as_deref(),
            Some("explorer.exe")
        );
    }

    #[test]
    fn dib_pixels_are_read_without_gdi() {
        let mut bytes = vec![0u8; 44];
        bytes[0..4].copy_from_slice(&40u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&1i32.to_le_bytes());
        bytes[8..12].copy_from_slice(&1i32.to_le_bytes());
        bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
        bytes[14..16].copy_from_slice(&32u16.to_le_bytes());
        bytes[40..44].copy_from_slice(&[1, 2, 3, 0]);
        let (width, height, bgra) = decode_dib(&bytes).unwrap();
        assert_eq!((width, height), (1, 1));
        assert_eq!(bgra, vec![1, 2, 3, 255]);

        let mut v5 = vec![0u8; 128];
        v5[0..4].copy_from_slice(&124u32.to_le_bytes());
        v5[4..8].copy_from_slice(&1i32.to_le_bytes());
        v5[8..12].copy_from_slice(&1i32.to_le_bytes());
        v5[12..14].copy_from_slice(&1u16.to_le_bytes());
        v5[14..16].copy_from_slice(&32u16.to_le_bytes());
        v5[16..20].copy_from_slice(&3u32.to_le_bytes());
        v5[124..128].copy_from_slice(&[9, 8, 7, 0]);
        let (w5, h5, bgra5) = decode_dib(&v5).unwrap();
        assert_eq!((w5, h5), (1, 1));
        assert_eq!(bgra5, vec![9, 8, 7, 255]);
    }

    #[test]
    fn unicode_buffer_stops_at_slice_end_without_null_terminator() {
        assert!(matches!(decode_unicode_units(&[]), ClipboardRead::Empty));
        assert!(matches!(decode_unicode_units(&[0, 65]), ClipboardRead::Empty));
        let non_terminated: Vec<u16> = "hello".encode_utf16().collect();
        match decode_unicode_units(&non_terminated) {
            ClipboardRead::Text(text) => assert_eq!(text, "hello"),
            _ => panic!("expected text"),
        }
        let with_null: Vec<u16> = "hi\0ignored".encode_utf16().collect();
        match decode_unicode_units(&with_null) {
            ClipboardRead::Text(text) => assert_eq!(text, "hi"),
            _ => panic!("expected text"),
        }
        let too_long = vec![b'a' as u16; MAX_CHARS + 1];
        assert!(matches!(decode_unicode_units(&too_long), ClipboardRead::Ignored));
    }

    #[test]
    fn build_dib_rejects_short_or_empty_buffers() {
        assert!(build_dib(0, 1, &[]).is_err());
        assert!(build_dib(2, 2, &[0u8; 12]).is_err());
        let dib = build_dib(1, 1, &[0, 0, 0, 0]).unwrap();
        assert_eq!(dib.len(), 44);
        assert_eq!(&dib[40..44], &[255, 255, 255, 255]);
    }

    #[test]
    fn can_include_in_history_dword_zero_is_denied() {
        assert!(can_include_in_history_flag_is_denied(&0u32.to_le_bytes()));
        assert!(!can_include_in_history_flag_is_denied(&1u32.to_le_bytes()));
        assert!(!can_include_in_history_flag_is_denied(&[0, 0]));
    }

    #[test]
    fn decode_dib_honors_rgba_bitfields_and_clr_used_offset() {
        // BITMAPV5HEADER with RGBA masks (R=0x000000FF, G=0x0000FF00, B=0x00FF0000)
        let mut rgba_v5 = vec![0u8; 128];
        rgba_v5[0..4].copy_from_slice(&124u32.to_le_bytes());
        rgba_v5[4..8].copy_from_slice(&1i32.to_le_bytes());
        rgba_v5[8..12].copy_from_slice(&1i32.to_le_bytes());
        rgba_v5[12..14].copy_from_slice(&1u16.to_le_bytes());
        rgba_v5[14..16].copy_from_slice(&32u16.to_le_bytes());
        rgba_v5[16..20].copy_from_slice(&3u32.to_le_bytes());
        rgba_v5[40..44].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        rgba_v5[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        rgba_v5[48..52].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        // Pixel bytes: R=10, G=20, B=30, A=255 -> BGRA should be [30, 20, 10, 255]
        rgba_v5[124..128].copy_from_slice(&[10, 20, 30, 255]);
        let (_, _, bgra) = decode_dib(&rgba_v5).unwrap();
        assert_eq!(bgra, vec![30, 20, 10, 255]);

        // 40-byte BI_RGB header with biClrUsed = 2 (8 bytes palette before pixels)
        let mut with_palette = vec![0u8; 40 + 8 + 4];
        with_palette[0..4].copy_from_slice(&40u32.to_le_bytes());
        with_palette[4..8].copy_from_slice(&1i32.to_le_bytes());
        with_palette[8..12].copy_from_slice(&1i32.to_le_bytes());
        with_palette[12..14].copy_from_slice(&1u16.to_le_bytes());
        with_palette[14..16].copy_from_slice(&32u16.to_le_bytes());
        with_palette[32..36].copy_from_slice(&2u32.to_le_bytes());
        with_palette[48..52].copy_from_slice(&[5, 6, 7, 0]);
        let (_, _, pal_bgra) = decode_dib(&with_palette).unwrap();
        assert_eq!(pal_bgra, vec![5, 6, 7, 255]);
    }

    #[test]
    fn dib_exceeds_max_pixels_flags_huge_headers() {
        let mut small = vec![0u8; 40];
        small[0..4].copy_from_slice(&40u32.to_le_bytes());
        small[4..8].copy_from_slice(&1920i32.to_le_bytes());
        small[8..12].copy_from_slice(&1080i32.to_le_bytes());
        assert!(!dib_exceeds_max_pixels(&small));

        let mut huge = vec![0u8; 40];
        huge[0..4].copy_from_slice(&40u32.to_le_bytes());
        huge[4..8].copy_from_slice(&10_000i32.to_le_bytes());
        huge[8..12].copy_from_slice(&(-10_000i32).to_le_bytes());
        assert!(dib_exceeds_max_pixels(&huge));
        assert!(!dib_exceeds_max_pixels(&[0u8; 8]));
    }

    #[test]
    fn decode_dib_honors_v5_clr_used_and_rejects_24bpp_bitfields() {
        // BITMAPV5HEADER with BI_BITFIELDS and biClrUsed = 1 (4-byte color table after header)
        let mut v5_pal = vec![0u8; 124 + 4 + 4];
        v5_pal[0..4].copy_from_slice(&124u32.to_le_bytes());
        v5_pal[4..8].copy_from_slice(&1i32.to_le_bytes());
        v5_pal[8..12].copy_from_slice(&1i32.to_le_bytes());
        v5_pal[12..14].copy_from_slice(&1u16.to_le_bytes());
        v5_pal[14..16].copy_from_slice(&32u16.to_le_bytes());
        v5_pal[16..20].copy_from_slice(&3u32.to_le_bytes());
        v5_pal[32..36].copy_from_slice(&1u32.to_le_bytes());
        v5_pal[128..132].copy_from_slice(&[11, 22, 33, 255]);
        let (_, _, bgra) = decode_dib(&v5_pal).unwrap();
        assert_eq!(bgra, vec![11, 22, 33, 255]);

        // 24-bpp with BI_BITFIELDS (compression = 3) is invalid per DIB spec
        let mut bad24 = vec![0u8; 56];
        bad24[0..4].copy_from_slice(&40u32.to_le_bytes());
        bad24[4..8].copy_from_slice(&1i32.to_le_bytes());
        bad24[8..12].copy_from_slice(&1i32.to_le_bytes());
        bad24[12..14].copy_from_slice(&1u16.to_le_bytes());
        bad24[14..16].copy_from_slice(&24u16.to_le_bytes());
        bad24[16..20].copy_from_slice(&3u32.to_le_bytes());
        assert!(decode_dib(&bad24).is_none());
    }

    #[test]
    fn build_dib_opaque_fast_path_and_blended_rows_match_spec() {
        // Row 0: fully opaque (hits copy_from_slice fast path); Row 1: semi-transparent
        let src = [
            10, 20, 30, 255, 40, 50, 60, 255, // top row
            0, 0, 0, 0, 0, 0, 0, 255, // bottom row
        ];
        let dib = build_dib(2, 2, &src).unwrap();
        // DIB is bottom-up: row 1 comes first at offset 40, row 0 comes second at offset 48
        assert_eq!(&dib[40..48], &[255, 255, 255, 255, 0, 0, 0, 255]);
        assert_eq!(&dib[48..56], &[10, 20, 30, 255, 40, 50, 60, 255]);
    }
}
