mod svg;

use std::cell::RefCell;
use std::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_2, PI};
use std::io::Cursor;

use rustpin_core::{PhysicalRect, Rgba};

use crate::canvas::ToolKind;
use crate::render::Surface;
use crate::session::ToolbarAction;

/// 所有工具栏图标共享的标准 24×24 坐标系下的主描边宽度。
const SW: f32 = 1.80;
/// 内部细节较密集图标（如「文/A」、圆圈序号内数字）的轻量化描边宽度，保证视觉灰度一致。
const SW_DETAIL: f32 = 1.62;

/// 工具栏图标尺寸换算：将 `ToolbarTheme::icon_scale` 映射到 24×24 图标盒物理像素边长。
#[inline]
pub(crate) fn toolbar_icon_box_px(icon_scale: f32) -> f32 {
    20.0 * icon_scale
}

/// 二级样式条与设置侧边栏图标尺寸换算（基于 `scale` 映射到 24×24 图标盒）。
#[inline]
pub(crate) fn ui_icon_box_px(scale: f32) -> f32 {
    20.5 * scale
}

#[derive(Debug, Clone, Copy)]
struct Vec2 {
    x: f32,
    y: f32,
}

impl Vec2 {
    #[inline]
    const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y)
    }

    #[inline]
    fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y
    }

    #[inline]
    fn len(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }

    /// 变换到 45° 局部坐标系：`+u` 指向右上 `(+1,-1)/√2`，`+v` 指向右下 `(+1,+1)/√2`。
    #[inline]
    fn to_diag45(self, origin: Self) -> Self {
        let dx = self.x - origin.x;
        let dy = self.y - origin.y;
        Self::new((dx - dy) * FRAC_1_SQRT_2, (dx + dy) * FRAC_1_SQRT_2)
    }
}

#[inline]
fn stroke_half(box_px: f32, units: f32) -> f32 {
    let unit = (box_px / 24.0).max(0.25);
    let min_units = 1.55 / unit;
    units.max(min_units) * 0.5
}

#[inline]
fn sd_segment(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let pa = p.sub(a);
    let ba = b.sub(a);
    let denom = ba.dot(ba).max(1e-8);
    let h = (pa.dot(ba) / denom).clamp(0.0, 1.0);
    Vec2::new(pa.x - ba.x * h, pa.y - ba.y * h).len()
}

