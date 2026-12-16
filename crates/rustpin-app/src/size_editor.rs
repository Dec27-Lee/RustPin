//! 截图选区左上角尺寸徽标点击弹出的精确位置与宽高编辑弹层状态机。
//!
//! 采用纯软件自绘白底圆角卡片（与 [`crate::color_picker`] 统一架构），
//! 支持鼠标点选、Tab 顺序切换、数字/负号键入、上下方向键步进及多屏虚拟桌面边界自动夹紧，
//! 彻底规避在全屏蒙层中弹出嵌套 Win32 模态对话框造成的焦点抖动与 `RefCell` 重入问题。

use rustpin_core::{PhysicalPoint, PhysicalRect};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeField {
    Width,
    Height,
    X,
    Y,
}

impl SizeField {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Width => "宽 (W)",
            Self::Height => "高 (H)",
            Self::X => "X 轴",
            Self::Y => "Y 轴",
        }
    }

    pub const fn allows_negative(self) -> bool {
        matches!(self, Self::X | Self::Y)
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Width => Self::Height,
            Self::Height => Self::X,
            Self::X => Self::Y,
            Self::Y => Self::Width,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::Width => Self::Y,
            Self::Height => Self::Width,
            Self::X => Self::Height,
            Self::Y => Self::X,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeEditorHit {
    CloseBtn,
    Field(SizeField),
    ConfirmBtn,
    CancelBtn,
    PanelBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeEditorLayout {
    pub panel_rect: PhysicalRect,
    pub title_rect: PhysicalRect,
    pub close_rect: PhysicalRect,
    pub field_labels: [(SizeField, PhysicalRect); 4],
    pub field_inputs: [(SizeField, PhysicalRect); 4],
    pub cancel_rect: PhysicalRect,
    pub confirm_rect: PhysicalRect,
}

#[derive(Debug, Clone)]
pub struct SizeEditorState {
    pub w_text: String,
    pub h_text: String,
    pub x_text: String,
    pub y_text: String,
    pub focus: SizeField,
    pub select_all_pending: bool,
    pub hovered: Option<SizeEditorHit>,
    pub anchor_rect: PhysicalRect,
    pub monitor_bounds: PhysicalRect,
    pub scale: f32,
}

impl SizeEditorState {
    pub fn open(
        selection: PhysicalRect,
        anchor_rect: PhysicalRect,
        monitor_bounds: PhysicalRect,
        scale: f32,
    ) -> Self {
        Self {
            w_text: selection.width.to_string(),
            h_text: selection.height.to_string(),
            x_text: selection.x.to_string(),
            y_text: selection.y.to_string(),
            focus: SizeField::Width,
            select_all_pending: true,
            hovered: None,
            anchor_rect,
            monitor_bounds,
            scale: scale.clamp(1.0, 3.0),
        }
    }

    pub fn field_text(&self, field: SizeField) -> &str {
        match field {
            SizeField::Width => &self.w_text,
            SizeField::Height => &self.h_text,
            SizeField::X => &self.x_text,
            SizeField::Y => &self.y_text,
        }
    }

    fn field_text_mut(&mut self, field: SizeField) -> &mut String {
        match field {
            SizeField::Width => &mut self.w_text,
            SizeField::Height => &mut self.h_text,
            SizeField::X => &mut self.x_text,
            SizeField::Y => &mut self.y_text,
        }
    }

    pub fn focus_field(&mut self, field: SizeField) {
        self.focus = field;
        self.select_all_pending = true;
    }

    pub fn cycle_focus(&mut self, backward: bool) {
        self.focus = if backward {
            self.focus.prev()
        } else {
            self.focus.next()
        };
        self.select_all_pending = true;
    }

    pub fn select_all(&mut self) {
        self.select_all_pending = true;
    }

    /// 响应数字或负号键入（X/Y 允许负号以兼容多屏副屏负坐标）。
    pub fn push_char(&mut self, ch: char) -> bool {
        let field = self.focus;
        let is_digit = ch.is_ascii_digit();
        let is_minus = ch == '-' && field.allows_negative();
        if !is_digit && !is_minus {
            return false;
        }
        if self.select_all_pending {
            self.field_text_mut(field).clear();
            self.select_all_pending = false;
        }
        let slot = self.field_text_mut(field);
        if is_minus {
            if !slot.is_empty() {
                return false;
            }
            slot.push('-');
            return true;
        }
        let max_len = if slot.starts_with('-') { 6 } else { 5 };
        if slot.len() >= max_len {
            return false;
        }
        slot.push(ch);
        true
    }

    pub fn backspace(&mut self) -> bool {
        let field = self.focus;
        if self.select_all_pending {
            self.select_all_pending = false;
            let slot = self.field_text_mut(field);
            let had = !slot.is_empty();
            slot.clear();
            return had;
        }
        self.field_text_mut(field).pop().is_some()
    }

    /// 使用上下方向键对当前聚焦数值框做 ±step 微调。
    pub fn step_focused(&mut self, delta: i32) -> bool {
        let field = self.focus;
        let cur = self.field_text(field).trim().parse::<i32>().unwrap_or(0);
        let next = if field.allows_negative() {
            cur.saturating_add(delta)
        } else {
            cur.saturating_add(delta).max(2)
        };
        self.select_all_pending = false;
        *self.field_text_mut(field) = next.to_string();
        true
    }

    /// 解析四项输入并安全夹紧至虚拟桌面边界内，生成最终选区矩形。
    pub fn resolve_rect(&self, fallback: PhysicalRect, desktop: PhysicalRect) -> PhysicalRect {
        let raw_w = self
            .w_text
            .trim()
            .parse::<i32>()
            .ok()
            .filter(|&v| v > 0)
            .unwrap_or(fallback.width as i32);
        let raw_h = self
            .h_text
            .trim()
            .parse::<i32>()
            .ok()
            .filter(|&v| v > 0)
            .unwrap_or(fallback.height as i32);
        let raw_x = self.x_text.trim().parse::<i32>().unwrap_or(fallback.x);
        let raw_y = self.y_text.trim().parse::<i32>().unwrap_or(fallback.y);

        let w = (raw_w.clamp(2, desktop.width.max(2) as i32)) as u32;
        let h = (raw_h.clamp(2, desktop.height.max(2) as i32)) as u32;
        let max_x = desktop.right() - w as i32;
        let max_y = desktop.bottom() - h as i32;
        let x = raw_x.clamp(desktop.x, max_x.max(desktop.x));
        let y = raw_y.clamp(desktop.y, max_y.max(desktop.y));
        PhysicalRect::new(x, y, w, h)
    }

    /// 计算弹层卡片、四个输入框与确认/取消按钮的全局物理像素布局。
    pub fn layout(&self) -> SizeEditorLayout {
        let s = self.scale;
        let pad = (12.0 * s).round() as i32;
        let header_h = (24.0 * s).round() as i32;
        let label_h = (18.0 * s).round() as i32;
        let input_h = (28.0 * s).round() as i32;
        let col_gap = (10.0 * s).round() as i32;
        let row_gap = (8.0 * s).round() as i32;
        let col_w = (108.0 * s).round() as i32;
        let btn_h = (28.0 * s).round() as i32;
        let btn_w = (68.0 * s).round() as i32;
        let btn_gap = (8.0 * s).round() as i32;

        let panel_w = pad * 2 + col_w * 2 + col_gap;
        let grid_row_h = label_h + (2.0 * s).round() as i32 + input_h;
        let panel_h = pad
            + header_h
            + row_gap
            + grid_row_h * 2
            + row_gap
            + (10.0 * s).round() as i32
            + btn_h
            + pad;

        let mb = self.monitor_bounds;
        let gap_y = (6.0 * s).round() as i32;
        let px = self
            .anchor_rect
            .x
            .clamp(mb.x + 8, (mb.right() - panel_w - 8).max(mb.x + 8));
        let py = if self.anchor_rect.bottom() + gap_y + panel_h + 8 <= mb.bottom() {
            self.anchor_rect.bottom() + gap_y
        } else if self.anchor_rect.y - gap_y - panel_h >= mb.y + 8 {
            self.anchor_rect.y - gap_y - panel_h
        } else {
            (mb.y + 8).min((mb.bottom() - panel_h - 8).max(mb.y + 8))
        };

        let panel_rect = PhysicalRect::new(px, py, panel_w as u32, panel_h as u32);
        let close_sz = (22.0 * s).round() as i32;
        let close_rect = PhysicalRect::new(
            panel_rect.right() - pad - close_sz,
            py + pad + (header_h - close_sz) / 2,
            close_sz as u32,
            close_sz as u32,
        );
        let title_rect = PhysicalRect::new(
            px + pad,
            py + pad,
            (close_rect.x - (px + pad) - 6).max(60) as u32,
            header_h as u32,
        );

        let grid_y0 = py + pad + header_h + row_gap;
        let grid_y1 = grid_y0 + grid_row_h + row_gap;
        let x0 = px + pad;
        let x1 = x0 + col_w + col_gap;
        let input_dy = label_h + (2.0 * s).round() as i32;

        let field_labels = [
            (
                SizeField::Width,
                PhysicalRect::new(x0, grid_y0, col_w as u32, label_h as u32),
            ),
            (
                SizeField::Height,
                PhysicalRect::new(x1, grid_y0, col_w as u32, label_h as u32),
            ),
            (
                SizeField::X,
                PhysicalRect::new(x0, grid_y1, col_w as u32, label_h as u32),
            ),
            (
                SizeField::Y,
                PhysicalRect::new(x1, grid_y1, col_w as u32, label_h as u32),
            ),
        ];
        let field_inputs = [
            (
                SizeField::Width,
                PhysicalRect::new(x0, grid_y0 + input_dy, col_w as u32, input_h as u32),
            ),
            (
                SizeField::Height,
                PhysicalRect::new(x1, grid_y0 + input_dy, col_w as u32, input_h as u32),
            ),
            (
                SizeField::X,
                PhysicalRect::new(x0, grid_y1 + input_dy, col_w as u32, input_h as u32),
            ),
            (
                SizeField::Y,
                PhysicalRect::new(x1, grid_y1 + input_dy, col_w as u32, input_h as u32),
            ),
        ];

        let btn_y = panel_rect.bottom() - pad - btn_h;
        let confirm_rect = PhysicalRect::new(
            panel_rect.right() - pad - btn_w,
            btn_y,
            btn_w as u32,
            btn_h as u32,
        );
        let cancel_rect = PhysicalRect::new(
            confirm_rect.x - btn_gap - btn_w,
            btn_y,
            btn_w as u32,
            btn_h as u32,
        );

        SizeEditorLayout {
            panel_rect,
            title_rect,
            close_rect,
            field_labels,
            field_inputs,
            cancel_rect,
            confirm_rect,
        }
    }

    pub fn hit_test(&self, pt: PhysicalPoint) -> Option<SizeEditorHit> {
        let l = self.layout();
        if !l.panel_rect.contains(pt) {
            return None;
        }
        if l.close_rect.contains(pt) {
            return Some(SizeEditorHit::CloseBtn);
        }
        if l.confirm_rect.contains(pt) {
            return Some(SizeEditorHit::ConfirmBtn);
        }
        if l.cancel_rect.contains(pt) {
            return Some(SizeEditorHit::CancelBtn);
        }
        for (field, rc) in l.field_inputs {
            if rc.contains(pt) {
                return Some(SizeEditorHit::Field(field));
            }
        }
        Some(SizeEditorHit::PanelBody)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_editor_parses_clamps_and_handles_negative_multimonitor_coords() {
        let desktop = PhysicalRect::new(-1920, 0, 3840, 1080);
        let sel = PhysicalRect::new(100, 120, 400, 300);
        let mut ed = SizeEditorState::open(
            sel,
            PhysicalRect::new(100, 84, 86, 26),
            PhysicalRect::new(0, 0, 1920, 1080),
            1.0,
        );

        // 默认聚焦 Width 且全选，键入数字直接替换
        assert_eq!(ed.focus, SizeField::Width);
        assert!(ed.push_char('8'));
        assert!(ed.push_char('0'));
        assert!(ed.push_char('0'));
        assert_eq!(ed.w_text, "800");

        // Width 不接受负号
        assert!(!ed.push_char('-'));

        // Tab 切换到 Height 并步进 +10
        ed.cycle_focus(false);
        assert_eq!(ed.focus, SizeField::Height);
        assert!(ed.step_focused(10));
        assert_eq!(ed.h_text, "310");

        // Tab 切换到 X 轴，支持输入副屏负坐标
        ed.cycle_focus(false);
        assert_eq!(ed.focus, SizeField::X);
        assert!(ed.push_char('-'));
        assert!(ed.push_char('5'));
        assert!(ed.push_char('0'));
        assert!(ed.push_char('0'));
        assert_eq!(ed.x_text, "-500");

        // Tab 切换到 Y 轴并故意输入越界值，验证自动夹紧到桌面底边内
        ed.cycle_focus(false);
        assert_eq!(ed.focus, SizeField::Y);
        assert!(ed.push_char('2'));
        assert!(ed.push_char('0'));
        assert!(ed.push_char('0'));
        assert!(ed.push_char('0'));

        let resolved = ed.resolve_rect(sel, desktop);
        assert_eq!(resolved, PhysicalRect::new(-500, 1080 - 310, 800, 310));
    }
}
