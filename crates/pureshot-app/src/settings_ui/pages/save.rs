use pureshot_core::PhysicalRect;

use crate::floating_ui::{draw_modern_input, draw_panel_card};

use super::super::controls::{PageCtx, PathAction, PathKind};
use super::super::state::{InputId, PathField};
use super::super::{ControlId, DropdownId, HitItem, SAVE_NAME_FORMAT_OPTIONS};
use super::TabView;

/// 「保存」页：自动保存、保存目录、命名格式与前缀。
pub(super) fn render_save_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();

    // 只有一个分组时不展示分组标题，避免卡片上方多一行空白。
    let card_h = pt.card_pad_y * 2 + pt.row_h * 4;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.switch_row(
        ry,
        "自动保存 PNG",
        Some("复制截图或贴图到剪贴板时，同时把 PNG 文件保存到下方目录。"),
        cfg.auto_save,
        ControlId::CheckAutoSave,
        true,
    );
    ry += pt.row_h;

    ctx.path_row(
        ry,
        "默认保存目录",
        Some("截图另存为或自动保存时使用的文件夹。"),
        PathKind::Folder,
        &cfg.save_dir,
        "未设置",
        PathAction::pick_folder(ControlId::BrowseFolder(PathField::SaveDir)),
        None,
        true,
    );
    ry += pt.row_h;

    let fmt_label = SAVE_NAME_FORMAT_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.save_name_format)
        .map(|(_, l)| *l)
        .unwrap_or("日期时间（2026-12-12_01-32-00）");
    ctx.dropdown_row(
        ry,
        "文件命名格式",
        Some("自动保存文件名的日期部分：可读的日期时间或 Unix 时间戳。"),
        fmt_label,
        DropdownId::SaveNameFormat,
        true,
    );
    ry += pt.row_h;

    // 文件名前缀：输入框与上方各右侧控件右对齐，占满标签右侧整行；
    // 示例文案不再单独占位，说明已写入问号气泡。
    let lbl_w = (150.0 * s).round() as i32;
    ctx.label(
        ix,
        ry,
        pt.row_h,
        "文件名前缀",
        Some("保存文件名的开头部分，例如 PureShot_2026-12-12_01-32-00.png。"),
        lbl_w - (6.0 * s).round() as i32,
    );
    let prefix_rect = PhysicalRect::new(
        ix + lbl_w,
        ry + (pt.row_h - pt.dropdown_h) / 2,
        (ctx.inner_w() - lbl_w).max(120) as u32,
        pt.dropdown_h as u32,
    );
    draw_modern_input(
        ctx.surface,
        prefix_rect,
        &cfg.file_prefix,
        ctx.focused_input == Some(InputId::FilePrefix),
        ctx.hovered == Some(ControlId::Input(InputId::FilePrefix)),
        pt,
        ctx.texts,
    );
    ctx.hits.push(HitItem {
        id: ControlId::Input(InputId::FilePrefix),
        rect: prefix_rect,
    });

    cy + card_h
}
