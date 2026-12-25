//! 录屏结果窗口：预览播放、起止点裁剪与导出。
//!
//! 窗口由 thread_local 强持有并在下次打开时复用：上方是 `AVPlayer` +
//! `AVPlayerLayer` 的预览画面，下方是播放/暂停、起止点滑块与导出按钮。
//! 导出用 `AVAssetExportSession`（最高质量预设、QuickTime 容器），目标位置由
//! `NSSavePanel` 选择。
//!
//! 绑定说明：`objc2-av-foundation` 0.3.2 把 `AVAsset.duration` 与
//! `AVAssetExportSession.timeRange` 放在 `objc2-core-media` feature 之后，本 crate
//! 未启用该 feature。这里按 CoreMedia 公开且稳定的 C 布局在本地定义 `CMTime` /
//! `CMTimeRange`，通过 `msg_send!` 调用这两个方法，不新增依赖、不 panic；若系统
//! 拒绝调用，只表现为时长读取失败与导出禁用，并用提示告知用户。
//!
//! 播放与导出都不读取播放进度：预览只做播放/暂停，裁剪点以秒为单位由滑块给出。

use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::encode::{Encode, Encoding};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAlert, NSApplication, NSBackingStoreType, NSButton, NSModalResponseOK, NSOpenPanel,
    NSSavePanel, NSSlider, NSTextField, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_av_foundation::{
    AVAssetExportPresetHighestQuality, AVAssetExportSession, AVAssetExportSessionStatus,
    AVAsynchronousKeyValueLoading, AVFileTypeQuickTimeMovie, AVPlayer, AVPlayerLayer, AVURLAsset,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize,
    NSString, NSURL,
};

use crate::app::apply_window_theme;

/// 窗口标题。
const WINDOW_TITLE: &str = "录屏结果";
/// 窗口内容尺寸（点）；固定大小，控件按绝对坐标摆放。
const WINDOW_WIDTH: f64 = 720.0;
const WINDOW_HEIGHT: f64 = 560.0;
/// 底部控制区高度；其余区域留给预览画面。
const CONTROLS_HEIGHT: f64 = 170.0;
const VIDEO_HEIGHT: f64 = WINDOW_HEIGHT - CONTROLS_HEIGHT;
/// 页面内边距（点）。
const MARGIN: f64 = 16.0;
/// 裁剪允许的最短时长（秒）：太短的片段导出没有意义，也容易触发系统失败。
const MIN_CLIP_SECONDS: f64 = 0.5;

thread_local! {
    /// 录屏结果窗口；创建后一直保留，后续打开复用同一个窗口。
    static RESULT_WINDOW: RefCell<Option<Retained<RecordResultController>>> =
        const { RefCell::new(None) };
    /// 正在进行的导出会话；完成回调通知主线程后取走并展示结果。
    static EXPORTING: RefCell<Option<Retained<AVAssetExportSession>>> = const { RefCell::new(None) };
}

/// CoreMedia `CMTime` 的本地定义（`objc2-core-media` 未启用，见模块文档）。
///
/// 布局与 `objc2-core-media` 0.3.2 完全一致：`#[repr(C, packed(4))]`，
/// 字段依次为 int64 / int32 / uint32 / int64，共 24 字节、对齐 4。
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct CMTime {
    /// 时间值：`value / timescale` 即秒数。
    value: i64,
    /// 时间刻度，必须为正数。
    timescale: i32,
    /// 标志位；`CM_TIME_FLAG_VALID` 表示时间有效。
    flags: u32,
    /// 时间纪元，普通媒体时间为 0。
    epoch: i64,
}

/// CoreMedia `CMTime` 的有效标志位（`kCMTimeFlags_Valid`）。
const CM_TIME_FLAG_VALID: u32 = 1;
/// 构造裁剪时间使用的刻度；600 是 CoreMedia 推荐的影片时间刻度。
const CM_TIME_TIMESCALE: i32 = 600;

// SAFETY: 布局与 objc2-core-media 的 CMTime 一致，编码与系统 @encode 结果匹配
// （匿名结构体，字段依次为 i64/i32/u32/i64）。
unsafe impl Encode for CMTime {
    const ENCODING: Encoding = Encoding::Struct(
        "?",
        &[i64::ENCODING, i32::ENCODING, u32::ENCODING, i64::ENCODING],
    );
}

/// CoreMedia `CMTimeRange` 的本地定义：起点 + 时长。
#[repr(C)]
#[derive(Clone, Copy)]
struct CMTimeRange {
    /// 起始时间。
    start: CMTime,
    /// 持续时长。
    duration: CMTime,
}

// SAFETY: 布局与 objc2-core-media 的 CMTimeRange 一致（两个 CMTime 依次排列）。
unsafe impl Encode for CMTimeRange {
    const ENCODING: Encoding = Encoding::Struct("?", &[CMTime::ENCODING, CMTime::ENCODING]);
}

