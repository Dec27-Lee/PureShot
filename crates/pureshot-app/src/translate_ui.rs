use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Once;

use pureshot_core::{CapturedFrame, PhysicalPoint, PhysicalRect, Rgba};
use pureshot_ocr::{
    auto_target_lang, group_paragraphs, AiTranslator, FreeWebTranslator, OcrConfig, OcrLine,
    OcrManager, OcrParagraph, OcrResult, TranslateConfig, TranslateEngineKind, TranslateRequest,
    Translator,
};
use pureshot_platform::{write_image_to_clipboard, write_text_to_clipboard, PlatformError};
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
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics,
    GetWindowLongPtrW, MoveWindow, PostMessageW, RegisterClassW, SendMessageW, SetWindowLongPtrW,
    SetWindowTextW, ShowWindow, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_READONLY, GWLP_USERDATA, HTCLIENT, MINMAXINFO, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOW,
    WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT,
    WM_SETCURSOR, WM_SETFONT, WM_SIZE, WM_USER, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_VISIBLE, WS_VSCROLL,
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
    PanelTheme, ACCENT, DANGER, PANEL_CANVAS_BG, SUCCESS_SOFT, SUCCESS_TEXT, TEXT_HINT,
    TOOLBAR_ACTIVE, TOOLBAR_BORDER, TOOLBAR_GRIP, TOOLBAR_HOVER, TOOLBAR_ICON, WHITE,
};
use crate::translate_layout::{compose_translated_frame, InplaceParagraph};

const WM_OCR_DONE: u32 = WM_USER + 41;
const WM_TRANS_READY: u32 = WM_USER + 42;

/// 翻译弹窗内可选目标语言，顺序与名称与设置页「翻译目标语言」完全一致。
const TARGET_LANG_OPTIONS: [(&str, &str); 17] = pureshot_ocr::TARGET_LANGUAGES;

/// 目标语言浮层最多同时显示的行数，超出后通过滚轮滚动。
const LANG_MENU_MAX_ROWS: usize = 10;

static REGISTER_CLASS: Once = Once::new();
static ACTIVE_TRANSLATE_COUNT: AtomicUsize = AtomicUsize::new(0);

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
}

#[derive(Clone, Copy)]
struct BtnHit {
    id: BtnId,
    rect: PhysicalRect,
}

/// 底部操作栏按钮的纯几何布局：最右侧为目标语言，其余按钮依次向左排列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FooterLayout {
    copy: PhysicalRect,
    translate: PhysicalRect,
    overlay: PhysicalRect,
    compare: PhysicalRect,
    target_lang: PhysicalRect,
}

