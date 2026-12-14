//! 图像编辑器自绘渲染与布局命中计算。
//!
//! 视觉布局严格对齐轻量现代图像编辑窗口风格：
//! - 顶部白底自定义标题栏：左侧品牌徽标与「图像编辑」，右侧置顶图钉、最小化、关闭；
//! - 中央圆角点阵画布视口：未选中工具时直接拖拽平移与滚轮缩放；选中条带裁切/框选裁剪/矢量标注图标即进入对应编辑态；
//! - 底部状态与工具栏：左侧显示实时缩放比例与像素尺寸，右侧集成条带裁切、框选裁剪、矢量标注、撤销/重做与贴图/保存/复制。

use rustpin_core::{PhysicalPoint, PhysicalRect, Rgba};
use windows::Win32::Graphics::Gdi::HDC;

use crate::canvas::{MosaicEffect, ShapeKind, ToolKind};
use crate::floating_ui::{
    blit_surface_with_overlay, draw_tooltip_card, measure_tooltip, toolbar_icon_color,
};
use crate::icons::{
    draw_crop_icon, draw_editor_brand_icon, draw_minimize_icon, draw_redo_icon,
    draw_shape_ellipse_icon, draw_shape_rect_icon, draw_strip_cut_icon, draw_text_bold_icon,
    draw_toolbar_icon_sized,
};
use crate::render::Surface;
use crate::session::ToolbarAction;
use crate::text::{measure_text_width, FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    ACCENT, ACCENT_HOVER, CONTROL_BORDER, DANGER_BTN_HOVER, TEXT_HINT, TEXT_MUTED, TOOLBAR_ACTIVE,
    TOOLBAR_BG, TOOLBAR_BORDER, TOOLBAR_HOVER, TOOLBAR_ICON, TOOLBAR_ICON_DISABLED, WHITE,
};

use super::state::{EditorTool, ImageEditorDoc, StripAxisMode, StripOrientation};

const CANVAS_BG: Rgba = Rgba::new(0xF7, 0xF8, 0xFA, 0xFF);
const CANVAS_DOT: Rgba = Rgba::new(0xD8, 0xDC, 0xE4, 0xFF);
const STRIP_FILL: Rgba = Rgba::new(0xFF, 0x4D, 0x4F, 0x3A);
const STRIP_BORDER: Rgba = Rgba::new(0xF5, 0x4A, 0x4E, 0xDC);
const CROP_MASK: Rgba = Rgba::new(0x10, 0x14, 0x1E, 0x62);

/// 编辑器内全部可交互控件标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorControl {
    ToggleTopmost,
    Minimize,
    Close,
    ZoomReset,
    Tool(EditorTool),
    Undo,
    Redo,
    Pin,
    Save,
    Copy,
    ConfirmCut,
    StyleColor(usize),
    StyleShapeRect,
    StyleShapeEllipse,
    StyleShapeFilled,
    StyleMosaicPixelate,
    StyleMosaicBlur,
    StyleTextBold,
    StyleSizeMinus,
    StyleSizePlus,
    StyleStripAuto,
    StyleStripRow,
    StyleStripColumn,
}

impl EditorControl {
    pub fn tooltip_parts(self, topmost: bool) -> Option<(&'static str, &'static [&'static str])> {
        match self {
            Self::ToggleTopmost => Some((
                if topmost {
                    "取消置顶"
                } else {
                    "窗口置顶"
                },
                &[],
            )),
            Self::Minimize => Some(("最小化", &[])),
            Self::Close => Some(("关闭", &["Esc"])),
            Self::ZoomReset => Some(("切换适应窗口 / 100%", &["Ctrl+0"])),
            Self::Tool(EditorTool::StripCut) => Some(("条带裁切（再次点击切回拖动）", &[])),
            Self::Tool(EditorTool::RectCrop) => Some(("框选裁剪（再次点击切回拖动）", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Shape)) => Some(("图形标注", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Arrow)) => Some(("箭头", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Pen)) => Some(("画笔", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Mosaic)) => Some(("马赛克 / 模糊", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Text)) => Some(("文字", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Step)) => Some(("序号", &[])),
            Self::Tool(EditorTool::Annotate(ToolKind::Eraser)) => Some(("橡皮擦", &[])),
            Self::Undo => Some(("撤销", &["Ctrl+Z"])),
            Self::Redo => Some(("重做", &["Ctrl+Y"])),
            Self::Pin => Some(("贴图到桌面", &[])),
            Self::Save => Some(("保存图片", &["Ctrl+S"])),
            Self::Copy => Some(("复制图片", &["Ctrl+C"])),
            Self::StyleShapeRect => Some(("矩形", &[])),
            Self::StyleShapeEllipse => Some(("椭圆", &[])),
            Self::StyleShapeFilled => Some(("切换填充 / 描边", &[])),
            Self::StyleMosaicPixelate => Some(("像素马赛克", &[])),
            Self::StyleMosaicBlur => Some(("高斯模糊", &[])),
            Self::StyleTextBold => Some(("加粗", &[])),
            Self::StyleSizeMinus => Some(("减小粗细 / 字号", &[])),
            Self::StyleSizePlus => Some(("增大粗细 / 字号", &[])),
            Self::StyleStripAuto => Some(("自动按拖拽方向裁切行或列", &[])),
            Self::StyleStripRow => Some(("锁定裁剪行（删减横向整行）", &[])),
            Self::StyleStripColumn => Some(("锁定裁剪列（删减纵向整列）", &[])),
            Self::ConfirmCut | Self::StyleColor(_) | Self::Tool(EditorTool::Annotate(_)) => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ControlHit {
    pub id: EditorControl,
    pub rect: PhysicalRect,
}

/// 编辑器完整几何布局（每帧根据客户区宽高与当前工具状态纯函数计算）。
pub struct EditorLayout {
    pub scale: f32,
    pub width: i32,
    pub height: i32,
    pub title_h: i32,
    pub footer_h: i32,
    pub canvas_rect: PhysicalRect,
    pub style_bar_rect: Option<PhysicalRect>,
    pub dividers: Vec<i32>,
    pub hits: Vec<ControlHit>,
}

impl EditorLayout {
    pub fn compute(width: i32, height: i32, scale: f32, doc: &ImageEditorDoc) -> Self {
        let s = scale.clamp(1.0, 3.0);
        let title_h = (42.0 * s).round() as i32;
        let footer_h = (48.0 * s).round() as i32;
        let pad_x = (14.0 * s).round() as i32;
        let canvas_w = (width - pad_x * 2).max(120);
        let canvas_h = (height - title_h - footer_h).max(120);
        let canvas_rect = PhysicalRect::new(pad_x, title_h, canvas_w as u32, canvas_h as u32);

        let mut hits = Vec::with_capacity(32);
        let mut dividers = Vec::with_capacity(4);

        // 1. 顶部右侧窗口按钮：置顶、最小化、关闭
        let cap_w = (32.0 * s).round() as i32;
        let cap_h = (28.0 * s).round() as i32;
        let cap_gap = (4.0 * s).round() as i32;
        let cap_y = (title_h - cap_h) / 2;
        let close_x = width - pad_x - cap_w;
        let min_x = close_x - cap_gap - cap_w;
        let pin_x = min_x - cap_gap - cap_w;
        hits.push(ControlHit {
            id: EditorControl::ToggleTopmost,
            rect: PhysicalRect::new(pin_x, cap_y, cap_w as u32, cap_h as u32),
        });
        hits.push(ControlHit {
            id: EditorControl::Minimize,
            rect: PhysicalRect::new(min_x, cap_y, cap_w as u32, cap_h as u32),
        });
        hits.push(ControlHit {
            id: EditorControl::Close,
            rect: PhysicalRect::new(close_x, cap_y, cap_w as u32, cap_h as u32),
        });

        // 2. 底部状态栏左侧：缩放比例点击区 + 拖动/编辑模式徽标
        let footer_y = height - footer_h;
        let zoom_text = format!("缩放: {}%", doc.viewport.zoom_percent());
        let zoom_w = measure_text_width(&zoom_text, TextStyle::UiRegular, s).ceil() as i32
            + (12.0 * s).round() as i32;
        let stat_h = (26.0 * s).round() as i32;
        let stat_y = footer_y + (footer_h - stat_h) / 2;
        hits.push(ControlHit {
            id: EditorControl::ZoomReset,
            rect: PhysicalRect::new(
                pad_x - (4.0 * s).round() as i32,
                stat_y,
                zoom_w as u32,
                stat_h as u32,
            ),
        });

        // 3. 底部栏右侧：紧凑单排工具与导出操作栏
        let btn_sz = (30.0 * s).round() as i32;
        let btn_gap = (3.0 * s).round() as i32;
        let div_w = (11.0 * s).round() as i32;
        let btn_y = footer_y + (footer_h - btn_sz) / 2;

        let groups: [&[EditorControl]; 4] = [
            &[
                EditorControl::Tool(EditorTool::StripCut),
                EditorControl::Tool(EditorTool::RectCrop),
            ],
            &[
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Shape)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Arrow)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Pen)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Mosaic)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Text)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Step)),
                EditorControl::Tool(EditorTool::Annotate(ToolKind::Eraser)),
            ],
            &[EditorControl::Undo, EditorControl::Redo],
            &[EditorControl::Pin, EditorControl::Save, EditorControl::Copy],
        ];

        let total_btns: usize = groups.iter().map(|g| g.len()).sum();
        let total_gaps = total_btns.saturating_sub(groups.len());
        let bar_w = total_btns as i32 * btn_sz
            + total_gaps as i32 * btn_gap
            + (groups.len() as i32 - 1) * div_w;
        let mut bx = (width - pad_x - bar_w).max(pad_x + (180.0 * s).round() as i32);

        for (gi, group) in groups.iter().enumerate() {
            if gi > 0 {
                dividers.push(bx + div_w / 2);
                bx += div_w;
            }
            for (bi, &ctrl) in group.iter().enumerate() {
                if bi > 0 {
                    bx += btn_gap;
                }
                hits.push(ControlHit {
                    id: ctrl,
                    rect: PhysicalRect::new(bx, btn_y, btn_sz as u32, btn_sz as u32),
                });
                bx += btn_sz;
            }
        }

        // 4. 仅当工具栏选中了需要二级选项的工具时，在画布底部居中排布悬浮胶囊条
        let style_bar_rect = match doc.active_tool {
            Some(EditorTool::StripCut) => Some(layout_strip_axis_bar(canvas_rect, s, &mut hits)),
            Some(EditorTool::Annotate(kind)) => {
                Some(layout_annotation_style_bar(canvas_rect, s, kind, &mut hits))
            }
            Some(EditorTool::RectCrop) | None => None,
        };

        // 5. 若存在待确认的条带裁切 / 框选裁剪，追加居中悬浮「裁剪」按钮（最高命中优先级）
        if let Some(cut_rc) = doc.cut_confirm_button_rect(canvas_rect, s) {
            hits.push(ControlHit {
                id: EditorControl::ConfirmCut,
                rect: cut_rc,
            });
        }

        Self {
            scale: s,
            width,
            height,
            title_h,
            footer_h,
            canvas_rect,
            style_bar_rect,
            dividers,
            hits,
        }
    }

    /// 倒序命中测试，确保悬浮按钮（「裁剪」胶囊与样式条）优先于底层控件响应。
    pub fn hit_test(&self, pt: PhysicalPoint) -> Option<ControlHit> {
        self.hits
            .iter()
            .rev()
            .copied()
            .find(|h| h.rect.contains(pt))
    }

    pub fn is_titlebar_drag_area(&self, pt: PhysicalPoint) -> bool {
        pt.y >= 0 && pt.y < self.title_h && self.hit_test(pt).is_none()
    }
}

