//! 菜单栏菜单：状态栏项与菜单动作通过 channel 交给壳层处理。
//!
//! `StatusMenu` 持有 `NSStatusItem` 与菜单 target，target 被强引用以配合
//! `NSMenuItem` 的弱 target 语义。菜单动作以 [`MenuAction`] 发送到壳层，
//! 只有「退出」在发送后直接调用 `NSApplication::terminate`。
//!
//! 仅主线程创建与使用：持有的 AppKit 对象均为 `MainThreadOnly`。

use std::sync::mpsc::Sender;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::{
    NSApplication, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSString};

/// 菜单动作：由菜单 target 发送给壳层的事件循环。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    /// 开始截图（鼠标所在显示器）。
    Capture,
    /// 选择屏幕上的窗口截图。
    CaptureWindow,
    /// 框选区域做滚动长截图。
    LongCapture,
    /// 打开本地图片进入独立编辑器。
    OpenImage,
    /// 粘贴最近一次截图。
    PinLast,
    /// 打开历史记录。
    History,
    /// 识别最近一次截图中的文字。
    Ocr,
    /// 识别最近一次截图中的文字并翻译。
    Translate,
    /// 开始录制鼠标所在显示器。
    StartRecording,
    /// 停止当前录制并等待文件写完。
    StopRecording,
    /// 打开录屏结果窗口（预览、裁剪并导出）。
    OpenRecordResult,
    /// 打开设置。
    Settings,
    /// 检查是否有新版本。
    CheckUpdate,
    /// 展示屏幕录制权限说明。
    PermissionHelp,
    /// 退出应用。
    Quit,
}

/// 菜单 target 的 ivars：持有发送端，菜单点击时投递动作。
struct MenuTargetIvars {
    sender: Sender<MenuAction>,
}

define_class!(
    // SAFETY: NSObject 没有子类化要求，本类不实现 Drop。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuTargetIvars]
    struct MenuTarget;

    // SAFETY: NSObjectProtocol 没有安全要求。
    unsafe impl NSObjectProtocol for MenuTarget {}

    impl MenuTarget {
        #[unsafe(method(menuCapture:))]
        fn menu_capture(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::Capture);
        }

        #[unsafe(method(menuCaptureWindow:))]
        fn menu_capture_window(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::CaptureWindow);
        }

        #[unsafe(method(menuLongCapture:))]
        fn menu_long_capture(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::LongCapture);
        }

        #[unsafe(method(menuOpenImage:))]
        fn menu_open_image(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::OpenImage);
        }

        #[unsafe(method(menuPinLast:))]
        fn menu_pin_last(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::PinLast);
        }

        #[unsafe(method(menuHistory:))]
        fn menu_history(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::History);
        }

        #[unsafe(method(menuOcr:))]
        fn menu_ocr(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::Ocr);
        }

        #[unsafe(method(menuTranslate:))]
        fn menu_translate(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::Translate);
        }

        #[unsafe(method(menuStartRecording:))]
        fn menu_start_recording(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::StartRecording);
        }

        #[unsafe(method(menuStopRecording:))]
        fn menu_stop_recording(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::StopRecording);
        }

        #[unsafe(method(menuOpenRecordResult:))]
        fn menu_open_record_result(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::OpenRecordResult);
        }

        #[unsafe(method(menuSettings:))]
        fn menu_settings(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::Settings);
        }

        #[unsafe(method(menuCheckUpdate:))]
        fn menu_check_update(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::CheckUpdate);
        }

        #[unsafe(method(menuPermissionHelp:))]
        fn menu_permission_help(&self, _sender: Option<&AnyObject>) {
            self.send(MenuAction::PermissionHelp);
        }

        #[unsafe(method(menuQuit:))]
        fn menu_quit(&self, _sender: Option<&AnyObject>) {
            // 先通知壳层，再退出；terminate 由 AppKit 结束主事件循环。
            self.send(MenuAction::Quit);
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }
);

impl MenuTarget {
    fn new(mtm: MainThreadMarker, sender: Sender<MenuAction>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MenuTargetIvars { sender });
        // SAFETY: NSObject 的 init 签名正确。
        unsafe { msg_send![super(this), init] }
    }

    fn send(&self, action: MenuAction) {
        // 接收端可能已退出；发送失败不影响菜单交互。
        let _ = self.ivars().sender.send(action);
    }
}

