//! 键鼠提示实时透明浮窗与视频帧统一合成渲染器。
//!
//! 职责边界：
//! - 维护可跨线程共享的 DirectWrite 灰度字形遮罩缓存 [`HudGlyphCache`]；
//! - 统一实现点击波纹与按键胶囊的双模式绘制（`premultiplied=true` 供屏幕分层浮窗，
//!   `premultiplied=false` 供后台录制线程直接写入视频帧）；
//! - 管理屏幕顶层点击穿透浮窗 [`InputHudOverlay`]，并通过 `WDA_EXCLUDEFROMCAPTURE`
//!   避免实景浮窗与视频帧绘制产生双重叠影。

use std::collections::HashMap;
use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, Once};
use std::time::Instant;

use rustpin_core::{CapturedFrame, PhysicalRect, Rgba};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, ShowWindow,
    UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA,
    WM_ERASEBKGND, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::floating_ui::exclude_window_from_capture;

use crate::text::rasterize_text_mask;
use crate::theme::WHITE;

use super::hud_state::{ClickButton, HudSnapshot, KEY_LIFETIME_MS, RIPPLE_LIFETIME_MS};

const HUD_OVERLAY_CLASS: windows::core::PCWSTR = w!("RustPin.RecordHudOverlay");
static REGISTER_HUD_CLASS: Once = Once::new();
const MAX_GLYPH_CACHE_ENTRIES: usize = 128;

pub(super) struct GlyphMask {
    pub(super) w: usize,
    pub(super) h: usize,
    pub(super) alpha: Vec<u8>,
}

/// 跨 UI 线程与后台录屏线程共享的 DirectWrite 灰度按键字形缓存。
pub(super) struct HudGlyphCache {
    entries: Mutex<HashMap<(String, i32), Arc<GlyphMask>>>,
}

impl HudGlyphCache {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(HashMap::with_capacity(32)),
        })
    }

    pub(super) fn get_or_rasterize(&self, text: &str, font_px: i32) -> Option<Arc<GlyphMask>> {
        let key = (text.to_string(), font_px);
        if let Ok(map) = self.entries.lock() {
            if let Some(cached) = map.get(&key) {
                return Some(Arc::clone(cached));
            }
        }
        let (alpha, w, h) = rasterize_text_mask(text, font_px, true, false, true)?;
        let mask = Arc::new(GlyphMask { w, h, alpha });
        if let Ok(mut map) = self.entries.lock() {
            if map.len() >= MAX_GLYPH_CACHE_ENTRIES {
                map.clear();
            }
            map.insert(key, Arc::clone(&mask));
        }
        Some(mask)
    }
}

/// 实时透明点击穿透 HUD 浮窗（贴合录屏选区，录制前/录制中按键与点击立即可见）。
pub(super) struct InputHudOverlay {
    hwnd: HWND,
    rect: PhysicalRect,
    scale: f32,
    excluded_from_capture: bool,
    mem_dc: HDC,
    bitmap: HBITMAP,
    prev_bmp: HGDIOBJ,
    bits: *mut u8,
    byte_len: usize,
    visible: bool,
    prev_dirty: Vec<PhysicalRect>,
}

