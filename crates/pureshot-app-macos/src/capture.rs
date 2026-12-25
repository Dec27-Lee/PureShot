//! 单帧抓屏与屏幕录制权限。
//!
//! 整屏抓屏优先走 ScreenCaptureKit 的 `SCScreenshotManager`（macOS 14+，同步包装见
//! [`capture_display_sck`]），SCK 不可用、无权限或失败时回退 Core Graphics 的
//! `CGDisplayCreateImage`；区域裁剪与窗口抓屏仍走 Core Graphics（见各函数注释）。
//! CG 抓屏 API 在 macOS 14 起标记弃用但仍可用。

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchRetained, DispatchSemaphore, DispatchTime};
use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_core_foundation::{
    CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
#[allow(deprecated)]
use objc2_core_graphics::{
    kCGColorSpaceSRGB, kCGNullWindowID, kCGWindowBounds, kCGWindowLayer, kCGWindowName,
    kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID, CGDisplayCreateImage,
    CGDisplayCreateImageForRect, CGDisplayPixelsHigh, CGDisplayPixelsWide, CGImage,
    CGMainDisplayID, CGPreflightScreenCaptureAccess, CGRectNull, CGRequestScreenCaptureAccess,
    CGWindowImageOption, CGWindowListCopyWindowInfo, CGWindowListCreateImage, CGWindowListOption,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCCaptureResolutionType, SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent,
    SCStreamConfiguration, SCWindow,
};

use crate::display;

/// 窗口可被列为截图目标的最小宽高（点）：过滤状态栏图标、工具提示等碎片窗口。
const MIN_WINDOW_SIZE: f64 = 32.0;

/// 一个可截图的屏幕窗口，按系统返回的前后层级顺序排列（前面的窗口在前）。
#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    /// `CGWindowID`。
    pub window_id: u32,
    /// 所属应用名称。
    pub owner: String,
    /// 窗口标题；无标题或未获得标题权限时为空字符串。
    pub title: String,
    /// 窗口全局边界（Quartz 坐标，点）：x、y、宽、高。
    #[allow(dead_code)] // 供后续窗口截图选区与来源显示器标注使用，当前壳层只读其他字段。
    pub bounds: (f64, f64, f64, f64),
}

/// `CGWindowListCopyWindowInfo` 里的原始窗口条目，保留过滤所需字段。
#[derive(Clone, Debug)]
struct RawWindow {
    window_id: u32,
    owner_pid: i32,
    owner: String,
    title: String,
    layer: i64,
    bounds: (f64, f64, f64, f64),
}

/// 一次屏幕抓屏结果（像素尺寸，左上原点）。
pub struct Capture {
    pub image: CFRetained<CGImage>,
    pub pixel_width: f64,
    pub pixel_height: f64,
    /// 抓屏来源显示器（`CGDirectDisplayID`）。
    #[allow(dead_code)] // 供壳层后续按显示器回填选区；当前 app.rs 尚未读取。
    pub display_id: u32,
}

/// 是否已有屏幕录制权限（不会弹窗）。
pub fn has_permission() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// 请求屏幕录制权限；首次调用会弹系统授权框，已拒绝时返回 false 不再弹窗。
pub fn request_permission() -> bool {
    CGRequestScreenCaptureAccess()
}

/// 抓屏尺寸是否可用：宽高都必须是有限值且至少 1 像素。
fn valid_pixel_size(width: f64, height: f64) -> bool {
    width.is_finite() && height.is_finite() && width >= 1.0 && height >= 1.0
}

/// 由 `CGImage` 与来源显示器组装抓屏结果；尺寸无效时返回 `None`。
fn capture_from_image(image: CFRetained<CGImage>, display_id: u32) -> Option<Capture> {
    let pixel_width = CGImage::width(Some(&image)) as f64;
    let pixel_height = CGImage::height(Some(&image)) as f64;
    if !valid_pixel_size(pixel_width, pixel_height) {
        return None;
    }
    Some(Capture {
        image,
        pixel_width,
        pixel_height,
        display_id,
    })
}

/// 抓取主显示器整屏。无权限或系统拒绝时返回 `None`。
pub fn capture_main_display() -> Option<Capture> {
    capture_display(CGMainDisplayID())
}

