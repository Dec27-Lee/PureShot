//! 录屏键鼠实时提示的状态机与 Windows 低级全局钩子（`WH_KEYBOARD_LL` / `WH_MOUSE_LL`）。
//!
//! 职责边界：
//! - 通过低级钩子实时捕获瞬时按键与鼠标点击（解决旧版 `WM_TIMER` 轮询大量漏键问题）；
//! - 维护防连发重复状态、单独修饰键轻点识别、连续相同按键折叠计数（`×2`/`×3`）及点击波纹队列；
//! - 提供线程安全的只读快照 [`HudSnapshot`] 供实时屏幕浮窗与后台录屏编码线程共用。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use pureshot_core::{PhysicalPoint, PhysicalRect};
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT,
    MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

pub(super) const RIPPLE_LIFETIME_MS: u64 = 480;
pub(super) const KEY_LIFETIME_MS: u64 = 1500;
/// 鼠标轨迹点寿命；超过后从采样队列中淘汰。
pub(super) const TRAIL_LIFETIME_MS: u64 = 500;
/// 轨迹采样最小间隔，避免高频鼠标事件产生过密折线。
pub(super) const TRAIL_SAMPLE_INTERVAL_MS: u64 = 16;
/// 轨迹缓冲上限，超出时丢弃最旧的点。
pub(super) const MAX_TRAIL_POINTS: usize = 128;
const KEY_REPEAT_MERGE_MS: u64 = 1100;
const MAX_VISIBLE_KEYS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClickButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone)]
pub(super) struct ClickRipple {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) button: ClickButton,
    pub(super) created: Instant,
}

/// 一个鼠标轨迹采样点（相对选区左上角的局部坐标）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct TrailPoint {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) created: Instant,
}

#[derive(Debug, Clone)]
pub(super) struct KeyBubble {
    pub(super) base_label: String,
    pub(super) count: u32,
    pub(super) updated: Instant,
}

