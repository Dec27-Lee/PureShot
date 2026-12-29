//! 截图会话交互状态机模块（与 Win32 窗口完全解耦）。
//!
//! 职责划分：
//! - mod.rs：在全局物理像素坐标系下维护选区框选、窗口/UI 元素吸附层级、拖拽状态机、
//!   标注样式持久化恢复/导出以及键盘与滚轮快捷键响应；
//! - [layout]：负责 DPI 自适应的主工具栏、PixPin 风格下拉菜单、各工具专属二级样式条与
//!   悬浮滑块/下拉弹层的动态布局、命中检测及点击触发。

mod layout;

pub(crate) use layout::compute_region_pill_local_rect;

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pureshot_core::{
    CapturedFrame, MonitorInfo, PhysicalPoint, PhysicalRect, QrDetection, Rgba, SnapRegion,
};
use pureshot_ui::selection_aspect::{constrain_to_ratio, AspectRatio};
use pureshot_ui::text::TextEngine;

use crate::canvas::{
    AnnotationCanvas, ArrowStyle, LineStyle, MosaicEffect, ShapeKind, StepFormat, StrokeMode,
    ToolKind,
};
use crate::color_picker::{ColorPickerState, PickerFocus, PickerHit, PickerTarget};
use crate::config::{AnnotationPrefs, SelectionPreset};
use crate::size_editor::{SizeEditorHit, SizeEditorState};

const HANDLE_HIT_RADIUS: i32 = 8;
const MIN_SELECTION_PX: u32 = 2;

/// 选区命名预设数量上限，与配置解码上限保持一致。
pub const MAX_SELECTION_PRESETS: usize = 12;
/// 选区预设名称最大字符数。
pub const MAX_SELECTION_PRESET_NAME_CHARS: usize = 20;
/// Esc 二次确认退出的有效时间窗口：两次按下间隔不超过该值才退出。
pub const ESC_EXIT_CONFIRM_WINDOW: Duration = Duration::from_secs(2);

/// Esc 二次确认退出状态机（纯状态，便于单测注入时间）。
#[derive(Debug, Default)]
pub struct EscExitGuard {
    first_press_at: Option<Instant>,
}

impl EscExitGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.first_press_at = None;
    }

    /// 处理一次退出 Esc 按下：返回 `true` 表示应真正退出；`false` 表示本次仅进入或刷新二次确认。
    pub fn should_exit(&mut self, now: Instant, require_confirm: bool) -> bool {
        if !require_confirm {
            self.first_press_at = None;
            return true;
        }
        if let Some(at) = self.first_press_at {
            if now.saturating_duration_since(at) <= ESC_EXIT_CONFIRM_WINDOW {
                self.first_press_at = None;
                return true;
            }
        }
        self.first_press_at = Some(now);
        false
    }
}

/// 选区预设面板的点击/悬浮命中区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetsHit {
    Close,
    SaveCurrent,
    NameInput,
    ConfirmSave,
    CancelSave,
    Apply(usize),
    Delete(usize),
    PanelBody,
}

/// 单个预设行布局（全局物理像素）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetRowLayout {
    pub index: usize,
    pub apply_rect: PhysicalRect,
    pub delete_rect: PhysicalRect,
}

/// 选区预设面板布局（全局物理像素）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetsPanelLayout {
    pub rect: PhysicalRect,
    pub title_rect: PhysicalRect,
    pub close_rect: PhysicalRect,
    pub save_rect: Option<PhysicalRect>,
    pub name_input_rect: Option<PhysicalRect>,
    pub confirm_rect: Option<PhysicalRect>,
    pub cancel_rect: Option<PhysicalRect>,
    pub rows: Vec<PresetRowLayout>,
    pub empty_rect: Option<PhysicalRect>,
}

/// 标注不透明度快捷键对应的百分比增量：`[` 降低 10 个百分点，`]` 提高 10 个百分点。
pub fn opacity_shortcut_delta(vk: u16) -> Option<i32> {
    match vk {
        0xDB => Some(-10),
        0xDD => Some(10),
        _ => None,
    }
}

/// 新增或同名覆盖选区预设；名称去首尾空白并截断至上限，列表满 12 条时拒绝新增。
pub fn upsert_selection_preset(
    presets: &mut Vec<SelectionPreset>,
    name: &str,
    rect: PhysicalRect,
) -> Result<SelectionPreset, String> {
    let trimmed: String = name
        .trim()
        .chars()
        .take(MAX_SELECTION_PRESET_NAME_CHARS)
        .collect();
    let trimmed = trimmed.trim().to_string();
    if trimmed.is_empty() {
        return Err("请输入预设名称".into());
    }
    let preset = SelectionPreset {
        name: trimmed,
        rect,
    };
    if let Some(existing) = presets.iter_mut().find(|p| p.name == preset.name) {
        existing.rect = rect;
    } else if presets.len() >= MAX_SELECTION_PRESETS {
        return Err("最多保存 12 个选区预设".into());
    } else {
        presets.push(preset.clone());
    }
    Ok(preset)
}

/// 删除指定索引的选区预设，越界返回 `false`。
pub fn remove_selection_preset(presets: &mut Vec<SelectionPreset>, index: usize) -> bool {
    if index < presets.len() {
        presets.remove(index);
        true
    } else {
        false
    }
}

thread_local! {
    /// 全局录屏快捷键触发后、下一次 `CaptureSession::new` 前的待生效标记。
    ///
    /// `ActiveOverlay::start` 是截图蒙层的唯一创建入口，且只透传现有选项，
    /// 因此用主线程内的待办标记把「录屏热键模式」交给新建的会话，避免改动蒙层与布局模块。
    static PENDING_RECORD_HOTKEY_MODE: Cell<bool> = const { Cell::new(false) };
}

/// 标记下一次创建的截图蒙层进入录屏热键模式（由全局录屏快捷键在主线程调用）。
pub(crate) fn arm_record_hotkey_mode() {
    PENDING_RECORD_HOTKEY_MODE.with(|flag| flag.set(true));
}

/// 蒙层创建失败时清除待生效标记，避免后续普通截图误入录屏模式。
pub(crate) fn disarm_record_hotkey_mode() {
    PENDING_RECORD_HOTKEY_MODE.with(|flag| flag.set(false));
}

