//! 保存文件名模板展开与文件名清洗（纯逻辑，平台无关）。
//!
//! 不读取系统时间：日期、时间戳与应用/窗口/显示器信息均由壳层通过
//! [`SaveNameContext`] 传入，便于双平台共享与单测。

const DEFAULT_PREFIX: &str = "PureShot";
const DEFAULT_TEMPLATE: &str = "{prefix}_{datetime}";
const MAX_STEM_CHARS: usize = 120;

/// 保存文件名模板展开所需的只读上下文。
pub struct SaveNameContext<'a> {
    pub prefix: &'a str,
    pub template: &'a str,
    pub app: &'a str,
    pub window: &'a str,
    pub monitor: &'a str,
    pub datetime: &'a str,
    pub timestamp: u64,
}

/// 展开文件名模板并返回带 `.png` 扩展名的完整文件名（不含目录）。
///
/// 支持 `{prefix}`、`{app}`、`{window}`、`{monitor}`、`{date}`、`{time}`、
/// `{datetime}`、`{timestamp}`；未知变量原样保留。旧配置值 `datetime`/`timestamp`
/// 分别映射为 `{prefix}_{datetime}`/`{prefix}_{timestamp}`，空模板回退
/// `{prefix}_{datetime}`。展开结果经 [`sanitize_file_stem`] 清洗后追加 `.png`。
pub fn format_save_name(ctx: &SaveNameContext<'_>) -> String {
    let template = match ctx.template.trim() {
        "datetime" => "{prefix}_{datetime}",
        "timestamp" => "{prefix}_{timestamp}",
        "" => DEFAULT_TEMPLATE,
        other => other,
    };
    let prefix = {
        let trimmed = ctx.prefix.trim();
        if trimmed.is_empty() {
            DEFAULT_PREFIX
        } else {
            trimmed
        }
    };
    let date = first_chars(ctx.datetime, 10);
    let time = last_chars(ctx.datetime, 8);

    let mut expanded = String::with_capacity(template.len() + 32);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        expanded.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            expanded.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let key = &after_open[..close];
        match key {
            "prefix" => expanded.push_str(prefix),
            "app" => expanded.push_str(ctx.app),
            "window" => expanded.push_str(ctx.window),
            "monitor" => expanded.push_str(ctx.monitor),
            "date" => expanded.push_str(&date),
            "time" => expanded.push_str(&time),
            "datetime" => expanded.push_str(ctx.datetime),
            "timestamp" => expanded.push_str(&ctx.timestamp.to_string()),
            _ => {
                expanded.push('{');
                expanded.push_str(key);
                expanded.push('}');
            }
        }
        rest = &after_open[close + 1..];
    }
    expanded.push_str(rest);

    let stem = sanitize_file_stem(&expanded);
    format!("{stem}.png")
}

/// 清洗文件名主名（不含扩展名）。
///
/// Windows 非法字符 `<>:"/\|?*` 与控制字符替换为 `_`，去除首尾空白与末尾空格/点；
/// 保留名（`CON`/`PRN`/`AUX`/`NUL`/`COM1`–`COM9`/`LPT1`–`LPT9`，大小写不敏感）
/// 前置 `_`；长度上限 120 字符；清洗后为空回退 `PureShot`。
pub fn sanitize_file_stem(raw: &str) -> String {
    let replaced: String = raw
        .chars()
        .map(|c| if is_illegal_filename_char(c) { '_' } else { c })
        .collect();
    let trimmed = replaced.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return DEFAULT_PREFIX.to_string();
    }

    let guarded = if is_reserved_windows_name(trimmed) {
        let mut value = String::with_capacity(trimmed.len() + 1);
        value.push('_');
        value.push_str(trimmed);
        value
    } else {
        trimmed.to_string()
    };

    let limited: String = guarded.chars().take(MAX_STEM_CHARS).collect();
    let cleaned = limited.trim_end_matches(['.', ' ']);
    if cleaned.is_empty() {
        DEFAULT_PREFIX.to_string()
    } else {
        cleaned.to_string()
    }
}

