//! macOS 标注编辑器：拖拽状态机 + 软件光栅化（消费共享标注模型）。
//!
//! 本批次范围（模型来自 `pureshot_ui::canvas`）：
//! - 矩形 / 椭圆：`ToolKind::Shape`，通过 [`AnnotationEditor::set_shape_kind`] 切换；
//! - 直线：`ToolKind::Line`，落为两点折线；
//! - 箭头：`ToolKind::Arrow`，实心三角箭头；
//! - 高亮：`ToolKind::Highlight`，聚光灯语义——按形状与圆角保持内部原样、外部叠加黑色半透明遮罩；`ToolKind::Pen` 保留兼容的半透明粗描边近似；
//! - 矩形马赛克：`ToolKind::Mosaic`，直接复用共享纯算法 `draw_mosaic_annotation`；
//! - 文字：`ToolKind::Text`，点击位置经 [`AnnotationEditor::add_text`] 提交；
//! - 序号：`ToolKind::Step`，点击位置经 [`AnnotationEditor::add_step`] 自动编号提交；
//! - 橡皮擦：`ToolKind::Eraser`，点击位置经 [`AnnotationEditor::erase_at`] 删除命中的标注。
//!
//! 标签、折线与水印留待后续批次；对应工具不产生图元、不绘制。
//!
//! 坐标约定：`begin_drag` / `drag_to` / `add_text` / `add_step` 接收覆盖层视图坐标
//! （逻辑点，原点在覆盖层左上角），内部乘 `scale` 换算为物理像素；
//! `Annotation` 与 `render` 全部使用物理像素，与共享模型及 Windows 画布一致。
//! 若调用方已持有物理像素坐标，用 `scale = 1.0` 构造。

use pureshot_core::{PhysicalPoint, PhysicalRect, Rgba};
use pureshot_ui::canvas::geometry::constrain_square;
use pureshot_ui::canvas::{
    draw_mosaic_annotation, label_pt_to_px, spotlight_dim_alpha, Annotation, ArrowStyle, LineStyle,
    MosaicEffect, ShapeKind, StepFormat, StrokeMode, ToolKind, COLOR_PALETTE, HIGHLIGHT_ALPHA,
    HIGHLIGHT_DEFAULT_OPACITY, LABEL_DEFAULT_FONT_PT,
};
use pureshot_ui::text::TextStyle;

use crate::render::surface::Bitmap;
use crate::render::text::TextEngine;

/// 形状与直线的基础线宽（物理像素 @1x），随编辑器 `scale` 放大。
const BASE_THICKNESS: f32 = 6.0;
/// 画笔高亮兼容近似的粗描边宽度（物理像素 @1x），对齐 Windows 画布的高亮线宽。
const HIGHLIGHT_THICKNESS: f32 = 20.0;
/// 矩形马赛克块大小，取 Windows 配置默认值（合法范围 4..=48）。
const MOSAIC_STRENGTH: u32 = 14;
/// 有效拖拽的最小边长（物理像素），小于该值视为误触，不产生图元。
const MIN_DRAG: i32 = 4;
/// 序号圆的默认直径（物理像素 @1x），取 Windows 画布默认值。
const STEP_DEFAULT_SIZE: f32 = 36.0;
/// 序号外圈白边与默认数字颜色（主色为白时数字改用深色）。
const STEP_RING: Rgba = Rgba::new(0xFF, 0xFF, 0xFF, 0xFF);
const STEP_DARK_TEXT: Rgba = Rgba::new(0x1F, 0x23, 0x29, 0xFF);

/// 进行中的一次拖拽（物理像素坐标）。
struct Drag {
    /// 开始拖拽时的工具快照；拖拽过程中切换工具会取消本次拖拽。
    tool: ToolKind,
    start: PhysicalPoint,
    current: PhysicalPoint,
}

/// 标注编辑器：保存已提交图元、拖拽草稿与撤销/重做历史。
pub struct AnnotationEditor {
    scale: f32,
    tool: ToolKind,
    color: Rgba,
    shape_kind: ShapeKind,
    /// 形状/直线/箭头线宽（@1x 基础像素），构建图元时乘 `scale` 得到物理像素。
    thickness: f32,
    /// 后续新建线型图元（矩形/椭圆描边、直线）的线型。
    line_style: LineStyle,
    /// 后续新建箭头的箭头样式。
    arrow_style: ArrowStyle,
    /// 后续新建矩形/椭圆是否填充。
    filled: bool,
    /// 后续新建矩形的圆角半径（@1x 基础像素），构建图元时乘 `scale`。
    corner_radius: f32,
    items: Vec<Annotation>,
    drag: Option<Drag>,
    /// 下一个序号标注的编号；撤销/重做后按现有图元重新推导。
    next_step: u32,
    /// 每次提交前的 `items` 快照；`begin_drag` 到 `end_drag` 只产生一条历史。
    undo_stack: Vec<Vec<Annotation>>,
    redo_stack: Vec<Vec<Annotation>>,
}

impl AnnotationEditor {
    /// `scale` 是视图点 → 物理像素的倍率（Retina 通常为 2.0）；非有限或非正数按 1.0 处理。
    pub fn new(scale: f32) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        Self {
            scale,
            tool: ToolKind::Shape,
            color: COLOR_PALETTE[0],
            shape_kind: ShapeKind::Rect,
            thickness: BASE_THICKNESS,
            line_style: LineStyle::Solid,
            arrow_style: ArrowStyle::FilledSingle,
            filled: false,
            corner_radius: 0.0,
            items: Vec::new(),
            drag: None,
            next_step: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    /// 切换工具；切换会取消进行中的拖拽（与 Windows 画布一致），不影响已有图元。
    pub fn set_tool(&mut self, tool: ToolKind) {
        self.tool = tool;
        self.drag = None;
    }

    pub fn tool(&self) -> ToolKind {
        self.tool
    }

    /// 选择 Shape 工具产出矩形还是椭圆。
    pub fn set_shape_kind(&mut self, kind: ShapeKind) {
        self.shape_kind = kind;
    }

    /// 设置后续新建图元的颜色；高亮会在此基础上改用固定半透明 alpha。
    pub fn set_color(&mut self, color: Rgba) {
        self.color = color;
    }

    /// 当前颜色（新建图元使用；高亮会替换其 alpha）。
    pub fn color(&self) -> Rgba {
        self.color
    }

    /// 设置后续新建图元的线宽（@1x 基础像素，构建时乘编辑器 `scale`）。
    ///
    /// 非有限值忽略；超出 `1.0..=40.0` 时截断。
    pub fn set_thickness(&mut self, base_px: f32) {
        if base_px.is_finite() {
            self.thickness = base_px.clamp(1.0, 40.0);
        }
    }

    /// 当前线宽（@1x 基础像素，不含 `scale`）。
    pub fn thickness(&self) -> f32 {
        self.thickness
    }

    /// 设置后续新建矩形/椭圆描边与直线的线型；高亮仍固定实线。
    pub fn set_line_style(&mut self, style: LineStyle) {
        self.line_style = style;
    }

    /// 当前线型（矩形/椭圆描边、直线使用）。
    pub fn line_style(&self) -> LineStyle {
        self.line_style
    }

    /// 设置后续新建箭头的样式。
    pub fn set_arrow_style(&mut self, style: ArrowStyle) {
        self.arrow_style = style;
    }

    /// 当前箭头样式。
    pub fn arrow_style(&self) -> ArrowStyle {
        self.arrow_style
    }

    /// 设置后续新建矩形/椭圆是否填充；线型工具（直线/高亮）忽略该设置。
    pub fn set_filled(&mut self, filled: bool) {
        self.filled = filled;
    }

    /// 当前是否填充矩形/椭圆。
    pub fn filled(&self) -> bool {
        self.filled
    }

    /// 设置后续新建矩形的圆角半径（@1x 基础像素，构建时乘编辑器 `scale`）；
    /// 0 表示直角。非有限值忽略；超出 `0.0..=40.0` 时截断。
    pub fn set_corner_radius(&mut self, base_px: f32) {
        if base_px.is_finite() {
            self.corner_radius = base_px.clamp(0.0, 40.0);
        }
    }

    /// 当前矩形圆角半径（@1x 基础像素，不含 `scale`）。
    pub fn corner_radius(&self) -> f32 {
        self.corner_radius
    }

    /// 开始一次拖拽；文字/序号/橡皮擦是点击工具，标签/折线/水印尚未实现，均直接忽略。
    pub fn begin_drag(&mut self, x: f64, y: f64) {
        if !matches!(
            self.tool,
            ToolKind::Shape
                | ToolKind::Pen
                | ToolKind::Highlight
                | ToolKind::Arrow
                | ToolKind::Line
                | ToolKind::Mosaic
        ) {
            // 文字/序号/橡皮擦走点击提交；标签、水印与折线后续批次。
            return;
        }
        let Some(start) = self.to_pixel(x, y) else {
            return;
        };
        self.drag = Some(Drag {
            tool: self.tool,
            start,
            current: start,
        });
    }

    /// 更新拖拽终点；没有进行中的拖拽时忽略。
    pub fn drag_to(&mut self, x: f64, y: f64) {
        self.drag_to_with_modifier(x, y, false);
    }

    /// 更新拖拽终点并按修饰键约束形状（等价于 `drag_to` 的宽松入口）。
    ///
    /// 按住 Shift 拖拽矩形/椭圆或区域高亮时，终点在物理像素坐标下经
    /// [`constrain_square`] 约束为等宽高等效点，得到正方形/正圆。
    pub fn drag_to_with_modifier(&mut self, x: f64, y: f64, shift: bool) {
        let Some(point) = self.to_pixel(x, y) else {
            return;
        };
        if let Some(drag) = &mut self.drag {
            drag.current = if shift && matches!(drag.tool, ToolKind::Shape | ToolKind::Highlight) {
                constrain_square(drag.start, point)
            } else {
                point
            };
        }
    }

    /// 结束拖拽并提交图元；尺寸不足视为误触，不产生历史。
    pub fn end_drag(&mut self) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let Some(annotation) = self.build_annotation(&drag) else {
            return;
        };
        self.undo_stack.push(self.items.clone());
        self.redo_stack.clear();
        self.items.push(annotation);
    }

    /// 在点击处提交一段文字；空白文本或非法坐标不产生图元，返回 `false`。
    ///
    /// 字号以 pt 为源，按编辑器 `scale` 换算成物理像素后存入共享模型；
    /// 点击点作为行框左上角（Windows 会再按字体内部 leading 微调锚点）。
    pub fn add_text(&mut self, x: f64, y: f64, text: String) -> bool {
        if text.trim().is_empty() {
            return false;
        }
        let Some(pos) = self.to_pixel(x, y) else {
            return false;
        };
        self.undo_stack.push(self.items.clone());
        self.redo_stack.clear();
        self.items.push(Annotation::Text {
            pos,
            text,
            color: self.color,
            font_size: label_pt_to_px(LABEL_DEFAULT_FONT_PT, self.scale),
            // 文字样式（粗体/斜体/描边、背景与下划线）后续接入工具栏后再开放。
            bold: false,
            italic: false,
            outline: false,
            background: None,
            underline: false,
        });
        true
    }

