//! 截图含光标：将当前系统鼠标指针以软件 alpha 合成进 DXGI 抓取的桌面帧。
//!
//! DXGI 复制输出不包含光标，需要在帧返回后叠加。做法是在 32bpp 自顶向下 DIB 上
//! 分别以纯黑、纯白背景用 `DrawIconEx(..., DI_NORMAL)` 渲染两次光标：
//!
//! - 正常 32bpp alpha 图标在白底与黑底上的差值为 `255 * (1 - alpha)`，
//!   黑底结果为预乘颜色 `src * alpha`，据此可反推出直通 alpha 与颜色；
//! - 单色掩码（无 `hbmColor`）与 XOR 反转光标没有固定 alpha：反转像素白底结果
//!   反而比黑底暗，差值钳到 0 后按不透明处理，颜色取黑底结果（如 I 型光标在
//!   黑底上呈白色），避免出现负 alpha 或透明空洞。
//!
//! 该方式同时覆盖带阴影的半透明光标与单色掩码光标，不依赖 `hbmColor` 的位深。

use std::mem::size_of;
use std::ptr::null_mut;

use pureshot_core::CapturedFrame;
use tracing::warn;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteObject, GetObjectW, SelectObject, BITMAP,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HBRUSH, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, GetSystemMetrics, CURSORINFO, CURSOR_SHOWING,
    DI_NORMAL, HCURSOR, ICONINFO, SM_CXCURSOR, SM_CYCURSOR,
};

use crate::gdi::{MemoryDc, OwnedBitmap, ScreenDc};

/// 光标位图尺寸上限（防止异常驱动值导致超大分配；正常光标最大约 128–256）。
const MAX_CURSOR_DIM: u32 = 512;

/// 把当前可见的系统光标合成到桌面帧（软件 source-over）。
///
/// 光标不可见、图标信息获取失败或完全位于帧范围外时不修改帧；热点按
/// `ptScreenPos - frame.bounds` 对齐，支持多屏虚拟桌面负坐标，边缘自动裁剪。
pub(crate) fn composite_system_cursor(frame: &mut CapturedFrame) {
    if frame.width() == 0 || frame.height() == 0 {
        return;
    }

    unsafe {
        let mut ci = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut ci).is_err()
            || (ci.flags.0 & CURSOR_SHOWING.0) == 0
            || ci.hCursor.is_invalid()
        {
            return;
        }

        let mut icon_info = ICONINFO::default();
        if GetIconInfo(ci.hCursor, &mut icon_info).is_err() {
            warn!("GetIconInfo failed; cursor skipped in DXGI frame");
            return;
        }
        let hbm_mask = icon_info.hbmMask;
        let hbm_color = icon_info.hbmColor;
        let hotspot_x = icon_info.xHotspot as i32;
        let hotspot_y = icon_info.yHotspot as i32;
        let (width, height) = cursor_dimensions(hbm_color, hbm_mask);
        // GetIconInfo 创建的位图由调用方释放；后续两遍渲染只需要 HICON。
        if !hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_mask);
        }
        if !hbm_color.is_invalid() {
            let _ = DeleteObject(hbm_color);
        }

        // 热点在屏幕虚拟坐标中的位置换算为帧内局部坐标；用 i64 避免负坐标极端值溢出。
        let dst_x = i64::from(ci.ptScreenPos.x) - i64::from(hotspot_x) - i64::from(frame.bounds.x);
        let dst_y = i64::from(ci.ptScreenPos.y) - i64::from(hotspot_y) - i64::from(frame.bounds.y);
        let frame_w = i64::from(frame.width());
        let frame_h = i64::from(frame.height());
        let cursor_w = i64::from(width);
        let cursor_h = i64::from(height);
        if dst_x + cursor_w <= 0 || dst_y + cursor_h <= 0 || dst_x >= frame_w || dst_y >= frame_h {
            return;
        }

        let Some(cursor_bgra) = render_cursor_two_pass(ci.hCursor, width, height) else {
            return;
        };
        blend_cursor_over_frame(
            frame,
            &cursor_bgra,
            width,
            height,
            dst_x as i32,
            dst_y as i32,
        );
    }
}

