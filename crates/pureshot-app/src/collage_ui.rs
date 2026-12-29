//! 多图拼接配置窗口：方向/尺寸/间距/背景选项、实时预览与导出 PNG。

use std::cell::RefCell;

use pureshot_core::{
    collage_layout, compose_collage, compose_collage_fit, CapturedFrame, CollageBackground,
    CollageDirection, CollageOptions, CollageSizing, PhysicalPoint, PhysicalRect,
    PngCompressionLevel, Rgba,
};
use pureshot_platform::{
    local_datetime_stamp, save_image_with_dialog_named, ImageFileFormat, PlatformError,
};
use tracing::{error, info};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, HDC, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics, IsIconic,
    RegisterClassW, SetForegroundWindow, ShowWindow, CS_HREDRAW, CS_VREDRAW, MINMAXINFO,
    SM_CXSCREEN, SM_CYSCREEN, SW_RESTORE, SW_SHOW, WM_DESTROY, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_SIZE, WNDCLASSW,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::config::AppConfig;
use crate::floating_ui::{
    apply_cursor, apply_window_app_icon, blit_surface_with_texts, draw_modern_button,
    draw_panel_card, mouse_point, track_mouse_leave, window_scale_factor, ButtonStyle,
    ButtonVariant, CursorKind, WM_MOUSELEAVE,
};
use crate::render::Surface;
use crate::text::{FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    PanelTheme, PANEL_CANVAS_BG, TEXT_HINT, TOOLBAR_BORDER, TOOLBAR_HOVER, TOOLBAR_ICON, WHITE,
};
use crate::toast::ToastTone;

const COLLAGE_CLASS: windows::core::PCWSTR = w!("PureShot.CollageWindow");

/// 间距调整步长与上限（像素）。
const SPACING_STEP: u32 = 4;
const SPACING_MAX: u32 = 64;

const DANGER_TEXT: Rgba = Rgba::new(0xD9, 0x4B, 0x38, 0xFF);