    /// 在点击处提交一个序号标注并返回新编号；坐标非法时不创建，返回 0。
    ///
    /// 编号从 1 开始自动递增，圆圈直径沿用 Windows 画布的 36px 默认值并按 `scale` 放大。
    pub fn add_step(&mut self, x: f64, y: f64) -> u32 {
        let Some(center) = self.to_pixel(x, y) else {
            return 0;
        };
        let number = self.next_step;
        self.next_step = self.next_step.saturating_add(1);
        self.undo_stack.push(self.items.clone());
        self.redo_stack.clear();
        self.items.push(Annotation::Step {
            center,
            number,
            // 序号格式后续接入设置后再开放，当前与 Windows 默认一致用阿拉伯数字。
            format: StepFormat::Arabic,
            color: self.color,
            size: (STEP_DEFAULT_SIZE * self.scale).round().max(1.0) as u32,
        });
        number
    }

    /// 撤销/重做/清空后按现有图元重新推导下一个序号，避免编号重复。
    fn sync_next_step(&mut self) {
        self.next_step = self
            .items
            .iter()
            .filter_map(|item| match item {
                Annotation::Step { number, .. } => Some(*number),
                _ => None,
            })
            .max()
            .map_or(1, |max| max.saturating_add(1));
    }

    /// 撤销上一次提交；没有可撤销历史时返回 `false`。
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack
            .push(std::mem::replace(&mut self.items, previous));
        self.drag = None;
        self.sync_next_step();
        true
    }

    /// 重做上一次撤销；没有可重做历史时返回 `false`。
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack
            .push(std::mem::replace(&mut self.items, next));
        self.drag = None;
        self.sync_next_step();
        true
    }

    pub fn items(&self) -> &[Annotation] {
        &self.items
    }

    /// 清空全部图元；清空本身可撤销。
    #[allow(dead_code)] // 覆盖层暂无清空入口，保留给工具栏接入。
    pub fn clear(&mut self) {
        self.drag = None;
        if self.items.is_empty() {
            return;
        }
        self.undo_stack.push(self.items.clone());
        self.redo_stack.clear();
        self.items.clear();
        self.sync_next_step();
    }

    /// 删除视图坐标 `(x, y)` 处最上层的标注；命中返回 `true`，删除可撤销。
    ///
    /// 点选按各类图元的包围盒或几何距离近似（粗描边带半宽容差），
    /// 坐标先乘 `scale` 换算为物理像素，与已提交图元口径一致。
    pub fn erase_at(&mut self, x: f64, y: f64) -> bool {
        let Some(point) = self.to_pixel(x, y) else {
            return false;
        };
        let Some(index) = self.items.iter().rposition(|item| hit_test(item, point)) else {
            return false;
        };
        self.undo_stack.push(self.items.clone());
        self.redo_stack.clear();
        self.items.remove(index);
        self.sync_next_step();
        true
    }

    /// 把全部已提交图元与进行中的拖拽草稿绘制到位图（物理像素坐标）。
    ///
    /// 草稿只做实时预览，不进入历史；马赛克会直接改写位图像素。
    /// `engine` 只用于文字与序号数字，字体缓存由覆盖层持有。
    pub fn render(&self, bitmap: &mut Bitmap, engine: &mut TextEngine) {
        let draft = self
            .drag
            .as_ref()
            .and_then(|drag| self.build_annotation(drag));
        // 多个聚光灯共用一张联合遮罩：在首个聚光灯的位置一次性绘制，避免后画遮罩覆盖先前高亮区域。
        let masks: Vec<SpotlightMask> = self
            .items
            .iter()
            .chain(draft.iter())
            .filter_map(SpotlightMask::from_annotation)
            .collect();
        let mut masks_drawn = false;
        for item in &self.items {
            if matches!(item, Annotation::Spotlight { .. }) {
                if !masks_drawn {
                    draw_spotlight_union(bitmap, &masks);
                    masks_drawn = true;
                }
                continue;
            }
            draw_annotation(bitmap, engine, item);
        }
        if let Some(draft) = &draft {
            if matches!(draft, Annotation::Spotlight { .. }) {
                if !masks_drawn {
                    draw_spotlight_union(bitmap, &masks);
                }
            } else {
                draw_annotation(bitmap, engine, draft);
            }
        }
    }

    /// 视图坐标（点）→ 物理像素；非有限坐标返回 `None`。
    fn to_pixel(&self, x: f64, y: f64) -> Option<PhysicalPoint> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        // f64 → i32 的 `as` 转换是饱和的，异常大坐标不会回绕。
        Some(PhysicalPoint::new(
            (x * self.scale as f64).round() as i32,
            (y * self.scale as f64).round() as i32,
        ))
    }

    /// 根据拖拽快照构造共享模型标注；尺寸不足或工具未实现时返回 `None`。
    fn build_annotation(&self, drag: &Drag) -> Option<Annotation> {
        let (start, end) = (drag.start, drag.current);
        let rect = PhysicalRect::from_points(start, end);
        let long_enough =
            |rect: &PhysicalRect| rect.width >= MIN_DRAG as u32 && rect.height >= MIN_DRAG as u32;
        match drag.tool {
            ToolKind::Shape => long_enough(&rect).then_some(Annotation::Shape {
                kind: self.shape_kind,
                rect,
                color: self.color,
                thickness: self.thickness * self.scale,
                line_style: self.line_style,
                filled: self.filled,
                corner_radius: self.corner_radius * self.scale,
            }),
            ToolKind::Highlight => long_enough(&rect).then_some(Annotation::Spotlight {
                // 区域高亮：聚光灯图元，形状内保持原样、外部压暗；macOS 暂无遮罩不透明度控件，用默认值。
                kind: self.shape_kind,
                rect,
                corner_radius: self.corner_radius * self.scale,
                opacity: HIGHLIGHT_DEFAULT_OPACITY,
            }),
            ToolKind::Pen => long_enough(&rect).then_some(Annotation::Shape {
                // 兼容旧入口：保留半透明粗描边矩形近似，厚度与实线固定。
                kind: ShapeKind::Rect,
                rect,
                color: Rgba::new(self.color.r, self.color.g, self.color.b, HIGHLIGHT_ALPHA),
                thickness: HIGHLIGHT_THICKNESS * self.scale,
                line_style: LineStyle::Solid,
                filled: false,
                corner_radius: 0.0,
            }),
            ToolKind::Line => ((end.x - start.x).abs() >= MIN_DRAG
                || (end.y - start.y).abs() >= MIN_DRAG)
                .then_some(Annotation::Polyline {
                    points: vec![start, end],
                    // 直线没有弯曲段，控制点全部为空。
                    controls: vec![None],
                    color: self.color,
                    thickness: self.thickness * self.scale,
                    line_style: self.line_style,
                }),
            ToolKind::Arrow => ((end.x - start.x).abs() >= MIN_DRAG
                || (end.y - start.y).abs() >= MIN_DRAG)
                .then_some(Annotation::Arrow {
                    start,
                    end,
                    // 本批只有直线箭头，弯曲控制点后续批次接入。
                    control: None,
                    color: self.color,
                    thickness: self.thickness * self.scale,
                    style: self.arrow_style,
                }),
            ToolKind::Mosaic => long_enough(&rect).then_some(Annotation::Mosaic {
                mode: StrokeMode::Rect,
                rect,
                // Rect 模式不使用笔刷点。
                points: Vec::new(),
                brush_radius: 0.0,
                effect: MosaicEffect::Pixelate,
                strength: MOSAIC_STRENGTH,
            }),
            // 其余工具在 `begin_drag` 已被拒绝，这里兜底不产生图元。
            _ => None,
        }
    }
}

/// 点选命中：按图元包围盒或几何距离近似判断，容差随线宽/字号放大。
///
/// 橡皮擦只要求删除「点到的那个标注」，不做像素级精确命中；
/// 粗描边图元按半宽外扩，贴近描边的点击也能命中。
fn hit_test(item: &Annotation, point: PhysicalPoint) -> bool {
    let px = point.x as f32;
    let py = point.y as f32;
    match item {
        Annotation::Shape {
            kind,
            rect,
            thickness,
            ..
        } => {
            let pad = (thickness * 0.5).max(2.0);
            match kind {
                ShapeKind::Rect => rect_contains_padded(*rect, px, py, pad),
                ShapeKind::Ellipse => {
                    let rx = rect.width as f32 * 0.5;
                    let ry = rect.height as f32 * 0.5;
                    if rx < 0.5 || ry < 0.5 {
                        return false;
                    }
                    let cx = rect.x as f32 + rx;
                    let cy = rect.y as f32 + ry;
                    let nx = (px - cx) / rx;
                    let ny = (py - cy) / ry;
                    // 归一化半径 1 对应椭圆边界，把像素容差折算到归一化单位。
                    let tolerance = pad / rx.min(ry);
                    (nx * nx + ny * ny).sqrt() <= 1.0 + tolerance
                }
            }
        }
        Annotation::Spotlight { kind, rect, .. } => match kind {
            ShapeKind::Rect => rect_contains_padded(*rect, px, py, 0.0),
            ShapeKind::Ellipse => {
                let rx = rect.width as f32 * 0.5;
                let ry = rect.height as f32 * 0.5;
                if rx < 0.5 || ry < 0.5 {
                    return false;
                }
                let nx = (px - (rect.x as f32 + rx)) / rx;
                let ny = (py - (rect.y as f32 + ry)) / ry;
                (nx * nx + ny * ny).sqrt() <= 1.0
            }
        },
        Annotation::Arrow {
            start,
            end,
            thickness,
            ..
        } => distance_to_segment(px, py, *start, *end) <= (thickness * 2.0).max(8.0),
        Annotation::Polyline {
            points, thickness, ..
        } => {
            let tolerance = (thickness * 0.5).max(4.0);
            match points.as_slice() {
                [] => false,
                [only] => (px - only.x as f32).hypot(py - only.y as f32) <= tolerance,
                _ => points
                    .windows(2)
                    .any(|seg| distance_to_segment(px, py, seg[0], seg[1]) <= tolerance),
            }
        }
        Annotation::Pen {
            points, thickness, ..
        } => {
            let tolerance = (thickness * 0.5).max(4.0);
            points
                .iter()
                .any(|pt| (px - pt.x as f32).hypot(py - pt.y as f32) <= tolerance)
        }
        Annotation::Text {
            pos,
            text,
            font_size,
            ..
        } => {
            // 没有文本测量引擎时的近似包围盒：字宽取 0.62 倍字号、行高取 1.25 倍字号。
            let chars = text.chars().count().max(1) as f32;
            let width = *font_size as f32 * 0.62 * chars;
            let height = *font_size as f32 * 1.25;
            px >= pos.x as f32 - 2.0
                && py >= pos.y as f32 - 2.0
                && px <= pos.x as f32 + width + 2.0
                && py <= pos.y as f32 + height + 2.0
        }
        Annotation::Label { dot, font_px, .. } => {
            (px - dot.x as f32).hypot(py - dot.y as f32) <= *font_px as f32 * 0.8 + 2.0
        }
        Annotation::Step { center, size, .. } => {
            (px - center.x as f32).hypot(py - center.y as f32) <= *size as f32 * 0.5 + 2.0
        }
        Annotation::Mosaic { rect, .. } => rect_contains_padded(*rect, px, py, 0.0),
        // 水印当前不由本编辑器创建；不做命中。
        Annotation::Watermark { .. } => false,
        // 背景还原橡皮擦本编辑器尚未实现；不做命中（最小适配保证共享模型新变体可编译）。
        Annotation::Restore { .. } => false,
    }
}

