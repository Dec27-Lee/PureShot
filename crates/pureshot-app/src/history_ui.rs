use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pureshot_core::{
    scale_bgra_bilinear, virtual_bounds, CapturedFrame, PhysicalPoint, PhysicalRect,
    PngCompressionLevel, Rgba,
};
use pureshot_platform::{
    enumerate_monitors, pick_folder_dialog, save_image_with_dialog_named, write_files_to_clipboard,
    write_image_to_clipboard, ImageFileFormat, PlatformError,
};
use tracing::{error, warn};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, HDC, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_A, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, GetSystemMetrics, KillTimer, RegisterClassW,
    SetForegroundWindow, SetTimer, ShowWindow, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, MINMAXINFO,
    SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WM_DESTROY, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETCURSOR, WM_SIZE,
    WM_TIMER, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::collage_ui::CollageSource;
use crate::config::AppConfig;
use crate::floating_ui::{
    apply_cursor, apply_window_app_icon, blit_surface_with_texts, draw_modern_button,
    draw_panel_card, load_app_icon_handle, mouse_point, track_mouse_leave, window_scale_factor,
    ButtonStyle, ButtonVariant, CursorKind, WM_MOUSELEAVE,
};
use crate::history::{HistoryEntry, HistoryFilter, HistorySession, HistoryStore};
use crate::icons::{draw_ui_action_glyph, UiActionGlyph};
use crate::pin;
use crate::render::Surface;
use crate::text::{measure_text_width, FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    PanelTheme, ACCENT, DANGER_BTN_BG, DANGER_BTN_HOVER, PANEL_CANVAS_BG, TEXT_HINT,
    TOOLBAR_ACTIVE, TOOLBAR_BORDER, TOOLBAR_HOVER, TOOLBAR_ICON, WHITE,
};
use crate::toast::ToastTone;

const HISTORY_CLASS: windows::core::PCWSTR = w!("PureShot.HistoryWindow");
const TIMER_DELETE_CONFIRM: usize = 1;
const DELETE_CONFIRM_WINDOW: Duration = Duration::from_secs(3);
const DELETE_CONFIRM_WINDOW_MS: u32 = 3000;
/// 灯箱遮罩背景色。
const LIGHTBOX_BG: Rgba = Rgba::new(0x10, 0x12, 0x16, 0xFF);
/// 灯箱错误提示文字色。
const LIGHTBOX_ERROR: Rgba = Rgba::new(0xF0, 0xB4, 0xA8, 0xFF);
/// 灯箱顶栏提示文字色。
const LIGHTBOX_HINT: Rgba = Rgba::new(0xB8, 0xBE, 0xCA, 0xFF);

struct ThumbImage {
    w: usize,
    h: usize,
    bgra: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryControl {
    /// 缩略图卡片；参数为条目在 `store.entries()` 中的全量下标。
    Card(usize),
    Refresh,
    ClearAll,
    SelectAll,
    ContinueEdit,
    Pin,
    /// 按历史记录的原始屏幕坐标贴回原位。
    PinInPlace,
    Copy,
    SaveAs,
    /// 打开灯箱预览当前单选条目。
    Preview,
    BatchSave,
    CopyFiles,
    /// 把多选条目交给多图拼接窗口。
    Stitch,
    DeleteSelected,
    Filter(HistoryFilter),
    // 灯箱覆盖层控件
    LightboxClose,
    LightboxPrev,
    LightboxNext,
    LightboxCopy,
    LightboxSaveAs,
}

#[derive(Clone, Copy)]
struct HistoryHit {
    id: HistoryControl,
    rect: PhysicalRect,
}

/// 灯箱覆盖层状态（在同一天地窗口内绘制，不额外创建窗口）。
struct LightboxState {
    /// 当前浏览条目在 `store.entries()` 中的全量下标。
    entry_index: usize,
    /// 已按可用区域等比缩放的预览图。
    image: Option<ThumbImage>,
    /// 解码缓存的成品帧（复制 / 另存为使用）。
    frame: Option<CapturedFrame>,
    /// 缓存键：`(条目 id, 可用宽, 可用高)`。
    cache_key: Option<(u64, u32, u32)>,
    error: Option<String>,
}

struct HistoryWinState {
    hwnd: HWND,
    scale: f32,
    width: i32,
    height: i32,
    fonts: FontSet,
    bgra: Vec<u8>,
    store: HistoryStore,
    thumbs: Vec<Option<ThumbImage>>,
    /// 已选条目在 `store.entries()` 中的全量下标集合。
    selected: BTreeSet<usize>,
    /// Shift 范围选择的锚点（可见序列 `visible` 中的位置）。
    anchor: Option<usize>,
    pending_delete: Option<Instant>,
    hovered: Option<HistoryControl>,
    scroll_y: i32,
    max_scroll: i32,
    tracking: bool,
    hits: Vec<HistoryHit>,
    /// 当前分类筛选。
    filter: HistoryFilter,
    /// 当前筛选下可见条目在 `store.entries()` 中的全量下标（按列表顺序）。
    visible: Vec<usize>,
    /// 灯箱覆盖层；`None` 表示普通列表视图。
    lightbox: Option<LightboxState>,
}

/// 「继续编辑」的来源：优先恢复保存的原始会话，否则直接打开成品图进入编辑器。
enum ContinueEditSource {
    Session(HistorySession),
    Frame(CapturedFrame),
}

/// 点击后需要在 `HISTORY_WIN` 借用结束后执行的操作（贴图/编辑器/剪贴板/拼接）。
enum HistoryAction {
    ContinueEdit(Option<ContinueEditSource>),
    Pin(CapturedFrame),
    CopyImage(CapturedFrame),
    SaveAs(CapturedFrame),
    BatchSave(Vec<PathBuf>),
    CopyFiles(Vec<PathBuf>),
    Stitch(Vec<CollageSource>),
}

thread_local! {
    static HISTORY_WIN: RefCell<Option<HistoryWinState>> = const { RefCell::new(None) };
}

/// 当前历史记录窗口是否处于打开状态。
pub fn is_open() -> bool {
    HISTORY_WIN.with(|slot| slot.borrow().is_some())
}

/// 数据目录迁移或切换后，若历史窗口当前已打开则重新绑定至新目录并刷新视图。
pub fn refresh_if_open() {
    let hwnd_opt = HISTORY_WIN.with(|slot| {
        let mut guard = slot.borrow_mut();
        let st = guard.as_mut()?;
        st.store = HistoryStore::open_default();
        reload_store_and_thumbs(st);
        Some(st.hwnd)
    });
    if let Some(hwnd) = hwnd_opt {
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

fn build_thumbnail(frame: &CapturedFrame, max_w: usize, max_h: usize) -> ThumbImage {
    let sw = frame.width() as usize;
    let sh = frame.height() as usize;
    let ratio = (max_w as f32 / sw.max(1) as f32)
        .min(max_h as f32 / sh.max(1) as f32)
        .min(1.0);
    let tw = ((sw as f32 * ratio).round() as usize).max(1);
    let th = ((sh as f32 * ratio).round() as usize).max(1);
    let mut bgra = vec![0u8; tw * th * 4];
    for y in 0..th {
        let sy = (y * sh / th).min(sh - 1);
        let src_row = sy * sw * 4;
        let dst_row = y * tw * 4;
        for x in 0..tw {
            let sx = (x * sw / tw).min(sw - 1);
            let s_off = src_row + sx * 4;
            let d_off = dst_row + x * 4;
            bgra[d_off..d_off + 4].copy_from_slice(&frame.bgra[s_off..s_off + 4]);
        }
    }
    ThumbImage { w: tw, h: th, bgra }
}

/// 当前筛选下的可见条目全量下标序列（保持 `entries()` 的新→旧顺序）。
fn visible_entry_indices(entries: &[HistoryEntry], filter: HistoryFilter) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| filter.matches(entry.category))
        .map(|(index, _)| index)
        .collect()
}

/// 普通点击单选、Ctrl 点击切换、Shift 按 anchor 在可见序列 `order` 中范围选择，Ctrl+Shift 叠加范围。
///
/// `order` 为可见条目在 `store.entries()` 中的全量下标序列，`pos` 为点击条目在该序列中的位置，
/// `anchor` 同样记录可见序列位置。
fn selection_click_in_order(
    selected: &mut BTreeSet<usize>,
    anchor: &mut Option<usize>,
    order: &[usize],
    pos: usize,
    ctrl: bool,
    shift: bool,
) {
    if pos >= order.len() {
        return;
    }
    if shift {
        if let Some(a) = *anchor {
            let a = a.min(order.len() - 1);
            let (lo, hi) = if a <= pos { (a, pos) } else { (pos, a) };
            if !ctrl {
                selected.clear();
            }
            selected.extend(order[lo..=hi].iter().copied());
            *anchor = Some(a);
            return;
        }
    }
    let full = order[pos];
    if ctrl {
        if !selected.remove(&full) {
            selected.insert(full);
        }
        *anchor = Some(pos);
        return;
    }
    selected.clear();
    selected.insert(full);
    *anchor = Some(pos);
}

fn select_all_in_order(
    selected: &mut BTreeSet<usize>,
    anchor: &mut Option<usize>,
    order: &[usize],
) {
    selected.clear();
    selected.extend(order.iter().copied());
    *anchor = if order.is_empty() { None } else { Some(0) };
}

fn is_all_selected_in_order(selected: &BTreeSet<usize>, order: &[usize]) -> bool {
    !order.is_empty() && order.iter().all(|index| selected.contains(index))
}

fn toggle_select_all_in_order(
    selected: &mut BTreeSet<usize>,
    anchor: &mut Option<usize>,
    order: &[usize],
) {
    if is_all_selected_in_order(selected, order) {
        selected.clear();
        *anchor = None;
    } else {
        select_all_in_order(selected, anchor, order);
    }
}

/// 丢弃不在当前可见序列中的已选条目，并清理越界 anchor。
fn clamp_selection_to_order(
    selected: &mut BTreeSet<usize>,
    anchor: &mut Option<usize>,
    order: &[usize],
) {
    if order.is_empty() {
        selected.clear();
        *anchor = None;
        return;
    }
    selected.retain(|index| order.contains(index));
    if selected.is_empty() || anchor.is_some_and(|a| a >= order.len()) {
        *anchor = None;
    }
}

/// 把选择替换为可见序列第 `pos` 项的单一选择。
fn select_position(
    selected: &mut BTreeSet<usize>,
    anchor: &mut Option<usize>,
    order: &[usize],
    pos: usize,
) {
    if pos >= order.len() {
        return;
    }
    selected.clear();
    selected.insert(order[pos]);
    *anchor = Some(pos);
}

/// 键盘方向键移动：以当前最早选中项的可见位置为基准移动 `delta` 并夹取到序列边界；
/// 没有任何选中项时，向下/右选首项、向上/左选末项。返回新位置（可见序列下标）。
fn selection_step(selected: &BTreeSet<usize>, order: &[usize], delta: i32) -> Option<usize> {
    if order.is_empty() {
        return None;
    }
    let current = selected
        .iter()
        .find_map(|selected_index| order.iter().position(|o| o == selected_index));
    let next = match current {
        Some(pos) => (pos as i64 + i64::from(delta)).clamp(0, order.len() as i64 - 1) as usize,
        None => {
            if delta < 0 {
                order.len() - 1
            } else {
                0
            }
        }
    };
    Some(next)
}

/// 灯箱在当前可见序列中前后切换：`delta = ±1`，越界回绕；当前条目不在可见序列时回到第一项。
fn lightbox_step(current_full_index: usize, order: &[usize], delta: i32) -> Option<usize> {
    if order.is_empty() {
        return None;
    }
    match order.iter().position(|&index| index == current_full_index) {
        Some(pos) => {
            let len = order.len() as i64;
            let next = (pos as i64 + i64::from(delta)).rem_euclid(len) as usize;
            Some(order[next])
        }
        None => Some(order[0]),
    }
}

/// 原位贴图决策结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InPlacePinPlan {
    /// 按原始屏幕坐标贴回原位。
    InPlace(PhysicalPoint),
    /// 记录没有原始坐标（旧索引或非屏幕来源）。
    NoOrigin,
    /// 原始坐标不在当前虚拟桌面内（显示器布局变化）。
    OffScreen,
}

