//! 矢量标注光栅化引擎。
//!
//! 负责将 [Annotation] 渲染到 32 位 BGRA 像素缓冲中：
//! - 几何图形（抗锯齿圆角矩形、椭圆、虚线相位连续折线、7 种箭头）；
//! - 区域马赛克与可调半径高斯模糊；
//! - 基于 DirectWrite 灰度遮罩的标注文字与圆形平滑描边；
//! - 基于线程级双线性旋转缓存的斜铺防截屏水印。

use std::cell::RefCell;

use rustpin_core::{PhysicalPoint, PhysicalRect, Rgba};

use crate::text::rasterize_text_mask;

use super::{Annotation, ArrowStyle, LineStyle, MosaicEffect, ShapeKind, StrokeMode, WHITE};
pub(super) fn draw_annotation(
    item: &Annotation,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
    watermark_origin: Option<PhysicalPoint>,
) {
    match item {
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
                bgra,
                width,
                height,
                origin,
                clip,
            );
        }
        Annotation::Shape {
            kind,
            rect,
            color,
            thickness,
            line_style,
            filled,
            corner_radius,
        } => match kind {
            ShapeKind::Rect => draw_shape_rect(
                *rect,
                *color,
                *thickness,
                *line_style,
                *filled,
                *corner_radius,
                bgra,
                width,
                height,
                origin,
                clip,
            ),
            ShapeKind::Ellipse => draw_ellipse(
                *rect,
                *color,
                *thickness,
                *line_style,
                *filled,
                bgra,
                width,
                height,
                origin,
                clip,
            ),
        },
        Annotation::Arrow {
            start,
            end,
            control,
            color,
            thickness,
            style,
        } => {
            draw_arrow(
                *start, *end, *control, *color, *thickness, *style, bgra, width, height, origin,
                clip,
            );
        }
        Annotation::Polyline {
            points,
            controls,
            color,
            thickness,
            line_style,
        } => {
            draw_polyline_with_curves(
                points,
                controls,
                *color,
                *thickness,
                *line_style,
                bgra,
                width,
                height,
                origin,
                clip,
            );
        }
        Annotation::Pen {
            points,
            color,
            thickness,
            line_style,
        } => {
            let mut phase = 0.0f32;
            for seg in points.windows(2) {
                phase = draw_styled_segment(
                    seg[0],
                    seg[1],
                    *color,
                    *thickness,
                    *line_style,
                    phase,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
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
            draw_text_label(
                *pos, text, *color, *font_size, *bold, *italic, *outline, bgra, width, height,
                origin, clip,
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
            let cx = (center.x - origin.x) as f32;
            let cy = (center.y - origin.y) as f32;
            let border = (radius * 0.12).clamp(2.0, 4.0);
            fill_circle_clipped(
                bgra,
                width,
                height,
                cx,
                cy,
                radius + border,
                WHITE,
                clip,
                origin,
            );
            fill_circle_clipped(bgra, width, height, cx, cy, radius, *color, clip, origin);
            let label = format.format_value(*number);
            let text_color = if *color == WHITE {
                Rgba::new(0x1F, 0x23, 0x29, 0xFF)
            } else {
                WHITE
            };
            draw_centered_gdi_text(
                *center, &label, *size, text_color, bgra, width, height, origin, clip,
            );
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
                bgra,
                width,
                height,
                origin,
                clip,
                watermark_origin,
            );
        }
    }
}

struct CachedWatermarkTile {
    text: String,
    font_size: u32,
    angle_deg: i32,
    mask: Vec<u8>,
    width: usize,
    height: usize,
}

thread_local! {
    static WATERMARK_TILE_CACHE: RefCell<Option<CachedWatermarkTile>> = const { RefCell::new(None) };
}

fn rotate_mask_bilinear(
    mask: &[u8],
    mw: usize,
    mh: usize,
    angle_deg: i32,
) -> (Vec<u8>, usize, usize) {
    if angle_deg == 0 || mw == 0 || mh == 0 {
        return (mask.to_vec(), mw, mh);
    }
    let rad = (angle_deg as f32).to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let w_f = mw as f32;
    let h_f = mh as f32;
    let out_w = ((w_f * cos_a.abs() + h_f * sin_a.abs()).ceil() as usize + 2).max(1);
    let out_h = ((w_f * sin_a.abs() + h_f * cos_a.abs()).ceil() as usize + 2).max(1);
    let src_cx = w_f * 0.5;
    let src_cy = h_f * 0.5;
    let dst_cx = out_w as f32 * 0.5;
    let dst_cy = out_h as f32 * 0.5;

    let mut out = vec![0u8; out_w * out_h];
    for dy in 0..out_h {
        let ry = dy as f32 + 0.5 - dst_cy;
        for dx in 0..out_w {
            let rx = dx as f32 + 0.5 - dst_cx;
            // 反向映射到源遮罩坐标并做双线性插值，保证倾斜中文/英文边缘无锯齿。
            let sx = rx * cos_a + ry * sin_a + src_cx - 0.5;
            let sy = -rx * sin_a + ry * cos_a + src_cy - 0.5;
            if sx < -1.0 || sy < -1.0 || sx >= w_f || sy >= h_f {
                continue;
            }
            let x0 = sx.floor() as i32;
            let y0 = sy.floor() as i32;
            let fx = sx - x0 as f32;
            let fy = sy - y0 as f32;
            let sample = |ix: i32, iy: i32| -> f32 {
                if ix >= 0 && iy >= 0 && (ix as usize) < mw && (iy as usize) < mh {
                    mask[iy as usize * mw + ix as usize] as f32
                } else {
                    0.0
                }
            };
            let v00 = sample(x0, y0);
            let v10 = sample(x0 + 1, y0);
            let v01 = sample(x0, y0 + 1);
            let v11 = sample(x0 + 1, y0 + 1);
            let top = v00 + (v10 - v00) * fx;
            let bot = v01 + (v11 - v01) * fx;
            let val = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
            out[dy * out_w + dx] = val;
        }
    }
    (out, out_w, out_h)
}

