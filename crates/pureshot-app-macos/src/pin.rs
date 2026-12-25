//! 贴图窗口：把截图钉在屏幕上，可拖动、滚轮缩放、双击或 Esc 关闭。
//!
//! 多个贴图窗口同时存在：窗口由 [`PIN_WINDOWS`] 强持有，关闭时从容器移除。
//! 窗口无边框、置顶、无阴影，初始点尺寸按主屏缩放换算并限制在屏幕的 80% 以内。

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSCompositingOperation, NSEvent, NSImage, NSScreen,
    NSScreenSaverWindowLevel, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, Type};
use objc2_core_graphics::CGImage;
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

/// 滚轮缩放允许的相对初始尺寸范围。
const MIN_ZOOM: f64 = 0.25;
const MAX_ZOOM: f64 = 4.0;
/// 初始窗口不超过屏幕可见区域的这个比例。
const MAX_SCREEN_FRACTION: f64 = 0.8;
/// 多张贴图依次出现时的层叠偏移（点）。
const CASCADE_STEP: f64 = 24.0;

thread_local! {
    /// 当前所有贴图窗口；关闭时从容器移除，保证窗口不会提前释放。
    static PIN_WINDOWS: RefCell<Vec<Retained<PinWindow>>> = const { RefCell::new(Vec::new()) };
}

// 无边框 `NSWindow` 默认不能成为 key window（收不到键盘事件），这里覆盖为可以；
// 否则 Esc 在贴图窗口上无效。
define_class!(
    // SAFETY: NSWindow 没有额外的子类化要求，本类不实现 Drop。
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct PinWindow;

    impl PinWindow {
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

impl PinWindow {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: contentRect、styleMask 与 backing 类型合法；
        // 窗口随后由 PIN_WINDOWS 强持有，不交给 AppKit 管理生命周期。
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

struct PinIvars {
    image: CFRetained<CGImage>,
    /// 截图像素尺寸，绘制时保持原始信息。
    pixel_size: NSSize,
    /// 初始点尺寸（已按屏幕缩放与 80% 上限换算），滚轮缩放以此为 1x 基准。
    base_size: NSSize,
}

define_class!(
    // SAFETY: NSView 没有额外的子类化要求，本类不实现 Drop。
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PinIvars]
    struct PinView;

    impl PinView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // 首次点击即可拖动或关闭，不需要先激活窗口。
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: &NSEvent) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let ivars = self.ivars();
            let image =
                NSImage::initWithCGImage_size(NSImage::alloc(), &ivars.image, ivars.pixel_size);
            image.drawInRect_fromRect_operation_fraction(
                bounds,
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                NSCompositingOperation::SourceOver,
                1.0,
            );
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            // 双击关闭；单击交给 AppKit 拖动整个窗口。
            if event.clickCount() >= 2 {
                self.close_window();
                return;
            }
            if let Some(window) = self.window() {
                // 保证窗口成为 key window 后视图仍是第一响应者，Esc 才能生效。
                window.makeFirstResponder(Some(self));
                window.performWindowDragWithEvent(event);
            }
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            // 键盘虚拟码 53 对应 Esc。
            if event.keyCode() == 53 {
                self.close_window();
            }
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let delta = event.scrollingDeltaY();
            if delta == 0.0 {
                return;
            }
            // 触控板给的是精细像素增量，普通滚轮按行增量，步长分开设置。
            let step = if event.hasPreciseScrollingDeltas() {
                0.005
            } else {
                0.05
            };
            self.zoom_by(1.0 + delta * step);
        }
    }
);

