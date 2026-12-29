use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tracing::warn;
use windows::core::HSTRING;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

use crate::AudioSelection;

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;
pub const AUDIO_BITS_PER_SAMPLE: u16 = 16;

/// 允许的最小音频增益（dB）。
pub const MIN_GAIN_DB: f32 = -24.0;
/// 允许的最大音频增益（dB）。
pub const MAX_GAIN_DB: f32 = 24.0;

/// 将增益限制在 [`MIN_GAIN_DB`, `MAX_GAIN_DB`]；NaN 回退为 0 dB。
pub fn clamp_gain_db(db: f32) -> f32 {
    if db.is_nan() {
        0.0
    } else {
        db.clamp(MIN_GAIN_DB, MAX_GAIN_DB)
    }
}

/// dB 转线性增益：`10^(clamp_gain_db(db) / 20)`。
pub fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(clamp_gain_db(db) / 20.0)
}

/// 单样本按线性增益缩放并饱和到 i16，返回（输出样本, 是否发生 clamp）。
fn gain_sample(sample: i16, gain: f32) -> (i16, bool) {
    if gain == 1.0 {
        return (sample, false);
    }
    let scaled = (sample as f32 * gain).round();
    if scaled > i16::MAX as f32 {
        (i16::MAX, true)
    } else if scaled < i16::MIN as f32 {
        (i16::MIN, true)
    } else {
        (scaled as i16, false)
    }
}

/// 原地应用增益并返回是否发生过削波 clamp。
fn apply_pcm16_gain_tracked(samples: &mut [i16], gain_db: f32) -> bool {
    let gain = db_to_gain(gain_db);
    if gain == 1.0 {
        return false;
    }
    let mut clipped = false;
    for sample in samples.iter_mut() {
        let (value, was_clipped) = gain_sample(*sample, gain);
        *sample = value;
        clipped |= was_clipped;
    }
    clipped
}

/// 原地对 16-bit 样本应用 dB 增益，结果饱和 clamp 到 i16 范围；0 dB 逐样本不变。
pub fn apply_pcm16_gain(samples: &mut [i16], gain_db: f32) {
    apply_pcm16_gain_tracked(samples, gain_db);
}

/// 峰值（0.0..=1.0，基于 |sample|/32768）；是否削波由增益阶段判定。
pub fn pcm16_peak(samples: &[i16]) -> f32 {
    samples
        .iter()
        .map(|&sample| (sample as f32).abs() / 32768.0)
        .fold(0.0_f32, f32::max)
}

/// 录屏音频采集模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSource {
    None,
    System,
    Microphone,
    Both,
}

impl AudioSource {
    pub const ALL: [Self; 4] = [Self::None, Self::System, Self::Microphone, Self::Both];

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "不录制声音",
            Self::System => "系统声音",
            Self::Microphone => "麦克风",
            Self::Both => "系统 + 麦克风",
        }
    }
}

/// 16-bit 立体声 PCM 饱和混音（写入 `dst`）。
pub fn mix_pcm16_into(dst: &mut [i16], src: &[i16]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d = (*d as i32 + s as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    }
}

/// 分别对 `dst`/`src` 应用各自增益后饱和混音写入 `dst`；双 0 dB 时与 [`mix_pcm16_into`] 逐样本一致。
pub fn mix_pcm16_with_gains_into(dst: &mut [i16], dst_gain_db: f32, src: &[i16], src_gain_db: f32) {
    let dst_gain = db_to_gain(dst_gain_db);
    let src_gain = db_to_gain(src_gain_db);
    if dst_gain == 1.0 && src_gain == 1.0 {
        mix_pcm16_into(dst, src);
        return;
    }
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        let (ds, _) = gain_sample(*d, dst_gain);
        let (ss, _) = gain_sample(s, src_gain);
        *d = (ds as i32 + ss as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    }
}

/// 最近一次 `drain_pcm_bytes` 输出中各声源的峰值与削波状态。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioLevels {
    pub system_peak: f32,
    pub mic_peak: f32,
    pub system_clipped: bool,
    pub mic_clipped: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct SourceLevels {
    peak: f32,
    clipped: bool,
}

