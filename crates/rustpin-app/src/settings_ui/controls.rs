//! 设置中心通用表单控件与顶层浮层绘制模块。
//!
//! 职责划分：
//! - [`PageCtx`]：封装当前页渲染上下文（像素画布、文本队列、命中列表、面板主题与交互状态），
//!   提供高复用的复选框行、下拉选择行、只读路径预览行、右侧操作按钮行、带小眼睛扩展的输入框行以及分组标题；
//! - [`draw_overlay_layer`]：在第二阶段覆盖绘制吸顶标题栏、分色自动淡出提示胶囊、
//!   现代半透明滚动条及全部下拉浮层菜单，彻底杜绝滚动文字穿透。

use rustpin_core::{PhysicalRect, Rgba};

use crate::config::AppConfig;
use crate::floating_ui::{
    draw_modern_button, draw_modern_checkbox, draw_modern_dropdown, draw_modern_input, ButtonStyle,
    ButtonVariant,
};
use crate::icons::{draw_eye_icon, draw_file_icon, draw_folder_icon};
use crate::render::Surface;
use crate::text::{TextAlign, TextRun, TextStyle};
use crate::theme::{
    PanelTheme, DANGER, DANGER_SOFT, PANEL_CANVAS_BG, PANEL_DIVIDER, SUCCESS_SOFT, SUCCESS_TEXT,
    TEXT_HINT, TEXT_MUTED, TOOLBAR_HOVER, TOOLBAR_ICON, TOOLBAR_ICON_DISABLED, WHITE,
};