/// 纯函数：把起止秒数收敛到 `[0, total]`，并保证结束比开始至少晚 [`MIN_CLIP_SECONDS`]。
///
/// 总时长不是有限值或短于最短裁剪时长时返回 `None`（不可导出）。非有限的
/// 起止点按缺省值处理：起点取 0，终点取总时长；结果始终满足 `start < end`。
fn normalize_range(start: f64, end: f64, total: f64) -> Option<(f64, f64)> {
    if !total.is_finite() || total < MIN_CLIP_SECONDS {
        return None;
    }
    let start = if start.is_finite() { start } else { 0.0 };
    let end = if end.is_finite() { end } else { total };
    let start = start.clamp(0.0, total - MIN_CLIP_SECONDS);
    let end = end.clamp(start + MIN_CLIP_SECONDS, total);
    Some((start, end))
}

/// 纯函数：把秒数格式化成 `mm:ss` 或 `h:mm:ss`；无效值显示 `00:00`。
fn format_seconds(seconds: f64) -> String {
    let total = if seconds.is_finite() && seconds > 0.0 {
        seconds.round() as u64
    } else {
        0
    };
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// 纯函数：把秒数转成 `CMTime`（刻度 600，四舍五入到最近的刻度）。
fn cm_time(seconds: f64) -> CMTime {
    let value = if seconds.is_finite() && seconds > 0.0 {
        (seconds * f64::from(CM_TIME_TIMESCALE)).round() as i64
    } else {
        0
    };
    CMTime {
        value,
        timescale: CM_TIME_TIMESCALE,
        flags: CM_TIME_FLAG_VALID,
        epoch: 0,
    }
}

/// 纯函数：把起止秒数转成导出用的时间范围。
fn cm_time_range(start: f64, end: f64) -> CMTimeRange {
    CMTimeRange {
        start: cm_time(start),
        duration: cm_time((end - start).max(0.0)),
    }
}

/// 纯函数：`CMTime` 转秒数；刻度无效或结果非正时返回 `None`。
fn cm_time_seconds(time: CMTime) -> Option<f64> {
    let timescale = time.timescale;
    if timescale <= 0 {
        return None;
    }
    let seconds = time.value as f64 / f64::from(timescale);
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

/// 纯函数：导出文件名的默认值，沿用源文件名并加 `-clip` 后缀。
fn export_file_name(video: &Path) -> String {
    let stem = video
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "record".to_string());
    format!("{stem}-clip.mov")
}

/// 两个路径是否指向同一个文件。
///
/// 优先比较文件元数据里的设备号与 inode：大小写不敏感卷（macOS 默认 APFS）
/// 和 Unicode 归一化差异不会改变同一文件的判定。任一侧不存在时退回
/// `std::fs::canonicalize` 解析符号链接与 `..`（macOS 上 `/var` 实际指向
/// `/private/var`），解析失败时退回字面比较。
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    if let (Ok(meta_a), Ok(meta_b)) = (std::fs::metadata(a), std::fs::metadata(b)) {
        // inode 为 0 表示文件系统不提供稳定的 inode（部分网络卷），不能据此下结论。
        if meta_a.ino() != 0 {
            return meta_a.dev() == meta_b.dev() && meta_a.ino() == meta_b.ino();
        }
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(canonical_a), Ok(canonical_b)) => canonical_a == canonical_b,
        _ => a == b,
    }
}

/// 读取视频总时长；只在 `duration` 键异步加载完成后调用。
///
/// `duration` 属性在绑定中不可见（见模块文档），这里用 `msg_send!` 调用。
// SAFETY: 调用方保证 asset 已加载完 duration 键；返回值按本地 CMTime 布局解释。
unsafe fn asset_duration_seconds(asset: &AVURLAsset) -> Option<f64> {
    let time: CMTime = msg_send![asset, duration];
    cm_time_seconds(time)
}

/// 把路径转成文件 URL；路径不是合法 UTF-8 时返回 `None`。
fn file_url(path: &Path) -> Option<Retained<NSURL>> {
    let text = path.to_str()?;
    Some(NSURL::fileURLWithPath(&NSString::from_str(text)))
}

/// 构造一个内容区域矩形。
fn frame(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

/// 把具体的 Objective-C 对象借用为 `AnyObject`。
fn as_any_object<T: Message>(object: &T) -> &AnyObject {
    // SAFETY: 所有 Objective-C 对象共享同一指针表示，返回引用与输入借用同生命周期。
    unsafe { &*(object as *const T as *const AnyObject) }
}

/// 简单信息提示；本模块不依赖 app 壳层的私有提示函数。
fn show_info_alert(mtm: MainThreadMarker, title: &str, message: &str) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    alert.addButtonWithTitle(&NSString::from_str("好"));
    alert.runModal();
}

/// 限制打开/保存面板只显示 `.mov` 文件。
///
/// 现有依赖没有 UniformTypeIdentifiers 绑定，沿用受支持的扩展名过滤。
#[allow(deprecated)]
fn set_mov_file_types(panel: &NSSavePanel) {
    let mov = NSString::from_str("mov");
    let types = NSArray::from_slice(&[&*mov]);
    panel.setAllowedFileTypes(Some(&types));
}

