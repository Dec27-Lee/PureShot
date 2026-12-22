use pureshot_core::PhysicalRect;

use crate::floating_ui::{draw_modern_button, draw_panel_card, ButtonStyle, ButtonVariant};
use crate::text::{TextAlign, TextRun, TextStyle};
use crate::theme::{DANGER, SUCCESS_TEXT, TEXT_HINT, TOOLBAR_ICON};

use super::super::controls::{InputAccessory, PageCtx};
use super::super::state::InputId;
use super::super::{
    ControlId, DropdownId, HitItem, AI_PROTOCOL_OPTIONS, TRANSLATE_ENGINE_OPTIONS,
    TRANSLATE_FREE_PRIORITY_OPTIONS, TRANSLATE_LANG_OPTIONS,
};
use super::TabView;

pub(super) fn render_translate_tab(
    ctx: &mut PageCtx<'_, '_>,
    view: &TabView<'_>,
    mut cy: i32,
) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;

    // 卡片 1：翻译方式、目标语言与免 Key 渠道优先级
    let show_priority = cfg.translate_engine != "ai";
    let card1_rows = if show_priority { 3 } else { 2 };
    let card1_h = pt.card_pad_y * 2 + pt.row_h * card1_rows;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card1_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    let engine_label = TRANSLATE_ENGINE_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.translate_engine)
        .map(|(_, l)| *l)
        .unwrap_or("自动（AI 已配置时优先）");
    ctx.dropdown_row(
        ry,
        "翻译方式",
        engine_label,
        DropdownId::TranslateEngine,
        true,
    );
    ry += pt.row_h;

    let lang_label = TRANSLATE_LANG_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.translate_target_lang)
        .map(|(_, l)| *l)
        .unwrap_or("自动判断（中文 ↔ 英文）");
    ctx.dropdown_row(
        ry,
        "目标语言",
        lang_label,
        DropdownId::TranslateLang,
        show_priority,
    );
    ry += pt.row_h;

    if show_priority {
        let priority_label = TRANSLATE_FREE_PRIORITY_OPTIONS
            .iter()
            .find(|(k, _)| *k == cfg.translate_free_priority)
            .map(|(_, l)| *l)
            .unwrap_or("Bing（推荐）");
        ctx.dropdown_row(
            ry,
            "免 Key 渠道优先级",
            priority_label,
            DropdownId::TranslateFreePriority,
            false,
        );
    }
    cy += card1_h;

    if cfg.translate_engine == "free" {
        return cy;
    }

    // 卡片 2：AI 模型配置（自动模式下为可选，AI 模式下为必填）
    cy += (22.0 * s).round() as i32;
    let ai_required = cfg.translate_engine == "ai";
    ctx.draw_section_title(
        cy,
        if ai_required {
            "AI 模型配置（必填）"
        } else {
            "AI 模型配置（可选）"
        },
    );
    cy += (40.0 * s).round() as i32;

    let ai_card_h = pt.card_pad_y * 2 + pt.row_h * 5;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, ai_card_h as u32),
        pt,
    );
    let mut ty = cy + pt.card_pad_y;
    let ix = ctx.inner_x();

    let proto_label = AI_PROTOCOL_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.translate_protocol)
        .map(|(_, l)| *l)
        .unwrap_or("OpenAI 兼容协议（/chat/completions）");
    ctx.dropdown_row(
        ty,
        "AI 接口协议",
        proto_label,
        DropdownId::TranslateProtocol,
        true,
    );
    ty += pt.row_h;

    ctx.input_row(
        ty,
        "AI Endpoint",
        &cfg.translate_endpoint,
        "",
        false,
        InputId::TranslateEndpoint,
        InputAccessory::None,
        true,
    );
    ty += pt.row_h;
    ctx.input_row(
        ty,
        "AI 模型名称",
        &cfg.translate_model,
        "",
        false,
        InputId::TranslateModel,
        InputAccessory::None,
        true,
    );
    ty += pt.row_h;
    ctx.input_row(
        ty,
        "AI API Key",
        &cfg.translate_api_key,
        "",
        !view.show_translate_api_key,
        InputId::TranslateApiKey,
        InputAccessory::EyeToggle {
            visible: view.show_translate_api_key,
            id: ControlId::ToggleTranslateKeyVisibility,
        },
        true,
    );
    ty += pt.row_h;

    let trans_ai_cfg = pureshot_ocr::AiVisionOcrConfig {
        protocol: pureshot_ocr::AiApiProtocol::from_key(&cfg.translate_protocol),
        endpoint: cfg.translate_endpoint.trim().to_string(),
        api_key: cfg.translate_api_key.trim().to_string(),
        model: cfg.translate_model.trim().to_string(),
        ..pureshot_ocr::AiVisionOcrConfig::default()
    };
    let trans_ai_ready =
        pureshot_ocr::OcrEngine::is_available(&pureshot_ocr::AiVisionOcrEngine::new(trans_ai_cfg));
    let test_w = (132.0 * s).round() as i32;
    let test_rc = PhysicalRect::new(
        ctx.content_x + ctx.content_w - pt.card_pad_x - test_w,
        ty + (pt.row_h - pt.btn_h) / 2,
        test_w as u32,
        pt.btn_h as u32,
    );
    let test_disabled = view.translate_testing || !trans_ai_ready;
    let test_label = if view.translate_testing {
        "正在测试..."
    } else {
        "测试翻译连接"
    };
    let lbl_w = (88.0 * s).round() as i32;
    ctx.texts.push(TextRun {
        x: ix,
        y: ty,
        width: lbl_w,
        height: pt.row_h,
        text: "连接测试".into(),
        style: TextStyle::UiBody,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    if view.translate_testing {
        let status_x = ix + lbl_w + (8.0 * s).round() as i32;
        ctx.texts.push(TextRun {
            x: status_x,
            y: ty,
            width: (test_rc.x - status_x - (12.0 * s).round() as i32).max(60),
            height: pt.row_h,
            text: "正在发送握手测试...".into(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: TEXT_HINT,
        });
    } else if let Some((ok, msg)) = view.translate_test_status {
        let status_x = ix + lbl_w + (8.0 * s).round() as i32;
        ctx.texts.push(TextRun {
            x: status_x,
            y: ty,
            width: (test_rc.x - status_x - (12.0 * s).round() as i32).max(60),
            height: pt.row_h,
            text: msg.clone(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: if *ok { SUCCESS_TEXT } else { DANGER },
        });
    }
    draw_modern_button(
        ctx.surface,
        test_rc,
        test_label,
        ButtonStyle {
            variant: ButtonVariant::Primary,
            hovered: ctx.hovered == Some(ControlId::TestTranslate),
            disabled: test_disabled,
        },
        pt,
        ctx.texts,
    );
    if !test_disabled {
        ctx.hits.push(HitItem {
            id: ControlId::TestTranslate,
            rect: test_rc,
        });
    }

    cy + ai_card_h
}
