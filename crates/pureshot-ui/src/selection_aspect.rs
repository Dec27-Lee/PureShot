//! 选区宽高比约束（纯几何，平台无关）。
//!
//! 创建选区与 8 手柄缩放共用 [`constrain_to_ratio`]：以拖动起点（或手柄对角）为固定
//! 锚点，按拖拽主导方向修正短边；超过边界时以锚点为固定角向内等比收缩。

use pureshot_core::{PhysicalPoint, PhysicalRect};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AspectRatio {
    #[default]
    Free,
    Square,
    R4x3,
    R3x2,
    R16x9,
    R16x10,
    R3x4,
    R2x3,
    R9x16,
    R10x16,
}

impl AspectRatio {
    pub const ALL: [Self; 10] = [
        Self::Free,
        Self::Square,
        Self::R4x3,
        Self::R3x2,
        Self::R16x9,
        Self::R16x10,
        Self::R3x4,
        Self::R2x3,
        Self::R9x16,
        Self::R10x16,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Square => "1:1",
            Self::R4x3 => "4:3",
            Self::R3x2 => "3:2",
            Self::R16x9 => "16:9",
            Self::R16x10 => "16:10",
            Self::R3x4 => "3:4",
            Self::R2x3 => "2:3",
            Self::R9x16 => "9:16",
            Self::R10x16 => "10:16",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Free => "自由",
            Self::Square => "1:1",
            Self::R4x3 => "4:3",
            Self::R3x2 => "3:2",
            Self::R16x9 => "16:9",
            Self::R16x10 => "16:10",
            Self::R3x4 => "3:4",
            Self::R2x3 => "2:3",
            Self::R9x16 => "9:16",
            Self::R10x16 => "10:16",
        }
    }

    pub fn from_key(key: &str) -> Self {
        let trimmed = key.trim();
        Self::ALL
            .iter()
            .copied()
            .find(|item| item.key().eq_ignore_ascii_case(trimmed))
            .unwrap_or(Self::Free)
    }

    pub fn ratio(self) -> Option<f32> {
        match self {
            Self::Free => None,
            Self::Square => Some(1.0),
            Self::R4x3 => Some(4.0 / 3.0),
            Self::R3x2 => Some(3.0 / 2.0),
            Self::R16x9 => Some(16.0 / 9.0),
            Self::R16x10 => Some(16.0 / 10.0),
            Self::R3x4 => Some(3.0 / 4.0),
            Self::R2x3 => Some(2.0 / 3.0),
            Self::R9x16 => Some(9.0 / 16.0),
            Self::R10x16 => Some(10.0 / 16.0),
        }
    }
}

