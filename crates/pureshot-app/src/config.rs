use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use pureshot_core::{PhysicalRect, Rgba};
use pureshot_ocr::{
    AiApiProtocol, AiProviderPreset, AiTranslatorConfig, AiVisionOcrConfig, FreeTranslateChannel,
    LocalOcrConfig, OcrConfig, OcrProviderKind, PpOcrConfig, TranslateConfig, TranslateEngineKind,
    WindowsOcrConfig,
};
use pureshot_platform::{
    local_datetime_stamp, parse_hotkey, DEFAULT_CAPTURE_HOTKEY, MAX_EXTRA_CAPTURE_HOTKEYS,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};

use crate::theme;

use pureshot_ui::config::{
    arrow_style_key, clamp_history_limit, clamp_update_failures, escape_toml, format_hex_rgb,
    line_style_key, mosaic_effect_key, parse_arrow_style, parse_line_style, parse_mosaic_effect,
    parse_shape_kind, parse_step_format, parse_stroke_mode, shape_kind_key, step_format_key,
    stroke_mode_key, unescape_toml, DEFAULT_THEME_BORDER_COLOR, DEFAULT_THEME_BUTTON_COLOR,
    DEFAULT_THEME_BUTTON_HOVER_COLOR, DEFAULT_THEME_CONTROL_BORDER_COLOR, LABEL_BOX_COLOR,
};
pub use pureshot_ui::config::{normalize_theme_color, parse_theme_color, AnnotationPrefs};
use pureshot_ui::save_name::{format_save_name, SaveNameContext};
use pureshot_ui::selection_aspect::AspectRatio;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RUN_REG_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "PureShot";
const RUN_REG_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE_NAME_W: PCWSTR = w!("PureShot");
const DATA_DIR_REG_SUBKEY: PCWSTR = w!("Software\\PureShot");
const DATA_DIR_REG_VALUE: PCWSTR = w!("DataDir");

static ACTIVE_DATA_DIR: OnceLock<RwLock<PathBuf>> = OnceLock::new();

/// 选区命名预设：名称 + 全局屏幕物理像素矩形。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionPreset {
    pub name: String,
    pub rect: PhysicalRect,
}

/// AI 模型档案：一套可切换的厂商/协议/端点/模型/Key 组合。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AiModelProfile {
    /// 档案名称（唯一键；空或重复会被忽略/去重）。
    pub name: String,
    /// 厂商预设标识：`custom` / `openai` / `qwen` / `deepseek` / `doubao` / `kimi` / `gemini` / `glm`。
    pub provider: String,
    /// 接口协议：`openai` / `ollama` / `anthropic`。
    pub protocol: String,
    pub endpoint: String,
    pub model: String,
    pub api_key: String,
}