fn layout_strip_axis_bar(
    canvas_rect: PhysicalRect,
    s: f32,
    hits: &mut Vec<ControlHit>,
) -> PhysicalRect {
    let pill_h = (34.0 * s).round() as i32;
    let pad_x = (8.0 * s).round() as i32;
    let btn_h = (24.0 * s).round() as i32;
    let gap = (4.0 * s).round() as i32;
    let w_auto = (46.0 * s).round() as i32;
    let w_axis = (56.0 * s).round() as i32;
    let pill_w = pad_x * 2 + w_auto + w_axis * 2 + gap * 2;
    let px = canvas_rect.x + (canvas_rect.width as i32 - pill_w) / 2;
    let py = (canvas_rect.bottom() - pill_h - (12.0 * s).round() as i32).max(canvas_rect.y + 8);
    let by = py + (pill_h - btn_h) / 2;

    let mut cx = px + pad_x;
    for (id, bw) in [
        (EditorControl::StyleStripAuto, w_auto),
        (EditorControl::StyleStripRow, w_axis),
        (EditorControl::StyleStripColumn, w_axis),
    ] {
        hits.push(ControlHit {
            id,
            rect: PhysicalRect::new(cx, by, bw as u32, btn_h as u32),
        });
        cx += bw + gap;
    }
    PhysicalRect::new(px, py, pill_w as u32, pill_h as u32)
}

fn layout_annotation_style_bar(
    canvas_rect: PhysicalRect,
    s: f32,
    kind: ToolKind,
    hits: &mut Vec<ControlHit>,
) -> PhysicalRect {
    let pill_h = (36.0 * s).round() as i32;
    let pad_x = (10.0 * s).round() as i32;
    let btn = (26.0 * s).round() as i32;
    let gap = (4.0 * s).round() as i32;
    let dot = (18.0 * s).round() as i32;
    let dot_gap = (6.0 * s).round() as i32;
    let val_w = (30.0 * s).round() as i32;
    let div_w = (10.0 * s).round() as i32;

    let has_colors = !matches!(kind, ToolKind::Mosaic | ToolKind::Eraser);
    let mut inner_w = 0i32;

    if kind == ToolKind::Shape {
        inner_w += btn * 3 + gap * 2 + div_w;
    } else if kind == ToolKind::Mosaic {
        inner_w += (54.0 * s).round() as i32 * 2 + gap + div_w;
    } else if kind == ToolKind::Text {
        inner_w += btn + div_w;
    }

    if has_colors {
        inner_w += 6 * dot + 5 * dot_gap + div_w;
    }
    // 粗细 / 字号 / 强度步进器 (- value +)
    inner_w += btn * 2 + val_w + gap * 2;

    let pill_w = inner_w + pad_x * 2;
    let px = canvas_rect.x + (canvas_rect.width as i32 - pill_w) / 2;
    let py = (canvas_rect.bottom() - pill_h - (12.0 * s).round() as i32).max(canvas_rect.y + 8);
    let pill_rect = PhysicalRect::new(px, py, pill_w as u32, pill_h as u32);

    let mut cx = px + pad_x;
    let by = py + (pill_h - btn) / 2;

    if kind == ToolKind::Shape {
        for ctrl in [
            EditorControl::StyleShapeRect,
            EditorControl::StyleShapeEllipse,
            EditorControl::StyleShapeFilled,
        ] {
            hits.push(ControlHit {
                id: ctrl,
                rect: PhysicalRect::new(cx, by, btn as u32, btn as u32),
            });
            cx += btn + gap;
        }
        cx = cx - gap + div_w;
    } else if kind == ToolKind::Mosaic {
        let seg_w = (54.0 * s).round() as i32;
        for ctrl in [
            EditorControl::StyleMosaicPixelate,
            EditorControl::StyleMosaicBlur,
        ] {
            hits.push(ControlHit {
                id: ctrl,
                rect: PhysicalRect::new(cx, by, seg_w as u32, btn as u32),
            });
            cx += seg_w + gap;
        }
        cx = cx - gap + div_w;
    } else if kind == ToolKind::Text {
        hits.push(ControlHit {
            id: EditorControl::StyleTextBold,
            rect: PhysicalRect::new(cx, by, btn as u32, btn as u32),
        });
        cx += btn + div_w;
    }

    if has_colors {
        let dy = py + (pill_h - dot) / 2;
        for i in 0..6 {
            hits.push(ControlHit {
                id: EditorControl::StyleColor(i),
                rect: PhysicalRect::new(cx, dy, dot as u32, dot as u32),
            });
            cx += dot + dot_gap;
        }
        cx = cx - dot_gap + div_w;
    }

    hits.push(ControlHit {
        id: EditorControl::StyleSizeMinus,
        rect: PhysicalRect::new(cx, by, btn as u32, btn as u32),
    });
    cx += btn + gap + val_w + gap;
    hits.push(ControlHit {
        id: EditorControl::StyleSizePlus,
        rect: PhysicalRect::new(cx, by, btn as u32, btn as u32),
    });

    pill_rect
}

