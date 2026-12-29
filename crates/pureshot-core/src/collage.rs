//! 多图拼接纯逻辑：方向/尺寸布局、背景填充与缩放合成。
//!
//! 不依赖平台 API：输入为已解码的 `CapturedFrame` 列表与拼接选项，输出布局矩形或合成后的 BGRA 帧。
//! 同时提供 `compose_collage_fit` 供选项窗口缩放预览，与 `compose_collage` 共用同一套布局。

use crate::color::Rgba;
use crate::frame::CapturedFrame;
use crate::geometry::PhysicalRect;

/// 拼接输出单边像素上限（与图片解码上限保持一致）。
pub const MAX_COLLAGE_SIDE: u32 = 16_384;
/// 拼接输出总像素上限（1 亿像素，避免一次性分配超大缓冲）。
pub const MAX_COLLAGE_PIXELS: u64 = 100_000_000;

/// 拼接排列方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollageDirection {
    /// 纵向：自上而下堆叠（统一宽度时按最大宽度等比缩放）。
    Vertical,
    /// 横向：自左而右排列（统一高度时按最大高度等比缩放）。
    Horizontal,
}

impl CollageDirection {
    pub const ALL: [Self; 2] = [Self::Vertical, Self::Horizontal];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Vertical => "纵向",
            Self::Horizontal => "横向",
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Vertical => "vertical",
            Self::Horizontal => "horizontal",
        }
    }
}

/// 拼接尺寸模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollageSizing {
    /// 保持每张图原始像素尺寸（输出另一方向取最大值，较小者居中）。
    Original,
    /// 纵向拼接统一到最大宽度、横向拼接统一到最大高度，其余方向等比缩放。
    Uniform,
}

impl CollageSizing {
    pub const ALL: [Self; 2] = [Self::Original, Self::Uniform];

    /// 尺寸模式在当前方向下的界面标签。
    pub const fn label(self, direction: CollageDirection) -> &'static str {
        match (self, direction) {
            (Self::Original, _) => "原尺寸",
            (Self::Uniform, CollageDirection::Vertical) => "统一宽度",
            (Self::Uniform, CollageDirection::Horizontal) => "统一高度",
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Uniform => "uniform",
        }
    }
}

/// 拼接背景预设（间隙与居中留白使用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollageBackground {
    Transparent,
    White,
    LightGray,
    Dark,
}

impl CollageBackground {
    pub const ALL: [Self; 4] = [Self::Transparent, Self::White, Self::LightGray, Self::Dark];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Transparent => "透明",
            Self::White => "白色",
            Self::LightGray => "浅灰",
            Self::Dark => "深色",
        }
    }

    pub const fn rgba(self) -> Rgba {
        match self {
            Self::Transparent => Rgba::new(0, 0, 0, 0),
            Self::White => Rgba::new(0xFF, 0xFF, 0xFF, 0xFF),
            Self::LightGray => Rgba::new(0xF0, 0xF2, 0xF5, 0xFF),
            Self::Dark => Rgba::new(0x1F, 0x23, 0x29, 0xFF),
        }
    }

    /// 按背景色反查预设；未知颜色返回 `None`（调用方按自定义色处理）。
    pub fn from_rgba(color: Rgba) -> Option<Self> {
        Self::ALL.into_iter().find(|bg| bg.rgba() == color)
    }
}

/// 拼接选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollageOptions {
    pub direction: CollageDirection,
    pub sizing: CollageSizing,
    /// 图片之间的间距（像素）；输出四周不额外加边距。
    pub spacing: u32,
    /// 间隙与居中留白的背景色；alpha 为 0 时导出透明背景。
    pub background: Rgba,
}

impl Default for CollageOptions {
    fn default() -> Self {
        Self {
            direction: CollageDirection::Vertical,
            sizing: CollageSizing::Original,
            spacing: 8,
            background: CollageBackground::White.rgba(),
        }
    }
}

