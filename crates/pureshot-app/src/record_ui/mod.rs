//! 区域录屏会话协调模块（MP4 H.264+AAC / GIF）。
//!
//! 分层架构：
//! - [`layout`]：工具栏与选项弹层的几何布局、提示文案与自绘渲染；
//! - [`hud_state`]：`WH_KEYBOARD_LL` / `WH_MOUSE_LL` 低级全局钩子与键鼠提示状态机；
//! - [`hud_render`]：实时透明点击穿透屏幕 HUD 浮窗与视频帧统一合成渲染器；
//! - [`worker`]：独立后台采集/编码线程（复用 GDI 缓冲、合成鼠标光标、无阻塞落盘）；
//! - `mod.rs`：会话生命周期管理、Win32 工具栏/弹层消息分发与各层协作编排。

mod confirm_exit;
mod hud_render;
mod hud_state;
mod layout;
mod worker;

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use pureshot_core::{PhysicalPoint, PhysicalRect};
use pureshot_platform::PlatformError;
use pureshot_recorder::audio::AudioLevels;
use pureshot_recorder::{
    list_audio_devices, AudioDevices, AudioSelection, AudioSource, EncodeQuality, EncodingPreset,
    RecordFormat, VideoCodec,
};
use tracing::info;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, KillTimer, RegisterClassW,
    SetTimer, SetWindowDisplayAffinity, ShowWindow, CS_HREDRAW, CS_VREDRAW, SW_HIDE,
    SW_SHOWNOACTIVATE, WDA_NONE, WM_CAPTURECHANGED, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOVE, WM_PAINT,
    WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::floating_ui::{
    apply_cursor, apply_rounded_window_region, begin_window_drag, compute_floating_bar_pos,
    compute_popover_placement, exclude_window_from_capture, mouse_point,
    supports_exclude_from_capture, track_mouse_leave, window_scale_factor, CursorKind,
    FloatingTooltip, GlobalEscGuard, HollowFrameWindow, PopoverPlacement, WM_MOUSELEAVE,
};
use crate::text::FontSet;
use crate::theme::{ACCENT, DANGER};

use self::confirm_exit::{ConfirmExitOutcome, ExitConfirmState, ExitTrigger};
use self::hud_render::{HudGlyphCache, InputHudOverlay};
use self::hud_state::{InputHudShared, LowLevelInputHook};
use self::layout::{
    audio_index_from_key, audio_popup_layout, audio_source_key, clamp_device_scroll,
    clamp_ui_gain_db, device_id_at, device_id_stale, device_popup_rows, device_popup_visible_rows,
    encoding_popup_hit_at, encoding_popup_hover_index, fps_option_indices, gain_from_slider_x,
    hide_self_button_clickable, max_size_value_at, normalize_max_size, render_audio_popup,
    render_devices_popup, render_encoding_popup, render_mouse_effects_popup, render_record_bar,
    render_record_popup, AudioSliderLayout, DeviceGroup, DevicePopupRow, EncodingChipHit,
    EncodingSetting, RecordBarLayout, RecordBarRenderView, RecordBtn, RecordPhase, RecordPopupKind,
    AUDIO_LABELS, AUDIO_POPUP_ROW_COUNT, DELAY_PRESETS, ENCODING_POPUP_ROW_COUNT, FPS_PRESETS,
    GAIN_MAX_DB, GAIN_MIN_DB, GIF_FPS_INDICES,
};
use self::worker::{RecorderWorker, WorkerParams};

pub use self::worker::{RecordFinishNotice, WM_RECORD_FINISHED};

const RECORD_BAR_CLASS: windows::core::PCWSTR = w!("PureShot.RecordBarWindow");
const RECORD_POPUP_CLASS: windows::core::PCWSTR = w!("PureShot.RecordMenuPopupWindow");

const TIMER_HUD: usize = 1;
const TIMER_TICK: usize = 2;
const TIMER_ESC_FALLBACK: usize = 3;
const TIMER_AUDIO_METER: usize = 4;
const HOTKEY_ESC_RECORD: i32 = 0x5102;
const HUD_REFRESH_MS: u32 = 16;
const AUDIO_METER_MS: u32 = 60;

static CONTROLLER_HWND: AtomicIsize = AtomicIsize::new(0);

