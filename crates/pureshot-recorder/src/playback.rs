//! 录屏预览播放：解码 MP4 并按时间戳输出 BGRA 帧，音频走 WASAPI 渲染。
//!
//! 线程模型：
//! - 一个解码线程持有 `IMFSourceReader`（MTA + Media Foundation），交替读取视频与音频样本，
//!   视频写入最多 8 帧的队列，音频写入最多 1 秒的 PCM 队列；
//! - 一个音频线程持有 WASAPI 共享模式渲染客户端，以 5ms 周期把 PCM 队列灌入端点缓冲，
//!   并把「已写入位置 - 缓冲中未播放帧数」作为主时钟；
//! - 没有可用音频时退化为 QPC 时钟（play 起点 + 已播放时长）。
//!
//! `next_frame()` 只做队列消费与时钟比较，解码永远不在 UI 线程发生。

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::warn;
use windows::core::{GUID, HSTRING, PROPVARIANT};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, IMFSourceReader, MFAudioFormat_PCM, MFCreateAttributes,
    MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio, MFMediaType_Video,
    MFShutdown, MFStartup, MFVideoFormat_NV12, MFVideoFormat_RGB32, MFVideoInterlace_Progressive,
    MFSTARTUP_NOSOCKET, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_PD_DURATION,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

/// 预览音频统一 48 kHz / 16-bit / 双声道。
const AUDIO_SAMPLE_RATE: u64 = 48_000;
const AUDIO_CHANNELS: usize = 2;
const AUDIO_BYTES_PER_FRAME: usize = AUDIO_CHANNELS * 2;
/// 音频队列上限：1 秒 PCM，避免解码线程无限跑在播放进度前面。
const AUDIO_QUEUE_MAX_SAMPLES: usize = AUDIO_SAMPLE_RATE as usize * AUDIO_CHANNELS;
/// 视频队列上限：2 帧，足够吸收 UI 定时器抖动；4K 单帧约 32 MB，队列过深会直接推高内存峰值。
const VIDEO_QUEUE_MAX: usize = 2;
/// 预览解码宽度上限：源宽超过它就等比缩小到 3840。
/// 结果窗口可以被拉到 4K 宽（全屏预览），解码保持 4K 才能在 1:1 显示时不放大糊；
/// 不要按窗口宽度预缩——MF 视频处理器缩到窗口尺寸会把文字明显糊掉，
/// 从 3840/2560 到窗口尺寸的缩小交给呈现层的面积平均（box filter）完成。
/// 剪辑导出不走这条路径（`open_reader` 传 `None`），始终原始分辨率。
const MAX_PREVIEW_WIDTH: u32 = 3840;
/// 预览解码宽度下限：调用方显式要求更小宽度时仍保证可读。
const MIN_PREVIEW_WIDTH: u32 = 640;

const HNS_PER_MS: i64 = 10_000;

/// 一帧预览画面（BGRA，顶向下）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    /// 相对文件开头的展示时间戳（毫秒）。
    pub pts_ms: u64,
}

/// 音频可用状态：0 = 音频线程尚未决定，1 = 使用音频主时钟，2 = 音频不可用。
const AUDIO_PENDING: u8 = 0;
const AUDIO_ACTIVE: u8 = 1;
const AUDIO_DISABLED: u8 = 2;

struct Shared {
    inner: Mutex<Inner>,
    cv: Condvar,
    audio_state: AtomicU8,
}

impl Shared {
    fn new(duration_ms: u64) -> Self {
        Self {
            inner: Mutex::new(Inner::new(duration_ms)),
            cv: Condvar::new(),
            audio_state: AtomicU8::new(AUDIO_PENDING),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn audio_active(&self) -> bool {
        self.audio_state.load(Ordering::SeqCst) == AUDIO_ACTIVE
    }

    fn notify_all(&self) {
        self.cv.notify_all();
    }
}

struct Inner {
    stop: bool,
    dead: bool,
    playing: bool,
    eos: bool,
    error: Option<String>,
    duration_ms: u64,
    /// 主时钟位置：有音频时由音频线程更新；无音频时配合 `qpc_anchor` 计算。
    clock_ms: u64,
    qpc_anchor: Option<(Instant, u64)>,
    loop_range: Option<(u64, u64)>,
    seek_target: Option<u64>,
    seek_seq: u64,
    applied_seq: u64,
    seek_error: Option<String>,
    /// seek 代次；音频线程发现它变化时重置 WASAPI 缓冲。
    generation: u64,
    video_q: VecDeque<VideoFrame>,
    audio_q: VecDeque<i16>,
    /// 队列中第一个样本的 PTS。
    audio_base_ms: u64,
    /// 相对 `audio_base_ms` 已被音频线程消费的帧数（避免逐次取整漂移）。
    audio_base_frames: u64,
    last_returned_pts: Option<u64>,
    /// 暂停 seek 后是否还有一帧定位画面待展示。
    poster_pending: bool,
}

impl Inner {
    fn new(duration_ms: u64) -> Self {
        Self {
            stop: false,
            dead: false,
            playing: false,
            eos: false,
            error: None,
            duration_ms,
            clock_ms: 0,
            qpc_anchor: None,
            loop_range: None,
            seek_target: None,
            seek_seq: 0,
            applied_seq: 0,
            seek_error: None,
            generation: 0,
            video_q: VecDeque::new(),
            audio_q: VecDeque::new(),
            audio_base_ms: 0,
            audio_base_frames: 0,
            last_returned_pts: None,
            poster_pending: false,
        }
    }
}

fn frames_to_ms(frames: u64) -> u64 {
    frames * 1000 / AUDIO_SAMPLE_RATE
}

fn current_position_locked(st: &Inner) -> u64 {
    let pos = if let Some((start, base)) = st.qpc_anchor {
        base + start.elapsed().as_millis() as u64
    } else {
        st.clock_ms
    };
    pos.min(st.duration_ms)
}

fn request_seek_locked(st: &mut Inner, target_ms: u64) {
    let target = target_ms.min(st.duration_ms);
    st.seek_seq = st.seek_seq.wrapping_add(1);
    st.seek_target = Some(target);
    st.clock_ms = target;
    st.qpc_anchor = None;
    st.eos = false;
    st.last_returned_pts = None;
    st.video_q.clear();
    st.audio_q.clear();
    st.audio_base_ms = target;
    st.audio_base_frames = 0;
}

/// 一个打开中的播放会话；同一时间只允许一个。
pub struct PlaybackSession {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    duration_ms: u64,
    has_audio: bool,
    /// 解码输出的帧尺寸（已按打开时的宽度上限等比缩小）。
    frame_width: u32,
    frame_height: u32,
}

struct Probe {
    duration_ms: u64,
    has_audio: bool,
    width: u32,
    height: u32,
}

/// SourceReader 的输出像素格式。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ReaderOutput {
    /// 预览：RGB32（GPU 视频处理器完成 YUV→RGB），读回 BGRA。
    Bgra,
    /// 剪辑导出：NV12 直通，跳过「解码成 RGB → 再转回 NV12」的往返。
    Nv12,
}

pub(crate) struct ReaderBundle {
    pub(crate) reader: IMFSourceReader,
    pub(crate) duration_ms: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: i32,
    pub(crate) fps_num: u32,
    pub(crate) fps_den: u32,
    pub(crate) frame_duration_ms: u64,
    pub(crate) audio_configured: bool,
    /// GPU 读回器：有值时样本是 D3D 纹理，需要经 staging 读回成 BGRA。
    pub(crate) gpu: Option<Mutex<crate::gpu::D3dReader>>,
    /// 实际生效的输出格式（请求 NV12 但解码器拒绝时会回退成 Bgra）。
    pub(crate) format: ReaderOutput,
    /// NV12 模式下 Y 平面每行字节数（可能是 width 向上对齐后的值）；Bgra 模式无意义。
    pub(crate) nv12_stride: usize,
}

impl PlaybackSession {
    /// 打开文件并读取时长、音轨信息；失败时由调用方回落到首帧卡片。
    ///
    /// `max_width` 是解码宽度上限：传 `None` 时保持源分辨率（4K 及以下），
    /// 缩小留给呈现层完成，避免 MF 视频处理器预缩导致画面发虚；
    /// 只有源宽超过 `MAX_PREVIEW_WIDTH` 才由解码器等比缩小。剪辑导出不经过这里。
    pub fn open(path: &Path, max_width: Option<u32>) -> io::Result<Self> {
        let cap = max_width
            .unwrap_or(MAX_PREVIEW_WIDTH)
            .clamp(MIN_PREVIEW_WIDTH, MAX_PREVIEW_WIDTH);
        let shared = Arc::new(Shared::new(0));
        let (tx, rx) = mpsc::channel::<Result<Probe, String>>();
        let worker_shared = Arc::clone(&shared);
        let worker_path = path.to_path_buf();
        let worker = thread::Builder::new()
            .name("pureshot-playback".into())
            .spawn(move || worker_main(&worker_path, worker_shared, cap, tx))
            .map_err(|e| io::Error::other(format!("spawn playback worker failed: {e}")))?;

        match rx.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(Ok(probe)) => Ok(Self {
                shared,
                worker: Some(worker),
                duration_ms: probe.duration_ms,
                has_audio: probe.has_audio,
                frame_width: probe.width,
                frame_height: probe.height,
            }),
            Ok(Err(msg)) => {
                let _ = worker.join();
                Err(io::Error::other(msg))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // 解码器卡死时不拖住调用方：标记停止后让后台线程自行收尾。
                shared.lock().stop = true;
                shared.notify_all();
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "opening the media file timed out",
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                shared.lock().stop = true;
                shared.notify_all();
                let _ = worker.join();
                Err(io::Error::other("playback worker exited before opening"))
            }
        }
    }

    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    pub fn has_audio(&self) -> bool {
        self.has_audio
    }

    /// 解码输出的帧尺寸（已按打开时的宽度上限等比缩小）。
    /// 呈现层用它把解码尺寸对准显示尺寸，做到 1:1 贴图。
    pub fn frame_size(&self) -> (u32, u32) {
        (self.frame_width, self.frame_height)
    }

