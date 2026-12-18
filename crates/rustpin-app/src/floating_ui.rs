use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::OnceLock;

use rustpin_core::{PhysicalPoint, PhysicalRect, Rgba};
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CombineRgn, CreateCompatibleDC, CreateDIBSection, CreateRectRgn,
    CreateRoundRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, FillRect, GetDC,
    GetDeviceCaps, InvalidateRect, ReleaseDC, SelectObject, SetWindowRgn, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HDC,
    LOGPIXELSX, PAINTSTRUCT, RGN_DIFF, RGN_ERROR, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, ReleaseCapture, TrackMouseEvent, UnregisterHotKey,
    HOT_KEY_MODIFIERS, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, GetWindowRect, LoadCursorW,
    LoadImageW, RegisterClassW, SendMessageW, SetCursor, SetWindowDisplayAffinity, SetWindowPos,
    ShowWindow, UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, HTCAPTION, HTTRANSPARENT,
    HWND_TOPMOST, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IMAGE_ICON,
    LR_DEFAULTCOLOR, SM_CXICON, SM_CXSCREEN, SM_CXSMICON, SM_CYICON, SM_CYSCREEN, SM_CYSMICON,
    SWP_NOACTIVATE, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE, WM_ERASEBKGND,
    WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_PAINT, WM_SETICON, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::icons::draw_checkmark_icon;
use crate::render::{draw_chevron, draw_toolbar_grip, Surface};
use crate::text::{measure_text_width, FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    PanelTheme, ToolbarTheme, ACCENT, CONTROL_BORDER, DANGER_BTN_BG, DANGER_BTN_HOVER, TEXT_HINT,
    TOOLBAR_ACTIVE, TOOLBAR_BG, TOOLBAR_BORDER, TOOLBAR_HOVER, TOOLBAR_ICON, TOOLBAR_ICON_DISABLED,
    TOOLTIP_KEY_BG, WHITE,
};

pub(crate) const WM_MOUSELEAVE: u32 = 0x02A3;
const HOLLOW_FRAME_CLASS: windows::core::PCWSTR = w!("RustPin.HollowFrameWindow");
const FLOATING_TOOLTIP_CLASS: windows::core::PCWSTR = w!("RustPin.FloatingTooltipWindow");

#[repr(C)]
struct RtlOsVersionInfoW {
    dw_os_version_info_size: u32,
    dw_major_version: u32,
    dw_minor_version: u32,
    dw_build_number: u32,
    dw_platform_id: u32,
    sz_csd_version: [u16; 128],
}

/// 通过 `ntdll!RtlGetVersion` 查询真实系统版本号，避免未声明兼容清单时版本 API 被系统谎报。
fn query_windows_version() -> Option<(u32, u32)> {
    type FnRtlGetVersion = unsafe extern "system" fn(*mut RtlOsVersionInfoW) -> i32;
    unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let proc = GetProcAddress(ntdll, s!("RtlGetVersion"))?;
        let rtl_get_version: FnRtlGetVersion = std::mem::transmute(proc);
        let mut info = RtlOsVersionInfoW {
            dw_os_version_info_size: size_of::<RtlOsVersionInfoW>() as u32,
            dw_major_version: 0,
            dw_minor_version: 0,
            dw_build_number: 0,
            dw_platform_id: 0,
            sz_csd_version: [0; 128],
        };
        if rtl_get_version(&mut info) == 0 {
            Some((info.dw_major_version, info.dw_build_number))
        } else {
            None
        }
    }
}

/// 判断当前 Windows 版本是否原生支持 `WDA_EXCLUDEFROMCAPTURE`（Windows 10 2004 / Build 19041+）。
///
/// 在更早的 Win10（如 1809 LTSC / 1903 / 1909）上调用 `WDA_EXCLUDEFROMCAPTURE`（0x11）
/// 会退化为 `WDA_MONITOR`（0x01），导致 GDI `BitBlt` 将窗口区域涂成纯黑遮挡内容。
pub(crate) fn supports_exclude_from_capture() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        query_windows_version()
            .is_some_and(|(major, build)| is_exclude_from_capture_supported(major, build))
    })
}

#[inline]
const fn is_exclude_from_capture_supported(major: u32, build: u32) -> bool {
    major > 10 || (major == 10 && build >= 19041)
}

/// 将辅助浮窗标记为不参与屏幕捕获（仅在 Windows 10 2004+ 启用），避免旧版 Win10 退化为纯黑遮罩。
pub(crate) fn exclude_window_from_capture(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || !supports_exclude_from_capture() {
        return false;
    }
    unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok() }
}

/// 统一绘制白底圆角工具栏底板与左侧 6 点抓手。
pub(crate) fn draw_toolbar_shell(
    surface: &mut Surface<'_>,
    width: i32,
    height: i32,
    grip_rect: PhysicalRect,
    t: ToolbarTheme,
) {
    let full = PhysicalRect::new(0, 0, width as u32, height as u32);
    surface.fill_rect(0, 0, width, height, WHITE);
    surface.fill_rounded_rect(full, t.bar_radius, TOOLBAR_BG);
    surface.stroke_rounded_rect(full, t.bar_radius, t.border_width, TOOLBAR_BORDER);

    let grip_cx = grip_rect.x as f32 + grip_rect.width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    draw_toolbar_grip(surface, grip_cx, cy, t.scale);
}

/// 统一绘制工具栏按钮激活/悬停圆角底色。
pub(crate) fn draw_toolbar_button_bg(
    surface: &mut Surface<'_>,
    rect: PhysicalRect,
    active: bool,
    hovered: bool,
    disabled: bool,
    t: ToolbarTheme,
) {
    if active {
        surface.fill_rounded_rect(rect, t.btn_radius, TOOLBAR_ACTIVE);
    } else if hovered && !disabled {
        surface.fill_rounded_rect(rect, t.btn_radius, TOOLBAR_HOVER);
    }
}

/// 统一计算工具栏按钮图标前景色。
pub(crate) fn toolbar_icon_color(active: bool, disabled: bool) -> Rgba {
    if active {
        ACCENT
    } else if disabled {
        TOOLBAR_ICON_DISABLED
    } else {
        TOOLBAR_ICON
    }
}

