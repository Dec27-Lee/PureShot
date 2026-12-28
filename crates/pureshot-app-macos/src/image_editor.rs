//! 独立图片编辑器：打开本地图片 → 标注 → 复制/保存。
//!
//! 与覆盖层标注共用 [`AnnotationEditor`]：视图里按比例适配显示图片，
//! 鼠标坐标换算成图片物理像素后以 `scale = 1.0` 交给编辑器；
//! 复制/保存都从原图重建位图，绝不在已渲染结果上二次叠加（马赛克不可逆）。
//!
//! 窗口由 [`EDITOR_WINDOW`] 强持有并复用：关闭只是收起，下次打开替换图片并清空标注。

use std::cell::{Cell, RefCell};
use std::ptr;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAlert, NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSBezierPath, NSColor,
    NSCompositingOperation, NSEvent, NSEventModifierFlags, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSImage, NSLineCapStyle, NSLineJoinStyle, NSModalResponseOK,
    NSOpenPanel, NSPasteboard, NSPasteboardTypePNG, NSRectFill, NSSavePanel, NSScreen,
    NSStringDrawing, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, Type};
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedStringKey, NSDictionary, NSPoint, NSRect, NSSize,
    NSString,
};
use pureshot_ui::canvas::{ShapeKind, ToolKind, COLOR_PALETTE};

use crate::annotation::AnnotationEditor;
use crate::png;
use crate::render::surface::Bitmap;
use crate::render::text::TextEngine;
use crate::selection::Rect;

/// 工具栏高度（视图点）。
const TOOLBAR_HEIGHT: f64 = 40.0;
/// 单个按钮边长。
const TOOLBAR_BUTTON_SIZE: f64 = 32.0;
/// 按钮间距。
const TOOLBAR_SPACING: f64 = 4.0;
/// 工具栏左右内边距。
const TOOLBAR_PADDING: f64 = 4.0;
/// 工具栏到视图边缘的间距。
const TOOLBAR_MARGIN: f64 = 8.0;
/// 工具栏圆角与按钮高亮圆角。
const TOOLBAR_RADIUS: f64 = 8.0;
const TOOLBAR_BUTTON_RADIUS: f64 = 6.0;
/// 按钮数量与总宽度。
const TOOLBAR_BUTTON_COUNT: usize = 17;
const TOOLBAR_WIDTH: f64 = TOOLBAR_PADDING * 2.0
    + TOOLBAR_BUTTON_SIZE * TOOLBAR_BUTTON_COUNT as f64
    + TOOLBAR_SPACING * (TOOLBAR_BUTTON_COUNT as f64 - 1.0);

/// 窗口最小内容尺寸：保证整条工具栏始终可见。
const MIN_WINDOW_WIDTH: f64 = TOOLBAR_WIDTH + TOOLBAR_MARGIN * 2.0;
const MIN_WINDOW_HEIGHT: f64 = 320.0;
/// 新窗口初始尺寸不超过屏幕可见区域的比例。
const MAX_SCREEN_FRACTION: f64 = 0.85;
/// 超过该边长的图片只提示不阻止打开（整图重建较慢）。
const MAX_RECOMMENDED_DIMENSION: usize = 8192;
/// 鼠标移动超过该距离（视图点）才算拖拽，否则按点击处理。
const DRAG_THRESHOLD: f64 = 3.0;
/// 裁剪框与条带选择的最小边长（图片像素）；过小视为误触。
const MIN_CROP_SIZE: f64 = 8.0;
/// 图像裁剪撤销栈上限，与 Windows `MAX_IMAGE_UNDO` 对齐。
const MAX_IMAGE_UNDO: usize = 12;
/// 裁剪框控点的命中容差（视图点）。
const CROP_HANDLE_TOLERANCE: f64 = 8.0;
/// 裁剪框控点方块边长（视图点）。
const CROP_HANDLE_SIZE: f64 = 6.0;

thread_local! {
    /// 编辑窗口与其视图；关闭只是收起，保留强引用供下次复用。
    static EDITOR_WINDOW: RefCell<Option<EditorWindow>> = const { RefCell::new(None) };
}

/// 编辑窗口与内容视图必须一起持有，复用窗口时直接替换图片。
struct EditorWindow {
    window: Retained<NSWindow>,
    view: Retained<EditorView>,
}

/// 工具栏按钮；顺序即从左到右的显示顺序。数字键 1–8 对应前 8 个标注工具，
/// 9 仍是橡皮擦，裁剪/条带裁切用 0 与 Shift+0。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolbarButton {
    Rect,
    Ellipse,
    Arrow,
    Line,
    Highlight,
    Mosaic,
    Text,
    Step,
    /// 框选裁剪：拖拽矩形保留框内像素（数字键 0）。
    RectCrop,
    /// 条带裁切：删除整列/整行后无缝拼接（Shift+0）。
    StripCut,
    Eraser,
    Undo,
    Redo,
    Color,
    Copy,
    Save,
    Close,
}

/// 与 [`ToolbarButton`] 一一对应，供布局、绘制与命中共同使用。
pub(crate) const TOOLBAR_BUTTONS: [ToolbarButton; TOOLBAR_BUTTON_COUNT] = [
    ToolbarButton::Rect,
    ToolbarButton::Ellipse,
    ToolbarButton::Arrow,
    ToolbarButton::Line,
    ToolbarButton::Highlight,
    ToolbarButton::Mosaic,
    ToolbarButton::Text,
    ToolbarButton::Step,
    ToolbarButton::RectCrop,
    ToolbarButton::StripCut,
    ToolbarButton::Eraser,
    ToolbarButton::Undo,
    ToolbarButton::Redo,
    ToolbarButton::Color,
    ToolbarButton::Copy,
    ToolbarButton::Save,
    ToolbarButton::Close,
];

/// 工具栏背景与各按钮的命中矩形（视图点坐标）。
pub(crate) struct ToolbarLayout {
    pub bar: Rect,
    pub buttons: [Rect; TOOLBAR_BUTTON_COUNT],
}

impl ToolbarLayout {
    /// 返回命中的按钮；点在按钮间隙时返回 `None`。
    pub fn button_at(&self, x: f64, y: f64) -> Option<ToolbarButton> {
        TOOLBAR_BUTTONS
            .iter()
            .zip(self.buttons.iter())
            .find_map(|(button, rect)| rect_contains(*rect, x, y).then_some(*button))
    }
}

/// 计算工具栏位置：固定在视图顶部居中，窗口过窄时贴左并按最小宽度显示。
pub(crate) fn toolbar_layout(bounds: Rect) -> ToolbarLayout {
    let min_x = bounds.x + TOOLBAR_MARGIN;
    let max_x = (bounds.x + bounds.width - TOOLBAR_WIDTH - TOOLBAR_MARGIN).max(min_x);
    let centered = bounds.x + (bounds.width - TOOLBAR_WIDTH) * 0.5;
    let bar_x = centered.clamp(min_x, max_x);
    let bar_y = bounds.y + TOOLBAR_MARGIN;

    let button_y = bar_y + (TOOLBAR_HEIGHT - TOOLBAR_BUTTON_SIZE) * 0.5;
    let mut buttons = [Rect::new(0.0, 0.0, 0.0, 0.0); TOOLBAR_BUTTON_COUNT];
    for (index, slot) in buttons.iter_mut().enumerate() {
        let x = bar_x + TOOLBAR_PADDING + index as f64 * (TOOLBAR_BUTTON_SIZE + TOOLBAR_SPACING);
        *slot = Rect::new(x, button_y, TOOLBAR_BUTTON_SIZE, TOOLBAR_BUTTON_SIZE);
    }
    ToolbarLayout {
        bar: Rect::new(bar_x, bar_y, TOOLBAR_WIDTH, TOOLBAR_HEIGHT),
        buttons,
    }
}

/// 图片可绘制区域：工具栏下方、四周留出间距。
pub(crate) fn image_area(bounds: Rect) -> Rect {
    let top_offset = TOOLBAR_HEIGHT + TOOLBAR_MARGIN * 2.0;
    Rect::new(
        bounds.x + TOOLBAR_MARGIN,
        bounds.y + top_offset,
        (bounds.width - TOOLBAR_MARGIN * 2.0).max(1.0),
        (bounds.height - top_offset - TOOLBAR_MARGIN).max(1.0),
    )
}

/// 计算图片适配缩放：保持宽高比，只缩小不放大，避免小图被插值糊化。
pub(crate) fn fit_scale(
    image_width: f64,
    image_height: f64,
    area_width: f64,
    area_height: f64,
) -> f64 {
    let width = normalized_dimension(image_width);
    let height = normalized_dimension(image_height);
    let area_w = normalized_dimension(area_width);
    let area_h = normalized_dimension(area_height);
    (area_w / width).min(area_h / height).min(1.0)
}

/// 图片在区域内的适配矩形（居中）。
pub(crate) fn fit_rect(image_width: f64, image_height: f64, area: Rect) -> Rect {
    let scale = fit_scale(image_width, image_height, area.width, area.height);
    let width = normalized_dimension(image_width) * scale;
    let height = normalized_dimension(image_height) * scale;
    let x = area.x + (area.width - width).max(0.0) * 0.5;
    let y = area.y + (area.height - height).max(0.0) * 0.5;
    Rect::new(x, y, width, height)
}

/// 视图点 → 图片物理像素坐标；落在图片之外或尺寸非法时返回 `None`。
///
/// 右下边界贴边时夹到最大像素索引，避免生成落在位图外的坐标。
pub(crate) fn view_to_image(
    x: f64,
    y: f64,
    fit: Rect,
    image_width: f64,
    image_height: f64,
) -> Option<(f64, f64)> {
    if !x.is_finite()
        || !y.is_finite()
        || !image_width.is_finite()
        || !image_height.is_finite()
        || image_width <= 0.0
        || image_height <= 0.0
        || fit.width <= 0.0
        || fit.height <= 0.0
    {
        return None;
    }
    if !(fit.x..=fit.x + fit.width).contains(&x) || !(fit.y..=fit.y + fit.height).contains(&y) {
        return None;
    }
    let px = (x - fit.x) / fit.width * image_width;
    let py = (y - fit.y) / fit.height * image_height;
    Some((
        px.clamp(0.0, (image_width - 1.0).max(0.0)),
        py.clamp(0.0, (image_height - 1.0).max(0.0)),
    ))
}

/// 非法尺寸（非有限值或非正数）按 1 处理，避免除零与 NaN。
fn normalized_dimension(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

/// 快捷键动作：标注工具或两种裁剪模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortcutAction {
    Annotate(ToolKind, Option<ShapeKind>),
    RectCrop,
    StripCut,
}

/// 键盘虚拟码 → 动作；映射与工具栏按钮一致。
///
/// 数字键 1–8 对应前 8 个标注工具，9 仍是橡皮擦（按钮位置后移但快捷键不变）；
/// 0 进入框选裁剪，Shift+0 进入条带裁切。
fn shortcut_action(key_code: u16, shift: bool) -> Option<ShortcutAction> {
    match key_code {
        18 => Some(ShortcutAction::Annotate(
            ToolKind::Shape,
            Some(ShapeKind::Rect),
        )),
        19 => Some(ShortcutAction::Annotate(
            ToolKind::Shape,
            Some(ShapeKind::Ellipse),
        )),
        20 => Some(ShortcutAction::Annotate(ToolKind::Arrow, None)),
        21 => Some(ShortcutAction::Annotate(ToolKind::Line, None)),
        23 => Some(ShortcutAction::Annotate(ToolKind::Highlight, None)), // 高亮
        22 => Some(ShortcutAction::Annotate(ToolKind::Mosaic, None)),
        26 => Some(ShortcutAction::Annotate(ToolKind::Text, None)),
        28 => Some(ShortcutAction::Annotate(ToolKind::Step, None)),
        25 => Some(ShortcutAction::Annotate(ToolKind::Eraser, None)),
        29 if shift => Some(ShortcutAction::StripCut), // Shift+0
        29 => Some(ShortcutAction::RectCrop),          // 0
        _ => None,
    }
}

