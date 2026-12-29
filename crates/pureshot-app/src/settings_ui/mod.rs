//! 现代化自绘设置中心窗口模块。
//!
//! 职责划分：
//! - `mod.rs`：窗口生命周期、Win32 消息循环、滚动条拖拽、热键录制调度、定时器（提示淡出与重置二次确认），
//!   以及单行原生 `EDIT` 子类化；
//! - [`state`]：设置窗口运行时状态、输入字段与状态变更辅助；
//! - [`update`]：更新检查/下载事件轮询与安装调度；
//! - [`render`]：主界面绘制；[`hit`]：命中测试；
//! - [`input`]：键盘、输入框与下拉选择处理；[`dialogs`]：模态文件/目录对话框与数据目录切换；
//! - [`controls`]：复选框/下拉/输入框/只读路径预览公共表单控件、吸顶标题栏、现代半透明滚动条与下拉浮层绘制；
//! - [`pages`]：9 个侧边栏分页（系统、截图与贴图、标注、保存、文字识别、翻译、快捷键、配置迁移、关于）的内容布局与绘制。

mod controls;
mod dialogs;
mod hit;
mod input;
mod pages;
mod render;
mod state;
mod update;

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::Command;

use pureshot_core::{PhysicalPoint, PhysicalRect};
use pureshot_ocr::{detect_local_ocr_paths, AiApiProtocol, AiVisionOcrConfig, AiVisionOcrEngine};
use pureshot_platform::{PlatformError, MAX_EXTRA_CAPTURE_HOTKEYS};
use pureshot_ui::selection_aspect::AspectRatio;
use tracing::info;
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, DeleteObject, EndPaint, GetMonitorInfoW,
    GetStockObject, InvalidateRect, MonitorFromWindow, ScreenToClient, SetBkColor, SetTextColor,
    SetWindowRgn, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    FF_DONTCARE, FW_NORMAL, HDC, MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, WHITE_BRUSH,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::ImmGetVirtualKey;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MapVirtualKeyW, ReleaseCapture, SetCapture, SetFocus, MAPVK_VSC_TO_VK, VK_CONTROL,
    VK_ESCAPE, VK_MENU, VK_PROCESSKEY, VK_RETURN, VK_SHIFT, VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, GetClientRect, GetParent, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, IsZoomed, KillTimer, MoveWindow, PostMessageW,
    RegisterClassW, SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowTextW,
    ShowWindow, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, EN_CHANGE, EN_KILLFOCUS, ES_AUTOHSCROLL,
    GWLP_USERDATA, GWLP_WNDPROC, GWL_STYLE, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION,
    HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, MINMAXINFO, NCCALCSIZE_PARAMS,
    SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOW, WM_CHAR,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE,
    WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SETFONT, WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOMMAND,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_USER, WNDCLASSW, WNDPROC, WS_CAPTION, WS_CHILD,
    WS_CLIPCHILDREN, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::canvas::COLOR_PALETTE;
use crate::config::{AnnotationPrefs, AppConfig};
use crate::floating_ui::{
    apply_cursor, apply_window_app_icon, mouse_point, track_mouse_leave, window_scale_factor,
    CursorKind, WM_MOUSELEAVE,
};
use crate::text::FontSet;
use crate::toast::ToastTone;
use crate::updater::cached_available_update;

use self::dialogs::{run_modal_dialog, ModalDialogAction};
use self::hit::hit_control;
use self::input::{apply_dropdown_choice, apply_edit_text, handle_settings_key};
use self::render::render_settings;
use self::state::{
    clear_reset_confirm, input_field_mut, path_field_mut, persist_config, set_notice, toggle_flag,
    InputId, PathField, SettingsState,
};
use self::update::{
    poll_update_events, start_check_or_install_update, sync_cached_update_into_state,
};

const SETTINGS_CLASS: windows::core::PCWSTR = w!("PureShot.SettingsWindow");
const WM_AI_TEST_DONE: u32 = WM_USER + 61;
const WM_TRANSLATE_TEST_DONE: u32 = WM_USER + 62;
/// 设置页内检查更新导致新版本状态变化时，通知主控制器刷新托盘提示。
pub const WM_UPDATE_STATE_CHANGED: u32 = WM_USER + 142;
const TIMER_UPDATE: usize = 103;
const EM_SETSEL: u32 = 0x00B1;
const EM_SETPASSWORDCHAR: u32 = 0x00CC;
const TIMER_RESET_CONFIRM: usize = 102;
const RESET_CONFIRM_DURATION_MS: u32 = 3500;

pub(super) const UPDATE_INTERVAL_OPTIONS: [(&str, &str); 3] =
    [("daily", "每天"), ("weekly", "每周"), ("manual", "仅手动")];

pub(super) const DELAY_CAPTURE_OPTIONS: [(u32, &str); 5] = [
    (3, "3 秒"),
    (5, "5 秒（默认）"),
    (10, "10 秒"),
    (15, "15 秒"),
    (30, "30 秒"),
];

pub(super) const AI_PROTOCOL_OPTIONS: [(&str, &str); 3] = [
    ("openai", "OpenAI 兼容协议（/chat/completions）"),
    ("ollama", "Ollama 原生协议（/api/chat）"),
    ("anthropic", "Anthropic 协议（/v1/messages）"),
];

/// AI 档案下拉首项：当前配置尚未保存为档案或已解除关联时的显示文案。
pub(super) const AI_PROFILE_UNSAVED_LABEL: &str = "未保存（当前配置）";

pub(super) const TRANSLATE_ENGINE_OPTIONS: [(&str, &str); 3] = [
    ("auto", "自动（AI 已配置时优先）"),
    ("ai", "AI 模型翻译"),
    ("free", "免 Key 在线翻译"),
];

pub(super) const TRANSLATE_LANG_OPTIONS: [(&str, &str); 17] = pureshot_ocr::TARGET_LANGUAGES;

pub(super) const TRANSLATE_FREE_PRIORITY_OPTIONS: [(&str, &str); 2] =
    [("bing", "Bing（推荐）"), ("google", "Google")];

pub(super) const HISTORY_LIMIT_OPTIONS: [(usize, &str); 4] = [
    (20, "保留 20 条"),
    (50, "保留 50 条（推荐）"),
    (100, "保留 100 条"),
    (200, "保留 200 条"),
];

pub(super) const SNAP_MODE_OPTIONS: [(bool, &str); 2] = [
    (false, "智能最小 UI 元素（推荐）"),
    (true, "仅检测顶层窗口"),
];

pub(super) const PIN_CARD_STYLE_OPTIONS: [(&str, &str); 2] = [
    ("elevated", "主题色光晕（推荐）"),
    ("minimal", "极简柔和灰影"),
];

pub(super) const PIN_DBLCLK_OPTIONS: [(&str, &str); 3] = [
    ("close", "关闭贴图（默认）"),
    ("reset", "还原 100% 原始尺寸"),
    ("none", "无动作"),
];

pub(super) const HISTORY_MODE_OPTIONS: [(&str, &str); 2] = [
    ("results", "仅保存成品（推荐）"),
    ("full", "保存可编辑会话"),
];

pub(super) const OCR_AFTER_ACTION_OPTIONS: [(&str, &str); 3] = [
    ("none", "仅打开文字提取窗口"),
    ("copy", "复制文本并保留窗口"),
    ("copy_close", "复制文本并关闭窗口"),
];

pub(super) const OCR_FORMATTING_OPTIONS: [(&str, &str); 2] =
    [("keep", "保留原样"), ("join_lines", "合并为段落")];

pub(super) const OCR_PUNCTUATION_OPTIONS: [(&str, &str); 3] = [
    ("keep", "保持原样"),
    ("halfwidth", "转半角"),
    ("fullwidth", "转全角"),
];

pub(super) const SELECTION_STYLE_OPTIONS: [(&str, &str); 3] = [
    ("none", "无样式（默认）"),
    ("rounded", "圆角边框"),
    ("card", "圆角卡片阴影"),
];

pub(super) const SILENT_ACTION_OPTIONS: [(&str, &str); 4] = [
    ("copy", "复制图片"),
    ("pin", "贴图"),
    ("save", "保存到目录"),
    ("ocr", "文字识别"),
];

pub(super) const SILENT_POST_ACTION_OPTIONS: [(&str, &str); 4] = [
    ("none", "无"),
    ("save_after_copy", "复制后保存"),
    ("copy_after_pin", "贴图后复制图片"),
    ("copy_file_after_save", "保存后复制文件"),
];

pub(super) const PIN_MIDDLE_CLICK_OPTIONS: [(&str, &str); 3] = [
    ("none", "无动作"),
    ("close", "关闭贴图"),
    ("reset", "还原 100% 尺寸"),
];