/// 在目标选区（或导出全图）内按交错砖墙网格高效绘制倾斜平铺水印。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_watermark_tile(
    text: &str,
    color: Rgba,
    font_size: u32,
    opacity: u8,
    angle_deg: i32,
    spacing: u32,
    offset_x: i32,
    offset_y: i32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
    watermark_origin: Option<PhysicalPoint>,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() || opacity == 0 || width == 0 || height == 0 {
        return;
    }

    let area = clip.unwrap_or(PhysicalRect::new(
        origin.x,
        origin.y,
        width as u32,
        height as u32,
    ));
    let local_area = PhysicalRect::new(
        (area.x - origin.x).max(0),
        (area.y - origin.y).max(0),
        area.width,
        area.height,
    );
    let clip_x0 = local_area.x.clamp(0, width as i32);
    let clip_y0 = local_area.y.clamp(0, height as i32);
    let clip_x1 = (area.right() - origin.x).clamp(clip_x0, width as i32);
    let clip_y1 = (area.bottom() - origin.y).clamp(clip_y0, height as i32);
    if clip_x1 <= clip_x0 || clip_y1 <= clip_y0 {
        return;
    }

    WATERMARK_TILE_CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let need_rebuild = match slot.as_ref() {
            Some(c) => c.text != trimmed || c.font_size != font_size || c.angle_deg != angle_deg,
            None => true,
        };
        if need_rebuild {
            let Some((raw_mask, mw, mh)) =
                rasterize_text_mask(trimmed, font_size as i32, true, false, false)
            else {
                return;
            };
            let (mask, tw, th) = rotate_mask_bilinear(&raw_mask, mw, mh, angle_deg);
            *slot = Some(CachedWatermarkTile {
                text: trimmed.to_string(),
                font_size,
                angle_deg,
                mask,
                width: tw,
                height: th,
            });
        }
        let Some(tile) = slot.as_ref() else {
            return;
        };

        let tw = tile.width as i32;
        let th = tile.height as i32;
        if tw <= 0 || th <= 0 {
            return;
        }
        let step_x = (tw + spacing as i32).max(tw + 24);
        let step_y = (th + ((spacing as f32 * 0.72).round() as i32)).max(th + 20);
        let alpha_scale = (opacity.clamp(1, 100) as u32 * color.a as u32) / 100;

        let anchor = watermark_origin.unwrap_or(PhysicalPoint::new(area.x, area.y));
        let base_x = anchor.x - origin.x + offset_x.rem_euclid(step_x) - step_x;
        let base_y = anchor.y - origin.y + offset_y.rem_euclid(step_y) - step_y;

        let mut row_idx = ((clip_y0 - base_y - th).div_euclid(step_y) + 1).max(0);
        let mut ty = base_y + row_idx * step_y;
        while ty < clip_y1 {
            let stagger = if row_idx % 2 != 0 { step_x / 2 } else { 0 };
            let row_x = base_x - stagger;
            let first_col = ((clip_x0 - row_x - tw).div_euclid(step_x) + 1).max(0);
            let mut tx = row_x + first_col * step_x;
            while tx < clip_x1 {
                let y_start = (clip_y0 - ty).max(0);
                let y_end = (clip_y1 - ty).min(th);
                let x_start = (clip_x0 - tx).max(0);
                let x_end = (clip_x1 - tx).min(tw);
                if x_end > x_start && y_end > y_start {
                    for my in y_start..y_end {
                        let dst_y = (ty + my) as usize;
                        let m_row = my as usize * tile.width;
                        let d_row = dst_y * width;
                        for mx in x_start..x_end {
                            let cov = tile.mask[m_row + mx as usize] as u32;
                            if cov == 0 {
                                continue;
                            }
                            let a = (cov * alpha_scale) / 255;
                            if a == 0 {
                                continue;
                            }
                            let inv = 255 - a;
                            let off = (d_row + (tx + mx) as usize) * 4;
                            bgra[off] = ((color.b as u32 * a + bgra[off] as u32 * inv) / 255) as u8;
                            bgra[off + 1] =
                                ((color.g as u32 * a + bgra[off + 1] as u32 * inv) / 255) as u8;
                            bgra[off + 2] =
                                ((color.r as u32 * a + bgra[off + 2] as u32 * inv) / 255) as u8;
                            bgra[off + 3] = 255;
                        }
                    }
                }
                tx += step_x;
            }
            ty += step_y;
            row_idx += 1;
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_shape_rect(
    rect: PhysicalRect,
    color: Rgba,
    thickness: f32,
    style: LineStyle,
    filled: bool,
    corner_radius: f32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let r = corner_radius.min(rect.width.min(rect.height) as f32 * 0.5);
    if filled || (r > 0.5 && style == LineStyle::Solid) {
        let half_w = rect.width as f32 * 0.5;
        let half_h = rect.height as f32 * 0.5;
        let cx = (rect.x - origin.x) as f32 + half_w;
        let cy = (rect.y - origin.y) as f32 + half_h;
        let half_t = thickness * 0.5;
        let pad = if filled { 2.0 } else { half_t + 2.0 };
        let x0 = (cx - half_w - pad).floor() as i32;
        let y0 = (cy - half_h - pad).floor() as i32;
        let x1 = (cx + half_w + pad).ceil() as i32;
        let y1 = (cy + half_h + pad).ceil() as i32;
        for py in y0..=y1 {
            for px in x0..=x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - (half_w - r);
                let dy = (py as f32 + 0.5 - cy).abs() - (half_h - r);
                let d = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r;
                let cov = if filled {
                    (0.5 - d).clamp(0.0, 1.0)
                } else {
                    (half_t + 0.5 - d.abs()).clamp(0.0, 1.0)
                };
                if cov > 0.0 {
                    put_pixel(bgra, width, height, px, py, color, cov, clip, origin);
                }
            }
        }
        return;
    }

    if r > 0.5 {
        // 虚线/点线圆角矩形：按圆角周界折线连续传递虚线相位，保证拐角过渡平滑。
        let pts = rounded_rect_outline_points(rect, r);
        let mut phase = 0.0;
        for pair in pts.windows(2) {
            phase = draw_styled_segment(
                pair[0], pair[1], color, thickness, style, phase, bgra, width, height, origin, clip,
            );
        }
        return;
    }

    let tl = PhysicalPoint::new(rect.x, rect.y);
    let tr = PhysicalPoint::new(rect.right(), rect.y);
    let br = PhysicalPoint::new(rect.right(), rect.bottom());
    let bl = PhysicalPoint::new(rect.x, rect.bottom());
    let p = draw_styled_segment(
        tl, tr, color, thickness, style, 0.0, bgra, width, height, origin, clip,
    );
    let p = draw_styled_segment(
        tr, br, color, thickness, style, p, bgra, width, height, origin, clip,
    );
    let p = draw_styled_segment(
        br, bl, color, thickness, style, p, bgra, width, height, origin, clip,
    );
    let _ = draw_styled_segment(
        bl, tl, color, thickness, style, p, bgra, width, height, origin, clip,
    );
}

