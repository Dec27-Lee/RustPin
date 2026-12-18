//! Direct2D 矢量与文字标注高精度光栅化引擎。
//!
//! 解决纯软件逐段绘制带来的四大痛点：
//! 1. 实心箭头三角无锯齿（解析覆盖抗锯齿 `FillGeometry`）；
//! 2. 画笔、折线、弯曲箭头与圆角/直角矩形采用单路径 `ID2D1PathGeometry` 一次合成，彻底消除拐点与分段接缝处的透明度叠加黑斑；
//! 3. 手绘画笔采用二次贝塞尔中点平滑，告别快速拖动的折线棱角；
//! 4. 标注文字通过 DirectWrite + Direct2D `PushLayer` 均匀圆角描边直接合成到底图，彻底消除位图膨胀与双重伽马导致的发糊毛边。

use std::cell::RefCell;
use std::f32::consts::TAU;
use std::mem::size_of;
use std::ptr::null_mut;

use rustpin_core::{PhysicalPoint, PhysicalRect, Rgba};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_CUSTOM,
    D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_LAYER_OPTIONS_NONE,
    D2D1_LAYER_PARAMETERS, D2D1_LINE_JOIN_MITER, D2D1_LINE_JOIN_ROUND,
    D2D1_QUADRATIC_BEZIER_SEGMENT, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::IDWriteFactory;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};

use crate::text::{create_canvas_text_layout, with_canvas_d2d};

use super::draw::{draw_mosaic_annotation, draw_watermark_tile};
use super::{Annotation, AnnotationCanvas, ArrowStyle, LineStyle, ShapeKind, StrokeMode, WHITE};

// 保留导入防止未来渐变扩展或编译校验告警
#[allow(dead_code)]
type _UnusedStop = D2D1_GRADIENT_STOP;

struct ScratchDib {
    mem_dc: HDC,
    bitmap: HBITMAP,
    prev: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl ScratchDib {
    fn new(width: i32, height: i32) -> Option<Self> {
        let w = width.max(1);
        let h = height.max(1);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let mem_dc = CreateCompatibleDC(HDC::default());
            if mem_dc.is_invalid() {
                return None;
            }
            let mut bits = null_mut();
            let Ok(bitmap) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(mem_dc);
                return None;
            };
            let prev = SelectObject(mem_dc, bitmap);
            Some(Self {
                mem_dc,
                bitmap,
                prev,
                bits: bits as *mut u8,
                width: w,
                height: h,
            })
        }
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        let len = (self.width as usize) * (self.height as usize) * 4;
        unsafe { std::slice::from_raw_parts_mut(self.bits, len) }
    }

    fn copy_in(
        &mut self,
        src_bgra: &[u8],
        src_width: usize,
        rx: usize,
        ry: usize,
        rw: usize,
        rh: usize,
    ) {
        let dst_stride = self.width as usize * 4;
        let src_stride = src_width * 4;
        let row_bytes = rw * 4;
        let dst = self.pixels_mut();
        for y in 0..rh {
            let s_off = (ry + y) * src_stride + rx * 4;
            let d_off = y * dst_stride;
            dst[d_off..d_off + row_bytes].copy_from_slice(&src_bgra[s_off..s_off + row_bytes]);
        }
    }

    fn copy_out(
        &mut self,
        dst_bgra: &mut [u8],
        dst_width: usize,
        rx: usize,
        ry: usize,
        rw: usize,
        rh: usize,
    ) {
        let src_stride = self.width as usize * 4;
        let dst_stride = dst_width * 4;
        let row_bytes = rw * 4;
        let src = self.pixels_mut();
        for y in 0..rh {
            let s_off = y * src_stride;
            let d_off = (ry + y) * dst_stride + rx * 4;
            let dst_row = &mut dst_bgra[d_off..d_off + row_bytes];
            dst_row.copy_from_slice(&src[s_off..s_off + row_bytes]);
            for px in dst_row.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }
    }
}

impl Drop for ScratchDib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.prev);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

thread_local! {
    static SCRATCH_DIB: RefCell<Option<ScratchDib>> = const { RefCell::new(None) };
}

/// 在应用进入托盘空闲态时释放线程级 Direct2D 标注离屏缓冲。
pub fn release_d2d_cache() {
    SCRATCH_DIB.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

#[inline]
fn rgba_to_d2d(c: Rgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: c.a as f32 / 255.0,
    }
}

#[inline]
fn pt_f(p: PhysicalPoint, origin: PhysicalPoint) -> D2D_POINT_2F {
    D2D_POINT_2F {
        x: (p.x - origin.x) as f32 + 0.5,
        y: (p.y - origin.y) as f32 + 0.5,
    }
}

