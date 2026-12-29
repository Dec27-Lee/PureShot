//! 矢量标注画布状态机模块。
//!
//! 职责划分：
//! - mod.rs：定义全部标注图元与样式枚举、画布编辑状态（形状/画笔/箭头/折线/文本/水印/序号/马赛克/橡皮擦）、
//!   撤销/重做栈以及供增量渲染使用的内容指纹；
//! - [draw]：负责所有矢量几何、虚线相位、高斯模糊/马赛克、DirectWrite 文字描边及双线性旋转水印的软件光栅化。

mod d2d;
mod draw;

pub use d2d::release_d2d_cache;
pub use draw::{
    dist_to_quad_bezier, quad_bezier_midpoint, quad_control_from_midpoint, snap_45_degrees,
};
pub use pureshot_ui::canvas::model::*;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use pureshot_core::{CapturedFrame, PhysicalPoint, PhysicalRect, Rgba};

use crate::text::CanvasTextMetrics;

use self::draw::{
    dist_to_segment, draw_annotation, draw_restore_annotation, draw_spotlight_union,
    draw_styled_segment, draw_text_label, quad_bezier_bounds, SpotlightMask,
};
const DEFAULT_COLOR: Rgba = Rgba::new(0xD9, 0x4B, 0x38, 0xFF);
const DEFAULT_WATERMARK_COLOR: Rgba = Rgba::new(0x88, 0x90, 0x9E, 0xFF);
const PEN_HIGHLIGHT_ALPHA: u8 = HIGHLIGHT_ALPHA;
const PEN_HIGHLIGHT_THICKNESS: f32 = 20.0;
pub(super) const WHITE: Rgba = Rgba::new(0xFF, 0xFF, 0xFF, 0xFF);
/// 标签几何全部取自飞书 8.12.4 截图实测（1636×970 原图），单位为物理像素。
pub(super) const LABEL_DOT_RADIUS: i32 = 5;
pub(super) const LABEL_DOT_GAP: i32 = 4;
pub(super) const LABEL_TAIL_WIDTH: i32 = 9;
pub(super) const LABEL_TAIL_HALF_HEIGHT: i32 = 9;
pub(super) const LABEL_BOX_PADDING_X: i32 = 15;
pub(super) const LABEL_BOX_PADDING_Y: i32 = 18;
pub(super) const LABEL_BOX_RADIUS: f32 = 6.0;
pub(super) const LABEL_SELECTION_MARGIN: i32 = 14;
pub(super) const LABEL_SELECTION_STROKE: f32 = 2.0;
pub(super) const LABEL_SELECTION_RADIUS: f32 = 10.0;
/// 默认标签文字框底色：纯黑，文字用主颜色形成高对比。
pub(super) const LABEL_BOX_COLOR: Rgba = Rgba::new(0x00, 0x00, 0x00, 0xFF);
pub(super) const LABEL_SELECTION_COLOR: Rgba = Rgba::new(0x5D, 0x92, 0xF0, 0xFF);

pub use pureshot_ui::canvas::{MosaicEffect, StrokeMode};

fn compute_text_edit_pos(
    anchor: PhysicalPoint,
    font_size: u32,
    bold: bool,
    italic: bool,
) -> PhysicalPoint {
    let (ox, oy) = crate::text::measure_text_caret_offset(font_size as i32, bold, italic);
    PhysicalPoint::new(anchor.x - ox, anchor.y - oy)
}

/// 标签几何：圆点、三角尾巴、圆角文字框与选中框全部由圆点位置和文字测量推导。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LabelGeometry {
    pub dot: PhysicalRect,
    pub tail: [PhysicalPoint; 3],
    pub text: PhysicalRect,
    pub box_rect: PhysicalRect,
    /// 圆点、尾巴和文字框的可见并集，不含选中外扩边距。
    pub content: PhysicalRect,
    pub selection: PhysicalRect,
    pub clipped: bool,
}

/// 软件、D2D 和命中测试共用同一套标签几何；测量闭包允许 D2D 直接借用 factory，避免缓存重入。
pub(super) fn label_geometry(
    dot: PhysicalPoint,
    text: &str,
    font_px: u32,
    measure: &dyn Fn(&str, i32, bool, bool) -> CanvasTextMetrics,
) -> LabelGeometry {
    let font = font_px.max(10).min(i32::MAX as u32) as i32;
    let content = measure(text, font, false, false);
    let text_w = content.mask_width.max(1);
    let text_h = content.mask_height.max(1);
    let box_w = text_w + LABEL_BOX_PADDING_X * 2;
    let box_h = (text_h + LABEL_BOX_PADDING_Y * 2).max(LABEL_TAIL_HALF_HEIGHT * 2);
    let box_left = dot.x + LABEL_DOT_RADIUS + LABEL_DOT_GAP + LABEL_TAIL_WIDTH;
    let box_top = dot.y - box_h / 2;
    let box_rect = PhysicalRect::new(box_left, box_top, box_w as u32, box_h as u32);
    let text_rect = PhysicalRect::new(
        box_left + (box_w - text_w) / 2,
        box_top + (box_h - text_h) / 2,
        text_w as u32,
        text_h as u32,
    );
    let dot_rect = PhysicalRect::new(
        dot.x - LABEL_DOT_RADIUS,
        dot.y - LABEL_DOT_RADIUS,
        (LABEL_DOT_RADIUS * 2) as u32,
        (LABEL_DOT_RADIUS * 2) as u32,
    );
    let tail = [
        PhysicalPoint::new(box_left - LABEL_TAIL_WIDTH, dot.y),
        PhysicalPoint::new(box_left, dot.y - LABEL_TAIL_HALF_HEIGHT),
        PhysicalPoint::new(box_left, dot.y + LABEL_TAIL_HALF_HEIGHT),
    ];
    let content_left = dot_rect.x;
    let content_right = box_rect.right();
    let content_top = box_rect
        .y
        .min(dot_rect.y)
        .min(dot.y - LABEL_TAIL_HALF_HEIGHT);
    let content_bottom = box_rect
        .bottom()
        .max(dot_rect.bottom())
        .max(dot.y + LABEL_TAIL_HALF_HEIGHT);
    let content_rect = PhysicalRect::new(
        content_left,
        content_top,
        (content_right - content_left).max(1) as u32,
        (content_bottom - content_top).max(1) as u32,
    );
    let selection = PhysicalRect::new(
        content_left - LABEL_SELECTION_MARGIN,
        content_top - LABEL_SELECTION_MARGIN,
        (content_right - content_left + LABEL_SELECTION_MARGIN * 2).max(1) as u32,
        (content_bottom - content_top + LABEL_SELECTION_MARGIN * 2).max(1) as u32,
    );
    LabelGeometry {
        dot: dot_rect,
        tail,
        text: text_rect,
        box_rect,
        content: content_rect,
        selection,
        clipped: content.clipped,
    }
}

pub(super) fn text_label_halo_color(color: Rgba, dark_alpha: u8, light_alpha: u8) -> Rgba {
    if color == WHITE {
        Rgba::new(0x18, 0x1A, 0x20, dark_alpha)
    } else {
        Rgba::new(0xFF, 0xFF, 0xFF, light_alpha)
    }
}

/// 判断点是否命中标注；文字与标签按可测量正文范围判定，其余图元按几何距离判定。
fn annotation_hit_test(item: &Annotation, pt: PhysicalPoint, radius: f32) -> bool {
    let pad = radius.round().max(8.0) as i32;
    match item {
        Annotation::Shape { rect, .. } | Annotation::Spotlight { rect, .. } => {
            pt.x >= rect.x - pad
                && pt.x <= rect.right() + pad
                && pt.y >= rect.y - pad
                && pt.y <= rect.bottom() + pad
        }
        Annotation::Mosaic {
            mode,
            rect,
            points,
            brush_radius,
            ..
        }
        | Annotation::Restore {
            mode,
            rect,
            points,
            brush_radius,
        } => match mode {
            StrokeMode::Rect => {
                pt.x >= rect.x - pad
                    && pt.x <= rect.right() + pad
                    && pt.y >= rect.y - pad
                    && pt.y <= rect.bottom() + pad
            }
            StrokeMode::Brush => points.iter().any(|p| {
                let dx = (pt.x - p.x) as f32;
                let dy = (pt.y - p.y) as f32;
                let lim = brush_radius + radius;
                dx * dx + dy * dy <= lim * lim
            }),
        },
        Annotation::Arrow {
            start,
            end,
            control,
            ..
        } => dist_to_quad_bezier(pt, *start, *control, *end) <= radius.max(10.0),
        Annotation::Polyline {
            points, controls, ..
        } => points.windows(2).enumerate().any(|(idx, w)| {
            let ctrl = controls.get(idx).copied().flatten();
            dist_to_quad_bezier(pt, w[0], ctrl, w[1]) <= radius.max(10.0)
        }),
        Annotation::Pen { points, .. } => points
            .windows(2)
            .any(|w| dist_to_segment(pt, w[0], w[1]) <= radius.max(10.0)),
        Annotation::Text {
            pos,
            text,
            font_size,
            bold,
            italic,
            ..
        } => {
            let measure = |text: &str, px: i32, bold: bool, italic: bool| {
                crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
            };
            let geometry = text_geometry(*pos, text, *font_size, *bold, *italic, &measure);
            let rect = geometry;
            pt.x >= rect.x - pad
                && pt.x <= rect.right() + pad
                && pt.y >= rect.y - pad
                && pt.y <= rect.bottom() + pad
        }
        Annotation::Label {
            dot, text, font_px, ..
        } => {
            let measure = |text: &str, px: i32, bold: bool, italic: bool| {
                crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
            };
            let geometry = label_geometry(*dot, text, *font_px, &measure);
            pt.x >= geometry.content.x - pad
                && pt.x <= geometry.content.right() + pad
                && pt.y >= geometry.content.y - pad
                && pt.y <= geometry.content.bottom() + pad
        }
        Annotation::Step { center, size, .. } => {
            let r = *size as f32 * 0.5 + radius.max(6.0);
            let dx = (pt.x - center.x) as f32;
            let dy = (pt.y - center.y) as f32;
            dx * dx + dy * dy <= r * r
        }
        Annotation::Watermark { .. } => false,
    }
}

/// 判断标注是否与矩形区域相交；文字与标签按可测量正文范围判定。
fn annotation_intersects_rect(item: &Annotation, area: PhysicalRect) -> bool {
    match item {
        Annotation::Shape { rect, .. } | Annotation::Spotlight { rect, .. } => {
            rect.intersect(&area).is_some()
        }
        Annotation::Mosaic {
            mode, rect, points, ..
        }
        | Annotation::Restore {
            mode, rect, points, ..
        } => match mode {
            StrokeMode::Rect => rect.intersect(&area).is_some(),
            StrokeMode::Brush => points.iter().any(|&p| area.contains(p)),
        },
        Annotation::Arrow {
            start,
            end,
            control,
            ..
        } => quad_bezier_bounds(*start, *control, *end)
            .intersect(&area)
            .is_some(),
        Annotation::Polyline {
            points, controls, ..
        } => {
            points.windows(2).enumerate().any(|(idx, w)| {
                let ctrl = controls.get(idx).copied().flatten();
                quad_bezier_bounds(w[0], ctrl, w[1])
                    .intersect(&area)
                    .is_some()
            }) || points.iter().any(|&p| area.contains(p))
        }
        Annotation::Pen { points, .. } => points.iter().any(|&p| area.contains(p)),
        Annotation::Text {
            pos,
            text,
            font_size,
            bold,
            italic,
            ..
        } => {
            let measure = |text: &str, px: i32, bold: bool, italic: bool| {
                crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
            };
            let rect = text_geometry(*pos, text, *font_size, *bold, *italic, &measure);
            rect.intersect(&area).is_some()
        }
        Annotation::Label {
            dot, text, font_px, ..
        } => {
            let measure = |text: &str, px: i32, bold: bool, italic: bool| {
                crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
            };
            label_geometry(*dot, text, *font_px, &measure)
                .content
                .intersect(&area)
                .is_some()
        }
        Annotation::Step { center, size, .. } => {
            let r = (*size / 2) as i32;
            PhysicalRect::new(center.x - r, center.y - r, *size, *size)
                .intersect(&area)
                .is_some()
        }
        Annotation::Watermark { .. } => false,
    }
}

pub struct AnnotationCanvas {
    pub items: Vec<Annotation>,
    /// 快照式重做栈：每项保存一份 items 快照与当时的 next_step。
    pub redo_stack: Vec<(Vec<Annotation>, u32)>,
    undo_history: Vec<(Vec<Annotation>, u32)>,
    pub active_tool: Option<ToolKind>,
    pub draft: Option<Annotation>,
    pub polyline_draft: Option<PolylineDraft>,
    pub editing_text: Option<TextEdit>,
    pub label_edit: Option<LabelEdit>,
    pub editing_watermark: bool,
    pub eraser_rect: Option<PhysicalRect>,
    pub palette: [Rgba; 6],
    pub color: Rgba,
    pub thickness: f32,
    pub pen_highlight: bool,
    pub(crate) pen_highlight_thickness: f32,
    pub shape_kind: ShapeKind,
    pub shape_filled: bool,
    pub shape_corner_radius: u32,
    /// 区域高亮聚光灯遮罩不透明度（百分比，5–100）。
    pub highlight_opacity: u8,
    pub line_style: LineStyle,
    pub arrow_style: ArrowStyle,
    pub text_size: u32,
    pub text_bold: bool,
    pub text_italic: bool,
    pub text_outline: bool,
    pub text_background: bool,
    pub text_underline: bool,
    /// 标签字号以 pt 为源，按 `label_scale`（点击/选中所在显示器缩放）换算成物理像素。
    pub label_font_pt: u32,
    /// 标签文字框底色，独立于主颜色记忆。
    pub label_box_color: Rgba,
    pub label_scale: f32,
    pub watermark_text: String,
    pub watermark_color: Rgba,
    pub watermark_size: u32,
    pub watermark_opacity: u8,
    pub watermark_angle: i32,
    pub watermark_spacing: u32,
    pub step_format: StepFormat,
    pub step_size: u32,
    pub next_step: u32,
    pub mosaic_mode: StrokeMode,
    pub mosaic_effect: MosaicEffect,
    pub mosaic_strength: u32,
    pub mosaic_brush_size: u32,
    pub eraser_mode: StrokeMode,
    pub eraser_size: u32,
    /// 橡皮擦是否切换为「背景还原」模式：擦除结果写回原始底图像素（`Annotation::Restore`），
    /// 而不是删除整条标注图元。
    pub eraser_restore_bg: bool,
    last_drawn_index: Option<usize>,
    last_drawn_highlight: bool,
    draft_pen_highlight: bool,
}

impl Default for AnnotationCanvas {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            redo_stack: Vec::new(),
            undo_history: Vec::new(),
            active_tool: None,
            draft: None,
            polyline_draft: None,
            editing_text: None,
            label_edit: None,
            editing_watermark: false,
            eraser_rect: None,
            palette: COLOR_PALETTE,
            color: DEFAULT_COLOR,
            thickness: 6.0,
            pen_highlight: false,
            pen_highlight_thickness: PEN_HIGHLIGHT_THICKNESS,
            shape_kind: ShapeKind::Rect,
            shape_filled: false,
            shape_corner_radius: 0,
            highlight_opacity: HIGHLIGHT_DEFAULT_OPACITY,
            line_style: LineStyle::Solid,
            arrow_style: ArrowStyle::OpenSingle,
            text_size: 50,
            text_bold: true,
            text_italic: false,
            text_outline: true,
            text_background: false,
            text_underline: false,
            label_font_pt: LABEL_DEFAULT_FONT_PT,
            label_box_color: LABEL_BOX_COLOR,
            label_scale: 1.0,
            watermark_text: "仅供内部使用".into(),
            watermark_color: DEFAULT_WATERMARK_COLOR,
            watermark_size: 24,
            watermark_opacity: 28,
            watermark_angle: -30,
            watermark_spacing: 90,
            step_format: StepFormat::Arabic,
            step_size: 36,
            next_step: 1,
            mosaic_mode: StrokeMode::Rect,
            mosaic_effect: MosaicEffect::Pixelate,
            mosaic_strength: 14,
            mosaic_brush_size: 24,
            eraser_mode: StrokeMode::Brush,
            eraser_size: 16,
            eraser_restore_bg: false,
            last_drawn_index: None,
            last_drawn_highlight: false,
            draft_pen_highlight: false,
        }
    }
}

pub(super) fn canvas_text_is_clipped(text: &str, font_size: u32, bold: bool, italic: bool) -> bool {
    let font_px = font_size.max(10).min(i32::MAX as u32) as i32;
    crate::text::measure_canvas_text_metrics_px(text, font_px, bold, italic).clipped
}

fn text_edit_candidate_is_clipped(text: &str, font_size: u32, bold: bool, italic: bool) -> bool {
    // 编辑态实际光栅化的是「正文＋光标」；正文单独检查也覆盖标签背景的测量。
    canvas_text_is_clipped(text, font_size, bold, italic)
        || canvas_text_is_clipped(&format!("{text}|"), font_size, bold, italic)
}

/// 标签编辑器同样先光栅化「正文＋光标」，两侧都不得越过 mask 上限。
fn label_edit_candidate_is_clipped(text: &str, font_px: u32) -> bool {
    let px = font_px.max(10).min(i32::MAX as u32) as i32;
    crate::text::measure_canvas_text_metrics_px(text, px, false, false).clipped
        || crate::text::measure_canvas_text_metrics_px(&format!("{text}|"), px, false, false)
            .clipped
}

/// 普通文字图元（无背景）的正文区域。
fn text_geometry(
    pos: PhysicalPoint,
    text: &str,
    font_size: u32,
    bold: bool,
    italic: bool,
    measure: &dyn Fn(&str, i32, bool, bool) -> CanvasTextMetrics,
) -> PhysicalRect {
    let font = font_size.max(10).min(i32::MAX as u32) as i32;
    let metrics = measure(text, font, bold, italic);
    PhysicalRect::new(
        pos.x,
        pos.y,
        metrics.mask_width.max(1) as u32,
        metrics.mask_height.max(1) as u32,
    )
}

pub(super) fn text_edit_is_clipped(edit: &TextEdit) -> bool {
    text_edit_candidate_is_clipped(&edit.text, edit.font_size, edit.bold, edit.italic)
}

impl AnnotationCanvas {
    pub fn is_editing_text(&self) -> bool {
        self.editing_text.is_some() || self.label_edit.is_some() || self.editing_watermark
    }

    /// 激活水印工具时若尚无水印则立即创建一条全选区斜铺水印，做到即点即见。
    pub fn ensure_watermark(&mut self) {
        if self
            .items
            .iter()
            .any(|item| matches!(item, Annotation::Watermark { .. }))
        {
            return;
        }
        self.push_snapshot();
        self.items.push(Annotation::Watermark {
            text: self.watermark_text.clone(),
            color: self.watermark_color,
            font_size: self.watermark_size,
            opacity: self.watermark_opacity,
            angle_deg: self.watermark_angle,
            spacing: self.watermark_spacing,
            offset_x: 0,
            offset_y: 0,
        });
    }

    fn sync_active_watermark(&mut self) {
        if let Some(Annotation::Watermark {
            text,
            color,
            font_size,
            opacity,
            angle_deg,
            spacing,
            ..
        }) = self
            .items
            .iter_mut()
            .rev()
            .find(|item| matches!(item, Annotation::Watermark { .. }))
        {
            *text = self.watermark_text.clone();
            *color = self.watermark_color;
            *font_size = self.watermark_size;
            *opacity = self.watermark_opacity;
            *angle_deg = self.watermark_angle;
            *spacing = self.watermark_spacing;
        }
    }

    pub fn set_watermark_opacity(&mut self, value: u32) {
        self.watermark_opacity = value.clamp(5, 100) as u8;
        self.ensure_watermark();
        self.sync_active_watermark();
    }

    pub fn set_watermark_spacing(&mut self, value: u32) {
        self.watermark_spacing = value.clamp(36, 240);
        self.ensure_watermark();
        self.sync_active_watermark();
    }

    pub fn cycle_watermark_angle(&mut self) {
        self.watermark_angle = match self.watermark_angle {
            -30 => -45,
            -45 => 0,
            0 => 30,
            _ => -30,
        };
        self.ensure_watermark();
        self.sync_active_watermark();
    }

    pub fn current_watermark_offset(&self) -> (i32, i32) {
        self.items
            .iter()
            .rev()
            .find_map(|item| match item {
                Annotation::Watermark {
                    offset_x, offset_y, ..
                } => Some((*offset_x, *offset_y)),
                _ => None,
            })
            .unwrap_or((0, 0))
    }

    pub fn shift_watermark_offset(&mut self, origin: (i32, i32), dx: i32, dy: i32) {
        self.ensure_watermark();
        if let Some(Annotation::Watermark {
            offset_x, offset_y, ..
        }) = self
            .items
            .iter_mut()
            .rev()
            .find(|item| matches!(item, Annotation::Watermark { .. }))
        {
            *offset_x = origin.0 + dx;
            *offset_y = origin.1 + dy;
        }
    }

    pub fn active_display_color(&self) -> Rgba {
        if self.active_tool == Some(ToolKind::Watermark) {
            self.watermark_color
        } else {
            self.color
        }
    }

    pub fn toggle_pen_highlight(&mut self) {
        let was_highlight = self.pen_highlight;
        self.pen_highlight = !was_highlight;
        // 只有关闭前最近提交的是高亮 Pen，才断开基准样式控件的追溯编辑。
        // 普通 Pen 即使数值与预设相同，往返开关也保留既有编辑关联。
        if was_highlight && self.last_drawn_highlight {
            self.set_last_drawn_index(None);
        }
    }

    fn set_last_drawn_index(&mut self, index: Option<usize>) {
        self.last_drawn_index = index;
        self.last_drawn_highlight = false;
    }

    fn pen_highlight_edit_locked(&self) -> bool {
        self.active_tool == Some(ToolKind::Pen)
            && (self.pen_highlight || self.draft_pen_highlight || self.last_drawn_highlight)
    }

    fn pen_draw_style(&self) -> (Rgba, f32) {
        if self.pen_highlight {
            (
                Rgba::new(
                    self.color.r,
                    self.color.g,
                    self.color.b,
                    PEN_HIGHLIGHT_ALPHA,
                ),
                self.pen_highlight_thickness,
            )
        } else {
            (self.color, self.thickness)
        }
    }

    pub fn is_drawing_polyline(&self) -> bool {
        self.polyline_draft.is_some()
    }

    /// 返回当前工具为折线且刚刚提交的活动折线顶点列表（供画布拖拽微调顶点或整体平移）。
    pub fn active_polyline(&self) -> Option<&[PhysicalPoint]> {
        self.active_polyline_with_controls().map(|(pts, _)| pts)
    }