#[inline]
fn sd_rounded_box(p: Vec2, c: Vec2, hw: f32, hh: f32, r: f32) -> f32 {
    let r = r.min(hw).min(hh).max(0.0);
    let qx = (p.x - c.x).abs() - (hw - r);
    let qy = (p.y - c.y).abs() - (hh - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    let outside = (ox * ox + oy * oy).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

#[inline]
fn sd_circle(p: Vec2, c: Vec2, r: f32) -> f32 {
    p.sub(c).len() - r
}

/// 精确圆弧距离场（屏幕坐标系：`0` 为右侧 3 点钟方向，`+π/2` 为下方 6 点钟方向，正 `sweep` 顺时针）。
#[inline]
fn sd_arc(p: Vec2, c: Vec2, r: f32, start: f32, sweep: f32) -> f32 {
    let (start, sweep) = if sweep >= 0.0 {
        (start, sweep)
    } else {
        (start + sweep, -sweep)
    };
    let half = sweep * 0.5;
    let mid = start + half;
    let (sa, ca) = mid.sin_cos();
    let d = p.sub(c);
    let lx = d.x * ca + d.y * sa;
    let ly = (-d.x * sa + d.y * ca).abs();
    let (sh, ch) = half.sin_cos();
    if ly * ch <= lx * sh {
        ((lx * lx + ly * ly).sqrt() - r).abs()
    } else {
        let ex = lx - r * ch;
        let ey = ly - r * sh;
        (ex * ex + ey * ey).sqrt()
    }
}

/// 二次贝塞尔曲线距离场：在同一 SDF 内合并 8 段折线，接头完全平滑无二次叠加黑斑。
#[inline]
fn sd_quad_bezier(p: Vec2, p0: Vec2, p1: Vec2, p2: Vec2) -> f32 {
    const SEGS: usize = 8;
    let mut best = f32::INFINITY;
    let mut prev = p0;
    for i in 1..=SEGS {
        let t = i as f32 / SEGS as f32;
        let inv = 1.0 - t;
        let cur = Vec2::new(
            inv * inv * p0.x + 2.0 * inv * t * p1.x + t * t * p2.x,
            inv * inv * p0.y + 2.0 * inv * t * p1.y + t * t * p2.y,
        );
        best = best.min(sd_segment(p, prev, cur));
        prev = cur;
    }
    best
}

/// 实心三角形有符号距离（`< 0` 表示三角形内部），减去 `round` 可获得圆角实心三角。
#[inline]
fn sd_triangle_filled(p: Vec2, a: Vec2, b: Vec2, c: Vec2) -> f32 {
    let e0 = b.sub(a);
    let v0 = p.sub(a);
    let e1 = c.sub(b);
    let v1 = p.sub(b);
    let e2 = a.sub(c);
    let v2 = p.sub(c);

    let t0 = (v0.dot(e0) / e0.dot(e0).max(1e-8)).clamp(0.0, 1.0);
    let t1 = (v1.dot(e1) / e1.dot(e1).max(1e-8)).clamp(0.0, 1.0);
    let t2 = (v2.dot(e2) / e2.dot(e2).max(1e-8)).clamp(0.0, 1.0);

    let pq0 = Vec2::new(v0.x - e0.x * t0, v0.y - e0.y * t0);
    let pq1 = Vec2::new(v1.x - e1.x * t1, v1.y - e1.y * t1);
    let pq2 = Vec2::new(v2.x - e2.x * t2, v2.y - e2.y * t2);

    let s = (e0.x * e2.y - e0.y * e2.x).signum();
    let d_sq = pq0.dot(pq0).min(pq1.dot(pq1)).min(pq2.dot(pq2));
    let side = (s * (v0.x * e0.y - v0.y * e0.x))
        .min(s * (v1.x * e1.y - v1.y * e1.x))
        .min(s * (v2.x * e2.y - v2.y * e2.x));
    let dist = d_sq.sqrt();
    if side > 0.0 {
        -dist
    } else {
        dist
    }
}

/// 光栅化任意 24×24 坐标系 SDF 图标：整个图标单次抗锯齿合成，彻底消除线段接头重影与像素抖动。
#[inline]
fn rasterize_sdf<F>(surface: &mut Surface<'_>, cx: f32, cy: f32, box_px: f32, color: Rgba, eval: F)
where
    F: Fn(Vec2) -> f32,
{
    let unit = (box_px / 24.0).max(0.25);
    let half_px = box_px * 0.5 + 2.0;
    let x0 = (cx - half_px).floor().max(0.0) as i32;
    let y0 = (cy - half_px).floor().max(0.0) as i32;
    let x1 = (cx + half_px).ceil().min(surface.width() as f32) as i32;
    let y1 = (cy + half_px).ceil().min(surface.height() as f32) as i32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let inv_unit = 1.0 / unit;
    for py in y0..y1 {
        let uy = (py as f32 + 0.5 - cy) * inv_unit + 12.0;
        for px in x0..x1 {
            let ux = (px as f32 + 0.5 - cx) * inv_unit + 12.0;
            let d_px = eval(Vec2::new(ux, uy)) * unit;
            let cov = (0.5 - d_px).clamp(0.0, 1.0);
            if cov > 0.0 {
                surface.blend_pixel(px, py, color, cov);
            }
        }
    }
}

/// 统一绘制四角圆角取景框轮廓（供矩形选区模式、设置-截图、设置-OCR 复用）。
#[inline]
fn sd_viewfinder_corners(p: Vec2, half: f32, arm: f32, r: f32) -> f32 {
    let lo = 12.0 - half;
    let hi = 12.0 + half;
    let c_lo = lo + r;
    let c_hi = hi - r;

    let mut d = f32::INFINITY;
    // 左上
    d = d.min(sd_arc(p, Vec2::new(c_lo, c_lo), r, PI, FRAC_PI_2));
    d = d.min(sd_segment(p, Vec2::new(c_lo, lo), Vec2::new(lo + arm, lo)));
    d = d.min(sd_segment(p, Vec2::new(lo, c_lo), Vec2::new(lo, lo + arm)));
    // 右上
    d = d.min(sd_arc(p, Vec2::new(c_hi, c_lo), r, -FRAC_PI_2, FRAC_PI_2));
    d = d.min(sd_segment(p, Vec2::new(hi - arm, lo), Vec2::new(c_hi, lo)));
    d = d.min(sd_segment(p, Vec2::new(hi, c_lo), Vec2::new(hi, lo + arm)));
    // 右下
    d = d.min(sd_arc(p, Vec2::new(c_hi, c_hi), r, 0.0, FRAC_PI_2));
    d = d.min(sd_segment(p, Vec2::new(hi - arm, hi), Vec2::new(c_hi, hi)));
    d = d.min(sd_segment(p, Vec2::new(hi, hi - arm), Vec2::new(hi, c_hi)));
    // 左下
    d = d.min(sd_arc(p, Vec2::new(c_lo, c_hi), r, FRAC_PI_2, FRAC_PI_2));
    d = d.min(sd_segment(p, Vec2::new(c_lo, hi), Vec2::new(lo + arm, hi)));
    d = d.min(sd_segment(p, Vec2::new(lo, hi - arm), Vec2::new(lo, c_hi)));
    d
}

// ============================================================================
// 主工具栏图标（15 个统一视觉规范图标）
// ============================================================================

pub(crate) fn draw_toolbar_icon(
    surface: &mut Surface<'_>,
    action: ToolbarAction,
    cx: f32,
    cy: f32,
    icon_scale: f32,
    color: Rgba,
) {
    let box_px = toolbar_icon_box_px(icon_scale);
    draw_toolbar_icon_sized(surface, action, cx, cy, box_px, color);
}

pub(crate) fn draw_toolbar_icon_sized(
    surface: &mut Surface<'_>,
    action: ToolbarAction,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
) {
    let hs = stroke_half(box_px, SW);
    let hs_d = stroke_half(box_px, SW_DETAIL);
    let center = Vec2::new(12.0, 12.0);

    match action {
        ToolbarAction::Tool(ToolKind::Shape) => {
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                sd_rounded_box(p, center, 7.5, 7.5, 2.5).abs() - hs
            });
        }
        ToolbarAction::Tool(ToolKind::Pen) => {
            // 45° 圆帽铅笔：局部坐标系下严格对称、平滑笔帽圆角 + 笔帽分隔线 + 清晰三角笔尖。
            let origin = Vec2::new(12.3, 11.7);
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let q = p.to_diag45(origin);
                let mut d = f32::INFINITY;
                // 平行笔身
                d = d.min(sd_segment(q, Vec2::new(-4.5, -2.75), Vec2::new(7.2, -2.75)));
                d = d.min(sd_segment(q, Vec2::new(-4.5, 2.75), Vec2::new(7.2, 2.75)));
                // 右上圆角笔帽
                d = d.min(sd_arc(q, Vec2::new(7.2, -1.25), 1.5, -FRAC_PI_2, FRAC_PI_2));
                d = d.min(sd_segment(q, Vec2::new(8.7, -1.25), Vec2::new(8.7, 1.25)));
                d = d.min(sd_arc(q, Vec2::new(7.2, 1.25), 1.5, 0.0, FRAC_PI_2));
                // 笔帽分隔环
                d = d.min(sd_segment(q, Vec2::new(4.4, -2.75), Vec2::new(4.4, 2.75)));
                // 笔尖锥体
                d = d.min(sd_segment(q, Vec2::new(-4.5, -2.75), Vec2::new(-10.3, 0.0)));
                d = d.min(sd_segment(q, Vec2::new(-4.5, 2.75), Vec2::new(-10.3, 0.0)));
                d - hs
            });
        }
        ToolbarAction::Tool(ToolKind::Arrow) => {
            // 简洁 45° 右上箭头，SDF 合并消除尖端节点凸起。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let tip = Vec2::new(18.5, 5.5);
                let mut d = sd_segment(p, Vec2::new(5.5, 18.5), tip);
                d = d.min(sd_segment(p, Vec2::new(10.5, 5.5), tip));
                d = d.min(sd_segment(p, Vec2::new(18.5, 13.5), tip));
                d - hs
            });
        }
        ToolbarAction::Tool(ToolKind::Polyline) => {
            // 折线图标（参考 PixPin）：三段连续折线，圆帽平滑衔接、视觉体量与箭头一致。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let p0 = Vec2::new(4.8, 16.0);
                let p1 = Vec2::new(9.5, 11.2);
                let p2 = Vec2::new(13.4, 15.1);
                let p3 = Vec2::new(19.2, 8.2);
                let mut d = sd_segment(p, p0, p1);
                d = d.min(sd_segment(p, p1, p2));
                d = d.min(sd_segment(p, p2, p3));
                d - hs
            });
        }
        ToolbarAction::Tool(ToolKind::Text) => {
            // 精致衬线 T：顶部微折翼 + 垂直主干 + 底部基线，与方形图标同视觉体量。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let mut d = sd_segment(p, Vec2::new(5.2, 5.0), Vec2::new(18.8, 5.0));
                d = d.min(sd_segment(p, Vec2::new(5.2, 5.0), Vec2::new(5.2, 7.2)));
                d = d.min(sd_segment(p, Vec2::new(18.8, 5.0), Vec2::new(18.8, 7.2)));
                d = d.min(sd_segment(p, Vec2::new(12.0, 5.0), Vec2::new(12.0, 19.0)));
                d = d.min(sd_segment(p, Vec2::new(9.2, 19.0), Vec2::new(14.8, 19.0)));
                d - hs
            });
        }
        ToolbarAction::Tool(ToolKind::Watermark) => {
            // 水滴轮廓图标（参考 PixPin）：底部圆弧与两侧斜边精确相切，C1 平滑过渡至水滴尖顶。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let c = Vec2::new(12.0, 14.2);
                let r = 5.3f32;
                let apex = Vec2::new(12.0, 4.5);
                let dist_ac = c.y - apex.y;
                let sin_t = (r / dist_ac).clamp(-0.99, 0.99);
                let cos_t = (1.0 - sin_t * sin_t).sqrt();
                let theta = sin_t.asin();
                let tr = Vec2::new(c.x + r * cos_t, c.y - r * sin_t);
                let tl = Vec2::new(c.x - r * cos_t, c.y - r * sin_t);
                let mut d = sd_arc(p, c, r, -theta, PI + 2.0 * theta);
                d = d.min(sd_segment(p, apex, tl));
                d = d.min(sd_segment(p, apex, tr));
                d - hs
            });
        }
        ToolbarAction::Tool(ToolKind::Step) => {
            // 视觉补偿圆形 ①（直径 16.4 与 15.0 方框视觉等大）+ 视觉居中的清晰数字 1。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let ring = sd_circle(p, center, 8.2).abs() - hs;
                let mut one = sd_segment(p, Vec2::new(12.3, 8.0), Vec2::new(12.3, 15.9));
                one = one.min(sd_segment(p, Vec2::new(10.2, 9.7), Vec2::new(12.3, 8.0)));
                one = one.min(sd_segment(p, Vec2::new(10.6, 15.9), Vec2::new(14.0, 15.9)));
                ring.min(one - hs_d)
            });
        }
        ToolbarAction::Tool(ToolKind::Mosaic) => {
            // 圆角外框（与形状图标同款 15×15 r=2.5）+ 内腔等分 3×3 棋盘格（5 黑 4 白面积严格均衡）。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let outer_box = sd_rounded_box(p, center, 7.5, 7.5, 2.5);
                let frame = outer_box.abs() - hs;

                // 内腔 [5.4..18.6] 三等分：中心块 [9.8..14.2]，四角块向外延伸贴紧外框中心线再由 outer_box 裁切。
                let mut tiles = sd_rounded_box(p, center, 2.2, 2.2, 0.15);
                for &(cx_t, cy_t) in &[(7.15, 7.15), (16.85, 7.15), (7.15, 16.85), (16.85, 16.85)] {
                    tiles = tiles.min(sd_rounded_box(p, Vec2::new(cx_t, cy_t), 2.65, 2.65, 0.15));
                }
                let clipped_tiles = tiles.max(outer_box);
                frame.min(clipped_tiles)
            });
        }
        ToolbarAction::Tool(ToolKind::Eraser) => {
            // 严格 45° 圆角矩形橡皮本体 + 中缝分隔线 + 严丝合缝贴合底角的右侧基准线。
            let origin = Vec2::new(12.0, 12.1);
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let q = p.to_diag45(origin);
                let body = sd_rounded_box(q, Vec2::new(0.0, 0.0), 6.4, 3.65, 1.6).abs();
                let seam = sd_segment(q, Vec2::new(-1.1, -3.65), Vec2::new(-1.1, 3.65));
                let ground = sd_segment(p, Vec2::new(9.8, 18.55), Vec2::new(19.4, 18.55));
                body.min(seam).min(ground) - hs
            });
        }
        ToolbarAction::Undo => {
            // 精确半圆弧回旋撤销图标：左向箭头 + 水平上臂 + 180° 圆弧 + 底部回折尾。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let tip = Vec2::new(4.8, 9.2);
                let mut d = sd_segment(p, tip, Vec2::new(14.2, 9.2));
                d = d.min(sd_segment(p, Vec2::new(8.8, 5.2), tip));
                d = d.min(sd_segment(p, Vec2::new(8.8, 13.2), tip));
                d = d.min(sd_arc(p, Vec2::new(14.2, 13.9), 4.7, -FRAC_PI_2, PI));
                d = d.min(sd_segment(p, Vec2::new(14.2, 18.6), Vec2::new(8.2, 18.6)));
                d - hs
            });
        }
        ToolbarAction::LongScreenshot => {
            // 顶部圆角敞口画幅框 + 两侧延展虚点 + 独立通透的向下滚动箭头，高低 DPI 皆清晰利落。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let r = 2.3;
                let mut d = f32::INFINITY;
                // 上半敞口圆角外框
                d = d.min(sd_segment(p, Vec2::new(7.1, 4.4), Vec2::new(16.9, 4.4)));
                d = d.min(sd_arc(p, Vec2::new(7.1, 6.7), r, PI, FRAC_PI_2));
                d = d.min(sd_arc(p, Vec2::new(16.9, 6.7), r, -FRAC_PI_2, FRAC_PI_2));
                d = d.min(sd_segment(p, Vec2::new(4.8, 6.7), Vec2::new(4.8, 13.4)));
                d = d.min(sd_segment(p, Vec2::new(19.2, 6.7), Vec2::new(19.2, 13.4)));
                // 中央向下延展滚动箭头（与外框留出充足呼吸空间）
                d = d.min(sd_segment(p, Vec2::new(12.0, 9.0), Vec2::new(12.0, 19.6)));
                d = d.min(sd_segment(p, Vec2::new(8.6, 16.2), Vec2::new(12.0, 19.6)));
                d = d.min(sd_segment(p, Vec2::new(15.4, 16.2), Vec2::new(12.0, 19.6)));
                // 两侧向下延展微圆点，强化“长图向下续接”语义
                let dots = sd_circle(p, Vec2::new(4.8, 17.0), 1.05).min(sd_circle(
                    p,
                    Vec2::new(19.2, 17.0),
                    1.05,
                ));
                (d - hs).min(dots)
            });
        }
        ToolbarAction::RecordScreen => {
            // 圆角摄像机身 + 圆润收口镜头梯形。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let body = sd_rounded_box(p, Vec2::new(9.2, 12.0), 5.6, 5.4, 2.3).abs();
                let mut lens = sd_segment(p, Vec2::new(14.8, 10.1), Vec2::new(19.8, 7.2));
                lens = lens.min(sd_segment(p, Vec2::new(19.8, 7.2), Vec2::new(20.4, 7.7)));
                lens = lens.min(sd_segment(p, Vec2::new(20.4, 7.7), Vec2::new(20.4, 16.3)));
                lens = lens.min(sd_segment(p, Vec2::new(20.4, 16.3), Vec2::new(19.8, 16.8)));
                lens = lens.min(sd_segment(p, Vec2::new(19.8, 16.8), Vec2::new(14.8, 13.9)));
                body.min(lens) - hs
            });
        }
        ToolbarAction::ExtractText => {
            draw_ocr_icon(surface, cx, cy, box_px, color);
        }
        ToolbarAction::Translate => {
            // 左上精致曲线「文」+ 右下几何「A」，采用轻量字重避免与简单几何图标对比过重。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let mut d = f32::INFINITY;
                // 「文」
                d = d.min(sd_segment(p, Vec2::new(8.4, 3.8), Vec2::new(8.4, 5.8)));
                d = d.min(sd_segment(p, Vec2::new(4.1, 6.5), Vec2::new(12.7, 6.5)));
                d = d.min(sd_quad_bezier(
                    p,
                    Vec2::new(11.1, 6.5),
                    Vec2::new(9.8, 10.6),
                    Vec2::new(4.5, 13.2),
                ));
                d = d.min(sd_quad_bezier(
                    p,
                    Vec2::new(6.0, 8.3),
                    Vec2::new(8.1, 10.6),
                    Vec2::new(11.2, 12.4),
                ));
                // 「A」
                d = d.min(sd_segment(p, Vec2::new(15.8, 11.4), Vec2::new(12.2, 19.8)));
                d = d.min(sd_segment(p, Vec2::new(15.8, 11.4), Vec2::new(19.4, 19.8)));
                d = d.min(sd_segment(p, Vec2::new(13.4, 17.0), Vec2::new(18.2, 17.0)));
                d - hs_d
            });
        }
        ToolbarAction::Pin => {
            // 对称 45° 现代图钉：局部坐标系统一 SDF 合成，平顶帽 + 收腰钉身 + 宽挡盘 + 细针尖。
            let origin = Vec2::new(11.8, 12.2);
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let q = p.to_diag45(origin);
                let mut d = f32::INFINITY;
                d = d.min(sd_segment(q, Vec2::new(7.6, -3.5), Vec2::new(7.6, 3.5)));
                d = d.min(sd_segment(q, Vec2::new(7.6, -2.4), Vec2::new(1.8, -2.1)));
                d = d.min(sd_segment(q, Vec2::new(7.6, 2.4), Vec2::new(1.8, 2.1)));
                d = d.min(sd_segment(q, Vec2::new(1.8, -2.1), Vec2::new(-0.7, -4.8)));
                d = d.min(sd_segment(q, Vec2::new(1.8, 2.1), Vec2::new(-0.7, 4.8)));
                d = d.min(sd_segment(q, Vec2::new(-0.7, -4.8), Vec2::new(-0.7, 4.8)));
                d = d.min(sd_segment(q, Vec2::new(-0.7, 0.0), Vec2::new(-9.1, 0.0)));
                d - hs
            });
        }
        ToolbarAction::Save => {
            // 下载箭头 + 圆角底托盘。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let r = 2.2;
                let mut d = f32::INFINITY;
                // 向下箭头
                d = d.min(sd_segment(p, Vec2::new(12.0, 4.2), Vec2::new(12.0, 14.4)));
                d = d.min(sd_segment(p, Vec2::new(8.0, 10.4), Vec2::new(12.0, 14.4)));
                d = d.min(sd_segment(p, Vec2::new(16.0, 10.4), Vec2::new(12.0, 14.4)));
                // 圆角 U 形托盘
                d = d.min(sd_segment(p, Vec2::new(4.5, 14.8), Vec2::new(4.5, 17.4)));
                d = d.min(sd_arc(p, Vec2::new(6.7, 17.4), r, FRAC_PI_2, FRAC_PI_2));
                d = d.min(sd_segment(p, Vec2::new(6.7, 19.6), Vec2::new(17.3, 19.6)));
                d = d.min(sd_arc(p, Vec2::new(17.3, 17.4), r, 0.0, FRAC_PI_2));
                d = d.min(sd_segment(p, Vec2::new(19.5, 17.4), Vec2::new(19.5, 14.8)));
                d - hs
            });
        }
        ToolbarAction::Cancel => {
            // 视觉平衡的对称 ×。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let d1 = sd_segment(p, Vec2::new(6.0, 6.0), Vec2::new(18.0, 18.0));
                let d2 = sd_segment(p, Vec2::new(18.0, 6.0), Vec2::new(6.0, 18.0));
                d1.min(d2) - hs
            });
        }
        ToolbarAction::Copy => {
            // 双层叠放卡片：通过 SDF 差集自动遮挡后卡片被前卡片盖住的部分，内部 100% 透明适配悬停灰底。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let front_box = sd_rounded_box(p, Vec2::new(14.4, 14.4), 5.2, 5.2, 2.0);
                let back_box = sd_rounded_box(p, Vec2::new(9.6, 9.6), 5.2, 5.2, 2.0);
                let front_stroke = front_box.abs() - hs;
                let back_stroke = (back_box.abs() - hs).max(-front_box);
                front_stroke.min(back_stroke)
            });
        }
        ToolbarAction::QrCode => {
            draw_qr_icon(surface, cx, cy, box_px, color);
        }
        ToolbarAction::ToggleArrowMenu
        | ToolbarAction::ToggleTextMenu
        | ToolbarAction::SelectArrowGroupTool(_)
        | ToolbarAction::SelectTextGroupTool(_)
        | ToolbarAction::QrCopy
        | ToolbarAction::QrOpenUrl
        | ToolbarAction::QrPrev
        | ToolbarAction::QrNext => {}
    }
}