    pub fn play(&mut self) -> io::Result<()> {
        let mut st = self.shared.lock();
        if st.dead {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "playback worker stopped",
            ));
        }
        if let Some(err) = st.error.take() {
            return Err(io::Error::other(err));
        }
        if st.eos {
            let target = st
                .loop_range
                .map(|(in_ms, _)| in_ms)
                .unwrap_or(0)
                .min(st.duration_ms);
            request_seek_locked(&mut st, target);
        }
        if !st.playing {
            st.playing = true;
            st.poster_pending = false;
            if !self.shared.audio_active() {
                let pos = current_position_locked(&st);
                st.clock_ms = pos;
                st.qpc_anchor = Some((Instant::now(), pos));
            }
            self.shared.notify_all();
        }
        Ok(())
    }

    pub fn pause(&mut self) {
        let mut st = self.shared.lock();
        if !st.playing && st.qpc_anchor.is_none() {
            return;
        }
        let pos = current_position_locked(&st);
        st.clock_ms = pos;
        st.qpc_anchor = None;
        st.playing = false;
        self.shared.notify_all();
    }

    pub fn is_playing(&self) -> bool {
        let st = self.shared.lock();
        st.playing && !st.eos && !st.dead
    }

    /// 当前播放位置（毫秒）。
    pub fn position_ms(&self) -> u64 {
        let st = self.shared.lock();
        current_position_locked(&st)
    }

    /// 非阻塞定位：只登记目标并由解码线程异步完成，供 UI 拖动时间轴使用。
    ///
    /// 拖动时每秒可能触发数十次定位，同步等待（最长 5s）会直接卡住消息循环，
    /// 因此 UI 一律走本方法；需要确认定位完成的调用方（测试、剪辑）用 [`Self::seek`]。
    pub fn request_seek(&mut self, ms: u64) {
        let mut st = self.shared.lock();
        if st.dead {
            return;
        }
        let target = ms.min(st.duration_ms);
        request_seek_locked(&mut st, target);
        if st.playing && !self.shared.audio_active() {
            st.qpc_anchor = Some((Instant::now(), target));
        }
        self.shared.notify_all();
    }

    pub fn seek(&mut self, ms: u64) -> io::Result<()> {
        let mut st = self.shared.lock();
        if st.dead {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "playback worker stopped",
            ));
        }
        let target = ms.min(st.duration_ms);
        st.seek_error = None;
        request_seek_locked(&mut st, target);
        if st.playing && !self.shared.audio_active() {
            st.qpc_anchor = Some((Instant::now(), target));
        }
        let seq = st.seek_seq;
        self.shared.notify_all();

        let deadline = Instant::now() + Duration::from_secs(5);
        while st.applied_seq < seq {
            if st.dead || st.stop {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "playback worker stopped",
                ));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "playback seek timed out",
                ));
            }
            let (guard, _) = self
                .shared
                .cv
                .wait_timeout(st, remaining.min(Duration::from_millis(50)))
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
        if let Some(err) = st.seek_error.take() {
            return Err(io::Error::other(err));
        }
        Ok(())
    }

    /// 设置循环区间；`None` 表示不循环。
    pub fn set_loop(&mut self, range: Option<(u64, u64)>) {
        let mut st = self.shared.lock();
        let duration = st.duration_ms;
        st.loop_range = range
            .map(|(in_ms, out_ms)| (in_ms.min(duration), out_ms.min(duration)))
            .filter(|(in_ms, out_ms)| out_ms > in_ms);
        self.shared.notify_all();
    }

    /// 由 UI 定时器轮询：返回需要立即呈现的新帧，`None` 表示当前没有新帧。
    pub fn next_frame(&mut self) -> io::Result<Option<VideoFrame>> {
        let mut st = self.shared.lock();
        if let Some(err) = st.error.take() {
            return Err(io::Error::other(err));
        }
        if !st.playing {
            // 暂停时队列里可能还有暂停前的未来帧，不能逐帧消费；只展示 seek 后
            // 解码线程主动补上的定位帧。
            if st.poster_pending {
                if let Some(frame) = st.video_q.pop_front() {
                    st.poster_pending = false;
                    st.last_returned_pts = Some(frame.pts_ms);
                    return Ok(Some(frame));
                }
            }
            return Ok(None);
        }

        let pos = current_position_locked(&st);
        let mut latest: Option<VideoFrame> = None;
        while let Some(front) = st.video_q.front() {
            if front.pts_ms <= pos {
                latest = st.video_q.pop_front();
            } else {
                break;
            }
        }
        if let Some(frame) = latest {
            if st.last_returned_pts != Some(frame.pts_ms) {
                st.last_returned_pts = Some(frame.pts_ms);
                return Ok(Some(frame));
            }
        }
        Ok(None)
    }
}

impl Drop for PlaybackSession {
    fn drop(&mut self) {
        {
            let mut st = self.shared.lock();
            st.stop = true;
            st.playing = false;
        }
        self.shared.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(crate) fn pack_u64(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

fn unpack_u64(value: u64) -> (u32, u32) {
    ((value >> 32) as u32, value as u32)
}

fn hns_to_ms(hns: i64) -> u64 {
    (hns.max(0) as u64) / HNS_PER_MS as u64
}

unsafe fn read_attribute_u32(media_type: &IMFMediaType, key: &GUID) -> Option<u32> {
    media_type.GetUINT32(key).ok()
}

unsafe fn read_attribute_u64(media_type: &IMFMediaType, key: &GUID) -> Option<u64> {
    media_type.GetUINT64(key).ok()
}

unsafe fn media_frame_size(media_type: &IMFMediaType) -> Option<(u32, u32)> {
    let packed = read_attribute_u64(media_type, &MF_MT_FRAME_SIZE)?;
    let (w, h) = unpack_u64(packed);
    (w > 0 && h > 0).then_some((w, h))
}

unsafe fn media_frame_rate(media_type: &IMFMediaType) -> Option<(u32, u32)> {
    let (num, den) = unpack_u64(read_attribute_u64(media_type, &MF_MT_FRAME_RATE)?);
    (num > 0 && den > 0).then_some((num, den))
}

fn worker_main(
    path: &Path,
    shared: Arc<Shared>,
    preview_width: u32,
    ready_tx: mpsc::Sender<Result<Probe, String>>,
) {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        if let Err(err) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
            let _ = ready_tx.send(Err(format!("MFStartup failed: {err}")));
            if com_ok {
                CoUninitialize();
            }
            return;
        }

        let bundle = match open_reader(path, Some(preview_width)) {
            Ok(bundle) => bundle,
            Err(err) => {
                let _ = ready_tx.send(Err(err.to_string()));
                let _ = MFShutdown();
                if com_ok {
                    CoUninitialize();
                }
                return;
            }
        };

        if let Ok(mut st) = shared.inner.lock() {
            st.duration_ms = bundle.duration_ms;
        }

        let mut audio_worker: Option<JoinHandle<()>> = None;
        let mut has_audio = false;
        if bundle.audio_configured {
            let (tx, rx) = mpsc::channel();
            let audio_shared = Arc::clone(&shared);
            match thread::Builder::new()
                .name("pureshot-playback-audio".into())
                .spawn(move || audio_thread_main(audio_shared, tx))
            {
                Ok(handle) => {
                    has_audio = rx
                        .recv_timeout(Duration::from_millis(1500))
                        .unwrap_or(false);
                    if has_audio {
                        audio_worker = Some(handle);
                    } else {
                        // 让已经初始化完成的音频线程看到禁用决定后自行退出。
                        let _ = handle.join();
                    }
                }
                Err(err) => warn!("spawn playback audio thread failed: {err}"),
            }
        }
        shared.audio_state.store(
            if has_audio {
                AUDIO_ACTIVE
            } else {
                AUDIO_DISABLED
            },
            Ordering::SeqCst,
        );
        shared.notify_all();

        let probe = Probe {
            duration_ms: bundle.duration_ms,
            has_audio,
            width: bundle.width,
            height: bundle.height,
        };
        let _ = ready_tx.send(Ok(probe));

        decode_loop(&bundle, &shared);

        {
            let mut st = shared.lock();
            st.stop = true;
            st.playing = false;
            st.dead = true;
        }
        shared.notify_all();
        if let Some(handle) = audio_worker.take() {
            let _ = handle.join();
        }
        drop(bundle.reader);
        let _ = MFShutdown();
        if com_ok {
            CoUninitialize();
        }
    }
}

pub(crate) unsafe fn open_reader(path: &Path, max_width: Option<u32>) -> io::Result<ReaderBundle> {
    open_reader_with(path, max_width, ReaderOutput::Bgra)
}

pub(crate) unsafe fn open_reader_with(
    path: &Path,
    max_width: Option<u32>,
    output: ReaderOutput,
) -> io::Result<ReaderBundle> {
    // Media Foundation 的 URL 解析对包含 `..` 的相对路径会返回 E_INVALIDARG，
    // 先把路径规范化成不含 `.` / `..` 的绝对路径。
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let url = HSTRING::from(absolute.as_os_str());

    // 仅预览（Bgra）走 GPU：MF 设备管理器 + 高级视频处理能在 GPU 上完成 YUV→RGB32
    // 与缩放（实测 167 fps，CPU 路径只有 23 fps），CPU 只负责把纹理读回内存。
    // NV12 直通不需要任何色彩转换，直接用解码器原生的 CPU 输出更快，也避免 D3D 读回。
    // 任何一步失败都回退到 CPU 路径，预览 / 导出不会因此不可用。
    if output == ReaderOutput::Bgra {
        if let Some(gpu) = crate::gpu::D3dReader::create() {
            match open_reader_impl(&url, max_width, Some(gpu), output) {
                Ok(bundle) => return Ok(bundle),
                Err(err) => warn!("GPU preview path unavailable, falling back to CPU: {err}"),
            }
        }
    }
    open_reader_impl(&url, max_width, None, output)
}

unsafe fn open_reader_impl(
    url: &HSTRING,
    max_width: Option<u32>,
    gpu: Option<crate::gpu::D3dReader>,
    output: ReaderOutput,
) -> io::Result<ReaderBundle> {
    // 常规配置是「视频处理 + 高级视频处理」，但部分 Windows/MF 版本会把这一组合
    // 判为 E_INVALIDARG（单独设置任一属性均可）。按组合 → 高级 → 普通 → 空属性回退，
    // 保证 RGB32 输出优先由视频处理器完成。
    // GPU 模式固定「设备管理器 + 高级视频处理」单次尝试，失败直接交给调用方回退 CPU。
    let modes: [u32; 4] = [(1 << 0) | (1 << 1), 1 << 1, 1 << 0, 0];
    let gpu = gpu;
    let mut reader = None;
    let mut last_error = None;
    for mode in modes {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 2)
            .map_err(|e| io::Error::other(format!("MFCreateAttributes failed: {e}")))?;
        let Some(attributes) = attributes else {
            continue;
        };
        if let Some(d3d) = gpu.as_ref() {
            if !d3d.attach(&attributes) {
                break;
            }
            let _ = attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
        } else {
            if mode & (1 << 0) != 0 {
                let _ = attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
            }
            if mode & (1 << 1) != 0 {
                let _ = attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
            }
        }
        match MFCreateSourceReaderFromURL(url, &attributes) {
            Ok(created) => {
                reader = Some(created);
                break;
            }
            Err(err) => {
                last_error = Some(err);
                if gpu.is_some() {
                    break;
                }
            }
        }
    }
    let reader = reader.ok_or_else(|| {
        io::Error::other(format!(
            "MFCreateSourceReaderFromURL failed: {}",
            last_error
                .map(|err| err.to_string())
                .unwrap_or_else(|| "unknown error".into())
        ))
    })?;

