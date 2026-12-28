//! macOS 滚动长截图。
//!
//! 流程：在固定的显示器局部选区内循环「抓一帧 → 注入向下滚动 → 等界面渲染」，
//! 把每一帧交给共享 crate `pureshot-stitch` 的 [`ScrollStitcher`] 累计，
//! 由它判断重叠、剥离固定头/尾栏并输出合成图。
//!
//! # 方向语义
//!
//! `ScrollStitcher`（`StitchDirection::Vertical`）在上一帧第 `dy + r` 行与当前帧
//! 第 `r` 行匹配时认为新增了 `dy` 行，即假设**内容逐帧上移**，等价于用户向下滚动
//! 页面。因此这里注入的是向下滚轮事件；若注入方向相反，拼接器会因找不到重叠而
//! 返回 `Unchanged` / `NoOverlap`，循环随即结束。
//!
//! # 权限
//!
//! 抓屏需要「屏幕录制」授权，向系统注入滚轮事件还需要「辅助功能」授权；
//! 两者缺一都会让本模块返回 `None`，不会 panic。
//!
//! # 交互前提
//!
//! 滚轮事件按当前鼠标位置分发给窗口，本模块不会移动光标；调用方需保证开始截图时
//! 光标位于目标可滚动区域上方，且目标窗口处于前台。
//!
//! # 坐标
//!
//! `region` 使用显示器局部点坐标（左上原点，与
//! [`crate::capture::capture_rect_in_display`] 一致）；抓到的 `CGImage` 是像素尺寸，
//! Retina 下是点尺寸的 2 倍，拼接与输出都在像素域进行。

use std::time::Duration;

use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGEvent, CGEventTapLocation, CGImage, CGScrollEventUnit};
use pureshot_core::{CapturedFrame, PhysicalRect};
use pureshot_stitch::{ScrollStitcher, StitchUpdate};

use crate::capture;
use crate::display;
use crate::render::surface::Bitmap;

/// 每次滚动注入的行数（行单位，对应 `kCGScrollEventUnitLine = 1`）。
const SCROLL_LINES_PER_STEP: i32 = 3;
/// 注入滚动后等待界面完成渲染的默认时长（毫秒）。
const SCROLL_SETTLE_MS: u64 = 300;
/// 单次滚动允许的最小行数：0 行不会产生滚动，统一抬到 1 行。
const MIN_SCROLL_LINES: i32 = 1;
/// 单次滚动允许的最大行数：过大容易一次滚出画面导致无重叠。
const MAX_SCROLL_LINES: i32 = 50;
/// 等待时长的下限，避免界面还没重绘就抓下一帧。
const MIN_SETTLE_MS: u64 = 50;
/// 等待时长的上限，避免参数异常时长时间卡住。
const MAX_SETTLE_MS: u64 = 2_000;
/// 单次长截图允许收集的最大帧数上限（含首帧）。
const MAX_CAPTURE_FRAMES: usize = 60;
/// 抓取区域的最小边长（点）：共享拼接器要求帧宽高至少 16 像素。
const MIN_REGION_POINTS: u32 = 16;

#[allow(non_snake_case)]
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    /// `Boolean AXIsProcessTrusted(void)`：C 的 `Boolean` 是 `unsigned char`，
    /// 用 `u8` 承接比 `bool` 更稳妥，再按非零判断。
    fn AXIsProcessTrusted() -> u8;
}

/// 是否已获得辅助功能（Accessibility）授权。
///
/// 长截图需要向系统注入滚动事件，而后台进程注入 HID 事件必须得到
/// 「系统设置 → 隐私与安全性 → 辅助功能」授权，屏幕录制权限不能替代它。
/// 该函数只查询授权状态，不会弹窗，也不修改任何系统状态。
pub fn has_accessibility_permission() -> bool {
    // SAFETY: 该 API 无参数，只读系统授权位，返回 `Boolean`（0/1）。
    unsafe { AXIsProcessTrusted() != 0 }
}

/// 向下滚动的行数规整：夹在 1..=[`MAX_SCROLL_LINES`]。
fn clamp_scroll_lines(lines: i32) -> i32 {
    lines.clamp(MIN_SCROLL_LINES, MAX_SCROLL_LINES)
}