unsafe fn make_stroke_style(
    d2d: &ID2D1Factory,
    line_style: LineStyle,
    sharp_join: bool,
) -> Option<ID2D1StrokeStyle> {
    let pattern = line_style.pattern();
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_ROUND,
        lineJoin: if sharp_join {
            D2D1_LINE_JOIN_MITER
        } else {
            D2D1_LINE_JOIN_ROUND
        },
        miterLimit: 4.0,
        dashStyle: if pattern.is_empty() {
            D2D1_DASH_STYLE_SOLID
        } else {
            D2D1_DASH_STYLE_CUSTOM
        },
        dashOffset: 0.0,
    };
    if pattern.is_empty() {
        d2d.CreateStrokeStyle(&props, None).ok()
    } else {
        d2d.CreateStrokeStyle(&props, Some(pattern)).ok()
    }
}

/// 尝试通过 Direct2D + DirectWrite 渲染画布上的全部标注（含马赛克/水印按精确 Z 序穿插合成）。
/// 成功返回 `true`；仅在极端无 Direct2D 环境返回 `false` 以便回退软件渲染。
pub(super) fn render_canvas_d2d(
    canvas: &AnnotationCanvas,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
    watermark_origin: Option<PhysicalPoint>,
) -> bool {
    if width == 0 || height == 0 {
        return true;
    }

    let (rx0, ry0, rw, rh) = if let Some(cl) = clip {
        let x0 = (cl.x - origin.x).clamp(0, width as i32);
        let y0 = (cl.y - origin.y).clamp(0, height as i32);
        let x1 = (cl.right() - origin.x).clamp(x0, width as i32);
        let y1 = (cl.bottom() - origin.y).clamp(y0, height as i32);
        (
            x0 as usize,
            y0 as usize,
            (x1 - x0) as usize,
            (y1 - y0) as usize,
        )
    } else {
        (0, 0, width, height)
    };
    if rw == 0 || rh == 0 {
        return true;
    }

    let sub_origin = PhysicalPoint::new(origin.x + rx0 as i32, origin.y + ry0 as i32);
    let sub_clip = Some(PhysicalRect::new(
        sub_origin.x,
        sub_origin.y,
        rw as u32,
        rh as u32,
    ));

    SCRATCH_DIB.with(|cell| {
        let mut slot = cell.borrow_mut();
        let need_realloc = match slot.as_ref() {
            Some(d) => d.width < rw as i32 || d.height < rh as i32,
            None => true,
        };
        if need_realloc {
            let alloc_w = (rw as i32).max(slot.as_ref().map_or(0, |d| d.width));
            let alloc_h = (rh as i32).max(slot.as_ref().map_or(0, |d| d.height));
            *slot = ScratchDib::new(alloc_w, alloc_h);
        }
        let Some(dib) = slot.as_mut() else {
            return false;
        };

        dib.copy_in(bgra, width, rx0, ry0, rw, rh);

        let bind_rect = RECT {
            left: 0,
            top: 0,
            right: rw as i32,
            bottom: rh as i32,
        };
        let dib_stride = dib.width as usize;
        let dib_dc = dib.mem_dc;

        // 按精确 Z 序合并连续矢量批次送入 Direct2D，遇到像素特效（马赛克/水印）时先结束当前 D2D 批次
        // 并释放 `DWRITE_ENGINE` 借用，避免水印首次生成文字遮罩时触发线程级 RefCell 重入。
        let all_items: Vec<&Annotation> = canvas.items.iter().chain(canvas.draft.iter()).collect();
        let mut cursor = 0usize;
        while cursor < all_items.len() {
            match all_items[cursor] {
                Annotation::Mosaic {
                    mode,
                    rect,
                    points,
                    brush_radius,
                    effect,
                    strength,
                } => {
                    draw_mosaic_annotation(
                        *mode,
                        *rect,
                        points,
                        *brush_radius,
                        *effect,
                        *strength,
                        dib.pixels_mut(),
                        dib_stride,
                        rh,
                        sub_origin,
                        sub_clip,
                    );
                    cursor += 1;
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
                    draw_watermark_tile(
                        text,
                        *color,
                        *font_size,
                        *opacity,
                        *angle_deg,
                        *spacing,
                        *offset_x,
                        *offset_y,
                        dib.pixels_mut(),
                        dib_stride,
                        rh,
                        sub_origin,
                        sub_clip,
                        watermark_origin,
                    );
                    cursor += 1;
                }
                _ => {
                    let batch_start = cursor;
                    while cursor < all_items.len()
                        && !matches!(
                            all_items[cursor],
                            Annotation::Mosaic { .. } | Annotation::Watermark { .. }
                        )
                    {
                        cursor += 1;
                    }
                    let batch = &all_items[batch_start..cursor];
                    let ok = with_canvas_d2d(|d2d, dwrite, dc_rt, brush, set_text_mode| unsafe {
                        if dc_rt.BindDC(dib_dc, &bind_rect).is_err() {
                            return false;
                        }
                        dc_rt.BeginDraw();
                        dc_rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        for item in batch {
                            draw_vector_item_d2d(
                                item,
                                d2d,
                                dwrite,
                                dc_rt,
                                brush,
                                set_text_mode,
                                sub_origin,
                            );
                        }
                        let _ = dc_rt.EndDraw(None, None);
                        true
                    })
                    .unwrap_or(false);
                    if !ok {
                        return false;
                    }
                }
            }
        }

        let has_overlays = matches!(
            &canvas.draft,
            Some(Annotation::Mosaic {
                mode: StrokeMode::Rect,
                rect,
                ..
            }) if rect.width >= 2 && rect.height >= 2
        ) || canvas.polyline_draft.is_some()
            || canvas.editing_text.is_some()
            || canvas
                .eraser_rect
                .is_some_and(|a| a.width >= 2 && a.height >= 2);

        if has_overlays {
            let ok = with_canvas_d2d(|d2d, dwrite, dc_rt, brush, set_text_mode| unsafe {
                if dc_rt.BindDC(dib_dc, &bind_rect).is_err() {
                    return false;
                }
                dc_rt.BeginDraw();
                dc_rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

                if let Some(Annotation::Mosaic {
                    mode: StrokeMode::Rect,
                    rect,
                    ..
                }) = &canvas.draft
                {
                    if rect.width >= 2 && rect.height >= 2 {
                        draw_dashed_guide_rect_d2d(
                            d2d,
                            dc_rt,
                            brush,
                            *rect,
                            Rgba {
                                a: 0xE6,
                                ..crate::theme::ACCENT
                            },
                            1.5,
                            sub_origin,
                        );
                    }
                }

                if let Some(pd) = &canvas.polyline_draft {
                    if pd.points.len() >= 2 {
                        draw_polyline_d2d(
                            d2d,
                            dc_rt,
                            brush,
                            &pd.points,
                            &[],
                            pd.color,
                            pd.thickness,
                            pd.line_style,
                            sub_origin,
                        );
                    }
                    if let Some(&last) = pd.points.last() {
                        if (pd.preview.x - last.x).abs() >= 2 || (pd.preview.y - last.y).abs() >= 2
                        {
                            let preview_color = Rgba::new(pd.color.r, pd.color.g, pd.color.b, 200);
                            let stroke = make_stroke_style(d2d, pd.line_style, false);
                            brush.SetColor(&rgba_to_d2d(preview_color));
                            dc_rt.DrawLine(
                                pt_f(last, sub_origin),
                                pt_f(pd.preview, sub_origin),
                                brush,
                                pd.thickness,
                                stroke.as_ref(),
                            );
                        }
                    }
                }

                if let Some(edit) = &canvas.editing_text {
                    let display = format!("{}|", edit.text);
                    draw_text_d2d(
                        dwrite,
                        dc_rt,
                        brush,
                        set_text_mode,
                        edit.pos,
                        &display,
                        edit.color,
                        edit.font_size,
                        edit.bold,
                        edit.italic,
                        edit.outline,
                        sub_origin,
                    );
                }

                if let Some(area) = canvas.eraser_rect {
                    if area.width >= 2 && area.height >= 2 {
                        draw_dashed_guide_rect_d2d(
                            d2d,
                            dc_rt,
                            brush,
                            area,
                            Rgba::new(0xFF, 0x3B, 0x30, 0xCC),
                            1.5,
                            sub_origin,
                        );
                    }
                }

                let _ = dc_rt.EndDraw(None, None);
                true
            })
            .unwrap_or(false);
            if !ok {
                return false;
            }
        }

        dib.copy_out(bgra, width, rx0, ry0, rw, rh);
        true
    })
}

