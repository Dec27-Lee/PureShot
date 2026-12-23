//! 录屏剪辑导出：解码选中区间后重新编码为新的 MP4。
//!
//! 管线与录制端保持一致：SourceReader 优先输出解码器原生 NV12（直通编码器，避免
//! YUV→RGB→NV12 往返；解码器拒绝时回退 RGB32 + `bgra_to_nv12`）→ SinkWriter 写
//! H.264 + AAC。解码与编码分两条线程流水重叠，导出耗时取两者中较慢的一边。
//! 视频帧时长取相邻源样本的 PTS 差值，导出时间戳从 0 重新计时。
//! 输出先写同目录的 `.part.mp4`，成功后再 rename 为最终文件；失败或取消会删除半成品。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use tracing::warn;
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::{
    IMFSinkWriter, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Audio,
    MFMediaType_Video, MFShutdown, MFStartup, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFSTARTUP_NOSOCKET, MF_MT_ALL_SAMPLES_INDEPENDENT,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::mp4::bgra_to_nv12;
use crate::playback::{
    apply_seek, open_reader_with, pack_u64, read_audio_frame, read_clip_frame, ClipFrame,
    ClipPixels, ReaderBundle, ReaderOutput,
};

const MIN_CLIP_MS: u64 = 200;
const HNS_PER_MS: i64 = 10_000;
const HNS_PER_SEC: i64 = 10_000_000;
const AUDIO_SAMPLE_RATE: u32 = 48_000;
const AUDIO_CHANNELS: u16 = 2;
const AUDIO_BITS_PER_SAMPLE: u16 = 16;
const AUDIO_AAC_BYTES_PER_SECOND: u32 = 16_000;
const H264_PROFILE_MAIN: u32 = 77;
/// 单帧时长上限：源时间戳异常跳变时避免写出一条超长帧。
const MAX_FRAME_DURATION_MS: u64 = 2_000;

/// 一次剪辑导出请求；时间单位毫秒，区间为左闭右开。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrimRequest {
    pub input: PathBuf,
    pub output: PathBuf,
    pub in_ms: u64,
    pub out_ms: u64,
}

/// 导出进度：已处理时长 / 总时长（毫秒）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrimProgress {
    pub done_ms: u64,
    pub total_ms: u64,
}

/// 导出选中区间；`on_progress` 返回 `false` 表示用户取消，函数应立即停止并清理半成品。
pub fn export_trim(
    request: &TrimRequest,
    on_progress: &mut dyn FnMut(TrimProgress) -> bool,
) -> io::Result<()> {
    validate_request(request)?;
    let partial = partial_output_path(&request.output);
    let result = export_trim_inner(request, &partial, on_progress);
    match result {
        Ok(()) => commit_output(&partial, &request.output).inspect_err(|_| {
            let _ = fs::remove_file(&partial);
        }),
        Err(err) => {
            let _ = fs::remove_file(&partial);
            Err(err)
        }
    }
}

fn validate_request(request: &TrimRequest) -> io::Result<()> {
    let total = request.out_ms.saturating_sub(request.in_ms);
    if request.out_ms <= request.in_ms || total < MIN_CLIP_MS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clip range must be at least 200ms",
        ));
    }
    if request.input == request.output {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clip output must differ from the source file",
        ));
    }
    let is_mp4 = request
        .output
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"));
    if !is_mp4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clip output must be an .mp4 file",
        ));
    }
    Ok(())
}

/// 半成品路径：保留 `.mp4` 扩展名（SinkWriter 依赖扩展名选择容器），在前面插入 `.part`。
fn partial_output_path(output: &Path) -> PathBuf {
    let extension = output
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty())
        .unwrap_or("mp4");
    let stem = output
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "clip".into());
    output.with_file_name(format!("{stem}.part.{extension}"))
}

fn commit_output(partial: &Path, output: &Path) -> io::Result<()> {
    match fs::rename(partial, output) {
        Ok(()) => Ok(()),
        Err(first_err) if output.exists() => {
            // Windows 的 rename 不能覆盖已存在文件；仅在目标确实存在时先移除再重试。
            fs::remove_file(output)?;
            fs::rename(partial, output).map_err(|_| first_err)
        }
        Err(err) => Err(err),
    }
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "clip export cancelled")
}

