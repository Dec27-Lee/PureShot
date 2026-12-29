//! 设置中心通用表单控件与顶层浮层绘制模块。
//!
//! 职责划分：
//! - [`PageCtx`]：封装当前页渲染上下文（像素画布、文本队列、命中列表、悬浮提示、面板主题与交互状态），
//!   提供分组标题、开关行、下拉选择行、分段切换行、输入框行、操作按钮行、单行路径行与问号说明；
//! - [`draw_overlay_layer`]：在第二阶段覆盖绘制无边框窗口顶部栏（页面图标/名称/三个窗口按钮）、
//!   现代半透明滚动条、悬浮下拉菜单与悬浮提示气泡。

use std::borrow::Cow;

use pureshot_core::{PhysicalRect, Rgba};
use pureshot_ocr::AiProviderPreset;
use pureshot_ui::selection_aspect::AspectRatio;

use crate::config::AppConfig;
use crate::floating_ui::{
    draw_modern_button, draw_modern_dropdown, draw_modern_input, draw_modern_switch, ButtonStyle,
    ButtonVariant,
};
use crate::icons::{
    draw_eye_icon, draw_file_icon, draw_folder_icon, draw_help_icon, draw_reset_icon,
    draw_settings_icon, draw_toolbar_icon_sized, draw_window_control_icon, WindowControlIcon,
};
use crate::render::Surface;
use crate::session::ToolbarAction;
use crate::text::{measure_text_width, TextAlign, TextRun, TextStyle};
use crate::theme::{PanelTheme, DANGER_BTN_HOVER, WHITE};

use super::state::InputId;
use super::{
    ControlId, DropdownId, HitItem, SettingsTab, TipItem, AI_PROFILE_UNSAVED_LABEL,
    AI_PROTOCOL_OPTIONS, ANNO_CORNER_RADIUS_OPTIONS, ANNO_TEXT_SIZE_OPTIONS,
    ANNO_THICKNESS_OPTIONS, CAPTURE_DOUBLE_CLICK_OPTIONS, CAPTURE_MIDDLE_CLICK_OPTIONS,
    DELAY_CAPTURE_OPTIONS, HISTORY_LIMIT_OPTIONS, HISTORY_MODE_OPTIONS, OCR_AFTER_ACTION_OPTIONS,
    OCR_FORMATTING_OPTIONS, OCR_OPTIONS, OCR_PUNCTUATION_OPTIONS, PIN_CARD_STYLE_OPTIONS,
    PIN_DBLCLK_OPTIONS, PIN_MIDDLE_CLICK_OPTIONS, PNG_COMPRESSION_OPTIONS,
    SAVE_IMAGE_FORMAT_OPTIONS, SELECTION_STYLE_OPTIONS, SILENT_ACTION_OPTIONS,
    SILENT_POST_ACTION_OPTIONS, SNAP_MODE_OPTIONS, TRANSLATE_ENGINE_OPTIONS,
    TRANSLATE_FREE_PRIORITY_OPTIONS, TRANSLATE_LANG_OPTIONS, UPDATE_INTERVAL_OPTIONS,
    WATERMARK_ANGLE_OPTIONS, WATERMARK_OPACITY_OPTIONS,
};

/// 输入框行右侧可选附属控件（目前仅用于 API Key 明文显示/隐藏切换）。
#[derive(Debug, Clone, Copy)]
pub(super) enum InputAccessory {
    None,
    EyeToggle { visible: bool, id: ControlId },
}

/// 路径预览控件对应的目标类型（区分目录与文件图标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PathKind {
    Folder,
    File,
}

/// 路径行尾部图标按钮。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PathActionIcon {
    PickFolder,
    PickFile,
    Reset,
    Clear,
}

/// 路径行尾部图标按钮描述。
#[derive(Debug, Clone, Copy)]
pub(super) struct PathAction {
    pub id: ControlId,
    pub enabled: bool,
    pub icon: PathActionIcon,
}

impl PathAction {
    pub(super) fn pick_folder(id: ControlId) -> Self {
        Self {
            id,
            enabled: true,
            icon: PathActionIcon::PickFolder,
        }
    }

    pub(super) fn pick_file(id: ControlId) -> Self {
        Self {
            id,
            enabled: true,
            icon: PathActionIcon::PickFile,
        }
    }

    pub(super) fn reset(id: ControlId, enabled: bool) -> Self {
        Self {
            id,
            enabled,
            icon: PathActionIcon::Reset,
        }
    }

    pub(super) fn clear(id: ControlId, enabled: bool) -> Self {
        Self {
            id,
            enabled,
            icon: PathActionIcon::Clear,
        }
    }
}

/// 表单行共享上下文，消除各分页重复传递 10+ 绘图参数的样板代码。
pub(super) struct PageCtx<'a, 'b> {
    pub surface: &'a mut Surface<'b>,
    pub texts: &'a mut Vec<TextRun>,
    pub hits: &'a mut Vec<HitItem>,
    pub tips: &'a mut Vec<TipItem>,
    pub pt: PanelTheme,
    pub content_x: i32,
    pub content_w: i32,
    pub hovered: Option<ControlId>,
    pub open_dropdown: Option<(DropdownId, PhysicalRect)>,
    pub focused_input: Option<InputId>,
}

impl PageCtx<'_, '_> {
    #[inline]
    pub fn scale(&self) -> f32 {
        self.pt.scale
    }

    #[inline]
    pub fn inner_x(&self) -> i32 {
        self.content_x + self.pt.card_pad_x
    }

    #[inline]
    pub fn inner_w(&self) -> i32 {
        self.content_w - self.pt.card_pad_x * 2
    }

    /// 分组标题：绘制在卡片外，返回下方卡片的起始 Y。
    ///
    /// 行高 28dp、标题与卡片间距 [`PanelTheme::group_gap`]，与 CC Switch 的分组节奏一致；
    /// 卡片与下一分组之间由页面 `gap`（36dp）控制。
    pub fn group_title(&mut self, y: i32, title: &str) -> i32 {
        let s = self.scale();
        let h = (28.0 * s).round() as i32;
        self.texts.push(TextRun {
            x: self.content_x,
            y,
            width: self.content_w,
            height: h,
            text: title.into(),
            style: TextStyle::UiGroup,
            align: TextAlign::Left,
            color: self.pt.text_primary,
        });
        y + h + self.pt.group_gap
    }

    pub fn draw_row_divider(&mut self, row_y: i32, row_h: i32) {
        self.surface.fill_rect(
            self.inner_x(),
            row_y + row_h - 1,
            self.inner_w(),
            1,
            self.pt.divider,
        );
    }

    /// 绘制行首名称，返回名称（含可选问号）结束的 X 坐标。
    ///
    /// 统一使用 13/500 的 [`TextStyle::UiLabel`]（对齐 CC Switch 的 body + font-medium）。
    #[allow(clippy::too_many_arguments)]
    fn draw_label(
        &mut self,
        x: i32,
        row_y: i32,
        row_h: i32,
        label: &str,
        hint: Option<&'static str>,
        max_w: i32,
        color: Rgba,
    ) -> i32 {
        let s = self.scale();
        let style = TextStyle::UiLabel;
        let tw = (measure_text_width(label, style, s).ceil() as i32).min(max_w.max(40));
        self.texts.push(TextRun {
            x,
            y: row_y,
            width: max_w,
            height: row_h,
            text: label.into(),
            style,
            align: TextAlign::LeftEllipsis,
            color,
        });
        let mut end = x + tw;
        if let Some(text) = hint {
            let gap = (6.0 * s).round() as i32;
            let sz = (18.0 * s).round() as i32;
            end += gap + sz;
            self.hint_mark_at(end - sz, row_y + (row_h - sz) / 2, text);
        }
        end
    }

    /// 供页面自定义行使用的行首名称（可带问号），返回结束 X。
    pub fn label(
        &mut self,
        x: i32,
        row_y: i32,
        row_h: i32,
        text: &str,
        hint: Option<&'static str>,
        max_w: i32,
    ) -> i32 {
        self.draw_label(x, row_y, row_h, text, hint, max_w, self.pt.text_primary)
    }