/// 抓取指定显示器整屏：优先 ScreenCaptureKit，失败时回退 Core Graphics。
///
/// 无权限或系统拒绝时返回 `None`。
#[allow(deprecated)] // 回退路径 CGDisplayCreateImage 自 macOS 14 起标记弃用。
pub fn capture_display(display_id: u32) -> Option<Capture> {
    if let Some(captured) = capture_display_sck(display_id) {
        return Some(captured);
    }
    // 回退原因：SCK 需要 macOS 14+ 与屏幕录制权限，系统繁忙、等待超时或回调报错时，
    // 同步 CG 路径仍能抓到单帧，保留为稳定兜底。
    let image = CGDisplayCreateImage(display_id)?;
    capture_from_image(image, display_id)
}

/// 抓取指定显示器内的一块矩形区域。
///
/// `x` / `y` / `w` / `h` 使用该显示器的局部坐标（点，原点在显示器左上角，
/// 与 `CGDisplayBounds` 的尺寸同一坐标系）。宽或高为 0、无权限或系统拒绝时返回 `None`。
///
/// 仍走 Core Graphics 的 `CGDisplayCreateImageForRect`：系统按显示模式直接换算像素，
/// 调用方坐标系无需改变；改走 SCK 需要用点坐标设置 `sourceRect` 再自行裁剪，
/// 会引入缩放与像素对齐差异，暂不迁移。
#[allow(deprecated)] // CG 抓屏 API 已弃用，但仍是当前同步裁剪路径。
pub fn capture_rect_in_display(display_id: u32, x: u32, y: u32, w: u32, h: u32) -> Option<Capture> {
    if w == 0 || h == 0 {
        return None;
    }
    let rect = CGRect::new(
        CGPoint::new(f64::from(x), f64::from(y)),
        CGSize::new(f64::from(w), f64::from(h)),
    );
    let image = CGDisplayCreateImageForRect(display_id, rect)?;
    capture_from_image(image, display_id)
}

/// 列出当前屏幕上可截图的窗口，按窗口层级顺序返回（前面的窗口在前）。
///
/// 过滤非 0 层窗口（菜单栏、Dock、面板等）、无主窗口、小于 [`MIN_WINDOW_SIZE`]
/// 的碎片窗口，以及本应用自己的窗口（按进程号排除，避免截到覆盖窗或贴图）。
/// 无屏幕录制权限时系统仍会返回窗口列表，但其他应用的标题可能为空。
pub fn on_screen_windows() -> Vec<WindowInfo> {
    let Some(list) =
        CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, kCGNullWindowID)
    else {
        return Vec::new();
    };
    // SAFETY: 该 API 返回的数组元素固定是窗口信息字典（键 CFString、值 CFType）。
    let entries: &CFArray<CFDictionary<CFString, CFType>> = unsafe { list.cast_unchecked() };
    let keys = window_keys();
    let raw = entries.iter().filter_map(|dict| {
        Some(RawWindow {
            window_id: u32::try_from(int_property(&dict, keys.number)?).ok()?,
            owner_pid: i32::try_from(int_property(&dict, keys.owner_pid)?).ok()?,
            owner: string_property(&dict, keys.owner_name).unwrap_or_default(),
            title: string_property(&dict, keys.name).unwrap_or_default(),
            layer: int_property(&dict, keys.layer)?,
            bounds: bounds_from_dict(&dict, keys.bounds)?,
        })
    });
    // 进程号用于排除本应用窗口；pid_t 是 32 位，实际进程号不会超出 i32 范围。
    select_capture_windows(raw, std::process::id() as i32)
}

