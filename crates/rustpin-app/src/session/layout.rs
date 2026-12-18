//! 截图工具栏、二级样式条与悬浮弹层的动态布局与命中交互引擎。
//!
//! 根据当前选区所在显示器的 DPI 缩放系数与桌面边界，自动计算：
//! - 主图标工具栏及其「箭头/折线」「文本/水印」组合下拉菜单位置（触底/触顶自动翻转）；
//! - 各标注工具专属的二级样式条与滑块/下拉弹层布局；
//! - 悬浮自动展开滑块、过渡安全区判定与滑块拖拽数值同步。

use rustpin_core::{PhysicalPoint, PhysicalRect};

use crate::canvas::{
    ArrowStyle, LineStyle, MosaicEffect, ShapeKind, StepFormat, StrokeMode, ToolKind,
};
use crate::text::{measure_text_width, TextStyle};
use crate::theme::ToolbarTheme;

use super::{
    CaptureOutcome, CaptureSession, DragMode, PopupLayout, QrMenuLayout, SliderTarget, StyleAction,
    StyleBarLayout, StyleItem, StylePopover, StyleWidget, ToolbarAction, ToolbarButton,
    ToolbarLayout, ToolbarMenu, ToolbarMenuLayout,
};

impl CaptureSession {
    /// 选区完成后在选区下方生成主白色图标工具栏，触底时自动上翻；箭头/文本槽位附带 PixPin 风格下拉切换。
    pub fn toolbar_layout(&self) -> Option<ToolbarLayout> {
        if self.quick_copy_mode {
            return None;
        }
        if !matches!(
            self.drag,
            DragMode::Idle
                | DragMode::Drawing { .. }
                | DragMode::MovingShape { .. }
                | DragMode::ResizingShape { .. }
                | DragMode::MovingMosaicRect { .. }
                | DragMode::ResizingMosaicRect { .. }
                | DragMode::MovingArrow { .. }
                | DragMode::MovingArrowEndpoint { .. }
                | DragMode::BendingArrow
                | DragMode::MovingPolylineVertex { .. }
                | DragMode::BendingPolylineSegment { .. }
                | DragMode::MovingPolyline { .. }
                | DragMode::MovingWatermark { .. }
                | DragMode::AdjustingCornerRadius
                | DragMode::Sliding(_)
                | DragMode::MovingColorPicker { .. }
                | DragMode::ColorPickerSv
                | DragMode::ColorPickerHue
                | DragMode::ColorPickerAlpha
        ) {
            return None;
        }
        let sel = self.selection?;
        let anchor = PhysicalPoint::new(sel.right() - 1, sel.bottom() - 1);
        let monitor = self.monitor_for(anchor)?;
        let mb = monitor.bounds;
        let m = ToolbarTheme::for_scale(monitor.scale_factor());
        let div_w = m.divider_w;
        let chevron_w = (16.0 * m.scale).round() as i32;
        let editing_pin = self.pin_image_bounds.is_some();
        let has_qr = !self.qr_results.is_empty();
        let base_count = ToolbarAction::ALL.len() as i32 - if editing_pin { 2 } else { 0 };
        let count = base_count + i32::from(has_qr);
        let bar_w = m.pad_x * 2
            + m.grip_w
            + m.btn_size * count
            + chevron_w * 2
            + m.gap * (count - 1)
            + div_w * 2;
        let bar_h = m.bar_h;
        let margin = m.margin;

        let bar_x = (sel.right() - bar_w).clamp(mb.x + 8, (mb.right() - bar_w - 8).max(mb.x + 8));
        let bar_y = if sel.bottom() + margin + bar_h + 8 <= mb.bottom() {
            sel.bottom() + margin
        } else if sel.y - margin - bar_h >= mb.y + 8 {
            sel.y - margin - bar_h
        } else {
            (sel.bottom() - margin - bar_h).max(mb.y + 8)
        };

        let bar_rect = PhysicalRect::new(bar_x, bar_y, bar_w as u32, bar_h as u32);
        let mut buttons = [ToolbarButton {
            action: ToolbarAction::Pin,
            rect: PhysicalRect::default(),
        }; 16];
        let mut qr_button = None;
        let mut dividers = [0i32; 2];
        let mut arrow_chevron_rect = PhysicalRect::default();
        let mut text_chevron_rect = PhysicalRect::default();

        let mut cx = bar_x + m.pad_x + m.grip_w;
        let by = bar_y + m.pad_y;
        for (i, &raw_action) in ToolbarAction::ALL.iter().enumerate() {
            if i == 7 {
                dividers[0] = cx + div_w / 2;
                cx += div_w;
            } else if i == 8 {
                dividers[1] = cx + div_w / 2;
                cx += div_w;
            }
            if editing_pin
                && matches!(
                    raw_action,
                    ToolbarAction::LongScreenshot | ToolbarAction::RecordScreen
                )
            {
                continue;
            }
            let action = if i == 2 {
                ToolbarAction::Tool(self.arrow_group_tool)
            } else if i == 3 {
                ToolbarAction::Tool(self.text_group_tool)
            } else {
                raw_action
            };
            buttons[i] = ToolbarButton {
                action,
                rect: PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32),
            };
            cx += m.btn_size;
            if i == 2 {
                arrow_chevron_rect = PhysicalRect::new(cx, by, chevron_w as u32, m.btn_size as u32);
                cx += chevron_w;
            } else if i == 3 {
                text_chevron_rect = PhysicalRect::new(cx, by, chevron_w as u32, m.btn_size as u32);
                cx += chevron_w;
            }
            cx += m.gap;
            if raw_action == ToolbarAction::Translate && has_qr {
                qr_button = Some(PhysicalRect::new(
                    cx,
                    by,
                    m.btn_size as u32,
                    m.btn_size as u32,
                ));
                cx += m.btn_size + m.gap;
            }
        }