/// 拼接参数错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollageError {
    /// 没有可拼接的图片。
    Empty,
    /// 输出尺寸超过单边 16384 或总像素 1 亿上限。
    TooLarge { width: u32, height: u32 },
}

impl std::fmt::Display for CollageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "没有可拼接的图片"),
            Self::TooLarge { width, height } => write!(
                f,
                "拼接结果 {width} × {height} 过大（单边不超过 {MAX_COLLAGE_SIDE}，总像素不超过 1 亿）"
            ),
        }
    }
}

impl std::error::Error for CollageError {}

/// 单张图片在输出画布中的落位（局部坐标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollagePlacement {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 拼接布局：输出尺寸与按输入顺序排列的落位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollageLayout {
    pub width: u32,
    pub height: u32,
    pub placements: Vec<CollagePlacement>,
}

fn checked_total(width: u64, height: u64) -> Result<(u32, u32), CollageError> {
    let too_large = || CollageError::TooLarge {
        width: width.min(u64::from(u32::MAX)) as u32,
        height: height.min(u64::from(u32::MAX)) as u32,
    };
    if width == 0 || height == 0 {
        return Err(CollageError::Empty);
    }
    if width > u64::from(MAX_COLLAGE_SIDE)
        || height > u64::from(MAX_COLLAGE_SIDE)
        || width.saturating_mul(height) > MAX_COLLAGE_PIXELS
        || width > u64::from(u32::MAX)
        || height > u64::from(u32::MAX)
    {
        return Err(too_large());
    }
    Ok((width as u32, height as u32))
}

/// 计算拼接布局：按方向决定堆叠轴，按尺寸模式决定是否等比统一宽度/高度。
///
/// - 纵向：输出宽度取各图（缩放后）最大宽度，较窄者水平居中；图片间距为 `spacing`。
/// - 横向：输出高度取各图（缩放后）最大高度，较矮者垂直居中。
pub fn collage_layout(
    sizes: &[(u32, u32)],
    options: &CollageOptions,
) -> Result<CollageLayout, CollageError> {
    if sizes.is_empty() || sizes.iter().any(|&(w, h)| w == 0 || h == 0) {
        return Err(CollageError::Empty);
    }

    let scaled: Vec<(u32, u32)> = match options.sizing {
        CollageSizing::Original => sizes.to_vec(),
        CollageSizing::Uniform => match options.direction {
            CollageDirection::Vertical => {
                let target_w = sizes.iter().map(|&(w, _)| w).max().unwrap_or(1);
                sizes
                    .iter()
                    .map(|&(w, h)| {
                        let scaled_h =
                            (u64::from(h) * u64::from(target_w) + u64::from(w) / 2) / u64::from(w);
                        (target_w, (scaled_h.max(1).min(u64::from(u32::MAX))) as u32)
                    })
                    .collect()
            }
            CollageDirection::Horizontal => {
                let target_h = sizes.iter().map(|&(_, h)| h).max().unwrap_or(1);
                sizes
                    .iter()
                    .map(|&(w, h)| {
                        let scaled_w =
                            (u64::from(w) * u64::from(target_h) + u64::from(h) / 2) / u64::from(h);
                        ((scaled_w.max(1).min(u64::from(u32::MAX))) as u32, target_h)
                    })
                    .collect()
            }
        },
    };

    let count = scaled.len();
    let gaps = (count as u64).saturating_sub(1) * u64::from(options.spacing);
    let mut placements = Vec::with_capacity(count);

    match options.direction {
        CollageDirection::Vertical => {
            let max_w = scaled.iter().map(|&(w, _)| u64::from(w)).max().unwrap_or(0);
            let total_h: u64 = scaled
                .iter()
                .map(|&(_, h)| u64::from(h))
                .fold(0u64, |acc, h| acc.saturating_add(h))
                .saturating_add(gaps);
            let (out_w, out_h) = checked_total(max_w, total_h)?;
            let mut y: u64 = 0;
            for &(w, h) in &scaled {
                let x = (max_w - u64::from(w)) / 2;
                placements.push(CollagePlacement {
                    x: x.min(i32::MAX as u64) as i32,
                    y: y.min(i32::MAX as u64) as i32,
                    width: w,
                    height: h,
                });
                y = y
                    .saturating_add(u64::from(h))
                    .saturating_add(u64::from(options.spacing));
            }
            Ok(CollageLayout {
                width: out_w,
                height: out_h,
                placements,
            })
        }
        CollageDirection::Horizontal => {
            let max_h = scaled.iter().map(|&(_, h)| u64::from(h)).max().unwrap_or(0);
            let total_w: u64 = scaled
                .iter()
                .map(|&(w, _)| u64::from(w))
                .fold(0u64, |acc, w| acc.saturating_add(w))
                .saturating_add(gaps);
            let (out_w, out_h) = checked_total(total_w, max_h)?;
            let mut x: u64 = 0;
            for &(w, h) in &scaled {
                let y = (max_h - u64::from(h)) / 2;
                placements.push(CollagePlacement {
                    x: x.min(i32::MAX as u64) as i32,
                    y: y.min(i32::MAX as u64) as i32,
                    width: w,
                    height: h,
                });
                x = x
                    .saturating_add(u64::from(w))
                    .saturating_add(u64::from(options.spacing));
            }
            Ok(CollageLayout {
                width: out_w,
                height: out_h,
                placements,
            })
        }
    }
}