fn is_illegal_filename_char(c: char) -> bool {
    c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

fn is_reserved_windows_name(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or("").trim_end();
    let upper = base.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    upper.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && matches!(upper.as_bytes()[3], b'1'..=b'9')
}

fn first_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

fn last_chars(text: &str, count: usize) -> String {
    let total = text.chars().count();
    text.chars().skip(total.saturating_sub(count)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context<'a>(template: &'a str) -> SaveNameContext<'a> {
        SaveNameContext {
            prefix: "PureShot",
            template,
            app: "Chrome",
            window: "订单详情",
            monitor: "DISPLAY1",
            datetime: "2026-12-28_15-20-19",
            timestamp: 1_735_399_219,
        }
    }

    fn format_with(template: &str) -> String {
        format_save_name(&context(template))
    }

    #[test]
    fn expands_every_supported_variable() {
        assert_eq!(
            format_with(
                "{prefix}_{app}_{window}_{monitor}_{date}_{time}_{datetime}_{timestamp}"
            ),
            "PureShot_Chrome_订单详情_DISPLAY1_2026-12-28_15-20-19_2026-12-28_15-20-19_1735399219.png"
        );
        assert_eq!(format_with("{prefix}"), "PureShot.png");
        assert_eq!(format_with("{app}"), "Chrome.png");
        assert_eq!(format_with("{window}"), "订单详情.png");
        assert_eq!(format_with("{monitor}"), "DISPLAY1.png");
        assert_eq!(format_with("{date}"), "2026-12-28.png");
        assert_eq!(format_with("{time}"), "15-20-19.png");
        assert_eq!(format_with("{datetime}"), "2026-12-28_15-20-19.png");
        assert_eq!(format_with("{timestamp}"), "1735399219.png");
    }

    #[test]
    fn legacy_values_and_empty_template_map_to_default_layout() {
        let expected_datetime = "PureShot_2026-12-28_15-20-19.png";
        assert_eq!(format_with("datetime"), expected_datetime);
        assert_eq!(format_with("  datetime  "), expected_datetime);
        assert_eq!(format_with(""), expected_datetime);
        assert_eq!(format_with("   "), expected_datetime);
        assert_eq!(format_with("{prefix}_{datetime}"), expected_datetime);
        assert_eq!(format_with("timestamp"), "PureShot_1735399219.png");
        assert_eq!(format_with("  timestamp  "), "PureShot_1735399219.png");

        let custom = SaveNameContext {
            prefix: "MyShot",
            template: "timestamp",
            ..context("")
        };
        assert_eq!(format_save_name(&custom), "MyShot_1735399219.png");
    }

    #[test]
    fn prefix_is_trimmed_and_falls_back_when_empty() {
        for prefix in ["", "   ", "\t\n"] {
            let ctx = SaveNameContext {
                prefix,
                template: "{prefix}",
                ..context("")
            };
            assert_eq!(format_save_name(&ctx), "PureShot.png");
        }

        let trimmed = SaveNameContext {
            prefix: "  My Shot  ",
            template: "{prefix}_{app}",
            ..context("")
        };
        assert_eq!(format_save_name(&trimmed), "My Shot_Chrome.png");
    }

    #[test]
    fn empty_context_fields_expand_to_empty_and_fall_back_when_stem_empty() {
        let empty_fields = SaveNameContext {
            prefix: "P",
            template: "x{prefix}{app}{window}{monitor}y",
            app: "",
            window: "",
            monitor: "",
            ..context("")
        };
        assert_eq!(format_save_name(&empty_fields), "xPy.png");

        let only_empty_variable = SaveNameContext {
            template: "{app}",
            app: "",
            ..context("")
        };
        assert_eq!(format_save_name(&only_empty_variable), "PureShot.png");
    }

    #[test]
    fn unknown_variables_and_unmatched_braces_are_preserved() {
        assert_eq!(format_with("{prefix}_{unknown}"), "PureShot_{unknown}.png");
        assert_eq!(format_with("{APP}"), "{APP}.png");
        assert_eq!(format_with("{prefix}"), "PureShot.png");
        assert_eq!(format_with("a{b"), "a{b.png");
        assert_eq!(format_with("}{prefix}{"), "}PureShot{.png");
    }

    #[test]
    fn illegal_and_control_characters_are_replaced_with_underscore() {
        let ctx = SaveNameContext {
            prefix: "P",
            template: "{prefix}_{app}_{window}",
            app: "A<B>C:D\"E/F\\G|H?I*J",
            window: "line1\nline2\tend",
            ..context("")
        };
        assert_eq!(
            format_save_name(&ctx),
            "P_A_B_C_D_E_F_G_H_I_J_line1_line2_end.png"
        );
        assert_eq!(format_with("{prefix}:x"), "PureShot_x.png");
        assert_eq!(sanitize_file_stem("a\rb\u{0007}c"), "a_b_c");
        assert_eq!(sanitize_file_stem("\n\t\r"), "___");
    }

    #[test]
    fn trailing_spaces_and_dots_are_removed() {
        let ctx = SaveNameContext {
            template: "{window}",
            window: "  Report. . .  ",
            ..context("")
        };
        assert_eq!(format_save_name(&ctx), "Report.png");

        let dots = SaveNameContext {
            template: "{window}",
            window: "Report...   ",
            ..context("")
        };
        assert_eq!(format_save_name(&dots), "Report.png");

        assert_eq!(sanitize_file_stem("name."), "name");
        assert_eq!(sanitize_file_stem("name . . "), "name");
        assert_eq!(
            sanitize_file_stem("  leading and trailing  "),
            "leading and trailing"
        );
    }

    #[test]
    fn reserved_device_names_get_underscore_prefix() {
        for base in ["CON", "PRN", "AUX", "NUL"] {
            assert_eq!(sanitize_file_stem(base), format!("_{base}"));
            let lower = base.to_ascii_lowercase();
            assert_eq!(sanitize_file_stem(&lower), format!("_{lower}"));
        }
        for port in 1..=9 {
            let com = format!("COM{port}");
            let lpt = format!("LPT{port}");
            assert_eq!(sanitize_file_stem(&com), format!("_{com}"));
            assert_eq!(sanitize_file_stem(&lpt), format!("_{lpt}"));
            let com_lower = com.to_ascii_lowercase();
            assert_eq!(sanitize_file_stem(&com_lower), format!("_{com_lower}"));
        }
        for normal in [
            "COM0",
            "LPT0",
            "COM10",
            "LPT10",
            "CONS",
            "AUXILIARY",
            "NULL",
            "PRN2",
        ] {
            assert_eq!(sanitize_file_stem(normal), normal);
        }

        assert_eq!(sanitize_file_stem("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_file_stem("com1.log.png"), "_com1.log.png");
        assert_eq!(sanitize_file_stem("con "), "_con");
        assert_eq!(sanitize_file_stem("CON."), "_CON");
        assert_eq!(sanitize_file_stem(".CON"), ".CON");

        let ctx = SaveNameContext {
            prefix: "nul",
            template: "{prefix}",
            ..context("")
        };
        assert_eq!(format_save_name(&ctx), "_nul.png");
    }

    #[test]
    fn length_is_limited_to_120_characters() {
        let ascii = "a".repeat(200);
        let stem = sanitize_file_stem(&ascii);
        assert_eq!(stem.chars().count(), 120);
        assert!(stem.chars().all(|c| c == 'a'));

        let chinese = "截".repeat(150);
        let stem = sanitize_file_stem(&chinese);
        assert_eq!(stem.chars().count(), 120);
        assert!(stem.chars().all(|c| c == '截'));

        let emoji = "😀".repeat(130);
        let stem = sanitize_file_stem(&emoji);
        assert_eq!(stem.chars().count(), 120);
        assert_eq!(stem, "😀".repeat(120));

        let ctx = SaveNameContext {
            template: "{window}",
            window: &ascii,
            ..context("")
        };
        let name = format_save_name(&ctx);
        assert!(name.ends_with(".png"));
        let stem_part = &name[..name.len() - ".png".len()];
        assert_eq!(stem_part.chars().count(), 120);
        assert_eq!(name.chars().count(), 124);

        // 截断到 120 字符后全是点/空格时，回退默认名而不是产生空主名或非法尾字符。
        let dots_then_letter = format!("{}x", ".".repeat(150));
        assert_eq!(sanitize_file_stem(&dots_then_letter), "PureShot");
        let letter_trailing_space = format!("{} b", "a".repeat(119));
        assert_eq!(sanitize_file_stem(&letter_trailing_space), "a".repeat(119));
    }

    #[test]
    fn empty_or_only_trailing_punctuation_falls_back_to_default() {
        assert_eq!(sanitize_file_stem(""), "PureShot");
        assert_eq!(sanitize_file_stem("   "), "PureShot");
        assert_eq!(sanitize_file_stem("."), "PureShot");
        assert_eq!(sanitize_file_stem("..."), "PureShot");
        assert_eq!(sanitize_file_stem(" . . . "), "PureShot");
    }

    #[test]
    fn chinese_and_emoji_are_preserved_and_extension_is_not_added_by_sanitize() {
        assert_eq!(sanitize_file_stem("订单详情😀"), "订单详情😀");
        assert_eq!(sanitize_file_stem("abc"), "abc");
        assert_eq!(sanitize_file_stem("a.b.c"), "a.b.c");

        let ctx = SaveNameContext {
            prefix: "微信",
            template: "{prefix}_{window}_{datetime}",
            app: "微信",
            window: "聊天😀",
            ..context("")
        };
        assert_eq!(
            format_save_name(&ctx),
            "微信_聊天😀_2026-12-28_15-20-19.png"
        );
    }

    #[test]
    fn timestamp_extremes_expand_cleanly() {
        let zero = SaveNameContext {
            template: "{timestamp}",
            timestamp: 0,
            ..context("")
        };
        assert_eq!(format_save_name(&zero), "0.png");

        let max = SaveNameContext {
            template: "{timestamp}",
            timestamp: u64::MAX,
            ..context("")
        };
        assert_eq!(format_save_name(&max), "18446744073709551615.png");
    }
}