impl InputHudOverlay {
    pub(super) fn new(rect: PhysicalRect, scale: f32) -> Option<Self> {
        if rect.is_empty() {
            return None;
        }
        let hinstance = unsafe { GetModuleHandleW(None).ok()? };
        REGISTER_HUD_CLASS.call_once(|| {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(hud_overlay_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: HUD_OVERLAY_CLASS,
                ..Default::default()
            };
            unsafe {
                RegisterClassW(&wc);
            }
        });

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW,
                HUD_OVERLAY_CLASS,
                w!(""),
                WS_POPUP,
                rect.x,
                rect.y,
                rect.width as i32,
                rect.height as i32,
                None,
                None,
                hinstance,
                None,
            )
            .ok()?
        };

        // 优先从抓屏流中排除实时浮窗（仅在 Win10 2004+ 启用，避免旧版 Win10 退化为纯黑遮罩）。
        let excluded_from_capture = exclude_window_from_capture(hwnd);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: rect.width as i32,
                biHeight: -(rect.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        unsafe {
            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(screen_dc);
            ReleaseDC(None, screen_dc);
            if mem_dc.is_invalid() {
                let _ = DestroyWindow(hwnd);
                return None;
            }
            let mut bits = null_mut();
            let Ok(bitmap) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(mem_dc);
                let _ = DestroyWindow(hwnd);
                return None;
            };
            let prev_bmp = SelectObject(mem_dc, bitmap);
            let byte_len = (rect.width as usize) * (rect.height as usize) * 4;
            std::ptr::write_bytes(bits as *mut u8, 0, byte_len);

            Some(Self {
                hwnd,
                rect,
                scale,
                excluded_from_capture,
                mem_dc,
                bitmap,
                prev_bmp,
                bits: bits as *mut u8,
                byte_len,
                visible: false,
                prev_dirty: Vec::with_capacity(8),
            })
        }
    }

    /// 若系统支持 `WDA_EXCLUDEFROMCAPTURE`，则由后台录制线程把相同 HUD 烧录进视频帧；
    /// 否则 GDI `CAPTUREBLT` 会自动捕获本实时浮窗，录制线程无需重复绘制。
    pub(super) const fn should_burn_into_frames(&self) -> bool {
        self.excluded_from_capture
    }

    /// 根据最新 HUD 快照刷新屏幕实时透明浮窗；无动画内容时自动隐藏并保持零 CPU 占用。
    pub(super) fn sync(&mut self, snapshot: &HudSnapshot, glyphs: &HudGlyphCache, now: Instant) {
        if snapshot.is_empty() {
            if self.visible {
                self.clear_prev_dirty();
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
                self.visible = false;
            }
            return;
        }

        self.clear_prev_dirty();
        let buf = unsafe { std::slice::from_raw_parts_mut(self.bits, self.byte_len) };
        self.prev_dirty = render_hud_onto_bgra(
            buf,
            self.rect.width as usize,
            self.rect.height as usize,
            true,
            snapshot,
            glyphs,
            self.scale,
            now,
        );

        unsafe {
            if !self.visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.visible = true;
            }
            let pt_dst = POINT {
                x: self.rect.x,
                y: self.rect.y,
            };
            let size = SIZE {
                cx: self.rect.width as i32,
                cy: self.rect.height as i32,
            };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&pt_dst),
                Some(&size),
                self.mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }

    pub(super) fn hide(&mut self) {
        if self.visible {
            self.clear_prev_dirty();
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }

    fn clear_prev_dirty(&mut self) {
        if self.prev_dirty.is_empty() {
            return;
        }
        let w = self.rect.width as i32;
        let h = self.rect.height as i32;
        let buf = unsafe { std::slice::from_raw_parts_mut(self.bits, self.byte_len) };
        for r in self.prev_dirty.drain(..) {
            let x0 = r.x.max(0);
            let y0 = r.y.max(0);
            let x1 = r.right().min(w);
            let y1 = r.bottom().min(h);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let row_bytes = (x1 - x0) as usize * 4;
            for y in y0..y1 {
                let off = (y as usize * w as usize + x0 as usize) * 4;
                buf[off..off + row_bytes].fill(0);
            }
        }
    }
}

impl Drop for InputHudOverlay {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.prev_bmp);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn hud_overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 将 HUD 快照直接叠加到待编码的不透明视频帧（供后台录制线程调用）。
pub(super) fn draw_hud_onto_frame(
    frame: &mut CapturedFrame,
    snapshot: &HudSnapshot,
    glyphs: &HudGlyphCache,
    scale: f32,
    now: Instant,
) {
    if snapshot.is_empty() {
        return;
    }
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let _ = render_hud_onto_bgra(&mut frame.bgra, w, h, false, snapshot, glyphs, scale, now);
}

