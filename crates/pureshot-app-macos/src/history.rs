//! 截图历史：PNG 落盘、按数量清理与「截图历史」窗口。
//!
//! 历史文件存放在 `~/Library/Application Support/PureShot/history`（由
//! [`crate::config_store::app_support_dir`] 决定），保留条数取配置的
//! `history_limit`（默认 50），超出后按文件名（即时间）删除最旧的文件。
//! 窗口用原生 `NSTableView` 列出文件，双击用 `NSWorkspace` 打开，
//! 底部按钮打开历史目录。

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSButton,
    NSControlTextEditingDelegate, NSScrollView, NSTableColumn, NSTableView,
    NSTableViewColumnAutoresizingStyle, NSTableViewDataSource, NSTableViewDelegate, NSTextField,
    NSView, NSWindow, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    MainThreadMarker, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL,
};

use crate::app_config::AppConfig;
use crate::config_store;
use crate::png;

/// 历史目录名。
const HISTORY_DIR_NAME: &str = "history";

/// 历史窗口标题。
const WINDOW_TITLE: &str = "截图历史";
/// 窗口内容尺寸（点）。
const WINDOW_WIDTH: f64 = 460.0;
const WINDOW_HEIGHT: f64 = 520.0;
/// 页面内边距、控件间距与高度（点）。
const MARGIN: f64 = 16.0;
const SPACING: f64 = 12.0;
const BUTTON_HEIGHT: f64 = 32.0;
const ROW_HEIGHT: f64 = 24.0;
/// 列表区域高度：窗口高度减去上下边距、底部按钮与间距。
const LIST_HEIGHT: f64 = WINDOW_HEIGHT - 3.0 * MARGIN - BUTTON_HEIGHT - SPACING;

/// 历史存储目录。
pub fn history_dir() -> PathBuf {
    config_store::app_support_dir().join(HISTORY_DIR_NAME)
}

/// 单次写入后清理历史时使用的保留条数。
///
/// 取配置的 `history_limit`；`AppConfig::load` 已按共享规则把它收敛到
/// `5..=500`，这里只做最后一道下限保护，避免异常值把刚写入的历史也删掉。
fn effective_history_limit(configured: u32) -> usize {
    configured.max(1) as usize
}

/// 把截图写入历史目录，返回写入的文件路径；编码或写入失败时返回 `None`。
pub fn record(image: &CGImage) -> Option<PathBuf> {
    let data = png::encode_png(image)?;
    let dir = history_dir();
    fs::create_dir_all(&dir).ok()?;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis();
    let bytes = data.to_vec();
    let path = write_history_file(&dir, millis, &bytes)?;
    // 写入后立刻清理，避免目录无限增长；失败只忽略，等下次记录再清理。
    prune_history_dir(
        &dir,
        effective_history_limit(AppConfig::load().history_limit),
    );
    Some(path)
}

/// 打开（重建并置前）「截图历史」窗口。
///
/// 每次打开都重新读取目录，保证列表反映最新历史；旧窗口直接收起释放。
pub fn open(mtm: MainThreadMarker) {
    let mut files = list_history_files(&history_dir());
    // 列表展示最新的在前。
    files.reverse();

    let history = HistoryWindow::build(mtm, files);
    history.window.makeKeyAndOrderFront(None);
    HISTORY_WINDOW.with(|slot| {
        if let Some(previous) = slot.borrow_mut().replace(history) {
            previous.window.orderOut(None);
        }
    });
    NSApplication::sharedApplication(mtm).activate();
}

/// 历史文件名：固定 13 位 Unix 毫秒时间戳 + `.png`。
///
/// 目标格式 `yyyyMMdd-HHmmss-SSS` 需要本地时区换算，标准库不提供时区数据；
/// 固定位数的毫秒时间戳按文件名排序就是按时间排序，清理最旧文件时无需解析时间。
fn history_file_name(unix_millis: u128) -> String {
    format!("{unix_millis:013}.png")
}

/// 同一毫秒内并发占名的最多尝试次数；超出后放弃本次写入，避免无限循环。
const MAX_HISTORY_NAME_ATTEMPTS: u128 = 1000;

