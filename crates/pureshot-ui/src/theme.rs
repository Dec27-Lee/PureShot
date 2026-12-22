use pureshot_core::Rgba;

/// 全局统一主题色板。按钮与边框的默认值会由设置中心配置覆盖。
pub const ACCENT: Rgba = Rgba::new(0x25, 0x89, 0xFF, 0xFF);
pub const ACCENT_SOFT: Rgba = Rgba::new(0x25, 0x89, 0xFF, 0x66);
pub const CONTRAST_OUTLINE: Rgba = Rgba::new(0x00, 0x00, 0x00, 0x8C);
pub const WHITE: Rgba = Rgba::new(0xFF, 0xFF, 0xFF, 0xFF);

pub const FLOATING_BG: Rgba = Rgba::new(0x18, 0x1A, 0x20, 0xE8);
pub const FEEDBACK_BG: Rgba = Rgba::new(0x18, 0x1A, 0x20, 0xE8);
pub const ACCENT_ON_DARK: Rgba = Rgba::new(0x66, 0x9C, 0xFF, 0xFF);
pub const GLASS_BG: Rgba = Rgba {
    a: 0xE8,
    ..FLOATING_BG
};
pub const GLASS_BORDER: Rgba = Rgba::new(0xFF, 0xFF, 0xFF, 0x26);
pub const GLASS_DIVIDER: Rgba = Rgba::new(0xFF, 0xFF, 0xFF, 0x16);

pub const TOOLBAR_BG: Rgba = Rgba::new(0xFF, 0xFF, 0xFF, 0xFA);
pub const TOOLBAR_BORDER: Rgba = Rgba::new(0xE2, 0xE6, 0xED, 0xFF);
pub const TOOLBAR_HOVER: Rgba = Rgba::new(0xEE, 0xF1, 0xF6, 0xFF);
pub const TOOLBAR_ACTIVE: Rgba = Rgba::new(0xE6, 0xF0, 0xFF, 0xFF);
pub const TOOLBAR_GRIP: Rgba = Rgba::new(0xC2, 0xC8, 0xD4, 0xFF);
pub const TOOLBAR_ICON: Rgba = Rgba::new(0x1F, 0x23, 0x29, 0xFF);
pub const TOOLBAR_ICON_DISABLED: Rgba = Rgba::new(0xC5, 0xCB, 0xD6, 0xFF);
pub const TOOLTIP_KEY_BG: Rgba = Rgba::new(0xE2, 0xE4, 0xE9, 0xFF);

pub const DANGER: Rgba = Rgba::new(0xE0, 0x3A, 0x3A, 0xFF);
pub const DANGER_SOFT: Rgba = Rgba::new(0xFD, 0xEC, 0xEC, 0xFF);
pub const DANGER_BTN_BG: Rgba = Rgba::new(0xF0, 0x5B, 0x5B, 0xFF);
pub const DANGER_BTN_HOVER: Rgba = Rgba::new(0xE0, 0x3A, 0x3A, 0xFF);
pub const ACCENT_HOVER: Rgba = Rgba::new(0x19, 0x76, 0xEB, 0xFF);
pub const SUCCESS_GREEN: Rgba = Rgba::new(0x63, 0xD4, 0x4A, 0xFF);
pub const SUCCESS_SOFT: Rgba = Rgba::new(0xE8, 0xF8, 0xEC, 0xFF);
pub const SUCCESS_TEXT: Rgba = Rgba::new(0x1E, 0x8E, 0x3E, 0xFF);

pub const PANEL_CANVAS_BG: Rgba = Rgba::new(0xF5, 0xF6, 0xF8, 0xFF);
pub const PANEL_DIVIDER: Rgba = Rgba::new(0xEE, 0xF0, 0xF4, 0xFF);
pub const CONTROL_BORDER: Rgba = Rgba::new(0xD8, 0xDE, 0xE8, 0xFF);

pub const TEXT_PRIMARY: Rgba = Rgba::new(0xF5, 0xF7, 0xFA, 0xFF);
pub const TEXT_SECONDARY: Rgba = Rgba::new(0x9A, 0xA3, 0xB2, 0xFF);
pub const TEXT_HINT: Rgba = Rgba::new(0x78, 0x82, 0x94, 0xFF);
pub const TEXT_MUTED: Rgba = Rgba::new(0x52, 0x5B, 0x6A, 0xFF);

/// 全局字体族与基准字号（按显示器 DPI 缩放；优先 Microsoft YaHei UI 保证中英混排基线与字重统一）
pub const FONT_UI_FAMILY: &str = "Microsoft YaHei UI";
pub const FONT_MONO_FAMILY: &str = "Consolas";
pub const FONT_SIZE_UI_TITLE: f32 = 20.5;
pub const FONT_SIZE_UI_BODY: f32 = 14.0;
pub const FONT_SIZE_UI_REGULAR: f32 = 13.0;
pub const FONT_SIZE_UI_SEMIBOLD: f32 = 13.0;
pub const FONT_SIZE_UI_VALUE: f32 = 15.0;
pub const FONT_SIZE_UI_CAPTION: f32 = 11.5;
pub const FONT_SIZE_MONO_SEMIBOLD: f32 = 13.0;
pub const FONT_SIZE_MONO_REGULAR: f32 = 12.0;