impl PinView {
    fn new(
        mtm: MainThreadMarker,
        image: CFRetained<CGImage>,
        pixel_size: NSSize,
        base_size: NSSize,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PinIvars {
            image,
            pixel_size,
            base_size,
        });
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), base_size);
        // SAFETY: frame 尺寸由纯几何函数保证为正，NSView 的 init 签名正确。
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// 以窗口中心为基准按比例缩放，宽高比保持不变。
    fn zoom_by(&self, factor: f64) {
        let Some(window) = self.window() else {
            return;
        };
        let base = self.ivars().base_size;
        if base.width <= 0.0 || base.height <= 0.0 || !factor.is_finite() {
            return;
        }
        let frame = window.frame();
        let zoom = clamp_zoom(frame.size.width / base.width * factor);
        let size = scaled_size(base, zoom);
        let origin = NSPoint::new(
            frame.origin.x + (frame.size.width - size.width) / 2.0,
            frame.origin.y + (frame.size.height - size.height) / 2.0,
        );
        window.setFrame_display(NSRect::new(origin, size), true);
    }

    /// 关闭贴图窗口并把它从全局容器移除。
    fn close_window(&self) {
        let Some(window) = self.window() else {
            return;
        };
        // 先收起窗口，再从容器移除强引用；局部 `window` 保证方法返回前对象不被释放。
        close_pin_window(&window);
    }
}

/// 把截图钉到屏幕上。
///
/// `pixel_size` 为截图像素尺寸；窗口初始点尺寸按主屏缩放换算，
/// 并限制在屏幕可见区域的 80% 以内。必须在主线程调用。
pub fn pin(mtm: MainThreadMarker, image: &CGImage, pixel_size: NSSize) {
    let screen = NSScreen::mainScreen(mtm);
    let scale = screen
        .as_ref()
        .map_or(1.0, |screen| screen.backingScaleFactor());
    // 拿不到主屏时用常见桌面尺寸兜底，只影响初始位置与尺寸上限。
    let screen_frame = screen.as_ref().map_or(
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)),
        |screen| screen.visibleFrame(),
    );
    let base_size = initial_point_size(pixel_size, scale, screen_frame.size);

    // 多个贴图依次向右下偏移，避免完全重叠。
    let count = PIN_WINDOWS.with(|pins| pins.borrow().len());
    let offset = (count % 8) as f64 * CASCADE_STEP;
    let centered = NSPoint::new(
        screen_frame.origin.x + (screen_frame.size.width - base_size.width) / 2.0 + offset,
        screen_frame.origin.y + (screen_frame.size.height - base_size.height) / 2.0 - offset,
    );
    let frame = NSRect::new(clamp_origin(centered, base_size, screen_frame), base_size);

    let view = PinView::new(mtm, image.retain(), pixel_size, base_size);
    let window = PinWindow::new(mtm, frame);
    // SAFETY: 窗口由 PIN_WINDOWS 强持有并在关闭时移除，不能让 AppKit 在关闭时释放。
    unsafe { window.setReleasedWhenClosed(false) };
    window.setOpaque(true);
    window.setBackgroundColor(Some(&NSColor::blackColor()));
    window.setHasShadow(false);
    window.setLevel(NSScreenSaverWindowLevel);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    window.setContentView(Some(&view));
    // 跟随设置里的外观主题；贴图窗口无标题栏，主要影响标准控件与文字。
    crate::app::apply_window_theme(&window);
    window.makeKeyAndOrderFront(None);
    window.makeFirstResponder(Some(&view));
    PIN_WINDOWS.with(|pins| pins.borrow_mut().push(window));
    NSApplication::sharedApplication(mtm).activate();
}

/// 关闭贴图窗口：先收起，再从 [`PIN_WINDOWS`] 移除对应强引用。
fn close_pin_window(window: &NSWindow) {
    window.orderOut(None);
    PIN_WINDOWS.with(|pins| {
        pins.borrow_mut().retain(|pin| {
            let pin_window: *const NSWindow = Retained::as_ptr(pin).cast();
            !std::ptr::eq(pin_window, window)
        });
    });
}

