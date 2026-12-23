//! 一键打码的纯逻辑层：从 OCR 结果定位敏感文本，并给出二维码的外接矩形。
//!
//! 本模块不访问网络、不读写文件、不依赖平台 API；规则匹配为手写扫描，不引入正则或额外依赖。
//! 识别结果只代表「可能敏感」的矩形区域，最终是否打码由调用方结合用户操作决定。

use pureshot_core::PhysicalRect;

use crate::{is_safe_http_url, OcrLine, OcrResult, OcrWord, QrDetection};

/// 敏感信息类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensitiveKind {
    /// 中国大陆 11 位手机号。
    Phone,
    /// 中国大陆 18 位居民身份证号。
    IdCard,
    /// 邮箱地址。
    Email,
    /// 13–19 位银行卡号（Luhn 校验通过）。
    BankCard,
}

/// 单个敏感区域：类别与需要遮盖的像素范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensitiveRegion {
    pub kind: SensitiveKind,
    pub bounds: PhysicalRect,
}

/// 文本命中后的安全边，避免马赛克刚好切到字形边缘。
const BOUNDS_PADDING: i32 = 2;

/// 逐行扫描 OCR 文本，返回按行顺序排列的敏感区域。
///
/// 同一行内先对整行文本做规则匹配（因此可覆盖被拆成多个 word 的卡号），
/// 再把命中区间映射回与其重叠的 `OcrWord::bounds` 并集；没有任何 word 命中时退回行边界。
/// 同一类别下完全相同的区域只保留一次。
pub fn detect_sensitive_text(ocr: &OcrResult) -> Vec<SensitiveRegion> {
    let mut regions: Vec<SensitiveRegion> = Vec::new();
    let mut seen: Vec<(SensitiveKind, PhysicalRect)> = Vec::new();

    for line in &ocr.lines {
        if line.text.is_empty() {
            continue;
        }
        let chars: Vec<char> = line.text.chars().map(normalize_wide_char).collect();
        let word_spans = word_char_spans(&chars, &line.words);

        let mut matches = Vec::new();
        matches.extend(scan_phone(&chars));
        matches.extend(scan_id_card(&chars));
        matches.extend(scan_email(&chars));
        matches.extend(scan_bank_card(&chars));
        matches.sort_by_key(|m| (m.start, m.end));
        // 同一段文字可能同时满足多条规则（18 位身份证也是 13–19 位数字，
        // +86 手机号也是 13 位数字）。重叠时保留更具体/更长的类型，避免重复打码与重复计数。
        let mut kept: Vec<TextMatch> = Vec::new();
        for matched in matches {
            let mut blocked = false;
            kept.retain(|existing| {
                if existing.kind == matched.kind || !text_matches_overlap(existing, &matched) {
                    return true;
                }
                if text_match_wins(existing, &matched) {
                    blocked = true;
                    true
                } else {
                    false
                }
            });
            if !blocked {
                kept.push(matched);
            }
        }

        for matched in kept {
            let bounds = bounds_for_match(line, &word_spans, &matched);
            if bounds.is_empty() {
                continue;
            }
            if seen
                .iter()
                .any(|(kind, existing)| *kind == matched.kind && *existing == bounds)
            {
                continue;
            }
            seen.push((matched.kind, bounds));
            regions.push(SensitiveRegion {
                kind: matched.kind,
                bounds,
            });
        }
    }

    regions
}

/// 在 `line.text` 的字符区间上命中的一条规则结果。
#[derive(Debug, Clone, Copy)]
struct TextMatch {
    kind: SensitiveKind,
    /// 匹配起始字符下标（含）。
    start: usize,
    /// 匹配结束字符下标（不含）。
    end: usize,
}

fn text_matches_overlap(a: &TextMatch, b: &TextMatch) -> bool {
    a.start < b.end && b.start < a.end
}

/// 重叠规则的优先级：身份证最具体，其次手机号、邮箱，银行卡最宽泛；同优先级取更长区间。
fn text_match_wins(a: &TextMatch, b: &TextMatch) -> bool {
    fn rank(kind: SensitiveKind) -> u8 {
        match kind {
            SensitiveKind::IdCard => 0,
            SensitiveKind::Phone => 1,
            SensitiveKind::Email => 2,
            SensitiveKind::BankCard => 3,
        }
    }
    (rank(a.kind), std::cmp::Reverse(a.end - a.start))
        <= (rank(b.kind), std::cmp::Reverse(b.end - b.start))
}

/// OCR 可能输出全角数字/字母（如 `１３８`）或排版连字符/空格变体，
/// 统一转成半角后再匹配，避免同一号码因标点字形不同而漏遮。
fn normalize_wide_char(c: char) -> char {
    match c {
        // 各类空格（全角、不换行、窄空格等）统一为普通空格。
        '\u{3000}' | '\u{00A0}' | '\u{2000}'..='\u{200B}' | '\u{202F}' | '\u{205F}' => ' ',
        // 排版连字符、en/em dash、减号统一为 ASCII '-'。
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    }
}

fn bounds_for_match(
    line: &OcrLine,
    word_spans: &[(usize, usize, PhysicalRect)],
    matched: &TextMatch,
) -> PhysicalRect {
    let mut union: Option<PhysicalRect> = None;
    for &(start, end, bounds) in word_spans {
        if start < matched.end && matched.start < end {
            union = Some(match union {
                Some(current) => current.union(&bounds),
                None => bounds,
            });
        }
    }
    let base = match union {
        Some(bounds) if !bounds.is_empty() => bounds,
        _ => line.bounds,
    };
    pad_and_clamp(base)
}

