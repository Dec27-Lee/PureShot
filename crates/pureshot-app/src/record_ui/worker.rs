//! 后台区域录屏采集与编码线程模块。
//!
//! 职责边界：
//! - 在独立后台线程中持有可复用 [`RecordingCapturer`]（优先 DXGI 持久复制会话，失败回落 GDI）
//!   与编码器，消除 UI 线程阻塞、每帧 GDI 句柄重建与 240 MB/s 堆内存抖动；
//! - 使用稳定帧间隔节拍器驱动 15/24/30/60 FPS 采样，暂停/恢复无缝续接时间戳；
//! - 停止录制后在后台完成 MP4 尾帧封装或 GIF LZW 写入，通过 `WM_RECORD_FINISHED`
//!   异步通知主控制器弹出非阻塞完成卡片。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pureshot_capture::RecordingCapturer;
use pureshot_core::{CapturedFrame, PhysicalRect};
use pureshot_recorder::audio::AudioLevels;
use pureshot_recorder::{
    AudioSelection, GifRecorder, Mp4Options, Mp4Recorder, RecordConfig, RecordFormat, VideoCodec,
};
use tracing::{error, warn};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_USER};

use crate::config::AppConfig;

use super::hud_render::{draw_hud_onto_frame, HudGlyphCache};
use super::hud_state::InputHudShared;

pub const WM_RECORD_FINISHED: u32 = WM_USER + 206;

/// GIF 支持 15/30FPS；帧差编码下仍设上限控制体积。
const GIF_MAX_FPS: u32 = 30;

/// 录屏落盘完成后的主线程通知载荷（由 `WM_RECORD_FINISHED` 接收并释放）。
#[derive(Default)]
pub struct RecordFinishNotice {
    pub title: String,
    pub subtitle: String,
    pub saved_path: Option<PathBuf>,
    /// 成片时长（毫秒，按采集 pts 累计，不含暂停段）。
    pub duration_ms: u64,
    /// 成片字节数。
    pub bytes: u64,
    /// 实际写入的帧数。
    pub frames: u32,
    /// 因编码落后于采集而被丢弃的帧数。
    pub dropped: u32,
    /// 首帧缩略图（BGRA，`width x height`），供完成卡片直接显示。
    pub thumbnail: Option<(u32, u32, Vec<u8>)>,
}

pub(super) struct WorkerParams {
    pub(super) rect: PhysicalRect,
    pub(super) fps: u32,
    pub(super) delay_secs: u32,
    pub(super) format: RecordFormat,
    pub(super) audio: AudioSelection,
    pub(super) scale: f32,
    pub(super) burn_hud: bool,
    pub(super) hud: Arc<InputHudShared>,
    pub(super) glyphs: Arc<HudGlyphCache>,
    pub(super) controller_hwnd: isize,
}

enum ActiveEncoder {
    Mp4 {
        recorder: Mp4Recorder,
        path: PathBuf,
    },
    Gif {
        recorder: GifRecorder,
        path: PathBuf,
    },
}

impl ActiveEncoder {
    fn frame_count(&self) -> usize {
        match self {
            Self::Mp4 { recorder, .. } => recorder.frame_count(),
            Self::Gif { recorder, .. } => recorder.frame_count(),
        }
    }

    fn set_paused(&self, paused: bool) {
        if let Self::Mp4 { recorder, .. } = self {
            recorder.set_paused(paused);
        }
    }

    fn push_frame(&mut self, frame: &CapturedFrame, delay_ms: u32) {
        match self {
            Self::Mp4 { recorder, .. } => {
                if let Err(err) = recorder.push_frame(frame, delay_ms) {
                    error!("MP4 push_frame error: {err}");
                }
            }
            Self::Gif { recorder, .. } => {
                recorder.push_frame(frame, delay_ms);
            }
        }
    }

    fn levels(&self) -> AudioLevels {
        match self {
            Self::Mp4 { recorder, .. } => recorder.levels(),
            Self::Gif { .. } => AudioLevels::default(),
        }
    }
}

/// 后台录屏线程控制句柄。
pub(super) struct RecorderWorker {
    stop: Arc<AtomicBool>,
    save_on_stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    levels: Arc<Mutex<AudioLevels>>,
    join: Option<JoinHandle<()>>,
}

