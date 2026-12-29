//! 录屏完成后的结果窗口。
//!
//! 形态对齐飞书的录屏预览窗：独立的可缩放 / 可最大化窗口，标题「编辑录屏」，
//! 画面区展示预览帧，底部固定操作条 —— 播放 / 暂停、入点 / 出点、保存剪辑、
//! 打开文件夹、复制到剪贴板（右侧主按钮）。最大化后底部操作条仍在。
//!
//! 预览通过 `PlaybackSession`（Media Foundation + WASAPI）在后台线程解码，
//! UI 线程只按定时器取帧并用 `StretchDIBits` 呈现；GIF 或无法解码的文件回落到首帧缩略图，
//! 与预览相关的控件禁用并在状态栏说明原因。

use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pureshot_core::{PhysicalPoint, PhysicalRect, Rgba};
use pureshot_recorder::{export_trim, PlaybackSession, TrimRequest};
use windows::core::w;
use windows::Win32::Foundation::{
    COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, RestoreDC, SaveDC, SelectObject, SetBrushOrgEx, SetStretchBltMode,
    SetViewportOrgEx, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HALFTONE, HBITMAP, HDC, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_ESCAPE, VK_I, VK_LEFT, VK_O, VK_RIGHT, VK_SPACE,
};
use windows::Win32::UI::Shell::DROPFILES;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, KillTimer, PostMessageW,
    RegisterClassW, SetForegroundWindow, SetTimer, ShowWindow, SystemParametersInfoW, CS_HREDRAW,
    CS_VREDRAW, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SW_SHOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WINDOW_EX_STYLE, WM_APP, WM_CAPTURECHANGED, WM_CLOSE,
    WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
    WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
};

use crate::floating_ui::{
    apply_cursor, apply_window_app_icon, blit_surface_with_texts, mouse_point, track_mouse_leave,
    window_scale_factor, CursorKind, WM_MOUSELEAVE,
};
use crate::render::Surface;
use crate::text::{FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    ACCENT, ACCENT_HOVER, ACCENT_SOFT, DANGER, TEXT_MUTED, TOOLBAR_BG, TOOLBAR_BORDER,
    TOOLBAR_HOVER, TOOLBAR_ICON_DISABLED, WHITE,
};
use crate::toast::{show_message_for_window, ToastTone};

const CARD_CLASS: windows::core::PCWSTR = w!("PureShot.RecordResultWindow");
static REGISTER_CARD: Once = Once::new();

/// 窗口初始逻辑尺寸、底部操作条与时间轴高度（按 DPI 缩放）。
const CARD_W: f32 = 960.0;
const CARD_H: f32 = 620.0;
const BAR_H: f32 = 64.0;
/// 时间轴总高：上半部分是轨道与时间文字，下半部分是次级剪辑按钮行
/// （恢复全长 / 设为入点 / 设为出点），避免与底部主操作条按钮处在同一视觉层级。
const TIMELINE_H: f32 = 70.0;
/// 时间轴上半部分（轨道行）高度。
const TIMELINE_TRACK_H: f32 = 38.0;
/// 键盘左右键的跳转步长。
const KEY_SEEK_STEP_MS: i64 = 5000;
/// 画面区背景。
const STAGE_BG: Rgba = Rgba::new(0x14, 0x16, 0x1A, 0xFF);

const TIMER_PLAYBACK: usize = 0x5201;
const PLAYBACK_TIMER_MS: u32 = 16;
/// 窗口缩放后延迟重开预览：拖动边框会连续触发 WM_SIZE，等尺寸稳定再决定。
const TIMER_PREVIEW_RESIZE: usize = 0x5202;
const PREVIEW_RESIZE_DELAY_MS: u32 = 350;
/// 预览解码宽度：按画面区宽度 1.5× 超采样，再在呈现层做面积平均缩小。
/// 下限保证小窗口时 MF 不预缩（MF 缩到窗口尺寸会糊），上限与后端一致（4K 1:1）。
const PREVIEW_MIN_WIDTH: u32 = 640;
const PREVIEW_MAX_WIDTH: u32 = 3840;
const WM_APP_PREVIEW_READY: u32 = WM_APP + 51;
const WM_APP_CLIP_PROGRESS: u32 = WM_APP + 52;
const WM_APP_CLIP_DONE: u32 = WM_APP + 53;

/// 剪辑区间下限 200ms（与 trim::export_trim 的校验保持一致）。
const MIN_CLIP_MS: u64 = 200;
/// 拖动进度条时限制 seek 频率，避免长 GOP 文件把 UI 拖慢。
const SCRUB_INTERVAL: Duration = Duration::from_millis(60);

/// 录屏结果窗口的数据来源。
pub struct RecordResult {
    pub path: PathBuf,
    pub duration_ms: u64,
    pub bytes: u64,
    pub frames: u32,
    pub dropped: u32,
    /// 首帧缩略图（BGRA，`width x height`），按窗口等比铺满画面区。
    pub thumbnail: Option<(u32, u32, Vec<u8>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardAction {
    Play,
    SetIn,
    SetOut,
    ResetRange,
    SaveClip,
    CancelExport,
    Reveal,
    Copy,
    /// 时间轴：只用于悬停光标，点击由拖动逻辑单独处理。
    Timeline,
}

type PreviewSlot = Arc<Mutex<Option<io::Result<PlaybackSession>>>>;

/// 后台导出任务的取消开关与最终结果。
struct ClipExport {
    cancel: Arc<AtomicBool>,
    outcome: Arc<Mutex<Option<Result<PathBuf, String>>>>,
    worker: Option<JoinHandle<()>>,
    progress: u32,
    resume_playback: bool,
}

impl ClipExport {
    fn cancel_and_join(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// 预览帧 DIB；尺寸变化时重建，避免每帧重新分配。
///
/// 直接写入 `CreateDIBSection` 的像素内存，再用 `StretchDIBits` 呈现：
/// 窗口缩放只影响贴图目标尺寸，不必按 stage 尺寸逐帧重采样。
struct FrameDib {
    bitmap: HBITMAP,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl FrameDib {
    fn create(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let bmi = top_down_bitmap_info(width, height);
        unsafe {
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            match CreateDIBSection(HDC::default(), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) if !bits.is_null() => Some(Self {
                    bitmap,
                    bits: bits.cast::<u8>(),
                    width,
                    height,
                }),
                Ok(bitmap) => {
                    let _ = DeleteObject(bitmap);
                    None
                }
                Err(_) => None,
            }
        }
    }

    fn copy_bgra(&mut self, bgra: &[u8]) {
        let len = self.width as usize * self.height as usize * 4;
        if bgra.len() < len || self.bits.is_null() {
            return;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), self.bits, len);
        }
    }
}

impl Drop for FrameDib {
    fn drop(&mut self) {
        unsafe {
            if !self.bitmap.0.is_null() {
                let _ = DeleteObject(self.bitmap);
            }
        }
    }
}

/// 画面区离屏缓冲：尺寸等于画面区物理尺寸，内容 = 背景色 + 按窗口缩放后的当前帧。
///
/// 窗口 DC 每帧只做一次 `StretchDIBits`。GDI 对窗口的绘制不是原子批处理，
/// 若先擦背景再贴图，DWM 可能合成到「背景已擦、图像未贴」的中间态，就是播放时闪屏的来源。
struct StageCache {
    seq: u64,
    width: u32,
    height: u32,
    bitmap: HBITMAP,
    bits: *mut u8,
}

impl StageCache {
    fn create(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let bmi = top_down_bitmap_info(width as i32, height as i32);
        unsafe {
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            match CreateDIBSection(HDC::default(), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) if !bits.is_null() => Some(Self {
                    seq: u64::MAX,
                    width,
                    height,
                    bitmap,
                    bits: bits.cast::<u8>(),
                }),
                Ok(bitmap) => {
                    let _ = DeleteObject(bitmap);
                    None
                }
                Err(_) => None,
            }
        }
    }
}

impl Drop for StageCache {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.bitmap);
        }
    }
}

struct CardState {
    hwnd: HWND,
    width: i32,
    height: i32,
    scale: f32,
    path: PathBuf,
    name: String,
    meta: String,
    thumbnail: Option<(u32, u32, Vec<u8>)>,
    fonts: FontSet,
    bar_bgra: Vec<u8>,
    timeline_bgra: Vec<u8>,
    hovered: Option<CardAction>,
    tracking: bool,
    is_mp4: bool,
    duration_ms: u64,
    position_ms: u64,
    last_timer_pos: u64,
    was_playing: bool,
    in_ms: u64,
    out_ms: u64,
    session: Option<PlaybackSession>,
    preview_slot: Option<PreviewSlot>,
    preview_pending: bool,
    /// 当前（或正在打开的）预览会话的解码宽度，用于判断窗口变大后是否需要重开。
    decode_width: u32,
    /// 重开预览时恢复的位置与播放状态。
    reopen_restore: Option<(u64, bool)>,
    frame_dib: Option<FrameDib>,
    /// 每写入一帧递增，用来判断重采样缓存是否过期。
    frame_seq: u64,
    stage_cache: Option<StageCache>,
    scrubbing: bool,
    scrub_resume: bool,
    last_scrub_seek: Option<Instant>,
    export: Option<ClipExport>,
    /// 持久状态说明（如「GIF 不支持预览与剪辑」）；一次性操作反馈走悬浮气泡。
    status: Option<String>,
}

impl CardState {
    fn new(hwnd: HWND, width: i32, height: i32, scale: f32, result: RecordResult) -> Self {
        let name = result
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| result.path.display().to_string());
        let mut meta = format!(
            "{} · {} · {} 帧",
            format_ms(result.duration_ms),
            format_bytes(result.bytes),
            result.frames
        );
        if result.dropped > 0 {
            meta.push_str(&format!(" · 丢 {} 帧", result.dropped));
        }
        let is_mp4 = path_is_mp4(&result.path);
        let duration_ms = result.duration_ms.max(1);
        Self {
            hwnd,
            width,
            height,
            scale,
            path: result.path,
            name,
            meta,
            thumbnail: result.thumbnail,
            fonts: FontSet::new(scale),
            bar_bgra: vec![0u8; width.max(1) as usize * scaled(BAR_H, scale).max(1) as usize * 4],
            timeline_bgra: vec![
                0u8;
                width.max(1) as usize
                    * scaled(TIMELINE_H, scale).max(1) as usize
                    * 4
            ],
            hovered: None,
            tracking: false,
            is_mp4,
            duration_ms,
            position_ms: 0,
            last_timer_pos: 0,
            was_playing: false,
            in_ms: 0,
            out_ms: duration_ms,
            session: None,
            preview_slot: None,
            preview_pending: is_mp4,
            decode_width: 0,
            reopen_restore: None,
            frame_dib: None,
            frame_seq: 0,
            stage_cache: None,
            scrubbing: false,
            scrub_resume: false,
            last_scrub_seek: None,
            export: None,
            status: if is_mp4 {
                None
            } else {
                Some("GIF 不支持预览与剪辑".into())
            },
        }
    }
}

impl Drop for CardState {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_PLAYBACK);
            let _ = KillTimer(self.hwnd, TIMER_PREVIEW_RESIZE);
            if self.scrubbing {
                let _ = ReleaseCapture();
            }
        }
        if let Some(mut export) = self.export.take() {
            export.cancel_and_join();
        }
        // 停止解码 / 音频线程；Drop 内部会 join。
        self.session.take();
        self.frame_dib.take();
    }
}

thread_local! {
    static ACTIVE_CARD: RefCell<Option<CardState>> = const { RefCell::new(None) };
}

fn scaled(v: f32, scale: f32) -> i32 {
    (v * scale).round() as i32
}

fn bar_top(st: &CardState) -> i32 {
    st.height - scaled(BAR_H, st.scale)
}

fn timeline_top(st: &CardState) -> i32 {
    bar_top(st) - scaled(TIMELINE_H, st.scale)
}

/// 画面区：客户区去掉底部条与时间轴。
fn stage_rect(st: &CardState) -> PhysicalRect {
    PhysicalRect::new(0, 0, st.width.max(1) as u32, timeline_top(st).max(1) as u32)
}

fn timeline_rect(st: &CardState) -> PhysicalRect {
    PhysicalRect::new(
        0,
        timeline_top(st),
        st.width.max(1) as u32,
        scaled(TIMELINE_H, st.scale).max(1) as u32,
    )
}

fn bar_client_rect(st: &CardState) -> PhysicalRect {
    PhysicalRect::new(
        0,
        bar_top(st),
        st.width.max(1) as u32,
        scaled(BAR_H, st.scale).max(1) as u32,
    )
}

/// 底部操作条局部坐标：播放圆钮。
fn play_rect(st: &CardState) -> PhysicalRect {
    let size = scaled(34.0, st.scale);
    PhysicalRect::new(
        scaled(16.0, st.scale),
        (scaled(BAR_H, st.scale) - size) / 2,
        size as u32,
        size as u32,
    )
}

fn copy_rect(st: &CardState) -> PhysicalRect {
    let w = scaled(132.0, st.scale);
    let h = scaled(34.0, st.scale);
    PhysicalRect::new(
        st.width - w - scaled(16.0, st.scale),
        (scaled(BAR_H, st.scale) - h) / 2,
        w as u32,
        h as u32,
    )
}