/// 以 `anchor` 为固定对角，按 `ratio`（宽/高）修正拖拽矩形，结果始终落在 `bounds` 内。
///
/// - `ratio` 为 `None` 或非正/非有限值时，返回 `anchor`–`target` 归一化矩形与 `bounds` 的交集。
/// - 指定比例时保留拖拽的主导轴，按比例修正另一轴（短边）。
/// - 结果超出 `bounds` 时以 `anchor` 为固定角向内等比收缩到最大内接矩形，而不是简单求交破坏比例。
/// - 最小 1×1 像素；锚点紧贴边界且向外拖拽时收缩为 1px 并夹回 `bounds` 内。
pub fn constrain_to_ratio(
    anchor: PhysicalPoint,
    target: PhysicalPoint,
    ratio: Option<f32>,
    bounds: PhysicalRect,
) -> PhysicalRect {
    let Some(ratio) = ratio.filter(|r| r.is_finite() && *r > 0.0) else {
        return PhysicalRect::from_points(anchor, target)
            .intersect(&bounds)
            .unwrap_or_default();
    };
    if bounds.is_empty() {
        return PhysicalRect::default();
    }

    // 实际交互中锚点来自光标，始终位于 bounds 内；兜底把越界锚点夹到闭合边界。
    let anchor = PhysicalPoint::new(
        anchor.x.clamp(bounds.x, bounds.right()),
        anchor.y.clamp(bounds.y, bounds.bottom()),
    );

    let dx_i = (target.x as i64 - anchor.x as i64).abs();
    let dy_i = (target.y as i64 - anchor.y as i64).abs();
    let sign_x = if target.x < anchor.x { -1i64 } else { 1 };
    let sign_y = if target.y < anchor.y { -1i64 } else { 1 };

    // 至少 1px 的拖拽幅度，避免零拖拽或极小拖拽时产生零尺寸。
    let dx = dx_i.max(1) as f32;
    let dy = dy_i.max(1) as f32;
    let horizontal_dominant = dx / dy > ratio;

    // 理想比例矩形：保留主导轴，按比例推导短边。
    let (raw_w, raw_h) = if horizontal_dominant {
        (dx, dx / ratio)
    } else {
        (dy * ratio, dy)
    };

    let avail_w = (if sign_x > 0 {
        bounds.right() as i64 - anchor.x as i64
    } else {
        anchor.x as i64 - bounds.x as i64
    })
    .clamp(1, bounds.width as i64);
    let avail_h = (if sign_y > 0 {
        bounds.bottom() as i64 - anchor.y as i64
    } else {
        anchor.y as i64 - bounds.y as i64
    })
    .clamp(1, bounds.height as i64);

    let scale_w = avail_w as f32 / raw_w;
    let scale_h = avail_h as f32 / raw_h;
    let scale = scale_w.min(scale_h).min(1.0);
    let fit_w = raw_w * scale;
    let fit_h = raw_h * scale;

    // 未受边界约束时锚定拖拽主导轴；受约束时锚定先触边的一轴，向内等比收缩。
    let anchor_width = if scale < 1.0 {
        scale_w <= scale_h
    } else {
        horizontal_dominant
    };
    let (width, height) = if anchor_width {
        let width = (fit_w.round() as i64).clamp(1, avail_w);
        let height = ((width as f32 / ratio).round() as i64).clamp(1, avail_h);
        (width, height)
    } else {
        let height = (fit_h.round() as i64).clamp(1, avail_h);
        let width = ((height as f32 * ratio).round() as i64).clamp(1, avail_w);
        (width, height)
    };

    let x = if sign_x > 0 {
        anchor.x
    } else {
        anchor.x - width as i32
    };
    let y = if sign_y > 0 {
        anchor.y
    } else {
        anchor.y - height as i32
    };
    PhysicalRect::new(x, y, width as u32, height as u32).clamp_within(&bounds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: i32, y: i32) -> PhysicalPoint {
        PhysicalPoint::new(x, y)
    }

    fn assert_inside(rect: &PhysicalRect, bounds: &PhysicalRect) {
        assert!(
            rect.x >= bounds.x
                && rect.y >= bounds.y
                && rect.right() <= bounds.right()
                && rect.bottom() <= bounds.bottom(),
            "rect {rect:?} must be inside bounds {bounds:?}"
        );
    }

    fn assert_ratio_close(rect: PhysicalRect, expected: f32) {
        assert!(rect.width >= 1, "width must be >= 1, got {rect:?}");
        assert!(rect.height >= 1, "height must be >= 1, got {rect:?}");
        let actual = rect.width as f32 / rect.height as f32;
        // 整数像素舍入允许半像素误差，折算为比例误差上限。
        let tolerance = 0.5 * expected.max(1.0) / rect.width.min(rect.height) as f32 + 1e-3;
        assert!(
            (actual - expected).abs() <= tolerance,
            "ratio {actual} should be close to {expected} (tolerance {tolerance}) for {rect:?}"
        );
    }

    #[test]
    fn aspect_ratio_table_keys_labels_and_ratios() {
        assert_eq!(AspectRatio::default(), AspectRatio::Free);
        assert_eq!(AspectRatio::ALL.len(), 10);
        let expected = [
            (AspectRatio::Free, "free", "自由", None),
            (AspectRatio::Square, "1:1", "1:1", Some(1.0_f32)),
            (AspectRatio::R4x3, "4:3", "4:3", Some(4.0 / 3.0)),
            (AspectRatio::R3x2, "3:2", "3:2", Some(3.0 / 2.0)),
            (AspectRatio::R16x9, "16:9", "16:9", Some(16.0 / 9.0)),
            (AspectRatio::R16x10, "16:10", "16:10", Some(16.0 / 10.0)),
            (AspectRatio::R3x4, "3:4", "3:4", Some(3.0 / 4.0)),
            (AspectRatio::R2x3, "2:3", "2:3", Some(2.0 / 3.0)),
            (AspectRatio::R9x16, "9:16", "9:16", Some(9.0 / 16.0)),
            (AspectRatio::R10x16, "10:16", "10:16", Some(10.0 / 16.0)),
        ];
        for (index, (ratio, key, label, value)) in expected.into_iter().enumerate() {
            assert_eq!(AspectRatio::ALL[index], ratio);
            assert_eq!(ratio.key(), key);
            assert_eq!(ratio.label(), label);
            assert_eq!(AspectRatio::from_key(key), ratio);
            match value {
                Some(expected_ratio) => {
                    let actual = ratio.ratio().expect("non-free ratio must have a value");
                    assert!(
                        (actual - expected_ratio).abs() < 1e-6,
                        "{key}: expected {expected_ratio}, got {actual}"
                    );
                }
                None => assert!(ratio.ratio().is_none()),
            }
        }
    }

    #[test]
    fn aspect_ratio_from_key_trims_and_falls_back_to_free() {
        assert_eq!(AspectRatio::from_key(""), AspectRatio::Free);
        assert_eq!(AspectRatio::from_key("   "), AspectRatio::Free);
        assert_eq!(AspectRatio::from_key("unknown"), AspectRatio::Free);
        assert_eq!(AspectRatio::from_key("2:1"), AspectRatio::Free);
        assert_eq!(AspectRatio::from_key(" 16:9 "), AspectRatio::R16x9);
        assert_eq!(AspectRatio::from_key("\t4:3\n"), AspectRatio::R4x3);
        assert_eq!(AspectRatio::from_key("FREE"), AspectRatio::Free);
    }

    #[test]
    fn free_ratio_normalizes_and_intersects_bounds() {
        let bounds = PhysicalRect::new(100, 100, 400, 300);
        let rect = constrain_to_ratio(p(450, 350), p(150, 120), None, bounds);
        assert_eq!(rect, PhysicalRect::new(150, 120, 300, 230));

        let clipped = constrain_to_ratio(p(50, 50), p(300, 400), None, bounds);
        assert_eq!(clipped, PhysicalRect::new(100, 100, 200, 300));

        let outside = constrain_to_ratio(p(0, 0), p(50, 50), None, bounds);
        assert_eq!(outside, PhysicalRect::default());

        for invalid in [Some(0.0), Some(-2.0), Some(f32::NAN), Some(f32::INFINITY)] {
            assert_eq!(
                constrain_to_ratio(p(450, 350), p(150, 120), invalid, bounds),
                PhysicalRect::new(150, 120, 300, 230),
                "invalid ratio {invalid:?} should behave like Free"
            );
        }
    }

    #[test]
    fn every_ratio_holds_ratio_in_four_directions() {
        let bounds = PhysicalRect::new(-4000, -4000, 8000, 8000);
        let anchor = p(0, 0);
        for ratio in AspectRatio::ALL.into_iter().filter_map(|item| item.ratio()) {
            for (dx, dy) in [(600, 360), (-600, 360), (600, -360), (-600, -360)] {
                let rect = constrain_to_ratio(anchor, p(dx, dy), Some(ratio), bounds);
                assert_ratio_close(rect, ratio);
                assert_inside(&rect, &bounds);
                let corners = [
                    (rect.x, rect.y),
                    (rect.right(), rect.y),
                    (rect.x, rect.bottom()),
                    (rect.right(), rect.bottom()),
                ];
                assert!(
                    corners.contains(&(anchor.x, anchor.y)),
                    "anchor must stay a corner for ratio {ratio} and target ({dx}, {dy}): {rect:?}"
                );
            }
        }
    }

    #[test]
    fn representative_ratios_produce_expected_geometry() {
        let bounds = PhysicalRect::new(0, 0, 2000, 2000);

        let square = constrain_to_ratio(p(500, 500), p(650, 560), Some(1.0), bounds);
        assert_eq!(square, PhysicalRect::new(500, 500, 150, 150));

        let horizontal_16_9 =
            constrain_to_ratio(p(100, 100), p(500, 100), Some(16.0 / 9.0), bounds);
        assert_eq!(horizontal_16_9, PhysicalRect::new(100, 100, 400, 225));

        let vertical_16_9 = constrain_to_ratio(p(100, 100), p(100, 505), Some(16.0 / 9.0), bounds);
        assert_eq!(vertical_16_9, PhysicalRect::new(100, 100, 720, 405));

        let vertical_9_16 = constrain_to_ratio(p(500, 500), p(560, 900), Some(9.0 / 16.0), bounds);
        assert_eq!(vertical_9_16, PhysicalRect::new(500, 500, 225, 400));
    }

    #[test]
    fn negative_directions_keep_anchor_as_opposite_corner() {
        let bounds = PhysicalRect::new(0, 0, 1000, 1000);
        let anchor = p(500, 500);
        let cases = [
            (p(400, 450), PhysicalRect::new(400, 425, 100, 75)),
            (p(600, 450), PhysicalRect::new(500, 425, 100, 75)),
            (p(400, 550), PhysicalRect::new(400, 500, 100, 75)),
            (p(600, 550), PhysicalRect::new(500, 500, 100, 75)),
        ];
        for (target, expected) in cases {
            assert_eq!(
                constrain_to_ratio(anchor, target, Some(4.0 / 3.0), bounds),
                expected,
                "target {target:?}"
            );
        }
    }

    #[test]
    fn bounds_clipping_shrinks_proportionally_from_fixed_anchor() {
        let bounds = PhysicalRect::new(0, 0, 800, 600);

        // 16:9 宽度先触边：800 x 450；简单 intersect 会得到 800 x 600 破坏比例。
        let rect = constrain_to_ratio(p(0, 0), p(5000, 5000), Some(16.0 / 9.0), bounds);
        assert_eq!(rect, PhysicalRect::new(0, 0, 800, 450));
        assert_inside(&rect, &bounds);
        assert_ratio_close(rect, 16.0 / 9.0);

        // 9:16 高度先触边：高 600，宽 338（600 * 9 / 16 四舍五入）。
        let rect = constrain_to_ratio(p(0, 0), p(5000, 5000), Some(9.0 / 16.0), bounds);
        assert_eq!(rect.x, 0);
        assert_eq!(rect.y, 0);
        assert_eq!(rect.height, 600);
        assert_eq!(rect.width, 338);
        assert_inside(&rect, &bounds);
        assert_ratio_close(rect, 9.0 / 16.0);

        // 高度受限的宽屏比例：高 300，宽 533，不是 1000 x 300。
        let short_bounds = PhysicalRect::new(0, 0, 1000, 300);
        let rect = constrain_to_ratio(p(0, 0), p(5000, 5000), Some(16.0 / 9.0), short_bounds);
        assert_eq!(rect.y, 0);
        assert_eq!(rect.height, 300);
        assert_eq!(rect.width, 533);
        assert_inside(&rect, &short_bounds);
        assert_ratio_close(rect, 16.0 / 9.0);

        // 锚点靠近右下角：只使用剩余 100 x 100 空间，向内收缩到 100 x 56。
        let rect = constrain_to_ratio(p(700, 500), p(5000, 5000), Some(16.0 / 9.0), bounds);
        assert_eq!(rect, PhysicalRect::new(700, 500, 100, 56));
        assert_inside(&rect, &bounds);
    }

    #[test]
    fn bounds_clipping_negative_direction_keeps_anchor_corner() {
        let bounds = PhysicalRect::new(0, 0, 800, 600);
        let anchor = p(800, 600);
        let rect = constrain_to_ratio(anchor, p(-5000, -5000), Some(16.0 / 9.0), bounds);
        assert_eq!(rect, PhysicalRect::new(0, 150, 800, 450));
        assert_eq!(rect.right(), anchor.x);
        assert_eq!(rect.bottom(), anchor.y);
        assert_inside(&rect, &bounds);
        assert_ratio_close(rect, 16.0 / 9.0);
    }

    #[test]
    fn tiny_and_zero_drags_keep_at_least_one_pixel() {
        let bounds = PhysicalRect::new(0, 0, 100, 100);
        let anchor = p(50, 50);

        assert_eq!(
            constrain_to_ratio(anchor, anchor, Some(16.0 / 9.0), bounds),
            PhysicalRect::new(50, 50, 2, 1)
        );
        assert_eq!(
            constrain_to_ratio(anchor, anchor, Some(9.0 / 16.0), bounds),
            PhysicalRect::new(50, 50, 1, 2)
        );
        assert_eq!(
            constrain_to_ratio(anchor, anchor, Some(1.0), bounds),
            PhysicalRect::new(50, 50, 1, 1)
        );

        let one_pixel_drag = constrain_to_ratio(anchor, p(51, 50), Some(16.0 / 9.0), bounds);
        assert!(one_pixel_drag.width >= 1 && one_pixel_drag.height >= 1);
        assert_inside(&one_pixel_drag, &bounds);
        assert_ratio_close(one_pixel_drag, 16.0 / 9.0);

        for ratio in AspectRatio::ALL.into_iter().filter_map(|item| item.ratio()) {
            let rect = constrain_to_ratio(anchor, anchor, Some(ratio), bounds);
            assert!(rect.width >= 1 && rect.height >= 1, "{rect:?}");
            assert_inside(&rect, &bounds);
        }
    }

    #[test]
    fn bounds_edge_and_out_of_bounds_anchor_are_handled() {
        let bounds = PhysicalRect::new(0, 0, 100, 100);
        for ratio in [1.0, 16.0 / 9.0, 9.0 / 16.0] {
            let rect = constrain_to_ratio(p(0, 0), p(-50, -50), Some(ratio), bounds);
            assert!(rect.width >= 1 && rect.height >= 1, "{rect:?}");
            assert_inside(&rect, &bounds);
        }

        let rect = constrain_to_ratio(p(-10, -10), p(50, 50), Some(1.0), bounds);
        assert_eq!(rect, PhysicalRect::new(0, 0, 50, 50));

        let empty_bounds = PhysicalRect::new(0, 0, 0, 0);
        assert_eq!(
            constrain_to_ratio(p(0, 0), p(10, 10), Some(1.0), empty_bounds),
            PhysicalRect::default()
        );
    }
}