fn apply_gain_with_levels(samples: &mut [i16], gain_db: f32) -> SourceLevels {
    let clipped = apply_pcm16_gain_tracked(samples, gain_db);
    SourceLevels {
        peak: pcm16_peak(samples),
        clipped,
    }
}

struct LevelAtomics {
    system_peak: AtomicU32,
    mic_peak: AtomicU32,
    system_clipped: AtomicBool,
    mic_clipped: AtomicBool,
}

impl LevelAtomics {
    fn new() -> Self {
        Self {
            system_peak: AtomicU32::new(0.0_f32.to_bits()),
            mic_peak: AtomicU32::new(0.0_f32.to_bits()),
            system_clipped: AtomicBool::new(false),
            mic_clipped: AtomicBool::new(false),
        }
    }

    fn store(&self, system: SourceLevels, mic: SourceLevels) {
        self.system_peak
            .store(system.peak.to_bits(), Ordering::Relaxed);
        self.system_clipped.store(system.clipped, Ordering::Relaxed);
        self.mic_peak.store(mic.peak.to_bits(), Ordering::Relaxed);
        self.mic_clipped.store(mic.clipped, Ordering::Relaxed);
    }

    fn load(&self) -> AudioLevels {
        AudioLevels {
            system_peak: f32::from_bits(self.system_peak.load(Ordering::Relaxed)),
            mic_peak: f32::from_bits(self.mic_peak.load(Ordering::Relaxed)),
            system_clipped: self.system_clipped.load(Ordering::Relaxed),
            mic_clipped: self.mic_clipped.load(Ordering::Relaxed),
        }
    }
}

const MAX_BUFFERED_SAMPLES: usize = AUDIO_SAMPLE_RATE as usize * AUDIO_CHANNELS as usize * 4;

/// 基于 Windows 原生 WASAPI 的音频采集器，统一输出 48 kHz / 16-bit / 双声道 PCM。
pub struct AudioCapturer {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    sys_buf: Arc<Mutex<VecDeque<i16>>>,
    mic_buf: Arc<Mutex<VecDeque<i16>>>,
    has_sys: bool,
    has_mic: bool,
    system_gain_db: f32,
    mic_gain_db: f32,
    levels: LevelAtomics,
    threads: Vec<JoinHandle<()>>,
}

impl AudioCapturer {
    /// 按音频来源与设备选择启动采集；设备 ID 为空或不可用时回落系统默认端点。
    pub fn start(selection: &AudioSelection) -> Option<Self> {
        let source = selection.source;
        if source == AudioSource::None {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let sys_buf = Arc::new(Mutex::new(VecDeque::with_capacity(48_000)));
        let mic_buf = Arc::new(Mutex::new(VecDeque::with_capacity(48_000)));

        let want_sys = matches!(source, AudioSource::System | AudioSource::Both);
        let want_mic = matches!(source, AudioSource::Microphone | AudioSource::Both);

        let mut threads = Vec::new();
        let mut has_sys = false;
        let mut has_mic = false;

        if want_sys {
            let (tx, rx) = std::sync::mpsc::channel();
            let stop_c = Arc::clone(&stop);
            let paused_c = Arc::clone(&paused);
            let buf_c = Arc::clone(&sys_buf);
            let device_id = normalize_device_id(selection.speaker_id.as_deref());
            let handle = thread::spawn(move || {
                run_wasapi_loop(true, device_id, stop_c, paused_c, buf_c, tx);
            });
            if rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false) {
                has_sys = true;
                threads.push(handle);
            } else {
                let _ = handle.join();
            }
        }

        if want_mic {
            let (tx, rx) = std::sync::mpsc::channel();
            let stop_c = Arc::clone(&stop);
            let paused_c = Arc::clone(&paused);
            let buf_c = Arc::clone(&mic_buf);
            let device_id = normalize_device_id(selection.microphone_id.as_deref());
            let handle = thread::spawn(move || {
                run_wasapi_loop(false, device_id, stop_c, paused_c, buf_c, tx);
            });
            if rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false) {
                has_mic = true;
                threads.push(handle);
            } else {
                let _ = handle.join();
            }
        }

