//! 截图蒙层合成与增量脏区渲染调度模块。
//!
//! 职责划分：
//! - `mod.rs`：维护显示器原图/压暗底图缓存（[`MonitorCache`]）与跨帧 8 图层增量脏区引擎
//!   （[`render_monitor_incremental`]），通过不动点脏区传播与局部矩形合并，将 4K 拖拽单帧耗时降至亚毫秒级；
//! - [`surface`]：32 位 BGRA 软件像素画布与抗锯齿 SDF 基础绘图原语；
//! - [`toolbar`]：主工具栏、下拉切换菜单、二级样式条、滑块弹层及活动图形/折线控点；
//! - [`color_picker`]：PixPin 风格标注调色板浮窗（SV 方格、色相/透明度滑轨、吸管与格式输入）；
//! - [`overlays`]：选区边框/手柄/尺寸胶囊、自动避让快捷键提示卡、像素放大镜与屏幕像素标尺。

mod color_picker;
mod overlays;
mod surface;
mod toolbar;

pub(crate) use crate::icons::draw_toolbar_icon;
pub(crate) use overlays::compute_region_pill_local_rect;
pub(crate) use surface::Surface;
pub(crate) use toolbar::{draw_chevron, draw_toolbar_grip};

use rustpin_core::{CapturedFrame, MonitorInfo, PhysicalPoint, PhysicalRect, Rgba};

use crate::canvas::{
    ArrowStyle, LineStyle, MosaicEffect, ShapeKind, StepFormat, StrokeMode, ToolKind,
};
use crate::color_picker::{PickerColorFormat, PickerFocus, PickerHit};
use crate::session::{
    ArrowHit, CaptureSession, ColorFormat, DragMode, PolylineHit, PopupLayout, ShapeHit,
    StylePopover, StyleWidget, ToolbarAction, ToolbarMenu,
};
use crate::size_editor::{SizeEditorHit, SizeField};
use crate::text::TextRun;

use self::color_picker::{collect_color_picker_bounds, draw_color_picker};

use self::overlays::{
    collect_region_frame_bounds, collect_ruler_bounds, collect_size_editor_bounds,
    compute_shortcut_guide_layout, draw_magnifier, draw_pixel_ruler, draw_region_frame,
    draw_shortcut_guide, draw_shortcut_guide_with_layout, draw_size_editor, magnifier_panel_rect,
};
use self::toolbar::{
    collect_active_shape_bounds, collect_arrow_handle_bounds, collect_mosaic_rect_bounds,
    collect_polyline_handle_bounds, collect_style_bar_bounds, collect_toolbar_bounds,
    draw_active_shape_handles, draw_style_bar, draw_toolbar,
};
/// 预计算单块显示器的压暗底图，原始高亮像素直接从 `session.snapshot` 零拷贝读取，
/// 兼顾高刷屏拖拽纯 memcpy 流畅度与较低截屏峰值内存（省去一整份全屏原图副本）。
pub struct MonitorCache {
    veiled_bgra: Vec<u8>,
    src_x0: usize,
    src_y0: usize,
}

impl MonitorCache {
    pub fn build(snapshot: &CapturedFrame, monitor: &MonitorInfo) -> Self {
        let mb = monitor.bounds;
        let w = mb.width as usize;
        let h = mb.height as usize;
        let src_x0 = (mb.x - snapshot.bounds.x).max(0) as usize;
        let src_y0 = (mb.y - snapshot.bounds.y).max(0) as usize;
        let byte_len = w * h * 4;

        let mut veiled_bgra = vec![0u8; byte_len];

        for y in 0..h {
            let Some(src_row) = snapshot.row_bytes((src_y0 + y) as u32) else {
                continue;
            };
            let src_slice = &src_row[src_x0 * 4..(src_x0 + w) * 4];
            let dst_range = y * w * 4..(y + 1) * w * 4;
            for (&[b, g, r, _], d) in src_slice
                .as_chunks::<4>()
                .0
                .iter()
                .zip(veiled_bgra[dst_range].as_chunks_mut::<4>().0.iter_mut())
            {
                *d = [
                    ((b as u32 * 138) >> 8) as u8,
                    ((g as u32 * 138) >> 8) as u8,
                    ((r as u32 * 138) >> 8) as u8,
                    255,
                ];
            }
        }

        Self {
            veiled_bgra,
            src_x0,
            src_y0,
        }
    }
}

/// 增量渲染输出：本帧需要绘制的 GDI 文本列表，以及本帧实际发生像素变化的显示器局部脏区列表。
pub struct RenderOutput {
    pub texts: Vec<TextRun>,
    pub dirty_rects: Vec<PhysicalRect>,
    pub full_redraw: bool,
}

const LAYER_COUNT: usize = 11;
const LAYER_CANVAS: usize = 0;
const LAYER_REGION: usize = 1;
const LAYER_SHAPE_HANDLES: usize = 2;
const LAYER_TOOLBAR: usize = 3;
const LAYER_STYLE_BAR: usize = 4;
const LAYER_RULER: usize = 5;
const LAYER_GUIDE: usize = 6;
const LAYER_MAGNIFIER: usize = 7;
const LAYER_COLOR_PICKER: usize = 8;
const LAYER_SIZE_EDITOR: usize = 9;
const LAYER_BRUSH_CURSOR: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
enum LayerKey {
    None,
    Canvas {
        selection_local: PhysicalRect,
        fingerprint: u64,
    },
    Region {
        rect: PhysicalRect,
        with_handles: bool,
        badge_highlighted: bool,
        show_pill: bool,
    },
    ShapeHandles {
        kind: ShapeKind,
        rect: PhysicalRect,
        corner_radius_bits: u32,
        dragging: bool,
        hovering_corner: bool,
    },
    MosaicRectHandles {
        rect: PhysicalRect,
    },
    ArrowHandles {
        start: PhysicalPoint,
        end: PhysicalPoint,
        control: Option<PhysicalPoint>,
        hovering_curve: bool,
    },
    PolylineHandles {
        points: Vec<PhysicalPoint>,
        controls: Vec<Option<PhysicalPoint>>,
        is_draft: bool,
        hovering_curve: Option<usize>,
    },
    Toolbar {
        bar_rect: PhysicalRect,
        active_tool: Option<ToolKind>,
        arrow_group_tool: ToolKind,
        text_group_tool: ToolKind,
        toolbar_menu: ToolbarMenu,
        hovered_action: Option<ToolbarAction>,
        can_undo: bool,
        has_qr: bool,
        qr_text: String,
        qr_is_url: bool,
        qr_index: usize,
        qr_total: usize,
        qr_copied: bool,
    },
    StyleBar {
        bar_rect: PhysicalRect,
        tool: ToolKind,
        hovered_style: Option<StyleWidget>,
        popover: StylePopover,
        palette: [Rgba; 6],
        color: Rgba,
        thickness_bits: u32,
        shape_kind: ShapeKind,
        shape_filled: bool,
        shape_corner_radius: u32,
        line_style: LineStyle,
        arrow_style: ArrowStyle,
        text_size: u32,
        text_bold: bool,
        text_italic: bool,
        text_outline: bool,
        watermark_text: String,
        watermark_size: u32,
        watermark_opacity: u8,
        watermark_angle: i32,
        watermark_spacing: u32,
        editing_watermark: bool,
        step_format: StepFormat,
        step_size: u32,
        next_step: u32,
        mosaic_mode: StrokeMode,
        mosaic_effect: MosaicEffect,
        mosaic_strength: u32,
        mosaic_brush_size: u32,
        eraser_mode: StrokeMode,
        eraser_size: u32,
        preset_hover_idx: Option<usize>,
        active_shape_max_r: u32,
    },
    Ruler {
        selection_local: Option<PhysicalRect>,
        cursor_local: Option<PhysicalPoint>,
    },
    Guide {
        panel_rect: PhysicalRect,
        snap_window_only: bool,
    },
    Magnifier {
        panel_rect: PhysicalRect,
        cursor: PhysicalPoint,
        color_format: ColorFormat,
    },
    ColorPicker {
        origin: PhysicalPoint,
        hue_bits: u32,
        sat_bits: u32,
        val_bits: u32,
        alpha: u8,
        format: PickerColorFormat,
        format_menu_open: bool,
        focus: PickerFocus,
        color_text: String,
        alpha_text: String,
        select_all_pending: bool,
        hovered: Option<PickerHit>,
    },
    SizeEditor {
        panel_rect: PhysicalRect,
        w_text: String,
        h_text: String,
        x_text: String,
        y_text: String,
        focus: SizeField,
        sel_anchor: usize,
        caret: usize,
        hovered: Option<SizeEditorHit>,
    },
    BrushCursor {
        cursor_local: PhysicalPoint,
        radius_bits: u32,
    },
}

