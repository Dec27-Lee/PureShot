//! 更新检查：查询 GitHub Releases 最新版本并与当前版本比较。
//!
//! 只做「检查并提示」，不做自动下载安装。请求同步执行（`NSURLConnection`），
//! 由壳层放在后台线程调用；JSON 用手工提取，不引入序列化依赖。

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{
    NSHTTPURLResponse, NSMutableURLRequest, NSString, NSURLConnection, NSURLResponse, NSURL,
};

/// 仓库的 Releases 最新版接口。
const LATEST_RELEASE_API: &str = "https://api.github.com/repos/Dec27-Lee/PureShot/releases/latest";
/// 请求超时时间（秒）。
const REQUEST_TIMEOUT_SECONDS: f64 = 15.0;

/// 找到的新版本信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// 最新版本号（已去掉前缀 `v`）。
    pub latest: String,
    /// 发布页地址。
    pub url: String,
}

/// 当前编译版本（来自 Cargo.toml）。
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// 去掉版本号前缀 `v`/`V` 与两侧空白。
fn normalized_version(raw: &str) -> &str {
    raw.trim().trim_start_matches(['v', 'V']).trim()
}

/// 比较两个版本号：`latest` 是否比 `current` 新。
///
/// 逐段按数字比较，缺段视为 0；遇到非数字后缀（如 `-beta`）时忽略后缀，
/// 保证 `1.0.0-beta` 与 `1.0.0` 视为同版本。任一版本无法解析返回 `false`。
pub fn version_is_newer(latest: &str, current: &str) -> bool {
    let latest = normalized_version(latest);
    let current = normalized_version(current);
    if latest.is_empty() || current.is_empty() {
        return false;
    }
    let latest_parts = numeric_parts(latest);
    let current_parts = numeric_parts(current);
    if latest_parts.is_empty() || current_parts.is_empty() {
        return false;
    }
    let len = latest_parts.len().max(current_parts.len());
    for index in 0..len {
        let left = latest_parts.get(index).copied().unwrap_or(0);
        let right = current_parts.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    false
}

/// 把版本号拆成数字段；在第一段非法数字处停止。
fn numeric_parts(version: &str) -> Vec<u64> {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    core.split('.')
        .map_while(|part| part.parse::<u64>().ok())
        .collect()
}

/// 从 Releases JSON 中提取 `tag_name` 与 `html_url`。
///
/// 手工扫描而不用 JSON 库：只依赖两个固定字段，遇到畸形响应返回 `None`，
/// 不影响其他功能。`html_url` 缺失时用发布页根地址兜底。
pub fn parse_latest_release(body: &str) -> Option<UpdateInfo> {
    let tag = json_string_field(body, "tag_name")?;
    let latest = normalized_version(&tag).to_string();
    if latest.is_empty() {
        return None;
    }
    let url = json_string_field(body, "html_url")
        .unwrap_or_else(|| "https://github.com/Dec27-Lee/PureShot/releases".to_string());
    Some(UpdateInfo { latest, url })
}

/// 提取 `"key":"value"` 形式的字符串字段（简单转义还原）。
fn json_string_field(body: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{key}\"");
    let start = body.find(&pattern)? + pattern.len();
    let rest = body[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(value),
            '\\' => match chars.next()? {
                'n' => value.push('\n'),
                't' => value.push('\t'),
                'r' => value.push('\r'),
                other => value.push(other),
            },
            other => value.push(other),
        }
    }
    None
}

/// 查询最新版本；有新版本时返回 [`UpdateInfo`]，否则 `None`。
pub fn check_latest() -> Result<Option<UpdateInfo>, String> {
    let body = get(LATEST_RELEASE_API)?;
    let info =
        parse_latest_release(&body).ok_or_else(|| "更新检查响应中没有版本信息".to_string())?;
    if version_is_newer(&info.latest, current_version()) {
        Ok(Some(info))
    } else {
        Ok(None)
    }
}

