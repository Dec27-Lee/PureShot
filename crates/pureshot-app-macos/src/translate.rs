//! macOS 翻译客户端（OpenAI 兼容 `chat/completions`）。
//!
//! 只实现 Windows 侧 AI 翻译协议中的 OpenAI 兼容分支：请求体为
//! `{"model", "temperature": 0, "messages": [...]}`，响应从
//! `choices[0].message.content` 取译文，同时兼容 `{"translation": "..."}`。
//! Ollama / Anthropic 原生协议暂不支持，需要时再按 Windows 的协议枚举扩展。
//!
//! 网络部分使用 `NSURLConnection` 的同步请求接口。`NSURLSession` 的
//! `dataTaskWithRequest:completionHandler:` 需要 `block2` 构造回调 block，而
//! `block2` 只是 `objc2-foundation` 的传递依赖，本 crate 按「不新增依赖」约束
//! 不能直接引用；`sendSynchronousRequest:returningResponse:error:` 虽自
//! macOS 10.11 起标记弃用，但仍是无需 block 的同步路径，故保留到依赖边界放开。
//!
//! 接口先冻结，等壳层菜单接入；在此之前模块内允许 `dead_code`，避免预留接口
//! 触发 workspace 的 `-D warnings`。网络调用会阻塞当前线程，接线时应放到后台线程。

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{
    NSData, NSHTTPURLResponse, NSMutableURLRequest, NSString, NSURLConnection, NSURLResponse, NSURL,
};

/// 请求超时时间（秒）。
const REQUEST_TIMEOUT_SECONDS: f64 = 30.0;

/// 目标语言为空时使用的默认译文语言。
const DEFAULT_TARGET_LANGUAGE: &str = "中文";

/// 翻译接口配置；字段与 Windows 侧 AI 翻译配置对应（协议固定为 OpenAI 兼容）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TranslateConfig {
    /// 接口地址：可填基础地址（自动补 `/chat/completions`）或完整端点。
    pub endpoint: String,
    /// Bearer API Key。
    pub api_key: String,
    /// 模型名，例如 `gpt-4o-mini`。
    pub model: String,
    /// 目标语言，写入系统提示词；为空时回退为 [`DEFAULT_TARGET_LANGUAGE`]。
    pub target_language: String,
}

/// macOS 翻译错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslateError {
    /// 接口地址不是 http(s) 或 API Key 为空。
    InvalidConfig,
    /// 服务返回非 2xx 状态码，内容为状态码文本。
    Http(String),
    /// 网络层失败（DNS、TLS、超时等），内容为 `NSError` 的本地化描述。
    Network(String),
    /// 响应不是合法 JSON，或缺少可识别的译文字段。
    Parse(String),
    /// 响应合法但没有译文（空字符串或纯空白）。
    Empty,
}

impl std::fmt::Display for TranslateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfig => write!(f, "翻译配置无效：请填写 http(s) 接口地址和 API Key"),
            Self::Http(status) => write!(f, "翻译接口返回 HTTP {status}"),
            Self::Network(message) => write!(f, "翻译网络请求失败：{message}"),
            Self::Parse(message) => write!(f, "翻译响应解析失败：{message}"),
            Self::Empty => write!(f, "翻译结果为空"),
        }
    }
}

impl std::error::Error for TranslateError {}

/// 构造 OpenAI 兼容的翻译请求体。
///
/// 系统提示固定为「把用户提供的文本翻译为 {target_language}，只输出译文」，
/// 用户消息为原文，`temperature` 固定 0。JSON 手工转义，不引入 serde。
pub fn build_request_body(text: &str, config: &TranslateConfig) -> String {
    let target = config.target_language.trim();
    let target = if target.is_empty() {
        DEFAULT_TARGET_LANGUAGE
    } else {
        target
    };
    let system = format!("把用户提供的文本翻译为 {target}，只输出译文");
    format!(
        r#"{{"model":"{}","temperature":0,"messages":[{{"role":"system","content":"{}"}},{{"role":"user","content":"{}"}}]}}"#,
        escape_json(config.model.trim()),
        escape_json(&system),
        escape_json(text),
    )
}

