//! 菜单栏应用壳层：状态栏菜单、动作轮询、全局热键与抓屏入口。

use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{SystemTime, UNIX_EPOCH};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAppearance, NSAppearanceCustomization,
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy,
    NSApplicationDelegate, NSColor, NSEvent, NSPasteboard, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPopUpButton, NSScreen, NSScreenSaverWindowLevel, NSWindow,
    NSWindowCollectionBehavior, NSWorkspace,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSSize, NSString, NSTimer, NSURL,
};

use crate::app_config::AppConfig;
use crate::capture;
use crate::config_store;
use crate::display;
use crate::history;
use crate::hotkey::{self, HotkeyManager};
use crate::long_capture::{self, ScrollCapture};
use crate::menu::{MenuAction, StatusMenu};
use crate::ocr;
use crate::overlay::{CaptureSlot, OverlayView, OverlayWindow};
use crate::pin;
use crate::png;
use crate::recording::{RecordingConfig, ScreenRecorder};
use crate::region_picker;
use crate::update_check::{self, UpdateInfo};

thread_local! {
    /// 全局热键回调只置位请求标志，截图动作统一在 NSTimer 轮询里执行（主线程）。
    static HOTKEY_CAPTURE_REQUESTED: Cell<bool> = const { Cell::new(false) };
    /// 后台翻译线程的结果通道；由 NSTimer 轮询取回并在主线程展示。
    static TRANSLATE_RESULT: RefCell<Option<Receiver<TranslateOutcome>>> = const { RefCell::new(None) };
}

/// 后台翻译完成后回主线程展示的结果。
enum TranslateOutcome {
    /// 译文（已复制到剪贴板）。
    Ok(String),
    /// 失败说明。
    Err(String),
}

/// 后台长截图结果：合成图与保存路径（保存失败时为 `None`）。
struct LongCaptureOutcome {
    capture: ScrollCapture,
    saved: Option<PathBuf>,
}

/// 后台录屏启动结果：成功时把录制器移回主线程继续持有。
enum RecordStartOutcome {
    Started(Box<ScreenRecorder>),
    Failed(String),
}

/// 后台更新检查结果：`Ok(Some)` 有新版本，`Ok(None)` 已是最新，`Err` 为失败说明。
type UpdateCheckResult = Result<Option<UpdateInfo>, String>;

#[derive(Default)]
struct DelegateIvars {
    /// 状态栏菜单与其动作接收端；两者必须一起存活。
    menu: OnceCell<(StatusMenu, Receiver<MenuAction>)>,
    /// 全局热键注册表，Drop 时自动注销。
    hotkeys: OnceCell<HotkeyManager>,
    /// 动作轮询定时器；由 Delegate 持有，避免只依赖 run loop 的保活。
    timer: OnceCell<Retained<NSTimer>>,
    overlay: RefCell<Option<Retained<OverlayWindow>>>,
    /// 覆盖层确认后的选区裁剪图槽位；与覆盖层视图共享，由 NSTimer 轮询取走。
    capture_result: CaptureSlot,
    /// 最近一次成功抓屏的图像与像素尺寸，供贴图与 OCR 复用。
    last_capture: RefCell<Option<(CFRetained<CGImage>, NSSize)>>,
    /// 延迟截图定时器已排定；延迟期间忽略重复触发。
    capture_pending: Cell<bool>,
    /// 长截图是否正在后台执行，避免重复触发。
    long_capture_running: Cell<bool>,
    /// 后台长截图结果通道；由 NSTimer 轮询取回。
    long_capture_result: RefCell<Option<Receiver<Option<LongCaptureOutcome>>>>,
    /// 当前录制器；录制期间必须保持存活，停止后等完成回调再释放。
    recorder: RefCell<Option<ScreenRecorder>>,
    /// 后台录屏启动结果通道；由 NSTimer 轮询取回。
    record_start: RefCell<Option<Receiver<RecordStartOutcome>>>,
    /// 后台更新检查结果通道；由 NSTimer 轮询取回。
    update_result: RefCell<Option<Receiver<UpdateCheckResult>>>,
}

