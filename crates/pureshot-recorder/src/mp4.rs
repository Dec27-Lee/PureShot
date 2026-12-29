use std::io;
use std::path::Path;

use pureshot_core::CapturedFrame;
use tracing::warn;
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::{
    IMFSinkWriter, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateAttributes, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Audio,
    MFMediaType_Video, MFShutdown, MFStartup, MFVideoFormat_H264, MFVideoFormat_HEVC,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFSTARTUP_NOSOCKET,
    MF_MT_ALL_SAMPLES_INDEPENDENT, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

use crate::audio::{
    AudioCapturer, AudioLevels, AudioSource, AUDIO_BITS_PER_SAMPLE, AUDIO_CHANNELS,
    AUDIO_SAMPLE_RATE,
};
use crate::{AudioSelection, EncodeQuality, EncodingPreset, Mp4Options, VideoCodec};

const H264_PROFILE_MAIN: u32 = 77;
const HNS_PER_MS: i64 = 10_000;
const HNS_PER_SEC: i64 = 10_000_000;
/// 目标码率基础公式的上下限（bps）。
const BASE_MIN_BITRATE: u64 = 1_500_000;
const BASE_MAX_BITRATE: u64 = 12_000_000;
/// 叠加画质/预设倍率后的最终码率范围（bps）。
pub const MIN_VIDEO_BITRATE: u32 = 500_000;
pub const MAX_VIDEO_BITRATE: u32 = 30_000_000;
/// 允许 Media Foundation 选用硬件编码器的最小尺寸（硬件 MFT 通常有最小画面限制）。
const HARDWARE_ENCODE_MIN_WIDTH: u32 = 1280;
const HARDWARE_ENCODE_MIN_HEIGHT: u32 = 720;

#[inline]
const fn pack_u64(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | (low as u64)
}

/// 是否启用 Media Foundation 硬件编码：仅当用户开启且编码尺寸达到 1280×720 时启用；
/// 关闭时绝不设置硬件标志，强制软件编码。小画面保持软件路径以免硬件 MFT 初始化失败。
pub const fn hardware_transforms_enabled(enabled: bool, width: u32, height: u32) -> bool {
    enabled && width >= HARDWARE_ENCODE_MIN_WIDTH && height >= HARDWARE_ENCODE_MIN_HEIGHT
}

/// 计算视频目标码率（bps）：先按分辨率与帧率得到基础码率并限制在 1.5–12 Mbps，
/// 再乘以画质倍率（0.5×/1×/2×）与预设倍率（0.8×/1×/1.25×），最后限制在 0.5–30 Mbps。
pub fn video_bitrate(
    width: u32,
    height: u32,
    fps: u32,
    quality: EncodeQuality,
    preset: EncodingPreset,
) -> u32 {
    let base = ((width as u64 * height as u64 * fps as u64) / 4)
        .clamp(BASE_MIN_BITRATE, BASE_MAX_BITRATE) as f64;
    let scaled = base * quality.bitrate_scale() * preset.bitrate_scale();
    scaled
        .round()
        .clamp(MIN_VIDEO_BITRATE as f64, MAX_VIDEO_BITRATE as f64) as u32
}

/// 计算实际编码尺寸：宽高对齐为偶数且至少为 2；`max_size > 0` 且长边超过它时按比例缩小，
/// 长边不超过该上限。`max_size == 0` 表示保持原尺寸（仅做偶数修正）。
pub fn scaled_encode_size(src_w: u32, src_h: u32, max_size: u32) -> (u32, u32) {
    let align_even = |value: u32| (value & !1).max(2);
    let base_w = align_even(src_w);
    let base_h = align_even(src_h);
    if max_size == 0 {
        return (base_w, base_h);
    }
    let long = src_w.max(src_h);
    if long <= max_size {
        return (base_w, base_h);
    }
    let limit = align_even(max_size);
    let scale = limit as f64 / long as f64;
    let target_w = ((src_w as f64 * scale).round() as u32).min(limit);
    let target_h = ((src_h as f64 * scale).round() as u32).min(limit);
    (align_even(target_w), align_even(target_h))
}

/// BGRA 双线性缩放到目标尺寸（中心对齐采样、16.16 定点权重，不依赖外部库）。
/// `dst` 长度不足时不做任何写入。
pub fn scale_bgra(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32, dst: &mut [u8]) {
    let (sw, sh, dw, dh) = (
        src_w as usize,
        src_h as usize,
        dst_w as usize,
        dst_h as usize,
    );
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    if src.len() < sw * sh * 4 || dst.len() < dw * dh * 4 {
        return;
    }
    let max_x_fp = ((sw - 1) as i64) << 16;
    let max_y_fp = ((sh - 1) as i64) << 16;
    for y in 0..dh {
        let sy_fp =
            ((((2 * y + 1) as i64 * sh as i64) << 16) / (2 * dh) as i64 - 32768).clamp(0, max_y_fp);
        let y0 = (sy_fp >> 16) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = (sy_fp & 0xFFFF) as u64;
        let row0 = y0 * sw * 4;
        let row1 = y1 * sw * 4;
        for x in 0..dw {
            let sx_fp = ((((2 * x + 1) as i64 * sw as i64) << 16) / (2 * dw) as i64 - 32768)
                .clamp(0, max_x_fp);
            let x0 = (sx_fp >> 16) as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = (sx_fp & 0xFFFF) as u64;
            let p00 = row0 + x0 * 4;
            let p10 = row0 + x1 * 4;
            let p01 = row1 + x0 * 4;
            let p11 = row1 + x1 * 4;
            let o = (y * dw + x) * 4;
            let w00 = (65536 - fx) * (65536 - fy);
            let w10 = fx * (65536 - fy);
            let w01 = (65536 - fx) * fy;
            let w11 = fx * fy;
            for c in 0..3 {
                let value = (src[p00 + c] as u64 * w00
                    + src[p10 + c] as u64 * w10
                    + src[p01 + c] as u64 * w01
                    + src[p11 + c] as u64 * w11
                    + (1 << 31))
                    >> 32;
                dst[o + c] = value.min(255) as u8;
            }
            dst[o + 3] = 255;
        }
    }
}

/// 将顶向下 BGRA 画面转换为 Media Foundation 通用 NV12（YUV 4:2:0，BT.601），自动对齐偶数宽高。
///
/// 契约：`dst_w <= src_w` 且 `dst_h <= src_h`（`Mp4Recorder::create` 只把宽高向下对齐到偶数，
/// 绝不会放大）。因此按行切片直接索引，不做逐像素边界钳制——旧实现每像素两次 `min`，
/// 1080p 下单帧 12.4 ms，占掉 30 FPS 预算的三分之一。
pub fn bgra_to_nv12(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    nv12: &mut [u8],
) {
    let y_plane_len = dst_w * dst_h;
    debug_assert!(nv12.len() >= y_plane_len + y_plane_len / 2);
    debug_assert!(dst_w <= src_w && dst_h <= src_h, "dst 不得大于 src");
    let copy_w = dst_w.min(src_w);
    let copy_h = dst_h.min(src_h);
    if copy_w == 0 || copy_h == 0 {
        return;
    }

    let (y_plane, uv_plane) = nv12.split_at_mut(y_plane_len);

    // 小画面或单核机器上开作用域线程得不偿失，直接串行。
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(4);
    if threads <= 1 || y_plane_len < 480_000 {
        convert_y_rows(bgra, src_w, copy_w, dst_w, 0, copy_h, y_plane);
        convert_uv_rows(bgra, src_w, src_h, dst_w, 0, copy_h.div_ceil(2), uv_plane);
        return;
    }

    // Y 与 UV 各自独立分块：两个平面互不重叠，分别 split 不会互相干扰。
    let rows_per = copy_h.div_ceil(threads);
    let uv_rows = copy_h.div_ceil(2);
    let uv_per = uv_rows.div_ceil(threads);
    std::thread::scope(|scope| {
        let mut y_rest = y_plane;
        let mut y0 = 0usize;
        for t in 0..threads {
            let y1 = ((t + 1) * rows_per).min(copy_h);
            if y0 >= y1 {
                break;
            }
            let (y_chunk, y_tail) = y_rest.split_at_mut((y1 - y0) * dst_w);
            y_rest = y_tail;
            scope.spawn(move || convert_y_rows(bgra, src_w, copy_w, dst_w, y0, y1, y_chunk));
            y0 = y1;
        }

        let mut uv_rest = uv_plane;
        let mut uv0 = 0usize;
        for t in 0..threads {
            let uv1 = ((t + 1) * uv_per).min(uv_rows);
            if uv0 >= uv1 {
                break;
            }
            let (uv_chunk, uv_tail) = uv_rest.split_at_mut((uv1 - uv0) * dst_w);
            uv_rest = uv_tail;
            scope.spawn(move || convert_uv_rows(bgra, src_w, src_h, dst_w, uv0, uv1, uv_chunk));
            uv0 = uv1;
        }
    });
}

/// 把 [y0, y1) 行的 BGRA 转成 Y 分量，写入调用方切好的连续缓冲。
#[inline]
fn convert_y_rows(
    bgra: &[u8],
    src_w: usize,
    copy_w: usize,
    dst_w: usize,
    y0: usize,
    y1: usize,
    out: &mut [u8],
) {
    for (i, y) in (y0..y1).enumerate() {
        let src_start = y * src_w * 4;
        let row = &bgra[src_start..src_start + copy_w * 4];
        let dst_row = i * dst_w;
        for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
            let b = px[0] as i32;
            let g = px[1] as i32;
            let r = px[2] as i32;
            let y_val = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            out[dst_row + x] = y_val.clamp(16, 235) as u8;
        }
    }
}