/// 根据记录原点与当前虚拟桌面范围决定原位贴图方式。
fn plan_in_place_pin(
    origin: Option<PhysicalPoint>,
    desktop: Option<PhysicalRect>,
) -> InPlacePinPlan {
    let Some(origin) = origin else {
        return InPlacePinPlan::NoOrigin;
    };
    if let Some(rect) = desktop {
        if !rect.contains(origin) {
            return InPlacePinPlan::OffScreen;
        }
    }
    InPlacePinPlan::InPlace(origin)
}

/// 把完整帧等比缩放适配到 `max_w × max_h`（不放大），供灯箱展示。
fn build_fit_image(frame: &CapturedFrame, max_w: u32, max_h: u32) -> ThumbImage {
    let sw = frame.width().max(1);
    let sh = frame.height().max(1);
    let scale = (max_w.max(1) as f32 / sw as f32)
        .min(max_h.max(1) as f32 / sh as f32)
        .min(1.0);
    let tw = ((sw as f32 * scale).round() as u32).max(1);
    let th = ((sh as f32 * scale).round() as u32).max(1);
    let bgra = scale_bgra_bilinear(
        &frame.bgra,
        sw as usize,
        sh as usize,
        tw as usize,
        th as usize,
    );
    ThumbImage {
        w: tw as usize,
        h: th as usize,
        bgra,
    }
}

