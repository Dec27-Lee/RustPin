//! 标注调色板弹窗状态机与色彩空间转换模块（参考 PixPin「选择颜色」面板）。
//!
//! 职责：
//! - 维护 HSVA 连续取色状态、原始颜色备份（供取消回滚）与目标色板槽位；
//! - 提供 RGB <-> HSV 精确互转以及 Hex / RGB / HSV / 百分比透明度双向解析与格式化；
//! - 计算 DPI 自适应的面板各区域几何布局、命中测试、拖拽更新与键盘输入编辑；
//! - 保持与 Win32 窗口和软件光栅化完全解耦，便于单元测试覆盖。

use rustpin_core::{PhysicalPoint, PhysicalRect, Rgba};

/// 调色板底部数值输入框支持的色彩表示格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PickerColorFormat {
    Hex,
    Rgb,
    Hsv,
}

impl PickerColorFormat {
    pub const ALL: [Self; 3] = [Self::Hex, Self::Rgb, Self::Hsv];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Hex => "Hex",
            Self::Rgb => "RGB",
            Self::Hsv => "HSV",
        }
    }
}

/// 调色板当前获得键盘焦点的文本输入区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PickerFocus {
    None,
    ColorInput,
    AlphaInput,
}

/// 调色板命中区域枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PickerHit {
    TitleBar,
    CloseBtn,
    SvBox,
    EyedropperBtn,
    HueTrack,
    AlphaTrack,
    FormatBtn,
    FormatMenuItem(PickerColorFormat),
    ColorInput,
    AlphaInput,
    ConfirmBtn,
    CancelBtn,
    PanelBody,
}

/// 调色板各子控件在全局物理坐标系下的完整布局。
#[derive(Debug, Clone)]
pub struct ColorPickerLayout {
    pub panel_rect: PhysicalRect,
    pub header_rect: PhysicalRect,
    pub icon_rect: PhysicalRect,
    pub title_rect: PhysicalRect,
    pub close_rect: PhysicalRect,
    pub sv_rect: PhysicalRect,
    pub eyedropper_rect: PhysicalRect,
    pub hue_track_rect: PhysicalRect,
    pub alpha_track_rect: PhysicalRect,
    pub format_btn_rect: PhysicalRect,
    pub format_menu_rect: Option<PhysicalRect>,
    pub format_menu_items: [(PickerColorFormat, PhysicalRect); 3],
    pub input_group_rect: PhysicalRect,
    pub color_input_rect: PhysicalRect,
    pub alpha_input_rect: PhysicalRect,
    pub input_divider_x: i32,
    pub bottom_divider_y: i32,
    pub confirm_rect: PhysicalRect,
    pub cancel_rect: PhysicalRect,
}

/// 调色板交互状态机。
#[derive(Debug, Clone)]
pub struct ColorPickerState {
    /// 打开时若点击的是 6 个快捷色块之一，则记录其索引，确认时同步更新该色块。
    pub target_swatch: Option<usize>,
    /// 打开前的原始颜色，点击「取消」/「×」/ Esc / 右键时恢复。
    pub original_color: Rgba,
    /// 色相 `[0.0, 360.0)`。
    pub hue: f32,
    /// 饱和度 `[0.0, 1.0]`。
    pub sat: f32,
    /// 明度 `[0.0, 1.0]`。
    pub val: f32,
    /// 不透明度 `0..=255`。
    pub alpha: u8,
    pub format: PickerColorFormat,
    pub format_menu_open: bool,
    pub focus: PickerFocus,
    pub color_text: String,
    pub alpha_text: String,
    /// 输入框处于全选态时，下一次字符输入直接替换全部文本。
    pub select_all_pending: bool,
    /// 是否正在使用屏幕吸管从冻结画面取色。
    pub eyedropper_active: bool,
    /// 面板左上角在全局物理坐标系中的位置（支持拖动标题栏移动）。
    pub origin: PhysicalPoint,
    /// 创建时的显示器 DPI 缩放因子。
    pub scale: f32,
    pub hovered: Option<PickerHit>,
}

