//! 非预乘 BGRA 软件像素缓冲与 Core Graphics 位图导出。
//!
//! 颜色类型直接复用共享层 `pureshot_core::Rgba`；本模块保留一致的 BGRA 布局与
//! 不透明画布 source-over 公式，并额外支持直通 alpha，供文本遮罩叠加使用。

#![allow(dead_code)] // 渲染模块先于覆盖层/工具栏调用方落地，接入后移除。

use std::ffi::c_void;

use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext,
    CGImage, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use pureshot_core::Rgba;

/// 直通 alpha 的颜色转 BGRA 字节序。
#[inline]
pub(crate) const fn to_bgra(c: Rgba) -> [u8; 4] {
    [c.b, c.g, c.r, c.a]
}

/// BGRA8、行优先、非预乘的软件位图，坐标原点在左上角。
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Bitmap {
    /// 创建指定尺寸并以 `fill` 填满的位图。
    pub fn new(width: u32, height: u32, fill: Rgba) -> Self {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .expect("位图尺寸溢出");
        let mut bgra = vec![0u8; len];
        for px in bgra.as_chunks_mut::<4>().0 {
            *px = to_bgra(fill);
        }
        Self {
            width,
            height,
            bgra,
        }
    }

    /// 读取像素；越界或缓冲区尺寸不一致时返回 `None`。
    pub fn get(&self, x: i32, y: i32) -> Option<Rgba> {
        let idx = self.index(x, y)?;
        Some(Rgba::from_bgra([
            self.bgra[idx],
            self.bgra[idx + 1],
            self.bgra[idx + 2],
            self.bgra[idx + 3],
        ]))
    }

    /// 直接写入像素（不混合）；越界时返回 `false`。
    pub fn put(&mut self, x: i32, y: i32, c: Rgba) -> bool {
        let Some(idx) = self.index(x, y) else {
            return false;
        };
        self.bgra[idx..idx + 4].copy_from_slice(&to_bgra(c));
        true
    }

    /// 直通 alpha 的 source-over 混合。
    ///
    /// 目标完全不透明时与共享层 `Surface::blend_pixel` 使用同一整数公式，
    /// 保证同一颜色在两侧得到相同像素值。
    pub fn blend_pixel(&mut self, x: i32, y: i32, c: Rgba) {
        let Some(idx) = self.index(x, y) else {
            return;
        };
        let sa = c.a as u32;
        if sa == 0 {
            return;
        }
        if sa == 255 {
            self.bgra[idx..idx + 4].copy_from_slice(&to_bgra(c));
            return;
        }

        let da = self.bgra[idx + 3] as u32;
        if da == 255 {
            let inv = 255 - sa;
            for (offset, src) in [c.b, c.g, c.r].into_iter().enumerate() {
                let dst = self.bgra[idx + offset] as u32;
                self.bgra[idx + offset] = ((src as u32 * sa + dst * inv + 127) / 255) as u8;
            }
            self.bgra[idx + 3] = 255;
            return;
        }

        // 半透明目标：先还原直通 alpha 的 source-over，再按 out_a 归一化。
        let inv = 255 - sa;
        let out_a_num = sa * 255 + da * inv;
        let blend = |src: u8, dst: u8| -> u8 {
            let num = src as u32 * sa * 255 + dst as u32 * da * inv;
            ((num + out_a_num / 2) / out_a_num).min(255) as u8
        };
        self.bgra[idx] = blend(c.b, self.bgra[idx]);
        self.bgra[idx + 1] = blend(c.g, self.bgra[idx + 1]);
        self.bgra[idx + 2] = blend(c.r, self.bgra[idx + 2]);
        self.bgra[idx + 3] = ((out_a_num + 127) / 255).min(255) as u8;
    }

    /// 填充矩形；`w` / `h` 为负或完全越界时不做任何事。
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgba) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x as i64 + w as i64).clamp(0, self.width as i64) as i32;
        let y1 = (y as i64 + h as i64).clamp(0, self.height as i64) as i32;
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        if c.a == 255 {
            let row_pixels = (x1 - x0) as usize;
            let row_bytes = row_pixels * 4;
            for py in y0..y1 {
                let start = (py as usize)
                    .checked_mul(self.width as usize)
                    .and_then(|value| value.checked_add(x0 as usize))
                    .and_then(|value| value.checked_mul(4));
                let Some(start) = start else {
                    continue;
                };
                let Some(end) = start.checked_add(row_bytes) else {
                    continue;
                };
                let Some(row) = self.bgra.get_mut(start..end) else {
                    continue;
                };
                for px in row.as_chunks_mut::<4>().0 {
                    *px = to_bgra(c);
                }
            }
        } else {
            for py in y0..y1 {
                for px in x0..x1 {
                    self.blend_pixel(px, py, c);
                }
            }
        }
    }

    /// 导出为 `CGImage`：先把非预乘 BGRA 转成预乘 BGRA，再建立位图上下文取图。
    ///
    /// `CGBitmapContextCreateImage` 会复制位图数据，因此返回的图片不依赖临时缓冲区。
    pub fn to_cg_image(&self) -> Option<CFRetained<CGImage>> {
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)?;
        if expected == 0 || self.bgra.len() < expected {
            return None;
        }
        let premultiplied = self.to_premultiplied_bgra(expected);
        // SAFETY: premultiplied 至少 expected 字节，且在图片创建完成前保持有效。
        let context = unsafe {
            new_premultiplied_bgra_context(
                premultiplied.as_ptr().cast_mut(),
                self.width as usize,
                self.height as usize,
            )
        }?;
        CGBitmapContextCreateImage(Some(&context))
    }

    /// 从 `CGImage` 读取像素为直通 alpha 位图（行优先、左上原点）。
    ///
    /// 先建立预乘 BGRA 位图上下文并翻转纵轴，把图像按其像素尺寸 1:1 绘制
    /// 到缓冲区，再逐像素反预乘。`CGImage` 的像素尺寸为 0 或上下文创建失败
    /// 时返回 `None`。
    pub fn from_cg_image(image: &CGImage) -> Option<Self> {
        let width = CGImage::width(Some(image));
        let height = CGImage::height(Some(image));
        if width == 0 || height == 0 {
            return None;
        }
        let byte_len = width.checked_mul(height)?.checked_mul(4)?;
        let mut premultiplied = vec![0u8; byte_len];
        // SAFETY: 缓冲区长度恰好 width*height*4，且在绘制完成前保持有效。
        let context =
            unsafe { new_premultiplied_bgra_context(premultiplied.as_mut_ptr(), width, height) }?;
        // 位图上下文原点在左下、y 向上；翻转后缓冲区首行对应图像顶部，
        // 与 `Bitmap` 的行优先左上约定一致。
        CGContext::translate_ctm(Some(&context), 0.0, height as f64);
        CGContext::scale_ctm(Some(&context), 1.0, -1.0);
        CGContext::draw_image(
            Some(&context),
            CGRect::new(
                CGPoint::new(0.0, 0.0),
                CGSize::new(width as f64, height as f64),
            ),
            Some(image),
        );

        for px in premultiplied.as_chunks_mut::<4>().0 {
            let a = px[3] as u32;
            if a == 0 {
                *px = [0, 0, 0, 0];
            } else if a != 255 {
                for channel in &mut px[..3] {
                    *channel = (((*channel as u32) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }

        Some(Self {
            width: width as u32,
            height: height as u32,
            bgra: premultiplied,
        })
    }

    /// 转为预乘 BGRA；参数是参与转换的字节数。
    fn to_premultiplied_bgra(&self, byte_len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(byte_len);
        for px in self.bgra[..byte_len].as_chunks::<4>().0 {
            let a = px[3] as u32;
            if a == 255 {
                out.extend_from_slice(px);
            } else if a == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                out.push(((px[0] as u32 * a + 127) / 255) as u8);
                out.push(((px[1] as u32 * a + 127) / 255) as u8);
                out.push(((px[2] as u32 * a + 127) / 255) as u8);
                out.push(px[3]);
            }
        }
        out
    }

    #[inline]
    fn index(&self, x: i32, y: i32) -> Option<usize> {
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height {
            return None;
        }
        let idx = (y as usize)
            .checked_mul(self.width as usize)?
            .checked_add(x as usize)?
            .checked_mul(4)?;
        (idx.checked_add(4)? <= self.bgra.len()).then_some(idx)
    }
}

/// 预乘 BGRA 的 `CGBitmapInfo` 组合：alpha 在前 + 32 位小端字节序。
#[inline]
pub(crate) fn premultiplied_bgra_bitmap_info() -> u32 {
    CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0
}

/// sRGB 色彩空间；旧系统取不到时回退到设备 RGB。
pub(crate) fn srgb_color_space() -> Option<CFRetained<CGColorSpace>> {
    // SAFETY: kCGColorSpaceSRGB 是 Core Graphics 导出的常量 CFString。
    let srgb = unsafe { kCGColorSpaceSRGB };
    CGColorSpace::with_name(Some(srgb)).or_else(CGColorSpace::new_device_rgb)
}

/// 在调用方提供的预乘 BGRA 缓冲区上建立位图上下文。
///
/// # Safety
///
/// `data` 至少要能写入 `width * height * 4` 字节，并在返回的上下文存活期间保持有效。
pub(crate) unsafe fn new_premultiplied_bgra_context(
    data: *mut u8,
    width: usize,
    height: usize,
) -> Option<CFRetained<CGContext>> {
    if width == 0 || height == 0 {
        return None;
    }
    let row_bytes = width.checked_mul(4)?;
    let space = srgb_color_space()?;
    // SAFETY: 由调用方保证缓冲区尺寸与生命周期。
    unsafe {
        CGBitmapContextCreate(
            data.cast::<c_void>(),
            width,
            height,
            8,
            row_bytes,
            Some(&space),
            premultiplied_bgra_bitmap_info(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: Rgba = Rgba::new(0, 0, 0, 255);

    #[test]
    fn new_fills_requested_size_and_color() {
        let bitmap = Bitmap::new(3, 2, Rgba::new(10, 20, 30, 40));
        assert_eq!(bitmap.width, 3);
        assert_eq!(bitmap.height, 2);
        assert_eq!(bitmap.bgra.len(), 24);
        assert_eq!(bitmap.bgra[0..4], [30, 20, 10, 40]);
        assert_eq!(bitmap.get(2, 1), Some(Rgba::new(10, 20, 30, 40)));
        assert_eq!(bitmap.get(3, 1), None);
        assert_eq!(bitmap.get(-1, 0), None);
    }

    #[test]
    fn fill_rect_clips_to_bounds() {
        let mut bitmap = Bitmap::new(4, 4, BLACK);
        bitmap.fill_rect(-2, -2, 3, 3, Rgba::new(255, 0, 0, 255));
        assert_eq!(bitmap.get(0, 0), Some(Rgba::new(255, 0, 0, 255)));
        assert_eq!(bitmap.get(1, 1), Some(BLACK));

        bitmap.fill_rect(2, 2, 100, 100, Rgba::new(0, 255, 0, 255));
        assert_eq!(bitmap.get(3, 3), Some(Rgba::new(0, 255, 0, 255)));
        assert_eq!(bitmap.get(1, 3), Some(BLACK));
    }

    #[test]
    fn blend_pixel_uses_shared_opaque_rounding() {
        let mut bitmap = Bitmap::new(1, 1, BLACK);
        bitmap.blend_pixel(0, 0, Rgba::new(255, 255, 255, 128));
        // (255 * 128 + 0 * 127 + 127) / 255 = 128
        assert_eq!(bitmap.get(0, 0), Some(Rgba::new(128, 128, 128, 255)));
    }

    #[test]
    fn blend_pixel_keeps_straight_alpha_on_transparent_destination() {
        let mut bitmap = Bitmap::new(1, 1, Rgba::new(0, 0, 0, 0));
        bitmap.blend_pixel(0, 0, Rgba::new(200, 100, 50, 128));
        assert_eq!(bitmap.get(0, 0), Some(Rgba::new(200, 100, 50, 128)));
    }

    #[test]
    fn premultiply_converts_bgra_and_alpha() {
        let mut bitmap = Bitmap::new(2, 1, BLACK);
        bitmap.put(0, 0, Rgba::new(200, 100, 50, 128));
        bitmap.put(1, 0, Rgba::new(10, 20, 30, 0));

        let premultiplied = bitmap.to_premultiplied_bgra(bitmap.bgra.len());
        assert_eq!(premultiplied[0..4], [25, 50, 100, 128]);
        assert_eq!(premultiplied[4..8], [0, 0, 0, 0]);
    }

    #[test]
    fn to_cg_image_exports_expected_size() {
        let bitmap = Bitmap::new(3, 2, Rgba::new(1, 2, 3, 255));
        let image = bitmap.to_cg_image().expect("CGImage");
        assert_eq!(CGImage::width(Some(&image)), 3);
        assert_eq!(CGImage::height(Some(&image)), 2);
    }

    #[test]
    fn empty_or_inconsistent_bitmap_has_no_cg_image() {
        assert!(Bitmap::new(0, 4, BLACK).to_cg_image().is_none());

        let mut bitmap = Bitmap::new(2, 2, BLACK);
        bitmap.bgra.truncate(4);
        assert!(bitmap.to_cg_image().is_none());
    }
}