/// 把 UV 行 [uv0, uv1)（每行对应两个 Y 行的 2x2 均值）写入调用方切好的连续缓冲。
#[inline]
fn convert_uv_rows(
    bgra: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    uv0: usize,
    uv1: usize,
    out: &mut [u8],
) {
    let copy_w = dst_w.min(src_w);
    for (i, uv_y) in (uv0..uv1).enumerate() {
        let y = uv_y * 2;
        let row0 = y.min(src_h - 1) * src_w * 4;
        let row1 = (y + 1).min(src_h - 1) * src_w * 4;
        let dst_row = i * dst_w;
        let mut x = 0;
        while x < copy_w {
            let nx = (x + 1).min(src_w - 1);
            let o00 = row0 + x * 4;
            let o01 = row0 + nx * 4;
            let o10 = row1 + x * 4;
            let o11 = row1 + nx * 4;
            let b =
                (bgra[o00] as i32 + bgra[o01] as i32 + bgra[o10] as i32 + bgra[o11] as i32) >> 2;
            let g = (bgra[o00 + 1] as i32
                + bgra[o01 + 1] as i32
                + bgra[o10 + 1] as i32
                + bgra[o11 + 1] as i32)
                >> 2;
            let r = (bgra[o00 + 2] as i32
                + bgra[o01 + 2] as i32
                + bgra[o10 + 2] as i32
                + bgra[o11 + 2] as i32)
                >> 2;
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            out[dst_row + x] = u.clamp(16, 240) as u8;
            if x + 1 < copy_w {
                out[dst_row + x + 1] = v.clamp(16, 240) as u8;
            }
            x += 2;
        }
    }
}

