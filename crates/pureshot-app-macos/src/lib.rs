//! PureShot macOS shell (MVP)。

#[cfg(target_os = "macos")]
mod annotation;
#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod app_config;
#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod config_store;
#[cfg(target_os = "macos")]
mod display;
#[cfg(target_os = "macos")]
mod history;
#[cfg(target_os = "macos")]
mod hotkey;
#[cfg(target_os = "macos")]
mod image_editor;
#[cfg(target_os = "macos")]
mod long_capture;
#[cfg(target_os = "macos")]
mod menu;
#[cfg(target_os = "macos")]
mod ocr;
#[cfg(target_os = "macos")]
mod overlay;
#[cfg(target_os = "macos")]
mod pin;
#[cfg(target_os = "macos")]
mod png;
#[cfg(target_os = "macos")]
mod record_result;
#[cfg(target_os = "macos")]
mod recording;
#[cfg(target_os = "macos")]
mod region_picker;
#[cfg(target_os = "macos")]
mod render;
pub mod selection;
#[cfg(target_os = "macos")]
pub mod selftest;
#[cfg(target_os = "macos")]
mod settings;
#[cfg(target_os = "macos")]
mod snap;
#[cfg(target_os = "macos")]
mod translate;
#[cfg(target_os = "macos")]
mod update_check;

/// 启动 macOS 菜单栏应用；非 macOS 目标不提供实现。
#[cfg(target_os = "macos")]
pub fn run() {
    app::run();
}
