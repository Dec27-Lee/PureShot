//! 窗口/元素吸附：把屏幕窗口换算成覆盖层局部坐标，供鼠标悬停高亮与拖拽选区吸附。
//!
//! `capture::on_screen_windows()` 返回的窗口边界是 Quartz 全局坐标（主屏左上原点、
//! y 向下，单位点）；覆盖层铺满单台显示器，视图坐标同样是左上原点、y 向下。
//! 所以显示器局部坐标 = 全局坐标 - 显示器原点，Retina 由 AppKit 按点统一缩放。

use crate::capture::{self, WindowInfo};
use crate::display::DisplayInfo;

/// 参与吸附的最小窗口边长（点）：过滤状态栏图标、工具提示等碎片窗口。
const MIN_SNAP_SIZE: f64 = 16.0;

/// 一个可吸附的窗口；矩形使用所在显示器的局部点坐标。
#[derive(Clone, Debug, PartialEq)]
pub struct SnapTarget {
    /// `CGWindowID`。
    #[allow(dead_code)] // 当前只使用矩形与标签，窗口截图入口后续接入。
    pub window_id: u32,
    /// 显示器局部矩形：(x, y, 宽, 高)，单位点，左上原点。
    pub rect: (f64, f64, f64, f64),
    /// 所属应用名称。
    pub owner: String,
    /// 窗口标题；无标题或未获得标题权限时为空。
    pub title: String,
}

/// 列出指定显示器上的可吸附窗口，保持系统返回的层级顺序（前面的窗口在前）。
///
/// 显示器信息无效时返回空列表。
pub fn window_targets(display: &DisplayInfo) -> Vec<SnapTarget> {
    if !display_is_valid(display) {
        return Vec::new();
    }
    targets_from_windows(capture::on_screen_windows(), display)
}

/// 纯函数：把窗口全局边界换算成显示器局部坐标，裁剪并丢弃不可用窗口。
///
/// 层级顺序原样保留：靠前的窗口先返回，供 [`hit_test`] 取最上层窗口。
fn targets_from_windows(
    windows: impl IntoIterator<Item = WindowInfo>,
    display: &DisplayInfo,
) -> Vec<SnapTarget> {
    windows
        .into_iter()
        .filter_map(|window| {
            let rect = local_rect(window.bounds, display)?;
            Some(SnapTarget {
                window_id: window.window_id,
                rect,
                owner: window.owner,
                title: window.title,
            })
        })
        .collect()
}

/// 显示器边界是否可用于坐标换算。
fn display_is_valid(display: &DisplayInfo) -> bool {
    display.origin_x.is_finite()
        && display.origin_y.is_finite()
        && display.point_width.is_finite()
        && display.point_height.is_finite()
        && display.point_width > 0.0
        && display.point_height > 0.0
}

/// 全局窗口边界 → 显示器局部矩形；裁剪到显示器范围，过小或完全在屏外时返回 `None`。
fn local_rect(bounds: (f64, f64, f64, f64), display: &DisplayInfo) -> Option<(f64, f64, f64, f64)> {
    let (x, y, width, height) = bounds;
    if !x.is_finite()
        || !y.is_finite()
        || !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
    {
        return None;
    }
    let left = (x - display.origin_x).max(0.0);
    let top = (y - display.origin_y).max(0.0);
    let right = (x + width - display.origin_x).min(display.point_width);
    let bottom = (y + height - display.origin_y).min(display.point_height);
    let clipped_width = right - left;
    let clipped_height = bottom - top;
    if clipped_width < MIN_SNAP_SIZE || clipped_height < MIN_SNAP_SIZE {
        return None;
    }
    Some((left, top, clipped_width, clipped_height))
}

/// 返回最上层（列表靠前）包含该点的窗口下标。
///
/// 命中规则与覆盖层选区一致：左/上闭、右/下开。
pub fn hit_test(targets: &[SnapTarget], x: f64, y: f64) -> Option<usize> {
    targets.iter().position(|target| {
        let (left, top, width, height) = target.rect;
        x >= left && x < left + width && y >= top && y < top + height
    })
}

