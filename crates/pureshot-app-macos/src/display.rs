//! 多显示器枚举与坐标。
//!
//! 使用 Core Graphics 的显示列表与显示边界 API。坐标是 Quartz 全局显示空间：
//! 原点在主显示器左上角，x 向右、y 向下，单位为点；显示器可以位于负坐标方向。
//! 像素尺寸取当前显示模式的 `CGDisplayPixelsWide` / `CGDisplayPixelsHigh`，
//! 缩放因子由像素尺寸除以 `CGDisplayBounds` 的点尺寸得到。
//!
//! 壳层（`app.rs`）按鼠标位置选择显示器截图，窗口截图也用这里的坐标查询来源显示器。

#![allow(dead_code)] // 像素尺寸、缩放与主屏标记等字段供后续选区接入使用，暂未被壳层读取。

use objc2::rc::Retained;
use objc2_app_kit::NSScreen;
use objc2_core_graphics::{
    CGDisplayBounds, CGDisplayIsMain, CGDisplayPixelsHigh, CGDisplayPixelsWide, CGError,
    CGGetActiveDisplayList,
};
use objc2_foundation::MainThreadMarker;

/// 一台活动显示器的信息。
#[derive(Clone, Copy, Debug)]
pub struct DisplayInfo {
    /// `CGDirectDisplayID`。
    pub display_id: u32,
    /// 当前模式下的像素宽度。
    pub pixel_width: u32,
    /// 当前模式下的像素高度。
    pub pixel_height: u32,
    /// 显示边界宽度（点）。
    pub point_width: f64,
    /// 显示边界高度（点）。
    pub point_height: f64,
    /// 缩放因子：像素宽度 / 点宽度；点宽度无效时回退 1.0。
    pub scale: f64,
    /// 全局显示坐标原点 x（点）。
    pub origin_x: f64,
    /// 全局显示坐标原点 y（点）。
    pub origin_y: f64,
    /// 是否为主显示器。
    pub is_main: bool,
}

/// 枚举当前所有活动显示器；查询失败时返回空列表。
pub fn active_displays() -> Vec<DisplayInfo> {
    active_display_ids().into_iter().map(display_info).collect()
}

/// 按全局点坐标查找所在显示器；点不在任何活动显示器内时返回 `None`。
///
/// 显示器边界采用左闭右开、上闭下开区间，相邻显示器共享边缘时只命中一台。
pub fn display_for_point(x: f64, y: f64) -> Option<DisplayInfo> {
    active_displays().into_iter().find(|display| {
        contains_point(
            display.origin_x,
            display.origin_y,
            display.point_width,
            display.point_height,
            x,
            y,
        )
    })
}

/// 把 `NSScreen` 设备描述里的 `NSScreenNumber` 转成 `CGDirectDisplayID`。
///
/// 0（`kCGNullDirectDisplay`）不是有效显示器，负数与超出 `u32` 范围的编号同样拒绝。
pub fn display_id_from_screen_number(raw: isize) -> Option<u32> {
    u32::try_from(raw).ok().filter(|id| *id != 0)
}

/// 判断 AppKit 全局坐标点是否落在屏幕 frame 内。
///
/// AppKit 屏幕坐标原点在主屏左下角、y 向上，与 Quartz 显示坐标的 y 方向相反，
/// 但包含规则一致：左/下闭、右/上开，相邻屏幕共享边缘时只命中一台。
pub fn screen_frame_contains_point(
    origin_x: f64,
    origin_y: f64,
    width: f64,
    height: f64,
    x: f64,
    y: f64,
) -> bool {
    contains_point(origin_x, origin_y, width, height, x, y)
}

/// AppKit 全局坐标原点所在屏幕：`NSScreen::screens` 的第一台。
///
/// AppKit 全局坐标原点固定在该屏左下角，与键窗口所在的 `NSScreen::mainScreen`
/// 无关；把 AppKit 坐标换算成 Quartz 全局坐标时，y 轴翻转基准必须用这里的屏幕。
pub(crate) fn primary_screen(mtm: MainThreadMarker) -> Option<Retained<NSScreen>> {
    NSScreen::screens(mtm).firstObject()
}

/// 查询活动显示器 ID 列表。
///
/// `CGGetActiveDisplayList` 需要先问数量再取列表；两次调用之间显示器热插拔可能
/// 让第二次调用报范围错误，这里最多重试一次，仍然失败则返回空列表。
fn active_display_ids() -> Vec<u32> {
    for _ in 0..2 {
        let mut count = 0u32;
        // SAFETY: 允许传空指针查询数量；`count` 是有效的输出指针。
        let error = unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) };
        if error != CGError::Success || count == 0 {
            return Vec::new();
        }
        let mut ids = vec![0u32; count as usize];
        let mut actual = 0u32;
        // SAFETY: `ids` 至少有 `count` 个元素，`actual` 是有效的输出指针。
        let error = unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut actual) };
        if error == CGError::Success {
            ids.truncate(actual.min(count) as usize);
            return ids;
        }
    }
    Vec::new()
}

/// 读取单台显示器的信息。
fn display_info(display_id: u32) -> DisplayInfo {
    let bounds = CGDisplayBounds(display_id);
    let pixel_width = CGDisplayPixelsWide(display_id) as u32;
    let pixel_height = CGDisplayPixelsHigh(display_id) as u32;
    let point_width = bounds.size.width;
    let point_height = bounds.size.height;
    DisplayInfo {
        display_id,
        pixel_width,
        pixel_height,
        point_width,
        point_height,
        scale: scale_from_sizes(pixel_width, point_width),
        origin_x: bounds.origin.x,
        origin_y: bounds.origin.y,
        is_main: CGDisplayIsMain(display_id),
    }
}