// ============================================================================
// 二级样式条、长截图栏与录屏栏复用图标
// ============================================================================

/// 二级样式条：圆角矩形图标。
pub(crate) fn draw_shape_rect_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    draw_toolbar_icon_sized(
        surface,
        ToolbarAction::Tool(ToolKind::Shape),
        cx,
        cy,
        ui_icon_box_px(scale),
        color,
    );
}

/// 二级样式条：圆形/椭圆图标。
pub(crate) fn draw_shape_ellipse_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, SW);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        sd_circle(p, Vec2::new(12.0, 12.0), 8.0).abs() - hs
    });
}

/// 二级样式条：圆角调整图标（右上精确圆弧 + 三边均匀精致圆点）。
pub(crate) fn draw_corner_radius_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, SW * 1.05);
    let dot_r = 1.05;
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        // 1. 右上角精确 90° 实线圆弧及短切线
        let arc_r = 6.2;
        let ac = Vec2::new(19.4 - arc_r, 4.6 + arc_r);
        let mut d = sd_arc(p, ac, arc_r, -FRAC_PI_2, FRAC_PI_2);
        d = d.min(sd_segment(
            p,
            Vec2::new(ac.x - 2.6, 4.6),
            Vec2::new(ac.x, 4.6),
        ));
        d = d.min(sd_segment(
            p,
            Vec2::new(19.4, ac.y),
            Vec2::new(19.4, ac.y + 2.6),
        ));
        let stroke = d - hs;

        // 2. 其余三边等距精致圆点
        let mut dots = f32::INFINITY;
        let x0 = 4.6;
        let y0 = 4.6;
        let span = 14.8;
        let step = span / 4.0;
        for i in 0..=4 {
            dots = dots.min(sd_circle(p, Vec2::new(x0, y0 + step * i as f32), dot_r));
        }
        for i in 1..=4 {
            dots = dots.min(sd_circle(
                p,
                Vec2::new(x0 + step * i as f32, y0 + span),
                dot_r,
            ));
        }
        dots = dots.min(sd_circle(p, Vec2::new(x0 + 3.2, y0), dot_r));
        dots = dots.min(sd_circle(p, Vec2::new(x0 + span, y0 + span - 3.2), dot_r));

        stroke.min(dots)
    });
}

/// 二级样式条：粗细 / 大小图标（3 条由细到粗的圆头横杠）。
pub(crate) fn draw_thickness_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let d1 = sd_segment(p, Vec2::new(4.2, 6.2), Vec2::new(19.8, 6.2)) - 0.75;
        let d2 = sd_segment(p, Vec2::new(4.2, 12.0), Vec2::new(19.8, 12.0)) - 1.25;
        let d3 = sd_segment(p, Vec2::new(4.2, 18.2), Vec2::new(19.8, 18.2)) - 1.85;
        d1.min(d2).min(d3)
    });
}

/// 二级样式条：加粗 `B` 矢量图标（与斜体、描边保持完全统一尺寸与基线）。
pub(crate) fn draw_text_bold_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, 2.2);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let mut d = sd_segment(p, Vec2::new(7.2, 5.2), Vec2::new(7.2, 18.8));
        d = d.min(sd_segment(p, Vec2::new(7.2, 5.2), Vec2::new(12.6, 5.2)));
        d = d.min(sd_arc(p, Vec2::new(12.6, 8.45), 3.25, -FRAC_PI_2, PI));
        d = d.min(sd_segment(p, Vec2::new(7.2, 11.7), Vec2::new(13.4, 11.7)));
        d = d.min(sd_arc(p, Vec2::new(13.4, 15.25), 3.55, -FRAC_PI_2, PI));
        d = d.min(sd_segment(p, Vec2::new(7.2, 18.8), Vec2::new(13.4, 18.8)));
        d - hs
    });
}

/// 二级样式条：斜体 `I` 矢量图标。
pub(crate) fn draw_text_italic_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, SW);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let mut d = sd_segment(p, Vec2::new(9.6, 5.2), Vec2::new(16.6, 5.2));
        d = d.min(sd_segment(p, Vec2::new(7.4, 18.8), Vec2::new(14.4, 18.8)));
        d = d.min(sd_segment(p, Vec2::new(13.1, 5.2), Vec2::new(10.9, 18.8)));
        d - hs
    });
}

/// 二级样式条：文字描边图标（精致圆角外轮廓框 + 居中锐利几何字母 `A`，与 `B`、`I` 风格统一清晰）。
pub(crate) fn draw_text_outline_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs_frame = stroke_half(box_px, 1.45);
    let hs_letter = stroke_half(box_px, 1.72);
    let frame_color = Rgba::new(
        color.r,
        color.g,
        color.b,
        (color.a as f32 * 0.62).round() as u8,
    );
    // 外层圆角描边轮廓框
    rasterize_sdf(surface, cx, cy, box_px, frame_color, |p| {
        sd_rounded_box(p, Vec2::new(12.0, 12.0), 8.2, 8.2, 3.6).abs() - hs_frame
    });
    // 居中利落几何字母 A
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let apex = Vec2::new(12.0, 7.2);
        let bl = Vec2::new(8.2, 16.6);
        let br = Vec2::new(15.8, 16.6);
        let mut d = sd_segment(p, apex, bl);
        d = d.min(sd_segment(p, apex, br));
        d = d.min(sd_segment(p, Vec2::new(9.5, 13.8), Vec2::new(14.5, 13.8)));
        d - hs_letter
    });
}

/// 二级样式条：透明度图标（半实半空圆形，直观表示不透明度）。
pub(crate) fn draw_opacity_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, 1.65);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let c = Vec2::new(12.0, 12.0);
        let ring = sd_circle(p, c, 7.2).abs() - hs;
        let right_half = sd_circle(p, c, 7.2).max(12.0 - p.x);
        ring.min(right_half)
    });
}

/// 二级样式条：水印平铺间距图标（四角小方格网格）。
pub(crate) fn draw_spacing_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, 1.55);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let mut d = f32::INFINITY;
        for &ox in &[7.6f32, 16.4] {
            for &oy in &[7.6f32, 16.4] {
                d = d.min(sd_rounded_box(p, Vec2::new(ox, oy), 2.5, 2.5, 0.9).abs() - hs);
            }
        }
        d
    });
}

/// 二级样式条：矩形框选模式图标（四角圆角取景框 + 居中虚线短边）。
pub(crate) fn draw_mode_rect_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, SW);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let mut d = sd_viewfinder_corners(p, 7.4, 4.2, 2.0);
        // 四边中点微短点，强化“区域框选”语义
        d = d.min(sd_segment(p, Vec2::new(11.3, 4.6), Vec2::new(12.7, 4.6)));
        d = d.min(sd_segment(p, Vec2::new(11.3, 19.4), Vec2::new(12.7, 19.4)));
        d = d.min(sd_segment(p, Vec2::new(4.6, 11.3), Vec2::new(4.6, 12.7)));
        d = d.min(sd_segment(p, Vec2::new(19.4, 11.3), Vec2::new(19.4, 12.7)));
        d - hs
    });
}

