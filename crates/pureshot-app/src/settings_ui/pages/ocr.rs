use pureshot_core::PhysicalRect;
use pureshot_ocr::{create_engine, AiProviderPreset, AiVisionOcrEngine};

use crate::floating_ui::{draw_modern_button, draw_panel_card, ButtonStyle, ButtonVariant};
use crate::text::{measure_text_width, TextAlign, TextRun, TextStyle};

use super::super::controls::{InputAccessory, PageCtx, PathAction, PathKind};
use super::super::state::{InputId, PathField};
use super::super::{
    ControlId, DropdownId, HitItem, AI_PROFILE_UNSAVED_LABEL, AI_PROTOCOL_OPTIONS,
    OCR_AFTER_ACTION_OPTIONS, OCR_FORMATTING_OPTIONS, OCR_OPTIONS, OCR_PUNCTUATION_OPTIONS,
};
use super::TabView;

fn ocr_path_actions(
    field: PathField,
    is_folder: bool,
    has_value: bool,
) -> (PathAction, Option<PathAction>) {
    let browse = if is_folder {
        PathAction::pick_folder(ControlId::BrowseFolder(field))
    } else {
        PathAction::pick_file(ControlId::BrowseFile(field))
    };
    let clear = has_value.then(|| PathAction::clear(ControlId::ClearPath(field), true));
    (browse, clear)
}

