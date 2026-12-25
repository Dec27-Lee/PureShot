use pureshot_core::PhysicalRect;

use crate::config::AppConfig;
use crate::floating_ui::{draw_panel_card, ButtonVariant};
use crate::ui_theme::ThemeMode;

use super::super::controls::{PageCtx, PathAction, PathKind};
use super::super::{ControlId, DropdownId, HISTORY_LIMIT_OPTIONS};
use super::TabView;

/// 「通用」页：按 CC Switch 拆成常规、外观、数据三组。
pub(super) fn render_system_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let gap = (32.0 * s).round() as i32;

    // 常规：启动行为
    cy = ctx.group_title(cy, "常规");
    let card_h = pt.card_pad_y * 2 + pt.row_h * 2;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.switch_row(
        ry,
        "开机后自动启动 PureShot",
        Some("把 PureShot 加入当前用户登录启动项，登录 Windows 后自动在后台运行。"),
        cfg.auto_start,
        ControlId::CheckAutoStart,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "启动时显示通知",
        Some("启动进入系统托盘后弹出一条提示，确认程序已经在后台待命。"),
        cfg.notify_on_startup,
        ControlId::CheckStartupNotification,
        false,
    );
    cy += card_h + gap;

    // 外观：明暗模式
    cy = ctx.group_title(cy, "外观");
    let card_h = pt.card_pad_y * 2 + pt.row_h;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mode = ThemeMode::from_key(&cfg.ui_theme);
    let options = [
        (ThemeMode::System.label(), mode == ThemeMode::System),
        (ThemeMode::Light.label(), mode == ThemeMode::Light),
        (ThemeMode::Dark.label(), mode == ThemeMode::Dark),
    ];
    ctx.segmented_row(
        cy + pt.card_pad_y,
        "明暗模式",
        Some("只影响设置中心的外观；跟随系统时随 Windows 的「应用模式」自动切换。"),
        &options,
        &[
            ControlId::ThemeSegment(0),
            ControlId::ThemeSegment(1),
            ControlId::ThemeSegment(2),
        ],
        false,
    );
    cy += card_h + gap;

    // 数据：截图历史、数据目录，以及原「关于」页的导出日志
    cy = ctx.group_title(cy, "数据");
    let card_h = pt.card_pad_y * 2 + pt.row_h * 3;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    let limit_label = HISTORY_LIMIT_OPTIONS
        .iter()
        .find(|(v, _)| *v == cfg.history_limit)
        .map(|(_, l)| *l)
        .unwrap_or("保留 50 条（推荐）");
    ctx.dropdown_row(
        ry,
        "截图历史保留条数",
        Some("截图历史中心最多保留的截图数量，超出后自动清理最旧的记录。"),
        limit_label,
        DropdownId::HistoryLimit,
        true,
    );
    ry += pt.row_h;

    let is_custom_dir = AppConfig::is_custom_data_dir();
    let data_dir = AppConfig::app_data_dir().to_string_lossy().into_owned();
    ctx.path_row(
        ry,
        "配置与数据目录",
        Some("配置文件与截图历史保存在此目录；可迁移到其他磁盘位置。"),
        PathKind::Folder,
        &data_dir,
        "",
        PathAction::pick_folder(ControlId::BrowseDataDir),
        Some(PathAction::reset(ControlId::ResetDataDir, is_custom_dir)),
        true,
    );
    ry += pt.row_h;

    ctx.action_row(
        ry,
        "导出运行日志",
        Some("把运行日志导出为文本文件，便于排查问题或在反馈时附上。"),
        "导出日志",
        108.0,
        ButtonVariant::Secondary,
        false,
        ControlId::ExportLog,
        false,
    );

    cy + card_h
}
