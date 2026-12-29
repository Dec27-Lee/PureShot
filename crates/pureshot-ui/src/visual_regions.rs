//! 像素投影视觉区域检测：在 UIA 元素之外提供文本行/图标级吸附候选（纯内存、无平台依赖）。
//!
//! 思路：对 BGRA 帧做亮度梯度阈值得到「边缘」掩码，再按水平大、垂直小的窗口膨胀把同一行字符
//! 连成条带，随后做 4 邻域连通分量分析，收缩膨胀余量后输出全局坐标矩形。计算量约为
//! `O(width * height)`，调用方应在后台线程执行。

use pureshot_core::{CapturedFrame, PhysicalPoint, PhysicalRect};

/// 亮度梯度阈值（0–255 亮度差之和），高于该值的像素视为边缘。
const EDGE_THRESHOLD: i32 = 28;
/// 水平膨胀半径：把同一行相邻字符连接为文本行。
const DILATE_X: i32 = 6;
/// 垂直膨胀半径：把字形上下沿合并。
const DILATE_Y: i32 = 2;
/// 输出区域数量上限，避免复杂画面产生海量吸附候选。
pub const MAX_VISUAL_REGIONS: usize = 256;

fn luma(b: u8, g: u8, r: u8) -> i32 {
    (29 * r as i32 + 150 * g as i32 + 77 * b as i32) >> 8
}

/// 计算边缘掩码（宽度 `w`、高度 `h` 的行优先 `Vec<u8>`，1 表示边缘）。
fn edge_mask(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut mask = vec![0u8; w * h];
    if w < 3 || h < 3 {
        return mask;
    }
    let lum: Vec<i32> = (0..w * h)
        .map(|i| {
            let p = i * 4;
            luma(bgra[p], bgra[p + 1], bgra[p + 2])
        })
        .collect();
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let i = y * w + x;
            let c = lum[i];
            let mut best = 0;
            for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                let d = (c - lum[ny * w + nx]).abs();
                if d > best {
                    best = d;
                }
            }
            if best >= EDGE_THRESHOLD {
                mask[i] = 1;
            }
        }
    }
    mask
}

/// 可分离窗口膨胀（横半径 `rx`、纵半径 `ry`），使用前缀和保持线性复杂度。
fn dilate(mask: &[u8], w: usize, h: usize, rx: usize, ry: usize) -> Vec<u8> {
    if rx == 0 && ry == 0 {
        return mask.to_vec();
    }
    let mut tmp = vec![0u8; w * h];
    if rx > 0 {
        let mut prefix = vec![0u32; w + 1];
        for y in 0..h {
            let row = &mask[y * w..(y + 1) * w];
            for x in 0..w {
                prefix[x + 1] = prefix[x] + row[x] as u32;
            }
            for x in 0..w {
                let lo = x.saturating_sub(rx);
                let hi = (x + rx).min(w - 1);
                if prefix[hi + 1] - prefix[lo] > 0 {
                    tmp[y * w + x] = 1;
                }
            }
        }
    } else {
        tmp.copy_from_slice(mask);
    }
    if ry == 0 {
        return tmp;
    }
    let mut out = vec![0u8; w * h];
    let mut prefix = vec![0u32; h + 1];
    for x in 0..w {
        for y in 0..h {
            prefix[y + 1] = prefix[y] + tmp[y * w + x] as u32;
        }
        for y in 0..h {
            let lo = y.saturating_sub(ry);
            let hi = (y + ry).min(h - 1);
            if prefix[hi + 1] - prefix[lo] > 0 {
                out[y * w + x] = 1;
            }
        }
    }
    out
}

struct Component {
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
}

/// 连通分量（4 邻域），返回按区域过滤后的分量包围盒。
fn components(mask: &[u8], w: usize, h: usize) -> Vec<Component> {
    let mut visited = vec![0u8; w * h];
    let mut out = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for start in 0..w * h {
        if mask[start] == 0 || visited[start] != 0 {
            continue;
        }
        visited[start] = 1;
        stack.push(start);
        let mut comp = Component {
            min_x: w,
            min_y: h,
            max_x: 0,
            max_y: 0,
        };
        while let Some(idx) = stack.pop() {
            let x = idx % w;
            let y = idx / w;
            comp.min_x = comp.min_x.min(x);
            comp.max_x = comp.max_x.max(x);
            comp.min_y = comp.min_y.min(y);
            comp.max_y = comp.max_y.max(y);
            if x > 0 {
                let n = idx - 1;
                if mask[n] != 0 && visited[n] == 0 {
                    visited[n] = 1;
                    stack.push(n);
                }
            }
            if x + 1 < w {
                let n = idx + 1;
                if mask[n] != 0 && visited[n] == 0 {
                    visited[n] = 1;
                    stack.push(n);
                }
            }
            if y > 0 {
                let n = idx - w;
                if mask[n] != 0 && visited[n] == 0 {
                    visited[n] = 1;
                    stack.push(n);
                }
            }
            if y + 1 < h {
                let n = idx + w;
                if mask[n] != 0 && visited[n] == 0 {
                    visited[n] = 1;
                    stack.push(n);
                }
            }
        }
        out.push(comp);
        if out.len() > MAX_VISUAL_REGIONS * 8 {
            // 画面噪声过多时提前停止，避免长时间占用后台线程。
            break;
        }
    }
    out
}

