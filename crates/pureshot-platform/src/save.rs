use std::mem::size_of;
use std::path::{Path, PathBuf};

use pureshot_core::{CapturedFrame, PhysicalPoint, PhysicalRect, PngCompressionLevel};
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR, VARIANT};
#[cfg(windows)]
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Foundation::{HGLOBAL, HWND, RPC_E_CHANGED_MODE};
#[cfg(windows)]
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
    GUID_WICPixelFormat32bppBGRA, IWICBitmapFrameEncode, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapEncoderNoCache, WICBitmapPaletteTypeMedianCut,
    WICDecodeMetadataCacheOnDemand, WICRect,
};
#[cfg(windows)]
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, IPropertyBag2, PROPBAG2,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
#[cfg(windows)]
use windows::Win32::System::Com::{STREAM_SEEK_END, STREAM_SEEK_SET};
use windows::Win32::System::SystemInformation::GetLocalTime;
#[cfg(windows)]
use windows::Win32::System::Variant::VT_R4;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM,
    FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};

use crate::error::PlatformError;

/// 支持的静态图片导出格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageFileFormat {
    #[default]
    Png,
    Jpeg,
    Bmp,
}

impl ImageFileFormat {
    /// 解析配置键（`"png"`/`"jpeg"`/`"bmp"`，大小写不敏感），未知值回退 PNG。
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "jpeg" => Self::Jpeg,
            "bmp" => Self::Bmp,
            _ => Self::Png,
        }
    }

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Bmp => "bmp",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Bmp => "bmp",
        }
    }

    /// 保存对话框过滤器（Windows `OPENFILENAMEW.lpstrFilter` 要求的双 NUL 结尾格式）。
    pub const fn filter(self) -> &'static str {
        match self {
            Self::Png => "PNG Image (*.png)\0*.png\0All Files (*.*)\0*.*\0\0",
            Self::Jpeg => "JPEG Image (*.jpg;*.jpeg)\0*.jpg;*.jpeg\0All Files (*.*)\0*.*\0\0",
            Self::Bmp => "BMP Image (*.bmp)\0*.bmp\0All Files (*.*)\0*.*\0\0",
        }
    }
}

const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_IMAGE_PIXELS: u64 = 100_000_000;

pub fn save_png_with_dialog(
    owner: HWND,
    frame: &CapturedFrame,
) -> Result<Option<PathBuf>, PlatformError> {
    save_png_with_dialog_named(owner, frame, None)
}

/// 同 [`save_png_with_dialog`]，但允许调用方提供默认文件名（例如截图命名模板）。
pub fn save_png_with_dialog_named(
    owner: HWND,
    frame: &CapturedFrame,
    default_name: Option<&str>,
) -> Result<Option<PathBuf>, PlatformError> {
    save_image_with_dialog_named(
        owner,
        frame,
        ImageFileFormat::Png,
        90,
        PngCompressionLevel::Balanced,
        default_name,
    )
}

/// 按指定格式编码帧为图片文件字节（PNG/BMP 走 `pureshot-core` 纯编码，JPEG 走 WIC）。
pub fn encode_image_file(
    frame: &CapturedFrame,
    format: ImageFileFormat,
    jpeg_quality: u8,
    png_level: PngCompressionLevel,
) -> Result<Vec<u8>, PlatformError> {
    match format {
        ImageFileFormat::Png => Ok(frame.encode_png_with_level(png_level)?),
        ImageFileFormat::Jpeg => encode_jpeg(frame, jpeg_quality),
        ImageFileFormat::Bmp => Ok(frame.encode_bmp()),
    }
}