/// 编辑器顶层模式：普通标注，或两种像素级裁剪。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CutTool {
    /// 标注模式（默认）。
    None,
    /// 框选裁剪：拖拽矩形保留框内像素，8 向控点微调后 Enter 确认。
    RectCrop,
    /// 条带裁切：拖拽整列/整行删除后无缝拼接，Enter 确认。
    StripCut,
}

/// 条带裁切方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StripOrientation {
    /// 纵向整高条带：删除水平区间 `start..end` 的全部像素列并左右拼接。
    Vertical,
    /// 横向整宽条带：删除垂直区间 `start..end` 的全部像素行并上下拼接。
    Horizontal,
}

/// 条带裁切轴向模式：自动按拖拽长短轴判断，或显式锁定裁剪行/裁剪列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StripAxisMode {
    /// 自动：横向拖拽删整列、纵向拖拽删整行。
    Auto,
    /// 裁剪行：强制删除整行条带。
    Row,
    /// 裁剪列：强制删除整列条带。
    Column,
}

/// 待确认的条带裁切选择（图片像素坐标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StripSelection {
    orientation: StripOrientation,
    start: i32,
    end: i32,
}

impl StripSelection {
    /// 规范化成 `(小, 大)`，反向拖拽同样合法。
    fn normalized(self) -> (i32, i32) {
        if self.start <= self.end {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        }
    }

    /// 至少删除 4 像素且保留 16 像素（与 Windows `StripSelection::is_valid` 一致）。
    fn is_valid(self, width: u32, height: u32) -> bool {
        let limit = match self.orientation {
            StripOrientation::Vertical => width as i32,
            StripOrientation::Horizontal => height as i32,
        };
        let (a, b) = self.normalized();
        let a = a.clamp(0, limit);
        let b = b.clamp(0, limit);
        let cut = b - a;
        cut >= 4 && (limit - cut) >= 16
    }
}

/// 框选裁剪的拖拽控点：8 个方向 + 框内整体移动。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CropHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Move,
}

/// 进行中的裁剪拖拽状态（图片像素坐标）。
#[derive(Debug, Clone, Copy)]
enum CutDrag {
    /// 从起点拖出一个新裁剪框。
    NewRect { start: (f64, f64) },
    /// 调整已有裁剪框的控点。
    Handle {
        handle: CropHandle,
        start: (f64, f64),
        original: Rect,
    },
    /// 条带选择拖拽。
    Strip { start: (f64, f64) },
}

/// 待执行的像素级裁剪。
#[derive(Debug, Clone, Copy)]
enum CutAction {
    Crop(Rect),
    Strip(StripSelection),
}

/// 图像裁剪撤销/重做栈，保存整张位图快照（行优先 BGRA）。
///
/// 与 Windows 的 `MAX_IMAGE_UNDO` 对齐最多保留 12 步。每次裁剪把旧图
/// （已烘焙标注）整张压入栈；内存占用约为「步数 × 单图字节数」，
/// 大图连续裁剪时需要关注（任务文档记录该风险）。
#[derive(Default)]
struct ImageHistory {
    undo: Vec<Bitmap>,
    redo: Vec<Bitmap>,
}

impl ImageHistory {
    /// 记录裁剪前的位图；超过上限时丢弃最早一步，并清空重做栈。
    fn push(&mut self, previous: Bitmap) {
        if self.undo.len() >= MAX_IMAGE_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(previous);
        self.redo.clear();
    }

    /// 撤销：`current` 进入重做栈并返回上一位图；无历史时返回 `None`。
    fn undo(&mut self, current: Bitmap) -> Option<Bitmap> {
        let previous = self.undo.pop()?;
        self.redo.push(current);
        Some(previous)
    }

    /// 重做：`current` 回到撤销栈并返回下一位图；无历史时返回 `None`。
    fn redo(&mut self, current: Bitmap) -> Option<Bitmap> {
        let next = self.redo.pop()?;
        self.undo.push(current);
        Some(next)
    }
}

/// 从位图裁剪内部矩形（图片像素坐标，四舍五入取整）。
///
/// 矩形必须完全落在图片内，且结果不小于 8×8（与 Windows `crop_frame` 一致）；
/// 越界、非有限坐标或过小都返回 `None`。
pub(crate) fn crop_rect(bitmap: &Bitmap, rect: Rect) -> Option<Bitmap> {
    let width = bitmap.width as usize;
    let height = bitmap.height as usize;
    if width == 0 || height == 0 || bitmap.bgra.len() < width * height * 4 {
        return None;
    }
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
    {
        return None;
    }
    let right = rect.x + rect.width;
    let bottom = rect.y + rect.height;
    let in_bounds = rect.x >= 0.0
        && rect.y >= 0.0
        && right <= bitmap.width as f64
        && bottom <= bitmap.height as f64;
    if !in_bounds {
        return None;
    }
    let x0 = rect.x.round() as usize;
    let y0 = rect.y.round() as usize;
    let x1 = (right.round() as usize).min(width);
    let y1 = (bottom.round() as usize).min(height);
    let new_w = x1.saturating_sub(x0);
    let new_h = y1.saturating_sub(y0);
    if new_w < 8 || new_h < 8 {
        return None;
    }
    let src_stride = width * 4;
    let mut bgra = Vec::with_capacity(new_w * new_h * 4);
    for row in bitmap.bgra.chunks(src_stride).skip(y0).take(new_h) {
        bgra.extend_from_slice(&row[x0 * 4..x0 * 4 + new_w * 4]);
    }
    Some(Bitmap {
        width: new_w as u32,
        height: new_h as u32,
        bgra,
    })
}

/// 删除整列/整行条带并把两侧剩余像素无缝拼接（行优先 BGRA）。
///
/// `start..end` 为待删除的像素列/行区间，`end` 为开区间；空区间、越界或
/// 会把整张图删空时返回 `None`。
pub(crate) fn strip_cut(
    bitmap: &Bitmap,
    orientation: StripOrientation,
    start: usize,
    end: usize,
) -> Option<Bitmap> {
    let width = bitmap.width as usize;
    let height = bitmap.height as usize;
    if width == 0 || height == 0 || bitmap.bgra.len() < width * height * 4 || start >= end {
        return None;
    }
    let limit = match orientation {
        StripOrientation::Vertical => width,
        StripOrientation::Horizontal => height,
    };
    if end > limit {
        return None;
    }
    let new_len = limit.checked_sub(end - start)?;
    if new_len == 0 {
        return None;
    }
    match orientation {
        StripOrientation::Vertical => {
            let src_stride = width * 4;
            let left_bytes = start * 4;
            let right_offset = end * 4;
            let mut bgra = Vec::with_capacity(new_len * height * 4);
            for row in bitmap.bgra.chunks(src_stride) {
                bgra.extend_from_slice(&row[..left_bytes]);
                bgra.extend_from_slice(&row[right_offset..]);
            }
            Some(Bitmap {
                width: new_len as u32,
                height: bitmap.height,
                bgra,
            })
        }
        StripOrientation::Horizontal => {
            let row_bytes = width * 4;
            let mut bgra = Vec::with_capacity(width * new_len * 4);
            bgra.extend_from_slice(&bitmap.bgra[..start * row_bytes]);
            bgra.extend_from_slice(&bitmap.bgra[end * row_bytes..]);
            Some(Bitmap {
                width: bitmap.width,
                height: new_len as u32,
                bgra,
            })
        }
    }
}

/// 条带方向：Auto 按拖拽位移长短轴判断（横向拖拽删整列，纵向拖拽删整行）。
fn strip_orientation_for_drag(axis: StripAxisMode, dx: f64, dy: f64) -> StripOrientation {
    match axis {
        StripAxisMode::Row => StripOrientation::Horizontal,
        StripAxisMode::Column => StripOrientation::Vertical,
        StripAxisMode::Auto => {
            if dx >= dy {
                StripOrientation::Vertical
            } else {
                StripOrientation::Horizontal
            }
        }
    }
}

/// 按控点调整裁剪框：对边保持固定，结果夹在图片内且不小于 [`MIN_CROP_SIZE`]。
fn adjust_crop_rect(original: Rect, handle: CropHandle, delta: (f64, f64), bounds: Rect) -> Rect {
    let (dx, dy) = delta;
    let (mut x0, mut y0) = (original.x, original.y);
    let (mut x1, mut y1) = (original.x + original.width, original.y + original.height);
    if handle == CropHandle::Move {
        x0 = (x0 + dx).clamp(0.0, (bounds.width - original.width).max(0.0));
        y0 = (y0 + dy).clamp(0.0, (bounds.height - original.height).max(0.0));
        x1 = x0 + original.width;
        y1 = y0 + original.height;
    } else {
        if matches!(
            handle,
            CropHandle::Left | CropHandle::TopLeft | CropHandle::BottomLeft
        ) {
            x0 = (x0 + dx).clamp(0.0, (x1 - MIN_CROP_SIZE).max(0.0));
        }
        if matches!(
            handle,
            CropHandle::Right | CropHandle::TopRight | CropHandle::BottomRight
        ) {
            let lower = (x0 + MIN_CROP_SIZE).min(bounds.width);
            x1 = (x1 + dx).clamp(lower, bounds.width);
        }
        if matches!(
            handle,
            CropHandle::Top | CropHandle::TopLeft | CropHandle::TopRight
        ) {
            y0 = (y0 + dy).clamp(0.0, (y1 - MIN_CROP_SIZE).max(0.0));
        }
        if matches!(
            handle,
            CropHandle::Bottom | CropHandle::BottomLeft | CropHandle::BottomRight
        ) {
            let lower = (y0 + MIN_CROP_SIZE).min(bounds.height);
            y1 = (y1 + dy).clamp(lower, bounds.height);
        }
    }
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// 命中测试裁剪框的 8 向控点与框内移动区（`view` 与 `x`/`y` 均为视图坐标）。
fn crop_handle_at(view: Rect, x: f64, y: f64, tolerance: f64) -> Option<CropHandle> {
    let (x1, y1) = (view.x + view.width, view.y + view.height);
    let near_l = (x - view.x).abs() <= tolerance;
    let near_r = (x - x1).abs() <= tolerance;
    let near_t = (y - view.y).abs() <= tolerance;
    let near_b = (y - y1).abs() <= tolerance;
    let in_x = x >= view.x - tolerance && x <= x1 + tolerance;
    let in_y = y >= view.y - tolerance && y <= y1 + tolerance;
    if near_l && near_t {
        Some(CropHandle::TopLeft)
    } else if near_r && near_t {
        Some(CropHandle::TopRight)
    } else if near_r && near_b {
        Some(CropHandle::BottomRight)
    } else if near_l && near_b {
        Some(CropHandle::BottomLeft)
    } else if near_t && in_x {
        Some(CropHandle::Top)
    } else if near_b && in_x {
        Some(CropHandle::Bottom)
    } else if near_l && in_y {
        Some(CropHandle::Left)
    } else if near_r && in_y {
        Some(CropHandle::Right)
    } else if x > view.x && x < x1 && y > view.y && y < y1 {
        Some(CropHandle::Move)
    } else {
        None
    }
}

/// 图片像素矩形 → 视图矩形。
fn image_rect_to_view(rect: Rect, fit: Rect, pixel_size: NSSize) -> Rect {
    let scale_x = fit.width / normalized_dimension(pixel_size.width);
    let scale_y = fit.height / normalized_dimension(pixel_size.height);
    Rect::new(
        fit.x + rect.x * scale_x,
        fit.y + rect.y * scale_y,
        rect.width * scale_x,
        rect.height * scale_y,
    )
}

/// 条带选择在视图中的矩形（整高列带或整宽行带）。
fn strip_selection_view_rect(selection: StripSelection, fit: Rect, pixel_size: NSSize) -> Rect {
    let (a, b) = selection.normalized();
    let scale_x = fit.width / normalized_dimension(pixel_size.width);
    let scale_y = fit.height / normalized_dimension(pixel_size.height);
    match selection.orientation {
        StripOrientation::Vertical => Rect::new(
            fit.x + a as f64 * scale_x,
            fit.y,
            (b - a) as f64 * scale_x,
            fit.height,
        ),
        StripOrientation::Horizontal => Rect::new(
            fit.x,
            fit.y + a as f64 * scale_y,
            fit.width,
            (b - a) as f64 * scale_y,
        ),
    }
}

/// 8 个控点的视图坐标（四角 + 四边中点）。
fn crop_handle_points(view: Rect) -> [(f64, f64); 8] {
    let (x0, y0) = (view.x, view.y);
    let (x1, y1) = (view.x + view.width, view.y + view.height);
    let (cx, cy) = (x0 + view.width * 0.5, y0 + view.height * 0.5);
    [
        (x0, y0),
        (cx, y0),
        (x1, y0),
        (x1, cy),
        (x1, y1),
        (cx, y1),
        (x0, y1),
        (x0, cy),
    ]
}

/// 在图片区域底部绘制一条操作提示（半透明胶囊 + 白字）。
fn draw_hint(text: &str, area: Rect) {
    if text.is_empty() {
        return;
    }
    let font = NSFont::systemFontOfSize(12.0);
    let color = srgb_color(0.96, 0.97, 0.98, 0.95);
    let attributes = text_attributes(&font, &color);
    let string = NSString::from_str(text);
    // SAFETY: 属性字典键值类型与 NSStringDrawing 约定一致。
    let size = unsafe { string.sizeWithAttributes(Some(&attributes)) };
    let padding = 8.0;
    let width = size.width + padding * 2.0;
    let height = size.height + padding * 2.0;
    let x = area.x + (area.width - width).max(0.0) * 0.5;
    let y = area.y + area.height - height - 2.0;
    let background = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)),
        6.0,
        6.0,
    );
    srgb_color(0.0, 0.0, 0.0, 0.55).setFill();
    background.fill();
    // SAFETY: 同上，字符串与属性字典在调用期间均有效。
    unsafe {
        string.drawAtPoint_withAttributes(NSPoint::new(x + padding, y + padding), Some(&attributes))
    };
}

