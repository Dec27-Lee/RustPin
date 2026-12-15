//! 标注调色板弹窗软件光栅化模块（参考 PixPin「选择颜色」视觉风格）。
//!
//! 绘制内容：
//! - 圆角白底浮窗与轻柔投影、顶部带 Logo 与关闭按钮的浅灰标题栏；
//! - 二维饱和度/明度（SV）渐变方格与双环选色准星；
//! - 屏幕吸管按钮、色相彩虹胶囊滑轨与棋盘格透明度滑轨；
//! - 色彩格式下拉选择器（Hex / RGB / HSV）与合体数值/透明度输入框；
//! - 底部「确认」「取消」主次操作按钮。

use rustpin_core::{PhysicalRect, Rgba};

use crate::color_picker::{hsv_to_rgba, ColorPickerState, PickerFocus, PickerHit};
use crate::icons::{draw_app_icon, draw_chevron_icon};
use crate::text::{TextAlign, TextRun, TextStyle};
use crate::theme::{
    ACCENT, ACCENT_HOVER, CONTROL_BORDER, PANEL_CANVAS_BG, PANEL_DIVIDER, TEXT_HINT,
    TOOLBAR_ACTIVE, TOOLBAR_BORDER, TOOLBAR_HOVER, TOOLBAR_ICON, WHITE,
};

use super::surface::Surface;
use super::{push_clamped, shadow_bounds};

/// 计算调色板弹窗（含投影与展开的格式下拉菜单）在显示器局部坐标系下的脏区外包矩形。
pub(super) fn collect_color_picker_bounds(
    picker: &ColorPickerState,
    mb: PhysicalRect,
    mon_local: PhysicalRect,
    out: &mut Vec<PhysicalRect>,
) {
    if picker.eyedropper_active {
        return;
    }
    let layout = picker.layout();
    let local_panel = to_local(layout.panel_rect, mb);
    push_clamped(
        out,
        shadow_bounds(local_panel, (4.0 * picker.scale).round() as i32),
        mon_local,
    );
    if let Some(menu) = layout.format_menu_rect {
        let local_menu = to_local(menu, mb);
        push_clamped(
            out,
            shadow_bounds(local_menu, (3.0 * picker.scale).round() as i32),
            mon_local,
        );
    }
}

