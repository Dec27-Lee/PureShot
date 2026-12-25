//! 区域选择器：抓取鼠标所在显示器整屏，在半透明覆盖窗上拖拽框选。
//!
//! 坐标约定：窗口铺在 `NSScreen::frame`（AppKit 全局坐标，原点主屏左下、y 向上）
//! 上，视图 `isFlipped` 返回 true，所以拖拽点直接是「显示器局部点坐标、左上原点」，
//! 与 [`crate::capture::capture_rect_in_display`] 和长截图接口一致，不需要再手工
//! 翻转 y。覆盖窗只铺鼠标所在的那一台显示器。
//!
//! 交互：拖拽松开返回选区；Esc 或空选区取消。选择过程以模态会话运行，
//! [`is_active`] 供壳层在轮询中暂停其他动作，避免叠加窗口。

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSColor, NSCompositingOperation, NSEvent, NSImage, NSModalResponseCancel,
    NSModalResponseOK, NSRectFill, NSScreenSaverWindowLevel, NSView, NSWindowCollectionBehavior,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

use crate::capture;
use crate::overlay::OverlayWindow;
use crate::selection::Rect;

thread_local! {
    /// 最近一次拖拽结果（视图点 = 显示器局部点，左上原点）。
    static PICK_RESULT: Cell<Option<Rect>> = const { Cell::new(None) };
    /// 区域选择模态会话是否正在进行。
    static PICKING: Cell<bool> = const { Cell::new(false) };
}

/// 框选覆盖窗的视图状态。
struct RegionPickerIvars {
    /// 覆盖窗背景用的整屏截图。
    image: CFRetained<CGImage>,
    /// 截图像素尺寸。
    pixel_size: NSSize,
    /// 像素 / 点。
    scale_x: f64,
    scale_y: f64,
    selection: Cell<Option<Rect>>,
    drag_start: Cell<Option<(f64, f64)>>,
}

define_class!(
    // SAFETY: NSView 没有额外的子类化要求，本类不实现 Drop。
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RegionPickerIvars]
    struct RegionPickerView;

    impl RegionPickerView {
        // 左上原点：视图点与显示器局部点坐标一致。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // 窗口刚出现时第一下点击也作为拖拽起点，避免点击只用于激活应用。
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: &NSEvent) -> bool {
            true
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

            // 整屏压暗，再把选区内画面以原亮度盖回去。
            NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 0.0, 0.38).setFill();
            NSRectFill(bounds);
            let Some(selection) = ivars.selection.get() else {
                return;
            };
            if selection.is_empty() {
                return;
            }
            if let Some(cropped) = self.cropped(selection) {
                let cropped_image = NSImage::initWithCGImage_size(
                    NSImage::alloc(),
                    &cropped,
                    NSSize::new(pixel_width(&cropped), pixel_height(&cropped)),
                );
                // 同整屏图：flipped 视图必须显式 respectFlipped，避免选区预览上下颠倒。
                // SAFETY: 同上一处绘制；hints 传 `None` 使用默认行为。
                unsafe {
                    cropped_image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                        ns_rect(selection),
                        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                        NSCompositingOperation::SourceOver,
                        1.0,
                        true,
                        None,
                    );
                }
            }
            draw_border(ns_rect(selection));
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let point = self.view_point(event);
            let ivars = self.ivars();
            ivars.drag_start.set(Some((point.x, point.y)));
            ivars.selection.set(None);
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let Some(start) = self.ivars().drag_start.get() else {
                return;
            };
            let point = self.view_point(event);
            let bounds = self.bounds();
            let rect = Rect::from_drag(
                start,
                (point.x, point.y),
                Rect::new(0.0, 0.0, bounds.size.width, bounds.size.height),
            );
            self.ivars().selection.set(Some(rect));
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            let selection = self
                .ivars()
                .selection
                .get()
                .filter(|rect| !rect.is_empty());
            self.finish(selection);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            // Esc 取消；其余按键忽略。
            if event.keyCode() == 53 {
                self.finish(None);
            }
        }
    }
);