impl ColorPickerState {
    /// 按初始颜色、目标色块与触发锚点创建调色板，并自动将其停靠在显示器边界内。
    pub fn open(
        initial: Rgba,
        target_swatch: Option<usize>,
        anchor_rect: PhysicalRect,
        monitor_bounds: PhysicalRect,
        scale: f32,
    ) -> Self {
        let scale = scale.clamp(1.0, 3.0);
        let (pw, ph) = panel_dimensions(scale);
        let gap = (8.0 * scale).round() as i32;
        let margin = (10.0 * scale).round() as i32;

        let desired_x = anchor_rect.x + anchor_rect.width as i32 / 2 - pw / 2;
        let x = desired_x.clamp(
            monitor_bounds.x + margin,
            (monitor_bounds.right() - pw - margin).max(monitor_bounds.x + margin),
        );
        // 优先放在样式条下方或上方不遮挡样式条的位置；空间不足时在显示器内居中夹紧。
        let y = if anchor_rect.bottom() + gap + ph + margin <= monitor_bounds.bottom() {
            anchor_rect.bottom() + gap
        } else if anchor_rect.y - gap - ph >= monitor_bounds.y + margin {
            anchor_rect.y - gap - ph
        } else {
            (monitor_bounds.y + (monitor_bounds.height as i32 - ph) / 2).clamp(
                monitor_bounds.y + margin,
                (monitor_bounds.bottom() - ph - margin).max(monitor_bounds.y + margin),
            )
        };

        let (hue, sat, val) = rgba_to_hsv(initial);
        let mut state = Self {
            target_swatch,
            original_color: initial,
            hue,
            sat,
            val,
            alpha: initial.a,
            format: PickerColorFormat::Hex,
            format_menu_open: false,
            focus: PickerFocus::None,
            color_text: String::new(),
            alpha_text: String::new(),
            select_all_pending: false,
            eyedropper_active: false,
            origin: PhysicalPoint::new(x, y),
            scale,
            hovered: None,
        };
        state.sync_text_from_hsva();
        state
    }

    pub fn current_rgba(&self) -> Rgba {
        hsv_to_rgba(self.hue, self.sat, self.val, self.alpha)
    }

    pub fn current_opaque_rgb(&self) -> Rgba {
        hsv_to_rgba(self.hue, self.sat, self.val, 255)
    }