impl KeyBubble {
    pub(super) fn display_text(&self) -> String {
        if self.count > 1 {
            format!("{} ×{}", self.base_label, self.count)
        } else {
            self.base_label.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct HudCursor {
    pub(super) x: f32,
    pub(super) y: f32,
}

/// 供渲染器消费的一帧不可变 HUD 快照（脱锁渲染，零阻塞钩子与编码线程）。
#[derive(Debug, Clone, Default)]
pub(super) struct HudSnapshot {
    pub(super) ripples: Vec<ClickRipple>,
    pub(super) keys: Vec<KeyBubble>,
    /// 选区内的光标坐标（相对选区左上角）；鼠标高亮关闭或光标在选区外时为 `None`。
    pub(super) cursor: Option<HudCursor>,
    /// 鼠标轨迹采样点（按时间从旧到新）；轨迹关闭时为空。
    pub(super) trail: Vec<TrailPoint>,
}

impl HudSnapshot {
    pub(super) fn is_empty(&self) -> bool {
        self.ripples.is_empty()
            && self.keys.is_empty()
            && self.cursor.is_none()
            && self.trail.is_empty()
    }
}

struct InputHudInner {
    rect: PhysicalRect,
    excluded_rects: [PhysicalRect; 2],
    held_keys: [bool; 256],
    pending_solo_modifier: Option<u16>,
    ripples: Vec<ClickRipple>,
    keys: VecDeque<KeyBubble>,
    cursor: PhysicalPoint,
    cursor_valid: bool,
    trail: VecDeque<TrailPoint>,
    last_trail_at: Option<Instant>,
}

impl InputHudInner {
    fn new(rect: PhysicalRect) -> Self {
        Self {
            rect,
            excluded_rects: [PhysicalRect::default(); 2],
            held_keys: [false; 256],
            pending_solo_modifier: None,
            ripples: Vec::with_capacity(8),
            keys: VecDeque::with_capacity(MAX_VISIBLE_KEYS + 1),
            cursor: PhysicalPoint::new(0, 0),
            cursor_valid: false,
            trail: VecDeque::with_capacity(MAX_TRAIL_POINTS),
            last_trail_at: None,
        }
    }

    fn reset(&mut self) {
        self.held_keys = [false; 256];
        self.pending_solo_modifier = None;
        self.ripples.clear();
        self.keys.clear();
        self.trail.clear();
        self.last_trail_at = None;
    }

    fn prune_expired(&mut self, now: Instant) {
        let ripple_ttl = Duration::from_millis(RIPPLE_LIFETIME_MS);
        let key_ttl = Duration::from_millis(KEY_LIFETIME_MS);
        let trail_ttl = Duration::from_millis(TRAIL_LIFETIME_MS);
        self.ripples
            .retain(|r| now.saturating_duration_since(r.created) < ripple_ttl);
        self.trail
            .retain(|t| now.saturating_duration_since(t.created) < trail_ttl);
        while let Some(front) = self.keys.front() {
            if now.saturating_duration_since(front.updated) >= key_ttl {
                self.keys.pop_front();
            } else {
                break;
            }
        }
    }

    fn push_key_label(&mut self, label: String, now: Instant) {
        self.prune_expired(now);
        if let Some(last) = self.keys.back_mut() {
            if last.base_label == label
                && now.saturating_duration_since(last.updated)
                    <= Duration::from_millis(KEY_REPEAT_MERGE_MS)
            {
                last.count = last.count.saturating_add(1);
                last.updated = now;
                return;
            }
        }
        if self.keys.len() >= MAX_VISIBLE_KEYS {
            self.keys.pop_front();
        }
        self.keys.push_back(KeyBubble {
            base_label: label,
            count: 1,
            updated: now,
        });
    }

    fn on_key_down(
        &mut self,
        vk: u16,
        ctrl: bool,
        alt: bool,
        shift: bool,
        win: bool,
        now: Instant,
    ) {
        let idx = vk as usize;
        if idx >= self.held_keys.len() {
            return;
        }
        if self.held_keys[idx] {
            // 忽略按住不放产生的系统自动重复事件
            return;
        }
        self.held_keys[idx] = true;

        if is_modifier_vk(vk) {
            // 记录单独轻点修饰键；若期间按下其他主键则取消单修饰输出
            self.pending_solo_modifier = Some(vk);
            return;
        }

        self.pending_solo_modifier = None;
        if let Some(label) = format_key_combo(ctrl, alt, shift, win, vk) {
            self.push_key_label(label, now);
        }
    }

    fn on_key_up(&mut self, vk: u16, now: Instant) {
        let idx = vk as usize;
        if idx < self.held_keys.len() {
            self.held_keys[idx] = false;
        }
        if self.pending_solo_modifier == Some(vk) {
            self.pending_solo_modifier = None;
            if let Some(name) = modifier_name(vk) {
                self.push_key_label(name.to_string(), now);
            }
        }
    }

    fn on_mouse_click(&mut self, pt: PhysicalPoint, button: ClickButton, now: Instant) {
        if !self.rect.contains(pt) {
            return;
        }
        if self
            .excluded_rects
            .iter()
            .any(|ex| !ex.is_empty() && ex.contains(pt))
        {
            return;
        }
        self.prune_expired(now);
        self.ripples.push(ClickRipple {
            x: (pt.x - self.rect.x) as f32,
            y: (pt.y - self.rect.y) as f32,
            button,
            created: now,
        });
    }

    fn update_cursor(&mut self, pt: PhysicalPoint) {
        self.cursor = pt;
        self.cursor_valid = true;
    }

    /// 记录一个鼠标轨迹采样点：只保留选区内部、非工具栏/弹层区域，且采样间隔不小于 16ms。
    fn record_trail(&mut self, pt: PhysicalPoint, now: Instant) {
        if !self.rect.contains(pt) {
            return;
        }
        if self
            .excluded_rects
            .iter()
            .any(|ex| !ex.is_empty() && ex.contains(pt))
        {
            return;
        }
        if let Some(last) = self.last_trail_at {
            if now.saturating_duration_since(last) < Duration::from_millis(TRAIL_SAMPLE_INTERVAL_MS)
            {
                return;
            }
        }
        self.last_trail_at = Some(now);
        if self.trail.len() >= MAX_TRAIL_POINTS {
            self.trail.pop_front();
        }
        self.trail.push_back(TrailPoint {
            x: (pt.x - self.rect.x) as f32,
            y: (pt.y - self.rect.y) as f32,
            created: now,
        });
    }

    /// 仅当光标位于选区内部、且不在工具栏/弹层矩形上时返回相对坐标。
    fn cursor_relative(&self) -> Option<HudCursor> {
        if !self.cursor_valid {
            return None;
        }
        let pt = self.cursor;
        if !self.rect.contains(pt) {
            return None;
        }
        if self
            .excluded_rects
            .iter()
            .any(|ex| !ex.is_empty() && ex.contains(pt))
        {
            return None;
        }
        cursor_relative_to(self.rect, pt)
    }
}

/// 将屏幕绝对坐标投影为选区局部坐标；选区外返回 `None`（鼠标高亮不绘制）。
pub(super) fn cursor_relative_to(rect: PhysicalRect, pt: PhysicalPoint) -> Option<HudCursor> {
    rect.contains(pt).then(|| HudCursor {
        x: (pt.x - rect.x) as f32,
        y: (pt.y - rect.y) as f32,
    })
}

/// 线程安全的键鼠 HUD 共享总线，连接低级钩子、实时屏幕浮窗与后台录制线程。
pub(super) struct InputHudShared {
    enabled: AtomicBool,
    mouse_highlight: AtomicBool,
    mouse_trail: AtomicBool,
    click_effect: AtomicBool,
    inner: Mutex<InputHudInner>,
}

impl InputHudShared {
    pub(super) fn new(rect: PhysicalRect, enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(enabled),
            mouse_highlight: AtomicBool::new(false),
            mouse_trail: AtomicBool::new(false),
            // 点击强化默认开启，与配置默认值保持一致。
            click_effect: AtomicBool::new(true),
            inner: Mutex::new(InputHudInner::new(rect)),
        })
    }

    pub(super) fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            self.reset();
        }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// 鼠标高亮独立于键鼠提示开关：任一开启都需要低级鼠标钩子与 HUD 浮窗保持活跃。
    pub(super) fn set_mouse_highlight(&self, enabled: bool) {
        self.mouse_highlight.store(enabled, Ordering::Relaxed);
        if enabled {
            // 两个开关都关闭期间鼠标移动不会被记录，重新开启时以系统光标位置重新对齐。
            if let Ok(mut inner) = self.inner.try_lock() {
                if let Some(pt) = cursor_position() {
                    inner.update_cursor(pt);
                }
            }
        }
    }