pub(super) const CAPTURE_DOUBLE_CLICK_OPTIONS: [(&str, &str); 6] = [
    ("copy", "复制图片（默认）"),
    ("save", "保存"),
    ("pin", "贴图"),
    ("ocr", "文字识别"),
    ("cancel", "取消截图"),
    ("none", "无动作"),
];

pub(super) const CAPTURE_MIDDLE_CLICK_OPTIONS: [(&str, &str); 6] = [
    ("none", "无动作"),
    ("pin", "贴图"),
    ("copy", "复制图片"),
    ("save", "保存"),
    ("ocr", "文字识别"),
    ("cancel", "取消截图"),
];

pub(super) const SAVE_IMAGE_FORMAT_OPTIONS: [(&str, &str); 3] =
    [("png", "PNG"), ("jpeg", "JPEG"), ("bmp", "BMP")];

pub(super) const PNG_COMPRESSION_OPTIONS: [(&str, &str); 3] =
    [("fast", "快速"), ("balanced", "标准"), ("best", "高压缩")];

/// 选区宽高比配置键对应的中文标签；未知键回退「自由」。
pub(super) fn selection_aspect_label(key: &str) -> &'static str {
    AspectRatio::ALL
        .iter()
        .find(|ratio| ratio.key() == key)
        .map(|ratio| ratio.label())
        .unwrap_or("自由")
}

pub(super) const ANNO_THICKNESS_OPTIONS: [(u32, &str); 5] = [
    (2, "2 px（极细）"),
    (4, "4 px（偏细）"),
    (6, "6 px（推荐）"),
    (10, "10 px（偏粗）"),
    (16, "16 px（醒目）"),
];

pub(super) const ANNO_TEXT_SIZE_OPTIONS: [(u32, &str); 5] = [
    (16, "16 px"),
    (22, "22 px"),
    (36, "36 px"),
    (50, "50 px（默认）"),
    (64, "64 px"),
];

pub(super) const ANNO_CORNER_RADIUS_OPTIONS: [(u32, &str); 4] = [
    (0, "0 px（直角）"),
    (6, "6 px（微圆角）"),
    (12, "12 px（柔圆角）"),
    (24, "24 px（大圆角）"),
];

pub(super) const WATERMARK_ANGLE_OPTIONS: [(i32, &str); 4] = [
    (-30, "-30°（推荐）"),
    (-45, "-45°"),
    (0, "0°（水平）"),
    (30, "30°"),
];

pub(super) const WATERMARK_OPACITY_OPTIONS: [(u8, &str); 4] = [
    (15, "15%（极淡）"),
    (28, "28%（推荐）"),
    (45, "45%（适中）"),
    (65, "65%（清晰）"),
];

pub(super) const OCR_OPTIONS: [(&str, &str); 5] = [
    ("local", "本地 OCR（默认）"),
    ("windows", "Windows 原生 OCR"),
    ("pp_ocr", "PP-OCR 离线引擎"),
    ("ai", "AI 多模态 OCR"),
    ("auto", "自动（AI 已配置时优先）"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsTab {
    System,
    Capture,
    Annotation,
    Save,
    Ocr,
    Translate,
    Shortcuts,
    ConfigMigration,
    About,
}

impl SettingsTab {
    const ALL: [Self; 9] = [
        Self::System,
        Self::Capture,
        Self::Annotation,
        Self::Save,
        Self::Ocr,
        Self::Translate,
        Self::Shortcuts,
        Self::ConfigMigration,
        Self::About,
    ];

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::System => "通用",
            Self::Capture => "截图与贴图",
            Self::Annotation => "标注",
            Self::Save => "保存",
            Self::Ocr => "文字识别",
            Self::Translate => "翻译",
            Self::Shortcuts => "快捷键",
            Self::ConfigMigration => "配置迁移",
            Self::About => "关于",
        }
    }

    /// 顶部栏与侧边栏共用的分页图标。
    pub(super) const fn icon_kind(self) -> crate::icons::SettingsIconKind {
        use crate::icons::SettingsIconKind;
        match self {
            Self::System => SettingsIconKind::System,
            Self::Capture => SettingsIconKind::Capture,
            Self::Annotation => SettingsIconKind::Annotation,
            Self::Save => SettingsIconKind::Save,
            Self::Ocr => SettingsIconKind::Ocr,
            Self::Translate => SettingsIconKind::Translate,
            Self::Shortcuts => SettingsIconKind::Shortcuts,
            Self::ConfigMigration => SettingsIconKind::ConfigMigration,
            Self::About => SettingsIconKind::About,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DropdownId {
    UpdateInterval,
    HistoryLimit,
    HistoryMode,
    SnapMode,
    SelectionAspect,
    DelayCaptureSeconds,
    PinCardStyle,
    PinDoubleClick,
    AnnoThickness,
    AnnoTextSize,
    AnnoCornerRadius,
    WatermarkAngle,
    WatermarkOpacity,
    OcrEngine,
    OcrAfterAction,
    OcrFormatting,
    OcrPunctuation,
    SelectionStyle,
    SilentAction,
    SilentPostAction,
    PinMiddleClick,
    CaptureDoubleClick,
    CaptureMiddleClick,
    SaveImageFormat,
    PngCompression,
    AiProviderPreset,
    AiProfile,
    AiProtocol,
    TranslateEngine,
    TranslateProtocol,
    TranslateLang,
    TranslateFreePriority,
}
#[derive(Debug, Clone, Default)]
pub struct ActiveHotkeys {
    pub capture: String,
    pub capture_extra: Vec<Option<String>>,
    pub quick_copy: Option<String>,
    pub delayed_capture: Option<String>,
    pub pin: Option<String>,
    pub toggle_pins: Option<String>,
    pub translate: Option<String>,
    pub record: Option<String>,
    pub capture_window: Option<String>,
    pub capture_monitor: Option<String>,
    pub capture_fullscreen: Option<String>,
    pub capture_last: Option<String>,
    pub ocr: Option<String>,
    pub translate_selection: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HotkeyTarget {
    Capture,
    CaptureExtra(usize),
    NewCaptureExtra,
    QuickCopy,
    DelayedCapture,
    Pin,
    TogglePins,
    Translate,
    Record,
    CaptureWindow,
    CaptureMonitor,
    CaptureFullscreen,
    CaptureLast,
    Ocr,
    TranslateSelection,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ControlId {
    Tab(SettingsTab),
    SidebarToggle,
    WindowMinimize,
    WindowMaximize,
    WindowClose,
    ThemeSegment(u8),
    Hint(usize),
    /// 禁用控件的悬浮说明（只响应悬停，不响应点击）。
    Tip(usize),
    ResetDefaults,
    CheckAutoStart,
    CheckStartupNotification,
    CheckAutoSave,
    CheckHistoryEnabled,
    CheckShowGuide,
    CheckPinTopmost,
    CheckCaptureCursor,
    CheckSilentExecution,
    CheckPinPersist,
    CheckPinPersistClosed,
    CheckPinAutoFit,
    CheckPinCopyClose,
    CheckConfirmExit,
    CheckSmartPixelSnap,
    CheckPinHideToTop,
    CheckTextOutline,
    CheckOcrFallback,
    Dropdown(DropdownId),
    DropdownOption(DropdownId, usize),
    Input(InputId),
    BrowseFolder(PathField),
    BrowseFile(PathField),
    ClearPath(PathField),
    BrowseDataDir,
    ResetDataDir,
    ToggleAiKeyVisibility,
    ToggleTranslateKeyVisibility,
    RecordHotkey(HotkeyTarget),
    ResetHotkey(HotkeyTarget),
    AddCaptureHotkey,
    RemoveCaptureHotkey(usize),
    ResetPalette,
    ResetAnnotationPrefs,
    ExportConfig,
    ImportConfig,
    ExportLog,
    OpenRepository,
    OpenIssue,
    AutoDetectLocalOcr,
    TestAiOcr,
    SaveAiProfile,
    DeleteAiProfile,
    TestTranslate,
    CheckUpdate,
    ScrollbarTrack,
    ScrollbarThumb,
}
#[derive(Clone, Copy)]
pub(super) struct HitItem {
    pub id: ControlId,
    pub rect: PhysicalRect,
}

/// 悬停说明气泡：问号说明、纯图标按钮与禁用控件的悬浮提示。
#[derive(Clone)]
pub(super) struct TipItem {
    /// 触发提示的控件（问号用 `ControlId::Hint`，禁用控件用 `ControlId::Tip`）。
    pub id: ControlId,
    /// 图标或问号在窗口内的矩形，气泡优先显示在其上方。
    pub anchor: PhysicalRect,
    pub text: std::borrow::Cow<'static, str>,
}
thread_local! {
    static SETTINGS_WIN: RefCell<Option<SettingsState>> = const { RefCell::new(None) };
    static CONTROLLER_HWND: RefCell<HWND> = const { RefCell::new(HWND(std::ptr::null_mut())) };
}

/// 绑定主控制器窗口句柄，用于更新状态变更后同步刷新托盘提示。
pub fn set_controller_hwnd(hwnd: HWND) {
    CONTROLLER_HWND.with(|slot| *slot.borrow_mut() = hwnd);
}

fn notify_controller_update_state() {
    let target = CONTROLLER_HWND.with(|slot| *slot.borrow());
    if !target.0.is_null() {
        unsafe {
            let _ = PostMessageW(target, WM_UPDATE_STATE_CHANGED, WPARAM(0), LPARAM(0));
        }
    }
}

/// 后台静默发现新版本后，若设置窗口已打开，立刻同步红点与“关于”页提示。
pub fn refresh_update_badge() {
    let cached = cached_available_update();
    let hwnd_opt = SETTINGS_WIN.with(|slot| {
        // 设置窗口过程持有可变借用时（例如保存配置触发的嵌套消息）直接跳过本次同步，
        // 不能在这里再 borrow_mut，否则 RefCell 会在窗口过程里 panic 并终止进程。
        let mut guard = slot.try_borrow_mut().ok()?;
        let st = guard.as_mut()?;
        if !st.update_checking && !st.update_installing {
            if st.config.auto_check_update {
                if let Some(info) = cached {
                    st.update_available = Some((info.latest.clone(), info.source));
                    if st.update_status.is_none() {
                        st.update_status = Some((
                            true,
                            format!(
                                "发现新版本 {}（{}），点击右侧按钮一键更新",
                                info.latest,
                                info.source.label()
                            ),
                            Some(info.url),
                        ));
                    }
                } else {
                    st.update_available = None;
                }
            } else {
                st.update_available = None;
            }
        }
        Some(st.hwnd)
    });
    if let Some(hwnd) = hwnd_opt {
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

/// 当用户在托盘菜单中忽略或关闭更新提醒时，若设置窗口已打开则同步刷新配置与红点。
pub fn sync_external_update_prefs(auto_check_update: bool, ignored_version: &str) {
    let hwnd_opt = SETTINGS_WIN.with(|slot| {
        let mut guard = slot.try_borrow_mut().ok()?;
        let st = guard.as_mut()?;
        st.config.auto_check_update = auto_check_update;
        st.config.ignored_update_version = ignored_version.to_string();
        st.config.skipped_version = ignored_version.to_string();
        if !auto_check_update {
            st.config.update_check_interval = "manual".into();
        }
        if !st.update_checking && !st.update_installing {
            st.update_available = None;
            st.update_status = None;
        }
        Some(st.hwnd)
    });
    if let Some(hwnd) = hwnd_opt {
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

/// 由主线程同步后台检查元数据，避免设置页的旧副本覆盖新时间戳。
pub fn sync_update_metadata(config: &AppConfig) {
    SETTINGS_WIN.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return;
        };
        if let Some(st) = guard.as_mut() {
            if st.config.update_source == config.update_source {
                st.config.copy_update_metadata(config);
            }
        }
    });
}

pub fn update_is_busy() -> bool {
    SETTINGS_WIN.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|guard| {
                guard
                    .as_ref()
                    .map(|st| st.update_checking || st.update_installing)
            })
            .unwrap_or(false)
    })
}

/// 当前设置中心窗口是否处于打开状态。
///
/// 用 `try_borrow`：设置窗口过程正持有可变借用时窗口必然存在，直接视为打开，
/// 避免主窗口定时器等嵌套消息触发 `RefCell already mutably borrowed`。
pub fn is_open() -> bool {
    SETTINGS_WIN.with(|slot| {
        slot.try_borrow()
            .map(|guard| guard.is_some())
            .unwrap_or(true)
    })
}

/// 当前设置中心是否正在录制全局快捷键。
pub fn is_recording_hotkey() -> bool {
    SETTINGS_WIN.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|guard| guard.as_ref().map(|st| st.recording_hotkey.is_some()))
            .unwrap_or(false)
    })
}

