//! 屏幕录制（AVFoundation）。
//!
//! 用 `AVCaptureSession` + `AVCaptureScreenInput` + `AVCaptureMovieFileOutput`
//! 把指定显示器（可选裁剪区域）录成 QuickTime `.mov` 文件。所有 AVFoundation
//! 调用都判错并转成中文 `String`，不 panic。
//!
//! 线程约定：`startRunning` 会阻塞到会话启动完成或失败，壳层把「新建 + start」
//! 整体放在后台线程，完成后把 [`ScreenRecorder`] 移回主线程；之后 `stop` 与
//! [`ScreenRecorder::take_finished`] 只在主线程调用，不存在并发访问。
//! 完成回调由 AVFoundation 在任意队列触发，结果写入 delegate 的 `Mutex` 槽位，
//! 由主线程轮询 [`ScreenRecorder::take_finished`] 读取；录制期间必须保持
//! `ScreenRecorder` 存活，否则会话与 delegate 会被释放。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_av_foundation::{
    AVCaptureConnection, AVCaptureFileOutput, AVCaptureFileOutputRecordingDelegate,
    AVCaptureMovieFileOutput, AVCaptureScreenInput, AVCaptureSession,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSString, NSURL};

use crate::{capture, display};

/// 录屏写入的影片文件扩展名（`AVCaptureMovieFileOutput` 只写 QuickTime 影片）。
const MOV_EXTENSION: &str = "mov";

/// 一次录屏的配置。
#[derive(Clone, Debug)]
pub struct RecordingConfig {
    /// 要录制的显示器 `CGDirectDisplayID`，必须精确匹配当前活动显示器。
    pub display_id: u32,
    /// 可选裁剪区域：x、y、宽、高。
    ///
    /// 使用 `AVCaptureScreenInput.cropRect` 的坐标系：点，原点在该显示器
    /// 左下角；与 `display.rs` 的全局左上原点不同，调用方需要自行换算。
    pub crop: Option<(f64, f64, f64, f64)>,
    /// 输出文件路径；没有扩展名（或扩展名为空）时自动补 `.mov`。
    pub output_path: PathBuf,
}

/// 纯函数：裁剪矩形是否可用。
///
/// 四个分量都必须是有限值，宽高至少 1 点；原点允许为负或超出显示器，
/// 越界部分交给系统处理。
fn valid_crop(crop: (f64, f64, f64, f64)) -> bool {
    let (x, y, width, height) = crop;
    x.is_finite()
        && y.is_finite()
        && width.is_finite()
        && height.is_finite()
        && width >= 1.0
        && height >= 1.0
}

/// 纯函数：规范化输出路径。
///
/// 缺少扩展名时补 `.mov`；已有其他扩展名直接拒绝，避免 AVFoundation
/// 按扩展名推断出非 QuickTime 容器。只做路径形态校验，不访问文件系统。
fn normalize_output_path(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        return Err("录屏输出路径缺少文件名".to_string());
    }
    match path.extension() {
        None => Ok(path.with_extension(MOV_EXTENSION)),
        Some(ext) if ext.is_empty() => Ok(path.with_extension(MOV_EXTENSION)),
        Some(ext) if ext.eq_ignore_ascii_case(MOV_EXTENSION) => Ok(path.to_path_buf()),
        Some(ext) => Err(format!(
            "录屏输出文件扩展名必须是 .{MOV_EXTENSION}，当前为 .{}",
            ext.to_string_lossy()
        )),
    }
}

/// 纯函数：在活动显示器列表里精确匹配目标显示器。
///
/// 找不到时返回 `None`，不回退其他显示器：静默换屏会让用户拿到错误画面，
/// 由调用方把错误暴露出来更安全。0 是 `kCGNullDirectDisplay`，直接拒绝。
fn resolve_display_id(requested: u32, available: &[u32]) -> Option<u32> {
    if requested == 0 {
        return None;
    }
    available.iter().copied().find(|id| *id == requested)
}

/// 录制完成结果槽位；回调写入，主线程轮询取走。
struct RecordingDelegateIvars {
    finished: Mutex<Option<Result<PathBuf, String>>>,
}

define_class!(
    // SAFETY: NSObject 没有子类化要求，本类不实现 Drop；
    // ivars 用 Mutex 保护，可从 AVFoundation 的任意回调线程访问。
    #[unsafe(super(NSObject))]
    #[ivars = RecordingDelegateIvars]
    struct RecordingDelegate;

    // SAFETY: NSObjectProtocol 没有安全要求。
    unsafe impl NSObjectProtocol for RecordingDelegate {}

    // SAFETY: AVCaptureFileOutputRecordingDelegate 没有额外安全要求；
    // 完成回调只写入 Mutex 槽位，不触碰其他状态。
    unsafe impl AVCaptureFileOutputRecordingDelegate for RecordingDelegate {
        #[unsafe(method(captureOutput:didFinishRecordingToOutputFileAtURL:fromConnections:error:))]
        fn did_finish_recording(
            &self,
            _output: &AVCaptureFileOutput,
            output_file_url: &NSURL,
            _connections: &NSArray<AVCaptureConnection>,
            error: Option<&NSError>,
        ) {
            let result = finish_result(output_file_url, error);
            if let Ok(mut slot) = self.ivars().finished.lock() {
                *slot = Some(result);
            }
        }
    }
);