    pub(super) fn mouse_highlight_enabled(&self) -> bool {
        self.mouse_highlight.load(Ordering::Relaxed)
    }

    /// 鼠标轨迹独立开关：关闭时立即清空已采样的折线，避免重新开启时闪现旧轨迹。
    pub(super) fn set_mouse_trail(&self, enabled: bool) {
        self.mouse_trail.store(enabled, Ordering::Relaxed);
        if !enabled {
            if let Ok(mut inner) = self.inner.try_lock() {
                inner.trail.clear();
                inner.last_trail_at = None;
            }
        }
    }

    pub(super) fn mouse_trail_enabled(&self) -> bool {
        self.mouse_trail.load(Ordering::Relaxed)
    }

    /// 点击强化开关：关闭后不再记录新波纹，快照也不再输出已有波纹。
    pub(super) fn set_click_effect(&self, enabled: bool) {
        self.click_effect.store(enabled, Ordering::Relaxed);
    }

    pub(super) fn click_effect_enabled(&self) -> bool {
        self.click_effect.load(Ordering::Relaxed)
    }

    /// 键鼠提示、鼠标高亮、鼠标轨迹或点击强化任一开启时，需要采集/渲染 HUD。
    pub(super) fn is_active(&self) -> bool {
        self.is_enabled()
            || self.mouse_highlight_enabled()
            || self.mouse_trail_enabled()
            || self.click_effect_enabled()
    }