impl RecorderWorker {
    pub(super) fn spawn(params: WorkerParams) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let save_on_stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let levels = Arc::new(Mutex::new(AudioLevels::default()));

        let stop_t = Arc::clone(&stop);
        let save_t = Arc::clone(&save_on_stop);
        let paused_t = Arc::clone(&paused);
        let levels_t = Arc::clone(&levels);

        let join = thread::Builder::new()
            .name("pureshot-recorder".into())
            .spawn(move || run_worker_loop(params, stop_t, save_t, paused_t, levels_t))
            .ok();

        Self {
            stop,
            save_on_stop,
            paused,
            levels,
            join,
        }
    }

    pub(super) fn set_paused(&self, is_paused: bool) {
        self.paused.store(is_paused, Ordering::Release);
    }

    /// 最近一次编码线程从 MP4 音频采集器读取的峰值/削波；GIF 或未就绪时为默认值。
    pub(super) fn levels(&self) -> AudioLevels {
        self.levels.lock().map(|guard| *guard).unwrap_or_default()
    }

    /// 请求停止并在后台保存成品；立刻返回不阻塞 UI，保存完成后由 `WM_RECORD_FINISHED` 通知主线程。
    pub(super) fn stop_and_save(mut self) {
        self.save_on_stop.store(true, Ordering::Release);
        self.stop.store(true, Ordering::Release);
        let _ = self.join.take();
    }
}

impl Drop for RecorderWorker {
    fn drop(&mut self) {
        // 默认（取消/Esc）不保存成品，直接通知后台线程退出并清理临时文件。
        self.stop.store(true, Ordering::Release);
        let _ = self.join.take();
    }
}

fn build_record_save_path(format: RecordFormat) -> PathBuf {
    let cfg = AppConfig::load();
    let fallback_dir = std::env::var("USERPROFILE").ok().map(|profile| {
        let pics = PathBuf::from(&profile).join("Pictures");
        if pics.is_dir() {
            pics
        } else {
            PathBuf::from(profile)
        }
    });
    build_record_save_path_with(&cfg, format, fallback_dir.as_deref())
}

/// 纯保存路径构造：按「自定义录屏目录 → 截图保存目录 → 兜底目录 → 当前目录」顺序解析目录，
/// 文件名由录屏模板（空则沿用截图模板）展开。
fn build_record_save_path_with(
    cfg: &AppConfig,
    format: RecordFormat,
    fallback_pictures_dir: Option<&Path>,
) -> PathBuf {
    let filename = cfg.format_record_save_name(format.extension());
    let try_dir = |dir: &str| -> Option<PathBuf> {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            return None;
        }
        let path = PathBuf::from(trimmed);
        std::fs::create_dir_all(&path).ok().map(|()| path)
    };
    if !cfg.record_save_dir.trim().is_empty() {
        match try_dir(&cfg.record_save_dir) {
            Some(dir) => return dir.join(&filename),
            None => warn!(
                dir = %cfg.record_save_dir,
                "failed to create record_save_dir, falling back"
            ),
        }
    }
    if let Some(dir) = try_dir(&cfg.save_dir) {
        return dir.join(&filename);
    }
    if let Some(dir) = fallback_pictures_dir {
        return dir.join(&filename);
    }
    PathBuf::from(filename)
}

/// 采集线程投递给编码线程的一帧。`bgra` 的所有权随 job 转移，编码完成后归还采集线程复用，
/// 避免每帧再复制一份 8–33 MB 的像素缓冲。
struct CaptureJob {
    bgra: Vec<u8>,
    captured_at: Instant,
    pts_ms: u32,
}

/// 帧队列容量。1080p 单帧 8.3 MB，4 帧常驻约 33 MB，上限固定以免无界堆积。
const FRAME_QUEUE_CAPACITY: usize = 4;

/// 编码线程所需参数。编码器（含 Media Foundation COM 接口）必须在创建它的线程内使用，
/// 因此这里整体 move 进编码线程。
struct EncodeParams {
    rect: PhysicalRect,
    fps: u32,
    delay_secs: u32,
    format: RecordFormat,
    audio: AudioSelection,
    scale: f32,
    burn_hud: bool,
    hud: Arc<InputHudShared>,
    glyphs: Arc<HudGlyphCache>,
    controller_hwnd: isize,
    levels: Arc<Mutex<AudioLevels>>,
}