/// 重新计算当前筛选下的可见序列并清理失效选中项。
fn recompute_visible(st: &mut HistoryWinState) {
    st.visible = visible_entry_indices(st.store.entries(), st.filter);
    clamp_selection_to_order(&mut st.selected, &mut st.anchor, &st.visible);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeleteConfirmStep {
    Armed,
    Confirmed,
}

fn delete_confirm_armed(pending: Option<Instant>, now: Instant, window: Duration) -> bool {
    pending.is_some_and(|since| now.saturating_duration_since(since) <= window)
}

fn delete_confirm_click(
    pending: Option<Instant>,
    now: Instant,
    window: Duration,
) -> (DeleteConfirmStep, Option<Instant>) {
    if delete_confirm_armed(pending, now, window) {
        (DeleteConfirmStep::Confirmed, None)
    } else {
        (DeleteConfirmStep::Armed, Some(now))
    }
}

fn cancel_pending_delete(st: &mut HistoryWinState) {
    if st.pending_delete.take().is_some() {
        let _ = unsafe { KillTimer(st.hwnd, TIMER_DELETE_CONFIRM) };
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct BatchCopyOutcome {
    copied: usize,
    skipped_same: usize,
    failed: usize,
}

fn is_same_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn copy_entries_to_dir(paths: &[PathBuf], dest_dir: &Path) -> BatchCopyOutcome {
    let mut outcome = BatchCopyOutcome::default();
    for src in paths {
        let Some(name) = src.file_name() else {
            outcome.failed += 1;
            continue;
        };
        let dest = dest_dir.join(name);
        if is_same_path(src, &dest) {
            outcome.skipped_same += 1;
            continue;
        }
        match fs::copy(src, &dest) {
            Ok(_) => outcome.copied += 1,
            Err(err) => {
                warn!(
                    src = %src.display(),
                    dest = %dest.display(),
                    "batch copy failed: {err}"
                );
                outcome.failed += 1;
            }
        }
    }
    outcome
}

fn batch_copy_message(outcome: &BatchCopyOutcome) -> (String, ToastTone) {
    if outcome.failed > 0 {
        if outcome.copied > 0 {
            (
                format!(
                    "已另存 {} 个文件，{} 个失败",
                    outcome.copied, outcome.failed
                ),
                ToastTone::Error,
            )
        } else {
            (
                format!("另存失败 {} 个文件", outcome.failed),
                ToastTone::Error,
            )
        }
    } else if outcome.copied == 0 {
        if outcome.skipped_same > 0 {
            ("所选文件已位于目标目录".into(), ToastTone::Info)
        } else {
            ("没有可另存的文件".into(), ToastTone::Info)
        }
    } else if outcome.skipped_same > 0 {
        (
            format!(
                "已另存 {} 个文件（跳过 {} 个同路径文件）",
                outcome.copied, outcome.skipped_same
            ),
            ToastTone::Success,
        )
    } else {
        (
            format!("已另存 {} 个文件", outcome.copied),
            ToastTone::Success,
        )
    }
}

fn single_selected_entry(st: &HistoryWinState) -> Option<HistoryEntry> {
    if st.selected.len() != 1 {
        return None;
    }
    let index = *st.selected.iter().next()?;
    st.store.entries().get(index).cloned()
}

fn selected_paths(st: &HistoryWinState) -> Vec<PathBuf> {
    st.selected
        .iter()
        .filter_map(|&index| st.store.entries().get(index).map(|e| e.path.clone()))
        .collect()
}

fn delete_selected_entries(st: &mut HistoryWinState) -> usize {
    let ids: Vec<u64> = st
        .selected
        .iter()
        .filter_map(|&index| st.store.entries().get(index).map(|e| e.id))
        .collect();
    if ids.is_empty() {
        return 0;
    }
    let old_ids: Vec<u64> = st.store.entries().iter().map(|e| e.id).collect();
    let old_thumbs = std::mem::take(&mut st.thumbs);
    let removed = st.store.delete_many(&ids);
    if old_thumbs.len() == old_ids.len() {
        let remaining_ids: BTreeSet<u64> = st.store.entries().iter().map(|e| e.id).collect();
        let mut new_thumbs = Vec::with_capacity(old_ids.len().saturating_sub(removed));
        for (id, thumb) in old_ids.into_iter().zip(old_thumbs) {
            if remaining_ids.contains(&id) {
                new_thumbs.push(thumb);
            }
        }
        st.thumbs = new_thumbs;
    } else {
        let max_w = (244.0 * st.scale).round() as usize;
        let max_h = (130.0 * st.scale).round() as usize;
        st.thumbs = st
            .store
            .entries()
            .iter()
            .map(|e| HistoryStore::load_frame(&e.path).map(|f| build_thumbnail(&f, max_w, max_h)))
            .collect();
    }
    st.selected.clear();
    st.anchor = None;
    recompute_visible(st);
    removed
}

fn reload_store_and_thumbs(st: &mut HistoryWinState) {
    st.store.reload();
    let max_w = (244.0 * st.scale).round() as usize;
    let max_h = (130.0 * st.scale).round() as usize;
    st.thumbs = st
        .store
        .entries()
        .iter()
        .map(|e| HistoryStore::load_frame(&e.path).map(|f| build_thumbnail(&f, max_w, max_h)))
        .collect();
    st.lightbox = None;
    cancel_pending_delete(st);
    st.scroll_y = 0;
    recompute_visible(st);
}

/// 打开或前置统一主题自绘的现代化缩略图截图历史中心。
pub fn open_history_window() -> Result<(), PlatformError> {
    let existing = HISTORY_WIN.with(|slot| slot.borrow().as_ref().map(|s| s.hwnd));
    if let Some(hwnd) = existing {
        HISTORY_WIN.with(|slot| {
            if let Some(st) = slot.borrow_mut().as_mut() {
                reload_store_and_thumbs(st);
            }
        });
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(hwnd, None, false);
        }
        return Ok(());
    }

    let hinst = unsafe { GetModuleHandleW(None)? };
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(history_wnd_proc),
        hInstance: hinst.into(),
        hIcon: load_app_icon_handle(false).unwrap_or_default(),
        lpszClassName: HISTORY_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let sx = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sy = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let scale = window_scale_factor(HWND::default());
    let win_w = ((860.0 * scale).round() as i32).min(sx - 64).max(700);
    let win_h = ((600.0 * scale).round() as i32).min(sy - 80).max(480);
    let x = ((sx - win_w) / 2).max(16);
    let y = ((sy - win_h) / 2).max(16);

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            HISTORY_CLASS,
            w!("PureShot 截图历史"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            x,
            y,
            win_w,
            win_h,
            None,
            None,
            hinst,
            None,
        )?
    };
    apply_window_app_icon(hwnd);

    let scale = window_scale_factor(hwnd);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let cw = (rc.right - rc.left).max(1);
    let ch = (rc.bottom - rc.top).max(1);

    let mut state = HistoryWinState {
        hwnd,
        scale,
        width: cw,
        height: ch,
        fonts: FontSet::new(scale),
        bgra: vec![0u8; (cw as usize) * (ch as usize) * 4],
        store: HistoryStore::open_default(),
        thumbs: Vec::new(),
        selected: BTreeSet::new(),
        anchor: None,
        pending_delete: None,
        hovered: None,
        scroll_y: 0,
        max_scroll: 0,
        tracking: false,
        hits: Vec::with_capacity(32),
        filter: HistoryFilter::All,
        visible: Vec::new(),
        lightbox: None,
    };
    reload_store_and_thumbs(&mut state);

    HISTORY_WIN.with(|slot| {
        *slot.borrow_mut() = Some(state);
    });

    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
    Ok(())
}

fn blit_thumb_clipped(
    dst: &mut [u8],
    dst_size: (usize, usize),
    thumb: &ThumbImage,
    pos: PhysicalPoint,
    clip: PhysicalRect,
) {
    let (dst_w, dst_h) = dst_size;
    let x0 = (pos.x.max(clip.x)).max(0);
    let y0 = (pos.y.max(clip.y)).max(0);
    let x1 = (pos.x + thumb.w as i32)
        .min(clip.x + clip.width as i32)
        .min(dst_w as i32);
    let y1 = (pos.y + thumb.h as i32)
        .min(clip.y + clip.height as i32)
        .min(dst_h as i32);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    for py in y0..y1 {
        let ty = (py - pos.y) as usize;
        let src_row = ty * thumb.w * 4;
        let dst_row = py as usize * dst_w * 4;
        for px in x0..x1 {
            let tx = (px - pos.x) as usize;
            let s_off = src_row + tx * 4;
            let d_off = dst_row + px as usize * 4;
            dst[d_off] = thumb.bgra[s_off];
            dst[d_off + 1] = thumb.bgra[s_off + 1];
            dst[d_off + 2] = thumb.bgra[s_off + 2];
            dst[d_off + 3] = 255;
        }
    }
}

/// 将灯箱缩放图叠加到深色遮罩上（按源 alpha 混合）。
fn blit_lightbox_image(
    dst: &mut [u8],
    dst_size: (usize, usize),
    image: &ThumbImage,
    pos: PhysicalPoint,
) {
    let (dst_w, dst_h) = dst_size;
    for ty in 0..image.h {
        let py = pos.y + ty as i32;
        if py < 0 || py >= dst_h as i32 {
            continue;
        }
        let src_row = ty * image.w * 4;
        let dst_row = py as usize * dst_w * 4;
        for tx in 0..image.w {
            let px = pos.x + tx as i32;
            if px < 0 || px >= dst_w as i32 {
                continue;
            }
            let s = src_row + tx * 4;
            let d = dst_row + px as usize * 4;
            let a = image.bgra[s + 3] as u32;
            if a == 255 {
                dst[d..d + 4].copy_from_slice(&image.bgra[s..s + 4]);
            } else if a > 0 {
                let inv = 255 - a;
                for c in 0..3 {
                    dst[d + c] = ((image.bgra[s + c] as u32 * a + dst[d + c] as u32 * inv + 127)
                        / 255) as u8;
                }
                dst[d + 3] = 255;
            }
        }
    }
}

fn render_history(st: &mut HistoryWinState, hdc: HDC) {
    if st.lightbox.is_some() {
        render_lightbox(st, hdc);
    } else {
        render_grid(st, hdc);
    }
}

/// 历史窗口按钮配色（与 `draw_modern_button` 保持一致，供带图标按钮复用）。
fn history_button_palette(
    variant: ButtonVariant,
    hovered: bool,
    disabled: bool,
    pt: PanelTheme,
) -> (Rgba, Option<Rgba>, Rgba) {
    match variant {
        ButtonVariant::Primary => {
            if disabled {
                (pt.hover_bg, None, pt.text_disabled)
            } else if hovered {
                (pt.accent_hover, None, WHITE)
            } else {
                (pt.accent, None, WHITE)
            }
        }
        ButtonVariant::Secondary => {
            if disabled {
                (pt.hover_bg, Some(pt.border), pt.text_disabled)
            } else if hovered {
                (pt.hover_bg, Some(pt.control_border), pt.text_primary)
            } else {
                (pt.control_bg, Some(pt.control_border), pt.text_primary)
            }
        }
        ButtonVariant::Danger => {
            if disabled {
                (pt.hover_bg, None, pt.text_disabled)
            } else if hovered {
                (DANGER_BTN_HOVER, None, WHITE)
            } else {
                (DANGER_BTN_BG, None, WHITE)
            }
        }
    }
}

/// 按「图标 + 间距 + 文字 + 左右内边距」计算带图标按钮的推荐宽度（逻辑像素）。
fn icon_button_width(label: &str, pt: PanelTheme) -> i32 {
    let s = pt.scale;
    let text_w = measure_text_width(label, TextStyle::UiLabel, s);
    (15.0 * s + 4.0 * s + text_w + 18.0 * s).ceil() as i32
}

/// 绘制带左侧矢量图标的圆角按钮（图标与文字整体水平居中）。
fn draw_icon_button(
    surface: &mut Surface<'_>,
    rect: PhysicalRect,
    label: &str,
    glyph: UiActionGlyph,
    style: ButtonStyle,
    pt: PanelTheme,
    texts: &mut Vec<TextRun>,
) {
    let (bg, border, fg) = history_button_palette(style.variant, style.hovered, style.disabled, pt);
    surface.fill_rounded_rect(rect, pt.ctrl_radius, bg);
    if let Some(bc) = border {
        surface.stroke_rounded_rect(rect, pt.ctrl_radius, 1.0, bc);
    }
    let s = pt.scale;
    let icon_box = 15.0 * s;
    let icon_gap = 4.0 * s;
    let text_w = measure_text_width(label, TextStyle::UiLabel, s);
    let content_w = icon_box + icon_gap + text_w;
    let content_left = rect.x as f32 + ((rect.width as f32 - content_w) * 0.5).max(5.0 * s);
    draw_ui_action_glyph(
        surface,
        glyph,
        content_left + icon_box * 0.5,
        rect.y as f32 + rect.height as f32 * 0.5,
        icon_box,
        fg,
    );
    texts.push(TextRun {
        x: (content_left + icon_box + icon_gap).round() as i32,
        y: rect.y,
        width: (text_w.ceil() as i32 + 6).max(10),
        height: rect.height as i32,
        text: label.into(),
        style: TextStyle::UiLabel,
        align: TextAlign::Left,
        color: fg,
    });
}

/// 绘制筛选胶囊标签（选中蓝底白字；未选中悬停白底）。
fn draw_filter_tab(
    surface: &mut Surface<'_>,
    rect: PhysicalRect,
    label: &str,
    active: bool,
    hovered: bool,
    pt: PanelTheme,
    texts: &mut Vec<TextRun>,
) {
    if active {
        surface.fill_rounded_rect(rect, rect.height as f32 * 0.5, ACCENT);
    } else if hovered {
        surface.fill_rounded_rect(rect, rect.height as f32 * 0.5, WHITE);
    }
    texts.push(TextRun {
        x: rect.x,
        y: rect.y,
        width: rect.width as i32,
        height: rect.height as i32,
        text: label.into(),
        style: TextStyle::UiCaption,
        align: TextAlign::Center,
        color: if active {
            WHITE
        } else if hovered {
            TOOLBAR_ICON
        } else {
            pt.text_muted
        },
    });
}

fn render_grid(st: &mut HistoryWinState, hdc: HDC) {
    let w = st.width;
    let h = st.height;
    if w <= 0 || h <= 0 {
        return;
    }
    let need = (w as usize) * (h as usize) * 4;
    if st.bgra.len() != need {
        st.bgra.resize(need, 0);
    }
    // 防御性刷新可见序列，确保筛选 / 删除 / 外部归档后选中项一致。
    st.visible = visible_entry_indices(st.store.entries(), st.filter);
    clamp_selection_to_order(&mut st.selected, &mut st.anchor, &st.visible);

    let pt = PanelTheme::for_scale(st.scale);
    let s = pt.scale;
    // 顶部不再单独占用标题栏：窗口标题已在系统标题栏显示，内容区第一行直接是标签栏。
    let header_h = 0;
    let filter_h = (52.0 * s).round() as i32;
    let grid_top = header_h + filter_h;
    let f_pad_y = (10.0 * s).round() as i32;
    let info_h = (22.0 * s).round() as i32;
    let info_gap = (4.0 * s).round() as i32;
    let row_gap = (8.0 * s).round() as i32;
    let footer_h = f_pad_y * 2 + info_h + info_gap + pt.btn_h * 2 + row_gap;
    let pad = (22.0 * s).round() as i32;
    st.hits.clear();
    let mut texts = Vec::with_capacity(72);

    // 1. 画布主体背景 + 缩略图卡片网格
    let cols = if w >= (760.0 * s).round() as i32 {
        3
    } else {
        2
    };
    let gap = (16.0 * s).round() as i32;
    let card_w = ((w - pad * 2 - gap * (cols - 1)) / cols).max(160);
    let thumb_stage_h = (138.0 * s).round() as i32;
    let card_meta_h = (42.0 * s).round() as i32;
    let card_h = thumb_stage_h + card_meta_h;
    let mut thumb_blits: Vec<(usize, i32, i32, PhysicalRect)> = Vec::new();
    let visible_len = st.visible.len();
    let entries_len = st.store.entries().len();
    let page_items: Vec<usize> = st.visible.clone();
    let filter_counts: Vec<(HistoryFilter, usize)> = HistoryFilter::ALL
        .iter()
        .map(|f| (*f, f.count(st.store.entries())))
        .collect();
    let sel_count = st.selected.len();
    let single_entry = if sel_count == 1 {
        st.selected
            .iter()
            .next()
            .and_then(|&index| st.store.entries().get(index))
    } else {
        None
    };
    let has_selection = sel_count > 0;
    let can_stitch = sel_count >= 2;
    let delete_armed =
        delete_confirm_armed(st.pending_delete, Instant::now(), DELETE_CONFIRM_WINDOW);
    let delete_label = if delete_armed {
        format!("确认删除 {} 项", sel_count)
    } else {
        "删除选中".to_string()
    };

    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);
        surface.fill_rect(0, 0, w, h, PANEL_CANVAS_BG);

        if page_items.is_empty() {
            let empty_rc = PhysicalRect::new(
                pad,
                grid_top + pad,
                (w - pad * 2).max(200) as u32,
                (h - grid_top - footer_h - pad * 2).max(120) as u32,
            );
            draw_panel_card(&mut surface, empty_rc, pt);
            let msg = if entries_len == 0 {
                "暂无截图历史记录（按 F1 完成复制、保存或贴图后会自动归档）".to_string()
            } else {
                format!("「{}」分类下暂无记录", st.filter.label())
            };
            texts.push(TextRun {
                x: empty_rc.x,
                y: empty_rc.y,
                width: empty_rc.width as i32,
                height: empty_rc.height as i32,
                text: msg,
                style: TextStyle::UiBody,
                align: TextAlign::Center,
                color: TEXT_HINT,
            });
            st.max_scroll = 0;
        } else {
            let rows = (page_items.len() as i32 + cols - 1) / cols;
            let total_h = pad * 2 + rows * card_h + (rows - 1).max(0) * gap;
            let view_h = (h - grid_top - footer_h).max(1);
            st.max_scroll = (total_h - view_h).max(0);
            st.scroll_y = st.scroll_y.clamp(0, st.max_scroll);

            for (slot, &i) in page_items.iter().enumerate() {
                let Some(entry) = st.store.entries().get(i) else {
                    continue;
                };
                let col = (slot as i32) % cols;
                let row = (slot as i32) / cols;
                let cx = pad + col * (card_w + gap);
                let cy = grid_top + pad + row * (card_h + gap) - st.scroll_y;
                if cy + card_h < grid_top || cy > h - footer_h {
                    continue;
                }

                let card_rc = PhysicalRect::new(cx, cy, card_w as u32, card_h as u32);
                let is_sel = st.selected.contains(&i);
                let is_hov = st.hovered == Some(HistoryControl::Card(i));
                surface.fill_rounded_rect(card_rc, 10.0 * s, WHITE);

                let stage_pad = (8.0 * s).round() as i32;
                let stage_rc = PhysicalRect::new(
                    cx + stage_pad,
                    cy + stage_pad,
                    (card_w - stage_pad * 2).max(40) as u32,
                    (thumb_stage_h - stage_pad).max(40) as u32,
                );
                surface.fill_rounded_rect(stage_rc, 7.0 * s, TOOLBAR_HOVER);

                if let Some(Some(thumb)) = st.thumbs.get(i) {
                    let tx = stage_rc.x + (stage_rc.width as i32 - thumb.w as i32) / 2;
                    let ty = stage_rc.y + (stage_rc.height as i32 - thumb.h as i32) / 2;
                    thumb_blits.push((i, tx, ty, stage_rc));
                }

                let border_c = if is_sel {
                    ACCENT
                } else if is_hov {
                    Rgba::new(0x9E, 0xC2, 0xF5, 0xFF)
                } else {
                    TOOLBAR_BORDER
                };
                surface.stroke_rounded_rect(
                    card_rc,
                    10.0 * s,
                    if is_sel { 2.0 * s } else { 1.0 },
                    border_c,
                );

                // 卡片底部来源标签 + 尺寸（标签宽度按文字估算，容纳「图片编辑」等较长来源）
                let meta_y = cy + thumb_stage_h;
                let badge_h = (22.0 * s).round() as i32;
                let badge_est: i32 = entry
                    .kind
                    .chars()
                    .map(|c| if c.is_ascii() { 8 } else { 13 })
                    .sum::<i32>()
                    + 18;
                let badge_w = ((badge_est.max(46) as f32) * s).round() as i32;
                let badge_rc = PhysicalRect::new(
                    cx + stage_pad + (2.0 * s).round() as i32,
                    meta_y + (card_meta_h - badge_h) / 2,
                    badge_w as u32,
                    badge_h as u32,
                );
                surface.fill_rounded_rect(badge_rc, 5.0 * s, TOOLBAR_ACTIVE);
                if meta_y >= grid_top && meta_y + card_meta_h <= h - footer_h {
                    texts.push(TextRun {
                        x: badge_rc.x,
                        y: badge_rc.y,
                        width: badge_w,
                        height: badge_h,
                        text: entry.kind.clone(),
                        style: TextStyle::UiCaption,
                        align: TextAlign::Center,
                        color: ACCENT,
                    });
                    texts.push(TextRun {
                        x: badge_rc.right() + (8.0 * s).round() as i32,
                        y: meta_y,
                        width: (cx + card_w
                            - stage_pad
                            - badge_rc.right()
                            - (8.0 * s).round() as i32)
                            .max(60),
                        height: card_meta_h,
                        text: format!("{} × {}", entry.width, entry.height),
                        style: TextStyle::UiSemibold,
                        align: TextAlign::LeftEllipsis,
                        color: TOOLBAR_ICON,
                    });
                }

                // 仅在可视区域内注册卡片命中
                let vis_top = cy.max(grid_top);
                let vis_bot = (cy + card_h).min(h - footer_h);
                if vis_bot > vis_top {
                    st.hits.push(HistoryHit {
                        id: HistoryControl::Card(i),
                        rect: PhysicalRect::new(
                            cx,
                            vis_top,
                            card_w as u32,
                            (vis_bot - vis_top) as u32,
                        ),
                    });
                }
            }
        }
    }

    // 2. 将真实缩略图像素贴入各预览槽位（裁剪在各自预览槽内，避免溢出卡片边框）
    for (idx, tx, ty, clip_rc) in thumb_blits {
        if let Some(Some(thumb)) = st.thumbs.get(idx) {
            blit_thumb_clipped(
                &mut st.bgra,
                (w as usize, h as usize),
                thumb,
                PhysicalPoint::new(tx, ty),
                clip_rc,
            );
        }
    }

    // 3. 绘制固定标签栏与底栏（覆盖滚出视口的卡片边缘）
    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);

        // 标签栏（内容区第一行）：左侧胶囊分段筛选（含计数）+「全选」；
        // 右侧全局操作依次靠右对齐：「刷新」「清空全部」「删除选中」。
        surface.fill_rect(0, header_h, w, filter_h, WHITE);
        surface.fill_rect(0, header_h + filter_h - 1, w, 1, TOOLBAR_BORDER);
        let seg_pad = (3.0 * s).round() as i32;
        let seg_h = (30.0 * s).round() as i32;
        let seg_y = header_h + (filter_h - seg_h) / 2;
        let tab_h = seg_h - seg_pad * 2;
        let tab_gap = (2.0 * s).round() as i32;
        let tab_texts: Vec<String> = filter_counts
            .iter()
            .map(|(filter, count)| format!("{} {}", filter.label(), count))
            .collect();
        let tab_widths: Vec<i32> = tab_texts
            .iter()
            .map(|label| {
                measure_text_width(label, TextStyle::UiCaption, s).ceil() as i32
                    + (20.0 * s).round() as i32
            })
            .collect();
        let tabs_inner_w: i32 =
            tab_widths.iter().sum::<i32>() + tab_gap * (tab_widths.len() as i32 - 1).max(0);
        let seg_w = (tabs_inner_w + seg_pad * 2).max(80);
        let seg_rc = PhysicalRect::new(pad, seg_y, seg_w as u32, seg_h as u32);
        surface.fill_rounded_rect(seg_rc, seg_h as f32 * 0.5, TOOLBAR_HOVER);
        let mut fx = pad + seg_pad;
        for ((filter, _count), (label, tab_w)) in filter_counts
            .iter()
            .zip(tab_texts.iter().zip(tab_widths.iter()))
        {
            let rc = PhysicalRect::new(fx, seg_y + seg_pad, *tab_w as u32, tab_h as u32);
            draw_filter_tab(
                &mut surface,
                rc,
                label,
                st.filter == *filter,
                st.hovered == Some(HistoryControl::Filter(*filter)),
                pt,
                &mut texts,
            );
            st.hits.push(HistoryHit {
                id: HistoryControl::Filter(*filter),
                rect: rc,
            });
            fx += *tab_w + tab_gap;
        }

        let bar_btn_y = header_h + (filter_h - pt.btn_h) / 2;
        // 左侧「全选 / 取消全选」：紧接分类胶囊之后
        let all_selected = is_all_selected_in_order(&st.selected, &st.visible);
        let select_label = if all_selected {
            "取消全选"
        } else {
            "全选"
        };
        let select_w = icon_button_width(select_label, pt);
        let select_rc = PhysicalRect::new(
            seg_rc.right() + (10.0 * s).round() as i32,
            bar_btn_y,
            select_w as u32,
            pt.btn_h as u32,
        );
        draw_icon_button(
            &mut surface,
            select_rc,
            select_label,
            UiActionGlyph::SelectAll,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::SelectAll),
                disabled: visible_len == 0,
            },
            pt,
            &mut texts,
        );
        st.hits.push(HistoryHit {
            id: HistoryControl::SelectAll,
            rect: select_rc,
        });

        // 右侧全局操作（从右往左）：「删除选中」「清空全部」「刷新」
        let bar_gap = (8.0 * s).round() as i32;
        let delete_w = icon_button_width(&delete_label, pt);
        let delete_rc = PhysicalRect::new(
            w - pad - delete_w,
            bar_btn_y,
            delete_w as u32,
            pt.btn_h as u32,
        );
        let clear_w = icon_button_width("清空全部", pt);
        let clear_rc = PhysicalRect::new(
            delete_rc.x - bar_gap - clear_w,
            bar_btn_y,
            clear_w as u32,
            pt.btn_h as u32,
        );
        let ref_w = icon_button_width("刷新", pt);
        let ref_rc = PhysicalRect::new(
            clear_rc.x - bar_gap - ref_w,
            bar_btn_y,
            ref_w as u32,
            pt.btn_h as u32,
        );
        draw_icon_button(
            &mut surface,
            ref_rc,
            "刷新",
            UiActionGlyph::Refresh,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::Refresh),
                disabled: false,
            },
            pt,
            &mut texts,
        );
        draw_icon_button(
            &mut surface,
            clear_rc,
            "清空全部",
            UiActionGlyph::ClearAll,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::ClearAll),
                disabled: entries_len == 0,
            },
            pt,
            &mut texts,
        );
        draw_icon_button(
            &mut surface,
            delete_rc,
            &delete_label,
            UiActionGlyph::Delete,
            ButtonStyle {
                variant: ButtonVariant::Danger,
                hovered: st.hovered == Some(HistoryControl::DeleteSelected),
                disabled: !has_selection,
            },
            pt,
            &mut texts,
        );
        st.hits.push(HistoryHit {
            id: HistoryControl::Refresh,
            rect: ref_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::ClearAll,
            rect: clear_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::DeleteSelected,
            rect: delete_rc,
        });

        // 底栏：状态信息行 + 分组操作按钮（单张 / 批量）
        let fy = h - footer_h;
        surface.fill_rect(0, fy, w, footer_h, WHITE);
        surface.fill_rect(0, fy, w, 1, TOOLBAR_BORDER);

        let info_y = fy + f_pad_y;
        let info_text_x = if sel_count > 0 {
            let badge_text = format!("已选 {} 条", sel_count);
            let btw = measure_text_width(&badge_text, TextStyle::UiCaption, s).ceil() as i32;
            let badge_h = (20.0 * s).round() as i32;
            let badge_w = btw + (16.0 * s).round() as i32;
            let badge_rc = PhysicalRect::new(
                pad,
                info_y + (info_h - badge_h) / 2,
                badge_w as u32,
                badge_h as u32,
            );
            surface.fill_rounded_rect(badge_rc, badge_h as f32 * 0.5, TOOLBAR_ACTIVE);
            texts.push(TextRun {
                x: badge_rc.x,
                y: badge_rc.y,
                width: badge_w,
                height: badge_h,
                text: badge_text,
                style: TextStyle::UiCaption,
                align: TextAlign::Center,
                color: ACCENT,
            });
            badge_rc.right() + (8.0 * s).round() as i32
        } else {
            pad
        };
        let info_str = if let Some(entry) = single_entry {
            if entry.origin.is_some() {
                format!("[{}] {} × {}", entry.kind, entry.width, entry.height)
            } else {
                format!(
                    "[{}] {} × {} · 旧记录无原位坐标",
                    entry.kind, entry.width, entry.height
                )
            }
        } else {
            // 无选中或多选时不再显示操作提示备注行，仅保留「已选 N 条」状态胶囊。
            String::new()
        };
        if !info_str.is_empty() {
            texts.push(TextRun {
                x: info_text_x,
                y: info_y,
                width: (w - pad - info_text_x).max(80),
                height: info_h,
                text: info_str,
                style: TextStyle::UiCaption,
                align: TextAlign::LeftEllipsis,
                color: TEXT_HINT,
            });
        }

        let has_single = single_entry.is_some();
        let can_continue = has_single;
        let can_in_place = single_entry.is_some_and(|entry| entry.origin.is_some());

        let b_gap = (8.0 * s).round() as i32;
        let row_label_w = (28.0 * s).round() as i32;
        let row_label_gap = (8.0 * s).round() as i32;
        let row1_y = info_y + info_h + info_gap;
        let row2_y = row1_y + pt.btn_h + row_gap;
        let btn_h = pt.btn_h as u32;
        let row1_x = pad + row_label_w + row_label_gap;

        // 统一按钮宽度：按内容最长的操作按钮计算，窄窗时等比收缩但不低于 84dp。
        let natural_btn_w = [
            "继续编辑",
            "预览",
            "重新贴图",
            "原位贴图",
            "复制图片",
            "另存为…",
            "拼接",
            "批量另存",
            "复制文件",
        ]
        .iter()
        .map(|label| icon_button_width(label, pt))
        .max()
        .unwrap_or(0);
        let avail_row1 = w - pad * 2 - row_label_w - row_label_gap;
        let single_w = ((avail_row1 - b_gap * 5) / 6)
            .min(natural_btn_w)
            .max((84.0 * s).round() as i32);

        // 行首分组标签
        texts.push(TextRun {
            x: pad,
            y: row1_y,
            width: row_label_w,
            height: pt.btn_h,
            text: "单张".into(),
            style: TextStyle::UiCaption,
            align: TextAlign::Left,
            color: TEXT_HINT,
        });
        texts.push(TextRun {
            x: pad,
            y: row2_y,
            width: row_label_w,
            height: pt.btn_h,
            text: "批量".into(),
            style: TextStyle::UiCaption,
            align: TextAlign::Left,
            color: TEXT_HINT,
        });

        // 第一排：单条操作（仅选中恰好 1 条时可用）
        let cont_rc = PhysicalRect::new(row1_x, row1_y, single_w as u32, btn_h);
        let preview_rc = PhysicalRect::new(cont_rc.right() + b_gap, row1_y, single_w as u32, btn_h);
        let pin_rc = PhysicalRect::new(preview_rc.right() + b_gap, row1_y, single_w as u32, btn_h);
        let in_place_rc = PhysicalRect::new(pin_rc.right() + b_gap, row1_y, single_w as u32, btn_h);
        let copy_rc =
            PhysicalRect::new(in_place_rc.right() + b_gap, row1_y, single_w as u32, btn_h);
        let save_rc = PhysicalRect::new(copy_rc.right() + b_gap, row1_y, single_w as u32, btn_h);

        draw_icon_button(
            &mut surface,
            cont_rc,
            "继续编辑",
            UiActionGlyph::ContinueEdit,
            ButtonStyle {
                variant: ButtonVariant::Primary,
                hovered: st.hovered == Some(HistoryControl::ContinueEdit),
                disabled: !can_continue,
            },
            pt,
            &mut texts,
        );
        draw_icon_button(
            &mut surface,
            preview_rc,
            "预览",
            UiActionGlyph::Preview,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::Preview),
                disabled: !has_single,
            },
            pt,
            &mut texts,
        );
        draw_icon_button(
            &mut surface,
            pin_rc,
            "重新贴图",
            UiActionGlyph::Pin,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::Pin),
                disabled: !has_single,
            },
            pt,
            &mut texts,
        );
        draw_icon_button(
            &mut surface,
            in_place_rc,
            "原位贴图",
            UiActionGlyph::PinInPlace,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::PinInPlace),
                disabled: !can_in_place,
            },
            pt,
            &mut texts,
        );
        draw_icon_button(
            &mut surface,
            copy_rc,
            "复制图片",
            UiActionGlyph::Copy,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::Copy),
                disabled: !has_single,
            },
            pt,
            &mut texts,
        );
        draw_icon_button(
            &mut surface,
            save_rc,
            "另存为…",
            UiActionGlyph::SaveAs,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::SaveAs),
                disabled: !has_single,
            },
            pt,
            &mut texts,
        );

        // 第二排：批量操作（选中至少 1 条可用；拼接需至少 2 条）
        let stitch_rc = PhysicalRect::new(row1_x, row2_y, single_w as u32, btn_h);
        let batch_rc = PhysicalRect::new(stitch_rc.right() + b_gap, row2_y, single_w as u32, btn_h);
        let files_rc = PhysicalRect::new(batch_rc.right() + b_gap, row2_y, single_w as u32, btn_h);

        draw_icon_button(
            &mut surface,
            stitch_rc,
            "拼接",
            UiActionGlyph::Collage,
            ButtonStyle {
                variant: ButtonVariant::Primary,
                hovered: st.hovered == Some(HistoryControl::Stitch),
                disabled: !can_stitch,
            },
            pt,
            &mut texts,
        );
        draw_icon_button(
            &mut surface,
            batch_rc,
            "批量另存",
            UiActionGlyph::BatchSave,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::BatchSave),
                disabled: !has_selection,
            },
            pt,
            &mut texts,
        );
        draw_icon_button(
            &mut surface,
            files_rc,
            "复制文件",
            UiActionGlyph::Copy,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::CopyFiles),
                disabled: !has_selection,
            },
            pt,
            &mut texts,
        );

        st.hits.push(HistoryHit {
            id: HistoryControl::ContinueEdit,
            rect: cont_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::Preview,
            rect: preview_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::Pin,
            rect: pin_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::PinInPlace,
            rect: in_place_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::Copy,
            rect: copy_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::SaveAs,
            rect: save_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::Stitch,
            rect: stitch_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::BatchSave,
            rect: batch_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::CopyFiles,
            rect: files_rc,
        });
    }

    blit_surface_with_texts(hdc, w, h, &st.bgra, &st.fonts, &texts);
}