/// 单块显示器的跨帧增量渲染状态：记录上一帧高光区域与各叠加层的外包矩形和内容指纹，
/// 仅恢复与重绘真正变化或被波及的区域，消除高分屏选区拖拽时的全屏拷贝与全屏 BitBlt 掉帧。
pub struct MonitorRenderState {
    initialized: bool,
    prev_highlight: Option<PhysicalRect>,
    prev_keys: [LayerKey; LAYER_COUNT],
    prev_rects: [Vec<PhysicalRect>; LAYER_COUNT],
}

impl Default for MonitorRenderState {
    fn default() -> Self {
        Self {
            initialized: false,
            prev_highlight: None,
            prev_keys: std::array::from_fn(|_| LayerKey::None),
            prev_rects: std::array::from_fn(|_| Vec::new()),
        }
    }
}

pub fn render_monitor(
    session: &CaptureSession,
    monitor: &MonitorInfo,
    cache: &MonitorCache,
    dst_bgra: &mut [u8],
) -> Vec<TextRun> {
    let mb = monitor.bounds;
    let w = mb.width as usize;
    let h = mb.height as usize;
    let scale = monitor.scale_factor().clamp(1.0, 3.0);

    blit_cached_background(session, mb, cache, dst_bgra);

    if let Some(sel) = session.selection {
        session.render_annotations(dst_bgra, mb, sel);
    }

    let mut surface = Surface {
        width: w,
        height: h,
        bgra: dst_bgra,
    };
    let mut texts = Vec::with_capacity(5);

    if let Some((rect, with_handles)) = session.region_frame() {
        let show_pill = session.size_editor.is_none();
        let badge_highlighted = with_handles && session.hovered_size_badge && show_pill;
        draw_region_frame(
            &mut surface,
            rect,
            mb,
            scale,
            with_handles,
            badge_highlighted,
            show_pill,
            &session.region_label(rect),
            &mut texts,
        );
    }
    if session.selection.is_some() {
        draw_active_shape_handles(&mut surface, session, mb, scale, &mut texts);
        draw_toolbar(&mut surface, session, mb, scale, &mut texts);
        draw_style_bar(&mut surface, session, mb, scale, &mut texts);
    }

    if session.show_ruler {
        draw_pixel_ruler(&mut surface, session, mb, scale, &mut texts);
    }

    let magnifier_rect = if session.show_magnifier() && mb.contains(session.cursor) {
        Some(magnifier_panel_rect(session, mb, scale))
    } else {
        None
    };

    if session.show_shortcut_guide() && mb.contains(session.cursor) {
        draw_shortcut_guide(&mut surface, session, mb, scale, magnifier_rect, &mut texts);
    }

    if let Some(panel_rect) = magnifier_rect {
        draw_magnifier(&mut surface, session, mb, panel_rect, scale, &mut texts);
    }

    if let Some(picker) = &session.color_picker {
        draw_color_picker(&mut surface, picker, mb, &mut texts);
    }

    if let Some(editor) = &session.size_editor {
        draw_size_editor(&mut surface, editor, mb, &mut texts);
    }

    if let Some((cursor_local, radius)) = brush_cursor_spec(session, mb) {
        draw_brush_cursor(&mut surface, cursor_local, radius, scale);
    }

    texts
}

