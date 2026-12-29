//! 选区成品帧的圆角、边框与阴影预设（纯内存像素处理，平台无关）。
//!
//! 输出帧以原图中心为基准向四周扩展 `padding` 像素：
//! - 边框是围绕原图外缘的圆角环（位于扩展区域内）；
//! - 原图按紧贴边框内侧的内圆角矩形裁剪，输入 alpha 与覆盖率相乘；
//! - `Card` 的阴影是外轮廓圆角矩形覆盖率经可分离盒式模糊后叠加在图像下方，
//!   半透明源图区域会透出阴影，不透明图像中心保持原像素；
//! - 扩展帧初始透明，四角与未覆盖区域 alpha 为 0。
//!
//! 只对单张成品帧执行；盒式模糊采用逐行滑动窗口与环形行缓冲，内存与
//! `shadow_width × 宽度` 同阶，不分配整帧模糊中间缓冲。不读取系统时间、
//! 不访问文件或平台 API。

use pureshot_core::{CapturedFrame, PhysicalRect};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStyle {
    pub corner_radius: u32,
    pub border_width: u32,
    /// RGBA
    pub border_color: [u8; 4],
    pub shadow_width: u32,
    /// RGBA
    pub shadow_color: [u8; 4],
    pub shadow_offset: i32,
}

/// 圆角 + 1px 边框预设。
pub const ROUNDED_STYLE: FrameStyle = FrameStyle {
    corner_radius: 12,
    border_width: 1,
    border_color: [0, 0, 0, 48],
    shadow_width: 0,
    shadow_color: [0, 0, 0, 0],
    shadow_offset: 0,
};

/// 圆角 + 边框 + 柔和阴影预设。
pub const CARD_STYLE: FrameStyle = FrameStyle {
    corner_radius: 12,
    border_width: 1,
    border_color: [0, 0, 0, 40],
    shadow_width: 16,
    shadow_color: [0, 0, 0, 64],
    shadow_offset: 4,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrameStylePreset {
    #[default]
    None,
    Rounded,
    Card,
}

impl FrameStylePreset {
    /// 解析 `"none"` / `"rounded"` / `"card"`（忽略首尾空白与大小写），未知回退 `None`。
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "rounded" => Self::Rounded,
            "card" => Self::Card,
            _ => Self::None,
        }
    }

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Rounded => "rounded",
            Self::Card => "card",
        }
    }

    /// 输出在四周扩展的像素（None=0；Rounded=border_width；
    /// Card=border_width + shadow_width + shadow_offset.max(0) 的合理对称 padding，保证四周一致）。
    pub const fn padding(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Rounded => style_padding(ROUNDED_STYLE),
            Self::Card => style_padding(CARD_STYLE),
        }
    }

    pub const fn style(self) -> Option<FrameStyle> {
        match self {
            Self::None => None,
            Self::Rounded => Some(ROUNDED_STYLE),
            Self::Card => Some(CARD_STYLE),
        }
    }
}

const fn style_padding(style: FrameStyle) -> u32 {
    let offset = if style.shadow_offset > 0 {
        style.shadow_offset as u32
    } else {
        0
    };
    style.border_width + style.shadow_width + offset
}

/// 对成品帧应用预设样式：None 返回原样 clone；其他返回四角/外圈透明的扩展帧
/// （尺寸 = 原尺寸 + 2*padding，原图中心与输出中心重合；圆角用有符号距离场覆盖率抗锯齿；
/// 边框为圆角环；Card 阴影为圆角矩形覆盖率经盒式模糊，叠加在图像下方，
/// 中心不被边框/阴影覆盖）。输入 alpha 与样式覆盖率相乘，保留透明。
pub fn apply_frame_style(frame: &CapturedFrame, preset: FrameStylePreset) -> CapturedFrame {
    match preset.style() {
        Some(style) => apply_style(frame, style),
        None => frame.clone(),
    }
}