fn render_lightbox(st: &mut HistoryWinState, hdc: HDC) {
    let w = st.width;
    let h = st.height;
    if w <= 0 || h <= 0 {
        return;
    }
    let need = (w as usize) * (h as usize) * 4;
    if st.bgra.len() != need {
        st.bgra.resize(need, 0);
    }

    let pt = PanelTheme::for_scale(st.scale);
    let s = pt.scale;
    let pad = (24.0 * s).round() as i32;
    let top_h = (56.0 * s).round() as i32;
    let bottom_h = (64.0 * s).round() as i32;
    let avail_w = (w - pad * 2).max(1) as u32;
    let avail_h = (h - top_h - bottom_h - pad * 2).max(1) as u32;

    let Some(entry_index) = st.lightbox.as_ref().map(|lb| lb.entry_index) else {
        return;
    };
    let Some(entry) = st.store.entries().get(entry_index).cloned() else {
        st.lightbox = None;
        return;
    };
    let visible_len = st.visible.len();
    let vis_pos = st.visible.iter().position(|&i| i == entry_index);
    let title = match vis_pos {
        Some(pos) => format!(
            "[{}] {} × {} · {} / {}",
            entry.kind,
            entry.width,
            entry.height,
            pos + 1,
            visible_len.max(1)
        ),
        None => format!("[{}] {} × {}", entry.kind, entry.width, entry.height),
    };

    // 解码并缩放当前条目（按条目 id 与可用区域缓存，切换 / 缩放窗口时才重新加载）。
    let key = (entry.id, avail_w, avail_h);
    let needs_load = st
        .lightbox
        .as_ref()
        .is_some_and(|lb| lb.cache_key != Some(key));
    if needs_load {
        let loaded = HistoryStore::load_frame(&entry.path);
        if let Some(lb) = st.lightbox.as_mut() {
            if lb.entry_index != entry_index {
                return;
            }
            lb.cache_key = Some(key);
            match loaded {
                Some(frame) => {
                    lb.image = Some(build_fit_image(&frame, avail_w, avail_h));
                    lb.frame = Some(frame);
                    lb.error = None;
                }
                None => {
                    lb.image = None;
                    lb.frame = None;
                    lb.error = Some("无法加载图片".into());
                }
            }
        }
    }

    st.hits.clear();
    let mut texts: Vec<TextRun> = Vec::with_capacity(32);
    let mut image_blit: Option<(PhysicalPoint, usize, usize)> = None;

    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);
        surface.fill_rect(0, 0, w, h, LIGHTBOX_BG);

        // 顶栏：标题 + 键盘提示
        texts.push(TextRun {
            x: pad,
            y: 0,
            width: (w - pad * 2 - (220.0 * s).round() as i32).max(80),
            height: top_h,
            text: title,
            style: TextStyle::UiTitle,
            align: TextAlign::LeftEllipsis,
            color: WHITE,
        });
        texts.push(TextRun {
            x: w - pad - (220.0 * s).round() as i32,
            y: 0,
            width: (220.0 * s).round() as i32,
            height: top_h,
            text: "← → 切换 · Home / End 首尾 · Esc 关闭".into(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: LIGHTBOX_HINT,
        });
        surface.fill_rect(0, top_h - 1, w, 1, Rgba::new(0x2A, 0x2E, 0x36, 0xFF));

        if let Some(image) = st.lightbox.as_ref().and_then(|lb| lb.image.as_ref()) {
            let area_top = top_h + pad;
            let area_h = (h - top_h - bottom_h - pad * 2).max(1);
            let img_x = (w - image.w as i32) / 2;
            let img_y = area_top + ((area_h - image.h as i32).max(0)) / 2;
            let frame_rc =
                PhysicalRect::new(img_x - 1, img_y - 1, image.w as u32 + 2, image.h as u32 + 2);
            surface.stroke_rounded_rect(frame_rc, 3.0 * s, 1.0, Rgba::new(0x3A, 0x40, 0x4B, 0xFF));
            image_blit = Some((PhysicalPoint::new(img_x, img_y), image.w, image.h));
        } else if let Some(err) = st.lightbox.as_ref().and_then(|lb| lb.error.clone()) {
            texts.push(TextRun {
                x: pad,
                y: top_h + pad,
                width: (w - pad * 2).max(80),
                height: (h - top_h - bottom_h - pad * 2).max(40),
                text: err,
                style: TextStyle::UiBody,
                align: TextAlign::Center,
                color: LIGHTBOX_ERROR,
            });
        }

        // 底栏：左侧上一张 / 下一张，右侧复制 / 另存 / 关闭
        let bar_y = h - bottom_h;
        surface.fill_rect(0, bar_y, w, bottom_h, WHITE);
        surface.fill_rect(0, bar_y, w, 1, TOOLBAR_BORDER);
        let btn_y = bar_y + (bottom_h - pt.btn_h) / 2;
        let btn_h = pt.btn_h as u32;
        let gap = (8.0 * s).round() as i32;
        let nav_w = (92.0 * s).round() as i32;
        let act_w = (96.0 * s).round() as i32;
        let close_w = (88.0 * s).round() as i32;
        let prev_rc = PhysicalRect::new(pad, btn_y, nav_w as u32, btn_h);
        let next_rc = PhysicalRect::new(prev_rc.right() + gap, btn_y, nav_w as u32, btn_h);
        let close_rc = PhysicalRect::new(w - pad - close_w, btn_y, close_w as u32, btn_h);
        let save_rc = PhysicalRect::new(close_rc.x - gap - act_w, btn_y, act_w as u32, btn_h);
        let copy_rc = PhysicalRect::new(save_rc.x - gap - act_w, btn_y, act_w as u32, btn_h);

        draw_modern_button(
            &mut surface,
            prev_rc,
            "上一张",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::LightboxPrev),
                disabled: visible_len == 0,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            next_rc,
            "下一张",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::LightboxNext),
                disabled: visible_len == 0,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            copy_rc,
            "复制图片",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::LightboxCopy),
                disabled: false,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            save_rc,
            "另存为…",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(HistoryControl::LightboxSaveAs),
                disabled: false,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            close_rc,
            "关闭",
            ButtonStyle {
                variant: ButtonVariant::Primary,
                hovered: st.hovered == Some(HistoryControl::LightboxClose),
                disabled: false,
            },
            pt,
            &mut texts,
        );
        st.hits.push(HistoryHit {
            id: HistoryControl::LightboxPrev,
            rect: prev_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::LightboxNext,
            rect: next_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::LightboxCopy,
            rect: copy_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::LightboxSaveAs,
            rect: save_rc,
        });
        st.hits.push(HistoryHit {
            id: HistoryControl::LightboxClose,
            rect: close_rc,
        });

        // 底栏中部显示当前条目文件名与保存位置（空间足够时）
        let hint_x = next_rc.right() + (16.0 * s).round() as i32;
        let hint_w = copy_rc.x - hint_x - (12.0 * s).round() as i32;
        if hint_w >= (80.0 * s).round() as i32 {
            let name = entry
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            texts.push(TextRun {
                x: hint_x,
                y: btn_y,
                width: hint_w,
                height: pt.btn_h,
                text: name,
                style: TextStyle::UiCaption,
                align: TextAlign::LeftEllipsis,
                color: TEXT_HINT,
            });
        }
    }

    if let Some((pos, iw, ih)) = image_blit {
        if let Some(image) = st.lightbox.as_ref().and_then(|lb| lb.image.as_ref()) {
            if image.w == iw && image.h == ih {
                blit_lightbox_image(&mut st.bgra, (w as usize, h as usize), image, pos);
            }
        }
    }

    blit_surface_with_texts(hdc, w, h, &st.bgra, &st.fonts, &texts);
}

