//! 全屏覆盖窗：显示截图、拖拽选区、标注工具栏、复制/保存/取消。

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::{
    NSAlert, NSBackingStoreType, NSBezierPath, NSColor, NSCompositingOperation, NSEvent,
    NSEventModifierFlags, NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSImage,
    NSLineCapStyle, NSLineJoinStyle, NSModalResponseOK, NSPasteboard, NSPasteboardTypePNG,
    NSRectFill, NSSavePanel, NSScreen, NSScreenSaverWindowLevel, NSStringDrawing, NSTextField,
    NSView, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    MainThreadMarker, NSAttributedStringKey, NSDictionary, NSPoint, NSRect, NSSize, NSString,
};
use pureshot_ui::canvas::{ArrowStyle, LineStyle, ShapeKind, ToolKind, COLOR_PALETTE};

use crate::annotation::AnnotationEditor;
use crate::app_config::{expand_filename_template, AppConfig};
use crate::display;
use crate::png;
use crate::render::surface::Bitmap;
use crate::render::text::TextEngine;
use crate::selection::Rect;
use crate::snap::{self, SnapTarget};

/// 拖拽选区时选区边到窗口边的吸附阈值（视图点）。
const SNAP_THRESHOLD: f64 = 8.0;

/// 用户确认（复制或保存成功）后回传的选区裁剪图与像素尺寸。
pub type CapturedSelection = (CFRetained<CGImage>, NSSize);

/// 覆盖层与壳层共享的结果槽位；用户取消或写入失败时保持 `None`。
pub type CaptureSlot = Rc<RefCell<Option<CapturedSelection>>>;

// 无边框 `NSWindow` 默认不能成为 key window（收不到键盘事件），这里覆盖为可以；
// 否则 Enter / S / Esc 在覆盖层上无效。
define_class!(
    // SAFETY: NSWindow 没有额外的子类化要求，本类不实现 Drop。
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    pub struct OverlayWindow;

    impl OverlayWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }
    }
);

impl OverlayWindow {
    pub fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe {
            msg_send![
                super(this),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        }
    }
}

pub struct OverlayIvars {
    image: CFRetained<CGImage>,
    /// 截图像素尺寸。
    pixel_size: NSSize,
    /// 像素 / 点。
    scale_x: f64,
    scale_y: f64,
    selection: Cell<Option<Rect>>,
    drag_start: Cell<Option<(f64, f64)>>,
    /// 当前显示器上可吸附的窗口（视图点坐标，层级顺序：前面的窗口在前）。
    snap_targets: Vec<SnapTarget>,
    /// 鼠标悬停命中的吸附目标下标；未命中为 `None`。
    hover_target: Cell<Option<usize>>,
    /// 标注编辑器；`scale` 与视图点 → 截图像素换算保持一致。
    editor: RefCell<AnnotationEditor>,
    /// Core Text 引擎懒创建，只有真正渲染标注时才建立字体缓存。
    text_engine: RefCell<Option<TextEngine>>,
    /// 是否正在把鼠标拖拽交给编辑器（编辑器未暴露拖拽状态）。
    annotating: Cell<bool>,
    /// 本次标注交互是否发生过拖拽；文字/序号只响应未拖拽的单击。
    annotation_dragged: Cell<bool>,
    /// 标注交互的按下点（视图点坐标），用于给「点击」留出轻微抖动阈值。
    annotation_start: Cell<Option<(f64, f64)>>,
    /// 最近指针位置（视图点坐标）；Delete 删除指针下最上层图元时使用。
    pointer: Cell<Option<(f64, f64)>>,
    /// 工具栏当前形状镜像：编辑器未暴露 `shape_kind` 读取接口，用于高亮矩形/椭圆按钮。
    shape_kind: Cell<ShapeKind>,
    /// 确认后的选区裁剪结果槽位；由壳层轮询取走，取消时保持为空。
    result: CaptureSlot,
}

define_class!(
    // SAFETY: NSView 没有额外的子类化要求，本类不实现 Drop。
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = OverlayIvars]
    pub struct OverlayView;

    impl OverlayView {
        // 左上原点，与截图和选区像素坐标一致。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // 首次点击也视为拖拽起点，避免覆盖窗刚出现时第一下只用于激活窗口。
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: &NSEvent) -> bool {
            true
        }

        // 视图加入窗口后才能拿到所在窗口；开启鼠标移动事件，否则收不到 mouseMoved:。
        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            if let Some(window) = self.window() {
                window.setAcceptsMouseMovedEvents(true);
            }
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let ivars = self.ivars();
            let image = NSImage::initWithCGImage_size(
                NSImage::alloc(),
                &ivars.image,
                ivars.pixel_size,
            );
            // 视图是 flipped 的：不用 respectFlipped 变体时图片会上下颠倒。
            // SAFETY: 目标/来源矩形与合成参数均有效；hints 传 `None` 使用默认行为。
            unsafe {
                image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                    bounds,
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                    NSCompositingOperation::SourceOver,
                    1.0,
                    true,
                    None,
                );
            }

            // 整屏压暗，再把选区内画面以原亮度重绘。
            NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 0.0, 0.38).setFill();
            NSRectFill(bounds);
            // 吸附高亮压在压暗层之上、已有选区之下，避免遮挡选区内容与标注。
            self.draw_snap_highlight();
            if let Some(selection) = ivars.selection.get() {
                let selection_rect = ns_rect(selection);
                if let Some(cropped) = self.cropped(selection) {
                    let cropped_image = NSImage::initWithCGImage_size(
                        NSImage::alloc(),
                        &cropped,
                        NSSize::new(cropped_pixel_width(&cropped), cropped_pixel_height(&cropped)),
                    );
                    // 同整屏图：flipped 视图必须显式 respectFlipped，避免选区预览上下颠倒。
                    // SAFETY: 同上一处绘制；hints 传 `None` 使用默认行为。
                    unsafe {
                        cropped_image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                            selection_rect,
                            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                            NSCompositingOperation::SourceOver,
                            1.0,
                            true,
                            None,
                        );
                    }
                }
                draw_border(selection_rect);
                // 标注按整屏像素坐标渲染，再裁剪回选区绘制，压在选区裁剪图之上。
                self.draw_annotations(selection);
                // 工具栏最后绘制，保证始终压在选区与标注之上。
                self.draw_toolbar(selection);
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let point = self.view_point(event);
            let ivars = self.ivars();
            ivars.pointer.set(Some((point.x, point.y)));
            if let Some(selection) = ivars.selection.get() {
                // 工具栏优先于选区/标注：命中按钮执行动作，命中空白也吞掉本次点击。
                if !selection.is_empty() && self.handle_toolbar_click(selection, point) {
                    ivars.annotating.set(false);
                    ivars.drag_start.set(None);
                    return;
                }
                // 已有选区且点在选区内：本次拖拽交给标注编辑器，选区保持不变。
                if rect_contains(selection, point.x, point.y) {
                    ivars.annotating.set(true);
                    ivars.annotation_dragged.set(false);
                    ivars.annotation_start.set(Some((point.x, point.y)));
                    ivars.hover_target.set(None);
                    ivars.editor.borrow_mut().begin_drag(point.x, point.y);
                    self.setNeedsDisplay(true);
                    return;
                }
            }
            ivars.annotating.set(false);
            ivars.drag_start.set(Some((point.x, point.y)));
            ivars.selection.set(None);
            // 拖拽/单击期间不保留上一次悬停高亮，避免和选区一起闪动。
            ivars.hover_target.set(None);
            self.setNeedsDisplay(true);
        }

        // 无拖拽的鼠标移动：更新窗口吸附高亮。
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let point = self.view_point(event);
            self.ivars().pointer.set(Some((point.x, point.y)));
            self.update_hover(point);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let point = self.view_point(event);
            let ivars = self.ivars();
            ivars.pointer.set(Some((point.x, point.y)));
            if ivars.annotating.get() {
                // 超过 3pt 才算拖拽，触控板轻微抖动仍按点击处理。
                if let Some((sx, sy)) = ivars.annotation_start.get() {
                    if (point.x - sx).hypot(point.y - sy) > 3.0 {
                        ivars.annotation_dragged.set(true);
                    }
                }
                let shift = event.modifierFlags().contains(NSEventModifierFlags::Shift);
                ivars
                    .editor
                    .borrow_mut()
                    .drag_to_with_modifier(point.x, point.y, shift);
                self.setNeedsDisplay(true);
                return;
            }
            let Some(start) = ivars.drag_start.get() else {
                return;
            };
            let bounds = self.bounds();
            let rect = Rect::from_drag(
                start,
                (point.x, point.y),
                Rect::new(0.0, 0.0, bounds.size.width, bounds.size.height),
            );
            // 拖拽过程中实时吸附到附近窗口边；未命中的边保持拖拽位置。
            let snapped = snap::snap_edges(
                (rect.x, rect.y, rect.width, rect.height),
                &ivars.snap_targets,
                SNAP_THRESHOLD,
            );
            ivars.selection.set(Some(Rect::new(
                snapped.0, snapped.1, snapped.2, snapped.3,
            )));
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let ivars = self.ivars();
            if ivars.annotating.get() {
                ivars.annotating.set(false);
                ivars.annotation_start.set(None);
                let was_click = !ivars.annotation_dragged.replace(false);
                // 文字/序号/橡皮擦是点击工具：只有未发生拖拽的单击才提交图元或删除。
                if was_click {
                    let tool = ivars.editor.borrow().tool();
                    match tool {
                        ToolKind::Text => {
                            let point = self.view_point(event);
                            if let Some(text) = self.prompt_text() {
                                if ivars.editor.borrow_mut().add_text(point.x, point.y, text) {
                                    self.setNeedsDisplay(true);
                                }
                            }
                            return;
                        }
                        ToolKind::Step => {
                            let point = self.view_point(event);
                            if ivars.editor.borrow_mut().add_step(point.x, point.y) > 0 {
                                self.setNeedsDisplay(true);
                            }
                            return;
                        }
                        ToolKind::Eraser => {
                            let point = self.view_point(event);
                            if ivars.editor.borrow_mut().erase_at(point.x, point.y) {
                                self.setNeedsDisplay(true);
                            }
                            return;
                        }
                        _ => {}
                    }
                }
                ivars.editor.borrow_mut().end_drag();
                self.setNeedsDisplay(true);
                return;
            }
            ivars.drag_start.set(None);
            let empty = ivars
                .selection
                .get()
                .map(|rect| rect.is_empty())
                .unwrap_or(true);
            if empty {
                // 未拖拽的单击命中窗口时直接选中该窗口矩形，不进入标注拖拽。
                let point = self.view_point(event);
                let hit = snap::hit_test(&ivars.snap_targets, point.x, point.y);
                if let Some(index) = hit {
                    let rect = ivars.snap_targets[index].rect;
                    ivars
                        .selection
                        .set(Some(Rect::new(rect.0, rect.1, rect.2, rect.3)));
                    ivars.hover_target.set(Some(index));
                    self.setNeedsDisplay(true);
                    return;
                }
                self.close();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let modifiers = event.modifierFlags();
            // Cmd+Z 撤销、Cmd+Shift+Z 重做；键盘虚拟码 6 对应 Z。
            if modifiers.contains(NSEventModifierFlags::Command) && event.keyCode() == 6 {
                let changed = if modifiers.contains(NSEventModifierFlags::Shift) {
                    self.ivars().editor.borrow_mut().redo()
                } else {
                    self.ivars().editor.borrow_mut().undo()
                };
                if changed {
                    self.setNeedsDisplay(true);
                }
                return;
            }
            // 数字键 1..8 与工具栏前 8 个按钮等价，依次为矩形、椭圆、箭头、直线、
            // 高亮、马赛克、文字、序号；保留键盘入口便于连续标注。
            // 带 Command/Control/Option 的组合键不拦截，避免抢占系统与撤销快捷键。
            let command_like = NSEventModifierFlags::Command
                | NSEventModifierFlags::Control
                | NSEventModifierFlags::Option;
            if !modifiers.intersects(command_like) && matches!(event.keyCode(), 51 | 117) {
                // macOS 无独立选中态：Delete / Forward Delete 删除指针下最上层图元，
                // 复用编辑器的快照撤销（Cmd+Z 可恢复）；文本输入弹窗是同步 NSAlert，不回调 keyDown。
                let ivars = self.ivars();
                if let Some((x, y)) = ivars.pointer.get() {
                    if ivars.editor.borrow_mut().erase_at(x, y) {
                        self.setNeedsDisplay(true);
                    }
                }
                return;
            }
            if !modifiers.intersects(command_like) && self.handle_tool_shortcut(event.keyCode()) {
                return;
            }
            match event.keyCode() {
                53 => self.close(),          // Esc
                36 | 76 => self.copy_and_close(), // Return / Enter
                1 => self.save(),            // S
                _ => {}
            }
        }
    }
);