/// 打开文件选择面板：选单张图片后交给 [`open_image`]。
pub fn open_file_panel(mtm: MainThreadMarker) {
    // 菜单栏应用是 Accessory 激活策略，先激活再弹面板/警示框，避免被其他应用压住。
    NSApplication::sharedApplication(mtm).activate();
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setResolvesAliases(true);
    set_image_file_types(&panel);
    if panel.runModal() != NSModalResponseOK {
        return;
    }
    let Some(url) = panel.URL() else {
        return;
    };
    let Some(image) = NSImage::initWithContentsOfURL(NSImage::alloc(), &url) else {
        show_info_alert(
            mtm,
            "打开图片失败",
            "无法读取所选文件，请选择 PNG、JPEG 或 HEIC 图片。",
        );
        return;
    };
    if !image.isValid() {
        show_info_alert(mtm, "打开图片失败", "所选文件不是有效的图片，请重新选择。");
        return;
    }
    // SAFETY: proposed rect 传空指针表示按图片原始像素取图；hints 允许为空。
    let Some(cg_image) =
        (unsafe { image.CGImageForProposedRect_context_hints(ptr::null_mut(), None, None) })
    else {
        show_info_alert(
            mtm,
            "打开图片失败",
            "系统没有返回图片像素数据，请换一张图片重试。",
        );
        return;
    };
    let width = CGImage::width(Some(&cg_image));
    let height = CGImage::height(Some(&cg_image));
    if width == 0 || height == 0 {
        show_info_alert(mtm, "打开图片失败", "图片没有有效像素尺寸。");
        return;
    }
    // 超大图只提示不阻止打开：每次标注变更都会从原图重建整张位图，渲染会明显变慢。
    if width > MAX_RECOMMENDED_DIMENSION || height > MAX_RECOMMENDED_DIMENSION {
        show_info_alert(
            mtm,
            "图片尺寸较大",
            &format!(
                "图片为 {width}×{height} 像素，超过 {MAX_RECOMMENDED_DIMENSION} 像素的边在编辑时可能明显变慢。"
            ),
        );
    }
    open_image(mtm, &cg_image);
}

/// 用仍然受支持的扩展名过滤限制可选文件类型。
///
/// 现有依赖没有 UniformTypeIdentifiers 绑定，无法使用 `allowedContentTypes`。
#[allow(deprecated)]
fn set_image_file_types(panel: &NSOpenPanel) {
    let png = NSString::from_str("png");
    let jpg = NSString::from_str("jpg");
    let jpeg = NSString::from_str("jpeg");
    let heic = NSString::from_str("heic");
    let types = NSArray::from_slice(&[&*png, &*jpg, &*jpeg, &*heic]);
    panel.setAllowedFileTypes(Some(&types));
}

/// 创建或复用编辑窗口，并在其中打开图片。
///
/// 复用窗口时替换图片并清空上一张的标注；新窗口按屏幕缩放换算初始尺寸，
/// 并保证不小于工具栏宽度。
pub fn open_image(mtm: MainThreadMarker, image: &CGImage) {
    let pixel_width = CGImage::width(Some(image)) as f64;
    let pixel_height = CGImage::height(Some(image)) as f64;
    if pixel_width < 1.0 || pixel_height < 1.0 {
        show_info_alert(mtm, "打开图片失败", "图片没有有效像素尺寸。");
        return;
    }
    let pixel_size = NSSize::new(pixel_width, pixel_height);

    let existing = EDITOR_WINDOW.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|editor| (editor.window.clone(), editor.view.clone()))
    });
    if let Some((window, view)) = existing {
        view.replace_image(Type::retain(image));
        // 设置里刚改过外观时，复用窗口也同步一次主题。
        crate::app::apply_window_theme(&window);
        window.makeKeyAndOrderFront(None);
        window.makeFirstResponder(Some(&view));
        NSApplication::sharedApplication(mtm).activate();
        return;
    }

    let screen = NSScreen::mainScreen(mtm);
    let screen_scale = screen
        .as_ref()
        .map_or(2.0, |screen| screen.backingScaleFactor());
    let visible_size = screen
        .as_ref()
        .map_or(NSSize::new(1440.0, 900.0), |screen| {
            screen.visibleFrame().size
        });
    let content_size = initial_content_size(pixel_size, screen_scale, visible_size);

    let view = EditorView::new(mtm, Type::retain(image), pixel_size);
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );

    // SAFETY: 内容矩形与样式掩码合法；窗口随后由 EDITOR_WINDOW 强持有。
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), content_size),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: 关闭只收起窗口，生命周期由 EDITOR_WINDOW 管理，避免复用已释放窗口。
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("图片编辑"));
    window.setContentMinSize(NSSize::new(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT));
    window.setContentView(Some(&view));
    // 跟随设置里的外观主题（浅色/深色/跟随系统）。
    crate::app::apply_window_theme(&window);
    window.center();
    window.makeKeyAndOrderFront(None);
    window.makeFirstResponder(Some(&view));
    NSApplication::sharedApplication(mtm).activate();
    EDITOR_WINDOW.with(|slot| {
        *slot.borrow_mut() = Some(EditorWindow { window, view });
    });
}

/// 新窗口初始内容尺寸：像素按屏幕缩放换成点，再压到可见区域的 85% 以内。
fn initial_content_size(pixel_size: NSSize, screen_scale: f64, visible: NSSize) -> NSSize {
    let scale = if screen_scale.is_finite() && screen_scale > 0.0 {
        screen_scale
    } else {
        1.0
    };
    let width = normalized_dimension(pixel_size.width) / scale;
    let height = normalized_dimension(pixel_size.height) / scale;
    let max_width = normalized_dimension(visible.width) * MAX_SCREEN_FRACTION;
    let max_height = normalized_dimension(visible.height) * MAX_SCREEN_FRACTION;
    let factor = (max_width / width).min(max_height / height).min(1.0);
    NSSize::new(
        (width * factor).max(MIN_WINDOW_WIDTH),
        (height * factor).max(MIN_WINDOW_HEIGHT),
    )
}

/// 编辑视图的状态：原图、标注编辑器、预览缓存与拖拽状态。
struct EditorIvars {
    /// 原图像素；复制/保存都从它重建，避免马赛克二次叠加。
    image: RefCell<CFRetained<CGImage>>,
    pixel_size: Cell<NSSize>,
    editor: RefCell<AnnotationEditor>,
    /// Core Text 引擎懒创建，只有真正渲染文字时才建立字体缓存。
    text_engine: RefCell<Option<TextEngine>>,
    /// 带标注的整图预览缓存；任何编辑都会失效，视图缩放不影响它。
    preview: RefCell<Option<CFRetained<CGImage>>>,
    /// 是否正在把鼠标拖拽交给编辑器。
    annotating: Cell<bool>,
    /// 本次交互是否发生过拖拽；文字/序号/橡皮擦只响应未拖拽的单击。
    dragged: Cell<bool>,
    /// 按下点（视图点），用于给「点击」留出轻微抖动阈值。
    drag_start: Cell<Option<(f64, f64)>>,
    /// 形状工具当前是矩形还是椭圆，用于工具栏高亮。
    shape_kind: Cell<ShapeKind>,
    /// 当前裁剪模式；`None` 表示普通标注。
    cut_tool: Cell<CutTool>,
    /// 条带裁切轴向模式；再次点击条带按钮循环切换。
    strip_axis: Cell<StripAxisMode>,
    /// 框选裁剪的待确认矩形（图片像素坐标）。
    crop_rect: Cell<Option<Rect>>,
    /// 条带裁切的待确认选择（图片像素坐标）。
    strip_sel: Cell<Option<StripSelection>>,
    /// 进行中的裁剪拖拽。
    cut_drag: Cell<Option<CutDrag>>,
    /// 图像裁剪撤销/重做栈。
    image_history: RefCell<ImageHistory>,
}