impl RecordingDelegate {
    /// 创建 delegate；`init` 只是 NSObject 的默认初始化。
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(RecordingDelegateIvars {
            finished: Mutex::new(None),
        });
        // SAFETY: NSObject 的 init 签名正确。
        unsafe { msg_send![super(this), init] }
    }

    /// 取走完成结果；尚无结果或槽位中毒时返回 `None`。
    fn take_finished(&self) -> Option<Result<PathBuf, String>> {
        self.ivars().finished.lock().ok()?.take()
    }
}

/// 把完成回调参数转成路径结果。
///
/// `error` 非空即视为失败。个别错误（例如达到时长上限）可能仍写出可播放文件，
/// 但本模块不解释错误码，统一按失败上报，由调用方决定是否保留文件。
fn finish_result(url: &NSURL, error: Option<&NSError>) -> Result<PathBuf, String> {
    if let Some(error) = error {
        let message = error.localizedDescription().to_string();
        return Err(format!("录屏失败：{message}"));
    }
    let Some(path) = url.path() else {
        return Err("录屏已结束，但输出文件 URL 没有本地路径".to_string());
    };
    Ok(PathBuf::from(path.to_string()))
}

/// 录屏器；同一时间只在一个线程上使用。
pub struct ScreenRecorder {
    session: Retained<AVCaptureSession>,
    output: Retained<AVCaptureMovieFileOutput>,
    delegate: Retained<RecordingDelegate>,
    /// 当前挂到会话上的屏幕输入，下一次 start 前移除。
    input: Option<Retained<AVCaptureScreenInput>>,
    /// 影片输出只在第一次 start 时挂载，之后复用。
    output_attached: bool,
    /// start 成功且尚未 stop 或收到完成回调。
    active: bool,
}

// SAFETY: 壳层在后台线程「新建 + start」，start 返回后立即通过 channel 把整个
// 结构移回主线程，之后只由主线程调用 stop / take_finished；所有 AVFoundation
// 对象都只通过 `&mut self` 顺序访问，没有跨线程共享引用。这里只声明可移动
// （Send），不声明可共享（Sync）。AVFoundation 要求 startRunning 不在主线程调用，
// 这是需要跨线程移动该结构的唯一原因。
unsafe impl Send for ScreenRecorder {}

impl Default for ScreenRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenRecorder {
    /// 创建空的录制会话；此时不触发权限、抓屏或文件 IO。
    pub fn new() -> Self {
        Self {
            // SAFETY: AVCaptureSession 与 AVCaptureMovieFileOutput 的 init 没有额外前置条件。
            session: unsafe { AVCaptureSession::new() },
            output: unsafe { AVCaptureMovieFileOutput::new() },
            delegate: RecordingDelegate::new(),
            input: None,
            output_attached: false,
            active: false,
        }
    }

    /// 开始录制。
    ///
    /// 顺序：校验配置与权限 → 匹配显示器 → 创建屏幕输入与裁剪 →
    /// 挂载输入/输出 → `startRunning` → `startRecordingToOutputFileURL`。
    /// `startRunning` 会阻塞当前线程，调用方应在后台队列调用本方法。
    pub fn start(&mut self, config: RecordingConfig) -> Result<(), String> {
        if self.active {
            return Err("已经在录制中，请先停止当前录制".to_string());
        }
        // 丢弃上一轮未取走的完成结果，避免新一轮轮询读到旧文件。
        let _ = self.delegate.take_finished();
        if let Some(crop) = config.crop {
            if !valid_crop(crop) {
                return Err(format!(
                    "录屏裁剪区域无效：{crop:?}，宽高至少 1 点且各分量必须是有限值"
                ));
            }
        }
        let output_path = normalize_output_path(&config.output_path)?;
        if !capture::has_permission() {
            return Err("没有屏幕录制权限，请先在系统设置中授权后重试".to_string());
        }
        let available: Vec<u32> = display::active_displays()
            .iter()
            .map(|display| display.display_id)
            .collect();
        let display_id = resolve_display_id(config.display_id, &available).ok_or_else(|| {
            format!(
                "找不到显示器 {}；当前活动显示器：{:?}",
                config.display_id, available
            )
        })?;
        // SAFETY: display_id 已确认在活动显示器列表内，alloc/init 返回 nil 表示系统拒绝该显示器。
        let input = unsafe {
            AVCaptureScreenInput::initWithDisplayID(AVCaptureScreenInput::alloc(), display_id)
        }
        .ok_or_else(|| format!("无法创建显示器 {display_id} 的录屏输入（显示器可能已离线）"))?;
        if let Some((x, y, width, height)) = config.crop {
            // SAFETY: input 是有效的 AVCaptureScreenInput，crop 已通过 valid_crop 校验。
            unsafe {
                input.setCropRect(CGRect::new(CGPoint::new(x, y), CGSize::new(width, height)))
            };
        }
        let path_str = output_path
            .to_str()
            .ok_or_else(|| "录屏输出路径不是有效的 UTF-8，无法生成文件 URL".to_string())?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(path_str));

