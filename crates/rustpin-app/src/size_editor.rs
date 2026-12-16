//! 截图选区尺寸与坐标内联编辑条状态机。
//!
//! 点击选区左上角「宽 × 高」胶囊后原地展开为单行轻量内联输入框：
//! `[ W  400 ] × [ H  300 ]  |  [ X  100 ]  [ Y  120 ]  [ ✓ ]`，
//! 支持原生风格的文本全选高亮（蓝底白字）、鼠标定位光标与拖选、双击全选、
//! `Ctrl+A`/`C`/`V`（含 `1920x1080` 与 `100, 200` 智能粘贴）、方向键/Home/End/Delete/Backspace、
//! 滚轮与上下键实时步进预览、`Enter`/`✓`/点击外部确认及 `Esc` 回滚。

use rustpin_core::{PhysicalPoint, PhysicalRect};

use crate::text::{measure_text_width, TextStyle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeField {
    Width,
    Height,
    X,
    Y,
}

impl SizeField {
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Width => "W",
            Self::Height => "H",
            Self::X => "X",
            Self::Y => "Y",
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

    fn original_value(self, rect: PhysicalRect) -> i32 {
        match self {
            Self::Width => rect.width as i32,
            Self::Height => rect.height as i32,
            Self::X => rect.x,
            Self::Y => rect.y,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeEditorHit {
    Field(SizeField),
    ConfirmBtn,
    PanelBody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeFieldLayout {
    pub field: SizeField,
    pub box_rect: PhysicalRect,
    pub prefix_rect: PhysicalRect,
    pub text_rect: PhysicalRect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeEditorLayout {
    pub panel_rect: PhysicalRect,
    pub fields: [SizeFieldLayout; 4],
    pub times_rect: PhysicalRect,
    pub divider_x: i32,
    pub confirm_rect: PhysicalRect,
}

impl SizeEditorLayout {
    pub fn field_layout(&self, field: SizeField) -> SizeFieldLayout {
        self.fields
            .into_iter()
            .find(|f| f.field == field)
            .unwrap_or(self.fields[0])
    }
}

#[derive(Debug, Clone)]
pub struct SizeEditorState {
    pub w_text: String,
    pub h_text: String,
    pub x_text: String,
    pub y_text: String,
    pub original_selection: PhysicalRect,
    pub focus: SizeField,
    /// 当前聚焦输入框的选区起点（字节索引，始终位于 ASCII 字符边界）。
    pub sel_anchor: usize,
    /// 当前聚焦输入框的光标位置；`sel_anchor != caret` 时 `[min..max]` 为蓝色反白选中区。
    pub caret: usize,
    /// 鼠标在已聚焦输入框内拖拽选择数字片段时的状态标记。
    pub dragging_text: bool,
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
        let w_text = selection.width.to_string();
        let w_len = w_text.len();
        Self {
            w_text,
            h_text: selection.height.to_string(),
            x_text: selection.x.to_string(),
            y_text: selection.y.to_string(),
            original_selection: selection,
            focus: SizeField::Width,
            sel_anchor: 0,
            caret: w_len,
            dragging_text: false,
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

    pub fn focused_text(&self) -> &str {
        self.field_text(self.focus)
    }

    /// 返回当前聚焦输入框规范化后的文本选中区间 `(start, end)`。
    pub fn selection_range(&self) -> (usize, usize) {
        let len = self.focused_text().len();
        let a = self.sel_anchor.min(len);
        let b = self.caret.min(len);
        if a <= b {
            (a, b)
        } else {
            (b, a)
        }
    }

    #[cfg(test)]
    pub fn has_selection(&self) -> bool {
        let (a, b) = self.selection_range();
        a < b
    }

    pub fn focus_field_select_all(&mut self, field: SizeField) {
        self.focus = field;
        let len = self.field_text(field).len();
        self.sel_anchor = 0;
        self.caret = len;
        self.dragging_text = false;
    }

    pub fn cycle_focus(&mut self, backward: bool) {
        let next = if backward {
            self.focus.prev()
        } else {
            self.focus.next()
        };
        self.focus_field_select_all(next);
    }

    pub fn select_all(&mut self) {
        let len = self.focused_text().len();
        self.sel_anchor = 0;
        self.caret = len;
    }

    /// 根据点击的全局 X 坐标计算最接近的字符光标索引。
    pub fn char_index_at_x(&self, field: SizeField, global_x: i32) -> usize {
        let layout = self.layout().field_layout(field);
        let text = self.field_text(field);
        if text.is_empty() {
            return 0;
        }
        let rel_x = (global_x - layout.text_rect.x) as f32;
        if rel_x <= 0.0 {
            return 0;
        }
        let mut prev_w = 0.0f32;
        for (idx, ch) in text.char_indices() {
            let next_idx = idx + ch.len_utf8();
            let next_w = measure_text_width(&text[..next_idx], TextStyle::MonoRegular, self.scale);
            if rel_x < (prev_w + next_w) * 0.5 {
                return idx;
            }
            prev_w = next_w;
        }
        text.len()
    }

    /// 在输入框内按下左键：未聚焦框首次点击直接全选；已聚焦框则按点击位置落光标并支持拖拽选字。
    /// 返回是否进入拖拽选字状态（调用方据此决定是否 `SetCapture`）。
    pub fn on_field_mouse_down(&mut self, field: SizeField, global_x: i32) -> bool {
        if self.focus != field {
            self.focus_field_select_all(field);
            return false;
        }
        let idx = self.char_index_at_x(field, global_x);
        self.sel_anchor = idx;
        self.caret = idx;
        self.dragging_text = true;
        true
    }

    /// 双击输入框直接全选其全部文本。
    pub fn on_field_double_click(&mut self, field: SizeField) {
        self.focus_field_select_all(field);
    }

    /// 拖拽选字期间根据鼠标 X 坐标更新选区终点光标。
    pub fn on_mouse_drag(&mut self, pt: PhysicalPoint) -> bool {
        if !self.dragging_text {
            return false;
        }
        let next = self.char_index_at_x(self.focus, pt.x);
        let changed = next != self.caret;
        self.caret = next;
        changed
    }

    pub fn stop_dragging_text(&mut self) {
        self.dragging_text = false;
    }

    /// 响应数字或负号键入（X/Y 允许前导负号以兼容副屏负坐标），存在选中区间时直接替换。
    pub fn push_char(&mut self, ch: char) -> bool {
        let field = self.focus;
        let is_digit = ch.is_ascii_digit();
        let is_minus = ch == '-' && field.allows_negative();
        if !is_digit && !is_minus {
            return false;
        }
        let (start, end) = self.selection_range();
        let cur = self.field_text(field);
        let mut candidate = String::with_capacity(cur.len() + 1);
        candidate.push_str(&cur[..start]);
        candidate.push(ch);
        candidate.push_str(&cur[end..]);

        if !is_valid_field_text(field, &candidate) {
            return false;
        }
        *self.field_text_mut(field) = candidate;
        self.caret = start + 1;
        self.sel_anchor = self.caret;
        true
    }

    pub fn backspace(&mut self) -> bool {
        let field = self.focus;
        let (start, end) = self.selection_range();
        if start < end {
            self.field_text_mut(field).replace_range(start..end, "");
            self.caret = start;
            self.sel_anchor = start;
            return true;
        }
        if start == 0 {
            return false;
        }
        let prev = start - 1;
        self.field_text_mut(field).replace_range(prev..start, "");
        self.caret = prev;
        self.sel_anchor = prev;
        true
    }

    pub fn delete(&mut self) -> bool {
        let field = self.focus;
        let (start, end) = self.selection_range();
        if start < end {
            self.field_text_mut(field).replace_range(start..end, "");
            self.caret = start;
            self.sel_anchor = start;
            return true;
        }
        let len = self.field_text(field).len();
        if start >= len {
            return false;
        }
        self.field_text_mut(field)
            .replace_range(start..start + 1, "");
        true
    }

    pub fn move_caret_left(&mut self, extend: bool) -> bool {
        let (start, end) = self.selection_range();
        let old = (self.sel_anchor, self.caret);
        if !extend && start < end {
            self.caret = start;
            self.sel_anchor = start;
        } else {
            self.caret = self.caret.saturating_sub(1);
            if !extend {
                self.sel_anchor = self.caret;
            }
        }
        (self.sel_anchor, self.caret) != old
    }

    pub fn move_caret_right(&mut self, extend: bool) -> bool {
        let len = self.focused_text().len();
        let (start, end) = self.selection_range();
        let old = (self.sel_anchor, self.caret);
        if !extend && start < end {
            self.caret = end;
            self.sel_anchor = end;
        } else {
            self.caret = (self.caret + 1).min(len);
            if !extend {
                self.sel_anchor = self.caret;
            }
        }
        (self.sel_anchor, self.caret) != old
    }

    pub fn move_caret_home(&mut self, extend: bool) -> bool {
        let old = (self.sel_anchor, self.caret);
        self.caret = 0;
        if !extend {
            self.sel_anchor = 0;
        }
        (self.sel_anchor, self.caret) != old
    }

    pub fn move_caret_end(&mut self, extend: bool) -> bool {
        let len = self.focused_text().len();
        let old = (self.sel_anchor, self.caret);
        self.caret = len;
        if !extend {
            self.sel_anchor = len;
        }
        (self.sel_anchor, self.caret) != old
    }

    /// 返回用于 `Ctrl+C` 复制的文本（有选中区则复制选中片段，否则复制当前框全文）。
    pub fn copy_text(&self) -> String {
        let (start, end) = self.selection_range();
        if start < end {
            self.focused_text()[start..end].to_owned()
        } else {
            self.focused_text().to_owned()
        }
    }

    /// 粘贴文本：智能识别 `1920x1080` / `800×600` / `100, 200` 双值格式，否则按当前框规则替换选中区。
    pub fn paste_text(&mut self, raw: &str) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        // 智能识别 `宽x高` / `宽×高` / `宽*高`
        if let Some((a, b)) = parse_two_ints(trimmed, &['x', 'X', '×', '*']) {
            if a > 0 && b > 0 {
                self.w_text = a.min(99_999).to_string();
                self.h_text = b.min(99_999).to_string();
                self.select_all();
                return true;
            }
        }
        // 智能识别 `a, b`（按当前聚焦组填入 W/H 或 X/Y）
        if let Some((a, b)) = parse_two_ints(trimmed, &[',', '，']) {
            match self.focus {
                SizeField::Width | SizeField::Height => {
                    if a > 0 && b > 0 {
                        self.w_text = a.min(99_999).to_string();
                        self.h_text = b.min(99_999).to_string();
                        self.select_all();
                        return true;
                    }
                }
                SizeField::X | SizeField::Y => {
                    self.x_text = a.clamp(-99_999, 99_999).to_string();
                    self.y_text = b.clamp(-99_999, 99_999).to_string();
                    self.select_all();
                    return true;
                }
            }
        }

        let field = self.focus;
        let (start, end) = self.selection_range();
        let mut filtered = String::new();
        for (i, ch) in trimmed.chars().enumerate() {
            if ch.is_ascii_digit() {
                filtered.push(ch);
            } else if ch == '-' && i == 0 && start == 0 && field.allows_negative() {
                filtered.push('-');
            }
        }
        if filtered.is_empty() {
            return false;
        }

        let cur = self.field_text(field);
        let prefix = &cur[..start];
        let suffix = &cur[end..];
        let max_len = if prefix.starts_with('-') || (prefix.is_empty() && filtered.starts_with('-'))
        {
            6usize
        } else {
            5usize
        };
        let room = max_len.saturating_sub(prefix.len() + suffix.len());
        if room == 0 {
            return false;
        }
        let insert: String = filtered.chars().take(room).collect();
        let mut candidate = String::with_capacity(prefix.len() + insert.len() + suffix.len());
        candidate.push_str(prefix);
        candidate.push_str(&insert);
        candidate.push_str(suffix);
        if !is_valid_field_text(field, &candidate) {
            return false;
        }
        *self.field_text_mut(field) = candidate;
        self.caret = start + insert.len();
        self.sel_anchor = self.caret;
        true
    }

    /// 使用上下方向键或滚轮对当前聚焦数值框做 ±delta 微调，并保持全选便于直接覆盖键入。
    pub fn step_focused(&mut self, delta: i32) -> bool {
        let field = self.focus;
        let cur = self
            .field_text(field)
            .trim()
            .parse::<i32>()
            .unwrap_or_else(|_| field.original_value(self.original_selection));
        let next = if field.allows_negative() {
            cur.saturating_add(delta).clamp(-99_999, 99_999)
        } else {
            cur.saturating_add(delta).clamp(2, 99_999)
        };
        let next_str = next.to_string();
        let next_len = next_str.len();
        *self.field_text_mut(field) = next_str;
        self.sel_anchor = 0;
        self.caret = next_len;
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

    /// 计算单行轻量内联编辑条的全局物理像素布局（紧贴原尺寸徽标位置原地展开）。
    pub fn layout(&self) -> SizeEditorLayout {
        let s = self.scale;
        let pad_x = (6.0 * s).round() as i32;
        let pad_y = (5.0 * s).round() as i32;
        let inp_h = (26.0 * s).round() as i32;
        let inp_w = (72.0 * s).round() as i32;
        let prefix_w = (19.0 * s).round() as i32;
        let text_pad_r = (5.0 * s).round() as i32;
        let times_w = (14.0 * s).round() as i32;
        let div_gap = (6.0 * s).round() as i32;
        let field_gap = (6.0 * s).round() as i32;
        let btn_sz = inp_h;

        let panel_w = pad_x * 2 + inp_w * 4 + times_w + (div_gap * 2 + 1) + field_gap * 2 + btn_sz;
        let panel_h = pad_y * 2 + inp_h;

        let mb = self.monitor_bounds;
        let px = self
            .anchor_rect
            .x
            .clamp(mb.x + 8, (mb.right() - panel_w - 8).max(mb.x + 8));
        let centered_y = self.anchor_rect.y + (self.anchor_rect.height as i32 - panel_h) / 2;
        let py = centered_y.clamp(mb.y + 8, (mb.bottom() - panel_h - 8).max(mb.y + 8));

        let panel_rect = PhysicalRect::new(px, py, panel_w as u32, panel_h as u32);
        let row_y = py + pad_y;

        let make_field = |field: SizeField, x: i32| SizeFieldLayout {
            field,
            box_rect: PhysicalRect::new(x, row_y, inp_w as u32, inp_h as u32),
            prefix_rect: PhysicalRect::new(x, row_y, prefix_w as u32, inp_h as u32),
            text_rect: PhysicalRect::new(
                x + prefix_w,
                row_y,
                (inp_w - prefix_w - text_pad_r).max(16) as u32,
                inp_h as u32,
            ),
        };

        let mut x = px + pad_x;
        let f_w = make_field(SizeField::Width, x);
        x += inp_w;
        let times_rect = PhysicalRect::new(x, row_y, times_w as u32, inp_h as u32);
        x += times_w;
        let f_h = make_field(SizeField::Height, x);
        x += inp_w + div_gap;
        let divider_x = x;
        x += 1 + div_gap;
        let f_x = make_field(SizeField::X, x);
        x += inp_w + field_gap;
        let f_y = make_field(SizeField::Y, x);
        x += inp_w + field_gap;
        let confirm_rect = PhysicalRect::new(x, row_y, btn_sz as u32, btn_sz as u32);

        SizeEditorLayout {
            panel_rect,
            fields: [f_w, f_h, f_x, f_y],
            times_rect,
            divider_x,
            confirm_rect,
        }
    }

    pub fn hit_test(&self, pt: PhysicalPoint) -> Option<SizeEditorHit> {
        let l = self.layout();
        if !l.panel_rect.contains(pt) {
            return None;
        }
        if l.confirm_rect.contains(pt) {
            return Some(SizeEditorHit::ConfirmBtn);
        }
        for fl in l.fields {
            if fl.box_rect.contains(pt) {
                return Some(SizeEditorHit::Field(fl.field));
            }
        }
        Some(SizeEditorHit::PanelBody)
    }
}

fn is_valid_field_text(field: SizeField, s: &str) -> bool {
    let max_len = if s.starts_with('-') { 6 } else { 5 };
    if s.len() > max_len {
        return false;
    }
    let mut chars = s.chars();
    if let Some(first) = chars.next() {
        if first == '-' {
            if !field.allows_negative() {
                return false;
            }
        } else if !first.is_ascii_digit() {
            return false;
        }
    }
    chars.all(|c| c.is_ascii_digit())
}

fn parse_two_ints(s: &str, seps: &[char]) -> Option<(i32, i32)> {
    let idx = s.find(|c| seps.contains(&c))?;
    let sep_len = s[idx..].chars().next()?.len_utf8();
    let left = s[..idx].trim();
    let right = s[idx + sep_len..].trim();
    let a = left.parse::<i32>().ok()?;
    let b = right.parse::<i32>().ok()?;
    Some((a, b))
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
        assert_eq!(ed.selection_range(), (0, 3));
        assert!(ed.push_char('8'));
        assert!(ed.push_char('0'));
        assert!(ed.push_char('0'));
        assert_eq!(ed.w_text, "800");
        assert!(!ed.has_selection());

        // Width 不接受负号
        assert!(!ed.push_char('-'));

        // Tab 切换到 Height 并步进 +10（自动保持全选）
        ed.cycle_focus(false);
        assert_eq!(ed.focus, SizeField::Height);
        assert_eq!(ed.selection_range(), (0, 3));
        assert!(ed.step_focused(10));
        assert_eq!(ed.h_text, "310");
        assert_eq!(ed.selection_range(), (0, 3));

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

    #[test]
    fn size_editor_supports_caret_navigation_selection_and_smart_paste() {
        let sel = PhysicalRect::new(100, 120, 400, 300);
        let mut ed = SizeEditorState::open(
            sel,
            PhysicalRect::new(100, 84, 86, 26),
            PhysicalRect::new(0, 0, 1920, 1080),
            1.0,
        );

        // 右键折叠全选至末尾，左键回退 1 位并 Shift+Left 选中中间字符
        assert!(ed.move_caret_right(false));
        assert_eq!(ed.selection_range(), (3, 3));
        assert!(ed.move_caret_left(false));
        assert!(ed.move_caret_left(true));
        assert_eq!(ed.copy_text(), "0");
        assert!(ed.push_char('5'));
        assert_eq!(ed.w_text, "450");

        // Home + Delete 删除首位
        assert!(ed.move_caret_home(false));
        assert!(ed.delete());
        assert_eq!(ed.w_text, "50");

        // Ctrl+A 全选并智能粘贴 `1920x1080`
        ed.select_all();
        assert_eq!(ed.copy_text(), "50");
        assert!(ed.paste_text("1920×1080"));
        assert_eq!(ed.w_text, "1920");
        assert_eq!(ed.h_text, "1080");
        assert_eq!(ed.selection_range(), (0, 4));
    }
}