define_class!(
    // SAFETY: NSObject 没有子类化要求，本类不实现 Drop。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    struct Delegate;

    // SAFETY: NSObjectProtocol 没有安全要求。
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: NSApplicationDelegate 没有安全要求。
    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            self.log_config_status();
            self.install_status_item();
            self.install_hotkey();
        }
    }

    impl Delegate {
        /// NSTimer 回调：轮询菜单动作与后台结果，统一在主线程分发。
        #[unsafe(method(pumpMenuActions:))]
        fn pump_menu_actions(&self, _timer: Option<&NSTimer>) {
            // 区域选择器以模态会话运行；期间丢掉热键请求，避免关闭后突然补截一张图。
            if region_picker::is_active() {
                HOTKEY_CAPTURE_REQUESTED.with(|requested| requested.set(false));
                return;
            }
            self.drain_menu_actions();
            self.drain_capture_result();
            self.drain_translate_result();
            self.drain_long_capture_result();
            self.drain_record_start();
            self.drain_recorder();
            self.drain_update_result();
            if HOTKEY_CAPTURE_REQUESTED.with(|requested| requested.replace(false)) {
                self.start_capture();
            }
        }

        /// 一次性定时器回调：延迟结束后真正抓屏。
        #[unsafe(method(delayedCapture:))]
        fn delayed_capture(&self, _timer: Option<&NSTimer>) {
            self.ivars().capture_pending.set(false);
            self.perform_capture();
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars::default());
        // SAFETY: NSObject 的 init 签名正确。
        unsafe { msg_send![super(this), init] }
    }

    /// 启动时只记录配置文件读取结果，不在这里解析字段（避免启动路径做额外工作）。
    fn log_config_status(&self) {
        match config_store::read_text(&config_store::config_path()) {
            Ok(contents) => eprintln!("[pureshot] 已读取配置：{} 字节", contents.len()),
            Err(err) => eprintln!("[pureshot] 读取配置失败：{err}"),
        }
    }

    fn install_status_item(&self) {
        let mtm = self.mtm();
        let (sender, receiver) = channel();
        let menu = StatusMenu::build(mtm, sender);
        // StatusMenu 内部已创建状态栏项并设置按钮标题；这里持有它保证菜单 target 存活。
        if self.ivars().menu.set((menu, receiver)).is_err() {
            eprintln!("[pureshot] 状态栏菜单已安装，忽略重复调用");
            return;
        }
        self.install_action_timer();
    }

    fn install_action_timer(&self) {
        // 50ms 轮询：把菜单 channel 与热键请求标志转换成主线程动作。
        let interval = 0.05;
        let target = as_any_object(self);
        // SAFETY: pumpMenuActions: 是 Delegate 上已定义的选择器，NSTimer 会强引用 target。
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                interval,
                target,
                sel!(pumpMenuActions:),
                None,
                true,
            )
        };
        if self.ivars().timer.set(timer).is_err() {
            eprintln!("[pureshot] 动作轮询定时器已安装，忽略重复调用");
        }
    }

    fn install_hotkey(&self) {
        if let Err(status) = hotkey::install_handler(|_id| {
            HOTKEY_CAPTURE_REQUESTED.with(|requested| requested.set(true));
        }) {
            eprintln!("[pureshot] 安装热键事件处理器失败：OSStatus {status}");
            return;
        }
        let Some(spec) = hotkey::parse("Cmd+Shift+A") else {
            eprintln!("[pureshot] 热键字符串解析失败：Cmd+Shift+A");
            return;
        };
        let mut manager = HotkeyManager::new();
        if let Err(status) = manager.register(1, spec) {
            eprintln!("[pureshot] 注册全局热键失败：OSStatus {status}");
            return;
        }
        if self.ivars().hotkeys.set(manager).is_err() {
            eprintln!("[pureshot] 热键管理器已初始化，忽略重复安装");
        }
    }

    fn drain_menu_actions(&self) {
        let Some((_, receiver)) = self.ivars().menu.get() else {
            return;
        };
        // 接收端断开与暂时无消息都结束本轮轮询，下一 tick 继续。
        while let Ok(action) = receiver.try_recv() {
            self.handle_menu_action(action);
        }
    }

    fn handle_menu_action(&self, action: MenuAction) {
        match action {
            MenuAction::Capture => self.start_capture(),
            MenuAction::CaptureWindow => self.capture_window_interactive(),
            MenuAction::LongCapture => self.start_long_capture(),
            MenuAction::OpenImage => crate::image_editor::open_file_panel(self.mtm()),
            MenuAction::Settings => crate::settings::open(self.mtm()),
            MenuAction::PinLast => self.pin_last_capture(),
            MenuAction::History => history::open(self.mtm()),
            MenuAction::Ocr => self.recognize_last_capture(),
            MenuAction::Translate => self.translate_last_capture(),
            MenuAction::StartRecording => self.start_recording(),
            MenuAction::StopRecording => self.stop_recording(),
            MenuAction::OpenRecordResult => crate::record_result::open_file_panel(self.mtm()),
            MenuAction::CheckUpdate => self.check_update(),
            MenuAction::PermissionHelp => show_permission_alert(self.mtm()),
            // Quit 已由菜单 target 调用 NSApplication::terminate 结束应用。
            MenuAction::Quit => {}
        }
    }

    /// 轮询覆盖层确认的选区截图：更新最近截图并写入历史。
    ///
    /// 覆盖层只在复制/保存成功后写入槽位；按 Esc 取消时槽位保持为空，
    /// 因此取消的截图既不会成为最近截图，也不会进入历史。
    fn drain_capture_result(&self) {
        let Some((image, size)) = self.ivars().capture_result.borrow_mut().take() else {
            return;
        };
        self.ivars()
            .last_capture
            .replace(Some((image.clone(), size)));
        let _ = history::record(&image);
    }

    /// 把最近一次截图钉到屏幕上；还没有截图时提示。
    fn pin_last_capture(&self) {
        let mtm = self.mtm();
        let captured = self
            .ivars()
            .last_capture
            .borrow()
            .as_ref()
            .map(|(image, size)| (image.clone(), *size));
        match captured {
            Some((image, size)) => pin::pin(mtm, &image, size),
            None => show_info_alert(mtm, "贴图", "还没有截图。先截一张图再贴图。"),
        }
    }

    /// 识别最近一次截图中的文字并复制到剪贴板；识别是同步调用，大图会有短暂卡顿。
    fn recognize_last_capture(&self) {
        let mtm = self.mtm();
        let captured = self
            .ivars()
            .last_capture
            .borrow()
            .as_ref()
            .map(|(image, _)| image.clone());
        let Some(image) = captured else {
            show_info_alert(mtm, "识别文字", "还没有截图。先截一张图再识别。");
            return;
        };
        match ocr::recognize(&image, &["zh-Hans", "en-US"]) {
            Ok(text) => {
                copy_text_to_clipboard(&text);
                show_info_alert(
                    mtm,
                    "识别结果（已复制到剪贴板）",
                    &truncate_for_alert(&text),
                );
            }
            Err(err) => show_info_alert(mtm, "识别文字", &err.to_string()),
        }
    }

    /// 识别最近一次截图并翻译：OCR 在主线程同步完成，网络请求放到后台线程，
    /// 结果由 NSTimer 轮询回主线程展示，避免同步请求阻塞界面。
    fn translate_last_capture(&self) {
        let mtm = self.mtm();
        let captured = self
            .ivars()
            .last_capture
            .borrow()
            .as_ref()
            .map(|(image, _)| image.clone());
        let Some(image) = captured else {
            show_info_alert(mtm, "翻译文字", "还没有截图。先截一张图再翻译。");
            return;
        };
        let text = match ocr::recognize(&image, &["zh-Hans", "en-US"]) {
            Ok(text) => text,
            Err(err) => {
                show_info_alert(mtm, "翻译文字", &err.to_string());
                return;
            }
        };
        let config = config_store::read_text(&config_store::config_path())
            .map(|contents| crate::translate::config_from_toml(&contents))
            .unwrap_or_default();
        if config.endpoint.trim().is_empty() || config.api_key.trim().is_empty() {
            show_info_alert(
                mtm,
                "翻译文字",
                "还没有配置翻译服务。\n请在配置文件的 translate_endpoint 与 translate_api_key 中填写 OpenAI 兼容接口信息。",
            );
            return;
        }

        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let outcome = match crate::translate::translate(&text, &config) {
                Ok(translated) => TranslateOutcome::Ok(translated),
                Err(err) => TranslateOutcome::Err(err.to_string()),
            };
            // 接收端在主线程，发送失败说明应用正在退出，忽略即可。
            let _ = sender.send(outcome);
        });
        TRANSLATE_RESULT.with(|slot| *slot.borrow_mut() = Some(receiver));
    }

    /// 轮询后台翻译结果；有结果时复制译文并弹窗展示。
    fn drain_translate_result(&self) {
        let outcome = TRANSLATE_RESULT.with(|slot| {
            let borrow = slot.borrow();
            borrow
                .as_ref()
                .and_then(|receiver| receiver.try_recv().ok())
        });
        if let Some(outcome) = outcome {
            TRANSLATE_RESULT.with(|slot| *slot.borrow_mut() = None);
            let mtm = self.mtm();
            match outcome {
                TranslateOutcome::Ok(text) => {
                    copy_text_to_clipboard(&text);
                    show_info_alert(
                        mtm,
                        "翻译结果（已复制到剪贴板）",
                        &truncate_for_alert(&text),
                    );
                }
                TranslateOutcome::Err(message) => show_info_alert(mtm, "翻译文字", &message),
            }
        }
    }

    /// 截图入口：按配置延迟若干毫秒再抓屏；延迟期间重复触发直接忽略。
    fn start_capture(&self) {
        if self.ivars().capture_pending.get() {
            return;
        }
        let delay_ms = AppConfig::load().capture_delay_ms;
        if delay_ms == 0 {
            self.perform_capture();
            return;
        }
        // 上限 60 秒，避免配置异常时长时间无响应；一次性定时器由 run loop 保活。
        let interval = f64::from(delay_ms.min(60_000)) / 1000.0;
        self.ivars().capture_pending.set(true);
        let target = as_any_object(self);
        // SAFETY: delayedCapture: 是 Delegate 上已定义的选择器；repeats=false 只触发一次。
        let _timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                interval,
                target,
                sel!(delayedCapture:),
                None,
                false,
            )
        };
    }

    /// 截取鼠标所在显示器；查找或抓屏失败时回退主显示器，保持原有行为。
    fn perform_capture(&self) {
        let mtm = self.mtm();
        if let Some(window) = self.ivars().overlay.borrow().as_ref() {
            if window.isVisible() {
                return;
            }
        }
        if !capture::has_permission() && !capture::request_permission() {
            show_permission_alert(mtm);
            return;
        }
        // 先按鼠标位置找屏幕；任一环节失败都回退主屏，与接入多显示器前一致。
        let target = capture_target_at_mouse(mtm)
            .and_then(|(display_id, frame)| {
                capture::capture_display(display_id).map(|captured| (captured, frame))
            })
            .or_else(|| capture_main_screen(mtm));
        let Some((captured, frame)) = target else {
            show_capture_failed_alert(mtm);
            return;
        };
        // 选区裁剪图由覆盖层在复制/保存成功后写回共享槽位，轮询里再更新
        // 最近截图与历史；用户取消时槽位保持为空，不产生任何记录。
        let view = OverlayView::new(
            mtm,
            frame.size,
            captured.image,
            captured.pixel_width,
            captured.pixel_height,
            Rc::clone(&self.ivars().capture_result),
        );
        // SAFETY: 覆盖窗由 Delegate 持有，禁用关闭自动释放，避免重复使用已释放窗口。
        let window = OverlayWindow::new(mtm, frame);
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setLevel(NSScreenSaverWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        window.setContentView(Some(&view));
        // 覆盖层窗口按配置外观显示；设置窗口等入口暂未套用（见 helper 注释）。
        apply_window_theme(&window);
        window.makeKeyAndOrderFront(None);
        window.makeFirstResponder(Some(&view));
        NSApplication::sharedApplication(mtm).activate();
        *self.ivars().overlay.borrow_mut() = Some(window);
    }

    /// 弹出窗口列表，截取选中窗口：复制 PNG、贴图、写入历史并更新最近截图。
    fn capture_window_interactive(&self) {
        let mtm = self.mtm();
        if !capture::has_permission() && !capture::request_permission() {
            show_permission_alert(mtm);
            return;
        }
        let windows = capture::on_screen_windows();
        if windows.is_empty() {
            show_info_alert(mtm, "窗口截图", "没有找到可截图的窗口。");
            return;
        }

        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("窗口截图"));
        alert.setInformativeText(&NSString::from_str("选择要截图的窗口："));
        alert.addButtonWithTitle(&NSString::from_str("截取"));
        alert.addButtonWithTitle(&NSString::from_str("取消"));
        let popup = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(360.0, 26.0)),
            false,
        );
        for window in &windows {
            popup.addItemWithTitle(&NSString::from_str(&window_label(window)));
        }
        alert.setAccessoryView(Some(&popup));
        if alert.runModal() != NSAlertFirstButtonReturn {
            return;
        }
        let index = popup.indexOfSelectedItem();
        if !(0..windows.len() as isize).contains(&index) {
            return;
        }
        let window = &windows[index as usize];
        let Some(captured) = capture::capture_window(window.window_id) else {
            show_window_capture_failed_alert(mtm);
            return;
        };
        copy_image_to_clipboard(&captured.image);
        let size = NSSize::new(captured.pixel_width, captured.pixel_height);
        pin::pin(mtm, &captured.image, size);
        let _ = history::record(&captured.image);
        *self.ivars().last_capture.borrow_mut() = Some((captured.image.clone(), size));
    }

    /// 菜单「长截图…」：权限检查 → 框选区域 → 后台滚动拼接。
    fn start_long_capture(&self) {
        let mtm = self.mtm();
        if self.ivars().long_capture_running.get() {
            return;
        }
        if let Some(window) = self.ivars().overlay.borrow().as_ref() {
            if window.isVisible() {
                return;
            }
        }
        if !capture::has_permission() && !capture::request_permission() {
            show_permission_alert(mtm);
            return;
        }
        if !long_capture::has_accessibility_permission() {
            show_accessibility_alert(mtm);
            return;
        }
        let Some((display_id, region)) = region_picker::pick_region(mtm) else {
            return;
        };
        let (sender, receiver) = channel();
        self.ivars().long_capture_running.set(true);
        *self.ivars().long_capture_result.borrow_mut() = Some(receiver);
        std::thread::spawn(move || {
            // 滚动注入与逐帧拼接都在后台完成（最多 30 帧），避免阻塞主线程。
            // 保存交给 history::record：与普通截图共用命名规则和数量清理。
            let outcome = long_capture::capture_scrolling(display_id, region, 30).map(|capture| {
                let saved = history::record(&capture.image);
                LongCaptureOutcome { capture, saved }
            });
            let _ = sender.send(outcome);
        });
    }

    /// 轮询后台长截图结果；成功时贴图并展示帧数与保存路径。
    fn drain_long_capture_result(&self) {
        let Some(received) = try_recv_or_drop(&self.ivars().long_capture_result) else {
            return;
        };
        self.ivars().long_capture_running.set(false);
        let mtm = self.mtm();
        match received {
            Ok(Some(LongCaptureOutcome { capture, saved })) => {
                let width = CGImage::width(Some(&capture.image)) as f64;
                let height = CGImage::height(Some(&capture.image)) as f64;
                pin::pin(mtm, &capture.image, NSSize::new(width, height));
                let saved_text = match saved {
                    Some(path) => format!("已保存：{}", path.display()),
                    None => "已保存：写入文件失败，图片仅贴到屏幕".to_string(),
                };
                let (title, message) = long_capture::result_message(
                    capture.frames,
                    capture.stitched_height,
                    capture.no_overlap,
                    &saved_text,
                );
                show_info_alert(mtm, title, &message);
            }
            // 通道被主动清空或线程异常退出都按失败提示。
            _ => show_info_alert(
                mtm,
                "长截图失败",
                "系统没有返回可拼接的画面。\n请确认：\n- 已授予「辅助功能」与「屏幕录制」权限\n- 选区宽高至少 16 点\n- 目标窗口在前台，且光标位于可滚动内容上方",
            ),
        }
    }

    /// 菜单「开始录屏」：录制鼠标所在显示器，输出到历史目录。
    fn start_recording(&self) {
        let mtm = self.mtm();
        if self.ivars().recorder.borrow().is_some() || self.ivars().record_start.borrow().is_some()
        {
            show_info_alert(mtm, "录屏", "已经在录制中，请先停止当前录制。");
            return;
        }
        let Some((display_id, _)) = capture_target_at_mouse(mtm) else {
            show_info_alert(mtm, "录屏", "没有找到鼠标所在的显示器。");
            return;
        };
        // 历史目录可能还没被任何截图创建过；录屏文件直接写这里，先确保目录存在。
        let _ = std::fs::create_dir_all(history::history_dir());
        let output_path = history::history_dir().join(format!("record-{}.mov", unix_millis()));
        let config = RecordingConfig {
            display_id,
            crop: None,
            output_path,
        };
        let (sender, receiver) = channel();
        *self.ivars().record_start.borrow_mut() = Some(receiver);
        std::thread::spawn(move || {
            // startRunning 阻塞到会话启动完成，必须放在后台线程；完成后整体移回主线程。
            let mut recorder = ScreenRecorder::new();
            let outcome = match recorder.start(config) {
                Ok(()) => RecordStartOutcome::Started(Box::new(recorder)),
                Err(message) => RecordStartOutcome::Failed(message),
            };
            let _ = sender.send(outcome);
        });
    }

    /// 菜单「停止录屏」：停止会话，文件写完由轮询回收。
    fn stop_recording(&self) {
        if self.ivars().record_start.borrow().is_some() {
            show_info_alert(self.mtm(), "录屏", "录屏正在启动，请稍候。");
            return;
        }
        let mut slot = self.ivars().recorder.borrow_mut();
        let Some(recorder) = slot.as_mut() else {
            drop(slot);
            show_info_alert(self.mtm(), "录屏", "当前没有正在进行的录制。");
            return;
        };
        if recorder.is_recording() {
            recorder.stop();
        }
    }

    /// 轮询后台录屏启动结果；成功时把录制器移入 ivar。
    fn drain_record_start(&self) {
        let Some(received) = try_recv_or_drop(&self.ivars().record_start) else {
            return;
        };
        let mtm = self.mtm();
        match received {
            Ok(RecordStartOutcome::Started(recorder)) => {
                *self.ivars().recorder.borrow_mut() = Some(*recorder);
                show_info_alert(
                    mtm,
                    "开始录屏",
                    "正在录制鼠标所在的显示器。\n从菜单选择「停止录屏」结束并保存。",
                );
            }
            Ok(RecordStartOutcome::Failed(message)) => show_info_alert(mtm, "录屏失败", &message),
            Err(()) => show_info_alert(mtm, "录屏失败", "录屏线程意外退出。"),
        }
    }

    /// 轮询录制完成结果；成功时直接打开录屏结果窗口（预览、裁剪与导出）。
    fn drain_recorder(&self) {
        let finished = {
            let mut slot = self.ivars().recorder.borrow_mut();
            let Some(recorder) = slot.as_mut() else {
                return;
            };
            recorder.take_finished()
        };
        let Some(result) = finished else {
            return;
        };
        self.ivars().recorder.borrow_mut().take();
        let mtm = self.mtm();
        match result {
            Ok(path) => crate::record_result::open(mtm, &path),
            Err(message) => show_info_alert(mtm, "录屏失败", &message),
        }
    }

    /// 菜单「检查更新…」：后台请求 GitHub Releases，结果由轮询展示。
    fn check_update(&self) {
        let mtm = self.mtm();
        if self.ivars().update_result.borrow().is_some() {
            show_info_alert(mtm, "检查更新", "正在检查更新，请稍候。");
            return;
        }
        let (sender, receiver) = channel();
        *self.ivars().update_result.borrow_mut() = Some(receiver);
        std::thread::spawn(move || {
            // 同步网络请求放在后台线程，避免阻塞菜单与覆盖层。
            let _ = sender.send(update_check::check_latest());
        });
    }

    /// 轮询更新检查结果并提示：有新版本、已是最新或失败。
    fn drain_update_result(&self) {
        let Some(received) = try_recv_or_drop(&self.ivars().update_result) else {
            return;
        };
        let mtm = self.mtm();
        match received {
            Ok(Ok(Some(info))) => show_update_alert(mtm, &info),
            Ok(Ok(None)) => show_info_alert(
                mtm,
                "检查更新",
                &format!("当前已是最新版本（{}）。", update_check::current_version()),
            ),
            Ok(Err(message)) => show_info_alert(mtm, "检查更新", &message),
            Err(()) => show_info_alert(mtm, "检查更新", "更新检查线程意外退出。"),
        }
    }
}