unsafe fn draw_dashed_guide_rect_d2d(
    d2d: &ID2D1Factory,
    dc_rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    rect: PhysicalRect,
    color: Rgba,
    thickness: f32,
    origin: PhysicalPoint,
) {
    let l = (rect.x - origin.x) as f32 + 0.5;
    let t = (rect.y - origin.y) as f32 + 0.5;
    let r = (rect.right() - origin.x) as f32 - 0.5;
    let b = (rect.bottom() - origin.y) as f32 - 0.5;
    if r <= l || b <= t {
        return;
    }
    let stroke = make_stroke_style(d2d, LineStyle::Dash, true);
    brush.SetColor(&rgba_to_d2d(color));
    dc_rt.DrawRectangle(
        &D2D_RECT_F {
            left: l,
            top: t,
            right: r,
            bottom: b,
        },
        brush,
        thickness,
        stroke.as_ref(),
    );
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_vector_item_d2d(
    item: &Annotation,
    d2d: &ID2D1Factory,
    dwrite: &IDWriteFactory,
    dc_rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    set_text_mode: &dyn Fn(f32),
    origin: PhysicalPoint,
) {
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
            draw_shape_d2d(
                d2d,
                dc_rt,
                brush,
                *kind,
                *rect,
                *color,
                *thickness,
                *line_style,
                *filled,
                *corner_radius,
                origin,
            );
        }
        Annotation::Arrow {
            start,
            end,
            control,
            color,
            thickness,
            style,
        } => {
            draw_arrow_d2d(
                d2d, dc_rt, brush, *start, *end, *control, *color, *thickness, *style, origin,
            );
        }
        Annotation::Polyline {
            points,
            controls,
            color,
            thickness,
            line_style,
        } => {
            draw_polyline_d2d(
                d2d,
                dc_rt,
                brush,
                points,
                controls,
                *color,
                *thickness,
                *line_style,
                origin,
            );
        }
        Annotation::Pen {
            points,
            color,
            thickness,
            line_style,
        } => {
            draw_pen_smooth_d2d(
                d2d,
                dc_rt,
                brush,
                points,
                *color,
                *thickness,
                *line_style,
                origin,
            );
        }
        Annotation::Step {
            center,
            number,
            format,
            color,
            size,
        } => {
            let radius = *size as f32 * 0.5;
            let cx = (center.x - origin.x) as f32 + 0.5;
            let cy = (center.y - origin.y) as f32 + 0.5;
            let border = (radius * 0.12).clamp(2.0, 4.0);
            brush.SetColor(&rgba_to_d2d(WHITE));
            dc_rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: radius + border,
                    radiusY: radius + border,
                },
                brush,
            );
            brush.SetColor(&rgba_to_d2d(*color));
            dc_rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: radius,
                    radiusY: radius,
                },
                brush,
            );

            let label = format.format_value(*number);
            let text_color = if *color == WHITE {
                Rgba::new(0x1F, 0x23, 0x29, 0xFF)
            } else {
                WHITE
            };
            let char_count = label.chars().count().max(1) as f32;
            let font_px = ((radius * 2.0 * 0.56) / (1.0 + (char_count - 1.0) * 0.32))
                .round()
                .clamp(11.0, 48.0);
            if let Some((layout, left, top, tw, th)) =
                create_canvas_text_layout(dwrite, &label, font_px, true, false)
            {
                set_text_mode(font_px);
                brush.SetColor(&rgba_to_d2d(text_color));
                dc_rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: (cx - tw * 0.5 - left).round(),
                        y: (cy - th * 0.5 - top).round(),
                    },
                    &layout,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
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
            draw_text_d2d(
                dwrite,
                dc_rt,
                brush,
                set_text_mode,
                *pos,
                text,
                *color,
                *font_size,
                *bold,
                *italic,
                *outline,
                origin,
            );
        }
        Annotation::Mosaic { .. } | Annotation::Watermark { .. } => {}
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_shape_d2d(
    d2d: &ID2D1Factory,
    dc_rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    kind: ShapeKind,
    rect: PhysicalRect,
    color: Rgba,
    thickness: f32,
    line_style: LineStyle,
    filled: bool,
    corner_radius: f32,
    origin: PhysicalPoint,
) {
    brush.SetColor(&rgba_to_d2d(color));
    let l = (rect.x - origin.x) as f32;
    let t = (rect.y - origin.y) as f32;
    let r = l + rect.width as f32;
    let b = t + rect.height as f32;

    match kind {
        ShapeKind::Rect => {
            let rad = corner_radius.min(rect.width.min(rect.height) as f32 * 0.5);
            if filled {
                let d2r = D2D_RECT_F {
                    left: l,
                    top: t,
                    right: r,
                    bottom: b,
                };
                if rad > 0.5 {
                    dc_rt.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: d2r,
                            radiusX: rad,
                            radiusY: rad,
                        },
                        brush,
                    );
                } else {
                    dc_rt.FillRectangle(&d2r, brush);
                }
            } else {
                // 奇数像素线宽做 0.5px 网格对齐，让水平/垂直边框 100% 锐利不发虚。
                let snap = if (thickness.round() as i32) % 2 != 0 {
                    0.5
                } else {
                    0.0
                };
                let d2r = D2D_RECT_F {
                    left: l + snap,
                    top: t + snap,
                    right: r - snap,
                    bottom: b - snap,
                };
                let stroke = make_stroke_style(d2d, line_style, rad <= 0.5);
                if rad > 0.5 {
                    dc_rt.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: d2r,
                            radiusX: rad,
                            radiusY: rad,
                        },
                        brush,
                        thickness,
                        stroke.as_ref(),
                    );
                } else {
                    dc_rt.DrawRectangle(&d2r, brush, thickness, stroke.as_ref());
                }
            }
        }
        ShapeKind::Ellipse => {
            let ell = D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: (l + r) * 0.5,
                    y: (t + b) * 0.5,
                },
                radiusX: (rect.width as f32 * 0.5).max(0.5),
                radiusY: (rect.height as f32 * 0.5).max(0.5),
            };
            if filled {
                dc_rt.FillEllipse(&ell, brush);
            } else {
                let stroke = make_stroke_style(d2d, line_style, false);
                dc_rt.DrawEllipse(&ell, brush, thickness, stroke.as_ref());
            }
        }
    }
}