/// 状态栏菜单：持有状态栏项、菜单 target 与发送端。
pub struct StatusMenu {
    item: Retained<NSStatusItem>,
    /// 必须强持有：NSMenuItem 的 target 是弱引用。
    target: Retained<MenuTarget>,
}

impl StatusMenu {
    /// 构建状态栏菜单：截图、窗口截图、长截图、打开图片、贴图、历史、识别、
    /// 翻译、录屏、录屏结果、设置、检查更新、屏幕录制权限、分隔线、退出。
    pub fn build(mtm: MainThreadMarker, sender: Sender<MenuAction>) -> Self {
        let bar = NSStatusBar::systemStatusBar();
        let item = bar.statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            button.setTitle(&NSString::from_str("PS"));
        }

        let target = MenuTarget::new(mtm, sender);
        let target_object = as_any_object(&target);
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);

        add_item(mtm, &menu, "截图", sel!(menuCapture:), "s", target_object);
        add_item(
            mtm,
            &menu,
            "窗口截图…",
            sel!(menuCaptureWindow:),
            "",
            target_object,
        );
        add_item(
            mtm,
            &menu,
            "长截图…",
            sel!(menuLongCapture:),
            "",
            target_object,
        );
        add_item(
            mtm,
            &menu,
            "打开图片…",
            sel!(menuOpenImage:),
            "",
            target_object,
        );
        add_item(mtm, &menu, "贴图", sel!(menuPinLast:), "", target_object);
        add_item(mtm, &menu, "历史", sel!(menuHistory:), "", target_object);
        add_item(mtm, &menu, "识别文字", sel!(menuOcr:), "", target_object);
        add_item(
            mtm,
            &menu,
            "翻译文字",
            sel!(menuTranslate:),
            "",
            target_object,
        );
        add_item(
            mtm,
            &menu,
            "开始录屏",
            sel!(menuStartRecording:),
            "",
            target_object,
        );
        add_item(
            mtm,
            &menu,
            "停止录屏",
            sel!(menuStopRecording:),
            "",
            target_object,
        );
        add_item(
            mtm,
            &menu,
            "录屏结果…",
            sel!(menuOpenRecordResult:),
            "",
            target_object,
        );
        add_item(mtm, &menu, "设置…", sel!(menuSettings:), "", target_object);
        add_item(
            mtm,
            &menu,
            "检查更新…",
            sel!(menuCheckUpdate:),
            "",
            target_object,
        );
        add_item(
            mtm,
            &menu,
            "屏幕录制权限…",
            sel!(menuPermissionHelp:),
            "",
            target_object,
        );
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add_item(
            mtm,
            &menu,
            "退出 PureShot",
            sel!(menuQuit:),
            "q",
            target_object,
        );

        item.setMenu(Some(&menu));
        Self { item, target }
    }

    /// 状态栏项，供壳层调整可见性或持有。
    // 当前壳层只通过 StatusMenu 持有，暂未调用；保留为后续调整入口。
    #[allow(dead_code)]
    pub fn status_item(&self) -> &NSStatusItem {
        &self.item
    }

    /// 菜单 target 的擦除类型，生命周期由 `StatusMenu` 保证。
    // 当前壳层不需要复用 target；保留为后续拼接菜单入口。
    #[allow(dead_code)]
    pub fn target(&self) -> &AnyObject {
        as_any_object(&self.target)
    }
}

/// 创建并添加一个菜单项，绑定 target 与 action。
fn add_item(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    title: &str,
    action: Sel,
    key_equivalent: &str,
    target: &AnyObject,
) {
    // SAFETY: action 是 MenuTarget 上已定义的方法选择器，key equivalent 合法。
    let menu_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key_equivalent),
        )
    };
    // SAFETY: target 是有效的 Objective-C 对象，action 与 target 的方法匹配。
    unsafe {
        menu_item.setTarget(Some(target));
        menu_item.setAction(Some(action));
    }
    menu.addItem(&menu_item);
}

/// 把具体的 Objective-C 对象借用为 `AnyObject`（所有对象共享同一表示）。
fn as_any_object<T: Message>(object: &Retained<T>) -> &AnyObject {
    // SAFETY: 任意 Objective-C 对象指针都可以安全地按 AnyObject 重新借用，
    // 返回引用的生命周期与输入借用一致，由调用方保证对象存活。
    unsafe { &*(Retained::as_ptr(object).cast::<AnyObject>()) }
}
