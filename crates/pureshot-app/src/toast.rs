//! 轻量级非阻塞桌面完成提示浮窗（Toast）。
//!
//! 替代阻塞式系统 `MessageBoxW`，在触发操作所在屏幕的工作区中央弹出与 PureShot 统一风格的白底圆角通知卡片：
//! - 支持自动定时消失（4.5 秒）、鼠标悬停暂停倒计时以及右上角显式关闭按钮；
//! - 关联保存路径或动作时，左键单击卡片触发对应操作，点击关闭按钮、右键或超时即可关闭。

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::time::{Duration, Instant};

use pureshot_core::PhysicalRect;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MonitorFromWindow,
    HDC, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetSystemMetrics, KillTimer,
    PostMessageW, RegisterClassW, SetTimer, ShowWindow, SystemParametersInfoW, CS_HREDRAW,
    CS_VREDRAW, HTTRANSPARENT, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SW_SHOWNOACTIVATE,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEMOVE,
    WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::floating_ui::{
    apply_cursor, apply_rounded_window_region, blit_surface_with_texts, mouse_point,
    track_mouse_leave, window_scale_factor, CursorKind, WM_MOUSELEAVE,
};
use crate::icons::{draw_checkmark_icon, draw_toolbar_icon_sized};
use crate::render::Surface;
use crate::session::ToolbarAction;
use crate::text::{measure_text_width, FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    ACCENT, ACCENT_ON_DARK, CONTROL_BORDER, DANGER, FEEDBACK_BG, SUCCESS_GREEN, TEXT_MUTED,
    TOOLBAR_BORDER, TOOLBAR_HOVER, TOOLBAR_ICON, WHITE,
};

const TOAST_CLASS: windows::core::PCWSTR = w!("PureShot.FloatingToastWindow");
const TIMER_DISMISS: usize = 1;
const DISMISS_MS: u32 = 4500;
static REGISTER_TOAST: Once = Once::new();

#[derive(Clone)]
enum ToastAction {
    None,
    RevealFile(PathBuf),
    PostMessage { hwnd: isize, msg: u32 },
}

/// 通知卡片左侧状态图标：成功绿勾、信息蓝 i、失败红叉。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastTone {
    Success,
    Info,
    Error,
}

impl ToastAction {
    fn is_clickable(&self) -> bool {
        !matches!(self, Self::None)
    }
}

struct ToastState {
    hwnd: HWND,
    width: i32,
    height: i32,
    scale: f32,
    title: String,
    subtitle: String,
    tone: ToastTone,
    action: ToastAction,
    fonts: FontSet,
    bgra: Vec<u8>,
    hovered: bool,
    close_hovered: bool,
    tracking: bool,
    /// 创建时的明暗主题（深色下使用深色卡片）。
    dark: bool,
}

/// 通知卡片右侧关闭按钮（垂直居中，与单行文本同一视觉中线）。
fn close_button_rect(width: i32, height: i32, scale: f32) -> PhysicalRect {
    let sz = (20.0 * scale).round() as i32;
    let margin = (10.0 * scale).round() as i32;
    PhysicalRect::new(
        (width - sz - margin).max(0),
        ((height - sz) / 2).max(0),
        sz as u32,
        sz as u32,
    )
}

/// 通知气泡配色：跟随设置中心的明暗主题，深色下用深色卡片而不是刺眼的白底。
struct ToastColors {
    bg: pureshot_core::Rgba,
    border: pureshot_core::Rgba,
    text: pureshot_core::Rgba,
    muted: pureshot_core::Rgba,
    close_bg: pureshot_core::Rgba,
    close_border: pureshot_core::Rgba,
    close_fg: pureshot_core::Rgba,
}

/// 紧凑气泡宽度：按文字像素宽度自适应，限制在 220–420dp；高度单行 44dp、双行 56dp。
fn toast_size(scale: f32, title: &str, subtitle: &str) -> (i32, i32) {
    let title_px = measure_text_width(title, TextStyle::UiLabel, scale);
    let sub_px = if subtitle.is_empty() {
        0.0
    } else {
        measure_text_width(subtitle, TextStyle::UiCaption, scale)
    };
    let content_px = title_px.max(sub_px).ceil() as i32;
    let chrome_px = (84.0 * scale).round() as i32;
    let min_w = (220.0 * scale).round() as i32;
    let max_w = (420.0 * scale).round() as i32;
    let width = (content_px + chrome_px).clamp(min_w, max_w);
    let height = ((if subtitle.is_empty() { 44.0 } else { 56.0 }) * scale).round() as i32;
    (width, height)
}