/// 绑定主控制器窗口句柄，供后台录屏保存完成后通过 `WM_RECORD_FINISHED` 推送非阻塞通知。
pub fn set_controller_hwnd(hwnd: HWND) {
    CONTROLLER_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioSliderKind {
    System,
    Mic,
}

struct RecordSessionState {
    rect: PhysicalRect,
    frame: HollowFrameWindow,
    bar_hwnd: HWND,
    popup_hwnd: HWND,
    tooltip: FloatingTooltip,
    esc_guard: GlobalEscGuard,
    layout: RecordBarLayout,
    /// HUD / 烧录使用的原始 DPI 缩放；工具栏收窄时不影响 HUD 元素尺寸。
    hud_scale: f32,
    fonts: FontSet,
    bar_bgra: Vec<u8>,
    phase: RecordPhase,
    delay_idx: usize,
    format_idx: usize,
    fps_idx: usize,
    audio_idx: usize,
    speaker_id: String,
    microphone_id: String,
    gain_system_db: i32,
    gain_mic_db: i32,
    audio_levels: AudioLevels,
    audio_drag: Option<AudioSliderKind>,
    audio_meter_timer_on: bool,
    devices: AudioDevices,
    device_scroll: usize,
    show_input_hud: bool,
    hide_self: bool,
    hide_self_supported: bool,
    mouse_highlight: bool,
    mouse_trail: bool,
    click_effect: bool,
    video_codec: VideoCodec,
    hardware_encode: bool,
    quality: EncodeQuality,
    max_size: u32,
    encoding_preset: EncodingPreset,
    confirm_exit_enabled: bool,
    exit_confirm: ExitConfirmState,
    exit_hint_visible: bool,
    hud_shared: Arc<InputHudShared>,
    hud_glyphs: Arc<HudGlyphCache>,
    _hud_hook: LowLevelInputHook,
    hud_overlay: Option<InputHudOverlay>,
    elapsed_secs: u32,
    worker: Option<RecorderWorker>,
    hovered: Option<RecordBtn>,
    hovering_grip: bool,
    tracking_bar: bool,
    active_popup: Option<RecordPopupKind>,
    popup_placement: Option<PopoverPlacement>,
    popup_hovered: Option<usize>,
    tracking_popup: bool,
}

impl RecordSessionState {
    fn sync_hud_exclusions(&self) {
        let bar_rect = hwnd_screen_rect(self.bar_hwnd);
        let popup_rect = if self.active_popup.is_some() {
            hwnd_screen_rect(self.popup_hwnd)
        } else {
            PhysicalRect::default()
        };
        self.hud_shared.set_excluded_rects(bar_rect, popup_rect);
    }

    /// HUD 浮窗按需懒加载：键鼠提示、鼠标高亮、鼠标轨迹或点击强化任一开启时才创建。
    fn ensure_hud_overlay(&mut self) {
        if self.hud_overlay.is_none()
            && (self.show_input_hud
                || self.mouse_highlight
                || self.mouse_trail
                || self.click_effect)
        {
            self.hud_overlay = InputHudOverlay::new(self.rect, self.hud_scale);
        }
    }

    fn hud_should_be_active(&self) -> bool {
        self.show_input_hud || self.mouse_highlight || self.mouse_trail || self.click_effect
    }

    /// 音频弹层打开且处于录制/暂停阶段时，才需要轮询实时电平。
    fn audio_meter_active(&self) -> bool {
        self.active_popup == Some(RecordPopupKind::Audio)
            && self.popup_placement.is_some()
            && matches!(self.phase, RecordPhase::Recording | RecordPhase::Paused)
    }

    fn hide_hud_overlay_if_inactive(&mut self) {
        if !self.hud_should_be_active() {
            if let Some(overlay) = self.hud_overlay.as_mut() {
                overlay.hide();
            }
        }
    }

    /// 把工具栏与弹层排除出录制/截屏画面；不支持的系统不调用 0x11 亲和性。
    fn apply_capture_exclusion(&self) {
        let hide = self.hide_self && self.hide_self_supported;
        set_window_capture_exclusion(self.bar_hwnd, hide);
        set_window_capture_exclusion(self.popup_hwnd, hide);
    }

    fn apply_popup_capture_exclusion(&self) {
        set_window_capture_exclusion(self.popup_hwnd, self.hide_self && self.hide_self_supported);
    }

    fn render_view(&self) -> RecordBarRenderView {
        RecordBarRenderView {
            phase: self.phase,
            delay_idx: self.delay_idx,
            format_idx: self.format_idx,
            fps_idx: self.fps_idx,
            audio_idx: self.audio_idx,
            show_input_hud: self.show_input_hud,
            hide_self: self.hide_self,
            hide_self_supported: self.hide_self_supported,
            mouse_highlight: self.mouse_highlight,
            mouse_trail: self.mouse_trail,
            click_effect: self.click_effect,
            speaker_custom: !self.speaker_id.trim().is_empty(),
            microphone_custom: !self.microphone_id.trim().is_empty(),
            elapsed_secs: self.elapsed_secs,
            hovered: self.hovered,
            active_popup: self.active_popup,
        }
    }

    /// 是否处于有有效录制内容的阶段（倒计时/空闲不属于录制中）。
    fn has_active_recording(&self) -> bool {
        matches!(self.phase, RecordPhase::Recording | RecordPhase::Paused) && self.worker.is_some()
    }

    /// 在录屏工具栏显示误触退出二次确认提示（锚定取消按钮）。
    fn show_exit_confirm_hint(&mut self, trigger: ExitTrigger) {
        let anchor = self.layout.button_rect(RecordBtn::Cancel);
        self.tooltip
            .show_for_button(self.bar_hwnd, anchor, trigger.hint(), &[]);
        self.exit_hint_visible = true;
    }

    /// 处理一次退出/取消请求；返回 `true` 表示应立即关闭录屏会话。
    fn request_exit(&mut self, trigger: ExitTrigger, now: Instant) -> bool {
        let outcome = self.exit_confirm.request(
            self.confirm_exit_enabled,
            self.has_active_recording(),
            trigger,
            now,
        );
        match outcome {
            ConfirmExitOutcome::Proceed | ConfirmExitOutcome::Confirmed(_) => {
                self.exit_confirm.clear();
                self.exit_hint_visible = false;
                self.tooltip.hide();
                true
            }
            ConfirmExitOutcome::Armed(trigger) => {
                self.show_exit_confirm_hint(trigger);
                false
            }
        }
    }
}

fn set_window_capture_exclusion(hwnd: HWND, hide: bool) {
    if hwnd.0.is_null() {
        return;
    }
    if hide {
        let _ = exclude_window_from_capture(hwnd);
    } else if supports_exclude_from_capture() {
        // 关闭隐藏自身时恢复普通捕获，避免录制画面继续缺少工具栏。
        unsafe {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_NONE);
        }
    }
}

fn refresh_button_tooltip(state: &mut RecordSessionState, hwnd: HWND, kind: RecordBtn) {
    if let Some(trigger) = state.exit_confirm.armed_trigger(Instant::now()) {
        state.show_exit_confirm_hint(trigger);
        return;
    }
    if let Some(btn) = state.layout.buttons.iter().find(|b| b.kind == kind) {
        let (label, keys) = kind.tooltip_parts(&state.render_view());
        state.tooltip.show_for_button(hwnd, btn.rect, label, keys);
    }
}

thread_local! {
    static ACTIVE_RECORD: RefCell<Option<RecordSessionState>> = const { RefCell::new(None) };
}

/// 当前是否存在正在进行的区域录屏会话。
pub fn is_active() -> bool {
    ACTIVE_RECORD.with(|slot| slot.borrow().is_some())
}

