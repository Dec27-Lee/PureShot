use pureshot_core::PhysicalRect;

use crate::text::{TextEngine, TextStyle};
use crate::theme::ToolbarTheme;

/// 计算选区左上角「宽 × 高」胶囊在单块显示器局部坐标系下的精确位置，供渲染与点击命中检测共享。
pub fn compute_region_pill_local_rect(
    sel: PhysicalRect,
    mb: PhysicalRect,
    scale: f32,
    label: &str,
    engine: &dyn TextEngine,
) -> Option<PhysicalRect> {
    let lx = sel.x - mb.x;
    let ly = sel.y - mb.y;
    let lw = sel.width as i32;
    let lh = sel.height as i32;
    if lx + lw <= 0 || lx >= mb.width as i32 || ly + lh <= 0 || ly >= mb.height as i32 {
        return None;
    }
    let pill_w = engine
        .measure_width(label, TextStyle::UiSemibold, scale)
        .ceil() as i32
        + (20.0 * scale).round() as i32;
    let pill_h = (26.0 * scale).round() as i32;
    let gap = (10.0 * scale).round() as i32;
    let pill_x = lx.clamp(8, (mb.width as i32 - pill_w - 8).max(8));
    let pill_y = if ly - pill_h - gap >= 8 {
        ly - pill_h - gap
    } else {
        ly + gap
    };
    Some(PhysicalRect::new(
        pill_x,
        pill_y,
        pill_w as u32,
        pill_h as u32,
    ))
}