fn reveal_rect(st: &CardState) -> PhysicalRect {
    let copy = copy_rect(st);
    let w = scaled(100.0, st.scale);
    PhysicalRect::new(
        copy.x - w - scaled(8.0, st.scale),
        copy.y,
        w as u32,
        copy.height,
    )
}

fn save_rect(st: &CardState) -> PhysicalRect {
    let reveal = reveal_rect(st);
    let w = scaled(100.0, st.scale);
    PhysicalRect::new(
        reveal.x - w - scaled(8.0, st.scale),
        reveal.y,
        w as u32,
        reveal.height,
    )
}

/// 时间轴轨道（时间轴行局部坐标，位于上半部分垂直居中）。
fn track_local_rect(st: &CardState) -> PhysicalRect {
    let h = scaled(6.0, st.scale).max(2);
    let x = scaled(72.0, st.scale);
    let right = st.width - scaled(72.0, st.scale);
    let track_row_h = scaled(TIMELINE_TRACK_H, st.scale);
    PhysicalRect::new(
        x,
        (track_row_h - h) / 2,
        (right - x).max(1) as u32,
        h as u32,
    )
}

/// 时间轴的点击 / 拖动热区（客户区坐标，只比轨道略高，避免挡住画面）。
fn track_hit_rect(st: &CardState) -> PhysicalRect {
    let track = track_local_rect(st);
    let h = scaled(24.0, st.scale).max(track.height as i32);
    PhysicalRect::new(
        track.x,
        timeline_top(st) + (scaled(TIMELINE_TRACK_H, st.scale) - h) / 2,
        track.width,
        h as u32,
    )
}

/// 时间轴下方次级剪辑按钮组的外框（时间轴行局部坐标）：
/// 三个等宽段拼成一个分段控件，视觉上是一组工具而不是三个散落按钮。
fn timeline_action_group_rect(scale: f32) -> PhysicalRect {
    let seg_w = scaled(102.0, scale);
    let h = scaled(26.0, scale);
    let x = scaled(72.0, scale);
    let row_top = scaled(TIMELINE_TRACK_H, scale);
    let row_h = scaled(TIMELINE_H, scale) - row_top;
    PhysicalRect::new(x, row_top + (row_h - h) / 2, (seg_w * 3) as u32, h as u32)
}

/// 三个次级剪辑按钮段（局部坐标）：0=恢复全长、1=设为入点、2=设为出点。
fn timeline_action_rect_for(scale: f32, index: i32) -> PhysicalRect {
    let group = timeline_action_group_rect(scale);
    let seg_w = group.width / 3;
    PhysicalRect::new(group.x + index * seg_w as i32, group.y, seg_w, group.height)
}

/// 次级剪辑按钮段对应的小图标。
#[derive(Clone, Copy, PartialEq, Eq)]
enum RangeIcon {
    Expand,
    BracketLeft,
    BracketRight,
}

/// 绘制 12×12 逻辑像素的小图标（扫描线填充，随 DPI 线性放大）。
fn draw_range_icon(
    surface: &mut Surface<'_>,
    kind: RangeIcon,
    x: i32,
    y: i32,
    size: i32,
    color: Rgba,
) {
    if size <= 0 {
        return;
    }
    let t = (size as f32 / 9.0).round().max(1.0) as i32;
    let cy = y + size / 2;
    match kind {
        RangeIcon::Expand => {
            let head = (size / 3).max(2);
            surface.fill_rect(x + head, cy - t / 2, size - head * 2, t, color);
            // 两端实心三角：逐列画，尖端在外侧。
            for i in 0..head {
                let half = i + t / 2;
                surface.fill_rect(x + i, cy - half, 1, half * 2 + 1, color);
                surface.fill_rect(x + size - 1 - i, cy - half, 1, half * 2 + 1, color);
            }
        }
        RangeIcon::BracketLeft => {
            let arm = size / 2;
            surface.fill_rect(x + size / 4, y, t, size, color);
            surface.fill_rect(x + size / 4, y, arm, t, color);
            surface.fill_rect(x + size / 4, y + size - t, arm, t, color);
        }
        RangeIcon::BracketRight => {
            let arm = size / 2;
            let bar_x = x + size - size / 4 - t;
            surface.fill_rect(bar_x, y, t, size, color);
            surface.fill_rect(bar_x - arm + t, y, arm, t, color);
            surface.fill_rect(bar_x - arm + t, y + size - t, arm, t, color);
        }
    }
}

fn hit_test(st: &CardState, pt: PhysicalPoint) -> Option<CardAction> {
    // 时间轴区域：只命中次级剪辑按钮，其余交互（拖动定位）由 track_hit_rect 处理。
    if pt.y >= timeline_top(st) && pt.y < bar_top(st) {
        let local = PhysicalPoint::new(pt.x, pt.y - timeline_top(st));
        for (index, action) in [
            (0, CardAction::ResetRange),
            (1, CardAction::SetIn),
            (2, CardAction::SetOut),
        ] {
            if timeline_action_rect_for(st.scale, index).contains(local) {
                return Some(action);
            }
        }
        return None;
    }
    if pt.y < bar_top(st) {
        return None;
    }
    let local = PhysicalPoint::new(pt.x, pt.y - bar_top(st));
    if play_rect(st).contains(local) {
        return Some(CardAction::Play);
    }
    if copy_rect(st).contains(local) {
        return Some(CardAction::Copy);
    }
    if reveal_rect(st).contains(local) {
        return Some(CardAction::Reveal);
    }
    if save_rect(st).contains(local) {
        return Some(if st.export.is_some() {
            CardAction::CancelExport
        } else {
            CardAction::SaveClip
        });
    }
    None
}

fn action_enabled(st: &CardState, action: CardAction) -> bool {
    let exporting = st.export.is_some();
    match action {
        CardAction::Play => !exporting && !st.preview_pending,
        CardAction::SetIn | CardAction::SetOut | CardAction::ResetRange => {
            st.session.is_some() && !exporting
        }
        CardAction::SaveClip => {
            st.session.is_some()
                && !exporting
                && valid_clip_range(st.in_ms, st.out_ms, st.duration_ms)
        }
        CardAction::CancelExport => exporting,
        CardAction::Reveal => true,
        CardAction::Copy => !exporting,
        CardAction::Timeline => can_scrub(st),
    }
}

fn can_scrub(st: &CardState) -> bool {
    st.session.is_some() && st.export.is_none() && st.duration_ms > 0
}

/// 以当前播放位置设置入点 / 出点，或把区间恢复为全长。
fn apply_range_action(st: &mut CardState, action: CardAction) {
    match action {
        CardAction::SetIn => {
            let position = st.position_ms.min(st.duration_ms);
            st.in_ms = position;
            if st.in_ms >= st.out_ms {
                st.out_ms = st.duration_ms;
            }
        }
        CardAction::SetOut => {
            let position = st.position_ms.min(st.duration_ms);
            st.out_ms = position;
            if st.out_ms <= st.in_ms {
                st.in_ms = 0;
            }
        }
        CardAction::ResetRange => {
            st.in_ms = 0;
            st.out_ms = st.duration_ms;
        }
        _ => {}
    }
}

fn disabled_hint(st: &CardState, action: CardAction) -> Option<&'static str> {
    if st.export.is_some() {
        return Some("导出进行中，请先等待或取消导出");
    }
    if st.preview_pending {
        return Some("预览准备中，请稍候");
    }
    match action {
        CardAction::SaveClip | CardAction::SetIn | CardAction::SetOut | CardAction::ResetRange => {
            if !st.is_mp4 {
                Some("GIF 不支持剪辑，请选择 MP4 录制")
            } else if st.session.is_none() {
                Some("当前文件无法预览，暂不能剪辑")
            } else if !valid_clip_range(st.in_ms, st.out_ms, st.duration_ms) {
                Some("选中区间需不短于 200ms，且入点早于出点")
            } else {
                None
            }
        }
        CardAction::Copy => Some("导出进行中暂不能复制文件"),
        _ => None,
    }
}

fn path_is_mp4(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
}

fn format_ms(ms: u64) -> String {
    let total = ms / 1000;
    format!("{:02}:{:02}", total / 60, total % 60)
}

fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    }
}

/// 时间轴 x 坐标（物理像素）→ 毫秒；越界自动夹取。
fn timeline_ms_for_x(x: i32, track_x: i32, track_w: i32, duration_ms: u64) -> u64 {
    if track_w <= 0 || duration_ms == 0 {
        return 0;
    }
    let clamped = x.clamp(track_x, track_x + track_w);
    let offset = (clamped - track_x) as u64;
    ((offset * duration_ms + track_w as u64 / 2) / track_w as u64).min(duration_ms)
}

/// 毫秒 → 时间轴 x 坐标（物理像素）。
fn timeline_x_for_ms(ms: u64, track_x: i32, track_w: i32, duration_ms: u64) -> i32 {
    if track_w <= 0 || duration_ms == 0 {
        return track_x;
    }
    let ratio = ms.min(duration_ms) as f64 / duration_ms as f64;
    track_x + (ratio * track_w as f64).round() as i32
}

/// 入点必须早于出点，且区间不短于 200ms。
fn valid_clip_range(in_ms: u64, out_ms: u64, duration_ms: u64) -> bool {
    out_ms > in_ms
        && out_ms - in_ms >= MIN_CLIP_MS
        && in_ms < duration_ms
        && out_ms <= duration_ms.max(in_ms)
}

fn progress_percent(done_ms: u64, total_ms: u64) -> u32 {
    if total_ms == 0 {
        return 100;
    }
    ((done_ms.min(total_ms) * 100) / total_ms) as u32
}

/// 导出按钮的可用状态（纯函数，便于单测）。
fn clip_export_enabled(is_mp4: bool, preview_ok: bool, exporting: bool, range_valid: bool) -> bool {
    is_mp4 && preview_ok && !exporting && range_valid
}

fn clip_output_name(stem: &str, index: u32) -> String {
    if index <= 1 {
        format!("{stem}-剪辑.mp4")
    } else {
        format!("{stem}-剪辑-{index}.mp4")
    }
}

/// 剪辑输出与源文件同目录，使用 `-剪辑` 后缀，避免覆盖原文件。
fn clip_output_path(input: &Path) -> PathBuf {
    let parent = input.parent().unwrap_or_else(|| Path::new(""));
    let stem = input
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "录屏".into());
    for index in 1..=999u32 {
        let candidate = parent.join(clip_output_name(&stem, index));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(clip_output_name(&stem, std::process::id()))
}

