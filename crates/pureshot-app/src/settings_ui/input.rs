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

use super::state::{
    clear_reset_confirm, input_field_mut, persist_config, set_notice, InputId, SettingsState,
};
use super::{
    notify_controller_update_state, DropdownId, HotkeyTarget, AI_PROTOCOL_OPTIONS,
    ANNO_CORNER_RADIUS_OPTIONS, ANNO_TEXT_SIZE_OPTIONS, ANNO_THICKNESS_OPTIONS,
    CAPTURE_DOUBLE_CLICK_OPTIONS, CAPTURE_MIDDLE_CLICK_OPTIONS, DELAY_CAPTURE_OPTIONS,
    HISTORY_LIMIT_OPTIONS, HISTORY_MODE_OPTIONS, OCR_AFTER_ACTION_OPTIONS, OCR_FORMATTING_OPTIONS,
    OCR_OPTIONS, OCR_PUNCTUATION_OPTIONS, PIN_CARD_STYLE_OPTIONS, PIN_DBLCLK_OPTIONS,
    PIN_MIDDLE_CLICK_OPTIONS, PNG_COMPRESSION_OPTIONS, SAVE_IMAGE_FORMAT_OPTIONS,
    SELECTION_STYLE_OPTIONS, SETTINGS_WIN, SILENT_ACTION_OPTIONS, SILENT_POST_ACTION_OPTIONS,
    SNAP_MODE_OPTIONS, TRANSLATE_ENGINE_OPTIONS, TRANSLATE_FREE_PRIORITY_OPTIONS,
    TRANSLATE_LANG_OPTIONS, UPDATE_INTERVAL_OPTIONS, WATERMARK_ANGLE_OPTIONS,
    WATERMARK_OPACITY_OPTIONS,
};
use crate::toast::ToastTone;
use pureshot_ui::selection_aspect::AspectRatio;

/// 历史保留天数上限；0 表示不限。
const HISTORY_MAX_AGE_DAYS_MAX: u32 = 365;
/// 历史磁盘上限（MB）上限；0 表示不限。
const HISTORY_MAX_DISK_MB_MAX: u32 = 10240;
/// JPEG 质量默认值；空或非法输入回退该值。
const JPEG_QUALITY_DEFAULT: u32 = 90;
/// 持久化贴图数量上限默认值；空或非法输入回退该值。
const PIN_PERSIST_LIMIT_DEFAULT: u32 = 20;

/// 将输入框文本解析为非负整数并夹在上限内；空或非法文本回退 0。
fn parse_clamped_u32(text: &str, max: u32) -> u32 {
    text.trim().parse::<u32>().map_or(0, |value| value.min(max))
}