/// 以独占方式创建历史文件并写入数据，返回写入路径。
///
/// 用 `create_new` 原子占名：后台长截图线程与主线程可能在同一毫秒记录，
/// 只检查路径是否存在再写入会让两边选中同一文件名并互相覆盖。文件名已被
/// 占用时顺延毫秒重试，保持「文件名升序即时间升序」的清理前提。
fn write_history_file(dir: &Path, unix_millis: u128, data: &[u8]) -> Option<PathBuf> {
    for offset in 0..MAX_HISTORY_NAME_ATTEMPTS {
        let path = dir.join(history_file_name(unix_millis + offset));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        };
        if file.write_all(data).is_err() {
            // 写入失败时清掉刚占名的空文件，避免留下损坏历史。
            drop(file);
            let _ = fs::remove_file(&path);
            return None;
        }
        return Some(path);
    }
    None
}

/// 列出目录中的 PNG 文件名，按文件名升序（由旧到新）；目录不存在或不可读时返回空。
fn list_png_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|name| name.to_ascii_lowercase().ends_with(".png"))
        .collect();
    names.sort();
    names
}

/// 列出历史目录中的 PNG 文件路径，按文件名升序（由旧到新）。
fn list_history_files(dir: &Path) -> Vec<PathBuf> {
    list_png_names(dir)
        .into_iter()
        .map(|name| dir.join(name))
        .collect()
}

/// 超过 `keep` 个时返回应删除的最旧文件名；`names` 假定已按文件名升序排列。
fn names_to_prune(names: &[String], keep: usize) -> Vec<String> {
    if names.len() <= keep {
        return Vec::new();
    }
    names[..names.len() - keep].to_vec()
}

/// 删除历史目录中超出数量上限的最旧 PNG；删除失败只忽略，留待下次清理。
fn prune_history_dir(dir: &Path, keep: usize) {
    for name in names_to_prune(&list_png_names(dir), keep) {
        let _ = fs::remove_file(dir.join(name));
    }
}

/// 表格数据源、委托与双击动作 target 的持有者。
struct HistoryControllerIvars {
    /// 历史文件路径，列表按此顺序展示（最新的在前）。
    files: Vec<PathBuf>,
    /// 双击动作需要从表格读取当前选中行，因此强持有表格。
    table: Retained<NSTableView>,
}

define_class!(
    // SAFETY: NSObject 与两个委托协议都没有额外的子类化要求，本类不实现 Drop。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HistoryControllerIvars]
    struct HistoryController;

    // SAFETY: NSObjectProtocol 没有安全要求。
    unsafe impl NSObjectProtocol for HistoryController {}

    // SAFETY: 委托协议的方法都是可选的，这里只实现数据源、行视图与两个动作。
    unsafe impl NSControlTextEditingDelegate for HistoryController {}
    unsafe impl NSTableViewDataSource for HistoryController {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table_view: &NSTableView) -> isize {
            self.ivars().files.len() as isize
        }
    }
    unsafe impl NSTableViewDelegate for HistoryController {
        // 返回 Objective-C 对象时必须用 method_id，走 objc2 的保留计数/自动释放转换。
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(
            &self,
            _table_view: &NSTableView,
            _table_column: Option<&NSTableColumn>,
            row: isize,
        ) -> Option<Retained<NSView>> {
            // method_id 的包装函数返回 RetainedReturnValue，方法体内不能提前 return，
            // 因此用 Option 链式组合出结果。
            let name = usize::try_from(row)
                .ok()
                .and_then(|row| self.ivars().files.get(row))
                .and_then(|file| file.file_name())
                .map(|name| name.to_string_lossy().into_owned());
            name.map(|name| {
                let label = NSTextField::labelWithString(&NSString::from_str(&name), self.mtm());
                label.into_super().into_super()
            })
        }
    }

    impl HistoryController {
        // 双击列表条目：用 NSWorkspace 打开对应 PNG。
        #[unsafe(method(openSelected:))]
        fn open_selected(&self, _sender: Option<&AnyObject>) {
            let Ok(row) = usize::try_from(self.ivars().table.selectedRow()) else {
                return;
            };
            if let Some(file) = self.ivars().files.get(row) {
                open_path(file);
            }
        }

        #[unsafe(method(openHistoryDir:))]
        fn open_history_dir(&self, _sender: Option<&AnyObject>) {
            let dir = history_dir();
            let _ = fs::create_dir_all(&dir);
            open_path(&dir);
        }
    }
);

impl HistoryController {
    fn new(
        mtm: MainThreadMarker,
        files: Vec<PathBuf>,
        table: Retained<NSTableView>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HistoryControllerIvars { files, table });
        // SAFETY: NSObject 的 init 签名正确。
        unsafe { msg_send![super(this), init] }
    }
}

/// 历史窗口与其数据源；窗口关闭后保留到下次打开时替换。
struct HistoryWindow {
    window: Retained<NSWindow>,
    /// 表格对 dataSource / delegate / target 都是弱引用，必须由这里强持有。
    _controller: Retained<HistoryController>,
}