/// 显示录屏结果窗口；已有窗口会被替换。
pub fn show(result: RecordResult) {
    close_card();

    let Ok(module) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    let hinstance: HINSTANCE = module.into();
    REGISTER_CARD.call_once(|| {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(card_wnd_proc),
            hInstance: hinstance,
            lpszClassName: CARD_CLASS,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
    });

    let work = primary_work_area();
    let scale = window_scale_factor(HWND::default());
    let width = scaled(CARD_W, scale).min((work.right - work.left) - scaled(40.0, scale));
    let height = scaled(CARD_H, scale).min((work.bottom - work.top) - scaled(80.0, scale));
    let x = work.left + ((work.right - work.left) - width) / 2;
    let y = work.top + ((work.bottom - work.top) - height) / 2;

    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            // 普通窗口：不用 WS_EX_TOPMOST，否则切到其他应用时结果窗仍盖在最上层。
            // 只靠下方的 SetForegroundWindow 在创建时激活一次。
            WINDOW_EX_STYLE::default(),
            CARD_CLASS,
            w!("编辑录屏"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(&hinstance),
            None,
        )
    }) else {
        return;
    };

    let mut state = CardState::new(hwnd, width, height, scale, result);
    start_preview(&mut state);
    ACTIVE_CARD.with(|slot| *slot.borrow_mut() = Some(state));

    unsafe {
        apply_window_app_icon(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn close_card() {
    let old = ACTIVE_CARD.with(|slot| slot.borrow_mut().take());
    if let Some(st) = old {
        let hwnd = st.hwnd;
        drop(st);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        crate::memory::reclaim_after_transient_close();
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

/// 解码尺寸与显示尺寸的容差：差值不超过它就按「近 1:1」逐像素拷贝，不再重开预览。
const DECODE_SIZE_TOLERANCE: u32 = 6;
/// 小窗口需要的超采样解码宽度：显示宽低于它时固定按它解码，呈现层做面积平均缩小。
const PREVIEW_SUPERSAMPLE_WIDTH: u32 = 2560;

/// 首次打开预览时的解码宽度：不小于超采样宽度，且不超过 4K。
fn initial_preview_width_for_stage(stage_width: u32) -> u32 {
    stage_width
        .max(PREVIEW_SUPERSAMPLE_WIDTH)
        .clamp(PREVIEW_MIN_WIDTH, PREVIEW_MAX_WIDTH)
}

fn initial_preview_width(st: &CardState) -> u32 {
    initial_preview_width_for_stage(stage_rect(st).width)
}

/// 期望的解码宽度：让解码尺寸尽量等于画面区等比适配后的显示尺寸。
///
/// 显示宽度 ≥ 2560 时按显示尺寸精确解码——呈现层直接 1:1 拷贝（最清晰、每帧只要几 ms）；
/// 显示宽度更小时固定 2560 超采样，由呈现层面积平均缩小（MF 大幅预缩会糊，小窗口不能用它）。
/// 大尺寸下 CPU 缩放 4K 一帧要 20–100 ms，是预览掉帧的主因，必须靠对齐尺寸绕开。
fn desired_decode_width(stage: PhysicalRect, src_w: u32, src_h: u32) -> u32 {
    if src_w == 0 || src_h == 0 {
        return PREVIEW_SUPERSAMPLE_WIDTH;
    }
    let scale_x = stage.width as f32 / src_w as f32;
    let scale_y = stage.height as f32 / src_h as f32;
    let fit_w = (src_w as f32 * scale_x.min(scale_y)).round() as u32;
    if fit_w >= PREVIEW_SUPERSAMPLE_WIDTH {
        fit_w.clamp(PREVIEW_MIN_WIDTH, PREVIEW_MAX_WIDTH)
    } else {
        PREVIEW_SUPERSAMPLE_WIDTH.clamp(PREVIEW_MIN_WIDTH, PREVIEW_MAX_WIDTH)
    }
}

fn start_preview(st: &mut CardState) {
    let target = initial_preview_width(st);
    start_preview_with_width(st, target);
}

fn start_preview_with_width(st: &mut CardState, target: u32) {
    if !st.is_mp4 {
        return;
    }
    st.decode_width = target;
    st.preview_pending = true;
    let slot: PreviewSlot = Arc::new(Mutex::new(None));
    st.preview_slot = Some(Arc::clone(&slot));
    let hwnd_raw = st.hwnd.0 as isize;
    let path = st.path.clone();
    let spawned = thread::Builder::new()
        .name("pureshot-preview-open".into())
        .spawn(move || {
            let result = PlaybackSession::open(&path, Some(target));
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(result);
            }
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_APP_PREVIEW_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    if spawned.is_err() {
        st.preview_pending = false;
        show_message_for_window(
            st.hwnd,
            "无法预览：预览线程启动失败".into(),
            ToastTone::Error,
        );
    }
}

/// 窗口尺寸稳定后，检查解码尺寸是否还对得上显示尺寸；对不上就按需重开（保留位置）。
fn maybe_reopen_preview(st: &mut CardState) {
    if !st.is_mp4 || st.preview_pending {
        return;
    }
    let Some(session) = st.session.as_ref() else {
        return;
    };
    let (frame_w, frame_h) = session.frame_size();
    // 只有解码器此前接受了自定义宽度（输出 ≈ 请求值）时重开才可能生效；
    // 解码器回落源尺寸时重开也只会再次回落，不反复尝试。
    let accepted = frame_w.abs_diff(st.decode_width) <= 2;
    if !accepted {
        return;
    }
    let desired = desired_decode_width(stage_rect(st), frame_w, frame_h);
    if desired.abs_diff(frame_w) <= DECODE_SIZE_TOLERANCE {
        return;
    }
    let position = st.position_ms;
    let playing = st
        .session
        .as_ref()
        .is_some_and(|session| session.is_playing());
    st.reopen_restore = Some((position, playing));
    // 先停旧会话（Drop 会 join 解码线程），再异步按新宽度重开。
    st.session.take();
    start_preview_with_width(st, desired);
}

/// 预览会话就绪后接管画面区；失败时保留首帧缩略图。
fn adopt_preview_result(st: &mut CardState) {
    let Some(slot) = st.preview_slot.take() else {
        return;
    };
    st.preview_pending = false;
    let result = slot.lock().ok().and_then(|mut guard| guard.take());
    match result {
        Some(Ok(mut session)) => {
            let duration = session.duration_ms().max(1);
            // 校准解码尺寸：与画面区显示尺寸不匹配时，丢弃本次会话并按目标宽度重开。
            // 解码器拒绝自定义尺寸（回落源尺寸）时不再重试，避免死循环。
            let (frame_w, frame_h) = session.frame_size();
            let accepted = frame_w.abs_diff(st.decode_width) <= 2;
            if accepted {
                let desired = desired_decode_width(stage_rect(st), frame_w, frame_h);
                if desired.abs_diff(frame_w) > DECODE_SIZE_TOLERANCE {
                    if st.reopen_restore.is_none() {
                        st.reopen_restore = Some((st.position_ms, true));
                    }
                    drop(session);
                    start_preview_with_width(st, desired);
                    return;
                }
            }
            st.duration_ms = duration;
            if let Some((position, playing)) = st.reopen_restore.take() {
                // 窗口放大触发的重开：保留用户当前位置与播放状态，入/出点只做夹取。
                let position = position.min(duration);
                st.position_ms = position;
                st.last_timer_pos = position;
                st.in_ms = st.in_ms.min(duration);
                st.out_ms = st.out_ms.min(duration).max(st.in_ms);
                session.request_seek(position);
                if playing {
                    if let Err(err) = session.play() {
                        show_message_for_window(
                            st.hwnd,
                            format!("无法开始播放：{err}"),
                            ToastTone::Error,
                        );
                    }
                }
                st.was_playing = session.is_playing();
            } else {
                st.in_ms = 0;
                st.out_ms = duration;
                st.position_ms = 0;
                st.last_timer_pos = 0;
                match session.play() {
                    Ok(()) => {
                        st.was_playing = session.is_playing();
                    }
                    Err(err) => {
                        st.was_playing = false;
                        show_message_for_window(
                            st.hwnd,
                            format!("无法开始播放：{err}"),
                            ToastTone::Error,
                        );
                    }
                }
            }
            st.session = Some(session);
            unsafe {
                SetTimer(st.hwnd, TIMER_PLAYBACK, PLAYBACK_TIMER_MS, None);
            }
        }
        Some(Err(err)) => {
            show_message_for_window(
                st.hwnd,
                format!("无法预览，可用系统播放器打开：{err}"),
                ToastTone::Error,
            );
        }
        None => {
            show_message_for_window(
                st.hwnd,
                "无法预览，可用系统播放器打开".into(),
                ToastTone::Error,
            );
        }
    }
}

fn reveal_in_explorer(path: &Path) {
    let mut arg = String::from("/select,");
    arg.push_str(&path.to_string_lossy());
    let _ = Command::new("explorer.exe").arg(arg).spawn();
}

/// 用系统默认播放器打开成品。
fn play_external(path: &Path) {
    let _ = Command::new("explorer.exe").arg(path).spawn();
}

/// 把文件路径以 `CF_HDROP` 写进剪贴板，可被资源管理器 / 飞书 / 微信粘贴为文件。
fn copy_file_to_clipboard(hwnd: HWND, path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    wide.push(0);

    let header = std::mem::size_of::<DROPFILES>();
    let total = header + wide.len() * 2;

    unsafe {
        let Ok(handle) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total) else {
            return false;
        };
        let ptr = GlobalLock(handle);
        if ptr.is_null() {
            let _ = windows::Win32::Foundation::GlobalFree(handle);
            return false;
        }
        let drop = ptr as *mut DROPFILES;
        (*drop).pFiles = header as u32;
        (*drop).fWide = true.into();
        std::ptr::copy_nonoverlapping(
            wide.as_ptr().cast::<u8>(),
            (ptr as *mut u8).add(header),
            wide.len() * 2,
        );
        let _ = GlobalUnlock(handle);

        if OpenClipboard(hwnd).is_err() {
            let _ = windows::Win32::Foundation::GlobalFree(handle);
            return false;
        }
        let _ = EmptyClipboard();
        let ok = SetClipboardData(CF_HDROP.0 as u32, HANDLE(handle.0)).is_ok();
        let _ = CloseClipboard();
        if !ok {
            let _ = windows::Win32::Foundation::GlobalFree(handle);
        }
        ok
    }
}

fn top_down_bitmap_info(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// 等比适配到 stage 内并居中（保持源宽高比）。
fn fit_rect(stage: PhysicalRect, src_w: i32, src_h: i32) -> PhysicalRect {
    if src_w <= 0 || src_h <= 0 {
        return PhysicalRect::new(stage.x, stage.y, 0, 0);
    }
    let scale = (stage.width as f32 / src_w as f32)
        .min(stage.height as f32 / src_h as f32)
        .max(0.0);
    let dst_w = (src_w as f32 * scale).round().max(1.0) as i32;
    let dst_h = (src_h as f32 * scale).round().max(1.0) as i32;
    PhysicalRect::new(
        stage.x + (stage.width as i32 - dst_w) / 2,
        stage.y + (stage.height as i32 - dst_h) / 2,
        dst_w as u32,
        dst_h as u32,
    )
}

fn fill_rect_gdi(hdc: HDC, rect: PhysicalRect, color: Rgba) {
    use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect};
    let rc = RECT {
        left: rect.x,
        top: rect.y,
        right: rect.x + rect.width as i32,
        bottom: rect.y + rect.height as i32,
    };
    unsafe {
        let brush = CreateSolidBrush(COLORREF(
            (color.r as u32) | ((color.g as u32) << 8) | ((color.b as u32) << 16),
        ));
        FillRect(hdc, &rc, brush);
        let _ = DeleteObject(brush);
    }
}

/// 双线性放大缩略图到目标区域；只在没有实时预览时使用。
fn blit_stage(st: &mut CardState, hdc: HDC) {
    let stage = stage_rect(st);
    let Some((tw, th, pixels)) = &st.thumbnail else {
        fill_rect_gdi(hdc, stage, STAGE_BG);
        return;
    };
    let (tw, th) = (*tw as usize, *th as usize);
    if tw == 0 || th == 0 {
        fill_rect_gdi(hdc, stage, STAGE_BG);
        return;
    }

    let dst = fit_rect(stage, tw as i32, th as i32);
    let dst_w = dst.width as i32;
    let dst_h = dst.height as i32;
    let scale = dst_w as f32 / tw as f32;

    let mut scaled_px = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    for y in 0..dst_h as usize {
        let sy = (y as f32 / scale).min((th - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(th - 1);
        let fy = sy - y0 as f32;
        for x in 0..dst_w as usize {
            let sx = (x as f32 / scale).min((tw - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(tw - 1);
            let fx = sx - x0 as f32;
            let idx = |px: usize, py: usize| (py * tw + px) * 4;
            let p00 = idx(x0, y0);
            let p10 = idx(x1, y0);
            let p01 = idx(x0, y1);
            let p11 = idx(x1, y1);
            let o = (y * dst_w as usize + x) * 4;
            for c in 0..3 {
                let top = pixels[p00 + c] as f32 * (1.0 - fx) + pixels[p10 + c] as f32 * fx;
                let bottom = pixels[p01 + c] as f32 * (1.0 - fx) + pixels[p11 + c] as f32 * fx;
                scaled_px[o + c] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
            }
            scaled_px[o + 3] = 255;
        }
    }

    fill_rect_gdi(hdc, stage, STAGE_BG);
    blit_bgra(hdc, dst.x, dst.y, dst_w, dst_h, &scaled_px);
}

fn blit_bgra(hdc: HDC, x: i32, y: i32, w: i32, h: i32, bgra: &[u8]) {
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
        DIB_RGB_COLORS, SRCCOPY,
    };
    if w <= 0 || h <= 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return;
    }
    let bmi = top_down_bitmap_info(w, h);
    unsafe {
        let mem = CreateCompatibleDC(hdc);
        if mem.is_invalid() {
            return;
        }
        let mut bits = std::ptr::null_mut();
        if let Ok(bitmap) = CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            if !bits.is_null() {
                std::ptr::copy_nonoverlapping(
                    bgra.as_ptr(),
                    bits as *mut u8,
                    (w as usize) * (h as usize) * 4,
                );
            }
            let prev = SelectObject(mem, bitmap);
            let _ = BitBlt(hdc, x, y, w, h, mem, 0, 0, SRCCOPY);
            SelectObject(mem, prev);
            let _ = DeleteObject(bitmap);
        }
        let _ = DeleteDC(mem);
    }
}

/// 离屏目标缓冲：整块像素、行步长（像素）与图像写入起点。
struct StageTarget<'a> {
    pixels: &'a mut [u8],
    stride_px: usize,
    x: usize,
    y: usize,
}

/// 预览帧重采样（返回独立缓冲，测试与诊断用）。
#[cfg(test)]
fn resample_bgra(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * 4];
    let mut target = StageTarget {
        pixels: &mut out,
        stride_px: dw,
        x: 0,
        y: 0,
    };
    resample_box_into(src, sw, sh, dw, dh, &mut target);
    out
}

/// 定点倒数精度：`sum * inv >> RECIP_BITS` 代替运行时整数除法（opt-level="z" 下很慢）。
const RECIP_BITS: u32 = 20;

fn reciprocal(n: usize) -> u64 {
    (1u64 << RECIP_BITS) / n.max(1) as u64
}

fn scaled_down(sum: u32, inv: u64) -> u32 {
    ((sum as u64 * inv) >> RECIP_BITS) as u32
}

/// 近 1:1 比例阈值：缩放到 99.5% 以上时逐像素最近邻（面积平均没有信息收益）。
const NEAR_COPY_RATIO: f32 = 0.995;

/// 近 1:1 拷贝：宽高只差几个像素时避免整帧面积平均（输出像素多、乘除无意义）。
fn near_copy_into(
    src: &[u8],
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    target: &mut StageTarget<'_>,
) {
    let (ox, oy) = (target.x, target.y);
    let out_stride_px = target.stride_px;
    let out = &mut *target.pixels;
    for y in 0..dh {
        let sy = (y * sh / dh).min(sh - 1);
        let src_row = &src[sy * sw * 4..(sy + 1) * sw * 4];
        let d = ((y + oy) * out_stride_px + ox) * 4;
        let dst_row = &mut out[d..d + dw * 4];
        if dw == sw {
            dst_row.copy_from_slice(src_row);
        } else {
            for x in 0..dw {
                let sx = (x * sw / dw).min(sw - 1);
                dst_row[x * 4..x * 4 + 4].copy_from_slice(&src_row[sx * 4..sx * 4 + 4]);
            }
        }
    }
}

/// 面积平均缩小（单遍、行优先）：按输出行扫源行，源像素按列映射累加进列累加器，
/// 一行结束后按定点倒数归一化写出。
///
/// 面积平均保留了文字笔画对比度（MF 视频处理器与 GDI HALFTONE 的缩小都会糊掉），
/// 行优先访问让缓存命中远好于逐输出像素跨行读取。
fn resample_box_into(
    src: &[u8],
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    target: &mut StageTarget<'_>,
) {
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        return;
    }
    let (ox, oy) = (target.x, target.y);
    let out_stride_px = target.stride_px;
    if dw == sw && dh == sh {
        let out = &mut *target.pixels;
        for y in 0..sh {
            let s = y * sw * 4;
            let d = ((y + oy) * out_stride_px + ox) * 4;
            out[d..d + dw * 4].copy_from_slice(&src[s..s + dw * 4]);
        }
        return;
    }
    if dw <= sw
        && dh <= sh
        && dw as f32 >= sw as f32 * NEAR_COPY_RATIO
        && dh as f32 >= sh as f32 * NEAR_COPY_RATIO
    {
        near_copy_into(src, sw, sh, dw, dh, target);
        return;
    }
    let out = &mut *target.pixels;

    // 每个源列归属的输出列，以及每输出列覆盖的源列数倒数。
    let mut col_map = vec![0u32; sw];
    let mut inv_x = vec![0u64; dw];
    for (x, inv) in inv_x.iter_mut().enumerate() {
        let x0 = x * sw / dw;
        let x1 = (((x + 1) * sw / dw).max(x0 + 1)).min(sw);
        *inv = reciprocal(x1 - x0);
        for slot in &mut col_map[x0..x1] {
            *slot = x as u32;
        }
    }

    let mut acc = vec![[0u32; 3]; dw];
    for y in 0..dh {
        let y0 = y * sh / dh;
        let y1 = (((y + 1) * sh / dh).max(y0 + 1)).min(sh);
        acc.fill([0, 0, 0]);
        for sy in y0..y1 {
            let row = &src[sy * sw * 4..(sy + 1) * sw * 4];
            for (sx, px) in row.as_chunks::<4>().0.iter().enumerate() {
                let a = &mut acc[col_map[sx] as usize];
                a[0] += px[0] as u32;
                a[1] += px[1] as u32;
                a[2] += px[2] as u32;
            }
        }
        let inv_y = reciprocal(y1 - y0);
        let d = ((y + oy) * out_stride_px + ox) * 4;
        for (x, (a, &inv)) in acc.iter().zip(inv_x.iter()).enumerate() {
            out[d + x * 4] = scaled_down(scaled_down(a[0], inv), inv_y).min(255) as u8;
            out[d + x * 4 + 1] = scaled_down(scaled_down(a[1], inv), inv_y).min(255) as u8;
            out[d + x * 4 + 2] = scaled_down(scaled_down(a[2], inv), inv_y).min(255) as u8;
            out[d + x * 4 + 3] = 255;
        }
    }
}

/// 画面区：有实时帧时先离屏合成到缓存 DIB，再单笔贴到窗口；否则回落到首帧缩略图。
///
/// 所有缩放路径都合成进 `StageCache`，窗口 DC 上只有一次 `StretchDIBits`：
/// 多次 GDI 绘制之间 DWM 可能合成到中间态，播放时表现为闪屏。
fn paint_stage(st: &mut CardState, hdc: HDC) {
    let stage = stage_rect(st);
    if st.session.is_some() {
        // 先取出帧信息（宽高与像素地址），避免与后面的缓存写入产生借用冲突。
        let frame = st
            .frame_dib
            .as_ref()
            .map(|dib| (dib.width, dib.height, dib.bits as usize));
        if let Some((src_w, src_h, src_ptr)) = frame {
            let cache_fresh = st.stage_cache.as_ref().is_some_and(|cache| {
                cache.seq == st.frame_seq
                    && cache.width == stage.width
                    && cache.height == stage.height
            });
            if !cache_fresh {
                let dst = fit_rect(stage, src_w, src_h);
                compose_stage_cache(st, stage, dst, src_w, src_h, src_ptr);
            }
            if let Some(cache) = st.stage_cache.as_ref() {
                let bmi = top_down_bitmap_info(cache.width as i32, cache.height as i32);
                unsafe {
                    // 单笔贴图：内容与尺寸都来自离屏缓冲，窗口 DC 上没有中间态。
                    let _ = StretchDIBits(
                        hdc,
                        stage.x,
                        stage.y,
                        cache.width as i32,
                        cache.height as i32,
                        0,
                        0,
                        cache.width as i32,
                        cache.height as i32,
                        Some(cache.bits as *const core::ffi::c_void),
                        &bmi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                }
            }
            return;
        }
    }
    blit_stage(st, hdc);
}

/// 把「背景色 + 当前帧」合成到画面区离屏缓冲。
fn compose_stage_cache(
    st: &mut CardState,
    stage: PhysicalRect,
    dst: PhysicalRect,
    src_w: i32,
    src_h: i32,
    src_ptr: usize,
) {
    let same_size = st
        .stage_cache
        .as_ref()
        .is_some_and(|cache| cache.width == stage.width && cache.height == stage.height);
    if !same_size {
        st.stage_cache = StageCache::create(stage.width, stage.height);
        if let Some(cache) = st.stage_cache.as_mut() {
            // 背景色只在建缓冲时铺一次：图像矩形之外的边缘区域每帧不被触碰。
            let bg = [STAGE_BG.b, STAGE_BG.g, STAGE_BG.r, 255];
            let len = cache.width as usize * cache.height as usize * 4;
            let pixels = unsafe { std::slice::from_raw_parts_mut(cache.bits, len) };
            for px in pixels.as_chunks_mut::<4>().0 {
                *px = bg;
            }
        }
    }
    let Some(cache) = st.stage_cache.as_mut() else {
        return;
    };
    let pw = cache.width as usize;
    let pixels =
        unsafe { std::slice::from_raw_parts_mut(cache.bits, pw * cache.height as usize * 4) };
    let (dw, dh) = (dst.width as usize, dst.height as usize);
    let (sw, sh) = (src_w as usize, src_h as usize);
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        cache.seq = st.frame_seq;
        return;
    }
    let ox = (dst.x - stage.x).max(0) as usize;
    let oy = (dst.y - stage.y).max(0) as usize;
    let src = unsafe { std::slice::from_raw_parts(src_ptr as *const u8, sw * sh * 4) };
    if dw <= sw && dh <= sh {
        let mut target = StageTarget {
            pixels,
            stride_px: pw,
            x: ox,
            y: oy,
        };
        resample_box_into(src, sw, sh, dw, dh, &mut target);
    } else {
        // 放大（窗口比解码帧还大；解码尺寸对齐显示尺寸后只有超宽屏才会出现）：
        // GDI HALFTONE 画进离屏 DIB，窗口 DC 仍然单笔贴图。
        let bmi = top_down_bitmap_info(src_w, src_h);
        unsafe {
            let mem = CreateCompatibleDC(HDC::default());
            if !mem.is_invalid() {
                let old = SelectObject(mem, cache.bitmap);
                SetStretchBltMode(mem, HALFTONE);
                let _ = SetBrushOrgEx(mem, 0, 0, None);
                let _ = StretchDIBits(
                    mem,
                    ox as i32,
                    oy as i32,
                    dw as i32,
                    dh as i32,
                    0,
                    0,
                    src_w,
                    src_h,
                    Some(src_ptr as *const core::ffi::c_void),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                SelectObject(mem, old);
                let _ = DeleteDC(mem);
            }
        }
    }
    cache.seq = st.frame_seq;
}

fn ensure_frame_dib(st: &mut CardState, width: u32, height: u32) -> bool {
    let width = width as i32;
    let height = height as i32;
    if st
        .frame_dib
        .as_ref()
        .is_some_and(|dib| dib.width == width && dib.height == height)
    {
        return true;
    }
    st.frame_dib = FrameDib::create(width, height);
    st.frame_dib.is_some()
}

fn status_text(st: &CardState) -> String {
    if let Some(export) = &st.export {
        return format!(
            "正在导出 {}% · 点击「取消导出」停止",
            export.progress.min(100)
        );
    }
    if let Some(status) = &st.status {
        return status.clone();
    }
    let mut text = format!("{} · {}", st.name, st.meta);
    if st.session.is_some() && (st.in_ms > 0 || st.out_ms < st.duration_ms) {
        text.push_str(&format!(
            " · 选中 {}",
            format_ms(st.out_ms.saturating_sub(st.in_ms))
        ));
    }
    text
}

fn draw_bar_button(
    surface: &mut Surface<'_>,
    rect: PhysicalRect,
    radius: f32,
    filled: Option<Rgba>,
    hovered: bool,
    border: Rgba,
) {
    if let Some(color) = filled {
        surface.fill_rounded_rect(rect, radius, color);
    } else {
        if hovered {
            surface.fill_rounded_rect(rect, radius, TOOLBAR_HOVER);
        }
        surface.stroke_rounded_rect(rect, radius, 1.0, border);
    }
}

fn render_timeline(st: &mut CardState, hdc: HDC) {
    let w = st.width.max(1);
    let h = scaled(TIMELINE_H, st.scale).max(1);
    let s = st.scale;
    let needed = (w as usize) * (h as usize) * 4;
    if st.timeline_bgra.len() < needed {
        st.timeline_bgra = vec![0u8; needed];
    }

    let track = track_local_rect(st);
    let duration = st.duration_ms.max(1);
    let preview_ok = st.session.is_some();
    let exporting = st.export.is_some();
    let progress_ms = if exporting {
        let pct = st.export.as_ref().map(|e| e.progress).unwrap_or(0).min(100);
        duration * pct as u64 / 100
    } else {
        st.position_ms.min(duration)
    };
    let playhead = timeline_x_for_ms(progress_ms, track.x, track.width as i32, duration);
    let in_x = timeline_x_for_ms(st.in_ms, track.x, track.width as i32, duration);
    let out_x = timeline_x_for_ms(st.out_ms, track.x, track.width as i32, duration);

    // 次级剪辑按钮组：几何、可用性与悬停在离屏绘制前算好，
    // 绘制块只借用 timeline_bgra，不能再整体读 st。
    let hovered = st.hovered;
    let timeline_actions = [
        (CardAction::ResetRange, "恢复全长", RangeIcon::Expand),
        (CardAction::SetIn, "设为入点", RangeIcon::BracketLeft),
        (CardAction::SetOut, "设为出点", RangeIcon::BracketRight),
    ];
    let timeline_group = timeline_action_group_rect(s);
    let timeline_rects = [
        timeline_action_rect_for(s, 0),
        timeline_action_rect_for(s, 1),
        timeline_action_rect_for(s, 2),
    ];
    let timeline_enabled = [
        action_enabled(st, CardAction::ResetRange),
        action_enabled(st, CardAction::SetIn),
        action_enabled(st, CardAction::SetOut),
    ];

    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.timeline_bgra);
        surface.fill_rect(0, 0, w, h, TOOLBAR_BG);
        surface.fill_rect(0, 0, w, (1.0 * s).max(1.0) as i32, TOOLBAR_BORDER);

        if preview_ok {
            let radius = (track.height as f32 * 0.5).max(1.0);
            surface.fill_rounded_rect(track, radius, TOOLBAR_BORDER);
            // 蓝色区间表示「将导出的剪辑范围」：从入点到出点。
            // 播放位置只由播放头圆点表达，不把「已播放长度」染蓝，
            // 否则设了入点后蓝区仍从 0 开始，与剪辑语义不符。
            if out_x > in_x {
                surface.fill_rounded_rect(
                    PhysicalRect::new(in_x, track.y, (out_x - in_x) as u32, track.height),
                    radius,
                    if exporting { ACCENT_SOFT } else { ACCENT },
                );
                // 导出时在选中区间上叠加「已处理到哪」的实色进度。
                if exporting {
                    let pct = st.export.as_ref().map(|e| e.progress).unwrap_or(0).min(100) as i64;
                    let done_x = in_x as i64 + (out_x - in_x) as i64 * pct / 100;
                    if done_x > in_x as i64 {
                        surface.fill_rounded_rect(
                            PhysicalRect::new(
                                in_x,
                                track.y,
                                (done_x - in_x as i64) as u32,
                                track.height,
                            ),
                            radius,
                            ACCENT,
                        );
                    }
                }
            }
            // 入 / 出点标记。
            let marker_h = (14.0 * s) as i32;
            let marker_y = track.y - (marker_h - track.height as i32) / 2;
            for x in [in_x, out_x] {
                surface.fill_rect(
                    x - (1.0 * s).max(1.0) as i32,
                    marker_y,
                    (2.0 * s).max(2.0) as i32,
                    marker_h,
                    ACCENT,
                );
            }
            if !exporting {
                let cy = track.y as f32 + track.height as f32 * 0.5;
                surface.fill_circle(playhead as f32 + 0.5, cy, (5.0 * s).max(3.0), WHITE);
                surface.stroke_circle(playhead as f32 + 0.5, cy, (5.0 * s).max(3.0), 1.5, ACCENT);
            }
        }

        // 次级剪辑按钮组：一个分段控件（外框 + 分隔线 + 段内图标），
        // 视觉上是一组剪辑工具，不与底部主操作条的实心 / 描边按钮混淆。
        let group_radius = (8.0 * s).max(4.0);
        surface.stroke_rounded_rect(
            timeline_group,
            group_radius,
            (1.0 * s).max(1.0),
            TOOLBAR_BORDER,
        );
        let divider_inset = scaled(6.0, s);
        for seg in timeline_rects.iter().skip(1) {
            surface.fill_rect(
                seg.x,
                timeline_group.y + divider_inset,
                (1.0 * s).max(1.0) as i32,
                timeline_group.height as i32 - divider_inset * 2,
                TOOLBAR_BORDER,
            );
        }
        for (index, (action, _, icon)) in timeline_actions.iter().enumerate() {
            let seg = timeline_rects[index];
            let enabled = timeline_enabled[index];
            let active = enabled && hovered == Some(*action);
            if active {
                // 段内悬停底色：左右端段跟随外框圆角，中间段保留小圆角，像分段控件的激活态。
                let inner = PhysicalRect::new(
                    seg.x + 1,
                    seg.y + 1,
                    seg.width.saturating_sub(2),
                    seg.height.saturating_sub(2),
                );
                surface.fill_rounded_rect(inner, group_radius - 1.0, TOOLBAR_HOVER);
            }
            let color = if !enabled {
                TOOLBAR_ICON_DISABLED
            } else if active {
                WHITE
            } else {
                TEXT_MUTED
            };
            let icon_size = scaled(12.0, s).max(8);
            let pad = scaled(12.0, s);
            let icon_x = seg.x + pad;
            let icon_y = seg.y + (seg.height as i32 - icon_size) / 2;
            draw_range_icon(&mut surface, *icon, icon_x, icon_y, icon_size, color);
        }
    }

    let text_h = scaled(18.0, s).max(14);
    // 时间文字与轨道在同一行（上半部分）垂直居中。
    let track_row_h = scaled(TIMELINE_TRACK_H, s);
    let text_y = (track_row_h - text_h) / 2;
    let left_text = if exporting {
        format!(
            "{}%",
            st.export.as_ref().map(|e| e.progress).unwrap_or(0).min(100)
        )
    } else {
        format_ms(st.position_ms.min(duration))
    };
    let mut texts = vec![
        TextRun {
            x: scaled(16.0, s),
            y: text_y,
            width: scaled(52.0, s),
            height: text_h,
            text: left_text,
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: TEXT_MUTED,
        },
        TextRun {
            x: w - scaled(70.0, s),
            y: text_y,
            width: scaled(54.0, s),
            height: text_h,
            text: format_ms(duration),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: TEXT_MUTED,
        },
    ];
    // 导出中的进度已由轨道进度 + 左侧百分比 + 底部操作条三处表达，
    // 中央再放一行「正在导出 N%」会和轨道重叠，这里不再显示。
    let hint = if exporting {
        None
    } else if !preview_ok {
        if st.preview_pending {
            Some("正在准备预览…".into())
        } else if !st.is_mp4 {
            Some("GIF 不支持预览与剪辑".into())
        } else {
            Some("无法预览".into())
        }
    } else {
        None
    };
    if let Some(hint) = hint {
        texts.push(TextRun {
            x: track.x,
            y: text_y,
            width: track.width as i32,
            height: text_h,
            text: hint,
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: TEXT_MUTED,
        });
    }

    // 次级剪辑按钮的文字：段内图标右侧，与图标基线居中对齐。
    let small_h = scaled(16.0, s).max(12);
    let label_pad = scaled(12.0, s) + scaled(12.0, s) + scaled(6.0, s);
    for (index, (action, label, _)) in timeline_actions.iter().enumerate() {
        let rect = timeline_rects[index];
        let enabled = timeline_enabled[index];
        texts.push(TextRun {
            x: rect.x + label_pad,
            y: rect.y + (rect.height as i32 - small_h) / 2,
            width: (rect.width as i32 - label_pad - scaled(6.0, s)).max(10),
            height: small_h,
            text: (*label).into(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: if !enabled {
                TOOLBAR_ICON_DISABLED
            } else if hovered == Some(*action) {
                WHITE
            } else {
                TEXT_MUTED
            },
        });
    }
    let hint_w = scaled(210.0, s);
    let hint_row_y = timeline_rects[0].y + (timeline_rects[0].height as i32 - small_h) / 2;
    texts.push(TextRun {
        x: (w - scaled(72.0, s) - hint_w)
            .max(timeline_rects[2].x + timeline_rects[2].width as i32 + scaled(12.0, s)),
        y: hint_row_y,
        width: hint_w,
        height: small_h,
        text: "空格 播放 · ←→ 5 秒 · I/O 入出点".into(),
        style: TextStyle::UiCaption,
        align: TextAlign::LeftEllipsis,
        color: TOOLBAR_ICON_DISABLED,
    });

    unsafe {
        let saved = SaveDC(hdc);
        let _ = SetViewportOrgEx(hdc, 0, timeline_top(st), None);
        blit_surface_with_texts(hdc, w, h, &st.timeline_bgra, &st.fonts, &texts);
        let _ = RestoreDC(hdc, saved);
    }
}

fn render_bar(st: &mut CardState, hdc: HDC) {
    let w = st.width;
    let bar_h = scaled(BAR_H, st.scale);
    let s = st.scale;

    if st.bar_bgra.len() < (w as usize) * (bar_h as usize) * 4 {
        st.bar_bgra = vec![0u8; (w as usize) * (bar_h as usize) * 4];
    }

    let play = play_rect(st);
    let copy = copy_rect(st);
    let reveal = reveal_rect(st);
    let save = save_rect(st);
    let exporting = st.export.is_some();
    let playing = st.session.as_ref().is_some_and(|s| s.is_playing());
    let hovered = st.hovered;
    let play_enabled = action_enabled(st, CardAction::Play);
    let copy_enabled = action_enabled(st, CardAction::Copy);
    let save_action = if exporting {
        CardAction::CancelExport
    } else {
        CardAction::SaveClip
    };
    let save_enabled = action_enabled(st, save_action);

    {
        let mut surface = Surface::new(w as usize, bar_h as usize, &mut st.bar_bgra);
        surface.fill_rect(0, 0, w, bar_h, TOOLBAR_BG);
        surface.fill_rect(0, 0, w, (1.0 * s).max(1.0) as i32, TOOLBAR_BORDER);

        // 播放 / 暂停圆钮（无预览时点击交给系统播放器）。
        let cx = play.x as f32 + play.width as f32 * 0.5;
        let cy = play.y as f32 + play.height as f32 * 0.5;
        let circle = if !play_enabled {
            TOOLBAR_BORDER
        } else if hovered == Some(CardAction::Play) {
            ACCENT_HOVER
        } else {
            ACCENT
        };
        surface.fill_circle(cx, cy, play.width as f32 * 0.5, circle);
        if playing {
            // 暂停图标：两根竖条。
            let bar_w = (3.0 * s).max(2.0) as i32;
            let icon_h = (11.0 * s).max(8.0) as i32;
            let gap = (4.0 * s).max(2.0) as i32;
            let left = cx as i32 - gap / 2 - bar_w;
            let top = cy as i32 - icon_h / 2;
            let color = if play_enabled { WHITE } else { TOOLBAR_BG };
            surface.fill_rect(left, top, bar_w, icon_h, color);
            surface.fill_rect(left + gap + bar_w, top, bar_w, icon_h, color);
        } else {
            // 播放三角：扫描线填充，中间最宽、上下收窄。
            let h = (7.0 * s).max(5.0);
            let rows = (2.0 * h).max(1.0) as i32;
            let color = if play_enabled { WHITE } else { TOOLBAR_BG };
            for i in 0..rows {
                let t = (i as f32 + 0.5) / rows as f32;
                let row_w = h * 1.1 * (1.0 - (2.0 * t - 1.0).abs());
                if row_w < 1.0 {
                    continue;
                }
                surface.fill_rect(
                    (cx - h * 0.45) as i32,
                    (cy - h + t * 2.0 * h) as i32,
                    row_w as i32,
                    1,
                    color,
                );
            }
        }

        let radius = 7.0 * s;
        // 保存 / 取消导出。
        draw_bar_button(
            &mut surface,
            save,
            radius,
            None,
            save_enabled && hovered == Some(save_action),
            if exporting { DANGER } else { ACCENT },
        );
        // 打开文件夹（描边）。
        draw_bar_button(
            &mut surface,
            reveal,
            radius,
            None,
            hovered == Some(CardAction::Reveal),
            TOOLBAR_BORDER,
        );
        // 复制到剪贴板（主按钮）。
        let copy_fill = if copy_enabled {
            if hovered == Some(CardAction::Copy) {
                ACCENT_HOVER
            } else {
                ACCENT
            }
        } else {
            TOOLBAR_HOVER
        };
        surface.fill_rounded_rect(copy, radius, copy_fill);
    }

    let text_y = (bar_h - scaled(20.0, s)) / 2;
    let mut texts = vec![TextRun {
        x: play.x + play.width as i32 + scaled(14.0, s),
        y: text_y,
        width: (save.x - play.x - play.width as i32 - scaled(26.0, s)).max(20),
        height: scaled(20.0, s),
        text: status_text(st),
        style: TextStyle::UiCaption,
        align: TextAlign::LeftEllipsis,
        color: if exporting { ACCENT } else { TEXT_MUTED },
    }];

    let (save_label, save_color) = if exporting {
        ("取消导出", DANGER)
    } else if save_enabled {
        ("保存剪辑", ACCENT)
    } else {
        ("保存剪辑", TOOLBAR_ICON_DISABLED)
    };
    texts.push(TextRun {
        x: save.x,
        y: text_y,
        width: save.width as i32,
        height: scaled(20.0, s),
        text: save_label.into(),
        style: TextStyle::UiSemibold,
        align: TextAlign::Center,
        color: save_color,
    });
    texts.push(TextRun {
        x: reveal.x,
        y: text_y,
        width: reveal.width as i32,
        height: scaled(20.0, s),
        text: "打开文件夹".into(),
        style: TextStyle::UiSemibold,
        align: TextAlign::Center,
        color: TEXT_MUTED,
    });
    let copy_enabled = action_enabled(st, CardAction::Copy);
    texts.push(TextRun {
        x: copy.x,
        y: text_y,
        width: copy.width as i32,
        height: scaled(20.0, s),
        text: "复制到剪贴板".into(),
        style: TextStyle::UiSemibold,
        align: TextAlign::Center,
        color: if copy_enabled {
            WHITE
        } else {
            TOOLBAR_ICON_DISABLED
        },
    });
    unsafe {
        let saved = SaveDC(hdc);
        let _ = SetViewportOrgEx(hdc, 0, bar_top(st), None);
        blit_surface_with_texts(hdc, w, bar_h, &st.bar_bgra, &st.fonts, &texts);
        let _ = RestoreDC(hdc, saved);
    }
}

fn invalidate_rect(hwnd: HWND, rect: PhysicalRect) {
    let rc = RECT {
        left: rect.x,
        top: rect.y,
        right: rect.right(),
        bottom: rect.bottom(),
    };
    unsafe {
        let _ = InvalidateRect(hwnd, Some(&rc), false);
    }
}

fn invalidate_stage(hwnd: HWND) {
    ACTIVE_CARD.with(|slot| {
        if let Some(st) = slot.borrow().as_ref() {
            invalidate_rect(hwnd, stage_rect(st));
        }
    });
}

fn invalidate_timeline(hwnd: HWND) {
    ACTIVE_CARD.with(|slot| {
        if let Some(st) = slot.borrow().as_ref() {
            invalidate_rect(hwnd, timeline_rect(st));
        }
    });
}

fn invalidate_bar(hwnd: HWND) {
    ACTIVE_CARD.with(|slot| {
        if let Some(st) = slot.borrow().as_ref() {
            invalidate_rect(hwnd, bar_client_rect(st));
        }
    });
}

fn invalidate_all(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn toggle_playback(st: &mut CardState) -> Option<PathBuf> {
    if let Some(session) = st.session.as_mut() {
        if session.is_playing() {
            session.pause();
            st.was_playing = false;
        } else {
            match session.play() {
                Ok(()) => {
                    st.was_playing = session.is_playing();
                }
                Err(err) => {
                    show_message_for_window(st.hwnd, format!("播放失败：{err}"), ToastTone::Error);
                }
            }
        }
        None
    } else {
        // 没有内置预览时保持原有行为：交给系统播放器。
        Some(st.path.clone())
    }
}

fn seek_to(st: &mut CardState, target_ms: u64) {
    let Some(session) = st.session.as_mut() else {
        return;
    };
    let target = target_ms.min(st.duration_ms);
    // 拖动时每秒可触发数十次定位，同步等待会卡住消息循环，因此只登记异步定位；
    // 真实位置由定时器轮询 `position_ms` 回填。
    session.request_seek(target);
    st.position_ms = target;
    st.last_timer_pos = target;
}

fn start_clip_export(st: &mut CardState) {
    if !clip_export_enabled(
        st.is_mp4,
        st.session.is_some(),
        st.export.is_some(),
        valid_clip_range(st.in_ms, st.out_ms, st.duration_ms),
    ) {
        let hint = disabled_hint(st, CardAction::SaveClip).unwrap_or("当前状态不能导出剪辑");
        show_message_for_window(st.hwnd, hint.into(), ToastTone::Info);
        return;
    }

    let output = clip_output_path(&st.path);
    let request = TrimRequest {
        input: st.path.clone(),
        output: output.clone(),
        in_ms: st.in_ms,
        out_ms: st.out_ms,
    };
    let hwnd_raw = st.hwnd.0 as isize;
    let cancel = Arc::new(AtomicBool::new(false));
    let outcome: Arc<Mutex<Option<Result<PathBuf, String>>>> = Arc::new(Mutex::new(None));
    let cancel_worker = Arc::clone(&cancel);
    let outcome_worker = Arc::clone(&outcome);
    let output_worker = output.clone();
    let resume_playback = st.session.as_ref().is_some_and(|s| s.is_playing());
    if let Some(session) = st.session.as_mut() {
        session.pause();
    }
    st.was_playing = false;

    let worker = thread::Builder::new()
        .name("pureshot-clip-export".into())
        .spawn(move || {
            let mut last_percent = u32::MAX;
            let result = export_trim(&request, &mut |progress| {
                let percent = progress_percent(progress.done_ms, progress.total_ms);
                if percent != last_percent {
                    last_percent = percent;
                    unsafe {
                        let _ = PostMessageW(
                            HWND(hwnd_raw as *mut _),
                            WM_APP_CLIP_PROGRESS,
                            WPARAM(percent as usize),
                            LPARAM(0),
                        );
                    }
                }
                !cancel_worker.load(Ordering::Relaxed)
            });
            let value = match result {
                Ok(()) => Ok(output_worker),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                    Err("已取消导出".to_string())
                }
                Err(err) => Err(format!("导出失败：{err}")),
            };
            if let Ok(mut slot) = outcome_worker.lock() {
                *slot = Some(value);
            }
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_APP_CLIP_DONE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });

    match worker {
        Ok(worker) => {
            st.export = Some(ClipExport {
                cancel,
                outcome,
                worker: Some(worker),
                progress: 0,
                resume_playback,
            });
        }
        Err(err) => {
            show_message_for_window(
                st.hwnd,
                format!("无法启动导出线程：{err}"),
                ToastTone::Error,
            );
            if resume_playback {
                if let Some(session) = st.session.as_mut() {
                    let _ = session.play();
                }
            }
        }
    }
}

fn finish_clip_export(st: &mut CardState) {
    let Some(mut export) = st.export.take() else {
        return;
    };
    if let Some(worker) = export.worker.take() {
        let _ = worker.join();
    }
    let outcome = export.outcome.lock().ok().and_then(|mut slot| slot.take());
    match outcome {
        Some(Ok(path)) => {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            show_message_for_window(st.hwnd, format!("已保存剪辑：{name}"), ToastTone::Success);
        }
        Some(Err(message)) => {
            show_message_for_window(st.hwnd, message, ToastTone::Error);
        }
        None => {
            show_message_for_window(st.hwnd, "导出已结束".into(), ToastTone::Info);
        }
    }
    if export.resume_playback {
        if let Some(session) = st.session.as_mut() {
            if session.play().is_ok() {
                st.was_playing = session.is_playing();
            }
        }
    }
}

fn handle_click(hwnd: HWND, pt: PhysicalPoint) {
    // 时间轴优先：点击 / 开始拖动。
    let started_scrub = ACTIVE_CARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(st) = slot.as_mut() else {
            return false;
        };
        if !can_scrub(st) || !track_hit_rect(st).contains(pt) {
            return false;
        }
        let track = track_local_rect(st);
        let target = timeline_ms_for_x(pt.x, track.x, track.width as i32, st.duration_ms);
        st.scrubbing = true;
        st.scrub_resume = st.session.as_ref().is_some_and(|s| s.is_playing());
        if let Some(session) = st.session.as_mut() {
            session.pause();
        }
        st.was_playing = false;
        seek_to(st, target);
        st.last_scrub_seek = Some(Instant::now());
        true
    });
    if started_scrub {
        // 捕获同样放在借用外：避免重入消息处理时撞上未释放的借用。
        unsafe {
            SetCapture(hwnd);
        }
        invalidate_timeline(hwnd);
        invalidate_bar(hwnd);
        invalidate_stage(hwnd);
        return;
    }

    let action = ACTIVE_CARD.with(|slot| slot.borrow().as_ref().and_then(|st| hit_test(st, pt)));
    let Some(action) = action else {
        return;
    };

    let mut external: Option<PathBuf> = None;
    let mut reveal: Option<PathBuf> = None;
    let mut copy: Option<PathBuf> = None;
    let mut changed = false;

    ACTIVE_CARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(st) = slot.as_mut() else {
            return;
        };
        if !action_enabled(st, action) {
            if let Some(hint) = disabled_hint(st, action) {
                show_message_for_window(hwnd, hint.into(), ToastTone::Info);
            }
            return;
        }
        match action {
            CardAction::Play => {
                external = toggle_playback(st);
                changed = true;
            }
            CardAction::SetIn | CardAction::SetOut | CardAction::ResetRange => {
                apply_range_action(st, action);
                changed = true;
            }
            CardAction::SaveClip => {
                start_clip_export(st);
                changed = true;
            }
            CardAction::CancelExport => {
                if let Some(export) = &st.export {
                    export.cancel.store(true, Ordering::Relaxed);
                }
                show_message_for_window(hwnd, "正在取消导出…".into(), ToastTone::Info);
                changed = true;
            }
            CardAction::Reveal => reveal = Some(st.path.clone()),
            CardAction::Copy => copy = Some(st.path.clone()),
            CardAction::Timeline => {}
        }
    });

    if changed {
        invalidate_all(hwnd);
    }
    if let Some(path) = reveal {
        reveal_in_explorer(&path);
    }
    if let Some(path) = copy {
        if copy_file_to_clipboard(hwnd, &path) {
            close_card();
            // 窗口已销毁，改按鼠标所在屏幕定位。
            crate::toast::show_message("已复制到剪贴板".into(), crate::toast::ToastTone::Success);
        } else {
            show_message_for_window(
                hwnd,
                "复制失败，请用「打开文件夹」".into(),
                ToastTone::Error,
            );
        }
    }
    if let Some(path) = external {
        play_external(&path);
    }
}

