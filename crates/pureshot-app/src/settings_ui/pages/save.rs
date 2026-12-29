use pureshot_core::PhysicalRect;

use crate::floating_ui::{draw_modern_input, draw_panel_card};

use super::super::controls::{InputAccessory, PageCtx, PathAction, PathKind};
use super::super::state::{InputId, PathField};
use super::super::{
    ControlId, DropdownId, HitItem, HISTORY_MODE_OPTIONS, PNG_COMPRESSION_OPTIONS,
    SAVE_IMAGE_FORMAT_OPTIONS,
};
use super::TabView;

/// 「保存」页：自动保存、保存目录、文件名、图片格式、历史保留策略与录屏保存。
pub(super) fn render_save_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();
    let gap = (32.0 * s).round() as i32;

    // 保存与命名
    cy = ctx.group_title(cy, "保存");
    let card_h = pt.card_pad_y * 2 + pt.row_h * 7;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.switch_row(
        ry,
        "自动保存图片",
        Some("复制截图或贴图到剪贴板时，同时把图片文件保存到下方目录。"),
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

    ctx.input_row(
        ry,
        "文件名模板",
        Some("可用变量：{prefix} 前缀、{app} 应用名、{window} 窗口标题、{monitor} 显示器、{date}/{time}/{datetime} 日期时间、{timestamp} Unix 秒；兼容旧值 datetime / timestamp。"),
        &cfg.save_name_format,
        "{prefix}_{datetime}",
        false,
        InputId::SaveNameTemplate,
        InputAccessory::None,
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
        Some("保存文件名的开头部分，模板中使用 {prefix} 引用；例如 PureShot_2026-12-12_01-32-00.png。"),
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
    ry += pt.row_h;

    let format_label = SAVE_IMAGE_FORMAT_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.save_image_format)
        .map(|(_, l)| *l)
        .unwrap_or("PNG");
    ctx.dropdown_row(
        ry,
        "图片格式",
        Some("保存与另存为使用的图片格式；剪贴板复制仍写 PNG。JPEG 透明背景按白底处理，BMP 不支持透明。"),
        format_label,
        DropdownId::SaveImageFormat,
        true,
    );
    ry += pt.row_h;

    let jpeg_quality_text = cfg.save_jpeg_quality.to_string();
    ctx.input_row(
        ry,
        "JPEG 质量",
        Some("JPEG 格式的压缩质量，范围 1–100，默认 90；数值越大画质越好、文件越大。"),
        &jpeg_quality_text,
        "90",
        false,
        InputId::SaveJpegQuality,
        InputAccessory::None,
        true,
    );
    ry += pt.row_h;

    let png_compression_label = PNG_COMPRESSION_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.png_compression)
        .map(|(_, l)| *l)
        .unwrap_or("标准");
    ctx.dropdown_row(
        ry,
        "PNG 压缩级别",
        Some("PNG 保存时的压缩级别：快速出图更快，高压缩文件更小但耗时略长。"),
        png_compression_label,
        DropdownId::PngCompression,
        false,
    );

    cy += card_h + gap;

    // 历史保留策略
    cy = ctx.group_title(cy, "历史");
    let history_card_h = pt.card_pad_y * 2 + pt.row_h * 4;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(
            ctx.content_x,
            cy,
            ctx.content_w as u32,
            history_card_h as u32,
        ),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.switch_row(
        ry,
        "保存截图历史",
        Some("关闭后不再把新截图写入历史中心，也不会删除已有历史记录。"),
        cfg.history_enabled,
        ControlId::CheckHistoryEnabled,
        true,
    );
    ry += pt.row_h;

    let mode_label = HISTORY_MODE_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.history_mode)
        .map(|(_, l)| *l)
        .unwrap_or("仅保存成品（推荐）");
    ctx.dropdown_row(
        ry,
        "历史保存内容",
        Some("仅保存成品图片；选择可编辑会话时保存原始帧与标注会话，可在历史中继续编辑。"),
        mode_label,
        DropdownId::HistoryMode,
        true,
    );
    ry += pt.row_h;

    let age_text = cfg.history_max_age_days.to_string();
    ctx.input_row(
        ry,
        "历史保留天数",
        Some("超过该天数的历史记录会在写入新截图后自动清理；0 表示不按天数清理，范围 0–365。"),
        &age_text,
        "0",
        false,
        InputId::HistoryMaxAgeDays,
        InputAccessory::None,
        true,
    );
    ry += pt.row_h;

    let disk_text = cfg.history_max_disk_mb.to_string();
    ctx.input_row(
        ry,
        "历史磁盘上限 (MB)",
        Some("历史截图目录超过该大小时从最旧记录开始清理；0 表示不限制，范围 0–10240。"),
        &disk_text,
        "0",
        false,
        InputId::HistoryMaxDiskMb,
        InputAccessory::None,
        false,
    );

    cy += history_card_h + gap;

    // 录屏保存：留空时沿用截图保存目录与文件名模板
    cy = ctx.group_title(cy, "录屏保存");
    let record_card_h = pt.card_pad_y * 2 + pt.row_h * 2;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(
            ctx.content_x,
            cy,
            ctx.content_w as u32,
            record_card_h as u32,
        ),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    let record_clear = Some(PathAction::clear(
        ControlId::ClearPath(PathField::RecordSaveDir),
        !cfg.record_save_dir.trim().is_empty(),
    ));
    ctx.path_row(
        ry,
        "录屏保存目录",
        Some("录制视频与 GIF 的保存文件夹；留空时沿用截图默认保存目录。"),
        PathKind::Folder,
        &cfg.record_save_dir,
        "沿用默认保存目录",
        PathAction::pick_folder(ControlId::BrowseFolder(PathField::RecordSaveDir)),
        record_clear,
        true,
    );
    ry += pt.row_h;

    ctx.input_row(
        ry,
        "录屏文件名模板",
        Some("留空时沿用截图文件名模板。可用变量：{prefix}/{app}/{window}/{monitor}/{date}/{time}/{datetime}/{timestamp}。"),
        &cfg.record_name_template,
        "沿用截图文件名模板",
        false,
        InputId::RecordNameTemplate,
        InputAccessory::None,
        false,
    );

    cy + record_card_h
}