thread_local! {
    /// 当前历史窗口；重复打开时重建并释放旧窗口。
    static HISTORY_WINDOW: RefCell<Option<HistoryWindow>> = const { RefCell::new(None) };
}

impl HistoryWindow {
    fn build(mtm: MainThreadMarker, files: Vec<PathBuf>) -> Self {
        let has_files = !files.is_empty();
        let content = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(WINDOW_WIDTH, WINDOW_HEIGHT),
            ),
        );
        content.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );

        let table = build_table(mtm);
        let controller = HistoryController::new(mtm, files, table.clone());
        let target = as_any_object(&controller);
        // SAFETY: target 是 HistoryController，两个选择器都是该类已定义的方法；
        // 表格的 dataSource / delegate / target 都是弱引用，由 HistoryWindow 强持有 controller。
        unsafe {
            table.setTarget(Some(target));
            table.setDoubleAction(Some(sel!(openSelected:)));
            table.setDataSource(Some(ProtocolObject::from_ref(&*controller)));
            table.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        }
        // 显式刷新一次，确保首次显示时按数据源生成行。
        table.reloadData();

        if has_files {
            content.addSubview(&scroll_view(mtm, &table));
        } else {
            let label = NSTextField::labelWithString(&NSString::from_str("暂无截图历史"), mtm);
            label.setFrame(empty_label_frame());
            label.setAutoresizingMask(centered_mask());
            content.addSubview(&label);
        }

        // SAFETY: target 是 HistoryController，openHistoryDir: 是该类已定义的方法。
        let open_dir = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("打开历史目录"),
                Some(target),
                Some(sel!(openHistoryDir:)),
                mtm,
            )
        };
        open_dir.setFrame(NSRect::new(
            NSPoint::new(MARGIN, MARGIN),
            NSSize::new(140.0, BUTTON_HEIGHT),
        ));
        content.addSubview(&open_dir);

        // SAFETY: contentRect、styleMask 与 backing 类型合法；
        // 窗口由 HISTORY_WINDOW 持有，Closing 时不能让 AppKit 释放。
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(WINDOW_WIDTH, WINDOW_HEIGHT),
                ),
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
        // SAFETY: 窗口由 HISTORY_WINDOW 持有并在下次打开时替换，关闭时不能释放。
        unsafe { window.setReleasedWhenClosed(false) };
        // 跟随设置里的外观主题（浅色/深色/跟随系统）。
        crate::app::apply_window_theme(&window);
        window.center();

        Self {
            window,
            _controller: controller,
        }
    }
}

/// 构建单列、无表头的文件列表。
fn build_table(mtm: MainThreadMarker) -> Retained<NSTableView> {
    let table = NSTableView::initWithFrame(
        NSTableView::alloc(mtm),
        NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(WINDOW_WIDTH - 2.0 * MARGIN, LIST_HEIGHT),
        ),
    );
    table.setRowHeight(ROW_HEIGHT);
    table.setUsesAlternatingRowBackgroundColors(true);
    table.setAllowsMultipleSelection(false);
    table.setHeaderView(None);
    table.setColumnAutoresizingStyle(
        NSTableViewColumnAutoresizingStyle::UniformColumnAutoresizingStyle,
    );
    table.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);

    let column =
        NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &NSString::from_str("file"));
    column.setWidth(WINDOW_WIDTH - 2.0 * MARGIN - 20.0);
    table.addTableColumn(&column);
    table
}

/// 把表格放进带垂直滚动条的滚动视图，并随窗口一起伸缩。
fn scroll_view(mtm: MainThreadMarker, table: &NSTableView) -> Retained<NSScrollView> {
    let scroll = NSScrollView::initWithFrame(
        NSScrollView::alloc(mtm),
        NSRect::new(
            NSPoint::new(MARGIN, MARGIN + BUTTON_HEIGHT + SPACING),
            NSSize::new(WINDOW_WIDTH - 2.0 * MARGIN, LIST_HEIGHT),
        ),
    );
    scroll.setHasVerticalScroller(true);
    scroll.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    scroll.setDocumentView(Some(table));
    scroll
}

/// 空列表提示文字的位置：窗口水平居中、垂直居中。
fn empty_label_frame() -> NSRect {
    NSRect::new(
        NSPoint::new(MARGIN, WINDOW_HEIGHT / 2.0 - ROW_HEIGHT / 2.0),
        NSSize::new(WINDOW_WIDTH - 2.0 * MARGIN, ROW_HEIGHT),
    )
}