/// 从响应体中提取译文。
///
/// 优先读取 `choices[0].message.content`（字符串或 `[{"text": ...}]` 数组），
/// 其次读取顶层 `translation`。响应为空返回 [`TranslateError::Empty`]；
/// 非法 JSON 或缺少译文字段返回 [`TranslateError::Parse`]；空白译文返回
/// [`TranslateError::Empty`]。
pub fn parse_response(body: &str) -> Result<String, TranslateError> {
    if body.trim().is_empty() {
        return Err(TranslateError::Empty);
    }
    let value = JsonParser::parse_document(body)
        .ok_or_else(|| TranslateError::Parse("响应不是合法 JSON".to_string()))?;
    let content = value
        .get("choices")
        .and_then(JsonValue::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(content_text)
        .or_else(|| {
            value
                .get("translation")
                .and_then(JsonValue::as_str)
                .map(ToOwned::to_owned)
        });
    match content {
        Some(text) if !text.trim().is_empty() => Ok(text),
        Some(_) => Err(TranslateError::Empty),
        None => Err(TranslateError::Parse(
            "响应中缺少 choices[0].message.content 或 translation 字段".to_string(),
        )),
    }
}

/// 翻译一段文本；网络调用同步阻塞当前线程。
///
/// `endpoint` 必须以 `http://` 或 `https://` 开头，`api_key` 不能为空，
/// 否则直接返回 [`TranslateError::InvalidConfig`] 而不发起请求。非 2xx 状态码
/// 返回 [`TranslateError::Http`]，网络失败返回 [`TranslateError::Network`]。
pub fn translate(text: &str, config: &TranslateConfig) -> Result<String, TranslateError> {
    let endpoint = config.endpoint.trim();
    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        return Err(TranslateError::InvalidConfig);
    }
    let api_key = config.api_key.trim();
    if api_key.is_empty() {
        return Err(TranslateError::InvalidConfig);
    }

    let body = build_request_body(text, config);
    let endpoint = normalize_endpoint(endpoint);
    let (status, response_body) = post_json(&endpoint, api_key, &body)?;
    if !(200..300).contains(&status) {
        return Err(TranslateError::Http(status.to_string()));
    }
    parse_response(&response_body)
}

/// 从 config.toml 文本中读取翻译配置。
///
/// 配置文件与 Windows 共用扁平 `key = "value"` 格式，这里只做逐行扫描，
/// 不引入 TOML 依赖；同名键在分节中重复时以最后一行为准（当前配置无分节）。
pub fn config_from_toml(contents: &str) -> TranslateConfig {
    let mut config = TranslateConfig::default();
    for line in contents.lines() {
        let line = line.trim();
        // 跳过空行与注释，避免把注释里的等号当成键值。
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = pureshot_ui::config::unescape_toml(value);
        match key.trim() {
            "translate_endpoint" => config.endpoint = value,
            "translate_api_key" => config.api_key = value,
            "translate_model" => config.model = value,
            "translate_target_lang" => config.target_language = target_language_label(&value),
            _ => {}
        }
    }
    config
}

/// 把配置里的目标语言代码转成提示词里的语言名；`auto` 按中文处理。
fn target_language_label(raw: &str) -> String {
    match raw.trim() {
        "" | "auto" | "zh" | "zh-CN" | "zh-Hans" => "中文".to_string(),
        "en" => "英文".to_string(),
        "ja" => "日文".to_string(),
        "ko" => "韩文".to_string(),
        other => other.to_string(),
    }
}