/// 统一绘制工具栏竖向分组分隔线。
pub(crate) fn draw_toolbar_divider(surface: &mut Surface<'_>, x: i32, bar_h: i32, scale: f32) {
    let div_y = (9.0 * scale).round() as i32;
    let div_h = (bar_h - (18.0 * scale).round() as i32).max(4);
    surface.fill_rect(x, div_y, 1, div_h, TOOLBAR_BORDER);
}

/// 使用 DirectWrite 精确测量白底圆角按键提示气泡的物理像素尺寸。
pub(crate) fn measure_tooltip(label: &str, keys: &[&str], scale: f32) -> (i32, i32, i32, [i32; 3]) {
    let t = ToolbarTheme::for_scale(scale);
    let pad_x = t.tooltip_pad_x;
    let gap = (5.0 * t.scale).round() as i32;
    let tip_h = t.tooltip_h;
    let label_w = measure_text_width(label, TextStyle::UiRegular, t.scale).ceil() as i32
        + (4.0 * t.scale).round() as i32;

    let mut key_widths = [0i32; 3];
    let mut keys_total_w = 0i32;
    for (i, key) in keys.iter().take(3).enumerate() {
        let text_w = measure_text_width(key, TextStyle::UiCaption, t.scale).ceil() as i32;
        let kw = (text_w + (11.0 * t.scale).round() as i32).max((20.0 * t.scale).round() as i32);
        key_widths[i] = kw;
        keys_total_w += gap + kw;
    }

    let tip_w = pad_x * 2 + label_w + keys_total_w;
    (tip_w, tip_h, label_w, key_widths)
}

/// 在给定 `Surface` 上绘制统一风格的白底黑字 + 灰底按键胶囊提示气泡。
pub(crate) fn draw_tooltip_card(
    surface: &mut Surface<'_>,
    tip_rect: PhysicalRect,
    label: &str,
    keys: &[&str],
    scale: f32,
    with_shadow: bool,
    texts: &mut Vec<TextRun>,
) {
    let t = ToolbarTheme::for_scale(scale);
    let (_, _, label_w, key_widths) = measure_tooltip(label, keys, scale);
    let pad_x = t.tooltip_pad_x;
    let gap = (5.0 * t.scale).round() as i32;
    let key_h = t.tooltip_key_h;
    let tip_radius = t.tooltip_radius;

    if with_shadow {
        surface.draw_soft_shadow(tip_rect, tip_radius, (2.5 * t.scale).round() as i32);
    }
    surface.fill_rounded_rect(tip_rect, tip_radius, TOOLBAR_BG);
    surface.stroke_rounded_rect(tip_rect, tip_radius, t.border_width, TOOLBAR_BORDER);

    let mut cx = tip_rect.x + pad_x;
    texts.push(TextRun {
        x: cx,
        y: tip_rect.y,
        width: label_w,
        height: tip_rect.height as i32,
        text: label.into(),
        style: TextStyle::UiRegular,
        align: TextAlign::Center,
        color: TOOLBAR_ICON,
    });
    cx += label_w;

    let key_y = tip_rect.y + (tip_rect.height as i32 - key_h) / 2;
    for (i, key) in keys.iter().take(3).enumerate() {
        cx += gap;
        let kw = key_widths[i];
        let krc = PhysicalRect::new(cx, key_y, kw as u32, key_h as u32);
        surface.fill_rounded_rect(krc, t.tooltip_key_radius, TOOLTIP_KEY_BG);
        texts.push(TextRun {
            x: krc.x,
            y: krc.y,
            width: kw,
            height: key_h,
            text: (*key).into(),
            style: TextStyle::UiCaption,
            align: TextAlign::Center,
            color: TOOLBAR_ICON,
        });
        cx += kw;
    }
}

/// 根据目标选区计算悬浮栏的屏幕坐标（默认贴选区右下下方，触底时自动上翻）。
pub(crate) fn compute_floating_bar_pos(
    anchor: PhysicalRect,
    bar_w: i32,
    bar_h: i32,
    scale: f32,
) -> (i32, i32) {
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let margin = (10.0 * scale).round() as i32;
    let bar_x = (anchor.right() - bar_w).clamp(8, (screen_w - bar_w - 8).max(8));
    let bar_y = if anchor.bottom() + margin + bar_h + 8 <= screen_h {
        anchor.bottom() + margin
    } else if anchor.y - margin - bar_h >= 8 {
        anchor.y - margin - bar_h
    } else {
        (anchor.bottom() - margin - bar_h).max(8)
    };
    (bar_x, bar_y)
}

#[inline]
pub(crate) fn mouse_point(lparam: LPARAM) -> PhysicalPoint {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    PhysicalPoint::new(x, y)
}

pub(crate) fn track_mouse_leave(hwnd: HWND) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

pub(crate) fn begin_window_drag(hwnd: HWND) {
    unsafe {
        let _ = ReleaseCapture();
        SendMessageW(
            hwnd,
            WM_NCLBUTTONDOWN,
            WPARAM(HTCAPTION as usize),
            LPARAM(0),
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CursorKind {
    Arrow,
    Hand,
    Move,
    IBeam,
}

pub(crate) fn apply_cursor(kind: CursorKind) -> bool {
    let id = match kind {
        CursorKind::Arrow => IDC_ARROW,
        CursorKind::Hand => IDC_HAND,
        CursorKind::Move => IDC_SIZEALL,
        CursorKind::IBeam => IDC_IBEAM,
    };
    unsafe {
        if let Ok(cur) = LoadCursorW(None, id) {
            SetCursor(cur);
            return true;
        }
    }
    false
}

/// 为独立面板窗口挂载可执行文件内嵌的应用图标（标题栏与任务栏同步显示）。
pub(crate) fn apply_window_app_icon(hwnd: HWND) {
    const APP_ICON_RES_ID: usize = 1;
    unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            return;
        };
        let hinst: HINSTANCE = hmod.into();
        let sm_w = GetSystemMetrics(SM_CXSMICON).max(16);
        let sm_h = GetSystemMetrics(SM_CYSMICON).max(16);
        if let Ok(icon_sm) = LoadImageW(
            Some(&hinst),
            PCWSTR(APP_ICON_RES_ID as *const u16),
            IMAGE_ICON,
            sm_w,
            sm_h,
            LR_DEFAULTCOLOR,
        ) {
            SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(icon_sm.0 as isize),
            );
        }
        let bg_w = GetSystemMetrics(SM_CXICON).max(32);
        let bg_h = GetSystemMetrics(SM_CYICON).max(32);
        if let Ok(icon_bg) = LoadImageW(
            Some(&hinst),
            PCWSTR(APP_ICON_RES_ID as *const u16),
            IMAGE_ICON,
            bg_w,
            bg_h,
            LR_DEFAULTCOLOR,
        ) {
            SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(icon_bg.0 as isize),
            );
        }
    }
}