/// 启动区域录屏悬浮框、实时键鼠提示浮窗与自绘白底圆角工具栏。
pub fn spawn_record_session(rect: PhysicalRect) -> Result<(), PlatformError> {
    close_active_record();

    let frame = HollowFrameWindow::new(rect, ACCENT)?;
    let scale = window_scale_factor(frame.hwnd());
    let layout = RecordBarLayout::compute_for_selection(scale, rect);
    let (bar_x, bar_y) =
        compute_floating_bar_pos(rect, layout.width, layout.m.bar_h, layout.m.scale);

    let hinstance = unsafe { GetModuleHandleW(None)? };
    let bar_wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(bar_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: RECORD_BAR_CLASS,
        ..Default::default()
    };
    let popup_wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(record_popup_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: RECORD_POPUP_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&bar_wc);
        RegisterClassW(&popup_wc);
    }

    let bar_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            RECORD_BAR_CLASS,
            w!("PureShot 区域录屏"),
            WS_POPUP | WS_VISIBLE,
            bar_x,
            bar_y,
            layout.width,
            layout.m.bar_h,
            None,
            None,
            hinstance,
            None,
        )?
    };
    apply_rounded_window_region(
        bar_hwnd,
        layout.width,
        layout.m.bar_h,
        layout.m.bar_radius.round() as i32,
    );

    let popup_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            RECORD_POPUP_CLASS,
            w!(""),
            WS_POPUP,
            bar_x,
            bar_y,
            1,
            1,
            None,
            None,
            hinstance,
            None,
        )?
    };

    let esc_guard = GlobalEscGuard::register(bar_hwnd, HOTKEY_ESC_RECORD);
    if !esc_guard.is_hotkey_registered() {
        unsafe {
            SetTimer(bar_hwnd, TIMER_ESC_FALLBACK, 80, None);
        }
    }

    // 恢复上次选择的容器格式、帧率、录制延迟、隐藏自身、声音来源/设备与鼠标效果。
    let saved = crate::config::AppConfig::load();
    let show_input_hud = true;
    let hide_self_supported = supports_exclude_from_capture();
    let hide_self = saved.record_hide_self;
    let mouse_highlight = saved.record_mouse_highlight;
    let mouse_trail = saved.record_mouse_trail;
    let click_effect = saved.record_click_effect;
    let audio_idx = audio_index_from_key(&saved.record_audio_source);
    let speaker_id = saved.record_speaker_id.trim().to_string();
    let microphone_id = saved.record_microphone_id.trim().to_string();
    let gain_system_db = clamp_ui_gain_db(saved.record_audio_gain_system);
    let gain_mic_db = clamp_ui_gain_db(saved.record_audio_gain_mic);
    let video_codec = VideoCodec::from_key(&saved.record_codec);
    let hardware_encode = saved.record_hardware_encode;
    let quality = EncodeQuality::from_key(&saved.record_quality);
    let max_size = normalize_max_size(saved.record_max_size);
    let encoding_preset = EncodingPreset::from_key(&saved.record_encoding_preset);
    let confirm_exit_enabled = saved.confirm_exit_shortcut;

    let hud_shared = InputHudShared::new(rect, show_input_hud);
    hud_shared.set_mouse_highlight(mouse_highlight);
    hud_shared.set_mouse_trail(mouse_trail);
    hud_shared.set_click_effect(click_effect);
    let hud_glyphs = HudGlyphCache::new();
    let hud_hook = LowLevelInputHook::install(&hud_shared);

    let tooltip = FloatingTooltip::new(layout.m.scale)?;
    let bar_bgra = vec![0u8; (layout.width as usize) * (layout.m.bar_h as usize) * 4];
    let fonts = FontSet::new(layout.m.scale);

    let saved_format_idx = usize::from(saved.record_format == "gif");
    let saved_fps_idx = FPS_PRESETS
        .iter()
        .position(|&f| f == saved.record_fps)
        .unwrap_or(2);
    // GIF 只支持 15/30FPS，旧配置里的 24/60 归一到 15。
    let saved_fps_idx = if RecordFormat::ALL[saved_format_idx] == RecordFormat::Gif
        && !GIF_FPS_INDICES.contains(&saved_fps_idx)
    {
        0
    } else {
        saved_fps_idx
    };
    let saved_delay_idx = DELAY_PRESETS
        .iter()
        .position(|&d| d == saved.record_delay)
        .unwrap_or(3);

    let mut state = RecordSessionState {
        rect,
        frame,
        bar_hwnd,
        popup_hwnd,
        tooltip,
        esc_guard,
        layout,
        hud_scale: scale,
        fonts,
        bar_bgra,
        phase: RecordPhase::Idle,
        delay_idx: saved_delay_idx,
        format_idx: saved_format_idx,
        fps_idx: saved_fps_idx,
        audio_idx,
        speaker_id,
        microphone_id,
        gain_system_db,
        gain_mic_db,
        audio_levels: AudioLevels::default(),
        audio_drag: None,
        audio_meter_timer_on: false,
        devices: AudioDevices::default(),
        device_scroll: 0,
        show_input_hud,
        hide_self,
        hide_self_supported,
        mouse_highlight,
        mouse_trail,
        click_effect,
        video_codec,
        hardware_encode,
        quality,
        max_size,
        encoding_preset,
        confirm_exit_enabled,
        exit_confirm: ExitConfirmState::default(),
        exit_hint_visible: false,
        hud_shared,
        hud_glyphs,
        _hud_hook: hud_hook,
        hud_overlay: None,
        elapsed_secs: 0,
        worker: None,
        hovered: None,
        hovering_grip: false,
        tracking_bar: false,
        active_popup: None,
        popup_placement: None,
        popup_hovered: None,
        tracking_popup: false,
    };
    state.apply_capture_exclusion();
    state.ensure_hud_overlay();
    state.sync_hud_exclusions();

    ACTIVE_RECORD.with(|slot| *slot.borrow_mut() = Some(state));

    unsafe {
        SetTimer(bar_hwnd, TIMER_HUD, HUD_REFRESH_MS, None);
        let _ = InvalidateRect(bar_hwnd, None, false);
    }

    info!(
        width = rect.width,
        height = rect.height,
        "opened screen recorder overlay"
    );
    Ok(())
}

/// 录制区域中心（屏幕物理像素），倒计时浮窗的锚点。
fn record_rect_center(state: &RecordSessionState) -> PhysicalPoint {
    PhysicalPoint::new(
        state.rect.x + state.rect.width as i32 / 2,
        state.rect.y + state.rect.height as i32 / 2,
    )
}

/// 把当前选择的格式、帧率、录制延迟、隐藏自身、声音来源/设备、鼠标效果与编码设置写回配置。
fn save_record_prefs(state: &RecordSessionState) {
    let format = if RecordFormat::ALL[state.format_idx] == RecordFormat::Gif {
        "gif"
    } else {
        "mp4"
    };
    let fps = FPS_PRESETS[state.fps_idx];
    let delay = DELAY_PRESETS[state.delay_idx];
    let audio_source = audio_source_key(AudioSource::ALL[state.audio_idx]);
    let codec_key = state.video_codec.key();
    let quality_key = state.quality.key();
    let preset_key = state.encoding_preset.key();
    let mut cfg = crate::config::AppConfig::load();
    if cfg.record_format != format
        || cfg.record_fps != fps
        || cfg.record_delay != delay
        || cfg.record_hide_self != state.hide_self
        || cfg.record_mouse_highlight != state.mouse_highlight
        || cfg.record_audio_source != audio_source
        || cfg.record_speaker_id != state.speaker_id
        || cfg.record_microphone_id != state.microphone_id
        || cfg.record_audio_gain_system != state.gain_system_db
        || cfg.record_audio_gain_mic != state.gain_mic_db
        || cfg.record_mouse_trail != state.mouse_trail
        || cfg.record_click_effect != state.click_effect
        || cfg.record_codec != codec_key
        || cfg.record_hardware_encode != state.hardware_encode
        || cfg.record_quality != quality_key
        || cfg.record_max_size != state.max_size
        || cfg.record_encoding_preset != preset_key
    {
        cfg.record_format = format.to_string();
        cfg.record_fps = fps;
        cfg.record_delay = delay;
        cfg.record_hide_self = state.hide_self;
        cfg.record_mouse_highlight = state.mouse_highlight;
        cfg.record_audio_source = audio_source.to_string();
        cfg.record_speaker_id.clone_from(&state.speaker_id);
        cfg.record_microphone_id.clone_from(&state.microphone_id);
        cfg.record_audio_gain_system = state.gain_system_db;
        cfg.record_audio_gain_mic = state.gain_mic_db;
        cfg.record_mouse_trail = state.mouse_trail;
        cfg.record_click_effect = state.click_effect;
        cfg.record_codec = codec_key.to_string();
        cfg.record_hardware_encode = state.hardware_encode;
        cfg.record_quality = quality_key.to_string();
        cfg.record_max_size = state.max_size;
        cfg.record_encoding_preset = preset_key.to_string();
        let _ = cfg.save();
    }
}

