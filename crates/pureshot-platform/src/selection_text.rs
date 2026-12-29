//! 读取前台应用选中文字（划词翻译）。
//!
//! 读取顺序：
//! 1. Windows UI Automation `TextPattern`：直接读取前台窗口当前选区，不改动剪贴板；
//! 2. 回退方案：记录剪贴板序号并快照原内容，等待修饰键松开后模拟 `Ctrl+C` 复制选区，
//!    读取到结果后把原剪贴板内容（文本 / 图片 / 文件列表 / 清空）恢复回去。

use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use pureshot_core::CapturedFrame;
use windows::Win32::Foundation::{HGLOBAL, HWND};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EmptyClipboard, GetClipboardData,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationTextPattern, UIA_TextPatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_C, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::clipboard::{
    read_clipboard_content, write_files_to_clipboard, write_image_to_clipboard,
    write_text_to_clipboard, ClipboardContent,
};
use crate::error::PlatformError;

const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;

/// 划词翻译最多读取的字符数：超出部分截断，避免超长选区撑爆翻译请求（免 Key 在线翻译单次约 5000 字符上限）。
const MAX_SELECTED_TEXT_CHARS: usize = 5000;

/// 打开剪贴板的重试次数与间隔：目标应用可能短暂持有剪贴板。
const CLIPBOARD_OPEN_ATTEMPTS: usize = 8;
const CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(12);

/// 发送 Ctrl+C 前等待用户松开修饰键的最长时间与轮询间隔。
const MODIFIER_RELEASE_WAIT: Duration = Duration::from_millis(400);
const MODIFIER_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// 发送 Ctrl+C 后等待目标应用写入剪贴板的最长时间与轮询间隔。
const COPY_WAIT_TIMEOUT: Duration = Duration::from_millis(600);
const COPY_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// 读取前台应用当前选中文字；无选中或不可用返回 `None`。
pub fn read_selected_text() -> Option<String> {
    if let Some(text) = read_selected_text_uia() {
        tracing::debug!(
            "划词翻译：UIA TextPattern 读取到 {} 字符",
            text.chars().count()
        );
        return Some(text);
    }
    let text = read_selected_text_via_clipboard();
    if let Some(text) = &text {
        tracing::debug!(
            "划词翻译：剪贴板复制回退读取到 {} 字符",
            text.chars().count()
        );
    }
    text
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// 通过 UI Automation `TextPattern` 读取前台窗口当前选区文字。
/// 目标控件不支持 `TextPattern`、没有选区或 UIA 任何一步失败时返回 `None`。
fn read_selected_text_uia() -> Option<String> {
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.0.is_null() {
        return None;
    }
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let _com = ComGuard(com_ok);
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let element = unsafe { automation.ElementFromHandle(foreground) }.ok()?;
    let pattern: IUIAutomationTextPattern =
        unsafe { element.GetCurrentPatternAs(UIA_TextPatternId) }.ok()?;
    let selection = unsafe { pattern.GetSelection() }.ok()?;
    let count = unsafe { selection.Length() }.ok()?;
    if count <= 0 {
        return None;
    }
    let mut parts = Vec::new();
    for index in 0..count {
        let Ok(range) = (unsafe { selection.GetElement(index) }) else {
            continue;
        };
        let Ok(raw) = (unsafe { range.GetText(-1) }) else {
            continue;
        };
        let text = raw.to_string();
        if !text.trim().is_empty() {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        return None;
    }
    normalize_selected_text(&parts.join("\n"))
}

/// 规范化选中文字：统一换行、去掉零宽字符、逐行去首尾空白并压缩连续空行；
/// 空结果返回 `None`，超过 [`MAX_SELECTED_TEXT_CHARS`] 时按字符边界截断。
fn normalize_selected_text(raw: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' => {}
            '\u{FEFF}' | '\u{200B}' | '\u{200C}' | '\u{200D}' => {}
            other => cleaned.push(other),
        }
    }
    let mut lines: Vec<&str> = cleaned.lines().map(str::trim).collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    let mut compact: Vec<&str> = Vec::with_capacity(lines.len());
    for line in lines {
        if line.is_empty() && compact.last().is_some_and(|prev| prev.is_empty()) {
            continue;
        }
        compact.push(line);
    }
    if compact.is_empty() {
        return None;
    }
    let mut joined = compact.join("\n");
    if joined.chars().count() > MAX_SELECTED_TEXT_CHARS {
        joined = joined.chars().take(MAX_SELECTED_TEXT_CHARS).collect();
        while joined.ends_with('\n') || joined.ends_with(' ') {
            joined.pop();
        }
        tracing::warn!("划词翻译：选中文字超过 {MAX_SELECTED_TEXT_CHARS} 字符，已截断");
    }
    (!joined.is_empty()).then_some(joined)
}

/// 打开剪贴板的 RAII 守卫；失败时按固定间隔重试。
struct ClipboardOpenGuard;

