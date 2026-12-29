//! 矢量标注光栅化引擎。
//!
//! 负责将 [Annotation] 渲染到 32 位 BGRA 像素缓冲中：
//! - 几何图形（抗锯齿圆角矩形、椭圆、虚线相位连续折线、7 种箭头）；
//! - 区域马赛克与可调半径高斯模糊；
//! - 基于 DirectWrite 灰度遮罩的标注文字与圆形平滑描边；
//! - 基于线程级双线性旋转缓存的斜铺防截屏水印。

use std::cell::RefCell;

use pureshot_core::{PhysicalPoint, PhysicalRect, Rgba};
pub use pureshot_ui::canvas::geometry::{
    dist_to_quad_bezier, quad_bezier_midpoint, quad_control_from_midpoint, snap_45_degrees,
};
pub(super) use pureshot_ui::canvas::geometry::{
    dist_to_segment, quad_bezier_bounds, sample_quad_bezier,
};

use crate::text::{measure_canvas_text_metrics_px, rasterize_text_mask};

use super::{
    label_geometry, spotlight_dim_alpha, text_label_halo_color, Annotation, ArrowStyle, LineStyle,
    ShapeKind, StrokeMode, LABEL_BOX_RADIUS, LABEL_DOT_RADIUS, WHITE,
};
pub(super) fn draw_annotation(
    item: &Annotation,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
    watermark_origin: Option<PhysicalPoint>,
) {
    match item {
        Annotation::Mosaic {
            mode,
            rect,
            points,
            brush_radius,
            effect,
            strength,
        } => {
            draw_mosaic_annotation(
                *mode,
                *rect,
                points,
                *brush_radius,
                *effect,
                *strength,
                bgra,
                width,
                height,
                origin,
                clip,
            );
        }
        Annotation::Shape {
            kind,
            rect,
            color,
            thickness,
            line_style,
            filled,
            corner_radius,
        } => match kind {
            ShapeKind::Rect => draw_shape_rect(
                *rect,
                *color,
                *thickness,
                *line_style,
                *filled,
                *corner_radius,
                bgra,
                width,
                height,
                origin,
                clip,
            ),
            ShapeKind::Ellipse => draw_ellipse(
                *rect,
                *color,
                *thickness,
                *line_style,
                *filled,
                bgra,
                width,
                height,
                origin,
                clip,
            ),
        },
        Annotation::Spotlight {
            kind,
            rect,
            corner_radius,
            opacity,
        } => draw_spotlight(
            *kind,
            *rect,
            *corner_radius,
            *opacity,
            bgra,
            width,
            height,
            origin,
            clip,
        ),
        Annotation::Arrow {
            start,
            end,
            control,
            color,
            thickness,
            style,
        } => {
            draw_arrow(
                *start, *end, *control, *color, *thickness, *style, bgra, width, height, origin,
                clip,
            );
        }
        Annotation::Polyline {
            points,
            controls,
            color,
            thickness,
            line_style,
        } => {
            draw_polyline_with_curves(
                points,
                controls,
                *color,
                *thickness,
                *line_style,
                bgra,
                width,
                height,
                origin,
                clip,
            );
        }
        Annotation::Pen {
            points,
            color,
            thickness,
            line_style,
        } => {
            let mut phase = 0.0f32;
            for seg in points.windows(2) {
                phase = draw_styled_segment(
                    seg[0],
                    seg[1],
                    *color,
                    *thickness,
                    *line_style,
                    phase,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
            }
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
            draw_text_label(
                *pos,
                text,
                *color,
                *font_size,
                *bold,
                *italic,
                *outline,
                *background,
                *underline,
                bgra,
                width,
                height,
                origin,
                clip,
            );
        }
        Annotation::Label {
            dot,
            text,
            color,
            box_color,
            font_px,
        } => {
            draw_label_annotation(
                *dot, text, *color, *box_color, *font_px, bgra, width, height, origin, clip,
            );
        }
        Annotation::Step {
            center,
            number,
            format,
            color,
            size,
        } => {
            let radius = *size as f32 * 0.5;
            let cx = (center.x - origin.x) as f32;
            let cy = (center.y - origin.y) as f32;
            let border = (radius * 0.12).clamp(2.0, 4.0);
            fill_circle_clipped(
                bgra,
                width,
                height,
                cx,
                cy,
                radius + border,
                WHITE,
                clip,
                origin,
            );
            fill_circle_clipped(bgra, width, height, cx, cy, radius, *color, clip, origin);
            let label = format.format_value(*number);
            let text_color = if *color == WHITE {
                Rgba::new(0x1F, 0x23, 0x29, 0xFF)
            } else {
                WHITE
            };
            draw_centered_gdi_text(
                *center, &label, *size, text_color, bgra, width, height, origin, clip,
            );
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
            draw_watermark_tile(
                text,
                *color,
                *font_size,
                *opacity,
                *angle_deg,
                *spacing,
                *offset_x,
                *offset_y,
                bgra,
                width,
                height,
                origin,
                clip,
                watermark_origin,
            );
        }
        // 背景还原需要 `render_onto` 入口处的原始基底缓冲，由 `draw_restore_annotation` 单独处理。
        Annotation::Restore { .. } => {}
    }
}

/// 背景还原橡皮擦：从入口基底缓冲 `base` 把对应区域的原始像素写回 `bgra`，覆盖此前绘制的标注。
///
/// `mode` 为 `Rect` 时按 `rect` 写回，为 `Brush` 时按每个 `points` 为圆心、`brush_radius`
/// 为半径的圆形掩码写回；两种模式均裁剪到目标缓冲边界与 `clip`。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_restore_annotation(
    mode: StrokeMode,
    rect: PhysicalRect,
    points: &[PhysicalPoint],
    brush_radius: f32,
    base: &[u8],
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    if width == 0 || height == 0 || base.len() != bgra.len() {
        return;
    }
    let in_clip = |px: i32, py: i32| match clip {
        Some(cl) => cl.contains(PhysicalPoint::new(origin.x + px, origin.y + py)),
        None => true,
    };
    match mode {
        StrokeMode::Rect => {
            let x0 = (rect.x - origin.x).max(0);
            let y0 = (rect.y - origin.y).max(0);
            let x1 = (rect.right() - origin.x).min(width as i32);
            let y1 = (rect.bottom() - origin.y).min(height as i32);
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            for py in y0..y1 {
                for px in x0..x1 {
                    if !in_clip(px, py) {
                        continue;
                    }
                    let idx = (py as usize * width + px as usize) * 4;
                    bgra[idx..idx + 4].copy_from_slice(&base[idx..idx + 4]);
                }
            }
        }
        StrokeMode::Brush => {
            let r = brush_radius;
            if !r.is_finite() || r <= 0.0 {
                return;
            }
            let r2 = r * r;
            for p in points {
                let cx = (p.x - origin.x) as f32;
                let cy = (p.y - origin.y) as f32;
                let x0 = ((cx - r - 0.5).floor() as i32).max(0);
                let y0 = ((cy - r - 0.5).floor() as i32).max(0);
                let x1 = ((cx + r + 0.5).ceil() as i32).min(width as i32);
                let y1 = ((cy + r + 0.5).ceil() as i32).min(height as i32);
                for py in y0..y1 {
                    let dy = py as f32 + 0.5 - cy;
                    for px in x0..x1 {
                        let dx = px as f32 + 0.5 - cx;
                        if dx * dx + dy * dy > r2 || !in_clip(px, py) {
                            continue;
                        }
                        let idx = (py as usize * width + px as usize) * 4;
                        bgra[idx..idx + 4].copy_from_slice(&base[idx..idx + 4]);
                    }
                }
            }
        }
    }
}

struct CachedWatermarkTile {
    text: String,
    font_size: u32,
    angle_deg: i32,
    mask: Vec<u8>,
    width: usize,
    height: usize,
}

thread_local! {
    static WATERMARK_TILE_CACHE: RefCell<Option<CachedWatermarkTile>> = const { RefCell::new(None) };
}

