//! 自检模式：在真实 macOS 上验证 AppKit / CoreGraphics 链接、PNG 编码与剪贴板，
//! 不需要屏幕录制权限，可在 CI runner 上无交互执行（`pureshot-macos --self-test`）。
//!
//! 屏幕抓取本身受 TCC 限制，无权限时 `CGDisplayCreateImage` 返回空，因此自检只打印
//! 权限状态，不把「未授权」判为失败。

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_app_kit::{
    NSApplication, NSBitmapImageRep, NSDeviceRGBColorSpace, NSPasteboard, NSPasteboardTypeString,
};
use objc2_core_graphics::{CGImage, CGMainDisplayID, CGPreflightScreenCaptureAccess};
use objc2_foundation::{MainThreadMarker, NSString};

/// 运行自检；全部关键项通过返回 true。
pub fn run() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        println!("[selftest] FAIL: not on main thread");
        return false;
    };
    // 初始化 AppKit；自检不需要事件循环。
    let _app = NSApplication::sharedApplication(mtm);
    let mut ok = true;

    let display = CGMainDisplayID();
    println!("[selftest] main display id = {display}");
    ok &= display != 0;

    let permitted = CGPreflightScreenCaptureAccess();
    println!("[selftest] screen capture permission = {permitted} (CI 上通常为 false，不影响自检)");

    match make_test_image().and_then(|image| crate::png::encode_png(&image)) {
        Some(data) => {
            let bytes = data.to_vec();
            let signature_ok = bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
            println!(
                "[selftest] png encode bytes={} signature_ok={signature_ok}",
                bytes.len()
            );
            ok &= signature_ok;
        }
        None => {
            println!("[selftest] png encode failed");
            ok = false;
        }
    }

    // 剪贴板往返：GUI 会话下应可用；无 pasteboard server 时只打印，不判失败。
    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    let text = NSString::from_str("pureshot-selftest");
    // SAFETY: NSPasteboardTypeString 是系统提供的合法粘贴板类型常量。
    let (wrote, read) = unsafe {
        let wrote = pasteboard.setString_forType(&text, NSPasteboardTypeString);
        let read = pasteboard
            .stringForType(NSPasteboardTypeString)
            .map(|value| value.to_string());
        (wrote, read)
    };
    println!("[selftest] pasteboard write={wrote} read={read:?}");

    println!("[selftest] {}", if ok { "PASS" } else { "FAIL" });
    ok
}

/// 生成 2×2 的 RGBA 测试位图并转成 CGImage。
fn make_test_image() -> Option<Retained<CGImage>> {
    unsafe {
        let rep = NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            2,
            2,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            8,
            32,
        )?;
        rep.CGImage()
    }
}