/// 基于 Windows 原生 Media Foundation 的 H.264 / H.265 (+ AAC) MP4 流式录屏编码器（零外部依赖）。
pub struct Mp4Recorder {
    writer: Option<IMFSinkWriter>,
    video_stream: u32,
    audio_stream: Option<u32>,
    audio_capturer: Option<AudioCapturer>,
    width: u32,
    height: u32,
    nv12_buf: Vec<u8>,
    /// 需要等比缩小或缩放时才使用的中间 BGRA 缓冲（复用避免逐帧分配）。
    scale_buf: Vec<u8>,
    video_pts_hns: i64,
    audio_frames_written: i64,
    frame_count: usize,
    com_initialized: bool,
    mf_started: bool,
}

impl Mp4Recorder {
    /// 以默认编码选项（H.264、开启硬件编码、标准画质、原尺寸、均衡预设）创建 MP4 编码器。
    pub fn create(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        audio: &AudioSelection,
    ) -> io::Result<Self> {
        Self::create_with_options(path, width, height, fps, audio, &Mp4Options::default())
    }

    /// 按指定编码选项创建 MP4 编码器；输出尺寸由 `options.max_size` 等比限制。
    pub fn create_with_options(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        audio: &AudioSelection,
        options: &Mp4Options,
    ) -> io::Result<Self> {
        let (enc_w, enc_h) = scaled_encode_size(width, height, options.max_size);
        let fps = fps.clamp(5, 60);

        unsafe {
            let com_initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            if let Err(err) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
                if com_initialized {
                    CoUninitialize();
                }
                return Err(io::Error::other(format!("MFStartup failed: {err}")));
            }

            let init = Self::init_writer(path, enc_w, enc_h, fps, audio, options);
            // H.265 任何初始化失败都保证错误信息带有 "H.265"，供调用方识别并回退 H.264。
            let init = match init {
                Err(err)
                    if options.codec == VideoCodec::H265 && !err.to_string().contains("H.265") =>
                {
                    Err(io::Error::other(format!("H.265 编码初始化失败: {err}")))
                }
                other => other,
            };
            match init {
                Ok((writer, video_stream, audio_stream, audio_capturer)) => Ok(Self {
                    writer: Some(writer),
                    video_stream,
                    audio_stream,
                    audio_capturer,
                    width: enc_w,
                    height: enc_h,
                    nv12_buf: vec![0u8; (enc_w as usize) * (enc_h as usize) * 3 / 2],
                    scale_buf: Vec::new(),
                    video_pts_hns: 0,
                    audio_frames_written: 0,
                    frame_count: 0,
                    com_initialized,
                    mf_started: true,
                }),
                Err(err) => {
                    let _ = MFShutdown();
                    if com_initialized {
                        CoUninitialize();
                    }
                    Err(err)
                }
            }
        }
    }

    unsafe fn init_writer(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        audio: &AudioSelection,
        options: &Mp4Options,
    ) -> io::Result<(IMFSinkWriter, u32, Option<u32>, Option<AudioCapturer>)> {
        let url = HSTRING::from(path.as_os_str());
        let codec_name = options.codec.label();
        // 允许 SinkWriter 选用硬件编码器（Intel QSV / NVENC 均通过 MFT 暴露）。
        // 不设这一位时 MF 会落到软件 H.264 MFT，4K 下单帧约 35 ms，直接吃掉 60 FPS 预算。
        // 关闭硬件编码或小画面（如测试用例）不设置该属性，强制走软件路径。
        let mut attributes = None;
        if hardware_transforms_enabled(options.hardware, width, height) {
            let _ = MFCreateAttributes(&mut attributes, 1);
            if let Some(attributes) = &attributes {
                let _ = attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            }
        }
        let writer = MFCreateSinkWriterFromURL(&url, None, attributes.as_ref())
            .map_err(|e| io::Error::other(format!("{codec_name} SinkWriter failed: {e}")))?;

        // 1. 视频输出轨（H.264 / H.265）
        let bitrate = video_bitrate(width, height, fps, options.quality, options.preset);
        let subtype = match options.codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::H265 => MFVideoFormat_HEVC,
        };
        let out_video = MFCreateMediaType()
            .map_err(|e| io::Error::other(format!("MFCreateMediaType failed: {e}")))?;
        let configured = out_video
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .and_then(|_| out_video.SetGUID(&MF_MT_SUBTYPE, &subtype))
            .and_then(|_| out_video.SetUINT32(&MF_MT_AVG_BITRATE, bitrate))
            .and_then(|_| {
                out_video.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            })
            .and_then(|_| out_video.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height)))
            .and_then(|_| out_video.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1)))
            .and_then(|_| out_video.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1)));
        // H.264 指定 Main profile；H.265 交给编码器默认 profile，避免不同 HEVC MFT 取值差异。
        let configured = if options.codec == VideoCodec::H264 {
            configured.and_then(|_| out_video.SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_MAIN))
        } else {
            configured
        };
        configured.map_err(|e| {
            io::Error::other(format!("config {codec_name} output type failed: {e}"))
        })?;
        let video_stream = writer
            .AddStream(&out_video)
            .map_err(|e| io::Error::other(format!("AddStream({codec_name}) failed: {e}")))?;

        // 2. 视频输入格式（NV12）
        let in_video = MFCreateMediaType()
            .map_err(|e| io::Error::other(format!("MFCreateMediaType(NV12) failed: {e}")))?;
        in_video
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .and_then(|_| in_video.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12))
            .and_then(|_| {
                in_video.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            })
            .and_then(|_| in_video.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height)))
            .and_then(|_| in_video.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1)))
            .and_then(|_| in_video.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1)))
            .map_err(|e| io::Error::other(format!("config NV12 input type failed: {e}")))?;
        writer
            .SetInputMediaType(video_stream, &in_video, None)
            .map_err(|e| {
                io::Error::other(format!("SetInputMediaType(NV12, {codec_name}) failed: {e}"))
            })?;

        // 3. 可选音频轨（AAC 128 kbps / PCM 48kHz 16-bit 双声道）
        let mut audio_stream = None;
        let mut audio_capturer = None;
        if audio.source != AudioSource::None {
            if let Some(cap) = AudioCapturer::start(audio) {
                match Self::attach_audio_stream(&writer) {
                    Ok(idx) => {
                        audio_stream = Some(idx);
                        audio_capturer = Some(cap);
                    }
                    Err(err) => {
                        warn!("failed to attach AAC audio stream, continuing video-only: {err}");
                        cap.stop();
                    }
                }
            } else {
                warn!(
                    ?audio.source,
                    "no audio capture device ready, continuing video-only"
                );
            }
        }

        writer
            .BeginWriting()
            .map_err(|e| io::Error::other(format!("BeginWriting failed: {e}")))?;

        Ok((writer, video_stream, audio_stream, audio_capturer))
    }

    unsafe fn attach_audio_stream(writer: &IMFSinkWriter) -> windows::core::Result<u32> {
        let block_align = (AUDIO_CHANNELS * (AUDIO_BITS_PER_SAMPLE / 8)) as u32;
        let out_audio = MFCreateMediaType()?;
        out_audio.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        out_audio.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        out_audio.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, AUDIO_BITS_PER_SAMPLE as u32)?;
        out_audio.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)?;
        out_audio.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS as u32)?;
        out_audio.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 16_000)?;
        let stream_idx = writer.AddStream(&out_audio)?;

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
        writer.SetInputMediaType(stream_idx, &in_audio, None)?;
        Ok(stream_idx)
    }

    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    /// 实际编码输出尺寸（已应用最大边长限制与偶数对齐）。
    pub fn encoded_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn has_audio(&self) -> bool {
        self.audio_stream.is_some()
    }

    /// 最近一次音频 drain 的峰值/削波；无音频或尚未采集时返回默认值。
    pub fn levels(&self) -> crate::audio::AudioLevels {
        self.audio_capturer
            .as_ref()
            .map_or_else(AudioLevels::default, AudioCapturer::levels)
    }

    pub fn set_paused(&self, paused: bool) {
        if let Some(cap) = &self.audio_capturer {
            cap.set_paused(paused);
        }
    }

    pub fn push_frame(&mut self, frame: &CapturedFrame, duration_ms: u32) -> io::Result<()> {
        let Some(writer) = &self.writer else {
            return Err(io::Error::other("MP4 writer already finalized"));
        };
        let fw = frame.width() as usize;
        let fh = frame.height() as usize;
        let even_w = (fw & !1).max(2);
        let even_h = (fh & !1).max(2);
        let dst_w = self.width as usize;
        let dst_h = self.height as usize;
        if dst_w == even_w && dst_h == even_h {
            // 未启用最大尺寸缩放：直接按原尺寸（仅偶数修正）转换。
            bgra_to_nv12(&frame.bgra, fw, fh, dst_w, dst_h, &mut self.nv12_buf);
        } else {
            let needed = dst_w * dst_h * 4;
            if self.scale_buf.len() < needed {
                self.scale_buf.resize(needed, 0);
            }
            scale_bgra(
                &frame.bgra,
                frame.width(),
                frame.height(),
                self.width,
                self.height,
                &mut self.scale_buf[..needed],
            );
            let (scale_buf, nv12_buf) = (&self.scale_buf[..needed], &mut self.nv12_buf);
            bgra_to_nv12(scale_buf, dst_w, dst_h, dst_w, dst_h, nv12_buf);
        }

        let dur_hns = (duration_ms.clamp(10, 1000) as i64) * HNS_PER_MS;
        unsafe {
            write_mf_buffer(
                writer,
                self.video_stream,
                &self.nv12_buf,
                self.video_pts_hns,
                dur_hns,
            )?;
        }
        self.video_pts_hns += dur_hns;
        self.frame_count += 1;

        self.flush_audio_samples()?;
        Ok(())
    }

    fn flush_audio_samples(&mut self) -> io::Result<()> {
        let (Some(writer), Some(stream_idx), Some(cap)) =
            (&self.writer, self.audio_stream, &self.audio_capturer)
        else {
            return Ok(());
        };
        let pcm_bytes = cap.drain_pcm_bytes();
        if pcm_bytes.is_empty() {
            return Ok(());
        }
        let bytes_per_frame = (AUDIO_CHANNELS * (AUDIO_BITS_PER_SAMPLE / 8)) as i64;
        let frames = pcm_bytes.len() as i64 / bytes_per_frame;
        if frames <= 0 {
            return Ok(());
        }
        let pts_hns = self.audio_frames_written * HNS_PER_SEC / AUDIO_SAMPLE_RATE as i64;
        let dur_hns = frames * HNS_PER_SEC / AUDIO_SAMPLE_RATE as i64;
        unsafe {
            write_mf_buffer(writer, stream_idx, &pcm_bytes, pts_hns, dur_hns)?;
        }
        self.audio_frames_written += frames;
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<()> {
        if let Some(cap) = self.audio_capturer.take() {
            // 先排空尾包再停采集线程
            let remaining = cap.drain_pcm_bytes();
            cap.stop();
            if !remaining.is_empty() {
                if let (Some(writer), Some(stream_idx)) = (&self.writer, self.audio_stream) {
                    let bytes_per_frame = (AUDIO_CHANNELS * (AUDIO_BITS_PER_SAMPLE / 8)) as i64;
                    let frames = remaining.len() as i64 / bytes_per_frame;
                    if frames > 0 {
                        let pts_hns =
                            self.audio_frames_written * HNS_PER_SEC / AUDIO_SAMPLE_RATE as i64;
                        let dur_hns = frames * HNS_PER_SEC / AUDIO_SAMPLE_RATE as i64;
                        let _ = unsafe {
                            write_mf_buffer(writer, stream_idx, &remaining, pts_hns, dur_hns)
                        };
                    }
                }
            }
        }
        if let Some(writer) = self.writer.take() {
            unsafe {
                writer
                    .Finalize()
                    .map_err(|e| io::Error::other(format!("MP4 Finalize failed: {e}")))?;
            }
        }
        Ok(())
    }
}