    /// 在指定位置绘制问号说明图标，悬停时展示说明气泡。
    pub fn hint_mark_at(&mut self, x: i32, y: i32, text: &'static str) {
        let s = self.scale();
        let sz = (18.0 * s).round() as i32;
        let idx = self.tips.len();
        let hovered = self.hovered == Some(ControlId::Hint(idx));
        let cx = x as f32 + sz as f32 * 0.5;
        let cy = y as f32 + sz as f32 * 0.5;
        if hovered {
            // 与 CC Switch 一致：悬停给「?」一圈浅色圆底，明确这是个可点的说明入口。
            self.surface
                .fill_circle(cx, cy, sz as f32 * 0.5, self.pt.hover_bg);
        }
        draw_help_icon(
            self.surface,
            cx,
            cy,
            s,
            if hovered {
                self.pt.accent
            } else {
                self.pt.text_hint
            },
        );
        let anchor = PhysicalRect::new(x, y, sz as u32, sz as u32);
        self.hits.push(HitItem {
            id: ControlId::Hint(idx),
            rect: anchor,
        });
        self.tips.push(TipItem {
            id: ControlId::Hint(idx),
            anchor,
            text: text.into(),
        });
    }

    /// 为禁用控件登记悬浮说明：命中只更新 hovered，不参与点击动作。
    pub(super) fn disabled_tip(
        &mut self,
        rect: PhysicalRect,
        text: impl Into<std::borrow::Cow<'static, str>>,
    ) {
        let idx = self.tips.len();
        let id = ControlId::Tip(idx);
        self.hits.push(HitItem { id, rect });
        self.tips.push(TipItem {
            id,
            anchor: rect,
            text: text.into(),
        });
    }

    /// 左侧名称（可带问号）+ 右侧开关的标准行；点击整行切换。
    pub fn switch_row(
        &mut self,
        row_y: i32,
        label: &str,
        hint: Option<&'static str>,
        checked: bool,
        id: ControlId,
        divider_below: bool,
    ) {
        let s = self.scale();
        let ix = self.inner_x();
        let iw = self.inner_w();
        let sw_w = (30.0 * s).round() as i32;
        let sw_h = (18.0 * s).round() as i32;
        let sw_x = ix + iw - sw_w;
        let sw_y = row_y + (self.pt.row_h - sw_h) / 2;
        let max_label = iw - sw_w - (24.0 * s).round() as i32;
        // 整行命中先入栈：问号的命中在 draw_label 里更晚加入，点击问号时必须优先命中问号，
        // 否则会被整行命中覆盖，点说明图标反而切换了开关并触发自动保存。
        self.hits.push(HitItem {
            id,
            rect: PhysicalRect::new(ix, row_y, iw as u32, self.pt.row_h as u32),
        });
        self.draw_label(
            ix,
            row_y,
            self.pt.row_h,
            label,
            hint,
            max_label,
            self.pt.text_primary,
        );
        draw_modern_switch(
            self.surface,
            PhysicalRect::new(sw_x, sw_y, sw_w as u32, sw_h as u32),
            checked,
            self.hovered == Some(id),
            self.pt,
        );
        if divider_below {
            self.draw_row_divider(row_y, self.pt.row_h);
        }
    }

    pub fn dropdown_row(
        &mut self,
        row_y: i32,
        label: &str,
        hint: Option<&'static str>,
        val_label: &str,
        dd_id: DropdownId,
        divider_below: bool,
    ) {
        let s = self.scale();
        let ix = self.inner_x();
        let dd_w = self.pt.dropdown_w.min(self.inner_w() / 2);
        let dd_x = self.content_x + self.content_w - self.pt.card_pad_x - dd_w;
        let dd_rect = PhysicalRect::new(
            dd_x,
            row_y + (self.pt.row_h - self.pt.dropdown_h) / 2,
            dd_w as u32,
            self.pt.dropdown_h as u32,
        );
        self.draw_label(
            ix,
            row_y,
            self.pt.row_h,
            label,
            hint,
            (dd_x - ix - (12.0 * s).round() as i32).max(80),
            self.pt.text_primary,
        );
        let is_open = self.open_dropdown.is_some_and(|(id, _)| id == dd_id);
        let is_hov = self.hovered == Some(ControlId::Dropdown(dd_id));
        draw_modern_dropdown(
            self.surface,
            dd_rect,
            val_label,
            is_open,
            is_hov,
            self.pt,
            self.texts,
        );
        self.hits.push(HitItem {
            id: ControlId::Dropdown(dd_id),
            rect: dd_rect,
        });
        if divider_below {
            self.draw_row_divider(row_y, self.pt.row_h);
        }
    }

    /// 左侧名称 + 右侧分段切换（如明暗模式三选一）。
    pub fn segmented_row(
        &mut self,
        row_y: i32,
        label: &str,
        hint: Option<&'static str>,
        options: &[(&str, bool)],
        ids: &[ControlId],
        divider_below: bool,
    ) {
        let s = self.scale();
        let ix = self.inner_x();
        let item_w = (86.0 * s).round() as i32;
        // 对齐 CC Switch 的 sm 分段控件：高 28dp、内衬 3dp、外圆角 8dp、内圆角 5dp。
        let pad = (3.0 * s).round() as i32;
        let seg_h = (28.0 * s).round() as i32;
        let item_h = seg_h - pad * 2;
        let seg_w = item_w * options.len() as i32 + pad * 2;
        let seg_x = self.content_x + self.content_w - self.pt.card_pad_x - seg_w;
        let seg_rect = PhysicalRect::new(
            seg_x,
            row_y + (self.pt.row_h - seg_h) / 2,
            seg_w as u32,
            seg_h as u32,
        );
        self.surface
            .fill_rounded_rect(seg_rect, 8.0 * s, self.pt.divider);
        self.draw_label(
            ix,
            row_y,
            self.pt.row_h,
            label,
            hint,
            (seg_x - ix - (12.0 * s).round() as i32).max(80),
            self.pt.text_primary,
        );
        for (i, (text, selected)) in options.iter().enumerate() {
            let item_rect = PhysicalRect::new(
                seg_x + pad + i as i32 * item_w,
                seg_rect.y + pad,
                item_w as u32,
                item_h as u32,
            );
            let id = ids
                .get(i)
                .copied()
                .unwrap_or(ControlId::ThemeSegment(i as u8));
            let hovered = self.hovered == Some(id);
            if *selected {
                self.surface
                    .fill_rounded_rect(item_rect, 5.0 * s, self.pt.selected_bg);
                if !self.pt.dark {
                    self.surface
                        .stroke_rounded_rect(item_rect, 5.0 * s, 1.0, self.pt.border);
                }
            } else if hovered {
                self.surface
                    .fill_rounded_rect(item_rect, 5.0 * s, self.pt.hover_bg);
            }
            self.texts.push(TextRun {
                x: item_rect.x,
                y: item_rect.y,
                width: item_rect.width as i32,
                height: item_rect.height as i32,
                text: (*text).into(),
                // CC Switch 的分段控件未选中/选中都是 font-medium，只变文字颜色。
                style: TextStyle::UiLabel,
                align: TextAlign::Center,
                color: if *selected {
                    self.pt.text_primary
                } else {
                    self.pt.text_muted
                },
            });
            self.hits.push(HitItem {
                id,
                rect: item_rect,
            });
        }
        if divider_below {
            self.draw_row_divider(row_y, self.pt.row_h);
        }
    }

    /// 左侧标签 + 右侧单个操作按钮的标准行。
    #[allow(clippy::too_many_arguments)]
    pub fn action_row(
        &mut self,
        row_y: i32,
        label: &str,
        hint: Option<&'static str>,
        btn_label: &str,
        btn_width_dp: f32,
        variant: ButtonVariant,
        disabled: bool,
        id: ControlId,
        divider_below: bool,
    ) {
        let s = self.scale();
        let ix = self.inner_x();
        let btn_w = (btn_width_dp * s).round() as i32;
        let btn_x = self.content_x + self.content_w - self.pt.card_pad_x - btn_w;
        let btn_rc = PhysicalRect::new(
            btn_x,
            row_y + (self.pt.row_h - self.pt.btn_h) / 2,
            btn_w as u32,
            self.pt.btn_h as u32,
        );
        self.draw_label(
            ix,
            row_y,
            self.pt.row_h,
            label,
            hint,
            (btn_x - ix - (12.0 * s).round() as i32).max(80),
            self.pt.text_primary,
        );
        draw_modern_button(
            self.surface,
            btn_rc,
            btn_label,
            ButtonStyle {
                variant,
                hovered: self.hovered == Some(id),
                disabled,
            },
            self.pt,
            self.texts,
        );
        if disabled {
            // 悬停只说明按钮含义（按钮文案），不重复置灰已经表达出的「不能点」。
            self.disabled_tip(btn_rc, btn_label.to_string());
        } else {
            self.hits.push(HitItem { id, rect: btn_rc });
        }
        if divider_below {
            self.draw_row_divider(row_y, self.pt.row_h);
        }
    }