fn toast_dark_mode() -> bool {
    let cfg = crate::config::AppConfig::load();
    crate::ui_theme::resolve_dark(crate::ui_theme::ThemeMode::from_key(&cfg.ui_theme))
}

fn toast_colors(dark: bool) -> ToastColors {
    if dark {
        ToastColors {
            bg: pureshot_core::Rgba::new(0x2B, 0x2B, 0x2E, 0xFF),
            border: pureshot_core::Rgba::new(0xFF, 0xFF, 0xFF, 0x1C),
            text: pureshot_core::Rgba::new(0xEC, 0xEC, 0xEF, 0xFF),
            muted: pureshot_core::Rgba::new(0xA6, 0xA6, 0xAE, 0xFF),
            close_bg: pureshot_core::Rgba::new(0x1B, 0x1B, 0x1F, 0xFF),
            close_border: pureshot_core::Rgba::new(0xFF, 0xFF, 0xFF, 0x22),
            close_fg: pureshot_core::Rgba::new(0xDA, 0xDA, 0xDF, 0xFF),
        }
    } else {
        ToastColors {
            bg: WHITE,
            border: TOOLBAR_BORDER,
            text: TOOLBAR_ICON,
            muted: TEXT_MUTED,
            close_bg: TOOLBAR_HOVER,
            close_border: CONTROL_BORDER,
            close_fg: TEXT_MUTED,
        }
    }
}

thread_local! {
    static ACTIVE_TOAST: RefCell<Option<ToastState>> = const { RefCell::new(None) };
}

/// 关闭当前正在显示的桌面提示卡片（如有），返回是否真的关掉了一张。
pub fn close_toast() -> bool {
    let old = ACTIVE_TOAST.with(|slot| slot.borrow_mut().take());
    if let Some(st) = old {
        unsafe {
            let _ = KillTimer(st.hwnd, TIMER_DISMISS);
            let _ = DestroyWindow(st.hwnd);
        }
        true
    } else {
        false
    }
}

/// 在触发操作所在屏幕的工作区中央弹出非阻塞通知卡片；若提供 `reveal_path`，点击卡片可在资源管理器中选中文件。
pub fn show_toast(title: String, subtitle: String, reveal_path: Option<PathBuf>) {
    let action = match reveal_path {
        Some(p) => ToastAction::RevealFile(p),
        None => ToastAction::None,
    };
    show_toast_with_action(title, subtitle, action, DISMISS_MS, ToastTone::Success);
}

/// 在触发操作所在屏幕中央弹出可点击触发主控制器消息的提示卡片（例如发现新版本，点击直达设置更新页）。
pub fn show_action_toast(title: String, subtitle: String, target_hwnd: HWND, msg: u32) {
    show_toast_with_action(
        title,
        subtitle,
        ToastAction::PostMessage {
            hwnd: target_hwnd.0 as isize,
            msg,
        },
        6500,
        ToastTone::Info,
    );
}

/// 弹出单行通知卡片（无副标题）；`tone` 决定左侧状态图标。
pub fn show_message(text: String, tone: ToastTone) {
    show_message_ms(text, tone, 3500);
}

/// 同 [`show_message`]，可指定停留时长。
pub fn show_message_ms(text: String, tone: ToastTone, ms: u32) {
    show_toast_positioned(text, String::new(), ToastAction::None, ms, None, tone);
}

/// 以指定窗口所在屏幕为落点，在屏幕工作区中央弹出通知卡片，用于窗口内的操作反馈。
pub fn show_message_for_window(owner: HWND, text: String, tone: ToastTone) {
    show_toast_positioned(
        text,
        String::new(),
        ToastAction::None,
        3500,
        Some(owner),
        tone,
    );
}

fn show_toast_with_action(
    title: String,
    subtitle: String,
    action: ToastAction,
    dismiss_ms: u32,
    tone: ToastTone,
) {
    show_toast_positioned(title, subtitle, action, dismiss_ms, None, tone);
}

