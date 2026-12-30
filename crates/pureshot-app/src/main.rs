#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod canvas;
mod collage_ui;
mod config;
mod countdown;
mod floating_ui;
mod history;
mod history_ui;
mod icons;
mod image_editor;
mod logging;
mod memory;
mod overlay;
mod pin;
mod record_result;
mod record_ui;
mod render;
mod session;
mod settings_ui;
mod sha256;
mod split_ui;
mod stitch_ui;
mod text;
mod toast;
mod translate_layout;
mod translate_ui;
mod ui_theme;
mod update_schedule;
mod updater;

pub(crate) use pureshot_ui::{color_picker, size_editor, theme};

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pureshot_capture::{capture_desktop, capture_desktop_with_cursor};
use pureshot_core::{CapturedFrame, MonitorInfo, PhysicalPoint, PhysicalRect, PngCompressionLevel};
use pureshot_platform::hotkey::{
    HOTKEY_CAPTURE_FULLSCREEN_ID, HOTKEY_CAPTURE_LAST_ID, HOTKEY_CAPTURE_MONITOR_ID,
    HOTKEY_CAPTURE_WINDOW_ID, HOTKEY_OCR_ID, HOTKEY_RECORD_ID, HOTKEY_TRANSLATE_SELECTION_ID,
};
use pureshot_platform::{
    enable_per_monitor_v2, encode_image_file, enumerate_monitors, enumerate_visible_windows,
    foreground_window_info, is_capture_hotkey_id, save_image_with_dialog_named,
    write_files_to_clipboard, write_image_to_clipboard, write_text_to_clipboard,
    HotKeyRegistration, ImageFileFormat, PlatformError, SingleInstance, SnapWindow, TrayIcon,
    CAPTURE_DELAY_SECONDS, CMD_CAPTURE, CMD_DELAYED_CAPTURE_BASE, CMD_DISABLE_UPDATE_NOTIFY,
    CMD_EXIT, CMD_HISTORY, CMD_IGNORE_UPDATE, CMD_OPEN_IMAGE, CMD_PIN_CLIPBOARD,
    CMD_RECENT_COLOR_BASE, CMD_RESTORE_CLOSED_PIN_BASE, CMD_RESTORE_PIN, CMD_SETTINGS,
    CMD_TOGGLE_PINS, CMD_UNTHRU_PINS, CMD_UPDATE, HOTKEY_DELAYED_CAPTURE_ID, HOTKEY_PIN_ID,
    HOTKEY_QUICK_COPY_ID, HOTKEY_TOGGLE_PINS_ID, HOTKEY_TRANSLATE_ID, WM_TRAY_ICON,
};
use pureshot_ui::canvas::frame_style::{apply_frame_style, FrameStylePreset};
use pureshot_ui::canvas::session_io::offset_annotations;
use pureshot_ui::selection_aspect::AspectRatio;
use tracing::{error, info, warn};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW, SetTimer,
    SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA, MSG, WM_CLOSE, WM_COMMAND, WM_HOTKEY,
    WM_LBUTTONDBLCLK, WM_POWERBROADCAST, WM_RBUTTONUP, WM_TIMECHANGE, WM_TIMER, WM_USER, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

const TIMER_IDLE_MAINTENANCE: usize = 0x4101;
const IDLE_MAINTENANCE_MS: u32 = 60_000;
const TIMER_BG_UPDATE_CHECK: usize = 0x4102;
const TIMER_DELAYED_CAPTURE: usize = 0x4103;
const TIMER_RESTORE_PINS: usize = 0x4104;
const RESTORE_PINS_DELAY_MS: u32 = 500;
const BG_UPDATE_CHECK_INTERVAL_MS: u32 = 60 * 60 * 1000;
const WM_BG_UPDATE_DONE: u32 = WM_USER + 140;
const WM_OPEN_UPDATE_SETTINGS: u32 = WM_USER + 141;

use crate::canvas::Annotation;
use crate::config::AppConfig;
use crate::history::{HistoryPolicy, HistorySession, HistoryStore};
use crate::overlay::{ActiveOverlay, OverlayOptions, OverlayResult, PinViewport, WM_CAPTURE_DONE};
use crate::session::{CaptureDoubleClickAction, CaptureMiddleClickAction, CaptureOutcome};
use crate::settings_ui::ActiveHotkeys;

#[derive(Debug, Clone, Default)]
struct CaptureOrigin {
    app: String,
    window: String,
    monitor: String,
    window_hwnd: isize,
}

impl CaptureOrigin {
    fn capture(monitors: &[MonitorInfo], cursor: PhysicalPoint) -> Self {
        let info = foreground_window_info();
        let monitor = monitors
            .iter()
            .find(|m| m.bounds.contains(cursor))
            .or_else(|| monitors.iter().find(|m| m.is_primary))
            .map(|m| monitor_display_name(&m.name))
            .unwrap_or_default();
        Self {
            app: info.app,
            window: info.title,
            monitor,
            window_hwnd: info.hwnd,
        }
    }
}

/// 去掉 Win32 设备名 `\\.\DISPLAY1` 的前缀，供 `{monitor}` 命名变量使用。
fn monitor_display_name(raw: &str) -> String {
    raw.rsplit('\\')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(raw)
        .to_string()
}

fn current_cursor_point() -> PhysicalPoint {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    PhysicalPoint::new(pt.x, pt.y)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureIntent {
    Normal,
    QuickCopy,
    Translate,
    Window,
    Monitor,
    Fullscreen,
    LastSelection,
    Ocr,
    /// 静默执行：快速选区热键在开启 `silent_execution_enabled` 时使用。
    Silent,
}

/// 静默主操作（设置项 `silent_execution_action`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SilentAction {
    Copy,
    Pin,
    Save,
    Ocr,
}

impl SilentAction {
    fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "pin" => Self::Pin,
            "save" => Self::Save,
            "ocr" => Self::Ocr,
            _ => Self::Copy,
        }
    }
}

/// 静默后置一次性动作（设置项 `silent_post_action`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SilentPostAction {
    None,
    SaveAfterCopy,
    CopyAfterPin,
    CopyFileAfterSave,
}

impl SilentPostAction {
    fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "save_after_copy" => Self::SaveAfterCopy,
            "copy_after_pin" => Self::CopyAfterPin,
            "copy_file_after_save" => Self::CopyFileAfterSave,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SilentPlan {
    action: SilentAction,
    post: SilentPostAction,
}

/// 解析静默动作链：总开关关闭返回 None（保持现状）；与主操作不匹配的后置动作忽略。
fn resolve_silent_plan(enabled: bool, action_key: &str, post_key: &str) -> Option<SilentPlan> {
    if !enabled {
        return None;
    }
    let action = SilentAction::from_key(action_key);
    let post = match (action, SilentPostAction::from_key(post_key)) {
        (SilentAction::Copy, SilentPostAction::SaveAfterCopy) => SilentPostAction::SaveAfterCopy,
        (SilentAction::Pin, SilentPostAction::CopyAfterPin) => SilentPostAction::CopyAfterPin,
        (SilentAction::Save, SilentPostAction::CopyFileAfterSave) => {
            SilentPostAction::CopyFileAfterSave
        }
        _ => SilentPostAction::None,
    };
    Some(SilentPlan { action, post })
}

/// 按热键意图解析截图蒙层的初始选区；无有效目标时回退普通截图（返回 `None`）。
fn resolve_initial_selection(
    intent: CaptureIntent,
    origin: &CaptureOrigin,
    cursor: PhysicalPoint,
    monitors: &[MonitorInfo],
    snapshot_bounds: PhysicalRect,
    snap_rects: &[SnapWindow],
    last_selection: Option<PhysicalRect>,
) -> Option<PhysicalRect> {
    match intent {
        CaptureIntent::Window => snap_rects
            .iter()
            .find(|w| w.hwnd == origin.window_hwnd && !w.bounds.is_empty())
            .map(|w| w.bounds),
        CaptureIntent::Monitor => monitors
            .iter()
            .find(|m| m.bounds.contains(cursor))
            .or_else(|| monitors.iter().find(|m| m.is_primary))
            .map(|m| m.bounds),
        CaptureIntent::Fullscreen => Some(snapshot_bounds),
        CaptureIntent::LastSelection => last_selection
            .and_then(|rect| rect.intersect(&snapshot_bounds))
            .filter(|rect| !rect.is_empty()),
        _ => None,
    }
}

struct AppController {
    hwnd: HWND,
    tray: TrayIcon,
    capture_hotkey: Option<HotKeyRegistration>,
    capture_extra_hotkeys: Vec<Option<HotKeyRegistration>>,
    quick_copy_hotkey: Option<HotKeyRegistration>,
    delayed_capture_hotkey: Option<HotKeyRegistration>,
    pin_hotkey: Option<HotKeyRegistration>,
    toggle_pins_hotkey: Option<HotKeyRegistration>,
    translate_hotkey: Option<HotKeyRegistration>,
    record_hotkey: Option<HotKeyRegistration>,
    capture_window_hotkey: Option<HotKeyRegistration>,
    capture_monitor_hotkey: Option<HotKeyRegistration>,
    capture_fullscreen_hotkey: Option<HotKeyRegistration>,
    capture_last_hotkey: Option<HotKeyRegistration>,
    ocr_hotkey: Option<HotKeyRegistration>,
    translate_selection_hotkey: Option<HotKeyRegistration>,
    /// 录屏会话期间临时挂起全部全局热键，避免用户正常操作其他软件时快捷键被 PureShot 截走。
    hotkeys_suspended: bool,
    overlay: Option<ActiveOverlay>,
    delayed_capture_at: Option<Instant>,
    overlay_quick_copy: bool,
    /// 当前蒙层是否由「静默执行」意图启动（结束时按配置执行主操作与后置链）。
    overlay_silent: bool,
    capture_origin: CaptureOrigin,
    editing_pin: Option<HWND>,
    config: AppConfig,
    history: HistoryStore,
    update_in_flight: bool,
    update_notified_version: String,
}

fn update_interaction_active(c: &AppController) -> bool {
    c.overlay.is_some()
        || c.editing_pin.is_some()
        || c.delayed_capture_at.is_some()
        || record_ui::is_active()
        || image_editor::active_count() > 0
        || settings_ui::is_open()
}

fn maybe_notify_cached_update(hwnd: HWND, controller: &RefCell<AppController>) {
    let mut c = controller.borrow_mut();
    if update_interaction_active(&c) || !c.config.auto_check_update {
        return;
    }
    let Some(info) = updater::cached_available_update() else {
        return;
    };
    if update_schedule::should_suppress_version(&c.config.skipped_version, &info.latest)
        || c.update_notified_version == info.latest
    {
        return;
    }
    c.update_notified_version.clone_from(&info.latest);
    toast::show_action_toast(
        format!("PureShot 有新版本 {}", info.latest),
        format!(
            "来自 {} · 点击前往设置，右键托盘可关闭提醒",
            info.source.label()
        ),
        hwnd,
        WM_OPEN_UPDATE_SETTINGS,
    );
}

fn register_extra_capture_hotkeys(
    hwnd: HWND,
    specs: &[String],
) -> (Vec<Option<HotKeyRegistration>>, bool) {
    let mut regs = Vec::with_capacity(specs.len());
    let mut conflict = false;
    for (idx, spec) in specs.iter().enumerate() {
        match HotKeyRegistration::register_capture_extra(hwnd, idx, spec) {
            Ok(reg) => regs.push(Some(reg)),
            Err(err) => {
                warn!(index = idx, spec = %spec, "failed to bind extra capture hotkey: {err}");
                regs.push(None);
                conflict = true;
            }
        }
    }
    (regs, conflict)
}

fn format_capture_hotkey_summary(
    primary: Option<&HotKeyRegistration>,
    extras: &[Option<HotKeyRegistration>],
) -> String {
    let mut labels: Vec<&str> = Vec::with_capacity(1 + extras.len());
    if let Some(p) = primary {
        labels.push(p.label());
    }
    for reg in extras.iter().flatten() {
        labels.push(reg.label());
    }
    match labels.as_slice() {
        [] => "未绑定".to_string(),
        [only] => (*only).to_string(),
        [first, second] => format!("{first} / {second}"),
        [first, rest @ ..] => format!("{first} (+{})", rest.len()),
    }
}

impl AppController {
    fn active_hotkeys(&self) -> ActiveHotkeys {
        ActiveHotkeys {
            capture: self
                .capture_hotkey
                .as_ref()
                .map(|h| h.label().to_string())
                .unwrap_or_else(|| "未绑定".into()),
            capture_extra: self
                .capture_extra_hotkeys
                .iter()
                .map(|reg| reg.as_ref().map(|h| h.label().to_string()))
                .collect(),
            quick_copy: self
                .quick_copy_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            pin: self.pin_hotkey.as_ref().map(|h| h.label().to_string()),
            delayed_capture: self
                .delayed_capture_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            toggle_pins: self
                .toggle_pins_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            translate: self
                .translate_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            record: self.record_hotkey.as_ref().map(|h| h.label().to_string()),
            capture_window: self
                .capture_window_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            capture_monitor: self
                .capture_monitor_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            capture_fullscreen: self
                .capture_fullscreen_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            capture_last: self
                .capture_last_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            ocr: self.ocr_hotkey.as_ref().map(|h| h.label().to_string()),
            translate_selection: self
                .translate_selection_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
        }
    }

