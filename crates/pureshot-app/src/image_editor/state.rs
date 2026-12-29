//! 图像编辑器纯状态机、视口缩放平移变换、条带裁切与框选裁剪像素算法。
//!
//! 刻意与 Win32 窗口消息和软件光栅化彻底解耦，确保坐标映射、裁切拼接与跨标注撤销栈均可独立单元测试。

use pureshot_core::{CapturedFrame, PhysicalPoint, PhysicalRect, Rgba};
use pureshot_ui::canvas::transform::{
    flip_annotations_horizontal, flip_annotations_vertical, rotate_annotations_90_ccw,
    rotate_annotations_90_cw,
};

use crate::canvas::{Annotation, AnnotationCanvas, ToolKind};

pub const MIN_ZOOM: f32 = 0.10;
pub const MAX_ZOOM: f32 = 5.0;
const MAX_IMAGE_UNDO: usize = 12;
/// 「扩展行 / 扩展列」每次在图像底部或右侧新增的条带像素宽度。
pub const EXTEND_STRIP_PX: u32 = 32;
/// 扩展条带填充的白色背景。
const EXTEND_BACKGROUND: Rgba = Rgba::new(255, 255, 255, 255);

/// 编辑器工具集合（未选中任何工具时默认处于鼠标拖拽平移 + 滚轮缩放模式）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorTool {
    /// 条带裁切：拖拽或单击删减纵向整列 / 横向整行并无缝拼接。
    StripCut,
    /// 框选裁剪：拖拽矩形保留框内图像并支持 8 向控点微调。
    RectCrop,
    /// 矢量标注工具（复用 `AnnotationCanvas`）。
    Annotate(ToolKind),
}

/// 条带裁切轴向模式（支持自动方向判断，或显式锁定裁剪行 / 裁剪列）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripAxisMode {
    /// 自动：横向拖拽裁切列、纵向拖拽裁切行；单击时按图像纵横比自动决定。
    Auto,
    /// 裁剪行：强制横向整宽条带（移除选中行并上下无缝拼接）。
    Row,
    /// 裁剪列：强制纵向整高条带（移除选中列并左右无缝拼接）。
    Column,
}

/// 条带裁切方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripOrientation {
    /// 纵向整高条带：移除水平区间 `start..end` 的全部像素列并左右拼接。
    Vertical,
    /// 横向整宽条带：移除垂直区间 `start..end` 的全部像素行并上下拼接。
    Horizontal,
}

/// 待确认的条带裁切选区（图像像素坐标系）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StripSelection {
    pub orientation: StripOrientation,
    pub start: i32,
    pub end: i32,
}

impl StripSelection {
    pub fn normalized(self) -> (i32, i32) {
        if self.start <= self.end {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        }
    }

    pub fn is_valid(self, img_w: u32, img_h: u32) -> bool {
        let limit = match self.orientation {
            StripOrientation::Vertical => img_w as i32,
            StripOrientation::Horizontal => img_h as i32,
        };
        let (a, b) = self.normalized();
        let a = a.clamp(0, limit);
        let b = b.clamp(0, limit);
        let cut = b - a;
        cut >= 4 && (limit - cut) >= 16
    }
}

/// 条带或框选裁剪的拖拽调节控点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropHandle {
    StripStart,
    StripEnd,
    StripMove,
    Move,
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

/// 视口缩放与居中平移变换。
#[derive(Debug, Clone, Copy)]
pub struct ViewportTransform {
    pub zoom: f32,
    /// 图像中心相对画布视口中心的屏幕像素偏移。
    pub pan_x: f32,
    pub pan_y: f32,
}

impl Default for ViewportTransform {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
        }
    }
}