        if !has_sys && !has_mic {
            return None;
        }

        Some(Self {
            stop,
            paused,
            sys_buf,
            mic_buf,
            has_sys,
            has_mic,
            system_gain_db: clamp_gain_db(selection.system_gain_db),
            mic_gain_db: clamp_gain_db(selection.mic_gain_db),
            levels: LevelAtomics::new(),
            threads,
        })
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// 最近一次 `drain_pcm_bytes` 的输出峰值/削波；未采集到的源峰值为 0、clipped=false。
    pub fn levels(&self) -> AudioLevels {
        self.levels.load()
    }

    /// 取出已采集、应用增益并完成混音的 16-bit 立体声 PCM 字节流（长度恒为 4 的整数倍）。
    pub fn drain_pcm_bytes(&self) -> Vec<u8> {
        let (mut out_samples, system_levels, mic_levels) = match (self.has_sys, self.has_mic) {
            (true, false) => {
                let mut samples = drain_all(&self.sys_buf);
                let levels = apply_gain_with_levels(&mut samples, self.system_gain_db);
                (samples, levels, SourceLevels::default())
            }
            (false, true) => {
                let mut samples = drain_all(&self.mic_buf);
                let levels = apply_gain_with_levels(&mut samples, self.mic_gain_db);
                (samples, SourceLevels::default(), levels)
            }
            (true, true) => {
                let (mut sys_g, mut mic_g) = (
                    self.sys_buf.lock().unwrap_or_else(|e| e.into_inner()),
                    self.mic_buf.lock().unwrap_or_else(|e| e.into_inner()),
                );
                let count = sys_g.len().min(mic_g.len()) & !1;
                if count == 0 {
                    self.levels
                        .store(SourceLevels::default(), SourceLevels::default());
                    return Vec::new();
                }
                let mut mixed: Vec<i16> = sys_g.drain(..count).collect();
                let mut mic_chunk: Vec<i16> = mic_g.drain(..count).collect();
                let sys_levels = apply_gain_with_levels(&mut mixed, self.system_gain_db);
                let mic_levels = apply_gain_with_levels(&mut mic_chunk, self.mic_gain_db);
                mix_pcm16_into(&mut mixed, &mic_chunk);
                (mixed, sys_levels, mic_levels)
            }
            (false, false) => {
                self.levels
                    .store(SourceLevels::default(), SourceLevels::default());
                return Vec::new();
            }
        };
        self.levels.store(system_levels, mic_levels);
        if !out_samples.len().is_multiple_of(2) {
            out_samples.pop();
        }
        let mut bytes = Vec::with_capacity(out_samples.len() * 2);
        for s in out_samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        bytes
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
    }
}

impl Drop for AudioCapturer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
    }
}

fn drain_all(buf: &Mutex<VecDeque<i16>>) -> Vec<i16> {
    let mut g = buf.lock().unwrap_or_else(|e| e.into_inner());
    let even_len = g.len() & !1;
    g.drain(..even_len).collect()
}

fn push_samples(buf: &Mutex<VecDeque<i16>>, samples: &[i16]) {
    let mut g = buf.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() + samples.len() > MAX_BUFFERED_SAMPLES {
        let drop_n = (g.len() + samples.len() - MAX_BUFFERED_SAMPLES) & !1;
        let actual = drop_n.min(g.len());
        g.drain(..actual);
    }
    g.extend(samples.iter().copied());
}

fn normalize_device_id(id: Option<&str>) -> Option<String> {
    id.map(str::trim)
        .filter(|id| !id.is_empty())
        .map(ToString::to_string)
}