/// 打开灯箱；条目下标越界时忽略。
fn open_lightbox(st: &mut HistoryWinState, full_index: usize) {
    if full_index >= st.store.entries().len() {
        return;
    }
    st.lightbox = Some(LightboxState {
        entry_index: full_index,
        image: None,
        frame: None,
        cache_key: None,
        error: None,
    });
}

/// 在灯箱中切换到当前可见序列的 `delta` 邻居（循环），切换后清空解码缓存。
fn move_lightbox(st: &mut HistoryWinState, delta: i32) {
    let Some(current) = st.lightbox.as_ref().map(|lb| lb.entry_index) else {
        return;
    };
    let Some(next) = lightbox_step(current, &st.visible, delta) else {
        return;
    };
    if next == current {
        return;
    }
    if let Some(lb) = st.lightbox.as_mut() {
        lb.entry_index = next;
        lb.image = None;
        lb.frame = None;
        lb.cache_key = None;
        lb.error = None;
    }
}

/// 灯箱跳转到当前可见序列首项（`to_end = false`）或末项。
fn jump_lightbox(st: &mut HistoryWinState, to_end: bool) {
    let target = if to_end {
        st.visible.last().copied()
    } else {
        st.visible.first().copied()
    };
    let Some(target) = target else {
        return;
    };
    if let Some(lb) = st.lightbox.as_mut() {
        if lb.entry_index != target {
            lb.entry_index = target;
            lb.image = None;
            lb.frame = None;
            lb.cache_key = None;
            lb.error = None;
        }
    }
}

