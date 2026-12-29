use pureshot_core::{PhysicalPoint, PhysicalRect};

use super::{MosaicEffect, StrokeMode};

/// 在调用方提供的 BGRA 缓冲上应用马赛克或可分离盒式模糊。
///
/// 调用前置条件沿用迁移前的内部约定，并与当前 app 配置一致：
/// - `strength` 为 4..=48；Brush 模式的 `brush_radius` 为有限的 3.0..=50.0；
/// - `width` 是每行 stride，`width`/`height` 均大于 0，`bgra` 必须包含完整的
///   `height` 行、每行 `width` 个像素的 BGRA 缓冲；
/// - 坐标与矩形尺寸不得让现有的 `PhysicalRect` 加减法溢出；
/// - `clip` 同时限制写入范围和参与块均值/模糊的源像素。需要与完整帧一致时，
///   调用方必须保证缓冲和 `clip` 覆盖整个 Rect，或 Brush 每个点的效果区域。
///
/// 本函数不负责恢复非法输入。
///
/// # Panics
/// 缓冲长度不足、数值超出支持范围或坐标运算溢出时，可能因索引或整数运算 panic；
/// 超范围输入不保证正常返回。
#[allow(clippy::too_many_arguments)]
pub fn draw_mosaic_annotation(
    mode: StrokeMode,
    rect: PhysicalRect,
    points: &[PhysicalPoint],
    brush_radius: f32,
    effect: MosaicEffect,
    strength: u32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    match mode {
        StrokeMode::Rect => match effect {
            MosaicEffect::Pixelate => {
                draw_mosaic_rect(rect, strength, bgra, width, height, origin, clip)
            }
            MosaicEffect::Blur => draw_blur_rect(rect, strength, bgra, width, height, origin, clip),
            other => draw_filter_rect(other, rect, strength, bgra, width, height, origin, clip),
        },
        StrokeMode::Brush => {
            let r = brush_radius.round().max(4.0) as i32;
            for &pt in points {
                let area = PhysicalRect::new(pt.x - r, pt.y - r, (r * 2) as u32, (r * 2) as u32);
                match effect {
                    MosaicEffect::Pixelate => {
                        draw_mosaic_rect(area, strength, bgra, width, height, origin, clip)
                    }
                    MosaicEffect::Blur => draw_blur_rect(
                        area,
                        (strength / 2).max(4),
                        bgra,
                        width,
                        height,
                        origin,
                        clip,
                    ),
                    other => {
                        draw_filter_rect(other, area, strength, bgra, width, height, origin, clip)
                    }
                }
            }
        }
    }
}

