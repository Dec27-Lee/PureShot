//! 图像编辑器自绘渲染与布局命中计算。
//!
//! 视觉布局严格对齐轻量现代图像编辑窗口风格：
//! - 顶部白底自定义标题栏：左侧品牌徽标与「图像编辑」，右侧置顶图钉、最小化、关闭；
//! - 中央圆角点阵画布视口：未选中工具时直接拖拽平移与滚轮缩放；选中条带裁切/框选裁剪/矢量标注图标即进入对应编辑态；
//! - 底部状态与工具栏：左侧显示实时缩放比例与像素尺寸，右侧集成条带裁切、框选裁剪、矢量标注、撤销/重做与贴图/保存/复制。

use std::mem::size_of;
use std::ptr::null_mut;

use pureshot_core::{PhysicalPoint, PhysicalRect, Rgba};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};

use crate::canvas::{Annotation, AnnotationCanvas, MosaicEffect, ShapeKind, StrokeMode, ToolKind};
use crate::floating_ui::{draw_tooltip_card, measure_tooltip, toolbar_icon_color};
use crate::icons::{
    draw_app_icon, draw_crop_icon, draw_minimize_icon, draw_mode_brush_icon, draw_mode_rect_icon,
    draw_redo_icon, draw_shape_ellipse_icon, draw_shape_rect_icon, draw_strip_cut_icon,
    draw_text_bold_icon, draw_toolbar_icon_sized,
};
use crate::render::Surface;
use crate::session::ToolbarAction;
use crate::text::{measure_text_width, FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    ACCENT, ACCENT_HOVER, CONTROL_BORDER, DANGER_BTN_HOVER, TEXT_HINT, TEXT_MUTED, TOOLBAR_ACTIVE,
    TOOLBAR_BG, TOOLBAR_BORDER, TOOLBAR_HOVER, TOOLBAR_ICON, TOOLBAR_ICON_DISABLED, WHITE,
};

use super::state::{EditorTool, ImageEditorDoc, StripAxisMode, StripOrientation};

const CANVAS_BG: Rgba = crate::theme::PANEL_CANVAS_BG;
const CANVAS_DOT: Rgba = crate::theme::CONTROL_BORDER;
const STRIP_FILL: Rgba = Rgba::new(0xFF, 0x4D, 0x4F, 0x3A);
const STRIP_BORDER: Rgba = Rgba::new(0xF5, 0x4A, 0x4E, 0xDC);
const CROP_MASK: Rgba = Rgba::new(0x10, 0x14, 0x1E, 0x62);

/// 编辑器内全部可交互控件标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorControl {
    ToggleTopmost,
    Minimize,
    Close,
    ZoomReset,
    Tool(EditorTool),
    Undo,
    Redo,
    Pin,
    Save,
    Copy,
    OpenFile,
    Split,
    RotateCcw,
    RotateCw,
    FlipHorizontal,
    FlipVertical,
    ExtendRows,
    ExtendColumns,
    ConfirmCut,
    StyleColor(usize),
    StyleShapeRect,
    StyleShapeEllipse,
    StyleShapeFilled,
    StyleMosaicRect,
    StyleMosaicBrush,
    StyleMosaicPixelate,
    StyleMosaicBlur,
    StyleTextBold,
    StyleSizeMinus,
    StyleSizePlus,
    StyleStripAuto,
    StyleStripRow,
    StyleStripColumn,
}

impl EditorControl {
    pub fn tooltip_parts(self, topmost: bool) -> Option<(&'static str, &'static [&'static str])> {
        match self {
            Self::ToggleTopmost => Some((
                if topmost {
                    "取消置顶"
                } else {
                    "窗口置顶"
                },
                &[],
            )),
            Self::Minimize => Some(("最小化", &[])),
            Self::Close => Some(("关闭", &["Esc"])),
            Self::ZoomReset => Some(("切换适应窗口 / 100%", &["Ctrl+0"])),
            Self::Tool(EditorTool::StripCut) => Some(("条带裁切（再次点击切回拖动）", &[])),
            Self::Tool(EditorTool::RectCrop) => Some(("框选裁剪（再次点击切回拖动）", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Shape)) => Some(("图形标注", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Arrow)) => Some(("箭头", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Pen)) => Some(("画笔", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Mosaic)) => Some(("马赛克 / 模糊", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Text)) => Some(("文字", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Step)) => Some(("序号", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Eraser)) => Some(("橡皮擦", &[])),
            Self::Undo => Some(("撤销", &["Ctrl+Z"])),
            Self::Redo => Some(("重做", &["Ctrl+Y"])),
            Self::Pin => Some(("贴图到桌面", &[])),
            Self::Save => Some(("保存图片", &["Ctrl+S"])),
            Self::Copy => Some(("复制图片", &["Ctrl+C"])),
            Self::OpenFile => Some(("打开本地图片", &["Ctrl+O"])),
            Self::Split => Some(("分割长图", &[])),
            Self::RotateCcw => Some(("逆时针旋转 90°", &["Ctrl+Shift+R"])),
            Self::RotateCw => Some(("顺时针旋转 90°", &["Ctrl+R"])),
            Self::FlipHorizontal => Some(("水平翻转", &["Ctrl+Shift+H"])),
            Self::FlipVertical => Some(("垂直翻转", &["Ctrl+Shift+V"])),
            Self::ExtendRows => Some(("向下扩展 32px 白边（扩展行）", &[])),
            Self::ExtendColumns => Some(("向右扩展 32px 白边（扩展列）", &[])),
            Self::StyleShapeRect => Some(("矩形", &[])),
            Self::StyleShapeEllipse => Some(("椭圆", &[])),
            Self::StyleShapeFilled => Some(("切换填充 / 描边", &[])),
            Self::StyleMosaicRect => Some(("框选拖拽打码", &[])),
            Self::StyleMosaicBrush => Some(("画笔涂抹打码", &[])),
            Self::StyleMosaicPixelate => Some(("像素马赛克", &[])),
            Self::StyleMosaicBlur => Some(("高斯模糊", &[])),
            Self::StyleTextBold => Some(("加粗", &[])),
            Self::StyleSizeMinus => Some(("减小粗细 / 字号", &[])),
            Self::StyleSizePlus => Some(("增大粗细 / 字号", &[])),
            Self::StyleStripAuto => Some(("自动按拖拽方向裁切行或列", &[])),
            Self::StyleStripRow => Some(("锁定裁剪行（删减横向整行）", &[])),
            Self::StyleStripColumn => Some(("锁定裁剪列（删减纵向整列）", &[])),
            Self::ConfirmCut | Self::StyleColor(_) | Self::Tool(EditorTool::Annotate(_)) => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ControlHit {
    pub id: EditorControl,
    pub rect: PhysicalRect,
}

/// 编辑器完整几何布局（每帧根据客户区宽高与当前工具状态纯函数计算）。
pub struct EditorLayout {
    pub scale: f32,
    pub width: i32,
    pub height: i32,
    pub title_h: i32,
    pub footer_h: i32,
    pub canvas_rect: PhysicalRect,
    pub style_bar_rect: Option<PhysicalRect>,
    pub dividers: Vec<i32>,
    pub hits: Vec<ControlHit>,
}

impl EditorLayout {
    pub fn compute(width: i32, height: i32, scale: f32, doc: &ImageEditorDoc) -> Self {
        let s = scale.clamp(1.0, 3.0);
        let title_h = (42.0 * s).round() as i32;
        let footer_h = (48.0 * s).round() as i32;
        let pad_x = (14.0 * s).round() as i32;
        let canvas_w = (width - pad_x * 2).max(120);
        let canvas_h = (height - title_h - footer_h).max(120);
        let canvas_rect = PhysicalRect::new(pad_x, title_h, canvas_w as u32, canvas_h as u32);

        let mut hits = Vec::with_capacity(32);
        let mut dividers = Vec::with_capacity(4);

        // 1. 顶部右侧窗口按钮：置顶、最小化、关闭
        let cap_w = (32.0 * s).round() as i32;
        let cap_h = (28.0 * s).round() as i32;
        let cap_gap = (4.0 * s).round() as i32;
        let cap_y = (title_h - cap_h) / 2;
        let close_x = width - pad_x - cap_w;
        let min_x = close_x - cap_gap - cap_w;
        let pin_x = min_x - cap_gap - cap_w;
        hits.push(ControlHit {
            id: EditorControl::ToggleTopmost,
            rect: PhysicalRect::new(pin_x, cap_y, cap_w as u32, cap_h as u32),
        });
        hits.push(ControlHit {
            id: EditorControl::Minimize,
            rect: PhysicalRect::new(min_x, cap_y, cap_w as u32, cap_h as u32),
        });
        hits.push(ControlHit {
            id: EditorControl::Close,
            rect: PhysicalRect::new(close_x, cap_y, cap_w as u32, cap_h as u32),
        });

        // 1.1 标题栏左侧文字按钮：「打开图片…」与「分割长图」
        let icon_sz = (22.0 * s).round() as i32;
        let title_text_x = pad_x + icon_sz + (8.0 * s).round() as i32;
        let title_text_w =
            measure_text_width("图像编辑", TextStyle::UiBodySemibold, s).ceil() as i32;
        let text_btn_h = (24.0 * s).round().max(18.0) as i32;
        let text_btn_y = (title_h - text_btn_h) / 2;
        let text_btn_pad = (8.0 * s).round() as i32;
        let text_btn_gap = (4.0 * s).round() as i32;
        let mut text_btn_x = title_text_x + title_text_w + (8.0 * s).round() as i32;
        for (id, label) in [
            (EditorControl::OpenFile, "打开图片…"),
            (EditorControl::Split, "分割长图"),
        ] {
            let label_w = measure_text_width(label, TextStyle::UiCaption, s).ceil() as i32;
            let btn_w = (label_w + text_btn_pad * 2).max((28.0 * s).round() as i32);
            hits.push(ControlHit {
                id,
                rect: PhysicalRect::new(text_btn_x, text_btn_y, btn_w as u32, text_btn_h as u32),
            });
            text_btn_x += btn_w + text_btn_gap;
        }

        // 1.2 图像变换操作统一放在底部工具栏（旋转 / 翻转 / 扩展），标题栏只保留窗口按钮

        // 2. 底部状态栏左侧：缩放比例点击区 + 拖动/编辑模式徽标
        let footer_y = height - footer_h;
        let zoom_text = format!("缩放: {}%", doc.viewport.zoom_percent());
        let zoom_w = measure_text_width(&zoom_text, TextStyle::UiRegular, s).ceil() as i32
            + (12.0 * s).round() as i32;
        let stat_h = (26.0 * s).round() as i32;
        let stat_y = footer_y + (footer_h - stat_h) / 2;
        hits.push(ControlHit {
            id: EditorControl::ZoomReset,
            rect: PhysicalRect::new(
                pad_x - (4.0 * s).round() as i32,
                stat_y,
                zoom_w as u32,
                stat_h as u32,
            ),
        });

        // 3. 底部栏右侧：紧凑单排工具、图像变换与导出操作栏（窄窗时按档位收缩以保持单行）
        let groups: [&[EditorControl]; 5] = [
            &[
                EditorControl::Tool(EditorTool::StripCut),
                EditorControl::Tool(EditorTool::RectCrop),
            ],
            &[
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Shape)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Arrow)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Pen)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Mosaic)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Text)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Step)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Eraser)),
            ],
            &[
                EditorControl::RotateCcw,
                EditorControl::RotateCw,
                EditorControl::FlipHorizontal,
                EditorControl::FlipVertical,
                EditorControl::ExtendRows,
                EditorControl::ExtendColumns,
            ],
            &[EditorControl::Undo, EditorControl::Redo],
            &[EditorControl::Pin, EditorControl::Save, EditorControl::Copy],
        ];

        let total_btns: usize = groups.iter().map(|g| g.len()).sum();
        let total_gaps = total_btns.saturating_sub(groups.len());
        let bar_min_x = pad_x + (170.0 * s).round() as i32;
        let avail_w = (width - pad_x - bar_min_x).max(200);
        // 从 30dp 起逐步收缩到 20dp，保证在 720dp 最小窗口下也能单行放下全部操作。
        let mut chosen = (
            (30.0 * s).round() as i32,
            (3.0 * s).round() as i32,
            (11.0 * s).round() as i32,
        );
        let mut k = 30;
        while k >= 20 {
            let size = (k as f32 * s).round() as i32;
            let gap = ((if k >= 26 { 3.0 } else { 2.0 }) * s).round() as i32;
            let div = ((if k >= 26 { 11.0 } else { 8.0 }) * s).round() as i32;
            let total = total_btns as i32 * size
                + total_gaps as i32 * gap
                + (groups.len() as i32 - 1) * div;
            chosen = (size, gap, div);
            if total <= avail_w || k == 20 {
                break;
            }
            k -= 1;
        }
        let (btn_sz, btn_gap, div_w) = chosen;
        let btn_y = footer_y + (footer_h - btn_sz) / 2;
        let bar_w = total_btns as i32 * btn_sz
            + total_gaps as i32 * btn_gap
            + (groups.len() as i32 - 1) * div_w;
        let mut bx = (width - pad_x - bar_w).max(bar_min_x);

        for (gi, group) in groups.iter().enumerate() {
            if gi > 0 {
                dividers.push(bx + div_w / 2);
                bx += div_w;
            }
            for (bi, &ctrl) in group.iter().enumerate() {
                if bi > 0 {
                    bx += btn_gap;
                }
                hits.push(ControlHit {
                    id: ctrl,
                    rect: PhysicalRect::new(bx, btn_y, btn_sz as u32, btn_sz as u32),
                });
                bx += btn_sz;
            }
        }

        // 4. 仅当工具栏选中了需要二级选项的工具时，在画布底部居中排布悬浮胶囊条
        let style_bar_rect = match doc.active_tool {
            Some(EditorTool::StripCut) => Some(layout_strip_axis_bar(canvas_rect, s, &mut hits)),
            Some(EditorTool::Annotate(kind)) => {
                Some(layout_annotation_style_bar(canvas_rect, s, kind, &mut hits))
            }
            Some(EditorTool::RectCrop) | None => None,
        };

        // 5. 若存在待确认的条带裁切 / 框选裁剪，追加居中悬浮「裁剪」按钮（最高命中优先级）
        if let Some(cut_rc) = doc.cut_confirm_button_rect(canvas_rect, s) {
            hits.push(ControlHit {
                id: EditorControl::ConfirmCut,
                rect: cut_rc,
            });
        }

        Self {
            scale: s,
            width,
            height,
            title_h,
            footer_h,
            canvas_rect,
            style_bar_rect,
            dividers,
            hits,
        }
    }

    /// 倒序命中测试，确保悬浮按钮（「裁剪」胶囊与样式条）优先于底层控件响应。
    pub fn hit_test(&self, pt: PhysicalPoint) -> Option<ControlHit> {
        self.hits
            .iter()
            .rev()
            .copied()
            .find(|h| h.rect.contains(pt))
    }

    pub fn is_titlebar_drag_area(&self, pt: PhysicalPoint) -> bool {
        pt.y >= 0 && pt.y < self.title_h && self.hit_test(pt).is_none()
    }

    /// 仅原地刷新悬浮「裁剪」确认按钮的命中矩形，避免拖拽画布时每帧全量重建布局与测字。
    pub fn sync_cut_confirm_button(&mut self, doc: &ImageEditorDoc) {
        let next = doc.cut_confirm_button_rect(self.canvas_rect, self.scale);
        let existing = self
            .hits
            .iter()
            .position(|h| h.id == EditorControl::ConfirmCut);
        match (existing, next) {
            (Some(idx), Some(rect)) => self.hits[idx].rect = rect,
            (Some(idx), None) => {
                self.hits.remove(idx);
            }
            (None, Some(rect)) => {
                self.hits.push(ControlHit {
                    id: EditorControl::ConfirmCut,
                    rect,
                });
            }
            (None, None) => {}
        }
    }

    /// 返回包含圆角画布框外缘 1px 抗锯齿描边在内的局部重绘矩形。
    pub fn canvas_paint_rect(&self) -> PhysicalRect {
        let x0 = (self.canvas_rect.x - 1).max(0);
        let y0 = (self.canvas_rect.y - 1).max(0);
        let x1 = (self.canvas_rect.right() + 1).min(self.width);
        let y1 = (self.canvas_rect.bottom() + 1).min(self.height);
        PhysicalRect::new(x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32)
    }
}