    /// 单行路径行：左侧名称与问号，中部只读路径槽，尾部图标按钮（选择 / 恢复或清除）。
    #[allow(clippy::too_many_arguments)]
    pub fn path_row(
        &mut self,
        row_y: i32,
        label: &str,
        hint: Option<&'static str>,
        kind: PathKind,
        value: &str,
        placeholder: &str,
        browse: PathAction,
        secondary: Option<PathAction>,
        divider_below: bool,
    ) {
        let s = self.scale();
        let ix = self.inner_x();
        let iw = self.inner_w();
        let btn_sz = (30.0 * s).round() as i32;
        let gap = (8.0 * s).round() as i32;
        let well_h = (32.0 * s).round() as i32;
        let well_y = row_y + (self.pt.row_h - well_h) / 2;

        let right_edge = ix + iw;
        let sec_x = right_edge - btn_sz;
        let pri_x = sec_x - gap - btn_sz;
        let well_right = pri_x - gap;
        let label_w = (150.0 * s).round() as i32;
        let well_x = (ix + label_w).min(well_right - (120.0 * s).round() as i32);
        let well_w = (well_right - well_x).max(80);

        self.draw_label(
            ix,
            row_y,
            self.pt.row_h,
            label,
            hint,
            label_w - (6.0 * s).round() as i32,
            self.pt.text_primary,
        );

        // 路径槽：底色柔和、单行省略。
        let well_rc = PhysicalRect::new(well_x, well_y, well_w as u32, well_h as u32);
        self.surface
            .fill_rounded_rect(well_rc, self.pt.ctrl_radius, self.pt.control_bg);
        self.surface
            .stroke_rounded_rect(well_rc, self.pt.ctrl_radius, 1.0, self.pt.control_border);
        let trimmed = value.trim();
        let is_empty = trimmed.is_empty();
        let icon_color = if is_empty {
            self.pt.text_disabled
        } else {
            self.pt.text_hint
        };
        let icon_cx = well_rc.x as f32 + 16.0 * s;
        let icon_cy = well_rc.y as f32 + well_h as f32 * 0.5;
        match kind {
            PathKind::Folder => draw_folder_icon(self.surface, icon_cx, icon_cy, s, icon_color),
            PathKind::File => draw_file_icon(self.surface, icon_cx, icon_cy, s, icon_color),
        }
        let text_x = well_rc.x + (30.0 * s).round() as i32;
        self.texts.push(TextRun {
            x: text_x,
            y: well_rc.y,
            width: (well_rc.right() - text_x - (10.0 * s).round() as i32).max(40),
            height: well_h,
            text: if is_empty {
                placeholder.to_string()
            } else {
                trimmed.to_string()
            },
            style: if is_empty {
                TextStyle::UiCaption
            } else {
                TextStyle::UiRegular
            },
            align: TextAlign::LeftEllipsis,
            color: if is_empty {
                self.pt.text_hint
            } else {
                self.pt.text_muted
            },
        });

        let btn_y = row_y + (self.pt.row_h - btn_sz) / 2;
        self.icon_button(
            PhysicalRect::new(pri_x, btn_y, btn_sz as u32, btn_sz as u32),
            browse.icon,
            browse.id,
            browse.enabled,
        );
        if let Some(sec) = secondary {
            self.icon_button(
                PhysicalRect::new(sec_x, btn_y, btn_sz as u32, btn_sz as u32),
                sec.icon,
                sec.id,
                sec.enabled,
            );
        }

        if divider_below {
            self.draw_row_divider(row_y, self.pt.row_h);
        }
    }