/// 把持久化配置中的按钮与边框颜色合并到面板主题。
pub(crate) fn panel_theme_for_config(scale: f32, config: &crate::config::AppConfig) -> PanelTheme {
    PanelTheme {
        accent: config.theme_accent_rgba(),
        accent_hover: config.theme_accent_hover_rgba(),
        border: config.theme_border_color_rgba(),
        control_border: config.theme_control_border_color_rgba(),
        ..PanelTheme::for_scale(scale)
    }
}
/// 绘制统一风格的面板白色圆角卡片容器。
pub(crate) fn draw_panel_card(surface: &mut Surface<'_>, rect: PhysicalRect, pt: PanelTheme) {
    surface.fill_rounded_rect(rect, pt.card_radius, WHITE);
    surface.stroke_rounded_rect(rect, pt.card_radius, 1.0, pt.border);
}

/// 绘制圆角复选框（选中时使用主题色和白色对勾）。
pub(crate) fn draw_modern_checkbox(
    surface: &mut Surface<'_>,
    x: i32,
    cy: i32,
    checked: bool,
    hovered: bool,
    pt: PanelTheme,
) {
    let sz = pt.checkbox_sz;
    let r = PhysicalRect::new(x, cy - sz / 2, sz as u32, sz as u32);
    let radius = 4.5 * pt.scale;
    if checked {
        surface.fill_rounded_rect(r, radius, if hovered { pt.accent_hover } else { pt.accent });
        let cx = r.x as f32 + sz as f32 * 0.5;
        let cyf = r.y as f32 + sz as f32 * 0.5;
        draw_checkmark_icon(surface, cx, cyf, sz as f32 * 0.85, WHITE);
    } else {
        surface.fill_rounded_rect(r, radius, WHITE);
        surface.stroke_rounded_rect(
            r,
            radius,
            (1.2 * pt.scale).max(1.0),
            if hovered {
                pt.accent
            } else {
                pt.control_border
            },
        );
    }
}