impl OverlayView {
    pub fn new(
        mtm: MainThreadMarker,
        point_size: NSSize,
        image: CFRetained<CGImage>,
        pixel_width: f64,
        pixel_height: f64,
        result: CaptureSlot,
    ) -> Retained<Self> {
        let scale_x = pixel_width / point_size.width.max(1.0);
        let scale_y = pixel_height / point_size.height.max(1.0);
        // 覆盖层铺满单台显示器；构造时按显示器尺寸换算可吸附窗口，显示器不可得时为空。
        let snap_targets = display_for_overlay(mtm, point_size)
            .map(|display| snap::window_targets(&display))
            .unwrap_or_default();
        let this = Self::alloc(mtm).set_ivars(OverlayIvars {
            image,
            pixel_size: NSSize::new(pixel_width, pixel_height),
            scale_x,
            scale_y,
            selection: Cell::new(None),
            drag_start: Cell::new(None),
            snap_targets,
            hover_target: Cell::new(None),
            editor: RefCell::new(AnnotationEditor::new(scale_x as f32)),
            text_engine: RefCell::new(None),
            annotating: Cell::new(false),
            annotation_dragged: Cell::new(false),
            annotation_start: Cell::new(None),
            pointer: Cell::new(None),
            shape_kind: Cell::new(ShapeKind::Rect),
            result,
        });
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), point_size);
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// 数字键切换工具；返回是否命中。
    ///
    /// 与工具栏前 9 个按钮等价；虚拟码取自 ANSI 数字行：
    /// 1=18、2=19、3=20、4=21、5=23、6=22、7=26、8=28、9=25。
    fn handle_tool_shortcut(&self, key_code: u16) -> bool {
        let (tool, shape) = match key_code {
            18 => (ToolKind::Shape, Some(ShapeKind::Rect)),
            19 => (ToolKind::Shape, Some(ShapeKind::Ellipse)),
            20 => (ToolKind::Arrow, None),
            21 => (ToolKind::Line, None),
            23 => (ToolKind::Highlight, None), // 高亮
            22 => (ToolKind::Mosaic, None),
            26 => (ToolKind::Text, None),
            28 => (ToolKind::Step, None),
            25 => (ToolKind::Eraser, None),
            _ => return false,
        };
        self.select_tool(tool, shape);
        true
    }

    /// 切换工具并同步工具栏高亮；矩形/椭圆共用 Shape 工具，需要额外记录形状种类。
    fn select_tool(&self, tool: ToolKind, shape: Option<ShapeKind>) {
        let ivars = self.ivars();
        let mut editor = ivars.editor.borrow_mut();
        editor.set_tool(tool);
        if let Some(shape) = shape {
            editor.set_shape_kind(shape);
            ivars.shape_kind.set(shape);
        }
        drop(editor);
        self.setNeedsDisplay(true);
    }

    /// 命中主工具栏或属性行时执行对应动作并返回 `true`。
    ///
    /// 点在工具栏/属性行空白处也返回 `true`，避免同一次点击落到选区/标注逻辑。
    fn handle_toolbar_click(&self, selection: Rect, point: NSPoint) -> bool {
        let bounds = self.bounds();
        let view_bounds = Rect::new(0.0, 0.0, bounds.size.width, bounds.size.height);
        let layout = toolbar_layout(selection, view_bounds);
        if rect_contains(layout.bar, point.x, point.y) {
            if let Some(button) = layout.button_at(point.x, point.y) {
                self.perform_toolbar_action(button);
            } else {
                self.setNeedsDisplay(true);
            }
            return true;
        }
        let tool = self.ivars().editor.borrow().tool();
        let shape = self.ivars().shape_kind.get();
        if let Some(property) = property_layout(tool, shape, selection, &layout, view_bounds) {
            if rect_contains(property.bar, point.x, point.y) {
                if let Some(item) = property.item_at(point.x, point.y) {
                    self.perform_property_action(item);
                } else {
                    self.setNeedsDisplay(true);
                }
                return true;
            }
        }
        false
    }

    /// 执行属性行动作；当前状态由编辑器 getter 驱动，不重复存镜像。
    fn perform_property_action(&self, item: PropertyItem) {
        {
            let mut editor = self.ivars().editor.borrow_mut();
            match item {
                PropertyItem::Color(index) => {
                    editor.set_color(COLOR_PALETTE[index % COLOR_PALETTE.len()]);
                }
                PropertyItem::Thickness(value) => editor.set_thickness(value),
                PropertyItem::LineStyle(style) => editor.set_line_style(style),
                PropertyItem::Arrow(style) => editor.set_arrow_style(style),
                PropertyItem::Filled => {
                    let filled = editor.filled();
                    editor.set_filled(!filled);
                }
                PropertyItem::Corner(value) => editor.set_corner_radius(value),
            }
        }
        self.setNeedsDisplay(true);
    }

    /// 执行工具栏按钮动作；序号、颜色与撤销状态全部交给标注编辑器维护。
    fn perform_toolbar_action(&self, button: ToolbarButton) {
        match button {
            ToolbarButton::Rect => self.select_tool(ToolKind::Shape, Some(ShapeKind::Rect)),
            ToolbarButton::Ellipse => self.select_tool(ToolKind::Shape, Some(ShapeKind::Ellipse)),
            ToolbarButton::Arrow => self.select_tool(ToolKind::Arrow, None),
            ToolbarButton::Line => self.select_tool(ToolKind::Line, None),
            ToolbarButton::Highlight => self.select_tool(ToolKind::Highlight, None),
            ToolbarButton::Mosaic => self.select_tool(ToolKind::Mosaic, None),
            ToolbarButton::Text => self.select_tool(ToolKind::Text, None),
            ToolbarButton::Step => self.select_tool(ToolKind::Step, None),
            ToolbarButton::Eraser => self.select_tool(ToolKind::Eraser, None),
            ToolbarButton::Undo => {
                self.ivars().editor.borrow_mut().undo();
            }
            ToolbarButton::Redo => {
                self.ivars().editor.borrow_mut().redo();
            }
            ToolbarButton::Color => {
                // 主工具栏颜色按钮按色板顺序循环；属性行可直接选中任意色块。
                let mut editor = self.ivars().editor.borrow_mut();
                let current = palette_index(&editor);
                let next = (current + 1) % COLOR_PALETTE.len();
                editor.set_color(COLOR_PALETTE[next]);
            }
            ToolbarButton::Close => self.close(),
        }
        self.setNeedsDisplay(true);
    }

    /// 鼠标悬停窗口的吸附提示：浅色半透明填充、强调描边和 owner/title 小标签。
    ///
    /// 由 `drawRect:` 在压暗层之后、选区之前调用，已有选区时不会盖住选区内容。
    fn draw_snap_highlight(&self) {
        let ivars = self.ivars();
        let Some(index) = ivars.hover_target.get() else {
            return;
        };
        let Some(target) = ivars.snap_targets.get(index) else {
            return;
        };
        let (x, y, width, height) = target.rect;
        if width < 1.0 || height < 1.0 {
            return;
        }
        let rect = Rect::new(x, y, width, height);
        let path = NSBezierPath::bezierPathWithRect(ns_rect(rect));
        srgb_color(0.45, 0.72, 1.0, 0.14).setFill();
        path.fill();
        stroke_path(&path, &srgb_color(0.45, 0.72, 1.0, 0.95), 2.0);

        // 窗口太小放不下标签时，只保留描边提示。
        if width < 72.0 || height < 24.0 {
            return;
        }
        let mut label = target.owner.clone();
        if !target.title.is_empty() {
            if !label.is_empty() {
                label.push_str(" — ");
            }
            label.push_str(&target.title);
        }
        // 截断超长标题，避免标签溢出和额外的排版开销。
        let label: String = label.chars().take(80).collect();
        if label.is_empty() {
            return;
        }
        let font = NSFont::systemFontOfSize(12.0);
        let attributes = text_attributes(&font, &srgb_color(1.0, 1.0, 1.0, 0.96));
        let string = NSString::from_str(&label);
        // SAFETY: 属性字典键值类型符合 NSStringDrawing 约定，字符串在调用期间有效。
        let text_size = unsafe { string.sizeWithAttributes(Some(&attributes)) };
        let padding = 5.0;
        let tag_width = (text_size.width + padding * 2.0).min(width - 8.0);
        let tag_height = (text_size.height + padding).min(height - 8.0);
        if tag_width <= 0.0 || tag_height <= 0.0 {
            return;
        }
        let tag = Rect::new(x + 4.0, y + 4.0, tag_width, tag_height);
        let tag_path =
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(ns_rect(tag), 4.0, 4.0);
        srgb_color(0.08, 0.10, 0.13, 0.86).setFill();
        tag_path.fill();
        let text_rect = Rect::new(
            tag.x + padding,
            tag.y + (tag.height - text_size.height) * 0.5,
            (tag.width - padding * 2.0).max(1.0),
            text_size.height,
        );
        // SAFETY: 同上；drawInRect 会把文字裁剪在标签矩形内。
        unsafe {
            string.drawInRect_withAttributes(ns_rect(text_rect), Some(&attributes));
        }
    }

    /// 在选区下方（空间不足则上方）绘制工具栏，坐标全部为视图点，Retina 由 AppKit 缩放。
    fn draw_toolbar(&self, selection: Rect) {
        if selection.is_empty() {
            return;
        }
        let bounds = self.bounds();
        let layout = toolbar_layout(
            selection,
            Rect::new(0.0, 0.0, bounds.size.width, bounds.size.height),
        );

        let bar_path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            ns_rect(layout.bar),
            TOOLBAR_RADIUS,
            TOOLBAR_RADIUS,
        );
        srgb_color(0.10, 0.11, 0.13, 0.96).setFill();
        bar_path.fill();
        bar_path.setLineWidth(1.0);
        srgb_color(1.0, 1.0, 1.0, 0.16).setStroke();
        bar_path.stroke();

        let editor = self.ivars().editor.borrow();
        let tool = editor.tool();
        let shape = self.ivars().shape_kind.get();
        let color_index = palette_index(&editor);
        for (button, rect) in TOOLBAR_BUTTONS.iter().zip(layout.buttons.iter()) {
            if toolbar_button_active(*button, tool, shape) {
                let active = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    ns_rect(*rect),
                    TOOLBAR_BUTTON_RADIUS,
                    TOOLBAR_BUTTON_RADIUS,
                );
                srgb_color(1.0, 1.0, 1.0, 0.26).setFill();
                active.fill();
            }
            draw_toolbar_icon(*button, *rect, color_index);
        }
        // 属性行跟随主工具栏绘制，覆盖同区域标注。
        self.draw_property_bar(&editor, tool, shape, selection, &layout);
    }

    /// 绘制主工具栏下方的属性行（颜色直选、线宽、线型、箭头、填充、圆角）。
    fn draw_property_bar(
        &self,
        editor: &AnnotationEditor,
        tool: ToolKind,
        shape: ShapeKind,
        selection: Rect,
        main: &ToolbarLayout,
    ) {
        let bounds = self.bounds();
        let Some(layout) = property_layout(
            tool,
            shape,
            selection,
            main,
            Rect::new(0.0, 0.0, bounds.size.width, bounds.size.height),
        ) else {
            return;
        };

        let bar_path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            ns_rect(layout.bar),
            TOOLBAR_RADIUS,
            TOOLBAR_RADIUS,
        );
        srgb_color(0.10, 0.11, 0.13, 0.96).setFill();
        bar_path.fill();
        bar_path.setLineWidth(1.0);
        srgb_color(1.0, 1.0, 1.0, 0.16).setStroke();
        bar_path.stroke();

        for (item, rect) in &layout.items {
            if property_item_active(*item, editor) {
                let active = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                    ns_rect(*rect),
                    TOOLBAR_BUTTON_RADIUS,
                    TOOLBAR_BUTTON_RADIUS,
                );
                srgb_color(1.0, 1.0, 1.0, 0.26).setFill();
                active.fill();
            }
            draw_property_icon(*item, *rect, editor);
        }
    }

    /// 用 `NSAlert` + `NSTextField` 读取文字；取消或纯空白返回 `None`。
    fn prompt_text(&self) -> Option<String> {
        let mtm = self.mtm();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("添加文字"));
        alert.setInformativeText(&NSString::from_str("输入要标注的文字："));
        let input = NSTextField::textFieldWithString(&NSString::from_str(""), mtm);
        input.setFrame(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(260.0, 24.0),
        ));
        alert.setAccessoryView(Some(&input));
        alert.addButtonWithTitle(&NSString::from_str("确定"));
        // 取消按钮显式绑定 Esc；中文标题不会触发 AppKit 的 "Cancel" 自动绑定。
        let cancel = alert.addButtonWithTitle(&NSString::from_str("取消"));
        cancel.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        alert.layout();

        // 覆盖层位于屏保级；警示框必须同级或更高，否则会被压在覆盖层之后。
        let window = alert.window();
        window.setLevel(NSScreenSaverWindowLevel + 1);
        window.setInitialFirstResponder(Some(&input));
        let confirmed = alert.runModal() == NSModalResponseOK;
        let text = input.stringValue().to_string();
        self.restore_focus();
        if confirmed && !text.trim().is_empty() {
            Some(text)
        } else {
            None
        }
    }

    /// 模态框关闭后把键盘焦点还给覆盖层，避免后续快捷键失效。
    fn restore_focus(&self) {
        if let Some(window) = self.window() {
            window.makeKeyAndOrderFront(None);
            window.makeFirstResponder(Some(self));
        }
    }

    fn view_point(&self, event: &NSEvent) -> NSPoint {
        self.convertPoint_fromView(event.locationInWindow(), None)
    }

    /// 更新鼠标悬停的吸附目标；拖拽或标注进行中不刷新。
    fn update_hover(&self, point: NSPoint) {
        let ivars = self.ivars();
        if ivars.annotating.get() || ivars.drag_start.get().is_some() {
            return;
        }
        let hit = snap::hit_test(&ivars.snap_targets, point.x, point.y);
        if ivars.hover_target.get() != hit {
            ivars.hover_target.set(hit);
            self.setNeedsDisplay(true);
        }
    }

    /// 选区（视图点坐标）裁成原始截图的像素 CGImage。
    fn cropped(&self, selection: Rect) -> Option<CFRetained<CGImage>> {
        let ivars = self.ivars();
        let pixels = selection.to_pixels_xy(
            ivars.scale_x,
            ivars.scale_y,
            Rect::new(0.0, 0.0, ivars.pixel_size.width, ivars.pixel_size.height),
        );
        CGImage::with_image_in_rect(Some(&ivars.image), ns_rect(pixels))
    }

    /// 是否存在需要渲染/导出的标注内容（已提交图元或进行中的拖拽草稿）。
    fn has_annotations(&self) -> bool {
        !self.ivars().editor.borrow().items().is_empty() || self.ivars().annotating.get()
    }

    /// 从原始截图重建标注层并裁剪到选区；没有标注内容时退化为原始裁剪。
    ///
    /// 每次都从原始截图重建，绝不在已渲染过的位图上二次叠加——马赛克不可逆。
    fn rendered_selection(&self, selection: Rect) -> Option<CFRetained<CGImage>> {
        if !self.has_annotations() {
            return self.cropped(selection);
        }
        let ivars = self.ivars();
        let mut bitmap = Bitmap::from_cg_image(&ivars.image)?;
        {
            // 文本引擎懒创建；与编辑器分开借用，避免 RefCell 嵌套可变借用。
            let mut engine = ivars.text_engine.borrow_mut();
            let engine = engine.get_or_insert_with(TextEngine::new);
            ivars.editor.borrow().render(&mut bitmap, engine);
        }
        let annotated = bitmap.to_cg_image()?;
        let pixels = selection.to_pixels_xy(
            ivars.scale_x,
            ivars.scale_y,
            Rect::new(0.0, 0.0, ivars.pixel_size.width, ivars.pixel_size.height),
        );
        CGImage::with_image_in_rect(Some(&annotated), ns_rect(pixels))
    }

    /// 把叠加标注后的选区画面重绘到选区矩形上（整屏像素坐标渲染后裁剪）。
    fn draw_annotations(&self, selection: Rect) {
        if !self.has_annotations() {
            return;
        }
        let Some(annotated) = self.rendered_selection(selection) else {
            return;
        };
        let image = NSImage::initWithCGImage_size(
            NSImage::alloc(),
            &annotated,
            NSSize::new(
                cropped_pixel_width(&annotated),
                cropped_pixel_height(&annotated),
            ),
        );
        // 标注预览与整屏/选区图同样绘制在 flipped 视图里，必须 respectFlipped。
        // SAFETY: 目标/来源矩形与合成参数均有效；hints 传 `None` 使用默认行为。
        unsafe {
            image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                ns_rect(selection),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                NSCompositingOperation::SourceOver,
                1.0,
                true,
                None,
            );
        }
    }

    fn copy_and_close(&self) {
        let Some(selection) = self.ivars().selection.get() else {
            return;
        };
        let Some(cropped) = self.rendered_selection(selection) else {
            return;
        };
        auto_save_copy(&cropped);
        let Some(data) = png::encode_png(&cropped) else {
            return;
        };
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        // SAFETY: PNG 是合法的粘贴板类型常量。
        let copied = unsafe { pasteboard.setData_forType(Some(&data), NSPasteboardTypePNG) };
        // 只有真正写入粘贴板才算确认；写失败时保持覆盖层不关闭，让用户重试或改用保存。
        // 自动保存副本在写入前已经产生，重试只会按序号新增文件，不会覆盖。
        if !copied {
            // 粘贴板内容已被清空，必须明确告知，避免用户以为已经复制成功。
            // 覆盖层位于屏保级，警示框必须同级或更高，否则会被压在覆盖层之后。
            let alert = NSAlert::new(self.mtm());
            alert.setMessageText(&NSString::from_str("复制失败"));
            alert.setInformativeText(&NSString::from_str(
                "无法写入剪贴板，请重试或改用「保存」。",
            ));
            alert.addButtonWithTitle(&NSString::from_str("好"));
            alert.window().setLevel(NSScreenSaverWindowLevel + 1);
            alert.runModal();
            self.restore_focus();
            return;
        }
        self.store_result(&cropped);
        self.close();
    }

    fn save(&self) {
        let Some(selection) = self.ivars().selection.get() else {
            return;
        };
        let Some(cropped) = self.rendered_selection(selection) else {
            return;
        };
        let Some(data) = png::encode_png(&cropped) else {
            return;
        };
        let mtm = self.mtm();
        let panel = NSSavePanel::savePanel(mtm);
        panel.setNameFieldStringValue(&NSString::from_str("PureShot.png"));
        // 覆盖层位于屏保级，保存面板必须同级或更高，否则会被压在覆盖层之后。
        panel.setLevel(NSScreenSaverWindowLevel + 1);
        if panel.runModal() != NSModalResponseOK {
            return;
        }
        let Some(url) = panel.URL() else {
            return;
        };
        // 用户确认保存后才额外写自动保存副本，取消手动保存不产生文件。
        let saved = data.writeToURL_atomically(&url, true);
        // 写盘成功才算确认；在关闭前回传裁剪图，供最近截图与历史使用。
        if saved {
            auto_save_copy(&cropped);
            self.store_result(&cropped);
        } else {
            // 写入失败时保持覆盖层不关闭，让用户换目录重试，而不是静默丢弃。
            // 覆盖层位于屏保级，警示框必须同级或更高，否则会被压在覆盖层之后。
            let alert = NSAlert::new(mtm);
            alert.setMessageText(&NSString::from_str("保存失败"));
            alert.setInformativeText(&NSString::from_str(
                "无法写入所选位置，请换一个目录或检查磁盘空间后重试。",
            ));
            alert.addButtonWithTitle(&NSString::from_str("好"));
            alert.window().setLevel(NSScreenSaverWindowLevel + 1);
            alert.runModal();
            self.restore_focus();
            return;
        }
        self.close();
    }

    /// 把确认后的裁剪图写入壳层共享槽位；尺寸取裁剪图的实际像素宽高。
    fn store_result(&self, cropped: &CFRetained<CGImage>) {
        let size = NSSize::new(cropped_pixel_width(cropped), cropped_pixel_height(cropped));
        *self.ivars().result.borrow_mut() = Some((cropped.clone(), size));
    }

    fn close(&self) {
        if let Some(window) = self.window() {
            window.orderOut(None);
        }
    }
}

