use pureshot_core::PhysicalRect;

use crate::floating_ui::draw_panel_card;

use super::super::controls::{InputAccessory, PageCtx};
use super::super::state::InputId;
use super::super::{
    selection_aspect_label, ControlId, DropdownId, CAPTURE_DOUBLE_CLICK_OPTIONS,
    CAPTURE_MIDDLE_CLICK_OPTIONS, DELAY_CAPTURE_OPTIONS, PIN_CARD_STYLE_OPTIONS,
    PIN_DBLCLK_OPTIONS, PIN_MIDDLE_CLICK_OPTIONS, SELECTION_STYLE_OPTIONS, SILENT_ACTION_OPTIONS,
    SILENT_POST_ACTION_OPTIONS, SNAP_MODE_OPTIONS,
};
use super::TabView;

/// 「截图与贴图」页：截图辅助、成品与静默执行一组，桌面贴图行为一组。
pub(super) fn render_capture_tab(
    ctx: &mut PageCtx<'_, '_>,
    view: &TabView<'_>,
    mut cy: i32,
) -> i32 {
    let pt = ctx.pt;
    let s = ctx.scale();
    let cfg = view.config;
    let gap = (32.0 * s).round() as i32;

    // 截图：提示卡、元素吸附、选区宽高比、光标、成品样式、静默执行与鼠标动作
    cy = ctx.group_title(cy, "截图");
    let card_h = pt.card_pad_y * 2 + pt.row_h * 13;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    ctx.switch_row(
        ry,
        "快捷键提示卡",
        Some("唤起截图时在屏幕角落显示全局快捷键提示，提示卡会自动避让鼠标位置。"),
        cfg.show_shortcut_guide,
        ControlId::CheckShowGuide,
        true,
    );
    ry += pt.row_h;

    let snap_label = SNAP_MODE_OPTIONS
        .iter()
        .find(|(v, _)| *v == cfg.default_window_snap)
        .map(|(_, l)| *l)
        .unwrap_or("智能最小 UI 元素（推荐）");
    ctx.dropdown_row(
        ry,
        "元素吸附模式",
        Some("框选时自动吸附到窗口或界面元素；智能模式可识别按钮、输入框等小元素。"),
        snap_label,
        DropdownId::SnapMode,
        true,
    );
    ry += pt.row_h;

    let aspect_label = selection_aspect_label(&cfg.selection_aspect);
    ctx.dropdown_row(
        ry,
        "选区宽高比",
        Some("拖拽或调整选区时默认保持的宽高比例；按住 Shift 可临时按当前比例锁定（自由时等价 1:1）。"),
        aspect_label,
        DropdownId::SelectionAspect,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "截图包含鼠标指针",
        Some("开启后普通截图与直达热键会把当前系统鼠标指针绘制进采集帧；录屏的光标设置独立。"),
        cfg.capture_cursor,
        ControlId::CheckCaptureCursor,
        true,
    );
    ry += pt.row_h;

    let delay_label = DELAY_CAPTURE_OPTIONS
        .iter()
        .find(|(v, _)| *v == cfg.delay_capture_seconds)
        .map(|(_, l)| *l)
        .unwrap_or("5 秒（默认）");
    ctx.dropdown_row(
        ry,
        "延迟截图秒数",
        Some("全局「延迟截图」快捷键按下后等待的秒数；使用托盘菜单的固定延迟项时不受此项影响。"),
        delay_label,
        DropdownId::DelayCaptureSeconds,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "误触关闭快捷键二次确认",
        Some("截图蒙层按 Esc 或录制中触发结束快捷键时，需要在 2 秒内再次触发才真正退出，防止误操作丢失内容。"),
        cfg.confirm_exit_shortcut,
        ControlId::CheckConfirmExit,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "像素级智能吸附兜底",
        Some("在 UIA 元素吸附之外，对截图快照做像素投影检测文本行与图标区域作为额外吸附候选；关闭后保持仅 UIA 元素吸附。"),
        cfg.smart_pixel_snap,
        ControlId::CheckSmartPixelSnap,
        true,
    );
    ry += pt.row_h;

    let style_label = SELECTION_STYLE_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.selection_style)
        .map(|(_, l)| *l)
        .unwrap_or("无样式（默认）");
    ctx.dropdown_row(
        ry,
        "选区成品样式",
        Some("应用于复制、保存与贴图成品帧的样式预设，不改变选区与标注坐标；圆角卡片带柔和阴影，输出尺寸会略大于选区。"),
        style_label,
        DropdownId::SelectionStyle,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "启用静默执行",
        Some("开启后，快速选区热键完成选区即按静默主操作直接执行，不再停留编辑；默认关闭。"),
        cfg.silent_execution_enabled,
        ControlId::CheckSilentExecution,
        true,
    );
    ry += pt.row_h;

    let silent_action_label = SILENT_ACTION_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.silent_execution_action)
        .map(|(_, l)| *l)
        .unwrap_or("复制图片");
    ctx.dropdown_row(
        ry,
        "静默主操作",
        Some("静默执行时执行的主操作：复制图片、贴图、保存到目录或文字识别。"),
        silent_action_label,
        DropdownId::SilentAction,
        true,
    );
    ry += pt.row_h;

    let silent_post_label = SILENT_POST_ACTION_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.silent_post_action)
        .map(|(_, l)| *l)
        .unwrap_or("无");
    ctx.dropdown_row(
        ry,
        "静默后置动作",
        Some("静默主操作完成后追加的一次性动作，例如复制后保存、贴图后复制图片、保存后复制文件。"),
        silent_post_label,
        DropdownId::SilentPostAction,
        true,
    );
    ry += pt.row_h;

    let capture_double_label = CAPTURE_DOUBLE_CLICK_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.capture_double_click_action)
        .map(|(_, l)| *l)
        .unwrap_or("复制图片（默认）");
    ctx.dropdown_row(
        ry,
        "截图双击操作",
        Some("在截图蒙层中双击选区时执行的动作；默认复制图片。"),
        capture_double_label,
        DropdownId::CaptureDoubleClick,
        true,
    );
    ry += pt.row_h;

    let capture_middle_label = CAPTURE_MIDDLE_CLICK_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.capture_middle_click_action)
        .map(|(_, l)| *l)
        .unwrap_or("无动作");
    ctx.dropdown_row(
        ry,
        "截图中键操作",
        Some("在截图蒙层中点击鼠标中键时执行的动作；默认无动作。"),
        capture_middle_label,
        DropdownId::CaptureMiddleClick,
        false,
    );
    cy += card_h + gap;

    // 贴图：外观、双击、置顶、持久化与动作小包
    cy = ctx.group_title(cy, "贴图");
    let card_h = pt.card_pad_y * 2 + pt.row_h * 10;
    draw_panel_card(
        ctx.surface,
        PhysicalRect::new(ctx.content_x, cy, ctx.content_w as u32, card_h as u32),
        pt,
    );
    let mut ry = cy + pt.card_pad_y;

    let pin_style_label = PIN_CARD_STYLE_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.pin_card_style)
        .map(|(_, l)| *l)
        .unwrap_or("主题色光晕（推荐）");
    ctx.dropdown_row(
        ry,
        "贴图边框与光晕",
        Some("贴图窗口边缘的高亮样式：主题色光晕更醒目，极简灰影更低调。"),
        pin_style_label,
        DropdownId::PinCardStyle,
        true,
    );
    ry += pt.row_h;

    let pin_dbl_label = PIN_DBLCLK_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.pin_double_click)
        .map(|(_, l)| *l)
        .unwrap_or("关闭贴图（默认）");
    ctx.dropdown_row(
        ry,
        "双击贴图操作",
        Some("双击贴在桌面上的截图时执行的动作。"),
        pin_dbl_label,
        DropdownId::PinDoubleClick,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "新建贴图时默认置顶",
        Some("新贴出的截图窗口默认显示在其他窗口上方；可在贴图右键菜单单独切换。"),
        cfg.pin_default_topmost,
        ControlId::CheckPinTopmost,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "重启后恢复活动贴图",
        Some("正常退出时保存活动贴图（位置、缩放、不透明度和置顶等状态），下次启动自动恢复；强制结束程序不保存。"),
        cfg.pin_persist,
        ControlId::CheckPinPersist,
        true,
    );
    ry += pt.row_h;

    let persist_limit_text = cfg.pin_persist_limit.to_string();
    ctx.input_row(
        ry,
        "持久化贴图数量上限",
        Some("重启后最多恢复的贴图数量，超出时丢弃最早创建的贴图，范围 1–50。"),
        &persist_limit_text,
        "20",
        false,
        InputId::PinPersistLimit,
        InputAccessory::None,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "保留最近关闭的贴图",
        Some("把最近关闭的贴图保存到本地归档，可从托盘菜单恢复；启动时不会自动恢复已关闭的贴图。"),
        cfg.pin_persist_closed,
        ControlId::CheckPinPersistClosed,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "长图贴图自动适配屏幕",
        Some("贴出的长图超过屏幕可用区域时自动缩小到能完整显示，未超出的贴图保持 100% 尺寸。"),
        cfg.pin_auto_fit,
        ControlId::CheckPinAutoFit,
        true,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "复制后关闭贴图",
        Some("在贴图上执行复制后自动关闭该贴图窗口。"),
        cfg.pin_copy_close,
        ControlId::CheckPinCopyClose,
        true,
    );
    ry += pt.row_h;

    let pin_middle_label = PIN_MIDDLE_CLICK_OPTIONS
        .iter()
        .find(|(k, _)| *k == cfg.pin_middle_click_action)
        .map(|(_, l)| *l)
        .unwrap_or("无动作");
    ctx.dropdown_row(
        ry,
        "贴图中键操作",
        Some("在贴图窗口上点击鼠标中键时执行的动作：关闭贴图或还原 100% 尺寸；默认无动作。"),
        pin_middle_label,
        DropdownId::PinMiddleClick,
        false,
    );
    ry += pt.row_h;

    ctx.switch_row(
        ry,
        "贴图拖到顶部自动收起",
        Some("拖动贴图到所在屏幕工作区顶部边缘后松开，贴图收起为顶部窄条，单击窄条恢复显示；关闭后贴图可自由放置到任意位置。"),
        cfg.pin_hide_to_top,
        ControlId::CheckPinHideToTop,
        false,
    );

    cy + card_h
}
