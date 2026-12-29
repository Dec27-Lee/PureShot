use pureshot_core::PhysicalRect;
use pureshot_platform::MAX_EXTRA_CAPTURE_HOTKEYS;

use crate::floating_ui::{draw_modern_button, draw_panel_card, ButtonStyle, ButtonVariant};
use crate::text::{TextAlign, TextRun, TextStyle};

use super::super::controls::PageCtx;
use super::super::{ControlId, HitItem, HotkeyTarget};
use super::TabView;

/// 「快捷键」页：全局快捷键录制与内置快捷键参考表。
pub(super) fn render_shortcuts_tab(
    ctx: &mut PageCtx<'_, '_>,
    view: &TabView<'_>,
    mut cy: i32,
) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();
    let gap = (32.0 * s).round() as i32;

    enum ShortcutRowKind {
        Hotkey {
            target: HotkeyTarget,
            label: String,
            display: String,
            action_id: ControlId,
            action_label: &'static str,
            action_enabled: bool,
        },
        AddExtra,
    }

    let make_unbound_row =
        |target: HotkeyTarget, label: &str, configured: &str, active: &Option<String>| {
            ShortcutRowKind::Hotkey {
                target,
                label: label.into(),
                display: if configured.is_empty() {
                    "未绑定".into()
                } else {
                    active
                        .clone()
                        .unwrap_or_else(|| format!("{configured} (被占用)"))
                },
                action_id: ControlId::ResetHotkey(target),
                action_label: "清除",
                action_enabled: !configured.is_empty(),
            }
        };

    let mut hk_rows = Vec::with_capacity(13 + cfg.hotkey_capture_extra.len());
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::Capture,
        label: "全局唤起截图（主）".into(),
        display: if cfg.hotkey_capture.is_empty() {
            format!("默认 ({})", view.active_hotkeys.capture)
        } else {
            view.active_hotkeys.capture.clone()
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::Capture),
        action_label: "默认",
        action_enabled: !cfg.hotkey_capture.is_empty(),
    });
    for (i, spec) in cfg.hotkey_capture_extra.iter().enumerate() {
        let display = match view.active_hotkeys.capture_extra.get(i) {
            Some(Some(bound)) => bound.clone(),
            _ => format!("{spec} (被占用)"),
        };
        hk_rows.push(ShortcutRowKind::Hotkey {
            target: HotkeyTarget::CaptureExtra(i),
            label: format!("附加截图快捷键 {}", i + 1),
            display,
            action_id: ControlId::RemoveCaptureHotkey(i),
            action_label: "删除",
            action_enabled: true,
        });
    }
    if cfg.hotkey_capture_extra.len() < MAX_EXTRA_CAPTURE_HOTKEYS
        || view.recording_hotkey == Some(HotkeyTarget::NewCaptureExtra)
    {
        hk_rows.push(ShortcutRowKind::AddExtra);
    }
    hk_rows.push(make_unbound_row(
        HotkeyTarget::CaptureWindow,
        "窗口截图",
        &cfg.hotkey_capture_window,
        &view.active_hotkeys.capture_window,
    ));
    hk_rows.push(make_unbound_row(
        HotkeyTarget::CaptureMonitor,
        "显示器截图",
        &cfg.hotkey_capture_monitor,
        &view.active_hotkeys.capture_monitor,
    ));
    hk_rows.push(make_unbound_row(
        HotkeyTarget::CaptureFullscreen,
        "全屏截图",
        &cfg.hotkey_capture_fullscreen,
        &view.active_hotkeys.capture_fullscreen,
    ));
    hk_rows.push(make_unbound_row(
        HotkeyTarget::CaptureLast,
        "重复上次选区",
        &cfg.hotkey_capture_last,
        &view.active_hotkeys.capture_last,
    ));
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::QuickCopy,
        label: "一键框选复制".into(),
        display: if cfg.hotkey_quick_copy.is_empty() {
            format!(
                "默认 ({})",
                view.active_hotkeys
                    .quick_copy
                    .as_deref()
                    .unwrap_or("未绑定")
            )
        } else {
            view.active_hotkeys
                .quick_copy
                .clone()
                .unwrap_or_else(|| format!("{} (被占用)", cfg.hotkey_quick_copy))
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::QuickCopy),
        action_label: "默认",
        action_enabled: !cfg.hotkey_quick_copy.is_empty(),
    });
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::DelayedCapture,
        label: format!("延迟截图（{} 秒）", cfg.delay_capture_seconds),
        display: if cfg.hotkey_delayed_capture.is_empty() {
            "未绑定".into()
        } else {
            view.active_hotkeys
                .delayed_capture
                .clone()
                .unwrap_or_else(|| format!("{} (被占用)", cfg.hotkey_delayed_capture))
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::DelayedCapture),
        action_label: "清除",
        action_enabled: !cfg.hotkey_delayed_capture.is_empty(),
    });
    hk_rows.push(make_unbound_row(
        HotkeyTarget::Ocr,
        "OCR 识别",
        &cfg.hotkey_ocr,
        &view.active_hotkeys.ocr,
    ));
    hk_rows.push(make_unbound_row(
        HotkeyTarget::TranslateSelection,
        "翻译选中文字（划词翻译）",
        &cfg.hotkey_translate_selection,
        &view.active_hotkeys.translate_selection,
    ));
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::Translate,
        label: "翻译截图".into(),
        display: if cfg.hotkey_translate.is_empty() {
            format!(
                "默认 ({})",
                view.active_hotkeys.translate.as_deref().unwrap_or("未绑定")
            )
        } else {
            view.active_hotkeys
                .translate
                .clone()
                .unwrap_or_else(|| cfg.hotkey_translate.clone())
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::Translate),
        action_label: "默认",
        action_enabled: !cfg.hotkey_translate.is_empty(),
    });
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::Record,
        label: "屏幕录制".into(),
        display: if cfg.hotkey_record.is_empty() {
            // 注册失败时显示「未绑定」，不把失败的默认值显示成已生效。
            format!(
                "默认 ({})",
                view.active_hotkeys.record.as_deref().unwrap_or("未绑定")
            )
        } else {
            view.active_hotkeys
                .record
                .clone()
                .unwrap_or_else(|| format!("{} (被占用)", cfg.hotkey_record))
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::Record),
        action_label: "默认",
        action_enabled: !cfg.hotkey_record.is_empty(),
    });
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::Pin,
        label: "剪贴板一键贴图".into(),
        display: if cfg.hotkey_pin.is_empty() {
            format!(
                "默认 ({})",
                view.active_hotkeys.pin.as_deref().unwrap_or("未绑定")
            )
        } else {
            view.active_hotkeys
                .pin
                .clone()
                .unwrap_or_else(|| cfg.hotkey_pin.clone())
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::Pin),
        action_label: "默认",
        action_enabled: !cfg.hotkey_pin.is_empty(),
    });
    hk_rows.push(ShortcutRowKind::Hotkey {
        target: HotkeyTarget::TogglePins,
        label: "隐藏 / 显示全部贴图".into(),
        display: if cfg.hotkey_toggle_pins.is_empty() {
            format!(
                "默认 ({})",
                view.active_hotkeys
                    .toggle_pins
                    .as_deref()
                    .unwrap_or("未绑定")
            )
        } else {
            view.active_hotkeys
                .toggle_pins
                .clone()
                .unwrap_or_else(|| cfg.hotkey_toggle_pins.clone())
        },
        action_id: ControlId::ResetHotkey(HotkeyTarget::TogglePins),
        action_label: "默认",
        action_enabled: !cfg.hotkey_toggle_pins.is_empty(),
    });

    // 全局快捷键
    cy = ctx.group_title(cy, "全局快捷键");
    let card_h = pt.card_pad_y * 2 + pt.row_h * hk_rows.len() as i32;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut hky = cy + pt.card_pad_y;
    let reset_w = (68.0 * s).round() as i32;
    let rec_w = (196.0 * s).round() as i32;
    let btn_gap = (10.0 * s).round() as i32;

    for (idx, row) in hk_rows.iter().enumerate() {
        let reset_rc = PhysicalRect::new(
            ctx.content_x + ctx.content_w - pt.card_pad_x - reset_w,
            hky + (pt.row_h - pt.btn_h) / 2,
            reset_w as u32,
            pt.btn_h as u32,
        );
        let rec_rc = PhysicalRect::new(
            reset_rc.x - btn_gap - rec_w,
            reset_rc.y,
            rec_w as u32,
            pt.btn_h as u32,
        );
        match row {
            ShortcutRowKind::Hotkey {
                target,
                label,
                display,
                action_id,
                action_label,
                action_enabled,
            } => {
                ctx.texts.push(TextRun {
                    x: ix,
                    y: hky,
                    width: (rec_rc.x - ix - btn_gap).max(100),
                    height: pt.row_h,
                    text: label.clone(),
                    style: TextStyle::UiBody,
                    align: TextAlign::Left,
                    color: pt.text_primary,
                });

                let is_recording = view.recording_hotkey == Some(*target);
                let rec_text = if is_recording {
                    "请按下新快捷键 (Esc 取消)"
                } else {
                    display.as_str()
                };
                draw_modern_button(
                    ctx.surface,
                    rec_rc,
                    rec_text,
                    ButtonStyle {
                        variant: if is_recording {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Secondary
                        },
                        hovered: ctx.hovered == Some(ControlId::RecordHotkey(*target)),
                        disabled: false,
                    },
                    pt,
                    ctx.texts,
                );
                ctx.hits.push(HitItem {
                    id: ControlId::RecordHotkey(*target),
                    rect: rec_rc,
                });

                draw_modern_button(
                    ctx.surface,
                    reset_rc,
                    action_label,
                    ButtonStyle {
                        variant: ButtonVariant::Secondary,
                        hovered: ctx.hovered == Some(*action_id),
                        disabled: !*action_enabled,
                    },
                    pt,
                    ctx.texts,
                );
                if *action_enabled {
                    ctx.hits.push(HitItem {
                        id: *action_id,
                        rect: reset_rc,
                    });
                }
            }
            ShortcutRowKind::AddExtra => {
                ctx.texts.push(TextRun {
                    x: ix,
                    y: hky,
                    width: (rec_rc.x - ix - btn_gap).max(100),
                    height: pt.row_h,
                    text: format!(
                        "添加自定义截图快捷键（最多 {} 个附加）",
                        MAX_EXTRA_CAPTURE_HOTKEYS
                    ),
                    style: TextStyle::UiCaption,
                    align: TextAlign::Left,
                    color: pt.text_hint,
                });
                let is_recording = view.recording_hotkey == Some(HotkeyTarget::NewCaptureExtra);
                let add_label = if is_recording {
                    "请按下新快捷键 (Esc 取消)"
                } else {
                    "+ 添加截图快捷键"
                };
                let add_rc = PhysicalRect::new(
                    rec_rc.x,
                    rec_rc.y,
                    (reset_rc.right() - rec_rc.x) as u32,
                    pt.btn_h as u32,
                );
                draw_modern_button(
                    ctx.surface,
                    add_rc,
                    add_label,
                    ButtonStyle {
                        variant: if is_recording {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Secondary
                        },
                        hovered: ctx.hovered == Some(ControlId::AddCaptureHotkey),
                        disabled: false,
                    },
                    pt,
                    ctx.texts,
                );
                ctx.hits.push(HitItem {
                    id: ControlId::AddCaptureHotkey,
                    rect: add_rc,
                });
            }
        }

        if idx + 1 < hk_rows.len() {
            ctx.draw_row_divider(hky, pt.row_h);
        }
        hky += pt.row_h;
    }
    cy += card_h + gap;

    // 内置快捷键参考表
    cy = ctx.group_title(cy, "内置快捷键");
    let items: [(&str, &str); 14] = [
        (
            "W / A / S / D",
            "逐像素（1px）微调鼠标光标位置，精准对齐与取色",
        ),
        (
            "鼠标滚轮",
            "未框选时切换父/子 UI 吸附；标注时调粗细/圆角/不透明度",
        ),
        ("Tab", "切换「窗口内 UI 元素」与「仅顶层窗口」吸附模式"),
        (
            "方向键",
            "1px 移动选区（Shift 调大小 / Ctrl 10px 快速步进）",
        ),
        ("M", "开关屏幕像素标尺与全屏十字测距参考线"),
        (
            "Shift+2 / 3",
            "快速切换「直线」（拖拽画线，支持 45° 吸附）/「箭头」；折线在同组下拉菜单中",
        ),
        ("Shift+8 / -", "快速切换「文本标注」/「斜铺防截屏水印」工具"),
        (
            "Ctrl+Z / Y",
            "撤销或重做矢量标注（点击已选色块可弹出自定义调色板）",
        ),
        ("R / Shift+R", "恢复上次截图选区 / 立即重复复制上次选区"),
        (", / .", "打开截图历史中心查看并复用历史截图"),
        (
            "Shift / C",
            "切换 HEX / RGB 色值格式 / 复制色值（记录最近 10 个）",
        ),
        ("L / G", "对选区或悬停区域启动长截图 / 区域 MP4·GIF 录屏"),
        (
            "T / E / F2",
            "OCR 识别翻译 / 贴图二次标注 / 将选区贴图到桌面",
        ),
        (
            "Ctrl+S / Enter",
            "保存为 PNG / 复制到剪贴板（Esc 或右键退出）",
        ),
    ];
    let row_h = (42.0 * s).round() as i32;
    let card_h = pt.card_pad_y * 2 + row_h * items.len() as i32;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;
    let key_w = (146.0 * s).round() as i32;
    let pill_h = (26.0 * s).round() as i32;
    for (idx, &(k, d)) in items.iter().enumerate() {
        let pill = PhysicalRect::new(ix, ry + (row_h - pill_h) / 2, key_w as u32, pill_h as u32);
        ctx.surface.fill_rounded_rect(pill, 6.0 * s, pt.pill_bg);
        ctx.texts.push(TextRun {
            x: pill.x,
            y: pill.y,
            width: key_w,
            height: pill_h,
            text: k.into(),
            style: TextStyle::UiSemibold,
            align: TextAlign::Center,
            color: pt.text_primary,
        });
        ctx.texts.push(TextRun {
            x: pill.right() + (16.0 * s).round() as i32,
            y: ry,
            width: (ctx.inner_w() - key_w - (16.0 * s).round() as i32).max(100),
            height: row_h,
            text: d.into(),
            style: TextStyle::UiBody,
            align: TextAlign::LeftEllipsis,
            color: pt.text_muted,
        });
        if idx + 1 < items.len() {
            ctx.surface
                .fill_rect(ix, ry + row_h - 1, ctx.inner_w(), 1, pt.divider);
        }
        ry += row_h;
    }
    cy + card_h
}