/// 空格：暂停 / 播放（与播放圆钮一致；无预览时不做任何事，避免意外打开外部播放器）。
fn toggle_playback_shortcut(hwnd: HWND) {
    let mut changed = false;
    ACTIVE_CARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(st) = slot.as_mut() else {
            return;
        };
        if st.session.is_none() || st.export.is_some() {
            return;
        }
        let playing = st.session.as_ref().is_some_and(|s| s.is_playing());
        if let Some(session) = st.session.as_mut() {
            if playing {
                session.pause();
            } else if session.play().is_err() {
                return;
            }
        }
        st.was_playing = !playing;
        changed = true;
    });
    if changed {
        invalidate_bar(hwnd);
        invalidate_timeline(hwnd);
    }
}

/// 左 / 右方向键：相对当前位置跳转（非阻塞 seek，按住可连续跳）。
fn seek_shortcut(hwnd: HWND, delta_ms: i64) {
    let mut changed = false;
    ACTIVE_CARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(st) = slot.as_mut() else {
            return;
        };
        if !can_scrub(st) {
            return;
        }
        let target = (st.position_ms as i64 + delta_ms).clamp(0, st.duration_ms as i64) as u64;
        if target == st.position_ms {
            return;
        }
        seek_to(st, target);
        changed = true;
    });
    if changed {
        invalidate_stage(hwnd);
        invalidate_timeline(hwnd);
    }
}