fn rotate_mask_bilinear(
    mask: &[u8],
    mw: usize,
    mh: usize,
    angle_deg: i32,
) -> (Vec<u8>, usize, usize) {
    if angle_deg == 0 || mw == 0 || mh == 0 {
        return (mask.to_vec(), mw, mh);
    }
    let rad = (angle_deg as f32).to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let w_f = mw as f32;
    let h_f = mh as f32;
    let out_w = ((w_f * cos_a.abs() + h_f * sin_a.abs()).ceil() as usize + 2).max(1);
    let out_h = ((w_f * sin_a.abs() + h_f * cos_a.abs()).ceil() as usize + 2).max(1);
    let src_cx = w_f * 0.5;
    let src_cy = h_f * 0.5;
    let dst_cx = out_w as f32 * 0.5;
    let dst_cy = out_h as f32 * 0.5;

    let mut out = vec![0u8; out_w * out_h];
    for dy in 0..out_h {
        let ry = dy as f32 + 0.5 - dst_cy;
        for dx in 0..out_w {
            let rx = dx as f32 + 0.5 - dst_cx;
            // 反向映射到源遮罩坐标并做双线性插值，保证倾斜中文/英文边缘无锯齿。
            let sx = rx * cos_a + ry * sin_a + src_cx - 0.5;
            let sy = -rx * sin_a + ry * cos_a + src_cy - 0.5;
            if sx < -1.0 || sy < -1.0 || sx >= w_f || sy >= h_f {
                continue;
            }
            let x0 = sx.floor() as i32;
            let y0 = sy.floor() as i32;
            let fx = sx - x0 as f32;
            let fy = sy - y0 as f32;
            let sample = |ix: i32, iy: i32| -> f32 {
                if ix >= 0 && iy >= 0 && (ix as usize) < mw && (iy as usize) < mh {
                    mask[iy as usize * mw + ix as usize] as f32
                } else {
                    0.0
                }
            };
            let v00 = sample(x0, y0);
            let v10 = sample(x0 + 1, y0);
            let v01 = sample(x0, y0 + 1);
            let v11 = sample(x0 + 1, y0 + 1);
            let top = v00 + (v10 - v00) * fx;
            let bot = v01 + (v11 - v01) * fx;
            let val = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
            out[dy * out_w + dx] = val;
        }
    }
    (out, out_w, out_h)
}

/// 在目标选区（或导出全图）内按交错砖墙网格高效绘制倾斜平铺水印。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_watermark_tile(
    text: &str,
    color: Rgba,
    font_size: u32,
    opacity: u8,
    angle_deg: i32,
    spacing: u32,
    offset_x: i32,
    offset_y: i32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
    watermark_origin: Option<PhysicalPoint>,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() || opacity == 0 || width == 0 || height == 0 {
        return;
    }

    let area = clip.unwrap_or(PhysicalRect::new(
        origin.x,
        origin.y,
        width as u32,
        height as u32,
    ));
    let local_area = PhysicalRect::new(
        (area.x - origin.x).max(0),
        (area.y - origin.y).max(0),
        area.width,
        area.height,
    );
    let clip_x0 = local_area.x.clamp(0, width as i32);
    let clip_y0 = local_area.y.clamp(0, height as i32);
    let clip_x1 = (area.right() - origin.x).clamp(clip_x0, width as i32);
    let clip_y1 = (area.bottom() - origin.y).clamp(clip_y0, height as i32);
    if clip_x1 <= clip_x0 || clip_y1 <= clip_y0 {
        return;
    }

    WATERMARK_TILE_CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let need_rebuild = match slot.as_ref() {
            Some(c) => c.text != trimmed || c.font_size != font_size || c.angle_deg != angle_deg,
            None => true,
        };
        if need_rebuild {
            let Some((raw_mask, mw, mh)) =
                rasterize_text_mask(trimmed, font_size as i32, true, false, false)
            else {
                return;
            };
            let (mask, tw, th) = rotate_mask_bilinear(&raw_mask, mw, mh, angle_deg);
            *slot = Some(CachedWatermarkTile {
                text: trimmed.to_string(),
                font_size,
                angle_deg,
                mask,
                width: tw,
                height: th,
            });
        }
        let Some(tile) = slot.as_ref() else {
            return;
        };

        let tw = tile.width as i32;
        let th = tile.height as i32;
        if tw <= 0 || th <= 0 {
            return;
        }
        let step_x = (tw + spacing as i32).max(tw + 24);
        let step_y = (th + ((spacing as f32 * 0.72).round() as i32)).max(th + 20);
        let alpha_scale = (opacity.clamp(1, 100) as u32 * color.a as u32) / 100;

        let anchor = watermark_origin.unwrap_or(PhysicalPoint::new(area.x, area.y));
        let base_x = anchor.x - origin.x + offset_x.rem_euclid(step_x) - step_x;
        let base_y = anchor.y - origin.y + offset_y.rem_euclid(step_y) - step_y;

        let mut row_idx = ((clip_y0 - base_y - th).div_euclid(step_y) + 1).max(0);
        let mut ty = base_y + row_idx * step_y;
        while ty < clip_y1 {
            let stagger = if row_idx % 2 != 0 { step_x / 2 } else { 0 };
            let row_x = base_x - stagger;
            let first_col = ((clip_x0 - row_x - tw).div_euclid(step_x) + 1).max(0);
            let mut tx = row_x + first_col * step_x;
            while tx < clip_x1 {
                let y_start = (clip_y0 - ty).max(0);
                let y_end = (clip_y1 - ty).min(th);
                let x_start = (clip_x0 - tx).max(0);
                let x_end = (clip_x1 - tx).min(tw);
                if x_end > x_start && y_end > y_start {
                    for my in y_start..y_end {
                        let dst_y = (ty + my) as usize;
                        let m_row = my as usize * tile.width;
                        let d_row = dst_y * width;
                        for mx in x_start..x_end {
                            let cov = tile.mask[m_row + mx as usize] as u32;
                            if cov == 0 {
                                continue;
                            }
                            let a = (cov * alpha_scale) / 255;
                            if a == 0 {
                                continue;
                            }
                            let inv = 255 - a;
                            let off = (d_row + (tx + mx) as usize) * 4;
                            bgra[off] = ((color.b as u32 * a + bgra[off] as u32 * inv) / 255) as u8;
                            bgra[off + 1] =
                                ((color.g as u32 * a + bgra[off + 1] as u32 * inv) / 255) as u8;
                            bgra[off + 2] =
                                ((color.r as u32 * a + bgra[off + 2] as u32 * inv) / 255) as u8;
                            bgra[off + 3] = 255;
                        }
                    }
                }
                tx += step_x;
            }
            ty += step_y;
            row_idx += 1;
        }
    });
}

/// 聚光灯遮罩参数；同屏多个聚光灯取并集形成一张遮罩，并集外按最高不透明度压暗。
#[derive(Clone, Copy)]
pub(super) struct SpotlightMask {
    pub kind: ShapeKind,
    pub rect: PhysicalRect,
    pub corner_radius: f32,
    pub opacity: u8,
}

