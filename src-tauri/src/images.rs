//! 剪切板图片的编解码与落盘。原图按内容哈希存成 PNG，另存一张缩略图给列表用。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use tauri::{AppHandle, Manager};
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapDecoder, BitmapEncoder, BitmapInterpolationMode, BitmapPixelFormat,
    BitmapTransform, ColorManagementMode, ExifOrientationMode,
};
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};

/// 列表缩略图的最大边长。按两倍像素密度给 160px 的槽位留余量。
const THUMB_MAX_EDGE: u32 = 320;
/// 超过这个像素数就不解码/收录，避免超大图耗尽内存。
pub const MAX_PIXELS: i64 = 64_000_000;
/// 原始 PNG 字节上限（32 MiB），防止恶意或异常超大压缩图撑爆内存。
pub const MAX_PNG_BYTES: usize = 32 * 1024 * 1024;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 解析 PNG 的 IHDR 头获取宽高，不解码像素；无效签名或头结构返回 None。
pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// 原子写盘：先写同目录临时文件再替换目标，避免并发读到半截文件或断电写坏。
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let suffix = format!(
        ".{}-{}.tmp",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(suffix);
    let tmp_path = PathBuf::from(tmp);
    std::fs::write(&tmp_path, bytes).map_err(|err| format!("无法写入文件: {err}"))?;
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("无法保存文件: {err}"));
    }
    Ok(())
}

pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

pub struct Saved {
    pub path: PathBuf,
    pub thumb_path: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// 原图与缩略图都写在 `%APPDATA%\com.daihao.dogear\images\` 下，文件名用内容哈希。
pub fn save(app: &AppHandle, png: &[u8], hash: &str) -> Result<Saved, String> {
    if png.len() > MAX_PNG_BYTES {
        return Err("图片体积过大".into());
    }
    let decoder = open_decoder(png)?;
    let width = decoder.PixelWidth().map_err(|err| err.to_string())?;
    let height = decoder.PixelHeight().map_err(|err| err.to_string())?;
    if width == 0 || height == 0 {
        return Err("图片尺寸为 0".into());
    }
    if i64::from(width) * i64::from(height) > MAX_PIXELS {
        return Err("图片像素过大".into());
    }
    let dir = image_dir(app)?;
    std::fs::create_dir_all(&dir).map_err(|err| format!("无法创建图片目录: {err}"))?;

    let path = dir.join(format!("{hash}.png"));
    if !path.exists() {
        write_atomic(&path, png).map_err(|err| format!("无法写入图片: {err}"))?;
    }

    let thumb_path = dir.join(format!("{hash}-thumb.png"));
    if !thumb_path.exists() {
        let thumb = thumbnail_from_decoder(&decoder, width, height, png, THUMB_MAX_EDGE)?;
        write_atomic(&thumb_path, &thumb).map_err(|err| format!("无法写入缩略图: {err}"))?;
    }

    Ok(Saved {
        path,
        thumb_path,
        width,
        height,
    })
}

/// 若缩略图被外部清理工具删掉，从原图自动重生成一份。
pub fn ensure_thumbnail(file_path: &Path, thumb_path: &Path) -> Result<(), String> {
    if thumb_path.is_file() {
        return Ok(());
    }
    let png = std::fs::read(file_path).map_err(|err| format!("无法读取原图: {err}"))?;
    if png.len() > MAX_PNG_BYTES {
        return Err("图片体积过大".into());
    }
    let decoder = open_decoder(&png)?;
    let width = decoder.PixelWidth().map_err(|err| err.to_string())?;
    let height = decoder.PixelHeight().map_err(|err| err.to_string())?;
    if width == 0 || height == 0 {
        return Err("图片尺寸为 0".into());
    }
    if i64::from(width) * i64::from(height) > MAX_PIXELS {
        return Err("图片像素过大".into());
    }
    if let Some(parent) = thumb_path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("无法创建缩略图目录: {err}"))?;
    }
    let thumb = thumbnail_from_decoder(&decoder, width, height, &png, THUMB_MAX_EDGE)?;
    write_atomic(thumb_path, &thumb).map_err(|err| format!("无法写入缩略图: {err}"))
}