/// 绘制现代化圆角下拉选择框。
pub(crate) fn draw_modern_dropdown(
    surface: &mut Surface<'_>,
    rect: PhysicalRect,
    label: &str,
    open: bool,
    hovered: bool,
    pt: PanelTheme,
    texts: &mut Vec<TextRun>,
) {
    surface.fill_rounded_rect(rect, pt.ctrl_radius, WHITE);
    let border = if open || hovered {
        ACCENT
    } else {
        CONTROL_BORDER
    };
    surface.stroke_rounded_rect(rect, pt.ctrl_radius, if open { 1.4 } else { 1.0 }, border);
    let pad = (12.0 * pt.scale).round() as i32;
    texts.push(TextRun {
        x: rect.x + pad,
        y: rect.y,
        width: (rect.width as i32 - pad - (28.0 * pt.scale).round() as i32).max(20),
        height: rect.height as i32,
        text: label.into(),
        style: TextStyle::UiBody,
        align: TextAlign::LeftEllipsis,
        color: TOOLBAR_ICON,
    });
    draw_chevron(
        surface,
        rect.right() as f32 - 15.0 * pt.scale,
        rect.y as f32 + rect.height as f32 * 0.5,
        pt.scale * 1.15,
        open,
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ButtonVariant {
    Primary,
    Secondary,
    Danger,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ButtonStyle {
    pub variant: ButtonVariant,
    pub hovered: bool,
    pub disabled: bool,
}

/// 绘制现代化圆角按钮（主强调蓝 / 次级白底 / 危险珊瑚红）。
pub(crate) fn draw_modern_button(
    surface: &mut Surface<'_>,
    rect: PhysicalRect,
    label: &str,
    style: ButtonStyle,
    pt: PanelTheme,
    texts: &mut Vec<TextRun>,
) {
    let (bg, border, fg) = match style.variant {
        ButtonVariant::Primary => {
            if style.disabled {
                (TOOLBAR_HOVER, None, TOOLBAR_ICON_DISABLED)
            } else if style.hovered {
                (pt.accent_hover, None, WHITE)
            } else {
                (pt.accent, None, WHITE)
            }
        }
        ButtonVariant::Secondary => {
            if style.disabled {
                (TOOLBAR_HOVER, Some(pt.border), TOOLBAR_ICON_DISABLED)
            } else if style.hovered {
                (TOOLBAR_HOVER, Some(pt.control_border), TOOLBAR_ICON)
            } else {
                (WHITE, Some(pt.control_border), TOOLBAR_ICON)
            }
        }
        ButtonVariant::Danger => {
            if style.disabled {
                (TOOLBAR_HOVER, None, TOOLBAR_ICON_DISABLED)
            } else if style.hovered {
                (DANGER_BTN_HOVER, None, WHITE)
            } else {
                (DANGER_BTN_BG, None, WHITE)
            }
        }
    };

    surface.fill_rounded_rect(rect, pt.ctrl_radius, bg);
    if let Some(bc) = border {
        surface.stroke_rounded_rect(rect, pt.ctrl_radius, 1.0, bc);
    }
    texts.push(TextRun {
        x: rect.x,
        y: rect.y,
        width: rect.width as i32,
        height: rect.height as i32,
        text: label.into(),
        style: TextStyle::UiBodySemibold,
        align: TextAlign::Center,
        color: fg,
    });
}

/// 绘制现代化圆角单行输入框（支持聚焦蓝框与输入光标提示）。
pub(crate) fn draw_modern_input(
    surface: &mut Surface<'_>,
    rect: PhysicalRect,
    value: &str,
    focused: bool,
    hovered: bool,
    pt: PanelTheme,
    texts: &mut Vec<TextRun>,
) {
    surface.fill_rounded_rect(rect, pt.ctrl_radius, WHITE);
    let border = if focused {
        ACCENT
    } else if hovered {
        TEXT_HINT
    } else {
        CONTROL_BORDER
    };
    surface.stroke_rounded_rect(
        rect,
        pt.ctrl_radius,
        if focused { 1.5 } else { 1.0 },
        border,
    );
    let pad = (12.0 * pt.scale).round() as i32;
    if !focused {
        texts.push(TextRun {
            x: rect.x + pad,
            y: rect.y,
            width: (rect.width as i32 - pad * 2).max(20),
            height: rect.height as i32,
            text: value.to_string(),
            style: TextStyle::UiBody,
            align: TextAlign::LeftEllipsis,
            color: TOOLBAR_ICON,
        });
    }
}

/// 将自绘 BGRA 像素缓冲与 ClearType 文本合成为双缓冲并一次性贴到目标 DC（无闪烁）。
pub(crate) fn blit_surface_with_texts(
    hdc: HDC,
    width: i32,
    height: i32,
    bgra: &[u8],
    fonts: &FontSet,
    texts: &[TextRun],
) {
    blit_surface_with_overlay(hdc, width, height, bgra, fonts, texts, |_, _| {});
}

/// 两阶段合成双缓冲：先绘制底层像素与文本，再在顶层绘制悬浮下拉/弹层像素与文本，彻底杜绝底层文字透出遮挡。
pub(crate) fn blit_surface_with_overlay<F>(
    hdc: HDC,
    width: i32,
    height: i32,
    bgra: &[u8],
    fonts: &FontSet,
    base_texts: &[TextRun],
    draw_overlay: F,
) where
    F: FnOnce(&mut Surface<'_>, &mut Vec<TextRun>),
{
    if width <= 0 || height <= 0 {
        return;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let mem_dc = CreateCompatibleDC(hdc);
        if mem_dc.is_invalid() {
            return;
        }
        let mut bits = null_mut();
        if let Ok(bitmap) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let prev = SelectObject(mem_dc, bitmap);
            let byte_len = (width as usize) * (height as usize) * 4;
            if bgra.len() >= byte_len && !bits.is_null() {
                let dst = std::slice::from_raw_parts_mut(bits as *mut u8, byte_len);
                dst.copy_from_slice(&bgra[..byte_len]);
                fonts.draw_runs(mem_dc, base_texts);

                let mut overlay_texts = Vec::new();
                {
                    let mut overlay_surface = Surface::new(width as usize, height as usize, dst);
                    draw_overlay(&mut overlay_surface, &mut overlay_texts);
                }
                fonts.draw_runs(mem_dc, &overlay_texts);
            }
            let _ = BitBlt(hdc, 0, 0, width, height, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, prev);
            let _ = DeleteObject(bitmap);
        }
        let _ = DeleteDC(mem_dc);
    }
}

/// 为独立悬浮工具栏/弹层窗口启用 Win11 原生 DWM 抗锯齿圆角与柔和投影；旧版系统自动回退圆角区域裁剪。
pub(crate) fn apply_rounded_window_region(hwnd: HWND, width: i32, height: i32, radius: i32) {
    unsafe {
        let pref = DWMWCP_ROUND;
        let dwm_ok = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const _) as *const _,
            size_of::<u32>() as u32,
        )
        .is_ok();
        if dwm_ok {
            let border = rgba_to_colorref(TOOLBAR_BORDER);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&border as *const _) as *const _,
                size_of::<u32>() as u32,
            );
            return;
        }
        let rgn = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius * 2, radius * 2);
        if !rgn.is_invalid() {
            let _ = SetWindowRgn(hwnd, rgn, true);
        }
    }
}

/// 获取指定窗口当前所在显示器的真实物理 DPI 缩放倍率（1.0 ~ 3.0）。
/// 优先通过 `user32!GetDpiForWindow`（Per-Monitor V2）查询，兼容旧系统回退至 `GetDeviceCaps(LOGPIXELSX)`。
pub(crate) fn window_scale_factor(hwnd: HWND) -> f32 {
    type FnGetDpiForWindow = unsafe extern "system" fn(HWND) -> u32;
    unsafe {
        if !hwnd.0.is_null() {
            static GET_DPI_FOR_WINDOW: OnceLock<Option<FnGetDpiForWindow>> = OnceLock::new();
            let func = *GET_DPI_FOR_WINDOW.get_or_init(|| {
                let user32 = GetModuleHandleW(w!("user32.dll")).ok()?;
                let proc = GetProcAddress(user32, s!("GetDpiForWindow"))?;
                Some(std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    FnGetDpiForWindow,
                >(proc))
            });
            if let Some(get_dpi) = func {
                let dpi = get_dpi(hwnd);
                if dpi >= 96 {
                    return (dpi as f32 / 96.0).clamp(1.0, 3.0);
                }
            }
        }
        let hdc = GetDC(hwnd);
        if hdc.is_invalid() {
            return 1.0;
        }
        let dpi = GetDeviceCaps(hdc, LOGPIXELSX);
        ReleaseDC(hwnd, hdc);
        (dpi as f32 / 96.0).clamp(1.0, 3.0)
    }
}

/// 临时全局 Esc 热键守卫（附带轮询兜底），析构时自动注销，确保任意焦点下均可按 Esc 退出。
pub(crate) struct GlobalEscGuard {
    hwnd: HWND,
    hotkey_id: i32,
    registered: bool,
    was_down: bool,
}

impl GlobalEscGuard {
    pub(crate) fn register(hwnd: HWND, hotkey_id: i32) -> Self {
        let registered = unsafe {
            RegisterHotKey(hwnd, hotkey_id, HOT_KEY_MODIFIERS(0), VK_ESCAPE.0 as u32).is_ok()
        };
        let was_down = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 };
        Self {
            hwnd,
            hotkey_id,
            registered,
            was_down,
        }
    }

    pub(crate) fn is_hotkey_registered(&self) -> bool {
        self.registered
    }

    /// 仅在系统热键注册失败时作为兜底检测 Esc 按下边沿。
    pub(crate) fn poll_fallback_pressed(&mut self) -> bool {
        if self.registered {
            return false;
        }
        let down = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 };
        let pressed = down && !self.was_down;
        self.was_down = down;
        pressed
    }
}