    /// 返回当前活动折线的顶点与每段可选二次贝塞尔控制点列表。
    pub fn active_polyline_with_controls(
        &self,
    ) -> Option<(&[PhysicalPoint], &[Option<PhysicalPoint>])> {
        if !matches!(self.active_tool, Some(ToolKind::Line | ToolKind::Polyline))
            || self.polyline_draft.is_some()
        {
            return None;
        }
        match self.last_drawn_index.and_then(|i| self.items.get(i)) {
            Some(Annotation::Polyline {
                points, controls, ..
            }) if points.len() >= 2 => Some((points.as_slice(), controls.as_slice())),
            _ => None,
        }
    }

    /// 点击画布上任意已有折线/直线时将其重新选中，并同步样式条颜色、粗细与线型。
    pub fn select_polyline_at(&mut self, pt: PhysicalPoint) -> bool {
        let Some(idx) = self.items.iter().rposition(|item| match item {
            Annotation::Polyline {
                points,
                controls,
                thickness,
                ..
            } => {
                let tol = (*thickness * 0.5 + 8.0).max(11.0);
                points.windows(2).enumerate().any(|(seg_idx, w)| {
                    let ctrl = controls.get(seg_idx).copied().flatten();
                    dist_to_quad_bezier(pt, w[0], ctrl, w[1]) <= tol
                })
            }
            _ => false,
        }) else {
            return false;
        };
        self.set_last_drawn_index(Some(idx));
        if let Annotation::Polyline {
            color,
            thickness,
            line_style,
            ..
        } = &self.items[idx]
        {
            self.color = *color;
            self.thickness = *thickness;
            self.line_style = *line_style;
        }
        true
    }