        // SAFETY: 会话、输出与输入都是本结构持有的有效对象；
        // beginConfiguration 与 commitConfiguration 严格配对（含失败分支）。
        let setup = unsafe {
            self.session.beginConfiguration();
            if let Some(old_input) = self.input.take() {
                self.session.removeInput(&old_input);
            }
            let setup = if !self.session.canAddInput(&input) {
                Err("录屏会话不接受该显示器输入".to_string())
            } else if !self.output_attached && !self.session.canAddOutput(&self.output) {
                Err("录屏会话不接受影片文件输出".to_string())
            } else {
                self.session.addInput(&input);
                if !self.output_attached {
                    self.session.addOutput(&self.output);
                    self.output_attached = true;
                }
                Ok(())
            };
            self.session.commitConfiguration();
            setup
        };
        setup?;

        // SAFETY: 输入与输出已挂载到会话；startRunning 阻塞到会话启动完成或失败，
        // startRecording 的 URL 已由 fileURLWithPath 生成为合法文件 URL。
        unsafe {
            self.session.startRunning();
            self.output.startRecordingToOutputFileURL_recordingDelegate(
                &url,
                ProtocolObject::from_ref(&*self.delegate),
            );
        }
        self.input = Some(input);
        self.active = true;
        Ok(())
    }

    /// 停止录制。
    ///
    /// `stopRecording` 之后文件仍在后台写完，最终结果通过
    /// [`Self::take_finished`] 取回；本方法不等待写完。
    pub fn stop(&mut self) {
        if !self.active {
            return;
        }
        // SAFETY: 只在 start 成功后调用；stopRecording/stopRunning 可在任意线程调用，
        // 但不在 AVFoundation 回调里调用，避免阻塞回调队列。
        unsafe {
            if self.output.isRecording() {
                self.output.stopRecording();
            }
            if self.session.isRunning() {
                self.session.stopRunning();
            }
        }
        self.active = false;
    }

    /// 是否已成功启动且尚未停止或收到完成回调。
    ///
    /// 只反映本结构的启动状态，不查询 AVFoundation；文件是否真正写完以
    /// [`Self::take_finished`] 的结果为准。
    pub fn is_recording(&self) -> bool {
        self.active
    }

    /// 取走录制完成结果；尚未完成时返回 `None`。
    ///
    /// 成功返回输出文件路径，失败返回中文错误；收到结果后录制状态复位。
    pub fn take_finished(&mut self) -> Option<Result<PathBuf, String>> {
        let finished = self.delegate.take_finished();
        if finished.is_some() {
            self.active = false;
        }
        finished
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_crop_requires_finite_minimum_size() {
        // 合法：1 点起步，允许小数与负原点（部分区域在显示器外，交给系统处理）。
        assert!(valid_crop((0.0, 0.0, 1.0, 1.0)));
        assert!(valid_crop((-10.0, -20.5, 1280.0, 720.0)));
        // 宽高小于 1 点不可用。
        assert!(!valid_crop((0.0, 0.0, 0.0, 720.0)));
        assert!(!valid_crop((0.0, 0.0, 1280.0, 0.5)));
        // 任一分量非有限值都拒绝。
        assert!(!valid_crop((f64::NAN, 0.0, 100.0, 100.0)));
        assert!(!valid_crop((0.0, f64::INFINITY, 100.0, 100.0)));
        assert!(!valid_crop((0.0, 0.0, f64::NAN, 100.0)));
        assert!(!valid_crop((0.0, 0.0, 100.0, f64::NEG_INFINITY)));
    }

    #[test]
    fn normalize_output_path_appends_mov_and_rejects_other_extensions() {
        // 缺少扩展名或扩展名为空时补 .mov。
        assert_eq!(
            normalize_output_path(Path::new("capture")).unwrap(),
            PathBuf::from("capture.mov")
        );
        assert_eq!(
            normalize_output_path(Path::new("capture.")).unwrap(),
            PathBuf::from("capture.mov")
        );
        // 已有 .mov（大小写不敏感）保持原样。
        assert_eq!(
            normalize_output_path(Path::new("dir/clip.MOV")).unwrap(),
            PathBuf::from("dir/clip.MOV")
        );
        // 其他扩展名与缺少文件名都拒绝。
        assert!(normalize_output_path(Path::new("clip.mp4")).is_err());
        assert!(normalize_output_path(Path::new("")).is_err());
    }

    #[test]
    fn resolve_display_id_requires_exact_active_match() {
        // 精确命中才返回；不静默回退到其他显示器。
        assert_eq!(resolve_display_id(7, &[1, 7, 9]), Some(7));
        assert_eq!(resolve_display_id(7, &[1, 9]), None);
        assert_eq!(resolve_display_id(7, &[]), None);
        // 0 是 kCGNullDirectDisplay，即使出现在列表里也拒绝。
        assert_eq!(resolve_display_id(0, &[0, 7]), None);
    }
}