/// WIC JPEG 编码：质量 clamp 到 1..=100；透明像素按白底合成（`c' = c*a + 255*(1-a)`）。
///
/// 返回完整 JPEG 字节流（以 `FF D8` 开头、`FF D9` 结尾）。
#[cfg(windows)]
pub fn encode_jpeg(frame: &CapturedFrame, quality: u8) -> Result<Vec<u8>, PlatformError> {
    let quality = quality.clamp(1, 100);
    let width = frame.width();
    let height = frame.height();
    if width == 0 || height == 0 {
        return Err(PlatformError::Image("JPEG 编码失败：图片尺寸为 0".into()));
    }

    // 白底合成并转换为 24bpp BGR（JPEG 无 alpha 通道）。
    let mut bgr = Vec::with_capacity(width as usize * height as usize * 3);
    for &[b, g, r, a] in frame.bgra.as_chunks::<4>().0 {
        let alpha = a as u32;
        let inverse = 255 - alpha;
        let blend = |c: u8| -> u8 { (((c as u32 * alpha) + (255 * inverse) + 127) / 255) as u8 };
        bgr.push(blend(b));
        bgr.push(blend(g));
        bgr.push(blend(r));
    }

    let _com = ComGuard::init()?;

    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| image_error("JPEG 编码失败：无法创建 WIC 工厂", e))?;

    let output_stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }
        .map_err(|e| image_error("JPEG 编码失败：无法创建输出流", e))?;
    let wic_stream = unsafe { factory.CreateStream() }
        .map_err(|e| image_error("JPEG 编码失败：无法创建 WIC 流", e))?;
    unsafe { wic_stream.InitializeFromIStream(&output_stream) }
        .map_err(|e| image_error("JPEG 编码失败：无法初始化 WIC 流", e))?;

    let encoder = unsafe { factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null()) }
        .map_err(|e| image_error("JPEG 编码失败：无法创建 JPEG 编码器", e))?;
    unsafe { encoder.Initialize(&wic_stream, WICBitmapEncoderNoCache) }
        .map_err(|e| image_error("JPEG 编码失败：无法初始化 JPEG 编码器", e))?;

    let mut frame_encode: Option<IWICBitmapFrameEncode> = None;
    let mut encoder_options: Option<IPropertyBag2> = None;
    unsafe { encoder.CreateNewFrame(&mut frame_encode, &mut encoder_options) }
        .map_err(|e| image_error("JPEG 编码失败：无法创建编码帧", e))?;
    let frame_encode = frame_encode
        .ok_or_else(|| PlatformError::Image("JPEG 编码失败：编码器未返回编码帧".into()))?;
    let encoder_options = encoder_options
        .ok_or_else(|| PlatformError::Image("JPEG 编码失败：编码器未返回属性集".into()))?;

    // 写入 JPEG 质量：ImageQuality 为 VT_R4，取值 0.0..=1.0。
    let mut property_name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
    let property_bag = PROPBAG2 {
        dwType: 1, // PROPBAG2_TYPE_DATA
        vt: VT_R4,
        cfType: 0,
        dwHint: 0,
        pstrName: PWSTR(property_name.as_mut_ptr()),
        clsid: GUID::zeroed(),
    };
    let quality_value = VARIANT::from(quality as f32 / 100.0);
    unsafe { encoder_options.Write(1, &property_bag, &quality_value) }
        .map_err(|e| image_error("JPEG 编码失败：无法写入质量参数", e))?;

    unsafe { frame_encode.Initialize(&encoder_options) }
        .map_err(|e| image_error("JPEG 编码失败：无法初始化编码帧", e))?;
    unsafe { frame_encode.SetSize(width, height) }
        .map_err(|e| image_error("JPEG 编码失败：无法设置尺寸", e))?;

    let mut pixel_format = GUID_WICPixelFormat24bppBGR;
    unsafe { frame_encode.SetPixelFormat(&mut pixel_format) }
        .map_err(|e| image_error("JPEG 编码失败：无法设置像素格式", e))?;
    if pixel_format != GUID_WICPixelFormat24bppBGR {
        return Err(PlatformError::Image(
            "JPEG 编码失败：WIC 不支持 24bpp BGR 输出格式".into(),
        ));
    }

    let stride = width * 3;
    unsafe { frame_encode.WritePixels(height, stride, &bgr) }
        .map_err(|e| image_error("JPEG 编码失败：写入像素失败", e))?;
    unsafe { frame_encode.Commit() }
        .map_err(|e| image_error("JPEG 编码失败：提交编码帧失败", e))?;
    unsafe { encoder.Commit() }.map_err(|e| image_error("JPEG 编码失败：提交编码器失败", e))?;

    // 从内存输出流读取最终 JPEG 字节。
    let mut len = 0u64;
    unsafe { output_stream.Seek(0, STREAM_SEEK_END, Some(&mut len as *mut u64)) }
        .map_err(|e| image_error("JPEG 编码失败：读取输出流长度失败", e))?;
    unsafe { output_stream.Seek(0, STREAM_SEEK_SET, None) }
        .map_err(|e| image_error("JPEG 编码失败：定位输出流失败", e))?;
    let mut out = vec![0u8; len as usize];
    let mut read = 0u32;
    if !out.is_empty() {
        let hr = unsafe {
            output_stream.Read(
                out.as_mut_ptr().cast(),
                out.len() as u32,
                Some(&mut read as *mut u32),
            )
        };
        hr.ok()
            .map_err(|e| image_error("JPEG 编码失败：读取输出数据失败", e))?;
    }
    out.truncate(read as usize);
    if out.is_empty() {
        return Err(PlatformError::Image("JPEG 编码失败：编码结果为空".into()));
    }
    Ok(out)
}

