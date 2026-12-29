//! PureShot 共享 UI 基础模块。
//!
//! 当前批次仅包含与操作系统窗口、文本后端解耦的叶子模块。
//! 坐标与像素帧类型继续由 `pureshot-core` 提供，不在此处重复定义。

pub mod canvas;
pub mod color_picker;
pub mod config;
pub mod layout;
pub mod render;
pub mod save_name;
pub mod selection_aspect;
pub mod size_editor;
pub mod text;
pub mod theme;
pub mod visual_regions;