/// 菜单「录屏结果…」入口：选择 `.mov` 后打开结果窗口。
pub fn open_file_panel(mtm: MainThreadMarker) {
    // Accessory 激活策略下先激活应用，避免面板被其他应用压住。
    NSApplication::sharedApplication(mtm).activate();
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setResolvesAliases(true);
    set_mov_file_types(&panel);
    if panel.runModal() != NSModalResponseOK {
        return;
    }
    let Some(url) = panel.URL() else {
        return;
    };
    let Some(path) = url.path() else {
        show_info_alert(mtm, WINDOW_TITLE, "所选文件没有本地路径。");
        return;
    };
    let path = PathBuf::from(path.to_string());
    if !path.is_file() {
        show_info_alert(mtm, WINDOW_TITLE, "所选文件不存在或不是普通文件。");
        return;
    }
    open(mtm, &path);
}

/// 打开（或复用）录屏结果窗口并载入视频。
pub fn open(mtm: MainThreadMarker, video: &Path) {
    NSApplication::sharedApplication(mtm).activate();
    let existing = RESULT_WINDOW.with(|slot| slot.borrow().clone());
    if let Some(controller) = existing {
        controller.load_video(video);
        if let Some(window) = controller.window() {
            window.makeKeyAndOrderFront(None);
        }
        return;
    }

    let controller = RecordResultController::new(mtm);
    let window = build_window(mtm, &controller);
    controller.attach_window(window.clone());
    controller.load_video(video);
    RESULT_WINDOW.with(|slot| *slot.borrow_mut() = Some(controller));
    window.makeKeyAndOrderFront(None);
}

/// 创建结果窗口：标题、关闭时只收起不释放，并套用已保存的主题。
fn build_window(mtm: MainThreadMarker, controller: &RecordResultController) -> Retained<NSWindow> {
    // SAFETY: 内容矩形、样式掩码与 backing 类型合法；窗口随后由 controller 强持有。
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: 关闭只收起窗口，生命周期由 thread_local 中的 controller 管理。
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str(WINDOW_TITLE));
    window.setContentView(Some(controller.content_view()));
    window.setDelegate(Some(ProtocolObject::from_ref(controller)));
    window.center();
    apply_window_theme(&window);
    window
}

/// 主线程收到时长加载完成通知后更新界面；代次号不匹配说明已换了视频，直接忽略。
fn apply_loaded_duration(generation: u64) {
    let Some(_mtm) = MainThreadMarker::new() else {
        return;
    };
    RESULT_WINDOW.with(|slot| {
        let borrow = slot.borrow();
        let Some(controller) = borrow.as_ref() else {
            return;
        };
        if controller.ivars().load_generation.get() != generation {
            return;
        }
        let duration = controller
            .ivars()
            .asset
            .borrow()
            .as_ref()
            .and_then(|asset| unsafe { asset_duration_seconds(asset) });
        controller.apply_duration(duration);
    });
}

/// 主线程收到导出完成通知后展示结果；会话已由 [`EXPORTING`] 持有到此刻。
fn finish_export() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let session = EXPORTING.with(|slot| slot.borrow_mut().take());
    let Some(session) = session else {
        return;
    };
    let status = unsafe { session.status() };
    if status == AVAssetExportSessionStatus::Completed {
        // SAFETY: 会话在完成状态下读取输出位置，只读访问。
        let output = unsafe { session.outputURL() }
            .and_then(|url| url.path())
            .map(|path| path.to_string())
            .unwrap_or_else(|| "（未知路径）".to_string());
        show_info_alert(mtm, "导出完成", &format!("已导出：{output}"));
    } else {
        let reason = unsafe { session.error() }
            .map(|error| error.localizedDescription().to_string())
            .unwrap_or_else(|| "系统没有返回具体原因".to_string());
        show_info_alert(
            mtm,
            "导出失败",
            &format!("导出没有完成：{reason}\n可以调整起止点后重试。"),
        );
    }
}

/// 结果窗口的状态与控件。
struct RecordResultIvars {
    /// 窗口在创建后回填；按钮与窗口代理都需要它。
    window: OnceCell<Retained<NSWindow>>,
    content: Retained<NSView>,
    video_view: Retained<NSView>,
    play_button: Retained<NSButton>,
    time_label: Retained<NSTextField>,
    start_slider: Retained<NSSlider>,
    end_slider: Retained<NSSlider>,
    start_value_label: Retained<NSTextField>,
    end_value_label: Retained<NSTextField>,
    export_button: Retained<NSButton>,
    reveal_button: Retained<NSButton>,
    close_button: Retained<NSButton>,
    /// 当前视频的播放器与预览层；换视频时替换播放器、复用图层。
    player: RefCell<Option<Retained<AVPlayer>>>,
    player_layer: RefCell<Option<Retained<AVPlayerLayer>>>,
    /// 当前视频资产，导出时直接复用。
    asset: RefCell<Option<Retained<AVURLAsset>>>,
    video_path: RefCell<PathBuf>,
    /// 已读取到的总时长（秒）；0 表示未知。
    duration: Cell<f64>,
    /// 视频加载代次；迟到的时长回调按它丢弃。
    load_generation: Cell<u64>,
}