/// 按配置把裁剪结果额外写一份到自动保存目录。
///
/// `auto_save` 关闭或 `save_dir` 为空时什么都不做；目录不存在时自动创建。
/// 编码或写盘失败只记录日志，不影响复制/手动保存主流程。
fn auto_save_copy(cropped: &CGImage) {
    let config = AppConfig::load();
    if !config.auto_save {
        return;
    }
    let dir = config.save_dir.trim();
    if dir.is_empty() {
        return;
    }
    let Some(data) = png::encode_png(cropped) else {
        eprintln!("[pureshot] 自动保存失败：PNG 编码失败");
        return;
    };
    let dir = Path::new(dir);
    if let Err(error) = std::fs::create_dir_all(dir) {
        eprintln!("[pureshot] 自动保存失败：无法创建目录 {dir:?}：{error}");
        return;
    }
    // 模板时间按 UTC 展开（标准库无本地时区数据），详见 expand_filename_template。
    let name = expand_filename_template(&config.filename_template, SystemTime::now());
    let path = unique_auto_save_path(dir, &name);
    if let Err(error) = std::fs::write(&path, data.to_vec()) {
        eprintln!("[pureshot] 自动保存失败：{path:?}：{error}");
    }
}

/// 自动保存目标路径：同名文件已存在时追加 `-1`、`-2`…，避免同一秒内互相覆盖。
///
/// 同名文件超过 9999 个时退回原文件名（交给写盘覆盖），避免无界循环。
fn unique_auto_save_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "PureShot".to_string());
    for index in 1u32..=9999 {
        let candidate = dir.join(format!("{stem}-{index}.png"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(name)
}

// ---------------------------------------------------------------------------
// 标注工具栏（视觉层）：布局与图标全部用视图点绘制，与选区拖拽同步跟随。
// ---------------------------------------------------------------------------

/// 工具栏高度（视图点）。
const TOOLBAR_HEIGHT: f64 = 40.0;
/// 单个按钮边长。
const TOOLBAR_BUTTON_SIZE: f64 = 32.0;
/// 按钮间距。
const TOOLBAR_SPACING: f64 = 4.0;
/// 工具栏左右内边距。
const TOOLBAR_PADDING: f64 = 4.0;
/// 工具栏到视图边缘、以及到选区的最小间距。
const TOOLBAR_MARGIN: f64 = 8.0;
/// 工具栏与选区之间的间隙。
const TOOLBAR_GAP: f64 = 8.0;
/// 工具栏圆角与按钮高亮圆角。
const TOOLBAR_RADIUS: f64 = 8.0;
const TOOLBAR_BUTTON_RADIUS: f64 = 6.0;
/// 按钮数量与总宽度。
const TOOLBAR_BUTTON_COUNT: usize = 13;
const TOOLBAR_WIDTH: f64 = TOOLBAR_PADDING * 2.0
    + TOOLBAR_BUTTON_SIZE * TOOLBAR_BUTTON_COUNT as f64
    + TOOLBAR_SPACING * (TOOLBAR_BUTTON_COUNT as f64 - 1.0);

/// 工具栏按钮；顺序即从左到右的显示顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolbarButton {
    Rect,
    Ellipse,
    Arrow,
    Line,
    Highlight,
    Mosaic,
    Text,
    Step,
    Eraser,
    Undo,
    Redo,
    Color,
    Close,
}

/// 与 [`ToolbarButton`] 一一对应，供布局与绘制共同使用。
const TOOLBAR_BUTTONS: [ToolbarButton; TOOLBAR_BUTTON_COUNT] = [
    ToolbarButton::Rect,
    ToolbarButton::Ellipse,
    ToolbarButton::Arrow,
    ToolbarButton::Line,
    ToolbarButton::Highlight,
    ToolbarButton::Mosaic,
    ToolbarButton::Text,
    ToolbarButton::Step,
    ToolbarButton::Eraser,
    ToolbarButton::Undo,
    ToolbarButton::Redo,
    ToolbarButton::Color,
    ToolbarButton::Close,
];

/// 工具栏背景与各按钮的命中矩形（视图点坐标）。
struct ToolbarLayout {
    bar: Rect,
    buttons: [Rect; TOOLBAR_BUTTON_COUNT],
}

impl ToolbarLayout {
    /// 返回命中的按钮；点在按钮间隙时返回 `None`。
    fn button_at(&self, x: f64, y: f64) -> Option<ToolbarButton> {
        TOOLBAR_BUTTONS
            .iter()
            .zip(self.buttons.iter())
            .find_map(|(button, rect)| rect_contains(*rect, x, y).then_some(*button))
    }
}

/// 计算工具栏位置：优先在选区下方，空间不足改到上方，最后夹在视图边界内。
///
/// 全部使用视图点坐标（Retina 下由 AppKit 自动换算物理像素），
/// 因此选区每次变化后重新计算即可跟随，无需缓存。
fn toolbar_layout(selection: Rect, bounds: Rect) -> ToolbarLayout {
    let max_x = (bounds.width - TOOLBAR_WIDTH - TOOLBAR_MARGIN).max(TOOLBAR_MARGIN);
    let centered = selection.x + selection.width * 0.5 - TOOLBAR_WIDTH * 0.5;
    let bar_x = centered.clamp(TOOLBAR_MARGIN, max_x);

    let max_y = (bounds.height - TOOLBAR_HEIGHT - TOOLBAR_MARGIN).max(TOOLBAR_MARGIN);
    let below = selection.y + selection.height + TOOLBAR_GAP;
    let above = selection.y - TOOLBAR_GAP - TOOLBAR_HEIGHT;
    let bar_y = if below <= max_y {
        below
    } else if above >= TOOLBAR_MARGIN {
        above
    } else {
        below.clamp(TOOLBAR_MARGIN, max_y)
    };

    let button_y = bar_y + (TOOLBAR_HEIGHT - TOOLBAR_BUTTON_SIZE) * 0.5;
    let mut buttons = [Rect::new(0.0, 0.0, 0.0, 0.0); TOOLBAR_BUTTON_COUNT];
    for (index, slot) in buttons.iter_mut().enumerate() {
        let x = bar_x + TOOLBAR_PADDING + index as f64 * (TOOLBAR_BUTTON_SIZE + TOOLBAR_SPACING);
        *slot = Rect::new(x, button_y, TOOLBAR_BUTTON_SIZE, TOOLBAR_BUTTON_SIZE);
    }
    ToolbarLayout {
        bar: Rect::new(bar_x, bar_y, TOOLBAR_WIDTH, TOOLBAR_HEIGHT),
        buttons,
    }
}

/// 当前工具对应的按钮高亮；撤销/重做/颜色/关闭不常驻高亮。
fn toolbar_button_active(button: ToolbarButton, tool: ToolKind, shape: ShapeKind) -> bool {
    match button {
        ToolbarButton::Rect => tool == ToolKind::Shape && shape == ShapeKind::Rect,
        ToolbarButton::Ellipse => tool == ToolKind::Shape && shape == ShapeKind::Ellipse,
        ToolbarButton::Arrow => tool == ToolKind::Arrow,
        ToolbarButton::Line => tool == ToolKind::Line,
        ToolbarButton::Highlight => tool == ToolKind::Highlight,
        ToolbarButton::Mosaic => tool == ToolKind::Mosaic,
        ToolbarButton::Text => tool == ToolKind::Text,
        ToolbarButton::Step => tool == ToolKind::Step,
        ToolbarButton::Eraser => tool == ToolKind::Eraser,
        ToolbarButton::Undo | ToolbarButton::Redo | ToolbarButton::Color | ToolbarButton::Close => {
            false
        }
    }
}

/// 当前颜色在共享色板中的下标；颜色不在色板内时回退到 0。
fn palette_index(editor: &AnnotationEditor) -> usize {
    let color = editor.color();
    COLOR_PALETTE
        .iter()
        .position(|swatch| *swatch == color)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// 属性行（视觉层）：颜色直选、线宽、线型、箭头样式、填充与圆角。
// 布局函数同时服务绘制与命中，避免两处坐标漂移。
// ---------------------------------------------------------------------------

/// 属性行高度、与主工具栏的间隙、内边距与控件间距（视图点）。
const PROPERTY_HEIGHT: f64 = 34.0;
const PROPERTY_GAP: f64 = 4.0;
const PROPERTY_PADDING: f64 = 5.0;
const PROPERTY_SPACING: f64 = 4.0;
/// 不同属性组之间的额外间距。
const PROPERTY_GROUP_GAP: f64 = 10.0;
/// 属性按钮边长与颜色色块边长。
const PROPERTY_BUTTON: f64 = 24.0;
const PROPERTY_SWATCH: f64 = 18.0;

/// 线宽档位（@1x 基础像素），与编辑器 `set_thickness` 同一单位。
const THICKNESS_CHOICES: [f32; 3] = [2.0, 6.0, 12.0];
/// 圆角档位（@1x 基础像素）。
const CORNER_CHOICES: [f32; 2] = [0.0, 8.0];

/// 属性行控件；顺序即从左到右的显示顺序（按当前工具动态裁剪）。
#[derive(Debug, Clone, Copy, PartialEq)]
enum PropertyItem {
    Color(usize),
    Thickness(f32),
    LineStyle(LineStyle),
    Arrow(ArrowStyle),
    Filled,
    Corner(f32),
}

/// 属性组编号：用于在组之间插入更大的间距。
fn property_group(item: PropertyItem) -> u8 {
    match item {
        PropertyItem::Color(_) => 0,
        PropertyItem::Thickness(_) => 1,
        PropertyItem::LineStyle(_) => 2,
        PropertyItem::Arrow(_) => 3,
        PropertyItem::Filled => 4,
        PropertyItem::Corner(_) => 5,
    }
}

/// 单个属性控件的宽度。
fn property_item_width(item: PropertyItem) -> f64 {
    match item {
        PropertyItem::Color(_) => PROPERTY_SWATCH,
        _ => PROPERTY_BUTTON,
    }
}

/// 按当前工具/形状生成属性控件序列；不需要属性行的工具返回 `None`。
fn property_items(tool: ToolKind, shape: ShapeKind) -> Option<Vec<PropertyItem>> {
    if !matches!(
        tool,
        ToolKind::Shape | ToolKind::Line | ToolKind::Arrow | ToolKind::Pen | ToolKind::Highlight
    ) {
        return None;
    }
    let mut items = Vec::new();
    if tool != ToolKind::Highlight {
        // 聚光灯高亮只有形状与圆角，不显示颜色、线宽和线型控件。
        for index in 0..COLOR_PALETTE.len() {
            items.push(PropertyItem::Color(index));
        }
        for value in THICKNESS_CHOICES {
            items.push(PropertyItem::Thickness(value));
        }
        items.push(PropertyItem::LineStyle(LineStyle::Solid));
        items.push(PropertyItem::LineStyle(LineStyle::Dash));
    }
    if tool == ToolKind::Arrow {
        // 三档：实心单向、空心单向、双向（实心双向）。
        items.push(PropertyItem::Arrow(ArrowStyle::FilledSingle));
        items.push(PropertyItem::Arrow(ArrowStyle::OpenSingle));
        items.push(PropertyItem::Arrow(ArrowStyle::FilledDouble));
    }
    if matches!(tool, ToolKind::Shape | ToolKind::Highlight) {
        if tool == ToolKind::Shape {
            // 聚光灯高亮不提供填充开关。
            items.push(PropertyItem::Filled);
        }
        if shape == ShapeKind::Rect {
            for value in CORNER_CHOICES {
                items.push(PropertyItem::Corner(value));
            }
        }
    }
    (!items.is_empty()).then_some(items)
}

/// 属性行背景与各控件命中矩形（视图点坐标）。
struct PropertyLayout {
    bar: Rect,
    items: Vec<(PropertyItem, Rect)>,
}

impl PropertyLayout {
    /// 返回命中的控件；点在控件间隙时返回 `None`。
    fn item_at(&self, x: f64, y: f64) -> Option<PropertyItem> {
        self.items
            .iter()
            .find_map(|(item, rect)| rect_contains(*rect, x, y).then_some(*item))
    }
}

/// 计算属性行位置：跟随主工具栏左对齐；主工具栏在选区下方时属性行再往下，
/// 否则放在主工具栏上方，避免压住选区；最后夹在视图边界内。
fn property_layout(
    tool: ToolKind,
    shape: ShapeKind,
    selection: Rect,
    main: &ToolbarLayout,
    bounds: Rect,
) -> Option<PropertyLayout> {
    let definitions = property_items(tool, shape)?;

    let mut content_width = 0.0;
    let mut previous_group: Option<u8> = None;
    for item in &definitions {
        let group = property_group(*item);
        if let Some(previous) = previous_group {
            content_width += PROPERTY_SPACING;
            if previous != group {
                content_width += PROPERTY_GROUP_GAP;
            }
        }
        previous_group = Some(group);
        content_width += property_item_width(*item);
    }
    let width = content_width + PROPERTY_PADDING * 2.0;

    let margin = TOOLBAR_MARGIN;
    let max_x = (bounds.x + bounds.width - width - margin).max(bounds.x + margin);
    let bar_x = main.bar.x.clamp(bounds.x + margin, max_x);

    let main_below_selection = main.bar.y >= selection.y + selection.height;
    let below = main.bar.y + main.bar.height + PROPERTY_GAP;
    let above = main.bar.y - PROPERTY_GAP - PROPERTY_HEIGHT;
    let max_y = (bounds.y + bounds.height - PROPERTY_HEIGHT - margin).max(bounds.y + margin);
    let min_y = bounds.y + margin;
    let bar_y = if main_below_selection {
        if below <= max_y {
            below
        } else if above >= min_y {
            above
        } else {
            below.clamp(min_y, max_y)
        }
    } else if above >= min_y {
        above
    } else if below <= max_y {
        below
    } else {
        above.clamp(min_y, max_y)
    };

    let mut items = Vec::with_capacity(definitions.len());
    let mut x = bar_x + PROPERTY_PADDING;
    let mut previous_group: Option<u8> = None;
    for item in definitions {
        let group = property_group(item);
        if let Some(previous) = previous_group {
            x += PROPERTY_SPACING;
            if previous != group {
                x += PROPERTY_GROUP_GAP;
            }
        }
        previous_group = Some(group);
        let item_width = property_item_width(item);
        let (y, height) = if matches!(item, PropertyItem::Color(_)) {
            (
                bar_y + (PROPERTY_HEIGHT - PROPERTY_SWATCH) * 0.5,
                PROPERTY_SWATCH,
            )
        } else {
            (
                bar_y + (PROPERTY_HEIGHT - PROPERTY_BUTTON) * 0.5,
                PROPERTY_BUTTON,
            )
        };
        items.push((item, Rect::new(x, y, item_width, height)));
        x += item_width;
    }

    Some(PropertyLayout {
        bar: Rect::new(bar_x, bar_y, width, PROPERTY_HEIGHT),
        items,
    })
}

/// 属性控件当前是否处于选中态；全部由编辑器 getter 推导。
fn property_item_active(item: PropertyItem, editor: &AnnotationEditor) -> bool {
    match item {
        PropertyItem::Color(index) => editor.color() == COLOR_PALETTE[index],
        PropertyItem::Thickness(value) => (editor.thickness() - value).abs() < 0.25,
        PropertyItem::LineStyle(style) => editor.line_style() == style,
        PropertyItem::Arrow(style) => editor.arrow_style() == style,
        PropertyItem::Filled => editor.filled(),
        PropertyItem::Corner(value) => (editor.corner_radius() - value).abs() < 0.25,
    }
}

/// 属性行图标；颜色色块直接显示色板颜色，其余用简单几何。
fn draw_property_icon(item: PropertyItem, rect: Rect, editor: &AnnotationEditor) {
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    let ink = srgb_color(0.96, 0.97, 0.98, 0.94);
    match item {
        PropertyItem::Color(index) => {
            let swatch = COLOR_PALETTE[index % COLOR_PALETTE.len()];
            let color = srgb_color(
                swatch.r as f64 / 255.0,
                swatch.g as f64 / 255.0,
                swatch.b as f64 / 255.0,
                swatch.a as f64 / 255.0,
            );
            let path =
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(ns_rect(rect), 4.0, 4.0);
            color.setFill();
            path.fill();
            let active = editor.color() == swatch;
            if active {
                stroke_path(&path, &srgb_color(1.0, 1.0, 1.0, 0.95), 2.0);
            } else {
                stroke_path(&path, &srgb_color(1.0, 1.0, 1.0, 0.35), 1.0);
            }
        }
        PropertyItem::Thickness(value) => {
            // 用固定长度横线展示粗细；12 基础像素超过按钮高度，压缩到 10pt 以内。
            let display = f64::from((value * 0.9).clamp(2.0, 10.0));
            stroke_segment((cx - 7.0, cy), (cx + 7.0, cy), &ink, display);
        }
        PropertyItem::LineStyle(style) => {
            if style == LineStyle::Solid {
                stroke_segment((cx - 7.0, cy), (cx + 7.0, cy), &ink, 1.8);
            } else {
                for (from, to) in [(-7.0, -3.0), (-1.0, 3.0), (5.0, 9.0)] {
                    stroke_segment((cx + from, cy), (cx + to, cy), &ink, 1.8);
                }
            }
        }
        PropertyItem::Arrow(style) => draw_arrow_style_icon(cx, cy, style, &ink),
        PropertyItem::Filled => {
            let frame = NSRect::new(NSPoint::new(cx - 7.0, cy - 7.0), NSSize::new(14.0, 14.0));
            let path = NSBezierPath::bezierPathWithRect(frame);
            if editor.filled() {
                ink.setFill();
                path.fill();
            } else {
                stroke_path(&path, &ink, 1.4);
            }
        }
        PropertyItem::Corner(value) => {
            let frame = NSRect::new(NSPoint::new(cx - 7.0, cy - 7.0), NSSize::new(14.0, 14.0));
            // 图标按档位展示：0 直角，8 基础像素折算为 4pt 圆角。
            let radius = if value > 0.0 { 4.0 } else { 0.0 };
            let path =
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(frame, radius, radius);
            stroke_path(&path, &ink, 1.4);
        }
    }
}

/// 属性行的箭头图标：实心单向 / 空心单向 / 实心双向。
fn draw_arrow_style_icon(cx: f64, cy: f64, style: ArrowStyle, ink: &NSColor) {
    let start = (cx - 7.5, cy + 5.0);
    let end = (cx + 7.5, cy - 5.0);
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    let length = (dx * dx + dy * dy).sqrt();
    if length < 1e-6 {
        return;
    }
    let (ux, uy) = (dx / length, dy / length);
    let head = 6.0;
    let wing = 3.0;
    let base = (end.0 - ux * head, end.1 - uy * head);

    match style {
        ArrowStyle::OpenSingle => {
            stroke_segment(start, end, ink, 1.6);
            stroke_segment(end, (base.0 - uy * wing, base.1 + ux * wing), ink, 1.5);
            stroke_segment(end, (base.0 + uy * wing, base.1 - ux * wing), ink, 1.5);
        }
        ArrowStyle::OpenDouble => {
            stroke_segment(start, end, ink, 1.6);
            stroke_segment(end, (base.0 - uy * wing, base.1 + ux * wing), ink, 1.5);
            stroke_segment(end, (base.0 + uy * wing, base.1 - ux * wing), ink, 1.5);
            let tail = (start.0 + ux * head, start.1 + uy * head);
            stroke_segment(start, (tail.0 - uy * wing, tail.1 + ux * wing), ink, 1.5);
            stroke_segment(start, (tail.0 + uy * wing, tail.1 - ux * wing), ink, 1.5);
        }
        ArrowStyle::FilledDouble => {
            stroke_segment(
                (start.0 + ux * head * 0.7, start.1 + uy * head * 0.7),
                (end.0 - ux * head * 0.7, end.1 - uy * head * 0.7),
                ink,
                1.6,
            );
            fill_points(
                &[
                    end,
                    (base.0 - uy * wing, base.1 + ux * wing),
                    (base.0 + uy * wing, base.1 - ux * wing),
                ],
                ink,
            );
            let tail = (start.0 + ux * head, start.1 + uy * head);
            fill_points(
                &[
                    start,
                    (tail.0 - uy * wing, tail.1 + ux * wing),
                    (tail.0 + uy * wing, tail.1 - ux * wing),
                ],
                ink,
            );
        }
        // 其余样式（含 Tapered、尺寸线）在属性行按实心单向展示。
        _ => {
            stroke_segment(
                start,
                (end.0 - ux * head * 0.6, end.1 - uy * head * 0.6),
                ink,
                1.6,
            );
            fill_points(
                &[
                    end,
                    (base.0 - uy * wing, base.1 + ux * wing),
                    (base.0 + uy * wing, base.1 - ux * wing),
                ],
                ink,
            );
        }
    }
}

fn srgb_color(red: f64, green: f64, blue: f64, alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, alpha)
}

fn stroke_path(path: &NSBezierPath, color: &NSColor, width: f64) {
    path.setLineWidth(width);
    path.setLineCapStyle(NSLineCapStyle::Round);
    path.setLineJoinStyle(NSLineJoinStyle::Round);
    color.setStroke();
    path.stroke();
}

fn stroke_segment(from: (f64, f64), to: (f64, f64), color: &NSColor, width: f64) {
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(from.0, from.1));
    path.lineToPoint(NSPoint::new(to.0, to.1));
    stroke_path(&path, color, width);
}

