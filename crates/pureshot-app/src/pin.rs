//! 桌面悬浮贴图窗口模块。
//!
//! 采用 Win32 逐像素透明分层窗口（`UpdateLayeredWindow` + 预乘 BGRA）渲染：
//! - 默认采用紧贴截图边缘的 `1px` 主题色边框和柔和光晕，
//!   零多余白边留白，在深色代码编辑器与浅色网页上均能清晰浮出原画面，
//!   同时保证复制/保存/OCR/二次标注始终输出 100% 原始像素；
//! - 支持滚轮平滑缩放（20%–500%）、右键菜单或 `Ctrl+滚轮` 调透明度、右键旋转/镜像/折叠/置顶/鼠标穿透，
//!   以及与设置中心联动的「外观风格 / 双击行为 / 默认置顶」偏好配置。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::Once;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pureshot_core::{CapturedFrame, PhysicalPoint, PhysicalRect, PngCompressionLevel, Rgba};
use pureshot_platform::{
    read_clipboard_content, save_frame_to_path, save_image_with_dialog_named,
    write_files_to_clipboard, write_image_to_clipboard, write_text_to_clipboard, ClipboardContent,
    ImageFileFormat,
};
use tracing::{error, info, warn};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DeleteDC, DeleteObject, FillRect,
    GetDC, GetMonitorInfoW, MonitorFromRect, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HDC, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, GetWindowLongPtrW, GetWindowLongW, GetWindowRect, IsWindow, IsWindowVisible,
    LoadCursorW, PostMessageW, RegisterClassW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowLongW, SetWindowPos, ShowWindow, SystemParametersInfoW,
    TrackPopupMenu, UpdateLayeredWindow, CS_DBLCLKS, GWLP_USERDATA, GWL_EXSTYLE, HMENU, HTCAPTION,
    HTCLIENT, HTTRANSPARENT, HWND_NOTOPMOST, HWND_TOPMOST, IDC_SIZEALL, MF_CHECKED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SW_HIDE, SW_SHOW, SW_SHOWNA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, ULW_ALPHA, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY,
    WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::floating_ui::{track_mouse_leave, WM_MOUSELEAVE};
use crate::text::{draw_multiline_text, measure_multiline_text};
use crate::theme::{ACCENT, ACCENT_ON_DARK, FLOATING_BG, TEXT_HINT, TEXT_SECONDARY, TOOLBAR_ICON};

pub const WM_PIN_ANNOTATE: u32 = WM_USER + 205;

const PIN_CLASS: PCWSTR = w!("PureShot.PinWindow");
const THUMBNAIL_MAX_PX: i32 = 84;
/// 拖动贴图靠近所在屏幕工作区顶边多少物理像素内触发顶部收起。
const DOCK_TOP_THRESHOLD_PX: i32 = 12;
/// 顶部收起窄条的逻辑尺寸（物理像素）。
const DOCK_BAR_WIDTH: i32 = 220;
const DOCK_BAR_HEIGHT: i32 = 28;
/// 从顶部收起恢复后的短暂时间内吞掉双击动作，避免单击恢复被识别为双击关闭贴图。
const DOCK_UNDOCK_DBLCLICK_GUARD_MS: u64 = 500;
const DOCK_BAR_LABEL: &str = "贴图已收起 · 单击展开";

const PIN_INDEX_HEADER: &str = "# PureShot pins v1";
const CLOSED_INDEX_HEADER: &str = "# PureShot closed pins v1";
const PIN_INDEX_FILE: &str = "index.tsv";
const CLOSED_DIR_NAME: &str = "closed";
const MAX_ACTIVE_PIN_DISK_BYTES: u64 = 100 * 1024 * 1024;
const MAX_ACTIVE_PIN_LIMIT: u32 = 50;
const CLOSED_RETENTION_SECS: u64 = 7 * 24 * 60 * 60;
const CLOSED_MAX_ENTRIES: usize = 100;
const CLOSED_MAX_DISK_BYTES: u64 = 1024 * 1024 * 1024;
const CLOSED_LABEL_LIMIT: usize = 8;

const CMD_PIN_COPY: u32 = 2001;
const CMD_PIN_SAVE: u32 = 2002;
const CMD_PIN_OCR: u32 = 2003;
const CMD_PIN_QR: u32 = 2016;
const CMD_PIN_ANNOTATE: u32 = 2015;
const CMD_PIN_ROTATE_CW: u32 = 2004;
const CMD_PIN_ROTATE_CCW: u32 = 2005;
const CMD_PIN_FLIP_H: u32 = 2006;
const CMD_PIN_FLIP_V: u32 = 2007;
const CMD_PIN_RESET_VIEW: u32 = 2008;
const CMD_PIN_TOPMOST: u32 = 2009;
const CMD_PIN_COLLAPSE: u32 = 2010;
const CMD_PIN_CLICK_THROUGH: u32 = 2011;
const CMD_PIN_RESTORE_LAST: u32 = 2012;
const CMD_PIN_HIDE_ALL: u32 = 2013;
const CMD_PIN_CLOSE: u32 = 2014;
const CMD_PIN_LOCK: u32 = 2017;
const CMD_PIN_DESTROY: u32 = 2018;
const CMD_PIN_COPY_TEXT: u32 = 2019;
const CMD_PIN_BATCH_SAVE: u32 = 2020;
const CMD_PIN_BATCH_COPY: u32 = 2021;
const CMD_PIN_BATCH_CLOSE: u32 = 2022;
const CMD_PIN_UNDOCK: u32 = 2023;
const CMD_PIN_OPACITY_BASE: u32 = 2100;
const MIN_PIN_OPACITY: u8 = 20;
const MAX_PIN_OPACITY: u8 = 100;
const PIN_OPACITY_STEP: u8 = 10;
const MIN_PIN_SCALE: f32 = 0.2;
const MAX_PIN_SCALE: f32 = 5.0;

