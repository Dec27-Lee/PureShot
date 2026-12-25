use pureshot_core::PhysicalRect;

use crate::floating_ui::{draw_modern_button, draw_panel_card, ButtonStyle, ButtonVariant};
use crate::text::{TextAlign, TextRun, TextStyle};

use super::super::controls::{InputAccessory, PageCtx};
use super::super::state::InputId;
use super::super::{
    ControlId, DropdownId, HitItem, AI_PROTOCOL_OPTIONS, TRANSLATE_ENGINE_OPTIONS,
    TRANSLATE_FREE_PRIORITY_OPTIONS, TRANSLATE_LANG_OPTIONS,
};
use super::TabView;

/// 「翻译」页：翻译方式、目标语言与 AI 模型配置。
pub(super) fn render_translate_tab(
    ctx: &mut PageCtx<'_, '_>,
    view: &TabView<'_>,
    mut cy: i32,
) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();
    let gap = (32.0 * s).round() as i32;

    // 翻译方式
    cy = ctx.group_title(cy, "翻译");
    let show_priority = cfg.translate_engine != "ai";
    let rows = if show_priority { 3 } else { 2 };
    let card_h = pt.card_pad_y * 2 + pt.row_h * rows;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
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
        Some("自动：AI 模型已配置时用 AI，否则用免 Key 在线翻译。"),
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
        Some("翻译截图文字的目标语言；自动判断在中文与英文之间互换。"),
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
            Some("免 Key 翻译优先使用的在线渠道，失败时自动切换另一渠道。"),
            priority_label,
            DropdownId::TranslateFreePriority,
            false,
        );
    }
    cy += card_h + gap;

    if cfg.translate_engine == "free" {
        return cy;
    }

    // AI 模型配置
    let ai_required = cfg.translate_engine == "ai";
    cy = ctx.group_title(
        cy,
        if ai_required {
            "AI 模型配置（必填）"
        } else {
            "AI 模型配置（可选）"
        },
    );
    let card_h = pt.card_pad_y * 2 + pt.row_h * 5;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ty = cy + pt.card_pad_y;
    let proto_label = AI_PROTOCOL_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.translate_protocol)
        .map(|(_, l)| *l)
        .unwrap_or("OpenAI 兼容协议（/chat/completions）");
    ctx.dropdown_row(
        ty,
        "AI 接口协议",
        Some("AI 翻译服务使用的请求协议，需与所填地址匹配。"),
        proto_label,
        DropdownId::TranslateProtocol,
        true,
    );
    ty += pt.row_h;
    ctx.input_row(
        ty,
        "AI Endpoint",
        Some("AI 翻译服务的接口地址。"),
        &cfg.translate_endpoint,
        "例如 https://api.openai.com/v1",
        false,
        InputId::TranslateEndpoint,
        InputAccessory::None,
        true,
    );
    ty += pt.row_h;
    ctx.input_row(
        ty,
        "AI 模型名称",
        Some("用于翻译文字的模型名称。"),
        &cfg.translate_model,
        "例如 gpt-4o-mini / qwen-plus",
        false,
        InputId::TranslateModel,
        InputAccessory::None,
        true,
    );
    ty += pt.row_h;
    ctx.input_row(
        ty,
        "AI API Key",
        Some("AI 服务的访问密钥；本地接口通常可以不填。"),
        &cfg.translate_api_key,
        "点击输入或粘贴 API Key",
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
    let test_w = (120.0 * s).round() as i32;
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
        "测试连接"
    };
    let label_end = ctx.label(
        ix,
        ty,
        pt.row_h,
        "连接测试",
        Some("向所填接口发送一次握手请求，确认地址、模型与密钥可用。"),
        (100.0 * s).round() as i32,
    );
    let status_x = label_end + (10.0 * s).round() as i32;
    if view.translate_testing {
        ctx.texts.push(TextRun {
            x: status_x,
            y: ty,
            width: (test_rc.x - status_x - (12.0 * s).round() as i32).max(60),
            height: pt.row_h,
            text: "正在发送握手测试...".into(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: pt.text_hint,
        });
    } else if let Some((ok, msg)) = view.translate_test_status {
        ctx.texts.push(TextRun {
            x: status_x,
            y: ty,
            width: (test_rc.x - status_x - (12.0 * s).round() as i32).max(60),
            height: pt.row_h,
            text: msg.clone(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: if *ok {
                if pt.dark {
                    pureshot_core::Rgba::new(0x6F, 0xD9, 0x8A, 0xFF)
                } else {
                    crate::theme::SUCCESS_TEXT
                }
            } else {
                crate::theme::DANGER
            },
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
    if test_disabled {
        ctx.disabled_tip(test_rc, "测试连接");
    } else {
        ctx.hits.push(HitItem {
            id: ControlId::TestTranslate,
            rect: test_rc,
        });
    }

    cy + card_h
}