/// 空设备 ID 表示跟随系统默认，交给采集层回落。
fn configured_device_id(id: &str) -> Option<String> {
    let trimmed = id.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn close_active_record() {
    crate::countdown::hide();
    let old = ACTIVE_RECORD.with(|slot| slot.borrow_mut().take());
    if let Some(state) = old {
        unsafe {
            let _ = KillTimer(state.bar_hwnd, TIMER_HUD);
            let _ = KillTimer(state.bar_hwnd, TIMER_TICK);
            let _ = KillTimer(state.bar_hwnd, TIMER_ESC_FALLBACK);
            let _ = KillTimer(state.bar_hwnd, TIMER_AUDIO_METER);
            let _ = DestroyWindow(state.popup_hwnd);
            let _ = DestroyWindow(state.bar_hwnd);
        }
        drop(state);
        crate::memory::reclaim_after_transient_close();
    }
}

/// 处理一次 Esc / 取消触发的退出请求：录制中开启二次确认时先提示等待，窗口内再次触发才关闭。
fn trigger_record_exit(trigger: ExitTrigger) {
    let should_close = ACTIVE_RECORD.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(state) = guard.as_mut() else {
            return false;
        };
        state.request_exit(trigger, Instant::now())
    });
    if should_close {
        close_active_record();
    }
}

fn hwnd_screen_rect(hwnd: HWND) -> PhysicalRect {
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
        PhysicalRect::from_ltrb(rc.left, rc.top, rc.right, rc.bottom)
    } else {
        PhysicalRect::default()
    }
}

fn render_active_popup(state: &RecordSessionState) {
    let (Some(kind), Some(placement)) = (state.active_popup, state.popup_placement.as_ref()) else {
        return;
    };
    let scale = state.layout.m.scale;
    match kind {
        RecordPopupKind::Devices => render_devices_popup(
            state.popup_hwnd,
            placement,
            &state.devices,
            &state.speaker_id,
            &state.microphone_id,
            state.device_scroll,
            state.popup_hovered,
            &state.fonts,
            scale,
        ),
        RecordPopupKind::MouseEffects => render_mouse_effects_popup(
            state.popup_hwnd,
            placement,
            state.mouse_highlight,
            state.mouse_trail,
            state.click_effect,
            state.popup_hovered,
            &state.fonts,
            scale,
        ),
        RecordPopupKind::Encoding => render_encoding_popup(
            state.popup_hwnd,
            placement,
            state.video_codec,
            state.quality,
            state.max_size,
            state.hardware_encode,
            state.encoding_preset,
            state.popup_hovered,
            &state.fonts,
            scale,
        ),
        RecordPopupKind::Audio => render_audio_popup(
            state.popup_hwnd,
            placement,
            state.audio_idx,
            state.gain_system_db,
            state.gain_mic_db,
            state.audio_levels,
            state.phase == RecordPhase::Idle,
            state.popup_hovered,
            &state.fonts,
            scale,
        ),
        RecordPopupKind::Delay | RecordPopupKind::Format | RecordPopupKind::Fps => {
            let fmt = RecordFormat::ALL[state.format_idx];
            let selected = match kind {
                RecordPopupKind::Delay => state.delay_idx,
                RecordPopupKind::Format => state.format_idx,
                RecordPopupKind::Fps => fps_option_indices(fmt)
                    .iter()
                    .position(|&i| i == state.fps_idx)
                    .unwrap_or(0),
                _ => 0,
            };
            render_record_popup(
                state.popup_hwnd,
                kind,
                placement,
                fmt,
                selected,
                state.popup_hovered,
                &state.fonts,
                scale,
            );
        }
    }
}

/// 弹层行数：设备弹层受运行时设备数量与最大可见行数约束，音频弹层使用自定义复合区，
/// 其余弹层使用固定选项数。
fn popup_row_count(state: &RecordSessionState, kind: RecordPopupKind) -> usize {
    match kind {
        RecordPopupKind::Devices => {
            let total = device_popup_rows(&state.devices).len();
            device_popup_visible_rows(total)
        }
        RecordPopupKind::MouseEffects => layout::MOUSE_EFFECT_LABELS.len(),
        RecordPopupKind::Encoding => ENCODING_POPUP_ROW_COUNT,
        RecordPopupKind::Audio => AUDIO_POPUP_ROW_COUNT,
        _ => kind.items_for(RecordFormat::ALL[state.format_idx]).len(),
    }
}

fn update_active_popup_placement(state: &mut RecordSessionState) -> bool {
    let Some(kind) = state.active_popup else {
        state.popup_placement = None;
        return false;
    };
    let scale = state.layout.m.scale;
    let card_w = (kind.card_width_base() * scale).round() as i32;
    let anchor = state.layout.button_rect(kind.trigger_button());
    let rows = popup_row_count(state, kind);
    state.popup_placement = compute_popover_placement(state.bar_hwnd, anchor, card_w, rows, scale);
    state.popup_placement.is_some()
}

/// 配置中保存的设备已被拔出时回到「跟随系统默认」；枚举结果为空（无设备或枚举失败）时保留原配置。
fn normalize_device_ids(state: &mut RecordSessionState) {
    let mut cleared = false;
    if device_id_stale(&state.devices.speakers, &state.speaker_id) {
        state.speaker_id.clear();
        cleared = true;
    }
    if device_id_stale(&state.devices.microphones, &state.microphone_id) {
        state.microphone_id.clear();
        cleared = true;
    }
    if cleared {
        save_record_prefs(state);
    }
}

fn set_active_popup(state: &mut RecordSessionState, next: Option<RecordPopupKind>) {
    if state.active_popup == next {
        return;
    }
    state.active_popup = next;
    state.popup_hovered = None;
    state.audio_drag = None;
    if next == Some(RecordPopupKind::Devices) {
        // 设备可能热插拔：每次打开都重新枚举，并把滚动位置归零。
        state.devices = list_audio_devices();
        state.device_scroll = 0;
        normalize_device_ids(state);
    }
    if next.is_some() {
        state.tooltip.hide();
        state.exit_hint_visible = false;
        if update_active_popup_placement(state) {
            if next == Some(RecordPopupKind::Audio) && state.audio_meter_active() {
                refresh_audio_levels(state);
            }
            render_active_popup(state);
            // 弹层每次重开都重新应用排除，避免新建/复用时遗漏隐藏自身。
            state.apply_popup_capture_exclusion();
            unsafe {
                let _ = ShowWindow(state.popup_hwnd, SW_SHOWNOACTIVATE);
            }
        }
    } else {
        state.popup_placement = None;
        unsafe {
            let _ = ShowWindow(state.popup_hwnd, SW_HIDE);
        }
    }
    state.sync_hud_exclusions();
    sync_audio_meter_timer(state);
    unsafe {
        let _ = InvalidateRect(state.bar_hwnd, None, false);
    }
}

