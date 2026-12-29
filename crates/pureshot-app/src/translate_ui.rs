use std::path::Path;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Mutex, Once};

use pureshot_core::{CapturedFrame, PhysicalPoint, PhysicalRect, Rgba};
use pureshot_ocr::{
    auto_target_lang, format_ocr_text, group_paragraphs, AiConvertFormat, AiTranslator,
    AiVisionOcrEngine, FreeWebTranslator, OcrConfig, OcrEngine, OcrFormatting, OcrLine, OcrManager,
    OcrParagraph, OcrPunctuation, OcrResult, TranslateConfig, TranslateEngineKind,
    TranslateRequest, Translator,
};
use pureshot_platform::{
    local_datetime_stamp, save_file_dialog, write_image_to_clipboard, write_text_to_clipboard,
    PlatformError,
};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, DeleteObject, EndPaint, GetStockObject, InvalidateRect, SetBkColor,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    FF_DONTCARE, FW_NORMAL, HDC, HFONT, OUT_DEFAULT_PRECIS, PAINTSTRUCT, WHITE_BRUSH,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, IsIconic, IsWindow, MoveWindow, PostMessageW,
    PostQuitMessage, RegisterClassW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowTextW, ShowWindow, TranslateMessage, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, HTCLIENT, MINMAXINFO, MSG,
    SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_RESTORE, SW_SHOW, WM_CTLCOLORSTATIC, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SETFONT, WM_SIZE, WM_USER, WNDCLASSW,
    WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_VISIBLE, WS_VSCROLL,
};

use crate::config::AppConfig;
use crate::floating_ui::{
    apply_cursor, apply_window_app_icon, blit_surface_with_overlay, draw_modern_button,
    draw_panel_card, mouse_point, track_mouse_leave, window_scale_factor, ButtonStyle,
    ButtonVariant, CursorKind, WM_MOUSELEAVE,
};
use crate::render::Surface;
use crate::text::{FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    PanelTheme, ACCENT, DANGER, PANEL_CANVAS_BG, SUCCESS_TEXT, TEXT_HINT, TOOLBAR_ACTIVE,
    TOOLBAR_BORDER, TOOLBAR_GRIP, TOOLBAR_HOVER, TOOLBAR_ICON, WHITE,
};
use crate::toast::{show_message_for_window, ToastTone};
use crate::translate_layout::{compose_translated_frame, InplaceParagraph};

const WM_OCR_DONE: u32 = WM_USER + 41;
const WM_TRANS_READY: u32 = WM_USER + 42;
const WM_CONVERT_DONE: u32 = WM_USER + 43;
const WM_SAVE_TEXT: u32 = WM_USER + 44;
const WM_SEL_TRANS_READY: u32 = WM_USER + 45;
const WM_SEL_TRANS_TEXT: u32 = WM_USER + 46;

/// AI 转换未配置时的提示文案（不覆盖原文）。
const AI_CONVERT_NOT_CONFIGURED: &str =
    "请先在 设置中心 → 文字识别 → AI 模型配置 填写接口协议/Endpoint/模型（AI OCR 与 AI 转换共用）";

/// 翻译弹窗内可选目标语言，顺序与名称与设置页「翻译目标语言」完全一致。
const TARGET_LANG_OPTIONS: [(&str, &str); 17] = pureshot_ocr::TARGET_LANGUAGES;

/// 目标语言浮层最多同时显示的行数，超出后通过滚轮滚动。
const LANG_MENU_MAX_ROWS: usize = 10;

static REGISTER_CLASS: Once = Once::new();
static SEL_REGISTER_CLASS: Once = Once::new();
static ACTIVE_TRANSLATE_COUNT: AtomicUsize = AtomicUsize::new(0);
/// 当前打开的划词翻译窗口句柄（0 表示未打开），用于单实例复用与更新原文。
static SEL_TRANS_HWND: AtomicIsize = AtomicIsize::new(0);
/// 串行化「读取选中文字 → 复用或创建划词翻译窗口」的判定，避免连按热键出现两个窗口。
static SEL_TRANS_LOCK: Mutex<()> = Mutex::new(());

/// 返回当前处于打开状态的文字识别/翻译窗口数量。
pub fn active_count() -> usize {
    ACTIVE_TRANSLATE_COUNT.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BtnId {
    CopySelection,
    ToggleTranslate,
    ToggleOverlay,
    ToggleCompare,
    TargetLang,
    CardCopySource,
    CardCopyTrans,
    ConvertMarkdown,
    ConvertHtml,
    SaveText,
}

#[derive(Clone, Copy)]
struct BtnHit {
    id: BtnId,
    rect: PhysicalRect,
}

/// 底部操作栏总高度：下排沿用原 64dp 操作栏，上排为 AI 转换与保存文本按钮。
fn footer_height(scale: f32) -> i32 {
    (104.0 * scale).round() as i32
}

/// 底部操作栏下排（既有按钮与状态/错误提示）高度。
fn footer_bottom_band_height(scale: f32) -> i32 {
    (64.0 * scale).round() as i32
}

/// 底部操作栏按钮的纯几何布局：下排最右侧为目标语言，其余按钮依次向左排列；
/// 上排左侧为「AI 转 Markdown」「AI 转 HTML」「保存文本」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FooterLayout {
    copy: PhysicalRect,
    translate: PhysicalRect,
    overlay: PhysicalRect,
    compare: PhysicalRect,
    target_lang: PhysicalRect,
    convert_md: PhysicalRect,
    convert_html: PhysicalRect,
    save_text: PhysicalRect,
}

fn compute_footer_layout(width: i32, height: i32, scale: f32, btn_h: i32) -> FooterLayout {
    let s = scale;
    let footer_h = footer_height(s);
    let bottom_band_h = footer_bottom_band_height(s);
    let pad = (16.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
    let bottom_y = height - bottom_band_h + (bottom_band_h - btn_h) / 2;
    let top_y = height - footer_h + (12.0 * s).round() as i32;
    let btn_rect =
        |w: i32, right: i32| PhysicalRect::new(right - w, bottom_y, w as u32, btn_h as u32);

    let target_lang = btn_rect((120.0 * s).round() as i32, width - pad);
    let copy = btn_rect((102.0 * s).round() as i32, target_lang.x - gap);
    let translate = btn_rect((92.0 * s).round() as i32, copy.x - gap);
    let overlay = btn_rect((94.0 * s).round() as i32, translate.x - gap);
    let compare = btn_rect((94.0 * s).round() as i32, overlay.x - gap);

    let convert_md = PhysicalRect::new(
        pad,
        top_y,
        (128.0 * s).round().max(1.0) as u32,
        btn_h.max(1) as u32,
    );
    let convert_html = PhysicalRect::new(
        convert_md.right() + gap,
        top_y,
        (100.0 * s).round().max(1.0) as u32,
        btn_h.max(1) as u32,
    );
    let save_text = PhysicalRect::new(
        convert_html.right() + gap,
        top_y,
        (80.0 * s).round().max(1.0) as u32,
        btn_h.max(1) as u32,
    );
    FooterLayout {
        copy,
        translate,
        overlay,
        compare,
        target_lang,
        convert_md,
        convert_html,
        save_text,
    }
}

/// 目标语言浮层的纯几何布局：固定在语言按钮上方展开，超高时按行滚动。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LangMenuLayout {
    panel: PhysicalRect,
    row_h: i32,
    pad_v: i32,
    pad_h: i32,
    visible_rows: usize,
    /// 第一行对应的选项下标。
    scroll: usize,
    item_count: usize,
}

impl LangMenuLayout {
    fn item_rect(&self, row: usize) -> PhysicalRect {
        PhysicalRect::new(
            self.panel.x + self.pad_h,
            self.panel.y + self.pad_v + row as i32 * self.row_h,
            (self.panel.width as i32 - self.pad_h * 2).max(1) as u32,
            self.row_h.max(1) as u32,
        )
    }

    fn max_scroll(&self) -> usize {
        self.item_count.saturating_sub(self.visible_rows)
    }
}

fn compute_lang_menu_layout(
    anchor: PhysicalRect,
    client_w: i32,
    scale: f32,
    scroll: usize,
    item_count: usize,
) -> LangMenuLayout {
    let s = scale.max(1.0);
    let margin = (4.0 * s).round() as i32;
    let panel_w = ((232.0 * s).round() as i32)
        .min((client_w - margin * 2).max((160.0 * s).round() as i32))
        .max(1);
    let row_h = ((30.0 * s).round() as i32).max(1);
    let pad_v = (6.0 * s).round() as i32;
    let pad_h = (8.0 * s).round() as i32;
    let gap = (6.0 * s).round() as i32;

    let available_h = (anchor.y - gap - margin).max(row_h + pad_v * 2);
    let max_rows = ((available_h - pad_v * 2) / row_h).max(1) as usize;
    let max_rows = max_rows.clamp(1, LANG_MENU_MAX_ROWS);
    let visible_rows = item_count.clamp(1, max_rows);
    let panel_h = visible_rows as i32 * row_h + pad_v * 2;
    let max_x = (client_w - panel_w - margin).max(margin);
    let panel_x = (anchor.right() - panel_w).clamp(margin, max_x);
    let panel_y = (anchor.y - gap - panel_h).max(margin);
    let scroll = scroll.min(item_count.saturating_sub(visible_rows));

    LangMenuLayout {
        panel: PhysicalRect::new(panel_x, panel_y, panel_w as u32, panel_h.max(1) as u32),
        row_h,
        pad_v,
        pad_h,
        visible_rows,
        scroll,
        item_count,
    }
}

/// 打开浮层时把当前选中语言滚动到可见区域；其余情况保持用户滚动位置。
fn lang_scroll_for_selection(layout: &LangMenuLayout, selected: usize) -> usize {
    let selected = selected.min(layout.item_count.saturating_sub(1));
    if selected < layout.scroll {
        selected
    } else if selected >= layout.scroll + layout.visible_rows {
        (selected + 1 - layout.visible_rows).min(layout.max_scroll())
    } else {
        layout.scroll
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LangMenuHit {
    /// 命中某个选项（TARGET_LANG_OPTIONS 下标）。
    Item(usize),
    /// 命中浮层留白或滚动条，仅吞掉点击，不关闭。
    Inside,
    /// 浮层外，按下即关闭。
    Outside,
}

fn hit_lang_menu(layout: &LangMenuLayout, pt: PhysicalPoint) -> LangMenuHit {
    if !layout.panel.contains(pt) {
        return LangMenuHit::Outside;
    }
    for row in 0..layout.visible_rows {
        if layout.item_rect(row).contains(pt) {
            return LangMenuHit::Item(layout.scroll + row);
        }
    }
    LangMenuHit::Inside
}

/// 空字符串按 `auto` 处理，其余语言代码按原样使用。
fn normalize_target_lang(code: &str) -> &str {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        "auto"
    } else {
        trimmed
    }
}

fn target_lang_option_index(code: &str) -> Option<usize> {
    let norm = normalize_target_lang(code);
    TARGET_LANG_OPTIONS.iter().position(|(key, _)| *key == norm)
}

/// 按钮上显示的短名；未知代码回退显示代码本身，便于用户发现配置异常。
fn target_lang_short_label(code: &str) -> String {
    let norm = normalize_target_lang(code);
    if norm == "auto" {
        return "自动".to_string();
    }
    TARGET_LANG_OPTIONS
        .iter()
        .find(|(key, _)| *key == norm)
        .map(|(_, name)| (*name).to_string())
        .unwrap_or_else(|| norm.to_string())
}

/// 选中某个选项；返回目标语言是否真的发生变化。
fn select_target_lang(config: &mut TranslateConfig, index: usize) -> bool {
    let Some(&(code, _)) = TARGET_LANG_OPTIONS.get(index) else {
        return false;
    };
    let changed = normalize_target_lang(&config.target_lang) != code;
    config.target_lang = code.to_string();
    changed
}

/// 切换语言后是否需要清空旧译文并重新请求：已有翻译结果、正在翻译或上次翻译失败。
fn language_change_needs_retranslate(
    source_text: &str,
    trans_loading: bool,
    full_translated: &str,
    translation_error: Option<&str>,
) -> bool {
    !source_text.trim().is_empty()
        && (trans_loading || !full_translated.trim().is_empty() || translation_error.is_some())
}

/// 读盘合并后写回目标语言，避免用启动时的内存快照覆盖其他设置。
fn persist_target_lang(code: &str) -> std::io::Result<()> {
    let mut config = AppConfig::load();
    config.translate_target_lang = code.to_string();
    config.save()
}

/// 选中浮层选项：更新窗口内配置、写回磁盘，并视情况清空旧译文重新翻译。
fn apply_lang_selection(hwnd: HWND, st: &mut TranslateWinState, index: usize) {
    let Some(&(code, _)) = TARGET_LANG_OPTIONS.get(index) else {
        st.set_lang_menu_open(false);
        let _ = unsafe { InvalidateRect(hwnd, None, false) };
        return;
    };
    st.set_lang_menu_open(false);
    if !select_target_lang(&mut st.translate_config, index) {
        let _ = unsafe { InvalidateRect(hwnd, None, false) };
        return;
    }
    if persist_target_lang(code).is_err() {
        show_message_for_window(hwnd, "语言已切换，保存失败".into(), ToastTone::Error);
    }
    if language_change_needs_retranslate(
        &st.source_full_text,
        st.trans_loading,
        &st.full_translated,
        st.translation_error.as_deref(),
    ) {
        trigger_translation_if_needed(hwnd, st, true);
    }
    let _ = unsafe { InvalidateRect(hwnd, None, false) };
}

struct SelectableWord {
    line_idx: usize,
    text: String,
    img_bounds: PhysicalRect,
}

struct OcrPayload {
    provider: String,
    result: Result<OcrResult, String>,
}

struct TransPayload {
    /// 发起请求时的序号；切换语言后旧请求的结果会被丢弃。
    seq: u64,
    full_translated: String,
    /// 与 OCR 段落一一对应的译文，用于原位覆盖渲染。
    paragraph_translations: Vec<String>,
    /// 已把译文按段落合成回原图的成品帧。
    translated_frame: Option<CapturedFrame>,
    /// 翻译失败原因（保留空译文并允许重试）。
    error: Option<String>,
}

struct ConvertPayload {
    /// 发起请求时的序号；切换格式或退出转换视图后旧结果会被丢弃。
    seq: u64,
    format: AiConvertFormat,
    model: String,
    prompt_version: &'static str,
    result: Result<String, String>,
}

/// 单窗口 AI 转换缓存：窗口固定一张图，有效键为「格式 + 模型 + prompt 版本」。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ConvertCache {
    format: AiConvertFormat,
    model: String,
    prompt_version: &'static str,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslateWindowMode {
    /// 截图「翻译」入口：OCR 完成后自动翻译并原位覆盖译文。
    Translate,
    /// 截图「文字提取」入口：默认只展示识别原文，按需手动触发翻译。
    TextExtract,
}

/// OCR 识别完成后的自动动作（用于 OCR 热键入口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcrAutoAction {
    /// 仅打开文字提取窗口（与现有 TextExtract 窗口行为一致）。
    #[default]
    None,
    /// 识别成功后把文字写入剪贴板并保留结果窗口。
    Copy,
    /// 识别成功后把文字写入剪贴板并关闭结果窗口。
    CopyClose,
}

impl OcrAutoAction {
    /// 空串或未知值按 `None` 处理。
    pub fn from_key(key: &str) -> Self {
        match key {
            "copy" => Self::Copy,
            "copy_close" => Self::CopyClose,
            _ => Self::None,
        }
    }

    /// 供配置键往返与测试使用。
    #[allow(dead_code)]
    pub const fn as_key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Copy => "copy",
            Self::CopyClose => "copy_close",
        }
    }
}

