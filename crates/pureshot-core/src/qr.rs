//! 二维码结果的中性数据类型与链接安全校验。

/// 单个二维码识别结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrDetection {
    pub text: String,
    pub is_url: bool,
}

/// 严格校验文本是否为可安全交给浏览器打开的 `http://` 或 `https://` 链接。
pub fn is_safe_http_url(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !host.starts_with('.') && host.contains('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_whitelist_rejects_dangerous_schemes() {
        assert!(is_safe_http_url("https://github.com/Dec27-Lee/PureShot"));
        assert!(is_safe_http_url("http://example.com/a?b=1"));
        assert!(!is_safe_http_url("file:///C:/Windows/System32/cmd.exe"));
        assert!(!is_safe_http_url("javascript:alert(1)"));
        assert!(!is_safe_http_url("ms-msdt:/id"));
        assert!(!is_safe_http_url("https://bad host/a"));
        assert!(!is_safe_http_url("https://localhost"));
        assert!(!is_safe_http_url("纯文本内容"));
    }
}