/// 沿二次贝塞尔曲线 `B(t)` 采样精确的解析子曲线控制点（de Casteljau 裁剪 `[t0, t1]`），
/// 用于实心/锥形弯曲箭头截短杆身，彻底避免箭头尖端穿帮。
fn sub_quad_bezier(
    p0: (f32, f32),
    c: (f32, f32),
    p1: (f32, f32),
    t0: f32,
    t1: f32,
) -> ((f32, f32), (f32, f32), (f32, f32)) {
    let eval = |t: f32| {
        let inv = 1.0 - t;
        (
            inv * inv * p0.0 + 2.0 * inv * t * c.0 + t * t * p1.0,
            inv * inv * p0.1 + 2.0 * inv * t * c.1 + t * t * p1.1,
        )
    };
    let deriv = |t: f32| {
        (
            2.0 * (1.0 - t) * (c.0 - p0.0) + 2.0 * t * (p1.0 - c.0),
            2.0 * (1.0 - t) * (c.1 - p0.1) + 2.0 * t * (p1.1 - c.1),
        )
    };
    let q0 = eval(t0);
    let q1 = eval(t1);
    let d0 = deriv(t0);
    let dt = (t1 - t0) * 0.5;
    let qc = (q0.0 + d0.0 * dt, q0.1 + d0.1 * dt);
    (q0, qc, q1)
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_arrow_d2d(
    d2d: &ID2D1Factory,
    dc_rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    start: PhysicalPoint,
    end: PhysicalPoint,
    control: Option<PhysicalPoint>,
    color: Rgba,
    thickness: f32,
    style: ArrowStyle,
    origin: PhysicalPoint,
) {
    let s = pt_f(start, origin);
    let e = pt_f(end, origin);
    let dx = e.x - s.x;
    let dy = e.y - s.y;
    let chord_len = dx.hypot(dy);
    if chord_len < 4.0 && control.is_none() {
        return;
    }
    let base_ux = if chord_len > 0.5 { dx / chord_len } else { 1.0 };
    let base_uy = if chord_len > 0.5 { dy / chord_len } else { 0.0 };

    let ctrl_f = control.map(|c| pt_f(c, origin));
    let (ux0, uy0, ux1, uy1, approx_len) = if let Some(c) = ctrl_f {
        let sdx = c.x - s.x;
        let sdy = c.y - s.y;
        let slen = sdx.hypot(sdy);
        let (u0x, u0y) = if slen > 1.0 {
            (sdx / slen, sdy / slen)
        } else {
            (base_ux, base_uy)
        };
        let edx = e.x - c.x;
        let edy = e.y - c.y;
        let elen = edx.hypot(edy);
        let (u1x, u1y) = if elen > 1.0 {
            (edx / elen, edy / elen)
        } else {
            (base_ux, base_uy)
        };
        (u0x, u0y, u1x, u1y, (chord_len + slen + elen) * 0.5)
    } else {
        (base_ux, base_uy, base_ux, base_uy, chord_len)
    };

    let head = (thickness * 3.6).clamp(14.0, 56.0);
    let wing = head * 0.56;
    let round_stroke = make_stroke_style(d2d, LineStyle::Solid, false);
    brush.SetColor(&rgba_to_d2d(color));

    let draw_shaft_trimmed = |trim_start: f32, trim_end: f32| {
        let t0 = (trim_start / approx_len.max(1.0)).clamp(0.0, 0.45);
        let t1 = (1.0 - trim_end / approx_len.max(1.0)).clamp(t0 + 0.02, 1.0);
        if let Some(c) = ctrl_f {
            let (q0, qc, q1) = sub_quad_bezier((s.x, s.y), (c.x, c.y), (e.x, e.y), t0, t1);
            if let Ok(path) = d2d.CreatePathGeometry() {
                if let Ok(sink) = path.Open() {
                    sink.BeginFigure(D2D_POINT_2F { x: q0.0, y: q0.1 }, D2D1_FIGURE_BEGIN_HOLLOW);
                    sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                        point1: D2D_POINT_2F { x: qc.0, y: qc.1 },
                        point2: D2D_POINT_2F { x: q1.0, y: q1.1 },
                    });
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    let _ = sink.Close();
                    dc_rt.DrawGeometry(&path, brush, thickness, round_stroke.as_ref());
                }
            }
        } else {
            let p0 = D2D_POINT_2F {
                x: s.x + base_ux * trim_start,
                y: s.y + base_uy * trim_start,
            };
            let p1 = D2D_POINT_2F {
                x: e.x - base_ux * trim_end,
                y: e.y - base_uy * trim_end,
            };
            dc_rt.DrawLine(p0, p1, brush, thickness, round_stroke.as_ref());
        }
    };

    let draw_open_head = |tip: D2D_POINT_2F, ux: f32, uy: f32, h: f32, w: f32| {
        let bx = tip.x - ux * h;
        let by = tip.y - uy * h;
        let left = D2D_POINT_2F {
            x: bx - uy * w,
            y: by + ux * w,
        };
        let right = D2D_POINT_2F {
            x: bx + uy * w,
            y: by - ux * w,
        };
        if let Ok(path) = d2d.CreatePathGeometry() {
            if let Ok(sink) = path.Open() {
                sink.BeginFigure(left, D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddLine(tip);
                sink.AddLine(right);
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                let _ = sink.Close();
                dc_rt.DrawGeometry(&path, brush, thickness, round_stroke.as_ref());
            }
        }
    };

    let draw_filled_head = |tip: D2D_POINT_2F, ux: f32, uy: f32, h: f32, w: f32| {
        let bx = tip.x - ux * h;
        let by = tip.y - uy * h;
        let left = D2D_POINT_2F {
            x: bx - uy * w,
            y: by + ux * w,
        };
        let right = D2D_POINT_2F {
            x: bx + uy * w,
            y: by - ux * w,
        };
        if let Ok(path) = d2d.CreatePathGeometry() {
            if let Ok(sink) = path.Open() {
                sink.BeginFigure(tip, D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLine(left);
                sink.AddLine(right);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                let _ = sink.Close();
                dc_rt.FillGeometry(&path, brush, None);
            }
        }
    };

    let draw_end_bar = |pt: D2D_POINT_2F, ux: f32, uy: f32, half_len: f32| {
        let a = D2D_POINT_2F {
            x: pt.x - uy * half_len,
            y: pt.y + ux * half_len,
        };
        let b = D2D_POINT_2F {
            x: pt.x + uy * half_len,
            y: pt.y - ux * half_len,
        };
        dc_rt.DrawLine(a, b, brush, thickness, round_stroke.as_ref());
    };

    match style {
        ArrowStyle::Tapered => {
            // 锥形单路径闭合多边形（支持直线与二次贝塞尔弯曲），一次 FillGeometry 彻底零接缝零锯齿。
            let t1 = (1.0 - (head * 0.78) / approx_len.max(1.0)).clamp(0.1, 1.0);
            let c_eff = ctrl_f.unwrap_or(D2D_POINT_2F {
                x: (s.x + e.x) * 0.5,
                y: (s.y + e.y) * 0.5,
            });
            let (q0, qc, q1) = sub_quad_bezier((s.x, s.y), (c_eff.x, c_eff.y), (e.x, e.y), 0.0, t1);
            let steps = if ctrl_f.is_some() { 24usize } else { 2usize };
            let r_start = (thickness * 0.14).max(0.7);
            let r_end = thickness * 0.58;
            let mut left_pts = Vec::with_capacity(steps + 1);
            let mut right_pts = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                let t = i as f32 / steps as f32;
                let inv = 1.0 - t;
                let px = inv * inv * q0.0 + 2.0 * inv * t * qc.0 + t * t * q1.0;
                let py = inv * inv * q0.1 + 2.0 * inv * t * qc.1 + t * t * q1.1;
                let tx = 2.0 * inv * (qc.0 - q0.0) + 2.0 * t * (q1.0 - qc.0);
                let ty = 2.0 * inv * (qc.1 - q0.1) + 2.0 * t * (q1.1 - qc.1);
                let tl = tx.hypot(ty).max(1e-4);
                let nx = -ty / tl;
                let ny = tx / tl;
                let r = r_start + (r_end - r_start) * t;
                left_pts.push(D2D_POINT_2F {
                    x: px + nx * r,
                    y: py + ny * r,
                });
                right_pts.push(D2D_POINT_2F {
                    x: px - nx * r,
                    y: py - ny * r,
                });
            }
            if let Ok(path) = d2d.CreatePathGeometry() {
                if let Ok(sink) = path.Open() {
                    sink.BeginFigure(left_pts[0], D2D1_FIGURE_BEGIN_FILLED);
                    for &p in &left_pts[1..] {
                        sink.AddLine(p);
                    }
                    // 顺滑衔接箭头实心三角翼与尖端，整支锥形箭头单次填充完成！
                    let bx = e.x - ux1 * head;
                    let by = e.y - uy1 * head;
                    let head_left = D2D_POINT_2F {
                        x: bx - uy1 * wing,
                        y: by + ux1 * wing,
                    };
                    let head_right = D2D_POINT_2F {
                        x: bx + uy1 * wing,
                        y: by - ux1 * wing,
                    };
                    sink.AddLine(head_left);
                    sink.AddLine(e);
                    sink.AddLine(head_right);
                    for &p in right_pts.iter().rev() {
                        sink.AddLine(p);
                    }
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    let _ = sink.Close();
                    dc_rt.FillGeometry(&path, brush, None);
                }
            }
        }
        ArrowStyle::OpenSingle => {
            draw_shaft_trimmed(0.0, 0.0);
            draw_open_head(e, ux1, uy1, head, wing);
        }
        ArrowStyle::OpenDouble => {
            draw_shaft_trimmed(0.0, 0.0);
            draw_open_head(e, ux1, uy1, head, wing);
            draw_open_head(s, -ux0, -uy0, head, wing);
        }
        ArrowStyle::FilledSingle => {
            draw_shaft_trimmed(0.0, head * 0.72);
            draw_filled_head(e, ux1, uy1, head, wing);
        }
        ArrowStyle::FilledDouble => {
            draw_shaft_trimmed(head * 0.72, head * 0.72);
            draw_filled_head(e, ux1, uy1, head, wing);
            draw_filled_head(s, -ux0, -uy0, head, wing);
        }
        ArrowStyle::Dimension => {
            draw_shaft_trimmed(0.0, 0.0);
            draw_end_bar(s, ux0, uy0, wing);
            draw_end_bar(e, ux1, uy1, wing);
        }
        ArrowStyle::DimensionArrow => {
            draw_shaft_trimmed(0.0, 0.0);
            draw_open_head(e, ux1, uy1, head * 0.85, wing * 0.85);
            draw_open_head(s, -ux0, -uy0, head * 0.85, wing * 0.85);
            draw_end_bar(s, ux0, uy0, wing);
            draw_end_bar(e, ux1, uy1, wing);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_polyline_d2d(
    d2d: &ID2D1Factory,
    dc_rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    points: &[PhysicalPoint],
    controls: &[Option<PhysicalPoint>],
    color: Rgba,
    thickness: f32,
    line_style: LineStyle,
    origin: PhysicalPoint,
) {
    if points.len() < 2 {
        return;
    }
    let Ok(path) = d2d.CreatePathGeometry() else {
        return;
    };
    let Ok(sink) = path.Open() else {
        return;
    };
    sink.BeginFigure(pt_f(points[0], origin), D2D1_FIGURE_BEGIN_HOLLOW);
    for (idx, w) in points.windows(2).enumerate() {
        let end = pt_f(w[1], origin);
        if let Some(ctrl) = controls.get(idx).copied().flatten() {
            sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                point1: pt_f(ctrl, origin),
                point2: end,
            });
        } else {
            sink.AddLine(end);
        }
    }
    sink.EndFigure(D2D1_FIGURE_END_OPEN);
    let _ = sink.Close();
    let stroke = make_stroke_style(d2d, line_style, false);
    brush.SetColor(&rgba_to_d2d(color));
    dc_rt.DrawGeometry(&path, brush, thickness, stroke.as_ref());
}

/// 自由画笔采用二次贝塞尔中点平滑单路径渲染，高速鼠标书写丝滑顺畅且无透明度叠加斑点。
#[allow(clippy::too_many_arguments)]
unsafe fn draw_pen_smooth_d2d(
    d2d: &ID2D1Factory,
    dc_rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    points: &[PhysicalPoint],
    color: Rgba,
    thickness: f32,
    line_style: LineStyle,
    origin: PhysicalPoint,
) {
    if points.len() < 2 {
        return;
    }
    let Ok(path) = d2d.CreatePathGeometry() else {
        return;
    };
    let Ok(sink) = path.Open() else {
        return;
    };
    let p0 = pt_f(points[0], origin);
    sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_HOLLOW);
    if points.len() == 2 {
        sink.AddLine(pt_f(points[1], origin));
    } else {
        for i in 1..(points.len() - 1) {
            let cur = pt_f(points[i], origin);
            let next = pt_f(points[i + 1], origin);
            let mid = D2D_POINT_2F {
                x: (cur.x + next.x) * 0.5,
                y: (cur.y + next.y) * 0.5,
            };
            sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                point1: cur,
                point2: mid,
            });
        }
        sink.AddLine(pt_f(*points.last().unwrap(), origin));
    }
    sink.EndFigure(D2D1_FIGURE_END_OPEN);
    let _ = sink.Close();
    let stroke = make_stroke_style(d2d, line_style, false);
    brush.SetColor(&rgba_to_d2d(color));
    dc_rt.DrawGeometry(&path, brush, thickness, stroke.as_ref());
}