    pub(super) fn update_cursor(&self, pt: PhysicalPoint) {
        if let Ok(mut inner) = self.inner.try_lock() {
            inner.update_cursor(pt);
        }
    }

    /// 记录鼠标轨迹采样点（仅在轨迹开启时生效）。
    pub(super) fn push_trail(&self, pt: PhysicalPoint, now: Instant) {
        if !self.mouse_trail_enabled() {
            return;
        }
        if let Ok(mut inner) = self.inner.try_lock() {
            inner.record_trail(pt, now);
        }
    }

    /// 记录一次鼠标点击波纹；仅在点击强化开启时生效（与键鼠提示开关相互独立）。
    pub(super) fn push_click(&self, pt: PhysicalPoint, button: ClickButton, now: Instant) {
        if !self.click_effect_enabled() {
            return;
        }
        if let Ok(mut inner) = self.inner.try_lock() {
            inner.on_mouse_click(pt, button, now);
        }
    }

    pub(super) fn reset(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.reset();
        }
    }

    /// 更新录屏工具栏与弹层的屏幕矩形，避免点击工具栏按钮误触发录屏区域内的鼠标波纹。
    pub(super) fn set_excluded_rects(&self, bar: PhysicalRect, popup: PhysicalRect) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.excluded_rects = [bar, popup];
        }
    }

    pub(super) fn snapshot(&self, now: Instant) -> HudSnapshot {
        let input_hud = self.is_enabled();
        let mouse_highlight = self.mouse_highlight_enabled();
        let mouse_trail = self.mouse_trail_enabled();
        let click_effect = self.click_effect_enabled();
        if !input_hud && !mouse_highlight && !mouse_trail && !click_effect {
            return HudSnapshot::default();
        }
        let Ok(mut inner) = self.inner.lock() else {
            return HudSnapshot::default();
        };
        inner.prune_expired(now);
        HudSnapshot {
            ripples: if click_effect {
                inner.ripples.clone()
            } else {
                Vec::new()
            },
            keys: if input_hud {
                inner.keys.iter().cloned().collect()
            } else {
                Vec::new()
            },
            cursor: if mouse_highlight {
                inner.cursor_relative()
            } else {
                None
            },
            trail: if mouse_trail {
                inner.trail.iter().copied().collect()
            } else {
                Vec::new()
            },
        }
    }

    fn modifier_flags(&self, inner: &InputHudInner) -> (bool, bool, bool, bool) {
        unsafe {
            let ctrl = inner.held_keys[VK_LCONTROL.0 as usize]
                || inner.held_keys[VK_RCONTROL.0 as usize]
                || GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
            let alt = inner.held_keys[VK_LMENU.0 as usize]
                || inner.held_keys[VK_RMENU.0 as usize]
                || GetAsyncKeyState(VK_MENU.0 as i32) < 0;
            let shift = inner.held_keys[VK_LSHIFT.0 as usize]
                || inner.held_keys[VK_RSHIFT.0 as usize]
                || GetAsyncKeyState(VK_SHIFT.0 as i32) < 0;
            let win = inner.held_keys[VK_LWIN.0 as usize]
                || inner.held_keys[VK_RWIN.0 as usize]
                || GetAsyncKeyState(VK_LWIN.0 as i32) < 0
                || GetAsyncKeyState(VK_RWIN.0 as i32) < 0;
            (ctrl, alt, shift, win)
        }
    }
}

static ACTIVE_HUD_SINK: OnceLock<Mutex<Option<Weak<InputHudShared>>>> = OnceLock::new();

