//! 设置中心主界面绘制。
//!
//! 布局对照 CC Switch：左侧浅灰侧边栏（应用图标 + 名称 + 收起按钮 + 导航 + 版本号），
//! 右侧顶部栏（页面图标 + 名称 + 三个窗口按钮，由 overlay 层绘制），下方为
//! 分组卡片式设置内容。明暗模式只影响设置中心本身。

use pureshot_core::{PhysicalRect, Rgba};
use windows::Win32::Graphics::Gdi::HDC;

use crate::floating_ui::{blit_surface_with_overlay, panel_theme_for_mode};
use crate::icons::{draw_app_icon, draw_settings_icon, draw_sidebar_toggle_icon};
use crate::render::Surface;
use crate::text::{TextAlign, TextRun, TextStyle};
use crate::updater::cached_available_update;

use super::controls::{draw_overlay_layer, OverlaySnapshot, PageCtx};
use super::pages::{render_active_tab, TabView};
use super::state::SettingsState;
use super::{ControlId, HitItem, SettingsTab, TipItem};

const UPDATE_BADGE_RED: Rgba = Rgba::new(0xEF, 0x44, 0x44, 0xFF);
/// 顶部栏与侧边栏头部高度（逻辑像素）。
pub(super) const HEADER_H_DP: f32 = 52.0;
/// 侧边栏展开宽度（逻辑像素）。
const SIDEBAR_W_DP: f32 = 196.0;
/// 侧边栏收起宽度（逻辑像素）。
const SIDEBAR_COLLAPSED_W_DP: f32 = 60.0;

pub(super) fn header_height(scale: f32) -> i32 {
    (HEADER_H_DP * scale).round() as i32
}

