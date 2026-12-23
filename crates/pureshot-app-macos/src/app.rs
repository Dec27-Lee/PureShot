//! 菜单栏应用壳层：状态栏菜单、抓屏入口、权限提示。

use std::cell::{OnceCell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy,
    NSApplicationDelegate, NSColor, NSMenu, NSMenuItem, NSScreen, NSScreenSaverWindowLevel,
    NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSWindowCollectionBehavior, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSString, NSURL,
};

use crate::capture;
use crate::overlay::{OverlayView, OverlayWindow};

#[derive(Default)]
struct DelegateIvars {
    status_item: OnceCell<Retained<NSStatusItem>>,
    overlay: RefCell<Option<Retained<OverlayWindow>>>,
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
            self.install_status_item();
        }
    }

    impl Delegate {
        #[unsafe(method(takeScreenshot:))]
        fn take_screenshot(&self, _sender: Option<&AnyObject>) {
            self.start_capture();
        }

        #[unsafe(method(showPermissionHelp:))]
        fn show_permission_help(&self, _sender: Option<&AnyObject>) {
            show_permission_alert(self.mtm());
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars::default());
        // SAFETY: NSObject 的 init 签名正确。
        unsafe { msg_send![super(this), init] }
    }

    fn install_status_item(&self) {
        let mtm = self.mtm();
        let bar = NSStatusBar::systemStatusBar();
        let item = bar.statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            button.setTitle(&NSString::from_str("PS"));
        }

        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let shot = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("截图"),
                Some(sel!(takeScreenshot:)),
                &NSString::from_str("s"),
            )
        };
        menu.addItem(&shot);
        let permission = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("屏幕录制权限…"),
                Some(sel!(showPermissionHelp:)),
                &NSString::from_str(""),
            )
        };
        menu.addItem(&permission);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let quit = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("退出 PureShot"),
                Some(sel!(terminate:)),
                &NSString::from_str("q"),
            )
        };
        menu.addItem(&quit);
        item.setMenu(Some(&menu));
        let _ = self.ivars().status_item.set(item);
    }

    fn start_capture(&self) {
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
        let Some(captured) = capture::capture_main_display() else {
            show_capture_failed_alert(mtm);
            return;
        };
        let Some(screen) = NSScreen::mainScreen(mtm) else {
            return;
        };
        let frame = screen.frame();
        let view = OverlayView::new(
            mtm,
            frame.size,
            captured.image,
            captured.pixel_width,
            captured.pixel_height,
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
        window.makeKeyAndOrderFront(None);
        window.makeFirstResponder(Some(&view));
        NSApplication::sharedApplication(mtm).activate();
        *self.ivars().overlay.borrow_mut() = Some(window);
    }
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

fn open_screen_recording_settings() {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(
        "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
    )) {
        NSWorkspace::sharedWorkspace().openURL(&url);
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