    /// 方形图标按钮（路径行尾部等），禁用时图标变浅且不响应；悬停显示对应提示气泡。
    pub fn icon_button(
        &mut self,
        rect: PhysicalRect,
        icon: PathActionIcon,
        id: ControlId,
        enabled: bool,
    ) {
        // 提示始终说明按钮含义；禁用态已置灰，再重复「不可点击」没有信息量。
        let tip = match icon {
            PathActionIcon::PickFolder => "更改目录",
            PathActionIcon::PickFile => "选择文件",
            PathActionIcon::Reset => "恢复默认",
            PathActionIcon::Clear => "清除",
        };
        let s = self.scale();
        let hovered = enabled && self.hovered == Some(id);
        self.surface.fill_rounded_rect(
            rect,
            7.0 * s,
            if hovered {
                self.pt.hover_bg
            } else {
                self.pt.control_bg
            },
        );
        let border = if enabled {
            self.pt.control_border
        } else {
            self.pt.divider
        };
        self.surface.stroke_rounded_rect(rect, 7.0 * s, 1.0, border);
        let color = if enabled {
            self.pt.text_primary
        } else {
            self.pt.text_disabled
        };
        let cx = rect.x as f32 + rect.width as f32 * 0.5;
        let cy = rect.y as f32 + rect.height as f32 * 0.5;
        match icon {
            PathActionIcon::PickFolder => draw_folder_icon(self.surface, cx, cy, s, color),
            PathActionIcon::PickFile => draw_file_icon(self.surface, cx, cy, s, color),
            PathActionIcon::Reset => draw_reset_icon(self.surface, cx, cy, s, color),
            PathActionIcon::Clear => draw_toolbar_icon_sized(
                self.surface,
                ToolbarAction::Cancel,
                cx,
                cy,
                15.0 * s,
                color,
            ),
        }
        if enabled {
            self.hits.push(HitItem { id, rect });
            self.tips.push(TipItem {
                id,
                anchor: rect,
                text: tip.into(),
            });
        } else {
            // 禁用按钮同样能悬停查看含义（只登记悬浮命中，不登记点击命中）。
            self.disabled_tip(rect, tip);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn input_row(
        &mut self,
        row_y: i32,
        label: &str,
        hint: Option<&'static str>,
        value: &str,
        placeholder: &str,
        masked: bool,
        inp_id: InputId,
        accessory: InputAccessory,
        divider_below: bool,
    ) {
        let s = self.scale();
        let ix = self.inner_x();
        let lbl_w = (150.0 * s).round() as i32;
        let (acc_w, gap) = match accessory {
            InputAccessory::None => (0, 0),
            InputAccessory::EyeToggle { .. } => (self.pt.dropdown_h, (8.0 * s).round() as i32),
        };
        let inp_w = (self.inner_w() - lbl_w - acc_w - gap).max(140);
        self.draw_label(
            ix,
            row_y,
            self.pt.row_h,
            label,
            hint,
            lbl_w - (6.0 * s).round() as i32,
            self.pt.text_primary,
        );
        let inp_rc = PhysicalRect::new(
            ix + lbl_w,
            row_y + (self.pt.row_h - self.pt.dropdown_h) / 2,
            inp_w as u32,
            self.pt.dropdown_h as u32,
        );
        let is_foc = self.focused_input == Some(inp_id);
        let is_hov = self.hovered == Some(ControlId::Input(inp_id));
        let display = if value.is_empty() && !is_foc {
            placeholder.to_string()
        } else if masked && !is_foc && !value.is_empty() {
            "•".repeat(value.chars().count().min(20))
        } else {
            value.to_string()
        };
        draw_modern_input(
            self.surface,
            inp_rc,
            &display,
            is_foc,
            is_hov,
            self.pt,
            self.texts,
        );
        if value.is_empty() && !is_foc {
            if let Some(last) = self.texts.last_mut() {
                last.color = self.pt.text_hint;
            }
        }
        self.hits.push(HitItem {
            id: ControlId::Input(inp_id),
            rect: inp_rc,
        });

        match accessory {
            InputAccessory::None => {}
            InputAccessory::EyeToggle { visible, id } => {
                let erc = PhysicalRect::new(
                    inp_rc.right() + gap,
                    inp_rc.y,
                    acc_w as u32,
                    self.pt.dropdown_h as u32,
                );
                let is_hov = self.hovered == Some(id);
                let bg = if is_hov {
                    self.pt.hover_bg
                } else {
                    self.pt.control_bg
                };
                let border = if is_hov || visible {
                    self.pt.accent
                } else {
                    self.pt.control_border
                };
                self.surface.fill_rounded_rect(erc, self.pt.ctrl_radius, bg);
                self.surface
                    .stroke_rounded_rect(erc, self.pt.ctrl_radius, 1.0, border);
                draw_eye_icon(
                    self.surface,
                    erc.x as f32 + erc.width as f32 * 0.5,
                    erc.y as f32 + erc.height as f32 * 0.5,
                    s,
                    visible,
                    if visible || is_hov {
                        self.pt.accent
                    } else {
                        self.pt.text_primary
                    },
                );
                self.hits.push(HitItem { id, rect: erc });
            }
        }

        if divider_below {
            self.draw_row_divider(row_y, self.pt.row_h);
        }
    }
}

/// 长列表（如 17 项翻译语言）超过该值时下拉改为双列，避免超出设置窗口高度。
const DROPDOWN_TWO_COLUMN_THRESHOLD: usize = 12;

fn dropdown_columns(label_count: usize) -> usize {
    if label_count > DROPDOWN_TWO_COLUMN_THRESHOLD {
        2
    } else {
        1
    }
}

/// 计算下拉浮层位置、列数与行数；纯函数便于测试长列表在窗口内的可达性。
fn dropdown_layout(
    anchor: PhysicalRect,
    label_count: usize,
    scale: f32,
    view_w: i32,
    view_h: i32,
    header_h: i32,
) -> (PhysicalRect, usize, usize) {
    let row_h = (34.0 * scale).round() as i32;
    let pad = (6.0 * scale).round() as i32;
    let gap = (8.0 * scale).round() as i32;
    let cols = dropdown_columns(label_count);
    let rows = label_count.div_ceil(cols);
    let pop_w = (anchor.width as i32 * cols as i32 + gap * (cols as i32 - 1))
        .min((view_w - 16).max(anchor.width as i32));
    let pop_h = pad * 2 + row_h * rows as i32;
    let pop_y = if anchor.bottom() + 4 + pop_h <= view_h - 8 {
        anchor.bottom() + 4
    } else {
        (anchor.y - 4 - pop_h).max(header_h + 4)
    };
    let pop_x = anchor.x.min((view_w - 8 - pop_w).max(8)).max(8);
    (
        PhysicalRect::new(pop_x, pop_y, pop_w as u32, pop_h as u32),
        cols,
        rows,
    )
}

/// 顶层覆盖合成所需快照参数（供 `blit_surface_with_overlay` 回调安全读取）。
pub(super) struct OverlaySnapshot<'a> {
    pub width: i32,
    pub height: i32,
    pub side_w: i32,
    pub header_h: i32,
    pub content_x: i32,
    pub content_w: i32,
    pub scale: f32,
    pub pt: PanelTheme,
    pub tab: SettingsTab,
    pub maximized: bool,
    pub scrollbar_track: Option<PhysicalRect>,
    pub scrollbar_thumb: Option<PhysicalRect>,
    pub dragging_sb: bool,
    pub open_dropdown: Option<(DropdownId, PhysicalRect)>,
    pub hovered: Option<ControlId>,
    pub tips: &'a [TipItem],
    pub config: &'a AppConfig,
}

/// 把说明文字按像素宽度折行（中文按字符、英文按字符近似，足够覆盖说明气泡）。
fn wrap_hint_text(text: &str, max_w: i32, scale: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut line_w = 0.0f32;
    let space_w = measure_text_width(" ", TextStyle::UiRegular, scale);
    for ch in text.chars() {
        let w = if ch == '\n' {
            lines.push(std::mem::take(&mut line));
            line_w = 0.0;
            continue;
        } else if ch.is_ascii_whitespace() {
            space_w
        } else {
            let mut buf = [0u8; 4];
            measure_text_width(ch.encode_utf8(&mut buf), TextStyle::UiRegular, scale)
        };
        if line_w + w > max_w as f32 && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            line_w = 0.0;
            if ch.is_ascii_whitespace() {
                continue;
            }
        }
        line.push(ch);
        line_w += w;
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// 说明气泡几何：锚在问号上方，空间不足时翻到下方，并夹在窗口内。
fn hint_bubble_layout(
    anchor: PhysicalRect,
    lines: &[String],
    scale: f32,
    view_w: i32,
    header_h: i32,
) -> (PhysicalRect, i32) {
    let pad_x = (10.0 * scale).round() as i32;
    let pad_y = (8.0 * scale).round() as i32;
    let line_h = (20.0 * scale).round() as i32;
    let max_text_w = lines
        .iter()
        .map(|l| measure_text_width(l, TextStyle::UiRegular, scale).ceil() as i32)
        .max()
        .unwrap_or(0);
    let w = (max_text_w + pad_x * 2).min((300.0 * scale).round() as i32);
    let h = lines.len() as i32 * line_h + pad_y * 2;
    let gap = (6.0 * scale).round() as i32;
    let x = (anchor.x + anchor.width as i32 / 2 - w / 2).clamp(8, (view_w - 8 - w).max(8));
    let y = if anchor.y - gap - h >= header_h + 4 {
        anchor.y - gap - h
    } else {
        anchor.bottom() + gap
    };
    (PhysicalRect::new(x, y, w as u32, h as u32), line_h)
}

/// 第二阶段顶层合成：顶部栏（页面图标/名称/窗口按钮）、滚动条、下拉菜单与悬浮提示气泡。
pub(super) fn draw_overlay_layer(
    snap: &OverlaySnapshot<'_>,
    overlay_surface: &mut Surface<'_>,
    overlay_texts: &mut Vec<TextRun>,
    overlay_hits: &mut Vec<HitItem>,
) {
    let s = snap.scale;
    let pt = snap.pt;

    // 1. 无边框窗口顶部栏：页面图标 + 名称 + 三个窗口按钮
    overlay_surface.fill_rect(
        snap.side_w + 1,
        0,
        (snap.width - snap.side_w - 1).max(0),
        snap.header_h,
        pt.canvas_bg,
    );
    // 顶部栏底部分隔线常驻：内容是否滚动都保持这条分界，避免滚动时整窗跳动。
    overlay_surface.fill_rect(
        snap.side_w + 1,
        snap.header_h - 1,
        (snap.width - snap.side_w - 1).max(0),
        1,
        pt.divider,
    );

    let btn_w = (46.0 * s).round() as i32;
    let btn_h = (40.0 * s).round() as i32;
    // 三个窗口按钮在 52dp 顶部栏内垂直居中；悬停底色是带页边距的圆角小胶囊，
    // 不再贴满窗口边角（与系统/CC Switch 的标题栏按钮留白一致）。
    let btn_top = ((snap.header_h - btn_h) / 2).max(0);
    let pill_pad_x = (6.0 * s).round() as i32;
    let pill_pad_y = (7.0 * s).round() as i32;
    let buttons = [
        (
            WindowControlIcon::Minimize,
            ControlId::WindowMinimize,
            "最小化",
        ),
        (
            if snap.maximized {
                WindowControlIcon::Restore
            } else {
                WindowControlIcon::Maximize
            },
            ControlId::WindowMaximize,
            if snap.maximized {
                "向下还原"
            } else {
                "最大化"
            },
        ),
        (WindowControlIcon::Close, ControlId::WindowClose, "关闭"),
    ];
    let mut caption_tip: Option<(PhysicalRect, &'static str)> = None;
    for (i, (icon, id, tip)) in buttons.into_iter().enumerate() {
        let rect = PhysicalRect::new(
            snap.width - (buttons.len() - i) as i32 * btn_w,
            btn_top,
            btn_w as u32,
            btn_h as u32,
        );
        let pill = PhysicalRect::new(
            rect.x + pill_pad_x,
            rect.y + pill_pad_y,
            (btn_w - pill_pad_x * 2).max(1) as u32,
            (btn_h - pill_pad_y * 2).max(1) as u32,
        );
        let hovered = snap.hovered == Some(id);
        if hovered {
            let bg = if id == ControlId::WindowClose {
                DANGER_BTN_HOVER
            } else {
                pt.hover_bg
            };
            overlay_surface.fill_rounded_rect(pill, 6.0 * s, bg);
            caption_tip = Some((pill, tip));
        }
        let color = if hovered && id == ControlId::WindowClose {
            WHITE
        } else {
            pt.text_primary
        };
        draw_window_control_icon(
            overlay_surface,
            icon,
            rect.x as f32 + btn_w as f32 * 0.5,
            rect.y as f32 + btn_h as f32 * 0.5,
            s,
            color,
        );
        overlay_hits.push(HitItem { id, rect });
    }

    // 页面图标与标题
    let title_cx = snap.content_x as f32 + 9.0 * s;
    let title_cy = snap.header_h as f32 * 0.5;
    draw_settings_icon(
        overlay_surface,
        snap.tab.icon_kind(),
        title_cx,
        title_cy,
        s,
        pt.text_primary,
    );
    overlay_texts.push(TextRun {
        x: snap.content_x + (22.0 * s).round() as i32,
        y: 0,
        width: (snap.content_w - (160.0 * s).round() as i32).max(120),
        height: snap.header_h,
        text: snap.tab.label().into(),
        style: TextStyle::UiHeader,
        align: TextAlign::Left,
        color: pt.text_primary,
    });

    // 2. 右侧现代滚动条
    if let (Some(track), Some(thumb)) = (snap.scrollbar_track, snap.scrollbar_thumb) {
        let active_sb = snap.dragging_sb
            || matches!(
                snap.hovered,
                Some(ControlId::ScrollbarThumb | ControlId::ScrollbarTrack)
            );
        if active_sb {
            let tr_vis = PhysicalRect::new(thumb.x, track.y, thumb.width, track.height);
            overlay_surface.fill_rounded_rect(
                tr_vis,
                thumb.width as f32 * 0.5,
                if pt.dark {
                    Rgba::new(0x50, 0x50, 0x58, 0x60)
                } else {
                    Rgba::new(0xCB, 0xD5, 0xE1, 0x60)
                },
            );
        }
        let thumb_col = if pt.dark {
            if snap.dragging_sb {
                Rgba::new(0xB8, 0xB8, 0xC2, 0xDC)
            } else if active_sb {
                Rgba::new(0x9E, 0x9E, 0xAA, 0xC8)
            } else {
                Rgba::new(0x76, 0x76, 0x82, 0x92)
            }
        } else if snap.dragging_sb {
            Rgba::new(0x47, 0x55, 0x69, 0xDC)
        } else if active_sb {
            Rgba::new(0x64, 0x74, 0x8B, 0xC8)
        } else {
            Rgba::new(0x94, 0xA3, 0xB8, 0x92)
        };
        overlay_surface.fill_rounded_rect(thumb, thumb.width as f32 * 0.5, thumb_col);
        overlay_hits.push(HitItem {
            id: ControlId::ScrollbarTrack,
            rect: track,
        });
        let hit_thumb = PhysicalRect::new(thumb.x - 4, thumb.y, thumb.width + 8, thumb.height);
        overlay_hits.push(HitItem {
            id: ControlId::ScrollbarThumb,
            rect: hit_thumb,
        });
    }

    // 3. 顶层悬浮下拉选项菜单
    if let Some((dd_id, anchor)) = snap.open_dropdown {
        draw_dropdown_menu(
            snap,
            overlay_surface,
            overlay_texts,
            overlay_hits,
            dd_id,
            anchor,
        );
    }

    // 4. 悬浮提示气泡（问号说明与纯图标按钮共用，始终位于最上层）
    let tip = snap
        .tips
        .iter()
        .find(|t| Some(t.id) == snap.hovered)
        .map(|t| (t.anchor, t.text.clone()))
        .or_else(|| caption_tip.map(|(anchor, text)| (anchor, Cow::Borrowed(text))));
    if let Some((anchor, text)) = tip {
        let max_w = (280.0 * s).round() as i32;
        let lines = wrap_hint_text(text.as_ref(), max_w, s);
        let (bubble, line_h) = hint_bubble_layout(anchor, &lines, s, snap.width, snap.header_h);
        let shadow = if pt.dark {
            Rgba::new(0, 0, 0, 56)
        } else {
            Rgba::new(0x10, 0x18, 0x28, 12)
        };
        // 峰值更淡（浅色约 5% 不透明度）、扩散略大，等效 CC Switch 的 shadow-md 但更轻。
        overlay_surface.draw_blurred_shadow(bubble, 8.0 * s, 9.0 * s, 3.0 * s, shadow);
        overlay_surface.fill_rounded_rect(bubble, 8.0 * s, pt.card_bg);
        overlay_surface.stroke_rounded_rect(bubble, 8.0 * s, 1.0, pt.border);
        let pad_x = (10.0 * s).round() as i32;
        let pad_y = (8.0 * s).round() as i32;
        for (i, line) in lines.iter().enumerate() {
            overlay_texts.push(TextRun {
                x: bubble.x + pad_x,
                y: bubble.y + pad_y + i as i32 * line_h,
                width: (bubble.width as i32 - pad_x * 2).max(20),
                height: line_h,
                text: line.clone(),
                style: TextStyle::UiRegular,
                align: TextAlign::Left,
                color: pt.text_primary,
            });
        }
    }
}

/// 由「键/标签」选项表构造下拉菜单所需的标签列表与当前选中下标。
fn keyed_dropdown_options(
    options: &[(&'static str, &'static str)],
    current: &str,
    fallback_idx: usize,
) -> (Vec<&'static str>, usize) {
    (
        options.iter().map(|(_, label)| *label).collect(),
        options
            .iter()
            .position(|(key, _)| *key == current)
            .unwrap_or(fallback_idx),
    )
}

/// AI 档案下拉的标签列表与当前选中下标：首项为「未保存（当前配置）」，
/// 其后按保存顺序列出已保存档案；激活档案不在列表中时回退首项。
fn ai_profile_dropdown_options(cfg: &AppConfig) -> (Vec<&str>, usize) {
    let mut labels: Vec<&str> = Vec::with_capacity(cfg.ai_profiles.len() + 1);
    labels.push(AI_PROFILE_UNSAVED_LABEL);
    labels.extend(cfg.ai_profiles.iter().map(|p| p.name.as_str()));
    let active = cfg.ai_active_profile.trim();
    let idx = cfg
        .ai_profiles
        .iter()
        .position(|p| p.name == active)
        .map(|i| i + 1)
        .unwrap_or(0);
    (labels, idx)
}

/// AI 厂商预设下拉的标签列表与当前选中下标。
fn ai_provider_dropdown_options(cfg: &AppConfig) -> (Vec<&'static str>, usize) {
    let current = cfg.normalized_ai_provider();
    (
        AiProviderPreset::ALL.iter().map(|p| p.label).collect(),
        AiProviderPreset::ALL
            .iter()
            .position(|p| p.id == current)
            .unwrap_or(0),
    )
}

fn draw_dropdown_menu(
    snap: &OverlaySnapshot<'_>,
    overlay_surface: &mut Surface<'_>,
    overlay_texts: &mut Vec<TextRun>,
    overlay_hits: &mut Vec<HitItem>,
    dd_id: DropdownId,
    anchor: PhysicalRect,
) {
    let s = snap.scale;
    let pt = snap.pt;
    let cfg = snap.config;
    let (labels, selected_idx): (Vec<&str>, usize) = match dd_id {
        DropdownId::HistoryLimit => (
            HISTORY_LIMIT_OPTIONS.iter().map(|(_, l)| *l).collect(),
            HISTORY_LIMIT_OPTIONS
                .iter()
                .position(|(v, _)| *v == cfg.history_limit)
                .unwrap_or(1),
        ),
        DropdownId::SnapMode => (
            SNAP_MODE_OPTIONS.iter().map(|(_, l)| *l).collect(),
            usize::from(cfg.default_window_snap),
        ),
        DropdownId::PinCardStyle => (
            PIN_CARD_STYLE_OPTIONS.iter().map(|(_, l)| *l).collect(),
            PIN_CARD_STYLE_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.pin_card_style)
                .unwrap_or(0),
        ),
        DropdownId::PinDoubleClick => (
            PIN_DBLCLK_OPTIONS.iter().map(|(_, l)| *l).collect(),
            PIN_DBLCLK_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.pin_double_click)
                .unwrap_or(0),
        ),
        DropdownId::SelectionAspect => (
            AspectRatio::ALL.iter().map(|r| r.label()).collect(),
            AspectRatio::ALL
                .iter()
                .position(|r| r.key() == cfg.selection_aspect)
                .unwrap_or(0),
        ),
        DropdownId::HistoryMode => (
            HISTORY_MODE_OPTIONS.iter().map(|(_, l)| *l).collect(),
            HISTORY_MODE_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.history_mode)
                .unwrap_or(0),
        ),
        DropdownId::OcrAfterAction => (
            OCR_AFTER_ACTION_OPTIONS.iter().map(|(_, l)| *l).collect(),
            OCR_AFTER_ACTION_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.ocr_after_action)
                .unwrap_or(0),
        ),
        DropdownId::AnnoThickness => (
            ANNO_THICKNESS_OPTIONS.iter().map(|(_, l)| *l).collect(),
            ANNO_THICKNESS_OPTIONS
                .iter()
                .position(|(v, _)| *v == cfg.annotation.thickness)
                .unwrap_or(2),
        ),
        DropdownId::AnnoTextSize => (
            ANNO_TEXT_SIZE_OPTIONS.iter().map(|(_, l)| *l).collect(),
            ANNO_TEXT_SIZE_OPTIONS
                .iter()
                .position(|(v, _)| *v == cfg.annotation.text_size)
                .unwrap_or(1),
        ),
        DropdownId::AnnoCornerRadius => (
            ANNO_CORNER_RADIUS_OPTIONS.iter().map(|(_, l)| *l).collect(),
            ANNO_CORNER_RADIUS_OPTIONS
                .iter()
                .position(|(v, _)| *v == cfg.annotation.shape_corner_radius)
                .unwrap_or(0),
        ),
        DropdownId::WatermarkAngle => (
            WATERMARK_ANGLE_OPTIONS.iter().map(|(_, l)| *l).collect(),
            WATERMARK_ANGLE_OPTIONS
                .iter()
                .position(|(v, _)| *v == cfg.annotation.watermark_angle)
                .unwrap_or(0),
        ),
        DropdownId::WatermarkOpacity => (
            WATERMARK_OPACITY_OPTIONS.iter().map(|(_, l)| *l).collect(),
            WATERMARK_OPACITY_OPTIONS
                .iter()
                .position(|(v, _)| *v == cfg.annotation.watermark_opacity)
                .unwrap_or(1),
        ),
        DropdownId::OcrEngine => (
            OCR_OPTIONS.iter().map(|(_, l)| *l).collect(),
            OCR_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.ocr_engine)
                .unwrap_or(0),
        ),
        DropdownId::AiProviderPreset => ai_provider_dropdown_options(cfg),
        DropdownId::AiProfile => ai_profile_dropdown_options(cfg),
        DropdownId::AiProtocol => (
            AI_PROTOCOL_OPTIONS.iter().map(|(_, l)| *l).collect(),
            AI_PROTOCOL_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.ai_ocr_protocol)
                .unwrap_or(0),
        ),
        DropdownId::UpdateInterval => (
            UPDATE_INTERVAL_OPTIONS
                .iter()
                .map(|(_, label)| *label)
                .collect(),
            UPDATE_INTERVAL_OPTIONS
                .iter()
                .position(|(key, _)| *key == cfg.update_check_interval)
                .unwrap_or(0),
        ),
        DropdownId::TranslateEngine => (
            TRANSLATE_ENGINE_OPTIONS.iter().map(|(_, l)| *l).collect(),
            TRANSLATE_ENGINE_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.translate_engine)
                .unwrap_or(0),
        ),
        DropdownId::TranslateProtocol => (
            AI_PROTOCOL_OPTIONS.iter().map(|(_, l)| *l).collect(),
            AI_PROTOCOL_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.translate_protocol)
                .unwrap_or(0),
        ),
        DropdownId::TranslateLang => (
            TRANSLATE_LANG_OPTIONS.iter().map(|(_, l)| *l).collect(),
            TRANSLATE_LANG_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.translate_target_lang)
                .unwrap_or(0),
        ),
        DropdownId::TranslateFreePriority => (
            TRANSLATE_FREE_PRIORITY_OPTIONS
                .iter()
                .map(|(_, l)| *l)
                .collect(),
            TRANSLATE_FREE_PRIORITY_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.translate_free_priority)
                .unwrap_or(0),
        ),
        DropdownId::SelectionStyle => {
            keyed_dropdown_options(&SELECTION_STYLE_OPTIONS, &cfg.selection_style, 0)
        }
        DropdownId::DelayCaptureSeconds => {
            let labels: Vec<&str> = DELAY_CAPTURE_OPTIONS.iter().map(|(_, l)| *l).collect();
            let idx = DELAY_CAPTURE_OPTIONS
                .iter()
                .position(|(v, _)| *v == cfg.delay_capture_seconds)
                .unwrap_or(1);
            (labels, idx)
        }
        DropdownId::SilentAction => {
            keyed_dropdown_options(&SILENT_ACTION_OPTIONS, &cfg.silent_execution_action, 0)
        }
        DropdownId::SilentPostAction => {
            keyed_dropdown_options(&SILENT_POST_ACTION_OPTIONS, &cfg.silent_post_action, 0)
        }
        DropdownId::PinMiddleClick => {
            keyed_dropdown_options(&PIN_MIDDLE_CLICK_OPTIONS, &cfg.pin_middle_click_action, 0)
        }
        DropdownId::CaptureDoubleClick => keyed_dropdown_options(
            &CAPTURE_DOUBLE_CLICK_OPTIONS,
            &cfg.capture_double_click_action,
            0,
        ),
        DropdownId::CaptureMiddleClick => keyed_dropdown_options(
            &CAPTURE_MIDDLE_CLICK_OPTIONS,
            &cfg.capture_middle_click_action,
            0,
        ),
        DropdownId::SaveImageFormat => {
            keyed_dropdown_options(&SAVE_IMAGE_FORMAT_OPTIONS, &cfg.save_image_format, 0)
        }
        DropdownId::PngCompression => {
            keyed_dropdown_options(&PNG_COMPRESSION_OPTIONS, &cfg.png_compression, 1)
        }
        DropdownId::OcrFormatting => {
            keyed_dropdown_options(&OCR_FORMATTING_OPTIONS, &cfg.ocr_formatting, 0)
        }
        DropdownId::OcrPunctuation => {
            keyed_dropdown_options(&OCR_PUNCTUATION_OPTIONS, &cfg.ocr_punctuation, 0)
        }
    };

    let pad = (6.0 * s).round() as i32;
    let row_h = (34.0 * s).round() as i32;
    let gap = (8.0 * s).round() as i32;
    let (pop_rect, cols, rows) = dropdown_layout(
        anchor,
        labels.len(),
        s,
        snap.width,
        snap.height,
        snap.header_h,
    );
    let shadow = if pt.dark {
        Rgba::new(0, 0, 0, 64)
    } else {
        Rgba::new(0x10, 0x18, 0x28, 14)
    };
    overlay_surface.draw_blurred_shadow(pop_rect, 8.0 * s, 9.0 * s, 3.0 * s, shadow);
    overlay_surface.fill_rounded_rect(pop_rect, 8.0 * s, pt.card_bg);
    overlay_surface.stroke_rounded_rect(pop_rect, 8.0 * s, 1.0, pt.border);

    let inner_w = pop_rect.width as i32 - pad * 2;
    let col_w = ((inner_w - gap * (cols as i32 - 1)) / cols as i32).max(20);
    for (i, label) in labels.iter().enumerate() {
        let col = (i / rows) as i32;
        let row = (i % rows) as i32;
        let opt_rect = PhysicalRect::new(
            pop_rect.x + pad + col * (col_w + gap),
            pop_rect.y + pad + row * row_h,
            col_w as u32,
            row_h as u32,
        );
        let id = ControlId::DropdownOption(dd_id, i);
        let is_sel = i == selected_idx;
        let is_hov = snap.hovered == Some(id);
        if is_sel {
            overlay_surface.fill_rounded_rect(opt_rect, 6.0 * s, pt.accent);
        } else if is_hov {
            overlay_surface.fill_rounded_rect(opt_rect, 6.0 * s, pt.hover_bg);
        }
        overlay_texts.push(TextRun {
            x: opt_rect.x + (10.0 * s).round() as i32,
            y: opt_rect.y,
            width: (opt_rect.width as i32 - (20.0 * s).round() as i32).max(20),
            height: row_h,
            text: (*label).into(),
            style: if is_sel {
                TextStyle::UiBodySemibold
            } else {
                TextStyle::UiBody
            },
            align: TextAlign::LeftEllipsis,
            color: if is_sel { WHITE } else { pt.text_primary },
        });
        overlay_hits.push(HitItem { id, rect: opt_rect });
    }
}