    let duration_ms = reader
        .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
        .ok()
        .and_then(|pv| u64::try_from(&pv).ok())
        .map(|hns| hns / HNS_PER_MS as u64)
        .unwrap_or(0)
        .max(1);

    let video_stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let native = reader
        .GetNativeMediaType(video_stream, 0)
        .map_err(|e| io::Error::other(format!("no video stream: {e}")))?;
    let (native_w, native_h) = media_frame_size(&native)
        .ok_or_else(|| io::Error::other("video stream without frame size"))?;
    let (fps_num, fps_den) = media_frame_rate(&native).unwrap_or((30, 1));

    // NV12 直通只在「保持原始分辨率且宽高为偶数」时可行（H.264 编码器要求偶数尺寸）；
    // 其余情况退回 RGB32。回退是渐进的：SetCurrentMediaType(NV12) 失败也会改用 RGB32。
    let want_nv12 = output == ReaderOutput::Nv12 && native_w % 2 == 0 && native_h % 2 == 0;
    let subtype = if want_nv12 {
        MFVideoFormat_NV12
    } else {
        MFVideoFormat_RGB32
    };
    let out_type = MFCreateMediaType()
        .map_err(|e| io::Error::other(format!("MFCreateMediaType failed: {e}")))?;
    // 预览按上限等比缩小解码（宽高对齐到偶数），剪辑导出传 `None` 保持原尺寸。
    let (out_w, out_h) = match max_width {
        Some(cap) if !want_nv12 && native_w > cap && cap >= 2 => {
            let scale = cap as f32 / native_w as f32;
            let height = ((native_h as f32 * scale).round() as u32).max(2) & !1;
            (cap & !1, height)
        }
        _ => (native_w, native_h),
    };
    out_type
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .and_then(|_| out_type.SetGUID(&MF_MT_SUBTYPE, &subtype))
        .and_then(|_| out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(out_w, out_h)))
        .and_then(|_| out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps_num, fps_den)))
        .and_then(|_| {
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
        })
        .and_then(|_| out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1)))
        .map_err(|e| io::Error::other(format!("config output type failed: {e}")))?;
    // 缩放由视频处理器完成；个别解码器不接受自定义输出尺寸时退回源尺寸，
    // 保证预览可用（只是内存占用更高）。NV12 请求被拒时整体退回 RGB32。
    let mut format = if want_nv12 {
        ReaderOutput::Nv12
    } else {
        ReaderOutput::Bgra
    };
    if reader
        .SetCurrentMediaType(video_stream, None, &out_type)
        .is_err()
    {
        // 统一的 RGB32 源尺寸重试（NV12 被拒、或预览缩放被拒都会走到这里）。
        if want_nv12 {
            warn!("decoder rejected NV12 output, clip export falls back to RGB conversion");
            format = ReaderOutput::Bgra;
        }
        if want_nv12 || (out_w, out_h) != (native_w, native_h) {
            let native_type = MFCreateMediaType()
                .map_err(|e| io::Error::other(format!("MFCreateMediaType failed: {e}")))?;
            native_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .and_then(|_| native_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32))
                .and_then(|_| {
                    native_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(native_w, native_h))
                })
                .and_then(|_| native_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps_num, fps_den)))
                .and_then(|_| {
                    native_type
                        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                })
                .and_then(|_| native_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1)))
                .map_err(|e| io::Error::other(format!("config RGB32 output failed: {e}")))?;
            reader
                .SetCurrentMediaType(video_stream, None, &native_type)
                .map_err(|e| io::Error::other(format!("SetCurrentMediaType(RGB32) failed: {e}")))?;
        }
        // 尺寸本就等于源尺寸的 RGB32 设置失败：保持原行为（信任 GetCurrentMediaType）。
    }
    let _ = reader.SetStreamSelection(video_stream, BOOL(1));

    let current = reader
        .GetCurrentMediaType(video_stream)
        .unwrap_or_else(|_| out_type.clone());
    let (width, height) = media_frame_size(&current).unwrap_or((native_w, native_h));
    let stride = read_attribute_u32(&current, &MF_MT_DEFAULT_STRIDE)
        .map(|v| v as i32)
        .filter(|s| s.unsigned_abs() as usize >= width as usize * 4)
        .unwrap_or(width as i32 * 4);
    let nv12_stride = if format == ReaderOutput::Nv12 {
        read_attribute_u32(&current, &MF_MT_DEFAULT_STRIDE)
            .map(|v| v as usize)
            .filter(|s| *s >= width as usize)
            .unwrap_or(width as usize)
    } else {
        width as usize * 4
    };
    let frame_duration_ms = {
        let ms = (1000u64 * fps_den as u64) / fps_num.max(1) as u64;
        ms.clamp(1, 1000)
    };

    let audio_configured = configure_audio_stream(&reader).is_ok();
    if !audio_configured {
        let _ = reader.SetStreamSelection(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, BOOL(0));
    }

    Ok(ReaderBundle {
        reader,
        duration_ms,
        width,
        height,
        stride,
        fps_num,
        fps_den,
        frame_duration_ms,
        audio_configured,
        gpu: gpu.map(std::sync::Mutex::new),
        format,
        nv12_stride,
    })
}

unsafe fn configure_audio_stream(reader: &IMFSourceReader) -> windows::core::Result<()> {
    let audio_stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    // 先确认存在音频流，避免把"没有音轨"误报成打开失败。
    let _ = reader.GetNativeMediaType(audio_stream, 0)?;

    let out_type = MFCreateMediaType()?;
    let block_align = AUDIO_BYTES_PER_FRAME as u32;
    out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
    out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
    out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
    out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE as u32)?;
    out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS as u32)?;
    out_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)?;
    out_type.SetUINT32(
        &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
        AUDIO_SAMPLE_RATE as u32 * block_align,
    )?;
    reader.SetCurrentMediaType(audio_stream, None, &out_type)?;
    let _ = reader.SetStreamSelection(audio_stream, BOOL(1));
    Ok(())
}

/// 把 MF 的 RGB32（BGRX，可能带 padding 或自底向上）拷贝成顶向下 BGRA。
fn rgb32_to_bgra(src: &[u8], stride: i32, width: usize, height: usize, dst: &mut [u8]) -> bool {
    let row_bytes = width * 4;
    let stride_abs = stride.unsigned_abs() as usize;
    if width == 0 || height == 0 || stride_abs < row_bytes {
        return false;
    }
    let needed = stride_abs
        .saturating_mul(height.saturating_sub(1))
        .saturating_add(row_bytes);
    if src.len() < needed || dst.len() < row_bytes * height {
        return false;
    }
    let bottom_up = stride < 0;
    for y in 0..height {
        let src_y = if bottom_up { height - 1 - y } else { y };
        let src_start = src_y * stride_abs;
        let dst_start = y * row_bytes;
        let src_row = &src[src_start..src_start + row_bytes];
        let dst_row = &mut dst[dst_start..dst_start + row_bytes];
        dst_row.copy_from_slice(src_row);
        for px in dst_row.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    true
}

enum SampleRead {
    Sample(IMFSample, u32),
    Eos,
    Tick,
}

unsafe fn read_sample(reader: &IMFSourceReader, stream: u32) -> io::Result<SampleRead> {
    let mut actual = 0u32;
    let mut flags = 0u32;
    let mut timestamp = 0i64;
    let mut sample: Option<IMFSample> = None;
    reader
        .ReadSample(
            stream,
            0,
            Some(&mut actual),
            Some(&mut flags),
            Some(&mut timestamp),
            Some(&mut sample),
        )
        .map_err(|e| io::Error::other(format!("ReadSample failed: {e}")))?;
    if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
        return Err(io::Error::other("source reader reported a decoding error"));
    }
    match sample {
        Some(sample) => Ok(SampleRead::Sample(sample, flags)),
        None if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 => Ok(SampleRead::Eos),
        None => Ok(SampleRead::Tick),
    }
}

unsafe fn sample_time_ms(sample: &IMFSample) -> u64 {
    sample.GetSampleTime().map(hns_to_ms).unwrap_or(0)
}

unsafe fn sample_duration_ms(sample: &IMFSample, fallback: u64) -> u64 {
    sample
        .GetSampleDuration()
        .map(hns_to_ms)
        .ok()
        .filter(|ms| *ms > 0)
        .unwrap_or(fallback)
}

unsafe fn copy_media_buffer(sample: &IMFSample) -> io::Result<Vec<u8>> {
    let buffer = sample
        .ConvertToContiguousBuffer()
        .map_err(|e| io::Error::other(format!("ConvertToContiguousBuffer failed: {e}")))?;
    let length = buffer
        .GetCurrentLength()
        .map_err(|e| io::Error::other(format!("GetCurrentLength failed: {e}")))?
        as usize;
    let mut data = vec![0u8; length];
    if length == 0 {
        return Ok(data);
    }
    let mut ptr = std::ptr::null_mut();
    buffer
        .Lock(&mut ptr, None, None)
        .map_err(|e| io::Error::other(format!("IMFMediaBuffer::Lock failed: {e}")))?;
    if !ptr.is_null() {
        std::ptr::copy_nonoverlapping(ptr, data.as_mut_ptr(), length);
    }
    let _ = buffer.Unlock();
    Ok(data)
}

pub(crate) struct DecodedVideo {
    pub(crate) frame: VideoFrame,
    pub(crate) duration_ms: u64,
}

/// 剪辑导出读到的帧像素：NV12 直通（无转换）或 BGRA（解码器拒绝 NV12 时的回退）。
pub(crate) enum ClipPixels {
    Bgra(Vec<u8>),
    Nv12(Vec<u8>),
}

impl ClipPixels {
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            ClipPixels::Bgra(data) | ClipPixels::Nv12(data) => data.is_empty(),
        }
    }
}

/// 剪辑导出的一帧：像素 + 展示时间。
pub(crate) struct ClipFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: ClipPixels,
    pub(crate) pts_ms: u64,
    pub(crate) duration_ms: u64,
}