/// 无对话框写文件：先按格式编码，再写入目标路径（父目录创建由调用方负责）。
pub fn save_frame_to_path(
    path: &Path,
    frame: &CapturedFrame,
    format: ImageFileFormat,
    jpeg_quality: u8,
    png_level: PngCompressionLevel,
) -> Result<(), PlatformError> {
    let bytes = encode_image_file(frame, format, jpeg_quality, png_level)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// 保存对话框：默认文件名扩展名跟随所选格式，按所选格式编码写出；取消返回 `Ok(None)`。
pub fn save_image_with_dialog_named(
    owner: HWND,
    frame: &CapturedFrame,
    format: ImageFileFormat,
    jpeg_quality: u8,
    png_level: PngCompressionLevel,
    default_name: Option<&str>,
) -> Result<Option<PathBuf>, PlatformError> {
    let default_name = default_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| default_name_with_format(name, format))
        .unwrap_or_else(|| default_filename_for(format));
    let mut file_buf = vec![0u16; 1024];
    let encoded_name: Vec<u16> = default_name.encode_utf16().collect();
    let copy_len = encoded_name.len().min(file_buf.len() - 1);
    file_buf[..copy_len].copy_from_slice(&encoded_name[..copy_len]);

    let filter: Vec<u16> = format.filter().encode_utf16().collect();
    let def_ext: Vec<u16> = format
        .extension()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let init_dir = default_pictures_dir();
    let init_dir_wide: Option<Vec<u16>> = init_dir.as_ref().map(|p| {
        p.to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    });

    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrInitialDir: init_dir_wide
            .as_ref()
            .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST,
        ..Default::default()
    };

    let accepted = unsafe { GetSaveFileNameW(&mut ofn).as_bool() };
    if !accepted {
        return Ok(None);
    }

    let len = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    let path = PathBuf::from(String::from_utf16_lossy(&file_buf[..len]));
    save_frame_to_path(&path, frame, format, jpeg_quality, png_level)?;
    Ok(Some(path))
}

/// 用 WIC 解码本地图片文件（PNG/JPEG/BMP）为 BGRA `CapturedFrame`（bounds 从 `(0, 0)` 开始）。
///
/// 限制宽高 `<= 16384` 且像素总数 `<= 100_000_000`；坏文件/不存在/超限返回明确错误文本。
/// WIC 解码失败且文件为 PNG 时回退到 [`CapturedFrame::decode_png`]。
#[cfg(windows)]
pub fn decode_image_file(path: &Path) -> Result<CapturedFrame, PlatformError> {
    if !path.exists() {
        return Err(PlatformError::Image(format!(
            "图片文件不存在：{}",
            path.display()
        )));
    }
    if !path.is_file() {
        return Err(PlatformError::Image(format!(
            "不是有效的图片文件：{}",
            path.display()
        )));
    }

    match decode_image_with_wic(path) {
        Ok(frame) => Ok(frame),
        Err(WicDecodeError::InvalidDimensions(message)) => Err(PlatformError::Image(message)),
        Err(WicDecodeError::Wic(wic_message)) => match decode_png_fallback(path) {
            Ok(Some(frame)) => Ok(frame),
            Ok(None) => Err(PlatformError::Image(format!(
                "无法解码图片 {}：{wic_message}",
                path.display()
            ))),
            Err(fallback_message) => Err(PlatformError::Image(format!(
                "无法解码图片 {}：{wic_message}；PNG 回退失败：{fallback_message}",
                path.display()
            ))),
        },
    }
}

/// 弹出 Windows 原生现代化文件夹选择对话框（`IFileOpenDialog` + `FOS_PICKFOLDERS`）。
pub fn pick_folder_dialog(owner: HWND, title: &str, initial_dir: Option<&Path>) -> Option<PathBuf> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr.is_ok();
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            return None;
        }

        let result = (|| -> Option<PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                .ok()?;
            let title_h = HSTRING::from(title);
            let _ = dialog.SetTitle(&title_h);
            if let Some(dir) = initial_dir.filter(|p| p.is_dir()) {
                let dir_h = HSTRING::from(dir.as_os_str());
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&dir_h, None) {
                    let _ = dialog.SetFolder(&item);
                }
            }
            if dialog.Show(owner).is_err() {
                return None;
            }
            let item = dialog.GetResult().ok()?;
            let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path_str = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0 as *const _));
            path_str.map(PathBuf::from)
        })();

        if should_uninit {
            CoUninitialize();
        }
        result
    }
}

