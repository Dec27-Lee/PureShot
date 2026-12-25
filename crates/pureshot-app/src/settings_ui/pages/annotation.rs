use pureshot_core::PhysicalRect;

use crate::canvas::COLOR_PALETTE;
use crate::config::AnnotationPrefs;
use crate::floating_ui::{draw_modern_button, draw_panel_card, ButtonStyle, ButtonVariant};

use super::super::controls::{draw_mini_checkerboard, InputAccessory, PageCtx};
use super::super::state::InputId;
use super::super::{
    ControlId, DropdownId, HitItem, ANNO_CORNER_RADIUS_OPTIONS, ANNO_TEXT_SIZE_OPTIONS,
    ANNO_THICKNESS_OPTIONS, WATERMARK_ANGLE_OPTIONS, WATERMARK_OPACITY_OPTIONS,
};
use super::TabView;

/// 「标注」页：快捷色板与默认样式合并为一组，平铺水印单独一组。
pub(super) fn render_annotation_tab(
    ctx: &mut PageCtx<'_, '_>,
    view: &TabView<'_>,
    mut cy: i32,
) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let anno = &view.config.annotation;
    let ix = ctx.inner_x();
    let gap = (32.0 * s).round() as i32;

    // 快捷色板与默认样式
    cy = ctx.group_title(cy, "快捷色板与默认样式");
    let card_h = pt.card_pad_y * 2 + pt.row_h * 5;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let ry = cy + pt.card_pad_y;
    let label_end = ctx.label(
        ix,
        ry,
        pt.row_h,
        "自定义快捷色板",
        Some("截图标注工具栏上的 6 个快捷颜色，点击即可切换当前标注颜色。"),
        (160.0 * s).round() as i32,
    );
    let sw_sz = (24.0 * s).round() as i32;
    let sw_gap = (8.0 * s).round() as i32;
    let sw_y = ry + (pt.row_h - sw_sz) / 2;
    for (i, &col) in anno.palette.iter().enumerate() {
        let sx = label_end + (12.0 * s).round() as i32 + i as i32 * (sw_sz + sw_gap);
        let sw_rc = PhysicalRect::new(sx, sw_y, sw_sz as u32, sw_sz as u32);
        if col.a < 255 {
            draw_mini_checkerboard(ctx.surface, sw_rc, s);
        }
        ctx.surface.fill_rounded_rect(sw_rc, 5.0 * s, col);
        ctx.surface
            .stroke_rounded_rect(sw_rc, 5.0 * s, 1.0, pt.border);
    }
    let rp_w = (112.0 * s).round() as i32;
    let rp_rc = PhysicalRect::new(
        ctx.content_x + ctx.content_w - pt.card_pad_x - rp_w,
        ry + (pt.row_h - pt.btn_h) / 2,
        rp_w as u32,
        pt.btn_h as u32,
    );
    let palette_is_default = anno.palette == COLOR_PALETTE;
    draw_modern_button(
        ctx.surface,
        rp_rc,
        "恢复默认色板",
        ButtonStyle {
            variant: ButtonVariant::Secondary,
            hovered: ctx.hovered == Some(ControlId::ResetPalette),
            disabled: palette_is_default,
        },
        pt,
        ctx.texts,
    );
    if palette_is_default {
        ctx.disabled_tip(rp_rc, "恢复默认色板");
    } else {
        ctx.hits.push(HitItem {
            id: ControlId::ResetPalette,
            rect: rp_rc,
        });
    }
    let mut ry = ry + pt.row_h;
    let thick_custom = format!("{} px（自定义）", anno.thickness);
    let thick_label = ANNO_THICKNESS_OPTIONS
        .iter()
        .find(|(v, _)| *v == anno.thickness)
        .map(|(_, l)| *l)
        .unwrap_or(thick_custom.as_str());
    ctx.dropdown_row(
        ry,
        "画笔与图形线宽",
        Some("新截图里画笔、箭头和几何图形的默认线条粗细。"),
        thick_label,
        DropdownId::AnnoThickness,
        true,
    );
    ry += pt.row_h;
    let tsize_custom = format!("{} px（自定义）", anno.text_size);
    let tsize_label = ANNO_TEXT_SIZE_OPTIONS
        .iter()
        .find(|(v, _)| *v == anno.text_size)
        .map(|(_, l)| *l)
        .unwrap_or(tsize_custom.as_str());
    ctx.dropdown_row(
        ry,
        "文本标注字号",
        Some("文本标注工具的默认字号，标注时可以单独调整。"),
        tsize_label,
        DropdownId::AnnoTextSize,
        true,
    );
    ry += pt.row_h;
    let cr_custom = format!("{} px（自定义）", anno.shape_corner_radius);
    let cr_label = ANNO_CORNER_RADIUS_OPTIONS
        .iter()
        .find(|(v, _)| *v == anno.shape_corner_radius)
        .map(|(_, l)| *l)
        .unwrap_or(cr_custom.as_str());
    ctx.dropdown_row(
        ry,
        "矩形默认圆角",
        Some("矩形标注的默认圆角半径，0 表示直角。"),
        cr_label,
        DropdownId::AnnoCornerRadius,
        true,
    );
    ry += pt.row_h;
    ctx.switch_row(
        ry,
        "文本描边",
        Some("文本标注默认带平滑描边，让文字在复杂背景上更清晰。"),
        anno.text_outline,
        ControlId::CheckTextOutline,
        false,
    );
    cy += card_h + gap;

    // 平铺水印
    cy = ctx.group_title(cy, "平铺水印");
    let card_h = pt.card_pad_y * 2 + pt.row_h * 4;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut wy = cy + pt.card_pad_y;
    ctx.input_row(
        wy,
        "默认水印文案",
        Some("水印工具默认使用的文字，例如「仅供内部使用」。"),
        &anno.watermark_text,
        "输入默认水印文字（如：仅供内部使用）",
        false,
        InputId::WatermarkText,
        InputAccessory::None,
        true,
    );
    wy += pt.row_h;
    let ang_custom = format!("{}°", anno.watermark_angle);
    let ang_label = WATERMARK_ANGLE_OPTIONS
        .iter()
        .find(|(v, _)| *v == anno.watermark_angle)
        .map(|(_, l)| *l)
        .unwrap_or(ang_custom.as_str());
    ctx.dropdown_row(
        wy,
        "水印倾斜角度",
        Some("水印文字的倾斜角度，负值向左倾斜。"),
        ang_label,
        DropdownId::WatermarkAngle,
        true,
    );
    wy += pt.row_h;
    let op_custom = format!("{}%", anno.watermark_opacity);
    let op_label = WATERMARK_OPACITY_OPTIONS
        .iter()
        .find(|(v, _)| *v == anno.watermark_opacity)
        .map(|(_, l)| *l)
        .unwrap_or(op_custom.as_str());
    ctx.dropdown_row(
        wy,
        "水印不透明度",
        Some("水印文字的透明程度，越低越不容易遮挡画面内容。"),
        op_label,
        DropdownId::WatermarkOpacity,
        true,
    );
    wy += pt.row_h;
    ctx.action_row(
        wy,
        "恢复默认参数",
        Some("把线宽、字号、圆角、描边、水印与快捷色板全部恢复为出厂默认。"),
        "重置标注偏好",
        124.0,
        ButtonVariant::Secondary,
        *anno == AnnotationPrefs::default(),
        ControlId::ResetAnnotationPrefs,
        false,
    );
    cy + card_h
}