define_class!(
    // SAFETY: NSObject 与 NSWindowDelegate 都没有额外子类化要求，本类不实现 Drop。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RecordResultIvars]
    struct RecordResultController;

    // SAFETY: NSObjectProtocol 没有安全要求。
    unsafe impl NSObjectProtocol for RecordResultController {}

    // SAFETY: 只实现关闭通知，用来暂停播放；不改变窗口生命周期。
    unsafe impl NSWindowDelegate for RecordResultController {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            if let Some(player) = self.ivars().player.borrow().as_ref() {
                // SAFETY: 主线程暂停播放，符合旧版 macOS 对 AVPlayer 的主线程要求。
                unsafe { player.pause() };
            }
            self.ivars()
                .play_button
                .setTitle(&NSString::from_str("播放"));
        }
    }

    impl RecordResultController {
        /// 播放/暂停切换。
        #[unsafe(method(togglePlay:))]
        fn toggle_play(&self, _sender: Option<&AnyObject>) {
            let Some(player) = self.ivars().player.borrow().clone() else {
                return;
            };
            // SAFETY: 主线程读取速率并播放/暂停，符合 AVPlayer 的线程要求。
            let playing = unsafe { player.rate() } > 0.0;
            if playing {
                // SAFETY: 同上。
                unsafe { player.pause() };
                self.ivars()
                    .play_button
                    .setTitle(&NSString::from_str("播放"));
            } else {
                // SAFETY: 同上。
                unsafe { player.play() };
                self.ivars()
                    .play_button
                    .setTitle(&NSString::from_str("暂停"));
            }
        }

        /// 起止点滑块变化：把两个值收敛到合法范围并刷新文本。
        #[unsafe(method(slidersChanged:))]
        fn sliders_changed(&self, _sender: Option<&AnyObject>) {
            let total = self.ivars().duration.get();
            let Some((start, end)) = normalize_range(
                self.ivars().start_slider.doubleValue(),
                self.ivars().end_slider.doubleValue(),
                total,
            ) else {
                return;
            };
            // 程序化写回不会触发 action，避免递归。
            self.ivars().start_slider.setDoubleValue(start);
            self.ivars().end_slider.setDoubleValue(end);
            self.update_range_labels(start, end);
        }

        /// 导出当前起止点之间的片段到用户选择的位置。
        #[unsafe(method(exportMovie:))]
        fn export_movie(&self, _sender: Option<&AnyObject>) {
            let mtm = self.mtm();
            if EXPORTING.with(|slot| slot.borrow().is_some()) {
                show_info_alert(mtm, "导出", "已经有一个导出任务在进行，请稍候。");
                return;
            }
            let Some(asset) = self.ivars().asset.borrow().clone() else {
                show_info_alert(mtm, "导出", "视频还没有加载完成，请稍候再试。");
                return;
            };
            let total = self.ivars().duration.get();
            let start = self.ivars().start_slider.doubleValue();
            let end = self.ivars().end_slider.doubleValue();
            let Some((start, end)) = normalize_range(start, end, total) else {
                show_info_alert(mtm, "导出", "视频时长无效或短于 0.5 秒，无法导出。");
                return;
            };
            let source = self.ivars().video_path.borrow().clone();
            let Some(url) = self.pick_export_url(&source) else {
                return;
            };
            // SAFETY: 预设名是系统导出的只读常量；资产已加载完成。
            let Some(session) = (unsafe {
                AVAssetExportSession::exportSessionWithAsset_presetName(
                    &asset,
                    AVAssetExportPresetHighestQuality,
                )
            }) else {
                show_info_alert(mtm, "导出失败", "系统无法为该视频创建导出会话。");
                return;
            };
            let Some(path) = url.path() else {
                show_info_alert(mtm, "导出失败", "所选位置不是有效的本地文件路径。");
                return;
            };
            let path = PathBuf::from(path.to_string());
            // 目标与源视频是同一文件时不能删除：保存面板默认就落在源目录，
            // 用户把名字改回源文件名时先删再导出会直接丢掉原片。
            if same_file(&path, &source) {
                show_info_alert(mtm, "导出", "不能覆盖源视频，请换一个文件名。");
                return;
            }
            // AVAssetExportSession 要求输出文件不存在；保存面板确认过覆盖后再删除。
            if path.exists() {
                if let Err(err) = std::fs::remove_file(&path) {
                    show_info_alert(mtm, "导出失败", &format!("无法覆盖已有文件：{err}"));
                    return;
                }
            }
            // SAFETY: MOV 是该预设支持的容器；timeRange 绑定被 feature 关闭，按本地
            // CMTimeRange 布局通过 msg_send 设置。输出 URL 在导出开始前设置。
            unsafe {
                session.setOutputURL(Some(&url));
                session.setOutputFileType(AVFileTypeQuickTimeMovie);
                let _: () = msg_send![&*session, setTimeRange: cm_time_range(start, end)];
            }
            // 会话必须保留到完成回调触发，否则 AVFoundation 会提前释放导出任务。
            EXPORTING.with(|slot| *slot.borrow_mut() = Some(session.clone()));
            let block = RcBlock::new(|| {
                DispatchQueue::main().exec_async(finish_export);
            });
            // SAFETY: 完成回调只把通知转发到主线程；会话由 EXPORTING 槽位持有。
            unsafe { session.exportAsynchronouslyWithCompletionHandler(&block) };
        }

        /// 在访达中定位源视频。
        #[unsafe(method(revealInFinder:))]
        fn reveal_in_finder(&self, _sender: Option<&AnyObject>) {
            let path = self.ivars().video_path.borrow().clone();
            let path_text = NSString::from_str(&path.display().to_string());
            NSWorkspace::sharedWorkspace()
                .selectFile_inFileViewerRootedAtPath(Some(&path_text), &NSString::from_str(""));
        }

        /// 关闭按钮：暂停播放并收起窗口，保留实例供下次复用。
        #[unsafe(method(closeResultWindow:))]
        fn close_result_window(&self, _sender: Option<&AnyObject>) {
            if let Some(player) = self.ivars().player.borrow().as_ref() {
                // SAFETY: 主线程暂停播放。
                unsafe { player.pause() };
            }
            if let Some(window) = self.window() {
                window.orderOut(None);
            }
        }
    }
);

