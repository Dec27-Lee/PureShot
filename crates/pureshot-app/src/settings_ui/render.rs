//! 设置中心主界面绘制。

use pureshot_core::{PhysicalRect, Rgba};
use windows::Win32::Graphics::Gdi::HDC;

use crate::floating_ui::{
    blit_surface_with_overlay, draw_modern_button, panel_theme_for_config, ButtonStyle,
    ButtonVariant,
};
use crate::icons::{draw_settings_icon, SettingsIconKind};
use crate::render::Surface;
use crate::text::{TextAlign, TextRun, TextStyle};
use crate::theme::{PANEL_CANVAS_BG, TOOLBAR_HOVER, TOOLBAR_ICON, WHITE};
use crate::updater::cached_available_update;

use super::controls::{draw_overlay_layer, OverlaySnapshot, PageCtx};
use super::pages::{render_active_tab, TabView};
use super::state::SettingsState;
use super::{ControlId, HitItem, SettingsTab};

const UPDATE_BADGE_RED: Rgba = Rgba::new(0xEF, 0x44, 0x44, 0xFF);

fn draw_tab_icon(surface: &mut Surface<'_>, tab: SettingsTab, cx: f32, cy: f32, s: f32, c: Rgba) {
    let kind = match tab {
        SettingsTab::System => SettingsIconKind::System,
        SettingsTab::Capture => SettingsIconKind::Capture,
        SettingsTab::Annotation => SettingsIconKind::Annotation,
        SettingsTab::Save => SettingsIconKind::Save,
        SettingsTab::Ocr => SettingsIconKind::Ocr,
        SettingsTab::Translate => SettingsIconKind::Translate,
        SettingsTab::Shortcuts => SettingsIconKind::Shortcuts,
        SettingsTab::ConfigMigration => SettingsIconKind::ConfigMigration,
        SettingsTab::About => SettingsIconKind::About,
    };
    draw_settings_icon(surface, kind, cx, cy, s, c);
}