/// 在当前显示器画布上绘制完整调色板浮窗。
pub(super) fn draw_color_picker(
    surface: &mut Surface<'_>,
    picker: &ColorPickerState,
    mb: PhysicalRect,
    texts: &mut Vec<TextRun>,
) {
    if picker.eyedropper_active {
        return;
    }
    let layout = picker.layout();
    if layout.panel_rect.intersect(&mb).is_none() {
        return;
    }

    let s = picker.scale;
    let panel = to_local(layout.panel_rect, mb);
    let header = to_local(layout.header_rect, mb);
    let icon_r = to_local(layout.icon_rect, mb);
    let title_r = to_local(layout.title_rect, mb);
    let close_r = to_local(layout.close_rect, mb);
    let sv_r = to_local(layout.sv_rect, mb);
    let eye_r = to_local(layout.eyedropper_rect, mb);
    let hue_r = to_local(layout.hue_track_rect, mb);
    let alpha_r = to_local(layout.alpha_track_rect, mb);
    let fmt_r = to_local(layout.format_btn_rect, mb);
    let group_r = to_local(layout.input_group_rect, mb);
    let color_in_r = to_local(layout.color_input_rect, mb);
    let alpha_in_r = to_local(layout.alpha_input_rect, mb);
    let confirm_r = to_local(layout.confirm_rect, mb);
    let cancel_r = to_local(layout.cancel_rect, mb);

    let radius = 10.0 * s;
    let btn_r = 6.0 * s;

    // 1. 主窗口投影、白底与浅灰标题栏
    surface.draw_soft_shadow(panel, radius, (4.0 * s).round() as i32);
    surface.fill_rounded_rect(panel, radius, WHITE);
    draw_top_rounded_header(surface, header, radius, PANEL_CANVAS_BG);
    surface.stroke_rounded_rect(panel, radius, 1.0, TOOLBAR_BORDER);

    // 标题栏左侧迷你品牌徽章与「选择颜色」标题
    draw_app_icon(surface, icon_r);
    texts.push(TextRun {
        x: title_r.x,
        y: title_r.y,
        width: title_r.width as i32,
        height: title_r.height as i32,
        text: "选择颜色".into(),
        style: TextStyle::UiRegular,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });

    // 右上角关闭按钮 ×
    if picker.hovered == Some(PickerHit::CloseBtn) {
        surface.fill_rounded_rect(close_r, 5.0 * s, TOOLBAR_HOVER);
    }
    let ccx = close_r.x as f32 + close_r.width as f32 * 0.5;
    let ccy = close_r.y as f32 + close_r.height as f32 * 0.5;
    let arm = 4.6 * s;
    let stroke = (1.35 * s).max(1.2);
    surface.draw_line_aa(
        ccx - arm,
        ccy - arm,
        ccx + arm,
        ccy + arm,
        stroke,
        TOOLBAR_ICON,
    );
    surface.draw_line_aa(
        ccx + arm,
        ccy - arm,
        ccx - arm,
        ccy + arm,
        stroke,
        TOOLBAR_ICON,
    );

    // 2. 二维饱和度/明度渐变方格 + 双环指示圆
    draw_sv_box(surface, sv_r, picker.hue);
    surface.stroke_rounded_rect(sv_r, 1.0, 1.0, Rgba::new(0, 0, 0, 22));
    let sv_cx = sv_r.x as f32 + picker.sat * (sv_r.width as f32 - 1.0).max(1.0);
    let sv_cy = sv_r.y as f32 + (1.0 - picker.val) * (sv_r.height as f32 - 1.0).max(1.0);
    let sv_ring_r = (6.8 * s).max(5.5);
    surface.stroke_circle(
        sv_cx,
        sv_cy,
        sv_ring_r + 0.9 * s,
        1.2 * s,
        Rgba::new(0, 0, 0, 88),
    );
    surface.fill_circle(sv_cx, sv_cy, sv_ring_r, WHITE);
    surface.fill_circle(
        sv_cx,
        sv_cy,
        (sv_ring_r - 2.3 * s).max(2.5),
        picker.current_opaque_rgb(),
    );

    // 3. 吸管取色按钮
    let eye_hovered = picker.hovered == Some(PickerHit::EyedropperBtn);
    surface.fill_rounded_rect(
        eye_r,
        btn_r,
        if eye_hovered { TOOLBAR_HOVER } else { WHITE },
    );
    surface.stroke_rounded_rect(
        eye_r,
        btn_r,
        1.0,
        if eye_hovered { ACCENT } else { CONTROL_BORDER },
    );
    draw_eyedropper_icon(
        surface,
        eye_r.x as f32 + eye_r.width as f32 * 0.5,
        eye_r.y as f32 + eye_r.height as f32 * 0.5,
        s,
        if eye_hovered { ACCENT } else { TOOLBAR_ICON },
    );

    // 4. 色相彩虹滑轨 + 透明度棋盘格滑轨
    let pure_hue = hsv_to_rgba(picker.hue, 1.0, 1.0, 255);
    draw_hue_slider(surface, hue_r, picker.hue, pure_hue, s);
    draw_alpha_slider(surface, alpha_r, picker.current_rgba(), s);

    // 5. 格式下拉按钮（Hex / RGB / HSV）
    let fmt_hovered = picker.hovered == Some(PickerHit::FormatBtn);
    surface.fill_rounded_rect(
        fmt_r,
        btn_r,
        if picker.format_menu_open {
            TOOLBAR_ACTIVE
        } else if fmt_hovered {
            TOOLBAR_HOVER
        } else {
            WHITE
        },
    );
    surface.stroke_rounded_rect(
        fmt_r,
        btn_r,
        if picker.format_menu_open { 1.3 } else { 1.0 },
        if picker.format_menu_open || fmt_hovered {
            ACCENT
        } else {
            CONTROL_BORDER
        },
    );
    let chev_space = (22.0 * s).round() as i32;
    texts.push(TextRun {
        x: fmt_r.x + (10.0 * s).round() as i32,
        y: fmt_r.y,
        width: (fmt_r.width as i32 - chev_space - (8.0 * s).round() as i32).max(24),
        height: fmt_r.height as i32,
        text: picker.format.label().into(),
        style: TextStyle::UiRegular,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    draw_chevron_icon(
        surface,
        fmt_r.right() as f32 - 12.0 * s,
        fmt_r.y as f32 + fmt_r.height as f32 * 0.5,
        s * 0.95,
        picker.format_menu_open,
        TEXT_HINT,
    );

    // 6. 合体数值输入组（左：颜色值，右：不透明度百分比）
    let input_focused = picker.focus != PickerFocus::None;
    surface.fill_rounded_rect(group_r, btn_r, WHITE);
    if picker.select_all_pending {
        let sel_pad = (3.0 * s).round() as i32;
        let active_box = match picker.focus {
            PickerFocus::ColorInput => Some(color_in_r),
            PickerFocus::AlphaInput => Some(alpha_in_r),
            PickerFocus::None => None,
        };
        if let Some(ab) = active_box {
            let hl = PhysicalRect::new(
                ab.x + sel_pad,
                ab.y + sel_pad,
                (ab.width as i32 - sel_pad * 2).max(4) as u32,
                (ab.height as i32 - sel_pad * 2).max(4) as u32,
            );
            surface.fill_rounded_rect(hl, 4.0 * s, TOOLBAR_ACTIVE);
        }
    }
    surface.stroke_rounded_rect(
        group_r,
        btn_r,
        if input_focused { 1.35 } else { 1.0 },
        if input_focused {
            ACCENT
        } else {
            CONTROL_BORDER
        },
    );
    let div_x = layout.input_divider_x - mb.x;
    surface.fill_rect(
        div_x,
        group_r.y + 1,
        1,
        (group_r.height as i32 - 2).max(2),
        CONTROL_BORDER,
    );

    let color_display = if picker.focus == PickerFocus::ColorInput && !picker.select_all_pending {
        format!("{}|", picker.color_text)
    } else {
        picker.color_text.clone()
    };
    let alpha_display = if picker.focus == PickerFocus::AlphaInput && !picker.select_all_pending {
        format!("{}|", picker.alpha_text)
    } else {
        picker.alpha_text.clone()
    };
    texts.push(TextRun {
        x: color_in_r.x + (8.0 * s).round() as i32,
        y: color_in_r.y,
        width: (color_in_r.width as i32 - (12.0 * s).round() as i32).max(24),
        height: color_in_r.height as i32,
        text: color_display,
        style: TextStyle::UiRegular,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });
    texts.push(TextRun {
        x: alpha_in_r.x + (2.0 * s).round() as i32,
        y: alpha_in_r.y,
        width: (alpha_in_r.width as i32 - (4.0 * s).round() as i32).max(24),
        height: alpha_in_r.height as i32,
        text: alpha_display,
        style: TextStyle::UiRegular,
        align: TextAlign::Center,
        color: TOOLBAR_ICON,
    });

    // 7. 底部分隔线 + 「确认」「取消」按钮
    let bottom_y = layout.bottom_divider_y - mb.y;
    surface.fill_rect(
        panel.x + 1,
        bottom_y,
        (panel.width as i32 - 2).max(2),
        1,
        PANEL_DIVIDER,
    );

    let confirm_bg = if picker.hovered == Some(PickerHit::ConfirmBtn) {
        ACCENT_HOVER
    } else {
        ACCENT
    };
    surface.fill_rounded_rect(confirm_r, btn_r, confirm_bg);
    texts.push(TextRun {
        x: confirm_r.x,
        y: confirm_r.y,
        width: confirm_r.width as i32,
        height: confirm_r.height as i32,
        text: "确认".into(),
        style: TextStyle::UiRegular,
        align: TextAlign::Center,
        color: WHITE,
    });

    let cancel_hov = picker.hovered == Some(PickerHit::CancelBtn);
    surface.fill_rounded_rect(
        cancel_r,
        btn_r,
        if cancel_hov { TOOLBAR_HOVER } else { WHITE },
    );
    surface.stroke_rounded_rect(cancel_r, btn_r, 1.0, CONTROL_BORDER);
    texts.push(TextRun {
        x: cancel_r.x,
        y: cancel_r.y,
        width: cancel_r.width as i32,
        height: cancel_r.height as i32,
        text: "取消".into(),
        style: TextStyle::UiRegular,
        align: TextAlign::Center,
        color: TOOLBAR_ICON,
    });

    // 8. 展开的色彩格式下拉浮层（最顶层）
    if let Some(menu_g) = layout.format_menu_rect {
        let menu = to_local(menu_g, mb);
        let menu_r = 8.0 * s;
        surface.draw_soft_shadow(menu, menu_r, (3.0 * s).round() as i32);
        surface.fill_rounded_rect(menu, menu_r, WHITE);
        surface.stroke_rounded_rect(menu, menu_r, 1.0, TOOLBAR_BORDER);
        for (fmt, item_g) in layout.format_menu_items {
            let item = to_local(item_g, mb);
            let active = picker.format == fmt;
            let hov = picker.hovered == Some(PickerHit::FormatMenuItem(fmt));
            if active {
                surface.fill_rounded_rect(item, 5.0 * s, TOOLBAR_ACTIVE);
            } else if hov {
                surface.fill_rounded_rect(item, 5.0 * s, TOOLBAR_HOVER);
            }
            texts.push(TextRun {
                x: item.x + (8.0 * s).round() as i32,
                y: item.y,
                width: (item.width as i32 - (16.0 * s).round() as i32).max(20),
                height: item.height as i32,
                text: fmt.label().into(),
                style: TextStyle::UiRegular,
                align: TextAlign::Left,
                color: if active { ACCENT } else { TOOLBAR_ICON },
            });
        }
    }
}

/// 在圆角小色块底部绘制棋盘格（当自定义颜色半透明时直观显示透明度）。
pub(super) fn draw_swatch_checkerboard(
    surface: &mut Surface<'_>,
    rect: PhysicalRect,
    radius: f32,
    scale: f32,
) {
    let cell = (4.0 * scale).round().max(3.0) as i32;
    let light = WHITE;
    let dark = Rgba::new(0xD4, 0xD8, 0xE2, 0xFF);
    let rw = rect.width as f32;
    let rh = rect.height as f32;
    let r = radius.min(rw * 0.5).min(rh * 0.5);
    let cx = rect.x as f32 + rw * 0.5;
    let cy = rect.y as f32 + rh * 0.5;
    let hx = rw * 0.5 - r;
    let hy = rh * 0.5 - r;

    let x0 = rect.x.max(0);
    let y0 = rect.y.max(0);
    let x1 = rect.right().min(surface.width() as i32);
    let y1 = rect.bottom().min(surface.height() as i32);
    for py in y0..y1 {
        let dy = (py as f32 + 0.5 - cy).abs() - hy;
        let cy_idx = (py - rect.y) / cell;
        for px in x0..x1 {
            let dx = (px as f32 + 0.5 - cx).abs() - hx;
            let cov = (0.5 - sd_box(dx, dy, r)).clamp(0.0, 1.0);
            if cov > 0.0 {
                let cx_idx = (px - rect.x) / cell;
                let c = if (cx_idx + cy_idx) % 2 == 0 {
                    light
                } else {
                    dark
                };
                surface.blend_pixel(px, py, c, cov);
            }
        }
    }
}

fn to_local(r: PhysicalRect, mb: PhysicalRect) -> PhysicalRect {
    PhysicalRect::new(r.x - mb.x, r.y - mb.y, r.width, r.height)
}

fn draw_top_rounded_header(surface: &mut Surface<'_>, r: PhysicalRect, radius: f32, c: Rgba) {
    let corner = (radius.ceil() as i32)
        .min(r.width as i32 / 2)
        .min(r.height as i32);
    let cx = r.x as f32 + r.width as f32 * 0.5;
    let cy = r.y as f32 + radius;
    let hx = r.width as f32 * 0.5 - radius;

    let x0 = r.x.max(0);
    let x1 = r.right().min(surface.width() as i32);
    let y0 = r.y.max(0);
    let y_mid = (r.y + corner).min(r.bottom()).min(surface.height() as i32);
    for py in y0..y_mid {
        let dy = (cy - (py as f32 + 0.5)).max(0.0);
        for px in x0..x1 {
            let dx = ((px as f32 + 0.5 - cx).abs() - hx).max(0.0);
            let cov = (0.5 - (dx.hypot(dy) - radius)).clamp(0.0, 1.0);
            if cov > 0.0 {
                surface.blend_pixel(px, py, c, cov);
            }
        }
    }
    if r.bottom() > y_mid {
        surface.fill_rect(r.x, y_mid, r.width as i32, r.bottom() - y_mid, c);
    }
}

fn draw_sv_box(surface: &mut Surface<'_>, rect: PhysicalRect, hue: f32) {
    let pure = hsv_to_rgba(hue, 1.0, 1.0, 255);
    let hr = pure.r as f32 / 255.0;
    let hg = pure.g as f32 / 255.0;
    let hb = pure.b as f32 / 255.0;

    let x0 = rect.x.max(0);
    let y0 = rect.y.max(0);
    let x1 = rect.right().min(surface.width() as i32);
    let y1 = rect.bottom().min(surface.height() as i32);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let inv_w = 1.0 / (rect.width as f32 - 1.0).max(1.0);
    let inv_h = 1.0 / (rect.height as f32 - 1.0).max(1.0);
    let surf_w = surface.width();

    for py in y0..y1 {
        let v = (1.0 - (py - rect.y) as f32 * inv_h).clamp(0.0, 1.0) * 255.0;
        let row_off = py as usize * surf_w;
        for px in x0..x1 {
            let s = ((px - rect.x) as f32 * inv_w).clamp(0.0, 1.0);
            let r = (v * (1.0 + s * (hr - 1.0))).round().clamp(0.0, 255.0) as u8;
            let g = (v * (1.0 + s * (hg - 1.0))).round().clamp(0.0, 255.0) as u8;
            let b = (v * (1.0 + s * (hb - 1.0))).round().clamp(0.0, 255.0) as u8;
            let idx = (row_off + px as usize) * 4;
            surface.bgra[idx] = b;
            surface.bgra[idx + 1] = g;
            surface.bgra[idx + 2] = r;
            surface.bgra[idx + 3] = 255;
        }
    }
}

fn draw_eyedropper_icon(surface: &mut Surface<'_>, cx: f32, cy: f32, s: f32, c: Rgba) {
    let sw = (1.8 * s).max(1.4);
    // 45° 斜向吸管：右上圆头、中间十字护环、左下尖嘴
    surface.draw_line_aa(
        cx + 3.2 * s,
        cy - 3.2 * s,
        cx + 6.4 * s,
        cy - 6.4 * s,
        4.2 * s,
        c,
    );
    surface.draw_line_aa(
        cx - 0.5 * s,
        cy - 5.2 * s,
        cx + 5.2 * s,
        cy + 0.5 * s,
        sw * 1.1,
        c,
    );
    // 管身轮廓
    surface.draw_line_aa(
        cx - 5.8 * s,
        cy + 2.4 * s,
        cx + 1.2 * s,
        cy - 4.6 * s,
        sw,
        c,
    );
    surface.draw_line_aa(
        cx - 2.4 * s,
        cy + 5.8 * s,
        cx + 4.6 * s,
        cy - 1.2 * s,
        sw,
        c,
    );
    // 尖嘴收口
    surface.draw_line_aa(
        cx - 5.8 * s,
        cy + 2.4 * s,
        cx - 7.0 * s,
        cy + 7.0 * s,
        sw,
        c,
    );
    surface.draw_line_aa(
        cx - 2.4 * s,
        cy + 5.8 * s,
        cx - 7.0 * s,
        cy + 7.0 * s,
        sw,
        c,
    );
}

fn draw_hue_slider(
    surface: &mut Surface<'_>,
    track: PhysicalRect,
    hue: f32,
    pure_hue: Rgba,
    s: f32,
) {
    let r = track.height as f32 * 0.5;
    let cx = track.x as f32 + track.width as f32 * 0.5;
    let cy = track.y as f32 + r;
    let hx = (track.width as f32 * 0.5 - r).max(0.0);
    let inv_w = 1.0 / (track.width as f32 - 1.0).max(1.0);

    let x0 = track.x.max(0);
    let y0 = track.y.max(0);
    let x1 = track.right().min(surface.width() as i32);
    let y1 = track.bottom().min(surface.height() as i32);
    for py in y0..y1 {
        let dy = (py as f32 + 0.5 - cy).abs();
        for px in x0..x1 {
            let dx = (px as f32 + 0.5 - cx).abs() - hx;
            let cov = (0.5 - sd_box(dx, dy, r)).clamp(0.0, 1.0);
            if cov > 0.0 {
                let frac = ((px - track.x) as f32 * inv_w).clamp(0.0, 1.0);
                let col = hsv_to_rgba(frac * 360.0, 1.0, 1.0, 255);
                surface.blend_pixel(px, py, col, cov);
            }
        }
    }

    let thumb_x = track.x as f32 + (hue / 360.0).clamp(0.0, 1.0) * (track.width as f32 - 1.0);
    draw_slider_knob(surface, thumb_x, cy, pure_hue, s);
}

fn draw_alpha_slider(surface: &mut Surface<'_>, track: PhysicalRect, current: Rgba, s: f32) {
    let r = track.height as f32 * 0.5;
    let cx = track.x as f32 + track.width as f32 * 0.5;
    let cy = track.y as f32 + r;
    let hx = (track.width as f32 * 0.5 - r).max(0.0);
    let inv_w = 1.0 / (track.width as f32 - 1.0).max(1.0);
    let cell = (4.5 * s).round().max(4.0) as i32;

    let x0 = track.x.max(0);
    let y0 = track.y.max(0);
    let x1 = track.right().min(surface.width() as i32);
    let y1 = track.bottom().min(surface.height() as i32);
    for py in y0..y1 {
        let dy = (py as f32 + 0.5 - cy).abs();
        let cy_idx = (py - track.y) / cell;
        for px in x0..x1 {
            let dx = (px as f32 + 0.5 - cx).abs() - hx;
            let cov = (0.5 - sd_box(dx, dy, r)).clamp(0.0, 1.0);
            if cov > 0.0 {
                let cx_idx = (px - track.x) / cell;
                let bg = if (cx_idx + cy_idx) % 2 == 0 {
                    255.0
                } else {
                    212.0
                };
                let frac = ((px - track.x) as f32 * inv_w).clamp(0.0, 1.0);
                let inv = 1.0 - frac;
                let col = Rgba::new(
                    (current.r as f32 * frac + bg * inv).round() as u8,
                    (current.g as f32 * frac + bg * inv).round() as u8,
                    (current.b as f32 * frac + bg * inv).round() as u8,
                    255,
                );
                surface.blend_pixel(px, py, col, cov);
            }
        }
    }

    let frac = current.a as f32 / 255.0;
    let knob_x = track.x as f32 + frac * (track.width as f32 - 1.0);
    let inv = 1.0 - frac;
    let preview = Rgba::new(
        (current.r as f32 * frac + 255.0 * inv).round() as u8,
        (current.g as f32 * frac + 255.0 * inv).round() as u8,
        (current.b as f32 * frac + 255.0 * inv).round() as u8,
        255,
    );
    draw_slider_knob(surface, knob_x, cy, preview, s);
}

fn draw_slider_knob(surface: &mut Surface<'_>, cx: f32, cy: f32, fill: Rgba, s: f32) {
    let outer_r = (7.2 * s).max(6.0);
    surface.stroke_circle(cx, cy, outer_r + 0.7 * s, 1.1 * s, Rgba::new(0, 0, 0, 56));
    surface.fill_circle(cx, cy, outer_r, WHITE);
    surface.fill_circle(cx, cy, (outer_r - 2.3 * s).max(3.0), fill);
}

#[inline]
fn sd_box(dx: f32, dy: f32, radius: f32) -> f32 {
    let ox = dx.max(0.0);
    let oy = dy.max(0.0);
    let outside = (ox * ox + oy * oy).sqrt();
    let inside = dx.max(dy).min(0.0);
    outside + inside - radius
}
