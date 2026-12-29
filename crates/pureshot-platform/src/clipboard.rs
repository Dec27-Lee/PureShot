use std::mem::size_of;
use std::path::PathBuf;
use std::ptr::copy_nonoverlapping;

use pureshot_core::{CapturedFrame, PhysicalRect};
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, BOOL, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    BITMAPINFOHEADER, BITMAPV5HEADER, BI_BITFIELDS, BI_RGB, LCS_GM_IMAGES,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::UI::Shell::DROPFILES;

use crate::error::PlatformError;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;
const LCS_SRGB: u32 = 0x7352_4742;

#[derive(Debug, Clone)]
pub enum ClipboardContent {
    Image(CapturedFrame),
    Text(String),
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Result<Self, PlatformError> {
        unsafe {
            OpenClipboard(HWND::default())
                .map_err(|e| PlatformError::Clipboard(format!("OpenClipboard: {e}")))?;
        }
        Ok(Self)
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// 单次剪贴板事务同时写入 CF_DIBV5（兼容传统软件）与 PNG（保留透明通道）。
pub fn write_image_to_clipboard(frame: &CapturedFrame) -> Result<(), PlatformError> {
    let dibv5 = build_dibv5_bytes(frame);
    let png_bytes = frame.encode_png()?;
    let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) };

    let _guard = ClipboardGuard::open()?;
    unsafe {
        EmptyClipboard().map_err(|e| PlatformError::Clipboard(format!("EmptyClipboard: {e}")))?;
    }

    set_clipboard_bytes(CF_DIBV5, &dibv5)?;
    if png_format != 0 {
        set_clipboard_bytes(png_format, &png_bytes)?;
    }

    Ok(())
}

pub fn write_text_to_clipboard(text: &str) -> Result<(), PlatformError> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };

    let _guard = ClipboardGuard::open()?;
    unsafe {
        EmptyClipboard().map_err(|e| PlatformError::Clipboard(format!("EmptyClipboard: {e}")))?;
    }
    set_clipboard_bytes(CF_UNICODETEXT, bytes)
}

/// 构造 `CF_HDROP` 剪贴板数据：`DROPFILES` 头 + UTF-16 路径（NUL 分隔、末尾额外 NUL）。
///
/// 纯函数，空列表返回空 `Vec`；供测试与 [`write_files_to_clipboard`] 共用。
pub fn build_hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;

    if paths.is_empty() {
        return Vec::new();
    }

    let mut wide: Vec<u16> = Vec::new();
    for path in paths {
        wide.extend(path.as_os_str().encode_wide());
        wide.push(0);
    }
    wide.push(0);

    let header = size_of::<DROPFILES>();
    let drop = DROPFILES {
        pFiles: header as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: BOOL(0),
        fWide: BOOL(1),
    };
    let header_bytes =
        unsafe { std::slice::from_raw_parts(&drop as *const DROPFILES as *const u8, header) };

    let mut bytes = Vec::with_capacity(header + wide.len() * 2);
    bytes.extend_from_slice(header_bytes);
    for unit in wide {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// 把文件路径以 `CF_HDROP` 写入剪贴板，可被资源管理器 / 飞书 / 微信粘贴为文件。
pub fn write_files_to_clipboard(paths: &[PathBuf]) -> Result<(), PlatformError> {
    if paths.is_empty() {
        return Err(PlatformError::Clipboard("没有可复制的文件".into()));
    }
    let data = build_hdrop_bytes(paths);
    let _guard = ClipboardGuard::open()?;
    unsafe {
        EmptyClipboard().map_err(|e| PlatformError::Clipboard(format!("EmptyClipboard: {e}")))?;
    }
    set_clipboard_bytes(CF_HDROP, &data)
}

/// 读取剪贴板内容（优先位图，其次 Unicode 文本），用于一键贴图。
pub fn read_clipboard_content() -> Result<Option<ClipboardContent>, PlatformError> {
    let _guard = ClipboardGuard::open()?;

    if unsafe { IsClipboardFormatAvailable(CF_DIBV5) }.is_ok() {
        if let Some(frame) = read_dib_format(CF_DIBV5) {
            return Ok(Some(ClipboardContent::Image(frame)));
        }
    }
    if unsafe { IsClipboardFormatAvailable(CF_DIB) }.is_ok() {
        if let Some(frame) = read_dib_format(CF_DIB) {
            return Ok(Some(ClipboardContent::Image(frame)));
        }
    }
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_ok() {
        if let Some(text) = read_unicode_text() {
            if !text.trim().is_empty() {
                return Ok(Some(ClipboardContent::Text(text)));
            }
        }
    }

    Ok(None)
}

fn read_unicode_text() -> Option<String> {
    unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
        let hmem = HGLOBAL(handle.0);
        let size = GlobalSize(hmem);
        if size < 2 {
            return None;
        }
        let ptr = GlobalLock(hmem) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr, size / 2);
        let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let text = String::from_utf16_lossy(&slice[..len]);
        let _ = GlobalUnlock(hmem);
        Some(text)
    }
}

