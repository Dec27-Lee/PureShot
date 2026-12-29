//! 图像旋转、翻转与画布扩展的像素级纯函数。
//!
//! 全部函数只操作内存中的 [`CapturedFrame`]（32 位 BGRA 顶向下），不做任何平台调用或 IO，
//! 供 Windows 壳层与 macOS 共享壳层复用。输入帧尺寸异常、缓冲长度不匹配或输出超过安全上限时
//! 返回中文错误说明，不执行分配。

use crate::color::Rgba;
use crate::frame::CapturedFrame;
use crate::geometry::PhysicalRect;

/// 单边最大像素数（与保存/解码路径的 16384 上限一致）。
pub const MAX_TRANSFORM_EDGE: u32 = 16_384;
/// 最大输出像素总数（1 亿像素，约 400 MB BGRA 缓冲）。
pub const MAX_TRANSFORM_PIXELS: u64 = 100_000_000;

fn validate_frame(frame: &CapturedFrame) -> Result<(u32, u32), String> {
    let w = frame.bounds.width;
    let h = frame.bounds.height;
    if w == 0 || h == 0 {
        return Err("图像尺寸为空，无法变换".to_string());
    }
    let expected = (w as u64)
        .checked_mul(h as u64)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "图像尺寸溢出".to_string())?;
    if frame.bgra.len() as u64 != expected {
        return Err(format!(
            "帧缓冲长度与尺寸不匹配：{}x{} 需要 {expected} 字节，实际 {} 字节",
            w,
            h,
            frame.bgra.len()
        ));
    }
    Ok((w, h))
}

fn check_output_size(w: u64, h: u64) -> Result<(u32, u32), String> {
    if w == 0 || h == 0 {
        return Err("输出图像尺寸为空".to_string());
    }
    if w > MAX_TRANSFORM_EDGE as u64 || h > MAX_TRANSFORM_EDGE as u64 {
        return Err(format!(
            "输出尺寸 {w}x{h} 超过单边上限 {MAX_TRANSFORM_EDGE} 像素"
        ));
    }
    let pixels = w.saturating_mul(h);
    if pixels > MAX_TRANSFORM_PIXELS {
        return Err(format!(
            "输出像素数 {pixels} 超过上限 {MAX_TRANSFORM_PIXELS}"
        ));
    }
    Ok((w as u32, h as u32))
}

/// 顺时针旋转 90°：旧像素 `(x, y)` 映射到 `(h - 1 - y, x)`，宽高互换，`bounds` 原点不变。
pub fn rotate90_cw(frame: &CapturedFrame) -> Result<CapturedFrame, String> {
    let (w, h) = validate_frame(frame)?;
    let (nw, nh) = check_output_size(h as u64, w as u64)?;
    let src_stride = w as usize * 4;
    let dst_stride = nw as usize * 4;
    let mut out = vec![0u8; dst_stride * nh as usize];
    for y in 0..h as usize {
        let row = &frame.bgra[y * src_stride..(y + 1) * src_stride];
        let nx = h as usize - 1 - y;
        for x in 0..w as usize {
            let s = x * 4;
            let d = x * dst_stride + nx * 4;
            out[d..d + 4].copy_from_slice(&row[s..s + 4]);
        }
    }
    let bounds = PhysicalRect::new(frame.bounds.x, frame.bounds.y, nw, nh);
    CapturedFrame::new(bounds, out).map_err(|e| format!("顺时针旋转结果无效：{e}"))
}

/// 逆时针旋转 90°：旧像素 `(x, y)` 映射到 `(y, w - 1 - x)`，宽高互换，`bounds` 原点不变。
pub fn rotate90_ccw(frame: &CapturedFrame) -> Result<CapturedFrame, String> {
    let (w, h) = validate_frame(frame)?;
    let (nw, nh) = check_output_size(h as u64, w as u64)?;
    let src_stride = w as usize * 4;
    let dst_stride = nw as usize * 4;
    let mut out = vec![0u8; dst_stride * nh as usize];
    for y in 0..h as usize {
        let row = &frame.bgra[y * src_stride..(y + 1) * src_stride];
        let ny_base = (w as usize - 1) * dst_stride;
        for x in 0..w as usize {
            let s = x * 4;
            let d = ny_base - x * dst_stride + y * 4;
            out[d..d + 4].copy_from_slice(&row[s..s + 4]);
        }
    }
    let bounds = PhysicalRect::new(frame.bounds.x, frame.bounds.y, nw, nh);
    CapturedFrame::new(bounds, out).map_err(|e| format!("逆时针旋转结果无效：{e}"))
}