/// 列出本进程自己的屏幕窗口，供 GUI 自检截图使用。
///
/// 与 [`on_screen_windows`] 相反：只保留本进程、0 层、尺寸 ≥ 2 点的窗口，
/// 不要求标题（自检窗口可能还没有标题）。按系统返回的层级顺序排列。
pub fn own_windows() -> Vec<WindowInfo> {
    let Some(list) =
        CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, kCGNullWindowID)
    else {
        return Vec::new();
    };
    // SAFETY: 同 on_screen_windows：数组元素固定是窗口信息字典。
    let entries: &CFArray<CFDictionary<CFString, CFType>> = unsafe { list.cast_unchecked() };
    let keys = window_keys();
    // 进程号用于筛选本应用窗口；pid_t 是 32 位，实际进程号不会超出 i32 范围。
    let own_pid = std::process::id() as i32;
    entries
        .iter()
        .filter_map(|dict| {
            let owner_pid = i32::try_from(int_property(&dict, keys.owner_pid)?).ok()?;
            if owner_pid != own_pid {
                return None;
            }
            if int_property(&dict, keys.layer)? != 0 {
                return None;
            }
            let bounds = bounds_from_dict(&dict, keys.bounds)?;
            if bounds.2 < 2.0 || bounds.3 < 2.0 {
                return None;
            }
            Some(WindowInfo {
                window_id: u32::try_from(int_property(&dict, keys.number)?).ok()?,
                owner: string_property(&dict, keys.owner_name).unwrap_or_default(),
                title: string_property(&dict, keys.name).unwrap_or_default(),
                bounds,
            })
        })
        .collect()
}

/// 抓取屏幕上的指定窗口（忽略窗口阴影与外框）。
///
/// 仍走 Core Graphics：`CGWindowListCreateImage` 自 macOS 14 起被标记弃用（推荐
/// ScreenCaptureKit），但仍是同步可用的稳定路径。SCK 的窗口截图需要
/// `SCContentFilter::initWithDesktopIndependentWindow:` 配合异步截图流程，
/// 属于后续迁移空间。窗口可能跨多台显示器或位于全屏空间，此时通常只能
/// 抓到当前可见内容；`display_id` 取窗口中心所在显示器，查询失败回退主显示器。
#[allow(deprecated)] // CG 窗口抓屏 API 已弃用，当前仍作为同步稳定路径。
pub fn capture_window(window_id: u32) -> Option<Capture> {
    // SAFETY: CGRectNull 是系统导出的只读常量，配合 IncludingWindow 表示按窗口自身边界抓取。
    let screen_bounds = unsafe { CGRectNull };
    let image = CGWindowListCreateImage(
        screen_bounds,
        CGWindowListOption::OptionIncludingWindow,
        window_id,
        CGWindowImageOption::BoundsIgnoreFraming,
    )?;
    let display_id = window_display_id(window_id).unwrap_or_else(CGMainDisplayID);
    capture_from_image(image, display_id)
}

/// 查询窗口中心所在显示器；只用于给窗口截图标注来源，失败返回 `None`。
fn window_display_id(window_id: u32) -> Option<u32> {
    let list = CGWindowListCopyWindowInfo(CGWindowListOption::OptionIncludingWindow, window_id)?;
    // SAFETY: 同 [`on_screen_windows`]：数组元素固定是窗口信息字典。
    let entries: &CFArray<CFDictionary<CFString, CFType>> = unsafe { list.cast_unchecked() };
    let keys = window_keys();
    let info = entries.iter().find(|dict| {
        int_property(dict, keys.number).and_then(|id| u32::try_from(id).ok()) == Some(window_id)
    })?;
    let (x, y, width, height) = bounds_from_dict(&info, keys.bounds)?;
    display::display_for_point(x + width / 2.0, y + height / 2.0).map(|display| display.display_id)
}

/// 纯函数：按规则筛选可截图窗口，保持输入顺序（即系统返回的前后层级顺序）。
fn select_capture_windows(
    raw: impl IntoIterator<Item = RawWindow>,
    own_pid: i32,
) -> Vec<WindowInfo> {
    raw.into_iter()
        .filter(|window| window_is_capturable(window, own_pid))
        .map(|window| WindowInfo {
            window_id: window.window_id,
            owner: window.owner,
            title: window.title,
            bounds: window.bounds,
        })
        .collect()
}

/// 纯函数：窗口是否可作为截图目标（标准层、有主、尺寸足够、不属于本应用）。
fn window_is_capturable(window: &RawWindow, own_pid: i32) -> bool {
    let (_, _, width, height) = window.bounds;
    window.window_id != 0
        && window.layer == 0
        && !window.owner.is_empty()
        && window.owner_pid != own_pid
        && width.is_finite()
        && height.is_finite()
        && width >= MIN_WINDOW_SIZE
        && height >= MIN_WINDOW_SIZE
}