/// 读取光标位图尺寸：优先颜色位图（有 alpha 的光标），单色光标取掩码高度的一半。
fn cursor_dimensions(hbm_color: HBITMAP, hbm_mask: HBITMAP) -> (u32, u32) {
    let from_color = cursor_bitmap_size(hbm_color);
    let from_mask = cursor_bitmap_size(hbm_mask).map(|(w, h)| (w, (h / 2).max(1)));
    let (width, height) = from_color.or(from_mask).unwrap_or_else(|| {
        let w = unsafe { GetSystemMetrics(SM_CXCURSOR) };
        let h = unsafe { GetSystemMetrics(SM_CYCURSOR) };
        (w.max(32) as u32, h.max(32) as u32)
    });
    (
        width.clamp(1, MAX_CURSOR_DIM),
        height.clamp(1, MAX_CURSOR_DIM),
    )
}

fn cursor_bitmap_size(hbm: HBITMAP) -> Option<(u32, u32)> {
    if hbm.is_invalid() {
        return None;
    }
    let mut bitmap = BITMAP::default();
    let copied = unsafe {
        GetObjectW(
            hbm,
            size_of::<BITMAP>() as i32,
            Some(&mut bitmap as *mut BITMAP as *mut core::ffi::c_void),
        )
    };
    if copied == 0 || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
        return None;
    }
    Some((bitmap.bmWidth as u32, bitmap.bmHeight as u32))
}

/// 复用同一块 32bpp 自顶向下 DIB 做黑/白底两遍渲染。
struct CursorRenderDib {
    // 字段析构顺序：Drop 先恢复旧位图，再释放 _dib -> mem_dc。
    _dib: OwnedBitmap,
    mem_dc: MemoryDc,
    prev: HGDIOBJ,
    bits: *mut u8,
    byte_len: usize,
}

impl CursorRenderDib {
    fn new(width: u32, height: u32) -> Result<Self, crate::CaptureError> {
        let screen_dc = ScreenDc::acquire()?;
        let raw_mem_dc = unsafe { CreateCompatibleDC(screen_dc.0) };
        if raw_mem_dc.is_invalid() {
            return Err(windows::core::Error::from_win32().into());
        }
        let mem_dc = MemoryDc(raw_mem_dc);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        let dib = unsafe { CreateDIBSection(mem_dc.0, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)? };
        let dib = OwnedBitmap(dib);
        let prev = unsafe { SelectObject(mem_dc.0, dib.0) };
        let byte_len = width as usize * height as usize * 4;
        Ok(Self {
            _dib: dib,
            mem_dc,
            prev,
            bits: bits as *mut u8,
            byte_len,
        })
    }
}

impl Drop for CursorRenderDib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc.0, self.prev);
        }
    }
}

fn render_cursor_two_pass(hicon: HCURSOR, width: u32, height: u32) -> Option<Vec<u8>> {
    let canvas = match CursorRenderDib::new(width, height) {
        Ok(canvas) => canvas,
        Err(err) => {
            warn!("failed to create cursor compositing DIB ({err})");
            return None;
        }
    };

    let mut black = vec![0u8; canvas.byte_len];
    let mut white = vec![0u8; canvas.byte_len];
    if !draw_cursor_pass(&canvas, hicon, width, height, false, &mut black) {
        return None;
    }
    if !draw_cursor_pass(&canvas, hicon, width, height, true, &mut white) {
        return None;
    }
    Some(reconstruct_cursor_bgra(&black, &white))
}