impl ViewportTransform {
    /// 自动缩放使整张图片舒适居中贴合视口（不主动放大超过 100%）。
    pub fn fit_to_canvas(&mut self, img_w: u32, img_h: u32, canvas_rect: PhysicalRect, scale: f32) {
        let pad = 28.0 * scale.clamp(1.0, 3.0);
        let avail_w = (canvas_rect.width as f32 - pad * 2.0).max(40.0);
        let avail_h = (canvas_rect.height as f32 - pad * 2.0).max(40.0);
        let zx = avail_w / img_w.max(1) as f32;
        let zy = avail_h / img_h.max(1) as f32;
        self.zoom = zx.min(zy).min(1.0).clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    /// 重置为 100% 原始像素视图并居中。
    pub fn reset_actual_size(&mut self) {
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    pub fn zoom_percent(&self) -> u32 {
        (self.zoom * 100.0).round().max(1.0) as u32
    }

    /// 返回图像在窗口客户区中的浮点矩形 `(x, y, width, height)`。
    pub fn image_screen_rect(
        &self,
        canvas_rect: PhysicalRect,
        img_w: u32,
        img_h: u32,
    ) -> (f32, f32, f32, f32) {
        let cx = canvas_rect.x as f32 + canvas_rect.width as f32 * 0.5 + self.pan_x;
        let cy = canvas_rect.y as f32 + canvas_rect.height as f32 * 0.5 + self.pan_y;
        let sw = img_w as f32 * self.zoom;
        let sh = img_h as f32 * self.zoom;
        (cx - sw * 0.5, cy - sh * 0.5, sw, sh)
    }

    /// 以鼠标所在客户区点为锚点平滑缩放：
    /// - 指针位于图像内部时保持指针下像素静止；
    /// - 指针位于四周空白点阵区时围绕图像当前中心缩放，避免画面莫名漂移。
    pub fn zoom_around_point(
        &mut self,
        factor: f32,
        anchor: PhysicalPoint,
        canvas_rect: PhysicalRect,
        img_w: u32,
        img_h: u32,
    ) -> bool {
        let next_zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (next_zoom - self.zoom).abs() < 1e-4 {
            return false;
        }
        let (sx, sy, sw, sh) = self.image_screen_rect(canvas_rect, img_w, img_h);
        let ax = anchor.x as f32;
        let ay = anchor.y as f32;
        let inside_img = ax >= sx && ax <= sx + sw && ay >= sy && ay <= sy + sh;
        if inside_img {
            let ix = (ax - sx) / self.zoom;
            let iy = (ay - sy) / self.zoom;
            let canvas_cx = canvas_rect.x as f32 + canvas_rect.width as f32 * 0.5;
            let canvas_cy = canvas_rect.y as f32 + canvas_rect.height as f32 * 0.5;
            let new_img_x = ax - ix * next_zoom;
            let new_img_y = ay - iy * next_zoom;
            let new_center_x = new_img_x + img_w as f32 * next_zoom * 0.5;
            let new_center_y = new_img_y + img_h as f32 * next_zoom * 0.5;
            self.pan_x = new_center_x - canvas_cx;
            self.pan_y = new_center_y - canvas_cy;
        }
        self.zoom = next_zoom;
        self.clamp_pan(canvas_rect, img_w, img_h);
        true
    }

    /// 限制平移范围，确保图像始终至少保留一部分在画布视口内可见，不会拖丢到屏外。
    pub fn clamp_pan(&mut self, canvas_rect: PhysicalRect, img_w: u32, img_h: u32) {
        let sw = img_w as f32 * self.zoom;
        let sh = img_h as f32 * self.zoom;
        let cw = canvas_rect.width as f32;
        let ch = canvas_rect.height as f32;
        let keep_x = (sw * 0.5).min(64.0);
        let keep_y = (sh * 0.5).min(64.0);
        let max_pan_x = (cw * 0.5 + sw * 0.5 - keep_x).max(0.0);
        let max_pan_y = (ch * 0.5 + sh * 0.5 - keep_y).max(0.0);
        self.pan_x = self.pan_x.clamp(-max_pan_x, max_pan_x);
        self.pan_y = self.pan_y.clamp(-max_pan_y, max_pan_y);
    }

    pub fn client_to_image_f32(
        &self,
        pt: PhysicalPoint,
        canvas_rect: PhysicalRect,
        img_w: u32,
        img_h: u32,
    ) -> (f32, f32) {
        let (sx, sy, _, _) = self.image_screen_rect(canvas_rect, img_w, img_h);
        (
            (pt.x as f32 - sx) / self.zoom,
            (pt.y as f32 - sy) / self.zoom,
        )
    }

    pub fn client_to_image_clamped(
        &self,
        pt: PhysicalPoint,
        canvas_rect: PhysicalRect,
        img_w: u32,
        img_h: u32,
    ) -> PhysicalPoint {
        let (fx, fy) = self.client_to_image_f32(pt, canvas_rect, img_w, img_h);
        PhysicalPoint::new(
            (fx.round() as i32).clamp(0, img_w as i32),
            (fy.round() as i32).clamp(0, img_h as i32),
        )
    }

    pub fn image_to_client(
        &self,
        ix: f32,
        iy: f32,
        canvas_rect: PhysicalRect,
        img_w: u32,
        img_h: u32,
    ) -> (f32, f32) {
        let (sx, sy, _, _) = self.image_screen_rect(canvas_rect, img_w, img_h);
        (sx + ix * self.zoom, sy + iy * self.zoom)
    }
}

struct ImageSnapshot {
    frame: CapturedFrame,
    items: Vec<Annotation>,
    next_step: u32,
}

/// 图像编辑器核心文档状态（像素缓冲 + 矢量标注 + 裁切选区 + 统一撤销/重做栈）。
pub struct ImageEditorDoc {
    pub frame: CapturedFrame,
    pub orig_origin: PhysicalPoint,
    pub frame_epoch: u64,
    /// 当前选中的工具；`None` 表示未选中任何工具（直接鼠标左键拖拽平移 + 滚轮缩放）。
    pub active_tool: Option<EditorTool>,
    pub strip_axis: StripAxisMode,
    pub viewport: ViewportTransform,
    pub canvas: AnnotationCanvas,
    pub strip: Option<StripSelection>,
    pub crop_rect: Option<PhysicalRect>,
    image_undo: Vec<ImageSnapshot>,
    image_redo: Vec<ImageSnapshot>,
    /// 图像几何变换（旋转/翻转/扩展）后回填到画布、但没有画布内部快照对应的标注快照。
    /// 仅当 `canvas.items` 与 `canvas.next_step` 仍与该快照完全一致时，撤销优先回退图像级历史，
    /// 避免 `AnnotationCanvas::undo` 在无内部快照时退化为逐条弹出标注。
    canvas_items_without_history: Option<(Vec<Annotation>, u32)>,
}

impl ImageEditorDoc {
    pub fn new(mut frame: CapturedFrame) -> Self {
        let orig_origin = PhysicalPoint::new(frame.bounds.x, frame.bounds.y);
        frame.bounds.x = 0;
        frame.bounds.y = 0;
        Self {
            frame,
            orig_origin,
            frame_epoch: 1,
            // 打开后默认不选中任何工具，直接左键拖拽平移 + 滚轮缩放。
            active_tool: None,
            strip_axis: StripAxisMode::Auto,
            viewport: ViewportTransform::default(),
            canvas: AnnotationCanvas::default(),
            strip: None,
            crop_rect: None,
            image_undo: Vec::new(),
            image_redo: Vec::new(),
            canvas_items_without_history: None,
        }
    }

    /// 打开历史可编辑会话：在原始帧上恢复已提交标注与下一个序号，供继续编辑。
    pub fn new_with_session(
        frame: CapturedFrame,
        annotations: Vec<Annotation>,
        next_step: u32,
    ) -> Self {
        let mut doc = Self::new(frame);
        doc.canvas.items = annotations;
        doc.canvas.next_step = next_step;
        doc
    }

    pub fn width(&self) -> u32 {
        self.frame.width()
    }

    pub fn height(&self) -> u32 {
        self.frame.height()
    }

    /// 选中指定工具进入对应裁剪/标注模式；若传入 `None` 则取消选中并回到拖动模式。
    pub fn select_tool(&mut self, tool: Option<EditorTool>) {
        self.canvas.commit_text();
        self.canvas.commit_polyline();
        self.active_tool = tool;
        match tool {
            None => {
                self.canvas.active_tool = None;
                self.strip = None;
                self.crop_rect = None;
            }
            Some(EditorTool::StripCut) => {
                self.canvas.active_tool = None;
                self.crop_rect = None;
            }
            Some(EditorTool::RectCrop) => {
                self.canvas.active_tool = None;
                self.strip = None;
            }
            Some(EditorTool::Annotate(kind)) => {
                self.strip = None;
                self.crop_rect = None;
                self.canvas.select_tool(kind);
            }
        }
    }

    /// 点击工具栏图标：若该工具已选中则取消选中回到拖动模式，否则切换为该工具。
    pub fn toggle_tool(&mut self, tool: EditorTool) {
        if self.active_tool == Some(tool) {
            self.select_tool(None);
        } else {
            self.select_tool(Some(tool));
        }
    }

    /// 切换条带裁切轴向模式（自动 / 裁剪行 / 裁剪列），若当前已有选区则同步按新方向就地重落。
    pub fn set_strip_axis(&mut self, axis: StripAxisMode) {
        self.strip_axis = axis;
        self.select_tool(Some(EditorTool::StripCut));
        if let Some(sel) = self.strip {
            let target_orient = match axis {
                StripAxisMode::Row => Some(StripOrientation::Horizontal),
                StripAxisMode::Column => Some(StripOrientation::Vertical),
                StripAxisMode::Auto => None,
            };
            if let Some(orient) = target_orient {
                if sel.orientation != orient {
                    let center =
                        PhysicalPoint::new(self.width() as i32 / 2, self.height() as i32 / 2);
                    self.select_default_strip_at(center);
                }
            }
        }
    }

    /// 在条带裁切模式下单击画布时，于点击处立即落下一个可拖拽调节边界的默认裁切行或裁切列。
    pub fn select_default_strip_at(&mut self, img_pt: PhysicalPoint) {
        let w = self.width() as i32;
        let h = self.height() as i32;
        let orientation = match self.strip_axis {
            StripAxisMode::Row => StripOrientation::Horizontal,
            StripAxisMode::Column => StripOrientation::Vertical,
            StripAxisMode::Auto => {
                if h >= w {
                    StripOrientation::Horizontal
                } else {
                    StripOrientation::Vertical
                }
            }
        };
        let (limit, center) = match orientation {
            StripOrientation::Vertical => (w, img_pt.x.clamp(0, w)),
            StripOrientation::Horizontal => (h, img_pt.y.clamp(0, h)),
        };
        let max_cut = (limit - 16).max(0);
        if max_cut < 4 {
            return;
        }
        let span = ((limit as f32 * 0.16).round() as i32)
            .clamp(32, 220)
            .min(max_cut)
            .max(4);
        let half = span / 2;
        let start = (center - half).clamp(0, (limit - span).max(0));
        let end = (start + span).min(limit);
        let sel = StripSelection {
            orientation,
            start,
            end,
        };
        if sel.is_valid(self.width(), self.height()) {
            self.strip = Some(sel);
        }
    }

    pub fn cancel_pending_cut(&mut self) -> bool {
        self.strip.take().is_some() | self.crop_rect.take().is_some()
    }

    /// 执行当前待确认的条带裁切或框选裁剪，并将前序图像与矢量标注完整压入撤销栈。
    pub fn apply_pending_cut(&mut self) -> bool {
        let w = self.width();
        let h = self.height();

        enum CutOp {
            Strip(StripSelection),
            Crop(PhysicalRect),
        }

        let op = if let Some(sel) = self.strip.filter(|s| s.is_valid(w, h)) {
            CutOp::Strip(sel)
        } else if let Some(rc) = self.crop_rect.filter(|r| r.width >= 8 && r.height >= 8) {
            CutOp::Crop(rc)
        } else {
            return false;
        };

        self.canvas.commit_text();
        self.canvas.commit_polyline();

        let prev_snapshot = ImageSnapshot {
            frame: self.frame.clone(),
            items: self.canvas.items.clone(),
            next_step: self.canvas.next_step,
        };

        // 先将当前已有矢量标注烘焙到临时帧上，再执行精确像素裁切，确保裁切前标注与图像像素严格对齐。
        let mut baked = self.frame.clone();
        self.canvas.composite_onto_frame(&mut baked);

        let next_frame = match op {
            CutOp::Strip(sel) => excise_strip(&baked, sel),
            CutOp::Crop(rc) => crop_frame(&baked, rc),
        };
        let Some(next_frame) = next_frame else {
            return false;
        };

        if self.image_undo.len() >= MAX_IMAGE_UNDO {
            self.image_undo.remove(0);
        }
        self.image_undo.push(prev_snapshot);
        self.image_redo.clear();

        self.frame = next_frame;
        self.canvas.clear_annotations();
        self.canvas_items_without_history = None;
        self.strip = None;
        self.crop_rect = None;
        self.frame_epoch = self.frame_epoch.wrapping_add(1);
        true
    }

    pub fn can_undo(&self) -> bool {
        self.canvas.can_undo() || !self.image_undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.canvas.redo_stack.is_empty() || !self.image_redo.is_empty()
    }

    /// 画布是否存在未提交的绘制草稿或文字编辑态（此时撤销应先由画布自身处理）。
    fn canvas_has_inflight_edit(&self) -> bool {
        let c = &self.canvas;
        c.draft.is_some()
            || c.polyline_draft.is_some()
            || c.eraser_rect.is_some()
            || c.is_editing_text()
    }

    /// 画布标注是否仍与“图像变换后回填、无画布内部历史”的快照完全一致。
    fn canvas_matches_synced_snapshot(&self) -> bool {
        self.canvas_items_without_history
            .as_ref()
            .is_some_and(|(items, next_step)| {
                *next_step == self.canvas.next_step && *items == self.canvas.items
            })
    }

    /// 弹出一份图像撤销快照并原子恢复其中的帧、标注与下一个序号。
    fn undo_image_snapshot(&mut self) -> bool {
        let Some(prev) = self.image_undo.pop() else {
            return false;
        };
        self.canvas.commit_text();
        self.canvas.commit_polyline();
        let current = ImageSnapshot {
            frame: self.frame.clone(),
            items: self.canvas.items.clone(),
            next_step: self.canvas.next_step,
        };
        self.image_redo.push(current);

        self.frame = prev.frame;
        self.canvas.clear_annotations();
        self.canvas.items = prev.items;
        self.canvas.next_step = prev.next_step;
        self.canvas_items_without_history =
            Some((self.canvas.items.clone(), self.canvas.next_step));
        self.strip = None;
        self.crop_rect = None;
        self.frame_epoch = self.frame_epoch.wrapping_add(1);
        true
    }

    pub fn undo(&mut self) -> bool {
        // 图像变换回填的标注没有画布内部快照：在标注未被改动时优先整体回退图像变换。
        if !self.canvas_has_inflight_edit() && self.canvas_matches_synced_snapshot() {
            if self.undo_image_snapshot() {
                return true;
            }
            // 图像撤销栈已空：清除同步标记，退回画布既有撤销行为。
            self.canvas_items_without_history = None;
            return self.canvas.undo();
        }
        if self.canvas.undo() {
            return true;
        }
        self.undo_image_snapshot()
    }

    pub fn redo(&mut self) -> bool {
        if self.canvas.redo() {
            return true;
        }
        let Some(next) = self.image_redo.pop() else {
            return false;
        };
        self.canvas.commit_text();
        self.canvas.commit_polyline();
        let current = ImageSnapshot {
            frame: self.frame.clone(),
            items: self.canvas.items.clone(),
            next_step: self.canvas.next_step,
        };
        self.image_undo.push(current);

        self.frame = next.frame;
        self.canvas.clear_annotations();
        self.canvas.items = next.items;
        self.canvas.next_step = next.next_step;
        self.canvas_items_without_history =
            Some((self.canvas.items.clone(), self.canvas.next_step));
        self.strip = None;
        self.crop_rect = None;
        self.frame_epoch = self.frame_epoch.wrapping_add(1);
        true
    }

    /// 统一提交一次图像级几何变换（旋转/翻转/扩展）：
    /// 先提交正在编辑的文字/折线草稿，像素变换失败时保持全部状态不变并返回 `false`；
    /// 成功时把变换前的帧与标注压入图像撤销栈、同步变换矢量标注坐标，并重置画布内部撤销历史。
    fn commit_geometry_change(
        &mut self,
        build_frame: impl FnOnce(&CapturedFrame) -> Result<CapturedFrame, String>,
        transform_items: impl FnOnce(&mut [Annotation]),
    ) -> bool {
        self.canvas.commit_text();
        self.canvas.commit_polyline();
        let Ok(next_frame) = build_frame(&self.frame) else {
            return false;
        };
        let items_before = self.canvas.items.clone();
        let next_step = self.canvas.next_step;
        let mut next_items = items_before.clone();
        transform_items(&mut next_items);

        if self.image_undo.len() >= MAX_IMAGE_UNDO {
            self.image_undo.remove(0);
        }
        self.image_undo.push(ImageSnapshot {
            frame: self.frame.clone(),
            items: items_before,
            next_step,
        });
        self.image_redo.clear();

        self.frame = next_frame;
        self.canvas.clear_annotations();
        self.canvas.items = next_items;
        self.canvas.next_step = next_step;
        self.canvas_items_without_history = Some((self.canvas.items.clone(), next_step));
        self.strip = None;
        self.crop_rect = None;
        self.frame_epoch = self.frame_epoch.wrapping_add(1);
        true
    }

    /// 顺时针旋转 90°：像素与全部矢量标注同步旋转，可整体撤销。
    pub fn rotate_cw(&mut self) -> bool {
        let (w, h) = (self.width(), self.height());
        self.commit_geometry_change(pureshot_core::rotate90_cw, |items| {
            rotate_annotations_90_cw(items, w, h);
        })
    }

    /// 逆时针旋转 90°：像素与全部矢量标注同步旋转，可整体撤销。
    pub fn rotate_ccw(&mut self) -> bool {
        let (w, h) = (self.width(), self.height());
        self.commit_geometry_change(pureshot_core::rotate90_ccw, |items| {
            rotate_annotations_90_ccw(items, w, h);
        })
    }

    /// 水平翻转（左右镜像）：像素与全部矢量标注同步镜像，可整体撤销。
    pub fn flip_horizontal(&mut self) -> bool {
        let w = self.width();
        self.commit_geometry_change(pureshot_core::flip_horizontal, |items| {
            flip_annotations_horizontal(items, w);
        })
    }

    /// 垂直翻转（上下镜像）：像素与全部矢量标注同步镜像，可整体撤销。
    pub fn flip_vertical(&mut self) -> bool {
        let h = self.height();
        self.commit_geometry_change(pureshot_core::flip_vertical, |items| {
            flip_annotations_vertical(items, h);
        })
    }

    /// 向下扩展 `EXTEND_STRIP_PX` 像素白色条带（条带扩展），原图与标注位置不变，可整体撤销。
    pub fn extend_rows(&mut self) -> bool {
        self.commit_geometry_change(
            |frame| {
                pureshot_core::extend_canvas(frame, 0, 0, 0, EXTEND_STRIP_PX, EXTEND_BACKGROUND)
            },
            |_| {},
        )
    }

    /// 向右扩展 `EXTEND_STRIP_PX` 像素白色条带（条带扩展），原图与标注位置不变，可整体撤销。
    pub fn extend_columns(&mut self) -> bool {
        self.commit_geometry_change(
            |frame| {
                pureshot_core::extend_canvas(frame, 0, 0, EXTEND_STRIP_PX, 0, EXTEND_BACKGROUND)
            },
            |_| {},
        )
    }

    /// 先完成当前草稿，再导出包含全部矢量标注的原始分辨率图像帧。
    pub fn export_frame(&mut self) -> CapturedFrame {
        self.canvas.finish_draw();
        let mut out = self.frame.clone();
        out.bounds.x = 0;
        out.bounds.y = 0;
        self.canvas.composite_onto_frame(&mut out);
        out.bounds.x = self.orig_origin.x;
        out.bounds.y = self.orig_origin.y;
        out
    }

    /// 计算悬浮在红色裁切条带或裁剪选区内部的白色圆角「裁剪」确认胶囊按钮位置。
    pub fn cut_confirm_button_rect(
        &self,
        canvas_rect: PhysicalRect,
        scale: f32,
    ) -> Option<PhysicalRect> {
        let w = self.width();
        let h = self.height();
        let (sx, sy, sw, sh) = self.viewport.image_screen_rect(canvas_rect, w, h);
        let btn_w = (92.0 * scale).round() as i32;
        let btn_h = (34.0 * scale).round() as i32;

        let region = if let Some(sel) = self.strip.filter(|s| s.is_valid(w, h)) {
            let (a, b) = sel.normalized();
            match sel.orientation {
                StripOrientation::Vertical => {
                    let x0 = (sx + a as f32 * self.viewport.zoom).round() as i32;
                    let x1 = (sx + b as f32 * self.viewport.zoom).round() as i32;
                    let y0 = sy.round() as i32;
                    let y1 = (sy + sh).round() as i32;
                    PhysicalRect::new(x0, y0, (x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32)
                }
                StripOrientation::Horizontal => {
                    let x0 = sx.round() as i32;
                    let x1 = (sx + sw).round() as i32;
                    let y0 = (sy + a as f32 * self.viewport.zoom).round() as i32;
                    let y1 = (sy + b as f32 * self.viewport.zoom).round() as i32;
                    PhysicalRect::new(x0, y0, (x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32)
                }
            }
        } else {
            let rc = self.crop_rect.filter(|r| r.width >= 8 && r.height >= 8)?;
            let x0 = (sx + rc.x as f32 * self.viewport.zoom).round() as i32;
            let y0 = (sy + rc.y as f32 * self.viewport.zoom).round() as i32;
            let x1 = (sx + rc.right() as f32 * self.viewport.zoom).round() as i32;
            let y1 = (sy + rc.bottom() as f32 * self.viewport.zoom).round() as i32;
            PhysicalRect::new(x0, y0, (x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32)
        };

        let visible = region.intersect(&canvas_rect)?;
        let cx = visible.x + visible.width as i32 / 2;
        let cy = visible.y + visible.height as i32 / 2;
        let pad = (12.0 * scale).round() as i32;
        let bx = (cx - btn_w / 2).clamp(
            canvas_rect.x + pad,
            (canvas_rect.right() - btn_w - pad).max(canvas_rect.x + pad),
        );
        let by = (cy - btn_h / 2).clamp(
            canvas_rect.y + pad,
            (canvas_rect.bottom() - btn_h - pad).max(canvas_rect.y + pad),
        );
        Some(PhysicalRect::new(bx, by, btn_w as u32, btn_h as u32))
    }

    /// 命中测试条带裁切的左右/上下虚线边界或带内区域，支持拖拽微调裁切范围。
    pub fn hit_strip_handle(
        &self,
        pt: PhysicalPoint,
        canvas_rect: PhysicalRect,
        scale: f32,
    ) -> Option<CropHandle> {
        let sel = self
            .strip
            .filter(|s| s.is_valid(self.width(), self.height()))?;
        let (sx, sy, sw, sh) =
            self.viewport
                .image_screen_rect(canvas_rect, self.width(), self.height());
        let tol = (7.0 * scale).round() as i32;
        let (a, b) = sel.normalized();
        match sel.orientation {
            StripOrientation::Vertical => {
                if (pt.y as f32) < sy - tol as f32 || (pt.y as f32) > sy + sh + tol as f32 {
                    return None;
                }
                let x0 = (sx + a as f32 * self.viewport.zoom).round() as i32;
                let x1 = (sx + b as f32 * self.viewport.zoom).round() as i32;
                if (pt.x - x0).abs() <= tol {
                    Some(CropHandle::StripStart)
                } else if (pt.x - x1).abs() <= tol {
                    Some(CropHandle::StripEnd)
                } else if pt.x > x0 && pt.x < x1 {
                    Some(CropHandle::StripMove)
                } else {
                    None
                }
            }
            StripOrientation::Horizontal => {
                if (pt.x as f32) < sx - tol as f32 || (pt.x as f32) > sx + sw + tol as f32 {
                    return None;
                }
                let y0 = (sy + a as f32 * self.viewport.zoom).round() as i32;
                let y1 = (sy + b as f32 * self.viewport.zoom).round() as i32;
                if (pt.y - y0).abs() <= tol {
                    Some(CropHandle::StripStart)
                } else if (pt.y - y1).abs() <= tol {
                    Some(CropHandle::StripEnd)
                } else if pt.y > y0 && pt.y < y1 {
                    Some(CropHandle::StripMove)
                } else {
                    None
                }
            }
        }
    }

    /// 命中测试框选裁剪的 8 个缩放控点及框内平移区。
    pub fn hit_crop_handle(
        &self,
        pt: PhysicalPoint,
        canvas_rect: PhysicalRect,
        scale: f32,
    ) -> Option<CropHandle> {
        let rc = self.crop_rect.filter(|r| r.width >= 8 && r.height >= 8)?;
        let (x0f, y0f) = self.viewport.image_to_client(
            rc.x as f32,
            rc.y as f32,
            canvas_rect,
            self.width(),
            self.height(),
        );
        let (x1f, y1f) = self.viewport.image_to_client(
            rc.right() as f32,
            rc.bottom() as f32,
            canvas_rect,
            self.width(),
            self.height(),
        );
        let x0 = x0f.round() as i32;
        let y0 = y0f.round() as i32;
        let x1 = x1f.round() as i32;
        let y1 = y1f.round() as i32;
        let tol = (8.0 * scale).round() as i32;

        let near_l = (pt.x - x0).abs() <= tol;
        let near_r = (pt.x - x1).abs() <= tol;
        let near_t = (pt.y - y0).abs() <= tol;
        let near_b = (pt.y - y1).abs() <= tol;
        let in_x = pt.x >= x0 - tol && pt.x <= x1 + tol;
        let in_y = pt.y >= y0 - tol && pt.y <= y1 + tol;

        if near_l && near_t {
            Some(CropHandle::TopLeft)
        } else if near_r && near_t {
            Some(CropHandle::TopRight)
        } else if near_r && near_b {
            Some(CropHandle::BottomRight)
        } else if near_l && near_b {
            Some(CropHandle::BottomLeft)
        } else if near_t && in_x {
            Some(CropHandle::Top)
        } else if near_b && in_x {
            Some(CropHandle::Bottom)
        } else if near_l && in_y {
            Some(CropHandle::Left)
        } else if near_r && in_y {
            Some(CropHandle::Right)
        } else if pt.x > x0 && pt.x < x1 && pt.y > y0 && pt.y < y1 {
            Some(CropHandle::Move)
        } else {
            None
        }
    }
}

/// 从图像中删减一条纵向或横向条带，并将两侧剩余画面无缝拼接为新帧。
pub fn excise_strip(frame: &CapturedFrame, sel: StripSelection) -> Option<CapturedFrame> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    if w == 0 || h == 0 || !sel.is_valid(frame.width(), frame.height()) {
        return None;
    }
    let (a, b) = sel.normalized();
    match sel.orientation {
        StripOrientation::Vertical => {
            let x0 = (a.max(0) as usize).min(w);
            let x1 = (b.max(0) as usize).min(w);
            let cut = x1.saturating_sub(x0);
            let new_w = w.checked_sub(cut)?;
            if new_w < 16 {
                return None;
            }
            let mut bgra = Vec::with_capacity(new_w * h * 4);
            let src_stride = w * 4;
            let left_bytes = x0 * 4;
            let right_off = x1 * 4;
            for y in 0..h {
                let row = &frame.bgra[y * src_stride..(y + 1) * src_stride];
                if left_bytes > 0 {
                    bgra.extend_from_slice(&row[..left_bytes]);
                }
                if right_off < src_stride {
                    bgra.extend_from_slice(&row[right_off..]);
                }
            }
            Some(CapturedFrame {
                bounds: PhysicalRect::new(0, 0, new_w as u32, h as u32),
                bgra,
            })
        }
        StripOrientation::Horizontal => {
            let y0 = (a.max(0) as usize).min(h);
            let y1 = (b.max(0) as usize).min(h);
            let cut = y1.saturating_sub(y0);
            let new_h = h.checked_sub(cut)?;
            if new_h < 16 {
                return None;
            }
            let row_bytes = w * 4;
            let mut bgra = Vec::with_capacity(w * new_h * 4);
            if y0 > 0 {
                bgra.extend_from_slice(&frame.bgra[..y0 * row_bytes]);
            }
            if y1 < h {
                bgra.extend_from_slice(&frame.bgra[y1 * row_bytes..]);
            }
            Some(CapturedFrame {
                bounds: PhysicalRect::new(0, 0, w as u32, new_h as u32),
                bgra,
            })
        }
    }
}

/// 将图像裁剪为指定的内部像素矩形区域。
pub fn crop_frame(frame: &CapturedFrame, rect: PhysicalRect) -> Option<CapturedFrame> {
    let w = frame.width() as i32;
    let h = frame.height() as i32;
    let x0 = rect.x.clamp(0, w) as usize;
    let y0 = rect.y.clamp(0, h) as usize;
    let x1 = rect.right().clamp(0, w) as usize;
    let y1 = rect.bottom().clamp(0, h) as usize;
    let new_w = x1.saturating_sub(x0);
    let new_h = y1.saturating_sub(y0);
    if new_w < 8 || new_h < 8 {
        return None;
    }
    let src_stride = frame.width() as usize * 4;
    let copy_bytes = new_w * 4;
    let mut bgra = Vec::with_capacity(new_w * new_h * 4);
    for y in y0..y1 {
        let off = y * src_stride + x0 * 4;
        bgra.extend_from_slice(&frame.bgra[off..off + copy_bytes]);
    }
    Some(CapturedFrame {
        bounds: PhysicalRect::new(0, 0, new_w as u32, new_h as u32),
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::{MosaicEffect, StrokeMode};

    fn make_test_frame(w: u32, h: u32) -> CapturedFrame {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                bgra[i] = (x & 0xFF) as u8;
                bgra[i + 1] = (y & 0xFF) as u8;
                bgra[i + 2] = ((x + y) & 0xFF) as u8;
                bgra[i + 3] = 255;
            }
        }
        CapturedFrame {
            bounds: PhysicalRect::new(100, 50, w, h),
            bgra,
        }
    }

    fn begin_mosaic_draft(doc: &mut ImageEditorDoc, start: PhysicalPoint, end: PhysicalPoint) {
        doc.select_tool(Some(EditorTool::Annotate(ToolKind::Mosaic)));
        doc.canvas.mosaic_mode = StrokeMode::Rect;
        doc.canvas.mosaic_effect = MosaicEffect::Pixelate;
        doc.canvas.begin_draw(start);
        doc.canvas.update_draw(start, end);
    }

    #[test]
    fn excise_vertical_and_horizontal_strip_preserves_remaining_pixels() {
        let frame = make_test_frame(60, 40);

        // 纵向裁切中间列 20..35，保留 0..20 与 35..60（总宽 45）
        let v = excise_strip(
            &frame,
            StripSelection {
                orientation: StripOrientation::Vertical,
                start: 20,
                end: 35,
            },
        )
        .expect("vertical strip cut");
        assert_eq!((v.width(), v.height()), (45, 40));
        // 新坐标 x=19 仍为原 x=19，x=20 紧接原 x=35
        let p_left = ((5 * 45 + 19) * 4) as usize;
        let p_right = ((5 * 45 + 20) * 4) as usize;
        assert_eq!(v.bgra[p_left], 19);
        assert_eq!(v.bgra[p_right], 35);

        // 横向裁切中间行 10..22，保留 0..10 与 22..40（总高 28）
        let h = excise_strip(
            &frame,
            StripSelection {
                orientation: StripOrientation::Horizontal,
                start: 22,
                end: 10,
            },
        )
        .expect("horizontal strip cut");
        assert_eq!((h.width(), h.height()), (60, 28));
        let p_top = ((9 * 60 + 7) * 4) as usize;
        let p_bot = ((10 * 60 + 7) * 4) as usize;
        assert_eq!(h.bgra[p_top + 1], 9);
        assert_eq!(h.bgra[p_bot + 1], 22);
    }

    #[test]
    fn crop_frame_extracts_exact_subregion() {
        let frame = make_test_frame(80, 60);
        let cropped = crop_frame(&frame, PhysicalRect::new(10, 12, 30, 20)).expect("crop");
        assert_eq!((cropped.width(), cropped.height()), (30, 20));
        assert_eq!(cropped.bgra[0], 10);
        assert_eq!(cropped.bgra[1], 12);
        let last = ((19 * 30 + 29) * 4) as usize;
        assert_eq!(cropped.bgra[last], 39);
        assert_eq!(cropped.bgra[last + 1], 31);
    }

    #[test]
    fn zoom_around_point_keeps_anchor_image_pixel_fixed() {
        let canvas = PhysicalRect::new(14, 42, 900, 600);
        let mut vp = ViewportTransform::default();
        vp.fit_to_canvas(1581, 1805, canvas, 1.0);
        let anchor = PhysicalPoint::new(320, 240);
        let before = vp.client_to_image_f32(anchor, canvas, 1581, 1805);
        assert!(vp.zoom_around_point(1.25, anchor, canvas, 1581, 1805));
        let after = vp.client_to_image_f32(anchor, canvas, 1581, 1805);
        assert!((before.0 - after.0).abs() < 0.01);
        assert!((before.1 - after.1).abs() < 0.01);
    }

    #[test]
    fn undo_redo_spans_both_annotations_and_strip_cut() {
        let mut doc = ImageEditorDoc::new(make_test_frame(100, 80));
        doc.select_tool(Some(EditorTool::Annotate(ToolKind::Step)));
        doc.canvas.begin_draw(PhysicalPoint::new(30, 30));
        assert_eq!(doc.canvas.items.len(), 1);

        doc.select_tool(Some(EditorTool::StripCut));
        doc.strip = Some(StripSelection {
            orientation: StripOrientation::Vertical,
            start: 40,
            end: 60,
        });
        assert!(doc.apply_pending_cut());
        assert_eq!(doc.width(), 80);
        assert!(doc.canvas.items.is_empty());

        // 再画一笔标注后依次撤销：先撤新标注 -> 再撤裁切恢复宽 100 与原标注
        doc.select_tool(Some(EditorTool::Annotate(ToolKind::Step)));
        doc.canvas.begin_draw(PhysicalPoint::new(10, 10));
        assert!(doc.undo());
        assert_eq!(doc.width(), 80);
        assert!(doc.undo());
        assert_eq!(doc.width(), 100);
        assert_eq!(doc.canvas.items.len(), 1);

        // 重做恢复裁切结果
        assert!(doc.redo());
        assert_eq!(doc.width(), 80);
    }

    #[test]
    fn opens_with_no_tool_selected_and_toggles_strip_cut_via_toolbar() {
        let mut doc = ImageEditorDoc::new(make_test_frame(200, 400));
        // 打开后默认不选中任何工具，直接鼠标拖拽平移 + 滚轮缩放
        assert_eq!(doc.active_tool, None);

        // 点击工具栏图标进入裁剪模式，再次点击取消选中回到拖动模式
        doc.toggle_tool(EditorTool::StripCut);
        assert_eq!(doc.active_tool, Some(EditorTool::StripCut));
        doc.toggle_tool(EditorTool::StripCut);
        assert_eq!(doc.active_tool, None);

        // 切换为裁剪行后单击即可落选横向条带
        doc.set_strip_axis(StripAxisMode::Row);
        assert_eq!(doc.active_tool, Some(EditorTool::StripCut));
        doc.select_default_strip_at(PhysicalPoint::new(100, 180));
        let row_sel = doc.strip.expect("row strip");
        assert_eq!(row_sel.orientation, StripOrientation::Horizontal);
        assert!(row_sel.is_valid(doc.width(), doc.height()));

        // 切换为裁剪列时就地翻转为纵向整高条带
        doc.set_strip_axis(StripAxisMode::Column);
        let col_sel = doc.strip.expect("column strip");
        assert_eq!(col_sel.orientation, StripOrientation::Vertical);
        assert!(col_sel.is_valid(doc.width(), doc.height()));
    }

    #[test]
    fn zoom_outside_image_keeps_center_without_drifting() {
        let canvas = PhysicalRect::new(14, 42, 900, 600);
        let mut vp = ViewportTransform::default();
        vp.fit_to_canvas(200, 600, canvas, 1.0);
        // 指针位于左侧空白点阵区，不应引起图像左右跑偏
        assert!(vp.zoom_around_point(1.5, PhysicalPoint::new(40, 200), canvas, 200, 600));
        assert!((vp.pan_x).abs() < 1e-3);
        assert!((vp.pan_y).abs() < 1e-3);
    }

    #[test]
    fn export_frame_finishes_first_mosaic_draft() {
        let mut doc = ImageEditorDoc::new(make_test_frame(100, 80));
        begin_mosaic_draft(
            &mut doc,
            PhysicalPoint::new(10, 10),
            PhysicalPoint::new(50, 50),
        );
        let original = doc.frame.clone();
        let mut reference = ImageEditorDoc::new(original.clone());
        begin_mosaic_draft(
            &mut reference,
            PhysicalPoint::new(10, 10),
            PhysicalPoint::new(50, 50),
        );
        reference.canvas.finish_draw();
        let expected = reference.export_frame();

        let actual = doc.export_frame();
        assert!(doc.canvas.draft.is_none());
        assert_eq!(doc.canvas.items.len(), 1);
        assert_eq!(actual.bgra, expected.bgra);
        assert_ne!(actual.bgra, original.bgra);
    }

    #[test]
    fn new_with_session_restores_annotations_and_export_matches_manual_composite() {
        use crate::canvas::{ArrowStyle, LineStyle, ShapeKind};
        use pureshot_core::Rgba;

        let mut raw = make_test_frame(120, 80);
        raw.bounds = PhysicalRect::new(0, 0, 120, 80);
        let color = Rgba::new(0xD9, 0x4B, 0x38, 0xFF);
        let annotations = vec![
            Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: PhysicalRect::new(20, 15, 50, 35),
                color,
                thickness: 4.0,
                line_style: LineStyle::Solid,
                filled: true,
                corner_radius: 0.0,
            },
            Annotation::Arrow {
                start: PhysicalPoint::new(10, 10),
                end: PhysicalPoint::new(95, 65),
                control: None,
                color,
                thickness: 3.0,
                style: ArrowStyle::FilledSingle,
            },
        ];

        let mut doc = ImageEditorDoc::new_with_session(raw.clone(), annotations.clone(), 7);
        assert_eq!(doc.canvas.items, annotations);
        assert_eq!(doc.canvas.next_step, 7);
        assert_eq!(doc.frame.bounds, PhysicalRect::new(0, 0, 120, 80));
        assert_eq!(doc.orig_origin, PhysicalPoint::new(0, 0));

        let exported = doc.export_frame();
        let mut expected = raw.clone();
        let mut reference = AnnotationCanvas::default();
        reference.items = annotations;
        reference.next_step = 7;
        reference.composite_onto_frame(&mut expected);
        assert_ne!(
            expected.bgra, raw.bgra,
            "restored annotations must visibly change exported pixels"
        );
        assert_eq!(exported.bgra, expected.bgra);
        assert_eq!(exported.bounds, expected.bounds);
    }

    #[test]
    fn export_frame_finishes_draft_when_items_already_exist() {
        let mut doc = ImageEditorDoc::new(make_test_frame(100, 80));
        doc.select_tool(Some(EditorTool::Annotate(ToolKind::Step)));
        doc.canvas.begin_draw(PhysicalPoint::new(5, 5));
        begin_mosaic_draft(
            &mut doc,
            PhysicalPoint::new(10, 10),
            PhysicalPoint::new(50, 50),
        );
        let mut reference = ImageEditorDoc::new(make_test_frame(100, 80));
        reference.select_tool(Some(EditorTool::Annotate(ToolKind::Step)));
        reference.canvas.begin_draw(PhysicalPoint::new(5, 5));
        begin_mosaic_draft(
            &mut reference,
            PhysicalPoint::new(10, 10),
            PhysicalPoint::new(50, 50),
        );
        reference.canvas.finish_draw();
        let expected = reference.export_frame();

        let actual = doc.export_frame();
        assert!(doc.canvas.draft.is_none());
        assert_eq!(doc.canvas.items.len(), 2);
        assert_eq!(actual.bgra, expected.bgra);
    }

    fn step_center(doc: &ImageEditorDoc, idx: usize) -> PhysicalPoint {
        match &doc.canvas.items[idx] {
            Annotation::Step { center, .. } => *center,
            other => panic!("expected step annotation, got {other:?}"),
        }
    }

    fn pixel_bgra(frame: &CapturedFrame, x: u32, y: u32) -> [u8; 4] {
        let off = ((y * frame.width() + x) * 4) as usize;
        [
            frame.bgra[off],
            frame.bgra[off + 1],
            frame.bgra[off + 2],
            frame.bgra[off + 3],
        ]
    }

    fn draw_step(doc: &mut ImageEditorDoc, at: PhysicalPoint) {
        doc.select_tool(Some(EditorTool::Annotate(ToolKind::Step)));
        doc.canvas.begin_draw(at);
    }

    #[test]
    fn rotate_cw_transforms_pixels_and_annotations_and_undo_redo_atomically() {
        let mut doc = ImageEditorDoc::new(make_test_frame(100, 80));
        let original_frame = doc.frame.clone();
        draw_step(&mut doc, PhysicalPoint::new(30, 30));
        let original_items = doc.canvas.items.clone();

        assert!(doc.rotate_cw());
        assert_eq!((doc.width(), doc.height()), (80, 100));
        assert_eq!(doc.frame.bounds, PhysicalRect::new(0, 0, 80, 100));
        // 源图 100x80：顺时针 (x, y) -> (80 - y, x)，(30, 30) -> (50, 30)
        assert_eq!(step_center(&doc, 0), PhysicalPoint::new(50, 30));
        // 像素与纯函数一致：旧 (0, 0) 位于新 (79, 0)
        let rotated = pureshot_core::rotate90_cw(&original_frame).unwrap();
        assert_eq!(doc.frame.bgra, rotated.bgra);
        assert_eq!(
            pixel_bgra(&doc.frame, 79, 0),
            pixel_bgra(&original_frame, 0, 0)
        );

        assert!(doc.undo());
        assert_eq!((doc.width(), doc.height()), (100, 80));
        assert_eq!(doc.frame.bgra, original_frame.bgra);
        assert_eq!(doc.canvas.items, original_items);
        assert_eq!(step_center(&doc, 0), PhysicalPoint::new(30, 30));

        assert!(doc.redo());
        assert_eq!((doc.width(), doc.height()), (80, 100));
        assert_eq!(doc.frame.bgra, rotated.bgra);
        assert_eq!(step_center(&doc, 0), PhysicalPoint::new(50, 30));
    }

    #[test]
    fn rotate_undo_prefers_whole_image_over_canvas_fallback_pop() {
        let mut doc = ImageEditorDoc::new(make_test_frame(100, 80));
        let original_frame = doc.frame.clone();
        draw_step(&mut doc, PhysicalPoint::new(30, 30));
        let original_items = doc.canvas.items.clone();

        // 旋转前已有画布内部撤销历史（绘制 Step 时压入）；旋转后该历史必须失效，
        // 第一次撤销应整体回到旋转前，而不是只弹出画布最后一项。
        assert!(doc.rotate_cw());
        assert!(doc.undo());
        assert_eq!((doc.width(), doc.height()), (100, 80));
        assert_eq!(doc.frame.bgra, original_frame.bgra);
        assert_eq!(doc.canvas.items, original_items);

        // 变换后再画一笔：撤销先撤新标注，再撤销旋转整体，最后才退回画布旧行为。
        assert!(doc.redo());
        draw_step(&mut doc, PhysicalPoint::new(10, 10));
        assert_eq!(doc.canvas.items.len(), 2);
        assert!(doc.undo());
        assert_eq!((doc.width(), doc.height()), (80, 100));
        assert_eq!(doc.canvas.items.len(), 1);
        assert_eq!(step_center(&doc, 0), PhysicalPoint::new(50, 30));
        assert!(doc.undo());
        assert_eq!((doc.width(), doc.height()), (100, 80));
        assert_eq!(doc.frame.bgra, original_frame.bgra);
        assert_eq!(doc.canvas.items, original_items);
        assert!(doc.redo());
        assert_eq!((doc.width(), doc.height()), (80, 100));
        assert_eq!(doc.canvas.items.len(), 1);
    }

    #[test]
    fn consecutive_rotations_undo_and_redo_one_by_one() {
        let mut doc = ImageEditorDoc::new(make_test_frame(100, 80));
        assert!(doc.rotate_cw());
        assert!(doc.rotate_cw());
        assert_eq!((doc.width(), doc.height()), (100, 80));

        assert!(doc.undo());
        assert_eq!((doc.width(), doc.height()), (80, 100));
        assert!(doc.undo());
        assert_eq!((doc.width(), doc.height()), (100, 80));
        // 已回退到最初状态，没有图像历史也没有标注，不能再撤销。
        assert!(!doc.undo());

        assert!(doc.redo());
        assert_eq!((doc.width(), doc.height()), (80, 100));
        assert!(doc.redo());
        assert_eq!((doc.width(), doc.height()), (100, 80));
    }

    #[test]
    fn rotate_ccw_and_flips_transform_and_round_trip() {
        use crate::canvas::ArrowStyle;
        use pureshot_core::{flip_horizontal, flip_vertical};

        let mut raw = make_test_frame(60, 40);
        raw.bounds = PhysicalRect::new(0, 0, 60, 40);
        let arrow = Annotation::Arrow {
            start: PhysicalPoint::new(10, 5),
            end: PhysicalPoint::new(50, 35),
            control: Some(PhysicalPoint::new(30, 10)),
            color: Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
            thickness: 3.0,
            style: ArrowStyle::OpenSingle,
        };
        let mut doc = ImageEditorDoc::new_with_session(raw.clone(), vec![arrow.clone()], 4);
        let expected_source = doc.frame.clone();

        // 逆时针：(x, y) -> (y, 60 - x)
        assert!(doc.rotate_ccw());
        assert_eq!((doc.width(), doc.height()), (40, 60));
        match &doc.canvas.items[0] {
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                assert_eq!(*start, PhysicalPoint::new(5, 50));
                assert_eq!(*end, PhysicalPoint::new(35, 10));
                assert_eq!(*control, Some(PhysicalPoint::new(10, 30)));
            }
            other => panic!("arrow expected, got {other:?}"),
        }
        assert_eq!(
            doc.frame.bgra,
            pureshot_core::rotate90_ccw(&expected_source).unwrap().bgra
        );
        assert_eq!(doc.canvas.next_step, 4);

        assert!(doc.undo());
        assert_eq!((doc.width(), doc.height()), (60, 40));
        assert_eq!(doc.canvas.items, vec![arrow.clone()]);

        // 水平翻转：x -> 60 - x
        let before_flip_h = doc.frame.clone();
        assert!(doc.flip_horizontal());
        assert_eq!(
            doc.frame.bgra,
            flip_horizontal(&before_flip_h).unwrap().bgra
        );
        match &doc.canvas.items[0] {
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                assert_eq!(*start, PhysicalPoint::new(50, 5));
                assert_eq!(*end, PhysicalPoint::new(10, 35));
                assert_eq!(*control, Some(PhysicalPoint::new(30, 10)));
            }
            other => panic!("arrow expected, got {other:?}"),
        }
        // 再翻转一次恢复原标注
        assert!(doc.flip_horizontal());
        assert_eq!(doc.canvas.items, vec![arrow.clone()]);

        // 垂直翻转：y -> 40 - y
        let before_flip_v = doc.frame.clone();
        assert!(doc.flip_vertical());
        assert_eq!(doc.frame.bgra, flip_vertical(&before_flip_v).unwrap().bgra);
        match &doc.canvas.items[0] {
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                assert_eq!(*start, PhysicalPoint::new(10, 35));
                assert_eq!(*end, PhysicalPoint::new(50, 5));
                assert_eq!(*control, Some(PhysicalPoint::new(30, 30)));
            }
            other => panic!("arrow expected, got {other:?}"),
        }
        assert!(doc.flip_vertical());
        assert_eq!(doc.canvas.items, vec![arrow]);
    }