/// 「文字识别」页：引擎选择、回退、识别后整理与 AI 模型配置。
///
/// AI 模型配置独立于 OCR 引擎选择：除 AI OCR 外也供 AI 转 Markdown/HTML 使用，
/// 因此无论是否选择 AI 引擎都会显示并允许编辑。
pub(super) fn render_ocr_tab(ctx: &mut PageCtx<'_, '_>, view: &TabView<'_>, mut cy: i32) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let ix = ctx.inner_x();
    let gap = (32.0 * s).round() as i32;

    // 引擎
    cy = ctx.group_title(cy, "引擎");
    let card_h = pt.card_pad_y * 2 + pt.row_h * 6;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;
    let ocr_label = OCR_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.ocr_engine)
        .map(|(_, l)| *l)
        .unwrap_or("本地 OCR（默认）");
    ctx.dropdown_row(
        ry,
        "默认文字识别引擎",
        Some("截图后按 T 或点击「文字提取」时使用的识别引擎；自动模式在 AI 模型已配置时优先使用 AI，失败回退本地/Windows OCR。"),
        ocr_label,
        DropdownId::OcrEngine,
        true,
    );
    ry += pt.row_h;
    let fallback_hint = if cfg.ocr_engine == "auto" {
        Some(
            "自动模式按 AI 视觉 → 本地 OCR → Windows 原生顺序尝试；关闭后不使用 Windows 原生回退。",
        )
    } else {
        Some("首选引擎不可用时自动改用 Windows 原生 OCR，保证识别不中断。")
    };
    ctx.switch_row(
        ry,
        "自动回退 Windows OCR",
        fallback_hint,
        cfg.ocr_fallback_windows,
        ControlId::CheckOcrFallback,
        true,
    );
    ry += pt.row_h;

    let after_action_label = OCR_AFTER_ACTION_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.ocr_after_action)
        .map(|(_, l)| *l)
        .unwrap_or("仅打开文字提取窗口");
    ctx.dropdown_row(
        ry,
        "识别后动作",
        Some("适用于工具栏「文字提取」、O 键、OCR 热键与贴图识别文字；空结果或识别失败时不复制文本。"),
        after_action_label,
        DropdownId::OcrAfterAction,
        true,
    );
    ry += pt.row_h;

    let formatting_label = OCR_FORMATTING_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.ocr_formatting)
        .map(|(_, l)| *l)
        .unwrap_or("保留原样");
    ctx.dropdown_row(
        ry,
        "OCR 文本整理",
        Some("复制或导出时把 OCR 文本换行合并为段落；仅影响复制/导出的文本，显示保持原文。"),
        formatting_label,
        DropdownId::OcrFormatting,
        true,
    );
    ry += pt.row_h;

    let punctuation_label = OCR_PUNCTUATION_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.ocr_punctuation)
        .map(|(_, l)| *l)
        .unwrap_or("保持原样");
    ctx.dropdown_row(
        ry,
        "OCR 标点转换",
        Some("复制或导出时把标点转为半角或全角；仅影响复制/导出的文本，显示保持原文。"),
        punctuation_label,
        DropdownId::OcrPunctuation,
        true,
    );
    ry += pt.row_h;

    // 当前引擎就绪状态
    let ocr_cfg = cfg.to_ocr_config();
    let engine_ready = create_engine(&ocr_cfg).is_available();
    let ai_ready =
        pureshot_ocr::OcrEngine::is_available(&AiVisionOcrEngine::new(ocr_cfg.ai_vision.clone()));
    let is_native_direct = cfg.ocr_engine == "local"
        && cfg.local_ocr_bridge.trim().is_empty()
        && pureshot_ocr::LocalOcrEngine::new(ocr_cfg.local.clone())
            .native_launch_spec()
            .is_some();
    let (pill_text, pill_ok) = if cfg.ocr_engine == "auto" {
        if ai_ready {
            ("● 已就绪（AI 优先）", true)
        } else if engine_ready {
            ("● 已就绪（本地/Windows 回退）", true)
        } else {
            ("○ 待配置", false)
        }
    } else if is_native_direct {
        ("● 已就绪（内置直连模式）", true)
    } else if engine_ready {
        ("● 已就绪", true)
    } else if cfg.ocr_fallback_windows {
        ("○ 待配置（回退 Windows OCR）", false)
    } else {
        ("○ 待配置", false)
    };
    let label_end = ctx.label(
        ix,
        ry,
        pt.row_h,
        "当前引擎状态",
        Some("根据所选引擎与本页参数实时判断是否可以直接识别。"),
        (150.0 * s).round() as i32,
    );
    let pill_text_w = measure_text_width(pill_text, TextStyle::UiCaption, s).ceil() as i32;
    let pill_w = (pill_text_w + (24.0 * s).round() as i32).max((96.0 * s).round() as i32);
    let pill_h = (26.0 * s).round() as i32;
    let pill_x = (label_end + (12.0 * s).round() as i32)
        .min(ctx.content_x + ctx.content_w - pt.card_pad_x - pill_w);
    let pill_rc = PhysicalRect::new(
        pill_x,
        ry + (pt.row_h - pill_h) / 2,
        pill_w as u32,
        pill_h as u32,
    );
    let pill_bg = if pill_ok {
        if pt.dark {
            pureshot_core::Rgba::new(0x1E, 0x35, 0x25, 0xFF)
        } else {
            crate::theme::SUCCESS_SOFT
        }
    } else {
        pt.pill_bg
    };
    ctx.surface
        .fill_rounded_rect(pill_rc, pill_h as f32 * 0.5, pill_bg);
    ctx.texts.push(TextRun {
        x: pill_rc.x,
        y: pill_rc.y,
        width: pill_w,
        height: pill_h,
        text: pill_text.into(),
        style: TextStyle::UiCaption,
        align: TextAlign::Center,
        color: if pill_ok {
            if pt.dark {
                pureshot_core::Rgba::new(0x6F, 0xD9, 0x8A, 0xFF)
            } else {
                crate::theme::SUCCESS_TEXT
            }
        } else {
            pt.text_hint
        },
    });
    cy += card_h + gap;

    let engine_kind = cfg.ocr_engine.as_str();
    if matches!(engine_kind, "local" | "pp_ocr") {
        // 引擎参数
        cy = ctx.group_title(cy, "引擎参数");
        cy = match engine_kind {
            "local" => {
                let card_h = pt.card_pad_y * 2 + pt.row_h * 4;
                draw_panel_card(
                    ctx.surface,
                    PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
                    pt,
                );
                let mut r2 = cy + pt.card_pad_y;
                ctx.action_row(
                    r2,
                    "扫描本机 OCR 组件",
                    Some("自动查找系统或常用目录下已安装的本地 OCR 组件与运行库。"),
                    "自动检测",
                    88.0,
                    ButtonVariant::Primary,
                    false,
                    ControlId::AutoDetectLocalOcr,
                    true,
                );
                r2 += pt.row_h;
                let (browse, clear) = ocr_path_actions(
                    PathField::LocalOcrBridge,
                    false,
                    !cfg.local_ocr_bridge.trim().is_empty(),
                );
                ctx.path_row(
                    r2,
                    "桥接程序路径",
                    Some("可选：把第三方 OCR 命令包装成 PureShot 可调用的桥接程序。"),
                    PathKind::File,
                    &cfg.local_ocr_bridge,
                    "未设置（可选）",
                    browse,
                    clear,
                    true,
                );
                r2 += pt.row_h;
                let (browse, clear) = ocr_path_actions(
                    PathField::LocalOcrExe,
                    false,
                    !cfg.local_ocr_exe.trim().is_empty(),
                );
                ctx.path_row(
                    r2,
                    "OCR 组件路径",
                    Some("本地 OCR 识别组件可执行文件的位置。"),
                    PathKind::File,
                    &cfg.local_ocr_exe,
                    "未设置",
                    browse,
                    clear,
                    true,
                );
                r2 += pt.row_h;
                let (browse, clear) = ocr_path_actions(
                    PathField::LocalOcrDir,
                    true,
                    !cfg.local_ocr_dir.trim().is_empty(),
                );
                ctx.path_row(
                    r2,
                    "运行库目录",
                    Some("可选：本地 OCR 依赖的运行库所在目录。"),
                    PathKind::Folder,
                    &cfg.local_ocr_dir,
                    "未设置（可选）",
                    browse,
                    clear,
                    false,
                );
                cy + card_h + gap
            }
            "pp_ocr" => {
                let card_h = pt.card_pad_y * 2 + pt.row_h * 2;
                draw_panel_card(
                    ctx.surface,
                    PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
                    pt,
                );
                let mut r2 = cy + pt.card_pad_y;
                let (browse, clear) = ocr_path_actions(
                    PathField::PpOcrWorker,
                    false,
                    !cfg.pp_ocr_worker.trim().is_empty(),
                );
                ctx.path_row(
                    r2,
                    "推理子进程路径",
                    Some("PP-OCR 推理程序（如 Python 子进程或打包的可执行文件）。"),
                    PathKind::File,
                    &cfg.pp_ocr_worker,
                    "未设置",
                    browse,
                    clear,
                    true,
                );
                r2 += pt.row_h;
                let (browse, clear) = ocr_path_actions(
                    PathField::PpOcrModels,
                    true,
                    !cfg.pp_ocr_models.trim().is_empty(),
                );
                ctx.path_row(
                    r2,
                    "模型目录路径",
                    Some("PP-OCR 检测与识别模型文件所在目录。"),
                    PathKind::Folder,
                    &cfg.pp_ocr_models,
                    "未设置",
                    browse,
                    clear,
                    false,
                );
                cy + card_h + gap
            }
            _ => cy,
        };
    }

    // AI 模型配置：独立于 OCR 引擎选择，同时供 AI 文字识别与 AI 转 Markdown/HTML 使用。
    let (ai_title, ai_proto_hint) = match engine_kind {
        "ai" => (
            "AI 模型配置（必填）",
            "调用 AI 识别服务使用的请求协议，需与所填地址匹配。",
        ),
        "auto" => (
            "AI 模型配置（可选：配置后自动优先使用 AI）",
            "自动模式下 AI 字段填写完整时优先使用 AI，失败回退本地/Windows OCR；协议需与所填地址匹配。",
        ),
        _ => (
            "AI 模型配置（可选：用于 AI 转 Markdown/HTML）",
            "供 AI 转 Markdown/HTML 与 AI 多模态 OCR 共用；不配置不影响当前本地/Windows 识别。",
        ),
    };
    cy = ctx.group_title(cy, ai_title);
    let card_h = pt.card_pad_y * 2 + pt.row_h * 10;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut r2 = cy + pt.card_pad_y;
    // 厂商预设：一键填入协议、默认 Endpoint 与建议模型，不改 API Key。
    let preset = AiProviderPreset::from_key(&cfg.ai_ocr_provider);
    ctx.dropdown_row(
        r2,
        "AI 厂商预设",
        Some(preset.hint),
        preset.label,
        DropdownId::AiProviderPreset,
        true,
    );
    r2 += pt.row_h;
    let proto_label = AI_PROTOCOL_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.ai_ocr_protocol)
        .map(|(_, l)| *l)
        .unwrap_or("OpenAI 兼容协议（/chat/completions）");
    ctx.dropdown_row(
        r2,
        "接口协议",
        Some(ai_proto_hint),
        proto_label,
        DropdownId::AiProtocol,
        true,
    );
    r2 += pt.row_h;
    let (ep_hint, model_hint, key_hint) = match cfg.ai_ocr_protocol.as_str() {
        "ollama" => (
            "例如 http://127.0.0.1:11434（支持填基础地址或 /api/chat）",
            "填写本机视觉模型名称（如 qwen2.5vl / llava）",
            "本地 Ollama 通常可留空",
        ),
        "anthropic" => (
            "填写兼容 Anthropic Messages 协议的地址（如 .../v1/messages）",
            "填写支持视觉输入的模型名称",
            "点击输入或粘贴 API Key",
        ),
        _ => (
            "填写 OpenAI 兼容地址（支持填 /v1 或 /v1/chat/completions）",
            "填写支持视觉输入的模型名称",
            "点击输入或粘贴 API Key（本地接口可留空）",
        ),
    };
    ctx.input_row(
        r2,
        "API Endpoint",
        Some("AI 识别与 AI 转换服务共用的接口地址。"),
        &cfg.ai_ocr_endpoint,
        ep_hint,
        false,
        InputId::AiOcrEndpoint,
        InputAccessory::None,
        true,
    );
    r2 += pt.row_h;
    ctx.input_row(
        r2,
        "视觉模型名称",
        Some("用于识别图片文字及转 Markdown/HTML 的视觉模型，需要支持图片输入。"),
        &cfg.ai_ocr_model,
        model_hint,
        false,
        InputId::AiOcrModel,
        InputAccessory::None,
        true,
    );
    r2 += pt.row_h;
    ctx.input_row(
        r2,
        "API Key",
        Some("AI 服务的访问密钥；本地接口通常可以不填。"),
        &cfg.ai_ocr_api_key,
        key_hint,
        !view.show_ai_api_key,
        InputId::AiOcrApiKey,
        InputAccessory::EyeToggle {
            visible: view.show_ai_api_key,
            id: ControlId::ToggleAiKeyVisibility,
        },
        true,
    );
    r2 += pt.row_h;

    let test_w = (120.0 * s).round() as i32;
    let test_rc = PhysicalRect::new(
        ctx.content_x + ctx.content_w - pt.card_pad_x - test_w,
        r2 + (pt.row_h - pt.btn_h) / 2,
        test_w as u32,
        pt.btn_h as u32,
    );
    let test_disabled = view.ai_testing || !ai_ready;
    let test_label = if view.ai_testing {
        "正在测试..."
    } else {
        "测试连接"
    };
    let label_end = ctx.label(
        ix,
        r2,
        pt.row_h,
        "连接测试",
        Some("向所填接口发送一次握手请求，确认地址、模型与密钥可用。"),
        (100.0 * s).round() as i32,
    );
    let status_x = label_end + (10.0 * s).round() as i32;
    if view.ai_testing {
        ctx.texts.push(TextRun {
            x: status_x,
            y: r2,
            width: (test_rc.x - status_x - (12.0 * s).round() as i32).max(60),
            height: pt.row_h,
            text: "正在发送握手测试...".into(),
            style: TextStyle::UiCaption,
            align: TextAlign::LeftEllipsis,
            color: pt.text_hint,
        });
    } else if let Some((ok, msg)) = view.ai_test_status {
        ctx.texts.push(TextRun {
            x: status_x,
            y: r2,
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
            hovered: ctx.hovered == Some(ControlId::TestAiOcr),
            disabled: test_disabled,
        },
        pt,
        ctx.texts,
    );
    if test_disabled {
        ctx.disabled_tip(test_rc, "测试连接");
    } else {
        ctx.hits.push(HitItem {
            id: ControlId::TestAiOcr,
            rect: test_rc,
        });
    }
    ctx.draw_row_divider(r2, pt.row_h);
    r2 += pt.row_h;

    // AI 多档案：切换档案即把该档案的厂商/协议/Endpoint/模型/Key 写回上方字段。
    let active_profile_label = cfg
        .ai_profiles
        .iter()
        .find(|p| p.name == cfg.ai_active_profile.trim())
        .map(|p| p.name.as_str())
        .unwrap_or(AI_PROFILE_UNSAVED_LABEL);
    ctx.dropdown_row(
        r2,
        "AI 档案",
        Some("已保存的 AI 模型档案：选择后立即把对应厂商、协议、Endpoint、模型与 API Key 填入上方，AI 识别与 AI 转换共用；选「未保存（当前配置）」可解除关联。"),
        active_profile_label,
        DropdownId::AiProfile,
        true,
    );
    r2 += pt.row_h;

    let name_placeholder = format!("留空自动命名：{}", cfg.default_ai_profile_name());
    ctx.input_row(
        r2,
        "档案名称",
        Some("保存为档案时使用；留空按「厂商/模型」自动命名，同名档案会被覆盖，最多保存 16 个。"),
        view.ai_profile_name_input,
        &name_placeholder,
        false,
        InputId::AiProfileName,
        InputAccessory::None,
        true,
    );
    r2 += pt.row_h;

    ctx.action_row(
        r2,
        "保存当前配置为档案",
        Some("把上方当前厂商、协议、Endpoint、模型与 API Key 保存为命名档案并设为当前生效。"),
        "保存档案",
        96.0,
        ButtonVariant::Primary,
        false,
        ControlId::SaveAiProfile,
        true,
    );
    r2 += pt.row_h;

    ctx.action_row(
        r2,
        "删除当前激活档案",
        Some("删除「AI 档案」下拉中当前激活的档案；不会清空上方已填入的接口地址、模型与密钥。"),
        "删除档案",
        96.0,
        ButtonVariant::Danger,
        false,
        ControlId::DeleteAiProfile,
        false,
    );
    cy + card_h
}