static REGISTER_PIN_CLASS: Once = Once::new();
static CONTROLLER_HWND: AtomicIsize = AtomicIsize::new(0);
static NEXT_PIN_ID: AtomicU64 = AtomicU64::new(0);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinDoubleClick {
    Close,
    Reset,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinMiddleClickAction {
    None,
    Close,
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PinPrefs {
    elevated_card: bool,
    double_click: PinDoubleClick,
    default_topmost: bool,
    middle_click: PinMiddleClickAction,
    copy_close: bool,
    auto_fit: bool,
}

impl Default for PinPrefs {
    fn default() -> Self {
        Self {
            elevated_card: true,
            double_click: PinDoubleClick::Close,
            default_topmost: true,
            middle_click: PinMiddleClickAction::None,
            copy_close: false,
            auto_fit: true,
        }
    }
}

fn parse_pin_middle_click_action(key: &str) -> PinMiddleClickAction {
    match key.trim().to_ascii_lowercase().as_str() {
        "close" => PinMiddleClickAction::Close,
        "reset" => PinMiddleClickAction::Reset,
        _ => PinMiddleClickAction::None,
    }
}

#[derive(Debug, Clone, Copy)]
struct PinChromeMetrics {
    shadow_x: i32,
    shadow_top: i32,
    shadow_bottom: i32,
    mat_pad: i32,
    card_radius: f32,
}

impl PinChromeMetrics {
    const fn for_style(elevated: bool) -> Self {
        if elevated {
            // 紧贴原图的主题色边框和光晕无需额外白边。
            Self {
                shadow_x: 12,
                shadow_top: 12,
                shadow_bottom: 12,
                mat_pad: 1,
                card_radius: 1.0,
            }
        } else {
            Self {
                shadow_x: 6,
                shadow_top: 6,
                shadow_bottom: 8,
                mat_pad: 1,
                card_radius: 0.5,
            }
        }
    }

    const fn img_offset_x(self) -> i32 {
        self.shadow_x + self.mat_pad
    }

    const fn img_offset_y(self) -> i32 {
        self.shadow_top + self.mat_pad
    }

    const fn total_w(self, img_w: i32) -> i32 {
        img_w + (self.shadow_x + self.mat_pad) * 2
    }

    const fn total_h(self, img_h: i32) -> i32 {
        img_h + self.shadow_top + self.shadow_bottom + self.mat_pad * 2
    }
}

/// 绑定主控制器窗口句柄，供贴图发起「二次标注」消息通知。
pub fn set_controller_hwnd(hwnd: HWND) {
    CONTROLLER_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
}

/// 同步设置中心的贴图偏好（外观卡片背景、双击行为、默认置顶、中键动作、复制后关闭、长图适配），并实时刷新所有已打开的贴图外观。
pub fn apply_pin_preferences(
    card_style: &str,
    double_click: &str,
    default_topmost: bool,
    middle_click_action: &str,
    copy_close: bool,
    auto_fit: bool,
) {
    let next = PinPrefs {
        elevated_card: card_style != "minimal",
        double_click: match double_click {
            "reset" => PinDoubleClick::Reset,
            "none" => PinDoubleClick::None,
            _ => PinDoubleClick::Close,
        },
        default_topmost,
        middle_click: parse_pin_middle_click_action(middle_click_action),
        copy_close,
        auto_fit,
    };
    let prev = PIN_PREFS.with(|slot| {
        let mut guard = slot.borrow_mut();
        let old = *guard;
        *guard = next;
        old
    });

    if prev.elevated_card != next.elevated_card {
        let hwnds: Vec<HWND> = ACTIVE_PINS.with(|v| v.borrow().clone());
        for hwnd in hwnds {
            unsafe {
                if !IsWindow(hwnd).as_bool() {
                    continue;
                }
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
                if ptr.is_null() {
                    continue;
                }
                let state = &mut *ptr;
                let old_m = PinChromeMetrics::for_style(state.elevated_card);
                let new_m = PinChromeMetrics::for_style(next.elevated_card);
                let mut rc = RECT::default();
                let next_pos = if state.docked_top {
                    // 顶部收起窄条不随卡片样式改变尺寸，保持贴边位置重绘即可。
                    None
                } else if GetWindowRect(hwnd, &mut rc).is_ok() {
                    let img_x = rc.left + old_m.img_offset_x();
                    let img_y = rc.top + old_m.img_offset_y();
                    Some(POINT {
                        x: img_x - new_m.img_offset_x(),
                        y: img_y - new_m.img_offset_y(),
                    })
                } else {
                    None
                };
                state.elevated_card = next.elevated_card;
                present_layered_pin(hwnd, state, next_pos);
            }
        }
    }
}

/// 用二次标注后的新图像原位更新贴图；窗口已关闭时归还待显示的图像。
pub fn replace_pin_frame(hwnd: HWND, new_frame: CapturedFrame) -> Result<(), CapturedFrame> {
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return Err(new_frame);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
        if ptr.is_null() {
            return Err(new_frame);
        }
        let state = &mut *ptr;
        state.frame = new_frame;
        if !state.collapsed && !state.docked_top {
            resize_centered(hwnd, state);
        } else {
            present_layered_pin(hwnd, state, None);
        }
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        Ok(())
    }
}

thread_local! {
    static ACTIVE_PINS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static CLICK_THROUGH_HWNDS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static PIN_PREFS: RefCell<PinPrefs> = RefCell::new(PinPrefs::default());
    static SELECTED_PINS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

/// 返回当前处于打开状态的贴图窗口数量（供空闲内存回收判断）。
pub fn active_pin_count() -> usize {
    ACTIVE_PINS.with(|v| v.borrow().len())
}

/// 在选中集合中切换一个贴图窗口，返回切换后是否处于选中状态。
fn toggle_selection_entry(list: &mut Vec<HWND>, hwnd: HWND) -> bool {
    if let Some(pos) = list.iter().position(|&h| h == hwnd) {
        list.remove(pos);
        false
    } else {
        list.push(hwnd);
        true
    }
}

/// 只保留仍然活动的贴图窗口句柄，避免已销毁窗口残留在选中集合里。
fn prune_selection_list(list: &mut Vec<HWND>, valid: &[HWND]) {
    list.retain(|h| valid.contains(h));
}

fn is_pin_selected(hwnd: HWND) -> bool {
    SELECTED_PINS.with(|v| v.borrow().contains(&hwnd))
}

fn selected_pin_hwnds() -> Vec<HWND> {
    let active: Vec<HWND> = ACTIVE_PINS.with(|v| v.borrow().clone());
    SELECTED_PINS.with(|v| {
        let mut list = v.borrow_mut();
        prune_selection_list(&mut list, &active);
        list.iter()
            .copied()
            .filter(|&h| unsafe { IsWindow(h).as_bool() })
            .collect()
    })
}

fn selected_pin_count() -> usize {
    selected_pin_hwnds().len()
}

unsafe fn repaint_pin(hwnd: HWND) {
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PinState;
    if ptr.is_null() {
        return;
    }
    present_layered_pin(hwnd, &*ptr, None);
}

fn toggle_pin_selection(hwnd: HWND) {
    let now_selected = SELECTED_PINS.with(|v| toggle_selection_entry(&mut v.borrow_mut(), hwnd));
    info!(
        selected = now_selected,
        count = selected_pin_count(),
        "pin selection toggled"
    );
    unsafe { repaint_pin(hwnd) };
}

fn clear_pin_selection() {
    let previous: Vec<HWND> = SELECTED_PINS.with(|v| std::mem::take(&mut *v.borrow_mut()));
    for hwnd in previous {
        unsafe { repaint_pin(hwnd) };
    }
}

struct PinState {
    frame: CapturedFrame,
    id: u64,
    created_at: u64,
    scale: f32,
    opacity: u8,
    collapsed: bool,
    /// 拖到屏幕工作区顶部后收起为顶部窄条的独立状态（区别于 `collapsed` 缩略图）。
    docked_top: bool,
    /// 收起前窗口左上角坐标，单击窄条恢复时使用。
    dock_restore_pos: Option<(i32, i32)>,
    /// 刚从顶部收起恢复的时刻，用于吞掉恢复瞬间触发的双击动作。
    restored_from_dock_at: Option<Instant>,
    topmost: bool,
    click_through: bool,
    locked: bool,
    elevated_card: bool,
    original_text: Option<String>,
    suppress_close_archive: bool,
    hovered: bool,
    tracking_mouse: bool,
}

impl PinState {
    fn display_image_size(&self) -> (i32, i32) {
        if self.collapsed {
            let fw = self.frame.width() as f32;
            let fh = self.frame.height() as f32;
            let ratio = (THUMBNAIL_MAX_PX as f32 / fw.max(fh)).min(1.0);
            (
                ((fw * ratio).round() as i32).max(24),
                ((fh * ratio).round() as i32).max(24),
            )
        } else {
            (
                ((self.frame.width() as f32 * self.scale).round() as i32).max(24),
                ((self.frame.height() as f32 * self.scale).round() as i32).max(24),
            )
        }
    }

    fn metrics(&self) -> PinChromeMetrics {
        PinChromeMetrics::for_style(self.elevated_card)
    }
}

/// 新建或恢复贴图窗口时的初始状态；`None` 字段使用当前偏好或自动计算。
#[derive(Debug, Clone)]
struct PinInit {
    id: Option<u64>,
    created_at: Option<u64>,
    saved_scale: Option<f32>,
    opacity: u8,
    saved_topmost: Option<bool>,
    click_through: bool,
    collapsed: bool,
    locked: bool,
    original_text: Option<String>,
}

impl Default for PinInit {
    fn default() -> Self {
        Self {
            id: None,
            created_at: None,
            saved_scale: None,
            opacity: MAX_PIN_OPACITY,
            saved_topmost: None,
            click_through: false,
            collapsed: false,
            locked: false,
            original_text: None,
        }
    }
}

/// 创建独立悬浮贴图窗口（默认采用柔和阴影与浅珠光卡片底座，清晰区分原画面）。
pub fn spawn_pin_window(frame: CapturedFrame) -> Result<(), windows::core::Error> {
    spawn_pin_window_with(frame, PinInit::default())
}

fn spawn_pin_window_with(frame: CapturedFrame, init: PinInit) -> Result<(), windows::core::Error> {
    register_pin_class();

    let PinInit {
        id: init_id,
        created_at: init_created_at,
        saved_scale,
        opacity: init_opacity,
        saved_topmost,
        click_through,
        collapsed,
        locked,
        original_text,
    } = init;
    let prefs = PIN_PREFS.with(|slot| *slot.borrow());
    let metrics = PinChromeMetrics::for_style(prefs.elevated_card);
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let id = init_id.unwrap_or_else(next_pin_id);
    bump_pin_id(id);
    let created_at = init_created_at.unwrap_or_else(unix_now);
    let scale = match saved_scale {
        Some(scale) => scale.clamp(MIN_PIN_SCALE, MAX_PIN_SCALE),
        None if prefs.auto_fit => {
            let b = frame.bounds;
            let cx = b.x + b.width as i32 / 2;
            let cy = b.y + b.height as i32 / 2;
            match available_work_area_at(cx, cy) {
                Some((avail_w, avail_h)) => {
                    fit_pin_scale(frame.width(), frame.height(), avail_w, avail_h)
                }
                None => 1.0,
            }
        }
        None => 1.0,
    };
    let opacity = init_opacity.clamp(MIN_PIN_OPACITY, MAX_PIN_OPACITY);
    let topmost = saved_topmost.unwrap_or(prefs.default_topmost);
    let b = frame.bounds;
    let init_x = b.x - metrics.img_offset_x();
    let init_y = b.y - metrics.img_offset_y();

    let state = Box::new(PinState {
        frame,
        id,
        created_at,
        scale,
        opacity,
        collapsed,
        docked_top: false,
        dock_restore_pos: None,
        restored_from_dock_at: None,
        topmost,
        click_through,
        locked,
        elevated_card: prefs.elevated_card,
        original_text,
        suppress_close_archive: false,
        hovered: false,
        tracking_mouse: false,
    });
    let (disp_w, disp_h) = state.display_image_size();
    let init_w = metrics.total_w(disp_w);
    let init_h = metrics.total_h(disp_h);
    let state_ptr = Box::into_raw(state);

    let mut ex_style = WS_EX_TOOLWINDOW | WS_EX_LAYERED;
    if topmost {
        ex_style |= WS_EX_TOPMOST;
    }
    if click_through {
        ex_style |= WS_EX_TRANSPARENT;
    }

    let hwnd = match unsafe {
        CreateWindowExW(
            ex_style,
            PIN_CLASS,
            w!("PureShot"),
            WS_POPUP,
            init_x,
            init_y,
            init_w,
            init_h,
            None,
            None,
            hinstance,
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            unsafe { drop(Box::from_raw(state_ptr)) };
            return Err(err);
        }
    };

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        present_layered_pin(
            hwnd,
            &*state_ptr,
            Some(POINT {
                x: init_x,
                y: init_y,
            }),
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    ACTIVE_PINS.with(|v| v.borrow_mut().push(hwnd));
    if click_through {
        CLICK_THROUGH_HWNDS.with(|v| v.borrow_mut().push(hwnd));
    }

    Ok(())
}

/// 将剪贴板中的图片、纯文本或 HEX 颜色值一键贴图到当前鼠标位置。
pub fn pin_from_clipboard() -> Result<bool, windows::core::Error> {
    let content = match read_clipboard_content() {
        Ok(Some(c)) => c,
        Ok(None) => return Ok(false),
        Err(err) => {
            error!("failed to read clipboard for pin: {err}");
            return Ok(false);
        }
    };

    let (mut frame, original_text) = match content {
        ClipboardContent::Image(f) => (f, None),
        ClipboardContent::Text(text) => {
            let trimmed = text.trim();
            if let Some(color) = parse_hex_color(trimmed) {
                (render_color_card(color), None)
            } else {
                (render_text_card(trimmed), Some(trimmed.to_string()))
            }
        }
    };

    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    frame.bounds.x = pt.x - (frame.width() as i32) / 2;
    frame.bounds.y = pt.y - (frame.height() as i32) / 2;
    spawn_pin_window_with(
        frame,
        PinInit {
            original_text,
            ..PinInit::default()
        },
    )?;
    Ok(true)
}

/// 标记应用进入正常退出流程：贴图窗口销毁时不再写入关闭归档。
#[allow(dead_code)]
pub fn set_shutting_down() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
}

/// 正常退出前把当前活动贴图持久化到 `%APPDATA%\PureShot\pins\`。
#[allow(dead_code)]
pub fn persist_active_pins() {
    let cfg = crate::config::AppConfig::load();
    let dir = pins_dir();
    if !cfg.pin_persist {
        clear_active_pin_store(&dir);
        return;
    }
    let hwnds: Vec<HWND> = ACTIVE_PINS.with(|v| v.borrow().clone());
    let mut snapshots = Vec::new();
    for hwnd in hwnds {
        unsafe {
            if !IsWindow(hwnd).as_bool() {
                continue;
            }
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PinState;
            if ptr.is_null() {
                continue;
            }
            let state = &*ptr;
            let m = state.metrics();
            let mut rc = RECT::default();
            let (x, y) = if state.docked_top {
                // 顶部收起状态不持久化：下次启动按收起前的原始位置恢复为普通贴图。
                let (rx, ry) = state
                    .dock_restore_pos
                    .unwrap_or((state.frame.bounds.x, state.frame.bounds.y));
                (rx + m.img_offset_x(), ry + m.img_offset_y())
            } else if GetWindowRect(hwnd, &mut rc).is_ok() {
                (rc.left + m.img_offset_x(), rc.top + m.img_offset_y())
            } else {
                (state.frame.bounds.x, state.frame.bounds.y)
            };
            snapshots.push(ActivePinSnapshot {
                entry: PinIndexEntry {
                    id: state.id,
                    x,
                    y,
                    scale: state.scale.clamp(MIN_PIN_SCALE, MAX_PIN_SCALE),
                    opacity: state.opacity.clamp(MIN_PIN_OPACITY, MAX_PIN_OPACITY),
                    topmost: state.topmost,
                    click_through: state.click_through,
                    collapsed: state.collapsed,
                    locked: state.locked,
                    created_at: state.created_at,
                    file: String::new(),
                },
                frame: state.frame.clone(),
            });
        }
    }
    let limit = cfg.pin_persist_limit.clamp(1, MAX_ACTIVE_PIN_LIMIT);
    persist_snapshot_to_dir(&dir, snapshots, limit, MAX_ACTIVE_PIN_DISK_BYTES);
}

/// 启动后异步恢复上次正常退出时保存的活动贴图。
#[allow(dead_code)]
pub fn restore_persisted_pins() {
    let cfg = crate::config::AppConfig::load();
    if !cfg.pin_persist {
        return;
    }
    let dir = pins_dir();
    let Ok(text) = fs::read_to_string(dir.join(PIN_INDEX_FILE)) else {
        return;
    };
    let Some(entries) = parse_pin_index_checked(&text) else {
        return;
    };
    let mut frames: HashMap<String, CapturedFrame> = HashMap::new();
    let mut sizes: HashMap<String, u64> = HashMap::new();
    let mut valid = Vec::new();
    for entry in entries {
        let path = dir.join(&entry.file);
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        match CapturedFrame::decode_png(PhysicalPoint::new(entry.x, entry.y), &bytes) {
            Some(frame) => {
                sizes.insert(entry.file.clone(), bytes.len() as u64);
                frames.insert(entry.file.clone(), frame);
                valid.push(entry);
            }
            None => {
                warn!(file = %entry.file, "skipping unreadable persisted pin");
                let _ = fs::remove_file(&path);
            }
        }
    }
    let limit = cfg.pin_persist_limit.clamp(1, MAX_ACTIVE_PIN_LIMIT);
    let retained = prune_active_entries(valid, limit, MAX_ACTIVE_PIN_DISK_BYTES, |file| {
        sizes.get(file).copied().unwrap_or(0)
    });
    let mut restored = Vec::with_capacity(retained.len());
    for entry in retained {
        let Some(frame) = frames.get(&entry.file).cloned() else {
            continue;
        };
        let init = PinInit {
            id: Some(entry.id),
            created_at: Some(entry.created_at),
            saved_scale: Some(entry.scale),
            opacity: entry.opacity,
            saved_topmost: Some(entry.topmost),
            click_through: entry.click_through,
            collapsed: entry.collapsed,
            locked: entry.locked,
            original_text: None,
        };
        match spawn_pin_window_with(frame, init) {
            Ok(()) => restored.push(entry),
            Err(err) => error!(id = entry.id, "failed to restore pinned image: {err}"),
        }
    }
    let restored_count = restored.len();
    cleanup_orphan_pin_files(&dir, &restored);
    if let Err(err) = write_text_atomic(&dir.join(PIN_INDEX_FILE), &serialize_pin_index(&restored))
    {
        warn!("failed to rewrite pins index after restore: {err}");
    }
    if restored_count > 0 {
        info!(count = restored_count, "restored persisted pins");
    }
}

/// 最近关闭归档的显示标签（最近在前，最多 8 条），供托盘子菜单使用。
pub fn closed_pin_labels() -> Vec<String> {
    let cfg = crate::config::AppConfig::load();
    if !cfg.pin_persist_closed {
        return Vec::new();
    }
    let closed_dir = pins_dir().join(CLOSED_DIR_NAME);
    let mut entries = read_closed_index(&closed_dir);
    entries.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
    let offset = local_tz_offset_secs();
    entries
        .into_iter()
        .take(CLOSED_LABEL_LIMIT)
        .map(|entry| format_closed_label_at(entry.created_at, offset))
        .collect()
}

/// 按索引恢复最近关闭归档中的贴图。
pub fn restore_closed_pin_at(index: usize) -> Result<bool, windows::core::Error> {
    let cfg = crate::config::AppConfig::load();
    if !cfg.pin_persist_closed {
        return Ok(false);
    }
    let closed_dir = pins_dir().join(CLOSED_DIR_NAME);
    let Ok(text) = fs::read_to_string(closed_dir.join(PIN_INDEX_FILE)) else {
        return Ok(false);
    };
    let Some(mut entries) = parse_closed_index_checked(&text) else {
        return Ok(false);
    };
    entries.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
    let Some(entry) = entries.get(index).cloned() else {
        return Ok(false);
    };
    let path = closed_dir.join(&entry.file);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => {
            remove_closed_entry(&closed_dir, &mut entries, &entry);
            return Ok(false);
        }
    };
    let Some(frame) = CapturedFrame::decode_png(PhysicalPoint::new(entry.x, entry.y), &bytes)
    else {
        remove_closed_entry(&closed_dir, &mut entries, &entry);
        return Ok(false);
    };
    remove_closed_entry(&closed_dir, &mut entries, &entry);
    cleanup_orphan_closed_files(&closed_dir, &entries);
    spawn_pin_window(frame)?;
    Ok(true)
}

/// 恢复最近一次关闭的贴图窗口。
pub fn restore_last_pin() -> Result<bool, windows::core::Error> {
    restore_closed_pin_at(0)
}

fn remove_closed_entry(
    closed_dir: &Path,
    entries: &mut Vec<ClosedPinEntry>,
    entry: &ClosedPinEntry,
) {
    entries.retain(|e| e.id != entry.id && e.file != entry.file);
    let _ = write_closed_index(closed_dir, entries);
    let _ = fs::remove_file(closed_dir.join(&entry.file));
}

fn pins_dir() -> PathBuf {
    crate::config::AppConfig::app_data_dir().join("pins")
}

fn active_pin_file_name(id: u64) -> String {
    format!("pin_{id}.png")
}

fn closed_pin_file_name(id: u64) -> String {
    format!("closed_{id}.png")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn next_pin_id() -> u64 {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
        .max(1);
    loop {
        let current = NEXT_PIN_ID.load(Ordering::Relaxed);
        let candidate = if current == 0 {
            now_ms
        } else {
            current.max(now_ms)
        };
        let next = candidate.wrapping_add(1).max(1);
        if NEXT_PIN_ID
            .compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return candidate;
        }
    }
}

fn bump_pin_id(id: u64) {
    NEXT_PIN_ID.fetch_max(id.saturating_add(1), Ordering::Relaxed);
}

fn write_text_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    fs::write(&tmp, content.as_bytes())?;
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn cleanup_orphan_pin_files(dir: &Path, entries: &[PinIndexEntry]) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let keep: HashSet<&str> = entries.iter().map(|entry| entry.file.as_str()).collect();
    for item in read_dir.flatten() {
        let name = item.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with("pin_") && name.ends_with(".png") && !keep.contains(name) {
            let _ = fs::remove_file(item.path());
        }
    }
}

fn cleanup_orphan_closed_files(closed_dir: &Path, entries: &[ClosedPinEntry]) {
    let Ok(read_dir) = fs::read_dir(closed_dir) else {
        return;
    };
    let keep: HashSet<&str> = entries.iter().map(|entry| entry.file.as_str()).collect();
    for item in read_dir.flatten() {
        let name = item.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with("closed_") && name.ends_with(".png") && !keep.contains(name) {
            let _ = fs::remove_file(item.path());
        }
    }
}

fn clear_active_pin_store(dir: &Path) {
    let _ = fs::remove_file(dir.join(PIN_INDEX_FILE));
    let mut tmp_name = dir.join(PIN_INDEX_FILE).into_os_string();
    tmp_name.push(".tmp");
    let _ = fs::remove_file(PathBuf::from(tmp_name));
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for item in read_dir.flatten() {
        let name = item.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with("pin_") && name.ends_with(".png") {
            let _ = fs::remove_file(item.path());
        }
    }
}

fn remove_active_pin_entry(dir: &Path, id: u64) {
    let index_path = dir.join(PIN_INDEX_FILE);
    match fs::read_to_string(&index_path) {
        Ok(text) => {
            if let Some(entries) = parse_pin_index_checked(&text) {
                let before = entries.len();
                let retained: Vec<PinIndexEntry> =
                    entries.into_iter().filter(|entry| entry.id != id).collect();
                if retained.len() != before {
                    let _ = write_text_atomic(&index_path, &serialize_pin_index(&retained));
                }
                let _ = fs::remove_file(dir.join(active_pin_file_name(id)));
            }
        }
        Err(_) => {
            let _ = fs::remove_file(dir.join(active_pin_file_name(id)));
        }
    }
}

/// 活动贴图索引条目，对应 `pins/index.tsv` 的一行。
#[derive(Debug, Clone, PartialEq)]
struct PinIndexEntry {
    id: u64,
    x: i32,
    y: i32,
    scale: f32,
    opacity: u8,
    topmost: bool,
    click_through: bool,
    collapsed: bool,
    locked: bool,
    created_at: u64,
    file: String,
}

/// 最近关闭归档索引条目，对应 `pins/closed/index.tsv` 的一行。
#[derive(Debug, Clone, PartialEq)]
struct ClosedPinEntry {
    id: u64,
    x: i32,
    y: i32,
    created_at: u64,
    file: String,
}

struct ActivePinSnapshot {
    entry: PinIndexEntry,
    frame: CapturedFrame,
}

fn parse_flag(value: &str) -> Option<bool> {
    match value.trim() {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

fn flag_str(value: bool) -> &'static str {
    if value {
        "1"
    } else {
        "0"
    }
}

fn is_safe_pin_file_name(file: &str) -> bool {
    !file.is_empty()
        && file.len() <= 128
        && file.ends_with(".png")
        && !file.contains("..")
        && !file.contains(['/', '\\', ':', '\0'])
}

fn parse_pin_index_row(line: &str) -> Option<PinIndexEntry> {
    let cols: Vec<&str> = line.split('\t').collect();
    if cols.len() != 11 {
        return None;
    }
    let id = cols[0].parse::<u64>().ok()?;
    if id == 0 {
        return None;
    }
    let x = cols[1].parse::<i32>().ok()?;
    let y = cols[2].parse::<i32>().ok()?;
    let scale_raw = cols[3].parse::<f32>().ok()?;
    if !scale_raw.is_finite() {
        return None;
    }
    let scale = scale_raw.clamp(MIN_PIN_SCALE, MAX_PIN_SCALE);
    let opacity = cols[4]
        .parse::<u8>()
        .ok()?
        .clamp(MIN_PIN_OPACITY, MAX_PIN_OPACITY);
    let topmost = parse_flag(cols[5])?;
    let click_through = parse_flag(cols[6])?;
    let collapsed = parse_flag(cols[7])?;
    let locked = parse_flag(cols[8])?;
    let created_at = cols[9].parse::<u64>().ok()?;
    let file = cols[10].trim();
    if !is_safe_pin_file_name(file) {
        return None;
    }
    Some(PinIndexEntry {
        id,
        x,
        y,
        scale,
        opacity,
        topmost,
        click_through,
        collapsed,
        locked,
        created_at,
        file: file.to_string(),
    })
}

/// 解析活动贴图索引；首行版本号不识别时返回 `None`（忽略整个文件），坏行跳过。
fn parse_pin_index_checked(text: &str) -> Option<Vec<PinIndexEntry>> {
    let mut header_checked = false;
    let mut entries = Vec::new();
    let mut ids = HashSet::new();
    let mut files = HashSet::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if !header_checked {
            header_checked = true;
            if line.starts_with("# PureShot pins") {
                if line != PIN_INDEX_HEADER {
                    return None;
                }
                continue;
            }
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some(entry) = parse_pin_index_row(line) {
            if ids.insert(entry.id) && files.insert(entry.file.clone()) {
                entries.push(entry);
            }
        }
    }
    Some(entries)
}

fn serialize_pin_index(entries: &[PinIndexEntry]) -> String {
    let mut out = String::from(PIN_INDEX_HEADER);
    out.push('\n');
    for entry in entries {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            entry.id,
            entry.x,
            entry.y,
            entry.scale,
            entry.opacity,
            flag_str(entry.topmost),
            flag_str(entry.click_through),
            flag_str(entry.collapsed),
            flag_str(entry.locked),
            entry.created_at,
            entry.file
        ));
    }
    out
}