/// 键盘移动选择后滚动列表，使目标条目所在行完整可见。
fn ensure_position_visible(st: &mut HistoryWinState, pos: usize) {
    let pt = PanelTheme::for_scale(st.scale);
    let s = pt.scale;
    // 顶部不再单独占用标题栏：窗口标题已在系统标题栏显示，内容区第一行直接是标签栏。
    let header_h = 0;
    let filter_h = (52.0 * s).round() as i32;
    let grid_top = header_h + filter_h;
    let f_pad_y = (10.0 * s).round() as i32;
    let info_h = (22.0 * s).round() as i32;
    let info_gap = (4.0 * s).round() as i32;
    let row_gap = (8.0 * s).round() as i32;
    let footer_h = f_pad_y * 2 + info_h + info_gap + pt.btn_h * 2 + row_gap;
    let pad = (22.0 * s).round() as i32;
    let cols = if st.width >= (760.0 * s).round() as i32 {
        3
    } else {
        2
    };
    let gap = (16.0 * s).round() as i32;
    let thumb_stage_h = (138.0 * s).round() as i32;
    let card_meta_h = (42.0 * s).round() as i32;
    let card_h = thumb_stage_h + card_meta_h;
    let row = (pos as i32) / cols.max(1);
    let top = pad + row * (card_h + gap);
    let bottom = top + card_h;
    let view_h = (st.height - grid_top - footer_h).max(1);
    if top < st.scroll_y {
        st.scroll_y = top;
    } else if bottom > st.scroll_y + view_h {
        st.scroll_y = bottom - view_h;
    }
    st.scroll_y = st.scroll_y.clamp(0, st.max_scroll.max(0));
}

/// 列表视图方向键：移动单一选择并滚动到目标条目。
fn keyboard_move(st: &mut HistoryWinState, delta: i32) -> bool {
    let Some(pos) = selection_step(&st.selected, &st.visible, delta) else {
        return false;
    };
    select_position(&mut st.selected, &mut st.anchor, &st.visible, pos);
    ensure_position_visible(st, pos);
    true
}

/// 列表视图 Home / End：跳到当前可见序列首项或末项并滚动到目标条目。
fn keyboard_jump(st: &mut HistoryWinState, to_end: bool) -> bool {
    if st.visible.is_empty() {
        return false;
    }
    let pos = if to_end { st.visible.len() - 1 } else { 0 };
    select_position(&mut st.selected, &mut st.anchor, &st.visible, pos);
    ensure_position_visible(st, pos);
    true
}

fn hit_history(hits: &[HistoryHit], pt: PhysicalPoint) -> Option<HistoryControl> {
    hits.iter()
        .rev()
        .find(|h| h.rect.contains(pt))
        .map(|h| h.id)
}