pub fn read_as_data_url(path: &Path) -> Result<String, String> {
    const PREFIX: &str = "data:image/png;base64,";
    let bytes = std::fs::read(path).map_err(|err| format!("无法读取图片: {err}"))?;
    let mut out = String::with_capacity(PREFIX.len() + bytes.len().div_ceil(3) * 4);
    out.push_str(PREFIX);
    encode_base64_into(&bytes, &mut out);
    Ok(out)
}

/// 把一帧 BGRA 像素编码成 PNG。
pub fn encode(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("图片尺寸为 0".into());
    }
    if i64::from(width) * i64::from(height) > MAX_PIXELS {
        return Err("图片像素过大".into());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "图片尺寸溢出".to_string())?;
    if bgra.len() < expected {
        return Err("像素数据长度不足".into());
    }
    let stream = InMemoryRandomAccessStream::new().map_err(|err| err.to_string())?;
    let encoder_id = BitmapEncoder::PngEncoderId().map_err(|err| err.to_string())?;
    let encoder = BitmapEncoder::CreateAsync(encoder_id, &stream)
        .map_err(|err| err.to_string())?
        .get()
        .map_err(|err| format!("创建 PNG 编码器失败: {err}"))?;
    encoder
        .SetPixelData(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Straight,
            width,
            height,
            96.0,
            96.0,
            &bgra[..expected],
        )
        .map_err(|err| err.to_string())?;
    encoder
        .FlushAsync()
        .map_err(|err| err.to_string())?
        .get()
        .map_err(|err| format!("PNG 编码失败: {err}"))?;
    read_stream(&stream)
}

pub fn decode(png: &[u8]) -> Result<Decoded, String> {
    if png.len() > MAX_PNG_BYTES {
        return Err("图片体积过大".into());
    }
    let decoder = open_decoder(png)?;
    let width = decoder.PixelWidth().map_err(|err| err.to_string())?;
    let height = decoder.PixelHeight().map_err(|err| err.to_string())?;
    if width == 0 || height == 0 {
        return Err("图片尺寸为 0".into());
    }
    if i64::from(width) * i64::from(height) > MAX_PIXELS {
        return Err("图片像素过大".into());
    }
    let transform = BitmapTransform::new().map_err(|err| err.to_string())?;
    let provider = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Straight,
            &transform,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )
        .map_err(|err| err.to_string())?
        .get()
        .map_err(|err| format!("读取像素失败: {err}"))?;
    let bgra = provider
        .DetachPixelData()
        .map_err(|err| err.to_string())?
        .to_vec();
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "图片尺寸溢出".to_string())?;
    if bgra.len() < expected {
        return Err("图片像素数据不完整".into());
    }
    Ok(Decoded {
        width,
        height,
        bgra,
    })
}

fn thumbnail_from_decoder(
    decoder: &BitmapDecoder,
    width: u32,
    height: u32,
    png: &[u8],
    max_edge: u32,
) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("图片尺寸为 0".into());
    }
    if width <= max_edge && height <= max_edge {
        return Ok(png.to_vec());
    }
    let scale = max_edge as f64 / width.max(height) as f64;
    let target_w = ((width as f64) * scale).round().max(1.0) as u32;
    let target_h = ((height as f64) * scale).round().max(1.0) as u32;

    let transform = BitmapTransform::new().map_err(|err| err.to_string())?;
    transform
        .SetScaledWidth(target_w)
        .map_err(|err| err.to_string())?;
    transform
        .SetScaledHeight(target_h)
        .map_err(|err| err.to_string())?;
    transform
        .SetInterpolationMode(BitmapInterpolationMode::Fant)
        .map_err(|err| err.to_string())?;
    let provider = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Straight,
            &transform,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )
        .map_err(|err| err.to_string())?
        .get()
        .map_err(|err| format!("缩放失败: {err}"))?;
    let bgra = provider
        .DetachPixelData()
        .map_err(|err| err.to_string())?
        .to_vec();
    encode(target_w, target_h, &bgra)
}