/// 二级样式条：自由笔刷涂抹模式图标（柔和流畅的 S 形贝塞尔笔迹）。
pub(crate) fn draw_mode_brush_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, SW * 1.05);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let d1 = sd_quad_bezier(
            p,
            Vec2::new(4.2, 16.2),
            Vec2::new(7.4, 4.4),
            Vec2::new(12.0, 12.0),
        );
        let d2 = sd_quad_bezier(
            p,
            Vec2::new(12.0, 12.0),
            Vec2::new(16.6, 19.6),
            Vec2::new(19.8, 7.8),
        );
        d1.min(d2) - hs
    });
}

/// 统一勾选图标（复选框内使用）。
pub(crate) fn draw_checkmark_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
) {
    let hs = stroke_half(box_px, 2.3);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let d1 = sd_segment(p, Vec2::new(5.5, 12.4), Vec2::new(10.0, 16.8));
        let d2 = sd_segment(p, Vec2::new(10.0, 16.8), Vec2::new(18.6, 7.6));
        d1.min(d2) - hs
    });
}

/// 统一下拉/收起小箭头（消除顶点叠色黑块）。
pub(crate) fn draw_chevron_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    up: bool,
    color: Rgba,
) {
    let box_px = 12.0 * scale;
    let hs = stroke_half(box_px, 2.7);
    let (y_edge, y_tip) = if up { (14.6, 9.2) } else { (9.4, 14.8) };
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let d1 = sd_segment(p, Vec2::new(5.6, y_edge), Vec2::new(12.0, y_tip));
        let d2 = sd_segment(p, Vec2::new(12.0, y_tip), Vec2::new(18.4, y_edge));
        d1.min(d2) - hs
    });
}

/// 长截图工具栏：纵向双箭头尺寸指示图标。
pub(crate) fn draw_vertical_resize_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, SW);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let mut d = sd_segment(p, Vec2::new(12.0, 4.4), Vec2::new(12.0, 19.6));
        d = d.min(sd_segment(p, Vec2::new(8.4, 8.0), Vec2::new(12.0, 4.4)));
        d = d.min(sd_segment(p, Vec2::new(15.6, 8.0), Vec2::new(12.0, 4.4)));
        d = d.min(sd_segment(p, Vec2::new(8.4, 16.0), Vec2::new(12.0, 19.6)));
        d = d.min(sd_segment(p, Vec2::new(15.6, 16.0), Vec2::new(12.0, 19.6)));
        d - hs
    });
}

/// 长截图工具栏：横向双箭头尺寸指示图标。
pub(crate) fn draw_horizontal_resize_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, SW);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let mut d = sd_segment(p, Vec2::new(4.4, 12.0), Vec2::new(19.6, 12.0));
        d = d.min(sd_segment(p, Vec2::new(8.0, 8.4), Vec2::new(4.4, 12.0)));
        d = d.min(sd_segment(p, Vec2::new(8.0, 15.6), Vec2::new(4.4, 12.0)));
        d = d.min(sd_segment(p, Vec2::new(16.0, 8.4), Vec2::new(19.6, 12.0)));
        d = d.min(sd_segment(p, Vec2::new(16.0, 15.6), Vec2::new(19.6, 12.0)));
        d - hs
    });
}

/// 长截图工具栏：自动滚动胶囊/鼠标图标（支持纵向向下 / 横向向右，`anim_phase` 为 `Some` 时呈现双波浪流动动画）。
pub(crate) fn draw_autoscroll_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    icon_scale: f32,
    horizontal: bool,
    anim_phase: Option<f32>,
    color: Rgba,
) {
    let box_px = toolbar_icon_box_px(icon_scale);
    let hs = stroke_half(box_px, SW);
    let hs_d = stroke_half(box_px, SW_DETAIL);
    let (rx, ry) = if horizontal { (8.0, 6.0) } else { (6.0, 8.0) };

    let Some(phase) = anim_phase else {
        rasterize_sdf(surface, cx, cy, box_px, color, |p| {
            let pill = sd_rounded_box(p, Vec2::new(12.0, 12.0), rx, ry, 6.0).abs() - hs;
            let arrow = if horizontal {
                let mut a = sd_segment(p, Vec2::new(8.2, 12.0), Vec2::new(15.6, 12.0));
                a = a.min(sd_segment(p, Vec2::new(12.8, 9.2), Vec2::new(15.6, 12.0)));
                a.min(sd_segment(p, Vec2::new(12.8, 14.8), Vec2::new(15.6, 12.0)))
            } else {
                let mut a = sd_segment(p, Vec2::new(12.0, 8.2), Vec2::new(12.0, 15.6));
                a = a.min(sd_segment(p, Vec2::new(9.2, 12.8), Vec2::new(12.0, 15.6)));
                a.min(sd_segment(p, Vec2::new(14.8, 12.8), Vec2::new(12.0, 15.6)))
            };
            pill.min(arrow - hs_d)
        });
        return;
    };

    // 外框固定清晰绘制
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        sd_rounded_box(p, Vec2::new(12.0, 12.0), rx, ry, 6.0).abs() - hs
    });
    // 内部柔和双波浪箭头（纵向向下 / 横向向右）
    for wave in [0.0f32, 0.5] {
        let t = (phase + wave) % 1.0;
        let alpha = ((t * PI).sin() * 255.0).round().clamp(0.0, 255.0) as u8;
        let c = Rgba::new(color.r, color.g, color.b, alpha);
        let offset = (t - 0.5) * 7.2;
        rasterize_sdf(surface, cx, cy, box_px, c, |p| {
            if horizontal {
                let ax = 12.0 + offset;
                let d1 = sd_segment(p, Vec2::new(ax - 1.4, 9.2), Vec2::new(ax + 1.4, 12.0));
                let d2 = sd_segment(p, Vec2::new(ax - 1.4, 14.8), Vec2::new(ax + 1.4, 12.0));
                d1.min(d2) - hs_d
            } else {
                let ay = 12.0 + offset;
                let d1 = sd_segment(p, Vec2::new(9.2, ay - 1.4), Vec2::new(12.0, ay + 1.4));
                let d2 = sd_segment(p, Vec2::new(14.8, ay - 1.4), Vec2::new(12.0, ay + 1.4));
                d1.min(d2) - hs_d
            }
        });
    }
}

/// 录屏工具栏：扬声器声音图标（开启态为真正平滑同心圆弧声波，静音态为清晰 ×）。
pub(crate) fn draw_audio_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    icon_scale: f32,
    active: bool,
    color: Rgba,
) {
    let box_px = toolbar_icon_box_px(icon_scale);
    let hs = stroke_half(box_px, SW);
    let hs_d = stroke_half(box_px, SW_DETAIL);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        // 左侧扬声器本体（统一圆角衔接）
        let mut body = sd_segment(p, Vec2::new(3.6, 9.2), Vec2::new(6.8, 9.2));
        body = body.min(sd_segment(p, Vec2::new(3.6, 14.8), Vec2::new(6.8, 14.8)));
        body = body.min(sd_segment(p, Vec2::new(3.6, 9.2), Vec2::new(3.6, 14.8)));
        body = body.min(sd_segment(p, Vec2::new(6.8, 9.2), Vec2::new(11.4, 5.4)));
        body = body.min(sd_segment(p, Vec2::new(6.8, 14.8), Vec2::new(11.4, 18.6)));
        body = body.min(sd_segment(p, Vec2::new(11.4, 5.4), Vec2::new(11.4, 18.6)));
        let speaker = body - hs;

        if active {
            let w1 = sd_arc(p, Vec2::new(12.2, 12.0), 4.0, -0.68, 1.36);
            let w2 = sd_arc(p, Vec2::new(12.2, 12.0), 7.4, -0.80, 1.60);
            speaker.min(w1.min(w2) - hs_d)
        } else {
            let x1 = sd_segment(p, Vec2::new(15.0, 9.3), Vec2::new(20.4, 14.7));
            let x2 = sd_segment(p, Vec2::new(20.4, 9.3), Vec2::new(15.0, 14.7));
            speaker.min(x1.min(x2) - hs_d)
        }
    });
}

/// 录屏工具栏 & 设置快捷键导航共用的精致键盘图标。
pub(crate) fn draw_keyboard_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
) {
    let hs = stroke_half(box_px, SW);
    let hs_d = stroke_half(box_px, SW_DETAIL);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let frame = sd_rounded_box(p, Vec2::new(12.0, 12.0), 8.2, 5.8, 2.3).abs() - hs;
        let mut keys = f32::INFINITY;
        for kx in [7.2, 10.4, 13.6, 16.8] {
            keys = keys.min(sd_circle(p, Vec2::new(kx, 10.1), 0.95));
        }
        let space = sd_segment(p, Vec2::new(8.2, 14.2), Vec2::new(15.8, 14.2)) - hs_d;
        frame.min(keys).min(space)
    });
}

/// 录屏工具栏：开始 / 停止录制图标（与同排圆角框图标同视觉尺寸）。
pub(crate) fn draw_record_toggle_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    icon_scale: f32,
    recording: bool,
    color: Rgba,
) {
    let box_px = toolbar_icon_box_px(icon_scale);
    let hs = stroke_half(box_px, SW);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let c = Vec2::new(12.0, 12.0);
        if recording {
            sd_rounded_box(p, c, 5.4, 5.4, 2.2)
        } else {
            let ring = sd_circle(p, c, 8.2).abs() - hs;
            let dot = sd_circle(p, c, 3.6);
            ring.min(dot)
        }
    });
}

/// 录屏工具栏：暂停 / 继续录制图标（圆角方框 + 双竖杠 / 实心圆角播放三角）。
pub(crate) fn draw_pause_toggle_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    icon_scale: f32,
    paused: bool,
    color: Rgba,
) {
    let box_px = toolbar_icon_box_px(icon_scale);
    let hs = stroke_half(box_px, SW);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let frame = sd_rounded_box(p, Vec2::new(12.0, 12.0), 7.5, 7.5, 2.8).abs() - hs;
        let inner = if paused {
            sd_triangle_filled(
                p,
                Vec2::new(9.8, 8.3),
                Vec2::new(9.8, 15.7),
                Vec2::new(15.8, 12.0),
            ) - 0.55
        } else {
            let b1 = sd_segment(p, Vec2::new(9.6, 8.6), Vec2::new(9.6, 15.4));
            let b2 = sd_segment(p, Vec2::new(14.4, 8.6), Vec2::new(14.4, 15.4));
            b1.min(b2) - hs
        };
        frame.min(inner)
    });
}

