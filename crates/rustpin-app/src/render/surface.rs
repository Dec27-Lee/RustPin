//! 32 位 BGRA 软件像素画布与抗锯齿 SDF 绘图原语。
//!
//! 提供矩形、圆角矩形（四角局部 SDF + 平直段整行填充）、空心圆角描边（跳过内部像素）、
//! 3 层轻量柔和投影、抗锯齿圆/圆环/彩虹描边以及胶囊线段等基础渲染能力。

use rustpin_core::{PhysicalRect, Rgba};
pub(crate) struct Surface<'a> {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) bgra: &'a mut [u8],
}

impl<'a> Surface<'a> {
    pub(crate) fn new(width: usize, height: usize, bgra: &'a mut [u8]) -> Self {
        Self {
            width,
            height,
            bgra,
        }
    }

    #[inline]
    pub(crate) fn width(&self) -> usize {
        self.width
    }

    #[inline]
    pub(crate) fn height(&self) -> usize {
        self.height
    }

    #[inline]
    pub(crate) fn pixels_mut(&mut self) -> &mut [u8] {
        self.bgra
    }

    #[inline]
    pub(crate) fn blend_pixel(&mut self, x: i32, y: i32, c: Rgba, alpha_scale: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let a = ((c.a as f32) * alpha_scale).round().clamp(0.0, 255.0) as u32;
        if a == 0 {
            return;
        }
        let idx = (y as usize * self.width + x as usize) * 4;
        if a == 255 {
            self.bgra[idx] = c.b;
            self.bgra[idx + 1] = c.g;
            self.bgra[idx + 2] = c.r;
            self.bgra[idx + 3] = 255;
        } else {
            let inv = 255 - a;
            self.bgra[idx] = ((c.b as u32 * a + self.bgra[idx] as u32 * inv + 127) / 255) as u8;
            self.bgra[idx + 1] =
                ((c.g as u32 * a + self.bgra[idx + 1] as u32 * inv + 127) / 255) as u8;
            self.bgra[idx + 2] =
                ((c.r as u32 * a + self.bgra[idx + 2] as u32 * inv + 127) / 255) as u8;
            self.bgra[idx + 3] = 255;
        }
    }