fn show_toast_positioned(
    title: String,
    subtitle: String,
    action: ToastAction,
    dismiss_ms: u32,
    anchor: Option<HWND>,
    tone: ToastTone,
) {
    close_toast();

    let Ok(hinstance) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    REGISTER_TOAST.call_once(|| {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(toast_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: TOAST_CLASS,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
    });

    let (work, scale) = toast_target_area(anchor);
    let (width, height) = toast_size(scale, &title, &subtitle);
    let dark = toast_dark_mode();
    let (x, y) = centered_toast_pos(work, width, height);

    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            TOAST_CLASS,
            w!("PureShot 通知"),
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            hinstance,
            None,
        )
    }) else {
        return;
    };

    let radius = (10.0 * scale).round() as i32;
    apply_rounded_window_region(hwnd, width, height, radius);
    // 参考图的通知没有 DWM 灰色描边，这里统一关掉，边框由卡片自绘。
    unsafe {
        let none = windows::Win32::Graphics::Dwm::DWMWA_COLOR_NONE;
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_BORDER_COLOR,
            &none as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }

    let state = ToastState {
        hwnd,
        width,
        height,
        scale,
        title,
        subtitle,
        tone,
        action,
        fonts: FontSet::new(scale),
        bgra: vec![0u8; (width as usize) * (height as usize) * 4],
        hovered: false,
        close_hovered: false,
        tracking: false,
        dark,
    };
    ACTIVE_TOAST.with(|slot| *slot.borrow_mut() = Some(state));

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(hwnd, None, false);
        SetTimer(hwnd, TIMER_DISMISS, dismiss_ms, None);
    }
}

fn work_area_for_window(hwnd: HWND) -> RECT {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        info.rcWork
    } else {
        primary_work_area()
    }
}

fn primary_work_area() -> RECT {
    let mut rc = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut rc as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if ok && rc.right > rc.left && rc.bottom > rc.top {
        rc
    } else {
        RECT {
            left: 0,
            top: 0,
            right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
            bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
        }
    }
}

/// 通知卡片落点：优先操作窗口所在显示器，其次鼠标所在显示器，最后主屏；一律取该屏工作区。
fn toast_target_area(anchor: Option<HWND>) -> (RECT, f32) {
    if let Some(owner) = anchor {
        return (work_area_for_window(owner), window_scale_factor(owner));
    }
    let mut cursor = POINT::default();
    if unsafe { GetCursorPos(&mut cursor) }.is_ok() {
        let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool()
            && info.rcWork.right > info.rcWork.left
            && info.rcWork.bottom > info.rcWork.top
        {
            let scale = cursor_monitor()
                .map(|(_, scale)| scale)
                .unwrap_or_else(|| window_scale_factor(HWND::default()));
            return (info.rcWork, scale);
        }
    }
    (primary_work_area(), window_scale_factor(HWND::default()))
}

/// 工作区正中位置；卡片大于工作区时贴左上角，避免出现负坐标。
fn centered_toast_pos(work: RECT, width: i32, height: i32) -> (i32, i32) {
    let x = work.left + ((work.right - work.left) - width) / 2;
    let y = work.top + ((work.bottom - work.top) - height) / 2;
    (x.max(work.left), y.max(work.top))
}

fn reveal_in_explorer(path: &Path) {
    let mut arg = String::from("/select,");
    arg.push_str(&path.to_string_lossy());
    let _ = Command::new("explorer.exe").arg(arg).spawn();
}

