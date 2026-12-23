//! 设置中心键盘、输入框与下拉选择处理。

use pureshot_platform::hotkey::DEFAULT_RECORD_HOTKEY;
use pureshot_platform::{
    format_hotkey, parse_hotkey, DEFAULT_CAPTURE_HOTKEY, DEFAULT_PIN_HOTKEY,
    DEFAULT_QUICK_COPY_HOTKEY, DEFAULT_TOGGLE_PINS_HOTKEY, DEFAULT_TRANSLATE_HOTKEY,
    MAX_EXTRA_CAPTURE_HOTKEYS,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};

use crate::config::AppConfig;
use crate::updater::set_cached_available_update;

use super::state::{
    clear_reset_confirm, input_field_mut, persist_config, set_notice, InputId, SettingsState,
};
use super::{
    notify_controller_update_state, DropdownId, HotkeyTarget, NoticeKind, AI_PROTOCOL_OPTIONS,
    ANNO_CORNER_RADIUS_OPTIONS, ANNO_TEXT_SIZE_OPTIONS, ANNO_THICKNESS_OPTIONS,
    HISTORY_LIMIT_OPTIONS, OCR_OPTIONS, PIN_CARD_STYLE_OPTIONS, PIN_DBLCLK_OPTIONS,
    SAVE_NAME_FORMAT_OPTIONS, SETTINGS_WIN, SNAP_MODE_OPTIONS, TRANSLATE_ENGINE_OPTIONS,
    TRANSLATE_FREE_PRIORITY_OPTIONS, TRANSLATE_LANG_OPTIONS, UPDATE_INTERVAL_OPTIONS,
    UPDATE_SOURCE_OPTIONS, WATERMARK_ANGLE_OPTIONS, WATERMARK_OPACITY_OPTIONS,
};

/// 把录制得到的规范化快捷键写入对应配置字段（纯状态变更，便于单测覆盖）。
fn store_hotkey_choice(cfg: &mut AppConfig, target: HotkeyTarget, formatted: String) {
    match target {
        HotkeyTarget::Capture => cfg.hotkey_capture = formatted,
        HotkeyTarget::CaptureExtra(idx) => {
            if let Some(slot) = cfg.hotkey_capture_extra.get_mut(idx) {
                *slot = formatted;
            }
        }
        HotkeyTarget::NewCaptureExtra => {
            if cfg.hotkey_capture_extra.len() < MAX_EXTRA_CAPTURE_HOTKEYS {
                cfg.hotkey_capture_extra.push(formatted);
            }
        }
        HotkeyTarget::QuickCopy => cfg.hotkey_quick_copy = formatted,
        HotkeyTarget::DelayedCapture => cfg.hotkey_delayed_capture = formatted,
        HotkeyTarget::Pin => cfg.hotkey_pin = formatted,
        HotkeyTarget::TogglePins => cfg.hotkey_toggle_pins = formatted,
        HotkeyTarget::Translate => cfg.hotkey_translate = formatted,
        HotkeyTarget::Record => cfg.hotkey_record = formatted,
    }
}

