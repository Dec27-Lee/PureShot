use pureshot_core::PhysicalRect;

use crate::floating_ui::{draw_modern_button, draw_panel_card, ButtonStyle, ButtonVariant};
use crate::icons::{draw_app_icon, draw_github_icon};
use crate::text::{measure_text_width, TextAlign, TextRun, TextStyle};
use crate::theme::{
    DANGER, PANEL_DIVIDER, SUCCESS_SOFT, SUCCESS_TEXT, TEXT_HINT, TOOLBAR_ICON, WHITE,
};
use crate::updater::CURRENT_VERSION;

use super::super::controls::PageCtx;
use super::super::{
    ControlId, DropdownId, HitItem, UPDATE_INTERVAL_OPTIONS, UPDATE_SOURCE_OPTIONS,
};
use super::TabView;

pub(super) fn render_config_migration_tab(ctx: &mut PageCtx<'_, '_>, cy: i32) -> i32 {
    let pt = ctx.pt;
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
        "导入配置",
        108.0,
        ButtonVariant::Secondary,
        false,
        ControlId::ImportConfig,
        false,
    );

    cy + card_h
}

pub(super) fn render_about_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let card_x = ctx.content_x + (8.0 * s).round() as i32;
    let card_w = (ctx.content_w - (16.0 * s).round() as i32).max(1);
    let inner_x = card_x + (24.0 * s).round() as i32;
    let inner_w = (card_w - (48.0 * s).round() as i32).max(1);
    let button_gap = (10.0 * s).round() as i32;
    let button_w = ((inner_w - button_gap * 2) / 3).max(1);
    let compact_buttons = button_w < (88.0 * s).round() as i32;
    let footer_w = inner_w;
    let compact_footer = footer_w < (330.0 * s).round() as i32;
    let compact_links = footer_w < (390.0 * s).round() as i32;
    let hero_h = (410.0 * s).round() as i32
        + if compact_buttons {
            (58.0 * s).round() as i32
        } else {
            0
        }
        + if compact_footer {
            (24.0 * s).round() as i32
        } else {
            0
        }
        + if compact_links {
            (24.0 * s).round() as i32
        } else {
            0
        };
    let card = PhysicalRect::new(card_x, cy, card_w as u32, hero_h as u32);
    draw_panel_card(ctx.surface, card, pt);

    let app_icon_size = (64.0 * s).round().max(1.0) as u32;
    draw_app_icon(
        ctx.surface,
        PhysicalRect::new(
            card_x + (card_w - app_icon_size as i32) / 2,
            cy + (24.0 * s).round() as i32,
            app_icon_size,
            app_icon_size,
        ),
    );

    let title_y = cy + (122.0 * s).round() as i32;
    ctx.texts.push(TextRun {
        x: card_x,
        y: title_y,
        width: card_w,
        height: (43.0 * s).round() as i32,
        text: "PureShot".into(),
        style: TextStyle::UiTitle,
        align: TextAlign::Center,
        color: TOOLBAR_ICON,
    });
    let badge_y = cy + (180.0 * s).round() as i32;
    let badge_h = (28.0 * s).round() as i32;
    let ver = format!("v{CURRENT_VERSION}");
    let ver_w = (measure_text_width(&ver, TextStyle::MonoSemibold, s).ceil() as i32
        + (24.0 * s).round() as i32)
        .max((72.0 * s).round() as i32);
    let beta_tw = measure_text_width("Win64 · 单文件", TextStyle::UiCaption, s).ceil() as i32;
    let beta_w = beta_tw + (24.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
    let total_badge_w = ver_w + gap + beta_w;
    let badges_x = card_x + (card_w - total_badge_w) / 2;
    let ver_rc = PhysicalRect::new(badges_x, badge_y, ver_w as u32, badge_h as u32);
    let beta_rc = PhysicalRect::new(
        badges_x + ver_w + gap,
        badge_y,
        beta_w as u32,
        badge_h as u32,
    );
    ctx.surface
        .fill_rounded_rect(ver_rc, badge_h as f32 * 0.5, WHITE);
    ctx.surface
        .stroke_rounded_rect(ver_rc, badge_h as f32 * 0.5, 1.0, pt.border);
    ctx.texts.push(TextRun {
        x: ver_rc.x,
        y: ver_rc.y,
        width: ver_rc.width as i32,
        height: ver_rc.height as i32,
        text: ver,
        style: TextStyle::MonoSemibold,
        align: TextAlign::Center,
        color: TOOLBAR_ICON,
    });
    ctx.surface
        .fill_rounded_rect(beta_rc, badge_h as f32 * 0.5, SUCCESS_SOFT);
    ctx.texts.push(TextRun {
        x: beta_rc.x,
        y: beta_rc.y,
        width: beta_rc.width as i32,
        height: beta_rc.height as i32,
        text: "Win64 · 单文件".into(),
        style: TextStyle::UiCaption,
        align: TextAlign::Center,
        color: SUCCESS_TEXT,
    });
    ctx.texts.push(TextRun {
        x: card_x + (24.0 * s).round() as i32,
        y: cy + (220.0 * s).round() as i32,
        width: card_w - (48.0 * s).round() as i32,
        height: (26.0 * s).round() as i32,
        text: "轻巧、顺手，专注每一次屏幕表达".into(),
        style: TextStyle::UiBody,
        align: TextAlign::Center,
        color: TEXT_HINT,
    });
    if let Some(latest) = view.update_available {
        ctx.texts.push(TextRun {
            x: card_x + 24,
            y: cy + (246.0 * s).round() as i32,
            width: card_w - 48,
            height: (22.0 * s).round() as i32,
            text: format!("新版本 {latest} 已可用"),
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: SUCCESS_TEXT,
        });
    }

    // 三个横向主操作：检查更新保持唯一的主按钮，其余入口使用清晰的白底描边按钮。
    let button_h = (40.0 * s).round() as i32;
    let button_y = cy + (270.0 * s).round() as i32;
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
    let actions = [
        (
            update_label,
            ButtonVariant::Primary,
            update_disabled,
            ControlId::CheckUpdate,
        ),
        (
            "反馈问题",
            ButtonVariant::Secondary,
            false,
            ControlId::OpenIssue,
        ),
        (
            "开源仓库",
            ButtonVariant::Secondary,
            false,
            ControlId::OpenRepository,
        ),
    ];
    for (index, (label, variant, disabled, id)) in actions.into_iter().enumerate() {
        let rect = if compact_buttons {
            let secondary_w = ((inner_w - button_gap) / 2).max(1);
            if index == 0 {
                PhysicalRect::new(inner_x, button_y, inner_w as u32, button_h as u32)
            } else {
                PhysicalRect::new(
                    inner_x + (index - 1) as i32 * (secondary_w + button_gap),
                    button_y + button_h + button_gap,
                    secondary_w as u32,
                    button_h as u32,
                )
            }
        } else {
            PhysicalRect::new(
                inner_x + index as i32 * (button_w + button_gap),
                button_y,
                button_w as u32,
                button_h as u32,
            )
        };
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
        if id == ControlId::OpenRepository {
            if let Some(label_run) = ctx.texts.last_mut() {
                let icon_size = (17.0 * s).round() as i32;
                let gap = measure_text_width(" ", label_run.style, s).round() as i32;
                let text_w = measure_text_width(label, label_run.style, s).ceil() as i32;
                let group_w = icon_size + gap + text_w;
                label_run.x = rect.x + (rect.width as i32 - group_w) / 2 + icon_size + gap;
                label_run.width = text_w;
            }
            let text_run = ctx.texts.last().expect("button text");
            let icon_cx = text_run.x as f32
                - measure_text_width(" ", text_run.style, s).round()
                - (17.0 * s).round() * 0.5;
            draw_github_icon(
                ctx.surface,
                icon_cx,
                rect.y as f32 + rect.height as f32 * 0.5,
                (17.0 * s).round(),
                if ctx.hovered == Some(id) {
                    pt.accent
                } else {
                    TOOLBAR_ICON
                },
            );
        }
        if !disabled {
            ctx.hits.push(HitItem { id, rect });
        }
    }

    // 底部由状态、更新源与配置动作组成，保留功能但降低视觉权重。
    let footer_y = cy
        + if compact_buttons {
            (270.0 * s).round() as i32 + button_h * 2 + button_gap + (12.0 * s).round() as i32
        } else {
            (325.0 * s).round() as i32
        };
    let footer_x = card_x + (24.0 * s).round() as i32;
    let footer_w = inner_w;
    ctx.surface
        .fill_rect(footer_x, footer_y, footer_w, 1, PANEL_DIVIDER);
    let status = if let Some((ok, msg, _)) = view.update_status {
        (msg.clone(), if *ok { SUCCESS_TEXT } else { DANGER })
    } else if view.update_installing {
        ("正在下载并校验更新".into(), TEXT_HINT)
    } else if view.update_checking {
        ("正在检查更新".into(), TEXT_HINT)
    } else {
        ("尚未检查更新".into(), TEXT_HINT)
    };
    ctx.texts.push(TextRun {
        x: footer_x,
        y: footer_y + (9.0 * s).round() as i32,
        width: if compact_footer {
            footer_w
        } else {
            (footer_w * 55 / 100).max(120)
        },
        height: (24.0 * s).round() as i32,
        text: status.0,
        style: TextStyle::UiCaption,
        align: TextAlign::LeftEllipsis,
        color: status.1,
    });
    let source = UPDATE_SOURCE_OPTIONS
        .iter()
        .find(|(key, _)| *key == view.config.update_source)
        .map(|(_, label)| *label)
        .unwrap_or(UPDATE_SOURCE_OPTIONS[0].1);
    let dropdown_w = if compact_footer {
        ((footer_w - (8.0 * s).round() as i32) / 2).max(1)
    } else {
        (104.0 * s).round() as i32
    };
    let dropdown_h = (30.0 * s).round() as i32;
    let dropdown = PhysicalRect::new(
        footer_x + footer_w - dropdown_w,
        footer_y + (if compact_footer { 31.0 } else { 6.0 } * s).round() as i32,
        dropdown_w as u32,
        dropdown_h as u32,
    );
    draw_modern_button(
        ctx.surface,
        dropdown,
        &format!("{source} ▾"),
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::Dropdown(DropdownId::UpdateSource)),
            disabled: view.update_checking || view.update_installing,
        },
        pt,
        ctx.texts,
    );
    if !view.update_checking && !view.update_installing {
        ctx.hits.push(HitItem {
            id: ControlId::Dropdown(DropdownId::UpdateSource),
            rect: dropdown,
        });
    }
    let auto_w = if compact_footer {
        dropdown_w
    } else {
        (92.0 * s).round() as i32
    };
    let auto_rect = PhysicalRect::new(
        if compact_footer {
            footer_x
        } else {
            dropdown.x - auto_w - (8.0 * s).round() as i32
        },
        dropdown.y,
        auto_w as u32,
        dropdown_h as u32,
    );
    let interval_label = UPDATE_INTERVAL_OPTIONS
        .iter()
        .find(|(key, _)| *key == view.config.update_check_interval)
        .map(|(_, label)| *label)
        .unwrap_or("每天");
    draw_modern_button(
        ctx.surface,
        auto_rect,
        &format!("{interval_label} ▾"),
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::Dropdown(DropdownId::UpdateInterval)),
            disabled: false,
        },
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::Dropdown(DropdownId::UpdateInterval),
        rect: auto_rect,
    });
    if view.update_installing {
        if let Some(progress) = view.download_progress {
            let bar_y = footer_y + (38.0 * s).round() as i32;
            let bar_w = footer_w;
            let bar_h = (3.0 * s).round().max(2.0) as u32;
            ctx.surface.fill_rounded_rect(
                PhysicalRect::new(footer_x, bar_y, bar_w as u32, bar_h),
                bar_h as f32 / 2.0,
                PANEL_DIVIDER,
            );
            if let Some(total) = progress.total {
                let filled = (bar_w as u64 * progress.received.min(total) / total.max(1)) as u32;
                if filled > 0 {
                    ctx.surface.fill_rounded_rect(
                        PhysicalRect::new(footer_x, bar_y, filled, bar_h),
                        bar_h as f32 / 2.0,
                        pt.accent,
                    );
                }
            } else {
                let moving_w = (bar_w / 4).max(18) as u32;
                let travel = (bar_w as u32 - moving_w).max(1) as u64;
                let phase = progress.received / (64 * 1024) % (travel * 2);
                let x = footer_x + phase.min(travel).min(travel * 2 - phase) as i32;
                ctx.surface.fill_rounded_rect(
                    PhysicalRect::new(x, bar_y, moving_w, bar_h),
                    bar_h as f32 / 2.0,
                    pt.accent,
                );
            }
        }
    }

    let links = [
        ("打开目录", 88, ControlId::OpenConfigDir),
        ("导出日志", 88, ControlId::ExportLog),
    ];
    let link_y = footer_y + (if compact_footer { 69.0 } else { 45.0 } * s).round() as i32;
    let mut link_x = footer_x;
    for (index, (label, width, id)) in links.into_iter().enumerate() {
        let w = if compact_links {
            ((footer_w - (10.0 * s).round() as i32) / 2).max(1)
        } else {
            (width as f32 * s).round() as i32
        };
        let link_rect = if compact_links {
            let row = index as i32 / 2;
            let col = index as i32 % 2;
            PhysicalRect::new(
                footer_x + col * (w + (10.0 * s).round() as i32),
                link_y + row * (24.0 * s).round() as i32,
                w as u32,
                (24.0 * s).round() as u32,
            )
        } else {
            PhysicalRect::new(link_x, link_y, w as u32, (24.0 * s).round() as u32)
        };
        ctx.texts.push(TextRun {
            x: link_rect.x,
            y: link_rect.y,
            width: link_rect.width as i32,
            height: link_rect.height as i32,
            text: label.into(),
            style: TextStyle::UiCaption,
            align: TextAlign::Left,
            color: TEXT_HINT,
        });
        ctx.hits.push(HitItem {
            id,
            rect: link_rect,
        });
        link_x += w + (10.0 * s).round() as i32;
    }

    let footer_bottom = footer_y
        + (if compact_footer { 98.0 } else { 74.0 } * s).round() as i32
        + if compact_links {
            (24.0 * s).round() as i32
        } else {
            0
        };
    if footer_bottom > card.bottom() {
        return footer_bottom + (10.0 * s).round() as i32;
    }
    card.bottom() + (20.0 * s).round() as i32
}