/// 将输入框文本解析为正整数：空或非法文本回退默认值，再夹在 [min, max] 内。
fn parse_clamped_range(text: &str, default: u32, min: u32, max: u32) -> u32 {
    text.trim()
        .parse::<u32>()
        .map_or(default, |value| value.clamp(min, max))
}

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
        HotkeyTarget::CaptureWindow => cfg.hotkey_capture_window = formatted,
        HotkeyTarget::CaptureMonitor => cfg.hotkey_capture_monitor = formatted,
        HotkeyTarget::CaptureFullscreen => cfg.hotkey_capture_fullscreen = formatted,
        HotkeyTarget::CaptureLast => cfg.hotkey_capture_last = formatted,
        HotkeyTarget::Ocr => cfg.hotkey_ocr = formatted,
        HotkeyTarget::TranslateSelection => cfg.hotkey_translate_selection = formatted,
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
                } else if let Some(formatted) = format_hotkey(ctrl, alt, shift, vk) {
                    if is_hotkey_taken(&st.config, &formatted, target) {
                        set_notice(
                            st,
                            ToastTone::Error,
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
                        ToastTone::Error,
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
        DropdownId::HistoryMode => {
            if let Some(&(k, _)) = HISTORY_MODE_OPTIONS.get(idx) {
                st.config.history_mode = k.to_string();
                persist_config(st, "历史保存内容已保存", false);
            }
        }
        DropdownId::SnapMode => {
            if let Some(&(v, _)) = SNAP_MODE_OPTIONS.get(idx) {
                st.config.default_window_snap = v;
                persist_config(st, "设置已自动保存", false);
            }
        }
        DropdownId::SelectionAspect => {
            if let Some(ratio) = AspectRatio::ALL.get(idx) {
                st.config.selection_aspect = ratio.key().to_string();
                persist_config(st, "选区宽高比已保存", false);
            }
        }
        DropdownId::DelayCaptureSeconds => {
            if let Some(&(seconds, _)) = DELAY_CAPTURE_OPTIONS.get(idx) {
                st.config.delay_capture_seconds = seconds;
                persist_config(st, "延迟截图秒数已保存", false);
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
        DropdownId::OcrAfterAction => {
            if let Some(&(k, _)) = OCR_AFTER_ACTION_OPTIONS.get(idx) {
                st.config.ocr_after_action = k.to_string();
                persist_config(st, "识别后动作已保存", false);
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
        DropdownId::AiProviderPreset => {
            if store_ai_provider_choice(&mut st.config, idx) {
                st.ai_test_status = None;
                let notice = match pureshot_ocr::AiProviderPreset::ALL.get(idx) {
                    Some(preset) if preset.is_custom() => {
                        "已切换为自定义厂商，现有接口配置保持不变"
                    }
                    _ => "已套用厂商预设，请确认 Endpoint 与模型并填写 API Key",
                };
                persist_config(st, notice, false);
            }
        }
        DropdownId::AiProtocol => {
            if let Some(&(k, _)) = AI_PROTOCOL_OPTIONS.get(idx) {
                st.config.ai_ocr_protocol = k.to_string();
                st.config.sync_active_ai_profile();
                st.ai_test_status = None;
                persist_config(st, "接口协议已保存", false);
            }
        }
        DropdownId::AiProfile => {
            if store_ai_profile_choice(&mut st.config, idx) {
                st.ai_test_status = None;
                let notice = if idx == 0 {
                    "已解除档案关联，当前字段保留为未保存配置".to_string()
                } else {
                    format!("已切换 AI 档案「{}」", st.config.ai_active_profile)
                };
                persist_config(st, &notice, false);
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
        _ => {
            if let Some(notice) = store_new_dropdown_choice(&mut st.config, dd_id, idx) {
                persist_config(st, notice, false);
            }
        }
    }
}

/// 将「AI 厂商预设」下拉选项套用到配置，返回是否发生变更；越界索引无操作。
fn store_ai_provider_choice(cfg: &mut AppConfig, idx: usize) -> bool {
    let Some(preset) = pureshot_ocr::AiProviderPreset::ALL.get(idx) else {
        return false;
    };
    cfg.apply_ai_provider_preset(preset.id)
}

/// 应用「AI 档案」下拉选项：下标 0 解除档案关联（保留当前字段），其余切换到对应档案；
/// 返回是否发生切换。
fn store_ai_profile_choice(cfg: &mut AppConfig, idx: usize) -> bool {
    if idx == 0 {
        if cfg.ai_active_profile.trim().is_empty() {
            return false;
        }
        cfg.clear_active_ai_profile();
        true
    } else {
        let Some(name) = cfg.ai_profiles.get(idx - 1).map(|p| p.name.clone()) else {
            return false;
        };
        cfg.switch_ai_profile(&name)
    }
}

/// 将 P1 新增下拉的选项写入配置字段，返回成功时的保存提示；非新增下拉返回 None。
fn store_new_dropdown_choice(
    cfg: &mut AppConfig,
    dd_id: DropdownId,
    idx: usize,
) -> Option<&'static str> {
    match dd_id {
        DropdownId::SelectionStyle => {
            let &(key, _) = SELECTION_STYLE_OPTIONS.get(idx)?;
            cfg.selection_style = key.to_string();
            Some("选区成品样式已保存")
        }
        DropdownId::SilentAction => {
            let &(key, _) = SILENT_ACTION_OPTIONS.get(idx)?;
            cfg.silent_execution_action = key.to_string();
            Some("静默主操作已保存")
        }
        DropdownId::SilentPostAction => {
            let &(key, _) = SILENT_POST_ACTION_OPTIONS.get(idx)?;
            cfg.silent_post_action = key.to_string();
            Some("静默后置动作已保存")
        }
        DropdownId::PinMiddleClick => {
            let &(key, _) = PIN_MIDDLE_CLICK_OPTIONS.get(idx)?;
            cfg.pin_middle_click_action = key.to_string();
            Some("贴图中键操作已保存")
        }
        DropdownId::CaptureDoubleClick => {
            let &(key, _) = CAPTURE_DOUBLE_CLICK_OPTIONS.get(idx)?;
            cfg.capture_double_click_action = key.to_string();
            Some("截图双击操作已保存")
        }
        DropdownId::CaptureMiddleClick => {
            let &(key, _) = CAPTURE_MIDDLE_CLICK_OPTIONS.get(idx)?;
            cfg.capture_middle_click_action = key.to_string();
            Some("截图中键操作已保存")
        }
        DropdownId::SaveImageFormat => {
            let &(key, _) = SAVE_IMAGE_FORMAT_OPTIONS.get(idx)?;
            cfg.save_image_format = key.to_string();
            Some("图片格式已保存")
        }
        DropdownId::PngCompression => {
            let &(key, _) = PNG_COMPRESSION_OPTIONS.get(idx)?;
            cfg.png_compression = key.to_string();
            Some("PNG 压缩级别已保存")
        }
        DropdownId::OcrFormatting => {
            let &(key, _) = OCR_FORMATTING_OPTIONS.get(idx)?;
            cfg.ocr_formatting = key.to_string();
            Some("OCR 文本整理已保存")
        }
        DropdownId::OcrPunctuation => {
            let &(key, _) = OCR_PUNCTUATION_OPTIONS.get(idx)?;
            cfg.ocr_punctuation = key.to_string();
            Some("OCR 标点转换已保存")
        }
        _ => None,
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
    if exclude != HotkeyTarget::CaptureWindow
        && canonical_hotkey_label(&cfg.hotkey_capture_window, "").eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    if exclude != HotkeyTarget::CaptureMonitor
        && canonical_hotkey_label(&cfg.hotkey_capture_monitor, "").eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    if exclude != HotkeyTarget::CaptureFullscreen
        && canonical_hotkey_label(&cfg.hotkey_capture_fullscreen, "")
            .eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    if exclude != HotkeyTarget::CaptureLast
        && canonical_hotkey_label(&cfg.hotkey_capture_last, "").eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    if exclude != HotkeyTarget::Ocr
        && canonical_hotkey_label(&cfg.hotkey_ocr, "").eq_ignore_ascii_case(candidate)
    {
        return true;
    }
    if exclude != HotkeyTarget::TranslateSelection
        && canonical_hotkey_label(&cfg.hotkey_translate_selection, "")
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
    match inp {
        InputId::AiProfileName => {
            // 档案名称只是保存动作的草稿，不直接写入配置，也不触发自动保存。
            st.ai_profile_name_input = text.trim().to_string();
            return;
        }
        InputId::HistoryMaxAgeDays | InputId::HistoryMaxDiskMb => {
            let max = if inp == InputId::HistoryMaxAgeDays {
                HISTORY_MAX_AGE_DAYS_MAX
            } else {
                HISTORY_MAX_DISK_MB_MAX
            };
            let next = parse_clamped_u32(&text, max);
            let changed = if inp == InputId::HistoryMaxAgeDays {
                if st.config.history_max_age_days != next {
                    st.config.history_max_age_days = next;
                    true
                } else {
                    false
                }
            } else if st.config.history_max_disk_mb != next {
                st.config.history_max_disk_mb = next;
                true
            } else {
                false
            };
            if changed {
                persist_config(st, "设置已自动保存", false);
            }
            return;
        }
        InputId::SaveJpegQuality => {
            let next = parse_clamped_range(&text, JPEG_QUALITY_DEFAULT, 1, 100);
            if st.config.save_jpeg_quality != next {
                st.config.save_jpeg_quality = next;
                persist_config(st, "设置已自动保存", false);
            }
            return;
        }
        InputId::PinPersistLimit => {
            let next = parse_clamped_range(&text, PIN_PERSIST_LIMIT_DEFAULT, 1, 50);
            if st.config.pin_persist_limit != next {
                st.config.pin_persist_limit = next;
                persist_config(st, "设置已自动保存", false);
            }
            return;
        }
        _ => {}
    }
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
        // 修改上方 AI 字段时同步回当前激活档案，保持档案内容与当前配置一致。
        if matches!(
            inp,
            InputId::AiOcrEndpoint | InputId::AiOcrModel | InputId::AiOcrApiKey
        ) {
            st.config.sync_active_ai_profile();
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

    #[test]
    fn recording_new_hotkeys_writes_matching_config_fields() {
        let mut cfg = AppConfig::default();
        let cases = [
            (HotkeyTarget::CaptureWindow, "Ctrl+Alt+1"),
            (HotkeyTarget::CaptureMonitor, "Ctrl+Alt+2"),
            (HotkeyTarget::CaptureFullscreen, "Ctrl+Alt+3"),
            (HotkeyTarget::CaptureLast, "Ctrl+Alt+4"),
            (HotkeyTarget::Ocr, "Ctrl+Alt+5"),
        ];
        for (target, spec) in cases {
            store_hotkey_choice(&mut cfg, target, spec.into());
        }
        assert_eq!(cfg.hotkey_capture_window, "Ctrl+Alt+1");
        assert_eq!(cfg.hotkey_capture_monitor, "Ctrl+Alt+2");
        assert_eq!(cfg.hotkey_capture_fullscreen, "Ctrl+Alt+3");
        assert_eq!(cfg.hotkey_capture_last, "Ctrl+Alt+4");
        assert_eq!(cfg.hotkey_ocr, "Ctrl+Alt+5");
    }

    #[test]
    fn new_hotkeys_default_empty_and_do_not_conflict() {
        let cfg = AppConfig::default();
        assert!(cfg.hotkey_capture_window.is_empty());
        assert!(cfg.hotkey_capture_monitor.is_empty());
        assert!(cfg.hotkey_capture_fullscreen.is_empty());
        assert!(cfg.hotkey_capture_last.is_empty());
        assert!(cfg.hotkey_ocr.is_empty());
        for target in [
            HotkeyTarget::CaptureWindow,
            HotkeyTarget::CaptureMonitor,
            HotkeyTarget::CaptureFullscreen,
            HotkeyTarget::CaptureLast,
            HotkeyTarget::Ocr,
        ] {
            assert!(!is_hotkey_taken(&cfg, "Ctrl+Alt+1", target));
        }
    }

    #[test]
    fn conflicts_cover_new_hotkeys_and_exclude_self() {
        let cfg = AppConfig {
            hotkey_capture_window: "Ctrl+Alt+1".into(),
            hotkey_ocr: "Ctrl+Alt+5".into(),
            ..AppConfig::default()
        };
        assert!(is_hotkey_taken(&cfg, "ctrl+alt+1", HotkeyTarget::Capture));
        assert!(is_hotkey_taken(&cfg, "ctrl+alt+1", HotkeyTarget::Ocr));
        assert!(!is_hotkey_taken(
            &cfg,
            "ctrl+alt+1",
            HotkeyTarget::CaptureWindow
        ));
        assert!(is_hotkey_taken(
            &cfg,
            "Ctrl+Alt+5",
            HotkeyTarget::CaptureLast
        ));
        assert!(!is_hotkey_taken(&cfg, "Ctrl+Alt+5", HotkeyTarget::Ocr));
        // 既有的默认录屏热键同样不能被新热键抢占
        assert!(is_hotkey_taken(
            &AppConfig::default(),
            "Ctrl+Shift+R",
            HotkeyTarget::CaptureWindow
        ));
    }

    #[test]
    fn ai_provider_dropdown_choice_applies_preset_and_reports_change() {
        // ALL[0] 为自定义，ALL[1] 为 OpenAI 预设。
        assert_eq!(pureshot_ocr::AiProviderPreset::ALL[0].id, "custom");
        assert_eq!(pureshot_ocr::AiProviderPreset::ALL[1].id, "openai");
        let mut cfg = AppConfig {
            ai_ocr_api_key: "sk-keep".into(),
            ..AppConfig::default()
        };

        assert!(store_ai_provider_choice(&mut cfg, 1));
        assert_eq!(cfg.ai_ocr_provider, "openai");
        assert_eq!(cfg.ai_ocr_protocol, "openai");
        assert_eq!(cfg.ai_ocr_endpoint, "https://api.openai.com/v1");
        assert_eq!(cfg.ai_ocr_model, "gpt-4o-mini");
        assert_eq!(cfg.ai_ocr_api_key, "sk-keep");

        // 重复选择同一预设：已与预设一致时不报告变更。
        assert!(!store_ai_provider_choice(&mut cfg, 1));
        // 越界索引无操作。
        assert!(!store_ai_provider_choice(&mut cfg, 999));

        // 选回自定义：只改厂商标记，保留现有 Endpoint 与模型。
        assert!(store_ai_provider_choice(&mut cfg, 0));
        assert_eq!(cfg.ai_ocr_provider, "custom");
        assert_eq!(cfg.ai_ocr_endpoint, "https://api.openai.com/v1");
        assert_eq!(cfg.ai_ocr_model, "gpt-4o-mini");
    }

    #[test]
    fn ai_profile_dropdown_choice_switches_and_detaches() {
        let mut cfg = AppConfig {
            ai_ocr_endpoint: "https://a.example/v1".into(),
            ai_ocr_model: "m-a".into(),
            ai_ocr_api_key: "k-a".into(),
            ..AppConfig::default()
        };
        cfg.save_ai_profile("A").unwrap();
        cfg.ai_ocr_provider = "qwen".into();
        cfg.ai_ocr_endpoint = "https://b.example/v1".into();
        cfg.ai_ocr_model = "m-b".into();
        cfg.ai_ocr_api_key = "k-b".into();
        cfg.save_ai_profile("B").unwrap();

        // 下拉列表顺序：0 未保存（当前配置）、1 A、2 B。
        assert!(store_ai_profile_choice(&mut cfg, 1));
        assert_eq!(cfg.ai_active_profile, "A");
        assert_eq!(cfg.ai_ocr_endpoint, "https://a.example/v1");
        assert_eq!(cfg.ai_ocr_model, "m-a");
        assert_eq!(cfg.ai_ocr_api_key, "k-a");

        assert!(store_ai_profile_choice(&mut cfg, 2));
        assert_eq!(cfg.ai_active_profile, "B");
        assert_eq!(cfg.ai_ocr_provider, "qwen");
        assert_eq!(cfg.ai_ocr_model, "m-b");

        // 选「未保存（当前配置）」：解除关联，保留当前字段与已保存档案。
        assert!(store_ai_profile_choice(&mut cfg, 0));
        assert!(cfg.ai_active_profile.is_empty());
        assert_eq!(cfg.ai_ocr_model, "m-b");
        assert_eq!(
            cfg.ai_profiles
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            vec!["A", "B"]
        );

        // 未激活时再选首项无变化；越界索引不切换。
        assert!(!store_ai_profile_choice(&mut cfg, 0));
        assert!(!store_ai_profile_choice(&mut cfg, 9));
        assert!(cfg.ai_active_profile.is_empty());
    }

    #[test]
    fn numeric_history_inputs_parse_and_clamp() {
        assert_eq!(parse_clamped_u32("", 365), 0);
        assert_eq!(parse_clamped_u32("   ", 365), 0);
        assert_eq!(parse_clamped_u32("abc", 365), 0);
        assert_eq!(parse_clamped_u32("-5", 365), 0);
        assert_eq!(parse_clamped_u32("0", 365), 0);
        assert_eq!(parse_clamped_u32(" 30 ", 365), 30);
        assert_eq!(parse_clamped_u32("999", 365), 365);
        assert_eq!(parse_clamped_u32("99999", 10240), 10240);
    }

    #[test]
    fn new_dropdown_options_have_expected_keys() {
        assert_eq!(HISTORY_MODE_OPTIONS.map(|(k, _)| k), ["results", "full"]);
        assert_eq!(HISTORY_MODE_OPTIONS[1].1, "保存可编辑会话");
        assert_eq!(
            OCR_AFTER_ACTION_OPTIONS.map(|(k, _)| k),
            ["none", "copy", "copy_close"]
        );
        assert_eq!(
            SELECTION_STYLE_OPTIONS.map(|(k, _)| k),
            ["none", "rounded", "card"]
        );
        assert_eq!(
            SILENT_ACTION_OPTIONS.map(|(k, _)| k),
            ["copy", "pin", "save", "ocr"]
        );
        assert_eq!(
            SILENT_POST_ACTION_OPTIONS.map(|(k, _)| k),
            [
                "none",
                "save_after_copy",
                "copy_after_pin",
                "copy_file_after_save"
            ]
        );
        assert_eq!(
            PIN_MIDDLE_CLICK_OPTIONS.map(|(k, _)| k),
            ["none", "close", "reset"]
        );
        assert_eq!(
            CAPTURE_DOUBLE_CLICK_OPTIONS.map(|(k, _)| k),
            ["copy", "save", "pin", "ocr", "cancel", "none"]
        );
        assert_eq!(
            CAPTURE_MIDDLE_CLICK_OPTIONS.map(|(k, _)| k),
            ["none", "pin", "copy", "save", "ocr", "cancel"]
        );
        assert_eq!(
            SAVE_IMAGE_FORMAT_OPTIONS.map(|(k, _)| k),
            ["png", "jpeg", "bmp"]
        );
        assert_eq!(
            PNG_COMPRESSION_OPTIONS.map(|(k, _)| k),
            ["fast", "balanced", "best"]
        );
        assert_eq!(
            OCR_FORMATTING_OPTIONS.map(|(k, _)| k),
            ["keep", "join_lines"]
        );
        assert_eq!(
            OCR_PUNCTUATION_OPTIONS.map(|(k, _)| k),
            ["keep", "halfwidth", "fullwidth"]
        );
        assert_eq!(
            OCR_OPTIONS.map(|(k, _)| k),
            ["local", "windows", "pp_ocr", "ai", "auto"]
        );
    }

    #[test]
    fn storing_new_dropdown_choices_updates_config_fields() {
        let mut cfg = AppConfig::default();
        let cases = [
            (DropdownId::SelectionStyle, 2, "card"),
            (DropdownId::SilentAction, 2, "save"),
            (DropdownId::SilentPostAction, 3, "copy_file_after_save"),
            (DropdownId::PinMiddleClick, 2, "reset"),
            (DropdownId::CaptureDoubleClick, 4, "cancel"),
            (DropdownId::CaptureMiddleClick, 5, "cancel"),
            (DropdownId::SaveImageFormat, 1, "jpeg"),
            (DropdownId::PngCompression, 2, "best"),
            (DropdownId::OcrFormatting, 1, "join_lines"),
            (DropdownId::OcrPunctuation, 2, "fullwidth"),
        ];
        for (dd_id, idx, expected) in cases {
            assert!(
                store_new_dropdown_choice(&mut cfg, dd_id, idx).is_some(),
                "{dd_id:?} 选项 {idx} 应写入配置"
            );
            let actual = match dd_id {
                DropdownId::SelectionStyle => cfg.selection_style.as_str(),
                DropdownId::SilentAction => cfg.silent_execution_action.as_str(),
                DropdownId::SilentPostAction => cfg.silent_post_action.as_str(),
                DropdownId::PinMiddleClick => cfg.pin_middle_click_action.as_str(),
                DropdownId::CaptureDoubleClick => cfg.capture_double_click_action.as_str(),
                DropdownId::CaptureMiddleClick => cfg.capture_middle_click_action.as_str(),
                DropdownId::SaveImageFormat => cfg.save_image_format.as_str(),
                DropdownId::PngCompression => cfg.png_compression.as_str(),
                DropdownId::OcrFormatting => cfg.ocr_formatting.as_str(),
                DropdownId::OcrPunctuation => cfg.ocr_punctuation.as_str(),
                other => panic!("未覆盖的下拉：{other:?}"),
            };
            assert_eq!(actual, expected, "{dd_id:?} 选项 {idx} 字段值");
        }

        // 越界索引与非新增下拉不写入配置。
        assert!(store_new_dropdown_choice(&mut cfg, DropdownId::SelectionStyle, 99).is_none());
        assert!(store_new_dropdown_choice(&mut cfg, DropdownId::HistoryLimit, 0).is_none());
        assert_eq!(cfg.selection_style, "card");
    }

    #[test]
    fn numeric_p1_inputs_parse_and_clamp() {
        assert_eq!(parse_clamped_range("", 90, 1, 100), 90);
        assert_eq!(parse_clamped_range("   ", 90, 1, 100), 90);
        assert_eq!(parse_clamped_range("abc", 90, 1, 100), 90);
        assert_eq!(parse_clamped_range("-5", 90, 1, 100), 90);
        assert_eq!(parse_clamped_range("0", 90, 1, 100), 1);
        assert_eq!(parse_clamped_range("1", 90, 1, 100), 1);
        assert_eq!(parse_clamped_range(" 77 ", 90, 1, 100), 77);
        assert_eq!(parse_clamped_range("101", 90, 1, 100), 100);
        assert_eq!(parse_clamped_range("99999", 90, 1, 100), 100);

        assert_eq!(parse_clamped_range("", 20, 1, 50), 20);
        assert_eq!(parse_clamped_range("abc", 20, 1, 50), 20);
        assert_eq!(parse_clamped_range("0", 20, 1, 50), 1);
        assert_eq!(parse_clamped_range("50", 20, 1, 50), 50);
        assert_eq!(parse_clamped_range("51", 20, 1, 50), 50);
        assert_eq!(parse_clamped_range("999", 20, 1, 50), 50);
    }

    #[test]
    fn new_checkbox_controls_toggle_boolean_config_fields() {
        use super::super::state::toggle_flag;
        use super::super::ControlId;

        let mut cfg = AppConfig::default();
        assert!(toggle_flag(&mut cfg, ControlId::CheckCaptureCursor).is_some());
        assert!(cfg.capture_cursor);
        assert!(toggle_flag(&mut cfg, ControlId::CheckCaptureCursor).is_some());
        assert!(!cfg.capture_cursor);

        assert!(toggle_flag(&mut cfg, ControlId::CheckSilentExecution).is_some());
        assert!(cfg.silent_execution_enabled);
        assert!(toggle_flag(&mut cfg, ControlId::CheckPinPersist).is_some());
        assert!(cfg.pin_persist);
        assert!(toggle_flag(&mut cfg, ControlId::CheckPinPersistClosed).is_some());
        assert!(!cfg.pin_persist_closed);
        assert!(toggle_flag(&mut cfg, ControlId::CheckPinAutoFit).is_some());
        assert!(!cfg.pin_auto_fit);
        assert!(toggle_flag(&mut cfg, ControlId::CheckPinCopyClose).is_some());
        assert!(cfg.pin_copy_close);

        // 非新增开关不由该辅助处理，配置不变。
        assert!(toggle_flag(&mut cfg, ControlId::CheckAutoStart).is_none());
        assert!(!cfg.auto_start);
    }

    #[test]
    fn record_save_fields_are_bound_to_config() {
        use super::super::state::{input_field_mut, path_field_mut, PathField};

        let mut cfg = AppConfig::default();
        *path_field_mut(&mut cfg, PathField::RecordSaveDir) = r"D:\Recordings".into();
        assert_eq!(cfg.record_save_dir, r"D:\Recordings");
        *input_field_mut(&mut cfg, InputId::RecordNameTemplate) = "{prefix}_Rec_{datetime}".into();
        assert_eq!(cfg.record_name_template, "{prefix}_Rec_{datetime}");
    }
}
