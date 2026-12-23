//! CGImage → PNG 数据。

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::AnyThread;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSBitmapImageRepPropertyKey};
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSData, NSDictionary};

/// 把 CGImage 编码成 PNG；失败返回 `None`。
pub fn encode_png(image: &CGImage) -> Option<Retained<NSData>> {
    unsafe {
        let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), image);
        let properties = NSDictionary::<NSBitmapImageRepPropertyKey, AnyObject>::new();
        rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &properties)
    }
}