/// 浮点坐标是否落在矩形内（含 `pad` 外扩）；右/下边界为开区间。
fn rect_contains_padded(rect: PhysicalRect, px: f32, py: f32, pad: f32) -> bool {
    let left = rect.x as f32 - pad;
    let top = rect.y as f32 - pad;
    let right = rect.right() as f32 + pad;
    let bottom = rect.bottom() as f32 + pad;
    px >= left && px < right && py >= top && py < bottom
}

/// 点到线段的距离（像素）。
fn distance_to_segment(px: f32, py: f32, a: PhysicalPoint, b: PhysicalPoint) -> f32 {
    let (ax, ay) = (a.x as f32, a.y as f32);
    let (bx, by) = (b.x as f32, b.y as f32);
    let vx = bx - ax;
    let vy = by - ay;
    let len_sq = vx * vx + vy * vy;
    if len_sq < 1e-6 {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * vx + (py - ay) * vy) / len_sq).clamp(0.0, 1.0);
    (px - (ax + t * vx)).hypot(py - (ay + t * vy))
}

/// 将一个共享模型标注绘制到位图；未实现类型静默跳过（后续批次）。
fn draw_annotation(bitmap: &mut Bitmap, engine: &mut TextEngine, item: &Annotation) {
    match item {
        Annotation::Shape {
            kind,
            rect,
            color,
            thickness,
            line_style,
            filled,
            corner_radius,
        } => draw_shape(
            bitmap,
            *kind,
            *rect,
            *color,
            *thickness,
            *line_style,
            *filled,
            *corner_radius,
        ),
        Annotation::Spotlight {
            kind,
            rect,
            corner_radius,
            opacity,
        } => draw_spotlight(bitmap, *kind, *rect, *corner_radius, *opacity),
        Annotation::Arrow {
            start,
            end,
            control: _,
            color,
            thickness,
            style,
        } => draw_arrow(bitmap, *start, *end, *thickness, *color, *style),
        Annotation::Polyline {
            points,
            controls: _,
            color,
            thickness,
            line_style,
        } => {
            // 本批只绘制直线段；带弯曲控制点的折线后续批次接入。
            let pattern = line_style.pattern();
            let unit = thickness.max(2.0);
            let mut phase = 0.0;
            for segment in points.windows(2) {
                phase = draw_styled_line_segment(
                    bitmap,
                    (segment[0].x as f32, segment[0].y as f32),
                    (segment[1].x as f32, segment[1].y as f32),
                    *thickness,
                    *color,
                    pattern,
                    unit,
                    phase,
                );
            }
        }
        Annotation::Mosaic {
            mode,
            rect,
            points,
            brush_radius,
            effect,
            strength,
        } => {
            // 最小适配：位图缓冲区直接就是共享算法要求的非预乘 BGRA 行优先布局，
            // 位图坐标原点在左上角，因此 origin 传 (0, 0)、不做额外裁剪。
            draw_mosaic_annotation(
                *mode,
                *rect,
                points,
                *brush_radius,
                *effect,
                *strength,
                &mut bitmap.bgra,
                bitmap.width as usize,
                bitmap.height as usize,
                PhysicalPoint::new(0, 0),
                None,
            );
        }
        Annotation::Text {
            pos,
            text,
            color,
            font_size,
            // 粗体/斜体/描边后续批次接入，当前按常规正文绘制。
            bold: _,
            italic: _,
            outline: _,
            background,
            underline,
        } => {
            let style = TextStyle::UiBody;
            let font_px = *font_size as f32;
            let scale = font_scale(style, font_px);
            let width = engine.measure_width(text, style, scale);
            let line_height = engine.line_height(style, scale);
            let text_width = width.ceil().max(0.0) as i32;
            let text_height = line_height.ceil().max(1.0) as i32;
            // 顺序与 Windows 画布一致：背景矩形 → 正文 → 下划线；
            // `fill_rect` 自带越界裁剪，半透明背景走 source-over 混合。
            if let Some(background) = background {
                if text_width > 0 {
                    let pad_x = ((font_px * 0.18).round() as i32).max(1);
                    let pad_y = ((font_px * 0.10).round() as i32).max(1);
                    bitmap.fill_rect(
                        pos.x.saturating_sub(pad_x),
                        pos.y.saturating_sub(pad_y),
                        text_width.saturating_add(pad_x.saturating_mul(2)),
                        text_height.saturating_add(pad_y.saturating_mul(2)),
                        *background,
                    );
                }
            }
            engine.draw_text(bitmap, text, pos.x, pos.y, style, scale, *color);
            if *underline && text_width > 0 {
                let thickness = ((font_px * 0.07).round() as i32).max(1);
                let offset = ((font_px * 0.08).round() as i32).max(1);
                let y = pos.y.saturating_add(text_height).saturating_sub(offset);
                bitmap.fill_rect(pos.x, y, text_width, thickness, *color);
            }
        }
        Annotation::Step {
            center,
            number,
            format,
            color,
            size,
        } => draw_step(bitmap, engine, *center, *number, *format, *color, *size),
        // 标签、画笔、水印：本批不绘制，留待后续批次。
        _ => {}
    }
}

/// 聚光灯遮罩参数；同屏多个聚光灯取并集形成一张遮罩，并集外按最高不透明度压暗。
#[derive(Clone, Copy)]
struct SpotlightMask {
    kind: ShapeKind,
    rect: PhysicalRect,
    corner_radius: f32,
    opacity: u8,
}

impl SpotlightMask {
    fn from_annotation(item: &Annotation) -> Option<Self> {
        match item {
            Annotation::Spotlight {
                kind,
                rect,
                corner_radius,
                opacity,
            } => Some(Self {
                kind: *kind,
                rect: *rect,
                corner_radius: *corner_radius,
                opacity: *opacity,
            }),
            _ => None,
        }
    }
}

/// 聚光灯联合遮罩：任一形状内部保持原像素，所有形状并集外部叠加黑色半透明遮罩。
fn draw_spotlight_union(bitmap: &mut Bitmap, masks: &[SpotlightMask]) {
    let Some(largest) = masks.iter().map(|m| m.opacity).max() else {
        return;
    };
    let dim = Rgba::new(0x00, 0x00, 0x00, spotlight_dim_alpha(largest));
    for py in 0..bitmap.height as i32 {
        for px in 0..bitmap.width as i32 {
            let x = px as f32 + 0.5;
            let y = py as f32 + 0.5;
            let mut inside = 0.0f32;
            for mask in masks {
                let left = mask.rect.x as f32 - 1.0;
                let top = mask.rect.y as f32 - 1.0;
                let right = mask.rect.right() as f32 + 1.0;
                let bottom = mask.rect.bottom() as f32 + 1.0;
                if x < left || x > right || y < top || y > bottom {
                    continue;
                }
                let coverage =
                    spotlight_inside_coverage(mask.kind, mask.rect, mask.corner_radius, x, y);
                if coverage > inside {
                    inside = coverage;
                    if inside >= 1.0 {
                        break;
                    }
                }
            }
            let outside = 1.0 - inside;
            if outside > 0.0 {
                blend_coverage(bitmap, px, py, dim, outside);
            }
        }
    }
}

/// 单个聚光灯高亮：形状内部保持原像素，形状外部叠加黑色半透明遮罩。
fn draw_spotlight(
    bitmap: &mut Bitmap,
    kind: ShapeKind,
    rect: PhysicalRect,
    corner_radius: f32,
    opacity: u8,
) {
    let mask = SpotlightMask {
        kind,
        rect,
        corner_radius,
        opacity,
    };
    draw_spotlight_union(bitmap, &[mask]);
}

/// 像素中心落在聚光灯形状内的抗锯齿覆盖率（0=完全在外，1=完全在内）。
fn spotlight_inside_coverage(
    kind: ShapeKind,
    rect: PhysicalRect,
    corner_radius: f32,
    x: f32,
    y: f32,
) -> f32 {
    match kind {
        ShapeKind::Rect => {
            let half_w = rect.width as f32 * 0.5;
            let half_h = rect.height as f32 * 0.5;
            let r = corner_radius.min(half_w.min(half_h));
            let cx = rect.x as f32 + half_w;
            let cy = rect.y as f32 + half_h;
            let d = rounded_rect_distance(x, y, cx, cy, half_w, half_h, r);
            (0.5 - d).clamp(0.0, 1.0)
        }
        ShapeKind::Ellipse => {
            let rx = (rect.width as f32 * 0.5).max(1.0);
            let ry = (rect.height as f32 * 0.5).max(1.0);
            let cx = rect.x as f32 + rx;
            let cy = rect.y as f32 + ry;
            let nx = (x - cx) / rx;
            let ny = (y - cy) / ry;
            let norm = nx.hypot(ny);
            if norm < 0.0001 {
                return 1.0;
            }
            let gx = nx / rx;
            let gy = ny / ry;
            let signed = (norm - 1.0) / gx.hypot(gy);
            (0.5 - signed).clamp(0.0, 1.0)
        }
    }
}

/// `TextEngine` 只接受样式 + 缩放；把已换算好的物理字号反推成样式缩放，
/// 避免再乘一次显示器倍率（`spec` 内部会做 1.0..=3.0 截断）。
fn font_scale(style: TextStyle, font_px: f32) -> f32 {
    let base = style.spec(1.0).size_px;
    if base > 0.0 {
        font_px / base
    } else {
        1.0
    }
}

/// 序号标注：白色外圈 + 主色实心圆，数字居中，观感对齐 Windows 画布。
fn draw_step(
    bitmap: &mut Bitmap,
    engine: &mut TextEngine,
    center: PhysicalPoint,
    number: u32,
    format: StepFormat,
    color: Rgba,
    size: u32,
) {
    let radius = size as f32 * 0.5;
    if radius < 1.0 {
        return;
    }
    let (cx, cy) = (center.x as f32, center.y as f32);
    let border = (radius * 0.12).clamp(2.0, 4.0);
    fill_circle(bitmap, cx, cy, radius + border, STEP_RING);
    fill_circle(bitmap, cx, cy, radius, color);

    let label = format.format_value(number);
    // 数字颜色与 Windows 一致：白色圆底用深色字，其余主色用白字。
    let ink = if color == STEP_RING {
        STEP_DARK_TEXT
    } else {
        STEP_RING
    };
    // 字号取圆圈直径的 0.56 倍，多位数按字符数收缩，限制在 11..=48px。
    let char_count = label.chars().count().max(1) as f32;
    let font_px = (size as f32 * 0.56 / (1.0 + (char_count - 1.0) * 0.32))
        .round()
        .clamp(11.0, 48.0);
    let style = TextStyle::UiBodySemibold;
    let scale = font_scale(style, font_px);
    let width = engine.measure_width(&label, style, scale);
    let height = engine.line_height(style, scale);
    engine.draw_text(
        bitmap,
        &label,
        (cx - width * 0.5).round() as i32,
        (cy - height * 0.5).round() as i32,
        style,
        scale,
        ink,
    );
}