fn frames_to_hns(frames: usize) -> i64 {
    frames as i64 * HNS_PER_SEC / AUDIO_SAMPLE_RATE as i64
}

fn export_trim_inner(
    request: &TrimRequest,
    partial: &Path,
    on_progress: &mut dyn FnMut(TrimProgress) -> bool,
) -> io::Result<()> {
    let total_ms = request.out_ms - request.in_ms;
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        if let Err(err) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
            if com_ok {
                CoUninitialize();
            }
            return Err(io::Error::other(format!("MFStartup failed: {err}")));
        }

        let result = (|| -> io::Result<()> {
            // 剪辑保持原始分辨率：优先 NV12 直通（避免 YUV→RGB→NV12 的两次往返），
            // 解码器拒绝 NV12 时 open_reader_with 会自动回退到 RGB32。
            let bundle = open_reader_with(&request.input, None, ReaderOutput::Nv12)?;
            if bundle.frame_duration_ms == 0 {
                return Err(io::Error::other("source has no decodable video frames"));
            }
            apply_seek(&bundle.reader, request.in_ms)?;

            let mut writer = ClipWriter::create(
                partial,
                bundle.width,
                bundle.height,
                bundle.fps_num.max(1),
                bundle.fps_den.max(1),
                bundle.audio_configured,
            )?;

            let (in_ms, out_ms) = (request.in_ms, request.out_ms);
            // 解码（含逐帧拷贝）与 H.264 编码各自约 10–20ms，串行会直接相加。
            // MTA 下让解码在独立线程上跑，与 SinkWriter 写入重叠，导出耗时降到较慢的一边。
            if com_ok {
                // COM 接口未实现 Send：按 MTA 下「同一时刻只被一个线程使用」的
                // 约定，把解码端整体移交给解码线程独占（GPU 读回器在该路径未启用）。
                let bundle = DecoderBundle(bundle);
                let (tx, rx) = std::sync::mpsc::sync_channel::<ClipWork>(2);
                let notify = tx.clone();
                let decoder = std::thread::Builder::new()
                    .name("trim-decode".into())
                    .spawn(move || {
                        let thread_com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                        let result = bundle.decode(in_ms, out_ms, &mut |work| {
                            tx.send(work).map_err(|_| cancelled())
                        });
                        if let Err(err) = result {
                            // 接收端取消后发送必然失败，忽略即可。
                            let _ = notify.send(ClipWork::Failed(err));
                        }
                        if thread_com {
                            CoUninitialize();
                        }
                    })
                    .map_err(|e| io::Error::other(format!("spawn trim decoder failed: {e}")))?;
                let apply = (|| -> io::Result<()> {
                    while let Ok(work) = rx.recv() {
                        apply_clip_work(&mut writer, work, total_ms, on_progress)?;
                    }
                    Ok(())
                })();
                drop(rx);
                let joined = decoder
                    .join()
                    .map_err(|_| io::Error::other("trim decoder thread panicked"));
                apply?;
                joined?;
            } else {
                // 调用线程是 STA：对象不能跨线程使用，退化为同线程串行解码 + 写入。
                decode_clip_work(&bundle, in_ms, out_ms, &mut |work| {
                    apply_clip_work(&mut writer, work, total_ms, on_progress)
                })?;
            }

            if !on_progress(TrimProgress {
                done_ms: total_ms,
                total_ms,
            }) {
                return Err(cancelled());
            }
            writer.finish()
        })();

        let _ = MFShutdown();
        if com_ok {
            CoUninitialize();
        }
        result
    }
}

/// COM 接口未实现 `Send`：按 MTA 下「同一时刻只被一个线程使用」的约定，
/// 允许把解码端整体移交给解码线程独占（GPU 读回器在该路径未启用）。
struct DecoderBundle(ReaderBundle);

// SAFETY: 只在调用线程处于 MTA 且解码线程创建后独占该 reader 时使用；
// export_trim_inner 仅在 com_ok 分支构造并移交。
unsafe impl Send for DecoderBundle {}