fn run_wasapi_loop(
    loopback: bool,
    device_id: Option<String>,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    out_buf: Arc<Mutex<VecDeque<i16>>>,
    ready_tx: std::sync::mpsc::Sender<bool>,
) {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let init_res = init_wasapi_client(loopback, device_id.as_deref());
        let Ok((client, capture)) = init_res else {
            let _ = ready_tx.send(false);
            if com_ok {
                CoUninitialize();
            }
            return;
        };

        let _ = ready_tx.send(true);
        // 10ms 对应的 48kHz 双声道采样数（用于系统回环完全静音时补齐连续时间线）
        let silence_chunk =
            vec![0i16; (AUDIO_SAMPLE_RATE / 100) as usize * AUDIO_CHANNELS as usize];

        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(10));
            let is_paused = paused.load(Ordering::Relaxed);
            let mut got_any = false;

            loop {
                let Ok(packet_frames) = capture.GetNextPacketSize() else {
                    break;
                };
                if packet_frames == 0 {
                    break;
                }
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames: u32 = 0;
                let mut flags: u32 = 0;
                if capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }
                if num_frames > 0 && !is_paused {
                    got_any = true;
                    let sample_count = num_frames as usize * AUDIO_CHANNELS as usize;
                    if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                        let zeros = vec![0i16; sample_count];
                        push_samples(&out_buf, &zeros);
                    } else {
                        let raw = std::slice::from_raw_parts(data_ptr, sample_count * 2);
                        let mut pcm = Vec::with_capacity(sample_count);
                        for ch in raw.as_chunks::<2>().0 {
                            pcm.push(i16::from_le_bytes(*ch));
                        }
                        push_samples(&out_buf, &pcm);
                    }
                }
                let _ = capture.ReleaseBuffer(num_frames);
            }

            if loopback && !got_any && !is_paused {
                push_samples(&out_buf, &silence_chunk);
            }
        }

        let _ = client.Stop();
        drop(capture);
        drop(client);
        if com_ok {
            CoUninitialize();
        }
    }
}