/// 抗锯齿实心圆：按到圆周的有符号距离计算覆盖率，与 Windows 画布的
/// `fill_circle_clipped` 使用同一公式。
fn fill_circle(bitmap: &mut Bitmap, cx: f32, cy: f32, radius: f32, color: Rgba) {
    if radius < 0.5 {
        return;
    }
    let x0 = ((cx - radius - 1.0).floor() as i32).max(0);
    let x1 = ((cx + radius + 1.0).ceil() as i32).min(bitmap.width as i32 - 1);
    let y0 = ((cy - radius - 1.0).floor() as i32).max(0);
    let y1 = ((cy + radius + 1.0).ceil() as i32).min(bitmap.height as i32 - 1);
    for py in y0..=y1 {
        for px in x0..=x1 {
            let dx = px as f32 + 0.5 - cx;
            let dy = py as f32 + 0.5 - cy;
            let coverage = (0.5 - ((dx * dx + dy * dy).sqrt() - radius)).clamp(0.0, 1.0);
            if coverage > 0.0 {
                blend_coverage(bitmap, px, py, color, coverage);
            }
        }
    }
}

/// 按覆盖率把颜色混合到单个像素；`coverage` 超出 0..=1 时截断。
fn blend_coverage(bitmap: &mut Bitmap, x: i32, y: i32, color: Rgba, coverage: f32) {
    let alpha = (color.a as f32 * coverage).round().clamp(0.0, 255.0) as u8;
    if alpha == 0 {
        return;
    }
    bitmap.blend_pixel(x, y, Rgba::new(color.r, color.g, color.b, alpha));
}

/// 抗锯齿线段：逐像素计算到线段的距离，按覆盖率混合。
///
/// 与共享层 `Surface::draw_line_aa` 同一算法（线段距离场），保持两端不同平台观感一致。
fn draw_line_aa(bitmap: &mut Bitmap, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: Rgba) {
    let half = (width * 0.5).max(0.5);
    let pad = half + 1.5;
    let bx0 = ((x0.min(x1) - pad).floor() as i32).max(0);
    let bx1 = ((x0.max(x1) + pad).ceil() as i32).min(bitmap.width as i32 - 1);
    let by0 = ((y0.min(y1) - pad).floor() as i32).max(0);
    let by1 = ((y0.max(y1) + pad).ceil() as i32).min(bitmap.height as i32 - 1);
    if bx1 < bx0 || by1 < by0 {
        return;
    }

    let vx = x1 - x0;
    let vy = y1 - y0;
    let len_sq = (vx * vx + vy * vy).max(1e-6);
    for py in by0..=by1 {
        let fy = py as f32 + 0.5;
        for px in bx0..=bx1 {
            let fx = px as f32 + 0.5;
            let t = (((fx - x0) * vx + (fy - y0) * vy) / len_sq).clamp(0.0, 1.0);
            let dx = fx - (x0 + t * vx);
            let dy = fy - (y0 + t * vy);
            let coverage = (0.5 - ((dx * dx + dy * dy).sqrt() - half)).clamp(0.0, 1.0);
            if coverage > 0.0 {
                blend_coverage(bitmap, px, py, color, coverage);
            }
        }
    }
}

/// 抗锯齿凸多边形填充（顶点顺时针或逆时针均可）。
///
/// 以各边外侧半平面距离的最大值作为有符号距离（内部为负、外部为正），
/// 覆盖率取 `0.5 - distance` 并截断到 0..=1，边缘得到一像素宽的柔和过渡。
fn fill_convex_polygon_aa(bitmap: &mut Bitmap, points: &[(f32, f32)], color: Rgba) {
    if points.len() < 3 {
        return;
    }
    let mut area2 = 0.0f32;
    for (index, &(ax, ay)) in points.iter().enumerate() {
        let (bx, by) = points[(index + 1) % points.len()];
        area2 += ax * by - bx * ay;
    }
    // 按顶点环绕方向统一法线朝外。
    let orient = if area2 >= 0.0 { 1.0 } else { -1.0 };
    let mut edges = Vec::with_capacity(points.len());
    let (mut min_x, mut min_y) = (f32::MAX, f32::MAX);
    let (mut max_x, mut max_y) = (f32::MIN, f32::MIN);
    for (index, &(ax, ay)) in points.iter().enumerate() {
        let (bx, by) = points[(index + 1) % points.len()];
        min_x = min_x.min(ax);
        min_y = min_y.min(ay);
        max_x = max_x.max(ax);
        max_y = max_y.max(ay);
        let dx = bx - ax;
        let dy = by - ay;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-6 {
            continue;
        }
        edges.push((ax, ay, orient * dy / len, -orient * dx / len));
    }
    if edges.is_empty() {
        return;
    }

    let bx0 = (min_x.floor() as i32 - 1).max(0);
    let bx1 = (max_x.ceil() as i32 + 1).min(bitmap.width as i32 - 1);
    let by0 = (min_y.floor() as i32 - 1).max(0);
    let by1 = (max_y.ceil() as i32 + 1).min(bitmap.height as i32 - 1);
    if bx1 < bx0 || by1 < by0 {
        return;
    }

    for py in by0..=by1 {
        let fy = py as f32 + 0.5;
        for px in bx0..=bx1 {
            let fx = px as f32 + 0.5;
            let mut signed = f32::MIN;
            for &(ax, ay, nx, ny) in &edges {
                signed = signed.max((fx - ax) * nx + (fy - ay) * ny);
            }
            let coverage = (0.5 - signed).clamp(0.0, 1.0);
            if coverage > 0.0 {
                blend_coverage(bitmap, px, py, color, coverage);
            }
        }
    }
}

/// 矩形描边：四边整数填充，线宽取整到物理像素；矩形过小时退化为整块填充。
fn stroke_rect(bitmap: &mut Bitmap, rect: PhysicalRect, thickness: f32, color: Rgba) {
    let t = thickness.round().max(1.0) as i32;
    let w = i32::try_from(rect.width).unwrap_or(i32::MAX);
    let h = i32::try_from(rect.height).unwrap_or(i32::MAX);
    if w <= 0 || h <= 0 {
        return;
    }
    if w <= t * 2 || h <= t * 2 {
        bitmap.fill_rect(rect.x, rect.y, w, h, color);
        return;
    }
    bitmap.fill_rect(rect.x, rect.y, w, t, color);
    bitmap.fill_rect(rect.x, rect.bottom() - t, w, t, color);
    bitmap.fill_rect(rect.x, rect.y + t, t, h - t * 2, color);
    bitmap.fill_rect(rect.right() - t, rect.y + t, t, h - t * 2, color);
}

/// 形状绘制入口：矩形支持虚线描边、填充与圆角；椭圆支持虚线描边与填充。
#[allow(clippy::too_many_arguments)]
fn draw_shape(
    bitmap: &mut Bitmap,
    kind: ShapeKind,
    rect: PhysicalRect,
    color: Rgba,
    thickness: f32,
    line_style: LineStyle,
    filled: bool,
    corner_radius: f32,
) {
    let solid = line_style == LineStyle::Solid;
    match kind {
        ShapeKind::Rect => {
            let max_radius = rect.width.min(rect.height) as f32 * 0.5;
            let radius = corner_radius.clamp(0.0, max_radius);
            if filled {
                if radius > 0.5 {
                    fill_rounded_rect(bitmap, rect, radius, color);
                } else {
                    bitmap.fill_rect(
                        rect.x,
                        rect.y,
                        i32::try_from(rect.width).unwrap_or(i32::MAX),
                        i32::try_from(rect.height).unwrap_or(i32::MAX),
                        color,
                    );
                }
            }
            if solid {
                if radius > 0.5 {
                    stroke_rounded_rect(bitmap, rect, radius, thickness, color);
                } else {
                    stroke_rect(bitmap, rect, thickness, color);
                }
            } else {
                // 虚线：沿周界折线连续传递相位，拐角处过渡平滑。
                let points = rect_outline_points(rect, radius);
                let pattern = line_style.pattern();
                let unit = thickness.max(2.0);
                let mut phase = 0.0;
                for pair in points.windows(2) {
                    phase = draw_styled_line_segment(
                        bitmap, pair[0], pair[1], thickness, color, pattern, unit, phase,
                    );
                }
            }
        }
        ShapeKind::Ellipse => draw_ellipse(bitmap, rect, thickness, color, filled, line_style),
    }
}

/// 矩形（可带圆角）周界折线；首点在末尾重复一次以闭合。
fn rect_outline_points(rect: PhysicalRect, radius: f32) -> Vec<(f32, f32)> {
    let x0 = rect.x as f32;
    let y0 = rect.y as f32;
    let x1 = rect.right() as f32;
    let y1 = rect.bottom() as f32;
    if radius <= 0.5 {
        return vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)];
    }
    let steps = ((radius * 0.5).ceil() as usize).clamp(6, 24);
    let corners = [
        (x1 - radius, y0 + radius, -std::f32::consts::FRAC_PI_2, 0.0),
        (x1 - radius, y1 - radius, 0.0, std::f32::consts::FRAC_PI_2),
        (
            x0 + radius,
            y1 - radius,
            std::f32::consts::FRAC_PI_2,
            std::f32::consts::PI,
        ),
        (
            x0 + radius,
            y0 + radius,
            std::f32::consts::PI,
            std::f32::consts::PI * 1.5,
        ),
    ];
    let mut points = Vec::with_capacity(steps * 4 + 5);
    for (cx, cy, start, end) in corners {
        for index in 0..=steps {
            let angle = start + (end - start) * (index as f32 / steps as f32);
            points.push((cx + radius * angle.cos(), cy + radius * angle.sin()));
        }
    }
    if let Some(&first) = points.first() {
        points.push(first);
    }
    points
}

/// 圆角矩形有符号距离：内部为负、外部为正（与 Windows 画布同一公式）。
fn rounded_rect_distance(
    px: f32,
    py: f32,
    cx: f32,
    cy: f32,
    half_w: f32,
    half_h: f32,
    radius: f32,
) -> f32 {
    let dx = (px - cx).abs() - (half_w - radius);
    let dy = (py - cy).abs() - (half_h - radius);
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius
}

/// 圆角矩形填充：距离场抗锯齿，边缘一像素柔和过渡。
fn fill_rounded_rect(bitmap: &mut Bitmap, rect: PhysicalRect, radius: f32, color: Rgba) {
    let half_w = rect.width as f32 * 0.5;
    let half_h = rect.height as f32 * 0.5;
    let cx = rect.x as f32 + half_w;
    let cy = rect.y as f32 + half_h;
    let bx0 = ((cx - half_w - 2.0).floor() as i32).max(0);
    let bx1 = ((cx + half_w + 2.0).ceil() as i32).min(bitmap.width as i32 - 1);
    let by0 = ((cy - half_h - 2.0).floor() as i32).max(0);
    let by1 = ((cy + half_h + 2.0).ceil() as i32).min(bitmap.height as i32 - 1);
    for py in by0..=by1 {
        for px in bx0..=bx1 {
            let d = rounded_rect_distance(
                px as f32 + 0.5,
                py as f32 + 0.5,
                cx,
                cy,
                half_w,
                half_h,
                radius,
            );
            let coverage = (0.5 - d).clamp(0.0, 1.0);
            if coverage > 0.0 {
                blend_coverage(bitmap, px, py, color, coverage);
            }
        }
    }
}

