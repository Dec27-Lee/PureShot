//! 标注共用的纯几何计算。
//!
//! 数值契约只覆盖当前调用域：相关 i32 加减及矩形 `right`/`bottom` 不溢出，
//! 浮点中间量有限。这里不为非法输入增加静默恢复；溢出或非有限输入不保证正常返回。
//! 当前 Windows 迁移前后必须保持既有计算顺序与取整行为，但跨平台浮点最后位仍需
//! 真实 macOS CI/spike 验证，不得仅凭共享实现提前声称 bit-identical。

use pureshot_core::{PhysicalPoint, PhysicalRect};

/// 计算二次贝塞尔曲线在 t=0.5 处的曲线中点（控制点为 None 时即直线中点）。
pub fn quad_bezier_midpoint(
    a: PhysicalPoint,
    control: Option<PhysicalPoint>,
    b: PhysicalPoint,
) -> PhysicalPoint {
    match control {
        Some(c) => PhysicalPoint::new(
            (0.25 * a.x as f32 + 0.5 * c.x as f32 + 0.25 * b.x as f32).round() as i32,
            (0.25 * a.y as f32 + 0.5 * c.y as f32 + 0.25 * b.y as f32).round() as i32,
        ),
        None => PhysicalPoint::new((a.x + b.x) / 2, (a.y + b.y) / 2),
    }
}

/// 根据用户拖拽后的曲线中点反推二次贝塞尔控制点，使曲线精确穿过拖拽点；
/// 若拖拽点贴近弦中点（6px 内）则自动吸附恢复为笔直直线（返回 None）。
pub fn quad_control_from_midpoint(
    a: PhysicalPoint,
    mid: PhysicalPoint,
    b: PhysicalPoint,
) -> Option<PhysicalPoint> {
    let chord_mx = (a.x + b.x) as f32 * 0.5;
    let chord_my = (a.y + b.y) as f32 * 0.5;
    if (mid.x as f32 - chord_mx).hypot(mid.y as f32 - chord_my) <= 6.0 {
        return None;
    }
    Some(PhysicalPoint::new(
        (2.0 * mid.x as f32 - chord_mx).round() as i32,
        (2.0 * mid.y as f32 - chord_my).round() as i32,
    ))
}

/// 按控制多边形长度估算采样密度，返回含端点的二次贝塞尔采样点。
pub fn sample_quad_bezier(
    p0: PhysicalPoint,
    c: PhysicalPoint,
    p1: PhysicalPoint,
) -> Vec<PhysicalPoint> {
    let l1 = ((c.x - p0.x) as f32).hypot((c.y - p0.y) as f32);
    let l2 = ((p1.x - c.x) as f32).hypot((p1.y - c.y) as f32);
    let steps = ((l1 + l2) / 6.0).ceil().clamp(16.0, 96.0) as usize;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let inv = 1.0 - t;
        let x = inv * inv * p0.x as f32 + 2.0 * inv * t * c.x as f32 + t * t * p1.x as f32;
        let y = inv * inv * p0.y as f32 + 2.0 * inv * t * c.y as f32 + t * t * p1.y as f32;
        pts.push(PhysicalPoint::new(x.round() as i32, y.round() as i32));
    }
    pts
}

/// 返回点到二次贝塞尔采样折线的最短距离；无控制点时退化为线段距离。
pub fn dist_to_quad_bezier(
    pt: PhysicalPoint,
    a: PhysicalPoint,
    control: Option<PhysicalPoint>,
    b: PhysicalPoint,
) -> f32 {
    let Some(c) = control else {
        return dist_to_segment(pt, a, b);
    };
    let pts = sample_quad_bezier(a, c, b);
    pts.windows(2)
        .map(|w| dist_to_segment(pt, w[0], w[1]))
        .fold(f32::INFINITY, f32::min)
}