/// 增量脏区渲染入口：首帧执行全屏绘制并建立图层状态，后续帧仅更新高光差集与发生变更/被波及的叠加层，
/// 返回本帧需要绘制的 GDI 文本及局部 `BitBlt` 脏区列表，像素输出与全量渲染完全一致。
pub fn render_monitor_incremental(
    session: &CaptureSession,
    monitor: &MonitorInfo,
    cache: &MonitorCache,
    dst_bgra: &mut [u8],
    state: &mut MonitorRenderState,
) -> RenderOutput {
    let mb = monitor.bounds;
    let w = mb.width as usize;
    let h = mb.height as usize;
    let mon_local = PhysicalRect::new(0, 0, mb.width, mb.height);
    let scale = monitor.scale_factor().clamp(1.0, 3.0);

    let curr_highlight = session
        .active_highlight()
        .and_then(|s| s.intersect(&mb))
        .map(|s| PhysicalRect::new(s.x - mb.x, s.y - mb.y, s.width, s.height));

    let magnifier_rect = if session.show_magnifier() && mb.contains(session.cursor) {
        Some(magnifier_panel_rect(session, mb, scale))
    } else {
        None
    };

    let guide_layout = if session.show_shortcut_guide() && mb.contains(session.cursor) {
        compute_shortcut_guide_layout(session, mb, scale, magnifier_rect)
    } else {
        None
    };

    let mut curr_keys: [LayerKey; LAYER_COUNT] = std::array::from_fn(|_| LayerKey::None);
    let mut curr_rects: [Vec<PhysicalRect>; LAYER_COUNT] = std::array::from_fn(|_| Vec::new());

    // 0: 标注画布层
    if let Some(sel) = session.selection {
        if session.canvas.has_renderables() {
            if let Some(inter) = sel.intersect(&mb) {
                let sel_local =
                    PhysicalRect::new(inter.x - mb.x, inter.y - mb.y, inter.width, inter.height);
                curr_keys[LAYER_CANVAS] = LayerKey::Canvas {
                    selection_local: sel_local,
                    fingerprint: session.canvas.render_fingerprint(),
                };
                curr_rects[LAYER_CANVAS].push(sel_local);
            }
        }
    }

    // 1: 选区/吸附边框、8 点手柄与尺寸胶囊层
    let region_target = session.region_frame();
    if let Some((rect, with_handles)) = region_target {
        let show_pill = session.size_editor.is_none();
        let badge_highlighted = with_handles && session.hovered_size_badge && show_pill;
        curr_keys[LAYER_REGION] = LayerKey::Region {
            rect,
            with_handles,
            badge_highlighted,
            show_pill,
        };
        collect_region_frame_bounds(
            rect,
            mb,
            scale,
            with_handles,
            show_pill,
            &session.region_label(rect),
            mon_local,
            &mut curr_rects[LAYER_REGION],
        );
    }

    // 2: 活动图形缩放与圆角控点层 / 折线顶点控点层
    if session.selection.is_some() {
        if let Some((kind, rect, corner_radius)) = session.canvas.active_shape() {
            if rect.intersect(&mb).is_some() {
                let dragging = session.drag == DragMode::AdjustingCornerRadius;
                let hovering_corner = kind == ShapeKind::Rect
                    && (dragging
                        || session.hit_active_shape(session.cursor)
                            == Some(ShapeHit::CornerRadius));
                curr_keys[LAYER_SHAPE_HANDLES] = LayerKey::ShapeHandles {
                    kind,
                    rect,
                    corner_radius_bits: corner_radius.to_bits(),
                    dragging,
                    hovering_corner,
                };
                collect_active_shape_bounds(
                    session,
                    kind,
                    rect,
                    corner_radius,
                    mb,
                    scale,
                    mon_local,
                    &mut curr_rects[LAYER_SHAPE_HANDLES],
                );
            }
        } else if let Some(mrect) = session.canvas.active_mosaic_rect() {
            if mrect.intersect(&mb).is_some() {
                curr_keys[LAYER_SHAPE_HANDLES] = LayerKey::MosaicRectHandles { rect: mrect };
                collect_mosaic_rect_bounds(
                    mrect,
                    mb,
                    scale,
                    mon_local,
                    &mut curr_rects[LAYER_SHAPE_HANDLES],
                );
            }
        } else if let Some((start, end, control)) = session.canvas.active_arrow() {
            let hovering_curve = session.drag == DragMode::BendingArrow
                || session.hit_active_arrow(session.cursor) == Some(ArrowHit::CurveControl);
            curr_keys[LAYER_SHAPE_HANDLES] = LayerKey::ArrowHandles {
                start,
                end,
                control,
                hovering_curve,
            };
            collect_arrow_handle_bounds(
                start,
                end,
                control,
                mb,
                scale,
                mon_local,
                &mut curr_rects[LAYER_SHAPE_HANDLES],
            );
        } else if let Some(pd) = &session.canvas.polyline_draft {
            curr_keys[LAYER_SHAPE_HANDLES] = LayerKey::PolylineHandles {
                points: pd.points.clone(),
                controls: Vec::new(),
                is_draft: true,
                hovering_curve: None,
            };
            collect_polyline_handle_bounds(
                &pd.points,
                &[],
                true,
                mb,
                scale,
                mon_local,
                &mut curr_rects[LAYER_SHAPE_HANDLES],
            );
        } else if let Some((pts, ctrls)) = session.canvas.active_polyline_with_controls() {
            let hovering_curve = match session.drag {
                DragMode::BendingPolylineSegment { seg_index } => Some(seg_index),
                _ => match session.hit_active_polyline(session.cursor) {
                    Some(PolylineHit::CurveControl(idx)) => Some(idx),
                    _ => None,
                },
            };
            curr_keys[LAYER_SHAPE_HANDLES] = LayerKey::PolylineHandles {
                points: pts.to_vec(),
                controls: ctrls.to_vec(),
                is_draft: false,
                hovering_curve,
            };
            collect_polyline_handle_bounds(
                pts,
                ctrls,
                false,
                mb,
                scale,
                mon_local,
                &mut curr_rects[LAYER_SHAPE_HANDLES],
            );
        }
    }

    // 3: 主工具栏 + 悬浮气泡 / 下拉切换菜单层
    if session.selection.is_some() {
        if let Some(layout) = session.toolbar_layout() {
            if layout.bar_rect.intersect(&mb).is_some() {
                let (qr_text, qr_is_url, qr_index, qr_total, qr_copied) =
                    if session.toolbar_menu == ToolbarMenu::Qr {
                        session
                            .current_qr()
                            .map(|qr| {
                                (
                                    qr.text.clone(),
                                    qr.is_url,
                                    session.qr_index,
                                    session.qr_results.len(),
                                    session.qr_copied,
                                )
                            })
                            .unwrap_or_default()
                    } else {
                        Default::default()
                    };
                curr_keys[LAYER_TOOLBAR] = LayerKey::Toolbar {
                    bar_rect: layout.bar_rect,
                    active_tool: session.canvas.active_tool,
                    arrow_group_tool: session.arrow_group_tool,
                    text_group_tool: session.text_group_tool,
                    toolbar_menu: session.toolbar_menu,
                    hovered_action: session.hovered_action,
                    can_undo: session.canvas.can_undo(),
                    has_qr: layout.qr_button.is_some(),
                    qr_text,
                    qr_is_url,
                    qr_index,
                    qr_total,
                    qr_copied,
                };
                collect_toolbar_bounds(
                    session,
                    &layout,
                    mb,
                    scale,
                    mon_local,
                    &mut curr_rects[LAYER_TOOLBAR],
                );
            }
        }
    }

    // 4: 二级样式条 + 样式弹层
    if session.selection.is_some() {
        if let Some(tool) = session.canvas.active_tool {
            if let Some(layout) = session.style_bar_layout() {
                if layout.bar_rect.intersect(&mb).is_some() {
                    let pop = session.popup_layout();
                    let preset_hover_idx = match &pop {
                        Some(PopupLayout::Slider { presets, .. }) => presets
                            .iter()
                            .position(|&(_, _, pr)| pr.contains(session.cursor)),
                        _ => None,
                    };
                    let active_shape_max_r = session
                        .canvas
                        .active_shape()
                        .filter(|(k, _, _)| *k == ShapeKind::Rect)
                        .map(|(_, r, _)| (r.width.min(r.height) / 2).clamp(1, 200))
                        .unwrap_or(100);
                    let c = &session.canvas;
                    curr_keys[LAYER_STYLE_BAR] = LayerKey::StyleBar {
                        bar_rect: layout.bar_rect,
                        tool,
                        hovered_style: session.hovered_style,
                        popover: session.style_popover,
                        palette: c.palette,
                        color: c.active_display_color(),
                        thickness_bits: c.thickness.to_bits(),
                        shape_kind: c.shape_kind,
                        shape_filled: c.shape_filled,
                        shape_corner_radius: c.shape_corner_radius,
                        line_style: c.line_style,
                        arrow_style: c.arrow_style,
                        text_size: c.text_size,
                        text_bold: c.text_bold,
                        text_italic: c.text_italic,
                        text_outline: c.text_outline,
                        watermark_text: c.watermark_text.clone(),
                        watermark_size: c.watermark_size,
                        watermark_opacity: c.watermark_opacity,
                        watermark_angle: c.watermark_angle,
                        watermark_spacing: c.watermark_spacing,
                        editing_watermark: c.editing_watermark,
                        step_format: c.step_format,
                        step_size: c.step_size,
                        next_step: c.next_step,
                        mosaic_mode: c.mosaic_mode,
                        mosaic_effect: c.mosaic_effect,
                        mosaic_strength: c.mosaic_strength,
                        mosaic_brush_size: c.mosaic_brush_size,
                        eraser_mode: c.eraser_mode,
                        eraser_size: c.eraser_size,
                        preset_hover_idx,
                        active_shape_max_r,
                    };
                    collect_style_bar_bounds(
                        &layout,
                        pop.as_ref(),
                        mb,
                        scale,
                        mon_local,
                        &mut curr_rects[LAYER_STYLE_BAR],
                    );
                }
            }
        }
    }

    // 5: 像素标尺层
    if session.show_ruler {
        if let Some(sel) = session.selection.and_then(|s| s.intersect(&mb)) {
            let sel_local = PhysicalRect::new(sel.x - mb.x, sel.y - mb.y, sel.width, sel.height);
            curr_keys[LAYER_RULER] = LayerKey::Ruler {
                selection_local: Some(sel_local),
                cursor_local: None,
            };
            collect_ruler_bounds(
                Some(sel_local),
                None,
                mb,
                scale,
                mon_local,
                &mut curr_rects[LAYER_RULER],
            );
        } else if mb.contains(session.cursor) {
            let cur_local = PhysicalPoint::new(session.cursor.x - mb.x, session.cursor.y - mb.y);
            curr_keys[LAYER_RULER] = LayerKey::Ruler {
                selection_local: None,
                cursor_local: Some(cur_local),
            };
            collect_ruler_bounds(
                None,
                Some(cur_local),
                mb,
                scale,
                mon_local,
                &mut curr_rects[LAYER_RULER],
            );
        }
    }

    // 6: 全局快捷键提示卡层
    if let Some(gl) = &guide_layout {
        curr_keys[LAYER_GUIDE] = LayerKey::Guide {
            panel_rect: gl.panel_rect,
            snap_window_only: session.snap_window_only,
        };
        if let Some(r) =
            shadow_bounds(gl.panel_rect, (4.0 * scale).round() as i32).intersect(&mon_local)
        {
            curr_rects[LAYER_GUIDE].push(r);
        }
    }

    // 7: 像素放大镜层
    if let Some(panel_rect) = magnifier_rect {
        curr_keys[LAYER_MAGNIFIER] = LayerKey::Magnifier {
            panel_rect,
            cursor: session.cursor,
            color_format: session.color_format,
        };
        if let Some(r) =
            shadow_bounds(panel_rect, (4.0 * scale).round() as i32).intersect(&mon_local)
        {
            curr_rects[LAYER_MAGNIFIER].push(r);
        }
    }

    // 8: 标注调色板浮窗层
    if let Some(picker) = &session.color_picker {
        if !picker.eyedropper_active && picker.layout().panel_rect.intersect(&mb).is_some() {
            curr_keys[LAYER_COLOR_PICKER] = LayerKey::ColorPicker {
                origin: picker.origin,
                hue_bits: picker.hue.to_bits(),
                sat_bits: picker.sat.to_bits(),
                val_bits: picker.val.to_bits(),
                alpha: picker.alpha,
                format: picker.format,
                format_menu_open: picker.format_menu_open,
                focus: picker.focus,
                color_text: picker.color_text.clone(),
                alpha_text: picker.alpha_text.clone(),
                select_all_pending: picker.select_all_pending,
                hovered: picker.hovered,
            };
            collect_color_picker_bounds(picker, mb, mon_local, &mut curr_rects[LAYER_COLOR_PICKER]);
        }
    }

    // 9: 选区尺寸与坐标内联编辑条
    if let Some(editor) = &session.size_editor {
        let panel_rect = editor.layout().panel_rect;
        if panel_rect.intersect(&mb).is_some() {
            curr_keys[LAYER_SIZE_EDITOR] = LayerKey::SizeEditor {
                panel_rect,
                w_text: editor.w_text.clone(),
                h_text: editor.h_text.clone(),
                x_text: editor.x_text.clone(),
                y_text: editor.y_text.clone(),
                focus: editor.focus,
                sel_anchor: editor.sel_anchor,
                caret: editor.caret,
                hovered: editor.hovered,
            };
            collect_size_editor_bounds(editor, mb, mon_local, &mut curr_rects[LAYER_SIZE_EDITOR]);
        }
    }

    // 10: 橡皮擦笔刷范围光标层
    if let Some((cursor_local, radius)) = brush_cursor_spec(session, mb) {
        curr_keys[LAYER_BRUSH_CURSOR] = LayerKey::BrushCursor {
            cursor_local,
            radius_bits: radius.to_bits(),
        };
        let pad = (radius + 2.0 * scale).ceil() as i32;
        push_clamped(
            &mut curr_rects[LAYER_BRUSH_CURSOR],
            PhysicalRect::new(
                cursor_local.x - pad,
                cursor_local.y - pad,
                (pad * 2 + 1) as u32,
                (pad * 2 + 1) as u32,
            ),
            mon_local,
        );
    }

    // 首帧未初始化时执行一次全屏渲染并保存状态。
    if !state.initialized {
        let texts = render_monitor(session, monitor, cache, dst_bgra);
        state.initialized = true;
        state.prev_highlight = curr_highlight;
        state.prev_keys = curr_keys;
        state.prev_rects = curr_rects;
        return RenderOutput {
            texts,
            dirty_rects: vec![mon_local],
            full_redraw: true,
        };
    }

    // Step A: 计算底图高光区域差集（旧高光\新高光 恢复暗底，新高光\旧高光 恢复原图）。
    let mut dirty: Vec<PhysicalRect> = Vec::with_capacity(24);
    let mut to_veil = [PhysicalRect::default(); 4];
    let mut to_veil_len = 0usize;
    let mut to_raw = [PhysicalRect::default(); 4];
    let mut to_raw_len = 0usize;

    if state.prev_highlight != curr_highlight {
        match (state.prev_highlight, curr_highlight) {
            (Some(prev), Some(curr)) => {
                to_veil_len = rect_subtract_stack(prev, curr, &mut to_veil);
                to_raw_len = rect_subtract_stack(curr, prev, &mut to_raw);
            }
            (Some(prev), None) => {
                to_veil[0] = prev;
                to_veil_len = 1;
            }
            (None, Some(curr)) => {
                to_raw[0] = curr;
                to_raw_len = 1;
            }
            (None, None) => {}
        }
        for &r in &to_veil[..to_veil_len] {
            dirty.push(r);
        }
        for &r in &to_raw[..to_raw_len] {
            dirty.push(r);
        }
    }

    // Step B: 标记内容发生变化的图层，并通过不动点传播所有与脏区相交的未变图层，保证严格画家顺序。
    let mut redraw = [false; LAYER_COUNT];
    for i in 0..LAYER_COUNT {
        if curr_keys[i] != state.prev_keys[i] {
            redraw[i] = true;
            dirty.extend_from_slice(&state.prev_rects[i]);
            dirty.extend_from_slice(&curr_rects[i]);
        }
    }

    loop {
        let mut expanded = false;
        for i in 0..LAYER_COUNT {
            if redraw[i] || state.prev_rects[i].is_empty() {
                continue;
            }
            if rects_any_intersect(&state.prev_rects[i], &dirty) {
                redraw[i] = true;
                dirty.extend_from_slice(&state.prev_rects[i]);
                dirty.extend_from_slice(&curr_rects[i]);
                expanded = true;
            }
        }
        if !expanded {
            break;
        }
    }

    if dirty.is_empty() {
        return RenderOutput {
            texts: Vec::new(),
            dirty_rects: Vec::new(),
            full_redraw: false,
        };
    }

    // Step C: 先同步底图高光差集，再把所有待重绘图层的旧区域恢复为本帧干净底图。
    for &r in &to_veil[..to_veil_len] {
        copy_rect_from_slice(dst_bgra, &cache.veiled_bgra, w, r);
    }
    for &r in &to_raw[..to_raw_len] {
        copy_rect_from_snapshot(dst_bgra, &session.snapshot, cache, w, r);
    }
    for i in 0..LAYER_COUNT {
        if redraw[i] {
            for &r in &state.prev_rects[i] {
                restore_base_rect(dst_bgra, &session.snapshot, cache, w, curr_highlight, r);
            }
        }
    }

    // Step D: 按严格画家顺序 0..LAYER_COUNT 仅重绘标记为 redraw 的图层。
    let mut texts = Vec::with_capacity(8);

    if redraw[LAYER_CANVAS] {
        if let Some(sel) = session.selection {
            if session.canvas.has_renderables() {
                session.render_annotations(dst_bgra, mb, sel);
            }
        }
    }

    let mut surface = Surface {
        width: w,
        height: h,
        bgra: dst_bgra,
    };

    if redraw[LAYER_REGION] {
        if let Some((rect, with_handles)) = region_target {
            let show_pill = session.size_editor.is_none();
            let badge_highlighted = with_handles && session.hovered_size_badge && show_pill;
            draw_region_frame(
                &mut surface,
                rect,
                mb,
                scale,
                with_handles,
                badge_highlighted,
                show_pill,
                &session.region_label(rect),
                &mut texts,
            );
        }
    }
    if redraw[LAYER_SHAPE_HANDLES] && session.selection.is_some() {
        draw_active_shape_handles(&mut surface, session, mb, scale, &mut texts);
    }
    if redraw[LAYER_TOOLBAR] && session.selection.is_some() {
        draw_toolbar(&mut surface, session, mb, scale, &mut texts);
    }
    if redraw[LAYER_STYLE_BAR] && session.selection.is_some() {
        draw_style_bar(&mut surface, session, mb, scale, &mut texts);
    }
    if redraw[LAYER_RULER] && session.show_ruler {
        draw_pixel_ruler(&mut surface, session, mb, scale, &mut texts);
    }
    if redraw[LAYER_GUIDE] {
        if let Some(gl) = &guide_layout {
            draw_shortcut_guide_with_layout(&mut surface, gl, scale, &mut texts);
        }
    }
    if redraw[LAYER_MAGNIFIER] {
        if let Some(panel_rect) = magnifier_rect {
            draw_magnifier(&mut surface, session, mb, panel_rect, scale, &mut texts);
        }
    }
    if redraw[LAYER_COLOR_PICKER] {
        if let Some(picker) = &session.color_picker {
            draw_color_picker(&mut surface, picker, mb, &mut texts);
        }
    }
    if redraw[LAYER_SIZE_EDITOR] {
        if let Some(editor) = &session.size_editor {
            draw_size_editor(&mut surface, editor, mb, &mut texts);
        }
    }
    if redraw[LAYER_BRUSH_CURSOR] {
        if let Some((cursor_local, radius)) = brush_cursor_spec(session, mb) {
            draw_brush_cursor(&mut surface, cursor_local, radius, scale);
        }
    }

    state.prev_highlight = curr_highlight;
    state.prev_keys = curr_keys;
    state.prev_rects = curr_rects;

    let dirty_rects = coalesce_dirty_rects(dirty, mon_local);
    let full_redraw = dirty_rects.len() == 1 && dirty_rects[0] == mon_local;

    RenderOutput {
        texts,
        dirty_rects,
        full_redraw,
    }
}