pub(crate) fn open_decoder(png: &[u8]) -> Result<BitmapDecoder, String> {
    let stream = write_stream(png)?;
    BitmapDecoder::CreateAsync(&stream)
        .map_err(|err| err.to_string())?
        .get()
        .map_err(|err| format!("图片解码失败: {err}"))
}

fn write_stream(bytes: &[u8]) -> Result<InMemoryRandomAccessStream, String> {
    use windows::Storage::Streams::DataWriter;

    let stream = InMemoryRandomAccessStream::new().map_err(|err| err.to_string())?;
    let output = stream.GetOutputStreamAt(0).map_err(|err| err.to_string())?;
    let writer = DataWriter::CreateDataWriter(&output).map_err(|err| err.to_string())?;
    writer.WriteBytes(bytes).map_err(|err| err.to_string())?;
    writer
        .StoreAsync()
        .map_err(|err| err.to_string())?
        .get()
        .map_err(|err| err.to_string())?;
    writer
        .FlushAsync()
        .map_err(|err| err.to_string())?
        .get()
        .map_err(|err| err.to_string())?;
    stream.Seek(0).map_err(|err| err.to_string())?;
    Ok(stream)
}

fn read_stream(stream: &InMemoryRandomAccessStream) -> Result<Vec<u8>, String> {
    let size = stream.Size().map_err(|err| err.to_string())?;
    if size == 0 {
        return Err("编码结果为空".into());
    }
    if size > u32::MAX as u64 {
        return Err("图片过大".into());
    }
    let input = stream.GetInputStreamAt(0).map_err(|err| err.to_string())?;
    let reader = DataReader::CreateDataReader(&input).map_err(|err| err.to_string())?;
    reader
        .LoadAsync(size as u32)
        .map_err(|err| err.to_string())?
        .get()
        .map_err(|err| err.to_string())?;
    let mut bytes = vec![0u8; size as usize];
    reader.ReadBytes(&mut bytes).map_err(|err| err.to_string())?;
    Ok(bytes)
}

fn image_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|dir| dir.join("images"))
        .map_err(|err| format!("无法定位数据目录: {err}"))
}

pub struct Footprint {
    pub pinned: bool,
    pub hash: Option<String>,
    pub text_bytes: u64,
}

/// 返回 `(总占用, 收藏占用)`。同一张图被收藏引用时，文件只算进收藏。
pub fn usage(app: &AppHandle, clips: &[Footprint]) -> (u64, u64) {
    let dir = image_dir(app).ok();
    usage_in(dir.as_deref(), clips)
}

pub(crate) fn usage_in(dir: Option<&Path>, clips: &[Footprint]) -> (u64, u64) {
    let mut kept_text = 0u64;
    let mut other_text = 0u64;
    let mut kept_hashes = std::collections::HashSet::new();
    let mut other_hashes = std::collections::HashSet::new();
    for clip in clips {
        if clip.pinned {
            kept_text += clip.text_bytes;
            if let Some(hash) = &clip.hash {
                kept_hashes.insert(hash.clone());
            }
        } else {
            other_text += clip.text_bytes;
            if let Some(hash) = &clip.hash {
                other_hashes.insert(hash.clone());
            }
        }
    }
    let kept_files = sum_hashes(dir, kept_hashes.iter());
    let other_files = sum_hashes(dir, other_hashes.difference(&kept_hashes));
    let kept = kept_text + kept_files;
    (kept + other_text + other_files, kept)
}