// ============================================================================
// 设置中心侧边栏导航图标（与工具栏共享同一套 24×24 SDF 图标语言）
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettingsIconKind {
    System,
    Capture,
    Annotation,
    Save,
    Ocr,
    Translate,
    Shortcuts,
    ConfigMigration,
    About,
}

/// 文字识别图标：取景框四角 + 字母 A，截图工具栏「文字提取」与设置页「文字识别」共用。
fn draw_ocr_icon(surface: &mut Surface<'_>, cx: f32, cy: f32, box_px: f32, color: Rgba) {
    let hs_d = stroke_half(box_px, SW_DETAIL);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let corners = sd_viewfinder_corners(p, 7.8, 4.0, 2.0) - hs_d;
        let mut a = sd_segment(p, Vec2::new(12.0, 7.6), Vec2::new(8.6, 16.4));
        a = a.min(sd_segment(p, Vec2::new(12.0, 7.6), Vec2::new(15.4, 16.4)));
        a = a.min(sd_segment(p, Vec2::new(9.8, 13.8), Vec2::new(14.2, 13.8)));
        corners.min(a - hs_d)
    });
}

pub(crate) fn draw_settings_icon(
    surface: &mut Surface<'_>,
    kind: SettingsIconKind,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, SW);
    let hs_d = stroke_half(box_px, SW_DETAIL);

    match kind {
        SettingsIconKind::System => {
            // 三条滑动调节轨 + 空心圆环旋钮（SDF 自动挖空旋钮内部轨道，精致通透）。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let mut d = f32::INFINITY;
                for (y, kx) in [(6.4, 9.2), (12.0, 15.2), (17.6, 10.6)] {
                    let knob_inner = sd_circle(p, Vec2::new(kx, y), 2.2);
                    let knob_ring = knob_inner.abs() - hs_d;
                    let track = (sd_segment(p, Vec2::new(4.2, y), Vec2::new(19.8, y)) - hs_d)
                        .max(-knob_inner);
                    d = d.min(knob_ring).min(track);
                }
                d
            });
        }
        SettingsIconKind::Capture => {
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                sd_viewfinder_corners(p, 7.6, 4.6, 2.2) - hs
            });
        }
        SettingsIconKind::Annotation => {
            draw_toolbar_icon_sized(
                surface,
                ToolbarAction::Tool(ToolKind::Pen),
                cx,
                cy,
                box_px,
                color,
            );
        }
        SettingsIconKind::Save => {
            draw_toolbar_icon_sized(surface, ToolbarAction::Save, cx, cy, box_px, color);
        }
        SettingsIconKind::Ocr => {
            draw_ocr_icon(surface, cx, cy, box_px, color);
        }
        SettingsIconKind::Translate => {
            draw_toolbar_icon_sized(surface, ToolbarAction::Translate, cx, cy, box_px, color);
        }
        SettingsIconKind::Shortcuts => {
            draw_keyboard_icon(surface, cx, cy, box_px, color);
        }
        SettingsIconKind::ConfigMigration => {
            // 双向配置导入/导出箭头（上向右、下向左），视觉体量与侧栏其余图标统一。
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let mut d = sd_segment(p, Vec2::new(4.8, 7.8), Vec2::new(19.2, 7.8));
                d = d.min(sd_segment(p, Vec2::new(15.6, 4.8), Vec2::new(19.2, 7.8)));
                d = d.min(sd_segment(p, Vec2::new(15.6, 10.8), Vec2::new(19.2, 7.8)));
                d = d.min(sd_segment(p, Vec2::new(4.8, 16.2), Vec2::new(19.2, 16.2)));
                d = d.min(sd_segment(p, Vec2::new(8.4, 13.2), Vec2::new(4.8, 16.2)));
                d = d.min(sd_segment(p, Vec2::new(8.4, 19.2), Vec2::new(4.8, 16.2)));
                d - hs
            });
        }
        SettingsIconKind::About => {
            rasterize_sdf(surface, cx, cy, box_px, color, |p| {
                let ring = sd_circle(p, Vec2::new(12.0, 12.0), 8.2).abs() - hs;
                let dot = sd_circle(p, Vec2::new(12.0, 8.2), 1.15);
                let stem = sd_segment(p, Vec2::new(12.0, 11.4), Vec2::new(12.0, 16.2)) - hs;
                ring.min(dot).min(stem)
            });
        }
    }
}

/// 设置中心：本地目录路径预览左侧文件夹图标。
pub(crate) fn draw_folder_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Rgba,
) {
    let box_px = 16.5 * scale;
    let hs = stroke_half(box_px, SW_DETAIL);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let r = 1.8;
        let mut d = sd_arc(p, Vec2::new(5.6, 8.2), r, PI, FRAC_PI_2);
        d = d.min(sd_segment(p, Vec2::new(5.6, 6.4), Vec2::new(9.8, 6.4)));
        d = d.min(sd_segment(p, Vec2::new(9.8, 6.4), Vec2::new(11.8, 8.6)));
        d = d.min(sd_segment(p, Vec2::new(11.8, 8.6), Vec2::new(18.4, 8.6)));
        d = d.min(sd_arc(p, Vec2::new(18.4, 10.4), r, -FRAC_PI_2, FRAC_PI_2));
        d = d.min(sd_segment(p, Vec2::new(20.2, 10.4), Vec2::new(20.2, 16.6)));
        d = d.min(sd_arc(p, Vec2::new(18.4, 16.6), r, 0.0, FRAC_PI_2));
        d = d.min(sd_segment(p, Vec2::new(18.4, 18.4), Vec2::new(5.6, 18.4)));
        d = d.min(sd_arc(p, Vec2::new(5.6, 16.6), r, FRAC_PI_2, FRAC_PI_2));
        d = d.min(sd_segment(p, Vec2::new(3.8, 16.6), Vec2::new(3.8, 8.2)));
        d - hs
    });
}

/// 设置中心：本地文件路径预览左侧文档图标。
pub(crate) fn draw_file_icon(surface: &mut Surface<'_>, cx: f32, cy: f32, scale: f32, color: Rgba) {
    let box_px = 16.5 * scale;
    let hs = stroke_half(box_px, SW_DETAIL);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let r = 1.6;
        let mut d = sd_arc(p, Vec2::new(7.2, 6.0), r, PI, FRAC_PI_2);
        d = d.min(sd_segment(p, Vec2::new(7.2, 4.4), Vec2::new(13.8, 4.4)));
        d = d.min(sd_segment(p, Vec2::new(13.8, 4.4), Vec2::new(18.4, 9.0)));
        d = d.min(sd_segment(p, Vec2::new(13.8, 4.4), Vec2::new(13.8, 9.0)));
        d = d.min(sd_segment(p, Vec2::new(13.8, 9.0), Vec2::new(18.4, 9.0)));
        d = d.min(sd_segment(p, Vec2::new(18.4, 9.0), Vec2::new(18.4, 18.0)));
        d = d.min(sd_arc(p, Vec2::new(16.8, 18.0), r, 0.0, FRAC_PI_2));
        d = d.min(sd_segment(p, Vec2::new(16.8, 19.6), Vec2::new(7.2, 19.6)));
        d = d.min(sd_arc(p, Vec2::new(7.2, 18.0), r, FRAC_PI_2, FRAC_PI_2));
        d = d.min(sd_segment(p, Vec2::new(5.6, 18.0), Vec2::new(5.6, 6.0)));
        d - hs
    });
}

/// 设置中心：密码 / API Key 明文显示与隐藏切换小眼睛图标（与全局 24×24 SDF 视觉语言统一）。
pub(crate) fn draw_eye_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    scale: f32,
    visible: bool,
    color: Rgba,
) {
    let box_px = ui_icon_box_px(scale);
    let hs = stroke_half(box_px, SW);
    let hs_d = stroke_half(box_px, SW_DETAIL);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        // 杏仁形上下双弧眼眶（由两个大圆圆弧交汇而成，边缘平滑流畅）。
        let top_arc = sd_arc(p, Vec2::new(12.0, 21.0), 14.0, -2.28, 1.42);
        let bot_arc = sd_arc(p, Vec2::new(12.0, 3.0), 14.0, 0.86, 1.42);
        let rim = top_arc.min(bot_arc) - hs_d;
        let pupil = sd_circle(p, Vec2::new(12.0, 12.0), 2.5).abs() - hs_d;
        let eye = rim.min(pupil);
        if visible {
            eye
        } else {
            // 隐藏状态叠加一条贯穿对角斜杠（并在斜杠两侧留微小挖空，清晰醒目）。
            let slash_core = sd_segment(p, Vec2::new(4.6, 4.6), Vec2::new(19.4, 19.4));
            let slash = slash_core - hs;
            let cleared_eye = eye.max(-(slash_core - (hs + 1.1)));
            cleared_eye.min(slash)
        }
    });
}

/// 长截图工具栏：专用「编辑图片」图标（圆角相框山景 + 右上角 45° 编辑笔，直观区分纯画笔标注）。
pub(crate) fn draw_image_edit_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    icon_scale: f32,
    color: Rgba,
) {
    let box_px = toolbar_icon_box_px(icon_scale);
    let hs = stroke_half(box_px, SW);
    let hs_d = stroke_half(box_px, SW_DETAIL);
    let pen_origin = Vec2::new(16.0, 8.0);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        // 1. 左下圆角相框（右上角为编辑笔留出清爽开口）
        let frame_box = sd_rounded_box(p, Vec2::new(11.0, 13.0), 7.0, 7.0, 2.3);
        let cutout = sd_rounded_box(p, Vec2::new(17.8, 6.2), 4.6, 4.6, 1.0);
        let frame = (frame_box.abs() - hs).max(-cutout);

        // 2. 相框内山景折线与左上太阳圆点
        let mut hill = sd_segment(p, Vec2::new(4.8, 17.6), Vec2::new(8.4, 13.6));
        hill = hill.min(sd_segment(p, Vec2::new(8.4, 13.6), Vec2::new(11.4, 16.4)));
        hill = hill.min(sd_segment(p, Vec2::new(11.4, 16.4), Vec2::new(14.2, 14.0)));
        hill = hill.min(sd_segment(p, Vec2::new(14.2, 14.0), Vec2::new(17.2, 17.2)));
        let hill_clipped = (hill - hs_d * 0.92).max(frame_box + 0.6);
        let sun = sd_circle(p, Vec2::new(8.0, 10.2), 1.1);

        // 3. 右上角精致 45° 编辑铅笔
        let q = p.to_diag45(pen_origin);
        let mut pen = sd_segment(q, Vec2::new(-2.8, -1.75), Vec2::new(3.8, -1.75));
        pen = pen.min(sd_segment(q, Vec2::new(-2.8, 1.75), Vec2::new(3.8, 1.75)));
        pen = pen.min(sd_segment(q, Vec2::new(3.8, -1.75), Vec2::new(3.8, 1.75)));
        pen = pen.min(sd_segment(q, Vec2::new(-2.8, -1.75), Vec2::new(-6.0, 0.0)));
        pen = pen.min(sd_segment(q, Vec2::new(-2.8, 1.75), Vec2::new(-6.0, 0.0)));

        frame.min(hill_clipped).min(sun).min(pen - hs_d)
    });
}