/// 配置字符串字段的百分号编码：仅编码分隔符、`%` 与不可打印/非 ASCII 字节，保证单行 TOML 往返。
fn encode_cfg_field(value: &str) -> String {
    let mut out = String::new();
    for b in value.as_bytes() {
        let safe = b.is_ascii_graphic() && !matches!(*b, b'%' | b'|' | b';' | b',');
        if safe {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 与 [`encode_cfg_field`] 配对的解码；非法 `%` 序列原样保留。
fn decode_cfg_field(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 编码选区预设：`名字|x,y,w,h`，多条以 `;` 连接。
pub fn encode_selection_presets(presets: &[SelectionPreset]) -> String {
    presets
        .iter()
        .map(|p| {
            format!(
                "{}|{},{},{},{}",
                encode_cfg_field(&p.name),
                p.rect.x,
                p.rect.y,
                p.rect.width,
                p.rect.height
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// 解码选区预设；非法项跳过，宽高必须大于 0，最多保留 12 条。
pub fn decode_selection_presets(src: &str) -> Vec<SelectionPreset> {
    let mut out = Vec::new();
    for item in src.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let Some((name, rect)) = item.split_once('|') else {
            continue;
        };
        let name = decode_cfg_field(name);
        let parts: Vec<&str> = rect.split(',').collect();
        if name.trim().is_empty() || parts.len() != 4 {
            continue;
        }
        if let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
            parts[0].parse::<i32>(),
            parts[1].parse::<i32>(),
            parts[2].parse::<u32>(),
            parts[3].parse::<u32>(),
        ) {
            if w > 0 && h > 0 {
                out.push(SelectionPreset {
                    name,
                    rect: PhysicalRect::new(x, y, w, h),
                });
                if out.len() >= 12 {
                    break;
                }
            }
        }
    }
    out
}

/// 编码 AI 模型档案：字段以 `|` 分隔、档案以 `;` 连接，各字段百分号编码。
pub fn encode_ai_profiles(profiles: &[AiModelProfile]) -> String {
    profiles
        .iter()
        .filter(|p| !p.name.trim().is_empty())
        .map(|p| {
            [
                &p.name,
                &p.provider,
                &p.protocol,
                &p.endpoint,
                &p.model,
                &p.api_key,
            ]
            .map(|f| encode_cfg_field(f))
            .join("|")
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// 解码 AI 模型档案；字段缺失的行跳过。
pub fn decode_ai_profiles(src: &str) -> Vec<AiModelProfile> {
    let mut out: Vec<AiModelProfile> = Vec::new();
    for item in src.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let fields: Vec<String> = item.split('|').map(decode_cfg_field).collect();
        if fields.len() != 6 {
            continue;
        }
        let name = fields[0].trim().to_string();
        if name.is_empty() || out.iter().any(|p| p.name == name) {
            continue;
        }
        out.push(AiModelProfile {
            name,
            provider: fields[1].clone(),
            protocol: fields[2].clone(),
            endpoint: fields[3].clone(),
            model: fields[4].clone(),
            api_key: fields[5].clone(),
        });
        if out.len() >= 16 {
            break;
        }
    }
    out
}

/// 应用全局持久化配置（零外部序列化依赖，以标准 TOML 键值落盘至 `%APPDATA%\PureShot\config.toml`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub auto_save: bool,
    pub save_dir: String,
    pub file_prefix: String,
    /// 保存文件名模板；默认 `{prefix}_{datetime}`，旧值 `datetime`/`timestamp` 由展开逻辑兼容。
    pub save_name_format: String,
    /// 保存图片格式：`png` / `jpeg` / `bmp`。
    pub save_image_format: String,
    /// JPEG 编码质量（1–100）。
    pub save_jpeg_quality: u32,
    /// PNG 压缩级别：`fast` / `balanced` / `best`。
    pub png_compression: String,
    pub pin_card_style: String,
    pub pin_double_click: String,
    pub pin_default_topmost: bool,
    /// 正常退出时持久化活动贴图，下次启动恢复。
    pub pin_persist: bool,
    /// 持久化恢复的活动贴图数量上限。
    pub pin_persist_limit: u32,
    /// 是否把最近关闭的贴图写入磁盘关闭归档。
    pub pin_persist_closed: bool,
    /// 长图贴图初始缩放适配屏幕。
    pub pin_auto_fit: bool,
    /// 复制贴图后关闭贴图窗口。
    pub pin_copy_close: bool,
    /// 贴图态中键动作：`none` / `close` / `reset`。
    pub pin_middle_click_action: String,
    /// 贴图拖到屏幕顶部边缘后自动收起为窄条，单击恢复。
    pub pin_hide_to_top: bool,
    pub ocr_engine: String,
    pub ocr_fallback_windows: bool,
    pub local_ocr_bridge: String,
    pub local_ocr_exe: String,
    pub local_ocr_dir: String,
    pub pp_ocr_worker: String,
    pub pp_ocr_models: String,
    /// AI 视觉服务厂商预设键：`custom` / `openai` / `qwen` / `deepseek` / `doubao` / `kimi` / `gemini` / `glm`。
    pub ai_ocr_provider: String,
    pub ai_ocr_protocol: String,
    pub ai_ocr_endpoint: String,
    pub ai_ocr_model: String,
    pub ai_ocr_api_key: String,
    /// 独立保存的 AI 模型多档案（AI OCR 与 AI 转换共用）。
    pub ai_profiles: Vec<AiModelProfile>,
    /// 当前激活的 AI 档案名称；空表示直接使用 `ai_ocr_*` 字段。
    pub ai_active_profile: String,
    /// OCR 识别后自动动作：`none` / `copy` / `copy_close`。
    pub ocr_after_action: String,
    /// OCR 文本整理：`keep` / `join_lines`。
    pub ocr_formatting: String,
    /// OCR 标点转换：`keep` / `halfwidth` / `fullwidth`。
    pub ocr_punctuation: String,
    /// 独立翻译引擎：`auto` / `ai` / `free`。
    pub translate_engine: String,
    pub translate_protocol: String,
    pub translate_endpoint: String,
    pub translate_model: String,
    pub translate_api_key: String,
    /// 目标语言：`auto` / `zh-CN` / `en` / `ja` / `ko`。
    pub translate_target_lang: String,
    /// 免 Key 在线翻译首选渠道：`bing` / `google`，失败时自动切换另一渠道。
    pub translate_free_priority: String,
    pub auto_start: bool,
    /// 是否在启动进入系统托盘后显示提示通知。
    pub notify_on_startup: bool,
    /// 设置中心主按钮色，支持 #RRGGBB 或 #RRGGBBAA。
    pub theme_button_color: String,
    /// 主按钮悬停色。
    pub theme_button_hover_color: String,
    /// 卡片、弹层和下拉菜单边框色。
    pub theme_border_color: String,
    /// 输入框、次级按钮和复选框边界色。
    pub theme_control_border_color: String,
    /// 设置中心明暗模式：`system` / `light` / `dark`。
    pub ui_theme: String,
    /// 设置中心侧边栏是否收起（仅影响设置窗口布局）。
    pub settings_sidebar_collapsed: bool,
    /// 检查更新源：`cnb` / `github`。
    pub update_source: String,
    /// 启动时自动检查新版本并展示托盘/红点/桌面提醒（关闭后仍可手动检查更新）。
    pub auto_check_update: bool,
    /// 用户选择暂不提醒的版本标签（例如 `v0.4.0`）。
    pub ignored_update_version: String,
    /// 自动检查频率：`daily` / `weekly` / `manual`。
    pub update_check_interval: String,
    /// 最近一次成功检查的 Unix 时间戳（秒）。
    pub last_check_time: u64,
    /// 跳过提醒的版本标签。
    pub skipped_version: String,
    /// 更新源条件请求缓存标识。
    pub update_etag: String,
    /// 下次自动重试时间及连续失败次数。
    pub update_retry_at: u64,
    pub update_failures: u8,
    pub show_shortcut_guide: bool,
    pub default_window_snap: bool,
    /// 选区默认宽高比键（`AspectRatio::key()`），默认 `free`。
    pub selection_aspect: String,
    /// 截图时把系统鼠标指针合成进采集帧。
    pub capture_cursor: bool,
    /// 截图态双击动作：`copy` / `save` / `pin` / `ocr` / `cancel` / `none`。
    pub capture_double_click_action: String,
    /// 截图态中键动作：`none` / `pin` / `copy` / `save` / `ocr` / `cancel`。
    pub capture_middle_click_action: String,
    /// 选区成品样式预设：`none` / `rounded` / `card`。
    pub selection_style: String,
    /// 静默执行总开关：开启后快速选区热键按静默动作直接执行。
    pub silent_execution_enabled: bool,
    /// 静默主操作：`copy` / `pin` / `save` / `ocr`。
    pub silent_execution_action: String,
    /// 静默后置动作：`none` / `save_after_copy` / `copy_after_pin` / `copy_file_after_save`。
    pub silent_post_action: String,
    pub history_limit: usize,
    /// 历史保留天数；0 表示不限（范围 0..=365）。
    pub history_max_age_days: u32,
    /// 历史磁盘占用上限 MB；0 表示不限（范围 0..=10240）。
    pub history_max_disk_mb: u32,
    /// 是否记录新的历史条目；关闭后不清理旧数据。
    pub history_enabled: bool,
    /// 历史模式：`results` / `full`。
    pub history_mode: String,
    pub hotkey_capture: String,
    pub hotkey_capture_extra: Vec<String>,
    pub hotkey_quick_copy: String,
    /// 延迟截图的全局快捷键，留空表示未绑定。
    pub hotkey_delayed_capture: String,
    pub hotkey_pin: String,
    pub hotkey_toggle_pins: String,
    /// 全局翻译截图快捷键：空表示使用默认 `Ctrl+Alt+T`。
    pub hotkey_translate: String,
    /// 窗口截图直达热键，留空表示不注册。
    pub hotkey_capture_window: String,
    /// 显示器截图直达热键，留空表示不注册。
    pub hotkey_capture_monitor: String,
    /// 全屏截图直达热键，留空表示不注册。
    pub hotkey_capture_fullscreen: String,
    /// 重复上次选区热键，留空表示不注册。
    pub hotkey_capture_last: String,
    /// OCR 截图热键，留空表示不注册。
    pub hotkey_ocr: String,
    /// 划词翻译热键（读取前台应用选中文字并翻译），留空表示不注册。
    pub hotkey_translate_selection: String,
    /// 延迟截图秒数（1–30），用于延迟截图热键。
    pub delay_capture_seconds: u32,
    /// 截图/录制中误触关闭快捷键时是否需要二次确认。
    pub confirm_exit_shortcut: bool,
    /// UIA 元素之外用像素投影检测文本行/图标作为吸附兜底。
    pub smart_pixel_snap: bool,
    /// 选区命名预设列表。
    pub selection_presets: Vec<SelectionPreset>,
    pub recent_colors: Vec<String>,
    pub last_selection: Option<PhysicalRect>,
    pub annotation: AnnotationPrefs,
    /// 上次录屏选择的容器格式：`mp4` / `gif`。
    pub record_format: String,
    /// 上次录屏选择的帧率（15 / 24 / 30 / 60）。
    pub record_fps: u32,
    /// 上次录屏选择的延迟秒数（0 / 1 / 2 / 3 / 5 / 10）。
    pub record_delay: u32,
    /// 录屏时把录屏工具栏与选项弹层从录制画面中排除（需 Windows 10 2004+）。
    pub record_hide_self: bool,
    /// 录屏时绘制跟随光标的鼠标高亮环。
    pub record_mouse_highlight: bool,
    /// 录屏声音来源：`none` / `system` / `mic` / `both`。
    pub record_audio_source: String,
    /// 系统声音输出设备 ID；空表示跟随系统默认。
    pub record_speaker_id: String,
    /// 麦克风设备 ID；空表示跟随系统默认。
    pub record_microphone_id: String,
    /// 系统声音增益（dB，-24..=24）。
    pub record_audio_gain_system: i32,
    /// 麦克风增益（dB，-24..=24）。
    pub record_audio_gain_mic: i32,
    /// 录屏保存目录；空表示沿用 `save_dir`。
    pub record_save_dir: String,
    /// 录屏文件名模板；空表示沿用 `save_name_format`。
    pub record_name_template: String,
    /// 录屏时绘制鼠标移动轨迹。
    pub record_mouse_trail: bool,
    /// 录屏时显示点击强化波纹。
    pub record_click_effect: bool,
    /// 录屏视频编码器：`h264` / `h265`（HEVC 不可用时回退 H.264）。
    pub record_codec: String,
    /// 录屏允许 Media Foundation 硬件编码器。
    pub record_hardware_encode: bool,
    /// 录屏画质：`low` / `balanced` / `high`（映射码率倍率）。
    pub record_quality: String,
    /// 录屏最大输出边长（像素）；0 表示原尺寸，超限时等比缩小。
    pub record_max_size: u32,
    /// 录屏编码预设：`speed` / `balanced` / `quality`。
    pub record_encoding_preset: String,
    /// 录屏全局快捷键；空表示使用默认 `Ctrl+Shift+R`。
    pub hotkey_record: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            auto_save: false,
            save_dir: default_save_dir().to_string_lossy().into_owned(),
            file_prefix: "PureShot".into(),
            save_name_format: "{prefix}_{datetime}".into(),
            save_image_format: "png".into(),
            save_jpeg_quality: 90,
            png_compression: "balanced".into(),
            pin_card_style: "elevated".into(),
            pin_double_click: "close".into(),
            pin_default_topmost: true,
            // 负责人未确认前按设计文档回退默认关闭，保持现有退出行为不变。
            pin_persist: false,
            pin_persist_limit: 20,
            pin_persist_closed: true,
            pin_auto_fit: true,
            pin_copy_close: false,
            pin_middle_click_action: "none".into(),
            pin_hide_to_top: true,
            record_format: "mp4".into(),
            record_fps: 30,
            record_delay: 3,
            record_hide_self: true,
            record_mouse_highlight: false,
            record_audio_source: "system".into(),
            record_speaker_id: String::new(),
            record_microphone_id: String::new(),
            record_audio_gain_system: 0,
            record_audio_gain_mic: 0,
            record_save_dir: String::new(),
            record_name_template: String::new(),
            record_mouse_trail: false,
            record_click_effect: true,
            record_codec: "h264".into(),
            record_hardware_encode: true,
            record_quality: "balanced".into(),
            record_max_size: 0,
            record_encoding_preset: "balanced".into(),
            hotkey_record: String::new(),
            ocr_engine: "local".into(),
            ocr_fallback_windows: true,
            local_ocr_bridge: String::new(),
            local_ocr_exe: String::new(),
            local_ocr_dir: String::new(),
            pp_ocr_worker: String::new(),
            pp_ocr_models: String::new(),
            ai_ocr_provider: "custom".into(),
            ai_ocr_protocol: "openai".into(),
            ai_ocr_endpoint: String::new(),
            ai_ocr_model: String::new(),
            ai_ocr_api_key: String::new(),
            ai_profiles: Vec::new(),
            ai_active_profile: String::new(),
            ocr_after_action: "none".into(),
            ocr_formatting: "keep".into(),
            ocr_punctuation: "keep".into(),
            translate_engine: "auto".into(),
            translate_protocol: "openai".into(),
            translate_endpoint: String::new(),
            translate_model: String::new(),
            translate_api_key: String::new(),
            translate_target_lang: "auto".into(),
            translate_free_priority: "bing".into(),
            auto_start: false,
            notify_on_startup: true,
            theme_button_color: DEFAULT_THEME_BUTTON_COLOR.into(),
            theme_button_hover_color: DEFAULT_THEME_BUTTON_HOVER_COLOR.into(),
            theme_border_color: DEFAULT_THEME_BORDER_COLOR.into(),
            theme_control_border_color: DEFAULT_THEME_CONTROL_BORDER_COLOR.into(),
            ui_theme: "system".into(),
            settings_sidebar_collapsed: false,
            update_source: "github".into(),
            auto_check_update: true,
            ignored_update_version: String::new(),
            update_check_interval: "daily".into(),
            last_check_time: 0,
            skipped_version: String::new(),
            update_etag: String::new(),
            update_retry_at: 0,
            update_failures: 0,
            show_shortcut_guide: true,
            default_window_snap: false,
            selection_aspect: "free".into(),
            capture_cursor: false,
            capture_double_click_action: "copy".into(),
            capture_middle_click_action: "none".into(),
            selection_style: "none".into(),
            silent_execution_enabled: false,
            silent_execution_action: "copy".into(),
            silent_post_action: "none".into(),
            history_limit: 50,
            history_max_age_days: 0,
            history_max_disk_mb: 0,
            history_enabled: true,
            history_mode: "results".into(),
            hotkey_capture: String::new(),
            hotkey_capture_extra: Vec::new(),
            hotkey_quick_copy: String::new(),
            hotkey_delayed_capture: String::new(),
            hotkey_pin: String::new(),
            hotkey_toggle_pins: String::new(),
            hotkey_translate: String::new(),
            hotkey_capture_window: String::new(),
            hotkey_capture_monitor: String::new(),
            hotkey_capture_fullscreen: String::new(),
            hotkey_capture_last: String::new(),
            hotkey_ocr: String::new(),
            hotkey_translate_selection: String::new(),
            delay_capture_seconds: 5,
            confirm_exit_shortcut: true,
            smart_pixel_snap: false,
            selection_presets: Vec::new(),
            recent_colors: Vec::new(),
            last_selection: None,
            annotation: AnnotationPrefs::default(),
        }
    }
}

impl AppConfig {
    /// 获取默认配置与数据根目录（`%APPDATA%\PureShot`）。
    pub fn default_app_data_dir() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("PureShot");
        }
        PathBuf::from("PureShotData")
    }

    /// 获取当前生效的配置与数据根目录（默认 `%APPDATA%\PureShot`，可通过设置迁移至自定义路径）。
    pub fn app_data_dir() -> PathBuf {
        let lock = ACTIVE_DATA_DIR.get_or_init(|| RwLock::new(resolve_initial_data_dir()));
        lock.read()
            .map(|p| p.clone())
            .unwrap_or_else(|_| Self::default_app_data_dir())
    }

    /// 判断当前是否正在使用自定义配置与数据目录。
    pub fn is_custom_data_dir() -> bool {
        normalize_dir_key(&Self::app_data_dir()) != normalize_dir_key(&Self::default_app_data_dir())
    }

    pub fn config_path() -> PathBuf {
        Self::app_data_dir().join("config.toml")
    }

    /// 切换配置与数据根目录（传入 `None` 表示恢复默认的 `%APPDATA%\PureShot`）。
    ///
    /// - 若目标目录尚无 `config.toml`，会自动迁移当前 `config.toml`、`history/` 与 `error.log` 并清理旧目录残留；
    /// - 若目标目录已存在 `config.toml`，则直接切换并加载目标目录配置，避免覆盖已有备份。
    pub fn change_data_dir(
        current: &Self,
        target: Option<&Path>,
    ) -> Result<DataDirSwitchOutcome, String> {
        let old_dir = Self::app_data_dir();
        let new_dir = match target {
            Some(p) => {
                let s = p.to_string_lossy().trim().to_string();
                if s.is_empty() {
                    return Err("目标目录路径不能为空".into());
                }
                PathBuf::from(s)
            }
            None => Self::default_app_data_dir(),
        };

        if normalize_dir_key(&old_dir) == normalize_dir_key(&new_dir) {
            return Ok(DataDirSwitchOutcome::Unchanged);
        }

        // 切换前确保当前内存配置至少已落盘（若目标目录尚无配置则随迁移一起带过去）
        let _ = current.save_to(&old_dir.join("config.toml"));

        let used_existing =
            migrate_data_dir_files(&old_dir, &new_dir).map_err(|e| format!("迁移目录失败：{e}"))?;

        let custom_reg =
            if normalize_dir_key(&new_dir) == normalize_dir_key(&Self::default_app_data_dir()) {
                None
            } else {
                Some(new_dir.as_path())
            };
        write_custom_data_dir_to_registry(custom_reg)
            .map_err(|e| format!("保存数据目录路径失败：{e}"))?;

        let lock = ACTIVE_DATA_DIR.get_or_init(|| RwLock::new(new_dir.clone()));
        if let Ok(mut guard) = lock.write() {
            *guard = new_dir.clone();
        }

        if used_existing {
            Ok(DataDirSwitchOutcome::SwitchedExisting(Self::load_from(
                &new_dir.join("config.toml"),
            )))
        } else {
            if !new_dir.join("config.toml").is_file() {
                current
                    .save_to(&new_dir.join("config.toml"))
                    .map_err(|e| format!("写入新配置文件失败：{e}"))?;
            }
            Ok(DataDirSwitchOutcome::Migrated(Self::load_from(
                &new_dir.join("config.toml"),
            )))
        }
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::from_toml_str(&content)
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::config_path();
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        use windows::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        // 所有保存都在主线程合并最新配置；锁和同目录原子替换避免半写入文件。
        static SAVE_LOCK: Mutex<()> = Mutex::new(());
        let _guard = SAVE_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
        let result = (|| {
            let mut file = fs::File::create(&temp)?;
            file.write_all(self.to_toml_string().as_bytes())?;
            file.sync_all()?;
            drop(file);
            let from = windows::core::HSTRING::from(temp.as_os_str());
            let to = windows::core::HSTRING::from(path.as_os_str());
            unsafe {
                MoveFileExW(
                    &from,
                    &to,
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            }
            .map_err(std::io::Error::from)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    /// 更新结果只在 UI 线程合并，不让网络线程覆盖其他用户设置。
    pub fn record_update_check(&mut self, check: &crate::updater::ReleaseCheck, automatic: bool) {
        if let crate::updater::UpdateCheckResult::Failed(error) = &check.result {
            if automatic {
                self.update_failures = self.update_failures.saturating_add(1).min(3);
                self.update_retry_at = crate::update_schedule::unix_now().saturating_add(
                    crate::update_schedule::retry_delay(
                        self.update_failures,
                        &self.update_check_interval,
                        self.last_check_time,
                    ),
                );
                tracing::warn!(%error, failures = self.update_failures, "automatic update check failed; retry scheduled");
            }
        } else {
            self.last_check_time = crate::update_schedule::unix_now();
            self.update_retry_at = 0;
            self.update_failures = 0;
            if let Some(etag) = &check.etag {
                self.update_etag.clone_from(etag);
            }
        }
    }

    /// 同步后台检查元数据，不改动设置页正在编辑的用户选项。
    pub fn copy_update_metadata(&mut self, other: &Self) {
        self.last_check_time = other.last_check_time;
        self.update_retry_at = other.update_retry_at;
        self.update_failures = other.update_failures;
        self.update_etag.clone_from(&other.update_etag);
    }

    /// 合并磁盘快照中的录屏偏好（录屏浮窗会绕过主程序内存副本直接写盘）。
    pub(crate) fn merge_record_prefs_from(&mut self, disk: &Self) {
        self.record_format = disk.record_format.clone();
        self.record_fps = disk.record_fps;
        self.record_delay = disk.record_delay;
        self.record_hide_self = disk.record_hide_self;
        self.record_mouse_highlight = disk.record_mouse_highlight;
        self.record_audio_source = disk.record_audio_source.clone();
        self.record_speaker_id = disk.record_speaker_id.clone();
        self.record_microphone_id = disk.record_microphone_id.clone();
        self.record_audio_gain_system = disk.record_audio_gain_system;
        self.record_audio_gain_mic = disk.record_audio_gain_mic;
        self.record_mouse_trail = disk.record_mouse_trail;
        self.record_click_effect = disk.record_click_effect;
        // 翻译窗口也会直接写盘目标语言；主程序内存快照里是旧值，直接保存会覆盖回去。
        if !disk.translate_target_lang.is_empty() {
            self.translate_target_lang = disk.translate_target_lang.clone();
        }
        // 蒙层选区预设面板也会直接写盘；主程序内存快照里是旧值，直接保存会覆盖回去。
        self.selection_presets = disk.selection_presets.clone();
    }

    /// 保存配置，但保留磁盘上由录屏浮窗独立写入的最新录屏偏好。
    /// 主程序持有的是启动时的内存快照，直接整体保存会把录屏选择覆盖回旧值。
    pub fn save_merging_record_prefs(&mut self) -> std::io::Result<()> {
        self.merge_record_prefs_from(&Self::load());
        self.save()
    }

    /// 记录最近取色值（去重并置顶，最多保留 10 条）。
    pub fn push_recent_color(&mut self, color: &str) {
        let trimmed = color.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_colors
            .retain(|c| !c.eq_ignore_ascii_case(trimmed));
        self.recent_colors.insert(0, trimmed.to_string());
        self.recent_colors.truncate(10);
    }

    /// 将应用持久化配置转换为 `pureshot-ocr` 运行时配置。
    /// AI 档案数量上限。
    pub const MAX_AI_PROFILES: usize = 16;

    /// AI 档案名称最大字符数。
    const MAX_AI_PROFILE_NAME_CHARS: usize = 40;

    /// 当前厂商预设键（未知值回退 `custom`）。
    pub fn normalized_ai_provider(&self) -> &'static str {
        AiProviderPreset::from_key(&self.ai_ocr_provider).id
    }

    /// 当前编辑区（`ai_ocr_*`）对应的档案对象；名称取当前激活档案名（可能为空）。
    pub fn ai_current_profile(&self) -> AiModelProfile {
        AiModelProfile {
            name: self.ai_active_profile.trim().to_string(),
            provider: self.normalized_ai_provider().to_string(),
            protocol: AiApiProtocol::from_key(&self.ai_ocr_protocol)
                .as_key()
                .to_string(),
            endpoint: self.ai_ocr_endpoint.trim().to_string(),
            model: self.ai_ocr_model.trim().to_string(),
            api_key: self.ai_ocr_api_key.trim().to_string(),
        }
    }

    /// 保存档案时的默认名称：`厂商/模型`（模型为空时为「厂商 档案」）。
    pub fn default_ai_profile_name(&self) -> String {
        let provider = self.normalized_ai_provider();
        let model = self.ai_ocr_model.trim();
        if model.is_empty() {
            format!("{provider} 档案")
        } else {
            format!("{provider}/{model}")
        }
    }

    /// 校验并规范化档案名称：去首尾空白，禁止为空，最长 40 字符。
    fn normalize_ai_profile_name(name: &str) -> Result<String, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("请先填写 AI 档案名称".into());
        }
        if trimmed.chars().count() > Self::MAX_AI_PROFILE_NAME_CHARS {
            return Err(format!(
                "AI 档案名称不能超过 {} 个字符",
                Self::MAX_AI_PROFILE_NAME_CHARS
            ));
        }
        Ok(trimmed.to_string())
    }

    /// 把当前编辑区（`ai_ocr_*`）保存为命名档案并设为激活：同名覆盖，最多 16 个。
    pub fn save_ai_profile(&mut self, name: &str) -> Result<String, String> {
        let name = Self::normalize_ai_profile_name(name)?;
        let mut profile = self.ai_current_profile();
        profile.name = name.clone();
        if let Some(existing) = self.ai_profiles.iter_mut().find(|p| p.name == name) {
            *existing = profile;
        } else {
            if self.ai_profiles.len() >= Self::MAX_AI_PROFILES {
                return Err(format!(
                    "最多保存 {} 个 AI 档案，请先删除不用的档案",
                    Self::MAX_AI_PROFILES
                ));
            }
            self.ai_profiles.push(profile);
        }
        self.ai_active_profile = name.clone();
        Ok(name)
    }

    /// 把当前编辑区的修改同步回已激活档案（未激活时无操作）。
    pub fn sync_active_ai_profile(&mut self) {
        let active = self.ai_active_profile.trim().to_string();
        if active.is_empty() {
            return;
        }
        let mut updated = self.ai_current_profile();
        updated.name = active.clone();
        if let Some(existing) = self.ai_profiles.iter_mut().find(|p| p.name == active) {
            *existing = updated;
        }
    }

    /// 切换到指定已保存档案：把档案字段加载到 `ai_ocr_*` 编辑区并设为激活。
    pub fn switch_ai_profile(&mut self, name: &str) -> bool {
        let trimmed = name.trim();
        let Some(profile) = self.ai_profiles.iter().find(|p| p.name == trimmed).cloned() else {
            return false;
        };
        self.ai_ocr_provider = AiProviderPreset::from_key(&profile.provider).id.to_string();
        self.ai_ocr_protocol = AiApiProtocol::from_key(&profile.protocol)
            .as_key()
            .to_string();
        self.ai_ocr_endpoint = profile.endpoint;
        self.ai_ocr_model = profile.model;
        self.ai_ocr_api_key = profile.api_key;
        self.ai_active_profile = profile.name;
        true
    }

    /// 解除当前配置与已保存档案的关联（保留编辑区字段，不删除档案）。
    pub fn clear_active_ai_profile(&mut self) {
        self.ai_active_profile.clear();
    }

    /// 删除指定档案；若删除的是当前激活档案，仅清除激活标记并保留编辑区字段。
    pub fn delete_ai_profile(&mut self, name: &str) -> bool {
        let trimmed = name.trim();
        let before = self.ai_profiles.len();
        self.ai_profiles.retain(|p| p.name != trimmed);
        let removed = self.ai_profiles.len() != before;
        if removed && self.ai_active_profile.trim() == trimmed {
            self.ai_active_profile.clear();
        }
        removed
    }

    /// 应用厂商预设：写入协议、默认 Endpoint 与建议模型（不改 API Key）。
    ///
    /// - 厂商与当前编辑区不同：解除旧档案关联，避免把已保存档案覆盖成新厂商配置；
    /// - 厂商未变化（含重复套用同一预设）且当前有关联档案：默认值会同步回该档案。
    ///
    /// 返回是否发生变更。
    pub fn apply_ai_provider_preset(&mut self, provider: &str) -> bool {
        let preset = AiProviderPreset::from_key(provider);
        let previous = self.normalized_ai_provider();
        let mut changed = false;
        if !preset.is_custom() {
            if self.ai_ocr_protocol != preset.protocol {
                self.ai_ocr_protocol = preset.protocol.to_string();
                changed = true;
            }
            if self.ai_ocr_endpoint != preset.endpoint {
                self.ai_ocr_endpoint = preset.endpoint.to_string();
                changed = true;
            }
            if self.ai_ocr_model != preset.model {
                self.ai_ocr_model = preset.model.to_string();
                changed = true;
            }
        }
        if self.ai_ocr_provider != preset.id {
            self.ai_ocr_provider = preset.id.to_string();
            changed = true;
        }
        if preset.id != previous {
            // 换上另一家厂商：从已保存档案脱钩，便于另存新档案。
            self.clear_active_ai_profile();
        } else {
            self.sync_active_ai_profile();
        }
        changed
    }

    pub fn to_ocr_config(&self) -> OcrConfig {
        let provider = match self.ocr_engine.as_str() {
            "windows" => OcrProviderKind::WindowsNative,
            "pp_ocr" => OcrProviderKind::PpOcr,
            "ai" => OcrProviderKind::AiVision,
            "auto" => OcrProviderKind::Auto,
            _ => OcrProviderKind::LocalOcr,
        };
        let opt_path = |s: &str| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
        };
        OcrConfig {
            provider,
            fallback_to_windows: self.ocr_fallback_windows,
            local: LocalOcrConfig {
                ocr_exe_path: opt_path(&self.local_ocr_exe),
                runtime_dir: opt_path(&self.local_ocr_dir),
                bridge_exe: opt_path(&self.local_ocr_bridge),
            },
            windows: WindowsOcrConfig::default(),
            pp_ocr: PpOcrConfig {
                worker_exe: opt_path(&self.pp_ocr_worker),
                model_dir: opt_path(&self.pp_ocr_models),
                ..PpOcrConfig::default()
            },
            ai_vision: AiVisionOcrConfig {
                protocol: AiApiProtocol::from_key(&self.ai_ocr_protocol),
                endpoint: self.ai_ocr_endpoint.trim().to_string(),
                api_key: self.ai_ocr_api_key.trim().to_string(),
                model: self.ai_ocr_model.trim().to_string(),
                ..AiVisionOcrConfig::default()
            },
        }
    }

    /// 将应用持久化配置转换为独立的翻译运行时配置。
    pub fn to_translate_config(&self) -> TranslateConfig {
        TranslateConfig {
            engine: match self.translate_engine.as_str() {
                "ai" => TranslateEngineKind::Ai,
                "free" => TranslateEngineKind::Free,
                _ => TranslateEngineKind::Auto,
            },
            ai: AiTranslatorConfig {
                protocol: AiApiProtocol::from_key(&self.translate_protocol),
                endpoint: self.translate_endpoint.trim().to_string(),
                api_key: self.translate_api_key.trim().to_string(),
                model: self.translate_model.trim().to_string(),
            },
            target_lang: self.translate_target_lang.clone(),
            free_priority: FreeTranslateChannel::from_key(&self.translate_free_priority),
        }
    }

    /// 当前保存图片格式对应的文件扩展名（不含点）。
    pub fn image_file_extension(&self) -> &'static str {
        match self.save_image_format.as_str() {
            "jpeg" => "jpg",
            "bmp" => "bmp",
            _ => "png",
        }
    }

    /// 按当前文件名模板与截图来源上下文生成自动保存截图的文件名（含当前格式扩展名，不含目录）。
    pub fn format_auto_save_filename_with(&self, app: &str, window: &str, monitor: &str) -> String {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let datetime = local_datetime_stamp();
        let png_name = format_save_name(&SaveNameContext {
            prefix: &self.file_prefix,
            template: &self.save_name_format,
            app,
            window,
            monitor,
            datetime: &datetime,
            timestamp,
        });
        replace_filename_extension(&png_name, self.image_file_extension())
    }

    /// 按录屏文件名模板生成录屏文件名（含指定扩展名，不含目录）；模板为空时沿用截图文件名模板。
    pub fn format_record_save_name(&self, extension: &str) -> String {
        let template = if self.record_name_template.trim().is_empty() {
            self.save_name_format.as_str()
        } else {
            self.record_name_template.as_str()
        };
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let datetime = local_datetime_stamp();
        let png_name = format_save_name(&SaveNameContext {
            prefix: &self.file_prefix,
            template,
            app: "",
            window: "",
            monitor: "",
            datetime: &datetime,
            timestamp,
        });
        replace_filename_extension(&png_name, extension)
    }

    /// 按当前命名格式生成自动保存截图的文件名（不含目录）。
    /// 保留默认上下文包装；壳层带截图来源时走 `format_auto_save_filename_with`。
    #[allow(dead_code)]
    pub fn format_auto_save_filename(&self) -> String {
        self.format_auto_save_filename_with("", "", "")
    }

    /// 导出脱敏配置（清除 AI API Key，适合备份分享）。
    /// 读取配置中的主按钮色，手动编辑出错时回退默认蓝。
    pub fn theme_accent_rgba(&self) -> Rgba {
        parse_theme_color(&self.theme_button_color).unwrap_or(theme::ACCENT)
    }

    /// 读取配置中的主按钮悬停色。
    pub fn theme_accent_hover_rgba(&self) -> Rgba {
        parse_theme_color(&self.theme_button_hover_color).unwrap_or(theme::ACCENT_HOVER)
    }

    /// 读取配置中的卡片和弹出层边框色。
    pub fn theme_border_color_rgba(&self) -> Rgba {
        parse_theme_color(&self.theme_border_color).unwrap_or(theme::TOOLBAR_BORDER)
    }

    /// 读取配置中的输入框、次级按钮边界色。
    pub fn theme_control_border_color_rgba(&self) -> Rgba {
        parse_theme_color(&self.theme_control_border_color).unwrap_or(theme::CONTROL_BORDER)
    }

    pub fn to_toml_string_redacted(&self) -> String {
        let mut copy = self.clone();
        copy.ai_ocr_api_key.clear();
        copy.translate_api_key.clear();
        for profile in &mut copy.ai_profiles {
            profile.api_key.clear();
        }
        copy.to_toml_string()
    }

    pub fn to_toml_string(&self) -> String {
        let mut out = String::new();
        out.push_str("# PureShot 配置文件\n");
        out.push_str(&format!("auto_save = {}\n", self.auto_save));
        out.push_str(&format!("save_dir = \"{}\"\n", escape_toml(&self.save_dir)));
        out.push_str(&format!(
            "file_prefix = \"{}\"\n",
            escape_toml(&self.file_prefix)
        ));
        out.push_str(&format!(
            "save_name_format = \"{}\"\n",
            escape_toml(&self.save_name_format)
        ));
        out.push_str(&format!(
            "save_image_format = \"{}\"\n",
            escape_toml(&self.save_image_format)
        ));
        out.push_str(&format!("save_jpeg_quality = {}\n", self.save_jpeg_quality));
        out.push_str(&format!(
            "png_compression = \"{}\"\n",
            escape_toml(&self.png_compression)
        ));
        out.push_str(&format!(
            "pin_card_style = \"{}\"\n",
            escape_toml(&self.pin_card_style)
        ));
        out.push_str(&format!(
            "pin_double_click = \"{}\"\n",
            escape_toml(&self.pin_double_click)
        ));
        out.push_str(&format!(
            "pin_default_topmost = {}\n",
            self.pin_default_topmost
        ));
        out.push_str(&format!("pin_persist = {}\n", self.pin_persist));
        out.push_str(&format!("pin_persist_limit = {}\n", self.pin_persist_limit));
        out.push_str(&format!(
            "pin_persist_closed = {}\n",
            self.pin_persist_closed
        ));
        out.push_str(&format!("pin_auto_fit = {}\n", self.pin_auto_fit));
        out.push_str(&format!("pin_copy_close = {}\n", self.pin_copy_close));
        out.push_str(&format!(
            "pin_middle_click_action = \"{}\"\n",
            escape_toml(&self.pin_middle_click_action)
        ));
        out.push_str(&format!("pin_hide_to_top = {}\n", self.pin_hide_to_top));
        out.push_str(&format!(
            "ocr_engine = \"{}\"\n",
            escape_toml(&self.ocr_engine)
        ));
        out.push_str(&format!(
            "ocr_fallback_windows = {}\n",
            self.ocr_fallback_windows
        ));
        out.push_str(&format!(
            "ocr_after_action = \"{}\"\n",
            escape_toml(&self.ocr_after_action)
        ));
        out.push_str(&format!(
            "ocr_formatting = \"{}\"\n",
            escape_toml(&self.ocr_formatting)
        ));
        out.push_str(&format!(
            "ocr_punctuation = \"{}\"\n",
            escape_toml(&self.ocr_punctuation)
        ));
        out.push_str(&format!(
            "local_ocr_bridge = \"{}\"\n",
            escape_toml(&self.local_ocr_bridge)
        ));
        out.push_str(&format!(
            "local_ocr_exe = \"{}\"\n",
            escape_toml(&self.local_ocr_exe)
        ));
        out.push_str(&format!(
            "local_ocr_dir = \"{}\"\n",
            escape_toml(&self.local_ocr_dir)
        ));
        out.push_str(&format!(
            "pp_ocr_worker = \"{}\"\n",
            escape_toml(&self.pp_ocr_worker)
        ));
        out.push_str(&format!(
            "pp_ocr_models = \"{}\"\n",
            escape_toml(&self.pp_ocr_models)
        ));
        out.push_str(&format!(
            "ai_ocr_provider = \"{}\"\n",
            escape_toml(self.normalized_ai_provider())
        ));
        out.push_str(&format!(
            "ai_ocr_protocol = \"{}\"\n",
            escape_toml(&self.ai_ocr_protocol)
        ));
        out.push_str(&format!(
            "ai_ocr_endpoint = \"{}\"\n",
            escape_toml(&self.ai_ocr_endpoint)
        ));
        out.push_str(&format!(
            "ai_ocr_model = \"{}\"\n",
            escape_toml(&self.ai_ocr_model)
        ));
        out.push_str(&format!(
            "ai_ocr_api_key = \"{}\"\n",
            escape_toml(&self.ai_ocr_api_key)
        ));
        if !self.ai_profiles.is_empty() {
            out.push_str(&format!(
                "ai_profiles = \"{}\"\n",
                escape_toml(&encode_ai_profiles(&self.ai_profiles))
            ));
        }
        if !self.ai_active_profile.trim().is_empty() {
            out.push_str(&format!(
                "ai_active_profile = \"{}\"\n",
                escape_toml(&self.ai_active_profile)
            ));
        }
        out.push_str(&format!(
            "translate_engine = \"{}\"\n",
            escape_toml(&self.translate_engine)
        ));
        out.push_str(&format!(
            "translate_protocol = \"{}\"\n",
            escape_toml(&self.translate_protocol)
        ));
        out.push_str(&format!(
            "translate_endpoint = \"{}\"\n",
            escape_toml(&self.translate_endpoint)
        ));
        out.push_str(&format!(
            "translate_model = \"{}\"\n",
            escape_toml(&self.translate_model)
        ));
        out.push_str(&format!(
            "translate_api_key = \"{}\"\n",
            escape_toml(&self.translate_api_key)
        ));
        out.push_str(&format!(
            "translate_target_lang = \"{}\"\n",
            escape_toml(&self.translate_target_lang)
        ));
        out.push_str(&format!(
            "translate_free_priority = \"{}\"\n",
            escape_toml(&self.translate_free_priority)
        ));
        out.push_str(&format!("auto_start = {}\n", self.auto_start));
        out.push_str(&format!("notify_on_startup = {}\n", self.notify_on_startup));
        out.push_str(&format!(
            "theme_button_color = \"{}\"\n",
            escape_toml(&self.theme_button_color)
        ));
        out.push_str(&format!(
            "theme_button_hover_color = \"{}\"\n",
            escape_toml(&self.theme_button_hover_color)
        ));
        out.push_str(&format!(
            "theme_border_color = \"{}\"\n",
            escape_toml(&self.theme_border_color)
        ));
        out.push_str(&format!(
            "theme_control_border_color = \"{}\"\n",
            escape_toml(&self.theme_control_border_color)
        ));
        out.push_str(&format!("ui_theme = \"{}\"\n", escape_toml(&self.ui_theme)));
        out.push_str(&format!(
            "settings_sidebar_collapsed = {}\n",
            self.settings_sidebar_collapsed
        ));
        out.push_str(&format!(
            "update_source = \"{}\"\n",
            escape_toml(&self.update_source)
        ));
        out.push_str(&format!("auto_check_update = {}\n", self.auto_check_update));
        out.push_str(&format!(
            "update_check_interval = \"{}\"\nlast_check_time = {}\nupdate_retry_at = {}\nupdate_failures = {}\n",
            self.update_check_interval,
            self.last_check_time,
            self.update_retry_at,
            self.update_failures
        ));
        if !self.skipped_version.is_empty() {
            out.push_str(&format!(
                "skipped_version = \"{}\"\n",
                escape_toml(&self.skipped_version)
            ));
        }
        if !self.update_etag.is_empty() {
            out.push_str(&format!(
                "update_etag = \"{}\"\n",
                escape_toml(&self.update_etag)
            ));
        }
        if !self.ignored_update_version.trim().is_empty() {
            out.push_str(&format!(
                "ignored_update_version = \"{}\"\n",
                escape_toml(&self.ignored_update_version)
            ));
        }
        out.push_str(&format!(
            "show_shortcut_guide = {}\n",
            self.show_shortcut_guide
        ));
        out.push_str(&format!(
            "default_window_snap = {}\n",
            self.default_window_snap
        ));
        out.push_str(&format!(
            "selection_aspect = \"{}\"\n",
            escape_toml(&self.selection_aspect)
        ));
        out.push_str(&format!("capture_cursor = {}\n", self.capture_cursor));
        out.push_str(&format!(
            "capture_double_click_action = \"{}\"\n",
            escape_toml(&self.capture_double_click_action)
        ));
        out.push_str(&format!(
            "capture_middle_click_action = \"{}\"\n",
            escape_toml(&self.capture_middle_click_action)
        ));
        out.push_str(&format!(
            "selection_style = \"{}\"\n",
            escape_toml(&self.selection_style)
        ));
        out.push_str(&format!(
            "silent_execution_enabled = {}\n",
            self.silent_execution_enabled
        ));
        out.push_str(&format!(
            "silent_execution_action = \"{}\"\n",
            escape_toml(&self.silent_execution_action)
        ));
        out.push_str(&format!(
            "silent_post_action = \"{}\"\n",
            escape_toml(&self.silent_post_action)
        ));
        out.push_str(&format!("history_limit = {}\n", self.history_limit));
        out.push_str(&format!(
            "history_max_age_days = {}\n",
            self.history_max_age_days
        ));
        out.push_str(&format!(
            "history_max_disk_mb = {}\n",
            self.history_max_disk_mb
        ));
        out.push_str(&format!("history_enabled = {}\n", self.history_enabled));
        out.push_str(&format!(
            "history_mode = \"{}\"\n",
            escape_toml(&self.history_mode)
        ));
        out.push_str(&format!(
            "record_format = \"{}\"\n",
            escape_toml(&self.record_format)
        ));
        out.push_str(&format!("record_fps = {}\n", self.record_fps));
        out.push_str(&format!("record_delay = {}\n", self.record_delay));
        out.push_str(&format!("record_hide_self = {}\n", self.record_hide_self));
        out.push_str(&format!(
            "record_mouse_highlight = {}\n",
            self.record_mouse_highlight
        ));
        out.push_str(&format!(
            "record_audio_source = \"{}\"\n",
            escape_toml(&self.record_audio_source)
        ));
        out.push_str(&format!(
            "record_speaker_id = \"{}\"\n",
            escape_toml(&self.record_speaker_id)
        ));
        out.push_str(&format!(
            "record_microphone_id = \"{}\"\n",
            escape_toml(&self.record_microphone_id)
        ));
        out.push_str(&format!(
            "record_audio_gain_system = {}\n",
            self.record_audio_gain_system
        ));
        out.push_str(&format!(
            "record_audio_gain_mic = {}\n",
            self.record_audio_gain_mic
        ));
        out.push_str(&format!(
            "record_save_dir = \"{}\"\n",
            escape_toml(&self.record_save_dir)
        ));
        out.push_str(&format!(
            "record_name_template = \"{}\"\n",
            escape_toml(&self.record_name_template)
        ));
        out.push_str(&format!(
            "record_mouse_trail = {}\n",
            self.record_mouse_trail
        ));
        out.push_str(&format!(
            "record_click_effect = {}\n",
            self.record_click_effect
        ));
        out.push_str(&format!(
            "record_codec = \"{}\"\n",
            escape_toml(&self.record_codec)
        ));
        out.push_str(&format!(
            "record_hardware_encode = {}\n",
            self.record_hardware_encode
        ));
        out.push_str(&format!(
            "record_quality = \"{}\"\n",
            escape_toml(&self.record_quality)
        ));
        out.push_str(&format!("record_max_size = {}\n", self.record_max_size));
        out.push_str(&format!(
            "record_encoding_preset = \"{}\"\n",
            escape_toml(&self.record_encoding_preset)
        ));
        out.push_str(&format!(
            "hotkey_record = \"{}\"\n",
            escape_toml(&self.hotkey_record)
        ));
        out.push_str(&format!(
            "hotkey_capture = \"{}\"\n",
            escape_toml(&self.hotkey_capture)
        ));
        if !self.hotkey_capture_extra.is_empty() {
            out.push_str(&format!(
                "hotkey_capture_extra = \"{}\"\n",
                escape_toml(&self.hotkey_capture_extra.join("|"))
            ));
        }
        out.push_str(&format!(
            "hotkey_quick_copy = \"{}\"\n",
            escape_toml(&self.hotkey_quick_copy)
        ));
        out.push_str(&format!(
            "hotkey_delayed_capture = \"{}\"\n",
            escape_toml(&self.hotkey_delayed_capture)
        ));
        out.push_str(&format!(
            "hotkey_pin = \"{}\"\n",
            escape_toml(&self.hotkey_pin)
        ));
        out.push_str(&format!(
            "hotkey_toggle_pins = \"{}\"\n",
            escape_toml(&self.hotkey_toggle_pins)
        ));
        out.push_str(&format!(
            "hotkey_translate = \"{}\"\n",
            escape_toml(&self.hotkey_translate)
        ));
        out.push_str(&format!(
            "hotkey_capture_window = \"{}\"\n",
            escape_toml(&self.hotkey_capture_window)
        ));
        out.push_str(&format!(
            "hotkey_capture_monitor = \"{}\"\n",
            escape_toml(&self.hotkey_capture_monitor)
        ));
        out.push_str(&format!(
            "hotkey_capture_fullscreen = \"{}\"\n",
            escape_toml(&self.hotkey_capture_fullscreen)
        ));
        out.push_str(&format!(
            "hotkey_capture_last = \"{}\"\n",
            escape_toml(&self.hotkey_capture_last)
        ));
        out.push_str(&format!(
            "hotkey_ocr = \"{}\"\n",
            escape_toml(&self.hotkey_ocr)
        ));
        if !self.hotkey_translate_selection.trim().is_empty() {
            out.push_str(&format!(
                "hotkey_translate_selection = \"{}\"\n",
                escape_toml(&self.hotkey_translate_selection)
            ));
        }
        out.push_str(&format!(
            "delay_capture_seconds = {}\n",
            self.delay_capture_seconds
        ));
        out.push_str(&format!(
            "confirm_exit_shortcut = {}\n",
            self.confirm_exit_shortcut
        ));
        out.push_str(&format!("smart_pixel_snap = {}\n", self.smart_pixel_snap));
        if !self.selection_presets.is_empty() {
            out.push_str(&format!(
                "selection_presets = \"{}\"\n",
                escape_toml(&encode_selection_presets(&self.selection_presets))
            ));
        }
        if !self.recent_colors.is_empty() {
            out.push_str(&format!(
                "recent_colors = \"{}\"\n",
                escape_toml(&self.recent_colors.join("|"))
            ));
        }
        if let Some(r) = self.last_selection {
            out.push_str(&format!(
                "last_selection = \"{},{},{},{}\"\n",
                r.x, r.y, r.width, r.height
            ));
        }
        let a = &self.annotation;
        let palette_csv = a
            .palette
            .iter()
            .map(|&c| format_hex_rgb(c))
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&format!("anno_palette = \"{palette_csv}\"\n"));
        out.push_str(&format!("anno_color = \"{}\"\n", format_hex_rgb(a.color)));
        out.push_str(&format!("anno_thickness = {}\n", a.thickness));
        out.push_str(&format!(
            "anno_shape_kind = \"{}\"\n",
            shape_kind_key(a.shape_kind)
        ));
        out.push_str(&format!("anno_shape_filled = {}\n", a.shape_filled));
        out.push_str(&format!(
            "anno_shape_corner_radius = {}\n",
            a.shape_corner_radius
        ));
        out.push_str(&format!(
            "anno_highlight_opacity = {}\n",
            a.highlight_opacity
        ));
        out.push_str(&format!(
            "anno_line_style = \"{}\"\n",
            line_style_key(a.line_style)
        ));
        out.push_str(&format!(
            "anno_arrow_style = \"{}\"\n",
            arrow_style_key(a.arrow_style)
        ));
        out.push_str(&format!("anno_text_size = {}\n", a.text_size));
        out.push_str(&format!("anno_text_bold = {}\n", a.text_bold));
        out.push_str(&format!("anno_text_italic = {}\n", a.text_italic));
        out.push_str(&format!("anno_text_outline = {}\n", a.text_outline));
        out.push_str(&format!("anno_text_background = {}\n", a.text_background));
        out.push_str(&format!("anno_text_underline = {}\n", a.text_underline));
        out.push_str(&format!("anno_label_font_pt = {}\n", a.label_font_pt));
        out.push_str(&format!(
            "anno_label_box_color = \"{}\"\n",
            format_hex_rgb(a.label_box_color)
        ));
        out.push_str(&format!(
            "anno_step_format = \"{}\"\n",
            step_format_key(a.step_format)
        ));
        out.push_str(&format!("anno_step_size = {}\n", a.step_size));
        out.push_str(&format!(
            "anno_mosaic_mode = \"{}\"\n",
            stroke_mode_key(a.mosaic_mode)
        ));
        out.push_str(&format!(
            "anno_mosaic_effect = \"{}\"\n",
            mosaic_effect_key(a.mosaic_effect)
        ));
        out.push_str(&format!("anno_mosaic_strength = {}\n", a.mosaic_strength));
        out.push_str(&format!(
            "anno_mosaic_brush_size = {}\n",
            a.mosaic_brush_size
        ));
        out.push_str(&format!(
            "anno_eraser_mode = \"{}\"\n",
            stroke_mode_key(a.eraser_mode)
        ));
        out.push_str(&format!("anno_eraser_size = {}\n", a.eraser_size));
        out.push_str(&format!(
            "anno_watermark_text = \"{}\"\n",
            escape_toml(&a.watermark_text)
        ));
        out.push_str(&format!(
            "anno_watermark_color = \"{}\"\n",
            format_hex_rgb(a.watermark_color)
        ));
        out.push_str(&format!("anno_watermark_size = {}\n", a.watermark_size));
        out.push_str(&format!(
            "anno_watermark_opacity = {}\n",
            a.watermark_opacity
        ));
        out.push_str(&format!("anno_watermark_angle = {}\n", a.watermark_angle));
        out.push_str(&format!(
            "anno_watermark_spacing = {}\n",
            a.watermark_spacing
        ));
        out.push_str(&format!(
            "anno_arrow_group_tool = \"{}\"\n",
            escape_toml(&a.arrow_group_tool)
        ));
        out.push_str(&format!(
            "anno_text_group_watermark = {}\n",
            a.text_group_watermark
        ));
        out
    }

    pub fn from_toml_str(src: &str) -> Self {
        let mut cfg = Self::default();
        let mut has_interval = false;
        for raw in src.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                "auto_save" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.auto_save = b;
                    }
                }
                "auto_start" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.auto_start = b;
                    }
                }
                "notify_on_startup" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.notify_on_startup = b;
                    }
                }
                "show_shortcut_guide" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.show_shortcut_guide = b;
                    }
                }
                "default_window_snap" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.default_window_snap = b;
                    }
                }
                "selection_aspect" => {
                    let s = unescape_toml(val);
                    if let Some(aspect) = AspectRatio::ALL
                        .iter()
                        .copied()
                        .find(|aspect| aspect.key().eq_ignore_ascii_case(s.trim()))
                    {
                        cfg.selection_aspect = aspect.key().to_string();
                    }
                }
                "capture_cursor" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.capture_cursor = b;
                    }
                }
                "capture_double_click_action" => {
                    let s = unescape_toml(val);
                    if matches!(
                        s.as_str(),
                        "copy" | "save" | "pin" | "ocr" | "cancel" | "none"
                    ) {
                        cfg.capture_double_click_action = s;
                    }
                }
                "capture_middle_click_action" => {
                    let s = unescape_toml(val);
                    if matches!(
                        s.as_str(),
                        "none" | "pin" | "copy" | "save" | "ocr" | "cancel"
                    ) {
                        cfg.capture_middle_click_action = s;
                    }
                }
                "selection_style" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "none" | "rounded" | "card") {
                        cfg.selection_style = s;
                    }
                }
                "silent_execution_enabled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.silent_execution_enabled = b;
                    }
                }
                "silent_execution_action" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "copy" | "pin" | "save" | "ocr") {
                        cfg.silent_execution_action = s;
                    }
                }
                "silent_post_action" => {
                    let s = unescape_toml(val);
                    if matches!(
                        s.as_str(),
                        "none" | "save_after_copy" | "copy_after_pin" | "copy_file_after_save"
                    ) {
                        cfg.silent_post_action = s;
                    }
                }
                "history_limit" => {
                    if let Ok(n) = val.parse::<usize>() {
                        cfg.history_limit = clamp_history_limit(n);
                    }
                }
                "history_max_age_days" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.history_max_age_days = n.clamp(0, 365);
                    }
                }
                "history_max_disk_mb" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.history_max_disk_mb = n.clamp(0, 10_240);
                    }
                }
                "history_enabled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.history_enabled = b;
                    }
                }
                "history_mode" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "results" | "full") {
                        cfg.history_mode = s;
                    }
                }
                "record_format" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "mp4" | "gif") {
                        cfg.record_format = s;
                    }
                }
                "record_fps" => {
                    if let Ok(n) = val.parse::<u32>() {
                        if matches!(n, 15 | 24 | 30 | 60) {
                            cfg.record_fps = n;
                        }
                    }
                }
                "record_delay" => {
                    if let Ok(n) = val.parse::<u32>() {
                        if matches!(n, 0 | 1 | 2 | 3 | 5 | 10) {
                            cfg.record_delay = n;
                        }
                    }
                }
                "record_hide_self" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.record_hide_self = b;
                    }
                }
                "record_mouse_highlight" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.record_mouse_highlight = b;
                    }
                }
                "record_audio_source" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "none" | "system" | "mic" | "both") {
                        cfg.record_audio_source = s;
                    }
                }
                "record_speaker_id" => cfg.record_speaker_id = unescape_toml(val),
                "record_microphone_id" => cfg.record_microphone_id = unescape_toml(val),
                "record_audio_gain_system" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.record_audio_gain_system = n.clamp(-24, 24);
                    }
                }
                "record_audio_gain_mic" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.record_audio_gain_mic = n.clamp(-24, 24);
                    }
                }
                "record_save_dir" => cfg.record_save_dir = unescape_toml(val),
                "record_name_template" => cfg.record_name_template = unescape_toml(val),
                "record_mouse_trail" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.record_mouse_trail = b;
                    }
                }
                "record_click_effect" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.record_click_effect = b;
                    }
                }
                "record_codec" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "h264" | "h265") {
                        cfg.record_codec = s;
                    }
                }
                "record_hardware_encode" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.record_hardware_encode = b;
                    }
                }
                "record_quality" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "low" | "balanced" | "high") {
                        cfg.record_quality = s;
                    }
                }
                "record_max_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.record_max_size = n.min(7680);
                    }
                }
                "record_encoding_preset" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "speed" | "balanced" | "quality") {
                        cfg.record_encoding_preset = s;
                    }
                }
                "hotkey_translate_selection" => cfg.hotkey_translate_selection = unescape_toml(val),
                "delay_capture_seconds" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.delay_capture_seconds = n.clamp(1, 30);
                    }
                }
                "confirm_exit_shortcut" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.confirm_exit_shortcut = b;
                    }
                }
                "smart_pixel_snap" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.smart_pixel_snap = b;
                    }
                }
                "selection_presets" => {
                    cfg.selection_presets = decode_selection_presets(&unescape_toml(val));
                }
                "ai_profiles" => {
                    cfg.ai_profiles = decode_ai_profiles(&unescape_toml(val));
                }
                "ai_active_profile" => cfg.ai_active_profile = unescape_toml(val),
                "hotkey_record" => cfg.hotkey_record = unescape_toml(val),
                "save_dir" => cfg.save_dir = unescape_toml(val),
                "file_prefix" => {
                    let s = unescape_toml(val);
                    if !s.is_empty() {
                        cfg.file_prefix = s;
                    }
                }
                "save_name_format" => {
                    let s = unescape_toml(val);
                    if !s.trim().is_empty() {
                        cfg.save_name_format = s;
                    }
                }
                "save_image_format" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "png" | "jpeg" | "bmp") {
                        cfg.save_image_format = s;
                    }
                }
                "save_jpeg_quality" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.save_jpeg_quality = n.clamp(1, 100);
                    }
                }
                "png_compression" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "fast" | "balanced" | "best") {
                        cfg.png_compression = s;
                    }
                }
                "pin_card_style" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "elevated" | "minimal") {
                        cfg.pin_card_style = s;
                    }
                }
                "pin_persist" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.pin_persist = b;
                    }
                }
                "pin_persist_limit" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.pin_persist_limit = n.clamp(1, 50);
                    }
                }
                "pin_persist_closed" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.pin_persist_closed = b;
                    }
                }
                "pin_auto_fit" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.pin_auto_fit = b;
                    }
                }
                "pin_copy_close" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.pin_copy_close = b;
                    }
                }
                "pin_middle_click_action" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "none" | "close" | "reset") {
                        cfg.pin_middle_click_action = s;
                    }
                }
                "pin_hide_to_top" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.pin_hide_to_top = b;
                    }
                }
                "pin_double_click" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "close" | "reset" | "none") {
                        cfg.pin_double_click = s;
                    }
                }
                "pin_default_topmost" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.pin_default_topmost = b;
                    }
                }
                "ocr_engine" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "local" | "windows" | "pp_ocr" | "ai" | "auto") {
                        cfg.ocr_engine = s;
                    }
                }
                "ocr_fallback_windows" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.ocr_fallback_windows = b;
                    }
                }
                "ocr_after_action" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "none" | "copy" | "copy_close") {
                        cfg.ocr_after_action = s;
                    }
                }
                "ocr_formatting" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "keep" | "join_lines") {
                        cfg.ocr_formatting = s;
                    }
                }
                "ocr_punctuation" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "keep" | "halfwidth" | "fullwidth") {
                        cfg.ocr_punctuation = s;
                    }
                }
                "local_ocr_bridge" => cfg.local_ocr_bridge = unescape_toml(val),
                "local_ocr_exe" => cfg.local_ocr_exe = unescape_toml(val),
                "local_ocr_dir" => cfg.local_ocr_dir = unescape_toml(val),
                "pp_ocr_worker" => cfg.pp_ocr_worker = unescape_toml(val),
                "pp_ocr_models" => cfg.pp_ocr_models = unescape_toml(val),
                "ai_ocr_provider" => {
                    cfg.ai_ocr_provider = AiProviderPreset::from_key(&unescape_toml(val))
                        .id
                        .to_string();
                }
                "ai_ocr_protocol" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "openai" | "ollama" | "anthropic") {
                        cfg.ai_ocr_protocol = s;
                    }
                }
                "theme_button_color" => {
                    cfg.theme_button_color = normalize_theme_color(val, DEFAULT_THEME_BUTTON_COLOR)
                }
                "theme_button_hover_color" => {
                    cfg.theme_button_hover_color =
                        normalize_theme_color(val, DEFAULT_THEME_BUTTON_HOVER_COLOR)
                }
                "theme_border_color" => {
                    cfg.theme_border_color = normalize_theme_color(val, DEFAULT_THEME_BORDER_COLOR)
                }
                "theme_control_border_color" => {
                    cfg.theme_control_border_color =
                        normalize_theme_color(val, DEFAULT_THEME_CONTROL_BORDER_COLOR)
                }
                "ui_theme" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "system" | "light" | "dark") {
                        cfg.ui_theme = s;
                    }
                }
                "settings_sidebar_collapsed" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.settings_sidebar_collapsed = b;
                    }
                }
                "update_source" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "auto" | "cnb" | "github") {
                        // 更新源统一走 GitHub，旧配置中的其他取值同样回落至此。
                        cfg.update_source = if matches!(s.as_str(), "auto" | "cnb") {
                            "github".into()
                        } else {
                            s
                        };
                    }
                }
                "auto_check_update" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.auto_check_update = b;
                    }
                }
                "ignored_update_version" => cfg.ignored_update_version = unescape_toml(val),
                "update_check_interval" => {
                    let value = unescape_toml(val);
                    if matches!(value.as_str(), "daily" | "weekly" | "manual") {
                        cfg.update_check_interval = value;
                        has_interval = true;
                    }
                }
                "last_check_time" => cfg.last_check_time = val.parse().unwrap_or(0),
                "skipped_version" => cfg.skipped_version = unescape_toml(val),
                "update_etag" => cfg.update_etag = unescape_toml(val),
                "update_retry_at" => cfg.update_retry_at = val.parse().unwrap_or(0),
                "update_failures" => {
                    cfg.update_failures = clamp_update_failures(val.parse::<u8>().unwrap_or(0))
                }
                "ai_ocr_endpoint" => cfg.ai_ocr_endpoint = unescape_toml(val),
                "ai_ocr_model" => cfg.ai_ocr_model = unescape_toml(val),
                "ai_ocr_api_key" => cfg.ai_ocr_api_key = unescape_toml(val),
                "translate_engine" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "auto" | "ai" | "free") {
                        cfg.translate_engine = s;
                    }
                }
                "translate_protocol" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "openai" | "ollama" | "anthropic") {
                        cfg.translate_protocol = s;
                    }
                }
                "translate_endpoint" => cfg.translate_endpoint = unescape_toml(val),
                "translate_model" => cfg.translate_model = unescape_toml(val),
                "translate_api_key" => cfg.translate_api_key = unescape_toml(val),
                "translate_target_lang" => {
                    let s = unescape_toml(val);
                    // 白名单与设置页/翻译窗口共用同一份语言表，避免新增语言写盘后被丢弃。
                    if pureshot_ocr::TARGET_LANGUAGES
                        .iter()
                        .any(|(code, _)| *code == s)
                    {
                        cfg.translate_target_lang = s;
                    }
                }
                "translate_free_priority" => {
                    let s = unescape_toml(val);
                    if matches!(s.as_str(), "bing" | "google") {
                        cfg.translate_free_priority = s;
                    }
                }
                "hotkey_capture" => cfg.hotkey_capture = unescape_toml(val),
                "hotkey_capture_extra" => {
                    let s = unescape_toml(val);
                    cfg.hotkey_capture_extra = s
                        .split('|')
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                        .take(MAX_EXTRA_CAPTURE_HOTKEYS)
                        .map(ToString::to_string)
                        .collect();
                }
                "hotkey_quick_copy" => cfg.hotkey_quick_copy = unescape_toml(val),
                "hotkey_delayed_capture" => cfg.hotkey_delayed_capture = unescape_toml(val),
                "hotkey_pin" => cfg.hotkey_pin = unescape_toml(val),
                "hotkey_toggle_pins" => cfg.hotkey_toggle_pins = unescape_toml(val),
                "hotkey_translate" => cfg.hotkey_translate = unescape_toml(val),
                "hotkey_capture_window" => cfg.hotkey_capture_window = unescape_toml(val),
                "hotkey_capture_monitor" => cfg.hotkey_capture_monitor = unescape_toml(val),
                "hotkey_capture_fullscreen" => cfg.hotkey_capture_fullscreen = unescape_toml(val),
                "hotkey_capture_last" => cfg.hotkey_capture_last = unescape_toml(val),
                "hotkey_ocr" => cfg.hotkey_ocr = unescape_toml(val),
                "recent_colors" => {
                    let s = unescape_toml(val);
                    cfg.recent_colors = s
                        .split('|')
                        .map(str::trim)
                        .filter(|c| !c.is_empty())
                        .take(10)
                        .map(ToString::to_string)
                        .collect();
                }
                "last_selection" => {
                    let s = unescape_toml(val);
                    let parts: Vec<&str> = s.split(',').collect();
                    if parts.len() == 4 {
                        if let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
                            parts[0].parse::<i32>(),
                            parts[1].parse::<i32>(),
                            parts[2].parse::<u32>(),
                            parts[3].parse::<u32>(),
                        ) {
                            if w > 0 && h > 0 {
                                cfg.last_selection = Some(PhysicalRect::new(x, y, w, h));
                            }
                        }
                    }
                }
                "anno_palette" => {
                    let s = unescape_toml(val);
                    let parsed: Vec<Rgba> =
                        s.split(',').filter_map(parse_theme_color).take(6).collect();
                    if parsed.len() == 6 {
                        cfg.annotation.palette.copy_from_slice(&parsed);
                    }
                }
                "anno_color" => {
                    if let Some(c) = parse_theme_color(&unescape_toml(val)) {
                        cfg.annotation.color = c;
                    }
                }
                "anno_thickness" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.thickness = n;
                    }
                }
                "anno_shape_kind" => {
                    cfg.annotation.shape_kind = parse_shape_kind(&unescape_toml(val));
                }
                "anno_shape_filled" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.shape_filled = b;
                    }
                }
                "anno_shape_corner_radius" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.shape_corner_radius = n;
                    }
                }
                "anno_highlight_opacity" => {
                    if let Ok(n) = val.parse::<u8>() {
                        cfg.annotation.highlight_opacity = n;
                    }
                }
                "anno_line_style" => {
                    cfg.annotation.line_style = parse_line_style(&unescape_toml(val));
                }
                "anno_arrow_style" => {
                    cfg.annotation.arrow_style = parse_arrow_style(&unescape_toml(val));
                }
                "anno_text_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.text_size = n;
                    }
                }
                "anno_text_bold" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.text_bold = b;
                    }
                }
                "anno_text_italic" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.text_italic = b;
                    }
                }
                "anno_text_outline" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.text_outline = b;
                    }
                }
                "anno_text_background" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.text_background = b;
                    }
                }
                "anno_text_underline" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.text_underline = b;
                    }
                }
                "anno_label_font_pt" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.label_font_pt = n;
                    }
                }
                "anno_label_box_color" => {
                    if let Some(c) = parse_theme_color(&unescape_toml(val)) {
                        // 旧版本的默认底色 #343044 视同未自定义，迁移到当前纯黑默认。
                        cfg.annotation.label_box_color = if c == Rgba::new(0x34, 0x30, 0x44, 0xFF) {
                            LABEL_BOX_COLOR
                        } else {
                            c
                        };
                    }
                }
                "anno_step_format" => {
                    cfg.annotation.step_format = parse_step_format(&unescape_toml(val));
                }
                "anno_step_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.step_size = n;
                    }
                }
                "anno_mosaic_mode" => {
                    cfg.annotation.mosaic_mode = parse_stroke_mode(&unescape_toml(val));
                }
                "anno_mosaic_effect" => {
                    cfg.annotation.mosaic_effect = parse_mosaic_effect(&unescape_toml(val));
                }
                "anno_mosaic_strength" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.mosaic_strength = n;
                    }
                }
                "anno_mosaic_brush_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.mosaic_brush_size = n;
                    }
                }
                "anno_eraser_mode" => {
                    cfg.annotation.eraser_mode = parse_stroke_mode(&unescape_toml(val));
                }
                "anno_eraser_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.eraser_size = n;
                    }
                }
                "anno_watermark_text" => {
                    let s = unescape_toml(val);
                    if !s.trim().is_empty() {
                        cfg.annotation.watermark_text = s;
                    }
                }
                "anno_watermark_color" => {
                    if let Some(c) = parse_theme_color(&unescape_toml(val)) {
                        cfg.annotation.watermark_color = c;
                    }
                }
                "anno_watermark_size" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.watermark_size = n;
                    }
                }
                "anno_watermark_opacity" => {
                    if let Ok(n) = val.parse::<u8>() {
                        cfg.annotation.watermark_opacity = n;
                    }
                }
                "anno_watermark_angle" => {
                    if let Ok(n) = val.parse::<i32>() {
                        if matches!(n, -45 | -30 | 0 | 30) {
                            cfg.annotation.watermark_angle = n;
                        }
                    }
                }
                "anno_watermark_spacing" => {
                    if let Ok(n) = val.parse::<u32>() {
                        cfg.annotation.watermark_spacing = n;
                    }
                }
                "anno_arrow_group_tool" => {
                    let lang = unescape_toml(val);
                    cfg.annotation.arrow_group_tool = match lang.as_str() {
                        "line" => "line".into(),
                        "polyline" => "polyline".into(),
                        _ => "arrow".into(),
                    };
                }
                // 旧配置兼容：布尔值表示上次是否选中折线。
                "anno_arrow_group_polyline" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.arrow_group_tool =
                            if b { "polyline".into() } else { "arrow".into() };
                    }
                }
                "anno_text_group_watermark" => {
                    if let Ok(b) = val.parse::<bool>() {
                        cfg.annotation.text_group_watermark = b;
                    }
                }
                _ => {}
            }
        }
        // 数值字段统一收敛到设置面板允许的区间，替代逐键 clamp。
        cfg.annotation.clamp_numeric_fields();
        if !has_interval && !cfg.auto_check_update {
            cfg.update_check_interval = "manual".into();
        }
        if cfg.skipped_version.is_empty() {
            cfg.skipped_version.clone_from(&cfg.ignored_update_version);
        }
        cfg.ignored_update_version.clone_from(&cfg.skipped_version);
        cfg.auto_check_update = cfg.update_check_interval != "manual";
        cfg.hotkey_capture_extra =
            normalize_extra_capture_hotkeys(&cfg.hotkey_capture, cfg.hotkey_capture_extra);
        cfg
    }
}