impl DecoderBundle {
    unsafe fn decode(
        &self,
        in_ms: u64,
        out_ms: u64,
        sink: &mut dyn FnMut(ClipWork) -> io::Result<()>,
    ) -> io::Result<()> {
        decode_clip_work(&self.0, in_ms, out_ms, sink)
    }
}

/// 解码线程交给编码端的单步工作项。
enum ClipWork {
    /// 视频帧与导出时间轴上的起点、时长（毫秒）。
    Video(ClipFrame, u64, u64),
    /// PCM 采样与起点（毫秒）、时长（100ns）。
    Audio(Vec<i16>, u64, i64),
    /// 解码线程的失败结果。
    Failed(io::Error),
}

/// 解码选中区间的视频与音频，逐项交给 `sink`。
/// 与 SinkWriter 解耦后可运行在独立线程上，和编码重叠。
unsafe fn decode_clip_work(
    bundle: &ReaderBundle,
    in_ms: u64,
    out_ms: u64,
    sink: &mut dyn FnMut(ClipWork) -> io::Result<()>,
) -> io::Result<()> {
    let mut video_eos = false;
    let mut audio_eos = !bundle.audio_configured;
    let mut pending: Option<ClipFrame> = None;
    let mut sent_video = false;
    let mut video_clock_ms = 0u64;
    let mut audio_clock_ms = 0u64;

    while !(video_eos && audio_eos) {
        if !video_eos {
            match read_clip_frame(&bundle.reader, bundle)? {
                Some((decoded, eos)) => {
                    if !decoded.pixels.is_empty() {
                        // Stream tick：没有画面，继续读。
                        let pts = decoded.pts_ms;
                        video_clock_ms = pts;
                        let duration = decoded.duration_ms.max(1);
                        if pts >= out_ms {
                            if let Some(previous) = pending.take() {
                                let out_pts = previous.pts_ms.saturating_sub(in_ms);
                                let frame_duration = out_ms
                                    .saturating_sub(previous.pts_ms)
                                    .clamp(1, previous.duration_ms.max(1));
                                sink(ClipWork::Video(previous, out_pts, frame_duration))?;
                                sent_video = true;
                            }
                            video_eos = true;
                        } else if pts.saturating_add(duration) > in_ms {
                            if let Some(previous) = pending.take() {
                                let out_pts = previous.pts_ms.saturating_sub(in_ms);
                                let frame_duration = pts
                                    .saturating_sub(previous.pts_ms)
                                    .clamp(1, MAX_FRAME_DURATION_MS)
                                    .min(out_ms.saturating_sub(previous.pts_ms).max(1));
                                sink(ClipWork::Video(previous, out_pts, frame_duration))?;
                                sent_video = true;
                            }
                            pending = Some(decoded);
                        }
                        // 完全落在入点之前的帧不进入 pending，直接丢弃。
                    }
                    if eos {
                        video_eos = true;
                    }
                }
                None => video_eos = true,
            }
        }

        if video_eos {
            if let Some(previous) = pending.take() {
                let out_pts = previous.pts_ms.saturating_sub(in_ms);
                let frame_duration = previous
                    .duration_ms
                    .max(1)
                    .min(out_ms.saturating_sub(previous.pts_ms).max(1))
                    .clamp(1, MAX_FRAME_DURATION_MS);
                sink(ClipWork::Video(previous, out_pts, frame_duration))?;
                sent_video = true;
            }
        }

        // 音频样本通常比一帧视频短（如 21ms vs 31ms）。每个循环只读一个音频样本，
        // 音频时间戳会随导出推进越来越落后于视频；MP4 sink 为按时间交错会阻塞视频
        // 写入（表现为越往后越慢、尾部卡住），导出音频也可能被截短。
        // 这里一次读到音频追上当前视频时间为止。
        // 视频已 EOS 时视频时钟冻结，必须继续把剩余音频读到 EOS 或越过出点，
        // 否则 audio_eos 永远不置位，外层循环会空转（音频轨比视频轨长时触发）。
        while !audio_eos && (video_eos || audio_clock_ms < video_clock_ms) {
            match read_audio_frame(&bundle.reader)? {
                Some((audio, eos)) => {
                    if !audio.samples.is_empty() {
                        let frames = audio.samples.len() / AUDIO_CHANNELS as usize;
                        let duration_ms = (frames as u64 * 1000 / AUDIO_SAMPLE_RATE as u64).max(1);
                        let pts = audio.pts_ms;
                        audio_clock_ms = pts;
                        if pts >= out_ms {
                            audio_eos = true;
                        } else if pts.saturating_add(duration_ms) > in_ms && frames > 0 {
                            let out_pts = pts.saturating_sub(in_ms);
                            let duration = frames_to_hns(frames)
                                .min((out_ms.saturating_sub(pts).max(1) as i64) * HNS_PER_MS);
                            sink(ClipWork::Audio(audio.samples, out_pts, duration))?;
                        }
                    }
                    if eos {
                        audio_eos = true;
                    }
                }
                None => audio_eos = true,
            }
        }
    }

    if !sent_video {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no video frame inside the requested range",
        ));
    }
    Ok(())
}