/// 把具体的 Objective-C 对象借用为 `AnyObject`。
fn as_any_object<T: Message>(object: &T) -> &AnyObject {
    // SAFETY: 所有 Objective-C 对象共享同一指针表示，返回引用与输入借用同生命周期。
    unsafe { &*(object as *const T as *const AnyObject) }
}

/// 非阻塞取回通道结果：无消息返回 `None`；取到消息或发送端断开返回 `Some`。
///
/// 发送端断开（后台线程 panic）视为失败（`Err(())`），并清空槽位，
/// 避免轮询每 tick 反复读到同一个错误。
fn try_recv_or_drop<T>(slot: &RefCell<Option<Receiver<T>>>) -> Option<Result<T, ()>> {
    let mut borrow = slot.borrow_mut();
    let receiver = borrow.as_ref()?;
    match receiver.try_recv() {
        Ok(value) => {
            *borrow = None;
            Some(Ok(value))
        }
        Err(TryRecvError::Disconnected) => {
            *borrow = None;
            Some(Err(()))
        }
        Err(TryRecvError::Empty) => None,
    }
}

/// 当前 Unix 毫秒时间戳；系统时钟早于纪元时返回 0。
fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

/// 按已保存的外观设置给窗口套用 AppKit 外观。
///
/// `system` 或读取失败时保持系统默认（传 `None`）。当前只有截图覆盖层与区域
/// 选择器调用本函数；设置窗口、图片编辑器、贴图/历史窗口与警示框不在本次
/// 改动范围，尚未套用主题（遗留项）。
pub(crate) fn apply_window_theme(window: &NSWindow) {
    let theme = AppConfig::load().ui_theme;
    let appearance = match theme.as_str() {
        // SAFETY: NSAppearanceName* 是系统导出的只读外观名常量。
        "light" => unsafe { NSAppearance::appearanceNamed(NSAppearanceNameAqua) },
        "dark" => unsafe { NSAppearance::appearanceNamed(NSAppearanceNameDarkAqua) },
        _ => None,
    };
    window.setAppearance(appearance.as_deref());
}