/// 切换配置与数据目录的结果。
#[derive(Debug, Clone)]
pub enum DataDirSwitchOutcome {
    Unchanged,
    Migrated(AppConfig),
    SwitchedExisting(AppConfig),
}

/// 规范化附加全局截图快捷键列表：解析格式化、去重（含与主快捷键冲突）并限制上限。
pub fn normalize_extra_capture_hotkeys(primary: &str, extras: Vec<String>) -> Vec<String> {
    let primary_effective = if primary.trim().is_empty() {
        DEFAULT_CAPTURE_HOTKEY
    } else {
        primary.trim()
    };
    let primary_label = parse_hotkey(primary_effective)
        .map(|p| p.label)
        .unwrap_or_else(|| primary_effective.to_string());

    let mut out = Vec::with_capacity(MAX_EXTRA_CAPTURE_HOTKEYS);
    for raw in extras {
        let Some(parsed) = parse_hotkey(&raw) else {
            continue;
        };
        if parsed.label.eq_ignore_ascii_case(&primary_label)
            || out
                .iter()
                .any(|e: &String| e.eq_ignore_ascii_case(&parsed.label))
        {
            continue;
        }
        out.push(parsed.label);
        if out.len() >= MAX_EXTRA_CAPTURE_HOTKEYS {
            break;
        }
    }
    out
}

