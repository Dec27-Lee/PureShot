//! Core Text 字体探测、测量与单行文本绘制。
//!
//! 与共享层的关系：`pureshot-app-macos` 当前没有在 Cargo.toml 声明
//! `pureshot-ui` / `pureshot-core` 依赖，无法直接使用
//! `pureshot_ui::text::{TextStyle, TextStyleSpec, FontWeight}`；这里暂存一份
//! 同形的本地定义，字号语义保持一致（物理像素、已乘缩放）。待主会话补齐依赖后，
//! 应改为 re-export 并删除本地副本。
//!
//! 字体族不能沿用共享层的 Windows 值（`Microsoft YaHei UI` / `Consolas`）：
//! UI 样式统一走 [`font_family_stack`]，等宽样式使用 macOS 自带的 Menlo。

#![allow(dead_code)] // 渲染模块先于覆盖层/工具栏调用方落地，接入后移除。

use std::collections::HashMap;
use std::marker::PhantomData;
use std::ptr;
use std::sync::OnceLock;

use objc2_core_foundation::{
    CFAttributedString, CFDictionary, CFRetained, CFString, CFType, CGAffineTransform,
};
use objc2_core_graphics::{CGColor, CGContext};
use objc2_core_text::{
    kCTFontAttributeName, kCTForegroundColorAttributeName, CTFont, CTFontSymbolicTraits, CTLine,
};

use super::surface::{new_premultiplied_bgra_context, Bitmap};
use pureshot_core::Rgba;
use pureshot_ui::text::{FontWeight, TextStyle, TextStyleSpec};

/// 共享样式在 macOS 上的字体族覆盖：UI 走系统字体栈，等宽走 Menlo。
fn mac_spec(style: TextStyle, scale: f32) -> TextStyleSpec {
    let mut spec = style.spec(scale);
    spec.family = if matches!(style, TextStyle::MonoSemibold | TextStyle::MonoRegular) {
        MONO_FAMILY
    } else {
        font_family_stack()
    };
    spec
}

/// macOS UI 字体栈：对齐 CC Switch tailwind 配置中的
/// `-apple-system` → `BlinkMacSystemFont` → `SF Pro Text` → `PingFang SC` → `Hiragino Sans GB`。
///
/// 前两项是 CSS 关键字，Core Text 侧等价探测 `SF Pro Text`；全部不可用时回退
/// `Helvetica Neue`。探测结果进程内缓存，避免每次排版都创建字体。
pub fn font_family_stack() -> &'static str {
    static FAMILY: OnceLock<&'static str> = OnceLock::new();
    FAMILY.get_or_init(|| {
        const CANDIDATES: [&str; 4] = [
            "SF Pro Text",
            "PingFang SC",
            "Hiragino Sans GB",
            "Helvetica Neue",
        ];
        for name in CANDIDATES {
            if font_family_exists(name) {
                return name;
            }
        }
        "Helvetica Neue"
    })
}

/// 等宽字体：Menlo 随 macOS 自带，避免落到共享层的 Consolas。
const MONO_FAMILY: &str = "Menlo";

fn font_family_exists(name: &str) -> bool {
    let cf_name = CFString::from_str(name);
    // SAFETY: CFString 有效，matrix 允许为空；CTFontCreateWithName 总会返回最佳匹配字体。
    let font = unsafe { CTFont::with_name(&cf_name, 12.0, ptr::null()) };
    let family = unsafe { font.family_name() };
    if family.to_string().eq_ignore_ascii_case(name) {
        return true;
    }
    // 某些系统字体只暴露内部族名，再按 PostScript 名前缀兜底（如 SFProText / PingFangSC）。
    let compact_postscript = unsafe { font.post_script_name() }
        .to_string()
        .replace(' ', "")
        .to_ascii_lowercase();
    let compact_name = name.replace(' ', "").to_ascii_lowercase();
    compact_postscript.starts_with(&compact_name)
}

fn create_font(spec: TextStyleSpec) -> CFRetained<CTFont> {
    let name = CFString::from_str(spec.family);
    // SAFETY: CFString 有效，matrix 允许为空。
    let base = unsafe { CTFont::with_name(&name, spec.size_px as f64, ptr::null()) };
    match spec.weight {
        // Core Text 的 symbolic trait 只有粗体位：Semibold / Bold 落到 Bold 字面，
        // Medium 暂用 Regular。精确 500/600 字重需要 wght variation，留待后续批次。
        FontWeight::Normal | FontWeight::Medium => base,
        FontWeight::Semibold | FontWeight::Bold => {
            let bold = CTFontSymbolicTraits::TraitBold;
            // SAFETY: base 有效，matrix 允许为空；失败时回退原字体。
            unsafe {
                CTFont::copy_with_symbolic_traits(
                    &base,
                    spec.size_px as f64,
                    ptr::null(),
                    bold,
                    bold,
                )
            }
            .unwrap_or(base)
        }
    }
}