impl Drop for GlobalEscGuard {
    fn drop(&mut self) {
        if self.registered {
            unsafe {
                let _ = UnregisterHotKey(self.hwnd, self.hotkey_id);
            }
        }
    }
}

/// 镂空且鼠标穿透的置顶选区边框窗口，供长截图与区域录屏共用。
pub(crate) struct HollowFrameWindow {
    hwnd: HWND,
}

thread_local! {
    static FRAME_COLORS: RefCell<HashMap<isize, u32>> = RefCell::new(HashMap::new());
}

pub(crate) fn rgba_to_colorref(c: Rgba) -> u32 {
    (c.r as u32) | ((c.g as u32) << 8) | ((c.b as u32) << 16)
}

impl HollowFrameWindow {
    pub(crate) fn new(
        rect: PhysicalRect,
        border_color: Rgba,
    ) -> Result<Self, windows::core::Error> {
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(hollow_frame_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: HOLLOW_FRAME_CLASS,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        let pad = 3;
        let win_w = rect.width as i32 + pad * 2;
        let win_h = rect.height as i32 + pad * 2;
        // 使用真实镂空 HRGN（外框减内框）替代覆盖整块选区的 WS_EX_LAYERED + LWA_COLORKEY：
        // 1. 选区内部不归属本窗口，彻底避免 Win10 下 BitBlt/WDA_EXCLUDEFROMCAPTURE 把选区涂黑；
        // 2. 选区内部点击、鼠标滚轮与 WindowFromPoint 探测 100% 直达底层目标窗口。
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
                HOLLOW_FRAME_CLASS,
                w!(""),
                WS_POPUP,
                rect.x - pad,
                rect.y - pad,
                win_w,
                win_h,
                None,
                None,
                hinstance,
                None,
            )?
        };

        FRAME_COLORS.with(|map| {
            map.borrow_mut()
                .insert(hwnd.0 as isize, rgba_to_colorref(border_color));
        });