fn normalize_dir_key(path: &Path) -> String {
    let s = path.to_string_lossy().trim().replace('/', "\\");
    s.trim_end_matches('\\').to_ascii_lowercase()
}

fn resolve_initial_data_dir() -> PathBuf {
    if let Some(custom) = read_custom_data_dir_from_registry() {
        if !custom.as_os_str().is_empty() {
            return custom;
        }
    }
    AppConfig::default_app_data_dir()
}

fn read_custom_data_dir_from_registry() -> Option<PathBuf> {
    unsafe {
        let mut bytes: u32 = 0;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            DATA_DIR_REG_SUBKEY,
            DATA_DIR_REG_VALUE,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        );
        if status != ERROR_SUCCESS || bytes < 2 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2) + 1];
        let mut actual_bytes = (buf.len() * 2) as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            DATA_DIR_REG_SUBKEY,
            DATA_DIR_REG_VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut actual_bytes),
        );
        if status != ERROR_SUCCESS {
            return None;
        }
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let val = String::from_utf16_lossy(&buf[..nul]).trim().to_string();
        (!val.is_empty()).then(|| PathBuf::from(val))
    }
}

fn write_custom_data_dir_to_registry(path: Option<&Path>) -> std::io::Result<()> {
    unsafe {
        match path {
            Some(dir) => {
                let mut hkey = HKEY::default();
                let status = RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    DATA_DIR_REG_SUBKEY,
                    0,
                    None,
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut hkey,
                    None,
                );
                if status != ERROR_SUCCESS {
                    return Err(std::io::Error::other(format!(
                        "RegCreateKeyExW failed: {:?}",
                        status
                    )));
                }
                let wide: Vec<u16> = dir
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
                let set_status = RegSetValueExW(hkey, DATA_DIR_REG_VALUE, 0, REG_SZ, Some(bytes));
                let _ = RegCloseKey(hkey);
                if set_status != ERROR_SUCCESS {
                    return Err(std::io::Error::other(format!(
                        "RegSetValueExW failed: {:?}",
                        set_status
                    )));
                }
            }
            None => {
                let mut hkey = HKEY::default();
                let open_status = RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    DATA_DIR_REG_SUBKEY,
                    0,
                    KEY_SET_VALUE,
                    &mut hkey,
                );
                if open_status == ERROR_FILE_NOT_FOUND || open_status == ERROR_PATH_NOT_FOUND {
                    return Ok(());
                }
                if open_status != ERROR_SUCCESS {
                    return Err(std::io::Error::other(format!(
                        "RegOpenKeyExW failed: {:?}",
                        open_status
                    )));
                }
                let del_status = RegDeleteValueW(hkey, DATA_DIR_REG_VALUE);
                let _ = RegCloseKey(hkey);
                if del_status != ERROR_SUCCESS
                    && del_status != ERROR_FILE_NOT_FOUND
                    && del_status != ERROR_PATH_NOT_FOUND
                {
                    return Err(std::io::Error::other(format!(
                        "RegDeleteValueW failed: {:?}",
                        del_status
                    )));
                }
            }
        }
    }
    Ok(())
}

