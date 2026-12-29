//! OCR 文本整理纯函数：换行合并与全角/半角标点转换。
//!
//! 语义固定如下（修改需同步更新测试）：
//! - [`OcrFormatting::Keep`]：原样保留换行与空白。
//! - [`OcrFormatting::JoinLines`]：仅空白的行作为段落分隔；段落内相邻非空行合并，
//!   当前行末字符与下一行首字符均为 ASCII 字母/数字时用一个空格连接，否则直接连接
//!   （中文与英文、中文与中文之间不加空格）；段落之间统一保留 `\n\n`；每行去掉首尾空白；
//!   空文本返回空串。
//! - [`OcrPunctuation::Keep`]：不转换标点。
//! - [`OcrPunctuation::Halfwidth`]：全角标点转半角：
//!   `，→,`、`。→.`、`、→,`、`！→!`、`？→?`、`；→;`、`：→:`、`（→(`、`）→)`、
//!   `【→[`、`】→]`、`［→[`、`］→]`、`｛→{`、`｝→}`、`“`/`”→"`、`‘`/`’→'`；
//!   同时转换全角 ASCII 标点变体（`～－＋＝％＆＊／＼＜＞＃＠｜＿`）。
//!   省略号（`…`）与破折号（`—`）保持不变；全角数字与全角字母不转换；
//!   ASCII 数字/字母/URL 不受影响。
//! - [`OcrPunctuation::Fullwidth`]：ASCII 句读标点
//!   `, . ! ? ; : ( ) [ ] { }` 转全角（`，。！？；：（）【】｛｝`），
//!   但位于两个 ASCII 字母/数字之间时（如 `3.14`、`example.com`、`1,000`、带 `/` 的路径）
//!   不转换；`./`、`../`、`/.env`、`http://`、`C:\`、`::` 等 URL/路径上下文中的点与冒号不转换；
//!   引号不转换；已有中文与数字不受影响。
//! - [`format_ocr_text`] 先按 `formatting` 整理换行，再按 `punctuation` 转换标点；
//!   空文本返回空串。

/// OCR 文本换行处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcrFormatting {
    /// 保留原始换行与空白（默认）。
    #[default]
    Keep,
    /// 将段落内相邻行合并为一行，段落之间保留空行。
    JoinLines,
}

impl OcrFormatting {
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "join_lines" => Self::JoinLines,
            _ => Self::Keep,
        }
    }

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::JoinLines => "join_lines",
        }
    }
}

/// OCR 文本标点处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OcrPunctuation {
    /// 不转换标点（默认）。
    #[default]
    Keep,
    /// 全角标点转半角。
    Halfwidth,
    /// ASCII 句读标点转全角。
    Fullwidth,
}

impl OcrPunctuation {
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "halfwidth" => Self::Halfwidth,
            "fullwidth" => Self::Fullwidth,
            _ => Self::Keep,
        }
    }

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Halfwidth => "halfwidth",
            Self::Fullwidth => "fullwidth",
        }
    }
}

/// 先按 `formatting` 整理换行，再按 `punctuation` 转换标点；空文本返回空串。
pub fn format_ocr_text(
    text: &str,
    formatting: OcrFormatting,
    punctuation: OcrPunctuation,
) -> String {
    if text.is_empty() {
        return String::new();
    }
    let formatted = match formatting {
        OcrFormatting::Keep => text.to_string(),
        OcrFormatting::JoinLines => join_lines(text),
    };
    apply_punctuation(&formatted, punctuation)
}

fn join_lines(text: &str) -> String {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            continue;
        }

        if current.is_empty() {
            current.push_str(line);
        } else {
            let prev_last = current.chars().last();
            let next_first = line.chars().next();
            let both_ascii_alnum = matches!(prev_last, Some(c) if c.is_ascii_alphanumeric())
                && matches!(next_first, Some(c) if c.is_ascii_alphanumeric());
            if both_ascii_alnum {
                current.push(' ');
            }
            current.push_str(line);
        }
    }

    if !current.is_empty() {
        paragraphs.push(current);
    }
    paragraphs.join("\n\n")
}

