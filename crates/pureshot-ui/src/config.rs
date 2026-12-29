//! 平台无关的配置数据模型与纯转换工具。
//!
//! 本模块只承载可被 Windows 与 macOS 共用的纯数据：
//! 标注偏好结构及其默认值、TOML 字符串转义、主题色解析与格式化、
//! 标注样式枚举的键名/解析，以及数值字段的范围归一化。
//!
//! 配置文件的读写、注册表、开机自启、数据目录迁移等平台副作用
//! 仍留在各平台壳层，不进入共享层。

use pureshot_core::Rgba;

use crate::canvas::{
    ArrowStyle, LineStyle, MosaicEffect, ShapeKind, StepFormat, StrokeMode, COLOR_PALETTE,
};

/// 默认标签文字框底色：纯黑，标签文字用主颜色形成高对比。
pub const LABEL_BOX_COLOR: Rgba = Rgba::new(0x00, 0x00, 0x00, 0xFF);

/// 设置中心主按钮默认色。
pub const DEFAULT_THEME_BUTTON_COLOR: &str = "#2589FF";
/// 主按钮默认悬停色。
pub const DEFAULT_THEME_BUTTON_HOVER_COLOR: &str = "#1976EB";
/// 卡片、弹层和下拉菜单默认边框色。
pub const DEFAULT_THEME_BORDER_COLOR: &str = "#E2E6ED";
/// 输入框、次级按钮和复选框默认边界色。
pub const DEFAULT_THEME_CONTROL_BORDER_COLOR: &str = "#D8DEE8";

/// 标注工具样式持久化偏好（粗细、颜色、线型、箭头、圆角、字号、序号、马赛克、水印与子工具记忆）。
///
/// 字段与 Windows 侧 `config.toml` 的 `anno_*` 键一一对应，
/// 默认值同时作为旧配置缺省时的回退值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationPrefs {
    pub palette: [Rgba; 6],
    pub color: Rgba,
    pub thickness: u32,
    pub shape_kind: ShapeKind,
    pub shape_filled: bool,
    pub shape_corner_radius: u32,
    /// 区域高亮聚光灯遮罩不透明度（百分比，5–100）。
    pub highlight_opacity: u8,
    pub line_style: LineStyle,
    pub arrow_style: ArrowStyle,
    pub text_size: u32,
    pub text_bold: bool,
    pub text_italic: bool,
    pub text_outline: bool,
    pub text_background: bool,
    pub text_underline: bool,
    pub label_font_pt: u32,
    /// 标签文字框底色，与主颜色独立记忆，避免红字落在深底上难以辨认。
    pub label_box_color: Rgba,
    pub step_format: StepFormat,
    pub step_size: u32,
    pub mosaic_mode: StrokeMode,
    pub mosaic_effect: MosaicEffect,
    pub mosaic_strength: u32,
    pub mosaic_brush_size: u32,
    pub eraser_mode: StrokeMode,
    pub eraser_size: u32,
    pub watermark_text: String,
    pub watermark_color: Rgba,
    pub watermark_size: u32,
    pub watermark_opacity: u8,
    pub watermark_angle: i32,
    pub watermark_spacing: u32,
    pub arrow_group_tool: String,
    pub text_group_watermark: bool,
}

impl Default for AnnotationPrefs {
    fn default() -> Self {
        Self {
            palette: COLOR_PALETTE,
            color: Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
            thickness: 6,
            shape_kind: ShapeKind::Rect,
            shape_filled: false,
            shape_corner_radius: 0,
            highlight_opacity: 50,
            line_style: LineStyle::Solid,
            arrow_style: ArrowStyle::OpenSingle,
            text_size: 50,
            text_bold: true,
            text_italic: false,
            text_outline: true,
            text_background: false,
            text_underline: false,
            label_font_pt: 12,
            label_box_color: LABEL_BOX_COLOR,
            step_format: StepFormat::Arabic,
            step_size: 36,
            mosaic_mode: StrokeMode::Rect,
            mosaic_effect: MosaicEffect::Pixelate,
            mosaic_strength: 14,
            mosaic_brush_size: 24,
            eraser_mode: StrokeMode::Brush,
            eraser_size: 16,
            watermark_text: "仅供内部使用".into(),
            watermark_color: Rgba::new(0x88, 0x90, 0x9E, 0xFF),
            watermark_size: 24,
            watermark_opacity: 28,
            watermark_angle: -30,
            watermark_spacing: 90,
            arrow_group_tool: "arrow".into(),
            text_group_watermark: false,
        }
    }
}