/// 读取窗口信息字典里的整数属性（`CFNumber` 会按需转换到 i64）。
fn int_property(dict: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<i64> {
    dict.get(key)?.downcast_ref::<CFNumber>()?.as_i64()
}

/// 读取窗口信息字典里的浮点属性。
fn float_property(dict: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<f64> {
    dict.get(key)?.downcast_ref::<CFNumber>()?.as_f64()
}

/// 读取窗口信息字典里的字符串属性；缺失或类型不符时返回 `None`。
fn string_property(dict: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<String> {
    dict.get(key)?
        .downcast_ref::<CFString>()
        .map(ToString::to_string)
}

/// 窗口信息字典的键集合。
struct WindowKeys {
    number: &'static CFString,
    owner_pid: &'static CFString,
    owner_name: &'static CFString,
    name: &'static CFString,
    layer: &'static CFString,
    bounds: &'static CFString,
}

/// 读取系统导出的窗口信息键常量。
///
/// SAFETY（调用点已封装）：`kCGWindow*` 都是系统导出的只读 `CFString` 常量，
/// 只作为字典键读取，不写入也不会被释放。
fn window_keys() -> WindowKeys {
    // SAFETY: 见函数文档，这些常量只读且生命周期为整个进程。
    unsafe {
        WindowKeys {
            number: kCGWindowNumber,
            owner_pid: kCGWindowOwnerPID,
            owner_name: kCGWindowOwnerName,
            name: kCGWindowName,
            layer: kCGWindowLayer,
            bounds: kCGWindowBounds,
        }
    }
}

/// 从 `kCGWindowBounds` 子字典读出窗口全局边界（Quartz 坐标，点）。
fn bounds_from_dict(
    dict: &CFDictionary<CFString, CFType>,
    key: &CFString,
) -> Option<(f64, f64, f64, f64)> {
    let bounds = dict.get(key)?;
    // SAFETY: `kCGWindowBounds` 的值固定是窗口边界字典（键 CFString、值 CFType）。
    let bounds: &CFDictionary<CFString, CFType> =
        unsafe { bounds.downcast_ref::<CFDictionary>()?.cast_unchecked() };
    let x = float_property(bounds, &CFString::from_str("X"))?;
    let y = float_property(bounds, &CFString::from_str("Y"))?;
    let width = float_property(bounds, &CFString::from_str("Width"))?;
    let height = float_property(bounds, &CFString::from_str("Height"))?;
    Some((x, y, width, height))
}

/// SCK 同步等待超时（秒）：超时后放弃本次结果，迟到图像由回调线程释放。
const SCK_CAPTURE_TIMEOUT_SECS: u64 = 5;

/// 当前系统是否提供 ScreenCaptureKit 截图类（macOS 14 起）。
///
/// 只检查类是否注册，不创建截图任务，也不会 panic；旧系统直接回退 CG 路径。
fn sck_screenshot_class_available() -> bool {
    objc2::runtime::AnyClass::get(c"SCScreenshotManager").is_some()
}

/// 一个 +1 的 `CGImage` 引用，可在系统回调队列与等待线程之间移交。
///
/// `CFRetained<CGImage>` 不实现 `Send`（Core Graphics 类型没有跨线程标记），
/// 但 `CGImage` 不可变、引用计数线程安全。这里用裸指针显式移交一个 +1 引用，
/// `Drop` 时释放；两个线程只传递所有权，不并发访问同一对象。
struct SckImageRef(*mut CGImage);

// SAFETY: 见类型文档：只移交所有权，CGImage 引用计数本身是线程安全的。
unsafe impl Send for SckImageRef {}

impl SckImageRef {
    /// 从 completion handler 的 +0 指针取得一个 +1 引用；空指针或失败返回 `None`。
    fn from_callback(ptr: *mut CGImage) -> Option<Self> {
        let ptr = std::ptr::NonNull::new(ptr)?;
        // SAFETY: 回调参数是有效的 CGImage（+0）；retain 后由本类型持有 +1 引用。
        let retained = unsafe { CFRetained::retain(ptr) };
        Some(Self(CFRetained::into_raw(retained).as_ptr()))
    }

    /// 取出 `CFRetained<CGImage>`，把 +1 引用转移给它。
    fn into_retained(self) -> Option<CFRetained<CGImage>> {
        let ptr = std::ptr::NonNull::new(self.0)?;
        // 抑制 Drop：+1 引用转交给 CFRetained，不再由本类型释放。
        std::mem::forget(self);
        // SAFETY: 本类型持有一个 +1 引用，转移后不再由 Drop 释放。
        Some(unsafe { CFRetained::from_raw(ptr) })
    }
}

impl Drop for SckImageRef {
    fn drop(&mut self) {
        if let Some(ptr) = std::ptr::NonNull::new(self.0) {
            // SAFETY: 本类型持有一个 +1 引用，这里释放它。
            unsafe { drop(CFRetained::<CGImage>::from_raw(ptr)) };
        }
    }
}

/// 异步结果槽位状态：completion handler 写入，等待线程结算后取走。
#[derive(Debug, PartialEq)]
enum SlotState<T> {
    /// 尚无结果。
    Pending,
    /// 回调已成功产出结果。
    Ready(T),
    /// 回调报告失败。
    Failed,
    /// 等待已结束（超时或已取走），迟到结果必须在回调线程释放。
    Abandoned,
}

/// 等待线程的等待结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitOutcome {
    /// 信号量在超时前被回调唤醒。
    Signaled,
    /// 等待超时。
    TimedOut,
}

impl<T> SlotState<T> {
    fn new() -> Self {
        Self::Pending
    }

    /// 回调写入结果；返回值需要由回调线程释放（无人接收的迟到或重复结果）。
    fn complete(&mut self, result: Option<T>) -> Option<T> {
        match self {
            Self::Pending => {
                *self = result.map_or(Self::Failed, Self::Ready);
                None
            }
            // Abandoned：等待已超时；Ready / Failed：重复回调。两种都不再交付。
            _ => result,
        }
    }

    /// 等待线程结算：只有「等到信号且回调成功」才交付结果。
    ///
    /// 结算后槽位一律进入 [`SlotState::Abandoned`]；超时但结果已到的值在这里释放，
    /// 避免 +1 引用泄漏。
    fn resolve(&mut self, wait: WaitOutcome) -> Option<T> {
        match (wait, std::mem::replace(self, Self::Abandoned)) {
            (WaitOutcome::Signaled, Self::Ready(value)) => Some(value),
            (WaitOutcome::TimedOut, Self::Ready(value)) => {
                drop(value);
                None
            }
            _ => None,
        }
    }
}

/// ScreenCaptureKit 同步等待的共享状态：回调线程写槽位并 signal，调用线程等待后结算。
struct SckWait {
    slot: Mutex<SlotState<SckImageRef>>,
    done: DispatchRetained<DispatchSemaphore>,
}

impl SckWait {
    fn new() -> Self {
        Self {
            slot: Mutex::new(SlotState::new()),
            done: DispatchSemaphore::new(0),
        }
    }

    /// 回调线程写入结果并唤醒等待线程；无人接收的结果在这里释放。
    fn complete(&self, result: Option<SckImageRef>) {
        let late = self
            .slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .complete(result);
        drop(late);
        let _ = self.done.signal();
    }
}

/// 纯函数：在可用显示器 ID 列表里查找目标显示器，返回下标。
///
/// 0 是 `kCGNullDirectDisplay`，不是有效目标；找不到时返回 `None`。
fn sck_display_index(display_ids: &[u32], target: u32) -> Option<usize> {
    if target == 0 {
        return None;
    }
    display_ids.iter().position(|id| *id == target)
}

/// 在 `SCShareableContent` 回调里选出目标显示器、排除本应用窗口并发起截图请求。
///
/// 返回 `true` 表示截图请求已发出，结果由截图 completion handler 写入槽位并 signal；
/// 返回 `false` 表示本次无法发起，调用方需要写入失败结果并 signal。
fn start_sck_screenshot(
    content: *mut SCShareableContent,
    display_id: u32,
    width: usize,
    height: usize,
    wait: &Arc<SckWait>,
) -> bool {
    // SAFETY: completion handler 传入的 content 是有效对象或空指针。
    let Some(content) = (unsafe { Retained::retain(content) }) else {
        return false;
    };
    // SAFETY: content 在本回调内保持存活，displays / windows 都是它拥有的集合。
    let displays: Vec<Retained<SCDisplay>> = unsafe { content.displays() }.iter().collect();
    let display_ids: Vec<u32> = displays
        .iter()
        .map(|display| unsafe { display.displayID() })
        .collect();
    let Some(index) = sck_display_index(&display_ids, display_id) else {
        return false;
    };
    let display = &displays[index];

    // 排除本应用窗口：按进程号匹配，避免截到覆盖窗、贴图或菜单栏面板。
    // 进程号用于排除自身窗口；pid_t 是 32 位，实际进程号不会超出 i32 范围。
    let own_pid = std::process::id() as i32;
    let windows = unsafe { content.windows() };
    let own_windows: Vec<Retained<SCWindow>> = windows
        .iter()
        .filter(|window| {
            unsafe { window.owningApplication() }
                .is_some_and(|application| unsafe { application.processID() } == own_pid)
        })
        .collect();
    let excluded = NSArray::from_retained_slice(&own_windows);

    // SAFETY: display 来自 content.displays()，excluded 由本次调用创建并保持存活。
    let filter = unsafe {
        SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            display,
            &excluded,
        )
    };

    // SCStreamConfiguration 默认 1920×1080，必须显式改成显示器像素尺寸。
    let config = unsafe { SCStreamConfiguration::new() };
    // SAFETY: 配置对象在本次截图调用内保持存活；kCGColorSpaceSRGB 是系统静态常量，
    // 生命周期覆盖调用；Best 保证按显示器原生像素输出，避免 Nominal 缩放。
    unsafe {
        config.setWidth(width);
        config.setHeight(height);
        // 截图不应带鼠标指针，否则每张图都会多出一个箭头。
        config.setShowsCursor(false);
        config.setCaptureResolution(SCCaptureResolutionType::Best);
        // 统一输出 sRGB，和后续 PNG 保存、编辑器的色彩处理保持一致。
        config.setColorSpaceName(kCGColorSpaceSRGB);
    }

    let image_wait = Arc::clone(wait);
    let image_block: RcBlock<dyn Fn(*mut CGImage, *mut NSError)> =
        RcBlock::new(move |image: *mut CGImage, _error: *mut NSError| {
            image_wait.complete(SckImageRef::from_callback(image));
        });
    let image_handler: &block2::DynBlock<dyn Fn(*mut CGImage, *mut NSError)> = &image_block;
    // SAFETY: filter / config 在调用期间保持存活；系统会复制 completion handler，
    // 回调可能来自任意队列，结果只通过 SckWait 的互斥槽位交接。
    unsafe {
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
            &filter,
            &config,
            Some(image_handler),
        );
    }
    true
}