/// 滚动后等待时长的规整：夹在 [`MIN_SETTLE_MS`]..=[`MAX_SETTLE_MS`] 毫秒。
fn clamp_settle_ms(ms: u64) -> u64 {
    ms.clamp(MIN_SETTLE_MS, MAX_SETTLE_MS)
}

/// 帧数上限规整：0 表示不采集（返回 `None`），其余夹在
/// 1..=[`MAX_CAPTURE_FRAMES`]。
fn clamp_max_frames(max_frames: usize) -> Option<usize> {
    if max_frames == 0 {
        None
    } else {
        Some(max_frames.min(MAX_CAPTURE_FRAMES))
    }
}

/// 把显示器局部点坐标选区规整为抓屏参数（整数点）。
///
/// 要求四个分量有限、原点非负、选区完整落在显示器内，且规整后的边长不小于
/// [`MIN_REGION_POINTS`]。坐标统一向下取整，保证规整后仍不会越出显示器边界。
fn capture_rect_from_region(
    region: (f64, f64, f64, f64),
    display_point_width: f64,
    display_point_height: f64,
) -> Option<(u32, u32, u32, u32)> {
    let (x, y, width, height) = region;
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    if !display_point_width.is_finite() || !display_point_height.is_finite() {
        return None;
    }
    if x < 0.0 || y < 0.0 || display_point_width <= 0.0 || display_point_height <= 0.0 {
        return None;
    }
    // 跨屏或越界选区直接拒绝，避免抓到黑边或另一台显示器的内容。
    if x + width > display_point_width || y + height > display_point_height {
        return None;
    }
    let x = floor_to_u32(x)?;
    let y = floor_to_u32(y)?;
    let width = floor_to_u32(width)?;
    let height = floor_to_u32(height)?;
    if width < MIN_REGION_POINTS || height < MIN_REGION_POINTS {
        return None;
    }
    Some((x, y, width, height))
}

/// 非负有限浮点向下取整为 `u32`；负值、非有限值或超出 `u32` 范围返回 `None`。
fn floor_to_u32(value: f64) -> Option<u32> {
    if !value.is_finite() || value < 0.0 || value > u32::MAX as f64 {
        return None;
    }
    Some(value.floor() as u32)
}

/// 向系统注入一次向下滚轮事件。
///
/// `lines` 先经 [`clamp_scroll_lines`] 规整。Quartz 的滚轮增量以正值表示
/// 「向上滚动（内容下移）」，因此向下滚动传负的 `wheel1`；这与共享拼接算法
/// 「内容逐帧上移」的假设一致。注入到 `kCGHIDEventTap`（0）等价于真实输入设备。
fn scroll_down(lines: i32) {
    let lines = clamp_scroll_lines(lines);
    let Some(event) =
        CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Line, 1, -lines, 0, 0)
    else {
        return;
    };
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    // `event` 是 CFRetained<CGEvent>，离开作用域时自动执行 CFRelease，
    // 与手动调用 CFRelease 等价且不会漏释放。
}

/// 一次滚动长截图的结果。
pub struct ScrollCapture {
    /// 拼接完成的合成图（像素尺寸 = 选区宽度 × 累计高度）。
    pub image: CFRetained<CGImage>,
    /// 实际参与拼接的帧数（含首帧）。
    pub frames: usize,
    /// 合成图高度（像素）。
    pub stitched_height: u32,
    /// 是否因画面无重叠（滚动过快）提前结束；仍保留已拼接部分。
    pub no_overlap: bool,
}

/// 生成长截图完成提示的标题与正文（纯函数，便于单测）。
///
/// `no_overlap` 为真时使用滚动过快的区分文案，提醒用户结果只保留了已拼接部分；
/// 正常到底或达到帧数上限时保持原有文案。`saved_text` 由壳层按保存结果生成。
pub fn result_message(
    frames: usize,
    stitched_height: u32,
    no_overlap: bool,
    saved_text: &str,
) -> (&'static str, String) {
    if no_overlap {
        (
            "长截图完成（滚动过快）",
            format!(
                "滚动过快或画面无重叠，已保留已拼接部分（共 {} 帧，合成高度 {} 像素）。\n{}",
                frames, stitched_height, saved_text
            ),
        )
    } else {
        (
            "长截图完成",
            format!(
                "共 {} 帧，合成高度 {} 像素。\n{}",
                frames, stitched_height, saved_text
            ),
        )
    }
}