fn begin_recording_now(state: &mut RecordSessionState) {
    set_active_popup(state, None);
    state.exit_confirm.clear();
    state.exit_hint_visible = false;
    state.tooltip.hide();
    state.hud_shared.reset();
    state.ensure_hud_overlay();
    if let Some(overlay) = state.hud_overlay.as_mut() {
        overlay.hide();
    }

    let burn_hud = state
        .hud_overlay
        .as_ref()
        .is_none_or(InputHudOverlay::should_burn_into_frames);
    let worker = RecorderWorker::spawn(WorkerParams {
        rect: state.rect,
        fps: FPS_PRESETS[state.fps_idx],
        delay_secs: DELAY_PRESETS[state.delay_idx],
        format: RecordFormat::ALL[state.format_idx],
        audio: AudioSelection {
            source: AudioSource::ALL[state.audio_idx],
            speaker_id: configured_device_id(&state.speaker_id),
            microphone_id: configured_device_id(&state.microphone_id),
            system_gain_db: state.gain_system_db as f32,
            mic_gain_db: state.gain_mic_db as f32,
        },
        scale: state.hud_scale,
        burn_hud,
        hud: Arc::clone(&state.hud_shared),
        glyphs: Arc::clone(&state.hud_glyphs),
        controller_hwnd: CONTROLLER_HWND.load(Ordering::Relaxed),
    });

    state.worker = Some(worker);
    state.phase = RecordPhase::Recording;
    state.elapsed_secs = 0;
    state.frame.set_color(DANGER);
    sync_audio_meter_timer(state);
    unsafe {
        SetTimer(state.bar_hwnd, TIMER_TICK, 1000, None);
        let _ = InvalidateRect(state.bar_hwnd, None, false);
    }
}

unsafe extern "system" fn record_popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if let Some(kind) = state.audio_drag {
                        if state.active_popup == Some(RecordPopupKind::Audio) {
                            if apply_audio_slider(state, kind, pt.x) {
                                render_active_popup(state);
                            }
                            return;
                        }
                        state.audio_drag = None;
                    }
                    if !state.tracking_popup {
                        track_mouse_leave(hwnd);
                        state.tracking_popup = true;
                    }
                    let next = if state.active_popup == Some(RecordPopupKind::Encoding) {
                        let scale = state.layout.m.scale;
                        state
                            .popup_placement
                            .as_ref()
                            .and_then(|p| encoding_popup_hover_index(p, scale, pt))
                    } else {
                        state
                            .popup_placement
                            .as_ref()
                            .and_then(|p| p.hit_item(pt))
                            .filter(|&index| popup_row_selectable(state, index))
                    };
                    if next != state.popup_hovered {
                        state.popup_hovered = next;
                        render_active_popup(state);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tracking_popup = false;
                    if state.popup_hovered.take().is_some() {
                        render_active_popup(state);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if state.active_popup != Some(RecordPopupKind::Devices) || delta == 0 {
                        return;
                    }
                    let total = device_popup_rows(&state.devices).len();
                    let visible = device_popup_visible_rows(total);
                    let max_scroll = total.saturating_sub(visible);
                    let next = if delta > 0 {
                        state.device_scroll.saturating_sub(1)
                    } else {
                        (state.device_scroll + 1).min(max_scroll)
                    };
                    if next != state.device_scroll {
                        state.device_scroll = next;
                        state.popup_hovered = None;
                        render_active_popup(state);
                    }
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let over = ACTIVE_RECORD.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|s| s.popup_hovered.is_some())
            });
            if apply_cursor(if over {
                CursorKind::Hand
            } else {
                CursorKind::Arrow
            }) {
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let pt = mouse_point(lparam);
            let mut capture_audio = false;
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if state.active_popup == Some(RecordPopupKind::Audio) {
                        capture_audio = handle_audio_popup_click(state, pt);
                        render_active_popup(state);
                        unsafe {
                            let _ = InvalidateRect(state.bar_hwnd, None, false);
                        }
                        return;
                    }
                    if state.active_popup == Some(RecordPopupKind::Encoding) {
                        let scale = state.layout.m.scale;
                        let hit = state
                            .popup_placement
                            .as_ref()
                            .and_then(|p| encoding_popup_hit_at(p, scale, pt));
                        if let Some(hit) = hit {
                            apply_encoding_popup_choice(state, hit);
                            save_record_prefs(state);
                            render_active_popup(state);
                            unsafe {
                                let _ = InvalidateRect(state.bar_hwnd, None, false);
                            }
                        }
                        return;
                    }
                    let hit = state.popup_placement.as_ref().and_then(|p| p.hit_item(pt));
                    if let (Some(kind), Some(idx)) = (state.active_popup, hit) {
                        let keep_open = match kind {
                            RecordPopupKind::Delay => {
                                state.delay_idx = idx;
                                false
                            }
                            RecordPopupKind::Format => {
                                state.format_idx = idx;
                                if RecordFormat::ALL[idx] == RecordFormat::Gif
                                    && !GIF_FPS_INDICES.contains(&state.fps_idx)
                                {
                                    state.fps_idx = 0; // GIF 仅支持 15/30FPS，24/60 回落 15
                                }
                                false
                            }
                            RecordPopupKind::Fps => {
                                let fmt = RecordFormat::ALL[state.format_idx];
                                if let Some(&fps_idx) = fps_option_indices(fmt).get(idx) {
                                    state.fps_idx = fps_idx;
                                }
                                false
                            }
                            RecordPopupKind::Audio => true,
                            RecordPopupKind::Devices => {
                                handle_devices_popup_click(state, idx);
                                true
                            }
                            RecordPopupKind::MouseEffects => {
                                handle_mouse_effects_popup_click(state, idx);
                                true
                            }
                            RecordPopupKind::Encoding => true,
                        };
                        if matches!(
                            kind,
                            RecordPopupKind::Delay | RecordPopupKind::Format | RecordPopupKind::Fps
                        ) {
                            save_record_prefs(state);
                        }
                        if keep_open {
                            render_active_popup(state);
                            unsafe {
                                let _ = InvalidateRect(state.bar_hwnd, None, false);
                            }
                        } else {
                            set_active_popup(state, None);
                        }
                    }
                }
            });
            if capture_audio {
                let _ = unsafe { SetCapture(hwnd) };
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let had_drag = ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.audio_drag.take().is_some()
                } else {
                    false
                }
            });
            if had_drag {
                let _ = unsafe { ReleaseCapture() };
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.audio_drag = None;
                }
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 设备弹层的分组标题不可悬停/点选；音频弹层仅 Idle 阶段的前 4 个来源行可悬停点选，
/// 增益滑块在 Idle 阶段通过自定义拖拽处理。
fn popup_row_selectable(state: &RecordSessionState, visible_index: usize) -> bool {
    match state.active_popup {
        Some(RecordPopupKind::Devices) => {
            let rows = device_popup_rows(&state.devices);
            let visible = device_popup_visible_rows(rows.len());
            let scroll = clamp_device_scroll(rows.len(), visible, state.device_scroll);
            rows.get(scroll + visible_index)
                .is_some_and(|row| matches!(row, DevicePopupRow::Option(..)))
        }
        Some(RecordPopupKind::Audio) => {
            state.phase == RecordPhase::Idle && visible_index < AUDIO_LABELS.len()
        }
        _ => true,
    }
}