fn sum_hashes<'a>(dir: Option<&Path>, hashes: impl Iterator<Item = &'a String>) -> u64 {
    let Some(dir) = dir else {
        return 0;
    };
    let mut total = 0u64;
    for hash in hashes {
        total += file_len(&dir.join(format!("{hash}.png")));
        total += file_len(&dir.join(format!("{hash}-thumb.png")));
    }
    total
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// 淘汰旧记录时顺手删掉不再被引用的原图与缩略图。
pub fn remove_hashes(app: &AppHandle, hashes: &[String]) {
    if hashes.is_empty() {
        return;
    }
    let Ok(dir) = image_dir(app) else {
        return;
    };
    remove_hashes_in(&dir, hashes);
}

fn remove_hashes_in(dir: &Path, hashes: &[String]) {
    for hash in hashes {
        let _ = std::fs::remove_file(dir.join(format!("{hash}.png")));
        let _ = std::fs::remove_file(dir.join(format!("{hash}-thumb.png")));
    }
}

/// 启动时扫描图片目录，清理所有不在当前历史记录里的孤儿 PNG 文件。
pub fn cleanup_orphans(app: &AppHandle, clips: &[crate::state::Clip]) {
    let Ok(dir) = image_dir(app) else {
        return;
    };
    let removed = cleanup_orphans_in(&dir, clips);
    if removed > 0 {
        eprintln!("已清理 {removed} 个孤儿图片文件");
    }
}

fn cleanup_orphans_in(dir: &Path, clips: &[crate::state::Clip]) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut kept = std::collections::HashSet::new();
    for clip in clips {
        if clip.kind != "image" {
            continue;
        }
        if let Some(hash) = clip.hash.as_deref() {
            kept.insert(format!("{hash}.png"));
            kept.insert(format!("{hash}-thumb.png"));
        }
        for path in [clip.file_path.as_deref(), clip.thumb_path.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some(name) = Path::new(path).file_name().and_then(|n| n.to_str()) {
                kept.insert(name.to_string());
            }
        }
    }

    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path.extension().and_then(|ext| ext.to_str());
        if !matches!(ext, Some("png" | "tmp")) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if (ext == Some("tmp") || !kept.contains(name)) && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 用于去重与文件名，不用于安全校验，所以 FNV-1a 足够。
pub fn hash(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn encode_base64_into(bytes: &[u8], out: &mut String) {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    out.reserve(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) as usize & 63] as char);
        out.push(TABLE[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[triple as usize & 63] as char
        } else {
            '='
        });
    }
}