/// 在指定显示器的局部选区内执行滚动长截图。
///
/// `region` 为显示器局部点坐标 `(x, y, width, height)`，`max_frames` 为帧数上限
/// （含首帧，超过 [`MAX_CAPTURE_FRAMES`] 会被收紧）。无辅助功能/屏幕录制权限、
/// 显示器不存在、选区非法、首帧抓取失败、帧尺寸中途变化或合成图导出失败时
/// 返回 `None`；画面不再变化（已到底或无可滚动内容）时正常结束并返回已拼接结果；
/// 画面无重叠（滚动过快）时同样返回已拼接结果，并把 [`ScrollCapture::no_overlap`]
/// 置为 `true`。
pub fn capture_scrolling(
    display_id: u32,
    region: (f64, f64, f64, f64),
    max_frames: usize,
) -> Option<ScrollCapture> {
    // 滚动事件注入需要辅助功能授权；抓屏本身需要屏幕录制授权，缺一不可。
    if !has_accessibility_permission() || !capture::has_permission() {
        return None;
    }
    let max_frames = clamp_max_frames(max_frames)?;
    // 选区是显示器局部点坐标，必须能对上活动显示器才能校验边界。
    let display = display::active_displays()
        .into_iter()
        .find(|display| display.display_id == display_id)?;
    let (x, y, width, height) =
        capture_rect_from_region(region, display.point_width, display.point_height)?;

    let first = capture::capture_rect_in_display(display_id, x, y, width, height)?;
    let first_bitmap = Bitmap::from_cg_image(&first.image)?;
    let mut stitcher = ScrollStitcher::new(&frame_from_bitmap(first_bitmap));
    let settle = Duration::from_millis(clamp_settle_ms(SCROLL_SETTLE_MS));
    let mut no_overlap = false;

    while stitcher.stitched_frames() < max_frames {
        scroll_down(SCROLL_LINES_PER_STEP);
        // 给目标界面留出完成滚动渲染的时间，避免抓到过渡帧。
        std::thread::sleep(settle);

        let Some(next) = capture::capture_rect_in_display(display_id, x, y, width, height) else {
            break;
        };
        let Some(bitmap) = Bitmap::from_cg_image(&next.image) else {
            break;
        };
        match stitcher.add_frame(&frame_from_bitmap(bitmap)) {
            // 有新内容进入画面，继续滚动。
            StitchUpdate::Appended { .. } => {}
            // 画面没动（已到底或光标不在可滚动区域）：正常结束。
            StitchUpdate::Unchanged => break,
            // 滚动幅度过大或画面无重叠：提前结束并保留已拼接部分，由壳层区分提示。
            StitchUpdate::NoOverlap => {
                no_overlap = true;
                break;
            }
            // 帧尺寸在采集过程中变化（如切换分辨率/显示器），视为拼接失败。
            StitchUpdate::SizeMismatch => return None,
        }
    }

    let snapshot = stitcher.snapshot();
    let width = snapshot.width();
    let height = snapshot.height();
    let image = Bitmap {
        width,
        height,
        bgra: snapshot.bgra,
    }
    .to_cg_image()?;
    Some(ScrollCapture {
        image,
        frames: stitcher.stitched_frames(),
        stitched_height: height,
        no_overlap,
    })
}

