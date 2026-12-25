//! macOS 设置窗口：原生 AppKit 控件读写 [`crate::app_config::AppConfig`]。
//!
//! 包含「通用 / 保存 / 快捷键 / 翻译 / 关于」五个标签页。打开时从
//! [`crate::config_store`] 的 `config.toml` 加载；底部「保存」把控件当前值
//! 合并写回（保留 Windows 专属键；未改动的下拉项沿用打开时的原值，不吸附到
//! 档位），「恢复默认」只重置控件、不立即落盘。
//! 快捷键页目前仅展示，热键修改与注册留给壳层后续批次。
//!
//! 配置生效时机：当前只有翻译相关字段由 [`crate::translate`] 在运行时即时读取，
//! 自动保存、外观、截图延迟与历史条数等字段仍待壳层后续批次接线。
//!
//! 窗口由 thread_local 强持有，关闭后再次调用 [`open`] 时复用并置前，
//! 不会创建第二个窗口。

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAlert, NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSButton, NSButtonType,
    NSControl, NSControlStateValueOff, NSControlStateValueOn, NSFont, NSLineBreakMode,
    NSModalResponseOK, NSOpenPanel, NSPopUpButton, NSSecureTextField, NSTabView, NSTabViewItem,
    NSTextField, NSView, NSWindow, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL,
};

use crate::app_config::{AppConfig, CHINESE_LANG_CODE};
use crate::config_store;

/// 设置窗口标题。
const WINDOW_TITLE: &str = "PureShot 设置";
/// 关于页展示的应用名。
const APP_NAME: &str = "PureShot";
/// 项目主页，由「关于」页按钮通过 `NSWorkspace` 打开。
const REPOSITORY_URL: &str = "https://github.com/Dec27-Lee/PureShot";

/// 窗口内容尺寸（点）。
const WINDOW_WIDTH: f64 = 900.0;
const WINDOW_HEIGHT: f64 = 700.0;
/// 底部「保存 / 恢复默认」操作条高度。
const FOOTER_HEIGHT: f64 = 52.0;
/// 标签页占位视图尺寸；实际显示时由 `NSTabView` 调整为内容区大小。
const PAGE_WIDTH: f64 = 900.0;
const PAGE_HEIGHT: f64 = 648.0;
/// 页面内边距、行高、行距与控件尺寸（点）。
const PAGE_MARGIN: f64 = 24.0;
const ROW_HEIGHT: f64 = 28.0;
const ROW_SPACING: f64 = 10.0;
const BUTTON_HEIGHT: f64 = 32.0;
const LABEL_WIDTH: f64 = 96.0;
const CONTROL_X: f64 = PAGE_MARGIN + LABEL_WIDTH + 8.0;
const CONTROL_WIDTH: f64 = PAGE_WIDTH - CONTROL_X - PAGE_MARGIN;
const POPUP_WIDTH: f64 = 220.0;
const FIELD_WIDTH: f64 = 560.0;
const CHOOSE_BUTTON_WIDTH: f64 = 88.0;
const SAVE_BUTTON_WIDTH: f64 = 96.0;
const RESET_BUTTON_WIDTH: f64 = 120.0;
const FOOTER_BUTTON_GAP: f64 = 12.0;

/// 外观弹窗：显示文案与写入配置的取值一一对应。
const THEME_TITLES: [&str; 3] = ["跟随系统", "浅色", "深色"];
const THEME_KEYS: [&str; 3] = ["system", "light", "dark"];
/// 截图延迟弹窗。
const DELAY_TITLES: [&str; 4] = ["无延迟", "1 秒", "2 秒", "3 秒"];
const DELAY_MILLIS: [u32; 4] = [0, 1000, 2000, 3000];
/// 历史保留条数弹窗。
const HISTORY_TITLES: [&str; 4] = ["10 张", "50 张", "100 张", "200 张"];
const HISTORY_LIMITS: [u32; 4] = [10, 50, 100, 200];
/// 翻译目标语言弹窗；「中文」写入 Windows 白名单认可的 `zh-CN`。
const LANG_TITLES: [&str; 5] = ["自动", "中文", "英文", "日文", "韩文"];
const LANG_KEYS: [&str; 5] = ["auto", CHINESE_LANG_CODE, "en", "ja", "ko"];

/// 按钮动作 target：持有配置目录、项目主页与设置保存等动作。
///
/// `NSButton` 的 target 是弱引用，实例由 [`SettingsWindow`] 强持有。
struct SettingsTargetIvars;