/// I / O：以当前播放位置设为入点 / 出点（按钮之外的键盘入口）。
fn range_shortcut(hwnd: HWND, action: CardAction) {
    let mut changed = false;
    ACTIVE_CARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(st) = slot.as_mut() else {
            return;
        };
        if !action_enabled(st, action) {
            return;
        }
        apply_range_action(st, action);
        changed = true;
    });
    if changed {
        invalidate_timeline(hwnd);
        invalidate_bar(hwnd);
    }
}

fn handle_mouse_move(hwnd: HWND, pt: PhysicalPoint) {
    let mut changed = false;
    ACTIVE_CARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(st) = slot.as_mut() else {
            return;
        };
        if !st.tracking {
            track_mouse_leave(hwnd);
            st.tracking = true;
        }
        if st.scrubbing {
            let track = track_local_rect(st);
            let target = timeline_ms_for_x(pt.x, track.x, track.width as i32, st.duration_ms);
            let due = st
                .last_scrub_seek
                .is_none_or(|last| last.elapsed() >= SCRUB_INTERVAL);
            if due && target != st.position_ms {
                seek_to(st, target);
                st.last_scrub_seek = Some(Instant::now());
                changed = true;
            }
            return;
        }
        let hit = if can_scrub(st) && track_hit_rect(st).contains(pt) {
            Some(CardAction::Timeline)
        } else {
            hit_test(st, pt).filter(|action| action_enabled(st, *action))
        };
        if st.hovered != hit {
            st.hovered = hit;
            changed = true;
        }
    });
    if changed {
        invalidate_bar(hwnd);
        invalidate_timeline(hwnd);
    }
}

