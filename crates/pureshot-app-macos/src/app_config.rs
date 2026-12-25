//! macOS 应用配置模型：与 Windows 共用同一份扁平 `config.toml` 的键名。
//!
//! 本模块只提供纯逻辑：TOML 文本与 [`AppConfig`] 的相互转换，以及通过
//! [`crate::config_store`] 的读写入口。写入采用「合并写」：逐行扫描磁盘上的
//! 现有内容，只替换本模块认识的键，其余行（注释、Windows 专属键、分节标题等）
//! 原样保留，避免 macOS 保存设置时抹掉同一份配置里 Windows 使用的字段。
//!
//! 翻译字段由 [`crate::translate`] 即时读取；`capture_delay_ms`、`auto_save` +
//! `save_dir` / `filename_template` 与 `ui_theme` 已接入 macOS 壳层的截图、
//! 自动保存与窗口外观路径（`ui_theme` 目前只覆盖截图覆盖层与区域选择器，
//! 设置窗口、图片编辑器、贴图与历史窗口尚未套用）。

use std::time::{SystemTime, UNIX_EPOCH};

use pureshot_ui::config::{clamp_history_limit, escape_toml, unescape_toml};

use crate::config_store;

/// 默认文件名模板；`{yyyyMMdd}` / `{HHmmss}` 为占位符，由
/// [`expand_filename_template`] 展开。
pub const DEFAULT_FILENAME_TEMPLATE: &str = "PureShot_{yyyyMMdd}_{HHmmss}";

/// 中文目标语言在 Windows 配置里的合法代码（见 `pureshot_ocr::TARGET_LANGUAGES`）。
///
/// macOS 弹窗选择「中文」时写这个值，保证同一份 config.toml 被 Windows 读取时
/// 不会被语言白名单丢弃；读取时同时接受 `zh` / `zh-Hans` 等旧写法。
pub const CHINESE_LANG_CODE: &str = "zh-CN";

/// 本模块认识的配置键；顺序同时决定合并写入时追加新键的顺序。
const KNOWN_KEYS: [&str; 10] = [
    "save_dir",
    "auto_save",
    "filename_template",
    "history_limit",
    "ui_theme",
    "capture_delay_ms",
    "translate_endpoint",
    "translate_api_key",
    "translate_model",
    "translate_target_lang",
];

/// 应用配置的内存模型；字段与 Windows `AppConfig` 的同名键一一对应
/// （`filename_template` 与 `capture_delay_ms` 为 macOS 新增键，Windows 会原样保留）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    /// 自动保存目录；空字符串表示尚未选择。
    pub save_dir: String,
    /// 截图后是否自动保存。
    pub auto_save: bool,
    /// 自动保存文件名模板。
    pub filename_template: String,
    /// 截图历史保留条数。
    pub history_limit: u32,
    /// 外观模式：`system` / `light` / `dark`。
    pub ui_theme: String,
    /// 截图延迟毫秒数。
    pub capture_delay_ms: u32,
    /// 翻译接口地址。
    pub translate_endpoint: String,
    /// 翻译 API Key。
    pub translate_api_key: String,
    /// 翻译模型名。
    pub translate_model: String,
    /// 翻译目标语言：`auto` / `zh-CN` / `en` / `ja` / `ko`；Windows 支持的其余
    /// 代码（如 `fr` / `zh-TW`）原样保留，设置窗口未改动时不覆写。
    pub translate_target_lang: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            save_dir: String::new(),
            auto_save: false,
            filename_template: DEFAULT_FILENAME_TEMPLATE.to_string(),
            history_limit: 50,
            ui_theme: "system".to_string(),
            capture_delay_ms: 0,
            translate_endpoint: String::new(),
            translate_api_key: String::new(),
            translate_model: String::new(),
            translate_target_lang: "auto".to_string(),
        }
    }
}

impl AppConfig {
    /// 从 macOS 配置路径加载；文件缺失或不可读时返回默认配置。
    pub fn load() -> Self {
        match config_store::read_text(&config_store::config_path()) {
            Ok(contents) => Self::from_toml_text(&contents),
            Err(_) => Self::default(),
        }
    }

