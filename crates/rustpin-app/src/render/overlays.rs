//! 截图蒙层辅助视图渲染：选区边框与尺寸胶囊、自动避让快捷键提示卡、像素放大镜与屏幕标尺。

use rustpin_core::{PhysicalPoint, PhysicalRect, Rgba};

use crate::icons::{draw_checkmark_icon, draw_qr_icon, draw_toolbar_icon_sized};
use crate::session::{CaptureSession, QrBarAction, QrBarLayout, ResizeHandle, ToolbarAction};
use crate::size_editor::{SizeEditorHit, SizeEditorState};
use crate::text::{measure_text_width, TextAlign, TextRun, TextStyle};
use crate::theme::{
    ACCENT, ACCENT_SOFT, CONTRAST_OUTLINE, GLASS_BG, GLASS_BORDER, GLASS_DIVIDER, SUCCESS_GREEN,
    SUCCESS_SOFT, TEXT_HINT, TEXT_PRIMARY, TEXT_SECONDARY, TOOLBAR_BG, TOOLBAR_BORDER,
    TOOLBAR_HOVER, TOOLBAR_ICON, WHITE,
};

use super::surface::Surface;
use super::{push_clamped, shadow_bounds};

/// 计算选区左上角「宽 × 高」胶囊在单块显示器局部坐标系下的精确位置，供渲染与点击命中检测共享。
pub(crate) fn compute_region_pill_local_rect(
    sel: PhysicalRect,
    mb: PhysicalRect,
    scale: f32,
    label: &str,
) -> Option<PhysicalRect> {
    let lx = sel.x - mb.x;
    let ly = sel.y - mb.y;
    let lw = sel.width as i32;
    let lh = sel.height as i32;
    if lx + lw <= 0 || lx >= mb.width as i32 || ly + lh <= 0 || ly >= mb.height as i32 {
        return None;
    }
    let pill_w = measure_text_width(label, TextStyle::UiSemibold, scale).ceil() as i32
        + (20.0 * scale).round() as i32;
    let pill_h = (26.0 * scale).round() as i32;
    let gap = (10.0 * scale).round() as i32;
    let pill_x = lx.clamp(8, (mb.width as i32 - pill_w - 8).max(8));
    let pill_y = if ly - pill_h - gap >= 8 {
        ly - pill_h - gap
    } else {
        ly + gap
    };
    Some(PhysicalRect::new(
        pill_x,
        pill_y,
        pill_w as u32,
        pill_h as u32,
    ))
}
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_region_frame_bounds(
    sel: PhysicalRect,
    mb: PhysicalRect,
    scale: f32,
    with_handles: bool,
    show_pill: bool,
    label: &str,
    mon_local: PhysicalRect,
    out: &mut Vec<PhysicalRect>,
) {
    let lx = sel.x - mb.x;
    let ly = sel.y - mb.y;
    let lw = sel.width as i32;
    let lh = sel.height as i32;
    let border = if with_handles {
        (1.5 * scale).round().max(1.0) as i32
    } else {
        (2.0 * scale).round().max(2.0) as i32
    };
    let t = border + 2;

    // 4 条边框细条（不覆盖选区内部）
    push_clamped(
        out,
        PhysicalRect::new(lx - t, ly - t, (lw + t * 2).max(0) as u32, (t + 1) as u32),
        mon_local,
    );
    push_clamped(
        out,
        PhysicalRect::new(
            lx - t,
            ly + lh - 1,
            (lw + t * 2).max(0) as u32,
            (t + 1) as u32,
        ),
        mon_local,
    );
    push_clamped(
        out,
        PhysicalRect::new(lx - t, ly, (t + 1) as u32, lh.max(0) as u32),
        mon_local,
    );
    push_clamped(
        out,
        PhysicalRect::new(lx + lw - 1, ly, (t + 1) as u32, lh.max(0) as u32),
        mon_local,
    );

    if with_handles {
        let handle_r = 4.2 * scale;
        let pad = (handle_r + scale + 3.0).ceil() as i32;
        let side = (pad * 2 + 1) as u32;
        for handle in ResizeHandle::ALL {
            let hp = handle.position_on(sel);
            push_clamped(
                out,
                PhysicalRect::new(hp.x - mb.x - pad, hp.y - mb.y - pad, side, side),
                mon_local,
            );
        }
    }

    if show_pill {
        if let Some(pill_rect) = compute_region_pill_local_rect(sel, mb, scale, label) {
            push_clamped(
                out,
                shadow_bounds(pill_rect, (2.0 * scale).round() as i32),
                mon_local,
            );
        }
    }
}

