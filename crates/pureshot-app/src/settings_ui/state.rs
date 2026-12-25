//! 设置窗口运行时状态、输入字段枚举与状态变更辅助。

use std::sync::mpsc::Receiver;

use pureshot_core::PhysicalRect;
use tracing::{error, info};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::KillTimer;

use crate::config::{apply_auto_start, AppConfig};
use crate::text::FontSet;
use crate::toast::{show_message_for_window, ToastTone};
use crate::updater::{DownloadProgress, UpdateSource};

use super::update::UpdateEvent;
use super::{
    ActiveHotkeys, ControlId, DropdownId, HitItem, HotkeyTarget, SettingsTab, TipItem,
    TIMER_RESET_CONFIRM,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputId {
    FilePrefix,
    WatermarkText,
    AiOcrEndpoint,
    AiOcrModel,
    AiOcrApiKey,
    TranslateEndpoint,
    TranslateModel,
    TranslateApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathField {
    SaveDir,
    LocalOcrBridge,
    LocalOcrExe,
    LocalOcrDir,
    PpOcrWorker,
    PpOcrModels,
}

pub(super) fn input_field_mut(cfg: &mut AppConfig, id: InputId) -> &mut String {
    match id {
        InputId::FilePrefix => &mut cfg.file_prefix,
        InputId::WatermarkText => &mut cfg.annotation.watermark_text,
        InputId::AiOcrEndpoint => &mut cfg.ai_ocr_endpoint,
        InputId::AiOcrModel => &mut cfg.ai_ocr_model,
        InputId::AiOcrApiKey => &mut cfg.ai_ocr_api_key,
        InputId::TranslateEndpoint => &mut cfg.translate_endpoint,
        InputId::TranslateModel => &mut cfg.translate_model,
        InputId::TranslateApiKey => &mut cfg.translate_api_key,
    }
}

pub(super) fn path_field_mut(cfg: &mut AppConfig, field: PathField) -> &mut String {
    match field {
        PathField::SaveDir => &mut cfg.save_dir,
        PathField::LocalOcrBridge => &mut cfg.local_ocr_bridge,
        PathField::LocalOcrExe => &mut cfg.local_ocr_exe,
        PathField::LocalOcrDir => &mut cfg.local_ocr_dir,
        PathField::PpOcrWorker => &mut cfg.pp_ocr_worker,
        PathField::PpOcrModels => &mut cfg.pp_ocr_models,
    }
}

pub(super) struct SettingsState {
    pub(super) hwnd: HWND,
    pub(super) inline_edit: HWND,
    pub(super) inline_edit_font: HFONT,
    pub(super) syncing_edit: bool,
    pub(super) scale: f32,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) fonts: FontSet,
    pub(super) bgra: Vec<u8>,
    pub(super) config: AppConfig,
    pub(super) active_hotkeys: ActiveHotkeys,
    pub(super) recording_hotkey: Option<HotkeyTarget>,
    pub(super) tab: SettingsTab,
    /// 当前是否深色主题（由 `ui_theme` 配置解析，切换外观时重算）。
    pub(super) dark: bool,
    /// 侧边栏是否收起（持久化到 `settings_sidebar_collapsed`）。
    pub(super) sidebar_collapsed: bool,
    /// 窗口当前是否最大化（顶部栏按钮据此切换还原图标）。
    pub(super) maximized: bool,
    pub(super) scroll_y: i32,
    pub(super) max_scroll: i32,
    pub(super) scrollbar_track: Option<PhysicalRect>,
    pub(super) scrollbar_thumb: Option<PhysicalRect>,
    pub(super) dragging_scrollbar: Option<(i32, i32)>,
    pub(super) hovered: Option<ControlId>,
    pub(super) open_dropdown: Option<(DropdownId, PhysicalRect)>,
    pub(super) focused_input: Option<InputId>,
    pub(super) tracking: bool,
    pub(super) confirm_reset: bool,
    pub(super) show_ai_api_key: bool,
    pub(super) show_translate_api_key: bool,
    pub(super) ai_testing: bool,
    pub(super) ai_test_status: Option<(bool, String)>,
    pub(super) translate_testing: bool,
    pub(super) translate_test_status: Option<(bool, String)>,
    pub(super) update_checking: bool,
    pub(super) update_status: Option<(bool, String, Option<String>)>,
    pub(super) update_available: Option<(String, UpdateSource)>,
    pub(super) update_installing: bool,
    pub(super) download_progress: Option<DownloadProgress>,
    pub(super) update_events: Option<Receiver<UpdateEvent>>,
    pub(super) hits: Vec<HitItem>,
    /// 本帧绘制的悬浮提示（问号说明与纯图标按钮）。
    pub(super) tips: Vec<TipItem>,
    pub(super) on_saved: Box<dyn Fn(AppConfig) -> (ActiveHotkeys, Option<String>)>,
}

/// 设置窗口内的操作反馈统一走标准气泡通知（锚定在设置窗口顶部）。
///
/// `_auto_hide` 保留参数位以兼容既有调用点；气泡自身按时长自动消失。
pub(super) fn set_notice(
    st: &mut SettingsState,
    tone: ToastTone,
    msg: impl Into<String>,
    _auto_hide: bool,
) {
    show_message_for_window(st.hwnd, msg.into(), tone);
}

pub(super) fn clear_reset_confirm(st: &mut SettingsState) {
    if st.confirm_reset {
        st.confirm_reset = false;
        unsafe {
            let _ = KillTimer(st.hwnd, TIMER_RESET_CONFIRM);
        }
    }
}

pub(super) fn persist_config(st: &mut SettingsState, notice: &str, sync_autostart: bool) {
    if let Err(err) = st.config.save_merging_record_prefs() {
        error!("failed to save config: {err}");
        set_notice(st, ToastTone::Error, format!("保存配置失败：{err}"), true);
        return;
    }
    if sync_autostart {
        if let Err(err) = apply_auto_start(st.config.auto_start) {
            error!("failed to sync auto-start registry: {err}");
        }
    }
    let (active, warning) = (st.on_saved)(st.config.clone());
    st.active_hotkeys = active;
    if let Some(warn_msg) = warning {
        set_notice(st, ToastTone::Error, warn_msg, true);
    } else {
        set_notice(st, ToastTone::Success, notice, true);
    }
    info!(notice, "settings persisted");
}