/// 在圆角小色块底部绘制轻量棋盘格（用于展示半透明自定义色板颜色）。
pub(super) fn draw_mini_checkerboard(surface: &mut Surface<'_>, rect: PhysicalRect, scale: f32) {
    let cell = (4.0 * scale).round().max(3.0) as i32;
    let dark = Rgba::new(0xD4, 0xD8, 0xE2, 0xFF);
    let mut y = rect.y;
    let mut row = 0;
    while y < rect.bottom() {
        let ch = (rect.bottom() - y).min(cell);
        let mut x = rect.x;
        let mut col = 0;
        while x < rect.right() {
            let cw = (rect.right() - x).min(cell);
            let c = if (row + col) % 2 == 0 { WHITE } else { dark };
            surface.fill_rect(x, y, cw, ch, c);
            x += cell;
            col += 1;
        }
        y += cell;
        row += 1;
    }
}

#[cfg(test)]
mod tests {
    use pureshot_core::PhysicalPoint;

    use super::super::hit::hit_control;
    use super::*;

    fn overlaps(a: PhysicalRect, b: PhysicalRect) -> bool {
        a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
    }

    #[test]
    fn seventeen_language_options_use_two_columns_inside_default_window() {
        // 设置窗口默认客户区 900×650，顶部栏 44；下拉锚点在页面中部。
        let anchor = PhysicalRect::new(300, 500, 180, 30);
        let (pop, cols, rows) = dropdown_layout(anchor, 17, 1.0, 900, 650, 44);
        assert_eq!(cols, 2);
        assert_eq!(rows, 9);
        assert_eq!(pop.height, 6 * 2 + 9 * 34);
        assert!(pop.y >= 44 + 4);
        assert!(pop.bottom() <= 650 - 8);
        assert!(pop.x >= 8);
        assert!(pop.right() <= 900 - 8);
    }