impl RecordResultController {
    /// 创建窗口内容与全部控件；target/action 在 `init` 之后绑定。
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let content = NSView::initWithFrame(
            NSView::alloc(mtm),
            frame(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT),
        );

        let video_view = NSView::initWithFrame(
            NSView::alloc(mtm),
            frame(0.0, CONTROLS_HEIGHT, WINDOW_WIDTH, VIDEO_HEIGHT),
        );
        // AVPlayerLayer 需要宿主视图有 backing layer。
        video_view.setWantsLayer(true);
        content.addSubview(&video_view);

        let play_button = make_button(mtm, "播放", frame(MARGIN, 128.0, 84.0, 28.0));
        content.addSubview(&play_button);
        let time_label = make_label(mtm, "正在读取时长…", frame(108.0, 132.0, 300.0, 20.0));
        content.addSubview(&time_label);

        let start_title = make_label(mtm, "起点", frame(MARGIN, 98.0, 40.0, 20.0));
        content.addSubview(&start_title);
        let start_slider = make_slider(mtm, frame(60.0, 92.0, 500.0, 24.0));
        content.addSubview(&start_slider);
        let start_value_label = make_label(mtm, "--:--", frame(570.0, 98.0, 134.0, 20.0));
        content.addSubview(&start_value_label);

        let end_title = make_label(mtm, "终点", frame(MARGIN, 64.0, 40.0, 20.0));
        content.addSubview(&end_title);
        let end_slider = make_slider(mtm, frame(60.0, 58.0, 500.0, 24.0));
        content.addSubview(&end_slider);
        let end_value_label = make_label(mtm, "--:--", frame(570.0, 64.0, 134.0, 20.0));
        content.addSubview(&end_value_label);

        let export_button = make_button(mtm, "导出…", frame(MARGIN, 16.0, 110.0, 30.0));
        content.addSubview(&export_button);
        let reveal_button = make_button(mtm, "打开所在目录", frame(134.0, 16.0, 140.0, 30.0));
        content.addSubview(&reveal_button);
        let close_button = make_button(mtm, "关闭", frame(282.0, 16.0, 90.0, 30.0));
        content.addSubview(&close_button);