define_class!(
    // SAFETY: NSObject 没有子类化要求，本类不实现 Drop。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SettingsTargetIvars]
    struct SettingsTarget;

    // SAFETY: NSObjectProtocol 没有安全要求。
    unsafe impl NSObjectProtocol for SettingsTarget {}

    impl SettingsTarget {
        #[unsafe(method(openConfigDir:))]
        fn open_config_dir(&self, _sender: Option<&AnyObject>) {
            open_config_directory();
        }

        #[unsafe(method(openRepository:))]
        fn open_repository(&self, _sender: Option<&AnyObject>) {
            open_url(REPOSITORY_URL);
        }

        #[unsafe(method(chooseSaveDir:))]
        fn choose_save_dir(&self, _sender: Option<&AnyObject>) {
            choose_save_directory();
        }

        #[unsafe(method(saveSettings:))]
        fn save_settings(&self, _sender: Option<&AnyObject>) {
            save_settings_from_controls();
        }

        #[unsafe(method(resetSettings:))]
        fn reset_settings(&self, _sender: Option<&AnyObject>) {
            reset_settings_to_defaults();
        }

        /// 下拉框选中项变化：按 tag 记下用户真正改过哪一项。
        ///
        /// 不能只比较「当前下标是否等于按原值算出的下标」——原值不在档位里时
        /// 显示项也是那个最近档位，用户主动选中它就会与「未改动」混淆。
        #[unsafe(method(popupChanged:))]
        fn popup_changed(&self, sender: Option<&AnyObject>) {
            let tag = sender
                .and_then(|sender| sender.downcast_ref::<NSControl>())
                .map_or(0, |control| control.tag());
            POPUP_DIRTY.with(|dirty| dirty.borrow_mut().mark(tag));
        }
    }
);

impl SettingsTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SettingsTargetIvars);
        // SAFETY: NSObject 的 init 签名正确。
        unsafe { msg_send![super(this), init] }
    }
}

/// 下拉框的「用户改动」脏位。保存时只有改动过的项才写所选档位，
/// 其余沿用打开设置时的原值。
#[derive(Clone, Copy, Default)]
struct PopupDirty {
    theme: bool,
    delay: bool,
    history: bool,
    lang: bool,
}

impl PopupDirty {
    fn mark(&mut self, tag: isize) {
        match tag {
            1 => self.theme = true,
            2 => self.delay = true,
            3 => self.history = true,
            4 => self.lang = true,
            _ => {}
        }
    }
}

thread_local! {
    /// 设置窗口只有一个，脏位按 tag 记在线程局部；`apply()` 套用配置时清空。
    static POPUP_DIRTY: RefCell<PopupDirty> = const {
        RefCell::new(PopupDirty {
            theme: false,
            delay: false,
            history: false,
            lang: false,
        })
    };
}

/// 「通用」页控件。
struct GeneralControls {
    theme_popup: Retained<NSPopUpButton>,
    delay_popup: Retained<NSPopUpButton>,
    history_popup: Retained<NSPopUpButton>,
}

/// 「保存」页控件。
struct SaveControls {
    save_dir_label: Retained<NSTextField>,
    auto_save_checkbox: Retained<NSButton>,
    filename_field: Retained<NSTextField>,
}

/// 「翻译」页控件。
struct TranslateControls {
    endpoint_field: Retained<NSTextField>,
    api_key_field: Retained<NSSecureTextField>,
    model_field: Retained<NSTextField>,
    target_lang_popup: Retained<NSPopUpButton>,
}

/// 全部可读写控件；保存时从这里读取当前值。
struct SettingsControls {
    general: GeneralControls,
    save: SaveControls,
    translate: TranslateControls,
    /// 最近一次套用到控件的配置；保存时据此判断下拉项是否被改动。
    applied: RefCell<AppConfig>,
}