/// 拖拽选区时把四条边吸附到附近窗口的对应边。
///
/// 每条边只在 `threshold`（点）内吸附最近的对应边；未命中的边保持原值。
/// 吸附会让矩形翻转或塌陷时，该方向保留原始边界，避免出现负宽高。
pub fn snap_edges(
    rect: (f64, f64, f64, f64),
    targets: &[SnapTarget],
    threshold: f64,
) -> (f64, f64, f64, f64) {
    let (x, y, width, height) = rect;
    if targets.is_empty() || !threshold.is_finite() || threshold <= 0.0 {
        return rect;
    }
    let (left, top, right, bottom) = (x, y, x + width, y + height);
    let snapped_left = snap_value(left, targets.iter().map(|t| t.rect.0), threshold);
    let snapped_top = snap_value(top, targets.iter().map(|t| t.rect.1), threshold);
    let snapped_right = snap_value(
        right,
        targets.iter().map(|t| t.rect.0 + t.rect.2),
        threshold,
    );
    let snapped_bottom = snap_value(
        bottom,
        targets.iter().map(|t| t.rect.1 + t.rect.3),
        threshold,
    );

    let (left, right) = if snapped_left < snapped_right {
        (snapped_left, snapped_right)
    } else {
        (left, right)
    };
    let (top, bottom) = if snapped_top < snapped_bottom {
        (snapped_top, snapped_bottom)
    } else {
        (top, bottom)
    };
    (left, top, right - left, bottom - top)
}

