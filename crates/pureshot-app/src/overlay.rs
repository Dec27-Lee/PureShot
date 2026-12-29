use std::cell::RefCell;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use pureshot_capture::capture_desktop_with_cursor;
use pureshot_core::{
    is_safe_http_url, CapturedFrame, MonitorInfo, PhysicalPoint, PhysicalRect, QrDetection,
    SnapRegion,
};
use pureshot_platform::{
    collect_window_elements, read_clipboard_content, write_text_to_clipboard, ClipboardContent,
    SnapWindow,
};
use pureshot_ui::selection_aspect::AspectRatio;
use tracing::warn;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    GetUpdateRect, InvalidateRect, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::{
    ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow, CFS_POINT, COMPOSITIONFORM,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, RegisterHotKey, ReleaseCapture, SetCapture, SetFocus, UnregisterHotKey,
    HOT_KEY_MODIFIERS, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F2, VK_F5,
    VK_F6, VK_HOME, VK_LEFT, VK_NEXT, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, KillTimer,
    LoadCursorW, PostMessageW, RegisterClassW, SetCursor, SetCursorPos, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, ShowWindow, CS_DBLCLKS, GWLP_USERDATA, HCURSOR, IDC_ARROW,
    IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE,
    IDC_SIZEWE, SW_HIDE, SW_SHOW, WM_CHAR, WM_ERASEBKGND, WM_HOTKEY, WM_IME_STARTCOMPOSITION,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER,
    WM_USER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::canvas::{Annotation, ToolKind};
use crate::color_picker::PickerHit;
use crate::config::{AnnotationPrefs, AppConfig, SelectionPreset};

use crate::render::{render_monitor_incremental, MonitorCache, MonitorRenderState};
use crate::session::{
    opacity_shortcut_delta, ArrowHit, CaptureDoubleClickAction, CaptureMiddleClickAction,
    CaptureOutcome, CaptureSession, DragMode, EscExitGuard, HitTarget, PolylineHit, PresetsHit,
    ResizeHandle, ShapeHit, SizeEditorClickResult, StyleAction, StylePopover, StyleWidget,
    ToolbarAction, ToolbarMenu,
};
use crate::size_editor::SizeEditorHit;
use crate::text::FontSet;

pub const WM_CAPTURE_DONE: u32 = WM_USER + 201;
const WM_SNAP_READY: u32 = WM_USER + 202;
const WM_QR_READY: u32 = WM_USER + 207;
const WM_AUTO_MASK_READY: u32 = WM_USER + 208;
const WM_RECAPTURE_READY: u32 = WM_USER + 209;
const WM_PIXEL_SNAP_READY: u32 = WM_USER + 210;
const HOTKEY_ESC_OVERLAY: i32 = 0x5100;
const TIMER_OVERLAY_HINT: usize = 0x5201;
const RECAPTURE_HIDE_DELAY_MS: u64 = 120;

const OVERLAY_CLASS: PCWSTR = w!("PureShot.OverlayWindow");
static REGISTER_CLASS: Once = Once::new();

struct BackBuffer {
    mem_dc: HDC,
    bitmap: HBITMAP,
    prev: HGDIOBJ,
    bits: *mut u8,
    byte_len: usize,
    width: i32,
    height: i32,
}

impl BackBuffer {
    fn new(width: i32, height: i32) -> Result<Self, windows::core::Error> {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        unsafe {
            let mem_dc = CreateCompatibleDC(HDC::default());
            if mem_dc.is_invalid() {
                return Err(windows::core::Error::from_win32());
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let prev = SelectObject(mem_dc, bitmap);
            Ok(Self {
                mem_dc,
                bitmap,
                prev,
                bits: bits as *mut u8,
                byte_len: (width as usize) * (height as usize) * 4,
                width,
                height,
            })
        }
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.byte_len) }
    }
}

impl Drop for BackBuffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.prev);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

type PendingQrResult = Arc<Mutex<Option<(u64, Vec<QrDetection>)>>>;
/// 一键打码后台识别结果：发起时的选区 + 已合并的全局打码矩形；`Err` 携带可读失败原因。
type PendingAutoMask = Arc<Mutex<Option<(PhysicalRect, Result<Vec<PhysicalRect>, String>)>>>;

struct SharedState {
    controller: HWND,
    session: CaptureSession,
    pin_viewport: Option<PinViewport>,
    windows: Vec<HWND>,
    self_invalidated: Vec<bool>,
    force_full_blit: Vec<bool>,
    render_epoch: u64,
    outcome: Option<CaptureOutcome>,
    auto_translate: bool,
    snap_cancel: Arc<AtomicBool>,
    pending_elements: Arc<Mutex<Option<Vec<Vec<PhysicalRect>>>>>,
    qr_epoch: u64,
    pending_qr: PendingQrResult,
    pending_auto_mask: PendingAutoMask,
    confirm_exit: bool,
    esc_exit_guard: EscExitGuard,
    presets_path: PathBuf,
    capture_cursor: bool,
    recapturing: bool,
    /// 快照代次：重新捕获成功后递增，各窗口据此重建压暗底图缓存并强制全量重绘。
    snapshot_epoch: u64,
    pending_recapture: Arc<Mutex<Option<Result<CapturedFrame, String>>>>,
    pending_pixel_snap: Arc<Mutex<Option<Vec<PhysicalRect>>>>,
}

pub struct PinViewport {
    frame: CapturedFrame,
    screen_rect: PhysicalRect,
}

impl PinViewport {
    pub fn new(mut frame: CapturedFrame, monitor: &MonitorInfo) -> Self {
        let mb = monitor.bounds;
        let scale = monitor.scale_factor().clamp(1.0, 3.0);
        let side = ((16.0 * scale).round() as u32).min(mb.width / 8);
        let top = ((34.0 * scale).round() as u32).min(mb.height / 8);
        let bottom = ((124.0 * scale).round() as u32).min(mb.height / 3);
        let available_w = mb.width - side * 2;
        let available_h = mb.height - top - bottom;
        let width = frame.width().min(available_w);
        let height = frame.height().min(available_h);
        let x = mb.x + (side + (available_w - width) / 2) as i32;
        let y = mb.y + (top + (available_h - height) / 2) as i32;
        frame.bounds.x = x;
        frame.bounds.y = y;
        Self {
            frame,
            screen_rect: PhysicalRect::new(x, y, width, height),
        }
    }

    fn copy_visible_pixels(&self, snapshot: &mut CapturedFrame, visible: PhysicalRect) {
        let source_x = (visible.x - self.frame.bounds.x) as usize * 4;
        let source_y = (visible.y - self.frame.bounds.y) as usize;
        let dest_x = (visible.x - snapshot.bounds.x) as usize * 4;
        let dest_y = (visible.y - snapshot.bounds.y) as usize;
        let source_stride = self.frame.width() as usize * 4;
        let dest_stride = snapshot.width() as usize * 4;
        let row_bytes = visible.width as usize * 4;
        for row in 0..visible.height as usize {
            let src = (source_y + row) * source_stride + source_x;
            let dst = (dest_y + row) * dest_stride + dest_x;
            snapshot.bgra[dst..dst + row_bytes]
                .copy_from_slice(&self.frame.bgra[src..src + row_bytes]);
        }
    }
}