struct TranslateWinState {
    mode: TranslateWindowMode,
    /// OCR 识别完成后的自动动作；普通翻译/文字提取入口为 `None`。
    ocr_auto_action: OcrAutoAction,
    scale: f32,
    width: i32,
    height: i32,
    fonts: FontSet,
    edit_font: HFONT,
    source_edit: HWND,
    trans_edit: HWND,
    bgra: Vec<u8>,
    frame: CapturedFrame,
    translate_config: TranslateConfig,
    img_rect: PhysicalRect,
    provider: String,
    ocr_loading: bool,
    trans_loading: bool,
    ocr_error: Option<String>,
    lines: Vec<OcrLine>,
    words: Vec<SelectableWord>,
    selected_words: Vec<bool>,
    drag_anchor: Option<PhysicalPoint>,
    drag_current: Option<PhysicalPoint>,
    hovered_word: Option<usize>,
    hovered_btn: Option<BtnId>,
    tracking: bool,
    show_compare_pane: bool,
    show_translation_pane: bool,
    show_translation_overlay: bool,
    source_full_text: String,
    paragraphs: Vec<OcrParagraph>,
    full_translated: String,
    paragraph_translations: Vec<String>,
    translated_frame: Option<CapturedFrame>,
    translation_error: Option<String>,
    btns: Vec<BtnHit>,
    lang_menu_open: bool,
    lang_scroll: usize,
    lang_menu: Option<LangMenuLayout>,
    lang_hits: Vec<(usize, PhysicalRect)>,
    hovered_lang: Option<usize>,
    /// 翻译请求序号：切换语言后递增，用于丢弃旧语言的过期结果。
    trans_request_seq: u64,
    /// 当前正在展示的 AI 转换结果格式；`None` 表示未处于转换视图。
    convert_format: Option<AiConvertFormat>,
    convert_cache: Option<ConvertCache>,
    convert_loading: bool,
    convert_error: Option<String>,
    /// AI 转换请求序号：重新请求或退出转换视图后递增，用于丢弃过期结果。
    convert_seq: u64,
    /// 保存文本等非转换操作的错误提示（显示在底部状态栏）。
    status_error: Option<String>,
}

fn map_img_to_client(
    img_rect: PhysicalRect,
    frame_w: u32,
    frame_h: u32,
    r: PhysicalRect,
) -> PhysicalRect {
    if frame_w == 0 || frame_h == 0 {
        return PhysicalRect::default();
    }
    let sx = img_rect.width as f32 / frame_w as f32;
    let sy = img_rect.height as f32 / frame_h as f32;
    PhysicalRect::new(
        img_rect.x + (r.x as f32 * sx).floor() as i32,
        img_rect.y + (r.y as f32 * sy).floor() as i32,
        ((r.width as f32 * sx).ceil() as u32).max(2),
        ((r.height as f32 * sy).ceil() as u32).max(2),
    )
}

impl TranslateWinState {
    fn img_to_client(&self, r: PhysicalRect) -> PhysicalRect {
        map_img_to_client(self.img_rect, self.frame.width(), self.frame.height(), r)
    }

    fn hit_word(&self, pt: PhysicalPoint) -> Option<usize> {
        self.words.iter().enumerate().find_map(|(i, w)| {
            let cr = self.img_to_client(w.img_bounds);
            let padded = PhysicalRect::new(cr.x - 2, cr.y - 2, cr.width + 4, cr.height + 4);
            padded.contains(pt).then_some(i)
        })
    }

    fn has_selection(&self) -> bool {
        self.selected_words.iter().any(|&s| s)
    }

    /// 当前是否正在展示 AI 转换结果（转换已完成且未被翻译/加载态覆盖）。
    fn viewing_convert(&self) -> bool {
        convert_view_active(
            self.convert_format,
            self.convert_loading,
            self.trans_loading,
            self.convert_cache.as_ref(),
        )
    }

    /// 当前正在展示的 AI 转换文本；未处于转换视图时返回 `None`。
    fn current_convert_text(&self) -> Option<&str> {
        if !self.viewing_convert() {
            return None;
        }
        let format = self.convert_format?;
        self.convert_cache
            .as_ref()
            .filter(|c| c.format == format)
            .map(|c| c.text.as_str())
    }

    /// 译文卡片当前应显示的文本（用于从转换视图切回翻译视图时恢复）。
    fn translation_display_text(&self) -> String {
        if self.trans_loading {
            "正在翻译...".to_string()
        } else if let Some(err) = &self.translation_error {
            translation_error_hint(err)
        } else if self.full_translated.trim().is_empty() {
            "等待翻译...".to_string()
        } else {
            to_crlf(&self.full_translated)
        }
    }

    fn selected_text(&self) -> String {
        if self.words.is_empty() {
            return self.source_full_text.clone();
        }
        let any_sel = self.has_selection();
        let mut out = String::new();
        let mut last_line: Option<usize> = None;
        let mut last_ascii = false;
        for (i, w) in self.words.iter().enumerate() {
            if any_sel && !self.selected_words.get(i).copied().unwrap_or(false) {
                continue;
            }
            if let Some(prev) = last_line {
                if prev != w.line_idx {
                    out.push('\n');
                } else {
                    let cur_ascii = w.text.chars().next().is_some_and(|c| c.is_ascii());
                    if last_ascii && cur_ascii {
                        out.push(' ');
                    }
                }
            }
            out.push_str(&w.text);
            last_line = Some(w.line_idx);
            last_ascii = w.text.chars().last().is_some_and(|c| c.is_ascii());
        }
        out
    }

    fn update_drag_selection(&mut self) {
        let (Some(a), Some(b)) = (self.drag_anchor, self.drag_current) else {
            return;
        };
        let drag_rc = PhysicalRect::from_points(a, b);
        let start_idx = self.hit_word(a);
        let end_idx = self.hit_word(b);
        let range = match (start_idx, end_idx) {
            (Some(i), Some(j)) => Some(i.min(j)..=i.max(j)),
            _ => None,
        };
        let img_rect = self.img_rect;
        let fw = self.frame.width();
        let fh = self.frame.height();
        for (i, sel) in self.selected_words.iter_mut().enumerate() {
            let in_range = range.as_ref().is_some_and(|r| r.contains(&i));
            let in_box = map_img_to_client(img_rect, fw, fh, self.words[i].img_bounds)
                .intersect(&drag_rc)
                .is_some();
            *sel = in_range || in_box;
        }
    }

    fn select_all(&mut self) {
        self.selected_words.fill(true);
    }

    /// 纯几何计算右侧「原文 / 译文对照栏」布局（译文默认隐藏，开启时再一分为二）。
    fn compute_compare_layout(&self) -> Option<(i32, PhysicalRect, Option<PhysicalRect>)> {
        if !self.show_compare_pane {
            return None;
        }
        let s = self.scale;
        let footer_h = footer_height(s);
        let pane_w = ((self.width as f32 * 0.38).round() as i32)
            .clamp((280.0 * s).round() as i32, (420.0 * s).round() as i32);
        let pane_x = (self.width - pane_w).max(200);
        let pad = (14.0 * s).round() as i32;
        let gap = (12.0 * s).round() as i32;
        let card_w = (pane_w - pad * 2).max(120);
        let full_h = (self.height - footer_h - pad * 2).max(160);

        if !self.show_translation_pane {
            let card1 = PhysicalRect::new(pane_x + pad, pad, card_w as u32, full_h as u32);
            return Some((pane_x, card1, None));
        }

        let avail_h = (full_h - gap).max(160);
        let card_h = avail_h / 2;
        let card1 = PhysicalRect::new(pane_x + pad, pad, card_w as u32, card_h as u32);
        let card2 = PhysicalRect::new(
            pane_x + pad,
            pad + card_h + gap,
            card_w as u32,
            (avail_h - card_h) as u32,
        );
        Some((pane_x, card1, Some(card2)))
    }

    /// 仅在窗口初始化、尺寸变化或切换对照/译文开关时同步无边框编辑框位置。
    fn sync_compare_edits(&self) {
        let Some((_, card1, card2_opt)) = self.compute_compare_layout() else {
            unsafe {
                let _ = ShowWindow(self.source_edit, SW_HIDE);
                let _ = ShowWindow(self.trans_edit, SW_HIDE);
            }
            return;
        };
        let s = self.scale;
        let hdr_h = (36.0 * s).round() as i32;
        let inner_pad = (12.0 * s).round() as i32;
        unsafe {
            let _ = MoveWindow(
                self.source_edit,
                card1.x + inner_pad,
                card1.y + hdr_h,
                (card1.width as i32 - inner_pad * 2).max(40),
                (card1.height as i32 - hdr_h - inner_pad).max(30),
                true,
            );
            let _ = ShowWindow(self.source_edit, SW_SHOW);
            if let Some(card2) = card2_opt {
                let _ = MoveWindow(
                    self.trans_edit,
                    card2.x + inner_pad,
                    card2.y + hdr_h,
                    (card2.width as i32 - inner_pad * 2).max(40),
                    (card2.height as i32 - hdr_h - inner_pad).max(30),
                    true,
                );
                let _ = ShowWindow(self.trans_edit, SW_SHOW);
            } else {
                let _ = ShowWindow(self.trans_edit, SW_HIDE);
            }
        }
    }

    /// 打开/关闭目标语言浮层；打开时隐藏原生 EDIT，避免子窗口盖在自绘浮层之上。
    fn set_lang_menu_open(&mut self, open: bool) {
        if self.lang_menu_open == open {
            return;
        }
        self.lang_menu_open = open;
        self.hovered_lang = None;
        if open {
            unsafe {
                let _ = ShowWindow(self.source_edit, SW_HIDE);
                let _ = ShowWindow(self.trans_edit, SW_HIDE);
            }
        } else {
            self.lang_menu = None;
            self.lang_hits.clear();
            self.sync_compare_edits();
        }
    }

    /// 展开浮层，并把当前选中的语言滚动到可见区域。
    fn open_lang_menu(&mut self) {
        let Some(anchor) = self
            .btns
            .iter()
            .find(|b| b.id == BtnId::TargetLang)
            .map(|b| b.rect)
        else {
            return;
        };
        let selected = target_lang_option_index(&self.translate_config.target_lang).unwrap_or(0);
        let layout =
            compute_lang_menu_layout(anchor, self.width, self.scale, 0, TARGET_LANG_OPTIONS.len());
        self.lang_scroll = lang_scroll_for_selection(&layout, selected);
        self.set_lang_menu_open(true);
    }
}

/// 划词翻译窗口按钮。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelBtnId {
    CopyTranslation,
    CopySource,
    Retry,
    Close,
}

#[derive(Clone, Copy)]
struct SelBtnHit {
    id: SelBtnId,
    rect: PhysicalRect,
}

struct SelectionTranslateState {
    scale: f32,
    width: i32,
    height: i32,
    fonts: FontSet,
    edit_font: HFONT,
    source_edit: HWND,
    trans_edit: HWND,
    bgra: Vec<u8>,
    source_text: String,
    translated_text: String,
    target_lang: String,
    translate_config: TranslateConfig,
    trans_loading: bool,
    trans_error: Option<String>,
    hovered_btn: Option<SelBtnId>,
    btns: Vec<SelBtnHit>,
    tracking: bool,
    trans_request_seq: u64,
}

struct SelTransPayload {
    seq: u64,
    result: Result<String, String>,
}

impl SelectionTranslateState {
    /// 把两个只读 EDIT 对齐到各自卡片标题分隔线下方的内容区。
    fn sync_edits(&self) {
        let layout = compute_sel_cards_layout(self.width, self.height, self.scale);
        for (edit, card) in [
            (self.source_edit, layout.source),
            (self.trans_edit, layout.translation),
        ] {
            let rc = sel_card_edit_rect(card, self.scale);
            unsafe {
                let _ = MoveWindow(edit, rc.x, rc.y, rc.width as i32, rc.height as i32, true);
            }
        }
    }
}

fn sel_footer_height(scale: f32) -> i32 {
    (64.0 * scale).round() as i32
}