impl SettingsControls {
    /// 把配置值填进控件（打开窗口与「恢复默认」共用）。
    fn apply(&self, config: &AppConfig) {
        self.general
            .theme_popup
            .selectItemAtIndex(key_index(&THEME_KEYS, &config.ui_theme) as isize);
        self.general
            .delay_popup
            .selectItemAtIndex(nearest_index(&DELAY_MILLIS, config.capture_delay_ms) as isize);
        self.general
            .history_popup
            .selectItemAtIndex(nearest_index(&HISTORY_LIMITS, config.history_limit) as isize);
        self.save
            .save_dir_label
            .setStringValue(&NSString::from_str(&config.save_dir));
        self.save.auto_save_checkbox.setState(if config.auto_save {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.save
            .filename_field
            .setStringValue(&NSString::from_str(&config.filename_template));
        self.translate
            .endpoint_field
            .setStringValue(&NSString::from_str(&config.translate_endpoint));
        self.translate
            .api_key_field
            .setStringValue(&NSString::from_str(&config.translate_api_key));
        self.translate
            .model_field
            .setStringValue(&NSString::from_str(&config.translate_model));
        self.translate
            .target_lang_popup
            .selectItemAtIndex(key_index(&LANG_KEYS, &config.translate_target_lang) as isize);
        // 记录本次套用的原值，保存时用于区分「用户改过」与「只是显示吸附到档位」。
        *self.applied.borrow_mut() = config.clone();
        // 程序化选择不算用户改动，基线更新后清空脏位。
        POPUP_DIRTY.with(|dirty| *dirty.borrow_mut() = PopupDirty::default());
    }

    /// 从控件读取当前值，构造待保存的配置。
    ///
    /// 只有用户真正动过的下拉项才写所选档位（由 [`POPUP_DIRTY`] 记录）；
    /// 未改动的一律沿用 [`Self::applied`] 里的原值，避免把共享配置里的合法值
    /// （如 `history_limit = 20`、`capture_delay_ms = 500`、Windows 的
    /// `translate_target_lang = "fr"`）吸附到最近档位。
    fn read_config(&self) -> AppConfig {
        let applied = self.applied.borrow();
        let dirty = POPUP_DIRTY.with(|dirty| *dirty.borrow());
        let mut config = merge_popup_selection(
            &applied,
            dirty,
            selected_item(&self.general.theme_popup, THEME_KEYS.len()),
            selected_item(&self.general.delay_popup, DELAY_MILLIS.len()),
            selected_item(&self.general.history_popup, HISTORY_LIMITS.len()),
            selected_item(&self.translate.target_lang_popup, LANG_KEYS.len()),
        );
        config.save_dir = self.save.save_dir_label.stringValue().to_string();
        config.auto_save = self.save.auto_save_checkbox.state() == NSControlStateValueOn;
        config.filename_template = self.save.filename_field.stringValue().to_string();
        config.translate_endpoint = self.translate.endpoint_field.stringValue().to_string();
        config.translate_api_key = self.translate.api_key_field.stringValue().to_string();
        config.translate_model = self.translate.model_field.stringValue().to_string();
        config
    }
}

/// 把下拉项当前选择合并进打开设置时的配置。
///
/// `dirty` 标记用户动过哪些下拉项：动过的写所选档位，没动过的沿用原值。
/// 文本与开关类控件不参与这里，由调用方按控件当前值覆盖。
fn merge_popup_selection(
    applied: &AppConfig,
    dirty: PopupDirty,
    theme: usize,
    delay: usize,
    history: usize,
    lang: usize,
) -> AppConfig {
    AppConfig {
        history_limit: popup_value_or_original(
            &HISTORY_LIMITS,
            applied.history_limit,
            history,
            dirty.history,
        ),
        ui_theme: popup_key_or_original(&THEME_KEYS, &applied.ui_theme, theme, dirty.theme),
        capture_delay_ms: popup_value_or_original(
            &DELAY_MILLIS,
            applied.capture_delay_ms,
            delay,
            dirty.delay,
        ),
        translate_target_lang: popup_key_or_original(
            &LANG_KEYS,
            &applied.translate_target_lang,
            lang,
            dirty.lang,
        ),
        ..applied.clone()
    }
}

/// 数值下拉项的保存值：用户没动过时沿用原值，动过则取所选档位。
fn popup_value_or_original(values: &[u32], original: u32, selected: usize, changed: bool) -> u32 {
    let selected = selected.min(values.len().saturating_sub(1));
    if changed {
        values[selected]
    } else {
        original
    }
}

/// 键值下拉项的保存值：用户没动过时沿用原值，动过则取所选项。
fn popup_key_or_original(keys: &[&str], original: &str, selected: usize, changed: bool) -> String {
    let selected = selected.min(keys.len().saturating_sub(1));
    if changed {
        keys[selected].to_string()
    } else {
        original.to_string()
    }
}

/// 设置窗口及其按钮 target、控件引用；都必须强持有。
struct SettingsWindow {
    window: Retained<NSWindow>,
    /// 按钮 target 为弱引用，窗口存活期间必须由这里保活。
    _target: Retained<SettingsTarget>,
    /// 保存时读取控件当前值；子视图也会持有，但集中保留便于访问。
    controls: SettingsControls,
    /// 是否已经至少展示过一次；用于区分首次打开与关闭后重开。
    shown: Cell<bool>,
}

thread_local! {
    /// 当前设置窗口；关闭后保留实例，重复打开时置前复用。
    static SETTINGS_WINDOW: RefCell<Option<SettingsWindow>> = const { RefCell::new(None) };
}

/// 打开（或置前）设置窗口。
///
/// 必须在主线程调用；重复调用不会创建第二个窗口。
pub fn open(mtm: MainThreadMarker) {
    SETTINGS_WINDOW.with(|slot| {
        let mut slot = slot.borrow_mut();
        let settings = slot.get_or_insert_with(|| SettingsWindow::build(mtm));
        // 首次打开由 build 套用磁盘配置；关闭后重开时重新读取，
        // 最小化或窗口仍可见时不重新加载，避免覆盖尚未保存的编辑。
        if settings.shown.get() && !settings.window.isVisible() && !settings.window.isMiniaturized()
        {
            settings.controls.apply(&AppConfig::load());
        }
        settings.shown.set(true);
        if settings.window.isMiniaturized() {
            settings.window.deminiaturize(None);
        }
        // 关闭后重开时同步一次外观主题，保证设置里刚改的值立即生效。
        crate::app::apply_window_theme(&settings.window);
        settings.window.makeKeyAndOrderFront(None);
    });
    NSApplication::sharedApplication(mtm).activate();
}

impl SettingsWindow {
    fn build(mtm: MainThreadMarker) -> Self {
        let target = SettingsTarget::new(mtm);
        let target_object = as_any_object(&target);
        let config = AppConfig::load();

        // 页面创建完控件后统一套用磁盘配置，首次打开即为当前值。
        let (general, general_controls) = general_page(mtm, target_object);
        let (save, save_controls) = save_page(mtm, target_object);
        let shortcuts = shortcuts_page(mtm);
        let (translate, translate_controls) = translate_page(mtm, target_object);
        let about = about_page(mtm, target_object);

        let tab_view = NSTabView::initWithFrame(
            NSTabView::alloc(mtm),
            frame(0.0, FOOTER_HEIGHT, WINDOW_WIDTH, PAGE_HEIGHT),
        );
        tab_view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        add_page(&tab_view, "通用", general);
        add_page(&tab_view, "保存", save);
        add_page(&tab_view, "快捷键", shortcuts);
        add_page(&tab_view, "翻译", translate);
        add_page(&tab_view, "关于", about);

        let controls = SettingsControls {
            general: general_controls,
            save: save_controls,
            translate: translate_controls,
            applied: RefCell::new(config.clone()),
        };
        controls.apply(&config);

        // 内容视图 = 标签页 + 底部操作条；两者分别随窗口宽高变化。
        let footer = footer_view(mtm, target_object);
        let content = NSView::initWithFrame(
            NSView::alloc(mtm),
            frame(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT),
        );
        content.addSubview(&tab_view);
        content.addSubview(&footer);

        // SAFETY: contentRect、styleMask 与 backing 类型合法；
        // 窗口随后由 SETTINGS_WINDOW 强持有，不交给 AppKit 管理生命周期。
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable
                    | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str(WINDOW_TITLE));
        window.setContentView(Some(&content));
        // SAFETY: 窗口由 SETTINGS_WINDOW 强持有并在关闭后复用；
        // 若允许 AppKit 在关闭时释放引用，复用会访问已释放对象。
        unsafe { window.setReleasedWhenClosed(false) };
        // 跟随设置里的外观主题（浅色/深色/跟随系统）。
        crate::app::apply_window_theme(&window);
        window.center();

        Self {
            window,
            _target: target,
            controls,
            shown: Cell::new(false),
        }
    }
}

/// 新建一个标签页并挂到 `NSTabView` 上。
fn add_page(tab_view: &NSTabView, title: &str, page: Retained<NSView>) {
    let item = NSTabViewItem::new();
    item.setLabel(&NSString::from_str(title));
    item.setView(Some(&page));
    tab_view.addTabViewItem(&item);
}

/// 通用的标签页容器：随窗口尺寸变化。
fn page_view(mtm: MainThreadMarker) -> Retained<NSView> {
    let view = NSView::initWithFrame(NSView::alloc(mtm), frame(0.0, 0.0, PAGE_WIDTH, PAGE_HEIGHT));
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    view
}

/// 「通用」页：外观、截图延迟与历史保留条数。
fn general_page(mtm: MainThreadMarker, target: &AnyObject) -> (Retained<NSView>, GeneralControls) {
    let view = page_view(mtm);
    let theme_popup = add_labeled_popup(&view, mtm, 0, "外观", &THEME_TITLES);
    let delay_popup = add_labeled_popup(&view, mtm, 1, "截图延迟", &DELAY_TITLES);
    let history_popup = add_labeled_popup(&view, mtm, 2, "历史保留", &HISTORY_TITLES);
    wire_popup(&theme_popup, 1, target);
    wire_popup(&delay_popup, 2, target);
    wire_popup(&history_popup, 3, target);
    (
        view,
        GeneralControls {
            theme_popup,
            delay_popup,
            history_popup,
        },
    )
}

/// 「保存」页：只读保存目录 + 目录选择、自动保存开关与文件名模板。
fn save_page(mtm: MainThreadMarker, target: &AnyObject) -> (Retained<NSView>, SaveControls) {
    let view = page_view(mtm);

    add_row_label(&view, mtm, 0, "保存目录");
    let dir_width = CONTROL_WIDTH - CHOOSE_BUTTON_WIDTH - 8.0;
    // 只读文本框：不可编辑，但允许选中复制路径。
    let save_dir_label = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        frame(CONTROL_X, row_y(0), dir_width, ROW_HEIGHT),
    );
    save_dir_label.setEditable(false);
    save_dir_label.setSelectable(true);
    save_dir_label.setBezeled(true);
    save_dir_label.setDrawsBackground(true);
    save_dir_label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    save_dir_label.setAutoresizingMask(top_left_mask());
    view.addSubview(&save_dir_label);

