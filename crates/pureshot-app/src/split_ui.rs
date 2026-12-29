//! 长图分割独立窗口：方向/等分/精确/网格、可编辑分割线与 PNG 子目录导出。

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Once;

use pureshot_core::{
    equal_split_cuts, normalize_split_cuts, split_frame_with_overlap, split_grid_equal,
    CapturedFrame, PhysicalPoint, PhysicalRect, Rgba, SplitDirection,
};
use pureshot_platform::PlatformError;
use pureshot_ui::save_name::sanitize_file_stem;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, HDC, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_DELETE, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics, IsIconic,
    RegisterClassW, SetForegroundWindow, ShowWindow, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, HTCLIENT,
    MINMAXINFO, SM_CXSCREEN, SM_CYSCREEN, SW_RESTORE, SW_SHOW, WM_CAPTURECHANGED, WM_DESTROY,
    WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::config::AppConfig;
use crate::floating_ui::{
    apply_cursor, apply_window_app_icon, blit_surface_with_texts, draw_modern_button,
    draw_panel_card, mouse_point, track_mouse_leave, window_scale_factor, ButtonStyle,
    ButtonVariant, CursorKind, WM_MOUSELEAVE,
};
use crate::render::Surface;
use crate::text::{FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    PanelTheme, ACCENT, PANEL_CANVAS_BG, TEXT_HINT, TOOLBAR_BORDER, TOOLBAR_HOVER, TOOLBAR_ICON,
    WHITE,
};

const SPLIT_CLASS: windows::core::PCWSTR = w!("PureShot.SplitWindow");
static REGISTER_SPLIT_CLASS: Once = Once::new();
const OVERLAP_STEP: u32 = 8;
const MIN_PARTS: u32 = 2;
const MAX_PARTS: u32 = 50;
const MIN_GRID: u32 = 1;
const MAX_GRID: u32 = 20;
const CUT_HOVER: Rgba = Rgba::new(0xF9, 0x73, 0x16, 0xFF);
const CUT_SELECTED: Rgba = Rgba::new(0x0B, 0x5C, 0xD5, 0xFF);

/// 长图分割方向（网格为界面层附加的第三选项）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplitAxis {
    /// 沿 y 轴上下切（切线水平）。
    Vertical,
    /// 沿 x 轴左右切（切线垂直）。
    Horizontal,
    /// 按行列等分网格。
    Grid,
}

/// 长图分割模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplitMode {
    Equal,
    Precise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplitControl {
    Axis(SplitAxis),
    Mode(SplitMode),
    PartsMinus,
    PartsPlus,
    RowsMinus,
    RowsPlus,
    ColsMinus,
    ColsPlus,
    OverlapMinus,
    OverlapPlus,
    ResetPrecise,
    Export,
    Close,
}

#[derive(Debug, Clone, Copy)]
struct SplitHit {
    control: SplitControl,
    rect: PhysicalRect,
}

#[derive(Debug, Clone, Copy)]
struct StepperRects {
    minus: PhysicalRect,
    value: PhysicalRect,
    plus: PhysicalRect,
}

struct PreviewImage {
    w: usize,
    h: usize,
    bgra: Vec<u8>,
}

struct SplitWinState {
    hwnd: HWND,
    scale: f32,
    width: i32,
    height: i32,
    fonts: FontSet,
    bgra: Vec<u8>,
    frame: CapturedFrame,
    source_path: Option<PathBuf>,
    stem: String,
    axis: SplitAxis,
    mode: SplitMode,
    parts: u32,
    rows: u32,
    cols: u32,
    overlap: u32,
    precise_cuts: Vec<u32>,
    precise_touched: bool,
    hovered_control: Option<SplitControl>,
    hovered_cut: Option<usize>,
    selected_cut: Option<usize>,
    dragging_cut: Option<usize>,
    tracking: bool,
    hits: Vec<SplitHit>,
    image_rect: PhysicalRect,
    preview: Option<PreviewImage>,
    preview_target: (usize, usize),
}

thread_local! {
    static SPLIT_WIN: RefCell<Option<SplitWinState>> = const { RefCell::new(None) };
}

/// 打开长图分割窗口；`source_path` 为图片原始文件路径（截图/长截图来源为 None）。
///
/// 单实例：窗口已打开时替换为新帧并置前聚焦。
#[allow(dead_code)]
pub fn open_split_window(
    frame: CapturedFrame,
    source_path: Option<PathBuf>,
) -> Result<(), PlatformError> {
    let existing = SPLIT_WIN.with(|slot| slot.borrow().as_ref().map(|st| st.hwnd));
    if let Some(hwnd) = existing {
        SPLIT_WIN.with(|slot| {
            if let Some(st) = slot.borrow_mut().as_mut() {
                st.set_frame(frame, source_path);
                unsafe {
                    let _ = InvalidateRect(st.hwnd, None, false);
                }
            }
        });
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        return Ok(());
    }

    let hinst = unsafe { GetModuleHandleW(None)? };
    REGISTER_SPLIT_CLASS.call_once(|| unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(split_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: SPLIT_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
    });

    let sx = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sy = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let scale = window_scale_factor(HWND::default());
    let win_w = ((880.0 * scale).round() as i32).min((sx - 64).max(640));
    let win_h = ((620.0 * scale).round() as i32).min((sy - 80).max(480));
    let x = ((sx - win_w) / 2).max(16);
    let y = ((sy - win_h) / 2).max(16);

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            SPLIT_CLASS,
            w!("PureShot 长图分割"),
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
    let stem = current_split_stem(source_path.as_deref());
    let precise_cuts = equal_split_cuts(frame.height(), MIN_PARTS);

    let state = SplitWinState {
        hwnd,
        scale,
        width: cw,
        height: ch,
        fonts: FontSet::new(scale),
        bgra: vec![0u8; (cw as usize) * (ch as usize) * 4],
        frame,
        source_path,
        stem,
        axis: SplitAxis::Vertical,
        mode: SplitMode::Equal,
        parts: MIN_PARTS,
        rows: 2,
        cols: 2,
        overlap: 0,
        precise_cuts,
        precise_touched: false,
        hovered_control: None,
        hovered_cut: None,
        selected_cut: None,
        dragging_cut: None,
        tracking: false,
        hits: Vec::with_capacity(24),
        image_rect: PhysicalRect::default(),
        preview: None,
        preview_target: (0, 0),
    };
    SPLIT_WIN.with(|slot| {
        *slot.borrow_mut() = Some(state);
    });
    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

impl SplitWinState {
    fn set_frame(&mut self, frame: CapturedFrame, source_path: Option<PathBuf>) {
        self.frame = frame;
        self.source_path = source_path;
        self.stem = current_split_stem(self.source_path.as_deref());
        self.preview = None;
        self.preview_target = (0, 0);
        self.precise_touched = false;
        self.hovered_control = None;
        self.hovered_cut = None;
        self.selected_cut = None;
        self.dragging_cut = None;
        self.overlap = self.overlap.min(max_overlap(&self.frame));
        let total = line_axis_total(&self.frame, self.axis);
        self.precise_cuts = equal_split_cuts(total, self.parts);
    }

    fn fragment_count(&self) -> usize {
        fragment_count_values(
            &self.frame,
            self.axis,
            self.mode,
            self.parts,
            self.rows,
            self.cols,
            &self.precise_cuts,
        )
    }
}

// ---------- 纯函数：分割/命名/路径/命中 ----------

fn direction_for_axis(axis: SplitAxis) -> Option<SplitDirection> {
    match axis {
        SplitAxis::Vertical => Some(SplitDirection::Vertical),
        SplitAxis::Horizontal => Some(SplitDirection::Horizontal),
        SplitAxis::Grid => None,
    }
}

fn axis_total(frame: &CapturedFrame, direction: SplitDirection) -> u32 {
    match direction {
        SplitDirection::Vertical => frame.height(),
        SplitDirection::Horizontal => frame.width(),
    }
}

fn line_axis_total(frame: &CapturedFrame, axis: SplitAxis) -> u32 {
    direction_for_axis(axis).map_or(0, |direction| axis_total(frame, direction))
}

fn max_overlap(frame: &CapturedFrame) -> u32 {
    frame.width().min(frame.height()) / 2
}

/// 纵向/横向当前使用的分割线（像素坐标，规范化升序）；网格返回空列表。
fn current_cuts(
    axis: SplitAxis,
    mode: SplitMode,
    total: u32,
    parts: u32,
    precise_cuts: &[u32],
) -> Vec<u32> {
    match axis {
        SplitAxis::Grid => Vec::new(),
        SplitAxis::Vertical | SplitAxis::Horizontal => match mode {
            SplitMode::Equal => equal_split_cuts(total, parts),
            SplitMode::Precise => normalize_split_cuts(total, precise_cuts),
        },
    }
}

/// 网格行列等分线（与 `split_grid_equal` 内部使用的等分切点一致）。
fn grid_cuts(frame: &CapturedFrame, rows: u32, cols: u32) -> (Vec<u32>, Vec<u32>) {
    let rows = rows.max(1);
    let cols = cols.max(1);
    (
        equal_split_cuts(frame.height(), rows),
        equal_split_cuts(frame.width(), cols),
    )
}

fn fragment_count_values(
    frame: &CapturedFrame,
    axis: SplitAxis,
    mode: SplitMode,
    parts: u32,
    rows: u32,
    cols: u32,
    precise_cuts: &[u32],
) -> usize {
    match axis {
        SplitAxis::Grid => {
            let (row_cuts, col_cuts) = grid_cuts(frame, rows, cols);
            (row_cuts.len() + 1) * (col_cuts.len() + 1)
        }
        SplitAxis::Vertical | SplitAxis::Horizontal => {
            let total = line_axis_total(frame, axis);
            current_cuts(axis, mode, total, parts, precise_cuts).len() + 1
        }
    }
}

/// 解析精确分割线文本：支持逗号/空白分隔的像素数值与百分比（如 `300, 50%`），
/// 百分比按 `round(total * p / 100)` 换算；忽略非法/越界项，最终规范化排序去重。
#[allow(dead_code)]
fn parse_precise_cuts(total: u32, spec: &str) -> Vec<u32> {
    if total < 2 {
        return Vec::new();
    }
    let mut cuts = Vec::new();
    for token in spec.split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；')) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let px = if let Some(percent_part) = token.strip_suffix('%') {
            let Ok(percent) = percent_part.trim().parse::<f64>() else {
                continue;
            };
            if !percent.is_finite() || percent <= 0.0 || percent >= 100.0 {
                continue;
            }
            ((total as f64 * percent / 100.0).round() as u32).min(total)
        } else {
            let Ok(px) = token.parse::<u32>() else {
                continue;
            };
            px
        };
        if (1..total).contains(&px) {
            cuts.push(px);
        }
    }
    normalize_split_cuts(total, &cuts)
}