/// 图像编辑器：条带裁切图标（左右保留画幅 + 中央虚线裁切条带，直观对应抽条删减语义）。
pub(crate) fn draw_strip_cut_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
) {
    let hs = stroke_half(box_px, SW);
    let hs_d = stroke_half(box_px, SW_DETAIL);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        // 左右两侧保留区域边框
        let left_frame = sd_rounded_box(p, Vec2::new(6.5, 12.0), 2.3, 6.4, 1.4).abs() - hs_d;
        let right_frame = sd_rounded_box(p, Vec2::new(17.5, 12.0), 2.3, 6.4, 1.4).abs() - hs_d;
        // 中央垂直裁切虚线
        let mut dash = f32::INFINITY;
        for (y0, y1) in [(4.2, 6.8), (10.7, 13.3), (17.2, 19.8)] {
            dash = dash.min(sd_segment(p, Vec2::new(12.0, y0), Vec2::new(12.0, y1)));
        }
        left_frame.min(right_frame).min(dash - hs)
    });
}

/// 图像编辑器：框选裁剪图标（标准双 L 交叉裁剪框）。
pub(crate) fn draw_crop_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
) {
    let hs = stroke_half(box_px, SW);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        // 左竖 + 底横
        let mut d1 = sd_segment(p, Vec2::new(7.4, 4.0), Vec2::new(7.4, 16.6));
        d1 = d1.min(sd_segment(p, Vec2::new(7.4, 16.6), Vec2::new(20.0, 16.6)));
        // 顶横 + 右竖（在交点处留出极小视觉断口）
        let mut d2 = sd_segment(p, Vec2::new(4.0, 7.4), Vec2::new(5.1, 7.4));
        d2 = d2.min(sd_segment(p, Vec2::new(9.7, 7.4), Vec2::new(16.6, 7.4)));
        d2 = d2.min(sd_segment(p, Vec2::new(16.6, 7.4), Vec2::new(16.6, 14.3)));
        d2 = d2.min(sd_segment(p, Vec2::new(16.6, 18.9), Vec2::new(16.6, 20.0)));
        d1.min(d2) - hs
    });
}

/// 图像编辑器：重做图标（与撤销图标严格镜像对称）。
pub(crate) fn draw_redo_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
) {
    let hs = stroke_half(box_px, SW);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let tip = Vec2::new(19.2, 9.2);
        let mut d = sd_segment(p, tip, Vec2::new(9.8, 9.2));
        d = d.min(sd_segment(p, Vec2::new(15.2, 5.2), tip));
        d = d.min(sd_segment(p, Vec2::new(15.2, 13.2), tip));
        d = d.min(sd_arc(p, Vec2::new(9.8, 13.9), 4.7, FRAC_PI_2, PI));
        d = d.min(sd_segment(p, Vec2::new(9.8, 18.6), Vec2::new(15.8, 18.6)));
        d - hs
    });
}

/// 图像编辑器标题栏：最小化水平横杠图标。
pub(crate) fn draw_minimize_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
) {
    let hs = stroke_half(box_px, SW);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        sd_segment(p, Vec2::new(5.0, 12.0), Vec2::new(19.0, 12.0)) - hs
    });
}

/// 优先按目标尺寸渲染内嵌 SVG，系统不支持时回退 PNG；缓存像素避免反复初始化渲染器。
pub(crate) fn draw_app_icon(surface: &mut Surface<'_>, rect: PhysicalRect) {
    let dw = rect.width as i32;
    let dh = rect.height as i32;
    if dw <= 0 || dh <= 0 {
        return;
    }

    thread_local! {
        static SCALED_APP_ICONS: RefCell<Vec<(u32, u32, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
    }

    SCALED_APP_ICONS.with(|cache| {
        let mut list = cache.borrow_mut();
        let idx = if let Some(pos) = list
            .iter()
            .position(|(w, h, _)| *w == rect.width && *h == rect.height)
        {
            pos
        } else {
            let Some(scaled) = svg::rasterize(
                include_bytes!("../../../assets/icon.svg"),
                rect.width,
                rect.height,
            )
            .or_else(|| decode_and_scale_app_icon(rect.width, rect.height)) else {
                return;
            };
            if list.len() >= 4 {
                list.remove(0);
            }
            list.push((rect.width, rect.height, scaled));
            list.len() - 1
        };

        let (_, _, rgba) = &list[idx];
        for dy in 0..dh {
            let row = (dy as usize) * (dw as usize);
            for dx in 0..dw {
                let off = (row + dx as usize) * 4;
                let a = rgba[off + 3];
                if a == 0 {
                    continue;
                }
                let c = Rgba::new(rgba[off], rgba[off + 1], rgba[off + 2], a);
                surface.blend_pixel(rect.x + dx, rect.y + dy, c, 1.0);
            }
        }
    });
}

fn decode_and_scale_app_icon(target_w: u32, target_h: u32) -> Option<Vec<u8>> {
    const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon.png");
    let mut decoder = png::Decoder::new(Cursor::new(ICON_PNG));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let src_w = info.width;
    let src_h = info.height;
    if src_w == 0 || src_h == 0 || target_w == 0 || target_h == 0 {
        return None;
    }

    let rgba_owned: Vec<u8>;
    let rgba: &[u8] = match info.color_type {
        png::ColorType::Rgba => bytes,
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((src_w * src_h * 4) as usize);
            for px in bytes.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            rgba_owned = out;
            &rgba_owned
        }
        _ => return None,
    };

    // 使用预乘 Alpha 区域盒式下采样，将 256×256 系统应用图标无锯齿缩放至标题栏尺寸。
    let mut dst = vec![0u8; (target_w as usize) * (target_h as usize) * 4];
    let scale_x = src_w as f32 / target_w as f32;
    let scale_y = src_h as f32 / target_h as f32;
    for dy in 0..target_h {
        let sy0 = ((dy as f32 * scale_y).floor() as u32).min(src_h - 1);
        let sy1 = (((dy + 1) as f32 * scale_y).ceil() as u32).clamp(sy0 + 1, src_h);
        for dx in 0..target_w {
            let sx0 = ((dx as f32 * scale_x).floor() as u32).min(src_w - 1);
            let sx1 = (((dx + 1) as f32 * scale_x).ceil() as u32).clamp(sx0 + 1, src_w);
            let (mut sr, mut sg, mut sb, mut sa) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            let mut cnt = 0.0f32;
            for sy in sy0..sy1 {
                let row = (sy * src_w) as usize;
                for sx in sx0..sx1 {
                    let idx = (row + sx as usize) * 4;
                    let a = rgba[idx + 3] as f32 / 255.0;
                    sr += rgba[idx] as f32 * a;
                    sg += rgba[idx + 1] as f32 * a;
                    sb += rgba[idx + 2] as f32 * a;
                    sa += a;
                    cnt += 1.0;
                }
            }
            let avg_a = (sa / cnt).clamp(0.0, 1.0);
            if avg_a <= 0.002 {
                continue;
            }
            let inv_sa = 1.0 / sa.max(1e-6);
            let out_off = ((dy * target_w + dx) as usize) * 4;
            dst[out_off] = (sr * inv_sa).round().clamp(0.0, 255.0) as u8;
            dst[out_off + 1] = (sg * inv_sa).round().clamp(0.0, 255.0) as u8;
            dst[out_off + 2] = (sb * inv_sa).round().clamp(0.0, 255.0) as u8;
            dst[out_off + 3] = (avg_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    Some(dst)
}

/// 二维码识别图标（三个标准定位框 + 右下数据模块，单次 SDF 抗锯齿光栅化）。
pub(crate) fn draw_qr_icon(surface: &mut Surface<'_>, cx: f32, cy: f32, box_px: f32, color: Rgba) {
    let hs = stroke_half(box_px, SW_DETAIL);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let mut d = f32::INFINITY;
        for &(fx, fy) in &[(7.2f32, 7.2f32), (16.8, 7.2), (7.2, 16.8)] {
            let c = Vec2::new(fx, fy);
            d = d.min(sd_rounded_box(p, c, 3.0, 3.0, 0.7).abs() - hs);
            d = d.min(sd_rounded_box(p, c, 0.95, 0.95, 0.2));
        }
        // 右下数据模块
        for &(mx, my) in &[(14.4f32, 14.4f32), (18.6, 14.4), (18.6, 18.6), (14.4, 18.6)] {
            d = d.min(sd_rounded_box(p, Vec2::new(mx, my), 1.15, 1.15, 0.25));
        }
        d
    });
}

/// 外部链接跳转图标（左下圆角框 + 右上角斜向箭头，供二维码菜单「打开链接」使用）。
pub(crate) fn draw_external_link_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
) {
    let hs = stroke_half(box_px, SW_DETAIL);
    rasterize_sdf(surface, cx, cy, box_px, color, |p| {
        let mut d = f32::INFINITY;
        // 开放圆角方框（左下主体，右上留开口给箭头）
        let r = 2.2;
        d = d.min(sd_segment(p, Vec2::new(11.6, 6.2), Vec2::new(7.4, 6.2)));
        d = d.min(sd_arc(p, Vec2::new(7.4, 8.4), r, PI, FRAC_PI_2));
        d = d.min(sd_segment(p, Vec2::new(5.2, 8.4), Vec2::new(5.2, 16.6)));
        d = d.min(sd_arc(p, Vec2::new(7.4, 16.6), r, FRAC_PI_2, FRAC_PI_2));
        d = d.min(sd_segment(p, Vec2::new(7.4, 18.8), Vec2::new(15.6, 18.8)));
        d = d.min(sd_arc(p, Vec2::new(15.6, 16.6), r, 0.0, FRAC_PI_2));
        d = d.min(sd_segment(p, Vec2::new(17.8, 16.6), Vec2::new(17.8, 12.4)));
        // 右上角斜向箭头与箭翼
        d = d.min(sd_segment(p, Vec2::new(11.2, 12.8), Vec2::new(18.6, 5.4)));
        d = d.min(sd_segment(p, Vec2::new(13.6, 5.4), Vec2::new(18.6, 5.4)));
        d = d.min(sd_segment(p, Vec2::new(18.6, 5.4), Vec2::new(18.6, 10.4)));
        d - hs
    });
}