/// 统一渲染点击波纹与底部按键胶囊队列，返回本帧触及的局部脏区（便于分层浮窗增量清零）。
#[allow(clippy::too_many_arguments)]
fn render_hud_onto_bgra(
    bgra: &mut [u8],
    width: usize,
    height: usize,
    premultiplied: bool,
    snapshot: &HudSnapshot,
    glyphs: &HudGlyphCache,
    scale: f32,
    now: Instant,
) -> Vec<PhysicalRect> {
    let mut dirty = Vec::with_capacity(snapshot.ripples.len() + snapshot.keys.len());
    if width < 24 || height < 24 {
        return dirty;
    }

    let mut canvas = HudCanvas {
        width,
        height,
        bgra,
        premultiplied,
    };

    // 1. 鼠标点击波纹（左键主题蓝、右键琥珀橙、中键翡翠绿）
    let ripple_secs = RIPPLE_LIFETIME_MS as f32 / 1000.0;
    for r in &snapshot.ripples {
        let p =
            (now.saturating_duration_since(r.created).as_secs_f32() / ripple_secs).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - p) * (1.0 - p);
        let alpha = ((1.0 - p) * 230.0).round() as u8;
        let (cr, cg, cb) = match r.button {
            ClickButton::Left => (37, 137, 255),
            ClickButton::Right => (245, 158, 11),
            ClickButton::Middle => (16, 185, 129),
        };
        let outer_r = (8.0 + ease * 24.0) * scale;
        let inner_r = (5.0 * (1.0 - p * 0.45)) * scale;
        let ring_w = (2.6 * scale).max(1.8);
        canvas.stroke_circle(r.x, r.y, outer_r, ring_w, Rgba::new(cr, cg, cb, alpha));
        canvas.fill_circle(r.x, r.y, inner_r, Rgba::new(cr, cg, cb, alpha / 2));

        let pad = (outer_r + ring_w + 3.0).ceil() as i32;
        dirty.push(PhysicalRect::new(
            r.x.floor() as i32 - pad,
            r.y.floor() as i32 - pad,
            (pad * 2 + 2) as u32,
            (pad * 2 + 2) as u32,
        ));
    }

    // 2. 底部居中按键胶囊队列（最多同时展示 3 组最近按键，支持连按 ×N 与平滑淡出）
    if snapshot.keys.is_empty() {
        return dirty;
    }

    let font_px = (14.5 * scale).round() as i32;
    let pill_h = (34.0 * scale).round() as i32;
    let pad_x = (14.0 * scale).round() as i32;
    let min_pill_w = (46.0 * scale).round() as i32;
    let gap = (8.0 * scale).round() as i32;
    let bottom_margin = (18.0 * scale).round() as i32;
    if pill_h + bottom_margin + 8 > height as i32 {
        return dirty;
    }

    let mut prepared: Vec<(Option<Arc<GlyphMask>>, i32, f32)> =
        Vec::with_capacity(snapshot.keys.len());
    let key_secs = KEY_LIFETIME_MS as f32 / 1000.0;
    for k in &snapshot.keys {
        let age = now.saturating_duration_since(k.updated).as_secs_f32();
        let fade_in = (age / 0.08).clamp(0.0, 1.0);
        let fade_out = if age > key_secs - 0.32 {
            ((key_secs - age) / 0.32).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let fade = (fade_in * fade_out).clamp(0.0, 1.0);
        let label = k.display_text();
        let mask = glyphs.get_or_rasterize(&label, font_px);
        let text_w = mask
            .as_ref()
            .map(|m| m.w as i32)
            .unwrap_or_else(|| (label.chars().count() as i32) * (9.0 * scale).round() as i32);
        let pw = (text_w + pad_x * 2).max(min_pill_w);
        prepared.push((mask, pw, fade));
    }

    // 若选区较窄导致多组胶囊放不下，自动优先保留最新的按键胶囊
    let max_row_w = (width as i32 - (24.0 * scale).round() as i32).max(min_pill_w);
    let mut start_idx = prepared.len();
    let mut total_w = 0i32;
    for i in (0..prepared.len()).rev() {
        let pw = prepared[i].1.min(max_row_w);
        let next_w = if start_idx == prepared.len() {
            pw
        } else {
            total_w + gap + pw
        };
        if next_w > max_row_w && start_idx < prepared.len() {
            break;
        }
        total_w = next_w;
        start_idx = i;
    }

    let py = height as i32 - pill_h - bottom_margin;
    let mut cx = ((width as i32 - total_w) / 2).max(8);
    let radius = (10.0 * scale).min(pill_h as f32 * 0.5);

    for (mask, raw_pw, fade) in &prepared[start_idx..] {
        let pw = (*raw_pw).min(max_row_w);
        let rc = PhysicalRect::new(cx, py, pw as u32, pill_h as u32);

        // 柔和底影
        let shadow_rc = PhysicalRect::new(
            rc.x - 2,
            rc.y + (2.0 * scale).round() as i32,
            rc.width + 4,
            rc.height + 2,
        );
        canvas.fill_rounded_rect(
            shadow_rc,
            radius + 2.0,
            Rgba::new(0, 0, 0, (68.0 * fade).round() as u8),
        );

        // 深色磨砂胶囊底板 + 细亮描边
        canvas.fill_rounded_rect(
            rc,
            radius,
            Rgba {
                a: (226.0 * fade).round() as u8,
                ..crate::theme::FLOATING_BG
            },
        );
        canvas.stroke_rounded_rect(
            rc,
            radius,
            (1.1 * scale).max(1.0),
            Rgba::new(255, 255, 255, (86.0 * fade).round() as u8),
        );

        if let Some(m) = mask {
            let gx = rc.x + (pw - m.w as i32) / 2;
            let gy = rc.y + (pill_h - m.h as i32) / 2;
            let text_color = Rgba::new(WHITE.r, WHITE.g, WHITE.b, (255.0 * fade).round() as u8);
            canvas.blit_glyph_mask(gx, gy, m, text_color);
        }

        dirty.push(PhysicalRect::new(
            rc.x - 4,
            rc.y - 3,
            rc.width + 8,
            rc.height + (6.0 * scale).round() as u32 + 4,
        ));
        cx += pw + gap;
    }

    dirty
}

