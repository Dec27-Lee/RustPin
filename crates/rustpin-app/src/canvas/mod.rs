//! 矢量标注画布状态机模块。
//!
//! 职责划分：
//! - mod.rs：定义全部标注图元与样式枚举、画布编辑状态（形状/画笔/箭头/折线/文本/水印/序号/马赛克/橡皮擦）、
//!   撤销/重做栈以及供增量渲染使用的内容指纹；
//! - [draw]：负责所有矢量几何、虚线相位、高斯模糊/马赛克、DirectWrite 文字描边及双线性旋转水印的软件光栅化。

mod d2d;
mod draw;

pub use d2d::release_d2d_cache;
pub use draw::{
    dist_to_quad_bezier, quad_bezier_midpoint, quad_control_from_midpoint, snap_45_degrees,
};

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rustpin_core::{CapturedFrame, PhysicalPoint, PhysicalRect, Rgba};

use self::draw::{
    dist_to_segment, draw_annotation, draw_styled_segment, draw_text_label, quad_bezier_bounds,
    to_alpha, to_chinese, to_roman,
};
const DEFAULT_COLOR: Rgba = Rgba::new(0xD9, 0x4B, 0x38, 0xFF);
const DEFAULT_WATERMARK_COLOR: Rgba = Rgba::new(0x88, 0x90, 0x9E, 0xFF);
pub(super) const WHITE: Rgba = Rgba::new(0xFF, 0xFF, 0xFF, 0xFF);