/// RAII 低级键盘 + 鼠标全局钩子守卫（随录屏会话自动安装与卸载）。
pub(super) struct LowLevelInputHook {
    kbd_hook: HHOOK,
    mouse_hook: HHOOK,
}

impl LowLevelInputHook {
    pub(super) fn install(shared: &Arc<InputHudShared>) -> Self {
        let slot = ACTIVE_HUD_SINK.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(Arc::downgrade(shared));
        }

        let kbd_hook =
            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) }
                .unwrap_or_default();
        let mouse_hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), None, 0) }
            .unwrap_or_default();

        Self {
            kbd_hook,
            mouse_hook,
        }
    }
}

impl Drop for LowLevelInputHook {
    fn drop(&mut self) {
        unsafe {
            if !self.kbd_hook.is_invalid() {
                let _ = UnhookWindowsHookEx(self.kbd_hook);
            }
            if !self.mouse_hook.is_invalid() {
                let _ = UnhookWindowsHookEx(self.mouse_hook);
            }
        }
        if let Some(slot) = ACTIVE_HUD_SINK.get() {
            if let Ok(mut guard) = slot.lock() {
                *guard = None;
            }
        }
    }
}

fn cursor_position() -> Option<PhysicalPoint> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).ok()? };
    Some(PhysicalPoint::new(pt.x, pt.y))
}