fn rounded_rect_outline_points(rect: PhysicalRect, r: f32) -> Vec<PhysicalPoint> {
    let x0 = rect.x as f32;
    let y0 = rect.y as f32;
    let x1 = rect.right() as f32;
    let y1 = rect.bottom() as f32;
    let steps = ((r * 0.5).ceil() as usize).clamp(6, 24);
    let corners = [
        (x1 - r, y0 + r, -std::f32::consts::FRAC_PI_2, 0.0),
        (x1 - r, y1 - r, 0.0, std::f32::consts::FRAC_PI_2),
        (
            x0 + r,
            y1 - r,
            std::f32::consts::FRAC_PI_2,
            std::f32::consts::PI,
        ),
        (
            x0 + r,
            y0 + r,
            std::f32::consts::PI,
            std::f32::consts::PI * 1.5,
        ),
    ];

    let mut pts = Vec::with_capacity(steps * 4 + 5);
    for (cx, cy, a0, a1) in corners {
        for i in 0..=steps {
            let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
            pts.push(PhysicalPoint::new(
                (cx + r * a.cos()).round() as i32,
                (cy + r * a.sin()).round() as i32,
            ));
        }
    }
    if let Some(&first) = pts.first() {
        pts.push(first);
    }
    pts
}

/// 计算二次贝塞尔曲线在 t=0.5 处的曲线中点（控制点为 None 时即直线中点）。
pub fn quad_bezier_midpoint(
    a: PhysicalPoint,
    control: Option<PhysicalPoint>,
    b: PhysicalPoint,
) -> PhysicalPoint {
    match control {
        Some(c) => PhysicalPoint::new(
            (0.25 * a.x as f32 + 0.5 * c.x as f32 + 0.25 * b.x as f32).round() as i32,
            (0.25 * a.y as f32 + 0.5 * c.y as f32 + 0.25 * b.y as f32).round() as i32,
        ),
        None => PhysicalPoint::new((a.x + b.x) / 2, (a.y + b.y) / 2),
    }
}

/// 根据用户拖拽后的曲线中点反推二次贝塞尔控制点，使曲线精确穿过拖拽点；
/// 若拖拽点贴近弦中点（6px 内）则自动吸附恢复为笔直直线（返回 None）。
pub fn quad_control_from_midpoint(
    a: PhysicalPoint,
    mid: PhysicalPoint,
    b: PhysicalPoint,
) -> Option<PhysicalPoint> {
    let chord_mx = (a.x + b.x) as f32 * 0.5;
    let chord_my = (a.y + b.y) as f32 * 0.5;
    if (mid.x as f32 - chord_mx).hypot(mid.y as f32 - chord_my) <= 6.0 {
        return None;
    }
    Some(PhysicalPoint::new(
        (2.0 * mid.x as f32 - chord_mx).round() as i32,
        (2.0 * mid.y as f32 - chord_my).round() as i32,
    ))
}

fn sample_quad_bezier(
    p0: PhysicalPoint,
    c: PhysicalPoint,
    p1: PhysicalPoint,
) -> Vec<PhysicalPoint> {
    let l1 = ((c.x - p0.x) as f32).hypot((c.y - p0.y) as f32);
    let l2 = ((p1.x - c.x) as f32).hypot((p1.y - c.y) as f32);
    let steps = ((l1 + l2) / 6.0).ceil().clamp(16.0, 96.0) as usize;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let inv = 1.0 - t;
        let x = inv * inv * p0.x as f32 + 2.0 * inv * t * c.x as f32 + t * t * p1.x as f32;
        let y = inv * inv * p0.y as f32 + 2.0 * inv * t * c.y as f32 + t * t * p1.y as f32;
        pts.push(PhysicalPoint::new(x.round() as i32, y.round() as i32));
    }
    pts
}

pub fn dist_to_quad_bezier(
    pt: PhysicalPoint,
    a: PhysicalPoint,
    control: Option<PhysicalPoint>,
    b: PhysicalPoint,
) -> f32 {
    let Some(c) = control else {
        return dist_to_segment(pt, a, b);
    };
    let pts = sample_quad_bezier(a, c, b);
    pts.windows(2)
        .map(|w| dist_to_segment(pt, w[0], w[1]))
        .fold(f32::INFINITY, f32::min)
}