fn read_dib_format(format: u32) -> Option<CapturedFrame> {
    unsafe {
        let handle = GetClipboardData(format).ok()?;
        let hmem = HGLOBAL(handle.0);
        let total_size = GlobalSize(hmem);
        if total_size < size_of::<BITMAPINFOHEADER>() {
            return None;
        }
        let ptr = GlobalLock(hmem) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let result = parse_dib_bytes(std::slice::from_raw_parts(ptr, total_size));
        let _ = GlobalUnlock(hmem);
        result
    }
}

fn parse_dib_bytes(bytes: &[u8]) -> Option<CapturedFrame> {
    if bytes.len() < size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let header = unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const BITMAPINFOHEADER) };
    let width = header.biWidth;
    let height = header.biHeight.unsigned_abs() as usize;
    if width <= 0 || height == 0 || width > 16384 || height > 16384 {
        return None;
    }
    let width = width as usize;
    let bpp = header.biBitCount;
    if bpp != 24 && bpp != 32 {
        return None;
    }
    let top_down = header.biHeight < 0;

    let mut pixel_offset = header.biSize as usize;
    if header.biCompression == BI_BITFIELDS.0
        && header.biSize as usize == size_of::<BITMAPINFOHEADER>()
    {
        pixel_offset += 12;
    }
    if header.biCompression != BI_RGB.0 && header.biCompression != BI_BITFIELDS.0 {
        return None;
    }

    let src_stride = (width * bpp as usize).div_ceil(32) * 4;
    if pixel_offset + src_stride * height > bytes.len() {
        return None;
    }
    let pixels = &bytes[pixel_offset..];
    let mut bgra = vec![0u8; width * height * 4];

    for y in 0..height {
        let src_row = if top_down { y } else { height - 1 - y };
        let src = &pixels[src_row * src_stride..src_row * src_stride + width * (bpp as usize / 8)];
        let dst = &mut bgra[y * width * 4..(y + 1) * width * 4];

        if bpp == 32 {
            for (s, d) in src
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<4>().0.iter_mut())
            {
                *d = [s[0], s[1], s[2], 255];
            }
        } else {
            for (s, d) in src
                .as_chunks::<3>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<4>().0.iter_mut())
            {
                *d = [s[0], s[1], s[2], 255];
            }
        }
    }

    CapturedFrame::new(PhysicalRect::new(0, 0, width as u32, height as u32), bgra).ok()
}

fn set_clipboard_bytes(format: u32, data: &[u8]) -> Result<(), PlatformError> {
    unsafe {
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, data.len())
            .map_err(|e| PlatformError::Clipboard(format!("GlobalAlloc: {e}")))?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return Err(PlatformError::Clipboard("GlobalLock returned null".into()));
        }
        copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
        let _ = GlobalUnlock(hmem);

        // SetClipboardData 成功后内存所有权移交系统，仅失败时手动释放。
        if SetClipboardData(format, HANDLE(hmem.0)).is_err() {
            let _ = GlobalFree(hmem);
            return Err(PlatformError::Clipboard(format!(
                "SetClipboardData failed for format {format}"
            )));
        }
    }
    Ok(())
}