fn with_active_hud(f: impl FnOnce(&Arc<InputHudShared>)) {
    let Some(slot) = ACTIVE_HUD_SINK.get() else {
        return;
    };
    let shared = slot
        .try_lock()
        .ok()
        .and_then(|guard| guard.as_ref().and_then(Weak::upgrade));
    if let Some(s) = shared {
        if s.is_active() {
            f(&s);
        }
    }
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let msg = wparam.0 as u32;
        if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP) {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let vk = kb.vkCode as u16;
            with_active_hud(|shared| {
                if !shared.is_enabled() {
                    return;
                }
                if let Ok(mut inner) = shared.inner.try_lock() {
                    let now = Instant::now();
                    if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) {
                        let (ctrl, alt, shift, win) = shared.modifier_flags(&inner);
                        inner.on_key_down(vk, ctrl, alt, shift, win, now);
                    } else {
                        inner.on_key_up(vk, now);
                    }
                }
            });
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let msg = wparam.0 as u32;
        let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        let pt = PhysicalPoint::new(ms.pt.x, ms.pt.y);
        if msg == WM_MOUSEMOVE {
            // 光标跟随（高亮）与轨迹采样都只在 HUD 活跃时进行，空闲时不加锁。
            with_active_hud(|shared| {
                let now = Instant::now();
                shared.update_cursor(pt);
                if shared.mouse_trail_enabled() {
                    shared.push_trail(pt, now);
                }
            });
        } else {
            let button = match msg {
                WM_LBUTTONDOWN => Some(ClickButton::Left),
                WM_RBUTTONDOWN => Some(ClickButton::Right),
                WM_MBUTTONDOWN => Some(ClickButton::Middle),
                _ => None,
            };
            if let Some(btn) = button {
                with_active_hud(|shared| shared.push_click(pt, btn, Instant::now()));
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

#[inline]
const fn is_modifier_vk(vk: u16) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

#[inline]
const fn modifier_name(vk: u16) -> Option<&'static str> {
    match vk {
        0x10 | 0xA0 | 0xA1 => Some("Shift"),
        0x11 | 0xA2 | 0xA3 => Some("Ctrl"),
        0x12 | 0xA4 | 0xA5 => Some("Alt"),
        0x5B | 0x5C => Some("Win"),
        _ => None,
    }
}

/// 将虚拟键码与修饰键组合格式化为易读按键标签（覆盖字母、数字、F1–F24、小键盘、标点与导航键）。
pub(super) fn format_key_combo(
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    vk: u16,
) -> Option<String> {
    let key = format_primary_vk(vk)?;
    let mut parts = Vec::with_capacity(5);
    if win {
        parts.push("Win");
    }
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    parts.push(&key);
    Some(parts.join(" + "))
}

fn format_primary_vk(vk: u16) -> Option<String> {
    let fixed: Option<&'static str> = match vk {
        0x08 => Some("Backspace"),
        0x09 => Some("Tab"),
        0x0D => Some("Enter"),
        0x13 => Some("Pause"),
        0x14 => Some("Caps"),
        0x1B => Some("Esc"),
        0x20 => Some("Space"),
        0x21 => Some("PgUp"),
        0x22 => Some("PgDn"),
        0x23 => Some("End"),
        0x24 => Some("Home"),
        0x25 => Some("←"),
        0x26 => Some("↑"),
        0x27 => Some("→"),
        0x28 => Some("↓"),
        0x2C => Some("PrtSc"),
        0x2D => Some("Ins"),
        0x2E => Some("Del"),
        0x6A => Some("Num*"),
        0x6B => Some("Num+"),
        0x6D => Some("Num-"),
        0x6E => Some("Num."),
        0x6F => Some("Num/"),
        0x90 => Some("NumLock"),
        0x91 => Some("ScrLock"),
        0xBA => Some(";"),
        0xBB => Some("="),
        0xBC => Some(","),
        0xBD => Some("-"),
        0xBE => Some("."),
        0xBF => Some("/"),
        0xC0 => Some("`"),
        0xDB => Some("["),
        0xDC => Some("\\"),
        0xDD => Some("]"),
        0xDE => Some("'"),
        _ => None,
    };
    if let Some(s) = fixed {
        return Some(s.to_string());
    }
    match vk {
        0x30..=0x39 | 0x41..=0x5A => Some((vk as u8 as char).to_string()),
        0x60..=0x69 => Some(format!("Num{}", vk - 0x60)),
        0x70..=0x87 => Some(format!("F{}", vk - 0x70 + 1)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_combos_oem_punctuation_and_numpad() {
        assert_eq!(
            format_key_combo(true, false, true, false, b'S' as u16).as_deref(),
            Some("Ctrl + Shift + S")
        );
        assert_eq!(
            format_key_combo(false, false, false, true, b'D' as u16).as_deref(),
            Some("Win + D")
        );
        assert_eq!(
            format_key_combo(false, false, false, false, 0xBF).as_deref(),
            Some("/")
        );
        assert_eq!(
            format_key_combo(false, false, false, false, 0x65).as_deref(),
            Some("Num5")
        );
    }

    #[test]
    fn collapses_repeated_taps_and_supports_solo_modifier() {
        let mut st = InputHudInner::new(PhysicalRect::new(0, 0, 800, 600));
        let t0 = Instant::now();

        // 连续两次敲击 Ctrl + C 合并为 ×2
        st.on_key_down(b'C' as u16, true, false, false, false, t0);
        st.on_key_up(b'C' as u16, t0 + Duration::from_millis(40));
        st.on_key_down(
            b'C' as u16,
            true,
            false,
            false,
            false,
            t0 + Duration::from_millis(120),
        );
        st.on_key_up(b'C' as u16, t0 + Duration::from_millis(160));
        assert_eq!(st.keys.len(), 1);
        assert_eq!(st.keys[0].display_text(), "Ctrl + C ×2");

        // 单独轻点 Win 键松开后输出 Win
        st.on_key_down(
            VK_LWIN.0,
            false,
            false,
            false,
            true,
            t0 + Duration::from_millis(200),
        );
        st.on_key_up(VK_LWIN.0, t0 + Duration::from_millis(250));
        assert_eq!(st.keys.len(), 2);
        assert_eq!(st.keys[1].display_text(), "Win");

        // 组合键期间按下修饰键不额外输出单修饰气泡
        st.on_key_down(
            VK_LCONTROL.0,
            true,
            false,
            false,
            false,
            t0 + Duration::from_millis(300),
        );
        st.on_key_down(
            b'V' as u16,
            true,
            false,
            false,
            false,
            t0 + Duration::from_millis(320),
        );
        st.on_key_up(b'V' as u16, t0 + Duration::from_millis(350));
        st.on_key_up(VK_LCONTROL.0, t0 + Duration::from_millis(380));
        assert_eq!(st.keys.len(), 3);
        assert_eq!(st.keys[2].display_text(), "Ctrl + V");
    }

    #[test]
    fn filters_mouse_clicks_outside_rect_or_inside_excluded_toolbar() {
        let mut st = InputHudInner::new(PhysicalRect::new(100, 100, 400, 300));
        st.excluded_rects[0] = PhysicalRect::new(120, 120, 200, 40);
        let now = Instant::now();

        st.on_mouse_click(PhysicalPoint::new(50, 50), ClickButton::Left, now);
        st.on_mouse_click(PhysicalPoint::new(150, 135), ClickButton::Left, now);
        assert!(st.ripples.is_empty());

        st.on_mouse_click(PhysicalPoint::new(260, 240), ClickButton::Right, now);
        assert_eq!(st.ripples.len(), 1);
        assert_eq!(st.ripples[0].button, ClickButton::Right);
        assert_eq!(st.ripples[0].x, 160.0);
        assert_eq!(st.ripples[0].y, 140.0);
    }

    #[test]
    fn cursor_is_projected_into_selection_rect_only() {
        let rect = PhysicalRect::new(100, 100, 400, 300);
        let inside = cursor_relative_to(rect, PhysicalPoint::new(150, 130)).unwrap();
        assert_eq!((inside.x, inside.y), (50.0, 30.0));
        assert_eq!(
            cursor_relative_to(rect, PhysicalPoint::new(100, 100)).map(|c| (c.x, c.y)),
            Some((0.0, 0.0))
        );
        assert_eq!(
            cursor_relative_to(rect, PhysicalPoint::new(99, 130)),
            None,
            "选区左侧外不绘制"
        );
        assert_eq!(
            cursor_relative_to(rect, PhysicalPoint::new(500, 130)),
            None,
            "选区右侧外不绘制"
        );
        assert_eq!(
            cursor_relative_to(rect, PhysicalPoint::new(150, 400)),
            None,
            "选区下方外不绘制"
        );
    }

    #[test]
    fn mouse_highlight_alone_keeps_hud_bus_active_without_keys_or_ripples() {
        let rect = PhysicalRect::new(0, 0, 400, 300);
        let shared = InputHudShared::new(rect, false);
        // 本用例只验证高亮开关，先关掉默认开启的点击强化。
        shared.set_click_effect(false);
        assert!(!shared.is_active());
        shared.set_mouse_highlight(true);
        assert!(shared.is_active(), "仅鼠标高亮开启时 HUD 总线仍需活跃");
        assert!(!shared.is_enabled(), "键鼠提示开关语义不被高亮改写");

        let snap = shared.snapshot(Instant::now());
        assert!(snap.ripples.is_empty());
        assert!(snap.keys.is_empty());

        shared.set_mouse_highlight(false);
        assert!(!shared.is_active());
        assert!(shared.snapshot(Instant::now()).is_empty());
    }

    #[test]
    fn trail_sampling_respects_16ms_interval_and_128_point_cap() {
        let mut st = InputHudInner::new(PhysicalRect::new(100, 100, 400, 300));
        let t0 = Instant::now();
        st.record_trail(PhysicalPoint::new(110, 110), t0);
        st.record_trail(PhysicalPoint::new(120, 120), t0 + Duration::from_millis(8));
        assert_eq!(st.trail.len(), 1, "小于 16ms 的采样必须丢弃");
        st.record_trail(PhysicalPoint::new(130, 130), t0 + Duration::from_millis(16));
        assert_eq!(st.trail.len(), 2);
        assert_eq!((st.trail[1].x, st.trail[1].y), (30.0, 30.0));

        for i in 0..200u64 {
            let at = t0 + Duration::from_millis(32 + i * 16);
            st.record_trail(
                PhysicalPoint::new(110 + i as i32 % 50, 120 + i as i32 % 40),
                at,
            );
        }
        assert_eq!(st.trail.len(), MAX_TRAIL_POINTS, "轨迹缓冲必须封顶");
        assert_eq!(
            st.trail.back().map(|p| p.created),
            Some(t0 + Duration::from_millis(32 + 199 * 16)),
            "超出上限时必须丢弃最旧的点"
        );
    }

    #[test]
    fn trail_skips_outside_excluded_and_expired_points() {
        let rect = PhysicalRect::new(100, 100, 400, 300);
        let t0 = Instant::now();
        let mut st = InputHudInner::new(rect);
        st.record_trail(PhysicalPoint::new(50, 50), t0);
        assert!(st.trail.is_empty(), "选区外不记录轨迹");

        st.excluded_rects[0] = PhysicalRect::new(120, 120, 200, 40);
        st.record_trail(PhysicalPoint::new(150, 135), t0 + Duration::from_millis(16));
        assert!(st.trail.is_empty(), "工具栏/弹层区域不记录轨迹");

        st.record_trail(PhysicalPoint::new(260, 240), t0 + Duration::from_millis(32));
        assert_eq!(st.trail.len(), 1);
        st.prune_expired(t0 + Duration::from_millis(TRAIL_LIFETIME_MS + 32 + 1));
        assert!(st.trail.is_empty(), "超过寿命的轨迹点必须清理");
    }

    #[test]
    fn trail_switch_controls_snapshot_and_is_empty() {
        let rect = PhysicalRect::new(100, 100, 400, 300);
        let t0 = Instant::now();
        let shared = InputHudShared::new(rect, false);
        // 本用例只验证轨迹开关，先关掉默认开启的点击强化。
        shared.set_click_effect(false);
        assert!(!shared.is_active());
        shared.set_mouse_trail(true);
        assert!(shared.is_active(), "仅轨迹开启时 HUD 总线仍需活跃");

        shared.push_trail(PhysicalPoint::new(200, 200), t0);
        let snap = shared.snapshot(t0);
        assert_eq!(snap.trail.len(), 1);
        assert!(
            !snap.is_empty(),
            "只有轨迹时快照也不能视为空，否则烧录与浮窗都会跳过绘制"
        );

        shared.set_mouse_trail(false);
        shared.push_trail(PhysicalPoint::new(210, 210), t0 + Duration::from_millis(20));
        let snap = shared.snapshot(t0 + Duration::from_millis(20));
        assert!(snap.trail.is_empty(), "关闭轨迹后不得再记录采样点");
        assert!(snap.is_empty());
    }

    #[test]
    fn click_effect_switch_gates_recording_and_snapshot_ripples() {
        let rect = PhysicalRect::new(0, 0, 400, 300);
        let now = Instant::now();
        let shared = InputHudShared::new(rect, true);
        assert!(shared.click_effect_enabled(), "点击强化默认开启");

        shared.set_click_effect(false);
        shared.push_click(PhysicalPoint::new(200, 150), ClickButton::Left, now);
        assert!(shared.snapshot(now).ripples.is_empty(), "关闭时不记录波纹");

        shared.set_click_effect(true);
        shared.push_click(PhysicalPoint::new(200, 150), ClickButton::Left, now);
        assert_eq!(shared.snapshot(now).ripples.len(), 1);

        shared.set_click_effect(false);
        assert!(
            shared.snapshot(now).ripples.is_empty(),
            "运行中关闭点击强化后已有波纹也不再渲染"
        );

        shared.set_enabled(false);
        shared.set_click_effect(true);
        shared.push_click(PhysicalPoint::new(200, 150), ClickButton::Left, now);
        assert_eq!(
            shared.snapshot(now).ripples.len(),
            1,
            "点击强化独立于键鼠提示：键鼠提示关闭时也应记录波纹"
        );
        assert!(
            shared.snapshot(now).keys.is_empty(),
            "键鼠提示关闭时不输出按键提示"
        );
    }
}