    fn capture_summary_label(&self) -> String {
        format_capture_hotkey_summary(self.capture_hotkey.as_ref(), &self.capture_extra_hotkeys)
    }

    fn visible_available_update(&self) -> Option<String> {
        if !self.config.auto_check_update {
            return None;
        }
        let info = updater::cached_available_update()?;
        if update_schedule::should_suppress_version(&self.config.skipped_version, &info.latest) {
            return None;
        }
        Some(info.latest)
    }

    fn build_tray_tooltip(&self) -> String {
        let cap = self.capture_summary_label();
        let base = match self.pin_hotkey.as_ref().map(|h| h.label()) {
            Some(p) => format!("PureShot ({cap} / {p})"),
            None => format!("PureShot ({cap})"),
        };
        match self.visible_available_update() {
            Some(latest) => format!("{base} · 有新版本 {latest}"),
            None => base,
        }
    }

    fn refresh_tray_tooltip(&self) {
        let tooltip = self.build_tray_tooltip();
        self.tray.update_tooltip(&tooltip);
    }

    /// 释放全部已注册的全局热键（Drop 自动调用 `UnregisterHotKey`）。
    fn clear_hotkey_registrations(&mut self) {
        self.capture_hotkey = None;
        self.capture_extra_hotkeys.clear();
        self.quick_copy_hotkey = None;
        self.delayed_capture_hotkey = None;
        self.pin_hotkey = None;
        self.toggle_pins_hotkey = None;
        self.translate_hotkey = None;
        self.record_hotkey = None;
        self.capture_window_hotkey = None;
        self.capture_monitor_hotkey = None;
        self.capture_fullscreen_hotkey = None;
        self.capture_last_hotkey = None;
        self.ocr_hotkey = None;
        self.translate_selection_hotkey = None;
    }

    /// 录屏会话期间挂起/恢复全部全局热键；托盘提示保持挂起前的快捷键展示。
    fn set_hotkeys_suspended(&mut self, suspended: bool) {
        if self.hotkeys_suspended == suspended {
            return;
        }
        self.hotkeys_suspended = suspended;
        if suspended {
            self.clear_hotkey_registrations();
            info!("global hotkeys suspended during screen recording");
        } else {
            self.rebind_hotkeys();
            info!("global hotkeys restored after screen recording");
        }
    }

    /// 释放旧热键并按当前配置重新注册全局热键，返回冲突提示（如有）。
    /// 录屏会话挂起期间只清空旧注册，不重新注册（结束时统一恢复）。
    fn rebind_hotkeys(&mut self) -> Option<String> {
        self.clear_hotkey_registrations();
        if self.hotkeys_suspended {
            return None;
        }

        let mut any_conflict = false;
        match HotKeyRegistration::register_capture(self.hwnd, &self.config.hotkey_capture) {
            Ok(reg) => self.capture_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind capture hotkey: {err}");
                any_conflict = true;
            }
        }
        let (extra_regs, extra_conflict) =
            register_extra_capture_hotkeys(self.hwnd, &self.config.hotkey_capture_extra);
        self.capture_extra_hotkeys = extra_regs;
        any_conflict |= extra_conflict;