impl RegionPickerView {
    fn new(
        mtm: MainThreadMarker,
        point_size: NSSize,
        image: CFRetained<CGImage>,
        pixel_width: f64,
        pixel_height: f64,
    ) -> Retained<Self> {
        let scale_x = pixel_width / point_size.width.max(1.0);
        let scale_y = pixel_height / point_size.height.max(1.0);
        let this = Self::alloc(mtm).set_ivars(RegionPickerIvars {
            image,
            pixel_size: NSSize::new(pixel_width, pixel_height),
            scale_x,
            scale_y,
            selection: Cell::new(None),
            drag_start: Cell::new(None),
        });
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), point_size);
        // SAFETY: NSView 的 initWithFrame: 签名正确。
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn view_point(&self, event: &NSEvent) -> NSPoint {
        self.convertPoint_fromView(event.locationInWindow(), None)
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

    /// 结束模态会话：有有效选区返回成功，否则按取消处理。
    fn finish(&self, selection: Option<Rect>) {
        if let Some(rect) = selection {
            PICK_RESULT.with(|slot| slot.set(Some(rect)));
        }
        let response = if selection.is_some() {
            NSModalResponseOK
        } else {
            NSModalResponseCancel
        };
        NSApplication::sharedApplication(self.mtm()).stopModalWithCode(response);
    }
}

/// 区域选择模态会话是否正在进行；壳层轮询时据此暂停其他菜单/热键动作。
pub fn is_active() -> bool {
    PICKING.with(|flag| flag.get())
}

/// 在鼠标所在显示器上框选区域，返回 `(display_id, 显示器局部点坐标 region)`。
///
/// 无屏幕录制权限、系统拒绝抓屏、鼠标不在任何屏幕或用户取消（Esc / 空选区）
/// 时返回 `None`。region 为 `(x, y, width, height)`，原点在显示器左上角。
pub fn pick_region(mtm: MainThreadMarker) -> Option<(u32, (f64, f64, f64, f64))> {
    if !capture::has_permission() {
        return None;
    }
    let (display_id, frame) = crate::app::capture_target_at_mouse(mtm)?;
    let captured = capture::capture_display(display_id)?;

    PICK_RESULT.with(|slot| slot.set(None));
    let view = RegionPickerView::new(
        mtm,
        frame.size,
        captured.image,
        captured.pixel_width,
        captured.pixel_height,
    );
    let window = OverlayWindow::new(mtm, frame);
    // SAFETY: 覆盖窗由本函数局部持有，禁用关闭自动释放，避免释放后再访问。
    unsafe { window.setReleasedWhenClosed(false) };
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setHasShadow(false);
    window.setLevel(NSScreenSaverWindowLevel);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    window.setContentView(Some(&view));
    // 主题只覆盖本选择器与截图覆盖层；设置窗口、图片编辑器等见 apply_window_theme 注释。
    crate::app::apply_window_theme(&window);
    window.makeKeyAndOrderFront(None);
    window.makeFirstResponder(Some(&view));
    let app = NSApplication::sharedApplication(mtm);
    app.activate();

    PICKING.with(|flag| flag.set(true));
    let response = app.runModalForWindow(&window);
    PICKING.with(|flag| flag.set(false));
    window.orderOut(None);
    if response != NSModalResponseOK {
        return None;
    }
    let selection = PICK_RESULT.with(|slot| slot.take())?;
    Some((
        display_id,
        (selection.x, selection.y, selection.width, selection.height),
    ))
}

fn ns_rect(rect: Rect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        NSSize::new(rect.width, rect.height),
    )
}

fn pixel_width(image: &CGImage) -> f64 {
    CGImage::width(Some(image)) as f64
}

fn pixel_height(image: &CGImage) -> f64 {
    CGImage::height(Some(image)) as f64
}

/// 2 点宽白色边框，四条实心矩形拼成，避免额外引入描边路径。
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