    // SAFETY: target 是 SettingsTarget，且 chooseSaveDir: 是该类定义的方法。
    let choose_button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("选择…"),
            Some(target),
            Some(sel!(chooseSaveDir:)),
            mtm,
        )
    };
    choose_button.setFrame(frame(
        CONTROL_X + dir_width + 8.0,
        row_y(0),
        CHOOSE_BUTTON_WIDTH,
        ROW_HEIGHT,
    ));
    choose_button.setAutoresizingMask(top_left_mask());
    view.addSubview(&choose_button);

    // SAFETY: 本复选框不需要动作，target/action 传 None 合法。
    let auto_save_checkbox = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("截图后自动保存"),
            None,
            None,
            mtm,
        )
    };
    auto_save_checkbox.setButtonType(NSButtonType::Switch);
    auto_save_checkbox.setState(NSControlStateValueOff);
    auto_save_checkbox.setFrame(frame(PAGE_MARGIN, row_y(1), 260.0, ROW_HEIGHT));
    auto_save_checkbox.setAutoresizingMask(top_left_mask());
    view.addSubview(&auto_save_checkbox);

    add_row_label(&view, mtm, 2, "文件名模板");
    let filename_field = add_text_field(&view, mtm, 2);

    (
        view,
        SaveControls {
            save_dir_label,
            auto_save_checkbox,
            filename_field,
        },
    )
}