    pub fn update_active_polyline_vertex(&mut self, index: usize, pt: PhysicalPoint) {
        if let Some(Annotation::Polyline {
            points, controls, ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            if let Some(&old) = points.get(index) {
                let dx = pt.x - old.x;
                let dy = pt.y - old.y;
                points[index] = pt;
                // 移动弯曲折线的端点时同步半幅平移相邻段控制点，保持曲率平滑自然。
                if index > 0 {
                    if let Some(Some(c)) = controls.get_mut(index - 1) {
                        *c = PhysicalPoint::new(c.x + dx / 2, c.y + dy / 2);
                    }
                }
                if let Some(Some(c)) = controls.get_mut(index) {
                    *c = PhysicalPoint::new(c.x + dx / 2, c.y + dy / 2);
                }
            }
        }
    }

    /// 更新当前活动折线第 `seg_index` 段的二次贝塞尔控制点（支持把直线拖拽变为平滑曲线）。
    pub fn update_active_polyline_curve(
        &mut self,
        seg_index: usize,
        control: Option<PhysicalPoint>,
    ) {
        if let Some(Annotation::Polyline {
            points, controls, ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            let seg_count = points.len().saturating_sub(1);
            if controls.len() < seg_count {
                controls.resize(seg_count, None);
            }
            if let Some(slot) = controls.get_mut(seg_index) {
                *slot = control;
            }
        }
    }

    pub fn translate_active_polyline(
        &mut self,
        origin_pts: &[PhysicalPoint],
        origin_controls: &[Option<PhysicalPoint>],
        dx: i32,
        dy: i32,
        bounds: PhysicalRect,
    ) {
        if let Some(Annotation::Polyline {
            points, controls, ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            if points.len() != origin_pts.len() || origin_pts.is_empty() {
                return;
            }
            let min_x = origin_pts.iter().map(|p| p.x).min().unwrap_or(0);
            let max_x = origin_pts.iter().map(|p| p.x).max().unwrap_or(0);
            let min_y = origin_pts.iter().map(|p| p.y).min().unwrap_or(0);
            let max_y = origin_pts.iter().map(|p| p.y).max().unwrap_or(0);
            let clamped_dx = dx.clamp(bounds.x - min_x, (bounds.right() - 1) - max_x);
            let clamped_dy = dy.clamp(bounds.y - min_y, (bounds.bottom() - 1) - max_y);
            for (dst, &orig) in points.iter_mut().zip(origin_pts) {
                *dst = PhysicalPoint::new(orig.x + clamped_dx, orig.y + clamped_dy);
            }
            let seg_count = points.len().saturating_sub(1);
            if controls.len() < seg_count {
                controls.resize(seg_count, None);
            }
            for (dst, &orig_c) in controls.iter_mut().zip(origin_controls) {
                *dst = orig_c.map(|c| PhysicalPoint::new(c.x + clamped_dx, c.y + clamped_dy));
            }
        }
    }

    /// 开始或追加折线顶点（参考 PixPin：连续左键定点，支持按住 Shift 45°/正交吸附）。
    pub fn click_polyline_point(&mut self, pt: PhysicalPoint, snap_angle: bool) {
        self.commit_text();
        if let Some(d) = self.polyline_draft.as_mut() {
            let anchor = *d.points.last().unwrap_or(&pt);
            let target = if snap_angle {
                snap_45_degrees(anchor, pt)
            } else {
                pt
            };
            let dx = target.x - anchor.x;
            let dy = target.y - anchor.y;
            if dx * dx + dy * dy >= 9 {
                d.points.push(target);
            }
            d.preview = target;
            d.dragging_segment = true;
            d.drag_start = pt;
        } else {
            self.polyline_draft = Some(PolylineDraft {
                points: vec![pt],
                preview: pt,
                color: self.color,
                thickness: self.thickness,
                line_style: self.line_style,
                dragging_segment: true,
                drag_start: pt,
            });
            self.set_last_drawn_index(None);
        }
    }

    pub fn update_polyline_preview(&mut self, pt: PhysicalPoint, snap_angle: bool) {
        if let Some(d) = self.polyline_draft.as_mut() {
            if let Some(&anchor) = d.points.last() {
                d.preview = if snap_angle {
                    snap_45_degrees(anchor, pt)
                } else {
                    pt
                };
            }
        }
    }

    /// 松开左键时的分流交互：
    /// - 按压并拖动超过 10px 后松开：落定终点并立即结束提交（不再停留在连续折线预览态）；
    /// - 原地单击松开：保留实时橡皮筋预览，可继续点击无限折角，直至右键/双击/Enter 结束。
    pub fn release_polyline_drag(&mut self, pt: PhysicalPoint, snap_angle: bool) {
        let mut should_commit = false;
        if let Some(d) = self.polyline_draft.as_mut() {
            if let Some(&anchor) = d.points.last() {
                let target = if snap_angle {
                    snap_45_degrees(anchor, pt)
                } else {
                    pt
                };
                d.preview = target;
                if d.dragging_segment {
                    d.dragging_segment = false;
                    let mdx = pt.x - d.drag_start.x;
                    let mdy = pt.y - d.drag_start.y;
                    let adx = target.x - anchor.x;
                    let ady = target.y - anchor.y;
                    if mdx * mdx + mdy * mdy >= 100 && adx * adx + ady * ady >= 16 {
                        d.points.push(target);
                        should_commit = true;
                    }
                }
            }
        }
        if should_commit {
            self.commit_polyline();
        } else if self.active_tool == Some(ToolKind::Line) {
            // 直线只支持拖拽两个端点；原地单击不进入连续折线态。
            self.polyline_draft = None;
        }
    }

    /// 撤回折线绘制中的上一个折点（若仅剩起点则取消草稿）。
    pub fn pop_polyline_vertex(&mut self) -> bool {
        let Some(d) = self.polyline_draft.as_mut() else {
            return false;
        };
        if d.points.len() > 1 {
            d.points.pop();
        } else {
            self.polyline_draft = None;
        }
        true
    }

    /// 结束当前折线绘制并提交为正式标注（不足 2 个顶点时直接丢弃）。
    pub fn commit_polyline(&mut self) -> bool {
        let Some(d) = self.polyline_draft.take() else {
            return false;
        };
        if d.points.len() >= 2 {
            self.push_snapshot();
            let seg_count = d.points.len() - 1;
            self.items.push(Annotation::Polyline {
                points: d.points,
                controls: vec![None; seg_count],
                color: d.color,
                thickness: d.thickness,
                line_style: d.line_style,
            });
            self.set_last_drawn_index(Some(self.items.len() - 1));
            true
        } else {
            false
        }
    }

    pub fn cancel_polyline(&mut self) -> bool {
        self.polyline_draft.take().is_some()
    }

    fn active_stroke_thickness(&self) -> f32 {
        if self.active_tool == Some(ToolKind::Pen) && self.pen_highlight {
            self.pen_highlight_thickness
        } else {
            self.thickness
        }
    }

    pub fn current_size_value(&self) -> u32 {
        match self.active_tool {
            Some(ToolKind::Text) => self.text_size,
            Some(ToolKind::Label) => self.label_font_pt,
            Some(ToolKind::Watermark) => self.watermark_size,
            Some(ToolKind::Step) => self.step_size,
            Some(ToolKind::Mosaic) => self.mosaic_brush_size,
            Some(ToolKind::Eraser) => self.eraser_size,
            _ => self.active_stroke_thickness().round() as u32,
        }
    }

    /// 当前标签字号对应的物理像素（由 pt 和所在显示器缩放推导）。
    pub(crate) fn label_font_px(&self) -> u32 {
        label_pt_to_px(self.label_font_pt, self.label_scale)
    }

    pub fn set_shape_kind(&mut self, kind: ShapeKind) {
        self.shape_kind = kind;
        let highlight = self.active_tool == Some(ToolKind::Highlight);
        match self.last_drawn_index.and_then(|i| self.items.get_mut(i)) {
            Some(Annotation::Shape { kind: k, .. }) if !highlight => *k = kind,
            Some(Annotation::Spotlight { kind: k, .. }) if highlight => *k = kind,
            _ => {}
        }
    }

    pub fn toggle_shape_filled(&mut self) {
        self.shape_filled = !self.shape_filled;
        if let Some(Annotation::Shape { filled, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *filled = self.shape_filled;
        }
    }

    pub fn set_corner_radius(&mut self, value: u32) {
        let next = value.min(200);
        self.shape_corner_radius = next;
        let highlight = self.active_tool == Some(ToolKind::Highlight);
        match self.last_drawn_index.and_then(|i| self.items.get_mut(i)) {
            Some(Annotation::Shape { corner_radius, .. }) if !highlight => {
                *corner_radius = next as f32;
            }
            Some(Annotation::Spotlight { corner_radius, .. }) if highlight => {
                *corner_radius = next as f32;
            }
            _ => {}
        }
    }

    /// 设置区域高亮聚光灯遮罩不透明度（百分比，5–100）；高亮工具激活时同步全部聚光灯。
    pub fn set_highlight_opacity(&mut self, value: u32) {
        let next = value.clamp(5, 100) as u8;
        self.highlight_opacity = next;
        if self.active_tool == Some(ToolKind::Highlight) {
            // 所有聚光灯共用一张联合遮罩，调整不透明度时同步全部聚光灯与草稿。
            for item in &mut self.items {
                if let Annotation::Spotlight { opacity, .. } = item {
                    *opacity = next;
                }
            }
            if let Some(Annotation::Spotlight { opacity, .. }) = self.draft.as_mut() {
                *opacity = next;
            }
        }
    }

    /// 将圆角调整为当前矩形的最大胶囊半径（无活动矩形时取 100）。
    pub fn set_corner_radius_full(&mut self) {
        let full = self
            .active_shape()
            .filter(|(kind, _, _)| *kind == ShapeKind::Rect)
            .map(|(_, rect, _)| (rect.width.min(rect.height) / 2).clamp(1, 200))
            .unwrap_or(100);
        self.set_corner_radius(full);
    }

    /// 滚轮平滑调整圆角半径，并同步更新刚刚绘制的矩形。
    pub fn adjust_corner_radius(&mut self, delta: i32) -> bool {
        let cur = self.shape_corner_radius as i32;
        let step = if cur < 16 {
            2
        } else if cur < 48 {
            4
        } else {
            6
        };
        let next = (cur + delta * step).clamp(0, 100) as u32;
        let changed = next != self.shape_corner_radius;
        if changed {
            self.set_corner_radius(next);
        }
        changed
    }

    /// 返回当前工具为图形/区域高亮且刚刚绘制的活动图形（用于叠加 8 点缩放控点与画布内圆角拖拽控点）。
    pub fn active_shape(&self) -> Option<(ShapeKind, PhysicalRect, f32)> {
        let highlight = match self.active_tool {
            Some(ToolKind::Shape) => false,
            Some(ToolKind::Highlight) => true,
            _ => return None,
        };
        if self.draft.is_some() {
            return None;
        }
        match self.last_drawn_index.and_then(|i| self.items.get(i)) {
            Some(Annotation::Shape {
                kind,
                rect,
                corner_radius,
                ..
            }) if !highlight => Some((*kind, *rect, *corner_radius)),
            Some(Annotation::Spotlight {
                kind,
                rect,
                corner_radius,
                ..
            }) if highlight => Some((*kind, *rect, *corner_radius)),
            _ => None,
        }
    }

    /// 更新当前活动图形的外接矩形（供画布拖拽移动或 8 点控点缩放）。
    pub fn update_active_shape_rect(&mut self, next_rect: PhysicalRect) {
        let highlight = self.active_tool == Some(ToolKind::Highlight);
        match self.last_drawn_index.and_then(|i| self.items.get_mut(i)) {
            Some(Annotation::Shape { rect, .. }) if !highlight => *rect = next_rect,
            Some(Annotation::Spotlight { rect, .. }) if highlight => *rect = next_rect,
            _ => {}
        }
    }

    /// 点击画布上任意已有形状/聚光灯高亮将其重新选中并同步样式。
    pub fn select_shape_at(&mut self, pt: PhysicalPoint) -> Option<PhysicalRect> {
        let highlight = self.active_tool == Some(ToolKind::Highlight);
        let idx = self.items.iter().rposition(|item| {
            if highlight {
                match item {
                    Annotation::Spotlight { kind, rect, .. } => {
                        shape_hit_for_select(*kind, *rect, 0.0, true, pt)
                    }
                    _ => false,
                }
            } else {
                match item {
                    Annotation::Shape {
                        kind,
                        rect,
                        thickness,
                        filled,
                        ..
                    } => shape_hit_for_select(*kind, *rect, *thickness, *filled, pt),
                    _ => false,
                }
            }
        })?;
        self.set_last_drawn_index(Some(idx));
        if highlight {
            if let Annotation::Spotlight {
                kind,
                rect,
                corner_radius,
                opacity,
            } = &self.items[idx]
            {
                self.shape_kind = *kind;
                self.shape_corner_radius = corner_radius.round().clamp(0.0, 200.0) as u32;
                self.highlight_opacity = *opacity;
                return Some(*rect);
            }
            return None;
        }
        if let Annotation::Shape {
            kind,
            rect,
            color,
            thickness,
            line_style,
            filled,
            corner_radius,
        } = &self.items[idx]
        {
            self.shape_kind = *kind;
            self.color = *color;
            self.thickness = *thickness;
            self.line_style = *line_style;
            self.shape_filled = *filled;
            self.shape_corner_radius = corner_radius.round().clamp(0.0, 200.0) as u32;
            return Some(*rect);
        }
        None
    }

    /// 返回当前活动箭头的起点、终点与可选二次贝塞尔曲线控制点（供画布拖拽端点/拉弯/平移）。
    pub fn active_arrow(&self) -> Option<(PhysicalPoint, PhysicalPoint, Option<PhysicalPoint>)> {
        if self.active_tool != Some(ToolKind::Arrow) || self.draft.is_some() {
            return None;
        }
        match self.last_drawn_index.and_then(|i| self.items.get(i)) {
            Some(Annotation::Arrow {
                start,
                end,
                control,
                ..
            }) => Some((*start, *end, *control)),
            _ => None,
        }
    }

    /// 点击画布上任意已有箭头时将其重新选中，并同步样式条参数（箭头样式、颜色、粗细）。
    pub fn select_arrow_at(
        &mut self,
        pt: PhysicalPoint,
    ) -> Option<(PhysicalPoint, PhysicalPoint, Option<PhysicalPoint>)> {
        let idx = self.items.iter().rposition(|item| match item {
            Annotation::Arrow {
                start,
                end,
                control,
                thickness,
                ..
            } => {
                let tol = (*thickness * 0.5 + 9.0).max(12.0);
                dist_to_quad_bezier(pt, *start, *control, *end) <= tol
            }
            _ => false,
        })?;
        self.set_last_drawn_index(Some(idx));
        if let Annotation::Arrow {
            start,
            end,
            control,
            color,
            thickness,
            style,
        } = &self.items[idx]
        {
            self.color = *color;
            self.thickness = *thickness;
            self.arrow_style = *style;
            return Some((*start, *end, *control));
        }
        None
    }

    /// 更新当前活动箭头的起点、终点与可选曲线控制点。
    pub fn update_active_arrow(
        &mut self,
        next_start: PhysicalPoint,
        next_end: PhysicalPoint,
        next_control: Option<PhysicalPoint>,
    ) {
        if let Some(Annotation::Arrow {
            start,
            end,
            control,
            ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *start = next_start;
            *end = next_end;
            *control = next_control;
        }
    }

    /// 返回当前活动矩形马赛克区域（用于绘制虚线框线与 8 点缩放控点）。
    pub fn active_mosaic_rect(&self) -> Option<PhysicalRect> {
        if self.active_tool != Some(ToolKind::Mosaic)
            || self.mosaic_mode != StrokeMode::Rect
            || self.draft.is_some()
        {
            return None;
        }
        match self.last_drawn_index.and_then(|i| self.items.get(i)) {
            Some(Annotation::Mosaic {
                mode: StrokeMode::Rect,
                rect,
                ..
            }) => Some(*rect),
            _ => None,
        }
    }

    /// 点击已有框选马赛克区域时将其重新选中并同步样式条参数，便于二次移动或缩放打码区。
    pub fn select_mosaic_rect_at(&mut self, pt: PhysicalPoint) -> Option<PhysicalRect> {
        let idx = self.items.iter().rposition(|item| match item {
            Annotation::Mosaic {
                mode: StrokeMode::Rect,
                rect,
                ..
            } => rect.contains(pt),
            _ => false,
        })?;
        self.set_last_drawn_index(Some(idx));
        if let Annotation::Mosaic {
            rect,
            effect,
            strength,
            ..
        } = &self.items[idx]
        {
            self.mosaic_effect = *effect;
            self.mosaic_strength = *strength;
            return Some(*rect);
        }
        None
    }

    /// 更新当前活动框选马赛克的矩形范围。
    pub fn update_active_mosaic_rect(&mut self, next_rect: PhysicalRect) {
        if let Some(Annotation::Mosaic {
            mode: StrokeMode::Rect,
            rect,
            ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *rect = next_rect;
        }
    }

    pub fn set_line_style(&mut self, style: LineStyle) {
        self.line_style = style;
        if let Some(d) = self.polyline_draft.as_mut() {
            d.line_style = style;
        }
        if let Some(
            Annotation::Shape { line_style, .. }
            | Annotation::Pen { line_style, .. }
            | Annotation::Polyline { line_style, .. },
        ) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *line_style = style;
        }
    }

    pub fn set_arrow_style(&mut self, style: ArrowStyle) {
        self.arrow_style = style;
        if let Some(Annotation::Arrow { style: s, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *s = style;
        }
    }

    pub fn set_step_format(&mut self, fmt: StepFormat) {
        self.step_format = fmt;
        if let Some(Annotation::Step { format, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *format = fmt;
        }
    }

    pub fn adjust_next_step(&mut self, delta: i32) {
        self.next_step = (self.next_step as i32 + delta).clamp(1, 99) as u32;
    }

    pub fn set_mosaic_effect(&mut self, effect: MosaicEffect) {
        self.mosaic_effect = effect;
        if let Some(Annotation::Mosaic { effect: e, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *e = effect;
        }
    }

    pub fn set_mosaic_strength(&mut self, value: u32) {
        let next = value.clamp(4, 48);
        self.mosaic_strength = next;
        if let Some(Annotation::Mosaic { strength, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *strength = next;
        }
    }

    /// 一键打码批量落图：为每个全局物理矩形追加一个 Pixelate 框选马赛克。
    ///
    /// 矩形顺序即 Z 序；空矩形或空列表不产生图元，也不改动撤销/重做状态。
    /// 成功追加时清空 redo 并断开最近图元的样式追溯（与手绘提交一致）。
    pub fn add_mosaic_rects(&mut self, rects: &[PhysicalRect]) -> usize {
        let valid: Vec<PhysicalRect> = rects.iter().copied().filter(|r| !r.is_empty()).collect();
        if valid.is_empty() {
            return 0;
        }
        let brush_radius = self.mosaic_brush_size as f32 * 0.5;
        let strength = self.mosaic_strength;
        self.push_snapshot();
        for &rect in &valid {
            self.items.push(Annotation::Mosaic {
                mode: StrokeMode::Rect,
                rect,
                points: Vec::new(),
                brush_radius,
                effect: MosaicEffect::Pixelate,
                strength,
            });
        }
        self.set_last_drawn_index(None);
        valid.len()
    }

    fn text_style_fits(&self, font_size: u32, bold: bool, italic: bool) -> bool {
        if let Some(edit) = &self.editing_text {
            return !text_edit_candidate_is_clipped(&edit.text, font_size, bold, italic);
        }
        if let Some(Annotation::Text { text, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get(i))
        {
            // 最近 Text 后续仍可进入相同的样式编辑路径，保留与编辑态一致的光标余量。
            return !text_edit_candidate_is_clipped(text, font_size, bold, italic);
        }
        true
    }

    pub fn toggle_text_bold(&mut self) {
        let next = !self.text_bold;
        if !self.text_style_fits(self.text_size, next, self.text_italic) {
            return;
        }
        self.text_bold = next;
        self.sync_active_text();
    }

    pub fn toggle_text_italic(&mut self) {
        let next = !self.text_italic;
        if !self.text_style_fits(self.text_size, self.text_bold, next) {
            return;
        }
        self.text_italic = next;
        self.sync_active_text();
    }

    pub fn toggle_text_outline(&mut self) {
        self.text_outline = !self.text_outline;
        self.sync_active_text();
    }

    pub fn toggle_text_background(&mut self) {
        self.text_background = !self.text_background;
        self.sync_active_text();
    }

    pub fn toggle_text_underline(&mut self) {
        self.text_underline = !self.text_underline;
        self.sync_active_text();
    }

    fn active_text_background(&self) -> Option<Rgba> {
        if self.text_background {
            Some(TEXT_BACKGROUND_COLOR)
        } else {
            None
        }
    }

    fn sync_active_text(&mut self) {
        // 颜色、描边等入口也会同步整组样式；防御 crate 内直接预设写入，不能借此产生裁剪态。
        if !self.text_style_fits(self.text_size, self.text_bold, self.text_italic) {
            return;
        }
        let background = self.active_text_background();
        let underline = self.text_underline;
        if let Some(edit) = self.editing_text.as_mut() {
            edit.bold = self.text_bold;
            edit.italic = self.text_italic;
            edit.outline = self.text_outline;
            edit.background = background;
            edit.underline = underline;
            edit.font_size = self.text_size;
            edit.color = self.color;
            edit.pos = compute_text_edit_pos(edit.anchor, edit.font_size, edit.bold, edit.italic);
        } else if let Some(Annotation::Text {
            bold,
            italic,
            outline,
            background: item_background,
            underline: item_underline,
            font_size,
            color,
            ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *bold = self.text_bold;
            *italic = self.text_italic;
            *outline = self.text_outline;
            *item_background = background;
            *item_underline = underline;
            *font_size = self.text_size;
            *color = self.color;
        }
    }

    /// 把当前字号和颜色同步到正在编辑或刚提交的标签。
    fn sync_active_label(&mut self) {
        let font_px = self.label_font_px();
        if let Some(edit) = self.label_edit.as_mut() {
            edit.font_px = font_px;
            edit.color = self.color;
            edit.box_color = self.label_box_color;
        } else if let Some(Annotation::Label {
            font_px: f,
            color,
            box_color: bc,
            ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *f = font_px;
            *color = self.color;
            *bc = self.label_box_color;
        }
    }

    /// 标签字号变化后仍要能继续编辑（正文＋光标），不得把 mask 推进裁剪态。
    fn label_style_fits(&self, font_px: u32) -> bool {
        if let Some(edit) = &self.label_edit {
            return !label_edit_candidate_is_clipped(&edit.text, font_px);
        }
        if let Some(Annotation::Label { text, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get(i))
        {
            return !label_edit_candidate_is_clipped(text, font_px);
        }
        true
    }

    /// 以 pt 设置标签字号；按当前 `label_scale` 推导像素后做输入上限校验。
    pub fn set_label_font_pt(&mut self, pt: u32) -> bool {
        let pt = pt.clamp(8, 48);
        if pt == self.label_font_pt {
            return false;
        }
        if !self.label_style_fits(label_pt_to_px(pt, self.label_scale)) {
            return false;
        }
        self.label_font_pt = pt;
        self.sync_active_label();
        true
    }

    /// 设置标签文字框底色，并实时同步到正在编辑或最近绘制的标签。
    pub fn set_label_box_color(&mut self, color: Rgba) -> bool {
        if self.label_box_color == color {
            return false;
        }
        self.label_box_color = color;
        self.sync_active_label();
        true
    }

    fn set_active_stroke_thickness(&mut self, next: f32) {
        if self.active_tool == Some(ToolKind::Pen) && self.pen_highlight {
            self.pen_highlight_thickness = next;
            self.sync_highlight_thickness(next);
        } else {
            self.thickness = next;
            self.sync_last_thickness(next);
        }
    }

    fn sync_highlight_thickness(&mut self, next: f32) {
        if self.draft_pen_highlight {
            if let Some(Annotation::Pen { thickness, .. }) = self.draft.as_mut() {
                *thickness = next;
            }
        }
        if self.last_drawn_highlight {
            if let Some(Annotation::Pen { thickness, .. }) =
                self.last_drawn_index.and_then(|i| self.items.get_mut(i))
            {
                *thickness = next;
            }
        }
    }

    pub fn set_thickness_value(&mut self, value: f32) {
        match self.active_tool {
            Some(ToolKind::Text) => {
                let next = (value.round() as u32).clamp(12, 80);
                if next != self.text_size
                    && !self.text_style_fits(next, self.text_bold, self.text_italic)
                {
                    return;
                }
                self.text_size = next;
                self.sync_active_text();
            }
            Some(ToolKind::Label) => {
                let pt = label_px_to_pt((value.round() as u32).clamp(10, 192), self.label_scale);
                self.set_label_font_pt(pt);
            }
            Some(ToolKind::Watermark) => {
                self.watermark_size = (value.round() as u32).clamp(12, 64);
                self.ensure_watermark();
                self.sync_active_watermark();
            }
            Some(ToolKind::Step) => {
                let next = (value.round() as u32).clamp(18, 90);
                self.step_size = next;
                if let Some(Annotation::Step { size, .. }) =
                    self.last_drawn_index.and_then(|i| self.items.get_mut(i))
                {
                    *size = next;
                }
            }
            Some(ToolKind::Mosaic) => {
                let next = (value.round() as u32).clamp(6, 100);
                self.mosaic_brush_size = next;
                if let Some(Annotation::Mosaic { brush_radius, .. }) =
                    self.last_drawn_index.and_then(|i| self.items.get_mut(i))
                {
                    *brush_radius = next as f32 * 0.5;
                }
            }
            Some(ToolKind::Eraser) => {
                self.eraser_size = (value.round() as u32).clamp(6, 100);
            }
            Some(
                ToolKind::Shape
                | ToolKind::Highlight
                | ToolKind::Pen
                | ToolKind::Arrow
                | ToolKind::Line
                | ToolKind::Polyline,
            ) => {
                let next = value.round().clamp(1.0, 100.0);
                self.set_active_stroke_thickness(next);
            }
            None => {}
        }
    }

    pub fn set_color(&mut self, color: Rgba) {
        if self.active_tool == Some(ToolKind::Watermark) {
            self.watermark_color = color;
            self.ensure_watermark();
            self.sync_active_watermark();
            return;
        }
        if self.active_tool == Some(ToolKind::Highlight) {
            // 聚光灯高亮只使用形状与圆角，颜色控件不影响遮罩；保留普通工具基准色。
            self.color = Rgba::new(color.r, color.g, color.b, 0xFF);
            return;
        }
        self.color = color;
        if let Some(d) = self.polyline_draft.as_mut() {
            d.color = color;
        }
        if self.editing_text.is_some() {
            self.sync_active_text();
            return;
        }
        if self.label_edit.is_some() {
            self.sync_active_label();
            return;
        }
        // 高亮开关、草稿或最近图元处于预设态时，颜色控件只更新普通基准色。
        if self.pen_highlight_edit_locked() {
            return;
        }
        if let Some(item) = self.last_drawn_index.and_then(|i| self.items.get_mut(i)) {
            match item {
                Annotation::Shape { color: c, .. }
                | Annotation::Arrow { color: c, .. }
                | Annotation::Polyline { color: c, .. }
                | Annotation::Pen { color: c, .. }
                | Annotation::Text { color: c, .. }
                | Annotation::Label { color: c, .. }
                | Annotation::Step { color: c, .. } => *c = color,
                Annotation::Spotlight { .. }
                | Annotation::Mosaic { .. }
                | Annotation::Restore { .. }
                | Annotation::Watermark { .. } => {}
            }
        }
    }

    /// 调整当前选中（草稿优先，否则最近绘制/点击选中的已提交图元）的不透明度。
    ///
    /// `delta_percent` 为百分点增量（例如 `+10` / `-10`）：颜色型标注调整主颜色 alpha
    /// （限制在 10%–100%），聚光灯与水印调整 `opacity`（限制在 5–100），马赛克与背景还原
    /// 不支持并返回 `false`。已提交图元的修改进入撤销栈。
    // 蒙层按键接线由 WS2 负责，独立编译画布模块时暂未被外部调用。
    #[allow(dead_code)]
    pub fn adjust_opacity(&mut self, delta_percent: i32) -> bool {
        if delta_percent == 0 {
            return false;
        }
        if let Some(draft) = self.draft.as_mut() {
            return adjust_annotation_opacity(draft, delta_percent);
        }
        if self.editing_text.is_some() || self.label_edit.is_some() {
            return false;
        }
        let Some(idx) = self.last_drawn_index.filter(|&idx| idx < self.items.len()) else {
            return false;
        };
        let mut adjusted = self.items[idx].clone();
        if !adjust_annotation_opacity(&mut adjusted, delta_percent) {
            return false;
        }
        self.push_snapshot();
        self.items[idx] = adjusted;
        match &self.items[idx] {
            Annotation::Spotlight { opacity, .. } => self.highlight_opacity = *opacity,
            Annotation::Watermark { opacity, .. } => self.watermark_opacity = *opacity,
            _ => {}
        }
        true
    }

    pub fn adjust_thickness(&mut self, delta: i32) -> bool {
        match self.active_tool {
            Some(ToolKind::Text) => {
                let next = (self.text_size as i32 + delta * 2).clamp(12, 80) as u32;
                let changed = next != self.text_size;
                if changed && !self.text_style_fits(next, self.text_bold, self.text_italic) {
                    return false;
                }
                self.text_size = next;
                if changed {
                    self.sync_active_text();
                }
                changed
            }
            Some(ToolKind::Label) => {
                let next = (self.label_font_pt as i32 + delta * 2).clamp(8, 48) as u32;
                self.set_label_font_pt(next)
            }
            Some(ToolKind::Watermark) => {
                let next = (self.watermark_size as i32 + delta * 2).clamp(12, 64) as u32;
                let changed = next != self.watermark_size;
                self.watermark_size = next;
                if changed {
                    self.ensure_watermark();
                    self.sync_active_watermark();
                }
                changed
            }
            Some(ToolKind::Step) => {
                let next = (self.step_size as i32 + delta * 2).clamp(18, 90) as u32;
                let changed = next != self.step_size;
                self.step_size = next;
                if changed {
                    if let Some(Annotation::Step { size, .. }) =
                        self.last_drawn_index.and_then(|i| self.items.get_mut(i))
                    {
                        *size = next;
                    }
                }
                changed
            }
            Some(ToolKind::Mosaic) => {
                let next = (self.mosaic_strength as i32 + delta * 2).clamp(4, 48) as u32;
                let changed = next != self.mosaic_strength;
                self.set_mosaic_strength(next);
                changed
            }
            Some(ToolKind::Eraser) => {
                let next = (self.eraser_size as i32 + delta * 2).clamp(6, 100) as u32;
                let changed = next != self.eraser_size;
                self.eraser_size = next;
                changed
            }
            Some(
                ToolKind::Shape
                | ToolKind::Highlight
                | ToolKind::Pen
                | ToolKind::Arrow
                | ToolKind::Line
                | ToolKind::Polyline,
            ) => {
                let current = self.active_stroke_thickness();
                let step = if current < 12.0 {
                    1.0
                } else if current < 30.0 {
                    2.0
                } else {
                    4.0
                };
                let next = (current + delta as f32 * step).round().clamp(1.0, 100.0);
                let changed = (next - current).abs() > f32::EPSILON;
                if changed {
                    self.set_active_stroke_thickness(next);
                }
                changed
            }
            None => false,
        }
    }

    fn sync_last_thickness(&mut self, next: f32) {
        // 普通分支不得回写高亮草稿或最近高亮图元；高亮态调粗走 sync_highlight_thickness。
        if self.pen_highlight_edit_locked() {
            return;
        }
        if let Some(d) = self.polyline_draft.as_mut() {
            d.thickness = next;
        }
        if let Some(
            Annotation::Shape { thickness, .. }
            | Annotation::Arrow { thickness, .. }
            | Annotation::Polyline { thickness, .. }
            | Annotation::Pen { thickness, .. },
        ) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *thickness = next;
        }
    }

    pub fn toggle_tool(&mut self, tool: ToolKind) {
        self.commit_text();
        self.commit_polyline();
        self.draft = None;
        self.draft_pen_highlight = false;
        self.eraser_rect = None;
        self.set_last_drawn_index(None);
        if self.active_tool == Some(tool) {
            self.active_tool = None;
        } else {
            self.active_tool = Some(tool);
            if tool == ToolKind::Watermark {
                self.ensure_watermark();
            }
        }
    }

    /// 显式切换并激活指定标注工具（不会在已激活时关闭，供工具栏下拉菜单使用）。
    pub fn select_tool(&mut self, tool: ToolKind) {
        if self.active_tool == Some(tool) {
            if tool == ToolKind::Watermark {
                self.ensure_watermark();
            }
            return;
        }
        self.commit_text();
        self.commit_polyline();
        self.draft = None;
        self.draft_pen_highlight = false;
        self.eraser_rect = None;
        self.set_last_drawn_index(None);
        self.active_tool = Some(tool);
        if tool == ToolKind::Watermark {
            self.ensure_watermark();
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_history.is_empty() || !self.items.is_empty() || self.polyline_draft.is_some()
    }

    fn push_snapshot(&mut self) {
        self.undo_history.push((self.items.clone(), self.next_step));
        self.redo_stack.clear();
    }

    /// 删除当前选中（最近绘制或点击选中）的已提交图元，可撤销/重做。
    /// 正在编辑文字/标签/水印或存在未提交草稿/折线/橡皮擦框时忽略。
    pub fn delete_selected(&mut self) -> bool {
        if self.is_editing_text()
            || self.draft.is_some()
            || self.polyline_draft.is_some()
            || self.eraser_rect.is_some()
        {
            return false;
        }
        let Some(idx) = self.last_drawn_index.filter(|&idx| idx < self.items.len()) else {
            return false;
        };
        self.push_snapshot();
        self.items.remove(idx);
        self.set_last_drawn_index(None);
        true
    }

    pub fn undo(&mut self) -> bool {
        if self.pop_polyline_vertex() {
            return true;
        }
        // 重编辑已有标签时，撤销先放弃本次未提交的编辑，不能提交后再弹出无关图元。
        if self
            .label_edit
            .as_ref()
            .is_some_and(|edit| edit.editing_index.is_some())
        {
            self.label_edit = None;
            self.set_last_drawn_index(None);
            return true;
        }
        self.commit_text();
        self.draft = None;
        self.draft_pen_highlight = false;
        self.set_last_drawn_index(None);
        if let Some((prev_items, prev_next_step)) = self.undo_history.pop() {
            let current_items = std::mem::replace(&mut self.items, prev_items);
            let current_next_step = self.next_step;
            self.next_step = prev_next_step;
            self.redo_stack.push((current_items, current_next_step));
            return true;
        }
        // 兼容直接写 items 的旧调用/测试：无快照时退化为弹出最后一项。
        let Some(item) = self.items.pop() else {
            return false;
        };
        let was_step = matches!(item, Annotation::Step { .. });
        let mut redo_items = self.items.clone();
        redo_items.push(item);
        self.redo_stack.push((redo_items, self.next_step));
        if was_step {
            self.next_step = self.next_step.saturating_sub(1).max(1);
        }
        true
    }

    pub fn redo(&mut self) -> bool {
        self.set_last_drawn_index(None);
        let Some((next_items, next_next_step)) = self.redo_stack.pop() else {
            return false;
        };
        let current_items = std::mem::replace(&mut self.items, next_items);
        let current_next_step = self.next_step;
        self.next_step = next_next_step;
        self.undo_history.push((current_items, current_next_step));
        true
    }

    /// 清空全部标注并重置撤销/重做历史。
    ///
    /// 该方法是“重置画布”语义（如图片编辑器裁切后重置），本身不进入撤销栈；
    /// 删除选中元素请使用 [`Self::delete_selected`]。
    pub fn clear_annotations(&mut self) {
        self.editing_text = None;
        self.label_edit = None;
        self.editing_watermark = false;
        self.draft = None;
        self.draft_pen_highlight = false;
        self.polyline_draft = None;
        self.eraser_rect = None;
        self.items.clear();
        self.undo_history.clear();
        self.redo_stack.clear();
        self.set_last_drawn_index(None);
        self.next_step = 1;
    }

    pub fn clear(&mut self) {
        self.clear_annotations();
        self.active_tool = None;
    }

    pub fn push_text_char(&mut self, ch: char) -> bool {
        if self.editing_watermark {
            if ch == '\x08' {
                self.watermark_text.pop();
                self.ensure_watermark();
                self.sync_active_watermark();
                return true;
            }
            if ch == '\r' || ch == '\n' {
                self.commit_text();
                return true;
            }
            if !ch.is_control() && self.watermark_text.chars().count() < 32 {
                self.watermark_text.push(ch);
                self.ensure_watermark();
                self.sync_active_watermark();
                return true;
            }
            return true;
        }
        let Some(edit) = self.editing_text.as_mut() else {
            if self.label_edit.is_some() {
                return self.push_label_char(ch);
            }
            return false;
        };
        if ch == '\x08' {
            edit.text.pop();
            return true;
        }
        if ch == '\r' || ch == '\n' {
            self.commit_text();
            return true;
        }
        if !ch.is_control() {
            let mut candidate = edit.text.clone();
            candidate.push(ch);
            if text_edit_candidate_is_clipped(&candidate, edit.font_size, edit.bold, edit.italic) {
                return false;
            }
            edit.text = candidate;
            return true;
        }
        false
    }

    pub fn commit_text(&mut self) {
        if self.editing_watermark {
            self.editing_watermark = false;
            if self.watermark_text.trim().is_empty() {
                self.watermark_text = "仅供内部使用".into();
                self.sync_active_watermark();
            }
        }
        if let Some(edit) = self.label_edit.take() {
            self.commit_label(edit);
        }
        let Some(edit) = self.editing_text.take() else {
            return;
        };
        if !edit.text.trim().is_empty() {
            self.push_snapshot();
            self.items.push(Annotation::Text {
                pos: edit.pos,
                text: edit.text,
                color: edit.color,
                font_size: edit.font_size,
                bold: edit.bold,
                italic: edit.italic,
                outline: edit.outline,
                background: edit.background,
                underline: edit.underline,
            });
            self.set_last_drawn_index(Some(self.items.len() - 1));
        }
    }

    /// 在 `dot` 处新建标签并立即进入文字编辑。
    pub fn begin_label(&mut self, dot: PhysicalPoint) {
        self.commit_text();
        self.label_edit = Some(LabelEdit {
            dot,
            text: String::new(),
            color: self.color,
            box_color: self.label_box_color,
            font_px: self.label_font_px(),
            editing_index: None,
        });
    }

    /// 点击/双击标签时使用选中外扩范围，比可见内容更易点中。
    fn label_selection_hit(item: &Annotation, pt: PhysicalPoint) -> bool {
        let Annotation::Label {
            dot, text, font_px, ..
        } = item
        else {
            return false;
        };
        let measure = |text: &str, px: i32, bold: bool, italic: bool| {
            crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
        };
        label_geometry(*dot, text, *font_px, &measure)
            .selection
            .contains(pt)
    }

    /// 返回点击位置命中的最上层标签下标。
    pub fn label_hit_index_at(&self, pt: PhysicalPoint) -> Option<usize> {
        self.items
            .iter()
            .rposition(|item| Self::label_selection_hit(item, pt))
    }

    /// 选中已有标签并同步样式条颜色与字号；返回其下标。
    pub fn select_label_at(&mut self, pt: PhysicalPoint, scale: f32) -> Option<usize> {
        let idx = self.label_hit_index_at(pt)?;
        self.label_scale = scale.clamp(1.0, 3.0);
        if let Annotation::Label {
            color,
            box_color,
            font_px,
            ..
        } = &self.items[idx]
        {
            self.color = *color;
            self.label_box_color = *box_color;
            self.label_font_pt = label_px_to_pt(*font_px, self.label_scale);
        }
        self.set_last_drawn_index(Some(idx));
        Some(idx)
    }

    /// 双击已有标签时原地进入编辑；提交时就地更新，Z 序不变。
    pub fn begin_label_edit_at(&mut self, pt: PhysicalPoint, scale: f32) -> bool {
        // 未命中任何标签时保持当前编辑态不变，避免空白处双击丢掉刚输入的内容。
        if self.label_hit_index_at(pt).is_none() {
            return false;
        }
        self.commit_text();
        let Some(idx) = self.label_hit_index_at(pt) else {
            return false;
        };
        let Some(Annotation::Label {
            dot,
            text,
            color,
            box_color,
            font_px,
        }) = self.items.get(idx).cloned()
        else {
            return false;
        };
        self.label_scale = scale.clamp(1.0, 3.0);
        self.color = color;
        self.label_box_color = box_color;
        self.label_font_pt = label_px_to_pt(font_px, self.label_scale);
        self.set_last_drawn_index(None);
        self.label_edit = Some(LabelEdit {
            dot,
            text,
            color,
            box_color,
            font_px,
            editing_index: Some(idx),
        });
        true
    }

    /// 拖拽已有标签：整组可见内容（圆点、尾巴、文字框）保持在画布范围内。
    pub fn move_label(&mut self, index: usize, dot: PhysicalPoint, bounds: PhysicalRect) {
        let measure = |text: &str, px: i32, bold: bool, italic: bool| {
            crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
        };
        if let Some(Annotation::Label {
            dot: d,
            text,
            font_px,
            ..
        }) = self.items.get_mut(index)
        {
            let geometry = label_geometry(*d, text, *font_px, &measure);
            let left = geometry.content.x - d.x;
            let right = geometry.content.right() - d.x;
            let top = geometry.content.y - d.y;
            let bottom = geometry.content.bottom() - d.y;
            let clamp_axis = |v: i32, rel_min: i32, rel_max: i32, lo: i32, hi: i32| {
                let axis_min = lo - rel_min;
                let axis_max = (hi - rel_max).max(axis_min);
                v.clamp(axis_min, axis_max)
            };
            *d = PhysicalPoint::new(
                clamp_axis(dot.x, left, right, bounds.x, bounds.right()),
                clamp_axis(dot.y, top, bottom, bounds.y, bounds.bottom()),
            );
        }
    }

    /// 指定标签的圆点位置（供拖拽起点保存）。
    pub fn label_dot(&self, index: usize) -> Option<PhysicalPoint> {
        match self.items.get(index) {
            Some(Annotation::Label { dot, .. }) => Some(*dot),
            _ => None,
        }
    }

    /// 当前选中（样式条可追溯编辑）的标签下标。
    pub fn selected_label_index(&self) -> Option<usize> {
        if self.active_tool != Some(ToolKind::Label) || self.label_edit.is_some() {
            return None;
        }
        match self.last_drawn_index.and_then(|i| self.items.get(i)) {
            Some(Annotation::Label { .. }) => self.last_drawn_index,
            _ => None,
        }
    }

    /// 绘制选中标签的蓝色圆角外框所需的几何信息；编辑态按「正文＋光标」测量。
    pub fn active_label_geometry(&self) -> Option<LabelGeometry> {
        let measure = |text: &str, px: i32, bold: bool, italic: bool| {
            crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
        };
        if let Some(edit) = &self.label_edit {
            let display = format!("{}|", edit.text);
            return Some(label_geometry(edit.dot, &display, edit.font_px, &measure));
        }
        let idx = self.selected_label_index()?;
        let Annotation::Label {
            dot, text, font_px, ..
        } = &self.items[idx]
        else {
            return None;
        };
        Some(label_geometry(*dot, text, *font_px, &measure))
    }

    /// 当前序号工具下选中的序号标注（中心与直径）。
    pub fn active_step(&self) -> Option<(PhysicalPoint, u32)> {
        if self.active_tool != Some(ToolKind::Step) || self.draft.is_some() {
            return None;
        }
        match self.last_drawn_index.and_then(|i| self.items.get(i)) {
            Some(Annotation::Step { center, size, .. }) => Some((*center, *size)),
            _ => None,
        }
    }

    /// 序号工具点击到已有 Step 时选中它（同步样式），返回下标；未命中返回 None。
    pub fn select_step_at(&mut self, pt: PhysicalPoint) -> Option<usize> {
        let idx = self.items.iter().rposition(|item| match item {
            Annotation::Step { center, size, .. } => {
                let r = *size as f32 * 0.5 + 6.0;
                let dx = (pt.x - center.x) as f32;
                let dy = (pt.y - center.y) as f32;
                dx * dx + dy * dy <= r * r
            }
            _ => false,
        })?;
        if let Annotation::Step {
            format,
            size,
            color,
            ..
        } = &self.items[idx]
        {
            self.step_format = *format;
            self.step_size = *size;
            self.color = *color;
        }
        self.set_last_drawn_index(Some(idx));
        Some(idx)
    }

    fn push_label_char(&mut self, ch: char) -> bool {
        if ch == '\r' || ch == '\n' {
            self.commit_text();
            return true;
        }
        let Some(edit) = self.label_edit.as_mut() else {
            return false;
        };
        if ch == '\x08' {
            edit.text.pop();
            return true;
        }
        if !ch.is_control() {
            let mut candidate = edit.text.clone();
            candidate.push(ch);
            if label_edit_candidate_is_clipped(&candidate, edit.font_px) {
                return false;
            }
            edit.text = candidate;
            return true;
        }
        false
    }

    fn commit_label(&mut self, edit: LabelEdit) {
        // 空正文提交视为放弃本次编辑：新建不留图元，重编辑保留原文字。
        if edit.text.trim().is_empty() {
            if edit.editing_index.is_some() {
                self.set_last_drawn_index(edit.editing_index);
            }
            return;
        }
        self.push_snapshot();
        let annotation = Annotation::Label {
            dot: edit.dot,
            text: edit.text,
            color: edit.color,
            box_color: edit.box_color,
            font_px: edit.font_px,
        };
        match edit.editing_index {
            Some(idx) if idx < self.items.len() => {
                self.items[idx] = annotation;
                self.set_last_drawn_index(Some(idx));
            }
            Some(idx) => {
                self.items.push(annotation);
                self.set_last_drawn_index(Some(idx.min(self.items.len().saturating_sub(1))));
            }
            None => {
                self.items.push(annotation);
                self.set_last_drawn_index(Some(self.items.len() - 1));
            }
        }
    }

    pub fn begin_draw(&mut self, pt: PhysicalPoint) {
        let Some(tool) = self.active_tool else {
            return;
        };
        if tool != ToolKind::Text {
            self.commit_text();
        }
        self.draft_pen_highlight = false;
        match tool {
            ToolKind::Shape => {
                self.draft = Some(Annotation::Shape {
                    kind: self.shape_kind,
                    rect: PhysicalRect::new(pt.x, pt.y, 1, 1),
                    color: self.color,
                    thickness: self.thickness,
                    line_style: self.line_style,
                    filled: self.shape_filled,
                    corner_radius: self.shape_corner_radius as f32,
                });
            }
            ToolKind::Highlight => {
                self.draft = Some(Annotation::Spotlight {
                    kind: self.shape_kind,
                    rect: PhysicalRect::new(pt.x, pt.y, 1, 1),
                    corner_radius: self.shape_corner_radius as f32,
                    opacity: self.highlight_opacity,
                });
            }
            ToolKind::Arrow => {
                self.draft = Some(Annotation::Arrow {
                    start: pt,
                    end: pt,
                    control: None,
                    color: self.color,
                    thickness: self.thickness,
                    style: self.arrow_style,
                });
            }
            ToolKind::Line | ToolKind::Polyline => {
                self.click_polyline_point(pt, false);
            }
            ToolKind::Pen => {
                self.draft_pen_highlight = self.pen_highlight;
                let (color, thickness) = self.pen_draw_style();
                self.draft = Some(Annotation::Pen {
                    points: vec![pt],
                    color,
                    thickness,
                    line_style: self.line_style,
                });
            }
            ToolKind::Text => {
                self.commit_text();
                let pos =
                    compute_text_edit_pos(pt, self.text_size, self.text_bold, self.text_italic);
                self.editing_text = Some(TextEdit {
                    anchor: pt,
                    pos,
                    text: String::new(),
                    color: self.color,
                    font_size: self.text_size,
                    bold: self.text_bold,
                    italic: self.text_italic,
                    outline: self.text_outline,
                    background: self.active_text_background(),
                    underline: self.text_underline,
                });
            }
            ToolKind::Label => {
                self.begin_label(pt);
            }
            ToolKind::Watermark => {
                self.ensure_watermark();
            }
            ToolKind::Step => {
                let number = self.next_step;
                self.push_snapshot();
                self.next_step += 1;
                self.items.push(Annotation::Step {
                    center: pt,
                    number,
                    format: self.step_format,
                    color: self.color,
                    size: self.step_size,
                });
                self.set_last_drawn_index(Some(self.items.len() - 1));
            }
            ToolKind::Mosaic => {
                self.draft = Some(Annotation::Mosaic {
                    mode: self.mosaic_mode,
                    rect: PhysicalRect::new(pt.x, pt.y, 1, 1),
                    points: vec![pt],
                    brush_radius: self.mosaic_brush_size as f32 * 0.5,
                    effect: self.mosaic_effect,
                    strength: self.mosaic_strength,
                });
            }
            ToolKind::Eraser => {
                if self.eraser_restore_bg {
                    self.draft = Some(Annotation::Restore {
                        mode: self.eraser_mode,
                        rect: PhysicalRect::new(pt.x, pt.y, 1, 1),
                        points: vec![pt],
                        brush_radius: self.eraser_size as f32 * 0.5,
                    });
                } else {
                    match self.eraser_mode {
                        StrokeMode::Brush => self.erase_at(pt),
                        StrokeMode::Rect => {
                            self.eraser_rect = Some(PhysicalRect::new(pt.x, pt.y, 1, 1));
                        }
                    }
                }
            }
        }
    }

    pub fn update_draw(&mut self, anchor: PhysicalPoint, pt: PhysicalPoint) {
        if self.active_tool == Some(ToolKind::Eraser) && !self.eraser_restore_bg {
            match self.eraser_mode {
                StrokeMode::Brush => self.erase_at(pt),
                StrokeMode::Rect => {
                    self.eraser_rect = Some(PhysicalRect::from_points(anchor, pt));
                }
            }
            return;
        }
        let Some(draft) = self.draft.as_mut() else {
            return;
        };
        match draft {
            Annotation::Shape { rect, .. } | Annotation::Spotlight { rect, .. } => {
                *rect = PhysicalRect::from_points(anchor, pt);
            }
            Annotation::Arrow { end, .. } => {
                *end = pt;
            }
            Annotation::Pen { points, .. } => {
                if let Some(&last) = points.last() {
                    let dx = pt.x - last.x;
                    let dy = pt.y - last.y;
                    if dx * dx + dy * dy >= 4 {
                        points.push(pt);
                    }
                }
            }
            Annotation::Mosaic {
                mode, rect, points, ..
            }
            | Annotation::Restore {
                mode, rect, points, ..
            } => match mode {
                StrokeMode::Rect => *rect = PhysicalRect::from_points(anchor, pt),
                StrokeMode::Brush => {
                    if let Some(&last) = points.last() {
                        let dx = pt.x - last.x;
                        let dy = pt.y - last.y;
                        if dx * dx + dy * dy >= 9 {
                            points.push(pt);
                        }
                    }
                }
            },
            Annotation::Polyline { .. }
            | Annotation::Text { .. }
            | Annotation::Label { .. }
            | Annotation::Step { .. }
            | Annotation::Watermark { .. } => {}
        }
    }

    pub fn finish_draw(&mut self) {
        let draft_pen_highlight = self.draft_pen_highlight;
        self.draft_pen_highlight = false;
        if let Some(area) = self.eraser_rect.take() {
            if area.width >= 4 && area.height >= 4 {
                if self
                    .items
                    .iter()
                    .any(|item| annotation_intersects_rect(item, area))
                {
                    self.push_snapshot();
                    self.items
                        .retain(|item| !annotation_intersects_rect(item, area));
                }
                self.set_last_drawn_index(None);
            }
            return;
        }
        let Some(draft) = self.draft.take() else {
            return;
        };
        let valid = match &draft {
            Annotation::Shape { rect, .. } | Annotation::Spotlight { rect, .. } => {
                rect.width >= 4 && rect.height >= 4
            }
            Annotation::Mosaic {
                mode, rect, points, ..
            }
            | Annotation::Restore {
                mode, rect, points, ..
            } => match mode {
                StrokeMode::Rect => rect.width >= 4 && rect.height >= 4,
                StrokeMode::Brush => !points.is_empty(),
            },
            Annotation::Arrow { start, end, .. } => {
                (end.x - start.x).abs() >= 4 || (end.y - start.y).abs() >= 4
            }
            Annotation::Polyline { points, .. } | Annotation::Pen { points, .. } => {
                points.len() >= 2
            }
            Annotation::Text { .. }
            | Annotation::Label { .. }
            | Annotation::Step { .. }
            | Annotation::Watermark { .. } => true,
        };
        if valid {
            let is_highlight = draft_pen_highlight && matches!(&draft, Annotation::Pen { .. });
            self.push_snapshot();
            self.items.push(draft);
            self.set_last_drawn_index(Some(self.items.len() - 1));
            self.last_drawn_highlight = is_highlight;
            if is_highlight && !self.pen_highlight {
                self.set_last_drawn_index(None);
            }
        }
    }

    fn erase_at(&mut self, pt: PhysicalPoint) {
        let r = self.eraser_size as f32 * 0.5;
        if let Some(idx) = self
            .items
            .iter()
            .rposition(|item| annotation_hit_test(item, pt, r))
        {
            self.push_snapshot();
            self.items.remove(idx);
            self.set_last_drawn_index(None);
        }
    }

    /// 当前画布是否存在任意需要渲染的已提交/草稿/编辑中标注。
    pub fn has_renderables(&self) -> bool {
        !self.items.is_empty()
            || self.draft.is_some()
            || self.polyline_draft.is_some()
            || self.editing_text.is_some()
            || self.label_edit.is_some()
            || self.eraser_rect.is_some()
    }

    /// 计算当前可见标注内容的轻量指纹，供增量渲染器判断标注层是否发生变化。
    pub fn render_fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.items.len().hash(&mut h);
        for item in &self.items {
            hash_annotation(item, &mut h);
        }
        self.draft.is_some().hash(&mut h);
        if let Some(d) = &self.draft {
            hash_annotation(d, &mut h);
        }
        self.polyline_draft.is_some().hash(&mut h);
        if let Some(pd) = &self.polyline_draft {
            pd.points.len().hash(&mut h);
            for p in &pd.points {
                (p.x, p.y).hash(&mut h);
            }
            (pd.preview.x, pd.preview.y).hash(&mut h);
            (pd.color.r, pd.color.g, pd.color.b, pd.color.a).hash(&mut h);
            pd.thickness.to_bits().hash(&mut h);
            (pd.line_style as u8).hash(&mut h);
        }
        self.editing_text.is_some().hash(&mut h);
        if let Some(e) = &self.editing_text {
            (e.pos.x, e.pos.y, e.font_size, e.bold, e.italic, e.outline).hash(&mut h);
            (e.color.r, e.color.g, e.color.b, e.color.a).hash(&mut h);
            match e.background {
                Some(bg) => {
                    1u8.hash(&mut h);
                    (bg.r, bg.g, bg.b, bg.a).hash(&mut h);
                }
                None => 0u8.hash(&mut h),
            }
            e.underline.hash(&mut h);
            e.text.hash(&mut h);
        }
        self.label_edit.is_some().hash(&mut h);
        if let Some(e) = &self.label_edit {
            (e.dot.x, e.dot.y, e.font_px).hash(&mut h);
            (e.color.r, e.color.g, e.color.b, e.color.a).hash(&mut h);
            (e.box_color.r, e.box_color.g, e.box_color.b, e.box_color.a).hash(&mut h);
            e.text.hash(&mut h);
        }
        if let Some(r) = self.eraser_rect {
            (1u8, r.x, r.y, r.width, r.height).hash(&mut h);
        } else {
            0u8.hash(&mut h);
        }
        h.finish()
    }

    /// 将全部已提交与正在绘制的标注渲染到目标 BGRA 像素缓冲区。
    /// 优先使用 Direct2D 高精度解析抗锯齿与 DirectWrite 原生矢量文字合成，极端环境自动回退软件渲染。
    pub fn render_onto(
        &self,
        bgra: &mut [u8],
        width: usize,
        height: usize,
        origin: PhysicalPoint,
        clip: Option<PhysicalRect>,
        watermark_origin: Option<PhysicalPoint>,
    ) {
        let has_restore = self
            .items
            .iter()
            .chain(self.draft.iter())
            .any(|item| matches!(item, Annotation::Restore { .. }));
        if !has_restore
            && d2d::render_canvas_d2d(self, bgra, width, height, origin, clip, watermark_origin)
        {
            return;
        }
        // 背景还原需要入口缓冲的原始基底像素；仅在存在 Restore 时拷贝一次。
        let base = has_restore.then(|| bgra.to_vec());
        let editing_label = self.label_edit.as_ref().and_then(|edit| edit.editing_index);
        // 多个聚光灯共用一张联合遮罩：在首个聚光灯的 Z 位置一次性绘制，避免后画的遮罩覆盖先前高亮区域。
        let spotlight_masks: Vec<SpotlightMask> = self
            .items
            .iter()
            .filter_map(SpotlightMask::from_annotation)
            .chain(self.draft.as_ref().and_then(SpotlightMask::from_annotation))
            .collect();
        let mut spotlight_drawn = false;
        for (index, item) in self.items.iter().enumerate() {
            if Some(index) == editing_label {
                continue;
            }
            if matches!(item, Annotation::Spotlight { .. }) {
                if !spotlight_drawn {
                    draw_spotlight_union(&spotlight_masks, bgra, width, height, origin, clip);
                    spotlight_drawn = true;
                }
                continue;
            }
            if let Annotation::Restore {
                mode,
                rect,
                points,
                brush_radius,
            } = item
            {
                if let Some(base) = base.as_deref() {
                    draw_restore_annotation(
                        *mode,
                        *rect,
                        points,
                        *brush_radius,
                        base,
                        bgra,
                        width,
                        height,
                        origin,
                        clip,
                    );
                }
                continue;
            }
            draw_annotation(item, bgra, width, height, origin, clip, watermark_origin);
        }
        if let Some(item) = self.draft.as_ref() {
            if matches!(item, Annotation::Spotlight { .. }) {
                if !spotlight_drawn {
                    draw_spotlight_union(&spotlight_masks, bgra, width, height, origin, clip);
                }
            } else if let Annotation::Restore {
                mode,
                rect,
                points,
                brush_radius,
            } = item
            {
                if let Some(base) = base.as_deref() {
                    draw_restore_annotation(
                        *mode,
                        *rect,
                        points,
                        *brush_radius,
                        base,
                        bgra,
                        width,
                        height,
                        origin,
                        clip,
                    );
                }
            } else {
                draw_annotation(item, bgra, width, height, origin, clip, watermark_origin);
            }
        }
        // 框选拖拽打码过程中实时绘制高对比度虚线引导框线（导出合成时 draft 为 None，不会写入成图）。
        if let Some(Annotation::Mosaic {
            mode: StrokeMode::Rect,
            rect,
            ..
        }) = &self.draft
        {
            if rect.width >= 2 && rect.height >= 2 {
                let tl = PhysicalPoint::new(rect.x, rect.y);
                let tr = PhysicalPoint::new(rect.right(), rect.y);
                let br = PhysicalPoint::new(rect.right(), rect.bottom());
                let bl = PhysicalPoint::new(rect.x, rect.bottom());
                let guide = Rgba {
                    a: 0xE6,
                    ..crate::theme::ACCENT
                };
                let p = draw_styled_segment(
                    tl,
                    tr,
                    guide,
                    1.6,
                    LineStyle::Dash,
                    0.0,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
                let p = draw_styled_segment(
                    tr,
                    br,
                    guide,
                    1.6,
                    LineStyle::Dash,
                    p,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
                let p = draw_styled_segment(
                    br,
                    bl,
                    guide,
                    1.6,
                    LineStyle::Dash,
                    p,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
                let _ = draw_styled_segment(
                    bl,
                    tl,
                    guide,
                    1.6,
                    LineStyle::Dash,
                    p,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
            }
        }
        if let Some(pd) = &self.polyline_draft {
            let mut phase = 0.0f32;
            for w in pd.points.windows(2) {
                phase = draw_styled_segment(
                    w[0],
                    w[1],
                    pd.color,
                    pd.thickness,
                    pd.line_style,
                    phase,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
            }
            if let Some(&last) = pd.points.last() {
                if (pd.preview.x - last.x).abs() >= 2 || (pd.preview.y - last.y).abs() >= 2 {
                    let preview_color = Rgba::new(pd.color.r, pd.color.g, pd.color.b, 200);
                    let _ = draw_styled_segment(
                        last,
                        pd.preview,
                        preview_color,
                        pd.thickness,
                        pd.line_style,
                        phase,
                        bgra,
                        width,
                        height,
                        origin,
                        clip,
                    );
                }
            }
        }
        if let Some(edit) = &self.editing_text {
            let display = format!("{}|", edit.text);
            draw_text_label(
                edit.pos,
                &display,
                edit.color,
                edit.font_size,
                edit.bold,
                edit.italic,
                edit.outline,
                edit.background,
                edit.underline,
                bgra,
                width,
                height,
                origin,
                clip,
            );
        }
        if let Some(edit) = &self.label_edit {
            let display = format!("{}|", edit.text);
            draw::draw_label_annotation(
                edit.dot,
                &display,
                edit.color,
                edit.box_color,
                edit.font_px,
                bgra,
                width,
                height,
                origin,
                clip,
            );
        }
        if let Some(area) = self.eraser_rect {
            let tl = PhysicalPoint::new(area.x, area.y);
            let tr = PhysicalPoint::new(area.right(), area.y);
            let br = PhysicalPoint::new(area.right(), area.bottom());
            let bl = PhysicalPoint::new(area.x, area.bottom());
            let c = Rgba::new(0xFF, 0x3B, 0x30, 0xCC);
            draw_styled_segment(
                tl,
                tr,
                c,
                1.5,
                LineStyle::Dash,
                0.0,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_styled_segment(
                tr,
                br,
                c,
                1.5,
                LineStyle::Dash,
                0.0,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_styled_segment(
                br,
                bl,
                c,
                1.5,
                LineStyle::Dash,
                0.0,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_styled_segment(
                bl,
                tl,
                c,
                1.5,
                LineStyle::Dash,
                0.0,
                bgra,
                width,
                height,
                origin,
                clip,
            );
        }
    }

    /// 将标注合成到裁剪后的导出帧中。
    ///
    /// 导出前先完成当前草稿，语义与鼠标松开一致：有效草稿提交为图元，不足阈值的草稿丢弃，
    /// 橡皮擦按当前预览范围执行删除；随后只渲染已提交图元，避免未完成草稿以及仅用于绘制
    /// 提示的高对比虚线引导框被烘入导出图。
    pub fn composite_onto_frame(&mut self, frame: &mut CapturedFrame) {
        self.commit_text();
        self.commit_polyline();
        self.finish_draw();
        if self.items.is_empty() {
            return;
        }
        let origin = PhysicalPoint::new(frame.bounds.x, frame.bounds.y);
        let w = frame.width() as usize;
        let h = frame.height() as usize;
        self.render_onto(&mut frame.bgra, w, h, origin, None, None);
    }
}

/// 判断点击是否命中已有图形以触发二次选中编辑：
/// 实心图形与紧凑图形命中内部即可选中，大型空心框仅命中边框附近（保留在其内部嵌套画新图形的能力）。
fn shape_hit_for_select(
    kind: ShapeKind,
    rect: PhysicalRect,
    thickness: f32,
    filled: bool,
    pt: PhysicalPoint,
) -> bool {
    let tol = (thickness * 0.5 + 10.0).max(12.0);
    let pad = tol.ceil() as i32;
    if pt.x < rect.x - pad
        || pt.x > rect.right() + pad
        || pt.y < rect.y - pad
        || pt.y > rect.bottom() + pad
    {
        return false;
    }
    let compact = rect.width <= 120 && rect.height <= 120;
    match kind {
        ShapeKind::Rect => {
            if filled || compact {
                return rect.contains(pt);
            }
            let tl = PhysicalPoint::new(rect.x, rect.y);
            let tr = PhysicalPoint::new(rect.right(), rect.y);
            let br = PhysicalPoint::new(rect.right(), rect.bottom());
            let bl = PhysicalPoint::new(rect.x, rect.bottom());
            dist_to_segment(pt, tl, tr) <= tol
                || dist_to_segment(pt, tr, br) <= tol
                || dist_to_segment(pt, br, bl) <= tol
                || dist_to_segment(pt, bl, tl) <= tol
        }
        ShapeKind::Ellipse => {
            let rx = (rect.width as f32 * 0.5).max(1.0);
            let ry = (rect.height as f32 * 0.5).max(1.0);
            let cx = rect.x as f32 + rx;
            let cy = rect.y as f32 + ry;
            let nx = (pt.x as f32 - cx) / rx;
            let ny = (pt.y as f32 - cy) / ry;
            let norm = nx.hypot(ny);
            if filled || compact {
                return norm <= 1.05;
            }
            if norm < 1e-4 {
                return false;
            }
            let gx = nx / rx;
            let gy = ny / ry;
            let dist = ((norm - 1.0) / gx.hypot(gy)).abs();
            dist <= tol
        }
    }
}

fn hash_annotation(item: &Annotation, h: &mut DefaultHasher) {
    match item {
        Annotation::Shape {
            kind,
            rect,
            color,
            thickness,
            line_style,
            filled,
            corner_radius,
        } => {
            0u8.hash(h);
            (*kind as u8).hash(h);
            (rect.x, rect.y, rect.width, rect.height).hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
            thickness.to_bits().hash(h);
            (*line_style as u8).hash(h);
            filled.hash(h);
            corner_radius.to_bits().hash(h);
        }
        Annotation::Spotlight {
            kind,
            rect,
            corner_radius,
            opacity,
        } => {
            9u8.hash(h);
            (*kind as u8).hash(h);
            (rect.x, rect.y, rect.width, rect.height).hash(h);
            corner_radius.to_bits().hash(h);
            opacity.hash(h);
        }
        Annotation::Arrow {
            start,
            end,
            control,
            color,
            thickness,
            style,
        } => {
            1u8.hash(h);
            (start.x, start.y, end.x, end.y).hash(h);
            control.map(|c| (c.x, c.y)).hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
            thickness.to_bits().hash(h);
            (*style as u8).hash(h);
        }
        Annotation::Polyline {
            points,
            controls,
            color,
            thickness,
            line_style,
        } => {
            6u8.hash(h);
            points.len().hash(h);
            for p in points {
                (p.x, p.y).hash(h);
            }
            controls.len().hash(h);
            for c in controls {
                c.map(|pt| (pt.x, pt.y)).hash(h);
            }
            (color.r, color.g, color.b, color.a).hash(h);
            thickness.to_bits().hash(h);
            (*line_style as u8).hash(h);
        }
        Annotation::Pen {
            points,
            color,
            thickness,
            line_style,
        } => {
            2u8.hash(h);
            points.len().hash(h);
            for p in points {
                (p.x, p.y).hash(h);
            }
            (color.r, color.g, color.b, color.a).hash(h);
            thickness.to_bits().hash(h);
            (*line_style as u8).hash(h);
        }
        Annotation::Text {
            pos,
            text,
            color,
            font_size,
            bold,
            italic,
            outline,
            background,
            underline,
        } => {
            3u8.hash(h);
            (pos.x, pos.y, font_size, bold, italic, outline).hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
            match background {
                Some(bg) => {
                    1u8.hash(h);
                    (bg.r, bg.g, bg.b, bg.a).hash(h);
                }
                None => 0u8.hash(h),
            }
            underline.hash(h);
            text.hash(h);
        }
        Annotation::Label {
            dot,
            text,
            color,
            box_color,
            font_px,
        } => {
            8u8.hash(h);
            (dot.x, dot.y, font_px).hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
            (box_color.r, box_color.g, box_color.b, box_color.a).hash(h);
            text.hash(h);
        }
        Annotation::Step {
            center,
            number,
            format,
            color,
            size,
        } => {
            4u8.hash(h);
            (center.x, center.y, number, *format as u8, size).hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
        }
        Annotation::Mosaic {
            mode,
            rect,
            points,
            brush_radius,
            effect,
            strength,
        } => {
            5u8.hash(h);
            (*mode as u8, *effect as u8, strength).hash(h);
            (rect.x, rect.y, rect.width, rect.height).hash(h);
            brush_radius.to_bits().hash(h);
            points.len().hash(h);
            for p in points {
                (p.x, p.y).hash(h);
            }
        }
        Annotation::Watermark {
            text,
            color,
            font_size,
            opacity,
            angle_deg,
            spacing,
            offset_x,
            offset_y,
        } => {
            7u8.hash(h);
            text.hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
            (font_size, opacity, angle_deg, spacing, offset_x, offset_y).hash(h);
        }
        Annotation::Restore {
            mode,
            rect,
            points,
            brush_radius,
        } => {
            10u8.hash(h);
            (*mode as u8).hash(h);
            (rect.x, rect.y, rect.width, rect.height).hash(h);
            brush_radius.to_bits().hash(h);
            points.len().hash(h);
            for p in points {
                (p.x, p.y).hash(h);
            }
        }
    }
}

/// 颜色型标注的主颜色 alpha 对应的人眼不透明度百分比（0–100）。
fn alpha_to_opacity_percent(alpha: u8) -> i32 {
    (alpha as i32 * 100 + 127) / 255
}

/// 不透明度百分比（10–100）换算为 alpha 字节。
fn opacity_percent_to_alpha(percent: i32) -> u8 {
    ((percent.clamp(10, 100) * 255 + 50) / 100).clamp(0, 255) as u8
}

/// 按百分点增量调整单条标注的不透明度；不支持的类型返回 `false`。
fn adjust_annotation_opacity(item: &mut Annotation, delta_percent: i32) -> bool {
    match item {
        Annotation::Shape { color, .. }
        | Annotation::Arrow { color, .. }
        | Annotation::Polyline { color, .. }
        | Annotation::Pen { color, .. }
        | Annotation::Text { color, .. }
        | Annotation::Label { color, .. }
        | Annotation::Step { color, .. } => {
            let current = alpha_to_opacity_percent(color.a);
            let next = (current + delta_percent).clamp(10, 100);
            let next_alpha = opacity_percent_to_alpha(next);
            if next_alpha == color.a {
                return false;
            }
            color.a = next_alpha;
            true
        }
        Annotation::Spotlight { opacity, .. } | Annotation::Watermark { opacity, .. } => {
            let current = *opacity as i32;
            let next = (current + delta_percent).clamp(5, 100);
            if next == current {
                return false;
            }
            *opacity = next as u8;
            true
        }
        Annotation::Mosaic { .. } | Annotation::Restore { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_fits_for_test(
        text: &str,
        font_size: u32,
        bold: bool,
        italic: bool,
        editing: bool,
    ) -> bool {
        let px = font_size.max(10).min(i32::MAX as u32) as i32;
        let content = crate::text::measure_canvas_text_metrics_px(text, px, bold, italic);
        if content.clipped {
            return false;
        }
        !editing
            || !crate::text::measure_canvas_text_metrics_px(&format!("{text}|"), px, bold, italic)
                .clipped
    }

    fn overflow_style_fixture(
        target_size: u32,
        target_bold: bool,
        target_italic: bool,
        target_editing: bool,
    ) -> String {
        (1..300)
            .flat_map(|count| {
                ["界", "W", "i", ".", " ", "|", "'", "`"]
                    .map(|ch| ch.repeat(count))
            })
            .find(|text| {
                text_fits_for_test(text, 40, false, false, true)
                    && !text_fits_for_test(
                        text,
                        target_size,
                        target_bold,
                        target_italic,
                        target_editing,
                    )
            })
            .unwrap_or_else(|| {
                panic!(
                    "fixture must fit the baseline and overflow target size={target_size}, bold={target_bold}, italic={target_italic}, editing={target_editing}"
                )
            })
    }

    fn text_canvas() -> AnnotationCanvas {
        AnnotationCanvas {
            text_size: 40,
            text_bold: false,
            text_italic: false,
            text_outline: false,
            ..Default::default()
        }
    }

    fn assert_edit_style_rejected(
        target_size: u32,
        target_bold: bool,
        target_italic: bool,
        action: impl FnOnce(&mut AnnotationCanvas),
    ) {
        let text = overflow_style_fixture(target_size, target_bold, target_italic, true);
        let mut canvas = text_canvas();
        canvas.select_tool(ToolKind::Text);
        canvas.begin_draw(PhysicalPoint::new(40, 40));
        for ch in text.chars() {
            assert!(canvas.push_text_char(ch));
        }
        let before = canvas.editing_text.clone().expect("editing text");
        action(&mut canvas);
        let edit = canvas.editing_text.as_ref().expect("editing text");
        assert_eq!(canvas.text_size, 40);
        assert!(!canvas.text_bold);
        assert!(!canvas.text_italic);
        assert_eq!(edit.text, before.text);
        assert_eq!(edit.font_size, before.font_size);
        assert_eq!(edit.bold, before.bold);
        assert_eq!(edit.italic, before.italic);
        assert!(!text_edit_is_clipped(edit));
    }

    fn assert_recent_style_rejected(
        target_size: u32,
        target_bold: bool,
        target_italic: bool,
        action: impl FnOnce(&mut AnnotationCanvas),
    ) {
        let text = overflow_style_fixture(target_size, target_bold, target_italic, true);
        let mut canvas = text_canvas();
        canvas.select_tool(ToolKind::Text);
        canvas.begin_draw(PhysicalPoint::new(40, 40));
        for ch in text.chars() {
            assert!(canvas.push_text_char(ch));
        }
        canvas.commit_text();
        let before = match &canvas.items[0] {
            Annotation::Text {
                text,
                font_size,
                bold,
                italic,
                ..
            } => (text.clone(), *font_size, *bold, *italic),
            _ => panic!("expected committed text"),
        };
        action(&mut canvas);
        let Annotation::Text {
            text,
            font_size,
            bold,
            italic,
            ..
        } = &canvas.items[0]
        else {
            panic!("expected committed text");
        };
        assert_eq!(canvas.text_size, 40);
        assert!(!canvas.text_bold);
        assert!(!canvas.text_italic);
        assert_eq!(text, &before.0);
        assert_eq!(*font_size, before.1);
        assert_eq!(*bold, before.2);
        assert_eq!(*italic, before.3);
        assert!(!text_edit_candidate_is_clipped(
            text, *font_size, *bold, *italic
        ));
    }

    #[test]
    fn text_edit_centers_caret_on_click_and_updates_when_resizing() {
        let mut canvas = AnnotationCanvas::default();
        canvas.select_tool(ToolKind::Text);
        let click = PhysicalPoint::new(200, 300);
        canvas.begin_draw(click);

        let edit = canvas.editing_text.as_ref().expect("editing_text active");
        assert_eq!(edit.anchor, click);
        assert!(
            edit.pos.y < click.y,
            "top-left render origin should sit above clicked caret center"
        );

        let pos_default = edit.pos.y;
        canvas.set_thickness_value(64.0);
        let pos_64 = canvas.editing_text.as_ref().unwrap().pos.y;
        assert!(
            pos_64 < pos_default,
            "larger font size must shift render origin higher to keep caret centered on click"
        );
    }

    #[test]
    fn pen_highlight_preserves_base_style_and_blends_absolute_pixels() {
        let mut canvas = AnnotationCanvas::default();
        let base_color = Rgba::new(0xFF, 0, 0, 0xFF);
        canvas.color = base_color;
        canvas.thickness = 6.0;
        canvas.select_tool(ToolKind::Pen);
        canvas.toggle_pen_highlight();
        canvas.begin_draw(PhysicalPoint::new(8, 32));
        canvas.update_draw(PhysicalPoint::new(8, 32), PhysicalPoint::new(56, 32));

        let draft = canvas.draft.clone().expect("pen draft should exist");
        match &draft {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, Rgba::new(0xFF, 0, 0, PEN_HIGHLIGHT_ALPHA));
                assert_eq!(*thickness, PEN_HIGHLIGHT_THICKNESS);
            }
            _ => panic!("expected a pen draft"),
        }
        assert_eq!(canvas.color, base_color);
        assert_eq!(canvas.thickness, 6.0);

        let mut bgra = vec![0xFF; 64 * 64 * 4];
        draw_annotation(
            &draft,
            &mut bgra,
            64,
            64,
            PhysicalPoint::new(0, 0),
            None,
            None,
        );
        let offset = (32 * 64 + 32) * 4;
        assert_eq!(&bgra[offset..offset + 4], &[166, 166, 255, 255]);

        canvas.finish_draw();

        let changed_color = Rgba::new(0x00, 0xFF, 0x00, 0xFF);
        canvas.set_color(changed_color);
        assert_eq!(canvas.color, changed_color);
        assert_eq!(canvas.thickness, 6.0);
        assert_eq!(canvas.current_size_value(), PEN_HIGHLIGHT_THICKNESS as u32);
        match &canvas.items[0] {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, Rgba::new(0xFF, 0, 0, PEN_HIGHLIGHT_ALPHA));
                assert_eq!(*thickness, PEN_HIGHLIGHT_THICKNESS);
            }
            _ => panic!("expected a committed pen"),
        }

        canvas.set_color(base_color);
        canvas.toggle_pen_highlight();

        // 关闭预设后继续调整基准样式，也不应追溯修改已提交的高亮图元。
        canvas.set_color(changed_color);
        canvas.set_thickness_value(12.0);
        match &canvas.items[0] {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, Rgba::new(0xFF, 0, 0, PEN_HIGHLIGHT_ALPHA));
                assert_eq!(*thickness, PEN_HIGHLIGHT_THICKNESS);
            }
            _ => panic!("expected a committed pen"),
        }
        canvas.set_color(base_color);
        canvas.set_thickness_value(6.0);
        canvas.select_tool(ToolKind::Shape);
        canvas.begin_draw(PhysicalPoint::new(4, 4));
        match canvas.draft.as_ref().expect("shape draft should exist") {
            Annotation::Shape {
                color, thickness, ..
            } => {
                assert_eq!(*color, base_color);
                assert_eq!(*thickness, 6.0);
            }
            _ => panic!("expected a shape draft"),
        }
        assert_eq!(canvas.color, base_color);
        assert_eq!(canvas.thickness, 6.0);
        assert!(matches!(
            &canvas.items[0],
            Annotation::Pen { color, .. } if color.a == PEN_HIGHLIGHT_ALPHA
        ));
    }

    #[test]
    fn pen_highlight_toggle_preserves_ordinary_pen_reedit() {
        let mut canvas = AnnotationCanvas::default();
        let original = Rgba::new(0xFF, 0, 0, 0xFF);
        canvas.color = original;
        canvas.thickness = 6.0;
        canvas.select_tool(ToolKind::Pen);
        canvas.begin_draw(PhysicalPoint::new(8, 32));
        canvas.update_draw(PhysicalPoint::new(8, 32), PhysicalPoint::new(56, 32));
        canvas.finish_draw();

        // 没有绘制高亮时，往返开关不能丢失普通 Pen 的最近图元编辑关联。
        canvas.toggle_pen_highlight();
        canvas.toggle_pen_highlight();
        let changed = Rgba::new(0x00, 0xFF, 0x00, 0xFF);
        canvas.set_color(changed);
        canvas.set_thickness_value(12.0);
        match &canvas.items[0] {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, changed);
                assert_eq!(*thickness, 12.0);
            }
            _ => panic!("expected an ordinary committed pen"),
        }

        // 即使普通 Pen 的数值恰好与预设相同，也不能靠 alpha／线宽猜测图元类型。
        let mut same_style = AnnotationCanvas {
            color: Rgba::new(0x12, 0x34, 0x56, PEN_HIGHLIGHT_ALPHA),
            thickness: PEN_HIGHLIGHT_THICKNESS,
            ..Default::default()
        };
        same_style.select_tool(ToolKind::Pen);
        same_style.begin_draw(PhysicalPoint::new(8, 32));
        same_style.update_draw(PhysicalPoint::new(8, 32), PhysicalPoint::new(56, 32));
        same_style.finish_draw();
        same_style.toggle_pen_highlight();
        same_style.toggle_pen_highlight();
        same_style.set_color(changed);
        same_style.set_thickness_value(8.0);
        match &same_style.items[0] {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, changed);
                assert_eq!(*thickness, 8.0);
            }
            _ => panic!("expected a same-style ordinary committed pen"),
        }
    }

    #[test]
    fn pen_highlight_thickness_is_independent_and_editable() {
        let mut canvas = AnnotationCanvas {
            color: Rgba::new(0xFF, 0, 0, 0xFF),
            thickness: 6.0,
            ..Default::default()
        };
        canvas.select_tool(ToolKind::Pen);
        canvas.toggle_pen_highlight();
        assert_eq!(canvas.current_size_value(), 20);
        assert!(canvas.adjust_thickness(1));
        assert_eq!(canvas.current_size_value(), 22);
        assert_eq!(canvas.thickness, 6.0);
        assert!(canvas.adjust_thickness(-1));
        assert_eq!(canvas.current_size_value(), 20);

        canvas.set_thickness_value(32.0);
        assert_eq!(canvas.current_size_value(), 32);
        assert_eq!(canvas.thickness, 6.0);
        canvas.begin_draw(PhysicalPoint::new(8, 32));
        canvas.update_draw(PhysicalPoint::new(8, 32), PhysicalPoint::new(56, 32));
        match canvas.draft.as_ref().expect("highlight draft") {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, Rgba::new(0xFF, 0, 0, PEN_HIGHLIGHT_ALPHA));
                assert_eq!(*thickness, 32.0);
            }
            _ => panic!("expected a highlight pen draft"),
        }
        canvas.finish_draw();

        // 开启状态下调整最近高亮，普通基准粗细仍隔离。
        canvas.set_thickness_value(40.0);
        assert_eq!(canvas.current_size_value(), 40);
        assert_eq!(canvas.thickness, 6.0);
        match &canvas.items[0] {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, Rgba::new(0xFF, 0, 0, PEN_HIGHLIGHT_ALPHA));
                assert_eq!(*thickness, 40.0);
            }
            _ => panic!("expected a committed highlight pen"),
        }

        // 关闭后普通控件不得追溯修改高亮；重新开启保留会话内宽度。
        canvas.toggle_pen_highlight();
        canvas.set_thickness_value(12.0);
        assert_eq!(canvas.thickness, 12.0);
        assert_eq!(canvas.current_size_value(), 12);
        match &canvas.items[0] {
            Annotation::Pen { thickness, .. } => assert_eq!(*thickness, 40.0),
            _ => panic!("expected a committed highlight pen"),
        }
        canvas.toggle_pen_highlight();
        assert_eq!(canvas.current_size_value(), 40);
        assert_eq!(canvas.thickness, 12.0);
        canvas.begin_draw(PhysicalPoint::new(8, 64));
        canvas.update_draw(PhysicalPoint::new(8, 64), PhysicalPoint::new(56, 64));
        canvas.finish_draw();
        match &canvas.items[1] {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, Rgba::new(0xFF, 0, 0, PEN_HIGHLIGHT_ALPHA));
                assert_eq!(*thickness, 40.0);
            }
            _ => panic!("expected a second highlight pen"),
        }

        // 最近图元是普通 Pen 时，高亮态调粗只改预设，不改普通图元。
        let mut ordinary = AnnotationCanvas {
            thickness: 6.0,
            ..Default::default()
        };
        ordinary.select_tool(ToolKind::Pen);
        ordinary.begin_draw(PhysicalPoint::new(8, 32));
        ordinary.update_draw(PhysicalPoint::new(8, 32), PhysicalPoint::new(56, 32));
        ordinary.finish_draw();
        ordinary.toggle_pen_highlight();
        ordinary.set_thickness_value(30.0);
        assert_eq!(ordinary.current_size_value(), 30);
        assert_eq!(ordinary.thickness, 6.0);
        match &ordinary.items[0] {
            Annotation::Pen { thickness, .. } => assert_eq!(*thickness, 6.0),
            _ => panic!("expected an ordinary pen"),
        }
        ordinary.toggle_pen_highlight();
        ordinary.set_thickness_value(10.0);
        match &ordinary.items[0] {
            Annotation::Pen { thickness, .. } => assert_eq!(*thickness, 10.0),
            _ => panic!("expected an ordinary pen"),
        }
    }

    #[test]
    fn pen_highlight_thickness_updates_only_matching_draft() {
        let mut highlighted = AnnotationCanvas {
            color: Rgba::new(0xFF, 0, 0, 0xFF),
            thickness: 6.0,
            ..Default::default()
        };
        highlighted.select_tool(ToolKind::Pen);
        highlighted.toggle_pen_highlight();
        highlighted.begin_draw(PhysicalPoint::new(8, 32));
        highlighted.update_draw(PhysicalPoint::new(8, 32), PhysicalPoint::new(56, 32));
        highlighted.set_thickness_value(36.0);
        assert_eq!(highlighted.thickness, 6.0);
        assert_eq!(highlighted.current_size_value(), 36);
        match highlighted.draft.as_ref().expect("highlight draft") {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, Rgba::new(0xFF, 0, 0, PEN_HIGHLIGHT_ALPHA));
                assert_eq!(*thickness, 36.0);
            }
            _ => panic!("expected a highlight pen draft"),
        }
        highlighted.finish_draw();
        match &highlighted.items[0] {
            Annotation::Pen { thickness, .. } => assert_eq!(*thickness, 36.0),
            _ => panic!("expected a committed highlight pen"),
        }

        let mut ordinary = AnnotationCanvas {
            thickness: 6.0,
            ..Default::default()
        };
        ordinary.select_tool(ToolKind::Pen);
        ordinary.begin_draw(PhysicalPoint::new(8, 32));
        ordinary.update_draw(PhysicalPoint::new(8, 32), PhysicalPoint::new(56, 32));
        ordinary.toggle_pen_highlight();
        ordinary.set_thickness_value(28.0);
        assert_eq!(ordinary.thickness, 6.0);
        assert_eq!(ordinary.current_size_value(), 28);
        match ordinary.draft.as_ref().expect("ordinary draft") {
            Annotation::Pen { thickness, .. } => assert_eq!(*thickness, 6.0),
            _ => panic!("expected an ordinary pen draft"),
        }
        ordinary.finish_draw();
        ordinary.toggle_pen_highlight();
        ordinary.set_thickness_value(10.0);
        match &ordinary.items[0] {
            Annotation::Pen { thickness, .. } => assert_eq!(*thickness, 10.0),
            _ => panic!("expected an ordinary committed pen"),
        }
    }

    #[test]
    fn pen_highlight_draft_style_is_captured_at_begin_draw() {
        let changed = Rgba::new(0x00, 0xFF, 0x00, 0xFF);
        let mut highlighted = AnnotationCanvas {
            color: Rgba::new(0xFF, 0, 0, 0xFF),
            thickness: 6.0,
            ..Default::default()
        };
        highlighted.select_tool(ToolKind::Pen);
        highlighted.toggle_pen_highlight();
        highlighted.begin_draw(PhysicalPoint::new(8, 32));
        highlighted.update_draw(PhysicalPoint::new(8, 32), PhysicalPoint::new(56, 32));
        // 直接状态机调用也要保留草稿创建时的派生样式，不能按提交瞬间的开关反推。
        highlighted.toggle_pen_highlight();
        highlighted.finish_draw();
        highlighted.set_color(changed);
        highlighted.set_thickness_value(12.0);
        match &highlighted.items[0] {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, Rgba::new(0xFF, 0, 0, PEN_HIGHLIGHT_ALPHA));
                assert_eq!(*thickness, PEN_HIGHLIGHT_THICKNESS);
            }
            _ => panic!("expected a committed highlight pen"),
        }

        let mut ordinary = AnnotationCanvas {
            color: Rgba::new(0xFF, 0, 0, 0xFF),
            thickness: 6.0,
            ..Default::default()
        };
        ordinary.select_tool(ToolKind::Pen);
        ordinary.begin_draw(PhysicalPoint::new(8, 32));
        ordinary.toggle_pen_highlight();
        ordinary.update_draw(PhysicalPoint::new(8, 32), PhysicalPoint::new(56, 32));
        ordinary.finish_draw();
        ordinary.toggle_pen_highlight();
        ordinary.set_color(changed);
        ordinary.set_thickness_value(12.0);
        match &ordinary.items[0] {
            Annotation::Pen {
                color, thickness, ..
            } => {
                assert_eq!(*color, changed);
                assert_eq!(*thickness, 12.0);
            }
            _ => panic!("expected an ordinary committed pen"),
        }
    }

    #[test]
    fn text_hit_test_rejects_empty_space_after_narrow_ascii() {
        let annotation = Annotation::Text {
            pos: PhysicalPoint::new(10, 10),
            text: "iiiiiiiiii".into(),
            color: DEFAULT_COLOR,
            font_size: 40,
            bold: false,
            italic: false,
            outline: false,
            background: None,
            underline: false,
        };

        assert!(!annotation_hit_test(
            &annotation,
            PhysicalPoint::new(250, 20),
            0.0
        ));
    }

    fn fixed_label_measure() -> impl Fn(&str, i32, bool, bool) -> CanvasTextMetrics {
        |_text: &str, _px: i32, _bold: bool, _italic: bool| CanvasTextMetrics {
            width: 40.0,
            height: 20.0,
            mask_width: 40,
            mask_height: 20,
            pad_left: 0,
            pad_top: 0,
            clipped: false,
        }
    }

    fn label_canvas() -> AnnotationCanvas {
        AnnotationCanvas {
            color: Rgba::new(0xFF, 0, 0, 0xFF),
            label_font_pt: 15,
            label_scale: 1.0,
            ..Default::default()
        }
    }

    fn label_annotation(dot: PhysicalPoint, text: &str, color: Rgba, font_px: u32) -> Annotation {
        Annotation::Label {
            dot,
            text: text.into(),
            color,
            box_color: LABEL_BOX_COLOR,
            font_px,
        }
    }

    #[test]
    fn label_geometry_matches_frozen_feishu_pixels() {
        let measure = fixed_label_measure();
        let geometry = label_geometry(PhysicalPoint::new(100, 100), "Tag", 20, &measure);
        assert_eq!(geometry.dot, PhysicalRect::new(95, 95, 10, 10));
        assert_eq!(geometry.box_rect, PhysicalRect::new(118, 72, 70, 56));
        assert_eq!(geometry.text, PhysicalRect::new(133, 90, 40, 20));
        assert_eq!(
            geometry.tail,
            [
                PhysicalPoint::new(109, 100),
                PhysicalPoint::new(118, 91),
                PhysicalPoint::new(118, 109),
            ]
        );
        assert_eq!(geometry.selection, PhysicalRect::new(81, 58, 121, 84));
        assert_eq!(
            geometry.content,
            PhysicalRect::new(95, 72, 93, 56),
            "content must exclude the selection margin"
        );
        assert!(!geometry.clipped);
        assert_eq!(LABEL_BOX_COLOR, Rgba::new(0, 0, 0, 0xFF));
        assert_eq!(LABEL_SELECTION_COLOR, Rgba::new(0x5D, 0x92, 0xF0, 0xFF));
    }

    #[test]
    fn label_pt_px_scaling_matches_ui_and_prefs_range() {
        assert_eq!(label_pt_to_px(12, 1.0), 16);
        assert_eq!(label_pt_to_px(12, 1.5), 24);
        assert_eq!(label_pt_to_px(48, 3.0), 192);
        assert_eq!(label_px_to_pt(24, 1.5), 12);
        assert_eq!(label_px_to_pt(192, 3.0), 48);

        let mut canvas = label_canvas();
        canvas.select_tool(ToolKind::Label);
        assert_eq!(canvas.label_font_px(), 20);
        canvas.set_label_font_pt(48);
        assert_eq!(canvas.label_font_px(), 64);
        assert!(!canvas.adjust_thickness(1), "wheel must stop at 48pt");
        assert_eq!(canvas.label_font_pt, 48);
        canvas.label_scale = 1.5;
        assert_eq!(canvas.label_font_px(), 96);
        canvas.label_scale = 3.0;
        assert_eq!(canvas.label_font_px(), 192);
    }

    #[test]
    fn label_click_enters_edit_and_commit_pushes_annotation() {
        let mut canvas = label_canvas();
        canvas.select_tool(ToolKind::Label);
        let dot = PhysicalPoint::new(120, 80);
        canvas.begin_draw(dot);

        let edit = canvas.label_edit.as_ref().expect("label edit active");
        assert_eq!(edit.dot(), dot);
        assert_eq!(edit.font_px(), 20);
        assert_eq!(edit.color, Rgba::new(0xFF, 0, 0, 0xFF));
        assert!(canvas.is_editing_text());
        assert!(canvas.has_renderables());

        for ch in "标签".chars() {
            assert!(canvas.push_text_char(ch));
        }
        assert!(canvas.push_text_char('\r'));
        assert!(canvas.label_edit.is_none());
        assert!(!canvas.is_editing_text());
        match &canvas.items[0] {
            Annotation::Label {
                dot: d,
                text,
                color,
                box_color,
                font_px,
            } => {
                assert_eq!(*d, dot);
                assert_eq!(text, "标签");
                assert_eq!(*color, Rgba::new(0xFF, 0, 0, 0xFF));
                assert_eq!(*box_color, LABEL_BOX_COLOR);
                assert_eq!(*font_px, 20);
            }
            _ => panic!("expected committed label"),
        }
        assert!(canvas.undo());
        assert!(canvas.redo());

        // 空文本提交不留下图元。
        canvas.begin_draw(PhysicalPoint::new(10, 10));
        assert!(canvas.push_text_char('\r'));
        assert_eq!(canvas.items.len(), 1);
    }

    #[test]
    fn label_fingerprint_tracks_editing_text() {
        let mut canvas = label_canvas();
        canvas.select_tool(ToolKind::Label);
        canvas.begin_draw(PhysicalPoint::new(100, 100));
        let empty = canvas.render_fingerprint();
        assert!(canvas.push_text_char('A'));
        assert_ne!(empty, canvas.render_fingerprint());
        canvas.push_text_char('\r');
        assert_eq!(canvas.selected_label_index(), Some(0));
        assert!(canvas.active_label_geometry().is_some());
    }

    #[test]
    fn label_box_color_is_independent_and_syncs_with_selection() {
        let mut canvas = label_canvas();
        canvas.select_tool(ToolKind::Label);
        let main = Rgba::new(0xFF, 0, 0, 0xFF);
        let white_bg = Rgba::new(0xFF, 0xFF, 0xFF, 0xFF);
        canvas.set_color(main);
        assert!(canvas.set_label_box_color(white_bg));
        // 底色与主颜色互不影响，避免「红字落在深底」这种跟随换色后的不可读组合。
        assert_eq!(canvas.color, main);
        assert_eq!(canvas.label_box_color, white_bg);

        // 选中已有标签时，样式条回到该标签自己的底色。
        canvas.items.push(label_annotation(
            PhysicalPoint::new(60, 60),
            "A",
            Rgba::new(0, 0xFF, 0, 0xFF),
            16,
        ));
        assert_eq!(
            canvas.select_label_at(PhysicalPoint::new(60, 60), 1.0),
            Some(0)
        );
        assert_eq!(canvas.label_box_color, LABEL_BOX_COLOR);
    }

    #[test]
    fn label_select_drag_and_undo_redo() {
        let mut canvas = label_canvas();
        canvas.select_tool(ToolKind::Label);
        canvas.items.push(label_annotation(
            PhysicalPoint::new(60, 60),
            "A",
            Rgba::new(0, 0xFF, 0, 0xFF),
            16,
        ));
        let second_color = Rgba::new(0, 0, 0xFF, 0xFF);
        canvas.items.push(label_annotation(
            PhysicalPoint::new(120, 60),
            "B",
            second_color,
            24,
        ));

        let measure = fixed_label_measure();
        let geometry = label_geometry(PhysicalPoint::new(120, 60), "B", 24, &measure);
        let hit = PhysicalPoint::new(geometry.box_rect.x + 5, geometry.box_rect.y + 5);
        assert_eq!(canvas.label_hit_index_at(hit), Some(1));
        assert_eq!(canvas.select_label_at(hit, 1.0), Some(1));
        assert_eq!(canvas.color, second_color);
        assert_eq!(canvas.label_font_pt, 18);
        assert_eq!(canvas.selected_label_index(), Some(1));

        canvas.move_label(
            1,
            PhysicalPoint::new(-50, 9999),
            PhysicalRect::new(0, 0, 500, 300),
        );
        // 整组可见内容（含框）保持在画布内：圆点最多贴到内容边界对应的位置。
        let real_measure = |text: &str, px: i32, bold: bool, italic: bool| {
            crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
        };
        if let Annotation::Label {
            dot, text, font_px, ..
        } = &canvas.items[1]
        {
            let moved = label_geometry(*dot, text, *font_px, &real_measure).content;
            assert_eq!(dot.x, 5, "horizontal clamp must keep the dot inside");
            assert!(moved.x >= 0 && moved.y >= 0);
            assert!(moved.right() <= 500 && moved.bottom() <= 300);
        }

        assert!(canvas.undo());
        assert!(matches!(
            &canvas.items[0],
            Annotation::Label { text, .. } if text == "A"
        ));
        assert!(canvas.redo());
        assert_eq!(canvas.items.len(), 2);
    }

    #[test]
    fn label_double_click_edit_preserves_z_order() {
        let mut canvas = label_canvas();
        canvas.select_tool(ToolKind::Label);
        canvas.items.push(label_annotation(
            PhysicalPoint::new(60, 60),
            "A",
            Rgba::new(0, 0xFF, 0, 0xFF),
            16,
        ));
        canvas.items.push(label_annotation(
            PhysicalPoint::new(200, 60),
            "B",
            Rgba::new(0, 0, 0xFF, 0xFF),
            16,
        ));

        let measure = fixed_label_measure();
        let geometry = label_geometry(PhysicalPoint::new(60, 60), "A", 16, &measure);
        let hit = PhysicalPoint::new(geometry.box_rect.x + 4, geometry.box_rect.y + 4);
        assert!(canvas.begin_label_edit_at(hit, 1.0));
        // 编辑期间原图元保留在列表中（渲染时跳过），Z 序与撤销不会误伤其他图元。
        assert_eq!(canvas.items.len(), 2);
        assert_eq!(canvas.label_edit.as_ref().unwrap().text, "A");
        assert!(canvas.push_text_char('!'));
        // 撤销先放弃本次编辑，不提交、不弹出无关图元。
        assert!(canvas.undo());
        assert!(canvas.label_edit.is_none());
        assert_eq!(canvas.items.len(), 2);
        assert!(matches!(
            &canvas.items[0],
            Annotation::Label { text, .. } if text == "A"
        ));

        assert!(canvas.begin_label_edit_at(hit, 1.0));
        assert!(canvas.push_text_char('!'));
        assert!(canvas.push_text_char('\r'));

        assert_eq!(canvas.items.len(), 2);
        assert!(matches!(
            &canvas.items[0],
            Annotation::Label { text, .. } if text == "A!"
        ));
        assert!(matches!(
            &canvas.items[1],
            Annotation::Label { text, .. } if text == "B"
        ));
    }

    #[test]
    fn label_click_uses_selection_but_eraser_uses_visible_content() {
        let mut canvas = label_canvas();
        canvas.items.push(label_annotation(
            PhysicalPoint::new(80, 80),
            "A",
            Rgba::new(0xFF, 0, 0, 0xFF),
            20,
        ));
        let measure = fixed_label_measure();
        let geometry = label_geometry(PhysicalPoint::new(80, 80), "A", 20, &measure);
        // 点击/双击使用选中外扩范围，边缘也容易命中。
        let inside_margin = PhysicalPoint::new(geometry.selection.x + 2, geometry.selection.y + 2);
        assert_eq!(canvas.label_hit_index_at(inside_margin), Some(0));
        // 橡皮擦与框选只认可见内容，不能擦掉选中外扩的不可见区域。
        assert!(!annotation_hit_test(&canvas.items[0], inside_margin, 0.0));
        assert!(!annotation_intersects_rect(
            &canvas.items[0],
            PhysicalRect::new(geometry.selection.x, geometry.selection.y, 2, 2)
        ));
        let inside_content = PhysicalPoint::new(geometry.content.x + 2, geometry.content.y + 2);
        assert!(annotation_hit_test(&canvas.items[0], inside_content, 0.0));
        assert!(annotation_intersects_rect(
            &canvas.items[0],
            PhysicalRect::new(geometry.content.x, geometry.content.y, 2, 2)
        ));

        // 在选中边距内擦除不应删除标签；擦到可见内容才删除。
        canvas.eraser_size = 10;
        canvas.erase_at(inside_margin);
        assert_eq!(canvas.items.len(), 1);
        canvas.erase_at(inside_content);
        assert!(canvas.items.is_empty());
    }

    #[test]
    fn label_software_render_draws_dot_box_and_text_in_color() {
        let dot = PhysicalPoint::new(60, 60);
        let color = Rgba::new(0xFF, 0x30, 0x30, 0xFF);
        let annotation = label_annotation(dot, "A", color, 20);
        let measure = |text: &str, px: i32, bold: bool, italic: bool| {
            crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
        };
        let geometry = label_geometry(dot, "A", 20, &measure);
        let mut pixels = vec![0xFF; 300 * 200 * 4];
        draw_annotation(
            &annotation,
            &mut pixels,
            300,
            200,
            PhysicalPoint::new(0, 0),
            None,
            None,
        );
        let px = |x: i32, y: i32| -> [u8; 4] {
            let offset = (y as usize * 300 + x as usize) * 4;
            pixels[offset..offset + 4].try_into().unwrap()
        };
        assert_eq!(px(dot.x, dot.y), [0x30, 0x30, 0xFF, 0xFF]);
        let box_bgra = [
            LABEL_BOX_COLOR.b,
            LABEL_BOX_COLOR.g,
            LABEL_BOX_COLOR.r,
            0xFF,
        ];
        assert_eq!(
            px(geometry.box_rect.x + 3, geometry.box_rect.y + 3),
            box_bgra
        );
        assert_eq!(px(dot.x + 14, dot.y), box_bgra);
        let mut text_pixels = 0;
        for y in geometry.text.y..geometry.text.bottom() {
            for x in geometry.text.x..geometry.text.right() {
                if px(x, y) != box_bgra {
                    text_pixels += 1;
                }
            }
        }
        assert!(text_pixels > 0, "label text must be visible inside the box");
    }

    #[test]
    fn label_d2d_render_matches_shared_geometry_colors() {
        let dot = PhysicalPoint::new(60, 60);
        let color = Rgba::new(0xFF, 0x30, 0x30, 0xFF);
        let canvas = AnnotationCanvas {
            items: vec![label_annotation(dot, "A", color, 20)],
            ..Default::default()
        };
        let mut pixels = vec![0xFF; 300 * 200 * 4];
        assert!(d2d::render_canvas_d2d(
            &canvas,
            &mut pixels,
            300,
            200,
            PhysicalPoint::new(0, 0),
            None,
            None,
        ));
        let px = |data: &[u8], x: i32, y: i32| -> [u8; 4] {
            let offset = (y as usize * 300 + x as usize) * 4;
            data[offset..offset + 4].try_into().unwrap()
        };
        let measure = |text: &str, px: i32, bold: bool, italic: bool| {
            crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
        };
        let geometry = label_geometry(dot, "A", 20, &measure);
        let box_bgra = [
            LABEL_BOX_COLOR.b,
            LABEL_BOX_COLOR.g,
            LABEL_BOX_COLOR.r,
            0xFF,
        ];
        assert_eq!(px(&pixels, dot.x, dot.y), [0x30, 0x30, 0xFF, 0xFF]);
        assert_eq!(
            px(&pixels, geometry.box_rect.x + 3, geometry.box_rect.y + 3),
            box_bgra
        );
        assert_eq!(
            px(
                &pixels,
                geometry.box_rect.right() + 10,
                geometry.box_rect.y + 10
            ),
            [0xFF; 4]
        );

        let mut editing = label_canvas();
        editing.select_tool(ToolKind::Label);
        editing.begin_draw(dot);
        assert!(editing.push_text_char('A'));
        let mut editing_pixels = vec![0xFF; 300 * 200 * 4];
        assert!(d2d::render_canvas_d2d(
            &editing,
            &mut editing_pixels,
            300,
            200,
            PhysicalPoint::new(0, 0),
            None,
            None,
        ));
        let editing_geometry = label_geometry(dot, "A|", 20, &measure);
        assert_eq!(px(&editing_pixels, dot.x, dot.y), [0, 0, 0xFF, 0xFF]);
        assert_eq!(
            px(
                &editing_pixels,
                editing_geometry.box_rect.x + 3,
                editing_geometry.box_rect.y + 3
            ),
            box_bgra
        );
    }

    #[test]
    fn label_editing_caret_stays_inside_box() {
        let mut canvas = label_canvas();
        canvas.select_tool(ToolKind::Label);
        canvas.begin_draw(PhysicalPoint::new(50, 50));
        for ch in "标签".chars() {
            assert!(canvas.push_text_char(ch));
        }
        let edit = canvas.label_edit.as_ref().expect("editing label").clone();
        let measure = |text: &str, px: i32, bold: bool, italic: bool| {
            crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
        };
        let editing_geometry = label_geometry(edit.dot(), &format!("{}|", edit.text), 20, &measure);
        let mut committed = AnnotationCanvas::default();
        committed.items.push(label_annotation(
            edit.dot(),
            &edit.text,
            edit.color,
            edit.font_px(),
        ));
        let mut editing_pixels = vec![0xFF; 400 * 160 * 4];
        let mut committed_pixels = vec![0xFF; 400 * 160 * 4];
        canvas.render_onto(
            &mut editing_pixels,
            400,
            160,
            PhysicalPoint::new(0, 0),
            None,
            None,
        );
        committed.render_onto(
            &mut committed_pixels,
            400,
            160,
            PhysicalPoint::new(0, 0),
            None,
            None,
        );
        let mut caret = None;
        for y in 0..160 {
            for x in 0..400 {
                let offset = (y * 400 + x) * 4;
                if editing_pixels[offset..offset + 4] != committed_pixels[offset..offset + 4] {
                    let point = PhysicalPoint::new(x as i32, y as i32);
                    assert!(
                        point.x >= editing_geometry.box_rect.x
                            && point.x <= editing_geometry.box_rect.right()
                            && point.y >= editing_geometry.box_rect.y
                            && point.y <= editing_geometry.box_rect.bottom(),
                        "caret changed pixels outside the editing box at {point:?}"
                    );
                    caret = Some(point);
                }
            }
        }
        assert!(caret.is_some(), "editing caret must change rendered pixels");
    }

    #[test]
    fn label_input_cap_preserves_backspace_and_style_sync() {
        let mut canvas = label_canvas();
        canvas.select_tool(ToolKind::Label);
        canvas.begin_draw(PhysicalPoint::new(40, 40));
        let mut accepted = 0;
        for ch in "界".repeat(300).chars() {
            if !canvas.push_text_char(ch) {
                break;
            }
            accepted += 1;
        }
        assert!(accepted > 0 && accepted < 300);
        let before = canvas
            .label_edit
            .as_ref()
            .expect("editing label")
            .text
            .clone();
        assert!(!label_edit_candidate_is_clipped(&before, 20));
        assert!(!canvas.push_text_char('界'));
        assert!(canvas.push_text_char('\x08'));
        assert!(canvas.push_text_char('界'));
        assert_eq!(
            canvas.label_edit.as_ref().expect("editing label").text,
            before
        );

        // 长文本已接近 mask 上限，清空后重输短文本，再验证颜色与字号同步。
        while canvas.push_text_char('\x08') {
            if canvas
                .label_edit
                .as_ref()
                .is_some_and(|edit| edit.text.is_empty())
            {
                break;
            }
        }
        assert!(canvas.push_text_char('A'));
        let changed = Rgba::new(0, 0xFF, 0, 0xFF);
        canvas.set_color(changed);
        canvas.set_label_font_pt(24);
        let edit = canvas.label_edit.as_ref().expect("editing label");
        assert_eq!(edit.color, changed);
        assert_eq!(edit.font_px, label_pt_to_px(24, 1.0));
        assert!(canvas.push_text_char('\r'));

        canvas.set_color(Rgba::new(0, 0, 0xFF, 0xFF));
        canvas.set_label_font_pt(18);
        match &canvas.items[0] {
            Annotation::Label { color, font_px, .. } => {
                assert_eq!(*color, Rgba::new(0, 0, 0xFF, 0xFF));
                assert_eq!(*font_px, label_pt_to_px(18, 1.0));
            }
            _ => panic!("expected committed label"),
        }

        // 已提交标签改回超长文本后，再把字号推高必须被拒绝，避免正文＋光标越过 mask 上限。
        if let Annotation::Label { text, .. } = &mut canvas.items[0] {
            *text = "界".repeat(accepted);
        }
        canvas.set_label_font_pt(48);
        assert_eq!(canvas.label_font_pt, 18);
    }

    #[test]
    fn text_style_guards_cover_edit_and_recent_text() {
        assert_edit_style_rejected(80, false, false, |canvas| {
            canvas.set_thickness_value(80.0);
        });
        assert_edit_style_rejected(42, false, false, |canvas| {
            assert!(!canvas.adjust_thickness(1));
        });
        assert_edit_style_rejected(40, true, false, |canvas| {
            canvas.toggle_text_bold();
        });
        assert_edit_style_rejected(40, false, true, |canvas| {
            canvas.toggle_text_italic();
        });

        assert_recent_style_rejected(80, false, false, |canvas| {
            canvas.set_thickness_value(80.0);
        });
        assert_recent_style_rejected(42, false, false, |canvas| {
            assert!(!canvas.adjust_thickness(1));
        });
        assert_recent_style_rejected(40, true, false, |canvas| {
            canvas.toggle_text_bold();
        });
        assert_recent_style_rejected(40, false, true, |canvas| {
            canvas.toggle_text_italic();
        });
    }

    #[test]
    fn text_fully_transparent_has_no_software_halo() {
        let background = [0x20, 0x20, 0x20, 0xFF];
        let make_pixels = || -> Vec<u8> {
            background
                .iter()
                .copied()
                .cycle()
                .take(160 * 120 * 4)
                .collect()
        };
        let mut pixels = make_pixels();
        let before = pixels.clone();
        draw_text_label(
            PhysicalPoint::new(40, 40),
            "A",
            Rgba::new(0, 0, 0, 0),
            40,
            false,
            false,
            true,
            None,
            false,
            &mut pixels,
            160,
            120,
            PhysicalPoint::new(0, 0),
            None,
        );
        assert_eq!(pixels, before, "transparent halo changed pixels");

        let mut control = make_pixels();
        draw_text_label(
            PhysicalPoint::new(40, 40),
            "A",
            Rgba::new(0, 0, 0, 0xFF),
            40,
            false,
            false,
            true,
            None,
            false,
            &mut control,
            160,
            120,
            PhysicalPoint::new(0, 0),
            None,
        );
        assert_ne!(control, before, "control must be non-vacuous");
    }

    #[test]
    fn label_long_text_uses_shared_software_fallback() {
        let text = "界".repeat(60);
        let dot = PhysicalPoint::new(0, 20);
        let annotation = label_annotation(dot, &text, Rgba::new(0xFF, 0, 0, 0xFF), 40);
        let measure = |text: &str, px: i32, bold: bool, italic: bool| {
            crate::text::measure_canvas_text_metrics_px(text, px, bold, italic)
        };
        let geometry = label_geometry(dot, &text, 40, &measure);
        assert!(geometry.clipped);
        let (_, mask_width, mask_height) =
            crate::text::rasterize_text_mask(&text, 40, false, false, false)
                .expect("DirectWrite mask should rasterize");
        assert_eq!(geometry.text.width as usize, mask_width);
        assert_eq!(geometry.text.height as usize, mask_height);
        assert_eq!(mask_width, 2048);

        let mut software = vec![0xFF; 3000 * 160 * 4];
        draw_annotation(
            &annotation,
            &mut software,
            3000,
            160,
            PhysicalPoint::new(0, 0),
            None,
            None,
        );
        let canvas = AnnotationCanvas {
            items: vec![annotation],
            ..Default::default()
        };
        let mut d2d_pixels = vec![0xFF; 3000 * 160 * 4];
        assert!(d2d::render_canvas_d2d(
            &canvas,
            &mut d2d_pixels,
            3000,
            160,
            PhysicalPoint::new(0, 0),
            None,
            None,
        ));
        assert_eq!(d2d_pixels, software, "label item fallback differs");
    }

    #[test]
    fn label_overflow_preserves_surrounding_z_order() {
        let before = Annotation::Shape {
            kind: ShapeKind::Rect,
            rect: PhysicalRect::new(90, 30, 50, 50),
            color: Rgba::new(0, 0xFF, 0, 0xFF),
            thickness: 1.0,
            line_style: LineStyle::Solid,
            filled: true,
            corner_radius: 0.0,
        };
        let long = label_annotation(
            PhysicalPoint::new(100, 100),
            &"界".repeat(60),
            Rgba::new(0xFF, 0, 0, 0xFF),
            40,
        );
        let after = Annotation::Shape {
            kind: ShapeKind::Rect,
            rect: PhysicalRect::new(200, 30, 50, 50),
            color: Rgba::new(0, 0, 0xFF, 0xFF),
            thickness: 1.0,
            line_style: LineStyle::Solid,
            filled: true,
            corner_radius: 0.0,
        };
        let canvas = AnnotationCanvas {
            items: vec![before, long, after],
            ..Default::default()
        };
        let mut pixels = vec![0xFF; 3000 * 200 * 4];
        assert!(d2d::render_canvas_d2d(
            &canvas,
            &mut pixels,
            3000,
            200,
            PhysicalPoint::new(0, 0),
            None,
            None,
        ));
        let pixel = |x: usize, y: usize| &pixels[(y * 3000 + x) * 4..(y * 3000 + x) * 4 + 4];
        let box_bgra = [
            LABEL_BOX_COLOR.b,
            LABEL_BOX_COLOR.g,
            LABEL_BOX_COLOR.r,
            0xFF,
        ];
        // 两个采样点都位于标签框顶部 padding，避免正文墨迹影响遮挡断言。
        assert_eq!(pixel(120, 60), &box_bgra);
        assert_eq!(pixel(220, 60), &[0xFF, 0, 0, 0xFF]);
    }

    #[test]
    fn label_overflow_preserves_neighboring_d2d_batches() {
        let long = label_annotation(
            PhysicalPoint::new(0, 50),
            &"界".repeat(60),
            Rgba::new(0xFF, 0, 0, 0xFF),
            40,
        );
        let short_text = Annotation::Text {
            pos: PhysicalPoint::new(2300, 10),
            text: "A".into(),
            color: Rgba::new(0, 0, 0xFF, 0xFF),
            font_size: 40,
            bold: false,
            italic: false,
            outline: true,
            background: None,
            underline: false,
        };
        let short_shape = Annotation::Shape {
            kind: ShapeKind::Rect,
            rect: PhysicalRect::new(2600, 20, 100, 60),
            color: Rgba::new(0, 0xFF, 0, 0xFF),
            thickness: 4.0,
            line_style: LineStyle::Solid,
            filled: false,
            corner_radius: 0.0,
        };
        let render = |items: &[Annotation]| {
            let canvas = AnnotationCanvas {
                items: items.to_vec(),
                ..Default::default()
            };
            let mut pixels = vec![0xFF; 3000 * 100 * 4];
            assert!(d2d::render_canvas_d2d(
                &canvas,
                &mut pixels,
                3000,
                100,
                PhysicalPoint::new(0, 0),
                None,
                None,
            ));
            pixels
        };
        let neighbors = render(&[short_text.clone(), short_shape.clone()]);
        let mixed = render(&[long, short_text, short_shape]);
        for y in 0..100 {
            for x in 2200..3000 {
                let offset = (y * 3000 + x) * 4;
                assert_eq!(
                    &mixed[offset..offset + 4],
                    &neighbors[offset..offset + 4],
                    "neighbor pixel changed at ({x},{y})"
                );
            }
        }
    }

    #[test]
    fn add_mosaic_rects_pushes_pixelated_rects_and_clears_redo() {
        let mut canvas = AnnotationCanvas {
            mosaic_strength: 21,
            mosaic_brush_size: 30,
            ..Default::default()
        };
        canvas.items.push(Annotation::Step {
            center: PhysicalPoint::new(10, 10),
            number: 1,
            format: StepFormat::Arabic,
            color: Rgba::new(0xFF, 0, 0, 0xFF),
            size: 36,
        });
        assert!(canvas.undo());
        assert!(!canvas.redo_stack.is_empty());
        canvas.last_drawn_index = Some(0);

        let added = canvas.add_mosaic_rects(&[
            PhysicalRect::new(10, 10, 50, 20),
            PhysicalRect::new(100, 100, 30, 40),
        ]);
        assert_eq!(added, 2);
        assert_eq!(canvas.items.len(), 2);
        assert!(canvas.redo_stack.is_empty());
        assert_eq!(canvas.last_drawn_index, None);
        match &canvas.items[0] {
            Annotation::Mosaic {
                mode,
                rect,
                points,
                brush_radius,
                effect,
                strength,
            } => {
                assert_eq!(*mode, StrokeMode::Rect);
                assert_eq!(*rect, PhysicalRect::new(10, 10, 50, 20));
                assert!(points.is_empty());
                assert_eq!(*brush_radius, 15.0);
                assert_eq!(*effect, MosaicEffect::Pixelate);
                assert_eq!(*strength, 21);
            }
            other => panic!("expected mosaic annotation, got {other:?}"),
        }
        assert!(matches!(
            &canvas.items[1],
            Annotation::Mosaic {
                rect,
                strength: 21,
                ..
            } if *rect == PhysicalRect::new(100, 100, 30, 40)
        ));
    }

    #[test]
    fn add_mosaic_rects_renders_visible_pixelation() {
        let mut canvas = AnnotationCanvas::default();
        let (w, h) = (200u32, 100u32);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                pixels[off] = (x % 256) as u8;
                pixels[off + 1] = (y % 256) as u8;
                pixels[off + 2] = 128;
                pixels[off + 3] = 255;
            }
        }
        let before = pixels.clone();
        assert_eq!(
            canvas.add_mosaic_rects(&[PhysicalRect::new(40, 20, 80, 40)]),
            1
        );
        canvas.render_onto(
            &mut pixels,
            w as usize,
            h as usize,
            PhysicalPoint::new(0, 0),
            None,
            None,
        );
        let changed = (0..pixels.len())
            .step_by(4)
            .filter(|&i| pixels[i..i + 3] != before[i..i + 3])
            .count();
        assert!(changed > 0, "批量打码矩形必须产生可见像素化");
        let outside = ((10u32 * w + 10) * 4) as usize;
        assert_eq!(
            &pixels[outside..outside + 3],
            &before[outside..outside + 3],
            "打码区外像素不应变化"
        );
    }

