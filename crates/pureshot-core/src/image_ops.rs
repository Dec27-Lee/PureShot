use crate::frame::CapturedFrame;
use crate::geometry::PhysicalRect;

/// 长图分割方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDirection {
    /// 纵向分割：沿 y 轴从上到下切（切线水平，每片保持原宽度）。
    Vertical,
    /// 横向分割：沿 x 轴从左到右切（切线垂直，每片保持原高度）。
    Horizontal,
}

impl SplitDirection {
    /// 解析配置键；未知或空值回退为纵向。
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "horizontal" => Self::Horizontal,
            _ => Self::Vertical,
        }
    }

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Vertical => "vertical",
            Self::Horizontal => "horizontal",
        }
    }
}

/// 规范化分割线：排序去重，仅保留 `1..total`（即 1 到 total-1）内的有效像素坐标。
pub fn normalize_split_cuts(total: u32, cuts: &[u32]) -> Vec<u32> {
    let mut normalized: Vec<u32> = cuts
        .iter()
        .copied()
        .filter(|&cut| (1..total).contains(&cut))
        .collect();
    normalized.sort_unstable();
    normalized.dedup();
    normalized
}

/// 等分切分位置：返回 `parts - 1` 个升序去重 cut（像素坐标，严格在 `1..total` 内），
/// 切点按 `total * i / parts` 整除取整。`parts <= 1` 或 `total < 2` 返回空。
pub fn equal_split_cuts(total: u32, parts: u32) -> Vec<u32> {
    if parts <= 1 || total < 2 {
        return Vec::new();
    }
    // 切分数超过像素总数后不会产生新的有效切点，截断避免无意义迭代。
    let parts = parts.min(total);
    let mut cuts = Vec::with_capacity(parts.saturating_sub(1) as usize);
    for i in 1..parts {
        let cut = (total as u64 * i as u64 / parts as u64) as u32;
        cuts.push(cut);
    }
    normalize_split_cuts(total, &cuts)
}

/// 百分比切分位置：`percents` 是累计位置（仅 `0..100` 开区间内有效，其余忽略），
/// 按 `round(total * percent / 100)` 换算为像素 cut 后规范化为 `1..total-1`。
pub fn percent_split_cuts(total: u32, percents: &[f32]) -> Vec<u32> {
    if total < 2 {
        return Vec::new();
    }
    let cuts: Vec<u32> = percents
        .iter()
        .filter(|&&percent| percent > 0.0 && percent < 100.0)
        .map(|&percent| (total as f64 * percent as f64 / 100.0).round() as u32)
        .collect();
    normalize_split_cuts(total, &cuts)
}

/// 根据 total 与分割线生成基础区间（不重叠，首尾相接覆盖 `0..total`）。
pub fn split_ranges(total: u32, cuts: &[u32]) -> Vec<(u32, u32)> {
    if total == 0 {
        return Vec::new();
    }
    let cuts = normalize_split_cuts(total, cuts);
    let mut ranges = Vec::with_capacity(cuts.len() + 1);
    let mut start = 0u32;
    for cut in cuts {
        ranges.push((start, cut - start));
        start = cut;
    }
    ranges.push((start, total - start));
    ranges
}

/// 相邻片段重叠 `overlap` 像素：第 i > 0 片起点向前扩展 overlap，
/// 但至少保持在上一个片段起点 + 1 之后（保证每片非空且不整片重复）。
pub fn split_ranges_with_overlap(total: u32, cuts: &[u32], overlap: u32) -> Vec<(u32, u32)> {
    let base = split_ranges(total, cuts);
    let mut ranges = Vec::with_capacity(base.len());
    let mut prev_start: Option<u32> = None;
    for (start, len) in base {
        let end = start + len;
        let adjusted_start = match prev_start {
            Some(prev) => start.saturating_sub(overlap).max(prev.saturating_add(1)),
            None => start,
        };
        prev_start = Some(adjusted_start);
        ranges.push((adjusted_start, end - adjusted_start));
    }
    ranges
}