fn apply_punctuation(text: &str, punctuation: OcrPunctuation) -> String {
    match punctuation {
        OcrPunctuation::Keep => text.to_string(),
        OcrPunctuation::Halfwidth => text.chars().map(to_halfwidth).collect(),
        OcrPunctuation::Fullwidth => {
            let chars: Vec<char> = text.chars().collect();
            let protected = url_path_token_mask(&chars);
            let mut out = String::with_capacity(text.len());
            for (i, &ch) in chars.iter().enumerate() {
                let prev = i.checked_sub(1).map(|j| chars[j]);
                let next = chars.get(i + 1).copied();
                if !protected[i] && should_convert_to_fullwidth(ch, prev, next) {
                    out.push(to_fullwidth(ch));
                } else {
                    out.push(ch);
                }
            }
            out
        }
    }
}

/// 标记 URL / 文件路径所在的 ASCII 连续片段，整段不参与全角标点转换。
fn url_path_token_mask(chars: &[char]) -> Vec<bool> {
    let mut protected = vec![false; chars.len()];
    let mut start = 0;
    while start < chars.len() {
        if !is_ascii_token_char(chars[start]) {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        while end < chars.len() && is_ascii_token_char(chars[end]) {
            end += 1;
        }
        if token_looks_like_url_or_path(&chars[start..end]) {
            for flag in &mut protected[start..end] {
                *flag = true;
            }
        }
        start = end;
    }
    protected
}

fn is_ascii_token_char(ch: char) -> bool {
    ch.is_ascii() && !ch.is_whitespace()
}

fn token_looks_like_url_or_path(token: &[char]) -> bool {
    if token.iter().any(|&c| c == '/' || c == '\\') {
        return true;
    }
    // 形如 `example.com`、`image_(1).png` 的域名/文件名：点号前有字母数字且点后紧跟字母。
    let mut seen_alnum = false;
    for (i, &c) in token.iter().enumerate() {
        if c == '.' {
            let next_is_alpha = token.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic());
            if seen_alnum && next_is_alpha {
                return true;
            }
        } else if c.is_ascii_alphanumeric() {
            seen_alnum = true;
        }
    }
    if token.len() < 4 {
        return false;
    }
    let head: String = token[..4].iter().collect();
    head.eq_ignore_ascii_case("www.")
}

fn to_halfwidth(ch: char) -> char {
    match ch {
        '，' => ',',
        '。' => '.',
        '、' => ',',
        '！' => '!',
        '？' => '?',
        '；' => ';',
        '：' => ':',
        '（' => '(',
        '）' => ')',
        '【' => '[',
        '】' => ']',
        '［' => '[',
        '］' => ']',
        '｛' => '{',
        '｝' => '}',
        '“' | '”' => '"',
        '‘' | '’' => '\'',
        '～' => '~',
        '－' => '-',
        '＋' => '+',
        '＝' => '=',
        '％' => '%',
        '＆' => '&',
        '＊' => '*',
        '／' => '/',
        '＼' => '\\',
        '＜' => '<',
        '＞' => '>',
        '＃' => '#',
        '＠' => '@',
        '｜' => '|',
        '＿' => '_',
        _ => ch,
    }
}

fn to_fullwidth(ch: char) -> char {
    match ch {
        ',' => '，',
        '.' => '。',
        '!' => '！',
        '?' => '？',
        ';' => '；',
        ':' => '：',
        '(' => '（',
        ')' => '）',
        '[' => '【',
        ']' => '】',
        '{' => '｛',
        '}' => '｝',
        _ => ch,
    }
}