fn take_pending_record_hotkey_mode() -> bool {
    PENDING_RECORD_HOTKEY_MODE.with(|flag| flag.take())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorFormat {
    Hex,
    Rgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

impl ResizeHandle {
    pub const ALL: [Self; 8] = [
        Self::TopLeft,
        Self::Top,
        Self::TopRight,
        Self::Right,
        Self::BottomRight,
        Self::Bottom,
        Self::BottomLeft,
        Self::Left,
    ];

    pub fn position_on(&self, r: PhysicalRect) -> PhysicalPoint {
        let mid_x = r.x + (r.width as i32) / 2;
        let mid_y = r.y + (r.height as i32) / 2;
        match self {
            Self::TopLeft => PhysicalPoint::new(r.x, r.y),
            Self::Top => PhysicalPoint::new(mid_x, r.y),
            Self::TopRight => PhysicalPoint::new(r.right(), r.y),
            Self::Right => PhysicalPoint::new(r.right(), mid_y),
            Self::BottomRight => PhysicalPoint::new(r.right(), r.bottom()),
            Self::Bottom => PhysicalPoint::new(mid_x, r.bottom()),
            Self::BottomLeft => PhysicalPoint::new(r.x, r.bottom()),
            Self::Left => PhysicalPoint::new(r.x, mid_y),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    Outside,
    Inside,
    Handle(ResizeHandle),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliderTarget {
    MainSize,
    CornerRadius,
    HighlightOpacity,
    MosaicStrength,
    WatermarkOpacity,
    WatermarkSpacing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeHit {
    CornerRadius,
    Handle(ResizeHandle),
    Inside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrowHit {
    Start,
    End,
    CurveControl,
    Shaft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolylineHit {
    Vertex(usize),
    CurveControl(usize),
    Segment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragMode {
    Idle,
    Creating {
        anchor: PhysicalPoint,
        snap_candidate: Option<PhysicalRect>,
    },
    Moving {
        origin: PhysicalRect,
        grab: PhysicalPoint,
    },
    Resizing {
        handle: ResizeHandle,
        origin: PhysicalRect,
    },
    Drawing {
        anchor: PhysicalPoint,
    },
    MovingShape {
        origin: PhysicalRect,
        grab: PhysicalPoint,
    },
    ResizingShape {
        handle: ResizeHandle,
        origin: PhysicalRect,
    },
    MovingMosaicRect {
        origin: PhysicalRect,
        grab: PhysicalPoint,
    },
    ResizingMosaicRect {
        handle: ResizeHandle,
        origin: PhysicalRect,
    },
    MovingArrow {
        origin_start: PhysicalPoint,
        origin_end: PhysicalPoint,
        origin_control: Option<PhysicalPoint>,
        grab: PhysicalPoint,
    },
    MovingArrowEndpoint {
        is_end: bool,
        origin_start: PhysicalPoint,
        origin_end: PhysicalPoint,
        origin_control: Option<PhysicalPoint>,
    },
    BendingArrow,
    MovingPolylineVertex {
        index: usize,
    },
    BendingPolylineSegment {
        seg_index: usize,
    },
    MovingPolyline {
        grab: PhysicalPoint,
    },
    MovingLabel {
        index: usize,
        origin_dot: PhysicalPoint,
        grab: PhysicalPoint,
    },
    MovingWatermark {
        origin_offset: (i32, i32),
        grab: PhysicalPoint,
    },
    AdjustingCornerRadius,
    Sliding(SliderTarget),
    MovingColorPicker {
        origin: PhysicalPoint,
        grab: PhysicalPoint,
    },
    ColorPickerSv,
    ColorPickerHue,
    ColorPickerAlpha,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarMenu {
    None,
    ArrowGroup,
    TextGroup,
    TranslateLang,
    Qr,
}

/// 工具栏下拉菜单项的语义：工具组选工具，翻译语言组选目标语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarMenuItem {
    Tool(ToolKind),
    Lang(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarAction {
    Tool(ToolKind),
    ToggleArrowMenu,
    ToggleTextMenu,
    ToggleTranslateMenu,
    SelectArrowGroupTool(ToolKind),
    SelectTextGroupTool(ToolKind),
    SelectTranslateLang(&'static str),
    Undo,
    LongScreenshot,
    RecordScreen,
    ExtractText,
    Translate,
    QrCode,
    QrCopy,
    QrOpenUrl,
    QrPrev,
    QrNext,
    Pin,
    Save,
    Copy,
    Cancel,
}

impl ToolbarAction {
    pub const ALL: [Self; 18] = [
        Self::Tool(ToolKind::Shape),
        Self::Tool(ToolKind::Pen),
        Self::Tool(ToolKind::Highlight),
        Self::Tool(ToolKind::Arrow),
        Self::Tool(ToolKind::Text),
        Self::Tool(ToolKind::Label),
        Self::Tool(ToolKind::Step),
        Self::Tool(ToolKind::Mosaic),
        Self::Tool(ToolKind::Eraser),
        Self::Undo,
        Self::LongScreenshot,
        Self::RecordScreen,
        Self::ExtractText,
        Self::Translate,
        Self::Pin,
        Self::Save,
        Self::Cancel,
        Self::Copy,
    ];

    pub const fn tooltip_parts(&self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Tool(ToolKind::Shape) => ("形状", &[]),
            Self::Tool(ToolKind::Pen) => ("画笔", &[]),
            Self::Tool(ToolKind::Highlight) => ("区域高亮", &[]),
            Self::Tool(ToolKind::Arrow) => ("箭头", &["Shift", "3"]),
            Self::Tool(ToolKind::Line) => ("直线", &["Shift", "2"]),
            Self::Tool(ToolKind::Polyline) => ("折线", &[]),
            Self::Tool(ToolKind::Text) => ("文本", &["Shift", "8"]),
            Self::Tool(ToolKind::Label) => ("标签", &[]),
            Self::Tool(ToolKind::Watermark) => ("水印", &["Shift", "-"]),
            Self::Tool(ToolKind::Step) => ("序列号", &[]),
            Self::Tool(ToolKind::Mosaic) => ("马赛克", &[]),
            Self::Tool(ToolKind::Eraser) => ("橡皮擦", &[]),
            Self::ToggleArrowMenu => ("切换箭头 / 直线 / 折线", &[]),
            Self::ToggleTextMenu => ("切换文本 / 水印", &[]),
            Self::ToggleTranslateMenu => ("选择翻译目标语言", &[]),
            Self::SelectArrowGroupTool(_) | Self::SelectTextGroupTool(_) => ("", &[]),
            Self::SelectTranslateLang(_) => ("", &[]),
            Self::Undo => ("撤销", &["Ctrl", "Z"]),
            Self::LongScreenshot => ("长截图", &["L"]),
            Self::RecordScreen => ("录屏", &["G"]),
            Self::ExtractText => ("文字提取", &["O"]),
            Self::Translate => ("翻译", &["T"]),
            Self::QrCode => ("识别到二维码", &[]),
            Self::QrCopy | Self::QrOpenUrl | Self::QrPrev | Self::QrNext => ("", &[]),
            Self::Pin => ("贴图", &["F2"]),
            Self::Save => ("保存", &["Ctrl", "S"]),
            Self::Cancel => ("取消", &["Esc"]),
            Self::Copy => ("复制", &["Enter"]),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolbarButton {
    pub action: ToolbarAction,
    pub rect: PhysicalRect,
}

pub struct ToolbarLayout {
    pub bar_rect: PhysicalRect,
    /// 适配显示器可用宽度后的有效主题缩放；渲染必须使用它而不是显示器原始缩放。
    pub scale: f32,
    pub buttons: [ToolbarButton; 18],
    pub qr_button: Option<PhysicalRect>,
    pub arrow_chevron_rect: PhysicalRect,
    pub text_chevron_rect: PhysicalRect,
    pub translate_chevron_rect: PhysicalRect,
    pub dividers: [i32; 2],
}

pub struct ToolbarMenuLayout {
    pub kind: ToolbarMenu,
    pub rect: PhysicalRect,
    pub title: Option<&'static str>,
    pub items: Vec<(ToolbarMenuItem, &'static str, &'static str, PhysicalRect)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StylePopover {
    None,
    LineStyle,
    ArrowStyle,
    StepFormat,
    MosaicEffect,
    Slider(SliderTarget),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleWidget {
    ShapeRect,
    ShapeEllipse,
    ShapeFill,
    LineStylePill,
    ArrowStylePill,
    ThicknessBtn,
    PenHighlight,
    CornerRadiusBtn,
    /// 区域高亮聚光灯遮罩不透明度按钮。
    HighlightOpacityBtn,
    TextBold,
    TextItalic,
    TextOutline,
    TextBackground,
    TextUnderline,
    LabelSizeBtn,
    /// 标签文字框底色色块。
    LabelBoxSwatch,
    FontSizeBtn,
    WatermarkTextPill,
    WatermarkOpacityBtn,
    WatermarkAnglePill,
    WatermarkSpacingBtn,
    StepPreview,
    StepInc,
    StepDec,
    StepFormatPill,
    StepSizeBtn,
    ModeRect,
    ModeBrush,
    MosaicEffectPill,
    InlineMosaicSlider,
    AutoMaskBtn,
    /// 橡皮擦模式下的「还原背景」切换按钮：擦除改为恢复底图像素。
    EraserRestoreBg,
    ClearAllBtn,
    ActiveSwatch,
    ColorSwatch(usize),
}

#[derive(Debug, Clone, Copy)]
pub struct StyleItem {
    pub widget: StyleWidget,
    pub rect: PhysicalRect,
}

pub struct StyleBarLayout {
    pub bar_rect: PhysicalRect,
    pub items: Vec<StyleItem>,
    pub dividers: Vec<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleAction {
    Widget(StyleWidget),
    SelectLineStyle(LineStyle),
    SelectArrowStyle(ArrowStyle),
    SelectStepFormat(StepFormat),
    SelectMosaicEffect(MosaicEffect),
    SetCornerRadius(u32),
    SetCornerRadiusFull,
    DragSlider(SliderTarget),
}

pub enum PopupLayout {
    LineStyles {
        rect: PhysicalRect,
        items: [(LineStyle, PhysicalRect); 5],
    },
    ArrowStyles {
        rect: PhysicalRect,
        items: [(ArrowStyle, PhysicalRect); 7],
    },
    StepFormats {
        rect: PhysicalRect,
        items: [(StepFormat, PhysicalRect); 5],
    },
    MosaicEffects {
        rect: PhysicalRect,
        items: Vec<(MosaicEffect, PhysicalRect)>,
    },
    Slider {
        target: SliderTarget,
        rect: PhysicalRect,
        anchor_x: i32,
        anchor_above: bool,
        label_rect: PhysicalRect,
        track_rect: PhysicalRect,
        value_rect: PhysicalRect,
        presets: Vec<(&'static str, Option<u32>, PhysicalRect)>,
        hint_rect: PhysicalRect,
        title: &'static str,
        min: u32,
        max: u32,
        value: u32,
    },
}

/// 工具栏二维码图标点击后弹出的紧凑悬浮卡片布局。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMenuLayout {
    pub rect: PhysicalRect,
    pub header_rect: Option<PhysicalRect>,
    pub prev_rect: Option<PhysicalRect>,
    pub count_rect: Option<PhysicalRect>,
    pub next_rect: Option<PhysicalRect>,
    pub preview_box: PhysicalRect,
    pub preview_text: PhysicalRect,
    pub copy_rect: PhysicalRect,
    pub open_rect: Option<PhysicalRect>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureOutcome {
    CopyImage(PhysicalRect),
    SaveImage(PhysicalRect),
    EditImage(PhysicalRect),
    PinImage(PhysicalRect),
    ExtractTextImage(PhysicalRect),
    TranslateImage(PhysicalRect, String),
    LongScreenshot(PhysicalRect),
    RecordScreen(PhysicalRect),
    CopyColor(String),
    OpenHistory,
    Cancelled,
}

/// 截图态双击动作（设置项 `capture_double_click_action`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptureDoubleClickAction {
    #[default]
    Copy,
    Save,
    Pin,
    Ocr,
    Cancel,
    None,
}

impl CaptureDoubleClickAction {
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "save" => Self::Save,
            "pin" => Self::Pin,
            "ocr" => Self::Ocr,
            "cancel" => Self::Cancel,
            "none" => Self::None,
            _ => Self::Copy,
        }
    }

    #[allow(dead_code)]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Save => "save",
            Self::Pin => "pin",
            Self::Ocr => "ocr",
            Self::Cancel => "cancel",
            Self::None => "none",
        }
    }
}

/// 截图态中键动作（设置项 `capture_middle_click_action`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptureMiddleClickAction {
    #[default]
    None,
    Pin,
    Copy,
    Save,
    Ocr,
    Cancel,
}

impl CaptureMiddleClickAction {
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "pin" => Self::Pin,
            "copy" => Self::Copy,
            "save" => Self::Save,
            "ocr" => Self::Ocr,
            "cancel" => Self::Cancel,
            _ => Self::None,
        }
    }

    #[allow(dead_code)]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pin => "pin",
            Self::Copy => "copy",
            Self::Save => "save",
            Self::Ocr => "ocr",
            Self::Cancel => "cancel",
        }
    }
}

impl CaptureOutcome {
    fn image_rect(&self) -> Option<PhysicalRect> {
        match self {
            Self::CopyImage(rect)
            | Self::SaveImage(rect)
            | Self::EditImage(rect)
            | Self::PinImage(rect)
            | Self::ExtractTextImage(rect)
            | Self::TranslateImage(rect, _)
            | Self::LongScreenshot(rect)
            | Self::RecordScreen(rect) => Some(*rect),
            Self::CopyColor(_) | Self::OpenHistory | Self::Cancelled => None,
        }
    }

    fn set_image_rect(&mut self, bounds: PhysicalRect) {
        match self {
            Self::CopyImage(rect)
            | Self::SaveImage(rect)
            | Self::EditImage(rect)
            | Self::PinImage(rect)
            | Self::ExtractTextImage(rect)
            | Self::TranslateImage(rect, _)
            | Self::LongScreenshot(rect)
            | Self::RecordScreen(rect) => *rect = bounds,
            Self::CopyColor(_) | Self::OpenHistory | Self::Cancelled => {}
        }
    }
}

/// 按 outcome 的选区先裁剪，再以裁剪帧原点合成标注，并同步实际 bounds 防止二次裁剪。
pub(crate) fn composite_outcome_frame(
    mut snapshot: CapturedFrame,
    canvas: &mut AnnotationCanvas,
    outcome: &mut Option<CaptureOutcome>,
) -> CapturedFrame {
    if matches!(outcome.as_ref(), None | Some(CaptureOutcome::Cancelled)) {
        return snapshot;
    }
    if let Some(rect) = outcome.as_ref().and_then(CaptureOutcome::image_rect) {
        if let Some(mut cropped) = snapshot.crop_global(rect) {
            canvas.composite_onto_frame(&mut cropped);
            let bounds = cropped.bounds;
            if let Some(outcome) = outcome.as_mut() {
                outcome.set_image_rect(bounds);
            }
            return cropped;
        }
    }
    canvas.composite_onto_frame(&mut snapshot);
    snapshot
}

/// 一键打码：把识别结果的图像局部矩形映射到全局物理坐标、裁剪到选区，并合并重叠或包含的区域。
///
/// 合并使用外接矩形并迭代到稳定，因此同一身份证被身份证与银行卡规则同时命中、
/// 或二维码与文本区域互相重叠时只保留一个打码区，顶部提示的 `N` 也不会重复计数。
pub(crate) fn merge_auto_mask_rects(
    local_rects: &[PhysicalRect],
    selection: PhysicalRect,
) -> Vec<PhysicalRect> {
    let mut merged: Vec<PhysicalRect> = Vec::new();
    for local in local_rects {
        let global = PhysicalRect::new(
            selection.x.saturating_add(local.x),
            selection.y.saturating_add(local.y),
            local.width,
            local.height,
        );
        let Some(mut candidate) = global.intersect(&selection) else {
            continue;
        };
        let mut index = 0;
        while index < merged.len() {
            if merged[index].intersect(&candidate).is_some() {
                candidate = candidate.union(&merged.swap_remove(index));
            } else {
                index += 1;
            }
        }
        merged.push(candidate);
    }

    // 并集扩张后的外接矩形可能覆盖更早加入的矩形（前面的元素不会重检），
    // 最后反复扫描直到没有相交对，避免输出相互重叠的打码区。
    loop {
        let mut overlapping = None;
        'scan: for i in 0..merged.len() {
            for j in (i + 1)..merged.len() {
                if merged[i].intersect(&merged[j]).is_some() {
                    overlapping = Some((i, j));
                    break 'scan;
                }
            }
        }
        let Some((i, j)) = overlapping else {
            break;
        };
        let other = merged.swap_remove(j);
        merged[i] = merged[i].union(&other);
    }
    merged
}

/// 截图交互纯状态机（与 Win32 窗口解耦），统一在全局物理像素坐标系下处理框选、吸附与矢量标注。
pub struct CaptureSession {
    pub snapshot: CapturedFrame,
    pub monitors: Vec<MonitorInfo>,
    pub snap_windows: Vec<SnapRegion>,
    /// 像素级视觉区域兜底吸附候选（全局物理像素；仅在开启智能像素吸附后由后台检测写入）。
    pub pixel_snap_regions: Vec<PhysicalRect>,
    pub snap_window_only: bool,
    pub show_guide_enabled: bool,
    pub show_ruler: bool,
    /// 一键框选直拷模式（默认 F4 触发）：框选/点选完区域立即复制到剪贴板并关闭，不弹出任何工具栏。
    pub quick_copy_mode: bool,
    /// OCR 热键模式：框选松手后直接进入文字识别，不弹出工具栏。
    pub auto_ocr_mode: bool,
    /// 选区宽高比：自由或锁定比例；由设置页配置，按住 Shift 临时锁定当前比例。
    pub selection_aspect: AspectRatio,
    /// 截图态双击动作（默认复制图片）。
    pub double_click_action: CaptureDoubleClickAction,
    /// 截图态中键动作（默认无动作）。
    pub middle_click_action: CaptureMiddleClickAction,
    /// 全局录屏快捷键模式：框选松手后直接开始录屏，不展示工具栏；未产生有效选区则不启动录制。
    pub record_hotkey_mode: bool,
    pub last_selection: Option<PhysicalRect>,
    pub snap_level: usize,
    pub hovered_snap: Option<PhysicalRect>,
    pub cursor: PhysicalPoint,
    pub selection: Option<PhysicalRect>,
    pub pin_image_bounds: Option<PhysicalRect>,
    pub drag: DragMode,
    pub color_format: ColorFormat,
    pub arrow_group_tool: ToolKind,
    pub text_group_tool: ToolKind,
    /// 本次截图「翻译」的目标语言（默认取设置；工具栏语言下拉可改）。
    pub translate_target_lang: String,
    pub toolbar_menu: ToolbarMenu,
    pub hovered_action: Option<ToolbarAction>,
    pub hovered_style: Option<StyleWidget>,
    pub style_popover: StylePopover,
    /// 持久化的选区命名预设（与配置 `selection_presets` 对应）。
    pub selection_presets: Vec<SelectionPreset>,
    /// 选区预设面板是否展开。
    pub presets_panel_open: bool,
    /// 预设面板内名称输入状态：`Some` 表示正在输入新预设名称。
    pub presets_naming: Option<String>,
    /// 光标是否悬浮在选区旁「预设」入口按钮上。
    pub hovered_presets_btn: bool,
    /// 预设面板内当前悬浮/命中的交互部件。
    pub hovered_presets: Option<PresetsHit>,
    /// 蒙层顶部短暂提示文案（如 Esc 二次确认、重新捕获结果）。
    pub overlay_hint: Option<String>,
    pub color_picker: Option<ColorPickerState>,
    pub size_editor: Option<SizeEditorState>,
    pub hovered_size_badge: bool,
    pub qr_results: Vec<QrDetection>,
    pub qr_index: usize,
    pub qr_copied: bool,
    /// 一键打码后台识别进行中：样式条按钮显示忙碌态并阻止重复触发。
    auto_mask_busy: bool,
    /// 等待 overlay 消费的一键打码请求，记录发起时的选区。
    auto_mask_request: Option<PhysicalRect>,
    pub shift_down: bool,
    polyline_drag_origin: Vec<PhysicalPoint>,
    polyline_drag_controls: Vec<Option<PhysicalPoint>>,
    pub canvas: AnnotationCanvas,
}

/// 选区尺寸内联编辑条左键点击结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeEditorClickResult {
    /// 点击已聚焦输入框内部落光标并开始拖拽选字（调用方应 `SetCapture`）。
    DragText,
    /// 点击未聚焦输入框（全选）或空白面板体，无选区提交。
    Handled,
    /// 点击确认按钮或面板外部，已提交并关闭编辑条；`changed` 表示选区相较打开前发生变更。
    Confirmed { changed: bool },
}

impl CaptureSession {
    pub fn new(
        snapshot: CapturedFrame,
        monitors: Vec<MonitorInfo>,
        snap_windows: Vec<SnapRegion>,
        cursor: PhysicalPoint,
    ) -> Self {
        let mut session = Self {
            snapshot,
            monitors,
            snap_windows,
            pixel_snap_regions: Vec::new(),
            snap_window_only: false,
            show_guide_enabled: true,
            show_ruler: false,
            quick_copy_mode: false,
            auto_ocr_mode: false,
            selection_aspect: AspectRatio::Free,
            double_click_action: CaptureDoubleClickAction::Copy,
            middle_click_action: CaptureMiddleClickAction::None,
            record_hotkey_mode: false,
            last_selection: None,
            snap_level: 0,
            hovered_snap: None,
            cursor,
            selection: None,
            pin_image_bounds: None,
            drag: DragMode::Idle,
            color_format: ColorFormat::Hex,
            arrow_group_tool: ToolKind::Arrow,
            text_group_tool: ToolKind::Text,
            translate_target_lang: "auto".into(),
            toolbar_menu: ToolbarMenu::None,
            hovered_action: None,
            hovered_style: None,
            style_popover: StylePopover::None,
            selection_presets: Vec::new(),
            presets_panel_open: false,
            presets_naming: None,
            hovered_presets_btn: false,
            hovered_presets: None,
            overlay_hint: None,
            color_picker: None,
            size_editor: None,
            hovered_size_badge: false,
            qr_results: Vec::new(),
            qr_index: 0,
            qr_copied: false,
            auto_mask_busy: false,
            auto_mask_request: None,
            shift_down: false,
            polyline_drag_origin: Vec::new(),
            polyline_drag_controls: Vec::new(),
            canvas: AnnotationCanvas::default(),
        };
        session.set_record_hotkey_mode(take_pending_record_hotkey_mode());
        session.hovered_snap = session.find_snap_rect(cursor);
        session
    }

    pub fn active_highlight(&self) -> Option<PhysicalRect> {
        self.selection.or(self.hovered_snap)
    }

    pub fn region_frame(&self) -> Option<(PhysicalRect, bool)> {
        self.selection
            .map(|rect| (rect, self.pin_image_bounds.is_none()))
            .or_else(|| self.hovered_snap.map(|rect| (rect, false)))
    }

    pub fn region_label(&self, rect: PhysicalRect) -> String {
        let Some(image) = self.pin_image_bounds else {
            return format!("{} × {}", rect.width, rect.height);
        };
        let mut label = format!("{} × {}", image.width, image.height);
        if image.height > rect.height {
            label.push_str(&format!(
                "  ·  滚轮上下  ·  {}%",
                (rect.y - image.y) as i64 * 100 / (image.height - rect.height) as i64
            ));
        }
        if image.width > rect.width {
            label.push_str(&format!(
                "  ·  Shift + 滚轮左右  ·  {}%",
                (rect.x - image.x) as i64 * 100 / (image.width - rect.width) as i64
            ));
        }
        label
    }

    pub fn render_annotations(&self, dst: &mut [u8], monitor: PhysicalRect, view: PhysicalRect) {
        self.canvas.render_onto(
            dst,
            monitor.width as usize,
            monitor.height as usize,
            PhysicalPoint::new(monitor.x, monitor.y),
            Some(view),
            self.pin_image_bounds
                .map(|image| PhysicalPoint::new(image.x, image.y)),
        );
    }

    pub fn attach_snap_elements(&mut self, elements_by_window: Vec<Vec<PhysicalRect>>) {
        for (win, elems) in self.snap_windows.iter_mut().zip(elements_by_window) {
            win.elements = elems;
        }
        if self.selection.is_none() && matches!(self.drag, DragMode::Idle) {
            self.hovered_snap = self.find_snap_rect(self.cursor);
        }
    }

    /// 写入后台像素级视觉检测得到的兜底吸附候选；保留既有 UIA 窗口/元素优先级的同时候选。
    pub fn attach_pixel_snap_regions(&mut self, regions: Vec<PhysicalRect>) {
        self.pixel_snap_regions = regions
            .into_iter()
            .filter(|r| !r.is_empty())
            .take(pureshot_ui::visual_regions::MAX_VISUAL_REGIONS)
            .collect();
        if self.selection.is_none() && matches!(self.drag, DragMode::Idle) {
            self.hovered_snap = self.find_snap_rect(self.cursor);
        }
    }

    /// 收集鼠标下最前方顶层窗口内所有包含该点的候选区域（按面积从小到大去重排列）。
    ///
    /// 像素级视觉区域仅作为 UIA 之外的补充候选参与层级切换，不影响「仅窗口」模式。
    fn snap_candidates(&self, pt: PhysicalPoint) -> Vec<PhysicalRect> {
        let win = self.snap_windows.iter().find(|w| w.bounds.contains(pt));
        if self.snap_window_only {
            return win.map(|w| vec![w.bounds]).unwrap_or_default();
        }
        let mut rects: Vec<PhysicalRect> = Vec::new();
        if let Some(win) = win {
            rects.extend(win.elements.iter().copied().filter(|r| r.contains(pt)));
        }
        rects.extend(
            self.pixel_snap_regions
                .iter()
                .copied()
                .filter(|r| r.contains(pt)),
        );
        if let Some(win) = win {
            rects.push(win.bounds);
        }
        rects.sort_by_key(|r| (r.width as u64) * (r.height as u64));
        rects.dedup();
        rects
    }

    /// 先按 Z 轴命中鼠标下最前方的顶层窗口，再按当前层级选取对应的 UI 元素区域；
    /// UIA 元素未命中时用像素级视觉区域兜底，最后回退到整窗区域。
    fn find_snap_rect(&self, pt: PhysicalPoint) -> Option<PhysicalRect> {
        // 默认层级 0（鼠标移动高频路径）直接零分配扫描最小面积命中区域。
        if self.snap_level == 0 {
            let win = self.snap_windows.iter().find(|w| w.bounds.contains(pt));
            let pixel_best = if self.snap_window_only {
                None
            } else {
                self.pixel_snap_regions
                    .iter()
                    .copied()
                    .filter(|r| r.contains(pt))
                    .min_by_key(|r| (r.width as u64) * (r.height as u64))
            };
            let Some(win) = win else {
                return pixel_best;
            };
            if self.snap_window_only {
                return Some(win.bounds);
            }
            let mut best_element: Option<PhysicalRect> = None;
            let mut best_area = u64::MAX;
            for &r in &win.elements {
                if r.contains(pt) {
                    let area = (r.width as u64) * (r.height as u64);
                    if area < best_area {
                        best_element = Some(r);
                        best_area = area;
                    }
                }
            }
            return Some(best_element.or(pixel_best).unwrap_or(win.bounds));
        }
        let candidates = self.snap_candidates(pt);
        if candidates.is_empty() {
            return None;
        }
        let idx = self.snap_level.min(candidates.len() - 1);
        Some(candidates[idx])
    }

    /// 滚轮切换当前光标下的上层（更大）或下层（更小）UI 元素吸附区域。
    pub fn cycle_snap_level(&mut self, delta: i32) -> bool {
        if self.selection.is_some() || !matches!(self.drag, DragMode::Idle) || self.snap_window_only
        {
            return false;
        }
        let candidates = self.snap_candidates(self.cursor);
        if candidates.len() <= 1 {
            return false;
        }
        let max_idx = candidates.len() - 1;
        let cur = self.snap_level.min(max_idx);
        let next = if delta > 0 {
            (cur + 1).min(max_idx)
        } else {
            cur.saturating_sub(1)
        };
        if next == cur && self.hovered_snap == Some(candidates[next]) {
            return false;
        }
        self.snap_level = next;
        self.hovered_snap = Some(candidates[next]);
        true
    }

    /// Tab 切换「仅检测顶层窗口」与「检测窗口内 UI 元素」模式。
    pub fn toggle_snap_mode(&mut self) -> bool {
        if self.selection.is_some() {
            return false;
        }
        self.snap_window_only = !self.snap_window_only;
        self.snap_level = 0;
        self.hovered_snap = self.find_snap_rect(self.cursor);
        true
    }

    /// 开关屏幕像素标尺与十字参考线。
    pub fn toggle_ruler(&mut self) {
        self.show_ruler = !self.show_ruler;
    }

    /// 恢复持久化的标注样式偏好（粗细、颜色、调色板、线型、字号、圆角、水印与工具组上次子项）。
    pub fn apply_annotation_prefs(&mut self, prefs: &AnnotationPrefs) {
        let label_scale = self.scale_at(self.cursor);
        let c = &mut self.canvas;
        c.palette = prefs.palette;
        c.color = prefs.color;
        c.thickness = prefs.thickness.clamp(1, 100) as f32;
        c.shape_kind = prefs.shape_kind;
        c.shape_filled = prefs.shape_filled;
        c.shape_corner_radius = prefs.shape_corner_radius.min(200);
        c.highlight_opacity = prefs.highlight_opacity.clamp(5, 100);
        c.line_style = prefs.line_style;
        c.arrow_style = prefs.arrow_style;
        c.text_size = prefs.text_size.clamp(12, 80);
        c.text_bold = prefs.text_bold;
        c.text_italic = prefs.text_italic;
        c.text_outline = prefs.text_outline;
        c.text_background = prefs.text_background;
        c.text_underline = prefs.text_underline;
        c.label_font_pt = prefs.label_font_pt.clamp(8, 48);
        c.label_box_color = prefs.label_box_color;
        c.label_scale = label_scale;
        c.step_format = prefs.step_format;
        c.step_size = prefs.step_size.clamp(18, 90);
        c.mosaic_mode = prefs.mosaic_mode;
        c.mosaic_effect = prefs.mosaic_effect;
        c.mosaic_strength = prefs.mosaic_strength.clamp(4, 48);
        c.mosaic_brush_size = prefs.mosaic_brush_size.clamp(6, 100);
        c.eraser_mode = prefs.eraser_mode;
        c.eraser_size = prefs.eraser_size.clamp(6, 100);
        if !prefs.watermark_text.trim().is_empty() {
            c.watermark_text = prefs.watermark_text.clone();
        }
        c.watermark_color = prefs.watermark_color;
        c.watermark_size = prefs.watermark_size.clamp(12, 64);
        c.watermark_opacity = prefs.watermark_opacity.clamp(5, 100);
        c.watermark_angle = prefs.watermark_angle;
        c.watermark_spacing = prefs.watermark_spacing.clamp(36, 240);
        self.arrow_group_tool = match prefs.arrow_group_tool.as_str() {
            "line" => ToolKind::Line,
            "polyline" => ToolKind::Polyline,
            _ => ToolKind::Arrow,
        };
        self.text_group_tool = if prefs.text_group_watermark {
            ToolKind::Watermark
        } else {
            ToolKind::Text
        };
    }

    /// 导出本次截图会话后的标注样式偏好，供落盘复用。
    pub fn export_annotation_prefs(&self) -> AnnotationPrefs {
        let c = &self.canvas;
        AnnotationPrefs {
            palette: c.palette,
            color: c.color,
            thickness: c.thickness.round().clamp(1.0, 100.0) as u32,
            shape_kind: c.shape_kind,
            shape_filled: c.shape_filled,
            shape_corner_radius: c.shape_corner_radius,
            highlight_opacity: c.highlight_opacity,
            line_style: c.line_style,
            arrow_style: c.arrow_style,
            text_size: c.text_size,
            text_bold: c.text_bold,
            text_italic: c.text_italic,
            text_outline: c.text_outline,
            text_background: c.text_background,
            text_underline: c.text_underline,
            label_font_pt: c.label_font_pt,
            label_box_color: c.label_box_color,
            step_format: c.step_format,
            step_size: c.step_size,
            mosaic_mode: c.mosaic_mode,
            mosaic_effect: c.mosaic_effect,
            mosaic_strength: c.mosaic_strength,
            mosaic_brush_size: c.mosaic_brush_size,
            eraser_mode: c.eraser_mode,
            eraser_size: c.eraser_size,
            watermark_text: c.watermark_text.clone(),
            watermark_color: c.watermark_color,
            watermark_size: c.watermark_size,
            watermark_opacity: c.watermark_opacity,
            watermark_angle: c.watermark_angle,
            watermark_spacing: c.watermark_spacing,
            arrow_group_tool: match self.arrow_group_tool {
                ToolKind::Line => "line",
                ToolKind::Polyline => "polyline",
                _ => "arrow",
            }
            .into(),
            text_group_watermark: self.text_group_tool == ToolKind::Watermark,
        }
    }

    pub fn apply_preferences(
        &mut self,
        show_guide: bool,
        window_only: bool,
        last_selection: Option<PhysicalRect>,
    ) {
        self.show_guide_enabled = show_guide;
        self.snap_window_only = window_only;
        self.last_selection = last_selection;
        if self.selection.is_none() {
            self.hovered_snap = self.find_snap_rect(self.cursor);
        }
    }

    /// 恢复上一次成功截图的选区（自动裁剪至当前虚拟桌面边界内）。
    pub fn restore_last_selection(&mut self) -> Option<PhysicalRect> {
        if self.pin_image_bounds.is_some() {
            return None;
        }
        let clamped = self.last_selection?.intersect(&self.desktop_bounds())?;
        if clamped.width < MIN_SELECTION_PX || clamped.height < MIN_SELECTION_PX {
            return None;
        }
        self.selection = Some(clamped);
        self.hovered_snap = None;
        self.drag = DragMode::Idle;
        self.style_popover = StylePopover::None;
        self.close_presets_panel();
        self.clear_qr();
        self.hovered_action = self.hit_toolbar(self.cursor);
        Some(clamped)
    }

    /// 清空当前选区的二维码识别结果并自动收起二维码菜单。
    pub fn clear_qr(&mut self) {
        self.qr_results.clear();
        self.qr_index = 0;
        self.qr_copied = false;
        if self.toolbar_menu == ToolbarMenu::Qr {
            self.toolbar_menu = ToolbarMenu::None;
        }
    }

    /// 写入后台线程解码得到的二维码结果并刷新工具栏悬浮态。
    pub fn set_qr_results(&mut self, results: Vec<QrDetection>) {
        self.qr_results = results;
        self.qr_index = 0;
        self.qr_copied = false;
        if self.qr_results.is_empty() && self.toolbar_menu == ToolbarMenu::Qr {
            self.toolbar_menu = ToolbarMenu::None;
        }
        self.hovered_action = self.hit_toolbar(self.cursor);
    }

    /// 返回当前展示的二维码识别项。
    pub fn current_qr(&self) -> Option<&QrDetection> {
        self.qr_results.get(self.qr_index)
    }

    /// 在多枚二维码之间循环切换。
    pub fn step_qr(&mut self, delta: isize) {
        let len = self.qr_results.len();
        if len <= 1 {
            return;
        }
        let next = (self.qr_index as isize + delta).rem_euclid(len as isize) as usize;
        self.qr_index = next;
        self.qr_copied = false;
    }

    /// 一键打码入口：仅马赛克工具、有有效选区且没有进行中的识别时接受请求。
    ///
    /// 接受后立即进入忙碌态并记录发起时的选区，由 overlay 消费请求并启动后台本地识别。
    pub fn request_auto_mask(&mut self) -> bool {
        if self.auto_mask_busy || self.canvas.active_tool != Some(ToolKind::Mosaic) {
            return false;
        }
        let Some(selection) = self.selection.filter(|sel| !sel.is_empty()) else {
            return false;
        };
        self.auto_mask_busy = true;
        self.auto_mask_request = Some(selection);
        true
    }

    /// overlay 取走待处理的一键打码请求（返回发起时的选区），只消费一次。
    pub fn take_auto_mask_request(&mut self) -> Option<PhysicalRect> {
        self.auto_mask_request.take()
    }

    /// 一键打码后台识别是否进行中，供样式条绘制忙碌态。
    pub fn is_auto_mask_busy(&self) -> bool {
        self.auto_mask_busy
    }

    /// 识别完成：清除忙碌态并把合并后的全局矩形批量写入画布，返回新增打码区数量。
    pub fn finish_auto_mask(&mut self, rects: &[PhysicalRect]) -> usize {
        self.auto_mask_busy = false;
        self.auto_mask_request = None;
        self.canvas.add_mosaic_rects(rects)
    }

    /// 识别失败或结果已失效：仅清除忙碌态与待处理请求，不产生图元。
    pub fn fail_auto_mask(&mut self) {
        self.auto_mask_busy = false;
        self.auto_mask_request = None;
    }

    /// 当前是否存在值得二次确认退出的内容（有效选区或画布标注）。
    pub fn has_exit_confirm_content(&self) -> bool {
        self.selection.is_some() || !self.canvas.items.is_empty()
    }

    /// 设置蒙层顶部短暂提示文案（由壳层负责超时清除与重绘）。
    pub fn set_overlay_hint(&mut self, text: impl Into<String>) {
        self.overlay_hint = Some(text.into());
    }

    /// 清除蒙层顶部短暂提示文案。
    pub fn clear_overlay_hint(&mut self) {
        self.overlay_hint = None;
    }

    /// 打开选区预设面板；无选区、快速模式或贴图标注时不打开。
    pub fn open_presets_panel(&mut self) -> bool {
        if self.selection.is_none() || self.quick_copy_mode || self.pin_image_bounds.is_some() {
            return false;
        }
        self.toolbar_menu = ToolbarMenu::None;
        self.style_popover = StylePopover::None;
        self.presets_panel_open = true;
        self.presets_naming = None;
        self.hovered_presets = None;
        true
    }

    /// 关闭选区预设面板并退出名称输入状态。
    pub fn close_presets_panel(&mut self) {
        self.presets_panel_open = false;
        self.presets_naming = None;
        self.hovered_presets = None;
    }

    /// 切换选区预设面板展开状态，返回切换后是否展开。
    pub fn toggle_presets_panel(&mut self) -> bool {
        if self.presets_panel_open {
            self.close_presets_panel();
            false
        } else {
            self.open_presets_panel()
        }
    }

    /// 进入「保存当前选区为预设」的名称输入状态，默认填入不重名的「预设 N」。
    pub fn begin_preset_naming(&mut self) -> bool {
        if self.selection.is_none() {
            return false;
        }
        if self.selection_presets.len() >= MAX_SELECTION_PRESETS {
            return false;
        }
        let mut n = self.selection_presets.len() + 1;
        let mut name = format!("预设 {n}");
        while self.selection_presets.iter().any(|p| p.name == name) {
            n += 1;
            name = format!("预设 {n}");
        }
        self.presets_naming = Some(name);
        true
    }

    /// 向预设名称输入框追加一个字符，返回是否有变化。
    pub fn presets_name_push_char(&mut self, ch: char) -> bool {
        let Some(buf) = self.presets_naming.as_mut() else {
            return false;
        };
        if ch.is_control() || buf.chars().count() >= MAX_SELECTION_PRESET_NAME_CHARS {
            return false;
        }
        buf.push(ch);
        true
    }

    /// 预设名称输入框退格删除一个字符，返回是否有变化。
    pub fn presets_name_backspace(&mut self) -> bool {
        let Some(buf) = self.presets_naming.as_mut() else {
            return false;
        };
        buf.pop().is_some()
    }

    /// 取消名称输入并保留面板。
    pub fn cancel_preset_naming(&mut self) {
        self.presets_naming = None;
    }

    /// 确认保存当前选区为命名预设：写入内存列表并退出输入态，磁盘持久化由壳层负责。
    pub fn save_preset_from_naming(&mut self) -> Result<SelectionPreset, String> {
        let name = self
            .presets_naming
            .clone()
            .ok_or_else(|| "未在输入预设名称".to_string())?;
        let rect = self.selection.ok_or_else(|| "请先框选区域".to_string())?;
        let saved = upsert_selection_preset(&mut self.selection_presets, &name, rect)?;
        self.presets_naming = None;
        Ok(saved)
    }

    /// 应用指定索引的选区预设：裁剪到当前虚拟桌面内并恢复为当前选区；
    /// 预设区域不可用（越界/过小）时返回 `None` 且不改动当前状态。
    pub fn apply_selection_preset(&mut self, index: usize) -> Option<PhysicalRect> {
        if self.pin_image_bounds.is_some() {
            return None;
        }
        let raw = self.selection_presets.get(index)?.rect;
        let clamped = raw.intersect(&self.desktop_bounds())?;
        if clamped.width < MIN_SELECTION_PX || clamped.height < MIN_SELECTION_PX {
            return None;
        }
        self.selection = Some(clamped);
        self.hovered_snap = None;
        self.drag = DragMode::Idle;
        self.style_popover = StylePopover::None;
        self.toolbar_menu = ToolbarMenu::None;
        self.clear_qr();
        self.close_presets_panel();
        self.hovered_action = self.hit_toolbar(self.cursor);
        self.hovered_style = None;
        self.hovered_size_badge = self.hit_size_badge(self.cursor).is_some();
        Some(clamped)
    }

    /// 删除指定索引的选区预设，返回是否删除成功（磁盘持久化由壳层负责）。
    pub fn delete_selection_preset(&mut self, index: usize) -> bool {
        remove_selection_preset(&mut self.selection_presets, index)
    }

    /// 设置录屏热键模式：启用时复用一键直拷的无工具栏布局，
    /// 用户框选松手后由 [`Self::finish_quick_copy_if_ready`] 直接产出录屏请求。
    pub fn set_record_hotkey_mode(&mut self, enabled: bool) {
        self.record_hotkey_mode = enabled;
        if enabled {
            self.quick_copy_mode = true;
        }
    }

    /// 一键框选直拷或录屏热键模式下，一旦选区确定立即产出对应结果（不展示工具栏与样式条）。
    ///
    /// 录屏热键模式优先于直拷模式；未产生有效选区时返回 `None`，不启动录制。
    pub fn finish_quick_copy_if_ready(&self) -> Option<CaptureOutcome> {
        if self.record_hotkey_mode {
            return self
                .selection
                .filter(|sel| !sel.is_empty())
                .map(CaptureOutcome::RecordScreen);
        }
        if self.auto_ocr_mode {
            return self
                .selection
                .filter(|sel| !sel.is_empty())
                .map(CaptureOutcome::ExtractTextImage);
        }
        if self.quick_copy_mode {
            self.selection.map(CaptureOutcome::CopyImage)
        } else {
            None
        }
    }

    fn effective_selection_ratio(&self) -> Option<f32> {
        if self.shift_down {
            Some(self.selection_aspect.ratio().unwrap_or(1.0))
        } else {
            self.selection_aspect.ratio()
        }
    }

    fn constrain_resize(
        &self,
        origin: PhysicalRect,
        handle: ResizeHandle,
        pt: PhysicalPoint,
        bounds: PhysicalRect,
    ) -> Option<PhysicalRect> {
        let Some(ratio) = self.effective_selection_ratio() else {
            return resize_rect(origin, handle, pt).intersect(&bounds);
        };
        let left = origin.x;
        let top = origin.y;
        let right = origin.right();
        let bottom = origin.bottom();
        let (anchor, target) = match handle {
            ResizeHandle::TopLeft => (PhysicalPoint::new(right, bottom), pt),
            ResizeHandle::TopRight => (PhysicalPoint::new(left, bottom), pt),
            ResizeHandle::BottomLeft => (PhysicalPoint::new(right, top), pt),
            ResizeHandle::BottomRight => (PhysicalPoint::new(left, top), pt),
            // 四边手柄只沿被拖拽的轴取目标点，让该轴主导比例换算；
            // 固定角取对边上的角，避免另一轴旧长度抢占主导轴导致拖不动。
            ResizeHandle::Top => (
                PhysicalPoint::new(left, bottom),
                PhysicalPoint::new(left, pt.y),
            ),
            ResizeHandle::Bottom => (
                PhysicalPoint::new(left, top),
                PhysicalPoint::new(left, pt.y),
            ),
            ResizeHandle::Left => (
                PhysicalPoint::new(right, top),
                PhysicalPoint::new(pt.x, top),
            ),
            ResizeHandle::Right => (PhysicalPoint::new(left, top), PhysicalPoint::new(pt.x, top)),
        };
        Some(constrain_to_ratio(anchor, target, Some(ratio), bounds))
    }

    /// 立即按上次选区执行一次快速复制截图。
    pub fn repeat_last_selection(&mut self) -> Option<CaptureOutcome> {
        self.restore_last_selection().map(CaptureOutcome::CopyImage)
    }

    pub fn show_shortcut_guide(&self) -> bool {
        self.show_guide_enabled
            && self.color_picker.is_none()
            && self.size_editor.is_none()
            && !self.presets_panel_open
            && self.canvas.active_tool.is_none()
            && !self.canvas.is_editing_text()
    }

    pub fn desktop_bounds(&self) -> PhysicalRect {
        self.snapshot.bounds
    }

    pub fn is_color_picker_eyedropper(&self) -> bool {
        self.color_picker
            .as_ref()
            .is_some_and(|p| p.eyedropper_active)
    }

    /// 打开 PixPin 风格调色板弹窗（点击已选中色块或左侧彩虹当前色块时触发）。
    pub fn open_color_picker(&mut self, target_swatch: Option<usize>, anchor_rect: PhysicalRect) {
        self.open_color_picker_for(PickerTarget::MainColor, target_swatch, anchor_rect);
    }

    /// 打开调色板并指定作用目标（主颜色或标签底色）。
    pub fn open_color_picker_for(
        &mut self,
        target: PickerTarget,
        target_swatch: Option<usize>,
        anchor_rect: PhysicalRect,
    ) {
        let mon = self
            .monitor_for(PhysicalPoint::new(anchor_rect.x, anchor_rect.y))
            .cloned();
        let (mb, scale) = mon
            .map(|m| (m.bounds, m.scale_factor().clamp(1.0, 3.0)))
            .unwrap_or_else(|| (self.desktop_bounds(), 1.0));
        let initial = match target {
            PickerTarget::MainColor => self.canvas.active_display_color(),
            PickerTarget::LabelBox => self.canvas.label_box_color,
        };
        self.close_presets_panel();
        self.toolbar_menu = ToolbarMenu::None;
        self.style_popover = StylePopover::None;
        self.hovered_action = None;
        self.hovered_style = None;
        self.color_picker = Some(ColorPickerState::open(
            initial,
            target,
            target_swatch,
            self.canvas.palette,
            anchor_rect,
            mb,
            scale,
        ));
    }

    /// 打开选区左上角尺寸/坐标精确编辑弹层。
    pub fn open_size_editor(&mut self, anchor_rect: PhysicalRect, engine: Rc<dyn TextEngine>) {
        if self.pin_image_bounds.is_some() {
            return;
        }
        let Some(sel) = self.selection else {
            return;
        };
        let mon = self
            .monitor_for(PhysicalPoint::new(anchor_rect.x, anchor_rect.y))
            .cloned();
        let (mb, scale) = mon
            .map(|m| (m.bounds, m.scale_factor().clamp(1.0, 3.0)))
            .unwrap_or_else(|| (self.desktop_bounds(), 1.0));
        self.toolbar_menu = ToolbarMenu::None;
        self.style_popover = StylePopover::None;
        self.close_presets_panel();
        self.color_picker = None;
        self.hovered_action = None;
        self.hovered_style = None;
        self.size_editor = Some(SizeEditorState::open(sel, anchor_rect, mb, scale, engine));
    }

    /// 将当前内联尺寸编辑条中的有效数值实时同步预览到选区矩形（不关闭编辑条）。
    pub fn sync_size_editor_preview(&mut self) -> bool {
        let Some(editor) = &self.size_editor else {
            return false;
        };
        let next = editor.resolve_rect(editor.original_selection, self.desktop_bounds());
        let changed = self.selection != Some(next);
        if changed {
            self.selection = Some(next);
        }
        changed
    }

    /// 确认尺寸/坐标编辑并关闭内联编辑条，返回选区相较打开前是否发生有效变更。
    pub fn confirm_size_editor(&mut self) -> bool {
        let Some(editor) = self.size_editor.take() else {
            return false;
        };
        let next = editor.resolve_rect(editor.original_selection, self.desktop_bounds());
        let changed = next != editor.original_selection;
        if changed {
            self.clear_qr();
        }
        self.selection = Some(next);
        self.hovered_size_badge = self.hit_size_badge(self.cursor).is_some();
        changed
    }

    /// 取消尺寸/坐标编辑：回滚至打开编辑条前的原始选区并关闭编辑条。
    pub fn cancel_size_editor(&mut self) {
        if let Some(editor) = self.size_editor.take() {
            self.selection = Some(editor.original_selection);
        }
        self.hovered_size_badge = self.hit_size_badge(self.cursor).is_some();
    }

    /// 处理尺寸内联编辑条打开时的左键按下事件。
    pub fn size_editor_left_down(&mut self, pt: PhysicalPoint) -> SizeEditorClickResult {
        self.cursor = pt;
        let hit = self.size_editor.as_ref().and_then(|e| e.hit_test(pt));
        match hit {
            Some(SizeEditorHit::Field(field)) => {
                let switching = self.size_editor.as_ref().is_some_and(|e| e.focus != field);
                if switching {
                    self.sync_size_editor_preview();
                }
                let dragging = self
                    .size_editor
                    .as_mut()
                    .is_some_and(|ed| ed.on_field_mouse_down(field, pt.x));
                if dragging {
                    SizeEditorClickResult::DragText
                } else {
                    SizeEditorClickResult::Handled
                }
            }
            Some(SizeEditorHit::ConfirmBtn) | None => SizeEditorClickResult::Confirmed {
                changed: self.confirm_size_editor(),
            },
            Some(SizeEditorHit::PanelBody) => SizeEditorClickResult::Handled,
        }
    }

    /// 处理尺寸内联编辑条打开时的左键双击事件：命中输入框则直接全选其文本。
    pub fn size_editor_double_click(&mut self, pt: PhysicalPoint) -> SizeEditorClickResult {
        self.cursor = pt;
        let hit = self.size_editor.as_ref().and_then(|e| e.hit_test(pt));
        match hit {
            Some(SizeEditorHit::Field(field)) => {
                if let Some(ed) = self.size_editor.as_mut() {
                    ed.on_field_double_click(field);
                }
                SizeEditorClickResult::Handled
            }
            Some(SizeEditorHit::ConfirmBtn) | None => SizeEditorClickResult::Confirmed {
                changed: self.confirm_size_editor(),
            },
            Some(SizeEditorHit::PanelBody) => SizeEditorClickResult::Handled,
        }
    }

    /// 结束尺寸编辑框内的鼠标拖拽选字。
    pub fn size_editor_left_up(&mut self) {
        if let Some(ed) = self.size_editor.as_mut() {
            ed.stop_dragging_text();
        }
    }

    /// 将调色板当前实时选色同步预览到画布及刚绘制的活动标注上。
    pub fn sync_color_picker_preview(&mut self) {
        if let Some(picker) = &self.color_picker {
            match picker.target {
                PickerTarget::MainColor => self.canvas.set_color(picker.current_rgba()),
                PickerTarget::LabelBox => {
                    self.canvas.set_label_box_color(picker.current_rgba());
                }
            }
        }
    }

    /// 确认调色板选色：写入目标快捷色块（如有）并关闭弹窗。
    pub fn confirm_color_picker(&mut self) {
        let Some(mut picker) = self.color_picker.take() else {
            return;
        };
        picker.commit_text_inputs();
        let final_color = picker.current_rgba();
        match picker.target {
            PickerTarget::MainColor => {
                if let Some(idx) = picker.target_swatch {
                    if let Some(slot) = self.canvas.palette.get_mut(idx) {
                        *slot = final_color;
                    }
                }
                self.canvas.set_color(final_color);
            }
            PickerTarget::LabelBox => {
                self.canvas.set_label_box_color(final_color);
            }
        }
        self.drag = DragMode::Idle;
    }

    /// 取消调色板选色：回滚至打开前的原始颜色并关闭弹窗。
    pub fn cancel_color_picker(&mut self) {
        if let Some(picker) = self.color_picker.take() {
            match picker.target {
                PickerTarget::MainColor => self.canvas.set_color(picker.original_color),
                PickerTarget::LabelBox => {
                    self.canvas.set_label_box_color(picker.original_color);
                }
            }
        }
        self.drag = DragMode::Idle;
    }

    /// 处理调色板打开期间的鼠标左键按下事件，返回是否需要 Win32 鼠标捕获（拖拽滑块/标题栏）。
    pub fn color_picker_left_down(&mut self, pt: PhysicalPoint) -> bool {
        self.cursor = pt;
        if self.is_color_picker_eyedropper() {
            if let Some(sampled) = self.snapshot.pixel_at_global(pt) {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.set_sampled_rgb(sampled);
                }
                self.sync_color_picker_preview();
            } else if let Some(picker) = self.color_picker.as_mut() {
                picker.eyedropper_active = false;
            }
            return false;
        }

        let hit = self.color_picker.as_ref().and_then(|p| p.hit_test(pt));
        match hit {
            Some(PickerHit::TitleBar) => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.blur_inputs();
                    picker.format_menu_open = false;
                    self.drag = DragMode::MovingColorPicker {
                        origin: picker.origin,
                        grab: pt,
                    };
                    return true;
                }
                false
            }
            Some(PickerHit::CloseBtn | PickerHit::CancelBtn) => {
                self.cancel_color_picker();
                false
            }
            Some(PickerHit::ConfirmBtn) => {
                self.confirm_color_picker();
                false
            }
            Some(PickerHit::SvBox) => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.format_menu_open = false;
                    picker.update_sv_from_point(pt);
                }
                self.sync_color_picker_preview();
                self.drag = DragMode::ColorPickerSv;
                true
            }
            Some(PickerHit::HueTrack) => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.format_menu_open = false;
                    picker.update_hue_from_x(pt.x);
                }
                self.sync_color_picker_preview();
                self.drag = DragMode::ColorPickerHue;
                true
            }
            Some(PickerHit::AlphaTrack) => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.format_menu_open = false;
                    picker.update_alpha_from_x(pt.x);
                }
                self.sync_color_picker_preview();
                self.drag = DragMode::ColorPickerAlpha;
                true
            }
            Some(PickerHit::EyedropperBtn) => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.blur_inputs();
                    picker.format_menu_open = false;
                    picker.eyedropper_active = true;
                    picker.hovered = None;
                }
                false
            }
            Some(PickerHit::FormatBtn) => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.blur_inputs();
                    picker.format_menu_open = !picker.format_menu_open;
                }
                false
            }
            Some(PickerHit::FormatMenuItem(fmt)) => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.set_format(fmt);
                }
                false
            }
            Some(PickerHit::PaletteSwatch(i)) => {
                // 常用色只取色，不改写快捷色板槽位。
                let swatch = self
                    .color_picker
                    .as_ref()
                    .and_then(|p| p.swatches.get(i).copied());
                if let Some(color) = swatch {
                    if let Some(picker) = self.color_picker.as_mut() {
                        picker.blur_inputs();
                        picker.format_menu_open = false;
                        picker.set_sampled_rgb(color);
                    }
                    self.sync_color_picker_preview();
                }
                false
            }
            Some(PickerHit::ColorInput) => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.focus_input(PickerFocus::ColorInput);
                }
                false
            }
            Some(PickerHit::AlphaInput) => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.focus_input(PickerFocus::AlphaInput);
                }
                false
            }
            Some(PickerHit::PanelBody) | None => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.blur_inputs();
                    picker.format_menu_open = false;
                }
                false
            }
        }
    }

    pub fn color_picker_wheel(&mut self, delta: i32) -> bool {
        let Some(picker) = self.color_picker.as_mut() else {
            return false;
        };
        if picker.eyedropper_active {
            return false;
        }
        match picker.hovered {
            Some(PickerHit::AlphaTrack | PickerHit::AlphaInput) => {
                let next = (picker.alpha_percent() as i32 + delta * 5).clamp(0, 100) as u32;
                picker.set_alpha_percent(next);
                self.sync_color_picker_preview();
                true
            }
            Some(PickerHit::HueTrack) => {
                picker.hue = (picker.hue + delta as f32 * 5.0).rem_euclid(360.0);
                picker.sync_text_from_hsva();
                self.sync_color_picker_preview();
                true
            }
            _ => false,
        }
    }

    pub fn show_magnifier(&self) -> bool {
        if self.is_color_picker_eyedropper() {
            return true;
        }
        if self.color_picker.is_some()
            || self.size_editor.is_some()
            || self.pin_image_bounds.is_some()
        {
            return false;
        }
        !matches!(
            self.drag,
            DragMode::Moving { .. }
                | DragMode::Drawing { .. }
                | DragMode::MovingShape { .. }
                | DragMode::ResizingShape { .. }
                | DragMode::MovingMosaicRect { .. }
                | DragMode::ResizingMosaicRect { .. }
                | DragMode::MovingArrow { .. }
                | DragMode::MovingArrowEndpoint { .. }
                | DragMode::BendingArrow
                | DragMode::MovingPolylineVertex { .. }
                | DragMode::BendingPolylineSegment { .. }
                | DragMode::MovingPolyline { .. }
                | DragMode::MovingLabel { .. }
                | DragMode::MovingWatermark { .. }
                | DragMode::AdjustingCornerRadius
                | DragMode::Sliding(_)
                | DragMode::MovingColorPicker { .. }
                | DragMode::ColorPickerSv
                | DragMode::ColorPickerHue
                | DragMode::ColorPickerAlpha
        ) && self.hovered_action.is_none()
            && !self.hovered_size_badge
            && self.hovered_resize_handle().is_none()
            && self.toolbar_menu == ToolbarMenu::None
            && self.canvas.active_tool.is_none()
    }

    fn monitor_for(&self, pt: PhysicalPoint) -> Option<&MonitorInfo> {
        self.monitors
            .iter()
            .find(|m| m.bounds.contains(pt))
            .or_else(|| self.monitors.first())
    }

    /// 目标点所在显示器的缩放系数；pt 与物理像素的标签字号换算依赖它。
    pub(crate) fn scale_at(&self, pt: PhysicalPoint) -> f32 {
        self.monitor_for(pt)
            .map(|m| m.scale_factor().clamp(1.0, 3.0))
            .unwrap_or(1.0)
    }

    pub fn current_color(&self) -> Option<Rgba> {
        self.snapshot.pixel_at_global(self.cursor)
    }

    pub fn formatted_color(&self) -> Option<String> {
        let c = self.current_color()?;
        Some(match self.color_format {
            ColorFormat::Hex => c.to_hex(),
            ColorFormat::Rgb => c.to_rgb_string(),
        })
    }

    pub fn toggle_color_format(&mut self) {
        self.color_format = match self.color_format {
            ColorFormat::Hex => ColorFormat::Rgb,
            ColorFormat::Rgb => ColorFormat::Hex,
        };
    }

    pub fn hit_test(&self, pt: PhysicalPoint) -> HitTarget {
        let Some(sel) = self.selection else {
            return HitTarget::Outside;
        };

        if self.pin_image_bounds.is_none() {
            for handle in ResizeHandle::ALL {
                let hp = handle.position_on(sel);
                if (pt.x - hp.x).abs() <= HANDLE_HIT_RADIUS
                    && (pt.y - hp.y).abs() <= HANDLE_HIT_RADIUS
                {
                    return HitTarget::Handle(handle);
                }
            }
        }

        if sel.contains(pt) {
            HitTarget::Inside
        } else {
            HitTarget::Outside
        }
    }

    /// 光标悬停在选区缩放手柄上时返回该手柄，供「拖动裁剪图像」提示与放大镜互斥使用。
    /// 菜单、弹层、标注工具或拖拽过程中不提示，避免与既有 UI 抢占。
    pub(crate) fn hovered_resize_handle(&self) -> Option<ResizeHandle> {
        if self.pin_image_bounds.is_some()
            || self.quick_copy_mode
            || self.drag != DragMode::Idle
            || self.canvas.active_tool.is_some()
            || self.color_picker.is_some()
            || self.size_editor.is_some()
            || self.presets_panel_open
            || self.toolbar_menu != ToolbarMenu::None
        {
            return None;
        }
        match self.hit_test(self.cursor) {
            HitTarget::Handle(handle) => Some(handle),
            _ => None,
        }
    }

    /// 统一处理滚轮交互：未框选时切换吸附层级；悬停圆角滑块时调圆角；其余情况调画笔/边框粗细。
    pub fn handle_wheel(&mut self, delta: i32) -> bool {
        if self.color_picker.is_some() {
            return self.color_picker_wheel(delta);
        }
        if let Some(ed) = self.size_editor.as_mut() {
            let target_field = match ed.hovered {
                Some(SizeEditorHit::Field(field)) => Some(field),
                _ => Some(ed.focus),
            };
            if let Some(field) = target_field {
                ed.focus = field;
                if ed.step_focused(delta) {
                    self.sync_size_editor_preview();
                    return true;
                }
            }
            return false;
        }
        if self.selection.is_none() {
            return self.cycle_snap_level(delta);
        }
        if self.style_popover == StylePopover::Slider(SliderTarget::CornerRadius)
            || self.hovered_style == Some(StyleWidget::CornerRadiusBtn)
        {
            return self.canvas.adjust_corner_radius(delta);
        }
        if self.style_popover == StylePopover::Slider(SliderTarget::WatermarkOpacity)
            || self.hovered_style == Some(StyleWidget::WatermarkOpacityBtn)
        {
            let next = (self.canvas.watermark_opacity as i32 + delta * 5).clamp(5, 100) as u32;
            let changed = next as u8 != self.canvas.watermark_opacity;
            if changed {
                self.canvas.set_watermark_opacity(next);
            }
            return changed;
        }
        if self.style_popover == StylePopover::Slider(SliderTarget::HighlightOpacity)
            || self.hovered_style == Some(StyleWidget::HighlightOpacityBtn)
        {
            let next = (self.canvas.highlight_opacity as i32 + delta * 5).clamp(5, 100) as u32;
            let changed = next as u8 != self.canvas.highlight_opacity;
            if changed {
                self.canvas.set_highlight_opacity(next);
            }
            return changed;
        }
        if self.style_popover == StylePopover::Slider(SliderTarget::WatermarkSpacing)
            || self.hovered_style == Some(StyleWidget::WatermarkSpacingBtn)
        {
            let next = (self.canvas.watermark_spacing as i32 + delta * 12).clamp(36, 240) as u32;
            let changed = next != self.canvas.watermark_spacing;
            if changed {
                self.canvas.set_watermark_spacing(next);
            }
            return changed;
        }
        self.canvas.adjust_thickness(delta)
    }

    /// 返回当前活动矩形右上角内侧的画布圆角拖拽控点坐标（矩形过小时不显示）。
    pub fn active_shape_corner_handle(&self) -> Option<PhysicalPoint> {
        let (kind, rect, corner_radius) = self.canvas.active_shape()?;
        if kind != ShapeKind::Rect || rect.width < 32 || rect.height < 32 {
            return None;
        }
        let scale = self
            .monitor_for(PhysicalPoint::new(rect.x, rect.y))
            .map(|m| m.scale_factor().clamp(1.0, 3.0))
            .unwrap_or(1.0);
        let max_r = (rect.width.min(rect.height) as f32 * 0.5).max(1.0);
        let eff_r = corner_radius.min(max_r);
        let min_inset = (13.0 * scale).min(rect.width as f32 * 0.35);
        let hx = (rect.right() as f32 - eff_r.max(min_inset))
            .max(rect.x as f32 + rect.width as f32 * 0.5)
            .round() as i32;
        let hy = (rect.y as f32 + (13.0 * scale).min(rect.height as f32 * 0.35)).round() as i32;
        Some(PhysicalPoint::new(hx, hy))
    }

    /// 标签工具下悬停在可拖拽的已有标签上：壳层据此显示移动光标。
    pub fn label_drag_hover_at(&self, pt: PhysicalPoint) -> bool {
        self.canvas.active_tool == Some(ToolKind::Label)
            && self.canvas.label_edit.is_none()
            && self.canvas.label_hit_index_at(pt).is_some()
    }

    /// 命中检测当前活动图形的圆角控点、8 方向缩放控点或图形内部移动区域。
    pub fn hit_active_shape(&self, pt: PhysicalPoint) -> Option<ShapeHit> {
        if self.pin_image_bounds.is_some() && self.hit_test(pt) == HitTarget::Outside {
            return None;
        }
        let (_, rect, _) = self.canvas.active_shape()?;
        if let Some(cp) = self.active_shape_corner_handle() {
            let dx = pt.x - cp.x;
            let dy = pt.y - cp.y;
            if dx * dx + dy * dy <= 10 * 10 {
                return Some(ShapeHit::CornerRadius);
            }
        }
        for handle in ResizeHandle::ALL {
            let hp = handle.position_on(rect);
            if (pt.x - hp.x).abs() <= HANDLE_HIT_RADIUS && (pt.y - hp.y).abs() <= HANDLE_HIT_RADIUS
            {
                return Some(ShapeHit::Handle(handle));
            }
        }
        rect.contains(pt).then_some(ShapeHit::Inside)
    }

    /// 命中检测当前活动框选马赛克的 8 方向缩放控点或矩形内部移动区域。
    pub fn hit_active_mosaic_rect(&self, pt: PhysicalPoint) -> Option<ShapeHit> {
        if self.pin_image_bounds.is_some() && self.hit_test(pt) == HitTarget::Outside {
            return None;
        }
        let rect = self.canvas.active_mosaic_rect()?;
        for handle in ResizeHandle::ALL {
            let hp = handle.position_on(rect);
            if (pt.x - hp.x).abs() <= HANDLE_HIT_RADIUS && (pt.y - hp.y).abs() <= HANDLE_HIT_RADIUS
            {
                return Some(ShapeHit::Handle(handle));
            }
        }
        rect.contains(pt).then_some(ShapeHit::Inside)
    }

    /// 命中检测当前活动箭头的起点、终点、中点曲线控点或箭身主体。
    pub fn hit_active_arrow(&self, pt: PhysicalPoint) -> Option<ArrowHit> {
        if self.pin_image_bounds.is_some() && self.hit_test(pt) == HitTarget::Outside {
            return None;
        }
        let (start, end, control) = self.canvas.active_arrow()?;
        if (pt.x - start.x).abs() <= HANDLE_HIT_RADIUS
            && (pt.y - start.y).abs() <= HANDLE_HIT_RADIUS
        {
            return Some(ArrowHit::Start);
        }
        if (pt.x - end.x).abs() <= HANDLE_HIT_RADIUS && (pt.y - end.y).abs() <= HANDLE_HIT_RADIUS {
            return Some(ArrowHit::End);
        }
        let mid = crate::canvas::quad_bezier_midpoint(start, control, end);
        let dx = pt.x - mid.x;
        let dy = pt.y - mid.y;
        if dx * dx + dy * dy <= 10 * 10 {
            return Some(ArrowHit::CurveControl);
        }
        let tol = (self.canvas.thickness * 0.5 + 8.0).max(10.0);
        if crate::canvas::dist_to_quad_bezier(pt, start, control, end) <= tol {
            return Some(ArrowHit::Shaft);
        }
        None
    }

    /// 命中检测当前活动折线的顶点控点、线段中点弯曲控点或线段主体（供二次拖拽微调折点/拉弯/整体移动）。
    pub fn hit_active_polyline(&self, pt: PhysicalPoint) -> Option<PolylineHit> {
        if self.pin_image_bounds.is_some() && self.hit_test(pt) == HitTarget::Outside {
            return None;
        }
        let (pts, controls) = self.canvas.active_polyline_with_controls()?;
        for (i, &v) in pts.iter().enumerate() {
            if (pt.x - v.x).abs() <= HANDLE_HIT_RADIUS && (pt.y - v.y).abs() <= HANDLE_HIT_RADIUS {
                return Some(PolylineHit::Vertex(i));
            }
        }
        for (seg_idx, w) in pts.windows(2).enumerate() {
            let ctrl = controls.get(seg_idx).copied().flatten();
            let mid = crate::canvas::quad_bezier_midpoint(w[0], ctrl, w[1]);
            let dx = pt.x - mid.x;
            let dy = pt.y - mid.y;
            if dx * dx + dy * dy <= 10 * 10 {
                return Some(PolylineHit::CurveControl(seg_idx));
            }
        }
        let tol = (self.canvas.thickness * 0.5 + 6.0).max(9.0);
        for (seg_idx, w) in pts.windows(2).enumerate() {
            let ctrl = controls.get(seg_idx).copied().flatten();
            if crate::canvas::dist_to_quad_bezier(pt, w[0], ctrl, w[1]) <= tol {
                return Some(PolylineHit::Segment);
            }
        }
        None
    }

    pub fn on_left_down(&mut self, pt: PhysicalPoint) {
        self.cursor = pt;
        self.toolbar_menu = ToolbarMenu::None;
        self.hovered_presets_btn = false;
        self.close_presets_panel();
        if self.pin_image_bounds.is_some() && self.hit_test(pt) == HitTarget::Outside {
            return;
        }
        if matches!(
            self.canvas.active_tool,
            Some(ToolKind::Shape | ToolKind::Highlight)
        ) {
            if let Some((_, shape_rect, _)) = self.canvas.active_shape() {
                if let Some(hit) = self.hit_active_shape(pt) {
                    match hit {
                        ShapeHit::CornerRadius => {
                            self.drag = DragMode::AdjustingCornerRadius;
                        }
                        ShapeHit::Handle(handle) => {
                            self.drag = DragMode::ResizingShape {
                                handle,
                                origin: shape_rect,
                            };
                        }
                        ShapeHit::Inside => {
                            self.drag = DragMode::MovingShape {
                                origin: shape_rect,
                                grab: pt,
                            };
                        }
                    }
                    return;
                }
            }
            if let Some(shape_rect) = self.canvas.select_shape_at(pt) {
                self.drag = DragMode::MovingShape {
                    origin: shape_rect,
                    grab: pt,
                };
                return;
            }
        }
        if self.canvas.active_tool == Some(ToolKind::Arrow) {
            if let Some((start, end, control)) = self.canvas.active_arrow() {
                if let Some(hit) = self.hit_active_arrow(pt) {
                    match hit {
                        ArrowHit::Start => {
                            self.drag = DragMode::MovingArrowEndpoint {
                                is_end: false,
                                origin_start: start,
                                origin_end: end,
                                origin_control: control,
                            };
                        }
                        ArrowHit::End => {
                            self.drag = DragMode::MovingArrowEndpoint {
                                is_end: true,
                                origin_start: start,
                                origin_end: end,
                                origin_control: control,
                            };
                        }
                        ArrowHit::CurveControl => {
                            self.drag = DragMode::BendingArrow;
                        }
                        ArrowHit::Shaft => {
                            self.drag = DragMode::MovingArrow {
                                origin_start: start,
                                origin_end: end,
                                origin_control: control,
                                grab: pt,
                            };
                        }
                    }
                    return;
                }
            }
            if let Some((start, end, control)) = self.canvas.select_arrow_at(pt) {
                self.drag = DragMode::MovingArrow {
                    origin_start: start,
                    origin_end: end,
                    origin_control: control,
                    grab: pt,
                };
                return;
            }
        }
        if self.canvas.active_tool == Some(ToolKind::Mosaic)
            && self.canvas.mosaic_mode == StrokeMode::Rect
        {
            if let Some(mosaic_rect) = self.canvas.active_mosaic_rect() {
                if let Some(hit) = self.hit_active_mosaic_rect(pt) {
                    match hit {
                        ShapeHit::Handle(handle) => {
                            self.drag = DragMode::ResizingMosaicRect {
                                handle,
                                origin: mosaic_rect,
                            };
                        }
                        ShapeHit::Inside | ShapeHit::CornerRadius => {
                            self.drag = DragMode::MovingMosaicRect {
                                origin: mosaic_rect,
                                grab: pt,
                            };
                        }
                    }
                    return;
                }
            }
            if let Some(mosaic_rect) = self.canvas.select_mosaic_rect_at(pt) {
                self.drag = DragMode::MovingMosaicRect {
                    origin: mosaic_rect,
                    grab: pt,
                };
                return;
            }
        }
        if matches!(
            self.canvas.active_tool,
            Some(ToolKind::Line | ToolKind::Polyline)
        ) && !self.canvas.is_drawing_polyline()
        {
            if let Some(hit) = self.hit_active_polyline(pt) {
                match hit {
                    PolylineHit::Vertex(index) => {
                        self.drag = DragMode::MovingPolylineVertex { index };
                    }
                    PolylineHit::CurveControl(seg_index) => {
                        self.drag = DragMode::BendingPolylineSegment { seg_index };
                    }
                    PolylineHit::Segment => {
                        if let Some((pts, ctrls)) = self.canvas.active_polyline_with_controls() {
                            self.polyline_drag_origin = pts.to_vec();
                            self.polyline_drag_controls = ctrls.to_vec();
                            self.drag = DragMode::MovingPolyline { grab: pt };
                        }
                    }
                }
                return;
            }
            if self.canvas.select_polyline_at(pt) {
                if let Some((pts, ctrls)) = self.canvas.active_polyline_with_controls() {
                    self.polyline_drag_origin = pts.to_vec();
                    self.polyline_drag_controls = ctrls.to_vec();
                    self.drag = DragMode::MovingPolyline { grab: pt };
                }
                return;
            }
        }

        if self.canvas.active_tool == Some(ToolKind::Step) {
            self.canvas.commit_text();
            if self.canvas.select_step_at(pt).is_some() {
                return;
            }
        }

        if self.canvas.active_tool == Some(ToolKind::Label) {
            self.canvas.commit_text();
            let scale = self.scale_at(pt);
            self.canvas.label_scale = scale;
            if let Some(idx) = self.canvas.select_label_at(pt, scale) {
                if let Some(origin_dot) = self.canvas.label_dot(idx) {
                    self.drag = DragMode::MovingLabel {
                        index: idx,
                        origin_dot,
                        grab: pt,
                    };
                }
                return;
            }
        }

        match self.hit_test(pt) {
            HitTarget::Handle(handle) => {
                if let Some(origin) = self.selection {
                    self.clear_qr();
                    self.drag = DragMode::Resizing { handle, origin };
                }
            }
            HitTarget::Inside => {
                if self.canvas.active_tool == Some(ToolKind::Watermark) {
                    self.canvas.commit_text();
                    self.canvas.ensure_watermark();
                    self.drag = DragMode::MovingWatermark {
                        origin_offset: self.canvas.current_watermark_offset(),
                        grab: pt,
                    };
                } else if matches!(
                    self.canvas.active_tool,
                    Some(ToolKind::Line | ToolKind::Polyline)
                ) {
                    self.canvas.click_polyline_point(pt, self.shift_down);
                    self.drag = DragMode::Drawing { anchor: pt };
                } else if self.canvas.active_tool.is_some() {
                    self.canvas.begin_draw(pt);
                    self.drag = DragMode::Drawing { anchor: pt };
                } else if self.pin_image_bounds.is_none() {
                    if let Some(origin) = self.selection {
                        self.clear_qr();
                        self.drag = DragMode::Moving { origin, grab: pt };
                    }
                }
            }
            HitTarget::Outside => {
                if self.canvas.is_drawing_polyline() {
                    self.canvas.commit_polyline();
                    return;
                }
                let snap_candidate = if self.selection.is_none() {
                    self.hovered_snap.or_else(|| self.find_snap_rect(pt))
                } else {
                    None
                };
                self.clear_qr();
                self.selection = None;
                self.hovered_snap = snap_candidate;
                self.drag = DragMode::Creating {
                    anchor: pt,
                    snap_candidate,
                };
            }
        }
    }

    pub fn on_mouse_move(&mut self, pt: PhysicalPoint) {
        self.cursor = pt;
        let bounds = self.desktop_bounds();
        if !matches!(self.drag, DragMode::Idle) {
            self.hovered_presets_btn = false;
            self.hovered_presets = None;
        }

        match self.drag {
            DragMode::Idle => {
                if let Some(picker) = self.color_picker.as_mut() {
                    if !picker.eyedropper_active {
                        picker.hovered = picker.hit_test(pt);
                    }
                    return;
                }
                if let Some(ed) = self.size_editor.as_mut() {
                    if ed.dragging_text {
                        let _ = ed.on_mouse_drag(pt);
                    } else {
                        ed.hovered = ed.hit_test(pt);
                    }
                    return;
                }
                if self.selection.is_none() {
                    self.snap_level = 0;
                    self.hovered_snap = self.find_snap_rect(pt);
                    self.hovered_action = None;
                    self.hovered_style = None;
                    self.hovered_size_badge = false;
                    self.hovered_presets_btn = false;
                    self.hovered_presets = None;
                } else {
                    self.hovered_snap = None;
                    self.hovered_action = self.hit_toolbar(pt);
                    self.hovered_size_badge = self.hit_size_badge(pt).is_some();
                    self.update_style_hover(pt);
                    self.hovered_presets_btn =
                        !self.presets_panel_open && self.hit_presets_button(pt);
                    self.hovered_presets = if self.presets_panel_open {
                        self.hit_presets_panel(pt)
                    } else {
                        None
                    };
                    if self.canvas.is_drawing_polyline() {
                        let clamp = self.selection.unwrap_or(bounds);
                        let clamped = PhysicalPoint::new(
                            pt.x.clamp(clamp.x, clamp.right() - 1),
                            pt.y.clamp(clamp.y, clamp.bottom() - 1),
                        );
                        self.canvas
                            .update_polyline_preview(clamped, self.shift_down);
                    }
                }
            }
            DragMode::Creating { anchor, .. } => {
                if (pt.x - anchor.x).abs() >= 3 || (pt.y - anchor.y).abs() >= 3 {
                    self.hovered_snap = None;
                    let ratio = self.effective_selection_ratio();
                    self.selection = Some(constrain_to_ratio(anchor, pt, ratio, bounds));
                }
            }
            DragMode::Moving { origin, grab } => {
                let moved = origin.translated(pt.x - grab.x, pt.y - grab.y);
                self.selection = Some(moved.clamp_within(&bounds));
            }
            DragMode::Resizing { handle, origin } => {
                self.selection = self.constrain_resize(origin, handle, pt, bounds);
            }
            DragMode::Drawing { anchor } => {
                if matches!(
                    self.canvas.active_tool,
                    Some(ToolKind::Line | ToolKind::Polyline)
                ) {
                    let clamp = self.selection.unwrap_or(bounds);
                    let clamped = PhysicalPoint::new(
                        pt.x.clamp(clamp.x, clamp.right() - 1),
                        pt.y.clamp(clamp.y, clamp.bottom() - 1),
                    );
                    self.canvas
                        .update_polyline_preview(clamped, self.shift_down);
                } else {
                    let mut target = if let Some(view) =
                        self.selection.filter(|_| self.pin_image_bounds.is_some())
                    {
                        PhysicalPoint::new(
                            pt.x.clamp(view.x, view.right() - 1),
                            pt.y.clamp(view.y, view.bottom() - 1),
                        )
                    } else {
                        pt
                    };
                    if self.shift_down
                        && matches!(
                            self.canvas.active_tool,
                            Some(ToolKind::Shape | ToolKind::Highlight)
                        )
                    {
                        target = pureshot_ui::canvas::geometry::constrain_square(anchor, target);
                    }
                    self.canvas.update_draw(anchor, target);
                }
            }
            DragMode::MovingShape { origin, grab } => {
                let clamp_bounds = self.pin_image_bounds.or(self.selection).unwrap_or(bounds);
                let moved = origin
                    .translated(pt.x - grab.x, pt.y - grab.y)
                    .clamp_within(&clamp_bounds);
                self.canvas.update_active_shape_rect(moved);
            }
            DragMode::ResizingShape { handle, origin } => {
                let clamp_bounds = self.pin_image_bounds.or(self.selection).unwrap_or(bounds);
                if let Some(resized) = resize_rect(origin, handle, pt).intersect(&clamp_bounds) {
                    if resized.width >= 8 && resized.height >= 8 {
                        self.canvas.update_active_shape_rect(resized);
                    }
                }
            }
            DragMode::MovingMosaicRect { origin, grab } => {
                let clamp_bounds = self.pin_image_bounds.or(self.selection).unwrap_or(bounds);
                let moved = origin
                    .translated(pt.x - grab.x, pt.y - grab.y)
                    .clamp_within(&clamp_bounds);
                self.canvas.update_active_mosaic_rect(moved);
            }
            DragMode::ResizingMosaicRect { handle, origin } => {
                let clamp_bounds = self.pin_image_bounds.or(self.selection).unwrap_or(bounds);
                if let Some(resized) = resize_rect(origin, handle, pt).intersect(&clamp_bounds) {
                    if resized.width >= 8 && resized.height >= 8 {
                        self.canvas.update_active_mosaic_rect(resized);
                    }
                }
            }
            DragMode::MovingArrow {
                origin_start,
                origin_end,
                origin_control,
                grab,
            } => {
                let clamp_bounds = self.pin_image_bounds.or(self.selection).unwrap_or(bounds);
                let min_x = origin_start.x.min(origin_end.x);
                let max_x = origin_start.x.max(origin_end.x);
                let min_y = origin_start.y.min(origin_end.y);
                let max_y = origin_start.y.max(origin_end.y);
                let dx = (pt.x - grab.x)
                    .clamp(clamp_bounds.x - min_x, (clamp_bounds.right() - 1) - max_x);
                let dy = (pt.y - grab.y)
                    .clamp(clamp_bounds.y - min_y, (clamp_bounds.bottom() - 1) - max_y);
                let next_start = PhysicalPoint::new(origin_start.x + dx, origin_start.y + dy);
                let next_end = PhysicalPoint::new(origin_end.x + dx, origin_end.y + dy);
                let next_ctrl = origin_control.map(|c| PhysicalPoint::new(c.x + dx, c.y + dy));
                self.canvas
                    .update_active_arrow(next_start, next_end, next_ctrl);
            }
            DragMode::MovingArrowEndpoint {
                is_end,
                origin_start,
                origin_end,
                origin_control,
            } => {
                let clamp_bounds = self.pin_image_bounds.or(self.selection).unwrap_or(bounds);
                let mut target = PhysicalPoint::new(
                    pt.x.clamp(clamp_bounds.x, clamp_bounds.right() - 1),
                    pt.y.clamp(clamp_bounds.y, clamp_bounds.bottom() - 1),
                );
                let fixed = if is_end { origin_start } else { origin_end };
                if self.shift_down {
                    let snapped = crate::canvas::snap_45_degrees(fixed, target);
                    target = PhysicalPoint::new(
                        snapped.x.clamp(clamp_bounds.x, clamp_bounds.right() - 1),
                        snapped.y.clamp(clamp_bounds.y, clamp_bounds.bottom() - 1),
                    );
                }
                let (next_start, next_end, dx, dy) = if is_end {
                    (
                        origin_start,
                        target,
                        target.x - origin_end.x,
                        target.y - origin_end.y,
                    )
                } else {
                    (
                        target,
                        origin_end,
                        target.x - origin_start.x,
                        target.y - origin_start.y,
                    )
                };
                let next_ctrl =
                    origin_control.map(|c| PhysicalPoint::new(c.x + dx / 2, c.y + dy / 2));
                self.canvas
                    .update_active_arrow(next_start, next_end, next_ctrl);
            }
            DragMode::BendingArrow => {
                if let Some((start, end, _)) = self.canvas.active_arrow() {
                    let clamp_bounds = self.pin_image_bounds.or(self.selection).unwrap_or(bounds);
                    let target = PhysicalPoint::new(
                        pt.x.clamp(clamp_bounds.x, clamp_bounds.right() - 1),
                        pt.y.clamp(clamp_bounds.y, clamp_bounds.bottom() - 1),
                    );
                    let next_ctrl = crate::canvas::quad_control_from_midpoint(start, target, end);
                    self.canvas.update_active_arrow(start, end, next_ctrl);
                }
            }
            DragMode::MovingPolylineVertex { index } => {
                let clamp = self.selection.unwrap_or(bounds);
                let mut target = PhysicalPoint::new(
                    pt.x.clamp(clamp.x, clamp.right() - 1),
                    pt.y.clamp(clamp.y, clamp.bottom() - 1),
                );
                if self.shift_down {
                    if let Some(pts) = self.canvas.active_polyline() {
                        let neighbor = if index > 0 {
                            pts.get(index - 1).copied()
                        } else {
                            pts.get(1).copied()
                        };
                        if let Some(anchor) = neighbor {
                            let snapped = crate::canvas::snap_45_degrees(anchor, target);
                            target = PhysicalPoint::new(
                                snapped.x.clamp(clamp.x, clamp.right() - 1),
                                snapped.y.clamp(clamp.y, clamp.bottom() - 1),
                            );
                        }
                    }
                }
                self.canvas.update_active_polyline_vertex(index, target);
            }
            DragMode::BendingPolylineSegment { seg_index } => {
                if let Some(pts) = self.canvas.active_polyline() {
                    if let (Some(&a), Some(&b)) = (pts.get(seg_index), pts.get(seg_index + 1)) {
                        let clamp_bounds =
                            self.pin_image_bounds.or(self.selection).unwrap_or(bounds);
                        let target = PhysicalPoint::new(
                            pt.x.clamp(clamp_bounds.x, clamp_bounds.right() - 1),
                            pt.y.clamp(clamp_bounds.y, clamp_bounds.bottom() - 1),
                        );
                        let next_ctrl = crate::canvas::quad_control_from_midpoint(a, target, b);
                        self.canvas
                            .update_active_polyline_curve(seg_index, next_ctrl);
                    }
                }
            }
            DragMode::MovingPolyline { grab } => {
                let clamp_bounds = self.pin_image_bounds.or(self.selection).unwrap_or(bounds);
                self.canvas.translate_active_polyline(
                    &self.polyline_drag_origin,
                    &self.polyline_drag_controls,
                    pt.x - grab.x,
                    pt.y - grab.y,
                    clamp_bounds,
                );
            }
            DragMode::MovingLabel {
                index,
                origin_dot,
                grab,
            } => {
                let clamp_bounds = self.pin_image_bounds.or(self.selection).unwrap_or(bounds);
                self.canvas.move_label(
                    index,
                    PhysicalPoint::new(origin_dot.x + pt.x - grab.x, origin_dot.y + pt.y - grab.y),
                    clamp_bounds,
                );
            }
            DragMode::MovingWatermark {
                origin_offset,
                grab,
            } => {
                self.canvas
                    .shift_watermark_offset(origin_offset, pt.x - grab.x, pt.y - grab.y);
            }
            DragMode::AdjustingCornerRadius => {
                if let Some((ShapeKind::Rect, rect, _)) = self.canvas.active_shape() {
                    let max_r = (rect.width.min(rect.height) / 2).min(200) as i32;
                    let new_r = (rect.right() - pt.x).clamp(0, max_r) as u32;
                    self.canvas.set_corner_radius(new_r);
                }
            }
            DragMode::Sliding(target) => {
                self.update_slider_from_x(target, pt.x);
            }
            DragMode::MovingColorPicker { origin, grab } => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.move_to(
                        PhysicalPoint::new(origin.x + pt.x - grab.x, origin.y + pt.y - grab.y),
                        bounds,
                    );
                }
            }
            DragMode::ColorPickerSv => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.update_sv_from_point(pt);
                }
                self.sync_color_picker_preview();
            }
            DragMode::ColorPickerHue => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.update_hue_from_x(pt.x);
                }
                self.sync_color_picker_preview();
            }
            DragMode::ColorPickerAlpha => {
                if let Some(picker) = self.color_picker.as_mut() {
                    picker.update_alpha_from_x(pt.x);
                }
                self.sync_color_picker_preview();
            }
        }
    }

    pub fn on_left_up(&mut self, pt: PhysicalPoint) {
        let drag = self.drag;
        self.on_mouse_move(pt);
        self.drag = DragMode::Idle;

        if matches!(
            drag,
            DragMode::Sliding(_)
                | DragMode::MovingShape { .. }
                | DragMode::ResizingShape { .. }
                | DragMode::MovingMosaicRect { .. }
                | DragMode::ResizingMosaicRect { .. }
                | DragMode::MovingArrow { .. }
                | DragMode::MovingArrowEndpoint { .. }
                | DragMode::BendingArrow
                | DragMode::MovingPolylineVertex { .. }
                | DragMode::BendingPolylineSegment { .. }
                | DragMode::MovingPolyline { .. }
                | DragMode::MovingLabel { .. }
                | DragMode::MovingWatermark { .. }
                | DragMode::AdjustingCornerRadius
                | DragMode::MovingColorPicker { .. }
                | DragMode::ColorPickerSv
                | DragMode::ColorPickerHue
                | DragMode::ColorPickerAlpha
        ) {
            return;
        }
        if matches!(drag, DragMode::Drawing { .. }) {
            if matches!(
                self.canvas.active_tool,
                Some(ToolKind::Line | ToolKind::Polyline)
            ) {
                let clamp = self.selection.unwrap_or_else(|| self.desktop_bounds());
                let clamped = PhysicalPoint::new(
                    pt.x.clamp(clamp.x, clamp.right() - 1),
                    pt.y.clamp(clamp.y, clamp.bottom() - 1),
                );
                self.canvas.release_polyline_drag(clamped, self.shift_down);
            } else {
                self.canvas.finish_draw();
            }
            return;
        }

        if let DragMode::Creating {
            anchor,
            snap_candidate,
        } = drag
        {
            if (pt.x - anchor.x).abs() < 3 && (pt.y - anchor.y).abs() < 3 {
                if let Some(snapped) = snap_candidate {
                    let snapped = match self.effective_selection_ratio() {
                        Some(ratio) => constrain_to_ratio(
                            PhysicalPoint::new(snapped.x, snapped.y),
                            PhysicalPoint::new(snapped.right(), snapped.bottom()),
                            Some(ratio),
                            self.desktop_bounds(),
                        ),
                        None => snapped,
                    };
                    self.selection = Some(snapped);
                    self.hovered_snap = None;
                    self.hovered_action = self.hit_toolbar(pt);
                    return;
                }
            }
            if let Some(shape_rect) = self.canvas.select_shape_at(pt) {
                self.drag = DragMode::MovingShape {
                    origin: shape_rect,
                    grab: pt,
                };
                return;
            }
        }
        if self.canvas.active_tool == Some(ToolKind::Arrow) {
            if let Some((start, end, control)) = self.canvas.active_arrow() {
                if let Some(hit) = self.hit_active_arrow(pt) {
                    match hit {
                        ArrowHit::Start => {
                            self.drag = DragMode::MovingArrowEndpoint {
                                is_end: false,
                                origin_start: start,
                                origin_end: end,
                                origin_control: control,
                            };
                        }
                        ArrowHit::End => {
                            self.drag = DragMode::MovingArrowEndpoint {
                                is_end: true,
                                origin_start: start,
                                origin_end: end,
                                origin_control: control,
                            };
                        }
                        ArrowHit::CurveControl => {
                            self.drag = DragMode::BendingArrow;
                        }
                        ArrowHit::Shaft => {
                            self.drag = DragMode::MovingArrow {
                                origin_start: start,
                                origin_end: end,
                                origin_control: control,
                                grab: pt,
                            };
                        }
                    }
                    return;
                }
            }
            if let Some((start, end, control)) = self.canvas.select_arrow_at(pt) {
                self.drag = DragMode::MovingArrow {
                    origin_start: start,
                    origin_end: end,
                    origin_control: control,
                    grab: pt,
                };
                return;
            }
        }

        if let Some(sel) = self.selection.filter(|_| self.pin_image_bounds.is_none()) {
            if sel.width < MIN_SELECTION_PX || sel.height < MIN_SELECTION_PX {
                self.selection = None;
                self.hovered_snap = self.find_snap_rect(pt);
            }
        }
    }

    // 激活标注工具时右键先结束折线/文字或退出工具；已有选区时清空选区；无选区时直接取消本次截图。
    pub fn on_right_click(&mut self) -> Option<CaptureOutcome> {
        if let Some(picker) = self.color_picker.as_mut() {
            if picker.eyedropper_active {
                picker.eyedropper_active = false;
                return None;
            }
            if picker.format_menu_open {
                picker.format_menu_open = false;
                return None;
            }
            self.cancel_color_picker();
            return None;
        }
        if self.size_editor.is_some() {
            self.cancel_size_editor();
            return None;
        }
        if self.presets_panel_open {
            self.close_presets_panel();
            return None;
        }
        if self.toolbar_menu != ToolbarMenu::None {
            self.toolbar_menu = ToolbarMenu::None;
            return None;
        }
        if self.style_popover != StylePopover::None {
            self.style_popover = StylePopover::None;
            return None;
        }
        if self.canvas.is_editing_text() {
            self.canvas.commit_text();
            return None;
        }
        if self.canvas.is_drawing_polyline() {
            self.canvas.commit_polyline();
            self.drag = DragMode::Idle;
            return None;
        }
        if self.canvas.active_tool.is_some() {
            self.canvas.active_tool = None;
            self.canvas.draft = None;
            self.drag = DragMode::Idle;
            None
        } else if self.pin_image_bounds.is_some() {
            Some(CaptureOutcome::Cancelled)
        } else if self.selection.is_some() {
            self.selection = None;
            self.clear_qr();
            self.canvas.clear();
            self.drag = DragMode::Idle;
            self.hovered_action = None;
            self.hovered_snap = self.find_snap_rect(self.cursor);
            None
        } else {
            Some(CaptureOutcome::Cancelled)
        }
    }

    pub fn on_double_click(&mut self, pt: PhysicalPoint) -> Option<CaptureOutcome> {
        if self.canvas.is_drawing_polyline() {
            self.canvas.commit_polyline();
            self.drag = DragMode::Idle;
            return None;
        }
        if self.canvas.active_tool == Some(ToolKind::Label) {
            let scale = self.scale_at(pt);
            self.canvas.label_scale = scale;
            if self.canvas.begin_label_edit_at(pt, scale) {
                self.drag = DragMode::Idle;
                return None;
            }
        }
        if self.canvas.active_tool.is_some() {
            return None;
        }
        let sel = self.selection?;
        if !sel.contains(pt) {
            return None;
        }
        let rect = self.pin_image_bounds.unwrap_or(sel);
        match self.double_click_action {
            CaptureDoubleClickAction::Copy => Some(CaptureOutcome::CopyImage(rect)),
            CaptureDoubleClickAction::Save => Some(CaptureOutcome::SaveImage(rect)),
            CaptureDoubleClickAction::Pin => Some(CaptureOutcome::PinImage(rect)),
            CaptureDoubleClickAction::Ocr => Some(CaptureOutcome::ExtractTextImage(rect)),
            CaptureDoubleClickAction::Cancel => Some(CaptureOutcome::Cancelled),
            CaptureDoubleClickAction::None => None,
        }
    }

    /// 截图态中键动作：按配置映射为复制/保存/贴图/OCR/取消；默认无动作。
    pub fn on_middle_click(&mut self, _pt: PhysicalPoint) -> Option<CaptureOutcome> {
        match self.middle_click_action {
            CaptureMiddleClickAction::None => None,
            CaptureMiddleClickAction::Pin => self.confirm_pin(),
            CaptureMiddleClickAction::Copy => self.confirm_copy(),
            CaptureMiddleClickAction::Save => self.confirm_save(),
            CaptureMiddleClickAction::Ocr => self.confirm_extract_text(),
            CaptureMiddleClickAction::Cancel => Some(CaptureOutcome::Cancelled),
        }
    }

    pub fn nudge(&mut self, dx: i32, dy: i32) {
        if self.pin_image_bounds.is_some() {
            return;
        }
        if let Some(sel) = self.selection {
            self.clear_qr();
            self.selection = Some(sel.translated(dx, dy).clamp_within(&self.desktop_bounds()));
        }
    }

    pub fn resize_by(&mut self, dw: i32, dh: i32) {
        if self.pin_image_bounds.is_some() {
            return;
        }
        let Some(sel) = self.selection else {
            return;
        };
        let bounds = self.desktop_bounds();
        let max_w = (bounds.right() - sel.x).max(MIN_SELECTION_PX as i32);
        let max_h = (bounds.bottom() - sel.y).max(MIN_SELECTION_PX as i32);
        let new_w = (sel.width as i32 + dw).clamp(MIN_SELECTION_PX as i32, max_w) as u32;
        let new_h = (sel.height as i32 + dh).clamp(MIN_SELECTION_PX as i32, max_h) as u32;
        self.clear_qr();
        self.selection = Some(PhysicalRect::new(sel.x, sel.y, new_w, new_h));
    }

    pub fn select_all(&mut self) {
        if self.pin_image_bounds.is_some() {
            return;
        }
        self.close_presets_panel();
        self.clear_qr();
        self.selection = Some(self.desktop_bounds());
        self.drag = DragMode::Idle;
    }

    fn target_rect_or_desktop(&self) -> PhysicalRect {
        self.pin_image_bounds
            .or(self.selection)
            .or(self.hovered_snap)
            .unwrap_or_else(|| self.desktop_bounds())
    }

    pub fn confirm_copy(&self) -> Option<CaptureOutcome> {
        let rect = self.target_rect_or_desktop();
        (!rect.is_empty()).then_some(CaptureOutcome::CopyImage(rect))
    }

    pub fn confirm_save(&self) -> Option<CaptureOutcome> {
        let rect = self.target_rect_or_desktop();
        (!rect.is_empty()).then_some(CaptureOutcome::SaveImage(rect))
    }

    /// 把当前选区（含标注、按选区裁剪）交给图片编辑器继续处理，复用保存/复制的合成与收尾路径。
    pub fn confirm_edit_image(&self) -> Option<CaptureOutcome> {
        let rect = self.target_rect_or_desktop();
        (!rect.is_empty()).then_some(CaptureOutcome::EditImage(rect))
    }

    pub fn confirm_pin(&self) -> Option<CaptureOutcome> {
        let rect = self.target_rect_or_desktop();
        (!rect.is_empty()).then_some(CaptureOutcome::PinImage(rect))
    }

    pub fn confirm_extract_text(&self) -> Option<CaptureOutcome> {
        let rect = self.target_rect_or_desktop();
        (!rect.is_empty()).then_some(CaptureOutcome::ExtractTextImage(rect))
    }

    pub fn confirm_translate(&self) -> Option<CaptureOutcome> {
        let rect = self.target_rect_or_desktop();
        (!rect.is_empty())
            .then(|| CaptureOutcome::TranslateImage(rect, self.translate_target_lang.clone()))
    }

    pub fn confirm_long_screenshot(&self) -> Option<CaptureOutcome> {
        if self.pin_image_bounds.is_some() {
            return None;
        }
        let rect = self.target_rect_or_desktop();
        (!rect.is_empty()).then_some(CaptureOutcome::LongScreenshot(rect))
    }

    pub fn confirm_record_screen(&self) -> Option<CaptureOutcome> {
        if self.pin_image_bounds.is_some() {
            return None;
        }
        let rect = self.target_rect_or_desktop();
        (!rect.is_empty()).then_some(CaptureOutcome::RecordScreen(rect))
    }

    pub fn confirm_copy_color(&self) -> Option<CaptureOutcome> {
        self.formatted_color().map(CaptureOutcome::CopyColor)
    }
}