/// 把截图像素尺寸换算为窗口点尺寸，并等比压到屏幕的 80% 以内。
fn initial_point_size(pixel_size: NSSize, scale: f64, screen_size: NSSize) -> NSSize {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let width = normalized_dimension(pixel_size.width) / scale;
    let height = normalized_dimension(pixel_size.height) / scale;
    let max_width = normalized_dimension(screen_size.width) * MAX_SCREEN_FRACTION;
    let max_height = normalized_dimension(screen_size.height) * MAX_SCREEN_FRACTION;
    let factor = (max_width / width).min(max_height / height).min(1.0);
    NSSize::new(width * factor, height * factor)
}

/// 尺寸非法（非有限值或非正数）时按 1 点处理，避免产生 NaN 或零尺寸窗口。
fn normalized_dimension(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

/// 把缩放比例钳制在 0.25x–4x；非有限值回到 1x。
fn clamp_zoom(zoom: f64) -> f64 {
    if zoom.is_finite() {
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    } else {
        1.0
    }
}

/// 按缩放比例换算窗口尺寸，宽高比保持不变。
fn scaled_size(base: NSSize, zoom: f64) -> NSSize {
    let zoom = clamp_zoom(zoom);
    NSSize::new(base.width * zoom, base.height * zoom)
}

/// 把窗口原点限制在屏幕区域内，避免层叠偏移把窗口推出屏幕。
fn clamp_origin(origin: NSPoint, size: NSSize, screen: NSRect) -> NSPoint {
    let max_x = screen.origin.x + screen.size.width - size.width;
    let max_y = screen.origin.y + screen.size.height - size.height;
    NSPoint::new(
        origin.x.clamp(screen.origin.x, max_x.max(screen.origin.x)),
        origin.y.clamp(screen.origin.y, max_y.max(screen.origin.y)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_helpers_stay_in_bounds() {
        assert_eq!(clamp_zoom(0.1), MIN_ZOOM);
        assert_eq!(clamp_zoom(10.0), MAX_ZOOM);
        assert_eq!(clamp_zoom(1.5), 1.5);
        assert_eq!(clamp_zoom(f64::NAN), 1.0);

        // 缩放被钳制后宽高比保持不变。
        let clamped = scaled_size(NSSize::new(400.0, 200.0), 100.0);
        assert_eq!(clamped.width, 1600.0);
        assert_eq!(clamped.height, 800.0);

        // 超出右下边界的原点回收到屏幕内；窗口比屏幕还大时贴住左上角，不 panic。
        let screen = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1000.0, 800.0));
        let inside = clamp_origin(
            NSPoint::new(500.0, 500.0),
            NSSize::new(800.0, 600.0),
            screen,
        );
        assert_eq!(inside.x, 200.0);
        assert_eq!(inside.y, 200.0);
        let oversized = clamp_origin(NSPoint::new(10.0, 10.0), NSSize::new(1200.0, 900.0), screen);
        assert_eq!(oversized.x, 0.0);
        assert_eq!(oversized.y, 0.0);
    }

    #[test]
    fn initial_point_size_divides_by_screen_scale() {
        let size = initial_point_size(NSSize::new(2000.0, 1000.0), 2.0, NSSize::new(1440.0, 900.0));
        assert_eq!(size.width, 1000.0);
        assert_eq!(size.height, 500.0);

        // 缩放值非法时按 1x 处理，不会得到零尺寸。
        let fallback =
            initial_point_size(NSSize::new(100.0, 50.0), 0.0, NSSize::new(1440.0, 900.0));
        assert_eq!(fallback.width, 100.0);
        assert_eq!(fallback.height, 50.0);
    }

    #[test]
    fn initial_point_size_limits_to_screen_fraction() {
        // 3000x1000 像素超过 1000x800 屏幕的 80%（800x640），等比缩到 800x266.67。
        let size = initial_point_size(NSSize::new(3000.0, 1000.0), 1.0, NSSize::new(1000.0, 800.0));
        assert!((size.width - 800.0).abs() < 1e-9);
        assert!((size.height - 800.0 / 3.0).abs() < 1e-9);
    }
}