fn parse_closed_index_row(line: &str) -> Option<ClosedPinEntry> {
    let cols: Vec<&str> = line.split('\t').collect();
    if cols.len() != 5 {
        return None;
    }
    let id = cols[0].parse::<u64>().ok()?;
    if id == 0 {
        return None;
    }
    let x = cols[1].parse::<i32>().ok()?;
    let y = cols[2].parse::<i32>().ok()?;
    let created_at = cols[3].parse::<u64>().ok()?;
    let file = cols[4].trim();
    if !is_safe_pin_file_name(file) {
        return None;
    }
    Some(ClosedPinEntry {
        id,
        x,
        y,
        created_at,
        file: file.to_string(),
    })
}

fn parse_closed_index_checked(text: &str) -> Option<Vec<ClosedPinEntry>> {
    let mut header_checked = false;
    let mut entries = Vec::new();
    let mut ids = HashSet::new();
    let mut files = HashSet::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if !header_checked {
            header_checked = true;
            if line.starts_with("# PureShot closed pins") {
                if line != CLOSED_INDEX_HEADER {
                    return None;
                }
                continue;
            }
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some(entry) = parse_closed_index_row(line) {
            if ids.insert(entry.id) && files.insert(entry.file.clone()) {
                entries.push(entry);
            }
        }
    }
    Some(entries)
}

fn serialize_closed_index(entries: &[ClosedPinEntry]) -> String {
    let mut out = String::from(CLOSED_INDEX_HEADER);
    out.push('\n');
    for entry in entries {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            entry.id, entry.x, entry.y, entry.created_at, entry.file
        ));
    }
    out
}

fn read_closed_index(closed_dir: &Path) -> Vec<ClosedPinEntry> {
    fs::read_to_string(closed_dir.join(PIN_INDEX_FILE))
        .ok()
        .and_then(|text| parse_closed_index_checked(&text))
        .unwrap_or_default()
}

fn write_closed_index(closed_dir: &Path, entries: &[ClosedPinEntry]) -> std::io::Result<()> {
    write_text_atomic(
        &closed_dir.join(PIN_INDEX_FILE),
        &serialize_closed_index(entries),
    )
}

/// 按 `created_at` 保留最新 `limit` 条，并按磁盘上限删最旧（至少保留最新一条）。
fn prune_active_entries(
    mut entries: Vec<PinIndexEntry>,
    limit: u32,
    max_bytes: u64,
    mut file_size: impl FnMut(&str) -> u64,
) -> Vec<PinIndexEntry> {
    entries.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    let limit = limit.clamp(1, MAX_ACTIVE_PIN_LIMIT) as usize;
    if entries.len() > limit {
        let drop_count = entries.len() - limit;
        entries.drain(0..drop_count);
    }
    let mut total: u64 = entries.iter().map(|entry| file_size(&entry.file)).sum();
    while total > max_bytes && entries.len() > 1 {
        let removed = entries.remove(0);
        total = total.saturating_sub(file_size(&removed.file));
    }
    entries
}

/// 关闭归档小环：按 7 天保留期、条数上限与总字节上限裁剪，结果按 `created_at` 升序。
fn prune_closed_entries(
    mut entries: Vec<ClosedPinEntry>,
    now: u64,
    max_age_secs: u64,
    limit: usize,
    max_bytes: u64,
    mut file_size: impl FnMut(&str) -> u64,
) -> Vec<ClosedPinEntry> {
    entries.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    if max_age_secs > 0 {
        let cutoff = now.saturating_sub(max_age_secs);
        entries.retain(|entry| entry.created_at >= cutoff);
    }
    if entries.len() > limit {
        let drop_count = entries.len() - limit;
        entries.drain(0..drop_count);
    }
    let mut total: u64 = entries.iter().map(|entry| file_size(&entry.file)).sum();
    while total > max_bytes && entries.len() > 1 {
        let removed = entries.remove(0);
        total = total.saturating_sub(file_size(&removed.file));
    }
    entries
}

fn persist_snapshot_to_dir(
    dir: &Path,
    mut snapshots: Vec<ActivePinSnapshot>,
    limit: u32,
    max_bytes: u64,
) {
    snapshots.sort_by(|a, b| {
        a.entry
            .created_at
            .cmp(&b.entry.created_at)
            .then(a.entry.id.cmp(&b.entry.id))
    });
    let limit = limit.clamp(1, MAX_ACTIVE_PIN_LIMIT) as usize;
    if snapshots.len() > limit {
        let drop_count = snapshots.len() - limit;
        snapshots.drain(0..drop_count);
    }
    let mut entries = Vec::with_capacity(snapshots.len());
    let mut encoded: HashMap<String, Vec<u8>> = HashMap::new();
    for snapshot in snapshots {
        let mut entry = snapshot.entry;
        entry.file = active_pin_file_name(entry.id);
        match snapshot.frame.encode_png() {
            Ok(bytes) => {
                encoded.insert(entry.file.clone(), bytes);
                entries.push(entry);
            }
            Err(err) => warn!(id = entry.id, "failed to encode pinned image: {err}"),
        }
    }
    let mut sizes: HashMap<String, u64> = HashMap::new();
    for (file, bytes) in &encoded {
        sizes.insert(file.clone(), bytes.len() as u64);
    }
    let retained = prune_active_entries(entries, limit as u32, max_bytes, |file| {
        sizes.get(file).copied().unwrap_or(0)
    });
    if let Err(err) = fs::create_dir_all(dir) {
        error!(path = %dir.display(), "failed to create pins dir: {err}");
        return;
    }
    let mut written = Vec::with_capacity(retained.len());
    for entry in retained {
        let Some(bytes) = encoded.get(&entry.file) else {
            continue;
        };
        if let Err(err) = fs::write(dir.join(&entry.file), bytes) {
            error!(file = %entry.file, "failed to write pinned image: {err}");
            continue;
        }
        written.push(entry);
    }
    if let Err(err) = write_text_atomic(&dir.join(PIN_INDEX_FILE), &serialize_pin_index(&written)) {
        error!("failed to write pins index: {err}");
    }
    cleanup_orphan_pin_files(dir, &written);
}

fn archive_closed_pin(
    closed_dir: &Path,
    entry: ClosedPinEntry,
    png_bytes: &[u8],
    now: u64,
) -> std::io::Result<()> {
    fs::create_dir_all(closed_dir)?;
    fs::write(closed_dir.join(&entry.file), png_bytes)?;
    let mut entries = read_closed_index(closed_dir);
    entries.retain(|e| e.id != entry.id && e.file != entry.file);
    entries.push(entry);
    let retained = prune_closed_entries(
        entries.clone(),
        now,
        CLOSED_RETENTION_SECS,
        CLOSED_MAX_ENTRIES,
        CLOSED_MAX_DISK_BYTES,
        |file| {
            fs::metadata(closed_dir.join(file))
                .map(|meta| meta.len())
                .unwrap_or(0)
        },
    );
    let keep: HashSet<&str> = retained.iter().map(|entry| entry.file.as_str()).collect();
    for removed in &entries {
        if !keep.contains(removed.file.as_str()) {
            let _ = fs::remove_file(closed_dir.join(&removed.file));
        }
    }
    write_closed_index(closed_dir, &retained)?;
    cleanup_orphan_closed_files(closed_dir, &retained);
    Ok(())
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = (if year >= 0 { year } else { year - 399 }) / 400;
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn local_tz_offset_secs() -> i64 {
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return 0;
    };
    let now_unix = now.as_secs() as i64;
    let lt = unsafe { GetLocalTime() };
    let local_secs = days_from_civil(lt.wYear as i64, lt.wMonth as i64, lt.wDay as i64) * 86_400
        + lt.wHour as i64 * 3600
        + lt.wMinute as i64 * 60
        + lt.wSecond as i64;
    let raw = local_secs - now_unix;
    // 本地时区偏移按分钟取整，避免两次取时的秒级抖动影响显示。
    (raw + 30).div_euclid(60) * 60
}

fn format_closed_label_at(created_at: u64, offset_secs: i64) -> String {
    let local = created_at.min(i64::MAX as u64) as i64 + offset_secs;
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let (_, month, day) = civil_from_days(days);
    let hour = secs / 3600;
    let minute = (secs % 3600) / 60;
    format!("贴图 {month:02}-{day:02} {hour:02}:{minute:02}")
}

fn fit_pin_scale(img_w: u32, img_h: u32, avail_w: i32, avail_h: i32) -> f32 {
    if img_w == 0 || img_h == 0 || avail_w <= 0 || avail_h <= 0 {
        return 1.0;
    }
    let scale_w = avail_w as f32 / img_w as f32;
    let scale_h = avail_h as f32 / img_h as f32;
    scale_w.min(scale_h).min(1.0).clamp(MIN_PIN_SCALE, 1.0)
}

/// 返回屏幕坐标点 `(x, y)` 所在显示器的工作区矩形（已扣除任务栏）。
fn work_area_rect_at(x: i32, y: i32) -> Option<PhysicalRect> {
    unsafe {
        let probe = RECT {
            left: x,
            top: y,
            right: x + 1,
            bottom: y + 1,
        };
        let monitor = MonitorFromRect(&probe, MONITOR_DEFAULTTONEAREST);
        if !monitor.0.is_null() {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                let width = info.rcWork.right - info.rcWork.left;
                let height = info.rcWork.bottom - info.rcWork.top;
                if width > 0 && height > 0 {
                    return Some(PhysicalRect::new(
                        info.rcWork.left,
                        info.rcWork.top,
                        width as u32,
                        height as u32,
                    ));
                }
            }
        }
        let mut work = RECT::default();
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
        {
            let width = work.right - work.left;
            let height = work.bottom - work.top;
            if width > 0 && height > 0 {
                return Some(PhysicalRect::new(
                    work.left,
                    work.top,
                    width as u32,
                    height as u32,
                ));
            }
        }
        None
    }
}

fn available_work_area_at(x: i32, y: i32) -> Option<(i32, i32)> {
    work_area_rect_at(x, y).map(|rect| (rect.width as i32, rect.height as i32))
}

/// 按屏幕 DPI 缩放拖动吸附阈值（逻辑 12px）。
fn dock_threshold_px(dpi_scale: f32) -> i32 {
    ((DOCK_TOP_THRESHOLD_PX as f32) * dpi_scale.clamp(1.0, 4.0)).round() as i32
}

/// 按屏幕 DPI 缩放顶部收起窄条的物理尺寸。
fn dock_bar_size_px(dpi_scale: f32) -> (i32, i32) {
    let scale = dpi_scale.clamp(1.0, 4.0);
    (
        ((DOCK_BAR_WIDTH as f32) * scale).round() as i32,
        ((DOCK_BAR_HEIGHT as f32) * scale).round() as i32,
    )
}

/// 贴图窗口顶边是否已贴近（或越过）所在工作区顶边。
fn should_dock_to_top(
    window_rect: PhysicalRect,
    work_area: PhysicalRect,
    threshold_px: i32,
) -> bool {
    if window_rect.is_empty() || work_area.is_empty() {
        return false;
    }
    window_rect.y <= work_area.y + threshold_px.max(0)
}

/// 拖动结束后是否应贴顶收起：位置必须发生变化（纯点击不触发），且顶边贴近工作区顶边。
fn drag_should_dock(
    pre_drag: Option<(i32, i32)>,
    current: (i32, i32),
    window_rect: PhysicalRect,
    work_area: PhysicalRect,
    threshold_px: i32,
) -> bool {
    if pre_drag == Some(current) {
        return false;
    }
    should_dock_to_top(window_rect, work_area, threshold_px)
}

/// 计算顶部收起窄条在工作区内的位置（水平方向按期望位置裁剪，紧贴工作区顶边）。
fn docked_bar_rect(
    work_area: PhysicalRect,
    desired_x: i32,
    bar_w: i32,
    bar_h: i32,
) -> PhysicalRect {
    let w = bar_w.max(1).min(work_area.width.max(1) as i32);
    let h = bar_h.max(1).min(work_area.height.max(1) as i32);
    let min_x = work_area.x;
    let max_x = (work_area.right() - w).max(min_x);
    let x = desired_x.clamp(min_x, max_x);
    PhysicalRect::new(x, work_area.y, w as u32, h as u32)
}

/// 把窗口左上角坐标裁剪进工作区内，保证从顶部收起恢复后整张贴图可见。
fn clamp_window_into_work_area(
    desired_x: i32,
    desired_y: i32,
    win_w: i32,
    win_h: i32,
    work_area: PhysicalRect,
) -> (i32, i32) {
    let min_x = work_area.x;
    let max_x = (work_area.right() - win_w.max(1)).max(min_x);
    let min_y = work_area.y;
    let max_y = (work_area.bottom() - win_h.max(1)).max(min_y);
    (desired_x.clamp(min_x, max_x), desired_y.clamp(min_y, max_y))
}

/// 解除所有处于鼠标穿透状态的贴图窗口。
pub fn disable_all_click_through() {
    let hwnds: Vec<HWND> = CLICK_THROUGH_HWNDS.with(|v| std::mem::take(&mut *v.borrow_mut()));
    for hwnd in hwnds {
        unsafe {
            if !IsWindow(hwnd).as_bool() {
                continue;
            }
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex & WS_EX_TRANSPARENT.0) != 0 {
                SetWindowLongW(hwnd, GWL_EXSTYLE, (ex & !WS_EX_TRANSPARENT.0) as i32);
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
                if !ptr.is_null() {
                    let state = &mut *ptr;
                    state.click_through = false;
                    present_layered_pin(hwnd, state, None);
                }
            }
        }
    }
}

/// 当前所有活动贴图是否均处于隐藏状态。
pub fn are_pins_hidden() -> bool {
    ACTIVE_PINS.with(|v| {
        let pins = v.borrow();
        !pins.is_empty()
            && pins
                .iter()
                .all(|&h| unsafe { !IsWindowVisible(h).as_bool() })
    })
}

/// 一键隐藏或恢复当前所有桌面贴图窗口（任意贴图可见时全部隐藏，否则全部恢复）。
pub fn toggle_all_pins_visibility() -> bool {
    let hwnds: Vec<HWND> = ACTIVE_PINS.with(|v| v.borrow().clone());
    if hwnds.is_empty() {
        return false;
    }
    let any_visible = hwnds
        .iter()
        .any(|&h| unsafe { IsWindowVisible(h).as_bool() });
    let cmd = if any_visible { SW_HIDE } else { SW_SHOWNA };
    for hwnd in hwnds {
        unsafe {
            let _ = ShowWindow(hwnd, cmd);
        }
    }
    any_visible
}