impl Drop for Mp4Recorder {
    fn drop(&mut self) {
        self.audio_capturer.take();
        self.writer.take();
        unsafe {
            if self.mf_started {
                let _ = MFShutdown();
                self.mf_started = false;
            }
            if self.com_initialized {
                CoUninitialize();
                self.com_initialized = false;
            }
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
    std::ptr::copy_nonoverlapping(data.as_ptr(), dst_ptr, data.len());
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
    use pureshot_core::PhysicalRect;

    /// 优化前的逐像素钳制实现，仅用于对拍，不参与编译进发布物。
    fn bgra_to_nv12_reference(
        bgra: &[u8],
        src_w: usize,
        src_h: usize,
        dst_w: usize,
        dst_h: usize,
        nv12: &mut [u8],
    ) {
        let y_plane_len = dst_w * dst_h;
        for y in 0..dst_h {
            let sy = y.min(src_h - 1);
            let src_row = sy * src_w * 4;
            let dst_row = y * dst_w;
            for x in 0..dst_w {
                let sx = x.min(src_w - 1);
                let off = src_row + sx * 4;
                let b = bgra[off] as i32;
                let g = bgra[off + 1] as i32;
                let r = bgra[off + 2] as i32;
                let y_val = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
                nv12[dst_row + x] = y_val.clamp(16, 235) as u8;
            }
        }
        let uv_base = y_plane_len;
        for y in (0..dst_h).step_by(2) {
            let sy0 = y.min(src_h - 1);
            let sy1 = (y + 1).min(src_h - 1);
            let row0 = sy0 * src_w * 4;
            let row1 = sy1 * src_w * 4;
            let uv_row = uv_base + (y / 2) * dst_w;
            for x in (0..dst_w).step_by(2) {
                let sx0 = x.min(src_w - 1);
                let sx1 = (x + 1).min(src_w - 1);
                let offs = [
                    row0 + sx0 * 4,
                    row0 + sx1 * 4,
                    row1 + sx0 * 4,
                    row1 + sx1 * 4,
                ];
                let mut r_sum = 0i32;
                let mut g_sum = 0i32;
                let mut b_sum = 0i32;
                for off in offs {
                    b_sum += bgra[off] as i32;
                    g_sum += bgra[off + 1] as i32;
                    r_sum += bgra[off + 2] as i32;
                }
                let r = r_sum >> 2;
                let g = g_sum >> 2;
                let b = b_sum >> 2;
                let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                nv12[uv_row + x] = u.clamp(16, 240) as u8;
                nv12[uv_row + x + 1] = v.clamp(16, 240) as u8;
            }
        }
    }

    #[test]
    fn bgra_to_nv12_matches_reference_byte_for_byte() {
        let cases = [
            (2usize, 2usize, 2usize, 2usize),
            (16, 8, 16, 8),
            (33, 17, 32, 16),
            (37, 19, 36, 18),
            (1920, 1080, 1920, 1080),
            (1921, 1081, 1920, 1080),
        ];
        for (sw, sh, dw, dh) in cases {
            let mut bgra = vec![0u8; sw * sh * 4];
            for (i, byte) in bgra.iter_mut().enumerate() {
                *byte = ((i * 37 + 11) % 251) as u8;
            }
            let mut fast = vec![0u8; dw * dh * 3 / 2];
            let mut reference = vec![0u8; dw * dh * 3 / 2];
            bgra_to_nv12(&bgra, sw, sh, dw, dh, &mut fast);
            bgra_to_nv12_reference(&bgra, sw, sh, dw, dh, &mut reference);
            assert_eq!(
                fast, reference,
                "尺寸 {sw}x{sh} -> {dw}x{dh} 的输出与优化前实现不一致"
            );
        }
    }

    #[test]
    fn bgra_to_nv12_converts_white_and_black_accurately() {
        // 2x2 纯白 BGRA -> Y=235, U=128, V=128
        let white = vec![255u8; 2 * 2 * 4];
        let mut nv12 = vec![0u8; 2 * 2 * 3 / 2];
        bgra_to_nv12(&white, 2, 2, 2, 2, &mut nv12);
        assert_eq!(&nv12[..4], &[235, 235, 235, 235]);
        assert_eq!(&nv12[4..6], &[128, 128]);

        // 2x2 纯黑 BGRA -> Y=16, U=128, V=128
        let black = vec![0u8; 2 * 2 * 4];
        bgra_to_nv12(&black, 2, 2, 2, 2, &mut nv12);
        assert_eq!(&nv12[..4], &[16, 16, 16, 16]);
        assert_eq!(&nv12[4..6], &[128, 128]);
    }

    #[test]
    fn video_bitrate_applies_quality_and_preset_multipliers_then_clamps() {
        // 720p30：基础码率 1280*720*30/4 = 6_912_000。
        let base = video_bitrate(
            1280,
            720,
            30,
            EncodeQuality::Balanced,
            EncodingPreset::Balanced,
        );
        assert_eq!(base, 6_912_000);
        assert_eq!(
            video_bitrate(1280, 720, 30, EncodeQuality::Low, EncodingPreset::Balanced),
            3_456_000
        );
        assert_eq!(
            video_bitrate(1280, 720, 30, EncodeQuality::High, EncodingPreset::Balanced),
            13_824_000
        );
        assert_eq!(
            video_bitrate(
                1280,
                720,
                30,
                EncodeQuality::Balanced,
                EncodingPreset::Speed
            ),
            5_529_600
        );
        assert_eq!(
            video_bitrate(
                1280,
                720,
                30,
                EncodeQuality::Balanced,
                EncodingPreset::Quality
            ),
            8_640_000
        );
        // 1080p30 基础码率 15.55M 先钳到 12M；高画质+质量预设 = 30M（封顶）。
        assert_eq!(
            video_bitrate(
                1920,
                1080,
                30,
                EncodeQuality::Balanced,
                EncodingPreset::Balanced
            ),
            12_000_000
        );
        assert_eq!(
            video_bitrate(1920, 1080, 30, EncodeQuality::High, EncodingPreset::Quality),
            MAX_VIDEO_BITRATE
        );
        // 极小画面基础码率钳到 1.5M；低画质+速度预设 = 600k。
        assert_eq!(
            video_bitrate(64, 48, 15, EncodeQuality::Low, EncodingPreset::Speed),
            600_000
        );
        // 极端低值仍不低于最终下限。
        let tiny = video_bitrate(2, 2, 5, EncodeQuality::Low, EncodingPreset::Speed);
        assert_eq!(tiny, 600_000);
        assert!(tiny >= MIN_VIDEO_BITRATE);
    }

    #[test]
    fn hardware_transforms_require_enabled_and_minimum_size() {
        assert!(!hardware_transforms_enabled(false, 1920, 1080));
        assert!(hardware_transforms_enabled(true, 1280, 720));
        assert!(hardware_transforms_enabled(true, 1920, 1080));
        assert!(!hardware_transforms_enabled(true, 1279, 720));
        assert!(!hardware_transforms_enabled(true, 1280, 719));
        assert!(!hardware_transforms_enabled(true, 64, 48));
    }

    #[test]
    fn scaled_encode_size_respects_max_edge_even_alignment_and_minimum() {
        // 0 表示原尺寸，仅偶数修正。
        assert_eq!(scaled_encode_size(1920, 1080, 0), (1920, 1080));
        assert_eq!(scaled_encode_size(1921, 1081, 0), (1920, 1080));
        // 未超过上限时保持原尺寸（偶数修正）。
        assert_eq!(scaled_encode_size(1920, 1080, 1920), (1920, 1080));
        assert_eq!(scaled_encode_size(1919, 1079, 1920), (1918, 1078));
        // 等比缩小到常见档位。
        assert_eq!(scaled_encode_size(3840, 2160, 2560), (2560, 1440));
        assert_eq!(scaled_encode_size(3840, 2160, 1920), (1920, 1080));
        assert_eq!(scaled_encode_size(3840, 2160, 1280), (1280, 720));
        assert_eq!(scaled_encode_size(1920, 1080, 854), (854, 480));
        // 非等比/超宽比例：长边受限，短边取偶数。
        assert_eq!(scaled_encode_size(2560, 1080, 1920), (1920, 810));
        assert_eq!(scaled_encode_size(1000, 701, 500), (500, 350));
        // 极端窄画面短边至少为 2。
        assert_eq!(scaled_encode_size(4000, 10, 100), (100, 2));
        // 上限为奇数时向下取偶数。
        assert_eq!(scaled_encode_size(4000, 2000, 1001), (1000, 500));
    }

    fn solid_bgra(w: usize, h: usize, b: u8, g: u8, r: u8) -> Vec<u8> {
        let mut out = vec![0u8; w * h * 4];
        for px in out.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[b, g, r, 255]);
        }
        out
    }