#[cfg(test)]
fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    encode_base64_into(bytes, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::{base64, cleanup_orphans_in, decode, encode, hash, remove_hashes_in, usage_in, Footprint};
    use crate::state::Clip;

    #[test]
    fn favorite_files_are_not_counted_twice() {
        let dir = std::env::temp_dir().join(format!("dogear-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("aaa.png"), vec![1u8; 10]).unwrap();
        std::fs::write(dir.join("aaa-thumb.png"), vec![2u8; 4]).unwrap();
        std::fs::write(dir.join("bbb.png"), vec![3u8; 7]).unwrap();
        let clips = vec![
            Footprint {
                pinned: true,
                hash: Some("aaa".into()),
                text_bytes: 3,
            },
            Footprint {
                pinned: false,
                hash: Some("bbb".into()),
                text_bytes: 5,
            },
            Footprint {
                pinned: false,
                hash: Some("aaa".into()),
                text_bytes: 2,
            },
        ];
        let (total, kept) = usage_in(Some(&dir), &clips);
        assert_eq!(kept, 17);
        assert_eq!(total, 31);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"hello world"), "aGVsbG8gd29ybGQ=");
    }

    #[test]
    fn hash_is_stable_and_distinct() {
        assert_eq!(hash(b"dogear"), hash(b"dogear"));
        assert_ne!(hash(b"dogear"), hash(b"dogears"));
    }

    #[test]
    fn png_round_trip_keeps_pixels() {
        let bgra = vec![
            0, 0, 255, 255, // 蓝
            0, 255, 0, 255, // 绿
            255, 0, 0, 255, // 红
            100, 150, 200, 128, // 半透明 Straight alpha
        ];
        let png = encode(2, 2, &bgra).expect("编码应当成功");
        assert_eq!(&png[1..4], b"PNG");
        let decoded = decode(&png).expect("解码应当成功");
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!(decoded.bgra, bgra);
    }

    #[test]
    fn decode_normalizes_grayscale_png_to_bgra8() {
        // 1x1 8-bit grayscale PNG (pixel value = 0x80)
        const GRAY_1X1_PNG: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00,
            0x00, 0x3A, 0x7E, 0x9B, 0x55, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x68, 0x00, 0x00, 0x00, 0x82, 0x00, 0x81, 0x77, 0xCD, 0x72, 0xB6, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let decoded = decode(GRAY_1X1_PNG).expect("灰度 PNG 应自动转为 BGRA8");
        assert_eq!((decoded.width, decoded.height), (1, 1));
        assert_eq!(decoded.bgra, vec![0x80, 0x80, 0x80, 0xFF]);
    }

    #[test]
    fn orphan_cleanup_removes_unreferenced_pngs_only() {
        let dir = std::env::temp_dir().join(format!("dogear-img-test-{}", crate::state::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("keep1.png"), b"png").unwrap();
        std::fs::write(dir.join("keep1-thumb.png"), b"png").unwrap();
        std::fs::write(dir.join("stale.png"), b"png").unwrap();
        std::fs::write(dir.join("stale-thumb.png"), b"png").unwrap();
        std::fs::write(dir.join("keep1.png.123-0.tmp"), b"partial").unwrap();

        let kept_clip = Clip {
            id: 1,
            content: String::new(),
            created_at: 1,
            kind: "image".into(),
            language: None,
            file_path: Some(dir.join("keep1.png").to_string_lossy().into_owned()),
            thumb_path: Some(dir.join("keep1-thumb.png").to_string_lossy().into_owned()),
            hash: Some("keep1".into()),
            width: Some(10),
            height: Some(10),
            ocr_status: "none".into(),
            ocr_text: None,
            ocr_lang: None,
            pinned: false,
            source_app: None,
        };

        let removed = cleanup_orphans_in(&dir, &[kept_clip]);
        assert_eq!(removed, 3);
        assert!(dir.join("keep1.png").exists());
        assert!(dir.join("keep1-thumb.png").exists());
        assert!(!dir.join("stale.png").exists());
        assert!(!dir.join("stale-thumb.png").exists());
        assert!(!dir.join("keep1.png.123-0.tmp").exists());
        let data_url = super::read_as_data_url(&dir.join("keep1.png")).unwrap();
        assert_eq!(data_url, "data:image/png;base64,cG5n");

        remove_hashes_in(&dir, &["keep1".to_string()]);
        assert!(!dir.join("keep1.png").exists());
        assert!(!dir.join("keep1-thumb.png").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_thumbnail_regenerates_missing_file() {
        let dir = std::env::temp_dir().join(format!("dogear-thumb-test-{}", crate::state::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let bgra = vec![255u8; 4 * 4 * 4];
        let png = encode(4, 4, &bgra).unwrap();
        let orig = dir.join("sample.png");
        let thumb = dir.join("sample-thumb.png");
        std::fs::write(&orig, &png).unwrap();
        assert!(!thumb.exists());
        super::ensure_thumbnail(&orig, &thumb).unwrap();
        assert!(thumb.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_dimensions_parses_ihdr_and_rejects_corrupt_or_zero() {
        let bgra = vec![255u8; 3 * 5 * 4];
        let png = encode(3, 5, &bgra).unwrap();
        assert_eq!(super::png_dimensions(&png), Some((3, 5)));
        assert_eq!(super::png_dimensions(b"\x89PNGtruncated"), None);
        let mut zero_w = png.clone();
        zero_w[16..20].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(super::png_dimensions(&zero_w), None);
        let mut huge = png;
        huge[16..20].copy_from_slice(&10_000u32.to_be_bytes());
        huge[20..24].copy_from_slice(&10_000u32.to_be_bytes());
        let (w, h) = super::png_dimensions(&huge).unwrap();
        assert!(i64::from(w) * i64::from(h) > super::MAX_PIXELS);
    }

    #[test]
    fn encode_rejects_zero_dimensions() {
        assert!(encode(0, 10, &[]).is_err());
        assert!(encode(10, 0, &[]).is_err());
    }
}