/// 弹出 Windows 原生文件选择对话框（`filter` 使用双 `\0` 结尾，如 `"可执行文件 (*.exe)\0*.exe\0所有文件 (*.*)\0*.*\0\0"`）。
pub fn pick_file_dialog(
    owner: HWND,
    title: &str,
    filter: &str,
    initial_path: Option<&Path>,
) -> Option<PathBuf> {
    let mut file_buf = vec![0u16; 1024];
    let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let filter_wide: Vec<u16> = filter.encode_utf16().collect();
    let init_dir = initial_path.and_then(|p| {
        if p.is_dir() {
            Some(p.to_path_buf())
        } else {
            p.parent().filter(|par| par.is_dir()).map(Path::to_path_buf)
        }
    });
    let init_dir_wide: Option<Vec<u16>> = init_dir.as_ref().map(|p| {
        p.to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    });

    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter_wide.as_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrInitialDir: init_dir_wide
            .as_ref()
            .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        lpstrTitle: PCWSTR(title_wide.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    if !unsafe { GetOpenFileNameW(&mut ofn).as_bool() } {
        return None;
    }
    let len = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    Some(PathBuf::from(String::from_utf16_lossy(&file_buf[..len])))
}

/// 弹出 Windows 原生文件保存对话框（用于配置备份导出等）。
pub fn save_file_dialog(
    owner: HWND,
    title: &str,
    filter: &str,
    def_ext: &str,
    default_name: &str,
    initial_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut file_buf = vec![0u16; 1024];
    let encoded_name: Vec<u16> = default_name.encode_utf16().collect();
    let copy_len = encoded_name.len().min(file_buf.len() - 1);
    file_buf[..copy_len].copy_from_slice(&encoded_name[..copy_len]);

    let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let filter_wide: Vec<u16> = filter.encode_utf16().collect();
    let def_ext_wide: Vec<u16> = def_ext.encode_utf16().chain(std::iter::once(0)).collect();
    let init_dir_wide: Option<Vec<u16>> = initial_dir.filter(|p| p.is_dir()).map(|p| {
        p.to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    });

    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter_wide.as_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrInitialDir: init_dir_wide
            .as_ref()
            .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        lpstrTitle: PCWSTR(title_wide.as_ptr()),
        lpstrDefExt: PCWSTR(def_ext_wide.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST,
        ..Default::default()
    };

    if !unsafe { GetSaveFileNameW(&mut ofn).as_bool() } {
        return None;
    }
    let len = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    Some(PathBuf::from(String::from_utf16_lossy(&file_buf[..len])))
}

/// 返回当前本地时间的可读时间戳字符串（`YYYY-MM-DD_HH-MM-SS`），适合自动保存截图文件名。
pub fn local_datetime_stamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

fn default_filename_for(format: ImageFileFormat) -> String {
    format!("PureShot_{}.{}", local_datetime_stamp(), format.extension())
}

fn default_name_with_format(name: &str, format: ImageFileFormat) -> String {
    Path::new(name)
        .with_extension(format.extension())
        .to_string_lossy()
        .into_owned()
}

fn default_pictures_dir() -> Option<PathBuf> {
    let profile = std::env::var_os("USERPROFILE")?;
    let pictures = PathBuf::from(profile).join("Pictures");
    pictures.is_dir().then_some(pictures)
}

fn validate_image_dimensions(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err(format!("图片尺寸无效：{width}x{height}"));
    }
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(format!(
            "图片尺寸超过上限：{width}x{height}，最大支持 {MAX_IMAGE_DIMENSION}x{MAX_IMAGE_DIMENSION}"
        ));
    }
    let pixels = width as u64 * height as u64;
    if pixels > MAX_IMAGE_PIXELS {
        return Err(format!(
            "图片像素总数超过上限：{width}x{height}（{pixels} 像素），最大支持 {MAX_IMAGE_PIXELS} 像素"
        ));
    }
    Ok(())
}