fn finish_scrub(hwnd: HWND, point: Option<PhysicalPoint>) {
    let released = ACTIVE_CARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(st) = slot.as_mut() else {
            return false;
        };
        if !st.scrubbing {
            return false;
        }
        if let Some(pt) = point {
            let track = track_local_rect(st);
            let target = timeline_ms_for_x(pt.x, track.x, track.width as i32, st.duration_ms);
            seek_to(st, target);
        }
        st.scrubbing = false;
        let resume_playback = st.scrub_resume;
        st.scrub_resume = false;
        st.last_scrub_seek = None;
        if resume_playback {
            if let Some(session) = st.session.as_mut() {
                let _ = session.play();
            }
            st.was_playing = st.session.as_ref().is_some_and(|s| s.is_playing());
        }
        true
    });
    // ReleaseCapture 会同步重入窗口过程（WM_CAPTURECHANGED），必须在借用结束后调用，
    // 否则 WM_CAPTURECHANGED 里的 `slot.borrow()` 会撞上未释放的 `borrow_mut`（RefCell panic）。
    if released {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
    invalidate_timeline(hwnd);
    invalidate_bar(hwnd);
    invalidate_stage(hwnd);
}

fn on_timer(hwnd: HWND) {
    let mut stop_session: Option<String> = None;
    let mut stage_changed = false;
    let mut timeline_changed = false;
    let mut bar_changed = false;

    ACTIVE_CARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(st) = slot.as_mut() else {
            return;
        };
        if st.session.is_none() {
            unsafe {
                let _ = KillTimer(hwnd, TIMER_PLAYBACK);
            }
            return;
        }

        let mut new_frame: Option<(u32, u32, Vec<u8>)> = None;
        let mut position = st.position_ms;
        let mut playing = st.was_playing;
        if let Some(session) = st.session.as_mut() {
            match session.next_frame() {
                Ok(Some(frame)) => {
                    new_frame = Some((frame.width, frame.height, frame.bgra));
                }
                Ok(None) => {}
                Err(err) => stop_session = Some(format!("预览已停止：{err}")),
            }
            if stop_session.is_none() {
                position = session.position_ms().min(st.duration_ms);
                playing = session.is_playing();
            }
        }

        if let Some((width, height, bgra)) = new_frame {
            if ensure_frame_dib(st, width, height) {
                if let Some(dib) = st.frame_dib.as_mut() {
                    dib.copy_bgra(&bgra);
                }
                st.frame_seq = st.frame_seq.wrapping_add(1);
                stage_changed = true;
            }
        }
        if stop_session.is_none() {
            if position != st.last_timer_pos {
                st.position_ms = position;
                st.last_timer_pos = position;
                timeline_changed = true;
            }
            if playing != st.was_playing {
                st.was_playing = playing;
                timeline_changed = true;
                bar_changed = true;
            }
        }
    });

    if let Some(message) = stop_session {
        ACTIVE_CARD.with(|slot| {
            let mut slot = slot.borrow_mut();
            if let Some(st) = slot.as_mut() {
                st.session = None;
                st.was_playing = false;
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_PLAYBACK);
                }
            }
        });
        show_message_for_window(hwnd, message, ToastTone::Info);
        invalidate_all(hwnd);
        return;
    }
    if stage_changed {
        invalidate_stage(hwnd);
    }
    if timeline_changed {
        invalidate_timeline(hwnd);
    }
    if bar_changed {
        invalidate_bar(hwnd);
    }
}