/// 命中最近的分割线（距离不超过 `tolerance`；等距时取坐标较小者）。
fn hit_split_cut(cuts: &[u32], pointer_axis_px: u32, tolerance: u32) -> Option<usize> {
    let mut best: Option<(usize, u32)> = None;
    for (idx, &cut) in cuts.iter().enumerate() {
        let distance = cut.abs_diff(pointer_axis_px);
        if distance > tolerance {
            continue;
        }
        if best.is_none_or(|(_, best_distance)| distance < best_distance) {
            best = Some((idx, distance));
        }
    }
    best.map(|(idx, _)| idx)
}

/// 添加一条精确分割线：越界或重复位置忽略，结果规范化。
fn add_split_cut(cuts: &[u32], px: u32, total: u32) -> Vec<u32> {
    let mut next = cuts.to_vec();
    if (1..total).contains(&px) {
        next.push(px);
    }
    normalize_split_cuts(total, &next)
}

/// 移动指定索引的分割线到 `new_px`（夹紧到有效范围），结果规范化。
fn move_split_cut(cuts: &[u32], idx: usize, new_px: u32, total: u32) -> Vec<u32> {
    let mut next = cuts.to_vec();
    if total < 2 || idx >= next.len() {
        return normalize_split_cuts(total, &next);
    }
    next[idx] = new_px.clamp(1, total - 1);
    normalize_split_cuts(total, &next)
}

/// 删除指定索引的分割线；越界索引原样规范化返回。
fn remove_split_cut(cuts: &[u32], idx: usize) -> Vec<u32> {
    let mut next = cuts.to_vec();
    if idx < next.len() {
        next.remove(idx);
    }
    next.sort_unstable();
    next.dedup();
    next
}

/// 分割输出文件名：`<stem>_01.png`、`_02.png`…（至少两位，超过 99 自然三位）。
fn split_output_names(stem: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("{stem}_{:02}.png", index + 1))
        .collect()
}