fn register_pin_class() {
    REGISTER_PIN_CLASS.call_once(|| unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            return;
        };
        let cursor = LoadCursorW(None, IDC_SIZEALL).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(pin_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            lpszClassName: PIN_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

unsafe extern "system" fn pin_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == WM_RBUTTONUP {
        show_pin_context_menu(hwnd, ptr);
        return LRESULT(0);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST => {
            if state.docked_top {
                // 顶部收起窄条整块可点击，避免投影区透明穿透导致点不到。
                return LRESULT(HTCLIENT as isize);
            }
            // 外围柔和投影区透明穿透，仅在贴图卡片本体内响应悬停与拖拽。
            let gx = (lparam.0 & 0xFFFF) as i16 as i32;
            let gy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                let lx = gx - rc.left;
                let ly = gy - rc.top;
                let m = state.metrics();
                let (img_w, img_h) = state.display_image_size();
                let card_x1 = m.shadow_x + img_w + m.mat_pad * 2;
                let card_y1 = m.shadow_top + img_h + m.mat_pad * 2;
                if lx >= m.shadow_x && lx < card_x1 && ly >= m.shadow_top && ly < card_y1 {
                    return LRESULT(HTCLIENT as isize);
                }
                return LRESULT(HTTRANSPARENT as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_mouse {
                track_mouse_leave(hwnd);
                state.tracking_mouse = true;
            }
            if !state.hovered {
                state.hovered = true;
                present_layered_pin(hwnd, state, None);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse = false;
            if state.hovered {
                state.hovered = false;
                present_layered_pin(hwnd, state, None);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if state.docked_top {
                undock_pin(hwnd, state);
                return LRESULT(0);
            }
            if GetKeyState(VK_SHIFT.0 as i32) < 0 {
                // Shift + 左键切换多选，不进入拖动。
                toggle_pin_selection(hwnd);
                let _ = SetForegroundWindow(hwnd);
                return LRESULT(0);
            }
            if state.locked {
                return LRESULT(0);
            }
            clear_pin_selection();
            let mut pre_rc = RECT::default();
            let pre_drag = if GetWindowRect(hwnd, &mut pre_rc).is_ok() {
                Some((pre_rc.left, pre_rc.top))
            } else {
                None
            };
            let _ = ReleaseCapture();
            SendMessageW(
                hwnd,
                WM_NCLBUTTONDOWN,
                WPARAM(HTCAPTION as usize),
                LPARAM(0),
            );
            // 拖动进入系统模态移动循环，返回后重新校验状态指针再决定是否贴顶收起。
            if IsWindow(hwnd).as_bool() {
                let current = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
                if current == ptr {
                    maybe_dock_pin_after_drag(hwnd, &mut *ptr, pre_drag);
                }
            }
            LRESULT(0)
        }
        WM_MBUTTONDOWN => {
            let action = PIN_PREFS.with(|slot| slot.borrow().middle_click);
            if state.docked_top {
                match action {
                    PinMiddleClickAction::Close => {
                        let _ = DestroyWindow(hwnd);
                    }
                    PinMiddleClickAction::Reset => undock_pin(hwnd, state),
                    PinMiddleClickAction::None => {}
                }
                return LRESULT(0);
            }
            match action {
                PinMiddleClickAction::None => {}
                PinMiddleClickAction::Close => {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                PinMiddleClickAction::Reset => {
                    if !state.locked {
                        reset_pin_view(hwnd, state);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let just_restored = state.restored_from_dock_at.take().is_some_and(|at| {
                at.elapsed() < Duration::from_millis(DOCK_UNDOCK_DBLCLICK_GUARD_MS)
            });
            if just_restored {
                // 单击顶部窄条恢复显示时产生的第二次点击，不触发双击动作（避免误关贴图）。
                return LRESULT(0);
            }
            if state.docked_top {
                undock_pin(hwnd, state);
                return LRESULT(0);
            }
            let action = PIN_PREFS.with(|slot| slot.borrow().double_click);
            match action {
                PinDoubleClick::Close => {
                    let _ = DestroyWindow(hwnd);
                }
                PinDoubleClick::Reset => {
                    if !state.locked {
                        reset_pin_view(hwnd, state);
                    }
                }
                PinDoubleClick::None => {}
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if state.docked_top {
                // 顶部收起窄条不支持缩放与调透明度，先单击恢复显示。
                return LRESULT(0);
            }
            let delta = ((wparam.0 >> 16) as i16) as i32;
            if delta == 0 {
                return LRESULT(0);
            }
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            if ctrl {
                let opacity = if delta > 0 {
                    (state.opacity + PIN_OPACITY_STEP).min(MAX_PIN_OPACITY)
                } else {
                    (state.opacity - PIN_OPACITY_STEP).max(MIN_PIN_OPACITY)
                };
                set_pin_opacity(hwnd, state, opacity);
            } else if !state.collapsed && !state.locked {
                let factor = if delta > 0 { 1.1 } else { 1.0 / 1.1 };
                state.scale = (state.scale * factor).clamp(MIN_PIN_SCALE, MAX_PIN_SCALE);
                resize_centered(hwnd, state);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            match vk {
                x if x == VK_ESCAPE.0 => {
                    let _ = DestroyWindow(hwnd);
                }
                x if x == VK_DELETE.0 => {
                    if is_pin_selected(hwnd) && selected_pin_count() >= 2 {
                        batch_close_selected_pins();
                    }
                }
                x if x == b'C' as u16 && ctrl => copy_pin(hwnd, state),
                x if x == b'S' as u16 && ctrl => save_pin(hwnd, state),
                x if x == b'T' as u16 && !ctrl => ocr_pin(state),
                x if x == b'Q' as u16 && !ctrl => scan_pin_qr(state),
                x if x == b'E' as u16 && !ctrl => request_annotate_pin(hwnd, state),
                x if x == b'R' as u16 && shift => rotate_pin_ccw(hwnd, state),
                x if x == b'R' as u16 => rotate_pin_cw(hwnd, state),
                x if x == b'H' as u16 => flip_pin_horizontal(hwnd, state),
                x if x == b'V' as u16 => flip_pin_vertical(hwnd, state),
                x if x == b'0' as u16 => reset_pin_view(hwnd, state),
                _ => {}
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let m = state.metrics();
            let mut rc = RECT::default();
            if state.docked_top {
                // 顶部收起时窗口坐标是窄条位置，图像坐标沿用收起前的原始位置，供关闭归档/再标注使用。
                let (rx, ry) = state
                    .dock_restore_pos
                    .unwrap_or((state.frame.bounds.x, state.frame.bounds.y));
                state.frame.bounds.x = rx + m.img_offset_x();
                state.frame.bounds.y = ry + m.img_offset_y();
            } else if GetWindowRect(hwnd, &mut rc).is_ok() {
                state.frame.bounds.x = rc.left + m.img_offset_x();
                state.frame.bounds.y = rc.top + m.img_offset_y();
            }
            let shutting_down = SHUTTING_DOWN.load(Ordering::SeqCst);
            let id = state.id;
            let suppress_archive = state.suppress_close_archive;
            let image_x = state.frame.bounds.x;
            let image_y = state.frame.bounds.y;
            if !shutting_down {
                if !suppress_archive && crate::config::AppConfig::load().pin_persist_closed {
                    if let Ok(png_bytes) = state.frame.encode_png() {
                        let now = unix_now();
                        let entry = ClosedPinEntry {
                            id,
                            x: image_x,
                            y: image_y,
                            created_at: now,
                            file: closed_pin_file_name(id),
                        };
                        let closed_dir = pins_dir().join(CLOSED_DIR_NAME);
                        if let Err(err) = archive_closed_pin(&closed_dir, entry, &png_bytes, now) {
                            warn!("failed to archive closed pin: {err}");
                        }
                    }
                }
                remove_active_pin_entry(&pins_dir(), id);
            }
            ACTIVE_PINS.with(|v| v.borrow_mut().retain(|&h| h != hwnd));
            CLICK_THROUGH_HWNDS.with(|v| v.borrow_mut().retain(|&h| h != hwnd));
            SELECTED_PINS.with(|v| v.borrow_mut().retain(|&h| h != hwnd));

            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            crate::memory::reclaim_after_transient_close();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_pin_context_menu(hwnd: HWND, ptr: *mut PinState) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };

    let (collapsed, docked_top, topmost, opacity, locked, has_original_text) = {
        let state = &*ptr;
        (
            state.collapsed,
            state.docked_top,
            state.topmost,
            state.opacity,
            state.locked,
            state.original_text.is_some(),
        )
    };
    let selected_count = selected_pin_count();
    let current_selected = is_pin_selected(hwnd);
    let collapse_label = if collapsed {
        w!("展开原尺寸")
    } else {
        w!("折叠为缩略图")
    };
    let topmost_flag = if topmost {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING | MF_UNCHECKED
    };
    let locked_flag = if locked {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING | MF_UNCHECKED
    };

    if docked_top {
        let _ = AppendMenuW(menu, MF_STRING, CMD_PIN_UNDOCK as usize, w!("恢复显示"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    }
    if current_selected && selected_count >= 2 {
        // 多选状态下在菜单顶部显示批量操作，作用于所有选中的贴图。
        let batch_items = [
            (
                CMD_PIN_BATCH_SAVE,
                format!("保存选中贴图 ({selected_count})"),
            ),
            (
                CMD_PIN_BATCH_COPY,
                format!("复制选中贴图文件 ({selected_count})"),
            ),
            (
                CMD_PIN_BATCH_CLOSE,
                format!("关闭选中贴图 ({selected_count})"),
            ),
        ];
        for (command, label) in batch_items {
            let label = HSTRING::from(label);
            let _ = AppendMenuW(menu, MF_STRING, command as usize, &label);
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    }
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_COPY as usize,
        w!("复制图片 (Ctrl+C)"),
    );
    if has_original_text {
        let _ = AppendMenuW(menu, MF_STRING, CMD_PIN_COPY_TEXT as usize, w!("复制原文"));
    }
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_SAVE as usize,
        w!("保存图片 (Ctrl+S)"),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_OCR as usize,
        w!("识别文字 / 翻译 (T)"),
    );
    let _ = AppendMenuW(menu, MF_STRING, CMD_PIN_QR as usize, w!("识别二维码 (Q)"));
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_ANNOTATE as usize,
        w!("编辑标注 (E)"),
    );
    append_image_processing_menu(menu, opacity);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, topmost_flag, CMD_PIN_TOPMOST as usize, w!("窗口置顶"));
    let _ = AppendMenuW(menu, MF_STRING, CMD_PIN_COLLAPSE as usize, collapse_label);
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_CLICK_THROUGH as usize,
        w!("鼠标穿透 (托盘可恢复)"),
    );
    let _ = AppendMenuW(
        menu,
        locked_flag,
        CMD_PIN_LOCK as usize,
        w!("锁定位置与缩放"),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let has_history = !closed_pin_labels().is_empty();
    if has_history {
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_PIN_RESTORE_LAST as usize,
            w!("恢复上次关闭的贴图"),
        );
    }
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_HIDE_ALL as usize,
        w!("隐藏全部贴图"),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_CLOSE as usize,
        w!("关闭贴图 (Esc)"),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_DESTROY as usize,
        w!("销毁贴图（不保留）"),
    );

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    )
    .0 as u32;
    let _ = DestroyMenu(menu);

    // 菜单的消息循环可能关闭贴图，处理命令前确认原窗口状态仍然有效。
    if cmd == 0 || GetWindowLongPtrW(hwnd, GWLP_USERDATA) != ptr as isize {
        return;
    }
    let state = &mut *ptr;
    match cmd {
        cmd if (CMD_PIN_OPACITY_BASE + u32::from(MIN_PIN_OPACITY)
            ..=CMD_PIN_OPACITY_BASE + u32::from(MAX_PIN_OPACITY))
            .contains(&cmd) =>
        {
            set_pin_opacity(hwnd, state, (cmd - CMD_PIN_OPACITY_BASE) as u8);
        }
        CMD_PIN_COPY => copy_pin(hwnd, state),
        CMD_PIN_COPY_TEXT => copy_pin_original_text(hwnd, state),
        CMD_PIN_SAVE => save_pin(hwnd, state),
        CMD_PIN_OCR => ocr_pin(state),
        CMD_PIN_QR => scan_pin_qr(state),
        CMD_PIN_ANNOTATE => request_annotate_pin(hwnd, state),
        CMD_PIN_ROTATE_CW => rotate_pin_cw(hwnd, state),
        CMD_PIN_ROTATE_CCW => rotate_pin_ccw(hwnd, state),
        CMD_PIN_FLIP_H => flip_pin_horizontal(hwnd, state),
        CMD_PIN_FLIP_V => flip_pin_vertical(hwnd, state),
        CMD_PIN_RESET_VIEW => reset_pin_view(hwnd, state),
        CMD_PIN_TOPMOST => toggle_pin_topmost(hwnd, state),
        CMD_PIN_COLLAPSE => toggle_collapse(hwnd, state),
        CMD_PIN_CLICK_THROUGH => enable_click_through(hwnd, state),
        CMD_PIN_LOCK => {
            state.locked = !state.locked;
            present_layered_pin(hwnd, state, None);
        }
        CMD_PIN_RESTORE_LAST => {
            let _ = restore_last_pin();
        }
        CMD_PIN_HIDE_ALL => {
            let _ = toggle_all_pins_visibility();
        }
        CMD_PIN_CLOSE => {
            let _ = DestroyWindow(hwnd);
        }
        CMD_PIN_DESTROY => {
            state.suppress_close_archive = true;
            let _ = DestroyWindow(hwnd);
        }
        CMD_PIN_UNDOCK => undock_pin(hwnd, state),
        CMD_PIN_BATCH_SAVE => batch_save_selected_pins(),
        CMD_PIN_BATCH_COPY => batch_copy_selected_pin_files(),
        CMD_PIN_BATCH_CLOSE => batch_close_selected_pins(),
        _ => {}
    }
}

unsafe fn append_image_processing_menu(parent: HMENU, opacity: u8) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    for (command, label) in [
        (CMD_PIN_ROTATE_CW, w!("顺时针旋转 90° (R)")),
        (CMD_PIN_ROTATE_CCW, w!("逆时针旋转 90° (Shift+R)")),
        (CMD_PIN_FLIP_H, w!("水平镜像 (H)")),
        (CMD_PIN_FLIP_V, w!("垂直镜像 (V)")),
    ] {
        let _ = AppendMenuW(menu, MF_STRING, command as usize, label);
    }
    if let Ok(opacity_menu) = CreatePopupMenu() {
        for percent in (MIN_PIN_OPACITY..=MAX_PIN_OPACITY)
            .step_by(PIN_OPACITY_STEP.into())
            .rev()
        {
            let label = HSTRING::from(format!("{percent}%"));
            let checked = if percent == opacity {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
            let _ = AppendMenuW(
                opacity_menu,
                MF_STRING | checked,
                (CMD_PIN_OPACITY_BASE + u32::from(percent)) as usize,
                &label,
            );
        }
        let label = HSTRING::from(format!("不透明度 {opacity}%（Ctrl + 滚轮）"));
        if AppendMenuW(menu, MF_POPUP, opacity_menu.0 as usize, &label).is_err() {
            let _ = DestroyMenu(opacity_menu);
        }
    }
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_RESET_VIEW as usize,
        w!("还原缩放与不透明度 (0)"),
    );
    if AppendMenuW(parent, MF_POPUP, menu.0 as usize, w!("图像处理")).is_err() {
        let _ = DestroyMenu(menu);
    }
}

fn ocr_pin(state: &PinState) {
    let cfg = crate::config::AppConfig::load();
    let ocr_cfg = cfg.to_ocr_config();
    let translate_cfg = cfg.to_translate_config();
    let action = crate::translate_ui::OcrAutoAction::from_key(&cfg.ocr_after_action);
    match crate::translate_ui::spawn_ocr_window(state.frame.clone(), ocr_cfg, translate_cfg, action)
    {
        Ok(()) => info!("opened OCR window from pinned image"),
        Err(err) => error!("failed to open OCR window for pin: {err}"),
    }
}

fn scan_pin_qr(state: &PinState) {
    let results =
        pureshot_ocr::decode_qr_bgra(&state.frame.bgra, state.frame.width(), state.frame.height());
    if results.is_empty() {
        crate::toast::show_message("未检测到二维码".into(), crate::toast::ToastTone::Info);
        return;
    }
    let copied = if results.len() == 1 {
        results[0].text.clone()
    } else {
        results
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    if let Err(err) = write_text_to_clipboard(&copied) {
        error!("failed to copy pin QR text: {err}");
        crate::toast::show_message("复制二维码内容失败".into(), crate::toast::ToastTone::Error);
        return;
    }
    let preview: String = copied
        .replace(['\r', '\n', '\t'], " ")
        .chars()
        .take(48)
        .collect();
    let title = if results.len() == 1 {
        "已识别并复制二维码".to_string()
    } else {
        format!("已识别 {} 个二维码并复制", results.len())
    };
    crate::toast::show_toast(title, preview, None);
    info!(
        count = results.len(),
        "decoded QR code(s) from pinned image"
    );
}

unsafe fn request_annotate_pin(hwnd: HWND, state: &PinState) {
    let m = state.metrics();
    let mut frame = state.frame.clone();
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_ok() {
        frame.bounds.x = rc.left + m.img_offset_x();
        frame.bounds.y = rc.top + m.img_offset_y();
    }
    if let Err(err) = post_annotation_request(hwnd, frame) {
        error!("failed to open pin annotation editor: {err}");
    }
}

pub fn post_annotation_request(hwnd: HWND, frame: CapturedFrame) -> windows::core::Result<()> {
    let controller = HWND(CONTROLLER_HWND.load(Ordering::Relaxed) as *mut _);
    if controller.0.is_null() {
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_HANDLE,
        ));
    }
    let payload = Box::into_raw(Box::new((hwnd, frame)));
    unsafe {
        let result = PostMessageW(
            controller,
            WM_PIN_ANNOTATE,
            WPARAM(0),
            LPARAM(payload as isize),
        );
        if result.is_err() {
            drop(Box::from_raw(payload));
        }
        result
    }
}

unsafe fn reset_pin_view(hwnd: HWND, state: &mut PinState) {
    if state.locked {
        // 锁定位置与缩放时仅还原不透明度，不改变尺寸与折叠状态。
        if state.opacity != MAX_PIN_OPACITY {
            state.opacity = MAX_PIN_OPACITY;
            present_layered_pin(hwnd, state, None);
        }
        return;
    }
    state.scale = 1.0;
    state.opacity = MAX_PIN_OPACITY;
    state.collapsed = false;
    if state.docked_top {
        undock_pin(hwnd, state);
        return;
    }
    resize_centered(hwnd, state);
}

/// 计算贴图卡片（按当前尺寸）期望位置裁剪进工作区后的左上角坐标。
unsafe fn restored_card_position(hwnd: HWND, state: &PinState, desired: (i32, i32)) -> (i32, i32) {
    let m = state.metrics();
    let (img_w, img_h) = state.display_image_size();
    let win_w = m.total_w(img_w);
    let win_h = m.total_h(img_h);
    let work = work_area_rect_at(desired.0 + win_w / 2, desired.1 + win_h / 2).or_else(|| {
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_ok() {
            work_area_rect_at(rc.left + 1, rc.top + 1)
        } else {
            None
        }
    });
    match work {
        Some(work) => clamp_window_into_work_area(desired.0, desired.1, win_w, win_h, work),
        None => desired,
    }
}

/// 从顶部收起窄条恢复为普通贴图卡片，位置回到收起前（并保证完整落在工作区内）。
unsafe fn undock_pin(hwnd: HWND, state: &mut PinState) {
    if !state.docked_top {
        return;
    }
    state.docked_top = false;
    state.hovered = false;
    let mut rc = RECT::default();
    let bar_pos = if GetWindowRect(hwnd, &mut rc).is_ok() {
        (rc.left, rc.top)
    } else {
        (0, 0)
    };
    let desired = state
        .dock_restore_pos
        .take()
        .unwrap_or((bar_pos.0, bar_pos.1 + DOCK_BAR_HEIGHT + 24));
    let (x, y) = restored_card_position(hwnd, state, desired);
    state.restored_from_dock_at = Some(Instant::now());
    present_layered_pin(hwnd, state, Some(POINT { x, y }));
    info!(x, y, "pin restored from top dock");
}

/// 进入顶部收起状态：窗口缩为紧贴工作区顶边的主题色窄条。
unsafe fn dock_pin_to_top(
    hwnd: HWND,
    state: &mut PinState,
    work: PhysicalRect,
    restore_pos: (i32, i32),
    desired_x: i32,
) {
    let (bar_w, bar_h) = dock_bar_size_px(crate::floating_ui::window_scale_factor(hwnd));
    let bar = docked_bar_rect(work, desired_x, bar_w, bar_h);
    state.docked_top = true;
    state.dock_restore_pos = Some(restore_pos);
    state.hovered = false;
    present_layered_pin(hwnd, state, Some(POINT { x: bar.x, y: bar.y }));
    info!(
        x = bar.x,
        y = bar.y,
        width = bar.width,
        height = bar.height,
        "pin docked to top edge"
    );
}

/// 系统拖动循环结束后检查贴图是否被拖到工作区顶边，是则收起为顶部窄条。
unsafe fn maybe_dock_pin_after_drag(
    hwnd: HWND,
    state: &mut PinState,
    pre_drag: Option<(i32, i32)>,
) {
    if state.locked || state.docked_top {
        return;
    }
    if !crate::config::AppConfig::load().pin_hide_to_top {
        return;
    }
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_err() {
        return;
    }
    let win_w = (rc.right - rc.left).max(1);
    let win_h = (rc.bottom - rc.top).max(1);
    let Some(work) = work_area_rect_at(rc.left + win_w / 2, rc.top + win_h / 2) else {
        return;
    };
    let threshold = dock_threshold_px(crate::floating_ui::window_scale_factor(hwnd));
    let window_rect = PhysicalRect::new(rc.left, rc.top, win_w as u32, win_h as u32);
    if !drag_should_dock(pre_drag, (rc.left, rc.top), window_rect, work, threshold) {
        return;
    }
    let restore_pos = pre_drag.unwrap_or((rc.left, work.y + 24));
    dock_pin_to_top(hwnd, state, work, restore_pos, rc.left);
}

unsafe fn set_pin_opacity(hwnd: HWND, state: &mut PinState, opacity: u8) {
    if state.opacity != opacity {
        state.opacity = opacity;
        present_layered_pin(hwnd, state, None);
    }
}

unsafe fn toggle_pin_topmost(hwnd: HWND, state: &mut PinState) {
    state.topmost = !state.topmost;
    let insert_after = if state.topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    let _ = SetWindowPos(
        hwnd,
        insert_after,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
    );
    present_layered_pin(hwnd, state, None);
}

unsafe fn copy_pin(hwnd: HWND, state: &PinState) {
    match write_image_to_clipboard(&state.frame) {
        Ok(()) => {
            info!("copied pinned image to clipboard");
            maybe_close_after_copy(hwnd);
        }
        Err(err) => error!("clipboard write failed: {err}"),
    }
}

unsafe fn copy_pin_original_text(hwnd: HWND, state: &PinState) {
    let Some(text) = state.original_text.clone() else {
        return;
    };
    match write_text_to_clipboard(&text) {
        Ok(()) => {
            info!("copied pinned original text to clipboard");
            maybe_close_after_copy(hwnd);
        }
        Err(err) => {
            error!("failed to copy pinned original text: {err}");
            crate::toast::show_message("复制原文失败".into(), crate::toast::ToastTone::Error);
        }
    }
}

unsafe fn maybe_close_after_copy(hwnd: HWND) {
    let copy_close = PIN_PREFS.with(|slot| slot.borrow().copy_close);
    if copy_close {
        let _ = DestroyWindow(hwnd);
    }
}

fn save_pin(hwnd: HWND, state: &PinState) {
    let cfg = crate::config::AppConfig::load();
    let format = ImageFileFormat::from_key(&cfg.save_image_format);
    let jpeg_quality = cfg.save_jpeg_quality.clamp(1, 100) as u8;
    let png_level = PngCompressionLevel::from_key(&cfg.png_compression);
    match save_image_with_dialog_named(hwnd, &state.frame, format, jpeg_quality, png_level, None) {
        Ok(Some(path)) => info!(path = %path.display(), "saved pinned image"),
        Ok(None) => {}
        Err(err) => error!("failed to save pinned image: {err}"),
    }
}

/// 为批量保存生成不与磁盘已有文件或本批已占用路径冲突的文件名。
fn unique_batch_save_path(
    dir: &Path,
    base_name_with_ext: &str,
    reserved: &mut HashSet<PathBuf>,
) -> PathBuf {
    let file_name = Path::new(base_name_with_ext)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("pin.png");
    let base = Path::new(file_name);
    let stem = base
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("pin");
    let ext = base
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_string);
    let mut index = 0u32;
    loop {
        let candidate_name = if index == 0 {
            file_name.to_string()
        } else {
            match &ext {
                Some(ext) => format!("{stem}_{index}.{ext}"),
                None => format!("{stem}_{index}"),
            }
        };
        let candidate = dir.join(candidate_name);
        if !reserved.contains(&candidate) && !candidate.exists() {
            reserved.insert(candidate.clone());
            return candidate;
        }
        index = index.saturating_add(1);
    }
}

/// 按当前保存格式把多张贴图写入目录，返回 `(成功数, 失败数)`；单张失败不中断其余保存。
fn save_pin_frames_to_dir(
    dir: &Path,
    base_name_with_ext: &str,
    frames: &[CapturedFrame],
    format: ImageFileFormat,
    jpeg_quality: u8,
    png_level: PngCompressionLevel,
) -> (usize, usize) {
    let mut reserved = HashSet::new();
    let mut saved = 0usize;
    let mut failed = 0usize;
    for frame in frames {
        let path = unique_batch_save_path(dir, base_name_with_ext, &mut reserved);
        match save_frame_to_path(&path, frame, format, jpeg_quality, png_level) {
            Ok(()) => {
                saved += 1;
                info!(path = %path.display(), "saved selected pinned image");
            }
            Err(err) => {
                failed += 1;
                error!(path = %path.display(), "failed to save selected pinned image: {err}");
            }
        }
    }
    (saved, failed)
}

/// 批量复制贴图文件到剪贴板时使用的临时目录。
fn pin_clipboard_dir() -> PathBuf {
    std::env::temp_dir().join("PureShot").join("pin_clipboard")
}

/// 把选中贴图重新编码为 PNG 写入临时目录（先清掉上次残留），返回文件路径列表。
fn write_pin_export_files(dir: &Path, frames: &[CapturedFrame]) -> std::io::Result<Vec<PathBuf>> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    fs::create_dir_all(dir)?;
    let mut paths = Vec::with_capacity(frames.len());
    for (index, frame) in frames.iter().enumerate() {
        let bytes = frame
            .encode_png()
            .map_err(|err| std::io::Error::other(err.to_string()))?;
        let path = dir.join(format!("pin_{:02}.png", index + 1));
        fs::write(&path, bytes)?;
        paths.push(path);
    }
    Ok(paths)
}

unsafe fn collect_selected_pin_frames() -> Vec<CapturedFrame> {
    selected_pin_hwnds()
        .into_iter()
        .filter_map(|h| {
            let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *const PinState;
            if ptr.is_null() {
                None
            } else {
                Some((*ptr).frame.clone())
            }
        })
        .collect()
}

fn batch_save_selected_pins() {
    let frames = unsafe { collect_selected_pin_frames() };
    if frames.is_empty() {
        return;
    }
    let cfg = crate::config::AppConfig::load();
    let dir_text = cfg.save_dir.trim();
    if dir_text.is_empty() {
        warn!("cannot batch save selected pins: default save directory is empty");
        crate::toast::show_message(
            "未配置默认保存目录，请先在设置中填写".into(),
            crate::toast::ToastTone::Error,
        );
        return;
    }
    let dir = PathBuf::from(dir_text);
    if let Err(err) = fs::create_dir_all(&dir) {
        error!(dir = %dir.display(), "failed to create directory for batch save: {err}");
        crate::toast::show_message(
            format!("创建保存目录失败：{err}"),
            crate::toast::ToastTone::Error,
        );
        return;
    }
    let format = ImageFileFormat::from_key(&cfg.save_image_format);
    let jpeg_quality = cfg.save_jpeg_quality.clamp(1, 100) as u8;
    let png_level = PngCompressionLevel::from_key(&cfg.png_compression);
    let base_name = cfg.format_auto_save_filename_with("", "", "");
    let (saved, failed) =
        save_pin_frames_to_dir(&dir, &base_name, &frames, format, jpeg_quality, png_level);
    let dir_label = dir.display();
    match (saved, failed) {
        (count, 0) => {
            info!(count, dir = %dir_label, "saved selected pins");
            crate::toast::show_message(
                format!("已保存 {count} 张贴图到 {dir_label}"),
                crate::toast::ToastTone::Success,
            );
        }
        (0, failed) => {
            error!(failed, dir = %dir_label, "failed to save selected pins");
            crate::toast::show_message(
                format!("{failed} 张贴图保存失败"),
                crate::toast::ToastTone::Error,
            );
        }
        (saved, failed) => {
            warn!(saved, failed, dir = %dir_label, "partially saved selected pins");
            crate::toast::show_message(
                format!("已保存 {saved} 张，{failed} 张保存失败"),
                crate::toast::ToastTone::Error,
            );
        }
    }
}

fn batch_copy_selected_pin_files() {
    let frames = unsafe { collect_selected_pin_frames() };
    if frames.is_empty() {
        return;
    }
    let dir = pin_clipboard_dir();
    match write_pin_export_files(&dir, &frames) {
        Ok(paths) => match write_files_to_clipboard(&paths) {
            Ok(()) => {
                info!(
                    count = paths.len(),
                    "copied selected pin files to clipboard"
                );
                crate::toast::show_message(
                    format!(
                        "已复制 {} 张贴图文件，可粘贴到资源管理器或聊天窗口",
                        paths.len()
                    ),
                    crate::toast::ToastTone::Success,
                );
            }
            Err(err) => {
                error!("failed to copy selected pin files to clipboard: {err}");
                crate::toast::show_message(
                    "复制贴图文件到剪贴板失败".into(),
                    crate::toast::ToastTone::Error,
                );
            }
        },
        Err(err) => {
            error!("failed to write pin export files: {err}");
            crate::toast::show_message(
                "写入临时贴图文件失败".into(),
                crate::toast::ToastTone::Error,
            );
        }
    }
}

unsafe fn batch_close_selected_pins() {
    let targets = selected_pin_hwnds();
    if targets.is_empty() {
        return;
    }
    SELECTED_PINS.with(|v| v.borrow_mut().clear());
    for hwnd in targets {
        if IsWindow(hwnd).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
    info!("closed selected pins");
}

unsafe fn enable_click_through(hwnd: HWND, state: &mut PinState) {
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    SetWindowLongW(hwnd, GWL_EXSTYLE, (ex | WS_EX_TRANSPARENT.0) as i32);
    state.click_through = true;
    state.hovered = false;
    present_layered_pin(hwnd, state, None);
    CLICK_THROUGH_HWNDS.with(|v| {
        let mut list = v.borrow_mut();
        if !list.contains(&hwnd) {
            list.push(hwnd);
        }
    });
}

unsafe fn toggle_collapse(hwnd: HWND, state: &mut PinState) {
    if state.docked_top {
        state.docked_top = false;
        state.hovered = false;
        state.collapsed = !state.collapsed;
        let mut rc = RECT::default();
        let fallback = if GetWindowRect(hwnd, &mut rc).is_ok() {
            (rc.left, rc.top + DOCK_BAR_HEIGHT + 24)
        } else {
            (state.frame.bounds.x, state.frame.bounds.y)
        };
        let desired = state.dock_restore_pos.take().unwrap_or(fallback);
        let (x, y) = restored_card_position(hwnd, state, desired);
        state.restored_from_dock_at = Some(Instant::now());
        present_layered_pin(hwnd, state, Some(POINT { x, y }));
        return;
    }
    state.collapsed = !state.collapsed;
    let mut rc = RECT::default();
    let pos = if GetWindowRect(hwnd, &mut rc).is_ok() {
        Some(POINT {
            x: rc.left,
            y: rc.top,
        })
    } else {
        None
    };
    present_layered_pin(hwnd, state, pos);
}

fn rotate_frame_cw(frame: &CapturedFrame) -> Option<CapturedFrame> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let mut rotated = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let dst_x = h - 1 - y;
            let dst_y = x;
            let dst = (dst_y * h + dst_x) * 4;
            rotated[dst..dst + 4].copy_from_slice(&frame.bgra[src..src + 4]);
        }
    }
    let bounds = PhysicalRect::new(frame.bounds.x, frame.bounds.y, h as u32, w as u32);
    CapturedFrame::new(bounds, rotated).ok()
}

fn rotate_frame_ccw(frame: &CapturedFrame) -> Option<CapturedFrame> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let mut rotated = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let dst_x = y;
            let dst_y = w - 1 - x;
            let dst = (dst_y * h + dst_x) * 4;
            rotated[dst..dst + 4].copy_from_slice(&frame.bgra[src..src + 4]);
        }
    }
    let bounds = PhysicalRect::new(frame.bounds.x, frame.bounds.y, h as u32, w as u32);
    CapturedFrame::new(bounds, rotated).ok()
}

