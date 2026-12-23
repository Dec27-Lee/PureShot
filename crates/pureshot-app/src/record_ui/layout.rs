//! 区域录屏浮动工具栏与选项弹层的布局与自绘渲染模块。

use pureshot_core::{PhysicalPoint, PhysicalRect, Rgba};
use pureshot_recorder::{AudioDevice, AudioDevices, AudioSource, RecordFormat};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HDC;

use crate::floating_ui::{
    blit_surface_with_texts, draw_toolbar_button_bg, draw_toolbar_divider, draw_toolbar_shell,
    present_layered_surface_with_texts, render_popover_menu_layered, toolbar_icon_color,
    PopoverMenuSpec, PopoverPlacement,
};
use crate::icons::{
    draw_audio_icon, draw_checkmark_icon, draw_chevron_icon, draw_eye_icon, draw_keyboard_icon,
    draw_pause_toggle_icon, draw_record_toggle_icon, toolbar_icon_box_px,
};
use crate::render::{draw_toolbar_icon, Surface};
use crate::session::ToolbarAction;
use crate::text::{FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    ToolbarTheme, ACCENT, CONTROL_BORDER, DANGER, DANGER_SOFT, TEXT_HINT, TOOLBAR_BORDER,
    TOOLBAR_HOVER, TOOLBAR_ICON, WHITE,
};

pub(super) const DELAY_PRESETS: [u32; 6] = [0, 1, 2, 3, 5, 10];
pub(super) const DELAY_LABELS: [&str; 6] = ["无延迟", "-1s", "-2s", "-3s", "-5s", "-10s"];
pub(super) const FORMAT_LABELS: [&str; 2] = ["MP4 (H.264)", "GIF 动图"];
pub(super) const FPS_PRESETS: [u32; 4] = [15, 24, 30, 60];
pub(super) const FPS_LABELS: [&str; 4] = ["15FPS", "24FPS", "30FPS", "60FPS"];

/// GIF 可选的帧率（FPS_PRESETS 下标）：15FPS 与 30FPS。
pub(super) const GIF_FPS_INDICES: [usize; 2] = [0, 2];
pub(super) const GIF_FPS_LABELS: [&str; 2] = ["15FPS", "30FPS"];
const MP4_FPS_INDICES: [usize; 4] = [0, 1, 2, 3];

/// 帧率弹层选项对应的 FPS_PRESETS 下标。
pub(super) const fn fps_option_indices(format: RecordFormat) -> &'static [usize] {
    match format {
        RecordFormat::Gif => &GIF_FPS_INDICES,
        RecordFormat::Mp4 => &MP4_FPS_INDICES,
    }
}

pub(super) const AUDIO_LABELS: [&str; 4] = ["不录制声音", "系统声音", "麦克风", "系统 + 麦克风"];

/// 设备弹层最多同时显示的行数（含分组标题），超出时用滚轮滚动。
pub(super) const DEVICE_POPUP_MAX_ROWS: usize = 8;
/// 鼠标效果弹层的开关行。
pub(super) const MOUSE_EFFECT_LABELS: [&str; 3] = ["鼠标高亮", "鼠标轨迹", "点击强化"];

/// 配置字符串 → 音频来源；非法值回落到系统声音。
pub(super) fn audio_source_from_key(key: &str) -> AudioSource {
    match key.trim() {
        "none" => AudioSource::None,
        "mic" => AudioSource::Microphone,
        "both" => AudioSource::Both,
        _ => AudioSource::System,
    }
}

/// 音频来源 → 持久化配置字符串。
pub(super) const fn audio_source_key(source: AudioSource) -> &'static str {
    match source {
        AudioSource::None => "none",
        AudioSource::System => "system",
        AudioSource::Microphone => "mic",
        AudioSource::Both => "both",
    }
}

/// 配置字符串 → `AudioSource::ALL` 下标；非法值回落到系统声音（下标 1）。
pub(super) fn audio_index_from_key(key: &str) -> usize {
    let source = audio_source_from_key(key);
    AudioSource::ALL
        .iter()
        .position(|&candidate| candidate == source)
        .unwrap_or(1)
}

/// 设备弹层中的一个分组。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeviceGroup {
    Speakers,
    Microphones,
}

impl DeviceGroup {
    pub(super) const fn title(self) -> &'static str {
        match self {
            Self::Speakers => "系统声音",
            Self::Microphones => "麦克风",
        }
    }
}

/// 设备弹层中的一行：分组标题不可点选，选项下标 0 表示「跟随系统默认」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DevicePopupRow {
    Header(DeviceGroup),
    Option(DeviceGroup, usize),
}

/// 生成设备弹层的完整行列表（每组：标题 + 默认项 + 各设备）。
pub(super) fn device_popup_rows(devices: &AudioDevices) -> Vec<DevicePopupRow> {
    let mut rows = Vec::with_capacity(devices.speakers.len() + devices.microphones.len() + 4);
    for (group, devices) in [
        (DeviceGroup::Speakers, &devices.speakers),
        (DeviceGroup::Microphones, &devices.microphones),
    ] {
        rows.push(DevicePopupRow::Header(group));
        for option in 0..=devices.len() {
            rows.push(DevicePopupRow::Option(group, option));
        }
    }
    rows
}

/// 弹层可见行数：设备再多也限制在 `DEVICE_POPUP_MAX_ROWS` 行以内。
pub(super) fn device_popup_visible_rows(total_rows: usize) -> usize {
    total_rows.min(DEVICE_POPUP_MAX_ROWS)
}

/// 把滚轮偏移限制在 `[0, total - visible]`。
pub(super) fn clamp_device_scroll(total_rows: usize, visible_rows: usize, scroll: usize) -> usize {
    scroll.min(total_rows.saturating_sub(visible_rows))
}

/// 选项下标 → 持久化设备 ID：0 为默认项（空字符串），越界同样回落默认项。
pub(super) fn device_id_at(devices: &[AudioDevice], option: usize) -> String {
    option
        .checked_sub(1)
        .and_then(|index| devices.get(index))
        .map(|device| device.id.clone())
        .unwrap_or_default()
}

/// 持久化设备 ID → 选项下标：空 ID 或已不存在的设备回到默认项（0）。
pub(super) fn device_option_index(devices: &[AudioDevice], id: &str) -> usize {
    let id = id.trim();
    if id.is_empty() {
        return 0;
    }
    devices
        .iter()
        .position(|device| device.id == id)
        .map_or(0, |index| index + 1)
}

/// 已保存的设备 ID 是否已失效：空 ID（默认项）与「枚举结果为空」都不视为失效，
/// 避免枚举失败时把用户的配置清空。
pub(super) fn device_id_stale(devices: &[AudioDevice], id: &str) -> bool {
    let id = id.trim();
    !id.is_empty() && !devices.is_empty() && !devices.iter().any(|device| device.id == id)
}