    #[test]
    fn dropdown_near_bottom_is_clamped_without_clipping_last_options() {
        let anchor = PhysicalRect::new(300, 300, 180, 30);
        let (pop, cols, rows) = dropdown_layout(anchor, 17, 1.0, 900, 650, 44);
        assert_eq!(cols, 2);
        assert_eq!(rows, 9);
        assert_eq!(pop.y, 44 + 4);
        assert!(pop.bottom() <= 650 - 8);
    }

    #[test]
    fn keyed_dropdown_options_resolve_labels_and_selected_index() {
        let (labels, idx) = keyed_dropdown_options(&PNG_COMPRESSION_OPTIONS, "balanced", 1);
        assert_eq!(labels, vec!["快速", "标准", "高压缩"]);
        assert_eq!(idx, 1);
        // 未知配置值回退到默认项（PNG 压缩默认 balanced，下标 1）。
        let (_, idx) = keyed_dropdown_options(&PNG_COMPRESSION_OPTIONS, "ultra", 1);
        assert_eq!(idx, 1);
        let (labels, idx) = keyed_dropdown_options(&SAVE_IMAGE_FORMAT_OPTIONS, "jpeg", 0);
        assert_eq!(labels, vec!["PNG", "JPEG", "BMP"]);
        assert_eq!(idx, 1);
    }