        match HotKeyRegistration::register_quick_copy(self.hwnd, &self.config.hotkey_quick_copy) {
            Ok(reg) => self.quick_copy_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind quick-copy hotkey: {err}");
                any_conflict = true;
            }
        }
        if !self.config.hotkey_delayed_capture.trim().is_empty() {
            match HotKeyRegistration::register_delayed_capture(
                self.hwnd,
                &self.config.hotkey_delayed_capture,
            ) {
                Ok(reg) => self.delayed_capture_hotkey = Some(reg),
                Err(err) => {
                    warn!("failed to bind delayed-capture hotkey: {err}");
                    any_conflict = true;
                }
            }
        }
        match HotKeyRegistration::register_pin(self.hwnd, &self.config.hotkey_pin) {
            Ok(reg) => self.pin_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind pin hotkey: {err}");
                any_conflict = true;
            }
        }
        match HotKeyRegistration::register_toggle_pins(self.hwnd, &self.config.hotkey_toggle_pins) {
            Ok(reg) => self.toggle_pins_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind toggle-pins hotkey: {err}");
                any_conflict = true;
            }
        }
        match HotKeyRegistration::register_translate(self.hwnd, &self.config.hotkey_translate) {
            Ok(reg) => self.translate_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind translate hotkey: {err}");
                any_conflict = true;
            }
        }
        match HotKeyRegistration::register_record(self.hwnd, &self.config.hotkey_record) {
            Ok(reg) => self.record_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind record hotkey: {err}");
                any_conflict = true;
            }
        }
        if !self.config.hotkey_capture_window.trim().is_empty() {
            match HotKeyRegistration::register_capture_window(
                self.hwnd,
                &self.config.hotkey_capture_window,
            ) {
                Ok(reg) => self.capture_window_hotkey = Some(reg),
                Err(err) => {
                    warn!("failed to bind window capture hotkey: {err}");
                    any_conflict = true;
                }
            }
        }
        if !self.config.hotkey_capture_monitor.trim().is_empty() {
            match HotKeyRegistration::register_capture_monitor(
                self.hwnd,
                &self.config.hotkey_capture_monitor,
            ) {
                Ok(reg) => self.capture_monitor_hotkey = Some(reg),
                Err(err) => {
                    warn!("failed to bind monitor capture hotkey: {err}");
                    any_conflict = true;
                }
            }
        }
        if !self.config.hotkey_capture_fullscreen.trim().is_empty() {
            match HotKeyRegistration::register_capture_fullscreen(
                self.hwnd,
                &self.config.hotkey_capture_fullscreen,
            ) {
                Ok(reg) => self.capture_fullscreen_hotkey = Some(reg),
                Err(err) => {
                    warn!("failed to bind fullscreen capture hotkey: {err}");
                    any_conflict = true;
                }
            }
        }
        if !self.config.hotkey_capture_last.trim().is_empty() {
            match HotKeyRegistration::register_capture_last(
                self.hwnd,
                &self.config.hotkey_capture_last,
            ) {
                Ok(reg) => self.capture_last_hotkey = Some(reg),
                Err(err) => {
                    warn!("failed to bind repeat-last capture hotkey: {err}");
                    any_conflict = true;
                }
            }
        }
        if !self.config.hotkey_ocr.trim().is_empty() {
            match HotKeyRegistration::register_ocr(self.hwnd, &self.config.hotkey_ocr) {
                Ok(reg) => self.ocr_hotkey = Some(reg),
                Err(err) => {
                    warn!("failed to bind OCR hotkey: {err}");
                    any_conflict = true;
                }
            }
        }
        if !self.config.hotkey_translate_selection.trim().is_empty() {
            match HotKeyRegistration::register_translate_selection(
                self.hwnd,
                &self.config.hotkey_translate_selection,
            ) {
                Ok(reg) => self.translate_selection_hotkey = Some(reg),
                Err(err) => {
                    warn!("failed to bind translate-selection hotkey: {err}");
                    any_conflict = true;
                }
            }
        }

        let tooltip = self.build_tray_tooltip();
        self.tray.update_tooltip(&tooltip);

        any_conflict.then(|| "部分快捷键被占用，请在设置中更换".to_string())
    }

    fn apply_config(&mut self, next: AppConfig) -> (ActiveHotkeys, Option<String>) {
        let hotkeys_changed = self.config.hotkey_capture != next.hotkey_capture
            || self.config.hotkey_capture_extra != next.hotkey_capture_extra
            || self.config.hotkey_quick_copy != next.hotkey_quick_copy
            || self.config.hotkey_delayed_capture != next.hotkey_delayed_capture
            || self.config.hotkey_pin != next.hotkey_pin
            || self.config.hotkey_toggle_pins != next.hotkey_toggle_pins
            || self.config.hotkey_translate != next.hotkey_translate
            || self.config.hotkey_record != next.hotkey_record
            || self.config.hotkey_capture_window != next.hotkey_capture_window
            || self.config.hotkey_capture_monitor != next.hotkey_capture_monitor
            || self.config.hotkey_capture_fullscreen != next.hotkey_capture_fullscreen
            || self.config.hotkey_capture_last != next.hotkey_capture_last
            || self.config.hotkey_ocr != next.hotkey_ocr
            || self.config.hotkey_translate_selection != next.hotkey_translate_selection;
        let auto_check_changed = self.config.update_check_interval != next.update_check_interval;
        let update_source_changed = self.config.update_source != next.update_source;
        let expected_history_dir = AppConfig::app_data_dir().join("history");
        if self.history.root() != expected_history_dir {
            self.history = HistoryStore::open(expected_history_dir);
            history_ui::refresh_if_open();
        }
        pin::apply_pin_preferences(
            &next.pin_card_style,
            &next.pin_double_click,
            next.pin_default_topmost,
            &next.pin_middle_click_action,
            next.pin_copy_close,
            next.pin_auto_fit,
        );
        self.config = next;
        if update_source_changed {
            self.config.update_etag.clear();
            updater::set_cached_available_update(None);
        }
        if !self.config.auto_check_update {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_BG_UPDATE_CHECK);
            }
            updater::set_cached_available_update(None);
        } else if auto_check_changed || update_source_changed {
            let delay = 60_000 + (update_schedule::unix_now() % 60_001) as u32;
            unsafe {
                let _ = SetTimer(self.hwnd, TIMER_BG_UPDATE_CHECK, delay, None);
            }
        }
        let warning = if hotkeys_changed {
            self.rebind_hotkeys()
        } else {
            if auto_check_changed {
                self.refresh_tray_tooltip();
            }
            None
        };
        (self.active_hotkeys(), warning)
    }

    fn remember_selection(&mut self, rect: PhysicalRect) {
        if self.config.last_selection != Some(rect) {
            self.config.last_selection = Some(rect);
            if let Err(err) = self.config.save_merging_record_prefs() {
                warn!("failed to persist last selection: {err}");
            }
        }
    }

    fn configured_encode(&self, frame: &CapturedFrame) -> (Vec<u8>, &'static str) {
        let format = ImageFileFormat::from_key(&self.config.save_image_format);
        let level = PngCompressionLevel::from_key(&self.config.png_compression);
        let quality = self.config.save_jpeg_quality.clamp(1, 100) as u8;
        match encode_image_file(frame, format, quality, level) {
            Ok(bytes) => (bytes, format.extension()),
            Err(err) => {
                warn!(
                    "failed to encode image as {}: {err}; falling back to PNG",
                    format.as_key()
                );
                (
                    frame.encode_png().unwrap_or_default(),
                    ImageFileFormat::Png.extension(),
                )
            }
        }
    }

    fn write_image_to_save_dir(
        &self,
        frame: &CapturedFrame,
        dir: &Path,
        origin: &CaptureOrigin,
    ) -> std::io::Result<PathBuf> {
        let (bytes, ext) = self.configured_encode(frame);
        let mut name = self.config.format_auto_save_filename_with(
            &origin.app,
            &origin.window,
            &origin.monitor,
        );
        let configured_ext = self.config.image_file_extension();
        if ext != configured_ext {
            if let Some(stem) = name.strip_suffix(&format!(".{configured_ext}")) {
                name = format!("{stem}.{ext}");
            }
        }
        let path = dir.join(name);
        std::fs::write(&path, bytes)?;
        Ok(path)
    }

    fn archive_capture(
        &mut self,
        frame: &CapturedFrame,
        kind: &str,
        allow_auto_save: bool,
        force_auto_save: bool,
        origin: &CaptureOrigin,
        session: Option<HistorySession>,
    ) -> Option<PathBuf> {
        if self.config.history_enabled {
            let policy = HistoryPolicy {
                max_entries: self.config.history_limit,
                max_age_days: self.config.history_max_age_days,
                max_disk_bytes: u64::from(self.config.history_max_disk_mb)
                    .saturating_mul(1024 * 1024),
            };
            let result = match session {
                Some(session) if self.config.history_mode == "full" => self
                    .history
                    .record_frame_with_session(frame, kind, &policy, Some(session)),
                Some(_) => self.history.record_frame_with_policy(frame, kind, &policy),
                None => self.history.record_frame_with_policy(frame, kind, &policy),
            };
            if let Err(err) = result {
                error!("failed to record capture history: {err}");
            }
        }
        let should_save = force_auto_save || (allow_auto_save && self.config.auto_save);
        if !should_save {
            return None;
        }
        let dir = PathBuf::from(&self.config.save_dir);
        if dir.as_os_str().is_empty() || std::fs::create_dir_all(&dir).is_err() {
            warn!(dir = %dir.display(), "auto-save directory unavailable");
            return None;
        }
        match self.write_image_to_save_dir(frame, &dir, origin) {
            Ok(path) => {
                info!(path = %path.display(), "auto-saved screenshot");
                Some(path)
            }
            Err(err) => {
                error!("auto-save image failed: {err}");
                None
            }
        }
    }

    fn build_history_session(
        &self,
        raw_snapshot: &CapturedFrame,
        annotations: &[Annotation],
        next_step: u32,
        rect: PhysicalRect,
    ) -> Option<HistorySession> {
        if !self.config.history_enabled || self.config.history_mode != "full" {
            return None;
        }
        let mut raw = raw_snapshot.crop_global(rect)?;
        let mut normalized = annotations.to_vec();
        offset_annotations(&mut normalized, -raw.bounds.x, -raw.bounds.y);
        raw.bounds = PhysicalRect::new(0, 0, raw.bounds.width, raw.bounds.height);
        Some(HistorySession {
            raw_frame: raw,
            annotations: normalized,
            next_step,
        })
    }

    fn styled_frame(&self, frame: CapturedFrame) -> CapturedFrame {
        apply_frame_style(
            &frame,
            FrameStylePreset::from_key(&self.config.selection_style),
        )
    }

    fn current_silent_plan(&self) -> Option<SilentPlan> {
        resolve_silent_plan(
            self.config.silent_execution_enabled,
            &self.config.silent_execution_action,
            &self.config.silent_post_action,
        )
    }

    /// 一键框选复制到剪贴板：若当前正处于截图蒙层中，直接将当前选区/悬停区域复制到剪贴板；
    /// 否则进入直拷选区蒙层，框选/点选松手后立即复制到剪贴板且不弹出工具栏。
    fn trigger_quick_copy_capture(&mut self) {
        if let Some(overlay) = &self.overlay {
            if overlay.confirm_copy() {
                self.overlay_quick_copy = true;
                self.overlay_silent = false;
            }
            return;
        }
        let intent = if self.current_silent_plan().is_some() {
            CaptureIntent::Silent
        } else {
            CaptureIntent::QuickCopy
        };
        self.start_capture_with_intent(intent);
    }

    fn start_capture(&mut self) {
        self.start_capture_with_intent(CaptureIntent::Normal);
    }

    fn start_capture_with_intent(&mut self, intent: CaptureIntent) {
        if self.delayed_capture_at.take().is_some() {
            let _ = unsafe { KillTimer(self.hwnd, TIMER_DELAYED_CAPTURE) };
        }
        if toast::hide_capture_feedback() {
            // 等待桌面合成移除浮层，再采集屏幕。
            let _ = unsafe { DwmFlush() };
        }
        if self.overlay.is_some() {
            return;
        }

        let started = Instant::now();
        let monitors = match enumerate_monitors() {
            Ok(m) if !m.is_empty() => m,
            Ok(_) => {
                warn!("no display monitors detected");
                return;
            }
            Err(err) => {
                error!("monitor enumeration failed: {err}");
                return;
            }
        };

        // 采集前记录触发瞬间的前台窗口与光标所在显示器：创建蒙层后会抢占前台焦点。
        let cursor = current_cursor_point();
        let origin = CaptureOrigin::capture(&monitors, cursor);

        // 在创建 Overlay 之前先采集可见窗口轮廓并冻结桌面帧，防止抢占焦点导致悬浮弹窗消失。
        let snapshot = match capture_desktop_with_cursor(&monitors, self.config.capture_cursor) {
            Ok(frame) => frame,
            Err(err) => {
                error!("desktop capture failed: {err}");
                return;
            }
        };
        let snap_rects = enumerate_visible_windows(snapshot.bounds);
        let initial_selection = resolve_initial_selection(
            intent,
            &origin,
            cursor,
            &monitors,
            snapshot.bounds,
            &snap_rects,
            self.config.last_selection,
        );
        let quick_copy_mode = matches!(
            intent,
            CaptureIntent::QuickCopy | CaptureIntent::Ocr | CaptureIntent::Silent
        );
        let auto_translate = matches!(intent, CaptureIntent::Translate);
        let auto_ocr_mode = matches!(intent, CaptureIntent::Ocr);

        match ActiveOverlay::start(
            self.hwnd,
            monitors,
            snapshot,
            snap_rects,
            OverlayOptions {
                show_shortcut_guide: self.config.show_shortcut_guide,
                default_window_snap: self.config.default_window_snap,
                quick_copy_mode,
                last_selection: self.config.last_selection,
                initial_selection,
                annotation_prefs: self.config.annotation.clone(),
                pin_viewport: None,
                translate_target_lang: self.config.translate_target_lang.clone(),
                auto_translate,
                selection_aspect: AspectRatio::from_key(&self.config.selection_aspect),
                auto_ocr_mode,
                double_click_action: CaptureDoubleClickAction::from_key(
                    &self.config.capture_double_click_action,
                ),
                middle_click_action: CaptureMiddleClickAction::from_key(
                    &self.config.capture_middle_click_action,
                ),
            },
        ) {
            Ok(overlay) => {
                self.editing_pin = None;
                self.overlay_quick_copy = matches!(intent, CaptureIntent::QuickCopy);
                self.overlay_silent = matches!(intent, CaptureIntent::Silent);
                self.capture_origin = origin;
                self.overlay = Some(overlay);
                info!(
                    elapsed_ms = started.elapsed().as_millis(),
                    quick_copy_mode,
                    auto_ocr_mode,
                    ?intent,
                    "capture overlay ready"
                );
            }
            Err(err) => error!("failed to open capture overlays: {err}"),
        }
    }

    /// 延时结束后再采集桌面，给用户留出打开目标菜单或弹窗的时间。
    fn schedule_delayed_capture(&mut self, seconds: u32) {
        if self.overlay.is_some() {
            return;
        }
        let duration = Duration::from_secs(u64::from(seconds));
        let deadline = Instant::now() + duration;
        if unsafe { SetTimer(self.hwnd, TIMER_DELAYED_CAPTURE, 32, None) } == 0 {
            error!("failed to schedule delayed capture");
            return;
        }
        self.delayed_capture_at = Some(deadline);
        toast::hide_capture_feedback();
        toast::show_capture_delay(deadline, duration);
    }

    /// 全局翻译快捷键：选区完成后直接打开翻译窗口，无需再按 T。
    fn start_translate_capture(&mut self) {
        self.start_capture_with_intent(CaptureIntent::Translate);
    }

    /// 全局录屏快捷键：打开截图蒙层并复用免工具栏的快速选区流程，松手后直接开始录屏。
    fn start_record_hotkey_capture(&mut self) {
        if record_ui::is_active() || self.overlay.is_some() {
            info!("ignored record hotkey while capture or recording is already active");
            return;
        }
        crate::session::arm_record_hotkey_mode();
        self.start_capture_with_intent(CaptureIntent::Normal);
        if self.overlay.is_none() {
            // 截屏或蒙层创建失败时撤销标记，避免影响下一次普通截图。
            crate::session::disarm_record_hotkey_mode();
        }
    }

    /// 打开贴图二次标注：将原分辨率贴图合成到桌面画布并预选中该区域，复用完整矢量标注工具栏。
    fn start_pin_annotate(&mut self, pin_hwnd: HWND, pin_frame: CapturedFrame) {
        if self.overlay.is_some() {
            return;
        }
        let mut monitors = match enumerate_monitors() {
            Ok(m) if !m.is_empty() => m,
            _ => return,
        };

        let origin = PhysicalPoint::new(pin_frame.bounds.x, pin_frame.bounds.y);
        let monitor_index = monitors
            .iter()
            .position(|monitor| monitor.bounds.contains(origin))
            .or_else(|| monitors.iter().position(|monitor| monitor.is_primary))
            .unwrap_or(0);
        let bounds = monitors[monitor_index].bounds;
        let (snapshot, initial_selection, pin_viewport) = if pin_hwnd.0.is_null()
            || pin_frame.width() > bounds.width
            || pin_frame.height() > bounds.height
        {
            monitors = vec![monitors.swap_remove(monitor_index)];
            let viewport = PinViewport::new(pin_frame, &monitors[0]);
            let snapshot = CapturedFrame {
                bounds,
                bgra: [38, 32, 30, 255].repeat(bounds.width as usize * bounds.height as usize),
            };
            (snapshot, None, Some(viewport))
        } else {
            if toast::hide_capture_feedback() {
                // 等待桌面合成移除延迟胶囊与活动提示，再采集屏幕。
                let _ = unsafe { DwmFlush() };
            }
            let mut snapshot = match capture_desktop(&monitors) {
                Ok(frame) => frame,
                Err(err) => {
                    error!("desktop capture failed for pin annotate: {err}");
                    return;
                }
            };
            let placed = place_frame_onto_snapshot(&mut snapshot, &pin_frame);
            (snapshot, Some(placed), None)
        };
        match ActiveOverlay::start(
            self.hwnd,
            monitors,
            snapshot,
            Vec::new(),
            OverlayOptions {
                show_shortcut_guide: false,
                default_window_snap: true,
                quick_copy_mode: false,
                last_selection: self.config.last_selection,
                initial_selection,
                annotation_prefs: self.config.annotation.clone(),
                pin_viewport,
                translate_target_lang: self.config.translate_target_lang.clone(),
                auto_translate: false,
                selection_aspect: AspectRatio::Free,
                auto_ocr_mode: false,
                double_click_action: CaptureDoubleClickAction::Copy,
                middle_click_action: CaptureMiddleClickAction::None,
            },
        ) {
            Ok(overlay) => {
                self.editing_pin = Some(pin_hwnd);
                self.overlay_quick_copy = false;
                self.overlay_silent = false;
                self.capture_origin = CaptureOrigin::default();
                self.overlay = Some(overlay);
                info!("opened vector annotation editor for pinned image");
            }
            Err(err) => error!("failed to open pin annotation overlay: {err}"),
        }
    }

    fn complete_capture(&mut self) {
        let Some(overlay) = self.overlay.take() else {
            return;
        };
        let editing_pin = self.editing_pin.take();
        let quick_copy = self.overlay_quick_copy;
        self.overlay_quick_copy = false;
        let silent = std::mem::take(&mut self.overlay_silent);
        let origin = std::mem::take(&mut self.capture_origin);

        // 先销毁所有全屏置顶 Overlay，再持久化标注样式偏好并执行剪贴板/保存/贴图动作。
        let OverlayResult {
            frame: snapshot,
            outcome,
            prefs: next_prefs,
            raw_snapshot,
            annotations,
            next_step,
        } = overlay.take_result();
        if self.config.annotation != next_prefs {
            self.config.annotation = next_prefs;
            if let Err(err) = self.config.save_merging_record_prefs() {
                warn!("failed to persist annotation prefs: {err}");
            }
        }
        if let Some(outcome) = outcome {
            self.handle_capture_outcome(
                snapshot,
                &raw_snapshot,
                &annotations,
                next_step,
                outcome,
                editing_pin,
                quick_copy,
                silent,
                &origin,
            );
        }
        memory::reclaim_with_overlay_state(false);
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_capture_outcome(
        &mut self,
        snapshot: CapturedFrame,
        raw_snapshot: &CapturedFrame,
        annotations: &[Annotation],
        next_step: u32,
        outcome: CaptureOutcome,
        editing_pin: Option<HWND>,
        quick_copy: bool,
        silent: bool,
        origin: &CaptureOrigin,
    ) {
        match outcome {
            CaptureOutcome::Cancelled => info!("capture cancelled"),
            CaptureOutcome::OpenHistory => {
                if let Err(err) = history_ui::open_history_window() {
                    error!("failed to open history window from overlay: {err}");
                }
            }
            CaptureOutcome::CopyColor(color) => match write_text_to_clipboard(&color) {
                Ok(()) => {
                    self.config.push_recent_color(&color);
                    let _ = self.config.save_merging_record_prefs();
                    info!(%color, "copied color to clipboard");
                }
                Err(err) => error!("failed to copy color: {err}"),
            },
            CaptureOutcome::CopyImage(rect) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                let plan = if silent {
                    self.current_silent_plan()
                } else {
                    None
                };
                if matches!(plan.map(|p| p.action), Some(SilentAction::Ocr)) {
                    // OCR 不使用选区成品样式。
                    self.perform_ocr_action(cropped);
                    return;
                }
                let styled = self.styled_frame(cropped);
                let session = if editing_pin.is_none() {
                    self.build_history_session(raw_snapshot, annotations, next_step, rect)
                } else {
                    None
                };
                match plan.map(|p| p.action) {
                    Some(SilentAction::Pin) => {
                        let copy_after =
                            plan.is_some_and(|p| p.post == SilentPostAction::CopyAfterPin);
                        self.perform_pin_action(
                            &styled,
                            editing_pin,
                            "贴图",
                            origin,
                            session,
                            copy_after,
                            true,
                        );
                    }
                    Some(SilentAction::Save) => {
                        let copy_file_after =
                            plan.is_some_and(|p| p.post == SilentPostAction::CopyFileAfterSave);
                        self.perform_save_silent(&styled, "保存", origin, session, copy_file_after);
                    }
                    _ => {
                        let force_save =
                            plan.is_some_and(|p| p.post == SilentPostAction::SaveAfterCopy);
                        self.perform_copy_action(
                            &styled,
                            "复制",
                            origin,
                            session,
                            quick_copy || silent,
                            force_save,
                        );
                    }
                }
            }
            CaptureOutcome::SaveImage(rect) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                let styled = self.styled_frame(cropped);
                let session = if editing_pin.is_none() {
                    self.build_history_session(raw_snapshot, annotations, next_step, rect)
                } else {
                    None
                };
                self.archive_capture(&styled, "保存", false, false, origin, session);
                let default_name = self.config.format_auto_save_filename_with(
                    &origin.app,
                    &origin.window,
                    &origin.monitor,
                );
                let format = ImageFileFormat::from_key(&self.config.save_image_format);
                let quality = self.config.save_jpeg_quality.clamp(1, 100) as u8;
                let level = PngCompressionLevel::from_key(&self.config.png_compression);
                match save_image_with_dialog_named(
                    self.hwnd,
                    &styled,
                    format,
                    quality,
                    level,
                    Some(&default_name),
                ) {
                    Ok(Some(path)) => info!(path = %path.display(), "saved screenshot"),
                    Ok(None) => info!("save dialog dismissed"),
                    Err(err) => {
                        error!("failed to save image: {err}");
                        toast::show_message(format!("保存失败：{err}"), toast::ToastTone::Error);
                    }
                }
            }
            CaptureOutcome::EditImage(rect) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                if let Err(err) = image_editor::open_image_editor(cropped) {
                    error!("failed to open image editor from screenshot: {err}");
                }
            }
            CaptureOutcome::PinImage(rect) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                let styled = self.styled_frame(cropped);
                let session = if editing_pin.is_none() {
                    self.build_history_session(raw_snapshot, annotations, next_step, rect)
                } else {
                    None
                };
                self.perform_pin_action(
                    &styled,
                    editing_pin,
                    "贴图",
                    origin,
                    session,
                    false,
                    false,
                );
            }
            CaptureOutcome::ExtractTextImage(rect) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                self.perform_ocr_action(cropped);
            }
            CaptureOutcome::TranslateImage(rect, lang) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                let mut translate_cfg = self.config.to_translate_config();
                if !lang.is_empty() {
                    // 仅本次截图生效；设置页仍是翻译偏好的唯一持久化入口。
                    translate_cfg.target_lang = lang;
                }
                let ocr_cfg = self.config.to_ocr_config();
                match translate_ui::spawn_translate_window(
                    cropped,
                    ocr_cfg,
                    translate_cfg,
                    translate_ui::TranslateWindowMode::Translate,
                ) {
                    Ok(()) => info!("opened screenshot translation window"),
                    Err(err) => error!("failed to open translation window: {err}"),
                }
            }
            CaptureOutcome::LongScreenshot(rect) => {
                self.remember_selection(rect);
                match stitch_ui::spawn_stitch_session(rect) {
                    Ok(()) => info!("started long screenshot session"),
                    Err(err) => error!("failed to start long screenshot: {err}"),
                }
            }
            CaptureOutcome::RecordScreen(rect) => {
                self.remember_selection(rect);
                match record_ui::spawn_record_session(rect) {
                    Ok(()) => info!("started screen recording session"),
                    Err(err) => error!("failed to start screen recording: {err}"),
                }
            }
        }
    }

    fn perform_copy_action(
        &mut self,
        frame: &CapturedFrame,
        kind: &str,
        origin: &CaptureOrigin,
        session: Option<HistorySession>,
        show_toast: bool,
        force_save: bool,
    ) {
        self.archive_capture(frame, kind, true, force_save, origin, session);
        match write_image_to_clipboard(frame) {
            Ok(()) => {
                if show_toast {
                    toast::show_message_ms(
                        "已复制到剪贴板".into(),
                        toast::ToastTone::Success,
                        1500,
                    );
                }
                info!(
                    width = frame.width(),
                    height = frame.height(),
                    quick_copy = show_toast,
                    "copied screenshot to clipboard"
                );
            }
            Err(err) => {
                error!("clipboard write failed: {err}");
                if show_toast {
                    toast::show_message("写入剪贴板失败".into(), toast::ToastTone::Error);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn perform_pin_action(
        &mut self,
        frame: &CapturedFrame,
        editing_pin: Option<HWND>,
        kind: &str,
        origin: &CaptureOrigin,
        session: Option<HistorySession>,
        copy_after: bool,
        show_toast: bool,
    ) {
        self.archive_capture(frame, kind, true, false, origin, session);
        let pinned = if let Some(pin_hwnd) = editing_pin {
            match pin::replace_pin_frame(pin_hwnd, frame.clone()) {
                Ok(()) => {
                    info!("updated pinned image with annotations");
                    true
                }
                Err(new_frame) => self.spawn_pin(new_frame),
            }
        } else {
            self.spawn_pin(frame.clone())
        };
        if !pinned {
            return;
        }
        if copy_after {
            match write_image_to_clipboard(frame) {
                Ok(()) => {
                    if show_toast {
                        toast::show_message_ms(
                            "已贴图并复制到剪贴板".into(),
                            toast::ToastTone::Success,
                            1500,
                        );
                    }
                    info!("copied pinned image to clipboard");
                }
                Err(err) => {
                    error!("clipboard write failed after pin: {err}");
                    if show_toast {
                        toast::show_message("写入剪贴板失败".into(), toast::ToastTone::Error);
                    }
                }
            }
        } else if show_toast {
            toast::show_message_ms("已贴图到桌面".into(), toast::ToastTone::Success, 1500);
        }
    }

    fn perform_save_silent(
        &mut self,
        frame: &CapturedFrame,
        kind: &str,
        origin: &CaptureOrigin,
        session: Option<HistorySession>,
        copy_file_after: bool,
    ) {
        self.archive_capture(frame, kind, false, false, origin, session);
        let dir = PathBuf::from(&self.config.save_dir);
        let saved = if !dir.as_os_str().is_empty() && std::fs::create_dir_all(&dir).is_ok() {
            self.write_image_to_save_dir(frame, &dir, origin)
        } else {
            Err(std::io::Error::other("保存目录不可用"))
        };
        match saved {
            Ok(path) => {
                info!(path = %path.display(), "silently saved screenshot");
                if copy_file_after {
                    match write_files_to_clipboard(std::slice::from_ref(&path)) {
                        Ok(()) => toast::show_toast(
                            "已保存并复制文件".into(),
                            format!("{} · 已复制到剪贴板", path.display()),
                            Some(path),
                        ),
                        Err(err) => {
                            error!("failed to copy saved file to clipboard: {err}");
                            toast::show_toast(
                                "图片已保存".into(),
                                format!("{} · 复制文件失败", path.display()),
                                Some(path),
                            );
                        }
                    }
                } else {
                    toast::show_toast("图片已保存".into(), path.display().to_string(), Some(path));
                }
            }
            Err(err) => {
                error!("silent save failed: {err}");
                toast::show_message(format!("保存失败：{err}"), toast::ToastTone::Error);
            }
        }
    }

    fn perform_ocr_action(&mut self, frame: CapturedFrame) {
        let ocr_cfg = self.config.to_ocr_config();
        let translate_cfg = self.config.to_translate_config();
        // 文字提取入口统一遵循「识别后动作」：OCR 热键、工具栏按钮、O 键与静默 OCR 行为一致。
        let action = translate_ui::OcrAutoAction::from_key(&self.config.ocr_after_action);
        match translate_ui::spawn_ocr_window(frame, ocr_cfg, translate_cfg, action) {
            Ok(()) => info!(?action, "opened OCR text extraction window"),
            Err(err) => error!("failed to open OCR window: {err}"),
        }
    }

    fn spawn_pin(&self, frame: CapturedFrame) -> bool {
        match pin::spawn_pin_window(frame) {
            Ok(()) => {
                info!("pinned screenshot to desktop");
                true
            }
            Err(err) => {
                error!("failed to spawn pin window: {err}");
                false
            }
        }
    }
}

fn main() {
    logging::init_logging();
    logging::install_panic_hook();
    enable_per_monitor_v2();

    let _instance = match SingleInstance::acquire() {
        Ok(lock) => lock,
        Err(PlatformError::AlreadyRunning) => {
            warn!("PureShot is already running");
            return;
        }
        Err(err) => {
            error!("single-instance lock failed: {err}");
            return;
        }
    };

    updater::cleanup_stale_update_files();
    if let Err(err) = run_app() {
        error!("fatal error: {err}");
    }
}

fn run_app() -> Result<(), PlatformError> {
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let class_name = w!("PureShot.ControllerWindow");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(controller_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name,
            w!("PureShot"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        )?
    };

    let config = AppConfig::load();
    config::sync_auto_start_on_startup(config.auto_start);
    pin::apply_pin_preferences(
        &config.pin_card_style,
        &config.pin_double_click,
        config.pin_default_topmost,
        &config.pin_middle_click_action,
        config.pin_copy_close,
        config.pin_auto_fit,
    );
    let capture_hotkey = HotKeyRegistration::register_capture(hwnd, &config.hotkey_capture).ok();
    let (capture_extra_hotkeys, _) =
        register_extra_capture_hotkeys(hwnd, &config.hotkey_capture_extra);
    let quick_copy_hotkey =
        HotKeyRegistration::register_quick_copy(hwnd, &config.hotkey_quick_copy).ok();
    let delayed_capture_hotkey = (!config.hotkey_delayed_capture.trim().is_empty())
        .then(|| {
            HotKeyRegistration::register_delayed_capture(hwnd, &config.hotkey_delayed_capture).ok()
        })
        .flatten();
    let pin_hotkey = HotKeyRegistration::register_pin(hwnd, &config.hotkey_pin).ok();
    let toggle_pins_hotkey =
        HotKeyRegistration::register_toggle_pins(hwnd, &config.hotkey_toggle_pins).ok();
    let translate_hotkey =
        HotKeyRegistration::register_translate(hwnd, &config.hotkey_translate).ok();
    // 录屏热键注册失败不阻塞启动，设置页会显示实际绑定状态。
    let record_hotkey = HotKeyRegistration::register_record(hwnd, &config.hotkey_record).ok();
    // P0 新增热键默认留空，仅配置了非空快捷键时才注册。
    let capture_window_hotkey = (!config.hotkey_capture_window.trim().is_empty())
        .then(|| {
            HotKeyRegistration::register_capture_window(hwnd, &config.hotkey_capture_window).ok()
        })
        .flatten();
    let capture_monitor_hotkey = (!config.hotkey_capture_monitor.trim().is_empty())
        .then(|| {
            HotKeyRegistration::register_capture_monitor(hwnd, &config.hotkey_capture_monitor).ok()
        })
        .flatten();
    let capture_fullscreen_hotkey = (!config.hotkey_capture_fullscreen.trim().is_empty())
        .then(|| {
            HotKeyRegistration::register_capture_fullscreen(hwnd, &config.hotkey_capture_fullscreen)
                .ok()
        })
        .flatten();
    let capture_last_hotkey = (!config.hotkey_capture_last.trim().is_empty())
        .then(|| HotKeyRegistration::register_capture_last(hwnd, &config.hotkey_capture_last).ok())
        .flatten();
    let ocr_hotkey = (!config.hotkey_ocr.trim().is_empty())
        .then(|| HotKeyRegistration::register_ocr(hwnd, &config.hotkey_ocr).ok())
        .flatten();
    let translate_selection_hotkey = (!config.hotkey_translate_selection.trim().is_empty())
        .then(|| {
            HotKeyRegistration::register_translate_selection(
                hwnd,
                &config.hotkey_translate_selection,
            )
            .ok()
        })
        .flatten();

    let capture_label =
        format_capture_hotkey_summary(capture_hotkey.as_ref(), &capture_extra_hotkeys);
    let tooltip = match pin_hotkey.as_ref().map(|h| h.label()) {
        Some(p) => format!("PureShot ({capture_label} / {p})"),
        None => format!("PureShot ({capture_label})"),
    };
    let tray = TrayIcon::create(hwnd, &tooltip)?;

    info!(hotkey = %capture_label, "PureShot ready in system tray");

    let auto_check_update = config.auto_check_update;
    let pin_persist = config.pin_persist;
    let controller = Box::new(RefCell::new(AppController {
        hwnd,
        tray,
        capture_hotkey,
        capture_extra_hotkeys,
        quick_copy_hotkey,
        delayed_capture_hotkey,
        pin_hotkey,
        toggle_pins_hotkey,
        translate_hotkey,
        record_hotkey,
        capture_window_hotkey,
        capture_monitor_hotkey,
        capture_fullscreen_hotkey,
        capture_last_hotkey,
        ocr_hotkey,
        translate_selection_hotkey,
        hotkeys_suspended: false,
        overlay: None,
        delayed_capture_at: None,
        overlay_quick_copy: false,
        overlay_silent: false,
        capture_origin: CaptureOrigin::default(),
        editing_pin: None,
        config,
        history: HistoryStore::open_default(),
        update_in_flight: false,
        update_notified_version: String::new(),
    }));
    pin::set_controller_hwnd(hwnd);
    record_ui::set_controller_hwnd(hwnd);
    settings_ui::set_controller_hwnd(hwnd);
    let controller_ptr = Box::into_raw(controller);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, controller_ptr as isize);
        SetTimer(hwnd, TIMER_IDLE_MAINTENANCE, IDLE_MAINTENANCE_MS, None);
        if pin_persist {
            // 启动路径不做贴图磁盘恢复，由一次性定时器在托盘就绪后异步执行。
            SetTimer(hwnd, TIMER_RESTORE_PINS, RESTORE_PINS_DELAY_MS, None);
        }
        if auto_check_update {
            let delay = 60_000 + (update_schedule::unix_now() % 60_001) as u32;
            SetTimer(hwnd, TIMER_BG_UPDATE_CHECK, delay, None);
        }
    }
    {
        let controller = unsafe { &*controller_ptr }.borrow();
        if controller.config.notify_on_startup
            && !controller
                .tray
                .show_notification("PureShot 已启动", "PureShot 正在系统托盘运行。")
        {
            warn!("failed to send PureShot startup notification");
        }
    }
    // 启动完成后立即修剪初始工作集，压低常驻内存基线。
    pureshot_platform::trim_working_set();

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(hwnd, TIMER_IDLE_MAINTENANCE);
        let _ = KillTimer(hwnd, TIMER_BG_UPDATE_CHECK);
        let _ = KillTimer(hwnd, TIMER_DELAYED_CAPTURE);
        let _ = KillTimer(hwnd, TIMER_RESTORE_PINS);
        pin::set_shutting_down();
        pin::persist_active_pins();
        toast::hide_capture_feedback();
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(controller_ptr));
    }

    Ok(())
}