fn compute_footer_layout(width: i32, height: i32, scale: f32, btn_h: i32) -> FooterLayout {
    let s = scale;
    let footer_h = (64.0 * s).round() as i32;
    let pad = (16.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
    let by = height - footer_h + (footer_h - btn_h) / 2;
    let btn_rect = |w: i32, right: i32| PhysicalRect::new(right - w, by, w as u32, btn_h as u32);

    let target_lang = btn_rect((120.0 * s).round() as i32, width - pad);
    let copy = btn_rect((102.0 * s).round() as i32, target_lang.x - gap);
    let translate = btn_rect((92.0 * s).round() as i32, copy.x - gap);
    let overlay = btn_rect((94.0 * s).round() as i32, translate.x - gap);
    let compare = btn_rect((94.0 * s).round() as i32, overlay.x - gap);
    FooterLayout {
        copy,
        translate,
        overlay,
        compare,
        target_lang,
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
    st.toast = persist_target_lang(code)
        .err()
        .map(|_| "语言已切换，保存失败");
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslateWindowMode {
    /// 截图「翻译」入口：OCR 完成后自动翻译并原位覆盖译文。
    Translate,
    /// 截图「文字提取」入口：默认只展示识别原文，按需手动触发翻译。
    TextExtract,
}

struct TranslateWinState {
    mode: TranslateWindowMode,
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
    toast: Option<&'static str>,
    btns: Vec<BtnHit>,
    lang_menu_open: bool,
    lang_scroll: usize,
    lang_menu: Option<LangMenuLayout>,
    lang_hits: Vec<(usize, PhysicalRect)>,
    hovered_lang: Option<usize>,
    /// 翻译请求序号：切换语言后递增，用于丢弃旧语言的过期结果。
    trans_request_seq: u64,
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
        let footer_h = (64.0 * s).round() as i32;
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

/// 打开「左：原图划选复制 / 右：原文与译文对照栏」双栏交互浮窗。
pub fn spawn_translate_window(
    frame: CapturedFrame,
    ocr_config: OcrConfig,
    translate_config: TranslateConfig,
    mode: TranslateWindowMode,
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
    let footer_h = (64.0 * scale).round() as i32;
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
        toast: None,
        btns: Vec::with_capacity(8),
        lang_menu_open: false,
        lang_scroll: 0,
        lang_menu: None,
        lang_hits: Vec::new(),
        hovered_lang: None,
        trans_request_seq: 0,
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
    let footer_h = (64.0 * s).round() as i32;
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
                cards.push((
                    card2,
                    "翻译结果",
                    BtnId::CardCopyTrans,
                    !st.full_translated.trim().is_empty(),
                ));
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

        let copy_rc = footer.copy;
        let trans_rc = footer.translate;
        let ovl_rc = footer.overlay;
        let cmp_rc = footer.compare;
        let lang_rc = footer.target_lang;

        let overlay_ready = st.show_translation_overlay && st.translated_frame.is_some();
        let copy_label = if overlay_ready {
            "复制译文图"
        } else if has_sel {
            "复制选中"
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
                disabled: !has_words,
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

        // 左侧状态 / 错误原因 / 复制成功 Toast
        if let Some(toast) = st.toast {
            let tw = (156.0 * s).round() as i32;
            let th = (28.0 * s).round() as i32;
            let tr = PhysicalRect::new(pad, fy + (footer_h - th) / 2, tw as u32, th as u32);
            surface.fill_rounded_rect(tr, th as f32 * 0.5, SUCCESS_SOFT);
            texts.push(TextRun {
                x: tr.x,
                y: tr.y,
                width: tw,
                height: th,
                text: format!("✓ {toast}"),
                style: TextStyle::UiCaption,
                align: TextAlign::Center,
                color: SUCCESS_TEXT,
            });
        } else {
            let (status, color) = if st.ocr_loading {
                ("正在识别图中文字...".to_string(), TEXT_HINT)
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
                y: fy,
                width: (copy_rc.x - pad - (12.0 * s).round() as i32).max(60),
                height: footer_h,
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
                                let _ = SetWindowTextW(
                                    st.trans_edit,
                                    w!("请尝试放大选区或选择更清晰的文字区域。"),
                                );
                            } else if st.mode == TranslateWindowMode::Translate {
                                // 「翻译」入口直接进入译文对照与原位覆盖，无需再点一次翻译。
                                st.show_compare_pane = true;
                                st.show_translation_pane = true;
                                st.show_translation_overlay = true;
                                st.sync_compare_edits();
                                trigger_translation_if_needed(hwnd, st, false);
                            }
                        }
                        Err(e) => {
                            st.ocr_error = Some(e.clone());
                            let hint = format!(
                                "识别失败：{e}\r\n\r\n排查建议：\r\n1. 打开托盘「设置中心 → 文字识别」\r\n2. 勾选「自动回退至 Windows 原生 OCR」或切换为 Windows 原生 OCR / AI 视觉模型 OCR"
                            );
                            let _ = SetWindowTextW(st.source_edit, &HSTRING::from(hint));
                            let _ = SetWindowTextW(st.trans_edit, w!(""));
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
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
                        st.trans_loading = false;
                        st.full_translated = tp.full_translated;
                        st.paragraph_translations = tp.paragraph_translations;
                        st.translated_frame = tp.translated_frame;
                        st.translation_error = tp.error;
                        let display = if let Some(err) = &st.translation_error {
                            format!(
                                "翻译失败：{err}\r\n\r\n排查建议：\r\n\
                                 1. 在线免 Key 翻译（Google）在部分网络会被限流，建议优先配置 AI 翻译\r\n\
                                 2. 「设置中心 → 翻译」分页可独立配置 AI 翻译（无需与 OCR 共用接口），未配置时会使用免 Key 在线翻译\r\n\
                                 3. 检查网络代理，或更换可用的 AI 翻译服务"
                            )
                        } else if st.full_translated.trim().is_empty() {
                            "翻译结果为空。".to_string()
                        } else {
                            to_crlf(&st.full_translated)
                        };
                        let _ = SetWindowTextW(st.trans_edit, &HSTRING::from(display));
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
                        st.toast = None;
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
                    match btn {
                        BtnId::CopySelection => {
                            if st.show_translation_overlay && st.translated_frame.is_some() {
                                let copied = st
                                    .translated_frame
                                    .as_ref()
                                    .is_some_and(|frame| write_image_to_clipboard(frame).is_ok());
                                if copied {
                                    st.toast = Some("已复制译文图");
                                }
                            } else {
                                let text = st.selected_text();
                                if !text.trim().is_empty() && write_text_to_clipboard(&text).is_ok()
                                {
                                    st.toast = Some(if st.has_selection() {
                                        "已复制选中文字"
                                    } else {
                                        "已复制全部原文"
                                    });
                                }
                            }
                        }
                        BtnId::CardCopySource => {
                            if !st.source_full_text.trim().is_empty()
                                && write_text_to_clipboard(&st.source_full_text).is_ok()
                            {
                                st.toast = Some("已复制识别原文");
                            }
                        }
                        BtnId::ToggleTranslate => {
                            if !st.source_full_text.trim().is_empty() {
                                st.show_translation_pane = !st.show_translation_pane;
                                if st.show_translation_pane {
                                    st.show_compare_pane = true;
                                    trigger_translation_if_needed(hwnd, st, false);
                                }
                                st.sync_compare_edits();
                                st.toast = None;
                            }
                        }
                        BtnId::CardCopyTrans => {
                            if !st.full_translated.trim().is_empty()
                                && write_text_to_clipboard(&st.full_translated).is_ok()
                            {
                                st.toast = Some("已复制翻译结果");
                            }
                        }
                        BtnId::ToggleOverlay => {
                            if !st.source_full_text.trim().is_empty() {
                                st.show_translation_overlay = !st.show_translation_overlay;
                                if st.show_translation_overlay {
                                    trigger_translation_if_needed(hwnd, st, false);
                                }
                                st.toast = None;
                            }
                        }
                        BtnId::ToggleCompare => {
                            st.show_compare_pane = !st.show_compare_pane;
                            st.sync_compare_edits();
                            st.toast = None;
                        }
                        BtnId::TargetLang => {
                            st.open_lang_menu();
                            st.toast = None;
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                } else if !st.show_translation_overlay && st.img_rect.contains(pt) {
                    st.toast = None;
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
                    let text = st.selected_text();
                    if !text.trim().is_empty() && write_text_to_clipboard(&text).is_ok() {
                        st.toast = Some(if st.has_selection() {
                            "已复制选中文字"
                        } else {
                            "已复制全部原文"
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                } else if ctrl_down && vk == b'A' as u16 {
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
}