/// 「快捷键」页：热键纯展示，实际注册由壳层负责。
fn shortcuts_page(mtm: MainThreadMarker) -> Retained<NSView> {
    let view = page_view(mtm);

    let label = NSTextField::labelWithString(&NSString::from_str(screenshot_hotkey_text()), mtm);
    label.setFrame(frame(PAGE_MARGIN, row_y(0), 360.0, ROW_HEIGHT));
    label.setAutoresizingMask(top_left_mask());
    view.addSubview(&label);

    // 热键的注册与改键属于壳层后续批次，本页目前只读展示。
    let hint = NSTextField::labelWithString(
        &NSString::from_str("暂不支持修改；热键注册由菜单栏壳层负责。"),
        mtm,
    );
    hint.setFrame(frame(PAGE_MARGIN, row_y(1), 460.0, ROW_HEIGHT));
    hint.setAutoresizingMask(top_left_mask());
    view.addSubview(&hint);

    view
}

/// 「翻译」页：接口地址、API Key、模型名与目标语言。
fn translate_page(
    mtm: MainThreadMarker,
    target: &AnyObject,
) -> (Retained<NSView>, TranslateControls) {
    let view = page_view(mtm);

    add_row_label(&view, mtm, 0, "接口地址");
    let endpoint_field = add_text_field(&view, mtm, 0);

    add_row_label(&view, mtm, 1, "API Key");
    let api_key_field = add_secure_field(&view, mtm, 1);

    add_row_label(&view, mtm, 2, "模型名");
    let model_field = add_text_field(&view, mtm, 2);

    let target_lang_popup = add_labeled_popup(&view, mtm, 3, "目标语言", &LANG_TITLES);
    wire_popup(&target_lang_popup, 4, target);

    (
        view,
        TranslateControls {
            endpoint_field,
            api_key_field,
            model_field,
            target_lang_popup,
        },
    )
}

/// 「关于」页：应用名、版本号、项目主页、配置目录入口与路径。
fn about_page(mtm: MainThreadMarker, target: &AnyObject) -> Retained<NSView> {
    let view = page_view(mtm);

    let name = NSTextField::labelWithString(&NSString::from_str(APP_NAME), mtm);
    let name_font = NSFont::boldSystemFontOfSize(16.0);
    name.setFont(Some(&name_font));
    name.setFrame(frame(PAGE_MARGIN, stack_y(0.0, 24.0), 200.0, 24.0));
    name.setAutoresizingMask(top_left_mask());
    view.addSubview(&name);

    let version = NSTextField::labelWithString(&NSString::from_str(&about_version_text()), mtm);
    version.setFrame(frame(PAGE_MARGIN, stack_y(34.0, 20.0), 320.0, 20.0));
    version.setAutoresizingMask(top_left_mask());
    view.addSubview(&version);

    // SAFETY: target 是 SettingsTarget，且 openRepository: 是该类定义的方法。
    let link = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(REPOSITORY_URL),
            Some(target),
            Some(sel!(openRepository:)),
            mtm,
        )
    };
    link.setFrame(frame(
        PAGE_MARGIN,
        stack_y(64.0, BUTTON_HEIGHT),
        360.0,
        BUTTON_HEIGHT,
    ));
    link.setAutoresizingMask(top_left_mask());
    view.addSubview(&link);

    // SAFETY: target 是 SettingsTarget，且 openConfigDir: 是该类定义的方法。
    let open_dir = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("打开配置目录"),
            Some(target),
            Some(sel!(openConfigDir:)),
            mtm,
        )
    };
    open_dir.setFrame(frame(
        PAGE_MARGIN,
        stack_y(106.0, BUTTON_HEIGHT),
        140.0,
        BUTTON_HEIGHT,
    ));
    open_dir.setAutoresizingMask(top_left_mask());
    view.addSubview(&open_dir);

    let path = NSTextField::labelWithString(&NSString::from_str(&config_path_text()), mtm);
    path.setFrame(frame(PAGE_MARGIN, stack_y(148.0, 20.0), 600.0, 20.0));
    // 只读展示，但允许选中复制路径。
    path.setSelectable(true);
    path.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    path.setAutoresizingMask(top_left_mask());
    view.addSubview(&path);

    view
}