/// 打开或前置统一主题自绘的现代化设置中心窗口。
pub fn open_settings_window(
    current: &AppConfig,
    active_hotkeys: ActiveHotkeys,
    on_saved: impl Fn(AppConfig) -> (ActiveHotkeys, Option<String>) + 'static,
) -> Result<(), PlatformError> {
    open_settings_window_inner(current, active_hotkeys, None, false, on_saved)
}

/// 打开设置中心并直接定位至“关于”页；`auto_start_update = true` 时立即开始一键下载更新。
pub fn open_settings_about(
    current: &AppConfig,
    active_hotkeys: ActiveHotkeys,
    auto_start_update: bool,
    on_saved: impl Fn(AppConfig) -> (ActiveHotkeys, Option<String>) + 'static,
) -> Result<(), PlatformError> {
    open_settings_window_inner(
        current,
        active_hotkeys,
        Some(SettingsTab::About),
        auto_start_update,
        on_saved,
    )
}

fn open_settings_window_inner(
    current: &AppConfig,
    active_hotkeys: ActiveHotkeys,
    initial_tab: Option<SettingsTab>,
    auto_start_update: bool,
    on_saved: impl Fn(AppConfig) -> (ActiveHotkeys, Option<String>) + 'static,
) -> Result<(), PlatformError> {
    let existing = SETTINGS_WIN.with(|s| s.borrow().as_ref().map(|st| st.hwnd));
    if let Some(hwnd) = existing {
        SETTINGS_WIN.with(|s| {
            if let Some(st) = s.borrow_mut().as_mut() {
                st.config = current.clone();
                st.dark = crate::ui_theme::resolve_dark(crate::ui_theme::ThemeMode::from_key(
                    &current.ui_theme,
                ));
                st.active_hotkeys = active_hotkeys;
                st.recording_hotkey = None;
                st.confirm_reset = false;
                if let Some(tab) = initial_tab {
                    st.tab = tab;
                    st.scroll_y = 0;
                    st.open_dropdown = None;
                }
                sync_cached_update_into_state(st);
                if auto_start_update {
                    start_check_or_install_update(hwnd, st);
                }
            }
        });
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(hwnd, None, false);
        }
        return Ok(());
    }

    let hinst = unsafe { GetModuleHandleW(None)? };
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(settings_wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: SETTINGS_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let sx = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sy = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let scale = window_scale_factor(HWND::default());
    let win_w = ((900.0 * scale).round() as i32).min(sx - 64).max(720);
    let win_h = ((650.0 * scale).round() as i32).min(sy - 80).max(520);
    let x = ((sx - win_w) / 2).max(16);
    let y = ((sy - win_h) / 2).max(16);

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            SETTINGS_CLASS,
            w!("PureShot 配置"),
            // 去掉 WS_CAPTION 以彻底隐藏系统标题栏，保留 thick frame 以支持边框缩放与 Aero Snap。
            windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                (WS_OVERLAPPEDWINDOW.0 & !WS_CAPTION.0) | WS_CLIPCHILDREN.0 | WS_VISIBLE.0,
            ),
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
    apply_settings_window_frame(hwnd, win_w, win_h);

    // 注意：这里不能在运行时再用 SetWindowLongPtrW 剥离 WS_CAPTION。
    // CreateWindowExW 会为 WS_OVERLAPPEDWINDOW 风格自动补上 WS_CAPTION；保持该位存在、
    // 由 WM_NCCALCSIZE 把客户区扩到整个窗口即可隐藏系统标题栏。运行时剥离 caption 会让
    // DWM 转入「有框」状态，之后即使把 DWMWA_BORDER_COLOR 设为 DWMWA_COLOR_NONE 也会
    // 残留 1px 灰边（已用独立探针窗口验证）。边框只由 apply_settings_window_frame 去掉。
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        info!("settings window created style=0x{style:08X}");
    }

    let scale = window_scale_factor(hwnd);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let cw = (rc.right - rc.left).max(1);
    let ch = (rc.bottom - rc.top).max(1);

    let inline_edit_font = unsafe {
        CreateFontW(
            -(14.5 * scale).round() as i32,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Microsoft YaHei UI"),
        )
    };
    let inline_edit = unsafe {
        let edit_style =
            WS_CHILD | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let ed = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            w!(""),
            edit_style,
            0,
            0,
            100,
            24,
            hwnd,
            None,
            hinst,
            None,
        )?;
        SendMessageW(
            ed,
            WM_SETFONT,
            WPARAM(inline_edit_font.0 as usize),
            LPARAM(1),
        );
        let orig_proc = SetWindowLongPtrW(ed, GWLP_WNDPROC, inline_edit_proc as *const () as isize);
        SetWindowLongPtrW(ed, GWLP_USERDATA, orig_proc);
        ed
    };

    SETTINGS_WIN.with(|slot| {
        *slot.borrow_mut() = Some(SettingsState {
            hwnd,
            inline_edit,
            inline_edit_font,
            syncing_edit: false,
            scale,
            width: cw,
            height: ch,
            fonts: FontSet::new(scale),
            bgra: vec![0u8; (cw as usize) * (ch as usize) * 4],
            config: current.clone(),
            active_hotkeys,
            recording_hotkey: None,
            tab: initial_tab.unwrap_or(SettingsTab::System),
            dark: crate::ui_theme::resolve_dark(crate::ui_theme::ThemeMode::from_key(
                &current.ui_theme,
            )),
            sidebar_collapsed: current.settings_sidebar_collapsed,
            maximized: false,
            scroll_y: 0,
            max_scroll: 0,
            scrollbar_track: None,
            scrollbar_thumb: None,
            dragging_scrollbar: None,
            hovered: None,
            open_dropdown: None,
            focused_input: None,
            tracking: false,
            confirm_reset: false,
            show_ai_api_key: false,
            show_translate_api_key: false,
            ai_testing: false,
            ai_test_status: None,
            ai_profile_name_input: String::new(),
            translate_testing: false,
            translate_test_status: None,
            update_checking: false,
            update_status: None,
            update_available: None,
            update_installing: false,
            download_progress: None,
            update_events: None,
            hits: Vec::with_capacity(36),
            tips: Vec::new(),
            on_saved: Box::new(on_saved),
        });
        if let Some(st) = slot.borrow_mut().as_mut() {
            sync_cached_update_into_state(st);
            if auto_start_update {
                start_check_or_install_update(hwnd, st);
            }
        }
    });

    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
    Ok(())
}
/// 设置窗口顶部栏三个窗口按钮触发的窗口级动作（在命中测试闭包外执行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsWindowAction {
    Minimize,
    ToggleMaximize,
    Close,
}

