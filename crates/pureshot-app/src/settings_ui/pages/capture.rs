use pureshot_core::PhysicalRect;

use crate::floating_ui::draw_panel_card;

use super::super::controls::PageCtx;
use super::super::{
    ControlId, DropdownId, PIN_CARD_STYLE_OPTIONS, PIN_DBLCLK_OPTIONS, SNAP_MODE_OPTIONS,
};
use super::TabView;

/// 「截图与贴图」页：截图辅助一组，桌面贴图行为一组。
pub(super) fn render_capture_tab(
    ctx: &mut PageCtx<'_, '_>,
    view: &TabView<'_>,
    mut cy: i32,
) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let gap = (32.0 * s).round() as i32;

    // 截图：提示卡与元素吸附
    cy = ctx.group_title(cy, "截图");
    let card_h = pt.card_pad_y * 2 + pt.row_h * 2;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.switch_row(
        ry,
        "快捷键提示卡",
        Some("唤起截图时在屏幕角落显示全局快捷键提示，提示卡会自动避让鼠标位置。"),
        cfg.show_shortcut_guide,
        ControlId::CheckShowGuide,
        true,
    );
    ry += pt.row_h;

    let snap_label = SNAP_MODE_OPTIONS
        .iter()
        .find(|(v, _)| *v == cfg.default_window_snap)
        .map(|(_, l)| *l)
        .unwrap_or("智能最小 UI 元素（推荐）");
    ctx.dropdown_row(
        ry,
        "元素吸附模式",
        Some("框选时自动吸附到窗口或界面元素；智能模式可识别按钮、输入框等小元素。"),
        snap_label,
        DropdownId::SnapMode,
        false,
    );
    cy += card_h + gap;

    // 贴图：边框光晕、双击操作与默认置顶
    cy = ctx.group_title(cy, "贴图");
    let card_h = pt.card_pad_y * 2 + pt.row_h * 3;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    let pin_style_label = PIN_CARD_STYLE_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.pin_card_style)
        .map(|(_, l)| *l)
        .unwrap_or("主题色光晕（推荐）");
    ctx.dropdown_row(
        ry,
        "贴图边框与光晕",
        Some("贴图窗口边缘的高亮样式：主题色光晕更醒目，极简灰影更低调。"),
        pin_style_label,
        DropdownId::PinCardStyle,
        true,
    );
    ry += pt.row_h;

    let pin_dbl_label = PIN_DBLCLK_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.pin_double_click)
        .map(|(_, l)| *l)
        .unwrap_or("关闭贴图（默认）");
    ctx.dropdown_row(
        ry,
        "双击贴图操作",
        Some("双击贴在桌面上的截图时执行的动作。"),
        pin_dbl_label,
        DropdownId::PinDoubleClick,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "新建贴图时默认置顶",
        Some("新贴出的截图窗口默认显示在其他窗口上方；可在贴图右键菜单单独切换。"),
        cfg.pin_default_topmost,
        ControlId::CheckPinTopmost,
        false,
    );

    cy + card_h
}