unsafe extern "system" fn controller_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<AppController>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let controller = &*ptr;

    match msg {
        WM_HOTKEY => {
            if controller.borrow().hotkeys_suspended
                || settings_ui::is_recording_hotkey()
                || record_ui::is_active()
            {
                return LRESULT(0);
            }
            match wparam.0 as i32 {
                id if is_capture_hotkey_id(id) => controller.borrow_mut().start_capture(),
                HOTKEY_QUICK_COPY_ID => controller.borrow_mut().trigger_quick_copy_capture(),
                HOTKEY_DELAYED_CAPTURE_ID => {
                    let seconds = controller.borrow().config.delay_capture_seconds;
                    controller.borrow_mut().schedule_delayed_capture(seconds);
                }
                HOTKEY_PIN_ID => {
                    if let Err(err) = crate::pin::pin_from_clipboard() {
                        error!("failed to pin clipboard: {err}");
                    }
                }
                HOTKEY_TOGGLE_PINS_ID => {
                    let _ = crate::pin::toggle_all_pins_visibility();
                }
                HOTKEY_TRANSLATE_ID => controller.borrow_mut().start_translate_capture(),
                HOTKEY_RECORD_ID => controller.borrow_mut().start_record_hotkey_capture(),
                HOTKEY_CAPTURE_WINDOW_ID => controller
                    .borrow_mut()
                    .start_capture_with_intent(CaptureIntent::Window),
                HOTKEY_CAPTURE_MONITOR_ID => controller
                    .borrow_mut()
                    .start_capture_with_intent(CaptureIntent::Monitor),
                HOTKEY_CAPTURE_FULLSCREEN_ID => controller
                    .borrow_mut()
                    .start_capture_with_intent(CaptureIntent::Fullscreen),
                HOTKEY_CAPTURE_LAST_ID => controller
                    .borrow_mut()
                    .start_capture_with_intent(CaptureIntent::LastSelection),
                HOTKEY_OCR_ID => controller
                    .borrow_mut()
                    .start_capture_with_intent(CaptureIntent::Ocr),
                HOTKEY_TRANSLATE_SELECTION_ID => {
                    crate::translate_ui::trigger_selection_translate();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CAPTURE_DONE => {
            controller.borrow_mut().complete_capture();
            LRESULT(0)
        }
        pin::WM_PIN_ANNOTATE => {
            if lparam.0 != 0 {
                let payload = Box::from_raw(lparam.0 as *mut (HWND, CapturedFrame));
                let (pin_hwnd, frame) = *payload;
                controller.borrow_mut().start_pin_annotate(pin_hwnd, frame);
            }
            LRESULT(0)
        }
        record_ui::WM_RECORD_SESSION_STATE => {
            // 以实际会话状态为准：新旧会话交替时消息可能交错，避免热键出现短暂的错误恢复。
            let active = record_ui::is_active();
            controller.borrow_mut().set_hotkeys_suspended(active);
            LRESULT(0)
        }
        record_ui::WM_RECORD_FINISHED => {
            if lparam.0 != 0 {
                toast::hide_pill();
                let mut notice = Box::from_raw(lparam.0 as *mut record_ui::RecordFinishNotice);
                match notice.saved_path.clone() {
                    Some(path) => record_result::show(record_result::RecordResult {
                        path,
                        duration_ms: notice.duration_ms,
                        bytes: notice.bytes,
                        frames: notice.frames,
                        dropped: notice.dropped,
                        thumbnail: notice.thumbnail.take(),
                    }),
                    // 初始化或保存失败时没有可交互的成品，仍用轻提示说明原因。
                    None => toast::show_toast(notice.title, notice.subtitle, None),
                }
                memory::reclaim_after_transient_close();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_RESTORE_PINS => {
            let _ = KillTimer(hwnd, TIMER_RESTORE_PINS);
            let before = pin::active_pin_count();
            pin::restore_persisted_pins();
            let restored = pin::active_pin_count().saturating_sub(before);
            if restored > 0 {
                toast::show_message_ms(
                    format!("已恢复 {restored} 个贴图"),
                    toast::ToastTone::Info,
                    2000,
                );
                info!(restored, "restored persisted pins");
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_DELAYED_CAPTURE => {
            let mut c = controller.borrow_mut();
            if let Some(deadline) = c.delayed_capture_at {
                if Instant::now() >= deadline {
                    c.start_capture();
                } else {
                    toast::refresh_capture_delay();
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_IDLE_MAINTENANCE => {
            let (has_overlay, suspended) = {
                let c = controller.borrow();
                (c.overlay.is_some(), c.hotkeys_suspended)
            };
            // 兜底自愈：录屏会话已不存在但仍处于挂起态时恢复全局热键。
            if suspended && !record_ui::is_active() {
                controller.borrow_mut().set_hotkeys_suspended(false);
            }
            memory::periodic_idle_maintenance(has_overlay);
            maybe_notify_cached_update(hwnd, controller);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_BG_UPDATE_CHECK => {
            let (enabled, due, source_key, etag, started_at, already_running) = {
                let mut c = controller.borrow_mut();
                let enabled = c.config.update_check_interval != "manual";
                let now = update_schedule::unix_now();
                let due = update_schedule::is_due(
                    now,
                    c.config.last_check_time,
                    c.config.update_retry_at,
                    &c.config.update_check_interval,
                );
                let already_running = c.update_in_flight || settings_ui::update_is_busy();
                if enabled && due && !already_running {
                    c.update_in_flight = true;
                }
                (
                    enabled,
                    due,
                    c.config.update_source.clone(),
                    c.config.update_etag.clone(),
                    now,
                    already_running,
                )
            };
            if enabled {
                let _ = SetTimer(
                    hwnd,
                    TIMER_BG_UPDATE_CHECK,
                    BG_UPDATE_CHECK_INTERVAL_MS,
                    None,
                );
            } else {
                let _ = KillTimer(hwnd, TIMER_BG_UPDATE_CHECK);
            }
            if !enabled || !due || already_running {
                return LRESULT(0);
            }
            let pref = updater::UpdateSourcePref::from_key(&source_key);
            let hwnd_raw = hwnd.0 as isize;
            std::thread::spawn(move || {
                let res = updater::check_latest_release_cached(pref, &etag);
                let payload = Box::into_raw(Box::new((source_key, started_at, res)));
                if PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_BG_UPDATE_DONE,
                    WPARAM(0),
                    LPARAM(payload as isize),
                )
                .is_err()
                {
                    drop(Box::from_raw(payload));
                }
            });
            LRESULT(0)
        }
        WM_BG_UPDATE_DONE => {
            if lparam.0 != 0 {
                let (source_key, started_at, check) =
                    *Box::from_raw(lparam.0 as *mut (String, u64, updater::ReleaseCheck));
                let (enabled, ignored, config) = {
                    let mut c = controller.borrow_mut();
                    c.update_in_flight = false;
                    // 请求期间切换更新源或完成了较新的手动检查时，丢弃过期结果。
                    if c.config.update_source != source_key || c.config.last_check_time > started_at
                    {
                        return LRESULT(0);
                    }
                    c.config.record_update_check(&check, true);
                    if let Err(err) = c.config.save_merging_record_prefs() {
                        warn!("failed to persist update check schedule: {err}");
                    }
                    (
                        c.config.auto_check_update,
                        c.config.skipped_version.clone(),
                        c.config.clone(),
                    )
                };
                settings_ui::sync_update_metadata(&config);
                let res = check.result;
                if !enabled {
                    return LRESULT(0);
                }
                if let updater::UpdateCheckResult::UpdateAvailable {
                    ref latest, source, ..
                } = res
                {
                    if update_schedule::should_suppress_version(&ignored, latest) {
                        return LRESULT(0);
                    }
                    updater::sync_cached_from_check_result(&res);
                    controller.borrow().refresh_tray_tooltip();
                    settings_ui::refresh_update_badge();
                    info!(latest = %latest, source = source.label(), "background update available");
                    maybe_notify_cached_update(hwnd, controller);
                } else {
                    updater::sync_cached_from_check_result(&res);
                    controller.borrow().refresh_tray_tooltip();
                    settings_ui::refresh_update_badge();
                }
            }
            LRESULT(0)
        }
        WM_TIMECHANGE | WM_POWERBROADCAST => {
            if (msg == WM_TIMECHANGE || matches!(wparam.0, 7 | 18))
                && controller.borrow().config.auto_check_update
            {
                let _ = SetTimer(hwnd, TIMER_BG_UPDATE_CHECK, 60_000, None);
            }
            LRESULT(0)
        }
        settings_ui::WM_UPDATE_STATE_CHANGED => {
            controller.borrow().refresh_tray_tooltip();
            LRESULT(0)
        }
        WM_OPEN_UPDATE_SETTINGS => {
            let (current, active) = {
                let c = controller.borrow();
                (c.config.clone(), c.active_hotkeys())
            };
            let ctrl_addr = ptr as usize;
            if let Err(err) =
                settings_ui::open_settings_about(&current, active, false, move |next| {
                    let c = &*(ctrl_addr as *const RefCell<AppController>);
                    c.borrow_mut().apply_config(next)
                })
            {
                error!("failed to open settings about tab: {err}");
            }
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            match lparam.0 as u32 {
                WM_LBUTTONDBLCLK => controller.borrow_mut().start_capture(),
                WM_RBUTTONUP => {
                    let (capture_summary, active, colors, available_tag) = {
                        let c = controller.borrow();
                        (
                            c.capture_summary_label(),
                            c.active_hotkeys(),
                            c.config.recent_colors.clone(),
                            c.visible_available_update(),
                        )
                    };
                    TrayIcon::show_context_menu_with_closed_pins(
                        hwnd,
                        &capture_summary,
                        active.pin.as_deref(),
                        active.toggle_pins.as_deref(),
                        crate::pin::are_pins_hidden(),
                        &colors,
                        available_tag.as_deref(),
                        &crate::pin::closed_pin_labels(),
                    );
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            match cmd {
                CMD_CAPTURE => controller.borrow_mut().start_capture(),
                c if (CMD_DELAYED_CAPTURE_BASE
                    ..CMD_DELAYED_CAPTURE_BASE + CAPTURE_DELAY_SECONDS.len())
                    .contains(&c) =>
                {
                    let seconds = CAPTURE_DELAY_SECONDS[c - CMD_DELAYED_CAPTURE_BASE];
                    controller.borrow_mut().schedule_delayed_capture(seconds);
                }
                CMD_PIN_CLIPBOARD => {
                    if let Err(err) = crate::pin::pin_from_clipboard() {
                        error!("failed to pin clipboard: {err}");
                    }
                }
                CMD_TOGGLE_PINS => {
                    let _ = crate::pin::toggle_all_pins_visibility();
                }
                CMD_RESTORE_PIN => {
                    if let Err(err) = crate::pin::restore_last_pin() {
                        error!("failed to restore closed pin: {err}");
                    }
                }
                CMD_OPEN_IMAGE => {
                    if let Err(err) = image_editor::open_image_from_dialog(hwnd) {
                        error!("failed to open local image: {err}");
                    }
                }
                c if (CMD_RESTORE_CLOSED_PIN_BASE..CMD_RESTORE_CLOSED_PIN_BASE + 8)
                    .contains(&c) =>
                {
                    let idx = c - CMD_RESTORE_CLOSED_PIN_BASE;
                    match crate::pin::restore_closed_pin_at(idx) {
                        Ok(true) => info!(idx, "restored closed pin from archive"),
                        Ok(false) => {}
                        Err(err) => error!("failed to restore closed pin: {err}"),
                    }
                }
                CMD_UNTHRU_PINS => crate::pin::disable_all_click_through(),
                c if (CMD_RECENT_COLOR_BASE..CMD_RECENT_COLOR_BASE + 10).contains(&c) => {
                    let idx = c - CMD_RECENT_COLOR_BASE;
                    if let Some(color) = controller.borrow().config.recent_colors.get(idx).cloned()
                    {
                        if let Err(err) = write_text_to_clipboard(&color) {
                            error!("failed to copy recent color: {err}");
                        }
                    }
                }
                CMD_HISTORY => {
                    if let Err(err) = history_ui::open_history_window() {
                        error!("failed to open history window: {err}");
                    }
                }
                CMD_SETTINGS => {
                    let (current, active) = {
                        let c = controller.borrow();
                        (c.config.clone(), c.active_hotkeys())
                    };
                    let ctrl_addr = ptr as usize;
                    if let Err(err) =
                        settings_ui::open_settings_window(&current, active, move |next| {
                            let c = &*(ctrl_addr as *const RefCell<AppController>);
                            c.borrow_mut().apply_config(next)
                        })
                    {
                        error!("failed to open settings window: {err}");
                    }
                }
                CMD_UPDATE => {
                    let (current, active) = {
                        let c = controller.borrow();
                        (c.config.clone(), c.active_hotkeys())
                    };
                    let ctrl_addr = ptr as usize;
                    if let Err(err) =
                        settings_ui::open_settings_about(&current, active, false, move |next| {
                            let c = &*(ctrl_addr as *const RefCell<AppController>);
                            c.borrow_mut().apply_config(next)
                        })
                    {
                        error!("failed to open settings for update: {err}");
                    }
                }
                CMD_IGNORE_UPDATE => {
                    if let Some(info) = updater::cached_available_update() {
                        let mut c = controller.borrow_mut();
                        c.config.ignored_update_version = info.latest;
                        c.config.skipped_version = c.config.ignored_update_version.clone();
                        if let Err(err) = c.config.save_merging_record_prefs() {
                            warn!("failed to persist ignored update version: {err}");
                        }
                        updater::set_cached_available_update(None);
                        toast::close_toast();
                        c.refresh_tray_tooltip();
                        settings_ui::sync_external_update_prefs(
                            c.config.auto_check_update,
                            &c.config.ignored_update_version,
                        );
                    }
                }
                CMD_DISABLE_UPDATE_NOTIFY => {
                    let mut c = controller.borrow_mut();
                    c.config.auto_check_update = false;
                    c.config.update_check_interval = "manual".into();
                    if let Err(err) = c.config.save_merging_record_prefs() {
                        warn!("failed to persist auto_check_update=false: {err}");
                    }
                    let _ = KillTimer(hwnd, TIMER_BG_UPDATE_CHECK);
                    updater::set_cached_available_update(None);
                    toast::close_toast();
                    c.refresh_tray_tooltip();
                    settings_ui::sync_external_update_prefs(
                        false,
                        &c.config.ignored_update_version,
                    );
                }
                CMD_EXIT => {
                    crate::pin::set_shutting_down();
                    crate::pin::persist_active_pins();
                    PostQuitMessage(0)
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            crate::pin::set_shutting_down();
            crate::pin::persist_active_pins();
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn capture_image(snapshot: CapturedFrame, rect: PhysicalRect) -> Option<CapturedFrame> {
    if snapshot.bounds == rect {
        Some(snapshot)
    } else {
        snapshot.crop_global(rect)
    }
}

/// 将贴图原分辨率画面贴合到桌面快照中（尽量保持原位置并限制在虚拟桌面内），返回预选区域。
fn place_frame_onto_snapshot(snapshot: &mut CapturedFrame, pin: &CapturedFrame) -> PhysicalRect {
    let sb = snapshot.bounds;
    let w = pin.width().min(sb.width);
    let h = pin.height().min(sb.height);
    let max_x = sb.right() - w as i32;
    let max_y = sb.bottom() - h as i32;
    let gx = pin.bounds.x.clamp(sb.x, max_x);
    let gy = pin.bounds.y.clamp(sb.y, max_y);

    let dst_x0 = (gx - sb.x) as usize;
    let dst_y0 = (gy - sb.y) as usize;
    let dst_w = sb.width as usize;
    let src_w = pin.width() as usize;
    let copy_bytes = w as usize * 4;

    for y in 0..h as usize {
        let src_off = y * src_w * 4;
        let dst_off = ((dst_y0 + y) * dst_w + dst_x0) * 4;
        snapshot.bgra[dst_off..dst_off + copy_bytes]
            .copy_from_slice(&pin.bgra[src_off..src_off + copy_bytes]);
    }
    PhysicalRect::new(gx, gy, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(name: &str, bounds: PhysicalRect, is_primary: bool) -> MonitorInfo {
        MonitorInfo {
            id: 0,
            name: name.into(),
            bounds,
            dpi: 96,
            is_primary,
        }
    }

    fn snap(hwnd: isize, bounds: PhysicalRect) -> SnapWindow {
        SnapWindow {
            hwnd,
            bounds,
            elements: Vec::new(),
        }
    }

    fn origin_with_hwnd(hwnd: isize) -> CaptureOrigin {
        CaptureOrigin {
            window_hwnd: hwnd,
            ..CaptureOrigin::default()
        }
    }

    #[test]
    fn window_intent_matches_foreground_hwnd_and_falls_back_when_missing() {
        let monitors = [monitor(
            "DISPLAY1",
            PhysicalRect::new(0, 0, 1920, 1080),
            true,
        )];
        let bounds = PhysicalRect::new(0, 0, 1920, 1080);
        let cursor = PhysicalPoint::new(10, 10);
        let snaps = [
            snap(10, PhysicalRect::new(100, 100, 300, 200)),
            snap(20, PhysicalRect::new(500, 300, 400, 250)),
        ];

        assert_eq!(
            resolve_initial_selection(
                CaptureIntent::Window,
                &origin_with_hwnd(20),
                cursor,
                &monitors,
                bounds,
                &snaps,
                None
            ),
            Some(PhysicalRect::new(500, 300, 400, 250))
        );
        // 无匹配 HWND 时回退普通截图。
        assert_eq!(
            resolve_initial_selection(
                CaptureIntent::Window,
                &origin_with_hwnd(99),
                cursor,
                &monitors,
                bounds,
                &snaps,
                None
            ),
            None
        );
        // 空矩形窗口同样回退。
        let empty_snaps = [snap(20, PhysicalRect::default())];
        assert_eq!(
            resolve_initial_selection(
                CaptureIntent::Window,
                &origin_with_hwnd(20),
                cursor,
                &monitors,
                bounds,
                &empty_snaps,
                None
            ),
            None
        );
    }

    #[test]
    fn monitor_intent_uses_cursor_monitor_and_falls_back_to_primary() {
        let primary = PhysicalRect::new(0, 0, 1920, 1080);
        let secondary = PhysicalRect::new(1920, 0, 1920, 1080);
        let monitors = [
            monitor("DISPLAY1", primary, true),
            monitor("DISPLAY2", secondary, false),
        ];
        let bounds = PhysicalRect::new(0, 0, 3840, 1080);

        assert_eq!(
            resolve_initial_selection(
                CaptureIntent::Monitor,
                &CaptureOrigin::default(),
                PhysicalPoint::new(2500, 200),
                &monitors,
                bounds,
                &[],
                None
            ),
            Some(secondary)
        );
        assert_eq!(
            resolve_initial_selection(
                CaptureIntent::Monitor,
                &CaptureOrigin::default(),
                PhysicalPoint::new(300, 200),
                &monitors,
                bounds,
                &[],
                None
            ),
            Some(primary)
        );
        // 光标不在任何显示器内（例如坐标越界）时回退主显示器。
        assert_eq!(
            resolve_initial_selection(
                CaptureIntent::Monitor,
                &CaptureOrigin::default(),
                PhysicalPoint::new(5000, 5000),
                &monitors,
                bounds,
                &[],
                None
            ),
            Some(primary)
        );
    }

    #[test]
    fn fullscreen_intent_selects_whole_virtual_desktop() {
        let virtual_bounds = PhysicalRect::new(-1920, 0, 3840, 1080);
        assert_eq!(
            resolve_initial_selection(
                CaptureIntent::Fullscreen,
                &CaptureOrigin::default(),
                PhysicalPoint::new(10, 10),
                &[],
                virtual_bounds,
                &[],
                None
            ),
            Some(virtual_bounds)
        );
    }

    #[test]
    fn last_selection_intent_clips_to_snapshot_and_falls_back() {
        let bounds = PhysicalRect::new(0, 0, 1920, 1080);
        let last = PhysicalRect::new(1800, 100, 400, 300);
        assert_eq!(
            resolve_initial_selection(
                CaptureIntent::LastSelection,
                &CaptureOrigin::default(),
                PhysicalPoint::new(10, 10),
                &[],
                bounds,
                &[],
                Some(last)
            ),
            Some(PhysicalRect::new(1800, 100, 120, 300))
        );
        // 上次选区完全在桌面外或为空时回退普通截图。
        assert_eq!(
            resolve_initial_selection(
                CaptureIntent::LastSelection,
                &CaptureOrigin::default(),
                PhysicalPoint::new(10, 10),
                &[],
                bounds,
                &[],
                Some(PhysicalRect::new(3000, 3000, 100, 100))
            ),
            None
        );
        assert_eq!(
            resolve_initial_selection(
                CaptureIntent::LastSelection,
                &CaptureOrigin::default(),
                PhysicalPoint::new(10, 10),
                &[],
                bounds,
                &[],
                None
            ),
            None
        );
    }

    #[test]
    fn non_preset_intents_leave_selection_to_user_or_quick_mode() {
        let monitors = [monitor(
            "DISPLAY1",
            PhysicalRect::new(0, 0, 1920, 1080),
            true,
        )];
        let bounds = PhysicalRect::new(0, 0, 1920, 1080);
        let snaps = [snap(20, PhysicalRect::new(500, 300, 400, 250))];
        let last = PhysicalRect::new(100, 100, 200, 100);
        for intent in [
            CaptureIntent::Normal,
            CaptureIntent::QuickCopy,
            CaptureIntent::Translate,
            CaptureIntent::Ocr,
            CaptureIntent::Silent,
        ] {
            assert_eq!(
                resolve_initial_selection(
                    intent,
                    &origin_with_hwnd(20),
                    PhysicalPoint::new(600, 400),
                    &monitors,
                    bounds,
                    &snaps,
                    Some(last)
                ),
                None,
                "{intent:?} should not pre-select a region"
            );
        }
    }

    #[test]
    fn resolve_silent_plan_maps_actions_and_ignores_mismatched_posts() {
        assert_eq!(resolve_silent_plan(false, "pin", "copy_after_pin"), None);
        assert_eq!(
            resolve_silent_plan(true, "copy", "none"),
            Some(SilentPlan {
                action: SilentAction::Copy,
                post: SilentPostAction::None
            })
        );
        assert_eq!(
            resolve_silent_plan(true, "copy", "save_after_copy"),
            Some(SilentPlan {
                action: SilentAction::Copy,
                post: SilentPostAction::SaveAfterCopy
            })
        );
        assert_eq!(
            resolve_silent_plan(true, "pin", "copy_after_pin"),
            Some(SilentPlan {
                action: SilentAction::Pin,
                post: SilentPostAction::CopyAfterPin
            })
        );
        assert_eq!(
            resolve_silent_plan(true, "save", "copy_file_after_save"),
            Some(SilentPlan {
                action: SilentAction::Save,
                post: SilentPostAction::CopyFileAfterSave
            })
        );
        assert_eq!(
            resolve_silent_plan(true, "ocr", "copy_file_after_save"),
            Some(SilentPlan {
                action: SilentAction::Ocr,
                post: SilentPostAction::None
            })
        );
        // 不匹配主操作的后置动作被忽略，未知值回退 Copy/None。
        assert_eq!(
            resolve_silent_plan(true, "copy", "copy_after_pin"),
            Some(SilentPlan {
                action: SilentAction::Copy,
                post: SilentPostAction::None
            })
        );
        assert_eq!(
            resolve_silent_plan(true, "unknown", "unknown"),
            Some(SilentPlan {
                action: SilentAction::Copy,
                post: SilentPostAction::None
            })
        );
        assert_eq!(
            resolve_silent_plan(true, "save", "copy_after_pin"),
            Some(SilentPlan {
                action: SilentAction::Save,
                post: SilentPostAction::None
            })
        );
    }

    #[test]
    fn monitor_display_name_strips_win32_device_prefix() {
        assert_eq!(monitor_display_name(r"\\.\DISPLAY1"), "DISPLAY1");
        assert_eq!(monitor_display_name(r"\\.\DISPLAY2"), "DISPLAY2");
        assert_eq!(monitor_display_name("DISPLAY3"), "DISPLAY3");
        assert_eq!(monitor_display_name(""), "");
    }
}