/// 选择不冲突的输出子目录：`<stem>_分割` 已存在则依次尝试 `_2`、`_3`…
fn pick_split_output_dir(base_dir: &Path, stem: &str, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let first = base_dir.join(format!("{stem}_分割"));
    if !exists(&first) {
        return first;
    }
    let mut suffix = 2u32;
    loop {
        let candidate = base_dir.join(format!("{stem}_分割_{suffix}"));
        if !exists(&candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn resolve_split_stem(source_path: Option<&Path>, auto_name: &str) -> String {
    let source_stem = source_path
        .and_then(|path| path.file_stem())
        .map(|stem| stem.to_string_lossy().trim().to_string())
        .filter(|stem| !stem.is_empty());
    if let Some(stem) = source_stem {
        return sanitize_file_stem(&stem);
    }
    let auto_stem = Path::new(auto_name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.trim().is_empty())
        .unwrap_or_else(|| auto_name.to_string());
    sanitize_file_stem(&auto_stem)
}

fn current_split_stem(source_path: Option<&Path>) -> String {
    let config = AppConfig::load();
    let auto_name = config.format_auto_save_filename_with("", "", "");
    resolve_split_stem(source_path, &auto_name)
}

fn split_base_dir(source_path: Option<&Path>) -> PathBuf {
    if let Some(parent) = source_path
        .and_then(|path| path.parent())
        .filter(|parent| !parent.as_os_str().is_empty() && parent.is_dir())
    {
        return parent.to_path_buf();
    }
    let config = AppConfig::load();
    let save_dir = config.save_dir.trim();
    if !save_dir.is_empty() {
        let dir = PathBuf::from(save_dir);
        if fs::create_dir_all(&dir).is_ok() {
            return dir;
        }
    }
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()) {
        return PathBuf::from(profile).join("Pictures");
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// 将切片逐张编码为 PNG 写入不冲突的输出子目录；任一张失败立即停止并保留已写文件。
fn export_split_fragments(
    fragments: &[CapturedFrame],
    base_dir: &Path,
    stem: &str,
) -> Result<(usize, PathBuf), String> {
    let dir = pick_split_output_dir(base_dir, stem, |path| path.exists());
    fs::create_dir_all(&dir).map_err(|error| format!("创建输出目录失败：{error}"))?;
    let names = split_output_names(stem, fragments.len());
    let total = fragments.len();
    for (index, (fragment, name)) in fragments.iter().zip(names.iter()).enumerate() {
        let bytes = fragment
            .encode_png()
            .map_err(|error| format!("编码第 {}/{} 张失败：{error}", index + 1, total))?;
        let path = dir.join(name);
        fs::write(&path, &bytes).map_err(|error| {
            format!(
                "写入 {} 失败（已写入 {} 张）：{error}",
                path.display(),
                index
            )
        })?;
    }
    Ok((fragments.len(), dir))
}

fn export_from_state(state: &SplitWinState) -> Result<(usize, PathBuf), String> {
    let fragments = match state.axis {
        SplitAxis::Grid => split_grid_equal(&state.frame, state.rows, state.cols),
        SplitAxis::Vertical | SplitAxis::Horizontal => {
            let Some(direction) = direction_for_axis(state.axis) else {
                return Err("未知分割方向".to_string());
            };
            let total = axis_total(&state.frame, direction);
            let cuts = current_cuts(
                state.axis,
                state.mode,
                total,
                state.parts,
                &state.precise_cuts,
            );
            let overlap = state.overlap.min(max_overlap(&state.frame));
            split_frame_with_overlap(&state.frame, direction, &cuts, overlap)
        }
    };
    let base_dir = split_base_dir(state.source_path.as_deref());
    export_split_fragments(&fragments, &base_dir, &state.stem)
}

// ---------- 预览与坐标换算 ----------

fn build_preview(frame: &CapturedFrame, max_w: usize, max_h: usize) -> PreviewImage {
    let sw = frame.width() as usize;
    let sh = frame.height() as usize;
    if sw == 0 || sh == 0 || frame.bgra.len() < sw.saturating_mul(sh).saturating_mul(4) {
        return PreviewImage {
            w: 0,
            h: 0,
            bgra: Vec::new(),
        };
    }
    let max_w = max_w.max(1);
    let max_h = max_h.max(1);
    let ratio = (max_w as f32 / sw as f32).min(max_h as f32 / sh as f32);
    let tw = ((sw as f32 * ratio).round() as usize).clamp(1, max_w);
    let th = ((sh as f32 * ratio).round() as usize).clamp(1, max_h);
    let mut bgra = vec![0u8; tw.saturating_mul(th).saturating_mul(4)];
    for y in 0..th {
        let sy = (y * sh / th).min(sh - 1);
        let src_row = sy * sw * 4;
        let dst_row = y * tw * 4;
        for x in 0..tw {
            let sx = (x * sw / tw).min(sw - 1);
            let src = src_row + sx * 4;
            let dst = dst_row + x * 4;
            bgra[dst..dst + 4].copy_from_slice(&frame.bgra[src..src + 4]);
        }
    }
    PreviewImage { w: tw, h: th, bgra }
}

fn blit_preview(dst: &mut [u8], dst_size: (usize, usize), preview: &PreviewImage, x: i32, y: i32) {
    let (dst_w, dst_h) = dst_size;
    for py in 0..preview.h {
        let dy = y + py as i32;
        if dy < 0 || dy >= dst_h as i32 {
            continue;
        }
        let src_row = py * preview.w * 4;
        let dst_row = dy as usize * dst_w * 4;
        for px in 0..preview.w {
            let dx = x + px as i32;
            if dx < 0 || dx >= dst_w as i32 {
                continue;
            }
            let src = src_row + px * 4;
            let dst_off = dst_row + dx as usize * 4;
            dst[dst_off..dst_off + 4].copy_from_slice(&preview.bgra[src..src + 4]);
            dst[dst_off + 3] = 255;
        }
    }
}

fn axis_px_to_display(
    rect: PhysicalRect,
    axis_px: u32,
    total: u32,
    direction: SplitDirection,
) -> f32 {
    let ratio = if total == 0 {
        0.0
    } else {
        axis_px as f32 / total as f32
    };
    match direction {
        SplitDirection::Vertical => rect.y as f32 + ratio * rect.height as f32,
        SplitDirection::Horizontal => rect.x as f32 + ratio * rect.width as f32,
    }
}

fn pointer_to_axis_px(
    rect: PhysicalRect,
    pointer: PhysicalPoint,
    total: u32,
    direction: SplitDirection,
) -> u32 {
    if total == 0 {
        return 0;
    }
    let (origin, span, coord) = match direction {
        SplitDirection::Vertical => (rect.y, rect.height as i32, pointer.y),
        SplitDirection::Horizontal => (rect.x, rect.width as i32, pointer.x),
    };
    if span <= 0 {
        return 0;
    }
    let offset = (coord - origin).clamp(0, span) as f32;
    let ratio = offset / span as f32;
    (ratio * total as f32).round().clamp(0.0, total as f32) as u32
}

fn cut_hit_tolerance(
    image_rect: PhysicalRect,
    total: u32,
    direction: SplitDirection,
    scale: f32,
) -> u32 {
    let span = match direction {
        SplitDirection::Vertical => image_rect.height,
        SplitDirection::Horizontal => image_rect.width,
    } as f32;
    if span <= 0.0 || total == 0 {
        return 1;
    }
    let grab_px = (8.0 * scale).max(4.0);
    ((grab_px * total as f32 / span).ceil() as u32).max(1)
}

// ---------- 绘制辅助 ----------

fn push_text(
    texts: &mut Vec<TextRun>,
    rect: PhysicalRect,
    text: impl Into<String>,
    style: TextStyle,
    align: TextAlign,
    color: Rgba,
) {
    texts.push(TextRun {
        x: rect.x,
        y: rect.y,
        width: rect.width as i32,
        height: rect.height as i32,
        text: text.into(),
        style,
        align,
        color,
    });
}

fn stepper_rects(x: i32, y: i32, width: i32, height: i32, scale: f32) -> StepperRects {
    let button_w = ((32.0 * scale).round() as i32).max(1);
    let gap = ((5.0 * scale).round() as i32).max(1);
    let minus = PhysicalRect::new(x, y, button_w as u32, height.max(1) as u32);
    let plus = PhysicalRect::new(
        x + width - button_w,
        y,
        button_w as u32,
        height.max(1) as u32,
    );
    let value_x = minus.right() + gap;
    let value_w = (plus.x - gap - value_x).max(10);
    let value = PhysicalRect::new(value_x, y, value_w as u32, height.max(1) as u32);
    StepperRects { minus, value, plus }
}

#[allow(clippy::too_many_arguments)]
fn draw_stepper(
    surface: &mut Surface<'_>,
    rects: StepperRects,
    value_text: &str,
    minus_ctrl: SplitControl,
    plus_ctrl: SplitControl,
    minus_enabled: bool,
    plus_enabled: bool,
    hovered: Option<SplitControl>,
    pt: PanelTheme,
    texts: &mut Vec<TextRun>,
    hits: &mut Vec<SplitHit>,
) {
    draw_modern_button(
        surface,
        rects.minus,
        "-",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: hovered == Some(minus_ctrl),
            disabled: !minus_enabled,
        },
        pt,
        texts,
    );
    draw_modern_button(
        surface,
        rects.plus,
        "+",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: hovered == Some(plus_ctrl),
            disabled: !plus_enabled,
        },
        pt,
        texts,
    );
    surface.fill_rounded_rect(rects.value, pt.ctrl_radius, pt.control_bg);
    surface.stroke_rounded_rect(rects.value, pt.ctrl_radius, 1.0, pt.control_border);
    let color = if minus_enabled || plus_enabled {
        pt.text_primary
    } else {
        pt.text_disabled
    };
    push_text(
        texts,
        rects.value,
        value_text,
        TextStyle::UiSemibold,
        TextAlign::Center,
        color,
    );
    if minus_enabled {
        hits.push(SplitHit {
            control: minus_ctrl,
            rect: rects.minus,
        });
    }
    if plus_enabled {
        hits.push(SplitHit {
            control: plus_ctrl,
            rect: rects.plus,
        });
    }
}

fn draw_cut_line(
    surface: &mut Surface<'_>,
    image_rect: PhysicalRect,
    direction: SplitDirection,
    cut: u32,
    total: u32,
    thickness: i32,
    color: Rgba,
) {
    if image_rect.width == 0 || image_rect.height == 0 || total == 0 || thickness <= 0 {
        return;
    }
    let pos = axis_px_to_display(image_rect, cut, total, direction).round() as i32;
    let half = thickness / 2;
    match direction {
        SplitDirection::Vertical => {
            let x = image_rect.x;
            let width = image_rect.width as i32;
            let y = (pos - half).clamp(image_rect.y, image_rect.bottom() - 1);
            let halo_top = (y - 1).max(image_rect.y);
            let halo_bottom = (y + thickness + 1).min(image_rect.bottom());
            if halo_bottom > halo_top {
                surface.fill_rect(
                    x,
                    halo_top,
                    width,
                    halo_bottom - halo_top,
                    Rgba::new(255, 255, 255, 170),
                );
            }
            let core_top = y.max(image_rect.y);
            let core_bottom = (y + thickness).min(image_rect.bottom());
            if core_bottom > core_top {
                surface.fill_rect(x, core_top, width, core_bottom - core_top, color);
            }
        }
        SplitDirection::Horizontal => {
            let y = image_rect.y;
            let height = image_rect.height as i32;
            let x = (pos - half).clamp(image_rect.x, image_rect.right() - 1);
            let halo_left = (x - 1).max(image_rect.x);
            let halo_right = (x + thickness + 1).min(image_rect.right());
            if halo_right > halo_left {
                surface.fill_rect(
                    halo_left,
                    y,
                    halo_right - halo_left,
                    height,
                    Rgba::new(255, 255, 255, 170),
                );
            }
            let core_left = x.max(image_rect.x);
            let core_right = (x + thickness).min(image_rect.right());
            if core_right > core_left {
                surface.fill_rect(core_left, y, core_right - core_left, height, color);
            }
        }
    }
}

struct CutOverlay<'a> {
    axis: SplitAxis,
    mode: SplitMode,
    parts: u32,
    rows: u32,
    cols: u32,
    precise_cuts: &'a [u32],
    hovered_cut: Option<usize>,
    dragging_cut: Option<usize>,
    selected_cut: Option<usize>,
    frame_width: u32,
    frame_height: u32,
    scale: f32,
}

fn draw_cut_overlay(surface: &mut Surface<'_>, spec: &CutOverlay<'_>, image_rect: PhysicalRect) {
    let base_thickness = ((2.0 * spec.scale).round() as i32).max(1);
    match spec.axis {
        SplitAxis::Grid => {
            let rows = spec.rows.max(1);
            let cols = spec.cols.max(1);
            let row_cuts = equal_split_cuts(spec.frame_height, rows);
            let col_cuts = equal_split_cuts(spec.frame_width, cols);
            for cut in row_cuts {
                draw_cut_line(
                    surface,
                    image_rect,
                    SplitDirection::Vertical,
                    cut,
                    spec.frame_height,
                    base_thickness,
                    ACCENT,
                );
            }
            for cut in col_cuts {
                draw_cut_line(
                    surface,
                    image_rect,
                    SplitDirection::Horizontal,
                    cut,
                    spec.frame_width,
                    base_thickness,
                    ACCENT,
                );
            }
        }
        SplitAxis::Vertical | SplitAxis::Horizontal => {
            let Some(direction) = direction_for_axis(spec.axis) else {
                return;
            };
            let total = match direction {
                SplitDirection::Vertical => spec.frame_height,
                SplitDirection::Horizontal => spec.frame_width,
            };
            let cuts = current_cuts(spec.axis, spec.mode, total, spec.parts, spec.precise_cuts);
            for (index, cut) in cuts.iter().enumerate() {
                let is_hover = spec.mode == SplitMode::Precise
                    && (spec.hovered_cut == Some(index) || spec.dragging_cut == Some(index));
                let is_selected =
                    spec.mode == SplitMode::Precise && spec.selected_cut == Some(index);
                let (thickness, color) = if is_hover {
                    (base_thickness + 2, CUT_HOVER)
                } else if is_selected {
                    (base_thickness + 1, CUT_SELECTED)
                } else {
                    (base_thickness, ACCENT)
                };
                draw_cut_line(
                    surface, image_rect, direction, *cut, total, thickness, color,
                );
            }
        }
    }
}

// ---------- 渲染 ----------

fn render_split(state: &mut SplitWinState, hdc: HDC) {
    let width = state.width;
    let height = state.height;
    if width <= 0 || height <= 0 {
        return;
    }
    let need = (width as usize) * (height as usize) * 4;
    if state.bgra.len() != need {
        state.bgra.resize(need, 0);
    }

    let pt = PanelTheme::for_scale(state.scale);
    let s = pt.scale;
    let pad = (20.0 * s).round() as i32;
    let header_h = (50.0 * s).round() as i32;
    let footer_h = (62.0 * s).round() as i32;
    let gap = (16.0 * s).round() as i32;
    let panel_w = (238.0 * s).round() as i32;
    let content_top = header_h + pad;
    let min_content_h = (120.0 * s).round() as i32;
    let content_bottom = (height - footer_h - pad).max(content_top + min_content_h);
    let content_h = (content_bottom - content_top).max(40);
    let panel_x = (width - pad - panel_w).max(pad);
    let panel_rect = PhysicalRect::new(
        panel_x,
        content_top,
        (width - pad - panel_x).max(80) as u32,
        content_h as u32,
    );
    let stage_w = (panel_rect.x - gap - pad).max(80);
    let stage_rect = PhysicalRect::new(pad, content_top, stage_w as u32, content_h as u32);

    let stage_pad = (12.0 * s).round() as i32;
    let stage_inner = PhysicalRect::new(
        stage_rect.x + stage_pad,
        stage_rect.y + stage_pad,
        (stage_rect.width as i32 - stage_pad * 2).max(1) as u32,
        (stage_rect.height as i32 - stage_pad * 2).max(1) as u32,
    );

    let target_w = ((560.0 * s).round() as usize)
        .min(stage_inner.width as usize)
        .max(1);
    let target_h = ((360.0 * s).round() as usize)
        .min(stage_inner.height as usize)
        .max(1);
    let target = (target_w, target_h);
    if state.preview_target != target || state.preview.is_none() {
        state.preview = Some(build_preview(&state.frame, target_w, target_h));
        state.preview_target = target;
    }
    let image_rect = match state.preview.as_ref() {
        Some(preview) if preview.w > 0 && preview.h > 0 => {
            let iw = preview.w as i32;
            let ih = preview.h as i32;
            PhysicalRect::new(
                stage_inner.x + (stage_inner.width as i32 - iw) / 2,
                stage_inner.y + (stage_inner.height as i32 - ih) / 2,
                preview.w as u32,
                preview.h as u32,
            )
        }
        _ => PhysicalRect::new(stage_inner.x, stage_inner.y, 1, 1),
    };
    state.image_rect = image_rect;

    let mut texts: Vec<TextRun> = Vec::with_capacity(64);
    let mut hits: Vec<SplitHit> = Vec::with_capacity(24);
    let export_count = state.fragment_count();

    {
        let mut surface = Surface::new(width as usize, height as usize, &mut state.bgra);
        surface.fill_rect(0, 0, width, height, PANEL_CANVAS_BG);

        // 顶栏
        surface.fill_rect(0, 0, width, header_h, WHITE);
        surface.fill_rect(0, header_h - 1, width, 1, TOOLBAR_BORDER);
        push_text(
            &mut texts,
            PhysicalRect::new(pad, 0, (240.0 * s).round() as u32, header_h as u32),
            "长图分割",
            TextStyle::UiTitle,
            TextAlign::Left,
            TOOLBAR_ICON,
        );
        let info = match state.source_path.as_ref().and_then(|path| path.file_name()) {
            Some(name) => format!(
                "{} · {} × {} px",
                name.to_string_lossy(),
                state.frame.width(),
                state.frame.height()
            ),
            None => format!("{} × {} px", state.frame.width(), state.frame.height()),
        };
        let info_x =
            (width - pad - (360.0 * s).round() as i32).max(pad + (200.0 * s).round() as i32);
        let info_w = (width - pad - info_x).max(60);
        push_text(
            &mut texts,
            PhysicalRect::new(info_x, 0, info_w as u32, header_h as u32),
            info,
            TextStyle::UiCaption,
            TextAlign::LeftEllipsis,
            TEXT_HINT,
        );

        // 底栏
        let footer_y = height - footer_h;
        surface.fill_rect(0, footer_y, width, footer_h, WHITE);
        surface.fill_rect(0, footer_y, width, 1, TOOLBAR_BORDER);

        // 预览卡片与控制面板底板
        draw_panel_card(&mut surface, stage_rect, pt);
        surface.fill_rounded_rect(stage_inner, (7.0 * s).max(1.0), TOOLBAR_HOVER);
        draw_panel_card(&mut surface, panel_rect, pt);

        // 控制面板
        let ppad = (16.0 * s).round() as i32;
        let px = panel_rect.x + ppad;
        let pw = (panel_rect.width as i32 - ppad * 2).max(80);
        let label_h = (16.0 * s).round() as i32;
        let label_gap = (4.0 * s).round() as i32;
        let row_h = (32.0 * s).round() as i32;
        let row_gap = (6.0 * s).round() as i32;
        let sec_gap = (12.0 * s).round() as i32;
        let mut y = panel_rect.y + (12.0 * s).round() as i32;

        // 方向
        push_text(
            &mut texts,
            PhysicalRect::new(px, y, pw as u32, label_h as u32),
            "方向",
            TextStyle::UiCaption,
            TextAlign::Left,
            pt.text_muted,
        );
        y += label_h + label_gap;
        let seg_gap = (6.0 * s).round() as i32;
        let seg_w = ((pw - seg_gap * 2) / 3).max(1);
        let axis_options = [
            (SplitAxis::Vertical, "纵向"),
            (SplitAxis::Horizontal, "横向"),
            (SplitAxis::Grid, "网格"),
        ];
        for (index, (axis, label)) in axis_options.iter().enumerate() {
            let x = px + index as i32 * (seg_w + seg_gap);
            let w = if index == 2 { px + pw - x } else { seg_w };
            let rc = PhysicalRect::new(x, y, w.max(1) as u32, row_h as u32);
            let selected = state.axis == *axis;
            draw_modern_button(
                &mut surface,
                rc,
                label,
                ButtonStyle {
                    variant: if selected {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    },
                    hovered: state.hovered_control == Some(SplitControl::Axis(*axis)),
                    disabled: false,
                },
                pt,
                &mut texts,
            );
            hits.push(SplitHit {
                control: SplitControl::Axis(*axis),
                rect: rc,
            });
        }
        y += row_h + sec_gap;

        // 模式
        push_text(
            &mut texts,
            PhysicalRect::new(px, y, pw as u32, label_h as u32),
            "模式",
            TextStyle::UiCaption,
            TextAlign::Left,
            pt.text_muted,
        );
        y += label_h + label_gap;
        let grid_selected = state.axis == SplitAxis::Grid;
        let mode_gap = (6.0 * s).round() as i32;
        let mode_w = ((pw - mode_gap) / 2).max(1);
        let mode_options = [(SplitMode::Equal, "等分"), (SplitMode::Precise, "精确")];
        for (index, (mode, label)) in mode_options.iter().enumerate() {
            let x = px + index as i32 * (mode_w + mode_gap);
            let w = if index == 1 { px + pw - x } else { mode_w };
            let rc = PhysicalRect::new(x, y, w.max(1) as u32, row_h as u32);
            let selected = !grid_selected && state.mode == *mode;
            draw_modern_button(
                &mut surface,
                rc,
                label,
                ButtonStyle {
                    variant: if selected {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    },
                    hovered: state.hovered_control == Some(SplitControl::Mode(*mode)),
                    disabled: grid_selected,
                },
                pt,
                &mut texts,
            );
            if !grid_selected {
                hits.push(SplitHit {
                    control: SplitControl::Mode(*mode),
                    rect: rc,
                });
            }
        }
        y += row_h;
        if grid_selected {
            push_text(
                &mut texts,
                PhysicalRect::new(
                    px,
                    y + (2.0 * s).round() as i32,
                    pw as u32,
                    (16.0 * s).round() as u32,
                ),
                "网格固定按行列等分",
                TextStyle::UiCaption,
                TextAlign::Left,
                pt.text_hint,
            );
            y += (18.0 * s).round() as i32;
        }
        y += sec_gap;

        // 参数区
        let inline_label_w = (44.0 * s).round() as i32;
        match state.axis {
            SplitAxis::Grid => {
                push_text(
                    &mut texts,
                    PhysicalRect::new(px, y, pw as u32, label_h as u32),
                    "网格行列",
                    TextStyle::UiCaption,
                    TextAlign::Left,
                    pt.text_muted,
                );
                y += label_h + label_gap;
                push_text(
                    &mut texts,
                    PhysicalRect::new(px, y, inline_label_w as u32, row_h as u32),
                    "行数",
                    TextStyle::UiLabel,
                    TextAlign::Left,
                    pt.text_primary,
                );
                let row_rects =
                    stepper_rects(px + inline_label_w, y, pw - inline_label_w, row_h, s);
                let rows_text = state.rows.to_string();
                draw_stepper(
                    &mut surface,
                    row_rects,
                    &rows_text,
                    SplitControl::RowsMinus,
                    SplitControl::RowsPlus,
                    state.rows > MIN_GRID,
                    state.rows < MAX_GRID,
                    state.hovered_control,
                    pt,
                    &mut texts,
                    &mut hits,
                );
                y += row_h + row_gap;
                push_text(
                    &mut texts,
                    PhysicalRect::new(px, y, inline_label_w as u32, row_h as u32),
                    "列数",
                    TextStyle::UiLabel,
                    TextAlign::Left,
                    pt.text_primary,
                );
                let col_rects =
                    stepper_rects(px + inline_label_w, y, pw - inline_label_w, row_h, s);
                let cols_text = state.cols.to_string();
                draw_stepper(
                    &mut surface,
                    col_rects,
                    &cols_text,
                    SplitControl::ColsMinus,
                    SplitControl::ColsPlus,
                    state.cols > MIN_GRID,
                    state.cols < MAX_GRID,
                    state.hovered_control,
                    pt,
                    &mut texts,
                    &mut hits,
                );
                y += row_h;
            }
            SplitAxis::Vertical | SplitAxis::Horizontal => match state.mode {
                SplitMode::Equal => {
                    push_text(
                        &mut texts,
                        PhysicalRect::new(px, y, pw as u32, label_h as u32),
                        "等分",
                        TextStyle::UiCaption,
                        TextAlign::Left,
                        pt.text_muted,
                    );
                    y += label_h + label_gap;
                    push_text(
                        &mut texts,
                        PhysicalRect::new(px, y, inline_label_w as u32, row_h as u32),
                        "份数",
                        TextStyle::UiLabel,
                        TextAlign::Left,
                        pt.text_primary,
                    );
                    let part_rects =
                        stepper_rects(px + inline_label_w, y, pw - inline_label_w, row_h, s);
                    let parts_text = state.parts.to_string();
                    draw_stepper(
                        &mut surface,
                        part_rects,
                        &parts_text,
                        SplitControl::PartsMinus,
                        SplitControl::PartsPlus,
                        state.parts > MIN_PARTS,
                        state.parts < MAX_PARTS,
                        state.hovered_control,
                        pt,
                        &mut texts,
                        &mut hits,
                    );
                    y += row_h;
                }
                SplitMode::Precise => {
                    push_text(
                        &mut texts,
                        PhysicalRect::new(px, y, pw as u32, label_h as u32),
                        "精确分割线",
                        TextStyle::UiCaption,
                        TextAlign::Left,
                        pt.text_muted,
                    );
                    y += label_h + label_gap;
                    let total = line_axis_total(&state.frame, state.axis);
                    let cuts = current_cuts(
                        state.axis,
                        state.mode,
                        total,
                        state.parts,
                        &state.precise_cuts,
                    );
                    push_text(
                        &mut texts,
                        PhysicalRect::new(px, y, pw as u32, (20.0 * s).round() as u32),
                        format!("{} 条 · 共 {} 张", cuts.len(), cuts.len() + 1),
                        TextStyle::UiLabel,
                        TextAlign::Left,
                        pt.text_primary,
                    );
                    y += (22.0 * s).round() as i32;
                    push_text(
                        &mut texts,
                        PhysicalRect::new(px, y, pw as u32, (15.0 * s).round() as u32),
                        "点击预览添加 · 拖动调整",
                        TextStyle::UiCaption,
                        TextAlign::Left,
                        pt.text_hint,
                    );
                    y += (16.0 * s).round() as i32;
                    push_text(
                        &mut texts,
                        PhysicalRect::new(px, y, pw as u32, (15.0 * s).round() as u32),
                        "右键或选中后 Delete 删除",
                        TextStyle::UiCaption,
                        TextAlign::Left,
                        pt.text_hint,
                    );
                    y += (20.0 * s).round() as i32;
                    let reset_rc = PhysicalRect::new(
                        px,
                        y,
                        pw.max(1) as u32,
                        ((28.0 * s).round() as i32).max(20) as u32,
                    );
                    draw_modern_button(
                        &mut surface,
                        reset_rc,
                        "重置为等分",
                        ButtonStyle {
                            variant: ButtonVariant::Secondary,
                            hovered: state.hovered_control == Some(SplitControl::ResetPrecise),
                            disabled: false,
                        },
                        pt,
                        &mut texts,
                    );
                    hits.push(SplitHit {
                        control: SplitControl::ResetPrecise,
                        rect: reset_rc,
                    });
                    y += reset_rc.height as i32;
                }
            },
        }
        y += sec_gap;

        // 重叠
        push_text(
            &mut texts,
            PhysicalRect::new(px, y, pw as u32, label_h as u32),
            "重叠（像素）",
            TextStyle::UiCaption,
            TextAlign::Left,
            pt.text_muted,
        );
        y += label_h + label_gap;
        let overlap_enabled = state.axis != SplitAxis::Grid;
        let overlap_max = max_overlap(&state.frame);
        let overlap_rects = stepper_rects(px, y, pw, row_h, s);
        let overlap_text = if overlap_enabled {
            format!("{} px", state.overlap)
        } else {
            "—".to_string()
        };
        draw_stepper(
            &mut surface,
            overlap_rects,
            &overlap_text,
            SplitControl::OverlapMinus,
            SplitControl::OverlapPlus,
            overlap_enabled && state.overlap > 0,
            overlap_enabled && state.overlap < overlap_max,
            state.hovered_control,
            pt,
            &mut texts,
            &mut hits,
        );
        y += row_h;
        if !overlap_enabled {
            push_text(
                &mut texts,
                PhysicalRect::new(
                    px,
                    y + (2.0 * s).round() as i32,
                    pw as u32,
                    (16.0 * s).round() as u32,
                ),
                "网格模式不使用重叠",
                TextStyle::UiCaption,
                TextAlign::Left,
                pt.text_hint,
            );
            y += (18.0 * s).round() as i32;
        }
        y += sec_gap;

        // 导出摘要
        if y + (44.0 * s).round() as i32 <= panel_rect.bottom() {
            push_text(
                &mut texts,
                PhysicalRect::new(px, y, pw as u32, (22.0 * s).round() as u32),
                format!("将导出 {export_count} 张 PNG"),
                TextStyle::UiSemibold,
                TextAlign::Left,
                pt.text_primary,
            );
            y += (26.0 * s).round() as i32;
            push_text(
                &mut texts,
                PhysicalRect::new(px, y, pw as u32, (18.0 * s).round() as u32),
                format!("输出子目录：{}_分割", state.stem),
                TextStyle::UiCaption,
                TextAlign::LeftEllipsis,
                pt.text_hint,
            );
        }

        // 底栏按钮
        let button_h = pt.btn_h;
        let button_y = footer_y + (footer_h - button_h) / 2;
        let close_w = (88.0 * s).round() as i32;
        let export_w = (126.0 * s).round() as i32;
        let button_gap = (10.0 * s).round() as i32;
        let close_rc = PhysicalRect::new(
            width - pad - close_w,
            button_y,
            close_w.max(1) as u32,
            button_h.max(1) as u32,
        );
        let export_rc = PhysicalRect::new(
            close_rc.x - button_gap - export_w,
            button_y,
            export_w.max(1) as u32,
            button_h.max(1) as u32,
        );
        push_text(
            &mut texts,
            PhysicalRect::new(
                pad,
                footer_y,
                (export_rc.x - pad - (12.0 * s).round() as i32).max(60) as u32,
                footer_h as u32,
            ),
            format!("输出目录：{}_分割（重名自动追加序号）", state.stem),
            TextStyle::UiCaption,
            TextAlign::LeftEllipsis,
            TEXT_HINT,
        );
        draw_modern_button(
            &mut surface,
            export_rc,
            "导出分割",
            ButtonStyle {
                variant: ButtonVariant::Primary,
                hovered: state.hovered_control == Some(SplitControl::Export),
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
                variant: ButtonVariant::Secondary,
                hovered: state.hovered_control == Some(SplitControl::Close),
                disabled: false,
            },
            pt,
            &mut texts,
        );
        hits.push(SplitHit {
            control: SplitControl::Export,
            rect: export_rc,
        });
        hits.push(SplitHit {
            control: SplitControl::Close,
            rect: close_rc,
        });
    }

    // 将离屏预览缓冲贴入预览区域（避免每帧重采样大图）
    if let Some(preview) = state.preview.as_ref() {
        blit_preview(
            &mut state.bgra,
            (width as usize, height as usize),
            preview,
            image_rect.x,
            image_rect.y,
        );
    }

    // 叠加图像边框与分割线
    let overlay = CutOverlay {
        axis: state.axis,
        mode: state.mode,
        parts: state.parts,
        rows: state.rows,
        cols: state.cols,
        precise_cuts: &state.precise_cuts,
        hovered_cut: state.hovered_cut,
        dragging_cut: state.dragging_cut,
        selected_cut: state.selected_cut,
        frame_width: state.frame.width(),
        frame_height: state.frame.height(),
        scale: state.scale,
    };
    {
        let mut surface = Surface::new(width as usize, height as usize, &mut state.bgra);
        if image_rect.width > 0 && image_rect.height > 0 {
            surface.stroke_rect(
                image_rect.x - 1,
                image_rect.y - 1,
                image_rect.width as i32 + 2,
                image_rect.height as i32 + 2,
                1,
                TOOLBAR_BORDER,
            );
            draw_cut_overlay(&mut surface, &overlay, image_rect);
        }
    }

    state.hits = hits;
    blit_surface_with_texts(hdc, width, height, &state.bgra, &state.fonts, &texts);
}

// ---------- 命中与事件 ----------

fn hit_split_control(hits: &[SplitHit], pt: PhysicalPoint) -> Option<SplitControl> {
    hits.iter()
        .rev()
        .find(|hit| hit.rect.contains(pt))
        .map(|hit| hit.control)
}

fn apply_drag_cut(state: &mut SplitWinState, pointer: PhysicalPoint, idx: usize) {
    let Some(direction) = direction_for_axis(state.axis) else {
        return;
    };
    let total = axis_total(&state.frame, direction);
    if total < 2 || idx >= state.precise_cuts.len() {
        return;
    }
    let px = pointer_to_axis_px(state.image_rect, pointer, total, direction);
    let target = px.clamp(1, total - 1);
    let next = move_split_cut(&state.precise_cuts, idx, px, total);
    state.precise_cuts = next;
    state.precise_touched = true;
    if let Ok(pos) = state.precise_cuts.binary_search(&target) {
        state.dragging_cut = Some(pos);
        state.selected_cut = Some(pos);
    }
}

fn toggle_axis(state: &mut SplitWinState, axis: SplitAxis) {
    if state.axis == axis {
        return;
    }
    state.axis = axis;
    state.hovered_cut = None;
    state.dragging_cut = None;
    state.selected_cut = None;
    state.precise_touched = false;
    let total = line_axis_total(&state.frame, state.axis);
    state.precise_cuts = equal_split_cuts(total, state.parts);
}

fn select_mode(state: &mut SplitWinState, mode: SplitMode) {
    if state.mode == mode {
        return;
    }
    state.mode = mode;
    if mode == SplitMode::Precise {
        let total = line_axis_total(&state.frame, state.axis);
        state.precise_cuts = if state.precise_touched {
            normalize_split_cuts(total, &state.precise_cuts)
        } else {
            equal_split_cuts(total, state.parts)
        };
    }
    state.hovered_cut = None;
    state.dragging_cut = None;
    state.selected_cut = None;
}

unsafe extern "system" fn split_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            let scale = SPLIT_WIN
                .with(|slot| slot.borrow().as_ref().map(|st| st.scale))
                .unwrap_or(1.0);
            mmi.ptMinTrackSize.x = (820.0 * scale).round() as i32;
            mmi.ptMinTrackSize.y = (560.0 * scale).round() as i32;
            LRESULT(0)
        }
        WM_SIZE => {
            let new_w = (lparam.0 & 0xFFFF) as i16 as i32;
            let new_h = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            SPLIT_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if new_w > 0 && new_h > 0 {
                        st.width = new_w;
                        st.height = new_h;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            SPLIT_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    render_split(st, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            let mut need_paint = false;
            SPLIT_WIN.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return;
                };
                if !st.tracking {
                    track_mouse_leave(hwnd);
                    st.tracking = true;
                }
                if let Some(idx) = st.dragging_cut {
                    apply_drag_cut(st, pt, idx);
                    need_paint = true;
                    return;
                }
                let next_control = hit_split_control(&st.hits, pt);
                let next_cut = if st.axis != SplitAxis::Grid
                    && st.mode == SplitMode::Precise
                    && st.image_rect.contains(pt)
                {
                    direction_for_axis(st.axis).and_then(|direction| {
                        let total = axis_total(&st.frame, direction);
                        let px = pointer_to_axis_px(st.image_rect, pt, total, direction);
                        let tolerance =
                            cut_hit_tolerance(st.image_rect, total, direction, st.scale);
                        hit_split_cut(&st.precise_cuts, px, tolerance)
                    })
                } else {
                    None
                };
                if next_control != st.hovered_control || next_cut != st.hovered_cut {
                    st.hovered_control = next_control;
                    st.hovered_cut = next_cut;
                    need_paint = true;
                }
            });
            if need_paint {
                unsafe {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let mut changed = false;
            SPLIT_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    st.tracking = false;
                    if st.hovered_control.take().is_some() {
                        changed = true;
                    }
                    if st.hovered_cut.take().is_some() {
                        changed = true;
                    }
                }
            });
            if changed {
                unsafe {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_test = (lparam.0 & 0xFFFF) as u32;
            if wparam.0 == hwnd.0 as usize && hit_test == HTCLIENT {
                let kind = SPLIT_WIN.with(|slot| {
                    slot.borrow().as_ref().map(|st| {
                        if st.dragging_cut.is_some() || st.hovered_cut.is_some() {
                            CursorKind::Move
                        } else if st.hovered_control.is_some() {
                            CursorKind::Hand
                        } else {
                            CursorKind::Arrow
                        }
                    })
                });
                if let Some(kind) = kind {
                    if apply_cursor(kind) {
                        return LRESULT(1);
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let pt = mouse_point(lparam);
            let mut should_close = false;
            let mut start_capture = false;
            let mut export_result: Option<Result<(usize, PathBuf), String>> = None;
            SPLIT_WIN.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return;
                };
                if let Some(control) = hit_split_control(&st.hits, pt) {
                    match control {
                        SplitControl::Axis(axis) => toggle_axis(st, axis),
                        SplitControl::Mode(mode) => select_mode(st, mode),
                        SplitControl::PartsMinus => {
                            st.parts = st.parts.saturating_sub(1).max(MIN_PARTS);
                        }
                        SplitControl::PartsPlus => {
                            st.parts = (st.parts + 1).min(MAX_PARTS);
                        }
                        SplitControl::RowsMinus => {
                            st.rows = st.rows.saturating_sub(1).max(MIN_GRID);
                        }
                        SplitControl::RowsPlus => {
                            st.rows = (st.rows + 1).min(MAX_GRID);
                        }
                        SplitControl::ColsMinus => {
                            st.cols = st.cols.saturating_sub(1).max(MIN_GRID);
                        }
                        SplitControl::ColsPlus => {
                            st.cols = (st.cols + 1).min(MAX_GRID);
                        }
                        SplitControl::OverlapMinus => {
                            st.overlap = st.overlap.saturating_sub(OVERLAP_STEP);
                        }
                        SplitControl::OverlapPlus => {
                            let max = max_overlap(&st.frame);
                            st.overlap = st.overlap.saturating_add(OVERLAP_STEP).min(max);
                        }
                        SplitControl::ResetPrecise => {
                            let total = line_axis_total(&st.frame, st.axis);
                            st.precise_cuts = equal_split_cuts(total, st.parts);
                            st.precise_touched = false;
                            st.hovered_cut = None;
                            st.dragging_cut = None;
                            st.selected_cut = None;
                        }
                        SplitControl::Export => {
                            export_result = Some(export_from_state(st));
                        }
                        SplitControl::Close => {
                            should_close = true;
                        }
                    }
                    if !should_close && export_result.is_none() {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                } else if st.image_rect.contains(pt)
                    && st.axis != SplitAxis::Grid
                    && st.mode == SplitMode::Precise
                {
                    if let Some(direction) = direction_for_axis(st.axis) {
                        let total = axis_total(&st.frame, direction);
                        if total >= 2 {
                            let px = pointer_to_axis_px(st.image_rect, pt, total, direction);
                            let tolerance =
                                cut_hit_tolerance(st.image_rect, total, direction, st.scale);
                            if let Some(idx) = hit_split_cut(&st.precise_cuts, px, tolerance) {
                                st.selected_cut = Some(idx);
                                st.dragging_cut = Some(idx);
                                start_capture = true;
                            } else {
                                let next = add_split_cut(&st.precise_cuts, px, total);
                                if next != st.precise_cuts {
                                    st.precise_cuts = next;
                                    st.precise_touched = true;
                                    if let Ok(idx) = st.precise_cuts.binary_search(&px) {
                                        st.selected_cut = Some(idx);
                                        st.dragging_cut = Some(idx);
                                        start_capture = true;
                                    }
                                }
                            }
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
            });
            if start_capture {
                unsafe {
                    SetCapture(hwnd);
                }
            }
            if let Some(result) = export_result {
                match result {
                    Ok((count, dir)) => crate::toast::show_toast(
                        "已导出分割".into(),
                        format!("{count} 张 → {}", dir.display()),
                        Some(dir),
                    ),
                    Err(message) => crate::toast::show_message_for_window(
                        hwnd,
                        message,
                        crate::toast::ToastTone::Error,
                    ),
                }
            }
            if should_close {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut was_dragging = false;
            SPLIT_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if st.dragging_cut.take().is_some() {
                        was_dragging = true;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            if was_dragging {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            SPLIT_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if st.dragging_cut.take().is_some() {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            let pt = mouse_point(lparam);
            SPLIT_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if st.axis == SplitAxis::Grid
                        || st.mode != SplitMode::Precise
                        || !st.image_rect.contains(pt)
                    {
                        return;
                    }
                    let Some(direction) = direction_for_axis(st.axis) else {
                        return;
                    };
                    let total = axis_total(&st.frame, direction);
                    if total < 2 {
                        return;
                    }
                    let px = pointer_to_axis_px(st.image_rect, pt, total, direction);
                    let tolerance = (cut_hit_tolerance(st.image_rect, total, direction, st.scale)
                        .saturating_mul(3)
                        / 2)
                    .max(1);
                    if let Some(idx) = hit_split_cut(&st.precise_cuts, px, tolerance) {
                        st.precise_cuts = remove_split_cut(&st.precise_cuts, idx);
                        st.precise_touched = true;
                        st.selected_cut = None;
                        st.hovered_cut = None;
                        st.dragging_cut = None;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let mut should_close = false;
            SPLIT_WIN.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return;
                };
                if vk == VK_ESCAPE.0 {
                    should_close = true;
                } else if vk == VK_DELETE.0
                    && st.axis != SplitAxis::Grid
                    && st.mode == SplitMode::Precise
                {
                    if let Some(idx) = st.selected_cut.take() {
                        st.precise_cuts = remove_split_cut(&st.precise_cuts, idx);
                        st.precise_touched = true;
                        st.hovered_cut = None;
                        st.dragging_cut = None;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            if should_close {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            SPLIT_WIN.with(|slot| {
                slot.borrow_mut().take();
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
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn pattern_frame(width: u32, height: u32) -> CapturedFrame {
        let mut bgra = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                bgra.extend_from_slice(&[
                    (x * 3 + y * 5 + 1) as u8,
                    (x * 7 + y * 11 + 2) as u8,
                    (x * 13 + y * 17 + 3) as u8,
                    0xFF,
                ]);
            }
        }
        CapturedFrame::new(PhysicalRect::new(0, 0, width, height), bgra).unwrap()
    }

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn unique_temp_dir(tag: &str) -> TempDirGuard {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join(".temp");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = root.join(format!(
            "split_ui_{tag}_{}_{}_{}",
            std::process::id(),
            nanos,
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        TempDirGuard(dir)
    }

    #[test]
    fn parse_precise_cuts_supports_pixels_percent_and_ignores_invalid() {
        assert_eq!(parse_precise_cuts(100, "300, 50%"), vec![50]);
        assert_eq!(parse_precise_cuts(100, "20 50%, 80"), vec![20, 50, 80]);
        assert_eq!(parse_precise_cuts(200, "50%, 25%, 150"), vec![50, 100, 150]);
        assert_eq!(parse_precise_cuts(5, "30%, 70%"), vec![2, 4]);
        assert_eq!(
            parse_precise_cuts(100, "0, 100, 150, -5, abc, , 100%, 0%, -10%, 50%"),
            vec![50]
        );
        assert_eq!(parse_precise_cuts(100, "25%，75% 25"), vec![25, 75]);
        assert_eq!(parse_precise_cuts(100, "50.5%, 33"), vec![33, 51]);
        assert_eq!(parse_precise_cuts(1, "0, 1, 50%"), Vec::<u32>::new());
        assert_eq!(parse_precise_cuts(0, "50"), Vec::<u32>::new());
        assert_eq!(parse_precise_cuts(100, "   "), Vec::<u32>::new());
    }

    #[test]
    fn pick_split_output_dir_appends_numeric_suffix() {
        let base = Path::new("out");
        let first = base.join("图_分割");
        let second = base.join("图_分割_2");
        let third = base.join("图_分割_3");
        let mut existing = HashSet::new();
        assert_eq!(
            pick_split_output_dir(base, "图", |path| existing.contains(path)),
            first
        );
        existing.insert(first.clone());
        assert_eq!(
            pick_split_output_dir(base, "图", |path| existing.contains(path)),
            second
        );
        existing.insert(second.clone());
        assert_eq!(
            pick_split_output_dir(base, "图", |path| existing.contains(path)),
            third
        );
    }

    #[test]
    fn split_output_names_use_at_least_two_digits() {
        assert_eq!(
            split_output_names("长图", 3),
            vec!["长图_01.png", "长图_02.png", "长图_03.png"]
        );
        assert_eq!(split_output_names("shot", 0), Vec::<String>::new());
        let names = split_output_names("shot", 100);
        assert_eq!(names.len(), 100);
        assert_eq!(names[0], "shot_01.png");
        assert_eq!(names[9], "shot_10.png");
        assert_eq!(names[98], "shot_99.png");
        assert_eq!(names[99], "shot_100.png");
    }

    #[test]
    fn split_stem_prefers_source_file_name_and_sanitizes() {
        assert_eq!(
            resolve_split_stem(
                Some(Path::new(r"C:\pics\订单详情.png")),
                "PureShot_2026.png"
            ),
            "订单详情"
        );
        assert_eq!(
            resolve_split_stem(Some(Path::new(r"C:\pics\a<b>c.png")), "auto.png"),
            "a_b_c"
        );
        assert_eq!(
            resolve_split_stem(Some(Path::new(r"C:\pics\CON.png")), "auto.png"),
            "_CON"
        );
        assert_eq!(
            resolve_split_stem(None, "PureShot_2026-12-28_15-20-19.png"),
            "PureShot_2026-12-28_15-20-19"
        );
        assert_eq!(
            resolve_split_stem(None, "PureShot_2026-12-28_15-20-19.jpg"),
            "PureShot_2026-12-28_15-20-19"
        );
        assert_eq!(resolve_split_stem(Some(Path::new("")), "名.png"), "名");
        assert_eq!(resolve_split_stem(Some(Path::new("..")), "名.png"), "名");
    }

    #[test]
    fn hit_add_move_remove_split_cuts() {
        assert_eq!(hit_split_cut(&[10, 50, 90], 12, 3), Some(0));
        assert_eq!(hit_split_cut(&[10, 50, 90], 13, 3), Some(0));
        assert_eq!(hit_split_cut(&[10, 50, 90], 14, 3), None);
        assert_eq!(hit_split_cut(&[10, 50, 90], 48, 3), Some(1));
        assert_eq!(hit_split_cut(&[10, 50, 90], 30, 19), None);
        assert_eq!(hit_split_cut(&[10, 50, 90], 30, 20), Some(0));
        assert_eq!(hit_split_cut(&[10, 50, 90], 50, 0), Some(1));
        assert_eq!(hit_split_cut(&[], 50, 10), None);
        assert_eq!(hit_split_cut(&[10, 50, 90], 100, 5), None);

        assert_eq!(add_split_cut(&[20, 60], 40, 100), vec![20, 40, 60]);
        assert_eq!(add_split_cut(&[20, 60], 0, 100), vec![20, 60]);
        assert_eq!(add_split_cut(&[20, 60], 100, 100), vec![20, 60]);
        assert_eq!(add_split_cut(&[20, 60], 60, 100), vec![20, 60]);
        assert_eq!(add_split_cut(&[], 1, 2), vec![1]);
        assert_eq!(add_split_cut(&[50], 10, 1), Vec::<u32>::new());

        assert_eq!(move_split_cut(&[20, 60], 0, 70, 100), vec![60, 70]);
        assert_eq!(move_split_cut(&[20, 60], 0, 0, 100), vec![1, 60]);
        assert_eq!(move_split_cut(&[20, 60], 1, 200, 100), vec![20, 99]);
        assert_eq!(move_split_cut(&[20, 60], 1, 20, 100), vec![20]);
        assert_eq!(move_split_cut(&[20, 60], 5, 30, 100), vec![20, 60]);
        assert_eq!(move_split_cut(&[20, 60], 0, 30, 1), Vec::<u32>::new());

        assert_eq!(remove_split_cut(&[20, 40, 60], 1), vec![20, 60]);
        assert_eq!(remove_split_cut(&[20, 40, 60], 3), vec![20, 40, 60]);
        assert_eq!(remove_split_cut(&[], 0), Vec::<u32>::new());
    }

    #[test]
    fn current_cuts_and_counts_match_core_split_outputs() {
        let frame = pattern_frame(4, 10);
        let total = frame.height();
        assert_eq!(
            current_cuts(SplitAxis::Vertical, SplitMode::Equal, total, 3, &[9, 1]),
            equal_split_cuts(total, 3)
        );
        assert_eq!(
            current_cuts(
                SplitAxis::Vertical,
                SplitMode::Precise,
                total,
                3,
                &[7, 3, 3, 0, 10]
            ),
            vec![3, 7]
        );
        assert_eq!(
            current_cuts(
                SplitAxis::Horizontal,
                SplitMode::Equal,
                frame.width(),
                2,
                &[]
            ),
            equal_split_cuts(frame.width(), 2)
        );
        assert_eq!(
            current_cuts(SplitAxis::Grid, SplitMode::Equal, total, 3, &[2]),
            Vec::<u32>::new()
        );

        let cuts = current_cuts(SplitAxis::Vertical, SplitMode::Equal, total, 3, &[]);
        let parts = split_frame_with_overlap(&frame, SplitDirection::Vertical, &cuts, 0);
        assert_eq!(parts.len(), cuts.len() + 1);
        assert_eq!(parts.len(), 3);
        let mut rebuilt = Vec::new();
        for part in &parts {
            rebuilt.extend_from_slice(&part.bgra);
        }
        assert_eq!(rebuilt, frame.bgra);

        // cuts [3, 6]，重叠 2px：第三片从 6-2=4 开始，到末尾共 6px。
        let expected_vertical = [(0u32, 3u32), (1, 5), (4, 6)];
        let overlapped = split_frame_with_overlap(&frame, SplitDirection::Vertical, &cuts, 2);
        assert_eq!(overlapped.len(), expected_vertical.len());
        for (fragment, &(start, len)) in overlapped.iter().zip(&expected_vertical) {
            assert_eq!(fragment.bounds, PhysicalRect::new(0, start as i32, 4, len));
            assert_eq!(fragment.row_bytes(0), frame.row_bytes(start));
        }

        let horizontal_cuts = current_cuts(
            SplitAxis::Horizontal,
            SplitMode::Precise,
            frame.width(),
            2,
            &[1, 3],
        );
        let horizontal_parts =
            split_frame_with_overlap(&frame, SplitDirection::Horizontal, &horizontal_cuts, 1);
        assert_eq!(horizontal_parts.len(), 3);
        let expected_horizontal = [(0u32, 1u32), (1, 2), (2, 2)];
        for (fragment, &(start, len)) in horizontal_parts.iter().zip(&expected_horizontal) {
            assert_eq!(fragment.bounds, PhysicalRect::new(start as i32, 0, len, 10));
        }

        let (row_cuts, col_cuts) = grid_cuts(&frame, 2, 2);
        assert_eq!(row_cuts, equal_split_cuts(10, 2));
        assert_eq!(col_cuts, equal_split_cuts(4, 2));
        let cells = split_grid_equal(&frame, 2, 2);
        assert_eq!(cells.len(), (row_cuts.len() + 1) * (col_cuts.len() + 1));
        assert_eq!(cells.len(), 4);
        assert_eq!(cells[1].bounds, PhysicalRect::new(2, 0, 2, 5));
        assert_eq!(cells[2].bounds, PhysicalRect::new(0, 5, 2, 5));
    }

    #[test]
    fn fragment_count_matches_core_split_outputs() {
        let frame = pattern_frame(4, 10);
        let equal_v =
            fragment_count_values(&frame, SplitAxis::Vertical, SplitMode::Equal, 3, 2, 2, &[]);
        assert_eq!(equal_v, 3);
        assert_eq!(
            equal_v,
            split_frame_with_overlap(
                &frame,
                SplitDirection::Vertical,
                &equal_split_cuts(10, 3),
                0
            )
            .len()
        );

        let precise_h = fragment_count_values(
            &frame,
            SplitAxis::Horizontal,
            SplitMode::Precise,
            2,
            2,
            2,
            &[1, 3],
        );
        assert_eq!(precise_h, 3);
        assert_eq!(
            precise_h,
            split_frame_with_overlap(&frame, SplitDirection::Horizontal, &[1, 3], 0).len()
        );

        let grid = fragment_count_values(&frame, SplitAxis::Grid, SplitMode::Equal, 2, 3, 2, &[]);
        assert_eq!(grid, 6);
        assert_eq!(grid, split_grid_equal(&frame, 3, 2).len());

        let degenerate = fragment_count_values(
            &frame,
            SplitAxis::Vertical,
            SplitMode::Precise,
            2,
            2,
            2,
            &[0, 10, 99],
        );
        assert_eq!(degenerate, 1);
        assert_eq!(
            degenerate,
            split_frame_with_overlap(&frame, SplitDirection::Vertical, &[0, 10, 99], 0).len()
        );
    }

    #[test]
    fn preview_scales_nearest_neighbor_to_fit_and_maps_pixels() {
        let frame = pattern_frame(8, 20);
        let preview = build_preview(&frame, 4, 10);
        assert_eq!((preview.w, preview.h), (4, 10));
        for y in 0..10usize {
            for x in 0..4usize {
                let sx = x * 8 / 4;
                let sy = y * 20 / 10;
                let src = (sy * 8 + sx) * 4;
                let dst = (y * 4 + x) * 4;
                assert_eq!(&preview.bgra[dst..dst + 4], &frame.bgra[src..src + 4]);
            }
        }

        let small = pattern_frame(3, 2);
        let upscaled = build_preview(&small, 100, 100);
        assert_eq!((upscaled.w, upscaled.h), (100, 67));
        for y in 0..upscaled.h {
            for x in 0..upscaled.w {
                let sx = (x * 3 / upscaled.w).min(2);
                let sy = (y * 2 / upscaled.h).min(1);
                let src = (sy * 3 + sx) * 4;
                let dst = (y * upscaled.w + x) * 4;
                assert_eq!(&upscaled.bgra[dst..dst + 4], &small.bgra[src..src + 4]);
            }
        }

        let tall = pattern_frame(2, 50);
        let fit = build_preview(&tall, 560, 360);
        assert!(fit.w <= 560 && fit.h <= 360);
        assert_eq!((fit.w, fit.h), (14, 360));
    }

    #[test]
    fn pointer_and_display_axis_mapping_roundtrip() {
        let rect = PhysicalRect::new(10, 20, 100, 200);
        assert_eq!(
            pointer_to_axis_px(
                rect,
                PhysicalPoint::new(50, 20),
                400,
                SplitDirection::Vertical
            ),
            0
        );
        assert_eq!(
            pointer_to_axis_px(
                rect,
                PhysicalPoint::new(50, 120),
                400,
                SplitDirection::Vertical
            ),
            200
        );
        assert_eq!(
            pointer_to_axis_px(
                rect,
                PhysicalPoint::new(50, 220),
                400,
                SplitDirection::Vertical
            ),
            400
        );
        let line_y = axis_px_to_display(rect, 100, 400, SplitDirection::Vertical);
        assert!((line_y - 70.0).abs() < 0.001);

        assert_eq!(
            pointer_to_axis_px(
                rect,
                PhysicalPoint::new(35, 80),
                100,
                SplitDirection::Horizontal
            ),
            25
        );
        let line_x = axis_px_to_display(rect, 50, 100, SplitDirection::Horizontal);
        assert!((line_x - 60.0).abs() < 0.001);

        let display_y = axis_px_to_display(rect, 133, 400, SplitDirection::Vertical) as i32;
        let roundtrip = pointer_to_axis_px(
            rect,
            PhysicalPoint::new(0, display_y),
            400,
            SplitDirection::Vertical,
        );
        assert!(roundtrip.abs_diff(133) <= 2);
    }

    #[test]
    fn export_writes_numbered_pngs_and_avoids_existing_directory() {
        let temp = unique_temp_dir("export");
        let frame = pattern_frame(4, 10);
        let cuts = [3u32, 7];
        let fragments = split_frame_with_overlap(&frame, SplitDirection::Vertical, &cuts, 0);
        assert_eq!(fragments.len(), 3);

        let (written, dir) = export_split_fragments(&fragments, &temp.0, "长图").expect("export");
        assert_eq!(written, 3);
        assert_eq!(dir, temp.0.join("长图_分割"));

        let names = split_output_names("长图", 3);
        for (fragment, name) in fragments.iter().zip(names.iter()) {
            let bytes = fs::read(dir.join(name)).expect("read exported png");
            let decoded = CapturedFrame::decode_png(PhysicalPoint::new(0, 0), &bytes)
                .expect("decode exported png");
            assert_eq!(
                (decoded.width(), decoded.height()),
                (fragment.width(), fragment.height())
            );
            assert_eq!(decoded.bgra, fragment.bgra);
            let offset_y = (fragment.bounds.y - frame.bounds.y) as u32;
            for row in 0..fragment.height() {
                assert_eq!(decoded.row_bytes(row), frame.row_bytes(offset_y + row));
            }
        }

        let (_, second_dir) =
            export_split_fragments(&fragments, &temp.0, "长图").expect("second export");
        assert_eq!(second_dir, temp.0.join("长图_分割_2"));
        assert!(second_dir.join("长图_01.png").exists());
    }
}