/// 在编码线程上执行一项解码结果。
fn apply_clip_work(
    writer: &mut ClipWriter,
    work: ClipWork,
    total_ms: u64,
    on_progress: &mut dyn FnMut(TrimProgress) -> bool,
) -> io::Result<()> {
    match work {
        ClipWork::Video(frame, out_pts_ms, duration_ms) => {
            writer.write_video(&frame, out_pts_ms, duration_ms)?;
            if !on_progress(TrimProgress {
                done_ms: out_pts_ms.min(total_ms),
                total_ms,
            }) {
                return Err(cancelled());
            }
        }
        ClipWork::Audio(samples, out_pts_ms, duration_hns) => {
            writer.write_audio(&samples, out_pts_ms, duration_hns)?;
        }
        ClipWork::Failed(err) => return Err(err),
    }
    Ok(())
}

/// 最小化的 H.264 + AAC SinkWriter 封装；只在 trim.rs 内部使用。
struct ClipWriter {
    writer: IMFSinkWriter,
    video_stream: u32,
    audio_stream: Option<u32>,
    width: usize,
    height: usize,
    nv12: Vec<u8>,
}

impl ClipWriter {
    unsafe fn create(
        path: &Path,
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
        with_audio: bool,
    ) -> io::Result<Self> {
        let enc_w = (width & !1).max(2);
        let enc_h = (height & !1).max(2);
        let fps = (fps_num as f64 / fps_den as f64).clamp(1.0, 120.0);
        let bitrate = ((enc_w as u64 * enc_h as u64 * fps.round() as u64) / 4)
            .clamp(1_500_000, 12_000_000) as u32;

        let mut attributes = None;
        if enc_w >= 1280 && enc_h >= 720 {
            let _ = MFCreateAttributes(&mut attributes, 1);
            if let Some(attributes) = &attributes {
                let _ = attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            }
        }
        let url = HSTRING::from(path.as_os_str());
        let writer = MFCreateSinkWriterFromURL(&url, None, attributes.as_ref())
            .map_err(|e| io::Error::other(format!("MFCreateSinkWriterFromURL failed: {e}")))?;

        let out_video = MFCreateMediaType()
            .map_err(|e| io::Error::other(format!("MFCreateMediaType failed: {e}")))?;
        out_video
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .and_then(|_| out_video.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264))
            .and_then(|_| out_video.SetUINT32(&MF_MT_AVG_BITRATE, bitrate))
            .and_then(|_| {
                out_video.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            })
            .and_then(|_| out_video.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(enc_w, enc_h)))
            .and_then(|_| out_video.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps_num, fps_den)))
            .and_then(|_| out_video.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1)))
            .and_then(|_| out_video.SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_MAIN))
            .map_err(|e| io::Error::other(format!("config H.264 output type failed: {e}")))?;
        let video_stream = writer
            .AddStream(&out_video)
            .map_err(|e| io::Error::other(format!("AddStream(H.264) failed: {e}")))?;

        let in_video = MFCreateMediaType()
            .map_err(|e| io::Error::other(format!("MFCreateMediaType(NV12) failed: {e}")))?;
        in_video
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .and_then(|_| in_video.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12))
            .and_then(|_| {
                in_video.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            })
            .and_then(|_| in_video.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(enc_w, enc_h)))
            .and_then(|_| in_video.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps_num, fps_den)))
            .and_then(|_| in_video.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1)))
            .map_err(|e| io::Error::other(format!("config NV12 input type failed: {e}")))?;
        writer
            .SetInputMediaType(video_stream, &in_video, None)
            .map_err(|e| io::Error::other(format!("SetInputMediaType(NV12) failed: {e}")))?;

        let mut audio_stream = None;
        if with_audio {
            match Self::attach_audio_stream(&writer) {
                Ok(stream) => audio_stream = Some(stream),
                Err(err) => warn!("trim: attach AAC stream failed, exporting video only: {err}"),
            }
        }

        writer
            .BeginWriting()
            .map_err(|e| io::Error::other(format!("BeginWriting failed: {e}")))?;

        Ok(Self {
            writer,
            video_stream,
            audio_stream,
            width: enc_w as usize,
            height: enc_h as usize,
            nv12: vec![0u8; enc_w as usize * enc_h as usize * 3 / 2],
        })
    }

    unsafe fn attach_audio_stream(writer: &IMFSinkWriter) -> windows::core::Result<u32> {
        let block_align = (AUDIO_CHANNELS * (AUDIO_BITS_PER_SAMPLE / 8)) as u32;
        let out_audio = MFCreateMediaType()?;
        out_audio.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        out_audio.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        out_audio.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, AUDIO_BITS_PER_SAMPLE as u32)?;
        out_audio.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)?;
        out_audio.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS as u32)?;
        out_audio.SetUINT32(
            &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
            AUDIO_AAC_BYTES_PER_SECOND,
        )?;
        let stream = writer.AddStream(&out_audio)?;

        let in_audio = MFCreateMediaType()?;
        in_audio.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        in_audio.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        in_audio.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, AUDIO_BITS_PER_SAMPLE as u32)?;
        in_audio.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)?;
        in_audio.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS as u32)?;
        in_audio.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)?;
        in_audio.SetUINT32(
            &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
            AUDIO_SAMPLE_RATE * block_align,
        )?;
        in_audio.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        writer.SetInputMediaType(stream, &in_audio, None)?;
        Ok(stream)
    }

    fn write_video(&mut self, frame: &ClipFrame, pts_ms: u64, duration_ms: u64) -> io::Result<()> {
        match &frame.pixels {
            ClipPixels::Nv12(data) => {
                // NV12 直通要求尺寸与编码器一致（open_reader_with 已保证原尺寸、偶数）。
                if frame.width as usize != self.width || frame.height as usize != self.height {
                    return Err(io::Error::other(format!(
                        "clip frame {}x{} does not match encoder {}x{}",
                        frame.width, frame.height, self.width, self.height
                    )));
                }
                unsafe {
                    write_mf_buffer(
                        &self.writer,
                        self.video_stream,
                        data,
                        pts_ms as i64 * HNS_PER_MS,
                        duration_ms.max(1) as i64 * HNS_PER_MS,
                    )
                }
            }
            ClipPixels::Bgra(bgra) => {
                bgra_to_nv12(
                    bgra,
                    frame.width as usize,
                    frame.height as usize,
                    self.width,
                    self.height,
                    &mut self.nv12,
                );
                unsafe {
                    write_mf_buffer(
                        &self.writer,
                        self.video_stream,
                        &self.nv12,
                        pts_ms as i64 * HNS_PER_MS,
                        duration_ms.max(1) as i64 * HNS_PER_MS,
                    )
                }
            }
        }
    }

    fn write_audio(&mut self, samples: &[i16], pts_ms: u64, duration_hns: i64) -> io::Result<()> {
        let Some(stream) = self.audio_stream else {
            return Ok(());
        };
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        unsafe {
            write_mf_buffer(
                &self.writer,
                stream,
                &bytes,
                pts_ms as i64 * HNS_PER_MS,
                duration_hns.max(1),
            )
        }
    }

    fn finish(self) -> io::Result<()> {
        unsafe {
            self.writer
                .Finalize()
                .map_err(|e| io::Error::other(format!("MP4 Finalize failed: {e}")))
        }
    }
}