/// 由像素宽度与点宽度计算缩放因子；输入无效时回退 1.0，避免除零。
fn scale_from_sizes(pixel: u32, point: f64) -> f64 {
    if pixel == 0 || !point.is_finite() || point <= 0.0 {
        return 1.0;
    }
    f64::from(pixel) / point
}

/// 判断全局点是否落在显示器边界内。
///
/// 采用左闭右开、上闭下开区间：点落在右/下边缘时视为不在该显示器，
/// 这样相邻显示器共享边缘时不会同时命中。宽高非正时一律不命中。
fn contains_point(origin_x: f64, origin_y: f64, width: f64, height: f64, x: f64, y: f64) -> bool {
    if width <= 0.0 || height <= 0.0 {
        return false;
    }
    (origin_x..origin_x + width).contains(&x) && (origin_y..origin_y + height).contains(&y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_from_sizes_matches_retina_ratios() {
        assert_eq!(scale_from_sizes(3840, 1920.0), 2.0);
        assert_eq!(scale_from_sizes(7680, 3840.0), 2.0);
        assert_eq!(scale_from_sizes(1920, 1920.0), 1.0);
        assert_eq!(scale_from_sizes(3000, 2000.0), 1.5);
    }

    #[test]
    fn scale_from_sizes_falls_back_to_one_for_invalid_inputs() {
        assert_eq!(scale_from_sizes(0, 1920.0), 1.0);
        assert_eq!(scale_from_sizes(1920, 0.0), 1.0);
        assert_eq!(scale_from_sizes(1920, -1920.0), 1.0);
        assert_eq!(scale_from_sizes(1920, f64::NAN), 1.0);
        assert_eq!(scale_from_sizes(1920, f64::INFINITY), 1.0);
    }

    #[test]
    fn contains_point_uses_half_open_bounds() {
        // 左/上边界算在显示器内。
        assert!(contains_point(0.0, 0.0, 1920.0, 1080.0, 0.0, 0.0));
        assert!(contains_point(0.0, 0.0, 1920.0, 1080.0, 1919.999, 1079.999));
        assert!(contains_point(0.0, 0.0, 1920.0, 1080.0, 960.0, 540.0));
        // 右/下边界为开区间，避免共享边缘同时命中两台显示器。
        assert!(!contains_point(0.0, 0.0, 1920.0, 1080.0, 1920.0, 540.0));
        assert!(!contains_point(0.0, 0.0, 1920.0, 1080.0, 960.0, 1080.0));
        // 副屏可以位于主屏左侧/上方，原点是负数。
        assert!(contains_point(-1920.0, -200.0, 1920.0, 1080.0, -1.0, 0.0));
        assert!(!contains_point(-1920.0, -200.0, 1920.0, 1080.0, 0.0, 0.0));
        // 宽高非正、坐标非有限值都不命中。
        assert!(!contains_point(0.0, 0.0, 0.0, 1080.0, 0.0, 0.0));
        assert!(!contains_point(0.0, 0.0, 1920.0, -1.0, 0.0, 0.0));
        assert!(!contains_point(0.0, 0.0, 1920.0, 1080.0, f64::NAN, 0.0));
    }

    #[test]
    fn display_id_from_screen_number_rejects_invalid_values() {
        assert_eq!(display_id_from_screen_number(1), Some(1));
        assert_eq!(
            display_id_from_screen_number(u32::MAX as isize),
            Some(u32::MAX)
        );
        // 0 是 kCGNullDirectDisplay，负数与超出 u32 的编号都不是有效显示器。
        assert_eq!(display_id_from_screen_number(0), None);
        assert_eq!(display_id_from_screen_number(-1), None);
        if let Ok(too_large) = isize::try_from(u64::from(u32::MAX) + 1) {
            assert_eq!(display_id_from_screen_number(too_large), None);
        }
    }

    #[test]
    fn screen_frame_contains_point_supports_appkit_y_up_frames() {
        // 主屏 frame 原点在左下角：(0, 0, 1920, 1080)。
        assert!(screen_frame_contains_point(
            0.0, 0.0, 1920.0, 1080.0, 0.0, 0.0
        ));
        assert!(screen_frame_contains_point(
            0.0, 0.0, 1920.0, 1080.0, 1919.0, 1079.0
        ));
        // 右/上边界仍是开区间，避免共享边缘同时命中两台屏幕。
        assert!(!screen_frame_contains_point(
            0.0, 0.0, 1920.0, 1080.0, 1920.0, 540.0
        ));
        assert!(!screen_frame_contains_point(
            0.0, 0.0, 1920.0, 1080.0, 960.0, 1080.0
        ));
        // 副屏在主屏上方时 frame 原点 y 为正，在主屏左侧时原点 x 为负。
        assert!(screen_frame_contains_point(
            0.0, 1080.0, 1920.0, 1080.0, 960.0, 1081.0
        ));
        assert!(!screen_frame_contains_point(
            0.0, 1080.0, 1920.0, 1080.0, 960.0, 1079.0
        ));
        assert!(screen_frame_contains_point(
            -1920.0, 0.0, 1920.0, 1080.0, -1.0, 10.0
        ));
    }
}