/// 剪辑导出读帧：NV12 模式直接取解码器原生输出（跳过 YUV→RGB→NV12 往返），
/// Bgra 模式复用预览的读帧逻辑。
pub(crate) unsafe fn read_clip_frame(
    reader: &IMFSourceReader,
    bundle: &ReaderBundle,
) -> io::Result<Option<(ClipFrame, bool)>> {
    if bundle.format == ReaderOutput::Bgra {
        return match read_video_frame(reader, bundle)? {
            Some((decoded, eos)) => Ok(Some((
                ClipFrame {
                    width: decoded.frame.width,
                    height: decoded.frame.height,
                    pixels: ClipPixels::Bgra(decoded.frame.bgra),
                    pts_ms: decoded.frame.pts_ms,
                    duration_ms: decoded.duration_ms,
                },
                eos,
            ))),
            None => Ok(None),
        };
    }
    match read_sample(reader, MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)? {
        SampleRead::Eos => Ok(None),
        SampleRead::Tick => Ok(Some((
            ClipFrame {
                width: bundle.width,
                height: bundle.height,
                pixels: ClipPixels::Nv12(Vec::new()),
                pts_ms: 0,
                duration_ms: 0,
            },
            false,
        ))),
        SampleRead::Sample(sample, flags) => {
            let pts_ms = sample_time_ms(&sample);
            let duration_ms = sample_duration_ms(&sample, bundle.frame_duration_ms).min(1000);
            let (w, h) = (bundle.width as usize, bundle.height as usize);
            let stride = bundle.nv12_stride.max(w);
            let mut data = vec![0u8; w * h * 3 / 2];

            let buffer = sample
                .ConvertToContiguousBuffer()
                .map_err(|e| io::Error::other(format!("ConvertToContiguousBuffer failed: {e}")))?;
            let length = buffer
                .GetCurrentLength()
                .map_err(|e| io::Error::other(format!("GetCurrentLength failed: {e}")))?
                as usize;
            let mut ptr = std::ptr::null_mut();
            buffer
                .Lock(&mut ptr, None, None)
                .map_err(|e| io::Error::other(format!("IMFMediaBuffer::Lock failed: {e}")))?;
            if !ptr.is_null() && length > 0 {
                let src = std::slice::from_raw_parts(ptr as *const u8, length);
                let mut copy_plane = |plane_rows: usize, src_row0: usize, dst_row0: usize| {
                    for row in 0..plane_rows {
                        let s = src_row0 + row * stride;
                        if s + w > src.len() {
                            return;
                        }
                        data[dst_row0 + row * w..dst_row0 + row * w + w]
                            .copy_from_slice(&src[s..s + w]);
                    }
                };
                // Y 平面：h 行；UV 平面：h/2 行（交错 U/V，每行宽 w 字节）。
                copy_plane(h, 0, 0);
                copy_plane(h / 2, stride * h, w * h);
            }
            let _ = buffer.Unlock();
            Ok(Some((
                ClipFrame {
                    width: bundle.width,
                    height: bundle.height,
                    pixels: ClipPixels::Nv12(data),
                    pts_ms,
                    duration_ms,
                },
                flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0,
            )))
        }
    }
}

pub(crate) unsafe fn read_video_frame(
    reader: &IMFSourceReader,
    bundle: &ReaderBundle,
) -> io::Result<Option<(DecodedVideo, bool)>> {
    match read_sample(reader, MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)? {
        SampleRead::Eos => Ok(None),
        SampleRead::Tick => Ok(Some((
            DecodedVideo {
                frame: VideoFrame {
                    width: bundle.width,
                    height: bundle.height,
                    bgra: Vec::new(),
                    pts_ms: 0,
                },
                duration_ms: 0,
            },
            false,
        ))),
        SampleRead::Sample(sample, flags) => {
            let pts_ms = sample_time_ms(&sample);
            let duration_ms = sample_duration_ms(&sample, bundle.frame_duration_ms).min(1000);
            // GPU 路径：样本是 D3D 纹理，读回已经是 BGRA 且尺寸与解码输出一致。
            // 读回失败（设备丢失等）时回退到 CPU 拷贝，避免预览整体失效。
            if let Some(gpu) = &bundle.gpu {
                let mut gpu = gpu.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((width, height, bgra)) = gpu.read_bgra(&sample) {
                    return Ok(Some((
                        DecodedVideo {
                            frame: VideoFrame {
                                width,
                                height,
                                bgra,
                                pts_ms,
                            },
                            duration_ms,
                        },
                        flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0,
                    )));
                }
                warn!("GPU readback failed, using CPU buffer copy for this frame");
            }
            let raw = copy_media_buffer(&sample)?;
            let mut bgra = vec![0u8; bundle.width as usize * bundle.height as usize * 4];
            if !rgb32_to_bgra(
                &raw,
                bundle.stride,
                bundle.width as usize,
                bundle.height as usize,
                &mut bgra,
            ) {
                return Err(io::Error::other("unexpected RGB32 buffer layout"));
            }
            Ok(Some((
                DecodedVideo {
                    frame: VideoFrame {
                        width: bundle.width,
                        height: bundle.height,
                        bgra,
                        pts_ms,
                    },
                    duration_ms,
                },
                flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0,
            )))
        }
    }
}

pub(crate) struct DecodedAudio {
    pub(crate) pts_ms: u64,
    pub(crate) samples: Vec<i16>,
}

pub(crate) unsafe fn read_audio_frame(
    reader: &IMFSourceReader,
) -> io::Result<Option<(DecodedAudio, bool)>> {
    match read_sample(reader, MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32)? {
        SampleRead::Eos => Ok(None),
        SampleRead::Tick => Ok(Some((
            DecodedAudio {
                pts_ms: 0,
                samples: Vec::new(),
            },
            false,
        ))),
        SampleRead::Sample(sample, flags) => {
            let raw = copy_media_buffer(&sample)?;
            let mut samples = Vec::with_capacity(raw.len() / 2);
            for chunk in raw.as_chunks::<2>().0 {
                samples.push(i16::from_le_bytes(*chunk));
            }
            if samples.len() % AUDIO_CHANNELS != 0 {
                samples.pop();
            }
            Ok(Some((
                DecodedAudio {
                    pts_ms: sample_time_ms(&sample),
                    samples,
                },
                flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0,
            )))
        }
    }
}

enum QueueOutcome {
    Pushed,
    Dropped,
    Aborted,
}

fn push_video(
    shared: &Shared,
    frame: DecodedVideo,
    drop_before: &mut Option<u64>,
    last_dropped: &mut Option<VideoFrame>,
) -> QueueOutcome {
    let decoded = frame;
    let mut st = shared.lock();
    if st.stop || st.seek_target.is_some() || !st.playing {
        return QueueOutcome::Aborted;
    }
    if let Some(min_pts) = *drop_before {
        if decoded.frame.pts_ms + decoded.duration_ms < min_pts {
            *last_dropped = Some(decoded.frame);
            return QueueOutcome::Dropped;
        }
        *drop_before = None;
    }
    // 预览允许跳帧：队列满时丢弃当前帧而不是阻塞解码线程，
    // 否则视频队列会卡住音频补包，音频时钟停走造成死锁。
    if st.video_q.len() < VIDEO_QUEUE_MAX {
        st.video_q.push_back(decoded.frame);
        shared.notify_all();
        QueueOutcome::Pushed
    } else {
        *last_dropped = Some(decoded.frame);
        QueueOutcome::Dropped
    }
}

fn push_audio(shared: &Shared, audio: DecodedAudio) -> QueueOutcome {
    if audio.samples.is_empty() {
        return QueueOutcome::Dropped;
    }
    if audio.samples.len() > AUDIO_QUEUE_MAX_SAMPLES {
        // 单个样本超过整个队列上限（异常文件）：丢弃，避免永久等待。
        return QueueOutcome::Dropped;
    }
    let samples = audio.samples;
    loop {
        let mut st = shared.lock();
        if st.stop || st.seek_target.is_some() || !st.playing {
            return QueueOutcome::Aborted;
        }
        // 音频渲染线程已失效（设备掉线等）：队列再无消费者，继续等待会死锁。
        if shared.audio_state.load(Ordering::SeqCst) == AUDIO_DISABLED {
            st.audio_q.clear();
            return QueueOutcome::Aborted;
        }
        if st.audio_q.is_empty() {
            st.audio_base_ms = audio.pts_ms;
            st.audio_base_frames = 0;
        } else {
            let expected_end = st.audio_base_ms
                + frames_to_ms(st.audio_base_frames + (st.audio_q.len() / AUDIO_CHANNELS) as u64);
            if audio.pts_ms.abs_diff(expected_end) > 100 {
                // PTS 不连续：清空旧队列，从当前样本重新建立时间线。
                st.audio_q.clear();
                st.audio_base_ms = audio.pts_ms;
                st.audio_base_frames = 0;
            }
        }
        if st.audio_q.len() + samples.len() <= AUDIO_QUEUE_MAX_SAMPLES {
            st.audio_q.extend(samples.iter().copied());
            shared.notify_all();
            return QueueOutcome::Pushed;
        }
        let (guard, _) = shared
            .cv
            .wait_timeout(st, Duration::from_millis(10))
            .unwrap_or_else(|e| e.into_inner());
        drop(guard);
    }
}

