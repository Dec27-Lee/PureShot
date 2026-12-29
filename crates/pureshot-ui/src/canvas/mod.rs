//! 共享标注模型与纯内存像素处理。

pub mod frame_style;
pub mod geometry;
pub mod model;
mod mosaic;
pub mod session_io;
pub mod transform;

pub use frame_style::*;
pub use model::*;
pub use mosaic::draw_mosaic_annotation;
pub use session_io::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokeMode {
    Rect,
    Brush,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MosaicEffect {
    Pixelate,
    Blur,
    Grayscale,
    Invert,
    Emboss,
    Brightness,
}

impl MosaicEffect {
    pub const ALL: [Self; 6] = [
        Self::Pixelate,
        Self::Blur,
        Self::Grayscale,
        Self::Invert,
        Self::Emboss,
        Self::Brightness,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pixelate => "马赛克",
            Self::Blur => "高斯模糊",
            Self::Grayscale => "灰度",
            Self::Invert => "反色",
            Self::Emboss => "浮雕",
            Self::Brightness => "亮度",
        }
    }
}