fn build_dibv5_bytes(frame: &CapturedFrame) -> Vec<u8> {
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    let stride = width * 4;
    let pixel_bytes = stride * height;

    let header = BITMAPV5HEADER {
        bV5Size: size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: frame.width() as i32,
        bV5Height: frame.height() as i32,
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: pixel_bytes as u32,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        bV5CSType: LCS_SRGB,
        bV5Intent: LCS_GM_IMAGES as u32,
        ..Default::default()
    };

    let header_bytes = unsafe {
        std::slice::from_raw_parts(
            &header as *const BITMAPV5HEADER as *const u8,
            size_of::<BITMAPV5HEADER>(),
        )
    };

    let mut out = Vec::with_capacity(header_bytes.len() + pixel_bytes);
    out.extend_from_slice(header_bytes);

    // 采用自底向上行序，确保老版本 Win32 程序正确解析 DIBV5 位图。
    for row in (0..height).rev() {
        let start = row * stride;
        for &[b, g, r, _] in frame.bgra[start..start + stride].as_chunks::<4>().0 {
            out.extend_from_slice(&[b, g, r, 255]);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStrExt;

    const HEADER_LEN: usize = 20;

    fn header_u32(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"))
    }

    fn payload_units(bytes: &[u8]) -> Vec<u16> {
        bytes[HEADER_LEN..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| u16::from_le_bytes(*chunk))
            .collect()
    }

    #[test]
    fn build_hdrop_bytes_empty_list_returns_empty() {
        assert!(build_hdrop_bytes(&[]).is_empty());
    }

    #[test]
    fn build_hdrop_bytes_single_path_header_and_utf16_payload() {
        assert_eq!(size_of::<DROPFILES>(), HEADER_LEN);
        let path = PathBuf::from(r"C:\shots\one.png");
        let bytes = build_hdrop_bytes(std::slice::from_ref(&path));

        assert_eq!(header_u32(&bytes, 0), HEADER_LEN as u32); // pFiles 偏移
        assert_eq!(header_u32(&bytes, 4), 0); // pt.x
        assert_eq!(header_u32(&bytes, 8), 0); // pt.y
        assert_eq!(header_u32(&bytes, 12), 0); // fNC = FALSE
        assert_eq!(header_u32(&bytes, 16), 1); // fWide = TRUE

        let mut expected: Vec<u16> = path.as_os_str().encode_wide().collect();
        expected.push(0);
        expected.push(0);
        assert_eq!(payload_units(&bytes), expected);
        assert_eq!(bytes.len(), HEADER_LEN + expected.len() * 2);
        assert_eq!(&bytes[bytes.len() - 4..], &[0, 0, 0, 0]);
    }

    #[test]
    fn build_hdrop_bytes_multiple_paths_split_by_nul_and_end_with_double_nul() {
        let first = PathBuf::from(r"C:\shots\first.png");
        let second = PathBuf::from(r"C:\shots\second shot.jpg");
        let bytes = build_hdrop_bytes(&[first.clone(), second.clone()]);

        assert_eq!(header_u32(&bytes, 0), HEADER_LEN as u32);
        assert_eq!(header_u32(&bytes, 16), 1);

        let mut expected: Vec<u16> = first.as_os_str().encode_wide().collect();
        expected.push(0);
        expected.extend(second.as_os_str().encode_wide());
        expected.push(0);
        expected.push(0);
        let units = payload_units(&bytes);
        assert_eq!(units, expected);
        assert_eq!(bytes.len(), HEADER_LEN + expected.len() * 2);

        let nul_positions: Vec<usize> = units
            .iter()
            .enumerate()
            .filter_map(|(idx, unit)| (*unit == 0).then_some(idx))
            .collect();
        assert_eq!(nul_positions.len(), 3);
        assert_eq!(
            &nul_positions[1..],
            &[units.len() - 2, units.len() - 1],
            "末尾应为双 NUL"
        );
        assert_ne!(units[units.len() - 3], 0);
    }

    #[test]
    fn build_hdrop_bytes_encodes_chinese_paths_as_utf16() {
        let path = PathBuf::from(r"C:\截图\测试 图片.png");
        let bytes = build_hdrop_bytes(std::slice::from_ref(&path));

        let units = payload_units(&bytes);
        let mut expected: Vec<u16> = path.as_os_str().encode_wide().collect();
        expected.push(0);
        expected.push(0);
        assert_eq!(units, expected);
        assert!(units.contains(&('截' as u16)));
        assert!(units.contains(&('图' as u16)));
        assert_eq!(
            String::from_utf16(&units[..units.len() - 2]).expect("valid utf16"),
            r"C:\截图\测试 图片.png"
        );
        assert_eq!(bytes.len(), HEADER_LEN + units.len() * 2);
        assert_eq!(&bytes[bytes.len() - 4..], &[0, 0, 0, 0]);
    }
}