    pub(crate) fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgba) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(self.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        if c.a == 255 {
            for py in y0..y1 {
                let row_start = (py as usize * self.width + x0 as usize) * 4;
                let row = &mut self.bgra[row_start..row_start + (x1 - x0) as usize * 4];
                for px in row.as_chunks_mut::<4>().0 {
                    *px = [c.b, c.g, c.r, 255];
                }
            }
        } else {
            let a = c.a as u32;
            let inv = 255 - a;
            for py in y0..y1 {
                let row_start = (py as usize * self.width + x0 as usize) * 4;
                let row = &mut self.bgra[row_start..row_start + (x1 - x0) as usize * 4];
                for px in row.as_chunks_mut::<4>().0 {
                    px[0] = ((c.b as u32 * a + px[0] as u32 * inv + 127) / 255) as u8;
                    px[1] = ((c.g as u32 * a + px[1] as u32 * inv + 127) / 255) as u8;
                    px[2] = ((c.r as u32 * a + px[2] as u32 * inv + 127) / 255) as u8;
                    px[3] = 255;
                }
            }
        }
    }

    pub(super) fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, thickness: i32, c: Rgba) {
        self.fill_rect(x, y, w, thickness, c);
        self.fill_rect(x, y + h - thickness, w, thickness, c);
        self.fill_rect(x, y + thickness, thickness, (h - thickness * 2).max(0), c);
        self.fill_rect(
            x + w - thickness,
            y + thickness,
            thickness,
            (h - thickness * 2).max(0),
            c,
        );
    }

    /// 仅在四个圆角正方形区域计算 SDF，中间与上下平直段直接走整行填充，兼顾抗锯齿与高帧率。
    pub(crate) fn fill_rounded_rect(&mut self, r: PhysicalRect, radius: f32, c: Rgba) {
        let corner = (radius.ceil() as i32)
            .min(r.width as i32 / 2)
            .min(r.height as i32 / 2);
        if corner <= 0 {
            self.fill_rect(r.x, r.y, r.width as i32, r.height as i32, c);
            return;
        }

        let mid_h = r.height as i32 - corner * 2;
        if mid_h > 0 {
            self.fill_rect(r.x, r.y + corner, r.width as i32, mid_h, c);
        }

        let cx = r.x as f32 + r.width as f32 * 0.5;
        let cy = r.y as f32 + r.height as f32 * 0.5;
        let hx = r.width as f32 * 0.5 - radius;
        let hy = r.height as f32 * 0.5 - radius;
        let mid_w = r.width as i32 - corner * 2;
        let split_horizontal = radius >= 0.5 && mid_w > 0;

        for band in [r.y..r.y + corner, r.bottom() - corner..r.bottom()] {
            let y0 = band.start.max(0);
            let y1 = band.end.min(self.height as i32);
            if y1 <= y0 {
                continue;
            }
            if split_horizontal {
                self.fill_rect(r.x + corner, y0, mid_w, y1 - y0, c);
                let lx0 = r.x.max(0);
                let lx1 = (r.x + corner).min(self.width as i32);
                let rx0 = (r.right() - corner).max(0);
                let rx1 = r.right().min(self.width as i32);
                for py in y0..y1 {
                    let dy = (py as f32 + 0.5 - cy).abs() - hy;
                    for px in lx0..lx1 {
                        let dx = (px as f32 + 0.5 - cx).abs() - hx;
                        let cov = (0.5 - sd_rounded_box(dx, dy, radius)).clamp(0.0, 1.0);
                        if cov > 0.0 {
                            self.blend_pixel(px, py, c, cov);
                        }
                    }
                    for px in rx0..rx1 {
                        let dx = (px as f32 + 0.5 - cx).abs() - hx;
                        let cov = (0.5 - sd_rounded_box(dx, dy, radius)).clamp(0.0, 1.0);
                        if cov > 0.0 {
                            self.blend_pixel(px, py, c, cov);
                        }
                    }
                }
            } else {
                let x0 = r.x.max(0);
                let x1 = r.right().min(self.width as i32);
                for py in y0..y1 {
                    let dy = (py as f32 + 0.5 - cy).abs() - hy;
                    for px in x0..x1 {
                        let dx = (px as f32 + 0.5 - cx).abs() - hx;
                        let cov = (0.5 - sd_rounded_box(dx, dy, radius)).clamp(0.0, 1.0);
                        if cov > 0.0 {
                            self.blend_pixel(px, py, c, cov);
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn stroke_rounded_rect(
        &mut self,
        r: PhysicalRect,
        radius: f32,
        thickness: f32,
        c: Rgba,
    ) {
        let x0 = (r.x - 1).max(0);
        let y0 = (r.y - 1).max(0);
        let x1 = (r.right() + 1).min(self.width as i32);
        let y1 = (r.bottom() + 1).min(self.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let cx = r.x as f32 + r.width as f32 * 0.5;
        let cy = r.y as f32 + r.height as f32 * 0.5;
        let hx = r.width as f32 * 0.5 - radius;
        let hy = r.height as f32 * 0.5 - radius;
        let stroke_inset = (thickness + 2.0).ceil() as i32;
        let corner_inset = (radius.ceil() as i32).max(stroke_inset);

        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - hy;
            let in_top_or_bottom_edge = py < r.y + stroke_inset || py >= r.bottom() - stroke_inset;
            if in_top_or_bottom_edge {
                for px in x0..x1 {
                    let dx = (px as f32 + 0.5 - cx).abs() - hx;
                    let dist = sd_rounded_box(dx, dy, radius);
                    let outer = (0.5 - dist).clamp(0.0, 1.0);
                    let inner = (0.5 - (dist + thickness)).clamp(0.0, 1.0);
                    let cov = (outer - inner).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_pixel(px, py, c, cov);
                    }
                }
            } else {
                let side = if py < r.y + corner_inset || py >= r.bottom() - corner_inset {
                    corner_inset
                } else {
                    stroke_inset
                };
                let left_end = (r.x + side).min(x1);
                let right_start = (r.right() - side).max(left_end);
                for px in x0..left_end {
                    let dx = (px as f32 + 0.5 - cx).abs() - hx;
                    let dist = sd_rounded_box(dx, dy, radius);
                    let outer = (0.5 - dist).clamp(0.0, 1.0);
                    let inner = (0.5 - (dist + thickness)).clamp(0.0, 1.0);
                    let cov = (outer - inner).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_pixel(px, py, c, cov);
                    }
                }
                for px in right_start..x1 {
                    let dx = (px as f32 + 0.5 - cx).abs() - hx;
                    let dist = sd_rounded_box(dx, dy, radius);
                    let outer = (0.5 - dist).clamp(0.0, 1.0);
                    let inner = (0.5 - (dist + thickness)).clamp(0.0, 1.0);
                    let cov = (outer - inner).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_pixel(px, py, c, cov);
                    }
                }
            }
        }
    }

    /// 3 层轻量叠加投影，替代逐像素 sqrt 模糊以保持 120fps 流畅度。
    pub(crate) fn draw_soft_shadow(&mut self, r: PhysicalRect, radius: f32, offset_y: i32) {
        for (expand, alpha) in [(6, 16u8), (3, 24u8), (1, 34u8)] {
            let sr = PhysicalRect::new(
                r.x - expand,
                r.y + offset_y - expand / 2,
                (r.width as i32 + expand * 2).max(0) as u32,
                (r.height as i32 + expand * 2).max(0) as u32,
            );
            self.fill_rounded_rect(sr, radius + expand as f32 * 0.5, Rgba::new(0, 0, 0, alpha));
        }
    }

    pub(crate) fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, c: Rgba) {
        let x0 = (cx - radius - 1.0).floor().max(0.0) as i32;
        let y0 = (cy - radius - 1.0).floor().max(0.0) as i32;
        let x1 = (cx + radius + 1.0).ceil().min(self.width as f32) as i32;
        let y1 = (cy + radius + 1.0).ceil().min(self.height as f32) as i32;

        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let cov = (0.5 - ((dx * dx + dy * dy).sqrt() - radius)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, c, cov);
                }
            }
        }
    }

    pub(super) fn stroke_rainbow_rounded_rect(
        &mut self,
        rect: PhysicalRect,
        radius: f32,
        thickness: f32,
    ) {
        let rw = rect.width as f32;
        let rh = rect.height as f32;
        let r = radius.min(rw * 0.5).min(rh * 0.5);
        let half_w = rw * 0.5;
        let half_h = rh * 0.5;
        let cx = rect.x as f32 + half_w;
        let cy = rect.y as f32 + half_h;
        let x0 = (rect.x - 1).max(0);
        let y0 = (rect.y - 1).max(0);
        let x1 = (rect.right() + 1).min(self.width as i32);
        let y1 = (rect.bottom() + 1).min(self.height as i32);

        for py in y0..y1 {
            for px in x0..x1 {
                let fx = px as f32 + 0.5 - cx;
                let fy = py as f32 + 0.5 - cy;
                let d = sd_rounded_box(fx.abs() - (half_w - r), fy.abs() - (half_h - r), r);
                let cov = (0.5 - d).clamp(0.0, 1.0) * (d + thickness + 0.5).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let angle = fy.atan2(fx);
                    let hue = (angle / std::f32::consts::TAU + 1.0) % 1.0;
                    self.blend_pixel(px, py, hsv_to_rgba(hue, 0.85, 0.96), cov);
                }
            }
        }
    }

    pub(crate) fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, thickness: f32, c: Rgba) {
        let x0 = (cx - radius - 1.0).floor().max(0.0) as i32;
        let y0 = (cy - radius - 1.0).floor().max(0.0) as i32;
        let x1 = (cx + radius + 1.0).ceil().min(self.width as f32) as i32;
        let y1 = (cy + radius + 1.0).ceil().min(self.height as f32) as i32;

        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dist = (dx * dx + dy * dy).sqrt() - radius;
                let outer = (0.5 - dist).clamp(0.0, 1.0);
                let inner = (0.5 - (dist + thickness)).clamp(0.0, 1.0);
                let cov = (outer - inner).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, c, cov);
                }
            }
        }
    }

    pub(crate) fn draw_line_aa(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Rgba) {
        let half = width * 0.5;
        let pad = half + 1.5;
        let min_x = x0.min(x1).floor() as i32 - pad.ceil() as i32;
        let max_x = x0.max(x1).ceil() as i32 + pad.ceil() as i32;
        let min_y = y0.min(y1).floor() as i32 - pad.ceil() as i32;
        let max_y = y0.max(y1).ceil() as i32 + pad.ceil() as i32;

        let vx = x1 - x0;
        let vy = y1 - y0;
        let len_sq = (vx * vx + vy * vy).max(1e-6);

        for py in min_y.max(0)..=max_y.min(self.height as i32 - 1) {
            let fy = py as f32 + 0.5;
            for px in min_x.max(0)..=max_x.min(self.width as i32 - 1) {
                let fx = px as f32 + 0.5;
                let t = (((fx - x0) * vx + (fy - y0) * vy) / len_sq).clamp(0.0, 1.0);
                let dx = fx - (x0 + t * vx);
                let dy = fy - (y0 + t * vy);
                let dist = (dx * dx + dy * dy).sqrt() - half;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, c, cov);
                }
            }
        }
    }
}