define_class!(
    // SAFETY: NSView 没有额外的子类化要求，本类不实现 Drop。
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = EditorIvars]
    struct EditorView;

    impl EditorView {
        // 左上原点，与图片像素坐标（y 向下）一致。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // 首次点击即可开始标注，不需要先激活窗口。
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: &NSEvent) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            srgb_color(0.07, 0.08, 0.09, 1.0).setFill();
            NSRectFill(bounds);

            let area = image_area(rect_from_ns(bounds));
            let pixel_size = self.ivars().pixel_size.get();
            let fit = fit_rect(pixel_size.width, pixel_size.height, area);
            if let Some(image) = self.preview_image() {
                // 原图与预览图尺寸一致，绘制到适配矩形；Retina 由 AppKit 缩放。
                let ns_image = NSImage::initWithCGImage_size(NSImage::alloc(), &image, pixel_size);
                // 视图是 flipped 的：不用 respectFlipped 变体时预览会上下颠倒。
                // SAFETY: 目标/来源矩形与合成参数均有效；hints 传 `None` 使用默认行为。
                unsafe {
                    ns_image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                        ns_rect(fit),
                        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                        NSCompositingOperation::SourceOver,
                        1.0,
                        true,
                        None,
                    );
                }
            }

            // 裁剪覆盖层压在图片之上、工具栏之下。
            self.draw_cut_overlay(fit, pixel_size);

            // 工具栏最后绘制，保证始终压在图片与标注之上。
            self.draw_toolbar();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let point = self.view_point(event);
            // 工具栏命中优先于画布；点在工具栏空白处也吞掉本次点击。
            if self.handle_toolbar_click(point) {
                return;
            }
            let Some((x, y)) = self.image_point(event) else {
                return;
            };
            match self.ivars().cut_tool.get() {
                CutTool::None => {
                    let ivars = self.ivars();
                    ivars.annotating.set(true);
                    ivars.dragged.set(false);
                    ivars.drag_start.set(Some((point.x, point.y)));
                    ivars.editor.borrow_mut().begin_drag(x, y);
                    self.refresh();
                }
                CutTool::RectCrop => self.begin_crop_drag(point, x, y),
                CutTool::StripCut => self.begin_strip_drag(x, y),
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let ivars = self.ivars();
            if ivars.cut_tool.get() != CutTool::None {
                // 裁剪拖拽不走标注编辑器；拖出图片时保留最后一个有效终点。
                if let Some((x, y)) = self.image_point(event) {
                    self.cut_drag_to(x, y);
                    self.setNeedsDisplay(true);
                }
                return;
            }
            if !ivars.annotating.get() {
                return;
            }
            let point = self.view_point(event);
            if let Some((start_x, start_y)) = ivars.drag_start.get() {
                if (point.x - start_x).hypot(point.y - start_y) > DRAG_THRESHOLD {
                    ivars.dragged.set(true);
                }
            }
            // 拖出图片区域时保留最后一个有效终点，不把越界坐标写进图元。
            if let Some((x, y)) = self.image_point(event) {
                let shift = event.modifierFlags().contains(NSEventModifierFlags::Shift);
                ivars
                    .editor
                    .borrow_mut()
                    .drag_to_with_modifier(x, y, shift);
                self.refresh();
            }
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let ivars = self.ivars();
            if ivars.cut_tool.get() != CutTool::None {
                ivars.cut_drag.set(None);
                // 单击（未拖出有效尺寸）不留下空选区。
                if let Some(rect) = ivars.crop_rect.get() {
                    if rect.width < MIN_CROP_SIZE || rect.height < MIN_CROP_SIZE {
                        ivars.crop_rect.set(None);
                    }
                }
                self.setNeedsDisplay(true);
                return;
            }
            if !ivars.annotating.get() {
                return;
            }
            ivars.annotating.set(false);
            let was_click = !ivars.dragged.replace(false);
            ivars.drag_start.set(None);
            let tool = ivars.editor.borrow().tool();
            if was_click {
                // 文字/序号/橡皮擦是点击工具：只有未发生拖拽的单击才提交或删除。
                if let Some((x, y)) = self.image_point(event) {
                    match tool {
                        ToolKind::Text => {
                            if let Some(text) = self.prompt_text() {
                                ivars.editor.borrow_mut().add_text(x, y, text);
                                self.refresh();
                            }
                            return;
                        }
                        ToolKind::Step => {
                            ivars.editor.borrow_mut().add_step(x, y);
                            self.refresh();
                            return;
                        }
                        ToolKind::Eraser => {
                            ivars.editor.borrow_mut().erase_at(x, y);
                            self.refresh();
                            return;
                        }
                        _ => {}
                    }
                }
            }
            ivars.editor.borrow_mut().end_drag();
            self.refresh();
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let modifiers = event.modifierFlags();
            let shift = modifiers.contains(NSEventModifierFlags::Shift);
            // Cmd+Z 撤销、Cmd+Shift+Z 重做；键盘虚拟码 6 对应 Z。
            if modifiers.contains(NSEventModifierFlags::Command) && event.keyCode() == 6 {
                let changed = if shift {
                    self.redo_step()
                } else {
                    self.undo_step()
                };
                if changed {
                    self.refresh();
                }
                return;
            }
            // 裁剪模式下 Enter 确认、Esc 取消并退出；不在裁剪模式时不拦截。
            if self.handle_cut_keys(event.keyCode()) {
                return;
            }
            // 数字键 1–9 与工具栏标注工具等价，0 / Shift+0 切换裁剪；带
            // Command/Control/Option 时不拦截，避免抢占系统与撤销快捷键。
            let command_like = NSEventModifierFlags::Command
                | NSEventModifierFlags::Control
                | NSEventModifierFlags::Option;
            if !modifiers.intersects(command_like)
                && self.handle_tool_shortcut(event.keyCode(), shift)
            {
                return;
            }
        }
    }
);