fn should_convert_to_fullwidth(ch: char, prev: Option<char>, next: Option<char>) -> bool {
    if !matches!(
        ch,
        ',' | '.' | '!' | '?' | ';' | ':' | '(' | ')' | '[' | ']' | '{' | '}'
    ) {
        return false;
    }

    let prev_is_alnum = prev.is_some_and(|c| c.is_ascii_alphanumeric());
    let next_is_alnum = next.is_some_and(|c| c.is_ascii_alphanumeric());
    // 夹在 ASCII 字母/数字之间（3.14、example.com、1,000、foo:bar 等）不转换。
    if prev_is_alnum && next_is_alnum {
        return false;
    }

    match ch {
        '.' => {
            // 相对路径、路径分隔符、隐藏文件与连续点号（省略号）保持原样。
            if matches!(next, Some('/' | '\\' | '.')) || matches!(prev, Some('/' | '\\')) {
                return false;
            }
            if next_is_alnum && matches!(prev, None | Some(' ' | '\t' | '\n' | '\r')) {
                return false;
            }
        }
        ':' => {
            // URL scheme（http://）、IPv6（::1）与 Windows 盘符（C:\）保持原样。
            if matches!(next, Some('/' | '\\' | ':')) || matches!(prev, Some(':')) {
                return false;
            }
        }
        _ => {}
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_and_unknown_falls_back_to_keep() {
        for formatting in [OcrFormatting::Keep, OcrFormatting::JoinLines] {
            assert_eq!(OcrFormatting::from_key(formatting.as_key()), formatting);
        }
        assert_eq!(
            OcrFormatting::from_key(" JOIN_LINES "),
            OcrFormatting::JoinLines
        );
        assert_eq!(OcrFormatting::from_key("bogus"), OcrFormatting::Keep);
        assert_eq!(OcrFormatting::from_key(""), OcrFormatting::Keep);
        assert_eq!(OcrFormatting::default(), OcrFormatting::Keep);

        for punctuation in [
            OcrPunctuation::Keep,
            OcrPunctuation::Halfwidth,
            OcrPunctuation::Fullwidth,
        ] {
            assert_eq!(OcrPunctuation::from_key(punctuation.as_key()), punctuation);
        }
        assert_eq!(
            OcrPunctuation::from_key(" FullWidth "),
            OcrPunctuation::Fullwidth
        );
        assert_eq!(OcrPunctuation::from_key("bogus"), OcrPunctuation::Keep);
        assert_eq!(OcrPunctuation::from_key(""), OcrPunctuation::Keep);
        assert_eq!(OcrPunctuation::default(), OcrPunctuation::Keep);
    }

    #[test]
    fn default_keep_preserves_text_verbatim() {
        let raw = "  第一行，保留空白  \n\nHello, world.\n  indented\t ";
        assert_eq!(
            format_ocr_text(raw, OcrFormatting::Keep, OcrPunctuation::Keep),
            raw
        );
        assert_eq!(
            format_ocr_text("", OcrFormatting::Keep, OcrPunctuation::Keep),
            ""
        );
        assert_eq!(
            format_ocr_text("   \n\t", OcrFormatting::Keep, OcrPunctuation::Keep),
            "   \n\t"
        );
    }

    #[test]
    fn join_lines_merges_mixed_chinese_and_english() {
        let join = |s: &str| format_ocr_text(s, OcrFormatting::JoinLines, OcrPunctuation::Keep);
        assert_eq!(join("Hello\nworld"), "Hello world");
        assert_eq!(join("Hello\n世界"), "Hello世界");
        assert_eq!(join("你好\nworld"), "你好world");
        assert_eq!(join("你好\n世界"), "你好世界");
        assert_eq!(join("123\n456"), "123 456");
        assert_eq!(join("  Hello  \n\tworld  "), "Hello world");
        assert_eq!(join("第一行\r\n第二行"), "第一行第二行");
    }

    #[test]
    fn join_lines_preserves_paragraphs() {
        let text = "第一段第一行\n第一段第二行\n\n  \n第二段 Alpha\nBeta\n\n";
        assert_eq!(
            format_ocr_text(text, OcrFormatting::JoinLines, OcrPunctuation::Keep),
            "第一段第一行第一段第二行\n\n第二段 Alpha Beta"
        );
        // 段落之间无论多少个空行都只保留一个 \n\n，首尾空行去掉。
        assert_eq!(
            format_ocr_text(
                "\n\nA\n\n\n\nB\n\n",
                OcrFormatting::JoinLines,
                OcrPunctuation::Keep
            ),
            "A\n\nB"
        );
    }

    #[test]
    fn join_lines_returns_empty_for_blank_text() {
        assert_eq!(
            format_ocr_text("", OcrFormatting::JoinLines, OcrPunctuation::Keep),
            ""
        );
        assert_eq!(
            format_ocr_text("   \n\n\t ", OcrFormatting::JoinLines, OcrPunctuation::Keep),
            ""
        );
    }

    #[test]
    fn halfwidth_converts_fullwidth_punctuation() {
        assert_eq!(
            format_ocr_text(
                "你好，世界！这是（测试）：【标题】｛值｝、a；b？“引号”‘单引号’。",
                OcrFormatting::Keep,
                OcrPunctuation::Halfwidth
            ),
            "你好,世界!这是(测试):[标题]{值},a;b?\"引号\"'单引号'."
        );
        assert_eq!(
            format_ocr_text(
                "数字 3.14，网址 https://example.com/a?b=1",
                OcrFormatting::Keep,
                OcrPunctuation::Halfwidth
            ),
            "数字 3.14,网址 https://example.com/a?b=1"
        );
        // 省略号与破折号保持原样，全角数字/字母不转换。
        assert_eq!(
            format_ocr_text(
                "等等……——１２ＡＢ",
                OcrFormatting::Keep,
                OcrPunctuation::Halfwidth
            ),
            "等等……——１２ＡＢ"
        );
    }

    #[test]
    fn fullwidth_converts_ascii_sentence_punctuation() {
        assert_eq!(
            format_ocr_text("你好,世界!", OcrFormatting::Keep, OcrPunctuation::Fullwidth),
            "你好，世界！"
        );
        assert_eq!(
            format_ocr_text(
                "这是(测试)[标题]{值};结束:行?",
                OcrFormatting::Keep,
                OcrPunctuation::Fullwidth
            ),
            "这是（测试）【标题】｛值｝；结束：行？"
        );
    }

    #[test]
    fn fullwidth_protects_urls_numbers_paths_and_quotes() {
        let samples = [
            "3.14",
            "1,000",
            "example.com",
            "image_(1).png",
            "https://example.com/a?b=1&c=2",
            "https://example.com/image_(1).png",
            "www.example.com/a",
            "http://127.0.0.1:8080/list",
            "http://[::1]:8080/",
            "C:\\Users\\a\\b.txt",
            "foo/bar/baz.rs",
            "./relative/path.toml",
            "../parent/file.txt",
            ".gitignore",
            "say \"hi\" and 'ok'",
            "已有中文，保持不变！１２３",
        ];
        for sample in samples {
            assert_eq!(
                format_ocr_text(sample, OcrFormatting::Keep, OcrPunctuation::Fullwidth),
                sample,
                "不应改动: {sample}"
            );
        }
        // 句末标点仍应转换。
        assert_eq!(
            format_ocr_text(
                "Hello, world.",
                OcrFormatting::Keep,
                OcrPunctuation::Fullwidth
            ),
            "Hello， world。"
        );
    }

    #[test]
    fn formatting_runs_before_punctuation() {
        assert_eq!(
            format_ocr_text(
                "Hello\nworld,你好\nagain!",
                OcrFormatting::JoinLines,
                OcrPunctuation::Fullwidth
            ),
            "Hello world，你好again！"
        );
        assert_eq!(
            format_ocr_text(
                "第一行，\n第二行！",
                OcrFormatting::JoinLines,
                OcrPunctuation::Halfwidth
            ),
            "第一行,第二行!"
        );
    }
}