/// WIC 解码或 PNG 纯 Rust 回退：WIC 失败时仅对 PNG 尝试回退。
fn decode_png_fallback(path: &Path) -> Result<Option<CapturedFrame>, String> {
    const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    let bytes = std::fs::read(path).map_err(|e| format!("读取图片文件失败：{e}"))?;
    if bytes.len() < 24 || bytes[..8] != PNG_SIGNATURE || &bytes[12..16] != b"IHDR" {
        return Ok(None);
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().expect("PNG IHDR width"));
    let height = u32::from_be_bytes(bytes[20..24].try_into().expect("PNG IHDR height"));
    validate_image_dimensions(width, height)?;
    let frame = CapturedFrame::decode_png(PhysicalPoint::new(0, 0), &bytes)
        .ok_or_else(|| "PNG 文件已损坏或包含不支持的像素格式".to_string())?;
    Ok(Some(frame))
}

#[cfg(windows)]
struct ComGuard {
    should_uninit: bool,
}

#[cfg(windows)]
impl ComGuard {
    fn init() -> Result<Self, PlatformError> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let should_uninit = hr.is_ok();
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            return Err(PlatformError::Image(format!(
                "WIC 初始化失败：CoInitializeEx 返回 0x{:08X}",
                hr.0
            )));
        }
        Ok(Self { should_uninit })
    }
}

#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[cfg(windows)]
fn image_error(context: &str, err: impl std::fmt::Display) -> PlatformError {
    PlatformError::Image(format!("{context}（{err}）"))
}

#[cfg(windows)]
enum WicDecodeError {
    InvalidDimensions(String),
    Wic(String),
}