fn flip_frame_horizontal(frame: &mut CapturedFrame) {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    for y in 0..h {
        let row = &mut frame.bgra[y * w * 4..(y + 1) * w * 4];
        let pixels = row.as_chunks_mut::<4>().0;
        pixels.reverse();
    }
}

fn flip_frame_vertical(frame: &mut CapturedFrame) {
    let stride = frame.width() as usize * 4;
    let h = frame.height() as usize;
    for y in 0..(h / 2) {
        let top = y * stride;
        let bot = (h - 1 - y) * stride;
        let (head, tail) = frame.bgra.split_at_mut(bot);
        head[top..top + stride].swap_with_slice(&mut tail[..stride]);
    }
}

unsafe fn rotate_pin_cw(hwnd: HWND, state: &mut PinState) {
    if let Some(new_frame) = rotate_frame_cw(&state.frame) {
        state.frame = new_frame;
        if !state.collapsed && !state.docked_top {
            resize_centered(hwnd, state);
        } else {
            present_layered_pin(hwnd, state, None);
        }
    }
}

unsafe fn rotate_pin_ccw(hwnd: HWND, state: &mut PinState) {
    if let Some(new_frame) = rotate_frame_ccw(&state.frame) {
        state.frame = new_frame;
        if !state.collapsed && !state.docked_top {
            resize_centered(hwnd, state);
        } else {
            present_layered_pin(hwnd, state, None);
        }
    }
}

