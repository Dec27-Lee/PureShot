//! 标注随图像旋转、翻转、平移的坐标变换纯函数。
//!
//! 变换口径与 [`pureshot_core::transform`] 的像素变换严格一致（连续坐标映射）：
//! - 顺时针 90°：`(x, y) -> (H - y, x)`，矩形 `(x, y, w, h) -> (H - y - h, x, h, w)`；
//! - 逆时针 90°：`(x, y) -> (y, W - x)`，矩形 `(x, y, w, h) -> (y, W - x - w, h, w)`；
//! - 水平翻转：`(x, y) -> (W - x, y)`，矩形 `(x, y, w, h) -> (W - x - w, y, w, h)`；
//! - 垂直翻转：`(x, y) -> (x, H - y)`，矩形 `(x, y, w, h) -> (x, H - y - h, w, h)`；
//! - 平移：点与矩形整体加 `(dx, dy)`。
//!
//! 其中 `W`/`H` 为变换**前**的源图像宽高。文字、序号、标签、线宽、字号、颜色等非坐标属性保持不变；
//! 水印（`Watermark`）的 `offset_x`/`offset_y` 是相对帧原点的平铺相位，不随几何变换调整，
//! 避免整幅水印位置突变。

use pureshot_core::{PhysicalPoint, PhysicalRect};

use super::Annotation;

#[derive(Debug, Clone, Copy)]
enum AxisTransform {
    RotateCw { height: u32 },
    RotateCcw { width: u32 },
    FlipH { width: u32 },
    FlipV { height: u32 },
    Translate { dx: i32, dy: i32 },
}

fn to_i32(v: i64) -> i32 {
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

impl AxisTransform {
    fn point(self, p: PhysicalPoint) -> PhysicalPoint {
        let (x, y) = (p.x as i64, p.y as i64);
        match self {
            Self::RotateCw { height } => PhysicalPoint::new(to_i32(height as i64 - y), to_i32(x)),
            Self::RotateCcw { width } => PhysicalPoint::new(to_i32(y), to_i32(width as i64 - x)),
            Self::FlipH { width } => PhysicalPoint::new(to_i32(width as i64 - x), p.y),
            Self::FlipV { height } => PhysicalPoint::new(p.x, to_i32(height as i64 - y)),
            Self::Translate { dx, dy } => {
                PhysicalPoint::new(to_i32(x + dx as i64), to_i32(y + dy as i64))
            }
        }
    }

    fn opt_point(self, p: Option<PhysicalPoint>) -> Option<PhysicalPoint> {
        p.map(|p| self.point(p))
    }

    fn rect(self, r: PhysicalRect) -> PhysicalRect {
        let (x, y) = (r.x as i64, r.y as i64);
        let (w, h) = (r.width as i64, r.height as i64);
        match self {
            Self::RotateCw { height } => {
                PhysicalRect::new(to_i32(height as i64 - y - h), to_i32(x), r.height, r.width)
            }
            Self::RotateCcw { width } => {
                PhysicalRect::new(to_i32(y), to_i32(width as i64 - x - w), r.height, r.width)
            }
            Self::FlipH { width } => {
                PhysicalRect::new(to_i32(width as i64 - x - w), r.y, r.width, r.height)
            }
            Self::FlipV { height } => {
                PhysicalRect::new(r.x, to_i32(height as i64 - y - h), r.width, r.height)
            }
            Self::Translate { dx, dy } => PhysicalRect::new(
                to_i32(x + dx as i64),
                to_i32(y + dy as i64),
                r.width,
                r.height,
            ),
        }
    }
}

// 显式允许通配分支：当前全变体已穷尽，保留 `_ => {}` 以便后续新增非几何标注变体（如像素还原）时
// 默认不做坐标变换、无需依赖编译错误逐个补分支。
#[allow(unreachable_patterns)]
fn apply(annotations: &mut [Annotation], t: AxisTransform) {
    for item in annotations.iter_mut() {
        match item {
            Annotation::Shape { rect, .. } => *rect = t.rect(*rect),
            Annotation::Spotlight { rect, .. } => *rect = t.rect(*rect),
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                *start = t.point(*start);
                *end = t.point(*end);
                *control = t.opt_point(*control);
            }
            Annotation::Polyline {
                points, controls, ..
            } => {
                for p in points.iter_mut() {
                    *p = t.point(*p);
                }
                for c in controls.iter_mut() {
                    *c = t.opt_point(*c);
                }
            }
            Annotation::Pen { points, .. } => {
                for p in points.iter_mut() {
                    *p = t.point(*p);
                }
            }
            Annotation::Text { pos, .. } => *pos = t.point(*pos),
            Annotation::Label { dot, .. } => *dot = t.point(*dot),
            Annotation::Step { center, .. } => *center = t.point(*center),
            Annotation::Mosaic { rect, points, .. } => {
                *rect = t.rect(*rect);
                for p in points.iter_mut() {
                    *p = t.point(*p);
                }
            }
            Annotation::Restore { rect, points, .. } => {
                *rect = t.rect(*rect);
                for p in points.iter_mut() {
                    *p = t.point(*p);
                }
            }
            // 水印平铺相位以帧原点为基准：旋转/翻转/扩展均保持 offset 与文字方向不变。
            Annotation::Watermark { .. } => {}
            _ => {}
        }
    }
}