pub(super) fn handle_settings_key(hwnd: HWND, vk: u16, ctrl: bool, alt: bool, shift: bool) -> bool {
    let mut handled = false;
    SETTINGS_WIN.with(|slot| {
        if let Some(st) = slot.borrow_mut().as_mut() {
            if let Some(target) = st.recording_hotkey {
                handled = true;
                if vk == VK_ESCAPE.0 {
                    st.recording_hotkey = None;
                    st.saved_notice = None;
                } else if let Some(formatted) = format_hotkey(ctrl, alt, shift, vk) {
                    if is_hotkey_taken(&st.config, &formatted, target) {
                        set_notice(
                            st,
                            NoticeKind::Warning,
                            format!("{formatted} 已被其他全局快捷键使用，请换一个组合"),
                            true,
                        );
                    } else {
                        store_hotkey_choice(&mut st.config, target, formatted);
                        st.recording_hotkey = None;
                        persist_config(st, "全局快捷键已生效", false);
                    }
                } else if !matches!(vk as u32, 0x10 | 0x11 | 0x12 | 0xA0..=0xA5 | 0x5B | 0x5C) {
                    set_notice(
                        st,
                        NoticeKind::Warning,
                        "字母/数字键需搭配 Ctrl / Alt / Shift 组合使用（单键支持 ~ / F1~F24 / PrintScreen / 小键盘）",
                        false,
                    );
                }
                unsafe {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            } else if vk == VK_ESCAPE.0 {
                handled = true;
                st.open_dropdown = None;
                clear_reset_confirm(st);
                unsafe {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
        }
    });
    handled
}

pub(super) fn apply_dropdown_choice(st: &mut SettingsState, dd_id: DropdownId, idx: usize) {
    match dd_id {
        DropdownId::HistoryLimit => {
            if let Some(&(v, _)) = HISTORY_LIMIT_OPTIONS.get(idx) {
                st.config.history_limit = v;
                persist_config(st, "设置已自动保存", false);
            }
        }
        DropdownId::SnapMode => {
            if let Some(&(v, _)) = SNAP_MODE_OPTIONS.get(idx) {
                st.config.default_window_snap = v;
                persist_config(st, "设置已自动保存", false);
            }
        }
        DropdownId::PinCardStyle => {
            if let Some(&(k, _)) = PIN_CARD_STYLE_OPTIONS.get(idx) {
                st.config.pin_card_style = k.to_string();
                persist_config(st, "贴图光晕外观已实时更新", false);
            }
        }
        DropdownId::PinDoubleClick => {
            if let Some(&(k, _)) = PIN_DBLCLK_OPTIONS.get(idx) {
                st.config.pin_double_click = k.to_string();
                persist_config(st, "贴图双击操作已保存", false);
            }
        }
        DropdownId::SaveNameFormat => {
            if let Some(&(k, _)) = SAVE_NAME_FORMAT_OPTIONS.get(idx) {
                st.config.save_name_format = k.to_string();
                persist_config(st, "文件命名格式已保存", false);
            }
        }
        DropdownId::AnnoThickness => {
            if let Some(&(v, _)) = ANNO_THICKNESS_OPTIONS.get(idx) {
                st.config.annotation.thickness = v;
                persist_config(st, "默认线宽已保存", false);
            }
        }
        DropdownId::AnnoTextSize => {
            if let Some(&(v, _)) = ANNO_TEXT_SIZE_OPTIONS.get(idx) {
                st.config.annotation.text_size = v;
                persist_config(st, "默认字号已保存", false);
            }
        }
        DropdownId::AnnoCornerRadius => {
            if let Some(&(v, _)) = ANNO_CORNER_RADIUS_OPTIONS.get(idx) {
                st.config.annotation.shape_corner_radius = v;
                persist_config(st, "默认圆角已保存", false);
            }
        }
        DropdownId::WatermarkAngle => {
            if let Some(&(v, _)) = WATERMARK_ANGLE_OPTIONS.get(idx) {
                st.config.annotation.watermark_angle = v;
                persist_config(st, "水印角度已保存", false);
            }
        }
        DropdownId::WatermarkOpacity => {
            if let Some(&(v, _)) = WATERMARK_OPACITY_OPTIONS.get(idx) {
                st.config.annotation.watermark_opacity = v;
                persist_config(st, "水印不透明度已保存", false);
            }
        }
        DropdownId::OcrEngine => {
            if let Some(&(k, _)) = OCR_OPTIONS.get(idx) {
                st.config.ocr_engine = k.to_string();
                persist_config(st, "OCR 引擎已保存", false);
            }
        }
        DropdownId::AiProtocol => {
            if let Some(&(k, _)) = AI_PROTOCOL_OPTIONS.get(idx) {
                st.config.ai_ocr_protocol = k.to_string();
                st.ai_test_status = None;
                persist_config(st, "接口协议已保存", false);
            }
        }
        DropdownId::UpdateInterval => {
            if let Some(&(key, _)) = UPDATE_INTERVAL_OPTIONS.get(idx) {
                st.config.update_check_interval = key.into();
                st.config.auto_check_update = key != "manual";
                if key == "manual" {
                    crate::toast::close_toast();
                }
                persist_config(st, "检查频率已保存", false);
                notify_controller_update_state();
            }
        }
        DropdownId::TranslateEngine => {
            if let Some(&(k, _)) = TRANSLATE_ENGINE_OPTIONS.get(idx) {
                st.config.translate_engine = k.to_string();
                st.translate_test_status = None;
                persist_config(st, "翻译引擎已保存", false);
            }
        }
        DropdownId::TranslateProtocol => {
            if let Some(&(k, _)) = AI_PROTOCOL_OPTIONS.get(idx) {
                st.config.translate_protocol = k.to_string();
                st.translate_test_status = None;
                persist_config(st, "翻译接口协议已保存", false);
            }
        }
        DropdownId::TranslateLang => {
            if let Some(&(k, _)) = TRANSLATE_LANG_OPTIONS.get(idx) {
                st.config.translate_target_lang = k.to_string();
                persist_config(st, "翻译目标语言已保存", false);
            }
        }
        DropdownId::TranslateFreePriority => {
            if let Some(&(k, _)) = TRANSLATE_FREE_PRIORITY_OPTIONS.get(idx) {
                st.config.translate_free_priority = k.to_string();
                persist_config(st, "免 Key 翻译渠道已保存", false);
            }
        }
        DropdownId::UpdateSource => {
            if st.update_checking || st.update_installing {
                return;
            }
            if let Some(&(key, _)) = UPDATE_SOURCE_OPTIONS.get(idx) {
                st.config.update_source = key.to_string();
                st.config.update_etag.clear();
                st.config.last_check_time = 0;
                st.config.update_retry_at = 0;
                st.config.update_failures = 0;
                set_cached_available_update(None);
                st.update_available = None;
                st.update_status = None;
                persist_config(st, "更新源已保存", false);
            }
        }
    }
}

pub(super) fn canonical_hotkey_label(spec: &str, default_spec: &str) -> String {
    let trimmed = spec.trim();
    let effective = if trimmed.is_empty() {
        default_spec
    } else {
        trimmed
    };
    parse_hotkey(effective)
        .map(|p| p.label)
        .unwrap_or_else(|| effective.to_string())
}

fn is_hotkey_taken(cfg: &AppConfig, candidate: &str, exclude: HotkeyTarget) -> bool {
    if exclude != HotkeyTarget::Capture
        && canonical_hotkey_label(&cfg.hotkey_capture, DEFAULT_CAPTURE_HOTKEY)
            .eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    for (idx, extra) in cfg.hotkey_capture_extra.iter().enumerate() {
        if exclude != HotkeyTarget::CaptureExtra(idx) && extra.eq_ignore_ascii_case(candidate) {
            return true;
        }
    }
    if exclude != HotkeyTarget::QuickCopy
        && canonical_hotkey_label(&cfg.hotkey_quick_copy, DEFAULT_QUICK_COPY_HOTKEY)
            .eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    if exclude != HotkeyTarget::DelayedCapture
        && canonical_hotkey_label(&cfg.hotkey_delayed_capture, "").eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    if exclude != HotkeyTarget::Pin
        && canonical_hotkey_label(&cfg.hotkey_pin, DEFAULT_PIN_HOTKEY)
            .eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    if exclude != HotkeyTarget::TogglePins
        && canonical_hotkey_label(&cfg.hotkey_toggle_pins, DEFAULT_TOGGLE_PINS_HOTKEY)
            .eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    if exclude != HotkeyTarget::Translate
        && canonical_hotkey_label(&cfg.hotkey_translate, DEFAULT_TRANSLATE_HOTKEY)
            .eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    if exclude != HotkeyTarget::Record
        && canonical_hotkey_label(&cfg.hotkey_record, DEFAULT_RECORD_HOTKEY)
            .eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    false
}

fn read_edit_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

pub(super) fn apply_edit_text(st: &mut SettingsState, inp: InputId) {
    let mut text = read_edit_text(st.inline_edit);
    if inp == InputId::FilePrefix {
        text.retain(|ch| !matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'));
    }
    let trimmed = text.trim_matches('"').to_string();
    let slot = input_field_mut(&mut st.config, inp);
    if *slot != trimmed {
        *slot = trimmed;
        if matches!(
            inp,
            InputId::AiOcrEndpoint
                | InputId::AiOcrModel
                | InputId::AiOcrApiKey
                | InputId::TranslateEndpoint
                | InputId::TranslateModel
                | InputId::TranslateApiKey
        ) {
            st.ai_test_status = None;
            st.translate_test_status = None;
        }
        persist_config(st, "设置已自动保存", false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_hotkey_default_label_is_canonical() {
        assert_eq!(
            canonical_hotkey_label("", DEFAULT_RECORD_HOTKEY),
            "Ctrl+Shift+R"
        );
        assert_eq!(
            canonical_hotkey_label("ctrl+shift+r", DEFAULT_RECORD_HOTKEY),
            "Ctrl+Shift+R"
        );
    }

    #[test]
    fn hotkey_conflicts_include_record_hotkey() {
        let cfg = AppConfig::default();
        // 空配置等价于默认 Ctrl+Shift+R，其他快捷键不能抢占录屏热键
        assert!(is_hotkey_taken(&cfg, "Ctrl+Shift+R", HotkeyTarget::Capture));
        assert!(!is_hotkey_taken(&cfg, "Ctrl+Shift+R", HotkeyTarget::Record));

        let cfg = AppConfig {
            hotkey_record: "Ctrl+Alt+R".into(),
            ..AppConfig::default()
        };
        assert!(is_hotkey_taken(&cfg, "ctrl+alt+r", HotkeyTarget::Translate));
        assert!(!is_hotkey_taken(&cfg, "ctrl+alt+r", HotkeyTarget::Record));
    }

    #[test]
    fn recording_record_hotkey_writes_config_field() {
        let mut cfg = AppConfig::default();
        store_hotkey_choice(&mut cfg, HotkeyTarget::Record, "Ctrl+Shift+F9".into());
        assert_eq!(cfg.hotkey_record, "Ctrl+Shift+F9");
    }
}