    #[test]
    fn ai_dropdown_options_reflect_profiles_and_presets() {
        let cfg = AppConfig::default();
        let (labels, idx) = ai_profile_dropdown_options(&cfg);
        assert_eq!(labels, vec![AI_PROFILE_UNSAVED_LABEL]);
        assert_eq!(idx, 0);
        let (labels, idx) = ai_provider_dropdown_options(&cfg);
        assert_eq!(labels.len(), AiProviderPreset::ALL.len());
        assert_eq!(labels[0], "自定义（手动填写）");
        assert_eq!(idx, 0);

        let mut cfg = AppConfig {
            ai_ocr_provider: "qwen".into(),
            ai_ocr_model: "qwen-vl-max".into(),
            ..AppConfig::default()
        };
        cfg.save_ai_profile("Q1").unwrap();
        cfg.ai_ocr_provider = "glm".into();
        cfg.ai_ocr_model = "glm-4v-flash".into();
        cfg.save_ai_profile("G1").unwrap();

        let (labels, idx) = ai_profile_dropdown_options(&cfg);
        assert_eq!(labels, vec![AI_PROFILE_UNSAVED_LABEL, "Q1", "G1"]);
        assert_eq!(idx, 2);
        let (labels, idx) = ai_provider_dropdown_options(&cfg);
        assert_eq!(labels[idx], "智谱 GLM");

        // 解除激活后档案下拉回到「未保存」；未知厂商回退自定义。
        cfg.clear_active_ai_profile();
        let (_, idx) = ai_profile_dropdown_options(&cfg);
        assert_eq!(idx, 0);
        cfg.ai_ocr_provider = "bogus".into();
        let (_, idx) = ai_provider_dropdown_options(&cfg);
        assert_eq!(idx, 0);
    }

    #[test]
    fn short_dropdown_keeps_single_column() {
        let anchor = PhysicalRect::new(300, 300, 180, 30);
        let (pop, cols, rows) = dropdown_layout(anchor, 12, 1.0, 900, 650, 44);
        assert_eq!(cols, 1);
        assert_eq!(rows, 12);
        assert_eq!(pop.width, 180);
        assert!(pop.bottom() <= 650 - 8);
    }

    #[test]
    fn two_column_option_rects_stay_inside_popover_and_do_not_overlap() {
        let anchor = PhysicalRect::new(180, 420, 180, 30);
        let (pop, cols, rows) = dropdown_layout(anchor, 17, 1.0, 900, 650, 44);
        let pad = 6;
        let gap = 8;
        let inner_w = pop.width as i32 - pad * 2;
        let col_w = ((inner_w - gap * (cols as i32 - 1)) / cols as i32).max(20);
        let mut rects = Vec::new();
        for i in 0..17usize {
            let col = (i / rows) as i32;
            let row = (i % rows) as i32;
            let rect = PhysicalRect::new(
                pop.x + pad + col * (col_w + gap),
                pop.y + pad + row * 34,
                col_w as u32,
                34,
            );
            assert!(rect.x >= pop.x && rect.right() <= pop.right());
            assert!(rect.y >= pop.y && rect.bottom() <= pop.bottom());
            for other in &rects {
                assert!(!overlaps(rect, *other));
            }
            rects.push(rect);
        }
        assert_eq!(rects.len(), 17);
    }

    #[test]
    fn hint_bubble_flips_below_when_there_is_no_room_above() {
        let anchor = PhysicalRect::new(300, 50, 16, 16);
        let lines = vec!["说明".to_string(), "第二行".to_string()];
        let (bubble, line_h) = hint_bubble_layout(anchor, &lines, 1.0, 900, 44);
        assert_eq!(line_h, 20);
        assert!(bubble.y >= anchor.bottom(), "应翻到问号下方");
        assert!(bubble.x >= 8 && bubble.right() <= 900 - 8);
        assert_eq!(bubble.height, 2 * 20 + 16);
    }

    #[test]
    fn hint_bubble_stays_above_when_it_fits_and_centers_on_anchor() {
        let anchor = PhysicalRect::new(450, 400, 16, 16);
        let lines = vec!["说明文字".to_string()];
        let (bubble, _) = hint_bubble_layout(anchor, &lines, 1.0, 900, 44);
        assert!(bubble.bottom() <= anchor.y);
        let anchor_cx = anchor.x + anchor.width as i32 / 2;
        let bubble_cx = bubble.x + bubble.width as i32 / 2;
        assert!((anchor_cx - bubble_cx).abs() <= 2);
    }

    #[test]
    fn wrapped_hint_text_never_exceeds_max_width() {
        let text =
            "这是一个较长的配置项说明，用来验证按像素宽度自动折行后每行都不会超出气泡可用宽度。";
        let lines = wrap_hint_text(text, 200, 1.0);
        assert!(lines.len() >= 2);
        for line in &lines {
            assert!(
                measure_text_width(line, TextStyle::UiRegular, 1.0) <= 200.5,
                "行宽超出: {line}"
            );
        }
        assert_eq!(lines.concat(), text);
    }

    /// 气泡阴影必须很淡：气泡边缘外的投影通道值不超过 12/255（约 5% 不透明度），
    /// 且确实存在（> 0），防止后续调参又变成一圈明显的灰晕。
    #[test]
    fn hint_bubble_shadow_stays_subtle() {
        let (w, h) = (400usize, 300usize);
        let mut bgra = vec![0u8; w * h * 4];
        let pt = PanelTheme::for_scale(1.0);
        // 气泡画在锚点上方，这里把锚点放低，确保气泡下方仍有采样空间。
        let tips = [TipItem {
            id: ControlId::Hint(0),
            anchor: PhysicalRect::new(180, 200, 16, 16),
            text: "说明文字".into(),
        }];
        let config = AppConfig::default();
        let snap = OverlaySnapshot {
            width: w as i32,
            height: h as i32,
            side_w: 60,
            header_h: 44,
            content_x: 70,
            content_w: 300,
            scale: 1.0,
            pt,
            tab: SettingsTab::System,
            maximized: false,
            scrollbar_track: None,
            scrollbar_thumb: None,
            dragging_sb: false,
            open_dropdown: None,
            hovered: Some(ControlId::Hint(0)),
            tips: &tips,
            config: &config,
        };
        let mut surface = Surface::new(w, h, &mut bgra);
        let mut texts = Vec::new();
        let mut hits = Vec::new();
        draw_overlay_layer(&snap, &mut surface, &mut texts, &mut hits);

        // 气泡几何：单行 36dp 高，锚点上方留 6dp。
        let bubble_bottom = 200 - 6;
        let probe_row = (bubble_bottom + 3) as usize;
        let mut peak = 0u8;
        for px in 150..250usize {
            let idx = (probe_row * w + px) * 4;
            peak = peak.max(bgra[idx + 2]).max(bgra[idx + 1]).max(bgra[idx]);
        }
        assert!(peak > 0, "气泡下方应仍有一层极淡的投影");
        assert!(peak <= 12, "气泡投影过重：峰值 {peak} > 12");
    }

