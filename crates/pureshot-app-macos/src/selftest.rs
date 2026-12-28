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

/// GUI 自检：离屏渲染一张标注示例，并尝试截取自己的设置窗口，产出 PNG 供 CI artifact。
///
/// 离屏渲染失败判失败；窗口截图依赖 GUI 会话（GitHub macOS runner 有图形会话，但
/// 无人登录时可能拿不到），失败只打印不判失败，避免把环境差异当成代码回归。
/// 输出目录由调用方指定（CI 通过 `PURESHOT_SMOKE_OUT` 传入）。
pub fn run_gui(out_dir: &std::path::Path) -> bool {
    use objc2_foundation::{NSDate, NSRunLoop};

    let Some(mtm) = MainThreadMarker::new() else {
        println!("[gui-selftest] FAIL: not on main thread");
        return false;
    };
    // 初始化 AppKit 并切到常规应用形态，让窗口真正绘制。
    let _app = NSApplication::sharedApplication(mtm);
    if let Err(err) = std::fs::create_dir_all(out_dir) {
        println!("[gui-selftest] FAIL: 创建输出目录失败：{err}");
        return false;
    }
    println!("[gui-selftest] output dir = {out_dir:?}");

    // 1. 离屏渲染标注示例：不依赖窗口系统，任何环境下都应成功。
    let ok = render_annotation_sample(out_dir);
    println!(
        "[gui-selftest] annotation sample = {}",
        if ok { "ok" } else { "FAIL" }
    );

    // 2. 打开设置窗口并跑一小段事件循环，让布局与首帧绘制完成。
    crate::settings::open(mtm);
    NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(1.0));

    // 3. 截取本进程自己的窗口；拿不到窗口只提示，不判失败。
    let windows = crate::capture::own_windows();
    println!("[gui-selftest] own windows = {}", windows.len());
    let mut captured = 0;
    for info in &windows {
        let Some(capture) = crate::capture::capture_window(info.window_id) else {
            println!("[gui-selftest] capture failed window={}", info.window_id);
            continue;
        };
        let Some(data) = crate::png::encode_png(&capture.image) else {
            continue;
        };
        let path = out_dir.join(format!("window-{}.png", info.window_id));
        if std::fs::write(&path, data.to_vec()).is_ok() {
            captured += 1;
            println!("[gui-selftest] saved {path:?}");
        }
    }
    if captured == 0 {
        println!("[gui-selftest] 未能截取自身窗口（无图形会话或无权限），不判失败");
    }

    // 4. 有屏幕录制权限时再保存一张整屏截图（CI 上通常可用）。
    if crate::capture::has_permission() {
        if let Some(capture) = crate::capture::capture_main_display() {
            if let Some(data) = crate::png::encode_png(&capture.image) {
                let path = out_dir.join("screen.png");
                if std::fs::write(&path, data.to_vec()).is_ok() {
                    println!("[gui-selftest] saved {path:?}");
                }
            }
        }
    }

    println!("[gui-selftest] {}", if ok { "PASS" } else { "FAIL" });
    ok
}

/// 离屏渲染一张标注示例 PNG：矩形、椭圆、箭头、直线、高亮、文字与序号。
///
/// 使用 1x 缩放，位图坐标与视图点一一对应，避免换算干扰；马赛克需要真实底图
/// 才有意义，这里跳过。
fn render_annotation_sample(out_dir: &std::path::Path) -> bool {
    use pureshot_core::Rgba;
    use pureshot_ui::canvas::{ShapeKind, ToolKind, COLOR_PALETTE};

    use crate::annotation::AnnotationEditor;
    use crate::render::surface::Bitmap;
    use crate::render::text::TextEngine;

    let mut bitmap = Bitmap::new(640, 400, Rgba::new(0xF7, 0xF7, 0xFA, 0xFF));
    let mut engine = TextEngine::new();
    let mut editor = AnnotationEditor::new(1.0);

    editor.set_tool(ToolKind::Shape);
    editor.set_shape_kind(ShapeKind::Rect);
    editor.set_color(COLOR_PALETTE[0]);
    editor.begin_drag(20.0, 20.0);
    editor.drag_to(180.0, 110.0);
    editor.end_drag();

    editor.set_shape_kind(ShapeKind::Ellipse);
    editor.set_color(COLOR_PALETTE[1]);
    editor.begin_drag(200.0, 20.0);
    editor.drag_to(360.0, 110.0);
    editor.end_drag();

    editor.set_tool(ToolKind::Arrow);
    editor.set_color(COLOR_PALETTE[2]);
    editor.begin_drag(20.0, 140.0);
    editor.drag_to(200.0, 140.0);
    editor.end_drag();

    editor.set_tool(ToolKind::Line);
    editor.set_color(COLOR_PALETTE[3]);
    editor.begin_drag(20.0, 170.0);
    editor.drag_to(200.0, 170.0);
    editor.end_drag();

    editor.set_tool(ToolKind::Highlight);
    editor.set_color(COLOR_PALETTE[4]);
    editor.begin_drag(20.0, 200.0);
    editor.drag_to(300.0, 225.0);
    editor.end_drag();

    editor.add_text(20.0, 250.0, "PureShot GUI 自检".to_string());
    editor.add_step(20.0, 300.0);
    editor.add_step(70.0, 300.0);

    editor.render(&mut bitmap, &mut engine);
    let Some(image) = bitmap.to_cg_image() else {
        return false;
    };
    let Some(data) = crate::png::encode_png(&image) else {
        return false;
    };
    std::fs::write(out_dir.join("annotation-sample.png"), data.to_vec()).is_ok()
}