/// 图像顺时针旋转 90° 后同步变换全部标注；`width`/`height` 为旋转前源图尺寸。
pub fn rotate_annotations_90_cw(annotations: &mut [Annotation], width: u32, height: u32) {
    let _ = width;
    apply(annotations, AxisTransform::RotateCw { height });
}

/// 图像逆时针旋转 90° 后同步变换全部标注；`width`/`height` 为旋转前源图尺寸。
pub fn rotate_annotations_90_ccw(annotations: &mut [Annotation], width: u32, height: u32) {
    let _ = height;
    apply(annotations, AxisTransform::RotateCcw { width });
}

/// 图像水平翻转（左右镜像）后同步变换全部标注；`width` 为翻转前源图宽度。
pub fn flip_annotations_horizontal(annotations: &mut [Annotation], width: u32) {
    apply(annotations, AxisTransform::FlipH { width });
}

/// 图像垂直翻转（上下镜像）后同步变换全部标注；`height` 为翻转前源图高度。
pub fn flip_annotations_vertical(annotations: &mut [Annotation], height: u32) {
    apply(annotations, AxisTransform::FlipV { height });
}

/// 标注整体平移 `(dx, dy)`（用于向左/向上扩展画布时保持原标注与像素对齐）。
pub fn translate_annotations(annotations: &mut [Annotation], dx: i32, dy: i32) {
    apply(annotations, AxisTransform::Translate { dx, dy });
}

#[cfg(test)]
mod tests {
    use pureshot_core::Rgba;

    use super::super::{ArrowStyle, LineStyle, MosaicEffect, ShapeKind, StepFormat, StrokeMode};
    use super::*;

    fn pt(x: i32, y: i32) -> PhysicalPoint {
        PhysicalPoint::new(x, y)
    }

    fn rect(x: i32, y: i32, w: u32, h: u32) -> PhysicalRect {
        PhysicalRect::new(x, y, w, h)
    }