/// 从应用配置构造 MP4 编码选项（录屏编码设置持久化在 `record_*` 字段中）。
fn mp4_options_from_config(cfg: &AppConfig) -> Mp4Options {
    Mp4Options::from_config_values(
        &cfg.record_codec,
        cfg.record_hardware_encode,
        &cfg.record_quality,
        cfg.record_max_size,
        &cfg.record_encoding_preset,
    )
}

fn build_encoder(params: &EncodeParams) -> ActiveEncoder {
    match params.format {
        RecordFormat::Mp4 => {
            let cfg = AppConfig::load();
            let options = mp4_options_from_config(&cfg);
            let path = build_record_save_path(RecordFormat::Mp4);
            let mut created = Mp4Recorder::create_with_options(
                &path,
                params.rect.width,
                params.rect.height,
                params.fps,
                &params.audio,
                &options,
            );
            // H.265 初始化失败（无 HEVC MFT / 硬件不支持）时自动回退 H.264 重试。
            if let Err(err) = &created {
                if options.codec == VideoCodec::H265 {
                    warn!(
                        error = %err,
                        "H.265 encoder init failed, falling back to H.264"
                    );
                    let fallback = Mp4Options {
                        codec: VideoCodec::H264,
                        ..options
                    };
                    created = Mp4Recorder::create_with_options(
                        &path,
                        params.rect.width,
                        params.rect.height,
                        params.fps,
                        &params.audio,
                        &fallback,
                    );
                }
            }
            match created {
                Ok(recorder) => ActiveEncoder::Mp4 { recorder, path },
                Err(err) => {
                    error!("MP4 recorder init failed, falling back to GIF: {err}");
                    let gif_fps = params.fps.min(GIF_MAX_FPS);
                    let config = RecordConfig {
                        fps: gif_fps,
                        delay_secs: params.delay_secs,
                        max_frames: (gif_fps as usize) * 60,
                    };
                    ActiveEncoder::Gif {
                        recorder: GifRecorder::new(params.rect.width, params.rect.height, config),
                        path: build_record_save_path(RecordFormat::Gif),
                    }
                }
            }
        }
        RecordFormat::Gif => {
            let config = RecordConfig {
                fps: params.fps,
                delay_secs: params.delay_secs,
                max_frames: (params.fps as usize) * 60,
            };
            ActiveEncoder::Gif {
                recorder: GifRecorder::new(params.rect.width, params.rect.height, config),
                path: build_record_save_path(RecordFormat::Gif),
            }
        }
    }
}