/// 鼠标所在显示器：返回 `CGDirectDisplayID` 与该屏幕 frame（AppKit 全局坐标）。
///
/// `NSEvent::mouseLocation` 与 `NSScreen::frame` 同为 AppKit 全局坐标
/// （原点主屏左下、y 向上），可以直接比较，无需转换到 Quartz 坐标。
pub(crate) fn capture_target_at_mouse(mtm: MainThreadMarker) -> Option<(u32, NSRect)> {
    let point = NSEvent::mouseLocation();
    let screens = NSScreen::screens(mtm);
    for screen in screens.iter() {
        let frame = screen.frame();
        if display::screen_frame_contains_point(
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height,
            point.x,
            point.y,
        ) {
            if let Some(display_id) = screen_display_id(&screen) {
                return Some((display_id, frame));
            }
        }
    }
    None
}

/// 从屏幕设备描述读取 `NSScreenNumber` 并转成 `CGDirectDisplayID`。
fn screen_display_id(screen: &NSScreen) -> Option<u32> {
    let description = screen.deviceDescription();
    let number = description.objectForKey(&NSString::from_str("NSScreenNumber"))?;
    let number = number.downcast_ref::<NSNumber>()?;
    display::display_id_from_screen_number(number.integerValue())
}

/// 回退路径：主显示器整屏 + AppKit 全局原点屏（`NSScreen::screens` 第一台）frame。
///
/// 覆盖层 frame 使用 AppKit 全局坐标，其原点在 `screens[0]` 左下角；键窗口所在的
/// `mainScreen` 可能是另一台屏，不能用作 frame 来源。
fn capture_main_screen(mtm: MainThreadMarker) -> Option<(capture::Capture, NSRect)> {
    let captured = capture::capture_main_display()?;
    let screen = display::primary_screen(mtm)?;
    Some((captured, screen.frame()))
}