/// 对整帧 BGRA 像素做像素级视觉区域检测，返回全局坐标中的文本行/图标候选矩形。
pub fn detect_visual_regions(
    bgra: &[u8],
    width: u32,
    height: u32,
    origin: PhysicalPoint,
) -> Vec<PhysicalRect> {
    let w = width as usize;
    let h = height as usize;
    if w < 3 || h < 3 || bgra.len() < w * h * 4 {
        return Vec::new();
    }
    let edges = edge_mask(bgra, w, h);
    let dilated = dilate(&edges, w, h, DILATE_X as usize, DILATE_Y as usize);
    let comps = components(&dilated, w, h);
    let mut rects: Vec<PhysicalRect> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for c in comps {
        // 收缩膨胀余量并裁剪回帧内。
        let x0 = (c.min_x + DILATE_X as usize).min(w);
        let y0 = (c.min_y + DILATE_Y as usize).min(h);
        let x1 = (c.max_x + 1).saturating_sub(DILATE_X as usize).min(w);
        let y1 = (c.max_y + 1).saturating_sub(DILATE_Y as usize).min(h);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let rw = (x1 - x0) as u32;
        let rh = (y1 - y0) as u32;
        // 过滤细碎噪点：文字行至少 8×5 像素，图标至少 8 像素。
        let tiny = rw < 8 || rh < 5;
        if tiny {
            continue;
        }
        let rect = PhysicalRect::new(origin.x + x0 as i32, origin.y + y0 as i32, rw, rh);
        if seen.insert((rect.x, rect.y, rect.width, rect.height)) {
            rects.push(rect);
        }
        if rects.len() >= MAX_VISUAL_REGIONS {
            break;
        }
    }
    rects.sort_by_key(|r| (r.y, r.x, r.width, r.height));
    rects
}

/// 便捷入口：直接对 `CapturedFrame` 检测候选区域（全局坐标）。
pub fn detect_frame_regions(frame: &CapturedFrame) -> Vec<PhysicalRect> {
    detect_visual_regions(
        &frame.bgra,
        frame.width(),
        frame.height(),
        PhysicalPoint::new(frame.bounds.x, frame.bounds.y),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white_frame(w: u32, h: u32) -> Vec<u8> {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for px in bgra.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[250, 250, 250, 255]);
        }
        bgra
    }

    fn fill_rect(bgra: &mut [u8], w: u32, x: u32, y: u32, rw: u32, rh: u32, bgr: [u8; 3]) {
        for yy in y..y + rh {
            for xx in x..x + rw {
                let i = ((yy * w + xx) * 4) as usize;
                bgra[i..i + 3].copy_from_slice(&bgr);
                bgra[i + 3] = 255;
            }
        }
    }

    #[test]
    fn blank_frame_has_no_regions() {
        let bgra = white_frame(120, 80);
        assert!(detect_visual_regions(&bgra, 120, 80, PhysicalPoint::new(0, 0)).is_empty());
    }

    #[test]
    fn detects_text_line_and_icon_rects_in_global_coordinates() {
        let mut bgra = white_frame(160, 100);
        // 模拟一行文字：若干深色小块。
        for i in 0..5 {
            fill_rect(&mut bgra, 160, 12 + i * 10, 20, 6, 10, [20, 20, 20]);
        }
        // 模拟一个图标块。
        fill_rect(&mut bgra, 160, 100, 55, 20, 20, [30, 30, 30]);
        let regs = detect_visual_regions(&bgra, 160, 100, PhysicalPoint::new(-50, 10));
        assert!(!regs.is_empty(), "应检测到区域");
        // 文本行被合并为一个宽矩形（覆盖 12..58），图标单独一个。
        let text = regs
            .iter()
            .find(|r| {
                r.x <= -50 + 12 && r.right() >= -50 + 58 && r.y <= 10 + 20 && r.bottom() >= 10 + 30
            })
            .expect("缺少合并后的文本行区域");
        assert!(text.height <= 16, "文本行高度应贴近字形: {text:?}");
        let icon = regs
            .iter()
            .find(|r| {
                r.x >= -50 + 96 && r.right() <= -50 + 124 && r.y >= 10 + 51 && r.bottom() <= 10 + 79
            })
            .expect("缺少图标区域");
        assert!(
            icon.width >= 16 && icon.height >= 16,
            "图标区域应接近原始块: {icon:?}"
        );
    }

    #[test]
    fn separated_rows_stay_separate_and_invalid_input_is_empty() {
        let mut bgra = white_frame(120, 120);
        fill_rect(&mut bgra, 120, 10, 10, 40, 8, [0, 0, 0]);
        fill_rect(&mut bgra, 120, 10, 70, 40, 8, [0, 0, 0]);
        let regs = detect_visual_regions(&bgra, 120, 120, PhysicalPoint::new(0, 0));
        assert!(regs.len() >= 2, "上下两行不应合并: {regs:?}");
        assert!(regs.iter().any(|r| r.y < 40));
        assert!(regs.iter().any(|r| r.y >= 60));
        assert!(detect_visual_regions(&bgra, 0, 0, PhysicalPoint::new(0, 0)).is_empty());
        assert!(detect_visual_regions(&[], 100, 100, PhysicalPoint::new(0, 0)).is_empty());
        assert!(detect_visual_regions(&[255; 16], 100, 100, PhysicalPoint::new(0, 0)).is_empty());
    }

    #[test]
    fn detect_frame_regions_matches_buffer_detection_with_bounds_origin() {
        let w = 64u32;
        let h = 48u32;
        let mut bgra = white_frame(w, h);
        fill_rect(&mut bgra, w, 8, 8, 30, 10, [10, 10, 10]);
        let frame = CapturedFrame::new(PhysicalRect::new(100, 200, w, h), bgra).unwrap();
        let regs = detect_frame_regions(&frame);
        assert!(!regs.is_empty());
        for r in &regs {
            assert!(r.x >= 100 && r.y >= 200, "区域应在全局坐标: {r:?}");
        }
        assert!(regs.iter().any(|r| r.x <= 108 && r.y <= 208));
    }
}