impl EditorView {
    fn new(
        mtm: MainThreadMarker,
        image: CFRetained<CGImage>,
        pixel_size: NSSize,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(EditorIvars {
            image: RefCell::new(image),
            pixel_size: Cell::new(pixel_size),
            // 图片像素坐标直接交给编辑器，scale 固定 1.0。
            editor: RefCell::new(AnnotationEditor::new(1.0)),
            text_engine: RefCell::new(None),
            preview: RefCell::new(None),
            annotating: Cell::new(false),
            dragged: Cell::new(false),
            drag_start: Cell::new(None),
            shape_kind: Cell::new(ShapeKind::Rect),
            cut_tool: Cell::new(CutTool::None),
            strip_axis: Cell::new(StripAxisMode::Auto),
            crop_rect: Cell::new(None),
            strip_sel: Cell::new(None),
            cut_drag: Cell::new(None),
            image_history: RefCell::new(ImageHistory::default()),
        });
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT),
        );
        // SAFETY: frame 尺寸为正，NSView 的 init 签名正确。
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// 复用窗口时替换图片：清空上一张的标注、裁剪状态与图像历史。
    fn replace_image(&self, image: CFRetained<CGImage>) {
        let width = CGImage::width(Some(&image)) as f64;
        let height = CGImage::height(Some(&image)) as f64;
        let ivars = self.ivars();
        *ivars.image.borrow_mut() = image;
        ivars.pixel_size.set(NSSize::new(width, height));
        *ivars.editor.borrow_mut() = AnnotationEditor::new(1.0);
        ivars.shape_kind.set(ShapeKind::Rect);
        *ivars.preview.borrow_mut() = None;
        ivars.annotating.set(false);
        ivars.dragged.set(false);
        ivars.drag_start.set(None);
        ivars.cut_tool.set(CutTool::None);
        ivars.strip_axis.set(StripAxisMode::Auto);
        ivars.crop_rect.set(None);
        ivars.strip_sel.set(None);
        ivars.cut_drag.set(None);
        *ivars.image_history.borrow_mut() = ImageHistory::default();
        self.setNeedsDisplay(true);
    }

    /// 数字键切换工具或裁剪模式；返回是否命中。
    fn handle_tool_shortcut(&self, key_code: u16, shift: bool) -> bool {
        match shortcut_action(key_code, shift) {
            Some(ShortcutAction::Annotate(tool, shape)) => {
                self.select_tool(tool, shape);
                true
            }
            Some(ShortcutAction::RectCrop) => {
                self.select_cut_tool(CutTool::RectCrop);
                true
            }
            Some(ShortcutAction::StripCut) => {
                self.select_cut_tool(CutTool::StripCut);
                true
            }
            None => false,
        }
    }

    /// 切换工具并同步工具栏高亮；矩形/椭圆共用 Shape 工具，需要额外记录形状种类。
    ///
    /// 选中标注工具同时退出裁剪模式并清空待确认选区。
    fn select_tool(&self, tool: ToolKind, shape: Option<ShapeKind>) {
        let ivars = self.ivars();
        ivars.cut_tool.set(CutTool::None);
        ivars.crop_rect.set(None);
        ivars.strip_sel.set(None);
        ivars.cut_drag.set(None);
        {
            let mut editor = ivars.editor.borrow_mut();
            editor.set_tool(tool);
            if let Some(shape) = shape {
                editor.set_shape_kind(shape);
                ivars.shape_kind.set(shape);
            }
        }
        self.refresh();
    }

    /// 切换裁剪工具：重复点击框选按钮退出裁剪模式；重复点击条带按钮循环轴向
    /// （自动 → 裁剪行 → 裁剪列）。
    fn select_cut_tool(&self, tool: CutTool) {
        let ivars = self.ivars();
        if ivars.cut_tool.get() == tool {
            if tool == CutTool::StripCut {
                let next = match ivars.strip_axis.get() {
                    StripAxisMode::Auto => StripAxisMode::Row,
                    StripAxisMode::Row => StripAxisMode::Column,
                    StripAxisMode::Column => StripAxisMode::Auto,
                };
                ivars.strip_axis.set(next);
            } else {
                ivars.cut_tool.set(CutTool::None);
            }
        } else {
            ivars.cut_tool.set(tool);
        }
        ivars.crop_rect.set(None);
        ivars.strip_sel.set(None);
        ivars.cut_drag.set(None);
        ivars.annotating.set(false);
        {
            // 同值重新 set_tool 会取消进行中的标注拖拽（与 Windows 切换工具一致）。
            let mut editor = ivars.editor.borrow_mut();
            let current = editor.tool();
            editor.set_tool(current);
        }
        self.refresh();
    }

    /// 框选裁剪按下：命中已有框的控点则调整，否则从按下点重新框选。
    fn begin_crop_drag(&self, point: NSPoint, x: f64, y: f64) {
        let ivars = self.ivars();
        if let Some(rect) = ivars.crop_rect.get() {
            let pixel_size = ivars.pixel_size.get();
            let fit = fit_rect(
                pixel_size.width,
                pixel_size.height,
                image_area(rect_from_ns(self.bounds())),
            );
            let view_rect = image_rect_to_view(rect, fit, pixel_size);
            if let Some(handle) = crop_handle_at(view_rect, point.x, point.y, CROP_HANDLE_TOLERANCE)
            {
                ivars.cut_drag.set(Some(CutDrag::Handle {
                    handle,
                    start: (x, y),
                    original: rect,
                }));
                return;
            }
        }
        ivars.crop_rect.set(None);
        ivars.cut_drag.set(Some(CutDrag::NewRect { start: (x, y) }));
    }

    /// 条带裁切按下：清空旧选择，从按下点开始拖拽新的条带。
    fn begin_strip_drag(&self, x: f64, y: f64) {
        let ivars = self.ivars();
        ivars.strip_sel.set(None);
        ivars.cut_drag.set(Some(CutDrag::Strip { start: (x, y) }));
    }

    /// 裁剪拖拽更新：新建/调整裁剪框，或按轴向生成条带选择。
    fn cut_drag_to(&self, x: f64, y: f64) {
        let ivars = self.ivars();
        let Some(drag) = ivars.cut_drag.get() else {
            return;
        };
        let pixel_size = ivars.pixel_size.get();
        let bounds = Rect::new(0.0, 0.0, pixel_size.width, pixel_size.height);
        match drag {
            CutDrag::NewRect { start } => {
                let rect = Rect::from_drag(start, (x, y), bounds);
                ivars
                    .crop_rect
                    .set((rect.width > 0.0 && rect.height > 0.0).then_some(rect));
            }
            CutDrag::Handle {
                handle,
                start,
                original,
            } => {
                let delta = (x - start.0, y - start.1);
                ivars
                    .crop_rect
                    .set(Some(adjust_crop_rect(original, handle, delta, bounds)));
            }
            CutDrag::Strip { start } => {
                let (dx, dy) = ((x - start.0).abs(), (y - start.1).abs());
                let orientation = strip_orientation_for_drag(ivars.strip_axis.get(), dx, dy);
                let (a, b) = match orientation {
                    StripOrientation::Vertical => (start.0.min(x), start.0.max(x)),
                    StripOrientation::Horizontal => (start.1.min(y), start.1.max(y)),
                };
                let limit = match orientation {
                    StripOrientation::Vertical => pixel_size.width,
                    StripOrientation::Horizontal => pixel_size.height,
                };
                let selection = StripSelection {
                    orientation,
                    start: a.round().clamp(0.0, limit) as i32,
                    end: b.round().clamp(0.0, limit) as i32,
                };
                let valid = selection.is_valid(
                    pixel_size.width.max(0.0) as u32,
                    pixel_size.height.max(0.0) as u32,
                );
                ivars.strip_sel.set(valid.then_some(selection));
            }
        }
    }

    /// Enter 确认：执行当前待确认的裁剪；没有有效选区时不做任何事。
    fn confirm_cut(&self) {
        let ivars = self.ivars();
        let pixel_size = ivars.pixel_size.get();
        let width = pixel_size.width.max(0.0) as u32;
        let height = pixel_size.height.max(0.0) as u32;
        let action = match ivars.cut_tool.get() {
            CutTool::RectCrop => ivars.crop_rect.get().map(CutAction::Crop),
            CutTool::StripCut => ivars
                .strip_sel
                .get()
                .filter(|selection| selection.is_valid(width, height))
                .map(CutAction::Strip),
            CutTool::None => None,
        };
        if let Some(action) = action {
            self.apply_cut(action);
        }
    }

    /// 裁剪模式的 Enter / Esc；Esc 取消选区并退出裁剪模式。返回是否消费按键。
    fn handle_cut_keys(&self, key_code: u16) -> bool {
        let ivars = self.ivars();
        if ivars.cut_tool.get() == CutTool::None {
            return false;
        }
        match key_code {
            // 主键盘回车与数字键盘 Enter。
            36 | 76 => {
                self.confirm_cut();
                true
            }
            // Esc：放弃待确认选区并回到标注模式。
            53 => {
                ivars.cut_tool.set(CutTool::None);
                ivars.crop_rect.set(None);
                ivars.strip_sel.set(None);
                ivars.cut_drag.set(None);
                self.setNeedsDisplay(true);
                true
            }
            _ => false,
        }
    }

    /// 执行裁剪：先把已有标注烘焙进像素，再把新图替换为原图。
    ///
    /// 简化说明：裁剪后图元坐标不再与图像对齐，因此这里清空标注编辑器
    /// （含其撤销栈）；撤销只恢复图像像素，不恢复标注。旧图（含烘焙标注）
    /// 进入图像撤销栈，保证误裁可以回退。
    fn apply_cut(&self, action: CutAction) {
        let ivars = self.ivars();
        let image = ivars.image.borrow().clone();
        let Some(mut bitmap) = Bitmap::from_cg_image(&image) else {
            return;
        };
        {
            // 与复制/保存共用同一条渲染路径，把已提交标注与草稿烘焙进像素。
            let mut engine = ivars.text_engine.borrow_mut();
            let engine = engine.get_or_insert_with(TextEngine::new);
            ivars.editor.borrow().render(&mut bitmap, engine);
        }
        let cut = match action {
            CutAction::Crop(rect) => crop_rect(&bitmap, rect),
            CutAction::Strip(selection) => {
                let (start, end) = selection.normalized();
                strip_cut(
                    &bitmap,
                    selection.orientation,
                    start.max(0) as usize,
                    end.max(0) as usize,
                )
            }
        };
        let Some(new_bitmap) = cut else {
            return;
        };
        let (new_width, new_height) = (new_bitmap.width as f64, new_bitmap.height as f64);
        let Some(new_image) = new_bitmap.to_cg_image() else {
            return;
        };
        ivars.image_history.borrow_mut().push(bitmap);
        *ivars.image.borrow_mut() = new_image;
        ivars.pixel_size.set(NSSize::new(new_width, new_height));
        *ivars.editor.borrow_mut() = AnnotationEditor::new(1.0);
        ivars.shape_kind.set(ShapeKind::Rect);
        ivars.crop_rect.set(None);
        ivars.strip_sel.set(None);
        ivars.cut_drag.set(None);
        self.refresh();
    }

    /// 撤销一步：先撤标注，标注栈空时回退到图像裁剪历史。
    fn undo_step(&self) -> bool {
        if self.ivars().editor.borrow_mut().undo() {
            return true;
        }
        self.restore_image(false)
    }

    /// 重做一步：先重做标注，标注栈空时前进到图像裁剪历史。
    fn redo_step(&self) -> bool {
        if self.ivars().editor.borrow_mut().redo() {
            return true;
        }
        self.restore_image(true)
    }

    /// 从图像历史恢复上一步/下一步位图；返回是否有可恢复的历史。
    fn restore_image(&self, forward: bool) -> bool {
        let ivars = self.ivars();
        let image = ivars.image.borrow().clone();
        let Some(current) = Bitmap::from_cg_image(&image) else {
            return false;
        };
        let next = {
            let mut history = ivars.image_history.borrow_mut();
            if forward {
                history.redo(current)
            } else {
                history.undo(current)
            }
        };
        let Some(next) = next else {
            return false;
        };
        let (width, height) = (next.width as f64, next.height as f64);
        let Some(restored) = next.to_cg_image() else {
            return false;
        };
        *ivars.image.borrow_mut() = restored;
        ivars.pixel_size.set(NSSize::new(width, height));
        // 与裁剪一致：图像尺寸变化后旧标注坐标失效，直接清空。
        *ivars.editor.borrow_mut() = AnnotationEditor::new(1.0);
        ivars.shape_kind.set(ShapeKind::Rect);
        *ivars.preview.borrow_mut() = None;
        ivars.crop_rect.set(None);
        ivars.strip_sel.set(None);
        ivars.cut_drag.set(None);
        true
    }

    /// 命中工具栏时执行对应动作并返回 `true`；工具栏优先于画布。
    fn handle_toolbar_click(&self, point: NSPoint) -> bool {
        let layout = toolbar_layout(rect_from_ns(self.bounds()));
        if !rect_contains(layout.bar, point.x, point.y) {
            return false;
        }
        if let Some(button) = layout.button_at(point.x, point.y) {
            self.perform_toolbar_action(button);
        } else {
            self.setNeedsDisplay(true);
        }
        true
    }

    /// 执行工具栏动作；撤销/重做覆盖标注与图像裁剪两套历史。
    fn perform_toolbar_action(&self, button: ToolbarButton) {
        match button {
            ToolbarButton::Rect => self.select_tool(ToolKind::Shape, Some(ShapeKind::Rect)),
            ToolbarButton::Ellipse => self.select_tool(ToolKind::Shape, Some(ShapeKind::Ellipse)),
            ToolbarButton::Arrow => self.select_tool(ToolKind::Arrow, None),
            ToolbarButton::Line => self.select_tool(ToolKind::Line, None),
            ToolbarButton::Highlight => self.select_tool(ToolKind::Highlight, None),
            ToolbarButton::Mosaic => self.select_tool(ToolKind::Mosaic, None),
            ToolbarButton::Text => self.select_tool(ToolKind::Text, None),
            ToolbarButton::Step => self.select_tool(ToolKind::Step, None),
            ToolbarButton::RectCrop => self.select_cut_tool(CutTool::RectCrop),
            ToolbarButton::StripCut => self.select_cut_tool(CutTool::StripCut),
            ToolbarButton::Eraser => self.select_tool(ToolKind::Eraser, None),
            ToolbarButton::Undo => {
                self.undo_step();
                self.refresh();
            }
            ToolbarButton::Redo => {
                self.redo_step();
                self.refresh();
            }
            ToolbarButton::Color => {
                let next = {
                    let editor = self.ivars().editor.borrow();
                    (palette_index(&editor) + 1) % COLOR_PALETTE.len()
                };
                self.ivars()
                    .editor
                    .borrow_mut()
                    .set_color(COLOR_PALETTE[next]);
                self.refresh();
            }
            ToolbarButton::Copy => self.copy_to_clipboard(),
            ToolbarButton::Save => self.save_png(),
            ToolbarButton::Close => {
                if let Some(window) = self.window() {
                    window.orderOut(None);
                }
            }
        }
    }

    /// 是否有需要渲染的标注内容（已提交图元或进行中的拖拽草稿）。
    fn has_annotations(&self) -> bool {
        let editor = self.ivars().editor.borrow();
        if !editor.items().is_empty() {
            return true;
        }
        // 文字/序号/橡皮擦是点击工具，按下时不产生拖拽草稿，不必整图重建。
        self.ivars().annotating.get()
            && matches!(
                editor.tool(),
                ToolKind::Shape
                    | ToolKind::Pen
                    | ToolKind::Highlight
                    | ToolKind::Arrow
                    | ToolKind::Line
                    | ToolKind::Mosaic
            )
    }

    /// 当前要绘制的图片：优先使用带标注的预览缓存，没有标注时直接用原图。
    fn preview_image(&self) -> Option<CFRetained<CGImage>> {
        if let Some(cached) = self.ivars().preview.borrow().as_ref() {
            return Some(cached.clone());
        }
        if !self.has_annotations() {
            return Some(self.ivars().image.borrow().clone());
        }
        match self.render_annotated() {
            Some(rendered) => {
                *self.ivars().preview.borrow_mut() = Some(rendered.clone());
                Some(rendered)
            }
            // 极端情况下重建失败时退回原图，至少仍能看到图片本身。
            None => Some(self.ivars().image.borrow().clone()),
        }
    }

    /// 从原图重建标注后的整图；复制、保存与预览共用，绝不复用已渲染结果。
    fn render_annotated(&self) -> Option<CFRetained<CGImage>> {
        let image = self.ivars().image.borrow().clone();
        let mut bitmap = Bitmap::from_cg_image(&image)?;
        {
            // 文本引擎懒创建；与编辑器分开借用，避免 RefCell 嵌套可变借用。
            let mut engine = self.ivars().text_engine.borrow_mut();
            let engine = engine.get_or_insert_with(TextEngine::new);
            self.ivars().editor.borrow().render(&mut bitmap, engine);
        }
        bitmap.to_cg_image()
    }

    /// 标注变化后清空预览缓存并请求重绘。
    fn refresh(&self) {
        *self.ivars().preview.borrow_mut() = None;
        self.setNeedsDisplay(true);
    }

    /// 渲染后的 PNG 写入系统剪贴板。
    fn copy_to_clipboard(&self) {
        let Some(rendered) = self.render_annotated() else {
            return;
        };
        let Some(data) = png::encode_png(&rendered) else {
            return;
        };
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        // SAFETY: PNG 是合法的粘贴板类型常量。
        unsafe { pasteboard.setData_forType(Some(&data), NSPasteboardTypePNG) };
    }

    /// 渲染后的 PNG 通过保存面板写入文件。
    fn save_png(&self) {
        let Some(rendered) = self.render_annotated() else {
            return;
        };
        let Some(data) = png::encode_png(&rendered) else {
            return;
        };
        let panel = NSSavePanel::savePanel(self.mtm());
        panel.setNameFieldStringValue(&NSString::from_str("PureShot.png"));
        let response = panel.runModal();
        // 保存面板关闭后把键盘焦点还给编辑视图，快捷键继续可用。
        self.restore_focus();
        if response != NSModalResponseOK {
            return;
        }
        let Some(url) = panel.URL() else {
            return;
        };
        // 写盘失败（只读目录、磁盘满）必须告诉用户，否则看起来像保存成功。
        if !data.writeToURL_atomically(&url, true) {
            show_info_alert(
                self.mtm(),
                "保存失败",
                "无法写入所选位置，请换一个目录或检查磁盘空间后重试。",
            );
            // 失败提示框关闭后重新把焦点还给编辑视图，避免后续快捷键失效。
            self.restore_focus();
        }
    }

    /// 用 `NSAlert` + `NSTextField` 读取文字；取消或纯空白返回 `None`。
    fn prompt_text(&self) -> Option<String> {
        let mtm = self.mtm();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("添加文字"));
        alert.setInformativeText(&NSString::from_str("输入要标注的文字："));
        let input = NSTextField::textFieldWithString(&NSString::from_str(""), mtm);
        input.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(260.0, 24.0),
        ));
        alert.setAccessoryView(Some(&input));
        alert.addButtonWithTitle(&NSString::from_str("确定"));
        // 取消按钮显式绑定 Esc；中文标题不会触发 AppKit 的 "Cancel" 自动绑定。
        let cancel = alert.addButtonWithTitle(&NSString::from_str("取消"));
        cancel.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        alert.layout();
        alert.window().setInitialFirstResponder(Some(&input));
        let confirmed = alert.runModal() == NSModalResponseOK;
        let text = input.stringValue().to_string();
        self.restore_focus();
        if confirmed && !text.trim().is_empty() {
            Some(text)
        } else {
            None
        }
    }

    /// 模态框关闭后把键盘焦点还给编辑视图，避免后续快捷键失效。
    fn restore_focus(&self) {
        if let Some(window) = self.window() {
            window.makeKeyAndOrderFront(None);
            window.makeFirstResponder(Some(self));
        }
    }

    fn view_point(&self, event: &NSEvent) -> NSPoint {
        self.convertPoint_fromView(event.locationInWindow(), None)
    }

    /// 鼠标位置 → 图片物理像素坐标；落在图片外返回 `None`。
    fn image_point(&self, event: &NSEvent) -> Option<(f64, f64)> {
        let point = self.view_point(event);
        let pixel_size = self.ivars().pixel_size.get();
        let fit = fit_rect(
            pixel_size.width,
            pixel_size.height,
            image_area(rect_from_ns(self.bounds())),
        );
        view_to_image(point.x, point.y, fit, pixel_size.width, pixel_size.height)
    }

    /// 绘制裁剪覆盖层：框外暗化 + 白色框线/控点，或条带红色选区，以及底部提示。
    fn draw_cut_overlay(&self, fit: Rect, pixel_size: NSSize) {
        let ivars = self.ivars();
        let tool = ivars.cut_tool.get();
        if tool == CutTool::None {
            return;
        }
        let hint = match tool {
            CutTool::RectCrop => "拖拽框选，拖动控点微调，Enter 确认，Esc 取消".to_string(),
            CutTool::StripCut => {
                let axis = match ivars.strip_axis.get() {
                    StripAxisMode::Auto => "自动",
                    StripAxisMode::Row => "裁剪行",
                    StripAxisMode::Column => "裁剪列",
                };
                format!("拖拽选择要删除的条带（{axis}），Enter 确认，Esc 取消")
            }
            CutTool::None => String::new(),
        };
        draw_hint(&hint, image_area(rect_from_ns(self.bounds())));
        match tool {
            CutTool::RectCrop => {
                let Some(rect) = ivars.crop_rect.get() else {
                    return;
                };
                let view = image_rect_to_view(rect, fit, pixel_size);
                // 框外暗化：图片适配矩形内、裁剪框外的四个矩形。
                srgb_color(0.0, 0.0, 0.0, 0.45).setFill();
                let shades = [
                    Rect::new(fit.x, fit.y, fit.width, (view.y - fit.y).max(0.0)),
                    Rect::new(
                        fit.x,
                        view.y + view.height,
                        fit.width,
                        (fit.y + fit.height - view.y - view.height).max(0.0),
                    ),
                    Rect::new(fit.x, view.y, (view.x - fit.x).max(0.0), view.height),
                    Rect::new(
                        view.x + view.width,
                        view.y,
                        (fit.x + fit.width - view.x - view.width).max(0.0),
                        view.height,
                    ),
                ];
                for shade in shades {
                    if shade.width > 0.0 && shade.height > 0.0 {
                        NSRectFill(ns_rect(shade));
                    }
                }
                let border = NSBezierPath::bezierPathWithRect(ns_rect(view));
                stroke_path(&border, &srgb_color(1.0, 1.0, 1.0, 0.95), 1.4);
                let handle_color = srgb_color(1.0, 1.0, 1.0, 0.95);
                for point in crop_handle_points(view) {
                    handle_color.setFill();
                    NSRectFill(NSRect::new(
                        NSPoint::new(
                            point.0 - CROP_HANDLE_SIZE * 0.5,
                            point.1 - CROP_HANDLE_SIZE * 0.5,
                        ),
                        NSSize::new(CROP_HANDLE_SIZE, CROP_HANDLE_SIZE),
                    ));
                }
            }
            CutTool::StripCut => {
                let Some(selection) = ivars.strip_sel.get() else {
                    return;
                };
                let view = strip_selection_view_rect(selection, fit, pixel_size);
                srgb_color(1.0, 0.30, 0.25, 0.32).setFill();
                NSRectFill(ns_rect(view));
                let border = NSBezierPath::bezierPathWithRect(ns_rect(view));
                stroke_path(&border, &srgb_color(1.0, 0.42, 0.36, 0.95), 1.6);
            }
            CutTool::None => {}
        }
    }

    /// 绘制顶部工具栏（深色圆角条 + 图标），坐标全部为视图点。
    fn draw_toolbar(&self) {
        let layout = toolbar_layout(rect_from_ns(self.bounds()));
        let bar_path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            ns_rect(layout.bar),
            TOOLBAR_RADIUS,
            TOOLBAR_RADIUS,
        );
        srgb_color(0.10, 0.11, 0.13, 0.96).setFill();
        bar_path.fill();
        bar_path.setLineWidth(1.0);
        srgb_color(1.0, 1.0, 1.0, 0.16).setStroke();
        bar_path.stroke();

        let editor = self.ivars().editor.borrow();
        let tool = editor.tool();
        let shape = self.ivars().shape_kind.get();
        let cut_tool = self.ivars().cut_tool.get();
        let strip_axis = self.ivars().strip_axis.get();
        let color_index = palette_index(&editor);
        for (button, rect) in TOOLBAR_BUTTONS.iter().zip(layout.buttons.iter()) {
            if toolbar_button_active(*button, tool, shape, cut_tool) {
                let active = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    ns_rect(*rect),
                    TOOLBAR_BUTTON_RADIUS,
                    TOOLBAR_BUTTON_RADIUS,
                );
                srgb_color(1.0, 1.0, 1.0, 0.26).setFill();
                active.fill();
            }
            draw_toolbar_icon(*button, *rect, color_index, strip_axis);
        }
    }
}

