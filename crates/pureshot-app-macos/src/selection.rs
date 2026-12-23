//! 选区几何：纯逻辑，任何平台都可测试。
//!
//! 覆盖窗坐标使用「视图坐标（左上为原点、y 向下）」；截图 CGImage 像素
//! 坐标同样是左上原点。Retina 屏上视图坐标是逻辑点，像素坐标 = 点 × scale。

/// 简单矩形（左上原点，y 向下），单位由调用方决定（点或像素）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.width < 1.0 || self.height < 1.0
    }

    /// 由拖拽的两个角点构造并规范化到 0..=bounds 内。
    pub fn from_drag(a: (f64, f64), b: (f64, f64), bounds: Rect) -> Self {
        let x0 = a.0.min(b.0).max(bounds.x);
        let y0 = a.1.min(b.1).max(bounds.y);
        let x1 = a.0.max(b.0).min(bounds.x + bounds.width);
        let y1 = a.1.max(b.1).min(bounds.y + bounds.height);
        Self::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }

    /// 逻辑点矩形换算为像素矩形（四舍五入，最小 1×1），并裁剪到像素边界。
    pub fn to_pixels(&self, scale: f64, pixel_bounds: Rect) -> Self {
        self.to_pixels_xy(scale, scale, pixel_bounds)
    }

    /// 分别按水平/垂直缩放换算（兼容非整数缩放的显示器），四舍五入、最小 1×1 并裁剪。
    pub fn to_pixels_xy(&self, scale_x: f64, scale_y: f64, pixel_bounds: Rect) -> Self {
        let round = |v: f64| v.round();
        let x = round(self.x * scale_x);
        let y = round(self.y * scale_y);
        let w = round(self.width * scale_x).max(1.0);
        let h = round(self.height * scale_y).max(1.0);
        let x = x.clamp(
            pixel_bounds.x,
            (pixel_bounds.x + pixel_bounds.width - 1.0).max(0.0),
        );
        let y = y.clamp(
            pixel_bounds.y,
            (pixel_bounds.y + pixel_bounds.height - 1.0).max(0.0),
        );
        let w = w.min(pixel_bounds.x + pixel_bounds.width - x).max(1.0);
        let h = h.min(pixel_bounds.y + pixel_bounds.height - y).max(1.0);
        Self::new(x, y, w, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_normalizes_and_clamps_to_bounds() {
        let bounds = Rect::new(0.0, 0.0, 800.0, 600.0);
        let rect = Rect::from_drag((700.0, 500.0), (-20.0, 20.0), bounds);
        assert_eq!(rect, Rect::new(0.0, 20.0, 700.0, 480.0));

        let reverse = Rect::from_drag((300.0, 400.0), (100.0, 100.0), bounds);
        assert_eq!(reverse, Rect::new(100.0, 100.0, 200.0, 300.0));
    }

    #[test]
    fn zero_size_drag_is_empty() {
        let bounds = Rect::new(0.0, 0.0, 800.0, 600.0);
        assert!(Rect::from_drag((10.0, 10.0), (10.0, 10.0), bounds).is_empty());
        assert!(Rect::from_drag((10.0, 10.0), (10.5, 40.0), bounds).is_empty());
    }

    #[test]
    fn retina_pixel_conversion_rounds_and_clamps() {
        let pixels = Rect::new(0.0, 0.0, 3024.0, 1964.0);
        let rect = Rect::new(10.4, 20.6, 100.2, 50.4);
        assert_eq!(
            rect.to_pixels(2.0, pixels),
            Rect::new(21.0, 41.0, 200.0, 101.0)
        );
        // 右下角超出画面时裁剪到剩余像素。
        let edge = Rect::new(1450.0, 950.0, 100.0, 100.0);
        let converted = edge.to_pixels(2.0, pixels);
        assert_eq!(converted.x, 2900.0);
        assert_eq!(converted.y, 1900.0);
        assert_eq!(converted.width, 124.0);
        assert_eq!(converted.height, 64.0);
    }

    #[test]
    fn one_pixel_minimum_for_tiny_selection() {
        let pixels = Rect::new(0.0, 0.0, 100.0, 100.0);
        let rect = Rect::from_drag(
            (10.0, 10.0),
            (10.2, 10.2),
            Rect::new(0.0, 0.0, 100.0, 100.0),
        );
        // 拖拽不足 1 点会被视为无效选区（覆盖窗会直接取消）；
        // 像素换算本身仍保证最小 1×1，避免裁出 0 尺寸图。
        assert!(rect.is_empty());
        let converted = rect.to_pixels(2.0, pixels);
        assert_eq!(converted.width, 1.0);
        assert_eq!(converted.height, 1.0);
    }
}