/// 填充闭合多边形（箭头头部用）。
fn fill_points(points: &[(f64, f64)], color: &NSColor) {
    if points.len() < 3 {
        return;
    }
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(points[0].0, points[0].1));
    for &(x, y) in &points[1..] {
        path.lineToPoint(NSPoint::new(x, y));
    }
    path.closePath();
    color.setFill();
    path.fill();
}

/// 用简单几何绘制工具栏图标；坐标基于 32pt 按钮中心，Retina 由 AppKit 缩放。
fn draw_toolbar_icon(button: ToolbarButton, rect: Rect, color_index: usize) {
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    let ink = srgb_color(0.96, 0.97, 0.98, 0.94);
    match button {
        ToolbarButton::Rect => {
            let frame = NSRect::new(NSPoint::new(cx - 8.0, cy - 6.5), NSSize::new(16.0, 13.0));
            stroke_path(&NSBezierPath::bezierPathWithRect(frame), &ink, 1.6);
        }
        ToolbarButton::Ellipse => {
            let frame = NSRect::new(NSPoint::new(cx - 8.0, cy - 6.5), NSSize::new(16.0, 13.0));
            stroke_path(&NSBezierPath::bezierPathWithOvalInRect(frame), &ink, 1.6);
        }
        ToolbarButton::Arrow => draw_arrow_icon(cx, cy, &ink),
        ToolbarButton::Line => {
            stroke_segment((cx - 8.0, cy + 7.0), (cx + 8.0, cy - 7.0), &ink, 1.8);
        }
        ToolbarButton::Highlight => {
            // 区域高亮：半透明黄色填充矩形 + 边框，对应画布上的高亮区域。
            let frame = NSRect::new(NSPoint::new(cx - 8.0, cy - 6.0), NSSize::new(16.0, 12.0));
            let path = NSBezierPath::bezierPathWithRect(frame);
            srgb_color(1.0, 0.83, 0.28, 0.45).setFill();
            path.fill();
            stroke_path(&path, &srgb_color(1.0, 0.83, 0.28, 0.95), 1.4);
        }
        ToolbarButton::Mosaic => draw_mosaic_icon(cx, cy),
        ToolbarButton::Text => draw_centered_glyph("T", rect, 15.0, &ink),
        ToolbarButton::Step => {
            // 序号：圆环内数字 1，呼应画布上的序号标注。
            let frame = NSRect::new(NSPoint::new(cx - 8.5, cy - 8.5), NSSize::new(17.0, 17.0));
            stroke_path(&NSBezierPath::bezierPathWithOvalInRect(frame), &ink, 1.4);
            draw_centered_glyph("1", rect, 13.0, &ink);
        }
        ToolbarButton::Eraser => draw_eraser_icon(cx, cy, &ink),
        ToolbarButton::Undo => draw_history_icon(cx, cy, &ink, false),
        ToolbarButton::Redo => draw_history_icon(cx, cy, &ink, true),
        ToolbarButton::Color => {
            // 颜色按钮显示当前色板颜色，点击按 COLOR_PALETTE 顺序循环。
            let swatch = COLOR_PALETTE[color_index % COLOR_PALETTE.len()];
            let color = srgb_color(
                swatch.r as f64 / 255.0,
                swatch.g as f64 / 255.0,
                swatch.b as f64 / 255.0,
                swatch.a as f64 / 255.0,
            );
            let frame = NSRect::new(NSPoint::new(cx - 7.5, cy - 7.5), NSSize::new(15.0, 15.0));
            let circle = NSBezierPath::bezierPathWithOvalInRect(frame);
            color.setFill();
            circle.fill();
            stroke_path(&circle, &srgb_color(1.0, 1.0, 1.0, 0.9), 1.4);
        }
        ToolbarButton::Close => {
            let red = srgb_color(0.95, 0.36, 0.33, 0.98);
            stroke_segment((cx - 6.5, cy - 6.5), (cx + 6.5, cy + 6.5), &red, 1.9);
            stroke_segment((cx + 6.5, cy - 6.5), (cx - 6.5, cy + 6.5), &red, 1.9);
        }
    }
}