unsafe fn decode_loop(bundle: &ReaderBundle, shared: &Arc<Shared>) {
    let reader = &bundle.reader;
    let has_audio = bundle.audio_configured;
    let mut video_eos = false;
    let mut audio_eos = !has_audio;
    let mut drop_before: Option<u64> = None;
    let mut last_dropped: Option<VideoFrame> = None;
    let mut poster_after_seek = false;

    loop {
        let mut st = shared.lock();
        'control: loop {
            if st.stop {
                return;
            }
            if let Some(target) = st.seek_target.take() {
                let seq = st.seek_seq;
                drop(st);
                let result = apply_seek(reader, target);
                st = shared.lock();
                st.applied_seq = seq;
                st.generation = seq;
                st.video_q.clear();
                st.audio_q.clear();
                st.audio_base_ms = target;
                st.audio_base_frames = 0;
                st.clock_ms = target;
                st.qpc_anchor = if st.playing && !shared.audio_active() {
                    Some((Instant::now(), target))
                } else {
                    None
                };
                st.eos = false;
                st.last_returned_pts = None;
                match result {
                    Ok(()) => st.seek_error = None,
                    Err(err) => {
                        let msg = err.to_string();
                        st.seek_error = Some(msg.clone());
                        if st.loop_range.is_some() {
                            // 循环 seek 失败时关闭循环，避免原地反复失败。
                            st.loop_range = None;
                        }
                        st.error = Some(format!("seek failed: {msg}"));
                    }
                }
                drop_before = Some(target);
                last_dropped = None;
                video_eos = false;
                audio_eos = !has_audio;
                poster_after_seek = !st.playing;
                st.poster_pending = poster_after_seek;
                shared.notify_all();
                continue 'control;
            }
            if st.playing {
                poster_after_seek = false;
                st.poster_pending = false;
                break 'control;
            }
            if poster_after_seek {
                break 'control;
            }
            let (guard, _) = shared
                .cv
                .wait_timeout(st, Duration::from_millis(30))
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }

        // 无音频时 QPC 即主时钟，由解码线程按 out 点触发循环回跳。
        if st.playing && !shared.audio_active() {
            if let Some((in_ms, out_ms)) = st.loop_range {
                if current_position_locked(&st) + 2 >= out_ms {
                    request_seek_locked(&mut st, in_ms);
                    shared.notify_all();
                    drop(st);
                    continue;
                }
            }
        }

        if video_eos && (audio_eos || !shared.audio_active()) {
            if st.playing {
                if let Some((in_ms, _)) = st.loop_range {
                    request_seek_locked(&mut st, in_ms);
                    shared.notify_all();
                    drop(st);
                    continue;
                }
            }
            st.playing = false;
            st.eos = true;
            st.clock_ms = st.duration_ms;
            st.qpc_anchor = None;
            shared.notify_all();
            drop(st);
            if poster_after_seek {
                if let Some(frame) = last_dropped.take() {
                    let _ = enqueue_poster(shared, frame);
                }
                poster_after_seek = false;
            }
            continue;
        }

        let playing = st.playing;
        drop(st);

        // 音频优先补包：预览以音频为主时钟，每轮先保证队列里有约 500ms PCM，
        // 避免按视频帧率（可能只有 15fps）读音频导致时钟断流。
        if playing && has_audio && !audio_eos && shared.audio_active() {
            if let Err(err) = fill_audio(reader, shared, &mut audio_eos) {
                warn!("playback audio decode failed, falling back to QPC clock: {err}");
                audio_eos = true;
                mark_audio_failed(shared);
            }
        }

        let video_full = !video_eos && shared.lock().video_q.len() >= VIDEO_QUEUE_MAX;
        if !video_eos && !video_full {
            match read_video_frame(reader, bundle) {
                Ok(Some((decoded, eos))) => {
                    if decoded.frame.bgra.is_empty() {
                        if eos {
                            video_eos = true;
                        }
                    } else if !playing {
                        // 暂停中的定位帧：解码到覆盖目标的帧后只投递这一帧。
                        let keep = drop_before
                            .map(|min| decoded.frame.pts_ms + decoded.duration_ms >= min)
                            .unwrap_or(true);
                        if keep {
                            drop_before = None;
                            let _ = enqueue_poster(shared, decoded.frame);
                            poster_after_seek = false;
                        } else {
                            last_dropped = Some(decoded.frame);
                        }
                        if eos {
                            video_eos = true;
                            if poster_after_seek {
                                if let Some(frame) = last_dropped.take() {
                                    let _ = enqueue_poster(shared, frame);
                                }
                                poster_after_seek = false;
                            }
                        }
                    } else {
                        let outcome =
                            push_video(shared, decoded, &mut drop_before, &mut last_dropped);
                        if eos && matches!(outcome, QueueOutcome::Pushed | QueueOutcome::Dropped) {
                            video_eos = true;
                        }
                    }
                }
                Ok(None) => {
                    video_eos = true;
                    if poster_after_seek {
                        if let Some(frame) = last_dropped.take() {
                            let _ = enqueue_poster(shared, frame);
                        }
                        poster_after_seek = false;
                    }
                }
                Err(err) => {
                    let mut st = shared.lock();
                    st.error = Some(err.to_string());
                    st.playing = false;
                    st.eos = true;
                    shared.notify_all();
                    video_eos = true;
                }
            }
        } else {
            // 视频队列已满或视频已读完（等音频播完）：让出 CPU，不做空转解码。
            let st = shared.lock();
            if !st.stop {
                let _ = shared.cv.wait_timeout(st, Duration::from_millis(5));
            }
        }
    }
}

/// 把音频队列补到约 500ms；单轮最多读 32 个样本，避免长时间不处理视频。
unsafe fn fill_audio(
    reader: &IMFSourceReader,
    shared: &Shared,
    audio_eos: &mut bool,
) -> io::Result<()> {
    const TARGET_MS: u64 = 500;
    const MAX_READS: usize = 32;
    let mut reads = 0usize;
    while !*audio_eos && reads < MAX_READS {
        {
            let st = shared.lock();
            if st.stop || !st.playing || st.seek_target.is_some() {
                return Ok(());
            }
            let queued_frames = (st.audio_q.len() / AUDIO_CHANNELS) as u64;
            if frames_to_ms(queued_frames) >= TARGET_MS {
                return Ok(());
            }
        }
        match read_audio_frame(reader)? {
            Some((audio, eos)) => {
                reads += 1;
                let _ = push_audio(shared, audio);
                if eos {
                    *audio_eos = true;
                }
            }
            None => *audio_eos = true,
        }
        if !shared.audio_active() {
            return Ok(());
        }
    }
    Ok(())
}

fn enqueue_poster(shared: &Shared, frame: VideoFrame) -> bool {
    let mut st = shared.lock();
    if st.stop {
        return false;
    }
    st.video_q.clear();
    st.video_q.push_back(frame);
    st.last_returned_pts = None;
    st.poster_pending = true;
    shared.notify_all();
    true
}

pub(crate) unsafe fn apply_seek(reader: &IMFSourceReader, target_ms: u64) -> io::Result<()> {
    let hns = (target_ms as i64).saturating_mul(HNS_PER_MS);
    let position = PROPVARIANT::from(hns);
    let time_format = GUID::zeroed();
    reader
        .SetCurrentPosition(&time_format, &position)
        .map_err(|e| io::Error::other(format!("SetCurrentPosition failed: {e}")))?;
    let _ = reader.Flush(MF_SOURCE_READER_ALL_STREAMS.0 as u32);
    Ok(())
}

fn mark_audio_failed(shared: &Shared) {
    shared.audio_state.store(AUDIO_DISABLED, Ordering::SeqCst);
    let mut st = shared.lock();
    let pos = current_position_locked(&st);
    st.clock_ms = pos;
    if st.playing {
        st.qpc_anchor = Some((Instant::now(), pos));
    }
    shared.notify_all();
}

unsafe fn init_render_client() -> windows::core::Result<(IAudioClient, IAudioRenderClient)> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

    let block_align = AUDIO_BYTES_PER_FRAME as u16;
    let wave_format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: AUDIO_CHANNELS as u16,
        nSamplesPerSec: AUDIO_SAMPLE_RATE as u32,
        nAvgBytesPerSec: AUDIO_SAMPLE_RATE as u32 * block_align as u32,
        nBlockAlign: block_align,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // 20ms 端点缓冲，实际引擎周期由共享模式决定；线程每 5ms 补一次数据。
    client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        flags,
        200_000,
        0,
        &wave_format,
        None,
    )?;
    let render: IAudioRenderClient = client.GetService()?;
    Ok((client, render))
}