    fn sample_annotations() -> Vec<Annotation> {
        vec![
            Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: rect(10, 20, 30, 40),
                color: Rgba::new(0xFF, 0x00, 0x00, 0xFF),
                thickness: 3.0,
                line_style: LineStyle::Dash,
                filled: true,
                corner_radius: 4.0,
            },
            Annotation::Spotlight {
                kind: ShapeKind::Ellipse,
                rect: rect(5, 6, 10, 20),
                corner_radius: 2.0,
                opacity: 60,
            },
            Annotation::Arrow {
                start: pt(1, 2),
                end: pt(3, 4),
                control: Some(pt(5, 6)),
                color: Rgba::new(0x00, 0xFF, 0x00, 0xFF),
                thickness: 2.5,
                style: ArrowStyle::Tapered,
            },
            Annotation::Arrow {
                start: pt(1, 2),
                end: pt(3, 4),
                control: None,
                color: Rgba::new(0x00, 0x00, 0xFF, 0xFF),
                thickness: 2.0,
                style: ArrowStyle::OpenSingle,
            },
            Annotation::Polyline {
                points: vec![pt(0, 0), pt(10, 20), pt(30, 40)],
                controls: vec![None, Some(pt(15, 25))],
                color: Rgba::new(0x11, 0x22, 0x33, 0xFF),
                thickness: 1.5,
                line_style: LineStyle::Solid,
            },
            Annotation::Pen {
                points: vec![pt(7, 9), pt(11, 13)],
                color: Rgba::new(0x44, 0x55, 0x66, 0xFF),
                thickness: 4.0,
                line_style: LineStyle::Dot,
            },
            Annotation::Text {
                pos: pt(7, 8),
                text: "hello".to_string(),
                color: Rgba::new(0xAA, 0xBB, 0xCC, 0xFF),
                font_size: 18,
                bold: true,
                italic: false,
                outline: true,
                background: Some(Rgba::new(0, 0, 0, 128)),
                underline: true,
            },
            Annotation::Label {
                dot: pt(9, 10),
                text: "标签".to_string(),
                color: Rgba::new(0x10, 0x20, 0x30, 0xFF),
                box_color: Rgba::new(0x40, 0x50, 0x60, 0xFF),
                font_px: 14,
            },
            Annotation::Step {
                center: pt(11, 12),
                number: 3,
                format: StepFormat::Roman,
                color: Rgba::new(0x70, 0x80, 0x90, 0xFF),
                size: 24,
            },
            Annotation::Mosaic {
                mode: StrokeMode::Brush,
                rect: rect(1, 2, 10, 20),
                points: vec![pt(3, 4), pt(5, 6)],
                brush_radius: 12.0,
                effect: MosaicEffect::Blur,
                strength: 8,
            },
            Annotation::Watermark {
                text: "CONFIDENTIAL".to_string(),
                color: Rgba::new(0x99, 0x99, 0x99, 0x80),
                font_size: 20,
                opacity: 30,
                angle_deg: 30,
                spacing: 120,
                offset_x: 7,
                offset_y: 9,
            },
        ]
    }

    // 顺时针旋转 90° 的期望结果（源图 200x100）。
    fn expected_cw() -> Vec<Annotation> {
        vec![
            Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: rect(40, 10, 40, 30),
                color: Rgba::new(0xFF, 0x00, 0x00, 0xFF),
                thickness: 3.0,
                line_style: LineStyle::Dash,
                filled: true,
                corner_radius: 4.0,
            },
            Annotation::Spotlight {
                kind: ShapeKind::Ellipse,
                rect: rect(74, 5, 20, 10),
                corner_radius: 2.0,
                opacity: 60,
            },
            Annotation::Arrow {
                start: pt(98, 1),
                end: pt(96, 3),
                control: Some(pt(94, 5)),
                color: Rgba::new(0x00, 0xFF, 0x00, 0xFF),
                thickness: 2.5,
                style: ArrowStyle::Tapered,
            },
            Annotation::Arrow {
                start: pt(98, 1),
                end: pt(96, 3),
                control: None,
                color: Rgba::new(0x00, 0x00, 0xFF, 0xFF),
                thickness: 2.0,
                style: ArrowStyle::OpenSingle,
            },
            Annotation::Polyline {
                points: vec![pt(100, 0), pt(80, 10), pt(60, 30)],
                controls: vec![None, Some(pt(75, 15))],
                color: Rgba::new(0x11, 0x22, 0x33, 0xFF),
                thickness: 1.5,
                line_style: LineStyle::Solid,
            },
            Annotation::Pen {
                points: vec![pt(91, 7), pt(87, 11)],
                color: Rgba::new(0x44, 0x55, 0x66, 0xFF),
                thickness: 4.0,
                line_style: LineStyle::Dot,
            },
            Annotation::Text {
                pos: pt(92, 7),
                text: "hello".to_string(),
                color: Rgba::new(0xAA, 0xBB, 0xCC, 0xFF),
                font_size: 18,
                bold: true,
                italic: false,
                outline: true,
                background: Some(Rgba::new(0, 0, 0, 128)),
                underline: true,
            },
            Annotation::Label {
                dot: pt(90, 9),
                text: "标签".to_string(),
                color: Rgba::new(0x10, 0x20, 0x30, 0xFF),
                box_color: Rgba::new(0x40, 0x50, 0x60, 0xFF),
                font_px: 14,
            },
            Annotation::Step {
                center: pt(88, 11),
                number: 3,
                format: StepFormat::Roman,
                color: Rgba::new(0x70, 0x80, 0x90, 0xFF),
                size: 24,
            },
            Annotation::Mosaic {
                mode: StrokeMode::Brush,
                rect: rect(78, 1, 20, 10),
                points: vec![pt(96, 3), pt(94, 5)],
                brush_radius: 12.0,
                effect: MosaicEffect::Blur,
                strength: 8,
            },
            Annotation::Watermark {
                text: "CONFIDENTIAL".to_string(),
                color: Rgba::new(0x99, 0x99, 0x99, 0x80),
                font_size: 20,
                opacity: 30,
                angle_deg: 30,
                spacing: 120,
                offset_x: 7,
                offset_y: 9,
            },
        ]
    }

    #[test]
    fn rotate_cw_transforms_all_geometry_and_keeps_watermark() {
        let mut items = sample_annotations();
        rotate_annotations_90_cw(&mut items, 200, 100);
        assert_eq!(items, expected_cw());
    }

    #[test]
    fn rotate_cw_then_ccw_restores_original() {
        let original = sample_annotations();
        let mut items = original.clone();
        rotate_annotations_90_cw(&mut items, 200, 100);
        // 旋转后图像尺寸变为 100x200
        rotate_annotations_90_ccw(&mut items, 100, 200);
        assert_eq!(items, original);
    }

    #[test]
    fn rotate_ccw_explicit_coordinates() {
        let mut items = vec![
            Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: rect(10, 20, 30, 40),
                color: Rgba::new(0xFF, 0x00, 0x00, 0xFF),
                thickness: 3.0,
                line_style: LineStyle::Dash,
                filled: true,
                corner_radius: 4.0,
            },
            Annotation::Arrow {
                start: pt(1, 2),
                end: pt(3, 4),
                control: None,
                color: Rgba::new(0x00, 0x00, 0xFF, 0xFF),
                thickness: 2.0,
                style: ArrowStyle::OpenSingle,
            },
            Annotation::Mosaic {
                mode: StrokeMode::Rect,
                rect: rect(1, 2, 10, 20),
                points: vec![],
                brush_radius: 12.0,
                effect: MosaicEffect::Pixelate,
                strength: 8,
            },
        ];
        rotate_annotations_90_ccw(&mut items, 200, 100);
        // old(x,y) -> (y, W - x)；矩形 (x,y,w,h) -> (y, W - x - w, h, w)
        match &items[0] {
            Annotation::Shape { rect: r, .. } => assert_eq!(*r, rect(20, 160, 40, 30)),
            _ => panic!("shape expected"),
        }
        match &items[1] {
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                assert_eq!(*start, pt(2, 199));
                assert_eq!(*end, pt(4, 197));
                assert_eq!(*control, None);
            }
            _ => panic!("arrow expected"),
        }
        match &items[2] {
            Annotation::Mosaic {
                rect: r, points, ..
            } => {
                assert_eq!(*r, rect(2, 189, 20, 10));
                assert!(points.is_empty());
            }
            _ => panic!("mosaic expected"),
        }
    }

    #[test]
    fn flip_horizontal_transforms_and_round_trips() {
        let original = sample_annotations();
        let mut items = original.clone();
        flip_annotations_horizontal(&mut items, 200);
        // old(x, y) -> (200 - x, y)；矩形 (x, y, w, h) -> (200 - x - w, y, w, h)
        match &items[0] {
            Annotation::Shape { rect: r, .. } => assert_eq!(*r, rect(160, 20, 30, 40)),
            _ => panic!("shape expected"),
        }
        match &items[1] {
            Annotation::Spotlight { rect: r, .. } => assert_eq!(*r, rect(185, 6, 10, 20)),
            _ => panic!("spotlight expected"),
        }
        match &items[2] {
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                assert_eq!(*start, pt(199, 2));
                assert_eq!(*end, pt(197, 4));
                assert_eq!(*control, Some(pt(195, 6)));
            }
            _ => panic!("arrow expected"),
        }
        match &items[9] {
            Annotation::Mosaic {
                rect: r, points, ..
            } => {
                assert_eq!(*r, rect(189, 2, 10, 20));
                assert_eq!(points, &vec![pt(197, 4), pt(195, 6)]);
            }
            _ => panic!("mosaic expected"),
        }
        // 水印保持不变
        assert_eq!(items[10], original[10]);
        // 再翻转一次还原
        flip_annotations_horizontal(&mut items, 200);
        assert_eq!(items, original);
    }

    #[test]
    fn flip_vertical_transforms_and_round_trips() {
        let original = sample_annotations();
        let mut items = original.clone();
        flip_annotations_vertical(&mut items, 100);
        // old(x, y) -> (x, 100 - y)；矩形 (x, y, w, h) -> (x, 100 - y - h, w, h)
        match &items[0] {
            Annotation::Shape { rect: r, .. } => assert_eq!(*r, rect(10, 40, 30, 40)),
            _ => panic!("shape expected"),
        }
        match &items[1] {
            Annotation::Spotlight { rect: r, .. } => assert_eq!(*r, rect(5, 74, 10, 20)),
            _ => panic!("spotlight expected"),
        }
        match &items[2] {
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                assert_eq!(*start, pt(1, 98));
                assert_eq!(*end, pt(3, 96));
                assert_eq!(*control, Some(pt(5, 94)));
            }
            _ => panic!("arrow expected"),
        }
        match &items[6] {
            Annotation::Text { pos, .. } => assert_eq!(*pos, pt(7, 92)),
            _ => panic!("text expected"),
        }
        match &items[7] {
            Annotation::Label { dot, .. } => assert_eq!(*dot, pt(9, 90)),
            _ => panic!("label expected"),
        }
        match &items[8] {
            Annotation::Step { center, .. } => assert_eq!(*center, pt(11, 88)),
            _ => panic!("step expected"),
        }
        match &items[9] {
            Annotation::Mosaic {
                rect: r, points, ..
            } => {
                assert_eq!(*r, rect(1, 78, 10, 20));
                assert_eq!(points, &vec![pt(3, 96), pt(5, 94)]);
            }
            _ => panic!("mosaic expected"),
        }
        assert_eq!(items[10], original[10]);
        flip_annotations_vertical(&mut items, 100);
        assert_eq!(items, original);
    }

    #[test]
    fn translate_annotations_shifts_geometry_only() {
        let original = sample_annotations();
        let mut items = original.clone();
        translate_annotations(&mut items, 5, -3);
        match &items[0] {
            Annotation::Shape { rect: r, .. } => assert_eq!(*r, rect(15, 17, 30, 40)),
            _ => panic!("shape expected"),
        }
        match &items[2] {
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                assert_eq!(*start, pt(6, -1));
                assert_eq!(*end, pt(8, 1));
                assert_eq!(*control, Some(pt(10, 3)));
            }
            _ => panic!("arrow expected"),
        }
        match &items[4] {
            Annotation::Polyline {
                points, controls, ..
            } => {
                assert_eq!(points, &vec![pt(5, -3), pt(15, 17), pt(35, 37)]);
                assert_eq!(controls, &vec![None, Some(pt(20, 22))]);
            }
            _ => panic!("polyline expected"),
        }
        match &items[9] {
            Annotation::Mosaic {
                rect: r, points, ..
            } => {
                assert_eq!(*r, rect(6, -1, 10, 20));
                assert_eq!(points, &vec![pt(8, 1), pt(10, 3)]);
            }
            _ => panic!("mosaic expected"),
        }
        // 水印偏移不随标注平移
        assert_eq!(items[10], original[10]);
        translate_annotations(&mut items, -5, 3);
        assert_eq!(items, original);
    }

    #[test]
    fn transform_preserves_non_geometry_fields() {
        let original = sample_annotations();
        let mut items = original.clone();
        rotate_annotations_90_cw(&mut items, 200, 100);
        // Shape 的样式字段保持原值
        match (&original[0], &items[0]) {
            (
                Annotation::Shape {
                    kind: k0,
                    color: c0,
                    thickness: t0,
                    line_style: l0,
                    filled: f0,
                    corner_radius: r0,
                    ..
                },
                Annotation::Shape {
                    kind: k1,
                    color: c1,
                    thickness: t1,
                    line_style: l1,
                    filled: f1,
                    corner_radius: r1,
                    ..
                },
            ) => {
                assert_eq!((k0, c0, t0, l0, f0, r0), (k1, c1, t1, l1, f1, r1));
            }
            _ => panic!("shape expected"),
        }
        // Text 内容与样式保持
        match (&original[6], &items[6]) {
            (
                Annotation::Text {
                    text: t0,
                    color: c0,
                    font_size: s0,
                    bold: b0,
                    italic: i0,
                    outline: o0,
                    background: bg0,
                    underline: u0,
                    ..
                },
                Annotation::Text {
                    text: t1,
                    color: c1,
                    font_size: s1,
                    bold: b1,
                    italic: i1,
                    outline: o1,
                    background: bg1,
                    underline: u1,
                    ..
                },
            ) => {
                assert_eq!(
                    (t0, c0, s0, b0, i0, o0, bg0, u0),
                    (t1, c1, s1, b1, i1, o1, bg1, u1)
                );
            }
            _ => panic!("text expected"),
        }
        // Mosaic 半径/效果/强度保持
        match (&original[9], &items[9]) {
            (
                Annotation::Mosaic {
                    brush_radius: br0,
                    effect: e0,
                    strength: st0,
                    mode: m0,
                    ..
                },
                Annotation::Mosaic {
                    brush_radius: br1,
                    effect: e1,
                    strength: st1,
                    mode: m1,
                    ..
                },
            ) => {
                assert_eq!((br0, e0, st0, m0), (br1, e1, st1, m1));
            }
            _ => panic!("mosaic expected"),
        }
    }

    #[test]
    fn restore_annotation_transforms_rect_and_points_like_mosaic() {
        let make = || {
            vec![Annotation::Restore {
                mode: StrokeMode::Brush,
                rect: rect(10, 20, 30, 40),
                points: vec![pt(5, 6), pt(7, 8)],
                brush_radius: 12.0,
            }]
        };
        let mut items = make();
        rotate_annotations_90_cw(&mut items, 200, 100);
        match &items[0] {
            Annotation::Restore {
                rect: r,
                points,
                brush_radius,
                ..
            } => {
                assert_eq!(*r, rect(40, 10, 40, 30));
                assert_eq!(points, &vec![pt(94, 5), pt(92, 7)]);
                assert_eq!(*brush_radius, 12.0);
            }
            _ => panic!("restore expected"),
        }
        let mut items = make();
        flip_annotations_horizontal(&mut items, 200);
        match &items[0] {
            Annotation::Restore {
                rect: r, points, ..
            } => {
                assert_eq!(*r, rect(160, 20, 30, 40));
                assert_eq!(points, &vec![pt(195, 6), pt(193, 8)]);
            }
            _ => panic!("restore expected"),
        }
        let mut items = make();
        translate_annotations(&mut items, -5, 3);
        match &items[0] {
            Annotation::Restore {
                rect: r, points, ..
            } => {
                assert_eq!(*r, rect(5, 23, 30, 40));
                assert_eq!(points, &vec![pt(0, 9), pt(2, 11)]);
            }
            _ => panic!("restore expected"),
        }
    }
}