/// 橡皮擦图标：倾斜的方块，中间一条分隔线，对应画布上的删除工具。
fn draw_eraser_icon(cx: f64, cy: f64, ink: &NSColor) {
    let angle = -std::f64::consts::FRAC_PI_4;
    let (sin, cos) = angle.sin_cos();
    let rotate = |x: f64, y: f64| (cx + x * cos - y * sin, cy + x * sin + y * cos);
    let corners = [
        rotate(-7.0, -4.5),
        rotate(7.0, -4.5),
        rotate(7.0, 4.5),
        rotate(-7.0, 4.5),
    ];
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(corners[0].0, corners[0].1));
    for &(x, y) in &corners[1..] {
        path.lineToPoint(NSPoint::new(x, y));
    }
    path.closePath();
    stroke_path(&path, ink, 1.4);
    stroke_segment(rotate(0.0, -4.5), rotate(0.0, 4.5), ink, 1.2);
}

/// 箭头图标：箭杆从右下指向左上，实心三角箭头收尾。
fn draw_arrow_icon(cx: f64, cy: f64, ink: &NSColor) {
    let start = (cx - 7.5, cy + 7.0);
    let end = (cx + 7.5, cy - 7.0);
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    let length = (dx * dx + dy * dy).sqrt();
    if length < 1e-6 {
        return;
    }
    let (ux, uy) = (dx / length, dy / length);
    let head = 6.0;
    let base = (end.0 - ux * head, end.1 - uy * head);
    stroke_segment(start, base, ink, 1.7);
    let (px, py) = (-uy * 3.6, ux * 3.6);
    fill_points(
        &[end, (base.0 + px, base.1 + py), (base.0 - px, base.1 - py)],
        ink,
    );
}