pub(super) fn render_settings(st: &mut SettingsState, hdc: HDC) {
    let w = st.width;
    let h = st.height;
    if w <= 0 || h <= 0 {
        return;
    }
    let need_bytes = (w as usize) * (h as usize) * 4;
    if st.bgra.len() != need_bytes {
        st.bgra.resize(need_bytes, 0);
    }

    let pt = panel_theme_for_config(st.scale, &st.config);
    let s = pt.scale;
    let side_w = pt.sidebar_w;
    let header_h = (60.0 * s).round() as i32;
    let scrollbar_reserve = (12.0 * s).round() as i32;
    let content_x = side_w + pt.content_pad;
    let content_w = (w - side_w - pt.content_pad * 2 - scrollbar_reserve).max(320);

    st.hits.clear();
    let mut texts = Vec::with_capacity(56);

    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);

        // 1. 左右两栏底色与分隔线
        surface.fill_rect(0, 0, side_w, h, WHITE);
        surface.fill_rect(side_w, 0, w - side_w, h, PANEL_CANVAS_BG);
        surface.fill_rect(side_w, 0, 1, h, pt.border);

        // 2. 左侧导航菜单项
        let nav_pad = (12.0 * s).round() as i32;
        let nav_h = (42.0 * s).round() as i32;
        let nav_gap = (6.0 * s).round() as i32;
        let nav_w = (side_w - nav_pad * 2).max(60);
        let mut ny = (16.0 * s).round() as i32;
        let has_update_badge = st.config.auto_check_update
            && (st.update_available.is_some() || cached_available_update().is_some());
        for tab in SettingsTab::ALL {
            let rect = PhysicalRect::new(nav_pad, ny, nav_w as u32, nav_h as u32);
            let active = st.tab == tab;
            let hovered = st.hovered == Some(ControlId::Tab(tab));
            if active {
                surface.fill_rounded_rect(rect, 8.0 * s, pt.accent);
            } else if hovered {
                surface.fill_rounded_rect(rect, 8.0 * s, TOOLBAR_HOVER);
            }
            let fg = if active { WHITE } else { TOOLBAR_ICON };
            draw_tab_icon(
                &mut surface,
                tab,
                rect.x as f32 + 22.0 * s,
                rect.y as f32 + rect.height as f32 * 0.5,
                s,
                fg,
            );
            texts.push(TextRun {
                x: rect.x + (40.0 * s).round() as i32,
                y: rect.y,
                width: (nav_w - (48.0 * s).round() as i32).max(40),
                height: nav_h,
                text: tab.label().into(),
                style: if active {
                    TextStyle::UiBodySemibold
                } else {
                    TextStyle::UiBody
                },
                align: TextAlign::Left,
                color: fg,
            });
            if tab == SettingsTab::About && has_update_badge {
                let dot_cx = rect.right() as f32 - 16.0 * s;
                let dot_cy = rect.y as f32 + rect.height as f32 * 0.5;
                let dot_r = 4.2 * s;
                if active {
                    surface.fill_circle(dot_cx, dot_cy, dot_r + 1.5 * s, WHITE);
                }
                surface.fill_circle(dot_cx, dot_cy, dot_r, UPDATE_BADGE_RED);
            }
            st.hits.push(HitItem {
                id: ControlId::Tab(tab),
                rect,
            });
            ny += nav_h + nav_gap;
        }

        // 左下角珊瑚红「恢复所有默认设置」按钮（支持二次点击防误触确认）
        let reset_h = (38.0 * s).round() as i32;
        let reset_rect = PhysicalRect::new(
            nav_pad,
            (h - nav_pad - reset_h).max(ny + 8),
            nav_w as u32,
            reset_h as u32,
        );
        let reset_label = if st.confirm_reset {
            "再次点击确认恢复"
        } else {
            "恢复所有默认设置"
        };
        draw_modern_button(
            &mut surface,
            reset_rect,
            reset_label,
            ButtonStyle {
                variant: ButtonVariant::Danger,
                hovered: st.hovered == Some(ControlId::ResetDefaults) || st.confirm_reset,
                disabled: false,
            },
            pt,
            &mut texts,
        );
        st.hits.push(HitItem {
            id: ControlId::ResetDefaults,
            rect: reset_rect,
        });

        // 3. 右侧可滚动内容区（按分页分发渲染）
        let start_y = header_h + (10.0 * s).round() as i32 - st.scroll_y;
        let content_hit_start = st.hits.len();
        let tab = st.tab;
        let view = TabView {
            config: &st.config,
            active_hotkeys: &st.active_hotkeys,
            recording_hotkey: st.recording_hotkey,
            show_ai_api_key: st.show_ai_api_key,
            ai_testing: st.ai_testing,
            ai_test_status: st.ai_test_status.as_ref(),
            show_translate_api_key: st.show_translate_api_key,
            translate_testing: st.translate_testing,
            translate_test_status: st.translate_test_status.as_ref(),
            update_checking: st.update_checking,
            update_installing: st.update_installing,
            update_available: st.update_available.as_ref().map(|(tag, _)| tag.as_str()),
            download_progress: st.download_progress,
            update_status: st.update_status.as_ref(),
        };
        let cy = {
            let mut ctx = PageCtx {
                surface: &mut surface,
                texts: &mut texts,
                hits: &mut st.hits,
                pt,
                content_x,
                content_w,
                hovered: st.hovered,
                open_dropdown: st.open_dropdown,
                focused_input: st.focused_input,
            };
            render_active_tab(tab, &mut ctx, &view, start_y)
        };

        let total_content_h = cy + st.scroll_y + (28.0 * s).round() as i32;
        st.max_scroll = (total_content_h - h).max(0);
        if st.scroll_y > st.max_scroll {
            st.scroll_y = st.max_scroll;
        }

        // 将可滚动内容区的命中矩形裁切至吸顶标题栏下方视口，防止滚出顶部的控件被误点。
        let clip_vp = PhysicalRect::new(
            side_w + 1,
            header_h,
            (w - side_w - 1).max(0) as u32,
            (h - header_h).max(0) as u32,
        );
        let mut idx = content_hit_start;
        while idx < st.hits.len() {
            if let Some(inter) = st.hits[idx].rect.intersect(&clip_vp) {
                st.hits[idx].rect = inter;
                idx += 1;
            } else {
                st.hits.remove(idx);
            }
        }

        // 计算右侧可视化自定义滚动条几何（仅当内容超出可视区时显示）。
        if st.max_scroll > 0 {
            let sb_w = (6.0 * s).round().max(5.0) as i32;
            let sb_x = w - sb_w - (5.0 * s).round() as i32;
            let sb_y = header_h + (8.0 * s).round() as i32;
            let sb_h = (h - sb_y - (10.0 * s).round() as i32).max(32);
            let viewport_h = (h - header_h).max(1) as f32;
            let total_h = (viewport_h + st.max_scroll as f32).max(viewport_h);
            let thumb_h = ((viewport_h / total_h) * sb_h as f32)
                .round()
                .clamp(32.0 * s, sb_h as f32) as i32;
            let travel = (sb_h - thumb_h).max(1);
            let frac = (st.scroll_y as f32 / st.max_scroll.max(1) as f32).clamp(0.0, 1.0);
            let thumb_y = sb_y + (frac * travel as f32).round() as i32;
            st.scrollbar_track = Some(PhysicalRect::new(
                sb_x - 3,
                sb_y,
                (sb_w + 6) as u32,
                sb_h as u32,
            ));
            st.scrollbar_thumb = Some(PhysicalRect::new(
                sb_x,
                thumb_y,
                sb_w as u32,
                thumb_h as u32,
            ));
        } else {
            st.scrollbar_track = None;
            st.scrollbar_thumb = None;
            st.dragging_scrollbar = None;
        }
    }

    // 4. 第二阶段顶层合成：吸顶标题栏 + 可视化滚动条 + 悬浮下拉选项菜单
    let snap = OverlaySnapshot {
        width: w,
        height: h,
        side_w,
        header_h,
        content_x,
        content_w,
        scale: s,
        tab_label: st.tab.label(),
        scroll_y: st.scroll_y,
        saved_notice: st.saved_notice.clone(),
        scrollbar_track: st.scrollbar_track,
        scrollbar_thumb: st.scrollbar_thumb,
        dragging_sb: st.dragging_scrollbar.is_some(),
        open_dropdown: st.open_dropdown,
        hovered: st.hovered,
        config: &st.config,
    };
    let mut overlay_hits: Vec<HitItem> = Vec::new();

    blit_surface_with_overlay(
        hdc,
        w,
        h,
        &st.bgra,
        &st.fonts,
        &texts,
        |overlay_surface, overlay_texts| {
            draw_overlay_layer(&snap, overlay_surface, overlay_texts, &mut overlay_hits);
        },
    );

    st.hits.extend(overlay_hits);
}