/// 返回直线端点或曲线控制多边形的保守包围盒。
pub fn quad_bezier_bounds(
    a: PhysicalPoint,
    control: Option<PhysicalPoint>,
    b: PhysicalPoint,
) -> PhysicalRect {
    let Some(c) = control else {
        return PhysicalRect::from_points(a, b);
    };
    let min_x = a.x.min(b.x).min(c.x);
    let min_y = a.y.min(b.y).min(c.y);
    let max_x = a.x.max(b.x).max(c.x);
    let max_y = a.y.max(b.y).max(c.y);
    PhysicalRect::from_points(
        PhysicalPoint::new(min_x, min_y),
        PhysicalPoint::new(max_x, max_y),
    )
}

/// 按住 Shift 时将当前线段端点吸附至最近 45° 方向（水平/垂直/45° 斜线）。
pub fn snap_45_degrees(anchor: PhysicalPoint, pt: PhysicalPoint) -> PhysicalPoint {
    let dx = (pt.x - anchor.x) as f32;
    let dy = (pt.y - anchor.y) as f32;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < 1.0 {
        return pt;
    }
    let step = std::f32::consts::FRAC_PI_4;
    let angle = (dy.atan2(dx) / step).round() * step;
    PhysicalPoint::new(
        anchor.x + (angle.cos() * dist).round() as i32,
        anchor.y + (angle.sin() * dist).round() as i32,
    )
}

/// 按住 Shift 绘制矩形/椭圆时，把拖拽终点约束为等宽高等效点（正方形/正圆）。
///
/// 边长取两轴较大位移，方向按各轴符号决定；某轴为 0 时按非负方向处理，
/// 两点重合时返回锚点本身。
pub fn constrain_square(anchor: PhysicalPoint, pt: PhysicalPoint) -> PhysicalPoint {
    let dx = pt.x - anchor.x;
    let dy = pt.y - anchor.y;
    let side = dx.abs().max(dy.abs());
    let sign_x = if dx < 0 { -1 } else { 1 };
    let sign_y = if dy < 0 { -1 } else { 1 };
    PhysicalPoint::new(anchor.x + sign_x * side, anchor.y + sign_y * side)
}