/// Direct2D 直接渲染画布标注文字：
/// - 无描边：直接合成到底图，利用 DirectWrite 原生伽马抗锯齿，零发糊灰边；
/// - 带描边：通过 `PushLayer` 统一透明度层 + 16 向亚像素圆周偏置绘制丝滑圆润外描边，再叠加锐利正文。
#[allow(clippy::too_many_arguments)]
unsafe fn draw_text_d2d(
    dwrite: &IDWriteFactory,
    dc_rt: &ID2D1DCRenderTarget,
    brush: &ID2D1SolidColorBrush,
    set_text_mode: &dyn Fn(f32),
    pos: PhysicalPoint,
    text: &str,
    color: Rgba,
    font_size: u32,
    bold: bool,
    italic: bool,
    outline: bool,
    origin: PhysicalPoint,
) {
    if text.is_empty() {
        return;
    }
    let font_px = font_size.max(10) as f32;
    let Some((layout, left, top, _, _)) =
        create_canvas_text_layout(dwrite, text, font_px, bold, italic)
    else {
        return;
    };
    let overhang = layout.GetOverhangMetrics().unwrap_or_default();
    let pad_left = overhang.left.max(0.0).ceil() + 2.0;
    let pad_top = overhang.top.max(0.0).ceil() + 2.0;
    let draw_x = ((pos.x - origin.x) as f32 + pad_left - left).round();
    let draw_y = ((pos.y - origin.y) as f32 + pad_top - top).round();

    set_text_mode(font_px);

    if outline {
        let halo_rgb = if color == WHITE {
            Rgba::new(0x18, 0x1A, 0x20, 0xFF)
        } else {
            Rgba::new(0xFF, 0xFF, 0xFF, 0xFF)
        };
        let r = (font_px * 0.055).clamp(1.2, 3.0);
        let layer_params = D2D1_LAYER_PARAMETERS {
            contentBounds: D2D_RECT_F {
                left: f32::NEG_INFINITY,
                top: f32::NEG_INFINITY,
                right: f32::INFINITY,
                bottom: f32::INFINITY,
            },
            geometricMask: std::mem::ManuallyDrop::new(None),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: 0.92 * (color.a as f32 / 255.0),
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        };
        dc_rt.PushLayer(&layer_params, None);
        brush.SetColor(&rgba_to_d2d(halo_rgb));
        const SAMPLES: usize = 16;
        for i in 0..SAMPLES {
            let ang = TAU * (i as f32 / SAMPLES as f32);
            dc_rt.DrawTextLayout(
                D2D_POINT_2F {
                    x: draw_x + ang.cos() * r,
                    y: draw_y + ang.sin() * r,
                },
                &layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
        dc_rt.PopLayer();
    }

    brush.SetColor(&rgba_to_d2d(color));
    dc_rt.DrawTextLayout(
        D2D_POINT_2F {
            x: draw_x,
            y: draw_y,
        },
        &layout,
        brush,
        D2D1_DRAW_TEXT_OPTIONS_NONE,
    );
}
