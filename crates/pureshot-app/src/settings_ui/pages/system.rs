use pureshot_core::PhysicalRect;

use crate::config::AppConfig;
use crate::floating_ui::{draw_panel_card, ButtonVariant};

use super::super::controls::{PageCtx, PathAction, PathKind};
use super::super::{ControlId, DropdownId, HISTORY_LIMIT_OPTIONS};
use super::TabView;

pub(super) fn render_system_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    let cfg = view.config;
    let path_h = ctx.path_row_height();

    let card_h = pt.card_pad_y * 2 + pt.row_h * 3 + path_h;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.checkbox_row(
        ry,
        "开机后自动启动 PureShot（当前用户）",
        true,
        cfg.auto_start,
        ControlId::CheckAutoStart,
        true,
    );
    ry += pt.row_h;

    ctx.checkbox_row(
        ry,
        "启动时显示通知",
        true,
        cfg.notify_on_startup,
        ControlId::CheckStartupNotification,
        true,
    );
    ry += pt.row_h;

    let limit_label = HISTORY_LIMIT_OPTIONS
        .iter()
        .find(|(v, _)| *v == cfg.history_limit)
        .map(|(_, l)| *l)
        .unwrap_or("保留 50 条（推荐）");
    ctx.dropdown_row(
        ry,
        "截图历史保留条数",
        limit_label,
        DropdownId::HistoryLimit,
        true,
    );
    ry += pt.row_h;

    let is_custom_dir = AppConfig::is_custom_data_dir();
    let data_dir = AppConfig::app_data_dir().to_string_lossy().into_owned();
    let actions = [
        PathAction {
            label: "更改...",
            id: ControlId::BrowseDataDir,
            variant: ButtonVariant::Secondary,
            disabled: false,
            width_dp: 68.0,
        },
        PathAction {
            label: "打开",
            id: ControlId::OpenConfigDir,
            variant: ButtonVariant::Primary,
            disabled: false,
            width_dp: 58.0,
        },
        PathAction {
            label: "恢复默认",
            id: ControlId::ResetDataDir,
            variant: ButtonVariant::Secondary,
            disabled: !is_custom_dir,
            width_dp: 80.0,
        },
    ];
    ctx.path_preview_row(
        ry,
        "配置与数据目录",
        PathKind::Folder,
        &data_dir,
        "",
        &actions,
        false,
    );

    cy + card_h
}