/// 绘制随应用打包的官方 Primer Octicons GitHub 标记。
pub(crate) fn draw_github_icon(
    surface: &mut Surface<'_>,
    cx: f32,
    cy: f32,
    box_px: f32,
    color: Rgba,
) {
    let size = box_px.round().max(1.0) as i32;
    let left = (cx - size as f32 * 0.5).round() as i32;
    let top = (cy - size as f32 * 0.5).round() as i32;
    const ICON_SVG: &str = include_str!("../../../assets/github-mark.svg");

    thread_local! {
        static GITHUB_ICON_MASK: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
    }

    GITHUB_ICON_MASK.with(|cache| {
        if cache.borrow().is_none() {
            if let Some(mask) = rasterize_github_svg(ICON_SVG) {
                *cache.borrow_mut() = Some(mask);
            }
        }

        let cached_mask = cache.borrow();
        let Some(mask) = cached_mask.as_ref() else {
            return;
        };
        for y in 0..size {
            for x in 0..size {
                let sx = (((x as f32 + 0.5) / size as f32) * 64.0 - 0.5).clamp(0.0, 63.0);
                let sy = (((y as f32 + 0.5) / size as f32) * 64.0 - 0.5).clamp(0.0, 63.0);
                let x0 = sx.floor() as usize;
                let y0 = sy.floor() as usize;
                let x1 = (x0 + 1).min(63);
                let y1 = (y0 + 1).min(63);
                let tx = sx - x0 as f32;
                let ty = sy - y0 as f32;
                let a00 = mask[y0 * 64 + x0] as f32;
                let a10 = mask[y0 * 64 + x1] as f32;
                let a01 = mask[y1 * 64 + x0] as f32;
                let a11 = mask[y1 * 64 + x1] as f32;
                let alpha = ((a00 * (1.0 - tx) + a10 * tx) * (1.0 - ty)
                    + (a01 * (1.0 - tx) + a11 * tx) * ty)
                    .round() as u8;
                if alpha == 0 {
                    continue;
                }
                let tinted = Rgba::new(
                    color.r,
                    color.g,
                    color.b,
                    ((color.a as u16 * alpha as u16) / 255) as u8,
                );
                surface.blend_pixel(left + x, top + y, tinted, 1.0);
            }
        }
    });
}

/// 读取并栅格化项目内官方 GitHub SVG 的单条 cubic Bézier 填充路径。
fn rasterize_github_svg(svg: &str) -> Option<Vec<u8>> {
    const SIZE: usize = 64;
    const SAMPLES: usize = 4;
    let path_start = svg.find("<path")?;
    let data_start = svg[path_start..].find("d=\"")? + path_start + 3;
    let data_end = svg[data_start..].find('"')? + data_start;
    let outline = parse_simple_svg_path(&svg[data_start..data_end])?;
    if outline.len() < 3 {
        return None;
    }

    let mut mask = vec![0u8; SIZE * SIZE];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut covered = 0u16;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = (x as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * 16.0 / SIZE as f32;
                    let py = (y as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * 16.0 / SIZE as f32;
                    if point_in_svg_outline(px, py, &outline) {
                        covered += 1;
                    }
                }
            }
            mask[y * SIZE + x] = (covered * 255 / (SAMPLES * SAMPLES) as u16) as u8;
        }
    }
    Some(mask)
}

/// 解析 Octicons 图标使用的 M/m、C/c、Z/z 路径命令并离散化曲线。
fn parse_simple_svg_path(data: &str) -> Option<Vec<(f32, f32)>> {
    let bytes = data.as_bytes();
    let mut index = 0;
    let mut command = b' ';
    let mut current = (0.0, 0.0);
    let mut start = (0.0, 0.0);
    let mut points = Vec::new();

    while skip_svg_separators(bytes, &mut index) {
        if bytes[index].is_ascii_alphabetic() {
            command = bytes[index];
            index += 1;
        }
        match command {
            b'M' | b'm' => {
                let relative = command == b'm';
                let x = read_svg_number(bytes, &mut index)?;
                let y = read_svg_number(bytes, &mut index)?;
                current = if relative {
                    (current.0 + x, current.1 + y)
                } else {
                    (x, y)
                };
                start = current;
                points.push(current);
                command = if relative { b'l' } else { b'L' };
                while has_svg_number(bytes, &mut index) {
                    let x = read_svg_number(bytes, &mut index)?;
                    let y = read_svg_number(bytes, &mut index)?;
                    current = if command == b'l' {
                        (current.0 + x, current.1 + y)
                    } else {
                        (x, y)
                    };
                    points.push(current);
                }
            }
            b'C' | b'c' => {
                let relative = command == b'c';
                while has_svg_number(bytes, &mut index) {
                    let mut values = [0.0f32; 6];
                    for value in &mut values {
                        *value = read_svg_number(bytes, &mut index)?;
                    }
                    let base = current;
                    let (c1, c2, end) = if relative {
                        (
                            (base.0 + values[0], base.1 + values[1]),
                            (base.0 + values[2], base.1 + values[3]),
                            (base.0 + values[4], base.1 + values[5]),
                        )
                    } else {
                        (
                            (values[0], values[1]),
                            (values[2], values[3]),
                            (values[4], values[5]),
                        )
                    };
                    for step in 1..=12 {
                        let t = step as f32 / 12.0;
                        let u = 1.0 - t;
                        points.push((
                            u.powi(3) * base.0
                                + 3.0 * u.powi(2) * t * c1.0
                                + 3.0 * u * t.powi(2) * c2.0
                                + t.powi(3) * end.0,
                            u.powi(3) * base.1
                                + 3.0 * u.powi(2) * t * c1.1
                                + 3.0 * u * t.powi(2) * c2.1
                                + t.powi(3) * end.1,
                        ));
                    }
                    current = end;
                }
            }
            b'S' | b's' => {
                let relative = command == b's';
                while has_svg_number(bytes, &mut index) {
                    let mut values = [0.0f32; 4];
                    for value in &mut values {
                        *value = read_svg_number(bytes, &mut index)?;
                    }
                    let base = current;
                    let (c2, end) = if relative {
                        (
                            (base.0 + values[0], base.1 + values[1]),
                            (base.0 + values[2], base.1 + values[3]),
                        )
                    } else {
                        ((values[0], values[1]), (values[2], values[3]))
                    };
                    for step in 1..=12 {
                        let t = step as f32 / 12.0;
                        let u = 1.0 - t;
                        points.push((
                            (u.powi(3) + 3.0 * u * u * t) * base.0
                                + 3.0 * u * t * t * c2.0
                                + t.powi(3) * end.0,
                            (u.powi(3) + 3.0 * u * u * t) * base.1
                                + 3.0 * u * t * t * c2.1
                                + t.powi(3) * end.1,
                        ));
                    }
                    current = end;
                }
            }
            b'V' | b'v' => {
                let relative = command == b'v';
                while has_svg_number(bytes, &mut index) {
                    let y = read_svg_number(bytes, &mut index)?;
                    current.1 = if relative { current.1 + y } else { y };
                    points.push(current);
                }
            }
            b'H' | b'h' => {
                let relative = command == b'h';
                while has_svg_number(bytes, &mut index) {
                    let x = read_svg_number(bytes, &mut index)?;
                    current.0 = if relative { current.0 + x } else { x };
                    points.push(current);
                }
            }
            b'A' | b'a' => {
                let relative = command == b'a';
                while has_svg_number(bytes, &mut index) {
                    let rx = read_svg_number(bytes, &mut index)?.abs();
                    let ry = read_svg_number(bytes, &mut index)?.abs();
                    let rotation = read_svg_number(bytes, &mut index)?.to_radians();
                    let large_arc = read_svg_number(bytes, &mut index)? != 0.0;
                    let sweep = read_svg_number(bytes, &mut index)? != 0.0;
                    let x = read_svg_number(bytes, &mut index)?;
                    let y = read_svg_number(bytes, &mut index)?;
                    let end = if relative {
                        (current.0 + x, current.1 + y)
                    } else {
                        (x, y)
                    };
                    append_svg_arc(
                        &mut points,
                        current,
                        end,
                        rx,
                        ry,
                        rotation,
                        large_arc,
                        sweep,
                    );
                    current = end;
                }
            }
            b'Z' | b'z' => {
                points.push(start);
                current = start;
            }
            _ => panic!("unsupported SVG path command {:?}", command as char),
        }
    }
    Some(points)
}