/// 窗口选择列表里的一行：有标题时「应用 — 标题」，无标题时只显示应用名。
fn window_label(window: &capture::WindowInfo) -> String {
    if window.title.is_empty() {
        window.owner.clone()
    } else {
        format!("{} — {}", window.owner, window.title)
    }
}

/// 把图像编码成 PNG 写入剪贴板；编码失败时忽略（贴图与历史仍可用）。
fn copy_image_to_clipboard(image: &CGImage) {
    let Some(data) = png::encode_png(image) else {
        return;
    };
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    // SAFETY: PNG 是合法的粘贴板类型常量。
    unsafe { pasteboard.setData_forType(Some(&data), NSPasteboardTypePNG) };
}

fn show_info_alert(mtm: MainThreadMarker, title: &str, message: &str) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    alert.addButtonWithTitle(&NSString::from_str("好"));
    alert.runModal();
}

/// 把文本写入系统剪贴板（OCR 结果用）。
fn copy_text_to_clipboard(text: &str) {
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    // SAFETY: NSPasteboardTypeString 是系统导出的合法粘贴板类型常量。
    unsafe { pasteboard.setString_forType(&NSString::from_str(text), NSPasteboardTypeString) };
}

/// 长文本在 NSAlert 里会被挤出屏幕，按字符截断并附省略提示。
fn truncate_for_alert(text: &str) -> String {
    const MAX_CHARS: usize = 2000;
    if text.chars().count() <= MAX_CHARS {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(MAX_CHARS).collect();
    truncated.push_str("\n…（已截断，完整内容已复制到剪贴板）");
    truncated
}

fn show_permission_alert(mtm: MainThreadMarker) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("需要屏幕录制权限"));
    alert.setInformativeText(&NSString::from_str(
        "请在「系统设置 › 隐私与安全性 › 屏幕录制」中勾选 PureShot；\n授权后请退出并重新打开应用再截图。",
    ));
    alert.addButtonWithTitle(&NSString::from_str("打开系统设置"));
    alert.addButtonWithTitle(&NSString::from_str("稍后"));
    if alert.runModal() == NSAlertFirstButtonReturn {
        open_screen_recording_settings();
    }
}