/// 逐像素滤镜（灰度/反色/浮雕/亮度），仅在 `rect ∩ clip` 内写回，不修改区域外字节。
///
/// - 灰度：按 `(77R + 150G + 29B) >> 8` 计算亮度，三通道写回灰度值；
/// - 反色：三通道各取 `255 - v`；
/// - 亮度：三通道各加 `strength * 4`（饱和到 255）；`strength` 取 4..=48；
/// - 浮雕：以 `(x-1, y-1)` 邻点（在区域内钳制）亮度差叠加 128，三通道同值，仍保留原 alpha。
///
/// 与马赛克/模糊对齐，输出像素 alpha 保留源像素原值（不强制不透明）。
#[allow(clippy::too_many_arguments)]
fn draw_filter_rect(
    effect: MosaicEffect,
    rect: PhysicalRect,
    strength: u32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let mut r = rect;
    if let Some(cl) = clip {
        let Some(inter) = r.intersect(&cl) else {
            return;
        };
        r = inter;
    }
    let lx0 = (r.x - origin.x).max(0);
    let ly0 = (r.y - origin.y).max(0);
    let lx1 = (r.right() - origin.x).min(width as i32);
    let ly1 = (r.bottom() - origin.y).min(height as i32);
    if lx1 <= lx0 || ly1 <= ly0 {
        return;
    }
    let rw = (lx1 - lx0) as usize;
    let rh = (ly1 - ly0) as usize;
    let offset = (ly0 as usize * width + lx0 as usize) * 4;
    let row_bytes = rw * 4;
    match effect {
        MosaicEffect::Grayscale => {
            for y in 0..rh {
                let row = offset + y * width * 4;
                for x in 0..rw {
                    let p = row + x * 4;
                    let (b, g, rr) = (bgra[p], bgra[p + 1], bgra[p + 2]);
                    let gray = ((77 * rr as u32 + 150 * g as u32 + 29 * b as u32) >> 8) as u8;
                    bgra[p] = gray;
                    bgra[p + 1] = gray;
                    bgra[p + 2] = gray;
                }
            }
        }
        MosaicEffect::Invert => {
            for y in 0..rh {
                let row = offset + y * width * 4;
                for x in 0..rw {
                    let p = row + x * 4;
                    bgra[p] = 255 - bgra[p];
                    bgra[p + 1] = 255 - bgra[p + 1];
                    bgra[p + 2] = 255 - bgra[p + 2];
                }
            }
        }
        MosaicEffect::Brightness => {
            let delta = strength.saturating_mul(4).min(255) as u8;
            for y in 0..rh {
                let row = offset + y * width * 4;
                for x in 0..rw {
                    let p = row + x * 4;
                    bgra[p] = bgra[p].saturating_add(delta);
                    bgra[p + 1] = bgra[p + 1].saturating_add(delta);
                    bgra[p + 2] = bgra[p + 2].saturating_add(delta);
                }
            }
        }
        MosaicEffect::Emboss => {
            // 先拷贝区域原始像素，邻点采样不受已写入结果影响。
            let mut src = vec![0u8; rw * rh * 4];
            for y in 0..rh {
                let s = offset + y * width * 4;
                src[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(&bgra[s..s + row_bytes]);
            }
            let luma_at = |x: usize, y: usize| -> i32 {
                let p = (y * rw + x) * 4;
                (77 * src[p + 2] as i32 + 150 * src[p + 1] as i32 + 29 * src[p] as i32) >> 8
            };
            for y in 0..rh {
                let row = offset + y * width * 4;
                for x in 0..rw {
                    let px = x.saturating_sub(1);
                    let py = y.saturating_sub(1);
                    let v = (128 + luma_at(x, y) - luma_at(px, py)).clamp(0, 255) as u8;
                    let p = row + x * 4;
                    bgra[p] = v;
                    bgra[p + 1] = v;
                    bgra[p + 2] = v;
                }
            }
        }
        MosaicEffect::Pixelate | MosaicEffect::Blur => {}
    }
}

fn draw_mosaic_rect(
    rect: PhysicalRect,
    block_size: u32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let bs = block_size.max(4) as i32;
    let mut r = rect;
    if let Some(cl) = clip {
        let Some(inter) = r.intersect(&cl) else {
            return;
        };
        r = inter;
    }
    let lx0 = (r.x - origin.x).max(0);
    let ly0 = (r.y - origin.y).max(0);
    let lx1 = (r.right() - origin.x).min(width as i32);
    let ly1 = (r.bottom() - origin.y).min(height as i32);
    if lx1 <= lx0 || ly1 <= ly0 {
        return;
    }

    let mut by = ly0;
    while by < ly1 {
        let ey = (by + bs).min(ly1);
        let mut bx = lx0;
        while bx < lx1 {
            let ex = (bx + bs).min(lx1);
            let (mut sb, mut sg, mut sr) = (0u32, 0u32, 0u32);
            for py in by..ey {
                for px in bx..ex {
                    let idx = (py as usize * width + px as usize) * 4;
                    sb += bgra[idx] as u32;
                    sg += bgra[idx + 1] as u32;
                    sr += bgra[idx + 2] as u32;
                }
            }
            let cnt = ((ey - by) * (ex - bx)) as u32;
            let c = [(sb / cnt) as u8, (sg / cnt) as u8, (sr / cnt) as u8, 255];
            for py in by..ey {
                for px in bx..ex {
                    let idx = (py as usize * width + px as usize) * 4;
                    bgra[idx..idx + 4].copy_from_slice(&c);
                }
            }
            bx = ex;
        }
        by = ey;
    }
}

/// 快速可分离二维盒式滤波（近似高斯模糊），用于打码保护敏感内容。
fn draw_blur_rect(
    rect: PhysicalRect,
    strength: u32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let mut r = rect;
    if let Some(cl) = clip {
        let Some(inter) = r.intersect(&cl) else {
            return;
        };
        r = inter;
    }
    let lx0 = (r.x - origin.x).max(0) as usize;
    let ly0 = (r.y - origin.y).max(0) as usize;
    let lx1 = (r.right() - origin.x).min(width as i32).max(0) as usize;
    let ly1 = (r.bottom() - origin.y).min(height as i32).max(0) as usize;
    if lx1 <= lx0 + 1 || ly1 <= ly0 + 1 {
        return;
    }

    let rw = lx1 - lx0;
    let rh = ly1 - ly0;
    let rad = (strength / 2).clamp(2, 18) as usize;
    let mut temp = vec![0u8; rw * rh * 4];

    // 水平方向模糊：每行只初始化首窗口，之后按新旧边界差集滑动。
    for y in 0..rh {
        let row = (ly0 + y) * width;
        let mut x0 = 0usize;
        let mut x1 = (rad + 1).min(rw);
        let (mut sb, mut sg, mut sr) = (0u32, 0u32, 0u32);
        for sx in 0..x1 {
            let idx = (row + lx0 + sx) * 4;
            sb += bgra[idx] as u32;
            sg += bgra[idx + 1] as u32;
            sr += bgra[idx + 2] as u32;
        }
        for x in 0..rw {
            if x != 0 {
                let next_x0 = x.saturating_sub(rad);
                let next_x1 = (x + rad + 1).min(rw);
                for sx in x0..next_x0 {
                    let idx = (row + lx0 + sx) * 4;
                    sb -= bgra[idx] as u32;
                    sg -= bgra[idx + 1] as u32;
                    sr -= bgra[idx + 2] as u32;
                }
                for sx in x1..next_x1 {
                    let idx = (row + lx0 + sx) * 4;
                    sb += bgra[idx] as u32;
                    sg += bgra[idx + 1] as u32;
                    sr += bgra[idx + 2] as u32;
                }
                x0 = next_x0;
                x1 = next_x1;
            }
            let cnt = (x1 - x0) as u32;
            let dst = (y * rw + x) * 4;
            temp[dst] = (sb / cnt) as u8;
            temp[dst + 1] = (sg / cnt) as u8;
            temp[dst + 2] = (sr / cnt) as u8;
            temp[dst + 3] = 255;
        }
    }

    // 垂直方向模糊并回写；每列独立滑动，temp 在此阶段只读。
    for x in 0..rw {
        let mut y0 = 0usize;
        let mut y1 = (rad + 1).min(rh);
        let (mut sb, mut sg, mut sr) = (0u32, 0u32, 0u32);
        for sy in 0..y1 {
            let idx = (sy * rw + x) * 4;
            sb += temp[idx] as u32;
            sg += temp[idx + 1] as u32;
            sr += temp[idx + 2] as u32;
        }
        for y in 0..rh {
            if y != 0 {
                let next_y0 = y.saturating_sub(rad);
                let next_y1 = (y + rad + 1).min(rh);
                for sy in y0..next_y0 {
                    let idx = (sy * rw + x) * 4;
                    sb -= temp[idx] as u32;
                    sg -= temp[idx + 1] as u32;
                    sr -= temp[idx + 2] as u32;
                }
                for sy in y1..next_y1 {
                    let idx = (sy * rw + x) * 4;
                    sb += temp[idx] as u32;
                    sg += temp[idx + 1] as u32;
                    sr += temp[idx + 2] as u32;
                }
                y0 = next_y0;
                y1 = next_y1;
            }
            let cnt = (y1 - y0) as u32;
            let dst = ((ly0 + y) * width + lx0 + x) * 4;
            bgra[dst] = (sb / cnt) as u8;
            bgra[dst + 1] = (sg / cnt) as u8;
            bgra[dst + 2] = (sr / cnt) as u8;
            bgra[dst + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn initial(width: usize, height: usize) -> Vec<u8> {
        (0..width * height * 4)
            .map(|i| (i as u8).wrapping_mul(37).wrapping_add(11))
            .collect()
    }

    fn set_pixel(bgra: &mut [u8], width: usize, x: usize, y: usize, pixel: [u8; 4]) {
        let index = (y * width + x) * 4;
        bgra[index..index + 4].copy_from_slice(&pixel);
    }

    fn pixel_at(bgra: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
        let index = (y * width + x) * 4;
        bgra[index..index + 4].try_into().unwrap()
    }

    fn nonlinear_bgra(width: usize, height: usize) -> Vec<u8> {
        let mut bgra = vec![0; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let mut n = (x as u32).wrapping_add(1).wrapping_mul(0x9E37_79B1)
                    ^ (y as u32).wrapping_add(1).wrapping_mul(0x85EB_CA77);
                n ^= n >> 16;
                n = n.wrapping_mul(0x7FEB_352D);
                n ^= n >> 15;
                let offset = (y * width + x) * 4;
                bgra[offset] = n as u8;
                bgra[offset + 1] = (n >> 8) as u8;
                bgra[offset + 2] = (n >> 16) as u8;
                bgra[offset + 3] = (n >> 24) as u8;
            }
        }
        let (cx, cy) = (width / 2, height / 2);
        for (x, y, pixel) in [
            (cx, cy, [255, 255, 255, 255]),
            (cx + 1, cy, [0, 0, 0, 255]),
            (cx, cy + 1, [255, 0, 0, 255]),
            (0, 0, [1, 2, 3, 255]),
            (width - 1, height - 1, [254, 253, 252, 255]),
        ] {
            if x < width && y < height {
                set_pixel(&mut bgra, width, x, y, pixel);
            }
        }
        bgra
    }

    fn hex_bytes(bgra: &[u8]) -> String {
        bgra.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// 测试专用的直接定义：每个输出像素重新遍历窗口，不调用生产滑窗代码。
    /// 独立绝对 hex 夹具另行锚定 origin/clip，避免参考与实现共同漂移。
    fn naive_blur_rect(
        rect: PhysicalRect,
        strength: u32,
        bgra: &mut [u8],
        width: usize,
        height: usize,
        origin: PhysicalPoint,
        clip: Option<PhysicalRect>,
    ) {
        let mut r = rect;
        if let Some(cl) = clip {
            let Some(inter) = r.intersect(&cl) else {
                return;
            };
            r = inter;
        }
        let lx0 = (r.x - origin.x).max(0) as usize;
        let ly0 = (r.y - origin.y).max(0) as usize;
        let lx1 = (r.right() - origin.x).min(width as i32).max(0) as usize;
        let ly1 = (r.bottom() - origin.y).min(height as i32).max(0) as usize;
        if lx1 <= lx0 + 1 || ly1 <= ly0 + 1 {
            return;
        }

        let rw = lx1 - lx0;
        let rh = ly1 - ly0;
        let rad = (strength / 2).clamp(2, 18) as usize;
        let mut temp = vec![0u8; rw * rh * 4];
        for y in 0..rh {
            let row = (ly0 + y) * width;
            for x in 0..rw {
                let x0 = x.saturating_sub(rad);
                let x1 = (x + rad + 1).min(rw);
                let (mut sb, mut sg, mut sr) = (0u32, 0u32, 0u32);
                for sx in x0..x1 {
                    let idx = (row + lx0 + sx) * 4;
                    sb += bgra[idx] as u32;
                    sg += bgra[idx + 1] as u32;
                    sr += bgra[idx + 2] as u32;
                }
                let cnt = (x1 - x0) as u32;
                let dst = (y * rw + x) * 4;
                temp[dst] = (sb / cnt) as u8;
                temp[dst + 1] = (sg / cnt) as u8;
                temp[dst + 2] = (sr / cnt) as u8;
                temp[dst + 3] = 255;
            }
        }
        for y in 0..rh {
            let y0 = y.saturating_sub(rad);
            let y1 = (y + rad + 1).min(rh);
            let cnt = (y1 - y0) as u32;
            for x in 0..rw {
                let (mut sb, mut sg, mut sr) = (0u32, 0u32, 0u32);
                for sy in y0..y1 {
                    let idx = (sy * rw + x) * 4;
                    sb += temp[idx] as u32;
                    sg += temp[idx + 1] as u32;
                    sr += temp[idx + 2] as u32;
                }
                let dst = ((ly0 + y) * width + lx0 + x) * 4;
                bgra[dst] = (sb / cnt) as u8;
                bgra[dst + 1] = (sg / cnt) as u8;
                bgra[dst + 2] = (sr / cnt) as u8;
                bgra[dst + 3] = 255;
            }
        }
    }

    #[test]
    fn pixelate_rect_matches_absolute_bgra_with_origin_clip_and_edge_blocks() {
        let width = 4;
        let height = 3;
        let origin = PhysicalPoint::new(10, 20);
        let mut bgra = initial(width, height);
        for (x, y, pixel) in [
            (1, 1, [10, 20, 30, 1]),
            (2, 1, [20, 30, 40, 2]),
            (1, 2, [30, 40, 50, 3]),
            (2, 2, [40, 50, 60, 4]),
        ] {
            set_pixel(&mut bgra, width, x, y, pixel);
        }

        let mut expected = bgra.clone();
        for y in 1..3 {
            for x in 1..3 {
                set_pixel(&mut expected, width, x, y, [25, 35, 45, 255]);
            }
        }
        draw_mosaic_rect(
            PhysicalRect::new(10, 20, 4, 3),
            2,
            &mut bgra,
            width,
            height,
            origin,
            Some(PhysicalRect::new(11, 21, 2, 2)),
        );
        assert_eq!(bgra, expected);

        // block_size=2 必须提升为 4：覆盖完整块、右/底残余块及多块推进。
        let width = 8;
        let height = 6;
        let mut bgra = vec![0; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                set_pixel(&mut bgra, width, x, y, [(x + 10 * y) as u8, 100, 200, 77]);
            }
        }
        let mut expected = bgra.clone();
        for (x0, y0, x1, y1, blue) in [
            (0, 0, 4, 4, 16),
            (4, 0, 6, 4, 19),
            (0, 4, 4, 5, 41),
            (4, 4, 6, 5, 44),
        ] {
            for y in y0..y1 {
                for x in x0..x1 {
                    set_pixel(&mut expected, width, x, y, [blue, 100, 200, 255]);
                }
            }
        }
        draw_mosaic_rect(
            PhysicalRect::new(0, 0, 6, 5),
            2,
            &mut bgra,
            width,
            height,
            PhysicalPoint::new(0, 0),
            None,
        );
        assert_eq!(bgra, expected);
    }

    #[test]
    fn blur_rect_matches_absolute_bgra_two_pass_integer_rounding() {
        let width = 4;
        let height = 3;
        let origin = PhysicalPoint::new(10, 20);
        let rows: [[u8; 2]; 2] = [[0, 1], [1, 2]];
        let mut bgra = initial(width, height);
        for (y, row) in rows.iter().enumerate() {
            for (x, &blue) in row.iter().enumerate() {
                set_pixel(&mut bgra, width, x + 1, y + 1, [blue, 10, 20, 40]);
            }
        }

        // 非零 origin/clip 下，全图直接平均会得到 B=1；两次整数除法必须得到 B=0。
        // 期望值独立写明，不能由 draw_blur_rect 自身生成。
        let mut expected = bgra.clone();
        for y in 1..3 {
            for x in 1..3 {
                set_pixel(&mut expected, width, x, y, [0, 10, 20, 255]);
            }
        }
        draw_blur_rect(
            PhysicalRect::new(10, 20, 4, 3),
            4,
            &mut bgra,
            width,
            height,
            origin,
            Some(PhysicalRect::new(11, 21, 2, 2)),
        );
        assert_eq!(bgra, expected);
    }

    #[test]
    fn brush_dispatch_preserves_radius_strength_and_outside_bytes() {
        // radius 6.5 的 round() 为 7、floor() 为 6；非均匀像素同时区分强度及区域外字节。
        let width = 16;
        let height = 16;
        let mut bgra = initial(width, height);
        let block_colors: [[[u8; 3]; 4]; 4] = [
            [
                [125, 114, 135],
                [125, 130, 135],
                [141, 130, 119],
                [121, 126, 131],
            ],
            [
                [125, 114, 135],
                [125, 130, 135],
                [141, 130, 119],
                [121, 126, 131],
            ],
            [
                [125, 114, 135],
                [125, 130, 135],
                [141, 130, 119],
                [121, 126, 131],
            ],
            [
                [125, 98, 135],
                [109, 114, 119],
                [125, 130, 135],
                [121, 158, 131],
            ],
        ];
        let mut expected = bgra.clone();
        for (block_y, row) in block_colors.iter().enumerate() {
            for (block_x, color) in row.iter().enumerate() {
                let [blue, green, red] = *color;
                let x0 = 1 + block_x * 4;
                let y0 = 1 + block_y * 4;
                let x1 = (x0 + 4).min(15);
                let y1 = (y0 + 4).min(15);
                for y in y0..y1 {
                    for x in x0..x1 {
                        set_pixel(&mut expected, width, x, y, [blue, green, red, 255]);
                    }
                }
            }
        }
        draw_mosaic_annotation(
            StrokeMode::Brush,
            PhysicalRect::default(),
            &[PhysicalPoint::new(8, 8)],
            6.5,
            MosaicEffect::Pixelate,
            4,
            &mut bgra,
            width,
            height,
            PhysicalPoint::new(0, 0),
            None,
        );
        assert_eq!(bgra, expected);

        let width = 8;
        let height = 8;
        let original = initial(width, height);
        let origin = PhysicalPoint::new(0, 0);
        let clip = PhysicalRect::new(1, 1, 6, 6);
        let mut brush = original.clone();
        draw_mosaic_annotation(
            StrokeMode::Brush,
            PhysicalRect::default(),
            &[PhysicalPoint::new(4, 4)],
            6.0,
            MosaicEffect::Blur,
            16,
            &mut brush,
            width,
            height,
            origin,
            Some(clip),
        );
        // 旧版完整输出，避免由当前 draw_blur_rect 生成期望后形成自比对。
        let actual_hex = brush
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(
            actual_hex,
            concat!(
                "0b30557a9fc4e90e33587da2c7ec11365b80a5caef14395e83a8cdf2173c6186",
                "abd0f51a7d7980ff797c7fff797c7fff797c7fff797c7fff787e84ffb7dc0126",
                "4b7095ba7f7984ff797b83ff797b83ff797b83ff797b83ff797c87ff577ca1c6",
                "eb10355a7f7984ff797b83ff797b83ff797b83ff797b83ff797c87fff71c4166",
                "8bb0d5fa7f7984ff797b83ff797b83ff797b83ff797b83ff797c87ff97bce106",
                "2b50759a7f7984ff797b83ff797b83ff797b83ff797b83ff797c87ff375c81a6",
                "cbf0153a797586ff777a85ff777a85ff777a85ff777a85ff747a8bffd7fc2146",
                "6b90b5daff24496e93b8dd02274c7196bbe0052a4f7499bee3082d52779cc1e6",
            )
        );

        let mut direct_strength_16 = original.clone();
        draw_blur_rect(
            clip,
            16,
            &mut direct_strength_16,
            width,
            height,
            origin,
            Some(clip),
        );
        assert_ne!(brush, direct_strength_16);
        for y in 0..height {
            for x in 0..width {
                if x == 0 || x == width - 1 || y == 0 || y == height - 1 {
                    assert_eq!(
                        pixel_at(&brush, width, x, y),
                        pixel_at(&original, width, x, y)
                    );
                }
            }
        }

        // 合并调用必须等于按原顺序依次处理；第二点及顺序都不能被忽略。
        let width = 12;
        let height = 12;
        let original = initial(width, height);
        let origin = PhysicalPoint::new(0, 0);
        let points = [PhysicalPoint::new(4, 4), PhysicalPoint::new(6, 4)];
        let mut combined = original.clone();
        draw_mosaic_annotation(
            StrokeMode::Brush,
            PhysicalRect::default(),
            &points,
            6.5,
            MosaicEffect::Pixelate,
            4,
            &mut combined,
            width,
            height,
            origin,
            None,
        );
        let mut sequential = original.clone();
        for &point in &points {
            draw_mosaic_annotation(
                StrokeMode::Brush,
                PhysicalRect::default(),
                &[point],
                6.5,
                MosaicEffect::Pixelate,
                4,
                &mut sequential,
                width,
                height,
                origin,
                None,
            );
        }
        assert_eq!(combined, sequential);

        let mut first_only = original.clone();
        draw_mosaic_annotation(
            StrokeMode::Brush,
            PhysicalRect::default(),
            &points[..1],
            6.5,
            MosaicEffect::Pixelate,
            4,
            &mut first_only,
            width,
            height,
            origin,
            None,
        );
        assert_ne!(combined, first_only);

        let mut reversed = original.clone();
        for &point in points.iter().rev() {
            draw_mosaic_annotation(
                StrokeMode::Brush,
                PhysicalRect::default(),
                &[point],
                6.5,
                MosaicEffect::Pixelate,
                4,
                &mut reversed,
                width,
                height,
                origin,
                None,
            );
        }
        assert_ne!(combined, reversed);
    }

    #[test]
    fn blur_sliding_windows_match_absolute_non_square_stride_bgra() {
        let width = 9;
        let height = 7;
        let origin = PhysicalPoint::new(100, 200);
        let clip = PhysicalRect::new(102, 201, 5, 4);
        let mut actual = nonlinear_bgra(width, height);
        draw_blur_rect(
            PhysicalRect::new(101, 201, 7, 5),
            4,
            &mut actual,
            width,
            height,
            origin,
            Some(clip),
        );

        // 独立 Python 整数模型生成，完整 252 字节，SHA-256 为
        // 31abcc7aaa04cb7e87d2e54044bbd6d021b991e579fb0c8de042a70dada7130b。
        // 目标为 stride 内的非方形 5×4，同时具有水平、垂直残余窗口及 clip 外 sentinel。
        assert_eq!(
            hex_bytes(&actual),
            concat!(
                "010203ffda0144b4450fb80955051a2ceca7d1cb355f057354801ab1baa9bc1c",
                "931847c00017c969fb3bd51474b39dff6c947dff6e8278ff727d6aff716965ff",
                "cdfc0723e4d7a9093d2fcffa7c17cf35869395ff7e797fff79737cff786d71ff",
                "7b6065ffb54f43992e0de8b8dbeee57304afaa88869395ff7e797fff79737cff",
                "786d71ff7b6065ff3768bb66f83f3e4a19907d671ff95ef0a17ea4ff976788ff",
                "89638bff825e86ff80507bffbf6827dbc827a7659a6f0c047b5e9cf585c0206d",
                "9f6fb720020adea7ce3fb1a897a773d7e041d8f723e85797561cc347f53f7313",
                "f083bef1c056d0a448ee6f338de915dbcf44176a4b0824f2fefdfcff",
            )
        );
    }

    #[test]
    fn blur_sliding_windows_match_independent_naive_reference() {
        let origin = PhysicalPoint::new(100, 200);
        let zero = PhysicalPoint::new(0, 0);
        let cases = [
            (
                9,
                7,
                origin,
                PhysicalRect::new(101, 201, 7, 5),
                Some(PhysicalRect::new(102, 201, 5, 4)),
                4,
            ),
            (
                9,
                7,
                origin,
                PhysicalRect::new(101, 201, 7, 5),
                Some(PhysicalRect::new(100, 200, 9, 7)),
                8,
            ),
            (
                9,
                7,
                origin,
                PhysicalRect::new(100, 200, 9, 7),
                Some(PhysicalRect::new(102, 202, 5, 3)),
                16,
            ),
            (
                12,
                9,
                origin,
                PhysicalRect::new(99, 199, 5, 4),
                Some(PhysicalRect::new(100, 200, 12, 9)),
                8,
            ),
            (
                12,
                9,
                origin,
                PhysicalRect::new(110, 207, 5, 4),
                Some(PhysicalRect::new(100, 200, 12, 9)),
                32,
            ),
            (23, 6, zero, PhysicalRect::new(0, 0, 23, 6), None, 4),
            (23, 6, zero, PhysicalRect::new(0, 0, 23, 6), None, 32),
        ];
        for (index, (width, height, origin, rect, clip, strength)) in cases.into_iter().enumerate()
        {
            let original = nonlinear_bgra(width, height);
            let mut actual = original.clone();
            let mut expected = original.clone();
            draw_blur_rect(rect, strength, &mut actual, width, height, origin, clip);
            naive_blur_rect(rect, strength, &mut expected, width, height, origin, clip);
            assert_eq!(
                actual, expected,
                "case {index}: rect={rect:?}, clip={clip:?}, origin={origin:?}, strength={strength}"
            );
        }

        // strength=48 必须 clamp 到 rad=18；20 像素宽度能区分误用 rad=24。
        let width = 20;
        let height = 2;
        let mut original = vec![0; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                set_pixel(
                    &mut original,
                    width,
                    x,
                    y,
                    [
                        if x == 19 { 255 } else { 0 },
                        0,
                        0,
                        ((x + 17 * y) % 256) as u8,
                    ],
                );
            }
        }
        let rect = PhysicalRect::new(0, 0, 20, 2);
        let mut actual = original.clone();
        let mut expected = original.clone();
        draw_blur_rect(rect, 48, &mut actual, width, height, zero, None);
        naive_blur_rect(rect, 48, &mut expected, width, height, zero, None);
        assert_eq!(actual, expected);
        let expected_blue = vec![
            0, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 13,
        ];
        for y in 0..height {
            let blue = (0..width)
                .map(|x| pixel_at(&actual, width, x, y)[0])
                .collect::<Vec<_>>();
            assert_eq!(blue, expected_blue);
        }
        assert_eq!(pixel_at(&actual, width, 0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel_at(&actual, width, 19, 0), [13, 0, 0, 255]);
    }

    #[test]
    fn blur_brush_preserves_overlap_order_and_absolute_endpoints() {
        let width = 10;
        let height = 8;
        let mut original = vec![0; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                for channel in 0..4 {
                    original[(y * width + x) * 4 + channel] =
                        ((17 * x + 31 * y + 7 * x * y + 53 * channel) % 256) as u8;
                }
            }
        }
        let origin = PhysicalPoint::new(0, 0);
        let points = [PhysicalPoint::new(4, 4), PhysicalPoint::new(6, 4)];
        let mut combined = original.clone();
        draw_mosaic_annotation(
            StrokeMode::Brush,
            PhysicalRect::default(),
            &points,
            4.0,
            MosaicEffect::Blur,
            8,
            &mut combined,
            width,
            height,
            origin,
            None,
        );
        let mut expected = original.clone();
        for &point in &points {
            naive_blur_rect(
                PhysicalRect::new(point.x - 4, point.y - 4, 8, 8),
                4,
                &mut expected,
                width,
                height,
                origin,
                None,
            );
        }
        assert_eq!(combined, expected);
        assert_eq!(pixel_at(&combined, width, 0, 0), [55, 108, 161, 255]);
        assert_eq!(
            hex_bytes(&combined),
            concat!(
                "376ca1ff427797ff6e8386ff738583ff768782ff7e8a7dff838583ff8b847dff",
                "8d827dff907d7dff4a7f9eff577c91ff718182ff758380ff78857eff7f887aff",
                "848784ff8c8c7bff8f8d7cff918c7dff5d8093ff5f7a89ff757f7eff77817dff",
                "7a827cff7f8378ff867f7fff888179ff8b8079ff8c7d7aff718486ff6f7e7fff",
                "797a79ff7a7b78ff7b7c79ff7c7d78ff80777dff81797fff827881ff827484ff",
                "868879ff7f8176ff7a7675ff7a7875ff7a7a76ff7a7a76ff7b7d83ff7a7e84ff",
                "7b7e87ff797d8dff8a7b6cff82776cff7c7471ff7b7571ff7b7771ff7a7672ff",
                "81767dff7f767cff81757fff817383ff8c6c61ff7d7267ff7c716fff7b7370ff",
                "7b7471ff787373ff80707aff7b6a7dff7c6680ff7c6184ff82625fff7d7267ff",
                "7a6f6fff797270ff797471ff757573ff7a767eff7b7182ff7d6e86ff7d6b8dff",
            )
        );

        let reversed_points = [points[1], points[0]];
        let mut reversed = original.clone();
        draw_mosaic_annotation(
            StrokeMode::Brush,
            PhysicalRect::default(),
            &reversed_points,
            4.0,
            MosaicEffect::Blur,
            8,
            &mut reversed,
            width,
            height,
            origin,
            None,
        );
        let mut expected_reversed = original.clone();
        for &point in &reversed_points {
            naive_blur_rect(
                PhysicalRect::new(point.x - 4, point.y - 4, 8, 8),
                4,
                &mut expected_reversed,
                width,
                height,
                origin,
                None,
            );
        }
        assert_eq!(reversed, expected_reversed);
        assert_eq!(pixel_at(&reversed, width, 0, 0), [67, 110, 144, 255]);
        assert_ne!(combined, reversed);
        assert_eq!(
            combined
                .iter()
                .zip(&reversed)
                .filter(|(left, right)| left != right)
                .count(),
            230
        );

        let mut first_only = original.clone();
        draw_mosaic_annotation(
            StrokeMode::Brush,
            PhysicalRect::default(),
            &points[..1],
            4.0,
            MosaicEffect::Blur,
            8,
            &mut first_only,
            width,
            height,
            origin,
            None,
        );
        assert_ne!(combined, first_only);
    }

    #[test]
    fn empty_clip_and_tiny_blur_targets_preserve_entire_buffer() {
        let width = 4;
        let height = 3;
        let original = initial(width, height);
        let origin = PhysicalPoint::new(0, 0);
        let outside = Some(PhysicalRect::new(10, 10, 1, 1));

        let mut empty_pixelate = original.clone();
        draw_mosaic_rect(
            PhysicalRect::new(0, 0, 4, 3),
            4,
            &mut empty_pixelate,
            width,
            height,
            origin,
            outside,
        );
        assert_eq!(empty_pixelate, original);

        let mut empty_blur = original.clone();
        draw_blur_rect(
            PhysicalRect::new(0, 0, 4, 3),
            8,
            &mut empty_blur,
            width,
            height,
            origin,
            outside,
        );
        assert_eq!(empty_blur, original);

        let mut tiny_width = original.clone();
        draw_blur_rect(
            PhysicalRect::new(1, 0, 1, 3),
            8,
            &mut tiny_width,
            width,
            height,
            origin,
            None,
        );
        assert_eq!(tiny_width, original);

        let mut tiny_height = original.clone();
        draw_blur_rect(
            PhysicalRect::new(0, 1, 4, 1),
            8,
            &mut tiny_height,
            width,
            height,
            origin,
            None,
        );
        assert_eq!(tiny_height, original);

        for (index, rect) in [
            PhysicalRect::new(1, 1, 0, 2),
            PhysicalRect::new(1, 1, 2, 0),
            PhysicalRect::new(4, 0, 2, 2),
            PhysicalRect::new(5, 0, 2, 2),
            PhysicalRect::new(0, 3, 2, 2),
            PhysicalRect::new(0, 4, 2, 2),
            PhysicalRect::new(-3, 0, 2, 2),
            PhysicalRect::new(0, -3, 2, 2),
        ]
        .into_iter()
        .enumerate()
        {
            let mut actual = original.clone();
            draw_blur_rect(rect, 8, &mut actual, width, height, origin, None);
            assert_eq!(actual, original, "zero/outside case {index}: {rect:?}");
        }
        for clip in [PhysicalRect::new(1, 0, 1, 3), PhysicalRect::new(0, 1, 4, 1)] {
            let mut actual = original.clone();
            draw_blur_rect(
                PhysicalRect::new(0, 0, 4, 3),
                8,
                &mut actual,
                width,
                height,
                origin,
                Some(clip),
            );
            assert_eq!(actual, original, "clip-produced tiny target: {clip:?}");
        }

        let mut no_points = original.clone();
        draw_mosaic_annotation(
            StrokeMode::Brush,
            PhysicalRect::default(),
            &[],
            6.0,
            MosaicEffect::Blur,
            8,
            &mut no_points,
            width,
            height,
            origin,
            None,
        );
        assert_eq!(no_points, original);
    }

    #[test]
    fn mosaic_effect_model_preserves_all_order_and_labels() {
        assert_eq!(
            MosaicEffect::ALL,
            [
                MosaicEffect::Pixelate,
                MosaicEffect::Blur,
                MosaicEffect::Grayscale,
                MosaicEffect::Invert,
                MosaicEffect::Emboss,
                MosaicEffect::Brightness,
            ]
        );
        assert_eq!(
            MosaicEffect::ALL.map(|effect| effect.label()),
            ["马赛克", "高斯模糊", "灰度", "反色", "浮雕", "亮度"]
        );
    }

    #[test]
    fn new_filters_rect_pixels_match_expected_and_respect_clip_and_origin() {
        let width = 4;
        let height = 3;
        let origin = PhysicalPoint::new(10, 20);
        let mut original = vec![0u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                set_pixel(
                    &mut original,
                    width,
                    x,
                    y,
                    [
                        (x * 50 + 10) as u8,
                        (y * 60 + 20) as u8,
                        (x * 30 + y * 40 + 5) as u8,
                        0x80,
                    ],
                );
            }
        }
        // 灰度与反色只改 clip 内像素且保留 alpha。
        let clip = PhysicalRect::new(11, 21, 2, 1);
        let mut gray = original.clone();
        draw_mosaic_annotation(
            StrokeMode::Rect,
            PhysicalRect::new(10, 20, 4, 3),
            &[],
            0.0,
            MosaicEffect::Grayscale,
            14,
            &mut gray,
            width,
            height,
            origin,
            Some(clip),
        );
        for y in 0..height {
            for x in 0..width {
                let orig = pixel_at(&original, width, x, y);
                if (1..3).contains(&x) && y == 1 {
                    let luma = ((77 * orig[2] as u32 + 150 * orig[1] as u32 + 29 * orig[0] as u32)
                        >> 8) as u8;
                    assert_eq!(
                        pixel_at(&gray, width, x, y),
                        [luma, luma, luma, orig[3]],
                        "gray ({x},{y})"
                    );
                } else {
                    assert_eq!(pixel_at(&gray, width, x, y), orig);
                }
            }
        }

        let mut invert = original.clone();
        draw_mosaic_rect_with_filter(
            MosaicEffect::Invert,
            PhysicalRect::new(10, 20, 4, 3),
            0,
            &mut invert,
            width,
            height,
            origin,
            Some(clip),
        );
        for x in 0..width {
            for y in 0..height {
                let orig = pixel_at(&original, width, x, y);
                let got = pixel_at(&invert, width, x, y);
                if (1..3).contains(&x) && y == 1 {
                    assert_eq!(got, [255 - orig[0], 255 - orig[1], 255 - orig[2], orig[3]]);
                } else {
                    assert_eq!(got, orig);
                }
            }
        }

        // 亮度：strength=10 => 增量 40，饱和到 255，alpha 不变。
        let mut bright = original.clone();
        draw_filter_rect(
            MosaicEffect::Brightness,
            PhysicalRect::new(10, 20, 4, 3),
            10,
            &mut bright,
            width,
            height,
            origin,
            None,
        );
        for y in 0..height {
            for x in 0..width {
                let o = pixel_at(&original, width, x, y);
                let g = pixel_at(&bright, width, x, y);
                assert_eq!(
                    g,
                    [
                        o[0].saturating_add(40),
                        o[1].saturating_add(40),
                        o[2].saturating_add(40),
                        o[3]
                    ]
                );
            }
        }

        // 浮雕：首像素（左上邻点钳制为自身）差为 0 => 128；其他像素按左上邻居亮度差。
        let mut emboss = original.clone();
        draw_filter_rect(
            MosaicEffect::Emboss,
            PhysicalRect::new(10, 20, 4, 3),
            14,
            &mut emboss,
            width,
            height,
            origin,
            None,
        );
        assert_eq!(pixel_at(&emboss, width, 0, 0), [128, 128, 128, 0x80]);
        let luma =
            |p: [u8; 4]| -> i32 { (77 * p[2] as i32 + 150 * p[1] as i32 + 29 * p[0] as i32) >> 8 };
        let cur = luma(pixel_at(&original, width, 3, 2));
        let prev = luma(pixel_at(&original, width, 2, 1));
        let expect = (128 + cur - prev).clamp(0, 255) as u8;
        assert_eq!(
            pixel_at(&emboss, width, 3, 2),
            [expect, expect, expect, pixel_at(&original, width, 3, 2)[3]]
        );
    }

    #[test]
    fn new_filters_brush_matches_rect_per_point_and_empty_clip_noop() {
        let width = 10;
        let height = 10;
        let original = nonlinear_bgra(width, height);
        let points = [PhysicalPoint::new(4, 4), PhysicalPoint::new(6, 3)];
        for effect in [
            MosaicEffect::Grayscale,
            MosaicEffect::Invert,
            MosaicEffect::Emboss,
            MosaicEffect::Brightness,
        ] {
            let mut brush = original.clone();
            draw_mosaic_annotation(
                StrokeMode::Brush,
                PhysicalRect::default(),
                &points,
                3.0,
                effect,
                12,
                &mut brush,
                width,
                height,
                PhysicalPoint::new(0, 0),
                None,
            );
            let mut expected = original.clone();
            for &pt in &points {
                // radius 3 -> r=4 方形区域，与马赛克/模糊的笔刷口径一致。
                let area = PhysicalRect::new(pt.x - 4, pt.y - 4, 8, 8);
                draw_filter_rect(
                    effect,
                    area,
                    12,
                    &mut expected,
                    width,
                    height,
                    PhysicalPoint::new(0, 0),
                    None,
                );
            }
            assert_eq!(brush, expected, "brush effect {effect:?}");

            let mut clipped_out = original.clone();
            draw_mosaic_annotation(
                StrokeMode::Rect,
                PhysicalRect::new(0, 0, 10, 10),
                &[],
                0.0,
                effect,
                12,
                &mut clipped_out,
                width,
                height,
                PhysicalPoint::new(0, 0),
                Some(PhysicalRect::new(50, 50, 2, 2)),
            );
            assert_eq!(clipped_out, original, "outside clip effect {effect:?}");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_mosaic_rect_with_filter(
        effect: MosaicEffect,
        rect: PhysicalRect,
        strength: u32,
        bgra: &mut [u8],
        width: usize,
        height: usize,
        origin: PhysicalPoint,
        clip: Option<PhysicalRect>,
    ) {
        draw_filter_rect(effect, rect, strength, bgra, width, height, origin, clip);
    }
}