fn sel_card_header_height(scale: f32) -> i32 {
    (34.0 * scale).round() as i32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SelFooterLayout {
    copy_translation: PhysicalRect,
    copy_source: PhysicalRect,
    retry: PhysicalRect,
    close: PhysicalRect,
}

/// 划词翻译底部按钮的纯几何布局：按钮靠右依次为「复制译文 / 复制原文 / 重试 / 关闭」，
/// 左侧留给状态提示。
fn compute_sel_footer_layout(width: i32, height: i32, scale: f32, btn_h: i32) -> SelFooterLayout {
    let s = scale;
    let footer_h = sel_footer_height(s);
    let pad = (16.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
    let y = height - footer_h + (footer_h - btn_h) / 2;
    let btn = |w: f32, right: i32| {
        let bw = ((w * s).round() as i32).max(1);
        PhysicalRect::new(right - bw, y, bw as u32, btn_h.max(1) as u32)
    };
    let close = btn(84.0, width - pad);
    let retry = btn(84.0, close.x - gap);
    let copy_source = btn(100.0, retry.x - gap);
    let copy_translation = btn(102.0, copy_source.x - gap);
    SelFooterLayout {
        copy_translation,
        copy_source,
        retry,
        close,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SelCardsLayout {
    source: PhysicalRect,
    translation: PhysicalRect,
}

/// 划词翻译两张卡片（上：原文，下：译文）的纯几何布局。
fn compute_sel_cards_layout(width: i32, height: i32, scale: f32) -> SelCardsLayout {
    let footer_h = sel_footer_height(scale);
    let pad = (16.0 * scale).round() as i32;
    let gap = (12.0 * scale).round() as i32;
    let inner_w = (width - pad * 2).max(60);
    let content_h = (height - footer_h - pad * 2).max(120);
    let max_source_h = (content_h - gap - 100).max(80);
    let source_h = ((content_h as f32 * 0.38).round() as i32).clamp(80, max_source_h);
    let source = PhysicalRect::new(pad, pad, inner_w as u32, source_h as u32);
    let translation_h = (content_h - source_h - gap).max(80);
    let translation = PhysicalRect::new(
        pad,
        pad + source_h + gap,
        inner_w as u32,
        translation_h as u32,
    );
    SelCardsLayout {
        source,
        translation,
    }
}

/// 卡片内只读 EDIT 的矩形：位于标题分隔线下方，四周留出内边距。
fn sel_card_edit_rect(card: PhysicalRect, scale: f32) -> PhysicalRect {
    let hdr_h = sel_card_header_height(scale);
    let inner_pad = (12.0 * scale).round() as i32;
    PhysicalRect::new(
        card.x + inner_pad,
        card.y + hdr_h,
        (card.width as i32 - inner_pad * 2).max(40) as u32,
        (card.height as i32 - hdr_h - inner_pad).max(30) as u32,
    )
}

fn sel_trans_card_title(target_lang: &str) -> String {
    format!("译文 · {}", target_lang_short_label(target_lang))
}

/// 配置目标语言为空 / auto 时按原文自动判断目标语言，否则使用配置语言。
fn resolve_translate_target(config_target: &str, text: &str) -> String {
    let normalized = normalize_target_lang(config_target);
    if normalized == "auto" {
        auto_target_lang(text).to_string()
    } else {
        normalized.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelStatusKind {
    Loading,
    Error,
    Idle,
    Done,
}

/// 划词翻译底部状态栏状态：翻译中 > 失败 > 无结果 > 完成。
fn sel_trans_status(
    loading: bool,
    has_error: bool,
    translated_empty: bool,
) -> (SelStatusKind, &'static str) {
    if loading {
        (SelStatusKind::Loading, "正在翻译...")
    } else if has_error {
        (SelStatusKind::Error, "翻译失败，可点击「重试」")
    } else if translated_empty {
        (SelStatusKind::Idle, "等待翻译")
    } else {
        (SelStatusKind::Done, "翻译完成")
    }
}

/// 译文 EDIT 的显示文本：加载 / 错误提示 / 空结果占位 / 正常译文（CRLF 以适配 EDIT）。
fn sel_trans_display_text(loading: bool, error: Option<&str>, translated: &str) -> String {
    if loading {
        "正在翻译...".to_string()
    } else if let Some(err) = error {
        translation_error_hint(err)
    } else if translated.trim().is_empty() {
        "翻译结果为空。".to_string()
    } else {
        to_crlf(translated)
    }
}

/// 划词翻译入口：后台读取前台应用选中文字，打开轻量文本翻译窗口并自动翻译。
pub fn trigger_selection_translate() {
    std::thread::spawn(|| {
        let Some(text) = pureshot_platform::selection_text::read_selected_text() else {
            tracing::info!("划词翻译：前台窗口没有可读取的选中文字");
            return;
        };
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let guard = SEL_TRANS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let existing = SEL_TRANS_HWND.load(Ordering::Acquire);
        if existing != 0 {
            let hwnd = HWND(existing as *mut _);
            if unsafe { IsWindow(hwnd) }.as_bool() {
                // 已有窗口：更新原文并重新翻译，不新建第二个窗口。
                let payload = Box::into_raw(Box::new(text.clone()));
                let posted = unsafe {
                    PostMessageW(hwnd, WM_SEL_TRANS_TEXT, WPARAM(0), LPARAM(payload as isize))
                };
                if posted.is_ok() {
                    unsafe {
                        if IsIconic(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_RESTORE);
                        } else {
                            let _ = ShowWindow(hwnd, SW_SHOW);
                        }
                        let _ = SetForegroundWindow(hwnd);
                    }
                    drop(guard);
                    return;
                }
                // 投递失败说明窗口即将销毁：回收载荷后按新建窗口处理。
                unsafe {
                    drop(Box::from_raw(payload));
                }
            }
            SEL_TRANS_HWND.store(0, Ordering::Release);
        }
        if let Err(err) = open_selection_translate_window(text) {
            tracing::warn!("划词翻译：窗口创建失败：{err}");
            drop(guard);
            return;
        }
        drop(guard);
        // 划词翻译窗口运行在独立线程，自行泵消息直到窗口销毁。
        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });
}

fn open_selection_translate_window(text: String) -> Result<(), PlatformError> {
    let translate_config = AppConfig::load().to_translate_config();
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let class_name = w!("PureShot.SelectionTranslateWindow");
    SEL_REGISTER_CLASS.call_once(|| unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(sel_trans_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);
    });

    let sx = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sy = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let scale = window_scale_factor(HWND::default());
    let want_w = ((600.0 * scale).round() as i32)
        .min((sx as f32 * 0.9).round() as i32)
        .max(520);
    let want_h = ((460.0 * scale).round() as i32)
        .min((sy as f32 * 0.85).round() as i32)
        .max(340);
    let x = ((sx - want_w) / 2).max(16);
    let y = ((sy - want_h) / 2).max(16);
    let window_title: HSTRING = "PureShot 划词翻译".into();
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            class_name,
            PCWSTR(window_title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE,
            x,
            y,
            want_w,
            want_h,
            None,
            None,
            hinstance,
            None,
        )?
    };
    apply_window_app_icon(hwnd);

    let scale = window_scale_factor(hwnd);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let cw = (rc.right - rc.left).max(1);
    let ch = (rc.bottom - rc.top).max(1);

    let edit_font = unsafe {
        CreateFontW(
            -(14.0 * scale).round() as i32,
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
    let edit_style = WS_CHILD
        | WS_VISIBLE
        | WS_VSCROLL
        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
            (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
        );
    let source_display = to_crlf(&text);
    let source_wide: Vec<u16> = source_display
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let edits = (|| -> windows::core::Result<(HWND, HWND)> {
        unsafe {
            let e1 = CreateWindowExW(
                Default::default(),
                w!("EDIT"),
                PCWSTR(source_wide.as_ptr()),
                edit_style,
                0,
                0,
                100,
                100,
                hwnd,
                None,
                hinstance,
                None,
            )?;
            let e2 = match CreateWindowExW(
                Default::default(),
                w!("EDIT"),
                w!("正在翻译..."),
                edit_style,
                0,
                0,
                100,
                100,
                hwnd,
                None,
                hinstance,
                None,
            ) {
                Ok(e2) => e2,
                Err(err) => {
                    let _ = DestroyWindow(e1);
                    return Err(err);
                }
            };
            SendMessageW(e1, WM_SETFONT, WPARAM(edit_font.0 as usize), LPARAM(1));
            SendMessageW(e2, WM_SETFONT, WPARAM(edit_font.0 as usize), LPARAM(1));
            Ok((e1, e2))
        }
    })();
    let (source_edit, trans_edit) = match edits {
        Ok(edits) => edits,
        Err(err) => {
            unsafe {
                let _ = DeleteObject(edit_font);
                let _ = DestroyWindow(hwnd);
            }
            return Err(err.into());
        }
    };

    let target_lang = resolve_translate_target(&translate_config.target_lang, &text);
    let state = Box::new(SelectionTranslateState {
        scale,
        width: cw,
        height: ch,
        fonts: FontSet::new(scale),
        edit_font,
        source_edit,
        trans_edit,
        bgra: vec![0u8; (cw as usize) * (ch as usize) * 4],
        source_text: text,
        translated_text: String::new(),
        target_lang,
        translate_config,
        trans_loading: true,
        trans_error: None,
        hovered_btn: None,
        btns: Vec::new(),
        tracking: false,
        trans_request_seq: 0,
    });
    state.sync_edits();
    let state_ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        SEL_TRANS_HWND.store(hwnd.0 as isize, Ordering::Release);
        ACTIVE_TRANSLATE_COUNT.fetch_add(1, Ordering::Relaxed);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(hwnd, None, false);
    }
    // 窗口状态已就绪，自动发起第一次翻译。
    trigger_sel_translation(hwnd, unsafe { &mut *state_ptr });
    Ok(())
}

/// 用当前配置把划词文本翻译为目标语言并回传窗口；窗口销毁时丢弃在途结果。
fn trigger_sel_translation(hwnd: HWND, st: &mut SelectionTranslateState) {
    if st.source_text.trim().is_empty() {
        return;
    }
    st.trans_request_seq = st.trans_request_seq.wrapping_add(1);
    let seq = st.trans_request_seq;
    st.trans_loading = true;
    st.trans_error = None;
    st.translated_text.clear();
    st.target_lang = resolve_translate_target(&st.translate_config.target_lang, &st.source_text);
    let display = sel_trans_display_text(true, None, "");
    unsafe {
        let _ = SetWindowTextW(st.trans_edit, &HSTRING::from(display));
    }
    let hwnd_raw = hwnd.0 as isize;
    let translate_config = st.translate_config.clone();
    let source = st.source_text.clone();
    let target = st.target_lang.clone();
    std::thread::spawn(move || {
        let result = translate_selection_text(&translate_config, &source, &target);
        let payload = Box::into_raw(Box::new(SelTransPayload { seq, result }));
        let posted = unsafe {
            PostMessageW(
                HWND(hwnd_raw as *mut _),
                WM_SEL_TRANS_READY,
                WPARAM(0),
                LPARAM(payload as isize),
            )
        };
        if posted.is_err() {
            // 窗口已销毁时回收尚未投递的载荷，避免跨线程内存泄漏。
            unsafe {
                drop(Box::from_raw(payload));
            }
        }
    });
}

/// 划词翻译调用链：AI 已配置时自动模式优先 AI，失败回退免 Key 在线翻译。
fn translate_selection_text(
    translate_config: &TranslateConfig,
    text: &str,
    target: &str,
) -> Result<String, String> {
    let ai_translator = AiTranslator::new(translate_config.ai.clone());
    let request = TranslateRequest {
        text: text.to_string(),
        source_lang: "auto".into(),
        target_lang: target.to_string(),
    };
    let web_translator = FreeWebTranslator::new(translate_config.free_priority);
    let translated = match translate_config.engine {
        TranslateEngineKind::Ai => ai_translator.translate(&request),
        TranslateEngineKind::Free => web_translator.translate(&request),
        TranslateEngineKind::Auto => {
            if ai_translator.is_available() {
                match ai_translator.translate(&request) {
                    Ok(result) => Ok(result),
                    Err(_) => web_translator.translate(&request),
                }
            } else {
                web_translator.translate(&request)
            }
        }
    };
    translated.map_err(|e| e.to_string())
}

fn render_sel_trans_win(st: &mut SelectionTranslateState, hdc: HDC) {
    let w = st.width;
    let h = st.height;
    if w <= 0 || h <= 0 {
        return;
    }
    let need = (w as usize) * (h as usize) * 4;
    if st.bgra.len() != need {
        st.bgra.resize(need, 0);
    }
    let pt = PanelTheme::for_scale(st.scale);
    let s = pt.scale;
    let footer_h = sel_footer_height(s);
    let pad = (16.0 * s).round() as i32;
    let hdr_h = sel_card_header_height(s);
    let inner_pad = (12.0 * s).round() as i32;
    let cards = compute_sel_cards_layout(w, h, s);
    let footer = compute_sel_footer_layout(w, h, s, pt.btn_h);
    st.btns.clear();
    let mut texts = Vec::with_capacity(24);

    let trans_title = sel_trans_card_title(&st.target_lang);
    let has_source = !st.source_text.trim().is_empty();
    let can_copy_trans = !st.translated_text.trim().is_empty();

    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);
        surface.fill_rect(0, 0, w, h, PANEL_CANVAS_BG);
        draw_panel_card(&mut surface, cards.source, pt);
        draw_panel_card(&mut surface, cards.translation, pt);
        for card in [cards.source, cards.translation] {
            surface.fill_rect(
                card.x + inner_pad,
                card.y + hdr_h,
                (card.width as i32 - inner_pad * 2).max(20),
                1,
                TOOLBAR_BORDER,
            );
        }
        texts.push(TextRun {
            x: cards.source.x + inner_pad,
            y: cards.source.y,
            width: (cards.source.width as i32 - inner_pad * 2).max(60),
            height: hdr_h,
            text: "原文".into(),
            style: TextStyle::UiBodySemibold,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
        texts.push(TextRun {
            x: cards.translation.x + inner_pad,
            y: cards.translation.y,
            width: (cards.translation.width as i32 - inner_pad * 2).max(60),
            height: hdr_h,
            text: trans_title,
            style: TextStyle::UiBodySemibold,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });

        let buttons: [(SelBtnId, PhysicalRect, &str, ButtonVariant, bool); 4] = [
            (
                SelBtnId::CopyTranslation,
                footer.copy_translation,
                "复制译文",
                ButtonVariant::Primary,
                can_copy_trans,
            ),
            (
                SelBtnId::CopySource,
                footer.copy_source,
                "复制原文",
                ButtonVariant::Secondary,
                has_source,
            ),
            (
                SelBtnId::Retry,
                footer.retry,
                "重试",
                ButtonVariant::Secondary,
                has_source && !st.trans_loading,
            ),
            (
                SelBtnId::Close,
                footer.close,
                "关闭",
                ButtonVariant::Secondary,
                true,
            ),
        ];
        for (id, rect, label, variant, enabled) in buttons {
            draw_modern_button(
                &mut surface,
                rect,
                label,
                ButtonStyle {
                    variant,
                    hovered: enabled && st.hovered_btn == Some(id),
                    disabled: !enabled,
                },
                pt,
                &mut texts,
            );
            st.btns.push(SelBtnHit { id, rect });
        }

        let bottom_y = h - footer_h;
        let (kind, status) = sel_trans_status(
            st.trans_loading,
            st.trans_error.is_some(),
            st.translated_text.trim().is_empty(),
        );
        let color = match kind {
            SelStatusKind::Error => DANGER,
            SelStatusKind::Done => SUCCESS_TEXT,
            SelStatusKind::Loading | SelStatusKind::Idle => TEXT_HINT,
        };
        texts.push(TextRun {
            x: pad,
            y: bottom_y,
            width: (footer.copy_translation.x - pad - (12.0 * s).round() as i32).max(60),
            height: footer_h,
            text: status.into(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color,
        });
    }

    blit_surface_with_overlay(hdc, w, h, &st.bgra, &st.fonts, &texts, |_, _| {});
}

unsafe extern "system" fn sel_trans_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SelectionTranslateState;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut _);
            SetBkColor(hdc, COLORREF(0x00FF_FFFF));
            SetTextColor(hdc, COLORREF(0x0029_231F));
            LRESULT(GetStockObject(WHITE_BRUSH).0 as isize)
        }
        WM_GETMINMAXINFO => {
            if !ptr.is_null() {
                let st = &*ptr;
                let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize.x = (520.0 * st.scale).round() as i32;
                mmi.ptMinTrackSize.y = (340.0 * st.scale).round() as i32;
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let nw = (lparam.0 & 0xFFFF) as i16 as i32;
                let nh = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if nw > 0 && nh > 0 {
                    st.width = nw;
                    st.height = nh;
                    st.sync_edits();
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_SEL_TRANS_READY => {
            if lparam.0 != 0 {
                let payload = Box::from_raw(lparam.0 as *mut SelTransPayload);
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    // 更新原文或重试后旧请求的结果直接丢弃。
                    if payload.seq == st.trans_request_seq {
                        st.trans_loading = false;
                        match payload.result {
                            Ok(text) => {
                                st.translated_text = text;
                                st.trans_error = None;
                            }
                            Err(err) => {
                                st.translated_text.clear();
                                st.trans_error = Some(err);
                            }
                        }
                        let display = sel_trans_display_text(
                            false,
                            st.trans_error.as_deref(),
                            &st.translated_text,
                        );
                        let _ = SetWindowTextW(st.trans_edit, &HSTRING::from(display));
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SEL_TRANS_TEXT => {
            if lparam.0 != 0 {
                let new_text = Box::from_raw(lparam.0 as *mut String);
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    st.source_text = new_text.trim().to_string();
                    let src_display = to_crlf(&st.source_text);
                    let _ = SetWindowTextW(st.source_edit, &HSTRING::from(src_display));
                    trigger_sel_translation(hwnd, st);
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !ptr.is_null() {
                render_sel_trans_win(&mut *ptr, hdc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let pt = mouse_point(lparam);
                if !st.tracking {
                    track_mouse_leave(hwnd);
                    st.tracking = true;
                }
                let next_btn = st.btns.iter().find(|b| b.rect.contains(pt)).map(|b| b.id);
                if next_btn != st.hovered_btn {
                    let prev_btn = st.hovered_btn;
                    st.hovered_btn = next_btn;
                    for target_id in [prev_btn, next_btn].into_iter().flatten() {
                        if let Some(hit) = st.btns.iter().find(|b| b.id == target_id) {
                            let rc = RECT {
                                left: hit.rect.x - 2,
                                top: hit.rect.y - 2,
                                right: hit.rect.right() + 2,
                                bottom: hit.rect.bottom() + 2,
                            };
                            let _ = InvalidateRect(hwnd, Some(&rc), false);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                st.tracking = false;
                if let Some(btn_id) = st.hovered_btn.take() {
                    if let Some(hit) = st.btns.iter().find(|b| b.id == btn_id) {
                        let rc = RECT {
                            left: hit.rect.x - 2,
                            top: hit.rect.y - 2,
                            right: hit.rect.right() + 2,
                            bottom: hit.rect.bottom() + 2,
                        };
                        let _ = InvalidateRect(hwnd, Some(&rc), false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_test = (lparam.0 & 0xFFFF) as u32;
            if !ptr.is_null() && wparam.0 == hwnd.0 as usize && hit_test == HTCLIENT {
                let st = &*ptr;
                let kind = if st.hovered_btn.is_some() {
                    CursorKind::Hand
                } else {
                    CursorKind::Arrow
                };
                if apply_cursor(kind) {
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let pt = mouse_point(lparam);
                if let Some(btn) = st.btns.iter().find(|b| b.rect.contains(pt)).map(|b| b.id) {
                    match btn {
                        SelBtnId::CopyTranslation => {
                            if !st.translated_text.trim().is_empty()
                                && write_text_to_clipboard(&st.translated_text).is_ok()
                            {
                                show_message_for_window(
                                    hwnd,
                                    "已复制译文".into(),
                                    ToastTone::Success,
                                );
                            }
                        }
                        SelBtnId::CopySource => {
                            if !st.source_text.trim().is_empty()
                                && write_text_to_clipboard(&st.source_text).is_ok()
                            {
                                show_message_for_window(
                                    hwnd,
                                    "已复制原文".into(),
                                    ToastTone::Success,
                                );
                            }
                        }
                        SelBtnId::Retry => {
                            trigger_sel_translation(hwnd, st);
                        }
                        SelBtnId::Close => {
                            let _ = DestroyWindow(hwnd);
                            return LRESULT(0);
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if !ptr.is_null() {
                let st = Box::from_raw(ptr);
                let _ = DeleteObject(st.edit_font);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                ACTIVE_TRANSLATE_COUNT.fetch_sub(1, Ordering::Relaxed);
                let _ = SEL_TRANS_HWND.compare_exchange(
                    hwnd.0 as isize,
                    0,
                    Ordering::Release,
                    Ordering::Relaxed,
                );
                crate::memory::reclaim_after_transient_close();
            }
            // 划词翻译线程的消息循环随窗口销毁退出。
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 打开「左：原图划选复制 / 右：原文与译文对照栏」双栏交互浮窗。
pub fn spawn_translate_window(
    frame: CapturedFrame,
    ocr_config: OcrConfig,
    translate_config: TranslateConfig,
    mode: TranslateWindowMode,
) -> Result<(), PlatformError> {
    spawn_window(
        frame,
        ocr_config,
        translate_config,
        mode,
        OcrAutoAction::None,
    )
}

/// 打开 OCR 文字提取窗口，识别成功后按 `auto_action` 自动复制或复制并关窗。
/// 空结果或识别失败时不写剪贴板、不关窗。
pub fn spawn_ocr_window(
    frame: CapturedFrame,
    ocr_config: OcrConfig,
    translate_config: TranslateConfig,
    auto_action: OcrAutoAction,
) -> Result<(), PlatformError> {
    spawn_window(
        frame,
        ocr_config,
        translate_config,
        TranslateWindowMode::TextExtract,
        auto_action,
    )
}

fn spawn_window(
    frame: CapturedFrame,
    ocr_config: OcrConfig,
    translate_config: TranslateConfig,
    mode: TranslateWindowMode,
    ocr_auto_action: OcrAutoAction,
) -> Result<(), PlatformError> {
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let class_name = w!("PureShot.TranslateWindow");

    REGISTER_CLASS.call_once(|| unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(translate_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);
    });

    let sx = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sy = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let scale = window_scale_factor(HWND::default());
    let footer_h = footer_height(scale);
    let compare_w = (330.0 * scale).round() as i32;
    let pad = (20.0 * scale).round() as i32;
    let max_w = ((sx as f32 * 0.86).round() as i32).max(760);
    let max_h = ((sy as f32 * 0.82).round() as i32).max(460);
    let min_w = (820.0 * scale).round() as i32;
    let min_h = (480.0 * scale).round() as i32;

    let want_w = (frame.width() as i32 + compare_w + pad * 2 + 24).clamp(min_w, max_w);
    let want_h = (frame.height() as i32 + pad * 2 + footer_h + 44).clamp(min_h, max_h);
    let x = ((sx - want_w) / 2).max(16);
    let y = ((sy - want_h) / 2).max(16);

    let window_title: HSTRING = match mode {
        TranslateWindowMode::Translate => "PureShot 文字翻译 · OCR 识别中...".into(),
        TranslateWindowMode::TextExtract => "PureShot 文字提取 · OCR 识别中...".into(),
    };
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            class_name,
            PCWSTR(window_title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE,
            x,
            y,
            want_w,
            want_h,
            None,
            None,
            hinstance,
            None,
        )?
    };
    apply_window_app_icon(hwnd);

    let scale = window_scale_factor(hwnd);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let cw = (rc.right - rc.left).max(1);
    let ch = (rc.bottom - rc.top).max(1);

    let edit_font = unsafe {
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
    let edit_style = WS_CHILD
        | WS_VISIBLE
        | WS_VSCROLL
        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
            (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
        );

    let (source_edit, trans_edit) = unsafe {
        let e1 = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            w!("正在识别图中文字..."),
            edit_style,
            0,
            0,
            100,
            100,
            hwnd,
            None,
            hinstance,
            None,
        )?;
        let e2 = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            w!("等待翻译..."),
            edit_style,
            0,
            0,
            100,
            100,
            hwnd,
            None,
            hinstance,
            None,
        )?;
        SendMessageW(e1, WM_SETFONT, WPARAM(edit_font.0 as usize), LPARAM(1));
        SendMessageW(e2, WM_SETFONT, WPARAM(edit_font.0 as usize), LPARAM(1));
        (e1, e2)
    };

    let frame_for_ocr = frame.clone();
    let ocr_config_for_thread = ocr_config.clone();
    // 「翻译」入口默认展开译文对照并原位覆盖；「文字提取」入口只展示识别原文。
    let (show_translation_pane, show_translation_overlay) = match mode {
        TranslateWindowMode::Translate => (true, true),
        TranslateWindowMode::TextExtract => (false, false),
    };
    let state = Box::new(TranslateWinState {
        mode,
        ocr_auto_action,
        scale,
        width: cw,
        height: ch,
        fonts: FontSet::new(scale),
        edit_font,
        source_edit,
        trans_edit,
        bgra: vec![0u8; (cw as usize) * (ch as usize) * 4],
        frame,
        translate_config,
        img_rect: PhysicalRect::default(),
        provider: String::new(),
        ocr_loading: true,
        trans_loading: false,
        ocr_error: None,
        lines: Vec::new(),
        words: Vec::new(),
        selected_words: Vec::new(),
        drag_anchor: None,
        drag_current: None,
        hovered_word: None,
        hovered_btn: None,
        tracking: false,
        show_compare_pane: true,
        show_translation_pane,
        show_translation_overlay,
        source_full_text: String::new(),
        paragraphs: Vec::new(),
        full_translated: String::new(),
        paragraph_translations: Vec::new(),
        translated_frame: None,
        translation_error: None,
        btns: Vec::with_capacity(8),
        lang_menu_open: false,
        lang_scroll: 0,
        lang_menu: None,
        lang_hits: Vec::new(),
        hovered_lang: None,
        trans_request_seq: 0,
        convert_format: None,
        convert_cache: None,
        convert_loading: false,
        convert_error: None,
        convert_seq: 0,
        status_error: None,
    });
    state.sync_compare_edits();

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        ACTIVE_TRANSLATE_COUNT.fetch_add(1, Ordering::Relaxed);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = InvalidateRect(hwnd, None, false);
    }

    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let ocr = OcrManager::new(ocr_config_for_thread);
        let configured_name = ocr.active_engine().name().to_string();
        match ocr.recognize_with_provider(&frame_for_ocr) {
            Ok((res, used_provider)) => {
                let payload = Box::into_raw(Box::new(OcrPayload {
                    provider: used_provider,
                    result: Ok(res),
                }));
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut _),
                        WM_OCR_DONE,
                        WPARAM(0),
                        LPARAM(payload as isize),
                    );
                }
            }
            Err(e) => {
                let payload = Box::into_raw(Box::new(OcrPayload {
                    provider: configured_name,
                    result: Err(e.to_string()),
                }));
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut _),
                        WM_OCR_DONE,
                        WPARAM(0),
                        LPARAM(payload as isize),
                    );
                }
            }
        }
    });

    Ok(())
}

/// 读取当前配置（以复制时最新配置为准）并整理 OCR 原文；显示保持原文不变。
fn format_source_text(text: &str, formatting: &str, punctuation: &str) -> String {
    format_ocr_text(
        text,
        OcrFormatting::from_key(formatting),
        OcrPunctuation::from_key(punctuation),
    )
}

/// 复制/导出 OCR 原文时按配置整理文本。
fn format_source_text_for_copy(text: &str) -> String {
    let cfg = AppConfig::load();
    format_source_text(text, &cfg.ocr_formatting, &cfg.ocr_punctuation)
}

/// 单窗口 AI 转换缓存键匹配：格式、模型、prompt 版本均一致才命中。
fn convert_cache_matches(
    cache: Option<&ConvertCache>,
    format: AiConvertFormat,
    model: &str,
    prompt_version: &str,
) -> bool {
    cache.is_some_and(|c| {
        c.format == format && c.model == model.trim() && c.prompt_version == prompt_version.trim()
    })
}

/// 当前是否展示转换结果的纯判定：未在加载翻译/转换，且缓存与当前格式及 prompt 版本一致。
fn convert_view_active(
    convert_format: Option<AiConvertFormat>,
    convert_loading: bool,
    trans_loading: bool,
    cache: Option<&ConvertCache>,
) -> bool {
    if convert_loading || trans_loading {
        return false;
    }
    let Some(format) = convert_format else {
        return false;
    };
    cache.is_some_and(|c| c.format == format && c.prompt_version == format.prompt_version())
}

/// 处理 AI 转换结果：成功时 trim 并生成缓存与 CRLF 展示文本，空内容按错误处理。
fn finalize_convert_result(
    format: AiConvertFormat,
    model: &str,
    prompt_version: &'static str,
    result: Result<String, String>,
) -> Result<(ConvertCache, String), String> {
    let raw = result?;
    let text = raw.trim().to_string();
    if text.is_empty() {
        return Err("AI 转换未返回有效内容".to_string());
    }
    let display = to_crlf(&text);
    let cache = ConvertCache {
        format,
        model: model.trim().to_string(),
        prompt_version,
        text,
    };
    Ok((cache, display))
}

fn convert_format_label(format: AiConvertFormat) -> &'static str {
    match format {
        AiConvertFormat::Markdown => "Markdown",
        AiConvertFormat::Html => "HTML",
    }
}

fn translation_error_hint(err: &str) -> String {
    format!(
        "翻译失败：{err}\r\n\r\n排查建议：\r\n\
         1. 在线免 Key 翻译（Google）在部分网络会被限流，建议优先配置 AI 翻译\r\n\
         2. 「设置中心 → 翻译」分页可独立配置 AI 翻译（无需与 OCR 共用接口），未配置时会使用免 Key 在线翻译\r\n\
         3. 检查网络代理，或更换可用的 AI 翻译服务"
    )
}

/// 退出 AI 转换视图并作废在途转换请求；保留 `convert_cache` 以便再次点击直接命中缓存。
fn clear_convert_view(st: &mut TranslateWinState) {
    st.convert_format = None;
    st.convert_loading = false;
    st.convert_error = None;
    st.status_error = None;
    st.convert_seq = st.convert_seq.wrapping_add(1);
}

/// 把译文卡片恢复为当前翻译状态对应的文本。
fn restore_translation_display(st: &mut TranslateWinState) {
    let display = st.translation_display_text();
    unsafe {
        let _ = SetWindowTextW(st.trans_edit, &HSTRING::from(display));
    }
}

/// 点击「AI 转 Markdown / HTML」：校验 AI 配置、命中缓存直接展示，否则后台请求并回传结果。
/// 不覆盖 OCR 原文（`source_full_text`/`words`/`source_edit` 保持不变）。
/// 转换成功后（含缓存命中）投递 `WM_SAVE_TEXT` 自动弹出保存对话框，提示另存为 `.md`/`.html`。
fn trigger_ai_convert(hwnd: HWND, st: &mut TranslateWinState, format: AiConvertFormat) {
    st.status_error = None;
    if st.frame.width() == 0 || st.frame.height() == 0 {
        st.convert_error = Some("截图区域为空，无法进行 AI 转换".to_string());
        return;
    }

    let cfg = AppConfig::load();
    let ai_cfg = cfg.to_ocr_config().ai_vision;
    let engine = AiVisionOcrEngine::new(ai_cfg.clone());
    if !engine.is_available() {
        st.convert_error = Some(AI_CONVERT_NOT_CONFIGURED.to_string());
        return;
    }

    let model = ai_cfg.model.trim().to_string();
    let prompt_version = format.prompt_version();
    if let Some(cached) = st
        .convert_cache
        .as_ref()
        .filter(|c| convert_cache_matches(Some(*c), format, &model, prompt_version))
        .map(|c| c.text.clone())
    {
        st.convert_format = Some(format);
        st.convert_loading = false;
        st.convert_error = None;
        show_message_for_window(hwnd, "已转换".into(), ToastTone::Success);
        st.selected_words.fill(false);
        st.show_compare_pane = true;
        st.show_translation_pane = true;
        st.show_translation_overlay = false;
        st.sync_compare_edits();
        unsafe {
            let _ = SetWindowTextW(st.trans_edit, &HSTRING::from(to_crlf(&cached)));
            // 缓存命中同样代表一次转换完成：直接提示保存；用户取消后保留转换结果视图。
            let _ = PostMessageW(hwnd, WM_SAVE_TEXT, WPARAM(0), LPARAM(0));
        }
        return;
    }

    st.convert_seq = st.convert_seq.wrapping_add(1);
    let seq = st.convert_seq;
    st.convert_loading = true;
    st.convert_error = None;
    st.convert_format = None;
    st.show_compare_pane = true;
    st.show_translation_pane = true;
    st.show_translation_overlay = false;
    st.sync_compare_edits();
    unsafe {
        let _ = SetWindowTextW(st.trans_edit, w!("正在使用 AI 转换..."));
    }

    let hwnd_raw = hwnd.0 as isize;
    let frame = st.frame.clone();
    std::thread::spawn(move || {
        let engine = AiVisionOcrEngine::new(ai_cfg);
        let result = engine
            .convert_frame(&frame, format)
            .map_err(|e| e.to_string());
        let payload = Box::into_raw(Box::new(ConvertPayload {
            seq,
            format,
            model,
            prompt_version,
            result,
        }));
        let posted = unsafe {
            PostMessageW(
                HWND(hwnd_raw as *mut _),
                WM_CONVERT_DONE,
                WPARAM(0),
                LPARAM(payload as isize),
            )
        };
        if posted.is_err() {
            // 窗口已销毁时回收尚未投递的载荷，避免跨线程内存泄漏。
            unsafe {
                drop(Box::from_raw(payload));
            }
        }
    });
}

/// 保存文本对话框的内容规格：标题、过滤器、默认扩展名、默认文件名前缀、待写内容与成功提示。
#[derive(Debug, Clone, PartialEq, Eq)]
struct SaveTextPayload {
    title: &'static str,
    filter: &'static str,
    def_ext: &'static str,
    name_prefix: &'static str,
    content: String,
    saved_toast: &'static str,
}

/// 转换视图下的保存规格：按格式另存 `.md`/`.html`，内容为转换结果原文（不渲染）。
fn convert_save_payload(format: AiConvertFormat, text: String) -> SaveTextPayload {
    let filter = match format {
        AiConvertFormat::Markdown => "Markdown (*.md)\0*.md\0所有文件 (*.*)\0*.*\0\0",
        AiConvertFormat::Html => "HTML (*.html)\0*.html\0所有文件 (*.*)\0*.*\0\0",
    };
    SaveTextPayload {
        title: "保存 AI 转换结果",
        filter,
        def_ext: format.extension(),
        name_prefix: "PureShot_Convert",
        content: text,
        saved_toast: "已保存转换结果",
    }
}

/// OCR 原文保存规格：整理后的文本导出为 `.txt`。
fn ocr_text_save_payload(text: String) -> SaveTextPayload {
    SaveTextPayload {
        title: "保存文本",
        filter: "文本文件 (*.txt)\0*.txt\0所有文件 (*.*)\0*.*\0\0",
        def_ext: "txt",
        name_prefix: "PureShot_OCR",
        content: text,
        saved_toast: "已保存文本",
    }
}

/// 保存对话框默认文件名：`<prefix>_<时间戳>.<扩展名>`。
fn default_save_filename(name_prefix: &str, def_ext: &str, stamp: &str) -> String {
    format!("{name_prefix}_{stamp}.{def_ext}")
}

/// 保存文本按钮：正在查看转换结果时另存 .md/.html，否则导出格式化后的 OCR 原文（选区优先）为 .txt。
/// 转换完成后也会自动经 `WM_SAVE_TEXT` 触发本函数弹出保存对话框。
///
/// 由 `WM_SAVE_TEXT` 消息触发；模态保存对话框期间不持有 `&mut TranslateWinState`，避免窗口重入。
fn save_text_with_dialog(hwnd: HWND, ptr: *mut TranslateWinState) {
    if ptr.is_null() {
        return;
    }
    // 先在短借用内确定保存内容与默认文件名，再释放状态引用。
    let payload = {
        let st = unsafe { &mut *ptr };
        st.status_error = None;
        st.convert_error = None;
        let viewing = st.viewing_convert();
        if let Some(format) = st.convert_format.filter(|_| viewing) {
            let Some(text) = st
                .convert_cache
                .as_ref()
                .filter(|c| c.format == format)
                .map(|c| c.text.clone())
            else {
                return;
            };
            convert_save_payload(format, text)
        } else {
            let raw = if st.has_selection() {
                st.selected_text()
            } else {
                st.source_full_text.clone()
            };
            let text = format_source_text_for_copy(&raw);
            if text.trim().is_empty() {
                st.status_error = Some("没有可保存的文本".to_string());
                return;
            }
            ocr_text_save_payload(text)
        }
    };

    let default_name = default_save_filename(
        payload.name_prefix,
        payload.def_ext,
        &local_datetime_stamp(),
    );
    let save_dir = AppConfig::load().save_dir;
    let initial_dir = (!save_dir.trim().is_empty()).then(|| Path::new(save_dir.trim()));
    let Some(dest) = save_file_dialog(
        hwnd,
        payload.title,
        payload.filter,
        payload.def_ext,
        &default_name,
        initial_dir,
    ) else {
        return;
    };
    let write_result = std::fs::write(&dest, payload.content);
    let st = unsafe { &mut *ptr };
    match write_result {
        Ok(()) => show_message_for_window(hwnd, payload.saved_toast.into(), ToastTone::Success),
        Err(err) => {
            st.status_error = Some(format!("保存失败：{err}"));
        }
    }
}

/// 按需启动后台翻译（仅当用户主动点击「显示译文」或「译文覆盖」时触发）。
/// `force` 用于切换目标语言后重译：即使上一轮已完成或仍在请求，也发起新请求并用序号丢弃旧结果。
fn trigger_translation_if_needed(hwnd: HWND, st: &mut TranslateWinState, force: bool) {
    if st.source_full_text.trim().is_empty() {
        return;
    }
    if st.trans_loading && !force {
        return;
    }
    // 成功翻译后不再重复请求；失败时允许重试。
    let finished = st.translation_error.is_none() && !st.full_translated.is_empty();
    if finished && !force {
        return;
    }

    // 翻译结果将接管译文卡片，退出 AI 转换视图并作废在途转换请求。
    clear_convert_view(st);
    st.trans_request_seq = st.trans_request_seq.wrapping_add(1);
    let request_seq = st.trans_request_seq;
    st.trans_loading = true;
    st.translation_error = None;
    st.full_translated.clear();
    st.paragraph_translations.clear();
    st.translated_frame = None;
    unsafe {
        let _ = SetWindowTextW(st.trans_edit, w!("正在翻译..."));
    }

    let hwnd_raw = hwnd.0 as isize;
    let translate_config = st.translate_config.clone();
    let frame = st.frame.clone();
    let full_text = st.source_full_text.clone();
    let line_texts: Vec<String> = st.lines.iter().map(|l| l.text.clone()).collect();
    let paragraph_texts: Vec<String> = st.paragraphs.iter().map(|p| p.text.clone()).collect();
    let paragraph_layout: Vec<(PhysicalRect, u32, bool)> = st
        .paragraphs
        .iter()
        .map(|p| (p.bounds, p.line_height, p.centered))
        .collect();
    let paragraph_line_indices: Vec<Vec<usize>> = st
        .paragraphs
        .iter()
        .map(|p| p.line_indices.clone())
        .collect();

    std::thread::spawn(move || {
        let ai_translator = AiTranslator::new(translate_config.ai.clone());
        let target =
            if translate_config.target_lang.is_empty() || translate_config.target_lang == "auto" {
                auto_target_lang(&full_text).to_string()
            } else {
                translate_config.target_lang.clone()
            };
        let req = TranslateRequest {
            text: full_text,
            source_lang: "auto".into(),
            target_lang: target.clone(),
        };
        let web_translator = FreeWebTranslator::new(translate_config.free_priority);
        let mut engine_is_ai = false;
        let translated = match translate_config.engine {
            TranslateEngineKind::Ai => ai_translator
                .translate(&req)
                .inspect(|_| engine_is_ai = true),
            TranslateEngineKind::Free => web_translator.translate(&req),
            TranslateEngineKind::Auto => {
                if ai_translator.is_available() {
                    match ai_translator.translate(&req) {
                        Ok(text) => {
                            engine_is_ai = true;
                            Ok(text)
                        }
                        Err(_) => web_translator.translate(&req),
                    }
                } else {
                    web_translator.translate(&req)
                }
            }
        };
        let (full_translated, error) = match translated {
            Ok(text) => (text, None),
            Err(e) => (String::new(), Some(e.to_string())),
        };

        let mut line_translations: Vec<String> =
            full_translated.lines().map(ToOwned::to_owned).collect();
        if error.is_none()
            && !engine_is_ai
            && line_translations.len() != line_texts.len()
            && line_texts.len() <= 16
        {
            line_translations = line_texts
                .iter()
                .map(|lt| {
                    web_translator
                        .translate(&TranslateRequest {
                            text: lt.clone(),
                            source_lang: "auto".into(),
                            target_lang: target.clone(),
                        })
                        .unwrap_or_else(|_| lt.clone())
                })
                .collect();
        }

        let mut paragraph_translations = if error.is_none() {
            translate_paragraphs_for_overlay(
                &ai_translator,
                &web_translator,
                &paragraph_texts,
                &target,
                engine_is_ai,
            )
        } else {
            Vec::new()
        };
        // 兜底：全文译文保持逐行对应时，按段落包含的行拼出段落译文。
        if paragraph_translations.len() != paragraph_texts.len() {
            paragraph_translations = paragraphs_from_lines(
                &paragraph_line_indices,
                &line_translations,
                line_texts.len(),
            );
        }

        let translated_frame = if paragraph_translations.len() == paragraph_layout.len()
            && paragraph_translations.iter().any(|t| !t.trim().is_empty())
        {
            let paras: Vec<InplaceParagraph<'_>> = paragraph_layout
                .iter()
                .zip(&paragraph_translations)
                .map(
                    |((bounds, line_height, centered), translation)| InplaceParagraph {
                        bounds: *bounds,
                        line_height: *line_height,
                        centered: *centered,
                        translation: translation.as_str(),
                    },
                )
                .collect();
            Some(compose_translated_frame(&frame, &paras))
        } else {
            None
        };

        let tp = Box::into_raw(Box::new(TransPayload {
            seq: request_seq,
            full_translated,
            paragraph_translations,
            translated_frame,
            error,
        }));
        let posted = unsafe {
            PostMessageW(
                HWND(hwnd_raw as *mut _),
                WM_TRANS_READY,
                WPARAM(0),
                LPARAM(tp as isize),
            )
        };
        if posted.is_err() {
            // 窗口已销毁时回收尚未投递的载荷，避免跨线程内存泄漏。
            unsafe {
                drop(Box::from_raw(tp));
            }
        }
    });
}

/// 为原位覆盖获取逐段译文：AI 优先合并请求，免 Key 引擎逐段翻译。
fn translate_paragraphs_for_overlay(
    ai: &AiTranslator,
    web: &FreeWebTranslator,
    texts: &[String],
    target: &str,
    engine_is_ai: bool,
) -> Vec<String> {
    if texts.is_empty() {
        return Vec::new();
    }
    if engine_is_ai && ai.is_available() {
        if let Ok(parts) = ai.translate_paragraphs(texts, "auto", target) {
            if parts.len() == texts.len() {
                return parts;
            }
        }
        // AI 全文翻译成功后段落合并仍失败时，直接交由逐行译文兜底，
        // 避免继续逐段发起网络请求拖慢窗口。
        return Vec::new();
    }

    // 免 Key 引擎没有段落语义，逐段翻译以保证段落对应；限制请求数避免长文本拖慢。
    let limit = texts.len().min(12);
    let mut out: Vec<String> = texts
        .iter()
        .take(limit)
        .map(|text| {
            web.translate(&TranslateRequest {
                text: text.clone(),
                source_lang: "auto".into(),
                target_lang: target.into(),
            })
            .unwrap_or_else(|_| text.clone())
        })
        .collect();
    out.extend(texts.iter().skip(limit).cloned());
    out
}

/// 用逐行译文为每个段落拼出译文，作为段落翻译失败时的兜底。
fn paragraphs_from_lines(
    paragraph_line_indices: &[Vec<usize>],
    line_translations: &[String],
    line_count: usize,
) -> Vec<String> {
    if line_translations.len() != line_count {
        return Vec::new();
    }
    paragraph_line_indices
        .iter()
        .map(|indices| {
            let mut out = String::new();
            for &idx in indices {
                if let Some(text) = line_translations.get(idx) {
                    append_translated_line(&mut out, text.trim());
                }
            }
            out
        })
        .collect()
}

fn append_translated_line(out: &mut String, next: &str) {
    if next.is_empty() {
        return;
    }
    let prev_last = out.chars().last();
    let next_first = next.chars().next();
    if prev_last.is_some_and(|c| c.is_ascii_alphanumeric())
        && next_first.is_some_and(|c| c.is_ascii_alphanumeric())
    {
        out.push(' ');
    }
    out.push_str(next);
}

fn blit_scaled_frame(
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
    frame: &CapturedFrame,
    rc: PhysicalRect,
) {
    let sw = frame.width() as usize;
    let sh = frame.height() as usize;
    let dw = rc.width as usize;
    let dh = rc.height as usize;
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    for y in 0..dh {
        let py = rc.y + y as i32;
        if py < 0 || py >= dst_h as i32 {
            continue;
        }
        let sy = (y * sh / dh).min(sh - 1);
        let src_row = sy * sw * 4;
        let dst_row = py as usize * dst_w * 4;
        for x in 0..dw {
            let px = rc.x + x as i32;
            if px < 0 || px >= dst_w as i32 {
                continue;
            }
            let sx = (x * sw / dw).min(sw - 1);
            let s_off = src_row + sx * 4;
            let d_off = dst_row + px as usize * 4;
            dst[d_off] = frame.bgra[s_off];
            dst[d_off + 1] = frame.bgra[s_off + 1];
            dst[d_off + 2] = frame.bgra[s_off + 2];
            dst[d_off + 3] = 255;
        }
    }
}

fn draw_lang_menu_overlay(
    surface: &mut Surface<'_>,
    texts: &mut Vec<TextRun>,
    layout: &LangMenuLayout,
    current_lang: &str,
    hovered: Option<usize>,
    pt: PanelTheme,
) {
    let s = pt.scale;
    let panel = layout.panel;
    surface.draw_soft_shadow(panel, 10.0 * s, (3.0 * s).round() as i32);
    surface.fill_rounded_rect(panel, pt.card_radius, WHITE);
    surface.stroke_rounded_rect(panel, pt.card_radius, 1.0, TOOLBAR_BORDER);

    let max_scroll = layout.max_scroll();
    let scrollbar_w = ((3.0 * s).round() as i32).max(1);
    let scrollbar_x = panel.right() - (8.0 * s).round() as i32 - scrollbar_w;
    if max_scroll > 0 {
        let track_y = panel.y + layout.pad_v;
        let track_h = (panel.height as i32 - layout.pad_v * 2).max(1);
        surface.fill_rounded_rect(
            PhysicalRect::new(scrollbar_x, track_y, scrollbar_w as u32, track_h as u32),
            scrollbar_w as f32 * 0.5,
            TOOLBAR_HOVER,
        );
        let min_thumb = (18.0 * s).round() as i32;
        let thumb_h = (track_h * layout.visible_rows as i32 / layout.item_count.max(1) as i32)
            .clamp(min_thumb, track_h);
        let thumb_y = track_y + (track_h - thumb_h) * layout.scroll as i32 / max_scroll as i32;
        surface.fill_rounded_rect(
            PhysicalRect::new(
                scrollbar_x,
                thumb_y,
                scrollbar_w as u32,
                thumb_h.max(1) as u32,
            ),
            scrollbar_w as f32 * 0.5,
            TOOLBAR_GRIP,
        );
    }

    for row in 0..layout.visible_rows {
        let index = layout.scroll + row;
        let Some(&(code, name)) = TARGET_LANG_OPTIONS.get(index) else {
            continue;
        };
        let rc = layout.item_rect(row);
        let selected = code == current_lang;
        if selected {
            surface.fill_rounded_rect(rc, 6.0 * s, TOOLBAR_ACTIVE);
        } else if hovered == Some(index) {
            surface.fill_rounded_rect(rc, 6.0 * s, TOOLBAR_HOVER);
        }
        let mut text_w = (rc.width as i32 - (16.0 * s).round() as i32).max(20);
        if max_scroll > 0 {
            text_w = (text_w - scrollbar_w - (6.0 * s).round() as i32).max(20);
        }
        texts.push(TextRun {
            x: rc.x + (8.0 * s).round() as i32,
            y: rc.y,
            width: text_w,
            height: rc.height as i32,
            text: name.into(),
            style: if selected {
                TextStyle::UiBodySemibold
            } else {
                TextStyle::UiBody
            },
            align: TextAlign::LeftEllipsis,
            color: if selected { ACCENT } else { TOOLBAR_ICON },
        });
    }
}

fn render_translate_win(st: &mut TranslateWinState, hdc: HDC) {
    let w = st.width;
    let h = st.height;
    if w <= 0 || h <= 0 {
        return;
    }
    let need = (w as usize) * (h as usize) * 4;
    if st.bgra.len() != need {
        st.bgra.resize(need, 0);
    }

    let pt = PanelTheme::for_scale(st.scale);
    let s = pt.scale;
    let footer_h = footer_height(s);
    let bottom_band_h = footer_bottom_band_height(s);
    let pad = (16.0 * s).round() as i32;
    let compare_layout = st.compute_compare_layout();
    let left_area_w = compare_layout.map(|(px, _, _)| px).unwrap_or(w);
    let stage_w = (left_area_w - pad * 2).max(60);
    let stage_h = (h - footer_h - pad * 2).max(60);

    let fw = st.frame.width().max(1) as f32;
    let fh = st.frame.height().max(1) as f32;
    let ratio = (stage_w as f32 / fw).min(stage_h as f32 / fh).min(1.0);
    let draw_w = ((fw * ratio).round() as i32).max(1);
    let draw_h = ((fh * ratio).round() as i32).max(1);
    let img_x = pad + (stage_w - draw_w) / 2;
    let img_y = pad + (stage_h - draw_h) / 2;
    st.img_rect = PhysicalRect::new(img_x, img_y, draw_w as u32, draw_h as u32);

    st.btns.clear();
    let mut texts = Vec::with_capacity(40);

    // 底部按钮与目标语言浮层的几何在绘制前一次算定，供绘制与命中测试共用。
    let footer = compute_footer_layout(w, h, s, pt.btn_h);
    let lang_menu_layout = if st.lang_menu_open {
        let layout = compute_lang_menu_layout(
            footer.target_lang,
            w,
            s,
            st.lang_scroll,
            TARGET_LANG_OPTIONS.len(),
        );
        st.lang_scroll = layout.scroll;
        Some(layout)
    } else {
        None
    };
    st.lang_menu = lang_menu_layout;
    st.lang_hits.clear();
    if let Some(layout) = lang_menu_layout {
        for row in 0..layout.visible_rows {
            st.lang_hits
                .push((layout.scroll + row, layout.item_rect(row)));
        }
    }

    // 1. 铺底画布与左侧原图（译文覆盖开启时直接显示已合成的成品图）
    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);
        surface.fill_rect(0, 0, w, h, PANEL_CANVAS_BG);
        surface.draw_soft_shadow(st.img_rect, 6.0 * s, (3.0 * s).round() as i32);
    }
    if st.show_translation_overlay {
        if let Some(translated) = &st.translated_frame {
            blit_scaled_frame(
                &mut st.bgra,
                w as usize,
                h as usize,
                translated,
                st.img_rect,
            );
        } else {
            blit_scaled_frame(&mut st.bgra, w as usize, h as usize, &st.frame, st.img_rect);
        }
    } else {
        blit_scaled_frame(&mut st.bgra, w as usize, h as usize, &st.frame, st.img_rect);
    }

    // 2. 叠加原图文字选中高亮 / 右侧对照栏卡片 / 底部现代操作栏
    let img_rect = st.img_rect;
    let frame_w = st.frame.width();
    let frame_h = st.frame.height();
    let has_sel = st.has_selection();
    let convert_view = st.viewing_convert();
    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);
        surface.stroke_rounded_rect(img_rect, 2.0, 1.0, TOOLBAR_BORDER);

        // 译文覆盖开启且成品图已生成时，左图即译文成品图，不再叠加选字高亮。
        let overlay_ready = st.show_translation_overlay && st.translated_frame.is_some();
        if !overlay_ready {
            for (i, w_item) in st.words.iter().enumerate() {
                let cr = map_img_to_client(img_rect, frame_w, frame_h, w_item.img_bounds);
                let is_sel = st.selected_words.get(i).copied().unwrap_or(false);
                let is_hov = st.hovered_word == Some(i);
                if is_sel {
                    surface.fill_rounded_rect(
                        cr,
                        3.0 * s,
                        Rgba {
                            a: 0x62,
                            ..crate::theme::ACCENT
                        },
                    );
                } else if is_hov {
                    surface.fill_rounded_rect(
                        cr,
                        3.0 * s,
                        Rgba {
                            a: 0x22,
                            ..crate::theme::ACCENT
                        },
                    );
                    surface.stroke_rounded_rect(
                        cr,
                        3.0 * s,
                        1.0,
                        Rgba {
                            a: 0x88,
                            ..crate::theme::ACCENT
                        },
                    );
                }
            }
            if let (Some(a), Some(b)) = (st.drag_anchor, st.drag_current) {
                let drag_rc = PhysicalRect::from_points(a, b);
                if drag_rc.width > 3 || drag_rc.height > 3 {
                    surface.stroke_rounded_rect(drag_rc, 2.0, 1.0, ACCENT);
                }
            }
        }

        // 右侧「原文 / 译文对照栏」白色圆角卡片外框（译文默认不显示）
        if let Some((pane_x, card1, card2_opt)) = compare_layout {
            surface.fill_rect(pane_x, 0, 1, h - footer_h, TOOLBAR_BORDER);
            let hdr_h = (34.0 * s).round() as i32;
            let mini_w = (54.0 * s).round() as i32;
            let mini_h = (24.0 * s).round() as i32;

            let mut cards = vec![(
                card1,
                "识别原文",
                BtnId::CardCopySource,
                !st.source_full_text.trim().is_empty(),
            )];
            if let Some(card2) = card2_opt {
                let (title, enabled) = if convert_view {
                    ("转换结果", true)
                } else {
                    ("翻译结果", !st.full_translated.trim().is_empty())
                };
                cards.push((card2, title, BtnId::CardCopyTrans, enabled));
            }
            for (card, title, btn_id, enabled) in cards {
                draw_panel_card(&mut surface, card, pt);
                surface.fill_rect(
                    card.x + (10.0 * s).round() as i32,
                    card.y + hdr_h,
                    (card.width as i32 - (20.0 * s).round() as i32).max(20),
                    1,
                    TOOLBAR_BORDER,
                );
                texts.push(TextRun {
                    x: card.x + (12.0 * s).round() as i32,
                    y: card.y,
                    width: (card.width as i32 - mini_w - (28.0 * s).round() as i32).max(60),
                    height: hdr_h,
                    text: title.into(),
                    style: TextStyle::UiBodySemibold,
                    align: TextAlign::Left,
                    color: TOOLBAR_ICON,
                });
                let brc = PhysicalRect::new(
                    card.right() - (10.0 * s).round() as i32 - mini_w,
                    card.y + (hdr_h - mini_h) / 2,
                    mini_w as u32,
                    mini_h as u32,
                );
                draw_modern_button(
                    &mut surface,
                    brc,
                    "复制",
                    ButtonStyle {
                        variant: ButtonVariant::Secondary,
                        hovered: st.hovered_btn == Some(btn_id),
                        disabled: !enabled,
                    },
                    pt,
                    &mut texts,
                );
                st.btns.push(BtnHit {
                    id: btn_id,
                    rect: brc,
                });
            }
        }

        // 底部统一白底操作栏
        let fy = h - footer_h;
        surface.fill_rect(0, fy, w, footer_h, WHITE);
        surface.fill_rect(0, fy, w, 1, TOOLBAR_BORDER);

        let has_words = !st.words.is_empty() || !st.source_full_text.trim().is_empty();
        let has_frame = frame_w > 0 && frame_h > 0;

        let copy_rc = footer.copy;
        let trans_rc = footer.translate;
        let ovl_rc = footer.overlay;
        let cmp_rc = footer.compare;
        let lang_rc = footer.target_lang;
        let conv_md_rc = footer.convert_md;
        let conv_html_rc = footer.convert_html;
        let save_rc = footer.save_text;

        let overlay_ready = st.show_translation_overlay && st.translated_frame.is_some();
        let copy_label = if overlay_ready {
            "复制译文图"
        } else if has_sel {
            "复制选中"
        } else if convert_view {
            "复制转换结果"
        } else {
            "复制全文"
        };
        let trans_label = if st.show_translation_pane {
            "隐藏译文"
        } else {
            "显示译文"
        };
        let ovl_label = if st.show_translation_overlay {
            "原图选字"
        } else {
            "译文覆盖"
        };
        let cmp_label = if st.show_compare_pane {
            "隐藏原文"
        } else {
            "显示原文"
        };

        draw_modern_button(
            &mut surface,
            copy_rc,
            copy_label,
            ButtonStyle {
                variant: ButtonVariant::Primary,
                hovered: st.hovered_btn == Some(BtnId::CopySelection),
                disabled: !has_words && !convert_view,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            trans_rc,
            trans_label,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered_btn == Some(BtnId::ToggleTranslate),
                disabled: !has_words,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            ovl_rc,
            ovl_label,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered_btn == Some(BtnId::ToggleOverlay),
                disabled: !has_words,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            cmp_rc,
            cmp_label,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered_btn == Some(BtnId::ToggleCompare),
                disabled: false,
            },
            pt,
            &mut texts,
        );
        let lang_label = target_lang_short_label(&st.translate_config.target_lang);
        draw_modern_button(
            &mut surface,
            lang_rc,
            &lang_label,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered_btn == Some(BtnId::TargetLang),
                disabled: false,
            },
            pt,
            &mut texts,
        );

        st.btns.push(BtnHit {
            id: BtnId::CopySelection,
            rect: copy_rc,
        });
        st.btns.push(BtnHit {
            id: BtnId::ToggleTranslate,
            rect: trans_rc,
        });
        st.btns.push(BtnHit {
            id: BtnId::ToggleOverlay,
            rect: ovl_rc,
        });
        st.btns.push(BtnHit {
            id: BtnId::ToggleCompare,
            rect: cmp_rc,
        });
        st.btns.push(BtnHit {
            id: BtnId::TargetLang,
            rect: lang_rc,
        });

        // 第二排：AI 转 Markdown / HTML 与保存文本
        let save_enabled = convert_view || has_words;
        draw_modern_button(
            &mut surface,
            conv_md_rc,
            "AI 转 Markdown",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered_btn == Some(BtnId::ConvertMarkdown),
                disabled: !has_frame,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            conv_html_rc,
            "AI 转 HTML",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered_btn == Some(BtnId::ConvertHtml),
                disabled: !has_frame,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            save_rc,
            "保存文本",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered_btn == Some(BtnId::SaveText),
                disabled: !save_enabled,
            },
            pt,
            &mut texts,
        );
        st.btns.push(BtnHit {
            id: BtnId::ConvertMarkdown,
            rect: conv_md_rc,
        });
        st.btns.push(BtnHit {
            id: BtnId::ConvertHtml,
            rect: conv_html_rc,
        });
        st.btns.push(BtnHit {
            id: BtnId::SaveText,
            rect: save_rc,
        });

        // 左侧状态 / 错误原因（位于下排区域，不与上排按钮重叠）
        let bottom_y = h - bottom_band_h;
        {
            let (status, color) = if st.ocr_loading {
                ("正在识别图中文字...".to_string(), TEXT_HINT)
            } else if st.convert_loading {
                ("正在使用 AI 转换...".to_string(), TEXT_HINT)
            } else if let Some(err) = &st.convert_error {
                (format!("AI 转换失败：{err}"), DANGER)
            } else if let Some(err) = &st.status_error {
                (err.clone(), DANGER)
            } else if convert_view {
                let label = st.convert_format.map(convert_format_label).unwrap_or("");
                (format!("已转换（{label}）· 可复制或保存"), TEXT_HINT)
            } else if let Some(err) = &st.ocr_error {
                (format!("识别失败：{err}"), DANGER)
            } else if st.lines.is_empty() {
                ("未在截图中识别到文字".to_string(), TEXT_HINT)
            } else if overlay_ready {
                let covered = st
                    .paragraph_translations
                    .iter()
                    .filter(|text| !text.trim().is_empty())
                    .count();
                (
                    format!("译文已原位覆盖 {covered} 段 · 可复制译文图"),
                    TEXT_HINT,
                )
            } else if st.show_translation_overlay && st.trans_loading {
                ("正在翻译并排版译文...".to_string(), TEXT_HINT)
            } else if st.show_translation_overlay && st.translation_error.is_some() {
                ("翻译失败，请检查翻译引擎配置".to_string(), DANGER)
            } else if st.show_translation_overlay
                && st.translated_frame.is_none()
                && !st.full_translated.trim().is_empty()
            {
                (
                    "译文已完成，但未能按段落排版，请查看右侧译文".to_string(),
                    DANGER,
                )
            } else {
                (
                    format!(
                        "已识别 {} 行 · 左侧原图拖拽划选或右侧直接复制",
                        st.lines.len()
                    ),
                    TEXT_HINT,
                )
            };
            texts.push(TextRun {
                x: pad,
                y: bottom_y,
                width: (copy_rc.x - pad - (12.0 * s).round() as i32).max(60),
                height: bottom_band_h,
                text: status,
                style: TextStyle::UiCaption,
                align: TextAlign::LeftEllipsis,
                color,
            });
        }
    }

    let menu_overlay = st.lang_menu.map(|layout| {
        (
            layout,
            normalize_target_lang(&st.translate_config.target_lang).to_string(),
            st.hovered_lang,
        )
    });
    blit_surface_with_overlay(
        hdc,
        w,
        h,
        &st.bgra,
        &st.fonts,
        &texts,
        move |surface, overlay_texts| {
            if let Some((layout, current_lang, hovered)) = menu_overlay {
                draw_lang_menu_overlay(surface, overlay_texts, &layout, &current_lang, hovered, pt);
            }
        },
    );
}

unsafe extern "system" fn translate_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TranslateWinState;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLORSTATIC => {
            // 让只读 EDIT 控件呈现纯白底色，无缝融入白色圆角对照卡片
            let hdc = HDC(wparam.0 as *mut _);
            SetBkColor(hdc, COLORREF(0x00FF_FFFF));
            SetTextColor(hdc, COLORREF(0x0029_231F));
            LRESULT(GetStockObject(WHITE_BRUSH).0 as isize)
        }
        WM_GETMINMAXINFO => {
            if !ptr.is_null() {
                let st = &*ptr;
                let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize.x = (660.0 * st.scale).round() as i32;
                mmi.ptMinTrackSize.y = (400.0 * st.scale).round() as i32;
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let nw = (lparam.0 & 0xFFFF) as i16 as i32;
                let nh = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if nw > 0 && nh > 0 {
                    st.width = nw;
                    st.height = nh;
                    // 浮层打开时 EDIT 保持隐藏，关闭浮层后再统一恢复。
                    if !st.lang_menu_open {
                        st.sync_compare_edits();
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_OCR_DONE => {
            let mut close_after_ocr = false;
            if lparam.0 != 0 {
                let payload = Box::from_raw(lparam.0 as *mut OcrPayload);
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    st.ocr_loading = false;
                    st.provider = payload.provider;
                    let window_title = match st.mode {
                        TranslateWindowMode::Translate => {
                            format!("PureShot 文字翻译 · {}", st.provider)
                        }
                        TranslateWindowMode::TextExtract => {
                            format!("PureShot 文字提取 · {}", st.provider)
                        }
                    };
                    let _ = SetWindowTextW(hwnd, &HSTRING::from(window_title));
                    match payload.result {
                        Ok(res) => {
                            st.words.clear();
                            for (line_idx, line) in res.lines.iter().enumerate() {
                                if !line.words.is_empty() {
                                    for w_item in &line.words {
                                        st.words.push(SelectableWord {
                                            line_idx,
                                            text: w_item.text.clone(),
                                            img_bounds: w_item.bounds,
                                        });
                                    }
                                } else if line.bounds.width > 0 && line.bounds.height > 0 {
                                    st.words.push(SelectableWord {
                                        line_idx,
                                        text: line.text.clone(),
                                        img_bounds: line.bounds,
                                    });
                                }
                            }
                            st.selected_words = vec![false; st.words.len()];
                            st.paragraphs = group_paragraphs(&res.lines);
                            st.source_full_text = res.full_text();
                            st.lines = res.lines;
                            st.ocr_error = None;
                            let src_display = if st.source_full_text.trim().is_empty() {
                                "未在选区内识别到文字。".to_string()
                            } else {
                                to_crlf(&st.source_full_text)
                            };
                            let _ = SetWindowTextW(st.source_edit, &HSTRING::from(src_display));
                            if st.source_full_text.trim().is_empty() {
                                // 用户可能在 OCR 完成前已触发 AI 转换，此时不要覆盖转换提示/结果。
                                if !st.viewing_convert() && !st.convert_loading {
                                    let _ = SetWindowTextW(
                                        st.trans_edit,
                                        w!("请尝试放大选区或选择更清晰的文字区域。"),
                                    );
                                }
                            } else if st.mode == TranslateWindowMode::Translate {
                                // 「翻译」入口直接进入译文对照与原位覆盖，无需再点一次翻译。
                                st.show_compare_pane = true;
                                st.show_translation_pane = true;
                                st.show_translation_overlay = true;
                                st.sync_compare_edits();
                                trigger_translation_if_needed(hwnd, st, false);
                            } else if st.ocr_auto_action != OcrAutoAction::None {
                                // OCR 热键自动动作：复制与「复制」按钮一致（已按配置整理）的文本；
                                // 写入失败时保留窗口，避免文本丢失。
                                let text = format_source_text_for_copy(&st.selected_text());
                                if let Some(action) =
                                    ocr_auto_action_for_text(st.ocr_auto_action, &text)
                                {
                                    if write_text_to_clipboard(&text).is_ok() {
                                        if action == OcrAutoAction::CopyClose {
                                            close_after_ocr = true;
                                        } else {
                                            show_message_for_window(
                                                hwnd,
                                                "已复制全部原文".into(),
                                                ToastTone::Success,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            clear_convert_view(st);
                            st.ocr_error = Some(e.clone());
                            let hint = format!(
                                "识别失败：{e}\r\n\r\n排查建议：\r\n1. 打开托盘「设置中心 → 文字识别」\r\n2. 勾选「自动回退 Windows OCR」、切换为 Windows 原生 OCR / AI 视觉模型 OCR，或选择「自动（AI 已配置时优先）」混合模式"
                            );
                            let _ = SetWindowTextW(st.source_edit, &HSTRING::from(hint));
                            let _ = SetWindowTextW(st.trans_edit, w!(""));
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            if close_after_ocr {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_TRANS_READY => {
            if lparam.0 != 0 {
                let tp = Box::from_raw(lparam.0 as *mut TransPayload);
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    // 切换语言后旧请求的结果直接丢弃，避免覆盖新语言的翻译状态。
                    if tp.seq == st.trans_request_seq {
                        // 翻译结果到达后退出 AI 转换视图并恢复译文显示。
                        clear_convert_view(st);
                        st.trans_loading = false;
                        st.full_translated = tp.full_translated;
                        st.paragraph_translations = tp.paragraph_translations;
                        st.translated_frame = tp.translated_frame;
                        st.translation_error = tp.error;
                        let display = if st.translation_error.is_none()
                            && st.full_translated.trim().is_empty()
                        {
                            "翻译结果为空。".to_string()
                        } else {
                            st.translation_display_text()
                        };
                        let _ = SetWindowTextW(st.trans_edit, &HSTRING::from(display));
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_CONVERT_DONE => {
            if lparam.0 != 0 {
                let payload = Box::from_raw(lparam.0 as *mut ConvertPayload);
                let ConvertPayload {
                    seq,
                    format,
                    model,
                    prompt_version,
                    result,
                } = *payload;
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    // 重新请求或退出转换视图后旧结果直接丢弃。
                    if seq == st.convert_seq {
                        st.convert_loading = false;
                        match finalize_convert_result(format, &model, prompt_version, result) {
                            Ok((cache, display)) => {
                                st.convert_cache = Some(cache);
                                st.convert_format = Some(format);
                                st.convert_error = None;
                                st.status_error = None;
                                show_message_for_window(hwnd, "已转换".into(), ToastTone::Success);
                                st.selected_words.fill(false);
                                st.show_compare_pane = true;
                                st.show_translation_pane = true;
                                st.show_translation_overlay = false;
                                st.sync_compare_edits();
                                let _ = SetWindowTextW(st.trans_edit, &HSTRING::from(display));
                                // 转换成功后直接弹出保存对话框提示另存为 .md/.html；
                                // 取消保存时保留转换结果视图，用户仍可复制或再点「保存文本」。
                                let _ = PostMessageW(hwnd, WM_SAVE_TEXT, WPARAM(0), LPARAM(0));
                            }
                            Err(err) => {
                                st.convert_format = None;
                                st.convert_error = Some(err.clone());
                                st.show_compare_pane = true;
                                st.show_translation_pane = true;
                                st.sync_compare_edits();
                                let _ = SetWindowTextW(
                                    st.trans_edit,
                                    &HSTRING::from(format!("AI 转换失败：{err}")),
                                );
                            }
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !ptr.is_null() {
                render_translate_win(&mut *ptr, hdc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SAVE_TEXT => {
            save_text_with_dialog(hwnd, ptr);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let pt = mouse_point(lparam);
                if !st.tracking {
                    track_mouse_leave(hwnd);
                    st.tracking = true;
                }
                if st.lang_menu_open {
                    let next_lang =
                        st.lang_menu
                            .as_ref()
                            .and_then(|layout| match hit_lang_menu(layout, pt) {
                                LangMenuHit::Item(index) => Some(index),
                                _ => None,
                            });
                    if next_lang != st.hovered_lang {
                        let prev_lang = st.hovered_lang;
                        st.hovered_lang = next_lang;
                        for index in [prev_lang, next_lang].into_iter().flatten() {
                            if let Some((_, rc)) = st.lang_hits.iter().find(|(i, _)| *i == index) {
                                let rc = RECT {
                                    left: rc.x - 2,
                                    top: rc.y - 2,
                                    right: rc.right() + 2,
                                    bottom: rc.bottom() + 2,
                                };
                                let _ = InvalidateRect(hwnd, Some(&rc), false);
                            }
                        }
                    }
                    return LRESULT(0);
                }
                if st.drag_anchor.is_some() {
                    st.drag_current = Some(pt);
                    st.update_drag_selection();
                    let _ = InvalidateRect(hwnd, None, false);
                } else {
                    let next_btn = st.btns.iter().find(|b| b.rect.contains(pt)).map(|b| b.id);
                    let next_word = if next_btn.is_none() && !st.show_translation_overlay {
                        st.hit_word(pt)
                    } else {
                        None
                    };
                    if next_btn != st.hovered_btn || next_word != st.hovered_word {
                        let prev_btn = st.hovered_btn;
                        let word_changed = next_word != st.hovered_word;
                        st.hovered_btn = next_btn;
                        st.hovered_word = next_word;
                        if word_changed {
                            let _ = InvalidateRect(hwnd, None, false);
                        } else {
                            // 仅按钮悬停态变化时局部重绘按钮区域，不重刷文字与原图，彻底消除闪烁
                            for target_id in [prev_btn, next_btn].into_iter().flatten() {
                                if let Some(hit) = st.btns.iter().find(|b| b.id == target_id) {
                                    let rc = RECT {
                                        left: hit.rect.x - 2,
                                        top: hit.rect.y - 2,
                                        right: hit.rect.right() + 2,
                                        bottom: hit.rect.bottom() + 2,
                                    };
                                    let _ = InvalidateRect(hwnd, Some(&rc), false);
                                }
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                st.tracking = false;
                if let Some(index) = st.hovered_lang.take() {
                    if let Some((_, rc)) = st.lang_hits.iter().find(|(i, _)| *i == index) {
                        let rc = RECT {
                            left: rc.x - 2,
                            top: rc.y - 2,
                            right: rc.right() + 2,
                            bottom: rc.bottom() + 2,
                        };
                        let _ = InvalidateRect(hwnd, Some(&rc), false);
                    }
                }
                let prev_btn = st.hovered_btn.take();
                let prev_word = st.hovered_word.take();
                if prev_word.is_some() {
                    let _ = InvalidateRect(hwnd, None, false);
                } else if let Some(btn_id) = prev_btn {
                    if let Some(hit) = st.btns.iter().find(|b| b.id == btn_id) {
                        let rc = RECT {
                            left: hit.rect.x - 2,
                            top: hit.rect.y - 2,
                            right: hit.rect.right() + 2,
                            bottom: hit.rect.bottom() + 2,
                        };
                        let _ = InvalidateRect(hwnd, Some(&rc), false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                if st.lang_menu_open {
                    let delta = ((wparam.0 >> 16) as i16) as i32;
                    let step = if delta > 0 {
                        -1
                    } else if delta < 0 {
                        1
                    } else {
                        0
                    };
                    if step != 0 {
                        let max_scroll = st.lang_menu.as_ref().map_or(0, |m| m.max_scroll()) as i32;
                        let next = (st.lang_scroll as i32 + step).clamp(0, max_scroll) as usize;
                        if next != st.lang_scroll {
                            st.lang_scroll = next;
                            st.hovered_lang = None;
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SETCURSOR => {
            let hit_test = (lparam.0 & 0xFFFF) as u32;
            if !ptr.is_null() && wparam.0 == hwnd.0 as usize && hit_test == HTCLIENT {
                let st = &*ptr;
                let kind = if st.hovered_btn.is_some() || st.hovered_lang.is_some() {
                    CursorKind::Hand
                } else if st.drag_anchor.is_some() || st.hovered_word.is_some() {
                    CursorKind::IBeam
                } else {
                    CursorKind::Arrow
                };
                if apply_cursor(kind) {
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDBLCLK => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let pt = mouse_point(lparam);
                if !st.show_translation_overlay {
                    if let Some(wi) = st.hit_word(pt) {
                        let line_idx = st.words[wi].line_idx;
                        for (i, sel) in st.selected_words.iter_mut().enumerate() {
                            *sel = st.words[i].line_idx == line_idx;
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let pt = mouse_point(lparam);
                // 目标语言浮层命中优先于底层按钮与原图划选；浮层外点击只负责关闭。
                if st.lang_menu_open {
                    match st
                        .lang_menu
                        .as_ref()
                        .map(|layout| hit_lang_menu(layout, pt))
                    {
                        Some(LangMenuHit::Item(index)) => apply_lang_selection(hwnd, st, index),
                        Some(LangMenuHit::Inside) => {}
                        _ => {
                            st.set_lang_menu_open(false);
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                    return LRESULT(0);
                }
                if let Some(btn) = st.btns.iter().find(|b| b.rect.contains(pt)).map(|b| b.id) {
                    st.status_error = None;
                    match btn {
                        BtnId::CopySelection => {
                            if st.show_translation_overlay && st.translated_frame.is_some() {
                                let copied = st
                                    .translated_frame
                                    .as_ref()
                                    .is_some_and(|frame| write_image_to_clipboard(frame).is_ok());
                                if copied {
                                    show_message_for_window(
                                        hwnd,
                                        "已复制译文图".into(),
                                        ToastTone::Success,
                                    );
                                }
                            } else if st.has_selection() {
                                let text = format_source_text_for_copy(&st.selected_text());
                                if !text.trim().is_empty() && write_text_to_clipboard(&text).is_ok()
                                {
                                    show_message_for_window(
                                        hwnd,
                                        "已复制选中文字".into(),
                                        ToastTone::Success,
                                    );
                                }
                            } else if let Some(text) = st.current_convert_text().map(str::to_string)
                            {
                                if write_text_to_clipboard(&text).is_ok() {
                                    show_message_for_window(
                                        hwnd,
                                        "已复制转换结果".into(),
                                        ToastTone::Success,
                                    );
                                }
                            } else {
                                let text = format_source_text_for_copy(&st.selected_text());
                                if !text.trim().is_empty() && write_text_to_clipboard(&text).is_ok()
                                {
                                    show_message_for_window(
                                        hwnd,
                                        "已复制全部原文".into(),
                                        ToastTone::Success,
                                    );
                                }
                            }
                        }
                        BtnId::CardCopySource => {
                            let text = format_source_text_for_copy(&st.source_full_text);
                            if !text.trim().is_empty() && write_text_to_clipboard(&text).is_ok() {
                                show_message_for_window(
                                    hwnd,
                                    "已复制识别原文".into(),
                                    ToastTone::Success,
                                );
                            }
                        }
                        BtnId::ToggleTranslate => {
                            if !st.source_full_text.trim().is_empty() {
                                st.show_translation_pane = !st.show_translation_pane;
                                if st.show_translation_pane {
                                    st.show_compare_pane = true;
                                    clear_convert_view(st);
                                    restore_translation_display(st);
                                    trigger_translation_if_needed(hwnd, st, false);
                                }
                                st.sync_compare_edits();
                            }
                        }
                        BtnId::CardCopyTrans => {
                            if let Some(text) = st.current_convert_text().map(str::to_string) {
                                if write_text_to_clipboard(&text).is_ok() {
                                    show_message_for_window(
                                        hwnd,
                                        "已复制转换结果".into(),
                                        ToastTone::Success,
                                    );
                                }
                            } else if !st.full_translated.trim().is_empty()
                                && write_text_to_clipboard(&st.full_translated).is_ok()
                            {
                                show_message_for_window(
                                    hwnd,
                                    "已复制翻译结果".into(),
                                    ToastTone::Success,
                                );
                            }
                        }
                        BtnId::ToggleOverlay => {
                            if !st.source_full_text.trim().is_empty() {
                                st.show_translation_overlay = !st.show_translation_overlay;
                                if st.show_translation_overlay {
                                    clear_convert_view(st);
                                    restore_translation_display(st);
                                    trigger_translation_if_needed(hwnd, st, false);
                                }
                            }
                        }
                        BtnId::ToggleCompare => {
                            st.show_compare_pane = !st.show_compare_pane;
                            st.sync_compare_edits();
                        }
                        BtnId::TargetLang => {
                            st.open_lang_menu();
                        }
                        BtnId::ConvertMarkdown => {
                            trigger_ai_convert(hwnd, st, AiConvertFormat::Markdown);
                        }
                        BtnId::ConvertHtml => {
                            trigger_ai_convert(hwnd, st, AiConvertFormat::Html);
                        }
                        BtnId::SaveText => {
                            // 延后到独立消息打开模态保存对话框，避免在持有状态引用时重入窗口过程。
                            let _ = PostMessageW(hwnd, WM_SAVE_TEXT, WPARAM(0), LPARAM(0));
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                } else if !st.show_translation_overlay && st.img_rect.contains(pt) {
                    if st.viewing_convert() {
                        clear_convert_view(st);
                        restore_translation_display(st);
                    }
                    st.selected_words.fill(false);
                    st.drag_anchor = Some(pt);
                    st.drag_current = Some(pt);
                    st.update_drag_selection();
                    SetCapture(hwnd);
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                if st.drag_anchor.is_some() {
                    let _ = ReleaseCapture();
                    st.drag_anchor = None;
                    st.drag_current = None;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl_down = GetKeyState(VK_CONTROL.0 as i32) < 0;
            if !ptr.is_null() {
                let st = &mut *ptr;
                if vk == VK_ESCAPE.0 {
                    if st.lang_menu_open {
                        st.set_lang_menu_open(false);
                        let _ = InvalidateRect(hwnd, None, false);
                    } else {
                        let _ = DestroyWindow(hwnd);
                    }
                } else if ctrl_down && vk == b'C' as u16 {
                    let convert_text = if st.has_selection() {
                        None
                    } else {
                        st.current_convert_text().map(str::to_string)
                    };
                    if let Some(text) = convert_text {
                        if write_text_to_clipboard(&text).is_ok() {
                            show_message_for_window(
                                hwnd,
                                "已复制转换结果".into(),
                                ToastTone::Success,
                            );
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    } else {
                        let text = format_source_text_for_copy(&st.selected_text());
                        if !text.trim().is_empty() && write_text_to_clipboard(&text).is_ok() {
                            let message = if st.has_selection() {
                                "已复制选中文字"
                            } else {
                                "已复制全部原文"
                            };
                            show_message_for_window(hwnd, message.into(), ToastTone::Success);
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                } else if ctrl_down && vk == b'A' as u16 {
                    if st.viewing_convert() {
                        clear_convert_view(st);
                        restore_translation_display(st);
                    }
                    st.show_translation_overlay = false;
                    st.select_all();
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if !ptr.is_null() {
                let st = Box::from_raw(ptr);
                let _ = DeleteObject(st.edit_font);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                ACTIVE_TRANSLATE_COUNT.fetch_sub(1, Ordering::Relaxed);
                crate::memory::reclaim_after_transient_close();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// OCR 识别成功后按自动动作决定是否复制：空文本（或识别失败）一律不复制、不关窗。
fn ocr_auto_action_for_text(action: OcrAutoAction, text: &str) -> Option<OcrAutoAction> {
    if text.trim().is_empty() {
        return None;
    }
    match action {
        OcrAutoAction::None => None,
        OcrAutoAction::Copy | OcrAutoAction::CopyClose => Some(action),
    }
}

fn to_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option_codes() -> Vec<&'static str> {
        TARGET_LANG_OPTIONS.iter().map(|(code, _)| *code).collect()
    }

    #[test]
    fn target_lang_options_match_settings_page_order() {
        assert_eq!(TARGET_LANG_OPTIONS.len(), 17);
        assert_eq!(
            TARGET_LANG_OPTIONS,
            crate::settings_ui::TRANSLATE_LANG_OPTIONS
        );
        assert_eq!(
            option_codes(),
            vec![
                "auto", "zh-CN", "zh-TW", "en", "ja", "ko", "fr", "de", "es", "pt", "ru", "it",
                "ar", "th", "vi", "id", "hi",
            ]
        );
    }

    #[test]
    fn target_lang_label_defaults_to_auto_and_falls_back_to_code() {
        assert_eq!(target_lang_short_label(""), "自动");
        assert_eq!(target_lang_short_label("auto"), "自动");
        assert_eq!(target_lang_short_label("zh-CN"), "简体中文");
        assert_eq!(target_lang_short_label("fr"), "法文");
        assert_eq!(target_lang_short_label("xx-YY"), "xx-YY");
    }

    #[test]
    fn selecting_option_updates_translate_config_target() {
        let mut config = TranslateConfig::default();
        assert_eq!(config.target_lang, "auto");
        assert!(select_target_lang(&mut config, 6));
        assert_eq!(config.target_lang, "fr");
        assert!(!select_target_lang(&mut config, 6));
        assert!(select_target_lang(&mut config, 0));
        assert_eq!(config.target_lang, "auto");
        assert!(!select_target_lang(&mut config, 99));
        assert_eq!(config.target_lang, "auto");
    }

    #[test]
    fn lang_menu_fits_window_and_last_item_reachable_by_scroll() {
        let footer = compute_footer_layout(660, 400, 1.0, 36);
        assert!(footer.target_lang.right() <= 660);
        assert!(footer.target_lang.x > footer.compare.x);
        assert_eq!(target_lang_option_index(""), Some(0));
        assert_eq!(target_lang_option_index("fr"), Some(6));
        let layout = compute_lang_menu_layout(footer.target_lang, 660, 1.0, 0, 17);
        assert!(layout.visible_rows >= 1);
        assert!(layout.visible_rows < 17, "默认窗口高度下 17 项应需要滚动");
        assert!(layout.panel.x >= 0);
        assert!(layout.panel.right() <= 660);
        assert!(layout.panel.y >= 0);
        assert!(layout.panel.bottom() <= footer.target_lang.y);

        let last_scroll = lang_scroll_for_selection(&layout, 16);
        assert_eq!(last_scroll, layout.max_scroll());
        let scrolled = compute_lang_menu_layout(footer.target_lang, 660, 1.0, last_scroll, 17);
        assert_eq!(scrolled.scroll + scrolled.visible_rows - 1, 16);
        let last_rect = scrolled.item_rect(scrolled.visible_rows - 1);
        assert!(scrolled
            .panel
            .contains(PhysicalPoint::new(last_rect.x + 1, last_rect.y + 1)));
        assert!(last_rect.bottom() <= scrolled.panel.bottom());
    }

    #[test]
    fn lang_menu_hit_distinguishes_item_padding_and_outside() {
        let footer = compute_footer_layout(900, 600, 1.0, 36);
        let layout = compute_lang_menu_layout(footer.target_lang, 900, 1.0, 3, 17);
        let row0 = layout.item_rect(0);
        let item_pt = PhysicalPoint::new(row0.x + 4, row0.y + row0.height as i32 / 2);
        assert_eq!(hit_lang_menu(&layout, item_pt), LangMenuHit::Item(3));
        let padding_pt = PhysicalPoint::new(layout.panel.x + 1, layout.panel.y + 1);
        assert_eq!(hit_lang_menu(&layout, padding_pt), LangMenuHit::Inside);
        let outside = PhysicalPoint::new(layout.panel.x - 5, layout.panel.y + 10);
        assert_eq!(hit_lang_menu(&layout, outside), LangMenuHit::Outside);
    }

    #[test]
    fn ocr_auto_action_key_round_trip_and_unknown_falls_back_to_none() {
        assert_eq!(OcrAutoAction::default(), OcrAutoAction::None);
        assert_eq!(OcrAutoAction::from_key("none"), OcrAutoAction::None);
        assert_eq!(OcrAutoAction::from_key("copy"), OcrAutoAction::Copy);
        assert_eq!(
            OcrAutoAction::from_key("copy_close"),
            OcrAutoAction::CopyClose
        );
        assert_eq!(OcrAutoAction::from_key(""), OcrAutoAction::None);
        assert_eq!(OcrAutoAction::from_key("COPY"), OcrAutoAction::None);
        assert_eq!(OcrAutoAction::from_key("paste"), OcrAutoAction::None);
        assert_eq!(OcrAutoAction::None.as_key(), "none");
        assert_eq!(OcrAutoAction::Copy.as_key(), "copy");
        assert_eq!(OcrAutoAction::CopyClose.as_key(), "copy_close");
        for action in [
            OcrAutoAction::None,
            OcrAutoAction::Copy,
            OcrAutoAction::CopyClose,
        ] {
            assert_eq!(OcrAutoAction::from_key(action.as_key()), action);
        }
    }

    #[test]
    fn ocr_auto_action_never_copies_empty_text() {
        assert_eq!(
            ocr_auto_action_for_text(OcrAutoAction::Copy, "hello"),
            Some(OcrAutoAction::Copy)
        );
        assert_eq!(
            ocr_auto_action_for_text(OcrAutoAction::CopyClose, "hello"),
            Some(OcrAutoAction::CopyClose)
        );
        assert_eq!(ocr_auto_action_for_text(OcrAutoAction::None, "hello"), None);
        assert_eq!(ocr_auto_action_for_text(OcrAutoAction::Copy, ""), None);
        assert_eq!(
            ocr_auto_action_for_text(OcrAutoAction::CopyClose, " \r\n\t"),
            None
        );
        assert_eq!(ocr_auto_action_for_text(OcrAutoAction::CopyClose, ""), None);
    }

    #[test]
    fn language_switch_retranslates_only_when_translation_exists() {
        assert!(!language_change_needs_retranslate("", false, "", None));
        assert!(!language_change_needs_retranslate("hello", false, "", None));
        assert!(language_change_needs_retranslate("hello", true, "", None));
        assert!(language_change_needs_retranslate(
            "hello", false, "你好", None
        ));
        assert!(language_change_needs_retranslate(
            "hello",
            false,
            "",
            Some("err")
        ));
    }

    #[test]
    fn format_source_text_handles_join_lines_and_punctuation() {
        assert_eq!(
            format_source_text("第一行，\n第二行！", "join_lines", "halfwidth"),
            "第一行,第二行!"
        );
        assert_eq!(
            format_source_text("Hello\nworld,你好\nagain!", "join_lines", "fullwidth"),
            "Hello world，你好again！"
        );
        assert_eq!(
            format_source_text("第一段\n第二段\n\n第二段\n继续", "join_lines", "keep"),
            "第一段第二段\n\n第二段继续"
        );
        // 空串与 keep 保持不变；未知键回退等价于 keep。
        assert_eq!(format_source_text("", "join_lines", "halfwidth"), "");
        assert_eq!(
            format_source_text("保留\n原样，不变", "keep", "keep"),
            "保留\n原样，不变"
        );
        assert_eq!(
            format_source_text("保留\n原样，不变", "unknown", "unknown"),
            "保留\n原样，不变"
        );
        // 空白文本在合并换行后为空，避免自动复制写入空白。
        assert_eq!(format_source_text("  \n\t", "join_lines", "keep"), "");
    }

    #[test]
    fn convert_cache_matches_only_same_format_model_and_prompt_version() {
        let cache = ConvertCache {
            format: AiConvertFormat::Markdown,
            model: "vision-a".to_string(),
            prompt_version: AiConvertFormat::Markdown.prompt_version(),
            text: "# 标题".to_string(),
        };
        assert!(convert_cache_matches(
            Some(&cache),
            AiConvertFormat::Markdown,
            "vision-a",
            "md-v1"
        ));
        assert!(convert_cache_matches(
            Some(&cache),
            AiConvertFormat::Markdown,
            " vision-a ",
            " md-v1 "
        ));
        assert!(!convert_cache_matches(
            Some(&cache),
            AiConvertFormat::Html,
            "vision-a",
            "md-v1"
        ));
        assert!(!convert_cache_matches(
            Some(&cache),
            AiConvertFormat::Markdown,
            "vision-b",
            "md-v1"
        ));
        assert!(!convert_cache_matches(
            Some(&cache),
            AiConvertFormat::Markdown,
            "vision-a",
            "md-v2"
        ));
        assert!(!convert_cache_matches(
            None,
            AiConvertFormat::Markdown,
            "vision-a",
            "md-v1"
        ));
    }

    #[test]
    fn convert_view_requires_matching_format_cache_and_idle_state() {
        let cache = ConvertCache {
            format: AiConvertFormat::Html,
            model: "vision-a".to_string(),
            prompt_version: AiConvertFormat::Html.prompt_version(),
            text: "<p>hi</p>".to_string(),
        };
        assert!(convert_view_active(
            Some(AiConvertFormat::Html),
            false,
            false,
            Some(&cache)
        ));
        // 格式切换、加载中、翻译加载中或无缓存都不显示转换结果。
        assert!(!convert_view_active(
            Some(AiConvertFormat::Markdown),
            false,
            false,
            Some(&cache)
        ));
        assert!(!convert_view_active(
            Some(AiConvertFormat::Html),
            true,
            false,
            Some(&cache)
        ));
        assert!(!convert_view_active(
            Some(AiConvertFormat::Html),
            false,
            true,
            Some(&cache)
        ));
        assert!(!convert_view_active(None, false, false, Some(&cache)));
        assert!(!convert_view_active(
            Some(AiConvertFormat::Html),
            false,
            false,
            None
        ));
        // prompt 版本过期时缓存失效。
        let stale = ConvertCache {
            prompt_version: "html-v0",
            ..cache
        };
        assert!(!convert_view_active(
            Some(AiConvertFormat::Html),
            false,
            false,
            Some(&stale)
        ));
    }

    #[test]
    fn finalize_convert_result_caches_trimmed_text_and_rejects_empty_or_error() {
        let (cache, display) = finalize_convert_result(
            AiConvertFormat::Markdown,
            " vision-a ",
            "md-v1",
            Ok("  # 标题\n正文  ".to_string()),
        )
        .expect("非空结果应成功");
        assert_eq!(cache.format, AiConvertFormat::Markdown);
        assert_eq!(cache.model, "vision-a");
        assert_eq!(cache.prompt_version, "md-v1");
        assert_eq!(cache.text, "# 标题\n正文");
        assert_eq!(display, "# 标题\r\n正文");

        let empty = finalize_convert_result(
            AiConvertFormat::Html,
            "vision-a",
            "html-v1",
            Ok("  \n\t ".to_string()),
        );
        assert!(empty.is_err(), "空结果不应写入缓存");
        let failed = finalize_convert_result(
            AiConvertFormat::Html,
            "vision-a",
            "html-v1",
            Err("网络错误".to_string()),
        );
        assert_eq!(failed.err().as_deref(), Some("网络错误"));
    }

    #[test]
    fn save_payload_selects_convert_format_and_ocr_text_defaults() {
        let md = convert_save_payload(AiConvertFormat::Markdown, "# 标题".to_string());
        assert_eq!(md.title, "保存 AI 转换结果");
        assert!(md.filter.contains("*.md"));
        assert_eq!(md.def_ext, "md");
        assert_eq!(md.content, "# 标题");
        assert_eq!(md.saved_toast, "已保存转换结果");
        assert_eq!(
            default_save_filename(md.name_prefix, md.def_ext, "2026-12-28_20-13-00"),
            "PureShot_Convert_2026-12-28_20-13-00.md"
        );

        let html = convert_save_payload(AiConvertFormat::Html, "<p>hi</p>".to_string());
        assert_eq!(html.title, "保存 AI 转换结果");
        assert!(html.filter.contains("*.html"));
        assert_eq!(html.def_ext, "html");
        // 转换结果按原文写出，不渲染、不改写 HTML。
        assert_eq!(html.content, "<p>hi</p>");
        assert_eq!(html.saved_toast, "已保存转换结果");
        assert_eq!(
            default_save_filename(html.name_prefix, html.def_ext, "2026-12-28_20-13-00"),
            "PureShot_Convert_2026-12-28_20-13-00.html"
        );

        let txt = ocr_text_save_payload("识别文本".to_string());
        assert_eq!(txt.title, "保存文本");
        assert!(txt.filter.contains("*.txt"));
        assert_eq!(txt.def_ext, "txt");
        assert_eq!(txt.content, "识别文本");
        assert_eq!(txt.saved_toast, "已保存文本");
        assert_eq!(
            default_save_filename(txt.name_prefix, txt.def_ext, "2026-12-28_20-13-00"),
            "PureShot_OCR_2026-12-28_20-13-00.txt"
        );
    }

    #[test]
    fn footer_layout_fits_new_buttons_without_overlap() {
        for width in [660, 820, 1200] {
            let footer = compute_footer_layout(width, 640, 1.0, 32);
            let rects = [
                footer.copy,
                footer.translate,
                footer.overlay,
                footer.compare,
                footer.target_lang,
                footer.convert_md,
                footer.convert_html,
                footer.save_text,
            ];
            for r in rects {
                assert!(r.x >= 0, "按钮越出左边界: {r:?}");
                assert!(r.right() <= width, "按钮越出右边界: {r:?}");
                assert!(r.y >= 0, "按钮越出上边界: {r:?}");
                assert!(r.bottom() <= 640, "按钮越出下边界: {r:?}");
            }
            // 上排按钮位于下排按钮上方且互不重叠。
            assert!(footer.convert_md.bottom() <= footer.compare.y);
            assert!(footer.convert_md.right() <= footer.convert_html.x);
            assert!(footer.convert_html.right() <= footer.save_text.x);
            // 下排保持从右到左的顺序且互不重叠。
            assert!(footer.compare.right() <= footer.overlay.x);
            assert!(footer.overlay.right() <= footer.translate.x);
            assert!(footer.translate.right() <= footer.copy.x);
            assert!(footer.copy.right() <= footer.target_lang.x);
        }
    }

    #[test]
    fn selection_footer_layout_keeps_buttons_inside_and_ordered() {
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            for width in [520, 600, 900] {
                let w = (width as f32 * scale).round() as i32;
                let h = (460.0 * scale).round() as i32;
                let footer = compute_sel_footer_layout(w, h, scale, 32);
                let rects = [
                    footer.copy_translation,
                    footer.copy_source,
                    footer.retry,
                    footer.close,
                ];
                for r in rects {
                    assert!(r.x >= 0, "按钮越出左边界: {r:?}");
                    assert!(r.right() <= w, "按钮越出右边界: {r:?}");
                    assert!(r.y >= 0, "按钮越出上边界: {r:?}");
                    assert!(r.bottom() <= h, "按钮越出下边界: {r:?}");
                }
                // 从右到左：关闭、重试、复制原文、复制译文，彼此不重叠。
                assert!(footer.retry.right() <= footer.close.x);
                assert!(footer.copy_source.right() <= footer.retry.x);
                assert!(footer.copy_translation.right() <= footer.copy_source.x);
                // 左侧至少留出可读的状态文案区域，不与「复制译文」重叠。
                let status_w = footer.copy_translation.x - (16.0 * scale).round() as i32;
                assert!(
                    status_w >= (72.0 * scale).round() as i32,
                    "状态区域过窄: {status_w}"
                );
            }
        }
    }

    #[test]
    fn selection_cards_and_edits_stay_inside_window() {
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            for (width, height) in [(520, 340), (600, 460), (900, 700)] {
                let w = (width as f32 * scale).round() as i32;
                let h = (height as f32 * scale).round() as i32;
                let cards = compute_sel_cards_layout(w, h, scale);
                let footer_h = sel_footer_height(scale);
                assert!(cards.source.x > 0);
                assert!(cards.translation.x == cards.source.x);
                assert!(cards.translation.y > cards.source.bottom());
                assert!(cards.translation.bottom() <= h - footer_h);
                assert!(cards.source.right() <= w);
                assert!(cards.translation.right() <= w);
                let src_edit = sel_card_edit_rect(cards.source, scale);
                let trans_edit = sel_card_edit_rect(cards.translation, scale);
                for (edit, card) in [(src_edit, cards.source), (trans_edit, cards.translation)] {
                    assert!(edit.x >= card.x);
                    assert!(edit.y >= card.y + sel_card_header_height(scale));
                    assert!(edit.right() <= card.right());
                    assert!(edit.bottom() <= card.bottom());
                    assert!(edit.width > 0 && edit.height > 0);
                }
                assert!(src_edit.bottom() <= cards.source.bottom());
                assert!(trans_edit.bottom() <= cards.translation.bottom());
            }
        }
    }

    #[test]
    fn selection_translate_resolves_target_language() {
        assert_eq!(resolve_translate_target("fr", "hello"), "fr");
        assert_eq!(resolve_translate_target(" zh-CN ", "hello"), "zh-CN");
        // 配置为自动 / 空：按原文判断（中文文本译成英文，英文文本译成简体中文）。
        assert_eq!(resolve_translate_target("auto", "hello world"), "zh-CN");
        assert_eq!(resolve_translate_target("", "hello world"), "zh-CN");
        assert_eq!(resolve_translate_target("auto", "你好世界"), "en");
        assert_eq!(sel_trans_card_title("zh-CN"), "译文 · 简体中文");
        assert_eq!(sel_trans_card_title("auto"), "译文 · 自动");
    }

    #[test]
    fn selection_translate_display_text_follows_state() {
        assert_eq!(sel_trans_display_text(true, None, ""), "正在翻译...");
        // 加载中即使残留旧错误也只显示加载态。
        assert_eq!(
            sel_trans_display_text(true, Some("boom"), ""),
            "正在翻译..."
        );
        let err = sel_trans_display_text(false, Some("boom"), "");
        assert_eq!(err, translation_error_hint("boom"));
        assert!(err.contains("翻译失败：boom"));
        assert_eq!(sel_trans_display_text(false, None, ""), "翻译结果为空。");
        assert_eq!(
            sel_trans_display_text(false, None, "  \n "),
            "翻译结果为空。"
        );
        assert_eq!(
            sel_trans_display_text(false, None, "第一行\n第二行"),
            "第一行\r\n第二行"
        );
    }

    #[test]
    fn selection_translate_status_priority_matches_translation_state() {
        assert_eq!(
            sel_trans_status(true, true, true),
            (SelStatusKind::Loading, "正在翻译...")
        );
        assert_eq!(
            sel_trans_status(false, true, false),
            (SelStatusKind::Error, "翻译失败，可点击「重试」")
        );
        assert_eq!(
            sel_trans_status(false, false, true),
            (SelStatusKind::Idle, "等待翻译")
        );
        assert_eq!(
            sel_trans_status(false, false, false),
            (SelStatusKind::Done, "翻译完成")
        );
    }
}