    #[test]
    fn scale_bgra_downscales_4x4_to_2x2_by_quadrants() {
        // 左上红、右上绿、左下蓝、右下白，缩放后 2x2 应对应四个象限的颜色。
        let (sw, sh) = (4usize, 4usize);
        let mut src = vec![0u8; sw * sh * 4];
        for y in 0..sh {
            for x in 0..sw {
                let color = match (y < 2, x < 2) {
                    (true, true) => [0, 0, 255, 255],       // 红
                    (true, false) => [0, 255, 0, 255],      // 绿
                    (false, true) => [255, 0, 0, 255],      // 蓝
                    (false, false) => [255, 255, 255, 255], // 白
                };
                src[(y * sw + x) * 4..(y * sw + x) * 4 + 4].copy_from_slice(&color);
            }
        }
        let mut dst = vec![0u8; 2 * 2 * 4];
        scale_bgra(&src, 4, 4, 2, 2, &mut dst);
        assert_eq!(&dst[0..4], &[0, 0, 255, 255], "左上应为红色");
        assert_eq!(&dst[4..8], &[0, 255, 0, 255], "右上应为绿色");
        assert_eq!(&dst[8..12], &[255, 0, 0, 255], "左下应为蓝色");
        assert_eq!(&dst[12..16], &[255, 255, 255, 255], "右下应为白色");
    }