/// 当前工具对应的按钮高亮；撤销/重做/颜色/复制/保存/关闭不常驻高亮。
fn toolbar_button_active(
    button: ToolbarButton,
    tool: ToolKind,
    shape: ShapeKind,
    cut_tool: CutTool,
) -> bool {
    match button {
        ToolbarButton::RectCrop => cut_tool == CutTool::RectCrop,
        ToolbarButton::StripCut => cut_tool == CutTool::StripCut,
        // 裁剪模式下不再高亮标注工具，避免误以为当前仍在标注。
        _ if cut_tool != CutTool::None => false,
        ToolbarButton::Rect => tool == ToolKind::Shape && shape == ShapeKind::Rect,
        ToolbarButton::Ellipse => tool == ToolKind::Shape && shape == ShapeKind::Ellipse,
        ToolbarButton::Arrow => tool == ToolKind::Arrow,
        ToolbarButton::Line => tool == ToolKind::Line,
        ToolbarButton::Highlight => tool == ToolKind::Highlight,
        ToolbarButton::Mosaic => tool == ToolKind::Mosaic,
        ToolbarButton::Text => tool == ToolKind::Text,
        ToolbarButton::Step => tool == ToolKind::Step,
        ToolbarButton::Eraser => tool == ToolKind::Eraser,
        ToolbarButton::Undo
        | ToolbarButton::Redo
        | ToolbarButton::Color
        | ToolbarButton::Copy
        | ToolbarButton::Save
        | ToolbarButton::Close => false,
    }
}

/// 当前颜色在共享色板中的下标；颜色不在色板内时回退到 0。
fn palette_index(editor: &AnnotationEditor) -> usize {
    let color = editor.color();
    COLOR_PALETTE
        .iter()
        .position(|swatch| *swatch == color)
        .unwrap_or(0)
}

/// 用简单几何绘制工具栏图标；坐标基于按钮中心，Retina 由 AppKit 缩放。
fn draw_toolbar_icon(
    button: ToolbarButton,
    rect: Rect,
    color_index: usize,
    strip_axis: StripAxisMode,
) {
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    let ink = srgb_color(0.96, 0.97, 0.98, 0.94);
    match button {
        ToolbarButton::Rect => {
            let frame = NSRect::new(NSPoint::new(cx - 8.0, cy - 6.5), NSSize::new(16.0, 13.0));
            stroke_path(&NSBezierPath::bezierPathWithRect(frame), &ink, 1.6);
        }
        ToolbarButton::Ellipse => {
            let frame = NSRect::new(NSPoint::new(cx - 8.0, cy - 6.5), NSSize::new(16.0, 13.0));
            stroke_path(&NSBezierPath::bezierPathWithOvalInRect(frame), &ink, 1.6);
        }
        ToolbarButton::Arrow => draw_arrow_icon(cx, cy, &ink),
        ToolbarButton::Line => {
            stroke_segment((cx - 8.0, cy + 7.0), (cx + 8.0, cy - 7.0), &ink, 1.8);
        }
        ToolbarButton::Highlight => {
            // 区域高亮：半透明黄色填充矩形 + 边框，对应画布上的高亮区域。
            let frame = NSRect::new(NSPoint::new(cx - 8.0, cy - 6.0), NSSize::new(16.0, 12.0));
            let path = NSBezierPath::bezierPathWithRect(frame);
            srgb_color(1.0, 0.83, 0.28, 0.45).setFill();
            path.fill();
            stroke_path(&path, &srgb_color(1.0, 0.83, 0.28, 0.95), 1.4);
        }
        ToolbarButton::Mosaic => draw_mosaic_icon(cx, cy),
        ToolbarButton::Text => draw_centered_glyph("T", rect, 15.0, &ink),
        ToolbarButton::Step => {
            // 序号：圆环内数字 1，呼应画布上的序号标注。
            let frame = NSRect::new(NSPoint::new(cx - 8.5, cy - 8.5), NSSize::new(17.0, 17.0));
            stroke_path(&NSBezierPath::bezierPathWithOvalInRect(frame), &ink, 1.4);
            draw_centered_glyph("1", rect, 13.0, &ink);
        }
        ToolbarButton::Eraser => draw_eraser_icon(cx, cy, &ink),
        ToolbarButton::RectCrop => {
            // 裁剪：方框 + 左上/右下角标，示意框选后保留框内像素。
            let frame = NSRect::new(NSPoint::new(cx - 7.0, cy - 6.0), NSSize::new(14.0, 12.0));
            stroke_path(&NSBezierPath::bezierPathWithRect(frame), &ink, 1.2);
            stroke_segment((cx - 9.5, cy - 8.5), (cx - 4.0, cy - 8.5), &ink, 1.6);
            stroke_segment((cx - 9.5, cy - 8.5), (cx - 9.5, cy - 3.0), &ink, 1.6);
            stroke_segment((cx + 9.5, cy + 8.5), (cx + 4.0, cy + 8.5), &ink, 1.6);
            stroke_segment((cx + 9.5, cy + 8.5), (cx + 9.5, cy + 3.0), &ink, 1.6);
        }
        ToolbarButton::StripCut => {
            // 条带裁切：按轴向模式画中间断开的一条横带/竖带。
            let horizontal = !matches!(strip_axis, StripAxisMode::Column);
            let vertical = !matches!(strip_axis, StripAxisMode::Row);
            if horizontal {
                stroke_segment((cx - 8.0, cy - 3.5), (cx - 2.0, cy - 3.5), &ink, 2.4);
                stroke_segment((cx + 2.0, cy - 3.5), (cx + 8.0, cy - 3.5), &ink, 2.4);
            }
            if vertical {
                stroke_segment((cx, cy + 1.0), (cx, cy + 3.5), &ink, 2.4);
                stroke_segment((cx, cy + 6.0), (cx, cy + 8.5), &ink, 2.4);
            }
        }
        ToolbarButton::Undo => draw_history_icon(cx, cy, &ink, false),
        ToolbarButton::Redo => draw_history_icon(cx, cy, &ink, true),
        ToolbarButton::Color => {
            // 颜色按钮显示当前色板颜色，点击按 COLOR_PALETTE 顺序循环。
            let swatch = COLOR_PALETTE[color_index % COLOR_PALETTE.len()];
            let color = srgb_color(
                swatch.r as f64 / 255.0,
                swatch.g as f64 / 255.0,
                swatch.b as f64 / 255.0,
                swatch.a as f64 / 255.0,
            );
            let frame = NSRect::new(NSPoint::new(cx - 7.5, cy - 7.5), NSSize::new(15.0, 15.0));
            let circle = NSBezierPath::bezierPathWithOvalInRect(frame);
            color.setFill();
            circle.fill();
            stroke_path(&circle, &srgb_color(1.0, 1.0, 1.0, 0.9), 1.4);
        }
        ToolbarButton::Copy => {
            // 复制：两个重叠的圆角矩形，前层先用工具栏底色遮住后层。
            let back = NSRect::new(NSPoint::new(cx - 7.0, cy - 7.5), NSSize::new(11.0, 12.0));
            let back_path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(back, 2.0, 2.0);
            stroke_path(&back_path, &ink, 1.4);
            let front = NSRect::new(NSPoint::new(cx - 3.0, cy - 3.5), NSSize::new(11.0, 12.0));
            let front_path =
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(front, 2.0, 2.0);
            srgb_color(0.10, 0.11, 0.13, 0.96).setFill();
            front_path.fill();
            stroke_path(&front_path, &ink, 1.4);
        }
        ToolbarButton::Save => {
            // 保存：向下箭头 + 底部托盘，表示导出到文件。
            stroke_segment((cx, cy - 8.0), (cx, cy + 1.0), &ink, 1.7);
            stroke_segment((cx - 3.5, cy - 2.5), (cx, cy + 1.0), &ink, 1.7);
            stroke_segment((cx + 3.5, cy - 2.5), (cx, cy + 1.0), &ink, 1.7);
            stroke_segment((cx - 7.0, cy + 7.5), (cx + 7.0, cy + 7.5), &ink, 1.6);
        }
        ToolbarButton::Close => {
            let red = srgb_color(0.95, 0.36, 0.33, 0.98);
            stroke_segment((cx - 6.5, cy - 6.5), (cx + 6.5, cy + 6.5), &red, 1.9);
            stroke_segment((cx + 6.5, cy - 6.5), (cx - 6.5, cy + 6.5), &red, 1.9);
        }
    }
}