/// 将 `old_dir` 下的 `config.toml`、`history/` 与 `error.log` 迁移到 `new_dir`。
///
/// 返回 `Ok(true)` 表示目标目录已存在 `config.toml`（直接切换而不覆盖原有备份）；
/// 返回 `Ok(false)` 表示已完成迁移并清理旧目录文件。
fn migrate_data_dir_files(old_dir: &Path, new_dir: &Path) -> std::io::Result<bool> {
    fs::create_dir_all(new_dir)?;
    // 校验目标目录可写权限后再执行迁移，避免切换后无法保存配置与历史截图
    let probe = new_dir.join(".pureshot_write_probe");
    fs::write(&probe, b"ok")?;
    let _ = fs::remove_file(&probe);

    if new_dir.join("config.toml").is_file() {
        return Ok(true);
    }

    let old_cfg = old_dir.join("config.toml");
    if old_cfg.is_file() {
        fs::copy(&old_cfg, new_dir.join("config.toml"))?;
    }

    let old_log = old_dir.join("error.log");
    if old_log.is_file() {
        let _ = fs::copy(&old_log, new_dir.join("error.log"));
    }

    let old_hist = old_dir.join("history");
    let new_hist = new_dir.join("history");
    if old_hist.is_dir() {
        fs::create_dir_all(&new_hist)?;
        for entry in fs::read_dir(&old_hist)? {
            let entry = entry?;
            let src = entry.path();
            if src.is_file() {
                let file_name = entry.file_name();
                if file_name == "index.tsv" {
                    continue;
                }
                fs::copy(&src, new_hist.join(&file_name))?;
            }
        }
        let old_index = old_hist.join("index.tsv");
        if old_index.is_file() {
            if let Ok(content) = fs::read_to_string(&old_index) {
                let mut rewritten = String::new();
                for line in content.lines() {
                    let parts: Vec<&str> = line.split('\t').collect();
                    if parts.len() >= 6 {
                        let fname = Path::new(parts[5])
                            .file_name()
                            .map(|n| new_hist.join(n))
                            .unwrap_or_else(|| PathBuf::from(parts[5]));
                        rewritten.push_str(&format!(
                            "{}\t{}\t{}\t{}\t{}\t{}\n",
                            parts[0],
                            parts[1],
                            parts[2],
                            parts[3],
                            parts[4],
                            fname.display()
                        ));
                    }
                }
                fs::write(new_hist.join("index.tsv"), rewritten)?;
            }
        }
        let _ = fs::remove_dir_all(&old_hist);
    }

    let _ = fs::remove_file(&old_cfg);
    let _ = fs::remove_file(&old_log);
    let _ = fs::remove_dir(old_dir);

    Ok(false)
}

/// 同步 Windows 当前用户开机自启注册表项。
pub fn apply_auto_start(enabled: bool) -> std::io::Result<()> {
    if enabled {
        let exe = std::env::current_exe()?;
        let exe_str = format!("\"{}\"", exe.display());
        let status = Command::new("reg")
            .args([
                "add",
                RUN_REG_KEY,
                "/v",
                RUN_VALUE_NAME,
                "/t",
                "REG_SZ",
                "/d",
                &exe_str,
                "/f",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()?;
        if !status.success() {
            return Err(std::io::Error::other("reg add failed"));
        }
    } else {
        let _ = Command::new("reg")
            .args(["delete", RUN_REG_KEY, "/v", RUN_VALUE_NAME, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    Ok(())
}

/// 读取开机自启 Run 值；值不存在或读取失败时返回 `None`。
fn read_auto_start_exe() -> Option<String> {
    unsafe {
        let mut bytes: u32 = 0;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_REG_SUBKEY,
            RUN_VALUE_NAME_W,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        );
        if status != ERROR_SUCCESS || bytes < 2 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2) + 1];
        let mut actual_bytes = (buf.len() * 2) as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_REG_SUBKEY,
            RUN_VALUE_NAME_W,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut actual_bytes),
        );
        if status != ERROR_SUCCESS {
            return None;
        }
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let val = String::from_utf16_lossy(&buf[..nul]).trim().to_string();
        (!val.is_empty()).then_some(val)
    }
}

/// 判断 Run 值是否指向给定 exe（忽略外层引号、后续参数、路径分隔符与 ASCII 大小写）。
fn auto_start_value_matches(raw: &str, exe: &Path) -> bool {
    let raw = raw.trim();
    let command = raw.strip_prefix('"').map_or_else(
        || raw.split_whitespace().next().unwrap_or(raw),
        |rest| rest.split('"').next().unwrap_or(rest),
    );
    normalize_auto_start_path(command) == normalize_auto_start_path(&exe.to_string_lossy())
}