    #[test]
    fn add_mosaic_rects_ignores_empty_calls_without_side_effects() {
        let mut canvas = AnnotationCanvas::default();
        canvas.items.push(Annotation::Step {
            center: PhysicalPoint::new(10, 10),
            number: 1,
            format: StepFormat::Arabic,
            color: Rgba::new(0xFF, 0, 0, 0xFF),
            size: 36,
        });
        assert!(canvas.undo());
        canvas.last_drawn_index = Some(0);

        assert_eq!(canvas.add_mosaic_rects(&[]), 0);
        assert_eq!(
            canvas.add_mosaic_rects(&[PhysicalRect::new(5, 5, 0, 20)]),
            0
        );
        assert!(canvas.items.is_empty());
        assert_eq!(canvas.redo_stack.len(), 1);
        assert_eq!(canvas.last_drawn_index, Some(0));
    }

    #[test]
    fn composite_onto_frame_keeps_multiple_spotlights_bright_as_union() {
        let mut canvas = AnnotationCanvas {
            items: vec![
                Annotation::Spotlight {
                    kind: ShapeKind::Rect,
                    rect: PhysicalRect::new(20, 20, 40, 40),
                    corner_radius: 0.0,
                    opacity: HIGHLIGHT_DEFAULT_OPACITY,
                },
                Annotation::Spotlight {
                    kind: ShapeKind::Rect,
                    rect: PhysicalRect::new(100, 20, 40, 40),
                    corner_radius: 0.0,
                    opacity: HIGHLIGHT_DEFAULT_OPACITY,
                },
            ],
            ..Default::default()
        };
        let mut frame = gradient_frame(200, 100);
        let before = frame.bgra.clone();
        canvas.composite_onto_frame(&mut frame);
        let pixel = |x: usize, y: usize| {
            let off = (y * 200 + x) * 4;
            &frame.bgra[off..off + 3]
        };
        let original = |x: usize, y: usize| {
            let off = (y * 200 + x) * 4;
            &before[off..off + 3]
        };
        assert_eq!(pixel(40, 40), original(40, 40), "第一个高亮区域不得被覆盖");
        assert_eq!(pixel(120, 40), original(120, 40), "第二个高亮区域保持原样");
        assert_ne!(pixel(80, 80), original(80, 80), "并集外区域应被压暗");
    }