/// 马赛克图标：3×3 棋盘格小块，深浅交替。
fn draw_mosaic_icon(cx: f64, cy: f64) {
    let cell = 4.0;
    let gap = 1.0;
    let total = cell * 3.0 + gap * 2.0;
    let x0 = cx - total * 0.5;
    let y0 = cy - total * 0.5;
    for row in 0..3 {
        for col in 0..3 {
            let alpha = if (row + col) % 2 == 0 { 0.95 } else { 0.5 };
            let color = srgb_color(0.96, 0.97, 0.98, alpha);
            color.setFill();
            NSRectFill(NSRect::new(
                NSPoint::new(
                    x0 + col as f64 * (cell + gap),
                    y0 + row as f64 * (cell + gap),
                ),
                NSSize::new(cell, cell),
            ));
        }
    }
}

/// 用 NSString 绘制居中的单字符图标（T / 1），字号为视图点。
fn draw_centered_glyph(text: &str, rect: Rect, size: f64, color: &NSColor) {
    let font = NSFont::boldSystemFontOfSize(size);
    let attributes = text_attributes(&font, color);
    let string = NSString::from_str(text);
    // SAFETY: 属性字典的键值类型与 NSStringDrawing 约定一致。
    let glyph = unsafe { string.sizeWithAttributes(Some(&attributes)) };
    let x = rect.x + (rect.width - glyph.width) * 0.5;
    let y = rect.y + (rect.height - glyph.height) * 0.5;
    // SAFETY: 同上，字符串与属性字典在调用期间均有效。
    unsafe { string.drawAtPoint_withAttributes(NSPoint::new(x, y), Some(&attributes)) };
}