fn apply_style(frame: &CapturedFrame, style: FrameStyle) -> CapturedFrame {
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    if width == 0 || height == 0 {
        return frame.clone();
    }
    let pad = style_padding(style) as usize;
    let out_w = width + pad * 2;
    let out_h = height + pad * 2;
    let mut out = vec![0u8; out_w * out_h * 4];

    let border = style.border_width as f32;
    let half_w = width as f32 / 2.0;
    let half_h = height as f32 / 2.0;
    let center_x = pad as f32 + half_w;
    let center_y = pad as f32 + half_h;

    // 外轮廓（含边框）与内轮廓（原图裁剪区）同心，内半径由外半径向内收缩 border_width。
    let outer_half_w = half_w + border;
    let outer_half_h = half_h + border;
    let outer_radius = (style.corner_radius as f32)
        .min(outer_half_w)
        .min(outer_half_h)
        .max(0.0);
    let inner_radius = (outer_radius - border).max(0.0).min(half_w).min(half_h);
    let outer_shape = RoundedRect {
        center_x,
        center_y,
        half_w: outer_half_w,
        half_h: outer_half_h,
        corner_radius: outer_radius,
    };
    let inner_shape = RoundedRect {
        center_x,
        center_y,
        half_w,
        half_h,
        corner_radius: inner_radius,
    };

    if style.shadow_width > 0 && style.shadow_color[3] > 0 {
        let shadow_shape = RoundedRect {
            center_y: center_y + style.shadow_offset as f32,
            ..outer_shape
        };
        draw_shadow(&mut out, out_w, out_h, style, shadow_shape);
    }

    let border_extent = style.border_width as usize;
    let border_alpha = style.border_color[3] as f32 / 255.0;
    // pad >= border_width 恒成立（见 style_padding），扩展区域与外轮廓均落在输出帧内。
    let x0 = pad.saturating_sub(border_extent);
    let y0 = pad.saturating_sub(border_extent);
    let x1 = (x0 + width + border_extent * 2).min(out_w);
    let y1 = (y0 + height + border_extent * 2).min(out_h);

    for y in y0..y1 {
        let py = y as f32 + 0.5;
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let outer_coverage = outer_shape.coverage(px, py);
            let inner_coverage = inner_shape.coverage(px, py);
            let border_coverage = (outer_coverage - inner_coverage).clamp(0.0, 1.0);
            let dst_index = (y * out_w + x) * 4;

            let sx = x as isize - pad as isize;
            let sy = y as isize - pad as isize;
            if inner_coverage > 0.0
                && sx >= 0
                && sy >= 0
                && (sx as usize) < width
                && (sy as usize) < height
            {
                let src_index = ((sy as usize) * width + (sx as usize)) * 4;
                let source_alpha = frame.bgra[src_index + 3] as f32 / 255.0;
                let image_alpha = source_alpha * inner_coverage;
                if image_alpha > 0.0 {
                    let pixel = &mut out[dst_index..dst_index + 4];
                    blend_over(
                        pixel,
                        frame.bgra[src_index],
                        frame.bgra[src_index + 1],
                        frame.bgra[src_index + 2],
                        image_alpha,
                    );
                }
            }

            if border_coverage > 0.0 && border_alpha > 0.0 {
                let pixel = &mut out[dst_index..dst_index + 4];
                blend_over(
                    pixel,
                    style.border_color[2],
                    style.border_color[1],
                    style.border_color[0],
                    border_coverage * border_alpha,
                );
            }
        }
    }

    CapturedFrame {
        bounds: PhysicalRect::new(
            frame.bounds.x - pad as i32,
            frame.bounds.y - pad as i32,
            out_w as u32,
            out_h as u32,
        ),
        bgra: out,
    }
}

/// 圆角矩形有符号距离场（像素中心坐标；内部为负）。
#[derive(Debug, Clone, Copy)]
struct RoundedRect {
    center_x: f32,
    center_y: f32,
    half_w: f32,
    half_h: f32,
    corner_radius: f32,
}

impl RoundedRect {
    fn sdf(&self, px: f32, py: f32) -> f32 {
        let qx = (px - self.center_x).abs() - (self.half_w - self.corner_radius);
        let qy = (py - self.center_y).abs() - (self.half_h - self.corner_radius);
        let outside = qx.max(0.0).hypot(qy.max(0.0));
        outside + qx.max(qy).min(0.0) - self.corner_radius
    }