/// 橡皮擦笔刷模式下的范围光标：返回（显示器本地光标坐标、擦除半径）。
/// 光标不在当前显示器或被 UI 控件覆盖时隐藏（判定与 `WM_SETCURSOR` 共用 `brush_cursor_at`）。
fn brush_cursor_spec(session: &CaptureSession, mb: PhysicalRect) -> Option<(PhysicalPoint, f32)> {
    let pt = session.cursor;
    if !mb.contains(pt) || !session.brush_cursor_at(pt) {
        return None;
    }
    Some((
        PhysicalPoint::new(pt.x - mb.x, pt.y - mb.y),
        session.canvas.eraser_size as f32 * 0.5,
    ))
}

/// 绘制橡皮擦范围光标：圆环 + 中心短十字准星（中心留空标出精确落点），
/// 深色外描边叠加白色内描边，任意底色上均清晰可见。
fn draw_brush_cursor(
    surface: &mut Surface<'_>,
    cursor_local: PhysicalPoint,
    radius: f32,
    scale: f32,
) {
    let cx = cursor_local.x as f32;
    let cy = cursor_local.y as f32;
    let line = (1.2 * scale).max(1.0);
    surface.stroke_circle(
        cx,
        cy,
        radius + line * 0.75,
        line * 2.0,
        Rgba::new(0, 0, 0, 110),
    );
    surface.stroke_circle(cx, cy, radius, line, Rgba::new(0xFF, 0xFF, 0xFF, 0xE6));

    let arm = (radius * 0.6).clamp(2.5, 8.0 * scale);
    let gap = (arm * 0.3).max(1.0);
    for (thickness, color) in [
        (line + 1.2, Rgba::new(0, 0, 0, 120)),
        (line, Rgba::new(0xFF, 0xFF, 0xFF, 0xE6)),
    ] {
        for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            surface.draw_line_aa(
                cx + dx * gap,
                cy + dy * gap,
                cx + dx * arm,
                cy + dy * arm,
                thickness,
                color,
            );
        }
    }
}