unsafe fn init_wasapi_client(
    loopback: bool,
    device_id: Option<&str>,
) -> windows::core::Result<(IAudioClient, IAudioCaptureClient)> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let flow = if loopback { eRender } else { eCapture };
    let device = match device_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => {
            let wanted = HSTRING::from(id);
            match enumerator.GetDevice(&wanted) {
                Ok(device) => device,
                Err(err) => {
                    warn!(
                        loopback,
                        device_id = id,
                        %err,
                        "configured audio endpoint unavailable; falling back to system default"
                    );
                    enumerator.GetDefaultAudioEndpoint(flow, eConsole)?
                }
            }
        }
        None => enumerator.GetDefaultAudioEndpoint(flow, eConsole)?,
    };
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

    let block_align = AUDIO_CHANNELS * (AUDIO_BITS_PER_SAMPLE / 8);
    let wf = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: AUDIO_CHANNELS,
        nSamplesPerSec: AUDIO_SAMPLE_RATE,
        nAvgBytesPerSec: AUDIO_SAMPLE_RATE * block_align as u32,
        nBlockAlign: block_align,
        wBitsPerSample: AUDIO_BITS_PER_SAMPLE,
        cbSize: 0,
    };

    let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if loopback {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }

    // 100ms 共享缓冲（单位：100ns）
    if let Err(err) = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &wf, None) {
        warn!(loopback, "WASAPI audio client init failed: {err}");
        return Err(err);
    }
    let capture: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    Ok((client, capture))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_pcm16_clamps_without_overflow() {
        let mut dst = [20_000i16, -25_000, 1000, -500];
        let src = [20_000i16, -20_000, 500, 500];
        mix_pcm16_into(&mut dst, &src);
        assert_eq!(dst, [i16::MAX, i16::MIN, 1500, 0]);
    }

    #[test]
    fn gain_db_is_clamped_and_zero_db_is_unity() {
        assert_eq!(clamp_gain_db(-100.0), MIN_GAIN_DB);
        assert_eq!(clamp_gain_db(100.0), MAX_GAIN_DB);
        assert_eq!(clamp_gain_db(6.0), 6.0);
        assert_eq!(clamp_gain_db(f32::NAN), 0.0);
        assert_eq!(db_to_gain(0.0), 1.0);
        assert_eq!(db_to_gain(100.0), db_to_gain(MAX_GAIN_DB));
        assert_eq!(db_to_gain(-100.0), db_to_gain(MIN_GAIN_DB));
        assert!((db_to_gain(6.0) - 1.995_262_3).abs() < 1e-5);
    }

    #[test]
    fn zero_db_gain_preserves_samples_and_matches_legacy_mix() {
        let original = [i16::MIN, -32_767, -1, 0, 1, 12_345, i16::MAX];
        let mut samples = original;
        apply_pcm16_gain(&mut samples, 0.0);
        assert_eq!(samples, original);

        let src = [20_000i16, -20_000, 500, 500];
        let mut legacy = [20_000i16, -25_000, 1000, -500];
        let mut gained = legacy;
        mix_pcm16_into(&mut legacy, &src);
        mix_pcm16_with_gains_into(&mut gained, 0.0, &src, 0.0);
        assert_eq!(gained, legacy);
    }

    #[test]
    fn positive_gain_amplifies_and_clamps() {
        let mut samples = [1000i16, -1000, 4000, -4000];
        apply_pcm16_gain(&mut samples, MAX_GAIN_DB);
        assert_eq!(samples[0], 15_849);
        assert_eq!(samples[1], -15_849);
        assert_eq!(samples[2], i16::MAX);
        assert_eq!(samples[3], i16::MIN);
    }

    #[test]
    fn negative_gain_attenuates() {
        let mut samples = [10_000i16, -10_000, 32_767, i16::MIN];
        apply_pcm16_gain(&mut samples, MIN_GAIN_DB);
        assert_eq!(samples, [631, -631, 2067, -2068]);
    }

    #[test]
    fn dual_source_gains_apply_independently() {
        let mut dst = [1000i16, -1000];
        let src = [1000i16, -1000];
        mix_pcm16_with_gains_into(&mut dst, 6.0, &src, -6.0);
        assert_eq!(dst, [1995 + 501, -1995 - 501]);

        // 增益各自独立：同一输入在 sys +6 / mic -6 下与两侧同增益结果不同。
        let mut same_gain = [1000i16, -1000];
        apply_pcm16_gain(&mut same_gain, 6.0);
        assert_ne!(dst, same_gain);

        let mut mix_clamp = [20_000i16, -20_000, 1000, -1000];
        mix_pcm16_with_gains_into(&mut mix_clamp, 0.0, &[20_000, -20_000, 1000, -1000], 0.0);
        assert_eq!(mix_clamp, [i16::MAX, i16::MIN, 2000, -2000]);

        // 增益后各自 clamp 再混音：dst 正向削波后与负向 src 相加不再回到中间值。
        let mut clamped_before_mix = [3000i16];
        mix_pcm16_with_gains_into(&mut clamped_before_mix, MAX_GAIN_DB, &[-20_000], 0.0);
        assert_eq!(clamped_before_mix, [32767 - 20_000]);
    }

    #[test]
    fn peak_uses_full_scale_32768() {
        assert_eq!(pcm16_peak(&[]), 0.0);
        assert_eq!(pcm16_peak(&[0, 16_384, -16_384]), 0.5);
        assert_eq!(pcm16_peak(&[i16::MIN]), 1.0);
        assert!((pcm16_peak(&[i16::MAX]) - 32_767.0 / 32_768.0).abs() < 1e-6);
    }

    #[test]
    fn levels_default_and_atomic_update_are_consistent() {
        let empty = AudioLevels::default();
        assert_eq!(empty.system_peak, 0.0);
        assert_eq!(empty.mic_peak, 0.0);
        assert!(!empty.system_clipped);
        assert!(!empty.mic_clipped);

        let mut system = [1000i16, -2000];
        let sys_levels = apply_gain_with_levels(&mut system, 0.0);
        assert_eq!(sys_levels.peak, 2000.0 / 32_768.0);
        assert!(!sys_levels.clipped);

        let mut hot = [20_000i16];
        let mic_levels = apply_gain_with_levels(&mut hot, MAX_GAIN_DB);
        assert_eq!(hot, [i16::MAX]);
        assert_eq!(mic_levels.peak, 32_767.0 / 32_768.0);
        assert!(mic_levels.clipped);

        let atomics = LevelAtomics::new();
        assert_eq!(atomics.load(), AudioLevels::default());
        atomics.store(sys_levels, SourceLevels::default());
        let levels = atomics.load();
        assert_eq!(levels.system_peak, sys_levels.peak);
        assert_eq!(levels.mic_peak, 0.0);
        assert!(!levels.system_clipped);
        assert!(!levels.mic_clipped);

        atomics.store(SourceLevels::default(), mic_levels);
        let levels = atomics.load();
        assert_eq!(levels.system_peak, 0.0);
        assert_eq!(levels.mic_peak, mic_levels.peak);
        assert!(!levels.system_clipped);
        assert!(levels.mic_clipped);
    }

    fn decode_pcm_bytes(bytes: &[u8]) -> Vec<i16> {
        assert_eq!(bytes.len() % 4, 0);
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| i16::from_le_bytes(*chunk))
            .collect()
    }

    fn fake_capturer(
        has_sys: bool,
        has_mic: bool,
        system_gain_db: f32,
        mic_gain_db: f32,
    ) -> AudioCapturer {
        AudioCapturer {
            stop: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            sys_buf: Arc::new(Mutex::new(VecDeque::new())),
            mic_buf: Arc::new(Mutex::new(VecDeque::new())),
            has_sys,
            has_mic,
            system_gain_db,
            mic_gain_db,
            levels: LevelAtomics::new(),
            threads: Vec::new(),
        }
    }

    #[test]
    fn capturer_drain_applies_gain_and_tracks_single_source_levels() {
        let cap = fake_capturer(true, false, MAX_GAIN_DB, 0.0);
        cap.sys_buf
            .lock()
            .unwrap()
            .extend([20_000i16, -20_000, 1000, -1000]);
        let samples = decode_pcm_bytes(&cap.drain_pcm_bytes());
        assert_eq!(samples, [i16::MAX, i16::MIN, 15_849, -15_849]);

        let levels = cap.levels();
        assert_eq!(levels.system_peak, 1.0);
        assert!(levels.system_clipped);
        assert_eq!(levels.mic_peak, 0.0);
        assert!(!levels.mic_clipped);

        // 下一次 drain 为空时电平归零。
        assert!(cap.drain_pcm_bytes().is_empty());
        assert_eq!(cap.levels(), AudioLevels::default());

        let mic_cap = fake_capturer(false, true, MAX_GAIN_DB, MIN_GAIN_DB);
        mic_cap.mic_buf.lock().unwrap().extend([10_000i16, -10_000]);
        let samples = decode_pcm_bytes(&mic_cap.drain_pcm_bytes());
        assert_eq!(samples, [631, -631]);
        let levels = mic_cap.levels();
        assert_eq!(levels.system_peak, 0.0);
        assert!(!levels.system_clipped);
        assert!((levels.mic_peak - 631.0 / 32_768.0).abs() < 1e-6);
        assert!(!levels.mic_clipped);
    }

    #[test]
    fn capturer_drain_mixes_dual_sources_with_independent_gains_and_levels() {
        let cap = fake_capturer(true, true, 6.0, -6.0);
        cap.sys_buf.lock().unwrap().extend([1000i16, -1000]);
        cap.mic_buf.lock().unwrap().extend([1000i16, -1000]);
        let samples = decode_pcm_bytes(&cap.drain_pcm_bytes());
        assert_eq!(samples, [2496, -2496]);

        let levels = cap.levels();
        assert!((levels.system_peak - 1995.0 / 32_768.0).abs() < 1e-6);
        assert!((levels.mic_peak - 501.0 / 32_768.0).abs() < 1e-6);
        assert!(!levels.system_clipped);
        assert!(!levels.mic_clipped);

        // 只有一侧有数据时不输出，电平归零。
        cap.sys_buf.lock().unwrap().extend([1000i16, -1000]);
        assert!(cap.drain_pcm_bytes().is_empty());
        assert_eq!(cap.levels(), AudioLevels::default());
    }

    #[test]
    fn configured_device_ids_are_trimmed_and_empty_ids_follow_default() {
        assert_eq!(normalize_device_id(None), None);
        assert_eq!(normalize_device_id(Some("")), None);
        assert_eq!(normalize_device_id(Some("   ")), None);
        assert_eq!(
            normalize_device_id(Some("  {0.0.0.00000000}.speaker ")),
            Some("{0.0.0.00000000}.speaker".to_string())
        );
    }
}