        let this = Self::alloc(mtm).set_ivars(RecordResultIvars {
            window: OnceCell::new(),
            content,
            video_view,
            play_button,
            time_label,
            start_slider,
            end_slider,
            start_value_label,
            end_value_label,
            export_button,
            reveal_button,
            close_button,
            player: RefCell::new(None),
            player_layer: RefCell::new(None),
            asset: RefCell::new(None),
            video_path: RefCell::new(PathBuf::new()),
            duration: Cell::new(0.0),
            load_generation: Cell::new(0),
        });
        // SAFETY: NSObject 的 init 签名正确。
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.wire_actions();
        this
    }

    /// 把按钮与滑块的 target/action 指向自身。
    fn wire_actions(&self) {
        let target = as_any_object(self);
        // SAFETY: target 是本类实例，各选择器都在本类实现；控件的 target 是弱引用，
        // 由 thread_local 中的 controller 强持有。
        unsafe {
            self.ivars().play_button.setTarget(Some(target));
            self.ivars().play_button.setAction(Some(sel!(togglePlay:)));
            self.ivars().start_slider.setTarget(Some(target));
            self.ivars()
                .start_slider
                .setAction(Some(sel!(slidersChanged:)));
            self.ivars().end_slider.setTarget(Some(target));
            self.ivars()
                .end_slider
                .setAction(Some(sel!(slidersChanged:)));
            self.ivars().export_button.setTarget(Some(target));
            self.ivars()
                .export_button
                .setAction(Some(sel!(exportMovie:)));
            self.ivars().reveal_button.setTarget(Some(target));
            self.ivars()
                .reveal_button
                .setAction(Some(sel!(revealInFinder:)));
            self.ivars().close_button.setTarget(Some(target));
            self.ivars()
                .close_button
                .setAction(Some(sel!(closeResultWindow:)));
        }
    }

    /// 在执行 `init` 之后回填窗口引用。
    fn attach_window(&self, window: Retained<NSWindow>) {
        let _ = self.ivars().window.set(window);
    }

    fn window(&self) -> Option<Retained<NSWindow>> {
        self.ivars().window.get().cloned()
    }

    fn content_view(&self) -> &NSView {
        &self.ivars().content
    }

    /// 载入（或替换）视频：重建播放器、复用预览层、异步读取时长。
    fn load_video(&self, video: &Path) {
        if let Some(player) = self.ivars().player.borrow().as_ref() {
            // SAFETY: 主线程暂停旧播放器。
            unsafe { player.pause() };
        }
        self.ivars()
            .play_button
            .setTitle(&NSString::from_str("播放"));
        let Some(url) = file_url(video) else {
            show_info_alert(
                self.mtm(),
                WINDOW_TITLE,
                "视频路径不是有效的 UTF-8，无法打开。",
            );
            return;
        };

        // 新一轮加载：先回到「时长未知」状态，旧回调按代次号丢弃。
        let generation = self.ivars().load_generation.get().wrapping_add(1);
        self.ivars().load_generation.set(generation);
        self.ivars().duration.set(0.0);
        *self.ivars().video_path.borrow_mut() = video.to_path_buf();
        self.ivars().start_slider.setMaxValue(1.0);
        self.ivars().end_slider.setMaxValue(1.0);
        self.ivars().start_slider.setDoubleValue(0.0);
        self.ivars().end_slider.setDoubleValue(1.0);
        self.ivars().start_slider.setEnabled(false);
        self.ivars().end_slider.setEnabled(false);
        self.ivars().export_button.setEnabled(false);
        self.ivars()
            .time_label
            .setStringValue(&NSString::from_str("正在读取时长…"));
        self.ivars()
            .start_value_label
            .setStringValue(&NSString::from_str("--:--"));
        self.ivars()
            .end_value_label
            .setStringValue(&NSString::from_str("--:--"));

        // SAFETY: 在主线程创建播放器；URL 来自本地文件路径。
        let player = unsafe { AVPlayer::playerWithURL(&url, self.mtm()) };
        let existing_layer = self.ivars().player_layer.borrow().clone();
        if let Some(layer) = existing_layer {
            // SAFETY: 主线程替换预览层播放器。
            unsafe { layer.setPlayer(Some(&player)) };
        } else {
            // SAFETY: 同上；预览层随后挂到视图的 backing layer 上。
            let layer = unsafe { AVPlayerLayer::playerLayerWithPlayer(Some(&player)) };
            // CALayer.setFrame: 的绑定依赖本 crate 未启用的 objc2-core-foundation
            // feature，这里用 msg_send 设置与视图同尺寸的固定画面区域。
            let bounds = self.ivars().video_view.bounds();
            // SAFETY: bounds 是合法的 CGRect，layer 是有效的 CALayer 子类。
            let _: () = unsafe { msg_send![&*layer, setFrame: bounds] };
            if let Some(root) = self.ivars().video_view.layer() {
                root.addSublayer(&layer);
            }
            *self.ivars().player_layer.borrow_mut() = Some(layer);
        }
        *self.ivars().player.borrow_mut() = Some(player);

        // SAFETY: 只创建本地文件资产，不访问网络。
        let asset = unsafe { AVURLAsset::URLAssetWithURL_options(&url, None) };
        *self.ivars().asset.borrow_mut() = Some(asset.clone());
        let key = NSString::from_str("duration");
        let keys = NSArray::from_slice(&[&*key]);
        let block = RcBlock::new(move || {
            // 回调可能来自任意队列：只把代次号送回主线程，不在这里触碰 AppKit。
            DispatchQueue::main().exec_async(move || apply_loaded_duration(generation));
        });
        // SAFETY: 仅请求 duration 键；完成回调是 sendable 的纯转发闭包。
        unsafe {
            asset.loadValuesAsynchronouslyForKeys_completionHandler(&keys, Some(&block));
        }
    }

    /// 应用读取到的总时长：合法时启用裁剪控件，否则保持禁用并提示。
    fn apply_duration(&self, duration: Option<f64>) {
        let Some(total) = duration.filter(|total| *total >= MIN_CLIP_SECONDS) else {
            self.ivars().duration.set(0.0);
            self.ivars()
                .time_label
                .setStringValue(&NSString::from_str("无法读取视频时长，不能裁剪导出"));
            return;
        };
        self.ivars().duration.set(total);
        self.ivars().start_slider.setMaxValue(total);
        self.ivars().end_slider.setMaxValue(total);
        self.ivars().start_slider.setEnabled(true);
        self.ivars().end_slider.setEnabled(true);
        self.ivars().export_button.setEnabled(true);
        let (start, end) = normalize_range(0.0, total, total).unwrap_or((0.0, total));
        self.ivars().start_slider.setDoubleValue(start);
        self.ivars().end_slider.setDoubleValue(end);
        self.ivars()
            .time_label
            .setStringValue(&NSString::from_str(&format!(
                "总时长 {}",
                format_seconds(total)
            )));
        self.update_range_labels(start, end);
    }

    /// 刷新起止点文本。
    fn update_range_labels(&self, start: f64, end: f64) {
        self.ivars()
            .start_value_label
            .setStringValue(&NSString::from_str(&format!(
                "起点 {}",
                format_seconds(start)
            )));
        self.ivars()
            .end_value_label
            .setStringValue(&NSString::from_str(&format!(
                "终点 {}",
                format_seconds(end)
            )));
    }

    /// 弹出保存面板选择导出位置；默认目录为源视频所在目录。
    fn pick_export_url(&self, source: &Path) -> Option<Retained<NSURL>> {
        let panel = NSSavePanel::savePanel(self.mtm());
        panel.setNameFieldStringValue(&NSString::from_str(&export_file_name(source)));
        panel.setCanCreateDirectories(true);
        if let Some(parent_url) = source.parent().and_then(file_url) {
            panel.setDirectoryURL(Some(&parent_url));
        }
        set_mov_file_types(&panel);
        if panel.runModal() != NSModalResponseOK {
            return None;
        }
        panel.URL()
    }
}