    /// 合并写回 macOS 配置路径，保留磁盘上已有的未知键。
    ///
    /// 现有文件存在但无法读取时直接返回错误，避免用空文本覆盖并丢掉
    /// 同一份配置里的 Windows 专属键。
    pub fn save(&self) -> std::io::Result<()> {
        let path = config_store::config_path();
        let existing = match config_store::read_text(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        let contents = self.to_toml_text(&existing);
        config_store::write_text_atomic(&path, &contents)
    }

    /// 把当前配置合并进 `existing` 文本，返回完整 TOML。
    ///
    /// 已知键在原地替换；同名键重复出现时只保留第一处（TOML 本身不允许重复键）。
    /// 未知键与其他行原样保留，已知键缺失时按 [`KNOWN_KEYS`] 的顺序追加到末尾。
    pub fn to_toml_text(&self, existing: &str) -> String {
        let mut lines: Vec<String> = Vec::new();
        let mut written = [false; KNOWN_KEYS.len()];
        for raw in existing.lines() {
            let trimmed = raw.trim_start();
            // 空行与注释原样保留，避免误把注释里的等号当成键值。
            if trimmed.is_empty() || trimmed.starts_with('#') {
                lines.push(raw.to_string());
                continue;
            }
            let Some((key, _)) = trimmed.split_once('=') else {
                lines.push(raw.to_string());
                continue;
            };
            let key = key.trim();
            let Some(index) = KNOWN_KEYS.iter().position(|known| *known == key) else {
                lines.push(raw.to_string());
                continue;
            };
            if written[index] {
                continue;
            }
            lines.push(self.toml_line(key));
            written[index] = true;
        }
        for (index, key) in KNOWN_KEYS.iter().enumerate() {
            if !written[index] {
                lines.push(self.toml_line(key));
            }
        }
        let mut text = lines.join("\n");
        text.push('\n');
        text
    }

    /// 逐行解析已知键；缺失或非法值回退默认值。
    pub fn from_toml_text(contents: &str) -> Self {
        let mut config = Self::default();
        for raw in contents.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "save_dir" => config.save_dir = unescape_toml(value),
                "auto_save" => {
                    if let Ok(flag) = value.parse::<bool>() {
                        config.auto_save = flag;
                    }
                }
                "filename_template" => {
                    let template = unescape_toml(value);
                    // 空模板无法生成文件名，视同未设置并回退默认。
                    if !template.trim().is_empty() {
                        config.filename_template = template;
                    }
                }
                "history_limit" => {
                    if let Ok(limit) = value.parse::<usize>() {
                        config.history_limit = clamp_history_limit(limit) as u32;
                    }
                }
                "ui_theme" => {
                    let theme = unescape_toml(value);
                    if matches!(theme.as_str(), "system" | "light" | "dark") {
                        config.ui_theme = theme;
                    }
                }
                "capture_delay_ms" => {
                    if let Ok(delay) = value.parse::<u32>() {
                        config.capture_delay_ms = delay;
                    }
                }
                "translate_endpoint" => config.translate_endpoint = unescape_toml(value),
                "translate_api_key" => config.translate_api_key = unescape_toml(value),
                "translate_model" => config.translate_model = unescape_toml(value),
                "translate_target_lang" => {
                    config.translate_target_lang = normalize_target_lang(&unescape_toml(value));
                }
                _ => {}
            }
        }
        config
    }

    /// 生成单个已知键的规范 TOML 行。
    fn toml_line(&self, key: &str) -> String {
        match key {
            "save_dir" => format!("save_dir = \"{}\"", escape_toml(&self.save_dir)),
            "auto_save" => format!("auto_save = {}", self.auto_save),
            "filename_template" => format!(
                "filename_template = \"{}\"",
                escape_toml(&self.filename_template)
            ),
            "history_limit" => format!("history_limit = {}", self.history_limit),
            "ui_theme" => format!("ui_theme = \"{}\"", escape_toml(&self.ui_theme)),
            "capture_delay_ms" => format!("capture_delay_ms = {}", self.capture_delay_ms),
            "translate_endpoint" => format!(
                "translate_endpoint = \"{}\"",
                escape_toml(&self.translate_endpoint)
            ),
            "translate_api_key" => format!(
                "translate_api_key = \"{}\"",
                escape_toml(&self.translate_api_key)
            ),
            "translate_model" => {
                format!(
                    "translate_model = \"{}\"",
                    escape_toml(&self.translate_model)
                )
            }
            "translate_target_lang" => format!(
                "translate_target_lang = \"{}\"",
                escape_toml(&self.translate_target_lang)
            ),
            // 只有 KNOWN_KEYS 里的键会传入，走到这里说明常量表与 match 不同步。
            other => unreachable!("未登记的配置键：{other}"),
        }
    }
}