        Some(ToolbarLayout {
            bar_rect,
            buttons,
            qr_button,
            arrow_chevron_rect,
            text_chevron_rect,
            dividers,
        })
    }

    /// 箭头/折线 或 文本/水印 组合按钮的 PixPin 风格悬浮下拉切换菜单（默认在工具栏上方弹出，空间不足时下翻）。
    pub fn toolbar_menu_layout(&self) -> Option<ToolbarMenuLayout> {
        if !matches!(
            self.toolbar_menu,
            ToolbarMenu::ArrowGroup | ToolbarMenu::TextGroup
        ) {
            return None;
        }
        let bar = self.toolbar_layout()?;
        let monitor = self.monitor_for(PhysicalPoint::new(bar.bar_rect.x, bar.bar_rect.y))?;
        let mb = monitor.bounds;
        let scale = monitor.scale_factor().clamp(1.0, 3.0);

        let pad = (6.0 * scale).round() as i32;
        let row_h = (34.0 * scale).round() as i32;
        let row_gap = (2.0 * scale).round() as i32;
        let item_w = (158.0 * scale).round() as i32;
        let menu_w = item_w + pad * 2;
        let menu_h = pad * 2 + row_h * 2 + row_gap;
        let gap_y = (8.0 * scale).round() as i32;

        let anchor_btn = match self.toolbar_menu {
            ToolbarMenu::ArrowGroup => bar.buttons[2].rect,
            ToolbarMenu::TextGroup => bar.buttons[3].rect,
            ToolbarMenu::None | ToolbarMenu::Qr => return None,
        };
        let anchor_x = anchor_btn.x - (6.0 * scale).round() as i32;
        let mx = anchor_x.clamp(mb.x + 8, (mb.right() - menu_w - 8).max(mb.x + 8));
        let my = if bar.bar_rect.y - gap_y - menu_h >= mb.y + 8 {
            bar.bar_rect.y - gap_y - menu_h
        } else {
            (bar.bar_rect.bottom() + gap_y).min((mb.bottom() - menu_h - 8).max(mb.y + 8))
        };

        let r0 = PhysicalRect::new(mx + pad, my + pad, item_w as u32, row_h as u32);
        let r1 = PhysicalRect::new(
            mx + pad,
            my + pad + row_h + row_gap,
            item_w as u32,
            row_h as u32,
        );
        let items = match self.toolbar_menu {
            ToolbarMenu::ArrowGroup => [
                (ToolKind::Arrow, "箭头", "Shift+3", r0),
                (ToolKind::Polyline, "折线", "Shift+2", r1),
            ],
            ToolbarMenu::TextGroup => [
                (ToolKind::Text, "文本", "Shift+8", r0),
                (ToolKind::Watermark, "水印", "Shift+-", r1),
            ],
            ToolbarMenu::None | ToolbarMenu::Qr => return None,
        };
        Some(ToolbarMenuLayout {
            kind: self.toolbar_menu,
            rect: PhysicalRect::new(mx, my, menu_w as u32, menu_h as u32),
            items,
        })
    }

    /// 工具栏二维码图标点击后弹出的紧凑悬浮卡片布局（默认在工具栏上方弹出，空间不足时下翻）。
    pub fn qr_menu_layout(&self) -> Option<QrMenuLayout> {
        if self.toolbar_menu != ToolbarMenu::Qr {
            return None;
        }
        let qr = self.current_qr()?;
        let bar = self.toolbar_layout()?;
        let qr_btn = bar.qr_button?;
        let monitor = self.monitor_for(PhysicalPoint::new(bar.bar_rect.x, bar.bar_rect.y))?;
        let mb = monitor.bounds;
        let scale = monitor.scale_factor().clamp(1.0, 3.0);

        let pad = (8.0 * scale).round() as i32;
        let gap = (6.0 * scale).round() as i32;
        let row_h = (32.0 * scale).round() as i32;
        let row_gap = (2.0 * scale).round() as i32;
        let preview_h = (30.0 * scale).round() as i32;
        let preview_pad_x = (8.0 * scale).round() as i32;
        let multi = self.qr_results.len() > 1;
        let hdr_h = if multi {
            (22.0 * scale).round() as i32
        } else {
            0
        };
        let can_open = qr.is_url && rustpin_ocr::is_safe_http_url(&qr.text);

        let sanitized = qr.text.replace(['\r', '\n', '\t'], " ");
        let raw_text_w =
            measure_text_width(&sanitized, TextStyle::UiCaption, scale).ceil() as i32 + 6;
        let min_w = (208.0 * scale).round() as i32;
        let max_w = ((288.0 * scale).round() as i32).min((mb.width as i32 - 16).max(180));
        let menu_w = (raw_text_w + pad * 2 + preview_pad_x * 2).clamp(min_w.min(max_w), max_w);
        let inner_w = (menu_w - pad * 2).max(120);

        let mut menu_h = pad * 2 + preview_h + gap + row_h;
        if multi {
            menu_h += hdr_h + (4.0 * scale).round() as i32;
        }
        if can_open {
            menu_h += row_gap + row_h;
        }

        let gap_y = (8.0 * scale).round() as i32;
        let anchor_cx = qr_btn.x + qr_btn.width as i32 / 2;
        let mx = (anchor_cx - menu_w / 2).clamp(mb.x + 8, (mb.right() - menu_w - 8).max(mb.x + 8));
        let my = if bar.bar_rect.y - gap_y - menu_h >= mb.y + 8 {
            bar.bar_rect.y - gap_y - menu_h
        } else {
            (bar.bar_rect.bottom() + gap_y).min((mb.bottom() - menu_h - 8).max(mb.y + 8))
        };

        let mut y = my + pad;
        let (header_rect, prev_rect, count_rect, next_rect) = if multi {
            let hr = PhysicalRect::new(mx + pad, y, inner_w as u32, hdr_h as u32);
            let pbtn_w = (20.0 * scale).round() as i32;
            let cnt_txt = format!("{}/{}", self.qr_index + 1, self.qr_results.len());
            let cnt_w = (measure_text_width(&cnt_txt, TextStyle::UiCaption, scale).ceil() as i32
                + (6.0 * scale).round() as i32)
                .max((26.0 * scale).round() as i32);
            let nr = PhysicalRect::new(hr.right() - pbtn_w, y, pbtn_w as u32, hdr_h as u32);
            let cr = PhysicalRect::new(nr.x - cnt_w, y, cnt_w as u32, hdr_h as u32);
            let pr = PhysicalRect::new(cr.x - pbtn_w, y, pbtn_w as u32, hdr_h as u32);
            y += hdr_h + (4.0 * scale).round() as i32;
            (Some(hr), Some(pr), Some(cr), Some(nr))
        } else {
            (None, None, None, None)
        };

        let preview_box = PhysicalRect::new(mx + pad, y, inner_w as u32, preview_h as u32);
        let preview_text = PhysicalRect::new(
            preview_box.x + preview_pad_x,
            preview_box.y,
            (inner_w - preview_pad_x * 2).max(32) as u32,
            preview_h as u32,
        );
        y += preview_h + gap;

        let copy_rect = PhysicalRect::new(mx + pad, y, inner_w as u32, row_h as u32);
        y += row_h + row_gap;
        let open_rect =
            can_open.then(|| PhysicalRect::new(mx + pad, y, inner_w as u32, row_h as u32));

        Some(QrMenuLayout {
            rect: PhysicalRect::new(mx, my, menu_w as u32, menu_h as u32),
            header_rect,
            prev_rect,
            count_rect,
            next_rect,
            preview_box,
            preview_text,
            copy_rect,
            open_rect,
        })
    }

    /// 判断光标是否位于任意已展开的工具栏悬浮菜单内部（用于阻断穿透到画布拖拽）。
    pub fn point_in_toolbar_menu(&self, pt: PhysicalPoint) -> bool {
        self.toolbar_menu_layout()
            .is_some_and(|m| m.rect.contains(pt))
            || self.qr_menu_layout().is_some_and(|m| m.rect.contains(pt))
    }

    /// 指定位置是否由画布自绘橡皮擦范围光标（圆环 + 中心准星）指示。
    /// 渲染层绘制与蒙层 `WM_SETCURSOR` 隐藏系统光标共用此判定，保证两处始终一致。
    pub fn brush_cursor_at(&self, pt: PhysicalPoint) -> bool {
        if self.canvas.active_tool != Some(ToolKind::Eraser)
            || self.canvas.eraser_mode != StrokeMode::Brush
            || !self.selection.is_some_and(|s| s.contains(pt))
        {
            return false;
        }
        if self
            .toolbar_layout()
            .is_some_and(|l| l.bar_rect.contains(pt))
            || self
                .style_bar_layout()
                .is_some_and(|l| l.bar_rect.contains(pt))
            || self.point_in_toolbar_menu(pt)
            || self
                .popup_layout()
                .is_some_and(|p| popup_layout_rect(&p).contains(pt))
            || self
                .color_picker
                .as_ref()
                .is_some_and(|p| p.layout().panel_rect.contains(pt))
            || self
                .size_editor
                .as_ref()
                .is_some_and(|e| e.layout().panel_rect.contains(pt))
        {
            return false;
        }
        true
    }

    /// 切换箭头/折线工具组中的子工具并立即激活（供下拉菜单及 Shift+2 / Shift+3 快捷键调用）。
    pub fn select_arrow_group_tool(&mut self, tool: ToolKind) {
        if !matches!(tool, ToolKind::Arrow | ToolKind::Polyline) {
            return;
        }
        self.arrow_group_tool = tool;
        self.toolbar_menu = ToolbarMenu::None;
        self.style_popover = StylePopover::None;
        self.canvas.select_tool(tool);
    }

    /// 切换文本/水印工具组中的子工具并立即激活（供下拉菜单及 Shift+8 / Shift+- 快捷键调用）。
    pub fn select_text_group_tool(&mut self, tool: ToolKind) {
        if !matches!(tool, ToolKind::Text | ToolKind::Watermark) {
            return;
        }
        self.text_group_tool = tool;
        self.toolbar_menu = ToolbarMenu::None;
        self.style_popover = StylePopover::None;
        self.canvas.select_tool(tool);
    }

    /// 根据当前激活的标注工具动态生成专属二级样式条。
    pub fn style_bar_layout(&self) -> Option<StyleBarLayout> {
        let tool = self.canvas.active_tool?;
        let main = self.toolbar_layout()?;
        let sel = self.selection?;
        let anchor = PhysicalPoint::new(sel.right() - 1, sel.bottom() - 1);
        let monitor = self.monitor_for(anchor)?;
        let mb = monitor.bounds;
        let scale = monitor.scale_factor().clamp(1.0, 3.0);

        let pad_x = (10.0 * scale).round() as i32;
        let pad_y = (7.0 * scale).round() as i32;
        let gap = (5.0 * scale).round() as i32;
        let div_w = (12.0 * scale).round() as i32;
        let h = (30.0 * scale).round() as i32;
        let sq = h;

        let mut specs: Vec<Option<(StyleWidget, i32)>> = Vec::with_capacity(16);
        let push_colors = |specs: &mut Vec<Option<(StyleWidget, i32)>>| {
            specs.push(Some((StyleWidget::ActiveSwatch, sq)));
            specs.push(None);
            for i in 0..6 {
                specs.push(Some((StyleWidget::ColorSwatch(i), sq)));
            }
        };

        match tool {
            ToolKind::Shape => {
                specs.push(Some((StyleWidget::ShapeRect, sq)));
                specs.push(Some((StyleWidget::ShapeEllipse, sq)));
                specs.push(None);
                specs.push(Some((
                    StyleWidget::ShapeFill,
                    (62.0 * scale).round() as i32,
                )));
                specs.push(Some((
                    StyleWidget::LineStylePill,
                    (74.0 * scale).round() as i32,
                )));
                specs.push(Some((
                    StyleWidget::ThicknessBtn,
                    (64.0 * scale).round() as i32,
                )));
                if self.canvas.shape_kind == ShapeKind::Rect {
                    specs.push(Some((
                        StyleWidget::CornerRadiusBtn,
                        (68.0 * scale).round() as i32,
                    )));
                }
                specs.push(None);
                push_colors(&mut specs);
            }
            ToolKind::Pen | ToolKind::Polyline => {
                specs.push(Some((
                    StyleWidget::LineStylePill,
                    (74.0 * scale).round() as i32,
                )));
                specs.push(Some((
                    StyleWidget::ThicknessBtn,
                    (64.0 * scale).round() as i32,
                )));
                specs.push(None);
                push_colors(&mut specs);
            }
            ToolKind::Arrow => {
                specs.push(Some((
                    StyleWidget::ArrowStylePill,
                    (82.0 * scale).round() as i32,
                )));
                specs.push(Some((
                    StyleWidget::ThicknessBtn,
                    (64.0 * scale).round() as i32,
                )));
                specs.push(None);
                push_colors(&mut specs);
            }
            ToolKind::Text => {
                specs.push(Some((StyleWidget::TextBold, sq)));
                specs.push(Some((StyleWidget::TextItalic, sq)));
                specs.push(Some((StyleWidget::TextOutline, sq)));
                specs.push(None);
                specs.push(Some((
                    StyleWidget::FontSizeBtn,
                    (72.0 * scale).round() as i32,
                )));
                specs.push(None);
                push_colors(&mut specs);
            }
            ToolKind::Watermark => {
                specs.push(Some((
                    StyleWidget::WatermarkTextPill,
                    (126.0 * scale).round() as i32,
                )));
                specs.push(Some((
                    StyleWidget::FontSizeBtn,
                    (64.0 * scale).round() as i32,
                )));
                specs.push(Some((
                    StyleWidget::WatermarkOpacityBtn,
                    (70.0 * scale).round() as i32,
                )));
                specs.push(Some((
                    StyleWidget::WatermarkAnglePill,
                    (52.0 * scale).round() as i32,
                )));
                specs.push(Some((
                    StyleWidget::WatermarkSpacingBtn,
                    (64.0 * scale).round() as i32,
                )));
                specs.push(None);
                push_colors(&mut specs);
            }
            ToolKind::Step => {
                specs.push(Some((StyleWidget::StepPreview, sq)));
                specs.push(Some((StyleWidget::StepInc, (18.0 * scale).round() as i32)));
                specs.push(Some((StyleWidget::StepDec, (18.0 * scale).round() as i32)));
                specs.push(None);
                specs.push(Some((
                    StyleWidget::StepFormatPill,
                    (88.0 * scale).round() as i32,
                )));
                specs.push(Some((
                    StyleWidget::StepSizeBtn,
                    (64.0 * scale).round() as i32,
                )));
                specs.push(None);
                push_colors(&mut specs);
            }
            ToolKind::Mosaic => {
                specs.push(Some((StyleWidget::ModeRect, sq)));
                specs.push(Some((StyleWidget::ModeBrush, sq)));
                specs.push(Some((
                    StyleWidget::ThicknessBtn,
                    (64.0 * scale).round() as i32,
                )));
                specs.push(None);
                specs.push(Some((
                    StyleWidget::MosaicEffectPill,
                    (92.0 * scale).round() as i32,
                )));
                specs.push(Some((
                    StyleWidget::InlineMosaicSlider,
                    (116.0 * scale).round() as i32,
                )));
            }
            ToolKind::Eraser => {
                specs.push(Some((StyleWidget::ModeRect, sq)));
                specs.push(Some((StyleWidget::ModeBrush, sq)));
                specs.push(Some((
                    StyleWidget::ThicknessBtn,
                    (64.0 * scale).round() as i32,
                )));
                specs.push(None);
                specs.push(Some((
                    StyleWidget::ClearAllBtn,
                    (88.0 * scale).round() as i32,
                )));
            }
        }

        let mut content_w = 0i32;
        for (idx, entry) in specs.iter().enumerate() {
            match entry {
                Some((_, w)) => {
                    content_w += *w;
                    if idx + 1 < specs.len() && specs[idx + 1].is_some() {
                        content_w += gap;
                    }
                }
                None => content_w += div_w,
            }
        }

        let bar_w = pad_x * 2 + content_w;
        let bar_h = pad_y * 2 + h;
        let gap_y = (6.0 * scale).round() as i32;
        let bar_x = main
            .bar_rect
            .x
            .clamp(mb.x + 8, (mb.right() - bar_w - 8).max(mb.x + 8));
        let bar_y = if main.bar_rect.bottom() + gap_y + bar_h + 8 <= mb.bottom() {
            main.bar_rect.bottom() + gap_y
        } else {
            (main.bar_rect.y - gap_y - bar_h).max(mb.y + 8)
        };

        let mut items = Vec::with_capacity(specs.len());
        let mut dividers = Vec::new();
        let mut cx = bar_x + pad_x;
        let by = bar_y + pad_y;

        for (idx, entry) in specs.iter().enumerate() {
            match entry {
                Some((widget, w)) => {
                    items.push(StyleItem {
                        widget: *widget,
                        rect: PhysicalRect::new(cx, by, *w as u32, h as u32),
                    });
                    cx += *w;
                    if idx + 1 < specs.len() && specs[idx + 1].is_some() {
                        cx += gap;
                    }
                }
                None => {
                    dividers.push(cx + div_w / 2);
                    cx += div_w;
                }
            }
        }

        Some(StyleBarLayout {
            bar_rect: PhysicalRect::new(bar_x, bar_y, bar_w as u32, bar_h as u32),
            items,
            dividers,
        })
    }

    pub fn popup_layout(&self) -> Option<PopupLayout> {
        if self.style_popover == StylePopover::None {
            return None;
        }
        let bar = self.style_bar_layout()?;
        let mon = self.monitor_for(PhysicalPoint::new(bar.bar_rect.x, bar.bar_rect.y))?;
        let mb = mon.bounds;
        let scale = mon.scale_factor().clamp(1.0, 3.0);
        let gap_y = (6.0 * scale).round() as i32;

        let anchor_x = |w: StyleWidget| {
            bar.items
                .iter()
                .find(|it| it.widget == w)
                .map(|it| it.rect.x)
                .unwrap_or(bar.bar_rect.x)
        };
        let place = |ax: i32, pw: i32, ph: i32| -> (i32, i32) {
            let px = ax.clamp(mb.x + 8, (mb.right() - pw - 8).max(mb.x + 8));
            let py = if bar.bar_rect.bottom() + gap_y + ph + 8 <= mb.bottom() {
                bar.bar_rect.bottom() + gap_y
            } else {
                (bar.bar_rect.y - gap_y - ph).max(mb.y + 8)
            };
            (px, py)
        };

        match self.style_popover {
            StylePopover::None => None,
            StylePopover::LineStyle => {
                let pad = (6.0 * scale).round() as i32;
                let iw = (132.0 * scale).round() as i32;
                let ih = (28.0 * scale).round() as i32;
                let pw = iw + pad * 2;
                let ph = ih * 5 + pad * 2;
                let (px, py) = place(anchor_x(StyleWidget::LineStylePill), pw, ph);
                let mut items = [(LineStyle::Solid, PhysicalRect::default()); 5];
                for (i, &st) in LineStyle::ALL.iter().enumerate() {
                    items[i] = (
                        st,
                        PhysicalRect::new(px + pad, py + pad + i as i32 * ih, iw as u32, ih as u32),
                    );
                }
                Some(PopupLayout::LineStyles {
                    rect: PhysicalRect::new(px, py, pw as u32, ph as u32),
                    items,
                })
            }
            StylePopover::ArrowStyle => {
                let pad = (6.0 * scale).round() as i32;
                let iw = (138.0 * scale).round() as i32;
                let ih = (28.0 * scale).round() as i32;
                let pw = iw + pad * 2;
                let ph = ih * 7 + pad * 2;
                let (px, py) = place(anchor_x(StyleWidget::ArrowStylePill), pw, ph);
                let mut items = [(ArrowStyle::OpenSingle, PhysicalRect::default()); 7];
                for (i, &st) in ArrowStyle::ALL.iter().enumerate() {
                    items[i] = (
                        st,
                        PhysicalRect::new(px + pad, py + pad + i as i32 * ih, iw as u32, ih as u32),
                    );
                }
                Some(PopupLayout::ArrowStyles {
                    rect: PhysicalRect::new(px, py, pw as u32, ph as u32),
                    items,
                })
            }
            StylePopover::StepFormat => {
                let pad = (6.0 * scale).round() as i32;
                let iw = (96.0 * scale).round() as i32;
                let ih = (28.0 * scale).round() as i32;
                let pw = iw + pad * 2;
                let ph = ih * 5 + pad * 2;
                let (px, py) = place(anchor_x(StyleWidget::StepFormatPill), pw, ph);
                let mut items = [(StepFormat::Arabic, PhysicalRect::default()); 5];
                for (i, &fmt) in StepFormat::ALL.iter().enumerate() {
                    items[i] = (
                        fmt,
                        PhysicalRect::new(px + pad, py + pad + i as i32 * ih, iw as u32, ih as u32),
                    );
                }
                Some(PopupLayout::StepFormats {
                    rect: PhysicalRect::new(px, py, pw as u32, ph as u32),
                    items,
                })
            }
            StylePopover::MosaicEffect => {
                let pad = (6.0 * scale).round() as i32;
                let iw = (108.0 * scale).round() as i32;
                let ih = (28.0 * scale).round() as i32;
                let pw = iw + pad * 2;
                let ph = ih * 2 + pad * 2;
                let (px, py) = place(anchor_x(StyleWidget::MosaicEffectPill), pw, ph);
                let mut items = [(MosaicEffect::Pixelate, PhysicalRect::default()); 2];
                for (i, &ef) in MosaicEffect::ALL.iter().enumerate() {
                    items[i] = (
                        ef,
                        PhysicalRect::new(px + pad, py + pad + i as i32 * ih, iw as u32, ih as u32),
                    );
                }
                Some(PopupLayout::MosaicEffects {
                    rect: PhysicalRect::new(px, py, pw as u32, ph as u32),
                    items,
                })
            }
            StylePopover::Slider(target) => {
                let (title, min, max, value, anchor_widget) = match target {
                    SliderTarget::CornerRadius => (
                        "圆角",
                        0,
                        100,
                        self.canvas.shape_corner_radius.min(100),
                        StyleWidget::CornerRadiusBtn,
                    ),
                    SliderTarget::MosaicStrength => (
                        "强度",
                        4,
                        48,
                        self.canvas.mosaic_strength,
                        StyleWidget::InlineMosaicSlider,
                    ),
                    SliderTarget::WatermarkOpacity => (
                        "透明",
                        5,
                        100,
                        self.canvas.watermark_opacity as u32,
                        StyleWidget::WatermarkOpacityBtn,
                    ),
                    SliderTarget::WatermarkSpacing => (
                        "间距",
                        36,
                        240,
                        self.canvas.watermark_spacing,
                        StyleWidget::WatermarkSpacingBtn,
                    ),
                    SliderTarget::MainSize => match self.canvas.active_tool {
                        Some(ToolKind::Text) => (
                            "字号",
                            12,
                            80,
                            self.canvas.text_size,
                            StyleWidget::FontSizeBtn,
                        ),
                        Some(ToolKind::Watermark) => (
                            "字号",
                            12,
                            64,
                            self.canvas.watermark_size,
                            StyleWidget::FontSizeBtn,
                        ),
                        Some(ToolKind::Step) => (
                            "大小",
                            18,
                            90,
                            self.canvas.step_size,
                            StyleWidget::StepSizeBtn,
                        ),
                        Some(ToolKind::Mosaic) => (
                            "画笔",
                            6,
                            100,
                            self.canvas.mosaic_brush_size,
                            StyleWidget::ThicknessBtn,
                        ),
                        Some(ToolKind::Eraser) => (
                            "橡皮",
                            6,
                            100,
                            self.canvas.eraser_size,
                            StyleWidget::ThicknessBtn,
                        ),
                        Some(ToolKind::Shape) => (
                            "边框",
                            1,
                            100,
                            self.canvas.thickness.round() as u32,
                            StyleWidget::ThicknessBtn,
                        ),
                        Some(ToolKind::Arrow) => (
                            "箭头",
                            1,
                            100,
                            self.canvas.thickness.round() as u32,
                            StyleWidget::ThicknessBtn,
                        ),
                        Some(ToolKind::Polyline) => (
                            "折线",
                            1,
                            100,
                            self.canvas.thickness.round() as u32,
                            StyleWidget::ThicknessBtn,
                        ),
                        _ => (
                            "画笔",
                            1,
                            100,
                            self.canvas.thickness.round() as u32,
                            StyleWidget::ThicknessBtn,
                        ),
                    },
                };

                let pad_x = (14.0 * scale).round() as i32;
                let pad_y = (10.0 * scale).round() as i32;
                let row_h = (24.0 * scale).round() as i32;
                let preset_h = (24.0 * scale).round() as i32;
                let has_presets = target == SliderTarget::CornerRadius;
                let preset_block_h = if has_presets {
                    (8.0 * scale).round() as i32 + preset_h
                } else {
                    0
                };
                let hint_h = (20.0 * scale).round() as i32;
                let label_w = (42.0 * scale).round() as i32;
                let track_w = (126.0 * scale).round() as i32;
                let val_w = (36.0 * scale).round() as i32;
                let pw = pad_x * 2 + label_w + track_w + val_w + (16.0 * scale).round() as i32;
                let ph = pad_y * 2 + row_h + preset_block_h + (6.0 * scale).round() as i32 + hint_h;
                let trig_cx = bar
                    .items
                    .iter()
                    .find(|it| it.widget == anchor_widget)
                    .map(|it| it.rect.x + it.rect.width as i32 / 2)
                    .unwrap_or(bar.bar_rect.x + bar.bar_rect.width as i32 / 2);
                let (px, py) = place(trig_cx - pw / 2, pw, ph);
                let anchor_above = py >= bar.bar_rect.bottom();

                let row_y = py + pad_y;
                let label_rect = PhysicalRect::new(px + pad_x, row_y, label_w as u32, row_h as u32);
                let track_rect = PhysicalRect::new(
                    label_rect.right() + (8.0 * scale).round() as i32,
                    row_y,
                    track_w as u32,
                    row_h as u32,
                );
                let value_rect = PhysicalRect::new(
                    track_rect.right() + (8.0 * scale).round() as i32,
                    row_y,
                    val_w as u32,
                    row_h as u32,
                );

                let mut presets = Vec::new();
                if has_presets {
                    let chip_gap = (6.0 * scale).round() as i32;
                    let inner_w = pw - pad_x * 2;
                    let chip_w = (inner_w - chip_gap * 3) / 4;
                    let cy = row_y + row_h + (8.0 * scale).round() as i32;
                    let defs = [
                        ("直角", Some(0)),
                        ("8", Some(8)),
                        ("24", Some(24)),
                        ("胶囊", None),
                    ];
                    for (i, (label, val)) in defs.into_iter().enumerate() {
                        let cx = px + pad_x + i as i32 * (chip_w + chip_gap);
                        presets.push((
                            label,
                            val,
                            PhysicalRect::new(cx, cy, chip_w.max(24) as u32, preset_h as u32),
                        ));
                    }
                }

                let hint_rect = PhysicalRect::new(
                    px + pad_x,
                    row_y + row_h + preset_block_h + (6.0 * scale).round() as i32,
                    (pw - pad_x * 2) as u32,
                    hint_h as u32,
                );

                Some(PopupLayout::Slider {
                    target,
                    rect: PhysicalRect::new(px, py, pw as u32, ph as u32),
                    anchor_x: trig_cx,
                    anchor_above,
                    label_rect,
                    track_rect,
                    value_rect,
                    presets,
                    hint_rect,
                    title,
                    min,
                    max,
                    value,
                })
            }
        }
    }

    pub fn update_slider_from_x(&mut self, target: SliderTarget, x: i32) {
        if target == SliderTarget::MosaicStrength {
            if let Some(bar) = self.style_bar_layout() {
                if let Some(item) = bar
                    .items
                    .iter()
                    .find(|it| it.widget == StyleWidget::InlineMosaicSlider)
                {
                    let t =
                        ((x - item.rect.x) as f32 / item.rect.width.max(1) as f32).clamp(0.0, 1.0);
                    let val = (4.0 + t * 44.0).round() as u32;
                    self.canvas.set_mosaic_strength(val);
                    return;
                }
            }
        }
        if let Some(PopupLayout::Slider {
            track_rect,
            min,
            max,
            ..
        }) = self.popup_layout()
        {
            let t = ((x - track_rect.x) as f32 / track_rect.width.max(1) as f32).clamp(0.0, 1.0);
            let value = min as f32 + t * (max - min) as f32;
            match target {
                SliderTarget::CornerRadius => self.canvas.set_corner_radius(value.round() as u32),
                SliderTarget::MainSize => self.canvas.set_thickness_value(value),
                SliderTarget::MosaicStrength => {
                    self.canvas.set_mosaic_strength(value.round() as u32)
                }
                SliderTarget::WatermarkOpacity => {
                    self.canvas.set_watermark_opacity(value.round() as u32)
                }
                SliderTarget::WatermarkSpacing => {
                    self.canvas.set_watermark_spacing(value.round() as u32)
                }
            }
        }
    }

    pub fn hit_style_bar(&self, pt: PhysicalPoint) -> Option<StyleAction> {
        if let Some(pop) = self.popup_layout() {
            match pop {
                PopupLayout::LineStyles { items, .. } => {
                    if let Some((st, _)) = items.iter().find(|(_, r)| r.contains(pt)) {
                        return Some(StyleAction::SelectLineStyle(*st));
                    }
                }
                PopupLayout::ArrowStyles { items, .. } => {
                    if let Some((st, _)) = items.iter().find(|(_, r)| r.contains(pt)) {
                        return Some(StyleAction::SelectArrowStyle(*st));
                    }
                }
                PopupLayout::StepFormats { items, .. } => {
                    if let Some((fmt, _)) = items.iter().find(|(_, r)| r.contains(pt)) {
                        return Some(StyleAction::SelectStepFormat(*fmt));
                    }
                }
                PopupLayout::MosaicEffects { items, .. } => {
                    if let Some((ef, _)) = items.iter().find(|(_, r)| r.contains(pt)) {
                        return Some(StyleAction::SelectMosaicEffect(*ef));
                    }
                }
                PopupLayout::Slider {
                    target,
                    track_rect,
                    presets,
                    ..
                } => {
                    for &(_, val, pr) in &presets {
                        if pr.contains(pt) {
                            return Some(match val {
                                Some(v) => StyleAction::SetCornerRadius(v),
                                None => StyleAction::SetCornerRadiusFull,
                            });
                        }
                    }
                    let expanded_track = PhysicalRect::new(
                        track_rect.x - 4,
                        track_rect.y - 4,
                        track_rect.width + 8,
                        track_rect.height + 8,
                    );
                    if expanded_track.contains(pt) {
                        return Some(StyleAction::DragSlider(target));
                    }
                }
            }
        }

        let bar = self.style_bar_layout()?;
        let hit = bar.items.iter().find(|it| it.rect.contains(pt))?;
        if hit.widget == StyleWidget::InlineMosaicSlider {
            return Some(StyleAction::DragSlider(SliderTarget::MosaicStrength));
        }
        if hit.widget == StyleWidget::StepPreview {
            return None;
        }
        Some(StyleAction::Widget(hit.widget))
    }

    pub fn trigger_style_action(&mut self, action: StyleAction, pt: PhysicalPoint) {
        let toggle_pop = |cur: &mut StylePopover, next: StylePopover| {
            *cur = if *cur == next {
                StylePopover::None
            } else {
                next
            };
        };

        match action {
            StyleAction::SelectLineStyle(st) => {
                self.canvas.set_line_style(st);
                self.style_popover = StylePopover::None;
            }
            StyleAction::SelectArrowStyle(st) => {
                self.canvas.set_arrow_style(st);
                self.style_popover = StylePopover::None;
            }
            StyleAction::SelectStepFormat(fmt) => {
                self.canvas.set_step_format(fmt);
                self.style_popover = StylePopover::None;
            }
            StyleAction::SelectMosaicEffect(ef) => {
                self.canvas.set_mosaic_effect(ef);
                self.style_popover = StylePopover::None;
            }
            StyleAction::SetCornerRadius(v) => {
                self.canvas.set_corner_radius(v);
            }
            StyleAction::SetCornerRadiusFull => {
                self.canvas.set_corner_radius_full();
            }
            StyleAction::DragSlider(target) => {
                self.drag = DragMode::Sliding(target);
                self.update_slider_from_x(target, pt.x);
            }
            StyleAction::Widget(w) => match w {
                StyleWidget::ShapeRect => {
                    self.canvas.set_shape_kind(ShapeKind::Rect);
                    self.style_popover = StylePopover::None;
                }
                StyleWidget::ShapeEllipse => {
                    self.canvas.set_shape_kind(ShapeKind::Ellipse);
                    self.style_popover = StylePopover::None;
                }
                StyleWidget::ShapeFill => self.canvas.toggle_shape_filled(),
                StyleWidget::LineStylePill => {
                    toggle_pop(&mut self.style_popover, StylePopover::LineStyle)
                }
                StyleWidget::ArrowStylePill => {
                    toggle_pop(&mut self.style_popover, StylePopover::ArrowStyle)
                }
                StyleWidget::ThicknessBtn | StyleWidget::FontSizeBtn | StyleWidget::StepSizeBtn => {
                    toggle_pop(
                        &mut self.style_popover,
                        StylePopover::Slider(SliderTarget::MainSize),
                    )
                }
                StyleWidget::CornerRadiusBtn => toggle_pop(
                    &mut self.style_popover,
                    StylePopover::Slider(SliderTarget::CornerRadius),
                ),
                StyleWidget::TextBold => self.canvas.toggle_text_bold(),
                StyleWidget::TextItalic => self.canvas.toggle_text_italic(),
                StyleWidget::TextOutline => self.canvas.toggle_text_outline(),
                StyleWidget::WatermarkTextPill => {
                    self.canvas.ensure_watermark();
                    self.canvas.editing_watermark = !self.canvas.editing_watermark;
                    self.style_popover = StylePopover::None;
                }
                StyleWidget::WatermarkOpacityBtn => toggle_pop(
                    &mut self.style_popover,
                    StylePopover::Slider(SliderTarget::WatermarkOpacity),
                ),
                StyleWidget::WatermarkAnglePill => {
                    self.canvas.cycle_watermark_angle();
                    self.style_popover = StylePopover::None;
                }
                StyleWidget::WatermarkSpacingBtn => toggle_pop(
                    &mut self.style_popover,
                    StylePopover::Slider(SliderTarget::WatermarkSpacing),
                ),
                StyleWidget::StepInc => self.canvas.adjust_next_step(1),
                StyleWidget::StepDec => self.canvas.adjust_next_step(-1),
                StyleWidget::StepFormatPill => {
                    toggle_pop(&mut self.style_popover, StylePopover::StepFormat)
                }
                StyleWidget::ModeRect => {
                    if self.canvas.active_tool == Some(ToolKind::Mosaic) {
                        self.canvas.mosaic_mode = StrokeMode::Rect;
                    } else if self.canvas.active_tool == Some(ToolKind::Eraser) {
                        self.canvas.eraser_mode = StrokeMode::Rect;
                    }
                    self.style_popover = StylePopover::None;
                }
                StyleWidget::ModeBrush => {
                    if self.canvas.active_tool == Some(ToolKind::Mosaic) {
                        self.canvas.mosaic_mode = StrokeMode::Brush;
                    } else if self.canvas.active_tool == Some(ToolKind::Eraser) {
                        self.canvas.eraser_mode = StrokeMode::Brush;
                    }
                    self.style_popover = StylePopover::None;
                }
                StyleWidget::MosaicEffectPill => {
                    toggle_pop(&mut self.style_popover, StylePopover::MosaicEffect)
                }
                StyleWidget::ClearAllBtn => {
                    self.canvas.clear_annotations();
                    self.style_popover = StylePopover::None;
                }
                StyleWidget::ActiveSwatch => {
                    let cur = self.canvas.active_display_color();
                    let matched = self.canvas.palette.iter().position(|&c| c == cur);
                    let anchor = self
                        .style_bar_layout()
                        .and_then(|bar| {
                            bar.items
                                .iter()
                                .find(|it| it.widget == StyleWidget::ActiveSwatch)
                                .map(|it| it.rect)
                        })
                        .unwrap_or_else(|| PhysicalRect::new(pt.x, pt.y, 28, 28));
                    self.open_color_picker(matched, anchor);
                }
                StyleWidget::ColorSwatch(i) => {
                    if let Some(&c) = self.canvas.palette.get(i) {
                        if self.canvas.active_display_color() == c {
                            let anchor = self
                                .style_bar_layout()
                                .and_then(|bar| {
                                    bar.items
                                        .iter()
                                        .find(|it| it.widget == StyleWidget::ColorSwatch(i))
                                        .map(|it| it.rect)
                                })
                                .unwrap_or_else(|| PhysicalRect::new(pt.x, pt.y, 28, 28));
                            self.open_color_picker(Some(i), anchor);
                        } else {
                            self.canvas.set_color(c);
                            self.style_popover = StylePopover::None;
                        }
                    }
                }
                StyleWidget::InlineMosaicSlider | StyleWidget::StepPreview => {}
            },
        }
    }

    pub fn hit_toolbar(&self, pt: PhysicalPoint) -> Option<ToolbarAction> {
        if let Some(menu) = self.toolbar_menu_layout() {
            if let Some(&(kind, _, _, _)) = menu.items.iter().find(|(_, _, _, r)| r.contains(pt)) {
                return Some(match menu.kind {
                    ToolbarMenu::ArrowGroup => ToolbarAction::SelectArrowGroupTool(kind),
                    ToolbarMenu::TextGroup => ToolbarAction::SelectTextGroupTool(kind),
                    ToolbarMenu::None | ToolbarMenu::Qr => return None,
                });
            }
        }
        if let Some(qr_menu) = self.qr_menu_layout() {
            if qr_menu.open_rect.is_some_and(|r| r.contains(pt)) {
                return Some(ToolbarAction::QrOpenUrl);
            }
            if qr_menu.copy_rect.contains(pt) {
                return Some(ToolbarAction::QrCopy);
            }
            if qr_menu.prev_rect.is_some_and(|r| r.contains(pt)) {
                return Some(ToolbarAction::QrPrev);
            }
            if qr_menu.next_rect.is_some_and(|r| r.contains(pt)) {
                return Some(ToolbarAction::QrNext);
            }
        }
        let layout = self.toolbar_layout()?;
        if layout.arrow_chevron_rect.contains(pt) {
            return Some(ToolbarAction::ToggleArrowMenu);
        }
        if layout.text_chevron_rect.contains(pt) {
            return Some(ToolbarAction::ToggleTextMenu);
        }
        if layout.qr_button.is_some_and(|r| r.contains(pt)) {
            return Some(ToolbarAction::QrCode);
        }
        layout
            .buttons
            .iter()
            .find(|b| b.rect.contains(pt))
            .map(|b| b.action)
    }

    pub fn trigger_toolbar(&mut self, action: ToolbarAction) -> Option<CaptureOutcome> {
        match action {
            ToolbarAction::ToggleArrowMenu => {
                self.toolbar_menu = if self.toolbar_menu == ToolbarMenu::ArrowGroup {
                    ToolbarMenu::None
                } else {
                    ToolbarMenu::ArrowGroup
                };
                self.style_popover = StylePopover::None;
                None
            }
            ToolbarAction::ToggleTextMenu => {
                self.toolbar_menu = if self.toolbar_menu == ToolbarMenu::TextGroup {
                    ToolbarMenu::None
                } else {
                    ToolbarMenu::TextGroup
                };
                self.style_popover = StylePopover::None;
                None
            }
            ToolbarAction::QrCode => {
                if self.qr_results.is_empty() {
                    self.toolbar_menu = ToolbarMenu::None;
                } else {
                    self.toolbar_menu = if self.toolbar_menu == ToolbarMenu::Qr {
                        ToolbarMenu::None
                    } else {
                        ToolbarMenu::Qr
                    };
                }
                self.style_popover = StylePopover::None;
                None
            }
            ToolbarAction::QrPrev => {
                self.step_qr(-1);
                None
            }
            ToolbarAction::QrNext => {
                self.step_qr(1);
                None
            }
            ToolbarAction::QrCopy | ToolbarAction::QrOpenUrl => None,
            ToolbarAction::SelectArrowGroupTool(kind) => {
                self.select_arrow_group_tool(kind);
                None
            }
            ToolbarAction::SelectTextGroupTool(kind) => {
                self.select_text_group_tool(kind);
                None
            }
            ToolbarAction::Tool(kind) => {
                self.toolbar_menu = ToolbarMenu::None;
                self.canvas.toggle_tool(kind);
                self.style_popover = StylePopover::None;
                None
            }
            ToolbarAction::Undo => {
                self.toolbar_menu = ToolbarMenu::None;
                self.canvas.undo();
                None
            }
            ToolbarAction::LongScreenshot => {
                self.toolbar_menu = ToolbarMenu::None;
                self.selection.map(CaptureOutcome::LongScreenshot)
            }
            ToolbarAction::RecordScreen => {
                self.toolbar_menu = ToolbarMenu::None;
                self.selection.map(CaptureOutcome::RecordScreen)
            }
            ToolbarAction::ExtractText => {
                self.toolbar_menu = ToolbarMenu::None;
                self.confirm_extract_text()
            }
            ToolbarAction::Translate => {
                self.toolbar_menu = ToolbarMenu::None;
                self.confirm_translate()
            }
            ToolbarAction::Pin => {
                self.toolbar_menu = ToolbarMenu::None;
                self.confirm_pin()
            }
            ToolbarAction::Save => {
                self.toolbar_menu = ToolbarMenu::None;
                self.confirm_save()
            }
            ToolbarAction::Copy => {
                self.toolbar_menu = ToolbarMenu::None;
                self.confirm_copy()
            }
            ToolbarAction::Cancel => Some(CaptureOutcome::Cancelled),
        }
    }

    /// 更新二级样式条悬浮状态，并在悬浮到粗细/圆角/字号/大小按钮时自动弹出滑块，离开安全区后自动收起。
    pub(super) fn update_style_hover(&mut self, pt: PhysicalPoint) {
        let Some(bar) = self.style_bar_layout() else {
            self.hovered_style = None;
            return;
        };
        let hovered = bar
            .items
            .iter()
            .find(|it| it.rect.contains(pt))
            .map(|it| it.widget);
        self.hovered_style = hovered;

        match hovered {
            Some(
                StyleWidget::ThicknessBtn | StyleWidget::FontSizeBtn | StyleWidget::StepSizeBtn,
            ) => {
                self.style_popover = StylePopover::Slider(SliderTarget::MainSize);
                return;
            }
            Some(StyleWidget::CornerRadiusBtn) => {
                self.style_popover = StylePopover::Slider(SliderTarget::CornerRadius);
                return;
            }
            Some(StyleWidget::WatermarkOpacityBtn) => {
                self.style_popover = StylePopover::Slider(SliderTarget::WatermarkOpacity);
                return;
            }
            Some(StyleWidget::WatermarkSpacingBtn) => {
                self.style_popover = StylePopover::Slider(SliderTarget::WatermarkSpacing);
                return;
            }
            _ => {}
        }

        if let StylePopover::Slider(target) = self.style_popover {
            let trigger_rect = bar.items.iter().find_map(|it| {
                let matched = match target {
                    SliderTarget::CornerRadius => it.widget == StyleWidget::CornerRadiusBtn,
                    SliderTarget::MainSize => matches!(
                        it.widget,
                        StyleWidget::ThicknessBtn
                            | StyleWidget::FontSizeBtn
                            | StyleWidget::StepSizeBtn
                    ),
                    SliderTarget::MosaicStrength => it.widget == StyleWidget::InlineMosaicSlider,
                    SliderTarget::WatermarkOpacity => it.widget == StyleWidget::WatermarkOpacityBtn,
                    SliderTarget::WatermarkSpacing => it.widget == StyleWidget::WatermarkSpacingBtn,
                };
                matched.then_some(it.rect)
            });

            let keep_open =
                if let Some(PopupLayout::Slider { rect: pop_rect, .. }) = self.popup_layout() {
                    if pop_rect.contains(pt) {
                        true
                    } else if let Some(trig) = trigger_rect {
                        // 连接按钮与弹层的垂直过渡区，避免鼠标从按钮移向滑块途中误关闭
                        let bx0 = trig.x.min(pop_rect.x);
                        let bx1 = trig.right().max(pop_rect.right());
                        let by0 = trig.y.min(pop_rect.y);
                        let by1 = trig.bottom().max(pop_rect.bottom());
                        pt.x >= bx0 && pt.x < bx1 && pt.y >= by0 && pt.y < by1
                    } else {
                        false
                    }
                } else {
                    false
                };

            if !keep_open {
                self.style_popover = StylePopover::None;
            }
        }
    }

    /// 判断光标是否命中选区左上角「宽 × 高」尺寸徽标，命中时返回该徽标的全局矩形（用于点击展开内联编辑条）。
    pub fn hit_size_badge(&self, pt: PhysicalPoint) -> Option<PhysicalRect> {
        if self.quick_copy_mode
            || self.pin_image_bounds.is_some()
            || self.drag != DragMode::Idle
            || self.color_picker.is_some()
        {
            return None;
        }
        let sel = self.selection?;
        let mon = self.monitor_for(pt)?;
        let mb = mon.bounds;
        let scale = mon.scale_factor().clamp(1.0, 3.0);
        let label = self.region_label(sel);
        let local = crate::render::compute_region_pill_local_rect(sel, mb, scale, &label)?;
        let global = PhysicalRect::new(mb.x + local.x, mb.y + local.y, local.width, local.height);
        global.contains(pt).then_some(global)
    }
}

/// 提取悬浮弹层整体的全局矩形（供光标命中判断使用）。
fn popup_layout_rect(pop: &PopupLayout) -> PhysicalRect {
    match pop {
        PopupLayout::LineStyles { rect, .. }
        | PopupLayout::ArrowStyles { rect, .. }
        | PopupLayout::StepFormats { rect, .. }
        | PopupLayout::MosaicEffects { rect, .. }
        | PopupLayout::Slider { rect, .. } => *rect,
    }
}