    pub fn alpha_percent(&self) -> u32 {
        ((self.alpha as f32 / 255.0) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u32
    }

    pub fn set_alpha_percent(&mut self, pct: u32) {
        let clamped = pct.min(100);
        self.alpha = ((clamped as f32 / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8;
        self.sync_text_from_hsva();
    }

    /// 用吸管或外部 RGB 颜色更新当前选色（若原透明度为 0 则自动恢复 100%，避免取色不可见）。
    pub fn set_sampled_rgb(&mut self, c: Rgba) {
        let (h, s, v) = rgba_to_hsv(c);
        if s > 0.001 && v > 0.001 {
            self.hue = h;
        }
        self.sat = s;
        self.val = v;
        if self.alpha == 0 {
            self.alpha = 255;
        }
        self.eyedropper_active = false;
        self.focus = PickerFocus::None;
        self.select_all_pending = false;
        self.sync_text_from_hsva();
    }

    pub fn sync_text_from_hsva(&mut self) {
        let c = self.current_rgba();
        self.color_text = match self.format {
            PickerColorFormat::Hex => format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b),
            PickerColorFormat::Rgb => format!("{}, {}, {}", c.r, c.g, c.b),
            PickerColorFormat::Hsv => format!(
                "{}, {}%, {}%",
                self.hue.round() as i32 % 360,
                (self.sat * 100.0).round() as u32,
                (self.val * 100.0).round() as u32
            ),
        };
        self.alpha_text = format!("{}%", self.alpha_percent());
    }

    pub fn set_format(&mut self, format: PickerColorFormat) {
        self.format = format;
        self.format_menu_open = false;
        self.focus = PickerFocus::None;
        self.select_all_pending = false;
        self.sync_text_from_hsva();
    }

    pub fn focus_input(&mut self, focus: PickerFocus) {
        if self.focus != focus {
            self.commit_text_inputs();
        }
        self.focus = focus;
        self.format_menu_open = false;
        self.select_all_pending = focus != PickerFocus::None;
    }

    pub fn blur_inputs(&mut self) {
        if self.focus != PickerFocus::None {
            self.commit_text_inputs();
            self.focus = PickerFocus::None;
            self.select_all_pending = false;
        }
    }

    pub fn select_all_focused(&mut self) {
        if self.focus != PickerFocus::None {
            self.select_all_pending = true;
        }
    }

    /// 将当前文本输入框内容规范化回写（若用户输入的文本非法，则恢复当前有效值）。
    pub fn commit_text_inputs(&mut self) {
        match self.focus {
            PickerFocus::ColorInput => {
                let _ = self.try_apply_color_text();
                self.sync_text_from_hsva();
            }
            PickerFocus::AlphaInput => {
                let _ = self.try_apply_alpha_text();
                self.sync_text_from_hsva();
            }
            PickerFocus::None => {}
        }
    }

    /// 处理字符输入（返回是否有变化）。
    pub fn push_char(&mut self, ch: char) -> bool {
        if self.focus == PickerFocus::None || ch.is_control() {
            return false;
        }
        match self.focus {
            PickerFocus::ColorInput => {
                let allowed = match self.format {
                    PickerColorFormat::Hex => ch == '#' || ch.is_ascii_hexdigit(),
                    PickerColorFormat::Rgb => ch.is_ascii_digit() || ch == ',' || ch == ' ',
                    PickerColorFormat::Hsv => {
                        ch.is_ascii_digit() || ch == ',' || ch == ' ' || ch == '%'
                    }
                };
                if !allowed {
                    return false;
                }
                if self.select_all_pending {
                    self.color_text.clear();
                    self.select_all_pending = false;
                }
                if self.color_text.len() >= 20 {
                    return false;
                }
                self.color_text.push(ch);
                let _ = self.try_apply_color_text();
                true
            }
            PickerFocus::AlphaInput => {
                if !ch.is_ascii_digit() && ch != '%' {
                    return false;
                }
                if self.select_all_pending {
                    self.alpha_text.clear();
                    self.select_all_pending = false;
                }
                if self.alpha_text.len() >= 5 {
                    return false;
                }
                self.alpha_text.push(ch);
                let _ = self.try_apply_alpha_text();
                true
            }
            PickerFocus::None => false,
        }
    }

    pub fn backspace(&mut self) -> bool {
        match self.focus {
            PickerFocus::ColorInput => {
                if self.select_all_pending {
                    self.color_text.clear();
                    self.select_all_pending = false;
                    return true;
                }
                let changed = self.color_text.pop().is_some();
                if changed {
                    let _ = self.try_apply_color_text();
                }
                changed
            }
            PickerFocus::AlphaInput => {
                if self.select_all_pending {
                    self.alpha_text.clear();
                    self.select_all_pending = false;
                    return true;
                }
                let changed = self.alpha_text.pop().is_some();
                if changed {
                    let _ = self.try_apply_alpha_text();
                }
                changed
            }
            PickerFocus::None => false,
        }
    }

    /// 支持 Ctrl+V 粘贴颜色文本（自动识别 `#RRGGBB` / `#RRGGBBAA` / `rgb(...)` / `r, g, b` / 透明度百分比）。
    pub fn paste_text(&mut self, text: &str) -> bool {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return false;
        }
        match self.focus {
            PickerFocus::AlphaInput => {
                self.alpha_text = trimmed.chars().take(5).collect();
                self.select_all_pending = false;
                let applied = self.try_apply_alpha_text();
                if applied {
                    self.sync_text_from_hsva();
                }
                applied
            }
            PickerFocus::ColorInput | PickerFocus::None => {
                if let Some((r, g, b, opt_a)) = parse_any_color_string(trimmed) {
                    let (h, s, v) = rgba_to_hsv(Rgba::new(r, g, b, 255));
                    if s > 0.001 && v > 0.001 {
                        self.hue = h;
                    }
                    self.sat = s;
                    self.val = v;
                    if let Some(a) = opt_a {
                        self.alpha = a;
                    }
                    self.select_all_pending = false;
                    self.sync_text_from_hsva();
                    true
                } else if self.focus == PickerFocus::ColorInput {
                    self.color_text = trimmed.chars().take(20).collect();
                    self.select_all_pending = false;
                    self.try_apply_color_text()
                } else {
                    false
                }
            }
        }
    }

    fn try_apply_color_text(&mut self) -> bool {
        let raw = self.color_text.trim();
        match self.format {
            PickerColorFormat::Hex => {
                if let Some((r, g, b, opt_a)) = parse_hex_color(raw) {
                    let (h, s, v) = rgba_to_hsv(Rgba::new(r, g, b, 255));
                    if s > 0.001 && v > 0.001 {
                        self.hue = h;
                    }
                    self.sat = s;
                    self.val = v;
                    if let Some(a) = opt_a {
                        self.alpha = a;
                        self.alpha_text = format!("{}%", self.alpha_percent());
                    }
                    return true;
                }
                false
            }
            PickerColorFormat::Rgb => {
                if let Some((r, g, b)) = parse_rgb_triplet(raw) {
                    let (h, s, v) = rgba_to_hsv(Rgba::new(r, g, b, 255));
                    if s > 0.001 && v > 0.001 {
                        self.hue = h;
                    }
                    self.sat = s;
                    self.val = v;
                    return true;
                }
                false
            }
            PickerColorFormat::Hsv => {
                if let Some((h, s, v)) = parse_hsv_triplet(raw) {
                    self.hue = h;
                    self.sat = s;
                    self.val = v;
                    return true;
                }
                false
            }
        }
    }

    fn try_apply_alpha_text(&mut self) -> bool {
        let cleaned = self.alpha_text.trim().trim_end_matches('%').trim();
        let Ok(pct) = cleaned.parse::<u32>() else {
            return false;
        };
        if pct > 100 {
            return false;
        }
        self.alpha = ((pct as f32 / 100.0) * 255.0).round().clamp(0.0, 255.0) as u8;
        true
    }

    /// 根据鼠标坐标更新二维饱和度/明度方格。
    pub fn update_sv_from_point(&mut self, pt: PhysicalPoint) {
        let layout = self.layout();
        let r = layout.sv_rect;
        let w = (r.width as f32 - 1.0).max(1.0);
        let h = (r.height as f32 - 1.0).max(1.0);
        self.sat = ((pt.x - r.x) as f32 / w).clamp(0.0, 1.0);
        self.val = (1.0 - (pt.y - r.y) as f32 / h).clamp(0.0, 1.0);
        self.focus = PickerFocus::None;
        self.select_all_pending = false;
        self.sync_text_from_hsva();
    }

    /// 根据鼠标水平坐标更新色相滑块（`0..360°`）。
    pub fn update_hue_from_x(&mut self, x: i32) {
        let layout = self.layout();
        let r = layout.hue_track_rect;
        let frac = ((x - r.x) as f32 / (r.width as f32 - 1.0).max(1.0)).clamp(0.0, 1.0);
        self.hue = (frac * 360.0).min(359.99);
        self.focus = PickerFocus::None;
        self.select_all_pending = false;
        self.sync_text_from_hsva();
    }

    /// 根据鼠标水平坐标更新透明度滑块（`0..255`）。
    pub fn update_alpha_from_x(&mut self, x: i32) {
        let layout = self.layout();
        let r = layout.alpha_track_rect;
        let frac = ((x - r.x) as f32 / (r.width as f32 - 1.0).max(1.0)).clamp(0.0, 1.0);
        self.alpha = (frac * 255.0).round().clamp(0.0, 255.0) as u8;
        self.focus = PickerFocus::None;
        self.select_all_pending = false;
        self.sync_text_from_hsva();
    }

    /// 拖动标题栏移动面板，并夹紧在虚拟桌面边界内。
    pub fn move_to(&mut self, next_origin: PhysicalPoint, desktop_bounds: PhysicalRect) {
        let (pw, ph) = panel_dimensions(self.scale);
        let nx = next_origin.x.clamp(
            desktop_bounds.x,
            (desktop_bounds.right() - pw).max(desktop_bounds.x),
        );
        let ny = next_origin.y.clamp(
            desktop_bounds.y,
            (desktop_bounds.bottom() - ph).max(desktop_bounds.y),
        );
        self.origin = PhysicalPoint::new(nx, ny);
    }

    /// 计算当前 DPI 缩放下调色板面板及全部子控件的物理像素布局。
    pub fn layout(&self) -> ColorPickerLayout {
        let s = self.scale;
        let (pw, ph) = panel_dimensions(s);
        let px = self.origin.x;
        let py = self.origin.y;
        let pad_x = (12.0 * s).round() as i32;
        let header_h = (38.0 * s).round() as i32;

        let panel_rect = PhysicalRect::new(px, py, pw as u32, ph as u32);
        let header_rect = PhysicalRect::new(px, py, pw as u32, header_h as u32);

        let icon_sz = (20.0 * s).round() as i32;
        let icon_rect = PhysicalRect::new(
            px + pad_x,
            py + (header_h - icon_sz) / 2,
            icon_sz as u32,
            icon_sz as u32,
        );
        let close_sz = (26.0 * s).round() as i32;
        let close_rect = PhysicalRect::new(
            px + pw - pad_x / 2 - close_sz,
            py + (header_h - close_sz) / 2,
            close_sz as u32,
            close_sz as u32,
        );
        let title_x = icon_rect.right() + (8.0 * s).round() as i32;
        let title_rect = PhysicalRect::new(
            title_x,
            py,
            (close_rect.x - title_x - (6.0 * s).round() as i32).max(40) as u32,
            header_h as u32,
        );

        let sv_y = header_rect.bottom() + (8.0 * s).round() as i32;
        let sv_w = pw - pad_x * 2;
        let sv_h = (234.0 * s).round() as i32;
        let sv_rect = PhysicalRect::new(px + pad_x, sv_y, sv_w as u32, sv_h as u32);

        let slider_row_y = sv_rect.bottom() + (16.0 * s).round() as i32;
        let eye_sz = (36.0 * s).round() as i32;
        let eyedropper_rect =
            PhysicalRect::new(px + pad_x, slider_row_y, eye_sz as u32, eye_sz as u32);

        let track_x = eyedropper_rect.right() + (16.0 * s).round() as i32;
        let track_w = (px + pw - pad_x - track_x - (4.0 * s).round() as i32).max(60);
        let track_h = (10.0 * s).round().max(8.0) as i32;
        let hue_track_rect = PhysicalRect::new(
            track_x,
            slider_row_y + (3.0 * s).round() as i32,
            track_w as u32,
            track_h as u32,
        );
        let alpha_track_rect = PhysicalRect::new(
            track_x,
            slider_row_y + eye_sz - track_h - (3.0 * s).round() as i32,
            track_w as u32,
            track_h as u32,
        );

        let input_row_y = eyedropper_rect.bottom() + (14.0 * s).round() as i32;
        let input_h = (32.0 * s).round() as i32;
        let fmt_w = (76.0 * s).round() as i32;
        let format_btn_rect =
            PhysicalRect::new(px + pad_x, input_row_y, fmt_w as u32, input_h as u32);

        let group_x = format_btn_rect.right() + (12.0 * s).round() as i32;
        let group_w = (px + pw - pad_x - group_x).max(110);
        let input_group_rect =
            PhysicalRect::new(group_x, input_row_y, group_w as u32, input_h as u32);
        let alpha_w = (group_w as f32 * 0.36).round().max(52.0 * s) as i32;
        let color_w = (group_w - alpha_w).max(56);
        let input_divider_x = group_x + color_w;
        let color_input_rect =
            PhysicalRect::new(group_x, input_row_y, color_w as u32, input_h as u32);
        let alpha_input_rect = PhysicalRect::new(
            input_divider_x,
            input_row_y,
            (group_x + group_w - input_divider_x).max(32) as u32,
            input_h as u32,
        );

        let menu_item_h = (28.0 * s).round() as i32;
        let menu_pad = (4.0 * s).round() as i32;
        let menu_h = menu_item_h * 3 + menu_pad * 2;
        let menu_y = format_btn_rect.y - menu_h - (4.0 * s).round() as i32;
        let menu_rect = PhysicalRect::new(
            format_btn_rect.x,
            menu_y,
            format_btn_rect.width,
            menu_h as u32,
        );
        let mut format_menu_items = [(PickerColorFormat::Hex, PhysicalRect::default()); 3];
        for (i, &fmt) in PickerColorFormat::ALL.iter().enumerate() {
            format_menu_items[i] = (
                fmt,
                PhysicalRect::new(
                    menu_rect.x + menu_pad,
                    menu_rect.y + menu_pad + i as i32 * menu_item_h,
                    (menu_rect.width as i32 - menu_pad * 2).max(20) as u32,
                    menu_item_h as u32,
                ),
            );
        }

        let bottom_divider_y = input_group_rect.bottom() + (12.0 * s).round() as i32;
        let btn_y = bottom_divider_y + (11.0 * s).round() as i32;
        let btn_h = (32.0 * s).round() as i32;
        let btn_w = (72.0 * s).round() as i32;
        let btn_gap = (8.0 * s).round() as i32;
        let cancel_rect =
            PhysicalRect::new(px + pw - pad_x - btn_w, btn_y, btn_w as u32, btn_h as u32);
        let confirm_rect = PhysicalRect::new(
            cancel_rect.x - btn_gap - btn_w,
            btn_y,
            btn_w as u32,
            btn_h as u32,
        );

        ColorPickerLayout {
            panel_rect,
            header_rect,
            icon_rect,
            title_rect,
            close_rect,
            sv_rect,
            eyedropper_rect,
            hue_track_rect,
            alpha_track_rect,
            format_btn_rect,
            format_menu_rect: self.format_menu_open.then_some(menu_rect),
            format_menu_items,
            input_group_rect,
            color_input_rect,
            alpha_input_rect,
            input_divider_x,
            bottom_divider_y,
            confirm_rect,
            cancel_rect,
        }
    }

    /// 命中检测当前鼠标在调色板上的交互区域。
    pub fn hit_test(&self, pt: PhysicalPoint) -> Option<PickerHit> {
        let l = self.layout();
        if self.format_menu_open {
            for (fmt, r) in l.format_menu_items {
                if r.contains(pt) {
                    return Some(PickerHit::FormatMenuItem(fmt));
                }
            }
            if l.format_menu_rect.is_some_and(|r| r.contains(pt)) {
                return Some(PickerHit::FormatBtn);
            }
        }
        if !l.panel_rect.contains(pt) {
            return None;
        }
        if l.close_rect.contains(pt) {
            return Some(PickerHit::CloseBtn);
        }
        if l.header_rect.contains(pt) {
            return Some(PickerHit::TitleBar);
        }
        if l.sv_rect.contains(pt) {
            return Some(PickerHit::SvBox);
        }
        if l.eyedropper_rect.contains(pt) {
            return Some(PickerHit::EyedropperBtn);
        }
        let pad = (6.0 * self.scale).round() as i32;
        let hue_hit = PhysicalRect::new(
            l.hue_track_rect.x - pad,
            l.hue_track_rect.y - pad,
            l.hue_track_rect.width + (pad * 2) as u32,
            l.hue_track_rect.height + (pad * 2) as u32,
        );
        if hue_hit.contains(pt) {
            return Some(PickerHit::HueTrack);
        }
        let alpha_hit = PhysicalRect::new(
            l.alpha_track_rect.x - pad,
            l.alpha_track_rect.y - pad,
            l.alpha_track_rect.width + (pad * 2) as u32,
            l.alpha_track_rect.height + (pad * 2) as u32,
        );
        if alpha_hit.contains(pt) {
            return Some(PickerHit::AlphaTrack);
        }
        if l.format_btn_rect.contains(pt) {
            return Some(PickerHit::FormatBtn);
        }
        if l.color_input_rect.contains(pt) {
            return Some(PickerHit::ColorInput);
        }
        if l.alpha_input_rect.contains(pt) {
            return Some(PickerHit::AlphaInput);
        }
        if l.confirm_rect.contains(pt) {
            return Some(PickerHit::ConfirmBtn);
        }
        if l.cancel_rect.contains(pt) {
            return Some(PickerHit::CancelBtn);
        }
        Some(PickerHit::PanelBody)
    }
}

pub fn panel_dimensions(scale: f32) -> (i32, i32) {
    let s = scale.clamp(1.0, 3.0);
    let w = (292.0 * s).round() as i32;
    let h = (38.0 + 8.0 + 234.0 + 16.0 + 36.0 + 14.0 + 32.0 + 12.0 + 11.0 + 32.0 + 13.0) * s;
    (w, h.round() as i32)
}

/// 将 RGB 转换为 HSV（`h: [0, 360)`, `s: [0, 1]`, `v: [0, 1]`）。
pub fn rgba_to_hsv(c: Rgba) -> (f32, f32, f32) {
    let r = c.r as f32 / 255.0;
    let g = c.g as f32 / 255.0;
    let b = c.b as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;

    let h = if delta <= 1e-6 {
        0.0
    } else if (max - r).abs() <= 1e-6 {
        60.0 * (((g - b) / delta).rem_euclid(6.0))
    } else if (max - g).abs() <= 1e-6 {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };
    let s = if max <= 1e-6 { 0.0 } else { delta / max };
    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), max.clamp(0.0, 1.0))
}