pub const COLOR_PALETTE: [Rgba; 6] = [
    Rgba::new(0xD9, 0x4B, 0x38, 0xFF),
    Rgba::new(0xE5, 0xC1, 0x58, 0xFF),
    Rgba::new(0x68, 0xAD, 0x64, 0xFF),
    Rgba::new(0x5D, 0x92, 0xE8, 0xFF),
    Rgba::new(0x1F, 0x23, 0x29, 0xFF),
    Rgba::new(0xFF, 0xFF, 0xFF, 0xFF),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Shape,
    Pen,
    Arrow,
    Polyline,
    Text,
    Watermark,
    Step,
    Mosaic,
    Eraser,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeKind {
    Rect,
    Ellipse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokeMode {
    Rect,
    Brush,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MosaicEffect {
    Pixelate,
    Blur,
}

impl MosaicEffect {
    pub const ALL: [Self; 2] = [Self::Pixelate, Self::Blur];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pixelate => "马赛克",
            Self::Blur => "高斯模糊",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineStyle {
    Solid,
    Dash,
    Dot,
    DashDot,
    DashDotDot,
}

impl LineStyle {
    pub const ALL: [Self; 5] = [
        Self::Solid,
        Self::Dash,
        Self::Dot,
        Self::DashDot,
        Self::DashDotDot,
    ];

    /// 返回按线宽归一化的虚线周期模式（偶数位实、奇数位空）。
    pub fn pattern(self) -> &'static [f32] {
        match self {
            Self::Solid => &[],
            Self::Dash => &[3.6, 2.2],
            Self::Dot => &[1.1, 1.9],
            Self::DashDot => &[3.6, 1.8, 1.1, 1.8],
            Self::DashDotDot => &[3.6, 1.6, 1.1, 1.6, 1.1, 1.6],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrowStyle {
    OpenSingle,
    OpenDouble,
    FilledSingle,
    FilledDouble,
    Tapered,
    Dimension,
    DimensionArrow,
}

impl ArrowStyle {
    pub const ALL: [Self; 7] = [
        Self::OpenSingle,
        Self::OpenDouble,
        Self::FilledSingle,
        Self::FilledDouble,
        Self::Tapered,
        Self::Dimension,
        Self::DimensionArrow,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepFormat {
    Arabic,
    Roman,
    LowerAlpha,
    UpperAlpha,
    Chinese,
}

impl StepFormat {
    pub const ALL: [Self; 5] = [
        Self::Arabic,
        Self::Roman,
        Self::LowerAlpha,
        Self::UpperAlpha,
        Self::Chinese,
    ];

    pub const fn preview_label(self) -> &'static str {
        match self {
            Self::Arabic => "1.2.3",
            Self::Roman => "I.II.III",
            Self::LowerAlpha => "a.b.c",
            Self::UpperAlpha => "A.B.C",
            Self::Chinese => "一.二.",
        }
    }

    pub fn format_value(self, n: u32) -> String {
        let n = n.max(1);
        match self {
            Self::Arabic => n.to_string(),
            Self::Roman => to_roman(n),
            Self::LowerAlpha => to_alpha(n, b'a'),
            Self::UpperAlpha => to_alpha(n, b'A'),
            Self::Chinese => to_chinese(n),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TextEdit {
    pub anchor: PhysicalPoint,
    pub pos: PhysicalPoint,
    pub text: String,
    pub color: Rgba,
    pub font_size: u32,
    pub bold: bool,
    pub italic: bool,
    pub outline: bool,
}

fn compute_text_edit_pos(
    anchor: PhysicalPoint,
    font_size: u32,
    bold: bool,
    italic: bool,
) -> PhysicalPoint {
    let (ox, oy) = crate::text::measure_text_caret_offset(font_size as i32, bold, italic);
    PhysicalPoint::new(anchor.x - ox, anchor.y - oy)
}

#[derive(Debug, Clone)]
pub struct PolylineDraft {
    pub points: Vec<PhysicalPoint>,
    pub preview: PhysicalPoint,
    pub color: Rgba,
    pub thickness: f32,
    pub line_style: LineStyle,
    pub dragging_segment: bool,
    pub drag_start: PhysicalPoint,
}

#[derive(Debug, Clone)]
pub enum Annotation {
    Shape {
        kind: ShapeKind,
        rect: PhysicalRect,
        color: Rgba,
        thickness: f32,
        line_style: LineStyle,
        filled: bool,
        corner_radius: f32,
    },
    Arrow {
        start: PhysicalPoint,
        end: PhysicalPoint,
        control: Option<PhysicalPoint>,
        color: Rgba,
        thickness: f32,
        style: ArrowStyle,
    },
    Polyline {
        points: Vec<PhysicalPoint>,
        /// 与每条相邻线段一一对应的二次贝塞尔控制点（`None` 表示笔直直线，`Some` 表示拖拽弯曲后的平滑曲线）。
        controls: Vec<Option<PhysicalPoint>>,
        color: Rgba,
        thickness: f32,
        line_style: LineStyle,
    },
    Pen {
        points: Vec<PhysicalPoint>,
        color: Rgba,
        thickness: f32,
        line_style: LineStyle,
    },
    Text {
        pos: PhysicalPoint,
        text: String,
        color: Rgba,
        font_size: u32,
        bold: bool,
        italic: bool,
        outline: bool,
    },
    Step {
        center: PhysicalPoint,
        number: u32,
        format: StepFormat,
        color: Rgba,
        size: u32,
    },
    Mosaic {
        mode: StrokeMode,
        rect: PhysicalRect,
        points: Vec<PhysicalPoint>,
        brush_radius: f32,
        effect: MosaicEffect,
        strength: u32,
    },
    Watermark {
        text: String,
        color: Rgba,
        font_size: u32,
        opacity: u8,
        angle_deg: i32,
        spacing: u32,
        offset_x: i32,
        offset_y: i32,
    },
}

impl Annotation {
    fn hit_test(&self, pt: PhysicalPoint, radius: f32) -> bool {
        let pad = radius.round().max(8.0) as i32;
        match self {
            Self::Shape { rect, .. } => {
                pt.x >= rect.x - pad
                    && pt.x <= rect.right() + pad
                    && pt.y >= rect.y - pad
                    && pt.y <= rect.bottom() + pad
            }
            Self::Mosaic {
                mode,
                rect,
                points,
                brush_radius,
                ..
            } => match mode {
                StrokeMode::Rect => {
                    pt.x >= rect.x - pad
                        && pt.x <= rect.right() + pad
                        && pt.y >= rect.y - pad
                        && pt.y <= rect.bottom() + pad
                }
                StrokeMode::Brush => points.iter().any(|p| {
                    let dx = (pt.x - p.x) as f32;
                    let dy = (pt.y - p.y) as f32;
                    let lim = brush_radius + radius;
                    dx * dx + dy * dy <= lim * lim
                }),
            },
            Self::Arrow {
                start,
                end,
                control,
                ..
            } => dist_to_quad_bezier(pt, *start, *control, *end) <= radius.max(10.0),
            Self::Polyline {
                points, controls, ..
            } => points.windows(2).enumerate().any(|(idx, w)| {
                let ctrl = controls.get(idx).copied().flatten();
                dist_to_quad_bezier(pt, w[0], ctrl, w[1]) <= radius.max(10.0)
            }),
            Self::Pen { points, .. } => points
                .windows(2)
                .any(|w| dist_to_segment(pt, w[0], w[1]) <= radius.max(10.0)),
            Self::Text {
                pos,
                text,
                font_size,
                ..
            } => {
                let w = ((text.chars().count().max(1) as f32) * (*font_size as f32 * 0.85)) as i32;
                let h = (*font_size as f32 * 1.4) as i32;
                pt.x >= pos.x - pad
                    && pt.x <= pos.x + w + pad
                    && pt.y >= pos.y - pad
                    && pt.y <= pos.y + h + pad
            }
            Self::Step { center, size, .. } => {
                let r = *size as f32 * 0.5 + radius.max(6.0);
                let dx = (pt.x - center.x) as f32;
                let dy = (pt.y - center.y) as f32;
                dx * dx + dy * dy <= r * r
            }
            Self::Watermark { .. } => false,
        }
    }

    fn intersects_rect(&self, area: PhysicalRect) -> bool {
        match self {
            Self::Shape { rect, .. } => rect.intersect(&area).is_some(),
            Self::Mosaic {
                mode, rect, points, ..
            } => match mode {
                StrokeMode::Rect => rect.intersect(&area).is_some(),
                StrokeMode::Brush => points.iter().any(|&p| area.contains(p)),
            },
            Self::Arrow {
                start,
                end,
                control,
                ..
            } => quad_bezier_bounds(*start, *control, *end)
                .intersect(&area)
                .is_some(),
            Self::Polyline {
                points, controls, ..
            } => {
                points.windows(2).enumerate().any(|(idx, w)| {
                    let ctrl = controls.get(idx).copied().flatten();
                    quad_bezier_bounds(w[0], ctrl, w[1])
                        .intersect(&area)
                        .is_some()
                }) || points.iter().any(|&p| area.contains(p))
            }
            Self::Pen { points, .. } => points.iter().any(|&p| area.contains(p)),
            Self::Text { pos, .. } => area.contains(*pos),
            Self::Step { center, size, .. } => {
                let r = (*size / 2) as i32;
                PhysicalRect::new(center.x - r, center.y - r, *size, *size)
                    .intersect(&area)
                    .is_some()
            }
            Self::Watermark { .. } => false,
        }
    }
}

pub struct AnnotationCanvas {
    pub items: Vec<Annotation>,
    pub redo_stack: Vec<Annotation>,
    pub active_tool: Option<ToolKind>,
    pub draft: Option<Annotation>,
    pub polyline_draft: Option<PolylineDraft>,
    pub editing_text: Option<TextEdit>,
    pub editing_watermark: bool,
    pub eraser_rect: Option<PhysicalRect>,
    pub palette: [Rgba; 6],
    pub color: Rgba,
    pub thickness: f32,
    pub shape_kind: ShapeKind,
    pub shape_filled: bool,
    pub shape_corner_radius: u32,
    pub line_style: LineStyle,
    pub arrow_style: ArrowStyle,
    pub text_size: u32,
    pub text_bold: bool,
    pub text_italic: bool,
    pub text_outline: bool,
    pub watermark_text: String,
    pub watermark_color: Rgba,
    pub watermark_size: u32,
    pub watermark_opacity: u8,
    pub watermark_angle: i32,
    pub watermark_spacing: u32,
    pub step_format: StepFormat,
    pub step_size: u32,
    pub next_step: u32,
    pub mosaic_mode: StrokeMode,
    pub mosaic_effect: MosaicEffect,
    pub mosaic_strength: u32,
    pub mosaic_brush_size: u32,
    pub eraser_mode: StrokeMode,
    pub eraser_size: u32,
    last_drawn_index: Option<usize>,
}

impl Default for AnnotationCanvas {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            redo_stack: Vec::new(),
            active_tool: None,
            draft: None,
            polyline_draft: None,
            editing_text: None,
            editing_watermark: false,
            eraser_rect: None,
            palette: COLOR_PALETTE,
            color: DEFAULT_COLOR,
            thickness: 6.0,
            shape_kind: ShapeKind::Rect,
            shape_filled: false,
            shape_corner_radius: 0,
            line_style: LineStyle::Solid,
            arrow_style: ArrowStyle::OpenSingle,
            text_size: 50,
            text_bold: true,
            text_italic: false,
            text_outline: true,
            watermark_text: "仅供内部使用".into(),
            watermark_color: DEFAULT_WATERMARK_COLOR,
            watermark_size: 24,
            watermark_opacity: 28,
            watermark_angle: -30,
            watermark_spacing: 90,
            step_format: StepFormat::Arabic,
            step_size: 36,
            next_step: 1,
            mosaic_mode: StrokeMode::Rect,
            mosaic_effect: MosaicEffect::Pixelate,
            mosaic_strength: 14,
            mosaic_brush_size: 24,
            eraser_mode: StrokeMode::Brush,
            eraser_size: 16,
            last_drawn_index: None,
        }
    }
}

impl AnnotationCanvas {
    pub fn is_editing_text(&self) -> bool {
        self.editing_text.is_some() || self.editing_watermark
    }

    /// 激活水印工具时若尚无水印则立即创建一条全选区斜铺水印，做到即点即见。
    pub fn ensure_watermark(&mut self) {
        if self
            .items
            .iter()
            .any(|item| matches!(item, Annotation::Watermark { .. }))
        {
            return;
        }
        self.redo_stack.clear();
        self.items.push(Annotation::Watermark {
            text: self.watermark_text.clone(),
            color: self.watermark_color,
            font_size: self.watermark_size,
            opacity: self.watermark_opacity,
            angle_deg: self.watermark_angle,
            spacing: self.watermark_spacing,
            offset_x: 0,
            offset_y: 0,
        });
    }

    fn sync_active_watermark(&mut self) {
        if let Some(Annotation::Watermark {
            text,
            color,
            font_size,
            opacity,
            angle_deg,
            spacing,
            ..
        }) = self
            .items
            .iter_mut()
            .rev()
            .find(|item| matches!(item, Annotation::Watermark { .. }))
        {
            *text = self.watermark_text.clone();
            *color = self.watermark_color;
            *font_size = self.watermark_size;
            *opacity = self.watermark_opacity;
            *angle_deg = self.watermark_angle;
            *spacing = self.watermark_spacing;
        }
    }

    pub fn set_watermark_opacity(&mut self, value: u32) {
        self.watermark_opacity = value.clamp(5, 100) as u8;
        self.ensure_watermark();
        self.sync_active_watermark();
    }

    pub fn set_watermark_spacing(&mut self, value: u32) {
        self.watermark_spacing = value.clamp(36, 240);
        self.ensure_watermark();
        self.sync_active_watermark();
    }

    pub fn cycle_watermark_angle(&mut self) {
        self.watermark_angle = match self.watermark_angle {
            -30 => -45,
            -45 => 0,
            0 => 30,
            _ => -30,
        };
        self.ensure_watermark();
        self.sync_active_watermark();
    }

    pub fn current_watermark_offset(&self) -> (i32, i32) {
        self.items
            .iter()
            .rev()
            .find_map(|item| match item {
                Annotation::Watermark {
                    offset_x, offset_y, ..
                } => Some((*offset_x, *offset_y)),
                _ => None,
            })
            .unwrap_or((0, 0))
    }

    pub fn shift_watermark_offset(&mut self, origin: (i32, i32), dx: i32, dy: i32) {
        self.ensure_watermark();
        if let Some(Annotation::Watermark {
            offset_x, offset_y, ..
        }) = self
            .items
            .iter_mut()
            .rev()
            .find(|item| matches!(item, Annotation::Watermark { .. }))
        {
            *offset_x = origin.0 + dx;
            *offset_y = origin.1 + dy;
        }
    }

    pub fn active_display_color(&self) -> Rgba {
        if self.active_tool == Some(ToolKind::Watermark) {
            self.watermark_color
        } else {
            self.color
        }
    }

    pub fn is_drawing_polyline(&self) -> bool {
        self.polyline_draft.is_some()
    }

    /// 返回当前工具为折线且刚刚提交的活动折线顶点列表（供画布拖拽微调顶点或整体平移）。
    pub fn active_polyline(&self) -> Option<&[PhysicalPoint]> {
        self.active_polyline_with_controls().map(|(pts, _)| pts)
    }

    /// 返回当前活动折线的顶点与每段可选二次贝塞尔控制点列表。
    pub fn active_polyline_with_controls(
        &self,
    ) -> Option<(&[PhysicalPoint], &[Option<PhysicalPoint>])> {
        if self.active_tool != Some(ToolKind::Polyline) || self.polyline_draft.is_some() {
            return None;
        }
        match self.last_drawn_index.and_then(|i| self.items.get(i)) {
            Some(Annotation::Polyline {
                points, controls, ..
            }) if points.len() >= 2 => Some((points.as_slice(), controls.as_slice())),
            _ => None,
        }
    }

    /// 点击画布上任意已有折线/直线时将其重新选中，并同步样式条颜色、粗细与线型。
    pub fn select_polyline_at(&mut self, pt: PhysicalPoint) -> bool {
        let Some(idx) = self.items.iter().rposition(|item| match item {
            Annotation::Polyline {
                points,
                controls,
                thickness,
                ..
            } => {
                let tol = (*thickness * 0.5 + 8.0).max(11.0);
                points.windows(2).enumerate().any(|(seg_idx, w)| {
                    let ctrl = controls.get(seg_idx).copied().flatten();
                    dist_to_quad_bezier(pt, w[0], ctrl, w[1]) <= tol
                })
            }
            _ => false,
        }) else {
            return false;
        };
        self.last_drawn_index = Some(idx);
        if let Annotation::Polyline {
            color,
            thickness,
            line_style,
            ..
        } = &self.items[idx]
        {
            self.color = *color;
            self.thickness = *thickness;
            self.line_style = *line_style;
        }
        true
    }

    pub fn update_active_polyline_vertex(&mut self, index: usize, pt: PhysicalPoint) {
        if let Some(Annotation::Polyline {
            points, controls, ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            if let Some(&old) = points.get(index) {
                let dx = pt.x - old.x;
                let dy = pt.y - old.y;
                points[index] = pt;
                // 移动弯曲折线的端点时同步半幅平移相邻段控制点，保持曲率平滑自然。
                if index > 0 {
                    if let Some(Some(c)) = controls.get_mut(index - 1) {
                        *c = PhysicalPoint::new(c.x + dx / 2, c.y + dy / 2);
                    }
                }
                if let Some(Some(c)) = controls.get_mut(index) {
                    *c = PhysicalPoint::new(c.x + dx / 2, c.y + dy / 2);
                }
            }
        }
    }

    /// 更新当前活动折线第 `seg_index` 段的二次贝塞尔控制点（支持把直线拖拽变为平滑曲线）。
    pub fn update_active_polyline_curve(
        &mut self,
        seg_index: usize,
        control: Option<PhysicalPoint>,
    ) {
        if let Some(Annotation::Polyline {
            points, controls, ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            let seg_count = points.len().saturating_sub(1);
            if controls.len() < seg_count {
                controls.resize(seg_count, None);
            }
            if let Some(slot) = controls.get_mut(seg_index) {
                *slot = control;
            }
        }
    }

    pub fn translate_active_polyline(
        &mut self,
        origin_pts: &[PhysicalPoint],
        origin_controls: &[Option<PhysicalPoint>],
        dx: i32,
        dy: i32,
        bounds: PhysicalRect,
    ) {
        if let Some(Annotation::Polyline {
            points, controls, ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            if points.len() != origin_pts.len() || origin_pts.is_empty() {
                return;
            }
            let min_x = origin_pts.iter().map(|p| p.x).min().unwrap_or(0);
            let max_x = origin_pts.iter().map(|p| p.x).max().unwrap_or(0);
            let min_y = origin_pts.iter().map(|p| p.y).min().unwrap_or(0);
            let max_y = origin_pts.iter().map(|p| p.y).max().unwrap_or(0);
            let clamped_dx = dx.clamp(bounds.x - min_x, (bounds.right() - 1) - max_x);
            let clamped_dy = dy.clamp(bounds.y - min_y, (bounds.bottom() - 1) - max_y);
            for (dst, &orig) in points.iter_mut().zip(origin_pts) {
                *dst = PhysicalPoint::new(orig.x + clamped_dx, orig.y + clamped_dy);
            }
            let seg_count = points.len().saturating_sub(1);
            if controls.len() < seg_count {
                controls.resize(seg_count, None);
            }
            for (dst, &orig_c) in controls.iter_mut().zip(origin_controls) {
                *dst = orig_c.map(|c| PhysicalPoint::new(c.x + clamped_dx, c.y + clamped_dy));
            }
        }
    }

    /// 开始或追加折线顶点（参考 PixPin：连续左键定点，支持按住 Shift 45°/正交吸附）。
    pub fn click_polyline_point(&mut self, pt: PhysicalPoint, snap_angle: bool) {
        self.commit_text();
        if let Some(d) = self.polyline_draft.as_mut() {
            let anchor = *d.points.last().unwrap_or(&pt);
            let target = if snap_angle {
                snap_45_degrees(anchor, pt)
            } else {
                pt
            };
            let dx = target.x - anchor.x;
            let dy = target.y - anchor.y;
            if dx * dx + dy * dy >= 9 {
                d.points.push(target);
            }
            d.preview = target;
            d.dragging_segment = true;
            d.drag_start = pt;
        } else {
            self.polyline_draft = Some(PolylineDraft {
                points: vec![pt],
                preview: pt,
                color: self.color,
                thickness: self.thickness,
                line_style: self.line_style,
                dragging_segment: true,
                drag_start: pt,
            });
            self.last_drawn_index = None;
        }
    }

    pub fn update_polyline_preview(&mut self, pt: PhysicalPoint, snap_angle: bool) {
        if let Some(d) = self.polyline_draft.as_mut() {
            if let Some(&anchor) = d.points.last() {
                d.preview = if snap_angle {
                    snap_45_degrees(anchor, pt)
                } else {
                    pt
                };
            }
        }
    }

    /// 松开左键时的分流交互：
    /// - 按压并拖动超过 10px 后松开：落定终点并立即结束提交（不再停留在连续折线预览态）；
    /// - 原地单击松开：保留实时橡皮筋预览，可继续点击无限折角，直至右键/双击/Enter 结束。
    pub fn release_polyline_drag(&mut self, pt: PhysicalPoint, snap_angle: bool) {
        let mut should_commit = false;
        if let Some(d) = self.polyline_draft.as_mut() {
            if let Some(&anchor) = d.points.last() {
                let target = if snap_angle {
                    snap_45_degrees(anchor, pt)
                } else {
                    pt
                };
                d.preview = target;
                if d.dragging_segment {
                    d.dragging_segment = false;
                    let mdx = pt.x - d.drag_start.x;
                    let mdy = pt.y - d.drag_start.y;
                    let adx = target.x - anchor.x;
                    let ady = target.y - anchor.y;
                    if mdx * mdx + mdy * mdy >= 100 && adx * adx + ady * ady >= 16 {
                        d.points.push(target);
                        should_commit = true;
                    }
                }
            }
        }
        if should_commit {
            self.commit_polyline();
        }
    }

    /// 撤回折线绘制中的上一个折点（若仅剩起点则取消草稿）。
    pub fn pop_polyline_vertex(&mut self) -> bool {
        let Some(d) = self.polyline_draft.as_mut() else {
            return false;
        };
        if d.points.len() > 1 {
            d.points.pop();
        } else {
            self.polyline_draft = None;
        }
        true
    }

    /// 结束当前折线绘制并提交为正式标注（不足 2 个顶点时直接丢弃）。
    pub fn commit_polyline(&mut self) -> bool {
        let Some(d) = self.polyline_draft.take() else {
            return false;
        };
        if d.points.len() >= 2 {
            self.redo_stack.clear();
            let seg_count = d.points.len() - 1;
            self.items.push(Annotation::Polyline {
                points: d.points,
                controls: vec![None; seg_count],
                color: d.color,
                thickness: d.thickness,
                line_style: d.line_style,
            });
            self.last_drawn_index = Some(self.items.len() - 1);
            true
        } else {
            false
        }
    }

    pub fn cancel_polyline(&mut self) -> bool {
        self.polyline_draft.take().is_some()
    }

    pub fn current_size_value(&self) -> u32 {
        match self.active_tool {
            Some(ToolKind::Text) => self.text_size,
            Some(ToolKind::Watermark) => self.watermark_size,
            Some(ToolKind::Step) => self.step_size,
            Some(ToolKind::Mosaic) => self.mosaic_brush_size,
            Some(ToolKind::Eraser) => self.eraser_size,
            _ => self.thickness.round() as u32,
        }
    }

    pub fn set_shape_kind(&mut self, kind: ShapeKind) {
        self.shape_kind = kind;
        if let Some(Annotation::Shape { kind: k, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *k = kind;
        }
    }

    pub fn toggle_shape_filled(&mut self) {
        self.shape_filled = !self.shape_filled;
        if let Some(Annotation::Shape { filled, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *filled = self.shape_filled;
        }
    }

    pub fn set_corner_radius(&mut self, value: u32) {
        let next = value.min(200);
        self.shape_corner_radius = next;
        if let Some(Annotation::Shape { corner_radius, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *corner_radius = next as f32;
        }
    }

    /// 将圆角调整为当前矩形的最大胶囊半径（无活动矩形时取 100）。
    pub fn set_corner_radius_full(&mut self) {
        let full = self
            .active_shape()
            .filter(|(kind, _, _)| *kind == ShapeKind::Rect)
            .map(|(_, rect, _)| (rect.width.min(rect.height) / 2).clamp(1, 200))
            .unwrap_or(100);
        self.set_corner_radius(full);
    }

    /// 滚轮平滑调整圆角半径，并同步更新刚刚绘制的矩形。
    pub fn adjust_corner_radius(&mut self, delta: i32) -> bool {
        let cur = self.shape_corner_radius as i32;
        let step = if cur < 16 {
            2
        } else if cur < 48 {
            4
        } else {
            6
        };
        let next = (cur + delta * step).clamp(0, 100) as u32;
        let changed = next != self.shape_corner_radius;
        if changed {
            self.set_corner_radius(next);
        }
        changed
    }

    /// 返回当前工具为图形且刚刚绘制的活动图形（用于叠加 8 点缩放控点与画布内圆角拖拽控点）。
    pub fn active_shape(&self) -> Option<(ShapeKind, PhysicalRect, f32)> {
        if self.active_tool != Some(ToolKind::Shape) || self.draft.is_some() {
            return None;
        }
        match self.last_drawn_index.and_then(|i| self.items.get(i)) {
            Some(Annotation::Shape {
                kind,
                rect,
                corner_radius,
                ..
            }) => Some((*kind, *rect, *corner_radius)),
            _ => None,
        }
    }

    /// 更新当前活动图形的外接矩形（供画布拖拽移动或 8 点控点缩放）。
    pub fn update_active_shape_rect(&mut self, next_rect: PhysicalRect) {
        if let Some(Annotation::Shape { rect, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *rect = next_rect;
        }
    }

    /// 点击画布上任意已有形状（实心/紧凑图形命中内部，大型空心框命中边框附近）将其重新选中并同步样式。
    pub fn select_shape_at(&mut self, pt: PhysicalPoint) -> Option<PhysicalRect> {
        let idx = self.items.iter().rposition(|item| match item {
            Annotation::Shape {
                kind,
                rect,
                thickness,
                filled,
                ..
            } => shape_hit_for_select(*kind, *rect, *thickness, *filled, pt),
            _ => false,
        })?;
        self.last_drawn_index = Some(idx);
        if let Annotation::Shape {
            kind,
            rect,
            color,
            thickness,
            line_style,
            filled,
            corner_radius,
        } = &self.items[idx]
        {
            self.shape_kind = *kind;
            self.color = *color;
            self.thickness = *thickness;
            self.line_style = *line_style;
            self.shape_filled = *filled;
            self.shape_corner_radius = corner_radius.round().clamp(0.0, 200.0) as u32;
            return Some(*rect);
        }
        None
    }

    /// 返回当前活动箭头的起点、终点与可选二次贝塞尔曲线控制点（供画布拖拽端点/拉弯/平移）。
    pub fn active_arrow(&self) -> Option<(PhysicalPoint, PhysicalPoint, Option<PhysicalPoint>)> {
        if self.active_tool != Some(ToolKind::Arrow) || self.draft.is_some() {
            return None;
        }
        match self.last_drawn_index.and_then(|i| self.items.get(i)) {
            Some(Annotation::Arrow {
                start,
                end,
                control,
                ..
            }) => Some((*start, *end, *control)),
            _ => None,
        }
    }

    /// 点击画布上任意已有箭头时将其重新选中，并同步样式条参数（箭头样式、颜色、粗细）。
    pub fn select_arrow_at(
        &mut self,
        pt: PhysicalPoint,
    ) -> Option<(PhysicalPoint, PhysicalPoint, Option<PhysicalPoint>)> {
        let idx = self.items.iter().rposition(|item| match item {
            Annotation::Arrow {
                start,
                end,
                control,
                thickness,
                ..
            } => {
                let tol = (*thickness * 0.5 + 9.0).max(12.0);
                dist_to_quad_bezier(pt, *start, *control, *end) <= tol
            }
            _ => false,
        })?;
        self.last_drawn_index = Some(idx);
        if let Annotation::Arrow {
            start,
            end,
            control,
            color,
            thickness,
            style,
        } = &self.items[idx]
        {
            self.color = *color;
            self.thickness = *thickness;
            self.arrow_style = *style;
            return Some((*start, *end, *control));
        }
        None
    }

    /// 更新当前活动箭头的起点、终点与可选曲线控制点。
    pub fn update_active_arrow(
        &mut self,
        next_start: PhysicalPoint,
        next_end: PhysicalPoint,
        next_control: Option<PhysicalPoint>,
    ) {
        if let Some(Annotation::Arrow {
            start,
            end,
            control,
            ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *start = next_start;
            *end = next_end;
            *control = next_control;
        }
    }

    /// 返回当前活动矩形马赛克区域（用于绘制虚线框线与 8 点缩放控点）。
    pub fn active_mosaic_rect(&self) -> Option<PhysicalRect> {
        if self.active_tool != Some(ToolKind::Mosaic)
            || self.mosaic_mode != StrokeMode::Rect
            || self.draft.is_some()
        {
            return None;
        }
        match self.last_drawn_index.and_then(|i| self.items.get(i)) {
            Some(Annotation::Mosaic {
                mode: StrokeMode::Rect,
                rect,
                ..
            }) => Some(*rect),
            _ => None,
        }
    }

    /// 点击已有框选马赛克区域时将其重新选中并同步样式条参数，便于二次移动或缩放打码区。
    pub fn select_mosaic_rect_at(&mut self, pt: PhysicalPoint) -> Option<PhysicalRect> {
        let idx = self.items.iter().rposition(|item| match item {
            Annotation::Mosaic {
                mode: StrokeMode::Rect,
                rect,
                ..
            } => rect.contains(pt),
            _ => false,
        })?;
        self.last_drawn_index = Some(idx);
        if let Annotation::Mosaic {
            rect,
            effect,
            strength,
            ..
        } = &self.items[idx]
        {
            self.mosaic_effect = *effect;
            self.mosaic_strength = *strength;
            return Some(*rect);
        }
        None
    }

    /// 更新当前活动框选马赛克的矩形范围。
    pub fn update_active_mosaic_rect(&mut self, next_rect: PhysicalRect) {
        if let Some(Annotation::Mosaic {
            mode: StrokeMode::Rect,
            rect,
            ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *rect = next_rect;
        }
    }

    pub fn set_line_style(&mut self, style: LineStyle) {
        self.line_style = style;
        if let Some(d) = self.polyline_draft.as_mut() {
            d.line_style = style;
        }
        if let Some(
            Annotation::Shape { line_style, .. }
            | Annotation::Pen { line_style, .. }
            | Annotation::Polyline { line_style, .. },
        ) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *line_style = style;
        }
    }

    pub fn set_arrow_style(&mut self, style: ArrowStyle) {
        self.arrow_style = style;
        if let Some(Annotation::Arrow { style: s, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *s = style;
        }
    }

    pub fn set_step_format(&mut self, fmt: StepFormat) {
        self.step_format = fmt;
        if let Some(Annotation::Step { format, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *format = fmt;
        }
    }

    pub fn adjust_next_step(&mut self, delta: i32) {
        self.next_step = (self.next_step as i32 + delta).clamp(1, 99) as u32;
    }

    pub fn set_mosaic_effect(&mut self, effect: MosaicEffect) {
        self.mosaic_effect = effect;
        if let Some(Annotation::Mosaic { effect: e, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *e = effect;
        }
    }

    pub fn set_mosaic_strength(&mut self, value: u32) {
        let next = value.clamp(4, 48);
        self.mosaic_strength = next;
        if let Some(Annotation::Mosaic { strength, .. }) =
            self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *strength = next;
        }
    }

    pub fn toggle_text_bold(&mut self) {
        self.text_bold = !self.text_bold;
        self.sync_active_text();
    }

    pub fn toggle_text_italic(&mut self) {
        self.text_italic = !self.text_italic;
        self.sync_active_text();
    }

    pub fn toggle_text_outline(&mut self) {
        self.text_outline = !self.text_outline;
        self.sync_active_text();
    }

    fn sync_active_text(&mut self) {
        if let Some(edit) = self.editing_text.as_mut() {
            edit.bold = self.text_bold;
            edit.italic = self.text_italic;
            edit.outline = self.text_outline;
            edit.font_size = self.text_size;
            edit.color = self.color;
            edit.pos = compute_text_edit_pos(edit.anchor, edit.font_size, edit.bold, edit.italic);
        } else if let Some(Annotation::Text {
            bold,
            italic,
            outline,
            font_size,
            color,
            ..
        }) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *bold = self.text_bold;
            *italic = self.text_italic;
            *outline = self.text_outline;
            *font_size = self.text_size;
            *color = self.color;
        }
    }

    pub fn set_thickness_value(&mut self, value: f32) {
        match self.active_tool {
            Some(ToolKind::Text) => {
                self.text_size = (value.round() as u32).clamp(12, 80);
                self.sync_active_text();
            }
            Some(ToolKind::Watermark) => {
                self.watermark_size = (value.round() as u32).clamp(12, 64);
                self.ensure_watermark();
                self.sync_active_watermark();
            }
            Some(ToolKind::Step) => {
                let next = (value.round() as u32).clamp(18, 90);
                self.step_size = next;
                if let Some(Annotation::Step { size, .. }) =
                    self.last_drawn_index.and_then(|i| self.items.get_mut(i))
                {
                    *size = next;
                }
            }
            Some(ToolKind::Mosaic) => {
                let next = (value.round() as u32).clamp(6, 100);
                self.mosaic_brush_size = next;
                if let Some(Annotation::Mosaic { brush_radius, .. }) =
                    self.last_drawn_index.and_then(|i| self.items.get_mut(i))
                {
                    *brush_radius = next as f32 * 0.5;
                }
            }
            Some(ToolKind::Eraser) => {
                self.eraser_size = (value.round() as u32).clamp(6, 100);
            }
            Some(ToolKind::Shape | ToolKind::Pen | ToolKind::Arrow | ToolKind::Polyline) => {
                let next = value.round().clamp(1.0, 100.0);
                self.thickness = next;
                self.sync_last_thickness(next);
            }
            None => {}
        }
    }

    pub fn set_color(&mut self, color: Rgba) {
        if self.active_tool == Some(ToolKind::Watermark) {
            self.watermark_color = color;
            self.ensure_watermark();
            self.sync_active_watermark();
            return;
        }
        self.color = color;
        if let Some(d) = self.polyline_draft.as_mut() {
            d.color = color;
        }
        if self.editing_text.is_some() {
            self.sync_active_text();
            return;
        }
        if let Some(item) = self.last_drawn_index.and_then(|i| self.items.get_mut(i)) {
            match item {
                Annotation::Shape { color: c, .. }
                | Annotation::Arrow { color: c, .. }
                | Annotation::Polyline { color: c, .. }
                | Annotation::Pen { color: c, .. }
                | Annotation::Text { color: c, .. }
                | Annotation::Step { color: c, .. } => *c = color,
                Annotation::Mosaic { .. } | Annotation::Watermark { .. } => {}
            }
        }
    }

    pub fn adjust_thickness(&mut self, delta: i32) -> bool {
        match self.active_tool {
            Some(ToolKind::Text) => {
                let next = (self.text_size as i32 + delta * 2).clamp(12, 80) as u32;
                let changed = next != self.text_size;
                self.text_size = next;
                if changed {
                    self.sync_active_text();
                }
                changed
            }
            Some(ToolKind::Watermark) => {
                let next = (self.watermark_size as i32 + delta * 2).clamp(12, 64) as u32;
                let changed = next != self.watermark_size;
                self.watermark_size = next;
                if changed {
                    self.ensure_watermark();
                    self.sync_active_watermark();
                }
                changed
            }
            Some(ToolKind::Step) => {
                let next = (self.step_size as i32 + delta * 2).clamp(18, 90) as u32;
                let changed = next != self.step_size;
                self.step_size = next;
                if changed {
                    if let Some(Annotation::Step { size, .. }) =
                        self.last_drawn_index.and_then(|i| self.items.get_mut(i))
                    {
                        *size = next;
                    }
                }
                changed
            }
            Some(ToolKind::Mosaic) => {
                let next = (self.mosaic_strength as i32 + delta * 2).clamp(4, 48) as u32;
                let changed = next != self.mosaic_strength;
                self.set_mosaic_strength(next);
                changed
            }
            Some(ToolKind::Eraser) => {
                let next = (self.eraser_size as i32 + delta * 2).clamp(6, 100) as u32;
                let changed = next != self.eraser_size;
                self.eraser_size = next;
                changed
            }
            Some(ToolKind::Shape | ToolKind::Pen | ToolKind::Arrow | ToolKind::Polyline) => {
                let step = if self.thickness < 12.0 {
                    1.0
                } else if self.thickness < 30.0 {
                    2.0
                } else {
                    4.0
                };
                let next = (self.thickness + delta as f32 * step)
                    .round()
                    .clamp(1.0, 100.0);
                let changed = (next - self.thickness).abs() > f32::EPSILON;
                self.thickness = next;
                if changed {
                    self.sync_last_thickness(next);
                }
                changed
            }
            None => false,
        }
    }

    fn sync_last_thickness(&mut self, next: f32) {
        if let Some(d) = self.polyline_draft.as_mut() {
            d.thickness = next;
        }
        if let Some(
            Annotation::Shape { thickness, .. }
            | Annotation::Arrow { thickness, .. }
            | Annotation::Polyline { thickness, .. }
            | Annotation::Pen { thickness, .. },
        ) = self.last_drawn_index.and_then(|i| self.items.get_mut(i))
        {
            *thickness = next;
        }
    }

    pub fn toggle_tool(&mut self, tool: ToolKind) {
        self.commit_text();
        self.commit_polyline();
        self.draft = None;
        self.eraser_rect = None;
        self.last_drawn_index = None;
        if self.active_tool == Some(tool) {
            self.active_tool = None;
        } else {
            self.active_tool = Some(tool);
            if tool == ToolKind::Watermark {
                self.ensure_watermark();
            }
        }
    }

    /// 显式切换并激活指定标注工具（不会在已激活时关闭，供工具栏下拉菜单使用）。
    pub fn select_tool(&mut self, tool: ToolKind) {
        if self.active_tool == Some(tool) {
            if tool == ToolKind::Watermark {
                self.ensure_watermark();
            }
            return;
        }
        self.commit_text();
        self.commit_polyline();
        self.draft = None;
        self.eraser_rect = None;
        self.last_drawn_index = None;
        self.active_tool = Some(tool);
        if tool == ToolKind::Watermark {
            self.ensure_watermark();
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.items.is_empty() || self.polyline_draft.is_some()
    }

    pub fn undo(&mut self) -> bool {
        if self.pop_polyline_vertex() {
            return true;
        }
        self.commit_text();
        self.draft = None;
        self.last_drawn_index = None;
        let Some(item) = self.items.pop() else {
            return false;
        };
        if matches!(item, Annotation::Step { .. }) {
            self.next_step = self.next_step.saturating_sub(1).max(1);
        }
        self.redo_stack.push(item);
        true
    }

    pub fn redo(&mut self) -> bool {
        self.last_drawn_index = None;
        let Some(item) = self.redo_stack.pop() else {
            return false;
        };
        if matches!(item, Annotation::Step { .. }) {
            self.next_step += 1;
        }
        self.items.push(item);
        true
    }

    pub fn clear_annotations(&mut self) {
        self.editing_text = None;
        self.editing_watermark = false;
        self.draft = None;
        self.polyline_draft = None;
        self.eraser_rect = None;
        self.items.clear();
        self.redo_stack.clear();
        self.last_drawn_index = None;
        self.next_step = 1;
    }

    pub fn clear(&mut self) {
        self.clear_annotations();
        self.active_tool = None;
    }

    pub fn push_text_char(&mut self, ch: char) -> bool {
        if self.editing_watermark {
            if ch == '\x08' {
                self.watermark_text.pop();
                self.ensure_watermark();
                self.sync_active_watermark();
                return true;
            }
            if ch == '\r' || ch == '\n' {
                self.commit_text();
                return true;
            }
            if !ch.is_control() && self.watermark_text.chars().count() < 32 {
                self.watermark_text.push(ch);
                self.ensure_watermark();
                self.sync_active_watermark();
                return true;
            }
            return true;
        }
        let Some(edit) = self.editing_text.as_mut() else {
            return false;
        };
        if ch == '\x08' {
            edit.text.pop();
            return true;
        }
        if ch == '\r' || ch == '\n' {
            self.commit_text();
            return true;
        }
        if !ch.is_control() {
            edit.text.push(ch);
            return true;
        }
        false
    }

    pub fn commit_text(&mut self) {
        if self.editing_watermark {
            self.editing_watermark = false;
            if self.watermark_text.trim().is_empty() {
                self.watermark_text = "仅供内部使用".into();
                self.sync_active_watermark();
            }
        }
        let Some(edit) = self.editing_text.take() else {
            return;
        };
        if !edit.text.trim().is_empty() {
            self.redo_stack.clear();
            self.items.push(Annotation::Text {
                pos: edit.pos,
                text: edit.text,
                color: edit.color,
                font_size: edit.font_size,
                bold: edit.bold,
                italic: edit.italic,
                outline: edit.outline,
            });
            self.last_drawn_index = Some(self.items.len() - 1);
        }
    }

    pub fn begin_draw(&mut self, pt: PhysicalPoint) {
        let Some(tool) = self.active_tool else {
            return;
        };
        if tool != ToolKind::Text {
            self.commit_text();
        }
        match tool {
            ToolKind::Shape => {
                self.draft = Some(Annotation::Shape {
                    kind: self.shape_kind,
                    rect: PhysicalRect::new(pt.x, pt.y, 1, 1),
                    color: self.color,
                    thickness: self.thickness,
                    line_style: self.line_style,
                    filled: self.shape_filled,
                    corner_radius: self.shape_corner_radius as f32,
                });
            }
            ToolKind::Arrow => {
                self.draft = Some(Annotation::Arrow {
                    start: pt,
                    end: pt,
                    control: None,
                    color: self.color,
                    thickness: self.thickness,
                    style: self.arrow_style,
                });
            }
            ToolKind::Polyline => {
                self.click_polyline_point(pt, false);
            }
            ToolKind::Pen => {
                self.draft = Some(Annotation::Pen {
                    points: vec![pt],
                    color: self.color,
                    thickness: self.thickness,
                    line_style: self.line_style,
                });
            }
            ToolKind::Text => {
                self.commit_text();
                let pos =
                    compute_text_edit_pos(pt, self.text_size, self.text_bold, self.text_italic);
                self.editing_text = Some(TextEdit {
                    anchor: pt,
                    pos,
                    text: String::new(),
                    color: self.color,
                    font_size: self.text_size,
                    bold: self.text_bold,
                    italic: self.text_italic,
                    outline: self.text_outline,
                });
            }
            ToolKind::Watermark => {
                self.ensure_watermark();
            }
            ToolKind::Step => {
                let number = self.next_step;
                self.next_step += 1;
                self.redo_stack.clear();
                self.items.push(Annotation::Step {
                    center: pt,
                    number,
                    format: self.step_format,
                    color: self.color,
                    size: self.step_size,
                });
                self.last_drawn_index = Some(self.items.len() - 1);
            }
            ToolKind::Mosaic => {
                self.draft = Some(Annotation::Mosaic {
                    mode: self.mosaic_mode,
                    rect: PhysicalRect::new(pt.x, pt.y, 1, 1),
                    points: vec![pt],
                    brush_radius: self.mosaic_brush_size as f32 * 0.5,
                    effect: self.mosaic_effect,
                    strength: self.mosaic_strength,
                });
            }
            ToolKind::Eraser => match self.eraser_mode {
                StrokeMode::Brush => self.erase_at(pt),
                StrokeMode::Rect => {
                    self.eraser_rect = Some(PhysicalRect::new(pt.x, pt.y, 1, 1));
                }
            },
        }
    }

    pub fn update_draw(&mut self, anchor: PhysicalPoint, pt: PhysicalPoint) {
        if self.active_tool == Some(ToolKind::Eraser) {
            match self.eraser_mode {
                StrokeMode::Brush => self.erase_at(pt),
                StrokeMode::Rect => {
                    self.eraser_rect = Some(PhysicalRect::from_points(anchor, pt));
                }
            }
            return;
        }
        let Some(draft) = self.draft.as_mut() else {
            return;
        };
        match draft {
            Annotation::Shape { rect, .. } => {
                *rect = PhysicalRect::from_points(anchor, pt);
            }
            Annotation::Arrow { end, .. } => {
                *end = pt;
            }
            Annotation::Pen { points, .. } => {
                if let Some(&last) = points.last() {
                    let dx = pt.x - last.x;
                    let dy = pt.y - last.y;
                    if dx * dx + dy * dy >= 4 {
                        points.push(pt);
                    }
                }
            }
            Annotation::Mosaic {
                mode, rect, points, ..
            } => match mode {
                StrokeMode::Rect => *rect = PhysicalRect::from_points(anchor, pt),
                StrokeMode::Brush => {
                    if let Some(&last) = points.last() {
                        let dx = pt.x - last.x;
                        let dy = pt.y - last.y;
                        if dx * dx + dy * dy >= 9 {
                            points.push(pt);
                        }
                    }
                }
            },
            Annotation::Polyline { .. }
            | Annotation::Text { .. }
            | Annotation::Step { .. }
            | Annotation::Watermark { .. } => {}
        }
    }

    pub fn finish_draw(&mut self) {
        if let Some(area) = self.eraser_rect.take() {
            if area.width >= 4 && area.height >= 4 {
                self.items.retain(|item| !item.intersects_rect(area));
                self.last_drawn_index = None;
            }
            return;
        }
        let Some(draft) = self.draft.take() else {
            return;
        };
        let valid = match &draft {
            Annotation::Shape { rect, .. } => rect.width >= 4 && rect.height >= 4,
            Annotation::Mosaic {
                mode, rect, points, ..
            } => match mode {
                StrokeMode::Rect => rect.width >= 4 && rect.height >= 4,
                StrokeMode::Brush => !points.is_empty(),
            },
            Annotation::Arrow { start, end, .. } => {
                (end.x - start.x).abs() >= 4 || (end.y - start.y).abs() >= 4
            }
            Annotation::Polyline { points, .. } | Annotation::Pen { points, .. } => {
                points.len() >= 2
            }
            Annotation::Text { .. } | Annotation::Step { .. } | Annotation::Watermark { .. } => {
                true
            }
        };
        if valid {
            self.redo_stack.clear();
            self.items.push(draft);
            self.last_drawn_index = Some(self.items.len() - 1);
        }
    }

    fn erase_at(&mut self, pt: PhysicalPoint) {
        let r = self.eraser_size as f32 * 0.5;
        if let Some(idx) = self.items.iter().rposition(|item| item.hit_test(pt, r)) {
            let removed = self.items.remove(idx);
            self.redo_stack.push(removed);
            self.last_drawn_index = None;
        }
    }

    /// 当前画布是否存在任意需要渲染的已提交/草稿/编辑中标注。
    pub fn has_renderables(&self) -> bool {
        !self.items.is_empty()
            || self.draft.is_some()
            || self.polyline_draft.is_some()
            || self.editing_text.is_some()
            || self.eraser_rect.is_some()
    }

    /// 计算当前可见标注内容的轻量指纹，供增量渲染器判断标注层是否发生变化。
    pub fn render_fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.items.len().hash(&mut h);
        for item in &self.items {
            hash_annotation(item, &mut h);
        }
        self.draft.is_some().hash(&mut h);
        if let Some(d) = &self.draft {
            hash_annotation(d, &mut h);
        }
        self.polyline_draft.is_some().hash(&mut h);
        if let Some(pd) = &self.polyline_draft {
            pd.points.len().hash(&mut h);
            for p in &pd.points {
                (p.x, p.y).hash(&mut h);
            }
            (pd.preview.x, pd.preview.y).hash(&mut h);
            (pd.color.r, pd.color.g, pd.color.b, pd.color.a).hash(&mut h);
            pd.thickness.to_bits().hash(&mut h);
            (pd.line_style as u8).hash(&mut h);
        }
        self.editing_text.is_some().hash(&mut h);
        if let Some(e) = &self.editing_text {
            (e.pos.x, e.pos.y, e.font_size, e.bold, e.italic, e.outline).hash(&mut h);
            (e.color.r, e.color.g, e.color.b, e.color.a).hash(&mut h);
            e.text.hash(&mut h);
        }
        if let Some(r) = self.eraser_rect {
            (1u8, r.x, r.y, r.width, r.height).hash(&mut h);
        } else {
            0u8.hash(&mut h);
        }
        h.finish()
    }

    /// 将全部已提交与正在绘制的标注渲染到目标 BGRA 像素缓冲区。
    /// 优先使用 Direct2D 高精度解析抗锯齿与 DirectWrite 原生矢量文字合成，极端环境自动回退软件渲染。
    pub fn render_onto(
        &self,
        bgra: &mut [u8],
        width: usize,
        height: usize,
        origin: PhysicalPoint,
        clip: Option<PhysicalRect>,
        watermark_origin: Option<PhysicalPoint>,
    ) {
        if d2d::render_canvas_d2d(self, bgra, width, height, origin, clip, watermark_origin) {
            return;
        }
        for item in self.items.iter().chain(self.draft.iter()) {
            draw_annotation(item, bgra, width, height, origin, clip, watermark_origin);
        }
        // 框选拖拽打码过程中实时绘制高对比度虚线引导框线（导出合成时 draft 为 None，不会写入成图）。
        if let Some(Annotation::Mosaic {
            mode: StrokeMode::Rect,
            rect,
            ..
        }) = &self.draft
        {
            if rect.width >= 2 && rect.height >= 2 {
                let tl = PhysicalPoint::new(rect.x, rect.y);
                let tr = PhysicalPoint::new(rect.right(), rect.y);
                let br = PhysicalPoint::new(rect.right(), rect.bottom());
                let bl = PhysicalPoint::new(rect.x, rect.bottom());
                let guide = Rgba {
                    a: 0xE6,
                    ..crate::theme::ACCENT
                };
                let p = draw_styled_segment(
                    tl,
                    tr,
                    guide,
                    1.6,
                    LineStyle::Dash,
                    0.0,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
                let p = draw_styled_segment(
                    tr,
                    br,
                    guide,
                    1.6,
                    LineStyle::Dash,
                    p,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
                let p = draw_styled_segment(
                    br,
                    bl,
                    guide,
                    1.6,
                    LineStyle::Dash,
                    p,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
                let _ = draw_styled_segment(
                    bl,
                    tl,
                    guide,
                    1.6,
                    LineStyle::Dash,
                    p,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
            }
        }
        if let Some(pd) = &self.polyline_draft {
            let mut phase = 0.0f32;
            for w in pd.points.windows(2) {
                phase = draw_styled_segment(
                    w[0],
                    w[1],
                    pd.color,
                    pd.thickness,
                    pd.line_style,
                    phase,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
            }
            if let Some(&last) = pd.points.last() {
                if (pd.preview.x - last.x).abs() >= 2 || (pd.preview.y - last.y).abs() >= 2 {
                    let preview_color = Rgba::new(pd.color.r, pd.color.g, pd.color.b, 200);
                    let _ = draw_styled_segment(
                        last,
                        pd.preview,
                        preview_color,
                        pd.thickness,
                        pd.line_style,
                        phase,
                        bgra,
                        width,
                        height,
                        origin,
                        clip,
                    );
                }
            }
        }
        if let Some(edit) = &self.editing_text {
            let display = format!("{}|", edit.text);
            draw_text_label(
                edit.pos,
                &display,
                edit.color,
                edit.font_size,
                edit.bold,
                edit.italic,
                edit.outline,
                bgra,
                width,
                height,
                origin,
                clip,
            );
        }
        if let Some(area) = self.eraser_rect {
            let tl = PhysicalPoint::new(area.x, area.y);
            let tr = PhysicalPoint::new(area.right(), area.y);
            let br = PhysicalPoint::new(area.right(), area.bottom());
            let bl = PhysicalPoint::new(area.x, area.bottom());
            let c = Rgba::new(0xFF, 0x3B, 0x30, 0xCC);
            draw_styled_segment(
                tl,
                tr,
                c,
                1.5,
                LineStyle::Dash,
                0.0,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_styled_segment(
                tr,
                br,
                c,
                1.5,
                LineStyle::Dash,
                0.0,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_styled_segment(
                br,
                bl,
                c,
                1.5,
                LineStyle::Dash,
                0.0,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_styled_segment(
                bl,
                tl,
                c,
                1.5,
                LineStyle::Dash,
                0.0,
                bgra,
                width,
                height,
                origin,
                clip,
            );
        }
    }

    /// 将标注合成到裁剪后的导出帧中。
    pub fn composite_onto_frame(&mut self, frame: &mut CapturedFrame) {
        self.commit_text();
        self.commit_polyline();
        if self.items.is_empty() {
            return;
        }
        let origin = PhysicalPoint::new(frame.bounds.x, frame.bounds.y);
        let w = frame.width() as usize;
        let h = frame.height() as usize;
        self.render_onto(&mut frame.bgra, w, h, origin, None, None);
    }
}

/// 判断点击是否命中已有图形以触发二次选中编辑：
/// 实心图形与紧凑图形命中内部即可选中，大型空心框仅命中边框附近（保留在其内部嵌套画新图形的能力）。
fn shape_hit_for_select(
    kind: ShapeKind,
    rect: PhysicalRect,
    thickness: f32,
    filled: bool,
    pt: PhysicalPoint,
) -> bool {
    let tol = (thickness * 0.5 + 10.0).max(12.0);
    let pad = tol.ceil() as i32;
    if pt.x < rect.x - pad
        || pt.x > rect.right() + pad
        || pt.y < rect.y - pad
        || pt.y > rect.bottom() + pad
    {
        return false;
    }
    let compact = rect.width <= 120 && rect.height <= 120;
    match kind {
        ShapeKind::Rect => {
            if filled || compact {
                return rect.contains(pt);
            }
            let tl = PhysicalPoint::new(rect.x, rect.y);
            let tr = PhysicalPoint::new(rect.right(), rect.y);
            let br = PhysicalPoint::new(rect.right(), rect.bottom());
            let bl = PhysicalPoint::new(rect.x, rect.bottom());
            dist_to_segment(pt, tl, tr) <= tol
                || dist_to_segment(pt, tr, br) <= tol
                || dist_to_segment(pt, br, bl) <= tol
                || dist_to_segment(pt, bl, tl) <= tol
        }
        ShapeKind::Ellipse => {
            let rx = (rect.width as f32 * 0.5).max(1.0);
            let ry = (rect.height as f32 * 0.5).max(1.0);
            let cx = rect.x as f32 + rx;
            let cy = rect.y as f32 + ry;
            let nx = (pt.x as f32 - cx) / rx;
            let ny = (pt.y as f32 - cy) / ry;
            let norm = nx.hypot(ny);
            if filled || compact {
                return norm <= 1.05;
            }
            if norm < 1e-4 {
                return false;
            }
            let gx = nx / rx;
            let gy = ny / ry;
            let dist = ((norm - 1.0) / gx.hypot(gy)).abs();
            dist <= tol
        }
    }
}

fn hash_annotation(item: &Annotation, h: &mut DefaultHasher) {
    match item {
        Annotation::Shape {
            kind,
            rect,
            color,
            thickness,
            line_style,
            filled,
            corner_radius,
        } => {
            0u8.hash(h);
            (*kind as u8).hash(h);
            (rect.x, rect.y, rect.width, rect.height).hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
            thickness.to_bits().hash(h);
            (*line_style as u8).hash(h);
            filled.hash(h);
            corner_radius.to_bits().hash(h);
        }
        Annotation::Arrow {
            start,
            end,
            control,
            color,
            thickness,
            style,
        } => {
            1u8.hash(h);
            (start.x, start.y, end.x, end.y).hash(h);
            control.map(|c| (c.x, c.y)).hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
            thickness.to_bits().hash(h);
            (*style as u8).hash(h);
        }
        Annotation::Polyline {
            points,
            controls,
            color,
            thickness,
            line_style,
        } => {
            6u8.hash(h);
            points.len().hash(h);
            for p in points {
                (p.x, p.y).hash(h);
            }
            controls.len().hash(h);
            for c in controls {
                c.map(|pt| (pt.x, pt.y)).hash(h);
            }
            (color.r, color.g, color.b, color.a).hash(h);
            thickness.to_bits().hash(h);
            (*line_style as u8).hash(h);
        }
        Annotation::Pen {
            points,
            color,
            thickness,
            line_style,
        } => {
            2u8.hash(h);
            points.len().hash(h);
            for p in points {
                (p.x, p.y).hash(h);
            }
            (color.r, color.g, color.b, color.a).hash(h);
            thickness.to_bits().hash(h);
            (*line_style as u8).hash(h);
        }
        Annotation::Text {
            pos,
            text,
            color,
            font_size,
            bold,
            italic,
            outline,
        } => {
            3u8.hash(h);
            (pos.x, pos.y, font_size, bold, italic, outline).hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
            text.hash(h);
        }
        Annotation::Step {
            center,
            number,
            format,
            color,
            size,
        } => {
            4u8.hash(h);
            (center.x, center.y, number, *format as u8, size).hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
        }
        Annotation::Mosaic {
            mode,
            rect,
            points,
            brush_radius,
            effect,
            strength,
        } => {
            5u8.hash(h);
            (*mode as u8, *effect as u8, strength).hash(h);
            (rect.x, rect.y, rect.width, rect.height).hash(h);
            brush_radius.to_bits().hash(h);
            points.len().hash(h);
            for p in points {
                (p.x, p.y).hash(h);
            }
        }
        Annotation::Watermark {
            text,
            color,
            font_size,
            opacity,
            angle_deg,
            spacing,
            offset_x,
            offset_y,
        } => {
            7u8.hash(h);
            text.hash(h);
            (color.r, color.g, color.b, color.a).hash(h);
            (font_size, opacity, angle_deg, spacing, offset_x, offset_y).hash(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_edit_centers_caret_on_click_and_updates_when_resizing() {
        let mut canvas = AnnotationCanvas::default();
        canvas.select_tool(ToolKind::Text);
        let click = PhysicalPoint::new(200, 300);
        canvas.begin_draw(click);

        let edit = canvas.editing_text.as_ref().expect("editing_text active");
        assert_eq!(edit.anchor, click);
        assert!(
            edit.pos.y < click.y,
            "top-left render origin should sit above clicked caret center"
        );

        let pos_default = edit.pos.y;
        canvas.set_thickness_value(64.0);
        let pos_64 = canvas.editing_text.as_ref().unwrap().pos.y;
        assert!(
            pos_64 < pos_default,
            "larger font size must shift render origin higher to keep caret centered on click"
        );
    }
}
