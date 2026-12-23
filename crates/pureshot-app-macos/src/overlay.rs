//! 全屏覆盖窗：显示截图、拖拽选区、复制/保存/取消。

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSCompositingOperation, NSEvent, NSImage, NSModalResponseOK,
    NSPasteboard, NSPasteboardTypePNG, NSRectFill, NSSavePanel, NSView, NSWindow,
    NSWindowStyleMask,
};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

use crate::png;
use crate::selection::Rect;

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

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let ivars = self.ivars();
            let image = NSImage::initWithCGImage_size(
                NSImage::alloc(),
                &ivars.image,
                ivars.pixel_size,
            );
            image.drawInRect_fromRect_operation_fraction(
                bounds,
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                NSCompositingOperation::SourceOver,
                1.0,
            );

            // 整屏压暗，再把选区内画面以原亮度重绘。
            NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 0.0, 0.38).setFill();
            NSRectFill(bounds);
            if let Some(selection) = ivars.selection.get() {
                let selection_rect = ns_rect(selection);
                if let Some(cropped) = self.cropped(selection) {
                    let cropped_image = NSImage::initWithCGImage_size(
                        NSImage::alloc(),
                        &cropped,
                        NSSize::new(cropped_pixel_width(&cropped), cropped_pixel_height(&cropped)),
                    );
                    cropped_image.drawInRect_fromRect_operation_fraction(
                        selection_rect,
                        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                        NSCompositingOperation::SourceOver,
                        1.0,
                    );
                }
                draw_border(selection_rect);
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let point = self.view_point(event);
            self.ivars().drag_start.set(Some((point.x, point.y)));
            self.ivars().selection.set(None);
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
            self.ivars().drag_start.set(None);
            let empty = self
                .ivars()
                .selection
                .get()
                .map(|rect| rect.is_empty())
                .unwrap_or(true);
            if empty {
                self.close();
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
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
    ) -> Retained<Self> {
        let scale_x = pixel_width / point_size.width.max(1.0);
        let scale_y = pixel_height / point_size.height.max(1.0);
        let this = Self::alloc(mtm).set_ivars(OverlayIvars {
            image,
            pixel_size: NSSize::new(pixel_width, pixel_height),
            scale_x,
            scale_y,
            selection: Cell::new(None),
            drag_start: Cell::new(None),
        });
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), point_size);
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn view_point(&self, event: &NSEvent) -> NSPoint {
        self.convertPoint_fromView(event.locationInWindow(), None)
    }

    /// 选区（视图点坐标）裁成像素 CGImage。
    fn cropped(&self, selection: Rect) -> Option<CFRetained<CGImage>> {
        let ivars = self.ivars();
        let pixels = selection.to_pixels_xy(
            ivars.scale_x,
            ivars.scale_y,
            Rect::new(0.0, 0.0, ivars.pixel_size.width, ivars.pixel_size.height),
        );
        CGImage::with_image_in_rect(Some(&ivars.image), ns_rect(pixels))
    }

    fn copy_and_close(&self) {
        let Some(selection) = self.ivars().selection.get() else {
            return;
        };
        let Some(cropped) = self.cropped(selection) else {
            return;
        };
        let Some(data) = png::encode_png(&cropped) else {
            return;
        };
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        // SAFETY: PNG 是合法的粘贴板类型常量。
        unsafe { pasteboard.setData_forType(Some(&data), NSPasteboardTypePNG) };
        self.close();
    }

    fn save(&self) {
        let Some(selection) = self.ivars().selection.get() else {
            return;
        };
        let Some(cropped) = self.cropped(selection) else {
            return;
        };
        let Some(data) = png::encode_png(&cropped) else {
            return;
        };
        let mtm = self.mtm();
        let panel = NSSavePanel::savePanel(mtm);
        panel.setNameFieldStringValue(&NSString::from_str("PureShot.png"));
        if panel.runModal() != NSModalResponseOK {
            return;
        }
        let Some(url) = panel.URL() else {
            return;
        };
        data.writeToURL_atomically(&url, true);
        self.close();
    }

    fn close(&self) {
        if let Some(window) = self.window() {
            window.orderOut(None);
        }
    }
}

fn ns_rect(rect: Rect) -> NSRect {
    NSRect::new(
        NSPoint::new(rect.x, rect.y),
        NSSize::new(rect.width, rect.height),
    )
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