/// 窗口过程入口：在函数体内捕获 panic。
///
/// `extern "system"` 边界不允许 unwinding，未捕获的 panic 会直接终止进程（表现为闪退）。
/// 这里兜住绘制/播放状态机中的意外 panic：记录到 `error.log`，本次消息回落到默认处理，
/// 窗口保持可用而不是整程序退出。
unsafe extern "system" fn card_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        card_wnd_proc_inner(hwnd, msg, wparam, lparam)
    })) {
        Ok(result) => result,
        Err(_) => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn card_wnd_proc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let paint = ps.rcPaint;
            ACTIVE_CARD.with(|slot| {
                let mut slot = slot.borrow_mut();
                let Some(st) = slot.as_mut() else {
                    return;
                };
                let intersects = |rect: PhysicalRect| {
                    paint.left < rect.right()
                        && paint.right > rect.x
                        && paint.top < rect.bottom()
                        && paint.bottom > rect.y
                };
                // rcPaint 是唯一可信的脏区来源：窗口被遮挡后恢复时也能整块重绘。
                if intersects(stage_rect(st)) {
                    paint_stage(st, hdc);
                }
                if intersects(timeline_rect(st)) {
                    render_timeline(st, hdc);
                }
                if intersects(bar_client_rect(st)) {
                    render_bar(st, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as i32;
            let h = ((lparam.0) >> 16) as i32;
            if w > 0 && h > 0 {
                ACTIVE_CARD.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    if let Some(st) = slot.as_mut() {
                        st.width = w;
                        st.height = h;
                    }
                });
                let _ = InvalidateRect(hwnd, None, false);
                // 拖动边框会连续触发 WM_SIZE：等尺寸稳定 350ms 后再决定是否按新宽度重开预览。
                unsafe {
                    SetTimer(hwnd, TIMER_PREVIEW_RESIZE, PREVIEW_RESIZE_DELAY_MS, None);
                }
                let _ = DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            handle_mouse_move(hwnd, mouse_point(lparam));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = ACTIVE_CARD.with(|slot| {
                let mut slot = slot.borrow_mut();
                let Some(st) = slot.as_mut() else {
                    return false;
                };
                st.tracking = false;
                let had = st.hovered.is_some();
                st.hovered = None;
                had
            });
            if changed {
                invalidate_bar(hwnd);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let over = ACTIVE_CARD.with(|slot| {
                let slot = slot.borrow();
                slot.as_ref().is_some_and(|st| {
                    st.scrubbing || st.hovered.is_some_and(|action| action_enabled(st, action))
                })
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
            handle_click(hwnd, mouse_point(lparam));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if ACTIVE_CARD.with(|slot| slot.borrow().as_ref().is_some_and(|st| st.scrubbing)) {
                finish_scrub(hwnd, Some(mouse_point(lparam)));
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if ACTIVE_CARD.with(|slot| slot.borrow().as_ref().is_some_and(|st| st.scrubbing)) {
                finish_scrub(hwnd, None);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_PLAYBACK => {
            on_timer(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_PREVIEW_RESIZE => {
            unsafe {
                let _ = KillTimer(hwnd, TIMER_PREVIEW_RESIZE);
            }
            ACTIVE_CARD.with(|slot| {
                let mut slot = slot.borrow_mut();
                if let Some(st) = slot.as_mut() {
                    maybe_reopen_preview(st);
                }
            });
            LRESULT(0)
        }
        WM_APP_PREVIEW_READY => {
            ACTIVE_CARD.with(|slot| {
                let mut slot = slot.borrow_mut();
                if let Some(st) = slot.as_mut() {
                    adopt_preview_result(st);
                }
            });
            invalidate_all(hwnd);
            LRESULT(0)
        }
        WM_APP_CLIP_PROGRESS => {
            let percent = wparam.0 as u32;
            ACTIVE_CARD.with(|slot| {
                let mut slot = slot.borrow_mut();
                if let Some(st) = slot.as_mut() {
                    if let Some(export) = st.export.as_mut() {
                        export.progress = percent.min(100);
                    }
                }
            });
            invalidate_timeline(hwnd);
            invalidate_bar(hwnd);
            LRESULT(0)
        }
        WM_APP_CLIP_DONE => {
            ACTIVE_CARD.with(|slot| {
                let mut slot = slot.borrow_mut();
                if let Some(st) = slot.as_mut() {
                    finish_clip_export(st);
                }
            });
            invalidate_all(hwnd);
            LRESULT(0)
        }
        // 键盘快捷键（仅窗口聚焦时生效，不装全局钩子）：
        // 空格 播放/暂停、左右键 ±5 秒、I/O 设入/出点、Esc 关闭。
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            // bit 30 表示按键自动重复：播放切换与入出点只响应首次按下，
            // 方向键允许重复以支持按住连续跳转。
            let repeat = lparam.0 & (1isize << 30) != 0;
            match vk {
                v if v == VK_ESCAPE.0 => close_card(),
                v if v == VK_SPACE.0 => {
                    if !repeat {
                        toggle_playback_shortcut(hwnd);
                    }
                }
                v if v == VK_LEFT.0 => seek_shortcut(hwnd, -KEY_SEEK_STEP_MS),
                v if v == VK_RIGHT.0 => seek_shortcut(hwnd, KEY_SEEK_STEP_MS),
                v if v == VK_I.0 => {
                    if !repeat {
                        range_shortcut(hwnd, CardAction::SetIn);
                    }
                }
                v if v == VK_O.0 => {
                    if !repeat {
                        range_shortcut(hwnd, CardAction::SetOut);
                    }
                }
                _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            close_card();
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_x_and_ms_round_trip_and_clamp() {
        let (x, w, duration) = (100, 800, 10_000u64);
        assert_eq!(timeline_x_for_ms(0, x, w, duration), 100);
        assert_eq!(timeline_x_for_ms(duration, x, w, duration), 900);
        // 越界夹取。
        assert_eq!(timeline_x_for_ms(duration + 5000, x, w, duration), 900);
        assert_eq!(timeline_ms_for_x(0, x, w, duration), 0);
        assert_eq!(timeline_ms_for_x(90, x, w, duration), 0);
        assert_eq!(timeline_ms_for_x(1000, x, w, duration), 10_000);
        assert_eq!(timeline_ms_for_x(500, x, w, duration), 5_000);
        // 拖动越界：左右都夹在有效区间内。
        assert_eq!(timeline_ms_for_x(-500, x, w, duration), 0);
        assert_eq!(timeline_ms_for_x(9999, x, w, duration), 10_000);
        // 空轨道 / 零时长不除零。
        assert_eq!(timeline_ms_for_x(200, x, 0, duration), 0);
        assert_eq!(timeline_x_for_ms(100, x, 0, duration), x);
        assert_eq!(timeline_ms_for_x(200, x, w, 0), 0);
    }

    #[test]
    fn clip_range_validation_rejects_short_and_reversed_ranges() {
        assert!(valid_clip_range(0, 200, 1000));
        assert!(valid_clip_range(200, 1000, 1000));
        assert!(!valid_clip_range(0, 199, 1000));
        assert!(!valid_clip_range(500, 500, 1000));
        assert!(!valid_clip_range(700, 500, 1000));
        assert!(!valid_clip_range(900, 1100, 1000));
        assert!(!valid_clip_range(0, 500, 400));
    }

    #[test]
    fn progress_percent_is_clamped() {
        assert_eq!(progress_percent(0, 500), 0);
        assert_eq!(progress_percent(250, 500), 50);
        assert_eq!(progress_percent(500, 500), 100);
        assert_eq!(progress_percent(600, 500), 100);
        assert_eq!(progress_percent(0, 0), 100);
    }

    #[test]
    fn clip_export_button_state_is_deterministic() {
        assert!(clip_export_enabled(true, true, false, true));
        assert!(!clip_export_enabled(false, true, false, true));
        assert!(!clip_export_enabled(true, false, false, true));
        assert!(!clip_export_enabled(true, true, true, true));
        assert!(!clip_export_enabled(true, true, false, false));
    }

    #[test]
    fn clip_output_names_avoid_overwriting_source() {
        assert_eq!(clip_output_name("录屏 2026", 1), "录屏 2026-剪辑.mp4");
        assert_eq!(clip_output_name("录屏 2026", 2), "录屏 2026-剪辑-2.mp4");
        assert!(path_is_mp4(Path::new("a.MP4")));
        assert!(!path_is_mp4(Path::new("a.gif")));
    }

    #[test]
    fn timeline_action_buttons_sit_below_track_row() {
        // 三个次级剪辑按钮段必须完全位于轨道行下方（不与拖动热区重叠），
        // 段与段首尾相接组成一个分段控件、不重叠，并保持可点击尺寸。
        let track_row_h = scaled(TIMELINE_TRACK_H, 1.0);
        let timeline_h = scaled(TIMELINE_H, 1.0);
        let group = timeline_action_group_rect(1.0);
        let rects: Vec<PhysicalRect> = (0..3).map(|i| timeline_action_rect_for(1.0, i)).collect();
        for rect in &rects {
            assert!(rect.y >= track_row_h, "按钮必须位于轨道行下方");
            assert!(rect.bottom() <= timeline_h, "按钮必须落在时间轴内");
            assert!(
                rect.width >= 60 && rect.height >= 20,
                "按钮需保持可点击尺寸"
            );
            assert_eq!(rect.y, group.y, "三段必须共享同一行");
        }
        for pair in rects.windows(2) {
            assert!(pair[0].right() <= pair[1].x, "段与段不得重叠");
            assert_eq!(pair[0].right(), pair[1].x, "段与段必须首尾相接");
        }
        assert_eq!(rects[0].x, group.x);
        assert_eq!(rects[2].right(), group.right());
    }

    /// 次级按钮组外观检查（手动执行）：把外框、分隔线与三个图标画到离屏画布并导出 PNG。
    #[test]
    #[ignore]
    fn timeline_range_group_preview_png() {
        let s = 1.0f32;
        let group = timeline_action_group_rect(s);
        let (w, h) = (group.right() as usize + 24, scaled(TIMELINE_H, s) as usize);
        let mut bgra = vec![0u8; w * h * 4];
        {
            let mut surface = Surface::new(w, h, &mut bgra);
            surface.fill_rect(0, 0, w as i32, h as i32, TOOLBAR_BG);
            let radius = (8.0 * s).max(4.0);
            surface.stroke_rounded_rect(group, radius, (1.0 * s).max(1.0), TOOLBAR_BORDER);
            let divider_inset = scaled(6.0, s);
            for seg in timeline_rects_for_test(s).iter().skip(1) {
                surface.fill_rect(
                    seg.x,
                    group.y + divider_inset,
                    (1.0 * s).max(1.0) as i32,
                    group.height as i32 - divider_inset * 2,
                    TOOLBAR_BORDER,
                );
            }
            for (index, icon) in [
                RangeIcon::Expand,
                RangeIcon::BracketLeft,
                RangeIcon::BracketRight,
            ]
            .iter()
            .enumerate()
            {
                let seg = timeline_action_rect_for(s, index as i32);
                let size = scaled(12.0, s).max(8);
                let x = seg.x + scaled(12.0, s);
                let y = seg.y + (seg.height as i32 - size) / 2;
                draw_range_icon(&mut surface, *icon, x, y, size, TEXT_MUTED);
            }
        }
        let out = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp")
            .join("frames");
        std::fs::create_dir_all(&out).expect("create out dir");
        write_test_png(
            &out.join("timeline-range-group.png"),
            w as u32,
            h as u32,
            &bgra,
        );
        // 放大 3× 便于肉眼检查图标形状（最近邻）。
        let big_w = w * 3;
        let big_h = h * 3;
        let mut big = vec![0u8; big_w * big_h * 4];
        for y in 0..big_h {
            for x in 0..big_w {
                let src = ((y / 3) * w + x / 3) * 4;
                let dst = (y * big_w + x) * 4;
                big[dst..dst + 4].copy_from_slice(&bgra[src..src + 4]);
            }
        }
        write_test_png(
            &out.join("timeline-range-group-3x.png"),
            big_w as u32,
            big_h as u32,
            &big,
        );
        println!("wrote {}", out.display());
    }

    fn timeline_rects_for_test(scale: f32) -> [PhysicalRect; 3] {
        [
            timeline_action_rect_for(scale, 0),
            timeline_action_rect_for(scale, 1),
            timeline_action_rect_for(scale, 2),
        ]
    }

    #[test]
    fn initial_and_desired_decode_widths() {
        // 首次打开：不小于超采样宽度。
        assert_eq!(initial_preview_width_for_stage(1660), 2560);
        assert_eq!(initial_preview_width_for_stage(500), 2560);
        assert_eq!(initial_preview_width_for_stage(3800), 3800);

        // 全屏 4K 源：高度受限，显示宽约 3310 → 解码精确对齐（呈现层 1:1 拷贝）。
        let full = PhysicalRect::new(0, 0, 3800, 1800);
        assert_eq!(desired_decode_width(full, 3840, 2088), 3310);
        // 默认窗口：显示宽 1660 < 2560 → 保持超采样，由呈现层面积平均缩小。
        let normal = PhysicalRect::new(0, 0, 1660, 900);
        assert_eq!(desired_decode_width(normal, 3840, 2088), 2560);
    }

    #[test]
    fn near_copy_uses_nearest_neighbor_for_tiny_differences() {
        // 200×2 → 199×2（99.5%）：逐像素最近邻，不做平均。
        let (sw, sh) = (200usize, 2usize);
        let mut src = vec![0u8; sw * sh * 4];
        for y in 0..sh {
            for x in 0..sw {
                let i = (y * sw + x) * 4;
                src[i] = x as u8;
                src[i + 3] = 255;
            }
        }
        let dw = 199usize;
        let mut out = vec![0u8; dw * sh * 4];
        let mut target = StageTarget {
            pixels: &mut out,
            stride_px: dw,
            x: 0,
            y: 0,
        };
        resample_box_into(&src, sw, sh, dw, sh, &mut target);
        // 最近邻：sx = x*200/199 == x（x < 199），取值原样，不被平均。
        assert_eq!(out[0], 0);
        assert_eq!(out[100 * 4], 100);
        assert_eq!(out[198 * 4], 198);
    }

    #[test]
    fn resample_box_averages_covered_source_pixels() {
        // 4×2 源，列亮度 0/10/20/30，两行相同；缩到 2×1 后应为两列各自平均。
        let mut src = vec![0u8; 4 * 2 * 4];
        for y in 0..2usize {
            for x in 0..4usize {
                let i = (y * 4 + x) * 4;
                src[i] = (x as u8) * 10;
                src[i + 1] = 100;
                src[i + 2] = 200;
                src[i + 3] = 128;
            }
        }
        let out = resample_bgra(&src, 4, 2, 2, 1);
        // 左目标像素覆盖列 0..2 → (0+10)/2；右目标覆盖列 2..4 → (20+30)/2。
        assert_eq!(out[0], 5);
        assert_eq!(out[4], 25);
        assert_eq!(out[1], 100);
        assert_eq!(out[2], 200);
        assert_eq!(out[3], 255, "重采样输出必须是不透明像素");
    }

    #[test]
    fn resample_box_writes_only_inside_rect_with_stride() {
        // 2×2 均匀源缩到 1×1，写入 4×3 缓冲的 (1,1)；其余像素保持哨兵值。
        let src = vec![7u8; 2 * 2 * 4];
        let mut out = vec![0xABu8; 4 * 3 * 4];
        let mut target = StageTarget {
            pixels: &mut out,
            stride_px: 4,
            x: 1,
            y: 1,
        };
        resample_box_into(&src, 2, 2, 1, 1, &mut target);
        let idx = |x: usize, y: usize| (y * 4 + x) * 4;
        assert_eq!(out[idx(1, 1)], 7);
        assert_eq!(out[idx(1, 1) + 3], 255);
        for (x, y) in [(0, 0), (2, 1), (1, 2), (3, 2)] {
            assert_eq!(out[idx(x, y)], 0xAB, "({x},{y}) 不应被写入");
        }
    }

    #[test]
    fn resample_box_identity_copy_preserves_pixels() {
        // 尺寸相同：逐像素原样拷贝（含非零偏移与跨步）。
        let src: Vec<u8> = (0..(3 * 2 * 4) as u8).collect();
        let mut out = vec![0u8; 5 * 3 * 4];
        let mut target = StageTarget {
            pixels: &mut out,
            stride_px: 5,
            x: 1,
            y: 1,
        };
        resample_box_into(&src, 3, 2, 3, 2, &mut target);
        for y in 0..2 {
            let s = y * 3 * 4;
            let d = ((y + 1) * 5 + 1) * 4;
            assert_eq!(&out[d..d + 12], &src[s..s + 12]);
        }
    }

    fn write_test_png(path: &Path, w: u32, h: u32, bgra: &[u8]) {
        let mut rgba = bgra.to_vec();
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let file = std::fs::File::create(path).expect("create png");
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .expect("png header")
            .write_image_data(&rgba)
            .expect("png data");
    }

    /// 用 GDI HALFTONE 把 BGRA 源帧缩到目标尺寸（仅对比诊断用，产品路径走 box filter）。
    fn gdi_halftone_downscale(src: &[u8], sw: i32, sh: i32, dw: i32, dh: i32) -> Option<Vec<u8>> {
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleDC, DeleteDC, GetDC, ReleaseDC, SelectObject, SetBrushOrgEx,
            SetStretchBltMode, HALFTONE,
        };
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(screen);
            if mem.is_invalid() {
                let _ = ReleaseDC(None, screen);
                return None;
            }
            let dst_bmi = top_down_bitmap_info(dw, dh);
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(mem, &dst_bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(mem);
                let _ = ReleaseDC(None, screen);
                return None;
            };
            let old = SelectObject(mem, bitmap);
            let _ = SetStretchBltMode(mem, HALFTONE);
            let _ = SetBrushOrgEx(mem, 0, 0, None);
            let src_bmi = top_down_bitmap_info(sw, sh);
            if !bits.is_null() {
                let _ = StretchDIBits(
                    mem,
                    0,
                    0,
                    dw,
                    dh,
                    0,
                    0,
                    sw,
                    sh,
                    Some(src.as_ptr() as *const std::ffi::c_void),
                    &src_bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
            }
            let out = if bits.is_null() {
                None
            } else {
                Some(std::slice::from_raw_parts(bits as *const u8, (dw * dh * 4) as usize).to_vec())
            };
            let _ = SelectObject(mem, old);
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(mem);
            let _ = ReleaseDC(None, screen);
            out
        }
    }

    /// 性能探针：release 下测面积平均缩小的稳态耗时。
    #[test]
    #[ignore]
    fn resample_timing_probe() {
        let (sw, sh) = (3840usize, 2088usize);
        let src: Vec<u8> = (0..sw * sh * 4).map(|i| (i % 251) as u8).collect();
        for &(dw, dh) in &[(1128usize, 613usize), (1660, 900), (1920, 1044)] {
            let mut out = vec![0u8; dw * dh * 4];
            let mut target = StageTarget {
                pixels: &mut out,
                stride_px: dw,
                x: 0,
                y: 0,
            };
            resample_box_into(&src, sw, sh, dw, dh, &mut target);
            let runs = 5u32;
            let started = std::time::Instant::now();
            for _ in 0..runs {
                let mut target = StageTarget {
                    pixels: &mut out,
                    stride_px: dw,
                    x: 0,
                    y: 0,
                };
                resample_box_into(&src, sw, sh, dw, dh, &mut target);
            }
            println!(
                "{sw}x{sh} -> {dw}x{dh}: {:?}/frame",
                started.elapsed() / runs
            );
        }
    }

    /// 性能探针：模拟播放时 UI 线程每帧的总成本（拷贝、GDI 拉伸、面积平均、贴图）。
    #[test]
    #[ignore]
    fn preview_frame_cost_probe() {
        let (sw, sh) = (3840usize, 2088usize);
        let src: Vec<u8> = (0..sw * sh * 4).map(|i| (i % 251) as u8).collect();

        // 1. next_frame 返回 Vec + copy_bgra：每帧 32MB 分配 + 32MB 拷贝。
        let started = std::time::Instant::now();
        let mut dib = vec![0u8; sw * sh * 4];
        for _ in 0..3 {
            let frame = src.clone();
            dib.copy_from_slice(&frame);
        }
        println!(
            "alloc+copy 32MB x3: {:?} (avg {:?})",
            started.elapsed(),
            started.elapsed() / 3
        );

        // 2. 全屏路径：GDI HALFTONE 3840→3800（离屏 DIB），再贴图 3800×2066。
        let (dw, dh) = (3800usize, 2066usize);
        let runs = 3u32;
        let started = std::time::Instant::now();
        for _ in 0..runs {
            let _ = gdi_halftone_downscale(&src, sw as i32, sh as i32, dw as i32, dh as i32);
        }
        println!(
            "GDI HALFTONE {sw}x{sh}->{dw}x{dh}: {:?}/frame",
            started.elapsed() / runs
        );

        // 3. 默认窗口路径：面积平均 2538→1660（解码 2538，此处按源 4K 计上界）。
        let (dw, dh) = (1660usize, 900usize);
        let mut out = vec![0u8; dw * dh * 4];
        let started = std::time::Instant::now();
        for _ in 0..runs {
            let mut target = StageTarget {
                pixels: &mut out,
                stride_px: dw,
                x: 0,
                y: 0,
            };
            resample_box_into(&src, sw, sh, dw, dh, &mut target);
        }
        println!(
            "box {sw}x{sh}->{dw}x{dh}: {:?}/frame",
            started.elapsed() / runs
        );

        // 4. 单笔贴图成本：把 3800×2066 的 DIB 贴到窗口（用 StretchDIBits 1:1）。
        let (cw, ch) = (3800usize, 2066usize);
        let cache = vec![0u8; cw * ch * 4];
        let bmi = top_down_bitmap_info(cw as i32, ch as i32);
        let screen = unsafe { windows::Win32::Graphics::Gdi::GetDC(None) };
        let mem = unsafe { CreateCompatibleDC(screen) };
        let started = std::time::Instant::now();
        for _ in 0..runs {
            unsafe {
                let _ = StretchDIBits(
                    mem,
                    0,
                    0,
                    cw as i32,
                    ch as i32,
                    0,
                    0,
                    cw as i32,
                    ch as i32,
                    Some(cache.as_ptr() as *const core::ffi::c_void),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
            }
        }
        println!("final blit {cw}x{ch}: {:?}/frame", started.elapsed() / runs);
        unsafe {
            let _ = DeleteDC(mem);
            let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, screen);
        }
    }

    /// 预览清晰度对比（手动执行）：同一帧分别走「MF 预缩」「GDI HALFTONE 缩小」「box filter 缩小」。
    #[test]
    #[ignore]
    fn preview_sharpness_compare() {
        let Ok(src_path) = std::env::var("PURESHOT_DIAG_MP4") else {
            println!("PURESHOT_DIAG_MP4 not set");
            return;
        };
        let src_path = std::path::PathBuf::from(src_path);
        let out = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp")
            .join("frames");
        std::fs::create_dir_all(&out).expect("create out dir");

        let grab = |max_width: Option<u32>| {
            let mut session =
                PlaybackSession::open(&src_path, max_width).expect("open playback session");
            session.seek(10_000).expect("seek");
            session.play().expect("play");
            let frame = loop {
                match session.next_frame() {
                    Ok(Some(frame)) => break frame,
                    Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                    Err(err) => panic!("decode failed: {err}"),
                }
            };
            session.pause();
            frame
        };

        let frame = grab(None);
        let (sw, sh) = (frame.width as usize, frame.height as usize);
        write_test_png(
            &out.join("cmp-source.png"),
            frame.width,
            frame.height,
            &frame.bgra,
        );

        let dw = 1128usize;
        let dh = (sh * dw / sw).max(2);
        if let Some(px) =
            gdi_halftone_downscale(&frame.bgra, sw as i32, sh as i32, dw as i32, dh as i32)
        {
            write_test_png(&out.join("cmp-gdi-halftone.png"), dw as u32, dh as u32, &px);
        }
        let started = Instant::now();
        let boxed = resample_bgra(&frame.bgra, sw, sh, dw, dh);
        println!(
            "box resample {}x{} -> {}x{} took {:?} (debug profile)",
            sw,
            sh,
            dw,
            dh,
            started.elapsed()
        );
        write_test_png(&out.join("cmp-box.png"), dw as u32, dh as u32, &boxed);

        let mf = grab(Some(dw as u32));
        write_test_png(&out.join("cmp-mf.png"), mf.width, mf.height, &mf.bgra);

        // 中间方案对照：再解码一档更低的分辨率后 box 缩到目标宽度。
        for cap in [1920u32] {
            let mid = grab(Some(cap));
            if mid.width as usize <= dw {
                continue;
            }
            let boxed = resample_bgra(&mid.bgra, mid.width as usize, mid.height as usize, dw, dh);
            write_test_png(
                &out.join(format!("cmp-mid{cap}.png")),
                dw as u32,
                dh as u32,
                &boxed,
            );
        }

        // 近 1:1（全屏预览场景，ratio≈0.86）：产品走 GDI HALFTONE，这里与 box 对比质量。
        let near_w = 3300usize;
        let near_h = (sh * near_w / sw).max(2);
        let near_boxed = resample_bgra(&frame.bgra, sw, sh, near_w, near_h);
        write_test_png(
            &out.join("cmp-near-box.png"),
            near_w as u32,
            near_h as u32,
            &near_boxed,
        );
        if let Some(px) = gdi_halftone_downscale(
            &frame.bgra,
            sw as i32,
            sh as i32,
            near_w as i32,
            near_h as i32,
        ) {
            write_test_png(
                &out.join("cmp-near-gdi.png"),
                near_w as u32,
                near_h as u32,
                &px,
            );
        }
        println!("wrote cmp-*.png to {}", out.display());
    }
}