/// 将 HSVA（`h_deg: 0..360`, `s: 0..1`, `v: 0..1`, `alpha: 0..255`）转换为 `Rgba`。
pub fn hsv_to_rgba(h_deg: f32, s: f32, v: f32, alpha: u8) -> Rgba {
    let h6 = (h_deg.rem_euclid(360.0)) / 60.0;
    let c = v.clamp(0.0, 1.0) * s.clamp(0.0, 1.0);
    let x = c * (1.0 - (h6 % 2.0 - 1.0).abs());
    let m = v.clamp(0.0, 1.0) - c;
    let (r, g, b) = match h6 as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Rgba::new(
        ((r + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        alpha,
    )
}

fn parse_hex_color(raw: &str) -> Option<(u8, u8, u8, Option<u8>)> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some((r, g, b, None))
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((r, g, b, None))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some((r, g, b, Some(a)))
        }
        _ => None,
    }
}

fn parse_rgb_triplet(raw: &str) -> Option<(u8, u8, u8)> {
    let inner = raw
        .trim()
        .strip_prefix("rgb(")
        .or_else(|| raw.trim().strip_prefix("RGB("))
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(raw.trim());
    let nums: Vec<u8> = inner
        .split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u8>().ok())
        .collect::<Option<Vec<_>>>()?;
    if nums.len() == 3 {
        Some((nums[0], nums[1], nums[2]))
    } else {
        None
    }
}