/// 构造 NSStringDrawing 需要的字体/前景色属性字典。
fn text_attributes(
    font: &NSFont,
    color: &NSColor,
) -> Retained<NSDictionary<NSAttributedStringKey, AnyObject>> {
    // SAFETY: 两个键都是 AppKit 导出的属性名常量。
    let keys: [&NSAttributedStringKey; 2] =
        unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    NSDictionary::from_slices(&keys, &[as_any_object(font), as_any_object(color)])
}

/// 把 Objective-C 对象借用为 `AnyObject`（属性字典的值需要统一类型）。
fn as_any_object<T: Message>(object: &T) -> &AnyObject {
    // SAFETY: 所有 Objective-C 对象共享同一指针表示。
    unsafe { &*(object as *const T as *const AnyObject) }
}

/// 撤销/重做图标：拱形弯箭头；`mirrored` 水平镜像以区分两个方向。
fn draw_history_icon(cx: f64, cy: f64, ink: &NSColor, mirrored: bool) {
    let direction = if mirrored { -1.0 } else { 1.0 };
    let start = (cx - 6.5 * direction, cy + 7.0);
    let end = (cx + 6.5 * direction, cy + 7.0);
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(start.0, start.1));
    path.curveToPoint_controlPoint1_controlPoint2(
        NSPoint::new(end.0, end.1),
        NSPoint::new(cx - 8.0 * direction, cy - 8.0),
        NSPoint::new(cx + 8.0 * direction, cy - 8.0),
    );
    stroke_path(&path, ink, 1.8);

    // 箭头落在起点外侧，方向与曲线进入起点的切线相反（朝下）。
    let (tx, ty) = (1.5 * direction, 15.0);
    let length = (tx * tx + ty * ty).sqrt();
    let (ux, uy) = (tx / length, ty / length);
    let tip = (start.0 + ux * 3.5, start.1 + uy * 3.5);
    let base = (start.0 - ux * 2.0, start.1 - uy * 2.0);
    let (px, py) = (-uy * 3.4, ux * 3.4);
    fill_points(
        &[tip, (base.0 + px, base.1 + py), (base.0 - px, base.1 - py)],
        ink,
    );
}