/// 编码线程：消费采集线程投递的帧，完成 HUD 烧录、色彩转换与封装。
///
/// 停顿只影响本线程，不会拖慢采集节奏；队列满时采集侧丢帧并计数（见 `run_worker_loop`）。
fn run_encode_loop(
    params: EncodeParams,
    job_rx: Receiver<CaptureJob>,
    free_tx: Sender<Vec<u8>>,
    ready_tx: Sender<()>,
    save_on_stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    dropped: Arc<AtomicU32>,
) {
    let mut encoder = build_encoder(&params);
    let _ = ready_tx.send(());

    let mut last_pts = 0u32;
    let mut frames = 0u32;
    let mut thumbnail: Option<(u32, u32, Vec<u8>)> = None;
    let mut was_paused = paused.load(Ordering::Acquire);
    encoder.set_paused(was_paused);

    loop {
        let now_paused = paused.load(Ordering::Acquire);
        if now_paused != was_paused {
            encoder.set_paused(now_paused);
            was_paused = now_paused;
        }

        match job_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(job) => {
                let duration_ms = job.pts_ms.saturating_sub(last_pts).max(10);
                last_pts = job.pts_ms;
                let mut frame = CapturedFrame {
                    bounds: params.rect,
                    bgra: job.bgra,
                };
                if params.burn_hud && params.hud.is_active() {
                    let snap = params.hud.snapshot(job.captured_at);
                    draw_hud_onto_frame(
                        &mut frame,
                        &snap,
                        &params.glyphs,
                        params.scale,
                        job.captured_at,
                    );
                }
                if thumbnail.is_none() {
                    thumbnail = Some((
                        THUMB_W,
                        THUMB_H,
                        downscale_bgra(
                            &frame.bgra,
                            frame.width(),
                            frame.height(),
                            THUMB_W,
                            THUMB_H,
                        ),
                    ));
                }
                encoder.push_frame(&frame, duration_ms);
                let levels = encoder.levels();
                if let Ok(mut shared) = params.levels.lock() {
                    *shared = levels;
                }
                frames += 1;
                // 归还像素缓冲给采集线程复用；接收端已关闭说明录制结束，忽略即可。
                let _ = free_tx.send(frame.bgra);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    warn!(frames, "encoder thread drained");
    finalize_encoder(
        encoder,
        save_on_stop.load(Ordering::Acquire),
        params.controller_hwnd,
        last_pts as u64,
        dropped.load(Ordering::Relaxed),
        thumbnail,
    );
}

/// 完成卡片缩略图尺寸（16:9），与卡片顶部的显示区域同比例。
const THUMB_W: u32 = 320;
const THUMB_H: u32 = 180;

/// 最近邻下采样首帧，生成卡片缩略图。只做一次，开销可忽略。
fn downscale_bgra(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    let mut out = vec![0u8; dw * dh * 4];
    if sw == 0 || sh == 0 {
        return out;
    }
    for y in 0..dh {
        let sy = (y * sh / dh).min(sh - 1);
        for x in 0..dw {
            let sx = (x * sw / dw).min(sw - 1);
            let si = (sy * sw + sx) * 4;
            let di = (y * dw + x) * 4;
            if si + 4 <= src.len() {
                out[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
    }
    out
}

fn run_worker_loop(
    params: WorkerParams,
    stop: Arc<AtomicBool>,
    save_on_stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    levels: Arc<Mutex<AudioLevels>>,
) {
    let mut capturer = match RecordingCapturer::new(params.rect) {
        Ok(c) => c,
        Err(err) => {
            error!("failed to create recording capturer: {err}");
            post_notice(
                params.controller_hwnd,
                RecordFinishNotice {
                    title: "录屏初始化失败".into(),
                    subtitle: format!("{err}"),
                    saved_path: None,
                    ..Default::default()
                },
            );
            return;
        }
    };
    warn!(
        backend = capturer.backend(),
        outputs = capturer.output_count(),
        "recording capture backend selected"
    );

    let frame_bytes = params.rect.width as usize * params.rect.height as usize * 4;
    let (job_tx, job_rx) = mpsc::sync_channel::<CaptureJob>(FRAME_QUEUE_CAPACITY);
    let (free_tx, free_rx) = mpsc::channel::<Vec<u8>>();
    let (ready_tx, ready_rx) = mpsc::channel::<()>();

    let encode_params = EncodeParams {
        rect: params.rect,
        fps: params.fps,
        delay_secs: params.delay_secs,
        format: params.format,
        audio: params.audio,
        scale: params.scale,
        burn_hud: params.burn_hud,
        hud: Arc::clone(&params.hud),
        glyphs: Arc::clone(&params.glyphs),
        controller_hwnd: params.controller_hwnd,
        levels,
    };
    let dropped_frames = Arc::new(AtomicU32::new(0));
    let encoder_save = Arc::clone(&save_on_stop);
    let encoder_paused = Arc::clone(&paused);
    let encoder_dropped = Arc::clone(&dropped_frames);
    let encoder_thread = thread::Builder::new()
        .name("pureshot-encoder".into())
        .spawn(move || {
            run_encode_loop(
                encode_params,
                job_rx,
                free_tx,
                ready_tx,
                encoder_save,
                encoder_paused,
                encoder_dropped,
            );
        })
        .ok();

    // Media Foundation 初始化约百毫秒；先等编码器就绪，避免开头几帧撞进空队列后被丢弃。
    let _ = ready_rx.recv_timeout(Duration::from_secs(3));

    // GIF 没有帧间压缩：采集节拍按格式压上限，MP4 仍用用户选的帧率。
    let effective_fps = match params.format {
        RecordFormat::Gif => params.fps.clamp(5, GIF_MAX_FPS),
        RecordFormat::Mp4 => params.fps.clamp(5, 60),
    };
    let frame_interval = Duration::from_secs_f64(1.0 / effective_fps as f64);
    let mut frame = CapturedFrame {
        bounds: params.rect,
        bgra: vec![0u8; frame_bytes],
    };
    let mut was_paused = false;
    let mut last_frame_at: Option<Instant> = None;
    let mut next_deadline = Instant::now();
    let mut stale_frames = 0u32;
    let mut sent_frames = 0u32;
    let mut pts_ms = 0u32;

    while !stop.load(Ordering::Acquire) {
        let now_paused = paused.load(Ordering::Acquire);
        if now_paused != was_paused {
            was_paused = now_paused;
            if !now_paused {
                let now = Instant::now();
                last_frame_at = Some(now);
                next_deadline = now;
            }
        }

        if now_paused {
            thread::sleep(Duration::from_millis(20));
            continue;
        }

        let now = Instant::now();
        if now < next_deadline {
            let remain = next_deadline - now;
            thread::sleep(remain.min(Duration::from_millis(12)));
            continue;
        }

        match capturer.capture_into(&mut frame, true) {
            Ok(true) => {
                let captured_at = Instant::now();
                // 时间戳只在真正产出帧时推进；静默期时长由下一帧的 duration 覆盖，
                // 避免成片在静止段被压缩成等长的假帧。
                let delay_ms = last_frame_at
                    .map(|t| captured_at.saturating_duration_since(t).as_millis() as u32)
                    .unwrap_or((1000 / effective_fps.max(1)).max(16));
                last_frame_at = Some(captured_at);
                pts_ms = pts_ms.saturating_add(delay_ms);

                let bgra = std::mem::take(&mut frame.bgra);
                let job = CaptureJob {
                    bgra,
                    captured_at,
                    pts_ms,
                };
                match job_tx.try_send(job) {
                    Ok(()) => sent_frames += 1,
                    Err(TrySendError::Full(job)) => {
                        // 编码落后于采集：丢弃当前帧并计数，绝不阻塞采集线程。
                        dropped_frames.fetch_add(1, Ordering::Relaxed);
                        frame.bgra = job.bgra;
                    }
                    Err(TrySendError::Disconnected(_)) => break,
                }
                if frame.bgra.is_empty() {
                    frame.bgra = free_rx
                        .try_recv()
                        .unwrap_or_else(|_| vec![0u8; frame_bytes]);
                }
            }
            Ok(false) => {
                // 桌面无变化：DXGI 不产生新帧，保留上一帧内容，不推进时间戳。
                stale_frames += 1;
            }
            Err(err) => {
                error!("capture failed: {err}");
                stale_frames += 1;
            }
        }

        next_deadline += frame_interval;
        let after = Instant::now();
        if next_deadline + frame_interval < after {
            // 若采集偶发滞后超过 1 帧，丢弃追赶债务防止后续连续爆帧
            next_deadline = after;
        }
    }

    drop(job_tx);
    // WARN 级：release 只编译 warn/error，录制帧率与丢帧是排查掉帧的关键数据。
    warn!(
        sent = sent_frames,
        dropped = dropped_frames.load(Ordering::Relaxed),
        stale = stale_frames,
        backend = capturer.backend(),
        "recording capture loop stopped"
    );
    if let Some(handle) = encoder_thread {
        let _ = handle.join();
    }
}

fn finalize_encoder(
    encoder: ActiveEncoder,
    should_save: bool,
    controller_hwnd: isize,
    duration_ms: u64,
    dropped: u32,
    thumbnail: Option<(u32, u32, Vec<u8>)>,
) {
    let frames = encoder.frame_count();
    if !should_save || frames == 0 {
        if let ActiveEncoder::Mp4 { recorder, path } = encoder {
            drop(recorder);
            let _ = std::fs::remove_file(path);
        }
        return;
    }

    match encoder {
        ActiveEncoder::Mp4 { recorder, path } => {
            let has_audio = recorder.has_audio();
            match recorder.finish() {
                Ok(()) => {
                    warn!(?path, frames, has_audio, "saved MP4 recording");
                    let audio_hint = if has_audio { "（含音频）" } else { "" };
                    let file_name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    post_notice(
                        controller_hwnd,
                        RecordFinishNotice {
                            title: format!("MP4 录屏已保存{audio_hint}"),
                            subtitle: format!("共 {frames} 帧 · 点击查看 {file_name}"),
                            saved_path: Some(path),
                            duration_ms,
                            bytes,
                            frames: frames as u32,
                            dropped,
                            thumbnail,
                        },
                    );
                }
                Err(err) => {
                    error!("failed to finalize MP4: {err}");
                    post_notice(
                        controller_hwnd,
                        RecordFinishNotice {
                            title: "MP4 录屏保存失败".into(),
                            subtitle: format!("{err}"),
                            saved_path: None,
                            ..Default::default()
                        },
                    );
                }
            }
        }
        ActiveEncoder::Gif { recorder, path } => match recorder.save_gif(&path) {
            Ok(()) => {
                warn!(?path, frames, "saved GIF recording");
                let file_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                post_notice(
                    controller_hwnd,
                    RecordFinishNotice {
                        title: "GIF 录屏已保存".into(),
                        subtitle: format!("共 {frames} 帧 · 点击查看 {file_name}"),
                        saved_path: Some(path),
                        duration_ms,
                        bytes,
                        frames: frames as u32,
                        dropped,
                        thumbnail,
                    },
                );
            }
            Err(err) => {
                error!("failed to save GIF: {err}");
                post_notice(
                    controller_hwnd,
                    RecordFinishNotice {
                        title: "GIF 录屏保存失败".into(),
                        subtitle: format!("{err}"),
                        saved_path: None,
                        ..Default::default()
                    },
                );
            }
        },
    }
}

fn post_notice(controller_hwnd: isize, notice: RecordFinishNotice) {
    if controller_hwnd == 0 {
        return;
    }
    let payload = Box::into_raw(Box::new(notice));
    unsafe {
        let _ = PostMessageW(
            HWND(controller_hwnd as *mut _),
            WM_RECORD_FINISHED,
            WPARAM(0),
            LPARAM(payload as isize),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pureshot_recorder::AudioSource;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp")
            .join(format!(
                "pureshot_record_save_{tag}_{}_{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn config_in(base: &Path) -> AppConfig {
        AppConfig {
            save_dir: base.join("pictures").to_string_lossy().into_owned(),
            file_prefix: "Shot".into(),
            save_name_format: "{prefix}_{datetime}".into(),
            ..Default::default()
        }
    }

    #[test]
    fn record_save_path_uses_and_creates_custom_record_dir() {
        let base = temp_dir("custom");
        let custom = base.join("records").join("nested");
        let mut cfg = config_in(&base);
        cfg.record_save_dir = custom.to_string_lossy().into_owned();

        let path = build_record_save_path_with(&cfg, RecordFormat::Mp4, Some(base.as_path()));
        assert_eq!(path.parent(), Some(custom.as_path()));
        assert!(custom.is_dir(), "自定义录屏目录应自动创建");
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("Shot_"), "实际：{name}");
        assert!(name.ends_with(".mp4"), "实际：{name}");
        assert!(!name.contains('{'), "模板占位符必须展开：{name}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn record_save_path_falls_back_to_save_dir_when_custom_dir_fails() {
        let base = temp_dir("fallback");
        let blocker = base.join("blocker");
        fs::write(&blocker, b"not a directory").unwrap();
        let fallback_shots = base.join("shots");
        let mut cfg = config_in(&base);
        cfg.record_save_dir = blocker.join("records").to_string_lossy().into_owned();
        cfg.save_dir = fallback_shots.to_string_lossy().into_owned();

        let path = build_record_save_path_with(&cfg, RecordFormat::Gif, Some(base.as_path()));
        assert_eq!(path.parent(), Some(fallback_shots.as_path()));
        assert!(fallback_shots.is_dir(), "回退到 save_dir 时应创建目录");
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(name.ends_with(".gif"), "实际：{name}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn record_save_path_falls_back_to_pictures_when_both_dirs_unusable() {
        let base = temp_dir("pictures");
        let pictures = base.join("Pictures");
        fs::create_dir_all(&pictures).unwrap();
        let mut cfg = config_in(&base);
        cfg.save_dir.clear();
        cfg.record_name_template = "{prefix}_录像".into();

        let path = build_record_save_path_with(&cfg, RecordFormat::Mp4, Some(pictures.as_path()));
        assert_eq!(path.parent(), Some(pictures.as_path()));
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("Shot_录像"), "实际：{name}");
        assert!(name.ends_with(".mp4"), "实际：{name}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn empty_record_template_inherits_save_name_format() {
        let base = temp_dir("inherit");
        let mut cfg = config_in(&base);
        cfg.save_dir.clear();
        cfg.save_name_format = "MyShot_{prefix}_{date}".into();
        cfg.record_name_template = "   ".into();

        let mp4 = build_record_save_path_with(&cfg, RecordFormat::Mp4, Some(base.as_path()));
        assert_eq!(mp4.parent(), Some(base.as_path()));
        let mp4_name = mp4.file_name().unwrap().to_string_lossy();
        assert!(mp4_name.starts_with("MyShot_Shot_"), "实际：{mp4_name}");
        assert!(mp4_name.ends_with(".mp4"), "实际：{mp4_name}");

        // 旧版 save_name_format = "timestamp" 在录屏模板为空时同样兼容展开。
        cfg.save_name_format = "timestamp".into();
        let gif = build_record_save_path_with(&cfg, RecordFormat::Gif, Some(base.as_path()));
        let gif_name = gif.file_name().unwrap().to_string_lossy();
        let stem = gif_name.strip_suffix(".gif").expect("gif 扩展名");
        let stamp = stem.strip_prefix("Shot_").expect("前缀应展开");
        assert!(
            !stamp.is_empty() && stamp.chars().all(|c| c.is_ascii_digit()),
            "实际：{gif_name}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn custom_record_name_template_applies_mp4_and_gif_extensions() {
        let base = temp_dir("template");
        let mut cfg = config_in(&base);
        cfg.save_dir.clear();
        cfg.save_name_format = "Shot_{timestamp}".into();
        cfg.record_name_template = "{prefix}_录像".into();

        let mp4 = build_record_save_path_with(&cfg, RecordFormat::Mp4, Some(base.as_path()));
        assert_eq!(
            mp4.file_name().and_then(|name| name.to_str()),
            Some("Shot_录像.mp4")
        );
        let gif = build_record_save_path_with(&cfg, RecordFormat::Gif, Some(base.as_path()));
        assert_eq!(
            gif.file_name().and_then(|name| name.to_str()),
            Some("Shot_录像.gif")
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn default_gain_and_audio_selection_are_zero_db() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.record_audio_gain_system, 0);
        assert_eq!(cfg.record_audio_gain_mic, 0);
        assert!(cfg.record_save_dir.is_empty());
        assert!(cfg.record_name_template.is_empty());

        let selection = AudioSelection::default();
        assert_eq!(selection.system_gain_db, 0.0);
        assert_eq!(selection.mic_gain_db, 0.0);
        let both = AudioSelection::new(AudioSource::Both).with_gains(-6.0, 6.0);
        assert_eq!(both.system_gain_db, -6.0);
        assert_eq!(both.mic_gain_db, 6.0);
    }

    #[test]
    fn mp4_options_are_built_from_record_config_fields() {
        let defaults = mp4_options_from_config(&AppConfig::default());
        assert_eq!(defaults.codec, VideoCodec::H264);
        assert!(defaults.hardware);
        assert_eq!(defaults.quality, pureshot_recorder::EncodeQuality::Balanced);
        assert_eq!(defaults.max_size, 0);
        assert_eq!(defaults.preset, pureshot_recorder::EncodingPreset::Balanced);

        let cfg = AppConfig {
            record_codec: "h265".into(),
            record_hardware_encode: false,
            record_quality: "high".into(),
            record_max_size: 1920,
            record_encoding_preset: "speed".into(),
            ..AppConfig::default()
        };
        let options = mp4_options_from_config(&cfg);
        assert_eq!(options.codec, VideoCodec::H265);
        assert!(!options.hardware);
        assert_eq!(options.quality, pureshot_recorder::EncodeQuality::High);
        assert_eq!(options.max_size, 1920);
        assert_eq!(options.preset, pureshot_recorder::EncodingPreset::Speed);
    }
}