/// 返回点到有限线段的最短距离，退化线段按其单一端点处理。
pub fn dist_to_segment(pt: PhysicalPoint, a: PhysicalPoint, b: PhysicalPoint) -> f32 {
    let ax = a.x as f32;
    let ay = a.y as f32;
    let bx = b.x as f32;
    let by = b.y as f32;
    let vx = bx - ax;
    let vy = by - ay;
    let len_sq = vx * vx + vy * vy;
    let t = if len_sq > 0.0001 {
        (((pt.x as f32 - ax) * vx + (pt.y as f32 - ay) * vy) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pt.x as f32 - (ax + vx * t)).hypot(pt.y as f32 - (ay + vy * t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: i32, y: i32) -> PhysicalPoint {
        PhysicalPoint::new(x, y)
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() <= 1e-6,
            "expected {expected}, got {actual} (bits {:08x})",
            actual.to_bits()
        );
    }

    #[test]
    fn midpoint_and_control_preserve_rounding_and_six_pixel_threshold() {
        assert_eq!(quad_bezier_midpoint(p(-4, -3), None, p(1, 2)), p(-1, 0));
        assert_eq!(
            quad_bezier_midpoint(p(0, 0), Some(p(3, 5)), p(4, 1)),
            p(3, 3)
        );

        assert_eq!(
            quad_control_from_midpoint(p(0, 0), p(11, 0), p(10, 0)),
            None
        );
        assert_eq!(
            quad_control_from_midpoint(p(0, 0), p(12, 0), p(10, 0)),
            Some(p(19, 0))
        );
        assert_eq!(
            quad_control_from_midpoint(p(0, 0), p(12, 2), p(11, 0)),
            Some(p(19, 4))
        );
    }

    #[test]
    fn segment_and_curve_distance_cover_projection_degenerate_and_none() {
        assert_close(dist_to_segment(p(5, 5), p(0, 0), p(10, 0)), 5.0);
        assert_close(dist_to_segment(p(5, 7), p(2, 3), p(2, 3)), 5.0);
        assert_close(dist_to_segment(p(-3, 4), p(0, 0), p(10, 0)), 5.0);
        assert_close(dist_to_quad_bezier(p(5, 5), p(0, 0), None, p(10, 0)), 5.0);
    }

    #[test]
    fn bezier_sampling_clamps_and_distance_uses_sampled_polyline() {
        assert_eq!(sample_quad_bezier(p(0, 0), p(1, 0), p(2, 0)).len(), 17);
        assert_eq!(
            sample_quad_bezier(p(-1000, -1000), p(1000, 1000), p(2000, -1000)).len(),
            97
        );
        assert_eq!(
            sample_quad_bezier(p(0, 0), p(0, 10), p(10, 10)),
            vec![
                p(0, 0),
                p(0, 1),
                p(0, 2),
                p(0, 3),
                p(1, 4),
                p(1, 5),
                p(1, 6),
                p(2, 7),
                p(3, 8),
                p(3, 8),
                p(4, 9),
                p(5, 9),
                p(6, 9),
                p(7, 10),
                p(8, 10),
                p(9, 10),
                p(10, 10),
            ]
        );

        assert_eq!(
            dist_to_quad_bezier(p(3, 8), p(0, 0), Some(p(0, 10)), p(10, 10)).to_bits(),
            0
        );
        assert_close(
            dist_to_quad_bezier(p(0, 10), p(0, 0), Some(p(0, 10)), p(10, 10)),
            3.535_534,
        );
    }

    #[test]
    fn bounds_normalize_lines_and_include_control_polygon() {
        assert_eq!(
            quad_bezier_bounds(p(5, 7), None, p(-2, 3)),
            PhysicalRect::new(-2, 3, 7, 4)
        );
        assert_eq!(
            quad_bezier_bounds(p(0, 0), Some(p(50, -20)), p(10, 10)),
            PhysicalRect::new(0, -20, 50, 30)
        );
    }

    #[test]
    fn snap_covers_direction_sectors_negative_rounding_and_coincident_points() {
        assert_eq!(snap_45_degrees(p(10, 10), p(20, 10)), p(20, 10));
        assert_eq!(snap_45_degrees(p(10, 10), p(20, 20)), p(20, 20));
        assert_eq!(snap_45_degrees(p(10, 10), p(10, 20)), p(10, 20));
        assert_eq!(snap_45_degrees(p(-5, -5), p(-20, -16)), p(-18, -18));
        assert_eq!(snap_45_degrees(p(0, 0), p(3, 2)), p(3, 3));
        assert_eq!(snap_45_degrees(p(0, 0), p(-3, -2)), p(-3, -3));
        assert_eq!(snap_45_degrees(p(2, 3), p(2, 3)), p(2, 3));
    }

    #[test]
    fn constrain_square_covers_quadrants_axes_and_zero_delta() {
        let anchor = p(10, 10);
        // 四象限：边长取两轴绝对位移的较大值。
        assert_eq!(constrain_square(anchor, p(30, 20)), p(30, 30));
        assert_eq!(constrain_square(anchor, p(20, 30)), p(30, 30));
        assert_eq!(constrain_square(anchor, p(-10, 20)), p(-10, 30));
        assert_eq!(constrain_square(anchor, p(20, -10)), p(30, -10));
        assert_eq!(constrain_square(anchor, p(-10, -10)), p(-10, -10));
        // 某轴为 0 按非负方向；零增量返回锚点。
        assert_eq!(constrain_square(anchor, p(10, 35)), p(35, 35));
        assert_eq!(constrain_square(anchor, p(25, 10)), p(25, 25));
        assert_eq!(constrain_square(anchor, anchor), anchor);
        // 负坐标锚点同样成立。
        assert_eq!(constrain_square(p(-50, -40), p(-30, -60)), p(-30, -60));
    }
}