/// 计算每个 word 在整行文本中的字符区间；OCR 偶尔给出错位文本，找不到的 word 直接跳过。
/// `text` 已按 `normalize_wide_char` 归一化，word 文本必须做同样归一化后再匹配，
/// 否则含全角数字/长横线的 word 找不到，命中串边缘会漏出未打码部分。
fn word_char_spans(text: &[char], words: &[OcrWord]) -> Vec<(usize, usize, PhysicalRect)> {
    let mut spans = Vec::with_capacity(words.len());
    let mut cursor = 0usize;
    for word in words {
        let needle: Vec<char> = word.text.chars().map(normalize_wide_char).collect();
        if needle.is_empty() || cursor > text.len() {
            continue;
        }
        if let Some(offset) = find_chars(&text[cursor..], &needle) {
            let start = cursor + offset;
            let end = start + needle.len();
            spans.push((start, end, word.bounds));
            cursor = end;
        }
    }
    spans
}

fn find_chars(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// 外扩安全边；本函数不知道图像尺寸，只保证坐标不为负，右/下边界由调用方按图像裁剪。
fn pad_and_clamp(rect: PhysicalRect) -> PhysicalRect {
    let left = rect.x.saturating_sub(BOUNDS_PADDING).max(0);
    let top = rect.y.saturating_sub(BOUNDS_PADDING).max(0);
    let right = rect.right().saturating_add(BOUNDS_PADDING).max(left);
    let bottom = rect.bottom().saturating_add(BOUNDS_PADDING).max(top);
    PhysicalRect::from_ltrb(left, top, right, bottom)
}

// ---------------------------------------------------------------------------
// 手机号
// ---------------------------------------------------------------------------

fn scan_phone(chars: &[char]) -> Vec<TextMatch> {
    const LEN: usize = 11;
    let mut out = Vec::new();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        if !is_ocr_digit(chars[i]) {
            i += 1;
            continue;
        }
        // 只从一个数字段的首位开始，避免从更长的数字串中间截取。
        if i > 0 {
            let mut before = i;
            while before > 0 && is_card_separator(chars[before - 1]) {
                before -= 1;
            }
            if before > 0 && is_ocr_digit(chars[before - 1]) {
                i += 1;
                continue;
            }
        }

        let mut cursor = i;
        let mut digits: Vec<char> = Vec::new();
        let mut positions: Vec<usize> = Vec::new();
        let mut end = i;
        while cursor < n {
            if let Some(value) = ocr_digit_value(chars[cursor]) {
                digits.push(char::from(b'0' + value));
                positions.push(cursor);
                end = cursor + 1;
                cursor += 1;
            } else if is_card_separator(chars[cursor]) {
                let mut next = cursor;
                while next < n && is_card_separator(chars[next]) {
                    next += 1;
                }
                if next < n && is_ocr_digit(chars[next]) {
                    cursor = next;
                } else {
                    break;
                }
            } else {
                break;
            }
            if digits.len() > 13 {
                break;
            }
        }

        // 支持 138 0013 8000 / 138-0013-8000 等分组，以及 +86 前缀后的 11 位号码。
        let offset = match digits.len() {
            LEN => Some(0),
            13 if digits[0] == '8' && digits[1] == '6' => Some(2),
            _ => None,
        };
        if let Some(offset) = offset {
            let number = &digits[offset..];
            if number[0] == '1' && matches!(number[1], '3'..='9') {
                out.push(TextMatch {
                    kind: SensitiveKind::Phone,
                    start: positions[offset],
                    end,
                });
                i = end;
                continue;
            }
        }
        // 同一行相邻的「手机号 + 身份证/卡号」会被空格连成一个超长数字串；
        // 若该串以手机号开头、且第 12 位数字前存在分隔符（不是连续的 12 位数字），
        // 仍遮住前 11 位，避免同行其它敏感内容导致整段放弃。
        if digits.len() > LEN
            && digits[0] == '1'
            && matches!(digits[1], '3'..='9')
            && positions.len() > LEN
            && positions[LEN] > positions[LEN - 1] + 1
        {
            out.push(TextMatch {
                kind: SensitiveKind::Phone,
                start: positions[0],
                end: positions[LEN - 1] + 1,
            });
            i = positions[LEN - 1] + 1;
            continue;
        }
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// 身份证
// ---------------------------------------------------------------------------

fn scan_id_card(chars: &[char]) -> Vec<TextMatch> {
    const LEN: usize = 18;
    let mut out = Vec::new();
    let n = chars.len();
    if n < LEN {
        return out;
    }
    let mut i = 0;
    while i + LEN <= n {
        let candidate = &chars[i..i + LEN];
        let body_digits = candidate[..LEN - 1].iter().all(|c| is_ocr_digit(*c));
        let last_ok =
            is_ocr_digit(candidate[LEN - 1]) || candidate[LEN - 1].eq_ignore_ascii_case(&'X');
        let left_ok = i == 0 || !chars[i - 1].is_ascii_alphanumeric();
        let right_ok = i + LEN == n || !chars[i + LEN].is_ascii_alphanumeric();
        // 打码场景以「宁可多遮」为原则：只要求 18 位结构，不校验出生日期与校验码，
        // 避免测试数据、OCR 误识或旧号码导致漏遮。
        if body_digits && last_ok && left_ok && right_ok {
            out.push(TextMatch {
                kind: SensitiveKind::IdCard,
                start: i,
                end: i + LEN,
            });
            i += LEN;
        } else {
            i += 1;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 邮箱
// ---------------------------------------------------------------------------

/// OCR 常见数字混淆：字母/符号被识别成数字伙伴（O/o/ø/e ↔ 0、I/l ↔ 1、Z ↔ 2、S ↔ 5、G ↔ 6、B ↔ 8）。
///
/// 只在「数字串」上下文使用，不改变邮箱等字母文本的判定。
fn ocr_digit_value(c: char) -> Option<u8> {
    match c {
        '0'..='9' => Some(c as u8 - b'0'),
        'O' | 'o' | 'ø' | 'Ø' | 'e' | 'E' => Some(0),
        'I' | 'l' => Some(1),
        'Z' | 'z' => Some(2),
        'S' | 's' => Some(5),
        'G' | 'g' => Some(6),
        'B' => Some(8),
        _ => None,
    }
}

fn is_ocr_digit(c: char) -> bool {
    ocr_digit_value(c).is_some()
}

fn is_email_local_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-')
}

fn is_email_domain_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-')
}

fn scan_email(chars: &[char]) -> Vec<TextMatch> {
    let mut out = Vec::new();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        if chars[i] != '@' {
            i += 1;
            continue;
        }

        let mut start = i;
        while start > 0 {
            if is_email_local_char(chars[start - 1]) {
                start -= 1;
            } else if chars[start - 1] == ' '
                && start >= 2
                && is_email_local_char(chars[start - 2])
                && !number_like_local_segment(chars, start - 1)
            {
                // OCR 可能把 local 中的点识别成空格（user name），跨空格继续向前；
                // 但「手机号 邮箱」之间的空格是词边界，跨过去会把号码并进 local，
                // 邮箱区间因此和号码命中重叠，去重时整条邮箱会被丢弃。
                start -= 1;
            } else {
                break;
            }
        }
        let mut end = i + 1;
        while end < n {
            if is_email_domain_char(chars[end]) {
                end += 1;
            } else if chars[end] == ' '
                && end + 1 < n
                && is_email_domain_char(chars[end + 1])
                && is_email_domain_char(chars[end - 1])
            {
                // OCR 可能把域名中的点识别成空格（example co.uk），两侧都是域名字符时跳过。
                end += 1;
            } else {
                break;
            }
        }
        // 句末的 ASCII 句点不属于域名，去掉后再校验。
        while end > i + 1 && chars[end - 1] == '.' {
            end -= 1;
        }

        let local: Vec<char> = chars[start..i]
            .iter()
            .copied()
            .filter(|c| *c != ' ')
            .collect();
        match email_domain_end(chars, i, end, &local) {
            Some(end) => {
                out.push(TextMatch {
                    kind: SensitiveKind::Email,
                    start,
                    end,
                });
                i = end.max(i + 1);
            }
            None => i += 1,
        }
    }
    out
}

/// 空格前紧邻的那个词是否更像号码而不是邮箱片段。
///
/// 跨空格向左扩展是为了容忍 OCR 把点读成空格（`user name@…`）；
/// 但「手机号 邮箱」之间的空格是词边界，号码被并进 local 后，
/// 邮箱区间会和号码命中重叠，去重时整条邮箱被丢弃。
fn number_like_local_segment(chars: &[char], end: usize) -> bool {
    let mut digits = 0usize;
    let mut letters = 0usize;
    let mut i = end;
    while i > 0 && !chars[i - 1].is_whitespace() {
        i -= 1;
        if chars[i].is_ascii_digit() {
            digits += 1;
        } else if chars[i].is_ascii_alphabetic() {
            letters += 1;
        }
    }
    digits >= 2 && digits > letters
}

/// 返回能通过校验的最长域名结束位置；跨空格扩展失败时按空格分段回退。
///
/// 跨空格是为了容忍 OCR 把域名中的点读成空格（`example co.uk`）；
/// 但「邮箱 号码」同行时扩展会把后面的号码吞进域名导致整段校验失败，
/// 此时回退到号码之前的部分，避免整条邮箱被丢弃。
fn email_domain_end(chars: &[char], at: usize, mut end: usize, local: &[char]) -> Option<usize> {
    if local.is_empty() {
        return None;
    }
    loop {
        let domain: Vec<char> = chars[at + 1..end]
            .iter()
            .copied()
            .filter(|c| *c != ' ')
            .collect();
        if !domain.is_empty() && email_candidate_ok(local, &domain) {
            return Some(end);
        }
        let cut = chars[at + 1..end].iter().rposition(|c| *c == ' ')?;
        if cut == 0 {
            return None;
        }
        end = at + 1 + cut;
    }
}

fn email_candidate_ok(local: &[char], domain: &[char]) -> bool {
    if local.is_empty() || domain.is_empty() {
        return false;
    }
    if !local[0].is_ascii_alphanumeric() || !local[local.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    if local
        .windows(2)
        .any(|pair| pair[0] == '.' && pair[1] == '.')
    {
        return false;
    }

    let labels: Vec<&[char]> = domain.split(|c| *c == '.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty()
            || label[0] == '-'
            || label[label.len() - 1] == '-'
            || !label.iter().all(|c| c.is_ascii_alphanumeric() || *c == '-')
        {
            return false;
        }
    }
    let tld = labels[labels.len() - 1];
    (2..=24).contains(&tld.len()) && tld.iter().all(|c| c.is_ascii_alphabetic())
}

// ---------------------------------------------------------------------------
// 银行卡
// ---------------------------------------------------------------------------

/// OCR 常把连字符识别成汉字「一」，只在数字之间作为分隔符使用。
fn is_card_separator(c: char) -> bool {
    c == ' ' || c == '-' || c == '\u{4E00}'
}

/// 允许空格/连字符分组，并容忍 OCR 数字混淆；13–19 位数字的完整数字段即命中。
fn scan_bank_card(chars: &[char]) -> Vec<TextMatch> {
    let mut out = Vec::new();
    let n = chars.len();
    let mut i = 0;
    while i < n {
        if !is_ocr_digit(chars[i]) {
            i += 1;
            continue;
        }
        // 只从一个数字段的首位开始，避免从更长的数字串中间截取。
        if i > 0 {
            let mut before = i;
            while before > 0 && is_card_separator(chars[before - 1]) {
                before -= 1;
            }
            if before > 0 && is_ocr_digit(chars[before - 1]) {
                i += 1;
                continue;
            }
        }

        // 首组位数：用于排除「12 622202123456」这类把短标签与长数字拼在一起的误报。
        let mut first_group = 0usize;
        while i + first_group < n && is_ocr_digit(chars[i + first_group]) {
            first_group += 1;
        }

        let mut cursor = i;
        let mut digit_count = 0usize;
        let mut end = i;
        while cursor < n {
            if is_ocr_digit(chars[cursor]) {
                digit_count += 1;
                end = cursor + 1;
                cursor += 1;
            } else if is_card_separator(chars[cursor]) {
                let mut next = cursor;
                while next < n && is_card_separator(chars[next]) {
                    next += 1;
                }
                if next < n && is_ocr_digit(chars[next]) {
                    cursor = next;
                } else {
                    break;
                }
            } else {
                break;
            }
            if digit_count > 19 {
                break;
            }
        }

        if (13..=19).contains(&digit_count) && first_group >= 4 {
            out.push(TextMatch {
                kind: SensitiveKind::BankCard,
                start: i,
                end,
            });
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 二维码外接矩形
// ---------------------------------------------------------------------------

/// 从 32 位 BGRA 像素缓冲中检测并解码全部二维码，并返回每个结果的外接矩形。
///
/// 解码流程与 [`crate::qr::decode_qr_bgra`] 一致：超大选区先 2× 下采样，未命中再回退全分辨率，
/// 正常解码无结果时尝试反色。矩形坐标已按采样比例还原到原图并外扩 2px，裁剪到图像范围内。
pub fn decode_qr_bgra_with_bounds(
    bgra: &[u8],
    width: u32,
    height: u32,
) -> Vec<(QrDetection, PhysicalRect)> {
    let w = width as usize;
    let h = height as usize;
    if w < 21 || h < 21 || bgra.len() < w.saturating_mul(h).saturating_mul(4) {
        return Vec::new();
    }

    if w.max(h) > 1200 {
        let (dw, dh, down) = bgra_to_gray_half(bgra, w, h);
        let fast = decode_gray_with_bounds(&down, dw, dh, 2, width, height);
        if !fast.is_empty() || w.max(h) > 2600 {
            return fast;
        }
    }

    let gray = bgra_to_gray(bgra, w, h);
    decode_gray_with_bounds(&gray, w, h, 1, width, height)
}

fn bgra_to_gray(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
    let count = w * h;
    let mut gray = Vec::with_capacity(count);
    for px in bgra[..count * 4].as_chunks::<4>().0 {
        let b = px[0] as u32;
        let g = px[1] as u32;
        let r = px[2] as u32;
        gray.push(((29 * b + 150 * g + 77 * r) >> 8) as u8);
    }
    gray
}

fn bgra_to_gray_half(bgra: &[u8], w: usize, h: usize) -> (usize, usize, Vec<u8>) {
    let dw = (w / 2).max(1);
    let dh = (h / 2).max(1);
    let mut gray = Vec::with_capacity(dw * dh);
    let stride = w * 4;
    for y in 0..dh {
        let row0 = (y * 2) * stride;
        let row1 = (y * 2 + 1).min(h - 1) * stride;
        for x in 0..dw {
            let x0 = (x * 2) * 4;
            let x1 = (x * 2 + 1).min(w - 1) * 4;
            let sum_b = bgra[row0 + x0] as u32
                + bgra[row0 + x1] as u32
                + bgra[row1 + x0] as u32
                + bgra[row1 + x1] as u32;
            let sum_g = bgra[row0 + x0 + 1] as u32
                + bgra[row0 + x1 + 1] as u32
                + bgra[row1 + x0 + 1] as u32
                + bgra[row1 + x1 + 1] as u32;
            let sum_r = bgra[row0 + x0 + 2] as u32
                + bgra[row0 + x1 + 2] as u32
                + bgra[row1 + x0 + 2] as u32
                + bgra[row1 + x1 + 2] as u32;
            gray.push(((29 * sum_b + 150 * sum_g + 77 * sum_r) >> 10) as u8);
        }
    }
    (dw, dh, gray)
}

fn decode_gray_with_bounds(
    gray: &[u8],
    w: usize,
    h: usize,
    scale: i32,
    width: u32,
    height: u32,
) -> Vec<(QrDetection, PhysicalRect)> {
    let normal = decode_gray_once(gray, w, h, false, scale, width, height);
    if !normal.is_empty() {
        return normal;
    }
    decode_gray_once(gray, w, h, true, scale, width, height)
}

fn decode_gray_once(
    gray: &[u8],
    w: usize,
    h: usize,
    invert: bool,
    scale: i32,
    width: u32,
    height: u32,
) -> Vec<(QrDetection, PhysicalRect)> {
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
        let v = gray[y * w + x];
        if invert {
            255 - v
        } else {
            v
        }
    });
    let mut results: Vec<(QrDetection, PhysicalRect)> = Vec::new();
    for grid in img.detect_grids() {
        let Ok((_meta, content)) = grid.decode() else {
            continue;
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            continue;
        }
        if results.iter().any(|(existing, _)| existing.text == trimmed) {
            continue;
        }
        results.push((
            QrDetection {
                is_url: is_safe_http_url(trimmed),
                text: trimmed.to_string(),
            },
            qr_bounds_to_rect(&grid.bounds, scale, width, height),
        ));
    }
    results
}

fn qr_bounds_to_rect(
    points: &[rqrr::Point; 4],
    scale: i32,
    width: u32,
    height: u32,
) -> PhysicalRect {
    let max_x = width.min(i32::MAX as u32) as i32;
    let max_y = height.min(i32::MAX as u32) as i32;
    let mut left = i32::MAX;
    let mut top = i32::MAX;
    let mut right = i32::MIN;
    let mut bottom = i32::MIN;
    for point in points {
        let x = point.x.saturating_mul(scale);
        let y = point.y.saturating_mul(scale);
        left = left.min(x);
        top = top.min(y);
        right = right.max(x);
        bottom = bottom.max(y);
    }
    let left = left.saturating_sub(BOUNDS_PADDING).clamp(0, max_x);
    let top = top.saturating_sub(BOUNDS_PADDING).clamp(0, max_y);
    let right = right.saturating_add(BOUNDS_PADDING).clamp(left, max_x);
    let bottom = bottom.saturating_add(BOUNDS_PADDING).clamp(top, max_y);
    PhysicalRect::from_ltrb(left, top, right, bottom)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ocr_line(text: &str, bounds: PhysicalRect, words: &[(&str, PhysicalRect)]) -> OcrLine {
        OcrLine {
            text: text.to_string(),
            bounds,
            words: words
                .iter()
                .map(|(word_text, word_bounds)| OcrWord {
                    text: (*word_text).to_string(),
                    bounds: *word_bounds,
                })
                .collect(),
        }
    }

    fn ocr_result(lines: Vec<OcrLine>) -> OcrResult {
        OcrResult { lines }
    }

    fn hit_kinds(regions: &[SensitiveRegion]) -> Vec<SensitiveKind> {
        regions.iter().map(|region| region.kind).collect()
    }

    #[test]
    fn phone_matches_mainland_mobile_and_rejects_invalid_prefix_or_length() {
        let bounds = PhysicalRect::new(10, 10, 240, 24);
        let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(
            "电话：13800138000",
            bounds,
            &[],
        )]));
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].kind, SensitiveKind::Phone);
        assert_eq!(hit[0].bounds, pad_and_clamp(bounds));

        for text in [
            "12800138000",
            "11800138000",
            "10800138000",
            "1380013800",
            "138001380001",
        ] {
            let miss = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert!(miss.is_empty(), "{text} 不应命中");
        }
    }

    #[test]
    fn phone_matches_grouped_and_prefixed_formats() {
        let bounds = PhysicalRect::new(0, 0, 280, 24);
        for text in [
            "138 0013 8000",
            "138-0013-8000",
            "+86 13800138000",
            "8613800138000",
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert_eq!(hit.len(), 1, "{text} 应命中");
            assert_eq!(hit[0].kind, SensitiveKind::Phone);
        }

        // 连续 12 位仍不命中，避免从更长数字串中截取。
        for text in ["138001380001", "138 0013 80001"] {
            let miss = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert!(miss.is_empty(), "{text} 不应命中");
        }
    }

    #[test]
    fn id_card_matches_eighteen_digit_structure_without_checksum() {
        let bounds = PhysicalRect::new(0, 30, 360, 24);
        for text in [
            "身份证 11010519491231002X",
            // 末位小写 x 同样有效。
            "11010519491231002x",
            // 打码宁可多遮：校验码错误、日期非法或测试数据也应命中。
            "110105194912310021",
            "11010519491331002X",
            "11010519491232002X",
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert_eq!(hit.len(), 1, "{text} 应命中");
            assert_eq!(hit[0].kind, SensitiveKind::IdCard);
        }

        for text in [
            "11010519491231002",
            "11010519491231002XX",
            "1101051949123100X2",
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            // 这些文本可能作为 13–19 位数字被银行卡规则更宽泛地覆盖，
            // 但结构不满足 18 位身份证，不应报 IdCard。
            assert!(
                !hit.iter().any(|r| r.kind == SensitiveKind::IdCard),
                "{text} 不应命中身份证"
            );
        }
    }

    #[test]
    fn email_requires_local_part_domain_dot_and_letter_tld() {
        let bounds = PhysicalRect::new(0, 60, 420, 24);
        let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(
            "邮箱 user.name+tag@example.co.uk 谢谢",
            bounds,
            &[],
        )]));
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].kind, SensitiveKind::Email);

        // 句末句点不属于地址本身。
        let trailing_dot = detect_sensitive_text(&ocr_result(vec![ocr_line(
            "联系 user@example.com.",
            bounds,
            &[],
        )]));
        assert_eq!(trailing_dot.len(), 1);
        assert_eq!(trailing_dot[0].kind, SensitiveKind::Email);

        for text in [
            "foo@bar",
            "foo@bar.c",
            "foo@@example.com",
            "user@-bad.com",
            "user@bad-.com",
            "user@bad..com",
            ".user@example.com",
        ] {
            let miss = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert!(miss.is_empty(), "{text} 不应命中");
        }
    }

    #[test]
    fn bank_card_matches_thirteen_to_nineteen_digits_with_grouping() {
        let bounds = PhysicalRect::new(0, 90, 360, 24);
        for text in [
            "卡号 6222 0212 3456 7894",
            "4111-1111-1111-1111",
            // 打码宁可多遮：Luhn 不通过的长数字（校验和 56）也应命中。
            "6222 0212 3456 7890",
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert_eq!(hit_kinds(&hit), vec![SensitiveKind::BankCard], "{text}");
        }

        for text in [
            // 日期位数不足。
            "2024-01-01",
            // 12 位，低于下限。
            "622202123456",
            // 20 位，高于上限。
            "62220212345678901234",
        ] {
            let miss = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert!(miss.is_empty(), "{text} 不应命中");
        }
    }

    #[test]
    fn wide_width_digits_are_normalized_before_matching() {
        let bounds = PhysicalRect::new(0, 120, 360, 24);
        for text in [
            "电话：１３８００１３８０００",
            "邮箱：ｕｓｅｒ＠ｅｘａｍｐｌｅ．ｃｏｍ",
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert_eq!(hit.len(), 1, "{text} 应命中");
        }
    }

    #[test]
    fn typographic_dashes_and_spaces_are_normalized_before_matching() {
        let bounds = PhysicalRect::new(0, 140, 360, 24);
        // en dash / em dash / 不换行空格 / 窄空格都是 OCR 常见变体。
        for text in [
            "138\u{2013}0013\u{2013}8000",
            "138\u{2014}0013\u{2014}8000",
            "4111\u{2013}1111\u{2013}1111\u{2013}1111",
            "138\u{00A0}0013\u{00A0}8000",
            "138\u{2009}0013\u{2009}8000",
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert_eq!(hit.len(), 1, "{text:?} 应命中");
        }
    }

    #[test]
    fn ocr_digit_confusions_and_cjk_hyphen_are_tolerated() {
        let bounds = PhysicalRect::new(0, 160, 420, 24);
        // 实测 Windows OCR 会把连字符识别成汉字「一」，把 5 识别成 S，把 0 识别成 ø/e。
        for text in [
            "138 一 0013 一 8000",
            // OCR 还会把后四位数拆成单字符；完整 16 位仍应合并命中。
            "4111 一 1 1 1 1 一 1 1 1 1 一 1 1 1 1",
            "6222 0212 34S6 7890",
            "13800138øee",
            "13899138e99",
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert_eq!(hit.len(), 1, "{text:?} 应命中");
        }
    }

    #[test]
    fn phone_followed_by_other_numbers_on_same_line_still_hits_first_eleven() {
        let bounds = PhysicalRect::new(0, 200, 520, 24);
        // 同一行「手机号 + 身份证 + 卡号」会被空格连成一个超长数字串。
        for text in [
            "13803138099 11919519491231992X 6222 0212 3456 7890",
            "13800138000 11010519491231002X",
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert!(
                hit.iter().any(|r| r.kind == SensitiveKind::Phone),
                "{text:?} 中的手机号应命中"
            );
            let phone = hit.iter().find(|r| r.kind == SensitiveKind::Phone).unwrap();
            assert_eq!(phone.bounds, pad_and_clamp(bounds));
        }

        // 不以手机号开头的长数字串不应产生手机号命中。
        let miss = detect_sensitive_text(&ocr_result(vec![ocr_line(
            "62220212345678901234 13800138000",
            bounds,
            &[],
        )]));
        assert!(
            !miss.iter().any(|r| r.kind == SensitiveKind::Phone),
            "长数字串后接手机号时不应从中间截取"
        );
    }

    #[test]
    fn email_domain_with_space_instead_of_dot_is_tolerated() {
        let bounds = PhysicalRect::new(0, 180, 420, 24);
        for text in [
            "邮箱 user.name+tag@example co.uk 谢谢",
            "联系 user@example com.cn",
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(text, bounds, &[])]));
            assert_eq!(hit.len(), 1, "{text:?} 应命中邮箱");
            assert_eq!(hit[0].kind, SensitiveKind::Email);
        }

        // 只有单个域名标签时仍不命中，避免把普通「名 词」误判成邮箱。
        let miss =
            detect_sensitive_text(&ocr_result(vec![ocr_line("user@example com", bounds, &[])]));
        assert!(miss.is_empty());
    }

    #[test]
    fn phone_then_email_on_same_line_masks_both_without_swallowing_each_other() {
        let bounds = PhysicalRect::new(0, 200, 460, 24);
        let phone_bounds = PhysicalRect::new(0, 200, 110, 24);
        let email_bounds = PhysicalRect::new(130, 200, 150, 24);
        for text in [
            "13800138000 user@example.com",
            // 页面用全角空格分隔，归一化后与普通空格等价。
            "13800138000\u{3000}user@example.com",
            // 小字号下英文引擎把 0 读成 ø/e，号码仍被视为一个数字词。
            "13800138øee user@example.com",
            "13800138e99 user@example.com",
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(
                text,
                bounds,
                &[
                    ("13800138000", phone_bounds),
                    ("user@example.com", email_bounds),
                ],
            )]));
            let kinds = hit_kinds(&hit);
            assert!(
                kinds.contains(&SensitiveKind::Phone),
                "{text:?} 应命中手机号: {kinds:?}"
            );
            assert!(
                kinds.contains(&SensitiveKind::Email),
                "{text:?} 应命中邮箱: {kinds:?}"
            );
            let email = hit
                .iter()
                .find(|region| region.kind == SensitiveKind::Email)
                .expect("邮箱区域");
            assert_eq!(
                email.bounds,
                pad_and_clamp(email_bounds),
                "{text:?} 的邮箱区域不能吞掉前面的号码"
            );
        }
    }

    #[test]
    fn email_then_number_on_same_line_keeps_email_domain_intact() {
        let bounds = PhysicalRect::new(0, 220, 460, 24);
        let email_bounds = PhysicalRect::new(0, 220, 150, 24);
        let number_bounds = PhysicalRect::new(170, 220, 240, 24);
        for (text, number) in [
            ("user@example.com 13800138000", "13800138000"),
            ("user@example.com 6222 0212 3456 7890", "6222"),
            ("user@example.com 2024-01-01", "2024-01-01"),
        ] {
            let hit = detect_sensitive_text(&ocr_result(vec![ocr_line(
                text,
                bounds,
                &[("user@example.com", email_bounds), (number, number_bounds)],
            )]));
            let email = hit
                .iter()
                .find(|region| region.kind == SensitiveKind::Email)
                .expect("邮箱区域");
            assert_eq!(
                email.bounds,
                pad_and_clamp(email_bounds),
                "{text:?} 的邮箱区域不能把后面的号码并进域名"
            );
        }
    }

    #[test]
    fn cross_word_card_union_covers_all_number_groups() {
        let label = PhysicalRect::new(0, 0, 40, 20);
        let group1 = PhysicalRect::new(50, 0, 50, 20);
        let group2 = PhysicalRect::new(110, 0, 50, 20);
        let group3 = PhysicalRect::new(170, 0, 50, 20);
        let group4 = PhysicalRect::new(230, 0, 50, 20);
        let line = ocr_line(
            "卡号 6222 0212 3456 7894",
            PhysicalRect::new(0, 0, 400, 40),
            &[
                ("卡号", label),
                ("6222", group1),
                ("0212", group2),
                ("3456", group3),
                ("7894", group4),
            ],
        );

        let hit = detect_sensitive_text(&ocr_result(vec![line]));
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].kind, SensitiveKind::BankCard);
        assert_eq!(
            hit[0].bounds,
            pad_and_clamp(group1.union(&group2).union(&group3).union(&group4))
        );
        // 外扩 2px 后左边界为 48，且不覆盖左侧「卡号」标签。
        assert_eq!(hit[0].bounds.x, 48);
        assert_eq!(hit[0].bounds.right(), 282);
        assert_eq!(hit[0].bounds.width, 234);
    }

    #[test]
    fn cross_word_phone_union_covers_split_words() {
        let label = PhysicalRect::new(0, 40, 60, 20);
        let first = PhysicalRect::new(70, 40, 84, 20);
        let second = PhysicalRect::new(160, 40, 48, 20);
        let line = ocr_line(
            "联系电话13800138000",
            PhysicalRect::new(0, 40, 260, 20),
            &[("联系电话", label), ("1380013", first), ("8000", second)],
        );

        let hit = detect_sensitive_text(&ocr_result(vec![line]));
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].kind, SensitiveKind::Phone);
        assert_eq!(hit[0].bounds, pad_and_clamp(first.union(&second)));
        assert_eq!(hit[0].bounds.x, 68);
        assert_eq!(hit[0].bounds.right(), 210);
    }

    #[test]
    fn full_width_word_text_still_contributes_to_mask_bounds() {
        let label = PhysicalRect::new(0, 80, 40, 20);
        let first = PhysicalRect::new(50, 80, 70, 20);
        let second = PhysicalRect::new(130, 80, 40, 20);
        let line = ocr_line(
            "电话 1380013 ８０００",
            PhysicalRect::new(0, 80, 260, 20),
            &[("电话", label), ("1380013", first), ("８０００", second)],
        );

        let hit = detect_sensitive_text(&ocr_result(vec![line]));
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].kind, SensitiveKind::Phone);
        // 全角数字的 word 归一化后仍必须参与外接矩形，否则后四位会裸露。
        assert_eq!(hit[0].bounds, pad_and_clamp(first.union(&second)));
    }

    #[test]
    fn duplicate_identical_lines_are_reported_once() {
        let bounds = PhysicalRect::new(10, 10, 240, 24);
        let line = ocr_line("13800138000", bounds, &[]);
        let hit = detect_sensitive_text(&ocr_result(vec![line.clone(), line]));
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].kind, SensitiveKind::Phone);
    }

    /// 最小 Version 1-L（21×21，Mask 0，字节模式，最多 17 字节）QR 矩阵生成器，与 `qr.rs` 测试同源。
    /// 复制到本模块是为了不改动 `qr.rs` 的私有测试辅助。
    fn encode_v1_l_qr_bgra(payload: &[u8], module_px: usize, invert: bool) -> (Vec<u8>, u32, u32) {
        assert!(payload.len() <= 17);
        // 1. 组装 19 字节数据码字（Byte mode 0100 + 8bit len + payload + 0000 + padding）
        let mut bits = Vec::with_capacity(19 * 8);
        let push_bits = |buf: &mut Vec<u8>, val: u32, n: usize| {
            for i in (0..n).rev() {
                buf.push(((val >> i) & 1) as u8);
            }
        };
        push_bits(&mut bits, 0b0100, 4);
        push_bits(&mut bits, payload.len() as u32, 8);
        for &b in payload {
            push_bits(&mut bits, b as u32, 8);
        }
        let rem = (19usize * 8).saturating_sub(bits.len()).min(4);
        push_bits(&mut bits, 0, rem);
        while bits.len() % 8 != 0 {
            bits.push(0);
        }
        let mut data = Vec::with_capacity(26);
        for chunk in bits.chunks(8) {
            let mut byte = 0u8;
            for &bit in chunk {
                byte = (byte << 1) | bit;
            }
            data.push(byte);
        }
        let pad_bytes = [0xECu8, 0x11u8];
        let mut pad_i = 0;
        while data.len() < 19 {
            data.push(pad_bytes[pad_i & 1]);
            pad_i += 1;
        }

        // 2. GF(256) (poly 0x11D) 计算 7 字节 Reed-Solomon 纠错码字
        // 生成多项式 (x - a^0)..(x - a^6) 的系数（降幂，首项 1 省略）
        let gf_mul = |mut a: u8, mut b: u8| -> u8 {
            let mut p = 0u8;
            for _ in 0..8 {
                if (b & 1) != 0 {
                    p ^= a;
                }
                let hi = a & 0x80;
                a <<= 1;
                if hi != 0 {
                    a ^= 0x1D;
                }
                b >>= 1;
            }
            p
        };
        let gen = [0x7Fu8, 0x7Au8, 0x9Au8, 0xA4u8, 0x0Bu8, 0x44u8, 0x75u8];
        let mut ec = [0u8; 7];
        for &b in &data {
            let factor = b ^ ec[0];
            ec.copy_within(1..7, 0);
            ec[6] = 0;
            for i in 0..7 {
                ec[i] ^= gf_mul(gen[i], factor);
            }
        }
        data.extend_from_slice(&ec);

        // 3. 填充 21×21 矩阵与保留功能区
        const N: usize = 21;
        let mut mat = [[false; N]; N];
        let mut reserved = [[false; N]; N];

        let place_finder =
            |mat: &mut [[bool; N]; N], res: &mut [[bool; N]; N], ox: isize, oy: isize| {
                for dy in -1..=7 {
                    for dx in -1..=7 {
                        let x = ox + dx;
                        let y = oy + dy;
                        if x < 0 || y < 0 || x >= N as isize || y >= N as isize {
                            continue;
                        }
                        res[y as usize][x as usize] = true;
                        let dark = (0..=6).contains(&dx)
                            && (0..=6).contains(&dy)
                            && (dx == 0
                                || dx == 6
                                || dy == 0
                                || dy == 6
                                || ((2..=4).contains(&dx) && (2..=4).contains(&dy)));
                        mat[y as usize][x as usize] = dark;
                    }
                }
            };
        place_finder(&mut mat, &mut reserved, 0, 0);
        place_finder(&mut mat, &mut reserved, 14, 0);
        place_finder(&mut mat, &mut reserved, 0, 14);

        for i in 8..13 {
            reserved[6][i] = true;
            mat[6][i] = i % 2 == 0;
            reserved[i][6] = true;
            mat[i][6] = i % 2 == 0;
        }
        // Format info reserved cells + dark module
        for i in 0..9 {
            if i != 6 {
                reserved[8][i] = true;
                reserved[i][8] = true;
            }
        }
        for i in 0..8 {
            reserved[8][N - 1 - i] = true;
            reserved[N - 1 - i][8] = true;
        }
        reserved[13][8] = true;
        mat[13][8] = true;

        // 4. 蛇形填充数据比特并应用 Mask 0: (row + col) % 2 == 0
        let mut bit_idx = 0usize;
        let mut col = (N - 1) as isize;
        let mut upward = true;
        while col > 0 {
            if col == 6 {
                col -= 1;
            }
            for step in 0..N {
                let row = if upward { N - 1 - step } else { step };
                for dc in 0..2 {
                    let c = (col - dc) as usize;
                    if reserved[row][c] {
                        continue;
                    }
                    let byte = data.get(bit_idx / 8).copied().unwrap_or(0);
                    let bit = ((byte >> (7 - (bit_idx % 8))) & 1) != 0;
                    bit_idx += 1;
                    mat[row][c] = bit ^ (row + c).is_multiple_of(2);
                }
            }
            upward = !upward;
            col -= 2;
        }

        // 5. 写入 Level L + Mask 0 格式信息（15-bit: 0b111011111000100）
        let fmt: u16 = 0b111_0111_1100_0100;
        let fmt_bit = |i: usize| ((fmt >> (14 - i)) & 1) != 0;
        let coords_a = [
            (8, 0),
            (8, 1),
            (8, 2),
            (8, 3),
            (8, 4),
            (8, 5),
            (8, 7),
            (8, 8),
            (7, 8),
            (5, 8),
            (4, 8),
            (3, 8),
            (2, 8),
            (1, 8),
            (0, 8),
        ];
        let coords_b = [
            (20, 8),
            (19, 8),
            (18, 8),
            (17, 8),
            (16, 8),
            (15, 8),
            (14, 8),
            (8, 13),
            (8, 14),
            (8, 15),
            (8, 16),
            (8, 17),
            (8, 18),
            (8, 19),
            (8, 20),
        ];
        for i in 0..15 {
            let dark = fmt_bit(i);
            mat[coords_a[i].0][coords_a[i].1] = dark;
            mat[coords_b[i].0][coords_b[i].1] = dark;
        }

        // 6. 渲染为带 4 模块静区的 BGRA 图像
        let quiet = 4usize;
        let side = (N + quiet * 2) * module_px;
        let mut bgra = vec![255u8; side * side * 4];
        for my in 0..(N + quiet * 2) {
            for mx in 0..(N + quiet * 2) {
                let is_dark = if mx >= quiet && mx < quiet + N && my >= quiet && my < quiet + N {
                    mat[my - quiet][mx - quiet]
                } else {
                    false
                };
                let dark = is_dark ^ invert;
                let v = if dark { 12u8 } else { 248u8 };
                for dy in 0..module_px {
                    let py = my * module_px + dy;
                    for dx in 0..module_px {
                        let px = mx * module_px + dx;
                        let off = (py * side + px) * 4;
                        bgra[off] = v;
                        bgra[off + 1] = v;
                        bgra[off + 2] = v;
                        bgra[off + 3] = 255;
                    }
                }
            }
        }
        (bgra, side as u32, side as u32)
    }

    #[test]
    fn qr_bounds_cover_rendered_code_and_keep_existing_decoder_behavior() {
        let (bgra, w, h) = encode_v1_l_qr_bgra(b"https://rust.rs", 6, false);
        let existing = crate::qr::decode_qr_bgra(&bgra, w, h);
        assert_eq!(existing.len(), 1);

        let detected = decode_qr_bgra_with_bounds(&bgra, w, h);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].0, existing[0]);

        let rect = detected[0].1;
        assert!(!rect.is_empty());
        assert!(rect.x >= 0 && rect.y >= 0);
        assert!(rect.right() <= w as i32 && rect.bottom() <= h as i32);
        let center = (w / 2) as i32;
        assert!(
            rect.x <= center
                && rect.right() >= center
                && rect.y <= center
                && rect.bottom() >= center
        );
        let qr_side = (21 * 6) as u32;
        assert!(rect.width >= qr_side && rect.height >= qr_side);

        // 暗底白码（反色二维码）仍能给出有效外接矩形。
        let (inverted, iw, ih) = encode_v1_l_qr_bgra("你好PureShot".as_bytes(), 6, true);
        let inverted_hit = decode_qr_bgra_with_bounds(&inverted, iw, ih);
        assert_eq!(inverted_hit.len(), 1);
        assert!(!inverted_hit[0].1.is_empty());

        // 空白画面返回空。
        let blank = vec![240u8; 160 * 160 * 4];
        assert!(decode_qr_bgra_with_bounds(&blank, 160, 160).is_empty());
    }

    #[test]
    fn oversized_qr_bounds_are_scaled_back_from_downsampled_pass() {
        let (bgra, w, h) = encode_v1_l_qr_bgra(b"https://rust.rs", 45, false);
        assert!(w > 1200);

        let detected = decode_qr_bgra_with_bounds(&bgra, w, h);
        assert_eq!(detected.len(), 1);
        let rect = detected[0].1;
        assert!(rect.x >= 0 && rect.y >= 0);
        assert!(rect.right() <= w as i32 && rect.bottom() <= h as i32);
        let center = (w / 2) as i32;
        assert!(
            rect.x <= center
                && rect.right() >= center
                && rect.y <= center
                && rect.bottom() >= center
        );
        assert!(rect.width >= 800 && rect.height >= 800, "{rect:?}");
    }
}