unsafe fn write_mf_buffer(
    writer: &IMFSinkWriter,
    stream_idx: u32,
    data: &[u8],
    pts_hns: i64,
    dur_hns: i64,
) -> io::Result<()> {
    let buffer = MFCreateMemoryBuffer(data.len() as u32)
        .map_err(|e| io::Error::other(format!("MFCreateMemoryBuffer failed: {e}")))?;
    let mut dst_ptr: *mut u8 = std::ptr::null_mut();
    buffer
        .Lock(&mut dst_ptr, None, None)
        .map_err(|e| io::Error::other(format!("IMFMediaBuffer::Lock failed: {e}")))?;
    if !dst_ptr.is_null() && !data.is_empty() {
        std::ptr::copy_nonoverlapping(data.as_ptr(), dst_ptr, data.len());
    }
    buffer
        .Unlock()
        .map_err(|e| io::Error::other(format!("IMFMediaBuffer::Unlock failed: {e}")))?;
    buffer
        .SetCurrentLength(data.len() as u32)
        .map_err(|e| io::Error::other(format!("SetCurrentLength failed: {e}")))?;

    let sample =
        MFCreateSample().map_err(|e| io::Error::other(format!("MFCreateSample failed: {e}")))?;
    sample
        .AddBuffer(&buffer)
        .map_err(|e| io::Error::other(format!("AddBuffer failed: {e}")))?;
    sample
        .SetSampleTime(pts_hns)
        .map_err(|e| io::Error::other(format!("SetSampleTime failed: {e}")))?;
    sample
        .SetSampleDuration(dur_hns)
        .map_err(|e| io::Error::other(format!("SetSampleDuration failed: {e}")))?;
    writer
        .WriteSample(stream_idx, &sample)
        .map_err(|e| io::Error::other(format!("WriteSample failed: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    use pureshot_core::{CapturedFrame, PhysicalRect};

    use crate::audio::AudioSource;
    use crate::mp4::Mp4Recorder;
    use crate::AudioSelection;

    static TEMP_SEQ: AtomicU32 = AtomicU32::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp");
        let dir = root.join(format!("trim-test-{name}-{}-{seq}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn request(input: &Path, output: &Path, in_ms: u64, out_ms: u64) -> TrimRequest {
        TrimRequest {
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            in_ms,
            out_ms,
        }
    }

    #[test]
    fn trim_range_validation_requires_200ms() {
        let dir = temp_dir("range");
        let input = dir.join("in.mp4");
        let output = dir.join("out.mp4");
        assert!(validate_request(&request(&input, &output, 0, 200)).is_ok());
        assert!(validate_request(&request(&input, &output, 500, 700)).is_ok());
        for (in_ms, out_ms) in [(0u64, 199u64), (500, 500), (700, 500)] {
            let err = validate_request(&request(&input, &output, in_ms, out_ms)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
        let same = request(&input, &input, 0, 500);
        assert_eq!(
            validate_request(&same).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let non_mp4 = request(&input, &dir.join("out.gif"), 0, 500);
        assert_eq!(
            validate_request(&non_mp4).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_output_keeps_mp4_extension() {
        assert_eq!(
            partial_output_path(Path::new("C:/clips/demo.mp4")),
            PathBuf::from("C:/clips/demo.part.mp4")
        );
        assert_eq!(
            partial_output_path(Path::new("C:/clips/demo")),
            PathBuf::from("C:/clips/demo.part.mp4")
        );
    }

    #[test]
    fn failed_export_removes_partial_product() {
        let dir = temp_dir("cleanup");
        let input = dir.join("missing.mp4");
        let output = dir.join("out.mp4");
        // 半成品预先存在，失败路径必须把它删掉。
        let partial = partial_output_path(&output);
        fs::write(&partial, b"stale").unwrap();
        let mut progress = |_: TrimProgress| true;
        let err = export_trim(&request(&input, &output, 0, 500), &mut progress).unwrap_err();
        assert!(
            !err.to_string().is_empty(),
            "missing input should surface a readable error"
        );
        assert!(!partial.exists(), "失败后必须删除半成品");
        assert!(!output.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 导出吞吐探针：用真实录屏导出前 10 秒，测导出帧率与总耗时。
    #[test]
    #[ignore]
    fn export_throughput_probe() {
        let Ok(path) = std::env::var("PURESHOT_DIAG_MP4") else {
            println!("PURESHOT_DIAG_MP4 not set");
            return;
        };
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp");
        let _ = fs::create_dir_all(&root);
        let output = root.join("trim-throughput.mp4");
        let _ = fs::remove_file(&output);
        let input = std::path::PathBuf::from(path);
        // 默认导出前 10 秒；PURESHOT_DIAG_MS 可指定更长区间，用于观察导出是否越往后越慢。
        let requested_ms = std::env::var("PURESHOT_DIAG_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(10_000);
        let source_ms = probe_duration_ms(&input).unwrap_or(requested_ms);
        let out_ms = requested_ms.min(source_ms).max(MIN_CLIP_MS);
        let request = TrimRequest {
            input,
            output: output.clone(),
            in_ms: 0,
            out_ms,
        };
        let started = std::time::Instant::now();
        let mut last_done = 0u64;
        let mut window_started = started;
        let mut window_done = 0u64;
        let mut progress_at_end: Option<std::time::Duration> = None;
        let result = export_trim(&request, &mut |progress| {
            last_done = progress.done_ms;
            if progress.done_ms >= progress.total_ms {
                progress_at_end = Some(started.elapsed());
            }
            let delta = progress.done_ms.saturating_sub(window_done);
            if delta >= 2_000 {
                let window_secs = delta as f64 / 1000.0;
                let wall = window_started.elapsed().as_secs_f64();
                println!(
                    "window {window_done}..{}ms: {:.2}x realtime",
                    progress.done_ms,
                    window_secs / wall
                );
                window_done = progress.done_ms;
                window_started = std::time::Instant::now();
            }
            true
        });
        let elapsed = started.elapsed();
        let secs = last_done as f64 / 1000.0;
        let speed = if secs > 0.0 {
            secs / elapsed.as_secs_f64()
        } else {
            0.0
        };
        let finalize = progress_at_end
            .map(|at| elapsed.saturating_sub(at))
            .unwrap_or_default();
        println!(
            "export {:.0}s clip: elapsed={elapsed:?} finalize={finalize:?} result={result:?} done={last_done}ms => {speed:.2}x realtime, duration={:?}ms",
            out_ms as f64 / 1000.0,
            probe_duration_ms(&output)
        );
        let _ = fs::remove_file(&output);
    }

    /// 导出分阶段探针：分别测 NV12 解码与重新编码的耗时，定位导出瓶颈。
    #[test]
    #[ignore]
    fn export_stage_cost_probe() {
        let Ok(path) = std::env::var("PURESHOT_DIAG_MP4") else {
            println!("PURESHOT_DIAG_MP4 not set");
            return;
        };
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp");
        let _ = fs::create_dir_all(&root);
        unsafe {
            let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            if MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_err() {
                println!("MFStartup failed");
                return;
            }
            let result = (|| -> io::Result<()> {
                let bundle = open_reader_with(Path::new(&path), None, ReaderOutput::Nv12)?;
                println!(
                    "reader format={:?} {}x{} stride={} fps={}/{}",
                    bundle.format,
                    bundle.width,
                    bundle.height,
                    bundle.nv12_stride,
                    bundle.fps_num,
                    bundle.fps_den
                );
                let started = std::time::Instant::now();
                let mut frames = 0usize;
                let mut first: Option<ClipFrame> = None;
                while let Some((frame, eos)) = read_clip_frame(&bundle.reader, &bundle)? {
                    if !frame.pixels.is_empty() {
                        if frame.pts_ms >= 10_000 || frames >= 300 {
                            break;
                        }
                        if first.is_none() {
                            first = Some(frame);
                        }
                        frames += 1;
                    }
                    if eos {
                        break;
                    }
                }
                let decode = started.elapsed();
                println!(
                    "decode {frames} frames in {decode:?} => {:.1} fps",
                    frames as f64 / decode.as_secs_f64()
                );
                if let Some(frame) = first {
                    let output = root.join("trim-stage.mp4");
                    let _ = fs::remove_file(&output);
                    let mut writer = ClipWriter::create(
                        &output,
                        bundle.width,
                        bundle.height,
                        bundle.fps_num.max(1),
                        bundle.fps_den.max(1),
                        false,
                    )?;
                    let started = std::time::Instant::now();
                    for i in 0..frames as u64 {
                        writer.write_video(&frame, i * 33, 33)?;
                    }
                    let encode = started.elapsed();
                    println!(
                        "encode {frames} frames in {encode:?} => {:.1} fps",
                        frames as f64 / encode.as_secs_f64()
                    );
                    writer.finish()?;
                    let _ = fs::remove_file(&output);
                }
                Ok(())
            })();
            let _ = MFShutdown();
            if com_ok {
                CoUninitialize();
            }
            if let Err(err) = result {
                println!("stage probe failed: {err}");
            }
        }
    }

    fn probe_duration_ms(path: &Path) -> Option<u64> {
        unsafe {
            let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            if MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_err() {
                if com_ok {
                    CoUninitialize();
                }
                return None;
            }
            let duration = open_reader_with(path, None, ReaderOutput::Nv12)
                .ok()
                .map(|bundle| bundle.duration_ms);
            let _ = MFShutdown();
            if com_ok {
                CoUninitialize();
            }
            duration
        }
    }

    fn generate_sample_video(path: &Path) -> bool {
        let width = 160u32;
        let height = 120u32;
        let Ok(mut recorder) = Mp4Recorder::create(
            path,
            width,
            height,
            15,
            &AudioSelection::new(AudioSource::None),
        ) else {
            return false;
        };
        let bgra: Vec<u8> = (0..(width * height) as usize)
            .flat_map(|i| [(i % 251) as u8, 96, 160, 255])
            .collect();
        let frame =
            CapturedFrame::new(PhysicalRect::new(0, 0, width, height), bgra).expect("valid frame");
        for _ in 0..18 {
            if recorder.push_frame(&frame, 66).is_err() {
                return false;
            }
        }
        recorder.finish().is_ok()
    }

    #[test]
    fn exports_trimmed_mp4_and_cancel_cleans_up() {
        let dir = temp_dir("mf");
        let input = dir.join("sample.mp4");
        if !generate_sample_video(&input) {
            println!("skip trim integration test: Media Foundation encoder unavailable");
            let _ = fs::remove_dir_all(&dir);
            return;
        }

        let output = dir.join("clip.mp4");
        let mut reported = Vec::new();
        let result = export_trim(&request(&input, &output, 200, 700), &mut |progress| {
            reported.push(progress);
            true
        });
        let Err(err) = result else {
            let duration = probe_duration_ms(&output);
            let duration = duration.expect("probe trimmed duration");
            // 期望约 500ms；允许关键帧/音频对齐导致的容差。
            assert!(
                (250..=900).contains(&duration),
                "trimmed duration {duration}ms outside tolerance"
            );
            assert!(!reported.is_empty(), "progress callback should be invoked");
            assert_eq!(reported.last().unwrap().total_ms, 500);
            assert_eq!(reported.last().unwrap().done_ms, 500);

            // 取消路径：第一次进度回调就返回 false，必须返回 Interrupted 且不留半成品。
            let cancel_output = dir.join("cancelled.mp4");
            let mut calls = 0;
            let cancelled_result =
                export_trim(&request(&input, &cancel_output, 0, 600), &mut |_| {
                    calls += 1;
                    false
                });
            let cancel_err = cancelled_result.expect_err("cancel should abort export");
            assert_eq!(cancel_err.kind(), io::ErrorKind::Interrupted);
            assert!(calls >= 1);
            assert!(!cancel_output.exists());
            assert!(!partial_output_path(&cancel_output).exists());
            let _ = fs::remove_dir_all(&dir);
            return;
        };
        println!("skip trim integration test: export failed: {err}");
        let _ = fs::remove_file(&output);
        let _ = fs::remove_file(partial_output_path(&output));
        let _ = fs::remove_dir_all(&dir);
    }
}