use super::{
    ControlId, DropdownId, HitItem, InputId, NoticeKind, AI_PROTOCOL_OPTIONS,
    ANNO_CORNER_RADIUS_OPTIONS, ANNO_TEXT_SIZE_OPTIONS, ANNO_THICKNESS_OPTIONS,
    HISTORY_LIMIT_OPTIONS, OCR_OPTIONS, PIN_CARD_STYLE_OPTIONS, PIN_DBLCLK_OPTIONS,
    SAVE_NAME_FORMAT_OPTIONS, SNAP_MODE_OPTIONS, TRANSLATE_ENGINE_OPTIONS,
    TRANSLATE_FREE_PRIORITY_OPTIONS, TRANSLATE_LANG_OPTIONS, UPDATE_INTERVAL_OPTIONS,
    UPDATE_SOURCE_OPTIONS, WATERMARK_ANGLE_OPTIONS, WATERMARK_OPACITY_OPTIONS,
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

/// 路径预览行右上角操作按钮描述。
#[derive(Debug, Clone, Copy)]
pub(super) struct PathAction {
    pub label: &'static str,
    pub id: ControlId,
    pub variant: ButtonVariant,
    pub disabled: bool,
    pub width_dp: f32,
}

/// 表单行共享上下文，消除各分页重复传递 10+ 绘图参数的样板代码。
pub(super) struct PageCtx<'a, 'b> {
    pub surface: &'a mut Surface<'b>,
    pub texts: &'a mut Vec<TextRun>,
    pub hits: &'a mut Vec<HitItem>,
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

    /// 两行式只读路径预览控件的总行高（顶部标题+按钮，底部全宽柔和预览槽）。
    pub fn path_row_height(&self) -> i32 {
        let s = self.scale();
        (8.0 * s).round() as i32
            + (32.0 * s).round() as i32
            + (8.0 * s).round() as i32
            + (34.0 * s).round() as i32
            + (12.0 * s).round() as i32
    }

    pub fn draw_row_divider(&mut self, row_y: i32, row_h: i32) {
        self.surface.fill_rect(
            self.inner_x(),
            row_y + row_h - 1,
            self.inner_w(),
            1,
            PANEL_DIVIDER,
        );
    }

    pub fn draw_section_title(&mut self, y: i32, title: &str) {
        let s = self.scale();
        self.texts.push(TextRun {
            x: self.content_x,
            y,
            width: self.content_w,
            height: (30.0 * s).round() as i32,
            text: title.into(),
            style: TextStyle::UiTitle,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
    }

    pub fn checkbox_row(
        &mut self,
        row_y: i32,
        label: &str,
        bold: bool,
        checked: bool,
        id: ControlId,
        divider_below: bool,
    ) {
        let s = self.scale();
        let ix = self.inner_x();
        let iw = self.inner_w();
        let row_rect = PhysicalRect::new(ix, row_y, iw as u32, self.pt.row_h as u32);
        let is_hov = self.hovered == Some(id);
        draw_modern_checkbox(
            self.surface,
            ix,
            row_y + self.pt.row_h / 2,
            checked,
            is_hov,
            self.pt,
        );
        self.texts.push(TextRun {
            x: ix + self.pt.checkbox_sz + (12.0 * s).round() as i32,
            y: row_y,
            width: (iw - self.pt.checkbox_sz - (16.0 * s).round() as i32).max(100),
            height: self.pt.row_h,
            text: label.into(),
            style: if bold {
                TextStyle::UiBodySemibold
            } else {
                TextStyle::UiBody
            },
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
        self.hits.push(HitItem { id, rect: row_rect });
        if divider_below {
            self.draw_row_divider(row_y, self.pt.row_h);
        }
    }

    pub fn dropdown_row(
        &mut self,
        row_y: i32,
        label: &str,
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
        self.texts.push(TextRun {
            x: ix,
            y: row_y,
            width: (dd_x - ix - (12.0 * s).round() as i32).max(80),
            height: self.pt.row_h,
            text: label.into(),
            style: TextStyle::UiBody,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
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

    /// 左侧标签 + 右侧单个操作按钮的标准行。
    #[allow(clippy::too_many_arguments)]
    pub fn action_row(
        &mut self,
        row_y: i32,
        label: &str,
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
        self.texts.push(TextRun {
            x: ix,
            y: row_y,
            width: (btn_x - ix - (12.0 * s).round() as i32).max(80),
            height: self.pt.row_h,
            text: label.into(),
            style: TextStyle::UiBody,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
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
        if !disabled {
            self.hits.push(HitItem { id, rect: btn_rc });
        }
        if divider_below {
            self.draw_row_divider(row_y, self.pt.row_h);
        }
    }

    /// 两行式只读路径预览控件：上排为标签与右侧操作按钮，下排为全宽灰底带图标的只读路径预览槽。
    #[allow(clippy::too_many_arguments)]
    pub fn path_preview_row(
        &mut self,
        row_y: i32,
        label: &str,
        kind: PathKind,
        value: &str,
        placeholder: &str,
        actions: &[PathAction],
        divider_below: bool,
    ) -> i32 {
        let s = self.scale();
        let ix = self.inner_x();
        let iw = self.inner_w();
        let top_pad = (8.0 * s).round() as i32;
        let header_h = (32.0 * s).round() as i32;
        let mid_gap = (8.0 * s).round() as i32;
        let well_h = (34.0 * s).round() as i32;
        let total_h = self.path_row_height();

        let btn_gap = (8.0 * s).round() as i32;
        let mut total_btns_w = 0i32;
        for (i, act) in actions.iter().enumerate() {
            if i > 0 {
                total_btns_w += btn_gap;
            }
            total_btns_w += (act.width_dp * s).round() as i32;
        }
        let header_y = row_y + top_pad;
        let btns_start_x = ix + iw - total_btns_w;

        self.texts.push(TextRun {
            x: ix,
            y: header_y,
            width: (btns_start_x - ix - (12.0 * s).round() as i32).max(80),
            height: header_h,
            text: label.into(),
            style: TextStyle::UiBody,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });

        let mut bx = btns_start_x;
        for act in actions {
            let bw = (act.width_dp * s).round() as i32;
            let brc = PhysicalRect::new(bx, header_y, bw as u32, header_h as u32);
            draw_modern_button(
                self.surface,
                brc,
                act.label,
                ButtonStyle {
                    variant: act.variant,
                    hovered: self.hovered == Some(act.id),
                    disabled: act.disabled,
                },
                self.pt,
                self.texts,
            );
            if !act.disabled {
                self.hits.push(HitItem {
                    id: act.id,
                    rect: brc,
                });
            }
            bx += bw + btn_gap;
        }

        // 下排：不可编辑的柔和浅灰底路径预览槽 + 左侧文件夹/文档图标
        let well_y = header_y + header_h + mid_gap;
        let well_rc = PhysicalRect::new(ix, well_y, iw as u32, well_h as u32);
        self.surface
            .fill_rounded_rect(well_rc, self.pt.ctrl_radius, PANEL_CANVAS_BG);
        self.surface
            .stroke_rounded_rect(well_rc, self.pt.ctrl_radius, 1.0, self.pt.border);

        let trimmed = value.trim();
        let is_empty = trimmed.is_empty();
        let icon_color = if is_empty {
            TOOLBAR_ICON_DISABLED
        } else {
            TEXT_HINT
        };
        let icon_cx = ix as f32 + 18.0 * s;
        let icon_cy = well_y as f32 + well_h as f32 * 0.5;
        match kind {
            PathKind::Folder => draw_folder_icon(self.surface, icon_cx, icon_cy, s, icon_color),
            PathKind::File => draw_file_icon(self.surface, icon_cx, icon_cy, s, icon_color),
        }

        let text_x = ix + (34.0 * s).round() as i32;
        self.texts.push(TextRun {
            x: text_x,
            y: well_y,
            width: (ix + iw - text_x - (12.0 * s).round() as i32).max(60),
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
            color: if is_empty { TEXT_HINT } else { TEXT_MUTED },
        });

        if divider_below {
            self.draw_row_divider(row_y, total_h);
        }
        total_h
    }

    #[allow(clippy::too_many_arguments)]
    pub fn input_row(
        &mut self,
        row_y: i32,
        label: &str,
        value: &str,
        placeholder: &str,
        masked: bool,
        inp_id: InputId,
        accessory: InputAccessory,
        divider_below: bool,
    ) {
        let s = self.scale();
        let ix = self.inner_x();
        let lbl_w = (140.0 * s).round() as i32;
        let (acc_w, gap) = match accessory {
            InputAccessory::None => (0, 0),
            InputAccessory::EyeToggle { .. } => (self.pt.dropdown_h, (8.0 * s).round() as i32),
        };
        let inp_w = (self.inner_w() - lbl_w - acc_w - gap).max(140);
        self.texts.push(TextRun {
            x: ix,
            y: row_y,
            width: lbl_w,
            height: self.pt.row_h,
            text: label.into(),
            style: TextStyle::UiBody,
            align: TextAlign::Left,
            color: TOOLBAR_ICON,
        });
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
                last.color = TEXT_HINT;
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
                let bg = if is_hov { TOOLBAR_HOVER } else { WHITE };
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
                        TOOLBAR_ICON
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

/// 顶层覆盖合成所需快照参数（供 `blit_surface_with_overlay` 回调安全读取）。
pub(super) struct OverlaySnapshot<'a> {
    pub width: i32,
    pub height: i32,
    pub side_w: i32,
    pub header_h: i32,
    pub content_x: i32,
    pub content_w: i32,
    pub scale: f32,
    pub tab_label: &'static str,
    pub scroll_y: i32,
    pub saved_notice: Option<(NoticeKind, String)>,
    pub scrollbar_track: Option<PhysicalRect>,
    pub scrollbar_thumb: Option<PhysicalRect>,
    pub dragging_sb: bool,
    pub open_dropdown: Option<(DropdownId, PhysicalRect)>,
    pub hovered: Option<ControlId>,
    pub config: &'a AppConfig,
}

/// 第二阶段顶层合成：依次绘制吸顶标题栏、现代半透明滚动条与悬浮下拉菜单。
pub(super) fn draw_overlay_layer(
    snap: &OverlaySnapshot<'_>,
    overlay_surface: &mut Surface<'_>,
    overlay_texts: &mut Vec<TextRun>,
    overlay_hits: &mut Vec<HitItem>,
) {
    let s = snap.scale;
    let pt = PanelTheme {
        accent: snap.config.theme_accent_rgba(),
        border: snap.config.theme_border_color_rgba(),
        ..PanelTheme::for_scale(s)
    };

    // 1. 吸顶标题栏（含页面标题、分色自动淡出胶囊、滚动底部分隔线）
    overlay_surface.fill_rect(
        snap.side_w + 1,
        0,
        (snap.width - snap.side_w - 1).max(0),
        snap.header_h,
        PANEL_CANVAS_BG,
    );
    if snap.scroll_y > 0 {
        overlay_surface.fill_rect(
            snap.side_w + 1,
            snap.header_h - 1,
            (snap.width - snap.side_w - 1).max(0),
            1,
            snap.config.theme_border_color_rgba(),
        );
    }
    let title_h = (34.0 * s).round() as i32;
    let title_y = (snap.header_h - title_h) / 2;
    overlay_texts.push(TextRun {
        x: snap.content_x,
        y: title_y,
        width: (snap.content_w / 2).max(120),
        height: title_h,
        text: snap.tab_label.into(),
        style: TextStyle::UiTitle,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    if let Some((kind, notice)) = snap.saved_notice.as_ref() {
        let nw = (268.0 * s).round().min(snap.content_w as f32 * 0.56) as i32;
        let nh = (28.0 * s).round() as i32;
        let nr = PhysicalRect::new(
            snap.content_x + snap.content_w - nw,
            (snap.header_h - nh) / 2,
            nw as u32,
            nh as u32,
        );
        let (bg, fg, prefix) = match kind {
            NoticeKind::Success => (SUCCESS_SOFT, SUCCESS_TEXT, "✓"),
            NoticeKind::Warning => (DANGER_SOFT, DANGER, "!"),
        };
        overlay_surface.fill_rounded_rect(nr, nh as f32 * 0.5, bg);
        overlay_texts.push(TextRun {
            x: nr.x + (10.0 * s).round() as i32,
            y: nr.y,
            width: (nw - (20.0 * s).round() as i32).max(40),
            height: nh,
            text: format!("{prefix} {notice}"),
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: fg,
        });
    }

    // 2. 右侧现代半透明滚动条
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
                Rgba::new(0xCB, 0xD5, 0xE1, 0x60),
            );
        }
        let thumb_col = if snap.dragging_sb {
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
    let Some((dd_id, anchor)) = snap.open_dropdown else {
        return;
    };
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
        DropdownId::SaveNameFormat => (
            SAVE_NAME_FORMAT_OPTIONS.iter().map(|(_, l)| *l).collect(),
            SAVE_NAME_FORMAT_OPTIONS
                .iter()
                .position(|(k, _)| *k == cfg.save_name_format)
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
        DropdownId::UpdateSource => (
            UPDATE_SOURCE_OPTIONS
                .iter()
                .map(|(_, label)| *label)
                .collect(),
            UPDATE_SOURCE_OPTIONS
                .iter()
                .position(|(key, _)| *key == cfg.update_source)
                .unwrap_or(0),
        ),
    };

    let pad = (6.0 * s).round() as i32;
    let row_h = (34.0 * s).round() as i32;
    let pop_h = pad * 2 + row_h * labels.len() as i32;
    let pop_y = if anchor.bottom() + 4 + pop_h <= snap.height - 8 {
        anchor.bottom() + 4
    } else {
        (anchor.y - 4 - pop_h).max(snap.header_h + 4)
    };
    let pop_rect = PhysicalRect::new(anchor.x, pop_y, anchor.width, pop_h as u32);
    overlay_surface.draw_soft_shadow(pop_rect, 8.0 * s, (3.0 * s).round() as i32);
    overlay_surface.fill_rounded_rect(pop_rect, 8.0 * s, WHITE);
    overlay_surface.stroke_rounded_rect(pop_rect, 8.0 * s, 1.0, pt.border);

    for (i, label) in labels.iter().enumerate() {
        let opt_rect = PhysicalRect::new(
            pop_rect.x + pad,
            pop_rect.y + pad + i as i32 * row_h,
            (pop_rect.width as i32 - pad * 2).max(20) as u32,
            row_h as u32,
        );
        let id = ControlId::DropdownOption(dd_id, i);
        let is_sel = i == selected_idx;
        let is_hov = snap.hovered == Some(id);
        if is_sel {
            overlay_surface.fill_rounded_rect(opt_rect, 6.0 * s, snap.config.theme_accent_rgba());
        } else if is_hov {
            overlay_surface.fill_rounded_rect(opt_rect, 6.0 * s, TOOLBAR_HOVER);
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
            color: if is_sel { WHITE } else { TOOLBAR_ICON },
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