/// 底部操作条：「恢复默认」与「保存」右对齐，随窗口宽度调整。
fn footer_view(mtm: MainThreadMarker, target: &AnyObject) -> Retained<NSView> {
    let view = NSView::initWithFrame(
        NSView::alloc(mtm),
        frame(0.0, 0.0, WINDOW_WIDTH, FOOTER_HEIGHT),
    );
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMaxYMargin,
    );

    let save_x = WINDOW_WIDTH - PAGE_MARGIN - SAVE_BUTTON_WIDTH;
    // SAFETY: target 是 SettingsTarget，且 saveSettings: 是该类定义的方法。
    let save_button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("保存"),
            Some(target),
            Some(sel!(saveSettings:)),
            mtm,
        )
    };
    save_button.setFrame(frame(
        save_x,
        footer_button_y(),
        SAVE_BUTTON_WIDTH,
        BUTTON_HEIGHT,
    ));
    save_button.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMaxYMargin,
    );
    view.addSubview(&save_button);

    let reset_x = save_x - FOOTER_BUTTON_GAP - RESET_BUTTON_WIDTH;
    // SAFETY: target 是 SettingsTarget，且 resetSettings: 是该类定义的方法。
    let reset_button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("恢复默认"),
            Some(target),
            Some(sel!(resetSettings:)),
            mtm,
        )
    };
    reset_button.setFrame(frame(
        reset_x,
        footer_button_y(),
        RESET_BUTTON_WIDTH,
        BUTTON_HEIGHT,
    ));
    reset_button.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMaxYMargin,
    );
    view.addSubview(&reset_button);

    view
}

/// 添加一行左侧标题标签。
fn add_row_label(view: &NSView, mtm: MainThreadMarker, row: usize, title: &str) {
    let label = NSTextField::labelWithString(&NSString::from_str(title), mtm);
    label.setFrame(frame(PAGE_MARGIN, row_y(row), LABEL_WIDTH, ROW_HEIGHT));
    label.setAutoresizingMask(top_left_mask());
    view.addSubview(&label);
}

/// 添加「标题 + 弹窗」一行，返回弹窗引用。
fn add_labeled_popup(
    view: &NSView,
    mtm: MainThreadMarker,
    row: usize,
    title: &str,
    items: &[&str],
) -> Retained<NSPopUpButton> {
    add_row_label(view, mtm, row, title);
    let popup = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        frame(CONTROL_X, row_y(row), POPUP_WIDTH, ROW_HEIGHT),
        false,
    );
    for item in items {
        popup.addItemWithTitle(&NSString::from_str(item));
    }
    popup.setAutoresizingMask(top_left_mask());
    view.addSubview(&popup);
    popup
}

/// 给下拉框绑定「用户改动」通知：选中项变化时按 tag 标记脏位。
///
/// 程序化调用 `selectItemAtIndex` 不会触发 action，因此套用配置不会误标为改动。
fn wire_popup(popup: &NSPopUpButton, tag: isize, target: &AnyObject) {
    popup.setTag(tag);
    // SAFETY: target 由 SettingsWindow 强持有，覆盖 popup 的存活期；action 指向
    // 本类已实现的方法，签名与 sender 约定一致。
    unsafe {
        popup.setTarget(Some(target));
        popup.setAction(Some(sel!(popupChanged:)));
    }
}

/// 添加一行可编辑文本框，返回控件引用。
fn add_text_field(view: &NSView, mtm: MainThreadMarker, row: usize) -> Retained<NSTextField> {
    let field = NSTextField::initWithFrame(
        NSTextField::alloc(mtm),
        frame(CONTROL_X, row_y(row), FIELD_WIDTH, ROW_HEIGHT),
    );
    field.setEditable(true);
    field.setBezeled(true);
    field.setDrawsBackground(true);
    field.setAutoresizingMask(top_left_mask());
    view.addSubview(&field);
    field
}

/// 添加一行密码输入框（API Key），返回控件引用。
fn add_secure_field(
    view: &NSView,
    mtm: MainThreadMarker,
    row: usize,
) -> Retained<NSSecureTextField> {
    let field = NSSecureTextField::initWithFrame(
        NSSecureTextField::alloc(mtm),
        frame(CONTROL_X, row_y(row), FIELD_WIDTH, ROW_HEIGHT),
    );
    field.setEditable(true);
    field.setBezeled(true);
    field.setDrawsBackground(true);
    field.setAutoresizingMask(top_left_mask());
    view.addSubview(&field);
    field
}

/// 从控件读取当前值并合并写回配置文件，成功或失败都用 `NSAlert` 提示。
fn save_settings_from_controls() {
    // 先拷出配置并释放窗口借用，再弹模态提示，避免重入时重复借用。
    let config = SETTINGS_WINDOW.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|settings| settings.controls.read_config())
    });
    let Some(config) = config else {
        return;
    };
    match config.save() {
        Ok(()) => {
            // 保存成功后刷新基线：同一次打开里再次保存不应再用打开时的旧原值判断改动。
            SETTINGS_WINDOW.with(|slot| {
                if let Some(settings) = slot.borrow().as_ref() {
                    settings.controls.apply(&config);
                }
            });
            show_alert(
                "设置已保存",
                &format!("配置已写入 {}", config_store::config_path().display()),
            )
        }
        Err(error) => show_alert("保存设置失败", &error.to_string()),
    }
}