/// 居中锚定：窗口缩放时提示文字保持水平和垂直居中。
fn centered_mask() -> NSAutoresizingMaskOptions {
    NSAutoresizingMaskOptions::ViewMinXMargin
        | NSAutoresizingMaskOptions::ViewMaxXMargin
        | NSAutoresizingMaskOptions::ViewMinYMargin
        | NSAutoresizingMaskOptions::ViewMaxYMargin
}

/// 用 `NSWorkspace` 打开本地文件或目录。
fn open_path(path: &Path) {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSWorkspace::sharedWorkspace().openURL(&url);
}

/// 把具体的 Objective-C 对象借用为 `AnyObject`（所有对象共享同一表示）。
fn as_any_object<T: Message>(object: &Retained<T>) -> &AnyObject {
    // SAFETY: 任意 Objective-C 对象都可以按 AnyObject 借用，返回引用的生命周期与输入一致。
    unsafe { &*(Retained::as_ptr(object).cast::<AnyObject>()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// 测试用唯一临时目录，Drop 时递归清理；不触碰真实 Application Support。
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "pureshot-history-test-{}-{}-{}",
                std::process::id(),
                TEST_SEQ.fetch_add(1, Ordering::Relaxed),
                tag
            ));
            fs::create_dir_all(&path).expect("创建测试临时目录失败");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn file_names_sort_by_time_and_keep_png_suffix() {
        let older = history_file_name(1_700_000_000_000);
        let newer = history_file_name(1_700_000_000_001);
        assert!(older.ends_with(".png"));
        assert_eq!(older.len(), newer.len(), "固定位数才能按字典序比较时间");
        assert!(older < newer, "文件名升序应与时间升序一致");
    }

    #[test]
    fn names_to_prune_removes_oldest_over_limit() {
        let keep = 50;
        let names: Vec<String> = (0..55)
            .map(|index| history_file_name(1_700_000_000_000 + index))
            .collect();
        let removed = names_to_prune(&names, keep);
        assert_eq!(removed.len(), 5);
        assert_eq!(removed, names[..5].to_vec());
        // 未超过上限时不删除任何文件。
        assert!(names_to_prune(&names[..keep], keep).is_empty());
    }

    #[test]
    fn effective_history_limit_keeps_at_least_one_file() {
        // 配置异常为 0 时仍保留最近 1 个，避免刚写入的历史被立刻删除。
        assert_eq!(effective_history_limit(0), 1);
        assert_eq!(effective_history_limit(1), 1);
        // 正常配置值原样生效，避免继续固定为 50。
        assert_eq!(effective_history_limit(20), 20);
        assert_eq!(effective_history_limit(500), 500);
    }

    #[test]
    fn same_millisecond_records_use_distinct_paths() {
        let dir = TestDir::new("same-millis");
        let first =
            write_history_file(dir.path(), 1_700_000_000_000, b"first").expect("首次写入失败");
        let second =
            write_history_file(dir.path(), 1_700_000_000_000, b"second").expect("二次写入失败");

        assert_ne!(first, second, "同一毫秒的两次记录不能选中同一路径");
        assert_eq!(
            second,
            dir.path().join(history_file_name(1_700_000_000_001))
        );
        assert_eq!(fs::read(&first).expect("读取首个文件失败"), b"first");
        assert_eq!(fs::read(&second).expect("读取第二个文件失败"), b"second");
    }

    #[test]
    fn prune_history_dir_only_touches_png_files() {
        let dir = TestDir::new("prune");
        for index in 0..5 {
            fs::write(dir.path().join(history_file_name(1000 + index)), b"png")
                .expect("写入测试 PNG 失败");
        }
        fs::write(dir.path().join("note.txt"), b"text").expect("写入非 PNG 文件失败");
        // 与 PNG 同名的目录不能被当成文件删除。
        fs::create_dir(dir.path().join("sub.png")).expect("创建目录失败");

        let files = list_history_files(dir.path());
        assert_eq!(files.len(), 5, "只应列出 PNG 文件");

        prune_history_dir(dir.path(), 3);
        let remaining = list_png_names(dir.path());
        assert_eq!(
            remaining,
            vec![
                history_file_name(1002),
                history_file_name(1003),
                history_file_name(1004),
            ]
        );
        assert!(
            dir.path().join("note.txt").exists(),
            "非 PNG 文件不能被删除"
        );
        assert!(
            dir.path().join("sub.png").is_dir(),
            "目录不能被当成文件删除"
        );
    }
}
