//! 设置中心各分页内容绘制模块。
//!
//! 按侧边栏分页拆分为 9 个独立函数，统一采用「分组标题 + 分组卡片」布局：
//! 卡片内每行左侧为配置项名称（可带问号说明），右侧为下拉框 / 开关 / 分段切换 /
//! 输入框 / 操作按钮；目录类配置使用单行路径槽加尾部图标按钮。
//!
//! - 通用（开机自启、启动通知、明暗模式、历史条数、数据目录）；
//! - 截图与贴图（快捷键提示卡、元素吸附、选区宽高比、贴图光晕/双击/置顶）；
//! - 标注（快捷色板、默认线宽/字号/圆角/描边、水印文案/角度/不透明度与重置）；
//! - 保存（自动保存、保存目录、文件名模板、文件名前缀、历史保留策略）；
//! - 文字识别（引擎与状态、识别后动作、Windows 回退、本地/PP-OCR/AI 参数）；
//! - 翻译（方式、目标语言、免 Key 渠道、AI 模型配置）；
//! - 快捷键（全局热键录制与重置、内置快捷键参考表）；
//! - 配置迁移（导出配置、导入配置）；
//! - 关于（版本信息、检查更新、更新频率、常用动作）。

mod annotation;
mod capture;
mod misc;
mod ocr;
mod save;
mod shortcuts;
mod system;
mod translate;

use crate::config::AppConfig;

use super::controls::PageCtx;
use super::{ActiveHotkeys, HotkeyTarget, SettingsTab};

/// 供分页绘制只读访问的运行时状态视图（解耦对 `SettingsState` 内部可变字段的借用冲突）。
pub(super) struct TabView<'a> {
    pub config: &'a AppConfig,
    pub active_hotkeys: &'a ActiveHotkeys,
    pub recording_hotkey: Option<HotkeyTarget>,
    pub show_ai_api_key: bool,
    pub ai_testing: bool,
    pub ai_test_status: Option<&'a (bool, String)>,
    /// AI 档案名称输入框草稿。
    pub ai_profile_name_input: &'a str,
    pub show_translate_api_key: bool,
    pub translate_testing: bool,
    pub translate_test_status: Option<&'a (bool, String)>,
    pub update_checking: bool,
    pub update_installing: bool,
    pub update_available: Option<&'a str>,
    pub download_progress: Option<crate::updater::DownloadProgress>,
    /// 是否处于「恢复默认」二次确认状态（关于页按钮文案据此切换）。
    pub confirm_reset: bool,
}

/// 分发绘制当前激活的设置分页，返回内容区底部的逻辑 Y 坐标（用于计算滚动高度）。
pub(super) fn render_active_tab(
    tab: SettingsTab,
    ctx: &mut PageCtx<'_, '_>,
    view: &TabView<'_>,
    start_y: i32,
) -> i32 {
    match tab {
        SettingsTab::System => system::render_system_tab(ctx, view, start_y),
        SettingsTab::Capture => capture::render_capture_tab(ctx, view, start_y),
        SettingsTab::Annotation => annotation::render_annotation_tab(ctx, view, start_y),
        SettingsTab::Save => save::render_save_tab(ctx, view, start_y),
        SettingsTab::Ocr => ocr::render_ocr_tab(ctx, view, start_y),
        SettingsTab::Translate => translate::render_translate_tab(ctx, view, start_y),
        SettingsTab::Shortcuts => shortcuts::render_shortcuts_tab(ctx, view, start_y),
        SettingsTab::ConfigMigration => misc::render_config_migration_tab(ctx, start_y),
        SettingsTab::About => misc::render_about_tab(ctx, view, start_y),
    }
}