impl ClipboardOpenGuard {
    fn open() -> Option<Self> {
        for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
            if unsafe { OpenClipboard(HWND::default()) }.is_ok() {
                return Some(Self);
            }
            if attempt + 1 < CLIPBOARD_OPEN_ATTEMPTS {
                sleep(CLIPBOARD_RETRY_DELAY);
            }
        }
        None
    }
}

impl Drop for ClipboardOpenGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// 剪贴板原内容快照，用于 `Ctrl+C` 回退读取后还原。
enum ClipboardSnapshot {
    Empty,
    Text(String),
    Image(CapturedFrame),
    Files(Vec<PathBuf>),
    /// 剪贴板非空，但不是可还原的文本 / 图片 / 文件格式。
    Other,
}

/// 读取当前剪贴板快照；连打开剪贴板都失败时返回 `None`（此时不应覆盖用户剪贴板）。
fn read_clipboard_snapshot() -> Option<ClipboardSnapshot> {
    enum OpenRead {
        Files(Vec<PathBuf>),
        Text(String),
        Other,
    }
    let open_read = {
        let _guard = ClipboardOpenGuard::open()?;
        if let Some(paths) = read_files_in_open_clipboard() {
            OpenRead::Files(paths)
        } else if let Some(text) = read_text_in_open_clipboard() {
            OpenRead::Text(text)
        } else {
            OpenRead::Other
        }
    };
    match open_read {
        OpenRead::Files(paths) => return Some(ClipboardSnapshot::Files(paths)),
        OpenRead::Text(text) => return Some(ClipboardSnapshot::Text(text)),
        OpenRead::Other => {}
    }
    if let Ok(Some(ClipboardContent::Image(frame))) = read_clipboard_content() {
        return Some(ClipboardSnapshot::Image(frame));
    }
    if unsafe { CountClipboardFormats() } > 0 {
        Some(ClipboardSnapshot::Other)
    } else {
        Some(ClipboardSnapshot::Empty)
    }
}

fn read_text_in_open_clipboard() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
        let hmem = HGLOBAL(handle.0);
        let size = GlobalSize(hmem);
        if size < 2 {
            return None;
        }
        let ptr = GlobalLock(hmem) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr, size / 2);
        let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let text = String::from_utf16_lossy(&slice[..len]);
        let _ = GlobalUnlock(hmem);
        Some(text)
    }
}

fn read_files_in_open_clipboard() -> Option<Vec<PathBuf>> {
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP).is_err() {
            return None;
        }
        let handle = GetClipboardData(CF_HDROP).ok()?;
        let hdrop = HDROP(handle.0);
        let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
        if count == 0 {
            return None;
        }
        let mut paths = Vec::with_capacity(count as usize);
        for index in 0..count {
            let len = DragQueryFileW(hdrop, index, None) as usize;
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len + 1];
            let copied = DragQueryFileW(hdrop, index, Some(&mut buf)) as usize;
            if copied == 0 {
                continue;
            }
            paths.push(PathBuf::from(OsString::from_wide(&buf[..copied])));
        }
        (!paths.is_empty()).then_some(paths)
    }
}

/// 打开剪贴板读取 Unicode 文本；拿不到返回 `None`。
fn read_clipboard_text() -> Option<String> {
    let _guard = ClipboardOpenGuard::open()?;
    read_text_in_open_clipboard()
}

/// 回退方案：模拟 Ctrl+C 读取选中文字，随后恢复原剪贴板内容。
fn read_selected_text_via_clipboard() -> Option<String> {
    let snapshot = read_clipboard_snapshot();
    let before_seq = unsafe { GetClipboardSequenceNumber() };
    wait_for_modifiers_release();
    send_ctrl_c();

    let deadline = Instant::now() + COPY_WAIT_TIMEOUT;
    let mut sequence_changed = false;
    let mut copied: Option<String> = None;
    loop {
        sleep(COPY_POLL_INTERVAL);
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq != before_seq {
            sequence_changed = true;
            if let Some(text) = read_clipboard_text() {
                if !text.trim().is_empty() {
                    copied = Some(text);
                    break;
                }
            }
        }
        if Instant::now() >= deadline {
            break;
        }
    }

    if sequence_changed {
        restore_clipboard_snapshot(snapshot);
    }
    copied.and_then(|text| normalize_selected_text(&text))
}