/// 使用文本引擎精确测量白底圆角按键提示气泡的物理像素尺寸。
pub fn measure_tooltip(
    label: &str,
    keys: &[&str],
    scale: f32,
    engine: &dyn TextEngine,
) -> (i32, i32, i32, [i32; 3]) {
    let t = ToolbarTheme::for_scale(scale);
    let pad_x = t.tooltip_pad_x;
    let gap = (5.0 * t.scale).round() as i32;
    let tip_h = t.tooltip_h;
    let label_w = engine
        .measure_width(label, TextStyle::UiRegular, t.scale)
        .ceil() as i32
        + (4.0 * t.scale).round() as i32;

    let mut key_widths = [0i32; 3];
    let mut keys_total_w = 0i32;
    for (i, key) in keys.iter().take(3).enumerate() {
        let text_w = engine
            .measure_width(key, TextStyle::UiCaption, t.scale)
            .ceil() as i32;
        let kw = (text_w + (11.0 * t.scale).round() as i32).max((20.0 * t.scale).round() as i32);
        key_widths[i] = kw;
        keys_total_w += gap + kw;
    }

    let tip_w = pad_x * 2 + label_w + keys_total_w;
    (tip_w, tip_h, label_w, key_widths)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[derive(Debug)]
    struct RecordingEngine {
        width: f32,
        calls: RefCell<Vec<(String, TextStyle, f32)>>,
    }

    impl RecordingEngine {
        fn new(width: f32) -> Self {
            Self {
                width,
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl TextEngine for RecordingEngine {
        fn measure_width(&self, text: &str, style: TextStyle, scale: f32) -> f32 {
            self.calls
                .borrow_mut()
                .push((text.to_owned(), style, scale));
            self.width
        }
    }

    #[derive(Debug)]
    struct TooltipRecordingEngine {
        label_width: f32,
        key_width: f32,
        calls: RefCell<Vec<(String, TextStyle, f32)>>,
    }

    impl TooltipRecordingEngine {
        fn new(label_width: f32, key_width: f32) -> Self {
            Self {
                label_width,
                key_width,
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl TextEngine for TooltipRecordingEngine {
        fn measure_width(&self, text: &str, style: TextStyle, scale: f32) -> f32 {
            self.calls
                .borrow_mut()
                .push((text.to_owned(), style, scale));
            if text.is_empty() {
                0.0
            } else {
                match style {
                    TextStyle::UiRegular => self.label_width,
                    TextStyle::UiCaption => self.key_width,
                    other => panic!("unexpected tooltip style: {other:?}"),
                }
            }
        }
    }

    #[test]
    fn region_pill_uses_engine_and_preserves_ceil_and_flip() {
        let engine = RecordingEngine::new(12.34);
        let mb = PhysicalRect::new(100, 100, 500, 500);
        let top = compute_region_pill_local_rect(
            PhysicalRect::new(150, 300, 120, 80),
            mb,
            1.0,
            "120 × 80",
            &engine,
        );
        assert_eq!(top, Some(PhysicalRect::new(50, 164, 33, 26)));
        {
            let calls = engine.calls.borrow();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0.as_str(), "120 × 80");
            assert_eq!(calls[0].1, TextStyle::UiSemibold);
            assert_eq!(calls[0].2, 1.0);
        }

        let flip = compute_region_pill_local_rect(
            PhysicalRect::new(150, 110, 120, 80),
            mb,
            1.0,
            "120 × 80",
            &engine,
        );
        assert_eq!(flip, Some(PhysicalRect::new(50, 20, 33, 26)));
        assert_eq!(engine.calls.borrow().len(), 2);
    }

    #[test]
    fn region_pill_preserves_scale_rounding_and_monitor_edges() {
        let mb = PhysicalRect::new(0, 0, 500, 500);
        for (scale, expected) in [
            (1.0, PhysicalRect::new(50, 164, 30, 26)),
            (1.25, PhysicalRect::new(50, 154, 35, 33)),
            (1.5, PhysicalRect::new(50, 146, 40, 39)),
            (3.0, PhysicalRect::new(50, 92, 70, 78)),
        ] {
            let engine = RecordingEngine::new(10.0);
            let rect = compute_region_pill_local_rect(
                PhysicalRect::new(50, 200, 120, 80),
                mb,
                scale,
                "120 × 80",
                &engine,
            );
            assert_eq!(rect, Some(expected), "unexpected rect at scale {scale}");
            let calls = engine.calls.borrow();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].2, scale);
        }

        let engine = RecordingEngine::new(10.0);
        let left = compute_region_pill_local_rect(
            PhysicalRect::new(-5, 200, 20, 80),
            mb,
            1.0,
            "20 × 80",
            &engine,
        );
        assert_eq!(left, Some(PhysicalRect::new(8, 164, 30, 26)));
        let right = compute_region_pill_local_rect(
            PhysicalRect::new(480, 200, 10, 80),
            mb,
            1.0,
            "10 × 80",
            &engine,
        );
        assert_eq!(right, Some(PhysicalRect::new(462, 164, 30, 26)));
        let tiny = compute_region_pill_local_rect(
            PhysicalRect::new(0, 0, 10, 10),
            PhysicalRect::new(0, 0, 20, 20),
            1.0,
            "10 × 10",
            &engine,
        );
        assert_eq!(tiny, Some(PhysicalRect::new(8, 10, 30, 26)));
        assert_eq!(engine.calls.borrow().len(), 3);
    }

    #[test]
    fn region_pill_skips_measurement_for_invisible_selection() {
        let engine = RecordingEngine::new(10.0);
        let mb = PhysicalRect::new(100, 100, 500, 500);
        for sel in [
            PhysicalRect::new(0, 300, 10, 80),
            PhysicalRect::new(600, 300, 10, 80),
            PhysicalRect::new(150, 0, 120, 80),
            PhysicalRect::new(150, 600, 120, 80),
        ] {
            assert_eq!(
                compute_region_pill_local_rect(sel, mb, 1.0, "120 × 80", &engine),
                None
            );
        }
        assert_eq!(engine.calls.borrow().len(), 0);
    }

    #[test]
    fn tooltip_measurement_uses_engine_and_preserves_metric_rounding() {
        let engine = TooltipRecordingEngine::new(12.34, 10.01);
        let metrics = measure_tooltip("Label", &["Ctrl", "K"], 1.0, &engine);
        assert_eq!(metrics, (91, 30, 17, [22, 22, 0]));

        let calls = engine.calls.borrow();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0.as_str(), "Label");
        assert_eq!(calls[0].1, TextStyle::UiRegular);
        assert_eq!(calls[1].0.as_str(), "Ctrl");
        assert_eq!(calls[1].1, TextStyle::UiCaption);
        assert_eq!(calls[2].0.as_str(), "K");
        assert_eq!(calls[2].1, TextStyle::UiCaption);
        assert!(calls.iter().all(|call| call.2 == 1.0));
    }

    #[test]
    fn tooltip_measurement_preserves_scale_clamp_and_theme_metrics() {
        for (input, clamped, expected) in [
            (0.5, 1.0, (60, 30, 14, [21, 0, 0])),
            (1.25, 1.25, (72, 38, 15, [25, 0, 0])),
            (1.5, 1.5, (84, 45, 16, [30, 0, 0])),
            (3.0, 3.0, (157, 90, 22, [60, 0, 0])),
            (4.0, 3.0, (157, 90, 22, [60, 0, 0])),
        ] {
            let engine = TooltipRecordingEngine::new(10.0, 10.0);
            assert_eq!(
                measure_tooltip("Label", &["K"], input, &engine),
                expected,
                "unexpected metrics at input scale {input}"
            );
            let calls = engine.calls.borrow();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0].2, clamped);
            assert_eq!(calls[1].2, clamped);
        }
    }

    #[test]
    fn tooltip_measurement_preserves_key_cap_min_width_and_empty_inputs() {
        let empty_label = TooltipRecordingEngine::new(12.0, 10.0);
        assert_eq!(
            measure_tooltip("", &[], 1.0, &empty_label),
            (24, 30, 4, [0, 0, 0])
        );
        assert_eq!(empty_label.calls.borrow().len(), 1);

        let empty_key = TooltipRecordingEngine::new(10.0, 10.0);
        assert_eq!(
            measure_tooltip("Label", &[""], 1.0, &empty_key),
            (59, 30, 14, [20, 0, 0])
        );
        let calls = empty_key.calls.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].0.as_str(), "");
        assert_eq!(calls[1].1, TextStyle::UiCaption);
        drop(calls);

        let four_keys = TooltipRecordingEngine::new(10.0, 1.0);
        assert_eq!(
            measure_tooltip("L", &["A", "B", "C", "D"], 1.0, &four_keys),
            (109, 30, 14, [20, 20, 20])
        );
        let calls = four_keys.calls.borrow();
        let texts: Vec<&str> = calls.iter().map(|call| call.0.as_str()).collect();
        assert_eq!(texts, vec!["L", "A", "B", "C"]);
    }
}