pub(super) fn quad_bezier_bounds(
    a: PhysicalPoint,
    control: Option<PhysicalPoint>,
    b: PhysicalPoint,
) -> PhysicalRect {
    let Some(c) = control else {
        return PhysicalRect::from_points(a, b);
    };
    let min_x = a.x.min(b.x).min(c.x);
    let min_y = a.y.min(b.y).min(c.y);
    let max_x = a.x.max(b.x).max(c.x);
    let max_y = a.y.max(b.y).max(c.y);
    PhysicalRect::from_points(
        PhysicalPoint::new(min_x, min_y),
        PhysicalPoint::new(max_x, max_y),
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_polyline_with_curves(
    points: &[PhysicalPoint],
    controls: &[Option<PhysicalPoint>],
    color: Rgba,
    thickness: f32,
    line_style: LineStyle,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let mut phase = 0.0f32;
    for (idx, seg) in points.windows(2).enumerate() {
        if let Some(ctrl) = controls.get(idx).copied().flatten() {
            let sampled = sample_quad_bezier(seg[0], ctrl, seg[1]);
            for w in sampled.windows(2) {
                phase = draw_styled_segment(
                    w[0], w[1], color, thickness, line_style, phase, bgra, width, height, origin,
                    clip,
                );
            }
        } else {
            phase = draw_styled_segment(
                seg[0], seg[1], color, thickness, line_style, phase, bgra, width, height, origin,
                clip,
            );
        }
    }
}

fn trim_polyline_end(pts: &[PhysicalPoint], trim: f32) -> Vec<PhysicalPoint> {
    if pts.len() < 2 || trim <= 0.5 {
        return pts.to_vec();
    }
    let mut out = pts.to_vec();
    let mut rem = trim;
    while out.len() >= 2 && rem > 0.0 {
        let last = *out.last().unwrap();
        let prev = out[out.len() - 2];
        let seg = ((last.x - prev.x) as f32).hypot((last.y - prev.y) as f32);
        if seg <= rem && out.len() > 2 {
            out.pop();
            rem -= seg;
        } else if seg > 0.5 {
            let keep = ((seg - rem) / seg).clamp(0.0, 1.0);
            let nx = (prev.x as f32 + (last.x - prev.x) as f32 * keep).round() as i32;
            let ny = (prev.y as f32 + (last.y - prev.y) as f32 * keep).round() as i32;
            *out.last_mut().unwrap() = PhysicalPoint::new(nx, ny);
            break;
        } else {
            break;
        }
    }
    out
}

fn trim_polyline_start(pts: &[PhysicalPoint], trim: f32) -> Vec<PhysicalPoint> {
    let mut rev: Vec<PhysicalPoint> = pts.iter().copied().rev().collect();
    rev = trim_polyline_end(&rev, trim);
    rev.reverse();
    rev
}

#[allow(clippy::too_many_arguments)]
fn draw_arrow(
    start: PhysicalPoint,
    end: PhysicalPoint,
    control: Option<PhysicalPoint>,
    color: Rgba,
    thickness: f32,
    style: ArrowStyle,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let dx = (end.x - start.x) as f32;
    let dy = (end.y - start.y) as f32;
    let len = dx.hypot(dy);
    if len < 4.0 && control.is_none() {
        return;
    }
    let base_ux = if len > 0.5 { dx / len } else { 1.0 };
    let base_uy = if len > 0.5 { dy / len } else { 0.0 };

    // 起点与终点的切向单位向量（直线时与弦方向一致，曲线时沿二次贝塞尔端点切线方向）。
    let (ux0, uy0, ux1, uy1) = if let Some(c) = control {
        let sdx = (c.x - start.x) as f32;
        let sdy = (c.y - start.y) as f32;
        let slen = sdx.hypot(sdy);
        let (u0x, u0y) = if slen > 1.0 {
            (sdx / slen, sdy / slen)
        } else {
            (base_ux, base_uy)
        };
        let edx = (end.x - c.x) as f32;
        let edy = (end.y - c.y) as f32;
        let elen = edx.hypot(edy);
        let (u1x, u1y) = if elen > 1.0 {
            (edx / elen, edy / elen)
        } else {
            (base_ux, base_uy)
        };
        (u0x, u0y, u1x, u1y)
    } else {
        (base_ux, base_uy, base_ux, base_uy)
    };

    let head = (thickness * 3.6).clamp(14.0, 56.0);
    let wing = head * 0.56;

    if let Some(c) = control {
        let curve_pts = sample_quad_bezier(start, c, end);
        match style {
            ArrowStyle::Tapered => {
                let shaft = trim_polyline_end(&curve_pts, head * 0.72);
                let w0 = (thickness * 0.25).max(1.2);
                let w1 = thickness * 1.15;
                let total_segs = shaft.len().saturating_sub(1).max(1) as f32;
                for (i, w) in shaft.windows(2).enumerate() {
                    let t0 = i as f32 / total_segs;
                    let t1 = (i + 1) as f32 / total_segs;
                    draw_tapered_shaft(
                        w[0],
                        w[1],
                        w0 + (w1 - w0) * t0,
                        w0 + (w1 - w0) * t1,
                        color,
                        bgra,
                        width,
                        height,
                        origin,
                        clip,
                    );
                }
                draw_filled_arrowhead(
                    end, ux1, uy1, head, wing, color, bgra, width, height, origin, clip,
                );
            }
            ArrowStyle::OpenSingle => {
                for w in curve_pts.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_open_arrowhead(
                    end, ux1, uy1, head, wing, color, thickness, bgra, width, height, origin, clip,
                );
            }
            ArrowStyle::OpenDouble => {
                for w in curve_pts.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_open_arrowhead(
                    end, ux1, uy1, head, wing, color, thickness, bgra, width, height, origin, clip,
                );
                draw_open_arrowhead(
                    start, -ux0, -uy0, head, wing, color, thickness, bgra, width, height, origin,
                    clip,
                );
            }
            ArrowStyle::FilledSingle => {
                let shaft = trim_polyline_end(&curve_pts, head * 0.7);
                for w in shaft.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_filled_arrowhead(
                    end, ux1, uy1, head, wing, color, bgra, width, height, origin, clip,
                );
            }
            ArrowStyle::FilledDouble => {
                let shaft =
                    trim_polyline_start(&trim_polyline_end(&curve_pts, head * 0.7), head * 0.7);
                for w in shaft.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_filled_arrowhead(
                    end, ux1, uy1, head, wing, color, bgra, width, height, origin, clip,
                );
                draw_filled_arrowhead(
                    start, -ux0, -uy0, head, wing, color, bgra, width, height, origin, clip,
                );
            }
            ArrowStyle::Dimension => {
                for w in curve_pts.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_end_bar(
                    start, ux0, uy0, wing, color, thickness, bgra, width, height, origin, clip,
                );
                draw_end_bar(
                    end, ux1, uy1, wing, color, thickness, bgra, width, height, origin, clip,
                );
            }
            ArrowStyle::DimensionArrow => {
                for w in curve_pts.windows(2) {
                    draw_segment(
                        w[0], w[1], color, thickness, bgra, width, height, origin, clip,
                    );
                }
                draw_open_arrowhead(
                    end,
                    ux1,
                    uy1,
                    head * 0.85,
                    wing * 0.85,
                    color,
                    thickness,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
                draw_open_arrowhead(
                    start,
                    -ux0,
                    -uy0,
                    head * 0.85,
                    wing * 0.85,
                    color,
                    thickness,
                    bgra,
                    width,
                    height,
                    origin,
                    clip,
                );
                draw_end_bar(
                    start, ux0, uy0, wing, color, thickness, bgra, width, height, origin, clip,
                );
                draw_end_bar(
                    end, ux1, uy1, wing, color, thickness, bgra, width, height, origin, clip,
                );
            }
        }
        return;
    }

    let ux = base_ux;
    let uy = base_uy;

    match style {
        ArrowStyle::Tapered => {
            // 锥形渐变箭头：尾部纤细，向箭头处线性加粗，末端接实心三角箭头。
            let shaft_end = PhysicalPoint::new(
                (end.x as f32 - ux * head * 0.75).round() as i32,
                (end.y as f32 - uy * head * 0.75).round() as i32,
            );
            draw_tapered_shaft(
                start,
                shaft_end,
                (thickness * 0.25).max(1.2),
                thickness * 1.15,
                color,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_filled_arrowhead(
                end, ux, uy, head, wing, color, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::OpenSingle => {
            draw_segment(
                start, end, color, thickness, bgra, width, height, origin, clip,
            );
            draw_open_arrowhead(
                end, ux, uy, head, wing, color, thickness, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::OpenDouble => {
            draw_segment(
                start, end, color, thickness, bgra, width, height, origin, clip,
            );
            draw_open_arrowhead(
                end, ux, uy, head, wing, color, thickness, bgra, width, height, origin, clip,
            );
            draw_open_arrowhead(
                start, -ux, -uy, head, wing, color, thickness, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::FilledSingle => {
            let shaft_end = PhysicalPoint::new(
                (end.x as f32 - ux * head * 0.7).round() as i32,
                (end.y as f32 - uy * head * 0.7).round() as i32,
            );
            draw_segment(
                start, shaft_end, color, thickness, bgra, width, height, origin, clip,
            );
            draw_filled_arrowhead(
                end, ux, uy, head, wing, color, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::FilledDouble => {
            let s0 = PhysicalPoint::new(
                (start.x as f32 + ux * head * 0.7).round() as i32,
                (start.y as f32 + uy * head * 0.7).round() as i32,
            );
            let s1 = PhysicalPoint::new(
                (end.x as f32 - ux * head * 0.7).round() as i32,
                (end.y as f32 - uy * head * 0.7).round() as i32,
            );
            draw_segment(s0, s1, color, thickness, bgra, width, height, origin, clip);
            draw_filled_arrowhead(
                end, ux, uy, head, wing, color, bgra, width, height, origin, clip,
            );
            draw_filled_arrowhead(
                start, -ux, -uy, head, wing, color, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::Dimension => {
            draw_segment(
                start, end, color, thickness, bgra, width, height, origin, clip,
            );
            draw_end_bar(
                start, ux, uy, wing, color, thickness, bgra, width, height, origin, clip,
            );
            draw_end_bar(
                end, ux, uy, wing, color, thickness, bgra, width, height, origin, clip,
            );
        }
        ArrowStyle::DimensionArrow => {
            draw_segment(
                start, end, color, thickness, bgra, width, height, origin, clip,
            );
            draw_open_arrowhead(
                end,
                ux,
                uy,
                head * 0.85,
                wing * 0.85,
                color,
                thickness,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_open_arrowhead(
                start,
                -ux,
                -uy,
                head * 0.85,
                wing * 0.85,
                color,
                thickness,
                bgra,
                width,
                height,
                origin,
                clip,
            );
            draw_end_bar(
                start, ux, uy, wing, color, thickness, bgra, width, height, origin, clip,
            );
            draw_end_bar(
                end, ux, uy, wing, color, thickness, bgra, width, height, origin, clip,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_open_arrowhead(
    tip: PhysicalPoint,
    ux: f32,
    uy: f32,
    head: f32,
    wing: f32,
    color: Rgba,
    thickness: f32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let bx = tip.x as f32 - ux * head;
    let by = tip.y as f32 - uy * head;
    let left = PhysicalPoint::new(
        (bx - uy * wing).round() as i32,
        (by + ux * wing).round() as i32,
    );
    let right = PhysicalPoint::new(
        (bx + uy * wing).round() as i32,
        (by - ux * wing).round() as i32,
    );
    draw_segment(
        tip, left, color, thickness, bgra, width, height, origin, clip,
    );
    draw_segment(
        tip, right, color, thickness, bgra, width, height, origin, clip,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_end_bar(
    pt: PhysicalPoint,
    ux: f32,
    uy: f32,
    half_len: f32,
    color: Rgba,
    thickness: f32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let a = PhysicalPoint::new(
        (pt.x as f32 - uy * half_len).round() as i32,
        (pt.y as f32 + ux * half_len).round() as i32,
    );
    let b = PhysicalPoint::new(
        (pt.x as f32 + uy * half_len).round() as i32,
        (pt.y as f32 - ux * half_len).round() as i32,
    );
    draw_segment(a, b, color, thickness, bgra, width, height, origin, clip);
}

#[allow(clippy::too_many_arguments)]
fn draw_filled_arrowhead(
    tip: PhysicalPoint,
    ux: f32,
    uy: f32,
    head: f32,
    wing: f32,
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let tx = (tip.x - origin.x) as f32;
    let ty = (tip.y - origin.y) as f32;
    let bx = tx - ux * head;
    let by = ty - uy * head;
    let lx = bx - uy * wing;
    let ly = by + ux * wing;
    let rx = bx + uy * wing;
    let ry = by - ux * wing;

    let x0 = tx.min(lx).min(rx).floor() as i32 - 1;
    let y0 = ty.min(ly).min(ry).floor() as i32 - 1;
    let x1 = tx.max(lx).max(rx).ceil() as i32 + 1;
    let y1 = ty.max(ly).max(ry).ceil() as i32 + 1;

    for py in y0..=y1 {
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let s1 = edge_fn(tx, ty, lx, ly, fx, fy);
            let s2 = edge_fn(lx, ly, rx, ry, fx, fy);
            let s3 = edge_fn(rx, ry, tx, ty, fx, fy);
            let inside =
                (s1 >= 0.0 && s2 >= 0.0 && s3 >= 0.0) || (s1 <= 0.0 && s2 <= 0.0 && s3 <= 0.0);
            if inside {
                put_pixel(bgra, width, height, px, py, color, 1.0, clip, origin);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tapered_shaft(
    a: PhysicalPoint,
    b: PhysicalPoint,
    w_start: f32,
    w_end: f32,
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let ax = (a.x - origin.x) as f32;
    let ay = (a.y - origin.y) as f32;
    let bx = (b.x - origin.x) as f32;
    let by = (b.y - origin.y) as f32;
    let max_r = w_start.max(w_end) * 0.5 + 2.0;
    let x0 = (ax.min(bx) - max_r).floor() as i32;
    let y0 = (ay.min(by) - max_r).floor() as i32;
    let x1 = (ax.max(bx) + max_r).ceil() as i32;
    let y1 = (ay.max(by) + max_r).ceil() as i32;
    let vx = bx - ax;
    let vy = by - ay;
    let len_sq = vx * vx + vy * vy;

    for py in y0..=y1 {
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let t = if len_sq > 0.0001 {
                (((fx - ax) * vx + (fy - ay) * vy) / len_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let half = (w_start + (w_end - w_start) * t) * 0.5;
            let dist = (fx - (ax + vx * t)).hypot(fy - (ay + vy * t)) - half;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                put_pixel(bgra, width, height, px, py, color, cov, clip, origin);
            }
        }
    }
}

#[inline]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_mosaic_annotation(
    mode: StrokeMode,
    rect: PhysicalRect,
    points: &[PhysicalPoint],
    brush_radius: f32,
    effect: MosaicEffect,
    strength: u32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    match mode {
        StrokeMode::Rect => match effect {
            MosaicEffect::Pixelate => {
                draw_mosaic_rect(rect, strength, bgra, width, height, origin, clip)
            }
            MosaicEffect::Blur => draw_blur_rect(rect, strength, bgra, width, height, origin, clip),
        },
        StrokeMode::Brush => {
            let r = brush_radius.round().max(4.0) as i32;
            for &pt in points {
                let area = PhysicalRect::new(pt.x - r, pt.y - r, (r * 2) as u32, (r * 2) as u32);
                match effect {
                    MosaicEffect::Pixelate => {
                        draw_mosaic_rect(area, strength, bgra, width, height, origin, clip)
                    }
                    MosaicEffect::Blur => draw_blur_rect(
                        area,
                        (strength / 2).max(4),
                        bgra,
                        width,
                        height,
                        origin,
                        clip,
                    ),
                }
            }
        }
    }
}

fn draw_mosaic_rect(
    rect: PhysicalRect,
    block_size: u32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let bs = block_size.max(4) as i32;
    let mut r = rect;
    if let Some(cl) = clip {
        let Some(inter) = r.intersect(&cl) else {
            return;
        };
        r = inter;
    }
    let lx0 = (r.x - origin.x).max(0);
    let ly0 = (r.y - origin.y).max(0);
    let lx1 = (r.right() - origin.x).min(width as i32);
    let ly1 = (r.bottom() - origin.y).min(height as i32);
    if lx1 <= lx0 || ly1 <= ly0 {
        return;
    }

    let mut by = ly0;
    while by < ly1 {
        let ey = (by + bs).min(ly1);
        let mut bx = lx0;
        while bx < lx1 {
            let ex = (bx + bs).min(lx1);
            let (mut sb, mut sg, mut sr) = (0u32, 0u32, 0u32);
            for py in by..ey {
                for px in bx..ex {
                    let idx = (py as usize * width + px as usize) * 4;
                    sb += bgra[idx] as u32;
                    sg += bgra[idx + 1] as u32;
                    sr += bgra[idx + 2] as u32;
                }
            }
            let cnt = ((ey - by) * (ex - bx)) as u32;
            let c = [(sb / cnt) as u8, (sg / cnt) as u8, (sr / cnt) as u8, 255];
            for py in by..ey {
                for px in bx..ex {
                    let idx = (py as usize * width + px as usize) * 4;
                    bgra[idx..idx + 4].copy_from_slice(&c);
                }
            }
            bx = ex;
        }
        by = ey;
    }
}

/// 快速可分离二维盒式滤波（近似高斯模糊），用于打码保护敏感内容。
fn draw_blur_rect(
    rect: PhysicalRect,
    strength: u32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let mut r = rect;
    if let Some(cl) = clip {
        let Some(inter) = r.intersect(&cl) else {
            return;
        };
        r = inter;
    }
    let lx0 = (r.x - origin.x).max(0) as usize;
    let ly0 = (r.y - origin.y).max(0) as usize;
    let lx1 = (r.right() - origin.x).min(width as i32).max(0) as usize;
    let ly1 = (r.bottom() - origin.y).min(height as i32).max(0) as usize;
    if lx1 <= lx0 + 1 || ly1 <= ly0 + 1 {
        return;
    }

    let rw = lx1 - lx0;
    let rh = ly1 - ly0;
    let rad = (strength / 2).clamp(2, 18) as usize;
    let mut temp = vec![0u8; rw * rh * 4];

    // 水平方向模糊
    for y in 0..rh {
        let row = (ly0 + y) * width;
        for x in 0..rw {
            let x0 = x.saturating_sub(rad);
            let x1 = (x + rad + 1).min(rw);
            let (mut sb, mut sg, mut sr) = (0u32, 0u32, 0u32);
            for sx in x0..x1 {
                let idx = (row + lx0 + sx) * 4;
                sb += bgra[idx] as u32;
                sg += bgra[idx + 1] as u32;
                sr += bgra[idx + 2] as u32;
            }
            let cnt = (x1 - x0) as u32;
            let dst = (y * rw + x) * 4;
            temp[dst] = (sb / cnt) as u8;
            temp[dst + 1] = (sg / cnt) as u8;
            temp[dst + 2] = (sr / cnt) as u8;
            temp[dst + 3] = 255;
        }
    }

    // 垂直方向模糊并回写
    for y in 0..rh {
        let y0 = y.saturating_sub(rad);
        let y1 = (y + rad + 1).min(rh);
        let cnt = (y1 - y0) as u32;
        for x in 0..rw {
            let (mut sb, mut sg, mut sr) = (0u32, 0u32, 0u32);
            for sy in y0..y1 {
                let idx = (sy * rw + x) * 4;
                sb += temp[idx] as u32;
                sg += temp[idx + 1] as u32;
                sr += temp[idx + 2] as u32;
            }
            let dst = ((ly0 + y) * width + lx0 + x) * 4;
            bgra[dst] = (sb / cnt) as u8;
            bgra[dst + 1] = (sg / cnt) as u8;
            bgra[dst + 2] = (sr / cnt) as u8;
            bgra[dst + 3] = 255;
        }
    }
}

/// 借助 DirectWrite 离屏灰度抗锯齿渲染中文/英文/罗马数字文本，并生成平滑自适应圆形描边。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_text_label(
    pos: PhysicalPoint,
    text: &str,
    color: Rgba,
    font_size: u32,
    bold: bool,
    italic: bool,
    outline: bool,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    if text.is_empty() {
        return;
    }
    let Some((mask, mw, mh)) = rasterize_text_mask(text, font_size as i32, bold, italic, false)
    else {
        return;
    };
    let lx = pos.x - origin.x;
    let ly = pos.y - origin.y;

    if outline {
        let halo = if color == WHITE {
            Rgba::new(0x18, 0x1A, 0x20, 0xCC)
        } else {
            Rgba::new(0xFF, 0xFF, 0xFF, 0xDC)
        };
        let radius = ((font_size as f32 * 0.065).round() as i32).clamp(1, 4);
        let (halo_mask, hw, hh) = dilate_circular_mask(&mask, mw, mh, radius);
        blit_mask(
            &halo_mask,
            hw,
            hh,
            lx - radius,
            ly - radius,
            halo,
            bgra,
            width,
            height,
            clip,
            origin,
        );
    }
    blit_mask(
        &mask, mw, mh, lx, ly, color, bgra, width, height, clip, origin,
    );
}

/// 生成单次均匀的圆形膨胀描边遮罩，避免 4 方向叠加导致的重影与大字号断边。
fn dilate_circular_mask(mask: &[u8], mw: usize, mh: usize, radius: i32) -> (Vec<u8>, usize, usize) {
    let r = radius.max(1) as usize;
    let ow = mw + r * 2;
    let oh = mh + r * 2;
    let mut out = vec![0u8; ow * oh];
    let rf = radius as f32;
    let mut kernel: Vec<(i32, i32, f32)> = Vec::new();
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let d = ((dx * dx + dy * dy) as f32).sqrt();
            if d <= rf + 0.35 {
                let w = ((rf + 0.35 - d) / 0.85).clamp(0.0, 1.0);
                kernel.push((dx, dy, w));
            }
        }
    }

    for sy in 0..mh {
        let row = sy * mw;
        for sx in 0..mw {
            let src = mask[row + sx];
            if src == 0 {
                continue;
            }
            let cx = sx as i32 + radius;
            let cy = sy as i32 + radius;
            for &(dx, dy, w) in &kernel {
                let val = ((src as f32 * w).round() as u32).min(255) as u8;
                let idx = (cy + dy) as usize * ow + (cx + dx) as usize;
                if val > out[idx] {
                    out[idx] = val;
                }
            }
        }
    }
    (out, ow, oh)
}

#[allow(clippy::too_many_arguments)]
fn draw_centered_gdi_text(
    center: PhysicalPoint,
    text: &str,
    circle_size: u32,
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let char_count = text.chars().count().max(1) as f32;
    let font_px = ((circle_size as f32 * 0.56) / (1.0 + (char_count - 1.0) * 0.32))
        .round()
        .clamp(11.0, 48.0) as i32;
    let Some((mask, mw, mh)) = rasterize_text_mask(text, font_px, true, false, true) else {
        return;
    };
    let lx = center.x - origin.x - mw as i32 / 2;
    let ly = center.y - origin.y - mh as i32 / 2;
    blit_mask(
        &mask, mw, mh, lx, ly, color, bgra, width, height, clip, origin,
    );
}

#[allow(clippy::too_many_arguments)]
fn blit_mask(
    mask: &[u8],
    mw: usize,
    mh: usize,
    lx: i32,
    ly: i32,
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    clip: Option<PhysicalRect>,
    origin: PhysicalPoint,
) {
    for y in 0..mh {
        for x in 0..mw {
            let alpha = mask[y * mw + x];
            if alpha > 0 {
                put_pixel(
                    bgra,
                    width,
                    height,
                    lx + x as i32,
                    ly + y as i32,
                    color,
                    alpha as f32 / 255.0,
                    clip,
                    origin,
                );
            }
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn put_pixel(
    bgra: &mut [u8],
    width: usize,
    height: usize,
    x: i32,
    y: i32,
    c: Rgba,
    alpha_scale: f32,
    clip: Option<PhysicalRect>,
    origin: PhysicalPoint,
) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    if let Some(cl) = clip {
        if !cl.contains(PhysicalPoint::new(origin.x + x, origin.y + y)) {
            return;
        }
    }
    let a = ((c.a as f32) * alpha_scale).round().clamp(0.0, 255.0) as u32;
    if a == 0 {
        return;
    }
    let idx = (y as usize * width + x as usize) * 4;
    if a == 255 {
        bgra[idx] = c.b;
        bgra[idx + 1] = c.g;
        bgra[idx + 2] = c.r;
        bgra[idx + 3] = 255;
    } else {
        let inv = 255 - a;
        bgra[idx] = ((c.b as u32 * a + bgra[idx] as u32 * inv) / 255) as u8;
        bgra[idx + 1] = ((c.g as u32 * a + bgra[idx + 1] as u32 * inv) / 255) as u8;
        bgra[idx + 2] = ((c.r as u32 * a + bgra[idx + 2] as u32 * inv) / 255) as u8;
        bgra[idx + 3] = 255;
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_circle_clipped(
    bgra: &mut [u8],
    width: usize,
    height: usize,
    cx: f32,
    cy: f32,
    r: f32,
    c: Rgba,
    clip: Option<PhysicalRect>,
    origin: PhysicalPoint,
) {
    let x0 = (cx - r - 1.0).floor() as i32;
    let y0 = (cy - r - 1.0).floor() as i32;
    let x1 = (cx + r + 1.0).ceil() as i32;
    let y1 = (cy + r + 1.0).ceil() as i32;
    for py in y0..=y1 {
        for px in x0..=x1 {
            let d = (px as f32 + 0.5 - cx).hypot(py as f32 + 0.5 - cy) - r;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                put_pixel(bgra, width, height, px, py, c, cov, clip, origin);
            }
        }
    }
}

/// 按给定虚线模式沿线段切分绘制，返回末端累计相位供折线/矩形连续衔接。
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_styled_segment(
    a: PhysicalPoint,
    b: PhysicalPoint,
    color: Rgba,
    thickness: f32,
    style: LineStyle,
    start_phase: f32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) -> f32 {
    let pattern = style.pattern();
    let dx = (b.x - a.x) as f32;
    let dy = (b.y - a.y) as f32;
    let seg_len = dx.hypot(dy);
    if seg_len < 0.5 {
        return start_phase;
    }
    if pattern.is_empty() {
        draw_segment(a, b, color, thickness, bgra, width, height, origin, clip);
        return start_phase + seg_len;
    }

    let unit = thickness.max(2.0);
    let period: f32 = pattern.iter().sum::<f32>() * unit;
    let ux = dx / seg_len;
    let uy = dy / seg_len;

    let mut pos = 0.0f32;
    while pos < seg_len {
        let mut p = (start_phase + pos).rem_euclid(period);
        let mut draw = true;
        let mut rem_in_run = period;
        for &mult in pattern {
            let run_len = mult * unit;
            if p < run_len {
                rem_in_run = run_len - p;
                break;
            }
            p -= run_len;
            draw = !draw;
        }

        let step = rem_in_run.min(seg_len - pos).max(0.5);
        if draw {
            let p0 = PhysicalPoint::new(
                (a.x as f32 + ux * pos).round() as i32,
                (a.y as f32 + uy * pos).round() as i32,
            );
            let p1 = PhysicalPoint::new(
                (a.x as f32 + ux * (pos + step)).round() as i32,
                (a.y as f32 + uy * (pos + step)).round() as i32,
            );
            draw_segment(p0, p1, color, thickness, bgra, width, height, origin, clip);
        }
        pos += step;
    }

    start_phase + seg_len
}

#[allow(clippy::too_many_arguments)]
fn draw_segment(
    a: PhysicalPoint,
    b: PhysicalPoint,
    color: Rgba,
    thickness: f32,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let ax = (a.x - origin.x) as f32;
    let ay = (a.y - origin.y) as f32;
    let bx = (b.x - origin.x) as f32;
    let by = (b.y - origin.y) as f32;
    let half = thickness * 0.5;
    let x0 = (ax.min(bx) - half - 2.0).floor() as i32;
    let y0 = (ay.min(by) - half - 2.0).floor() as i32;
    let x1 = (ax.max(bx) + half + 2.0).ceil() as i32;
    let y1 = (ay.max(by) + half + 2.0).ceil() as i32;
    let vx = bx - ax;
    let vy = by - ay;
    let len_sq = vx * vx + vy * vy;

    for py in y0..=y1 {
        for px in x0..=x1 {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let t = if len_sq > 0.0001 {
                (((fx - ax) * vx + (fy - ay) * vy) / len_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let dist = (fx - (ax + vx * t)).hypot(fy - (ay + vy * t)) - half;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                put_pixel(bgra, width, height, px, py, color, cov, clip, origin);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ellipse(
    rect: PhysicalRect,
    color: Rgba,
    thickness: f32,
    style: LineStyle,
    filled: bool,
    bgra: &mut [u8],
    width: usize,
    height: usize,
    origin: PhysicalPoint,
    clip: Option<PhysicalRect>,
) {
    let rx = (rect.width as f32 * 0.5).max(1.0);
    let ry = (rect.height as f32 * 0.5).max(1.0);
    let cx = rect.x as f32 + rx;
    let cy = rect.y as f32 + ry;

    if filled || style == LineStyle::Solid {
        let lcx = cx - origin.x as f32;
        let lcy = cy - origin.y as f32;
        let half = thickness * 0.5;
        let pad = if filled { 2.0 } else { half + 2.0 };
        let x0 = (lcx - rx - pad).floor() as i32;
        let y0 = (lcy - ry - pad).floor() as i32;
        let x1 = (lcx + rx + pad).ceil() as i32;
        let y1 = (lcy + ry + pad).ceil() as i32;

        for py in y0..=y1 {
            for px in x0..=x1 {
                let nx = (px as f32 + 0.5 - lcx) / rx;
                let ny = (py as f32 + 0.5 - lcy) / ry;
                let norm = nx.hypot(ny);
                if norm < 0.0001 {
                    if filled {
                        put_pixel(bgra, width, height, px, py, color, 1.0, clip, origin);
                    }
                    continue;
                }
                let gx = nx / rx;
                let gy = ny / ry;
                let signed = (norm - 1.0) / gx.hypot(gy);
                let cov = if filled {
                    (0.5 - signed).clamp(0.0, 1.0)
                } else {
                    (half + 0.5 - signed.abs()).clamp(0.0, 1.0)
                };
                if cov > 0.0 {
                    put_pixel(bgra, width, height, px, py, color, cov, clip, origin);
                }
            }
        }
        return;
    }

    let steps = ((rx + ry) * 0.6).clamp(36.0, 180.0) as usize;
    let mut phase = 0.0f32;
    let mut prev = PhysicalPoint::new((cx + rx).round() as i32, cy.round() as i32);
    for i in 1..=steps {
        let theta = std::f32::consts::TAU * (i as f32 / steps as f32);
        let next = PhysicalPoint::new(
            (cx + theta.cos() * rx).round() as i32,
            (cy + theta.sin() * ry).round() as i32,
        );
        phase = draw_styled_segment(
            prev, next, color, thickness, style, phase, bgra, width, height, origin, clip,
        );
        prev = next;
    }
}

/// 按住 Shift 时将当前线段端点吸附至最近 45° 方向（水平/垂直/45° 斜线）。
pub fn snap_45_degrees(anchor: PhysicalPoint, pt: PhysicalPoint) -> PhysicalPoint {
    let dx = (pt.x - anchor.x) as f32;
    let dy = (pt.y - anchor.y) as f32;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < 1.0 {
        return pt;
    }
    let step = std::f32::consts::FRAC_PI_4;
    let angle = (dy.atan2(dx) / step).round() * step;
    PhysicalPoint::new(
        anchor.x + (angle.cos() * dist).round() as i32,
        anchor.y + (angle.sin() * dist).round() as i32,
    )
}

pub(super) fn dist_to_segment(pt: PhysicalPoint, a: PhysicalPoint, b: PhysicalPoint) -> f32 {
    let ax = a.x as f32;
    let ay = a.y as f32;
    let bx = b.x as f32;
    let by = b.y as f32;
    let vx = bx - ax;
    let vy = by - ay;
    let len_sq = vx * vx + vy * vy;
    let t = if len_sq > 0.0001 {
        (((pt.x as f32 - ax) * vx + (pt.y as f32 - ay) * vy) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pt.x as f32 - (ax + vx * t)).hypot(pt.y as f32 - (ay + vy * t))
}

pub(super) fn to_roman(mut n: u32) -> String {
    const TABLE: &[(u32, &str)] = &[
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(v, sym) in TABLE {
        while n >= v {
            out.push_str(sym);
            n -= v;
        }
    }
    out
}

pub(super) fn to_alpha(n: u32, base: u8) -> String {
    let idx = (n - 1) % 26;
    ((base + idx as u8) as char).to_string()
}

pub(super) fn to_chinese(n: u32) -> String {
    const DIGITS: &[&str] = &["", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    if n < 10 {
        return DIGITS[n as usize].into();
    }
    if n < 20 {
        return format!("十{}", DIGITS[(n - 10) as usize]);
    }
    if n < 100 {
        return format!(
            "{}十{}",
            DIGITS[(n / 10) as usize],
            DIGITS[(n % 10) as usize]
        );
    }
    n.to_string()
}