/// 所有工具栏（主截图 / 长截图 / 录屏）共享的布局、圆角、线宽与图标缩放规范。
/// 后续调整工具栏外观风格，只需修改此配置即可全局同步生效。
#[derive(Debug, Clone, Copy)]
pub struct ToolbarTheme {
    pub scale: f32,
    pub pad_x: i32,
    pub pad_y: i32,
    pub grip_w: i32,
    pub btn_size: i32,
    pub gap: i32,
    pub divider_w: i32,
    pub bar_h: i32,
    pub margin: i32,
    pub bar_radius: f32,
    pub btn_radius: f32,
    pub border_width: f32,
    /// 与主工具栏完全一致的图标绘制倍率（1.24x）
    pub icon_scale: f32,
    pub tooltip_h: i32,
    pub tooltip_radius: f32,
    pub tooltip_gap: i32,
    pub tooltip_pad_x: i32,
    pub tooltip_key_h: i32,
    pub tooltip_key_radius: f32,
    pub popover_radius: f32,
    pub popover_pad: i32,
    pub popover_title_h: i32,
    pub popover_row_h: i32,
    pub popover_row_gap: i32,
    pub popover_arrow_h: f32,
    pub popover_arrow_half_w: f32,
    pub popover_shadow_pad: i32,
    pub popover_gap: i32,
}

impl ToolbarTheme {
    pub fn for_scale(scale: f32) -> Self {
        let s = scale.clamp(1.0, 3.0);
        let pad_x = (10.0 * s).round() as i32;
        let pad_y = (6.0 * s).round() as i32;
        let grip_w = (18.0 * s).round() as i32;
        let btn_size = (38.0 * s).round() as i32;
        let gap = (4.0 * s).round() as i32;
        let divider_w = (12.0 * s).round() as i32;
        Self {
            scale: s,
            pad_x,
            pad_y,
            grip_w,
            btn_size,
            gap,
            divider_w,
            bar_h: pad_y * 2 + btn_size,
            margin: (10.0 * s).round() as i32,
            bar_radius: 10.0 * s,
            btn_radius: 6.0 * s,
            border_width: 1.0,
            icon_scale: s * 1.24,
            tooltip_h: (30.0 * s).round() as i32,
            tooltip_radius: 9.0 * s,
            tooltip_gap: (8.0 * s).round() as i32,
            tooltip_pad_x: (10.0 * s).round() as i32,
            tooltip_key_h: (20.0 * s).round() as i32,
            tooltip_key_radius: 5.0 * s,
            popover_radius: 10.0 * s,
            popover_pad: (7.0 * s).round() as i32,
            popover_title_h: (26.0 * s).round() as i32,
            popover_row_h: (32.0 * s).round() as i32,
            popover_row_gap: (2.0 * s).round() as i32,
            popover_arrow_h: 6.5 * s,
            popover_arrow_half_w: 6.5 * s,
            popover_shadow_pad: (11.0 * s).round() as i32,
            popover_gap: (4.0 * s).round() as i32,
        }
    }

    /// 主工具栏在给定按钮数（不含 chevron）与 chevron 数下的整栏宽度。
    ///
    /// 与 `pureshot-app` 中 `toolbar_layout()` 的排布公式保持一致：
    /// `pad_x * 2 + grip_w + btn_size * button_count + chevron_w * chevron_count
    /// + gap * (button_count - 1) + divider_w * 2`。
    pub fn toolbar_bar_width(&self, button_count: i32, chevron_count: i32) -> i32 {
        let chevron_w = (16.0 * self.scale).round() as i32;
        self.pad_x * 2
            + self.grip_w
            + self.btn_size * button_count
            + chevron_w * chevron_count
            + self.gap * (button_count - 1)
            + self.divider_w * 2
    }