fn render_toast(st: &mut ToastState, hdc: HDC) {
    let w = st.width;
    let h = st.height;
    let s = st.scale;
    let colors = toast_colors(st.dark);
    let radius = 10.0 * s;
    let full = PhysicalRect::new(0, 0, w as u32, h as u32);
    let clickable = st.action.is_clickable();
    let action_hovered = st.hovered && !st.close_hovered && clickable;
    let border_color = if action_hovered {
        ACCENT
    } else {
        colors.border
    };
    let close_rect = close_button_rect(w, h, s);

    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);
        surface.fill_rect(0, 0, w, h, colors.bg);
        surface.fill_rounded_rect(full, radius, colors.bg);
        surface.stroke_rounded_rect(full, radius, (1.0 * s).max(1.0), border_color);

        // 20dp 状态徽标，与参考图的紧凑气泡一致。
        let badge_d = 20.0 * s;
        let bx = 16.0 * s + badge_d * 0.5;
        let by = h as f32 * 0.5;
        match st.action {
            ToastAction::PostMessage { .. } => {
                surface.fill_circle(
                    bx,
                    by,
                    badge_d * 0.5,
                    pureshot_core::Rgba::new(0x25, 0x89, 0xFF, 0x30),
                );
                let aw = 1.4 * s;
                let top_y = by - 4.2 * s;
                let bot_y = by + 4.2 * s;
                surface.draw_line_aa(bx, bot_y, bx, top_y, aw, ACCENT);
                surface.draw_line_aa(bx, top_y, bx - 3.2 * s, top_y + 3.2 * s, aw, ACCENT);
                surface.draw_line_aa(bx, top_y, bx + 3.2 * s, top_y + 3.2 * s, aw, ACCENT);
                surface.fill_circle(
                    bx + badge_d * 0.34,
                    by - badge_d * 0.34,
                    2.8 * s,
                    pureshot_core::Rgba::new(0xEF, 0x44, 0x44, 0xFF),
                );
            }
            _ => {
                let badge_color = match st.tone {
                    ToastTone::Success => SUCCESS_GREEN,
                    ToastTone::Info => ACCENT,
                    ToastTone::Error => DANGER,
                };
                surface.fill_circle(bx, by, badge_d * 0.5, badge_color);
                match st.tone {
                    ToastTone::Success => {
                        draw_checkmark_icon(&mut surface, bx, by, 9.5 * s, WHITE);
                    }
                    ToastTone::Error => {
                        draw_toolbar_icon_sized(
                            &mut surface,
                            ToolbarAction::Cancel,
                            bx,
                            by,
                            9.0 * s,
                            WHITE,
                        );
                    }
                    ToastTone::Info => {
                        surface.fill_circle(bx, by - 3.0 * s, 1.2 * s, WHITE);
                        surface.fill_rounded_rect(
                            PhysicalRect::new(
                                (bx - 0.8 * s).round() as i32,
                                (by - 0.4 * s).round() as i32,
                                (1.6 * s).round().max(1.0) as u32,
                                (4.0 * s).round().max(1.0) as u32,
                            ),
                            0.8 * s,
                            WHITE,
                        );
                    }
                }
            }
        }

        let close_cx = close_rect.x as f32 + close_rect.width as f32 * 0.5;
        let close_cy = close_rect.y as f32 + close_rect.height as f32 * 0.5;
        let close_r = close_rect.width as f32 * 0.5;
        let (close_bg, close_border, close_fg) = if st.close_hovered {
            (ACCENT, ACCENT, WHITE)
        } else {
            (colors.close_bg, colors.close_border, colors.close_fg)
        };
        surface.fill_circle(close_cx, close_cy, close_r, close_bg);
        surface.stroke_circle(
            close_cx,
            close_cy,
            (close_r - 0.5 * s).max(1.0),
            (1.0 * s).max(1.0),
            close_border,
        );
        draw_toolbar_icon_sized(
            &mut surface,
            ToolbarAction::Cancel,
            close_cx,
            close_cy,
            10.0 * s,
            close_fg,
        );
    }

    let text_x = (46.0 * s).round() as i32;
    // 关闭按钮垂直居中，两行文字都必须在它左侧收尾，避免副标题压到按钮上。
    let text_w = (close_rect.x - text_x - (8.0 * s).round() as i32).max(40);
    let title_w = text_w;
    let sub_w = text_w;
    let has_subtitle = !st.subtitle.is_empty();
    let title_h = (20.0 * s).round() as i32;
    let title_y = if has_subtitle {
        (7.0 * s).round() as i32
    } else {
        ((h - title_h) / 2).max(0)
    };
    let sub_y = (27.0 * s).round() as i32;
    let sub_h = (17.0 * s).round() as i32;

    let sub_color = if action_hovered { ACCENT } else { colors.muted };

    let mut texts = vec![TextRun {
        x: text_x,
        y: title_y,
        width: title_w,
        height: title_h,
        text: st.title.clone(),
        style: TextStyle::UiLabel,
        align: TextAlign::LeftEllipsis,
        color: colors.text,
    }];
    if has_subtitle {
        texts.push(TextRun {
            x: text_x,
            y: sub_y,
            width: sub_w,
            height: sub_h,
            text: st.subtitle.clone(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: sub_color,
        });
    }
    blit_surface_with_texts(hdc, w, h, &st.bgra, &st.fonts, &texts);
}

