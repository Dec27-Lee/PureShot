//! PureShot macOS shell (MVP)。

#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod overlay;
#[cfg(target_os = "macos")]
mod png;
pub mod selection;
#[cfg(target_os = "macos")]
pub mod selftest;

/// 启动 macOS 菜单栏应用；非 macOS 目标不提供实现。
#[cfg(target_os = "macos")]
pub fn run() {
    app::run();
}