    #[test]
    fn scale_bgra_handles_non_proportional_boundaries() {
        // 3x2 -> 2x2：水平采样权重 0.25（x0=0.75*p0+0.25*p1）与 0.75（x1=0.25*p1+0.75*p2）。
        let (sw, sh) = (3usize, 2usize);
        let rows: [[u8; 3]; 2] = [[0, 100, 255], [255, 50, 0]];
        let mut src = vec![0u8; sw * sh * 4];
        for (y, row) in rows.iter().enumerate() {
            for (x, &v) in row.iter().enumerate() {
                let o = (y * sw + x) * 4;
                src[o..o + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let mut dst = vec![0u8; 2 * 2 * 4];
        scale_bgra(&src, 3, 2, 2, 2, &mut dst);
        // 第一行：0*0.75+100*0.25=25；100*0.25+255*0.75=216.25 -> 216。
        assert_eq!(&dst[0..4], &[25, 25, 25, 255]);
        assert_eq!(&dst[4..8], &[216, 216, 216, 255]);
        // 第二行：255*0.75+50*0.25=203.75 -> 204；50*0.25+0*0.75=12.5 -> 13。
        assert_eq!(&dst[8..12], &[204, 204, 204, 255]);
        assert_eq!(&dst[12..16], &[13, 13, 13, 255]);
        // 目标缓冲不足时不写入。
        let mut too_small = [7u8; 4];
        scale_bgra(&src, 3, 2, 2, 2, &mut too_small);
        assert_eq!(too_small, [7u8; 4]);
    }

    #[test]
    fn scale_bgra_keeps_uniform_color_exactly() {
        let src = solid_bgra(7, 5, 17, 123, 240);
        let mut dst = vec![0u8; 3 * 2 * 4];
        scale_bgra(&src, 7, 5, 3, 2, &mut dst);
        for px in dst.as_chunks::<4>().0 {
            assert_eq!(px, &[17, 123, 240, 255]);
        }
    }

    #[test]
    fn encodes_valid_mp4_file_via_media_foundation() {
        let tmp = std::env::temp_dir().join("pureshot_test_mf_h264.mp4");
        let _ = std::fs::remove_file(&tmp);
        let mut rec =
            Mp4Recorder::create(&tmp, 64, 48, 15, &AudioSelection::new(AudioSource::None)).unwrap();
        let frame =
            CapturedFrame::new(PhysicalRect::new(0, 0, 64, 48), vec![0x60; 64 * 48 * 4]).unwrap();
        for _ in 0..3 {
            rec.push_frame(&frame, 66).unwrap();
        }
        assert_eq!(rec.frame_count(), 3);
        rec.finish().unwrap();

        let bytes = std::fs::read(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert!(bytes.len() > 64);
        assert_eq!(&bytes[4..8], b"ftyp");
    }

    fn recorder_temp_path(tag: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp");
        let _ = std::fs::create_dir_all(&dir);
        dir.join(format!(
            "pureshot_test_recorder_{tag}_{}.mp4",
            std::process::id()
        ))
    }

    #[test]
    fn encodes_with_max_size_scaled_options_and_reports_encoded_size() {
        let tmp = recorder_temp_path("max_size");
        let _ = std::fs::remove_file(&tmp);
        let options = Mp4Options {
            codec: VideoCodec::H264,
            hardware: false,
            quality: EncodeQuality::Low,
            max_size: 64,
            preset: EncodingPreset::Speed,
        };
        let mut rec = Mp4Recorder::create_with_options(
            &tmp,
            128,
            96,
            15,
            &AudioSelection::new(AudioSource::None),
            &options,
        )
        .unwrap();
        assert_eq!(rec.encoded_size(), (64, 48));
        // 输入帧仍是原始 128x96，编码前按最大边等比缩放到 64x48。
        let frame =
            CapturedFrame::new(PhysicalRect::new(0, 0, 128, 96), vec![0x80; 128 * 96 * 4]).unwrap();
        for _ in 0..3 {
            rec.push_frame(&frame, 66).unwrap();
        }
        assert_eq!(rec.frame_count(), 3);
        rec.finish().unwrap();

        let bytes = std::fs::read(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert!(bytes.len() > 64);
        assert_eq!(&bytes[4..8], b"ftyp");
    }

    #[test]
    fn h265_creation_either_encodes_or_reports_h265_error() {
        let tmp = recorder_temp_path("h265");
        let _ = std::fs::remove_file(&tmp);
        let options = Mp4Options {
            codec: VideoCodec::H265,
            hardware: false,
            quality: EncodeQuality::Balanced,
            max_size: 0,
            preset: EncodingPreset::Balanced,
        };
        match Mp4Recorder::create_with_options(
            &tmp,
            64,
            48,
            15,
            &AudioSelection::new(AudioSource::None),
            &options,
        ) {
            Ok(mut rec) => {
                let frame =
                    CapturedFrame::new(PhysicalRect::new(0, 0, 64, 48), vec![0x60; 64 * 48 * 4])
                        .unwrap();
                for _ in 0..2 {
                    rec.push_frame(&frame, 66).unwrap();
                }
                rec.finish().unwrap();
                let bytes = std::fs::read(&tmp).unwrap();
                assert!(bytes.len() > 64);
                assert_eq!(&bytes[4..8], b"ftyp");
            }
            Err(err) => {
                let message = err.to_string();
                assert!(
                    message.contains("H.265"),
                    "H.265 初始化失败信息必须包含编码器名称，实际：{message}"
                );
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }

    /// 编码链基准（手动执行）：4K BGRA 每帧「NV12 转换 + MF 写入」的耗时，
    /// 用来定位录制帧率不足发生在编码链还是采集链。
    #[test]
    #[ignore]
    fn encode_throughput_probe_4k() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".temp");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("encode-probe.mp4");
        let _ = std::fs::remove_file(&path);

        let (w, h) = (3840u32, 2088u32);
        let mut rec =
            match Mp4Recorder::create(&path, w, h, 30, &AudioSelection::new(AudioSource::None)) {
                Ok(rec) => rec,
                Err(err) => {
                    println!("skip: encoder unavailable: {err}");
                    return;
                }
            };
        let bgra: Vec<u8> = (0..(w * h) as usize * 4)
            .map(|i| ((i * 7) % 251) as u8)
            .collect();
        let frame = CapturedFrame::new(PhysicalRect::new(0, 0, w, h), bgra).unwrap();
        let started = std::time::Instant::now();
        let frames = 90u32;
        for _ in 0..frames {
            if rec.push_frame(&frame, 33).is_err() {
                println!("encode failed early");
                return;
            }
        }
        let elapsed = started.elapsed();
        let _ = rec.finish();
        let _ = std::fs::remove_file(&path);
        println!(
            "encode {w}x{h}: {frames} frames in {:.2}s = {:.1} fps, {:.1} ms/frame",
            elapsed.as_secs_f64(),
            frames as f64 / elapsed.as_secs_f64(),
            elapsed.as_secs_f64() * 1000.0 / frames as f64
        );
    }
}