/// 橡皮擦图标：倾斜的方块，中间一条分隔线。
fn draw_eraser_icon(cx: f64, cy: f64, ink: &NSColor) {
    let angle = -std::f64::consts::FRAC_PI_4;
    let (sin, cos) = angle.sin_cos();
    let rotate = |x: f64, y: f64| (cx + x * cos - y * sin, cy + x * sin + y * cos);
    let corners = [
        rotate(-7.0, -4.5),
        rotate(7.0, -4.5),
        rotate(7.0, 4.5),
        rotate(-7.0, 4.5),
    ];
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(corners[0].0, corners[0].1));
    for &(x, y) in &corners[1..] {
        path.lineToPoint(NSPoint::new(x, y));
    }
    path.closePath();
    stroke_path(&path, ink, 1.4);
    stroke_segment(rotate(0.0, -4.5), rotate(0.0, 4.5), ink, 1.2);
}

/// 箭头图标：箭杆从右下指向左上，实心三角箭头收尾。
fn draw_arrow_icon(cx: f64, cy: f64, ink: &NSColor) {
    let start = (cx - 7.5, cy + 7.0);
    let end = (cx + 7.5, cy - 7.0);
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    let length = (dx * dx + dy * dy).sqrt();
    if length < 1e-6 {
        return;
    }
    let (ux, uy) = (dx / length, dy / length);
    let head = 6.0;
    let base = (end.0 - ux * head, end.1 - uy * head);
    stroke_segment(start, base, ink, 1.7);
    let (px, py) = (-uy * 3.6, ux * 3.6);
    fill_points(
        &[end, (base.0 + px, base.1 + py), (base.0 - px, base.1 - py)],
        ink,
    );
}

/// 马赛克图标：3×3 棋盘格小块，深浅交替。
fn draw_mosaic_icon(cx: f64, cy: f64) {
    let cell = 4.0;
    let gap = 1.0;
    let total = cell * 3.0 + gap * 2.0;
    let x0 = cx - total * 0.5;
    let y0 = cy - total * 0.5;
    for row in 0..3 {
        for col in 0..3 {
            let alpha = if (row + col) % 2 == 0 { 0.95 } else { 0.5 };
            let color = srgb_color(0.96, 0.97, 0.98, alpha);
            color.setFill();
            NSRectFill(NSRect::new(
                NSPoint::new(
                    x0 + col as f64 * (cell + gap),
                    y0 + row as f64 * (cell + gap),
                ),
                NSSize::new(cell, cell),
            ));
        }
    }
}

/// 用 NSString 绘制居中的单字符图标（T / 1），字号为视图点。
fn draw_centered_glyph(text: &str, rect: Rect, size: f64, color: &NSColor) {
    let font = NSFont::boldSystemFontOfSize(size);
    let attributes = text_attributes(&font, color);
    let string = NSString::from_str(text);
    // SAFETY: 属性字典的键值类型与 NSStringDrawing 约定一致。
    let glyph = unsafe { string.sizeWithAttributes(Some(&attributes)) };
    let x = rect.x + (rect.width - glyph.width) * 0.5;
    let y = rect.y + (rect.height - glyph.height) * 0.5;
    // SAFETY: 同上，字符串与属性字典在调用期间均有效。
    unsafe { string.drawAtPoint_withAttributes(NSPoint::new(x, y), Some(&attributes)) };
}

/// 构造 NSStringDrawing 需要的字体/前景色属性字典。
fn text_attributes(
    font: &NSFont,
    color: &NSColor,
) -> Retained<NSDictionary<NSAttributedStringKey, AnyObject>> {
    // SAFETY: 两个键都是 AppKit 导出的属性名常量。
    let keys: [&NSAttributedStringKey; 2] =
        unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    NSDictionary::from_slices(&keys, &[as_any_object(font), as_any_object(color)])
}

/// 把 Objective-C 对象借用为 `AnyObject`（属性字典的值需要统一类型）。
fn as_any_object<T: Message>(object: &T) -> &AnyObject {
    // SAFETY: 所有 Objective-C 对象共享同一指针表示。
    unsafe { &*(object as *const T as *const AnyObject) }
}

/// 撤销/重做图标：拱形弯箭头；`mirrored` 水平镜像以区分两个方向。
fn draw_history_icon(cx: f64, cy: f64, ink: &NSColor, mirrored: bool) {
    let direction = if mirrored { -1.0 } else { 1.0 };
    let start = (cx - 6.5 * direction, cy + 7.0);
    let end = (cx + 6.5 * direction, cy + 7.0);
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(start.0, start.1));
    path.curveToPoint_controlPoint1_controlPoint2(
        NSPoint::new(end.0, end.1),
        NSPoint::new(cx - 8.0 * direction, cy - 8.0),
        NSPoint::new(cx + 8.0 * direction, cy - 8.0),
    );
    stroke_path(&path, ink, 1.8);

    // 箭头落在起点外侧，方向与曲线进入起点的切线相反（朝下）。
    let (tx, ty) = (1.5 * direction, 15.0);
    let length = (tx * tx + ty * ty).sqrt();
    let (ux, uy) = (tx / length, ty / length);
    let tip = (start.0 + ux * 3.5, start.1 + uy * 3.5);
    let base = (start.0 - ux * 2.0, start.1 - uy * 2.0);
    let (px, py) = (-uy * 3.4, ux * 3.4);
    fill_points(
        &[tip, (base.0 + px, base.1 + py), (base.0 - px, base.1 - py)],
        ink,
    );
}

fn srgb_color(red: f64, green: f64, blue: f64, alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, alpha)
}

fn stroke_path(path: &NSBezierPath, color: &NSColor, width: f64) {
    path.setLineWidth(width);
    path.setLineCapStyle(NSLineCapStyle::Round);
    path.setLineJoinStyle(NSLineJoinStyle::Round);
    color.setStroke();
    path.stroke();
}

fn stroke_segment(from: (f64, f64), to: (f64, f64), color: &NSColor, width: f64) {
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(from.0, from.1));
    path.lineToPoint(NSPoint::new(to.0, to.1));
    stroke_path(&path, color, width);
}

/// 填充闭合多边形（箭头头部用）。
fn fill_points(points: &[(f64, f64)], color: &NSColor) {
    if points.len() < 3 {
        return;
    }
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(points[0].0, points[0].1));
    for &(x, y) in &points[1..] {
        path.lineToPoint(NSPoint::new(x, y));
    }
    path.closePath();
    color.setFill();
    path.fill();
}

fn ns_rect(rect: Rect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        NSSize::new(rect.width, rect.height),
    )
}

fn rect_from_ns(rect: NSRect) -> Rect {
    Rect::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    )
}

/// 视图点是否落在矩形内；右/下边界为开区间。
fn rect_contains(rect: Rect, x: f64, y: f64) -> bool {
    (rect.x..rect.x + rect.width).contains(&x) && (rect.y..rect.y + rect.height).contains(&y)
}

fn show_info_alert(mtm: MainThreadMarker, title: &str, message: &str) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    alert.addButtonWithTitle(&NSString::from_str("好"));
    alert.runModal();
}

#[cfg(test)]
mod tests {
    use super::*;
    use pureshot_core::Rgba;

    fn area() -> Rect {
        Rect::new(10.0, 60.0, 800.0, 600.0)
    }

    #[test]
    fn fit_scale_preserves_aspect_and_never_upscales() {
        assert!((fit_scale(4000.0, 2000.0, 1000.0, 800.0) - 0.25).abs() < 1e-9);
        assert!((fit_scale(2000.0, 4000.0, 1000.0, 800.0) - 0.2).abs() < 1e-9);
        // 小图不放大，避免被插值糊化。
        assert_eq!(fit_scale(200.0, 100.0, 1000.0, 800.0), 1.0);
        // 非法尺寸回退 1，不产生 NaN 或除零。
        assert_eq!(fit_scale(0.0, 100.0, 1000.0, 800.0), 1.0);
        assert_eq!(fit_scale(f64::NAN, 100.0, 1000.0, 800.0), 1.0);
    }

    #[test]
    fn fit_rect_centers_image_in_area() {
        let fit = fit_rect(4000.0, 2000.0, area());
        assert!((fit.width - 800.0).abs() < 1e-9, "width = {}", fit.width);
        assert!((fit.height - 400.0).abs() < 1e-9, "height = {}", fit.height);
        assert!((fit.x - 10.0).abs() < 1e-9, "x = {}", fit.x);
        assert!((fit.y - 160.0).abs() < 1e-9, "y = {}", fit.y);

        // 小图保持原始尺寸并在区域内居中。
        let small = fit_rect(100.0, 50.0, area());
        assert_eq!((small.width, small.height), (100.0, 50.0));
        assert!((small.x - 360.0).abs() < 1e-9, "x = {}", small.x);
        assert!((small.y - 335.0).abs() < 1e-9, "y = {}", small.y);
    }

    #[test]
    fn view_to_image_maps_center_and_rejects_outside() {
        let fit = Rect::new(10.0, 60.0, 800.0, 400.0);
        let center = view_to_image(410.0, 260.0, fit, 4000.0, 2000.0).expect("中心点应命中");
        assert!((center.0 - 2000.0).abs() < 1e-9, "px = {}", center.0);
        assert!((center.1 - 1000.0).abs() < 1e-9, "py = {}", center.1);

        // 左上贴边映射到像素 0；右下贴边夹到最大像素索引。
        assert_eq!(
            view_to_image(10.0, 60.0, fit, 4000.0, 2000.0),
            Some((0.0, 0.0))
        );
        let edge = view_to_image(810.0, 460.0, fit, 4000.0, 2000.0).expect("右下角应命中");
        assert!((edge.0 - 3999.0).abs() < 1e-9, "px = {}", edge.0);
        assert!((edge.1 - 1999.0).abs() < 1e-9, "py = {}", edge.1);

        // 图片外与非有限坐标都不应转换。
        assert_eq!(view_to_image(9.0, 60.0, fit, 4000.0, 2000.0), None);
        assert_eq!(view_to_image(410.0, 59.0, fit, 4000.0, 2000.0), None);
        assert_eq!(view_to_image(f64::NAN, 260.0, fit, 4000.0, 2000.0), None);
        assert_eq!(view_to_image(410.0, 260.0, fit, 0.0, 2000.0), None);
    }