/// 把 BGRA 位图包装成共享拼接器使用的帧；拼接器只读取宽高与像素缓冲。
fn frame_from_bitmap(bitmap: Bitmap) -> CapturedFrame {
    CapturedFrame {
        bounds: PhysicalRect::new(0, 0, bitmap.width, bitmap.height),
        bgra: bitmap.bgra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_scroll_lines_keeps_positive_bounded_values() {
        // 0 行与负行数都不会产生滚动，统一抬到 1 行；过大的行数会滚出画面。
        assert_eq!(clamp_scroll_lines(-5), 1);
        assert_eq!(clamp_scroll_lines(0), 1);
        assert_eq!(clamp_scroll_lines(3), 3);
        assert_eq!(clamp_scroll_lines(i32::MAX), MAX_SCROLL_LINES);
    }

    #[test]
    fn clamp_settle_ms_keeps_wait_inside_safe_range() {
        assert_eq!(clamp_settle_ms(0), MIN_SETTLE_MS);
        assert_eq!(clamp_settle_ms(300), 300);
        assert_eq!(clamp_settle_ms(u64::MAX), MAX_SETTLE_MS);
    }

    #[test]
    fn clamp_max_frames_rejects_zero_and_caps_upper_bound() {
        assert_eq!(clamp_max_frames(0), None);
        assert_eq!(clamp_max_frames(1), Some(1));
        assert_eq!(clamp_max_frames(20), Some(20));
        assert_eq!(clamp_max_frames(usize::MAX), Some(MAX_CAPTURE_FRAMES));
    }

    #[test]
    fn capture_rect_from_region_accepts_inside_display_and_floors_fractions() {
        assert_eq!(
            capture_rect_from_region((100.9, 200.1, 600.7, 400.2), 1920.0, 1080.0),
            Some((100, 200, 600, 400))
        );
        // 恰好贴住右/下边界仍然合法。
        assert_eq!(
            capture_rect_from_region((1320.0, 680.0, 600.0, 400.0), 1920.0, 1080.0),
            Some((1320, 680, 600, 400))
        );
    }

    #[test]
    fn result_message_distinguishes_no_overlap_and_keeps_saved_text() {
        let saved = "已保存：/tmp/shot.png";
        let (normal_title, normal_body) = result_message(4, 1200, false, saved);
        assert_eq!(normal_title, "长截图完成");
        assert!(normal_body.contains("共 4 帧，合成高度 1200 像素。"));
        assert!(normal_body.contains(saved));
        assert!(!normal_body.contains("滚动过快"));

        let (no_overlap_title, no_overlap_body) = result_message(4, 1200, true, saved);
        assert_eq!(no_overlap_title, "长截图完成（滚动过快）");
        assert!(no_overlap_body.contains("滚动过快或画面无重叠"));
        assert!(no_overlap_body.contains("已保留已拼接部分"));
        assert!(no_overlap_body.contains("共 4 帧，合成高度 1200 像素"));
        assert!(no_overlap_body.contains(saved));
        assert_ne!(normal_title, no_overlap_title);
        assert_ne!(normal_body, no_overlap_body);
    }

    #[test]
    fn capture_rect_from_region_rejects_invalid_or_out_of_display() {
        // 非有限值、负原点。
        assert_eq!(
            capture_rect_from_region((f64::NAN, 0.0, 100.0, 100.0), 1920.0, 1080.0),
            None
        );
        assert_eq!(
            capture_rect_from_region((-1.0, 0.0, 100.0, 100.0), 1920.0, 1080.0),
            None
        );
        // 小于 16 点的选区无法满足拼接器的最小帧尺寸要求。
        assert_eq!(
            capture_rect_from_region((10.0, 10.0, 15.9, 100.0), 1920.0, 1080.0),
            None
        );
        assert_eq!(
            capture_rect_from_region((10.0, 10.0, 100.0, 15.9), 1920.0, 1080.0),
            None
        );
        // 越过显示器右/下边界。
        assert_eq!(
            capture_rect_from_region((1321.0, 680.0, 600.0, 400.0), 1920.0, 1080.0),
            None
        );
        assert_eq!(
            capture_rect_from_region((1320.0, 681.0, 600.0, 400.0), 1920.0, 1080.0),
            None
        );
        // 显示器尺寸无效。
        assert_eq!(
            capture_rect_from_region((0.0, 0.0, 100.0, 100.0), 0.0, 1080.0),
            None
        );
        assert_eq!(
            capture_rect_from_region((0.0, 0.0, 100.0, 100.0), f64::INFINITY, 1080.0),
            None
        );
    }
}