/// 可见图像区标注合成缓存：仅在原图变更、标注内容变更或可见源区域变更时重建。
#[derive(Default)]
pub struct CompositeCache {
    frame_epoch: u64,
    canvas_fp: u64,
    src_rect: PhysicalRect,
    bgra: Vec<u8>,
}

impl CompositeCache {
    /// 返回 `(像素切片, 缓冲宽度, 缓冲高度, 缓冲左上角在原图中的偏移)`。
    fn ensure<'a>(
        &'a mut self,
        doc: &'a ImageEditorDoc,
        vis_src: PhysicalRect,
    ) -> (&'a [u8], usize, usize, PhysicalPoint) {
        if !doc.canvas.has_renderables() {
            return (
                &doc.frame.bgra,
                doc.width() as usize,
                doc.height() as usize,
                PhysicalPoint::new(0, 0),
            );
        }
        let fp = doc.canvas.render_fingerprint();
        let vw = vis_src.width as usize;
        let vh = vis_src.height as usize;
        if self.frame_epoch == doc.frame_epoch
            && self.canvas_fp == fp
            && self.src_rect == vis_src
            && self.bgra.len() == vw * vh * 4
        {
            return (&self.bgra, vw, vh, PhysicalPoint::new(vis_src.x, vis_src.y));
        }

        let byte_len = vw * vh * 4;
        if self.bgra.len() != byte_len {
            self.bgra.resize(byte_len, 0);
        }
        let full_stride = doc.width() as usize * 4;
        let row_bytes = vw * 4;
        for r in 0..vh {
            let src_off = (vis_src.y as usize + r) * full_stride + vis_src.x as usize * 4;
            let dst_off = r * row_bytes;
            self.bgra[dst_off..dst_off + row_bytes]
                .copy_from_slice(&doc.frame.bgra[src_off..src_off + row_bytes]);
        }
        let origin = PhysicalPoint::new(vis_src.x, vis_src.y);
        doc.canvas.render_onto(
            &mut self.bgra,
            vw,
            vh,
            origin,
            None,
            Some(PhysicalPoint::new(0, 0)),
        );
        self.frame_epoch = doc.frame_epoch;
        self.canvas_fp = fp;
        self.src_rect = vis_src;
        (&self.bgra, vw, vh, origin)
    }
}