/// 在 `threshold` 内取距离最近的候选边；没有候选时返回原值，同距离取列表中靠前者。
fn snap_value(value: f64, candidates: impl Iterator<Item = f64>, threshold: f64) -> f64 {
    let mut best: Option<(f64, f64)> = None;
    for candidate in candidates {
        if !candidate.is_finite() {
            continue;
        }
        let distance = (candidate - value).abs();
        if distance <= threshold && best.is_none_or(|(best_distance, _)| distance < best_distance) {
            best = Some((distance, candidate));
        }
    }
    best.map_or(value, |(_, candidate)| candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(origin: (f64, f64), size: (f64, f64)) -> DisplayInfo {
        DisplayInfo {
            display_id: 1,
            pixel_width: 3840,
            pixel_height: 2160,
            point_width: size.0,
            point_height: size.1,
            scale: 2.0,
            origin_x: origin.0,
            origin_y: origin.1,
            is_main: false,
        }
    }

    fn window(id: u32, bounds: (f64, f64, f64, f64)) -> WindowInfo {
        WindowInfo {
            window_id: id,
            owner: format!("App{id}"),
            title: format!("Window{id}"),
            bounds,
        }
    }

    fn target(id: u32, rect: (f64, f64, f64, f64)) -> SnapTarget {
        SnapTarget {
            window_id: id,
            rect,
            owner: String::new(),
            title: String::new(),
        }
    }

    #[test]
    fn window_targets_converts_global_bounds_to_local_points() {
        // 副屏可以位于主屏左上方，原点为负数。
        let display = display((-1920.0, -200.0), (1920.0, 1080.0));
        let targets = targets_from_windows(
            vec![
                window(7, (-1900.0, -180.0, 800.0, 600.0)),
                // 另一台显示器上的窗口，换算后完全在屏外。
                window(8, (0.0, 0.0, 1920.0, 1080.0)),
            ],
            &display,
        );
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].window_id, 7);
        assert_eq!(targets[0].rect, (20.0, 20.0, 800.0, 600.0));
        assert_eq!(targets[0].owner, "App7");
        assert_eq!(targets[0].title, "Window7");
    }

    #[test]
    fn window_targets_clips_partial_windows_and_drops_offscreen_ones() {
        let display = display((0.0, 0.0), (1920.0, 1080.0));
        let targets = targets_from_windows(
            vec![
                window(1, (-100.0, -50.0, 300.0, 200.0)),
                window(2, (1000.0, 900.0, 500.0, 500.0)),
                window(3, (1920.0, 100.0, 100.0, 100.0)),
                window(4, (100.0, 2000.0, 100.0, 100.0)),
            ],
            &display,
        );
        assert_eq!(
            targets
                .iter()
                .map(|t| (t.window_id, t.rect))
                .collect::<Vec<_>>(),
            vec![
                (1, (0.0, 0.0, 200.0, 150.0)),
                (2, (1000.0, 900.0, 500.0, 180.0)),
            ]
        );
    }

    #[test]
    fn window_targets_drops_windows_smaller_than_minimum() {
        let display = display((0.0, 0.0), (1920.0, 1080.0));
        let targets = targets_from_windows(
            vec![
                window(1, (10.0, 10.0, 15.0, 100.0)),
                window(2, (10.0, 10.0, 100.0, 15.9)),
                window(3, (10.0, 10.0, 16.0, 16.0)),
            ],
            &display,
        );
        assert_eq!(
            targets.iter().map(|t| t.window_id).collect::<Vec<_>>(),
            vec![3]
        );
    }

    #[test]
    fn window_targets_keeps_layer_order() {
        let display = display((0.0, 0.0), (1920.0, 1080.0));
        let targets = targets_from_windows(
            vec![
                window(30, (0.0, 0.0, 500.0, 500.0)),
                window(20, (10.0, 10.0, 400.0, 400.0)),
                window(10, (20.0, 20.0, 300.0, 300.0)),
            ],
            &display,
        );
        assert_eq!(
            targets.iter().map(|t| t.window_id).collect::<Vec<_>>(),
            vec![30, 20, 10]
        );
    }

    #[test]
    fn hit_test_returns_topmost_window() {
        let targets = vec![
            target(1, (100.0, 100.0, 300.0, 300.0)), // 最上层
            target(2, (200.0, 200.0, 300.0, 300.0)),
        ];
        assert_eq!(hit_test(&targets, 250.0, 250.0), Some(0));
        assert_eq!(hit_test(&targets, 450.0, 450.0), Some(1));
        assert_eq!(hit_test(&targets, 50.0, 50.0), None);
        // 右/下边界为开区间，与选区命中规则一致。
        assert_eq!(hit_test(&targets, 400.0, 400.0), Some(1));
        assert_eq!(hit_test(&targets, 500.0, 500.0), None);
    }

    #[test]
    fn snap_edges_snaps_all_four_edges_to_nearest_targets() {
        let targets = vec![
            target(1, (102.0, 104.0, 90.0, 90.0)),
            target(2, (180.0, 90.0, 126.0, 114.0)),
        ];
        let snapped = snap_edges((100.0, 100.0, 200.0, 100.0), &targets, 8.0);
        // 左 2pt、上 4pt、右 6pt、下 4pt 全部命中。
        assert_eq!(snapped, (102.0, 104.0, 204.0, 100.0));
    }

    #[test]
    fn snap_edges_picks_nearest_candidate_within_threshold() {
        let targets = vec![
            target(1, (95.0, 300.0, 10.0, 10.0)),  // 左边距离 5pt
            target(2, (103.0, 300.0, 10.0, 10.0)), // 左边距离 3pt，更近
        ];
        let snapped = snap_edges((100.0, 200.0, 100.0, 50.0), &targets, 8.0);
        assert_eq!(snapped, (103.0, 200.0, 97.0, 50.0));
    }

    #[test]
    fn snap_edges_leaves_edges_outside_threshold_unchanged() {
        let targets = vec![target(1, (109.1, 91.1, 199.0, 118.0))];
        // 四条边距离依次为 9.1、8.9、8.1、9.1pt，都超出 8pt 阈值。
        let rect = (100.0, 100.0, 200.0, 100.0);
        assert_eq!(snap_edges(rect, &targets, 8.0), rect);
    }

    #[test]
    fn snap_edges_returns_input_without_targets_or_positive_threshold() {
        let rect = (10.0, 20.0, 30.0, 40.0);
        assert_eq!(snap_edges(rect, &[], 8.0), rect);
        // 非正阈值不吸附。
        let targets = vec![target(1, (10.0, 20.0, 30.0, 40.0))];
        assert_eq!(snap_edges(rect, &targets, 0.0), rect);
    }

    #[test]
    fn snap_edges_keeps_original_edges_when_snap_would_invert() {
        // 2pt 宽的极小选区：左边被吸到 106、右边被吸到 99，翻转时保留原始水平边界。
        let targets = vec![
            target(1, (106.0, 300.0, 10.0, 10.0)),
            target(2, (89.0, 300.0, 10.0, 10.0)),
        ];
        let snapped = snap_edges((100.0, 100.0, 2.0, 2.0), &targets, 8.0);
        assert_eq!(snapped, (100.0, 100.0, 2.0, 2.0));
    }
}