unsafe extern "system" fn history_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            let s = HISTORY_WIN
                .with(|slot| slot.borrow().as_ref().map(|st| st.scale))
                .unwrap_or(1.0);
            mmi.ptMinTrackSize.x = (680.0 * s).round() as i32;
            mmi.ptMinTrackSize.y = (460.0 * s).round() as i32;
            LRESULT(0)
        }
        WM_SIZE => {
            let nw = (lparam.0 & 0xFFFF) as i16 as i32;
            let nh = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            HISTORY_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if nw > 0 && nh > 0 {
                        st.width = nw;
                        st.height = nh;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            HISTORY_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    render_history(st, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            HISTORY_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if !st.tracking {
                        track_mouse_leave(hwnd);
                        st.tracking = true;
                    }
                    let next = hit_history(&st.hits, pt);
                    if next != st.hovered {
                        st.hovered = next;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            HISTORY_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    st.tracking = false;
                    if st.hovered.take().is_some() {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let over = HISTORY_WIN.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|st| st.hovered.is_some())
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
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            HISTORY_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if st.lightbox.is_some() {
                        return;
                    }
                    let step = (56.0 * st.scale).round() as i32;
                    let next = (st.scroll_y - delta.signum() * step).clamp(0, st.max_scroll);
                    if next != st.scroll_y {
                        st.scroll_y = next;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_DELETE_CONFIRM => {
            HISTORY_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if st.pending_delete.take().is_some() {
                        let _ = unsafe { KillTimer(hwnd, TIMER_DELETE_CONFIRM) };
                        let _ = unsafe { InvalidateRect(hwnd, None, false) };
                    }
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let mut invalidate = false;
            HISTORY_WIN.with(|slot| {
                let mut borrow = slot.borrow_mut();
                let Some(st) = borrow.as_mut() else {
                    return;
                };
                if st.lightbox.is_some() {
                    let mut handled = true;
                    if vk == VK_ESCAPE.0 {
                        st.lightbox = None;
                        st.hovered = None;
                    } else if vk == VK_LEFT.0 {
                        move_lightbox(st, -1);
                    } else if vk == VK_RIGHT.0 {
                        move_lightbox(st, 1);
                    } else if vk == VK_HOME.0 {
                        jump_lightbox(st, false);
                    } else if vk == VK_END.0 {
                        jump_lightbox(st, true);
                    } else {
                        handled = false;
                    }
                    if handled {
                        invalidate = true;
                    }
                    return;
                }
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                if vk == VK_ESCAPE.0 {
                    if !st.selected.is_empty() {
                        st.selected.clear();
                        st.anchor = None;
                        invalidate = true;
                    }
                } else if vk == VK_LEFT.0 || vk == VK_UP.0 {
                    if keyboard_move(st, -1) {
                        invalidate = true;
                    }
                } else if vk == VK_RIGHT.0 || vk == VK_DOWN.0 {
                    if keyboard_move(st, 1) {
                        invalidate = true;
                    }
                } else if vk == VK_HOME.0 {
                    if keyboard_jump(st, false) {
                        invalidate = true;
                    }
                } else if vk == VK_END.0 {
                    if keyboard_jump(st, true) {
                        invalidate = true;
                    }
                } else if vk == VK_RETURN.0 {
                    if st.selected.len() == 1 {
                        if let Some(&idx) = st.selected.iter().next() {
                            open_lightbox(st, idx);
                            invalidate = true;
                        }
                    }
                } else if vk == VK_A.0 && ctrl {
                    toggle_select_all_in_order(&mut st.selected, &mut st.anchor, &st.visible);
                    invalidate = true;
                }
            });
            if invalidate {
                let _ = unsafe { InvalidateRect(hwnd, None, false) };
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let pt = mouse_point(lparam);
            // 沿用既有交互：双击缩略图卡片 = 选中并按记录重新贴图；大图灯箱由「预览」按钮或回车打开。
            let frame = HISTORY_WIN.with(|slot| {
                let mut borrow = slot.borrow_mut();
                let st = borrow.as_mut()?;
                if st.lightbox.is_some() {
                    return None;
                }
                if let Some(HistoryControl::Card(i)) = hit_history(&st.hits, pt) {
                    cancel_pending_delete(st);
                    if let Some(pos) = st.visible.iter().position(|&x| x == i) {
                        select_position(&mut st.selected, &mut st.anchor, &st.visible, pos);
                    }
                    let entry = st.store.entries().get(i)?;
                    return HistoryStore::load_frame(&entry.path);
                }
                None
            });
            if let Some(f) = frame {
                if let Err(err) = pin::spawn_pin_window(f) {
                    error!("failed to pin history image: {err}");
                }
            }
            let _ = unsafe { InvalidateRect(hwnd, None, false) };
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let pt = mouse_point(lparam);
            let mut toast_msg: Option<(String, ToastTone)> = None;
            let action = HISTORY_WIN.with(|slot| {
                let mut borrow = slot.borrow_mut();
                let st = borrow.as_mut()?;
                let hit = hit_history(&st.hits, pt);
                if st.lightbox.is_some() {
                    let Some(ctrl) = hit else {
                        if st.pending_delete.is_some() {
                            cancel_pending_delete(st);
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        }
                        return None;
                    };
                    return match ctrl {
                        HistoryControl::LightboxClose => {
                            st.lightbox = None;
                            st.hovered = None;
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                            None
                        }
                        HistoryControl::LightboxPrev => {
                            move_lightbox(st, -1);
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                            None
                        }
                        HistoryControl::LightboxNext => {
                            move_lightbox(st, 1);
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                            None
                        }
                        HistoryControl::LightboxCopy | HistoryControl::LightboxSaveAs => {
                            let entry = st
                                .lightbox
                                .as_ref()
                                .and_then(|lb| st.store.entries().get(lb.entry_index))
                                .cloned()?;
                            let frame = HistoryStore::load_frame(&entry.path)?;
                            Some(match ctrl {
                                HistoryControl::LightboxCopy => HistoryAction::CopyImage(frame),
                                _ => HistoryAction::SaveAs(frame),
                            })
                        }
                        _ => None,
                    };
                }
                let Some(hit) = hit else {
                    if st.pending_delete.is_some() {
                        cancel_pending_delete(st);
                        let _ = unsafe { InvalidateRect(hwnd, None, false) };
                    }
                    return None;
                };
                match hit {
                    HistoryControl::Card(i) => {
                        cancel_pending_delete(st);
                        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
                        let pos = st.visible.iter().position(|&x| x == i)?;
                        selection_click_in_order(
                            &mut st.selected,
                            &mut st.anchor,
                            &st.visible,
                            pos,
                            ctrl,
                            shift,
                        );
                        let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        None
                    }
                    HistoryControl::Refresh => {
                        reload_store_and_thumbs(st);
                        toast_msg = Some(("已刷新历史列表".into(), ToastTone::Success));
                        let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        None
                    }
                    HistoryControl::ClearAll => {
                        cancel_pending_delete(st);
                        if !st.store.entries().is_empty() {
                            st.store.clear();
                            st.thumbs.clear();
                            st.selected.clear();
                            st.anchor = None;
                            st.lightbox = None;
                            st.scroll_y = 0;
                            recompute_visible(st);
                            toast_msg = Some(("已清空历史记录".into(), ToastTone::Success));
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        }
                        None
                    }
                    HistoryControl::SelectAll => {
                        cancel_pending_delete(st);
                        toggle_select_all_in_order(&mut st.selected, &mut st.anchor, &st.visible);
                        let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        None
                    }
                    HistoryControl::Filter(filter) => {
                        cancel_pending_delete(st);
                        if st.filter != filter {
                            st.filter = filter;
                            st.scroll_y = 0;
                            st.selected.clear();
                            st.anchor = None;
                            recompute_visible(st);
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        }
                        None
                    }
                    HistoryControl::ContinueEdit => {
                        cancel_pending_delete(st);
                        let entry = single_selected_entry(st)?;
                        let source = match st.store.load_session(&entry) {
                            Some(session) => Some(ContinueEditSource::Session(session)),
                            None => {
                                HistoryStore::load_frame(&entry.path).map(ContinueEditSource::Frame)
                            }
                        };
                        Some(HistoryAction::ContinueEdit(source))
                    }
                    HistoryControl::Preview => {
                        cancel_pending_delete(st);
                        if st.selected.len() == 1 {
                            if let Some(&idx) = st.selected.iter().next() {
                                open_lightbox(st, idx);
                                let _ = unsafe { InvalidateRect(hwnd, None, false) };
                            }
                        }
                        None
                    }
                    HistoryControl::Pin
                    | HistoryControl::PinInPlace
                    | HistoryControl::Copy
                    | HistoryControl::SaveAs => {
                        cancel_pending_delete(st);
                        let entry = single_selected_entry(st)?;
                        let frame = HistoryStore::load_frame(&entry.path)?;
                        match hit {
                            HistoryControl::Pin => Some(HistoryAction::Pin(frame)),
                            HistoryControl::Copy => Some(HistoryAction::CopyImage(frame)),
                            HistoryControl::SaveAs => Some(HistoryAction::SaveAs(frame)),
                            HistoryControl::PinInPlace => {
                                let desktop =
                                    enumerate_monitors().ok().and_then(|m| virtual_bounds(&m));
                                match plan_in_place_pin(entry.origin, desktop) {
                                    InPlacePinPlan::InPlace(origin) => {
                                        let mut f = frame;
                                        f.bounds = PhysicalRect::new(
                                            origin.x,
                                            origin.y,
                                            f.width(),
                                            f.height(),
                                        );
                                        Some(HistoryAction::Pin(f))
                                    }
                                    InPlacePinPlan::NoOrigin => {
                                        toast_msg = Some((
                                            "该记录没有原始位置信息，已按普通贴图显示".into(),
                                            ToastTone::Info,
                                        ));
                                        Some(HistoryAction::Pin(frame))
                                    }
                                    InPlacePinPlan::OffScreen => {
                                        toast_msg = Some((
                                            "原始位置不在当前屏幕范围内，已按普通贴图显示".into(),
                                            ToastTone::Info,
                                        ));
                                        Some(HistoryAction::Pin(frame))
                                    }
                                }
                            }
                            _ => None,
                        }
                    }
                    HistoryControl::Stitch => {
                        cancel_pending_delete(st);
                        if st.selected.len() < 2 {
                            return None;
                        }
                        let mut sources = Vec::with_capacity(st.selected.len());
                        for &full_index in &st.visible {
                            if !st.selected.contains(&full_index) {
                                continue;
                            }
                            if let Some(entry) = st.store.entries().get(full_index) {
                                if let Some(frame) = HistoryStore::load_frame(&entry.path) {
                                    sources.push(CollageSource {
                                        frame,
                                        captured_at: Some(entry.timestamp),
                                    });
                                }
                            }
                        }
                        if sources.len() < 2 {
                            toast_msg = Some((
                                "至少需要 2 张可读取的图片才能拼接".into(),
                                ToastTone::Error,
                            ));
                            return None;
                        }
                        Some(HistoryAction::Stitch(sources))
                    }
                    HistoryControl::BatchSave => {
                        cancel_pending_delete(st);
                        let paths = selected_paths(st);
                        if paths.is_empty() {
                            return None;
                        }
                        Some(HistoryAction::BatchSave(paths))
                    }
                    HistoryControl::CopyFiles => {
                        cancel_pending_delete(st);
                        let paths = selected_paths(st);
                        if paths.is_empty() {
                            return None;
                        }
                        Some(HistoryAction::CopyFiles(paths))
                    }
                    HistoryControl::DeleteSelected => {
                        if st.selected.is_empty() {
                            cancel_pending_delete(st);
                            return None;
                        }
                        let now = Instant::now();
                        let (step, next_pending) =
                            delete_confirm_click(st.pending_delete, now, DELETE_CONFIRM_WINDOW);
                        match step {
                            DeleteConfirmStep::Armed => {
                                st.pending_delete = next_pending;
                                let _ = unsafe {
                                    SetTimer(
                                        hwnd,
                                        TIMER_DELETE_CONFIRM,
                                        DELETE_CONFIRM_WINDOW_MS,
                                        None,
                                    )
                                };
                                let _ = unsafe { InvalidateRect(hwnd, None, false) };
                                None
                            }
                            DeleteConfirmStep::Confirmed => {
                                st.pending_delete = None;
                                let _ = unsafe { KillTimer(hwnd, TIMER_DELETE_CONFIRM) };
                                let removed = delete_selected_entries(st);
                                if removed > 0 {
                                    toast_msg = Some((
                                        format!("已删除 {} 条记录", removed),
                                        ToastTone::Success,
                                    ));
                                }
                                let _ = unsafe { InvalidateRect(hwnd, None, false) };
                                None
                            }
                        }
                    }
                    _ => None,
                }
            });

            match action {
                Some(HistoryAction::Pin(frame)) => {
                    if let Err(err) = pin::spawn_pin_window(frame) {
                        error!("failed to pin history image: {err}");
                    }
                }
                Some(HistoryAction::CopyImage(frame)) => match write_image_to_clipboard(&frame) {
                    Ok(()) => {
                        toast_msg = Some(("已复制到剪贴板".into(), ToastTone::Success));
                    }
                    Err(err) => {
                        error!("failed to copy history image: {err}");
                        toast_msg = Some((format!("复制失败：{err}"), ToastTone::Error));
                    }
                },
                Some(HistoryAction::SaveAs(frame)) => {
                    let cfg = AppConfig::load();
                    let format = ImageFileFormat::from_key(&cfg.save_image_format);
                    let quality = cfg.save_jpeg_quality.clamp(1, 100) as u8;
                    let level = PngCompressionLevel::from_key(&cfg.png_compression);
                    if let Err(err) =
                        save_image_with_dialog_named(hwnd, &frame, format, quality, level, None)
                    {
                        error!("failed to save history image: {err}");
                        toast_msg = Some((format!("另存失败：{err}"), ToastTone::Error));
                    }
                }
                Some(HistoryAction::ContinueEdit(source)) => match source {
                    Some(ContinueEditSource::Session(session)) => {
                        if let Err(err) = crate::image_editor::open_image_editor_with_session(
                            session.raw_frame,
                            session.annotations,
                            session.next_step,
                        ) {
                            error!("failed to open image editor with session: {err}");
                            toast_msg = Some((format!("打开编辑器失败：{err}"), ToastTone::Error));
                        }
                    }
                    Some(ContinueEditSource::Frame(frame)) => {
                        if let Err(err) = crate::image_editor::open_image_editor(frame) {
                            error!("failed to open image editor: {err}");
                            toast_msg = Some((format!("打开编辑器失败：{err}"), ToastTone::Error));
                        }
                    }
                    None => {
                        toast_msg = Some(("无法读取该记录图片".into(), ToastTone::Error));
                    }
                },
                Some(HistoryAction::BatchSave(paths)) => {
                    if let Some(dir) = pick_folder_dialog(hwnd, "选择批量另存目录", None) {
                        let outcome = copy_entries_to_dir(&paths, &dir);
                        let (message, tone) = batch_copy_message(&outcome);
                        toast_msg = Some((message, tone));
                    }
                }
                Some(HistoryAction::CopyFiles(paths)) => match write_files_to_clipboard(&paths) {
                    Ok(()) => {
                        toast_msg =
                            Some((format!("已复制 {} 个文件", paths.len()), ToastTone::Success));
                    }
                    Err(err) => {
                        error!("failed to copy history files: {err}");
                        toast_msg = Some((format!("复制文件失败：{err}"), ToastTone::Error));
                    }
                },
                Some(HistoryAction::Stitch(sources)) => {
                    if let Err(err) = crate::collage_ui::open_collage_window(sources) {
                        error!("failed to open collage window: {err}");
                        toast_msg = Some((format!("无法打开拼接窗口：{err}"), ToastTone::Error));
                    }
                }
                None => {}
            }
            if let Some((message, tone)) = toast_msg {
                crate::toast::show_message_for_window(hwnd, message, tone);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            HISTORY_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().take() {
                    let _ = unsafe { KillTimer(st.hwnd, TIMER_DELETE_CONFIRM) };
                }
            });
            crate::memory::reclaim_after_transient_close();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistoryCategory;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_ui_dir(tag: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp")
            .join(format!(
                "pureshot_history_ui_test_{tag}_{}_{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn selection_click_handles_plain_ctrl_shift_and_ctrl_shift() {
        let order: Vec<usize> = (0..5).collect();
        let mut selected = BTreeSet::new();
        let mut anchor = None;

        // 普通点击：单选并设置 anchor。
        selection_click_in_order(&mut selected, &mut anchor, &order, 2, false, false);
        assert_eq!(selected, BTreeSet::from([2]));
        assert_eq!(anchor, Some(2));

        // Ctrl 点击：切换并更新 anchor。
        selection_click_in_order(&mut selected, &mut anchor, &order, 4, true, false);
        assert_eq!(selected, BTreeSet::from([2, 4]));
        assert_eq!(anchor, Some(4));
        selection_click_in_order(&mut selected, &mut anchor, &order, 2, true, false);
        assert_eq!(selected, BTreeSet::from([4]));
        assert_eq!(anchor, Some(2));

        // Shift 点击：按 anchor 范围替换选择。
        selection_click_in_order(&mut selected, &mut anchor, &order, 1, false, false);
        selection_click_in_order(&mut selected, &mut anchor, &order, 3, false, true);
        assert_eq!(selected, BTreeSet::from([1, 2, 3]));
        assert_eq!(anchor, Some(1));
        selection_click_in_order(&mut selected, &mut anchor, &order, 0, false, true);
        assert_eq!(selected, BTreeSet::from([0, 1]));
        assert_eq!(anchor, Some(1));

        // Ctrl+Shift：在原选择上叠加范围。
        selected = BTreeSet::from([4]);
        anchor = Some(1);
        selection_click_in_order(&mut selected, &mut anchor, &order, 3, true, true);
        assert_eq!(selected, BTreeSet::from([1, 2, 3, 4]));
        assert_eq!(anchor, Some(1));

        // 无 anchor 的 Shift 退化为普通点击。
        selected = BTreeSet::from([4]);
        anchor = None;
        selection_click_in_order(&mut selected, &mut anchor, &order, 2, false, true);
        assert_eq!(selected, BTreeSet::from([2]));
        assert_eq!(anchor, Some(2));
    }

    #[test]
    fn selection_click_ignores_out_of_range_and_empty_list() {
        let order: Vec<usize> = (0..5).collect();
        let mut selected = BTreeSet::from([1]);
        let mut anchor = Some(1);
        selection_click_in_order(&mut selected, &mut anchor, &order, 5, false, false);
        selection_click_in_order(&mut selected, &mut anchor, &order, 9, true, true);
        assert_eq!(selected, BTreeSet::from([1]));
        assert_eq!(anchor, Some(1));

        let mut empty = BTreeSet::new();
        let mut no_anchor = None;
        selection_click_in_order(&mut empty, &mut no_anchor, &[], 0, false, false);
        assert!(empty.is_empty());
        assert_eq!(no_anchor, None);
    }

    #[test]
    fn selection_in_filtered_order_maps_visible_positions_to_full_indices() {
        // 筛选后可见序列是 [0, 2, 4]，Shift 范围选择应选中可见区间对应的全量下标。
        let order = [0usize, 2, 4];
        let mut selected = BTreeSet::new();
        let mut anchor = None;
        selection_click_in_order(&mut selected, &mut anchor, &order, 0, false, false);
        selection_click_in_order(&mut selected, &mut anchor, &order, 2, false, true);
        assert_eq!(selected, BTreeSet::from([0, 2, 4]));
        assert_eq!(anchor, Some(0));

        // Ctrl 切换跳过隐藏条目。
        selection_click_in_order(&mut selected, &mut anchor, &order, 1, true, false);
        assert_eq!(selected, BTreeSet::from([0, 4]));
        assert_eq!(anchor, Some(1));
    }

    #[test]
    fn selection_clamp_drops_invalid_and_clears_when_empty() {
        let order = [0usize, 1, 2];
        let mut selected = BTreeSet::from([0, 2, 9]);
        let mut anchor = Some(9);
        clamp_selection_to_order(&mut selected, &mut anchor, &order);
        assert_eq!(selected, BTreeSet::from([0, 2]));
        assert_eq!(anchor, None);

        let mut selected = BTreeSet::from([0, 2, 9]);
        let mut anchor = Some(2);
        clamp_selection_to_order(&mut selected, &mut anchor, &order);
        assert_eq!(selected, BTreeSet::from([0, 2]));
        assert_eq!(anchor, Some(2));

        // 筛选外的选中条目被丢弃。
        let mut selected = BTreeSet::from([1, 3]);
        let mut anchor = Some(1);
        clamp_selection_to_order(&mut selected, &mut anchor, &[0, 2]);
        assert!(selected.is_empty());
        assert_eq!(anchor, None);

        let mut selected = BTreeSet::from([1]);
        let mut anchor = Some(1);
        clamp_selection_to_order(&mut selected, &mut anchor, &[]);
        assert!(selected.is_empty());
        assert_eq!(anchor, None);
    }

    #[test]
    fn select_all_and_toggle_select_all() {
        let order: Vec<usize> = (0..4).collect();
        let mut selected = BTreeSet::new();
        let mut anchor = None;
        toggle_select_all_in_order(&mut selected, &mut anchor, &order);
        assert_eq!(selected, BTreeSet::from([0, 1, 2, 3]));
        assert_eq!(anchor, Some(0));
        assert!(is_all_selected_in_order(&selected, &order));

        toggle_select_all_in_order(&mut selected, &mut anchor, &order);
        assert!(selected.is_empty());
        assert_eq!(anchor, None);

        // 部分选中时「全选」补齐全部。
        selected = BTreeSet::from([1]);
        anchor = Some(1);
        toggle_select_all_in_order(&mut selected, &mut anchor, &order);
        assert_eq!(selected, BTreeSet::from([0, 1, 2, 3]));
        assert_eq!(anchor, Some(0));

        // 空列表全选保持为空。
        let mut empty = BTreeSet::new();
        let mut no_anchor = None;
        toggle_select_all_in_order(&mut empty, &mut no_anchor, &[]);
        assert!(empty.is_empty());
        assert_eq!(no_anchor, None);
        assert!(!is_all_selected_in_order(&empty, &[]));
    }

    #[test]
    fn select_all_in_filtered_view_only_selects_visible_entries() {
        let order = [1usize, 4, 5];
        let mut selected = BTreeSet::from([0, 2]);
        let mut anchor = Some(2);
        toggle_select_all_in_order(&mut selected, &mut anchor, &order);
        assert_eq!(selected, BTreeSet::from([1, 4, 5]));
        assert!(is_all_selected_in_order(&selected, &order));
    }

    #[test]
    fn blit_thumb_clipped_stays_inside_clip_rect() {
        let thumb = ThumbImage {
            w: 4,
            h: 3,
            bgra: vec![0xAA; 4 * 3 * 4],
        };
        let mut dst = vec![0u8; 10 * 8 * 4];
        // 缩略图左上角在 (6, 4)，裁剪矩形覆盖 x∈[5,9)、y∈[3,6) → 仅重叠区域 3×2 被写入。
        let clip = PhysicalRect::new(5, 3, 4, 3);
        blit_thumb_clipped(&mut dst, (10, 8), &thumb, PhysicalPoint::new(6, 4), clip);
        let written = |x: usize, y: usize| dst[(y * 10 + x) * 4] == 0xAA;
        assert!(written(6, 4) && written(7, 5) && written(8, 5));
        assert!(!written(5, 4), "x before thumb must remain untouched");
        assert!(!written(6, 6), "y below clip rect must remain untouched");
        assert!(!written(5, 2), "outside thumb must remain untouched");
        assert!(!written(9, 4), "thumb right edge is clipped at x=9");
    }

    #[test]
    fn selection_step_moves_through_visible_order_and_clamps() {
        let order = [0usize, 2, 4, 6];
        // 无选择时：向下选首项、向上选末项。
        assert_eq!(selection_step(&BTreeSet::new(), &order, 1), Some(0));
        assert_eq!(selection_step(&BTreeSet::new(), &order, -1), Some(3));
        assert_eq!(selection_step(&BTreeSet::new(), &[], 1), None);

        // 从中间向下/向上移动并夹取边界。
        let selected = BTreeSet::from([4]);
        assert_eq!(selection_step(&selected, &order, 1), Some(3));
        assert_eq!(selection_step(&selected, &order, -1), Some(1));
        assert_eq!(selection_step(&BTreeSet::from([6]), &order, 1), Some(3));
        assert_eq!(selection_step(&BTreeSet::from([0]), &order, -1), Some(0));
    }

    #[test]
    fn lightbox_step_navigates_visible_entries_with_wrap() {
        let order = [1usize, 3, 5];
        assert_eq!(lightbox_step(1, &order, 1), Some(3));
        assert_eq!(lightbox_step(3, &order, 1), Some(5));
        // 末尾下一张回绕到首项，首项上一张回绕到末项。
        assert_eq!(lightbox_step(5, &order, 1), Some(1));
        assert_eq!(lightbox_step(1, &order, -1), Some(5));
        // 当前条目不在可见序列时回到第一项；空序列返回 None。
        assert_eq!(lightbox_step(2, &order, 1), Some(1));
        assert_eq!(lightbox_step(1, &[], 1), None);
    }

    #[test]
    fn plan_in_place_pin_handles_origin_desktop_and_legacy() {
        let desktop = Some(PhysicalRect::new(-1920, 0, 3840, 1080));
        assert_eq!(
            plan_in_place_pin(Some(PhysicalPoint::new(100, 50)), desktop),
            InPlacePinPlan::InPlace(PhysicalPoint::new(100, 50))
        );
        assert_eq!(
            plan_in_place_pin(Some(PhysicalPoint::new(-500, 50)), desktop),
            InPlacePinPlan::InPlace(PhysicalPoint::new(-500, 50))
        );
        assert_eq!(
            plan_in_place_pin(Some(PhysicalPoint::new(5000, 50)), desktop),
            InPlacePinPlan::OffScreen
        );
        assert_eq!(plan_in_place_pin(None, desktop), InPlacePinPlan::NoOrigin);
        // 无显示器信息时只要有原点就按原位贴图处理。
        assert_eq!(
            plan_in_place_pin(Some(PhysicalPoint::new(10, 10)), None),
            InPlacePinPlan::InPlace(PhysicalPoint::new(10, 10))
        );
        assert_eq!(plan_in_place_pin(None, None), InPlacePinPlan::NoOrigin);
    }

    #[test]
    fn build_fit_image_scales_down_and_keeps_small_images() {
        let frame = CapturedFrame::new(
            PhysicalRect::new(0, 0, 200, 100),
            [0x10, 0x20, 0x30, 0xFF].repeat(200 * 100),
        )
        .unwrap();
        let fit = build_fit_image(&frame, 100, 100);
        assert_eq!((fit.w, fit.h), (100, 50));
        assert_eq!(fit.bgra.len(), 100 * 50 * 4);
        assert_eq!(&fit.bgra[0..4], &[0x10, 0x20, 0x30, 0xFF]);

        // 小图不放大。
        let small = build_fit_image(&frame, 1000, 1000);
        assert_eq!((small.w, small.h), (200, 100));

        // 高长图按高度受限。
        let tall = CapturedFrame::new(
            PhysicalRect::new(0, 0, 40, 400),
            [0xAA, 0xBB, 0xCC, 0xFF].repeat(40 * 400),
        )
        .unwrap();
        let fit_tall = build_fit_image(&tall, 500, 100);
        assert_eq!((fit_tall.w, fit_tall.h), (10, 100));
    }

    #[test]
    fn visible_entry_indices_filters_by_category_preserving_order() {
        let make = |kind: &str, category: HistoryCategory, id: u64| HistoryEntry {
            id,
            timestamp: id,
            width: 8,
            height: 6,
            kind: kind.into(),
            path: PathBuf::from(format!("shot_{id}.png")),
            has_session: false,
            origin: None,
            category,
        };
        let entries = vec![
            make("保存", HistoryCategory::Capture, 5),
            make("长图", HistoryCategory::LongStitch, 4),
            make("图片编辑", HistoryCategory::ImageEdit, 3),
            make("复制", HistoryCategory::Capture, 2),
            make("长图", HistoryCategory::LongStitch, 1),
        ];
        assert_eq!(
            visible_entry_indices(&entries, HistoryFilter::All),
            vec![0, 1, 2, 3, 4]
        );
        assert_eq!(
            visible_entry_indices(&entries, HistoryFilter::Capture),
            vec![0, 3]
        );
        assert_eq!(
            visible_entry_indices(&entries, HistoryFilter::LongStitch),
            vec![1, 4]
        );
        assert_eq!(
            visible_entry_indices(&entries, HistoryFilter::ImageEdit),
            vec![2]
        );
        // 筛选器计数与可见序列一致。
        for filter in HistoryFilter::ALL {
            assert_eq!(
                filter.count(&entries),
                visible_entry_indices(&entries, filter).len()
            );
        }
    }

    #[test]
    fn select_position_sets_single_selection_and_anchor_in_visible_order() {
        let order = [2usize, 5, 7];
        let mut selected = BTreeSet::from([0, 1]);
        let mut anchor = Some(0);
        select_position(&mut selected, &mut anchor, &order, 1);
        assert_eq!(selected, BTreeSet::from([5]));
        assert_eq!(anchor, Some(1));
        // 越界位置不改变选择。
        select_position(&mut selected, &mut anchor, &order, 3);
        assert_eq!(selected, BTreeSet::from([5]));
        assert_eq!(anchor, Some(1));
    }

    #[test]
    fn delete_confirm_transitions_within_and_after_window() {
        let window = Duration::from_secs(3);
        let t0 = Instant::now();

        let (step, pending) = delete_confirm_click(None, t0, window);
        assert_eq!(step, DeleteConfirmStep::Armed);
        assert_eq!(pending, Some(t0));
        assert!(delete_confirm_armed(
            pending,
            t0 + Duration::from_secs(2),
            window
        ));

        let (step, pending) = delete_confirm_click(pending, t0 + Duration::from_secs(2), window);
        assert_eq!(step, DeleteConfirmStep::Confirmed);
        assert_eq!(pending, None);

        // 恰好 3 秒边界仍算窗口内。
        let (step, _) = delete_confirm_click(Some(t0), t0 + window, window);
        assert_eq!(step, DeleteConfirmStep::Confirmed);

        // 超过 3 秒视为重新开始确认。
        let after = t0 + window + Duration::from_millis(1);
        let (step, pending) = delete_confirm_click(Some(t0), after, window);
        assert_eq!(step, DeleteConfirmStep::Armed);
        assert_eq!(pending, Some(after));
        assert!(!delete_confirm_armed(Some(t0), after, window));
        assert!(!delete_confirm_armed(None, t0, window));
    }

    #[test]
    fn batch_copy_copies_skips_same_path_and_reports_failures() {
        let dir = temp_ui_dir("batch_copy");
        let src = dir.join("src");
        let dest = dir.join("dest");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dest).unwrap();
        let a = src.join("shot_1.png");
        let b = src.join("shot_2.png");
        fs::write(&a, b"one").unwrap();
        fs::write(&b, b"two").unwrap();

        let outcome = copy_entries_to_dir(&[a.clone(), b.clone()], &dest);
        assert_eq!(
            outcome,
            BatchCopyOutcome {
                copied: 2,
                skipped_same: 0,
                failed: 0
            }
        );
        assert_eq!(fs::read(dest.join("shot_1.png")).unwrap(), b"one");
        assert_eq!(fs::read(dest.join("shot_2.png")).unwrap(), b"two");
        assert_eq!(
            batch_copy_message(&outcome),
            ("已另存 2 个文件".to_string(), ToastTone::Success)
        );

        // 源与目标同路径：跳过，不覆盖。
        let same = copy_entries_to_dir(&[dest.join("shot_1.png")], &dest);
        assert_eq!(
            same,
            BatchCopyOutcome {
                copied: 0,
                skipped_same: 1,
                failed: 0
            }
        );
        assert_eq!(
            batch_copy_message(&same),
            ("所选文件已位于目标目录".to_string(), ToastTone::Info)
        );

        // 混合部分成功、部分失败。
        let missing = src.join("missing.png");
        let partial = copy_entries_to_dir(&[src.join("shot_1.png"), missing], &dest);
        assert_eq!(
            partial,
            BatchCopyOutcome {
                copied: 1,
                skipped_same: 0,
                failed: 1
            }
        );
        assert_eq!(
            batch_copy_message(&partial),
            ("已另存 1 个文件，1 个失败".to_string(), ToastTone::Error)
        );
        assert_eq!(
            batch_copy_message(&BatchCopyOutcome {
                copied: 0,
                skipped_same: 0,
                failed: 2
            }),
            ("另存失败 2 个文件".to_string(), ToastTone::Error)
        );

        let _ = fs::remove_dir_all(dir);
    }
}