/// 与 Windows 侧一致：未指向具体端点时补全 `chat/completions` 路径。
fn normalize_endpoint(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with("/chat/completions")
        || lower.ends_with("/completions")
        || lower.ends_with("/responses")
    {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

/// 用 `NSURLConnection` 同步发送 JSON POST，返回状态码与响应文本。
#[allow(deprecated)] // sendSynchronousRequest 自 macOS 10.11 起弃用，但无需 block2 即可同步使用。
fn post_json(endpoint: &str, api_key: &str, body: &str) -> Result<(isize, String), TranslateError> {
    let url =
        NSURL::URLWithString(&NSString::from_str(endpoint)).ok_or(TranslateError::InvalidConfig)?;
    let request = NSMutableURLRequest::requestWithURL(&url);
    request.setHTTPMethod(&NSString::from_str("POST"));
    request.setTimeoutInterval(REQUEST_TIMEOUT_SECONDS);
    request.setValue_forHTTPHeaderField(
        Some(&NSString::from_str(&format!("Bearer {api_key}"))),
        &NSString::from_str("Authorization"),
    );
    request.setValue_forHTTPHeaderField(
        Some(&NSString::from_str("application/json")),
        &NSString::from_str("Content-Type"),
    );
    request.setHTTPBody(Some(&NSData::with_bytes(body.as_bytes())));

    let mut response: Option<Retained<NSURLResponse>> = None;
    let data = NSURLConnection::sendSynchronousRequest_returningResponse_error(
        &request,
        Some(&mut response),
    )
    .map_err(|error| TranslateError::Network(error.localizedDescription().to_string()))?;

    let status = response
        .as_deref()
        .and_then(|response| {
            // SAFETY: 只把同一对象指针转成 AnyObject，不改变所有权；downcast_ref 会检查实际类。
            let object: &AnyObject =
                unsafe { &*(response as *const NSURLResponse).cast::<AnyObject>() };
            object.downcast_ref::<NSHTTPURLResponse>()
        })
        .map(NSHTTPURLResponse::statusCode)
        .ok_or_else(|| TranslateError::Network("未收到 HTTP 响应".to_string()))?;

    Ok((status, String::from_utf8_lossy(&data.to_vec()).into_owned()))
}

/// 把字符串转义为 JSON 字符串内容（不含两侧引号）。
fn escape_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// 从 `content` 值中取文本：支持字符串和 OpenAI 内容分片数组。
fn content_text(value: &JsonValue) -> Option<String> {
    match value {
        JsonValue::String(text) => Some(text.clone()),
        JsonValue::Array(parts) => {
            let mut joined = String::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(JsonValue::as_str) {
                    if !joined.is_empty() {
                        joined.push('\n');
                    }
                    joined.push_str(text);
                }
            }
            Some(joined)
        }
        _ => None,
    }
}

// ---------- 轻量零依赖 JSON 解析器（仅用于解析翻译响应） ----------

/// 解析响应所需的最小 JSON 值模型；数字和布尔只保留类型，不保留内容。
enum JsonValue {
    Null,
    Bool,
    Number,
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(entries) => entries
                .iter()
                .find(|(name, _)| name.as_str() == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text.as_str()),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            bytes: source.as_bytes(),
            pos: 0,
        }
    }

    /// 解析完整文档；尾随非空白内容视为畸形 JSON。
    fn parse_document(source: &'a str) -> Option<JsonValue> {
        let mut parser = Self::new(source);
        let value = parser.parse_value()?;
        parser.skip_whitespace();
        (parser.pos == parser.bytes.len()).then_some(value)
    }

    fn skip_whitespace(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_whitespace();
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Option<JsonValue> {
        match self.peek()? {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.consume_literal(b"true").then_some(JsonValue::Bool),
            b'f' => self.consume_literal(b"false").then_some(JsonValue::Bool),
            b'n' => self.consume_literal(b"null").then_some(JsonValue::Null),
            b'-' | b'0'..=b'9' => {
                self.consume_number();
                Some(JsonValue::Number)
            }
            _ => None,
        }
    }

    fn parse_object(&mut self) -> Option<JsonValue> {
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(JsonValue::Object(entries));
        }
        loop {
            if self.peek() != Some(b'"') {
                return None;
            }
            let key = self.parse_string()?;
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            let value = self.parse_value()?;
            entries.push((key, value));
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(JsonValue::Object(entries));
                }
                _ => return None,
            }
        }
    }

    fn parse_array(&mut self) -> Option<JsonValue> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(JsonValue::Array(items));
                }
                _ => return None,
            }
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if byte == b'"' {
                self.pos += 1;
                return Some(out);
            }
            if byte == b'\\' {
                self.pos += 1;
                let escape = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match escape {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.read_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.bytes[self.pos..].starts_with(b"\\u")
                        {
                            self.pos += 2;
                            let low = self.read_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                }
                            }
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    other => out.push(other as char),
                }
            } else {
                // 非 ASCII 字符按 UTF-8 解码后整字符推进。
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        None
    }

    fn read_hex4(&mut self) -> Option<u16> {
        let slice = self.bytes.get(self.pos..self.pos + 4)?;
        let text = std::str::from_utf8(slice).ok()?;
        let value = u16::from_str_radix(text, 16).ok()?;
        self.pos += 4;
        Some(value)
    }

    fn consume_literal(&mut self, literal: &[u8]) -> bool {
        if self.bytes.get(self.pos..self.pos + literal.len()) == Some(literal) {
            self.pos += literal.len();
            true
        } else {
            false
        }
    }

    fn consume_number(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'-' | b'+' | b'0'..=b'9' | b'.' | b'e' | b'E'
            )
        {
            self.pos += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(target_language: &str) -> TranslateConfig {
        TranslateConfig {
            endpoint: "https://api.example.com/v1".into(),
            api_key: "sk-test".into(),
            model: "test-model".into(),
            target_language: target_language.into(),
        }
    }

    #[test]
    fn escapes_quotes_newlines_and_backslashes() {
        assert_eq!(
            escape_json("他说\"你好\"\n第二行\\结束\t"),
            "他说\\\"你好\\\"\\n第二行\\\\结束\\t"
        );
    }

    #[test]
    fn request_body_carries_target_language_and_source_text() {
        let body = build_request_body("第一行\n第二行", &config("英文"));
        assert!(body.contains(r#""model":"test-model""#));
        assert!(body.contains(r#""temperature":0"#));
        assert!(body.contains(r#""role":"system""#));
        assert!(body.contains("把用户提供的文本翻译为 英文，只输出译文"));
        assert!(body.contains("第一行\\n第二行"));
        // 原文换行必须转义，请求体本身不能出现裸换行。
        assert!(!body.contains('\n'));
    }

    #[test]
    fn request_body_escapes_source_quotes() {
        let body = build_request_body("say \"hi\"", &config("中文"));
        assert!(body.contains(r#"say \"hi\""#));
    }

    #[test]
    fn empty_target_language_falls_back_to_chinese() {
        let body = build_request_body("hello", &config("  "));
        assert!(body.contains("把用户提供的文本翻译为 中文，只输出译文"));
    }

    #[test]
    fn normalizes_openai_endpoint() {
        assert_eq!(
            normalize_endpoint("https://api.example.com"),
            "https://api.example.com/chat/completions"
        );
        assert_eq!(
            normalize_endpoint("https://api.example.com/v1/"),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            normalize_endpoint("https://api.example.com/v1/chat/completions"),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(normalize_endpoint("  "), "");
    }

    #[test]
    fn parses_openai_content_with_escapes() {
        let body = r#"{"choices":[{"message":{"reasoning_content":"think","content":"第一行\n\u4e2d\u6587\uD83D\uDE00 \"引用\""}}]}"#;
        assert_eq!(
            parse_response(body).unwrap(),
            "第一行\n中文😀 \"引用\"".to_string()
        );
    }

    #[test]
    fn parses_translation_field() {
        assert_eq!(
            parse_response(r#"{"translation":"Bonjour"}"#).unwrap(),
            "Bonjour".to_string()
        );
    }

    #[test]
    fn parses_content_array_text_parts() {
        let body = r#"{"choices":[{"message":{"content":[{"type":"text","text":"Hello"},{"type":"text","text":"World"}]}}]}"#;
        assert_eq!(parse_response(body).unwrap(), "Hello\nWorld".to_string());
    }

    #[test]
    fn empty_translation_is_error() {
        assert_eq!(
            parse_response(r#"{"choices":[{"message":{"content":"  \n "}}]}"#),
            Err(TranslateError::Empty)
        );
        assert_eq!(
            parse_response(r#"{"translation":""}"#),
            Err(TranslateError::Empty)
        );
        assert_eq!(parse_response("   "), Err(TranslateError::Empty));
    }

    #[test]
    fn malformed_or_missing_content_is_parse_error() {
        assert!(matches!(
            parse_response("not json"),
            Err(TranslateError::Parse(_))
        ));
        assert!(matches!(
            parse_response(r#"{"choices": [}"#),
            Err(TranslateError::Parse(_))
        ));
        assert!(matches!(
            parse_response(r#"{"choices":[]}"#),
            Err(TranslateError::Parse(_))
        ));
        assert!(matches!(
            parse_response(r#"{"translation":"hi"} trailing"#),
            Err(TranslateError::Parse(_))
        ));
    }

    #[test]
    fn rejects_invalid_config_before_network() {
        let mut cfg = config("英文");
        cfg.endpoint = "ftp://example.com".into();
        assert_eq!(translate("hello", &cfg), Err(TranslateError::InvalidConfig));
        cfg.endpoint = "https://example.com".into();
        cfg.api_key = "  ".into();
        assert_eq!(translate("hello", &cfg), Err(TranslateError::InvalidConfig));
    }
}