/// 将完整图像编辑器帧光栅化并无闪烁双缓冲呈现到目标 HDC。
#[allow(clippy::too_many_arguments)]
pub fn render_editor_window(
    hdc: HDC,
    bgra: &mut [u8],
    fonts: &FontSet,
    layout: &EditorLayout,
    doc: &ImageEditorDoc,
    cache: &mut CompositeCache,
    topmost: bool,
    hovered: Option<EditorControl>,
) {
    let w = layout.width;
    let h = layout.height;
    let s = layout.scale;
    if w <= 0 || h <= 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return;
    }

    let canvas_rc = layout.canvas_rect;
    let canvas_r = 10.0 * s;
    let mut texts = Vec::with_capacity(16);

    {
        let mut surface = Surface::new(w as usize, h as usize, bgra);
        surface.fill_rect(0, 0, w, h, WHITE);

        // 1. 中央圆角点阵画布背景
        surface.fill_rounded_rect(canvas_rc, canvas_r, CANVAS_BG);
        draw_dotted_grid(&mut surface, canvas_rc, s);

        // 2. 图像投影与高质量缩放绘制（自动裁切在画布内）
        let (sx, sy, sw, sh) = doc
            .viewport
            .image_screen_rect(canvas_rc, doc.width(), doc.height());
        let img_screen_rc = PhysicalRect::new(
            sx.floor() as i32,
            sy.floor() as i32,
            sw.ceil().max(1.0) as u32,
            sh.ceil().max(1.0) as u32,
        );
        draw_image_shadow_clipped(&mut surface, img_screen_rc, canvas_rc);
        blit_viewport_image(&mut surface, doc, cache, canvas_rc, sx, sy, sw, sh);

        // 3. 条带裁切（红色半透明带 + 虚线边界）或框选裁剪遮罩
        if let Some(sel) = doc
            .strip
            .filter(|st| st.is_valid(doc.width(), doc.height()))
        {
            draw_strip_cut_overlay(
                &mut surface,
                canvas_rc,
                sx,
                sy,
                sw,
                sh,
                doc.viewport.zoom,
                sel,
                s,
            );
        } else if let Some(rc) = doc.crop_rect.filter(|r| r.width >= 8 && r.height >= 8) {
            draw_rect_crop_overlay(
                &mut surface,
                canvas_rc,
                img_screen_rc,
                doc,
                rc,
                s,
                &mut texts,
            );
        }

        // 4. 清理画布四角外溢像素并描边圆角画布框
        clip_rounded_corners_to_white(&mut surface, canvas_rc, canvas_r);
        surface.stroke_rounded_rect(canvas_rc, canvas_r, 1.0, TOOLBAR_BORDER);

        // 5. 悬浮白色圆角「裁剪」确认胶囊按钮（与参考图完全呼应）
        if let Some(cut_hit) = layout
            .hits
            .iter()
            .find(|h| h.id == EditorControl::ConfirmCut)
        {
            let is_hov = hovered == Some(EditorControl::ConfirmCut);
            let pill_r = cut_hit.rect.height as f32 * 0.5;
            surface.draw_soft_shadow(cut_hit.rect, pill_r, (2.5 * s).round() as i32);
            surface.fill_rounded_rect(
                cut_hit.rect,
                pill_r,
                if is_hov { TOOLBAR_ACTIVE } else { WHITE },
            );
            surface.stroke_rounded_rect(
                cut_hit.rect,
                pill_r,
                1.0,
                if is_hov { ACCENT } else { TOOLBAR_BORDER },
            );
            texts.push(TextRun {
                x: cut_hit.rect.x,
                y: cut_hit.rect.y,
                width: cut_hit.rect.width as i32,
                height: cut_hit.rect.height as i32,
                text: "裁剪".into(),
                style: TextStyle::UiBodySemibold,
                align: TextAlign::Center,
                color: if is_hov { ACCENT } else { TOOLBAR_ICON },
            });
        }

        // 6. 悬浮二级选项条（选中条带裁切或标注工具时展示）
        if let Some(bar_rc) = layout.style_bar_rect {
            match doc.active_tool {
                Some(EditorTool::StripCut) => {
                    draw_strip_axis_bar(&mut surface, bar_rc, layout, doc, hovered, &mut texts);
                }
                Some(EditorTool::Annotate(kind)) => {
                    draw_annotation_style_bar(
                        &mut surface,
                        bar_rc,
                        layout,
                        doc,
                        kind,
                        hovered,
                        &mut texts,
                    );
                }
                Some(EditorTool::RectCrop) | None => {}
            }
        }

        // 7. 顶部自定义白底标题栏
        let pad_x = (14.0 * s).round() as i32;
        let brand_cx = pad_x as f32 + 10.0 * s;
        let brand_cy = layout.title_h as f32 * 0.5;
        draw_editor_brand_icon(&mut surface, brand_cx, brand_cy, 21.0 * s);

        let title_x = pad_x + (26.0 * s).round() as i32;
        let title_right = layout
            .hits
            .iter()
            .find(|h| h.id == EditorControl::ToggleTopmost)
            .map(|h| h.rect.x - (10.0 * s).round() as i32)
            .unwrap_or(w - 120);
        texts.push(TextRun {
            x: title_x,
            y: 0,
            width: (title_right - title_x).max(60),
            height: layout.title_h,
            text: "图像编辑".into(),
            style: TextStyle::UiBodySemibold,
            align: TextAlign::LeftEllipsis,
            color: TOOLBAR_ICON,
        });

        // 8. 底部状态信息（缩放比例 + 图像像素尺寸）与工具栏分组分隔线
        let footer_y = h - layout.footer_h;
        let zoom_hit = layout
            .hits
            .iter()
            .find(|hit| hit.id == EditorControl::ZoomReset);
        if let Some(zh) = zoom_hit {
            let z_hov = hovered == Some(EditorControl::ZoomReset);
            if z_hov {
                surface.fill_rounded_rect(zh.rect, 6.0 * s, TOOLBAR_HOVER);
            }
            texts.push(TextRun {
                x: zh.rect.x,
                y: footer_y,
                width: zh.rect.width as i32,
                height: layout.footer_h,
                text: format!("缩放: {}%", doc.viewport.zoom_percent()),
                style: TextStyle::UiRegular,
                align: TextAlign::Center,
                color: if z_hov { ACCENT } else { TEXT_MUTED },
            });
            let dim_x = zh.rect.right() + (12.0 * s).round() as i32;
            texts.push(TextRun {
                x: dim_x,
                y: footer_y,
                width: (180.0 * s).round() as i32,
                height: layout.footer_h,
                text: format!("尺寸: {} x {}", doc.width(), doc.height()),
                style: TextStyle::UiRegular,
                align: TextAlign::Left,
                color: TEXT_MUTED,
            });
        }

        let div_y = footer_y + (13.0 * s).round() as i32;
        let div_h = (layout.footer_h - (26.0 * s).round() as i32).max(12);
        for &dx in &layout.dividers {
            surface.fill_rect(dx, div_y, 1, div_h, TOOLBAR_BORDER);
        }

        // 9. 绘制顶部窗口按钮与底部全部图标按钮
        draw_chrome_and_toolbar_buttons(&mut surface, layout, doc, topmost, hovered);

        // 10. 无边框窗口细外边框（浅色桌面下边界更利落）
        surface.stroke_rounded_rect(
            PhysicalRect::new(0, 0, w as u32, h as u32),
            8.0 * s,
            1.0,
            TOOLBAR_BORDER,
        );
    }

    // 顶层叠加层：绘制当前悬停按钮的白底圆角按键提示气泡，彻底避免被正文文本覆盖
    let tooltip_target = hovered.and_then(|id| {
        let (label, keys) = id.tooltip_parts(topmost)?;
        let hit = layout.hits.iter().find(|h| h.id == id)?;
        Some((hit.rect, label, keys))
    });

    blit_surface_with_overlay(hdc, w, h, bgra, fonts, &texts, |surface, overlay_texts| {
        if let Some((btn_rc, label, keys)) = tooltip_target {
            let (tip_w, tip_h, _, _) = measure_tooltip(label, keys, s);
            let gap = (6.0 * s).round() as i32;
            let tx =
                (btn_rc.x + btn_rc.width as i32 / 2 - tip_w / 2).clamp(8, (w - tip_w - 8).max(8));
            let ty = if btn_rc.y - gap - tip_h >= 6 {
                btn_rc.y - gap - tip_h
            } else {
                (btn_rc.bottom() + gap).min((h - tip_h - 6).max(6))
            };
            let tip_rc = PhysicalRect::new(tx, ty, tip_w as u32, tip_h as u32);
            draw_tooltip_card(surface, tip_rc, label, keys, s, true, overlay_texts);
        }
    });
}

fn draw_dotted_grid(surface: &mut Surface<'_>, rc: PhysicalRect, scale: f32) {
    let step = (14.0 * scale).round().max(10.0) as i32;
    let dot_sz = (1.6 * scale).round().clamp(1.0, 3.0) as i32;
    let x0 = rc.x + step / 2;
    let y0 = rc.y + step / 2;
    let mut y = y0;
    while y + dot_sz < rc.bottom() - 2 {
        let mut x = x0;
        while x + dot_sz < rc.right() - 2 {
            surface.fill_rect(x, y, dot_sz, dot_sz, CANVAS_DOT);
            x += step;
        }
        y += step;
    }
}

fn draw_image_shadow_clipped(
    surface: &mut Surface<'_>,
    img_rc: PhysicalRect,
    canvas_rc: PhysicalRect,
) {
    for (expand, alpha) in [(5, 10u8), (2, 16u8), (1, 22u8)] {
        let sr = PhysicalRect::new(
            img_rc.x - expand,
            img_rc.y + 2 - expand / 2,
            img_rc.width.saturating_add((expand * 2) as u32),
            img_rc.height.saturating_add((expand * 2) as u32),
        );
        if let Some(vis) = sr.intersect(&canvas_rc) {
            surface.fill_rect(
                vis.x,
                vis.y,
                vis.width as i32,
                vis.height as i32,
                Rgba::new(0x0F, 0x17, 0x2A, alpha),
            );
        }
    }
}

