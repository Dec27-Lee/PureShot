use pureshot_core::PhysicalRect;

use crate::floating_ui::{draw_modern_button, draw_panel_card, ButtonStyle, ButtonVariant};
use crate::icons::{draw_app_icon, draw_external_link_icon, draw_github_icon, draw_reset_icon};
use crate::text::{measure_text_width, TextAlign, TextRun, TextStyle};
use crate::theme::WHITE;
use crate::updater::CURRENT_VERSION;

use super::super::controls::PageCtx;
use super::super::{ControlId, DropdownId, HitItem, UPDATE_INTERVAL_OPTIONS};
use super::TabView;

/// 「配置迁移」页：导出与导入配置文件。
pub(super) fn render_config_migration_tab(ctx: &mut PageCtx<'_, '_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    // 只有一个分组时不展示分组标题。
    let card_h = pt.card_pad_y * 2 + pt.row_h * 2;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;
    ctx.action_row(
        ry,
        "导出当前配置",
        Some("把当前全部设置导出为 TOML 文件；AI API Key 会被清空，适合备份或分享。"),
        "导出配置",
        108.0,
        ButtonVariant::Primary,
        false,
        ControlId::ExportConfig,
        true,
    );
    ry += pt.row_h;
    ctx.action_row(
        ry,
        "导入配置文件",
        Some("从之前导出的 TOML 文件恢复设置，导入后立即生效。"),
        "导入配置",
        108.0,
        ButtonVariant::Secondary,
        false,
        ControlId::ImportConfig,
        false,
    );
    cy + card_h
}

/// 关于页按钮的前置图标。
#[derive(Clone, Copy)]
enum AboutIcon {
    Refresh,
    Github,
    ExternalLink,
}

/// 绘制「线框 / 强调色 + 可选前置图标」的关于页按钮；有图标时文字与图标整体居中。
#[allow(clippy::too_many_arguments)]
fn draw_about_button(
    ctx: &mut PageCtx<'_, '_>,
    rect: PhysicalRect,
    label: &str,
    icon: Option<AboutIcon>,
    variant: ButtonVariant,
    disabled: bool,
    disabled_tip: &'static str,
    id: ControlId,
) {
    let pt = ctx.pt;
    let s = ctx.scale();
    draw_modern_button(
        ctx.surface,
        rect,
        label,
        ButtonStyle {
            variant,
            hovered: ctx.hovered == Some(id),
            disabled,
        },
        pt,
        ctx.texts,
    );

    if let Some(icon) = icon {
        let icon_sz = (14.0 * s).round() as i32;
        let icon_gap = (6.0 * s).round() as i32;
        let text_w = measure_text_width(label, TextStyle::UiLabel, s).ceil() as i32;
        let group_w = icon_sz + icon_gap + text_w;
        let start_x = rect.x + (rect.width as i32 - group_w) / 2;
        if let Some(run) = ctx.texts.last_mut() {
            // 按钮文字原本在整钮居中，这里右移图标宽度，让图标 + 文字作为整体居中。
            run.x = start_x + icon_sz + icon_gap;
            run.width = text_w;
        }
        let color = if disabled {
            pt.text_disabled
        } else if variant == ButtonVariant::Primary {
            WHITE
        } else {
            pt.text_primary
        };
        let cx = start_x as f32 + icon_sz as f32 * 0.5;
        let cy = rect.y as f32 + rect.height as f32 * 0.5;
        match icon {
            AboutIcon::Refresh => draw_reset_icon(ctx.surface, cx, cy, s, color),
            AboutIcon::Github => draw_github_icon(ctx.surface, cx, cy, icon_sz as f32, color),
            AboutIcon::ExternalLink => {
                draw_external_link_icon(ctx.surface, cx, cy, icon_sz as f32, color)
            }
        }
    }

    if disabled {
        ctx.disabled_tip(rect, disabled_tip);
    } else {
        ctx.hits.push(HitItem { id, rect });
    }
}

