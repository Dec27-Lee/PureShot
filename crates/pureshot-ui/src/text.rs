use pureshot_core::Rgba;

use crate::theme::{
    FONT_MONO_FAMILY, FONT_SIZE_MONO_REGULAR, FONT_SIZE_MONO_SEMIBOLD, FONT_SIZE_UI_BODY,
    FONT_SIZE_UI_CAPTION, FONT_SIZE_UI_GROUP, FONT_SIZE_UI_HEADER, FONT_SIZE_UI_LABEL,
    FONT_SIZE_UI_REGULAR, FONT_SIZE_UI_SEMIBOLD, FONT_SIZE_UI_TITLE, FONT_SIZE_UI_VALUE,
    FONT_UI_FAMILY,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontWeight {
    Normal,
    Medium,
    Semibold,
    Bold,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyleSpec {
    pub family: &'static str,
    pub size_px: f32,
    pub weight: FontWeight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextStyle {
    UiTitle,
    /// 设置中心顶部栏页面名。
    UiHeader,
    /// 设置中心卡片外的分组标题。
    UiGroup,
    /// 设置行名称（13/500，对齐 CC Switch 的 body + font-medium）。
    UiLabel,
    UiBody,
    UiBodySemibold,
    UiRegular,
    UiSemibold,
    UiValue,
    UiCaption,
    MonoSemibold,
    MonoRegular,
}

impl TextStyle {
    pub const COUNT: usize = 12;
    pub const ALL: [Self; Self::COUNT] = [
        Self::UiTitle,
        Self::UiHeader,
        Self::UiGroup,
        Self::UiLabel,
        Self::UiBody,
        Self::UiBodySemibold,
        Self::UiRegular,
        Self::UiSemibold,
        Self::UiValue,
        Self::UiCaption,
        Self::MonoSemibold,
        Self::MonoRegular,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::UiTitle => 0,
            Self::UiHeader => 1,
            Self::UiGroup => 2,
            Self::UiLabel => 3,
            Self::UiBody => 4,
            Self::UiBodySemibold => 5,
            Self::UiRegular => 6,
            Self::UiSemibold => 7,
            Self::UiValue => 8,
            Self::UiCaption => 9,
            Self::MonoSemibold => 10,
            Self::MonoRegular => 11,
        }
    }

    #[inline]
    pub fn spec(self, scale: f32) -> TextStyleSpec {
        let s = scale.clamp(1.0, 3.0);
        // 像素取整字号，确保微软雅黑在 100%/125%/150% DPI 下横竖笔画严格对齐物理像素网格。
        match self {
            Self::UiTitle => TextStyleSpec {
                family: FONT_UI_FAMILY,
                size_px: (FONT_SIZE_UI_TITLE * s).round().max(11.0),
                weight: FontWeight::Semibold,
            },
            Self::UiHeader => TextStyleSpec {
                family: FONT_UI_FAMILY,
                size_px: (FONT_SIZE_UI_HEADER * s).round().max(11.0),
                weight: FontWeight::Semibold,
            },
            Self::UiGroup => TextStyleSpec {
                family: FONT_UI_FAMILY,
                size_px: (FONT_SIZE_UI_GROUP * s).round().max(11.0),
                weight: FontWeight::Semibold,
            },
            Self::UiLabel => TextStyleSpec {
                family: FONT_UI_FAMILY,
                size_px: (FONT_SIZE_UI_LABEL * s).round().max(11.0),
                // 与 CC Switch 的 font-weight: 500 一致：拉丁与数字落到 Segoe UI Variable
                // 的可变字重（真实 Medium），中文由 DirectWrite 回退到微软雅黑 Regular
                // （雅黑没有 Medium 字面，600 会直接变成 Bold，观感过重）。
                weight: FontWeight::Medium,
            },
            Self::UiBody => TextStyleSpec {
                family: FONT_UI_FAMILY,
                size_px: (FONT_SIZE_UI_BODY * s).round().max(11.0),
                weight: FontWeight::Normal,
            },
            Self::UiBodySemibold => TextStyleSpec {
                family: FONT_UI_FAMILY,
                size_px: (FONT_SIZE_UI_BODY * s).round().max(11.0),
                weight: FontWeight::Semibold,
            },
            Self::UiRegular => TextStyleSpec {
                family: FONT_UI_FAMILY,
                size_px: (FONT_SIZE_UI_REGULAR * s).round().max(10.0),
                weight: FontWeight::Normal,
            },
            Self::UiSemibold => TextStyleSpec {
                family: FONT_UI_FAMILY,
                size_px: (FONT_SIZE_UI_SEMIBOLD * s).round().max(10.0),
                weight: FontWeight::Semibold,
            },
            Self::UiValue => TextStyleSpec {
                family: FONT_UI_FAMILY,
                size_px: (FONT_SIZE_UI_VALUE * s).round().max(11.0),
                weight: FontWeight::Semibold,
            },
            Self::UiCaption => TextStyleSpec {
                family: FONT_UI_FAMILY,
                size_px: (FONT_SIZE_UI_CAPTION * s).round().max(10.0),
                weight: FontWeight::Normal,
            },
            Self::MonoSemibold => TextStyleSpec {
                family: FONT_MONO_FAMILY,
                size_px: (FONT_SIZE_MONO_SEMIBOLD * s).round().max(10.0),
                weight: FontWeight::Semibold,
            },
            Self::MonoRegular => TextStyleSpec {
                family: FONT_MONO_FAMILY,
                size_px: (FONT_SIZE_MONO_REGULAR * s).round().max(10.0),
                weight: FontWeight::Normal,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    LeftEllipsis,
    Center,
}

impl TextAlign {
    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::LeftEllipsis => 1,
            Self::Center => 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TextRun {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub text: String,
    pub style: TextStyle,
    pub align: TextAlign,
    pub color: Rgba,
}

pub trait TextEngine: std::fmt::Debug {
    fn measure_width(&self, text: &str, style: TextStyle, scale: f32) -> f32;
}

/// 根据灰度 mask 中 alpha＞16 的墨迹包围盒计算光标视觉中心。
/// 零尺寸、长度不匹配或没有有效墨迹时返回 `None`，fallback 策略由平台调用方决定。
pub fn caret_offset_from_mask(mask: &[u8], width: usize, height: usize) -> Option<(i32, i32)> {
    if width == 0 || height == 0 {
        return None;
    }
    if mask.len() != width.checked_mul(height)? {
        return None;
    }

    let mut min_x = width;
    let mut max_x = 0usize;
    let mut min_y = height;
    let mut max_y = 0usize;
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            if mask[row + x] > 16 {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if min_x <= max_x && min_y <= max_y {
        Some((
            ((min_x + max_x) as f32 * 0.5).round() as i32,
            ((min_y + max_y) as f32 * 0.5).round() as i32,
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_style_spec_preserves_family_size_and_weight() {
        let cases = [
            (
                TextStyle::UiTitle,
                1.0,
                "Microsoft YaHei UI",
                21.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiTitle,
                1.5,
                "Microsoft YaHei UI",
                31.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiGroup,
                1.0,
                "Microsoft YaHei UI",
                15.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiLabel,
                1.0,
                "Microsoft YaHei UI",
                13.0,
                FontWeight::Medium,
            ),
            (
                TextStyle::UiLabel,
                1.5,
                "Microsoft YaHei UI",
                20.0,
                FontWeight::Medium,
            ),
            (
                TextStyle::UiBody,
                1.0,
                "Microsoft YaHei UI",
                14.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::UiBody,
                1.5,
                "Microsoft YaHei UI",
                21.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::UiBodySemibold,
                1.0,
                "Microsoft YaHei UI",
                14.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiBodySemibold,
                1.5,
                "Microsoft YaHei UI",
                21.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiRegular,
                1.0,
                "Microsoft YaHei UI",
                13.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::UiRegular,
                1.5,
                "Microsoft YaHei UI",
                20.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::UiSemibold,
                1.0,
                "Microsoft YaHei UI",
                13.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiSemibold,
                1.5,
                "Microsoft YaHei UI",
                20.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiValue,
                1.0,
                "Microsoft YaHei UI",
                15.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiValue,
                1.5,
                "Microsoft YaHei UI",
                23.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiCaption,
                1.0,
                "Microsoft YaHei UI",
                12.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::UiCaption,
                1.5,
                "Microsoft YaHei UI",
                17.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::MonoSemibold,
                1.0,
                "Consolas",
                13.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::MonoSemibold,
                1.5,
                "Consolas",
                20.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::MonoRegular,
                1.0,
                "Consolas",
                12.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::MonoRegular,
                1.5,
                "Consolas",
                18.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::UiTitle,
                1.25,
                "Microsoft YaHei UI",
                26.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiTitle,
                3.0,
                "Microsoft YaHei UI",
                62.0,
                FontWeight::Semibold,
            ),
            (
                TextStyle::UiBody,
                1.25,
                "Microsoft YaHei UI",
                18.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::UiBody,
                3.0,
                "Microsoft YaHei UI",
                42.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::UiCaption,
                1.25,
                "Microsoft YaHei UI",
                14.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::UiCaption,
                3.0,
                "Microsoft YaHei UI",
                35.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::MonoRegular,
                1.25,
                "Consolas",
                15.0,
                FontWeight::Normal,
            ),
            (
                TextStyle::MonoRegular,
                3.0,
                "Consolas",
                36.0,
                FontWeight::Normal,
            ),
        ];

        for (style, scale, family, size_px, weight) in cases {
            assert_eq!(
                style.spec(scale),
                TextStyleSpec {
                    family,
                    size_px,
                    weight,
                },
                "unexpected spec for {style:?} at scale {scale}"
            );
        }
    }

    #[test]
    fn text_style_spec_clamps_scale() {
        for style in TextStyle::ALL {
            assert_eq!(style.spec(0.5), style.spec(1.0), "lower clamp: {style:?}");
            assert_eq!(style.spec(4.0), style.spec(3.0), "upper clamp: {style:?}");
        }

        assert_eq!(
            TextStyle::UiTitle.spec(0.5),
            TextStyleSpec {
                family: "Microsoft YaHei UI",
                size_px: 21.0,
                weight: FontWeight::Semibold,
            }
        );
        assert_eq!(
            TextStyle::UiTitle.spec(4.0),
            TextStyleSpec {
                family: "Microsoft YaHei UI",
                size_px: 62.0,
                weight: FontWeight::Semibold,
            }
        );
    }

    #[test]
    fn caret_offset_from_mask_preserves_threshold_bounds_and_rounding() {
        let mut threshold = vec![0; 6];
        threshold[0] = 16;
        threshold[1] = 17;
        threshold[5] = 255;
        assert_eq!(caret_offset_from_mask(&threshold, 3, 2), Some((2, 1)));

        let mut single = vec![0; 20];
        single[2 * 5 + 3] = 17;
        assert_eq!(caret_offset_from_mask(&single, 5, 4), Some((3, 2)));

        let mut even = vec![0; 16];
        even[5] = 17; // (x=1, y=1)
        even[15] = 255; // (x=3, y=3)
        assert_eq!(caret_offset_from_mask(&even, 4, 4), Some((2, 2)));
    }

    #[test]
    fn caret_offset_from_mask_rejects_empty_and_invalid_buffers() {
        assert_eq!(caret_offset_from_mask(&[0; 4], 2, 2), None);
        assert_eq!(caret_offset_from_mask(&[16; 4], 2, 2), None);
        assert_eq!(caret_offset_from_mask(&[], 0, 0), None);
        assert_eq!(caret_offset_from_mask(&[], 0, 4), None);
        assert_eq!(caret_offset_from_mask(&[], 4, 0), None);
        assert_eq!(caret_offset_from_mask(&[255; 3], 2, 2), None);
        assert_eq!(caret_offset_from_mask(&[], usize::MAX, 2), None);
    }
}