impl AnnotationPrefs {
    /// 把所有数值字段收敛到设置面板允许的区间。
    ///
    /// 旧配置、手改配置或其他平台写入的越界值在读入后调用一次即可，
    /// 与逐键 clamp 的结果一致，且对默认值幂等。
    pub fn clamp_numeric_fields(&mut self) {
        self.thickness = self.thickness.clamp(1, 100);
        self.shape_corner_radius = self.shape_corner_radius.min(200);
        self.highlight_opacity = self.highlight_opacity.clamp(5, 100);
        self.text_size = self.text_size.clamp(12, 80);
        self.label_font_pt = self.label_font_pt.clamp(8, 48);
        self.step_size = self.step_size.clamp(18, 90);
        self.mosaic_strength = self.mosaic_strength.clamp(4, 48);
        self.mosaic_brush_size = self.mosaic_brush_size.clamp(6, 100);
        self.eraser_size = self.eraser_size.clamp(6, 100);
        self.watermark_size = self.watermark_size.clamp(12, 64);
        self.watermark_opacity = self.watermark_opacity.clamp(5, 100);
        self.watermark_spacing = self.watermark_spacing.clamp(36, 240);
    }
}

/// 截图历史上限的合法区间为 5..=500。
pub fn clamp_history_limit(n: usize) -> usize {
    n.clamp(5, 500)
}

/// 自动更新连续失败次数最多记录 3 次，超过后不再拉长重试间隔。
pub fn clamp_update_failures(n: u8) -> u8 {
    n.min(3)
}

/// 转义 TOML 基本字符串中的反斜杠与双引号。
pub fn escape_toml(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// 去掉值两侧空白与可选的双引号，并还原 [`escape_toml`] 的转义。
pub fn unescape_toml(raw: &str) -> String {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    inner.replace("\\\"", "\"").replace("\\\\", "\\")
}

/// 把 `#RRGGBB` 或 `#RRGGBBAA` 解析为颜色；其他格式返回 `None`。
pub fn parse_theme_color(s: &str) -> Option<Rgba> {
    let hex = s.trim().strip_prefix('#')?;
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(hex.get(0..2)?, 16).ok()?;
            let g = u8::from_str_radix(hex.get(2..4)?, 16).ok()?;
            let b = u8::from_str_radix(hex.get(4..6)?, 16).ok()?;
            Some(Rgba::new(r, g, b, 255))
        }
        8 => {
            let r = u8::from_str_radix(hex.get(0..2)?, 16).ok()?;
            let g = u8::from_str_radix(hex.get(2..4)?, 16).ok()?;
            let b = u8::from_str_radix(hex.get(4..6)?, 16).ok()?;
            let a = u8::from_str_radix(hex.get(6..8)?, 16).ok()?;
            Some(Rgba::new(r, g, b, a))
        }
        _ => None,
    }
}

/// 把颜色格式化为 `#RRGGBB`（不透明）或 `#RRGGBBAA`（带透明度）。
pub fn format_hex_rgb(c: Rgba) -> String {
    if c.a == 255 {
        format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b)
    } else {
        format!("#{:02X}{:02X}{:02X}{:02X}", c.r, c.g, c.b, c.a)
    }
}

/// 校验配置中的主题色，坏值回退到给定默认值，避免手改配置后界面丢失颜色。
pub fn normalize_theme_color(raw: &str, fallback: &str) -> String {
    parse_theme_color(&unescape_toml(raw))
        .map(format_hex_rgb)
        .unwrap_or_else(|| fallback.into())
}

/// 形状样式对应的持久化键名。
pub const fn shape_kind_key(k: ShapeKind) -> &'static str {
    match k {
        ShapeKind::Rect => "rect",
        ShapeKind::Ellipse => "ellipse",
    }
}

/// 解析形状样式，未知值回退矩形。
pub fn parse_shape_kind(s: &str) -> ShapeKind {
    match s {
        "ellipse" => ShapeKind::Ellipse,
        _ => ShapeKind::Rect,
    }
}

/// 线型对应的持久化键名。
pub const fn line_style_key(s: LineStyle) -> &'static str {
    match s {
        LineStyle::Solid => "solid",
        LineStyle::Dash => "dash",
        LineStyle::Dot => "dot",
        LineStyle::DashDot => "dash_dot",
        LineStyle::DashDotDot => "dash_dot_dot",
    }
}

/// 解析线型，未知值回退实线。
pub fn parse_line_style(s: &str) -> LineStyle {
    match s {
        "dash" => LineStyle::Dash,
        "dot" => LineStyle::Dot,
        "dash_dot" => LineStyle::DashDot,
        "dash_dot_dot" => LineStyle::DashDotDot,
        _ => LineStyle::Solid,
    }
}

/// 箭头样式对应的持久化键名。
pub const fn arrow_style_key(s: ArrowStyle) -> &'static str {
    match s {
        ArrowStyle::OpenSingle => "open_single",
        ArrowStyle::OpenDouble => "open_double",
        ArrowStyle::FilledSingle => "filled_single",
        ArrowStyle::FilledDouble => "filled_double",
        ArrowStyle::Tapered => "tapered",
        ArrowStyle::Dimension => "dimension",
        ArrowStyle::DimensionArrow => "dimension_arrow",
    }
}