    #[test]
    fn toolbar_layout_places_buttons_and_hit_tests() {
        let layout = toolbar_layout(Rect::new(0.0, 0.0, 900.0, 600.0));
        assert!((layout.bar.width - TOOLBAR_WIDTH).abs() < 1e-9);
        assert!((layout.bar.x - (900.0 - TOOLBAR_WIDTH) * 0.5).abs() < 1e-9);

        for (index, rect) in layout.buttons.iter().enumerate() {
            assert!(
                rect.x >= layout.bar.x && rect.x + rect.width <= layout.bar.x + layout.bar.width,
                "按钮 {index} 超出工具栏"
            );
            let center = (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
            assert_eq!(
                layout.button_at(center.0, center.1),
                Some(TOOLBAR_BUTTONS[index])
            );
        }

        // 按钮间隙与工具栏外不命中。
        let first = layout.buttons[0];
        let gap_x = first.x + first.width + TOOLBAR_SPACING * 0.5;
        assert_eq!(layout.button_at(gap_x, first.y + first.height * 0.5), None);
        assert_eq!(
            layout.button_at(layout.bar.x, layout.bar.y + layout.bar.height + 1.0),
            None
        );

        // 窗口过窄时工具栏贴左，按钮仍完整落在条内。
        let narrow = toolbar_layout(Rect::new(0.0, 0.0, 200.0, 300.0));
        assert!((narrow.bar.x - TOOLBAR_MARGIN).abs() < 1e-9);
    }

    #[test]
    fn shortcut_maps_digits_and_zero_to_tools() {
        assert_eq!(
            shortcut_action(18, false),
            Some(ShortcutAction::Annotate(
                ToolKind::Shape,
                Some(ShapeKind::Rect)
            ))
        );
        assert_eq!(
            shortcut_action(19, false),
            Some(ShortcutAction::Annotate(
                ToolKind::Shape,
                Some(ShapeKind::Ellipse)
            ))
        );
        assert_eq!(
            shortcut_action(20, false),
            Some(ShortcutAction::Annotate(ToolKind::Arrow, None))
        );
        assert_eq!(
            shortcut_action(21, false),
            Some(ShortcutAction::Annotate(ToolKind::Line, None))
        );
        assert_eq!(
            shortcut_action(23, false),
            Some(ShortcutAction::Annotate(ToolKind::Highlight, None))
        );
        assert_eq!(
            shortcut_action(22, false),
            Some(ShortcutAction::Annotate(ToolKind::Mosaic, None))
        );
        assert_eq!(
            shortcut_action(26, false),
            Some(ShortcutAction::Annotate(ToolKind::Text, None))
        );
        assert_eq!(
            shortcut_action(28, false),
            Some(ShortcutAction::Annotate(ToolKind::Step, None))
        );
        // 9 仍是橡皮擦，不随按钮插入而改变。
        assert_eq!(
            shortcut_action(25, false),
            Some(ShortcutAction::Annotate(ToolKind::Eraser, None))
        );
        // 0 / Shift+0 切换两种裁剪。
        assert_eq!(shortcut_action(29, false), Some(ShortcutAction::RectCrop));
        assert_eq!(shortcut_action(29, true), Some(ShortcutAction::StripCut));
        assert_eq!(shortcut_action(0, false), None);
    }

    /// 生成用于像素断言的测试位图：B = x、G = y、R = x + y、A = 255。
    fn test_bitmap(width: u32, height: u32) -> Bitmap {
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let i = ((y * width + x) * 4) as usize;
                bgra[i] = (x & 0xFF) as u8;
                bgra[i + 1] = (y & 0xFF) as u8;
                bgra[i + 2] = ((x + y) & 0xFF) as u8;
                bgra[i + 3] = 255;
            }
        }
        Bitmap {
            width,
            height,
            bgra,
        }
    }

    #[test]
    fn crop_rect_extracts_exact_subregion() {
        let bitmap = test_bitmap(80, 60);
        let cropped = crop_rect(&bitmap, Rect::new(10.0, 12.0, 30.0, 20.0)).expect("裁剪应成功");
        assert_eq!((cropped.width, cropped.height), (30, 20));
        // 首像素对应原图 (10, 12)，末像素对应 (39, 31)。
        assert_eq!(cropped.get(0, 0), Some(Rgba::new(22, 12, 10, 255)));
        assert_eq!(cropped.get(29, 19), Some(Rgba::new(70, 31, 39, 255)));
    }

    #[test]
    fn crop_rect_rejects_out_of_bounds_and_tiny_rects() {
        let bitmap = test_bitmap(40, 30);
        // 左/上/右/下越界一律拒绝，不做静默夹取。
        assert!(crop_rect(&bitmap, Rect::new(-1.0, 0.0, 20.0, 20.0)).is_none());
        assert!(crop_rect(&bitmap, Rect::new(0.0, -1.0, 20.0, 20.0)).is_none());
        assert!(crop_rect(&bitmap, Rect::new(30.0, 0.0, 20.0, 20.0)).is_none());
        assert!(crop_rect(&bitmap, Rect::new(0.0, 20.0, 20.0, 20.0)).is_none());
        // 结果小于 8×8 视为误触。
        assert!(crop_rect(&bitmap, Rect::new(0.0, 0.0, 7.0, 7.0)).is_none());
        assert!(crop_rect(&bitmap, Rect::new(0.0, 0.0, 20.0, 7.0)).is_none());
        // 非有限坐标拒绝。
        assert!(crop_rect(&bitmap, Rect::new(f64::NAN, 0.0, 20.0, 20.0)).is_none());
        // 整图矩形合法。
        assert!(crop_rect(&bitmap, Rect::new(0.0, 0.0, 40.0, 30.0)).is_some());
    }

    #[test]
    fn strip_cut_removes_columns_and_joins_halves() {
        let bitmap = test_bitmap(60, 40);
        // 删除 x=20..35 的 15 列，保留左右两侧并拼接（总宽 45）。
        let cut = strip_cut(&bitmap, StripOrientation::Vertical, 20, 35).expect("删列应成功");
        assert_eq!((cut.width, cut.height), (45, 40));
        // x=19 仍是原 x=19；x=20 紧接原 x=35；末列来自原 x=59。
        assert_eq!(cut.get(19, 5), Some(Rgba::new(24, 5, 19, 255)));
        assert_eq!(cut.get(20, 5), Some(Rgba::new(40, 5, 35, 255)));
        assert_eq!(cut.get(44, 0), Some(Rgba::new(59, 0, 59, 255)));
    }

    #[test]
    fn strip_cut_removes_rows_and_joins_halves() {
        let bitmap = test_bitmap(60, 40);
        // 删除 y=10..22 的行，保留上下两侧并拼接（总高 28）。
        let cut = strip_cut(&bitmap, StripOrientation::Horizontal, 10, 22).expect("删行应成功");
        assert_eq!((cut.width, cut.height), (60, 28));
        assert_eq!(cut.get(7, 9), Some(Rgba::new(16, 9, 7, 255)));
        assert_eq!(cut.get(7, 10), Some(Rgba::new(29, 22, 7, 255)));
        // 反向、越界、空区间与删空整图都拒绝。
        assert!(strip_cut(&bitmap, StripOrientation::Horizontal, 22, 10).is_none());
        assert!(strip_cut(&bitmap, StripOrientation::Vertical, 0, 61).is_none());
        assert!(strip_cut(&bitmap, StripOrientation::Vertical, 10, 10).is_none());
        assert!(strip_cut(&bitmap, StripOrientation::Vertical, 0, 60).is_none());
    }

    #[test]
    fn strip_orientation_auto_uses_longer_drag_axis() {
        // 横向拖拽（宽 > 高）删除整列；纵向拖拽删除整行。
        assert_eq!(
            strip_orientation_for_drag(StripAxisMode::Auto, 120.0, 20.0),
            StripOrientation::Vertical
        );
        assert_eq!(
            strip_orientation_for_drag(StripAxisMode::Auto, 20.0, 120.0),
            StripOrientation::Horizontal
        );
        // 固定模式忽略拖拽长短轴。
        assert_eq!(
            strip_orientation_for_drag(StripAxisMode::Row, 120.0, 20.0),
            StripOrientation::Horizontal
        );
        assert_eq!(
            strip_orientation_for_drag(StripAxisMode::Column, 20.0, 120.0),
            StripOrientation::Vertical
        );
    }

    #[test]
    fn image_history_undo_restores_previous_bitmap_and_redo_reapplies() {
        let original = test_bitmap(80, 60);
        let cropped = crop_rect(&original, Rect::new(10.0, 10.0, 40.0, 30.0)).expect("裁剪");
        let mut history = ImageHistory::default();
        history.push(original);
        // 撤销：当前裁剪图进入重做栈，返回裁剪前的原图。
        let restored = history.undo(cropped).expect("应可撤销");
        assert_eq!((restored.width, restored.height), (80, 60));
        assert_eq!(restored.get(0, 0), Some(Rgba::new(0, 0, 0, 255)));
        // 撤销栈已空，再撤销返回 None 且不改变状态。
        assert!(history.undo(test_bitmap(4, 4)).is_none());
        // 重做：返回上一步的裁剪结果，内容与原裁剪一致。
        let redone = history.redo(test_bitmap(80, 60)).expect("应可重做");
        assert_eq!((redone.width, redone.height), (40, 30));
        assert_eq!(redone.get(0, 0), Some(Rgba::new(20, 10, 10, 255)));
    }

    #[test]
    fn image_history_keeps_at_most_twelve_steps_and_clears_redo() {
        let mut history = ImageHistory::default();
        for _ in 0..MAX_IMAGE_UNDO + 2 {
            history.push(test_bitmap(4, 4));
        }
        assert_eq!(history.undo.len(), MAX_IMAGE_UNDO);
        // 新的裁剪会清空重做栈。
        let _ = history.undo(test_bitmap(2, 2));
        assert!(!history.redo.is_empty());
        history.push(test_bitmap(3, 3));
        assert!(history.redo.is_empty());
    }

    #[test]
    fn adjust_crop_rect_keeps_opposite_edge_and_minimum_size() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 80.0);
        let original = Rect::new(20.0, 10.0, 40.0, 30.0);
        // 拖左边界向右 10：右边界不动。
        let adjusted = adjust_crop_rect(original, CropHandle::Left, (10.0, 0.0), bounds);
        assert_eq!((adjusted.x, adjusted.width), (30.0, 30.0));
        // 拖过右边界时保留最小 8 像素宽。
        let clamped = adjust_crop_rect(original, CropHandle::Left, (100.0, 0.0), bounds);
        assert_eq!(clamped.width, MIN_CROP_SIZE);
        // 整体移动不会超出图片。
        let moved = adjust_crop_rect(original, CropHandle::Move, (1000.0, 1000.0), bounds);
        assert_eq!((moved.x, moved.y), (60.0, 50.0));
        assert_eq!((moved.width, moved.height), (40.0, 30.0));
    }

    #[test]
    fn strip_selection_requires_minimum_cut_and_kept_pixels() {
        let selection = StripSelection {
            orientation: StripOrientation::Vertical,
            start: 20,
            end: 35,
        };
        assert!(selection.is_valid(60, 40));
        // 反向区间规范化后同样合法。
        let reversed = StripSelection {
            orientation: StripOrientation::Vertical,
            start: 35,
            end: 20,
        };
        assert_eq!(reversed.normalized(), (20, 35));
        assert!(reversed.is_valid(60, 40));
        // 删除不足 4 像素或保留不足 16 像素都拒绝。
        assert!(!(StripSelection {
            orientation: StripOrientation::Vertical,
            start: 10,
            end: 12,
        })
        .is_valid(60, 40));
        assert!(!(StripSelection {
            orientation: StripOrientation::Vertical,
            start: 15,
            end: 60,
        })
        .is_valid(60, 40));
    }
}