/// 窗口是否最大化：直接看窗口样式，`WM_NCCALCSIZE` 期间 `IsZoomed` 尚未更新。
fn window_is_maximized(hwnd: HWND) -> bool {
    unsafe { (GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_MAXIMIZE.0) != 0 }
}

/// 窗口所在显示器的工作区（屏幕坐标）。
fn monitor_work_area(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.0.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(info.rcWork)
    }
}

/// 无边框设置窗口的 Win11 圆角与边框：四角使用系统圆角，并去掉 DWM 默认的灰色描边。
///
/// 旧系统不支持 DWM 圆角时回退到窗口区域裁剪，并在每次 `WM_SIZE` 时按新尺寸重建区域。
fn apply_settings_window_frame(hwnd: HWND, width: i32, height: i32) {
    let scale = SETTINGS_WIN
        .with(|slot| {
            slot.try_borrow()
                .ok()
                .and_then(|guard| guard.as_ref().map(|st| st.scale))
        })
        .unwrap_or(1.0);
    let radius = (10.0 * scale).round() as i32;
    unsafe {
        let pref = DWMWCP_ROUND;
        let dwm_ok = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok();
        if dwm_ok {
            let border = DWMWA_COLOR_NONE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border as *const _ as *const _,
                std::mem::size_of::<u32>() as u32,
            );
        } else if width > 0 && height > 0 {
            let rgn = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius * 2, radius * 2);
            if !rgn.is_invalid() {
                let _ = SetWindowRgn(hwnd, rgn, true);
            }
        }
    }
}

fn toggle_window_maximize(hwnd: HWND) {
    let cmd = if unsafe { IsZoomed(hwnd).as_bool() } {
        SC_RESTORE
    } else {
        SC_MAXIMIZE
    };
    unsafe {
        let _ = PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0));
    }
}

