//! 单帧抓屏与屏幕录制权限。
//!
//! 采用 Core Graphics 的 `CGDisplayCreateImage`（同步、单帧）作为 MVP 路径；
//! 该 API 在 macOS 14 起标记弃用，官方建议改用 ScreenCaptureKit，后续轮次迁移。

use objc2_core_foundation::CFRetained;
#[allow(deprecated)]
use objc2_core_graphics::{
    CGDisplayCreateImage, CGImage, CGMainDisplayID, CGPreflightScreenCaptureAccess,
    CGRequestScreenCaptureAccess,
};

/// 一次主显示器抓屏结果（像素尺寸，左上原点）。
pub struct Capture {
    pub image: CFRetained<CGImage>,
    pub pixel_width: f64,
    pub pixel_height: f64,
}

/// 是否已有屏幕录制权限（不会弹窗）。
pub fn has_permission() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// 请求屏幕录制权限；首次调用会弹系统授权框，已拒绝时返回 false 不再弹窗。
pub fn request_permission() -> bool {
    CGRequestScreenCaptureAccess()
}

/// 抓取主显示器整屏。无权限或系统拒绝时返回 `None`。
#[allow(deprecated)]
pub fn capture_main_display() -> Option<Capture> {
    let image = CGDisplayCreateImage(CGMainDisplayID())?;
    let pixel_width = CGImage::width(Some(&image)) as f64;
    let pixel_height = CGImage::height(Some(&image)) as f64;
    if pixel_width < 1.0 || pixel_height < 1.0 {
        return None;
    }
    Some(Capture {
        image,
        pixel_width,
        pixel_height,
    })
}