/// 打开发布页；由壳层在用户确认后调用。
pub fn open_release_page(info: &UpdateInfo) {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(&info.url)) {
        objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// 同步 GET 文本内容；非 2xx 或网络失败返回错误说明。
#[allow(deprecated)] // sendSynchronousRequest 自 10.11 弃用，但无需 block2 即可同步使用。
fn get(url: &str) -> Result<String, String> {
    let url = NSURL::URLWithString(&NSString::from_str(url))
        .ok_or_else(|| "更新检查接口地址无效".to_string())?;
    let request = NSMutableURLRequest::requestWithURL(&url);
    request.setHTTPMethod(&NSString::from_str("GET"));
    request.setTimeoutInterval(REQUEST_TIMEOUT_SECONDS);
    // GitHub API 要求 User-Agent；缺省会返回 403。
    request.setValue_forHTTPHeaderField(
        Some(&NSString::from_str("PureShot-macOS")),
        &NSString::from_str("User-Agent"),
    );
    request.setValue_forHTTPHeaderField(
        Some(&NSString::from_str("application/vnd.github+json")),
        &NSString::from_str("Accept"),
    );

    let mut response: Option<Retained<NSURLResponse>> = None;
    let data = NSURLConnection::sendSynchronousRequest_returningResponse_error(
        &request,
        Some(&mut response),
    )
    .map_err(|error| format!("更新检查网络失败：{}", error.localizedDescription()))?;

    let status = response
        .as_deref()
        .and_then(|response| {
            // SAFETY: 只把同一对象指针转成 AnyObject，不改变所有权；downcast 会检查实际类。
            let object: &AnyObject =
                unsafe { &*(response as *const NSURLResponse).cast::<AnyObject>() };
            object.downcast_ref::<NSHTTPURLResponse>()
        })
        .map(NSHTTPURLResponse::statusCode)
        .ok_or_else(|| "更新检查未收到 HTTP 响应".to_string())?;
    if !(200..300).contains(&status) {
        return Err(format!("更新检查接口返回 HTTP {status}"));
    }
    Ok(String::from_utf8_lossy(&data.to_vec()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare_handles_patch_and_minor() {
        assert!(version_is_newer("v1.0.1", "1.0.0"));
        assert!(version_is_newer("1.1.0", "1.0.9"));
        assert!(version_is_newer("2.0", "1.9.9"));
        assert!(!version_is_newer("1.0.0", "1.0.0"));
        assert!(!version_is_newer("1.0", "1.0.0"));
        assert!(!version_is_newer("v0.9.9", "1.0.0"));
    }

    #[test]
    fn version_compare_ignores_prerelease_suffix() {
        assert!(!version_is_newer("1.0.0-beta.2", "1.0.0"));
        assert!(version_is_newer("1.0.1-rc1", "1.0.0"));
        // 无法解析的版本一律不判定为更新。
        assert!(!version_is_newer("nightly", "1.0.0"));
        assert!(!version_is_newer("", "1.0.0"));
    }

    #[test]
    fn release_json_yields_tag_and_url() {
        let body = r#"{"url":"https://api.github.com/x","tag_name":"v1.2.3","html_url":"https://github.com/Dec27-Lee/PureShot/releases/tag/v1.2.3","name":"1.2.3"}"#;
        let info = parse_latest_release(body).expect("应解析成功");
        assert_eq!(info.latest, "1.2.3");
        assert!(info.url.ends_with("/v1.2.3"));
    }

    #[test]
    fn release_json_without_tag_is_none() {
        assert!(parse_latest_release("{}").is_none());
        assert!(parse_latest_release(r#"{"html_url":"x"}"#).is_none());
        assert!(parse_latest_release(r#"{"tag_name":"""#).is_none());
    }

    #[test]
    fn release_json_falls_back_to_releases_page() {
        let info = parse_latest_release(r#"{"tag_name":"1.0.5"}"#).expect("应解析成功");
        assert_eq!(info.latest, "1.0.5");
        assert!(info.url.contains("/releases"));
    }
}
