//! 设置中心运行时明暗主题解析。
//!
//! 配置中保存三种取值（`system` / `light` / `dark`），启动或切换时解析成
//! 「当前是否深色」，再转换成 [`pureshot_ui::theme::PanelTheme`] 的深色或浅色令牌。
//! 本模块只服务设置中心；截图工具栏、录屏等窗口继续使用固定的浅色面板主题。

use pureshot_core::Rgba;

/// 明暗模式配置值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    /// 跟随 Windows「应用模式」设置。
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// 从配置值解析；未知取值回退为跟随系统。
    pub fn from_key(key: &str) -> Self {
        match key.trim() {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }
}

/// 解析当前应使用的明暗模式：`system` 读取系统应用主题，读取失败按浅色处理。
pub fn resolve_dark(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => system_prefers_dark(),
    }
}

/// 读取注册表 `AppsUseLightTheme`（0 表示深色）；读取失败按浅色。
fn system_prefers_dark() -> bool {
    apps_use_light_theme().map(|light| !light).unwrap_or(false)
}

/// 把注册表返回值映射成「是否浅色应用模式」。
///
/// 独立成纯函数，便于在不触碰系统状态的前提下测试映射规则。
pub fn prefers_light_from_value(value: Option<u32>) -> bool {
    // 系统在部分版本可能写 0xFFFFFFFF 等非 0/1 值，统一按「非 0 即浅色」处理。
    value.map(|v| v != 0).unwrap_or(true)
}

#[cfg(windows)]
fn apps_use_light_theme() -> Option<bool> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    const SUBKEY: PCWSTR =
        windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    const VALUE: PCWSTR = windows::core::w!("AppsUseLightTheme");

    unsafe {
        let mut data: u32 = 0;
        let mut cb = size_of::<u32>() as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            SUBKEY,
            VALUE,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut cb),
        );
        if status.is_ok() && cb as usize >= size_of::<u32>() {
            Some(prefers_light_from_value(Some(data)))
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
fn apps_use_light_theme() -> Option<bool> {
    None
}

/// 在深色背景上提亮颜色（用于同色系 hover），保持 alpha 不变。
pub fn lighten(color: Rgba, amount: f32) -> Rgba {
    let mix =
        |c: u8| -> u8 { (c as f32 + (255.0 - c as f32) * amount.clamp(0.0, 1.0)).round() as u8 };
    Rgba {
        r: mix(color.r),
        g: mix(color.g),
        b: mix(color.b),
        a: color.a,
    }
}

/// 在浅色背景上压暗颜色（关闭态开关等控件的悬停反馈），保持 alpha 不变。
pub fn darken(color: Rgba, amount: f32) -> Rgba {
    let mix = |c: u8| -> u8 { (c as f32 * (1.0 - amount.clamp(0.0, 1.0))).round() as u8 };
    Rgba {
        r: mix(color.r),
        g: mix(color.g),
        b: mix(color.b),
        a: color.a,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_keys_roundtrip_and_unknown_falls_back_to_system() {
        for mode in ThemeMode::ALL {
            assert_eq!(ThemeMode::from_key(mode.key()), mode);
        }
        assert_eq!(ThemeMode::from_key(""), ThemeMode::System);
        assert_eq!(ThemeMode::from_key("sepia"), ThemeMode::System);
        assert_eq!(ThemeMode::from_key(" dark "), ThemeMode::Dark);
    }

    #[test]
    fn explicit_modes_ignore_system_preference() {
        assert!(resolve_dark(ThemeMode::Dark));
        assert!(!resolve_dark(ThemeMode::Light));
    }

    #[test]
    fn registry_value_maps_zero_to_dark_and_other_values_to_light() {
        assert!(!prefers_light_from_value(Some(0)));
        assert!(prefers_light_from_value(Some(1)));
        assert!(prefers_light_from_value(Some(0xFFFF_FFFF)));
        // 读取失败按浅色，避免无注册表权限时整窗变暗。
        assert!(prefers_light_from_value(None));
    }

    #[test]
    fn lighten_moves_channels_toward_white_and_keeps_alpha() {
        let c = Rgba::new(0x20, 0x80, 0xFF, 0xCC);
        let l = lighten(c, 0.5);
        assert!(l.r > c.r && l.g > c.g && l.b == c.b);
        assert_eq!(l.a, c.a);
        let white = Rgba::new(0xFF, 0xFF, 0xFF, 0xFF);
        assert_eq!(lighten(white, 0.5), white);
    }
}