unsafe fn flip_pin_horizontal(hwnd: HWND, state: &mut PinState) {
    flip_frame_horizontal(&mut state.frame);
    present_layered_pin(hwnd, state, None);
}

unsafe fn flip_pin_vertical(hwnd: HWND, state: &mut PinState) {
    flip_frame_vertical(&mut state.frame);
    present_layered_pin(hwnd, state, None);
}

unsafe fn resize_centered(hwnd: HWND, state: &PinState) {
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_err() {
        present_layered_pin(hwnd, state, None);
        return;
    }
    let m = state.metrics();
    let (img_w, img_h) = state.display_image_size();
    let new_w = m.total_w(img_w);
    let new_h = m.total_h(img_h);
    let cx = (rc.left + rc.right) / 2;
    let cy = (rc.top + rc.bottom) / 2;
    present_layered_pin(
        hwnd,
        state,
        Some(POINT {
            x: cx - new_w / 2,
            y: cy - new_h / 2,
        }),
    );
}

/// 生成贴图悬浮卡片（自然多层投影 + 浅珠光底座 + 精雕描边 + 抗锯齿截图内容）或顶部收起窄条的预乘 BGRA 缓冲，
/// 并通过 `UpdateLayeredWindow` 原子提交，避免缩放/悬停/调透明度时的闪烁。
unsafe fn present_layered_pin(hwnd: HWND, state: &PinState, pos: Option<POINT>) {
    let (win_w, win_h, premul_bgra) = if state.docked_top {
        let (bar_w, bar_h) = dock_bar_size_px(crate::floating_ui::window_scale_factor(hwnd));
        compose_docked_bar_premul(bar_w, bar_h, state.hovered)
    } else {
        let (img_w, img_h) = state.display_image_size();
        compose_pin_card_premul(
            &state.frame,
            img_w,
            img_h,
            state.elevated_card,
            state.topmost,
            state.hovered,
            is_pin_selected(hwnd),
        )
    };
    commit_layered_bitmap(hwnd, state.opacity, win_w, win_h, &premul_bgra, pos);
}

/// 把预乘 BGRA 位图提交到分层窗口；不改变窗口位置时保持当前位置。
unsafe fn commit_layered_bitmap(
    hwnd: HWND,
    pin_opacity: u8,
    win_w: i32,
    win_h: i32,
    premul_bgra: &[u8],
    pos: Option<POINT>,
) {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: win_w,
            biHeight: -win_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let screen_dc = GetDC(HWND::default());
    let mem_dc = CreateCompatibleDC(screen_dc);
    let mut bits = null_mut();
    if let Ok(bmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
        let prev = SelectObject(mem_dc, bmp);
        std::ptr::copy_nonoverlapping(premul_bgra.as_ptr(), bits as *mut u8, premul_bgra.len());

        let dst_pos = pos.unwrap_or_else(|| {
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                POINT {
                    x: rc.left,
                    y: rc.top,
                }
            } else {
                POINT::default()
            }
        });
        let win_size = SIZE {
            cx: win_w,
            cy: win_h,
        };
        let src_pt = POINT { x: 0, y: 0 };
        // 穿透时临时降低显示不透明度，解除穿透后沿用用户选择的数值。
        let click_through = (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0) != 0;
        let opacity = if click_through {
            pin_opacity.min(70)
        } else {
            pin_opacity
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: (u16::from(opacity) * 255 / 100) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            Some(&dst_pos),
            Some(&win_size),
            mem_dc,
            Some(&src_pt),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        SelectObject(mem_dc, prev);
        let _ = DeleteObject(bmp);
    }
    let _ = DeleteDC(mem_dc);
    let _ = ReleaseDC(HWND::default(), screen_dc);
}

/// 合成顶部收起窄条的不透明预乘 BGRA 图像：主题蓝底 + 居中的白色提示文字，悬停时底色变亮。
fn compose_docked_bar_premul(width: i32, height: i32, hovered: bool) -> (i32, i32, Vec<u8>) {
    let w = width.max(1);
    let h = height.max(1);
    let fill = if hovered { ACCENT_ON_DARK } else { ACCENT };
    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    for px in bgra.as_chunks_mut::<4>().0 {
        *px = [fill.b, fill.g, fill.r, 255];
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let font_px = ((h as f32) * (12.5 / DOCK_BAR_HEIGHT as f32)).clamp(10.0, 40.0);
    unsafe {
        let dc = CreateCompatibleDC(HDC::default());
        let mut bits = null_mut();
        if let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let prev_bmp = SelectObject(dc, bmp);
            let brush = CreateSolidBrush(COLORREF(
                (fill.r as u32) | ((fill.g as u32) << 8) | ((fill.b as u32) << 16),
            ));
            let full_rc = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            FillRect(dc, &full_rc, brush);
            let _ = DeleteObject(brush);

            let (text_w, text_h) =
                measure_multiline_text(DOCK_BAR_LABEL, (w - 16).max(1) as f32, font_px, false);
            let left = ((w - text_w) / 2).max(8);
            let top = ((h - text_h) / 2).max(0);
            let text_rect = PhysicalRect::new(
                left,
                top,
                (w - left * 2).max(0) as u32,
                (h - top).max(0) as u32,
            );
            draw_multiline_text(
                dc,
                text_rect,
                DOCK_BAR_LABEL,
                font_px,
                false,
                Rgba::new(0xFF, 0xFF, 0xFF, 0xFF),
            );

            let slice = std::slice::from_raw_parts(bits as *const u8, bgra.len());
            bgra.copy_from_slice(slice);
            for px in bgra.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }

            SelectObject(dc, prev_bmp);
            let _ = DeleteObject(bmp);
        }
        let _ = DeleteDC(dc);
    }
    (w, h, bgra)
}

/// 合成贴图边框和光晕的预乘 BGRA 图像。
fn compose_pin_card_premul(
    frame: &CapturedFrame,
    img_w: i32,
    img_h: i32,
    elevated_card: bool,
    topmost: bool,
    hovered: bool,
    selected: bool,
) -> (i32, i32, Vec<u8>) {
    let m = PinChromeMetrics::for_style(elevated_card);
    let win_w = m.total_w(img_w);
    let win_h = m.total_h(img_h);
    let w_usize = win_w as usize;
    let h_usize = win_h as usize;
    let mut buf = vec![0u8; w_usize * h_usize * 4];

    let card_x = m.shadow_x;
    let card_y = m.shadow_top;
    let card_w = img_w + m.mat_pad * 2;
    let card_h = img_h + m.mat_pad * 2;
    let card_cx = card_x as f32 + card_w as f32 * 0.5;
    let card_cy = card_y as f32 + card_h as f32 * 0.5;
    let card_hx = card_w as f32 * 0.5 - m.card_radius;
    let card_hy = card_h as f32 * 0.5 - m.card_radius;

    let img_x = m.img_offset_x();
    let img_y = m.img_offset_y();

    let use_accent_glow = elevated_card && topmost;
    let (border, border_alpha, glow, glow_peak, glow_sigma, dark_ambient_peak) = if selected {
        // 多选高亮：亮蓝描边 + 更强的外发光，与悬停/置顶状态明显区分。
        (ACCENT_ON_DARK, 1.0, ACCENT_ON_DARK, 0.85, 5.2, 0.22f32)
    } else {
        let (border, border_alpha) = if hovered {
            (ACCENT_ON_DARK, 0.98)
        } else if use_accent_glow {
            (ACCENT, 0.94)
        } else if topmost {
            (TEXT_HINT, 0.80)
        } else {
            (TEXT_SECONDARY, 0.72)
        };

        let (glow, glow_peak, glow_sigma) = if use_accent_glow {
            if hovered {
                (ACCENT_ON_DARK, 0.60, 5.1)
            } else {
                (ACCENT, 0.48, 4.7)
            }
        } else if elevated_card {
            (FLOATING_BG, 0.28, 4.8)
        } else {
            (TOOLBAR_ICON, 0.20, 3.4)
        };
        let dark_ambient_peak = if use_accent_glow { 0.14f32 } else { 0.0f32 };
        (
            border,
            border_alpha,
            glow,
            glow_peak,
            glow_sigma,
            dark_ambient_peak,
        )
    };

    // 第一阶段：绘制外圈柔和外发光投影与紧贴截图的 1px 精致边框（跳过内部截图区，零多余开销）。
    for py in 0..win_h {
        let fy = py as f32 + 0.5;
        let dy_card = (fy - card_cy).abs() - card_hy;
        let dy_amb = (fy - (card_cy + 1.5)).abs() - card_hy;
        let row_off = py as usize * w_usize;
        let in_img_y = py >= img_y && py < img_y + img_h;

        for px in 0..win_w {
            if in_img_y && px >= img_x && px < img_x + img_w {
                continue;
            }
            let fx = px as f32 + 0.5;
            let dx_card = (fx - card_cx).abs() - card_hx;
            let d_card = sd_rounded_box(dx_card, dy_card, m.card_radius);
            let card_cov = (0.5 - d_card).clamp(0.0, 1.0);

            let mut dst_r = 0.0f32;
            let mut dst_g = 0.0f32;
            let mut dst_b = 0.0f32;
            let mut dst_a = 0.0f32;

            if card_cov < 1.0 {
                let d_out = d_card.max(0.0);
                // 先铺一层极淡的深色环境影，确保贴在纯白底色网页上也能保持轻盈层次感。
                if dark_ambient_peak > 0.0 {
                    let d_amb = sd_rounded_box(dx_card, dy_amb, m.card_radius).max(0.0);
                    let aa = dark_ambient_peak * (-(d_amb / 4.2).powf(1.6)).exp();
                    if aa > 0.002 {
                        dst_r = f32::from(FLOATING_BG.r) * aa;
                        dst_g = f32::from(FLOATING_BG.g) * aa;
                        dst_b = f32::from(FLOATING_BG.b) * aa;
                        dst_a = aa;
                    }
                }
                // 再叠加主题光晕或中性投影。
                let ga = glow_peak * (-(d_out / glow_sigma).powf(1.55)).exp();
                if ga > 0.002 {
                    let inv = 1.0 - ga;
                    dst_r = f32::from(glow.r) * ga + dst_r * inv;
                    dst_g = f32::from(glow.g) * ga + dst_g * inv;
                    dst_b = f32::from(glow.b) * ga + dst_b * inv;
                    dst_a = ga + dst_a * inv;
                }
            }

            if card_cov > 0.0 {
                let ba = border_alpha * card_cov;
                let inv_b = 1.0 - ba;
                dst_r = f32::from(border.r) * ba + dst_r * inv_b;
                dst_g = f32::from(border.g) * ba + dst_g * inv_b;
                dst_b = f32::from(border.b) * ba + dst_b * inv_b;
                dst_a = ba + dst_a * inv_b;
            }

            if dst_a > 0.001 {
                let idx = (row_off + px as usize) * 4;
                let a_u8 = (dst_a * 255.0).round().clamp(0.0, 255.0) as u8;
                buf[idx] = dst_b.round().clamp(0.0, a_u8 as f32) as u8;
                buf[idx + 1] = dst_g.round().clamp(0.0, a_u8 as f32) as u8;
                buf[idx + 2] = dst_r.round().clamp(0.0, a_u8 as f32) as u8;
                buf[idx + 3] = a_u8;
            }
        }
    }

    // 第二阶段：将截图原像素完整绘制进内框（1:1 原尺寸走高速直拷，缩放走双线性插值），零裁切零留白。
    let src_w = frame.width() as usize;
    let src_h = frame.height() as usize;
    let is_identity = src_w as i32 == img_w && src_h as i32 == img_h;
    let scale_x = src_w as f32 / img_w.max(1) as f32;
    let scale_y = src_h as f32 / img_h.max(1) as f32;

    for iy in 0..img_h {
        let py = img_y + iy;
        let row_dst = py as usize * w_usize;
        if is_identity {
            let src_row = &frame.bgra[iy as usize * src_w * 4..(iy as usize + 1) * src_w * 4];
            let dst_start = (row_dst + img_x as usize) * 4;
            let dst_row = &mut buf[dst_start..dst_start + src_w * 4];
            for (s, d) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                *d = [s[0], s[1], s[2], 255];
            }
        } else {
            for ix in 0..img_w {
                let (sb, sg, sr) =
                    sample_bilinear_bgra(&frame.bgra, src_w, src_h, ix, iy, scale_x, scale_y);
                let idx = (row_dst + (img_x + ix) as usize) * 4;
                buf[idx] = sb;
                buf[idx + 1] = sg;
                buf[idx + 2] = sr;
                buf[idx + 3] = 255;
            }
        }
    }

    (win_w, win_h, buf)
}

#[inline]
fn sd_rounded_box(dx: f32, dy: f32, radius: f32) -> f32 {
    let ox = dx.max(0.0);
    let oy = dy.max(0.0);
    let outside = (ox * ox + oy * oy).sqrt();
    let inside = dx.max(dy).min(0.0);
    outside + inside - radius
}

#[inline]
fn sample_bilinear_bgra(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dx: i32,
    dy: i32,
    scale_x: f32,
    scale_y: f32,
) -> (u8, u8, u8) {
    let fx = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (src_w - 1) as f32);
    let fy = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(src_w - 1);
    let y1 = (y0 + 1).min(src_h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    let i00 = (y0 * src_w + x0) * 4;
    let i10 = (y0 * src_w + x1) * 4;
    let i01 = (y1 * src_w + x0) * 4;
    let i11 = (y1 * src_w + x1) * 4;

    let b = src[i00] as f32 * w00
        + src[i10] as f32 * w10
        + src[i01] as f32 * w01
        + src[i11] as f32 * w11;
    let g = src[i00 + 1] as f32 * w00
        + src[i10 + 1] as f32 * w10
        + src[i01 + 1] as f32 * w01
        + src[i11 + 1] as f32 * w11;
    let r = src[i00 + 2] as f32 * w00
        + src[i10 + 2] as f32 * w10
        + src[i01 + 2] as f32 * w01
        + src[i11 + 2] as f32 * w11;
    (
        b.round().clamp(0.0, 255.0) as u8,
        g.round().clamp(0.0, 255.0) as u8,
        r.round().clamp(0.0, 255.0) as u8,
    )
}