/// 用 ScreenCaptureKit 抓取指定显示器整屏（macOS 14+）。
///
/// `SCScreenshotManager` 只提供 completion-handler 形式的异步 API；本函数用 `block2`
/// 构造回调、用 `dispatch2` 信号量同步等待，最多等 [`SCK_CAPTURE_TIMEOUT_SECS`] 秒。
/// SCK 不可用、无权限、超时或回调报错时返回 `None`，由 [`capture_display`] 回退 Core Graphics。
/// 回调在系统队列执行，结果经互斥槽位交接；超时后迟到的图像会在回调线程释放，不泄漏、不 panic。
pub fn capture_display_sck(display_id: u32) -> Option<Capture> {
    if display_id == 0 || !sck_screenshot_class_available() {
        // 旧系统没有 SCScreenshotManager，直接失败回退。
        return None;
    }
    let width = CGDisplayPixelsWide(display_id);
    let height = CGDisplayPixelsHigh(display_id);
    if !valid_pixel_size(width as f64, height as f64) {
        return None;
    }

    let wait = Arc::new(SckWait::new());
    let content_wait = Arc::clone(&wait);
    let content_block: RcBlock<dyn Fn(*mut SCShareableContent, *mut NSError)> = RcBlock::new(
        move |content: *mut SCShareableContent, _error: *mut NSError| {
            if !start_sck_screenshot(content, display_id, width, height, &content_wait) {
                content_wait.complete(None);
            }
        },
    );
    let content_handler: &block2::DynBlock<dyn Fn(*mut SCShareableContent, *mut NSError)> =
        &content_block;
    // SAFETY: completion handler 由系统复制并在回调结束后释放；本函数等待结果后才返回。
    // ExcludingDesktopWindows = true 排除桌面图标层，OnScreenWindowsOnly = true 只枚举屏上窗口。
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true,
            true,
            content_handler,
        );
    }

    let timeout = DispatchTime::try_from(Duration::from_secs(SCK_CAPTURE_TIMEOUT_SECS)).ok()?;
    let wait_outcome = if wait.done.wait(timeout) == 0 {
        WaitOutcome::Signaled
    } else {
        WaitOutcome::TimedOut
    };
    let captured = wait
        .slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .resolve(wait_outcome)?;
    let image = captured.into_retained()?;
    capture_from_image(image, display_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_pixel_size_requires_finite_non_zero_frames() {
        assert!(valid_pixel_size(1.0, 1.0));
        assert!(valid_pixel_size(2560.0, 1440.0));
        assert!(!valid_pixel_size(0.0, 1440.0));
        assert!(!valid_pixel_size(2560.0, 0.0));
        assert!(!valid_pixel_size(0.5, 10.0));
        assert!(!valid_pixel_size(10.0, 0.5));
        assert!(!valid_pixel_size(f64::NAN, 10.0));
        assert!(!valid_pixel_size(10.0, f64::INFINITY));
    }

    #[test]
    fn capture_rect_rejects_zero_sized_rectangles() {
        // 纯参数校验，不触发系统抓屏，也不依赖屏幕录制权限。
        assert!(capture_rect_in_display(CGMainDisplayID(), 0, 0, 0, 10).is_none());
        assert!(capture_rect_in_display(CGMainDisplayID(), 0, 0, 10, 0).is_none());
    }

    #[test]
    fn capture_display_tolerates_missing_permission() {
        // CI 与未授权环境返回 None 属正常情况，不做成功断言。
        if let Some(captured) = capture_display(CGMainDisplayID()) {
            assert!(valid_pixel_size(
                captured.pixel_width,
                captured.pixel_height
            ));
            assert_eq!(captured.display_id, CGMainDisplayID());
        }
    }

    /// 构造过滤测试用的原始窗口条目。
    fn raw_window(
        window_id: u32,
        owner_pid: i32,
        owner: &str,
        title: &str,
        layer: i64,
        bounds: (f64, f64, f64, f64),
    ) -> RawWindow {
        RawWindow {
            window_id,
            owner_pid,
            owner: owner.to_string(),
            title: title.to_string(),
            layer,
            bounds,
        }
    }

    #[test]
    fn select_capture_windows_keeps_layer_order_and_filters_unusable_windows() {
        let raw = vec![
            raw_window(10, 100, "Finder", "桌面", 0, (0.0, 0.0, 1920.0, 1080.0)),
            raw_window(11, 200, "", "无主窗口", 0, (0.0, 0.0, 800.0, 600.0)),
            raw_window(12, 300, "Dock", "Dock", 20, (0.0, 0.0, 1920.0, 60.0)),
            raw_window(13, 400, "Tooltip", "", 0, (0.0, 0.0, 31.9, 600.0)),
            raw_window(14, 500, "PureShot", "覆盖窗", 0, (0.0, 0.0, 800.0, 600.0)),
            raw_window(15, 600, "Editor", "main.rs", 0, (10.0, 20.0, 1280.0, 720.0)),
        ];

        let selected = select_capture_windows(raw, 500);

        // 只保留标准层、有主且尺寸足够的窗口，顺序与系统返回的前后层级一致。
        assert_eq!(
            selected.iter().map(|w| w.window_id).collect::<Vec<_>>(),
            vec![10, 15]
        );
        assert_eq!(selected[1].owner, "Editor");
        assert_eq!(selected[1].title, "main.rs");
        assert_eq!(selected[1].bounds, (10.0, 20.0, 1280.0, 720.0));
    }

    #[test]
    fn window_is_capturable_enforces_layer_owner_size_and_own_pid() {
        let base = raw_window(1, 100, "App", "Title", 0, (0.0, 0.0, 32.0, 32.0));
        // 恰好 32×32 的窗口仍可作为截图目标。
        assert!(window_is_capturable(&base, 999));
        // 本应用自己的窗口要排除，避免截到覆盖窗或贴图。
        assert!(!window_is_capturable(&base, 100));
        assert!(!window_is_capturable(
            &raw_window(0, 100, "App", "Title", 0, (0.0, 0.0, 100.0, 100.0)),
            999
        ));
        assert!(!window_is_capturable(
            &raw_window(1, 100, "App", "Title", 1, (0.0, 0.0, 100.0, 100.0)),
            999
        ));
        assert!(!window_is_capturable(
            &raw_window(1, 100, "", "Title", 0, (0.0, 0.0, 100.0, 100.0)),
            999
        ));
        assert!(!window_is_capturable(
            &raw_window(1, 100, "App", "Title", 0, (0.0, 0.0, 31.9, 100.0)),
            999
        ));
        assert!(!window_is_capturable(
            &raw_window(1, 100, "App", "Title", 0, (0.0, 0.0, 100.0, f64::NAN)),
            999
        ));
    }

    /// 带丢弃计数的槽位值，用于验证结果在不同路径上被释放而不是泄漏。
    struct TrackedValue(std::rc::Rc<std::cell::Cell<usize>>);

    impl Drop for TrackedValue {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn slot_state_delivers_result_only_after_signal() {
        // 成功：回调写入后，等到信号才交付结果。
        let mut ready = SlotState::new();
        assert!(ready.complete(Some(7)).is_none());
        assert_eq!(ready.resolve(WaitOutcome::Signaled), Some(7));

        // 失败：回调报告错误后，即使等到信号也不交付。
        let mut failed: SlotState<i32> = SlotState::new();
        assert!(failed.complete(None).is_none());
        assert_eq!(failed.resolve(WaitOutcome::Signaled), None);

        // 信号先到但回调尚未写入：不交付未完成的结果。
        let mut pending: SlotState<i32> = SlotState::new();
        assert_eq!(pending.resolve(WaitOutcome::Signaled), None);
    }

    #[test]
    fn slot_state_timeout_abandons_and_releases_late_results() {
        let drops = std::rc::Rc::new(std::cell::Cell::new(0));

        // 等待超时后才完成的回调：结果交给回调线程释放，不再交付。
        let mut late: SlotState<TrackedValue> = SlotState::new();
        assert!(late.resolve(WaitOutcome::TimedOut).is_none());
        let unreceived = late.complete(Some(TrackedValue(std::rc::Rc::clone(&drops))));
        assert_eq!(drops.get(), 0);
        drop(unreceived);
        assert_eq!(drops.get(), 1);

        // 结果已写入但等待超时：结算时直接释放，避免 +1 引用泄漏。
        let mut ready: SlotState<TrackedValue> = SlotState::new();
        assert!(ready
            .complete(Some(TrackedValue(std::rc::Rc::clone(&drops))))
            .is_none());
        assert!(ready.resolve(WaitOutcome::TimedOut).is_none());
        assert_eq!(drops.get(), 2);
    }

    #[test]
    fn slot_state_treats_duplicate_completion_as_late() {
        let drops = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut slot: SlotState<TrackedValue> = SlotState::new();

        // 第一个结果正常保留；重复回调的新结果交回回调线程释放。
        assert!(slot
            .complete(Some(TrackedValue(std::rc::Rc::clone(&drops))))
            .is_none());
        let duplicate = slot.complete(Some(TrackedValue(std::rc::Rc::clone(&drops))));
        assert_eq!(drops.get(), 0);
        drop(duplicate);
        assert_eq!(drops.get(), 1);

        // 首个结果仍可交付，交付后由调用方释放。
        assert!(slot.resolve(WaitOutcome::Signaled).is_some());
        assert_eq!(drops.get(), 2);
    }

    #[test]
    fn sck_display_index_selects_matching_display() {
        assert_eq!(sck_display_index(&[1, 2, 3], 2), Some(1));
        assert_eq!(sck_display_index(&[7], 7), Some(0));
        // 目标不在列表、列表为空或目标是 kCGNullDirectDisplay 时都不选。
        assert_eq!(sck_display_index(&[1, 2, 3], 4), None);
        assert_eq!(sck_display_index(&[], 1), None);
        assert_eq!(sck_display_index(&[0, 1], 0), None);
    }
}