/// 圆角矩形描边：到周界的距离落在半个线宽内即着色。
fn stroke_rounded_rect(
    bitmap: &mut Bitmap,
    rect: PhysicalRect,
    radius: f32,
    thickness: f32,
    color: Rgba,
) {
    let half_w = rect.width as f32 * 0.5;
    let half_h = rect.height as f32 * 0.5;
    let half_t = thickness * 0.5;
    let cx = rect.x as f32 + half_w;
    let cy = rect.y as f32 + half_h;
    let pad = half_t + 2.0;
    let bx0 = ((cx - half_w - pad).floor() as i32).max(0);
    let bx1 = ((cx + half_w + pad).ceil() as i32).min(bitmap.width as i32 - 1);
    let by0 = ((cy - half_h - pad).floor() as i32).max(0);
    let by1 = ((cy + half_h + pad).ceil() as i32).min(bitmap.height as i32 - 1);
    for py in by0..=by1 {
        for px in bx0..=bx1 {
            let d = rounded_rect_distance(
                px as f32 + 0.5,
                py as f32 + 0.5,
                cx,
                cy,
                half_w,
                half_h,
                radius,
            );
            let coverage = (half_t + 0.5 - d.abs()).clamp(0.0, 1.0);
            if coverage > 0.0 {
                blend_coverage(bitmap, px, py, color, coverage);
            }
        }
    }
}

/// 按共享线型分段绘制一条线段，返回末端累计相位供下一条线段衔接。
///
/// 模式单位与共享层/Windows 画布一致：`pattern()` 的每一项乘以 `max(thickness, 2)`。
#[allow(clippy::too_many_arguments)]
fn draw_styled_line_segment(
    bitmap: &mut Bitmap,
    a: (f32, f32),
    b: (f32, f32),
    thickness: f32,
    color: Rgba,
    pattern: &[f32],
    unit: f32,
    start_phase: f32,
) -> f32 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let length = dx.hypot(dy);
    if !length.is_finite() || length < 0.5 {
        return start_phase;
    }
    if pattern.is_empty() {
        draw_line_aa(bitmap, a.0, a.1, b.0, b.1, thickness, color);
        return start_phase + length;
    }
    let period: f32 = pattern.iter().sum::<f32>() * unit;
    if period <= 0.0 {
        draw_line_aa(bitmap, a.0, a.1, b.0, b.1, thickness, color);
        return start_phase + length;
    }
    let (ux, uy) = (dx / length, dy / length);
    let mut pos = 0.0f32;
    while pos < length {
        let mut phase = (start_phase + pos).rem_euclid(period);
        let mut draw = true;
        let mut remaining = period;
        for &mult in pattern {
            let run = mult * unit;
            if phase < run {
                remaining = run - phase;
                break;
            }
            phase -= run;
            draw = !draw;
        }
        let step = remaining.min(length - pos).max(0.5);
        if draw {
            draw_line_aa(
                bitmap,
                a.0 + ux * pos,
                a.1 + uy * pos,
                a.0 + ux * (pos + step),
                a.1 + uy * (pos + step),
                thickness,
                color,
            );
        }
        pos += step;
    }
    start_phase + length
}