/// 把控件重置为默认值；不立即写盘，仍需用户点击「保存」。
fn reset_settings_to_defaults() {
    SETTINGS_WINDOW.with(|slot| {
        if let Some(settings) = slot.borrow().as_ref() {
            settings.controls.apply(&AppConfig::default());
        }
    });
}

/// 用 `NSOpenPanel` 选择保存目录，选中后写回只读路径标签。
fn choose_save_directory() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setAllowsMultipleSelection(false);
    panel.setPrompt(Some(&NSString::from_str("选择")));

    // 以当前目录为起点；未选择过目录时使用系统默认位置。
    let current = SETTINGS_WINDOW.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|settings| {
                settings
                    .controls
                    .save
                    .save_dir_label
                    .stringValue()
                    .to_string()
            })
            .filter(|path| !path.is_empty())
    });
    if let Some(current) = current {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&current));
        panel.setDirectoryURL(Some(&url));
    }

    if panel.runModal() != NSModalResponseOK {
        return;
    }
    let Some(url) = panel.URLs().firstObject() else {
        return;
    };
    let Some(path) = url.path() else {
        return;
    };
    let path = path.to_string();
    SETTINGS_WINDOW.with(|slot| {
        if let Some(settings) = slot.borrow().as_ref() {
            settings
                .controls
                .save
                .save_dir_label
                .setStringValue(&NSString::from_str(&path));
        }
    });
}

/// 弹出一个只有一个「好」按钮的模态提示。
fn show_alert(message: &str, detail: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(message));
    alert.setInformativeText(&NSString::from_str(detail));
    let _ = alert.addButtonWithTitle(&NSString::from_str("好"));
    alert.runModal();
}

/// 在候选值中选出与 `value` 最接近的一项下标；差值相同时取靠前项。
fn nearest_index(values: &[u32], value: u32) -> usize {
    let mut best = 0;
    let mut best_diff = u32::MAX;
    for (index, candidate) in values.iter().enumerate() {
        let diff = candidate.abs_diff(value);
        if diff < best_diff {
            best = index;
            best_diff = diff;
        }
    }
    best
}

/// 配置取值在弹窗选项中的下标；未知取值回退第一项。
fn key_index(keys: &[&str], key: &str) -> usize {
    keys.iter()
        .position(|candidate| *candidate == key)
        .unwrap_or(0)
}

/// 读取弹窗当前选中项，并限制在选项数量范围内。
fn selected_item(popup: &NSPopUpButton, item_count: usize) -> usize {
    let index = popup.indexOfSelectedItem().max(0) as usize;
    index.min(item_count.saturating_sub(1))
}

/// 关于页版本文案：应用版本由 crate 元数据提供。
fn about_version_text() -> String {
    format!("版本 {}", env!("CARGO_PKG_VERSION"))
}

/// 快捷键页文案（纯展示）。
fn screenshot_hotkey_text() -> &'static str {
    "截图热键：Cmd+Shift+A"
}

/// 配置路径展示文案，必须来自 [`crate::config_store`]。
fn config_path_text() -> String {
    config_store::config_path().to_string_lossy().into_owned()
}

/// 用 `NSWorkspace` 打开配置目录；目录不存在时先创建，避免打开失败。
fn open_config_directory() {
    let dir = config_store::app_support_dir();
    let _ = std::fs::create_dir_all(&dir);
    open_path(&dir.to_string_lossy());
}

/// 用 `NSWorkspace` 打开本地路径。
fn open_path(path: &str) {
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    NSWorkspace::sharedWorkspace().openURL(&url);
}