    /// 在 `[1.0, scale]` 内寻找让主工具栏栏宽不超过 `available_width` 的最大缩放。
    ///
    /// 原始缩放下本来就能放下时原样返回（保证常规尺寸的像素布局不变）；
    /// 放不下时二分查找最大可用缩放，最低回落到 1.0。
    pub fn fit_toolbar_scale(
        scale: f32,
        available_width: i32,
        button_count: i32,
        chevron_count: i32,
    ) -> f32 {
        let fits = |s: f32| {
            Self::for_scale(s).toolbar_bar_width(button_count, chevron_count) <= available_width
        };
        let max_scale = Self::for_scale(scale).scale;
        if fits(max_scale) {
            return max_scale;
        }
        let mut lo = 1.0f32;
        if !fits(lo) {
            return lo;
        }
        let mut hi = max_scale;
        for _ in 0..32 {
            let mid = (lo + hi) * 0.5;
            if mid <= lo || mid >= hi {
                break;
            }
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

/// 设置中心、截图历史等独立面板窗口共享的布局与圆角规范（与主工具栏共享全局色板）。
#[derive(Debug, Clone, Copy)]
pub struct PanelTheme {
    pub scale: f32,
    pub sidebar_w: i32,
    pub content_pad: i32,
    pub card_radius: f32,
    pub card_pad_x: i32,
    pub card_pad_y: i32,
    pub row_h: i32,
    pub ctrl_radius: f32,
    pub btn_h: i32,
    pub dropdown_w: i32,
    pub dropdown_h: i32,
    pub checkbox_sz: i32,
    /// 主按钮和选中态颜色。
    pub accent: Rgba,
    /// 主按钮悬停色。
    pub accent_hover: Rgba,
    /// 卡片、弹层和下拉菜单边框色。
    pub border: Rgba,
    /// 输入框、次级按钮和复选框边界色。
    pub control_border: Rgba,
}

impl PanelTheme {
    pub fn for_scale(scale: f32) -> Self {
        let s = scale.clamp(1.0, 3.0);
        Self {
            scale: s,
            sidebar_w: (206.0 * s).round() as i32,
            content_pad: (26.0 * s).round() as i32,
            card_radius: 12.0 * s,
            card_pad_x: (22.0 * s).round() as i32,
            card_pad_y: (14.0 * s).round() as i32,
            row_h: (54.0 * s).round() as i32,
            ctrl_radius: 7.0 * s,
            btn_h: (36.0 * s).round() as i32,
            dropdown_w: (236.0 * s).round() as i32,
            dropdown_h: (36.0 * s).round() as i32,
            checkbox_sz: (18.0 * s).round() as i32,
            accent: ACCENT,
            accent_hover: ACCENT_HOVER,
            border: TOOLBAR_BORDER,
            control_border: CONTROL_BORDER,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ToolbarTheme;

    #[test]
    fn toolbar_bar_width_accounts_for_buttons_chevrons_and_dividers() {
        let t = ToolbarTheme::for_scale(1.0);
        // pad_x*2=20 + grip=18 + 17*btn=646 + 3*chevron=48 + 16*gap=64 + 2*divider=24。
        assert_eq!(t.toolbar_bar_width(17, 3), 820);
        assert_eq!(
            t.toolbar_bar_width(18, 3) - t.toolbar_bar_width(17, 3),
            t.btn_size + t.gap
        );
        assert_eq!(
            t.toolbar_bar_width(17, 3) - t.toolbar_bar_width(15, 3),
            2 * (t.btn_size + t.gap)
        );

        // 1.25 倍缩放下的常量回归（防止无意改变常规高 DPI 布局）。
        assert_eq!(ToolbarTheme::for_scale(1.25).toolbar_bar_width(17, 3), 1035);
    }

    #[test]
    fn fit_toolbar_scale_keeps_original_when_bar_fits() {
        let t = ToolbarTheme::for_scale(1.25);
        let width = t.toolbar_bar_width(17, 3);
        assert_eq!(ToolbarTheme::fit_toolbar_scale(1.25, width, 17, 3), 1.25);
        assert_eq!(
            ToolbarTheme::fit_toolbar_scale(1.25, width + 1, 17, 3),
            1.25
        );
        // 空间充裕时绝不放大原始缩放。
        assert_eq!(ToolbarTheme::fit_toolbar_scale(2.0, 100_000, 18, 3), 2.0);
    }

    #[test]
    fn fit_toolbar_scale_shrinks_just_enough_to_fit() {
        let available = 1366 - 16;
        for &(max_scale, buttons) in &[(2.0f32, 17i32), (2.0, 18), (2.5, 17), (2.5, 18), (1.5, 17)]
        {
            let fitted = ToolbarTheme::fit_toolbar_scale(max_scale, available, buttons, 3);
            assert!(
                (1.0..=max_scale).contains(&fitted),
                "fitted {fitted} outside [1.0, {max_scale}]"
            );
            let width = ToolbarTheme::for_scale(fitted).toolbar_bar_width(buttons, 3);
            assert!(
                width <= available,
                "fitted {fitted} still overflows: {width} > {available}"
            );

            // 再放大一点就应放不下，说明返回的是范围内可用的最大缩放。
            let bigger = (fitted + 0.05).min(max_scale);
            if bigger > fitted {
                let bigger_w = ToolbarTheme::for_scale(bigger).toolbar_bar_width(buttons, 3);
                assert!(
                    bigger_w > available,
                    "fitted {fitted} is not maximal: {bigger} gives {bigger_w} <= {available}"
                );
            }
        }
    }

    #[test]
    fn fit_toolbar_scale_is_monotonic_and_never_below_one() {
        let available = 900;
        let a = ToolbarTheme::fit_toolbar_scale(1.5, available, 17, 3);
        let b = ToolbarTheme::fit_toolbar_scale(2.0, available, 17, 3);
        let c = ToolbarTheme::fit_toolbar_scale(3.0, available, 17, 3);
        assert!(a <= b && b <= c, "{a} {b} {c}");
        assert!(a >= 1.0);
        // 即便可用宽度极小也不低于 1.0。
        assert_eq!(ToolbarTheme::fit_toolbar_scale(3.0, 100, 17, 3), 1.0);
    }
}
