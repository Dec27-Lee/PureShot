//! macOS 本地文字识别（Vision）。
//!
//! 使用 `VNRecognizeTextRequest` 的 accurate 级别做同步识别：调用
//! `VNImageRequestHandler::performRequests:error:` 后直接读取结果，不依赖
//! `block2` / `dispatch2`，也不引入任何新依赖。接口先冻结，等壳层菜单接入；
//! 在此之前模块内允许 `dead_code`，避免预留接口触发 workspace 的 `-D warnings`。

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::AnyThread;
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSArray, NSDictionary, NSString};
use objc2_vision::{
    VNImageOption, VNImageRequestHandler, VNRecognizeTextRequest, VNRequest,
    VNRequestTextRecognitionLevel,
};

/// 调用方未指定语言时使用的默认识别语言。
const DEFAULT_LANGUAGES: &[&str] = &["zh-Hans", "en-US"];

/// 判定两个 observation 属于同一行的归一化 y 容差。
///
/// Vision 的 `boundingBox` 原点在左下角，坐标按图像尺寸归一化；同一行文字由
/// Vision 合并为一条 observation 时 y 基本一致，这里留出极小的浮点/版面抖动余量。
const SAME_LINE_Y_TOLERANCE: f64 = 0.003;

/// macOS 本地 OCR 错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcrError {
    /// 当前系统没有注册 Vision 的文字识别类（例如过旧的系统版本）。
    VisionUnavailable,
    /// Vision 调度或执行请求失败，内容为 `NSError` 的本地化描述。
    RequestFailed(String),
    /// 请求成功但没有识别到任何文字。
    EmptyResult,
}

impl std::fmt::Display for OcrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VisionUnavailable => write!(f, "当前系统不支持 Vision 文字识别"),
            Self::RequestFailed(message) => write!(f, "Vision 文字识别失败：{message}"),
            Self::EmptyResult => write!(f, "未识别到文字"),
        }
    }
}

impl std::error::Error for OcrError {}

/// 识别 `CGImage` 中的文字。
///
/// `languages` 为 Vision 的语言标识（如 `zh-Hans`、`en-US`），顺序即识别优先级；
/// 传空列表时使用 [`DEFAULT_LANGUAGES`]。返回值按版面从上到下、从左到右拼接，
/// 行间用 `\n`；没有结果时返回 [`OcrError::EmptyResult`]。
pub fn recognize(image: &CGImage, languages: &[&str]) -> Result<String, OcrError> {
    // 旧系统可能没有 Vision 的文字识别类；先做存在性检查，避免消息发送到空类。
    if AnyClass::get(c"VNImageRequestHandler").is_none()
        || AnyClass::get(c"VNRecognizeTextRequest").is_none()
    {
        return Err(OcrError::VisionUnavailable);
    }

    let languages = if languages.is_empty() {
        DEFAULT_LANGUAGES
    } else {
        languages
    };
    let language_strings: Vec<Retained<NSString>> = languages
        .iter()
        .map(|language| NSString::from_str(language))
        .collect();
    let recognition_languages = NSArray::from_retained_slice(&language_strings);

    // init 会执行 VNRequest 的初始化逻辑，按绑定要求放在 unsafe 中；不传 completion handler。
    let request = unsafe { VNRecognizeTextRequest::init(VNRecognizeTextRequest::alloc()) };
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    request.setUsesLanguageCorrection(true);
    request.setRecognitionLanguages(&recognition_languages);

    // performRequests:error: 只需要 VNRequest 数组，这里把具体请求向上转成基类引用。
    let request_ref: &VNRequest = &request;
    let requests = NSArray::from_slice(&[request_ref]);
    // 不提供任何辅助信息，传空字典即可。
    let options: Retained<NSDictionary<VNImageOption, AnyObject>> =
        NSDictionary::from_slices::<VNImageOption>(&[], &[]);

    unsafe {
        let handler = VNImageRequestHandler::initWithCGImage_options(
            VNImageRequestHandler::alloc(),
            image,
            &options,
        );
        // performRequests:error: 是同步接口，返回时结果已经写回 request.results。
        handler
            .performRequests_error(&requests)
            .map_err(|error| OcrError::RequestFailed(error.localizedDescription().to_string()))?;
    }

    let Some(observations) = request.results() else {
        return Err(OcrError::EmptyResult);
    };

    let mut boxes = Vec::with_capacity(observations.len());
    for observation in observations.iter() {
        // 每个 observation 取置信度最高的候选文本；没有候选时跳过。
        let candidates = observation.topCandidates(1);
        let Some(candidate) = candidates.iter().next() else {
            continue;
        };
        // boundingBox 坐标归一化且原点在左下角，y 越大越靠上。
        let bounding_box = unsafe { observation.boundingBox() };
        boxes.push((
            bounding_box.origin.x,
            bounding_box.origin.y,
            candidate.string().to_string(),
        ));
    }

    let text = join_boxes(boxes);
    if text.trim().is_empty() {
        Err(OcrError::EmptyResult)
    } else {
        Ok(text)
    }
}

/// 把 `(x, y, text)` 形式的识别结果按版面顺序拼成文本。
///
/// `x` / `y` 为 Vision `boundingBox` 的原点（归一化坐标，原点在左下角）：
/// 先按 y 从大到小（从上到下）、同一行内按 x 从小到大（从左到右）排序；
/// 与上一行 y 相差不超过 [`SAME_LINE_Y_TOLERANCE`] 的 observation 视为同一行，
/// 行内直接拼接文字，行间用 `\n`。空输入返回空字符串，不 panic。
fn join_boxes(mut boxes: Vec<(f64, f64, String)>) -> String {
    // total_cmp 对 NaN 也有确定顺序，避免 partial_cmp 返回 None 时的分支。
    // 先按 y 从大到小分组：Vision 原点在左下，y 越大越靠上。
    boxes.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut rows: Vec<Vec<(f64, f64, String)>> = Vec::new();
    for item in boxes {
        match rows.last_mut() {
            // 与行首比较，避免逐个元素累计漂移。
            Some(row) if row[0].1 - item.1 <= SAME_LINE_Y_TOLERANCE => row.push(item),
            _ => rows.push(vec![item]),
        }
    }

    // 同一行内按 x 从小到大拼接，保证从左到右的阅读顺序。
    let mut lines = Vec::with_capacity(rows.len());
    for mut row in rows {
        row.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut line = String::new();
        for (_, _, text) in row {
            line.push_str(&text);
        }
        lines.push(line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_rows_from_top_to_bottom() {
        let boxes = vec![
            (0.1, 0.2, "第二行".to_string()),
            (0.1, 0.8, "第一行".to_string()),
        ];
        assert_eq!(join_boxes(boxes), "第一行\n第二行");
    }

    #[test]
    fn joins_same_row_from_left_to_right() {
        // y 有极小差异，仍应视为同一行并按 x 排序。
        let boxes = vec![(0.6, 0.501, "右".to_string()), (0.1, 0.5, "左".to_string())];
        assert_eq!(join_boxes(boxes), "左右");
    }

    #[test]
    fn empty_boxes_produce_empty_text() {
        assert_eq!(join_boxes(Vec::new()), "");
    }
}