#[inline]
fn shadow_bounds(r: PhysicalRect, offset_y: i32) -> PhysicalRect {
    let left = r.x - 8;
    let top = (r.y + offset_y - 4).min(r.y - 2);
    let right = r.right() + 8;
    let bottom = (r.bottom() + offset_y + 10).max(r.bottom() + 2);
    PhysicalRect::new(
        left,
        top,
        (right - left).max(0) as u32,
        (bottom - top).max(0) as u32,
    )
}

#[inline]
fn push_clamped(out: &mut Vec<PhysicalRect>, r: PhysicalRect, bounds: PhysicalRect) {
    if let Some(inter) = r.intersect(&bounds) {
        if inter.width > 0 && inter.height > 0 {
            out.push(inter);
        }
    }
}

#[inline]
fn copy_rect_from_slice(dst: &mut [u8], src: &[u8], width_px: usize, r: PhysicalRect) {
    if r.width == 0 || r.height == 0 {
        return;
    }
    let stride = width_px * 4;
    let x0 = r.x as usize * 4;
    let x1 = r.right() as usize * 4;
    for y in r.y as usize..r.bottom() as usize {
        let off = y * stride;
        dst[off + x0..off + x1].copy_from_slice(&src[off + x0..off + x1]);
    }
}

/// 计算矩形差集 `a \ b`，最多产生 4 个互不重叠的子矩形（零堆分配）。
fn rect_subtract_stack(a: PhysicalRect, b: PhysicalRect, out: &mut [PhysicalRect; 4]) -> usize {
    let Some(inter) = a.intersect(&b) else {
        if a.width > 0 && a.height > 0 {
            out[0] = a;
            return 1;
        }
        return 0;
    };
    let mut n = 0;
    if inter.y > a.y {
        out[n] = PhysicalRect::new(a.x, a.y, a.width, (inter.y - a.y) as u32);
        n += 1;
    }
    if a.bottom() > inter.bottom() {
        out[n] = PhysicalRect::new(
            a.x,
            inter.bottom(),
            a.width,
            (a.bottom() - inter.bottom()) as u32,
        );
        n += 1;
    }
    if inter.x > a.x {
        out[n] = PhysicalRect::new(a.x, inter.y, (inter.x - a.x) as u32, inter.height);
        n += 1;
    }
    if a.right() > inter.right() {
        out[n] = PhysicalRect::new(
            inter.right(),
            inter.y,
            (a.right() - inter.right()) as u32,
            inter.height,
        );
        n += 1;
    }
    n
}