fn show_capture_failed_alert(mtm: MainThreadMarker) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("截图失败"));
    alert.setInformativeText(&NSString::from_str(
        "系统没有返回屏幕画面。请确认已在系统设置中授予屏幕录制权限后重试。",
    ));
    alert.addButtonWithTitle(&NSString::from_str("好"));
    alert.runModal();
}

fn show_window_capture_failed_alert(mtm: MainThreadMarker) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("窗口截图失败"));
    alert.setInformativeText(&NSString::from_str(
        "系统没有返回该窗口的画面。窗口可能已关闭、被最小化，或位于其他全屏空间；请切换回该窗口后重试。",
    ));
    alert.addButtonWithTitle(&NSString::from_str("好"));
    alert.runModal();
}

fn open_screen_recording_settings() {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(
        "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
    )) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// 长截图缺少辅助功能授权时的说明；按钮直接打开对应系统设置页。
fn show_accessibility_alert(mtm: MainThreadMarker) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("需要辅助功能权限"));
    alert.setInformativeText(&NSString::from_str(
        "长截图需要向系统注入滚动事件。\n请在「系统设置 › 隐私与安全性 › 辅助功能」中勾选 PureShot，然后重试。",
    ));
    alert.addButtonWithTitle(&NSString::from_str("打开系统设置"));
    alert.addButtonWithTitle(&NSString::from_str("稍后"));
    if alert.runModal() == NSAlertFirstButtonReturn {
        if let Some(url) = NSURL::URLWithString(&NSString::from_str(
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        )) {
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }
}

/// 发现新版本提示：「下载」按钮打开发布页。
fn show_update_alert(mtm: MainThreadMarker, info: &UpdateInfo) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("发现新版本"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "当前版本 {}，最新版本 {}。",
        update_check::current_version(),
        info.latest
    )));
    alert.addButtonWithTitle(&NSString::from_str("下载"));
    alert.addButtonWithTitle(&NSString::from_str("稍后"));
    if alert.runModal() == NSAlertFirstButtonReturn {
        update_check::open_release_page(info);
    }
}

/// 启动菜单栏常驻应用。
pub fn run() {
    let mtm = MainThreadMarker::new().expect("PureShot macOS must be started on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let delegate = Delegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
}