    /// 顶部栏窗口按钮悬停时，胶囊底色必须与窗口边缘留出页边距，而不是贴满窗口边角。
    #[test]
    fn caption_button_hover_pill_keeps_page_margins() {
        let (w, h) = (900usize, 300usize);
        let mut bgra = vec![0u8; w * h * 4];
        let pt = PanelTheme::for_scale(1.0);
        let tips: [TipItem; 0] = [];
        let config = AppConfig::default();
        let snap = OverlaySnapshot {
            width: w as i32,
            height: h as i32,
            side_w: 60,
            header_h: 52,
            content_x: 70,
            content_w: 300,
            scale: 1.0,
            pt,
            tab: SettingsTab::System,
            maximized: false,
            scrollbar_track: None,
            scrollbar_thumb: None,
            dragging_sb: false,
            open_dropdown: None,
            hovered: Some(ControlId::WindowMaximize),
            tips: &tips,
            config: &config,
        };
        let mut surface = Surface::new(w, h, &mut bgra);
        let mut texts = Vec::new();
        let mut hits = Vec::new();
        draw_overlay_layer(&snap, &mut surface, &mut texts, &mut hits);

        let sample = |x: usize, y: usize| {
            let idx = (y * w + x) * 4;
            Rgba::new(bgra[idx + 2], bgra[idx + 1], bgra[idx], bgra[idx + 3])
        };
        // 三个按钮各 46dp，中间那个是最大化；其按钮矩形左边界为 width - 2*46。
        let btn_left = w as i32 - 2 * 46;
        let pill_top = (52 - 40) / 2 + 7;
        // 按钮矩形内、胶囊外的左上角区域应保持顶部栏底色。
        assert_eq!(
            sample((btn_left + 2) as usize, (pill_top - 2) as usize),
            pt.canvas_bg,
            "胶囊上方应保留页边距"
        );
        assert_eq!(
            sample((btn_left + 2) as usize, (pill_top + 10) as usize),
            pt.canvas_bg,
            "胶囊左侧应保留页边距"
        );
        // 胶囊内部（按钮中心）应为悬停底色。
        assert_eq!(
            sample((btn_left + 23) as usize, (pill_top + 13) as usize),
            pt.hover_bg,
            "胶囊内部应为悬停底色"
        );
    }

    /// 开关行的整行命中不能覆盖问号命中，否则点击问号会切换开关并触发自动保存。
    #[test]
    fn switch_row_hint_hit_takes_priority_over_the_row_hit() {
        let (w, h) = (400usize, 300usize);
        let mut bgra = vec![0u8; w * h * 4];
        let mut surface = Surface::new(w, h, &mut bgra);
        let mut texts = Vec::new();
        let mut hits = Vec::new();
        let mut tips = Vec::new();
        let mut ctx = PageCtx {
            surface: &mut surface,
            texts: &mut texts,
            hits: &mut hits,
            tips: &mut tips,
            pt: PanelTheme::for_scale(1.0),
            content_x: 0,
            content_w: 400,
            hovered: None,
            open_dropdown: None,
            focused_input: None,
        };
        ctx.switch_row(
            10,
            "测试项",
            Some("测试说明"),
            false,
            ControlId::CheckAutoStart,
            false,
        );

        let hint_idx = hits
            .iter()
            .rposition(|h| matches!(h.id, ControlId::Hint(_)))
            .expect("问号命中");
        let row_idx = hits
            .iter()
            .rposition(|h| h.id == ControlId::CheckAutoStart)
            .expect("整行命中");
        assert!(hint_idx > row_idx, "问号命中必须比整行命中更晚入栈");

        let rect = hits[hint_idx].rect;
        let point = PhysicalPoint::new(rect.x + 2, rect.y + 2);
        assert!(
            matches!(hit_control(&hits, point), Some(ControlId::Hint(_))),
            "点击问号必须命中问号而不是整行"
        );
    }

    /// 禁用图标按钮仍要登记悬浮说明，但不能登记可点击的动作命中。
    #[test]
    fn disabled_icon_button_registers_tip_without_action_hit() {
        let (w, h) = (400usize, 300usize);
        let mut bgra = vec![0u8; w * h * 4];
        let mut surface = Surface::new(w, h, &mut bgra);
        let mut texts = Vec::new();
        let mut hits = Vec::new();
        let mut tips = Vec::new();
        let mut ctx = PageCtx {
            surface: &mut surface,
            texts: &mut texts,
            hits: &mut hits,
            tips: &mut tips,
            pt: PanelTheme::for_scale(1.0),
            content_x: 0,
            content_w: 400,
            hovered: None,
            open_dropdown: None,
            focused_input: None,
        };
        let rect = PhysicalRect::new(20, 20, 30, 30);
        ctx.icon_button(rect, PathActionIcon::Reset, ControlId::ResetDataDir, false);

        assert!(
            !hits.iter().any(|h| h.id == ControlId::ResetDataDir),
            "禁用按钮不应产生可点击命中"
        );
        assert!(
            hits.iter().any(|h| matches!(h.id, ControlId::Tip(_))),
            "禁用按钮应产生悬浮命中"
        );
        assert!(
            tips.iter().any(|t| t.text == "恢复默认"),
            "禁用按钮的悬浮说明应说明按钮含义"
        );
    }

    /// 悬停问号时 overlay 必须在锚点上方画出一块卡片色气泡（不依赖真实窗口与鼠标）。
    #[test]
    fn hovered_hint_draws_bubble_above_the_question_mark() {
        let (w, h) = (400usize, 300usize);
        let mut bgra = vec![0u8; w * h * 4];
        let pt = PanelTheme::for_scale(1.0);
        let tips = [TipItem {
            id: ControlId::Hint(0),
            anchor: PhysicalRect::new(180, 150, 16, 16),
            text: "说明文字".into(),
        }];
        let config = AppConfig::default();
        let snap = OverlaySnapshot {
            width: w as i32,
            height: h as i32,
            side_w: 60,
            header_h: 44,
            content_x: 70,
            content_w: 300,
            scale: 1.0,
            pt,
            tab: SettingsTab::System,
            maximized: false,
            scrollbar_track: None,
            scrollbar_thumb: None,
            dragging_sb: false,
            open_dropdown: None,
            hovered: Some(ControlId::Hint(0)),
            tips: &tips,
            config: &config,
        };
        let mut surface = Surface::new(w, h, &mut bgra);
        let mut texts = Vec::new();
        let mut hits = Vec::new();
        draw_overlay_layer(&snap, &mut surface, &mut texts, &mut hits);

        // 单行说明的气泡高度 = 20 + 8*2 = 36，锚点上方留 6px 间距。
        let bubble_y = 150 - 6 - 36;
        let px = 188usize;
        let py = (bubble_y + 18) as usize;
        let idx = (py * w + px) * 4;
        let got = Rgba::new(bgra[idx + 2], bgra[idx + 1], bgra[idx], bgra[idx + 3]);
        assert_eq!(got, pt.card_bg, "气泡内部应为卡片底色");
        assert!(
            texts.iter().any(|t| t.text == "说明文字"),
            "说明文字应进入文本队列"
        );

        // 未悬停时不绘制气泡，锚点上方保持初始背景。
        let mut bgra2 = vec![0u8; w * h * 4];
        let snap2 = OverlaySnapshot {
            hovered: None,
            ..snap
        };
        let mut surface2 = Surface::new(w, h, &mut bgra2);
        let mut texts2 = Vec::new();
        draw_overlay_layer(&snap2, &mut surface2, &mut texts2, &mut hits);
        let idx2 = (py * w + px) * 4;
        assert_eq!(bgra2[idx2..idx2 + 4], [0, 0, 0, 0]);
    }
}