    /// 以像素中心采样、1px 抗锯齿过渡的覆盖率。
    fn coverage(&self, px: f32, py: f32) -> f32 {
        coverage_from_sdf(self.sdf(px, py))
    }

    /// 计算单行的水平盒式模糊（窗口半径 `radius`，越界按 0 计）写入 `out`。
    fn horizontal_blur_row(&self, y: usize, radius: usize, cover: &mut [f32], out: &mut [f32]) {
        let width = out.len();
        if width == 0 {
            return;
        }
        let py = y as f32 + 0.5;
        for (x, slot) in cover.iter_mut().enumerate() {
            *slot = self.coverage(x as f32 + 0.5, py);
        }
        let window = (2 * radius + 1) as f32;
        let mut sum = 0.0f32;
        for value in &cover[..(radius + 1).min(width)] {
            sum += *value;
        }
        for (x, slot) in out.iter_mut().enumerate() {
            if x > 0 {
                if x > radius {
                    sum -= cover[x - radius - 1];
                }
                let add = x + radius;
                if add < width {
                    sum += cover[add];
                }
            }
            *slot = sum / window;
        }
    }
}

fn coverage_from_sdf(sdf: f32) -> f32 {
    (0.5 - sdf).clamp(0.0, 1.0)
}

/// 阴影：圆角矩形覆盖率经水平 + 垂直盒式模糊后写入输出帧（直通 alpha）。
fn draw_shadow(out: &mut [u8], out_w: usize, out_h: usize, style: FrameStyle, shape: RoundedRect) {
    let radius = style.shadow_width as usize;
    let kernel = 2 * radius + 1;
    let inv_kernel = 1.0 / kernel as f32;
    let max_alpha = style.shadow_color[3] as f32 / 255.0;

    // 环形保存最近 kernel 行的水平模糊结果，滑动垂直窗口时逐行加入/移除。
    let mut ring = vec![vec![0.0f32; out_w]; kernel];
    let mut col_sum = vec![0.0f32; out_w];
    let mut cover = vec![0.0f32; out_w];
    let mut row_buf = vec![0.0f32; out_w];

    for y in 0..radius.min(out_h) {
        shape.horizontal_blur_row(y, radius, &mut cover, &mut row_buf);
        let slot = y % kernel;
        ring[slot].copy_from_slice(&row_buf);
        for x in 0..out_w {
            col_sum[x] += row_buf[x];
        }
    }

    for y in 0..out_h {
        if y > radius {
            let outgoing_y = y - radius - 1;
            let slot = outgoing_y % kernel;
            let outgoing = &ring[slot];
            for x in 0..out_w {
                col_sum[x] -= outgoing[x];
            }
        }
        let incoming_y = y + radius;
        if incoming_y < out_h {
            shape.horizontal_blur_row(incoming_y, radius, &mut cover, &mut row_buf);
            let slot = incoming_y % kernel;
            let slot_row = &mut ring[slot];
            for x in 0..out_w {
                let value = row_buf[x];
                slot_row[x] = value;
                col_sum[x] += value;
            }
        }
        let row_start = y * out_w * 4;
        for (x, &sum) in col_sum.iter().enumerate() {
            let blurred = (sum * inv_kernel).clamp(0.0, 1.0);
            if blurred <= 0.0 {
                continue;
            }
            let alpha = (blurred * max_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            if alpha == 0 {
                continue;
            }
            let index = row_start + x * 4;
            out[index] = style.shadow_color[2];
            out[index + 1] = style.shadow_color[1];
            out[index + 2] = style.shadow_color[0];
            out[index + 3] = alpha;
        }
    }
}

/// 直通 alpha 的 source-over 合成，`dst` 为 BGRA 四字节。
fn blend_over(dst: &mut [u8], src_b: u8, src_g: u8, src_r: u8, src_alpha: f32) {
    let sa = src_alpha.clamp(0.0, 1.0);
    if sa <= 0.0 {
        return;
    }
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 {
        dst.fill(0);
        return;
    }
    let inv = 1.0 / out_a;
    let dst_weight = da * (1.0 - sa);
    dst[0] = ((src_b as f32 * sa + dst[0] as f32 * dst_weight) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[1] = ((src_g as f32 * sa + dst[1] as f32 * dst_weight) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[2] = ((src_r as f32 * sa + dst[2] as f32 * dst_weight) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_PRESETS: [FrameStylePreset; 3] = [
        FrameStylePreset::None,
        FrameStylePreset::Rounded,
        FrameStylePreset::Card,
    ];

    fn make_frame(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> CapturedFrame {
        let mut bgra = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                bgra.extend_from_slice(&pixel(x, y));
            }
        }
        CapturedFrame::new(PhysicalRect::new(10, -20, width, height), bgra).unwrap()
    }

    fn solid(width: u32, height: u32, pixel: [u8; 4]) -> CapturedFrame {
        make_frame(width, height, |_, _| pixel)
    }

    fn px(frame: &CapturedFrame, x: u32, y: u32) -> [u8; 4] {
        let index = ((y as usize) * frame.width() as usize + (x as usize)) * 4;
        frame.bgra[index..index + 4].try_into().unwrap()
    }

    #[test]
    fn preset_keys_padding_and_style_constants() {
        assert_eq!(FrameStylePreset::default(), FrameStylePreset::None);
        for (preset, key) in [
            (FrameStylePreset::None, "none"),
            (FrameStylePreset::Rounded, "rounded"),
            (FrameStylePreset::Card, "card"),
        ] {
            assert_eq!(preset.as_key(), key);
            assert_eq!(FrameStylePreset::from_key(key), preset);
        }
        assert_eq!(
            FrameStylePreset::from_key("  ROUNDED \t"),
            FrameStylePreset::Rounded
        );
        assert_eq!(FrameStylePreset::from_key("Card"), FrameStylePreset::Card);
        assert_eq!(FrameStylePreset::from_key(""), FrameStylePreset::None);
        assert_eq!(
            FrameStylePreset::from_key("unknown"),
            FrameStylePreset::None
        );

        assert_eq!(FrameStylePreset::None.padding(), 0);
        assert_eq!(
            FrameStylePreset::Rounded.padding(),
            ROUNDED_STYLE.border_width
        );
        assert_eq!(
            FrameStylePreset::Card.padding(),
            CARD_STYLE.border_width + CARD_STYLE.shadow_width + CARD_STYLE.shadow_offset as u32
        );
        assert_eq!(FrameStylePreset::None.style(), None);
        assert_eq!(FrameStylePreset::Rounded.style(), Some(ROUNDED_STYLE));
        assert_eq!(FrameStylePreset::Card.style(), Some(CARD_STYLE));

        assert_eq!(
            ROUNDED_STYLE,
            FrameStyle {
                corner_radius: 12,
                border_width: 1,
                border_color: [0, 0, 0, 48],
                shadow_width: 0,
                shadow_color: [0, 0, 0, 0],
                shadow_offset: 0,
            }
        );
        assert_eq!(
            CARD_STYLE,
            FrameStyle {
                corner_radius: 12,
                border_width: 1,
                border_color: [0, 0, 0, 40],
                shadow_width: 16,
                shadow_color: [0, 0, 0, 64],
                shadow_offset: 4,
            }
        );

        // 负 shadow_offset 不增加 padding。
        let negative = FrameStyle {
            corner_radius: 4,
            border_width: 2,
            border_color: [1, 2, 3, 4],
            shadow_width: 8,
            shadow_color: [5, 6, 7, 8],
            shadow_offset: -10,
        };
        assert_eq!(style_padding(negative), 10);
        let positive = FrameStyle {
            shadow_offset: 5,
            ..negative
        };
        assert_eq!(style_padding(positive), 15);
    }

    #[test]
    fn none_preset_returns_exact_clone() {
        let frame = make_frame(7, 5, |x, y| {
            [
                (x * 11) as u8,
                (y * 23) as u8,
                (x + y * 3 + 7) as u8,
                (200 + x + y) as u8,
            ]
        });
        let out = apply_frame_style(&frame, FrameStylePreset::None);
        assert_eq!(out.bounds, frame.bounds);
        assert_eq!(out.bgra, frame.bgra);

        let one = solid(1, 1, [1, 2, 3, 4]);
        let out = apply_frame_style(&one, FrameStylePreset::None);
        assert_eq!(out.bounds, one.bounds);
        assert_eq!(out.bgra, one.bgra);
    }

    #[test]
    fn output_size_and_center_follow_padding_for_all_presets() {
        let frame = solid(40, 30, [10, 20, 30, 255]);
        for preset in ALL_PRESETS {
            let pad = preset.padding();
            let out = apply_frame_style(&frame, preset);
            assert_eq!(out.width(), 40 + 2 * pad, "{preset:?}");
            assert_eq!(out.height(), 30 + 2 * pad, "{preset:?}");
            assert_eq!(
                out.bounds,
                PhysicalRect::new(
                    10 - pad as i32,
                    -20 - pad as i32,
                    40 + 2 * pad,
                    30 + 2 * pad
                ),
                "{preset:?}"
            );
            assert_eq!(
                out.bgra.len(),
                (out.width() as usize) * (out.height() as usize) * 4
            );

            let original_cx = frame.bounds.x as f32 + frame.bounds.width as f32 / 2.0;
            let original_cy = frame.bounds.y as f32 + frame.bounds.height as f32 / 2.0;
            let output_cx = out.bounds.x as f32 + out.bounds.width as f32 / 2.0;
            let output_cy = out.bounds.y as f32 + out.bounds.height as f32 / 2.0;
            assert_eq!(original_cx, output_cx, "{preset:?}");
            assert_eq!(original_cy, output_cy, "{preset:?}");
        }
        assert_eq!(FrameStylePreset::Rounded.padding(), 1);
        assert_eq!(FrameStylePreset::Card.padding(), 21);
    }

    #[test]
    fn rounded_corners_border_pixels_and_center() {
        let source = [10, 20, 30, 255];
        let frame = solid(40, 30, source);
        let out = apply_frame_style(&frame, FrameStylePreset::Rounded);
        assert_eq!((out.width(), out.height()), (42, 32));

        // 四角透明。
        for (x, y) in [(0, 0), (41, 0), (0, 31), (41, 31)] {
            assert_eq!(px(&out, x, y)[3], 0, "corner ({x}, {y})");
        }
        // 图片角落因内圆角裁剪而完全透明。
        assert_eq!(px(&out, 1, 1)[3], 0);
        assert_eq!(px(&out, 40, 1)[3], 0);

        // 1px 边框：最外圈为中点颜色 [0,0,0,48]（黑色半透明绘在透明底上）。
        let border = [0, 0, 0, 48];
        for (x, y) in [(21, 0), (21, 31), (0, 16), (41, 16)] {
            assert_eq!(px(&out, x, y), border, "border ({x}, {y})");
        }
        // 边框内侧第 1 行/列就是原图，宽度为 1px。
        for (x, y) in [(21, 1), (21, 30), (1, 16), (40, 16)] {
            assert_eq!(px(&out, x, y), source, "image edge ({x}, {y})");
        }
        // 中心像素与原图一致。
        assert_eq!(px(&out, 21, 16), source);
        // 圆角曲线处有抗锯齿半透明覆盖率像素。
        let aa = px(&out, 4, 4)[3];
        assert!(aa > 0 && aa < 255, "expected partial coverage, got {aa}");
    }

    #[test]
    fn card_shadow_is_nonzero_under_card_and_fades_outward() {
        let white = [255, 255, 255, 255];
        let frame = solid(60, 40, white);
        let out = apply_frame_style(&frame, FrameStylePreset::Card);
        assert_eq!((out.width(), out.height()), (102, 82));

        for (x, y) in [(0, 0), (101, 0), (0, 81), (101, 81)] {
            assert_eq!(px(&out, x, y)[3], 0, "corner ({x}, {y})");
        }

        // 不透明原图中心保持原像素，不被边框或阴影覆盖。
        assert_eq!(px(&out, 51, 41), white);
        // 顶部边框行变暗，紧邻的图片首行仍是原图白色（边框宽度 1px）。
        let top_border = px(&out, 51, 20);
        assert_eq!(&top_border[..3], &[0, 0, 0]);
        assert!(
            (50..=75).contains(&top_border[3]),
            "unexpected top border alpha: {}",
            top_border[3]
        );
        assert_eq!(px(&out, 51, 21), white);

        // 图片下方阴影有非零 alpha，并随距离外移递减。
        let a62 = px(&out, 51, 62)[3];
        let a70 = px(&out, 51, 70)[3];
        let a75 = px(&out, 51, 75)[3];
        let a79 = px(&out, 51, 79)[3];
        assert!(a62 > 0, "shadow just below image must be visible");
        assert!(a62 > a70, "expected fade: {a62} vs {a70}");
        assert!(a70 > a75, "expected fade: {a70} vs {a75}");
        assert!(a75 > a79 && a79 > 0, "expected fade: {a75} vs {a79}");
        // 阴影为黑色半透明（下缘区域无图像覆盖）。
        assert_eq!(&px(&out, 51, 62)[..3], &[0, 0, 0]);
        // 上缘远处完全透明，左右外缘也渐淡。
        assert_eq!(px(&out, 51, 2)[3], 0);
        assert_eq!(px(&out, 0, 45)[3], 0);
        let left_out = px(&out, 10, 45)[3];
        let left_in = px(&out, 15, 45)[3];
        assert!(left_in > left_out && left_out > 0);
    }

    #[test]
    fn alpha_source_is_multiplied_and_transparency_preserved() {
        // 半透源图：内部 alpha 保持，圆角/边缘覆盖率使 alpha 进一步衰减。
        let half = [20, 40, 60, 128];
        let frame = solid(40, 30, half);
        let out = apply_frame_style(&frame, FrameStylePreset::Rounded);
        assert_eq!(px(&out, 21, 16), half);
        assert_eq!(px(&out, 21, 0), [0, 0, 0, 48]);
        assert_eq!(px(&out, 0, 0)[3], 0);
        assert_eq!(px(&out, 1, 1)[3], 0);
        let mut saw_partial = false;
        for y in 0..out.height() {
            for x in 0..out.width() {
                let alpha = px(&out, x, y)[3];
                if (1..128).contains(&alpha) {
                    saw_partial = true;
                }
            }
        }
        assert!(saw_partial, "expected alpha-scaled partial coverage pixels");

        // 全透明源图：原图区域保持透明，只有边框环绘制。
        let clear = [20, 40, 60, 0];
        let frame = solid(40, 30, clear);
        let out = apply_frame_style(&frame, FrameStylePreset::Rounded);
        assert_eq!(px(&out, 21, 16), [0, 0, 0, 0]);
        assert_eq!(px(&out, 21, 0), [0, 0, 0, 48]);
        assert_eq!(px(&out, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn tiny_frames_do_not_panic_and_keep_expected_dimensions() {
        for (w, h) in [(1, 1), (2, 2), (1, 5), (5, 1), (3, 7)] {
            let frame = make_frame(w, h, |x, y| [(x + y) as u8, 10, 20, 255]);
            for preset in ALL_PRESETS {
                let pad = preset.padding();
                let out = apply_frame_style(&frame, preset);
                assert_eq!(out.width(), w + 2 * pad, "{w}x{h} {preset:?}");
                assert_eq!(out.height(), h + 2 * pad, "{w}x{h} {preset:?}");
                assert_eq!(
                    out.bgra.len(),
                    (out.width() as usize) * (out.height() as usize) * 4
                );
            }
            // 1x1 圆角预设：唯一原图像素位于中心且内覆盖率完整；极小图角落为
            // 圆弧覆盖率抗锯齿（非零但远小于 255），不要求四角全透明。
            if w == 1 && h == 1 {
                let out = apply_frame_style(&frame, FrameStylePreset::Rounded);
                assert_eq!((out.width(), out.height()), (3, 3));
                assert_eq!(px(&out, 1, 1), [0, 10, 20, 255]);
                assert_eq!(px(&out, 1, 0), [0, 0, 0, 48]);
                assert!(px(&out, 0, 0)[3] < 255);
            }
        }
    }
}