/// 椭圆：实线用归一化距离场抗锯齿；虚线沿周界采样后按共享线型分段。
fn draw_ellipse(
    bitmap: &mut Bitmap,
    rect: PhysicalRect,
    thickness: f32,
    color: Rgba,
    filled: bool,
    line_style: LineStyle,
) {
    let rx = rect.width as f32 * 0.5;
    let ry = rect.height as f32 * 0.5;
    if rx < 0.5 || ry < 0.5 {
        return;
    }
    let cx = rect.x as f32 + rx;
    let cy = rect.y as f32 + ry;
    let solid = line_style == LineStyle::Solid;
    if filled || solid {
        let half = thickness * 0.5;
        let unit = rx.min(ry);
        let pad = if filled { 2.0 } else { half + 2.0 };
        let bx0 = ((cx - rx - pad).floor() as i32).max(0);
        let bx1 = ((cx + rx + pad).ceil() as i32).min(bitmap.width as i32 - 1);
        let by0 = ((cy - ry - pad).floor() as i32).max(0);
        let by1 = ((cy + ry + pad).ceil() as i32).min(bitmap.height as i32 - 1);

        for py in by0..=by1 {
            let ny = (py as f32 + 0.5 - cy) / ry;
            for px in bx0..=bx1 {
                let nx = (px as f32 + 0.5 - cx) / rx;
                let d = (nx * nx + ny * ny).sqrt();
                let fill_coverage = if filled {
                    ((1.0 - d) * unit + 0.5).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let ring_coverage = if solid {
                    (0.5 - ((d - 1.0).abs() * unit - half)).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let coverage = fill_coverage.max(ring_coverage);
                if coverage > 0.0 {
                    blend_coverage(bitmap, px, py, color, coverage);
                }
            }
        }
    }
    if !solid {
        let steps = ((rx + ry) * 0.6).clamp(36.0, 180.0) as usize;
        let pattern = line_style.pattern();
        let unit = thickness.max(2.0);
        let mut phase = 0.0;
        let mut prev = (cx + rx, cy);
        for index in 1..=steps {
            let theta = std::f32::consts::TAU * (index as f32 / steps as f32);
            let next = (cx + theta.cos() * rx, cy + theta.sin() * ry);
            phase = draw_styled_line_segment(
                bitmap, prev, next, thickness, color, pattern, unit, phase,
            );
            prev = next;
        }
    }
}

/// 箭头：按共享 `ArrowStyle` 绘制箭杆与箭头（实心/空心/双向/尺寸线）。
fn draw_arrow(
    bitmap: &mut Bitmap,
    start: PhysicalPoint,
    end: PhysicalPoint,
    thickness: f32,
    color: Rgba,
    style: ArrowStyle,
) {
    let (x0, y0) = (start.x as f32, start.y as f32);
    let (x1, y1) = (end.x as f32, end.y as f32);
    let dx = x1 - x0;
    let dy = y1 - y0;
    let length = (dx * dx + dy * dy).sqrt();
    if !length.is_finite() || length < 1.0 {
        return;
    }
    let ux = dx / length;
    let uy = dy / length;
    // 头部尺寸沿用 Windows 画布的 3.6 倍线宽并限制在 14..=56px；短箭头按线段长度收缩。
    let head = (thickness * 3.6).clamp(14.0, 56.0).min(length);
    let wing = head * 0.56;
    match style {
        ArrowStyle::OpenSingle => {
            draw_line_aa(bitmap, x0, y0, x1, y1, thickness, color);
            draw_open_arrowhead(bitmap, (x1, y1), ux, uy, head, wing, thickness, color);
        }
        ArrowStyle::OpenDouble => {
            draw_line_aa(bitmap, x0, y0, x1, y1, thickness, color);
            draw_open_arrowhead(bitmap, (x1, y1), ux, uy, head, wing, thickness, color);
            draw_open_arrowhead(bitmap, (x0, y0), -ux, -uy, head, wing, thickness, color);
        }
        ArrowStyle::FilledDouble => {
            draw_line_aa(
                bitmap,
                x0 + ux * head * 0.7,
                y0 + uy * head * 0.7,
                x1 - ux * head * 0.7,
                y1 - uy * head * 0.7,
                thickness,
                color,
            );
            draw_filled_arrowhead(bitmap, (x1, y1), ux, uy, head, wing, color);
            draw_filled_arrowhead(bitmap, (x0, y0), -ux, -uy, head, wing, color);
        }
        ArrowStyle::Dimension => {
            draw_line_aa(bitmap, x0, y0, x1, y1, thickness, color);
            draw_end_bar(bitmap, (x0, y0), ux, uy, wing, thickness, color);
            draw_end_bar(bitmap, (x1, y1), ux, uy, wing, thickness, color);
        }
        ArrowStyle::DimensionArrow => {
            draw_line_aa(bitmap, x0, y0, x1, y1, thickness, color);
            draw_open_arrowhead(
                bitmap,
                (x1, y1),
                ux,
                uy,
                head * 0.85,
                wing * 0.85,
                thickness,
                color,
            );
            draw_open_arrowhead(
                bitmap,
                (x0, y0),
                -ux,
                -uy,
                head * 0.85,
                wing * 0.85,
                thickness,
                color,
            );
            draw_end_bar(bitmap, (x0, y0), ux, uy, wing, thickness, color);
            draw_end_bar(bitmap, (x1, y1), ux, uy, wing, thickness, color);
        }
        // Tapered 在本壳层按实心单向近似（软件光栅化暂无渐变笔杆）。
        ArrowStyle::Tapered | ArrowStyle::FilledSingle => {
            draw_line_aa(
                bitmap,
                x0,
                y0,
                x1 - ux * head * 0.7,
                y1 - uy * head * 0.7,
                thickness,
                color,
            );
            draw_filled_arrowhead(bitmap, (x1, y1), ux, uy, head, wing, color);
        }
    }
}

/// 实心三角箭头头部；`(ux, uy)` 指向箭尖外侧。
fn draw_filled_arrowhead(
    bitmap: &mut Bitmap,
    tip: (f32, f32),
    ux: f32,
    uy: f32,
    head: f32,
    wing: f32,
    color: Rgba,
) {
    let bx = tip.0 - ux * head;
    let by = tip.1 - uy * head;
    let left = (bx - uy * wing, by + ux * wing);
    let right = (bx + uy * wing, by - ux * wing);
    fill_convex_polygon_aa(bitmap, &[tip, left, right], color);
}

/// 空心 V 形箭头头部：两条从箭尖回折的线段。
#[allow(clippy::too_many_arguments)]
fn draw_open_arrowhead(
    bitmap: &mut Bitmap,
    tip: (f32, f32),
    ux: f32,
    uy: f32,
    head: f32,
    wing: f32,
    thickness: f32,
    color: Rgba,
) {
    let bx = tip.0 - ux * head;
    let by = tip.1 - uy * head;
    let left = (bx - uy * wing, by + ux * wing);
    let right = (bx + uy * wing, by - ux * wing);
    draw_line_aa(bitmap, tip.0, tip.1, left.0, left.1, thickness, color);
    draw_line_aa(bitmap, tip.0, tip.1, right.0, right.1, thickness, color);
}

/// 尺寸线端部横杠：垂直于箭头方向的短线段。
fn draw_end_bar(
    bitmap: &mut Bitmap,
    point: (f32, f32),
    ux: f32,
    uy: f32,
    half_len: f32,
    thickness: f32,
    color: Rgba,
) {
    let a = (point.0 - uy * half_len, point.1 + ux * half_len);
    let b = (point.0 + uy * half_len, point.1 - ux * half_len);
    draw_line_aa(bitmap, a.0, a.1, b.0, b.1, thickness, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    const BACKGROUND: Rgba = Rgba::new(0, 0, 0, 255);
    const WHITE: Rgba = Rgba::new(255, 255, 255, 255);
    const PALETTE_RED: Rgba = COLOR_PALETTE[0];

    fn render_with(editor: &AnnotationEditor, width: u32, height: u32) -> Bitmap {
        let mut bitmap = Bitmap::new(width, height, BACKGROUND);
        let mut engine = TextEngine::new();
        editor.render(&mut bitmap, &mut engine);
        bitmap
    }

    fn drag(editor: &mut AnnotationEditor, from: (f64, f64), to: (f64, f64)) {
        editor.begin_drag(from.0, from.1);
        editor.drag_to(to.0, to.1);
        editor.end_drag();
    }

    fn drag_with_modifier(
        editor: &mut AnnotationEditor,
        from: (f64, f64),
        to: (f64, f64),
        shift: bool,
    ) {
        editor.begin_drag(from.0, from.1);
        editor.drag_to_with_modifier(to.0, to.1, shift);
        editor.end_drag();
    }

    #[test]
    fn shape_rect_drag_draws_four_corners_and_keeps_center_clear() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Shape);
        drag(&mut editor, (5.0, 5.0), (35.0, 25.0));
        assert_eq!(editor.items().len(), 1);
        assert!(matches!(
            editor.items()[0],
            Annotation::Shape {
                kind: ShapeKind::Rect,
                ..
            }
        ));

        let bitmap = render_with(&editor, 40, 30);
        for (x, y) in [(5, 5), (34, 5), (5, 24), (34, 24)] {
            assert_eq!(
                bitmap.get(x, y),
                Some(PALETTE_RED),
                "矩形四角 ({x}, {y}) 应有颜色"
            );
        }
        assert_eq!(bitmap.get(20, 15), Some(BACKGROUND), "矩形内部应保持空心");
    }

    #[test]
    fn filled_ellipse_center_has_color_and_outside_stays_clear() {
        let mut editor = AnnotationEditor::new(1.0);
        // 实心椭圆由共享模型直接构造，验证渲染路径（Shape 工具默认仍为空心）。
        editor.items.push(Annotation::Shape {
            kind: ShapeKind::Ellipse,
            rect: PhysicalRect::new(10, 10, 40, 30),
            color: PALETTE_RED,
            thickness: 6.0,
            line_style: LineStyle::Solid,
            filled: true,
            corner_radius: 0.0,
        });

        let bitmap = render_with(&editor, 60, 50);
        assert_eq!(bitmap.get(30, 25), Some(PALETTE_RED), "椭圆中心应有颜色");
        assert_eq!(
            bitmap.get(11, 11),
            Some(BACKGROUND),
            "包围盒内、椭圆外的角落不应着色"
        );
        assert_eq!(bitmap.get(50, 40), Some(BACKGROUND), "外角不应着色");
    }

    #[test]
    fn stroked_ellipse_ring_has_color_but_center_stays_clear() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Shape);
        editor.set_shape_kind(ShapeKind::Ellipse);
        drag(&mut editor, (10.0, 10.0), (50.0, 40.0));

        let bitmap = render_with(&editor, 60, 50);
        assert_ne!(bitmap.get(50, 25), Some(BACKGROUND), "椭圆右侧描边应有颜色");
        assert_eq!(bitmap.get(30, 25), Some(BACKGROUND), "空心椭圆中心不应着色");
    }

    #[test]
    fn line_drag_colors_both_endpoints() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Line);
        drag(&mut editor, (6.0, 8.0), (30.0, 22.0));
        assert_eq!(editor.items().len(), 1);

        let bitmap = render_with(&editor, 40, 30);
        assert_ne!(bitmap.get(6, 8), Some(BACKGROUND), "直线起点应有颜色");
        assert_ne!(bitmap.get(30, 22), Some(BACKGROUND), "直线终点应有颜色");
        assert_ne!(bitmap.get(18, 15), Some(BACKGROUND), "直线中部应有颜色");
    }

    #[test]
    fn arrow_drag_fills_head_and_stops_at_tip() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Arrow);
        drag(&mut editor, (10.0, 20.0), (60.0, 20.0));

        let bitmap = render_with(&editor, 80, 40);
        // 头部（靠近箭尖）实心，头部外侧与箭尖之外保持背景。
        assert_eq!(bitmap.get(55, 20), Some(PALETTE_RED), "箭头头部应实心填充");
        assert_eq!(bitmap.get(55, 32), Some(BACKGROUND), "头部外侧不应着色");
        assert_eq!(bitmap.get(66, 20), Some(BACKGROUND), "箭尖之外不应着色");
        assert_ne!(bitmap.get(20, 20), Some(BACKGROUND), "箭杆应有颜色");
    }

    #[test]
    fn undo_redo_follow_item_counts_and_new_draw_clears_redo() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Shape);
        drag(&mut editor, (4.0, 4.0), (20.0, 20.0));
        drag(&mut editor, (24.0, 4.0), (40.0, 20.0));
        assert_eq!(editor.items().len(), 2);

        assert!(editor.undo());
        assert_eq!(editor.items().len(), 1);
        assert!(editor.undo());
        assert_eq!(editor.items().len(), 0);
        assert!(!editor.undo(), "历史耗尽后 undo 应返回 false");

        assert!(editor.redo());
        assert_eq!(editor.items().len(), 1);
        assert!(editor.redo());
        assert_eq!(editor.items().len(), 2);
        assert!(!editor.redo(), "重做耗尽后 redo 应返回 false");

        // 撤销后重新绘制必须清空重做栈。
        assert!(editor.undo());
        drag(&mut editor, (28.0, 24.0), (44.0, 40.0));
        assert_eq!(editor.items().len(), 2);
        assert!(!editor.redo(), "新绘制后旧的重做历史必须失效");
    }

    #[test]
    fn clear_removes_items_and_is_undoable() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Shape);
        drag(&mut editor, (4.0, 4.0), (20.0, 20.0));

        editor.clear();
        assert!(editor.items().is_empty());
        assert!(editor.undo(), "清空应可撤销");
        assert_eq!(editor.items().len(), 1);
    }

    #[test]
    fn mosaic_drag_reduces_adjacent_pixel_transitions() {
        let mut bitmap = Bitmap::new(64, 40, BACKGROUND);
        for y in 0..40 {
            for x in 0..64 {
                if (x + y) % 2 == 0 {
                    bitmap.put(x, y, WHITE);
                }
            }
        }
        let transitions = |bitmap: &Bitmap| -> usize {
            let mut count = 0;
            for y in 8..32 {
                for x in 8..55 {
                    if bitmap.get(x, y) != bitmap.get(x + 1, y) {
                        count += 1;
                    }
                }
            }
            count
        };
        let before = transitions(&bitmap);
        let before_pixel = bitmap.get(9, 9);

        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Mosaic);
        drag(&mut editor, (8.0, 8.0), (56.0, 32.0));
        assert!(matches!(editor.items()[0], Annotation::Mosaic { .. }));

        let mut engine = TextEngine::new();
        editor.render(&mut bitmap, &mut engine);

        let after = transitions(&bitmap);
        assert!(before > 0, "测试前置图案应有相邻像素差异");
        assert!(
            after * 4 < before,
            "马赛克后相邻差异应显著下降：before={before}, after={after}"
        );
        assert_ne!(
            bitmap.get(9, 9),
            before_pixel,
            "马赛克区域内的像素必须被改写"
        );
    }

    #[test]
    fn scale_two_maps_view_points_to_physical_pixels() {
        let mut editor = AnnotationEditor::new(2.0);
        editor.set_tool(ToolKind::Shape);
        drag(&mut editor, (5.0, 5.0), (30.0, 25.0));
        match &editor.items()[0] {
            Annotation::Shape {
                rect, thickness, ..
            } => {
                assert_eq!(*rect, PhysicalRect::new(10, 10, 50, 40));
                assert_eq!(*thickness, BASE_THICKNESS * 2.0);
            }
            other => panic!("期望矩形标注，实际 {other:?}"),
        }

        let bitmap = render_with(&editor, 80, 60);
        assert_eq!(bitmap.get(10, 10), Some(PALETTE_RED));
        assert_eq!(bitmap.get(9, 9), Some(BACKGROUND));
        assert_eq!(bitmap.get(35, 30), Some(BACKGROUND), "内部保持空心");
    }

    #[test]
    fn highlight_uses_half_transparent_stroke_rect() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Pen);
        drag(&mut editor, (10.0, 10.0), (80.0, 60.0));
        match &editor.items()[0] {
            Annotation::Shape {
                color, thickness, ..
            } => {
                assert_eq!(color.r, PALETTE_RED.r);
                assert_eq!(color.a, HIGHLIGHT_ALPHA);
                assert_eq!(*thickness, HIGHLIGHT_THICKNESS);
            }
            other => panic!("期望高亮矩形，实际 {other:?}"),
        }

        let bitmap = render_with(&editor, 100, 80);
        let edge = bitmap.get(10, 10).expect("高亮描边像素");
        assert_ne!(edge, BACKGROUND, "高亮描边应可见");
        assert_ne!(edge, PALETTE_RED, "高亮必须带半透明混合");
        assert!(edge.r < PALETTE_RED.r, "黑色背景上半透明高亮应变暗");
        assert_eq!(bitmap.get(45, 35), Some(BACKGROUND), "高亮内部保持空心");
    }

    #[test]
    fn highlight_tool_builds_spotlight_and_dims_outside_only() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Highlight);
        editor.set_shape_kind(ShapeKind::Rect);
        editor.set_corner_radius(8.0);
        drag(&mut editor, (10.0, 10.0), (80.0, 60.0));
        match &editor.items()[0] {
            Annotation::Spotlight {
                kind,
                rect,
                corner_radius,
                opacity,
            } => {
                assert_eq!(*kind, ShapeKind::Rect);
                assert_eq!(*rect, PhysicalRect::new(10, 10, 70, 50));
                assert_eq!(*corner_radius, 8.0);
                assert_eq!(*opacity, HIGHLIGHT_DEFAULT_OPACITY);
            }
            other => panic!("期望聚光灯高亮区域，实际 {other:?}"),
        }

        // 白色底图上验证：形状内部保持原像素，外部被黑色半透明遮罩压暗。
        let mut bitmap = Bitmap::new(100, 80, WHITE);
        let mut engine = TextEngine::new();
        editor.render(&mut bitmap, &mut engine);
        assert_eq!(bitmap.get(45, 35), Some(WHITE), "聚光灯内部保持原像素");
        let outside = bitmap.get(5, 5).expect("外部像素");
        let dim_alpha = spotlight_dim_alpha(HIGHLIGHT_DEFAULT_OPACITY) as u32;
        let expected_dim = (WHITE.r as u32 * (255 - dim_alpha) + 127) / 255;
        assert_eq!(outside.r, expected_dim as u8, "外部应叠加黑色半透明遮罩");
        assert_eq!(outside.a, 255);
        // 圆角外侧的包围盒角落同样属于形状外部，应被压暗。
        assert_eq!(bitmap.get(10, 10).map(|p| p.r < WHITE.r), Some(true));

        // 高亮沿用当前形状种类与圆角设置。
        editor.set_shape_kind(ShapeKind::Ellipse);
        drag(&mut editor, (10.0, 10.0), (80.0, 60.0));
        assert!(matches!(
            editor.items()[1],
            Annotation::Spotlight {
                kind: ShapeKind::Ellipse,
                ..
            }
        ));

        // 橡皮擦按形状区域命中聚光灯图元（椭圆：中心命中、包围盒角落不命中）。
        let ellipse = &editor.items()[1];
        assert!(
            hit_test(ellipse, PhysicalPoint::new(45, 35)),
            "椭圆聚光灯内部应可命中"
        );
        assert!(
            !hit_test(ellipse, PhysicalPoint::new(12, 12)),
            "椭圆聚光灯包围盒角落不应命中"
        );
        assert!(editor.erase_at(45.0, 35.0), "命中聚光灯后应可删除");
        assert_eq!(editor.items().len(), 1);
    }

    #[test]
    fn multiple_spotlights_form_union_without_covering_earlier_regions() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Highlight);
        drag(&mut editor, (10.0, 10.0), (50.0, 50.0));
        drag(&mut editor, (80.0, 10.0), (120.0, 50.0));
        let mut bitmap = Bitmap::new(140, 80, WHITE);
        let mut engine = TextEngine::new();
        editor.render(&mut bitmap, &mut engine);
        assert_eq!(bitmap.get(30, 30), Some(WHITE), "第一个高亮区域不得被覆盖");
        assert_eq!(bitmap.get(100, 30), Some(WHITE), "第二个高亮区域保持原样");
        let outside = bitmap.get(70, 70).expect("并集外像素");
        let dim_alpha = spotlight_dim_alpha(HIGHLIGHT_DEFAULT_OPACITY) as u32;
        let expected_dim = (WHITE.r as u32 * (255 - dim_alpha) + 127) / 255;
        assert_eq!(outside.r, expected_dim as u8, "并集外只压暗一次");
    }

    #[test]
    fn shift_drag_constrains_shape_and_highlight_to_square() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Shape);
        editor.set_shape_kind(ShapeKind::Rect);
        drag_with_modifier(&mut editor, (10.0, 10.0), (90.0, 40.0), true);
        match &editor.items()[0] {
            Annotation::Shape { rect, .. } => {
                assert_eq!(*rect, PhysicalRect::new(10, 10, 80, 80));
            }
            other => panic!("期望矩形标注，实际 {other:?}"),
        }

        editor.set_shape_kind(ShapeKind::Ellipse);
        drag_with_modifier(&mut editor, (10.0, 10.0), (30.0, 70.0), true);
        match &editor.items()[1] {
            Annotation::Shape {
                kind: ShapeKind::Ellipse,
                rect,
                ..
            } => {
                assert_eq!(*rect, PhysicalRect::new(10, 10, 60, 60));
            }
            other => panic!("期望椭圆标注，实际 {other:?}"),
        }

        editor.set_tool(ToolKind::Highlight);
        drag_with_modifier(&mut editor, (60.0, 60.0), (20.0, 40.0), true);
        match &editor.items()[2] {
            Annotation::Spotlight { rect, .. } => {
                assert_eq!(*rect, PhysicalRect::new(20, 20, 40, 40));
            }
            other => panic!("期望聚光灯高亮标注，实际 {other:?}"),
        }

        // 约束在物理像素坐标下进行：Retina 视图点先换算再取等宽高。
        let mut retina = AnnotationEditor::new(2.0);
        retina.set_tool(ToolKind::Shape);
        drag_with_modifier(&mut retina, (5.0, 5.0), (25.0, 20.0), true);
        match &retina.items()[0] {
            Annotation::Shape { rect, .. } => {
                assert_eq!(*rect, PhysicalRect::new(10, 10, 40, 40));
            }
            other => panic!("期望矩形标注，实际 {other:?}"),
        }
    }

    #[test]
    fn drag_without_shift_keeps_free_dimensions_and_ignores_arrow_constraint() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Shape);
        drag_with_modifier(&mut editor, (10.0, 10.0), (90.0, 40.0), false);
        match &editor.items()[0] {
            Annotation::Shape { rect, .. } => {
                assert_eq!(*rect, PhysicalRect::new(10, 10, 80, 30));
            }
            other => panic!("期望矩形标注，实际 {other:?}"),
        }

        editor.set_tool(ToolKind::Highlight);
        drag_with_modifier(&mut editor, (10.0, 10.0), (90.0, 40.0), false);
        match &editor.items()[1] {
            Annotation::Spotlight { rect, .. } => {
                assert_eq!(*rect, PhysicalRect::new(10, 10, 80, 30));
            }
            other => panic!("期望聚光灯高亮标注，实际 {other:?}"),
        }

        // 箭头不应用正方形约束：端点保持原拖拽点。
        editor.set_tool(ToolKind::Arrow);
        drag_with_modifier(&mut editor, (10.0, 10.0), (90.0, 40.0), true);
        match &editor.items()[2] {
            Annotation::Arrow { start, end, .. } => {
                assert_eq!(*start, PhysicalPoint::new(10, 10));
                assert_eq!(*end, PhysicalPoint::new(90, 40));
            }
            other => panic!("期望箭头标注，实际 {other:?}"),
        }
    }

    #[test]
    fn unsupported_tools_are_ignored_this_batch() {
        for tool in [
            ToolKind::Label,
            ToolKind::Watermark,
            ToolKind::Eraser,
            ToolKind::Polyline,
        ] {
            let mut editor = AnnotationEditor::new(1.0);
            editor.set_tool(tool);
            drag(&mut editor, (4.0, 4.0), (40.0, 40.0));
            assert!(editor.items().is_empty(), "工具 {tool:?} 本批不应产生图元");
            assert!(!editor.undo(), "工具 {tool:?} 不应产生历史");
        }
    }

    #[test]
    fn add_text_rejects_blank_and_commits_one_history_entry() {
        let mut editor = AnnotationEditor::new(1.0);
        assert!(!editor.add_text(10.0, 10.0, String::new()), "空串应被拒绝");
        assert!(
            !editor.add_text(10.0, 10.0, "  \n\t".into()),
            "纯空白应被拒绝"
        );
        assert!(editor.items().is_empty());
        assert!(!editor.undo(), "拒绝提交不应产生历史");

        assert!(editor.add_text(10.0, 12.0, "Hi".into()));
        assert_eq!(editor.items().len(), 1);
        match &editor.items()[0] {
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
                assert_eq!(*pos, PhysicalPoint::new(10, 12));
                assert_eq!(text, "Hi");
                assert_eq!(*color, PALETTE_RED);
                assert_eq!(*font_size, label_pt_to_px(LABEL_DEFAULT_FONT_PT, 1.0));
                assert!(!bold && !italic && !outline);
                assert_eq!(*background, None);
                assert!(!*underline);
            }
            other => panic!("期望文字标注，实际 {other:?}"),
        }
        assert!(editor.undo(), "文字提交应可撤销");
        assert!(editor.items().is_empty());
    }

    #[test]
    fn text_renders_non_background_pixels() {
        let mut editor = AnnotationEditor::new(1.0);
        assert!(editor.add_text(4.0, 4.0, "PureShot".into()));

        let bitmap = render_with(&editor, 160, 40);
        let mut changed = 0;
        for y in 0..40 {
            for x in 0..160 {
                if bitmap.get(x, y) != Some(BACKGROUND) {
                    changed += 1;
                }
            }
        }
        assert!(changed > 0, "文字区域没有出现非背景像素");
    }

    #[test]
    fn text_background_and_underline_render_and_default_stays_unchanged() {
        use pureshot_ui::canvas::TEXT_BACKGROUND_COLOR;

        let font_size = 16u32;
        let pos = PhysicalPoint::new(20, 15);
        let style = TextStyle::UiBody;
        let scale = font_scale(style, font_size as f32);
        let mut metrics = TextEngine::new();
        let width = metrics.measure_width("Hi", style, scale);
        let line_height = metrics.line_height(style, scale).ceil() as i32;
        let pad_x = ((font_size as f32 * 0.18).round() as i32).max(1);
        let pad_y = ((font_size as f32 * 0.10).round() as i32).max(1);
        let underline_offset = ((font_size as f32 * 0.08).round() as i32).max(1);
        let underline_y = pos.y + line_height - underline_offset;
        let text = "Hi".to_string();

        // 默认（None/false）：背景外扩容区保持白底，下划线位置不出现主色条。
        let mut plain = AnnotationEditor::new(1.0);
        plain.items.push(Annotation::Text {
            pos,
            text: text.clone(),
            color: PALETTE_RED,
            font_size,
            bold: false,
            italic: false,
            outline: false,
            background: None,
            underline: false,
        });
        let mut bitmap = Bitmap::new(200, 60, WHITE);
        let mut engine = TextEngine::new();
        plain.render(&mut bitmap, &mut engine);
        assert_eq!(
            bitmap.get(pos.x - pad_x, pos.y - pad_y),
            Some(WHITE),
            "未启用背景时外扩容区应保持底色"
        );
        assert_ne!(
            bitmap.get(pos.x + 1, underline_y),
            Some(PALETTE_RED),
            "未启用下划线时不应出现下划线条"
        );

        // 开启深色半透明背景与下划线：按共享默认底色与文字色绘制。
        let mut styled = AnnotationEditor::new(1.0);
        styled.items.push(Annotation::Text {
            pos,
            text,
            color: PALETTE_RED,
            font_size,
            bold: false,
            italic: false,
            outline: false,
            background: Some(TEXT_BACKGROUND_COLOR),
            underline: true,
        });
        let mut bitmap = Bitmap::new(200, 60, WHITE);
        let mut engine = TextEngine::new();
        styled.render(&mut bitmap, &mut engine);
        // TEXT_BACKGROUND_COLOR (0,0,0,0xCC) 在白色底上 source-over 混合得 51。
        let blended_bg = Rgba::new(51, 51, 51, 255);
        assert_eq!(
            bitmap.get(pos.x - pad_x, pos.y - pad_y),
            Some(blended_bg),
            "背景填充应覆盖文字外扩容区并做半透明混合"
        );
        assert_eq!(
            bitmap.get(pos.x - pad_x - 1, pos.y - pad_y),
            Some(WHITE),
            "背景填充不应超出外扩容区"
        );
        assert_eq!(
            bitmap.get(pos.x + 1, underline_y),
            Some(PALETTE_RED),
            "下划线应使用文字色绘制在行框下方"
        );
        let mut has_text_ink = false;
        for y in pos.y..underline_y {
            for x in pos.x..pos.x + width.ceil() as i32 {
                if let Some(pixel) = bitmap.get(x, y) {
                    if pixel.r > pixel.g {
                        has_text_ink = true;
                    }
                }
            }
        }
        assert!(has_text_ink, "文字正文应绘制在背景之上");
    }

    #[test]
    fn add_step_numbers_increment_and_undo_restores_items() {
        let mut editor = AnnotationEditor::new(1.0);
        assert_eq!(editor.add_step(20.0, 20.0), 1);
        assert_eq!(editor.add_step(60.0, 20.0), 2);
        assert_eq!(editor.items().len(), 2);
        for (index, expected) in [1, 2].into_iter().enumerate() {
            match &editor.items()[index] {
                Annotation::Step {
                    center,
                    number,
                    format,
                    color,
                    size,
                } => {
                    assert_eq!(*number, expected);
                    assert_eq!(*center, PhysicalPoint::new(20 + index as i32 * 40, 20));
                    assert_eq!(*format, StepFormat::Arabic);
                    assert_eq!(*color, PALETTE_RED);
                    assert_eq!(*size, STEP_DEFAULT_SIZE as u32);
                }
                other => panic!("期望序号标注，实际 {other:?}"),
            }
        }

        assert!(editor.undo());
        assert_eq!(editor.items().len(), 1);
        assert!(editor.undo());
        assert!(editor.items().is_empty());
        assert!(!editor.undo(), "历史耗尽后 undo 应返回 false");

        // 撤销后重新点击沿用下一个未使用编号，而不是继续累加。
        assert_eq!(editor.add_step(20.0, 20.0), 1);
    }

    #[test]
    fn undo_redo_restore_text_and_step_and_step_counter() {
        let mut editor = AnnotationEditor::new(1.0);
        assert!(editor.add_text(8.0, 8.0, "A".into()));
        assert_eq!(editor.add_step(40.0, 20.0), 1);
        assert_eq!(editor.items().len(), 2);

        assert!(editor.undo());
        assert!(matches!(editor.items()[0], Annotation::Text { .. }));
        assert!(editor.undo());
        assert!(editor.items().is_empty());

        assert!(editor.redo());
        assert!(matches!(editor.items()[0], Annotation::Text { .. }));
        assert!(editor.redo());
        assert_eq!(editor.items().len(), 2);
        assert_eq!(editor.add_step(80.0, 20.0), 2, "重做后序号计数应恢复");
    }

    #[test]
    fn step_renders_ring_and_main_color() {
        let mut editor = AnnotationEditor::new(1.0);
        assert_eq!(editor.add_step(30.0, 24.0), 1);

        let bitmap = render_with(&editor, 60, 48);
        let mut has_main_color = false;
        let mut has_ring = false;
        for y in 0..48 {
            for x in 0..60 {
                match bitmap.get(x, y) {
                    Some(pixel) if pixel == PALETTE_RED => has_main_color = true,
                    Some(pixel) if pixel == STEP_RING => has_ring = true,
                    _ => {}
                }
            }
        }
        assert!(has_main_color, "序号圆应使用当前主色填充");
        assert!(has_ring, "序号圆外圈应有白色描边");
    }

    #[test]
    fn text_and_step_positions_scale_to_physical_pixels() {
        let mut editor = AnnotationEditor::new(2.0);
        assert!(editor.add_text(5.0, 6.0, "x".into()));
        match &editor.items()[0] {
            Annotation::Text { pos, font_size, .. } => {
                assert_eq!(*pos, PhysicalPoint::new(10, 12));
                assert_eq!(*font_size, label_pt_to_px(LABEL_DEFAULT_FONT_PT, 2.0));
            }
            other => panic!("期望文字标注，实际 {other:?}"),
        }
        assert_eq!(editor.add_step(10.0, 10.0), 1);
        match &editor.items()[1] {
            Annotation::Step { center, size, .. } => {
                assert_eq!(*center, PhysicalPoint::new(20, 20));
                assert_eq!(*size, (STEP_DEFAULT_SIZE * 2.0) as u32);
            }
            other => panic!("期望序号标注，实际 {other:?}"),
        }
    }

    #[test]
    fn switching_tools_keeps_drag_behavior_unchanged() {
        let mut editor = AnnotationEditor::new(1.0);
        // 文字与序号是点击工具，拖拽不产生图元。
        editor.set_tool(ToolKind::Text);
        drag(&mut editor, (4.0, 4.0), (40.0, 40.0));
        assert!(editor.items().is_empty(), "文字工具不接受拖拽");
        editor.set_tool(ToolKind::Step);
        drag(&mut editor, (4.0, 4.0), (40.0, 40.0));
        assert!(editor.items().is_empty(), "序号工具不接受拖拽");

        // 切回形状工具后拖拽仍按当前形状产出图元。
        editor.set_tool(ToolKind::Shape);
        editor.set_shape_kind(ShapeKind::Ellipse);
        drag(&mut editor, (10.0, 10.0), (50.0, 40.0));
        assert!(matches!(
            editor.items()[0],
            Annotation::Shape {
                kind: ShapeKind::Ellipse,
                ..
            }
        ));
    }

    #[test]
    fn thickness_setting_applies_to_new_shapes_in_base_pixels() {
        let mut editor = AnnotationEditor::new(2.0);
        assert_eq!(editor.thickness(), BASE_THICKNESS, "默认线宽为 6 基础像素");
        editor.set_thickness(12.0);
        assert_eq!(editor.thickness(), 12.0);

        editor.set_tool(ToolKind::Shape);
        drag(&mut editor, (5.0, 5.0), (30.0, 25.0));
        match &editor.items()[0] {
            Annotation::Shape { thickness, .. } => {
                assert_eq!(*thickness, 24.0, "线宽应按 Retina scale 放大到物理像素");
            }
            other => panic!("期望矩形标注，实际 {other:?}"),
        }

        // 越界截断到 1..=40，非有限值忽略。
        editor.set_thickness(99.0);
        assert_eq!(editor.thickness(), 40.0);
        editor.set_thickness(0.0);
        assert_eq!(editor.thickness(), 1.0);
        editor.set_thickness(f32::NAN);
        assert_eq!(editor.thickness(), 1.0);
    }

    #[test]
    fn dash_line_style_writes_into_annotations_and_leaves_gaps() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_line_style(LineStyle::Dash);

        editor.set_tool(ToolKind::Shape);
        drag(&mut editor, (10.0, 10.0), (110.0, 60.0));
        match &editor.items()[0] {
            Annotation::Shape { line_style, .. } => assert_eq!(*line_style, LineStyle::Dash),
            other => panic!("期望矩形标注，实际 {other:?}"),
        }

        editor.set_tool(ToolKind::Line);
        drag(&mut editor, (10.0, 90.0), (110.0, 90.0));
        match &editor.items()[1] {
            Annotation::Polyline { line_style, .. } => assert_eq!(*line_style, LineStyle::Dash),
            other => panic!("期望直线标注，实际 {other:?}"),
        }

        // 矩形顶边（y = 10）在虚线空隙处应保持背景色。
        let bitmap = render_with(&editor, 130, 110);
        let gaps = (20..100)
            .filter(|x| bitmap.get(*x, 10) == Some(BACKGROUND))
            .count();
        assert!(gaps > 0, "虚线描边应出现空隙：gaps={gaps}");
    }

    #[test]
    fn filled_setting_fills_rect_interior() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Shape);
        editor.set_filled(true);
        drag(&mut editor, (10.0, 10.0), (60.0, 50.0));
        assert!(editor.filled());
        match &editor.items()[0] {
            Annotation::Shape { filled, .. } => assert!(*filled),
            other => panic!("期望矩形标注，实际 {other:?}"),
        }

        let bitmap = render_with(&editor, 80, 70);
        assert_eq!(bitmap.get(35, 30), Some(PALETTE_RED), "填充后内部应有颜色");
        assert_eq!(bitmap.get(9, 9), Some(BACKGROUND), "外角不应着色");
    }

    #[test]
    fn corner_radius_rounds_rect_corners_and_scales() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_corner_radius(15.0);
        assert_eq!(editor.corner_radius(), 15.0);
        editor.set_tool(ToolKind::Shape);
        drag(&mut editor, (10.0, 10.0), (90.0, 70.0));
        match &editor.items()[0] {
            Annotation::Shape { corner_radius, .. } => assert_eq!(*corner_radius, 15.0),
            other => panic!("期望矩形标注，实际 {other:?}"),
        }

        let bitmap = render_with(&editor, 110, 90);
        assert_eq!(
            bitmap.get(10, 10),
            Some(BACKGROUND),
            "圆角处原矩形角点应被裁掉"
        );
        assert_ne!(bitmap.get(50, 10), Some(BACKGROUND), "顶边中部仍应有描边");
        assert_eq!(bitmap.get(50, 40), Some(BACKGROUND), "空心矩形内部保持透明");

        let mut retina = AnnotationEditor::new(2.0);
        retina.set_corner_radius(8.0);
        retina.set_tool(ToolKind::Shape);
        drag(&mut retina, (10.0, 10.0), (60.0, 40.0));
        match &retina.items()[0] {
            Annotation::Shape { corner_radius, .. } => {
                assert_eq!(*corner_radius, 16.0, "圆角半径应按 scale 放大");
            }
            other => panic!("期望矩形标注，实际 {other:?}"),
        }
    }

    #[test]
    fn arrow_style_and_color_settings_flow_into_annotation() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_arrow_style(ArrowStyle::OpenSingle);
        assert_eq!(editor.arrow_style(), ArrowStyle::OpenSingle);
        editor.set_color(COLOR_PALETTE[3]);
        assert_eq!(editor.color(), COLOR_PALETTE[3]);

        editor.set_tool(ToolKind::Arrow);
        drag(&mut editor, (10.0, 20.0), (60.0, 20.0));
        match &editor.items()[0] {
            Annotation::Arrow { style, color, .. } => {
                assert_eq!(*style, ArrowStyle::OpenSingle);
                assert_eq!(*color, COLOR_PALETTE[3]);
            }
            other => panic!("期望箭头标注，实际 {other:?}"),
        }
    }

    #[test]
    fn erase_at_removes_topmost_item_and_undo_restores_it() {
        let mut editor = AnnotationEditor::new(1.0);
        editor.set_tool(ToolKind::Shape);
        drag(&mut editor, (10.0, 10.0), (60.0, 40.0)); // 底层矩形
        drag(&mut editor, (30.0, 20.0), (80.0, 50.0)); // 顶层重叠矩形
        assert_eq!(editor.items().len(), 2);

        assert!(
            editor.erase_at(40.0, 30.0),
            "点击重叠区域应命中并删除最上层标注"
        );
        assert_eq!(editor.items().len(), 1);
        match &editor.items()[0] {
            Annotation::Shape { rect, .. } => {
                assert_eq!(*rect, PhysicalRect::new(10, 10, 50, 30), "应保留底层矩形");
            }
            other => panic!("期望矩形标注，实际 {other:?}"),
        }

        assert!(editor.undo(), "删除应可撤销");
        assert_eq!(editor.items().len(), 2);
        assert!(editor.redo(), "删除应可重做");
        assert_eq!(editor.items().len(), 1);
    }

    #[test]
    fn erase_at_returns_false_when_nothing_hit() {
        let mut editor = AnnotationEditor::new(1.0);
        assert!(!editor.erase_at(10.0, 10.0), "空编辑器不应命中");

        editor.set_tool(ToolKind::Shape);
        drag(&mut editor, (10.0, 10.0), (40.0, 30.0));
        assert!(!editor.erase_at(100.0, 100.0), "空白处不应命中");
        assert_eq!(editor.items().len(), 1);
        assert!(!editor.erase_at(f64::NAN, 10.0), "非有限坐标不应命中");
        assert_eq!(editor.items().len(), 1);

        assert!(editor.undo(), "未命中的擦除不应压入历史");
        assert!(editor.items().is_empty(), "撤销应回退到绘制前");
    }
}