type FontKey = (&'static str, u32, FontWeight);

/// Core Text 字体缓存与绘制入口。
///
/// 仅在主线程使用：Core Text / AppKit 的字体与绘制状态不跨线程共享。
pub struct TextEngine {
    fonts: HashMap<FontKey, CFRetained<CTFont>>,
    /// `*mut ()` 让类型既不是 `Send` 也不是 `Sync`。
    _main_thread: PhantomData<*mut ()>,
}

impl TextEngine {
    pub fn new() -> Self {
        Self {
            fonts: HashMap::new(),
            _main_thread: PhantomData,
        }
    }

    fn font(&mut self, spec: TextStyleSpec) -> CFRetained<CTFont> {
        let key = (spec.family, spec.size_px.to_bits(), spec.weight);
        self.fonts
            .entry(key)
            .or_insert_with(|| create_font(spec))
            .clone()
    }

    /// 测量单行文本宽度（物理像素）。
    pub fn measure_width(&mut self, text: &str, style: TextStyle, scale: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let spec = mac_spec(style, scale);
        let font = self.font(spec);
        let Some(attributed) = attributed_string(text, &font, Rgba::new(0, 0, 0, 255)) else {
            return 0.0;
        };
        // SAFETY: attributed 由有效字符串与属性字典创建，CTLine 在本次调用内使用。
        let line = unsafe { CTLine::with_attributed_string(&attributed) };
        let width =
            unsafe { line.typographic_bounds(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) };
        width as f32
    }

    /// 单行文本行高：ascent + descent + leading（物理像素）。
    pub fn line_height(&mut self, style: TextStyle, scale: f32) -> f32 {
        let spec = mac_spec(style, scale);
        let font = self.font(spec);
        let Some(attributed) = attributed_string("Ag", &font, Rgba::new(0, 0, 0, 255)) else {
            return spec.size_px;
        };
        // SAFETY: 同 measure_width。
        let line = unsafe { CTLine::with_attributed_string(&attributed) };
        let mut ascent = 0.0;
        let mut descent = 0.0;
        let mut leading = 0.0;
        unsafe {
            line.typographic_bounds(&mut ascent, &mut descent, &mut leading);
        }
        (ascent + descent + leading) as f32
    }

    /// 把单行文本绘制到 `bitmap`，`(x, y)` 是行框左上角（含 leading，不是墨迹左上角）。
    ///
    /// 先在透明预乘位图上绘制文本遮罩，再按遮罩 alpha 逐像素混合到目标位图，
    /// 因此只改动文本覆盖区域，支持任意 alpha 颜色与中文自动回退。
    #[allow(clippy::too_many_arguments)] // 与共享层 TextRun 的字段一一对应，拆分参数反而更难对齐。
    pub fn draw_text(
        &mut self,
        bitmap: &mut Bitmap,
        text: &str,
        x: i32,
        y: i32,
        style: TextStyle,
        scale: f32,
        color: Rgba,
    ) {
        if text.is_empty() || color.a == 0 || bitmap.width == 0 || bitmap.height == 0 {
            return;
        }
        let spec = mac_spec(style, scale);
        let font = self.font(spec);
        let Some(attributed) = attributed_string(text, &font, color) else {
            return;
        };
        // SAFETY: attributed 由有效字符串与属性字典创建，CTLine 在本次调用内使用。
        let line = unsafe { CTLine::with_attributed_string(&attributed) };
        let mut ascent = 0.0;
        let mut descent = 0.0;
        let mut leading = 0.0;
        let width = unsafe { line.typographic_bounds(&mut ascent, &mut descent, &mut leading) };
        if !(width.is_finite() && ascent.is_finite() && descent.is_finite() && leading.is_finite())
            || width <= 0.0
        {
            return;
        }

        let mask_w = (width.ceil() as i32).max(1) + TEXT_PAD * 2;
        let mask_h = ((ascent + descent + leading).ceil() as i32).max(1) + TEXT_PAD * 2;
        if mask_w > MAX_MASK_WIDTH || mask_h > MAX_MASK_HEIGHT {
            return;
        }
        let mut mask = vec![0u8; mask_w as usize * mask_h as usize * 4];
        // SAFETY: mask 长度与宽高匹配，且在绘制完成前保持有效。
        let Some(context) = (unsafe {
            new_premultiplied_bgra_context(mask.as_mut_ptr(), mask_w as usize, mask_h as usize)
        }) else {
            return;
        };

        // 关闭字体平滑，避免亚像素 RGB 覆盖破坏「遮罩 alpha + 直通颜色」的合成假设。
        CGContext::set_should_antialias(Some(&context), true);
        CGContext::set_allows_antialiasing(Some(&context), true);
        CGContext::set_should_smooth_fonts(Some(&context), false);
        CGContext::set_allows_font_smoothing(Some(&context), false);
        CGContext::set_rgb_fill_color(
            Some(&context),
            color.r as f64 / 255.0,
            color.g as f64 / 255.0,
            color.b as f64 / 255.0,
            1.0,
        );
        CGContext::set_text_matrix(
            Some(&context),
            CGAffineTransform {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                tx: 0.0,
                ty: 0.0,
            },
        );
        // 位图上下文默认左下原点、y 向上；基线放在底部留白 + descent 处。
        CGContext::set_text_position(Some(&context), TEXT_PAD as f64, TEXT_PAD as f64 + descent);
        // SAFETY: context 与 line 均有效，且只在当前线程使用。
        unsafe { line.draw(&context) };

        let origin_x = x - TEXT_PAD;
        let origin_y = y - TEXT_PAD;
        for row in 0..mask_h {
            for col in 0..mask_w {
                let idx = ((row * mask_w + col) * 4) as usize;
                let coverage = mask[idx + 3];
                if coverage == 0 {
                    continue;
                }
                let alpha = ((coverage as u32 * color.a as u32 + 127) / 255) as u8;
                if alpha == 0 {
                    continue;
                }
                let b = unpremultiply(mask[idx], coverage);
                let g = unpremultiply(mask[idx + 1], coverage);
                let r = unpremultiply(mask[idx + 2], coverage);
                bitmap.blend_pixel(origin_x + col, origin_y + row, Rgba::new(r, g, b, alpha));
            }
        }
    }
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// 文本遮罩四周留白，容纳抗锯齿与轻微字形外扩。
const TEXT_PAD: i32 = 2;
/// 单行遮罩上限，避免异常字体度量触发巨量分配；超出时放弃绘制。
const MAX_MASK_WIDTH: i32 = 8192;
const MAX_MASK_HEIGHT: i32 = 2048;

fn attributed_string(
    text: &str,
    font: &CTFont,
    color: Rgba,
) -> Option<CFRetained<CFAttributedString>> {
    let string = CFString::from_str(text);
    // 颜色 alpha 统一在合成阶段应用，这里始终传不透明色，避免 Core Text
    // 预乘输出与颜色 alpha 叠加造成二次衰减。
    let cg_color = CGColor::new_srgb(
        color.r as f64 / 255.0,
        color.g as f64 / 255.0,
        color.b as f64 / 255.0,
        1.0,
    );
    // SAFETY: 两个键都是 Core Text 导出的属性名常量。
    let keys: [&CFString; 2] = unsafe { [kCTFontAttributeName, kCTForegroundColorAttributeName] };
    let font_value: &CFType = font.as_ref();
    let color_value: &CFType = cg_color.as_ref();
    let attributes = CFDictionary::from_slices(&keys, &[font_value, color_value]);
    // SAFETY: 键值类型与 Core Text 的属性字典约定一致。
    let attributes: CFRetained<CFDictionary> = unsafe { CFRetained::cast_unchecked(attributes) };
    // SAFETY: 字符串和属性字典均在调用期间有效。
    unsafe { CFAttributedString::new(None, Some(&string), Some(&attributes)) }
}

#[inline]
fn unpremultiply(channel: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        0
    } else {
        ((channel as u32 * 255 + alpha as u32 / 2) / alpha as u32).min(255) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: Rgba = Rgba::new(0, 0, 0, 255);
    const WHITE: Rgba = Rgba::new(255, 255, 255, 255);

    #[test]
    fn style_specs_keep_shared_pixel_sizes() {
        assert_eq!(TextStyle::UiBody.spec(1.0).size_px, 14.0);
        assert_eq!(TextStyle::UiTitle.spec(1.5).size_px, 31.0);
        assert_eq!(mac_spec(TextStyle::MonoRegular, 1.0).family, "Menlo");
        assert_eq!(
            TextStyle::UiBody.spec(0.5).size_px,
            TextStyle::UiBody.spec(1.0).size_px
        );
    }

    #[test]
    fn font_family_stack_is_non_empty() {
        assert!(!font_family_stack().is_empty());
    }

    #[test]
    fn measure_width_grows_with_scale() {
        let mut engine = TextEngine::new();
        let small = engine.measure_width("PureShot 123", TextStyle::UiBody, 1.0);
        let large = engine.measure_width("PureShot 123", TextStyle::UiBody, 2.0);
        assert!(small > 0.0, "small width = {small}");
        assert!(large > small, "large = {large}, small = {small}");
    }

    #[test]
    fn measure_chinese_text() {
        let mut engine = TextEngine::new();
        let width = engine.measure_width("你好，世界", TextStyle::UiBody, 1.0);
        assert!(width.is_finite() && width > 0.0, "width = {width}");
    }

    #[test]
    fn line_height_grows_with_scale() {
        let mut engine = TextEngine::new();
        let small = engine.line_height(TextStyle::UiBody, 1.0);
        let large = engine.line_height(TextStyle::UiBody, 2.0);
        assert!(small > 0.0, "small height = {small}");
        assert!(large > small, "large = {large}, small = {small}");
    }

    #[test]
    fn draw_text_uses_requested_rgb() {
        let mut engine = TextEngine::new();
        let mut bitmap = Bitmap::new(80, 30, BLACK);
        engine.draw_text(
            &mut bitmap,
            "H",
            4,
            4,
            TextStyle::UiBody,
            1.0,
            Rgba::new(255, 0, 0, 255),
        );

        let mut changed = 0;
        for y in 0..30 {
            for x in 0..80 {
                let Some(pixel) = bitmap.get(x, y) else {
                    continue;
                };
                if pixel == BLACK {
                    continue;
                }
                changed += 1;
                assert_eq!((pixel.g, pixel.b), (0, 0), "非红色像素 ({x}, {y})");
                assert!(pixel.r > 0, "红色通道不应为 0 ({x}, {y})");
            }
        }
        assert!(changed > 0, "文字区域没有出现非背景像素");
    }

    #[test]
    fn draw_text_applies_color_alpha() {
        let mut engine = TextEngine::new();
        let mut bitmap = Bitmap::new(80, 30, BLACK);
        engine.draw_text(
            &mut bitmap,
            "H",
            4,
            4,
            TextStyle::UiBody,
            1.0,
            Rgba::new(255, 255, 255, 128),
        );

        let mut changed = 0;
        for y in 0..30 {
            for x in 0..80 {
                let Some(pixel) = bitmap.get(x, y) else {
                    continue;
                };
                if pixel == BLACK {
                    continue;
                }
                changed += 1;
                // 白色 50% alpha 叠加在黑色上，单通道不会超过 128。
                assert!(
                    pixel.r <= 128 && pixel.g <= 128 && pixel.b <= 128,
                    "alpha 未被应用 ({x}, {y}): {pixel:?}"
                );
            }
        }
        assert!(changed > 0, "半透明文本没有产生像素");

        // alpha 为 0 时不得改动任何像素。
        let mut untouched = Bitmap::new(80, 30, BLACK);
        engine.draw_text(
            &mut untouched,
            "H",
            4,
            4,
            TextStyle::UiBody,
            1.0,
            Rgba::new(255, 255, 255, 0),
        );
        for y in 0..30 {
            for x in 0..80 {
                assert_eq!(untouched.get(x, y), Some(BLACK));
            }
        }
    }

    #[test]
    fn draw_text_marks_target_region_only() {
        let mut engine = TextEngine::new();
        let mut bitmap = Bitmap::new(160, 48, BLACK);
        let height = engine.line_height(TextStyle::UiBody, 1.0);
        assert!(height > 0.0, "height = {height}");

        engine.draw_text(&mut bitmap, "Hi", 8, 8, TextStyle::UiBody, 1.0, WHITE);

        let mut changed = 0;
        for y in 0..48 {
            for x in 0..160 {
                if bitmap.get(x, y) != Some(BLACK) {
                    changed += 1;
                }
            }
        }
        assert!(changed > 0, "文字区域没有出现非背景像素");

        // 远离行框的顶部区域必须保持背景色。
        for y in 0..4 {
            for x in 0..160 {
                assert_eq!(
                    bitmap.get(x, y),
                    Some(BLACK),
                    "unexpected pixel at ({x}, {y})"
                );
            }
        }

        // 完全越界的绘制不应 panic。
        engine.draw_text(&mut bitmap, "Hi", -50, -50, TextStyle::UiBody, 1.0, WHITE);
        engine.draw_text(&mut bitmap, "Hi", 500, 500, TextStyle::UiBody, 1.0, WHITE);
    }
}