#[cfg(windows)]
fn decode_image_with_wic(path: &Path) -> Result<CapturedFrame, WicDecodeError> {
    use std::os::windows::ffi::OsStrExt;

    let _com = ComGuard::init().map_err(|e| WicDecodeError::Wic(e.to_string()))?;

    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| WicDecodeError::Wic(format!("无法创建 WIC 工厂（{e}）")))?;

    let wide_path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let decoder = unsafe {
        factory.CreateDecoderFromFilename(
            PCWSTR(wide_path.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
    }
    .map_err(|e| WicDecodeError::Wic(format!("无法打开图片（{e}）")))?;

    let frame = unsafe { decoder.GetFrame(0) }
        .map_err(|e| WicDecodeError::Wic(format!("无法读取图片帧（{e}）")))?;

    let mut width = 0u32;
    let mut height = 0u32;
    unsafe { frame.GetSize(&mut width, &mut height) }
        .map_err(|e| WicDecodeError::Wic(format!("无法读取图片尺寸（{e}）")))?;
    validate_image_dimensions(width, height).map_err(WicDecodeError::InvalidDimensions)?;

    let converter = unsafe { factory.CreateFormatConverter() }
        .map_err(|e| WicDecodeError::Wic(format!("无法创建像素格式转换器（{e}）")))?;
    unsafe {
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeMedianCut,
        )
    }
    .map_err(|e| WicDecodeError::Wic(format!("无法转换图片像素格式（{e}）")))?;

    let stride = width * 4;
    let mut bgra = vec![0u8; stride as usize * height as usize];
    let rect = WICRect {
        X: 0,
        Y: 0,
        Width: width as i32,
        Height: height as i32,
    };
    unsafe { converter.CopyPixels(&rect, stride, &mut bgra) }
        .map_err(|e| WicDecodeError::Wic(format!("无法读取图片像素（{e}）")))?;

    CapturedFrame::new(PhysicalRect::new(0, 0, width, height), bgra)
        .map_err(|e| WicDecodeError::Wic(format!("图片解码结果无效（{e}）")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../.temp")
                .join(format!(
                    "pureshot-platform-{tag}-{}-{counter}",
                    std::process::id()
                ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn solid_frame(width: u32, height: u32, bgra: [u8; 4]) -> CapturedFrame {
        let mut data = Vec::with_capacity(width as usize * height as usize * 4);
        for _ in 0..width * height {
            data.extend_from_slice(&bgra);
        }
        CapturedFrame::new(PhysicalRect::new(0, 0, width, height), data).expect("valid frame")
    }

    fn noisy_frame(width: u32, height: u32) -> CapturedFrame {
        let mut state: u32 = 0x1234_5678;
        let mut data = Vec::with_capacity(width as usize * height as usize * 4);
        for _ in 0..width * height {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let b = (state >> 24) as u8;
            let g = (state >> 16) as u8;
            let r = (state >> 8) as u8;
            data.extend_from_slice(&[b, g, r, 255]);
        }
        CapturedFrame::new(PhysicalRect::new(0, 0, width, height), data).expect("valid frame")
    }

    fn patterned_frame(width: u32, height: u32, vary_alpha: bool) -> CapturedFrame {
        let mut data = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                let b = ((x * 37 + y * 11 + 5) % 256) as u8;
                let g = ((x * 13 + y * 41 + 9) % 256) as u8;
                let r = ((x * 29 + y * 17 + 3) % 256) as u8;
                let a = if vary_alpha {
                    1 + ((x * 53 + y * 29) % 255) as u8
                } else {
                    255
                };
                data.extend_from_slice(&[b, g, r, a]);
            }
        }
        CapturedFrame::new(PhysicalRect::new(0, 0, width, height), data).expect("valid frame")
    }

    #[test]
    fn image_file_format_keys_extensions_and_filters() {
        assert_eq!(ImageFileFormat::default(), ImageFileFormat::Png);
        assert_eq!(ImageFileFormat::from_key("png"), ImageFileFormat::Png);
        assert_eq!(ImageFileFormat::from_key("jpeg"), ImageFileFormat::Jpeg);
        assert_eq!(ImageFileFormat::from_key(" JPEG "), ImageFileFormat::Jpeg);
        assert_eq!(ImageFileFormat::from_key("bmp"), ImageFileFormat::Bmp);
        assert_eq!(ImageFileFormat::from_key("unknown"), ImageFileFormat::Png);
        assert_eq!(ImageFileFormat::from_key(""), ImageFileFormat::Png);

        assert_eq!(ImageFileFormat::Png.as_key(), "png");
        assert_eq!(ImageFileFormat::Jpeg.as_key(), "jpeg");
        assert_eq!(ImageFileFormat::Bmp.as_key(), "bmp");

        assert_eq!(ImageFileFormat::Png.extension(), "png");
        assert_eq!(ImageFileFormat::Jpeg.extension(), "jpg");
        assert_eq!(ImageFileFormat::Bmp.extension(), "bmp");

        let cases = [
            (ImageFileFormat::Png, "*.png"),
            (ImageFileFormat::Jpeg, "*.jpg;*.jpeg"),
            (ImageFileFormat::Bmp, "*.bmp"),
        ];
        for (format, pattern) in cases {
            let filter = format.filter();
            assert!(filter.ends_with("\0\0"), "filter must end with double NUL");
            assert!(filter.contains(pattern), "filter missing {pattern}");
        }
    }

    #[test]
    fn default_name_extension_follows_format() {
        assert_eq!(
            default_name_with_format("shot.png", ImageFileFormat::Jpeg),
            "shot.jpg"
        );
        assert_eq!(
            default_name_with_format("shot.jpeg", ImageFileFormat::Png),
            "shot.png"
        );
        assert_eq!(
            default_name_with_format("shot", ImageFileFormat::Bmp),
            "shot.bmp"
        );
        assert_eq!(
            default_name_with_format("v1.2_shot.jpg", ImageFileFormat::Png),
            "v1.2_shot.png"
        );
    }

    #[test]
    fn validate_image_dimensions_enforces_limits() {
        assert!(validate_image_dimensions(1, 1).is_ok());
        assert!(validate_image_dimensions(16_384, 1).is_ok());
        assert!(validate_image_dimensions(10_000, 10_000).is_ok());
        assert!(validate_image_dimensions(0, 10)
            .unwrap_err()
            .contains("无效"));
        assert!(validate_image_dimensions(10, 0)
            .unwrap_err()
            .contains("无效"));
        assert!(validate_image_dimensions(16_385, 1)
            .unwrap_err()
            .contains("超过上限"));
        assert!(validate_image_dimensions(1, 16_385)
            .unwrap_err()
            .contains("超过上限"));
        assert!(validate_image_dimensions(16_384, 16_384)
            .unwrap_err()
            .contains("超过上限"));
        assert!(validate_image_dimensions(10_000, 10_001)
            .unwrap_err()
            .contains("超过上限"));
    }

    #[test]
    fn encode_image_file_emits_matching_signatures() {
        let frame = solid_frame(5, 3, [10, 20, 30, 255]);
        let png = encode_image_file(
            &frame,
            ImageFileFormat::Png,
            90,
            PngCompressionLevel::Balanced,
        )
        .expect("encode png");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));

        let jpeg = encode_image_file(
            &frame,
            ImageFileFormat::Jpeg,
            90,
            PngCompressionLevel::Balanced,
        )
        .expect("encode jpeg");
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        assert!(jpeg.ends_with(&[0xFF, 0xD9]));

        let bmp = encode_image_file(&frame, ImageFileFormat::Bmp, 90, PngCompressionLevel::Best)
            .expect("encode bmp");
        assert!(bmp.starts_with(b"BM"));

        for level in [
            PngCompressionLevel::Fast,
            PngCompressionLevel::Balanced,
            PngCompressionLevel::Best,
        ] {
            let bytes = encode_image_file(&frame, ImageFileFormat::Png, 90, level)
                .expect("encode png level");
            let decoded = CapturedFrame::decode_png(PhysicalPoint::new(0, 0), &bytes)
                .expect("decode png level");
            assert_eq!(decoded.bgra, frame.bgra);
        }
    }

    #[test]
    fn encode_jpeg_has_soi_eoi_and_quality_changes_size() {
        let frame = noisy_frame(64, 64);
        let low = encode_jpeg(&frame, 20).expect("encode quality 20");
        let high = encode_jpeg(&frame, 95).expect("encode quality 95");
        for bytes in [&low, &high] {
            assert!(bytes.starts_with(&[0xFF, 0xD8]));
            assert!(bytes.ends_with(&[0xFF, 0xD9]));
        }
        assert!(
            high.len() > low.len(),
            "quality 95 = {} bytes, quality 20 = {} bytes",
            high.len(),
            low.len()
        );

        let clamped_low = encode_jpeg(&frame, 0).expect("quality clamp 0 -> 1");
        let clamped_high = encode_jpeg(&frame, 255).expect("quality clamp 255 -> 100");
        assert!(clamped_low.starts_with(&[0xFF, 0xD8]));
        assert!(clamped_low.ends_with(&[0xFF, 0xD9]));
        assert!(clamped_high.starts_with(&[0xFF, 0xD8]));
        assert!(clamped_high.ends_with(&[0xFF, 0xD9]));
        assert!(clamped_high.len() > clamped_low.len());
    }

    #[test]
    fn encode_jpeg_composites_transparency_over_white() {
        let dir = TempDir::new("jpeg-white");

        // 完全透明红色按白底合成 → 接近纯白
        let frame = solid_frame(32, 32, [0, 0, 255, 0]);
        let path = dir.path().join("transparent-red.jpg");
        std::fs::write(
            &path,
            encode_jpeg(&frame, 95).expect("encode transparent red"),
        )
        .expect("write jpeg");
        let decoded = decode_image_file(&path).expect("decode jpeg");
        assert_eq!(decoded.bounds, PhysicalRect::new(0, 0, 32, 32));
        for (x, y) in [(0, 0), (16, 16), (31, 31)] {
            let px = decoded.pixel_at_local(x, y).expect("pixel");
            assert!(
                px.r >= 235 && px.g >= 235 && px.b >= 235,
                "pixel at ({x},{y}) = {px:?}"
            );
            assert_eq!(px.a, 255);
        }

        // 半透明红色按 c' = c*a + 255*(1-a) 合成后接近粉红 (255, 127, 127)
        let half = solid_frame(32, 32, [0, 0, 255, 128]);
        let half_path = dir.path().join("half-red.jpg");
        std::fs::write(
            &half_path,
            encode_jpeg(&half, 98).expect("encode half transparent red"),
        )
        .expect("write half jpeg");
        let half_decoded = decode_image_file(&half_path).expect("decode half jpeg");
        let center = half_decoded.pixel_at_local(16, 16).expect("center pixel");
        assert!(center.r >= 230, "red channel = {}", center.r);
        assert!(
            (100..=155).contains(&center.g),
            "green channel = {}",
            center.g
        );
        assert!(
            (100..=155).contains(&center.b),
            "blue channel = {}",
            center.b
        );
    }

    #[test]
    fn save_and_decode_png_roundtrip_preserves_pixels() {
        let dir = TempDir::new("png-roundtrip");
        let frame = patterned_frame(7, 5, true);
        let path = dir.path().join("roundtrip.png");
        save_frame_to_path(
            &path,
            &frame,
            ImageFileFormat::Png,
            90,
            PngCompressionLevel::Balanced,
        )
        .expect("save png");
        let decoded = decode_image_file(&path).expect("decode png");
        assert_eq!(decoded.bounds, PhysicalRect::new(0, 0, 7, 5));
        assert_eq!(decoded.bgra, frame.bgra);
    }

    #[test]
    fn save_and_decode_bmp_roundtrip_preserves_rgb() {
        let dir = TempDir::new("bmp-roundtrip");
        let frame = patterned_frame(7, 5, false);
        let path = dir.path().join("roundtrip.bmp");
        save_frame_to_path(
            &path,
            &frame,
            ImageFileFormat::Bmp,
            90,
            PngCompressionLevel::Balanced,
        )
        .expect("save bmp");
        let decoded = decode_image_file(&path).expect("decode bmp");
        assert_eq!(decoded.bounds, PhysicalRect::new(0, 0, 7, 5));
        assert_eq!(decoded.bgra.len(), frame.bgra.len());
        for (src, dst) in frame
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .zip(decoded.bgra.as_chunks::<4>().0.iter())
        {
            assert_eq!(&src[..3], &dst[..3]);
            assert_eq!(dst[3], 255);
        }
    }

    #[test]
    fn save_and_decode_jpeg_roundtrip_has_expected_size() {
        let dir = TempDir::new("jpeg-roundtrip");
        let frame = solid_frame(7, 5, [40, 80, 160, 255]);
        let path = dir.path().join("roundtrip.jpg");
        save_frame_to_path(
            &path,
            &frame,
            ImageFileFormat::Jpeg,
            90,
            PngCompressionLevel::Fast,
        )
        .expect("save jpeg");
        let decoded = decode_image_file(&path).expect("decode jpeg");
        assert_eq!(decoded.bounds, PhysicalRect::new(0, 0, 7, 5));
        let center = decoded.pixel_at_local(3, 2).expect("center pixel");
        // 源帧 BGRA = [40, 80, 160, 255]；JPEG 有损，按容差校验通道顺序。
        assert!((25..=55).contains(&center.b), "blue channel = {}", center.b);
        assert!(
            (65..=95).contains(&center.g),
            "green channel = {}",
            center.g
        );
        assert!(
            (145..=175).contains(&center.r),
            "red channel = {}",
            center.r
        );
        assert_eq!(center.a, 255);
    }

    #[test]
    fn decode_image_file_rejects_missing_and_corrupt_files() {
        let dir = TempDir::new("decode-errors");

        let missing = dir.path().join("missing.png");
        let err = decode_image_file(&missing).expect_err("missing file must fail");
        assert!(
            err.to_string().contains("不存在"),
            "unexpected error: {err}"
        );

        let corrupt = dir.path().join("corrupt.png");
        std::fs::write(&corrupt, b"not an image at all").expect("write corrupt");
        let err = decode_image_file(&corrupt).expect_err("corrupt file must fail");
        assert!(
            err.to_string().contains("无法解码"),
            "unexpected error: {err}"
        );

        let corrupt_jpeg = dir.path().join("corrupt.jpg");
        std::fs::write(&corrupt_jpeg, [0xFF, 0xD8, 0x00, 0x01]).expect("write corrupt jpeg");
        assert!(decode_image_file(&corrupt_jpeg).is_err());

        let directory = dir.path().join("folder.png");
        std::fs::create_dir_all(&directory).expect("create dir");
        assert!(decode_image_file(&directory).is_err());
    }

    #[test]
    fn decode_image_file_rejects_oversized_dimensions() {
        let dir = TempDir::new("decode-limit");
        let frame = solid_frame(16_385, 1, [1, 2, 3, 255]);
        let path = dir.path().join("wide.png");
        std::fs::write(&path, frame.encode_png().expect("encode wide png"))
            .expect("write wide png");
        let err = decode_image_file(&path).expect_err("oversized width must fail");
        assert!(
            err.to_string().contains("超过上限"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn decode_png_fallback_handles_png_and_ignores_other_bytes() {
        let dir = TempDir::new("png-fallback");
        let frame = patterned_frame(4, 3, true);
        let png_path = dir.path().join("fallback.png");
        std::fs::write(&png_path, frame.encode_png().expect("encode")).expect("write");
        let decoded = decode_png_fallback(&png_path)
            .expect("fallback decode")
            .expect("png detected");
        assert_eq!(decoded.bgra, frame.bgra);

        let other_path = dir.path().join("other.bin");
        std::fs::write(&other_path, b"not a png").expect("write other");
        assert!(decode_png_fallback(&other_path)
            .expect("read other")
            .is_none());

        let mut fake = Vec::new();
        fake.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        fake.extend_from_slice(&13u32.to_be_bytes());
        fake.extend_from_slice(b"IHDR");
        fake.extend_from_slice(&20_000u32.to_be_bytes());
        fake.extend_from_slice(&20_000u32.to_be_bytes());
        let fake_path = dir.path().join("fake.png");
        std::fs::write(&fake_path, fake).expect("write fake");
        let err = decode_png_fallback(&fake_path).expect_err("oversized fake png must fail");
        assert!(err.contains("超过上限"), "unexpected error: {err}");
    }
}