/// 音频弹层的滑块命中区：轨道水平范围适当外扩，垂直覆盖整行方便点按。
fn audio_slider_hit(slider: &AudioSliderLayout, pt: PhysicalPoint, scale: f32) -> bool {
    let pad = (4.0 * scale).round() as i32;
    let hit = PhysicalRect::new(
        slider.track.x - pad,
        slider.row.y,
        slider.track.width + (pad * 2) as u32,
        slider.row.height,
    );
    hit.contains(pt)
}

/// 按滑块轨道上的 x 坐标更新对应声源增益；值未变化时不写配置、不重绘。
fn apply_audio_slider(state: &mut RecordSessionState, kind: AudioSliderKind, x: i32) -> bool {
    if state.phase != RecordPhase::Idle || state.active_popup != Some(RecordPopupKind::Audio) {
        return false;
    }
    let scale = state.layout.m.scale;
    let db = {
        let Some(placement) = state.popup_placement.as_ref() else {
            return false;
        };
        let layout = audio_popup_layout(placement, scale);
        let track = match kind {
            AudioSliderKind::System => layout.system_slider.track,
            AudioSliderKind::Mic => layout.mic_slider.track,
        };
        gain_from_slider_x(track, x, GAIN_MIN_DB, GAIN_MAX_DB)
    };
    let changed = match kind {
        AudioSliderKind::System => {
            if state.gain_system_db == db {
                false
            } else {
                state.gain_system_db = db;
                true
            }
        }
        AudioSliderKind::Mic => {
            if state.gain_mic_db == db {
                false
            } else {
                state.gain_mic_db = db;
                true
            }
        }
    };
    if changed {
        save_record_prefs(state);
    }
    changed
}

/// 处理音频弹层点击：Idle 阶段可切换来源行或按下滑块开始拖拽；返回是否开始拖拽。
fn handle_audio_popup_click(state: &mut RecordSessionState, pt: PhysicalPoint) -> bool {
    if state.phase != RecordPhase::Idle {
        return false;
    }
    let scale = state.layout.m.scale;
    let Some(placement) = state.popup_placement.as_ref() else {
        return false;
    };
    let layout = audio_popup_layout(placement, scale);
    if let Some(index) = layout.source_rows.iter().position(|rect| rect.contains(pt)) {
        if state.audio_idx != index {
            state.audio_idx = index;
            save_record_prefs(state);
        }
        return false;
    }
    if audio_slider_hit(&layout.system_slider, pt, scale) {
        state.audio_drag = Some(AudioSliderKind::System);
        let _ = apply_audio_slider(state, AudioSliderKind::System, pt.x);
        return true;
    }
    if audio_slider_hit(&layout.mic_slider, pt, scale) {
        state.audio_drag = Some(AudioSliderKind::Mic);
        let _ = apply_audio_slider(state, AudioSliderKind::Mic, pt.x);
        return true;
    }
    false
}

fn refresh_audio_levels(state: &mut RecordSessionState) -> bool {
    let next = state
        .worker
        .as_ref()
        .map(RecorderWorker::levels)
        .unwrap_or_default();
    if next == state.audio_levels {
        return false;
    }
    state.audio_levels = next;
    true
}

/// 仅在音频弹层打开且录制/暂停时运行电平轮询定时器；其余时候清零电平。
fn sync_audio_meter_timer(state: &mut RecordSessionState) {
    if state.audio_meter_active() {
        if !state.audio_meter_timer_on {
            let id = unsafe { SetTimer(state.bar_hwnd, TIMER_AUDIO_METER, AUDIO_METER_MS, None) };
            state.audio_meter_timer_on = id != 0;
        }
    } else {
        if state.audio_meter_timer_on {
            unsafe {
                let _ = KillTimer(state.bar_hwnd, TIMER_AUDIO_METER);
            }
            state.audio_meter_timer_on = false;
        }
        state.audio_levels = AudioLevels::default();
    }
}

fn handle_devices_popup_click(state: &mut RecordSessionState, visible_index: usize) {
    let rows = device_popup_rows(&state.devices);
    let visible = device_popup_visible_rows(rows.len());
    let scroll = clamp_device_scroll(rows.len(), visible, state.device_scroll);
    let Some(&row) = rows.get(scroll + visible_index) else {
        return;
    };
    let DevicePopupRow::Option(group, option) = row else {
        return;
    };
    let id = match group {
        DeviceGroup::Speakers => device_id_at(&state.devices.speakers, option),
        DeviceGroup::Microphones => device_id_at(&state.devices.microphones, option),
    };
    match group {
        DeviceGroup::Speakers => state.speaker_id = id,
        DeviceGroup::Microphones => state.microphone_id = id,
    }
    save_record_prefs(state);
}

fn handle_mouse_effects_popup_click(state: &mut RecordSessionState, index: usize) {
    match index {
        0 => set_mouse_highlight(state, !state.mouse_highlight),
        1 => {
            state.mouse_trail = !state.mouse_trail;
            state.hud_shared.set_mouse_trail(state.mouse_trail);
            if state.mouse_trail {
                state.ensure_hud_overlay();
            } else {
                state.hide_hud_overlay_if_inactive();
            }
        }
        2 => {
            state.click_effect = !state.click_effect;
            state.hud_shared.set_click_effect(state.click_effect);
        }
        _ => return,
    }
    save_record_prefs(state);
}

/// 应用编码弹层的一次分段选择（调用方负责保存配置并重绘）。
fn apply_encoding_popup_choice(state: &mut RecordSessionState, hit: EncodingChipHit) {
    match hit.setting {
        EncodingSetting::Codec => {
            state.video_codec = VideoCodec::ALL[hit.option.min(VideoCodec::ALL.len() - 1)];
        }
        EncodingSetting::Quality => {
            state.quality = EncodeQuality::ALL[hit.option.min(EncodeQuality::ALL.len() - 1)];
        }
        EncodingSetting::MaxSize => {
            state.max_size = max_size_value_at(hit.option);
        }
        EncodingSetting::Hardware => {
            state.hardware_encode = hit.option == 0;
        }
        EncodingSetting::Preset => {
            state.encoding_preset =
                EncodingPreset::ALL[hit.option.min(EncodingPreset::ALL.len() - 1)];
        }
    }
}