pub(super) fn collect_ruler_bounds(
    sel_local: Option<PhysicalRect>,
    cursor_local: Option<PhysicalPoint>,
    mb: PhysicalRect,
    scale: f32,
    mon_local: PhysicalRect,
    out: &mut Vec<PhysicalRect>,
) {
    let mw = mb.width as i32;
    let mh = mb.height as i32;
    let strip = (20.0 * scale).round() as i32;

    if let Some(sel) = sel_local {
        let sx = sel.x;
        let sy = sel.y;
        let sw = sel.width as i32;
        let sh = sel.height as i32;
        let top_y = if sy >= strip + 4 {
            sy - strip - 2
        } else {
            sy + 2
        };
        push_clamped(
            out,
            PhysicalRect::new(
                sx - 2,
                top_y - 2,
                (sw + 6).max(0) as u32,
                (strip + 4) as u32,
            ),
            mon_local,
        );
        let left_x = if sx >= strip + 4 {
            sx - strip - 2
        } else {
            sx + 2
        };
        push_clamped(
            out,
            PhysicalRect::new(
                left_x - 2,
                sy - 2,
                (strip + 4) as u32,
                (sh + 6).max(0) as u32,
            ),
            mon_local,
        );
    } else if let Some(cur) = cursor_local {
        push_clamped(
            out,
            PhysicalRect::new(0, 0, mw as u32, (strip + 2) as u32),
            mon_local,
        );
        push_clamped(
            out,
            PhysicalRect::new(0, strip, (strip + 2) as u32, (mh - strip).max(0) as u32),
            mon_local,
        );
        push_clamped(
            out,
            PhysicalRect::new(0, cur.y - 2, mw as u32, 5),
            mon_local,
        );
        push_clamped(
            out,
            PhysicalRect::new(cur.x - 2, 0, 5, mh as u32),
            mon_local,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_region_frame(
    surface: &mut Surface<'_>,
    sel: PhysicalRect,
    mb: PhysicalRect,
    scale: f32,
    with_handles: bool,
    badge_highlighted: bool,
    show_pill: bool,
    label: &str,
    texts: &mut Vec<TextRun>,
) {
    let lx = sel.x - mb.x;
    let ly = sel.y - mb.y;
    let lw = sel.width as i32;
    let lh = sel.height as i32;
    let border = if with_handles {
        (1.5 * scale).round().max(1.0) as i32
    } else {
        (2.0 * scale).round().max(2.0) as i32
    };

    surface.stroke_rect(
        lx - border - 1,
        ly - border - 1,
        lw + (border + 1) * 2,
        lh + (border + 1) * 2,
        1,
        CONTRAST_OUTLINE,
    );
    surface.stroke_rect(
        lx - border,
        ly - border,
        lw + border * 2,
        lh + border * 2,
        border,
        ACCENT,
    );

    if with_handles {
        let handle_r = 4.2 * scale;
        for handle in ResizeHandle::ALL {
            let hp = handle.position_on(sel);
            let hx = (hp.x - mb.x) as f32;
            let hy = (hp.y - mb.y) as f32;
            surface.fill_circle(hx, hy + scale, handle_r + 1.0, Rgba::new(0, 0, 0, 90));
            surface.fill_circle(hx, hy, handle_r, WHITE);
            surface.stroke_circle(hx, hy, handle_r, 1.5 * scale, ACCENT);
        }
    }

    if show_pill {
        if let Some(pill_rect) = compute_region_pill_local_rect(sel, mb, scale, label) {
            let radius = 6.0 * scale;
            surface.draw_soft_shadow(pill_rect, radius, (2.0 * scale).round() as i32);
            surface.fill_rounded_rect(pill_rect, radius, GLASS_BG);
            surface.stroke_rounded_rect(
                pill_rect,
                radius,
                if badge_highlighted { 1.5 } else { 1.0 },
                if badge_highlighted {
                    ACCENT
                } else {
                    GLASS_BORDER
                },
            );

            texts.push(TextRun {
                x: pill_rect.x,
                y: pill_rect.y,
                width: pill_rect.width as i32,
                height: pill_rect.height as i32,
                text: label.to_owned(),
                style: TextStyle::UiSemibold,
                align: TextAlign::Center,
                color: TEXT_PRIMARY,
            });
        }
    }
}

fn expand_rect(r: PhysicalRect, pad: i32) -> PhysicalRect {
    PhysicalRect::new(
        r.x - pad,
        r.y - pad,
        (r.width as i32 + pad * 2).max(0) as u32,
        (r.height as i32 + pad * 2).max(0) as u32,
    )
}

/// 计算全局快捷键提示卡的避让位置：默认贴左下角，光标或选区靠近时自动移至左上角（再到右侧）。
fn compute_shortcut_guide_rect(
    mon_w: i32,
    mon_h: i32,
    cursor_local: PhysicalPoint,
    avoid_rects: &[PhysicalRect],
    panel_w: i32,
    panel_h: i32,
    scale: f32,
) -> Option<PhysicalRect> {
    let margin = (18.0 * scale).round() as i32;
    if panel_w + margin * 2 > mon_w || panel_h + margin * 2 > mon_h {
        return None;
    }

    let cursor_pad = (28.0 * scale).round() as i32;
    let rect_pad = (10.0 * scale).round() as i32;
    let pw = panel_w as u32;
    let ph = panel_h as u32;

    let candidates = [
        // 1. 默认左下角
        PhysicalRect::new(margin, mon_h - margin - panel_h, pw, ph),
        // 2. 光标/选区靠近左下角时自动上移至左上角
        PhysicalRect::new(margin, margin, pw, ph),
        // 3. 左侧均被遮挡时依次回退至右下角、右上角
        PhysicalRect::new(mon_w - margin - panel_w, mon_h - margin - panel_h, pw, ph),
        PhysicalRect::new(mon_w - margin - panel_w, margin, pw, ph),
    ];

    candidates.into_iter().find(|&cand| {
        let cursor_zone = expand_rect(cand, cursor_pad);
        if cursor_zone.contains(cursor_local) {
            return false;
        }
        let rect_zone = expand_rect(cand, rect_pad);
        avoid_rects.iter().all(|r| rect_zone.intersect(r).is_none())
    })
}

pub(super) struct ShortcutGuideLayout {
    pub(super) panel_rect: PhysicalRect,
    rows: [(&'static str, &'static str); 13],
    pill_widths: [i32; 13],
    pad_x: i32,
    pad_y: i32,
    row_h: i32,
    row_gap: i32,
    pill_h: i32,
    pill_radius: f32,
    col_gap: i32,
    key_col_w: i32,
    desc_col_w: i32,
}

pub(super) fn compute_shortcut_guide_layout(
    session: &CaptureSession,
    mb: PhysicalRect,
    scale: f32,
    magnifier_rect: Option<PhysicalRect>,
) -> Option<ShortcutGuideLayout> {
    let tab_desc = if session.snap_window_only {
        "切换检测窗口或元素（仅窗口）"
    } else {
        "切换检测窗口或元素"
    };
    let rows: [(&'static str, &'static str); 13] = [
        ("W / A / S / D", "移动鼠标光标"),
        ("鼠标滚轮", "选择上层或下层 UI 元素"),
        ("Tab", tab_desc),
        (", / .", "查看截图历史记录"),
        ("R / Shift+R", "恢复 / 重复上次选区"),
        ("M", "开关屏幕像素标尺"),
        ("Shift / C", "切换色值格式 / 复制色值"),
        ("方向键", "微调选区（Shift 调大小）"),
        ("Ctrl+A", "全屏选中"),
        ("L / G", "长截图 / 录制视频"),
        ("T", "识别翻译区域文字"),
        ("F2", "贴图"),
        ("Esc / 右键", "取消选区或退出"),
    ];

    let pad_x = (16.0 * scale).round() as i32;
    let pad_y = (14.0 * scale).round() as i32;
    let row_h = (25.0 * scale).round() as i32;
    let row_gap = (8.0 * scale).round() as i32;
    let pill_h = (23.0 * scale).round() as i32;
    let pill_pad_x = (9.0 * scale).round() as i32;
    let pill_min_w = (26.0 * scale).round() as i32;
    let pill_radius = 6.0 * scale;
    let col_gap = (12.0 * scale).round() as i32;

    let mut pill_widths = [0i32; 13];
    let mut key_col_w = 0i32;
    let mut desc_col_w = 0i32;
    for (i, &(key, desc)) in rows.iter().enumerate() {
        let kw = (measure_text_width(key, TextStyle::UiSemibold, scale).ceil() as i32
            + pill_pad_x * 2)
            .max(pill_min_w);
        let dw = measure_text_width(desc, TextStyle::UiRegular, scale).ceil() as i32
            + (6.0 * scale).round() as i32;
        pill_widths[i] = kw;
        key_col_w = key_col_w.max(kw);
        desc_col_w = desc_col_w.max(dw);
    }

    let panel_w = pad_x * 2 + key_col_w + col_gap + desc_col_w;
    let panel_h = pad_y * 2 + rows.len() as i32 * row_h + (rows.len() as i32 - 1) * row_gap;

    let mut avoid = Vec::with_capacity(3);
    if let Some(sel) = session.selection.and_then(|s| s.intersect(&mb)) {
        avoid.push(PhysicalRect::new(
            sel.x - mb.x,
            sel.y - mb.y,
            sel.width,
            sel.height,
        ));
    }
    if let Some(bar) = session
        .toolbar_layout()
        .and_then(|l| l.bar_rect.intersect(&mb))
    {
        avoid.push(PhysicalRect::new(
            bar.x - mb.x,
            bar.y - mb.y,
            bar.width,
            bar.height,
        ));
    }
    if let Some(mag) = magnifier_rect {
        avoid.push(mag);
    }

    let cursor_local = PhysicalPoint::new(session.cursor.x - mb.x, session.cursor.y - mb.y);
    let panel_rect = compute_shortcut_guide_rect(
        mb.width as i32,
        mb.height as i32,
        cursor_local,
        &avoid,
        panel_w,
        panel_h,
        scale,
    )?;

    Some(ShortcutGuideLayout {
        panel_rect,
        rows,
        pill_widths,
        pad_x,
        pad_y,
        row_h,
        row_gap,
        pill_h,
        pill_radius,
        col_gap,
        key_col_w,
        desc_col_w,
    })
}

pub(super) fn draw_shortcut_guide(
    surface: &mut Surface<'_>,
    session: &CaptureSession,
    mb: PhysicalRect,
    scale: f32,
    magnifier_rect: Option<PhysicalRect>,
    texts: &mut Vec<TextRun>,
) {
    if let Some(gl) = compute_shortcut_guide_layout(session, mb, scale, magnifier_rect) {
        draw_shortcut_guide_with_layout(surface, &gl, scale, texts);
    }
}

pub(super) fn draw_shortcut_guide_with_layout(
    surface: &mut Surface<'_>,
    gl: &ShortcutGuideLayout,
    scale: f32,
    texts: &mut Vec<TextRun>,
) {
    let panel_rect = gl.panel_rect;
    let radius = 12.0 * scale;
    let card_bg = Rgba::new(0x0E, 0x10, 0x14, 0xE6);
    let keycap_bg = Rgba::new(0xF6, 0xF7, 0xF9, 0xFF);

    surface.draw_soft_shadow(panel_rect, radius, (4.0 * scale).round() as i32);
    surface.fill_rounded_rect(panel_rect, radius, card_bg);
    surface.stroke_rounded_rect(panel_rect, radius, 1.0, GLASS_BORDER);

    let key_col_right = panel_rect.x + gl.pad_x + gl.key_col_w;
    let desc_x = key_col_right + gl.col_gap;
    let mut y = panel_rect.y + gl.pad_y;

    for (i, &(key, desc)) in gl.rows.iter().enumerate() {
        let kw = gl.pill_widths[i];
        let pill_rect = PhysicalRect::new(
            key_col_right - kw,
            y + (gl.row_h - gl.pill_h) / 2,
            kw as u32,
            gl.pill_h as u32,
        );
        surface.fill_rounded_rect(pill_rect, gl.pill_radius, keycap_bg);

        texts.push(TextRun {
            x: pill_rect.x,
            y: pill_rect.y,
            width: kw,
            height: gl.pill_h,
            text: key.into(),
            style: TextStyle::UiSemibold,
            align: TextAlign::Center,
            color: TOOLBAR_ICON,
        });
        texts.push(TextRun {
            x: desc_x,
            y,
            width: gl.desc_col_w,
            height: gl.row_h,
            text: desc.into(),
            style: TextStyle::UiRegular,
            align: TextAlign::Left,
            color: TEXT_PRIMARY,
        });
        y += gl.row_h + gl.row_gap;
    }
}

pub(super) fn magnifier_panel_rect(
    session: &CaptureSession,
    mb: PhysicalRect,
    scale: f32,
) -> PhysicalRect {
    const GRID: i32 = 11;
    let pad = (10.0 * scale).round() as i32;
    let cell = (13.0 * scale).round() as i32;
    let loupe_size = GRID * cell;
    let panel_w = (loupe_size + pad * 2).max((196.0 * scale).round() as i32);
    let info_h = (76.0 * scale).round() as i32;
    let panel_h = pad + loupe_size + info_h;

    let cx = session.cursor.x - mb.x;
    let cy = session.cursor.y - mb.y;
    let offset = (20.0 * scale).round() as i32;

    let px = if cx + offset + panel_w + 8 <= mb.width as i32 {
        cx + offset
    } else {
        (cx - offset - panel_w).max(8)
    };
    let py = if cy + offset + panel_h + 8 <= mb.height as i32 {
        cy + offset
    } else {
        (cy - offset - panel_h).max(8)
    };
    PhysicalRect::new(px, py, panel_w as u32, panel_h as u32)
}

pub(super) fn draw_magnifier(
    surface: &mut Surface<'_>,
    session: &CaptureSession,
    _mb: PhysicalRect,
    panel_rect: PhysicalRect,
    scale: f32,
    texts: &mut Vec<TextRun>,
) {
    const GRID: i32 = 11;
    const HALF_GRID: i32 = GRID / 2;

    let pad = (10.0 * scale).round() as i32;
    let cell = (13.0 * scale).round() as i32;
    let loupe_size = GRID * cell;
    let panel_w = panel_rect.width as i32;
    let px = panel_rect.x;
    let py = panel_rect.y;
    let radius = 10.0 * scale;

    surface.draw_soft_shadow(panel_rect, radius, (4.0 * scale).round() as i32);
    surface.fill_rounded_rect(panel_rect, radius, GLASS_BG);

    let loupe_x = px + (panel_w - loupe_size) / 2;
    let loupe_y = py + pad;

    for gy in -HALF_GRID..=HALF_GRID {
        for gx in -HALF_GRID..=HALF_GRID {
            let sample_pt = PhysicalPoint::new(session.cursor.x + gx, session.cursor.y + gy);
            let sample = session
                .snapshot
                .pixel_at_global(sample_pt)
                .unwrap_or(Rgba::new(0, 0, 0, 255));
            let cell_x = loupe_x + (gx + HALF_GRID) * cell;
            let cell_y = loupe_y + (gy + HALF_GRID) * cell;
            surface.fill_rect(cell_x, cell_y, cell, cell, sample);
        }
    }

    let grid_color = Rgba::new(255, 255, 255, 22);
    for i in 1..GRID {
        surface.fill_rect(loupe_x + i * cell, loupe_y, 1, loupe_size, grid_color);
        surface.fill_rect(loupe_x, loupe_y + i * cell, loupe_size, 1, grid_color);
    }

    let center_x = loupe_x + HALF_GRID * cell;
    let center_y = loupe_y + HALF_GRID * cell;
    let mid_x = center_x + cell / 2;
    let mid_y = center_y + cell / 2;
    surface.fill_rect(loupe_x, mid_y, center_x - loupe_x, 1, ACCENT_SOFT);
    surface.fill_rect(
        center_x + cell,
        mid_y,
        loupe_x + loupe_size - (center_x + cell),
        1,
        ACCENT_SOFT,
    );
    surface.fill_rect(mid_x, loupe_y, 1, center_y - loupe_y, ACCENT_SOFT);
    surface.fill_rect(
        mid_x,
        center_y + cell,
        1,
        loupe_y + loupe_size - (center_y + cell),
        ACCENT_SOFT,
    );

    surface.stroke_rect(
        center_x,
        center_y,
        cell,
        cell,
        (1.5 * scale).round().max(1.0) as i32,
        ACCENT,
    );
    surface.stroke_rect(loupe_x, loupe_y, loupe_size, loupe_size, 1, GLASS_BORDER);
    surface.stroke_rounded_rect(panel_rect, radius, 1.0, GLASS_BORDER);

    let info_top = loupe_y + loupe_size + (8.0 * scale).round() as i32;
    let color = session.current_color().unwrap_or_default();
    let color_str = session.formatted_color().unwrap_or_default();

    let swatch_r = 6.5 * scale;
    let swatch_cx = (px + pad) as f32 + swatch_r;
    let swatch_cy = info_top as f32 + 10.0 * scale;
    surface.fill_circle(swatch_cx, swatch_cy, swatch_r, color);
    surface.stroke_circle(
        swatch_cx,
        swatch_cy,
        swatch_r,
        1.0,
        Rgba::new(255, 255, 255, 160),
    );

    let text_x = px + pad + (swatch_r * 2.0 + 8.0 * scale).round() as i32;
    let text_w = panel_w - (text_x - px) - pad;
    texts.push(TextRun {
        x: text_x,
        y: info_top,
        width: text_w,
        height: (20.0 * scale).round() as i32,
        text: color_str,
        style: TextStyle::MonoSemibold,
        align: TextAlign::Left,
        color: TEXT_PRIMARY,
    });

    let coord_y = info_top + (20.0 * scale).round() as i32;
    texts.push(TextRun {
        x: px + pad,
        y: coord_y,
        width: panel_w - pad * 2,
        height: (18.0 * scale).round() as i32,
        text: format!("POS  {}, {}", session.cursor.x, session.cursor.y),
        style: TextStyle::MonoRegular,
        align: TextAlign::Left,
        color: TEXT_SECONDARY,
    });

    let div_y = coord_y + (21.0 * scale).round() as i32;
    surface.fill_rect(px + pad, div_y, panel_w - pad * 2, 1, GLASS_DIVIDER);

    texts.push(TextRun {
        x: px + pad,
        y: div_y + (4.0 * scale).round() as i32,
        width: panel_w - pad * 2,
        height: (16.0 * scale).round() as i32,
        text: "Shift 切换 · C 取色 · Ctrl+S 保存".into(),
        style: TextStyle::UiCaption,
        align: TextAlign::Center,
        color: TEXT_HINT,
    });
}

/// 屏幕像素标尺：未框选时绘制全屏十字测距线与顶/左侧像素刻度条；框选后沿选区上/左边缘标出相对像素刻度。
pub(super) fn draw_pixel_ruler(
    surface: &mut Surface<'_>,
    session: &CaptureSession,
    mb: PhysicalRect,
    scale: f32,
    texts: &mut Vec<TextRun>,
) {
    let mw = mb.width as i32;
    let mh = mb.height as i32;
    let strip = (20.0 * scale).round() as i32;
    let bg = Rgba::new(15, 23, 42, 215);
    let tick_minor = Rgba::new(203, 213, 225, 165);
    let tick_major = Rgba::new(248, 250, 252, 240);
    let guide_line = Rgba::new(56, 189, 248, 175);

    if let Some(sel) = session.selection.and_then(|s| s.intersect(&mb)) {
        let sx = sel.x - mb.x;
        let sy = sel.y - mb.y;
        let sw = sel.width as i32;
        let sh = sel.height as i32;

        // 顶部水平像素标尺条
        let top_y = if sy >= strip + 4 {
            sy - strip - 2
        } else {
            sy + 2
        };
        surface.fill_rect(sx, top_y, sw, strip, bg);
        let mut x = 0;
        while x <= sw {
            let major = x % 100 == 0;
            let mid = x % 50 == 0;
            let len = if major {
                (10.0 * scale).round() as i32
            } else if mid {
                (7.0 * scale).round() as i32
            } else {
                (4.0 * scale).round() as i32
            };
            surface.fill_rect(
                sx + x,
                top_y + strip - len,
                1,
                len,
                if major { tick_major } else { tick_minor },
            );
            if major && x + 28 < sw {
                texts.push(TextRun {
                    x: sx + x + 3,
                    y: top_y + 1,
                    width: (36.0 * scale).round() as i32,
                    height: (12.0 * scale).round() as i32,
                    text: x.to_string(),
                    style: TextStyle::MonoRegular,
                    align: TextAlign::Left,
                    color: TEXT_PRIMARY,
                });
            }
            x += 10;
        }

        // 左侧垂直像素标尺条
        let left_x = if sx >= strip + 4 {
            sx - strip - 2
        } else {
            sx + 2
        };
        surface.fill_rect(left_x, sy, strip, sh, bg);
        let mut y = 0;
        while y <= sh {
            let major = y % 100 == 0;
            let mid = y % 50 == 0;
            let len = if major {
                (10.0 * scale).round() as i32
            } else if mid {
                (7.0 * scale).round() as i32
            } else {
                (4.0 * scale).round() as i32
            };
            surface.fill_rect(
                left_x + strip - len,
                sy + y,
                len,
                1,
                if major { tick_major } else { tick_minor },
            );
            if major && y > 0 && y + 14 < sh {
                texts.push(TextRun {
                    x: left_x + 1,
                    y: sy + y + 2,
                    width: strip - 2,
                    height: (12.0 * scale).round() as i32,
                    text: y.to_string(),
                    style: TextStyle::MonoRegular,
                    align: TextAlign::Left,
                    color: TEXT_PRIMARY,
                });
            }
            y += 10;
        }
    } else if mb.contains(session.cursor) {
        let cx = session.cursor.x - mb.x;
        let cy = session.cursor.y - mb.y;

        // 全屏十字准星测距参考线
        surface.fill_rect(0, cy, mw, 1, guide_line);
        surface.fill_rect(cx, 0, 1, mh, guide_line);

        // 屏幕顶部与左侧全局像素标尺
        surface.fill_rect(0, 0, mw, strip, bg);
        surface.fill_rect(0, strip, strip, (mh - strip).max(0), bg);
        let mut x = 0;
        while x < mw {
            let major = x % 100 == 0;
            let mid = x % 50 == 0;
            let len = if major {
                (10.0 * scale).round() as i32
            } else if mid {
                (7.0 * scale).round() as i32
            } else {
                (4.0 * scale).round() as i32
            };
            surface.fill_rect(
                x,
                strip - len,
                1,
                len,
                if major { tick_major } else { tick_minor },
            );
            if major && x > 0 && x + 36 < mw {
                texts.push(TextRun {
                    x: x + 3,
                    y: 1,
                    width: (36.0 * scale).round() as i32,
                    height: (12.0 * scale).round() as i32,
                    text: x.to_string(),
                    style: TextStyle::MonoRegular,
                    align: TextAlign::Left,
                    color: TEXT_PRIMARY,
                });
            }
            x += 10;
        }
        let mut y = 0;
        while y < mh {
            let major = y % 100 == 0;
            let mid = y % 50 == 0;
            let len = if major {
                (10.0 * scale).round() as i32
            } else if mid {
                (7.0 * scale).round() as i32
            } else {
                (4.0 * scale).round() as i32
            };
            surface.fill_rect(
                strip - len,
                y,
                len,
                1,
                if major { tick_major } else { tick_minor },
            );
            y += 10;
        }
        // 高亮当前光标在标尺上的投影刻度
        surface.fill_rect(cx - 1, 0, 3, strip, ACCENT);
        surface.fill_rect(0, cy - 1, strip, 3, ACCENT);
    }
}

pub(super) fn collect_qr_bar_bounds(
    layout: &QrBarLayout,
    mb: PhysicalRect,
    scale: f32,
    mon_local: PhysicalRect,
    out: &mut Vec<PhysicalRect>,
) {
    let local = PhysicalRect::new(
        layout.bar_rect.x - mb.x,
        layout.bar_rect.y - mb.y,
        layout.bar_rect.width,
        layout.bar_rect.height,
    );
    push_clamped(
        out,
        shadow_bounds(local, (3.0 * scale).round() as i32),
        mon_local,
    );
}

fn truncate_single_line(text: &str, max_width: f32, style: TextStyle, scale: f32) -> String {
    let single = text.replace(['\r', '\n', '\t'], " ");
    if measure_text_width(&single, style, scale) <= max_width {
        return single;
    }
    let ellipsis = "…";
    let ell_w = measure_text_width(ellipsis, style, scale);
    let budget = (max_width - ell_w).max(0.0);
    let mut out = String::new();
    for ch in single.chars() {
        out.push(ch);
        if measure_text_width(&out, style, scale) > budget {
            out.pop();
            break;
        }
    }
    out.push('…');
    out
}

pub(super) fn draw_qr_bar(
    surface: &mut Surface<'_>,
    session: &CaptureSession,
    layout: &QrBarLayout,
    mb: PhysicalRect,
    scale: f32,
    texts: &mut Vec<TextRun>,
) {
    if layout.bar_rect.intersect(&mb).is_none() {
        return;
    }
    let Some(qr) = session.current_qr() else {
        return;
    };
    let to_local = |r: PhysicalRect| PhysicalRect::new(r.x - mb.x, r.y - mb.y, r.width, r.height);
    let bar = to_local(layout.bar_rect);
    let radius = 9.0 * scale;

    surface.draw_soft_shadow(bar, radius, (3.0 * scale).round() as i32);
    surface.fill_rounded_rect(bar, radius, TOOLBAR_BG);
    surface.stroke_rounded_rect(bar, radius, 1.0, TOOLBAR_BORDER);

    draw_qr_icon(
        surface,
        (layout.icon_cx - mb.x) as f32,
        (layout.icon_cy - mb.y) as f32,
        17.0 * scale,
        ACCENT,
    );

    let text_local = to_local(layout.text_rect);
    let preview = truncate_single_line(
        &qr.text,
        (text_local.width as f32 - 2.0).max(24.0),
        TextStyle::UiRegular,
        scale,
    );
    texts.push(TextRun {
        x: text_local.x,
        y: text_local.y,
        width: text_local.width as i32,
        height: text_local.height as i32,
        text: preview,
        style: TextStyle::UiRegular,
        align: TextAlign::Left,
        color: TOOLBAR_ICON,
    });

    let btn_r = 6.0 * scale;
    if let (Some(pr), Some(cr), Some(nr)) = (layout.prev_rect, layout.count_rect, layout.next_rect)
    {
        let pr_l = to_local(pr);
        let cr_l = to_local(cr);
        let nr_l = to_local(nr);
        if session.hovered_qr == Some(QrBarAction::Prev) {
            surface.fill_rounded_rect(pr_l, btn_r, TOOLBAR_HOVER);
        }
        if session.hovered_qr == Some(QrBarAction::Next) {
            surface.fill_rounded_rect(nr_l, btn_r, TOOLBAR_HOVER);
        }
        texts.push(TextRun {
            x: pr_l.x,
            y: pr_l.y,
            width: pr_l.width as i32,
            height: pr_l.height as i32,
            text: "‹".into(),
            style: TextStyle::UiSemibold,
            align: TextAlign::Center,
            color: TOOLBAR_ICON,
        });
        texts.push(TextRun {
            x: cr_l.x,
            y: cr_l.y,
            width: cr_l.width as i32,
            height: cr_l.height as i32,
            text: format!("{}/{}", session.qr_index + 1, session.qr_results.len()),
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: Rgba::new(0x64, 0x74, 0x8B, 0xFF),
        });
        texts.push(TextRun {
            x: nr_l.x,
            y: nr_l.y,
            width: nr_l.width as i32,
            height: nr_l.height as i32,
            text: "›".into(),
            style: TextStyle::UiSemibold,
            align: TextAlign::Center,
            color: TOOLBAR_ICON,
        });
    }

    let copy_l = to_local(layout.copy_rect);
    let copy_hovered = session.hovered_qr == Some(QrBarAction::Copy);
    let (copy_bg, copy_fg, copy_label) = if session.qr_copied {
        (SUCCESS_SOFT, SUCCESS_GREEN, "已复制")
    } else if !qr.is_url {
        let bg = if copy_hovered {
            Rgba::new(0x16, 0x5D, 0xDF, 0xFF)
        } else {
            ACCENT
        };
        (bg, WHITE, "复制")
    } else {
        let bg = if copy_hovered {
            TOOLBAR_HOVER
        } else {
            Rgba::new(0xF1, 0xF5, 0xF9, 0xFF)
        };
        (bg, TOOLBAR_ICON, "复制")
    };
    surface.fill_rounded_rect(copy_l, btn_r, copy_bg);
    texts.push(TextRun {
        x: copy_l.x,
        y: copy_l.y,
        width: copy_l.width as i32,
        height: copy_l.height as i32,
        text: copy_label.into(),
        style: TextStyle::UiCaption,
        align: TextAlign::Center,
        color: copy_fg,
    });

    if let Some(open_r) = layout.open_rect {
        let open_l = to_local(open_r);
        let open_bg = if session.hovered_qr == Some(QrBarAction::OpenUrl) {
            Rgba::new(0x16, 0x5D, 0xDF, 0xFF)
        } else {
            ACCENT
        };
        surface.fill_rounded_rect(open_l, btn_r, open_bg);
        texts.push(TextRun {
            x: open_l.x,
            y: open_l.y,
            width: open_l.width as i32,
            height: open_l.height as i32,
            text: "打开链接".into(),
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: WHITE,
        });
    }

    let dismiss_l = to_local(layout.dismiss_rect);
    let dismiss_hovered = session.hovered_qr == Some(QrBarAction::Dismiss);
    if dismiss_hovered {
        surface.fill_rounded_rect(dismiss_l, btn_r, TOOLBAR_HOVER);
    }
    draw_toolbar_icon_sized(
        surface,
        ToolbarAction::Cancel,
        dismiss_l.x as f32 + dismiss_l.width as f32 * 0.5,
        dismiss_l.y as f32 + dismiss_l.height as f32 * 0.5,
        13.0 * scale,
        if dismiss_hovered {
            TOOLBAR_ICON
        } else {
            TEXT_HINT
        },
    );
}

pub(super) fn collect_size_editor_bounds(
    editor: &SizeEditorState,
    mb: PhysicalRect,
    mon_local: PhysicalRect,
    out: &mut Vec<PhysicalRect>,
) {
    let pr = editor.layout().panel_rect;
    let local = PhysicalRect::new(pr.x - mb.x, pr.y - mb.y, pr.width, pr.height);
    push_clamped(
        out,
        shadow_bounds(local, (4.0 * editor.scale).round() as i32),
        mon_local,
    );
}

pub(super) fn draw_size_editor(
    surface: &mut Surface<'_>,
    editor: &SizeEditorState,
    mb: PhysicalRect,
    texts: &mut Vec<TextRun>,
) {
    let layout = editor.layout();
    if layout.panel_rect.intersect(&mb).is_none() {
        return;
    }
    let s = editor.scale;
    let to_local = |r: PhysicalRect| PhysicalRect::new(r.x - mb.x, r.y - mb.y, r.width, r.height);
    let panel = to_local(layout.panel_rect);
    let radius = 9.0 * s;

    surface.draw_soft_shadow(panel, radius, (4.0 * s).round() as i32);
    surface.fill_rounded_rect(panel, radius, TOOLBAR_BG);
    surface.stroke_rounded_rect(panel, radius, 1.0, TOOLBAR_BORDER);

    // W × H 中间的乘号
    let times_l = to_local(layout.times_rect);
    texts.push(TextRun {
        x: times_l.x,
        y: times_l.y,
        width: times_l.width as i32,
        height: times_l.height as i32,
        text: "×".into(),
        style: TextStyle::UiRegular,
        align: TextAlign::Center,
        color: Rgba::new(0x94, 0xA3, 0xB8, 0xFF),
    });

    // 宽高组与坐标组之间的细竖分割线
    let div_pad_y = (8.0 * s).round() as i32;
    surface.fill_rect(
        layout.divider_x - mb.x,
        panel.y + div_pad_y,
        1,
        (panel.height as i32 - div_pad_y * 2).max(4),
        TOOLBAR_BORDER,
    );

    let input_r = 5.5 * s;
    let sel_pad_y = (4.0 * s).round() as i32;
    let caret_pad_y = (5.0 * s).round() as i32;
    let caret_w = (1.5 * s).round().max(1.0) as i32;

    for fl in layout.fields {
        let field = fl.field;
        let box_l = to_local(fl.box_rect);
        let pref_l = to_local(fl.prefix_rect);
        let text_l = to_local(fl.text_rect);
        let focused = editor.focus == field;
        let hovered = editor.hovered == Some(SizeEditorHit::Field(field));

        if focused {
            surface.stroke_rounded_rect(
                expand_rect(box_l, 1),
                input_r + 1.0,
                2.0,
                Rgba::new(0x25, 0x89, 0xFF, 0x36),
            );
            surface.fill_rounded_rect(box_l, input_r, WHITE);
            surface.stroke_rounded_rect(box_l, input_r, 1.5, ACCENT);
        } else {
            let bg = if hovered {
                Rgba::new(0xE8, 0xEE, 0xF5, 0xFF)
            } else {
                Rgba::new(0xF1, 0xF5, 0xF9, 0xFF)
            };
            let border = if hovered {
                Rgba::new(0xCB, 0xD5, 0xE1, 0xFF)
            } else {
                Rgba::new(0xE2, 0xE8, 0xF0, 0xFF)
            };
            surface.fill_rounded_rect(box_l, input_r, bg);
            surface.stroke_rounded_rect(box_l, input_r, 1.0, border);
        }

        // 左侧内嵌字母标签（W / H / X / Y）
        texts.push(TextRun {
            x: pref_l.x,
            y: pref_l.y,
            width: pref_l.width as i32,
            height: pref_l.height as i32,
            text: field.prefix().into(),
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: if focused {
                ACCENT
            } else {
                Rgba::new(0x64, 0x74, 0x8B, 0xFF)
            },
        });

        let raw = editor.field_text(field);
        let tx = text_l.x;
        let ty = text_l.y;
        let tw = text_l.width as i32;
        let th = text_l.height as i32;

        if focused {
            let (sel_start, sel_end) = editor.selection_range();
            if sel_start < sel_end {
                let x0 = tx
                    + measure_text_width(&raw[..sel_start], TextStyle::MonoRegular, s).round()
                        as i32;
                let x1 = tx
                    + measure_text_width(&raw[..sel_end], TextStyle::MonoRegular, s).round() as i32;
                let hl_x0 = (x0 - 1).max(tx - 1);
                let hl_x1 = (x1 + 1).min(text_l.right() + 1);
                let hl_rect = PhysicalRect::new(
                    hl_x0,
                    box_l.y + sel_pad_y,
                    (hl_x1 - hl_x0).max(2) as u32,
                    (box_l.height as i32 - sel_pad_y * 2).max(4) as u32,
                );
                surface.fill_rounded_rect(hl_rect, 3.0 * s, ACCENT);

                if sel_start > 0 {
                    texts.push(TextRun {
                        x: tx,
                        y: ty,
                        width: (x0 - tx + 4).max(4),
                        height: th,
                        text: raw[..sel_start].to_owned(),
                        style: TextStyle::MonoRegular,
                        align: TextAlign::Left,
                        color: TOOLBAR_ICON,
                    });
                }
                texts.push(TextRun {
                    x: x0,
                    y: ty,
                    width: (text_l.right() - x0 + 4).max(4),
                    height: th,
                    text: raw[sel_start..sel_end].to_owned(),
                    style: TextStyle::MonoRegular,
                    align: TextAlign::Left,
                    color: WHITE,
                });
                if sel_end < raw.len() {
                    texts.push(TextRun {
                        x: x1,
                        y: ty,
                        width: (text_l.right() - x1 + 4).max(4),
                        height: th,
                        text: raw[sel_end..].to_owned(),
                        style: TextStyle::MonoRegular,
                        align: TextAlign::Left,
                        color: TOOLBAR_ICON,
                    });
                }
            } else {
                if !raw.is_empty() {
                    texts.push(TextRun {
                        x: tx,
                        y: ty,
                        width: tw,
                        height: th,
                        text: raw.to_owned(),
                        style: TextStyle::MonoRegular,
                        align: TextAlign::Left,
                        color: TOOLBAR_ICON,
                    });
                }
                let caret_x = (tx
                    + measure_text_width(&raw[..sel_start], TextStyle::MonoRegular, s).round()
                        as i32)
                    .min(text_l.right());
                surface.fill_rect(
                    caret_x,
                    box_l.y + caret_pad_y,
                    caret_w,
                    (box_l.height as i32 - caret_pad_y * 2).max(6),
                    ACCENT,
                );
            }
        } else if !raw.is_empty() {
            texts.push(TextRun {
                x: tx,
                y: ty,
                width: tw,
                height: th,
                text: raw.to_owned(),
                style: TextStyle::MonoRegular,
                align: TextAlign::Left,
                color: TOOLBAR_ICON,
            });
        }
    }

    // 右侧紧凑确认 ✓ 按钮
    let confirm_l = to_local(layout.confirm_rect);
    let confirm_hov = editor.hovered == Some(SizeEditorHit::ConfirmBtn);
    let (confirm_bg, confirm_fg) = if confirm_hov {
        (ACCENT, WHITE)
    } else {
        (ACCENT_SOFT, ACCENT)
    };
    surface.fill_rounded_rect(confirm_l, input_r, confirm_bg);
    draw_checkmark_icon(
        surface,
        confirm_l.x as f32 + confirm_l.width as f32 * 0.5,
        confirm_l.y as f32 + confirm_l.height as f32 * 0.5,
        14.0 * s,
        confirm_fg,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_guide_defaults_bottom_left_and_dodges_upward() {
        let pw = 320;
        let ph = 340;
        // 鼠标在屏幕中央时默认位于左下角
        let default_rc =
            compute_shortcut_guide_rect(1920, 1080, PhysicalPoint::new(960, 540), &[], pw, ph, 1.0)
                .unwrap();
        assert_eq!(default_rc.x, 18);
        assert_eq!(default_rc.y, 1080 - 18 - ph);

        // 鼠标靠近/进入左下角区域时自动移至左上角
        let dodged_up =
            compute_shortcut_guide_rect(1920, 1080, PhysicalPoint::new(120, 900), &[], pw, ph, 1.0)
                .unwrap();
        assert_eq!(dodged_up.x, 18);
        assert_eq!(dodged_up.y, 18);

        // 左侧上下均被选区占据时自动避让至右下角
        let left_half = PhysicalRect::new(0, 0, 500, 1080);
        let dodged_right = compute_shortcut_guide_rect(
            1920,
            1080,
            PhysicalPoint::new(400, 400),
            &[left_half],
            pw,
            ph,
            1.0,
        )
        .unwrap();
        assert_eq!(dodged_right.x, 1920 - 18 - pw);
        assert_eq!(dodged_right.y, 1080 - 18 - ph);
    }
}