/// 某一行的显示文案；分组标题与默认项使用固定文案。
pub(super) fn device_row_label(devices: &AudioDevices, row: DevicePopupRow) -> String {
    match row {
        DevicePopupRow::Header(group) => group.title().to_string(),
        DevicePopupRow::Option(_group, 0) => "跟随系统默认".to_string(),
        DevicePopupRow::Option(group, option) => {
            let list = match group {
                DeviceGroup::Speakers => &devices.speakers,
                DeviceGroup::Microphones => &devices.microphones,
            };
            list.get(option - 1)
                .map(|device| device.name.clone())
                .unwrap_or_default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordPopupKind {
    Delay,
    Format,
    Fps,
    Audio,
    Devices,
    MouseEffects,
}

impl RecordPopupKind {
    pub(super) const fn title(self) -> &'static str {
        match self {
            Self::Delay => "录制延迟",
            Self::Format => "导出格式",
            Self::Fps => "录制帧率",
            Self::Audio => "声音采集",
            Self::Devices => "声音设备",
            Self::MouseEffects => "鼠标效果",
        }
    }

    pub(super) const fn items_for(self, format: RecordFormat) -> &'static [&'static str] {
        match self {
            Self::Delay => &DELAY_LABELS,
            Self::Format => &FORMAT_LABELS,
            Self::Fps => match format {
                RecordFormat::Gif => &GIF_FPS_LABELS,
                RecordFormat::Mp4 => &FPS_LABELS,
            },
            Self::Audio => &AUDIO_LABELS,
            Self::Devices => &[],
            Self::MouseEffects => &MOUSE_EFFECT_LABELS,
        }
    }

    pub(super) const fn card_width_base(self) -> f32 {
        match self {
            Self::Delay | Self::Fps => 108.0,
            Self::Format => 126.0,
            Self::Audio => 136.0,
            Self::Devices => 228.0,
            Self::MouseEffects => 150.0,
        }
    }

    pub(super) const fn trigger_button(self) -> RecordBtn {
        match self {
            Self::Delay => RecordBtn::TimerDelay,
            Self::Format => RecordBtn::Format,
            Self::Fps => RecordBtn::Fps,
            Self::Audio => RecordBtn::Audio,
            Self::Devices => RecordBtn::Devices,
            Self::MouseEffects => RecordBtn::MouseEffects,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordPhase {
    Idle,
    Countdown(u32),
    Recording,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordBtn {
    TimerDelay,
    Format,
    Fps,
    Audio,
    Devices,
    HideSelf,
    KeyMouseHud,
    MouseEffects,
    RecordToggle,
    PauseToggle,
    Cancel,
}

impl RecordBtn {
    pub(super) fn tooltip_parts(
        self,
        view: &RecordBarRenderView,
    ) -> (&'static str, &'static [&'static str]) {
        let format = RecordFormat::ALL[view.format_idx];
        let audio = AudioSource::ALL[view.audio_idx];
        match self {
            Self::TimerDelay => ("录制延迟", &[]),
            Self::Format => ("导出格式 (MP4 / GIF)", &[]),
            Self::Fps => ("切换帧率", &[]),
            Self::Audio => {
                if format == RecordFormat::Gif {
                    ("声音仅支持 MP4 格式", &[])
                } else {
                    (audio.label(), &[])
                }
            }
            Self::Devices => {
                if format == RecordFormat::Gif {
                    ("声音设备仅支持 MP4 格式", &[])
                } else if view.speaker_custom || view.microphone_custom {
                    ("声音设备：已指定设备", &[])
                } else {
                    ("声音设备：跟随系统默认", &[])
                }
            }
            Self::HideSelf => {
                if !hide_self_available(view.hide_self_supported) {
                    ("录制时隐藏本工具栏：需要 Windows 10 2004 及以上", &[])
                } else if view.hide_self {
                    ("录制时隐藏本工具栏：已开启", &[])
                } else {
                    ("录制时隐藏本工具栏：已关闭", &[])
                }
            }
            Self::KeyMouseHud => {
                if view.show_input_hud {
                    ("键鼠实时提示：已开启", &[])
                } else {
                    ("键鼠实时提示：已关闭", &[])
                }
            }
            Self::MouseEffects => ("鼠标效果（高亮 / 轨迹 / 点击强化）", &[]),
            Self::RecordToggle => match view.phase {
                RecordPhase::Idle => ("开始录制", &[]),
                RecordPhase::Countdown(_) => ("取消倒计时", &[]),
                RecordPhase::Recording | RecordPhase::Paused => ("停止并保存", &[]),
            },
            Self::PauseToggle => match view.phase {
                RecordPhase::Paused => ("继续录制", &[]),
                _ => ("暂停录制", &[]),
            },
            Self::Cancel => ("取消", &["Esc"]),
        }
    }
}

/// `WDA_EXCLUDEFROMCAPTURE` 仅 Windows 10 2004+ 原生支持；不支持时禁用按钮，避免旧 Win10 被涂黑。
pub(super) const fn hide_self_available(supported: bool) -> bool {
    supported
}

pub(super) fn hide_self_button_clickable(view: &RecordBarRenderView) -> bool {
    hide_self_available(view.hide_self_supported)
}

/// 工具栏开关按钮的激活态完全由渲染视图（源自配置与会话状态）决定。
pub(super) fn record_button_active(view: &RecordBarRenderView, btn: RecordBtn) -> bool {
    match btn {
        RecordBtn::HideSelf => hide_self_available(view.hide_self_supported) && view.hide_self,
        RecordBtn::KeyMouseHud => view.show_input_hud,
        RecordBtn::Devices => view.speaker_custom || view.microphone_custom,
        RecordBtn::MouseEffects => view.mouse_highlight || view.mouse_trail || view.click_effect,
        _ => false,
    }
}

#[derive(Clone, Copy)]
pub(super) struct RecordBtnRect {
    pub(super) kind: RecordBtn,
    pub(super) rect: PhysicalRect,
}

pub(super) struct RecordBarLayout {
    pub(super) m: ToolbarTheme,
    pub(super) width: i32,
    pub(super) grip_rect: PhysicalRect,
    pub(super) divider_x: i32,
    /// 声音按钮右侧的下拉箭头：点击展开设备选择，与主工具栏「箭头/直线」下拉一致。
    pub(super) devices_chevron_rect: PhysicalRect,
    pub(super) buttons: [RecordBtnRect; 10],
}

impl RecordBarLayout {
    /// 按选区所在显示器可用宽度自适应收窄：优先保持原始缩放，放不下时在 `[1.0, scale]`
    /// 内二分查找最大可用缩放（与 `ToolbarTheme::fit_toolbar_scale` 同一思路，但录屏栏含
    /// 固定宽度的延迟/格式/帧率按钮，宽度公式不同）。
    pub(super) fn compute_for_selection(scale: f32, selection: PhysicalRect) -> Self {
        let available = pureshot_platform::enumerate_monitors()
            .ok()
            .and_then(|monitors| {
                let center = PhysicalPoint::new(
                    selection.x + selection.width as i32 / 2,
                    selection.y + selection.height as i32 / 2,
                );
                monitors
                    .into_iter()
                    .find(|monitor| monitor.bounds.contains(center))
                    .map(|monitor| monitor.bounds.width as i32)
            })
            .unwrap_or(selection.width as i32);
        Self::compute_fitted(scale, available)
    }

    pub(super) fn compute_fitted(scale: f32, available_width: i32) -> Self {
        let max_scale = ToolbarTheme::for_scale(scale).scale;
        if Self::compute(max_scale).width <= available_width {
            return Self::compute(max_scale);
        }
        let mut lo = 1.0f32;
        if Self::compute(lo).width > available_width {
            return Self::compute(lo);
        }
        let mut hi = max_scale;
        for _ in 0..32 {
            let mid = (lo + hi) * 0.5;
            if mid <= lo || mid >= hi {
                break;
            }
            if Self::compute(mid).width <= available_width {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Self::compute(lo)
    }

    pub(super) fn compute(scale: f32) -> Self {
        let m = ToolbarTheme::for_scale(scale);
        let s = m.scale;
        let div_w = m.divider_w;
        let timer_w = (68.0 * s).round() as i32;
        let fmt_w = (52.0 * s).round() as i32;
        let fps_w = (62.0 * s).round() as i32;
        let chevron_w = (16.0 * s).round() as i32;
        let by = m.pad_y;

        let mut cx = m.pad_x;
        let grip_rect = PhysicalRect::new(cx, by, m.grip_w as u32, m.btn_size as u32);
        cx += m.grip_w + m.gap;

        let timer_rect = PhysicalRect::new(cx, by, timer_w as u32, m.btn_size as u32);
        cx += timer_w + m.gap;

        let fmt_rect = PhysicalRect::new(cx, by, fmt_w as u32, m.btn_size as u32);
        cx += fmt_w + m.gap;

        let fps_rect = PhysicalRect::new(cx, by, fps_w as u32, m.btn_size as u32);
        cx += fps_w + m.gap;

        let audio_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size;

        let devices_chevron_rect = PhysicalRect::new(cx, by, chevron_w as u32, m.btn_size as u32);
        cx += chevron_w + m.gap;

        let hide_self_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size + m.gap;

        let hud_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size + m.gap;

        let effects_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size + m.gap;

        let record_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size + m.gap;

        let pause_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size;

        let divider_x = cx + div_w / 2;
        cx += div_w;

        let cancel_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size;

        Self {
            m,
            width: cx + m.pad_x,
            grip_rect,
            divider_x,
            devices_chevron_rect,
            buttons: [
                RecordBtnRect {
                    kind: RecordBtn::TimerDelay,
                    rect: timer_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::Format,
                    rect: fmt_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::Fps,
                    rect: fps_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::Audio,
                    rect: audio_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::HideSelf,
                    rect: hide_self_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::KeyMouseHud,
                    rect: hud_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::MouseEffects,
                    rect: effects_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::RecordToggle,
                    rect: record_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::PauseToggle,
                    rect: pause_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::Cancel,
                    rect: cancel_rect,
                },
            ],
        }
    }

    pub(super) fn hit_button(&self, pt: PhysicalPoint) -> Option<RecordBtnRect> {
        if let Some(btn) = self.buttons.iter().copied().find(|b| b.rect.contains(pt)) {
            return Some(btn);
        }
        // 下拉箭头不是独立按钮，但作为「设备」命中目标参与悬停与点击。
        self.devices_chevron_rect
            .contains(pt)
            .then_some(RecordBtnRect {
                kind: RecordBtn::Devices,
                rect: self.devices_chevron_rect,
            })
    }

    pub(super) fn button_rect(&self, kind: RecordBtn) -> PhysicalRect {
        if kind == RecordBtn::Devices {
            return self.devices_chevron_rect;
        }
        self.buttons
            .iter()
            .find(|b| b.kind == kind)
            .map(|b| b.rect)
            .unwrap_or_default()
    }
}

/// 供渲染函数消费的只读工具栏快照，避免渲染层直接耦合会话控制状态。
pub(super) struct RecordBarRenderView {
    pub(super) phase: RecordPhase,
    pub(super) delay_idx: usize,
    pub(super) format_idx: usize,
    pub(super) fps_idx: usize,
    pub(super) audio_idx: usize,
    pub(super) show_input_hud: bool,
    pub(super) hide_self: bool,
    pub(super) hide_self_supported: bool,
    pub(super) mouse_highlight: bool,
    pub(super) mouse_trail: bool,
    pub(super) click_effect: bool,
    pub(super) speaker_custom: bool,
    pub(super) microphone_custom: bool,
    pub(super) elapsed_secs: u32,
    pub(super) hovered: Option<RecordBtn>,
    pub(super) active_popup: Option<RecordPopupKind>,
}

pub(super) fn render_record_bar(
    layout: &RecordBarLayout,
    view: &RecordBarRenderView,
    bar_bgra: &mut [u8],
    fonts: &FontSet,
    hdc: HDC,
) {
    let m = layout.m;
    let w = layout.width;
    let h = m.bar_h;
    let s = m.scale;

    let mut texts = Vec::with_capacity(4);
    {
        let mut surface = Surface::new(w as usize, h as usize, bar_bgra);
        draw_toolbar_shell(&mut surface, w, h, layout.grip_rect, m);
        draw_toolbar_divider(&mut surface, layout.divider_x, h, s);

        for btn in layout.buttons {
            let hovered = view.hovered == Some(btn.kind);
            let is = m.icon_scale;
            let bcx = btn.rect.x as f32 + btn.rect.width as f32 * 0.5;
            let bcy = btn.rect.y as f32 + btn.rect.height as f32 * 0.5;

            match btn.kind {
                RecordBtn::TimerDelay => {
                    let popup_open = view.active_popup == Some(RecordPopupKind::Delay);
                    draw_toolbar_button_bg(
                        &mut surface,
                        btn.rect,
                        popup_open,
                        hovered,
                        view.phase != RecordPhase::Idle,
                        m,
                    );
                    let label = match view.phase {
                        RecordPhase::Countdown(sec) => format!("-{sec}s"),
                        RecordPhase::Idle if DELAY_PRESETS[view.delay_idx] > 0 => {
                            format!("-{}s", DELAY_PRESETS[view.delay_idx])
                        }
                        _ => format!(
                            "{:02}:{:02}",
                            view.elapsed_secs / 60,
                            view.elapsed_secs % 60
                        ),
                    };
                    let color = if matches!(view.phase, RecordPhase::Countdown(_)) {
                        DANGER
                    } else if popup_open {
                        ACCENT
                    } else {
                        TOOLBAR_ICON
                    };
                    texts.push(TextRun {
                        x: btn.rect.x,
                        y: btn.rect.y,
                        width: btn.rect.width as i32,
                        height: btn.rect.height as i32,
                        text: label,
                        style: TextStyle::UiValue,
                        align: TextAlign::Center,
                        color,
                    });
                }
                RecordBtn::Format => {
                    let popup_open = view.active_popup == Some(RecordPopupKind::Format);
                    draw_toolbar_button_bg(
                        &mut surface,
                        btn.rect,
                        popup_open,
                        hovered,
                        view.phase != RecordPhase::Idle,
                        m,
                    );
                    let fmt = RecordFormat::ALL[view.format_idx];
                    let color = if view.phase != RecordPhase::Idle {
                        TEXT_HINT
                    } else if popup_open {
                        ACCENT
                    } else {
                        TOOLBAR_ICON
                    };
                    texts.push(TextRun {
                        x: btn.rect.x,
                        y: btn.rect.y,
                        width: btn.rect.width as i32,
                        height: btn.rect.height as i32,
                        text: fmt.label().into(),
                        style: TextStyle::UiValue,
                        align: TextAlign::Center,
                        color,
                    });
                }
                RecordBtn::Fps => {
                    let popup_open = view.active_popup == Some(RecordPopupKind::Fps);
                    draw_toolbar_button_bg(
                        &mut surface,
                        btn.rect,
                        popup_open,
                        hovered,
                        view.phase != RecordPhase::Idle,
                        m,
                    );
                    let fps = FPS_PRESETS[view.fps_idx];
                    let color = if view.phase != RecordPhase::Idle {
                        TEXT_HINT
                    } else if popup_open {
                        ACCENT
                    } else {
                        TOOLBAR_ICON
                    };
                    texts.push(TextRun {
                        x: btn.rect.x,
                        y: btn.rect.y,
                        width: btn.rect.width as i32,
                        height: btn.rect.height as i32,
                        text: format!("{fps}FPS"),
                        style: TextStyle::UiValue,
                        align: TextAlign::Center,
                        color,
                    });
                }
                RecordBtn::Audio => {
                    let fmt = RecordFormat::ALL[view.format_idx];
                    let disabled = view.phase != RecordPhase::Idle || fmt == RecordFormat::Gif;
                    let audio = AudioSource::ALL[view.audio_idx];
                    let active = !disabled && audio != AudioSource::None;
                    let popup_open = view.active_popup == Some(RecordPopupKind::Audio);
                    draw_toolbar_button_bg(
                        &mut surface,
                        btn.rect,
                        active || popup_open,
                        hovered,
                        disabled,
                        m,
                    );
                    let ic = toolbar_icon_color(active || popup_open, disabled);
                    draw_audio_icon(&mut surface, bcx, bcy, is, active, ic);
                }
                // 「设备」不作为独立按钮绘制，只由声音按钮右侧的下拉箭头承载（见循环之后）。
                RecordBtn::Devices => {}
                RecordBtn::HideSelf => {
                    let supported = hide_self_available(view.hide_self_supported);
                    let active = record_button_active(view, RecordBtn::HideSelf);
                    let disabled = !supported;
                    draw_toolbar_button_bg(&mut surface, btn.rect, active, hovered, disabled, m);
                    let ic = toolbar_icon_color(active, disabled);
                    draw_eye_icon(
                        &mut surface,
                        bcx,
                        bcy,
                        m.icon_scale,
                        !view.hide_self || disabled,
                        ic,
                    );
                }
                RecordBtn::KeyMouseHud => {
                    let active = record_button_active(view, RecordBtn::KeyMouseHud);
                    draw_toolbar_button_bg(&mut surface, btn.rect, active, hovered, false, m);
                    let ic = toolbar_icon_color(active, false);
                    draw_keyboard_icon(&mut surface, bcx, bcy, toolbar_icon_box_px(is), ic);
                }
                RecordBtn::MouseEffects => {
                    let active = record_button_active(view, RecordBtn::MouseEffects);
                    let popup_open = view.active_popup == Some(RecordPopupKind::MouseEffects);
                    draw_toolbar_button_bg(
                        &mut surface,
                        btn.rect,
                        active || popup_open,
                        hovered,
                        false,
                        m,
                    );
                    let ic = toolbar_icon_color(active || popup_open, false);
                    draw_mouse_highlight_icon(&mut surface, bcx, bcy, is, ic);
                }
                RecordBtn::RecordToggle => {
                    let is_active =
                        matches!(view.phase, RecordPhase::Recording | RecordPhase::Paused);
                    if is_active {
                        surface.fill_rounded_rect(btn.rect, m.btn_radius, DANGER_SOFT);
                    } else {
                        draw_toolbar_button_bg(&mut surface, btn.rect, false, hovered, false, m);
                    }
                    draw_record_toggle_icon(&mut surface, bcx, bcy, is, is_active, DANGER);
                }
                RecordBtn::PauseToggle => {
                    let enabled =
                        matches!(view.phase, RecordPhase::Recording | RecordPhase::Paused);
                    let paused = view.phase == RecordPhase::Paused;
                    draw_toolbar_button_bg(&mut surface, btn.rect, paused, hovered, !enabled, m);
                    let icon_color = toolbar_icon_color(paused, !enabled);
                    draw_pause_toggle_icon(&mut surface, bcx, bcy, is, paused, icon_color);
                }
                RecordBtn::Cancel => {
                    draw_toolbar_button_bg(&mut surface, btn.rect, false, hovered, false, m);
                    draw_toolbar_icon(
                        &mut surface,
                        ToolbarAction::Cancel,
                        bcx,
                        bcy,
                        is,
                        TOOLBAR_ICON,
                    );
                }
            }
        }

        // 声音按钮右侧的下拉箭头：点击展开设备选择（与主工具栏箭头/直线下拉一致的交互）。
        {
            let chevron = layout.devices_chevron_rect;
            let hovered = view.hovered == Some(RecordBtn::Devices);
            let open = view.active_popup == Some(RecordPopupKind::Devices);
            let disabled = view.phase != RecordPhase::Idle
                || RecordFormat::ALL[view.format_idx] == RecordFormat::Gif;
            let custom = view.speaker_custom || view.microphone_custom;
            let color = toolbar_icon_color(custom || open, disabled);
            let cx = chevron.x as f32 + chevron.width as f32 * 0.5;
            let cy = chevron.y as f32 + chevron.height as f32 * 0.5;
            if hovered && !disabled {
                surface.fill_rounded_rect(chevron, m.btn_radius, TOOLBAR_HOVER);
            }
            draw_chevron_icon(&mut surface, cx, cy, s, open, color);
        }
    }

    blit_surface_with_texts(hdc, w, h, bar_bgra, fonts, &texts);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_record_popup(
    popup_hwnd: HWND,
    kind: RecordPopupKind,
    placement: &PopoverPlacement,
    format: RecordFormat,
    selected: usize,
    hovered: Option<usize>,
    fonts: &FontSet,
    scale: f32,
) {
    let spec = PopoverMenuSpec {
        title: kind.title(),
        items: kind.items_for(format),
        selected,
        hovered,
    };
    render_popover_menu_layered(popup_hwnd, placement, &spec, fonts, scale);
}

/// 设备弹层：分组标题 + 「跟随系统默认」 + 设备名；行数超过上限时按滚动偏移窗口化显示。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_devices_popup(
    popup_hwnd: HWND,
    placement: &PopoverPlacement,
    devices: &AudioDevices,
    speaker_id: &str,
    microphone_id: &str,
    scroll: usize,
    hovered: Option<usize>,
    fonts: &FontSet,
    scale: f32,
) {
    let (mut bgra, mut alpha) = popup_surfaces(placement);
    draw_popup_card(&mut bgra, &mut alpha, placement, scale);

    let t = ToolbarTheme::for_scale(scale);
    let rows = device_popup_rows(devices);
    let visible = placement.item_rects.len().min(rows.len());
    let scroll = clamp_device_scroll(rows.len(), visible, scroll);
    let selected_speakers = device_option_index(&devices.speakers, speaker_id);
    let selected_microphones = device_option_index(&devices.microphones, microphone_id);

    let mut texts = Vec::with_capacity(visible + 1);
    {
        let mut surface = Surface::new(
            placement.win_w.max(1) as usize,
            placement.win_h.max(1) as usize,
            &mut bgra,
        );
        texts.push(popup_title_run(placement, "声音设备"));
        for (slot, rect) in placement.item_rects.iter().take(visible).enumerate() {
            let rect = *rect;
            match rows[scroll + slot] {
                DevicePopupRow::Header(group) => {
                    let inset = (10.0 * scale).round() as i32;
                    texts.push(TextRun {
                        x: rect.x + inset,
                        y: rect.y,
                        width: (rect.width as i32 - inset * 2).max(1),
                        height: rect.height as i32,
                        text: group.title().into(),
                        style: TextStyle::UiCaption,
                        align: TextAlign::Left,
                        color: TEXT_HINT,
                    });
                }
                row @ DevicePopupRow::Option(group, option) => {
                    let selected = match group {
                        DeviceGroup::Speakers => selected_speakers,
                        DeviceGroup::Microphones => selected_microphones,
                    } == option;
                    if selected {
                        surface.fill_rounded_rect(rect, t.btn_radius, ACCENT);
                    } else if hovered == Some(slot) {
                        surface.fill_rounded_rect(rect, t.btn_radius, TOOLBAR_HOVER);
                    }
                    let inset = (11.0 * scale).round() as i32;
                    texts.push(TextRun {
                        x: rect.x + inset,
                        y: rect.y,
                        width: (rect.width as i32 - inset * 2).max(1),
                        height: rect.height as i32,
                        text: device_row_label(devices, row),
                        style: TextStyle::UiSemibold,
                        align: TextAlign::LeftEllipsis,
                        color: if selected { WHITE } else { TOOLBAR_ICON },
                    });
                }
            }
        }
        draw_popup_scrollbar(&mut surface, placement, rows.len(), visible, scroll, scale);
    }

    present_layered_surface_with_texts(
        popup_hwnd,
        popup_window_rect(placement),
        &bgra,
        &alpha,
        fonts,
        &texts,
    );
}

/// 鼠标效果弹层：三行开关，右侧复选框显示勾选状态。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_mouse_effects_popup(
    popup_hwnd: HWND,
    placement: &PopoverPlacement,
    mouse_highlight: bool,
    mouse_trail: bool,
    click_effect: bool,
    hovered: Option<usize>,
    fonts: &FontSet,
    scale: f32,
) {
    let (mut bgra, mut alpha) = popup_surfaces(placement);
    draw_popup_card(&mut bgra, &mut alpha, placement, scale);

    let t = ToolbarTheme::for_scale(scale);
    let states = [mouse_highlight, mouse_trail, click_effect];
    let mut texts = Vec::with_capacity(MOUSE_EFFECT_LABELS.len() + 1);
    {
        let mut surface = Surface::new(
            placement.win_w.max(1) as usize,
            placement.win_h.max(1) as usize,
            &mut bgra,
        );
        texts.push(popup_title_run(placement, "鼠标效果"));
        for (index, label) in MOUSE_EFFECT_LABELS.iter().enumerate() {
            let Some(&rect) = placement.item_rects.get(index) else {
                break;
            };
            if hovered == Some(index) {
                surface.fill_rounded_rect(rect, t.btn_radius, TOOLBAR_HOVER);
            }
            let inset = (11.0 * scale).round() as i32;
            let check_slot = (24.0 * scale).round() as i32;
            texts.push(TextRun {
                x: rect.x + inset,
                y: rect.y,
                width: (rect.width as i32 - inset - check_slot).max(1),
                height: rect.height as i32,
                text: (*label).into(),
                style: TextStyle::UiSemibold,
                align: TextAlign::Left,
                color: TOOLBAR_ICON,
            });
            draw_effect_checkbox(
                &mut surface,
                rect.right() - (17.0 * scale).round() as i32,
                rect.y + rect.height as i32 / 2,
                states[index],
                scale,
            );
        }
    }

    present_layered_surface_with_texts(
        popup_hwnd,
        popup_window_rect(placement),
        &bgra,
        &alpha,
        fonts,
        &texts,
    );
}

fn popup_window_rect(placement: &PopoverPlacement) -> PhysicalRect {
    PhysicalRect::new(
        placement.win_x,
        placement.win_y,
        placement.win_w.max(1) as u32,
        placement.win_h.max(1) as u32,
    )
}

fn popup_surfaces(placement: &PopoverPlacement) -> (Vec<u8>, Vec<u8>) {
    let len = placement.win_w.max(1) as usize * placement.win_h.max(1) as usize;
    (vec![0u8; len * 4], vec![0u8; len])
}

fn popup_title_run(placement: &PopoverPlacement, title: &str) -> TextRun {
    let rect = placement.title_rect;
    TextRun {
        x: rect.x,
        y: rect.y,
        width: rect.width as i32,
        height: rect.height as i32,
        text: title.into(),
        style: TextStyle::UiSemibold,
        align: TextAlign::Center,
        color: TEXT_HINT,
    }
}

/// 自绘弹层底板：与其它录屏弹层一致的圆角白卡、细边框、柔和投影和指向箭头（预乘 BGRA）。
fn draw_popup_card(bgra: &mut [u8], alpha: &mut [u8], placement: &PopoverPlacement, scale: f32) {
    let t = ToolbarTheme::for_scale(scale);
    let w = placement.win_w.max(1) as usize;
    let h = placement.win_h.max(1) as usize;
    draw_popup_shadow(bgra, alpha, placement, scale);
    draw_popup_arrow(bgra, alpha, placement, scale);

    let card = placement.card_rect;
    let cx = card.x as f32 + card.width as f32 * 0.5;
    let cy = card.y as f32 + card.height as f32 * 0.5;
    let hx = card.width as f32 * 0.5 - t.popover_radius;
    let hy = card.height as f32 * 0.5 - t.popover_radius;
    let x0 = (card.x - 2).max(0) as usize;
    let y0 = (card.y - 2).max(0) as usize;
    let x1 = (card.right() + 2).max(0) as usize;
    let y1 = (card.bottom() + 2).max(0) as usize;
    for py in y0..y1.min(h) {
        let dy = (py as f32 + 0.5 - cy).abs() - hy;
        for px in x0..x1.min(w) {
            let dx = (px as f32 + 0.5 - cx).abs() - hx;
            let d = sd_popover_card(dx, dy, t.popover_radius);
            let coverage = (0.5 - d).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                continue;
            }
            let inner = (0.5 - (d + t.border_width)).clamp(0.0, 1.0);
            blend_popup_pixel(
                bgra,
                alpha,
                w,
                px,
                py,
                mix_rgba(TOOLBAR_BORDER, WHITE, inner),
                coverage,
            );
        }
    }
}

fn draw_popup_shadow(bgra: &mut [u8], alpha: &mut [u8], placement: &PopoverPlacement, scale: f32) {
    let t = ToolbarTheme::for_scale(scale);
    let card = placement.card_rect;
    let w = placement.win_w.max(1) as usize;
    let h = placement.win_h.max(1) as usize;
    let shadow_dy = 2.5 * scale;
    let radius = 9.5 * scale;
    let peak = 0.16;
    let pad = t.popover_shadow_pad.max(1);
    let cx = card.x as f32 + card.width as f32 * 0.5;
    let cy = card.y as f32 + card.height as f32 * 0.5;
    let hx = card.width as f32 * 0.5 - t.popover_radius;
    let hy = card.height as f32 * 0.5 - t.popover_radius;
    let x0 = (card.x - pad).max(0) as usize;
    let y0 = (card.y - pad).max(0) as usize;
    let x1 = (card.right() + pad).max(0) as usize;
    let y1 = (card.bottom() + pad + shadow_dy.ceil() as i32).max(0) as usize;
    for py in y0..y1.min(h) {
        let dy = (py as f32 + 0.5 - shadow_dy - cy).abs() - hy;
        for px in x0..x1.min(w) {
            let dx = (px as f32 + 0.5 - cx).abs() - hx;
            let d = sd_popover_card(dx, dy, t.popover_radius);
            if d >= radius {
                continue;
            }
            let falloff = (1.0 - (d.max(0.0) / radius)).powf(2.4) * peak;
            blend_popup_pixel(bgra, alpha, w, px, py, Rgba::new(0, 0, 0, 255), falloff);
        }
    }
}

fn draw_popup_arrow(bgra: &mut [u8], alpha: &mut [u8], placement: &PopoverPlacement, scale: f32) {
    let t = ToolbarTheme::for_scale(scale);
    let card = placement.card_rect;
    let height = t.popover_arrow_h;
    let half_w = t.popover_arrow_half_w;
    let overlap = 2.0 * scale;
    let (base_y, direction) = if placement.arrow_down {
        (card.bottom() as f32 - overlap, 1.0)
    } else {
        (card.y as f32 + overlap, -1.0)
    };
    let full_height = height + overlap;
    fill_popup_triangle(
        bgra,
        alpha,
        placement,
        placement.arrow_cx,
        base_y,
        direction,
        full_height,
        half_w,
        TOOLBAR_BORDER,
    );
    let inner = (1.0 - (t.border_width * 1.9 / full_height).clamp(0.0, 0.6)).max(0.2);
    fill_popup_triangle(
        bgra,
        alpha,
        placement,
        placement.arrow_cx,
        base_y,
        direction,
        full_height * inner,
        half_w * inner,
        WHITE,
    );
}

#[allow(clippy::too_many_arguments)]
fn fill_popup_triangle(
    bgra: &mut [u8],
    alpha: &mut [u8],
    placement: &PopoverPlacement,
    cx: f32,
    base_y: f32,
    direction: f32,
    height: f32,
    half_w: f32,
    color: Rgba,
) {
    if height <= 0.0 || half_w <= 0.0 {
        return;
    }
    let w = placement.win_w.max(1) as usize;
    let h = placement.win_h.max(1) as usize;
    let rows = height.ceil() as i32;
    for row in 0..rows {
        let py = if direction > 0.0 {
            base_y.floor() as i32 + row
        } else {
            base_y.ceil() as i32 - 1 - row
        };
        if py < 0 || py >= h as i32 {
            continue;
        }
        let progress = (row as f32 + 0.5) / height;
        let half = half_w * (1.0 - progress);
        if half <= 0.0 {
            continue;
        }
        let left = cx - half;
        let right = cx + half;
        for px in (left.floor() as i32).max(0)..(right.ceil() as i32).min(w as i32) {
            let coverage = ((px as f32 + 1.0).min(right) - (px as f32).max(left)).clamp(0.0, 1.0);
            if coverage > 0.0 {
                blend_popup_pixel(bgra, alpha, w, px as usize, py as usize, color, coverage);
            }
        }
    }
}

/// 预乘 Alpha 的 source-over 合成，用于叠加箭头与卡片边框。
fn blend_popup_pixel(
    bgra: &mut [u8],
    alpha: &mut [u8],
    width: usize,
    x: usize,
    y: usize,
    color: Rgba,
    coverage: f32,
) {
    let sa = coverage.clamp(0.0, 1.0);
    if sa <= 0.0 {
        return;
    }
    let index = y * width + x;
    let offset = index * 4;
    let dst_a = alpha[index] as f32 / 255.0;
    let out_a = sa + dst_a * (1.0 - sa);
    if out_a <= 0.0 {
        return;
    }
    let dst_weight = dst_a * (1.0 - sa);
    let channel = |src: u8, dst: u8| {
        (((src as f32 / 255.0) * sa + (dst as f32 / 255.0) * dst_weight) / out_a * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    bgra[offset] = channel(color.b, bgra[offset]);
    bgra[offset + 1] = channel(color.g, bgra[offset + 1]);
    bgra[offset + 2] = channel(color.r, bgra[offset + 2]);
    let out_a_u8 = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    bgra[offset + 3] = out_a_u8;
    alpha[index] = out_a_u8;
}

fn mix_rgba(from: Rgba, to: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Rgba::new(mix(from.r, to.r), mix(from.g, to.g), mix(from.b, to.b), 255)
}

fn sd_popover_card(dx: f32, dy: f32, radius: f32) -> f32 {
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius
}

fn draw_popup_scrollbar(
    surface: &mut Surface<'_>,
    placement: &PopoverPlacement,
    total_rows: usize,
    visible_rows: usize,
    scroll: usize,
    scale: f32,
) {
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let (Some(first), Some(last)) = (placement.item_rects.first(), placement.item_rects.last())
    else {
        return;
    };
    if max_scroll == 0 || visible_rows == 0 || total_rows == 0 {
        return;
    }
    let track_w = (3.0 * scale).round().max(2.0) as i32;
    let cx = placement.card_rect.right() - (4.0 * scale).round() as i32;
    let top = first.y;
    let track_h = (last.bottom() - top).max(1);
    let thumb_h = ((track_h as f32 * visible_rows as f32 / total_rows as f32).round() as i32)
        .max(6)
        .min(track_h);
    let travel = (track_h - thumb_h).max(0);
    let thumb_top = top + (travel as f32 * scroll as f32 / max_scroll as f32).round() as i32;
    let radius = track_w as f32 * 0.5;
    surface.fill_rounded_rect(
        PhysicalRect::new(cx - track_w / 2, top, track_w as u32, track_h as u32),
        radius,
        Rgba::new(0xE2, 0xE6, 0xED, 0xC0),
    );
    surface.fill_rounded_rect(
        PhysicalRect::new(cx - track_w / 2, thumb_top, track_w as u32, thumb_h as u32),
        radius,
        Rgba::new(0x78, 0x82, 0x94, 0xE0),
    );
}

fn draw_effect_checkbox(surface: &mut Surface<'_>, cx: i32, cy: i32, checked: bool, scale: f32) {
    let size = (15.0 * scale).round().max(11.0) as i32;
    let rect = PhysicalRect::new(cx - size / 2, cy - size / 2, size as u32, size as u32);
    let radius = (3.5 * scale).max(2.0);
    if checked {
        surface.fill_rounded_rect(rect, radius, ACCENT);
        draw_checkmark_icon(
            surface,
            cx as f32,
            cy as f32,
            (14.0 * scale).max(10.0),
            WHITE,
        );
    } else {
        surface.stroke_rounded_rect(rect, radius, (1.2 * scale).max(1.0), CONTROL_BORDER);
    }
}

/// 录屏鼠标高亮按钮图标：光标箭头轮廓 + 顶端高亮点，与工具栏 SDF 图标保持同一视觉体量。
fn draw_mouse_highlight_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    icon_scale: f32,
    color: Rgba,
) {
    let box_px = toolbar_icon_box_px(icon_scale);
    let k = box_px / 24.0;
    let px = |x: f32| cx + (x - 12.0) * k;
    let py = |y: f32| cy + (y - 12.0) * k;
    let outline = [
        (7.4, 4.4),
        (7.4, 19.2),
        (11.0, 15.4),
        (13.3, 20.6),
        (15.7, 19.5),
        (13.4, 14.3),
        (18.6, 14.3),
    ];
    let width = (1.55 * k).max(1.0);
    for (i, &(x0, y0)) in outline.iter().enumerate() {
        let (x1, y1) = outline[(i + 1) % outline.len()];
        surface.draw_line_aa(px(x0), py(y0), px(x1), py(y1), width, color);
    }
    surface.fill_circle(px(7.9), py(5.3), (1.25 * k).max(0.8), color);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(phase: RecordPhase) -> RecordBarRenderView {
        RecordBarRenderView {
            phase,
            delay_idx: 0,
            format_idx: 0,
            fps_idx: 2,
            audio_idx: 1,
            show_input_hud: true,
            hide_self: true,
            hide_self_supported: true,
            mouse_highlight: false,
            mouse_trail: false,
            click_effect: false,
            speaker_custom: false,
            microphone_custom: false,
            elapsed_secs: 0,
            hovered: None,
            active_popup: None,
        }
    }

    fn device(id: &str, name: &str) -> AudioDevice {
        AudioDevice {
            id: id.to_string(),
            name: name.to_string(),
            is_default: false,
        }
    }

    #[test]
    fn record_bar_exposes_ten_buttons_plus_audio_device_chevron() {
        let layout = RecordBarLayout::compute(1.0);
        assert_eq!(layout.buttons.len(), 10);
        let expected = [
            RecordBtn::TimerDelay,
            RecordBtn::Format,
            RecordBtn::Fps,
            RecordBtn::Audio,
            RecordBtn::HideSelf,
            RecordBtn::KeyMouseHud,
            RecordBtn::MouseEffects,
            RecordBtn::RecordToggle,
            RecordBtn::PauseToggle,
            RecordBtn::Cancel,
        ];
        assert_eq!(layout.buttons.map(|b| b.kind), expected);
        // 设备选择不再是独立按钮，而是声音按钮右侧的下拉箭头。
        let chevron = layout.devices_chevron_rect;
        assert!(chevron.width > 0, "声音按钮右侧必须有下拉箭头");
        assert!(
            chevron.x >= layout.button_rect(RecordBtn::Audio).right(),
            "下拉箭头应紧跟在声音按钮右侧"
        );
        assert_eq!(
            layout
                .hit_button(PhysicalPoint::new(
                    chevron.x + chevron.width as i32 / 2,
                    chevron.y + chevron.height as i32 / 2,
                ))
                .map(|hit| hit.kind),
            Some(RecordBtn::Devices),
            "下拉箭头中心应命中设备选择"
        );

        for btn in &layout.buttons {
            let center = PhysicalPoint::new(
                btn.rect.x + btn.rect.width as i32 / 2,
                btn.rect.y + btn.rect.height as i32 / 2,
            );
            assert_eq!(
                layout.hit_button(center).map(|hit| hit.kind),
                Some(btn.kind),
                "按钮 {:?} 中心必须命中自身",
                btn.kind
            );
            assert!(btn.rect.x >= 0);
            assert!(btn.rect.right() <= layout.width, "按钮不得超出工具栏宽度");
        }

        for (i, a) in layout.buttons.iter().enumerate() {
            for b in &layout.buttons[i + 1..] {
                let overlap = a.rect.x < b.rect.right()
                    && b.rect.x < a.rect.right()
                    && a.rect.y < b.rect.bottom()
                    && b.rect.y < a.rect.bottom();
                assert!(!overlap, "按钮 {:?} 与 {:?} 重叠", a.kind, b.kind);
            }
        }
        assert_eq!(layout.button_rect(RecordBtn::HideSelf).width, 38);
        // 下拉箭头只需容纳 chevron，宽度固定 16（1.0 缩放下）。
        assert_eq!(layout.button_rect(RecordBtn::Devices).width, 16);
        assert_eq!(layout.button_rect(RecordBtn::MouseEffects).width, 38);
    }

    #[test]
    fn record_bar_narrows_to_fit_narrow_monitor() {
        let minimum = RecordBarLayout::compute(1.0).width;
        let fitted = RecordBarLayout::compute_fitted(2.5, minimum + 1);
        assert!(
            fitted.width <= minimum + 1,
            "收窄后宽度 {} 应不超过可用宽度 {}",
            fitted.width,
            minimum + 1
        );

        let at_minimum = RecordBarLayout::compute_fitted(2.5, minimum - 1);
        assert_eq!(
            at_minimum.width, minimum,
            "低于 1.0 缩放仍放不下时保持最小布局"
        );

        let wide = RecordBarLayout::compute_fitted(2.5, 100_000);
        assert_eq!(wide.width, RecordBarLayout::compute(2.5).width);
    }

    #[test]
    fn hide_self_devices_and_mouse_effects_tooltips_reflect_state() {
        let mut v = view(RecordPhase::Idle);
        assert_eq!(
            RecordBtn::HideSelf.tooltip_parts(&v),
            ("录制时隐藏本工具栏：已开启", &[][..])
        );
        v.hide_self = false;
        assert_eq!(
            RecordBtn::HideSelf.tooltip_parts(&v),
            ("录制时隐藏本工具栏：已关闭", &[][..])
        );

        v.hide_self_supported = false;
        let (label, keys) = RecordBtn::HideSelf.tooltip_parts(&v);
        assert!(label.contains("Windows 10 2004"), "实际：{label}");
        assert!(keys.is_empty());

        assert_eq!(
            RecordBtn::Devices.tooltip_parts(&v),
            ("声音设备：跟随系统默认", &[][..])
        );
        v.microphone_custom = true;
        assert_eq!(
            RecordBtn::Devices.tooltip_parts(&v),
            ("声音设备：已指定设备", &[][..])
        );
        v.format_idx = 1;
        assert_eq!(
            RecordBtn::Devices.tooltip_parts(&v),
            ("声音设备仅支持 MP4 格式", &[][..])
        );

        assert_eq!(
            RecordBtn::MouseEffects.tooltip_parts(&v),
            ("鼠标效果（高亮 / 轨迹 / 点击强化）", &[][..])
        );
    }

    #[test]
    fn render_view_flags_control_toggle_button_active_state() {
        let mut v = view(RecordPhase::Idle);
        assert!(record_button_active(&v, RecordBtn::HideSelf));
        assert!(record_button_active(&v, RecordBtn::KeyMouseHud));
        assert!(!record_button_active(&v, RecordBtn::MouseEffects));
        assert!(!record_button_active(&v, RecordBtn::Devices));

        v.hide_self = false;
        v.show_input_hud = false;
        v.mouse_highlight = true;
        assert!(!record_button_active(&v, RecordBtn::HideSelf));
        assert!(!record_button_active(&v, RecordBtn::KeyMouseHud));
        assert!(record_button_active(&v, RecordBtn::MouseEffects));

        v.mouse_highlight = false;
        v.mouse_trail = true;
        assert!(
            record_button_active(&v, RecordBtn::MouseEffects),
            "仅轨迹开启时鼠标效果按钮也应显示激活态"
        );

        v.mouse_trail = false;
        v.click_effect = true;
        assert!(
            record_button_active(&v, RecordBtn::MouseEffects),
            "仅点击强化开启时鼠标效果按钮也应显示激活态"
        );
        v.click_effect = false;

        v.speaker_custom = true;
        assert!(record_button_active(&v, RecordBtn::Devices));

        // 系统不支持排除捕获时，即便配置为开启也不显示激活态。
        v.hide_self = true;
        v.hide_self_supported = false;
        assert!(!record_button_active(&v, RecordBtn::HideSelf));
    }

    #[test]
    fn hide_self_button_is_disabled_when_system_lacks_exclude_from_capture() {
        assert!(!hide_self_available(false));
        assert!(hide_self_available(true));

        let mut v = view(RecordPhase::Idle);
        v.hide_self_supported = false;
        assert!(!hide_self_button_clickable(&v));
        v.hide_self_supported = true;
        assert!(hide_self_button_clickable(&v));
    }

    #[test]
    fn audio_source_key_and_index_round_trip_with_system_fallback() {
        for (index, &source) in AudioSource::ALL.iter().enumerate() {
            let key = audio_source_key(source);
            assert_eq!(audio_source_from_key(key), source);
            assert_eq!(audio_index_from_key(key), index);
        }
        assert_eq!(audio_source_from_key("speaker"), AudioSource::System);
        assert_eq!(audio_source_from_key("  mic "), AudioSource::Microphone);
        assert_eq!(audio_index_from_key("speaker"), 1);
        assert_eq!(audio_index_from_key(""), 1);
    }

    #[test]
    fn device_popup_rows_group_headers_and_defaults() {
        let devices = AudioDevices {
            speakers: vec![device("s1", "Speaker A")],
            microphones: vec![device("m1", "Mic A"), device("m2", "Mic B")],
        };
        let rows = device_popup_rows(&devices);
        assert_eq!(
            rows,
            vec![
                DevicePopupRow::Header(DeviceGroup::Speakers),
                DevicePopupRow::Option(DeviceGroup::Speakers, 0),
                DevicePopupRow::Option(DeviceGroup::Speakers, 1),
                DevicePopupRow::Header(DeviceGroup::Microphones),
                DevicePopupRow::Option(DeviceGroup::Microphones, 0),
                DevicePopupRow::Option(DeviceGroup::Microphones, 1),
                DevicePopupRow::Option(DeviceGroup::Microphones, 2),
            ]
        );
        assert_eq!(device_row_label(&devices, rows[0]), "系统声音");
        assert_eq!(device_row_label(&devices, rows[1]), "跟随系统默认");
        assert_eq!(device_row_label(&devices, rows[2]), "Speaker A");
        assert_eq!(device_row_label(&devices, rows[3]), "麦克风");
        assert_eq!(device_row_label(&devices, rows[5]), "Mic A");
    }

    #[test]
    fn device_popup_height_is_capped_and_scroll_offset_clamps() {
        let devices = AudioDevices {
            speakers: (0..10).map(|i| device(&format!("s{i}"), "S")).collect(),
            microphones: (0..10).map(|i| device(&format!("m{i}"), "M")).collect(),
        };
        let rows = device_popup_rows(&devices);
        assert!(rows.len() > DEVICE_POPUP_MAX_ROWS);
        let visible = device_popup_visible_rows(rows.len());
        assert_eq!(visible, DEVICE_POPUP_MAX_ROWS);

        let max_scroll = rows.len() - visible;
        assert_eq!(clamp_device_scroll(rows.len(), visible, 0), 0);
        assert_eq!(clamp_device_scroll(rows.len(), visible, 3), 3);
        assert_eq!(clamp_device_scroll(rows.len(), visible, 999), max_scroll);
        assert_eq!(
            clamp_device_scroll(3, DEVICE_POPUP_MAX_ROWS, 5),
            0,
            "行数不足时滚动偏移必须归零"
        );
    }

    #[test]
    fn device_option_index_and_id_map_round_trip_with_default() {
        let devices = vec![device("a", "A"), device("b", "B")];
        assert_eq!(device_option_index(&devices, ""), 0);
        assert_eq!(device_option_index(&devices, "   "), 0);
        assert_eq!(device_option_index(&devices, "missing"), 0);
        assert_eq!(device_option_index(&devices, "b"), 2);

        assert_eq!(device_id_at(&devices, 0), "");
        assert_eq!(device_id_at(&devices, 1), "a");
        assert_eq!(device_id_at(&devices, 2), "b");
        assert_eq!(device_id_at(&devices, 9), "");

        for option in 0..=devices.len() {
            assert_eq!(
                device_option_index(&devices, &device_id_at(&devices, option)),
                option,
                "索引 ↔ ID 映射必须可逆"
            );
        }

        assert!(device_id_stale(&devices, "removed"));
        assert!(!device_id_stale(&devices, "a"));
        assert!(!device_id_stale(&devices, ""), "默认项永远有效");
        assert!(!device_id_stale(&[], "a"), "枚举结果为空时不得判定配置失效");
    }
}