/// 覆盖层所在显示器：按屏幕点尺寸匹配，同尺寸多屏时优先取鼠标所在的那台
/// （截图入口同样按鼠标选屏）；再按屏幕中心换算成 Quartz 全局坐标查找显示器。
///
/// 返回 `None` 表示无法定位显示器，调用方把吸附目标留空。
fn display_for_overlay(mtm: MainThreadMarker, point_size: NSSize) -> Option<display::DisplayInfo> {
    let screens = NSScreen::screens(mtm);
    let mouse = NSEvent::mouseLocation();
    let matches_size = |screen: &NSScreen| {
        let size = screen.frame().size;
        (size.width - point_size.width).abs() < 1.0 && (size.height - point_size.height).abs() < 1.0
    };
    let screen = screens
        .iter()
        .find(|screen| {
            let frame = screen.frame();
            matches_size(screen)
                && display::screen_frame_contains_point(
                    frame.origin.x,
                    frame.origin.y,
                    frame.size.width,
                    frame.size.height,
                    mouse.x,
                    mouse.y,
                )
        })
        .or_else(|| screens.iter().find(|screen| matches_size(screen)))?;
    let frame = screen.frame();
    // AppKit 全局坐标原点是 screens[0] 左下角，不是键窗口所在的 mainScreen。
    let origin_height = display::primary_screen(mtm)?.frame().size.height;
    // AppKit 全局坐标（原点主屏左下、y 向上）→ Quartz 全局坐标（原点主屏左上、y 向下）。
    display::display_for_point(
        frame.origin.x + frame.size.width * 0.5,
        origin_height - (frame.origin.y + frame.size.height * 0.5),
    )
}

fn ns_rect(rect: Rect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        NSSize::new(rect.width, rect.height),
    )
}

/// 视图点是否落在选区内；右/下边界为开区间，与 `Rect::from_drag` 的裁剪口径一致。
fn rect_contains(rect: Rect, x: f64, y: f64) -> bool {
    x >= rect.x && x < rect.x + rect.width && y >= rect.y && y < rect.y + rect.height
}

fn cropped_pixel_width(image: &CGImage) -> f64 {
    CGImage::width(Some(image)) as f64
}

fn cropped_pixel_height(image: &CGImage) -> f64 {
    CGImage::height(Some(image)) as f64
}

fn draw_border(rect: NSRect) {
    let width = 2.0;
    NSColor::whiteColor().setFill();
    NSRectFill(NSRect::new(
        NSPoint::new(rect.origin.x, rect.origin.y),
        NSSize::new(rect.size.width, width),
    ));
    NSRectFill(NSRect::new(
        NSPoint::new(rect.origin.x, rect.origin.y + rect.size.height - width),
        NSSize::new(rect.size.width, width),
    ));
    NSRectFill(NSRect::new(
        NSPoint::new(rect.origin.x, rect.origin.y),
        NSSize::new(width, rect.size.height),
    ));
    NSRectFill(NSRect::new(
        NSPoint::new(rect.origin.x + rect.size.width - width, rect.origin.y),
        NSSize::new(width, rect.size.height),
    ));
}