impl SharedState {
    fn finish(&mut self, outcome: CaptureOutcome) {
        if self.outcome.is_none() {
            self.outcome = Some(outcome);
            unsafe {
                let _ = PostMessageW(self.controller, WM_CAPTURE_DONE, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn invalidate_all(&mut self) {
        // 仅标记脏区异步重绘，避免高频鼠标移动期间同步触发 WM_PAINT 造成 RefCell 重入与多余渲染；
        // 同一帧合并多次事件时跳过重复 InvalidateRect，并在外部系统暴露脏区时回退全量 BitBlt。
        self.render_epoch = self.render_epoch.wrapping_add(1);
        for (i, &hwnd) in self.windows.iter().enumerate() {
            if !self.self_invalidated[i] {
                unsafe {
                    let mut existing = RECT::default();
                    if GetUpdateRect(hwnd, Some(&mut existing), false).as_bool() {
                        self.force_full_blit[i] = true;
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
                self.self_invalidated[i] = true;
            }
        }
    }

    /// 在蒙层顶部显示短暂提示，并设置定时器在 `ms` 毫秒后自动清除。
    fn show_hint(&mut self, text: impl Into<String>, ms: u32) {
        self.session.set_overlay_hint(text);
        if let Some(&hwnd) = self.windows.first() {
            unsafe {
                let _ = SetTimer(hwnd, TIMER_OVERLAY_HINT, ms, None);
            }
        }
        self.invalidate_all();
    }

    /// F5 重新捕获底图：隐藏全部蒙层窗口，等待合成器移除后再后台抓屏，
    /// 完成后经 `WM_RECAPTURE_READY` 回主线程替换快照、重建缓存并恢复显示。
    fn schedule_recapture(&mut self) {
        if self.recapturing || self.pin_viewport.is_some() || self.windows.is_empty() {
            return;
        }
        self.recapturing = true;
        self.show_hint("正在重新捕获屏幕…", 1500);
        for &hwnd in &self.windows {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        let monitors = self.session.monitors.clone();
        let draw_cursor = self.capture_cursor;
        let pending = Arc::clone(&self.pending_recapture);
        let cancel = Arc::clone(&self.snap_cancel);
        let notify_raw = self.windows[0].0 as isize;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(RECAPTURE_HIDE_DELAY_MS));
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let result =
                capture_desktop_with_cursor(&monitors, draw_cursor).map_err(|err| err.to_string());
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(mut guard) = pending.lock() {
                *guard = Some(result);
            }
            unsafe {
                let _ = PostMessageW(
                    HWND(notify_raw as *mut _),
                    WM_RECAPTURE_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    fn pin_view_offset(&self) -> PhysicalPoint {
        if let Some((viewport, visible)) = self.pin_viewport.as_ref().zip(self.session.selection) {
            PhysicalPoint::new(
                visible.x - viewport.screen_rect.x,
                visible.y - viewport.screen_rect.y,
            )
        } else {
            PhysicalPoint::default()
        }
    }

    fn scroll_pin_view(&mut self, dx: i32, dy: i32) {
        if self.session.drag != DragMode::Idle || self.session.color_picker.is_some() {
            return;
        }
        let Some((viewport, visible)) = self.pin_viewport.as_ref().zip(self.session.selection)
        else {
            return;
        };
        let target = PhysicalRect::new(
            visible.x.saturating_add(dx),
            visible.y.saturating_add(dy),
            visible.width,
            visible.height,
        )
        .clamp_within(&viewport.frame.bounds);
        if visible == target {
            return;
        }

        // 保留画布坐标，只移动显示器的绘制原点和视口，标注在滚动前后始终指向同一原图像素。
        let (dx, dy) = (target.x - visible.x, target.y - visible.y);
        let session = &mut self.session;
        session.monitors[0].bounds = session.monitors[0].bounds.translated(dx, dy);
        session.snapshot.bounds = session.snapshot.bounds.translated(dx, dy);
        session.selection = Some(target);
        viewport.copy_visible_pixels(&mut session.snapshot, target);
        session.on_mouse_move(PhysicalPoint::new(
            session.cursor.x + dx,
            session.cursor.y + dy,
        ));
        self.invalidate_all();
    }

    /// 选区定型后异步裁剪选区像素并在后台线程扫描二维码，旧请求通过 `qr_epoch` 自动丢弃。
    fn schedule_qr_scan(&mut self) {
        self.qr_epoch = self.qr_epoch.wrapping_add(1);
        self.session.clear_qr();
        if self.session.quick_copy_mode || self.pin_viewport.is_some() || self.windows.is_empty() {
            return;
        }
        let Some(sel) = self.session.selection else {
            return;
        };
        if sel.width < 24 || sel.height < 24 {
            return;
        }
        let Some(cropped) = self.session.snapshot.crop_global(sel) else {
            return;
        };
        let epoch = self.qr_epoch;
        let pending = Arc::clone(&self.pending_qr);
        let cancel = Arc::clone(&self.snap_cancel);
        let notify_raw = self.windows[0].0 as isize;
        std::thread::spawn(move || {
            let results =
                pureshot_ocr::decode_qr_bgra(&cropped.bgra, cropped.width(), cropped.height());
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(mut guard) = pending.lock() {
                *guard = Some((epoch, results));
            }
            unsafe {
                let _ = PostMessageW(
                    HWND(notify_raw as *mut _),
                    WM_QR_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }

    /// 一键打码：消费样式条点击留下的请求，在后台线程用选区原始截图帧做本地 OCR + 二维码识别。
    ///
    /// `session.snapshot` 是合成前的原始像素，因此不会把已有标注当成敏感信息再次打码；
    /// 贴图窗口的帧已包含既有标注，不参与一键打码。识别结果通过 `WM_AUTO_MASK_READY` 回填。
    fn schedule_auto_mask(&mut self) {
        let Some(selection) = self.session.take_auto_mask_request() else {
            return;
        };
        warn!("auto mask requested: selection={selection:?}");
        if self.session.quick_copy_mode || self.pin_viewport.is_some() || self.windows.is_empty() {
            self.session.fail_auto_mask();
            crate::toast::show_message(auto_mask_toast_text(None), crate::toast::ToastTone::Error);
            return;
        }
        let Some(cropped) = self.session.snapshot.crop_global(selection) else {
            self.session.fail_auto_mask();
            crate::toast::show_message(auto_mask_toast_text(None), crate::toast::ToastTone::Error);
            return;
        };
        // 局部坐标以实际裁剪帧为原点（通常等于选区，越界裁剪时以裁剪结果为准）。
        let origin = cropped.bounds;
        let pending = Arc::clone(&self.pending_auto_mask);
        let cancel = Arc::clone(&self.snap_cancel);
        let notify_raw = self.windows[0].0 as isize;
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                recognize_sensitive_regions(&cropped)
                    .map(|local| crate::session::merge_auto_mask_rects(&local, origin))
            }))
            .unwrap_or_else(|_| Err("识别线程异常".into()));
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            match &result {
                Ok(rects) => warn!("auto mask recognized: {} rects", rects.len()),
                Err(reason) => warn!("auto mask recognize failed: {reason}"),
            }
            if let Ok(mut guard) = pending.lock() {
                *guard = Some((selection, result));
            }
            unsafe {
                let _ = PostMessageW(
                    HWND(notify_raw as *mut _),
                    WM_AUTO_MASK_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }
}

/// 本地敏感信息识别：Windows 原生离线 OCR（系统语言 + 英文双引擎）＋二维码解码。
///
/// 全程不联网。中文引擎对中文上下文更稳，英文引擎对数字/邮箱识别更准，两者结果合并去重；
/// 引擎不可用或识别出错时返回可读原因，二维码没有结果只代表画面里没有二维码。
fn recognize_sensitive_regions(frame: &CapturedFrame) -> Result<Vec<PhysicalRect>, String> {
    let mut rects: Vec<PhysicalRect> = Vec::new();
    let mut any_engine = false;
    let mut last_error: Option<String> = None;
    for tag in [None, Some("en-US")] {
        let engine = pureshot_ocr::WindowsOcrEngine::new(pureshot_ocr::WindowsOcrConfig {
            language_tag: tag.map(ToOwned::to_owned),
        });
        if !pureshot_ocr::OcrEngine::is_available(&engine) {
            continue;
        }
        any_engine = true;
        match pureshot_ocr::OcrEngine::recognize(&engine, frame) {
            Ok(ocr) => rects.extend(
                pureshot_ocr::detect_sensitive_text(&ocr)
                    .into_iter()
                    .map(|region| region.bounds),
            ),
            Err(err) => last_error = Some(format!("OCR 识别失败：{err}")),
        }
    }
    if !any_engine {
        return Err("系统 OCR 不可用，请安装系统 OCR 语言包".into());
    }
    if rects.is_empty() {
        if let Some(err) = last_error {
            return Err(err);
        }
    }
    rects.extend(
        pureshot_ocr::decode_qr_bgra_with_bounds(&frame.bgra, frame.width(), frame.height())
            .into_iter()
            .map(|(_, bounds)| bounds),
    );
    Ok(rects)
}

/// 一键打码结果文案：成功按合并后的打码区数量计数，无命中与失败分别提示。
fn auto_mask_toast_text(added: Option<usize>) -> String {
    match added {
        Some(0) => "未识别到敏感信息".into(),
        Some(count) => format!("已隐藏 {count} 处敏感信息"),
        None => "识别失败，请重试".into(),
    }
}

struct WindowCtx {
    monitor_index: usize,
    shared: Rc<RefCell<SharedState>>,
    backbuffer: BackBuffer,
    cache: MonitorCache,
    fonts: FontSet,
    render_state: MonitorRenderState,
    last_monitor_bounds: PhysicalRect,
    last_rendered_epoch: u64,
    last_snapshot_epoch: u64,
    presented_once: bool,
}

struct OverlayInner {
    shared: Rc<RefCell<SharedState>>,
    // 使用定长堆切片确保各元素地址稳定，供 Win32 窗口的 GWLP_USERDATA 长期安全引用。
    ctxs: Box<[WindowCtx]>,
}

impl OverlayInner {
    fn destroy_windows(&mut self) {
        self.shared
            .borrow()
            .snap_cancel
            .store(true, Ordering::Relaxed);
        let hwnds = std::mem::take(&mut self.shared.borrow_mut().windows);
        for hwnd in hwnds {
            unsafe {
                let _ = UnregisterHotKey(hwnd, HOTKEY_ESC_OVERLAY);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                // 先立即隐藏再销毁，协助 Win10 DWM 尽快移除全屏蒙层，避免后续长截图首帧抓到残影。
                let _ = ShowWindow(hwnd, SW_HIDE);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

/// 截图蒙层结束后的完整结果；`frame` 为按选区裁剪并合成标注后的成品帧，
/// `raw_snapshot`/`annotations`/`next_step` 为合成前的原始快照与本次标注会话。
pub struct OverlayResult {
    pub frame: CapturedFrame,
    pub outcome: Option<CaptureOutcome>,
    pub prefs: AnnotationPrefs,
    pub raw_snapshot: CapturedFrame,
    pub annotations: Vec<Annotation>,
    pub next_step: u32,
}

/// 截图蒙层启动偏好与初始状态配置。
pub struct OverlayOptions {
    pub show_shortcut_guide: bool,
    pub default_window_snap: bool,
    pub quick_copy_mode: bool,
    pub last_selection: Option<PhysicalRect>,
    pub initial_selection: Option<PhysicalRect>,
    pub annotation_prefs: AnnotationPrefs,
    pub pin_viewport: Option<PinViewport>,
    /// 本次截图「翻译」的初始目标语言（来自设置，工具栏语言下拉可改）。
    pub translate_target_lang: String,
    /// 选区完成后直接打开翻译窗口（全局翻译快捷键使用）。
    pub auto_translate: bool,
    /// 选区宽高比（设置页配置；Shift 临时锁定当前比例）。
    pub selection_aspect: AspectRatio,
    /// 选区完成后直接进行 OCR（OCR 热键使用；与 quick_copy_mode 一起隐藏工具栏）。
    pub auto_ocr_mode: bool,
    /// 截图态双击动作。
    pub double_click_action: CaptureDoubleClickAction,
    /// 截图态中键动作。
    pub middle_click_action: CaptureMiddleClickAction,
}

fn split_snap_windows(windows: Vec<SnapWindow>) -> (Vec<(isize, PhysicalRect)>, Vec<SnapRegion>) {
    windows
        .into_iter()
        .map(|window| {
            (
                (window.hwnd, window.bounds),
                SnapRegion {
                    bounds: window.bounds,
                    elements: window.elements,
                },
            )
        })
        .unzip()
}

/// 为每块显示器独立创建物理像素 1:1 贴合的全屏无边框 Overlay，规避混合 DPI 跨屏模糊与错位。
pub struct ActiveOverlay {
    inner: Option<OverlayInner>,
}

impl ActiveOverlay {
    pub fn start(
        controller: HWND,
        monitors: Vec<MonitorInfo>,
        snapshot: CapturedFrame,
        snap_windows: Vec<SnapWindow>,
        options: OverlayOptions,
    ) -> Result<Self, windows::core::Error> {
        register_overlay_class();

        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }

        let (uia_targets, regions) = split_snap_windows(snap_windows);
        let snap_cancel = Arc::new(AtomicBool::new(false));
        let pending_elements = Arc::new(Mutex::new(None));
        let config = AppConfig::load();

        let mut session = CaptureSession::new(
            snapshot,
            monitors.clone(),
            regions,
            PhysicalPoint::new(cursor.x, cursor.y),
        );
        session.apply_preferences(
            options.show_shortcut_guide,
            options.default_window_snap,
            options.last_selection,
        );
        session.quick_copy_mode = options.quick_copy_mode;
        session.auto_ocr_mode = options.auto_ocr_mode;
        session.selection_aspect = options.selection_aspect;
        session.double_click_action = options.double_click_action;
        session.middle_click_action = options.middle_click_action;
        session.translate_target_lang = options.translate_target_lang;
        session.apply_annotation_prefs(&options.annotation_prefs);
        session.selection_presets = config.selection_presets.clone();
        if let Some(sel) = options.initial_selection {
            session.selection = Some(sel);
            session.hovered_snap = None;
        }
        if let Some(viewport) = &options.pin_viewport {
            session.pin_image_bounds = Some(viewport.frame.bounds);
            session.selection = Some(viewport.screen_rect);
            viewport.copy_visible_pixels(&mut session.snapshot, viewport.screen_rect);
        }

        let pending_pixel_snap = Arc::new(Mutex::new(None));
        let shared = Rc::new(RefCell::new(SharedState {
            controller,
            session,
            pin_viewport: options.pin_viewport,
            windows: Vec::with_capacity(monitors.len()),
            self_invalidated: vec![false; monitors.len()],
            force_full_blit: vec![false; monitors.len()],
            render_epoch: 0,
            outcome: None,
            auto_translate: options.auto_translate,
            snap_cancel: Arc::clone(&snap_cancel),
            pending_elements: Arc::clone(&pending_elements),
            qr_epoch: 0,
            pending_qr: Arc::new(Mutex::new(None)),
            pending_auto_mask: Arc::new(Mutex::new(None)),
            confirm_exit: config.confirm_exit_shortcut,
            esc_exit_guard: EscExitGuard::new(),
            presets_path: AppConfig::config_path(),
            capture_cursor: config.capture_cursor,
            recapturing: false,
            snapshot_epoch: 0,
            pending_recapture: Arc::new(Mutex::new(None)),
            pending_pixel_snap: Arc::clone(&pending_pixel_snap),
        }));
        let smart_pixel_snap = config.smart_pixel_snap;

        let mut ctx_vec = Vec::with_capacity(monitors.len());
        for (idx, monitor) in monitors.iter().enumerate() {
            let b = monitor.bounds;
            let mut backbuffer = BackBuffer::new(b.width as i32, b.height as i32)?;
            let cache = MonitorCache::build(&shared.borrow().session.snapshot, monitor);
            let fonts = FontSet::new(monitor.scale_factor().clamp(1.0, 3.0));
            let mut render_state = MonitorRenderState::default();
            let output = render_monitor_incremental(
                &shared.borrow().session,
                monitor,
                &cache,
                backbuffer.pixels_mut(),
                &mut render_state,
            );
            fonts.draw_runs(backbuffer.mem_dc, &output.texts);
            ctx_vec.push(WindowCtx {
                monitor_index: idx,
                shared: Rc::clone(&shared),
                backbuffer,
                cache,
                fonts,
                render_state,
                last_monitor_bounds: b,
                last_rendered_epoch: 0,
                last_snapshot_epoch: 0,
                presented_once: false,
            });
        }
        let mut ctxs = ctx_vec.into_boxed_slice();

        let hinstance = unsafe { GetModuleHandleW(None)? };
        let mut focus_hwnd = HWND::default();

        for (idx, monitor) in monitors.iter().enumerate() {
            let b = monitor.bounds;
            let ctx_ptr = &mut ctxs[idx] as *mut WindowCtx as isize;
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    OVERLAY_CLASS,
                    w!("PureShot Overlay"),
                    WS_POPUP,
                    b.x,
                    b.y,
                    b.width as i32,
                    b.height as i32,
                    None,
                    None,
                    hinstance,
                    None,
                )?
            };

            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr);
                let _ = ShowWindow(hwnd, SW_SHOW);
            }

            if monitor
                .bounds
                .contains(PhysicalPoint::new(cursor.x, cursor.y))
                || focus_hwnd.0.is_null()
            {
                focus_hwnd = hwnd;
            }
            shared.borrow_mut().windows.push(hwnd);
        }

        if !focus_hwnd.0.is_null() {
            unsafe {
                let _ = RegisterHotKey(
                    focus_hwnd,
                    HOTKEY_ESC_OVERLAY,
                    HOT_KEY_MODIFIERS(0),
                    VK_ESCAPE.0 as u32,
                );
                let _ = SetForegroundWindow(focus_hwnd);
                let _ = SetFocus(focus_hwnd);
            }

            // 后台异步扫描可见窗口的 UIA 控件树，完成后通知主线程刷新最小单元吸附。
            let notify_raw = focus_hwnd.0 as isize;
            if !uia_targets.is_empty() {
                let cancel = Arc::clone(&snap_cancel);
                std::thread::spawn(move || {
                    let elements = collect_window_elements(&uia_targets, &cancel);
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Ok(mut guard) = pending_elements.lock() {
                        *guard = Some(elements);
                    }
                    unsafe {
                        let _ = PostMessageW(
                            HWND(notify_raw as *mut _),
                            WM_SNAP_READY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                });
            }

            // 智能像素吸附兜底：开启后后台检测文本行/图标级视觉区域，不阻塞蒙层启动与交互。
            if smart_pixel_snap && shared.borrow().pin_viewport.is_none() {
                let frame = shared.borrow().session.snapshot.clone();
                let pending = Arc::clone(&pending_pixel_snap);
                let cancel = Arc::clone(&snap_cancel);
                std::thread::spawn(move || {
                    let regions = pureshot_ui::visual_regions::detect_frame_regions(&frame);
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Ok(mut guard) = pending.lock() {
                        *guard = Some(regions);
                    }
                    unsafe {
                        let _ = PostMessageW(
                            HWND(notify_raw as *mut _),
                            WM_PIXEL_SNAP_READY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                });
            }
        }

        if shared.borrow().session.selection.is_some() && shared.borrow().pin_viewport.is_none() {
            shared.borrow_mut().schedule_qr_scan();
        }

        Ok(Self {
            inner: Some(OverlayInner { shared, ctxs }),
        })
    }

    /// 确认复制当前选区（或当前悬停吸附区域 / 全屏）到剪贴板并结束蒙层。
    pub fn confirm_copy(&self) -> bool {
        let Some(inner) = &self.inner else {
            return false;
        };
        let mut shared = inner.shared.borrow_mut();
        if let Some(outcome) = shared.session.confirm_copy() {
            shared.finish(outcome);
            true
        } else {
            false
        }
    }

    /// 结束蒙层并返回完整结果：成品帧、原始快照与本次标注会话（历史可编辑会话使用）。
    pub fn take_result(mut self) -> OverlayResult {
        let mut inner = self.inner.take().expect("active overlay already consumed");
        inner.destroy_windows();
        drop(inner.ctxs);
        let mut state = Rc::try_unwrap(inner.shared)
            .unwrap_or_else(|_| unreachable!("all overlay windows are destroyed"))
            .into_inner();
        let prefs = state.session.export_annotation_prefs();
        let raw_snapshot = state
            .pin_viewport
            .as_ref()
            .map_or_else(|| state.session.snapshot.clone(), |view| view.frame.clone());
        let mut snapshot = state
            .pin_viewport
            .map_or(state.session.snapshot, |view| view.frame);
        snapshot = crate::session::composite_outcome_frame(
            snapshot,
            &mut state.session.canvas,
            &mut state.outcome,
        );
        let annotations = state.session.canvas.items.clone();
        let next_step = state.session.canvas.next_step;
        OverlayResult {
            frame: snapshot,
            outcome: state.outcome,
            prefs,
            raw_snapshot,
            annotations,
            next_step,
        }
    }
}

impl Drop for ActiveOverlay {
    fn drop(&mut self) {
        if let Some(mut inner) = self.inner.take() {
            inner.destroy_windows();
        }
    }
}

fn register_overlay_class() {
    REGISTER_CLASS.call_once(|| unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: OVERLAY_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

// 跨屏拖拽时鼠标捕获窗可能收到负客户区坐标，必须先按 i16 符号扩展再换算为全局坐标。
fn lparam_to_global(ctx: &WindowCtx, lparam: LPARAM) -> PhysicalPoint {
    let lx = (lparam.0 & 0xFFFF) as i16 as i32;
    let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let mb = ctx.shared.borrow().session.monitors[ctx.monitor_index].bounds;
    PhysicalPoint::new(mb.x + lx, mb.y + ly)
}

fn cursor_for_hit(hit: HitTarget) -> PCWSTR {
    match hit {
        HitTarget::Outside => IDC_CROSS,
        HitTarget::Inside => IDC_SIZEALL,
        HitTarget::Handle(ResizeHandle::TopLeft | ResizeHandle::BottomRight) => IDC_SIZENWSE,
        HitTarget::Handle(ResizeHandle::TopRight | ResizeHandle::BottomLeft) => IDC_SIZENESW,
        HitTarget::Handle(ResizeHandle::Top | ResizeHandle::Bottom) => IDC_SIZENS,
        HitTarget::Handle(ResizeHandle::Left | ResizeHandle::Right) => IDC_SIZEWE,
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowCtx;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ctx = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SNAP_READY => {
            let mut state = ctx.shared.borrow_mut();
            let elements = state
                .pending_elements
                .lock()
                .ok()
                .and_then(|mut g| g.take());
            if let Some(elements) = elements {
                state.session.attach_snap_elements(elements);
                state.invalidate_all();
            }
            LRESULT(0)
        }
        WM_PIXEL_SNAP_READY => {
            let mut state = ctx.shared.borrow_mut();
            let regions = state
                .pending_pixel_snap
                .lock()
                .ok()
                .and_then(|mut g| g.take());
            if let Some(regions) = regions {
                state.session.attach_pixel_snap_regions(regions);
                state.invalidate_all();
            }
            LRESULT(0)
        }
        WM_RECAPTURE_READY => {
            let mut state = ctx.shared.borrow_mut();
            let ready = state
                .pending_recapture
                .lock()
                .ok()
                .and_then(|mut g| g.take());
            state.recapturing = false;
            // 先恢复窗口显示，失败时保持原底图继续标注。
            for &w in &state.windows {
                unsafe {
                    let _ = ShowWindow(w, SW_SHOW);
                }
            }
            unsafe {
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(hwnd);
            }
            match ready {
                Some(Ok(frame)) => {
                    state.session.snapshot = frame;
                    state.snapshot_epoch = state.snapshot_epoch.wrapping_add(1);
                    if state.session.selection.is_some() && state.pin_viewport.is_none() {
                        state.schedule_qr_scan();
                    }
                    state.show_hint("已重新捕获屏幕", 1500);
                }
                Some(Err(reason)) => {
                    warn!("recapture desktop failed: {reason}");
                    state.show_hint("重新捕获失败，请重试", 2000);
                }
                None => state.invalidate_all(),
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_OVERLAY_HINT => {
            unsafe {
                let _ = KillTimer(hwnd, TIMER_OVERLAY_HINT);
            }
            let mut state = ctx.shared.borrow_mut();
            state.session.clear_overlay_hint();
            state.invalidate_all();
            LRESULT(0)
        }
        WM_QR_READY => {
            let mut state = ctx.shared.borrow_mut();
            let ready = state.pending_qr.lock().ok().and_then(|mut g| g.take());
            if let Some((epoch, results)) = ready {
                if epoch == state.qr_epoch && state.session.selection.is_some() {
                    state.session.set_qr_results(results);
                    state.invalidate_all();
                }
            }
            LRESULT(0)
        }
        WM_AUTO_MASK_READY => {
            let mut state = ctx.shared.borrow_mut();
            let ready = state
                .pending_auto_mask
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());
            if let Some((selection, result)) = ready {
                if state.session.selection == Some(selection) {
                    let (toast, tone) = match result {
                        Ok(rects) => {
                            let added = state.session.finish_auto_mask(&rects);
                            warn!("auto mask applied: {added} rects");
                            (
                                auto_mask_toast_text(Some(added)),
                                if added > 0 {
                                    crate::toast::ToastTone::Success
                                } else {
                                    crate::toast::ToastTone::Info
                                },
                            )
                        }
                        Err(reason) => {
                            state.session.fail_auto_mask();
                            warn!("auto mask failed: {reason}");
                            (
                                format!("识别失败：{reason}"),
                                crate::toast::ToastTone::Error,
                            )
                        }
                    };
                    crate::toast::show_message(toast, tone);
                } else {
                    // 识别期间选区已改变，局部坐标失效，丢弃结果并恢复按钮状态。
                    warn!("auto mask dropped: selection changed");
                    state.session.fail_auto_mask();
                }
                state.invalidate_all();
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let (was_self, force_full, dirty_rects, full_redraw) = {
                let mut shared = ctx.shared.borrow_mut();
                let idx = ctx.monitor_index;
                let was_self = shared.self_invalidated.get(idx).copied().unwrap_or(false);
                let force_full = shared.force_full_blit.get(idx).copied().unwrap_or(false);
                if let Some(slot) = shared.self_invalidated.get_mut(idx) {
                    *slot = false;
                }
                if let Some(slot) = shared.force_full_blit.get_mut(idx) {
                    *slot = false;
                }
                let snapshot_epoch = shared.snapshot_epoch;
                if ctx.last_snapshot_epoch != snapshot_epoch {
                    let monitor = &shared.session.monitors[idx];
                    ctx.cache = MonitorCache::build(&shared.session.snapshot, monitor);
                    ctx.render_state = MonitorRenderState::default();
                    ctx.last_snapshot_epoch = snapshot_epoch;
                    ctx.last_rendered_epoch = shared.render_epoch.wrapping_sub(1);
                }
                let epoch = shared.render_epoch;
                if ctx.last_rendered_epoch != epoch {
                    let monitor = &shared.session.monitors[idx];
                    if ctx.last_monitor_bounds != monitor.bounds {
                        ctx.render_state = MonitorRenderState::default();
                        ctx.last_monitor_bounds = monitor.bounds;
                    }
                    let output = render_monitor_incremental(
                        &shared.session,
                        monitor,
                        &ctx.cache,
                        ctx.backbuffer.pixels_mut(),
                        &mut ctx.render_state,
                    );
                    ctx.fonts.draw_runs(ctx.backbuffer.mem_dc, &output.texts);
                    ctx.last_rendered_epoch = epoch;
                    (was_self, force_full, output.dirty_rects, output.full_redraw)
                } else {
                    (was_self, force_full, Vec::new(), false)
                }
            };

            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !ctx.presented_once || !was_self || force_full || full_redraw {
                let x = ps.rcPaint.left.clamp(0, ctx.backbuffer.width);
                let y = ps.rcPaint.top.clamp(0, ctx.backbuffer.height);
                let r = ps.rcPaint.right.clamp(x, ctx.backbuffer.width);
                let b = ps.rcPaint.bottom.clamp(y, ctx.backbuffer.height);
                if r > x && b > y {
                    let _ = BitBlt(
                        hdc,
                        x,
                        y,
                        r - x,
                        b - y,
                        ctx.backbuffer.mem_dc,
                        x,
                        y,
                        SRCCOPY,
                    );
                }
            } else {
                for rect in &dirty_rects {
                    let _ = BitBlt(
                        hdc,
                        rect.x,
                        rect.y,
                        rect.width as i32,
                        rect.height as i32,
                        ctx.backbuffer.mem_dc,
                        rect.x,
                        rect.y,
                        SRCCOPY,
                    );
                }
            }
            let _ = EndPaint(hwnd, &ps);
            ctx.presented_once = true;
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let shared = ctx.shared.borrow();
            let offset = shared.pin_view_offset();
            let gp = PhysicalPoint::new(pt.x + offset.x, pt.y + offset.y);
            // 橡皮擦笔刷模式：范围光标由画布自绘（圆环 + 中心准星），隐藏系统十字避免叠加干扰。
            let brush_cursor_hidden = shared.session.brush_cursor_at(gp);
            let cursor_id = if let Some(picker) = &shared.session.color_picker {
                if picker.eyedropper_active {
                    IDC_CROSS
                } else {
                    match picker.hit_test(gp) {
                        Some(PickerHit::TitleBar) => IDC_SIZEALL,
                        Some(PickerHit::SvBox) => IDC_CROSS,
                        Some(PickerHit::ColorInput | PickerHit::AlphaInput) => IDC_IBEAM,
                        Some(
                            PickerHit::CloseBtn
                            | PickerHit::EyedropperBtn
                            | PickerHit::HueTrack
                            | PickerHit::AlphaTrack
                            | PickerHit::FormatBtn
                            | PickerHit::FormatMenuItem(_)
                            | PickerHit::ConfirmBtn
                            | PickerHit::CancelBtn,
                        ) => IDC_HAND,
                        _ => IDC_ARROW,
                    }
                }
            } else if let Some(ed) = &shared.session.size_editor {
                match ed.hit_test(gp) {
                    Some(SizeEditorHit::Field(_)) => IDC_IBEAM,
                    Some(SizeEditorHit::ConfirmBtn) => IDC_HAND,
                    _ => IDC_ARROW,
                }
            } else if shared.session.presets_panel_open {
                match shared.session.hit_presets_panel(gp) {
                    Some(PresetsHit::NameInput) => IDC_IBEAM,
                    Some(PresetsHit::PanelBody) | None => IDC_ARROW,
                    Some(_) => IDC_HAND,
                }
            } else if shared.session.hit_presets_button(gp)
                || shared.session.hit_toolbar(gp).is_some()
                || shared.session.hit_style_bar(gp).is_some()
                || shared.session.hit_size_badge(gp).is_some()
            {
                IDC_HAND
            } else if shared.session.point_in_toolbar_menu(gp) {
                IDC_ARROW
            } else if let Some(hit) = shared
                .session
                .hit_active_shape(gp)
                .or_else(|| shared.session.hit_active_mosaic_rect(gp))
            {
                match hit {
                    ShapeHit::CornerRadius => IDC_HAND,
                    ShapeHit::Handle(h) => cursor_for_hit(HitTarget::Handle(h)),
                    ShapeHit::Inside => IDC_SIZEALL,
                }
            } else if let Some(hit) = shared.session.hit_active_arrow(gp) {
                match hit {
                    ArrowHit::Start | ArrowHit::End | ArrowHit::CurveControl => IDC_HAND,
                    ArrowHit::Shaft => IDC_SIZEALL,
                }
            } else if let Some(hit) = shared.session.hit_active_polyline(gp) {
                match hit {
                    PolylineHit::Vertex(_) | PolylineHit::CurveControl(_) => IDC_HAND,
                    PolylineHit::Segment => IDC_SIZEALL,
                }
            } else if shared.session.label_drag_hover_at(gp) {
                // 标签工具下悬停在已有标签上：提示可整组拖拽，而不是新建十字。
                IDC_SIZEALL
            } else if shared.session.canvas.active_tool == Some(ToolKind::Text)
                && shared.session.hit_test(gp) == HitTarget::Inside
            {
                IDC_IBEAM
            } else if shared.session.canvas.active_tool == Some(ToolKind::Watermark)
                && shared.session.hit_test(gp) == HitTarget::Inside
            {
                IDC_SIZEALL
            } else if shared.session.canvas.active_tool.is_some()
                && shared.session.hit_test(gp) == HitTarget::Inside
            {
                IDC_CROSS
            } else {
                cursor_for_hit(shared.session.hit_test(gp))
            };
            if brush_cursor_hidden {
                // 传 NULL 收起系统光标，由画布自绘的范围指示替代。
                SetCursor(HCURSOR(null_mut()));
            } else if let Ok(cursor) = LoadCursorW(None, cursor_id) {
                SetCursor(cursor);
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let pt = lparam_to_global(ctx, lparam);
            let mut shared = ctx.shared.borrow_mut();
            shared.session.shift_down = GetKeyState(VK_SHIFT.0 as i32) < 0;
            if shared.session.color_picker.is_some() {
                if shared.session.color_picker_left_down(pt) {
                    SetCapture(hwnd);
                }
                let _ = SetFocus(hwnd);
                shared.invalidate_all();
                return LRESULT(0);
            }
            if shared.session.size_editor.is_some() {
                match shared.session.size_editor_left_down(pt) {
                    SizeEditorClickResult::DragText => {
                        SetCapture(hwnd);
                    }
                    SizeEditorClickResult::Confirmed { changed } => {
                        if changed {
                            shared.schedule_qr_scan();
                        }
                    }
                    SizeEditorClickResult::Handled => {}
                }
                let _ = SetFocus(hwnd);
                shared.invalidate_all();
                return LRESULT(0);
            }
            if handle_presets_click(&mut shared, pt) {
                let _ = SetFocus(hwnd);
                return LRESULT(0);
            }
            if shared.session.toolbar_menu != ToolbarMenu::None {
                if let Some(action) = shared.session.hit_toolbar(pt) {
                    execute_toolbar_action(&mut shared, action);
                    return LRESULT(0);
                }
                if shared.session.point_in_toolbar_menu(pt) {
                    return LRESULT(0);
                }
                shared.session.toolbar_menu = ToolbarMenu::None;
            }
            if let Some(action) = shared.session.hit_style_bar(pt) {
                if matches!(action, StyleAction::DragSlider(_)) {
                    SetCapture(hwnd);
                }
                shared.session.trigger_style_action(action, pt);
                shared.schedule_auto_mask();
                shared.invalidate_all();
                return LRESULT(0);
            }
            shared.session.style_popover = StylePopover::None;
            if let Some(action) = shared.session.hit_toolbar(pt) {
                execute_toolbar_action(&mut shared, action);
                return LRESULT(0);
            }
            if let Some(badge_rect) = shared.session.hit_size_badge(pt) {
                shared
                    .session
                    .open_size_editor(badge_rect, crate::text::windows_text_engine());
                let _ = SetFocus(hwnd);
                shared.invalidate_all();
                return LRESULT(0);
            }
            SetCapture(hwnd);
            let _ = SetFocus(hwnd);
            shared.session.on_left_down(pt);
            shared.invalidate_all();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = lparam_to_global(ctx, lparam);
            let shift_down = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let mut shared = ctx.shared.borrow_mut();
            if pt == shared.session.cursor && shift_down == shared.session.shift_down {
                return LRESULT(0);
            }
            shared.session.shift_down = shift_down;
            shared.session.on_mouse_move(pt);
            shared.invalidate_all();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let pt = lparam_to_global(ctx, lparam);
            let _ = ReleaseCapture();
            let mut shared = ctx.shared.borrow_mut();
            if shared.session.size_editor.is_some() {
                shared.session.size_editor_left_up();
                shared.invalidate_all();
                return LRESULT(0);
            }
            let prev_drag = shared.session.drag;
            shared.session.shift_down = GetKeyState(VK_SHIFT.0 as i32) < 0;
            shared.session.on_left_up(pt);
            if let Some(outcome) = shared.session.finish_quick_copy_if_ready() {
                shared.finish(outcome);
                return LRESULT(0);
            }
            if matches!(
                prev_drag,
                DragMode::Creating { .. } | DragMode::Moving { .. } | DragMode::Resizing { .. }
            ) {
                shared.schedule_qr_scan();
            }
            if shared.auto_translate && matches!(prev_drag, DragMode::Creating { .. }) {
                if let Some(rect) = shared.session.selection.filter(|rect| !rect.is_empty()) {
                    let lang = shared.session.translate_target_lang.clone();
                    shared.finish(CaptureOutcome::TranslateImage(rect, lang));
                    return LRESULT(0);
                }
            }
            shared.invalidate_all();
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let pt = lparam_to_global(ctx, lparam);
            let mut shared = ctx.shared.borrow_mut();
            if shared.session.color_picker.is_some() {
                let _ = shared.session.color_picker_left_down(pt);
                shared.invalidate_all();
                return LRESULT(0);
            }
            if shared.session.size_editor.is_some() {
                if let SizeEditorClickResult::Confirmed { changed: true } =
                    shared.session.size_editor_double_click(pt)
                {
                    shared.schedule_qr_scan();
                }
                shared.invalidate_all();
                return LRESULT(0);
            }
            if let Some(outcome) = shared.session.on_double_click(pt) {
                shared.finish(outcome);
            } else {
                shared.invalidate_all();
            }
            LRESULT(0)
        }
        WM_MBUTTONDOWN => {
            let pt = lparam_to_global(ctx, lparam);
            let mut shared = ctx.shared.borrow_mut();
            if let Some(outcome) = shared.session.on_middle_click(pt) {
                shared.finish(outcome);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let mut shared = ctx.shared.borrow_mut();
            if let Some(outcome) = shared.session.on_right_click() {
                shared.finish(outcome);
            } else {
                shared.invalidate_all();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            if delta == 0 {
                return LRESULT(0);
            }
            let mut shared = ctx.shared.borrow_mut();
            let step = delta.signum();
            let ctrl_down = GetKeyState(VK_CONTROL.0 as i32) < 0;
            if shared.session.presets_panel_open {
                return LRESULT(0);
            }
            if shared.pin_viewport.is_some() && shared.session.color_picker.is_none() && !ctrl_down
            {
                let scale = shared.session.monitors[0].scale_factor().clamp(1.0, 3.0);
                let pixels = (delta as f32 * scale * 0.8).round() as i32;
                if msg == WM_MOUSEHWHEEL {
                    shared.scroll_pin_view(pixels, 0);
                } else if GetKeyState(VK_SHIFT.0 as i32) < 0 {
                    shared.scroll_pin_view(-pixels, 0);
                } else {
                    shared.scroll_pin_view(0, -pixels);
                }
            } else if msg == WM_MOUSEWHEEL && shared.session.handle_wheel(step) {
                shared.invalidate_all();
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            // 将中文输入法候选框定位到当前文字标注光标或水印文字输入框下方。
            let shared = ctx.shared.borrow();
            let mb = shared.session.monitors[ctx.monitor_index].bounds;
            let ime_pos = if let Some(edit) = &shared.session.canvas.editing_text {
                Some(POINT {
                    x: edit.pos().x - mb.x,
                    y: edit.pos().y - mb.y + edit.font_size() as i32 + 4,
                })
            } else if let Some(edit) = &shared.session.canvas.label_edit {
                Some(POINT {
                    x: edit.dot().x - mb.x + 18,
                    y: edit.dot().y - mb.y + edit.font_px() as i32 + 20,
                })
            } else if shared.session.canvas.editing_watermark {
                shared.session.style_bar_layout().and_then(|bar| {
                    bar.items
                        .iter()
                        .find(|it| it.widget == StyleWidget::WatermarkTextPill)
                        .map(|it| POINT {
                            x: it.rect.x - mb.x,
                            y: it.rect.bottom() - mb.y + 4,
                        })
                })
            } else {
                None
            };
            if let Some(pos) = ime_pos {
                let himc = ImmGetContext(hwnd);
                if !himc.0.is_null() {
                    let cf = COMPOSITIONFORM {
                        dwStyle: CFS_POINT,
                        ptCurrentPos: pos,
                        ..Default::default()
                    };
                    let _ = ImmSetCompositionWindow(himc, &cf);
                    let _ = ImmReleaseContext(hwnd, himc);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                let mut shared = ctx.shared.borrow_mut();
                if let Some(picker) = shared.session.color_picker.as_mut() {
                    if !picker.eyedropper_active && picker.push_char(ch) {
                        shared.session.sync_color_picker_preview();
                        shared.invalidate_all();
                    }
                    return LRESULT(0);
                }
                if let Some(ed) = shared.session.size_editor.as_mut() {
                    if ed.push_char(ch) {
                        shared.invalidate_all();
                    }
                    return LRESULT(0);
                }
                if shared.session.presets_naming.is_some() {
                    if shared.session.presets_name_push_char(ch) {
                        shared.invalidate_all();
                    }
                    return LRESULT(0);
                }
                if shared.session.canvas.push_text_char(ch) {
                    shared.invalidate_all();
                    return LRESULT(0);
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 == HOTKEY_ESC_OVERLAY as usize => {
            handle_key_down(ctx, VK_ESCAPE.0);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            handle_key_down(ctx, wparam.0 as u16);
            LRESULT(0)
        }
        WM_KEYUP if wparam.0 as u16 == VK_SHIFT.0 => {
            let mut shared = ctx.shared.borrow_mut();
            if shared.session.shift_down {
                shared.session.shift_down = false;
                if shared.session.canvas.is_drawing_polyline() {
                    let pt = shared.session.cursor;
                    shared.session.on_mouse_move(pt);
                    shared.invalidate_all();
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 将选区预设写入指定配置文件：先加载磁盘上的完整配置再只替换预设字段，避免覆盖用户其他设置。
fn persist_selection_presets_to(path: &Path, presets: &[SelectionPreset]) -> Result<(), String> {
    let mut cfg = AppConfig::load_from(path);
    cfg.selection_presets = presets.to_vec();
    cfg.save_to(path).map_err(|err| err.to_string())
}

fn persist_presets(shared: &mut SharedState) {
    if let Err(err) =
        persist_selection_presets_to(&shared.presets_path, &shared.session.selection_presets)
    {
        warn!("persist selection presets failed: {err}");
        shared.show_hint("预设写入配置失败", 2000);
    }
}

fn commit_preset_save(shared: &mut SharedState) {
    match shared.session.save_preset_from_naming() {
        Ok(_) => {
            persist_presets(shared);
            shared.show_hint("已保存选区预设", 1500);
        }
        Err(msg) => shared.show_hint(msg, 1800),
    }
}

/// 处理选区预设入口按钮与面板的左键点击；面板打开时拦截所有点击（点外关闭面板）。
fn handle_presets_click(shared: &mut SharedState, pt: PhysicalPoint) -> bool {
    if shared.session.presets_panel_open {
        match shared.session.hit_presets_panel(pt) {
            Some(PresetsHit::Close) => {
                shared.session.close_presets_panel();
                shared.invalidate_all();
            }
            Some(PresetsHit::SaveCurrent) => {
                if shared.session.selection.is_none() {
                    shared.show_hint("请先框选区域", 1800);
                } else if !shared.session.begin_preset_naming() {
                    shared.show_hint("最多保存 12 个选区预设", 1800);
                } else {
                    shared.invalidate_all();
                }
            }
            Some(PresetsHit::NameInput) | Some(PresetsHit::PanelBody) => {}
            Some(PresetsHit::ConfirmSave) => commit_preset_save(shared),
            Some(PresetsHit::CancelSave) => {
                shared.session.cancel_preset_naming();
                shared.invalidate_all();
            }
            Some(PresetsHit::Apply(index)) => {
                if shared.session.apply_selection_preset(index).is_some() {
                    shared.schedule_qr_scan();
                    shared.invalidate_all();
                } else {
                    shared.show_hint("预设区域不在当前屏幕内", 1800);
                }
            }
            Some(PresetsHit::Delete(index)) => {
                if shared.session.delete_selection_preset(index) {
                    persist_presets(shared);
                    shared.invalidate_all();
                }
            }
            None => {
                shared.session.close_presets_panel();
                shared.invalidate_all();
            }
        }
        return true;
    }
    if shared.session.hit_presets_button(pt) {
        shared.session.toggle_presets_panel();
        shared.invalidate_all();
        return true;
    }
    false
}

fn execute_toolbar_action(shared: &mut SharedState, action: ToolbarAction) {
    match action {
        ToolbarAction::QrCopy => {
            if let Some(qr) = shared.session.current_qr() {
                if write_text_to_clipboard(&qr.text).is_ok() {
                    shared.session.qr_copied = true;
                }
            }
            shared.invalidate_all();
        }
        ToolbarAction::QrOpenUrl => {
            if let Some(qr) = shared.session.current_qr() {
                if qr.is_url && is_safe_http_url(&qr.text) {
                    let _ = std::process::Command::new("explorer.exe")
                        .arg(&qr.text)
                        .spawn();
                    shared.finish(CaptureOutcome::Cancelled);
                    return;
                }
            }
            shared.invalidate_all();
        }
        other => {
            if let Some(outcome) = shared.session.trigger_toolbar(other) {
                shared.finish(outcome);
            } else {
                shared.invalidate_all();
            }
        }
    }
}

fn handle_key_down(ctx: &WindowCtx, vk: u16) {
    let ctrl_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
    let shift_down = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
    let mut shared = ctx.shared.borrow_mut();
    shared.session.shift_down = shift_down;
    if vk != VK_ESCAPE.0 {
        // 按下 Esc 之外的其他键视为放弃本次退出确认，重新计时避免误退出。
        shared.esc_exit_guard.reset();
    }

    // 调色板弹窗打开时优先拦截键盘输入（吸管模式仅放行 Esc 与 Shift 切换颜色格式）。
    if shared.session.color_picker.is_some() {
        if shared.session.is_color_picker_eyedropper() {
            if vk == VK_ESCAPE.0 {
                if let Some(picker) = shared.session.color_picker.as_mut() {
                    picker.eyedropper_active = false;
                }
                shared.invalidate_all();
            } else if vk == VK_SHIFT.0 {
                shared.session.toggle_color_format();
                shared.invalidate_all();
            }
            return;
        }
        match vk {
            x if x == VK_ESCAPE.0 => {
                let close_menu = shared
                    .session
                    .color_picker
                    .as_ref()
                    .is_some_and(|p| p.format_menu_open);
                if close_menu {
                    if let Some(picker) = shared.session.color_picker.as_mut() {
                        picker.format_menu_open = false;
                    }
                } else {
                    shared.session.cancel_color_picker();
                }
                shared.invalidate_all();
            }
            x if x == VK_RETURN.0 => {
                shared.session.confirm_color_picker();
                shared.invalidate_all();
            }
            x if x == VK_BACK.0 => {
                let changed = shared
                    .session
                    .color_picker
                    .as_mut()
                    .is_some_and(|p| p.backspace());
                if changed {
                    shared.session.sync_color_picker_preview();
                    shared.invalidate_all();
                }
            }
            x if x == b'A' as u16 && ctrl_down => {
                if let Some(picker) = shared.session.color_picker.as_mut() {
                    picker.select_all_focused();
                    shared.invalidate_all();
                }
            }
            x if x == b'V' as u16 && ctrl_down => {
                if let Ok(Some(ClipboardContent::Text(text))) = read_clipboard_content() {
                    let changed = shared
                        .session
                        .color_picker
                        .as_mut()
                        .is_some_and(|p| p.paste_text(&text));
                    if changed {
                        shared.session.sync_color_picker_preview();
                        shared.invalidate_all();
                    }
                }
            }
            _ => {}
        }
        return;
    }

    // 选区尺寸与坐标内联编辑条打开时优先拦截键盘输入（支持全选、左右/Home/End 光标与选区、Ctrl+C/V、Tab 切换、上下步进、Enter 确认、Esc 回滚）。
    if shared.session.size_editor.is_some() {
        match vk {
            x if x == VK_ESCAPE.0 => {
                shared.session.cancel_size_editor();
                shared.invalidate_all();
            }
            x if x == VK_RETURN.0 => {
                if shared.session.confirm_size_editor() {
                    shared.schedule_qr_scan();
                }
                shared.invalidate_all();
            }
            x if x == VK_TAB.0 => {
                shared.session.sync_size_editor_preview();
                if let Some(ed) = shared.session.size_editor.as_mut() {
                    ed.cycle_focus(shift_down);
                }
                shared.invalidate_all();
            }
            x if x == VK_BACK.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.backspace())
                {
                    shared.invalidate_all();
                }
            }
            x if x == VK_DELETE.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.delete())
                {
                    shared.invalidate_all();
                }
            }
            x if x == VK_LEFT.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.move_caret_left(shift_down))
                {
                    shared.invalidate_all();
                }
            }
            x if x == VK_RIGHT.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.move_caret_right(shift_down))
                {
                    shared.invalidate_all();
                }
            }
            x if x == VK_HOME.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.move_caret_home(shift_down))
                {
                    shared.invalidate_all();
                }
            }
            x if x == VK_END.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.move_caret_end(shift_down))
                {
                    shared.invalidate_all();
                }
            }
            x if x == b'A' as u16 && ctrl_down => {
                if let Some(ed) = shared.session.size_editor.as_mut() {
                    ed.select_all();
                }
                shared.invalidate_all();
            }
            x if x == b'C' as u16 && ctrl_down => {
                if let Some(ed) = &shared.session.size_editor {
                    let text = ed.copy_text();
                    if !text.is_empty() {
                        let _ = write_text_to_clipboard(&text);
                    }
                }
            }
            x if x == b'V' as u16 && ctrl_down => {
                if let Ok(Some(ClipboardContent::Text(text))) = read_clipboard_content() {
                    if shared
                        .session
                        .size_editor
                        .as_mut()
                        .is_some_and(|e| e.paste_text(&text))
                    {
                        shared.session.sync_size_editor_preview();
                        shared.invalidate_all();
                    }
                }
            }
            x if x == VK_UP.0 => {
                let step = if shift_down { 10 } else { 1 };
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.step_focused(step))
                {
                    shared.session.sync_size_editor_preview();
                    shared.invalidate_all();
                }
            }
            x if x == VK_DOWN.0 => {
                let step = if shift_down { -10 } else { -1 };
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.step_focused(step))
                {
                    shared.session.sync_size_editor_preview();
                    shared.invalidate_all();
                }
            }
            _ => {}
        }
        return;
    }

    // 正在输入选区预设名称时优先拦截键盘输入（字符经 WM_CHAR 进入，Enter 保存、Esc 取消、Backspace 退格）。
    if shared.session.presets_naming.is_some() {
        match vk {
            x if x == VK_ESCAPE.0 => {
                shared.session.cancel_preset_naming();
                shared.invalidate_all();
            }
            x if x == VK_RETURN.0 => {
                commit_preset_save(&mut shared);
            }
            x if x == VK_BACK.0 => {
                if shared.session.presets_name_backspace() {
                    shared.invalidate_all();
                }
            }
            x if x == b'V' as u16 && ctrl_down => {
                if let Ok(Some(ClipboardContent::Text(text))) = read_clipboard_content() {
                    let mut changed = false;
                    for ch in text.chars() {
                        changed |= shared.session.presets_name_push_char(ch);
                    }
                    if changed {
                        shared.invalidate_all();
                    }
                }
            }
            _ => {}
        }
        return;
    }

    // 正在输入文字时，屏蔽单键快捷键，Esc 仅结束本次文字输入。
    if shared.session.canvas.is_editing_text() {
        if vk == VK_ESCAPE.0 {
            shared.session.canvas.commit_text();
            shared.invalidate_all();
        }
        return;
    }

    // 正在连续绘制折线时：Enter 结束提交、Esc 取消草稿、Backspace 撤回上一个折点。
    if shared.session.canvas.is_drawing_polyline() {
        match vk {
            x if x == VK_ESCAPE.0 => {
                shared.session.canvas.cancel_polyline();
                shared.invalidate_all();
                return;
            }
            x if x == VK_RETURN.0 => {
                shared.session.canvas.commit_polyline();
                shared.invalidate_all();
                return;
            }
            x if x == VK_BACK.0 => {
                shared.session.canvas.pop_polyline_vertex();
                shared.invalidate_all();
                return;
            }
            x if x == VK_SHIFT.0 => {
                let pt = shared.session.cursor;
                shared.session.on_mouse_move(pt);
                shared.invalidate_all();
                return;
            }
            _ => {}
        }
    }

    if shared.pin_viewport.is_some() {
        let view = shared
            .session
            .selection
            .expect("pin viewport has a selection");
        let (page_x, page_y) = (view.width as i32 * 9 / 10, view.height as i32 * 9 / 10);
        let (dx, dy) = match vk {
            x if x == VK_PRIOR.0 => {
                if shift_down {
                    (-page_x, 0)
                } else {
                    (0, -page_y)
                }
            }
            x if x == VK_NEXT.0 => {
                if shift_down {
                    (page_x, 0)
                } else {
                    (0, page_y)
                }
            }
            x if x == VK_HOME.0 => (i32::MIN, i32::MIN),
            x if x == VK_END.0 => (i32::MAX, i32::MAX),
            _ => (0, 0),
        };
        if dx != 0 || dy != 0 {
            shared.scroll_pin_view(dx, dy);
            return;
        }
    }

    // 删除当前选中的已提交标注图元（Delete 与 Backspace 等价）；
    // 文本输入、尺寸编辑与连续折线守卫分支已在前面优先拦截，Backspace 在折线绘制中仍用于撤回折点。
    if (vk == VK_DELETE.0 || vk == VK_BACK.0)
        && !ctrl_down
        && shared.session.canvas.delete_selected()
    {
        shared.invalidate_all();
        return;
    }

    match vk {
        x if x == VK_ESCAPE.0 => {
            if shared.session.presets_panel_open {
                shared.session.close_presets_panel();
                shared.invalidate_all();
            } else if shared.session.toolbar_menu != ToolbarMenu::None {
                shared.session.toolbar_menu = ToolbarMenu::None;
                shared.invalidate_all();
            } else {
                let require_confirm = shared.confirm_exit
                    && shared.session.drag == DragMode::Idle
                    && shared.session.has_exit_confirm_content();
                if shared
                    .esc_exit_guard
                    .should_exit(Instant::now(), require_confirm)
                {
                    shared.finish(CaptureOutcome::Cancelled);
                } else {
                    shared.show_hint("再按一次 Esc 退出", 2000);
                }
            }
        }
        x if x == VK_F5.0 && !ctrl_down => {
            shared.schedule_recapture();
        }
        x if x == VK_F6.0 && !ctrl_down => {
            if shared.session.presets_panel_open {
                shared.session.close_presets_panel();
                shared.invalidate_all();
            } else if shared.session.open_presets_panel() {
                shared.invalidate_all();
            } else if shared.session.selection.is_none() {
                shared.show_hint("请先框选区域", 1600);
            }
        }
        x if opacity_shortcut_delta(x).is_some()
            && !ctrl_down
            && shared.session.selection.is_some()
            && shared.session.toolbar_menu == ToolbarMenu::None =>
        {
            if let Some(delta) = opacity_shortcut_delta(x) {
                if shared.session.canvas.adjust_opacity(delta) {
                    shared.invalidate_all();
                }
            }
        }
        x if x == b'2' as u16 && shift_down && !ctrl_down && shared.session.selection.is_some() => {
            shared.session.select_arrow_group_tool(ToolKind::Line);
            shared.invalidate_all();
        }
        x if x == b'3' as u16 && shift_down && !ctrl_down && shared.session.selection.is_some() => {
            shared.session.select_arrow_group_tool(ToolKind::Arrow);
            shared.invalidate_all();
        }
        x if x == b'8' as u16 && shift_down && !ctrl_down && shared.session.selection.is_some() => {
            shared.session.select_text_group_tool(ToolKind::Text);
            shared.invalidate_all();
        }
        x if x == VK_OEM_MINUS.0
            && shift_down
            && !ctrl_down
            && shared.session.selection.is_some() =>
        {
            shared.session.select_text_group_tool(ToolKind::Watermark);
            shared.invalidate_all();
        }
        x if x == VK_RETURN.0 => {
            let outcome = shared
                .session
                .finish_quick_copy_if_ready()
                .or_else(|| shared.session.confirm_copy());
            if let Some(outcome) = outcome {
                shared.finish(outcome);
            }
        }
        x if x == VK_F2.0 => {
            if let Some(outcome) = shared.session.confirm_pin() {
                shared.finish(outcome);
            }
        }
        x if x == b'O' as u16 && !ctrl_down => {
            if let Some(outcome) = shared.session.confirm_extract_text() {
                shared.finish(outcome);
            }
        }
        x if x == b'T' as u16 && !ctrl_down => {
            if let Some(outcome) = shared.session.confirm_translate() {
                shared.finish(outcome);
            }
        }
        x if x == b'L' as u16 && !ctrl_down => {
            if let Some(outcome) = shared.session.confirm_long_screenshot() {
                shared.finish(outcome);
            }
        }
        x if x == b'G' as u16 && !ctrl_down => {
            if let Some(outcome) = shared.session.confirm_record_screen() {
                shared.finish(outcome);
            }
        }
        x if x == VK_TAB.0 && !ctrl_down => {
            if shared.session.toggle_snap_mode() {
                shared.invalidate_all();
            }
        }
        x if x == b'Z' as u16 && ctrl_down => {
            if shared.session.canvas.undo() {
                shared.invalidate_all();
            }
        }
        x if x == b'Y' as u16 && ctrl_down => {
            if shared.session.canvas.redo() {
                shared.invalidate_all();
            }
        }
        x if x == VK_SHIFT.0 => {
            shared.session.toggle_color_format();
            shared.invalidate_all();
        }
        x if x == b'C' as u16 => {
            if ctrl_down {
                if let Some(outcome) = shared.session.confirm_copy() {
                    shared.finish(outcome);
                }
            } else if let Some(outcome) = shared.session.confirm_copy_color() {
                shared.finish(outcome);
            }
        }
        x if x == b'S' as u16 && ctrl_down => {
            if let Some(outcome) = shared.session.confirm_save() {
                shared.finish(outcome);
            }
        }
        x if x == b'E' as u16 && ctrl_down => {
            if let Some(outcome) = shared.session.confirm_edit_image() {
                shared.finish(outcome);
            }
        }
        x if x == b'A' as u16 && ctrl_down => {
            shared.session.select_all();
            if let Some(outcome) = shared.session.finish_quick_copy_if_ready() {
                shared.finish(outcome);
                return;
            }
            shared.schedule_qr_scan();
            shared.invalidate_all();
        }
        x if x == b'R' as u16 && !ctrl_down => {
            if shift_down {
                if let Some(outcome) = shared.session.repeat_last_selection() {
                    shared.finish(outcome);
                }
            } else if shared.session.restore_last_selection().is_some() {
                if let Some(outcome) = shared.session.finish_quick_copy_if_ready() {
                    shared.finish(outcome);
                    return;
                }
                shared.schedule_qr_scan();
                shared.invalidate_all();
            }
        }
        x if (x == VK_OEM_COMMA.0 || x == VK_OEM_PERIOD.0) && !ctrl_down => {
            shared.finish(CaptureOutcome::OpenHistory);
        }
        x if x == b'M' as u16 && !ctrl_down => {
            shared.session.toggle_ruler();
            shared.invalidate_all();
        }
        // WASD 逐像素微调光标位置，便于精准取色与对齐。
        x if x == b'W' as u16 && !ctrl_down => nudge_cursor(&mut shared, 0, -1),
        x if x == b'S' as u16 && !ctrl_down => nudge_cursor(&mut shared, 0, 1),
        x if x == b'A' as u16 && !ctrl_down => nudge_cursor(&mut shared, -1, 0),
        x if x == b'D' as u16 && !ctrl_down => nudge_cursor(&mut shared, 1, 0),
        x if x == VK_LEFT.0 => adjust_selection_by_key(&mut shared, -1, 0, ctrl_down, shift_down),
        x if x == VK_RIGHT.0 => adjust_selection_by_key(&mut shared, 1, 0, ctrl_down, shift_down),
        x if x == VK_UP.0 => adjust_selection_by_key(&mut shared, 0, -1, ctrl_down, shift_down),
        x if x == VK_DOWN.0 => adjust_selection_by_key(&mut shared, 0, 1, ctrl_down, shift_down),
        _ => {}
    }
}

fn nudge_cursor(shared: &mut SharedState, dx: i32, dy: i32) {
    let bounds = shared.session.desktop_bounds();
    let nx = (shared.session.cursor.x + dx).clamp(bounds.x, bounds.right() - 1);
    let ny = (shared.session.cursor.y + dy).clamp(bounds.y, bounds.bottom() - 1);
    let offset = shared.pin_view_offset();
    unsafe {
        let _ = SetCursorPos(nx - offset.x, ny - offset.y);
    }
    shared.session.on_mouse_move(PhysicalPoint::new(nx, ny));
    shared.invalidate_all();
}

fn adjust_selection_by_key(shared: &mut SharedState, dx: i32, dy: i32, fast: bool, resize: bool) {
    let step = if fast { 10 } else { 1 };
    if shared.session.selection.is_some() {
        if resize {
            shared.session.resize_by(dx * step, dy * step);
        } else {
            shared.session.nudge(dx * step, dy * step);
        }
        shared.schedule_qr_scan();
        shared.invalidate_all();
    } else {
        nudge_cursor(shared, dx * step, dy * step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pureshot_core::Rgba;

    #[test]
    fn split_snap_windows_preserves_z_order_and_uia_indexes() {
        let first_bounds = PhysicalRect::new(4, 0, 4, 4);
        let second_bounds = PhysicalRect::new(0, 4, 4, 4);
        let first_elements = vec![PhysicalRect::new(4, 0, 2, 2), PhysicalRect::new(6, 2, 2, 2)];
        let second_elements = vec![PhysicalRect::new(0, 4, 4, 1)];
        let (targets, regions) = split_snap_windows(vec![
            SnapWindow {
                hwnd: 42,
                bounds: first_bounds,
                elements: first_elements.clone(),
            },
            SnapWindow {
                hwnd: 7,
                bounds: second_bounds,
                elements: second_elements.clone(),
            },
        ]);

        assert_eq!(targets, vec![(42, first_bounds), (7, second_bounds)]);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].bounds, first_bounds);
        assert_eq!(regions[0].elements, first_elements);
        assert_eq!(regions[1].bounds, second_bounds);
        assert_eq!(regions[1].elements, second_elements);

        let fixture_bounds = PhysicalRect::new(0, 0, 8, 8);
        let monitor = MonitorInfo {
            id: 0,
            name: String::new(),
            bounds: fixture_bounds,
            dpi: 96,
            is_primary: true,
        };
        let mut session = CaptureSession::new(
            CapturedFrame {
                bounds: fixture_bounds,
                bgra: vec![0; 8 * 8 * 4],
            },
            vec![monitor],
            regions,
            PhysicalPoint::new(-1, -1),
        );
        let attached_elements = vec![
            vec![PhysicalRect::new(5, 1, 1, 1)],
            vec![PhysicalRect::new(1, 5, 1, 1), PhysicalRect::new(2, 6, 1, 1)],
        ];
        session.attach_snap_elements(attached_elements.clone());

        assert_eq!(session.snap_windows.len(), 2);
        assert_eq!(session.snap_windows[0].elements, attached_elements[0]);
        assert_eq!(session.snap_windows[1].elements, attached_elements[1]);
    }

    #[test]
    fn annotates_the_last_pixels_of_a_scrolled_pin_without_cropping() {
        let monitor = MonitorInfo {
            id: 0,
            name: String::new(),
            bounds: PhysicalRect::new(-320, 40, 320, 240),
            dpi: 96,
            is_primary: false,
        };
        let white = [255; 4];
        let marker = [17, 25, 29, 255];
        let mut frame = CapturedFrame {
            bounds: PhysicalRect::new(0, 0, 400, 900),
            bgra: white.repeat(400 * 900),
        };
        frame.bgra[400 * 900 * 4 - 4..].copy_from_slice(&marker);

        let viewport = PinViewport::new(frame, &monitor);
        let image_bounds = viewport.frame.bounds;
        let screen_rect = viewport.screen_rect;
        let mut session = CaptureSession::new(
            CapturedFrame {
                bounds: monitor.bounds,
                bgra: vec![0; 320 * 240 * 4],
            },
            vec![monitor],
            Vec::new(),
            PhysicalPoint::new(screen_rect.x + 10, screen_rect.y + 10),
        );
        session.pin_image_bounds = Some(image_bounds);
        session.selection = Some(screen_rect);
        viewport.copy_visible_pixels(&mut session.snapshot, screen_rect);
        let mut state = SharedState {
            controller: HWND::default(),
            session,
            pin_viewport: Some(viewport),
            windows: Vec::new(),
            self_invalidated: Vec::new(),
            force_full_blit: Vec::new(),
            render_epoch: 0,
            outcome: None,
            auto_translate: false,
            snap_cancel: Arc::new(AtomicBool::new(false)),
            pending_elements: Arc::new(Mutex::new(None)),
            qr_epoch: 0,
            pending_qr: Arc::new(Mutex::new(None)),
            pending_auto_mask: Arc::new(Mutex::new(None)),
            confirm_exit: true,
            esc_exit_guard: EscExitGuard::new(),
            presets_path: PathBuf::new(),
            capture_cursor: false,
            recapturing: false,
            snapshot_epoch: 0,
            pending_recapture: Arc::new(Mutex::new(None)),
            pending_pixel_snap: Arc::new(Mutex::new(None)),
        };

        let start = state.session.cursor;
        state.session.canvas.toggle_tool(ToolKind::Pen);
        state.session.canvas.set_color(Rgba::new(255, 0, 0, 255));
        state.session.on_left_down(start);
        state
            .session
            .on_left_up(PhysicalPoint::new(start.x + 16, start.y));

        state.scroll_pin_view(i32::MAX, i32::MAX);
        let view = state.session.selection.unwrap();
        assert_eq!(view.right(), image_bounds.right());
        assert_eq!(view.bottom(), image_bounds.bottom());
        assert_eq!(
            state
                .session
                .snapshot
                .pixel_at_global(PhysicalPoint::new(view.right() - 1, view.bottom() - 1)),
            Some(Rgba::from_bgra(marker))
        );
        let end = PhysicalPoint::new(view.right() - 32, view.bottom() - 8);
        state.session.on_left_down(end);
        state
            .session
            .on_left_up(PhysicalPoint::new(end.x + 16, end.y));
        assert!(
            matches!(state.session.confirm_copy(), Some(CaptureOutcome::CopyImage(rect)) if rect == image_bounds)
        );

        let mut exported = state.pin_viewport.take().unwrap().frame;
        state.session.canvas.composite_onto_frame(&mut exported);
        assert_eq!(exported.bounds, image_bounds);
        for point in [start, end] {
            let color = exported
                .pixel_at_global(PhysicalPoint::new(point.x + 8, point.y))
                .unwrap();
            assert!(color.g < 200, "missing pen stroke at {point:?}");
        }
        assert_eq!(exported.bgra[exported.bgra.len() - 4..], marker);
    }

    #[test]
    fn auto_mask_toast_text_reports_count_empty_and_failure() {
        assert_eq!(
            auto_mask_toast_text(Some(3)),
            "已隐藏 3 处敏感信息".to_string()
        );
        assert_eq!(
            auto_mask_toast_text(Some(0)),
            "未识别到敏感信息".to_string()
        );
        assert_eq!(auto_mask_toast_text(None), "识别失败，请重试".to_string());
    }

    #[test]
    fn persist_selection_presets_merges_into_existing_config_file() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.temp/ws2-tests");
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        let path = dir.join(format!("presets-{}.toml", std::process::id()));
        // 预置一份带用户其他设置的配置，确认只替换预设字段。
        let seeded = AppConfig {
            show_shortcut_guide: false,
            auto_save: true,
            ..Default::default()
        };
        seeded.save_to(&path).expect("seed config");

        let presets = vec![
            SelectionPreset {
                name: "左上卡片".into(),
                rect: PhysicalRect::new(10, 20, 300, 200),
            },
            SelectionPreset {
                name: "右下弹窗".into(),
                rect: PhysicalRect::new(400, 500, 260, 180),
            },
        ];
        persist_selection_presets_to(&path, &presets).expect("persist presets");

        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.selection_presets, presets);
        assert!(!loaded.show_shortcut_guide);
        assert!(loaded.auto_save);

        persist_selection_presets_to(&path, &presets[..1]).expect("persist delete");
        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.selection_presets, presets[..1]);
        assert!(!loaded.show_shortcut_guide);

        let _ = std::fs::remove_file(&path);
    }

    /// 端到端探针：渲染一行手机号，确认系统 OCR + 敏感信息规则能产生打码区。
    /// 依赖本机 Windows OCR 语言包；没有语言包时跳过，不把环境缺失当成代码失败。
    #[test]
    fn auto_mask_recognizes_rendered_phone_number() {
        let (w, h) = (640u32, 160u32);
        let mut bgra = vec![0xFFu8; (w * h * 4) as usize];
        let text = "13800138000";
        let (mask, mw, mh) = crate::text::rasterize_text_mask(text, 48, false, false, false)
            .expect("text mask should rasterize");
        let ox = 40i32;
        let oy = 48i32;
        for y in 0..mh {
            for x in 0..mw {
                let a = mask[y * mw + x] as u32;
                if a == 0 {
                    continue;
                }
                let px = ox + x as i32;
                let py = oy + y as i32;
                if px < 0 || py < 0 || px >= w as i32 || py >= h as i32 {
                    continue;
                }
                let off = ((py as u32 * w + px as u32) * 4) as usize;
                for c in 0..3 {
                    let dst = bgra[off + c] as u32;
                    bgra[off + c] = ((dst * (255 - a) + 17 * a) / 255) as u8;
                }
            }
        }
        let frame = CapturedFrame::new(PhysicalRect::new(0, 0, w, h), bgra).unwrap();
        let rects = match recognize_sensitive_regions(&frame) {
            Ok(rects) => rects,
            Err(reason) => {
                eprintln!("跳过：{reason}");
                return;
            }
        };
        eprintln!("识别到 {} 个候选区域: {rects:?}", rects.len());
        assert!(!rects.is_empty(), "渲染的 11 位手机号应被识别为敏感信息");
    }

    /// 整链探针：裁剪选区 → 识别 → 局部坐标合并回全局 → 批量打码 → 渲染生效。
    #[test]
    fn auto_mask_end_to_end_crop_recognize_merge_and_paint() {
        let (w, h) = (1280u32, 800u32);
        let mut bgra = vec![0xFFu8; (w * h * 4) as usize];
        let text = "138 0013 8000";
        let (mask, mw, mh) = crate::text::rasterize_text_mask(text, 40, false, false, false)
            .expect("text mask should rasterize");
        let (ox, oy) = (420i32, 320i32);
        for y in 0..mh {
            for x in 0..mw {
                let a = mask[y * mw + x] as u32;
                if a == 0 {
                    continue;
                }
                let px = ox + x as i32;
                let py = oy + y as i32;
                if px < 0 || py < 0 || px >= w as i32 || py >= h as i32 {
                    continue;
                }
                let off = ((py as u32 * w + px as u32) * 4) as usize;
                for c in 0..3 {
                    let dst = bgra[off + c] as u32;
                    bgra[off + c] = ((dst * (255 - a) + 17 * a) / 255) as u8;
                }
            }
        }
        let snapshot = CapturedFrame::new(PhysicalRect::new(0, 0, w, h), bgra).unwrap();
        let selection = PhysicalRect::new(400, 280, 420, 140);
        let cropped = snapshot.crop_global(selection).expect("crop selection");
        let local = match recognize_sensitive_regions(&cropped) {
            Ok(local) => local,
            Err(reason) => {
                eprintln!("跳过：{reason}");
                return;
            }
        };
        let merged = crate::session::merge_auto_mask_rects(&local, cropped.bounds);
        assert!(!merged.is_empty(), "分组手机号应产生打码区");
        for rect in &merged {
            assert!(
                selection.intersect(rect).is_some(),
                "打码区必须落在选区内: {rect:?}"
            );
            assert!(
                rect.intersect(&PhysicalRect::new(ox, oy, mw as u32, mh as u32))
                    .is_some(),
                "打码区必须覆盖文字: {rect:?}"
            );
        }

        let mut canvas = crate::canvas::AnnotationCanvas::default();
        assert_eq!(canvas.add_mosaic_rects(&merged), merged.len());
        let mut pixels = snapshot.bgra.clone();
        canvas.render_onto(
            &mut pixels,
            w as usize,
            h as usize,
            PhysicalPoint::new(0, 0),
            None,
            None,
        );
        assert!(
            pixels != snapshot.bgra,
            "一键打码必须改变选区像素（马赛克可见）"
        );
    }

    /// 小字号页面文字是漏遮的主要来源：16px 手机号在整图 OCR 下也必须命中。
    #[test]
    fn auto_mask_recognizes_small_rendered_phone_number() {
        let (w, h) = (1280u32, 800u32);
        let mut bgra = vec![0xFFu8; (w * h * 4) as usize];
        let (mask, mw, mh) =
            crate::text::rasterize_text_mask("13800138000", 16, false, false, false)
                .expect("text mask should rasterize");
        let (ox, oy) = (500i32, 400i32);
        for y in 0..mh {
            for x in 0..mw {
                let a = mask[y * mw + x] as u32;
                if a == 0 {
                    continue;
                }
                let px = ox + x as i32;
                let py = oy + y as i32;
                if px < 0 || py < 0 || px >= w as i32 || py >= h as i32 {
                    continue;
                }
                let off = ((py as u32 * w + px as u32) * 4) as usize;
                for c in 0..3 {
                    let dst = bgra[off + c] as u32;
                    bgra[off + c] = ((dst * (255 - a) + 17 * a) / 255) as u8;
                }
            }
        }
        let frame = CapturedFrame::new(PhysicalRect::new(0, 0, w, h), bgra).unwrap();
        match recognize_sensitive_regions(&frame) {
            Ok(rects) => {
                eprintln!("16px 手机号识别到 {} 个候选区域: {rects:?}", rects.len());
                assert!(!rects.is_empty(), "16px 手机号应被识别");
            }
            Err(reason) => eprintln!("跳过：{reason}"),
        }
    }

    /// 诊断用：对指定截图 PNG 跑真实识别并打印命中区域。
    ///
    /// 额外按「引擎 × 放大倍率」分组打印，便于判断小字号是否只能靠放大读到。
    #[test]
    #[ignore = "diagnostic only"]
    fn auto_mask_diagnostic_on_screenshot() {
        use pureshot_ocr::{OcrEngine, WindowsOcrConfig, WindowsOcrEngine};

        fn upscale(src: &[u8], w: u32, h: u32, factor: u32) -> (Vec<u8>, u32, u32) {
            let dw = w * factor;
            let dh = h * factor;
            let mut dst = vec![0u8; (dw * dh * 4) as usize];
            let sw = w as usize;
            let inv = 1.0 / factor as f32;
            for y in 0..dh as usize {
                let sy = ((y as f32 + 0.5) * inv - 0.5).max(0.0);
                let y0 = sy.floor() as usize;
                let y1 = (y0 + 1).min(h as usize - 1);
                let fy = sy - y0 as f32;
                for x in 0..dw as usize {
                    let sx = ((x as f32 + 0.5) * inv - 0.5).max(0.0);
                    let x0 = sx.floor() as usize;
                    let x1 = (x0 + 1).min(sw - 1);
                    let fx = sx - x0 as f32;
                    let p00 = (y0 * sw + x0) * 4;
                    let p10 = (y0 * sw + x1) * 4;
                    let p01 = (y1 * sw + x0) * 4;
                    let p11 = (y1 * sw + x1) * 4;
                    let off = (y * dw as usize + x) * 4;
                    for c in 0..3 {
                        let top = src[p00 + c] as f32 * (1.0 - fx) + src[p10 + c] as f32 * fx;
                        let bottom = src[p01 + c] as f32 * (1.0 - fx) + src[p11 + c] as f32 * fx;
                        dst[off + c] = (top * (1.0 - fy) + bottom * fy).round() as u8;
                    }
                    dst[off + 3] = 255;
                }
            }
            (dst, dw, dh)
        }

        let path =
            std::env::var("PURESHOT_DIAG_PNG").unwrap_or_else(|_| String::from("diagnostic.png"));
        let bytes = std::fs::read(&path).expect("read png");
        let frame =
            CapturedFrame::decode_png(PhysicalPoint::new(0, 0), &bytes).expect("decode png");
        match recognize_sensitive_regions(&frame) {
            Ok(rects) => {
                eprintln!("pipeline hits = {}", rects.len());
                for rect in &rects {
                    eprintln!("HIT {rect:?}");
                }
            }
            Err(reason) => eprintln!("pipeline failed: {reason}"),
        }
        for tag in [None, Some("en-US")] {
            let engine = WindowsOcrEngine::new(WindowsOcrConfig {
                language_tag: tag.map(ToOwned::to_owned),
            });
            if !engine.is_available() {
                eprintln!("== {:?}: unavailable ==", tag);
                continue;
            }
            for factor in [1u32, 2, 3] {
                let (bgra, w, h) = if factor == 1 {
                    (frame.bgra.clone(), frame.width(), frame.height())
                } else {
                    upscale(&frame.bgra, frame.width(), frame.height(), factor)
                };
                let Ok(big) = CapturedFrame::new(PhysicalRect::new(0, 0, w, h), bgra) else {
                    continue;
                };
                let Ok(ocr) = engine.recognize(&big) else {
                    continue;
                };
                let hits = pureshot_ocr::detect_sensitive_text(&ocr);
                eprintln!(
                    "== {:?} x{factor}: {} lines, {} hits ==",
                    tag,
                    ocr.lines.len(),
                    hits.len()
                );
                for hit in &hits {
                    let r = hit.bounds;
                    eprintln!(
                        "  {:?} ({},{}) {}x{}",
                        hit.kind,
                        r.x / factor as i32,
                        r.y / factor as i32,
                        r.width / factor,
                        r.height / factor
                    );
                }
                if factor == 1 {
                    for (i, line) in ocr.lines.iter().enumerate() {
                        let digits = line.text.chars().filter(|c| c.is_ascii_digit()).count();
                        let lower = line.text.to_ascii_lowercase();
                        if digits >= 6 || line.text.contains('@') || lower.contains("example") {
                            eprintln!("  LINE[{i}] {:?}", line.text);
                        }
                    }
                }
            }
        }
    }
}