/// 把配置里的目标语言代码归一化为 macOS 设置窗口认识的写法。
///
/// `zh` / `zh-Hans` 统一写成 Windows 白名单认可的 `zh-CN`，空值按 `auto`
/// 处理；其余代码（如 Windows 支持的 `fr` / `zh-TW`）原样保留——macOS 界面
/// 只提供 5 个选项，未改动时保存原值，不能把共享配置里的合法值改写成 `auto`。
fn normalize_target_lang(raw: &str) -> String {
    match raw.trim() {
        "zh" | "zh-CN" | "zh-Hans" => CHINESE_LANG_CODE.to_string(),
        "en" => "en".to_string(),
        "ja" => "ja".to_string(),
        "ko" => "ko".to_string(),
        // 空值视为未设置；其余代码保留原值。
        "" => "auto".to_string(),
        other => other.to_string(),
    }
}

/// 把文件名模板展开为安全的 PNG 文件名（不含目录）。
///
/// 支持 `{yyyyMMdd}`、`{HHmmss}`、`{yyyy}-{MM}-{dd}` 三个占位符；时间由 `now`
/// 换算为 UTC——标准库没有时区数据，这里不处理本地时区，跨时区使用时文件名日期
/// 可能比本地日期早或晚一天。文件名非法字符（`/ \ : * ? " < > |` 与控制字符）
/// 替换为 `_`；模板为空时回退 [`DEFAULT_FILENAME_TEMPLATE`]；结果没有 `.png`
/// 扩展名时补上，已有 `.png`（大小写不敏感）不重复追加。
pub fn expand_filename_template(template: &str, now: SystemTime) -> String {
    let template = if template.trim().is_empty() {
        DEFAULT_FILENAME_TEMPLATE
    } else {
        template
    };
    let (year, month, day, hour, minute, second) = utc_datetime(now);
    let expanded = template
        .replace("{yyyyMMdd}", &format!("{year:04}{month:02}{day:02}"))
        .replace("{HHmmss}", &format!("{hour:02}{minute:02}{second:02}"))
        .replace(
            "{yyyy}-{MM}-{dd}",
            &format!("{year:04}-{month:02}-{day:02}"),
        );
    let sanitized: String = expanded
        .chars()
        .map(|ch| if illegal_filename_char(ch) { '_' } else { ch })
        .collect();
    let name = sanitized.trim();
    if name.to_ascii_lowercase().ends_with(".png") {
        name.to_string()
    } else {
        format!("{name}.png")
    }
}

/// 文件名里不允许出现的字符：路径分隔符、Windows 保留字符与控制字符。
fn illegal_filename_char(ch: char) -> bool {
    ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
}

/// 把 `SystemTime` 换算为 UTC 年月日时分秒；早于 Unix 纪元时按纪元处理。
fn utc_datetime(now: SystemTime) -> (i64, u32, u32, u32, u32, u32) {
    let seconds = now
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    let remainder = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    (
        year,
        month,
        day,
        (remainder / 3_600) as u32,
        (remainder % 3_600 / 60) as u32,
        (remainder % 60) as u32,
    )
}