/// 解析箭头样式，未知值回退单端开放箭头。
pub fn parse_arrow_style(s: &str) -> ArrowStyle {
    match s {
        "open_double" => ArrowStyle::OpenDouble,
        "filled_single" => ArrowStyle::FilledSingle,
        "filled_double" => ArrowStyle::FilledDouble,
        "tapered" => ArrowStyle::Tapered,
        "dimension" => ArrowStyle::Dimension,
        "dimension_arrow" => ArrowStyle::DimensionArrow,
        _ => ArrowStyle::OpenSingle,
    }
}

/// 序号格式对应的持久化键名。
pub const fn step_format_key(f: StepFormat) -> &'static str {
    match f {
        StepFormat::Arabic => "arabic",
        StepFormat::Roman => "roman",
        StepFormat::LowerAlpha => "lower_alpha",
        StepFormat::UpperAlpha => "upper_alpha",
        StepFormat::Chinese => "chinese",
    }
}

/// 解析序号格式，未知值回退阿拉伯数字。
pub fn parse_step_format(s: &str) -> StepFormat {
    match s {
        "roman" => StepFormat::Roman,
        "lower_alpha" => StepFormat::LowerAlpha,
        "upper_alpha" => StepFormat::UpperAlpha,
        "chinese" => StepFormat::Chinese,
        _ => StepFormat::Arabic,
    }
}

/// 笔触模式对应的持久化键名。
pub const fn stroke_mode_key(m: StrokeMode) -> &'static str {
    match m {
        StrokeMode::Rect => "rect",
        StrokeMode::Brush => "brush",
    }
}

/// 解析笔触模式，未知值回退画笔。
pub fn parse_stroke_mode(s: &str) -> StrokeMode {
    match s {
        "rect" => StrokeMode::Rect,
        _ => StrokeMode::Brush,
    }
}

/// 马赛克效果对应的持久化键名。
pub const fn mosaic_effect_key(e: MosaicEffect) -> &'static str {
    match e {
        MosaicEffect::Pixelate => "pixelate",
        MosaicEffect::Blur => "blur",
        MosaicEffect::Grayscale => "grayscale",
        MosaicEffect::Invert => "invert",
        MosaicEffect::Emboss => "emboss",
        MosaicEffect::Brightness => "brightness",
    }
}