fn normalize_auto_start_path(path: &str) -> String {
    path.trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// 启动时校正开机自启注册表：配置开启但 Run 值不是当前 exe 时重写。
///
/// 便携版换文件名或换目录后旧值会指向不存在的 exe，Windows 开机时静默跳过；
/// 这里比对并自愈。失败只记录日志，不影响启动。
pub fn sync_auto_start_on_startup(enabled: bool) {
    if !enabled {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if read_auto_start_exe().is_some_and(|raw| auto_start_value_matches(&raw, &exe)) {
        return;
    }
    if let Err(err) = apply_auto_start(true) {
        tracing::warn!("failed to sync auto-start path: {err}");
    }
}

fn replace_filename_extension(filename: &str, extension: &str) -> String {
    let stem = filename.strip_suffix(".png").unwrap_or(filename);
    format!("{stem}.{extension}")
}

fn default_save_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let pics = PathBuf::from(&profile).join("Pictures").join("PureShot");
        return pics;
    }
    PathBuf::from("PureShotCaptures")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::{ArrowStyle, LineStyle, MosaicEffect, ShapeKind, StepFormat, StrokeMode};

    #[test]
    fn auto_start_value_matches_normalizes_common_spellings() {
        let exe = Path::new(r"D:\Software_on\PureShot-1.0.1-windows-x64.exe");
        assert!(auto_start_value_matches(
            r#""D:\Software_on\PureShot-1.0.1-windows-x64.exe""#,
            exe
        ));
        assert!(auto_start_value_matches(
            r"D:/Software_on/PureShot-1.0.1-windows-x64.exe",
            exe
        ));
        assert!(auto_start_value_matches(
            r#""d:\software_on\pureshot-1.0.1-windows-x64.exe""#,
            exe
        ));
        assert!(auto_start_value_matches(
            r#""D:\Software_on\PureShot-1.0.1-windows-x64.exe" --minimized"#,
            exe
        ));
    }

    #[test]
    fn auto_start_value_rejects_stale_or_empty_paths() {
        let exe = Path::new(r"D:\Software_on\PureShot-1.0.1-windows-x64.exe");
        assert!(!auto_start_value_matches(
            r#""D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe""#,
            exe
        ));
        assert!(!auto_start_value_matches(
            r#""D:\Software_on\PureShot-1.0.1-windows-x64.exe.bak""#,
            exe
        ));
        assert!(!auto_start_value_matches("", exe));
    }

    #[test]
    fn config_round_trip_preserves_fields() {
        let cfg = AppConfig {
            auto_save: true,
            save_dir: r"C:\Users\Demo\Pictures\PureShot".into(),
            file_prefix: "Shot".into(),
            save_name_format: "timestamp".into(),
            save_image_format: "jpeg".into(),
            save_jpeg_quality: 37,
            png_compression: "best".into(),
            pin_card_style: "minimal".into(),
            pin_double_click: "reset".into(),
            pin_default_topmost: false,
            pin_persist: true,
            pin_persist_limit: 33,
            pin_persist_closed: false,
            pin_auto_fit: false,
            pin_copy_close: true,
            pin_middle_click_action: "reset".into(),
            record_format: "gif".into(),
            record_fps: 15,
            record_delay: 5,
            record_hide_self: false,
            record_mouse_highlight: true,
            record_audio_source: "both".into(),
            record_speaker_id: "{0.0.0.00000000}.speaker".into(),
            record_microphone_id: "{0.0.1.00000000}.mic".into(),
            record_audio_gain_system: -6,
            record_audio_gain_mic: 12,
            record_save_dir: r"D:\Recordings".into(),
            record_name_template: "{prefix}_Rec_{datetime}".into(),
            record_mouse_trail: true,
            record_click_effect: false,
            hotkey_record: "Ctrl+Shift+R".into(),
            ocr_engine: "ai".into(),
            ocr_fallback_windows: false,
            local_ocr_bridge: r"C:\Tools\ocr_bridge.exe".into(),
            local_ocr_exe: r"C:\Tools\WeChatOCR.exe".into(),
            local_ocr_dir: r"C:\Tools\runtime".into(),
            pp_ocr_worker: r"C:\Tools\ppocr.exe".into(),
            pp_ocr_models: r"C:\Tools\models".into(),
            ai_ocr_provider: "qwen".into(),
            ai_ocr_protocol: "ollama".into(),
            ai_ocr_endpoint: "https://api.example.com/v1/chat/completions".into(),
            ai_ocr_model: "gpt-4o-mini".into(),
            ai_ocr_api_key: "sk-test-123".into(),
            ocr_after_action: "copy_close".into(),
            ocr_formatting: "join_lines".into(),
            ocr_punctuation: "halfwidth".into(),
            translate_engine: "ai".into(),
            translate_protocol: "anthropic".into(),
            translate_endpoint: "https://api.example.com/v1/messages".into(),
            translate_model: "claude-sonnet-5-5".into(),
            translate_api_key: "sk-translate-123".into(),
            translate_target_lang: "ja".into(),
            translate_free_priority: "google".into(),
            auto_start: true,
            notify_on_startup: false,
            update_source: "github".into(),
            auto_check_update: false,
            ignored_update_version: "v0.4.0".into(),
            update_check_interval: "manual".into(),
            last_check_time: 1_700_000_000,
            skipped_version: "v0.4.0".into(),
            update_etag: "W/\"release-test\"".into(),
            update_retry_at: 1_700_003_600,
            update_failures: 2,
            show_shortcut_guide: false,
            default_window_snap: true,
            selection_aspect: "16:9".into(),
            capture_cursor: true,
            capture_double_click_action: "pin".into(),
            capture_middle_click_action: "ocr".into(),
            selection_style: "card".into(),
            silent_execution_enabled: true,
            silent_execution_action: "pin".into(),
            silent_post_action: "copy_after_pin".into(),
            history_limit: 80,
            history_max_age_days: 30,
            history_max_disk_mb: 512,
            history_enabled: false,
            history_mode: "full".into(),
            hotkey_capture: "Ctrl+Alt+A".into(),
            hotkey_capture_extra: vec!["PrintScreen".into(), "Ctrl+Shift+S".into()],
            hotkey_quick_copy: "Ctrl+~".into(),
            hotkey_delayed_capture: "Ctrl+Shift+F8".into(),
            hotkey_pin: "Ctrl+Alt+P".into(),
            hotkey_toggle_pins: "Ctrl+Shift+H".into(),
            hotkey_translate: "Ctrl+Alt+Y".into(),
            hotkey_capture_window: "Ctrl+Alt+1".into(),
            hotkey_capture_monitor: "Ctrl+Alt+2".into(),
            hotkey_capture_fullscreen: "Ctrl+Alt+3".into(),
            hotkey_capture_last: "Ctrl+Alt+4".into(),
            hotkey_ocr: "Ctrl+Alt+O".into(),
            hotkey_translate_selection: "Ctrl+Alt+Q".into(),
            delay_capture_seconds: 15,
            confirm_exit_shortcut: false,
            smart_pixel_snap: true,
            selection_presets: vec![SelectionPreset {
                name: "左上区域".into(),
                rect: PhysicalRect::new(0, 0, 100, 80),
            }],
            pin_hide_to_top: false,
            ai_profiles: vec![AiModelProfile {
                name: "deepseek".into(),
                provider: "deepseek".into(),
                protocol: "openai".into(),
                endpoint: "https://api.deepseek.example/v1".into(),
                model: "deepseek-vl".into(),
                api_key: "sk-profile".into(),
            }],
            ai_active_profile: "deepseek".into(),
            record_codec: "h265".into(),
            record_hardware_encode: false,
            record_quality: "high".into(),
            record_max_size: 1920,
            record_encoding_preset: "speed".into(),
            recent_colors: vec!["#2589FF".into(), "rgb(255, 71, 87)".into()],
            theme_button_color: "#123456".into(),
            theme_button_hover_color: "#234567".into(),
            theme_border_color: "#345678".into(),
            theme_control_border_color: "#456789".into(),
            ui_theme: "dark".into(),
            settings_sidebar_collapsed: true,
            last_selection: Some(PhysicalRect::new(100, 200, 640, 480)),
            annotation: AnnotationPrefs {
                palette: [
                    Rgba::new(0xD8, 0x4A, 0x2F, 0xCC),
                    Rgba::new(0xE5, 0xC1, 0x58, 0xFF),
                    Rgba::new(0x68, 0xAD, 0x64, 0xFF),
                    Rgba::new(0x5D, 0x92, 0xE8, 0xFF),
                    Rgba::new(0x1F, 0x23, 0x29, 0xFF),
                    Rgba::new(0xFF, 0xFF, 0xFF, 0xFF),
                ],
                color: Rgba::new(0x5D, 0x92, 0xE8, 0xCC),
                thickness: 14,
                shape_kind: ShapeKind::Ellipse,
                shape_filled: true,
                shape_corner_radius: 18,
                highlight_opacity: 65,
                line_style: LineStyle::DashDot,
                arrow_style: ArrowStyle::FilledDouble,
                text_size: 32,
                text_bold: false,
                text_italic: true,
                text_outline: false,
                text_background: true,
                text_underline: true,
                label_font_pt: 20,
                label_box_color: Rgba::new(0x12, 0x34, 0x56, 0xFF),
                step_format: StepFormat::Roman,
                step_size: 48,
                mosaic_mode: StrokeMode::Brush,
                mosaic_effect: MosaicEffect::Blur,
                mosaic_strength: 24,
                mosaic_brush_size: 36,
                eraser_mode: StrokeMode::Rect,
                eraser_size: 28,
                watermark_text: "机密文档".into(),
                watermark_color: Rgba::new(0x1F, 0x23, 0x29, 0xFF),
                watermark_size: 30,
                watermark_opacity: 42,
                watermark_angle: -45,
                watermark_spacing: 120,
                arrow_group_tool: "polyline".into(),
                text_group_watermark: true,
            },
        };
        let toml = cfg.to_toml_string();
        let parsed = AppConfig::from_toml_str(&toml);
        assert_eq!(cfg, parsed);
        assert_eq!(parsed.record_delay, 5);
        assert!(!parsed.record_hide_self);
        assert!(parsed.record_mouse_highlight);

        let defaults = AppConfig::from_toml_str("");
        assert!(defaults.notify_on_startup);
        assert!(!AppConfig::from_toml_str("notify_on_startup = false\n").notify_on_startup);

        let redacted = AppConfig::from_toml_str(&cfg.to_toml_string_redacted());
        assert!(redacted.ai_ocr_api_key.is_empty());
        assert_eq!(redacted.ai_ocr_endpoint, cfg.ai_ocr_endpoint);
        assert!(redacted.translate_api_key.is_empty());
        assert_eq!(redacted.translate_endpoint, cfg.translate_endpoint);
    }

    #[test]
    fn update_settings_migrate_old_configs_and_keep_new_frequency() {
        let defaults = AppConfig::from_toml_str("");
        assert!(defaults.auto_check_update);
        assert_eq!(defaults.update_check_interval, "daily");
        let old = AppConfig::from_toml_str(
            "auto_check_update = false\nignored_update_version = \"v1.2.3\"\n",
        );
        assert_eq!(old.update_check_interval, "manual");
        assert_eq!(old.skipped_version, "v1.2.3");
        let weekly = AppConfig::from_toml_str(
            "auto_check_update = false\nupdate_check_interval = \"weekly\"\n",
        );
        assert!(weekly.auto_check_update);
        assert_eq!(weekly.update_check_interval, "weekly");
        assert_eq!(AppConfig::from_toml_str(&weekly.to_toml_string()), weekly);
    }

    #[test]
    fn successful_and_failed_checks_update_only_schedule_metadata() {
        use crate::updater::{ReleaseCheck, UpdateCheckResult};
        let mut cfg = AppConfig {
            update_etag: "old".into(),
            ..AppConfig::default()
        };
        let original_theme = cfg.theme_button_color.clone();
        let failed = ReleaseCheck {
            result: UpdateCheckResult::Failed("offline".into()),
            etag: None,
        };
        cfg.record_update_check(&failed, true);
        assert_eq!(cfg.last_check_time, 0);
        assert_eq!(cfg.update_failures, 1);
        assert!(cfg.update_retry_at > crate::update_schedule::unix_now());
        cfg.record_update_check(&failed, false);
        assert_eq!(cfg.update_failures, 1);
        cfg.record_update_check(
            &ReleaseCheck {
                result: UpdateCheckResult::NotModified,
                etag: Some("new".into()),
            },
            true,
        );
        assert!(cfg.last_check_time > 0);
        assert_eq!(cfg.update_retry_at, 0);
        assert_eq!(cfg.update_failures, 0);
        assert_eq!(cfg.update_etag, "new");
        assert_eq!(cfg.theme_button_color, original_theme);
    }

    #[test]
    fn theme_color_config_parses_and_falls_back() {
        let cfg = AppConfig::from_toml_str(
            "theme_button_color = \"#336699CC\"\n\
             theme_button_hover_color = \"bad\"\n\
             theme_border_color = \"#AABBCC\"\n\
             theme_control_border_color = \"#112233\"\n",
        );
        assert_eq!(cfg.theme_accent_rgba(), Rgba::new(0x33, 0x66, 0x99, 0xCC));
        assert_eq!(cfg.theme_accent_hover_rgba(), theme::ACCENT_HOVER);
        assert_eq!(
            cfg.theme_border_color_rgba(),
            Rgba::new(0xAA, 0xBB, 0xCC, 0xFF)
        );
        assert_eq!(
            cfg.theme_control_border_color_rgba(),
            Rgba::new(0x11, 0x22, 0x33, 0xFF)
        );
    }
    #[test]
    fn ui_theme_and_sidebar_collapsed_roundtrip_and_fall_back() {
        let defaults = AppConfig::default();
        assert_eq!(defaults.ui_theme, "system");
        assert!(!defaults.settings_sidebar_collapsed);

        let cfg =
            AppConfig::from_toml_str("ui_theme = \"dark\"\nsettings_sidebar_collapsed = true\n");
        assert_eq!(cfg.ui_theme, "dark");
        assert!(cfg.settings_sidebar_collapsed);
        assert_eq!(AppConfig::from_toml_str(&cfg.to_toml_string()), cfg);

        // 未知取值回落默认，不写入非法模式。
        let bad = AppConfig::from_toml_str("ui_theme = \"sepia\"\n");
        assert_eq!(bad.ui_theme, "system");
    }

    #[test]
    fn record_visibility_prefs_default_migrate_and_round_trip() {
        let defaults = AppConfig::default();
        assert!(defaults.record_hide_self);
        assert!(!defaults.record_mouse_highlight);

        // 旧配置没有这两个键时取默认值，不因缺省而关闭隐藏自身。
        let legacy = AppConfig::from_toml_str(
            "record_format = \"gif\"\nrecord_fps = 15\nrecord_delay = 5\n",
        );
        assert!(legacy.record_hide_self);
        assert!(!legacy.record_mouse_highlight);

        let parsed =
            AppConfig::from_toml_str("record_hide_self = false\nrecord_mouse_highlight = true\n");
        assert!(!parsed.record_hide_self);
        assert!(parsed.record_mouse_highlight);
        let round_trip = AppConfig::from_toml_str(&parsed.to_toml_string());
        assert_eq!(round_trip, parsed);
        assert_eq!(
            AppConfig::from_toml_str(&parsed.to_toml_string_redacted()),
            parsed
        );
    }

    #[test]
    fn record_audio_devices_and_effects_round_trip() {
        let defaults = AppConfig::default();
        assert_eq!(defaults.record_audio_source, "system");
        assert!(defaults.record_speaker_id.is_empty());
        assert!(defaults.record_microphone_id.is_empty());
        assert!(!defaults.record_mouse_trail);
        assert!(defaults.record_click_effect);
        assert!(defaults.hotkey_record.is_empty());

        // 旧配置没有这些键时保持默认，不因缺省关闭点击效果。
        let legacy = AppConfig::from_toml_str("record_fps = 30\n");
        assert_eq!(legacy.record_audio_source, "system");
        assert!(legacy.record_click_effect);

        let parsed = AppConfig::from_toml_str(
            "record_audio_source = \"both\"\n\
             record_speaker_id = \"{0.0.0.00000000}.speaker\"\n\
             record_microphone_id = \"{0.0.1.00000000}.mic\"\n\
             record_mouse_trail = true\n\
             record_click_effect = false\n\
             hotkey_record = \"Ctrl+Shift+R\"\n",
        );
        assert_eq!(parsed.record_audio_source, "both");
        assert_eq!(parsed.record_speaker_id, "{0.0.0.00000000}.speaker");
        assert_eq!(parsed.record_microphone_id, "{0.0.1.00000000}.mic");
        assert!(parsed.record_mouse_trail);
        assert!(!parsed.record_click_effect);
        assert_eq!(parsed.hotkey_record, "Ctrl+Shift+R");

        let round_trip = AppConfig::from_toml_str(&parsed.to_toml_string());
        assert_eq!(round_trip, parsed);

        // 非法来源值保持默认，避免把未知字符串写进运行时选择。
        let invalid = AppConfig::from_toml_str("record_audio_source = \"speaker\"\n");
        assert_eq!(invalid.record_audio_source, "system");
    }

    #[test]
    fn merge_record_prefs_from_takes_disk_values() {
        let mut mem = AppConfig {
            record_format: "mp4".into(),
            record_fps: 60,
            record_delay: 0,
            record_hide_self: true,
            record_mouse_highlight: false,
            history_limit: 20,
            ..Default::default()
        };
        let disk = AppConfig {
            record_format: "gif".into(),
            record_fps: 30,
            record_delay: 5,
            record_hide_self: false,
            record_mouse_highlight: true,
            history_limit: 80,
            selection_presets: vec![SelectionPreset {
                name: "左上".into(),
                rect: PhysicalRect::new(10, 20, 300, 200),
            }],
            ..Default::default()
        };
        mem.merge_record_prefs_from(&disk);
        assert_eq!(mem.record_format, "gif");
        assert_eq!(mem.record_fps, 30);
        assert_eq!(mem.record_delay, 5);
        assert!(!mem.record_hide_self);
        assert!(mem.record_mouse_highlight);
        assert_eq!(mem.history_limit, 20, "非录屏字段不应被磁盘快照覆盖");
        assert_eq!(mem.selection_presets, disk.selection_presets);
    }

    #[test]
    fn push_recent_color_deduplicates_and_caps_at_ten() {
        let mut cfg = AppConfig::default();
        for i in 0..12 {
            cfg.push_recent_color(&format!("#0000{i:02X}"));
        }
        assert_eq!(cfg.recent_colors.len(), 10);
        assert_eq!(cfg.recent_colors[0], "#00000B");
        cfg.push_recent_color("#000005");
        assert_eq!(cfg.recent_colors.len(), 10);
        assert_eq!(cfg.recent_colors[0], "#000005");
    }

    #[test]
    fn extra_capture_hotkeys_deduplicate_and_exclude_primary() {
        let out = normalize_extra_capture_hotkeys(
            "",
            vec![
                "f1".into(),
                "printscreen".into(),
                "Ctrl+Alt+A".into(),
                "alt+ctrl+a".into(),
                "A".into(),
                "F4".into(),
                "F5".into(),
                "F6".into(),
                "F7".into(),
            ],
        );
        assert_eq!(out, vec!["PrintScreen", "Ctrl+Alt+A", "F4", "F5", "F6"]);
    }

    #[test]
    fn migrate_data_dir_moves_config_and_rewrites_history_index() {
        let base = std::env::temp_dir().join(format!(
            "pureshot_migrate_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let old_dir = base.join("old");
        let new_dir = base.join("new");
        fs::create_dir_all(old_dir.join("history")).unwrap();
        fs::write(old_dir.join("config.toml"), "auto_save = true\n").unwrap();
        fs::write(old_dir.join("error.log"), "warn\n").unwrap();
        let shot_src = old_dir.join("history").join("shot_1.png");
        fs::write(&shot_src, b"pngdata").unwrap();
        fs::write(
            old_dir.join("history").join("index.tsv"),
            format!("1\t100\t10\t10\t复制\t{}\n", shot_src.display()),
        )
        .unwrap();

        let used_existing = migrate_data_dir_files(&old_dir, &new_dir).unwrap();
        assert!(!used_existing);
        assert!(new_dir.join("config.toml").is_file());
        assert!(new_dir.join("error.log").is_file());
        assert!(new_dir.join("history").join("shot_1.png").is_file());
        let idx = fs::read_to_string(new_dir.join("history").join("index.tsv")).unwrap();
        assert!(idx.contains(
            &new_dir
                .join("history")
                .join("shot_1.png")
                .to_string_lossy()
                .to_string()
        ));
        assert!(!old_dir.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn annotation_label_font_defaults_to_12pt_and_roundtrips() {
        let old = AppConfig::from_toml_str("anno_text_bold = false\n");
        assert_eq!(old.annotation.label_font_pt, 12);
        assert_eq!(
            old.annotation.label_box_color,
            crate::canvas::LABEL_BOX_COLOR
        );

        let mut cfg = AppConfig::default();
        cfg.annotation.label_font_pt = 20;
        cfg.annotation.label_box_color = Rgba::new(0xFF, 0xEE, 0xDD, 0xFF);
        let toml = cfg.to_toml_string();
        assert!(toml.contains("anno_label_font_pt = 20"));
        assert!(toml.contains("anno_label_box_color = \"#FFEEDD\""));
        let parsed = AppConfig::from_toml_str(&toml);
        assert_eq!(parsed.annotation.label_font_pt, 20);
        assert_eq!(
            parsed.annotation.label_box_color,
            Rgba::new(0xFF, 0xEE, 0xDD, 0xFF)
        );
        assert_eq!(parsed, cfg);

        let clamped = AppConfig::from_toml_str("anno_label_font_pt = 200\n");
        assert_eq!(clamped.annotation.label_font_pt, 48);
        let bad_color = AppConfig::from_toml_str("anno_label_box_color = \"oops\"\n");
        assert_eq!(
            bad_color.annotation.label_box_color,
            crate::canvas::LABEL_BOX_COLOR
        );
        // 旧版默认 #343044 视同未自定义，加载时迁移到纯黑默认。
        let legacy = AppConfig::from_toml_str("anno_label_box_color = \"#343044\"\n");
        assert_eq!(
            legacy.annotation.label_box_color,
            crate::canvas::LABEL_BOX_COLOR
        );
    }

    #[test]
    fn arrow_group_tool_roundtrips_and_legacy_bool_maps() {
        // 旧配置：布尔值表示上次是否选中折线。
        assert_eq!(
            AppConfig::from_toml_str("anno_arrow_group_polyline = true\n")
                .annotation
                .arrow_group_tool,
            "polyline"
        );
        assert_eq!(
            AppConfig::from_toml_str("anno_arrow_group_polyline = false\n")
                .annotation
                .arrow_group_tool,
            "arrow"
        );
        // 新配置：三态工具字符串，非法值回退箭头。
        assert_eq!(
            AppConfig::from_toml_str("anno_arrow_group_tool = \"line\"\n")
                .annotation
                .arrow_group_tool,
            "line"
        );
        assert_eq!(
            AppConfig::from_toml_str("anno_arrow_group_tool = \"unknown\"\n")
                .annotation
                .arrow_group_tool,
            "arrow"
        );
        let mut cfg = AppConfig::default();
        cfg.annotation.arrow_group_tool = "line".into();
        let parsed = AppConfig::from_toml_str(&cfg.to_toml_string());
        assert_eq!(parsed.annotation.arrow_group_tool, "line");
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn annotation_text_background_and_underline_default_false_and_roundtrip() {
        // 缺省或旧配置里没有这两个键时保持 false，旧行为不变。
        let defaults = AppConfig::from_toml_str("");
        assert!(!defaults.annotation.text_background);
        assert!(!defaults.annotation.text_underline);
        let legacy = AppConfig::from_toml_str("anno_text_outline = true\n");
        assert!(!legacy.annotation.text_background);
        assert!(!legacy.annotation.text_underline);

        // true 时能完整写入并读回。
        let mut cfg = AppConfig::default();
        cfg.annotation.text_background = true;
        cfg.annotation.text_underline = true;
        let toml = cfg.to_toml_string();
        assert!(toml.contains("anno_text_background = true\n"));
        assert!(toml.contains("anno_text_underline = true\n"));
        let parsed = AppConfig::from_toml_str(&toml);
        assert!(parsed.annotation.text_background);
        assert!(parsed.annotation.text_underline);
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn annotation_highlight_opacity_defaults_to_50_and_roundtrips() {
        // 缺省或旧配置没有该键时保持默认 50%，与聚光灯默认 alpha 0x80 一致。
        let defaults = AppConfig::from_toml_str("");
        assert_eq!(defaults.annotation.highlight_opacity, 50);
        let legacy = AppConfig::from_toml_str("anno_shape_kind = \"rect\"\n");
        assert_eq!(legacy.annotation.highlight_opacity, 50);

        let mut cfg = AppConfig::default();
        cfg.annotation.highlight_opacity = 80;
        let toml = cfg.to_toml_string();
        assert!(toml.contains("anno_highlight_opacity = 80\n"));
        let parsed = AppConfig::from_toml_str(&toml);
        assert_eq!(parsed.annotation.highlight_opacity, 80);
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn p0_config_fields_defaults() {
        let defaults = AppConfig::default();
        assert!(defaults.hotkey_capture_window.is_empty());
        assert!(defaults.hotkey_capture_monitor.is_empty());
        assert!(defaults.hotkey_capture_fullscreen.is_empty());
        assert!(defaults.hotkey_capture_last.is_empty());
        assert!(defaults.hotkey_ocr.is_empty());
        assert_eq!(defaults.ocr_after_action, "none");
        assert_eq!(defaults.selection_aspect, "free");
        assert_eq!(defaults.save_name_format, "{prefix}_{datetime}");
        assert_eq!(defaults.history_max_age_days, 0);
        assert_eq!(defaults.history_max_disk_mb, 0);
        assert!(defaults.history_enabled);
        assert_eq!(defaults.history_mode, "results");

        // 默认配置写出包含全部新键，供设置页与手工排障读取。
        let toml = defaults.to_toml_string();
        for key in [
            "hotkey_capture_window =",
            "hotkey_capture_monitor =",
            "hotkey_capture_fullscreen =",
            "hotkey_capture_last =",
            "hotkey_ocr =",
            "ocr_after_action =",
            "selection_aspect =",
            "save_name_format =",
            "history_max_age_days =",
            "history_max_disk_mb =",
            "history_enabled =",
            "history_mode =",
        ] {
            assert!(toml.contains(key), "配置输出缺少键 {key}");
        }
    }

    #[test]
    fn save_name_format_template_roundtrips_and_falls_back() {
        let template = "{prefix}_{app}_{window}_订单_\\\"{datetime}\\\"";
        let cfg = AppConfig {
            save_name_format: template.into(),
            ..AppConfig::default()
        };
        let toml = cfg.to_toml_string();
        let parsed = AppConfig::from_toml_str(&toml);
        assert_eq!(parsed.save_name_format, template);
        assert_eq!(parsed, cfg);

        // 空值与纯空白回退默认模板；旧值 datetime / timestamp 原样保留。
        assert_eq!(
            AppConfig::from_toml_str("save_name_format = \"\"\n").save_name_format,
            "{prefix}_{datetime}"
        );
        assert_eq!(
            AppConfig::from_toml_str("save_name_format = \"   \"\n").save_name_format,
            "{prefix}_{datetime}"
        );
        assert_eq!(
            AppConfig::from_toml_str("save_name_format = \"datetime\"\n").save_name_format,
            "datetime"
        );
        assert_eq!(
            AppConfig::from_toml_str("save_name_format = \"timestamp\"\n").save_name_format,
            "timestamp"
        );
    }

    #[test]
    fn p0_config_invalid_values_fall_back_and_clamp() {
        let cfg = AppConfig::from_toml_str(
            "selection_aspect = \"21:9\"\n\
             ocr_after_action = \"paste\"\n\
             history_max_age_days = 999\n\
             history_max_disk_mb = 99999\n\
             history_mode = \"everything\"\n",
        );
        assert_eq!(cfg.selection_aspect, "free");
        assert_eq!(cfg.ocr_after_action, "none");
        assert_eq!(cfg.history_max_age_days, 365);
        assert_eq!(cfg.history_max_disk_mb, 10_240);
        assert_eq!(cfg.history_mode, "results");

        // 负数不能解析为 u32，非数字文本同样回退默认 0。
        let bad_numbers =
            AppConfig::from_toml_str("history_max_age_days = -1\nhistory_max_disk_mb = \"huge\"\n");
        assert_eq!(bad_numbers.history_max_age_days, 0);
        assert_eq!(bad_numbers.history_max_disk_mb, 0);

        let valid = AppConfig::from_toml_str(
            "selection_aspect = \"16:9\"\n\
             ocr_after_action = \"copy\"\n\
             history_mode = \"full\"\n\
             history_enabled = false\n",
        );
        assert_eq!(valid.selection_aspect, "16:9");
        assert_eq!(valid.ocr_after_action, "copy");
        assert_eq!(valid.history_mode, "full");
        assert!(!valid.history_enabled);
    }

    #[test]
    fn format_auto_save_filename_with_expands_template_variables() {
        let mut cfg = AppConfig {
            file_prefix: "Shot".into(),
            save_name_format: "{prefix}_{app}_{window}_{monitor}".into(),
            ..AppConfig::default()
        };
        assert_eq!(
            cfg.format_auto_save_filename_with("Chrome", "订单详情", "DP-1"),
            "Shot_Chrome_订单详情_DP-1.png"
        );

        cfg.save_name_format = "{prefix}_{datetime}".into();
        let datetime_name = cfg.format_auto_save_filename_with("", "", "");
        assert!(datetime_name.starts_with("Shot_"));
        assert!(datetime_name.ends_with(".png"));
        // `YYYY-MM-DD_HH-MM-SS` 共 19 字符。
        assert_eq!(datetime_name.len(), "Shot_".len() + 19 + ".png".len());

        // 旧模板值 datetime / timestamp 由展开逻辑兼容。
        cfg.save_name_format = "datetime".into();
        let legacy_datetime = cfg.format_auto_save_filename_with("Chrome", "x", "y");
        assert!(legacy_datetime.starts_with("Shot_"));
        assert!(legacy_datetime.ends_with(".png"));
        assert!(!legacy_datetime.contains('{'));

        cfg.save_name_format = "timestamp".into();
        let ts = cfg
            .format_auto_save_filename()
            .strip_prefix("Shot_")
            .and_then(|name| name.strip_suffix(".png"))
            .and_then(|ts| ts.parse::<u64>().ok())
            .expect("旧 timestamp 模板应输出 Unix 秒");
        assert!(ts > 1_600_000_000);

        // 空前缀回退 PureShot；默认调用等价于空上下文。
        let empty_prefix = AppConfig {
            file_prefix: "  ".into(),
            save_name_format: "{prefix}_{app}".into(),
            ..AppConfig::default()
        };
        assert_eq!(
            empty_prefix.format_auto_save_filename_with("Chrome", "", ""),
            "PureShot_Chrome.png"
        );
        let default_name = AppConfig::default().format_auto_save_filename();
        assert!(default_name.starts_with("PureShot_"));
        assert!(default_name.ends_with(".png"));
        assert!(!default_name.contains('{'));

        // 非 PNG 格式替换扩展名；录屏模板为空时沿用截图模板，自定义模板时覆盖。
        let jpeg = AppConfig {
            file_prefix: "Shot".into(),
            save_image_format: "jpeg".into(),
            save_name_format: "{prefix}_{app}".into(),
            ..AppConfig::default()
        };
        assert_eq!(
            jpeg.format_auto_save_filename_with("Chrome", "", ""),
            "Shot_Chrome.jpg"
        );
        assert_eq!(jpeg.image_file_extension(), "jpg");
        let bmp = AppConfig {
            save_image_format: "bmp".into(),
            ..AppConfig::default()
        };
        assert_eq!(bmp.image_file_extension(), "bmp");
        assert_eq!(jpeg.format_record_save_name("mp4"), "Shot_.mp4");
        let custom = AppConfig {
            file_prefix: "Shot".into(),
            record_name_template: "{prefix}_录像".into(),
            ..AppConfig::default()
        };
        assert_eq!(custom.format_record_save_name("gif"), "Shot_录像.gif");
    }

    #[test]
    fn p1_config_fields_defaults_roundtrip_and_clamp() {
        let defaults = AppConfig::default();
        assert_eq!(defaults.save_image_format, "png");
        assert_eq!(defaults.save_jpeg_quality, 90);
        assert_eq!(defaults.png_compression, "balanced");
        assert!(!defaults.pin_persist);
        assert_eq!(defaults.pin_persist_limit, 20);
        assert!(defaults.pin_persist_closed);
        assert!(defaults.pin_auto_fit);
        assert!(!defaults.pin_copy_close);
        assert_eq!(defaults.pin_middle_click_action, "none");
        assert_eq!(defaults.ocr_formatting, "keep");
        assert_eq!(defaults.ocr_punctuation, "keep");
        assert!(!defaults.capture_cursor);
        assert_eq!(defaults.capture_double_click_action, "copy");
        assert_eq!(defaults.capture_middle_click_action, "none");
        assert_eq!(defaults.selection_style, "none");
        assert!(!defaults.silent_execution_enabled);
        assert_eq!(defaults.silent_execution_action, "copy");
        assert_eq!(defaults.silent_post_action, "none");
        assert_eq!(defaults.record_audio_gain_system, 0);
        assert_eq!(defaults.record_audio_gain_mic, 0);
        assert!(defaults.record_save_dir.is_empty());
        assert!(defaults.record_name_template.is_empty());

        let toml = defaults.to_toml_string();
        for key in [
            "save_image_format =",
            "save_jpeg_quality =",
            "png_compression =",
            "pin_persist =",
            "pin_persist_limit =",
            "pin_persist_closed =",
            "pin_auto_fit =",
            "pin_copy_close =",
            "pin_middle_click_action =",
            "ocr_formatting =",
            "ocr_punctuation =",
            "capture_cursor =",
            "capture_double_click_action =",
            "capture_middle_click_action =",
            "selection_style =",
            "silent_execution_enabled =",
            "silent_execution_action =",
            "silent_post_action =",
            "record_audio_gain_system =",
            "record_audio_gain_mic =",
            "record_save_dir =",
            "record_name_template =",
        ] {
            assert!(toml.contains(key), "配置输出缺少键 {key}");
        }
        assert_eq!(AppConfig::from_toml_str(&toml), defaults);

        // 非法枚举回退默认，数值越界 clamp。
        let invalid = AppConfig::from_toml_str(
            "save_image_format = \"webp\"\n\
             save_jpeg_quality = 500\n\
             png_compression = \"ultra\"\n\
             pin_persist_limit = 999\n\
             pin_middle_click_action = \"ocr\"\n\
             ocr_formatting = \"smart\"\n\
             ocr_punctuation = \"ascii\"\n\
             capture_double_click_action = \"translate\"\n\
             capture_middle_click_action = \"translate\"\n\
             selection_style = \"shadow\"\n\
             silent_execution_action = \"translate\"\n\
             silent_post_action = \"other\"\n\
             record_audio_gain_system = 100\n\
             record_audio_gain_mic = -100\n",
        );
        assert_eq!(invalid.save_image_format, "png");
        assert_eq!(invalid.save_jpeg_quality, 100);
        assert_eq!(invalid.png_compression, "balanced");
        assert_eq!(invalid.pin_persist_limit, 50);
        assert_eq!(invalid.pin_middle_click_action, "none");
        assert_eq!(invalid.ocr_formatting, "keep");
        assert_eq!(invalid.ocr_punctuation, "keep");
        assert_eq!(invalid.capture_double_click_action, "copy");
        assert_eq!(invalid.capture_middle_click_action, "none");
        assert_eq!(invalid.selection_style, "none");
        assert_eq!(invalid.silent_execution_action, "copy");
        assert_eq!(invalid.silent_post_action, "none");
        assert_eq!(invalid.record_audio_gain_system, 24);
        assert_eq!(invalid.record_audio_gain_mic, -24);

        let low = AppConfig::from_toml_str(
            "save_jpeg_quality = 0\n\
             pin_persist_limit = 0\n",
        );
        assert_eq!(low.save_jpeg_quality, 1);
        assert_eq!(low.pin_persist_limit, 1);

        let valid = AppConfig::from_toml_str(
            "save_image_format = \"jpeg\"\n\
             png_compression = \"fast\"\n\
             pin_middle_click_action = \"close\"\n\
             ocr_formatting = \"join_lines\"\n\
             ocr_punctuation = \"fullwidth\"\n\
             selection_style = \"rounded\"\n\
             silent_post_action = \"save_after_copy\"\n",
        );
        assert_eq!(valid.save_image_format, "jpeg");
        assert_eq!(valid.png_compression, "fast");
        assert_eq!(valid.pin_middle_click_action, "close");
        assert_eq!(valid.ocr_formatting, "join_lines");
        assert_eq!(valid.ocr_punctuation, "fullwidth");
        assert_eq!(valid.selection_style, "rounded");
        assert_eq!(valid.silent_post_action, "save_after_copy");
    }

    #[test]
    fn merge_record_prefs_keeps_audio_gains_written_by_recorder_overlay() {
        let mut memory = AppConfig::default();
        let disk = AppConfig {
            record_audio_gain_system: 6,
            record_audio_gain_mic: -12,
            ..AppConfig::default()
        };
        memory.merge_record_prefs_from(&disk);
        assert_eq!(memory.record_audio_gain_system, 6);
        assert_eq!(memory.record_audio_gain_mic, -12);
    }

    #[test]
    fn ocr_engine_auto_maps_to_auto_provider_and_roundtrips() {
        let defaults = AppConfig::default();
        assert_eq!(defaults.ocr_engine, "local");
        assert_eq!(defaults.to_ocr_config().provider, OcrProviderKind::LocalOcr);

        let auto = AppConfig::from_toml_str("ocr_engine = \"auto\"\n");
        assert_eq!(auto.ocr_engine, "auto");
        assert_eq!(auto.to_ocr_config().provider, OcrProviderKind::Auto);
        assert!(auto.to_toml_string().contains("ocr_engine = \"auto\""));
        assert_eq!(
            AppConfig::from_toml_str(&auto.to_toml_string()).ocr_engine,
            "auto"
        );

        let unknown = AppConfig::from_toml_str("ocr_engine = \"bogus\"\n");
        assert_eq!(unknown.ocr_engine, "local");
    }

    #[test]
    fn new_feature_fields_roundtrip_with_defaults_and_limits() {
        let defaults = AppConfig::default();
        assert_eq!(defaults.delay_capture_seconds, 5);
        assert!(defaults.confirm_exit_shortcut);
        assert!(!defaults.smart_pixel_snap);
        assert!(defaults.pin_hide_to_top);
        assert_eq!(defaults.record_codec, "h264");
        assert!(defaults.record_hardware_encode);
        assert_eq!(defaults.record_quality, "balanced");
        assert_eq!(defaults.record_max_size, 0);
        assert_eq!(defaults.record_encoding_preset, "balanced");
        assert!(defaults.hotkey_translate_selection.is_empty());
        assert!(defaults.selection_presets.is_empty());
        assert!(defaults.ai_profiles.is_empty());
        assert!(defaults.ai_active_profile.is_empty());
        assert_eq!(defaults.ai_ocr_provider, "custom");

        let cfg = AppConfig {
            delay_capture_seconds: 12,
            confirm_exit_shortcut: false,
            smart_pixel_snap: true,
            pin_hide_to_top: false,
            hotkey_translate_selection: "Ctrl+Alt+Q".into(),
            selection_presets: vec![
                SelectionPreset {
                    name: "左侧|区域;%".into(),
                    rect: PhysicalRect::new(-10, 20, 300, 400),
                },
                SelectionPreset {
                    name: "Right".into(),
                    rect: PhysicalRect::new(5, 6, 7, 8),
                },
            ],
            ai_profiles: vec![AiModelProfile {
                name: "qwen".into(),
                provider: "qwen".into(),
                protocol: "openai".into(),
                endpoint: "https://dashscope.example/v1".into(),
                model: "qwen-vl-max".into(),
                api_key: "sk-secret|;%".into(),
            }],
            ai_active_profile: "qwen".into(),
            record_codec: "h265".into(),
            record_hardware_encode: false,
            record_quality: "high".into(),
            record_max_size: 1920,
            record_encoding_preset: "quality".into(),
            ..AppConfig::default()
        };

        let parsed = AppConfig::from_toml_str(&cfg.to_toml_string());
        assert_eq!(parsed, cfg);
        let redacted = cfg.to_toml_string_redacted();
        assert!(!redacted.contains("sk-secret"));
        let reparsed = AppConfig::from_toml_str(&redacted);
        assert!(reparsed.ai_profiles[0].api_key.is_empty());

        let clamped = AppConfig::from_toml_str(
            "delay_capture_seconds = 0\nrecord_codec = \"vp9\"\nrecord_max_size = 99999\n\
             record_quality = \"ultra\"\nrecord_encoding_preset = \"turbo\"\n",
        );
        assert_eq!(clamped.delay_capture_seconds, 1);
        assert_eq!(clamped.record_codec, "h264");
        assert_eq!(clamped.record_max_size, 7680);
        assert_eq!(clamped.record_quality, "balanced");
        assert_eq!(clamped.record_encoding_preset, "balanced");
    }

    fn sample_ai_cfg(
        provider: &str,
        protocol: &str,
        endpoint: &str,
        model: &str,
        key: &str,
    ) -> AppConfig {
        AppConfig {
            ai_ocr_provider: provider.into(),
            ai_ocr_protocol: protocol.into(),
            ai_ocr_endpoint: endpoint.into(),
            ai_ocr_model: model.into(),
            ai_ocr_api_key: key.into(),
            ..AppConfig::default()
        }
    }

    fn profile_names(cfg: &AppConfig) -> Vec<&str> {
        cfg.ai_profiles.iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn ai_profile_save_validates_name_overwrites_and_enforces_limit() {
        let mut cfg = sample_ai_cfg(
            "openai",
            "openai",
            "https://api.openai.com/v1",
            "gpt-4o-mini",
            "sk-1",
        );
        assert_eq!(cfg.default_ai_profile_name(), "openai/gpt-4o-mini");

        // 空名与超长名称被拒绝。
        assert!(cfg.save_ai_profile("   ").is_err());
        assert!(cfg.save_ai_profile(&"长".repeat(41)).is_err());
        assert!(cfg.ai_profiles.is_empty());
        assert!(cfg.ai_active_profile.is_empty());

        // 保存时去首尾空白并设为激活，字段完整写入。
        assert_eq!(
            cfg.save_ai_profile("  我的 OpenAI  ").unwrap(),
            "我的 OpenAI"
        );
        assert_eq!(cfg.ai_profiles.len(), 1);
        assert_eq!(cfg.ai_active_profile, "我的 OpenAI");
        assert_eq!(
            cfg.ai_profiles[0],
            AiModelProfile {
                name: "我的 OpenAI".into(),
                provider: "openai".into(),
                protocol: "openai".into(),
                endpoint: "https://api.openai.com/v1".into(),
                model: "gpt-4o-mini".into(),
                api_key: "sk-1".into(),
            }
        );

        // 同名保存覆盖原档案，不新增。
        cfg.ai_ocr_model = "gpt-4o".into();
        cfg.ai_ocr_api_key = "sk-2".into();
        assert_eq!(cfg.save_ai_profile("我的 OpenAI").unwrap(), "我的 OpenAI");
        assert_eq!(cfg.ai_profiles.len(), 1);
        assert_eq!(cfg.ai_profiles[0].model, "gpt-4o");
        assert_eq!(cfg.ai_profiles[0].api_key, "sk-2");

        // 非法协议/厂商记录在档案中会被归一化。
        cfg.ai_ocr_protocol = "weird".into();
        cfg.ai_ocr_provider = "unknown".into();
        cfg.ai_ocr_model.clear();
        assert_eq!(cfg.save_ai_profile("兜底").unwrap(), "兜底");
        let fallback = cfg.ai_profiles.iter().find(|p| p.name == "兜底").unwrap();
        assert_eq!(fallback.provider, "custom");
        assert_eq!(fallback.protocol, "openai");
        assert_eq!(cfg.default_ai_profile_name(), "custom 档案");

        // 填满 16 个后，第 17 个被拒绝；覆盖已有档案仍允许。
        while cfg.ai_profiles.len() < AppConfig::MAX_AI_PROFILES {
            let name = format!("档案{}", cfg.ai_profiles.len());
            cfg.save_ai_profile(&name).unwrap();
        }
        assert_eq!(cfg.ai_profiles.len(), 16);
        assert!(cfg.save_ai_profile("第 17 个").is_err());
        assert_eq!(cfg.ai_profiles.len(), 16);
        cfg.ai_ocr_model = "gpt-4.1".into();
        assert!(cfg.save_ai_profile("档案2").is_ok());
        assert_eq!(cfg.ai_profiles.len(), 16);
        assert_eq!(
            cfg.ai_profiles
                .iter()
                .find(|p| p.name == "档案2")
                .unwrap()
                .model,
            "gpt-4.1"
        );
    }

    #[test]
    fn ai_profile_switch_delete_and_sync_keep_current_fields() {
        let mut cfg = sample_ai_cfg(
            "openai",
            "openai",
            "https://api.openai.com/v1",
            "gpt-4o-mini",
            "sk-openai",
        );
        cfg.save_ai_profile("OpenAI").unwrap();
        cfg.ai_ocr_provider = "qwen".into();
        cfg.ai_ocr_endpoint = "https://dashscope.aliyuncs.com/compatible-mode/v1".into();
        cfg.ai_ocr_model = "qwen-vl-max".into();
        cfg.ai_ocr_api_key = "sk-qwen".into();
        cfg.save_ai_profile("通义").unwrap();
        assert_eq!(profile_names(&cfg), vec!["OpenAI", "通义"]);

        // 切换档案：把档案字段写回 ai_ocr_* 并设置激活标记。
        assert!(cfg.switch_ai_profile("OpenAI"));
        assert_eq!(cfg.ai_active_profile, "OpenAI");
        assert_eq!(cfg.ai_ocr_provider, "openai");
        assert_eq!(cfg.ai_ocr_endpoint, "https://api.openai.com/v1");
        assert_eq!(cfg.ai_ocr_model, "gpt-4o-mini");
        assert_eq!(cfg.ai_ocr_api_key, "sk-openai");
        assert_eq!(cfg.to_ocr_config().ai_vision.model, "gpt-4o-mini");

        // 编辑当前字段后 sync 写回激活档案，不影响其他档案。
        cfg.ai_ocr_model = "gpt-4o".into();
        cfg.ai_ocr_api_key = "sk-openai-2".into();
        cfg.sync_active_ai_profile();
        assert_eq!(cfg.ai_profiles[0].model, "gpt-4o");
        assert_eq!(cfg.ai_profiles[0].api_key, "sk-openai-2");
        assert_eq!(cfg.ai_profiles[1].model, "qwen-vl-max");
        assert_eq!(cfg.to_ocr_config().ai_vision.api_key, "sk-openai-2");

        // 切换到不存在的档案：失败且不改动当前配置。
        assert!(!cfg.switch_ai_profile("不存在"));
        assert_eq!(cfg.ai_active_profile, "OpenAI");
        assert_eq!(cfg.ai_ocr_model, "gpt-4o");

        // 删除非激活档案不影响激活状态与当前字段。
        assert!(cfg.delete_ai_profile("通义"));
        assert_eq!(profile_names(&cfg), vec!["OpenAI"]);
        assert_eq!(cfg.ai_active_profile, "OpenAI");
        assert_eq!(cfg.ai_ocr_model, "gpt-4o");

        // 删除激活档案：只清激活标记，保留 ai_ocr_* 当前值。
        assert!(cfg.delete_ai_profile("OpenAI"));
        assert!(cfg.ai_profiles.is_empty());
        assert!(cfg.ai_active_profile.is_empty());
        assert_eq!(cfg.ai_ocr_provider, "openai");
        assert_eq!(cfg.ai_ocr_endpoint, "https://api.openai.com/v1");
        assert_eq!(cfg.ai_ocr_model, "gpt-4o");
        assert_eq!(cfg.ai_ocr_api_key, "sk-openai-2");

        // 未激活时 sync / 删除不存在档案均为无操作。
        cfg.sync_active_ai_profile();
        assert!(!cfg.delete_ai_profile("OpenAI"));
        assert!(cfg.ai_profiles.is_empty());

        // 解除关联只清激活标记，不删除档案。
        cfg.save_ai_profile("新档案").unwrap();
        assert_eq!(cfg.ai_active_profile, "新档案");
        cfg.clear_active_ai_profile();
        assert!(cfg.ai_active_profile.is_empty());
        assert_eq!(profile_names(&cfg), vec!["新档案"]);
    }

    #[test]
    fn ai_provider_preset_applies_defaults_without_touching_key() {
        let mut cfg = sample_ai_cfg(
            "custom",
            "ollama",
            "http://localhost:11434",
            "llama3",
            "sk-keep",
        );

        assert!(cfg.apply_ai_provider_preset("qwen"));
        assert_eq!(cfg.ai_ocr_provider, "qwen");
        assert_eq!(cfg.ai_ocr_protocol, "openai");
        assert_eq!(
            cfg.ai_ocr_endpoint,
            "https://dashscope.aliyuncs.com/compatible-mode/v1"
        );
        assert_eq!(cfg.ai_ocr_model, "qwen-vl-max");
        assert_eq!(cfg.ai_ocr_api_key, "sk-keep");

        // 重复套用同一预设无变化。
        assert!(!cfg.apply_ai_provider_preset("qwen"));

        // 豆包建议模型为空：切到豆包时清空模型，等待用户填写接入点 ID。
        assert!(cfg.apply_ai_provider_preset("DOUBAO"));
        assert_eq!(cfg.ai_ocr_provider, "doubao");
        assert_eq!(
            cfg.ai_ocr_endpoint,
            "https://ark.cn-beijing.volces.com/api/v3"
        );
        assert!(cfg.ai_ocr_model.is_empty());
        assert_eq!(cfg.ai_ocr_api_key, "sk-keep");

        // 未知厂商按自定义处理：不覆盖用户已填字段。
        assert!(cfg.apply_ai_provider_preset("bogus"));
        assert_eq!(cfg.ai_ocr_provider, "custom");
        assert_eq!(
            cfg.ai_ocr_endpoint,
            "https://ark.cn-beijing.volces.com/api/v3"
        );
        assert!(!cfg.apply_ai_provider_preset("bogus"));
    }

    #[test]
    fn ai_provider_preset_detaches_or_syncs_active_profile() {
        let mut cfg = sample_ai_cfg("custom", "openai", "https://my.example/v1", "my-vl", "sk-a");
        cfg.apply_ai_provider_preset("qwen");
        cfg.save_ai_profile("通义").unwrap();
        assert_eq!(cfg.ai_active_profile, "通义");

        // 同厂商重复套用预设：默认值回落，并同步回激活档案。
        cfg.ai_ocr_model = "qwen-vl-plus".into();
        assert!(cfg.apply_ai_provider_preset("qwen"));
        assert_eq!(cfg.ai_ocr_model, "qwen-vl-max");
        assert_eq!(cfg.ai_active_profile, "通义");
        assert_eq!(cfg.ai_profiles[0].model, "qwen-vl-max");

        // 换到另一家厂商：与旧档案脱钩，旧档案内容保持不变。
        assert!(cfg.apply_ai_provider_preset("openai"));
        assert!(cfg.ai_active_profile.is_empty());
        assert_eq!(cfg.ai_ocr_provider, "openai");
        assert_eq!(cfg.ai_profiles[0].provider, "qwen");
        assert_eq!(cfg.ai_profiles[0].model, "qwen-vl-max");

        // 切回旧档案恢复通义配置。
        assert!(cfg.switch_ai_profile("通义"));
        assert_eq!(cfg.ai_ocr_provider, "qwen");
        assert_eq!(cfg.ai_ocr_model, "qwen-vl-max");
        assert_eq!(cfg.ai_ocr_api_key, "sk-a");
    }

    #[test]
    fn ai_provider_field_roundtrips_normalizes_and_redacts_profile_keys() {
        // 旧配置没有 ai_ocr_provider：默认 custom。
        let legacy = AppConfig::from_toml_str("ai_ocr_protocol = \"openai\"\n");
        assert_eq!(legacy.ai_ocr_provider, "custom");

        // 解析时大小写/空白归一化，非法值回落 custom。
        assert_eq!(
            AppConfig::from_toml_str("ai_ocr_provider = \" Qwen \"\n").ai_ocr_provider,
            "qwen"
        );
        assert_eq!(
            AppConfig::from_toml_str("ai_ocr_provider = \"bogus\"\n").ai_ocr_provider,
            "custom"
        );

        let mut cfg = sample_ai_cfg(
            "gemini",
            "openai",
            "https://generativelanguage.googleapis.com/v1beta/openai/",
            "gemini-2.0-flash",
            "sk-current",
        );
        cfg.save_ai_profile("Gemini").unwrap();
        let toml = cfg.to_toml_string();
        assert!(toml.contains("ai_ocr_provider = \"gemini\"\n"));
        assert!(toml.contains("ai_profiles = "));
        assert!(toml.contains("ai_active_profile = \"Gemini\"\n"));
        let parsed = AppConfig::from_toml_str(&toml);
        assert_eq!(parsed, cfg);

        // 非法厂商直接写入结构体时，落盘归一化为 custom。
        let mut weird = cfg.clone();
        weird.ai_ocr_provider = "NOPE".into();
        assert!(weird
            .to_toml_string()
            .contains("ai_ocr_provider = \"custom\"\n"));

        // 脱敏导出清空当前 Key 与全部档案 Key，其余字段保留。
        let redacted_text = cfg.to_toml_string_redacted();
        assert!(!redacted_text.contains("sk-current"));
        let redacted = AppConfig::from_toml_str(&redacted_text);
        assert!(redacted.ai_ocr_api_key.is_empty());
        assert_eq!(redacted.ai_profiles.len(), 1);
        assert!(redacted.ai_profiles[0].api_key.is_empty());
        assert_eq!(redacted.ai_profiles[0].endpoint, cfg.ai_ocr_endpoint);
        assert_eq!(redacted.ai_active_profile, "Gemini");
        assert_eq!(redacted.ai_ocr_provider, "gemini");
    }
}