fn layout_strip_axis_bar(
    canvas_rect: PhysicalRect,
    s: f32,
    hits: &mut Vec<ControlHit>,
) -> PhysicalRect {
    let pill_h = (34.0 * s).round() as i32;
    let pad_x = (8.0 * s).round() as i32;
    let btn_h = (24.0 * s).round() as i32;
    let gap = (4.0 * s).round() as i32;
    let w_auto = (46.0 * s).round() as i32;
    let w_axis = (56.0 * s).round() as i32;
    let pill_w = pad_x * 2 + w_auto + w_axis * 2 + gap * 2;
    let px = canvas_rect.x + (canvas_rect.width as i32 - pill_w) / 2;
    let py = (canvas_rect.bottom() - pill_h - (12.0 * s).round() as i32).max(canvas_rect.y + 8);
    let by = py + (pill_h - btn_h) / 2;

    let mut cx = px + pad_x;
    for (id, bw) in [
        (EditorControl::StyleStripAuto, w_auto),
        (EditorControl::StyleStripRow, w_axis),
        (EditorControl::StyleStripColumn, w_axis),
    ] {
        hits.push(ControlHit {
            id,
            rect: PhysicalRect::new(cx, by, bw as u32, btn_h as u32),
        });
        cx += bw + gap;
    }
    PhysicalRect::new(px, py, pill_w as u32, pill_h as u32)
}

fn layout_annotation_style_bar(
    canvas_rect: PhysicalRect,
    s: f32,
    kind: ToolKind,
    hits: &mut Vec<ControlHit>,
) -> PhysicalRect {
    let pill_h = (36.0 * s).round() as i32;
    let pad_x = (10.0 * s).round() as i32;
    let btn = (26.0 * s).round() as i32;
    let gap = (4.0 * s).round() as i32;
    let dot = (18.0 * s).round() as i32;
    let dot_gap = (6.0 * s).round() as i32;
    let val_w = (30.0 * s).round() as i32;
    let div_w = (10.0 * s).round() as i32;

    let has_colors = !matches!(kind, ToolKind::Mosaic | ToolKind::Eraser);
    let mut inner_w = 0i32;

    if kind == ToolKind::Shape {
        inner_w += btn * 3 + gap * 2 + div_w;
    } else if kind == ToolKind::Mosaic {
        inner_w += btn * 2 + gap + div_w + (54.0 * s).round() as i32 * 2 + gap + div_w;
    } else if kind == ToolKind::Text {
        inner_w += btn + div_w;
    }

    if has_colors {
        inner_w += 6 * dot + 5 * dot_gap + div_w;
    }
    // 粗细 / 字号 / 强度步进器 (- value +)
    inner_w += btn * 2 + val_w + gap * 2;

    let pill_w = inner_w + pad_x * 2;
    let px = canvas_rect.x + (canvas_rect.width as i32 - pill_w) / 2;
    let py = (canvas_rect.bottom() - pill_h - (12.0 * s).round() as i32).max(canvas_rect.y + 8);
    let pill_rect = PhysicalRect::new(px, py, pill_w as u32, pill_h as u32);

    let mut cx = px + pad_x;
    let by = py + (pill_h - btn) / 2;

    if kind == ToolKind::Shape {
        for ctrl in [
            EditorControl::StyleShapeRect,
            EditorControl::StyleShapeEllipse,
            EditorControl::StyleShapeFilled,
        ] {
            hits.push(ControlHit {
                id: ctrl,
                rect: PhysicalRect::new(cx, by, btn as u32, btn as u32),
            });
            cx += btn + gap;
        }
        cx = cx - gap + div_w;
    } else if kind == ToolKind::Mosaic {
        for ctrl in [
            EditorControl::StyleMosaicRect,
            EditorControl::StyleMosaicBrush,
        ] {
            hits.push(ControlHit {
                id: ctrl,
                rect: PhysicalRect::new(cx, by, btn as u32, btn as u32),
            });
            cx += btn + gap;
        }
        cx = cx - gap + div_w;
        let seg_w = (54.0 * s).round() as i32;
        for ctrl in [
            EditorControl::StyleMosaicPixelate,
            EditorControl::StyleMosaicBlur,
        ] {
            hits.push(ControlHit {
                id: ctrl,
                rect: PhysicalRect::new(cx, by, seg_w as u32, btn as u32),
            });
            cx += seg_w + gap;
        }
        cx = cx - gap + div_w;
    } else if kind == ToolKind::Text {
        hits.push(ControlHit {
            id: EditorControl::StyleTextBold,
            rect: PhysicalRect::new(cx, by, btn as u32, btn as u32),
        });
        cx += btn + div_w;
    }

    if has_colors {
        let dy = py + (pill_h - dot) / 2;
        for i in 0..6 {
            hits.push(ControlHit {
                id: EditorControl::StyleColor(i),
                rect: PhysicalRect::new(cx, dy, dot as u32, dot as u32),
            });
            cx += dot + dot_gap;
        }
        cx = cx - dot_gap + div_w;
    }

    hits.push(ControlHit {
        id: EditorControl::StyleSizeMinus,
        rect: PhysicalRect::new(cx, by, btn as u32, btn as u32),
    });
    cx += btn + gap + val_w + gap;
    hits.push(ControlHit {
        id: EditorControl::StyleSizePlus,
        rect: PhysicalRect::new(cx, by, btn as u32, btn as u32),
    });

    pill_rect
}

/// 持久化 GDI 双缓冲位图：仅在窗口尺寸变化时重建 `DIBSection`，
/// 避免每次鼠标拖拽 `WM_PAINT` 都反复向内核申请/释放多兆字节位图与整窗拷贝。
pub struct EditorBackBuffer {
    mem_dc: HDC,
    bitmap: HBITMAP,
    prev: HGDIOBJ,
    bits: *mut u8,
    byte_len: usize,
    width: i32,
    height: i32,
}

impl EditorBackBuffer {
    pub fn new(width: i32, height: i32) -> Result<Self, windows::core::Error> {
        let width = width.max(1);
        let height = height.max(1);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        unsafe {
            let mem_dc = CreateCompatibleDC(HDC::default());
            if mem_dc.is_invalid() {
                return Err(windows::core::Error::from_win32());
            }
            let mut bits = null_mut();
            let bitmap = match CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) => bmp,
                Err(err) => {
                    let _ = DeleteDC(mem_dc);
                    return Err(err);
                }
            };
            let prev = SelectObject(mem_dc, bitmap);
            Ok(Self {
                mem_dc,
                bitmap,
                prev,
                bits: bits as *mut u8,
                byte_len: (width as usize) * (height as usize) * 4,
                width,
                height,
            })
        }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    pub fn mem_dc(&self) -> HDC {
        self.mem_dc
    }

    pub fn pixels_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.byte_len) }
    }

    /// 仅将 `dirty` 矩形区域从持久化后备缓冲贴到窗口 DC。
    pub fn present(&self, dst_hdc: HDC, dirty: PhysicalRect) {
        let x0 = dirty.x.clamp(0, self.width);
        let y0 = dirty.y.clamp(0, self.height);
        let x1 = dirty.right().clamp(x0, self.width);
        let y1 = dirty.bottom().clamp(y0, self.height);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        unsafe {
            let _ = BitBlt(
                dst_hdc,
                x0,
                y0,
                x1 - x0,
                y1 - y0,
                self.mem_dc,
                x0,
                y0,
                SRCCOPY,
            );
        }
    }
}

impl Drop for EditorBackBuffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.prev);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

/// 编辑器增量重绘范围：拖拽画布时跳过顶栏/底栏与全部矢量图标重绘，保持高帧率。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderScope {
    Full,
    CanvasOnly,
}

/// 马赛克及前序标注都可能读取视口外的源像素，部分图块无法形成完整缓存键。
fn canvas_has_mosaic(canvas: &AnnotationCanvas) -> bool {
    canvas
        .items
        .iter()
        .chain(canvas.draft.iter())
        .any(|item| matches!(item, Annotation::Mosaic { .. }))
}

/// 非马赛克标注使用的局部图块范围；含马赛克时由调用方改用完整合成帧。
fn annotation_tile_rect(img_w: u32, img_h: u32, vis_src: PhysicalRect) -> PhysicalRect {
    let img_w = img_w as i32;
    let img_h = img_h as i32;
    let vis_pixels = (vis_src.width as u64) * (vis_src.height as u64);
    let pad = if vis_pixels <= 2_500_000 { 192 } else { 0 };
    let tx0 = (vis_src.x - pad).clamp(0, (img_w - 1).max(0));
    let ty0 = (vis_src.y - pad).clamp(0, (img_h - 1).max(0));
    let tx1 = (vis_src.right() + pad).clamp((tx0 + 1).min(img_w), img_w);
    let ty1 = (vis_src.bottom() + pad).clamp((ty0 + 1).min(img_h), img_h);
    PhysicalRect::new(
        tx0,
        ty0,
        (tx1 - tx0).max(1) as u32,
        (ty1 - ty0).max(1) as u32,
    )
}

/// 带标注局部图块缓存：向四周预留平滑平移余量，避免带标注拖拽平移时每像素重建图块。
#[derive(Default)]
struct AnnotationTileCache {
    frame_epoch: u64,
    canvas_fp: u64,
    src_rect: PhysicalRect,
    bgra: Vec<u8>,
}

impl AnnotationTileCache {
    /// 返回 `(像素切片, 缓冲宽度, 缓冲高度, 缓冲左上角在原图中的偏移)`。
    fn ensure<'a>(
        &'a mut self,
        doc: &'a ImageEditorDoc,
        vis_src: PhysicalRect,
    ) -> (&'a [u8], usize, usize, PhysicalPoint) {
        if !doc.canvas.has_renderables() {
            return (
                &doc.frame.bgra,
                doc.width() as usize,
                doc.height() as usize,
                PhysicalPoint::new(0, 0),
            );
        }
        let fp = doc.canvas.render_fingerprint();
        let has_mosaic = canvas_has_mosaic(&doc.canvas);
        let full_rect = PhysicalRect::new(0, 0, doc.width(), doc.height());
        // 含马赛克时只有完整合成帧才能安全跨视口复用；其他标注保留原局部缓存。
        let required_rect = if has_mosaic { full_rect } else { vis_src };
        let cached_w = self.src_rect.width as usize;
        let cached_h = self.src_rect.height as usize;
        if self.frame_epoch == doc.frame_epoch
            && self.canvas_fp == fp
            && rect_contains(self.src_rect, required_rect)
            && self.bgra.len() == cached_w * cached_h * 4
        {
            return (
                &self.bgra,
                cached_w,
                cached_h,
                PhysicalPoint::new(self.src_rect.x, self.src_rect.y),
            );
        }

        let tile_rect = if has_mosaic {
            full_rect
        } else {
            annotation_tile_rect(doc.width(), doc.height(), vis_src)
        };

        let tw = tile_rect.width as usize;
        let th = tile_rect.height as usize;
        let byte_len = tw * th * 4;
        if self.bgra.len() != byte_len {
            self.bgra.resize(byte_len, 0);
        }
        let full_stride = doc.width() as usize * 4;
        let row_bytes = tw * 4;
        for r in 0..th {
            let src_off = (tile_rect.y as usize + r) * full_stride + tile_rect.x as usize * 4;
            let dst_off = r * row_bytes;
            self.bgra[dst_off..dst_off + row_bytes]
                .copy_from_slice(&doc.frame.bgra[src_off..src_off + row_bytes]);
        }
        let origin = PhysicalPoint::new(tile_rect.x, tile_rect.y);
        doc.canvas.render_onto(
            &mut self.bgra,
            tw,
            th,
            origin,
            None,
            Some(PhysicalPoint::new(0, 0)),
        );
        self.frame_epoch = doc.frame_epoch;
        self.canvas_fp = fp;
        self.src_rect = tile_rect;
        (&self.bgra, tw, th, origin)
    }
}

/// 画布视口缩放结果缓存：平移拖拽时原地滚动已有像素，仅重采样新露出的边缘细条；
/// 条带裁切/框选裁剪拖拽时 100% 命中零重采样直接拷贝。
#[derive(Default)]
struct ViewportImageCache {
    valid: bool,
    frame_epoch: u64,
    canvas_fp: Option<u64>,
    zoom_bits: u32,
    canvas_rect: PhysicalRect,
    sx: f32,
    sy: f32,
    img_vis: PhysicalRect,
    bgra: Vec<u8>,
}

/// 重采样 X 轴查找表复用缓冲，避免每帧堆分配。
#[derive(Default)]
struct ResampleLuts {
    box_x: Vec<(usize, usize)>,
    bilinear_x: Vec<(usize, usize, u32)>,
    nearest_x: Vec<usize>,
}

/// 图像编辑器渲染缓存集合（带标注图块缓存 + 视口滚动平移缓存 + X 轴采样表复用）。
#[derive(Default)]
pub struct CompositeCache {
    tile: AnnotationTileCache,
    viewport: ViewportImageCache,
    luts: ResampleLuts,
}

#[inline]
fn rect_contains(outer: PhysicalRect, inner: PhysicalRect) -> bool {
    inner.width > 0
        && inner.height > 0
        && inner.x >= outer.x
        && inner.y >= outer.y
        && inner.right() <= outer.right()
        && inner.bottom() <= outer.bottom()
}

/// 计算矩形差集 `outer \ inner`，返回至多 4 个互不重叠的条带矩形。
fn rect_difference(outer: PhysicalRect, inner: PhysicalRect) -> [Option<PhysicalRect>; 4] {
    if outer.width == 0 || outer.height == 0 {
        return [None; 4];
    }
    let Some(cut) = outer.intersect(&inner) else {
        return [Some(outer), None, None, None];
    };
    let mut out = [None; 4];
    let mut n = 0;
    if cut.y > outer.y {
        out[n] = Some(PhysicalRect::new(
            outer.x,
            outer.y,
            outer.width,
            (cut.y - outer.y) as u32,
        ));
        n += 1;
    }
    if cut.bottom() < outer.bottom() {
        out[n] = Some(PhysicalRect::new(
            outer.x,
            cut.bottom(),
            outer.width,
            (outer.bottom() - cut.bottom()) as u32,
        ));
        n += 1;
    }
    if cut.x > outer.x {
        out[n] = Some(PhysicalRect::new(
            outer.x,
            cut.y,
            (cut.x - outer.x) as u32,
            cut.height,
        ));
        n += 1;
    }
    if cut.right() < outer.right() {
        out[n] = Some(PhysicalRect::new(
            cut.right(),
            cut.y,
            (outer.right() - cut.right()) as u32,
            cut.height,
        ));
    }
    out
}