/// 「关于」页：对齐 CC Switch，单张卡片内放品牌、更新频率与动作按钮（恢复默认并入动作行）。
pub(super) fn render_about_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let ix = ctx.inner_x();
    let iw = ctx.inner_w();
    let pad_y = (14.0 * s).round() as i32;
    let btn_gap = (8.0 * s).round() as i32;
    let icon_size = (44.0 * s).round().max(1.0) as i32;
    let header_h = icon_size.max(pt.btn_h) + pad_y * 2;

    // 动作按钮固定宽度、从左到右排列，不再撑满整行；「恢复默认」合并到同一行。
    // 「打开目录」「导出日志」已移到「通用 → 数据」。
    let actions: [(&str, ControlId, Option<AboutIcon>); 2] = [
        (
            "开源仓库",
            ControlId::OpenRepository,
            Some(AboutIcon::Github),
        ),
        (
            "反馈问题",
            ControlId::OpenIssue,
            Some(AboutIcon::ExternalLink),
        ),
    ];
    let action_w = (108.0 * s).round() as i32;
    let actions_h = pad_y * 2 + pt.btn_h;

    let card_h = header_h + 1 + pt.row_h + 1 + actions_h;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );

    // 品牌头部：图标 + 名称/版本 + 检查更新（线框 + 刷新图标）
    let header_y = cy + pad_y;
    draw_app_icon(
        ctx.surface,
        PhysicalRect::new(ix, header_y, icon_size as u32, icon_size as u32),
    );
    let check_w = (116.0 * s).round() as i32;
    let text_x = ix + icon_size + (14.0 * s).round() as i32;
    let text_w = (iw - icon_size - (14.0 * s).round() as i32 - check_w - btn_gap).max(80);
    ctx.texts.push(TextRun {
        x: text_x,
        y: header_y,
        width: text_w,
        height: (26.0 * s).round() as i32,
        text: "PureShot".into(),
        style: TextStyle::UiGroup,
        align: TextAlign::Left,
        color: pt.text_primary,
    });
    ctx.texts.push(TextRun {
        x: text_x,
        y: header_y + (26.0 * s).round() as i32,
        width: text_w,
        height: (18.0 * s).round() as i32,
        text: format!("版本 v{CURRENT_VERSION} · Win64 · 单文件"),
        style: TextStyle::UiCaption,
        align: TextAlign::Left,
        color: pt.text_hint,
    });

    let update_label = if view.update_installing {
        "正在更新..."
    } else if view.update_checking {
        "正在检查..."
    } else if view.update_available.is_some() {
        "立即更新"
    } else {
        "检查更新"
    };
    let update_disabled = view.update_checking || view.update_installing;
    let check_rect = PhysicalRect::new(
        ix + iw - check_w,
        cy + (header_h - pt.btn_h) / 2,
        check_w as u32,
        pt.btn_h as u32,
    );
    draw_about_button(
        ctx,
        check_rect,
        update_label,
        Some(AboutIcon::Refresh),
        if view.update_available.is_some() {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Secondary
        },
        update_disabled,
        "检查更新",
        ControlId::CheckUpdate,
    );

    if view.update_installing {
        if let Some(progress) = view.download_progress {
            let bar_y = header_y + icon_size - (8.0 * s).round() as i32;
            let bar_w = iw;
            let bar_h = (3.0 * s).round().max(2.0) as u32;
            ctx.surface.fill_rounded_rect(
                PhysicalRect::new(ix, bar_y, bar_w as u32, bar_h),
                bar_h as f32 / 2.0,
                pt.divider,
            );
            if let Some(total) = progress.total {
                let filled = (bar_w as u64 * progress.received.min(total) / total.max(1)) as u32;
                if filled > 0 {
                    ctx.surface.fill_rounded_rect(
                        PhysicalRect::new(ix, bar_y, filled, bar_h),
                        bar_h as f32 / 2.0,
                        pt.accent,
                    );
                }
            } else {
                let moving_w = (bar_w / 4).max(18) as u32;
                let travel = (bar_w as u32 - moving_w).max(1) as u64;
                let phase = progress.received / (64 * 1024) % (travel * 2);
                let x = ix + phase.min(travel).min(travel * 2 - phase) as i32;
                ctx.surface.fill_rounded_rect(
                    PhysicalRect::new(x, bar_y, moving_w, bar_h),
                    bar_h as f32 / 2.0,
                    pt.accent,
                );
            }
        }
    }

    // 检查更新频率
    let divider_y = cy + header_h;
    ctx.surface.fill_rect(ix, divider_y, iw, 1, pt.divider);
    let freq_y = divider_y + 1;
    let interval_label = UPDATE_INTERVAL_OPTIONS
        .iter()
        .find(|(key, _)| *key == view.config.update_check_interval)
        .map(|(_, label)| *label)
        .unwrap_or("每天");
    ctx.dropdown_row(
        freq_y,
        "检查更新频率",
        Some("自动检查 GitHub 上是否有新版本的频率；也可以随时点击右上角按钮手动检查。"),
        interval_label,
        DropdownId::UpdateInterval,
        false,
    );

    // 动作按钮：固定宽度、从左到右；红色「恢复默认」排在最后，仍保留二次点击确认。
    let actions_divider = freq_y + pt.row_h;
    ctx.surface
        .fill_rect(ix, actions_divider, iw, 1, pt.divider);
    let actions_y = actions_divider + 1 + pad_y;
    let slot_rect = |index: usize| {
        PhysicalRect::new(
            ix + index as i32 * (action_w + btn_gap),
            actions_y,
            action_w as u32,
            pt.btn_h as u32,
        )
    };
    for (index, (label, id, icon)) in actions.into_iter().enumerate() {
        draw_about_button(
            ctx,
            slot_rect(index),
            label,
            icon,
            ButtonVariant::Secondary,
            false,
            "",
            id,
        );
    }
    draw_about_button(
        ctx,
        slot_rect(actions.len()),
        if view.confirm_reset {
            "再次点击确认"
        } else {
            "恢复默认"
        },
        None,
        ButtonVariant::Danger,
        false,
        "",
        ControlId::ResetDefaults,
    );

    cy + card_h
}