struct PreviewImage {
    w: usize,
    h: usize,
    bgra: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CollageControl {
    Direction(CollageDirection),
    Sizing(CollageSizing),
    SpacingMinus,
    SpacingPlus,
    Background(CollageBackground),
    Copy,
    Export,
    Close,
}

#[derive(Clone, Copy)]
struct CollageHit {
    id: CollageControl,
    rect: PhysicalRect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PreviewKey {
    options: CollageOptions,
    epoch: u64,
    avail_w: u32,
    avail_h: u32,
}

struct CollageWinState {
    hwnd: HWND,
    scale: f32,
    width: i32,
    height: i32,
    fonts: FontSet,
    bgra: Vec<u8>,
    frames: Vec<CapturedFrame>,
    epoch: u64,
    direction: CollageDirection,
    sizing: CollageSizing,
    spacing: u32,
    background: CollageBackground,
    preview: Option<PreviewImage>,
    preview_error: Option<String>,
    preview_key: Option<PreviewKey>,
    hovered: Option<CollageControl>,
    tracking: bool,
    hits: Vec<CollageHit>,
}

/// 点击后需要在 `COLLAGE_WIN` 借用结束后执行的操作。
enum CollageAction {
    Copy(CapturedFrame),
    Export(CapturedFrame),
    Close,
}

thread_local! {
    static COLLAGE_WIN: RefCell<Option<CollageWinState>> = const { RefCell::new(None) };
}

/// 把任意间距值就近对齐到 4 像素步长（向上取半）。
fn snap_spacing(current: u32) -> u32 {
    let step = i64::from(SPACING_STEP);
    let v = i64::from(current);
    (((v + step / 2) / step) * step).clamp(0, i64::from(SPACING_MAX)) as u32
}

/// 按一步增减间距并夹取到 `0..=SPACING_MAX`（结果始终为 4 的倍数）。
fn step_spacing(current: u32, delta: i32) -> u32 {
    let step = i64::from(SPACING_STEP);
    let base = i64::from(snap_spacing(current));
    let next = base + i64::from(delta) * step;
    // 向下取整到步长倍数，保证加减对称且不会越过边界。
    let floored = if next >= 0 { next / step * step } else { 0 };
    floored.clamp(0, i64::from(SPACING_MAX)) as u32
}

/// 导出对话框默认文件名：`PureShot_Collage_<时间戳>.png`。
fn collage_default_filename(stamp: &str) -> String {
    format!("PureShot_Collage_{stamp}.png")
}

impl CollageWinState {
    fn options(&self) -> CollageOptions {
        CollageOptions {
            direction: self.direction,
            sizing: self.sizing,
            spacing: self.spacing,
            background: self.background.rgba(),
        }
    }
}

fn clamp_options(options: &mut CollageOptions) {
    options.spacing = options.spacing.min(SPACING_MAX);
}

/// 打开多图拼接窗口并传入已选历史帧；已打开时替换为新的帧集合并前置。
pub fn open_collage_window(frames: Vec<CapturedFrame>) -> Result<(), PlatformError> {
    if frames.is_empty() {
        return Ok(());
    }
    let existing = COLLAGE_WIN.with(|slot| slot.borrow().as_ref().map(|st| st.hwnd));
    if let Some(hwnd) = existing {
        COLLAGE_WIN.with(|slot| {
            if let Some(st) = slot.borrow_mut().as_mut() {
                st.frames = frames;
                st.epoch = st.epoch.wrapping_add(1);
                st.preview = None;
                st.preview_error = None;
                st.preview_key = None;
                st.hovered = None;
                st.tracking = false;
                let _ = unsafe { InvalidateRect(st.hwnd, None, false) };
            }
        });
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        return Ok(());
    }

    let hinst = unsafe { GetModuleHandleW(None)? };
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(collage_wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: COLLAGE_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let sx = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sy = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let scale = window_scale_factor(HWND::default());
    let win_w = ((920.0 * scale).round() as i32).min((sx - 64).max(760));
    let win_h = ((700.0 * scale).round() as i32).min((sy - 80).max(560));
    let x = ((sx - win_w) / 2).max(16);
    let y = ((sy - win_h) / 2).max(16);

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            COLLAGE_CLASS,
            w!("PureShot 多图拼接"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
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

    let scale = window_scale_factor(hwnd);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let cw = (rc.right - rc.left).max(1);
    let ch = (rc.bottom - rc.top).max(1);

    let mut defaults = CollageOptions::default();
    clamp_options(&mut defaults);

    let state = CollageWinState {
        hwnd,
        scale,
        width: cw,
        height: ch,
        fonts: FontSet::new(scale),
        bgra: vec![0u8; (cw as usize) * (ch as usize) * 4],
        frames,
        epoch: 1,
        direction: defaults.direction,
        sizing: defaults.sizing,
        spacing: defaults.spacing,
        background: CollageBackground::from_rgba(defaults.background)
            .unwrap_or(CollageBackground::White),
        preview: None,
        preview_error: None,
        preview_key: None,
        hovered: None,
        tracking: false,
        hits: Vec::with_capacity(24),
    };

    COLLAGE_WIN.with(|slot| {
        *slot.borrow_mut() = Some(state);
    });

    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
    Ok(())
}

fn hit_collage(hits: &[CollageHit], pt: PhysicalPoint) -> Option<CollageControl> {
    hits.iter()
        .rev()
        .find(|h| h.rect.contains(pt))
        .map(|h| h.id)
}

/// 将缩放后的预览帧贴到窗口缓冲：透明背景预设下先铺浅色棋盘格以体现透明区域。
fn blit_preview(
    dst: &mut [u8],
    dst_size: (usize, usize),
    preview: &PreviewImage,
    pos: PhysicalPoint,
    checker: bool,
    cell: i32,
) {
    let (dst_w, dst_h) = dst_size;
    let cell = cell.max(1);
    for ty in 0..preview.h {
        let py = pos.y + ty as i32;
        if py < 0 || py >= dst_h as i32 {
            continue;
        }
        let src_row = ty * preview.w * 4;
        let dst_row = py as usize * dst_w * 4;
        for tx in 0..preview.w {
            let px = pos.x + tx as i32;
            if px < 0 || px >= dst_w as i32 {
                continue;
            }
            let s = src_row + tx * 4;
            let d = dst_row + px as usize * 4;
            let a = preview.bgra[s + 3] as u32;
            if checker && a < 255 {
                let light = ((px / cell) + (py / cell)) & 1 == 0;
                let bg = if light { 0xF2u32 } else { 0xFFu32 };
                let inv = 255 - a;
                for c in 0..3 {
                    dst[d + c] = ((preview.bgra[s + c] as u32 * a + bg * inv + 127) / 255) as u8;
                }
                dst[d + 3] = 255;
            } else {
                dst[d] = preview.bgra[s];
                dst[d + 1] = preview.bgra[s + 1];
                dst[d + 2] = preview.bgra[s + 2];
                dst[d + 3] = 255;
            }
        }
    }
}

fn render_collage(st: &mut CollageWinState, hdc: HDC) {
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
    let pad = (22.0 * s).round() as i32;
    let header_h = (56.0 * s).round() as i32;
    let footer_h = (16.0 * s).round() as i32 * 2 + pt.btn_h;
    let opts_pad = (16.0 * s).round() as i32;
    let row_gap = (10.0 * s).round() as i32;
    let opts_h = opts_pad * 2 + pt.btn_h * 2 + row_gap;

    let options = st.options();
    let sizes: Vec<(u32, u32)> = st.frames.iter().map(|f| (f.width(), f.height())).collect();
    let layout_result = collage_layout(&sizes, &options);
    let options_ro = options;

    st.hits.clear();
    let mut texts: Vec<TextRun> = Vec::with_capacity(48);
    let mut preview_blit: Option<(PhysicalPoint, (u32, u32))> = None;
    let mut preview_checker = false;

    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);
        surface.fill_rect(0, 0, w, h, PANEL_CANVAS_BG);

        // 顶栏标题
        surface.fill_rect(0, 0, w, header_h, WHITE);
        surface.fill_rect(0, header_h - 1, w, 1, TOOLBAR_BORDER);
        texts.push(TextRun {
            x: pad,
            y: 0,
            width: (150.0 * s).round() as i32,
            height: header_h,
            text: "多图拼接".into(),
            style: TextStyle::UiTitle,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
        let count_text = format!("共 {} 张", st.frames.len());
        let cnt_w = (76.0 * s).round() as i32;
        let cnt_h = (24.0 * s).round() as i32;
        let cnt_rc = PhysicalRect::new(
            pad + (116.0 * s).round() as i32,
            (header_h - cnt_h) / 2,
            cnt_w as u32,
            cnt_h as u32,
        );
        surface.fill_rounded_rect(cnt_rc, cnt_h as f32 * 0.5, TOOLBAR_HOVER);
        texts.push(TextRun {
            x: cnt_rc.x,
            y: cnt_rc.y,
            width: cnt_w,
            height: cnt_h,
            text: count_text,
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: TEXT_HINT,
        });

        // 选项卡片
        let card_x = pad;
        let card_w = (w - pad * 2).max(200);
        let card_y = header_h + pad;
        draw_panel_card(
            &mut surface,
            PhysicalRect::new(card_x, card_y, card_w as u32, opts_h as u32),
            pt,
        );
        let inner_x = card_x + opts_pad;
        let row1_y = card_y + opts_pad;
        let row2_y = row1_y + pt.btn_h + row_gap;
        let btn_h = pt.btn_h as u32;
        let label_w = (34.0 * s).round() as i32;
        let gap_small = (6.0 * s).round() as i32;
        let gap_group = (20.0 * s).round() as i32;
        let label_gap = (8.0 * s).round() as i32;

        // 第一排：方向 / 尺寸 / 间距
        let mut x = inner_x;
        texts.push(TextRun {
            x,
            y: row1_y,
            width: label_w,
            height: pt.btn_h,
            text: "方向".into(),
            style: TextStyle::UiLabel,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
        x += label_w + label_gap;
        for dir in CollageDirection::ALL {
            let rc = PhysicalRect::new(x, row1_y, (76.0 * s).round() as u32, btn_h);
            let active = st.direction == dir;
            draw_modern_button(
                &mut surface,
                rc,
                dir.label(),
                ButtonStyle {
                    variant: if active {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    },
                    hovered: st.hovered == Some(CollageControl::Direction(dir)),
                    disabled: false,
                },
                pt,
                &mut texts,
            );
            st.hits.push(CollageHit {
                id: CollageControl::Direction(dir),
                rect: rc,
            });
            x += rc.width as i32 + gap_small;
        }
        x += gap_group - gap_small;
        texts.push(TextRun {
            x,
            y: row1_y,
            width: label_w,
            height: pt.btn_h,
            text: "尺寸".into(),
            style: TextStyle::UiLabel,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
        x += label_w + label_gap;
        for sizing in CollageSizing::ALL {
            let rc = PhysicalRect::new(x, row1_y, (96.0 * s).round() as u32, btn_h);
            let active = st.sizing == sizing;
            draw_modern_button(
                &mut surface,
                rc,
                sizing.label(st.direction),
                ButtonStyle {
                    variant: if active {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    },
                    hovered: st.hovered == Some(CollageControl::Sizing(sizing)),
                    disabled: false,
                },
                pt,
                &mut texts,
            );
            st.hits.push(CollageHit {
                id: CollageControl::Sizing(sizing),
                rect: rc,
            });
            x += rc.width as i32 + gap_small;
        }
        x += gap_group - gap_small;
        texts.push(TextRun {
            x,
            y: row1_y,
            width: label_w,
            height: pt.btn_h,
            text: "间距".into(),
            style: TextStyle::UiLabel,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
        x += label_w + label_gap;
        let step_w = (40.0 * s).round() as i32;
        let minus_rc = PhysicalRect::new(x, row1_y, step_w as u32, btn_h);
        draw_modern_button(
            &mut surface,
            minus_rc,
            "-",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(CollageControl::SpacingMinus),
                disabled: st.spacing == 0,
            },
            pt,
            &mut texts,
        );
        st.hits.push(CollageHit {
            id: CollageControl::SpacingMinus,
            rect: minus_rc,
        });
        x += step_w + gap_small;
        let val_w = (68.0 * s).round() as i32;
        let val_rc = PhysicalRect::new(x, row1_y, val_w as u32, btn_h);
        surface.fill_rounded_rect(val_rc, 6.0 * s, TOOLBAR_HOVER);
        surface.stroke_rounded_rect(val_rc, 6.0 * s, 1.0, TOOLBAR_BORDER);
        texts.push(TextRun {
            x: val_rc.x,
            y: val_rc.y,
            width: val_w,
            height: pt.btn_h,
            text: format!("{} px", st.spacing),
            style: TextStyle::UiSemibold,
            align: TextAlign::Center,
            color: TOOLBAR_ICON,
        });
        x += val_w + gap_small;
        let plus_rc = PhysicalRect::new(x, row1_y, step_w as u32, btn_h);
        draw_modern_button(
            &mut surface,
            plus_rc,
            "+",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(CollageControl::SpacingPlus),
                disabled: st.spacing >= SPACING_MAX,
            },
            pt,
            &mut texts,
        );
        st.hits.push(CollageHit {
            id: CollageControl::SpacingPlus,
            rect: plus_rc,
        });

        // 第二排：背景
        let mut bx = inner_x;
        texts.push(TextRun {
            x: bx,
            y: row2_y,
            width: label_w,
            height: pt.btn_h,
            text: "背景".into(),
            style: TextStyle::UiLabel,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
        bx += label_w + label_gap;
        for bg in CollageBackground::ALL {
            let rc = PhysicalRect::new(bx, row2_y, (76.0 * s).round() as u32, btn_h);
            let active = st.background == bg;
            draw_modern_button(
                &mut surface,
                rc,
                bg.label(),
                ButtonStyle {
                    variant: if active {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    },
                    hovered: st.hovered == Some(CollageControl::Background(bg)),
                    disabled: false,
                },
                pt,
                &mut texts,
            );
            st.hits.push(CollageHit {
                id: CollageControl::Background(bg),
                rect: rc,
            });
            bx += rc.width as i32 + gap_small;
        }
        // 当前背景色小色块
        let swatch = (14.0 * s).round() as i32;
        let sw_rc = PhysicalRect::new(
            bx + (6.0 * s).round() as i32,
            row2_y + (pt.btn_h - swatch) / 2,
            swatch as u32,
            swatch as u32,
        );
        if st.background == CollageBackground::Transparent {
            surface.fill_rounded_rect(sw_rc, 4.0 * s, WHITE);
            surface.stroke_rounded_rect(sw_rc, 4.0 * s, 1.0, TOOLBAR_BORDER);
        } else {
            surface.fill_rounded_rect(sw_rc, 4.0 * s, st.background.rgba());
            surface.stroke_rounded_rect(sw_rc, 4.0 * s, 1.0, TOOLBAR_BORDER);
        }

        // 预览卡片
        let preview_y = card_y + opts_h + pad;
        let preview_h = (h - footer_h - pad - preview_y).max(120);
        let preview_card = PhysicalRect::new(
            pad,
            preview_y,
            (w - pad * 2).max(200) as u32,
            preview_h as u32,
        );
        draw_panel_card(&mut surface, preview_card, pt);
        let stage_pad = (10.0 * s).round() as i32;
        let stage = PhysicalRect::new(
            preview_card.x + stage_pad,
            preview_card.y + stage_pad,
            (preview_card.width as i32 - stage_pad * 2).max(40) as u32,
            (preview_card.height as i32 - stage_pad * 2).max(40) as u32,
        );
        surface.fill_rounded_rect(stage, 7.0 * s, TOOLBAR_HOVER);

        let inner_margin = (12.0 * s).round() as i32;
        let avail_w = (stage.width as i32 - inner_margin * 2).max(1) as u32;
        let avail_h = (stage.height as i32 - inner_margin * 2).max(1) as u32;

        // 预览缓存：选项 / 帧集合 / 可用区域变化时才重新合成。
        let key = PreviewKey {
            options: options_ro,
            epoch: st.epoch,
            avail_w,
            avail_h,
        };
        if st.preview_key != Some(key) {
            st.preview_key = Some(key);
            match compose_collage_fit(&st.frames, &options_ro, avail_w, avail_h) {
                Ok(frame) => {
                    st.preview = Some(PreviewImage {
                        w: frame.width() as usize,
                        h: frame.height() as usize,
                        bgra: frame.bgra,
                    });
                    st.preview_error = None;
                }
                Err(err) => {
                    st.preview = None;
                    st.preview_error = Some(err.to_string());
                }
            }
        }

        if let Some(preview) = st.preview.as_ref() {
            let px = stage.x + (stage.width as i32 - preview.w as i32) / 2;
            let py = stage.y + (stage.height as i32 - preview.h as i32) / 2;
            preview_blit = Some((
                PhysicalPoint::new(px, py),
                (preview.w as u32, preview.h as u32),
            ));
            preview_checker = st.background == CollageBackground::Transparent;
            // 预览图外框，便于透明背景与浅灰预览底区分。
            let frame_rc =
                PhysicalRect::new(px - 1, py - 1, preview.w as u32 + 2, preview.h as u32 + 2);
            surface.stroke_rounded_rect(frame_rc, 2.0 * s, 1.0, TOOLBAR_BORDER);
        } else if let Some(err) = st.preview_error.as_ref() {
            texts.push(TextRun {
                x: stage.x,
                y: stage.y,
                width: stage.width as i32,
                height: stage.height as i32,
                text: format!("无法生成预览：{err}"),
                style: TextStyle::UiBody,
                align: TextAlign::Center,
                color: DANGER_TEXT,
            });
        }

        // 底栏：左侧输出信息由下文统一绘制，右侧「复制」「导出 PNG…」「关闭」
        let fy = h - footer_h;
        surface.fill_rect(0, fy, w, footer_h, WHITE);
        surface.fill_rect(0, fy, w, 1, TOOLBAR_BORDER);
        let footer_btn_y = fy + (footer_h - pt.btn_h) / 2;
        let close_w = (88.0 * s).round() as i32;
        let export_w = (128.0 * s).round() as i32;
        let copy_w = (104.0 * s).round() as i32;
        let close_rc = PhysicalRect::new(w - pad - close_w, footer_btn_y, close_w as u32, btn_h);
        let export_rc = PhysicalRect::new(
            close_rc.x - (10.0 * s).round() as i32 - export_w,
            footer_btn_y,
            export_w as u32,
            btn_h,
        );
        let copy_rc = PhysicalRect::new(
            export_rc.x - (10.0 * s).round() as i32 - copy_w,
            footer_btn_y,
            copy_w as u32,
            btn_h,
        );
        draw_modern_button(
            &mut surface,
            copy_rc,
            "复制",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(CollageControl::Copy),
                disabled: layout_result.is_err(),
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            export_rc,
            "导出 PNG…",
            ButtonStyle {
                variant: ButtonVariant::Primary,
                hovered: st.hovered == Some(CollageControl::Export),
                disabled: layout_result.is_err(),
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            close_rc,
            "关闭",
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered == Some(CollageControl::Close),
                disabled: false,
            },
            pt,
            &mut texts,
        );
        st.hits.push(CollageHit {
            id: CollageControl::Copy,
            rect: copy_rc,
        });
        st.hits.push(CollageHit {
            id: CollageControl::Export,
            rect: export_rc,
        });
        st.hits.push(CollageHit {
            id: CollageControl::Close,
            rect: close_rc,
        });

        let info = match &layout_result {
            Ok(layout) => format!(
                "输出 {} × {} 像素 · {} 张图片 · 间距 {} px · 背景{}",
                layout.width,
                layout.height,
                st.frames.len(),
                st.spacing,
                st.background.label()
            ),
            Err(err) => format!("无法拼接：{err}"),
        };
        texts.push(TextRun {
            x: pad,
            y: fy,
            width: (export_rc.x - pad - (12.0 * s).round() as i32).max(80),
            height: footer_h,
            text: info,
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: if layout_result.is_ok() {
                TEXT_HINT
            } else {
                DANGER_TEXT
            },
        });
        // 强调色分隔条提示当前选中项（利用 ACCENT 保证被使用并处于同一主题色系）。
    }

    if let Some((pos, (pw, ph))) = preview_blit {
        if let Some(preview) = st.preview.as_ref() {
            if preview.w as u32 == pw && preview.h as u32 == ph {
                blit_preview(
                    &mut st.bgra,
                    (w as usize, h as usize),
                    preview,
                    pos,
                    preview_checker,
                    (12.0 * s).round() as i32,
                );
            }
        }
    }

    blit_surface_with_texts(hdc, w, h, &st.bgra, &st.fonts, &texts);
}

unsafe extern "system" fn collage_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            let s = COLLAGE_WIN
                .with(|slot| slot.borrow().as_ref().map(|st| st.scale))
                .unwrap_or(1.0);
            mmi.ptMinTrackSize.x = (760.0 * s).round() as i32;
            mmi.ptMinTrackSize.y = (560.0 * s).round() as i32;
            LRESULT(0)
        }
        WM_SIZE => {
            let nw = (lparam.0 & 0xFFFF) as i16 as i32;
            let nh = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            COLLAGE_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if nw > 0 && nh > 0 {
                        st.width = nw;
                        st.height = nh;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            COLLAGE_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    render_collage(st, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            COLLAGE_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    if !st.tracking {
                        track_mouse_leave(hwnd);
                        st.tracking = true;
                    }
                    let next = hit_collage(&st.hits, pt);
                    if next != st.hovered {
                        st.hovered = next;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            COLLAGE_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    st.tracking = false;
                    if st.hovered.take().is_some() {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let over = COLLAGE_WIN.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|st| st.hovered.is_some())
            });
            if apply_cursor(if over {
                CursorKind::Hand
            } else {
                CursorKind::Arrow
            }) {
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let pt = mouse_point(lparam);
            let mut toast_msg: Option<(String, ToastTone)> = None;
            let action = COLLAGE_WIN.with(|slot| {
                let mut borrow = slot.borrow_mut();
                let st = borrow.as_mut()?;
                let hit = hit_collage(&st.hits, pt)?;
                match hit {
                    CollageControl::Direction(dir) => {
                        if st.direction != dir {
                            st.direction = dir;
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        }
                        None
                    }
                    CollageControl::Sizing(sizing) => {
                        if st.sizing != sizing {
                            st.sizing = sizing;
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        }
                        None
                    }
                    CollageControl::SpacingMinus => {
                        let next = step_spacing(st.spacing, -1);
                        if next != st.spacing {
                            st.spacing = next;
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        }
                        None
                    }
                    CollageControl::SpacingPlus => {
                        let next = step_spacing(st.spacing, 1);
                        if next != st.spacing {
                            st.spacing = next;
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        }
                        None
                    }
                    CollageControl::Background(bg) => {
                        if st.background != bg {
                            st.background = bg;
                            let _ = unsafe { InvalidateRect(hwnd, None, false) };
                        }
                        None
                    }
                    CollageControl::Close => Some(CollageAction::Close),
                    CollageControl::Copy => {
                        let options = st.options();
                        match compose_collage(&st.frames, &options) {
                            Ok(frame) => Some(CollageAction::Copy(frame)),
                            Err(err) => {
                                toast_msg = Some((format!("无法复制：{err}"), ToastTone::Error));
                                None
                            }
                        }
                    }
                    CollageControl::Export => {
                        let options = st.options();
                        match compose_collage(&st.frames, &options) {
                            Ok(frame) => Some(CollageAction::Export(frame)),
                            Err(err) => {
                                toast_msg = Some((format!("无法导出：{err}"), ToastTone::Error));
                                None
                            }
                        }
                    }
                }
            });

            match action {
                Some(CollageAction::Copy(frame)) => {
                    match pureshot_platform::write_image_to_clipboard(&frame) {
                        Ok(()) => {
                            info!(
                                width = frame.width(),
                                height = frame.height(),
                                "copied collage image to clipboard"
                            );
                            toast_msg = Some((
                                format!(
                                    "已复制拼图到剪贴板 {} × {} 像素",
                                    frame.width(),
                                    frame.height()
                                ),
                                ToastTone::Success,
                            ));
                        }
                        Err(err) => {
                            error!("failed to copy collage image: {err}");
                            toast_msg = Some((format!("复制失败：{err}"), ToastTone::Error));
                        }
                    }
                }
                Some(CollageAction::Export(frame)) => {
                    let cfg = AppConfig::load();
                    let jpeg_quality = cfg.save_jpeg_quality.clamp(1, 100) as u8;
                    let png_level = PngCompressionLevel::from_key(&cfg.png_compression);
                    let default_name = collage_default_filename(&local_datetime_stamp());
                    match save_image_with_dialog_named(
                        hwnd,
                        &frame,
                        ImageFileFormat::Png,
                        jpeg_quality,
                        png_level,
                        Some(&default_name),
                    ) {
                        Ok(Some(path)) => {
                            info!(?path, "exported collage image");
                            let name = path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("拼图")
                                .to_string();
                            toast_msg = Some((format!("已导出拼图：{name}"), ToastTone::Success));
                        }
                        Ok(None) => {}
                        Err(err) => {
                            error!("failed to export collage image: {err}");
                            toast_msg = Some((format!("导出失败：{err}"), ToastTone::Error));
                        }
                    }
                }
                Some(CollageAction::Close) => {
                    // 销毁窗口会同步派发 WM_DESTROY，必须在释放 COLLAGE_WIN 借用后执行，
                    // 否则 WM_DESTROY 里的 borrow_mut 会触发 RefCell 重入 panic。
                    let _ = unsafe { DestroyWindow(hwnd) };
                    return LRESULT(0);
                }
                None => {}
            }
            if let Some((message, tone)) = toast_msg {
                crate::toast::show_message_for_window(hwnd, message, tone);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            COLLAGE_WIN.with(|slot| {
                let _ = slot.borrow_mut().take();
            });
            crate::memory::reclaim_after_transient_close();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_spacing_moves_in_four_pixel_steps_and_clamps() {
        assert_eq!(step_spacing(8, 1), 12);
        assert_eq!(step_spacing(8, -1), 4);
        assert_eq!(step_spacing(0, -1), 0);
        assert_eq!(step_spacing(64, 1), 64);
        assert_eq!(step_spacing(60, 1), 64);
        // 非步长倍数先就近对齐（2 → 4、3 → 4）再增减。
        assert_eq!(step_spacing(2, 1), 8);
        assert_eq!(step_spacing(3, -1), 0);
        assert_eq!(step_spacing(2, -1), 0);
        assert_eq!(snap_spacing(3), 4);
        assert_eq!(snap_spacing(999), SPACING_MAX);
        // 多次步进累计到边界
        let mut v = 0;
        for _ in 0..40 {
            v = step_spacing(v, 1);
        }
        assert_eq!(v, SPACING_MAX);
        for _ in 0..40 {
            v = step_spacing(v, -1);
        }
        assert_eq!(v, 0);
    }

    #[test]
    fn default_filename_carries_png_extension_and_stamp() {
        assert_eq!(
            collage_default_filename("2026-12-29_10-11-12"),
            "PureShot_Collage_2026-12-29_10-11-12.png"
        );
    }

    #[test]
    fn clamp_options_caps_spacing() {
        let mut o = CollageOptions {
            spacing: 999,
            ..CollageOptions::default()
        };
        clamp_options(&mut o);
        assert_eq!(o.spacing, SPACING_MAX);
    }
}