/// 解析马赛克/滤镜效果，未知值回退像素化。
pub fn parse_mosaic_effect(s: &str) -> MosaicEffect {
    match s {
        "blur" => MosaicEffect::Blur,
        "grayscale" => MosaicEffect::Grayscale,
        "invert" => MosaicEffect::Invert,
        "emboss" => MosaicEffect::Emboss,
        "brightness" => MosaicEffect::Brightness,
        _ => MosaicEffect::Pixelate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotation_prefs_default_values_are_stable() {
        let prefs = AnnotationPrefs::default();
        assert_eq!(prefs.palette, COLOR_PALETTE);
        assert_eq!(prefs.color, Rgba::new(0xD9, 0x4B, 0x38, 0xFF));
        assert_eq!(prefs.thickness, 6);
        assert_eq!(prefs.shape_kind, ShapeKind::Rect);
        assert_eq!(prefs.line_style, LineStyle::Solid);
        assert_eq!(prefs.arrow_style, ArrowStyle::OpenSingle);
        assert_eq!(prefs.text_size, 50);
        assert_eq!(prefs.label_font_pt, 12);
        assert_eq!(prefs.label_box_color, LABEL_BOX_COLOR);
        assert_eq!(prefs.step_format, StepFormat::Arabic);
        assert_eq!(prefs.mosaic_effect, MosaicEffect::Pixelate);
        assert_eq!(prefs.watermark_text, "仅供内部使用");
        assert_eq!(prefs.highlight_opacity, 50);
        assert_eq!(prefs.watermark_opacity, 28);
        assert_eq!(prefs.watermark_angle, -30);
        assert_eq!(prefs.arrow_group_tool, "arrow");
    }

    #[test]
    fn toml_string_escape_unescape_round_trips() {
        let raw = r"C:\Users\Demo\Pictures\PureShot";
        let escaped = escape_toml(raw);
        assert_eq!(escaped, r"C:\\Users\\Demo\\Pictures\\PureShot");
        assert_eq!(unescape_toml(&format!("\"{escaped}\"")), raw);

        let quoted = r#"a "quoted" name"#;
        assert_eq!(
            unescape_toml(&format!("\"{}\"", escape_toml(quoted))),
            quoted
        );
        assert_eq!(unescape_toml("  plain  "), "plain");
    }

    #[test]
    fn theme_color_parse_format_and_normalize() {
        assert_eq!(
            parse_theme_color("#3366CC"),
            Some(Rgba::new(0x33, 0x66, 0xCC, 0xFF))
        );
        assert_eq!(
            parse_theme_color("#3366CC80"),
            Some(Rgba::new(0x33, 0x66, 0xCC, 0x80))
        );
        assert_eq!(parse_theme_color("3366CC"), None);
        assert_eq!(parse_theme_color("#12345"), None);
        assert_eq!(parse_theme_color("#GGGGGG"), None);
        // 不支持 3 位简写。
        assert_eq!(parse_theme_color("#36C"), None);
        // 非 ASCII 值按字节长度恰好落入 6/8 位分支时也必须返回 None 而不是 panic。
        assert_eq!(parse_theme_color("#中文"), None);
        assert_eq!(parse_theme_color("#中文ab"), None);
        assert_eq!(parse_theme_color("#３３６６ＣＣ"), None);

        assert_eq!(format_hex_rgb(Rgba::new(0x33, 0x66, 0xCC, 0xFF)), "#3366CC");
        assert_eq!(
            format_hex_rgb(Rgba::new(0x33, 0x66, 0xCC, 0x80)),
            "#3366CC80"
        );
        assert_eq!(
            normalize_theme_color("\"#3366cc80\"", DEFAULT_THEME_BUTTON_COLOR),
            "#3366CC80"
        );
        assert_eq!(
            normalize_theme_color("bad", DEFAULT_THEME_BUTTON_COLOR),
            DEFAULT_THEME_BUTTON_COLOR
        );
    }

    #[test]
    fn annotation_style_keys_parse_round_trip_with_fallbacks() {
        assert_eq!(
            parse_shape_kind(shape_kind_key(ShapeKind::Ellipse)),
            ShapeKind::Ellipse
        );
        assert_eq!(parse_shape_kind("unknown"), ShapeKind::Rect);
        for style in LineStyle::ALL {
            assert_eq!(parse_line_style(line_style_key(style)), style);
        }
        assert_eq!(parse_line_style("unknown"), LineStyle::Solid);
        for style in ArrowStyle::ALL {
            assert_eq!(parse_arrow_style(arrow_style_key(style)), style);
        }
        assert_eq!(parse_arrow_style("unknown"), ArrowStyle::OpenSingle);
        for format in StepFormat::ALL {
            assert_eq!(parse_step_format(step_format_key(format)), format);
        }
        assert_eq!(parse_step_format("unknown"), StepFormat::Arabic);
        assert_eq!(
            parse_stroke_mode(stroke_mode_key(StrokeMode::Rect)),
            StrokeMode::Rect
        );
        assert_eq!(parse_stroke_mode("unknown"), StrokeMode::Brush);
        for effect in MosaicEffect::ALL {
            assert_eq!(parse_mosaic_effect(mosaic_effect_key(effect)), effect);
        }
        assert_eq!(parse_mosaic_effect("unknown"), MosaicEffect::Pixelate);
    }

    #[test]
    fn numeric_fields_clamp_to_control_ranges() {
        let mut prefs = AnnotationPrefs {
            thickness: 0,
            shape_corner_radius: 999,
            highlight_opacity: 0,
            text_size: 1,
            label_font_pt: 200,
            step_size: 1,
            mosaic_strength: 100,
            mosaic_brush_size: 0,
            eraser_size: 0,
            watermark_size: 200,
            watermark_opacity: 0,
            watermark_spacing: 0,
            ..AnnotationPrefs::default()
        };
        prefs.clamp_numeric_fields();
        assert_eq!(prefs.thickness, 1);
        assert_eq!(prefs.shape_corner_radius, 200);
        assert_eq!(prefs.highlight_opacity, 5);
        assert_eq!(prefs.text_size, 12);
        assert_eq!(prefs.label_font_pt, 48);
        assert_eq!(prefs.step_size, 18);
        assert_eq!(prefs.mosaic_strength, 48);
        assert_eq!(prefs.mosaic_brush_size, 6);
        assert_eq!(prefs.eraser_size, 6);
        assert_eq!(prefs.watermark_size, 64);
        assert_eq!(prefs.watermark_opacity, 5);
        assert_eq!(prefs.watermark_spacing, 36);

        // 合法值保持不变，重复调用幂等。
        let default = AnnotationPrefs::default();
        let mut again = default.clone();
        again.clamp_numeric_fields();
        assert_eq!(again, default);

        assert_eq!(clamp_history_limit(0), 5);
        assert_eq!(clamp_history_limit(50), 50);
        assert_eq!(clamp_history_limit(9999), 500);
        assert_eq!(clamp_update_failures(0), 0);
        assert_eq!(clamp_update_failures(2), 2);
        assert_eq!(clamp_update_failures(9), 3);
    }
}