/// 将完整或局部图像编辑器帧光栅化到持久化双缓冲位图并叠加 DirectWrite 文本。
#[allow(clippy::too_many_arguments)]
pub fn render_editor_to_backbuffer(
    backbuffer: &mut EditorBackBuffer,
    fonts: &FontSet,
    layout: &EditorLayout,
    doc: &ImageEditorDoc,
    cache: &mut CompositeCache,
    topmost: bool,
    hovered: Option<EditorControl>,
    scope: RenderScope,
) {
    let w = layout.width;
    let h = layout.height;
    let s = layout.scale;
    if w <= 0 || h <= 0 || backbuffer.size() != (w, h) {
        return;
    }

    let mut texts = Vec::with_capacity(16);
    {
        let mut surface = Surface::new(w as usize, h as usize, backbuffer.pixels_mut());
        rasterize_editor_pixels(
            &mut surface,
            layout,
            doc,
            cache,
            topmost,
            hovered,
            scope,
            &mut texts,
        );
    }

    if !texts.is_empty() {
        fonts.draw_runs(backbuffer.mem_dc(), &texts);
    }

    if scope == RenderScope::Full {
        let tooltip_target = hovered.and_then(|id| {
            let (label, keys) = id.tooltip_parts(topmost)?;
            let hit = layout.hits.iter().find(|h| h.id == id)?;
            Some((hit.rect, label, keys))
        });
        if let Some((btn_rc, label, keys)) = tooltip_target {
            let mut overlay_texts = Vec::with_capacity(4);
            {
                let mut surface = Surface::new(w as usize, h as usize, backbuffer.pixels_mut());
                let (tip_w, tip_h, _, _) = measure_tooltip(label, keys, s);
                let gap = (6.0 * s).round() as i32;
                let tx = (btn_rc.x + btn_rc.width as i32 / 2 - tip_w / 2)
                    .clamp(8, (w - tip_w - 8).max(8));
                let ty = if btn_rc.y - gap - tip_h >= 6 {
                    btn_rc.y - gap - tip_h
                } else {
                    (btn_rc.bottom() + gap).min((h - tip_h - 6).max(6))
                };
                let tip_rc = PhysicalRect::new(tx, ty, tip_w as u32, tip_h as u32);
                draw_tooltip_card(
                    &mut surface,
                    tip_rc,
                    label,
                    keys,
                    s,
                    true,
                    &mut overlay_texts,
                );
            }
            if !overlay_texts.is_empty() {
                fonts.draw_runs(backbuffer.mem_dc(), &overlay_texts);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_editor_pixels(
    surface: &mut Surface<'_>,
    layout: &EditorLayout,
    doc: &ImageEditorDoc,
    cache: &mut CompositeCache,
    topmost: bool,
    hovered: Option<EditorControl>,
    scope: RenderScope,
    texts: &mut Vec<TextRun>,
) {
    let w = layout.width;
    let h = layout.height;
    let s = layout.scale;
    let canvas_rc = layout.canvas_rect;
    let canvas_r = 10.0 * s;

    match scope {
        RenderScope::Full => {
            surface.fill_rect(0, 0, w, h, WHITE);
        }
        RenderScope::CanvasOnly => {
            // 先用纯白清理画布框外缘 1px 描边环，防止重复抗锯齿叠加变深。
            let paint_rc = layout.canvas_paint_rect();
            for halo in rect_difference(paint_rc, canvas_rc).into_iter().flatten() {
                surface.fill_rect(halo.x, halo.y, halo.width as i32, halo.height as i32, WHITE);
            }
        }
    }

    // 1. 中央圆角点阵画布背景（跳过被不透明图像完全覆盖的内部区域，显著减少大窗过绘）
    let (sx, sy, sw, sh) = doc
        .viewport
        .image_screen_rect(canvas_rc, doc.width(), doc.height());
    let img_screen_rc = PhysicalRect::new(
        sx.floor() as i32,
        sy.floor() as i32,
        sw.ceil().max(1.0) as u32,
        sh.ceil().max(1.0) as u32,
    );
    let opaque_img_vis = viewport_opaque_rect(
        canvas_rc,
        surface.width() as i32,
        surface.height() as i32,
        sx,
        sy,
        sw,
        sh,
        doc.viewport.zoom,
        doc.width() as i32,
        doc.height() as i32,
    );

    if let Some(ov) = opaque_img_vis {
        for strip in rect_difference(canvas_rc, ov).into_iter().flatten() {
            surface.fill_rect(
                strip.x,
                strip.y,
                strip.width as i32,
                strip.height as i32,
                CANVAS_BG,
            );
        }
    } else {
        surface.fill_rect(
            canvas_rc.x,
            canvas_rc.y,
            canvas_rc.width as i32,
            canvas_rc.height as i32,
            CANVAS_BG,
        );
    }
    draw_dotted_grid(surface, canvas_rc, opaque_img_vis, s);

    // 2. 图像外投影（仅绘四周外露细条，跳过图像内部）与高质量缩放绘制
    draw_image_shadow_clipped(surface, img_screen_rc, canvas_rc, opaque_img_vis);
    blit_viewport_image(surface, doc, cache, canvas_rc, sx, sy, sw, sh);

    // 3. 条带裁切（红色半透明带 + 虚线边界）或框选裁剪遮罩
    if let Some(sel) = doc
        .strip
        .filter(|st| st.is_valid(doc.width(), doc.height()))
    {
        draw_strip_cut_overlay(
            surface,
            canvas_rc,
            sx,
            sy,
            sw,
            sh,
            doc.viewport.zoom,
            sel,
            s,
        );
    } else if let Some(rc) = doc.crop_rect.filter(|r| r.width >= 8 && r.height >= 8) {
        draw_rect_crop_overlay(surface, canvas_rc, img_screen_rc, doc, rc, s, texts);
    }

    // 4. 清理画布四角外溢像素并描边圆角画布框
    clip_rounded_corners_to_white(surface, canvas_rc, canvas_r);
    surface.stroke_rounded_rect(canvas_rc, canvas_r, 1.0, TOOLBAR_BORDER);

    // 5. 悬浮白色圆角「裁剪」确认胶囊按钮
    if let Some(cut_hit) = layout
        .hits
        .iter()
        .find(|h| h.id == EditorControl::ConfirmCut)
    {
        let is_hov = hovered == Some(EditorControl::ConfirmCut);
        let pill_r = cut_hit.rect.height as f32 * 0.5;
        surface.draw_soft_shadow(cut_hit.rect, pill_r, (2.5 * s).round() as i32);
        surface.fill_rounded_rect(
            cut_hit.rect,
            pill_r,
            if is_hov { TOOLBAR_ACTIVE } else { WHITE },
        );
        surface.stroke_rounded_rect(
            cut_hit.rect,
            pill_r,
            1.0,
            if is_hov { ACCENT } else { TOOLBAR_BORDER },
        );
        texts.push(TextRun {
            x: cut_hit.rect.x,
            y: cut_hit.rect.y,
            width: cut_hit.rect.width as i32,
            height: cut_hit.rect.height as i32,
            text: "裁剪".into(),
            style: TextStyle::UiBodySemibold,
            align: TextAlign::Center,
            color: if is_hov { ACCENT } else { TOOLBAR_ICON },
        });
    }

    // 6. 悬浮二级选项条（选中条带裁切或标注工具时展示）
    if let Some(bar_rc) = layout.style_bar_rect {
        match doc.active_tool {
            Some(EditorTool::StripCut) => {
                draw_strip_axis_bar(surface, bar_rc, layout, doc, hovered, texts);
            }
            Some(EditorTool::Annotate(kind)) => {
                draw_annotation_style_bar(surface, bar_rc, layout, doc, kind, hovered, texts);
            }
            Some(EditorTool::RectCrop) | None => {}
        }
    }

    if scope == RenderScope::CanvasOnly {
        return;
    }

    // 7. 顶部自定义白底标题栏（绘制真实 PureShot 应用图标，与调色板和任务栏统一）
    let pad_x = (14.0 * s).round() as i32;
    let icon_sz = (22.0 * s).round() as i32;
    let icon_rect = PhysicalRect::new(
        pad_x,
        (layout.title_h - icon_sz) / 2,
        icon_sz as u32,
        icon_sz as u32,
    );
    draw_app_icon(surface, icon_rect);

    let title_x = icon_rect.right() + (8.0 * s).round() as i32;
    let title_right = layout
        .hits
        .iter()
        .find(|h| h.id == EditorControl::OpenFile)
        .map(|h| h.rect.x - (6.0 * s).round() as i32)
        .unwrap_or_else(|| {
            layout
                .hits
                .iter()
                .find(|h| h.id == EditorControl::ToggleTopmost)
                .map(|h| h.rect.x - (10.0 * s).round() as i32)
                .unwrap_or(w - 120)
        });
    texts.push(TextRun {
        x: title_x,
        y: 0,
        width: (title_right - title_x).max(60),
        height: layout.title_h,
        text: "图像编辑".into(),
        style: TextStyle::UiBodySemibold,
        align: TextAlign::LeftEllipsis,
        color: TOOLBAR_ICON,
    });

    // 8. 底部状态信息（缩放比例 + 图像像素尺寸）与工具栏分组分隔线
    let footer_y = h - layout.footer_h;
    let zoom_hit = layout
        .hits
        .iter()
        .find(|hit| hit.id == EditorControl::ZoomReset);
    if let Some(zh) = zoom_hit {
        let z_hov = hovered == Some(EditorControl::ZoomReset);
        if z_hov {
            surface.fill_rounded_rect(zh.rect, 6.0 * s, TOOLBAR_HOVER);
        }
        texts.push(TextRun {
            x: zh.rect.x,
            y: footer_y,
            width: zh.rect.width as i32,
            height: layout.footer_h,
            text: format!("缩放: {}%", doc.viewport.zoom_percent()),
            style: TextStyle::UiRegular,
            align: TextAlign::Center,
            color: if z_hov { ACCENT } else { TEXT_MUTED },
        });
        let dim_x = zh.rect.right() + (12.0 * s).round() as i32;
        texts.push(TextRun {
            x: dim_x,
            y: footer_y,
            width: (180.0 * s).round() as i32,
            height: layout.footer_h,
            text: format!("尺寸: {} x {}", doc.width(), doc.height()),
            style: TextStyle::UiRegular,
            align: TextAlign::Left,
            color: TEXT_MUTED,
        });
    }

    let div_y = footer_y + (13.0 * s).round() as i32;
    let div_h = (layout.footer_h - (26.0 * s).round() as i32).max(12);
    for &dx in &layout.dividers {
        surface.fill_rect(dx, div_y, 1, div_h, TOOLBAR_BORDER);
    }

    // 9. 绘制顶部窗口按钮、标题栏文字按钮与底部全部图标按钮
    draw_chrome_and_toolbar_buttons(surface, layout, doc, topmost, hovered);
    draw_title_text_buttons(surface, layout, hovered, texts);

    // 10. 无边框窗口细外边框（浅色桌面下边界更利落）
    surface.stroke_rounded_rect(
        PhysicalRect::new(0, 0, w as u32, h as u32),
        8.0 * s,
        1.0,
        TOOLBAR_BORDER,
    );
}

#[allow(clippy::too_many_arguments)]
fn viewport_opaque_rect(
    canvas_rc: PhysicalRect,
    surf_w: i32,
    surf_h: i32,
    sx: f32,
    sy: f32,
    sw: f32,
    sh: f32,
    zoom: f32,
    img_w: i32,
    img_h: i32,
) -> Option<PhysicalRect> {
    if img_w <= 0 || img_h <= 0 || sw <= 0.5 || sh <= 0.5 {
        return None;
    }
    let (x0, y0, x1, y1) = if (zoom - 1.0).abs() < 0.004 {
        let ix = sx.round() as i32;
        let iy = sy.round() as i32;
        (
            ix.max(canvas_rc.x).max(0),
            iy.max(canvas_rc.y).max(0),
            (ix + img_w).min(canvas_rc.right()).min(surf_w),
            (iy + img_h).min(canvas_rc.bottom()).min(surf_h),
        )
    } else {
        (
            (sx.floor() as i32).max(canvas_rc.x).max(0),
            (sy.floor() as i32).max(canvas_rc.y).max(0),
            (sx + sw)
                .ceil()
                .min(canvas_rc.right() as f32)
                .min(surf_w as f32) as i32,
            (sy + sh)
                .ceil()
                .min(canvas_rc.bottom() as f32)
                .min(surf_h as f32) as i32,
        )
    };
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some(PhysicalRect::new(
            x0,
            y0,
            (x1 - x0) as u32,
            (y1 - y0) as u32,
        ))
    }
}

fn draw_dotted_grid(
    surface: &mut Surface<'_>,
    rc: PhysicalRect,
    skip: Option<PhysicalRect>,
    scale: f32,
) {
    let step = (14.0 * scale).round().max(10.0) as i32;
    let dot_sz = (1.6 * scale).round().clamp(1.0, 3.0) as i32;
    let x0 = rc.x + step / 2;
    let y0 = rc.y + step / 2;
    let mut y = y0;
    while y + dot_sz < rc.bottom() - 2 {
        let y_inside = skip.is_some_and(|s| y >= s.y && y + dot_sz <= s.bottom());
        let mut x = x0;
        while x + dot_sz < rc.right() - 2 {
            if y_inside {
                if let Some(s) = skip {
                    if x >= s.x && x + dot_sz <= s.right() {
                        let dist = s.right() - dot_sz - x;
                        let skip_cols = dist / step + 1;
                        x += skip_cols * step;
                        continue;
                    }
                }
            }
            surface.fill_rect(x, y, dot_sz, dot_sz, CANVAS_DOT);
            x += step;
        }
        y += step;
    }
}

fn draw_image_shadow_clipped(
    surface: &mut Surface<'_>,
    img_rc: PhysicalRect,
    canvas_rc: PhysicalRect,
    opaque_img_vis: Option<PhysicalRect>,
) {
    for (expand, alpha) in [(5, 10u8), (2, 16u8), (1, 22u8)] {
        let sr = PhysicalRect::new(
            img_rc.x - expand,
            img_rc.y + 2 - expand / 2,
            img_rc.width.saturating_add((expand * 2) as u32),
            img_rc.height.saturating_add((expand * 2) as u32),
        );
        if let Some(vis) = sr.intersect(&canvas_rc) {
            let color = Rgba::new(0x0F, 0x17, 0x2A, alpha);
            if let Some(ov) = opaque_img_vis {
                for strip in rect_difference(vis, ov).into_iter().flatten() {
                    surface.fill_rect(
                        strip.x,
                        strip.y,
                        strip.width as i32,
                        strip.height as i32,
                        color,
                    );
                }
            } else {
                surface.fill_rect(vis.x, vis.y, vis.width as i32, vis.height as i32, color);
            }
        }
    }
}

#[inline]
fn avg4_bgra_u32(a0: u32, a1: u32, b0: u32, b1: u32) -> u32 {
    let rb = (((a0 & 0x00FF_00FF)
        + (a1 & 0x00FF_00FF)
        + (b0 & 0x00FF_00FF)
        + (b1 & 0x00FF_00FF)
        + 0x0002_0002)
        >> 2)
        & 0x00FF_00FF;
    let g = (((a0 & 0x0000_FF00)
        + (a1 & 0x0000_FF00)
        + (b0 & 0x0000_FF00)
        + (b1 & 0x0000_FF00)
        + 0x0000_0200)
        >> 2)
        & 0x0000_FF00;
    rb | g | 0xFF00_0000
}

#[inline]
fn lerp_bgra_u32(a: u32, b: u32, w: u32) -> u32 {
    let iw = 256 - w;
    let rb = (((a & 0x00FF_00FF) * iw + (b & 0x00FF_00FF) * w + 0x0080_0080) >> 8) & 0x00FF_00FF;
    let g = ((((a >> 8) & 0xFF) * iw + ((b >> 8) & 0xFF) * w + 128) >> 8) << 8;
    rb | g
}

/// 将指定屏幕矩形 `region` 内的缩放图像重采样写入 `dst_buf`（其坐标系原点位于 `buf_origin`）。
#[allow(clippy::too_many_arguments)]
fn resample_region_into(
    dst_buf: &mut [u8],
    dst_stride_px: usize,
    buf_origin: PhysicalPoint,
    region: PhysicalRect,
    doc: &ImageEditorDoc,
    tile: &mut AnnotationTileCache,
    luts: &mut ResampleLuts,
    sx: f32,
    sy: f32,
    zoom: f32,
) {
    let img_w = doc.width() as i32;
    let img_h = doc.height() as i32;
    let dst_x0 = region.x;
    let dst_y0 = region.y;
    let dst_x1 = region.right();
    let dst_y1 = region.bottom();
    if img_w <= 0 || img_h <= 0 || dst_x1 <= dst_x0 || dst_y1 <= dst_y0 {
        return;
    }

    let inv_zoom = 1.0 / zoom;
    let margin = if zoom < 0.996 {
        ((inv_zoom * 0.35).max(0.25).ceil() as i32 + 2).max(2)
    } else {
        2
    };
    let src_x0 = (((dst_x0 as f32 - sx) * inv_zoom).floor() as i32 - margin).clamp(0, img_w - 1);
    let src_y0 = (((dst_y0 as f32 - sy) * inv_zoom).floor() as i32 - margin).clamp(0, img_h - 1);
    let src_x1 =
        (((dst_x1 as f32 - sx) * inv_zoom).ceil() as i32 + margin).clamp(src_x0 + 1, img_w);
    let src_y1 =
        (((dst_y1 as f32 - sy) * inv_zoom).ceil() as i32 + margin).clamp(src_y0 + 1, img_h);
    let vis_src = PhysicalRect::new(
        src_x0,
        src_y0,
        (src_x1 - src_x0) as u32,
        (src_y1 - src_y0) as u32,
    );

    let (src_bgra, src_w, src_h, src_origin) = tile.ensure(doc, vis_src);
    let max_lx = (src_w as i32 - 1).max(0);
    let max_ly = (src_h as i32 - 1).max(0);
    let src_px = src_bgra.as_chunks::<4>().0;
    let dst_px = dst_buf.as_chunks_mut::<4>().0;
    let local_x0 = (dst_x0 - buf_origin.x) as usize;
    let span_w = (dst_x1 - dst_x0) as usize;

    if zoom < 0.996 {
        // 缩小视图：2×2 区域盒滤波 + X 轴预计算查找表 + SWAR u32 打包均值。
        let half_span = (inv_zoom * 0.35).max(0.25);
        luts.box_x.clear();
        luts.box_x.reserve(span_w);
        for px in dst_x0..dst_x1 {
            let cx = (px as f32 + 0.5 - sx) * inv_zoom - src_origin.x as f32;
            let x_a = (cx - half_span).floor().clamp(0.0, max_lx as f32) as usize;
            let x_b = (cx + half_span).floor().clamp(0.0, max_lx as f32) as usize;
            luts.box_x.push((x_a, x_b));
        }

        for py in dst_y0..dst_y1 {
            let cy = (py as f32 + 0.5 - sy) * inv_zoom - src_origin.y as f32;
            let y_a = (cy - half_span).floor().clamp(0.0, max_ly as f32) as usize;
            let y_b = (cy + half_span).floor().clamp(0.0, max_ly as f32) as usize;
            let row_a = &src_px[y_a * src_w..(y_a + 1) * src_w];
            let row_b = &src_px[y_b * src_w..(y_b + 1) * src_w];
            let dst_row_start = (py - buf_origin.y) as usize * dst_stride_px + local_x0;
            let dst_row = &mut dst_px[dst_row_start..dst_row_start + span_w];

            for (out_px, &(xa, xb)) in dst_row.iter_mut().zip(luts.box_x.iter()) {
                let a0 = u32::from_le_bytes(row_a[xa]);
                let a1 = u32::from_le_bytes(row_a[xb]);
                let b0 = u32::from_le_bytes(row_b[xa]);
                let b1 = u32::from_le_bytes(row_b[xb]);
                *out_px = avg4_bgra_u32(a0, a1, b0, b1).to_le_bytes();
            }
        }
    } else if zoom < 2.2 {
        // 中等放大（100%–220%）：可分离双线性插值 + X 轴预计算查找表 + SWAR u32。
        luts.bilinear_x.clear();
        luts.bilinear_x.reserve(span_w);
        for px in dst_x0..dst_x1 {
            let fx = ((px as f32 + 0.5 - sx) * inv_zoom - 0.5 - src_origin.x as f32)
                .clamp(0.0, max_lx as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(max_lx as usize);
            let wx = ((fx - x0 as f32) * 256.0).round() as u32;
            luts.bilinear_x.push((x0, x1, wx));
        }

        for py in dst_y0..dst_y1 {
            let fy = ((py as f32 + 0.5 - sy) * inv_zoom - 0.5 - src_origin.y as f32)
                .clamp(0.0, max_ly as f32);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(max_ly as usize);
            let wy = ((fy - y0 as f32) * 256.0).round() as u32;
            let row0 = &src_px[y0 * src_w..(y0 + 1) * src_w];
            let row1 = &src_px[y1 * src_w..(y1 + 1) * src_w];
            let dst_row_start = (py - buf_origin.y) as usize * dst_stride_px + local_x0;
            let dst_row = &mut dst_px[dst_row_start..dst_row_start + span_w];

            for (out_px, &(x0, x1, wx)) in dst_row.iter_mut().zip(luts.bilinear_x.iter()) {
                let top = lerp_bgra_u32(
                    u32::from_le_bytes(row0[x0]),
                    u32::from_le_bytes(row0[x1]),
                    wx,
                );
                let bot = lerp_bgra_u32(
                    u32::from_le_bytes(row1[x0]),
                    u32::from_le_bytes(row1[x1]),
                    wx,
                );
                *out_px = (lerp_bgra_u32(top, bot, wy) | 0xFF00_0000).to_le_bytes();
            }
        }
    } else {
        // 高倍放大（>= 220%）：保留清晰像素边界 + X 轴查找表加速拷贝。
        luts.nearest_x.clear();
        luts.nearest_x.reserve(span_w);
        for px in dst_x0..dst_x1 {
            let lx = (((px as f32 + 0.5 - sx) * inv_zoom).floor() as i32 - src_origin.x)
                .clamp(0, max_lx) as usize;
            luts.nearest_x.push(lx);
        }

        for py in dst_y0..dst_y1 {
            let ly = (((py as f32 + 0.5 - sy) * inv_zoom).floor() as i32 - src_origin.y)
                .clamp(0, max_ly) as usize;
            let s_row = &src_px[ly * src_w..(ly + 1) * src_w];
            let dst_row_start = (py - buf_origin.y) as usize * dst_stride_px + local_x0;
            let dst_row = &mut dst_px[dst_row_start..dst_row_start + span_w];

            for (out_px, &lx) in dst_row.iter_mut().zip(luts.nearest_x.iter()) {
                let p = s_row[lx];
                *out_px = [p[0], p[1], p[2], 255];
            }
        }
    }
}

fn copy_cached_viewport_to_surface(
    surface: &mut Surface<'_>,
    vc_bgra: &[u8],
    canvas_rc: PhysicalRect,
    dst_rect: PhysicalRect,
) {
    let vc_stride = canvas_rc.width as usize * 4;
    let surf_stride = surface.width() * 4;
    let dst_buf = surface.pixels_mut();
    let row_bytes = dst_rect.width as usize * 4;
    let local_x = (dst_rect.x - canvas_rc.x) as usize * 4;
    let dst_x = dst_rect.x as usize * 4;
    for py in dst_rect.y..dst_rect.bottom() {
        let src_off = (py - canvas_rc.y) as usize * vc_stride + local_x;
        let dst_off = py as usize * surf_stride + dst_x;
        dst_buf[dst_off..dst_off + row_bytes]
            .copy_from_slice(&vc_bgra[src_off..src_off + row_bytes]);
    }
}

/// 将可见区域内的原图/带标注合成图按当前缩放率高质量采样绘制到画布视口。
#[allow(clippy::too_many_arguments)]
fn blit_viewport_image(
    surface: &mut Surface<'_>,
    doc: &ImageEditorDoc,
    cache: &mut CompositeCache,
    canvas_rc: PhysicalRect,
    sx: f32,
    sy: f32,
    sw: f32,
    sh: f32,
) {
    let img_w = doc.width() as i32;
    let img_h = doc.height() as i32;
    if img_w <= 0 || img_h <= 0 || sw <= 0.5 || sh <= 0.5 {
        return;
    }

    let zoom = doc.viewport.zoom;
    let surf_w = surface.width();
    let surf_h = surface.height();

    if (zoom - 1.0).abs() < 0.004 {
        // 100% 原尺寸：整行零插值直接拷贝，无需经过视口重采样缓存。
        let Some(dst_rect) = viewport_opaque_rect(
            canvas_rc,
            surf_w as i32,
            surf_h as i32,
            sx,
            sy,
            sw,
            sh,
            zoom,
            img_w,
            img_h,
        ) else {
            return;
        };
        let ix_base = sx.round() as i32;
        let iy_base = sy.round() as i32;
        let src_x0 = (dst_rect.x - ix_base).clamp(0, img_w - 1);
        let src_y0 = (dst_rect.y - iy_base).clamp(0, img_h - 1);
        let src_x1 = (dst_rect.right() - ix_base).clamp(src_x0 + 1, img_w);
        let src_y1 = (dst_rect.bottom() - iy_base).clamp(src_y0 + 1, img_h);
        let vis_src = PhysicalRect::new(
            src_x0,
            src_y0,
            (src_x1 - src_x0) as u32,
            (src_y1 - src_y0) as u32,
        );
        let (src_bgra, src_w, src_h, src_origin) = cache.tile.ensure(doc, vis_src);
        let dst_buf = surface.pixels_mut();
        for py in dst_rect.y..dst_rect.bottom() {
            let gy = py - iy_base;
            if gy < src_origin.y || gy >= src_origin.y + src_h as i32 {
                continue;
            }
            let ly = (gy - src_origin.y) as usize;
            let gx0 = (dst_rect.x - ix_base).max(src_origin.x);
            let gx1 = (dst_rect.right() - ix_base).min(src_origin.x + src_w as i32);
            if gx1 <= gx0 {
                continue;
            }
            let lx0 = (gx0 - src_origin.x) as usize;
            let px0 = (gx0 + ix_base) as usize;
            let count = (gx1 - gx0) as usize * 4;
            let s_off = (ly * src_w + lx0) * 4;
            let d_off = (py as usize * surf_w + px0) * 4;
            if s_off + count <= src_bgra.len() && d_off + count <= dst_buf.len() {
                dst_buf[d_off..d_off + count].copy_from_slice(&src_bgra[s_off..s_off + count]);
            }
        }
        return;
    }

    let Some(dst_rect) = viewport_opaque_rect(
        canvas_rc,
        surf_w as i32,
        surf_h as i32,
        sx,
        sy,
        sw,
        sh,
        zoom,
        img_w,
        img_h,
    ) else {
        return;
    };

    let fp_opt = doc
        .canvas
        .has_renderables()
        .then(|| doc.canvas.render_fingerprint());
    let zoom_bits = zoom.to_bits();
    let vc_w = canvas_rc.width as usize;
    let vc_h = canvas_rc.height as usize;
    let vc_bytes = vc_w * vc_h * 4;
    let buf_origin = PhysicalPoint::new(canvas_rc.x, canvas_rc.y);

    let CompositeCache {
        tile,
        viewport: vc,
        luts,
    } = cache;

    let key_matches = vc.valid
        && vc.frame_epoch == doc.frame_epoch
        && vc.canvas_fp == fp_opt
        && vc.zoom_bits == zoom_bits
        && vc.canvas_rect == canvas_rc
        && vc.bgra.len() == vc_bytes;

    if key_matches
        && (vc.sx - sx).abs() < 1e-4
        && (vc.sy - sy).abs() < 1e-4
        && vc.img_vis == dst_rect
    {
        copy_cached_viewport_to_surface(surface, &vc.bgra, canvas_rc, dst_rect);
        return;
    }

    let dx_f = sx - vc.sx;
    let dy_f = sy - vc.sy;
    let dx = dx_f.round() as i32;
    let dy = dy_f.round() as i32;
    let can_scroll_shift =
        key_matches && (dx_f - dx as f32).abs() < 1e-4 && (dy_f - dy as f32).abs() < 1e-4;

    if can_scroll_shift {
        if let Some(keep) = vc.img_vis.translated(dx, dy).intersect(&dst_rect) {
            // 原地按平移方向搬移重合区域（向下移逆序、向上移正序），再仅重采样新露出边缘细条。
            let stride = vc_w * 4;
            let row_bytes = keep.width as usize * 4;
            let src_x_off = (keep.x - dx - canvas_rc.x) as usize * 4;
            let dst_x_off = (keep.x - canvas_rc.x) as usize * 4;
            let rows = keep.height as usize;
            if dy > 0 {
                for r in (0..rows).rev() {
                    let dst_y = (keep.y - canvas_rc.y) as usize + r;
                    let src_y = (keep.y - dy - canvas_rc.y) as usize + r;
                    let s_off = src_y * stride + src_x_off;
                    let d_off = dst_y * stride + dst_x_off;
                    vc.bgra.copy_within(s_off..s_off + row_bytes, d_off);
                }
            } else {
                for r in 0..rows {
                    let dst_y = (keep.y - canvas_rc.y) as usize + r;
                    let src_y = (keep.y - dy - canvas_rc.y) as usize + r;
                    let s_off = src_y * stride + src_x_off;
                    let d_off = dst_y * stride + dst_x_off;
                    vc.bgra.copy_within(s_off..s_off + row_bytes, d_off);
                }
            }

            for strip in rect_difference(dst_rect, keep).into_iter().flatten() {
                resample_region_into(
                    &mut vc.bgra,
                    vc_w,
                    buf_origin,
                    strip,
                    doc,
                    tile,
                    luts,
                    sx,
                    sy,
                    zoom,
                );
            }
            vc.sx = sx;
            vc.sy = sy;
            vc.img_vis = dst_rect;
            copy_cached_viewport_to_surface(surface, &vc.bgra, canvas_rc, dst_rect);
            return;
        }
    }

    if vc.bgra.len() != vc_bytes {
        vc.bgra.resize(vc_bytes, 0);
    }
    resample_region_into(
        &mut vc.bgra,
        vc_w,
        buf_origin,
        dst_rect,
        doc,
        tile,
        luts,
        sx,
        sy,
        zoom,
    );
    vc.valid = true;
    vc.frame_epoch = doc.frame_epoch;
    vc.canvas_fp = fp_opt;
    vc.zoom_bits = zoom_bits;
    vc.canvas_rect = canvas_rc;
    vc.sx = sx;
    vc.sy = sy;
    vc.img_vis = dst_rect;
    copy_cached_viewport_to_surface(surface, &vc.bgra, canvas_rc, dst_rect);
}

#[allow(clippy::too_many_arguments)]
fn draw_strip_cut_overlay(
    surface: &mut Surface<'_>,
    canvas_rc: PhysicalRect,
    sx: f32,
    sy: f32,
    sw: f32,
    sh: f32,
    zoom: f32,
    sel: super::state::StripSelection,
    scale: f32,
) {
    let (a, b) = sel.normalized();
    let dash_len = (5.0 * scale).round().max(4.0) as i32;
    let gap_len = (4.0 * scale).round().max(3.0) as i32;
    let thick = (1.5 * scale).round().max(1.0) as i32;

    match sel.orientation {
        StripOrientation::Vertical => {
            let x0 = (sx + a as f32 * zoom).round() as i32;
            let x1 = (sx + b as f32 * zoom).round() as i32;
            let y0 = sy.round() as i32;
            let y1 = (sy + sh).round() as i32;
            let band = PhysicalRect::new(x0, y0, (x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32);
            if let Some(vis) = band.intersect(&canvas_rc) {
                surface.fill_rect(
                    vis.x,
                    vis.y,
                    vis.width as i32,
                    vis.height as i32,
                    STRIP_FILL,
                );
                let cy0 = vis.y;
                let cy1 = vis.bottom();
                if x0 >= canvas_rc.x && x0 < canvas_rc.right() {
                    draw_dashed_vline(
                        surface,
                        x0,
                        cy0,
                        cy1,
                        thick,
                        dash_len,
                        gap_len,
                        STRIP_BORDER,
                    );
                }
                if x1 >= canvas_rc.x && x1 <= canvas_rc.right() {
                    draw_dashed_vline(
                        surface,
                        (x1 - thick).max(canvas_rc.x),
                        cy0,
                        cy1,
                        thick,
                        dash_len,
                        gap_len,
                        STRIP_BORDER,
                    );
                }
            }
        }
        StripOrientation::Horizontal => {
            let x0 = sx.round() as i32;
            let x1 = (sx + sw).round() as i32;
            let y0 = (sy + a as f32 * zoom).round() as i32;
            let y1 = (sy + b as f32 * zoom).round() as i32;
            let band = PhysicalRect::new(x0, y0, (x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32);
            if let Some(vis) = band.intersect(&canvas_rc) {
                surface.fill_rect(
                    vis.x,
                    vis.y,
                    vis.width as i32,
                    vis.height as i32,
                    STRIP_FILL,
                );
                let cx0 = vis.x;
                let cx1 = vis.right();
                if y0 >= canvas_rc.y && y0 < canvas_rc.bottom() {
                    draw_dashed_hline(
                        surface,
                        y0,
                        cx0,
                        cx1,
                        thick,
                        dash_len,
                        gap_len,
                        STRIP_BORDER,
                    );
                }
                if y1 >= canvas_rc.y && y1 <= canvas_rc.bottom() {
                    draw_dashed_hline(
                        surface,
                        (y1 - thick).max(canvas_rc.y),
                        cx0,
                        cx1,
                        thick,
                        dash_len,
                        gap_len,
                        STRIP_BORDER,
                    );
                }
            }
        }
    }
}

fn draw_rect_crop_overlay(
    surface: &mut Surface<'_>,
    canvas_rc: PhysicalRect,
    img_screen_rc: PhysicalRect,
    doc: &ImageEditorDoc,
    crop: PhysicalRect,
    scale: f32,
    texts: &mut Vec<TextRun>,
) {
    let Some(img_vis) = img_screen_rc.intersect(&canvas_rc) else {
        return;
    };
    let (x0f, y0f) = doc.viewport.image_to_client(
        crop.x as f32,
        crop.y as f32,
        canvas_rc,
        doc.width(),
        doc.height(),
    );
    let (x1f, y1f) = doc.viewport.image_to_client(
        crop.right() as f32,
        crop.bottom() as f32,
        canvas_rc,
        doc.width(),
        doc.height(),
    );
    let cx0 = (x0f.round() as i32).clamp(img_vis.x, img_vis.right());
    let cy0 = (y0f.round() as i32).clamp(img_vis.y, img_vis.bottom());
    let cx1 = (x1f.round() as i32).clamp(cx0, img_vis.right());
    let cy1 = (y1f.round() as i32).clamp(cy0, img_vis.bottom());

    // 选区外四块暗色半透明遮罩
    surface.fill_rect(
        img_vis.x,
        img_vis.y,
        img_vis.width as i32,
        cy0 - img_vis.y,
        CROP_MASK,
    );
    surface.fill_rect(
        img_vis.x,
        cy1,
        img_vis.width as i32,
        img_vis.bottom() - cy1,
        CROP_MASK,
    );
    surface.fill_rect(img_vis.x, cy0, cx0 - img_vis.x, cy1 - cy0, CROP_MASK);
    surface.fill_rect(cx1, cy0, img_vis.right() - cx1, cy1 - cy0, CROP_MASK);

    // 选区主题色边框 + 8 个拖拽控点
    let thick = (1.6 * scale).round().max(1.0) as i32;
    surface.fill_rect(cx0, cy0, cx1 - cx0, thick, ACCENT);
    surface.fill_rect(cx0, (cy1 - thick).max(cy0), cx1 - cx0, thick, ACCENT);
    surface.fill_rect(cx0, cy0, thick, cy1 - cy0, ACCENT);
    surface.fill_rect((cx1 - thick).max(cx0), cy0, thick, cy1 - cy0, ACCENT);

    let hr = (4.0 * scale).round() as i32;
    let mx = (cx0 + cx1) / 2;
    let my = (cy0 + cy1) / 2;
    for (hx, hy) in [
        (cx0, cy0),
        (mx, cy0),
        (cx1, cy0),
        (cx1, my),
        (cx1, cy1),
        (mx, cy1),
        (cx0, cy1),
        (cx0, my),
    ] {
        let box_rc = PhysicalRect::new(hx - hr, hy - hr, (hr * 2) as u32, (hr * 2) as u32);
        surface.fill_rounded_rect(box_rc, 2.0 * scale, WHITE);
        surface.stroke_rounded_rect(box_rc, 2.0 * scale, 1.2, ACCENT);
    }

    // 选区左上角实时尺寸胶囊
    let badge_text = format!("{} × {}", crop.width, crop.height);
    let bw = measure_text_width(&badge_text, TextStyle::UiCaption, scale).ceil() as i32
        + (14.0 * scale).round() as i32;
    let bh = (22.0 * scale).round() as i32;
    let bx = cx0.clamp(
        canvas_rc.x + 6,
        (canvas_rc.right() - bw - 6).max(canvas_rc.x + 6),
    );
    let by = if cy0 - bh - 6 >= canvas_rc.y + 4 {
        cy0 - bh - 6
    } else {
        cy0 + 6
    };
    let badge_rc = PhysicalRect::new(bx, by, bw as u32, bh as u32);
    surface.fill_rounded_rect(badge_rc, 5.0 * scale, crate::theme::GLASS_BG);
    texts.push(TextRun {
        x: badge_rc.x,
        y: badge_rc.y,
        width: bw,
        height: bh,
        text: badge_text,
        style: TextStyle::UiCaption,
        align: TextAlign::Center,
        color: WHITE,
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_dashed_vline(
    surface: &mut Surface<'_>,
    x: i32,
    y0: i32,
    y1: i32,
    thick: i32,
    dash: i32,
    gap: i32,
    color: Rgba,
) {
    let mut y = y0;
    while y < y1 {
        let seg = (y + dash).min(y1) - y;
        surface.fill_rect(x, y, thick, seg, color);
        y += dash + gap;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dashed_hline(
    surface: &mut Surface<'_>,
    y: i32,
    x0: i32,
    x1: i32,
    thick: i32,
    dash: i32,
    gap: i32,
    color: Rgba,
) {
    let mut x = x0;
    while x < x1 {
        let seg = (x + dash).min(x1) - x;
        surface.fill_rect(x, y, seg, thick, color);
        x += dash + gap;
    }
}

/// 将画布四角圆弧之外溢出的缩放图像像素重新涂回纯白底，确保圆角画布框边缘严丝合缝。
fn clip_rounded_corners_to_white(surface: &mut Surface<'_>, r: PhysicalRect, radius: f32) {
    let corner = (radius.ceil() as i32 + 1)
        .min(r.width as i32 / 2)
        .min(r.height as i32 / 2);
    if corner <= 0 {
        return;
    }
    let cx = r.x as f32 + r.width as f32 * 0.5;
    let cy = r.y as f32 + r.height as f32 * 0.5;
    let hx = r.width as f32 * 0.5 - radius;
    let hy = r.height as f32 * 0.5 - radius;

    for (y_range, x_range) in [
        (r.y..r.y + corner, r.x..r.x + corner),
        (r.y..r.y + corner, r.right() - corner..r.right()),
        (r.bottom() - corner..r.bottom(), r.x..r.x + corner),
        (
            r.bottom() - corner..r.bottom(),
            r.right() - corner..r.right(),
        ),
    ] {
        for py in y_range {
            let dy = (py as f32 + 0.5 - cy).abs() - hy;
            for px in x_range.clone() {
                let dx = (px as f32 + 0.5 - cx).abs() - hx;
                let ox = dx.max(0.0);
                let oy = dy.max(0.0);
                let dist = (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - radius;
                let outside = (dist + 0.5).clamp(0.0, 1.0);
                if outside > 0.0 {
                    surface.blend_pixel(px, py, WHITE, outside);
                }
            }
        }
    }
}

fn draw_strip_axis_bar(
    surface: &mut Surface<'_>,
    bar_rc: PhysicalRect,
    layout: &EditorLayout,
    doc: &ImageEditorDoc,
    hovered: Option<EditorControl>,
    texts: &mut Vec<TextRun>,
) {
    let s = layout.scale;
    let radius = bar_rc.height as f32 * 0.5;
    surface.draw_soft_shadow(bar_rc, radius, (2.5 * s).round() as i32);
    surface.fill_rounded_rect(bar_rc, radius, TOOLBAR_BG);
    surface.stroke_rounded_rect(bar_rc, radius, 1.0, TOOLBAR_BORDER);

    for hit in &layout.hits {
        let (label, active) = match hit.id {
            EditorControl::StyleStripAuto => ("自动", doc.strip_axis == StripAxisMode::Auto),
            EditorControl::StyleStripRow => ("裁剪行", doc.strip_axis == StripAxisMode::Row),
            EditorControl::StyleStripColumn => ("裁剪列", doc.strip_axis == StripAxisMode::Column),
            _ => continue,
        };
        let hov = hovered == Some(hit.id);
        let r = hit.rect.height as f32 * 0.5;
        draw_small_btn_bg(surface, hit.rect, active, hov, r);
        texts.push(TextRun {
            x: hit.rect.x,
            y: hit.rect.y,
            width: hit.rect.width as i32,
            height: hit.rect.height as i32,
            text: label.into(),
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: toolbar_icon_color(active, false),
        });
    }
}

fn draw_annotation_style_bar(
    surface: &mut Surface<'_>,
    bar_rc: PhysicalRect,
    layout: &EditorLayout,
    doc: &ImageEditorDoc,
    kind: ToolKind,
    hovered: Option<EditorControl>,
    texts: &mut Vec<TextRun>,
) {
    let s = layout.scale;
    let radius = 9.0 * s;
    surface.draw_soft_shadow(bar_rc, radius, (2.5 * s).round() as i32);
    surface.fill_rounded_rect(bar_rc, radius, TOOLBAR_BG);
    surface.stroke_rounded_rect(bar_rc, radius, 1.0, TOOLBAR_BORDER);

    let btn_r = 5.0 * s;
    let mut minus_rect = None;
    let mut plus_rect = None;

    for hit in &layout.hits {
        let hov = hovered == Some(hit.id);
        let cx = hit.rect.x as f32 + hit.rect.width as f32 * 0.5;
        let cy = hit.rect.y as f32 + hit.rect.height as f32 * 0.5;
        match hit.id {
            EditorControl::StyleColor(idx) => {
                let c = doc.canvas.palette[idx];
                let selected = doc.canvas.active_display_color() == c;
                let rad = hit.rect.width as f32 * 0.44;
                if selected {
                    surface.stroke_circle(cx, cy, rad + 2.0 * s, 1.6 * s, ACCENT);
                } else if hov {
                    surface.stroke_circle(cx, cy, rad + 1.5 * s, 1.2 * s, TEXT_HINT);
                }
                surface.fill_circle(cx, cy, rad, c);
                if c == WHITE {
                    surface.stroke_circle(cx, cy, rad, 1.0, CONTROL_BORDER);
                }
            }
            EditorControl::StyleShapeRect => {
                let active = doc.canvas.shape_kind == ShapeKind::Rect;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                draw_shape_rect_icon(surface, cx, cy, s * 0.85, toolbar_icon_color(active, false));
            }
            EditorControl::StyleShapeEllipse => {
                let active = doc.canvas.shape_kind == ShapeKind::Ellipse;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                draw_shape_ellipse_icon(
                    surface,
                    cx,
                    cy,
                    s * 0.85,
                    toolbar_icon_color(active, false),
                );
            }
            EditorControl::StyleShapeFilled => {
                let active = doc.canvas.shape_filled;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                let sz = (11.0 * s).round() as u32;
                let sq = PhysicalRect::new(
                    (cx - sz as f32 * 0.5).round() as i32,
                    (cy - sz as f32 * 0.5).round() as i32,
                    sz,
                    sz,
                );
                let fg = toolbar_icon_color(active, false);
                if active {
                    surface.fill_rounded_rect(sq, 2.5 * s, fg);
                } else {
                    surface.stroke_rounded_rect(sq, 2.5 * s, 1.5 * s, fg);
                }
            }
            EditorControl::StyleMosaicRect => {
                let active = doc.canvas.mosaic_mode == StrokeMode::Rect;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                draw_mode_rect_icon(surface, cx, cy, s * 0.85, toolbar_icon_color(active, false));
            }
            EditorControl::StyleMosaicBrush => {
                let active = doc.canvas.mosaic_mode == StrokeMode::Brush;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                draw_mode_brush_icon(surface, cx, cy, s * 0.85, toolbar_icon_color(active, false));
            }
            EditorControl::StyleMosaicPixelate => {
                let active = doc.canvas.mosaic_effect == MosaicEffect::Pixelate;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                texts.push(TextRun {
                    x: hit.rect.x,
                    y: hit.rect.y,
                    width: hit.rect.width as i32,
                    height: hit.rect.height as i32,
                    text: "马赛克".into(),
                    style: TextStyle::UiCaption,
                    align: TextAlign::Center,
                    color: toolbar_icon_color(active, false),
                });
            }
            EditorControl::StyleMosaicBlur => {
                let active = doc.canvas.mosaic_effect == MosaicEffect::Blur;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                texts.push(TextRun {
                    x: hit.rect.x,
                    y: hit.rect.y,
                    width: hit.rect.width as i32,
                    height: hit.rect.height as i32,
                    text: "模糊".into(),
                    style: TextStyle::UiCaption,
                    align: TextAlign::Center,
                    color: toolbar_icon_color(active, false),
                });
            }
            EditorControl::StyleTextBold => {
                let active = doc.canvas.text_bold;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                draw_text_bold_icon(surface, cx, cy, s * 0.85, toolbar_icon_color(active, false));
            }
            EditorControl::StyleSizeMinus => {
                minus_rect = Some(hit.rect);
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                surface.draw_line_aa(cx - 4.5 * s, cy, cx + 4.5 * s, cy, 1.6 * s, TOOLBAR_ICON);
            }
            EditorControl::StyleSizePlus => {
                plus_rect = Some(hit.rect);
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                surface.draw_line_aa(cx - 4.5 * s, cy, cx + 4.5 * s, cy, 1.6 * s, TOOLBAR_ICON);
                surface.draw_line_aa(cx, cy - 4.5 * s, cx, cy + 4.5 * s, 1.6 * s, TOOLBAR_ICON);
            }
            _ => {}
        }
    }

    if let (Some(mr), Some(pr)) = (minus_rect, plus_rect) {
        let value = if kind == ToolKind::Mosaic {
            doc.canvas.mosaic_strength
        } else {
            doc.canvas.current_size_value()
        };
        texts.push(TextRun {
            x: mr.right(),
            y: bar_rc.y,
            width: (pr.x - mr.right()).max(20),
            height: bar_rc.height as i32,
            text: value.to_string(),
            style: TextStyle::UiSemibold,
            align: TextAlign::Center,
            color: TOOLBAR_ICON,
        });
    }
}

/// 把 24×24 图标网格坐标映射到以 `(cx, cy)` 为中心、边长 `box_px` 的物理像素坐标。
/// `mirror_x` 左右镜像；`transpose` 交换横纵轴（让互为转置的翻转/扩展图标复用同一套线段）。
fn icon_grid_point(
    cx: f32,
    cy: f32,
    box_px: f32,
    u: f32,
    v: f32,
    mirror_x: bool,
    transpose: bool,
) -> (f32, f32) {
    let (gu, gv) = if transpose { (v, u) } else { (u, v) };
    let gu = if mirror_x { 24.0 - gu } else { gu };
    let f = box_px / 24.0;
    (cx + (gu - 12.0) * f, cy + (gv - 12.0) * f)
}

/// 图像编辑器标题栏：旋转图标（顺时针 / 逆时针互为左右镜像）。
fn draw_rotate_transform_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
    cw: bool,
) {
    let f = box_px / 24.0;
    let w = (1.9 * f).max(1.2);
    let map = |u: f32, v: f32| icon_grid_point(cx, cy, box_px, u, v, !cw, false);
    let (ox, oy, radius) = (12.0_f32, 12.6_f32, 6.4_f32);
    let start = -35.0_f32.to_radians();
    let sweep = 300.0_f32.to_radians();
    let steps = 24;
    let mut prev = map(ox + radius * start.cos(), oy + radius * start.sin());
    for i in 1..=steps {
        let a = start + sweep * i as f32 / steps as f32;
        let cur = map(ox + radius * a.cos(), oy + radius * a.sin());
        surface.draw_line_aa(prev.0, prev.1, cur.0, cur.1, w, color);
        prev = cur;
    }
    // 箭头位于弧线起点，指向顺时针切线方向；镜像后自动变为逆时针。
    let tip_u = ox + radius * start.cos();
    let tip_v = oy + radius * start.sin();
    let tip = map(tip_u, tip_v);
    let back = start + std::f32::consts::PI;
    let wing_len = 3.8_f32;
    for delta in [0.62_f32, -0.62_f32] {
        let a = back + delta;
        let wing = map(tip_u + wing_len * a.cos(), tip_v + wing_len * a.sin());
        surface.draw_line_aa(tip.0, tip.1, wing.0, wing.1, w, color);
    }
}

/// 图像编辑器标题栏：翻转图标（`horizontal=true` 左右镜像，`false` 上下镜像）。
fn draw_flip_transform_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
    horizontal: bool,
) {
    let f = box_px / 24.0;
    let w = (1.9 * f).max(1.2);
    let map = |u: f32, v: f32| icon_grid_point(cx, cy, box_px, u, v, false, !horizontal);
    let mut seg = |a: (f32, f32), b: (f32, f32)| {
        let p = map(a.0, a.1);
        let q = map(b.0, b.1);
        surface.draw_line_aa(p.0, p.1, q.0, q.1, w, color);
    };
    // 中轴虚线
    seg((12.0, 3.6), (12.0, 9.6));
    seg((12.0, 14.4), (12.0, 20.4));
    // 左侧实心三角（尖端指向左）：逐条水平扫描线填充
    for i in 0..=12 {
        let v = 6.0 + i as f32;
        let u_left = if v <= 12.0 { 15.0 - v } else { v - 9.0 };
        seg((u_left, v), (9.0, v));
    }
    // 右侧空心三角（尖端指向右）
    seg((15.0, 5.2), (21.2, 12.0));
    seg((21.2, 12.0), (15.0, 18.8));
    seg((15.0, 18.8), (15.0, 5.2));
}

/// 图像编辑器标题栏：条带扩展图标（`rows=true` 向下扩展整行条带；`false` 向右扩展整列条带）。
fn draw_extend_transform_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
    rows: bool,
) {
    let f = box_px / 24.0;
    let w = (1.9 * f).max(1.2);
    let map = |u: f32, v: f32| icon_grid_point(cx, cy, box_px, u, v, false, !rows);
    let mut seg = |a: (f32, f32), b: (f32, f32), width: f32| {
        let p = map(a.0, a.1);
        let q = map(b.0, b.1);
        surface.draw_line_aa(p.0, p.1, q.0, q.1, width, color);
    };
    // 原图边框（左上）
    seg((4.0, 3.0), (15.5, 3.0), w);
    seg((15.5, 3.0), (15.5, 13.0), w);
    seg((15.5, 13.0), (4.0, 13.0), w);
    seg((4.0, 13.0), (4.0, 3.0), w);
    // 新增的整条带（实心粗线）
    let strip_w = (4.0 * f).max(2.2);
    seg((4.0, 18.0), (20.0, 18.0), strip_w);
}

fn draw_small_btn_bg(
    surface: &mut Surface<'_>,
    rc: PhysicalRect,
    active: bool,
    hovered: bool,
    radius: f32,
) {
    if active {
        surface.fill_rounded_rect(rc, radius, TOOLBAR_ACTIVE);
    } else if hovered {
        surface.fill_rounded_rect(rc, radius, TOOLBAR_HOVER);
    }
}

fn draw_title_text_buttons(
    surface: &mut Surface<'_>,
    layout: &EditorLayout,
    hovered: Option<EditorControl>,
    texts: &mut Vec<TextRun>,
) {
    let radius = 6.0 * layout.scale;
    for hit in &layout.hits {
        let label = match hit.id {
            EditorControl::OpenFile => "打开图片…",
            EditorControl::Split => "分割长图",
            _ => continue,
        };
        let hov = hovered == Some(hit.id);
        if hov {
            surface.fill_rounded_rect(hit.rect, radius, TOOLBAR_HOVER);
            surface.stroke_rounded_rect(hit.rect, radius, 1.0, TOOLBAR_BORDER);
        }
        texts.push(TextRun {
            x: hit.rect.x,
            y: hit.rect.y,
            width: hit.rect.width as i32,
            height: hit.rect.height as i32,
            text: label.into(),
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: if hov { ACCENT } else { TOOLBAR_ICON },
        });
    }
}

fn draw_chrome_and_toolbar_buttons(
    surface: &mut Surface<'_>,
    layout: &EditorLayout,
    doc: &ImageEditorDoc,
    topmost: bool,
    hovered: Option<EditorControl>,
) {
    let s = layout.scale;
    let btn_r = 6.0 * s;
    let icon_box = 18.5 * s;
    let cap_icon_box = 16.0 * s;

    for hit in &layout.hits {
        let hov = hovered == Some(hit.id);
        let cx = hit.rect.x as f32 + hit.rect.width as f32 * 0.5;
        let cy = hit.rect.y as f32 + hit.rect.height as f32 * 0.5;

        match hit.id {
            EditorControl::ToggleTopmost => {
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                let fg = if topmost {
                    if hov {
                        ACCENT_HOVER
                    } else {
                        ACCENT
                    }
                } else if hov {
                    TOOLBAR_ICON
                } else {
                    TEXT_HINT
                };
                draw_toolbar_icon_sized(surface, ToolbarAction::Pin, cx, cy, cap_icon_box, fg);
            }
            EditorControl::Minimize => {
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                draw_minimize_icon(
                    surface,
                    cx,
                    cy,
                    cap_icon_box,
                    if hov { TOOLBAR_ICON } else { TEXT_MUTED },
                );
            }
            EditorControl::Close => {
                if hov {
                    surface.fill_rounded_rect(hit.rect, btn_r, DANGER_BTN_HOVER);
                }
                let fg = if hov { WHITE } else { TEXT_MUTED };
                draw_toolbar_icon_sized(surface, ToolbarAction::Cancel, cx, cy, cap_icon_box, fg);
            }
            EditorControl::Tool(tool) => {
                let active = doc.active_tool == Some(tool);
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                let fg = toolbar_icon_color(active, false);
                match tool {
                    EditorTool::StripCut => draw_strip_cut_icon(surface, cx, cy, icon_box, fg),
                    EditorTool::RectCrop => draw_crop_icon(surface, cx, cy, icon_box, fg),
                    EditorTool::Annotate(kind) => draw_toolbar_icon_sized(
                        surface,
                        ToolbarAction::Tool(kind),
                        cx,
                        cy,
                        icon_box,
                        fg,
                    ),
                }
            }
            EditorControl::Undo => {
                let disabled = !doc.can_undo();
                draw_small_btn_bg(surface, hit.rect, false, hov && !disabled, btn_r);
                let fg = if disabled {
                    TOOLBAR_ICON_DISABLED
                } else {
                    TOOLBAR_ICON
                };
                draw_toolbar_icon_sized(surface, ToolbarAction::Undo, cx, cy, icon_box, fg);
            }
            EditorControl::Redo => {
                let disabled = !doc.can_redo();
                draw_small_btn_bg(surface, hit.rect, false, hov && !disabled, btn_r);
                let fg = if disabled {
                    TOOLBAR_ICON_DISABLED
                } else {
                    TOOLBAR_ICON
                };
                draw_redo_icon(surface, cx, cy, icon_box, fg);
            }
            EditorControl::Pin => {
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                draw_toolbar_icon_sized(
                    surface,
                    ToolbarAction::Pin,
                    cx,
                    cy,
                    icon_box,
                    TOOLBAR_ICON,
                );
            }
            EditorControl::Save => {
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                draw_toolbar_icon_sized(
                    surface,
                    ToolbarAction::Save,
                    cx,
                    cy,
                    icon_box,
                    TOOLBAR_ICON,
                );
            }
            EditorControl::Copy => {
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                draw_toolbar_icon_sized(
                    surface,
                    ToolbarAction::Copy,
                    cx,
                    cy,
                    icon_box,
                    if hov { ACCENT } else { TOOLBAR_ICON },
                );
            }
            EditorControl::RotateCcw
            | EditorControl::RotateCw
            | EditorControl::FlipHorizontal
            | EditorControl::FlipVertical
            | EditorControl::ExtendRows
            | EditorControl::ExtendColumns => {
                if hov {
                    surface.fill_rounded_rect(hit.rect, btn_r, TOOLBAR_HOVER);
                    surface.stroke_rounded_rect(hit.rect, btn_r, 1.0, TOOLBAR_BORDER);
                }
                let fg = if hov { ACCENT } else { TOOLBAR_ICON };
                match hit.id {
                    EditorControl::RotateCcw => {
                        draw_rotate_transform_icon(surface, cx, cy, icon_box, fg, false)
                    }
                    EditorControl::RotateCw => {
                        draw_rotate_transform_icon(surface, cx, cy, icon_box, fg, true)
                    }
                    EditorControl::FlipHorizontal => {
                        draw_flip_transform_icon(surface, cx, cy, icon_box, fg, true)
                    }
                    EditorControl::FlipVertical => {
                        draw_flip_transform_icon(surface, cx, cy, icon_box, fg, false)
                    }
                    EditorControl::ExtendRows => {
                        draw_extend_transform_icon(surface, cx, cy, icon_box, fg, true)
                    }
                    _ => draw_extend_transform_icon(surface, cx, cy, icon_box, fg, false),
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use pureshot_core::CapturedFrame;

    use super::*;

    fn make_gradient_frame(w: u32, h: u32) -> CapturedFrame {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                bgra[off] = (x * 255 / w.max(1)) as u8;
                bgra[off + 1] = (y * 255 / h.max(1)) as u8;
                bgra[off + 2] = 0x80;
                bgra[off + 3] = 255;
            }
        }
        CapturedFrame {
            bounds: PhysicalRect::new(0, 0, w, h),
            bgra,
        }
    }

    fn make_nonlinear_frame(w: u32, h: u32) -> CapturedFrame {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let mut n = x.wrapping_add(1).wrapping_mul(0x9E37_79B1)
                    ^ y.wrapping_add(1).wrapping_mul(0x85EB_CA77);
                n ^= n >> 16;
                n = n.wrapping_mul(0x7FEB_352D);
                n ^= n >> 15;
                let off = ((y * w + x) * 4) as usize;
                bgra[off] = n as u8;
                bgra[off + 1] = (n >> 8) as u8;
                bgra[off + 2] = (n >> 16) as u8;
                bgra[off + 3] = (n >> 24) as u8;
            }
        }
        let (cx, cy) = (w / 2, h / 2);
        for (x, y, pixel) in [
            (cx, cy, [255, 255, 255, 255]),
            (cx.saturating_add(1), cy, [0, 0, 0, 255]),
            (cx, cy.saturating_add(1), [255, 0, 0, 255]),
            (0, 0, [1, 2, 3, 255]),
            (
                w.saturating_sub(1),
                h.saturating_sub(1),
                [254, 253, 252, 255],
            ),
        ] {
            if x < w && y < h {
                let off = ((y * w + x) * 4) as usize;
                bgra[off..off + 4].copy_from_slice(&pixel);
            }
        }
        CapturedFrame {
            bounds: PhysicalRect::new(0, 0, w, h),
            bgra,
        }
    }

    fn assert_tile_matches_export(
        expected: &CapturedFrame,
        tile: &[u8],
        tile_width: usize,
        tile_height: usize,
        origin: PhysicalPoint,
        region: PhysicalRect,
        context: &str,
    ) {
        let expected_width = expected.width() as usize;
        let mut mismatches = 0usize;
        let mut first = None;
        for y in region.y..region.bottom() {
            for x in region.x..region.right() {
                let outside_tile = x < origin.x
                    || y < origin.y
                    || x >= origin.x + tile_width as i32
                    || y >= origin.y + tile_height as i32;
                let different = outside_tile || {
                    let expected_offset = (y as usize * expected_width + x as usize) * 4;
                    let tile_offset =
                        ((y - origin.y) as usize * tile_width + (x - origin.x) as usize) * 4;
                    expected.bgra[expected_offset..expected_offset + 4]
                        != tile[tile_offset..tile_offset + 4]
                };
                if different {
                    if first.is_none() {
                        first = Some((x, y));
                    }
                    mismatches += 1;
                }
            }
        }
        assert_eq!(
            mismatches, 0,
            "{context}: origin={origin:?}, tile={tile_width}x{tile_height}, first={first:?}"
        );
    }

    fn push_mosaic(
        doc: &mut ImageEditorDoc,
        mode: StrokeMode,
        rect: PhysicalRect,
        points: Vec<PhysicalPoint>,
        effect: MosaicEffect,
        strength: u32,
        brush_radius: f32,
    ) {
        doc.canvas.items.push(Annotation::Mosaic {
            mode,
            rect,
            points,
            brush_radius,
            effect,
            strength,
        });
    }

    #[test]
    fn blit_viewport_image_preserves_aspect_ratio_and_alignment_at_all_zooms() {
        // 源图大于视口，专门验证 100%、150%、250% 放大超过画布尺寸时不发生裁切偏移或拉伸变形
        let frame = make_gradient_frame(400, 300);
        let canvas_rc = PhysicalRect::new(10, 10, 180, 140);

        for with_annotation in [false, true] {
            let mut doc = ImageEditorDoc::new(frame.clone());
            if with_annotation {
                // 在左上角 (2, 2) 放置一个不影响中心采样点的小标注，覆盖带标注与无标注双缓存路径
                doc.select_tool(Some(EditorTool::Annotate(ToolKind::Step)));
                doc.canvas.begin_draw(PhysicalPoint::new(2, 2));
            }
            let mut cache = CompositeCache::default();

            for zoom in [0.5f32, 1.0, 1.5, 1.76, 2.5] {
                doc.viewport.zoom = zoom;
                doc.viewport.pan_x = -25.0;
                doc.viewport.pan_y = 18.0;

                let mut buf = vec![0u8; 200 * 160 * 4];
                let mut surface = Surface::new(200, 160, &mut buf);
                let (sx, sy, sw, sh) =
                    doc.viewport
                        .image_screen_rect(canvas_rc, doc.width(), doc.height());
                blit_viewport_image(&mut surface, &doc, &mut cache, canvas_rc, sx, sy, sw, sh);

                // 校验视口内多个采样点精确对应原图 (x, y) 渐变值（右侧与底侧绝不被错误钳制）
                for &(px, py) in &[(40i32, 40i32), (100, 80), (165, 130)] {
                    let fx = (px as f32 + 0.5 - sx) / zoom;
                    let fy = (py as f32 + 0.5 - sy) / zoom;
                    if fx < 30.0 || fy < 30.0 || fx >= 398.0 || fy >= 298.0 {
                        continue;
                    }
                    let exp_b = (fx * 255.0 / 400.0).round() as i32;
                    let exp_g = (fy * 255.0 / 300.0).round() as i32;
                    let off = (py as usize * 200 + px as usize) * 4;
                    let got_b = buf[off] as i32;
                    let got_g = buf[off + 1] as i32;
                    assert!(
                        (got_b - exp_b).abs() <= 3 && (got_g - exp_g).abs() <= 3,
                        "mismatch at zoom={zoom} ann={with_annotation} pt=({px},{py}): got=({got_b},{got_g}) exp=({exp_b},{exp_g})"
                    );
                }
            }
        }
    }

    #[test]
    fn viewport_scroll_cache_matches_fresh_resample_after_panning() {
        let frame = make_gradient_frame(420, 680);
        let canvas_rc = PhysicalRect::new(14, 42, 220, 180);
        let steps: &[(f32, f32)] = &[
            (0.0, 0.0),
            (11.0, 7.0),
            (-8.0, 20.0),
            (-3.0, -3.0),
            (-17.0, -12.0),
            (23.0, -12.0),
            (23.0, -47.0),
            (180.0, 150.0),
            (-160.0, -140.0),
        ];

        for with_annotation in [false, true] {
            let mut doc = ImageEditorDoc::new(frame.clone());
            if with_annotation {
                doc.select_tool(Some(EditorTool::Annotate(ToolKind::Step)));
                doc.canvas.begin_draw(PhysicalPoint::new(120, 160));
                doc.select_tool(None);
            }
            let mut cached = CompositeCache::default();

            for zoom in [0.35f32, 0.72, 1.0, 1.45, 2.5] {
                doc.viewport.zoom = zoom;
                for &(px, py) in steps {
                    doc.viewport.pan_x = px;
                    doc.viewport.pan_y = py;

                    let (sx, sy, sw, sh) =
                        doc.viewport
                            .image_screen_rect(canvas_rc, doc.width(), doc.height());
                    let mut got = vec![0xCCu8; 260 * 240 * 4];
                    {
                        let mut surf = Surface::new(260, 240, &mut got);
                        blit_viewport_image(
                            &mut surf,
                            &doc,
                            &mut cached,
                            canvas_rc,
                            sx,
                            sy,
                            sw,
                            sh,
                        );
                    }

                    let mut fresh = CompositeCache::default();
                    let mut expected = vec![0xCCu8; 260 * 240 * 4];
                    {
                        let mut surf = Surface::new(260, 240, &mut expected);
                        blit_viewport_image(&mut surf, &doc, &mut fresh, canvas_rc, sx, sy, sw, sh);
                    }

                    assert_eq!(
                        got, expected,
                        "scroll cache mismatch at zoom={zoom} ann={with_annotation} pan=({px},{py})"
                    );
                }
            }
        }
    }

    #[test]
    fn canvas_only_repaint_matches_full_repaint_byte_for_byte() {
        let w = 480i32;
        let h = 360i32;
        let frame = make_gradient_frame(640, 1200);
        let mut doc = ImageEditorDoc::new(frame);
        let mut layout = EditorLayout::compute(w, h, 1.0, &doc);
        doc.viewport
            .fit_to_canvas(doc.width(), doc.height(), layout.canvas_rect, 1.0);
        doc.viewport.zoom = 0.65;
        layout = EditorLayout::compute(w, h, 1.0, &doc);

        let mut inc_cache = CompositeCache::default();
        let mut inc_buf = vec![0u8; (w as usize) * (h as usize) * 4];
        let mut texts = Vec::new();
        {
            let mut surf = Surface::new(w as usize, h as usize, &mut inc_buf);
            rasterize_editor_pixels(
                &mut surf,
                &layout,
                &doc,
                &mut inc_cache,
                true,
                None,
                RenderScope::Full,
                &mut texts,
            );
        }

        // 模拟连续拖拽平移与条带裁切交互，均仅执行 CanvasOnly 增量重绘
        for &(dx, dy) in &[(15.0f32, -24.0f32), (-32.0, 18.0), (9.0, 41.0)] {
            doc.viewport.pan_x += dx;
            doc.viewport.pan_y += dy;
            texts.clear();
            let mut surf = Surface::new(w as usize, h as usize, &mut inc_buf);
            rasterize_editor_pixels(
                &mut surf,
                &layout,
                &doc,
                &mut inc_cache,
                true,
                None,
                RenderScope::CanvasOnly,
                &mut texts,
            );
            assert!(
                texts.is_empty(),
                "panning without overlays should emit zero text runs"
            );
        }

        // 对比同一终态下的全量重绘结果，确保零残留与零边框叠加变深
        let mut ref_cache = CompositeCache::default();
        let mut ref_buf = vec![0u8; (w as usize) * (h as usize) * 4];
        let mut ref_texts = Vec::new();
        {
            let mut surf = Surface::new(w as usize, h as usize, &mut ref_buf);
            rasterize_editor_pixels(
                &mut surf,
                &layout,
                &doc,
                &mut ref_cache,
                true,
                None,
                RenderScope::Full,
                &mut ref_texts,
            );
        }
        assert_eq!(inc_buf, ref_buf);

        // 额外验证：开启条带裁切（含悬浮样式条与移动中的「裁剪」胶囊）后增量重绘仍与全量重绘逐字节一致
        doc.select_tool(Some(EditorTool::StripCut));
        doc.strip = Some(super::super::state::StripSelection {
            orientation: StripOrientation::Horizontal,
            start: 100,
            end: 260,
        });
        layout = EditorLayout::compute(w, h, 1.0, &doc);
        {
            let mut surf = Surface::new(w as usize, h as usize, &mut inc_buf);
            rasterize_editor_pixels(
                &mut surf,
                &layout,
                &doc,
                &mut inc_cache,
                true,
                None,
                RenderScope::Full,
                &mut texts,
            );
        }
        doc.strip = Some(super::super::state::StripSelection {
            orientation: StripOrientation::Horizontal,
            start: 600,
            end: 1120,
        });
        layout.sync_cut_confirm_button(&doc);
        {
            let mut surf = Surface::new(w as usize, h as usize, &mut inc_buf);
            rasterize_editor_pixels(
                &mut surf,
                &layout,
                &doc,
                &mut inc_cache,
                true,
                None,
                RenderScope::CanvasOnly,
                &mut texts,
            );
        }
        let mut ref_cache2 = CompositeCache::default();
        let mut ref_buf2 = vec![0u8; (w as usize) * (h as usize) * 4];
        {
            let mut surf = Surface::new(w as usize, h as usize, &mut ref_buf2);
            rasterize_editor_pixels(
                &mut surf,
                &layout,
                &doc,
                &mut ref_cache2,
                true,
                None,
                RenderScope::Full,
                &mut ref_texts,
            );
        }
        assert_eq!(inc_buf, ref_buf2);
    }

    #[test]
    fn layout_includes_open_file_and_split_hit_rects_within_titlebar() {
        for (w, h, scale) in [(720, 480, 1.0), (1080, 720, 1.5)] {
            let doc = ImageEditorDoc::new(make_gradient_frame(200, 200));
            let layout = EditorLayout::compute(w, h, scale, &doc);
            let find = |id: EditorControl| {
                layout
                    .hits
                    .iter()
                    .find(|hit| hit.id == id)
                    .copied()
                    .unwrap_or_else(|| panic!("missing control {id:?}"))
            };
            let open = find(EditorControl::OpenFile);
            let split = find(EditorControl::Split);
            let topmost = find(EditorControl::ToggleTopmost);
            let close = find(EditorControl::Close);
            for hit in [open, split] {
                assert!(
                    !hit.rect.is_empty(),
                    "{hit:?} should have non-empty rect at {w}x{h}@{scale}"
                );
                assert!(hit.rect.x >= 0 && hit.rect.right() <= w);
                assert!(hit.rect.y >= 0 && hit.rect.bottom() <= layout.title_h);
                assert!(
                    hit.rect.right() <= topmost.rect.x,
                    "{hit:?} overlaps window buttons at {w}x{h}@{scale}"
                );
                assert!(topmost.rect.intersect(&hit.rect).is_none());
                assert!(close.rect.intersect(&hit.rect).is_none());
            }
            assert!(open.rect.right() <= split.rect.x);
            assert!(open.rect.intersect(&split.rect).is_none());

            let open_pt = PhysicalPoint::new(open.rect.x + 1, open.rect.y + 1);
            assert_eq!(
                layout.hit_test(open_pt).map(|h| h.id),
                Some(EditorControl::OpenFile)
            );
            let split_pt = PhysicalPoint::new(split.rect.x + 1, split.rect.y + 1);
            assert_eq!(
                layout.hit_test(split_pt).map(|h| h.id),
                Some(EditorControl::Split)
            );
        }
        let open_tip = EditorControl::OpenFile
            .tooltip_parts(false)
            .expect("open file tooltip");
        assert_eq!(open_tip.0, "打开本地图片");
        assert_eq!(open_tip.1, &["Ctrl+O"][..]);
        let split_tip = EditorControl::Split
            .tooltip_parts(false)
            .expect("split tooltip");
        assert_eq!(split_tip.0, "分割长图");
        assert!(split_tip.1.is_empty());
    }

    #[test]
    fn layout_keeps_transform_controls_in_footer_without_overlap() {
        let transform_controls = [
            EditorControl::RotateCcw,
            EditorControl::RotateCw,
            EditorControl::FlipHorizontal,
            EditorControl::FlipVertical,
            EditorControl::ExtendRows,
            EditorControl::ExtendColumns,
        ];
        for (w, h, scale) in [(720, 480, 1.0), (1080, 720, 1.5)] {
            let doc = ImageEditorDoc::new(make_gradient_frame(200, 200));
            let layout = EditorLayout::compute(w, h, scale, &doc);
            let find = |id: EditorControl| {
                layout
                    .hits
                    .iter()
                    .find(|hit| hit.id == id)
                    .copied()
                    .unwrap_or_else(|| panic!("missing control {id:?}"))
            };
            let footer_top = h - layout.footer_h;
            let zoom = find(EditorControl::ZoomReset);
            let mut prev_right = zoom.rect.right();
            for ctrl in transform_controls {
                let hit = find(ctrl);
                assert!(!hit.rect.is_empty(), "{hit:?} should have non-empty rect");
                assert!(hit.rect.x >= 0 && hit.rect.right() <= w);
                assert!(
                    hit.rect.y >= footer_top && hit.rect.bottom() <= h,
                    "{hit:?} must sit in footer"
                );
                assert!(
                    hit.rect.x >= prev_right,
                    "{hit:?} overlaps previous footer control at {w}x{h}@{scale}"
                );
                let center = PhysicalPoint::new(
                    hit.rect.x + hit.rect.width as i32 / 2,
                    hit.rect.y + hit.rect.height as i32 / 2,
                );
                assert_eq!(layout.hit_test(center).map(|h| h.id), Some(ctrl));
                prev_right = hit.rect.right();
            }
            // 底部工具栏所有按钮都在窗口内且落在底栏区域。
            for hit in &layout.hits {
                if matches!(
                    hit.id,
                    EditorControl::Tool(_)
                        | EditorControl::Undo
                        | EditorControl::Redo
                        | EditorControl::Pin
                        | EditorControl::Save
                        | EditorControl::Copy
                ) {
                    assert!(hit.rect.right() <= w, "{hit:?} overflows window");
                    assert!(hit.rect.bottom() <= h, "{hit:?} overflows window");
                    assert!(hit.rect.y >= footer_top, "{hit:?} not in footer");
                }
            }
        }
        assert_eq!(
            EditorControl::RotateCw.tooltip_parts(false),
            Some(("顺时针旋转 90°", &["Ctrl+R"][..]))
        );
        assert_eq!(
            EditorControl::RotateCcw.tooltip_parts(false),
            Some(("逆时针旋转 90°", &["Ctrl+Shift+R"][..]))
        );
        assert_eq!(
            EditorControl::FlipHorizontal.tooltip_parts(false),
            Some(("水平翻转", &["Ctrl+Shift+H"][..]))
        );
        assert_eq!(
            EditorControl::FlipVertical.tooltip_parts(false),
            Some(("垂直翻转", &["Ctrl+Shift+V"][..]))
        );
        assert_eq!(
            EditorControl::ExtendRows.tooltip_parts(false),
            Some(("向下扩展 32px 白边（扩展行）", &[][..]))
        );
        assert_eq!(
            EditorControl::ExtendColumns.tooltip_parts(false),
            Some(("向右扩展 32px 白边（扩展列）", &[][..]))
        );
    }

    #[test]
    fn transform_icons_paint_visible_pixels() {
        let color = Rgba::new(255, 255, 255, 255);
        for ctrl in [
            EditorControl::RotateCcw,
            EditorControl::RotateCw,
            EditorControl::FlipHorizontal,
            EditorControl::FlipVertical,
            EditorControl::ExtendRows,
            EditorControl::ExtendColumns,
        ] {
            let mut buf = vec![0u8; 48 * 48 * 4];
            {
                let mut surface = Surface::new(48, 48, &mut buf);
                match ctrl {
                    EditorControl::RotateCcw => {
                        draw_rotate_transform_icon(&mut surface, 24.0, 24.0, 24.0, color, false)
                    }
                    EditorControl::RotateCw => {
                        draw_rotate_transform_icon(&mut surface, 24.0, 24.0, 24.0, color, true)
                    }
                    EditorControl::FlipHorizontal => {
                        draw_flip_transform_icon(&mut surface, 24.0, 24.0, 24.0, color, true)
                    }
                    EditorControl::FlipVertical => {
                        draw_flip_transform_icon(&mut surface, 24.0, 24.0, 24.0, color, false)
                    }
                    EditorControl::ExtendRows => {
                        draw_extend_transform_icon(&mut surface, 24.0, 24.0, 24.0, color, true)
                    }
                    _ => draw_extend_transform_icon(&mut surface, 24.0, 24.0, 24.0, color, false),
                }
            }
            let painted = buf.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
            assert!(
                painted > 40,
                "{ctrl:?} icon painted only {painted} alpha pixels"
            );
        }
    }

    #[test]
    fn titlebar_renders_pureshot_blue_app_icon() {
        let w = 480i32;
        let h = 360i32;
        let doc = ImageEditorDoc::new(make_gradient_frame(200, 200));
        let layout = EditorLayout::compute(w, h, 1.0, &doc);
        let mut cache = CompositeCache::default();
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        let mut texts = Vec::new();
        {
            let mut surf = Surface::new(w as usize, h as usize, &mut buf);
            rasterize_editor_pixels(
                &mut surf,
                &layout,
                &doc,
                &mut cache,
                true,
                None,
                RenderScope::Full,
                &mut texts,
            );
        }

        // 检查标题栏左上角图标区（x: 14..36, y: 10..32）出现新版 PureShot 蓝色品牌像素，而非旧版橙色 R
        let mut blue_pixels = 0usize;
        let mut orange_pixels = 0usize;
        for py in 10..32 {
            for px in 14..36 {
                let off = (py * w as usize + px) * 4;
                let b = buf[off];
                let g = buf[off + 1];
                let r = buf[off + 2];
                if b > 180 && r < 100 {
                    blue_pixels += 1;
                }
                if r > 200 && (60..170).contains(&g) && b < 90 {
                    orange_pixels += 1;
                }
            }
        }
        assert!(
            blue_pixels >= 12,
            "expected PureShot blue brand pixels in titlebar icon, got {blue_pixels}"
        );
        assert_eq!(
            orange_pixels, 0,
            "titlebar icon should not contain legacy orange R pixels"
        );
    }

    #[test]
    fn mosaic_tiles_match_full_export_with_padding() {
        for mode in [StrokeMode::Rect, StrokeMode::Brush] {
            for effect in [MosaicEffect::Pixelate, MosaicEffect::Blur] {
                let mut doc = ImageEditorDoc::new(make_nonlinear_frame(512, 512));
                let (rect, points) = match mode {
                    StrokeMode::Rect => (PhysicalRect::new(30, 30, 452, 452), Vec::new()),
                    StrokeMode::Brush => (
                        PhysicalRect::new(0, 0, 1, 1),
                        vec![
                            PhysicalPoint::new(80, 80),
                            PhysicalPoint::new(256, 256),
                            PhysicalPoint::new(432, 432),
                        ],
                    ),
                };
                doc.canvas.items.push(Annotation::Mosaic {
                    mode,
                    rect,
                    points,
                    brush_radius: 40.0,
                    effect,
                    strength: match effect {
                        MosaicEffect::Pixelate => 8,
                        MosaicEffect::Blur => 16,
                        MosaicEffect::Grayscale
                        | MosaicEffect::Invert
                        | MosaicEffect::Emboss
                        | MosaicEffect::Brightness => 12,
                    },
                });
                let expected = doc.export_frame();
                let mut cache = AnnotationTileCache::default();

                for vis in [
                    PhysicalRect::new(0, 0, 64, 64),
                    PhysicalRect::new(224, 224, 64, 64),
                    PhysicalRect::new(448, 448, 64, 64),
                ] {
                    let (bgra, width, height, origin) = cache.ensure(&doc, vis);
                    assert_tile_matches_export(
                        &expected,
                        bgra,
                        width,
                        height,
                        origin,
                        vis,
                        &format!("{mode:?}/{effect:?} padded tile at vis={vis:?}"),
                    );
                }
            }
        }
    }

    #[test]
    fn mosaic_tiles_match_full_export_without_padding() {
        let base = make_nonlinear_frame(2560, 1440);
        for mode in [StrokeMode::Rect, StrokeMode::Brush] {
            for effect in [MosaicEffect::Pixelate, MosaicEffect::Blur] {
                let mut doc = ImageEditorDoc::new(base.clone());
                let (rect, points) = match mode {
                    StrokeMode::Rect => (PhysicalRect::new(201, 101, 300, 300), Vec::new()),
                    StrokeMode::Brush => (
                        PhysicalRect::new(0, 0, 1, 1),
                        vec![PhysicalPoint::new(259, 131)],
                    ),
                };
                doc.canvas.items.push(Annotation::Mosaic {
                    mode,
                    rect,
                    points,
                    brush_radius: 40.0,
                    effect,
                    strength: match effect {
                        MosaicEffect::Pixelate => 8,
                        MosaicEffect::Blur => 16,
                        MosaicEffect::Grayscale
                        | MosaicEffect::Invert
                        | MosaicEffect::Emboss
                        | MosaicEffect::Brightness => 12,
                    },
                });
                let expected = doc.export_frame();
                let vis = PhysicalRect::new(256, 128, 2048, 1280);
                let mut cache = AnnotationTileCache::default();
                let (bgra, width, height, origin) = cache.ensure(&doc, vis);
                assert_tile_matches_export(
                    &expected,
                    bgra,
                    width,
                    height,
                    origin,
                    vis,
                    &format!("{mode:?}/{effect:?} zero-padding tile"),
                );
            }
        }
    }

    #[test]
    fn mosaic_cache_rechecks_source_for_new_viewport() {
        let mut doc = ImageEditorDoc::new(make_nonlinear_frame(500, 400));
        for rect in [
            PhysicalRect::new(0, 0, 300, 100),
            PhysicalRect::new(250, 150, 100, 100),
        ] {
            push_mosaic(
                &mut doc,
                StrokeMode::Rect,
                rect,
                Vec::new(),
                MosaicEffect::Pixelate,
                32,
                40.0,
            );
        }
        let expected = doc.export_frame();
        let mut cache = AnnotationTileCache::default();
        for vis in [
            PhysicalRect::new(0, 0, 50, 50),
            PhysicalRect::new(279, 219, 20, 20),
        ] {
            let (bgra, width, height, origin) = cache.ensure(&doc, vis);
            assert_tile_matches_export(
                &expected,
                bgra,
                width,
                height,
                origin,
                vis,
                &format!("cache recheck at vis={vis:?}"),
            );
        }

        push_mosaic(
            &mut doc,
            StrokeMode::Rect,
            PhysicalRect::new(275, 215, 30, 30),
            Vec::new(),
            MosaicEffect::Blur,
            16,
            40.0,
        );
        let expected = doc.export_frame();
        let vis = PhysicalRect::new(279, 219, 20, 20);
        let (bgra, width, height, origin) = cache.ensure(&doc, vis);
        assert_tile_matches_export(
            &expected,
            bgra,
            width,
            height,
            origin,
            vis,
            "canvas fingerprint invalidates the full-frame cache",
        );
    }

    #[test]
    fn mosaic_tiles_include_previous_rect_source_dependencies() {
        let mut doc = ImageEditorDoc::new(make_nonlinear_frame(512, 512));
        for rect in [
            PhysicalRect::new(0, 0, 300, 300),
            PhysicalRect::new(200, 200, 200, 200),
        ] {
            push_mosaic(
                &mut doc,
                StrokeMode::Rect,
                rect,
                Vec::new(),
                MosaicEffect::Pixelate,
                8,
                40.0,
            );
        }
        let expected = doc.export_frame();
        let vis = PhysicalRect::new(301, 301, 40, 40);
        let mut cache = AnnotationTileCache::default();
        let (bgra, width, height, origin) = cache.ensure(&doc, vis);
        assert_tile_matches_export(
            &expected,
            bgra,
            width,
            height,
            origin,
            vis,
            "previous Rect changes the next mosaic source",
        );
    }

    #[test]
    fn mosaic_tiles_include_previous_brush_point_source_dependencies() {
        let mut doc = ImageEditorDoc::new(make_nonlinear_frame(2560, 1440));
        push_mosaic(
            &mut doc,
            StrokeMode::Brush,
            PhysicalRect::new(0, 0, 1, 1),
            vec![PhysicalPoint::new(200, 150), PhysicalPoint::new(290, 150)],
            MosaicEffect::Pixelate,
            8,
            50.0,
        );
        let expected = doc.export_frame();
        let vis = PhysicalRect::new(253, 128, 2048, 1280);
        let mut cache = AnnotationTileCache::default();
        let (bgra, width, height, origin) = cache.ensure(&doc, vis);
        assert_tile_matches_export(
            &expected,
            bgra,
            width,
            height,
            origin,
            vis,
            "previous Brush point changes the next point source",
        );
    }

    #[test]
    fn mosaic_actual_size_blit_matches_full_export() {
        let mut doc = ImageEditorDoc::new(make_nonlinear_frame(512, 512));
        for rect in [
            PhysicalRect::new(0, 0, 300, 300),
            PhysicalRect::new(200, 200, 200, 200),
        ] {
            push_mosaic(
                &mut doc,
                StrokeMode::Rect,
                rect,
                Vec::new(),
                MosaicEffect::Pixelate,
                8,
                40.0,
            );
        }
        let expected = doc.export_frame();
        doc.viewport.reset_actual_size();
        let canvas_rc = PhysicalRect::new(0, 0, 512, 512);
        let (sx, sy, sw, sh) = doc
            .viewport
            .image_screen_rect(canvas_rc, doc.width(), doc.height());
        let mut cache = CompositeCache::default();
        let mut actual = vec![0xCCu8; 512 * 512 * 4];
        {
            let mut surface = Surface::new(512, 512, &mut actual);
            blit_viewport_image(&mut surface, &doc, &mut cache, canvas_rc, sx, sy, sw, sh);
        }
        assert_eq!(actual, expected.bgra);
    }

    #[test]
    fn non_mosaic_annotation_keeps_partial_tile_cache() {
        let mut doc = ImageEditorDoc::new(make_nonlinear_frame(512, 512));
        doc.select_tool(Some(EditorTool::Annotate(ToolKind::Step)));
        doc.canvas.begin_draw(PhysicalPoint::new(2, 2));
        doc.select_tool(None);
        let mut cache = AnnotationTileCache::default();

        let (_, width, height, origin) = cache.ensure(&doc, PhysicalRect::new(40, 40, 20, 20));
        let first_src = cache.src_rect;
        assert_ne!(first_src, PhysicalRect::new(0, 0, 512, 512));

        let (_, next_width, next_height, next_origin) =
            cache.ensure(&doc, PhysicalRect::new(41, 41, 20, 20));
        assert_eq!(cache.src_rect, first_src);
        assert_eq!(
            (next_width, next_height, next_origin),
            (width, height, origin)
        );
    }

    #[test]
    fn mosaic_full_frame_cache_reuses_across_viewports() {
        let mut doc = ImageEditorDoc::new(make_nonlinear_frame(128, 128));
        push_mosaic(
            &mut doc,
            StrokeMode::Rect,
            PhysicalRect::new(0, 0, 100, 100),
            Vec::new(),
            MosaicEffect::Pixelate,
            8,
            40.0,
        );
        let expected = doc.export_frame();
        let mut cache = AnnotationTileCache::default();
        let first_vis = PhysicalRect::new(0, 0, 16, 16);
        let (bgra, width, height, origin) = cache.ensure(&doc, first_vis);
        assert_tile_matches_export(
            &expected,
            bgra,
            width,
            height,
            origin,
            first_vis,
            "initial full-frame cache fill",
        );
        assert_eq!(cache.src_rect, PhysicalRect::new(0, 0, 128, 128));

        cache.bgra[0] = cache.bgra[0].wrapping_add(1);
        let sentinel = cache.bgra[0];
        let second_vis = PhysicalRect::new(32, 32, 16, 16);
        let (bgra, width, height, origin) = cache.ensure(&doc, second_vis);
        assert_tile_matches_export(
            &expected,
            bgra,
            width,
            height,
            origin,
            second_vis,
            "cross-viewport full-frame cache reuse",
        );
        assert_eq!(cache.bgra[0], sentinel, "full frame was rebuilt");
    }

    #[test]
    fn mosaic_full_frame_cache_invalidates_on_frame_epoch() {
        let mut doc = ImageEditorDoc::new(make_nonlinear_frame(128, 128));
        push_mosaic(
            &mut doc,
            StrokeMode::Rect,
            PhysicalRect::new(0, 0, 100, 100),
            Vec::new(),
            MosaicEffect::Pixelate,
            8,
            40.0,
        );
        let vis = PhysicalRect::new(16, 16, 16, 16);
        let mut cache = AnnotationTileCache::default();
        let expected = doc.export_frame();
        let (bgra, width, height, origin) = cache.ensure(&doc, vis);
        assert_tile_matches_export(
            &expected,
            bgra,
            width,
            height,
            origin,
            vis,
            "initial frame epoch",
        );

        cache.bgra[0] = cache.bgra[0].wrapping_add(1);
        let sentinel = cache.bgra[0];
        let changed = (16 * 128 + 16) * 4;
        doc.frame.bgra[changed..changed + 4].copy_from_slice(&[1, 2, 3, 4]);
        doc.frame_epoch = doc.frame_epoch.wrapping_add(1);
        let expected = doc.export_frame();
        let (bgra, width, height, origin) = cache.ensure(&doc, vis);
        assert_tile_matches_export(
            &expected,
            bgra,
            width,
            height,
            origin,
            vis,
            "advanced frame epoch",
        );
        assert_ne!(
            cache.bgra[0], sentinel,
            "stale frame epoch cache was reused"
        );
    }

    #[test]
    fn mosaic_full_frame_matches_export_with_watermark_and_nonzero_origin() {
        let mut frame = make_nonlinear_frame(256, 128);
        frame.bounds = PhysicalRect::new(17, 23, 256, 128);
        let mut doc = ImageEditorDoc::new(frame);
        push_mosaic(
            &mut doc,
            StrokeMode::Rect,
            PhysicalRect::new(30, 20, 100, 80),
            Vec::new(),
            MosaicEffect::Blur,
            16,
            40.0,
        );
        doc.canvas.items.push(Annotation::Watermark {
            text: "水印".into(),
            color: Rgba::new(0x88, 0x90, 0x9E, 0xFF),
            font_size: 24,
            opacity: 28,
            angle_deg: -30,
            spacing: 90,
            offset_x: 0,
            offset_y: 0,
        });
        let expected = doc.export_frame();
        assert_eq!(expected.bounds, PhysicalRect::new(17, 23, 256, 128));

        let vis = PhysicalRect::new(0, 0, 256, 128);
        let mut cache = AnnotationTileCache::default();
        let (bgra, width, height, origin) = cache.ensure(&doc, vis);
        assert_tile_matches_export(
            &expected,
            bgra,
            width,
            height,
            origin,
            vis,
            "watermark and nonzero original origin",
        );
    }
}