fn parse_hex_color(s: &str) -> Option<Rgba> {
    let hex = s.strip_prefix('#')?;
    // 用 get 按字符边界取子串：字节长度命中分支但含多字节字符时返回 None 而不是 panic。
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(hex.get(0..2)?, 16).ok()?;
            let g = u8::from_str_radix(hex.get(2..4)?, 16).ok()?;
            let b = u8::from_str_radix(hex.get(4..6)?, 16).ok()?;
            Some(Rgba::new(r, g, b, 255))
        }
        3 => {
            let r = u8::from_str_radix(hex.get(0..1)?, 16).ok()? * 17;
            let g = u8::from_str_radix(hex.get(1..2)?, 16).ok()? * 17;
            let b = u8::from_str_radix(hex.get(2..3)?, 16).ok()? * 17;
            Some(Rgba::new(r, g, b, 255))
        }
        _ => None,
    }
}

fn render_color_card(color: Rgba) -> CapturedFrame {
    let label = format!("{}\n{}", color.to_hex(), color.to_rgb_string());
    let w = 240i32;
    let h = 112i32;
    render_card_bitmap(w, h, Some(color), &label)
}

fn render_text_card(text: &str) -> CapturedFrame {
    let clipped: String = text.chars().take(600).collect();
    let max_w = 420i32;
    let pad = 16i32;

    let (tw, th) = measure_multiline_text(&clipped, (max_w - pad * 2) as f32, 15.0, false);
    let w = (tw + pad * 2).clamp(160, max_w);
    let h = (th + pad * 2).clamp(56, 360);

    render_card_bitmap(w, h, None, &clipped)
}