fn draw_cursor_pass(
    canvas: &CursorRenderDib,
    hicon: HCURSOR,
    width: u32,
    height: u32,
    white_bg: bool,
    out: &mut [u8],
) -> bool {
    unsafe {
        let pixels = std::slice::from_raw_parts_mut(canvas.bits, canvas.byte_len);
        fill_background(pixels, white_bg);
    }
    if let Err(err) = unsafe {
        DrawIconEx(
            canvas.mem_dc.0,
            0,
            0,
            hicon,
            width as i32,
            height as i32,
            0,
            HBRUSH::default(),
            DI_NORMAL,
        )
    } {
        warn!("DrawIconEx failed while rendering cursor pass ({err})");
        return false;
    }
    unsafe {
        let drawn = std::slice::from_raw_parts(canvas.bits, canvas.byte_len);
        out.copy_from_slice(drawn);
    }
    true
}

fn fill_background(pixels: &mut [u8], white: bool) {
    if white {
        pixels.fill(0xFF);
    } else {
        // 纯黑背景：BGR 清 0，alpha 写 255 模拟不透明桌面底色。
        pixels.fill(0);
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 0xFF;
        }
    }
}

/// 由黑底、白底两遍渲染结果重建光标直通 BGRA（自顶向下，alpha 0–255）。
fn reconstruct_cursor_bgra(black: &[u8], white: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; black.len()];
    for ((b, w), dst) in black
        .as_chunks::<4>()
        .0
        .iter()
        .zip(white.as_chunks::<4>().0.iter())
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        let delta_b = (i32::from(w[0]) - i32::from(b[0])).max(0);
        let delta_g = (i32::from(w[1]) - i32::from(b[1])).max(0);
        let delta_r = (i32::from(w[2]) - i32::from(b[2])).max(0);
        let alpha = 255 - delta_b.max(delta_g).max(delta_r);
        if alpha <= 0 {
            continue;
        }
        if alpha >= 255 {
            dst.copy_from_slice(&[b[0], b[1], b[2], 255]);
            continue;
        }
        let unpremultiply = |channel: u8| -> u8 {
            ((i32::from(channel) * 255 + alpha / 2) / alpha).clamp(0, 255) as u8
        };
        dst[0] = unpremultiply(b[0]);
        dst[1] = unpremultiply(b[1]);
        dst[2] = unpremultiply(b[2]);
        dst[3] = alpha as u8;
    }
    out
}