pub(super) fn sidebar_width(scale: f32, collapsed: bool) -> i32 {
    let s = scale.clamp(1.0, 3.0);
    if collapsed {
        (SIDEBAR_COLLAPSED_W_DP * s).round() as i32
    } else {
        (SIDEBAR_W_DP * s).round() as i32
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_sidebar(
    config: &crate::config::AppConfig,
    dark: bool,
    scale: f32,
    tab: SettingsTab,
    hovered: Option<ControlId>,
    sidebar_collapsed: bool,
    update_badge: bool,
    surface: &mut Surface<'_>,
    texts: &mut Vec<TextRun>,
    hits: &mut Vec<HitItem>,
    tips: &mut Vec<TipItem>,
    side_w: i32,
    header_h: i32,
    h: i32,
) {
    let s = scale;
    let pt = panel_theme_for_mode(s, config, dark);
    let collapsed = sidebar_collapsed;

    surface.fill_rect(0, 0, side_w, h, pt.sidebar_bg);
    surface.fill_rect(side_w, 0, 1, h, pt.divider);

    // 头部：应用图标 + 名称 + 收起/展开按钮
    let logo_sz = (if collapsed { 20.0 } else { 22.0 } * s).round() as i32;
    let logo_x = (16.0 * s).round() as i32;
    let logo_y = (header_h - logo_sz) / 2;
    draw_app_icon(
        surface,
        PhysicalRect::new(logo_x, logo_y, logo_sz as u32, logo_sz as u32),
    );
    if !collapsed {
        texts.push(TextRun {
            x: logo_x + logo_sz + (10.0 * s).round() as i32,
            y: 0,
            width: side_w - logo_x - logo_sz - (44.0 * s).round() as i32,
            height: header_h,
            text: "PureShot".into(),
            style: TextStyle::UiGroup,
            align: TextAlign::Left,
            color: pt.text_primary,
        });
    }
    let toggle_icon = (16.0 * s).round() as i32;
    let toggle_hit = (26.0 * s).round() as i32;
    let toggle_cx = if collapsed {
        logo_x + logo_sz + (6.0 * s).round() as i32 + toggle_icon / 2
    } else {
        side_w - (14.0 * s).round() as i32 - toggle_icon / 2
    };
    let toggle_rect = PhysicalRect::new(
        toggle_cx - toggle_hit / 2,
        (header_h - toggle_hit) / 2,
        toggle_hit as u32,
        toggle_hit as u32,
    );
    let toggle_hovered = hovered == Some(ControlId::SidebarToggle);
    if toggle_hovered {
        surface.fill_rounded_rect(toggle_rect, 6.0 * s, pt.hover_bg);
    }
    draw_sidebar_toggle_icon(
        surface,
        toggle_cx as f32,
        header_h as f32 * 0.5,
        s,
        !collapsed,
        if toggle_hovered {
            pt.text_primary
        } else {
            pt.text_muted
        },
    );
    hits.push(HitItem {
        id: ControlId::SidebarToggle,
        rect: toggle_rect,
    });
    tips.push(TipItem {
        id: ControlId::SidebarToggle,
        anchor: toggle_rect,
        text: if collapsed {
            "展开侧边栏"
        } else {
            "收起侧边栏"
        }
        .into(),
    });

    // 导航项
    let nav_pad = (12.0 * s).round() as i32;
    let nav_h = (42.0 * s).round() as i32;
    let nav_gap = (4.0 * s).round() as i32;
    let nav_w = if collapsed {
        (40.0 * s).round() as i32
    } else {
        (side_w - nav_pad * 2).max(60)
    };
    let nav_x = if collapsed {
        (side_w - nav_w) / 2
    } else {
        nav_pad
    };
    let mut ny = header_h + (10.0 * s).round() as i32;
    for tab_item in SettingsTab::ALL {
        let rect = PhysicalRect::new(nav_x, ny, nav_w as u32, nav_h as u32);
        let active = tab == tab_item;
        let is_hovered = hovered == Some(ControlId::Tab(tab_item));
        if active {
            surface.fill_rounded_rect(rect, 8.0 * s, pt.nav_selected_bg);
        } else if is_hovered {
            surface.fill_rounded_rect(
                rect,
                8.0 * s,
                Rgba {
                    a: 0x9A,
                    ..pt.hover_bg
                },
            );
        }
        let fg = if active || is_hovered {
            pt.text_primary
        } else {
            pt.text_muted
        };
        let icon_cx = if collapsed {
            side_w as f32 * 0.5
        } else {
            rect.x as f32 + 21.0 * s
        };
        draw_settings_icon(
            surface,
            tab_item.icon_kind(),
            icon_cx,
            rect.y as f32 + rect.height as f32 * 0.5,
            s,
            fg,
        );
        if !collapsed {
            texts.push(TextRun {
                x: rect.x + (40.0 * s).round() as i32,
                y: rect.y,
                width: (nav_w - (46.0 * s).round() as i32).max(40),
                height: nav_h,
                text: tab_item.label().into(),
                // 侧边栏导航与配置项同为 13/500，选中态只靠底色与文字色区分。
                style: TextStyle::UiLabel,
                align: TextAlign::Left,
                color: fg,
            });
        }
        if tab_item == SettingsTab::About && update_badge {
            let dot_cx = rect.right() as f32 - 16.0 * s;
            let dot_cy = rect.y as f32 + rect.height as f32 * 0.5;
            let dot_r = 4.2 * s;
            if active {
                surface.fill_circle(dot_cx, dot_cy, dot_r + 1.5 * s, pt.sidebar_bg);
            }
            surface.fill_circle(dot_cx, dot_cy, dot_r, UPDATE_BADGE_RED);
        }
        hits.push(HitItem {
            id: ControlId::Tab(tab_item),
            rect,
        });
        ny += nav_h + nav_gap;
    }

    // 底部版本号（原「恢复所有默认设置」已移至关于页）。
    let version_text = format!("v{}", crate::updater::CURRENT_VERSION);
    let version_h = (24.0 * s).round() as i32;
    let version_y = h - nav_pad - version_h;
    texts.push(TextRun {
        x: if collapsed {
            nav_x
        } else {
            nav_pad + (4.0 * s).round() as i32
        },
        y: version_y,
        width: nav_w,
        height: version_h,
        text: version_text,
        style: TextStyle::UiCaption,
        align: if collapsed {
            TextAlign::Center
        } else {
            TextAlign::Left
        },
        color: pt.text_hint,
    });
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

    let pt = panel_theme_for_mode(st.scale, &st.config, st.dark);
    let s = pt.scale;
    let side_w = sidebar_width(s, st.sidebar_collapsed);
    let header_h = header_height(s);
    let scrollbar_reserve = (12.0 * s).round() as i32;
    let content_x = side_w + pt.content_pad;
    let content_w = (w - side_w - pt.content_pad * 2 - scrollbar_reserve).max(320);

    st.hits.clear();
    st.tips.clear();
    let mut texts = Vec::with_capacity(64);

    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);

        // 1. 背景与侧边栏
        surface.fill_rect(side_w + 1, 0, w - side_w - 1, h, pt.canvas_bg);
        let update_badge = st.config.auto_check_update
            && (st.update_available.is_some() || cached_available_update().is_some());
        draw_sidebar(
            &st.config,
            st.dark,
            s,
            st.tab,
            st.hovered,
            st.sidebar_collapsed,
            update_badge,
            &mut surface,
            &mut texts,
            &mut st.hits,
            &mut st.tips,
            side_w,
            header_h,
            h,
        );

        // 2. 右侧可滚动内容区（分组卡片由各分页绘制）
        let start_y = header_h + (8.0 * s).round() as i32 - st.scroll_y;
        let content_hit_start = st.hits.len();
        let tab = st.tab;
        let view = TabView {
            config: &st.config,
            active_hotkeys: &st.active_hotkeys,
            recording_hotkey: st.recording_hotkey,
            show_ai_api_key: st.show_ai_api_key,
            ai_testing: st.ai_testing,
            ai_test_status: st.ai_test_status.as_ref(),
            ai_profile_name_input: &st.ai_profile_name_input,
            show_translate_api_key: st.show_translate_api_key,
            translate_testing: st.translate_testing,
            translate_test_status: st.translate_test_status.as_ref(),
            update_checking: st.update_checking,
            update_installing: st.update_installing,
            update_available: st.update_available.as_ref().map(|(tag, _)| tag.as_str()),
            download_progress: st.download_progress,
            confirm_reset: st.confirm_reset,
        };
        let cy = {
            let mut ctx = PageCtx {
                surface: &mut surface,
                texts: &mut texts,
                hits: &mut st.hits,
                tips: &mut st.tips,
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

        // 将可滚动内容区的命中矩形裁切至顶部栏下方视口，防止滚出顶部的控件被误点。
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
        // 悬浮提示的命中也随内容区裁切，tips 保留原始几何供气泡定位。

        // 计算右侧可视化自定义滚动条几何（仅当内容超出可视区时显示）。
        if st.max_scroll > 0 {
            let sb_w = (6.0 * s).round().max(5.0) as i32;
            let sb_x = w - sb_w - (5.0 * s).round() as i32;
            let sb_y = header_h + (8.0 * s).round() as i32;
            let sb_h = (h - sb_y - (10.0 * s).round() as i32).max(32);
            let viewport_h = (h - header_h).max(1) as f32;
            let total_h = (viewport_h + st.max_scroll as f32).max(viewport_h);
            // 窗口高度很小时 32dp 的最小滑块会超过轨道高度，最小值必须先夹到轨道内，
            // 否则 f32::clamp(min > max) 会在窗口过程里 panic（不可 unwind，进程直接终止）。
            let min_thumb = (32.0 * s).min(sb_h as f32);
            let thumb_h = ((viewport_h / total_h) * sb_h as f32)
                .round()
                .clamp(min_thumb, sb_h as f32) as i32;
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

    // 3. 第二阶段顶层合成：顶部栏 + 提示胶囊 + 滚动条 + 下拉菜单 + 说明气泡
    let snap = OverlaySnapshot {
        width: w,
        height: h,
        side_w,
        header_h,
        content_x,
        content_w,
        scale: s,
        pt,
        tab: st.tab,
        maximized: st.maximized,
        scrollbar_track: st.scrollbar_track,
        scrollbar_thumb: st.scrollbar_thumb,
        dragging_sb: st.dragging_scrollbar.is_some(),
        open_dropdown: st.open_dropdown,
        hovered: st.hovered,
        tips: &st.tips,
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