fn parse_hsv_triplet(raw: &str) -> Option<(f32, f32, f32)> {
    let parts: Vec<&str> = raw
        .trim()
        .split([',', ' '])
        .map(|s| s.trim().trim_end_matches(['%', '°']))
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() != 3 {
        return None;
    }
    let h = parts[0].parse::<f32>().ok()?;
    let s = parts[1].parse::<f32>().ok()?;
    let v = parts[2].parse::<f32>().ok()?;
    if !(0.0..=360.0).contains(&h) || !(0.0..=100.0).contains(&s) || !(0.0..=100.0).contains(&v) {
        return None;
    }
    Some((h.rem_euclid(360.0), s / 100.0, v / 100.0))
}

fn parse_any_color_string(raw: &str) -> Option<(u8, u8, u8, Option<u8>)> {
    if let Some(hex) = parse_hex_color(raw) {
        return Some(hex);
    }
    if let Some((r, g, b)) = parse_rgb_triplet(raw) {
        return Some((r, g, b, None));
    }
    if let Some((h, s, v)) = parse_hsv_triplet(raw) {
        let c = hsv_to_rgba(h, s, v, 255);
        return Some((c.r, c.g, c.b, None));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_hsv_roundtrip_accuracy() {
        let samples = [
            Rgba::new(0xD8, 0x4A, 0x2F, 0xFF),
            Rgba {
                a: 0xC0,
                ..crate::theme::ACCENT
            },
            Rgba::new(0x68, 0xAD, 0x64, 0x80),
            Rgba::new(0x1F, 0x23, 0x29, 0xFF),
            Rgba::new(0xFF, 0xFF, 0xFF, 0xFF),
            Rgba::new(0x00, 0x00, 0x00, 0xFF),
        ];
        for c in samples {
            let (h, s, v) = rgba_to_hsv(c);
            let back = hsv_to_rgba(h, s, v, c.a);
            assert!(
                (back.r as i32 - c.r as i32).abs() <= 1
                    && (back.g as i32 - c.g as i32).abs() <= 1
                    && (back.b as i32 - c.b as i32).abs() <= 1
                    && back.a == c.a,
                "roundtrip mismatch: {c:?} -> ({h}, {s}, {v}) -> {back:?}"
            );
        }
    }

    #[test]
    fn picker_hex_rgb_alpha_editing_and_sliders() {
        let mut picker = ColorPickerState::open(
            Rgba::new(0xD8, 0x4A, 0x2F, 0xFF),
            Some(0),
            PhysicalRect::new(400, 500, 30, 30),
            PhysicalRect::new(0, 0, 1920, 1080),
            1.0,
        );
        assert_eq!(picker.color_text, "#d84a2f");
        assert_eq!(picker.alpha_text, "100%");

        // 粘贴 Hex 颜色
        picker.focus_input(PickerFocus::ColorInput);
        assert!(picker.paste_text("#12ab34"));
        assert_eq!(picker.current_rgba(), Rgba::new(0x12, 0xAB, 0x34, 0xFF));

        // 切换到 RGB 并输入
        picker.set_format(PickerColorFormat::Rgb);
        assert_eq!(picker.color_text, "18, 171, 52");
        picker.focus_input(PickerFocus::AlphaInput);
        for ch in "50".chars() {
            assert!(picker.push_char(ch));
        }
        assert_eq!(picker.alpha_percent(), 50);

        // 拖动 SV 到右上角纯色
        let l = picker.layout();
        picker.update_sv_from_point(PhysicalPoint::new(l.sv_rect.right() - 1, l.sv_rect.y));
        assert!((picker.sat - 1.0).abs() < 0.02);
        assert!((picker.val - 1.0).abs() < 0.02);
    }
}