/// 把直通 BGRA 光标位图以 source-over 软件合成到不透明桌面帧。
///
/// `dst_x`/`dst_y` 为光标左上角在帧内的局部坐标（负值表示左/上越界），
/// 越界部分自动裁剪；结果帧 alpha 保持 255，`alpha == 0` 的像素不修改。
pub(crate) fn blend_cursor_over_frame(
    frame: &mut CapturedFrame,
    cursor_bgra: &[u8],
    cw: u32,
    ch: u32,
    dst_x: i32,
    dst_y: i32,
) {
    if cw == 0 || ch == 0 || frame.width() == 0 || frame.height() == 0 {
        return;
    }
    let needed = cw as usize * ch as usize * 4;
    if cursor_bgra.len() < needed {
        return;
    }

    let frame_w = i64::from(frame.width());
    let frame_h = i64::from(frame.height());
    let cur_w = i64::from(cw);
    let cur_h = i64::from(ch);
    let left = i64::from(dst_x);
    let top = i64::from(dst_y);
    let src_x0 = (-left).max(0);
    let src_y0 = (-top).max(0);
    let src_x1 = (frame_w - left).min(cur_w);
    let src_y1 = (frame_h - top).min(cur_h);
    if src_x0 >= src_x1 || src_y0 >= src_y1 {
        return;
    }

    let frame_stride = frame.width() as usize * 4;
    let cursor_stride = cw as usize * 4;
    for src_y in src_y0..src_y1 {
        let dst_y = top + src_y;
        for src_x in src_x0..src_x1 {
            let dst_x = left + src_x;
            let src_idx = src_y as usize * cursor_stride + src_x as usize * 4;
            let dst_idx = dst_y as usize * frame_stride + dst_x as usize * 4;
            let alpha = cursor_bgra[src_idx + 3];
            match alpha {
                0 => continue,
                255 => {
                    frame.bgra[dst_idx..dst_idx + 3]
                        .copy_from_slice(&cursor_bgra[src_idx..src_idx + 3]);
                }
                _ => {
                    let inv = u32::from(255 - alpha);
                    let a = u32::from(alpha);
                    for channel in 0..3 {
                        let src = u32::from(cursor_bgra[src_idx + channel]);
                        let dst = u32::from(frame.bgra[dst_idx + channel]);
                        frame.bgra[dst_idx + channel] = ((src * a + dst * inv + 127) / 255) as u8;
                    }
                }
            }
            frame.bgra[dst_idx + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{blend_cursor_over_frame, reconstruct_cursor_bgra};
    use pureshot_core::{CapturedFrame, PhysicalRect};

    fn frame(width: u32, height: u32, pixel: [u8; 4]) -> CapturedFrame {
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        for px in bgra.as_chunks_mut::<4>().0 {
            *px = pixel;
        }
        CapturedFrame::new(PhysicalRect::new(0, 0, width, height), bgra).unwrap()
    }

    fn pixel(frame: &CapturedFrame, x: u32, y: u32) -> [u8; 4] {
        let off = ((y * frame.width() + x) * 4) as usize;
        let p = &frame.bgra[off..off + 4];
        [p[0], p[1], p[2], p[3]]
    }

    fn expected_blend(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
        let a = u32::from(src[3]);
        let inv = 255 - a;
        let mix =
            |s: u8, d: u8| -> u8 { ((u32::from(s) * a + u32::from(d) * inv + 127) / 255) as u8 };
        [
            mix(src[0], dst[0]),
            mix(src[1], dst[1]),
            mix(src[2], dst[2]),
            255,
        ]
    }

    #[test]
    fn blend_places_opaque_cursor_at_offset_and_keeps_other_pixels() {
        let bg = [10, 20, 30, 255];
        let mut target = frame(5, 4, bg);
        let cursor = [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255];

        blend_cursor_over_frame(&mut target, &cursor, 2, 2, 2, 1);

        assert_eq!(pixel(&target, 2, 1), [1, 2, 3, 255]);
        assert_eq!(pixel(&target, 3, 1), [4, 5, 6, 255]);
        assert_eq!(pixel(&target, 2, 2), [7, 8, 9, 255]);
        assert_eq!(pixel(&target, 3, 2), [10, 11, 12, 255]);
        for y in 0..4 {
            for x in 0..5 {
                let inside = (x == 2 || x == 3) && (y == 1 || y == 2);
                if !inside {
                    assert_eq!(pixel(&target, x, y), bg, "unexpected change at ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn blend_handles_transparent_semi_transparent_and_opaque_pixels() {
        let bg = [100, 150, 200, 255];
        let mut target = frame(3, 1, bg);
        let cursor = [
            9, 9, 9, 0, // 全透明：不改
            50, 100, 150, 128, // 半透明：按 source-over 混合
            200, 10, 20, 255, // 不透明：覆盖
        ];

        blend_cursor_over_frame(&mut target, &cursor, 3, 1, 0, 0);

        assert_eq!(pixel(&target, 0, 0), bg);
        assert_eq!(
            pixel(&target, 1, 0),
            expected_blend([50, 100, 150, 128], bg)
        );
        assert_eq!(pixel(&target, 2, 0), [200, 10, 20, 255]);
    }

    #[test]
    fn blend_clips_cursor_at_negative_overflow_and_outside_edges() {
        let bg = [30, 60, 90, 255];
        let cursor = [
            1, 1, 1, 255, // (0,0)
            2, 2, 2, 255, // (1,0)
            3, 3, 3, 255, // (0,1)
            4, 4, 4, 255, // (1,1)
        ];

        // 左上越界：只有光标右下像素落到帧 (0,0)。
        let mut target = frame(3, 3, bg);
        blend_cursor_over_frame(&mut target, &cursor, 2, 2, -1, -1);
        assert_eq!(pixel(&target, 0, 0), [4, 4, 4, 255]);
        assert_eq!(pixel(&target, 1, 0), bg);
        assert_eq!(pixel(&target, 0, 1), bg);

        // 右下越界：只有光标左上像素落到帧 (2,2)。
        let mut target = frame(3, 3, bg);
        blend_cursor_over_frame(&mut target, &cursor, 2, 2, 2, 2);
        assert_eq!(pixel(&target, 2, 2), [1, 1, 1, 255]);
        assert_eq!(pixel(&target, 1, 2), bg);
        assert_eq!(pixel(&target, 2, 1), bg);

        // 完全在帧外（含极端偏移）不得修改帧或溢出。
        for (dst_x, dst_y) in [
            (-2, 0),
            (3, 0),
            (0, -2),
            (0, 3),
            (i32::MIN, i32::MIN),
            (i32::MAX, i32::MAX),
        ] {
            let mut target = frame(3, 3, bg);
            blend_cursor_over_frame(&mut target, &cursor, 2, 2, dst_x, dst_y);
            assert!(
                target.bgra.as_chunks::<4>().0.iter().all(|&px| px == bg),
                "frame changed for out-of-frame offset ({dst_x}, {dst_y})"
            );
        }
    }

    #[test]
    fn blend_handles_one_pixel_frame_and_degenerate_inputs() {
        let mut target = frame(1, 1, [1, 2, 3, 255]);
        blend_cursor_over_frame(&mut target, &[250, 100, 50, 255], 1, 1, 0, 0);
        assert_eq!(pixel(&target, 0, 0), [250, 100, 50, 255]);

        // 零尺寸光标 / 数据不足时安全返回，不 panic、不修改帧。
        let mut target = frame(1, 1, [1, 2, 3, 255]);
        blend_cursor_over_frame(&mut target, &[], 0, 0, 0, 0);
        blend_cursor_over_frame(&mut target, &[], 2, 2, 0, 0);
        blend_cursor_over_frame(&mut target, &[1, 2, 3, 255], 1, 1, 0, 0);
        assert_eq!(pixel(&target, 0, 0), [1, 2, 3, 255]);
    }

    #[test]
    fn reconstruct_cursor_bgra_recovers_alpha_and_color() {
        // 全透明：黑底 0、白底 255。
        let out = reconstruct_cursor_bgra(&[0, 0, 0, 255], &[255, 255, 255, 255]);
        assert_eq!(out[3], 0);

        // 全不透明：两遍结果一致，颜色原样保留。
        let out = reconstruct_cursor_bgra(&[50, 100, 150, 255], &[50, 100, 150, 255]);
        assert_eq!(out, [50, 100, 150, 255]);

        // 半透明 alpha=128：黑底为预乘色，白底比黑底亮 127。
        let out = reconstruct_cursor_bgra(&[50, 0, 0, 255], &[177, 127, 127, 255]);
        assert_eq!(out, [100, 0, 0, 128]);

        // 极低 alpha=1：按黑底反推直通色并钳到 255。
        let out = reconstruct_cursor_bgra(&[1, 0, 0, 255], &[255, 254, 254, 255]);
        assert_eq!(out, [255, 0, 0, 1]);

        // 单色/XOR 反转区域：白底比黑底暗，钳为不透明并取黑底结果（白）。
        let out = reconstruct_cursor_bgra(&[255, 255, 255, 255], &[0, 0, 0, 255]);
        assert_eq!(out, [255, 255, 255, 255]);
    }
}