/// 支持预乘透明（分层浮窗）与不透明（视频帧）双模式的轻量级 HUD 像素画布。
struct HudCanvas<'a> {
    width: usize,
    height: usize,
    bgra: &'a mut [u8],
    premultiplied: bool,
}

impl HudCanvas<'_> {
    #[inline]
    fn blend_pixel(&mut self, x: i32, y: i32, c: Rgba, cov: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let sa = ((c.a as f32) * cov).round().clamp(0.0, 255.0) as u32;
        if sa == 0 {
            return;
        }
        let idx = (y as usize * self.width + x as usize) * 4;
        let inv = 255 - sa;
        if self.premultiplied {
            let sb = (c.b as u32 * sa + 127) / 255;
            let sg = (c.g as u32 * sa + 127) / 255;
            let sr = (c.r as u32 * sa + 127) / 255;
            self.bgra[idx] = (sb + (self.bgra[idx] as u32 * inv + 127) / 255).min(255) as u8;
            self.bgra[idx + 1] =
                (sg + (self.bgra[idx + 1] as u32 * inv + 127) / 255).min(255) as u8;
            self.bgra[idx + 2] =
                (sr + (self.bgra[idx + 2] as u32 * inv + 127) / 255).min(255) as u8;
            self.bgra[idx + 3] =
                (sa + (self.bgra[idx + 3] as u32 * inv + 127) / 255).min(255) as u8;
        } else {
            self.bgra[idx] = ((c.b as u32 * sa + self.bgra[idx] as u32 * inv + 127) / 255) as u8;
            self.bgra[idx + 1] =
                ((c.g as u32 * sa + self.bgra[idx + 1] as u32 * inv + 127) / 255) as u8;
            self.bgra[idx + 2] =
                ((c.r as u32 * sa + self.bgra[idx + 2] as u32 * inv + 127) / 255) as u8;
            self.bgra[idx + 3] = 255;
        }
    }

    fn fill_rounded_rect(&mut self, r: PhysicalRect, radius: f32, c: Rgba) {
        let x0 = r.x.max(0);
        let y0 = r.y.max(0);
        let x1 = r.right().min(self.width as i32);
        let y1 = r.bottom().min(self.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let cx = r.x as f32 + r.width as f32 * 0.5;
        let cy = r.y as f32 + r.height as f32 * 0.5;
        let hx = r.width as f32 * 0.5 - radius;
        let hy = r.height as f32 * 0.5 - radius;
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

    fn stroke_rounded_rect(&mut self, r: PhysicalRect, radius: f32, thickness: f32, c: Rgba) {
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
        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - hy;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - hx;
                let d = sd_rounded_box(dx, dy, radius);
                let outer = (0.5 - d).clamp(0.0, 1.0);
                let inner = (0.5 - (d + thickness)).clamp(0.0, 1.0);
                let cov = (outer - inner).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, c, cov);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, c: Rgba) {
        let x0 = (cx - radius - 1.5).floor().max(0.0) as i32;
        let y0 = (cy - radius - 1.5).floor().max(0.0) as i32;
        let x1 = (cx + radius + 1.5).ceil().min(self.width as f32) as i32;
        let y1 = (cy + radius + 1.5).ceil().min(self.height as f32) as i32;
        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let cov = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, c, cov);
                }
            }
        }
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, thickness: f32, c: Rgba) {
        let half = thickness * 0.5;
        let outer = radius + half;
        let x0 = (cx - outer - 1.5).floor().max(0.0) as i32;
        let y0 = (cy - outer - 1.5).floor().max(0.0) as i32;
        let x1 = (cx + outer + 1.5).ceil().min(self.width as f32) as i32;
        let y1 = (cy + outer + 1.5).ceil().min(self.height as f32) as i32;
        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dist = (dx.hypot(dy) - radius).abs();
                let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(px, py, c, cov);
                }
            }
        }
    }

    fn blit_glyph_mask(&mut self, dst_x: i32, dst_y: i32, mask: &GlyphMask, color: Rgba) {
        for my in 0..mask.h {
            let py = dst_y + my as i32;
            if py < 0 || py >= self.height as i32 {
                continue;
            }
            let row = my * mask.w;
            for mx in 0..mask.w {
                let a = mask.alpha[row + mx];
                if a == 0 {
                    continue;
                }
                let px = dst_x + mx as i32;
                if px < 0 || px >= self.width as i32 {
                    continue;
                }
                self.blend_pixel(px, py, color, a as f32 / 255.0);
            }
        }
    }
}

#[inline]
fn sd_rounded_box(dx: f32, dy: f32, radius: f32) -> f32 {
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius
}