fn set_mouse_highlight(state: &mut RecordSessionState, enabled: bool) {
    state.mouse_highlight = enabled;
    state.hud_shared.set_mouse_highlight(enabled);
    if enabled {
        state.ensure_hud_overlay();
    } else {
        state.hide_hud_overlay_if_inactive();
    }
}

fn toggle_mouse_effects_popup() {
    ACTIVE_RECORD.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            let next = if state.active_popup == Some(RecordPopupKind::MouseEffects) {
                None
            } else {
                Some(RecordPopupKind::MouseEffects)
            };
            set_active_popup(state, next);
        }
    });
}

/// 音频弹层在 MP4 下任意阶段都可打开（录屏中用于查看实时电平），GIF 无音频不响应。
fn toggle_audio_popup() {
    ACTIVE_RECORD.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            if RecordFormat::ALL[state.format_idx] != RecordFormat::Mp4 {
                return;
            }
            let next = if state.active_popup == Some(RecordPopupKind::Audio) {
                None
            } else {
                Some(RecordPopupKind::Audio)
            };
            set_active_popup(state, next);
        }
    });
}

unsafe extern "system" fn bar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    let view = state.render_view();
                    render_record_bar(&state.layout, &view, &mut state.bar_bgra, &state.fonts, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOVE => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tooltip.hide();
                    state.exit_hint_visible = false;
                    if state.active_popup.is_some() && update_active_popup_placement(state) {
                        render_active_popup(state);
                    }
                    if let Some(trigger) = state.exit_confirm.armed_trigger(Instant::now()) {
                        state.show_exit_confirm_hint(trigger);
                    }
                    state.sync_hud_exclusions();
                }
            });
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 == HOTKEY_ESC_RECORD as usize => {
            trigger_record_exit(ExitTrigger::Esc);
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            trigger_record_exit(ExitTrigger::Esc);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if !state.tracking_bar {
                        track_mouse_leave(hwnd);
                        state.tracking_bar = true;
                    }
                    let hit = state.layout.hit_button(pt);
                    let next = hit.map(|b| b.kind);
                    state.hovering_grip = state.layout.grip_rect.contains(pt);
                    if next != state.hovered {
                        state.hovered = next;
                        if let Some(trigger) = state.exit_confirm.armed_trigger(Instant::now()) {
                            // 二次确认窗口内保持提示，避免被普通按钮提示覆盖。
                            state.show_exit_confirm_hint(trigger);
                        } else if let Some(btn) = hit {
                            let popup_matches = state
                                .active_popup
                                .is_some_and(|k| k.trigger_button() == btn.kind);
                            if popup_matches {
                                state.tooltip.hide();
                            } else {
                                let (label, keys) = btn.kind.tooltip_parts(&state.render_view());
                                state.tooltip.show_for_button(hwnd, btn.rect, label, keys);
                            }
                            state.exit_hint_visible = false;
                        } else {
                            state.tooltip.hide();
                            state.exit_hint_visible = false;
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tracking_bar = false;
                    state.hovering_grip = false;
                    if let Some(trigger) = state.exit_confirm.armed_trigger(Instant::now()) {
                        state.show_exit_confirm_hint(trigger);
                    } else {
                        state.tooltip.hide();
                        state.exit_hint_visible = false;
                    }
                    if state.hovered.take().is_some() {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let kind = ACTIVE_RECORD.with(|slot| {
                slot.borrow().as_ref().map(|s| {
                    let view = s.render_view();
                    let clickable = match s.hovered {
                        Some(RecordBtn::TimerDelay | RecordBtn::Format | RecordBtn::Fps) => {
                            s.phase == RecordPhase::Idle
                        }
                        Some(RecordBtn::Encoding) => {
                            s.phase == RecordPhase::Idle
                                && RecordFormat::ALL[s.format_idx] == RecordFormat::Mp4
                        }
                        Some(RecordBtn::Audio) => {
                            RecordFormat::ALL[s.format_idx] == RecordFormat::Mp4
                        }
                        Some(RecordBtn::Devices) => {
                            s.phase == RecordPhase::Idle
                                && RecordFormat::ALL[s.format_idx] == RecordFormat::Mp4
                        }
                        Some(RecordBtn::HideSelf) => hide_self_button_clickable(&view),
                        Some(RecordBtn::KeyMouseHud | RecordBtn::MouseEffects) => true,
                        Some(RecordBtn::PauseToggle) => {
                            matches!(s.phase, RecordPhase::Recording | RecordPhase::Paused)
                        }
                        Some(RecordBtn::RecordToggle | RecordBtn::Cancel) => true,
                        None => false,
                    };
                    if clickable {
                        CursorKind::Hand
                    } else if s.hovering_grip {
                        CursorKind::Move
                    } else {
                        CursorKind::Arrow
                    }
                })
            });
            if let Some(k) = kind {
                if apply_cursor(k) {
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            handle_bar_click(hwnd, mouse_point(lparam));
            LRESULT(0)
        }
        WM_TIMER => {
            handle_bar_timer(wparam.0);
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn handle_bar_click(hwnd: HWND, pt: pureshot_core::PhysicalPoint) {
    let clicked = ACTIVE_RECORD.with(|slot| {
        let state = slot.borrow();
        let s = state.as_ref()?;
        if s.layout.grip_rect.contains(pt) {
            return Some(Err(()));
        }
        s.layout.hit_button(pt).map(|b| Ok(b.kind))
    });

    match clicked {
        Some(Err(())) => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tooltip.hide();
                    set_active_popup(state, None);
                }
            });
            begin_window_drag(hwnd);
        }
        Some(Ok(RecordBtn::TimerDelay)) => toggle_popup(RecordPopupKind::Delay, true),
        Some(Ok(RecordBtn::Format)) => toggle_popup(RecordPopupKind::Format, true),
        Some(Ok(RecordBtn::Fps)) => toggle_popup(RecordPopupKind::Fps, true),
        Some(Ok(RecordBtn::Encoding)) => toggle_popup(RecordPopupKind::Encoding, false),
        Some(Ok(RecordBtn::Audio)) => toggle_audio_popup(),
        Some(Ok(RecordBtn::Devices)) => toggle_popup(RecordPopupKind::Devices, false),
        Some(Ok(RecordBtn::MouseEffects)) => toggle_mouse_effects_popup(),
        Some(Ok(RecordBtn::HideSelf)) => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if !hide_self_button_clickable(&state.render_view()) {
                        return;
                    }
                    state.hide_self = !state.hide_self;
                    state.apply_capture_exclusion();
                    save_record_prefs(state);
                    refresh_button_tooltip(state, hwnd, RecordBtn::HideSelf);
                    unsafe {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
        }
        Some(Ok(RecordBtn::KeyMouseHud)) => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.show_input_hud = !state.show_input_hud;
                    state.hud_shared.set_enabled(state.show_input_hud);
                    if state.show_input_hud {
                        state.ensure_hud_overlay();
                    } else {
                        state.hide_hud_overlay_if_inactive();
                    }
                    refresh_button_tooltip(state, hwnd, RecordBtn::KeyMouseHud);
                    unsafe {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
        }
        Some(Ok(RecordBtn::RecordToggle)) => {
            let mut stopping_worker: Option<RecorderWorker> = None;
            let mut pending_countdown: Option<(u32, PhysicalPoint)> = None;
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    set_active_popup(state, None);
                    match state.phase {
                        RecordPhase::Idle => {
                            save_record_prefs(state);
                            let delay = DELAY_PRESETS[state.delay_idx];
                            if delay == 0 {
                                begin_recording_now(state);
                            } else {
                                state.phase = RecordPhase::Countdown(delay);
                                // 窗口创建放到 RefCell 借用之外，避免同步消息重入状态。
                                pending_countdown = Some((delay, record_rect_center(state)));
                                unsafe {
                                    SetTimer(state.bar_hwnd, TIMER_TICK, 1000, None);
                                    let _ = InvalidateRect(state.bar_hwnd, None, false);
                                }
                            }
                        }
                        RecordPhase::Countdown(_) => {
                            unsafe {
                                let _ = KillTimer(state.bar_hwnd, TIMER_TICK);
                            }
                            state.phase = RecordPhase::Idle;
                            unsafe {
                                let _ = InvalidateRect(state.bar_hwnd, None, false);
                            }
                        }
                        RecordPhase::Recording | RecordPhase::Paused => {
                            stopping_worker = state.worker.take();
                        }
                    }
                }
            });
            if let Some((remaining, center)) = pending_countdown {
                crate::countdown::show(remaining, center);
            }
            if let Some(worker) = stopping_worker {
                // 立刻关闭录屏框与工具栏，后台线程无阻塞封装落盘并通过 WM_RECORD_FINISHED 弹完成卡片。
                close_active_record();
                crate::toast::show_message_ms(
                    "正在保存…".into(),
                    crate::toast::ToastTone::Info,
                    15_000,
                );
                worker.stop_and_save();
            }
        }
        Some(Ok(RecordBtn::PauseToggle)) => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    match state.phase {
                        RecordPhase::Recording => {
                            state.phase = RecordPhase::Paused;
                            if let Some(w) = &state.worker {
                                w.set_paused(true);
                            }
                            state.frame.set_color(ACCENT);
                            sync_audio_meter_timer(state);
                            unsafe {
                                let _ = InvalidateRect(state.bar_hwnd, None, false);
                            }
                        }
                        RecordPhase::Paused => {
                            state.phase = RecordPhase::Recording;
                            if let Some(w) = &state.worker {
                                w.set_paused(false);
                            }
                            state.frame.set_color(DANGER);
                            sync_audio_meter_timer(state);
                            unsafe {
                                let _ = InvalidateRect(state.bar_hwnd, None, false);
                            }
                        }
                        _ => {}
                    }
                }
            });
        }
        Some(Ok(RecordBtn::Cancel)) => trigger_record_exit(ExitTrigger::Cancel),
        None => {}
    }
}