impl SpotlightMask {
    pub(super) fn from_annotation(item: &Annotation) -> Option<Self> {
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

/// 聚光灯联合遮罩：任一聚光灯形状内部保持原像素，所有形状并集外部（限制在 clip 或整幅缓冲内）叠加黑色半透明遮罩。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_spotlight_union(
    masks: &[SpotlightMask],
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let Some(largest) = masks.iter().map(|m| m.opacity).max() else {
        return;
    };
    let canvas_bounds = PhysicalRect::new(origin.x, origin.y, width as u32, height as u32);
    let Some(region) = clip.map_or(Some(canvas_bounds), |c| c.intersect(&canvas_bounds)) else {
        return;
    };
    let x0 = (region.x - origin.x).clamp(0, width as i32);
    let y0 = (region.y - origin.y).clamp(0, height as i32);
    let x1 = (region.right() - origin.x).clamp(0, width as i32);
    let y1 = (region.bottom() - origin.y).clamp(0, height as i32);
    let dim = Rgba::new(0x00, 0x00, 0x00, spotlight_dim_alpha(largest));
    for py in y0..y1 {
        let global_y = origin.y as f32 + py as f32 + 0.5;
        for px in x0..x1 {
            let global_x = origin.x as f32 + px as f32 + 0.5;
            let mut inside = 0.0f32;
            for mask in masks {
                let left = mask.rect.x as f32 - 1.0;
                let top = mask.rect.y as f32 - 1.0;
                let right = mask.rect.right() as f32 + 1.0;
                let bottom = mask.rect.bottom() as f32 + 1.0;
                if global_x < left || global_x > right || global_y < top || global_y > bottom {
                    continue;
                }
                let coverage = spotlight_inside_coverage(
                    mask.kind,
                    mask.rect,
                    mask.corner_radius,
                    global_x,
                    global_y,
                );
                if coverage > inside {
                    inside = coverage;
                    if inside >= 1.0 {
                        break;
                    }
                }
            }
            let outside = 1.0 - inside;
            if outside > 0.0 {
                put_pixel(bgra, width, height, px, py, dim, outside, clip, origin);
            }
        }
    }
}

/// 单个聚光灯高亮：形状内部保持原像素，形状外部（限制在 clip 或整幅缓冲内）叠加黑色半透明遮罩。
#[allow(clippy::too_many_arguments)]
fn draw_spotlight(
    kind: ShapeKind,
    rect: PhysicalRect,
    corner_radius: f32,
    opacity: u8,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let mask = SpotlightMask {
        kind,
        rect,
        corner_radius,
        opacity,
    };
    draw_spotlight_union(&[mask], bgra, width, height, origin, clip);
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
            let dx = (x - cx).abs() - (half_w - r);
            let dy = (y - cy).abs() - (half_h - r);
            let signed = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r;
            (0.5 - signed).clamp(0.0, 1.0)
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

#[allow(clippy::too_many_arguments)]
fn draw_shape_rect(
    rect: PhysicalRect,
    color: Rgba,
    thickness: f32,
    style: LineStyle,
    filled: bool,
    corner_radius: f32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let r = corner_radius.min(rect.width.min(rect.height) as f32 * 0.5);
    if filled || (r > 0.5 && style == LineStyle::Solid) {
        let half_w = rect.width as f32 * 0.5;
        let half_h = rect.height as f32 * 0.5;
        let cx = (rect.x - origin.x) as f32 + half_w;
        let cy = (rect.y - origin.y) as f32 + half_h;
        let half_t = thickness * 0.5;
        let pad = if filled { 2.0 } else { half_t + 2.0 };
        let x0 = (cx - half_w - pad).floor() as i32;
        let y0 = (cy - half_h - pad).floor() as i32;
        let x1 = (cx + half_w + pad).ceil() as i32;
        let y1 = (cy + half_h + pad).ceil() as i32;
        for py in y0..=y1 {
            for px in x0..=x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - (half_w - r);
                let dy = (py as f32 + 0.5 - cy).abs() - (half_h - r);
                let d = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r;
                let cov = if filled {
                    (0.5 - d).clamp(0.0, 1.0)
                } else {
                    (half_t + 0.5 - d.abs()).clamp(0.0, 1.0)
                };
                if cov > 0.0 {
                    put_pixel(bgra, width, height, px, py, color, cov, clip, origin);
                }
            }
        }
        return;
    }

    if r > 0.5 {
        // 虚线/点线圆角矩形：按圆角周界折线连续传递虚线相位，保证拐角过渡平滑。
        let pts = rounded_rect_outline_points(rect, r);
        let mut phase = 0.0;
        for pair in pts.windows(2) {
            phase = draw_styled_segment(
                pair[0], pair[1], color, thickness, style, phase, bgra, width, height, origin, clip,
            );
        }
        return;
    }

    let tl = PhysicalPoint::new(rect.x, rect.y);
    let tr = PhysicalPoint::new(rect.right(), rect.y);
    let br = PhysicalPoint::new(rect.right(), rect.bottom());
    let bl = PhysicalPoint::new(rect.x, rect.bottom());
    let p = draw_styled_segment(
        tl, tr, color, thickness, style, 0.0, bgra, width, height, origin, clip,
    );
    let p = draw_styled_segment(
        tr, br, color, thickness, style, p, bgra, width, height, origin, clip,
    );
    let p = draw_styled_segment(
        br, bl, color, thickness, style, p, bgra, width, height, origin, clip,
    );
    let _ = draw_styled_segment(
        bl, tl, color, thickness, style, p, bgra, width, height, origin, clip,
    );
}

fn rounded_rect_outline_points(rect: PhysicalRect, r: f32) -> Vec<PhysicalPoint> {
    let x0 = rect.x as f32;
    let y0 = rect.y as f32;
    let x1 = rect.right() as f32;
    let y1 = rect.bottom() as f32;
    let steps = ((r * 0.5).ceil() as usize).clamp(6, 24);
    let corners = [
        (x1 - r, y0 + r, -std::f32::consts::FRAC_PI_2, 0.0),
        (x1 - r, y1 - r, 0.0, std::f32::consts::FRAC_PI_2),
        (
            x0 + r,
            y1 - r,
            std::f32::consts::FRAC_PI_2,
            std::f32::consts::PI,
        ),
        (
            x0 + r,
            y0 + r,
            std::f32::consts::PI,
            std::f32::consts::PI * 1.5,
        ),
    ];

    let mut pts = Vec::with_capacity(steps * 4 + 5);
    for (cx, cy, a0, a1) in corners {
        for i in 0..=steps {
            let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
            pts.push(PhysicalPoint::new(
                (cx + r * a.cos()).round() as i32,
                (cy + r * a.sin()).round() as i32,
            ));
        }
    }
    if let Some(&first) = pts.first() {
        pts.push(first);
    }
    pts
}

#[allow(clippy::too_many_arguments)]
fn draw_polyline_with_curves(
    points: &[PhysicalPoint],
    controls: &[Option<PhysicalPoint>],
    color: Rgba,
    thickness: f32,
    line_style: LineStyle,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let mut phase = 0.0f32;
    for (idx, seg) in points.windows(2).enumerate() {
        if let Some(ctrl) = controls.get(idx).copied().flatten() {
            let sampled = sample_quad_bezier(seg[0], ctrl, seg[1]);
            for w in sampled.windows(2) {
                phase = draw_styled_segment(
                    w[0], w[1], color, thickness, line_style, phase, bgra, width, height, origin,
                    clip,
                );
            }
        } else {
            phase = draw_styled_segment(
                seg[0], seg[1], color, thickness, line_style, phase, bgra, width, height, origin,
                clip,
            );
        }
    }
}

fn trim_polyline_end(pts: &[PhysicalPoint], trim: f32) -> Vec<PhysicalPoint> {
    if pts.len() < 2 || trim <= 0.5 {
        return pts.to_vec();
    }
    let mut out = pts.to_vec();
    let mut rem = trim;
    while out.len() >= 2 && rem > 0.0 {
        let last = *out.last().unwrap();
        let prev = out[out.len() - 2];
        let seg = ((last.x - prev.x) as f32).hypot((last.y - prev.y) as f32);
        if seg <= rem && out.len() > 2 {
            out.pop();
            rem -= seg;
        } else if seg > 0.5 {
            let keep = ((seg - rem) / seg).clamp(0.0, 1.0);
            let nx = (prev.x as f32 + (last.x - prev.x) as f32 * keep).round() as i32;
            let ny = (prev.y as f32 + (last.y - prev.y) as f32 * keep).round() as i32;
            *out.last_mut().unwrap() = PhysicalPoint::new(nx, ny);
            break;
        } else {
            break;
        }
    }
    out
}

fn trim_polyline_start(pts: &[PhysicalPoint], trim: f32) -> Vec<PhysicalPoint> {
    let mut rev: Vec<PhysicalPoint> = pts.iter().copied().rev().collect();
    rev = trim_polyline_end(&rev, trim);
    rev.reverse();
    rev
}

#[allow(clippy::too_many_arguments)]
fn draw_arrow(
    start: PhysicalPoint,
    end: PhysicalPoint,
    control: Option<PhysicalPoint>,
    color: Rgba,
    thickness: f32,
    style: ArrowStyle,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let dx = (end.x - start.x) as f32;
    let dy = (end.y - start.y) as f32;
    let len = dx.hypot(dy);
    if len < 4.0 && control.is_none() {
        return;
    }
    let base_ux = if len > 0.5 { dx / len } else { 1.0 };
    let base_uy = if len > 0.5 { dy / len } else { 0.0 };

    // 起点与终点的切向单位向量（直线时与弦方向一致，曲线时沿二次贝塞尔端点切线方向）。
    let (ux0, uy0, ux1, uy1) = if let Some(c) = control {
        let sdx = (c.x - start.x) as f32;
        let sdy = (c.y - start.y) as f32;
        let slen = sdx.hypot(sdy);
        let (u0x, u0y) = if slen > 1.0 {
            (sdx / slen, sdy / slen)
        } else {
            (base_ux, base_uy)
        };
        let edx = (end.x - c.x) as f32;
        let edy = (end.y - c.y) as f32;
        let elen = edx.hypot(edy);
        let (u1x, u1y) = if elen > 1.0 {
            (edx / elen, edy / elen)
        } else {
            (base_ux, base_uy)
        };
        (u0x, u0y, u1x, u1y)
    } else {
        (base_ux, base_uy, base_ux, base_uy)
    };

    let head = (thickness * 3.6).clamp(14.0, 56.0);
    let wing = head * 0.56;

    if let Some(c) = control {
        let curve_pts = sample_quad_bezier(start, c, end);
        match style {
            ArrowStyle::Tapered => {
                let shaft = trim_polyline_end(&curve_pts, head * 0.72);
                let w0 = (thickness * 0.25).max(1.2);
                let w1 = thickness * 1.15;
                let total_segs = shaft.len().saturating_sub(1).max(1) as f32;
                for (i, w) in shaft.windows(2).enumerate() {
                    let t0 = i as f32 / total_segs;
                    let t1 = (i + 1) as f32 / total_segs;
                    draw_tapered_shaft(
                        w[0],
                        w[1],
                        w0 + (w1 - w0) * t0,
                        w0 + (w1 - w0) * t1,
                        color,
                        bgra,
                        width,
                        height,
                        origin,
                        clip,
                    );
                }
                draw_filled_arrowhead(
                    end, ux1, uy1, head, wing, color, bgra, width, height, origin, clip,
                );
            }
            ArrowStyle::OpenSingle => {
                for w in curve_pts.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_open_arrowhead(
                    end, ux1, uy1, head, wing, color, thickness, bgra, width, height, origin, clip,
                );
            }
            ArrowStyle::OpenDouble => {
                for w in curve_pts.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_open_arrowhead(
                    end, ux1, uy1, head, wing, color, thickness, bgra, width, height, origin, clip,
                );
                draw_open_arrowhead(
                    start, -ux0, -uy0, head, wing, color, thickness, bgra, width, height, origin,
                    clip,
                );
            }
            ArrowStyle::FilledSingle => {
                let shaft = trim_polyline_end(&curve_pts, head * 0.7);
                for w in shaft.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_filled_arrowhead(
                    end, ux1, uy1, head, wing, color, bgra, width, height, origin, clip,
                );
            }
            ArrowStyle::FilledDouble => {
                let shaft =
                    trim_polyline_start(&trim_polyline_end(&curve_pts, head * 0.7), head * 0.7);
                for w in shaft.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_filled_arrowhead(
                    end, ux1, uy1, head, wing, color, bgra, width, height, origin, clip,
                );
                draw_filled_arrowhead(
                    start, -ux0, -uy0, head, wing, color, bgra, width, height, origin, clip,
                );
            }
            ArrowStyle::Dimension => {
                for w in curve_pts.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_end_bar(
                    start, ux0, uy0, wing, color, thickness, bgra, width, height, origin, clip,
                );
                draw_end_bar(
                    end, ux1, uy1, wing, color, thickness, bgra, width, height, origin, clip,
                );
            }
            ArrowStyle::DimensionArrow => {
                for w in curve_pts.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_open_arrowhead(
                    end,
                    ux1,
                    uy1,
                    head * 0.85,
                    wing * 0.85,
                    color,
                    thickness,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
                draw_open_arrowhead(
                    start,
                    -ux0,
                    -uy0,
                    head * 0.85,
                    wing * 0.85,
                    color,
                    thickness,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
                draw_end_bar(
                    start, ux0, uy0, wing, color, thickness, bgra, width, height, origin, clip,
                );
                draw_end_bar(
                    end, ux1, uy1, wing, color, thickness, bgra, width, height, origin, clip,
                );
            }
        }
        return;
    }

    let ux = base_ux;
    let uy = base_uy;

    match style {
        ArrowStyle::Tapered => {
            // 锥形渐变箭头：尾部纤细，向箭头处线性加粗，末端接实心三角箭头。
            let shaft_end = PhysicalPoint::new(
                (end.x as f32 - ux * head * 0.75).round() as i32,
                (end.y as f32 - uy * head * 0.75).round() as i32,
            );
            draw_tapered_shaft(
                start,
                shaft_end,
                (thickness * 0.25).max(1.2),
                thickness * 1.15,
                color,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_filled_arrowhead(
                end, ux, uy, head, wing, color, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::OpenSingle => {
            draw_segment(
                start, end, color, thickness, bgra, width, height, origin, clip,
            );
            draw_open_arrowhead(
                end, ux, uy, head, wing, color, thickness, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::OpenDouble => {
            draw_segment(
                start, end, color, thickness, bgra, width, height, origin, clip,
            );
            draw_open_arrowhead(
                end, ux, uy, head, wing, color, thickness, bgra, width, height, origin, clip,
            );
            draw_open_arrowhead(
                start, -ux, -uy, head, wing, color, thickness, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::FilledSingle => {
            let shaft_end = PhysicalPoint::new(
                (end.x as f32 - ux * head * 0.7).round() as i32,
                (end.y as f32 - uy * head * 0.7).round() as i32,
            );
            draw_segment(
                start, shaft_end, color, thickness, bgra, width, height, origin, clip,
            );
            draw_filled_arrowhead(
                end, ux, uy, head, wing, color, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::FilledDouble => {
            let s0 = PhysicalPoint::new(
                (start.x as f32 + ux * head * 0.7).round() as i32,
                (start.y as f32 + uy * head * 0.7).round() as i32,
            );
            let s1 = PhysicalPoint::new(
                (end.x as f32 - ux * head * 0.7).round() as i32,
                (end.y as f32 - uy * head * 0.7).round() as i32,
            );
            draw_segment(s0, s1, color, thickness, bgra, width, height, origin, clip);
            draw_filled_arrowhead(
                end, ux, uy, head, wing, color, bgra, width, height, origin, clip,
            );
            draw_filled_arrowhead(
                start, -ux, -uy, head, wing, color, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::Dimension => {
            draw_segment(
                start, end, color, thickness, bgra, width, height, origin, clip,
            );
            draw_end_bar(
                start, ux, uy, wing, color, thickness, bgra, width, height, origin, clip,
            );
            draw_end_bar(
                end, ux, uy, wing, color, thickness, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::DimensionArrow => {
            draw_segment(
                start, end, color, thickness, bgra, width, height, origin, clip,
            );
            draw_open_arrowhead(
                end,
                ux,
                uy,
                head * 0.85,
                wing * 0.85,
                color,
                thickness,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_open_arrowhead(
                start,
                -ux,
                -uy,
                head * 0.85,
                wing * 0.85,
                color,
                thickness,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_end_bar(
                start, ux, uy, wing, color, thickness, bgra, width, height, origin, clip,
            );
            draw_end_bar(
                end, ux, uy, wing, color, thickness, bgra, width, height, origin, clip,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_open_arrowhead(
    tip: PhysicalPoint,
    ux: f32,
    uy: f32,
    head: f32,
    wing: f32,
    color: Rgba,
    thickness: f32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let bx = tip.x as f32 - ux * head;
    let by = tip.y as f32 - uy * head;
    let left = PhysicalPoint::new(
        (bx - uy * wing).round() as i32,
        (by + ux * wing).round() as i32,
    );
    let right = PhysicalPoint::new(
        (bx + uy * wing).round() as i32,
        (by - ux * wing).round() as i32,
    );
    draw_segment(
        tip, left, color, thickness, bgra, width, height, origin, clip,
    );
    draw_segment(
        tip, right, color, thickness, bgra, width, height, origin, clip,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_end_bar(
    pt: PhysicalPoint,
    ux: f32,
    uy: f32,
    half_len: f32,
    color: Rgba,
    thickness: f32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let a = PhysicalPoint::new(
        (pt.x as f32 - uy * half_len).round() as i32,
        (pt.y as f32 + ux * half_len).round() as i32,
    );
    let b = PhysicalPoint::new(
        (pt.x as f32 + uy * half_len).round() as i32,
        (pt.y as f32 - ux * half_len).round() as i32,
    );
    draw_segment(a, b, color, thickness, bgra, width, height, origin, clip);
}

#[allow(clippy::too_many_arguments)]
fn draw_filled_arrowhead(
    tip: PhysicalPoint,
    ux: f32,
    uy: f32,
    head: f32,
    wing: f32,
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let tx = (tip.x - origin.x) as f32;
    let ty = (tip.y - origin.y) as f32;
    let bx = tx - ux * head;
    let by = ty - uy * head;
    let lx = bx - uy * wing;
    let ly = by + ux * wing;
    let rx = bx + uy * wing;
    let ry = by - ux * wing;

    let x0 = tx.min(lx).min(rx).floor() as i32 - 1;
    let y0 = ty.min(ly).min(ry).floor() as i32 - 1;
    let x1 = tx.max(lx).max(rx).ceil() as i32 + 1;
    let y1 = ty.max(ly).max(ry).ceil() as i32 + 1;

    for py in y0..=y1 {
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let s1 = edge_fn(tx, ty, lx, ly, fx, fy);
            let s2 = edge_fn(lx, ly, rx, ry, fx, fy);
            let s3 = edge_fn(rx, ry, tx, ty, fx, fy);
            let inside =
                (s1 >= 0.0 && s2 >= 0.0 && s3 >= 0.0) || (s1 <= 0.0 && s2 <= 0.0 && s3 <= 0.0);
            if inside {
                put_pixel(bgra, width, height, px, py, color, 1.0, clip, origin);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tapered_shaft(
    a: PhysicalPoint,
    b: PhysicalPoint,
    w_start: f32,
    w_end: f32,
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let ax = (a.x - origin.x) as f32;
    let ay = (a.y - origin.y) as f32;
    let bx = (b.x - origin.x) as f32;
    let by = (b.y - origin.y) as f32;
    let max_r = w_start.max(w_end) * 0.5 + 2.0;
    let x0 = (ax.min(bx) - max_r).floor() as i32;
    let y0 = (ay.min(by) - max_r).floor() as i32;
    let x1 = (ax.max(bx) + max_r).ceil() as i32;
    let y1 = (ay.max(by) + max_r).ceil() as i32;
    let vx = bx - ax;
    let vy = by - ay;
    let len_sq = vx * vx + vy * vy;

    for py in y0..=y1 {
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let t = if len_sq > 0.0001 {
                (((fx - ax) * vx + (fy - ay) * vy) / len_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let half = (w_start + (w_end - w_start) * t) * 0.5;
            let dist = (fx - (ax + vx * t)).hypot(fy - (ay + vy * t)) - half;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                put_pixel(bgra, width, height, px, py, color, cov, clip, origin);
            }
        }
    }
}

#[inline]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

pub(super) use pureshot_ui::canvas::draw_mosaic_annotation;

/// 文字背景外扩与下划线相对字号的比例，软件与 D2D 两条渲染路径共用同一套几何。
const TEXT_BG_PAD_X_RATIO: f32 = 0.18;
const TEXT_BG_PAD_Y_RATIO: f32 = 0.10;
const TEXT_UNDERLINE_INSET_RATIO: f32 = 0.08;
const TEXT_UNDERLINE_THICKNESS_RATIO: f32 = 0.07;

/// 计算文字背景矩形：以文字可视区域 `pos` + `(text_w, text_h)` 为基准四周外扩，
/// 水平/垂直外扩至少 1px。
pub(super) fn text_background_rect(
    pos: PhysicalPoint,
    text_w: i32,
    text_h: i32,
    font_size: u32,
) -> PhysicalRect {
    let pad_x = ((font_size as f32 * TEXT_BG_PAD_X_RATIO).round() as i32).max(1);
    let pad_y = ((font_size as f32 * TEXT_BG_PAD_Y_RATIO).round() as i32).max(1);
    let w = text_w.max(0);
    let h = text_h.max(0);
    PhysicalRect::from_ltrb(
        pos.x - pad_x,
        pos.y - pad_y,
        pos.x + w + pad_x,
        pos.y + h + pad_y,
    )
}

/// 计算文字下划线矩形：位于文字可视区域底部内侧，宽度覆盖文字可视宽度，厚度至少 1px。
pub(super) fn text_underline_rect(
    pos: PhysicalPoint,
    text_w: i32,
    text_h: i32,
    font_size: u32,
) -> PhysicalRect {
    let inset = ((font_size as f32 * TEXT_UNDERLINE_INSET_RATIO).round() as i32).max(1);
    let thickness = ((font_size as f32 * TEXT_UNDERLINE_THICKNESS_RATIO).round() as i32).max(1);
    let w = text_w.max(0);
    let top = pos.y + text_h.max(0) - inset;
    PhysicalRect::from_ltrb(pos.x, top, pos.x + w, top + thickness)
}

/// 在目标画布（遵守 `clip` 与 alpha 混合）内填充纯色矩形。
#[allow(clippy::too_many_arguments)]
fn fill_rect_clipped(
    rect: PhysicalRect,
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    if rect.width == 0 || rect.height == 0 || color.a == 0 || width == 0 || height == 0 {
        return;
    }
    let x0 = rect.x.saturating_sub(origin.x);
    let y0 = rect.y.saturating_sub(origin.y);
    let rw = rect.width.min(i32::MAX as u32) as i32;
    let rh = rect.height.min(i32::MAX as u32) as i32;
    let mut px0 = x0.max(0);
    let mut py0 = y0.max(0);
    let mut px1 = x0.saturating_add(rw).min(width as i32);
    let mut py1 = y0.saturating_add(rh).min(height as i32);
    if let Some(cl) = clip {
        px0 = px0.max(cl.x.saturating_sub(origin.x));
        py0 = py0.max(cl.y.saturating_sub(origin.y));
        px1 = px1.min(cl.right().saturating_sub(origin.x));
        py1 = py1.min(cl.bottom().saturating_sub(origin.y));
    }
    if px1 <= px0 || py1 <= py0 {
        return;
    }
    for py in py0..py1 {
        for px in px0..px1 {
            put_pixel(bgra, width, height, px, py, color, 1.0, clip, origin);
        }
    }
}

/// 借助 DirectWrite 离屏灰度抗锯齿渲染中文/英文/罗马数字文本，并生成平滑自适应圆形描边。
/// 绘制顺序固定为：背景矩形 → 描边 halo → 正文 → 下划线。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_text_label(
    pos: PhysicalPoint,
    text: &str,
    color: Rgba,
    font_size: u32,
    bold: bool,
    italic: bool,
    outline: bool,
    background: Option<Rgba>,
    underline: bool,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    // 正文和 halo 都继承标注 alpha；完全透明时不得留下软件 halo。
    if text.is_empty() || color.a == 0 {
        return;
    }
    let Some((mask, mw, mh)) = rasterize_text_mask(text, font_size as i32, bold, italic, false)
    else {
        return;
    };
    let lx = pos.x - origin.x;
    let ly = pos.y - origin.y;

    if let Some(bg) = background {
        let bg_rect = text_background_rect(pos, mw as i32, mh as i32, font_size);
        fill_rect_clipped(bg_rect, bg, bgra, width, height, origin, clip);
    }

    if outline {
        let halo = text_label_halo_color(color, 0xCC, 0xDC);
        let radius = ((font_size as f32 * 0.065).round() as i32).clamp(1, 4);
        let (halo_mask, hw, hh) = dilate_circular_mask(&mask, mw, mh, radius);
        blit_mask(
            &halo_mask,
            hw,
            hh,
            lx - radius,
            ly - radius,
            halo,
            bgra,
            width,
            height,
            clip,
            origin,
        );
    }
    blit_mask(
        &mask, mw, mh, lx, ly, color, bgra, width, height, clip, origin,
    );
    if underline {
        let ul_rect = text_underline_rect(pos, mw as i32, mh as i32, font_size);
        fill_rect_clipped(ul_rect, color, bgra, width, height, origin, clip);
    }
}

/// 标签：圆点（跟随标注色）＋三角尾巴＋圆角框（独立底色）＋居中正文（跟随标注色）。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_label_annotation(
    dot: PhysicalPoint,
    text: &str,
    color: Rgba,
    box_color: Rgba,
    font_px: u32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    if text.is_empty() {
        return;
    }
    let measure = |text: &str, px: i32, bold: bool, italic: bool| {
        measure_canvas_text_metrics_px(text, px, bold, italic)
    };
    let geometry = label_geometry(dot, text, font_px, &measure);
    draw_shape_rect(
        geometry.box_rect,
        box_color,
        0.0,
        LineStyle::Solid,
        true,
        LABEL_BOX_RADIUS,
        bgra,
        width,
        height,
        origin,
        clip,
    );
    fill_triangle_aa(&geometry.tail, box_color, bgra, width, height, origin, clip);
    fill_circle_clipped(
        bgra,
        width,
        height,
        (dot.x - origin.x) as f32,
        (dot.y - origin.y) as f32,
        LABEL_DOT_RADIUS as f32,
        color,
        clip,
        origin,
    );
    let Some((mask, mw, mh)) = rasterize_text_mask(text, font_px as i32, false, false, false)
    else {
        return;
    };
    blit_mask(
        &mask,
        mw,
        mh,
        geometry.text.x - origin.x,
        geometry.text.y - origin.y,
        color,
        bgra,
        width,
        height,
        clip,
        origin,
    );
}

/// 4×4 超采样填充三角形，用于标签尾巴这种小尺寸斜边，避免软件路径出现锯齿台阶。
#[allow(clippy::too_many_arguments)]
fn fill_triangle_aa(
    tri: &[PhysicalPoint; 3],
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let xs = tri.map(|p| (p.x - origin.x) as f32);
    let ys = tri.map(|p| (p.y - origin.y) as f32);
    let x0 = xs.iter().copied().fold(f32::INFINITY, f32::min).floor() as i32;
    let y0 = ys.iter().copied().fold(f32::INFINITY, f32::min).floor() as i32;
    let x1 = xs.iter().copied().fold(f32::NEG_INFINITY, f32::max).ceil() as i32;
    let y1 = ys.iter().copied().fold(f32::NEG_INFINITY, f32::max).ceil() as i32;
    const SUB: i32 = 4;
    for py in y0..=y1 {
        for px in x0..=x1 {
            let mut hits = 0u32;
            for sy in 0..SUB {
                for sx in 0..SUB {
                    let fx = px as f32 + (sx as f32 + 0.5) / SUB as f32;
                    let fy = py as f32 + (sy as f32 + 0.5) / SUB as f32;
                    let s1 = edge_fn(xs[0], ys[0], xs[1], ys[1], fx, fy);
                    let s2 = edge_fn(xs[1], ys[1], xs[2], ys[2], fx, fy);
                    let s3 = edge_fn(xs[2], ys[2], xs[0], ys[0], fx, fy);
                    if (s1 >= 0.0 && s2 >= 0.0 && s3 >= 0.0)
                        || (s1 <= 0.0 && s2 <= 0.0 && s3 <= 0.0)
                    {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                put_pixel(
                    bgra,
                    width,
                    height,
                    px,
                    py,
                    color,
                    hits as f32 / (SUB * SUB) as f32,
                    clip,
                    origin,
                );
            }
        }
    }
}

/// 生成单次均匀的圆形膨胀描边遮罩，避免 4 方向叠加导致的重影与大字号断边。
fn dilate_circular_mask(mask: &[u8], mw: usize, mh: usize, radius: i32) -> (Vec<u8>, usize, usize) {
    let r = radius.max(1) as usize;
    let ow = mw + r * 2;
    let oh = mh + r * 2;
    let mut out = vec![0u8; ow * oh];
    let rf = radius as f32;
    let mut kernel: Vec<(i32, i32, f32)> = Vec::new();
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let d = ((dx * dx + dy * dy) as f32).sqrt();
            if d <= rf + 0.35 {
                let w = ((rf + 0.35 - d) / 0.85).clamp(0.0, 1.0);
                kernel.push((dx, dy, w));
            }
        }
    }

    for sy in 0..mh {
        let row = sy * mw;
        for sx in 0..mw {
            let src = mask[row + sx];
            if src == 0 {
                continue;
            }
            let cx = sx as i32 + radius;
            let cy = sy as i32 + radius;
            for &(dx, dy, w) in &kernel {
                let val = ((src as f32 * w).round() as u32).min(255) as u8;
                let idx = (cy + dy) as usize * ow + (cx + dx) as usize;
                if val > out[idx] {
                    out[idx] = val;
                }
            }
        }
    }
    (out, ow, oh)
}

#[allow(clippy::too_many_arguments)]
fn draw_centered_gdi_text(
    center: PhysicalPoint,
    text: &str,
    circle_size: u32,
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let char_count = text.chars().count().max(1) as f32;
    let font_px = ((circle_size as f32 * 0.56) / (1.0 + (char_count - 1.0) * 0.32))
        .round()
        .clamp(11.0, 48.0) as i32;
    let Some((mask, mw, mh)) = rasterize_text_mask(text, font_px, true, false, true) else {
        return;
    };
    let lx = center.x - origin.x - mw as i32 / 2;
    let ly = center.y - origin.y - mh as i32 / 2;
    blit_mask(
        &mask, mw, mh, lx, ly, color, bgra, width, height, clip, origin,
    );
}

#[allow(clippy::too_many_arguments)]
fn blit_mask(
    mask: &[u8],
    mw: usize,
    mh: usize,
    lx: i32,
    ly: i32,
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    clip: Option<PhysicalRect>,
    origin: PhysicalPoint,
) {
    for y in 0..mh {
        for x in 0..mw {
            let alpha = mask[y * mw + x];
            if alpha > 0 {
                put_pixel(
                    bgra,
                    width,
                    height,
                    lx + x as i32,
                    ly + y as i32,
                    color,
                    alpha as f32 / 255.0,
                    clip,
                    origin,
                );
            }
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn put_pixel(
    bgra: &mut [u8],
    width: usize,
    height: usize,
    x: i32,
    y: i32,
    c: Rgba,
    alpha_scale: f32,
    clip: Option<PhysicalRect>,
    origin: PhysicalPoint,
) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    if let Some(cl) = clip {
        if !cl.contains(PhysicalPoint::new(origin.x + x, origin.y + y)) {
            return;
        }
    }
    let a = ((c.a as f32) * alpha_scale).round().clamp(0.0, 255.0) as u32;
    if a == 0 {
        return;
    }
    let idx = (y as usize * width + x as usize) * 4;
    if a == 255 {
        bgra[idx] = c.b;
        bgra[idx + 1] = c.g;
        bgra[idx + 2] = c.r;
        bgra[idx + 3] = 255;
    } else {
        let inv = 255 - a;
        bgra[idx] = ((c.b as u32 * a + bgra[idx] as u32 * inv) / 255) as u8;
        bgra[idx + 1] = ((c.g as u32 * a + bgra[idx + 1] as u32 * inv) / 255) as u8;
        bgra[idx + 2] = ((c.r as u32 * a + bgra[idx + 2] as u32 * inv) / 255) as u8;
        bgra[idx + 3] = 255;
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_circle_clipped(
    bgra: &mut [u8],
    width: usize,
    height: usize,
    cx: f32,
    cy: f32,
    r: f32,
    c: Rgba,
    clip: Option<PhysicalRect>,
    origin: PhysicalPoint,
) {
    let x0 = (cx - r - 1.0).floor() as i32;
    let y0 = (cy - r - 1.0).floor() as i32;
    let x1 = (cx + r + 1.0).ceil() as i32;
    let y1 = (cy + r + 1.0).ceil() as i32;
    for py in y0..=y1 {
        for px in x0..=x1 {
            let d = (px as f32 + 0.5 - cx).hypot(py as f32 + 0.5 - cy) - r;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                put_pixel(bgra, width, height, px, py, c, cov, clip, origin);
            }
        }
    }
}

/// 按给定虚线模式沿线段切分绘制，返回末端累计相位供折线/矩形连续衔接。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_styled_segment(
    a: PhysicalPoint,
    b: PhysicalPoint,
    color: Rgba,
    thickness: f32,
    style: LineStyle,
    start_phase: f32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) -> f32 {
    let pattern = style.pattern();
    let dx = (b.x - a.x) as f32;
    let dy = (b.y - a.y) as f32;
    let seg_len = dx.hypot(dy);
    if seg_len < 0.5 {
        return start_phase;
    }
    if pattern.is_empty() {
        draw_segment(a, b, color, thickness, bgra, width, height, origin, clip);
        return start_phase + seg_len;
    }

    let unit = thickness.max(2.0);
    let period: f32 = pattern.iter().sum::<f32>() * unit;
    let ux = dx / seg_len;
    let uy = dy / seg_len;

    let mut pos = 0.0f32;
    while pos < seg_len {
        let mut p = (start_phase + pos).rem_euclid(period);
        let mut draw = true;
        let mut rem_in_run = period;
        for &mult in pattern {
            let run_len = mult * unit;
            if p < run_len {
                rem_in_run = run_len - p;
                break;
            }
            p -= run_len;
            draw = !draw;
        }

        let step = rem_in_run.min(seg_len - pos).max(0.5);
        if draw {
            let p0 = PhysicalPoint::new(
                (a.x as f32 + ux * pos).round() as i32,
                (a.y as f32 + uy * pos).round() as i32,
            );
            let p1 = PhysicalPoint::new(
                (a.x as f32 + ux * (pos + step)).round() as i32,
                (a.y as f32 + uy * (pos + step)).round() as i32,
            );
            draw_segment(p0, p1, color, thickness, bgra, width, height, origin, clip);
        }
        pos += step;
    }

    start_phase + seg_len
}

#[allow(clippy::too_many_arguments)]
fn draw_segment(
    a: PhysicalPoint,
    b: PhysicalPoint,
    color: Rgba,
    thickness: f32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let ax = (a.x - origin.x) as f32;
    let ay = (a.y - origin.y) as f32;
    let bx = (b.x - origin.x) as f32;
    let by = (b.y - origin.y) as f32;
    let half = thickness * 0.5;
    let x0 = (ax.min(bx) - half - 2.0).floor() as i32;
    let y0 = (ay.min(by) - half - 2.0).floor() as i32;
    let x1 = (ax.max(bx) + half + 2.0).ceil() as i32;
    let y1 = (ay.max(by) + half + 2.0).ceil() as i32;
    let vx = bx - ax;
    let vy = by - ay;
    let len_sq = vx * vx + vy * vy;

    for py in y0..=y1 {
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let t = if len_sq > 0.0001 {
                (((fx - ax) * vx + (fy - ay) * vy) / len_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let dist = (fx - (ax + vx * t)).hypot(fy - (ay + vy * t)) - half;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                put_pixel(bgra, width, height, px, py, color, cov, clip, origin);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ellipse(
    rect: PhysicalRect,
    color: Rgba,
    thickness: f32,
    style: LineStyle,
    filled: bool,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let rx = (rect.width as f32 * 0.5).max(1.0);
    let ry = (rect.height as f32 * 0.5).max(1.0);
    let cx = rect.x as f32 + rx;
    let cy = rect.y as f32 + ry;

    if filled || style == LineStyle::Solid {
        let lcx = cx - origin.x as f32;
        let lcy = cy - origin.y as f32;
        let half = thickness * 0.5;
        let pad = if filled { 2.0 } else { half + 2.0 };
        let x0 = (lcx - rx - pad).floor() as i32;
        let y0 = (lcy - ry - pad).floor() as i32;
        let x1 = (lcx + rx + pad).ceil() as i32;
        let y1 = (lcy + ry + pad).ceil() as i32;

        for py in y0..=y1 {
            for px in x0..=x1 {
                let nx = (px as f32 + 0.5 - lcx) / rx;
                let ny = (py as f32 + 0.5 - lcy) / ry;
                let norm = nx.hypot(ny);
                if norm < 0.0001 {
                    if filled {
                        put_pixel(bgra, width, height, px, py, color, 1.0, clip, origin);
                    }
                    continue;
                }
                let gx = nx / rx;
                let gy = ny / ry;
                let signed = (norm - 1.0) / gx.hypot(gy);
                let cov = if filled {
                    (0.5 - signed).clamp(0.0, 1.0)
                } else {
                    (half + 0.5 - signed.abs()).clamp(0.0, 1.0)
                };
                if cov > 0.0 {
                    put_pixel(bgra, width, height, px, py, color, cov, clip, origin);
                }
            }
        }
        return;
    }

    let steps = ((rx + ry) * 0.6).clamp(36.0, 180.0) as usize;
    let mut phase = 0.0f32;
    let mut prev = PhysicalPoint::new((cx + rx).round() as i32, cy.round() as i32);
    for i in 1..=steps {
        let theta = std::f32::consts::TAU * (i as f32 / steps as f32);
        let next = PhysicalPoint::new(
            (cx + theta.cos() * rx).round() as i32,
            (cy + theta.sin() * ry).round() as i32,
        );
        phase = draw_styled_segment(
            prev, next, color, thickness, style, phase, bgra, width, height, origin, clip,
        );
        prev = next;
    }
}

#[cfg(test)]
mod tests {
    use pureshot_ui::canvas::{HIGHLIGHT_DEFAULT_OPACITY, TEXT_BACKGROUND_COLOR};

    use super::*;

    fn solid_bgra(width: usize, height: usize, color: Rgba) -> Vec<u8> {
        let mut out = Vec::with_capacity(width * height * 4);
        for _ in 0..width * height {
            out.extend_from_slice(&[color.b, color.g, color.r, 0xFF]);
        }
        out
    }

    fn read_pixel(pixels: &[u8], width: usize, x: i32, y: i32) -> [u8; 4] {
        let idx = (y as usize * width + x as usize) * 4;
        [
            pixels[idx],
            pixels[idx + 1],
            pixels[idx + 2],
            pixels[idx + 3],
        ]
    }

    #[test]
    fn text_geometry_helpers_match_fixed_formula() {
        let pos = PhysicalPoint::new(100, 200);

        // font_size = 40: pad_x = round(7.2) = 7, pad_y = round(4.0) = 4,
        // inset = round(3.2) = 3, thickness = round(2.8) = 3。
        assert_eq!(
            text_background_rect(pos, 80, 40, 40),
            PhysicalRect::new(93, 196, 94, 48)
        );
        assert_eq!(
            text_underline_rect(pos, 80, 40, 40),
            PhysicalRect::new(100, 237, 80, 3)
        );

        // font_size = 10: pad_x = round(1.8) = 2, pad_y = round(1.0) = 1,
        // inset = round(0.8) = 1, thickness = round(0.7) = 1。
        assert_eq!(
            text_background_rect(pos, 80, 40, 10),
            PhysicalRect::new(98, 199, 84, 42)
        );
        assert_eq!(
            text_underline_rect(pos, 80, 40, 10),
            PhysicalRect::new(100, 239, 80, 1)
        );

        // 极小字号：所有外扩与厚度保底 1px。
        assert_eq!(
            text_background_rect(pos, 0, 0, 2),
            PhysicalRect::new(99, 199, 2, 2)
        );
        assert_eq!(
            text_underline_rect(pos, 10, 10, 2),
            PhysicalRect::new(100, 209, 10, 1)
        );
    }

    #[test]
    fn default_text_label_keeps_pixels_outside_mask_unchanged() {
        let width = 240usize;
        let height = 160usize;
        let base = Rgba::new(0x10, 0x20, 0x30, 0xFF);
        let pos = PhysicalPoint::new(40, 40);
        let origin = PhysicalPoint::new(0, 0);
        let font_size = 40u32;
        let text = "A";
        let (_, mw, mh) = rasterize_text_mask(text, font_size as i32, false, false, false)
            .expect("DirectWrite mask should rasterize");

        let mut pixels = solid_bgra(width, height, base);
        draw_text_label(
            pos,
            text,
            Rgba::new(0xFF, 0x00, 0x00, 0xFF),
            font_size,
            false,
            false,
            false,
            None,
            false,
            &mut pixels,
            width,
            height,
            origin,
            None,
        );

        for yy in 0..height as i32 {
            for xx in 0..width as i32 {
                let inside_mask =
                    xx >= pos.x && xx < pos.x + mw as i32 && yy >= pos.y && yy < pos.y + mh as i32;
                if !inside_mask {
                    assert_eq!(
                        read_pixel(&pixels, width, xx, yy),
                        [base.b, base.g, base.r, 0xFF],
                        "default flags changed pixel outside text mask at ({xx}, {yy})"
                    );
                }
            }
        }
    }

    #[test]
    fn text_background_fills_padded_area_and_respects_clip() {
        let width = 240usize;
        let height = 160usize;
        let base = Rgba::new(0x10, 0x20, 0x30, 0xFF);
        let bg = Rgba::new(0x11, 0x22, 0x33, 0xFF);
        let text_color = Rgba::new(0xFF, 0x00, 0x00, 0xFF);
        let pos = PhysicalPoint::new(40, 40);
        let origin = PhysicalPoint::new(0, 0);
        let font_size = 40u32;
        let text = "A";
        let (mask, mw, mh) = rasterize_text_mask(text, font_size as i32, false, false, false)
            .expect("DirectWrite mask should rasterize");
        let bg_rect = text_background_rect(pos, mw as i32, mh as i32, font_size);
        assert!(bg_rect.x > 0 && bg_rect.y > 0);
        assert!(bg_rect.right() < width as i32 && bg_rect.bottom() < height as i32);
        let probe_x = bg_rect.right() - 1;
        let probe_y = bg_rect.bottom() - 1;

        // 关闭背景：外扩 padding 区域保持底色。
        let mut off = solid_bgra(width, height, base);
        draw_text_label(
            pos, text, text_color, font_size, false, false, false, None, false, &mut off, width,
            height, origin, None,
        );
        assert_eq!(
            read_pixel(&off, width, probe_x, probe_y),
            [base.b, base.g, base.r, 0xFF]
        );

        // 开启背景：外扩区域填充背景色，背景矩形外保持底色，正文仍为正文色。
        let mut on = solid_bgra(width, height, base);
        draw_text_label(
            pos,
            text,
            text_color,
            font_size,
            false,
            false,
            false,
            Some(bg),
            false,
            &mut on,
            width,
            height,
            origin,
            None,
        );
        assert_eq!(
            read_pixel(&on, width, probe_x, probe_y),
            [bg.b, bg.g, bg.r, 0xFF]
        );
        assert_eq!(
            read_pixel(&on, width, bg_rect.x - 1, bg_rect.y - 1),
            [base.b, base.g, base.r, 0xFF]
        );
        let solid = (0..mh)
            .flat_map(|y| (0..mw).map(move |x| (x, y)))
            .find(|&(x, y)| mask[y * mw + x] == 255)
            .expect("mask should contain an opaque glyph pixel");
        assert_eq!(
            read_pixel(&on, width, pos.x + solid.0 as i32, pos.y + solid.1 as i32),
            [text_color.b, text_color.g, text_color.r, 0xFF]
        );

        // 共享默认背景常量（半透明 0xCC）按现有 put_pixel 混合公式合成。
        let mut default_bg = solid_bgra(width, height, base);
        draw_text_label(
            pos,
            text,
            text_color,
            font_size,
            false,
            false,
            false,
            Some(TEXT_BACKGROUND_COLOR),
            false,
            &mut default_bg,
            width,
            height,
            origin,
            None,
        );
        let a = TEXT_BACKGROUND_COLOR.a as u32;
        let inv = 255 - a;
        let expected_bg = [
            ((TEXT_BACKGROUND_COLOR.b as u32 * a + base.b as u32 * inv) / 255) as u8,
            ((TEXT_BACKGROUND_COLOR.g as u32 * a + base.g as u32 * inv) / 255) as u8,
            ((TEXT_BACKGROUND_COLOR.r as u32 * a + base.r as u32 * inv) / 255) as u8,
            0xFF,
        ];
        assert_eq!(
            read_pixel(&default_bg, width, probe_x, probe_y),
            expected_bg
        );

        // clip 外背景不得泄漏；clip 内正文 mask 外的区域仍填充背景色。
        let clip = PhysicalRect::new(pos.x - 2, pos.y - 2, 6, 6);
        let mut clipped = solid_bgra(width, height, base);
        draw_text_label(
            pos,
            text,
            text_color,
            font_size,
            false,
            false,
            false,
            Some(bg),
            false,
            &mut clipped,
            width,
            height,
            origin,
            Some(clip),
        );
        assert_eq!(
            read_pixel(&clipped, width, probe_x, probe_y),
            [base.b, base.g, base.r, 0xFF]
        );
        assert_eq!(
            read_pixel(&clipped, width, pos.x - 1, pos.y - 1),
            [bg.b, bg.g, bg.r, 0xFF]
        );
        assert_eq!(
            read_pixel(&clipped, width, pos.x - 3, pos.y - 1),
            [base.b, base.g, base.r, 0xFF]
        );
    }

    #[test]
    fn text_underline_draws_below_body_with_expected_color() {
        let width = 240usize;
        let height = 160usize;
        let base = Rgba::new(0x10, 0x20, 0x30, 0xFF);
        let color = Rgba::new(0xEE, 0x11, 0x22, 0xFF);
        let pos = PhysicalPoint::new(40, 40);
        let origin = PhysicalPoint::new(0, 0);
        let font_size = 40u32;
        let text = "A";
        let (mask, mw, mh) = rasterize_text_mask(text, font_size as i32, false, false, false)
            .expect("DirectWrite mask should rasterize");
        let ul = text_underline_rect(pos, mw as i32, mh as i32, font_size);
        let probe_x = ul.x;
        let y = ul.y;
        assert_eq!(
            mask[(y - pos.y) as usize * mw + (probe_x - pos.x) as usize],
            0,
            "probe column must not overlap glyph pixels"
        );

        // 关闭下划线：预期行保持底色。
        let mut off = solid_bgra(width, height, base);
        draw_text_label(
            pos, text, color, font_size, false, false, false, None, false, &mut off, width, height,
            origin, None,
        );
        assert_eq!(
            read_pixel(&off, width, probe_x, y),
            [base.b, base.g, base.r, 0xFF]
        );

        // 开启下划线：矩形整块为正文色，上下相邻行及左侧保持底色。
        let mut on = solid_bgra(width, height, base);
        draw_text_label(
            pos, text, color, font_size, false, false, false, None, true, &mut on, width, height,
            origin, None,
        );
        for yy in y..y + ul.height as i32 {
            for xx in ul.x..ul.right() {
                assert_eq!(
                    read_pixel(&on, width, xx, yy),
                    [color.b, color.g, color.r, 0xFF],
                    "underline pixel mismatch at ({xx}, {yy})"
                );
            }
        }
        assert_eq!(
            read_pixel(&on, width, probe_x, y - 1),
            [base.b, base.g, base.r, 0xFF]
        );
        assert_eq!(
            read_pixel(&on, width, probe_x, y + ul.height as i32),
            [base.b, base.g, base.r, 0xFF]
        );
        assert_eq!(
            read_pixel(&on, width, ul.x - 1, y),
            [base.b, base.g, base.r, 0xFF]
        );

        // 半透明正文色：下划线遵循 alpha 混合。
        let translucent = Rgba::new(0xEE, 0x11, 0x22, 0x80);
        let mut soft = solid_bgra(width, height, base);
        draw_text_label(
            pos,
            text,
            translucent,
            font_size,
            false,
            false,
            false,
            None,
            true,
            &mut soft,
            width,
            height,
            origin,
            None,
        );
        let a = translucent.a as u32;
        let inv = 255 - a;
        let expected = [
            ((translucent.b as u32 * a + base.b as u32 * inv) / 255) as u8,
            ((translucent.g as u32 * a + base.g as u32 * inv) / 255) as u8,
            ((translucent.r as u32 * a + base.r as u32 * inv) / 255) as u8,
            0xFF,
        ];
        assert_eq!(read_pixel(&soft, width, probe_x, y), expected);
    }

    #[test]
    fn spotlight_dims_outside_shape_and_keeps_inside_and_clip() {
        let width = 120usize;
        let height = 80usize;
        let base = Rgba::new(0x80, 0xA0, 0xC0, 0xFF);
        let origin = PhysicalPoint::new(0, 0);
        let rect = PhysicalRect::new(30, 20, 60, 40);
        let mut bgra = solid_bgra(width, height, base);
        let clip = PhysicalRect::new(10, 10, 100, 60);
        draw_spotlight(
            ShapeKind::Rect,
            rect,
            0.0,
            HIGHLIGHT_DEFAULT_OPACITY,
            &mut bgra,
            width,
            height,
            origin,
            Some(clip),
        );
        let inside = read_pixel(&bgra, width, 60, 40);
        assert_eq!(inside, [base.b, base.g, base.r, 0xFF], "形状内部保持原样");
        let outside = read_pixel(&bgra, width, 15, 15);
        let a = spotlight_dim_alpha(HIGHLIGHT_DEFAULT_OPACITY) as u32;
        assert_eq!(a, 0x80, "默认 50% 不透明度对应 0x80");
        let inv = 255 - a;
        let expected = [
            ((base.b as u32 * inv) / 255) as u8,
            ((base.g as u32 * inv) / 255) as u8,
            ((base.r as u32 * inv) / 255) as u8,
            0xFF,
        ];
        assert_eq!(outside, expected, "形状外部应叠加黑色半透明遮罩");
        let clipped = read_pixel(&bgra, width, 5, 5);
        assert_eq!(
            clipped,
            [base.b, base.g, base.r, 0xFF],
            "clip 外像素不得被遮罩改写"
        );

        // 椭圆聚光灯：中心保持原样、角落被压暗。
        let mut ellipse = solid_bgra(width, height, base);
        draw_spotlight(
            ShapeKind::Ellipse,
            PhysicalRect::new(20, 10, 80, 60),
            0.0,
            HIGHLIGHT_DEFAULT_OPACITY,
            &mut ellipse,
            width,
            height,
            origin,
            None,
        );
        assert_eq!(
            read_pixel(&ellipse, width, 60, 40),
            [base.b, base.g, base.r, 0xFF]
        );
        assert_eq!(read_pixel(&ellipse, width, 21, 11), expected);

        // 不透明度 100% 时外部完全变黑，5% 时仅轻微压暗。
        let mut opaque = solid_bgra(width, height, base);
        draw_spotlight(
            ShapeKind::Rect,
            rect,
            0.0,
            100,
            &mut opaque,
            width,
            height,
            origin,
            None,
        );
        assert_eq!(read_pixel(&opaque, width, 15, 15), [0, 0, 0, 0xFF]);
        let mut faint = solid_bgra(width, height, base);
        draw_spotlight(
            ShapeKind::Rect,
            rect,
            0.0,
            5,
            &mut faint,
            width,
            height,
            origin,
            None,
        );
        let faint_px = read_pixel(&faint, width, 15, 15);
        assert_ne!(faint_px, [base.b, base.g, base.r, 0xFF]);
        assert!(
            faint_px[0] > read_pixel(&bgra, width, 15, 15)[0],
            "较低不透明度应保留更多原像素"
        );
    }

    #[test]
    fn spotlight_union_keeps_all_regions_and_dims_outside_once() {
        let width = 140usize;
        let height = 80usize;
        let base = Rgba::new(0x80, 0xA0, 0xC0, 0xFF);
        let origin = PhysicalPoint::new(0, 0);
        let masks = [
            SpotlightMask {
                kind: ShapeKind::Rect,
                rect: PhysicalRect::new(10, 10, 40, 40),
                corner_radius: 0.0,
                opacity: 50,
            },
            SpotlightMask {
                kind: ShapeKind::Rect,
                rect: PhysicalRect::new(80, 10, 40, 40),
                corner_radius: 0.0,
                opacity: 80,
            },
        ];
        let mut bgra = solid_bgra(width, height, base);
        draw_spotlight_union(&masks, &mut bgra, width, height, origin, None);
        let original = [base.b, base.g, base.r, 0xFF];
        // 第一个高亮区域不得被后画的第二个遮罩覆盖。
        assert_eq!(read_pixel(&bgra, width, 30, 30), original);
        assert_eq!(read_pixel(&bgra, width, 100, 30), original);

        // 并集外只压暗一次，取最高的 80% 不透明度。
        let a = spotlight_dim_alpha(80) as u32;
        let inv = 255 - a;
        let expected = [
            ((base.b as u32 * inv) / 255) as u8,
            ((base.g as u32 * inv) / 255) as u8,
            ((base.r as u32 * inv) / 255) as u8,
            0xFF,
        ];
        assert_eq!(read_pixel(&bgra, width, 70, 70), expected);
        assert_eq!(read_pixel(&bgra, width, 70, 30), expected);
    }
}