/// 使用双线性插值把 BGRA 源缓冲缩放到目标尺寸；目标与源尺寸相同时返回原样拷贝。
///
/// 透明通道按逐通道线性插值（截图/标注素材均以不透明像素为主），实现简单且足够平滑。
pub fn scale_bgra_bilinear(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<u8> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Vec::new();
    }
    let mut out = vec![0u8; dst_w * dst_h * 4];
    if src_w == dst_w && src_h == dst_h {
        let copy = src.len().min(out.len());
        out[..copy].copy_from_slice(&src[..copy]);
        return out;
    }

    let sx_ratio = src_w as f64 / dst_w as f64;
    let sy_ratio = src_h as f64 / dst_h as f64;
    let max_sx = (src_w - 1) as f64;
    let max_sy = (src_h - 1) as f64;

    // 预计算每列的左右源坐标与水平权重，行内复用。
    let mut col_x0 = vec![0usize; dst_w];
    let mut col_x1 = vec![0usize; dst_w];
    let mut col_fx = vec![0.0f32; dst_w];
    for dx in 0..dst_w {
        let sx = ((dx as f64 + 0.5) * sx_ratio - 0.5).clamp(0.0, max_sx);
        let x0 = sx.floor() as usize;
        let x1 = (x0 + 1).min(src_w - 1);
        col_x0[dx] = x0;
        col_x1[dx] = x1;
        col_fx[dx] = (sx - x0 as f64) as f32;
    }

    for dy in 0..dst_h {
        let sy = ((dy as f64 + 0.5) * sy_ratio - 0.5).clamp(0.0, max_sy);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let fy = (sy - y0 as f64) as f32;
        let row0 = y0 * src_w * 4;
        let row1 = y1 * src_w * 4;
        let dst_row = dy * dst_w * 4;
        for dx in 0..dst_w {
            let fx = col_fx[dx];
            let i00 = row0 + col_x0[dx] * 4;
            let i10 = row0 + col_x1[dx] * 4;
            let i01 = row1 + col_x0[dx] * 4;
            let i11 = row1 + col_x1[dx] * 4;
            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;
            let d = dst_row + dx * 4;
            for c in 0..4 {
                let v = src[i00 + c] as f32 * w00
                    + src[i10 + c] as f32 * w10
                    + src[i01 + c] as f32 * w01
                    + src[i11 + c] as f32 * w11;
                out[d + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// 把 BGRA 源帧缩放拷贝到目标 BGRA 缓冲的局部矩形内（裁剪到目标边界）。
fn blit_scaled_to_bgra(
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
    src: &[u8],
    src_w: usize,
    src_h: usize,
    rect: (i32, i32, u32, u32),
) {
    let (rx, ry, rw, rh) = rect;
    if rw == 0 || rh == 0 || src_w == 0 || src_h == 0 {
        return;
    }
    let scaled = scale_bgra_bilinear(src, src_w, src_h, rw as usize, rh as usize);
    for row in 0..rh as i32 {
        let py = ry + row;
        if py < 0 || py >= dst_h as i32 {
            continue;
        }
        let src_row = row as usize * rw as usize * 4;
        for col in 0..rw as i32 {
            let px = rx + col;
            if px < 0 || px >= dst_w as i32 {
                continue;
            }
            let s = src_row + col as usize * 4;
            let d = (py as usize * dst_w + px as usize) * 4;
            dst[d..d + 4].copy_from_slice(&scaled[s..s + 4]);
        }
    }
}

/// 按给定缩放系数（`0 < scale <= 1`）从布局合成输出帧；完整合成传 `1.0`。
fn compose_from_layout(
    frames: &[CapturedFrame],
    options: &CollageOptions,
    layout: &CollageLayout,
    scale: f64,
) -> Result<CapturedFrame, CollageError> {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale.min(1.0)
    } else {
        1.0
    };
    let out_w = ((layout.width as f64 * scale).round() as u64).max(1);
    let out_h = ((layout.height as f64 * scale).round() as u64).max(1);
    let (out_w, out_h) = if scale >= 1.0 {
        (layout.width, layout.height)
    } else {
        checked_total(out_w, out_h)?
    };

    let mut bgra = vec![0u8; out_w as usize * out_h as usize * 4];
    // 背景填充：BGRA 字节序，alpha 原样保留（透明背景 alpha=0）。
    let bg = [
        options.background.b,
        options.background.g,
        options.background.r,
        options.background.a,
    ];
    if bg != [0, 0, 0, 0] {
        for px in bgra.as_chunks_mut::<4>().0 {
            *px = bg;
        }
    }

    for (frame, placement) in frames.iter().zip(layout.placements.iter()) {
        let (rx, ry, rw, rh) = if scale >= 1.0 {
            (placement.x, placement.y, placement.width, placement.height)
        } else {
            (
                (placement.x as f64 * scale).round() as i32,
                (placement.y as f64 * scale).round() as i32,
                ((placement.width as f64 * scale).round() as u32).max(1),
                ((placement.height as f64 * scale).round() as u32).max(1),
            )
        };
        let src_w = frame.width() as usize;
        let src_h = frame.height() as usize;
        if rw as usize == src_w && rh as usize == src_h {
            // 原样拷贝（含透明像素）。
            for row in 0..rh as i32 {
                let py = ry + row;
                if py < 0 || py >= out_h as i32 {
                    continue;
                }
                let src_row = row as usize * src_w * 4;
                for col in 0..rw as i32 {
                    let px = rx + col;
                    if px < 0 || px >= out_w as i32 {
                        continue;
                    }
                    let s = src_row + col as usize * 4;
                    let d = (py as usize * out_w as usize + px as usize) * 4;
                    bgra[d..d + 4].copy_from_slice(&frame.bgra[s..s + 4]);
                }
            }
        } else {
            blit_scaled_to_bgra(
                &mut bgra,
                out_w as usize,
                out_h as usize,
                &frame.bgra,
                src_w,
                src_h,
                (rx, ry, rw, rh),
            );
        }
    }

    CapturedFrame::new(PhysicalRect::new(0, 0, out_w, out_h), bgra).map_err(|_| {
        CollageError::TooLarge {
            width: out_w,
            height: out_h,
        }
    })
}

/// 按选项把多张帧完整合成一张新帧（输出原点为 `(0, 0)`）。
pub fn compose_collage(
    frames: &[CapturedFrame],
    options: &CollageOptions,
) -> Result<CapturedFrame, CollageError> {
    if frames.is_empty() {
        return Err(CollageError::Empty);
    }
    let sizes: Vec<(u32, u32)> = frames.iter().map(|f| (f.width(), f.height())).collect();
    let layout = collage_layout(&sizes, options)?;
    compose_from_layout(frames, options, &layout, 1.0)
}

/// 把多张帧合成为不超过 `max_width × max_height` 的预览帧：等比缩小且绝不放大。
///
/// 直接按缩放后的落位逐张缩放，避免先合成完整大图再缩小带来的额外内存峰值。
pub fn compose_collage_fit(
    frames: &[CapturedFrame],
    options: &CollageOptions,
    max_width: u32,
    max_height: u32,
) -> Result<CapturedFrame, CollageError> {
    if frames.is_empty() {
        return Err(CollageError::Empty);
    }
    let max_w = max_width.max(1);
    let max_h = max_height.max(1);
    let sizes: Vec<(u32, u32)> = frames.iter().map(|f| (f.width(), f.height())).collect();
    let layout = collage_layout(&sizes, options)?;
    let fx = max_w as f64 / layout.width as f64;
    let fy = max_h as f64 / layout.height as f64;
    let scale = fx.min(fy).min(1.0);
    compose_from_layout(frames, options, &layout, scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_frame(w: u32, h: u32, bgra: [u8; 4]) -> CapturedFrame {
        CapturedFrame::new(PhysicalRect::new(0, 0, w, h), bgra.repeat((w * h) as usize)).unwrap()
    }

    fn px(frame: &CapturedFrame, x: u32, y: u32) -> [u8; 4] {
        let off = ((y as usize) * frame.width() as usize + x as usize) * 4;
        let mut out = [0u8; 4];
        out.copy_from_slice(&frame.bgra[off..off + 4]);
        out
    }

    const RED_BGRA: [u8; 4] = [0x00, 0x00, 0xFF, 0xFF];
    const GREEN_BGRA: [u8; 4] = [0x00, 0xFF, 0x00, 0xFF];
    const BLUE_BGRA: [u8; 4] = [0xFF, 0x00, 0x00, 0xFF];

    #[test]
    fn layout_vertical_original_centers_and_spaces() {
        let options = CollageOptions {
            direction: CollageDirection::Vertical,
            sizing: CollageSizing::Original,
            spacing: 10,
            background: CollageBackground::White.rgba(),
        };
        let layout = collage_layout(&[(100, 50), (60, 80)], &options).unwrap();
        assert_eq!((layout.width, layout.height), (100, 140));
        assert_eq!(
            layout.placements,
            vec![
                CollagePlacement {
                    x: 0,
                    y: 0,
                    width: 100,
                    height: 50
                },
                CollagePlacement {
                    x: 20,
                    y: 60,
                    width: 60,
                    height: 80
                },
            ]
        );
    }

    #[test]
    fn layout_horizontal_original_centers_and_spaces() {
        let options = CollageOptions {
            direction: CollageDirection::Horizontal,
            sizing: CollageSizing::Original,
            spacing: 6,
            background: CollageBackground::White.rgba(),
        };
        let layout = collage_layout(&[(100, 50), (60, 80)], &options).unwrap();
        assert_eq!((layout.width, layout.height), (166, 80));
        assert_eq!(
            layout.placements,
            vec![
                CollagePlacement {
                    x: 0,
                    y: 15,
                    width: 100,
                    height: 50
                },
                CollagePlacement {
                    x: 106,
                    y: 0,
                    width: 60,
                    height: 80
                },
            ]
        );
    }

    #[test]
    fn layout_uniform_vertical_scales_to_max_width() {
        let options = CollageOptions {
            direction: CollageDirection::Vertical,
            sizing: CollageSizing::Uniform,
            spacing: 4,
            background: CollageBackground::White.rgba(),
        };
        let layout = collage_layout(&[(100, 50), (200, 100), (50, 33)], &options).unwrap();
        assert_eq!((layout.width, layout.height), (200, 100 + 100 + 132 + 8));
        assert_eq!(layout.placements[0].width, 200);
        assert_eq!(layout.placements[0].height, 100);
        assert_eq!(layout.placements[1].width, 200);
        assert_eq!(layout.placements[1].height, 100);
        assert_eq!(layout.placements[2].width, 200);
        assert_eq!(layout.placements[2].height, 132);
        assert_eq!(layout.placements[2].y, 208);
    }

    #[test]
    fn layout_uniform_horizontal_uses_max_height() {
        let options = CollageOptions {
            direction: CollageDirection::Horizontal,
            sizing: CollageSizing::Uniform,
            spacing: 0,
            background: CollageBackground::White.rgba(),
        };
        let layout = collage_layout(&[(100, 50), (30, 100)], &options).unwrap();
        assert_eq!((layout.width, layout.height), (230, 100));
        assert_eq!(
            layout.placements[0],
            CollagePlacement {
                x: 0,
                y: 0,
                width: 200,
                height: 100
            }
        );
        assert_eq!(
            layout.placements[1],
            CollagePlacement {
                x: 200,
                y: 0,
                width: 30,
                height: 100
            }
        );
    }

    #[test]
    fn layout_rejects_empty_and_too_large() {
        assert_eq!(
            collage_layout(&[], &CollageOptions::default()),
            Err(CollageError::Empty)
        );
        let options = CollageOptions::default();
        assert_eq!(
            collage_layout(&[(10000, 10000), (10000, 10000)], &options),
            Err(CollageError::TooLarge {
                width: 10000,
                height: 20008
            })
        );
        // 单边未超 16384 但总像素超过 1 亿：横向 16384 × 8000 列。
        let wide = CollageOptions {
            direction: CollageDirection::Horizontal,
            sizing: CollageSizing::Original,
            spacing: 0,
            background: CollageBackground::White.rgba(),
        };
        assert!(matches!(
            collage_layout(&[(16384, 8000), (1, 1)], &wide),
            Err(CollageError::TooLarge { .. })
        ));
    }

    #[test]
    fn compose_vertical_original_fills_background_and_copies_pixels() {
        let frames = vec![solid_frame(4, 2, RED_BGRA), solid_frame(2, 4, BLUE_BGRA)];
        let options = CollageOptions {
            direction: CollageDirection::Vertical,
            sizing: CollageSizing::Original,
            spacing: 2,
            background: Rgba::from_bgra(GREEN_BGRA),
        };
        let out = compose_collage(&frames, &options).unwrap();
        assert_eq!((out.width(), out.height()), (4, 8));
        assert_eq!(out.bounds, PhysicalRect::new(0, 0, 4, 8));
        // 第一张占满顶部两行。
        assert_eq!(px(&out, 0, 0), RED_BGRA);
        assert_eq!(px(&out, 3, 1), RED_BGRA);
        // 间距两行全是背景色。
        assert_eq!(px(&out, 0, 2), GREEN_BGRA);
        assert_eq!(px(&out, 3, 3), GREEN_BGRA);
        // 第二张宽 2，水平居中在 x=1..3，左右各 1 列背景。
        assert_eq!(px(&out, 0, 4), GREEN_BGRA);
        assert_eq!(px(&out, 1, 4), BLUE_BGRA);
        assert_eq!(px(&out, 2, 7), BLUE_BGRA);
        assert_eq!(px(&out, 3, 7), GREEN_BGRA);
    }

    #[test]
    fn compose_horizontal_transparent_background_keeps_zero_alpha_in_gap() {
        let frames = vec![solid_frame(2, 2, RED_BGRA), solid_frame(2, 2, BLUE_BGRA)];
        let options = CollageOptions {
            direction: CollageDirection::Horizontal,
            sizing: CollageSizing::Original,
            spacing: 1,
            background: CollageBackground::Transparent.rgba(),
        };
        let out = compose_collage(&frames, &options).unwrap();
        assert_eq!((out.width(), out.height()), (5, 2));
        assert_eq!(px(&out, 0, 0), RED_BGRA);
        assert_eq!(px(&out, 2, 0), [0, 0, 0, 0]);
        assert_eq!(px(&out, 3, 0), BLUE_BGRA);
    }

    #[test]
    fn compose_uniform_scales_smaller_frame_to_target_width() {
        // 第二张 2×2 蓝块缩放到 4×4，整体颜色保持一致且目标尺寸正确。
        let frames = vec![solid_frame(4, 2, RED_BGRA), solid_frame(2, 2, BLUE_BGRA)];
        let options = CollageOptions {
            direction: CollageDirection::Vertical,
            sizing: CollageSizing::Uniform,
            spacing: 0,
            background: CollageBackground::White.rgba(),
        };
        let out = compose_collage(&frames, &options).unwrap();
        assert_eq!((out.width(), out.height()), (4, 6));
        assert_eq!(px(&out, 0, 0), RED_BGRA);
        assert_eq!(px(&out, 3, 1), RED_BGRA);
        assert_eq!(px(&out, 0, 2), BLUE_BGRA);
        assert_eq!(px(&out, 3, 5), BLUE_BGRA);
    }

    #[test]
    fn compose_collage_fit_preserves_aspect_and_never_upscales() {
        let frames = vec![
            solid_frame(100, 200, RED_BGRA),
            solid_frame(100, 200, BLUE_BGRA),
        ];
        let options = CollageOptions {
            direction: CollageDirection::Vertical,
            sizing: CollageSizing::Original,
            spacing: 0,
            background: CollageBackground::White.rgba(),
        };
        let fit = compose_collage_fit(&frames, &options, 50, 100).unwrap();
        assert_eq!((fit.width(), fit.height()), (25, 100));
        assert_eq!(px(&fit, 0, 0), RED_BGRA);
        assert_eq!(px(&fit, 24, 99), BLUE_BGRA);

        let big = compose_collage_fit(&frames, &options, 500, 500).unwrap();
        assert_eq!((big.width(), big.height()), (100, 400));
    }

    #[test]
    fn compose_empty_frames_returns_empty_error() {
        assert_eq!(
            compose_collage(&[], &CollageOptions::default()).unwrap_err(),
            CollageError::Empty
        );
        assert_eq!(
            compose_collage_fit(&[], &CollageOptions::default(), 100, 100).unwrap_err(),
            CollageError::Empty
        );
    }

    #[test]
    fn scale_bgra_bilinear_preserves_solid_color_and_handles_one_pixel() {
        let src = BLUE_BGRA.repeat(4);
        let scaled = scale_bgra_bilinear(&src, 2, 2, 5, 3);
        assert_eq!(scaled.len(), 5 * 3 * 4);
        for px in scaled.as_chunks::<4>().0 {
            assert_eq!(*px, BLUE_BGRA);
        }
        let single = scale_bgra_bilinear(&GREEN_BGRA, 1, 1, 3, 2);
        assert_eq!(single.len(), 3 * 2 * 4);
        for px in single.as_chunks::<4>().0 {
            assert_eq!(*px, GREEN_BGRA);
        }
        // 同尺寸直接拷贝。
        assert_eq!(scale_bgra_bilinear(&src, 2, 2, 2, 2), src);
    }

    #[test]
    fn background_presets_roundtrip_and_labels() {
        for bg in CollageBackground::ALL {
            assert_eq!(CollageBackground::from_rgba(bg.rgba()), Some(bg));
            assert!(!bg.label().is_empty());
        }
        assert_eq!(CollageBackground::from_rgba(Rgba::new(1, 2, 3, 255)), None);
        assert_eq!(
            CollageSizing::Uniform.label(CollageDirection::Vertical),
            "统一宽度"
        );
        assert_eq!(
            CollageSizing::Uniform.label(CollageDirection::Horizontal),
            "统一高度"
        );
        assert_eq!(CollageDirection::Vertical.key(), "vertical");
    }
}