        unsafe {
            let outer = CreateRectRgn(0, 0, win_w, win_h);
            let inner = CreateRectRgn(pad, pad, win_w - pad, win_h - pad);
            if !outer.is_invalid() && !inner.is_invalid() {
                let kind = CombineRgn(outer, outer, inner, RGN_DIFF);
                let _ = DeleteObject(inner);
                if kind != RGN_ERROR && SetWindowRgn(hwnd, outer, true) != 0 {
                    // SetWindowRgn 成功后系统接管 outer 句柄生命周期，禁止再次 DeleteObject。
                } else {
                    let _ = DeleteObject(outer);
                }
            } else {
                if !outer.is_invalid() {
                    let _ = DeleteObject(outer);
                }
                if !inner.is_invalid() {
                    let _ = DeleteObject(inner);
                }
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(Self { hwnd })
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub(crate) fn set_color(&self, border_color: Rgba) {
        FRAME_COLORS.with(|map| {
            map.borrow_mut()
                .insert(self.hwnd.0 as isize, rgba_to_colorref(border_color));
        });
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }
}

impl Drop for HollowFrameWindow {
    fn drop(&mut self) {
        FRAME_COLORS.with(|map| {
            map.borrow_mut().remove(&(self.hwnd.0 as isize));
        });
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn hollow_frame_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let color = FRAME_COLORS.with(|map| {
                map.borrow()
                    .get(&(hwnd.0 as isize))
                    .copied()
                    .unwrap_or(0x00FF_8925)
            });
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let brush = CreateSolidBrush(COLORREF(color));
            FillRect(hdc, &ps.rcPaint, brush);
            let _ = DeleteObject(brush);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct TooltipRenderState {
    label: &'static str,
    keys: &'static [&'static str],
    scale: f32,
    width: i32,
    height: i32,
}

thread_local! {
    static ACTIVE_TOOLTIP: RefCell<Option<TooltipRenderState>> = const { RefCell::new(None) };
}

/// 独立悬浮栏共用的白底圆角按键提示气泡，样式与主截图工具栏保持完全一致。
pub(crate) struct FloatingTooltip {
    hwnd: HWND,
    scale: f32,
    visible: bool,
    last_label: Option<&'static str>,
}

impl FloatingTooltip {
    pub(crate) fn new(scale: f32) -> Result<Self, windows::core::Error> {
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(tooltip_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: FLOATING_TOOLTIP_CLASS,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                FLOATING_TOOLTIP_CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                hinstance,
                None,
            )?
        };
        Ok(Self {
            hwnd,
            scale,
            visible: false,
            last_label: None,
        })
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub(crate) fn show_for_button(
        &mut self,
        bar_hwnd: HWND,
        btn_rect: PhysicalRect,
        label: &'static str,
        keys: &'static [&'static str],
    ) {
        self.show_for_button_avoiding(bar_hwnd, btn_rect, None, label, keys);
    }

    /// 显示工具栏按钮提示气泡；若提供 `avoid_rect`，优先向不与该区域重叠的一侧弹出。
    pub(crate) fn show_for_button_avoiding(
        &mut self,
        bar_hwnd: HWND,
        btn_rect: PhysicalRect,
        avoid_rect: Option<PhysicalRect>,
        label: &'static str,
        keys: &'static [&'static str],
    ) {
        let mut bar_rc = RECT::default();
        unsafe {
            if GetWindowRect(bar_hwnd, &mut bar_rc).is_err() {
                return;
            }
        }

        let s = self.scale;
        let t = ToolbarTheme::for_scale(s);
        let (tip_w, tip_h, _, _) = measure_tooltip(label, keys, s);
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        let anchor_cx = bar_rc.left + btn_rect.x + btn_rect.width as i32 / 2;
        let tip_gap = t.tooltip_gap;
        let tip_x = (anchor_cx - tip_w / 2).clamp(8, (screen_w - tip_w - 8).max(8));
        let above_y = bar_rc.top - tip_gap - tip_h;
        let below_y = bar_rc.bottom + tip_gap;
        let fits_above = above_y >= 4;
        let fits_below = below_y + tip_h <= screen_h - 4;

        let tip_y = if let Some(avoid) = avoid_rect {
            let above_hits = rects_overlap(
                PhysicalRect::new(tip_x, above_y, tip_w as u32, tip_h as u32),
                avoid,
            );
            let below_hits = rects_overlap(
                PhysicalRect::new(tip_x, below_y, tip_w as u32, tip_h as u32),
                avoid,
            );
            if fits_above && !above_hits {
                above_y
            } else if fits_below && !below_hits {
                below_y
            } else if fits_above {
                above_y
            } else {
                below_y.clamp(4, (screen_h - tip_h - 4).max(4))
            }
        } else if fits_above {
            above_y
        } else {
            below_y.min((screen_h - tip_h - 4).max(4))
        };

        ACTIVE_TOOLTIP.with(|slot| {
            *slot.borrow_mut() = Some(TooltipRenderState {
                label,
                keys,
                scale: s,
                width: tip_w,
                height: tip_h,
            });
        });

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                tip_x,
                tip_y,
                tip_w,
                tip_h,
                SWP_NOACTIVATE,
            );
        }
        apply_rounded_window_region(self.hwnd, tip_w, tip_h, (9.0 * s).round() as i32);
        unsafe {
            if !self.visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.visible = true;
            }
            if self.last_label != Some(label) || self.visible {
                self.last_label = Some(label);
                let _ = InvalidateRect(self.hwnd, None, false);
            }
        }
    }

    pub(crate) fn hide(&mut self) {
        if self.visible {
            self.visible = false;
            self.last_label = None;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
}

fn rects_overlap(a: PhysicalRect, b: PhysicalRect) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

impl Drop for FloatingTooltip {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn tooltip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            ACTIVE_TOOLTIP.with(|slot| {
                if let Some(tip) = slot.borrow().as_ref() {
                    let w = tip.width;
                    let h = tip.height;
                    let s = tip.scale;
                    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
                    let mut texts = Vec::with_capacity(4);
                    {
                        let mut surface = Surface::new(w as usize, h as usize, &mut bgra);
                        surface.fill_rect(0, 0, w, h, WHITE);
                        draw_tooltip_card(
                            &mut surface,
                            PhysicalRect::new(0, 0, w as u32, h as u32),
                            tip.label,
                            tip.keys,
                            s,
                            false,
                            &mut texts,
                        );
                    }
                    let fonts = FontSet::new(s);
                    blit_surface_with_texts(hdc, w, h, &bgra, &fonts, &texts);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 带指向箭头的悬浮下拉菜单数据描述。
pub(crate) struct PopoverMenuSpec<'a> {
    pub title: &'a str,
    pub items: &'a [&'a str],
    pub selected: usize,
    pub hovered: Option<usize>,
}

/// 带指向箭头的悬浮菜单定位与内部命中布局（坐标均为弹窗窗口局部坐标）。
#[derive(Debug, Clone)]
pub(crate) struct PopoverPlacement {
    pub win_x: i32,
    pub win_y: i32,
    pub win_w: i32,
    pub win_h: i32,
    pub card_rect: PhysicalRect,
    pub title_rect: PhysicalRect,
    pub item_rects: Vec<PhysicalRect>,
    pub arrow_cx: f32,
    pub arrow_down: bool,
}

impl PopoverPlacement {
    pub(crate) fn hit_item(&self, pt: PhysicalPoint) -> Option<usize> {
        self.item_rects.iter().position(|r| r.contains(pt))
    }
}

/// 根据宿主工具栏位置与触发按钮矩形，计算带指向箭头弹窗的屏幕定位与翻转方向。
pub(crate) fn compute_popover_placement(
    bar_hwnd: HWND,
    anchor_btn: PhysicalRect,
    card_w: i32,
    item_count: usize,
    scale: f32,
) -> Option<PopoverPlacement> {
    let mut bar_rc = RECT::default();
    unsafe {
        if GetWindowRect(bar_hwnd, &mut bar_rc).is_err() {
            return None;
        }
    }
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    Some(compute_popover_placement_in_bounds(
        bar_rc, anchor_btn, card_w, item_count, scale, screen_w, screen_h,
    ))
}

fn compute_popover_placement_in_bounds(
    bar_rc: RECT,
    anchor_btn: PhysicalRect,
    card_w: i32,
    item_count: usize,
    scale: f32,
    screen_w: i32,
    screen_h: i32,
) -> PopoverPlacement {
    let t = ToolbarTheme::for_scale(scale);
    let pad = t.popover_pad;
    let title_gap = (2.0 * t.scale).round() as i32;
    let rows_h = if item_count == 0 {
        0
    } else {
        item_count as i32 * t.popover_row_h + (item_count as i32 - 1) * t.popover_row_gap
    };
    let card_h = pad * 2 + t.popover_title_h + title_gap + rows_h;
    let arrow_h_i = t.popover_arrow_h.ceil() as i32;
    let shadow_pad = t.popover_shadow_pad;

    let win_w = card_w + shadow_pad * 2;
    let win_h = card_h + arrow_h_i + shadow_pad * 2;

    let anchor_cx_screen = bar_rc.left + anchor_btn.x + anchor_btn.width as i32 / 2;
    let card_screen_x = (anchor_cx_screen - card_w / 2).clamp(8, (screen_w - card_w - 8).max(8));
    let win_x = card_screen_x - shadow_pad;

    let gap = t.popover_gap;
    let arrow_down = bar_rc.top - gap - arrow_h_i - card_h >= 8;
    let (win_y, card_y) = if arrow_down {
        let card_screen_y = bar_rc.top - gap - arrow_h_i - card_h;
        (card_screen_y - shadow_pad, shadow_pad)
    } else {
        let card_screen_y = (bar_rc.bottom + gap + arrow_h_i).min((screen_h - card_h - 8).max(8));
        (
            card_screen_y - arrow_h_i - shadow_pad,
            shadow_pad + arrow_h_i,
        )
    };

    let card_rect = PhysicalRect::new(shadow_pad, card_y, card_w as u32, card_h as u32);
    let inner_w = (card_w - pad * 2).max(1) as u32;
    let title_rect = PhysicalRect::new(
        card_rect.x + pad,
        card_rect.y + pad,
        inner_w,
        t.popover_title_h as u32,
    );

    let mut y = card_rect.y + pad + t.popover_title_h + title_gap;
    let mut item_rects = Vec::with_capacity(item_count);
    for _ in 0..item_count {
        item_rects.push(PhysicalRect::new(
            card_rect.x + pad,
            y,
            inner_w,
            t.popover_row_h as u32,
        ));
        y += t.popover_row_h + t.popover_row_gap;
    }

    let min_arrow_x = card_rect.x as f32 + t.popover_radius + t.popover_arrow_half_w + 2.0;
    let max_arrow_x = (card_rect.right() as f32 - t.popover_radius - t.popover_arrow_half_w - 2.0)
        .max(min_arrow_x);
    let arrow_cx = ((anchor_cx_screen - win_x) as f32).clamp(min_arrow_x, max_arrow_x);

    PopoverPlacement {
        win_x,
        win_y,
        win_w,
        win_h,
        card_rect,
        title_rect,
        item_rects,
        arrow_cx,
        arrow_down,
    }
}

/// 圆角矩形 + 圆润指向箭头气泡的一体化有符号距离场（负值在气泡内，0 为轮廓边界）。
fn sd_popover_bubble(px: f32, py: f32, placement: &PopoverPlacement, t: ToolbarTheme) -> f32 {
    let card = placement.card_rect;
    let radius = t.popover_radius;
    let cx = card.x as f32 + card.width as f32 * 0.5;
    let cy = card.y as f32 + card.height as f32 * 0.5;
    let hx = card.width as f32 * 0.5 - radius;
    let hy = card.height as f32 * 0.5 - radius;
    let dx = (px - cx).abs() - hx;
    let dy = (py - cy).abs() - hy;
    let d_box = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;

    let tip_r = 1.15 * t.scale;
    let overlap = 2.0 * t.scale;
    let inner_h = (t.popover_arrow_h - tip_r).max(1.0) + overlap;
    let slope = t.popover_arrow_half_w / t.popover_arrow_h.max(1.0);
    let inner_w = inner_h * slope;

    let u = (px - placement.arrow_cx).abs();
    let v = if placement.arrow_down {
        py - (card.bottom() as f32 - overlap)
    } else {
        (card.y as f32 + overlap) - py
    };

    // 对称等腰三角形 (0,0)-(inner_w,0)-(0,inner_h) 的精确距离场
    let len_sq = inner_w * inner_w + inner_h * inner_h;
    let proj = (((u - inner_w) * (-inner_w) + v * inner_h) / len_sq).clamp(0.0, 1.0);
    let qx = inner_w * (1.0 - proj);
    let qy = inner_h * proj;
    let dist_hyp = (u - qx).hypot(v - qy);
    let dist_base = (u - inner_w).max(0.0).hypot(v);
    let inside = v >= 0.0 && (u - inner_w) * inner_h + v * inner_w <= 0.0;
    let d_tri = if inside {
        -dist_hyp.min(dist_base)
    } else {
        dist_hyp.min(dist_base)
    } - tip_r;

    d_box.min(d_tri)
}

/// 将预乘 BGRA 表面与 ClearType 文本合成为透明分层窗口，支持抗锯齿箭头与柔和投影。
pub(crate) fn present_layered_surface_with_texts(
    hwnd: HWND,
    bounds: PhysicalRect,
    premul_bgra: &[u8],
    alpha_plane: &[u8],
    fonts: &FontSet,
    texts: &[TextRun],
) {
    let width = bounds.width as i32;
    let height = bounds.height as i32;
    if width <= 0 || height <= 0 {
        return;
    }
    let pixel_count = (width as usize) * (height as usize);
    let byte_len = pixel_count * 4;
    if premul_bgra.len() < byte_len || alpha_plane.len() < pixel_count {
        return;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if !mem_dc.is_invalid() {
            let mut bits = null_mut();
            if let Ok(bitmap) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                let prev = SelectObject(mem_dc, bitmap);
                if !bits.is_null() {
                    let dst = std::slice::from_raw_parts_mut(bits as *mut u8, byte_len);
                    dst.copy_from_slice(&premul_bgra[..byte_len]);
                    fonts.draw_runs(mem_dc, texts);
                    // GDI 文本绘制会将触及像素的 Alpha 清零，需按原 Alpha 平面恢复（文本均位于不透明卡片内）
                    for (px, &a) in dst.as_chunks_mut::<4>().0.iter_mut().zip(alpha_plane) {
                        px[3] = a;
                    }
                }

                let pt_dst = POINT {
                    x: bounds.x,
                    y: bounds.y,
                };
                let size = SIZE {
                    cx: width,
                    cy: height,
                };
                let pt_src = POINT { x: 0, y: 0 };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = UpdateLayeredWindow(
                    hwnd,
                    None,
                    Some(&pt_dst),
                    Some(&size),
                    mem_dc,
                    Some(&pt_src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );

                SelectObject(mem_dc, prev);
                let _ = DeleteObject(bitmap);
            }
            let _ = DeleteDC(mem_dc);
        }
        ReleaseDC(None, screen_dc);
    }
}

/// 渲染并原子提交带指向箭头的白底圆角选项弹窗（供录屏延迟、帧率等菜单共用）。
pub(crate) fn render_popover_menu_layered(
    hwnd: HWND,
    placement: &PopoverPlacement,
    spec: &PopoverMenuSpec<'_>,
    fonts: &FontSet,
    scale: f32,
) {
    let t = ToolbarTheme::for_scale(scale);
    let w = placement.win_w as usize;
    let h = placement.win_h as usize;
    let mut bgra = vec![0u8; w * h * 4];
    let mut alpha_plane = vec![0u8; w * h];

    let shadow_dy = 2.5 * t.scale;
    let shadow_radius = 9.5 * t.scale;
    let shadow_peak = 0.16_f32;
    let br = TOOLBAR_BORDER.r as f32;
    let bg = TOOLBAR_BORDER.g as f32;
    let bb = TOOLBAR_BORDER.b as f32;

    for py in 0..h {
        let fy = py as f32 + 0.5;
        for px in 0..w {
            let fx = px as f32 + 0.5;
            let d = sd_popover_bubble(fx, fy, placement, t);
            let d_sh = sd_popover_bubble(fx, fy - shadow_dy, placement, t);

            // 预乘 Alpha 合成：底层柔和阴影 -> 气泡细边框 -> 纯白卡片内部
            let mut a = if d_sh < shadow_radius {
                let norm = (d_sh.max(0.0) / shadow_radius).clamp(0.0, 1.0);
                (1.0 - norm).powf(2.4) * shadow_peak
            } else {
                0.0
            };
            let mut r = 0.0_f32;
            let mut g = 0.0_f32;
            let mut b = 0.0_f32;

            let cov_outer = (0.5 - d).clamp(0.0, 1.0);
            if cov_outer > 0.0 {
                let inv = 1.0 - cov_outer;
                r = br * cov_outer + r * inv;
                g = bg * cov_outer + g * inv;
                b = bb * cov_outer + b * inv;
                a = cov_outer + a * inv;
            }

            let cov_inner = (0.5 - (d + t.border_width)).clamp(0.0, 1.0);
            if cov_inner > 0.0 {
                let inv = 1.0 - cov_inner;
                r = 255.0 * cov_inner + r * inv;
                g = 255.0 * cov_inner + g * inv;
                b = 255.0 * cov_inner + b * inv;
                a = cov_inner + a * inv;
            }

            let idx = py * w + px;
            let out_a = (a * 255.0).round().clamp(0.0, 255.0) as u8;
            alpha_plane[idx] = out_a;
            if out_a > 0 {
                let off = idx * 4;
                bgra[off] = b.round().clamp(0.0, 255.0) as u8;
                bgra[off + 1] = g.round().clamp(0.0, 255.0) as u8;
                bgra[off + 2] = r.round().clamp(0.0, 255.0) as u8;
                bgra[off + 3] = out_a;
            }
        }
    }

    let mut texts = Vec::with_capacity(spec.items.len() + 1);
    {
        let mut surface = Surface::new(w, h, &mut bgra);
        let tr = placement.title_rect;
        texts.push(TextRun {
            x: tr.x,
            y: tr.y,
            width: tr.width as i32,
            height: tr.height as i32,
            text: spec.title.into(),
            style: TextStyle::UiSemibold,
            align: TextAlign::Center,
            color: TEXT_HINT,
        });

        for (i, (&label, &r)) in spec.items.iter().zip(&placement.item_rects).enumerate() {
            let selected = spec.selected == i;
            let hovered = spec.hovered == Some(i);
            if selected {
                surface.fill_rounded_rect(r, t.btn_radius, ACCENT);
            } else if hovered {
                surface.fill_rounded_rect(r, t.btn_radius, TOOLBAR_HOVER);
            }
            texts.push(TextRun {
                x: r.x,
                y: r.y,
                width: r.width as i32,
                height: r.height as i32,
                text: label.into(),
                style: TextStyle::UiSemibold,
                align: TextAlign::Center,
                color: if selected { WHITE } else { TOOLBAR_ICON },
            });
        }
    }

    present_layered_surface_with_texts(
        hwnd,
        PhysicalRect::new(
            placement.win_x,
            placement.win_y,
            placement.win_w.max(0) as u32,
            placement.win_h.max(0) as u32,
        ),
        &bgra,
        &alpha_plane,
        fonts,
        &texts,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popover_flips_arrow_and_hits_items() {
        let btn = PhysicalRect::new(30, 6, 62, 38);
        let bar_low = RECT {
            left: 500,
            top: 600,
            right: 800,
            bottom: 650,
        };
        let above = compute_popover_placement_in_bounds(bar_low, btn, 108, 4, 1.0, 1920, 1080);
        assert!(above.arrow_down);
        assert_eq!(above.item_rects.len(), 4);
        let second = above.item_rects[1];
        assert_eq!(
            above.hit_item(PhysicalPoint::new(second.x + 10, second.y + 10)),
            Some(1)
        );

        let bar_top = RECT {
            left: 500,
            top: 20,
            right: 800,
            bottom: 70,
        };
        let below = compute_popover_placement_in_bounds(bar_top, btn, 108, 4, 1.0, 1920, 1080);
        assert!(!below.arrow_down);
        assert!(below.card_rect.y > above.card_rect.y);
    }

    #[test]
    fn bubble_sdf_includes_arrow_tip_and_card_center() {
        let t = ToolbarTheme::for_scale(1.0);
        let btn = PhysicalRect::new(30, 6, 62, 38);
        let bar_low = RECT {
            left: 500,
            top: 600,
            right: 800,
            bottom: 650,
        };
        let placement = compute_popover_placement_in_bounds(bar_low, btn, 108, 4, 1.0, 1920, 1080);
        let card = placement.card_rect;
        let d_center = sd_popover_bubble(
            card.x as f32 + card.width as f32 * 0.5,
            card.y as f32 + card.height as f32 * 0.5,
            &placement,
            t,
        );
        assert!(d_center < -10.0);

        let d_near_tip = sd_popover_bubble(
            placement.arrow_cx,
            card.bottom() as f32 + t.popover_arrow_h - 1.5,
            &placement,
            t,
        );
        assert!(d_near_tip < 0.0);

        let d_outside_tip = sd_popover_bubble(
            placement.arrow_cx,
            card.bottom() as f32 + t.popover_arrow_h + 3.0,
            &placement,
            t,
        );
        assert!(d_outside_tip > 2.0);
    }

    #[test]
    fn exclude_from_capture_requires_win10_2004_or_newer() {
        assert!(!is_exclude_from_capture_supported(10, 17763)); // Win10 1809 / LTSC 2019
        assert!(!is_exclude_from_capture_supported(10, 18363)); // Win10 1909
        assert!(is_exclude_from_capture_supported(10, 19041)); // Win10 2004
        assert!(is_exclude_from_capture_supported(10, 19045)); // Win10 22H2
        assert!(is_exclude_from_capture_supported(10, 22621)); // Win11
        assert!(is_exclude_from_capture_supported(11, 0));
    }
}