/// 创建标题按钮；target/action 稍后统一绑定。
fn make_button(mtm: MainThreadMarker, title: &str, rect: NSRect) -> Retained<NSButton> {
    // SAFETY: 只创建按钮，target 传空并在 wire_actions 中补上。
    let button = unsafe {
        NSButton::buttonWithTitle_target_action(&NSString::from_str(title), None, None, mtm)
    };
    button.setFrame(rect);
    button
}

/// 创建不可编辑的文本标签。
fn make_label(mtm: MainThreadMarker, text: &str, rect: NSRect) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFrame(rect);
    label
}

/// 创建连续触发的滑块；时长读取完成前保持禁用。
fn make_slider(mtm: MainThreadMarker, rect: NSRect) -> Retained<NSSlider> {
    let slider = NSSlider::initWithFrame(NSSlider::alloc(mtm), rect);
    slider.setMinValue(0.0);
    slider.setMaxValue(1.0);
    slider.setDoubleValue(0.0);
    slider.setContinuous(true);
    slider.setEnabled(false);
    slider
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_range_clamps_to_duration() {
        // 终点超出总时长时压到末尾；负起点抬到 0。
        assert_eq!(normalize_range(0.0, 999.0, 10.0), Some((0.0, 10.0)));
        assert_eq!(normalize_range(-5.0, 4.0, 10.0), Some((0.0, 4.0)));
        // 起点超过 total - 最短时长时压回，终点不越过总时长。
        assert_eq!(normalize_range(10.0, 10.0, 10.0), Some((9.5, 10.0)));
    }

    #[test]
    fn normalize_range_enforces_minimum_span_and_order() {
        // 结束不比开始晚 0.5 秒时，向后推到最短跨度。
        assert_eq!(normalize_range(3.0, 3.1, 10.0), Some((3.0, 3.5)));
        // 结束早于开始时，保留起点并抬起终点。
        assert_eq!(normalize_range(4.0, 1.0, 10.0), Some((4.0, 4.5)));
        // 结果始终满足 end > start 且落在 [0, total] 内。
        let (start, end) = normalize_range(9.9, 0.0, 10.0).unwrap();
        assert!(end > start);
        assert!(start >= 0.0 && end <= 10.0);
    }

    #[test]
    fn normalize_range_rejects_invalid_duration() {
        assert_eq!(normalize_range(0.0, 1.0, 0.0), None);
        assert_eq!(normalize_range(0.0, 1.0, 0.4), None);
        assert_eq!(normalize_range(0.0, 1.0, f64::NAN), None);
        assert_eq!(normalize_range(0.0, 1.0, f64::INFINITY), None);
        // 非有限的起止点回落到缺省值，总时长合法时仍可导出。
        assert_eq!(normalize_range(f64::NAN, f64::NAN, 2.0), Some((0.0, 2.0)));
    }

    #[test]
    fn format_seconds_matches_clock_style() {
        assert_eq!(format_seconds(0.0), "00:00");
        assert_eq!(format_seconds(65.4), "01:05");
        assert_eq!(format_seconds(3725.0), "1:02:05");
        // 无效值统一显示 00:00，不产生 NaN 文本。
        assert_eq!(format_seconds(f64::NAN), "00:00");
        assert_eq!(format_seconds(-3.0), "00:00");
    }

    #[test]
    fn cm_time_uses_600_timescale_and_valid_flag() {
        // packed 结构体不能对字段取引用，先按值复制到局部变量再断言。
        let time = cm_time(1.5);
        let value = time.value;
        let timescale = time.timescale;
        let flags = time.flags;
        let epoch = time.epoch;
        assert_eq!(value, 900);
        assert_eq!(timescale, 600);
        assert_eq!(flags, CM_TIME_FLAG_VALID);
        assert_eq!(epoch, 0);
        // 非法输入不产生 NaN 时间值。
        let invalid_value = cm_time(f64::NAN).value;
        assert_eq!(invalid_value, 0);

        let range = cm_time_range(1.0, 2.5);
        let start = range.start;
        let duration = range.duration;
        let start_value = start.value;
        let duration_value = duration.value;
        assert_eq!(start_value, 600);
        assert_eq!(duration_value, 900);
        // 结束早于开始时不给负时长。
        let reversed = cm_time_range(3.0, 1.0).duration;
        let reversed_value = reversed.value;
        assert_eq!(reversed_value, 0);
    }

    #[test]
    fn cm_time_seconds_reads_rational_time() {
        assert_eq!(cm_time_seconds(cm_time(2.5)), Some(2.5));
        // 刻度为 0 或负值视为无效。
        let invalid = CMTime {
            value: 600,
            timescale: 0,
            flags: CM_TIME_FLAG_VALID,
            epoch: 0,
        };
        assert_eq!(cm_time_seconds(invalid), None);
    }

    #[test]
    fn cm_time_layout_matches_core_media() {
        // 与 objc2-core-media 0.3.2 的 C 布局保持一致；布局变化会破坏 FFI 调用。
        assert_eq!(std::mem::size_of::<CMTime>(), 24);
        assert_eq!(std::mem::align_of::<CMTime>(), 4);
        assert_eq!(std::mem::offset_of!(CMTime, value), 0);
        assert_eq!(std::mem::offset_of!(CMTime, timescale), 8);
        assert_eq!(std::mem::offset_of!(CMTime, flags), 12);
        assert_eq!(std::mem::offset_of!(CMTime, epoch), 16);
        assert_eq!(std::mem::size_of::<CMTimeRange>(), 48);
        assert_eq!(std::mem::offset_of!(CMTimeRange, start), 0);
        assert_eq!(std::mem::offset_of!(CMTimeRange, duration), 24);
    }

    #[test]
    fn export_file_name_keeps_source_stem() {
        assert_eq!(
            export_file_name(Path::new("/tmp/record-123.mov")),
            "record-123-clip.mov"
        );
        assert_eq!(export_file_name(Path::new("")), "record-clip.mov");
    }

    #[test]
    fn same_file_resolves_equivalent_paths() {
        let dir = std::env::temp_dir().join(format!("pureshot-same-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).expect("创建测试目录失败");
        let video = dir.join("record.mov");
        std::fs::write(&video, b"mov").expect("写入测试文件失败");
        let other = dir.join("other.mov");
        std::fs::write(&other, b"mov").expect("写入测试文件失败");

        assert!(same_file(&video, &video));
        // 含 `..` 的等价路径必须解析到同一文件，否则会误判为不同文件。
        assert!(same_file(
            &video,
            &dir.join("sub").join("..").join("record.mov")
        ));
        assert!(!same_file(&video, &other));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_file_matches_different_spellings() {
        let dir = std::env::temp_dir().join(format!(
            "pureshot-same-file-spellings-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).expect("创建测试目录失败");
        let video = dir.join("record.mov");
        std::fs::write(&video, b"mov").expect("写入测试文件失败");

        // `./`、`..`、重复分隔符与尾随斜杠都指向同一文件。
        assert!(same_file(&dir.join(".").join("record.mov"), &video));
        assert!(same_file(
            &dir.join("sub").join("..").join("record.mov"),
            &video
        ));
        assert!(same_file(
            &dir.join("sub").join("..").join(".").join("record.mov"),
            &video
        ));
        assert!(same_file(&video.join(""), &video));

        // 大小写不敏感卷（macOS 默认 APFS）上大小写不同仍是同一文件；
        // 大小写敏感卷无法构造该场景，跳过断言。
        let upper = dir.join("RECORD.MOV");
        if std::fs::metadata(&upper).is_ok() {
            assert!(same_file(&upper, &video));
        }

        // 归一化不敏感的卷上 NFC / NFD 两种拼写也是同一文件。
        let composed = dir.join("caf\u{e9}.mov");
        std::fs::write(&composed, b"mov").expect("写入测试文件失败");
        let decomposed = dir.join("cafe\u{301}.mov");
        if std::fs::metadata(&decomposed).is_ok() {
            assert!(same_file(&composed, &decomposed));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