/// 水平翻转（左右镜像）：旧像素 `(x, y)` 映射到 `(w - 1 - x, y)`，尺寸与 `bounds` 不变。
pub fn flip_horizontal(frame: &CapturedFrame) -> Result<CapturedFrame, String> {
    let (w, h) = validate_frame(frame)?;
    let (nw, nh) = check_output_size(w as u64, h as u64)?;
    let stride = w as usize * 4;
    let mut out = vec![0u8; stride * nh as usize];
    for y in 0..h as usize {
        let src = &frame.bgra[y * stride..(y + 1) * stride];
        let dst = &mut out[y * stride..(y + 1) * stride];
        for x in 0..w as usize {
            let s = x * 4;
            let d = (w as usize - 1 - x) * 4;
            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
    let bounds = PhysicalRect::new(frame.bounds.x, frame.bounds.y, nw, nh);
    CapturedFrame::new(bounds, out).map_err(|e| format!("水平翻转结果无效：{e}"))
}

/// 垂直翻转（上下镜像）：旧像素 `(x, y)` 映射到 `(x, h - 1 - y)`，尺寸与 `bounds` 不变。
pub fn flip_vertical(frame: &CapturedFrame) -> Result<CapturedFrame, String> {
    let (w, h) = validate_frame(frame)?;
    let (nw, nh) = check_output_size(w as u64, h as u64)?;
    let stride = w as usize * 4;
    let mut out = vec![0u8; stride * nh as usize];
    for y in 0..h as usize {
        let src = &frame.bgra[y * stride..(y + 1) * stride];
        let dy = h as usize - 1 - y;
        out[dy * stride..(dy + 1) * stride].copy_from_slice(src);
    }
    let bounds = PhysicalRect::new(frame.bounds.x, frame.bounds.y, nw, nh);
    CapturedFrame::new(bounds, out).map_err(|e| format!("垂直翻转结果无效：{e}"))
}

/// 画布向四边扩展指定像素数（`left`/`top`/`right`/`bottom`），新增区域统一填充 `background`。
///
/// 原图像素平移到新画布的 `(left, top)`，`bounds` 原点同步减去 `(left, top)`，
/// 因此原内容的全局逻辑坐标保持不变；全部为 0 时返回原图像素等价副本。
pub fn extend_canvas(
    frame: &CapturedFrame,
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
    background: Rgba,
) -> Result<CapturedFrame, String> {
    let (w, h) = validate_frame(frame)?;
    let nw64 = (w as u64)
        .checked_add(left as u64)
        .and_then(|v| v.checked_add(right as u64))
        .ok_or_else(|| "扩展后宽度溢出".to_string())?;
    let nh64 = (h as u64)
        .checked_add(top as u64)
        .and_then(|v| v.checked_add(bottom as u64))
        .ok_or_else(|| "扩展后高度溢出".to_string())?;
    let (nw, nh) = check_output_size(nw64, nh64)?;
    let ox = frame.bounds.x as i64 - left as i64;
    let oy = frame.bounds.y as i64 - top as i64;
    let ox = i32::try_from(ox).map_err(|_| "扩展后画布原点超出坐标范围".to_string())?;
    let oy = i32::try_from(oy).map_err(|_| "扩展后画布原点超出坐标范围".to_string())?;

    let bg = [background.b, background.g, background.r, background.a];
    let src_stride = w as usize * 4;
    let dst_stride = nw as usize * 4;
    let mut out = vec![0u8; dst_stride * nh as usize];
    for px in out.as_chunks_mut::<4>().0 {
        *px = bg;
    }
    for y in 0..h as usize {
        let src = &frame.bgra[y * src_stride..(y + 1) * src_stride];
        let dst_off = (top as usize + y) * dst_stride + left as usize * 4;
        out[dst_off..dst_off + src_stride].copy_from_slice(src);
    }
    let bounds = PhysicalRect::new(ox, oy, nw, nh);
    CapturedFrame::new(bounds, out).map_err(|e| format!("画布扩展结果无效：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::PhysicalPoint;

    /// 构造 3x2 / 2x3 等任意小尺寸的确定性测试帧：像素颜色由局部坐标唯一编码。
    fn encoded_frame(w: u32, h: u32, origin: (i32, i32)) -> CapturedFrame {
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                // BGRA；把 x/y 分别编码到 b/g，r = 0xA0 固定，a = 255
                bgra.extend_from_slice(&[x as u8, y as u8, 0xA0, 0xFF]);
            }
        }
        CapturedFrame::new(PhysicalRect::new(origin.0, origin.1, w, h), bgra).unwrap()
    }

    fn assert_pixel(frame: &CapturedFrame, x: u32, y: u32, expected: [u8; 4]) {
        let off = ((y * frame.width() + x) * 4) as usize;
        assert_eq!(
            &frame.bgra[off..off + 4],
            &expected,
            "像素 ({x},{y}) 不符合预期，实际 {:?}",
            &frame.bgra[off..off + 4]
        );
    }

    #[test]
    fn rotate90_cw_maps_source_pixels_correctly() {
        let frame = encoded_frame(3, 2, (100, 50));
        let out = rotate90_cw(&frame).unwrap();
        assert_eq!(out.width(), 2);
        assert_eq!(out.height(), 3);
        assert_eq!(out.bounds, PhysicalRect::new(100, 50, 2, 3));
        // 旧 (x,y) -> 新 (h-1-y, x)
        for y in 0..2u32 {
            for x in 0..3u32 {
                let nx = 1 - y;
                let ny = x;
                assert_pixel(&out, nx, ny, [x as u8, y as u8, 0xA0, 0xFF]);
            }
        }
        // 角点显式确认：旧左上 (0,0) 到新右上 (1,0)；旧右上 (2,0) 到新右下 (1,2)
        assert_pixel(&out, 1, 0, [0, 0, 0xA0, 0xFF]);
        assert_pixel(&out, 1, 2, [2, 0, 0xA0, 0xFF]);
        assert_pixel(&out, 0, 0, [0, 1, 0xA0, 0xFF]);
        assert_pixel(&out, 0, 2, [2, 1, 0xA0, 0xFF]);
    }

    #[test]
    fn rotate90_ccw_maps_corners_and_round_trips_with_cw() {
        let frame = encoded_frame(3, 2, (100, 50));
        let ccw = rotate90_ccw(&frame).unwrap();
        assert_eq!(ccw.width(), 2);
        assert_eq!(ccw.height(), 3);
        assert_eq!(ccw.bounds, PhysicalRect::new(100, 50, 2, 3));
        // 旧 (x,y) -> 新 (y, w-1-x)
        for y in 0..2u32 {
            for x in 0..3u32 {
                assert_pixel(&ccw, y, 2 - x, [x as u8, y as u8, 0xA0, 0xFF]);
            }
        }
        // 顺时针再转回：cw(ccw(frame)) == frame
        let back = rotate90_cw(&ccw).unwrap();
        assert_eq!(back.bounds, frame.bounds);
        assert_eq!(back.bgra, frame.bgra);
        // 逆时针再转回：ccw(cw(frame)) == frame
        let back2 = rotate90_ccw(&rotate90_cw(&frame).unwrap()).unwrap();
        assert_eq!(back2.bounds, frame.bounds);
        assert_eq!(back2.bgra, frame.bgra);
    }

    #[test]
    fn rotate90_cw_four_times_returns_original() {
        let frame = encoded_frame(3, 2, (-7, 42));
        let mut cur = frame.clone();
        for _ in 0..4 {
            cur = rotate90_cw(&cur).unwrap();
        }
        assert_eq!(cur.bounds, frame.bounds);
        assert_eq!(cur.bgra, frame.bgra);
    }

    #[test]
    fn flip_horizontal_and_vertical_mirror_pixels() {
        let frame = encoded_frame(3, 2, (10, 20));

        let fh = flip_horizontal(&frame).unwrap();
        assert_eq!(fh.bounds, frame.bounds);
        for y in 0..2u32 {
            for x in 0..3u32 {
                assert_pixel(&fh, 2 - x, y, [x as u8, y as u8, 0xA0, 0xFF]);
            }
        }

        let fv = flip_vertical(&frame).unwrap();
        assert_eq!(fv.bounds, frame.bounds);
        for y in 0..2u32 {
            for x in 0..3u32 {
                assert_pixel(&fv, x, 1 - y, [x as u8, y as u8, 0xA0, 0xFF]);
            }
        }

        // 各翻转两次还原
        assert_eq!(flip_horizontal(&fh).unwrap().bgra, frame.bgra);
        assert_eq!(flip_vertical(&fv).unwrap().bgra, frame.bgra);
    }

    #[test]
    fn extend_canvas_pads_background_and_preserves_global_position() {
        let frame = encoded_frame(2, 2, (100, 50));
        let bg = Rgba::new(0x11, 0x22, 0x33, 0x44);
        let out = extend_canvas(&frame, 1, 2, 3, 4, bg).unwrap();
        assert_eq!(out.width(), 6);
        assert_eq!(out.height(), 8);
        // 原点向左上扩展后新原点为 (100-1, 50-2)，原内容全局坐标不变
        assert_eq!(out.bounds, PhysicalRect::new(99, 48, 6, 8));
        assert_eq!(out.bounds.x + 1, frame.bounds.x);
        assert_eq!(out.bounds.y + 2, frame.bounds.y);

        let bg_bgra = [0x33, 0x22, 0x11, 0x44];
        for y in 0..8u32 {
            for x in 0..6u32 {
                let inside = (1..3).contains(&x) && (2..4).contains(&y);
                if inside {
                    let sx = x - 1;
                    let sy = y - 2;
                    assert_pixel(&out, x, y, [sx as u8, sy as u8, 0xA0, 0xFF]);
                } else {
                    assert_pixel(&out, x, y, bg_bgra);
                }
            }
        }
    }

    #[test]
    fn extend_canvas_zero_padding_keeps_frame_identical() {
        let frame = encoded_frame(3, 2, (5, 6));
        let out = extend_canvas(&frame, 0, 0, 0, 0, Rgba::new(255, 255, 255, 255)).unwrap();
        assert_eq!(out.bounds, frame.bounds);
        assert_eq!(out.bgra, frame.bgra);
    }

    #[test]
    fn extend_down_and_right_only_is_editor_usage() {
        let frame = encoded_frame(2, 2, (0, 0));
        let out = extend_canvas(&frame, 0, 0, 32, 32, Rgba::new(255, 255, 255, 255)).unwrap();
        assert_eq!(out.bounds, PhysicalRect::new(0, 0, 34, 34));
        for y in 0..34u32 {
            for x in 0..34u32 {
                let inside = x < 2 && y < 2;
                if inside {
                    assert_pixel(&out, x, y, [x as u8, y as u8, 0xA0, 0xFF]);
                } else {
                    assert_pixel(&out, x, y, [255, 255, 255, 255]);
                }
            }
        }
    }

    #[test]
    fn transform_rejects_invalid_frames() {
        let empty = CapturedFrame {
            bounds: PhysicalRect::new(0, 0, 0, 0),
            bgra: Vec::new(),
        };
        assert!(rotate90_cw(&empty).is_err());
        assert!(rotate90_ccw(&empty).is_err());
        assert!(flip_horizontal(&empty).is_err());
        assert!(flip_vertical(&empty).is_err());
        assert!(extend_canvas(&empty, 0, 0, 1, 1, Rgba::default()).is_err());

        let mismatched = CapturedFrame {
            bounds: PhysicalRect::new(0, 0, 2, 2),
            bgra: vec![0u8; 8],
        };
        assert!(rotate90_cw(&mismatched).is_err());
        assert!(flip_horizontal(&mismatched).is_err());
        assert!(extend_canvas(&mismatched, 1, 0, 0, 0, Rgba::default()).is_err());
    }

    #[test]
    fn transform_rejects_oversized_outputs_before_allocating() {
        let frame = encoded_frame(1, 1, (0, 0));
        // 单边超限
        assert!(extend_canvas(&frame, 0, 0, MAX_TRANSFORM_EDGE + 1, 0, Rgba::default()).is_err());
        // 像素总数超限（10001*10001 > 1 亿）
        assert!(extend_canvas(&frame, 0, 0, 10_000, 10_000, Rgba::default()).is_err());
        // 原点向左上扩展导致 i32 下溢
        let min_origin =
            CapturedFrame::new(PhysicalRect::new(i32::MIN, 0, 1, 1), vec![0; 4]).unwrap();
        assert!(extend_canvas(&min_origin, 1, 0, 0, 0, Rgba::default()).is_err());
        // 正常边界不误报：1x1 扩到 10001x10001 刚好超限但单边不超限，由像素总数拦截；
        // 1x1 扩到 100x100 应成功
        let ok = extend_canvas(&frame, 0, 0, 99, 99, Rgba::default()).unwrap();
        assert_eq!(ok.bounds, PhysicalRect::new(0, 0, 100, 100));
        // 供全局坐标查询的辅助点类型仍可用（保证测试覆盖公开几何类型）
        assert!(ok.bounds.contains(PhysicalPoint::new(99, 99)));
    }
}