fn render_card_bitmap(w: i32, h: i32, swatch: Option<Rgba>, text: &str) -> CapturedFrame {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![255u8; (w as usize) * (h as usize) * 4];
    unsafe {
        let dc = CreateCompatibleDC(HDC::default());
        let mut bits = null_mut();
        if let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let prev_bmp = SelectObject(dc, bmp);
            let bg_brush = CreateSolidBrush(COLORREF(0x00FF_FFFF));
            let full_rc = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            FillRect(dc, &full_rc, bg_brush);
            let _ = DeleteObject(bg_brush);

            let text_left = if let Some(c) = swatch {
                let sw_brush = CreateSolidBrush(COLORREF(
                    (c.r as u32) | ((c.g as u32) << 8) | ((c.b as u32) << 16),
                ));
                let sw_rc = RECT {
                    left: 14,
                    top: 14,
                    right: 88,
                    bottom: h - 14,
                };
                FillRect(dc, &sw_rc, sw_brush);
                let _ = DeleteObject(sw_brush);
                104
            } else {
                16
            };

            let text_top = if swatch.is_some() { 32 } else { 14 };
            let text_rect = PhysicalRect::new(
                text_left,
                text_top,
                (w - 14 - text_left).max(0) as u32,
                (h - 14 - text_top).max(0) as u32,
            );
            draw_multiline_text(
                dc,
                text_rect,
                text,
                if swatch.is_some() { 14.5 } else { 15.0 },
                swatch.is_some(),
                Rgba::new(0x1F, 0x23, 0x29, 0xFF),
            );

            let slice = std::slice::from_raw_parts(bits as *const u8, bgra.len());
            bgra.copy_from_slice(slice);
            for px in bgra.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }

            SelectObject(dc, prev_bmp);
            let _ = DeleteObject(bmp);
        }
        let _ = DeleteDC(dc);
    }

    CapturedFrame::new(PhysicalRect::new(0, 0, w as u32, h as u32), bgra)
        .expect("card dimensions are valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_2x3_frame() -> CapturedFrame {
        // 2x3 图像，每个像素 B 通道写入 1..=6 便于验证变换坐标。
        let bgra = vec![
            1, 0, 0, 255, 2, 0, 0, 255, // y=0: [1, 2]
            3, 0, 0, 255, 4, 0, 0, 255, // y=1: [3, 4]
            5, 0, 0, 255, 6, 0, 0, 255, // y=2: [5, 6]
        ];
        CapturedFrame::new(PhysicalRect::new(10, 20, 2, 3), bgra).unwrap()
    }

    fn blue_grid(frame: &CapturedFrame) -> Vec<u8> {
        frame.bgra.as_chunks::<4>().0.iter().map(|p| p[0]).collect()
    }

    #[test]
    fn rotate_cw_and_ccw_are_inverses() {
        let f = sample_2x3_frame();
        let cw = rotate_frame_cw(&f).unwrap();
        assert_eq!((cw.width(), cw.height()), (3, 2));
        // 顺时针 90° 后：行 0 = [5, 3, 1]，行 1 = [6, 4, 2]
        assert_eq!(blue_grid(&cw), vec![5, 3, 1, 6, 4, 2]);

        let back = rotate_frame_ccw(&cw).unwrap();
        assert_eq!((back.width(), back.height()), (2, 3));
        assert_eq!(blue_grid(&back), vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn flip_horizontal_and_vertical() {
        let mut f = sample_2x3_frame();
        flip_frame_horizontal(&mut f);
        assert_eq!(blue_grid(&f), vec![2, 1, 4, 3, 6, 5]);
        flip_frame_vertical(&mut f);
        assert_eq!(blue_grid(&f), vec![6, 5, 4, 3, 2, 1]);
    }

    #[test]
    fn parse_hex_color_rejects_non_ascii_without_panicking() {
        // 「中文」是 6 字节，会命中 6 位分支；必须安全返回 None 而不是在非字符边界 panic。
        assert_eq!(parse_hex_color("#中文"), None);
        assert_eq!(parse_hex_color("#中"), None);
        assert_eq!(
            parse_hex_color("#12ab34"),
            Some(Rgba::new(0x12, 0xAB, 0x34, 255))
        );
    }

    #[test]
    fn elevated_pin_card_keeps_premul_invariant_and_theme_glow_border() {
        // 模拟深色截图（例如 VS Code 编辑器区域）
        let w = 64u32;
        let h = 48u32;
        let mut dark = vec![0u8; (w * h * 4) as usize];
        for px in dark.as_chunks_mut::<4>().0 {
            *px = [30, 28, 26, 255];
        }
        let frame = CapturedFrame::new(PhysicalRect::new(0, 0, w, h), dark).unwrap();
        let (win_w, win_h, buf) =
            compose_pin_card_premul(&frame, w as i32, h as i32, true, true, false, false);
        let m = PinChromeMetrics::for_style(true);
        assert_eq!(win_w, m.total_w(w as i32));
        assert_eq!(win_h, m.total_h(h as i32));

        // 1. 全图满足预乘 Alpha 约束（B/G/R <= A），避免 UpdateLayeredWindow 边缘发亮伪影
        for px in buf.as_chunks::<4>().0 {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }

        // 2. 紧贴原图的边框使用主题蓝。
        let border_idx = (m.shadow_top as usize * win_w as usize + (win_w / 2) as usize) * 4;
        assert!(buf[border_idx + 3] > 200);
        assert!(buf[border_idx] > buf[border_idx + 2] + 100);

        // 3. 外圈存在柔和的蓝色投影。
        let glow_idx = ((m.shadow_top - 4) as usize * win_w as usize + (win_w / 2) as usize) * 4;
        assert!(
            buf[glow_idx + 3] > 15 && buf[glow_idx + 3] < 160,
            "expected soft theme glow alpha, got {}",
            buf[glow_idx + 3]
        );
        assert!(buf[glow_idx] > buf[glow_idx + 2]);

        // 4. 截图四角与中心像素 1:1 原样保留（无白边裁切）
        let top_left_img =
            (m.img_offset_y() as usize * win_w as usize + m.img_offset_x() as usize) * 4;
        assert_eq!(&buf[top_left_img..top_left_img + 4], &[30, 28, 26, 255]);
    }

    fn temp_test_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.temp")
            .join(format!("pin_test_{name}_{}_{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_entry(id: u64, created_at: u64, file: &str) -> PinIndexEntry {
        PinIndexEntry {
            id,
            x: 10,
            y: 20,
            scale: 1.0,
            opacity: 100,
            topmost: false,
            click_through: false,
            collapsed: false,
            locked: false,
            created_at,
            file: file.to_string(),
        }
    }

    fn make_closed(id: u64, x: i32, y: i32, created_at: u64, file: &str) -> ClosedPinEntry {
        ClosedPinEntry {
            id,
            x,
            y,
            created_at,
            file: file.to_string(),
        }
    }

    #[test]
    fn pin_index_roundtrip_and_robust_parsing() {
        let entries = vec![
            PinIndexEntry {
                id: 1,
                x: -100,
                y: 200,
                scale: 1.25,
                opacity: 80,
                topmost: true,
                click_through: false,
                collapsed: false,
                locked: true,
                created_at: 111,
                file: "pin_1.png".into(),
            },
            PinIndexEntry {
                id: 2,
                x: 0,
                y: 0,
                scale: 0.5,
                opacity: 100,
                topmost: false,
                click_through: true,
                collapsed: true,
                locked: false,
                created_at: 222,
                file: "pin_2.png".into(),
            },
        ];
        let text = serialize_pin_index(&entries);
        assert!(text.starts_with("# PureShot pins v1\n"));
        assert_eq!(parse_pin_index_checked(&text).unwrap(), entries);

        // 注释、空行、列数不对、非法布尔/浮点/路径穿越文件名均跳过。
        let messy = format!(
            "{PIN_INDEX_HEADER}\n# comment\n\nbad line\n1\t2\t3\n\
             3\t10\t20\t1\t50\t1\t0\t0\t0\t300\t../evil.png\n\
             4\t10\t20\t1\t50\t2\t0\t0\t0\t300\tpin_4.png\n\
             5\t10\t20\tNaN\t50\t1\t0\t0\t0\t300\tpin_5.png\n\
             6\t10\t20\t1\t50\t1\t0\t0\t0\t300\tpin_6.png\n"
        );
        let parsed = parse_pin_index_checked(&messy).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, 6);

        // 版本号不识别时忽略整个文件。
        let future = "# PureShot pins v2\n1\t0\t0\t1\t100\t1\t0\t0\t0\t1\tpin_1.png\n";
        assert!(parse_pin_index_checked(future).is_none());
        assert!(parse_pin_index_checked(future)
            .unwrap_or_default()
            .is_empty());

        // 无首行标题也可解析。
        let no_header = "7\t1\t2\t1\t100\t1\t0\t0\t0\t9\tpin_7.png\n";
        let parsed = parse_pin_index_checked(no_header).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, 7);
    }

    #[test]
    fn prune_active_entries_enforces_limit_and_disk_budget() {
        let entries = vec![
            make_entry(1, 10, "a.png"),
            make_entry(2, 30, "b.png"),
            make_entry(3, 20, "c.png"),
        ];
        let kept = prune_active_entries(entries, 2, u64::MAX, |_| 0);
        let ids: Vec<u64> = kept.iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec![3, 2]);

        let entries = vec![
            make_entry(1, 10, "a.png"),
            make_entry(2, 20, "b.png"),
            make_entry(3, 30, "c.png"),
        ];
        let sizes = |file: &str| match file {
            "a.png" => 40 * 1024 * 1024,
            "b.png" => 70 * 1024 * 1024,
            "c.png" => 40 * 1024 * 1024,
            _ => 0,
        };
        let kept = prune_active_entries(entries, 20, MAX_ACTIVE_PIN_DISK_BYTES, sizes);
        assert_eq!(
            kept.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![3]
        );

        // 即使最新一条自身超过上限也至少保留它。
        let entries = vec![make_entry(1, 10, "a.png"), make_entry(2, 20, "b.png")];
        let kept = prune_active_entries(
            entries,
            20,
            10,
            |file| {
                if file == "b.png" {
                    100
                } else {
                    1
                }
            },
        );
        assert_eq!(
            kept.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![2]
        );
    }

    #[test]
    fn prune_closed_entries_enforces_age_count_and_disk_ring() {
        let now = 10_000_000u64;
        let entries = vec![
            make_closed(1, 0, 0, now - CLOSED_RETENTION_SECS - 1, "c1.png"),
            make_closed(2, 0, 0, now - CLOSED_RETENTION_SECS, "c2.png"),
            make_closed(3, 0, 0, now, "c3.png"),
        ];
        let kept = prune_closed_entries(
            entries,
            now,
            CLOSED_RETENTION_SECS,
            CLOSED_MAX_ENTRIES,
            CLOSED_MAX_DISK_BYTES,
            |_| 0,
        );
        assert_eq!(
            kept.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![2, 3]
        );

        let entries: Vec<ClosedPinEntry> = (1..=105)
            .map(|id| make_closed(id, 0, 0, 999_000 + id, &format!("c{id}.png")))
            .collect();
        let kept = prune_closed_entries(
            entries,
            1_000_000,
            CLOSED_RETENTION_SECS,
            CLOSED_MAX_ENTRIES,
            CLOSED_MAX_DISK_BYTES,
            |_| 0,
        );
        assert_eq!(kept.len(), 100);
        assert_eq!(kept.first().unwrap().id, 6);
        assert_eq!(kept.last().unwrap().id, 105);

        let big = 600 * 1024 * 1024;
        let entries = vec![
            make_closed(1, 0, 0, 999_700, "c1.png"),
            make_closed(2, 0, 0, 999_800, "c2.png"),
            make_closed(3, 0, 0, 999_900, "c3.png"),
        ];
        let kept = prune_closed_entries(
            entries,
            1_000_000,
            CLOSED_RETENTION_SECS,
            CLOSED_MAX_ENTRIES,
            CLOSED_MAX_DISK_BYTES,
            |_| big,
        );
        assert_eq!(
            kept.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![3]
        );
    }

    #[test]
    fn closed_index_roundtrip_and_unknown_version() {
        let entries = vec![ClosedPinEntry {
            id: 1,
            x: -5,
            y: 7,
            created_at: 123,
            file: "closed_1.png".into(),
        }];
        let text = serialize_closed_index(&entries);
        assert!(text.starts_with("# PureShot closed pins v1\n"));
        assert_eq!(parse_closed_index_checked(&text).unwrap(), entries);
        assert!(parse_closed_index_checked("# PureShot closed pins v9\n").is_none());
        let messy = "# PureShot closed pins v1\n# c\nbroken\n\
                     2\t1\t2\t3\tclosed_2.png\n3\t1\t2\tx\tclosed_3.png\n";
        let parsed = parse_closed_index_checked(messy).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, 2);
    }

    #[test]
    fn fit_pin_scale_clamps_to_available_area() {
        assert_eq!(fit_pin_scale(100, 100, 800, 600), 1.0);
        assert!((fit_pin_scale(1000, 5000, 800, 1000) - 0.2).abs() < 1e-6);
        assert!((fit_pin_scale(4000, 1000, 1000, 800) - 0.25).abs() < 1e-6);
        assert!((fit_pin_scale(20_000, 1000, 1000, 800) - 0.2).abs() < 1e-6);
        assert_eq!(fit_pin_scale(100, 100, 0, 0), 1.0);
        assert_eq!(fit_pin_scale(0, 100, 800, 600), 1.0);
    }

    #[test]
    fn middle_click_action_keys_parse() {
        assert_eq!(
            parse_pin_middle_click_action("none"),
            PinMiddleClickAction::None
        );
        assert_eq!(
            parse_pin_middle_click_action("close"),
            PinMiddleClickAction::Close
        );
        assert_eq!(
            parse_pin_middle_click_action(" Reset "),
            PinMiddleClickAction::Reset
        );
        assert_eq!(
            parse_pin_middle_click_action("CLOSE"),
            PinMiddleClickAction::Close
        );
        assert_eq!(
            parse_pin_middle_click_action("unknown"),
            PinMiddleClickAction::None
        );
    }

    #[test]
    fn closed_pin_labels_format_local_time() {
        // 2026-12-28 10:01:00 UTC，UTC+8 显示为 18:01。
        assert_eq!(
            format_closed_label_at(1_798_452_060, 8 * 3600),
            "贴图 12-28 18:01"
        );
        assert_eq!(format_closed_label_at(0, 0), "贴图 01-01 00:00");
        assert_eq!(format_closed_label_at(0, -5 * 3600), "贴图 12-31 19:00");
    }

    #[test]
    fn remove_active_pin_entry_rewrites_index_and_deletes_file() {
        let dir = temp_test_dir("remove_index");
        let entries = vec![
            make_entry(1, 100, "pin_1.png"),
            make_entry(2, 200, "pin_2.png"),
        ];
        fs::write(dir.join("pin_1.png"), b"one").unwrap();
        fs::write(dir.join("pin_2.png"), b"two").unwrap();
        write_text_atomic(&dir.join(PIN_INDEX_FILE), &serialize_pin_index(&entries)).unwrap();

        remove_active_pin_entry(&dir, 1);
        let text = fs::read_to_string(dir.join(PIN_INDEX_FILE)).unwrap();
        let parsed = parse_pin_index_checked(&text).unwrap();
        assert_eq!(
            parsed.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![2]
        );
        assert!(!dir.join("pin_1.png").exists());
        assert!(dir.join("pin_2.png").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_snapshots_writes_png_index_and_cleans_orphans() {
        let dir = temp_test_dir("persist_dir");
        fs::write(dir.join("pin_999.png"), b"orphan").unwrap();
        let snapshot = |id: u64, created_at: u64| ActivePinSnapshot {
            entry: make_entry(id, created_at, ""),
            frame: sample_2x3_frame(),
        };
        persist_snapshot_to_dir(
            &dir,
            vec![snapshot(1, 100), snapshot(2, 200)],
            20,
            MAX_ACTIVE_PIN_DISK_BYTES,
        );
        let text = fs::read_to_string(dir.join(PIN_INDEX_FILE)).unwrap();
        let parsed = parse_pin_index_checked(&text).unwrap();
        assert_eq!(
            parsed.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(dir.join("pin_1.png").is_file());
        assert!(dir.join("pin_2.png").is_file());
        assert!(!dir.join("pin_999.png").exists());

        // 数量上限 1 时仅保留最新，并清理旧文件。
        persist_snapshot_to_dir(
            &dir,
            vec![snapshot(3, 300), snapshot(4, 400)],
            1,
            MAX_ACTIVE_PIN_DISK_BYTES,
        );
        let text = fs::read_to_string(dir.join(PIN_INDEX_FILE)).unwrap();
        let parsed = parse_pin_index_checked(&text).unwrap();
        assert_eq!(
            parsed.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![4]
        );
        assert!(!dir.join("pin_3.png").exists());
        assert!(!dir.join("pin_1.png").exists());
        assert!(dir.join("pin_4.png").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn closed_archive_prunes_expired_entries_and_files() {
        let root = temp_test_dir("closed_archive");
        let closed_dir = root.join(CLOSED_DIR_NAME);
        let now1 = 2_000_000_000u64;
        archive_closed_pin(
            &closed_dir,
            make_closed(1, 5, 6, now1, "closed_1.png"),
            b"one",
            now1,
        )
        .unwrap();
        assert!(closed_dir.join("closed_1.png").exists());
        let parsed = parse_closed_index_checked(
            &fs::read_to_string(closed_dir.join(PIN_INDEX_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(parsed.len(), 1);

        let now2 = now1 + CLOSED_RETENTION_SECS + 10;
        archive_closed_pin(
            &closed_dir,
            make_closed(2, 7, 8, now2, "closed_2.png"),
            b"two",
            now2,
        )
        .unwrap();
        let parsed = parse_closed_index_checked(
            &fs::read_to_string(closed_dir.join(PIN_INDEX_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, 2);
        assert!(!closed_dir.join("closed_1.png").exists());
        assert!(closed_dir.join("closed_2.png").exists());
        let _ = fs::remove_dir_all(&root);
    }

    fn test_hwnd(key: usize) -> HWND {
        HWND(key as *mut std::ffi::c_void)
    }

    #[test]
    fn selection_toggle_and_prune_keep_unique_entries() {
        let a = test_hwnd(1);
        let b = test_hwnd(2);
        let c = test_hwnd(3);
        let mut list = Vec::new();
        assert!(toggle_selection_entry(&mut list, a));
        assert!(toggle_selection_entry(&mut list, b));
        assert!(toggle_selection_entry(&mut list, c));
        assert_eq!(list.len(), 3);
        // 再次切换已选中项会取消选中，其余项顺序不变。
        assert!(!toggle_selection_entry(&mut list, a));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0], b);
        assert_eq!(list[1], c);
        // 重新选中会追加到末尾，不会出现重复项。
        assert!(toggle_selection_entry(&mut list, a));
        assert_eq!(list.len(), 3);
        assert_eq!(list[0], b);
        assert_eq!(list[1], c);
        assert_eq!(list[2], a);

        // 已销毁窗口从选中集合中剔除，其余保持原有顺序。
        prune_selection_list(&mut list, &[b, a]);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0], b);
        assert_eq!(list[1], a);
        prune_selection_list(&mut list, &[a, b, c]);
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn should_dock_to_top_and_drag_should_dock_thresholds() {
        let work = PhysicalRect::new(0, 0, 1920, 1040);
        assert!(should_dock_to_top(
            PhysicalRect::new(100, 0, 200, 150),
            work,
            12
        ));
        assert!(should_dock_to_top(
            PhysicalRect::new(100, 12, 200, 150),
            work,
            12
        ));
        assert!(!should_dock_to_top(
            PhysicalRect::new(100, 13, 200, 150),
            work,
            12
        ));
        // 被拖过屏幕顶端（越界）同样视为贴顶。
        assert!(should_dock_to_top(
            PhysicalRect::new(100, -80, 200, 150),
            work,
            12
        ));
        // 任务栏在顶部时，工作区顶边 y=40，阈值相对工作区计算。
        let work_with_top_bar = PhysicalRect::new(-1920, 40, 1920, 1000);
        assert!(should_dock_to_top(
            PhysicalRect::new(-1000, 52, 200, 150),
            work_with_top_bar,
            12
        ));
        assert!(!should_dock_to_top(
            PhysicalRect::new(-1000, 53, 200, 150),
            work_with_top_bar,
            12
        ));
        // 空矩形（窗口尚未创建/测量失败）不触发收起。
        assert!(!should_dock_to_top(PhysicalRect::new(0, 0, 0, 0), work, 12));
        assert!(!should_dock_to_top(
            PhysicalRect::new(0, 0, 100, 100),
            PhysicalRect::new(0, 0, 0, 0),
            12
        ));

        let top_rect = PhysicalRect::new(100, 4, 200, 150);
        // 没有拖动（位置未变化）的纯点击不触发顶部收起。
        assert!(!drag_should_dock(
            Some((100, 4)),
            (100, 4),
            top_rect,
            work,
            12
        ));
        // 拖动后贴顶触发；未贴顶不触发。
        assert!(drag_should_dock(
            Some((100, 300)),
            (100, 4),
            top_rect,
            work,
            12
        ));
        assert!(!drag_should_dock(
            Some((100, 300)),
            (100, 60),
            PhysicalRect::new(100, 60, 200, 150),
            work,
            12
        ));
        assert!(should_dock_to_top(top_rect, work, 12));
        assert!(drag_should_dock(None, (100, 4), top_rect, work, 12));
    }

    #[test]
    fn docked_bar_rect_clamps_horizontally_and_respects_work_area_offset() {
        let work = PhysicalRect::new(0, 0, 1920, 1040);
        let bar = docked_bar_rect(work, 500, 220, 28);
        assert_eq!((bar.x, bar.y, bar.width, bar.height), (500, 0, 220, 28));
        // 靠右越界时贴右边缘。
        let bar = docked_bar_rect(work, 1900, 220, 28);
        assert_eq!(bar.right(), 1920);
        assert_eq!(bar.x, 1700);
        // 靠左越界时贴左边缘。
        let bar = docked_bar_rect(work, -50, 220, 28);
        assert_eq!(bar.x, 0);

        // 副屏在左侧且顶部有任务栏：紧贴副屏工作区顶边 y=40。
        let work_left = PhysicalRect::new(-1920, 40, 1920, 1000);
        let bar = docked_bar_rect(work_left, -500, 220, 28);
        assert_eq!((bar.x, bar.y, bar.width, bar.height), (-500, 40, 220, 28));
        let bar = docked_bar_rect(work_left, 600, 220, 28);
        assert_eq!(bar.right(), 0);
        assert_eq!(bar.x, -220);
        // 窄条大于工作区宽时退化为工作区宽度，不会越出左边界。
        let bar = docked_bar_rect(PhysicalRect::new(10, 20, 100, 50), 500, 220, 28);
        assert_eq!((bar.x, bar.y, bar.width, bar.height), (10, 20, 100, 28));
    }

    #[test]
    fn clamp_window_into_work_area_keeps_card_visible() {
        let work = PhysicalRect::new(0, 0, 1920, 1040);
        assert_eq!(
            clamp_window_into_work_area(100, 100, 200, 150, work),
            (100, 100)
        );
        // 恢复位置在工作区外（例如拔出副屏）时拉回可见区域。
        assert_eq!(
            clamp_window_into_work_area(-500, -100, 200, 150, work),
            (0, 0)
        );
        assert_eq!(
            clamp_window_into_work_area(5000, 5000, 200, 150, work),
            (1720, 890)
        );
        // 窗口比工作区大时固定在左上角。
        assert_eq!(
            clamp_window_into_work_area(300, 300, 3000, 2000, work),
            (0, 0)
        );
        let work_neg = PhysicalRect::new(-1920, 40, 1920, 1000);
        assert_eq!(
            clamp_window_into_work_area(-2000, 60, 200, 150, work_neg),
            (-1920, 60)
        );
    }

    #[test]
    fn dock_threshold_and_bar_size_scale_with_dpi() {
        assert_eq!(dock_threshold_px(1.0), 12);
        assert_eq!(dock_threshold_px(1.5), 18);
        assert_eq!(dock_threshold_px(2.0), 24);
        // 极端缩放值被裁剪到合理范围。
        assert_eq!(dock_threshold_px(0.1), 12);
        assert_eq!(dock_threshold_px(10.0), 48);
        assert_eq!(dock_bar_size_px(1.0), (220, 28));
        assert_eq!(dock_bar_size_px(2.0), (440, 56));
        assert_eq!(dock_bar_size_px(0.5), (220, 28));
    }

    #[test]
    fn unique_batch_save_path_avoids_existing_and_reserved_names() {
        let dir = temp_test_dir("batch_paths");
        fs::write(dir.join("shot_20261229_120000.png"), b"existing").unwrap();
        let mut reserved = HashSet::new();
        let first = unique_batch_save_path(&dir, "shot_20261229_120000.png", &mut reserved);
        assert_eq!(
            first.file_name().unwrap().to_str().unwrap(),
            "shot_20261229_120000_1.png"
        );
        let second = unique_batch_save_path(&dir, "shot_20261229_120000.png", &mut reserved);
        assert_eq!(
            second.file_name().unwrap().to_str().unwrap(),
            "shot_20261229_120000_2.png"
        );
        // 不同基底名互不影响；带目录部分会被丢弃，只取文件名。
        let other = unique_batch_save_path(&dir, "nested/other.jpg", &mut reserved);
        assert_eq!(other, dir.join("other.jpg"));
        // 基底名缺失时回退默认文件名。
        let fallback = unique_batch_save_path(&dir, "", &mut reserved);
        assert_eq!(fallback, dir.join("pin.png"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_pin_frames_to_dir_writes_unique_files() {
        let dir = temp_test_dir("batch_save");
        let frames = vec![sample_2x3_frame(), sample_2x3_frame()];
        let (saved, failed) = save_pin_frames_to_dir(
            &dir,
            "pin_batch.png",
            &frames,
            ImageFileFormat::Png,
            90,
            PngCompressionLevel::Fast,
        );
        assert_eq!((saved, failed), (2, 0));
        assert!(dir.join("pin_batch.png").is_file());
        assert!(dir.join("pin_batch_1.png").is_file());
        // 保存出的 PNG 可被解码还原原始尺寸与像素。
        let bytes = fs::read(dir.join("pin_batch.png")).unwrap();
        let decoded = CapturedFrame::decode_png(PhysicalPoint::new(0, 0), &bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 3));
        assert_eq!(blue_grid(&decoded), vec![1, 2, 3, 4, 5, 6]);

        // 再次保存到同一目录时会继续避让已存在的文件。
        let (saved, failed) = save_pin_frames_to_dir(
            &dir,
            "pin_batch.png",
            &frames[..1],
            ImageFileFormat::Png,
            90,
            PngCompressionLevel::Fast,
        );
        assert_eq!((saved, failed), (1, 0));
        assert!(dir.join("pin_batch_2.png").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_pin_export_files_replaces_stale_dir_and_numbers_files() {
        let root = temp_test_dir("pin_export");
        let dir = root.join("clip");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("stale.png"), b"stale").unwrap();
        let paths =
            write_pin_export_files(&dir, &[sample_2x3_frame(), sample_2x3_frame()]).unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], dir.join("pin_01.png"));
        assert_eq!(paths[1], dir.join("pin_02.png"));
        // 上次导出的旧文件被清理，避免剪贴板里混入过期贴图。
        assert!(!dir.join("stale.png").exists());
        for path in &paths {
            let bytes = fs::read(path).unwrap();
            let decoded = CapturedFrame::decode_png(PhysicalPoint::new(0, 0), &bytes).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (2, 3));
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn docked_bar_is_opaque_premultiplied_and_hover_changes_fill() {
        let (w, h, idle) = compose_docked_bar_premul(220, 28, false);
        assert_eq!((w, h), (220, 28));
        assert_eq!(idle.len(), 220 * 28 * 4);
        for px in idle.as_chunks::<4>().0 {
            assert_eq!(px[3], 255);
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }
        // 空闲时为主题蓝实底（左下角无文字覆盖区域）。
        let corner = &idle[((h - 2) as usize * w as usize + 1) * 4..][..4];
        assert_eq!(corner, &[ACCENT.b, ACCENT.g, ACCENT.r, 255]);

        let (_, _, hover) = compose_docked_bar_premul(220, 28, true);
        assert_ne!(idle, hover);
        let corner_hover = &hover[((h - 2) as usize * w as usize + 1) * 4..][..4];
        assert_eq!(
            corner_hover,
            &[ACCENT_ON_DARK.b, ACCENT_ON_DARK.g, ACCENT_ON_DARK.r, 255]
        );
        // 缩放尺寸下同样返回对应大小的不透明缓冲，且文字区域存在与底色不同的像素。
        let (bw, bh, scaled) = compose_docked_bar_premul(440, 56, false);
        assert_eq!((bw, bh, scaled.len()), (440, 56, 440 * 56 * 4));
        let fill_px = [ACCENT.b, ACCENT.g, ACCENT.r, 255];
        let has_text = scaled
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| *px != fill_px && px[3] == 255);
        assert!(has_text, "expected brighter text pixels on dock bar");
    }

    #[test]
    fn selected_pin_card_highlights_border_and_stays_premultiplied() {
        let frame = sample_2x3_frame();
        let (win_w, win_h, normal) =
            compose_pin_card_premul(&frame, 2, 3, true, false, false, false);
        let (sel_w, sel_h, selected) =
            compose_pin_card_premul(&frame, 2, 3, true, false, false, true);
        assert_eq!((win_w, win_h), (sel_w, sel_h));
        assert_eq!(normal.len(), selected.len());
        assert_ne!(normal, selected);
        for px in selected.as_chunks::<4>().0 {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }
        let m = PinChromeMetrics::for_style(true);
        let border_idx = (m.shadow_top as usize * win_w as usize + (win_w / 2) as usize) * 4;
        // 选中时边框为不透明亮蓝，比普通状态的灰色边框更亮、更蓝。
        assert_eq!(selected[border_idx + 3], 255);
        assert!(normal[border_idx + 3] < 220);
        assert!(selected[border_idx] > normal[border_idx] + 40);
        // 截图内容区域保持原像素不受选中高亮影响。
        let img_idx = (m.img_offset_y() as usize * win_w as usize + m.img_offset_x() as usize) * 4;
        assert_eq!(
            &selected[img_idx..img_idx + 4],
            &normal[img_idx..img_idx + 4]
        );
        assert_eq!(
            &selected[img_idx..img_idx + 4],
            &[1, 0, 0, 255] // sample_2x3_frame 左上角像素
        );
    }
}