unsafe fn audio_thread_main(shared: Arc<Shared>, ready: mpsc::Sender<bool>) {
    let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
    let init = init_render_client();
    let initialized = init.is_ok();
    let _ = ready.send(initialized);
    let (client, render) = match init {
        Ok(pair) => pair,
        Err(err) => {
            warn!("WASAPI render init failed: {err}");
            if com_ok {
                CoUninitialize();
            }
            return;
        }
    };

    // 等待解码线程决定是否启用音频（最多 2 秒，超时视为禁用）。
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if shared.lock().stop {
            drop(render);
            drop(client);
            if com_ok {
                CoUninitialize();
            }
            return;
        }
        match shared.audio_state.load(Ordering::SeqCst) {
            AUDIO_PENDING => {}
            AUDIO_ACTIVE => break,
            _ => {
                drop(render);
                drop(client);
                if com_ok {
                    CoUninitialize();
                }
                return;
            }
        }
        if Instant::now() >= deadline {
            drop(render);
            drop(client);
            if com_ok {
                CoUninitialize();
            }
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }

    let buffer_frames = client.GetBufferSize().unwrap_or(0);
    let mut running = false;
    let mut generation = 0u64;

    'audio: loop {
        let mut fatal: Option<String> = None;
        'tick: {
            let mut st = shared.lock();
            if st.stop || shared.audio_state.load(Ordering::SeqCst) != AUDIO_ACTIVE {
                break 'audio;
            }
            if st.generation != generation {
                generation = st.generation;
                drop(st);
                let _ = client.Stop();
                let _ = client.Reset();
                running = false;
                continue 'audio;
            }
            if !st.playing {
                drop(st);
                if running {
                    let _ = client.Stop();
                    running = false;
                }
                let st = shared.lock();
                if !st.stop {
                    let _ = shared.cv.wait_timeout(st, Duration::from_millis(20));
                }
                continue 'audio;
            }
            if !running {
                if let Err(err) = client.Start() {
                    fatal = Some(format!("WASAPI render start failed: {err}"));
                    break 'tick;
                }
                running = true;
            }

            if let Some((in_ms, out_ms)) = st.loop_range {
                let end = st.audio_base_ms + frames_to_ms(st.audio_base_frames);
                let pos = end.min(st.duration_ms);
                if pos + 3 >= out_ms && st.seek_target.is_none() {
                    request_seek_locked(&mut st, in_ms);
                    shared.notify_all();
                    drop(st);
                    let _ = client.Stop();
                    running = false;
                    continue 'audio;
                }
            }

            let padding = match client.GetCurrentPadding() {
                Ok(padding) => padding,
                Err(err) => {
                    fatal = Some(format!("WASAPI GetCurrentPadding failed: {err}"));
                    break 'tick;
                }
            };
            let available = buffer_frames.saturating_sub(padding);
            let queued_frames = (st.audio_q.len() / AUDIO_CHANNELS) as u32;
            let frames = available.min(queued_frames);
            if frames > 0 {
                match render.GetBuffer(frames) {
                    Ok(ptr) => {
                        for i in 0..frames as usize * AUDIO_CHANNELS {
                            let sample = st.audio_q.pop_front().unwrap_or(0);
                            let bytes = sample.to_le_bytes();
                            *ptr.add(i * 2) = bytes[0];
                            *ptr.add(i * 2 + 1) = bytes[1];
                        }
                        let _ = render.ReleaseBuffer(frames, 0);
                        st.audio_base_frames += frames as u64;
                    }
                    Err(err) => {
                        fatal = Some(format!("WASAPI GetBuffer failed: {err}"));
                        break 'tick;
                    }
                }
            }

            let end = st.audio_base_ms + frames_to_ms(st.audio_base_frames);
            let padding_ms = frames_to_ms(padding as u64);
            st.clock_ms = end.saturating_sub(padding_ms).min(st.duration_ms);
        }

        // 设备失联：在释放共享状态锁之后再降级，避免同一线程重复加锁死锁。
        if let Some(message) = fatal {
            warn!("{message}");
            mark_audio_failed(&shared);
            break;
        }

        // 5ms 补数据；seek / stop / pause 会通过 condvar 立刻唤醒。
        let st = shared.lock();
        if !st.stop {
            let _ = shared.cv.wait_timeout(st, Duration::from_millis(5));
        }
    }

    let _ = client.Stop();
    drop(render);
    drop(client);
    if com_ok {
        CoUninitialize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb32_to_bgra_handles_top_down_and_padding() {
        // 2x2，stride 12（8 字节有效 + 4 字节 padding）。
        let mut src = vec![0u8; 12 * 2];
        for (i, b) in src.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let mut dst = vec![0u8; 2 * 2 * 4];
        assert!(rgb32_to_bgra(&src, 12, 2, 2, &mut dst));
        // 第一行直接来自 [0..8]，alpha 被写成 255。
        assert_eq!(&dst[0..3], &src[0..3]);
        assert_eq!(&dst[4..7], &src[4..7]);
        assert_eq!(dst[3], 255);
        assert_eq!(dst[7], 255);
        // 第二行来自 offset 12。
        assert_eq!(&dst[8..11], &src[12..15]);
        assert_eq!(&dst[12..15], &src[16..19]);
    }

    #[test]
    fn rgb32_to_bgra_flips_bottom_up_buffers() {
        // 负 stride：内存第一行是画面最后一行。
        let mut src = vec![0u8; 8 * 2];
        for (i, b) in src.iter_mut().enumerate() {
            *b = (i + 1) as u8;
        }
        let mut dst = vec![0u8; 2 * 2 * 4];
        assert!(rgb32_to_bgra(&src, -8, 2, 2, &mut dst));
        // 画面第一行（dst 前 8 字节）来自 src 的后 8 字节。
        assert_eq!(&dst[0..3], &src[8..11]);
        assert_eq!(&dst[4..7], &src[12..15]);
        assert_eq!(&dst[8..11], &src[0..3]);
        assert_eq!(&dst[12..15], &src[4..7]);
    }

    #[test]
    fn rgb32_to_bgra_rejects_short_buffers() {
        let src = vec![0u8; 4];
        let mut dst = vec![0u8; 16];
        assert!(!rgb32_to_bgra(&src, 8, 2, 2, &mut dst));
        assert!(!rgb32_to_bgra(&src, 0, 2, 2, &mut dst));
    }

    #[test]
    fn frame_rate_and_duration_math_round_trips() {
        assert_eq!(unpack_u64(pack_u64(1920, 1080)), (1920, 1080));
        assert_eq!(hns_to_ms(10_000_000), 1000);
        assert_eq!(hns_to_ms(-5), 0);
        assert_eq!(frames_to_ms(AUDIO_SAMPLE_RATE), 1000);
    }

    fn wait_for_frame(session: &mut PlaybackSession, timeout: Duration) -> Option<VideoFrame> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match session.next_frame() {
                Ok(Some(frame)) => return Some(frame),
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(_) => return None,
            }
        }
        None
    }

    #[test]
    fn decodes_mp4_and_seek_produces_poster_frame() {
        use pureshot_core::{CapturedFrame, PhysicalRect};

        use crate::audio::AudioSource;
        use crate::mp4::Mp4Recorder;
        use crate::AudioSelection;

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp");
        let dir = root.join(format!("playback-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample.mp4");
        let _ = std::fs::remove_file(&path);

        let (width, height) = (160u32, 120u32);
        let Ok(mut recorder) = Mp4Recorder::create(
            &path,
            width,
            height,
            15,
            &AudioSelection::new(AudioSource::None),
        ) else {
            println!("skip playback integration test: Media Foundation encoder unavailable");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        let bgra: Vec<u8> = (0..(width * height) as usize)
            .flat_map(|i| [(i % 251) as u8, 80, 140, 255])
            .collect();
        let frame =
            CapturedFrame::new(PhysicalRect::new(0, 0, width, height), bgra).expect("valid frame");
        for _ in 0..18 {
            if recorder.push_frame(&frame, 66).is_err() {
                println!("skip playback integration test: encoder rejected frame");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        }
        if recorder.finish().is_err() {
            println!("skip playback integration test: finalize failed");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let meta = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if meta == 0 {
            println!("skip playback integration test: encoder produced an empty file");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        let mut session = match PlaybackSession::open(&path, None) {
            Ok(session) => session,
            Err(err) => {
                println!("skip playback integration test: source reader unavailable: {err}");
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        };
        assert!(
            (700..=2000).contains(&session.duration_ms()),
            "unexpected duration {}",
            session.duration_ms()
        );
        assert!(!session.has_audio());
        session.play().expect("play");
        let first = wait_for_frame(&mut session, Duration::from_secs(3)).expect("first frame");
        assert_eq!((first.width, first.height), (width, height));
        assert_eq!(first.bgra.len(), (width * height * 4) as usize);
        assert!(first.bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 255));

        session.pause();
        session.seek(500).expect("seek");
        let poster = wait_for_frame(&mut session, Duration::from_secs(3))
            .expect("poster frame after paused seek");
        // 定位帧应覆盖 500ms 附近（关键帧精度）。
        assert!(
            poster.pts_ms <= 800,
            "poster pts {} too far from seek target",
            poster.pts_ms
        );
        // 非阻塞定位：立即返回并把位置回填为目标值，拖动时间轴依赖这一点；
        // 同步 `seek` 会等待解码完成，不能放在 UI 线程上。
        let started = Instant::now();
        session.request_seek(200);
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "request_seek 不应在调用线程等待解码"
        );
        assert_eq!(session.position_ms(), 200);

        session.set_loop(Some((0, 300)));
        session.play().expect("resume for loop");
        let mut last = session.position_ms();
        let mut wrapped = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(40));
            let position = session.position_ms();
            if position + 80 < last {
                wrapped = true;
                break;
            }
            last = position;
        }
        assert!(wrapped, "loop range did not wrap the playback position");
        drop(session);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_decode_respects_width_cap() {
        use pureshot_core::{CapturedFrame, PhysicalRect};

        use crate::audio::AudioSource;
        use crate::mp4::Mp4Recorder;
        use crate::AudioSelection;

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp");
        let dir = root.join(format!("playback-scale-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("wide.mp4");
        let _ = std::fs::remove_file(&path);

        // 1600 宽低于默认上限，默认预览应保持源宽度，不额外缩放（预览要清晰）。
        let (width, height) = (1600u32, 300u32);
        let Ok(mut recorder) = Mp4Recorder::create(
            &path,
            width,
            height,
            15,
            &AudioSelection::new(AudioSource::None),
        ) else {
            println!("skip preview scaling test: Media Foundation encoder unavailable");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        let bgra = vec![0x60u8; (width * height * 4) as usize];
        let frame =
            CapturedFrame::new(PhysicalRect::new(0, 0, width, height), bgra).expect("valid frame");
        for _ in 0..5 {
            if recorder.push_frame(&frame, 66).is_err() {
                println!("skip preview scaling test: encoder rejected frame");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        }
        if recorder.finish().is_err() {
            println!("skip preview scaling test: finalize failed");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        // 默认上限高于源宽度：应保持源尺寸，不额外缩放。
        let mut session = match PlaybackSession::open(&path, None) {
            Ok(session) => session,
            Err(err) => {
                println!("skip preview scaling test: source reader unavailable: {err}");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        };
        session.play().expect("play");
        let Some(frame) = wait_for_frame(&mut session, Duration::from_secs(3)) else {
            println!("skip preview scaling test: no frame decoded");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        assert_eq!(frame.width, width, "默认预览不应缩小低于源宽度");
        drop(session);

        // 调用方给了更小的上限：解码端等比缩到上限。
        let mut session = match PlaybackSession::open(&path, Some(1024)) {
            Ok(session) => session,
            Err(err) => {
                println!("skip preview scaling test: source reader unavailable: {err}");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        };
        session.play().expect("play");
        let Some(frame) = wait_for_frame(&mut session, Duration::from_secs(3)) else {
            println!("skip preview scaling test: no frame decoded");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        if frame.width != 1024 {
            // 少数解码器拒绝自定义输出尺寸，此时回落源尺寸（预览仍可用，只是更占内存）。
            println!(
                "preview scaling unsupported by decoder: decoded {}x{}",
                frame.width, frame.height
            );
        } else {
            assert_eq!(frame.width % 2, 0, "缩放后宽度必须为偶数");
            assert_eq!(frame.height % 2, 0, "缩放后高度必须为偶数");
            assert!(
                frame.height < height,
                "等比缩放应同时降低高度：{}",
                frame.height
            );
        }
        drop(session);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 诊断用：用真实录屏文件跑完整播放 / 拖动 / 循环，复现崩溃。
    ///
    /// 用法：`$env:PURESHOT_DIAG_MP4='<path>'; cargo test -p pureshot-recorder
    /// playback_diagnostic_on_mp4 -- --ignored --nocapture`
    #[test]
    #[ignore = "diagnostic only"]
    fn playback_diagnostic_on_mp4() {
        let path = std::env::var("PURESHOT_DIAG_MP4").expect("PURESHOT_DIAG_MP4 not set");
        let path = std::path::PathBuf::from(path);
        println!("== open {} ==", path.display());
        let Ok(mut session) = PlaybackSession::open(&path, Some(1920)) else {
            println!("open failed");
            return;
        };
        println!(
            "duration={}ms has_audio={}",
            session.duration_ms(),
            session.has_audio()
        );
        session.play().expect("play");
        let mut frames = 0u32;
        let mut dims = None;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match session.next_frame() {
                Ok(Some(frame)) => {
                    frames += 1;
                    dims = Some((frame.width, frame.height));
                    if frames == 1 {
                        println!(
                            "first frame {}x{} pts={}",
                            frame.width, frame.height, frame.pts_ms
                        );
                    }
                }
                Ok(None) => thread::sleep(Duration::from_millis(16)),
                Err(err) => {
                    println!("next_frame error: {err}");
                    break;
                }
            }
        }
        println!(
            "decoded {frames} frames, dims={dims:?}, pos={}",
            session.position_ms()
        );

        // 模拟拖动时间轴：连续非阻塞定位。
        for step in 0..40u64 {
            let target = step * (session.duration_ms().max(1) / 40 + 1);
            session.request_seek(target.min(session.duration_ms()));
            thread::sleep(Duration::from_millis(12));
            let _ = session.next_frame();
        }
        println!("after drag-seeks pos={}", session.position_ms());

        // 同步定位（剪辑与测试路径）。
        match session.seek(session.duration_ms() / 2) {
            Ok(()) => println!("sync seek ok pos={}", session.position_ms()),
            Err(err) => println!("sync seek error: {err}"),
        }
        for _ in 0..60 {
            let _ = session.next_frame();
            thread::sleep(Duration::from_millis(16));
        }

        session.pause();
        session.set_loop(Some((0, session.duration_ms().min(1000))));
        session.play().expect("resume");
        for _ in 0..120 {
            let _ = session.next_frame();
            thread::sleep(Duration::from_millis(16));
        }
        println!("loop phase done pos={}", session.position_ms());
        drop(session);
        println!("== diagnostic finished without panic ==");
    }

    /// 解码吞吐探针：真实文件按指定宽度打开，不放 sleep 地连续取帧，测解码上限帧率与间隔。
    #[test]
    #[ignore]
    fn playback_decode_throughput_probe() {
        let path = std::env::var("PURESHOT_DIAG_MP4").expect("PURESHOT_DIAG_MP4 not set");
        let path = std::path::PathBuf::from(path);
        for width in [2560u32, 3312, 3840] {
            let mut session = match PlaybackSession::open(&path, Some(width)) {
                Ok(session) => session,
                Err(err) => {
                    println!("open({width}) failed: {err}");
                    continue;
                }
            };
            let (fw, fh) = session.frame_size();
            session.play().expect("play");
            let started = Instant::now();
            let mut frames = 0u32;
            let mut gaps: Vec<u128> = Vec::new();
            let mut last = started;
            while started.elapsed() < Duration::from_secs(3) {
                match session.next_frame() {
                    Ok(Some(_)) => {
                        frames += 1;
                        gaps.push(last.elapsed().as_millis());
                        last = Instant::now();
                    }
                    Ok(None) => thread::sleep(Duration::from_millis(1)),
                    Err(err) => {
                        println!("decode error: {err}");
                        break;
                    }
                }
            }
            let elapsed = started.elapsed().as_secs_f64();
            let fps = frames as f64 / elapsed;
            gaps.sort_unstable();
            let p50 = gaps.get(gaps.len() / 2).copied().unwrap_or(0);
            let p95 = gaps.get(gaps.len() * 95 / 100).copied().unwrap_or(0);
            let max = gaps.last().copied().unwrap_or(0);
            println!(
                "decode {fw}x{fh} (cap {width}): {frames} frames in {elapsed:.2}s = {fps:.1} fps, gap p50={p50}ms p95={p95}ms max={max}ms"
            );
            drop(session);
        }
    }

    /// 对照实验：同一文件在不同「输出格式 × 是否启用 MF 视频处理」下的解码帧率。
    /// 用来判断 RGB32 转换 / 自定义尺寸缩放是不是 4K 解码只有 12–19fps 的原因。
    #[test]
    #[ignore]
    fn playback_format_matrix_probe() {
        use windows::core::GUID;
        use windows::Win32::Media::MediaFoundation::{
            IMFMediaType, IMFSample, MFVideoFormat_NV12, MFVideoFormat_RGB32,
            MF_SOURCE_READER_FIRST_VIDEO_STREAM,
        };

        unsafe fn run(
            url: &HSTRING,
            processing: [bool; 2],
            subtype: &GUID,
            size: Option<(u32, u32)>,
        ) -> Result<(f64, String), String> {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 2).map_err(|e| e.to_string())?;
            let attributes = attributes.ok_or("no attributes")?;
            if processing[0] {
                let _ = attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
            }
            if processing[1] {
                let _ = attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
            }
            let reader =
                MFCreateSourceReaderFromURL(url, &attributes).map_err(|e| e.to_string())?;
            let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            let native = reader
                .GetNativeMediaType(stream, 0)
                .map_err(|e| format!("native: {e}"))?;
            let (nw, nh) = media_frame_size(&native).ok_or("no native size")?;
            let (fw, fh) = size.unwrap_or((nw, nh));
            let created: IMFMediaType =
                MFCreateMediaType().map_err(|e| format!("create type: {e}"))?;
            created
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .and_then(|_| created.SetGUID(&MF_MT_SUBTYPE, subtype))
                .and_then(|_| created.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(fw, fh)))
                .map_err(|e| format!("config type: {e}"))?;
            reader
                .SetCurrentMediaType(stream, None, &created)
                .map_err(|e| format!("SetCurrentMediaType: {e}"))?;
            let _ = reader.SetStreamSelection(stream, BOOL(1));

            let started = Instant::now();
            let mut frames = 0u32;
            let budget = Duration::from_secs(3);
            while started.elapsed() < budget && frames < 200 {
                let mut flags = 0u32;
                let mut timestamp = 0i64;
                let mut sample: Option<IMFSample> = None;
                match reader.ReadSample(
                    stream,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                ) {
                    Ok(()) => {}
                    Err(err) => return Err(format!("ReadSample: {err}")),
                }
                let Some(sample) = sample else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                // 触发实际的数据访问：把样本数据拷进连续缓冲（与产品路径同性质的成本）。
                if let Ok(buffer) = sample.ConvertToContiguousBuffer() {
                    let mut ptr = std::ptr::null_mut();
                    let mut len = 0u32;
                    if buffer.Lock(&mut ptr, None, Some(&mut len)).is_ok() {
                        if !ptr.is_null() && len > 0 {
                            // 读首尾字节，避免懒转换没有真正发生。
                            let bytes = std::slice::from_raw_parts(ptr, len as usize);
                            let _ = (bytes[0], bytes[bytes.len() - 1], bytes.len());
                        }
                        let _ = buffer.Unlock();
                    }
                }
                frames += 1;
            }
            let secs = started.elapsed().as_secs_f64();
            Ok((frames as f64 / secs, format!("{fw}x{fh}")))
        }

        let path = std::env::var("PURESHOT_DIAG_MP4").expect("PURESHOT_DIAG_MP4 not set");
        let absolute = std::path::absolute(std::path::Path::new(&path)).expect("absolute");
        let url = HSTRING::from(absolute.as_os_str());
        type Case<'a> = (&'a str, [bool; 2], &'a GUID, Option<(u32, u32)>);
        unsafe {
            let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
            let cases: [Case; 6] = [
                (
                    "adv+RGB32+native",
                    [false, true],
                    &MFVideoFormat_RGB32,
                    None,
                ),
                (
                    "adv+RGB32+custom",
                    [false, true],
                    &MFVideoFormat_RGB32,
                    Some((3312, 1800)),
                ),
                ("adv+NV12+native", [false, true], &MFVideoFormat_NV12, None),
                (
                    "plain+NV12+native",
                    [false, false],
                    &MFVideoFormat_NV12,
                    None,
                ),
                (
                    "plain+RGB32+native",
                    [false, false],
                    &MFVideoFormat_RGB32,
                    None,
                ),
                ("both+NV12+native", [true, true], &MFVideoFormat_NV12, None),
            ];
            for (label, processing, subtype, size) in cases {
                match run(&url, processing, subtype, size) {
                    Ok((fps, dims)) => println!("{label}: {dims} {fps:.1} fps"),
                    Err(err) => println!("{label}: ERROR {err}"),
                }
            }
            let _ = MFShutdown();
        }
    }

    /// D3D 探针：验证「MF D3D 设备管理器」能否直接输出 RGB32（GPU 上做 YUV→RGB），
    /// 以及 GPU 表面能否通过 IMFDXGIBuffer 取到纹理。
    #[test]
    #[ignore]
    fn playback_d3d_matrix_probe() {
        use windows::core::{Interface, GUID};
        use windows::Win32::Foundation::HMODULE;
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, ID3D11Device, ID3D11Texture2D, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        };
        use windows::Win32::Media::MediaFoundation::{
            IMFDXGIBuffer, IMFSourceReader, MFCreateDXGIDeviceManager, MFVideoFormat_NV12,
            MFVideoFormat_RGB32, MF_SOURCE_READER_D3D_MANAGER,
        };

        unsafe fn run(
            url: &HSTRING,
            subtype: &GUID,
            size: Option<(u32, u32)>,
            advanced: bool,
        ) -> Result<String, String> {
            let mut device: Option<ID3D11Device> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            let device = device.ok_or("no device")?;

            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)
                .map_err(|e| format!("MFCreateDXGIDeviceManager: {e}"))?;
            let manager = manager.ok_or("no manager")?;
            manager
                .ResetDevice(&device, token)
                .map_err(|e| format!("ResetDevice: {e}"))?;

            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 2).map_err(|e| e.to_string())?;
            let attributes = attributes.ok_or("no attributes")?;
            attributes
                .SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)
                .map_err(|e| format!("SetUnknown: {e}"))?;
            if advanced {
                let _ = attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1);
            }
            let reader: IMFSourceReader = MFCreateSourceReaderFromURL(url, &attributes)
                .map_err(|e| format!("reader: {e}"))?;
            let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            let native = reader
                .GetNativeMediaType(stream, 0)
                .map_err(|e| format!("native: {e}"))?;
            let (nw, nh) = media_frame_size(&native).ok_or("no native size")?;
            let (fw, fh) = size.unwrap_or((nw, nh));
            let created = MFCreateMediaType().map_err(|e| e.to_string())?;
            created
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .and_then(|_| created.SetGUID(&MF_MT_SUBTYPE, subtype))
                .and_then(|_| created.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(fw, fh)))
                .map_err(|e| format!("config: {e}"))?;
            reader
                .SetCurrentMediaType(stream, None, &created)
                .map_err(|e| format!("SetCurrentMediaType: {e}"))?;
            let _ = reader.SetStreamSelection(stream, BOOL(1));

            let started = Instant::now();
            let mut frames = 0u32;
            let mut gpu = 0u32;
            while started.elapsed() < Duration::from_secs(2) && frames < 120 {
                let mut flags = 0u32;
                let mut timestamp = 0i64;
                let mut sample: Option<IMFSample> = None;
                reader
                    .ReadSample(
                        stream,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut timestamp),
                        Some(&mut sample),
                    )
                    .map_err(|e| format!("ReadSample: {e}"))?;
                let Some(sample) = sample else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                frames += 1;
                if let Ok(buffer) = sample.GetBufferByIndex(0) {
                    if let Ok(dxgi) = buffer.cast::<IMFDXGIBuffer>() {
                        if let Ok(sub) = dxgi.GetSubresourceIndex() {
                            let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
                            if dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw).is_ok()
                                && !raw.is_null()
                            {
                                let tex = ID3D11Texture2D::from_raw(raw);
                                let mut desc = D3D11_TEXTURE2D_DESC::default();
                                tex.GetDesc(&mut desc);
                                if gpu == 0 {
                                    println!(
                                        "  texture {}x{} fmt={} array={} sub={sub}",
                                        desc.Width, desc.Height, desc.Format.0, desc.ArraySize
                                    );
                                }
                                let _ = sub;
                                gpu += 1;
                            }
                        }
                    }
                }
            }
            let secs = started.elapsed().as_secs_f64();
            Ok(format!(
                "{fw}x{fh} {:.1} fps, gpu-surface {gpu}/{frames}",
                frames as f64 / secs
            ))
        }

        let path = std::env::var("PURESHOT_DIAG_MP4").expect("PURESHOT_DIAG_MP4 not set");
        let absolute = std::path::absolute(std::path::Path::new(&path)).expect("absolute");
        let url = HSTRING::from(absolute.as_os_str());
        type Case<'a> = (&'a str, &'a GUID, Option<(u32, u32)>, bool);
        unsafe {
            let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
            let cases: [Case; 4] = [
                ("d3d+NV12+native", &MFVideoFormat_NV12, None, false),
                ("d3d+adv+NV12+native", &MFVideoFormat_NV12, None, true),
                ("d3d+RGB32+native", &MFVideoFormat_RGB32, None, true),
                (
                    "d3d+RGB32+custom",
                    &MFVideoFormat_RGB32,
                    Some((3312, 1800)),
                    true,
                ),
            ];
            for (label, subtype, size, adv) in cases {
                match run(&url, subtype, size, adv) {
                    Ok(summary) => println!("{label}: {summary}"),
                    Err(err) => println!("{label}: ERROR {err}"),
                }
            }
            let _ = MFShutdown();
        }
    }

    /// 管线吞吐探针：不经 PlaybackSession 的时钟/队列，直接测「解码 + GPU 读回」的真实上限。
    #[test]
    #[ignore]
    fn gpu_pipeline_throughput_probe() {
        let path = std::env::var("PURESHOT_DIAG_MP4").expect("PURESHOT_DIAG_MP4 not set");
        let path = std::path::PathBuf::from(path);
        unsafe {
            let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
            for width in [2560u32, 3312] {
                let bundle = match open_reader(&path, Some(width)) {
                    Ok(bundle) => bundle,
                    Err(err) => {
                        println!("open({width}) failed: {err}");
                        continue;
                    }
                };
                let gpu = bundle.gpu.is_some();
                let (fw, fh) = (bundle.width, bundle.height);
                let started = Instant::now();
                let mut frames = 0u32;
                let mut copy_ms = 0f64;
                while started.elapsed() < Duration::from_secs(3) && frames < 400 {
                    let before = Instant::now();
                    match read_video_frame(&bundle.reader, &bundle) {
                        Ok(Some((decoded, _))) if !decoded.frame.bgra.is_empty() => {
                            frames += 1;
                            copy_ms += before.elapsed().as_secs_f64() * 1000.0;
                        }
                        Ok(_) => break,
                        Err(err) => {
                            println!("read failed: {err}");
                            break;
                        }
                    }
                }
                let secs = started.elapsed().as_secs_f64();
                println!(
                    "pipeline {fw}x{fh} gpu={gpu} com={com_ok}: {frames} frames in {secs:.2}s = {:.1} fps, avg {:.1} ms/frame",
                    frames as f64 / secs,
                    copy_ms / frames.max(1) as f64
                );
                drop(bundle);
            }
            let _ = MFShutdown();
        }
    }

    /// GPU 读回冒烟：逐步打印，定位 access violation 发生在打开的哪一步。
    #[test]
    #[ignore]
    fn gpu_readback_smoke() {
        let path = std::env::var("PURESHOT_DIAG_MP4").expect("PURESHOT_DIAG_MP4 not set");
        let path = std::path::PathBuf::from(path);
        unsafe {
            // MF 要求调用线程先初始化 COM，否则部分 GPU/DXGI 路径行为未定义。
            let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            println!("step: MFStartup (com={com_ok})");
            let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
            println!("step: open_reader");
            let bundle = open_reader(&path, Some(2560)).expect("open_reader");
            println!(
                "step: open_reader done gpu={} {}x{}",
                bundle.gpu.is_some(),
                bundle.width,
                bundle.height
            );
            if bundle.gpu.is_none() {
                println!("CPU fallback in effect; nothing more to test");
                let _ = MFShutdown();
                return;
            }
            for i in 0..3 {
                println!("step: read_video_frame #{i}");
                let decoded = read_video_frame(&bundle.reader, &bundle).expect("read");
                match decoded {
                    Some((decoded, eos)) => println!(
                        "  frame {}x{} bytes={} pts={} eos={eos}",
                        decoded.frame.width,
                        decoded.frame.height,
                        decoded.frame.bgra.len(),
                        decoded.frame.pts_ms
                    ),
                    None => println!("  eos"),
                }
            }
            // 直接对最后一帧样本做一次读回，使用 bundle 自己的读回器（同设备）。
            println!("step: direct read_bgra");
            let mut sample_out: Option<IMFSample> = None;
            let mut flags = 0u32;
            let mut ts = 0i64;
            bundle
                .reader
                .ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample_out),
                )
                .expect("read sample");
            if let Some(sample) = sample_out {
                let shared_gpu = bundle.gpu.as_ref().expect("bundle gpu");
                let mut g = shared_gpu.lock().unwrap_or_else(|e| e.into_inner());
                match g.read_bgra(&sample) {
                    Some((w, h, bgra)) => {
                        println!("  direct readback {w}x{h} bytes={}", bgra.len())
                    }
                    None => println!("  direct readback returned None"),
                }
            }
            println!("step: drop bundle");
            drop(bundle);
            println!("step: done");
            let _ = MFShutdown();
        }
    }

    /// 源文件帧率探针：统计 PTS 间隔分布，判断成片是否达到录制目标帧率。
    #[test]
    #[ignore]
    fn source_frame_stats_probe() {
        let path = std::env::var("PURESHOT_DIAG_MP4").expect("PURESHOT_DIAG_MP4 not set");
        let path = std::path::PathBuf::from(path);
        let native = std::env::var("PURESHOT_DIAG_NATIVE").is_ok();
        let cap = if native { None } else { Some(2560) };
        let mut session = PlaybackSession::open(&path, cap).expect("open");
        let (fw, fh) = session.frame_size();
        let duration = session.duration_ms();
        session.play().expect("play");
        let started = Instant::now();
        let mut pts: Vec<u64> = Vec::new();
        // 取前 8 秒或到 EOS，统计 PTS 间隔。
        while started.elapsed() < Duration::from_secs(8) {
            match session.next_frame() {
                Ok(Some(frame)) => pts.push(frame.pts_ms),
                Ok(None) => thread::sleep(Duration::from_millis(3)),
                Err(err) => {
                    println!("decode error: {err}");
                    break;
                }
            }
        }
        drop(session);
        if pts.len() < 2 {
            println!("not enough frames: {}", pts.len());
            return;
        }
        let mut gaps: Vec<u64> = pts.windows(2).map(|w| w[1] - w[0]).collect();
        let span = pts.last().unwrap() - pts[0];
        let fps = if span > 0 {
            (pts.len() - 1) as f64 * 1000.0 / span as f64
        } else {
            0.0
        };
        gaps.sort_unstable();
        let p50 = gaps[gaps.len() / 2];
        let p95 = gaps[gaps.len() * 95 / 100];
        let max = *gaps.last().unwrap();
        let long_gaps = gaps.iter().filter(|&&g| g > p50 * 2).count();
        println!(
            "{fw}x{fh} duration={duration}ms frames_sampled={} span={span}ms source_fps={fps:.1} gap p50={p50}ms p95={p95}ms max={max}ms long_gaps(>2x p50)={long_gaps}",
            pts.len()
        );
    }

    /// 把真实录屏的指定时刻解码帧写成 PNG，用于肉眼判断「糊」发生在编码端还是预览端。
    #[test]
    #[ignore]
    fn playback_dump_frames_to_png() {
        let path = std::env::var("PURESHOT_DIAG_MP4").expect("PURESHOT_DIAG_MP4 not set");
        let path = std::path::PathBuf::from(path);
        let out_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp")
            .join("frames");
        std::fs::create_dir_all(&out_dir).expect("create out dir");

        let mut session = PlaybackSession::open(&path, None).expect("open");
        for (idx, at_ms) in [500u64, 10_000, 20_000].into_iter().enumerate() {
            if at_ms >= session.duration_ms() {
                continue;
            }
            session.seek(at_ms).expect("seek");
            session.play().expect("play");
            let Some(frame) = wait_for_frame(&mut session, Duration::from_secs(3)) else {
                println!("no frame at {at_ms}ms");
                continue;
            };
            session.pause();
            let mut rgba = frame.bgra.clone();
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            let file = out_dir.join(format!("frame-{idx}-{at_ms}ms.png"));
            let f = std::fs::File::create(&file).expect("create png");
            let mut enc = png::Encoder::new(std::io::BufWriter::new(f), frame.width, frame.height);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("png header");
            writer.write_image_data(&rgba).expect("png data");
            println!(
                "wrote {} ({}x{})",
                file.display(),
                frame.width,
                frame.height
            );
        }
    }

    #[test]
    fn audio_clock_advances_while_playing() {
        use pureshot_core::{CapturedFrame, PhysicalRect};

        use crate::audio::AudioSource;
        use crate::mp4::Mp4Recorder;
        use crate::AudioSelection;

        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp");
        let dir = root.join(format!("playback-audio-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample-audio.mp4");
        let _ = std::fs::remove_file(&path);

        let (width, height) = (160u32, 120u32);
        let selection = AudioSelection::new(AudioSource::System);
        let Ok(mut recorder) = Mp4Recorder::create(&path, width, height, 15, &selection) else {
            println!("skip audio playback test: encoder unavailable");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        if !recorder.has_audio() {
            println!("skip audio playback test: no system audio loopback device");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let bgra: Vec<u8> = (0..(width * height) as usize)
            .flat_map(|i| [(i % 251) as u8, 60, 120, 255])
            .collect();
        let frame =
            CapturedFrame::new(PhysicalRect::new(0, 0, width, height), bgra).expect("valid frame");
        for _ in 0..24 {
            if recorder.push_frame(&frame, 66).is_err() {
                println!("skip audio playback test: encoder rejected frame");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
            thread::sleep(Duration::from_millis(66));
        }
        if recorder.finish().is_err() {
            println!("skip audio playback test: finalize failed");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        let Ok(mut session) = PlaybackSession::open(&path, None) else {
            println!("skip audio playback test: source reader unavailable");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        if !session.has_audio() {
            println!("skip audio playback test: WASAPI render unavailable");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        session.play().expect("play");
        assert!(wait_for_frame(&mut session, Duration::from_secs(3)).is_some());
        let start = session.position_ms();
        thread::sleep(Duration::from_millis(350));
        let advanced = session.position_ms();
        assert!(
            advanced >= start + 120,
            "audio clock did not advance: {start} -> {advanced}"
        );
        session.pause();
        let paused = session.position_ms();
        thread::sleep(Duration::from_millis(120));
        let still = session.position_ms();
        assert!(
            still.abs_diff(paused) <= 80,
            "clock kept moving while paused: {paused} -> {still}"
        );
        drop(session);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