fn hsv_to_rgba(h: f32, s: f32, v: f32) -> Rgba {
    let h6 = (h * 6.0).rem_euclid(6.0);
    let c = v * s;
    let x = c * (1.0 - (h6 % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h6 as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Rgba::new(
        ((r + m) * 255.0).round() as u8,
        ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8,
        255,
    )
}

#[inline]
fn sd_rounded_box(dx: f32, dy: f32, radius: f32) -> f32 {
    let ox = dx.max(0.0);
    let oy = dy.max(0.0);
    let outside = (ox * ox + oy * oy).sqrt();
    let inside = dx.max(dy).min(0.0);
    outside + inside - radius
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_rect_primitives_match_naive_sdf() {
        let w = 160usize;
        let h = 100usize;
        let rect = PhysicalRect::new(12, 10, 130, 72);
        let c = Rgba::new(0x25, 0x89, 0xFF, 0xD0);

        for radius in [0.5f32, 4.0, 10.5, 24.0] {
            let mut fast_buf = vec![0x40u8; w * h * 4];
            let mut ref_buf = vec![0x40u8; w * h * 4];
            Surface::new(w, h, &mut fast_buf).fill_rounded_rect(rect, radius, c);

            let mut ref_surf = Surface::new(w, h, &mut ref_buf);
            let cx = rect.x as f32 + rect.width as f32 * 0.5;
            let cy = rect.y as f32 + rect.height as f32 * 0.5;
            let hx = rect.width as f32 * 0.5 - radius;
            let hy = rect.height as f32 * 0.5 - radius;
            for py in rect.y..rect.bottom() {
                let dy = (py as f32 + 0.5 - cy).abs() - hy;
                for px in rect.x..rect.right() {
                    let dx = (px as f32 + 0.5 - cx).abs() - hx;
                    let cov = (0.5 - sd_rounded_box(dx, dy, radius)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        ref_surf.blend_pixel(px, py, c, cov);
                    }
                }
            }
            assert_eq!(
                fast_buf, ref_buf,
                "fill_rounded_rect mismatch for r={radius}"
            );

            let mut fast_stroke = vec![0x40u8; w * h * 4];
            let mut ref_stroke = vec![0x40u8; w * h * 4];
            let thickness = 1.6;
            Surface::new(w, h, &mut fast_stroke).stroke_rounded_rect(rect, radius, thickness, c);

            let mut ref_s = Surface::new(w, h, &mut ref_stroke);
            for py in (rect.y - 1)..(rect.bottom() + 1) {
                let dy = (py as f32 + 0.5 - cy).abs() - hy;
                for px in (rect.x - 1)..(rect.right() + 1) {
                    let dx = (px as f32 + 0.5 - cx).abs() - hx;
                    let dist = sd_rounded_box(dx, dy, radius);
                    let outer = (0.5 - dist).clamp(0.0, 1.0);
                    let inner = (0.5 - (dist + thickness)).clamp(0.0, 1.0);
                    let cov = (outer - inner).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        ref_s.blend_pixel(px, py, c, cov);
                    }
                }
            }
            assert_eq!(
                fast_stroke, ref_stroke,
                "stroke_rounded_rect mismatch for r={radius}"
            );
        }
    }
}