#[inline]
fn copy_rect_from_snapshot(
    dst: &mut [u8],
    snapshot: &CapturedFrame,
    cache: &MonitorCache,
    dst_width_px: usize,
    r: PhysicalRect,
) {
    if r.width == 0 || r.height == 0 {
        return;
    }
    let dst_stride = dst_width_px * 4;
    let src_stride = snapshot.width() as usize * 4;
    let dst_x0 = r.x as usize * 4;
    let src_x0 = (cache.src_x0 + r.x as usize) * 4;
    let row_bytes = r.width as usize * 4;
    for y in r.y as usize..r.bottom() as usize {
        let dst_off = y * dst_stride + dst_x0;
        let src_off = (cache.src_y0 + y) * src_stride + src_x0;
        dst[dst_off..dst_off + row_bytes]
            .copy_from_slice(&snapshot.bgra[src_off..src_off + row_bytes]);
    }
}

fn restore_base_rect(
    dst: &mut [u8],
    snapshot: &CapturedFrame,
    cache: &MonitorCache,
    width_px: usize,
    curr_highlight: Option<PhysicalRect>,
    r: PhysicalRect,
) {
    if let Some(hl) = curr_highlight {
        if let Some(inter) = r.intersect(&hl) {
            copy_rect_from_snapshot(dst, snapshot, cache, width_px, inter);
        }
        let mut strips = [PhysicalRect::default(); 4];
        let n = rect_subtract_stack(r, hl, &mut strips);
        for &s in &strips[..n] {
            copy_rect_from_slice(dst, &cache.veiled_bgra, width_px, s);
        }
    } else {
        copy_rect_from_slice(dst, &cache.veiled_bgra, width_px, r);
    }
}

#[inline]
fn rects_any_intersect(a: &[PhysicalRect], b: &[PhysicalRect]) -> bool {
    for ra in a {
        for rb in b {
            if ra.intersect(rb).is_some() {
                return true;
            }
        }
    }
    false
}

#[inline]
fn rect_union(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = a.right().max(b.right());
    let y1 = a.bottom().max(b.bottom());
    PhysicalRect::new(x0, y0, (x1 - x0) as u32, (y1 - y0) as u32)
}

/// 合并重叠或紧邻的局部脏区，减少 `BitBlt` 调用次数，同时避免将远距离小块错误合并为全屏大块。
fn coalesce_dirty_rects(raw: Vec<PhysicalRect>, bounds: PhysicalRect) -> Vec<PhysicalRect> {
    let mut list: Vec<PhysicalRect> = Vec::with_capacity(raw.len());
    for r in raw {
        if let Some(clamped) = r.intersect(&bounds) {
            if clamped.width > 0 && clamped.height > 0 {
                list.push(clamped);
            }
        }
    }
    if list.len() <= 1 {
        return list;
    }

    // 贪心合并：仅当两个矩形重叠，或合并后新增浪费面积很小（<= 8192 px）时合并。
    let mut changed = true;
    while changed && list.len() > 1 {
        changed = false;
        'outer: for i in 0..list.len() {
            for j in (i + 1)..list.len() {
                let a = list[i];
                let b = list[j];
                let u = rect_union(a, b);
                let ua = u.width as u64 * u.height as u64;
                let sa = a.width as u64 * a.height as u64 + b.width as u64 * b.height as u64;
                if a.intersect(&b).is_some() || ua <= sa + 8192 {
                    list[i] = u;
                    list.swap_remove(j);
                    changed = true;
                    break 'outer;
                }
            }
        }
    }

    let total_area: u64 = list.iter().map(|r| r.width as u64 * r.height as u64).sum();
    let full_area = bounds.width as u64 * bounds.height as u64;
    if total_area * 100 >= full_area * 65 {
        return vec![bounds];
    }
    list
}