/// 将可见区域内的原图/带标注合成图按当前缩放率高质量采样绘制到画布视口。
#[allow(clippy::too_many_arguments)]
fn blit_viewport_image(
    surface: &mut Surface<'_>,
    doc: &ImageEditorDoc,
    cache: &mut CompositeCache,
    canvas_rc: PhysicalRect,
    sx: f32,
    sy: f32,
    sw: f32,
    sh: f32,
) {
    let img_w = doc.width() as i32;
    let img_h = doc.height() as i32;
    if img_w <= 0 || img_h <= 0 || sw <= 0.5 || sh <= 0.5 {
        return;
    }

    let dst_x0 = (sx.floor() as i32).max(canvas_rc.x).max(0);
    let dst_y0 = (sy.floor() as i32).max(canvas_rc.y).max(0);
    let dst_x1 = (sx + sw)
        .ceil()
        .min(canvas_rc.right() as f32)
        .min(surface.width() as f32) as i32;
    let dst_y1 = (sy + sh)
        .ceil()
        .min(canvas_rc.bottom() as f32)
        .min(surface.height() as f32) as i32;
    if dst_x1 <= dst_x0 || dst_y1 <= dst_y0 {
        return;
    }

    let zoom = doc.viewport.zoom;
    let inv_zoom = 1.0 / zoom;
    let src_x0 = (((dst_x0 as f32 - sx) * inv_zoom).floor() as i32 - 2).clamp(0, img_w - 1);
    let src_y0 = (((dst_y0 as f32 - sy) * inv_zoom).floor() as i32 - 2).clamp(0, img_h - 1);
    let src_x1 = (((dst_x1 as f32 - sx) * inv_zoom).ceil() as i32 + 2).clamp(src_x0 + 1, img_w);
    let src_y1 = (((dst_y1 as f32 - sy) * inv_zoom).ceil() as i32 + 2).clamp(src_y0 + 1, img_h);
    let vis_src = PhysicalRect::new(
        src_x0,
        src_y0,
        (src_x1 - src_x0) as u32,
        (src_y1 - src_y0) as u32,
    );

    let (src_bgra, src_w, src_h, src_origin) = cache.ensure(doc, vis_src);
    let max_lx = (src_w as i32 - 1).max(0);
    let max_ly = (src_h as i32 - 1).max(0);
    let surf_w = surface.width();
    let dst_buf = surface.pixels_mut();

    if (zoom - 1.0).abs() < 0.004 {
        // 100% 原尺寸：整行零插值直接拷贝
        let ix_base = sx.round() as i32;
        let iy_base = sy.round() as i32;
        for py in dst_y0..dst_y1 {
            let gy = py - iy_base;
            if gy < src_origin.y || gy >= src_origin.y + src_h as i32 {
                continue;
            }
            let ly = (gy - src_origin.y) as usize;
            let gx0 = (dst_x0 - ix_base).max(src_origin.x);
            let gx1 = (dst_x1 - ix_base).min(src_origin.x + src_w as i32);
            if gx1 <= gx0 {
                continue;
            }
            let lx0 = (gx0 - src_origin.x) as usize;
            let px0 = (gx0 + ix_base) as usize;
            let count = (gx1 - gx0) as usize * 4;
            let s_off = (ly * src_w + lx0) * 4;
            let d_off = (py as usize * surf_w + px0) * 4;
            if s_off + count <= src_bgra.len() && d_off + count <= dst_buf.len() {
                dst_buf[d_off..d_off + count].copy_from_slice(&src_bgra[s_off..s_off + count]);
            }
        }
        return;
    }

    if zoom < 0.996 {
        // 缩小视图：2×2 区域盒滤波，显著提升长截图网页文字在 40%~80% 缩放下的清晰度
        let half_span = (inv_zoom * 0.35).max(0.25);
        for py in dst_y0..dst_y1 {
            let cy = (py as f32 + 0.5 - sy) * inv_zoom - src_origin.y as f32;
            let y_a = (cy - half_span).floor().clamp(0.0, max_ly as f32) as usize;
            let y_b = (cy + half_span).floor().clamp(0.0, max_ly as f32) as usize;
            let row_a = y_a * src_w * 4;
            let row_b = y_b * src_w * 4;
            let dst_row = py as usize * surf_w * 4;

            for px in dst_x0..dst_x1 {
                let cx = (px as f32 + 0.5 - sx) * inv_zoom - src_origin.x as f32;
                let x_a = (cx - half_span).floor().clamp(0.0, max_lx as f32) as usize * 4;
                let x_b = (cx + half_span).floor().clamp(0.0, max_lx as f32) as usize * 4;
                let p00 = row_a + x_a;
                let p10 = row_a + x_b;
                let p01 = row_b + x_a;
                let p11 = row_b + x_b;
                let d = dst_row + px as usize * 4;
                dst_buf[d] = ((src_bgra[p00] as u16
                    + src_bgra[p10] as u16
                    + src_bgra[p01] as u16
                    + src_bgra[p11] as u16
                    + 2)
                    >> 2) as u8;
                dst_buf[d + 1] = ((src_bgra[p00 + 1] as u16
                    + src_bgra[p10 + 1] as u16
                    + src_bgra[p01 + 1] as u16
                    + src_bgra[p11 + 1] as u16
                    + 2)
                    >> 2) as u8;
                dst_buf[d + 2] = ((src_bgra[p00 + 2] as u16
                    + src_bgra[p10 + 2] as u16
                    + src_bgra[p01 + 2] as u16
                    + src_bgra[p11 + 2] as u16
                    + 2)
                    >> 2) as u8;
                dst_buf[d + 3] = 255;
            }
        }
    } else if zoom < 2.2 {
        // 中等放大（100%–220%）：双线性平滑插值，避免文字边缘锯齿抖动
        for py in dst_y0..dst_y1 {
            let fy = ((py as f32 + 0.5 - sy) * inv_zoom - 0.5 - src_origin.y as f32)
                .clamp(0.0, max_ly as f32);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(max_ly as usize);
            let wy = ((fy - y0 as f32) * 256.0).round() as u32;
            let iwy = 256 - wy;
            let row0 = y0 * src_w * 4;
            let row1 = y1 * src_w * 4;
            let d_row = py as usize * surf_w * 4;

            for px in dst_x0..dst_x1 {
                let fx = ((px as f32 + 0.5 - sx) * inv_zoom - 0.5 - src_origin.x as f32)
                    .clamp(0.0, max_lx as f32);
                let x0 = fx.floor() as usize;
                let x1 = (x0 + 1).min(max_lx as usize);
                let wx = ((fx - x0 as f32) * 256.0).round() as u32;
                let iwx = 256 - wx;
                let w00 = iwx * iwy;
                let w10 = wx * iwy;
                let w01 = iwx * wy;
                let w11 = wx * wy;
                let p00 = row0 + x0 * 4;
                let p10 = row0 + x1 * 4;
                let p01 = row1 + x0 * 4;
                let p11 = row1 + x1 * 4;
                let d = d_row + px as usize * 4;
                dst_buf[d] = ((src_bgra[p00] as u32 * w00
                    + src_bgra[p10] as u32 * w10
                    + src_bgra[p01] as u32 * w01
                    + src_bgra[p11] as u32 * w11
                    + 32_768)
                    >> 16) as u8;
                dst_buf[d + 1] = ((src_bgra[p00 + 1] as u32 * w00
                    + src_bgra[p10 + 1] as u32 * w10
                    + src_bgra[p01 + 1] as u32 * w01
                    + src_bgra[p11 + 1] as u32 * w11
                    + 32_768)
                    >> 16) as u8;
                dst_buf[d + 2] = ((src_bgra[p00 + 2] as u32 * w00
                    + src_bgra[p10 + 2] as u32 * w10
                    + src_bgra[p01 + 2] as u32 * w01
                    + src_bgra[p11 + 2] as u32 * w11
                    + 32_768)
                    >> 16) as u8;
                dst_buf[d + 3] = 255;
            }
        }
    } else {
        // 高倍放大（>= 220%）：保留清晰像素边界，便于像素级对齐
        for py in dst_y0..dst_y1 {
            let ly = (((py as f32 + 0.5 - sy) * inv_zoom).floor() as i32 - src_origin.y)
                .clamp(0, max_ly) as usize;
            let s_row = ly * src_w * 4;
            let d_row = py as usize * surf_w * 4;
            for px in dst_x0..dst_x1 {
                let lx = (((px as f32 + 0.5 - sx) * inv_zoom).floor() as i32 - src_origin.x)
                    .clamp(0, max_lx) as usize;
                let s_off = s_row + lx * 4;
                let d_off = d_row + px as usize * 4;
                dst_buf[d_off..d_off + 3].copy_from_slice(&src_bgra[s_off..s_off + 3]);
                dst_buf[d_off + 3] = 255;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_strip_cut_overlay(
    surface: &mut Surface<'_>,
    canvas_rc: PhysicalRect,
    sx: f32,
    sy: f32,
    sw: f32,
    sh: f32,
    zoom: f32,
    sel: super::state::StripSelection,
    scale: f32,
) {
    let (a, b) = sel.normalized();
    let dash_len = (5.0 * scale).round().max(4.0) as i32;
    let gap_len = (4.0 * scale).round().max(3.0) as i32;
    let thick = (1.5 * scale).round().max(1.0) as i32;

    match sel.orientation {
        StripOrientation::Vertical => {
            let x0 = (sx + a as f32 * zoom).round() as i32;
            let x1 = (sx + b as f32 * zoom).round() as i32;
            let y0 = sy.round() as i32;
            let y1 = (sy + sh).round() as i32;
            let band = PhysicalRect::new(x0, y0, (x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32);
            if let Some(vis) = band.intersect(&canvas_rc) {
                surface.fill_rect(
                    vis.x,
                    vis.y,
                    vis.width as i32,
                    vis.height as i32,
                    STRIP_FILL,
                );
                let cy0 = vis.y;
                let cy1 = vis.bottom();
                if x0 >= canvas_rc.x && x0 < canvas_rc.right() {
                    draw_dashed_vline(
                        surface,
                        x0,
                        cy0,
                        cy1,
                        thick,
                        dash_len,
                        gap_len,
                        STRIP_BORDER,
                    );
                }
                if x1 >= canvas_rc.x && x1 <= canvas_rc.right() {
                    draw_dashed_vline(
                        surface,
                        (x1 - thick).max(canvas_rc.x),
                        cy0,
                        cy1,
                        thick,
                        dash_len,
                        gap_len,
                        STRIP_BORDER,
                    );
                }
            }
        }
        StripOrientation::Horizontal => {
            let x0 = sx.round() as i32;
            let x1 = (sx + sw).round() as i32;
            let y0 = (sy + a as f32 * zoom).round() as i32;
            let y1 = (sy + b as f32 * zoom).round() as i32;
            let band = PhysicalRect::new(x0, y0, (x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32);
            if let Some(vis) = band.intersect(&canvas_rc) {
                surface.fill_rect(
                    vis.x,
                    vis.y,
                    vis.width as i32,
                    vis.height as i32,
                    STRIP_FILL,
                );
                let cx0 = vis.x;
                let cx1 = vis.right();
                if y0 >= canvas_rc.y && y0 < canvas_rc.bottom() {
                    draw_dashed_hline(
                        surface,
                        y0,
                        cx0,
                        cx1,
                        thick,
                        dash_len,
                        gap_len,
                        STRIP_BORDER,
                    );
                }
                if y1 >= canvas_rc.y && y1 <= canvas_rc.bottom() {
                    draw_dashed_hline(
                        surface,
                        (y1 - thick).max(canvas_rc.y),
                        cx0,
                        cx1,
                        thick,
                        dash_len,
                        gap_len,
                        STRIP_BORDER,
                    );
                }
            }
        }
    }
}

fn draw_rect_crop_overlay(
    surface: &mut Surface<'_>,
    canvas_rc: PhysicalRect,
    img_screen_rc: PhysicalRect,
    doc: &ImageEditorDoc,
    crop: PhysicalRect,
    scale: f32,
    texts: &mut Vec<TextRun>,
) {
    let Some(img_vis) = img_screen_rc.intersect(&canvas_rc) else {
        return;
    };
    let (x0f, y0f) = doc.viewport.image_to_client(
        crop.x as f32,
        crop.y as f32,
        canvas_rc,
        doc.width(),
        doc.height(),
    );
    let (x1f, y1f) = doc.viewport.image_to_client(
        crop.right() as f32,
        crop.bottom() as f32,
        canvas_rc,
        doc.width(),
        doc.height(),
    );
    let cx0 = (x0f.round() as i32).clamp(img_vis.x, img_vis.right());
    let cy0 = (y0f.round() as i32).clamp(img_vis.y, img_vis.bottom());
    let cx1 = (x1f.round() as i32).clamp(cx0, img_vis.right());
    let cy1 = (y1f.round() as i32).clamp(cy0, img_vis.bottom());

    // 选区外四块暗色半透明遮罩
    surface.fill_rect(
        img_vis.x,
        img_vis.y,
        img_vis.width as i32,
        cy0 - img_vis.y,
        CROP_MASK,
    );
    surface.fill_rect(
        img_vis.x,
        cy1,
        img_vis.width as i32,
        img_vis.bottom() - cy1,
        CROP_MASK,
    );
    surface.fill_rect(img_vis.x, cy0, cx0 - img_vis.x, cy1 - cy0, CROP_MASK);
    surface.fill_rect(cx1, cy0, img_vis.right() - cx1, cy1 - cy0, CROP_MASK);

    // 选区主题蓝边框 + 8 个拖拽控点
    let thick = (1.6 * scale).round().max(1.0) as i32;
    surface.fill_rect(cx0, cy0, cx1 - cx0, thick, ACCENT);
    surface.fill_rect(cx0, (cy1 - thick).max(cy0), cx1 - cx0, thick, ACCENT);
    surface.fill_rect(cx0, cy0, thick, cy1 - cy0, ACCENT);
    surface.fill_rect((cx1 - thick).max(cx0), cy0, thick, cy1 - cy0, ACCENT);

    let hr = (4.0 * scale).round() as i32;
    let mx = (cx0 + cx1) / 2;
    let my = (cy0 + cy1) / 2;
    for (hx, hy) in [
        (cx0, cy0),
        (mx, cy0),
        (cx1, cy0),
        (cx1, my),
        (cx1, cy1),
        (mx, cy1),
        (cx0, cy1),
        (cx0, my),
    ] {
        let box_rc = PhysicalRect::new(hx - hr, hy - hr, (hr * 2) as u32, (hr * 2) as u32);
        surface.fill_rounded_rect(box_rc, 2.0 * scale, WHITE);
        surface.stroke_rounded_rect(box_rc, 2.0 * scale, 1.2, ACCENT);
    }

    // 选区左上角实时尺寸胶囊
    let badge_text = format!("{} × {}", crop.width, crop.height);
    let bw = measure_text_width(&badge_text, TextStyle::UiCaption, scale).ceil() as i32
        + (14.0 * scale).round() as i32;
    let bh = (22.0 * scale).round() as i32;
    let bx = cx0.clamp(
        canvas_rc.x + 6,
        (canvas_rc.right() - bw - 6).max(canvas_rc.x + 6),
    );
    let by = if cy0 - bh - 6 >= canvas_rc.y + 4 {
        cy0 - bh - 6
    } else {
        cy0 + 6
    };
    let badge_rc = PhysicalRect::new(bx, by, bw as u32, bh as u32);
    surface.fill_rounded_rect(badge_rc, 5.0 * scale, Rgba::new(0x1F, 0x23, 0x29, 0xD8));
    texts.push(TextRun {
        x: badge_rc.x,
        y: badge_rc.y,
        width: bw,
        height: bh,
        text: badge_text,
        style: TextStyle::UiCaption,
        align: TextAlign::Center,
        color: WHITE,
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_dashed_vline(
    surface: &mut Surface<'_>,
    x: i32,
    y0: i32,
    y1: i32,
    thick: i32,
    dash: i32,
    gap: i32,
    color: Rgba,
) {
    let mut y = y0;
    while y < y1 {
        let seg = (y + dash).min(y1) - y;
        surface.fill_rect(x, y, thick, seg, color);
        y += dash + gap;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dashed_hline(
    surface: &mut Surface<'_>,
    y: i32,
    x0: i32,
    x1: i32,
    thick: i32,
    dash: i32,
    gap: i32,
    color: Rgba,
) {
    let mut x = x0;
    while x < x1 {
        let seg = (x + dash).min(x1) - x;
        surface.fill_rect(x, y, seg, thick, color);
        x += dash + gap;
    }
}

/// 将画布四角圆弧之外溢出的缩放图像像素重新涂回纯白底，确保圆角画布框边缘严丝合缝。
fn clip_rounded_corners_to_white(surface: &mut Surface<'_>, r: PhysicalRect, radius: f32) {
    let corner = (radius.ceil() as i32 + 1)
        .min(r.width as i32 / 2)
        .min(r.height as i32 / 2);
    if corner <= 0 {
        return;
    }
    let cx = r.x as f32 + r.width as f32 * 0.5;
    let cy = r.y as f32 + r.height as f32 * 0.5;
    let hx = r.width as f32 * 0.5 - radius;
    let hy = r.height as f32 * 0.5 - radius;

    for (y_range, x_range) in [
        (r.y..r.y + corner, r.x..r.x + corner),
        (r.y..r.y + corner, r.right() - corner..r.right()),
        (r.bottom() - corner..r.bottom(), r.x..r.x + corner),
        (
            r.bottom() - corner..r.bottom(),
            r.right() - corner..r.right(),
        ),
    ] {
        for py in y_range {
            let dy = (py as f32 + 0.5 - cy).abs() - hy;
            for px in x_range.clone() {
                let dx = (px as f32 + 0.5 - cx).abs() - hx;
                let ox = dx.max(0.0);
                let oy = dy.max(0.0);
                let dist = (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - radius;
                let outside = (dist + 0.5).clamp(0.0, 1.0);
                if outside > 0.0 {
                    surface.blend_pixel(px, py, WHITE, outside);
                }
            }
        }
    }
}

fn draw_strip_axis_bar(
    surface: &mut Surface<'_>,
    bar_rc: PhysicalRect,
    layout: &EditorLayout,
    doc: &ImageEditorDoc,
    hovered: Option<EditorControl>,
    texts: &mut Vec<TextRun>,
) {
    let s = layout.scale;
    let radius = bar_rc.height as f32 * 0.5;
    surface.draw_soft_shadow(bar_rc, radius, (2.5 * s).round() as i32);
    surface.fill_rounded_rect(bar_rc, radius, TOOLBAR_BG);
    surface.stroke_rounded_rect(bar_rc, radius, 1.0, TOOLBAR_BORDER);

    for hit in &layout.hits {
        let (label, active) = match hit.id {
            EditorControl::StyleStripAuto => ("自动", doc.strip_axis == StripAxisMode::Auto),
            EditorControl::StyleStripRow => ("裁剪行", doc.strip_axis == StripAxisMode::Row),
            EditorControl::StyleStripColumn => ("裁剪列", doc.strip_axis == StripAxisMode::Column),
            _ => continue,
        };
        let hov = hovered == Some(hit.id);
        let r = hit.rect.height as f32 * 0.5;
        draw_small_btn_bg(surface, hit.rect, active, hov, r);
        texts.push(TextRun {
            x: hit.rect.x,
            y: hit.rect.y,
            width: hit.rect.width as i32,
            height: hit.rect.height as i32,
            text: label.into(),
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: toolbar_icon_color(active, false),
        });
    }
}

fn draw_annotation_style_bar(
    surface: &mut Surface<'_>,
    bar_rc: PhysicalRect,
    layout: &EditorLayout,
    doc: &ImageEditorDoc,
    kind: ToolKind,
    hovered: Option<EditorControl>,
    texts: &mut Vec<TextRun>,
) {
    let s = layout.scale;
    let radius = 9.0 * s;
    surface.draw_soft_shadow(bar_rc, radius, (2.5 * s).round() as i32);
    surface.fill_rounded_rect(bar_rc, radius, TOOLBAR_BG);
    surface.stroke_rounded_rect(bar_rc, radius, 1.0, TOOLBAR_BORDER);

    let btn_r = 5.0 * s;
    let mut minus_rect = None;
    let mut plus_rect = None;

    for hit in &layout.hits {
        let hov = hovered == Some(hit.id);
        let cx = hit.rect.x as f32 + hit.rect.width as f32 * 0.5;
        let cy = hit.rect.y as f32 + hit.rect.height as f32 * 0.5;
        match hit.id {
            EditorControl::StyleColor(idx) => {
                let c = doc.canvas.palette[idx];
                let selected = doc.canvas.active_display_color() == c;
                let rad = hit.rect.width as f32 * 0.44;
                if selected {
                    surface.stroke_circle(cx, cy, rad + 2.0 * s, 1.6 * s, ACCENT);
                } else if hov {
                    surface.stroke_circle(cx, cy, rad + 1.5 * s, 1.2 * s, TEXT_HINT);
                }
                surface.fill_circle(cx, cy, rad, c);
                if c == WHITE {
                    surface.stroke_circle(cx, cy, rad, 1.0, CONTROL_BORDER);
                }
            }
            EditorControl::StyleShapeRect => {
                let active = doc.canvas.shape_kind == ShapeKind::Rect;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                draw_shape_rect_icon(surface, cx, cy, s * 0.85, toolbar_icon_color(active, false));
            }
            EditorControl::StyleShapeEllipse => {
                let active = doc.canvas.shape_kind == ShapeKind::Ellipse;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                draw_shape_ellipse_icon(
                    surface,
                    cx,
                    cy,
                    s * 0.85,
                    toolbar_icon_color(active, false),
                );
            }
            EditorControl::StyleShapeFilled => {
                let active = doc.canvas.shape_filled;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                let sz = (11.0 * s).round() as u32;
                let sq = PhysicalRect::new(
                    (cx - sz as f32 * 0.5).round() as i32,
                    (cy - sz as f32 * 0.5).round() as i32,
                    sz,
                    sz,
                );
                let fg = toolbar_icon_color(active, false);
                if active {
                    surface.fill_rounded_rect(sq, 2.5 * s, fg);
                } else {
                    surface.stroke_rounded_rect(sq, 2.5 * s, 1.5 * s, fg);
                }
            }
            EditorControl::StyleMosaicPixelate => {
                let active = doc.canvas.mosaic_effect == MosaicEffect::Pixelate;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                texts.push(TextRun {
                    x: hit.rect.x,
                    y: hit.rect.y,
                    width: hit.rect.width as i32,
                    height: hit.rect.height as i32,
                    text: "马赛克".into(),
                    style: TextStyle::UiCaption,
                    align: TextAlign::Center,
                    color: toolbar_icon_color(active, false),
                });
            }
            EditorControl::StyleMosaicBlur => {
                let active = doc.canvas.mosaic_effect == MosaicEffect::Blur;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                texts.push(TextRun {
                    x: hit.rect.x,
                    y: hit.rect.y,
                    width: hit.rect.width as i32,
                    height: hit.rect.height as i32,
                    text: "模糊".into(),
                    style: TextStyle::UiCaption,
                    align: TextAlign::Center,
                    color: toolbar_icon_color(active, false),
                });
            }
            EditorControl::StyleTextBold => {
                let active = doc.canvas.text_bold;
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                draw_text_bold_icon(surface, cx, cy, s * 0.85, toolbar_icon_color(active, false));
            }
            EditorControl::StyleSizeMinus => {
                minus_rect = Some(hit.rect);
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                surface.draw_line_aa(cx - 4.5 * s, cy, cx + 4.5 * s, cy, 1.6 * s, TOOLBAR_ICON);
            }
            EditorControl::StyleSizePlus => {
                plus_rect = Some(hit.rect);
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                surface.draw_line_aa(cx - 4.5 * s, cy, cx + 4.5 * s, cy, 1.6 * s, TOOLBAR_ICON);
                surface.draw_line_aa(cx, cy - 4.5 * s, cx, cy + 4.5 * s, 1.6 * s, TOOLBAR_ICON);
            }
            _ => {}
        }
    }

    if let (Some(mr), Some(pr)) = (minus_rect, plus_rect) {
        let value = if kind == ToolKind::Mosaic {
            doc.canvas.mosaic_strength
        } else {
            doc.canvas.current_size_value()
        };
        texts.push(TextRun {
            x: mr.right(),
            y: bar_rc.y,
            width: (pr.x - mr.right()).max(20),
            height: bar_rc.height as i32,
            text: value.to_string(),
            style: TextStyle::UiSemibold,
            align: TextAlign::Center,
            color: TOOLBAR_ICON,
        });
    }
}

fn draw_small_btn_bg(
    surface: &mut Surface<'_>,
    rc: PhysicalRect,
    active: bool,
    hovered: bool,
    radius: f32,
) {
    if active {
        surface.fill_rounded_rect(rc, radius, TOOLBAR_ACTIVE);
    } else if hovered {
        surface.fill_rounded_rect(rc, radius, TOOLBAR_HOVER);
    }
}

fn draw_chrome_and_toolbar_buttons(
    surface: &mut Surface<'_>,
    layout: &EditorLayout,
    doc: &ImageEditorDoc,
    topmost: bool,
    hovered: Option<EditorControl>,
) {
    let s = layout.scale;
    let btn_r = 6.0 * s;
    let icon_box = 18.5 * s;
    let cap_icon_box = 16.0 * s;

    for hit in &layout.hits {
        let hov = hovered == Some(hit.id);
        let cx = hit.rect.x as f32 + hit.rect.width as f32 * 0.5;
        let cy = hit.rect.y as f32 + hit.rect.height as f32 * 0.5;

        match hit.id {
            EditorControl::ToggleTopmost => {
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                let fg = if topmost {
                    if hov {
                        ACCENT_HOVER
                    } else {
                        ACCENT
                    }
                } else if hov {
                    TOOLBAR_ICON
                } else {
                    TEXT_HINT
                };
                draw_toolbar_icon_sized(surface, ToolbarAction::Pin, cx, cy, cap_icon_box, fg);
            }
            EditorControl::Minimize => {
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                draw_minimize_icon(
                    surface,
                    cx,
                    cy,
                    cap_icon_box,
                    if hov { TOOLBAR_ICON } else { TEXT_MUTED },
                );
            }
            EditorControl::Close => {
                if hov {
                    surface.fill_rounded_rect(hit.rect, btn_r, DANGER_BTN_HOVER);
                }
                let fg = if hov { WHITE } else { TEXT_MUTED };
                draw_toolbar_icon_sized(surface, ToolbarAction::Cancel, cx, cy, cap_icon_box, fg);
            }
            EditorControl::Tool(tool) => {
                let active = doc.active_tool == Some(tool);
                draw_small_btn_bg(surface, hit.rect, active, hov, btn_r);
                let fg = toolbar_icon_color(active, false);
                match tool {
                    EditorTool::StripCut => draw_strip_cut_icon(surface, cx, cy, icon_box, fg),
                    EditorTool::RectCrop => draw_crop_icon(surface, cx, cy, icon_box, fg),
                    EditorTool::Annotate(kind) => draw_toolbar_icon_sized(
                        surface,
                        ToolbarAction::Tool(kind),
                        cx,
                        cy,
                        icon_box,
                        fg,
                    ),
                }
            }
            EditorControl::Undo => {
                let disabled = !doc.can_undo();
                draw_small_btn_bg(surface, hit.rect, false, hov && !disabled, btn_r);
                let fg = if disabled {
                    TOOLBAR_ICON_DISABLED
                } else {
                    TOOLBAR_ICON
                };
                draw_toolbar_icon_sized(surface, ToolbarAction::Undo, cx, cy, icon_box, fg);
            }
            EditorControl::Redo => {
                let disabled = !doc.can_redo();
                draw_small_btn_bg(surface, hit.rect, false, hov && !disabled, btn_r);
                let fg = if disabled {
                    TOOLBAR_ICON_DISABLED
                } else {
                    TOOLBAR_ICON
                };
                draw_redo_icon(surface, cx, cy, icon_box, fg);
            }
            EditorControl::Pin => {
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                draw_toolbar_icon_sized(
                    surface,
                    ToolbarAction::Pin,
                    cx,
                    cy,
                    icon_box,
                    TOOLBAR_ICON,
                );
            }
            EditorControl::Save => {
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                draw_toolbar_icon_sized(
                    surface,
                    ToolbarAction::Save,
                    cx,
                    cy,
                    icon_box,
                    TOOLBAR_ICON,
                );
            }
            EditorControl::Copy => {
                draw_small_btn_bg(surface, hit.rect, false, hov, btn_r);
                draw_toolbar_icon_sized(
                    surface,
                    ToolbarAction::Copy,
                    cx,
                    cy,
                    icon_box,
                    if hov { ACCENT } else { TOOLBAR_ICON },
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use rustpin_core::CapturedFrame;

    use super::*;

    fn make_gradient_frame(w: u32, h: u32) -> CapturedFrame {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                bgra[off] = (x * 255 / w.max(1)) as u8;
                bgra[off + 1] = (y * 255 / h.max(1)) as u8;
                bgra[off + 2] = 0x80;
                bgra[off + 3] = 255;
            }
        }
        CapturedFrame {
            bounds: PhysicalRect::new(0, 0, w, h),
            bgra,
        }
    }

    #[test]
    fn blit_viewport_image_preserves_aspect_ratio_and_alignment_at_all_zooms() {
        // 源图大于视口，专门验证 100%、150%、250% 放大超过画布尺寸时不发生裁切偏移或拉伸变形
        let frame = make_gradient_frame(400, 300);
        let canvas_rc = PhysicalRect::new(10, 10, 180, 140);

        for with_annotation in [false, true] {
            let mut doc = ImageEditorDoc::new(frame.clone());
            if with_annotation {
                // 在左上角 (2, 2) 放置一个不影响中心采样点的小标注，覆盖带标注与无标注双缓存路径
                doc.select_tool(Some(EditorTool::Annotate(ToolKind::Step)));
                doc.canvas.begin_draw(PhysicalPoint::new(2, 2));
            }
            let mut cache = CompositeCache::default();

            for zoom in [0.5f32, 1.0, 1.5, 1.76, 2.5] {
                doc.viewport.zoom = zoom;
                doc.viewport.pan_x = -25.0;
                doc.viewport.pan_y = 18.0;

                let mut buf = vec![0u8; 200 * 160 * 4];
                let mut surface = Surface::new(200, 160, &mut buf);
                let (sx, sy, sw, sh) =
                    doc.viewport
                        .image_screen_rect(canvas_rc, doc.width(), doc.height());
                blit_viewport_image(&mut surface, &doc, &mut cache, canvas_rc, sx, sy, sw, sh);

                // 校验视口内多个采样点精确对应原图 (x, y) 渐变值（右侧与底侧绝不被错误钳制）
                for &(px, py) in &[(40i32, 40i32), (100, 80), (165, 130)] {
                    let fx = (px as f32 + 0.5 - sx) / zoom;
                    let fy = (py as f32 + 0.5 - sy) / zoom;
                    if fx < 30.0 || fy < 30.0 || fx >= 398.0 || fy >= 298.0 {
                        continue;
                    }
                    let exp_b = (fx * 255.0 / 400.0).round() as i32;
                    let exp_g = (fy * 255.0 / 300.0).round() as i32;
                    let off = (py as usize * 200 + px as usize) * 4;
                    let got_b = buf[off] as i32;
                    let got_g = buf[off + 1] as i32;
                    assert!(
                        (got_b - exp_b).abs() <= 3 && (got_g - exp_g).abs() <= 3,
                        "mismatch at zoom={zoom} ann={with_annotation} pt=({px},{py}): got=({got_b},{got_g}) exp=({exp_b},{exp_g})"
                    );
                }
            }
        }
    }
}