/// 将剪贴板恢复为 `Ctrl+C` 之前的快照。
fn restore_clipboard_snapshot(snapshot: Option<ClipboardSnapshot>) {
    let Some(snapshot) = snapshot else {
        tracing::warn!("划词翻译：未能快照原剪贴板，跳过恢复");
        return;
    };
    let result = match snapshot {
        ClipboardSnapshot::Empty => clear_clipboard(),
        ClipboardSnapshot::Text(text) => retry_clipboard_write(|| write_text_to_clipboard(&text)),
        ClipboardSnapshot::Image(frame) => {
            retry_clipboard_write(|| write_image_to_clipboard(&frame))
        }
        ClipboardSnapshot::Files(paths) => {
            retry_clipboard_write(|| write_files_to_clipboard(&paths))
        }
        ClipboardSnapshot::Other => {
            tracing::warn!(
                "划词翻译：原剪贴板为非文本/图片/文件格式，无法还原，保留本次复制的文字"
            );
            return;
        }
    };
    if let Err(err) = result {
        tracing::warn!("划词翻译：恢复原剪贴板失败：{err}");
    }
}

fn retry_clipboard_write<F>(mut write: F) -> Result<(), PlatformError>
where
    F: FnMut() -> Result<(), PlatformError>,
{
    let mut last = Ok(());
    for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
        last = write();
        if last.is_ok() {
            return last;
        }
        if attempt + 1 < CLIPBOARD_OPEN_ATTEMPTS {
            sleep(CLIPBOARD_RETRY_DELAY);
        }
    }
    last
}

fn clear_clipboard() -> Result<(), PlatformError> {
    for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
        if unsafe { OpenClipboard(HWND::default()) }.is_ok() {
            let cleared = unsafe { EmptyClipboard() };
            unsafe {
                let _ = CloseClipboard();
            }
            return cleared.map_err(|e| PlatformError::Clipboard(format!("EmptyClipboard: {e}")));
        }
        if attempt + 1 < CLIPBOARD_OPEN_ATTEMPTS {
            sleep(CLIPBOARD_RETRY_DELAY);
        }
    }
    Err(PlatformError::Clipboard(
        "OpenClipboard: 剪贴板持续被占用".into(),
    ))
}

fn modifier_keys_down() -> bool {
    const KEYS: [VIRTUAL_KEY; 5] = [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN];
    KEYS.iter()
        .any(|key| unsafe { GetAsyncKeyState(key.0 as i32) } < 0)
}

/// 热键触发时用户可能仍按着修饰键；等待松开，最多 [`MODIFIER_RELEASE_WAIT`]。
fn wait_for_modifiers_release() {
    let start = Instant::now();
    while start.elapsed() < MODIFIER_RELEASE_WAIT {
        if !modifier_keys_down() {
            return;
        }
        sleep(MODIFIER_POLL_INTERVAL);
    }
}

fn keyboard_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_ctrl_c() {
    let inputs = [
        keyboard_input(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
        keyboard_input(VK_C, KEYBD_EVENT_FLAGS(0)),
        keyboard_input(VK_C, KEYEVENTF_KEYUP),
        keyboard_input(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        tracing::warn!(
            "划词翻译：SendInput 仅发送 {sent}/{} 个按键事件",
            inputs.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_unifies_newlines_and_trims_whitespace() {
        let raw = "  hello world  \r\nsecond line\r\n  third  \n";
        assert_eq!(
            normalize_selected_text(raw),
            Some("hello world\nsecond line\nthird".to_string())
        );
    }

    #[test]
    fn normalize_returns_none_for_empty_or_whitespace_only_selection() {
        assert_eq!(normalize_selected_text(""), None);
        assert_eq!(normalize_selected_text(" \t\r\n\u{3000}\n "), None);
        assert_eq!(normalize_selected_text("\u{FEFF}\u{200B}"), None);
    }

    #[test]
    fn normalize_strips_zero_width_and_collapses_blank_lines() {
        let raw = "\u{FEFF}first\u{200B}\r\n\r\n\r\nsecond\n\n\n\nthird\r\n\r\n";
        assert_eq!(
            normalize_selected_text(raw),
            Some("first\n\nsecond\n\nthird".to_string())
        );
    }

    #[test]
    fn normalize_keeps_internal_structure_for_translation() {
        // 段落之间的单个空行与缩进被规范为逐行 trim 后的文本，保证翻译请求整洁。
        let raw = "  def add(a, b):\n      return a + b\n\n  # comment\n";
        assert_eq!(
            normalize_selected_text(raw),
            Some("def add(a, b):\nreturn a + b\n\n# comment".to_string())
        );
    }

    #[test]
    fn normalize_truncates_long_selection_on_char_boundary() {
        let raw = "中".repeat(MAX_SELECTED_TEXT_CHARS + 25);
        let normalized = normalize_selected_text(&raw).expect("长文本应返回结果");
        assert_eq!(normalized.chars().count(), MAX_SELECTED_TEXT_CHARS);
        assert!(normalized.chars().all(|c| c == '中'));

        let with_newline = format!(
            "{}\n\n{}",
            "a".repeat(MAX_SELECTED_TEXT_CHARS - 1),
            "b".repeat(30)
        );
        let normalized = normalize_selected_text(&with_newline).expect("长文本应返回结果");
        assert!(normalized.chars().count() <= MAX_SELECTED_TEXT_CHARS);
        assert!(!normalized.ends_with('\n'));
    }
}