fn blit_cached_background(
    session: &CaptureSession,
    mb: PhysicalRect,
    cache: &MonitorCache,
    dst_bgra: &mut [u8],
) {
    dst_bgra.copy_from_slice(&cache.veiled_bgra);

    let Some(sel) = session.active_highlight().and_then(|s| s.intersect(&mb)) else {
        return;
    };

    let local = PhysicalRect::new(sel.x - mb.x, sel.y - mb.y, sel.width, sel.height);
    copy_rect_from_snapshot(dst_bgra, &session.snapshot, cache, mb.width as usize, local);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_render_matches_full_render_pixel_for_pixel() {
        use rustpin_platform::SnapWindow;
        let bounds = PhysicalRect::new(0, 0, 1280, 800);
        let mut pixels = vec![0u8; 1280 * 800 * 4];
        for y in 0..800usize {
            for x in 0..1280usize {
                let off = (y * 1280 + x) * 4;
                pixels[off] = (x % 251) as u8;
                pixels[off + 1] = (y % 241) as u8;
                pixels[off + 2] = ((x + y) % 233) as u8;
                pixels[off + 3] = 255;
            }
        }
        let frame = CapturedFrame::new(bounds, pixels).unwrap();
        let monitor = MonitorInfo {
            id: 0,
            name: "Test".into(),
            bounds,
            dpi: 120,
            is_primary: true,
        };
        let mut session = CaptureSession::new(
            frame,
            vec![monitor.clone()],
            vec![SnapWindow {
                hwnd: 1,
                bounds: PhysicalRect::new(120, 80, 900, 620),
                elements: vec![
                    PhysicalRect::new(140, 100, 320, 400),
                    PhysicalRect::new(500, 120, 460, 460),
                ],
            }],
            PhysicalPoint::new(600, 300),
        );
        let cache = MonitorCache::build(&session.snapshot, &monitor);
        let mut inc_buf = vec![0u8; 1280 * 800 * 4];
        let mut ref_buf = vec![0u8; 1280 * 800 * 4];
        let mut state = MonitorRenderState::default();

        let assert_step = |step: &str,
                           session: &CaptureSession,
                           inc_buf: &mut [u8],
                           ref_buf: &mut [u8],
                           state: &mut MonitorRenderState| {
            let prev_snapshot = inc_buf.to_vec();
            let out = render_monitor_incremental(session, &monitor, &cache, inc_buf, state);
            let _ = render_monitor(session, &monitor, &cache, ref_buf);
            assert_eq!(inc_buf, ref_buf, "pixel mismatch at step: {step}");

            // 验证每一颗实际发生变化的像素均落入返回的 dirty_rects 中，保证局部 BitBlt 无残影。
            for y in 0..800i32 {
                let row = y as usize * 1280 * 4;
                if inc_buf[row..row + 1280 * 4] == prev_snapshot[row..row + 1280 * 4] {
                    continue;
                }
                for x in 0..1280i32 {
                    let off = row + x as usize * 4;
                    if inc_buf[off..off + 4] != prev_snapshot[off..off + 4] {
                        let pt = PhysicalPoint::new(x, y);
                        assert!(
                            out.dirty_rects.iter().any(|r| r.contains(pt)),
                            "changed pixel ({x}, {y}) missing from dirty_rects at step: {step}"
                        );
                    }
                }
            }
        };

        // 1. 首帧 + 悬停在吸附区域间切换 + 触发快捷键卡避让
        assert_step("initial", &session, &mut inc_buf, &mut ref_buf, &mut state);
        session.on_mouse_move(PhysicalPoint::new(620, 310));
        assert_step(
            "hover-same-snap",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_mouse_move(PhysicalPoint::new(200, 200));
        assert_step(
            "hover-other-snap",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_mouse_move(PhysicalPoint::new(80, 740));
        assert_step(
            "guide-dodge-up",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.toggle_snap_mode();
        assert_step(
            "toggle-snap-mode",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 2. 拖拽创建选区（扩张 & 收缩）
        session.on_left_down(PhysicalPoint::new(300, 200));
        assert_step(
            "drag-down",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        for &(x, y) in &[(420, 310), (760, 520), (650, 440), (920, 580)] {
            session.on_mouse_move(PhysicalPoint::new(x, y));
            assert_step(
                "drag-create",
                &session,
                &mut inc_buf,
                &mut ref_buf,
                &mut state,
            );
        }
        session.on_left_up(PhysicalPoint::new(920, 580));
        assert_step(
            "drag-up-toolbar",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 3. 选区后悬停空白与工具栏按钮（触发气泡出现、切换、消失）
        session.on_mouse_move(PhysicalPoint::new(500, 350));
        assert_step(
            "idle-inside-sel",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        let toolbar = session.toolbar_layout().expect("toolbar should exist");
        for btn in [toolbar.buttons[0], toolbar.buttons[11], toolbar.buttons[14]] {
            session.on_mouse_move(PhysicalPoint::new(
                btn.rect.x + btn.rect.width as i32 / 2,
                btn.rect.y + btn.rect.height as i32 / 2,
            ));
            assert_step(
                "toolbar-hover",
                &session,
                &mut inc_buf,
                &mut ref_buf,
                &mut state,
            );
        }
        session.on_mouse_move(PhysicalPoint::new(100, 100));
        assert_step(
            "toolbar-leave",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 4. 移动选区与缩放选区
        session.on_left_down(PhysicalPoint::new(500, 350));
        session.on_mouse_move(PhysicalPoint::new(540, 380));
        assert_step(
            "move-selection",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_left_up(PhysicalPoint::new(540, 380));
        assert_step(
            "move-selection-up",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 5. 激活形状工具（二级样式条 + 滑块弹层 + 活动图形控点 + 标注层）
        let _ = session.trigger_toolbar(ToolbarAction::Tool(ToolKind::Shape));
        assert_step(
            "activate-shape",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_left_down(PhysicalPoint::new(400, 280));
        session.on_mouse_move(PhysicalPoint::new(620, 420));
        assert_step(
            "draw-shape-draft",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_left_up(PhysicalPoint::new(620, 420));
        assert_step(
            "draw-shape-commit",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        let style_bar = session.style_bar_layout().expect("style bar should exist");
        let corner_btn = style_bar
            .items
            .iter()
            .find(|it| it.widget == StyleWidget::CornerRadiusBtn)
            .unwrap();
        session.on_mouse_move(PhysicalPoint::new(
            corner_btn.rect.x + corner_btn.rect.width as i32 / 2,
            corner_btn.rect.y + corner_btn.rect.height as i32 / 2,
        ));
        assert_step(
            "style-slider-popover",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 5.5 箭头/折线组合下拉菜单 + 折线实时绘制与顶点控点增量渲染校验
        let _ = session.trigger_toolbar(ToolbarAction::ToggleArrowMenu);
        assert_step(
            "arrow-polyline-dropdown-open",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        let _ = session.trigger_toolbar(ToolbarAction::SelectArrowGroupTool(ToolKind::Polyline));
        assert_step(
            "activate-polyline",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_left_down(PhysicalPoint::new(410, 300));
        session.on_left_up(PhysicalPoint::new(410, 300));
        session.on_mouse_move(PhysicalPoint::new(560, 390));
        assert_step(
            "polyline-draft-preview",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_left_down(PhysicalPoint::new(560, 390));
        session.on_left_up(PhysicalPoint::new(560, 390));
        let _ = session.on_double_click(PhysicalPoint::new(560, 390));
        assert_step(
            "polyline-committed-handles",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 5.6 文本/水印下拉菜单 + 倾斜平铺水印与样式条增量渲染校验
        let _ = session.trigger_toolbar(ToolbarAction::ToggleTextMenu);
        assert_step(
            "text-watermark-dropdown-open",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        let _ = session.trigger_toolbar(ToolbarAction::SelectTextGroupTool(ToolKind::Watermark));
        assert_step(
            "activate-watermark-tiled",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 5.7 标注调色板浮窗弹出、拖拽 SV、展开格式菜单与确认关闭的增量渲染校验
        session.open_color_picker(Some(0), PhysicalRect::new(420, 520, 30, 30));
        assert_step(
            "color-picker-open",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        let sv_center = {
            let l = session.color_picker.as_ref().unwrap().layout();
            PhysicalPoint::new(
                l.sv_rect.x + l.sv_rect.width as i32 * 3 / 4,
                l.sv_rect.y + l.sv_rect.height as i32 / 3,
            )
        };
        let _ = session.color_picker_left_down(sv_center);
        session.on_left_up(sv_center);
        if let Some(p) = session.color_picker.as_mut() {
            p.format_menu_open = true;
        }
        assert_step(
            "color-picker-sv-and-format-menu",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.confirm_color_picker();
        assert_step(
            "color-picker-confirmed-closed",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 5.8 工具栏二维码图标出现、点击展开悬浮菜单、切换与复制反馈及收起增量渲染校验
        session.set_qr_results(vec![
            rustpin_ocr::QrDetection {
                text: "https://github.com/just4pepsi/RustPin".into(),
                is_url: true,
            },
            rustpin_ocr::QrDetection {
                text: "RustPin 二维码纯文本内容".into(),
                is_url: false,
            },
        ]);
        assert_step(
            "qr-toolbar-icon-shown",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        let _ = session.trigger_toolbar(ToolbarAction::QrCode);
        assert_step(
            "qr-toolbar-menu-open",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.step_qr(1);
        session.qr_copied = true;
        assert_step(
            "qr-toolbar-menu-next-copied",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.clear_qr();
        assert_step(
            "qr-toolbar-icon-cleared",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 5.9 马赛克框选拖拽实时虚线框线与二次调整控点增量渲染校验
        let _ = session.trigger_toolbar(ToolbarAction::Tool(ToolKind::Mosaic));
        session.canvas.mosaic_mode = StrokeMode::Rect;
        session.on_left_down(PhysicalPoint::new(380, 260));
        session.on_mouse_move(PhysicalPoint::new(520, 340));
        assert_step(
            "mosaic-rect-draft-outline",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_left_up(PhysicalPoint::new(520, 340));
        assert!(session.canvas.active_mosaic_rect().is_some());
        assert_step(
            "mosaic-rect-active-handles",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 5.10 箭头绘制、中点拖拽弯曲与句柄增量渲染校验
        let _ = session.trigger_toolbar(ToolbarAction::SelectArrowGroupTool(ToolKind::Arrow));
        session.on_left_down(PhysicalPoint::new(380, 420));
        session.on_mouse_move(PhysicalPoint::new(600, 420));
        session.on_left_up(PhysicalPoint::new(600, 420));
        assert!(session.canvas.active_arrow().is_some());
        assert_step(
            "arrow-straight-handles",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_left_down(PhysicalPoint::new(490, 420));
        session.on_mouse_move(PhysicalPoint::new(490, 350));
        assert_step(
            "arrow-bent-curve-dragging",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_left_up(PhysicalPoint::new(490, 350));
        assert!(session.canvas.active_arrow().unwrap().2.is_some());
        assert_step(
            "arrow-bent-curve-committed",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 5.11 点击选区左上角尺寸徽标弹出位置与宽高编辑器并确认更新选区
        let badge_rect = {
            let sel = session.selection.unwrap();
            let scale = monitor.scale_factor().clamp(1.0, 3.0);
            let local = compute_region_pill_local_rect(
                sel,
                monitor.bounds,
                scale,
                &session.region_label(sel),
            )
            .expect("size badge should exist");
            PhysicalRect::new(
                monitor.bounds.x + local.x,
                monitor.bounds.y + local.y,
                local.width,
                local.height,
            )
        };
        session.open_size_editor(badge_rect);
        assert_step(
            "size-editor-open",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        if let Some(ed) = session.size_editor.as_mut() {
            let _ = ed.push_char('3');
            let _ = ed.push_char('6');
            let _ = ed.push_char('0');
            ed.cycle_focus(false);
        }
        assert_step(
            "size-editor-typed",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        assert!(session.confirm_size_editor());
        assert_step(
            "size-editor-confirmed",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );

        // 5.12 橡皮擦笔刷范围光标随鼠标移动与尺寸调节的增量渲染校验
        let _ = session.trigger_toolbar(ToolbarAction::Tool(ToolKind::Eraser));
        let sel = session.selection.expect("selection should exist");
        let brush_pt =
            PhysicalPoint::new(sel.x + sel.width as i32 / 2, sel.y + sel.height as i32 / 2);
        session.on_mouse_move(brush_pt);
        assert_step(
            "eraser-brush-cursor",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.canvas.adjust_thickness(9);
        session.on_mouse_move(PhysicalPoint::new(brush_pt.x + 34, brush_pt.y + 26));
        assert_step(
            "eraser-brush-cursor-resized",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        // 自绘范围光标仅在「橡皮擦 + 笔刷 + 选区内」生效：框选模式与选区外均应隐藏。
        assert!(session.brush_cursor_at(PhysicalPoint::new(brush_pt.x + 34, brush_pt.y + 26)));
        session.canvas.eraser_mode = StrokeMode::Rect;
        assert!(!session.brush_cursor_at(brush_pt));
        session.canvas.eraser_mode = StrokeMode::Brush;
        assert!(!session.brush_cursor_at(PhysicalPoint::new(brush_pt.x, sel.y - 40)));

        // 6. 像素标尺开关 + 取消选区
        session.toggle_ruler();
        assert_step(
            "ruler-on-with-sel",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        let _ = session.on_right_click();
        assert_step(
            "cancel-to-hover-with-ruler",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.on_mouse_move(PhysicalPoint::new(450, 260));
        assert_step(
            "ruler-crosshair-move",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
        session.toggle_ruler();
        assert_step(
            "ruler-off",
            &session,
            &mut inc_buf,
            &mut ref_buf,
            &mut state,
        );
    }
}