/// 导出配置的内容：清空 API Key 等敏感值，只保留可备份、可分享的设置。
fn export_config_toml(config: &AppConfig) -> String {
    config.to_toml_string_redacted()
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // 去掉系统标题栏：无边框窗口的客户区就是整个窗口矩形。
        // wParam≠0 时 lParam 是 NCCALCSIZE_PARAMS*，rgrc[0] 已经是本次提议的
        // 新窗口矩形，无需修改；只有最大化时把客户区对齐显示器工作区，避免任务栏遮挡。
        // wParam=0 时 lParam 是 RECT*，同样写入窗口矩形。
        // 两个分支都必须处理：只处理其中一个会让 DefWindowProc 在某些路径把标题栏算回来。
        WM_NCCALCSIZE => {
            if wparam.0 != 0 {
                if window_is_maximized(hwnd) {
                    let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                    if let Some(work) = monitor_work_area(hwnd) {
                        params.rgrc[0] = work;
                    }
                }
            } else {
                let rect = &mut *(lparam.0 as *mut RECT);
                let mut wr = RECT::default();
                if GetWindowRect(hwnd, &mut wr).is_ok() {
                    *rect = wr;
                }
            }
            LRESULT(0)
        }
        // 无边框窗口自己处理四条边与四角的缩放热区；顶部栏空白返回 HTCAPTION，
        // 拖动、双击最大化与 Aero Snap 全部交给系统，行为与原生窗口一致。
        WM_NCHITTEST => {
            if !window_is_maximized(hwnd) {
                let scale = SETTINGS_WIN
                    .with(|slot| slot.borrow().as_ref().map(|st| st.scale))
                    .unwrap_or(1.0);
                let border = (6.0 * scale).round() as i32;
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut rc = RECT::default();
                if GetWindowRect(hwnd, &mut rc).is_ok() {
                    let on_left = x < rc.left + border;
                    let on_right = x >= rc.right - border;
                    let on_top = y < rc.top + border;
                    let on_bottom = y >= rc.bottom - border;
                    let hit = match (on_top, on_bottom, on_left, on_right) {
                        (true, _, true, _) => Some(HTTOPLEFT),
                        (true, _, _, true) => Some(HTTOPRIGHT),
                        (_, true, true, _) => Some(HTBOTTOMLEFT),
                        (_, true, _, true) => Some(HTBOTTOMRIGHT),
                        (true, _, _, _) => Some(HTTOP),
                        (_, true, _, _) => Some(HTBOTTOM),
                        (_, _, true, _) => Some(HTLEFT),
                        (_, _, _, true) => Some(HTRIGHT),
                        _ => None,
                    };
                    if let Some(hit) = hit {
                        return LRESULT(hit as isize);
                    }
                }
            }
            // 顶部栏（含侧边栏头部）空白区域作为系统标题栏处理。
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let on_caption = SETTINGS_WIN.with(|slot| {
                slot.borrow().as_ref().is_some_and(|st| {
                    let header_h = render::header_height(st.scale);
                    pt.y >= 0
                        && pt.y < header_h
                        && st
                            .hits
                            .iter()
                            .all(|h| !h.rect.contains(PhysicalPoint::new(pt.x, pt.y)))
                })
            });
            if on_caption {
                return LRESULT(HTCAPTION as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            SetBkColor(hdc, COLORREF(0x00FF_FFFF));
            SetTextColor(hdc, COLORREF(0x0029_231F));
            LRESULT(GetStockObject(WHITE_BRUSH).0 as isize)
        }
        WM_COMMAND => {
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            let ctrl = HWND(lparam.0 as *mut _);
            let mut hide_edit: Option<HWND> = None;
            SETTINGS_WIN.with(|slot| {
                let Ok(mut guard) = slot.try_borrow_mut() else {
                    return;
                };
                if let Some(st) = guard.as_mut() {
                    if ctrl == st.inline_edit {
                        if code == EN_CHANGE && !st.syncing_edit {
                            if let Some(inp) = st.focused_input {
                                apply_edit_text(st, inp);
                                let _ = InvalidateRect(hwnd, None, false);
                            }
                        } else if code == EN_KILLFOCUS && !st.syncing_edit {
                            if let Some(inp) = st.focused_input.take() {
                                apply_edit_text(st, inp);
                                hide_edit = Some(st.inline_edit);
                                let _ = InvalidateRect(hwnd, None, false);
                            }
                        }
                    }
                }
            });
            if let Some(ed) = hide_edit {
                let _ = ShowWindow(ed, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            let s = SETTINGS_WIN
                .with(|slot| slot.borrow().as_ref().map(|st| st.scale))
                .unwrap_or(1.0);
            mmi.ptMinTrackSize.x = (740.0 * s).round() as i32;
            mmi.ptMinTrackSize.y = (520.0 * s).round() as i32;
            LRESULT(0)
        }
        WM_SIZE => {
            let nw = (lparam.0 & 0xFFFF) as i16 as i32;
            let nh = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            apply_settings_window_frame(hwnd, nw, nh);
            let mut hide_edit: Option<HWND> = None;
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if nw > 0 && nh > 0 {
                        st.width = nw;
                        st.height = nh;
                        st.maximized = IsZoomed(hwnd).as_bool();
                        st.open_dropdown = None;
                        if let Some(inp) = st.focused_input.take() {
                            apply_edit_text(st, inp);
                            hide_edit = Some(st.inline_edit);
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            if let Some(ed) = hide_edit {
                let _ = ShowWindow(ed, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    render_settings(st, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if !st.tracking {
                        track_mouse_leave(hwnd);
                        st.tracking = true;
                    }
                    if let Some((grab_y, start_scroll)) = st.dragging_scrollbar {
                        if let (Some(track), Some(thumb)) = (st.scrollbar_track, st.scrollbar_thumb)
                        {
                            let travel = (track.height as i32 - thumb.height as i32).max(1);
                            let delta_scroll = ((pt.y - grab_y) as f32 / travel as f32
                                * st.max_scroll as f32)
                                .round() as i32;
                            let next = (start_scroll + delta_scroll).clamp(0, st.max_scroll);
                            if next != st.scroll_y {
                                st.scroll_y = next;
                                let _ = InvalidateRect(hwnd, None, false);
                            }
                        }
                        return;
                    }
                    let next = hit_control(&st.hits, pt);
                    if next != st.hovered {
                        st.hovered = next;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut released = false;
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if st.dragging_scrollbar.take().is_some() {
                        released = true;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            if released {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let timer_id = wparam.0;
            if timer_id == TIMER_UPDATE {
                return poll_update_events(hwnd);
            }
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if timer_id == TIMER_RESET_CONFIRM {
                        let _ = KillTimer(hwnd, TIMER_RESET_CONFIRM);
                        if st.confirm_reset {
                            st.confirm_reset = false;
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    st.tracking = false;
                    if st.hovered.take().is_some() {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        // 「跟随系统」时，Windows 应用主题切换后立即重算深浅并重绘。
        WM_SETTINGCHANGE => {
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if st.config.ui_theme == "system" {
                        let dark =
                            crate::ui_theme::resolve_dark(crate::ui_theme::ThemeMode::System);
                        if st.dark != dark {
                            st.dark = dark;
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_AI_TEST_DONE => {
            if lparam.0 != 0 {
                let res = Box::from_raw(lparam.0 as *mut Result<String, String>);
                SETTINGS_WIN.with(|slot| {
                    if let Some(st) = slot.borrow_mut().as_mut() {
                        st.ai_testing = false;
                        st.ai_test_status = Some(match *res {
                            Ok(reply) => {
                                let preview: String = reply.chars().take(24).collect();
                                (true, format!("✓ 连接成功（模型响应：{preview}）"))
                            }
                            Err(err) => (false, format!("✗ {err}")),
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                });
            }
            LRESULT(0)
        }
        WM_TRANSLATE_TEST_DONE => {
            if lparam.0 != 0 {
                let res = Box::from_raw(lparam.0 as *mut Result<String, String>);
                SETTINGS_WIN.with(|slot| {
                    if let Some(st) = slot.borrow_mut().as_mut() {
                        st.translate_testing = false;
                        st.translate_test_status = Some(match *res {
                            Ok(reply) => {
                                let preview: String = reply.chars().take(24).collect();
                                (true, format!("✓ 连接成功（模型响应：{preview}）"))
                            }
                            Err(err) => (false, format!("✗ {err}")),
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                });
            }
            LRESULT(0)
        }
        WM_CLOSE
            if SETTINGS_WIN.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|st| st.update_installing)
            }) =>
        {
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_test = (lparam.0 & 0xFFFF) as u32;
            if wparam.0 == hwnd.0 as usize && hit_test == HTCLIENT {
                let kind = SETTINGS_WIN.with(|slot| {
                    slot.borrow().as_ref().map(|st| match st.hovered {
                        Some(ControlId::Input(_)) => CursorKind::IBeam,
                        Some(ControlId::Tip(_)) => CursorKind::Arrow,
                        Some(_) => CursorKind::Hand,
                        None => CursorKind::Arrow,
                    })
                });
                if let Some(k) = kind {
                    if apply_cursor(k) {
                        return LRESULT(1);
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let mut hide_edit: Option<HWND> = None;
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if st.open_dropdown.is_some() {
                        st.open_dropdown = None;
                    }
                    // 滚动后问号说明的锚点已经移动，清空悬停状态避免气泡错位。
                    st.hovered = None;
                    let step = (44.0 * st.scale).round() as i32;
                    let next = (st.scroll_y - delta.signum() * step).clamp(0, st.max_scroll);
                    if next != st.scroll_y {
                        if let Some(inp) = st.focused_input.take() {
                            apply_edit_text(st, inp);
                            hide_edit = Some(st.inline_edit);
                        }
                        st.scroll_y = next;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            if let Some(ed) = hide_edit {
                let _ = ShowWindow(ed, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let pt = mouse_point(lparam);
            let mut open_edit: Option<(HWND, String, PhysicalRect, f32, bool)> = None;
            let mut hide_edit: Option<HWND> = None;
            let mut modal_action: Option<ModalDialogAction> = None;
            let mut window_action: Option<SettingsWindowAction> = None;
            let mut start_sb_capture = false;
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    let hit = st.hits.iter().rev().find(|h| h.rect.contains(pt)).copied();
                    if let Some(prev_inp) = st.focused_input.take() {
                        apply_edit_text(st, prev_inp);
                        hide_edit = Some(st.inline_edit);
                    }
                    if !matches!(
                        hit.map(|h| h.id),
                        Some(ControlId::RecordHotkey(_) | ControlId::AddCaptureHotkey)
                    ) {
                        st.recording_hotkey = None;
                    }
                    if !matches!(hit.map(|h| h.id), Some(ControlId::ResetDefaults)) {
                        clear_reset_confirm(st);
                    }

                    match hit.map(|h| (h.id, h.rect)) {
                        Some((ControlId::SidebarToggle, _)) => {
                            st.open_dropdown = None;
                            st.sidebar_collapsed = !st.sidebar_collapsed;
                            st.config.settings_sidebar_collapsed = st.sidebar_collapsed;
                            persist_config(st, "侧边栏布局已保存", false);
                        }
                        Some((ControlId::ThemeSegment(idx), _)) => {
                            st.open_dropdown = None;
                            let mode = crate::ui_theme::ThemeMode::ALL
                                .get(idx as usize)
                                .copied()
                                .unwrap_or(crate::ui_theme::ThemeMode::System);
                            if st.config.ui_theme != mode.key() {
                                st.config.ui_theme = mode.key().to_string();
                                st.dark = crate::ui_theme::resolve_dark(mode);
                                persist_config(st, "外观设置已保存", false);
                            }
                        }
                        Some((ControlId::Hint(_) | ControlId::Tip(_), _)) => {
                            st.open_dropdown = None;
                        }
                        Some((ControlId::WindowMinimize, _)) => {
                            st.open_dropdown = None;
                            window_action = Some(SettingsWindowAction::Minimize);
                        }
                        Some((ControlId::WindowMaximize, _)) => {
                            st.open_dropdown = None;
                            window_action = Some(SettingsWindowAction::ToggleMaximize);
                        }
                        Some((ControlId::WindowClose, _)) => {
                            st.open_dropdown = None;
                            window_action = Some(SettingsWindowAction::Close);
                        }
                        Some((ControlId::ScrollbarThumb, _)) => {
                            st.open_dropdown = None;
                            st.hovered = None;
                            st.dragging_scrollbar = Some((pt.y, st.scroll_y));
                            start_sb_capture = true;
                        }
                        Some((ControlId::ScrollbarTrack, _)) => {
                            st.open_dropdown = None;
                            st.hovered = None;
                            if let (Some(track), Some(thumb)) =
                                (st.scrollbar_track, st.scrollbar_thumb)
                            {
                                let travel = (track.height as i32 - thumb.height as i32).max(1);
                                let rel =
                                    (pt.y - track.y - thumb.height as i32 / 2).clamp(0, travel);
                                st.scroll_y = ((rel as f32 / travel as f32) * st.max_scroll as f32)
                                    .round() as i32;
                                st.dragging_scrollbar = Some((pt.y, st.scroll_y));
                                start_sb_capture = true;
                            }
                        }
                        Some((ControlId::DropdownOption(dd_id, idx), _)) => {
                            st.open_dropdown = None;
                            apply_dropdown_choice(st, dd_id, idx);
                        }
                        Some((ControlId::Dropdown(dd_id), rect)) => {
                            if st.open_dropdown.is_some_and(|(cur, _)| cur == dd_id) {
                                st.open_dropdown = None;
                            } else {
                                st.open_dropdown = Some((dd_id, rect));
                            }
                        }
                        Some((ControlId::Tab(tab), _)) => {
                            st.open_dropdown = None;
                            if st.tab != tab {
                                st.tab = tab;
                                st.scroll_y = 0;
                            }
                        }
                        Some((ControlId::CheckAutoStart, _)) => {
                            st.open_dropdown = None;
                            st.config.auto_start = !st.config.auto_start;
                            persist_config(st, "设置已自动保存", true);
                        }
                        Some((ControlId::CheckStartupNotification, _)) => {
                            st.open_dropdown = None;
                            st.config.notify_on_startup = !st.config.notify_on_startup;
                            persist_config(st, "设置已自动保存", false);
                        }
                        Some((ControlId::CheckAutoSave, _)) => {
                            st.open_dropdown = None;
                            st.config.auto_save = !st.config.auto_save;
                            persist_config(st, "设置已自动保存", false);
                        }
                        Some((ControlId::CheckHistoryEnabled, _)) => {
                            st.open_dropdown = None;
                            st.config.history_enabled = !st.config.history_enabled;
                            persist_config(st, "历史保存设置已保存", false);
                        }
                        Some((ControlId::CheckShowGuide, _)) => {
                            st.open_dropdown = None;
                            st.config.show_shortcut_guide = !st.config.show_shortcut_guide;
                            persist_config(st, "设置已自动保存", false);
                        }
                        Some((ControlId::CheckPinTopmost, _)) => {
                            st.open_dropdown = None;
                            st.config.pin_default_topmost = !st.config.pin_default_topmost;
                            persist_config(st, "贴图默认置顶设置已保存", false);
                        }
                        Some((
                            id @ (ControlId::CheckCaptureCursor
                            | ControlId::CheckSilentExecution
                            | ControlId::CheckPinPersist
                            | ControlId::CheckPinPersistClosed
                            | ControlId::CheckPinAutoFit
                            | ControlId::CheckPinCopyClose
                            | ControlId::CheckConfirmExit
                            | ControlId::CheckSmartPixelSnap
                            | ControlId::CheckPinHideToTop),
                            _,
                        )) => {
                            st.open_dropdown = None;
                            if let Some(notice) = toggle_flag(&mut st.config, id) {
                                persist_config(st, notice, false);
                            }
                        }
                        Some((ControlId::CheckTextOutline, _)) => {
                            st.open_dropdown = None;
                            st.config.annotation.text_outline = !st.config.annotation.text_outline;
                            persist_config(st, "文本描边默认设置已保存", false);
                        }
                        Some((ControlId::CheckOcrFallback, _)) => {
                            st.open_dropdown = None;
                            st.config.ocr_fallback_windows = !st.config.ocr_fallback_windows;
                            persist_config(st, "设置已自动保存", false);
                        }
                        Some((ControlId::ToggleAiKeyVisibility, _)) => {
                            st.open_dropdown = None;
                            st.show_ai_api_key = !st.show_ai_api_key;
                        }
                        Some((ControlId::ToggleTranslateKeyVisibility, _)) => {
                            st.open_dropdown = None;
                            st.show_translate_api_key = !st.show_translate_api_key;
                        }
                        Some((ControlId::ResetPalette, _)) => {
                            st.open_dropdown = None;
                            if st.config.annotation.palette != COLOR_PALETTE {
                                st.config.annotation.palette = COLOR_PALETTE;
                                persist_config(st, "已恢复默认 6 格色板", false);
                            }
                        }
                        Some((ControlId::ResetAnnotationPrefs, _)) => {
                            st.open_dropdown = None;
                            if st.config.annotation != AnnotationPrefs::default() {
                                st.config.annotation = AnnotationPrefs::default();
                                persist_config(st, "已重置标注偏好", false);
                            }
                        }
                        Some((ControlId::BrowseFolder(field), _)) => {
                            st.open_dropdown = None;
                            let cur = path_field_mut(&mut st.config, field).trim().to_string();
                            let initial = (!cur.is_empty()).then(|| PathBuf::from(cur));
                            let title = match field {
                                PathField::SaveDir => "选择截图默认保存目录",
                                PathField::RecordSaveDir => "选择录屏保存目录",
                                PathField::LocalOcrDir => "选择本地 OCR 运行库目录",
                                PathField::PpOcrModels => "选择 PP-OCR 模型文件目录",
                                _ => "选择文件夹",
                            };
                            modal_action = Some(ModalDialogAction::BrowseFolder {
                                field,
                                title,
                                initial,
                            });
                        }
                        Some((ControlId::BrowseFile(field), _)) => {
                            st.open_dropdown = None;
                            let cur = path_field_mut(&mut st.config, field).trim().to_string();
                            let initial = (!cur.is_empty()).then(|| PathBuf::from(cur));
                            let (title, filter) = match field {
                                PathField::LocalOcrBridge => (
                                    "选择本地 OCR 桥接程序",
                                    "可执行文件 (*.exe)\0*.exe\0所有文件 (*.*)\0*.*\0\0",
                                ),
                                PathField::LocalOcrExe => (
                                    "选择本地 OCR 组件",
                                    "OCR 组件 (*.exe;*.bin)\0*.exe;*.bin\0所有文件 (*.*)\0*.*\0\0",
                                ),
                                _ => (
                                    "选择 PP-OCR 推理子进程",
                                    "可执行文件 (*.exe)\0*.exe\0所有文件 (*.*)\0*.*\0\0",
                                ),
                            };
                            modal_action = Some(ModalDialogAction::BrowseFile {
                                field,
                                title,
                                filter,
                                initial,
                            });
                        }
                        Some((ControlId::ClearPath(field), _)) => {
                            st.open_dropdown = None;
                            let slot = path_field_mut(&mut st.config, field);
                            if !slot.is_empty() {
                                slot.clear();
                                persist_config(st, "路径已清除", false);
                            }
                        }
                        Some((ControlId::ExportConfig, _)) => {
                            st.open_dropdown = None;
                            modal_action = Some(ModalDialogAction::ExportConfig {
                                toml: export_config_toml(&st.config),
                            });
                        }
                        Some((ControlId::ImportConfig, _)) => {
                            st.open_dropdown = None;
                            modal_action = Some(ModalDialogAction::ImportConfig);
                        }
                        Some((ControlId::ExportLog, _)) => {
                            st.open_dropdown = None;
                            modal_action = Some(ModalDialogAction::ExportLog {
                                config: Box::new(st.config.clone()),
                            });
                        }
                        Some((ControlId::SaveAiProfile, _)) => {
                            st.open_dropdown = None;
                            let typed = st.ai_profile_name_input.trim().to_string();
                            let name = if typed.is_empty() {
                                st.config.default_ai_profile_name()
                            } else {
                                typed
                            };
                            match st.config.save_ai_profile(&name) {
                                Ok(saved) => {
                                    st.ai_profile_name_input.clear();
                                    persist_config(st, &format!("已保存 AI 档案「{saved}」"), false);
                                }
                                Err(err) => {
                                    set_notice(st, ToastTone::Error, err, true);
                                }
                            }
                        }
                        Some((ControlId::DeleteAiProfile, _)) => {
                            st.open_dropdown = None;
                            let active = st.config.ai_active_profile.trim().to_string();
                            if active.is_empty() {
                                set_notice(
                                    st,
                                    ToastTone::Error,
                                    "当前没有激活的 AI 档案；请先在「AI 档案」下拉中选择要删除的档案",
                                    true,
                                );
                            } else if st.config.delete_ai_profile(&active) {
                                st.ai_test_status = None;
                                persist_config(
                                    st,
                                    &format!("已删除 AI 档案「{active}」，当前配置保持不变"),
                                    false,
                                );
                            } else {
                                set_notice(
                                    st,
                                    ToastTone::Error,
                                    format!("未找到 AI 档案「{active}」"),
                                    true,
                                );
                            }
                        }
                        Some((ControlId::Input(inp), rect)) => {
                            st.open_dropdown = None;
                            st.focused_input = Some(inp);
                            st.syncing_edit = true;
                            hide_edit = None;
                            let val = match inp {
                                InputId::HistoryMaxAgeDays => {
                                    st.config.history_max_age_days.to_string()
                                }
                                InputId::HistoryMaxDiskMb => {
                                    st.config.history_max_disk_mb.to_string()
                                }
                                InputId::SaveJpegQuality => st.config.save_jpeg_quality.to_string(),
                                InputId::PinPersistLimit => st.config.pin_persist_limit.to_string(),
                                InputId::AiProfileName => st.ai_profile_name_input.clone(),
                                _ => input_field_mut(&mut st.config, inp).clone(),
                            };
                            let mask = (inp == InputId::AiOcrApiKey && !st.show_ai_api_key)
                                || (inp == InputId::TranslateApiKey && !st.show_translate_api_key);
                            open_edit = Some((st.inline_edit, val, rect, st.scale, mask));
                        }
                        Some((ControlId::RecordHotkey(target), _)) => {
                            st.open_dropdown = None;
                            if st.recording_hotkey == Some(target) {
                                st.recording_hotkey = None;
                            } else {
                                st.recording_hotkey = Some(target);
                                set_notice(
                                    st,
                                    ToastTone::Success,
                                    "请按下新的全局快捷键（Esc 取消）",
                                    false,
                                );
                            }
                        }
                        Some((ControlId::AddCaptureHotkey, _)) => {
                            st.open_dropdown = None;
                            if st.recording_hotkey == Some(HotkeyTarget::NewCaptureExtra) {
                                st.recording_hotkey = None;
                            } else if st.config.hotkey_capture_extra.len()
                                < MAX_EXTRA_CAPTURE_HOTKEYS
                            {
                                st.recording_hotkey = Some(HotkeyTarget::NewCaptureExtra);
                                set_notice(
                                    st,
                                    ToastTone::Success,
                                    "请按下要添加的全局截图快捷键（Esc 取消）",
                                    false,
                                );
                            }
                        }
                        Some((ControlId::RemoveCaptureHotkey(idx), _)) => {
                            st.open_dropdown = None;
                            st.recording_hotkey = None;
                            if idx < st.config.hotkey_capture_extra.len() {
                                st.config.hotkey_capture_extra.remove(idx);
                                persist_config(st, "已移除附加截图快捷键", false);
                            }
                        }
                        Some((ControlId::ResetHotkey(target), _)) => {
                            st.open_dropdown = None;
                            st.recording_hotkey = None;
                            match target {
                                HotkeyTarget::Capture => {
                                    if !st.config.hotkey_capture.is_empty() {
                                        st.config.hotkey_capture.clear();
                                        persist_config(st, "已恢复默认快捷键", false);
                                    }
                                }
                                HotkeyTarget::DelayedCapture => {
                                    if !st.config.hotkey_delayed_capture.is_empty() {
                                        st.config.hotkey_delayed_capture.clear();
                                        persist_config(st, "已清除延迟截图快捷键", false);
                                    }
                                }
                                HotkeyTarget::QuickCopy => {
                                    if !st.config.hotkey_quick_copy.is_empty() {
                                        st.config.hotkey_quick_copy.clear();
                                        persist_config(st, "已恢复默认快捷键", false);
                                    }
                                }
                                HotkeyTarget::Pin => {
                                    if !st.config.hotkey_pin.is_empty() {
                                        st.config.hotkey_pin.clear();
                                        persist_config(st, "已恢复默认快捷键", false);
                                    }
                                }
                                HotkeyTarget::TogglePins => {
                                    if !st.config.hotkey_toggle_pins.is_empty() {
                                        st.config.hotkey_toggle_pins.clear();
                                        persist_config(st, "已恢复默认快捷键", false);
                                    }
                                }
                                HotkeyTarget::Translate => {
                                    if !st.config.hotkey_translate.is_empty() {
                                        st.config.hotkey_translate.clear();
                                        persist_config(st, "已恢复默认快捷键", false);
                                    }
                                }
                                HotkeyTarget::Record => {
                                    if !st.config.hotkey_record.is_empty() {
                                        st.config.hotkey_record.clear();
                                        persist_config(st, "已恢复默认快捷键", false);
                                    }
                                }
                                HotkeyTarget::CaptureExtra(idx) => {
                                    if idx < st.config.hotkey_capture_extra.len() {
                                        st.config.hotkey_capture_extra.remove(idx);
                                        persist_config(st, "已移除附加截图快捷键", false);
                                    }
                                }
                                HotkeyTarget::CaptureWindow => {
                                    if !st.config.hotkey_capture_window.is_empty() {
                                        st.config.hotkey_capture_window.clear();
                                        persist_config(st, "已清除窗口截图快捷键", false);
                                    }
                                }
                                HotkeyTarget::CaptureMonitor => {
                                    if !st.config.hotkey_capture_monitor.is_empty() {
                                        st.config.hotkey_capture_monitor.clear();
                                        persist_config(st, "已清除显示器截图快捷键", false);
                                    }
                                }
                                HotkeyTarget::CaptureFullscreen => {
                                    if !st.config.hotkey_capture_fullscreen.is_empty() {
                                        st.config.hotkey_capture_fullscreen.clear();
                                        persist_config(st, "已清除全屏截图快捷键", false);
                                    }
                                }
                                HotkeyTarget::CaptureLast => {
                                    if !st.config.hotkey_capture_last.is_empty() {
                                        st.config.hotkey_capture_last.clear();
                                        persist_config(st, "已清除重复上次选区快捷键", false);
                                    }
                                }
                                HotkeyTarget::Ocr => {
                                    if !st.config.hotkey_ocr.is_empty() {
                                        st.config.hotkey_ocr.clear();
                                        persist_config(st, "已清除 OCR 识别快捷键", false);
                                    }
                                }
                                HotkeyTarget::TranslateSelection => {
                                    if !st.config.hotkey_translate_selection.is_empty() {
                                        st.config.hotkey_translate_selection.clear();
                                        persist_config(st, "已清除划词翻译快捷键", false);
                                    }
                                }
                                HotkeyTarget::NewCaptureExtra => {}
                            }
                        }
                        Some((ControlId::BrowseDataDir, _)) => {
                            st.open_dropdown = None;
                            modal_action = Some(ModalDialogAction::BrowseDataDir {
                                initial: Some(AppConfig::app_data_dir()),
                            });
                        }
                        Some((ControlId::ResetDataDir, _)) => {
                            st.open_dropdown = None;
                            if AppConfig::is_custom_data_dir() {
                                modal_action = Some(ModalDialogAction::ResetDataDir);
                            }
                        }
                        Some((ControlId::CheckUpdate, _)) => {
                            st.open_dropdown = None;
                            start_check_or_install_update(hwnd, st);
                        }
                        Some((ControlId::OpenIssue, _)) => {
                            st.open_dropdown = None;
                            let _ = Command::new("explorer")
                                .arg("https://github.com/Dec27-Lee/PureShot/issues/new/choose")
                                .spawn();
                        }
                        Some((ControlId::OpenRepository, _)) => {
                            st.open_dropdown = None;
                            let _ = Command::new("explorer")
                                .arg("https://github.com/Dec27-Lee/PureShot")
                                .spawn();
                        }
                        Some((ControlId::AutoDetectLocalOcr, _)) => {
                            st.open_dropdown = None;
                            let detected = detect_local_ocr_paths();
                            let mut found_any = false;
                            if let Some(p) = detected.bridge_exe {
                                st.config.local_ocr_bridge = p.to_string_lossy().into_owned();
                                found_any = true;
                            }
                            if let Some(p) = detected.ocr_exe_path {
                                st.config.local_ocr_exe = p.to_string_lossy().into_owned();
                                found_any = true;
                            }
                            if let Some(p) = detected.runtime_dir {
                                st.config.local_ocr_dir = p.to_string_lossy().into_owned();
                                found_any = true;
                            }
                            if found_any {
                                persist_config(st, "已自动填充检测路径", false);
                            } else {
                                set_notice(st, ToastTone::Error, "未检测到本地组件", true);
                            }
                        }
                        Some((ControlId::TestAiOcr, _)) => {
                            st.open_dropdown = None;
                            let ocr_cfg = st.config.to_ocr_config();
                            let engine = AiVisionOcrEngine::new(ocr_cfg.ai_vision);
                            if !st.ai_testing && pureshot_ocr::OcrEngine::is_available(&engine) {
                                st.ai_testing = true;
                                st.ai_test_status = None;
                                let hwnd_raw = hwnd.0 as isize;
                                std::thread::spawn(move || {
                                    let res = engine.test_connection().map_err(|e| e.to_string());
                                    let payload = Box::into_raw(Box::new(res));
                                    unsafe {
                                        let _ = PostMessageW(
                                            HWND(hwnd_raw as *mut _),
                                            WM_AI_TEST_DONE,
                                            WPARAM(0),
                                            LPARAM(payload as isize),
                                        );
                                    }
                                });
                            }
                        }
                        Some((ControlId::TestTranslate, _)) => {
                            st.open_dropdown = None;
                            let engine = AiVisionOcrEngine::new(AiVisionOcrConfig {
                                protocol: AiApiProtocol::from_key(&st.config.translate_protocol),
                                endpoint: st.config.translate_endpoint.trim().to_string(),
                                api_key: st.config.translate_api_key.trim().to_string(),
                                model: st.config.translate_model.trim().to_string(),
                                ..AiVisionOcrConfig::default()
                            });
                            if !st.translate_testing
                                && pureshot_ocr::OcrEngine::is_available(&engine)
                            {
                                st.translate_testing = true;
                                st.translate_test_status = None;
                                let hwnd_raw = hwnd.0 as isize;
                                std::thread::spawn(move || {
                                    let res = engine.test_connection().map_err(|e| e.to_string());
                                    let payload = Box::into_raw(Box::new(res));
                                    unsafe {
                                        let _ = PostMessageW(
                                            HWND(hwnd_raw as *mut _),
                                            WM_TRANSLATE_TEST_DONE,
                                            WPARAM(0),
                                            LPARAM(payload as isize),
                                        );
                                    }
                                });
                            }
                        }
                        Some((ControlId::ResetDefaults, _)) => {
                            st.open_dropdown = None;
                            if st.confirm_reset {
                                clear_reset_confirm(st);
                                st.config = AppConfig::default();
                                st.sidebar_collapsed = false;
                                st.dark = crate::ui_theme::resolve_dark(
                                    crate::ui_theme::ThemeMode::System,
                                );
                                st.ai_test_status = None;
                                persist_config(st, "已恢复全部默认设置", true);
                            } else {
                                st.confirm_reset = true;
                                let _ = SetTimer(
                                    hwnd,
                                    TIMER_RESET_CONFIRM,
                                    RESET_CONFIRM_DURATION_MS,
                                    None,
                                );
                                set_notice(
                                    st,
                                    ToastTone::Error,
                                    "请再次点击「恢复默认」按钮确认",
                                    true,
                                );
                            }
                        }
                        None => {
                            st.open_dropdown = None;
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
            });
            if start_sb_capture {
                SetCapture(hwnd);
            }
            if let Some(action) = window_action {
                match action {
                    SettingsWindowAction::Minimize => unsafe {
                        let _ = PostMessageW(
                            hwnd,
                            WM_SYSCOMMAND,
                            WPARAM(SC_MINIMIZE as usize),
                            LPARAM(0),
                        );
                    },
                    SettingsWindowAction::ToggleMaximize => toggle_window_maximize(hwnd),
                    SettingsWindowAction::Close => unsafe {
                        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                    },
                }
            }
            if let Some(ed) = hide_edit {
                let _ = ShowWindow(ed, SW_HIDE);
            }
            if let Some(action) = modal_action {
                run_modal_dialog(hwnd, action);
            }
            if let Some((ed, val, rect, scale, mask)) = open_edit {
                let pad_x = (10.0 * scale).round() as i32;
                let edit_h = (20.0 * scale).round() as i32;
                let edit_y = rect.y + ((rect.height as i32 - edit_h) / 2).max(2);
                SendMessageW(
                    ed,
                    EM_SETPASSWORDCHAR,
                    WPARAM(if mask { 0x2022 } else { 0 }),
                    LPARAM(0),
                );
                let _ = SetWindowTextW(ed, &HSTRING::from(val));
                let _ = MoveWindow(
                    ed,
                    rect.x + pad_x,
                    edit_y,
                    (rect.width as i32 - pad_x * 2).max(20),
                    edit_h,
                    true,
                );
                let _ = ShowWindow(ed, SW_SHOW);
                let _ = SetFocus(ed);
                SendMessageW(ed, EM_SETSEL, WPARAM(0), LPARAM(-1));
                SETTINGS_WIN.with(|slot| {
                    if let Some(st) = slot.borrow_mut().as_mut() {
                        st.syncing_edit = false;
                    }
                });
            }
            LRESULT(0)
        }
        // 顶部栏的双击最大化由系统经 HTCAPTION 处理，这里不再自行拦截。
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let raw_vk = wparam.0 as u16;
            // 中文输入法激活时按下字母或 ~ 会收到 VK_PROCESSKEY (0xE5)，需还原真实物理虚拟键码。
            let vk = if raw_vk == VK_PROCESSKEY.0 {
                let imm_vk = ImmGetVirtualKey(hwnd);
                if imm_vk != 0 && imm_vk != VK_PROCESSKEY.0 as u32 {
                    imm_vk as u16
                } else {
                    let scan = ((lparam.0 >> 16) & 0xFF) as u32;
                    let mapped = MapVirtualKeyW(scan, MAPVK_VSC_TO_VK);
                    if mapped != 0 {
                        mapped as u16
                    } else {
                        raw_vk
                    }
                }
            } else {
                raw_vk
            };
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let alt = GetKeyState(VK_MENU.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let handled = handle_settings_key(hwnd, vk, ctrl, alt, shift);
            if handled {
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        // Windows 下 PrintScreen (VK_SNAPSHOT) 仅触发 WM_KEYUP / WM_SYSKEYUP，不会触发 WM_KEYDOWN。
        WM_KEYUP | WM_SYSKEYUP if wparam.0 as u16 == VK_SNAPSHOT.0 => {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let alt = GetKeyState(VK_MENU.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let handled = SETTINGS_WIN.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|st| st.recording_hotkey.is_some())
            }) && handle_settings_key(hwnd, VK_SNAPSHOT.0, ctrl, alt, shift);
            if handled {
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_UPDATE);
            let _ = KillTimer(hwnd, TIMER_RESET_CONFIRM);
            let font =
                SETTINGS_WIN.with(|slot| slot.borrow_mut().take().map(|st| st.inline_edit_font));
            if let Some(f) = font {
                let _ = DeleteObject(f);
            }
            crate::memory::reclaim_after_transient_close();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
/// 单行原生 EDIT 子类过程：补齐 Ctrl+A 全选，并拦截 Enter/Esc 结束编辑且消除系统提示音。
unsafe extern "system" fn inline_edit_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == b'A' as u16 && GetKeyState(VK_CONTROL.0 as i32) < 0 {
                SendMessageW(hwnd, EM_SETSEL, WPARAM(0), LPARAM(-1));
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 || vk == VK_ESCAPE.0 {
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = SetFocus(parent);
                }
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            if matches!(wparam.0, 0x01 | 0x0D | 0x1B) {
                return LRESULT(0);
            }
        }
        _ => {}
    }
    let orig_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    let orig_proc: WNDPROC = std::mem::transmute::<isize, WNDPROC>(orig_ptr);
    CallWindowProcW(orig_proc, hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::{export_config_toml, selection_aspect_label, TRANSLATE_LANG_OPTIONS};
    use crate::config::AppConfig;
    use pureshot_ui::selection_aspect::AspectRatio;
    use std::collections::HashSet;

    #[test]
    fn exported_config_toml_redacts_api_keys() {
        let cfg = AppConfig {
            ai_ocr_api_key: "sk-ocr-secret".into(),
            translate_api_key: "sk-translate-secret".into(),
            ai_profiles: vec![crate::config::AiModelProfile {
                name: "我的档案".into(),
                provider: "openai".into(),
                protocol: "openai".into(),
                endpoint: "https://api.example.com/v1".into(),
                model: "gpt-4o-mini".into(),
                api_key: "sk-profile-secret".into(),
            }],
            ai_active_profile: "我的档案".into(),
            ..AppConfig::default()
        };

        let toml = export_config_toml(&cfg);
        assert!(
            !toml.contains("sk-ocr-secret"),
            "导出配置不得包含 OCR API Key"
        );
        assert!(
            !toml.contains("sk-translate-secret"),
            "导出配置不得包含翻译 API Key"
        );
        assert!(
            !toml.contains("sk-profile-secret"),
            "导出配置不得包含 AI 档案 API Key"
        );

        // 其余设置保持原值，导入后即可恢复。
        let parsed = AppConfig::from_toml_str(&toml);
        assert!(parsed.ai_ocr_api_key.is_empty());
        assert!(parsed.translate_api_key.is_empty());
        assert_eq!(parsed.ai_ocr_endpoint, cfg.ai_ocr_endpoint);
        assert_eq!(parsed.translate_endpoint, cfg.translate_endpoint);
        assert_eq!(parsed.save_dir, cfg.save_dir);
        assert_eq!(parsed.ai_profiles.len(), 1);
        assert!(parsed.ai_profiles[0].api_key.is_empty());
        assert_eq!(parsed.ai_profiles[0].model, "gpt-4o-mini");
        assert_eq!(parsed.ai_active_profile, "我的档案");
    }

    #[test]
    fn translate_lang_options_cover_sixteen_targets_plus_auto() {
        assert_eq!(TRANSLATE_LANG_OPTIONS.len(), 17);
        assert_eq!(TRANSLATE_LANG_OPTIONS[0].0, "auto");
        let expected = [
            "zh-CN", "zh-TW", "en", "ja", "ko", "fr", "de", "es", "pt", "ru", "it", "ar", "th",
            "vi", "id", "hi",
        ];
        let actual: Vec<&str> = TRANSLATE_LANG_OPTIONS[1..]
            .iter()
            .map(|(key, _)| *key)
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn translate_lang_options_have_unique_keys_and_non_empty_labels() {
        let mut keys = HashSet::new();
        for (key, label) in TRANSLATE_LANG_OPTIONS {
            assert!(!key.trim().is_empty());
            assert!(!label.trim().is_empty(), "语言 {key} 缺少中文名");
            assert!(keys.insert(key), "重复语言代码：{key}");
        }
    }

    #[test]
    fn selection_aspect_label_maps_keys_and_falls_back_to_free() {
        assert_eq!(selection_aspect_label("free"), "自由");
        assert_eq!(selection_aspect_label("16:9"), "16:9");
        assert_eq!(selection_aspect_label("9:16"), "9:16");
        assert_eq!(selection_aspect_label("unknown"), "自由");
        for ratio in AspectRatio::ALL {
            assert_eq!(selection_aspect_label(ratio.key()), ratio.label());
        }
    }
}