/// Howard Hinnant 的 `civil_from_days` 算法：Unix 纪元天数 → 公历年月日。
///
/// 纯整数运算，不依赖时区库；`days` 为负时同样成立（本模块当前只用到非负值）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 完整配置，用于往返与转义测试。
    fn sample_config() -> AppConfig {
        AppConfig {
            save_dir: "/Users/demo/Pictures/PureShot".to_string(),
            auto_save: true,
            filename_template: "Shot_{yyyyMMdd}".to_string(),
            history_limit: 100,
            ui_theme: "dark".to_string(),
            capture_delay_ms: 2000,
            translate_endpoint: "https://api.example.com/v1".to_string(),
            translate_api_key: "sk-test".to_string(),
            translate_model: "gpt-4o-mini".to_string(),
            translate_target_lang: "ja".to_string(),
        }
    }

    #[test]
    fn default_config_values_are_stable() {
        let config = AppConfig::default();
        assert!(config.save_dir.is_empty());
        assert!(!config.auto_save);
        assert_eq!(config.filename_template, DEFAULT_FILENAME_TEMPLATE);
        assert_eq!(config.history_limit, 50);
        assert_eq!(config.ui_theme, "system");
        assert_eq!(config.capture_delay_ms, 0);
        assert!(config.translate_endpoint.is_empty());
        assert!(config.translate_api_key.is_empty());
        assert!(config.translate_model.is_empty());
        assert_eq!(config.translate_target_lang, "auto");

        // 空文本解析结果必须与默认值一致。
        assert_eq!(AppConfig::from_toml_text(""), config);
    }

    #[test]
    fn toml_round_trip_preserves_fields_and_writes_each_key_once() {
        let config = sample_config();
        let text = config.to_toml_text("");

        for key in KNOWN_KEYS {
            let prefix = format!("{key} = ");
            let count = text
                .lines()
                .filter(|line| line.starts_with(&prefix))
                .count();
            assert_eq!(count, 1, "键 {key} 应恰好出现一次，实际文本：\n{text}");
        }
        assert_eq!(AppConfig::from_toml_text(&text), config);
    }

    #[test]
    fn merge_preserves_unknown_windows_keys_and_comments() {
        // 模拟 Windows 写入的配置：含 macOS 不认识的键、注释与分节标题。
        let existing = "\
# PureShot 配置文件（Windows）
auto_save = false
save_dir = \"C:\\\\Users\\\\Demo\\\\Pictures\\\\PureShot\"
ocr_engine = \"windows\"
translate_protocol = \"openai\"
[macos_unknown]
custom_key = \"keep me\"
";
        let config = AppConfig {
            save_dir: "/Users/demo/Pictures/PureShot".to_string(),
            auto_save: true,
            history_limit: 100,
            ui_theme: "dark".to_string(),
            capture_delay_ms: 2000,
            ..AppConfig::default()
        };

        let merged = config.to_toml_text(existing);
        let expected = "\
# PureShot 配置文件（Windows）
auto_save = true
save_dir = \"/Users/demo/Pictures/PureShot\"
ocr_engine = \"windows\"
translate_protocol = \"openai\"
[macos_unknown]
custom_key = \"keep me\"
filename_template = \"PureShot_{yyyyMMdd}_{HHmmss}\"
history_limit = 100
ui_theme = \"dark\"
capture_delay_ms = 2000
translate_endpoint = \"\"
translate_api_key = \"\"
translate_model = \"\"
translate_target_lang = \"auto\"
";
        assert_eq!(merged, expected);
    }

    #[test]
    fn known_keys_are_replaced_in_place_without_duplicates() {
        let existing = "save_dir = \"old\"\nsave_dir = \"dup\"\nauto_save = false\n";
        let config = AppConfig {
            save_dir: "/new".to_string(),
            auto_save: true,
            ..AppConfig::default()
        };

        let merged = config.to_toml_text(existing);
        let save_lines: Vec<&str> = merged
            .lines()
            .filter(|line| line.starts_with("save_dir ="))
            .collect();
        assert_eq!(save_lines, vec!["save_dir = \"/new\""]);
        assert!(merged.contains("auto_save = true"));
        assert!(!merged.contains("save_dir = \"old\""));
        assert!(!merged.contains("save_dir = \"dup\""));
        // 已知键之后的缺失键仍会追加，未知内容不会被搬走。
        assert_eq!(merged.lines().next(), Some("save_dir = \"/new\""));
        assert!(merged.contains("filename_template = \"PureShot_{yyyyMMdd}_{HHmmss}\""));
    }

    #[test]
    fn invalid_history_limit_falls_back_and_clamps() {
        // 非法数字回退默认 50。
        assert_eq!(
            AppConfig::from_toml_text("history_limit = abc\n").history_limit,
            50
        );
        // 合法数字收敛到共享的 5..=500 区间。
        assert_eq!(
            AppConfig::from_toml_text("history_limit = 0\n").history_limit,
            5
        );
        assert_eq!(
            AppConfig::from_toml_text("history_limit = 9999\n").history_limit,
            500
        );
        assert_eq!(
            AppConfig::from_toml_text("history_limit = 100\n").history_limit,
            100
        );
    }

    #[test]
    fn escaping_quotes_and_backslashes_round_trips() {
        let config = AppConfig {
            save_dir: r#"C:\Users\demo\"Pictures"\PureShot"#.to_string(),
            filename_template: r#"a "quoted" {yyyyMMdd}"#.to_string(),
            ..AppConfig::default()
        };

        let text = config.to_toml_text("");
        // 反斜杠与双引号必须转义，写入文本不能出现未转义的行内引号。
        assert!(text.contains(r#"save_dir = "C:\\Users\\demo\\\"Pictures\"\\PureShot""#));
        assert!(text.contains(r#"filename_template = "a \"quoted\" {yyyyMMdd}""#));

        let parsed = AppConfig::from_toml_text(&text);
        assert_eq!(parsed.save_dir, config.save_dir);
        assert_eq!(parsed.filename_template, config.filename_template);
    }

    #[test]
    fn target_language_keeps_windows_codes_and_theme_falls_back_to_defaults() {
        // Windows 的 zh-CN / 旧写法 zh、zh-Hans 都归一化为 zh-CN。
        for raw in ["zh", "zh-CN", "zh-Hans"] {
            let config = AppConfig::from_toml_text(&format!("translate_target_lang = \"{raw}\"\n"));
            assert_eq!(config.translate_target_lang, CHINESE_LANG_CODE);
        }
        // Windows 支持的其余语言不能被改写成 auto，否则保存设置会抹掉共享配置。
        for raw in ["fr", "zh-TW", "de"] {
            let config = AppConfig::from_toml_text(&format!("translate_target_lang = \"{raw}\"\n"));
            assert_eq!(config.translate_target_lang, raw);
        }
        assert_eq!(
            AppConfig::from_toml_text("translate_target_lang = \"\"\n").translate_target_lang,
            "auto"
        );

        // 非法外观模式回退 system，合法值保留。
        assert_eq!(
            AppConfig::from_toml_text("ui_theme = \"sepia\"\n").ui_theme,
            "system"
        );
        assert_eq!(
            AppConfig::from_toml_text("ui_theme = \"light\"\n").ui_theme,
            "light"
        );
    }

    #[test]
    fn windows_target_language_survives_save_round_trip() {
        // macOS 保存设置时不能把 Windows 写入的 fr 改成 auto。
        let existing = "translate_target_lang = \"fr\"\n";
        let config = AppConfig::from_toml_text(existing);
        assert_eq!(config.translate_target_lang, "fr");
        assert!(config
            .to_toml_text(existing)
            .contains("translate_target_lang = \"fr\""));
    }

    /// 测试用固定时间点：2026-12-25 08:30:00 UTC。
    fn sample_time() -> SystemTime {
        UNIX_EPOCH + std::time::Duration::from_secs(1_798_187_400)
    }

    #[test]
    fn filename_template_expands_date_and_time_placeholders() {
        assert_eq!(
            expand_filename_template("Shot_{yyyyMMdd}_{HHmmss}", sample_time()),
            "Shot_20261225_083000.png"
        );
        assert_eq!(
            expand_filename_template("Shot_{yyyy}-{MM}-{dd}", sample_time()),
            "Shot_2026-12-25.png"
        );
        // 多个占位符可以混用，未识别的花括号内容原样保留。
        assert_eq!(
            expand_filename_template("{yyyyMMdd}-{HHmmss}-{unknown}", sample_time()),
            "20261225-083000-{unknown}.png"
        );
    }

    #[test]
    fn filename_template_replaces_illegal_characters() {
        assert_eq!(
            expand_filename_template("a/b\\c:d*e?f\"g<h>i|j", sample_time()),
            "a_b_c_d_e_f_g_h_i_j.png"
        );
        // 控制字符同样替换，避免生成不可见或非法的文件名。
        assert_eq!(
            expand_filename_template("a\tb\nc", sample_time()),
            "a_b_c.png"
        );
    }

    #[test]
    fn empty_or_blank_template_falls_back_to_default() {
        let expected = "PureShot_20261225_083000.png";
        assert_eq!(expand_filename_template("", sample_time()), expected);
        assert_eq!(expand_filename_template("   ", sample_time()), expected);
    }

    #[test]
    fn png_extension_is_added_exactly_once() {
        assert_eq!(
            expand_filename_template("Shot.png", sample_time()),
            "Shot.png"
        );
        assert_eq!(
            expand_filename_template("Shot.PNG", sample_time()),
            "Shot.PNG"
        );
        assert_eq!(expand_filename_template("Shot", sample_time()), "Shot.png");
    }

    #[test]
    fn utc_conversion_handles_epoch_and_leap_day() {
        assert_eq!(
            expand_filename_template("{yyyyMMdd}_{HHmmss}", UNIX_EPOCH),
            "19700101_000000.png"
        );
        // 2000-02-29 00:00:00 UTC：闰日换算必须正确。
        let leap = UNIX_EPOCH + std::time::Duration::from_secs(951_782_400);
        assert_eq!(
            expand_filename_template("{yyyy}-{MM}-{dd}", leap),
            "2000-02-29.png"
        );
    }
}