    fn gradient_frame(width: u32, height: u32) -> CapturedFrame {
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let off = ((y * width + x) * 4) as usize;
                pixels[off] = (x % 256) as u8;
                pixels[off + 1] = (y % 256) as u8;
                pixels[off + 2] = 128;
                pixels[off + 3] = 255;
            }
        }
        CapturedFrame::new(PhysicalRect::new(0, 0, width, height), pixels).expect("frame")
    }

    fn changed_pixels(after: &[u8], before: &[u8]) -> usize {
        (0..after.len())
            .step_by(4)
            .filter(|&i| after[i..i + 3] != before[i..i + 3])
            .count()
    }

    fn mosaic_rect_draft() -> Annotation {
        Annotation::Mosaic {
            mode: StrokeMode::Rect,
            rect: PhysicalRect::new(40, 20, 80, 40),
            points: vec![PhysicalPoint::new(40, 20)],
            brush_radius: 12.0,
            effect: MosaicEffect::Pixelate,
            strength: 14,
        }
    }

    #[test]
    fn composite_onto_frame_commits_in_progress_shape_when_no_items() {
        let mut canvas = AnnotationCanvas {
            draft: Some(Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: PhysicalRect::new(40, 20, 80, 40),
                color: Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
                thickness: 4.0,
                line_style: LineStyle::Solid,
                filled: true,
                corner_radius: 0.0,
            }),
            ..Default::default()
        };
        let mut frame = gradient_frame(200, 100);
        let before = frame.bgra.clone();

        canvas.composite_onto_frame(&mut frame);

        assert_eq!(canvas.items.len(), 1, "导出前的有效图形草稿必须提交为图元");
        assert!(canvas.draft.is_none(), "提交后不应残留草稿");
        assert!(
            changed_pixels(&frame.bgra, &before) > 0,
            "未提交的图形草稿也必须出现在导出图中"
        );
    }

    #[test]
    fn composite_onto_frame_pixelates_in_progress_mosaic_draft() {
        let mut canvas = AnnotationCanvas {
            draft: Some(mosaic_rect_draft()),
            ..Default::default()
        };
        let mut frame = gradient_frame(200, 100);
        let before = frame.bgra.clone();

        canvas.composite_onto_frame(&mut frame);

        assert_eq!(
            canvas.items.len(),
            1,
            "导出前的有效马赛克草稿必须提交为图元"
        );
        assert!(canvas.draft.is_none(), "提交后不应残留草稿");
        assert!(
            changed_pixels(&frame.bgra, &before) > 0,
            "未提交的马赛克草稿也必须产生像素化"
        );
        let outside = ((10 * 200 + 10) * 4) as usize;
        assert_eq!(
            &frame.bgra[outside..outside + 3],
            &before[outside..outside + 3],
            "打码区外像素不应变化"
        );
    }

    #[test]
    fn composite_onto_frame_does_not_bake_mosaic_guide_line() {
        let mut direct = AnnotationCanvas {
            draft: Some(mosaic_rect_draft()),
            ..Default::default()
        };
        let mut direct_frame = gradient_frame(200, 100);
        let before = direct_frame.bgra.clone();
        direct.composite_onto_frame(&mut direct_frame);

        let mut staged = AnnotationCanvas {
            draft: Some(mosaic_rect_draft()),
            ..Default::default()
        };
        staged.finish_draw();
        let mut staged_frame = gradient_frame(200, 100);
        staged.composite_onto_frame(&mut staged_frame);

        assert!(
            changed_pixels(&direct_frame.bgra, &before) > 0,
            "马赛克草稿应产生像素化输出"
        );
        assert_eq!(
            direct_frame.bgra, staged_frame.bgra,
            "直接导出与先完成草稿再导出必须逐像素一致，虚线引导框不得进入成图"
        );
    }

    #[test]
    fn composite_onto_frame_applies_pending_eraser_drag() {
        let mut canvas = AnnotationCanvas::default();
        canvas.items.push(Annotation::Step {
            center: PhysicalPoint::new(60, 50),
            number: 1,
            format: StepFormat::Arabic,
            color: Rgba::new(0xFF, 0x3B, 0x30, 0xFF),
            size: 36,
        });
        let original = gradient_frame(200, 100);
        let mut visible = original.clone();
        canvas.composite_onto_frame(&mut visible);
        assert!(
            changed_pixels(&visible.bgra, &original.bgra) > 0,
            "测试图元在导出图中应可见"
        );

        canvas.eraser_rect = Some(PhysicalRect::new(30, 20, 60, 60));
        let mut erased = original.clone();
        canvas.composite_onto_frame(&mut erased);

        assert!(
            canvas.items.is_empty(),
            "橡皮擦拖拽范围覆盖的图元必须被删除"
        );
        assert!(canvas.eraser_rect.is_none(), "导出后不应残留橡皮擦预览框");
        assert_eq!(erased.bgra, original.bgra, "删除图元后导出像素应恢复为原图");
    }

    #[test]
    fn composite_onto_frame_empty_canvas_leaves_frame_untouched() {
        let mut canvas = AnnotationCanvas::default();
        let mut frame = gradient_frame(200, 100);
        let before = frame.bgra.clone();

        canvas.composite_onto_frame(&mut frame);

        assert_eq!(frame.bgra, before, "空画布导出不应改变任何像素");
        assert!(canvas.items.is_empty());
        assert!(canvas.draft.is_none());
        assert!(canvas.eraser_rect.is_none());
    }

    #[test]
    fn highlight_tool_creates_spotlight_shape_and_supports_select_move() {
        let mut canvas = AnnotationCanvas::default();
        canvas.select_tool(ToolKind::Highlight);
        canvas.shape_kind = ShapeKind::Ellipse;
        canvas.shape_corner_radius = 12;
        canvas.begin_draw(PhysicalPoint::new(10, 10));
        canvas.update_draw(PhysicalPoint::new(10, 10), PhysicalPoint::new(70, 50));
        canvas.finish_draw();

        match &canvas.items[0] {
            Annotation::Spotlight {
                kind,
                rect,
                corner_radius,
                opacity,
            } => {
                assert_eq!(*kind, ShapeKind::Ellipse);
                assert_eq!(*rect, PhysicalRect::new(10, 10, 60, 40));
                assert_eq!(*corner_radius, 12.0);
                assert_eq!(*opacity, HIGHLIGHT_DEFAULT_OPACITY);
            }
            other => panic!("expected spotlight annotation, got {other:?}"),
        }
        assert_eq!(
            canvas.active_shape(),
            Some((ShapeKind::Ellipse, PhysicalRect::new(10, 10, 60, 40), 12.0))
        );

        // 点击聚光灯内部可重新选中并支持平移。
        canvas.set_last_drawn_index(None);
        assert_eq!(
            canvas.select_shape_at(PhysicalPoint::new(40, 30)),
            Some(PhysicalRect::new(10, 10, 60, 40))
        );
        canvas.update_active_shape_rect(PhysicalRect::new(20, 20, 60, 40));
        match &canvas.items[0] {
            Annotation::Spotlight { rect, .. } => {
                assert_eq!(*rect, PhysicalRect::new(20, 20, 60, 40));
            }
            other => panic!("expected spotlight annotation, got {other:?}"),
        }
        // 切换形状/圆角会同步到当前选中的聚光灯。
        canvas.set_shape_kind(ShapeKind::Rect);
        canvas.set_corner_radius(24);
        match &canvas.items[0] {
            Annotation::Spotlight {
                kind,
                corner_radius,
                ..
            } => {
                assert_eq!(*kind, ShapeKind::Rect);
                assert_eq!(*corner_radius, 24.0);
            }
            other => panic!("expected spotlight annotation, got {other:?}"),
        }
        // 聚光灯激活时颜色控件不影响遮罩。
        canvas.set_color(Rgba::new(0x00, 0xFF, 0x00, 0xFF));
        assert!(matches!(canvas.items[0], Annotation::Spotlight { .. }));
        // 点击已有聚光灯时同步其不透明度。
        canvas.set_highlight_opacity(80);
        assert_eq!(canvas.highlight_opacity, 80);
        assert!(matches!(
            canvas.items[0],
            Annotation::Spotlight { opacity: 80, .. }
        ));
        canvas.highlight_opacity = 20;
        canvas.set_last_drawn_index(None);
        assert_eq!(
            canvas.select_shape_at(PhysicalPoint::new(40, 30)),
            Some(PhysicalRect::new(20, 20, 60, 40))
        );
        assert_eq!(canvas.highlight_opacity, 80);
        // 调整遮罩不透明度会同步当前选中聚光灯，并用于后续新建聚光灯。
        canvas.set_highlight_opacity(200);
        assert_eq!(canvas.highlight_opacity, 100, "不透明度上限 100");
        assert!(matches!(
            canvas.items[0],
            Annotation::Spotlight { opacity: 100, .. }
        ));
        canvas.begin_draw(PhysicalPoint::new(100, 100));
        canvas.update_draw(PhysicalPoint::new(100, 100), PhysicalPoint::new(160, 140));
        canvas.finish_draw();
        assert!(matches!(
            canvas.items[1],
            Annotation::Spotlight { opacity: 100, .. }
        ));
    }

    #[test]
    fn text_background_and_underline_sync_edit_commit_and_fingerprint() {
        let mut canvas = AnnotationCanvas::default();
        canvas.select_tool(ToolKind::Text);
        canvas.begin_draw(PhysicalPoint::new(20, 20));
        canvas.push_text_char('A');
        let edit = canvas.editing_text.as_ref().expect("editing text");
        assert_eq!(edit.background, None);
        assert!(!edit.underline);

        canvas.toggle_text_background();
        canvas.toggle_text_underline();
        let edit = canvas.editing_text.as_ref().expect("editing text");
        assert_eq!(edit.background, Some(TEXT_BACKGROUND_COLOR));
        assert!(edit.underline);

        canvas.commit_text();
        match &canvas.items[0] {
            Annotation::Text {
                background,
                underline,
                ..
            } => {
                assert_eq!(*background, Some(TEXT_BACKGROUND_COLOR));
                assert!(*underline);
            }
            other => panic!("expected text annotation, got {other:?}"),
        }

        // 最近提交的文本仍可被样式条追溯修改，且指纹必须变化以触发增量重绘。
        let before = canvas.render_fingerprint();
        canvas.toggle_text_underline();
        assert_ne!(canvas.render_fingerprint(), before);
        match &canvas.items[0] {
            Annotation::Text { underline, .. } => assert!(!underline),
            other => panic!("expected text annotation, got {other:?}"),
        }
        canvas.toggle_text_background();
        match &canvas.items[0] {
            Annotation::Text { background, .. } => assert_eq!(*background, None),
            other => panic!("expected text annotation, got {other:?}"),
        }
    }

    #[test]
    fn delete_selected_removes_middle_item_and_undo_redo_restore_exact_order() {
        let mut canvas = AnnotationCanvas::default();
        canvas.select_tool(ToolKind::Shape);
        for (x, y) in [(10, 10), (100, 10), (200, 10)] {
            canvas.begin_draw(PhysicalPoint::new(x, y));
            canvas.update_draw(PhysicalPoint::new(x, y), PhysicalPoint::new(x + 40, y + 40));
            canvas.finish_draw();
        }
        assert_eq!(canvas.items.len(), 3);
        assert!(canvas
            .select_shape_at(PhysicalPoint::new(120, 30))
            .is_some());
        assert!(canvas.delete_selected());
        assert_eq!(canvas.items.len(), 2);
        let xs = |c: &AnnotationCanvas| -> Vec<i32> {
            c.items
                .iter()
                .map(|item| match item {
                    Annotation::Shape { rect, .. } => rect.x,
                    other => panic!("expected shape, got {other:?}"),
                })
                .collect()
        };
        assert_eq!(xs(&canvas), vec![10, 200]);

        assert!(canvas.undo());
        assert_eq!(xs(&canvas), vec![10, 100, 200]);
        assert!(canvas.redo());
        assert_eq!(xs(&canvas), vec![10, 200]);

        // 新操作清空重做栈。
        canvas.select_tool(ToolKind::Shape);
        canvas.begin_draw(PhysicalPoint::new(300, 10));
        canvas.update_draw(PhysicalPoint::new(300, 10), PhysicalPoint::new(340, 50));
        canvas.finish_draw();
        assert!(canvas.redo_stack.is_empty());
    }

    #[test]
    fn delete_selected_is_ignored_while_editing_or_drawing_and_keeps_step_numbers_unique() {
        let mut canvas = AnnotationCanvas::default();
        canvas.select_tool(ToolKind::Text);
        canvas.begin_draw(PhysicalPoint::new(20, 20));
        canvas.push_text_char('x');
        assert!(!canvas.delete_selected(), "文字编辑中不应删除图元");
        canvas.commit_text();

        let mut steps = AnnotationCanvas::default();
        steps.select_tool(ToolKind::Step);
        steps.begin_draw(PhysicalPoint::new(30, 30));
        steps.begin_draw(PhysicalPoint::new(60, 30));
        assert_eq!(steps.items.len(), 2);
        assert_eq!(steps.next_step, 3);
        assert!(steps.delete_selected());
        assert_eq!(steps.items.len(), 1);
        steps.begin_draw(PhysicalPoint::new(90, 30));
        let numbers: Vec<u32> = steps
            .items
            .iter()
            .map(|item| match item {
                Annotation::Step { number, .. } => *number,
                other => panic!("expected step, got {other:?}"),
            })
            .collect();
        assert_eq!(numbers, vec![1, 3], "删除后新建序号不得重复");

        // 草稿进行中忽略 Delete。
        steps.select_tool(ToolKind::Shape);
        steps.begin_draw(PhysicalPoint::new(10, 10));
        assert!(!steps.delete_selected());
    }

    #[test]
    fn select_step_at_selects_existing_without_adding_and_delete_keeps_next_number_unique() {
        let mut canvas = AnnotationCanvas::default();
        canvas.select_tool(ToolKind::Step);
        canvas.begin_draw(PhysicalPoint::new(60, 60));
        canvas.begin_draw(PhysicalPoint::new(160, 60));
        assert_eq!(canvas.items.len(), 2);
        assert_eq!(
            canvas.active_step(),
            Some((PhysicalPoint::new(160, 60), 36))
        );

        // 点击已有序号 2：只选中，不新增序号。
        assert_eq!(canvas.select_step_at(PhysicalPoint::new(160, 60)), Some(1));
        assert_eq!(canvas.items.len(), 2, "点击已有序号不得新增图元");
        assert_eq!(
            canvas.active_step(),
            Some((PhysicalPoint::new(160, 60), 36))
        );

        // 选中后 Delete 删除序号 2，再创建的新序号为 3。
        assert!(canvas.delete_selected());
        assert_eq!(canvas.items.len(), 1);
        canvas.begin_draw(PhysicalPoint::new(260, 60));
        let numbers: Vec<u32> = canvas
            .items
            .iter()
            .map(|item| match item {
                Annotation::Step { number, .. } => *number,
                other => panic!("expected step, got {other:?}"),
            })
            .collect();
        assert_eq!(numbers, vec![1, 3]);
        // 点击空白位置（未命中任何序号）仍可继续选中或新建。
        assert_eq!(canvas.select_step_at(PhysicalPoint::new(30, 200)), None);
    }

    fn restore_pixel(buf: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
        let off = (y * width + x) * 4;
        [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
    }

    fn restore_rect_annotation(mode: StrokeMode, rect: PhysicalRect) -> Annotation {
        Annotation::Restore {
            mode,
            rect,
            points: vec![PhysicalPoint::new(rect.x, rect.y)],
            brush_radius: 0.0,
        }
    }

    fn restore_brush_annotation(point: PhysicalPoint, brush_radius: f32) -> Annotation {
        Annotation::Restore {
            mode: StrokeMode::Brush,
            rect: PhysicalRect::new(point.x, point.y, 1, 1),
            points: vec![point],
            brush_radius,
        }
    }

    #[test]
    fn restore_rect_restores_base_over_prior_shape_and_text_and_keeps_later_items() {
        let (w, h) = (120usize, 80usize);
        let base = gradient_frame(w as u32, h as u32).bgra;
        let shape = Annotation::Shape {
            kind: ShapeKind::Rect,
            rect: PhysicalRect::new(10, 10, 40, 30),
            color: Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
            thickness: 2.0,
            line_style: LineStyle::Solid,
            filled: true,
            corner_radius: 0.0,
        };
        let text = Annotation::Text {
            pos: PhysicalPoint::new(60, 8),
            text: "Hi".into(),
            color: Rgba::new(0x00, 0x00, 0xFF, 0xFF),
            font_size: 24,
            bold: false,
            italic: false,
            outline: false,
            background: None,
            underline: false,
        };
        // 先确认 Shape 与 Text 在还原区域内确实会产生可见像素。
        let mut before = base.clone();
        let without_restore = AnnotationCanvas {
            items: vec![shape.clone(), text.clone()],
            ..Default::default()
        };
        without_restore.render_onto(&mut before, w, h, PhysicalPoint::new(0, 0), None, None);
        assert!(changed_pixels(&before, &base) > 0, "前置标注应可见");

        let later_shape = Annotation::Shape {
            kind: ShapeKind::Rect,
            rect: PhysicalRect::new(20, 58, 30, 16),
            color: Rgba::new(0x00, 0xE0, 0x00, 0xFF),
            thickness: 2.0,
            line_style: LineStyle::Solid,
            filled: true,
            corner_radius: 0.0,
        };
        let mut pixels = base.clone();
        let canvas = AnnotationCanvas {
            items: vec![
                shape,
                text,
                restore_rect_annotation(StrokeMode::Rect, PhysicalRect::new(0, 0, 120, 50)),
                later_shape,
            ],
            ..Default::default()
        };
        canvas.render_onto(&mut pixels, w, h, PhysicalPoint::new(0, 0), None, None);

        // 还原矩形覆盖区域内的 Shape/Text 全部恢复为入口基底。
        for y in 0..50 {
            for x in 0..w {
                assert_eq!(
                    restore_pixel(&pixels, w, x, y),
                    restore_pixel(&base, w, x, y),
                    "还原区内像素应恢复为基底 ({x},{y})"
                );
            }
        }
        // 还原之后绘制的 Shape 仍可见。
        assert_eq!(
            restore_pixel(&pixels, w, 30, 65),
            [0x00, 0xE0, 0x00, 0xFF],
            "Restore 后绘制的 Shape 应保持可见"
        );
        // 还原区之外未被标注覆盖的像素保持不变。
        assert_eq!(
            restore_pixel(&pixels, w, 100, 70),
            restore_pixel(&base, w, 100, 70)
        );
    }

    #[test]
    fn restore_brush_restores_circle_mask_and_keeps_annotations_outside_circle() {
        let (w, h) = (100usize, 80usize);
        let base = gradient_frame(w as u32, h as u32).bgra;
        let mut pixels = base.clone();
        let canvas = AnnotationCanvas {
            items: vec![
                Annotation::Shape {
                    kind: ShapeKind::Rect,
                    rect: PhysicalRect::new(0, 0, 100, 80),
                    color: Rgba::new(0xFF, 0x00, 0x00, 0xFF),
                    thickness: 1.0,
                    line_style: LineStyle::Solid,
                    filled: true,
                    corner_radius: 0.0,
                },
                restore_brush_annotation(PhysicalPoint::new(50, 40), 10.0),
            ],
            ..Default::default()
        };
        canvas.render_onto(&mut pixels, w, h, PhysicalPoint::new(0, 0), None, None);

        // 圆形笔刷内（像素中心距圆心 <= 10）恢复基底。
        assert_eq!(
            restore_pixel(&pixels, w, 50, 40),
            restore_pixel(&base, w, 50, 40)
        );
        assert_eq!(
            restore_pixel(&pixels, w, 59, 40),
            restore_pixel(&base, w, 59, 40)
        );
        // 圆形外仍保留先前 Shape 的纯红色。
        assert_eq!(restore_pixel(&pixels, w, 60, 40), [0x00, 0x00, 0xFF, 0xFF]);
        assert_eq!(restore_pixel(&pixels, w, 50, 50), [0x00, 0x00, 0xFF, 0xFF]);
    }

    #[test]
    fn restore_respects_clip_origin_and_buffer_bounds() {
        let (w, h) = (20usize, 16usize);
        let origin = PhysicalPoint::new(100, 50);
        let base: Vec<u8> = (0..w * h * 4)
            .map(|i| match i % 4 {
                0 => 0x10,
                1 => 0x20,
                2 => 0x30,
                _ => 0xFF,
            })
            .collect();
        let mut pixels = vec![0x11u8; w * h * 4];
        // 屏幕坐标矩形覆盖整个缓冲及外部，clip 仅保留缓冲内 (3,2)-(9,7) 的区域。
        let clip = Some(PhysicalRect::new(103, 52, 6, 5));
        draw::draw_restore_annotation(
            StrokeMode::Rect,
            PhysicalRect::new(90, 40, 200, 200),
            &[],
            0.0,
            &base,
            &mut pixels,
            w,
            h,
            origin,
            clip,
        );
        for y in 0..h {
            for x in 0..w {
                let px = restore_pixel(&pixels, w, x, y);
                let expected = if (3..9).contains(&x) && (2..7).contains(&y) {
                    restore_pixel(&base, w, x, y)
                } else {
                    [0x11, 0x11, 0x11, 0x11]
                };
                assert_eq!(px, expected, "clip/origin 边界像素 ({x},{y})");
            }
        }

        // 笔刷圆心落在缓冲左边缘外时，圆内可覆盖部分仍正确写回且不越界。
        let mut brush_pixels = vec![0x22u8; w * h * 4];
        draw::draw_restore_annotation(
            StrokeMode::Brush,
            PhysicalRect::new(0, 0, 1, 1),
            &[PhysicalPoint::new(99, 60)],
            3.0,
            &base,
            &mut brush_pixels,
            w,
            h,
            origin,
            None,
        );
        assert_eq!(
            restore_pixel(&brush_pixels, w, 0, 10),
            restore_pixel(&base, w, 0, 10),
            "缓冲边缘内的圆内像素应恢复基底"
        );
        assert_eq!(
            restore_pixel(&brush_pixels, w, 5, 10),
            [0x22, 0x22, 0x22, 0x22],
            "圆外像素不应变化"
        );
    }

    #[test]
    fn restore_draft_previews_base_while_drawing() {
        let (w, h) = (100usize, 60usize);
        let base = gradient_frame(w as u32, h as u32).bgra;
        let mut pixels = base.clone();
        let canvas = AnnotationCanvas {
            items: vec![Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: PhysicalRect::new(0, 0, 100, 60),
                color: Rgba::new(0xFF, 0x00, 0x00, 0xFF),
                thickness: 1.0,
                line_style: LineStyle::Solid,
                filled: true,
                corner_radius: 0.0,
            }],
            draft: Some(restore_rect_annotation(
                StrokeMode::Rect,
                PhysicalRect::new(30, 20, 20, 20),
            )),
            ..Default::default()
        };
        canvas.render_onto(&mut pixels, w, h, PhysicalPoint::new(0, 0), None, None);
        assert_eq!(
            restore_pixel(&pixels, w, 35, 25),
            restore_pixel(&base, w, 35, 25),
            "Restore 草稿应实时预览还原基底"
        );
        assert_eq!(
            restore_pixel(&pixels, w, 10, 10),
            [0x00, 0x00, 0xFF, 0xFF],
            "还原草稿范围外保留既有 Shape"
        );
        assert_eq!(
            restore_pixel(&pixels, w, 60, 25),
            [0x00, 0x00, 0xFF, 0xFF],
            "还原草稿范围外保留既有 Shape"
        );
    }

    #[test]
    fn eraser_restore_bg_builds_restore_rect_brush_and_skips_erase_at() {
        let shape = Annotation::Shape {
            kind: ShapeKind::Rect,
            rect: PhysicalRect::new(0, 0, 60, 60),
            color: Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
            thickness: 2.0,
            line_style: LineStyle::Solid,
            filled: true,
            corner_radius: 0.0,
        };

        // 矩形背景还原：拖拽生成 Restore 草稿，提交后进入 items 并可撤销。
        let mut canvas = AnnotationCanvas {
            items: vec![shape.clone()],
            eraser_restore_bg: true,
            eraser_mode: StrokeMode::Rect,
            eraser_size: 20,
            ..Default::default()
        };
        canvas.select_tool(ToolKind::Eraser);
        canvas.begin_draw(PhysicalPoint::new(10, 10));
        assert!(
            matches!(
                canvas.draft,
                Some(Annotation::Restore {
                    mode: StrokeMode::Rect,
                    rect,
                    ref points,
                    brush_radius,
                }) if rect == PhysicalRect::new(10, 10, 1, 1)
                    && points == &vec![PhysicalPoint::new(10, 10)]
                    && brush_radius == 10.0
            ),
            "背景还原模式应创建 Restore 草稿而不是直接擦除：{:?}",
            canvas.draft
        );
        assert_eq!(
            canvas.items.len(),
            1,
            "拖拽过程中不得调用 erase_at 删除图元"
        );
        assert!(canvas.eraser_rect.is_none());

        canvas.update_draw(PhysicalPoint::new(10, 10), PhysicalPoint::new(40, 35));
        assert!(matches!(
            canvas.draft,
            Some(Annotation::Restore {
                rect,
                mode: StrokeMode::Rect,
                ..
            }) if rect == PhysicalRect::new(10, 10, 30, 25)
        ));
        canvas.finish_draw();
        assert!(canvas.draft.is_none());
        assert_eq!(canvas.items.len(), 2);
        assert!(matches!(
            &canvas.items[1],
            Annotation::Restore {
                mode: StrokeMode::Rect,
                rect,
                brush_radius,
                ..
            } if *rect == PhysicalRect::new(10, 10, 30, 25) && *brush_radius == 10.0
        ));
        assert!(canvas.undo());
        assert_eq!(canvas.items.len(), 1, "提交 Restore 应入撤销栈");
        assert!(matches!(&canvas.items[0], Annotation::Shape { .. }));

        // 笔刷背景还原：点按距离阈值累积 points，不删除已有图元。
        let mut brush_canvas = AnnotationCanvas {
            items: vec![shape],
            eraser_restore_bg: true,
            eraser_mode: StrokeMode::Brush,
            eraser_size: 16,
            ..Default::default()
        };
        brush_canvas.select_tool(ToolKind::Eraser);
        brush_canvas.begin_draw(PhysicalPoint::new(20, 20));
        assert!(matches!(
            brush_canvas.draft,
            Some(Annotation::Restore {
                mode: StrokeMode::Brush,
                ref points,
                brush_radius,
                ..
            }) if points == &vec![PhysicalPoint::new(20, 20)] && brush_radius == 8.0
        ));
        // 与上一点距离 2（平方 4 < 9）不追加；距离 16 追加。
        brush_canvas.update_draw(PhysicalPoint::new(20, 20), PhysicalPoint::new(22, 20));
        brush_canvas.update_draw(PhysicalPoint::new(20, 20), PhysicalPoint::new(24, 20));
        assert_eq!(
            brush_canvas.draft.as_ref().map(|d| match d {
                Annotation::Restore { points, .. } => points.len(),
                _ => 0,
            }),
            Some(2)
        );
        assert_eq!(brush_canvas.items.len(), 1, "笔刷拖拽同样不得删除图元");
        brush_canvas.finish_draw();
        assert_eq!(brush_canvas.items.len(), 2);
        assert!(matches!(
            &brush_canvas.items[1],
            Annotation::Restore {
                mode: StrokeMode::Brush,
                points,
                brush_radius: 8.0,
                ..
            } if points == &vec![PhysicalPoint::new(20, 20), PhysicalPoint::new(24, 20)]
        ));

        // 关闭背景还原时，橡皮擦保持原有删除图元行为。
        let mut plain = AnnotationCanvas {
            items: vec![Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: PhysicalRect::new(10, 10, 40, 40),
                color: Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
                thickness: 2.0,
                line_style: LineStyle::Solid,
                filled: true,
                corner_radius: 0.0,
            }],
            eraser_restore_bg: false,
            eraser_mode: StrokeMode::Brush,
            eraser_size: 16,
            ..Default::default()
        };
        plain.select_tool(ToolKind::Eraser);
        plain.begin_draw(PhysicalPoint::new(20, 20));
        assert!(plain.items.is_empty(), "普通橡皮擦应命中并删除图元");
        assert!(plain.draft.is_none());
    }

    #[test]
    fn composite_onto_frame_commits_restore_without_leaving_draft() {
        let (w, h) = (120usize, 80usize);
        let mut frame = gradient_frame(w as u32, h as u32);
        let before = frame.bgra.clone();
        let mut canvas = AnnotationCanvas {
            items: vec![Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: PhysicalRect::new(10, 10, 60, 40),
                color: Rgba::new(0xFF, 0x00, 0x00, 0xFF),
                thickness: 1.0,
                line_style: LineStyle::Solid,
                filled: true,
                corner_radius: 0.0,
            }],
            draft: Some(restore_rect_annotation(
                StrokeMode::Rect,
                PhysicalRect::new(30, 20, 20, 20),
            )),
            ..Default::default()
        };
        canvas.composite_onto_frame(&mut frame);
        assert_eq!(canvas.items.len(), 2, "导出前应提交 Restore 草稿");
        assert!(canvas.draft.is_none(), "导出后不得残留 Restore 草稿");
        assert_eq!(
            restore_pixel(&frame.bgra, w, 35, 25),
            restore_pixel(&before, w, 35, 25),
            "导出图中 Restore 区域应还原为原图"
        );
        assert_eq!(
            restore_pixel(&frame.bgra, w, 15, 15),
            [0x00, 0x00, 0xFF, 0xFF],
            "Restore 区域外的 Shape 应保留"
        );
    }

    #[test]
    fn adjust_opacity_adjusts_shape_alpha_with_bounds_fingerprint_and_undo() {
        let mut canvas = AnnotationCanvas::default();
        canvas.select_tool(ToolKind::Shape);
        canvas.shape_kind = ShapeKind::Rect;
        canvas.shape_filled = true;
        canvas.begin_draw(PhysicalPoint::new(10, 10));
        canvas.update_draw(PhysicalPoint::new(10, 10), PhysicalPoint::new(60, 50));
        canvas.finish_draw();
        assert_eq!(canvas.items.len(), 1);
        let before = canvas.render_fingerprint();

        assert!(canvas.adjust_opacity(-10));
        match &canvas.items[0] {
            Annotation::Shape { color, .. } => {
                assert_eq!((color.r, color.g, color.b), (0xD9, 0x4B, 0x38));
                assert_eq!(color.a, opacity_percent_to_alpha(90));
                assert_eq!(color.a, 230);
            }
            other => panic!("expected shape, got {other:?}"),
        }
        assert_ne!(
            canvas.render_fingerprint(),
            before,
            "不透明度变化必须更新渲染指纹"
        );
        // undo 应恢复调整前的不透明度。
        assert!(canvas.undo());
        match &canvas.items[0] {
            Annotation::Shape { color, .. } => assert_eq!(color.a, 255),
            other => panic!("expected shape, got {other:?}"),
        }
    }

    #[test]
    fn adjust_opacity_handles_text_and_clamps_color_alpha_between_10_and_100_percent() {
        let mut canvas = AnnotationCanvas {
            items: vec![Annotation::Text {
                pos: PhysicalPoint::new(5, 5),
                text: "Alpha".into(),
                color: Rgba::new(0x10, 0x20, 0x30, 0xFF),
                font_size: 24,
                bold: true,
                italic: false,
                outline: false,
                background: None,
                underline: false,
            }],
            ..Default::default()
        };
        canvas.last_drawn_index = Some(0);
        assert!(canvas.adjust_opacity(-1000));
        match &canvas.items[0] {
            Annotation::Text { color, .. } => {
                assert_eq!(color.a, opacity_percent_to_alpha(10));
                assert_eq!(color.a, 26);
                assert_eq!((color.r, color.g, color.b), (0x10, 0x20, 0x30));
            }
            other => panic!("expected text, got {other:?}"),
        }
        let snapshots = canvas.undo_history.len();
        assert!(!canvas.adjust_opacity(-10), "低于 10% 应保持不变");
        assert_eq!(canvas.undo_history.len(), snapshots, "未变化不得入撤销栈");
        assert!(canvas.adjust_opacity(1000));
        match &canvas.items[0] {
            Annotation::Text { color, .. } => assert_eq!(color.a, 255),
            other => panic!("expected text, got {other:?}"),
        }
        let snapshots = canvas.undo_history.len();
        assert!(!canvas.adjust_opacity(10), "超过 100% 应保持不变");
        assert_eq!(canvas.undo_history.len(), snapshots);
        assert!(canvas.undo());
        match &canvas.items[0] {
            Annotation::Text { color, .. } => assert_eq!(color.a, 26),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn adjust_opacity_adjusts_spotlight_and_watermark_and_clamps() {
        let mut spotlight_canvas = AnnotationCanvas {
            items: vec![Annotation::Spotlight {
                kind: ShapeKind::Rect,
                rect: PhysicalRect::new(10, 10, 40, 40),
                corner_radius: 0.0,
                opacity: 50,
            }],
            ..Default::default()
        };
        spotlight_canvas.last_drawn_index = Some(0);
        assert!(spotlight_canvas.adjust_opacity(-10));
        assert!(matches!(
            &spotlight_canvas.items[0],
            Annotation::Spotlight { opacity: 40, .. }
        ));
        assert_eq!(spotlight_canvas.highlight_opacity, 40);
        assert!(spotlight_canvas.adjust_opacity(-100));
        assert!(matches!(
            &spotlight_canvas.items[0],
            Annotation::Spotlight { opacity: 5, .. }
        ));
        assert!(!spotlight_canvas.adjust_opacity(-10), "聚光灯下限为 5");
        assert!(spotlight_canvas.adjust_opacity(200));
        assert!(matches!(
            &spotlight_canvas.items[0],
            Annotation::Spotlight { opacity: 100, .. }
        ));
        assert_eq!(spotlight_canvas.highlight_opacity, 100);
        assert!(!spotlight_canvas.adjust_opacity(10), "聚光灯上限为 100");
        assert!(spotlight_canvas.undo());
        assert!(matches!(
            &spotlight_canvas.items[0],
            Annotation::Spotlight { opacity: 5, .. }
        ));

        let mut watermark_canvas = AnnotationCanvas {
            items: vec![Annotation::Watermark {
                text: "内部资料".into(),
                color: Rgba::new(0x88, 0x90, 0x9E, 0xFF),
                font_size: 24,
                opacity: 28,
                angle_deg: -30,
                spacing: 90,
                offset_x: 0,
                offset_y: 0,
            }],
            ..Default::default()
        };
        watermark_canvas.last_drawn_index = Some(0);
        assert!(watermark_canvas.adjust_opacity(10));
        assert!(matches!(
            &watermark_canvas.items[0],
            Annotation::Watermark { opacity: 38, .. }
        ));
        assert_eq!(watermark_canvas.watermark_opacity, 38);
        assert!(watermark_canvas.adjust_opacity(1000));
        assert!(matches!(
            &watermark_canvas.items[0],
            Annotation::Watermark { opacity: 100, .. }
        ));
        assert_eq!(watermark_canvas.watermark_opacity, 100);
        assert!(!watermark_canvas.adjust_opacity(10));
        assert!(watermark_canvas.adjust_opacity(-1000));
        assert!(matches!(
            &watermark_canvas.items[0],
            Annotation::Watermark { opacity: 5, .. }
        ));
        assert_eq!(watermark_canvas.watermark_opacity, 5);
        assert!(!watermark_canvas.adjust_opacity(-10));
        assert!(watermark_canvas.undo());
        assert!(matches!(
            &watermark_canvas.items[0],
            Annotation::Watermark { opacity: 100, .. }
        ));
    }

    #[test]
    fn adjust_opacity_rejects_mosaic_restore_and_empty_target_and_handles_draft() {
        let mut empty = AnnotationCanvas::default();
        assert!(!empty.adjust_opacity(10), "无目标时应返回 false");

        let mut mosaic = AnnotationCanvas {
            items: vec![mosaic_rect_draft()],
            ..Default::default()
        };
        mosaic.last_drawn_index = Some(0);
        assert!(!mosaic.adjust_opacity(-10), "马赛克不支持不透明度调整");
        assert!(mosaic.undo_history.is_empty(), "不支持类型不得写入撤销栈");

        let mut restore = AnnotationCanvas {
            items: vec![restore_rect_annotation(
                StrokeMode::Rect,
                PhysicalRect::new(10, 10, 20, 20),
            )],
            ..Default::default()
        };
        restore.last_drawn_index = Some(0);
        assert!(!restore.adjust_opacity(10), "背景还原不支持不透明度调整");
        assert!(restore.undo_history.is_empty());

        let mut draft_mosaic = AnnotationCanvas {
            draft: Some(mosaic_rect_draft()),
            ..Default::default()
        };
        assert!(!draft_mosaic.adjust_opacity(-10));
        assert!(matches!(
            draft_mosaic.draft,
            Some(Annotation::Mosaic { .. })
        ));

        let mut draft_shape = AnnotationCanvas {
            draft: Some(Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: PhysicalRect::new(10, 10, 40, 30),
                color: Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
                thickness: 2.0,
                line_style: LineStyle::Solid,
                filled: true,
                corner_radius: 0.0,
            }),
            ..Default::default()
        };
        assert!(draft_shape.adjust_opacity(-10));
        match &draft_shape.draft {
            Some(Annotation::Shape { color, .. }) => {
                assert_eq!(color.a, opacity_percent_to_alpha(90))
            }
            other => panic!("expected draft shape, got {other:?}"),
        }
        assert!(
            draft_shape.undo_history.is_empty(),
            "草稿调整不应进入撤销栈"
        );
    }
}