/// 用 `NSWorkspace` 打开网页链接。
fn open_url(url: &str) {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// 页面内第 `row` 行的 y 坐标（从顶部按固定行高、行距排列）。
///
/// AppKit 视图原点在左下，这里统一从页面顶部向下排版。
fn row_y(row: usize) -> f64 {
    stack_y(row as f64 * (ROW_HEIGHT + ROW_SPACING), ROW_HEIGHT)
}

/// 页面内第 `offset` 点处、高度为 `height` 的控件 y 坐标。
fn stack_y(offset: f64, height: f64) -> f64 {
    PAGE_HEIGHT - PAGE_MARGIN - offset - height
}

/// 底部操作条的按钮 y 坐标（垂直居中）。
fn footer_button_y() -> f64 {
    (FOOTER_HEIGHT - BUTTON_HEIGHT) / 2.0
}

/// 左上角锚定：窗口变高变宽时控件保持与顶部、左侧的距离。
fn top_left_mask() -> NSAutoresizingMaskOptions {
    NSAutoresizingMaskOptions::ViewMaxXMargin | NSAutoresizingMaskOptions::ViewMinYMargin
}

/// 构造矩形。
fn frame(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

/// 把具体的 Objective-C 对象借用为 `AnyObject`（所有对象共享同一表示）。
fn as_any_object<T: Message>(object: &Retained<T>) -> &AnyObject {
    // SAFETY: 任意 Objective-C 对象指针都可以安全地按 AnyObject 重新借用，
    // 返回引用的生命周期与输入借用一致，由调用方保证对象存活。
    unsafe { &*(Retained::as_ptr(object).cast::<AnyObject>()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn about_version_text_contains_crate_version() {
        let text = about_version_text();
        assert!(text.starts_with("版本 "), "版本文案缺少前缀：{text}");
        assert!(
            text.contains(env!("CARGO_PKG_VERSION")),
            "版本文案未包含 crate 版本：{text}"
        );
    }

    #[test]
    fn config_path_text_comes_from_config_store() {
        let text = config_path_text();
        assert!(
            text.ends_with("config.toml"),
            "配置路径应以 config.toml 结尾：{text}"
        );
    }

    #[test]
    fn nearest_index_picks_closest_candidate() {
        assert_eq!(nearest_index(&DELAY_MILLIS, 0), 0);
        assert_eq!(nearest_index(&DELAY_MILLIS, 900), 1);
        // 与前后两项差值相同时取靠前项。
        assert_eq!(nearest_index(&DELAY_MILLIS, 1500), 1);
        assert_eq!(nearest_index(&DELAY_MILLIS, 2900), 3);
        assert_eq!(nearest_index(&HISTORY_LIMITS, 80), 2);
        assert_eq!(nearest_index(&HISTORY_LIMITS, 5), 0);
    }

    #[test]
    fn key_index_maps_known_values_and_falls_back_to_first() {
        assert_eq!(key_index(&THEME_KEYS, "system"), 0);
        assert_eq!(key_index(&THEME_KEYS, "dark"), 2);
        assert_eq!(key_index(&THEME_KEYS, "unknown"), 0);
        assert_eq!(key_index(&LANG_KEYS, CHINESE_LANG_CODE), 1);
        assert_eq!(key_index(&LANG_KEYS, "ko"), 4);
    }

    #[test]
    fn untouched_popups_save_original_config_values() {
        // Windows 或其他来源写入的合法值不在 macOS 档位里，未改动时必须原样保留。
        let original = AppConfig {
            history_limit: 20,
            capture_delay_ms: 500,
            translate_target_lang: "fr".to_string(),
            ui_theme: "dark".to_string(),
            ..AppConfig::default()
        };
        let merged = merge_popup_selection(
            &original,
            PopupDirty::default(),
            key_index(&THEME_KEYS, &original.ui_theme),
            nearest_index(&DELAY_MILLIS, original.capture_delay_ms),
            nearest_index(&HISTORY_LIMITS, original.history_limit),
            key_index(&LANG_KEYS, &original.translate_target_lang),
        );
        assert_eq!(merged, original, "未改动的下拉项不能改写原配置");
    }

    #[test]
    fn changed_popups_write_selected_tier() {
        let original = AppConfig {
            history_limit: 20,
            capture_delay_ms: 500,
            ..AppConfig::default()
        };
        // 依次选择「浅色 / 2 秒 / 200 张 / 韩文」。
        let dirty = PopupDirty {
            theme: true,
            delay: true,
            history: true,
            lang: true,
        };
        let merged = merge_popup_selection(&original, dirty, 1, 2, 3, 4);
        assert_eq!(merged.ui_theme, "light");
        assert_eq!(merged.capture_delay_ms, DELAY_MILLIS[2]);
        assert_eq!(merged.history_limit, HISTORY_LIMITS[3]);
        assert_eq!(merged.translate_target_lang, "ko");
        // 未改动的文本类字段仍沿用原配置。
        assert_eq!(merged.filename_template, original.filename_template);
    }

    #[test]
    fn reselecting_displayed_tier_applies_it() {
        // 原值 20 在列表里显示为「10 张」；用户主动选中这一项时必须写入 10，
        // 不能被当成「未改动」继续保留 20（否则界面显示与实际生效值长期不一致）。
        let original = AppConfig {
            history_limit: 20,
            translate_target_lang: "fr".to_string(),
            ..AppConfig::default()
        };
        let dirty = PopupDirty {
            history: true,
            lang: true,
            ..PopupDirty::default()
        };
        let merged = merge_popup_selection(
            &original,
            dirty,
            key_index(&THEME_KEYS, &original.ui_theme),
            nearest_index(&DELAY_MILLIS, original.capture_delay_ms),
            nearest_index(&HISTORY_LIMITS, original.history_limit),
            key_index(&LANG_KEYS, &original.translate_target_lang),
        );
        assert_eq!(
            merged.history_limit, HISTORY_LIMITS[0],
            "选中「10 张」应写入 10"
        );
        assert_eq!(
            merged.translate_target_lang,
            LANG_KEYS[key_index(&LANG_KEYS, &original.translate_target_lang)],
            "选中显示项应写入该项对应的键"
        );
    }
}
