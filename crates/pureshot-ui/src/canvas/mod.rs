//! 共享标注模型与纯内存像素处理。

pub mod geometry;
pub mod model;
mod mosaic;

pub use model::*;
pub use mosaic::draw_mosaic_annotation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokeMode {
    Rect,
    Brush,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MosaicEffect {
    Pixelate,
    Blur,
}

impl MosaicEffect {
    pub const ALL: [Self; 2] = [Self::Pixelate, Self::Blur];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pixelate => "马赛克",
            Self::Blur => "高斯模糊",
        }
    }
}