    #[test]
    fn extend_rows_and_columns_add_white_strips_and_keep_annotations() {
        use crate::canvas::ArrowStyle;

        let mut doc = ImageEditorDoc::new(make_test_frame(20, 10));
        let original_frame = doc.frame.clone();
        let arrow = Annotation::Arrow {
            start: PhysicalPoint::new(2, 3),
            end: PhysicalPoint::new(15, 7),
            control: None,
            color: Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
            thickness: 2.0,
            style: ArrowStyle::OpenSingle,
        };
        doc.canvas.items = vec![arrow.clone()];
        doc.canvas.next_step = 5;

        assert!(doc.extend_rows());
        assert_eq!((doc.width(), doc.height()), (20, 10 + EXTEND_STRIP_PX));
        assert_eq!(
            doc.frame.bounds,
            PhysicalRect::new(0, 0, 20, 10 + EXTEND_STRIP_PX)
        );
        assert_eq!(doc.canvas.items, vec![arrow.clone()]);
        // 原像素保留在顶部，底部 32 行全部填充白色
        for y in 0..10u32 {
            for x in 0..20u32 {
                assert_eq!(
                    pixel_bgra(&doc.frame, x, y),
                    pixel_bgra(&original_frame, x, y)
                );
            }
        }
        for y in 10..(10 + EXTEND_STRIP_PX) {
            for x in 0..20u32 {
                assert_eq!(pixel_bgra(&doc.frame, x, y), [255, 255, 255, 255]);
            }
        }

        assert!(doc.extend_columns());
        let w_after_rows = 20u32;
        let h_after_rows = 10 + EXTEND_STRIP_PX;
        let w_after_cols = w_after_rows + EXTEND_STRIP_PX;
        assert_eq!((doc.width(), doc.height()), (w_after_cols, h_after_rows));
        for y in 0..h_after_rows {
            for x in w_after_rows..w_after_cols {
                assert_eq!(pixel_bgra(&doc.frame, x, y), [255, 255, 255, 255]);
            }
            if y < 10 {
                // 原图区域（未扩展行/列）逐像素保持原值
                for x in 0..20u32 {
                    assert_eq!(
                        pixel_bgra(&doc.frame, x, y),
                        pixel_bgra(&original_frame, x, y)
                    );
                }
            } else {
                // 先扩展的行与新扩展列都是白色
                for x in 0..w_after_rows {
                    assert_eq!(pixel_bgra(&doc.frame, x, y), [255, 255, 255, 255]);
                }
            }
        }
        assert_eq!(doc.canvas.items, vec![arrow.clone()]);
        assert_eq!(doc.canvas.next_step, 5);

        // 导出帧恢复原始全局原点，尺寸包含扩展条带
        let exported = doc.export_frame();
        assert_eq!(
            exported.bounds,
            PhysicalRect::new(100, 50, w_after_cols, h_after_rows)
        );

        // 撤销/重做按整体扩展步进
        assert!(doc.undo());
        assert_eq!((doc.width(), doc.height()), (w_after_rows, h_after_rows));
        assert!(doc.undo());
        assert_eq!((doc.width(), doc.height()), (20, 10));
        assert_eq!(doc.frame.bgra, original_frame.bgra);
        assert!(doc.redo());
        assert_eq!((doc.width(), doc.height()), (w_after_rows, h_after_rows));
    }

    #[test]
    fn transform_failure_leaves_state_untouched() {
        let broken = CapturedFrame {
            bounds: PhysicalRect::new(0, 0, 100, 80),
            bgra: vec![0u8; 16],
        };
        let mut doc = ImageEditorDoc::new(broken);
        assert!(!doc.rotate_cw());
        assert!(!doc.rotate_ccw());
        assert!(!doc.flip_horizontal());
        assert!(!doc.flip_vertical());
        assert!(!doc.extend_rows());
        assert!(!doc.extend_columns());
        assert_eq!((doc.width(), doc.height()), (100, 80));
        assert!(!doc.can_undo());
        assert!(!doc.can_redo());
        assert!(doc.canvas.items.is_empty());
        // 失败变换不会推进帧版本，也不会压入图像撤销栈
        assert_eq!(doc.frame_epoch, 1);
    }
}
