//! 共享标注数据模型：工具/样式枚举、标注图元、文本与标签编辑态、调色板。
//!
//! 本模块只含纯数据与纯函数，不依赖任何平台 API；Windows 壳层直接复用，
//! macOS 标注编辑器使用同一模型。渲染、命中测试等需要平台文本测量的逻辑留在各平台壳层。

use pureshot_core::{PhysicalPoint, PhysicalRect, Rgba};

use super::{MosaicEffect, StrokeMode};

/// 12pt 在 96 DPI 下对应 16 物理像素；按点击所在显示器缩放换算，上限对应 48pt@300%。
pub const LABEL_DEFAULT_FONT_PT: u32 = 12;

/// pt → 物理像素。范围与配置、滑块保持一致（8–48pt，10–192px）。
pub fn label_pt_to_px(pt: u32, scale: f32) -> u32 {
    ((pt.clamp(8, 48) as f32) * 4.0 / 3.0 * scale.clamp(1.0, 3.0))
        .round()
        .clamp(10.0, 192.0) as u32
}

pub fn label_px_to_pt(px: u32, scale: f32) -> u32 {
    (px as f32 * 3.0 / 4.0 / scale.clamp(1.0, 3.0))
        .round()
        .clamp(8.0, 48.0) as u32
}

pub const COLOR_PALETTE: [Rgba; 6] = [
    Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
    Rgba::new(0xE5, 0xC1, 0x58, 0xFF),
    Rgba::new(0x68, 0xAD, 0x64, 0xFF),
    Rgba::new(0x5D, 0x92, 0xE8, 0xFF),
    Rgba::new(0x1F, 0x23, 0x29, 0xFF),
    Rgba::new(0xFF, 0xFF, 0xFF, 0xFF),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Shape,
    Pen,
    Arrow,
    /// 直线：拖拽两个端点即提交，不进入连续折线态。
    Line,
    /// 折线：拖拽即直线，原地单击可连续点选折角。
    Polyline,
    Text,
    Label,
    Watermark,
    Step,
    Mosaic,
    Eraser,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeKind {
    Rect,
    Ellipse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineStyle {
    Solid,
    Dash,
    Dot,
    DashDot,
    DashDotDot,
}

impl LineStyle {
    pub const ALL: [Self; 5] = [
        Self::Solid,
        Self::Dash,
        Self::Dot,
        Self::DashDot,
        Self::DashDotDot,
    ];

    /// 返回按线宽归一化的虚线周期模式（偶数位实、奇数位空）。
    pub fn pattern(self) -> &'static [f32] {
        match self {
            Self::Solid => &[],
            Self::Dash => &[3.6, 2.2],
            Self::Dot => &[1.1, 1.9],
            Self::DashDot => &[3.6, 1.8, 1.1, 1.8],
            Self::DashDotDot => &[3.6, 1.6, 1.1, 1.6, 1.1, 1.6],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrowStyle {
    OpenSingle,
    OpenDouble,
    FilledSingle,
    FilledDouble,
    Tapered,
    Dimension,
    DimensionArrow,
}

impl ArrowStyle {
    pub const ALL: [Self; 7] = [
        Self::OpenSingle,
        Self::OpenDouble,
        Self::FilledSingle,
        Self::FilledDouble,
        Self::Tapered,
        Self::Dimension,
        Self::DimensionArrow,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepFormat {
    Arabic,
    Roman,
    LowerAlpha,
    UpperAlpha,
    Chinese,
}

impl StepFormat {
    pub const ALL: [Self; 5] = [
        Self::Arabic,
        Self::Roman,
        Self::LowerAlpha,
        Self::UpperAlpha,
        Self::Chinese,
    ];

    pub const fn preview_label(self) -> &'static str {
        match self {
            Self::Arabic => "1.2.3",
            Self::Roman => "I.II.III",
            Self::LowerAlpha => "a.b.c",
            Self::UpperAlpha => "A.B.C",
            Self::Chinese => "一.二.",
        }
    }

    pub fn format_value(self, n: u32) -> String {
        let n = n.max(1);
        match self {
            Self::Arabic => n.to_string(),
            Self::Roman => to_roman(n),
            Self::LowerAlpha => to_alpha(n, b'a'),
            Self::UpperAlpha => to_alpha(n, b'A'),
            Self::Chinese => to_chinese(n),
        }
    }
}

fn to_roman(mut n: u32) -> String {
    const TABLE: &[(u32, &str)] = &[
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(v, sym) in TABLE {
        while n >= v {
            out.push_str(sym);
            n -= v;
        }
    }
    out
}

fn to_alpha(n: u32, base: u8) -> String {
    let idx = (n - 1) % 26;
    ((base + idx as u8) as char).to_string()
}

fn to_chinese(n: u32) -> String {
    const DIGITS: &[&str] = &["", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    if n < 10 {
        return DIGITS[n as usize].into();
    }
    if n < 20 {
        return format!("十{}", DIGITS[(n - 10) as usize]);
    }
    if n < 100 {
        return format!(
            "{}十{}",
            DIGITS[(n / 10) as usize],
            DIGITS[(n % 10) as usize]
        );
    }
    n.to_string()
}

/// 文字编辑态数据。字段跨 crate 公开以支持壳层构造与编辑态读写；
/// 文本和样式仍应经 `AnnotationCanvas` 方法修改，避免绕过 mask 上限守卫。
#[derive(Debug, Clone)]
pub struct TextEdit {
    pub anchor: PhysicalPoint,
    pub pos: PhysicalPoint,
    pub text: String,
    pub color: Rgba,
    pub font_size: u32,
    pub bold: bool,
    pub italic: bool,
    pub outline: bool,
}

impl TextEdit {
    /// 壳层只读取 IME 定位所需字段；文本和样式只能经 `AnnotationCanvas` 方法修改，避免绕过 mask 上限守卫。
    pub fn pos(&self) -> PhysicalPoint {
        self.pos
    }

    pub fn font_size(&self) -> u32 {
        self.font_size
    }
}

/// 标签文字编辑态：圆点位置即点击处，方框与尾巴由共享几何推导。
#[derive(Debug, Clone)]
pub struct LabelEdit {
    pub dot: PhysicalPoint,
    pub text: String,
    pub color: Rgba,
    pub box_color: Rgba,
    pub font_px: u32,
    /// 双击已有标签时记录原 Z 序位置；新建标签为 `None`。
    pub editing_index: Option<usize>,
}

impl LabelEdit {
    pub fn dot(&self) -> PhysicalPoint {
        self.dot
    }

    pub fn font_px(&self) -> u32 {
        self.font_px
    }
}

#[derive(Debug, Clone)]
pub struct PolylineDraft {
    pub points: Vec<PhysicalPoint>,
    pub preview: PhysicalPoint,
    pub color: Rgba,
    pub thickness: f32,
    pub line_style: LineStyle,
    pub dragging_segment: bool,
    pub drag_start: PhysicalPoint,
}

#[derive(Debug, Clone)]
pub enum Annotation {
    Shape {
        kind: ShapeKind,
        rect: PhysicalRect,
        color: Rgba,
        thickness: f32,
        line_style: LineStyle,
        filled: bool,
        corner_radius: f32,
    },
    Arrow {
        start: PhysicalPoint,
        end: PhysicalPoint,
        control: Option<PhysicalPoint>,
        color: Rgba,
        thickness: f32,
        style: ArrowStyle,
    },
    Polyline {
        points: Vec<PhysicalPoint>,
        /// 与每条相邻线段一一对应的二次贝塞尔控制点（`None` 表示笔直直线，`Some` 表示拖拽弯曲后的平滑曲线）。
        controls: Vec<Option<PhysicalPoint>>,
        color: Rgba,
        thickness: f32,
        line_style: LineStyle,
    },
    Pen {
        points: Vec<PhysicalPoint>,
        color: Rgba,
        thickness: f32,
        line_style: LineStyle,
    },
    Text {
        pos: PhysicalPoint,
        text: String,
        color: Rgba,
        font_size: u32,
        bold: bool,
        italic: bool,
        outline: bool,
    },
    /// 圆点＋三角尾巴＋圆角文字框的标签；`dot` 为圆点中心。
    Label {
        dot: PhysicalPoint,
        text: String,
        color: Rgba,
        box_color: Rgba,
        font_px: u32,
    },
    Step {
        center: PhysicalPoint,
        number: u32,
        format: StepFormat,
        color: Rgba,
        size: u32,
    },
    Mosaic {
        mode: StrokeMode,
        rect: PhysicalRect,
        points: Vec<PhysicalPoint>,
        brush_radius: f32,
        effect: MosaicEffect,
        strength: u32,
    },
    Watermark {
        text: String,
        color: Rgba,
        font_size: u32,
        opacity: u8,
        angle_deg: i32,
        spacing: u32,
        offset_x: i32,
        offset_y: i32,
    },
}