/// 拷贝源帧的局部矩形区域为独立帧（坐标为帧内局部像素坐标）。
fn copy_subregion(
    frame: &CapturedFrame,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Option<CapturedFrame> {
    if width == 0 || height == 0 {
        return None;
    }
    let end_x = x.checked_add(width)?;
    let end_y = y.checked_add(height)?;
    if end_x > frame.width() || end_y > frame.height() {
        return None;
    }

    let src_stride = frame.width() as usize * 4;
    let dst_stride = width as usize * 4;
    let mut bgra = vec![0u8; dst_stride * height as usize];
    for row in 0..height as usize {
        let src_start = (y as usize + row) * src_stride + x as usize * 4;
        let dst_start = row * dst_stride;
        bgra[dst_start..dst_start + dst_stride]
            .copy_from_slice(&frame.bgra[src_start..src_start + dst_stride]);
    }

    let bounds = PhysicalRect::new(
        frame.bounds.x + x as i32,
        frame.bounds.y + y as i32,
        width,
        height,
    );
    CapturedFrame::new(bounds, bgra).ok()
}

fn axis_total(frame: &CapturedFrame, direction: SplitDirection) -> u32 {
    match direction {
        SplitDirection::Vertical => frame.height(),
        SplitDirection::Horizontal => frame.width(),
    }
}

/// 按 `(start, len)` 区间切帧；越界部分裁剪，空区间直接丢弃。
pub fn split_frame_ranges(
    frame: &CapturedFrame,
    direction: SplitDirection,
    ranges: &[(u32, u32)],
) -> Vec<CapturedFrame> {
    let total = axis_total(frame, direction);
    let mut fragments = Vec::with_capacity(ranges.len());
    for &(start, len) in ranges {
        if start >= total || len == 0 {
            continue;
        }
        let clipped_len = len.min(total - start);
        let fragment = match direction {
            SplitDirection::Vertical => copy_subregion(frame, 0, start, frame.width(), clipped_len),
            SplitDirection::Horizontal => {
                copy_subregion(frame, start, 0, clipped_len, frame.height())
            }
        };
        if let Some(fragment) = fragment {
            fragments.push(fragment);
        }
    }
    fragments
}

/// 按方向与分割线切帧；cuts 为空或全无效时返回 `vec![frame.clone()]`。
///
/// Vertical 沿 y 轴从上到下切，片段保持原宽度、`bounds.y = 原帧 y + start`、`bounds.x` 不变；
/// Horizontal 沿 x 轴从左到右切，片段保持原高度、`bounds.x = 原帧 x + start`、`bounds.y` 不变。
pub fn split_frame(
    frame: &CapturedFrame,
    direction: SplitDirection,
    cuts: &[u32],
) -> Vec<CapturedFrame> {
    let total = axis_total(frame, direction);
    if normalize_split_cuts(total, cuts).is_empty() {
        return vec![frame.clone()];
    }
    let ranges = split_ranges(total, cuts);
    split_frame_ranges(frame, direction, &ranges)
}

/// 与 [`split_frame`] 相同，但相邻片段按 `overlap` 像素重叠（见 [`split_ranges_with_overlap`]）。
pub fn split_frame_with_overlap(
    frame: &CapturedFrame,
    direction: SplitDirection,
    cuts: &[u32],
    overlap: u32,
) -> Vec<CapturedFrame> {
    let total = axis_total(frame, direction);
    if normalize_split_cuts(total, cuts).is_empty() {
        return vec![frame.clone()];
    }
    let ranges = split_ranges_with_overlap(total, cuts, overlap);
    split_frame_ranges(frame, direction, &ranges)
}

/// 网格等分：`rows` 行 × `cols` 列，行优先（先上后下、每行从左到右）；`rows`/`cols <= 1` 按 1 处理。
pub fn split_grid_equal(frame: &CapturedFrame, rows: u32, cols: u32) -> Vec<CapturedFrame> {
    let rows = rows.max(1);
    let cols = cols.max(1);
    let row_ranges = split_ranges(frame.height(), &equal_split_cuts(frame.height(), rows));
    let col_ranges = split_ranges(frame.width(), &equal_split_cuts(frame.width(), cols));
    let mut fragments = Vec::with_capacity(row_ranges.len().saturating_mul(col_ranges.len()));
    for &(y, height) in &row_ranges {
        for &(x, width) in &col_ranges {
            if let Some(fragment) = copy_subregion(frame, x, y, width, height) {
                fragments.push(fragment);
            }
        }
    }
    fragments
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern_frame(origin_x: i32, origin_y: i32, width: u32, height: u32) -> CapturedFrame {
        let mut bgra = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                bgra.extend_from_slice(&[
                    (x * 3 + y * 5 + 1) as u8,
                    (x * 7 + y * 11 + 2) as u8,
                    (x * 13 + y * 17 + 3) as u8,
                    0xFF,
                ]);
            }
        }
        CapturedFrame::new(PhysicalRect::new(origin_x, origin_y, width, height), bgra).unwrap()
    }

    /// 校验片段全局边界，并逐像素核对片段内容与源帧对应区域完全一致。
    fn assert_fragment_matches_source(
        source: &CapturedFrame,
        fragment: &CapturedFrame,
        expect_x: i32,
        expect_y: i32,
    ) {
        assert_eq!(fragment.bounds.x, expect_x);
        assert_eq!(fragment.bounds.y, expect_y);
        let offset_x = (fragment.bounds.x - source.bounds.x) as u32;
        let offset_y = (fragment.bounds.y - source.bounds.y) as u32;
        for row in 0..fragment.height() {
            for col in 0..fragment.width() {
                assert_eq!(
                    fragment.pixel_at_local(col, row),
                    source.pixel_at_local(offset_x + col, offset_y + row),
                    "pixel mismatch at local ({col}, {row}) of fragment {:?}",
                    fragment.bounds
                );
            }
        }
    }

    #[test]
    fn split_direction_keys_roundtrip() {
        assert_eq!(
            SplitDirection::from_key("vertical"),
            SplitDirection::Vertical
        );
        assert_eq!(
            SplitDirection::from_key("horizontal"),
            SplitDirection::Horizontal
        );
        assert_eq!(
            SplitDirection::from_key(" Horizontal "),
            SplitDirection::Horizontal
        );
        assert_eq!(
            SplitDirection::from_key("diagonal"),
            SplitDirection::Vertical
        );
        assert_eq!(SplitDirection::from_key(""), SplitDirection::Vertical);

        assert_eq!(SplitDirection::Vertical.as_key(), "vertical");
        assert_eq!(SplitDirection::Horizontal.as_key(), "horizontal");
        assert_eq!(
            SplitDirection::from_key(SplitDirection::Vertical.as_key()),
            SplitDirection::Vertical
        );
        assert_eq!(
            SplitDirection::from_key(SplitDirection::Horizontal.as_key()),
            SplitDirection::Horizontal
        );
    }

    #[test]
    fn normalize_split_cuts_sorts_dedups_and_filters_bounds() {
        assert_eq!(
            normalize_split_cuts(100, &[50, 0, 100, 25, 50, 99, 1, 101]),
            vec![1, 25, 50, 99]
        );
        assert_eq!(normalize_split_cuts(2, &[1]), vec![1]);
        assert_eq!(normalize_split_cuts(1, &[0, 1]), Vec::<u32>::new());
        assert_eq!(normalize_split_cuts(0, &[0, 1]), Vec::<u32>::new());
        assert_eq!(normalize_split_cuts(100, &[]), Vec::<u32>::new());
    }

    #[test]
    fn equal_split_cuts_floor_division_without_empty_ranges() {
        assert_eq!(equal_split_cuts(100, 3), vec![33, 66]);
        assert_eq!(equal_split_cuts(10, 4), vec![2, 5, 7]);
        assert_eq!(equal_split_cuts(2, 2), vec![1]);
        // 切分数多于像素数时去重，不会产生 0 长度区间。
        assert_eq!(equal_split_cuts(5, 10), vec![1, 2, 3, 4]);
        assert_eq!(equal_split_cuts(100, 1), Vec::<u32>::new());
        assert_eq!(equal_split_cuts(100, 0), Vec::<u32>::new());
        assert_eq!(equal_split_cuts(1, 3), Vec::<u32>::new());
        assert_eq!(equal_split_cuts(0, 3), Vec::<u32>::new());

        for total in 1u32..=12 {
            for parts in 0u32..=15 {
                let cuts = equal_split_cuts(total, parts);
                if parts <= 1 || total <= 1 {
                    assert!(cuts.is_empty());
                    continue;
                }
                assert!(cuts.len() <= (parts - 1) as usize);
                assert!(cuts.windows(2).all(|pair| pair[0] < pair[1]));
                assert!(cuts.iter().all(|&cut| (1..total).contains(&cut)));
                let ranges = split_ranges(total, &cuts);
                assert!(ranges.iter().all(|&(_, len)| len > 0));
                assert_eq!(ranges.iter().map(|&(_, len)| len).sum::<u32>(), total);
                let max = ranges.iter().map(|&(_, len)| len).max().unwrap();
                let min = ranges.iter().map(|&(_, len)| len).min().unwrap();
                assert!(
                    max - min <= 1,
                    "total={total} parts={parts} ranges={ranges:?}"
                );
            }
        }
    }

    #[test]
    fn percent_split_cuts_converts_and_normalizes() {
        assert_eq!(
            percent_split_cuts(200, &[25.0, 50.0, 75.0]),
            vec![50, 100, 150]
        );
        assert_eq!(percent_split_cuts(100, &[33.3, 66.6]), vec![33, 67]);
        // 乱序输入排序去重；0 / 100 / 负数 / 超界 / NaN 全部忽略。
        assert_eq!(
            percent_split_cuts(100, &[75.0, 25.0, 25.0, 0.0, 100.0, -10.0, 150.0, f32::NAN]),
            vec![25, 75]
        );
        // 四舍五入：total=5 时 30% = 1.5 → 2，70% = 3.5 → 4。
        assert_eq!(percent_split_cuts(5, &[30.0, 70.0]), vec![2, 4]);
        // 换算后落到 0 或 total 的位置被规范化丢弃。
        assert_eq!(percent_split_cuts(3, &[1.0, 50.0, 99.0]), vec![2]);
        assert_eq!(percent_split_cuts(1, &[50.0]), Vec::<u32>::new());
        assert_eq!(percent_split_cuts(0, &[50.0]), Vec::<u32>::new());
        assert_eq!(percent_split_cuts(100, &[]), Vec::<u32>::new());
    }

    #[test]
    fn split_ranges_produces_contiguous_non_overlapping_ranges() {
        assert_eq!(
            split_ranges(100, &[33, 66]),
            vec![(0, 33), (33, 33), (66, 34)]
        );
        assert_eq!(split_ranges(100, &[]), vec![(0, 100)]);
        assert_eq!(
            split_ranges(100, &[0, 100, 33, 33]),
            vec![(0, 33), (33, 67)]
        );
        assert_eq!(split_ranges(1, &[]), vec![(0, 1)]);
        assert_eq!(split_ranges(1, &[0, 1]), vec![(0, 1)]);
        assert_eq!(split_ranges(0, &[]), Vec::<(u32, u32)>::new());
        assert_eq!(split_ranges(0, &[1]), Vec::<(u32, u32)>::new());
    }

    #[test]
    fn split_ranges_with_overlap_expands_starts_and_caps_at_previous_start() {
        assert_eq!(
            split_ranges_with_overlap(100, &[33, 66], 0),
            split_ranges(100, &[33, 66])
        );
        assert_eq!(
            split_ranges_with_overlap(100, &[33, 66], 10),
            vec![(0, 33), (23, 43), (56, 44)]
        );
        assert_eq!(split_ranges_with_overlap(10, &[5], 2), vec![(0, 5), (3, 7)]);
        // 重叠超过前片长度时，起点最多退到上一片起点 + 1，每片仍非空。
        assert_eq!(
            split_ranges_with_overlap(10, &[4, 7], 100),
            vec![(0, 4), (1, 6), (2, 8)]
        );
        assert_eq!(split_ranges_with_overlap(1, &[], 100), vec![(0, 1)]);
        assert_eq!(
            split_ranges_with_overlap(0, &[], 100),
            Vec::<(u32, u32)>::new()
        );
        assert_eq!(
            split_ranges_with_overlap(10, &[0, 10, 5], 3),
            vec![(0, 5), (2, 8)]
        );

        for overlap in [0u32, 1, 3, 10, u32::MAX] {
            let ranges = split_ranges_with_overlap(13, &[2, 5, 12], overlap);
            assert!(ranges
                .iter()
                .all(|&(start, len)| len > 0 && start + len <= 13));
            assert!(ranges.windows(2).all(|pair| pair[0].0 < pair[1].0));
            assert_eq!(
                ranges.iter().map(|&(start, len)| start + len).max(),
                Some(13)
            );
        }
    }

    #[test]
    fn split_frame_vertical_cuts_along_y() {
        let frame = pattern_frame(100, 200, 6, 10);
        let parts = split_frame(&frame, SplitDirection::Vertical, &[3, 7]);
        assert_eq!(parts.len(), 3);
        let expected = [(0u32, 3u32), (3, 4), (7, 3)];
        for (fragment, &(start, len)) in parts.iter().zip(&expected) {
            assert_eq!(
                fragment.bounds,
                PhysicalRect::new(100, 200 + start as i32, 6, len)
            );
            assert_fragment_matches_source(&frame, fragment, 100, 200 + start as i32);
        }
        assert_eq!(parts[1].row_bytes(0), frame.row_bytes(3));
        assert_eq!(parts[2].row_bytes(2), frame.row_bytes(9));

        // 零分割线 / 全无效分割线：返回原帧副本。
        for cuts in [&[][..], &[0, 10, 42][..]] {
            let single = split_frame(&frame, SplitDirection::Vertical, cuts);
            assert_eq!(single.len(), 1);
            assert_eq!(single[0].bounds, frame.bounds);
            assert_eq!(single[0].bgra, frame.bgra);
        }
    }

    #[test]
    fn split_frame_horizontal_cuts_along_x() {
        let frame = pattern_frame(-5, 30, 8, 4);
        let parts = split_frame(&frame, SplitDirection::Horizontal, &[2, 5]);
        assert_eq!(parts.len(), 3);
        let expected = [(0u32, 2u32), (2, 3), (5, 3)];
        for (fragment, &(start, len)) in parts.iter().zip(&expected) {
            assert_eq!(
                fragment.bounds,
                PhysicalRect::new(-5 + start as i32, 30, len, 4)
            );
            assert_fragment_matches_source(&frame, fragment, -5 + start as i32, 30);
        }
    }

    #[test]
    fn split_frame_with_overlap_expands_rows_and_columns() {
        let frame = pattern_frame(0, 0, 4, 10);
        let parts = split_frame_with_overlap(&frame, SplitDirection::Vertical, &[4, 7], 2);
        let expected = [(0u32, 4u32), (2, 5), (5, 5)];
        assert_eq!(parts.len(), expected.len());
        for (fragment, &(start, len)) in parts.iter().zip(&expected) {
            assert_eq!(fragment.bounds, PhysicalRect::new(0, start as i32, 4, len));
            assert_fragment_matches_source(&frame, fragment, 0, start as i32);
        }
        assert_eq!(parts[1].row_bytes(0), frame.row_bytes(2));
        assert_eq!(parts[2].row_bytes(0), frame.row_bytes(5));

        // 极大 overlap 不越过上一片起点 + 1，不 panic 且每片非空。
        let huge = split_frame_with_overlap(&frame, SplitDirection::Vertical, &[4, 7], u32::MAX);
        let huge_expected = [(0u32, 4u32), (1, 6), (2, 8)];
        assert_eq!(huge.len(), huge_expected.len());
        for (fragment, &(start, len)) in huge.iter().zip(&huge_expected) {
            assert_eq!(fragment.bounds, PhysicalRect::new(0, start as i32, 4, len));
            assert_fragment_matches_source(&frame, fragment, 0, start as i32);
        }

        let wide = pattern_frame(2, 3, 8, 4);
        let columns = split_frame_with_overlap(&wide, SplitDirection::Horizontal, &[5], 2);
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0].bounds, PhysicalRect::new(2, 3, 5, 4));
        assert_eq!(columns[1].bounds, PhysicalRect::new(5, 3, 5, 4));
        assert_fragment_matches_source(&wide, &columns[0], 2, 3);
        assert_fragment_matches_source(&wide, &columns[1], 5, 3);
    }

    #[test]
    fn split_frame_ranges_clips_out_of_bounds() {
        let frame = pattern_frame(10, 20, 4, 5);
        let vertical = split_frame_ranges(
            &frame,
            SplitDirection::Vertical,
            &[(0, 2), (3, 10), (5, 2), (2, 0), (4, 1), (1, 0)],
        );
        assert_eq!(vertical.len(), 3);
        assert_eq!(vertical[0].bounds, PhysicalRect::new(10, 20, 4, 2));
        assert_eq!(vertical[1].bounds, PhysicalRect::new(10, 23, 4, 2));
        assert_eq!(vertical[2].bounds, PhysicalRect::new(10, 24, 4, 1));
        assert_fragment_matches_source(&frame, &vertical[0], 10, 20);
        assert_fragment_matches_source(&frame, &vertical[1], 10, 23);
        assert_fragment_matches_source(&frame, &vertical[2], 10, 24);

        let horizontal = split_frame_ranges(&frame, SplitDirection::Horizontal, &[(3, 5), (0, 10)]);
        assert_eq!(horizontal.len(), 2);
        assert_eq!(horizontal[0].bounds, PhysicalRect::new(13, 20, 1, 5));
        assert_eq!(horizontal[1].bounds, PhysicalRect::new(10, 20, 4, 5));
        assert_fragment_matches_source(&frame, &horizontal[0], 13, 20);
        assert_fragment_matches_source(&frame, &horizontal[1], 10, 20);

        assert!(split_frame_ranges(&frame, SplitDirection::Vertical, &[]).is_empty());
        assert!(split_frame_ranges(&frame, SplitDirection::Horizontal, &[(9, 3)]).is_empty());
    }

    #[test]
    fn split_frame_without_overlap_reassembles_to_source() {
        let frame = pattern_frame(11, 22, 9, 13);
        // 乱序、重复与越界 cuts 规范化后为 [3, 7, 12]。
        let vertical = split_frame(&frame, SplitDirection::Vertical, &[12, 3, 0, 3, 7, 13, 99]);
        let expected_rows = [(0u32, 3u32), (3, 4), (7, 5), (12, 1)];
        assert_eq!(vertical.len(), expected_rows.len());
        let mut rebuilt = Vec::new();
        for (fragment, &(start, len)) in vertical.iter().zip(&expected_rows) {
            assert_eq!(fragment.bounds.x, frame.bounds.x);
            assert_eq!(fragment.bounds.y, frame.bounds.y + start as i32);
            assert_eq!((fragment.width(), fragment.height()), (9, len));
            assert_fragment_matches_source(
                &frame,
                fragment,
                frame.bounds.x,
                frame.bounds.y + start as i32,
            );
            rebuilt.extend_from_slice(&fragment.bgra);
        }
        assert_eq!(rebuilt, frame.bgra);

        // 横向 cuts 规范化后为 [1, 4]（9 == width 无效被丢弃）。
        let horizontal = split_frame(&frame, SplitDirection::Horizontal, &[9, 1, 4, 4]);
        let expected_cols = [(0u32, 1u32), (1, 3), (4, 5)];
        assert_eq!(horizontal.len(), expected_cols.len());
        for (fragment, &(start, len)) in horizontal.iter().zip(&expected_cols) {
            assert_eq!(fragment.bounds.x, frame.bounds.x + start as i32);
            assert_eq!(fragment.bounds.y, frame.bounds.y);
            assert_eq!((fragment.width(), fragment.height()), (len, 13));
            assert_fragment_matches_source(
                &frame,
                fragment,
                frame.bounds.x + start as i32,
                frame.bounds.y,
            );
        }
        for row in 0..frame.height() {
            let mut row_bytes = Vec::new();
            for fragment in &horizontal {
                row_bytes.extend_from_slice(fragment.row_bytes(row).unwrap());
            }
            assert_eq!(row_bytes, frame.row_bytes(row).unwrap());
        }
    }

    #[test]
    fn split_frame_handles_one_pixel_and_edge_cases() {
        let one = pattern_frame(5, 6, 1, 1);
        for direction in [SplitDirection::Vertical, SplitDirection::Horizontal] {
            let no_cuts = split_frame(&one, direction, &[]);
            assert_eq!(no_cuts.len(), 1);
            assert_eq!(no_cuts[0].bounds, one.bounds);
            assert_eq!(no_cuts[0].bgra, one.bgra);

            let invalid = split_frame(&one, direction, &[0, 1, 99]);
            assert_eq!(invalid.len(), 1);
            assert_eq!(invalid[0].bgra, one.bgra);

            let overlapped = split_frame_with_overlap(&one, direction, &[], 99);
            assert_eq!(overlapped.len(), 1);
            assert_eq!(overlapped[0].bgra, one.bgra);

            let overlapped_cut = split_frame_with_overlap(&one, direction, &[1], 99);
            assert_eq!(overlapped_cut.len(), 1);
            assert_eq!(overlapped_cut[0].bgra, one.bgra);

            let ranges = split_frame_ranges(&one, direction, &[(0, 99)]);
            assert_eq!(ranges.len(), 1);
            assert_eq!(ranges[0].bgra, one.bgra);
        }

        let grid = split_grid_equal(&one, 3, 4);
        assert_eq!(grid.len(), 1);
        assert_eq!(grid[0].bounds, one.bounds);
        assert_eq!(grid[0].bgra, one.bgra);

        // 1px 宽长条与 1px 高长条。
        let tall = pattern_frame(1, 2, 1, 5);
        let parts = split_frame(&tall, SplitDirection::Vertical, &[2]);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].bounds, PhysicalRect::new(1, 2, 1, 2));
        assert_eq!(parts[1].bounds, PhysicalRect::new(1, 4, 1, 3));
        assert_fragment_matches_source(&tall, &parts[0], 1, 2);
        assert_fragment_matches_source(&tall, &parts[1], 1, 4);

        let wide = pattern_frame(3, 4, 5, 1);
        let parts = split_frame(&wide, SplitDirection::Horizontal, &[2]);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].bounds, PhysicalRect::new(3, 4, 2, 1));
        assert_eq!(parts[1].bounds, PhysicalRect::new(5, 4, 3, 1));
        assert_fragment_matches_source(&wide, &parts[0], 3, 4);
        assert_fragment_matches_source(&wide, &parts[1], 5, 4);
    }

    #[test]
    fn split_grid_equal_is_row_major_and_pixel_exact() {
        let frame = pattern_frame(20, 30, 7, 5);
        let cells = split_grid_equal(&frame, 2, 3);
        assert_eq!(cells.len(), 6);
        let expected = [
            (0u32, 0u32, 2u32, 2u32),
            (2, 0, 2, 2),
            (4, 0, 3, 2),
            (0, 2, 2, 3),
            (2, 2, 2, 3),
            (4, 2, 3, 3),
        ];
        for (cell, &(x, y, width, height)) in cells.iter().zip(&expected) {
            assert_eq!(
                cell.bounds,
                PhysicalRect::new(20 + x as i32, 30 + y as i32, width, height)
            );
            assert_fragment_matches_source(&frame, cell, 20 + x as i32, 30 + y as i32);
        }

        // rows/cols <= 1 按 1 处理。
        let single = split_grid_equal(&frame, 1, 1);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].bounds, frame.bounds);
        assert_eq!(single[0].bgra, frame.bgra);

        let zero = split_grid_equal(&frame, 0, 0);
        assert_eq!(zero.len(), 1);
        assert_eq!(zero[0].bounds, frame.bounds);
        assert_eq!(zero[0].bgra, frame.bgra);

        let one_row = split_grid_equal(&frame, 0, 3);
        assert_eq!(one_row.len(), 3);
        let expected_cols = [(0u32, 2u32), (2, 2), (4, 3)];
        for (cell, &(x, width)) in one_row.iter().zip(&expected_cols) {
            assert_eq!(cell.bounds, PhysicalRect::new(20 + x as i32, 30, width, 5));
            assert_fragment_matches_source(&frame, cell, 20 + x as i32, 30);
        }

        let one_col = split_grid_equal(&frame, 4, 1);
        assert_eq!(one_col.len(), 4);
        let expected_rows = [(0u32, 1u32), (1, 1), (2, 1), (3, 2)];
        for (cell, &(y, height)) in one_col.iter().zip(&expected_rows) {
            assert_eq!(cell.bounds, PhysicalRect::new(20, 30 + y as i32, 7, height));
            assert_fragment_matches_source(&frame, cell, 20, 30 + y as i32);
        }

        // 帧尺寸小于网格数时不留空片段。
        let tiny = pattern_frame(1, 1, 2, 2);
        let dense = split_grid_equal(&tiny, 5, 5);
        assert_eq!(dense.len(), 4);
        for cell in &dense {
            assert_eq!((cell.width(), cell.height()), (1, 1));
        }
    }
}