unsafe extern "system" fn toast_wnd_proc(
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
            ACTIVE_TOAST.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    render_toast(st, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            ACTIVE_TOAST.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if !st.tracking {
                        track_mouse_leave(hwnd);
                        st.tracking = true;
                    }
                    let over_close = close_button_rect(st.width, st.height, st.scale).contains(pt);
                    let mut dirty = false;
                    if !st.hovered {
                        st.hovered = true;
                        let _ = KillTimer(hwnd, TIMER_DISMISS);
                        dirty = true;
                    }
                    if st.close_hovered != over_close {
                        st.close_hovered = over_close;
                        dirty = true;
                    }
                    if dirty {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ACTIVE_TOAST.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    st.tracking = false;
                    if st.hovered || st.close_hovered {
                        st.hovered = false;
                        st.close_hovered = false;
                        SetTimer(hwnd, TIMER_DISMISS, 2200, None);
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hand = ACTIVE_TOAST.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|st| st.close_hovered || st.action.is_clickable())
            });
            if apply_cursor(if hand {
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
            let hit_close = ACTIVE_TOAST.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|st| close_button_rect(st.width, st.height, st.scale).contains(pt))
            });
            if hit_close {
                close_toast();
                return LRESULT(0);
            }
            let action = ACTIVE_TOAST
                .with(|slot| slot.borrow().as_ref().map(|st| st.action.clone()))
                .unwrap_or(ToastAction::None);
            close_toast();
            match action {
                ToastAction::RevealFile(p) => reveal_in_explorer(&p),
                ToastAction::PostMessage { hwnd: target, msg } if target != 0 => {
                    let _ = PostMessageW(HWND(target as *mut _), msg, WPARAM(0), LPARAM(0));
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            close_toast();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_DISMISS => {
            close_toast();
            LRESULT(0)
        }
        WM_DESTROY => {
            crate::memory::reclaim_after_transient_close();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

const PILL_CLASS: windows::core::PCWSTR = w!("PureShot.PillToastWindow");
static REGISTER_PILL: Once = Once::new();

struct PillState {
    hwnd: HWND,
    width: i32,
    height: i32,
    scale: f32,
    text: String,
    fonts: FontSet,
    bgra: Vec<u8>,
    deadline: Instant,
    duration: Duration,
}

thread_local! {
    static CAPTURE_DELAY_PILL: RefCell<Option<PillState>> = const { RefCell::new(None) };
}

fn close_pill_in(slot: &'static std::thread::LocalKey<RefCell<Option<PillState>>>) -> bool {
    let old = slot.with(|slot| slot.borrow_mut().take());
    if let Some(st) = old {
        unsafe {
            let _ = DestroyWindow(st.hwnd);
        }
        true
    } else {
        false
    }
}

/// 在鼠标所在屏幕上方显示延迟截图倒计时；这是截图流程内的进度提示，不是通用通知。
pub fn show_capture_delay(deadline: Instant, duration: Duration) {
    close_pill_in(&CAPTURE_DELAY_PILL);
    let Ok(hinstance) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    REGISTER_PILL.call_once(|| {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(pill_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PILL_CLASS,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
    });

    let (work, scale) = capture_feedback_area();
    let width = (224.0 * scale).round() as i32;
    let height = (54.0 * scale).round() as i32;
    let x = work.left + (work.right - work.left - width) / 2;
    let y = work.top + (44.0 * scale).round() as i32;
    let styles = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;

    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            styles,
            PILL_CLASS,
            w!("PureShot 提示"),
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            hinstance,
            None,
        )
    }) else {
        return;
    };

    let radius = (12.0 * scale).round() as i32;
    apply_rounded_window_region(hwnd, width, height, radius.max(1));
    let state = PillState {
        hwnd,
        width,
        height,
        scale,
        text: "延迟截图".into(),
        fonts: FontSet::new(scale),
        bgra: vec![0u8; (width as usize) * (height as usize) * 4],
        deadline,
        duration,
    };
    CAPTURE_DELAY_PILL.with(|slot| *slot.borrow_mut() = Some(state));
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

pub fn refresh_capture_delay() {
    let hwnd = CAPTURE_DELAY_PILL.with(|slot| slot.borrow().as_ref().map(|st| st.hwnd));
    if let Some(hwnd) = hwnd {
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

/// 关闭截图流程的全部浮层（倒计时胶囊与活动提示卡片），避免被截进下一张图。
pub fn hide_capture_feedback() -> bool {
    let pill = close_pill_in(&CAPTURE_DELAY_PILL);
    let toast = close_toast();
    pill || toast
}

fn capture_feedback_area() -> (RECT, f32) {
    if let Some((bounds, scale)) = cursor_monitor() {
        return (
            RECT {
                left: bounds.x,
                top: bounds.y,
                right: bounds.x + bounds.width as i32,
                bottom: bounds.y + bounds.height as i32,
            },
            scale,
        );
    }
    (primary_work_area(), window_scale_factor(HWND::default()))
}

/// 鼠标所在显示器：返回其边界与 DPI 缩放，供通知落点与截图反馈浮层共用。
fn cursor_monitor() -> Option<(PhysicalRect, f32)> {
    let mut cursor = POINT::default();
    unsafe { GetCursorPos(&mut cursor) }.ok()?;
    pureshot_platform::enumerate_monitors()
        .ok()?
        .iter()
        .find(|monitor| {
            let rect = monitor.bounds;
            cursor.x >= rect.x
                && cursor.x < rect.x + rect.width as i32
                && cursor.y >= rect.y
                && cursor.y < rect.y + rect.height as i32
        })
        .map(|monitor| (monitor.bounds, monitor.dpi as f32 / 96.0))
}

/// 立即关闭截图倒计时提示。
pub fn hide_pill() {
    close_pill_in(&CAPTURE_DELAY_PILL);
}

fn render_pill(st: &mut PillState, hdc: HDC) {
    let w = st.width;
    let h = st.height;
    let s = st.scale;
    if st.bgra.len() < (w as usize) * (h as usize) * 4 {
        st.bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    }
    let mut texts = Vec::with_capacity(2);
    let label_h = (21.0 * s).round() as i32;
    let inset = (16.0 * s).round() as i32;
    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);
        let card = PhysicalRect::new(0, 0, w as u32, h as u32);
        surface.fill_rect(0, 0, w, h, FEEDBACK_BG);
        surface.stroke_rounded_rect(card, 12.0 * s, s, CONTROL_BORDER);
        let remaining = st.deadline.saturating_duration_since(Instant::now());
        let fraction = (remaining.as_secs_f32() / st.duration.as_secs_f32()).clamp(0.0, 1.0);
        let bar_y = (35.0 * s).round() as i32;
        let bar_h = (4.0 * s).round().max(1.0) as u32;
        let bar_w = (w - inset * 2) as u32;
        let radius = bar_h as f32 / 2.0;
        surface.fill_rounded_rect(
            PhysicalRect::new(inset, bar_y, bar_w, bar_h),
            radius,
            crate::theme::TOOLBAR_ACTIVE,
        );
        let filled = (bar_w as f32 * fraction).round() as u32;
        if filled > 0 {
            surface.fill_rounded_rect(
                PhysicalRect::new(inset, bar_y, filled, bar_h),
                radius,
                ACCENT,
            );
        }
        let seconds_w = (42.0 * s).round() as i32;
        let seconds_x = w - inset - seconds_w;
        let label_y = (7.0 * s).round() as i32;
        texts.push(TextRun {
            x: inset,
            y: label_y,
            width: seconds_x - inset,
            height: label_h,
            text: st.text.clone(),
            style: TextStyle::UiBodySemibold,
            align: TextAlign::Left,
            color: WHITE,
        });
        texts.push(TextRun {
            x: seconds_x,
            y: label_y,
            width: seconds_w,
            height: label_h,
            text: format!("{} 秒", remaining.as_secs_f32().ceil() as u32),
            style: TextStyle::UiBodySemibold,
            align: TextAlign::Center,
            color: ACCENT_ON_DARK,
        });
    }
    blit_surface_with_texts(hdc, w, h, &st.bgra, &st.fonts, &texts);
}

unsafe extern "system" fn pill_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            CAPTURE_DELAY_PILL.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut().filter(|st| st.hwnd == hwnd) {
                    render_pill(st, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pureshot_core::Rgba;

    #[test]
    fn compact_toast_size_follows_text_and_clamps() {
        for scale in [1.0f32, 1.5, 2.0] {
            let (w_short, h_short) = toast_size(scale, "已保存", "");
            assert_eq!(w_short, (220.0 * scale).round() as i32, "短文本用最小宽度");
            assert_eq!(h_short, (44.0 * scale).round() as i32);
            let (_, h_two) = toast_size(scale, "标题", "副标题");
            assert_eq!(h_two, (56.0 * scale).round() as i32);
            let long = "很长".repeat(80);
            let (w_long, _) = toast_size(scale, &long, "");
            assert_eq!(w_long, (420.0 * scale).round() as i32, "长文本封顶 420dp");
        }
    }

    #[test]
    fn toast_text_meets_contrast_in_both_themes() {
        fn channel(v: u8) -> f32 {
            let c = v as f32 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        fn luminance(c: Rgba) -> f32 {
            0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
        }
        fn contrast(a: Rgba, b: Rgba) -> f32 {
            let (la, lb) = (luminance(a), luminance(b));
            let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
            (hi + 0.05) / (lo + 0.05)
        }
        for dark in [false, true] {
            let c = toast_colors(dark);
            assert!(
                contrast(c.text, c.bg) >= 4.5,
                "dark={dark} 正文对比度不足: {}",
                contrast(c.text, c.bg)
            );
            assert!(
                contrast(c.muted, c.bg) >= 3.0,
                "dark={dark} 副标题对比度不足: {}",
                contrast(c.muted, c.bg)
            );
        }
    }

    #[test]
    fn close_button_stays_inside_compact_toast_and_clear_of_text() {
        for scale in [1.0f32, 1.5, 2.0] {
            let w = (220.0 * scale).round() as i32;
            for h_dp in [44.0f32, 56.0] {
                let h = (h_dp * scale).round() as i32;
                let rc = close_button_rect(w, h, scale);
                assert!(rc.x > 0 && rc.right() < w, "{scale}x{h_dp}: {rc:?}");
                assert!(rc.y > 0 && rc.bottom() < h, "{scale}x{h_dp}: {rc:?}");
                // 文本可用宽度必须为正，且关闭按钮不侵入左侧图标与文字区。
                assert!(rc.x > (46.0 * scale) as i32);
            }
        }
    }

    #[test]
    fn centered_toast_pos_centers_and_clamps_oversized_card() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(centered_toast_pos(work, 220, 44), (850, 498));
        // 副屏负坐标同样居中，而不是回到主屏。
        let left_monitor = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        assert_eq!(centered_toast_pos(left_monitor, 220, 44), (-1070, 498));
        // 卡片大于工作区时贴左上角，不产生负偏移。
        let small = RECT {
            left: 0,
            top: 0,
            right: 200,
            bottom: 40,
        };
        assert_eq!(centered_toast_pos(small, 420, 56), (0, 0));
    }

    #[test]
    fn pill_text_on_dark_background_meets_contrast() {
        fn channel(v: u8) -> f32 {
            let c = v as f32 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        fn luminance(c: Rgba) -> f32 {
            0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
        }
        fn contrast(a: Rgba, b: Rgba) -> f32 {
            let (la, lb) = (luminance(a), luminance(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        }
        // pill 提示使用近黑深色底：正文必须白字，倒计时秒数用深底高亮蓝。
        assert!(contrast(WHITE, FEEDBACK_BG) >= 4.5);
        assert!(contrast(ACCENT_ON_DARK, FEEDBACK_BG) >= 3.0);
        // 旧深灰文字在深底上对比不足，锁住这次修复。
        assert!(contrast(TOOLBAR_ICON, FEEDBACK_BG) < 4.5);
    }
}