fn resize_rect(origin: PhysicalRect, handle: ResizeHandle, pt: PhysicalPoint) -> PhysicalRect {
    let mut left = origin.x;
    let mut top = origin.y;
    let mut right = origin.right();
    let mut bottom = origin.bottom();

    match handle {
        ResizeHandle::TopLeft => {
            left = pt.x;
            top = pt.y;
        }
        ResizeHandle::Top => top = pt.y,
        ResizeHandle::TopRight => {
            right = pt.x;
            top = pt.y;
        }
        ResizeHandle::Right => right = pt.x,
        ResizeHandle::BottomRight => {
            right = pt.x;
            bottom = pt.y;
        }
        ResizeHandle::Bottom => bottom = pt.y,
        ResizeHandle::BottomLeft => {
            left = pt.x;
            bottom = pt.y;
        }
        ResizeHandle::Left => left = pt.x,
    }

    PhysicalRect::from_points(
        PhysicalPoint::new(left, top),
        PhysicalPoint::new(right, bottom),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Annotation;

    fn test_session() -> CaptureSession {
        let bounds = PhysicalRect::new(0, 0, 1920, 1080);
        let frame = CapturedFrame::new(bounds, vec![0x80; 1920 * 1080 * 4]).unwrap();
        let monitor = MonitorInfo {
            id: 0,
            name: "DISPLAY1".into(),
            bounds,
            dpi: 96,
            is_primary: true,
        };
        CaptureSession::new(
            frame,
            vec![monitor],
            vec![SnapRegion {
                bounds: PhysicalRect::new(200, 200, 600, 400),
                elements: vec![
                    PhysicalRect::new(200, 200, 180, 400),
                    PhysicalRect::new(380, 200, 420, 400),
                ],
            }],
            PhysicalPoint::new(100, 100),
        )
    }

    #[test]
    fn capture_action_keys_roundtrip_and_fallback_to_defaults() {
        for action in [
            CaptureDoubleClickAction::Copy,
            CaptureDoubleClickAction::Save,
            CaptureDoubleClickAction::Pin,
            CaptureDoubleClickAction::Ocr,
            CaptureDoubleClickAction::Cancel,
            CaptureDoubleClickAction::None,
        ] {
            assert_eq!(CaptureDoubleClickAction::from_key(action.as_key()), action);
        }
        assert_eq!(
            CaptureDoubleClickAction::from_key("unknown"),
            CaptureDoubleClickAction::Copy
        );
        for action in [
            CaptureMiddleClickAction::None,
            CaptureMiddleClickAction::Pin,
            CaptureMiddleClickAction::Copy,
            CaptureMiddleClickAction::Save,
            CaptureMiddleClickAction::Ocr,
            CaptureMiddleClickAction::Cancel,
        ] {
            assert_eq!(CaptureMiddleClickAction::from_key(action.as_key()), action);
        }
        assert_eq!(
            CaptureMiddleClickAction::from_key("unknown"),
            CaptureMiddleClickAction::None
        );
    }

    #[test]
    fn double_click_and_middle_click_respect_configured_actions() {
        let mut s = test_session();
        let sel = PhysicalRect::new(300, 300, 200, 150);
        s.selection = Some(sel);
        let inside = PhysicalPoint::new(350, 350);
        assert_eq!(
            s.on_double_click(inside),
            Some(CaptureOutcome::CopyImage(sel))
        );

        s.double_click_action = CaptureDoubleClickAction::Pin;
        assert_eq!(
            s.on_double_click(inside),
            Some(CaptureOutcome::PinImage(sel))
        );
        s.double_click_action = CaptureDoubleClickAction::Save;
        assert_eq!(
            s.on_double_click(inside),
            Some(CaptureOutcome::SaveImage(sel))
        );
        s.double_click_action = CaptureDoubleClickAction::Ocr;
        assert_eq!(
            s.on_double_click(inside),
            Some(CaptureOutcome::ExtractTextImage(sel))
        );
        s.double_click_action = CaptureDoubleClickAction::Cancel;
        assert_eq!(s.on_double_click(inside), Some(CaptureOutcome::Cancelled));
        s.double_click_action = CaptureDoubleClickAction::None;
        assert_eq!(s.on_double_click(inside), None);
        // 点击选区外仍不触发双击动作。
        assert_eq!(s.on_double_click(PhysicalPoint::new(10, 10)), None);

        s.middle_click_action = CaptureMiddleClickAction::None;
        assert_eq!(s.on_middle_click(inside), None);
        s.middle_click_action = CaptureMiddleClickAction::Copy;
        assert_eq!(
            s.on_middle_click(inside),
            Some(CaptureOutcome::CopyImage(sel))
        );
        s.middle_click_action = CaptureMiddleClickAction::Save;
        assert_eq!(
            s.on_middle_click(inside),
            Some(CaptureOutcome::SaveImage(sel))
        );
        s.middle_click_action = CaptureMiddleClickAction::Pin;
        assert_eq!(
            s.on_middle_click(inside),
            Some(CaptureOutcome::PinImage(sel))
        );
        s.middle_click_action = CaptureMiddleClickAction::Ocr;
        assert_eq!(
            s.on_middle_click(inside),
            Some(CaptureOutcome::ExtractTextImage(sel))
        );
        s.middle_click_action = CaptureMiddleClickAction::Cancel;
        assert_eq!(s.on_middle_click(inside), Some(CaptureOutcome::Cancelled));
    }

    fn test_session_on(bounds: PhysicalRect, dpi: u32) -> CaptureSession {
        let frame = CapturedFrame::new(
            bounds,
            vec![0x80; bounds.width as usize * bounds.height as usize * 4],
        )
        .unwrap();
        let monitor = MonitorInfo {
            id: 0,
            name: "DISPLAY1".into(),
            bounds,
            dpi,
            is_primary: true,
        };
        CaptureSession::new(
            frame,
            vec![monitor],
            Vec::new(),
            PhysicalPoint::new(bounds.x + 1, bounds.y + 1),
        )
    }

    fn mosaic_canvas(rect: PhysicalRect, strength: u32) -> AnnotationCanvas {
        let mut canvas = AnnotationCanvas::default();
        canvas.items.push(Annotation::Mosaic {
            mode: StrokeMode::Rect,
            rect,
            points: Vec::new(),
            brush_radius: 12.0,
            effect: MosaicEffect::Pixelate,
            strength,
        });
        canvas
    }

    #[test]
    fn click_snaps_smallest_ui_element() {
        let mut s = test_session();
        s.on_mouse_move(PhysicalPoint::new(250, 300));
        assert_eq!(s.hovered_snap, Some(PhysicalRect::new(200, 200, 180, 400)));

        s.on_mouse_move(PhysicalPoint::new(500, 300));
        assert_eq!(s.hovered_snap, Some(PhysicalRect::new(380, 200, 420, 400)));

        s.on_left_down(PhysicalPoint::new(500, 300));
        s.on_left_up(PhysicalPoint::new(500, 300));
        assert_eq!(s.selection, Some(PhysicalRect::new(380, 200, 420, 400)));
        assert_eq!(s.hovered_snap, None);
    }

    #[test]
    fn create_move_and_resize_selection() {
        let mut s = test_session();

        s.on_left_down(PhysicalPoint::new(100, 100));
        s.on_mouse_move(PhysicalPoint::new(300, 250));
        s.on_left_up(PhysicalPoint::new(300, 250));
        assert_eq!(s.selection, Some(PhysicalRect::new(100, 100, 200, 150)));

        s.on_left_down(PhysicalPoint::new(150, 150));
        s.on_mouse_move(PhysicalPoint::new(200, 170));
        s.on_left_up(PhysicalPoint::new(200, 170));
        assert_eq!(s.selection, Some(PhysicalRect::new(150, 120, 200, 150)));

        s.on_left_down(PhysicalPoint::new(350, 270));
        s.on_mouse_move(PhysicalPoint::new(400, 300));
        s.on_left_up(PhysicalPoint::new(400, 300));
        assert_eq!(s.selection, Some(PhysicalRect::new(150, 120, 250, 180)));
    }

    #[test]
    fn right_click_clears_first_then_cancels() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(10, 10, 100, 100));

        assert_eq!(s.on_right_click(), None);
        assert_eq!(s.selection, None);
        assert_eq!(s.on_right_click(), Some(CaptureOutcome::Cancelled));
    }

    #[test]
    fn wheel_cycles_snap_hierarchy_and_tab_toggles_window_mode() {
        let mut s = test_session();
        s.on_mouse_move(PhysicalPoint::new(250, 300));
        // 默认先吸附最小子元素
        assert_eq!(s.hovered_snap, Some(PhysicalRect::new(200, 200, 180, 400)));

        // 向上滚动切换到上层整窗
        assert!(s.cycle_snap_level(1));
        assert_eq!(s.hovered_snap, Some(PhysicalRect::new(200, 200, 600, 400)));

        // 向下滚动回到子元素
        assert!(s.cycle_snap_level(-1));
        assert_eq!(s.hovered_snap, Some(PhysicalRect::new(200, 200, 180, 400)));

        // Tab 切换仅窗口检测模式
        assert!(s.toggle_snap_mode());
        assert!(s.snap_window_only);
        assert_eq!(s.hovered_snap, Some(PhysicalRect::new(200, 200, 600, 400)));
    }

    #[test]
    fn drag_on_canvas_corner_handle_and_wheel_adjust_radius() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 800, 600));
        s.canvas.toggle_tool(ToolKind::Shape);

        // 画一个 300x160 矩形
        s.on_left_down(PhysicalPoint::new(200, 200));
        s.on_mouse_move(PhysicalPoint::new(500, 360));
        s.on_left_up(PhysicalPoint::new(500, 360));

        let handle = s.active_shape_corner_handle().expect("corner handle");
        assert_eq!(s.hit_active_shape(handle), Some(ShapeHit::CornerRadius));

        // 拖拽圆角控点向左 60px，应同步更新矩形圆角
        s.on_left_down(handle);
        assert_eq!(s.drag, DragMode::AdjustingCornerRadius);
        s.on_mouse_move(PhysicalPoint::new(500 - 60, handle.y));
        s.on_left_up(PhysicalPoint::new(500 - 60, handle.y));
        assert_eq!(s.canvas.shape_corner_radius, 60);

        // 悬停圆角按钮时滚轮应调整圆角而非线宽
        s.hovered_style = Some(StyleWidget::CornerRadiusBtn);
        assert!(s.handle_wheel(1));
        assert!(s.canvas.shape_corner_radius > 60);
    }

    #[test]
    fn restore_and_repeat_last_selection_clamps_to_desktop() {
        let mut s = test_session();
        assert_eq!(s.restore_last_selection(), None);

        // 超出屏幕右边界的历史选区应自动裁剪到桌面范围内
        s.apply_preferences(true, false, Some(PhysicalRect::new(1700, 100, 400, 300)));
        let restored = s.restore_last_selection().unwrap();
        assert_eq!(restored, PhysicalRect::new(1700, 100, 220, 300));
        assert_eq!(s.selection, Some(restored));
        assert_eq!(s.hovered_snap, None);

        assert_eq!(
            s.repeat_last_selection(),
            Some(CaptureOutcome::CopyImage(restored))
        );
    }

    #[test]
    fn pixpin_polyline_dropdown_draw_edit_and_commit() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 800, 600));

        // 1. 点击箭头槽位右侧下拉三角展开菜单，并选择「折线」
        let bar = s.toolbar_layout().expect("toolbar");
        let chev_center = PhysicalPoint::new(
            bar.arrow_chevron_rect.x + bar.arrow_chevron_rect.width as i32 / 2,
            bar.arrow_chevron_rect.y + bar.arrow_chevron_rect.height as i32 / 2,
        );
        assert_eq!(
            s.hit_toolbar(chev_center),
            Some(ToolbarAction::ToggleArrowMenu)
        );
        let _ = s.trigger_toolbar(ToolbarAction::ToggleArrowMenu);
        assert_eq!(s.toolbar_menu, ToolbarMenu::ArrowGroup);

        let menu = s.toolbar_menu_layout().expect("dropdown menu");
        assert_eq!(menu.items.len(), 3);
        assert_eq!(menu.items[1].0, ToolbarMenuItem::Tool(ToolKind::Line));
        let poly_rect = menu.items[2].3;
        let poly_pt = PhysicalPoint::new(
            poly_rect.x + poly_rect.width as i32 / 2,
            poly_rect.y + poly_rect.height as i32 / 2,
        );
        assert_eq!(
            s.hit_toolbar(poly_pt),
            Some(ToolbarAction::SelectArrowGroupTool(ToolKind::Polyline))
        );
        let _ = s.trigger_toolbar(ToolbarAction::SelectArrowGroupTool(ToolKind::Polyline));
        assert_eq!(s.toolbar_menu, ToolbarMenu::None);
        assert_eq!(s.arrow_group_tool, ToolKind::Polyline);
        assert_eq!(s.canvas.active_tool, Some(ToolKind::Polyline));

        // 2. 连续点击 3 个顶点画折线（含 Shift 45° 吸附与双击提交）
        for pt in [
            PhysicalPoint::new(200, 200),
            PhysicalPoint::new(360, 280),
            PhysicalPoint::new(500, 210),
        ] {
            s.on_left_down(pt);
            s.on_left_up(pt);
        }
        assert!(s.canvas.is_drawing_polyline());
        assert_eq!(s.canvas.polyline_draft.as_ref().unwrap().points.len(), 3);

        // 撤回最后一个折点再补一个正交吸附点
        assert!(s.canvas.pop_polyline_vertex());
        assert_eq!(s.canvas.polyline_draft.as_ref().unwrap().points.len(), 2);
        s.shift_down = true;
        s.on_left_down(PhysicalPoint::new(480, 290));
        s.on_left_up(PhysicalPoint::new(480, 290));
        s.shift_down = false;

        // 双击提交折线，不触发复制截图
        assert_eq!(s.on_double_click(PhysicalPoint::new(480, 280)), None);
        assert!(!s.canvas.is_drawing_polyline());
        let active = s.canvas.active_polyline().expect("committed polyline");
        assert_eq!(active.len(), 3);
        assert_eq!(active[2].y, 280); // Shift 水平吸附

        // 3. 拖拽第 2 个顶点微调位置，并支持滚轮调整粗细
        let v1 = active[1];
        assert_eq!(s.hit_active_polyline(v1), Some(PolylineHit::Vertex(1)));
        s.on_left_down(v1);
        s.on_mouse_move(PhysicalPoint::new(390, 320));
        s.on_left_up(PhysicalPoint::new(390, 320));
        assert_eq!(
            s.canvas.active_polyline().unwrap()[1],
            PhysicalPoint::new(390, 320)
        );
        assert!(s.handle_wheel(1));

        // 4. 按压并直接拖动一段后松开：直接提交为单段折线，不再停留在连续折线模式
        s.on_left_down(PhysicalPoint::new(220, 420));
        s.on_mouse_move(PhysicalPoint::new(420, 460));
        s.on_left_up(PhysicalPoint::new(420, 460));
        assert!(!s.canvas.is_drawing_polyline());
        let dragged = s.canvas.active_polyline().expect("dragged single segment");
        assert_eq!(dragged.len(), 2);
        assert_eq!(dragged[0], PhysicalPoint::new(220, 420));
        assert_eq!(dragged[1], PhysicalPoint::new(420, 460));

        // 5. 点击模式继续连续折线，右键结束并退出连续折线态
        s.on_left_down(PhysicalPoint::new(240, 500));
        s.on_left_up(PhysicalPoint::new(240, 500));
        assert!(s.canvas.is_drawing_polyline());
        s.on_left_down(PhysicalPoint::new(340, 520));
        s.on_left_up(PhysicalPoint::new(340, 520));
        assert!(s.canvas.is_drawing_polyline());
        assert_eq!(s.on_right_click(), None);
        assert!(!s.canvas.is_drawing_polyline());
        assert_eq!(s.canvas.active_tool, Some(ToolKind::Polyline));
    }

    #[test]
    fn pixpin_watermark_dropdown_edit_style_and_drag_offset() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 800, 600));

        // 1. 点击文本槽位右侧下拉三角展开菜单，并选择「水印」
        let bar = s.toolbar_layout().expect("toolbar");
        let chev_center = PhysicalPoint::new(
            bar.text_chevron_rect.x + bar.text_chevron_rect.width as i32 / 2,
            bar.text_chevron_rect.y + bar.text_chevron_rect.height as i32 / 2,
        );
        assert_eq!(
            s.hit_toolbar(chev_center),
            Some(ToolbarAction::ToggleTextMenu)
        );
        let _ = s.trigger_toolbar(ToolbarAction::ToggleTextMenu);
        assert_eq!(s.toolbar_menu, ToolbarMenu::TextGroup);

        let menu = s.toolbar_menu_layout().expect("text dropdown menu");
        let wm_rect = menu.items[1].3;
        let wm_pt = PhysicalPoint::new(
            wm_rect.x + wm_rect.width as i32 / 2,
            wm_rect.y + wm_rect.height as i32 / 2,
        );
        assert_eq!(
            s.hit_toolbar(wm_pt),
            Some(ToolbarAction::SelectTextGroupTool(ToolKind::Watermark))
        );
        let _ = s.trigger_toolbar(ToolbarAction::SelectTextGroupTool(ToolKind::Watermark));
        assert_eq!(s.toolbar_menu, ToolbarMenu::None);
        assert_eq!(s.text_group_tool, ToolKind::Watermark);
        assert_eq!(s.canvas.active_tool, Some(ToolKind::Watermark));
        assert!(s.canvas.has_renderables());

        // 2. 点击样式条文字框实时编辑水印文案、调整角度/不透明度/间距
        s.trigger_style_action(
            StyleAction::Widget(StyleWidget::WatermarkTextPill),
            PhysicalPoint::new(0, 0),
        );
        assert!(s.canvas.editing_watermark);
        assert!(s.canvas.push_text_char('!'));
        assert!(s.canvas.watermark_text.ends_with('!'));
        s.canvas.commit_text();
        assert!(!s.canvas.editing_watermark);

        s.trigger_style_action(
            StyleAction::Widget(StyleWidget::WatermarkAnglePill),
            PhysicalPoint::new(0, 0),
        );
        assert_eq!(s.canvas.watermark_angle, -45);

        s.hovered_style = Some(StyleWidget::WatermarkOpacityBtn);
        assert!(s.handle_wheel(1));
        assert!(s.canvas.watermark_opacity > 28);

        // 3. 在选区内拖拽平移水印平铺偏移，并验证可渲染到目标帧中
        s.on_left_down(PhysicalPoint::new(300, 300));
        s.on_mouse_move(PhysicalPoint::new(345, 325));
        s.on_left_up(PhysicalPoint::new(345, 325));
        assert_eq!(s.canvas.current_watermark_offset(), (45, 25));

        let mut frame = CapturedFrame::new(
            PhysicalRect::new(100, 100, 400, 300),
            vec![255u8; 400 * 300 * 4],
        )
        .unwrap();
        s.canvas.composite_onto_frame(&mut frame);
        let darkened = frame
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
            .count();
        assert!(
            darkened > 200,
            "watermark should render visible tiled pixels"
        );
    }

    #[test]
    fn pen_highlight_style_is_pen_only_and_preserves_exported_prefs() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 350));
        s.canvas.toggle_tool(ToolKind::Pen);
        let base_color = s.canvas.color;
        let base_thickness = s.canvas.thickness;
        let prefs_before = s.export_annotation_prefs();

        let highlight_pt = {
            let bar = s.style_bar_layout().expect("style bar for pen");
            let item = bar
                .items
                .iter()
                .find(|it| it.widget == StyleWidget::PenHighlight)
                .expect("pen highlight button");
            PhysicalPoint::new(
                item.rect.x + item.rect.width as i32 / 2,
                item.rect.y + item.rect.height as i32 / 2,
            )
        };
        s.trigger_style_action(StyleAction::Widget(StyleWidget::PenHighlight), highlight_pt);
        assert!(s.canvas.pen_highlight);
        assert_eq!(s.canvas.color, base_color);
        assert_eq!(s.canvas.thickness, base_thickness);
        assert_eq!(s.canvas.current_size_value(), 20);
        assert_eq!(s.export_annotation_prefs(), prefs_before);

        s.canvas.set_thickness_value(32.0);
        assert_eq!(s.canvas.current_size_value(), 32);
        assert_eq!(s.canvas.thickness, base_thickness);
        assert_eq!(s.export_annotation_prefs(), prefs_before);
        let thickness_pt = {
            let bar = s.style_bar_layout().expect("style bar for pen");
            let item = bar
                .items
                .iter()
                .find(|it| it.widget == StyleWidget::ThicknessBtn)
                .expect("thickness button");
            PhysicalPoint::new(
                item.rect.x + item.rect.width as i32 / 2,
                item.rect.y + item.rect.height as i32 / 2,
            )
        };
        s.trigger_style_action(StyleAction::Widget(StyleWidget::ThicknessBtn), thickness_pt);
        match s.popup_layout() {
            Some(PopupLayout::Slider { value, .. }) => assert_eq!(value, 32),
            _ => panic!("expected the main size slider"),
        }
        assert_eq!(s.export_annotation_prefs(), prefs_before);

        s.canvas.toggle_tool(ToolKind::Polyline);
        let bar = s.style_bar_layout().expect("style bar for polyline");
        assert!(!bar
            .items
            .iter()
            .any(|it| it.widget == StyleWidget::PenHighlight));
    }

    #[test]
    fn clicking_selected_swatch_opens_color_picker_cancel_confirm_and_eyedropper() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 350));
        s.canvas.toggle_tool(ToolKind::Pen);

        let bar = s.style_bar_layout().expect("style bar for pen");
        let swatch1_rect = bar
            .items
            .iter()
            .find(|it| it.widget == StyleWidget::ColorSwatch(1))
            .expect("swatch 1")
            .rect;
        let swatch1_pt = PhysicalPoint::new(
            swatch1_rect.x + swatch1_rect.width as i32 / 2,
            swatch1_rect.y + swatch1_rect.height as i32 / 2,
        );

        // 1. 首次点击未选中色块仅切换颜色，不弹出调色板
        let orig_swatch1 = s.canvas.palette[1];
        s.trigger_style_action(StyleAction::Widget(StyleWidget::ColorSwatch(1)), swatch1_pt);
        assert_eq!(s.canvas.color, orig_swatch1);
        assert!(s.color_picker.is_none());

        // 2. 再次点击已选中的色块，弹出调色板
        s.trigger_style_action(StyleAction::Widget(StyleWidget::ColorSwatch(1)), swatch1_pt);
        assert!(s.color_picker.is_some());
        assert_eq!(s.color_picker.as_ref().unwrap().target_swatch, Some(1));

        // 3. 在调色板修改颜色后点击取消，恢复原始颜色
        {
            let picker = s.color_picker.as_mut().unwrap();
            assert!(picker.paste_text("#112233"));
        }
        s.sync_color_picker_preview();
        assert_eq!(s.canvas.color, Rgba::new(0x11, 0x22, 0x33, 0xFF));
        let cancel_rect = s.color_picker.as_ref().unwrap().layout().cancel_rect;
        let cancel_pt = PhysicalPoint::new(
            cancel_rect.x + cancel_rect.width as i32 / 2,
            cancel_rect.y + cancel_rect.height as i32 / 2,
        );
        let _ = s.color_picker_left_down(cancel_pt);
        assert!(s.color_picker.is_none());
        assert_eq!(s.canvas.color, orig_swatch1);
        assert_eq!(s.canvas.palette[1], orig_swatch1);

        // 4. 再次打开，使用吸管从画布采样并确认，应更新当前颜色及对应快捷色块并支持持久化导出
        s.trigger_style_action(StyleAction::Widget(StyleWidget::ColorSwatch(1)), swatch1_pt);
        let eye_rect = s.color_picker.as_ref().unwrap().layout().eyedropper_rect;
        let eye_pt = PhysicalPoint::new(
            eye_rect.x + eye_rect.width as i32 / 2,
            eye_rect.y + eye_rect.height as i32 / 2,
        );
        let _ = s.color_picker_left_down(eye_pt);
        assert!(s.is_color_picker_eyedropper());
        assert!(s.show_magnifier());

        // 冻结快照中 (200, 200) 的颜色被吸管采样
        let expected_px = s
            .snapshot
            .pixel_at_global(PhysicalPoint::new(200, 200))
            .unwrap();
        let _ = s.color_picker_left_down(PhysicalPoint::new(200, 200));
        assert!(!s.is_color_picker_eyedropper());
        assert_eq!(
            s.canvas.color,
            Rgba::new(expected_px.r, expected_px.g, expected_px.b, 255)
        );

        // 调整透明度为 80% 并点击确认
        s.color_picker.as_mut().unwrap().set_alpha_percent(80);
        s.sync_color_picker_preview();
        let confirm_rect = s.color_picker.as_ref().unwrap().layout().confirm_rect;
        let confirm_pt = PhysicalPoint::new(
            confirm_rect.x + confirm_rect.width as i32 / 2,
            confirm_rect.y + confirm_rect.height as i32 / 2,
        );
        let _ = s.color_picker_left_down(confirm_pt);
        assert!(s.color_picker.is_none());
        let expected_final = Rgba::new(expected_px.r, expected_px.g, expected_px.b, 204);
        assert_eq!(s.canvas.color, expected_final);
        assert_eq!(s.canvas.palette[1], expected_final);

        // 验证导出偏好包含自定义色块
        let prefs = s.export_annotation_prefs();
        assert_eq!(prefs.palette[1], expected_final);
    }

    #[test]
    fn qr_toolbar_icon_and_popover_menu_interaction() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(120, 100, 420, 300));
        assert!(s.toolbar_layout().unwrap().qr_button.is_none());
        assert!(s.qr_menu_layout().is_none());

        s.set_qr_results(vec![
            QrDetection {
                text: "https://example.com/qr".into(),
                is_url: true,
            },
            QrDetection {
                text: "纯文本二维码".into(),
                is_url: false,
            },
        ]);

        let center = |r: PhysicalRect| {
            PhysicalPoint::new(r.x + r.width as i32 / 2, r.y + r.height as i32 / 2)
        };
        let toolbar = s.toolbar_layout().expect("toolbar layout");
        let qr_btn = toolbar
            .qr_button
            .expect("qr icon should appear inside toolbar");
        assert_eq!(s.hit_toolbar(center(qr_btn)), Some(ToolbarAction::QrCode));

        // 点击二维码图标弹出悬浮卡片菜单
        assert!(s.trigger_toolbar(ToolbarAction::QrCode).is_none());
        assert_eq!(s.toolbar_menu, ToolbarMenu::Qr);
        let menu = s.qr_menu_layout().expect("qr popover menu");
        assert!(menu.rect.intersect(&toolbar.bar_rect).is_none());
        assert!(menu.open_rect.is_some());
        assert!(menu.prev_rect.is_some());
        assert!(menu.next_rect.is_some());
        assert!(s.point_in_toolbar_menu(center(menu.preview_box)));

        assert_eq!(
            s.hit_toolbar(center(menu.copy_rect)),
            Some(ToolbarAction::QrCopy)
        );
        assert_eq!(
            s.hit_toolbar(center(menu.open_rect.unwrap())),
            Some(ToolbarAction::QrOpenUrl)
        );
        assert_eq!(
            s.hit_toolbar(center(menu.next_rect.unwrap())),
            Some(ToolbarAction::QrNext)
        );

        // 切换到纯文本结果后不再显示「打开链接」项并重置已复制状态
        s.qr_copied = true;
        assert!(s.trigger_toolbar(ToolbarAction::QrNext).is_none());
        assert_eq!(s.qr_index, 1);
        assert!(!s.qr_copied);
        let menu2 = s.qr_menu_layout().expect("qr popover menu after step");
        assert!(menu2.open_rect.is_none());

        // 移动选区时清空旧二维码结果并收起菜单、隐藏工具栏图标
        s.nudge(4, 0);
        assert!(s.qr_results.is_empty());
        assert_eq!(s.toolbar_menu, ToolbarMenu::None);
        assert!(s.toolbar_layout().unwrap().qr_button.is_none());
    }

    #[test]
    fn rect_mosaic_supports_drag_box_and_post_draw_reedit() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 360));
        s.canvas.select_tool(ToolKind::Mosaic);
        s.canvas.mosaic_mode = StrokeMode::Rect;

        // 绘制第一个框选马赛克
        s.on_left_down(PhysicalPoint::new(140, 140));
        s.on_mouse_move(PhysicalPoint::new(240, 220));
        assert!(matches!(
            s.canvas.draft,
            Some(crate::canvas::Annotation::Mosaic {
                mode: StrokeMode::Rect,
                ..
            })
        ));
        s.on_left_up(PhysicalPoint::new(240, 220));
        assert_eq!(
            s.canvas.active_mosaic_rect(),
            Some(PhysicalRect::new(140, 140, 100, 80))
        );

        // 拖拽移动该框选马赛克
        s.on_left_down(PhysicalPoint::new(180, 180));
        s.on_mouse_move(PhysicalPoint::new(210, 200));
        s.on_left_up(PhysicalPoint::new(210, 200));
        assert_eq!(
            s.canvas.active_mosaic_rect(),
            Some(PhysicalRect::new(170, 160, 100, 80))
        );

        // 绘制第二个框选马赛克后再点选第一个，应重新激活第一个
        s.on_left_down(PhysicalPoint::new(340, 260));
        s.on_mouse_move(PhysicalPoint::new(460, 340));
        s.on_left_up(PhysicalPoint::new(460, 340));
        assert_eq!(
            s.canvas.active_mosaic_rect(),
            Some(PhysicalRect::new(340, 260, 120, 80))
        );

        s.on_left_down(PhysicalPoint::new(200, 190));
        s.on_left_up(PhysicalPoint::new(200, 190));
        assert_eq!(
            s.canvas.active_mosaic_rect(),
            Some(PhysicalRect::new(170, 160, 100, 80))
        );

        // 拖拽右下角控点缩放第一个框选马赛克
        let br = ResizeHandle::BottomRight.position_on(s.canvas.active_mosaic_rect().unwrap());
        s.on_left_down(br);
        s.on_mouse_move(PhysicalPoint::new(br.x + 30, br.y + 20));
        s.on_left_up(PhysicalPoint::new(br.x + 30, br.y + 20));
        assert_eq!(
            s.canvas.active_mosaic_rect(),
            Some(PhysicalRect::new(170, 160, 130, 100))
        );
    }

    #[test]
    fn shapes_arrows_and_lines_support_post_draw_reedit_and_curve_bending() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(80, 80, 620, 420));

        // 1. 画两个形状后，再次点击第一个形状的边框可重新选中并缩放移动
        s.canvas.select_tool(ToolKind::Shape);
        s.on_left_down(PhysicalPoint::new(120, 120));
        s.on_mouse_move(PhysicalPoint::new(280, 240));
        s.on_left_up(PhysicalPoint::new(280, 240));
        assert_eq!(
            s.canvas.active_shape().map(|(_, r, _)| r),
            Some(PhysicalRect::new(120, 120, 160, 120))
        );

        s.on_left_down(PhysicalPoint::new(360, 260));
        s.on_mouse_move(PhysicalPoint::new(540, 380));
        s.on_left_up(PhysicalPoint::new(540, 380));
        assert_eq!(
            s.canvas.active_shape().map(|(_, r, _)| r),
            Some(PhysicalRect::new(360, 260, 180, 120))
        );

        // 点击第一个形状顶边 -> 重新选中并拖拽平移 (+20, +10)
        s.on_left_down(PhysicalPoint::new(200, 120));
        s.on_mouse_move(PhysicalPoint::new(220, 130));
        s.on_left_up(PhysicalPoint::new(220, 130));
        assert_eq!(
            s.canvas.active_shape().map(|(_, r, _)| r),
            Some(PhysicalRect::new(140, 130, 160, 120))
        );

        // 2. 画箭头后拖拽中点弯曲为二次贝塞尔曲线，并支持端点微调与二次点选
        s.canvas.select_tool(ToolKind::Arrow);
        s.on_left_down(PhysicalPoint::new(150, 320));
        s.on_mouse_move(PhysicalPoint::new(350, 320));
        s.on_left_up(PhysicalPoint::new(350, 320));
        let (st, ed, ctrl) = s.canvas.active_arrow().expect("arrow should be active");
        assert_eq!(
            (st, ed, ctrl),
            (
                PhysicalPoint::new(150, 320),
                PhysicalPoint::new(350, 320),
                None
            )
        );

        // 拖拽箭头中点 (250, 320) 向上弯曲至 (250, 260)
        s.on_left_down(PhysicalPoint::new(250, 320));
        s.on_mouse_move(PhysicalPoint::new(250, 260));
        s.on_left_up(PhysicalPoint::new(250, 260));
        let (st, ed, ctrl) = s.canvas.active_arrow().unwrap();
        assert!(ctrl.is_some());
        assert_eq!(
            crate::canvas::quad_bezier_midpoint(st, ctrl, ed),
            PhysicalPoint::new(250, 260)
        );

        // 再画第二条箭头，然后点击第一条弯曲箭头的拱顶重新选中它
        s.on_left_down(PhysicalPoint::new(400, 150));
        s.on_mouse_move(PhysicalPoint::new(560, 180));
        s.on_left_up(PhysicalPoint::new(560, 180));
        assert_eq!(
            s.canvas.active_arrow().unwrap().0,
            PhysicalPoint::new(400, 150)
        );

        s.on_left_down(PhysicalPoint::new(250, 260));
        s.on_left_up(PhysicalPoint::new(250, 260));
        assert_eq!(
            s.canvas.active_arrow().unwrap().0,
            PhysicalPoint::new(150, 320)
        );

        // 把中点拖回弦中点附近，应自动吸附恢复为直线
        s.on_left_down(PhysicalPoint::new(250, 260));
        s.on_mouse_move(PhysicalPoint::new(252, 319));
        s.on_left_up(PhysicalPoint::new(252, 319));
        assert_eq!(s.canvas.active_arrow().unwrap().2, None);

        // 3. 直线/折线同样支持拖拽中点变为平滑曲线并正确光栅化到拱顶像素
        s.canvas.select_tool(ToolKind::Polyline);
        s.canvas.set_color(Rgba::new(255, 0, 0, 255));
        s.on_left_down(PhysicalPoint::new(160, 420));
        s.on_mouse_move(PhysicalPoint::new(360, 420));
        s.on_left_up(PhysicalPoint::new(360, 420));
        let (_, ctrls) = s
            .canvas
            .active_polyline_with_controls()
            .expect("line active");
        assert_eq!(ctrls, &[None]);

        s.on_left_down(PhysicalPoint::new(260, 420));
        s.on_mouse_move(PhysicalPoint::new(260, 360));
        s.on_left_up(PhysicalPoint::new(260, 360));
        let (pts, ctrls) = s.canvas.active_polyline_with_controls().unwrap();
        assert_eq!(
            crate::canvas::quad_bezier_midpoint(pts[0], ctrls[0], pts[1]),
            PhysicalPoint::new(260, 360)
        );

        let mut frame = CapturedFrame::new(
            PhysicalRect::new(80, 80, 620, 420),
            vec![255u8; 620 * 420 * 4],
        )
        .unwrap();
        s.canvas.composite_onto_frame(&mut frame);
        let apex_px = frame.pixel_at_global(PhysicalPoint::new(260, 360)).unwrap();
        assert!(
            apex_px.r > 200 && apex_px.g < 120,
            "curved polyline apex should render red pixels, got {apex_px:?}"
        );
    }

    #[test]
    fn clicking_size_badge_opens_popover_and_updates_selection() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(160, 140, 320, 240));

        // 命中左上角尺寸徽标并打开编辑弹层
        let sel = s.selection.unwrap();
        let pill_local = crate::session::compute_region_pill_local_rect(
            sel,
            s.monitors[0].bounds,
            1.0,
            &s.region_label(sel),
        )
        .expect("pill rect");
        let badge_pt = PhysicalPoint::new(
            s.monitors[0].bounds.x + pill_local.x + pill_local.width as i32 / 2,
            s.monitors[0].bounds.y + pill_local.y + pill_local.height as i32 / 2,
        );
        let hit_badge = s.hit_size_badge(badge_pt).expect("should hit size badge");
        s.open_size_editor(hit_badge, crate::text::windows_text_engine());
        assert!(s.size_editor.is_some());
        assert!(!s.show_magnifier());

        // 编辑宽=500、高=280、X=200、Y=180 并点击「确定」
        {
            let ed = s.size_editor.as_mut().unwrap();
            for ch in ['5', '0', '0'] {
                assert!(ed.push_char(ch));
            }
            ed.cycle_focus(false);
            for ch in ['2', '8', '0'] {
                assert!(ed.push_char(ch));
            }
            ed.cycle_focus(false);
            for ch in ['2', '0', '0'] {
                assert!(ed.push_char(ch));
            }
            ed.cycle_focus(false);
            for ch in ['1', '8', '0'] {
                assert!(ed.push_char(ch));
            }
        }
        let confirm_rc = s.size_editor.as_ref().unwrap().layout().confirm_rect;
        let confirm_pt = PhysicalPoint::new(
            confirm_rc.x + confirm_rc.width as i32 / 2,
            confirm_rc.y + confirm_rc.height as i32 / 2,
        );
        assert_eq!(
            s.size_editor_left_down(confirm_pt),
            SizeEditorClickResult::Confirmed { changed: true }
        );
        assert!(s.size_editor.is_none());
        assert_eq!(s.selection, Some(PhysicalRect::new(200, 180, 500, 280)));

        // 再次打开后修改宽度并按 Esc 取消，应完整回滚至原始选区
        let badge2 = s
            .hit_size_badge(PhysicalPoint::new(210, 156))
            .expect("updated badge hit");
        s.open_size_editor(badge2, crate::text::windows_text_engine());
        assert!(s.size_editor.is_some());
        s.size_editor.as_mut().unwrap().step_focused(40);
        s.sync_size_editor_preview();
        assert_eq!(s.selection, Some(PhysicalRect::new(200, 180, 540, 280)));
        s.cancel_size_editor();
        assert!(s.size_editor.is_none());
        assert_eq!(s.selection, Some(PhysicalRect::new(200, 180, 500, 280)));

        // 未作修改时点击外部关闭，不视为变更
        s.open_size_editor(badge2, crate::text::windows_text_engine());
        assert_eq!(
            s.size_editor_left_down(PhysicalPoint::new(5, 5)),
            SizeEditorClickResult::Confirmed { changed: false }
        );
        assert!(s.size_editor.is_none());
        assert_eq!(s.selection, Some(PhysicalRect::new(200, 180, 500, 280)));
    }

    #[test]
    fn quick_copy_mode_hides_toolbar_and_finishes_on_region_selection() {
        let mut s = test_session();
        s.quick_copy_mode = true;

        // 拖拽框选一段区域
        s.on_left_down(PhysicalPoint::new(100, 120));
        s.on_mouse_move(PhysicalPoint::new(420, 360));
        s.on_left_up(PhysicalPoint::new(420, 360));

        // 直拷模式下绝不展示主工具栏、样式条与尺寸编辑徽标
        assert!(s.toolbar_layout().is_none());
        assert!(s.style_bar_layout().is_none());
        assert!(s.hit_size_badge(PhysicalPoint::new(110, 96)).is_none());
        assert_eq!(
            s.finish_quick_copy_if_ready(),
            Some(CaptureOutcome::CopyImage(PhysicalRect::new(
                100, 120, 320, 240
            )))
        );
    }

    #[test]
    fn aspect_ratio_constrains_creating_and_shift_locks_ratio() {
        let mut s = test_session();
        s.selection_aspect = AspectRatio::R16x9;

        s.on_left_down(PhysicalPoint::new(100, 100));
        s.on_mouse_move(PhysicalPoint::new(500, 300));
        s.on_left_up(PhysicalPoint::new(500, 300));
        assert_eq!(s.selection, Some(PhysicalRect::new(100, 100, 400, 225)));

        // Free 下按住 Shift 等价 1:1。
        let mut free = test_session();
        free.shift_down = true;
        free.on_left_down(PhysicalPoint::new(100, 100));
        free.on_mouse_move(PhysicalPoint::new(300, 250));
        free.on_left_up(PhysicalPoint::new(300, 250));
        assert_eq!(free.selection, Some(PhysicalRect::new(100, 100, 200, 200)));

        // 松开 Shift 且为 Free 时恢复自由框选。
        free.shift_down = false;
        free.on_left_down(PhysicalPoint::new(600, 600));
        free.on_mouse_move(PhysicalPoint::new(700, 650));
        free.on_left_up(PhysicalPoint::new(700, 650));
        assert_eq!(free.selection, Some(PhysicalRect::new(600, 600, 100, 50)));
    }

    #[test]
    fn aspect_ratio_resize_keeps_ratio_and_fixed_corners_for_all_handles() {
        let origin = PhysicalRect::new(400, 300, 640, 360);
        for handle in ResizeHandle::ALL {
            let mut s = test_session();
            s.selection = Some(origin);
            s.selection_aspect = AspectRatio::R16x9;
            let hp = handle.position_on(origin);
            let target = match handle {
                ResizeHandle::TopLeft => PhysicalPoint::new(hp.x - 60, hp.y - 40),
                ResizeHandle::Top => PhysicalPoint::new(hp.x, hp.y - 60),
                ResizeHandle::TopRight => PhysicalPoint::new(hp.x + 60, hp.y - 40),
                ResizeHandle::Right => PhysicalPoint::new(hp.x + 60, hp.y),
                ResizeHandle::BottomRight => PhysicalPoint::new(hp.x + 60, hp.y + 40),
                ResizeHandle::Bottom => PhysicalPoint::new(hp.x, hp.y + 60),
                ResizeHandle::BottomLeft => PhysicalPoint::new(hp.x - 60, hp.y + 40),
                ResizeHandle::Left => PhysicalPoint::new(hp.x - 60, hp.y),
            };
            s.on_left_down(hp);
            assert!(
                matches!(s.drag, DragMode::Resizing { .. }),
                "{handle:?} should start resizing"
            );
            s.on_mouse_move(target);
            s.on_left_up(target);
            let rect = s.selection.expect("selection after resize");
            assert!(rect.width >= 1 && rect.height >= 1);
            let actual = rect.width as f32 / rect.height as f32;
            assert!(
                (actual - 16.0 / 9.0).abs() < 0.03,
                "{handle:?} produced ratio {actual}: {rect:?}"
            );
            let fixed_ok = match handle {
                ResizeHandle::TopLeft => {
                    rect.right() == origin.right() && rect.bottom() == origin.bottom()
                }
                ResizeHandle::Top => rect.x == origin.x && rect.bottom() == origin.bottom(),
                ResizeHandle::TopRight => rect.x == origin.x && rect.bottom() == origin.bottom(),
                ResizeHandle::Right => rect.x == origin.x && rect.y == origin.y,
                ResizeHandle::BottomRight => rect.x == origin.x && rect.y == origin.y,
                ResizeHandle::Bottom => rect.x == origin.x && rect.y == origin.y,
                ResizeHandle::BottomLeft => rect.right() == origin.right() && rect.y == origin.y,
                ResizeHandle::Left => rect.right() == origin.right() && rect.y == origin.y,
            };
            assert!(
                fixed_ok,
                "{handle:?} should keep opposite corner fixed, got {rect:?}"
            );
        }
    }

    #[test]
    fn shift_during_free_resize_locks_square() {
        let mut s = test_session();
        let origin = PhysicalRect::new(100, 100, 400, 300);
        s.selection = Some(origin);
        s.shift_down = true;
        let br = ResizeHandle::BottomRight.position_on(origin);
        s.on_left_down(br);
        s.on_mouse_move(PhysicalPoint::new(700, 600));
        s.on_left_up(PhysicalPoint::new(700, 600));
        assert_eq!(s.selection, Some(PhysicalRect::new(100, 100, 600, 600)));
    }

    #[test]
    fn snap_candidate_is_adjusted_to_locked_ratio() {
        let mut s = test_session();
        s.selection_aspect = AspectRatio::Square;
        s.on_mouse_move(PhysicalPoint::new(250, 300));
        assert_eq!(s.hovered_snap, Some(PhysicalRect::new(200, 200, 180, 400)));
        s.on_left_down(PhysicalPoint::new(250, 300));
        s.on_left_up(PhysicalPoint::new(250, 300));
        let rect = s.selection.expect("snapped selection");
        assert_eq!(rect.width, rect.height);
        assert_eq!(rect.x, 200);
        assert_eq!(rect.y, 200);
    }

    #[test]
    fn auto_ocr_mode_finishes_with_extract_text_and_hides_toolbar() {
        let mut s = test_session();
        s.auto_ocr_mode = true;
        s.quick_copy_mode = true;

        s.on_left_down(PhysicalPoint::new(100, 120));
        s.on_mouse_move(PhysicalPoint::new(420, 360));
        s.on_left_up(PhysicalPoint::new(420, 360));

        assert!(s.toolbar_layout().is_none());
        assert!(s.style_bar_layout().is_none());
        assert_eq!(
            s.finish_quick_copy_if_ready(),
            Some(CaptureOutcome::ExtractTextImage(PhysicalRect::new(
                100, 120, 320, 240
            )))
        );
    }

    #[test]
    fn auto_ocr_mode_without_selection_returns_none() {
        let mut s = test_session();
        s.auto_ocr_mode = true;
        s.quick_copy_mode = true;
        s.on_left_down(PhysicalPoint::new(20, 20));
        s.on_left_up(PhysicalPoint::new(20, 20));
        assert_eq!(s.selection, None);
        assert_eq!(s.finish_quick_copy_if_ready(), None);
    }

    #[test]
    fn record_hotkey_mode_finishes_with_record_outcome_and_hides_toolbar() {
        let mut s = test_session();
        s.set_record_hotkey_mode(true);

        s.on_left_down(PhysicalPoint::new(100, 120));
        s.on_mouse_move(PhysicalPoint::new(420, 360));
        s.on_left_up(PhysicalPoint::new(420, 360));

        assert!(s.toolbar_layout().is_none());
        assert!(s.style_bar_layout().is_none());
        assert_eq!(
            s.finish_quick_copy_if_ready(),
            Some(CaptureOutcome::RecordScreen(PhysicalRect::new(
                100, 120, 320, 240
            )))
        );
    }

    #[test]
    fn record_hotkey_mode_without_selection_does_not_start_recording() {
        let mut s = test_session();
        s.set_record_hotkey_mode(true);

        // 空白处单击未形成有效选区，不产生录屏结果
        s.on_left_down(PhysicalPoint::new(20, 20));
        s.on_left_up(PhysicalPoint::new(20, 20));
        assert_eq!(s.selection, None);
        assert_eq!(s.finish_quick_copy_if_ready(), None);
    }

    #[test]
    fn normal_capture_mode_still_shows_toolbar_and_skips_quick_finish() {
        let mut s = test_session();

        s.on_left_down(PhysicalPoint::new(100, 120));
        s.on_mouse_move(PhysicalPoint::new(420, 360));
        s.on_left_up(PhysicalPoint::new(420, 360));

        assert!(!s.record_hotkey_mode);
        assert!(s.toolbar_layout().is_some());
        assert_eq!(s.finish_quick_copy_if_ready(), None);
    }

    #[test]
    fn outcome_composite_crops_before_mosaic_and_matches_preview() {
        let selection = PhysicalRect::new(100, 100, 500, 360);
        let mosaic_rect = PhysicalRect::new(140, 140, 560, 360);
        let mut bgra = vec![0u8; 800 * 600 * 4];
        for y in 0..600 {
            for x in 0..800 {
                let inside = x >= selection.x
                    && x < selection.right()
                    && y >= selection.y
                    && y < selection.bottom();
                let offset = (y as usize * 800 + x as usize) * 4;
                bgra[offset] = if inside { 0 } else { 255 };
                bgra[offset + 3] = 255;
            }
        }
        let snapshot = CapturedFrame::new(PhysicalRect::new(0, 0, 800, 600), bgra).unwrap();
        let pixel_offset = ((150 - selection.y) as usize * selection.width as usize
            + (590 - selection.x) as usize)
            * 4;

        let mut full = snapshot.clone();
        let mut old_canvas = mosaic_canvas(mosaic_rect, 14);
        old_canvas.composite_onto_frame(&mut full);
        let old_export = full.crop_global(selection).unwrap();
        assert_eq!(old_export.bgra[pixel_offset], 36);

        let mut preview_full = snapshot.clone();
        let preview_canvas = mosaic_canvas(mosaic_rect, 14);
        preview_canvas.render_onto(
            &mut preview_full.bgra,
            800,
            600,
            PhysicalPoint::new(0, 0),
            Some(selection),
            None,
        );
        let preview = preview_full.crop_global(selection).unwrap();
        assert_eq!(preview.bgra[pixel_offset], 0);

        let mut outcome = Some(CaptureOutcome::CopyImage(selection));
        let mut canvas = mosaic_canvas(mosaic_rect, 14);
        let composed = composite_outcome_frame(snapshot, &mut canvas, &mut outcome);
        assert_eq!(composed.bounds, selection);
        assert_eq!(outcome, Some(CaptureOutcome::CopyImage(selection)));
        assert_eq!(composed.bgra[pixel_offset], 0);
        assert_eq!(composed.bgra, preview.bgra);

        let downstream = crate::capture_image(composed.clone(), selection).unwrap();
        assert_eq!(downstream.bounds, selection);
        assert_eq!(downstream.bgra, composed.bgra);
    }

    #[test]
    fn outcome_composite_updates_clipped_bounds() {
        let snapshot = CapturedFrame::new(
            PhysicalRect::new(100, 100, 200, 150),
            vec![0x80; 200 * 150 * 4],
        )
        .unwrap();
        let requested = PhysicalRect::new(150, 180, 200, 200);
        let clipped = PhysicalRect::new(150, 180, 150, 70);
        let mut outcome = Some(CaptureOutcome::SaveImage(requested));
        let mut canvas = AnnotationCanvas::default();
        let composed = composite_outcome_frame(snapshot, &mut canvas, &mut outcome);
        assert_eq!(composed.bounds, clipped);
        assert_eq!(outcome, Some(CaptureOutcome::SaveImage(clipped)));

        let downstream = crate::capture_image(composed.clone(), clipped).unwrap();
        assert_eq!(downstream.bounds, clipped);
        assert_eq!(downstream.bgra, composed.bgra);
    }

    #[test]
    fn edit_image_outcome_targets_selection_and_composites_like_copy() {
        let mut s = test_session();
        let selection = PhysicalRect::new(120, 90, 480, 360);
        s.selection = Some(selection);

        let mut outcome = s.confirm_edit_image();
        assert_eq!(outcome, Some(CaptureOutcome::EditImage(selection)));

        let mut canvas = AnnotationCanvas::default();
        let composed = composite_outcome_frame(s.snapshot.clone(), &mut canvas, &mut outcome);
        assert_eq!(composed.bounds, selection);
        assert_eq!(outcome, Some(CaptureOutcome::EditImage(selection)));

        // 与保存/复制一致：送入编辑器的帧已按选区裁剪，下游不再二次裁剪。
        let downstream = crate::capture_image(composed.clone(), selection).expect("editor frame");
        assert_eq!(downstream.bounds, selection);
        assert_eq!(downstream.bgra, composed.bgra);
    }

    #[test]
    fn hovering_selection_handle_exposes_crop_hint_state() {
        let mut s = test_session();
        let selection = PhysicalRect::new(100, 100, 400, 300);
        s.selection = Some(selection);
        s.cursor = PhysicalPoint::new(500, 400);

        assert_eq!(s.hovered_resize_handle(), Some(ResizeHandle::BottomRight));
        // 手柄提示与像素放大镜互斥，避免两个浮层同时遮挡选区边缘。
        assert!(!s.show_magnifier());

        // 工具栏菜单或标注工具激活时不显示裁剪提示，避免抢占既有 UI。
        s.toolbar_menu = ToolbarMenu::ArrowGroup;
        assert_eq!(s.hovered_resize_handle(), None);
        s.toolbar_menu = ToolbarMenu::None;
        s.canvas.select_tool(ToolKind::Shape);
        assert_eq!(s.hovered_resize_handle(), None);
    }

    #[test]
    fn arrow_menu_splits_into_three_tools() {
        let (line_label, line_keys) = ToolbarAction::Tool(ToolKind::Line).tooltip_parts();
        assert_eq!(line_label, "直线");
        assert_eq!(line_keys, &["Shift", "2"][..]);
        let (poly_label, poly_keys) = ToolbarAction::Tool(ToolKind::Polyline).tooltip_parts();
        assert_eq!(poly_label, "折线");
        assert!(poly_keys.is_empty());

        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 400, 300));
        s.toolbar_menu = ToolbarMenu::ArrowGroup;
        let menu = s.toolbar_menu_layout().expect("arrow menu");
        assert_eq!(menu.items.len(), 3);
        assert_eq!(menu.items[0].0, ToolbarMenuItem::Tool(ToolKind::Arrow));
        assert_eq!(menu.items[1].0, ToolbarMenuItem::Tool(ToolKind::Line));
        assert_eq!(menu.items[1].1, "直线");
        assert_eq!(menu.items[2].0, ToolbarMenuItem::Tool(ToolKind::Polyline));
        assert_eq!(menu.items[2].1, "折线");
        assert!(menu.rect.height > 34 * 2);
    }

    #[test]
    fn line_tool_drag_commits_and_click_does_not_enter_polyline_mode() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 400, 300));
        let _ = s.trigger_toolbar(ToolbarAction::SelectArrowGroupTool(ToolKind::Line));
        assert_eq!(s.canvas.active_tool, Some(ToolKind::Line));

        // 原地单击：不应留下连续折线草稿或图元。
        s.on_left_down(PhysicalPoint::new(220, 200));
        s.on_left_up(PhysicalPoint::new(220, 200));
        assert!(!s.canvas.is_drawing_polyline());
        assert!(s.canvas.items.is_empty());

        // 拖拽两个端点：直接提交一条两顶点折线（渲染为直线）。
        s.on_left_down(PhysicalPoint::new(200, 180));
        s.on_mouse_move(PhysicalPoint::new(420, 300));
        s.on_left_up(PhysicalPoint::new(420, 300));
        assert!(!s.canvas.is_drawing_polyline());
        assert_eq!(s.canvas.items.len(), 1);
        match &s.canvas.items[0] {
            Annotation::Polyline { points, .. } => assert_eq!(points.len(), 2),
            other => panic!("expected polyline line, got {other:?}"),
        }
    }

    #[test]
    fn translate_language_menu_lists_all_languages_and_updates_selection() {
        let mut s = test_session();
        let selection = PhysicalRect::new(100, 100, 400, 300);
        s.selection = Some(selection);
        s.translate_target_lang = "zh-CN".into();

        let bar = s.toolbar_layout().expect("toolbar");
        assert!(bar.translate_chevron_rect.width > 0);
        let chev = PhysicalPoint::new(
            bar.translate_chevron_rect.x + bar.translate_chevron_rect.width as i32 / 2,
            bar.translate_chevron_rect.y + bar.translate_chevron_rect.height as i32 / 2,
        );
        assert_eq!(
            s.hit_toolbar(chev),
            Some(ToolbarAction::ToggleTranslateMenu)
        );
        let _ = s.trigger_toolbar(ToolbarAction::ToggleTranslateMenu);
        assert_eq!(s.toolbar_menu, ToolbarMenu::TranslateLang);

        let menu = s.toolbar_menu_layout().expect("translate menu");
        assert_eq!(menu.title, Some("将内容翻译为"));
        assert_eq!(menu.items.len(), 17);
        assert!(
            menu.rect.width > (176 * 2),
            "17 项应排成两列，避免超出屏幕高度"
        );
        let fr = menu
            .items
            .iter()
            .find(|(item, _, _, _)| *item == ToolbarMenuItem::Lang("fr"))
            .expect("french option");
        let fr_pt = PhysicalPoint::new(
            fr.3.x + fr.3.width as i32 / 2,
            fr.3.y + fr.3.height as i32 / 2,
        );
        assert_eq!(
            s.hit_toolbar(fr_pt),
            Some(ToolbarAction::SelectTranslateLang("fr"))
        );
        let _ = s.trigger_toolbar(ToolbarAction::SelectTranslateLang("fr"));
        assert_eq!(s.translate_target_lang, "fr");
        assert_eq!(s.toolbar_menu, ToolbarMenu::None);
        assert_eq!(
            s.confirm_translate(),
            Some(CaptureOutcome::TranslateImage(selection, "fr".into()))
        );
    }

    #[test]
    fn capture_outcome_rect_mapping_covers_every_image_variant() {
        let rect = PhysicalRect::new(1, 2, 30, 40);
        let next = PhysicalRect::new(5, 6, 20, 10);
        let mut outcomes = vec![
            CaptureOutcome::CopyImage(rect),
            CaptureOutcome::SaveImage(rect),
            CaptureOutcome::EditImage(rect),
            CaptureOutcome::PinImage(rect),
            CaptureOutcome::ExtractTextImage(rect),
            CaptureOutcome::TranslateImage(rect, "auto".into()),
            CaptureOutcome::LongScreenshot(rect),
            CaptureOutcome::RecordScreen(rect),
        ];
        for outcome in &mut outcomes {
            assert_eq!(outcome.image_rect(), Some(rect));
            outcome.set_image_rect(next);
            assert_eq!(outcome.image_rect(), Some(next));
        }
        for outcome in [
            CaptureOutcome::CopyColor("#FFFFFF".into()),
            CaptureOutcome::OpenHistory,
            CaptureOutcome::Cancelled,
        ] {
            assert_eq!(outcome.image_rect(), None);
        }
    }

    #[test]
    fn label_style_bar_sizes_pt_and_roundtrips_prefs() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 350));
        s.canvas.select_tool(ToolKind::Label);
        let size_pt = {
            let bar = s.style_bar_layout().expect("style bar for label");
            let item = bar
                .items
                .iter()
                .find(|it| it.widget == StyleWidget::LabelSizeBtn)
                .expect("label size button");
            PhysicalPoint::new(
                item.rect.x + item.rect.width as i32 / 2,
                item.rect.y + item.rect.height as i32 / 2,
            )
        };
        assert_eq!(s.canvas.label_font_pt, 12);
        assert_eq!(s.export_annotation_prefs().label_font_pt, 12);
        s.trigger_style_action(StyleAction::Widget(StyleWidget::LabelSizeBtn), size_pt);
        assert_eq!(
            s.style_popover,
            StylePopover::Slider(SliderTarget::MainSize)
        );
        // 滑到最右端 → 48pt；画布保留 pt，渲染时按所在显示器缩放换算像素。
        let track = match s.popup_layout().expect("label size popup") {
            PopupLayout::Slider { track_rect, .. } => track_rect,
            _ => panic!("expected slider popup"),
        };
        s.update_slider_from_x(SliderTarget::MainSize, track.right());
        assert_eq!(s.canvas.label_font_pt, 48);
        assert_eq!(s.export_annotation_prefs().label_font_pt, 48);

        let prefs = s.export_annotation_prefs();
        s.canvas.label_font_pt = 12;
        s.apply_annotation_prefs(&prefs);
        assert_eq!(s.canvas.label_font_pt, 48);

        s.canvas.select_tool(ToolKind::Pen);
        let bar = s.style_bar_layout().expect("style bar for pen");
        assert!(!bar
            .items
            .iter()
            .any(|it| it.widget == StyleWidget::LabelSizeBtn));
    }

    #[test]
    fn label_size_popover_stays_open_after_mouse_up_on_button() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 350));
        s.canvas.select_tool(ToolKind::Label);
        let (size_pt, pop_rect) = {
            let bar = s.style_bar_layout().expect("style bar for label");
            let item = bar
                .items
                .iter()
                .find(|it| it.widget == StyleWidget::LabelSizeBtn)
                .expect("label size button");
            let center = PhysicalPoint::new(
                item.rect.x + item.rect.width as i32 / 2,
                item.rect.y + item.rect.height as i32 / 2,
            );
            s.trigger_style_action(StyleAction::Widget(StyleWidget::LabelSizeBtn), center);
            let pop = match s.popup_layout().expect("label size popup") {
                PopupLayout::Slider { rect, .. } => rect,
                _ => panic!("expected slider popup"),
            };
            (center, pop)
        };
        // 松开鼠标（UP 后仍走 on_mouse_move）不得把弹层关掉。
        s.on_mouse_move(size_pt);
        assert_eq!(
            s.style_popover,
            StylePopover::Slider(SliderTarget::MainSize)
        );
        // 穿过按钮与弹层之间的间隙也不能关闭。
        let gap = PhysicalPoint::new(size_pt.x, size_pt.y.max(pop_rect.y - 2));
        s.on_mouse_move(gap);
        assert_eq!(
            s.style_popover,
            StylePopover::Slider(SliderTarget::MainSize)
        );
        // 移到弹层内部保持打开；移到远离区域才关闭。
        s.on_mouse_move(PhysicalPoint::new(pop_rect.x + 10, pop_rect.y + 10));
        assert_eq!(
            s.style_popover,
            StylePopover::Slider(SliderTarget::MainSize)
        );
        s.on_mouse_move(PhysicalPoint::new(
            pop_rect.right() + 300,
            pop_rect.bottom() + 300,
        ));
        assert_eq!(s.style_popover, StylePopover::None);
        // 悬停按钮本身也应自动展开字号弹层（与粗细/字体字号按钮一致）。
        s.on_mouse_move(size_pt);
        assert_eq!(
            s.style_popover,
            StylePopover::Slider(SliderTarget::MainSize)
        );
    }

    #[test]
    fn label_box_color_picker_targets_box_only_and_survives_cancel() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 350));
        s.canvas.select_tool(ToolKind::Label);
        let main_before = s.canvas.color;
        let box_before = s.canvas.label_box_color;

        let anchor = PhysicalRect::new(160, 160, 28, 28);
        s.open_color_picker_for(PickerTarget::LabelBox, None, anchor);
        assert_eq!(
            s.color_picker.as_ref().unwrap().target,
            PickerTarget::LabelBox
        );

        // 预览只改底色，主颜色不动。
        assert!(s.color_picker.as_mut().unwrap().paste_text("#FFFFFF"));
        s.sync_color_picker_preview();
        assert_eq!(s.canvas.label_box_color, Rgba::new(0xFF, 0xFF, 0xFF, 0xFF));
        assert_eq!(s.canvas.color, main_before);

        // 取消回滚到底色原值，不写入快捷色板。
        s.cancel_color_picker();
        assert_eq!(s.canvas.label_box_color, box_before);
        assert_eq!(s.canvas.color, main_before);

        // 面板内的常用色只取色：底色预览为所选色块，色板槽位保持不变。
        let swatch0 = s.canvas.palette[0];
        s.open_color_picker_for(PickerTarget::LabelBox, None, anchor);
        let swatch_rect = s.color_picker.as_ref().unwrap().layout().swatch_rects[0];
        let swatch_pt = PhysicalPoint::new(
            swatch_rect.x + swatch_rect.width as i32 / 2,
            swatch_rect.y + swatch_rect.height as i32 / 2,
        );
        let _ = s.color_picker_left_down(swatch_pt);
        assert_eq!(s.canvas.label_box_color, swatch0);
        assert_eq!(s.canvas.palette[0], swatch0);

        // 确认后写入底色并随偏好导出。
        s.open_color_picker_for(PickerTarget::LabelBox, None, anchor);
        assert!(s.color_picker.as_mut().unwrap().paste_text("#FFFFFF"));
        s.sync_color_picker_preview();
        s.confirm_color_picker();
        assert_eq!(s.canvas.label_box_color, Rgba::new(0xFF, 0xFF, 0xFF, 0xFF));
        assert_eq!(
            s.export_annotation_prefs().label_box_color,
            Rgba::new(0xFF, 0xFF, 0xFF, 0xFF)
        );
        assert!(s.color_picker.is_none());
    }

    #[test]
    fn label_drag_hover_only_reports_existing_label_under_label_tool() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 350));
        let dot = PhysicalPoint::new(200, 200);
        s.canvas.items.push(crate::canvas::Annotation::Label {
            dot,
            text: "A".into(),
            color: pureshot_core::Rgba::new(0xFF, 0, 0, 0xFF),
            box_color: crate::canvas::LABEL_BOX_COLOR,
            font_px: 20,
        });
        // 圆点本身始终在可点击/可拖拽范围内；远离标签的位置不提示。
        let hover = dot;
        s.canvas.select_tool(ToolKind::Pen);
        assert!(!s.label_drag_hover_at(hover));
        s.canvas.select_tool(ToolKind::Label);
        assert!(s.label_drag_hover_at(hover));
        assert!(!s.label_drag_hover_at(PhysicalPoint::new(480, 440)));

        // 正在输入时不提示拖拽。
        s.canvas.begin_label(PhysicalPoint::new(300, 300));
        assert!(!s.label_drag_hover_at(hover));
    }

    #[test]
    fn toolbar_stays_visible_while_dragging_label() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 350));
        s.canvas.select_tool(ToolKind::Label);
        s.drag = DragMode::MovingLabel {
            index: 0,
            origin_dot: PhysicalPoint::new(200, 200),
            grab: PhysicalPoint::new(200, 200),
        };
        assert!(s.toolbar_layout().is_some());
        assert!(s.style_bar_layout().is_some());
    }

    #[test]
    fn auto_mask_button_only_appears_for_mosaic_tool() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 350));

        s.canvas.select_tool(ToolKind::Pen);
        assert!(!s
            .style_bar_layout()
            .expect("style bar for pen")
            .items
            .iter()
            .any(|it| it.widget == StyleWidget::AutoMaskBtn));

        s.canvas.select_tool(ToolKind::Mosaic);
        let bar = s.style_bar_layout().expect("style bar for mosaic");
        let item = bar
            .items
            .iter()
            .find(|it| it.widget == StyleWidget::AutoMaskBtn)
            .expect("auto mask button");
        let center = PhysicalPoint::new(
            item.rect.x + item.rect.width as i32 / 2,
            item.rect.y + item.rect.height as i32 / 2,
        );
        assert_eq!(
            s.hit_style_bar(center),
            Some(StyleAction::Widget(StyleWidget::AutoMaskBtn))
        );

        // 贴图窗口的截图帧已包含既有标注，避免自污染不提供一键打码入口。
        s.pin_image_bounds = Some(s.snapshot.bounds);
        assert!(!s
            .style_bar_layout()
            .expect("style bar for pin mosaic")
            .items
            .iter()
            .any(|it| it.widget == StyleWidget::AutoMaskBtn));
    }

    #[test]
    fn clicking_auto_mask_button_starts_request() {
        let mut s = test_session();
        let selection = PhysicalRect::new(100, 100, 500, 350);
        s.selection = Some(selection);
        s.canvas.select_tool(ToolKind::Mosaic);
        let bar = s.style_bar_layout().expect("style bar for mosaic");
        let item = bar
            .items
            .iter()
            .find(|it| it.widget == StyleWidget::AutoMaskBtn)
            .expect("auto mask button");
        let center = PhysicalPoint::new(
            item.rect.x + item.rect.width as i32 / 2,
            item.rect.y + item.rect.height as i32 / 2,
        );
        let action = s.hit_style_bar(center).expect("auto mask hit");
        s.trigger_style_action(action, center);
        assert!(s.is_auto_mask_busy(), "点击后应立即进入识别忙碌态");
        assert_eq!(s.take_auto_mask_request(), Some(selection));
    }

    #[test]
    fn auto_mask_request_is_busy_until_results_are_applied() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 350));

        // 非马赛克工具不接受请求。
        s.canvas.select_tool(ToolKind::Pen);
        assert!(!s.request_auto_mask());
        assert!(!s.is_auto_mask_busy());

        s.canvas.select_tool(ToolKind::Mosaic);
        assert!(s.request_auto_mask());
        assert!(s.is_auto_mask_busy());
        // 识别期间重复点击被忽略，直到完成或失败。
        assert!(!s.request_auto_mask());

        // overlay 消费请求后拿到发起时的选区，且只消费一次。
        assert_eq!(
            s.take_auto_mask_request(),
            Some(PhysicalRect::new(100, 100, 500, 350))
        );
        assert_eq!(s.take_auto_mask_request(), None);
        assert!(s.is_auto_mask_busy());

        // 完成回填：忙碌态清除，矩形以 Pixelate 框选马赛克入栈，redo 被清空。
        s.canvas.items.push(Annotation::Step {
            center: PhysicalPoint::new(200, 200),
            number: 1,
            format: StepFormat::Arabic,
            color: pureshot_core::Rgba::new(0xFF, 0, 0, 0xFF),
            size: 36,
        });
        assert!(s.canvas.undo());
        assert!(!s.canvas.redo_stack.is_empty());
        let added = s.finish_auto_mask(&[
            PhysicalRect::new(120, 120, 80, 30),
            PhysicalRect::new(300, 200, 60, 40),
        ]);
        assert_eq!(added, 2);
        assert!(!s.is_auto_mask_busy());
        assert!(s.canvas.redo_stack.is_empty());
        assert!(s.canvas.items.iter().any(|item| matches!(
            item,
            Annotation::Mosaic {
                mode: StrokeMode::Rect,
                rect,
                points,
                effect: MosaicEffect::Pixelate,
                ..
            } if *rect == PhysicalRect::new(120, 120, 80, 30) && points.is_empty()
        )));

        // 失败路径只清除忙碌态，不产生图元。
        assert!(s.request_auto_mask());
        let _ = s.take_auto_mask_request();
        let before = s.canvas.items.len();
        s.fail_auto_mask();
        assert!(!s.is_auto_mask_busy());
        assert_eq!(s.canvas.items.len(), before);
    }

    #[test]
    fn merge_auto_mask_rects_maps_clips_and_merges_overlaps() {
        let selection = PhysicalRect::new(100, 200, 300, 200);
        let merged = merge_auto_mask_rects(
            &[
                PhysicalRect::new(10, 10, 50, 20),
                PhysicalRect::new(40, 20, 40, 20),
                PhysicalRect::new(290, 190, 40, 40),
                PhysicalRect::new(-80, -80, 30, 30),
                PhysicalRect::new(120, 120, 10, 10),
                PhysicalRect::new(121, 121, 10, 10),
            ],
            selection,
        );
        assert_eq!(
            merged,
            vec![
                PhysicalRect::new(110, 210, 70, 30),
                PhysicalRect::new(390, 390, 10, 10),
                PhysicalRect::new(220, 320, 11, 11),
            ]
        );

        // 同一身份证被身份证与银行卡规则同时命中时坐标相同，只保留一个外接矩形。
        let duplicate = [
            PhysicalRect::new(5, 5, 120, 22),
            PhysicalRect::new(5, 5, 120, 22),
        ];
        assert_eq!(
            merge_auto_mask_rects(&duplicate, selection),
            vec![PhysicalRect::new(105, 205, 120, 22)]
        );

        // 并集扩张后覆盖更早加入的矩形时，必须继续合并到没有重叠为止。
        let expansion = [
            PhysicalRect::new(12, 0, 2, 4),
            PhysicalRect::new(0, 0, 10, 10),
            PhysicalRect::new(5, 5, 10, 10),
        ];
        assert_eq!(
            merge_auto_mask_rects(&expansion, selection),
            vec![PhysicalRect::new(100, 200, 15, 15)]
        );
    }

    fn assert_toolbar_inside(layout: &ToolbarLayout, mb: PhysicalRect) {
        let bar = layout.bar_rect;
        assert!(bar.x >= mb.x + 8, "toolbar left {} < {}", bar.x, mb.x + 8);
        assert!(
            bar.right() <= mb.right() - 8,
            "toolbar right {} > {}",
            bar.right(),
            mb.right() - 8
        );
        let parts = layout
            .buttons
            .iter()
            .map(|b| b.rect)
            .chain([
                layout.arrow_chevron_rect,
                layout.text_chevron_rect,
                layout.translate_chevron_rect,
            ])
            .chain(layout.qr_button);
        for r in parts.filter(|r| !r.is_empty()) {
            assert!(
                r.x >= bar.x
                    && r.right() <= bar.right()
                    && r.y >= bar.y
                    && r.bottom() <= bar.bottom(),
                "part {r:?} outside toolbar {bar:?}"
            );
        }
    }

    #[test]
    fn toolbar_fits_narrow_high_dpi_monitor() {
        let mb = PhysicalRect::new(0, 0, 1366, 768);
        let mut s = test_session_on(mb, 192);
        s.selection = Some(PhysicalRect::new(120, 120, 1000, 500));

        let layout = s.toolbar_layout().expect("toolbar at 200%");
        assert!(
            layout.scale < 2.0,
            "toolbar should shrink below monitor scale, got {}",
            layout.scale
        );
        assert_toolbar_inside(&layout, mb);
        assert_eq!(
            layout.buttons.iter().filter(|b| !b.rect.is_empty()).count(),
            18
        );

        // 识别到二维码多出一个按钮（19 个）时仍完整落在显示器内。
        s.set_qr_results(vec![QrDetection {
            text: "https://example.com/qr".into(),
            is_url: true,
        }]);
        let layout = s.toolbar_layout().expect("toolbar with qr at 200%");
        assert!(layout.qr_button.is_some());
        assert_toolbar_inside(&layout, mb);
    }

    #[test]
    fn toolbar_keeps_original_scale_and_width_on_common_monitor() {
        let mb = PhysicalRect::new(0, 0, 1920, 1080);
        let mut s = test_session_on(mb, 96);
        s.selection = Some(PhysicalRect::new(100, 100, 800, 600));

        let layout = s.toolbar_layout().expect("toolbar at 100%");
        assert_eq!(layout.scale, 1.0);
        // pad_x*2 + grip + 18*btn + 3*chevron + 17*gap + 2*divider = 862。
        assert_eq!(layout.bar_rect.width, 862);
        assert_eq!(layout.bar_rect.height, 50);
        assert_eq!(layout.buttons[0].rect.width, 38);
    }

    #[test]
    fn toolbar_keeps_original_scale_on_125_percent_monitor() {
        let mb = PhysicalRect::new(0, 0, 1920, 1080);
        let mut s = test_session_on(mb, 120);
        s.selection = Some(PhysicalRect::new(100, 100, 800, 600));

        let layout = s.toolbar_layout().expect("toolbar at 125%");
        assert_eq!(layout.scale, 1.25);
        assert_eq!(layout.bar_rect.width, 1088);
    }

    fn center_of(rect: PhysicalRect) -> PhysicalPoint {
        PhysicalPoint::new(
            rect.x + rect.width as i32 / 2,
            rect.y + rect.height as i32 / 2,
        )
    }

    #[test]
    fn highlight_toolbar_action_style_bar_and_post_draw_move() {
        // 工具栏动作顺序：高亮位于画笔之后、箭头之前，其余保持原有顺序。
        assert_eq!(ToolbarAction::ALL.len(), 18);
        assert_eq!(ToolbarAction::ALL[0], ToolbarAction::Tool(ToolKind::Shape));
        assert_eq!(ToolbarAction::ALL[1], ToolbarAction::Tool(ToolKind::Pen));
        assert_eq!(
            ToolbarAction::ALL[2],
            ToolbarAction::Tool(ToolKind::Highlight)
        );
        assert_eq!(ToolbarAction::ALL[3], ToolbarAction::Tool(ToolKind::Arrow));
        assert_eq!(ToolbarAction::ALL[4], ToolbarAction::Tool(ToolKind::Text));
        assert_eq!(ToolbarAction::ALL[5], ToolbarAction::Tool(ToolKind::Label));
        assert_eq!(ToolbarAction::ALL[6], ToolbarAction::Tool(ToolKind::Step));
        assert_eq!(ToolbarAction::ALL[7], ToolbarAction::Tool(ToolKind::Mosaic));
        assert_eq!(ToolbarAction::ALL[8], ToolbarAction::Tool(ToolKind::Eraser));
        assert_eq!(ToolbarAction::ALL[9], ToolbarAction::Undo);
        let (label, keys) = ToolbarAction::Tool(ToolKind::Highlight).tooltip_parts();
        assert_eq!(label, "区域高亮");
        assert!(keys.is_empty());

        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(80, 80, 620, 420));

        // 工具栏布局包含 18 个按钮，高亮按钮位于画笔与箭头槽位之间。
        let bar = s.toolbar_layout().expect("toolbar");
        assert_eq!(bar.buttons.len(), 18);
        for (i, btn) in bar.buttons.iter().enumerate() {
            assert!(!btn.rect.is_empty(), "button {i} should have layout rect");
        }
        assert_eq!(
            bar.buttons[2].action,
            ToolbarAction::Tool(ToolKind::Highlight)
        );
        assert_eq!(bar.buttons[3].action, ToolbarAction::Tool(ToolKind::Arrow));
        assert_eq!(bar.buttons[4].action, ToolbarAction::Tool(ToolKind::Text));
        let highlight_pt = center_of(bar.buttons[2].rect);
        assert_eq!(
            s.hit_toolbar(highlight_pt),
            Some(ToolbarAction::Tool(ToolKind::Highlight))
        );
        let _ = s.trigger_toolbar(ToolbarAction::Tool(ToolKind::Highlight));
        assert_eq!(s.canvas.active_tool, Some(ToolKind::Highlight));

        // 聚光灯高亮只复用形状/圆角控件，不提供填充、线型、粗细或颜色控件。
        let style_bar = s.style_bar_layout().expect("style bar for highlight");
        let has_widget = |widget: StyleWidget| style_bar.items.iter().any(|it| it.widget == widget);
        assert!(has_widget(StyleWidget::ShapeRect));
        assert!(has_widget(StyleWidget::ShapeEllipse));
        assert!(has_widget(StyleWidget::CornerRadiusBtn));
        assert!(has_widget(StyleWidget::HighlightOpacityBtn));
        assert!(!has_widget(StyleWidget::ActiveSwatch));
        assert!(!has_widget(StyleWidget::ColorSwatch(0)));
        assert!(!has_widget(StyleWidget::ShapeFill));
        assert!(!has_widget(StyleWidget::LineStylePill));
        assert!(!has_widget(StyleWidget::ThicknessBtn));

        // 遮罩不透明度按钮：点击弹出滑块，拖到最右端为 100%，滚轮可步进调整。
        let opacity_pt = center_of(
            style_bar
                .items
                .iter()
                .find(|it| it.widget == StyleWidget::HighlightOpacityBtn)
                .expect("highlight opacity button")
                .rect,
        );
        assert_eq!(
            s.hit_style_bar(opacity_pt),
            Some(StyleAction::Widget(StyleWidget::HighlightOpacityBtn))
        );
        s.trigger_style_action(
            StyleAction::Widget(StyleWidget::HighlightOpacityBtn),
            opacity_pt,
        );
        assert_eq!(
            s.style_popover,
            StylePopover::Slider(SliderTarget::HighlightOpacity)
        );
        let Some(PopupLayout::Slider {
            target,
            track_rect,
            min,
            max,
            value,
            ..
        }) = s.popup_layout()
        else {
            panic!("expected highlight opacity slider popup");
        };
        assert_eq!(target, SliderTarget::HighlightOpacity);
        assert_eq!((min, max, value), (5, 100, 50));
        s.update_slider_from_x(SliderTarget::HighlightOpacity, track_rect.right());
        assert_eq!(s.canvas.highlight_opacity, 100);
        assert_eq!(s.export_annotation_prefs().highlight_opacity, 100);
        s.hovered_style = Some(StyleWidget::HighlightOpacityBtn);
        assert!(s.handle_wheel(-1));
        assert_eq!(s.canvas.highlight_opacity, 95);
        s.style_popover = StylePopover::None;

        // 切到椭圆后不再显示圆角控件。
        s.trigger_style_action(
            StyleAction::Widget(StyleWidget::ShapeEllipse),
            PhysicalPoint::new(0, 0),
        );
        let ellipse_bar = s
            .style_bar_layout()
            .expect("style bar for highlight ellipse");
        assert!(!ellipse_bar
            .items
            .iter()
            .any(|it| it.widget == StyleWidget::CornerRadiusBtn));
        s.trigger_style_action(
            StyleAction::Widget(StyleWidget::ShapeRect),
            PhysicalPoint::new(0, 0),
        );

        // 拖拽绘制高亮矩形，再点击内部选中并平移，验证复用形状的移动分支。
        s.on_left_down(PhysicalPoint::new(200, 160));
        s.on_mouse_move(PhysicalPoint::new(420, 280));
        s.on_left_up(PhysicalPoint::new(420, 280));
        assert_eq!(
            s.canvas.active_shape().map(|(_, rect, _)| rect),
            Some(PhysicalRect::new(200, 160, 220, 120))
        );
        s.on_left_down(PhysicalPoint::new(300, 220));
        assert!(matches!(s.drag, DragMode::MovingShape { .. }));
        s.on_mouse_move(PhysicalPoint::new(330, 240));
        s.on_left_up(PhysicalPoint::new(330, 240));
        assert_eq!(
            s.canvas.active_shape().map(|(_, rect, _)| rect),
            Some(PhysicalRect::new(230, 180, 220, 120))
        );

        // 高亮同样支持 Shift 等宽高约束。
        s.shift_down = true;
        s.on_left_down(PhysicalPoint::new(480, 160));
        s.on_mouse_move(PhysicalPoint::new(540, 180));
        s.on_left_up(PhysicalPoint::new(540, 180));
        s.shift_down = false;
        assert_eq!(
            s.canvas.active_shape().map(|(_, rect, _)| rect),
            Some(PhysicalRect::new(480, 160, 60, 60))
        );
    }

    #[test]
    fn text_style_bar_toggles_background_underline_and_roundtrips_prefs() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 500, 350));
        s.canvas.select_tool(ToolKind::Text);

        let bar = s.style_bar_layout().expect("style bar for text");
        let index_of = |widget: StyleWidget| {
            bar.items
                .iter()
                .position(|it| it.widget == widget)
                .unwrap_or_else(|| panic!("missing {widget:?}"))
        };
        let outline = index_of(StyleWidget::TextOutline);
        let background = index_of(StyleWidget::TextBackground);
        let underline = index_of(StyleWidget::TextUnderline);
        let font_size = index_of(StyleWidget::FontSizeBtn);
        assert_eq!(background, outline + 1);
        assert_eq!(underline, background + 1);
        assert!(underline < font_size);
        assert_eq!(
            bar.items[background].rect.height,
            bar.items[outline].rect.height
        );
        assert_eq!(
            bar.items[background].rect.width,
            bar.items[outline].rect.width
        );
        assert_eq!(
            bar.items[underline].rect.height,
            bar.items[outline].rect.height
        );

        // 点击两个开关控件应切换画布文字背景/下划线状态。
        assert!(!s.canvas.text_background);
        assert!(!s.canvas.text_underline);
        let bg_pt = center_of(bar.items[background].rect);
        let ul_pt = center_of(bar.items[underline].rect);
        assert_eq!(
            s.hit_style_bar(bg_pt),
            Some(StyleAction::Widget(StyleWidget::TextBackground))
        );
        assert_eq!(
            s.hit_style_bar(ul_pt),
            Some(StyleAction::Widget(StyleWidget::TextUnderline))
        );
        s.trigger_style_action(StyleAction::Widget(StyleWidget::TextBackground), bg_pt);
        assert!(s.canvas.text_background);
        assert!(!s.canvas.text_underline);
        s.trigger_style_action(StyleAction::Widget(StyleWidget::TextUnderline), ul_pt);
        assert!(s.canvas.text_underline);

        // 导出偏好携带两个新开关，再恢复往返一致。
        let exported = s.export_annotation_prefs();
        assert!(exported.text_background);
        assert!(exported.text_underline);
        s.trigger_style_action(StyleAction::Widget(StyleWidget::TextBackground), bg_pt);
        s.trigger_style_action(StyleAction::Widget(StyleWidget::TextUnderline), ul_pt);
        assert!(!s.canvas.text_background);
        assert!(!s.canvas.text_underline);
        s.apply_annotation_prefs(&exported);
        assert!(s.canvas.text_background);
        assert!(s.canvas.text_underline);

        let mut cleared = exported;
        cleared.text_background = false;
        cleared.text_underline = false;
        s.apply_annotation_prefs(&cleared);
        assert!(!s.canvas.text_background);
        assert!(!s.canvas.text_underline);
        let roundtrip = s.export_annotation_prefs();
        assert!(!roundtrip.text_background);
        assert!(!roundtrip.text_underline);
    }

    #[test]
    fn shift_constrains_shape_and_ellipse_to_square_without_changing_arrow_snap() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(80, 80, 900, 700));
        s.canvas.select_tool(ToolKind::Shape);

        // 普通拖拽保持原始宽高。
        s.on_left_down(PhysicalPoint::new(200, 200));
        s.on_mouse_move(PhysicalPoint::new(360, 260));
        s.on_left_up(PhysicalPoint::new(360, 260));
        assert_eq!(
            s.canvas.active_shape().map(|(_, rect, _)| rect),
            Some(PhysicalRect::new(200, 200, 160, 60))
        );

        // Shift 拖拽矩形：两轴取较长位移形成正方形。
        s.shift_down = true;
        s.on_left_down(PhysicalPoint::new(200, 300));
        s.on_mouse_move(PhysicalPoint::new(360, 360));
        s.on_left_up(PhysicalPoint::new(360, 360));
        s.shift_down = false;
        assert_eq!(
            s.canvas.active_shape().map(|(_, rect, _)| rect),
            Some(PhysicalRect::new(200, 300, 160, 160))
        );

        // Shift 拖拽椭圆：同样约束为正圆。
        s.trigger_style_action(
            StyleAction::Widget(StyleWidget::ShapeEllipse),
            PhysicalPoint::new(0, 0),
        );
        s.shift_down = true;
        s.on_left_down(PhysicalPoint::new(480, 300));
        s.on_mouse_move(PhysicalPoint::new(560, 480));
        s.on_left_up(PhysicalPoint::new(560, 480));
        s.shift_down = false;
        let (kind, rect, _) = s.canvas.active_shape().expect("shift ellipse");
        assert_eq!(kind, ShapeKind::Ellipse);
        assert_eq!(rect, PhysicalRect::new(480, 300, 180, 180));

        // 箭头绘制不应用方形约束，终点保持实际拖拽位置。
        s.canvas.select_tool(ToolKind::Arrow);
        s.shift_down = true;
        s.on_left_down(PhysicalPoint::new(150, 520));
        s.on_mouse_move(PhysicalPoint::new(330, 560));
        s.on_left_up(PhysicalPoint::new(330, 560));
        s.shift_down = false;
        let (start, end, _) = s.canvas.active_arrow().expect("arrow");
        assert_eq!(start, PhysicalPoint::new(150, 520));
        assert_eq!(end, PhysicalPoint::new(330, 560));

        // 拖拽箭头终点时 Shift 仍走既有 45° 吸附（此处吸附为水平方向）。
        s.shift_down = true;
        s.on_left_down(end);
        assert!(matches!(
            s.drag,
            DragMode::MovingArrowEndpoint { is_end: true, .. }
        ));
        s.on_mouse_move(PhysicalPoint::new(400, 600));
        s.on_left_up(PhysicalPoint::new(400, 600));
        s.shift_down = false;
        let (_, snapped_end, _) = s.canvas.active_arrow().expect("snapped arrow");
        assert_eq!(snapped_end.y, 520);
        assert!(snapped_end.x > 330);
    }

    #[test]
    fn esc_exit_guard_requires_second_press_within_window() {
        let t0 = Instant::now();
        let mut guard = EscExitGuard::new();
        assert!(!guard.should_exit(t0, true));
        assert!(guard.should_exit(t0 + Duration::from_millis(1500), true));
        // 退出后重置：下一次仍需两次确认。
        assert!(!guard.should_exit(t0 + Duration::from_millis(2000), true));
        assert!(guard.should_exit(t0 + Duration::from_millis(3500), true));

        // 超过 2 秒后重新按 Esc 不应直接退出，而是重新开始计时。
        let mut guard = EscExitGuard::new();
        assert!(!guard.should_exit(t0, true));
        assert!(!guard.should_exit(t0 + Duration::from_millis(2001), true));
        assert!(guard.should_exit(t0 + Duration::from_millis(3500), true));

        // 配置关闭或无内容时直接放行，且不残留确认状态。
        let mut guard = EscExitGuard::new();
        assert!(guard.should_exit(t0, false));
        assert!(guard.should_exit(t0 + Duration::from_secs(5), false));
        assert!(!guard.should_exit(t0 + Duration::from_secs(6), true));
        guard.reset();
        assert!(!guard.should_exit(t0 + Duration::from_secs(7), true));
    }

    #[test]
    fn opacity_shortcut_adjusts_last_annotation() {
        assert_eq!(opacity_shortcut_delta(0xDB), Some(-10));
        assert_eq!(opacity_shortcut_delta(0xDD), Some(10));
        assert_eq!(opacity_shortcut_delta(b'[' as u16), None);
        assert_eq!(opacity_shortcut_delta(b']' as u16), None);

        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 700, 500));
        s.canvas.toggle_tool(ToolKind::Shape);
        s.on_left_down(PhysicalPoint::new(200, 200));
        s.on_mouse_move(PhysicalPoint::new(400, 360));
        s.on_left_up(PhysicalPoint::new(400, 360));
        let before = s.canvas.render_fingerprint();
        assert!(s.canvas.adjust_opacity(-10));
        let lowered = s.canvas.render_fingerprint();
        assert_ne!(lowered, before, "降低不透明度后画布指纹应变化");
        assert!(s.canvas.adjust_opacity(10));
        assert_eq!(
            s.canvas.render_fingerprint(),
            before,
            "复原不透明度后应回到原状态"
        );
    }

    #[test]
    fn pixel_snap_regions_back_up_uia_and_stay_ignored_before_attach() {
        let mut s = test_session();
        let pixel_far = PhysicalRect::new(120, 100, 120, 60);
        // 尚未注册像素区域时不吸附到该区域。
        s.on_mouse_move(PhysicalPoint::new(150, 130));
        assert_eq!(s.hovered_snap, None);

        // 注册后在无 UIA 窗口覆盖处可吸附到像素区域。
        s.attach_pixel_snap_regions(vec![pixel_far, PhysicalRect::new(220, 220, 60, 60)]);
        s.on_mouse_move(PhysicalPoint::new(150, 130));
        assert_eq!(s.hovered_snap, Some(pixel_far));

        // 同时落在 UIA 元素与更小的像素区域内时，UIA 元素仍优先。
        s.on_mouse_move(PhysicalPoint::new(250, 300));
        assert_eq!(s.hovered_snap, Some(PhysicalRect::new(200, 200, 180, 400)));

        // 未注册（如关闭 smart_pixel_snap 时走同一路径）的新会话不会吸附像素区域。
        let mut plain = test_session_on(PhysicalRect::new(0, 0, 800, 600), 96);
        plain.on_mouse_move(PhysicalPoint::new(150, 130));
        assert_eq!(plain.hovered_snap, None);
        assert!(plain.pixel_snap_regions.is_empty());
        plain.attach_pixel_snap_regions(vec![pixel_far]);
        plain.on_mouse_move(PhysicalPoint::new(150, 130));
        assert_eq!(plain.hovered_snap, Some(pixel_far));
    }

    #[test]
    fn selection_presets_upsert_limit_panel_naming_and_apply() {
        let mut presets = Vec::new();
        assert!(
            upsert_selection_preset(&mut presets, "  ", PhysicalRect::new(0, 0, 10, 10)).is_err()
        );
        let saved = upsert_selection_preset(
            &mut presets,
            "  标题  ",
            PhysicalRect::new(10, 20, 300, 200),
        )
        .expect("save preset");
        assert_eq!(saved.name, "标题");
        assert_eq!(presets.len(), 1);
        // 同名覆盖矩形。
        upsert_selection_preset(&mut presets, "标题", PhysicalRect::new(30, 40, 100, 80))
            .expect("overwrite preset");
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].rect, PhysicalRect::new(30, 40, 100, 80));
        for i in 0..(MAX_SELECTION_PRESETS - 1) {
            upsert_selection_preset(
                &mut presets,
                &format!("P{i}"),
                PhysicalRect::new(0, 0, 100, 100),
            )
            .expect("fill preset");
        }
        assert_eq!(presets.len(), MAX_SELECTION_PRESETS);
        assert!(
            upsert_selection_preset(&mut presets, "第13个", PhysicalRect::new(0, 0, 100, 100))
                .is_err()
        );
        assert!(!remove_selection_preset(&mut presets, 99));
        assert!(remove_selection_preset(&mut presets, 0));

        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 300, 200));
        s.selection_presets = vec![SelectionPreset {
            name: "区域A".into(),
            rect: PhysicalRect::new(50, 60, 400, 300),
        }];
        let btn = s.presets_button_rect().expect("presets button");
        assert!(s.hit_presets_button(center_of(btn)));
        assert!(s.open_presets_panel());
        let layout = s.presets_panel_layout().expect("presets panel layout");
        assert!(layout.rect.x >= 0 && layout.rect.right() <= 1920);
        assert!(layout.rect.y >= 0 && layout.rect.bottom() <= 1080);
        let save = layout.save_rect.expect("save row");
        assert_eq!(
            s.hit_presets_panel(center_of(save)),
            Some(PresetsHit::SaveCurrent)
        );

        assert!(s.begin_preset_naming());
        assert_eq!(s.presets_naming.as_deref(), Some("预设 2"));
        assert!(s.presets_name_push_char('X'));
        assert!(s.presets_name_backspace());
        assert_eq!(s.presets_naming.as_deref(), Some("预设 2"));
        s.save_preset_from_naming().expect("save named preset");
        assert_eq!(s.selection_presets.len(), 2);
        assert_eq!(
            s.selection_presets[1].rect,
            PhysicalRect::new(100, 100, 300, 200)
        );
        assert!(s.presets_naming.is_none());

        let layout = s.presets_panel_layout().unwrap();
        assert_eq!(layout.rows.len(), 2);
        let row0 = &layout.rows[0];
        assert_eq!(
            s.hit_presets_panel(center_of(row0.apply_rect)),
            Some(PresetsHit::Apply(0))
        );
        assert_eq!(
            s.hit_presets_panel(center_of(row0.delete_rect)),
            Some(PresetsHit::Delete(0))
        );
        assert_eq!(
            s.apply_selection_preset(0),
            Some(PhysicalRect::new(50, 60, 400, 300))
        );
        assert_eq!(s.selection, Some(PhysicalRect::new(50, 60, 400, 300)));
        assert!(!s.presets_panel_open);

        // 完全在屏幕外的预设不可用且不改变当前选区。
        s.selection_presets.push(SelectionPreset {
            name: "屏外".into(),
            rect: PhysicalRect::new(5000, 5000, 100, 100),
        });
        assert_eq!(s.apply_selection_preset(2), None);
        assert_eq!(s.selection, Some(PhysicalRect::new(50, 60, 400, 300)));
        assert!(s.delete_selection_preset(1));
        assert_eq!(s.selection_presets.len(), 2);
    }

    #[test]
    fn eraser_restore_bg_toggle_and_mosaic_popup_lists_six_effects() {
        let mut s = test_session();
        s.selection = Some(PhysicalRect::new(100, 100, 800, 600));
        let _ = s.trigger_toolbar(ToolbarAction::Tool(ToolKind::Eraser));
        let bar = s.style_bar_layout().expect("eraser style bar");
        let toggle = bar
            .items
            .iter()
            .find(|it| it.widget == StyleWidget::EraserRestoreBg)
            .expect("eraser restore background toggle");
        let toggle_pt = center_of(toggle.rect);
        assert!(!s.canvas.eraser_restore_bg);
        s.trigger_style_action(StyleAction::Widget(StyleWidget::EraserRestoreBg), toggle_pt);
        assert!(s.canvas.eraser_restore_bg);
        s.trigger_style_action(StyleAction::Widget(StyleWidget::EraserRestoreBg), toggle_pt);
        assert!(!s.canvas.eraser_restore_bg);

        let _ = s.trigger_toolbar(ToolbarAction::Tool(ToolKind::Mosaic));
        let bar = s.style_bar_layout().expect("mosaic style bar");
        let pill = bar
            .items
            .iter()
            .find(|it| it.widget == StyleWidget::MosaicEffectPill)
            .expect("mosaic effect pill");
        s.trigger_style_action(
            StyleAction::Widget(StyleWidget::MosaicEffectPill),
            center_of(pill.rect),
        );
        assert_eq!(s.style_popover, StylePopover::MosaicEffect);
        let selected_pt = match s.popup_layout().expect("mosaic popup layout") {
            PopupLayout::MosaicEffects { rect, items } => {
                assert_eq!(items.len(), MosaicEffect::ALL.len());
                let effects: Vec<MosaicEffect> = items.iter().map(|(e, _)| *e).collect();
                assert_eq!(effects, MosaicEffect::ALL.to_vec());
                assert!(rect.x >= 0 && rect.right() <= 1920);
                assert!(rect.y >= 0 && rect.bottom() <= 1080);
                let target = items
                    .iter()
                    .find(|(e, _)| *e == MosaicEffect::Brightness)
                    .expect("brightness effect item");
                let tp = center_of(target.1);
                assert_eq!(
                    s.hit_style_bar(tp),
                    Some(StyleAction::SelectMosaicEffect(MosaicEffect::Brightness))
                );
                tp
            }
            _ => panic!("expected mosaic effects popup"),
        };
        s.trigger_style_action(
            StyleAction::SelectMosaicEffect(MosaicEffect::Brightness),
            selected_pt,
        );
        assert_eq!(s.canvas.mosaic_effect, MosaicEffect::Brightness);
        assert_eq!(s.style_popover, StylePopover::None);
    }
}