/// 将 SVG 椭圆弧转为折线，供轻量填充光栅器使用。
#[allow(clippy::too_many_arguments)]
fn append_svg_arc(
    points: &mut Vec<(f32, f32)>,
    start: (f32, f32),
    end: (f32, f32),
    mut rx: f32,
    mut ry: f32,
    rotation: f32,
    large_arc: bool,
    sweep: bool,
) {
    if start == end {
        return;
    }
    if rx == 0.0 || ry == 0.0 {
        points.push(end);
        return;
    }
    let (sin_phi, cos_phi) = rotation.sin_cos();
    let dx = (start.0 - end.0) * 0.5;
    let dy = (start.1 - end.1) * 0.5;
    let xp = cos_phi * dx + sin_phi * dy;
    let yp = -sin_phi * dx + cos_phi * dy;
    let scale = (xp * xp / (rx * rx) + yp * yp / (ry * ry)).sqrt();
    if scale > 1.0 {
        rx *= scale;
        ry *= scale;
    }
    let numerator = (rx * rx * ry * ry - rx * rx * yp * yp - ry * ry * xp * xp).max(0.0);
    let denominator = (rx * rx * yp * yp + ry * ry * xp * xp).max(1e-8);
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let factor = sign * (numerator / denominator).sqrt();
    let cxp = factor * rx * yp / ry;
    let cyp = factor * -ry * xp / rx;
    let cx = cos_phi * cxp - sin_phi * cyp + (start.0 + end.0) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (start.1 + end.1) * 0.5;
    let angle = |ux: f32, uy: f32, vx: f32, vy: f32| (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    let ux = (xp - cxp) / rx;
    let uy = (yp - cyp) / ry;
    let vx = (-xp - cxp) / rx;
    let vy = (-yp - cyp) / ry;
    let theta = angle(1.0, 0.0, ux, uy);
    let mut delta = angle(ux, uy, vx, vy);
    if !sweep && delta > 0.0 {
        delta -= 2.0 * PI;
    }
    if sweep && delta < 0.0 {
        delta += 2.0 * PI;
    }
    let steps = (delta.abs() * rx.max(ry) / 0.35).ceil().clamp(4.0, 48.0) as usize;
    for step in 1..=steps {
        let a = theta + delta * step as f32 / steps as f32;
        points.push((
            cx + cos_phi * rx * a.cos() - sin_phi * ry * a.sin(),
            cy + sin_phi * rx * a.cos() + cos_phi * ry * a.sin(),
        ));
    }
}

fn skip_svg_separators(bytes: &[u8], index: &mut usize) -> bool {
    while *index < bytes.len() && (bytes[*index].is_ascii_whitespace() || bytes[*index] == b',') {
        *index += 1;
    }
    *index < bytes.len()
}

fn has_svg_number(bytes: &[u8], index: &mut usize) -> bool {
    if !skip_svg_separators(bytes, index) {
        return false;
    }
    !bytes[*index].is_ascii_alphabetic()
}

fn read_svg_number(bytes: &[u8], index: &mut usize) -> Option<f32> {
    if !skip_svg_separators(bytes, index) {
        return None;
    }
    let start = *index;
    if matches!(bytes[*index], b'+' | b'-') {
        *index += 1;
    }
    let mut has_decimal = false;
    while *index < bytes.len() {
        let byte = bytes[*index];
        if byte.is_ascii_digit() {
            *index += 1;
        } else if byte == b'.' && !has_decimal {
            has_decimal = true;
            *index += 1;
        } else {
            break;
        }
    }
    std::str::from_utf8(&bytes[start..*index])
        .ok()?
        .parse()
        .ok()
}

fn point_in_svg_outline(x: f32, y: f32, points: &[(f32, f32)]) -> bool {
    let mut inside = false;
    for index in 0..points.len() {
        let (x1, y1) = points[index];
        let (x2, y2) = points[(index + 1) % points.len()];
        if (y1 > y) != (y2 > y) && x < (x2 - x1) * (y - y1) / (y2 - y1) + x1 {
            inside = !inside;
        }
    }
    inside
}

/// 实心抗锯齿三角形（供二级样式条实心箭头/锥形箭头预览使用）。
pub(crate) fn fill_triangle_aa(
    surface: &mut Surface<'_>,
    a: (f32, f32),
    b: (f32, f32),
    c: (f32, f32),
    round: f32,
    color: Rgba,
) {
    let va = Vec2::new(a.0, a.1);
    let vb = Vec2::new(b.0, b.1);
    let vc = Vec2::new(c.0, c.1);
    let pad = round + 1.5;
    let x0 = (a.0.min(b.0).min(c.0) - pad).floor().max(0.0) as i32;
    let y0 = (a.1.min(b.1).min(c.1) - pad).floor().max(0.0) as i32;
    let x1 = (a.0.max(b.0).max(c.0) + pad)
        .ceil()
        .min(surface.width() as f32) as i32;
    let y1 = (a.1.max(b.1).max(c.1) + pad)
        .ceil()
        .min(surface.height() as f32) as i32;
    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        for px in x0..x1 {
            let fx = px as f32 + 0.5;
            let d = sd_triangle_filled(Vec2::new(fx, fy), va, vb, vc) - round;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                surface.blend_pixel(px, py, color, cov);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ACCENT, DANGER, TOOLBAR_HOVER, TOOLBAR_ICON, WHITE};

    #[test]
    fn all_toolbar_icons_render_visible_pixels_and_centered_balance() {
        for &action in &ToolbarAction::ALL {
            let mut buf = vec![0u8; 48 * 48 * 4];
            let mut surface = Surface::new(48, 48, &mut buf);
            surface.fill_rect(0, 0, 48, 48, WHITE);
            draw_toolbar_icon(&mut surface, action, 24.0, 24.0, 1.24, TOOLBAR_ICON);

            let mut count = 0usize;
            let mut min_x = 48usize;
            let mut max_x = 0usize;
            let mut min_y = 48usize;
            let mut max_y = 0usize;
            for y in 0..48 {
                for x in 0..48 {
                    let idx = (y * 48 + x) * 4;
                    if buf[idx] < 245 || buf[idx + 1] < 245 || buf[idx + 2] < 245 {
                        count += 1;
                        min_x = min_x.min(x);
                        max_x = max_x.max(x);
                        min_y = min_y.min(y);
                        max_y = max_y.max(y);
                    }
                }
            }
            assert!(count > 30, "{action:?} rendered too few pixels: {count}");
            let w = max_x - min_x + 1;
            let h = max_y - min_y + 1;
            assert!(
                (14..=24).contains(&w) && (12..=24).contains(&h),
                "{action:?} optical bbox out of unified range: {w}x{h} ({min_x}..={max_x}, {min_y}..={max_y})"
            );
        }
    }

    #[test]
    fn copy_icon_stays_transparent_on_hover_background() {
        let mut buf = vec![0u8; 48 * 48 * 4];
        let mut surface = Surface::new(48, 48, &mut buf);
        surface.fill_rect(0, 0, 48, 48, TOOLBAR_HOVER);
        draw_toolbar_icon(
            &mut surface,
            ToolbarAction::Copy,
            24.0,
            24.0,
            1.24,
            TOOLBAR_ICON,
        );
        // 前卡片内部中心 (26, 26) 必须保持 TOOLBAR_HOVER，而不能被硬编码白底污染。
        let idx = (26 * 48 + 26) * 4;
        assert_eq!(
            [buf[idx + 2], buf[idx + 1], buf[idx]],
            [TOOLBAR_HOVER.r, TOOLBAR_HOVER.g, TOOLBAR_HOVER.b]
        );
    }

    #[test]
    fn official_github_svg_renders_with_transparency() {
        let svg = include_str!("../../../assets/github-mark.svg");
        let path_start = svg.find("<path").unwrap();
        let data_start = svg[path_start..].find("d=\"").unwrap() + path_start + 3;
        let data_end = svg[data_start..].find('"').unwrap() + data_start;
        assert!(parse_simple_svg_path(&svg[data_start..data_end]).is_some());
        let mut buf = vec![0u8; 48 * 48 * 4];
        let mut surface = Surface::new(48, 48, &mut buf);
        surface.fill_rect(0, 0, 48, 48, TOOLBAR_HOVER);
        draw_github_icon(&mut surface, 24.0, 24.0, 20.0, TOOLBAR_ICON);

        let changed = buf
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| {
                px[0] != TOOLBAR_HOVER.b || px[1] != TOOLBAR_HOVER.g || px[2] != TOOLBAR_HOVER.r
            })
            .count();
        assert!(
            changed > 30,
            "official GitHub icon rendered too few pixels: {changed}"
        );

        let center = (24 * 48 + 24) * 4;
        assert_eq!(
            [buf[center + 2], buf[center + 1], buf[center]],
            [TOOLBAR_HOVER.r, TOOLBAR_HOVER.g, TOOLBAR_HOVER.b]
        );
    }

    #[test]
    fn secondary_and_settings_icons_render_cleanly() {
        type IconDrawFn = fn(&mut Surface<'_>);
        let mut buf = vec![0u8; 48 * 48 * 4];
        let draw_fns: &[(&str, IconDrawFn)] = &[
            ("eye_open", |s| {
                draw_eye_icon(s, 24.0, 24.0, 1.5, true, ACCENT)
            }),
            ("eye_closed", |s| {
                draw_eye_icon(s, 24.0, 24.0, 1.5, false, TOOLBAR_ICON)
            }),
            ("settings_annotation", |s| {
                draw_settings_icon(
                    s,
                    SettingsIconKind::Annotation,
                    24.0,
                    24.0,
                    1.5,
                    TOOLBAR_ICON,
                )
            }),
            ("settings_config_migration", |s| {
                draw_settings_icon(
                    s,
                    SettingsIconKind::ConfigMigration,
                    24.0,
                    24.0,
                    1.5,
                    TOOLBAR_ICON,
                )
            }),
            ("folder", |s| {
                draw_folder_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("file", |s| draw_file_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)),
            ("polyline", |s| {
                draw_toolbar_icon(
                    s,
                    ToolbarAction::Tool(ToolKind::Polyline),
                    24.0,
                    24.0,
                    1.24,
                    TOOLBAR_ICON,
                )
            }),
            ("watermark", |s| {
                draw_toolbar_icon(
                    s,
                    ToolbarAction::Tool(ToolKind::Watermark),
                    24.0,
                    24.0,
                    1.24,
                    TOOLBAR_ICON,
                )
            }),
            ("opacity", |s| {
                draw_opacity_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("spacing", |s| {
                draw_spacing_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("shape_rect", |s| {
                draw_shape_rect_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("shape_ellipse", |s| {
                draw_shape_ellipse_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("corner_radius", |s| {
                draw_corner_radius_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("thickness", |s| {
                draw_thickness_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("text_bold", |s| {
                draw_text_bold_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("text_italic", |s| {
                draw_text_italic_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("text_outline", |s| {
                draw_text_outline_icon(s, 24.0, 24.0, 1.5, ACCENT)
            }),
            ("mode_rect", |s| {
                draw_mode_rect_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("mode_brush", |s| {
                draw_mode_brush_icon(s, 24.0, 24.0, 1.5, ACCENT)
            }),
            ("vertical_resize", |s| {
                draw_vertical_resize_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("horizontal_resize", |s| {
                draw_horizontal_resize_icon(s, 24.0, 24.0, 1.5, TOOLBAR_ICON)
            }),
            ("autoscroll_v", |s| {
                draw_autoscroll_icon(s, 24.0, 24.0, 1.24, false, None, TOOLBAR_ICON)
            }),
            ("autoscroll_h", |s| {
                draw_autoscroll_icon(s, 24.0, 24.0, 1.24, true, Some(0.25), ACCENT)
            }),
            ("audio_on", |s| {
                draw_audio_icon(s, 24.0, 24.0, 1.24, true, ACCENT)
            }),
            ("audio_off", |s| {
                draw_audio_icon(s, 24.0, 24.0, 1.24, false, TOOLBAR_ICON)
            }),
            ("record_toggle", |s| {
                draw_record_toggle_icon(s, 24.0, 24.0, 1.24, false, DANGER)
            }),
            ("pause_toggle", |s| {
                draw_pause_toggle_icon(s, 24.0, 24.0, 1.24, true, ACCENT)
            }),
            ("image_edit", |s| {
                draw_image_edit_icon(s, 24.0, 24.0, 1.24, TOOLBAR_ICON)
            }),
            ("strip_cut", |s| {
                draw_strip_cut_icon(s, 24.0, 24.0, 22.0, TOOLBAR_ICON)
            }),
            ("crop", |s| {
                draw_crop_icon(s, 24.0, 24.0, 22.0, TOOLBAR_ICON)
            }),
            ("redo", |s| {
                draw_redo_icon(s, 24.0, 24.0, 22.0, TOOLBAR_ICON)
            }),
            ("minimize", |s| {
                draw_minimize_icon(s, 24.0, 24.0, 22.0, TOOLBAR_ICON)
            }),
            ("app_icon", |s| {
                draw_app_icon(s, PhysicalRect::new(13, 13, 22, 22))
            }),
            ("qr", |s| draw_qr_icon(s, 24.0, 24.0, 22.0, ACCENT)),
            ("external_link", |s| {
                draw_external_link_icon(s, 24.0, 24.0, 20.0, ACCENT)
            }),
        ];

        for (name, draw_fn) in draw_fns {
            buf.fill(255);
            let mut surface = Surface::new(48, 48, &mut buf);
            draw_fn(&mut surface);
            let painted = buf
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[0] < 245 || px[1] < 245 || px[2] < 245)
                .count();
            assert!(
                painted > 25,
                "icon {name} rendered too few pixels: {painted}"
            );
        }
    }
}