fn toggle_popup(kind: RecordPopupKind, allow_gif: bool) {
    ACTIVE_RECORD.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            let fmt_ok = allow_gif || RecordFormat::ALL[state.format_idx] == RecordFormat::Mp4;
            if state.phase == RecordPhase::Idle && fmt_ok {
                let next = if state.active_popup == Some(kind) {
                    None
                } else {
                    Some(kind)
                };
                set_active_popup(state, next);
            }
        }
    });
}

fn handle_bar_timer(timer_id: usize) {
    let mut should_close = false;
    let mut pending_countdown: Option<(u32, PhysicalPoint)> = None;
    let mut hide_countdown = false;
    ACTIVE_RECORD.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            if timer_id == TIMER_ESC_FALLBACK {
                if state.esc_guard.poll_fallback_pressed()
                    && state.request_exit(ExitTrigger::Esc, Instant::now())
                {
                    should_close = true;
                }
            } else if timer_id == TIMER_HUD {
                // 二次确认提示随窗口超时自动消失；窗口内被其他提示替换时重新显示。
                match state.exit_confirm.armed_trigger(Instant::now()) {
                    Some(trigger) if !state.exit_hint_visible => {
                        state.show_exit_confirm_hint(trigger);
                    }
                    Some(_) => {}
                    None if state.exit_hint_visible => {
                        state.tooltip.hide();
                        state.exit_hint_visible = false;
                    }
                    None => {}
                }
                if state.hud_should_be_active() {
                    let now = Instant::now();
                    let snap = state.hud_shared.snapshot(now);
                    if let Some(overlay) = state.hud_overlay.as_mut() {
                        overlay.sync(&snap, &state.hud_glyphs, now);
                    }
                } else if let Some(overlay) = state.hud_overlay.as_mut() {
                    overlay.hide();
                }
            } else if timer_id == TIMER_TICK {
                match state.phase {
                    RecordPhase::Countdown(sec) if sec > 1 => {
                        state.phase = RecordPhase::Countdown(sec - 1);
                        pending_countdown = Some((sec - 1, record_rect_center(state)));
                        unsafe {
                            let _ = InvalidateRect(state.bar_hwnd, None, false);
                        }
                    }
                    RecordPhase::Countdown(_) => {
                        hide_countdown = true;
                        unsafe {
                            let _ = KillTimer(state.bar_hwnd, TIMER_TICK);
                        }
                        begin_recording_now(state);
                    }
                    RecordPhase::Recording => {
                        state.elapsed_secs += 1;
                        unsafe {
                            let _ = InvalidateRect(state.bar_hwnd, None, false);
                        }
                    }
                    _ => {}
                }
            } else if timer_id == TIMER_AUDIO_METER {
                if state.audio_meter_active() {
                    if refresh_audio_levels(state) {
                        render_active_popup(state);
                    }
                } else {
                    state.audio_meter_timer_on = false;
                    unsafe {
                        let _ = KillTimer(state.bar_hwnd, TIMER_AUDIO_METER);
                    }
                    state.audio_levels = AudioLevels::default();
                }
            }
        }
    });
    if hide_countdown {
        crate::countdown::hide();
    } else if let Some((remaining, center)) = pending_countdown {
        crate::countdown::show(remaining, center);
    }
    if should_close {
        close_active_record();
    }
}
