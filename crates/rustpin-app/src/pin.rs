//! 桌面悬浮贴图窗口模块。
//!
//! 采用 Win32 逐像素透明分层窗口（`UpdateLayeredWindow` + 预乘 BGRA）渲染：
//! - 默认采用紧贴截图边缘的 `1px` 主题色边框和柔和光晕，
//!   零多余白边留白，在深色代码编辑器与浅色网页上均能清晰浮出原画面，
//!   同时保证复制/保存/OCR/二次标注始终输出 100% 原始像素；
//! - 支持滚轮平滑缩放（20%–500%）、右键菜单或 `Ctrl+滚轮` 调透明度、右键旋转/镜像/折叠/置顶/鼠标穿透，
//!   以及与设置中心联动的「外观风格 / 双击行为 / 默认置顶」偏好配置。

use std::cell::RefCell;
use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Once;

use rustpin_core::{CapturedFrame, PhysicalPoint, PhysicalRect, Rgba};
use rustpin_platform::{
    read_clipboard_content, save_png_with_dialog, write_image_to_clipboard,
    write_text_to_clipboard, ClipboardContent,
};
use tracing::{error, info};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DeleteDC, DeleteObject, FillRect,
    GetDC, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, VK_CONTROL, VK_ESCAPE, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, GetWindowLongPtrW, GetWindowLongW, GetWindowRect, IsWindow, IsWindowVisible,
    LoadCursorW, PostMessageW, RegisterClassW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowLongW, SetWindowPos, ShowWindow, TrackPopupMenu,
    UpdateLayeredWindow, CS_DBLCLKS, GWLP_USERDATA, GWL_EXSTYLE, HMENU, HTCAPTION, HTCLIENT,
    HTTRANSPARENT, HWND_NOTOPMOST, HWND_TOPMOST, IDC_SIZEALL, MF_CHECKED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOW, SW_SHOWNA,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, ULW_ALPHA, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY,
    WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::floating_ui::{track_mouse_leave, WM_MOUSELEAVE};
use crate::text::{draw_multiline_text, measure_multiline_text};
use crate::theme::{ACCENT, ACCENT_ON_DARK, FLOATING_BG, TEXT_HINT, TEXT_SECONDARY, TOOLBAR_ICON};

pub const WM_PIN_ANNOTATE: u32 = WM_USER + 205;

const PIN_CLASS: PCWSTR = w!("RustPin.PinWindow");
const MAX_HISTORY: usize = 16;
const THUMBNAIL_MAX_PX: i32 = 84;

const CMD_PIN_COPY: u32 = 2001;
const CMD_PIN_SAVE: u32 = 2002;
const CMD_PIN_OCR: u32 = 2003;
const CMD_PIN_QR: u32 = 2016;
const CMD_PIN_ANNOTATE: u32 = 2015;
const CMD_PIN_ROTATE_CW: u32 = 2004;
const CMD_PIN_ROTATE_CCW: u32 = 2005;
const CMD_PIN_FLIP_H: u32 = 2006;
const CMD_PIN_FLIP_V: u32 = 2007;
const CMD_PIN_RESET_VIEW: u32 = 2008;
const CMD_PIN_TOPMOST: u32 = 2009;
const CMD_PIN_COLLAPSE: u32 = 2010;
const CMD_PIN_CLICK_THROUGH: u32 = 2011;
const CMD_PIN_RESTORE_LAST: u32 = 2012;
const CMD_PIN_HIDE_ALL: u32 = 2013;
const CMD_PIN_CLOSE: u32 = 2014;
const CMD_PIN_OPACITY_BASE: u32 = 2100;
const MIN_PIN_OPACITY: u8 = 20;
const MAX_PIN_OPACITY: u8 = 100;
const PIN_OPACITY_STEP: u8 = 10;

static REGISTER_PIN_CLASS: Once = Once::new();
static CONTROLLER_HWND: AtomicIsize = AtomicIsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinDoubleClick {
    Close,
    Reset,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PinPrefs {
    elevated_card: bool,
    double_click: PinDoubleClick,
    default_topmost: bool,
}

impl Default for PinPrefs {
    fn default() -> Self {
        Self {
            elevated_card: true,
            double_click: PinDoubleClick::Close,
            default_topmost: true,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PinChromeMetrics {
    shadow_x: i32,
    shadow_top: i32,
    shadow_bottom: i32,
    mat_pad: i32,
    card_radius: f32,
}

impl PinChromeMetrics {
    const fn for_style(elevated: bool) -> Self {
        if elevated {
            // 紧贴原图的主题色边框和光晕无需额外白边。
            Self {
                shadow_x: 12,
                shadow_top: 12,
                shadow_bottom: 12,
                mat_pad: 1,
                card_radius: 1.0,
            }
        } else {
            Self {
                shadow_x: 6,
                shadow_top: 6,
                shadow_bottom: 8,
                mat_pad: 1,
                card_radius: 0.5,
            }
        }
    }

    const fn img_offset_x(self) -> i32 {
        self.shadow_x + self.mat_pad
    }

    const fn img_offset_y(self) -> i32 {
        self.shadow_top + self.mat_pad
    }

    const fn total_w(self, img_w: i32) -> i32 {
        img_w + (self.shadow_x + self.mat_pad) * 2
    }

    const fn total_h(self, img_h: i32) -> i32 {
        img_h + self.shadow_top + self.shadow_bottom + self.mat_pad * 2
    }
}

/// 绑定主控制器窗口句柄，供贴图发起「二次标注」消息通知。
pub fn set_controller_hwnd(hwnd: HWND) {
    CONTROLLER_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
}

/// 同步设置中心的贴图偏好（外观卡片背景、双击行为、默认置顶），并实时刷新所有已打开的贴图外观。
pub fn apply_pin_preferences(card_style: &str, double_click: &str, default_topmost: bool) {
    let next = PinPrefs {
        elevated_card: card_style != "minimal",
        double_click: match double_click {
            "reset" => PinDoubleClick::Reset,
            "none" => PinDoubleClick::None,
            _ => PinDoubleClick::Close,
        },
        default_topmost,
    };
    let prev = PIN_PREFS.with(|slot| {
        let mut guard = slot.borrow_mut();
        let old = *guard;
        *guard = next;
        old
    });

    if prev.elevated_card != next.elevated_card {
        let hwnds: Vec<HWND> = ACTIVE_PINS.with(|v| v.borrow().clone());
        for hwnd in hwnds {
            unsafe {
                if !IsWindow(hwnd).as_bool() {
                    continue;
                }
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
                if ptr.is_null() {
                    continue;
                }
                let state = &mut *ptr;
                let old_m = PinChromeMetrics::for_style(state.elevated_card);
                let new_m = PinChromeMetrics::for_style(next.elevated_card);
                let mut rc = RECT::default();
                let next_pos = if GetWindowRect(hwnd, &mut rc).is_ok() {
                    let img_x = rc.left + old_m.img_offset_x();
                    let img_y = rc.top + old_m.img_offset_y();
                    Some(POINT {
                        x: img_x - new_m.img_offset_x(),
                        y: img_y - new_m.img_offset_y(),
                    })
                } else {
                    None
                };
                state.elevated_card = next.elevated_card;
                present_layered_pin(hwnd, state, next_pos);
            }
        }
    }
}

/// 用二次标注后的新图像原位更新贴图；窗口已关闭时归还待显示的图像。
pub fn replace_pin_frame(hwnd: HWND, new_frame: CapturedFrame) -> Result<(), CapturedFrame> {
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return Err(new_frame);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
        if ptr.is_null() {
            return Err(new_frame);
        }
        let state = &mut *ptr;
        state.frame = new_frame;
        if !state.collapsed {
            resize_centered(hwnd, state);
        } else {
            present_layered_pin(hwnd, state, None);
        }
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        Ok(())
    }
}

/// 已关闭贴图的 PNG 压缩归档（较未压缩 BGRA 节省 10×–30× 常驻内存）。
struct ArchivedPin {
    origin: PhysicalPoint,
    png_bytes: Vec<u8>,
}

thread_local! {
    static ACTIVE_PINS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static CLOSED_HISTORY: RefCell<Vec<ArchivedPin>> = const { RefCell::new(Vec::new()) };
    static CLICK_THROUGH_HWNDS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static PIN_PREFS: RefCell<PinPrefs> = RefCell::new(PinPrefs::default());
}

/// 返回当前处于打开状态的贴图窗口数量（供空闲内存回收判断）。
pub fn active_pin_count() -> usize {
    ACTIVE_PINS.with(|v| v.borrow().len())
}

struct PinState {
    frame: CapturedFrame,
    scale: f32,
    opacity: u8,
    collapsed: bool,
    topmost: bool,
    elevated_card: bool,
    hovered: bool,
    tracking_mouse: bool,
}

impl PinState {
    fn display_image_size(&self) -> (i32, i32) {
        if self.collapsed {
            let fw = self.frame.width() as f32;
            let fh = self.frame.height() as f32;
            let ratio = (THUMBNAIL_MAX_PX as f32 / fw.max(fh)).min(1.0);
            (
                ((fw * ratio).round() as i32).max(24),
                ((fh * ratio).round() as i32).max(24),
            )
        } else {
            (
                ((self.frame.width() as f32 * self.scale).round() as i32).max(24),
                ((self.frame.height() as f32 * self.scale).round() as i32).max(24),
            )
        }
    }

    fn metrics(&self) -> PinChromeMetrics {
        PinChromeMetrics::for_style(self.elevated_card)
    }
}

/// 创建独立悬浮贴图窗口（默认采用柔和阴影与浅珠光卡片底座，清晰区分原画面）。
pub fn spawn_pin_window(frame: CapturedFrame) -> Result<(), windows::core::Error> {
    register_pin_class();

    let prefs = PIN_PREFS.with(|slot| *slot.borrow());
    let metrics = PinChromeMetrics::for_style(prefs.elevated_card);
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let b = frame.bounds;
    let init_x = b.x - metrics.img_offset_x();
    let init_y = b.y - metrics.img_offset_y();
    let init_w = metrics.total_w(b.width as i32);
    let init_h = metrics.total_h(b.height as i32);

    let state = Box::new(PinState {
        frame,
        scale: 1.0,
        opacity: MAX_PIN_OPACITY,
        collapsed: false,
        topmost: prefs.default_topmost,
        elevated_card: prefs.elevated_card,
        hovered: false,
        tracking_mouse: false,
    });
    let state_ptr = Box::into_raw(state);

    let ex_style = if prefs.default_topmost {
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED
    } else {
        WS_EX_TOOLWINDOW | WS_EX_LAYERED
    };

    let hwnd = match unsafe {
        CreateWindowExW(
            ex_style,
            PIN_CLASS,
            w!("RustPin"),
            WS_POPUP,
            init_x,
            init_y,
            init_w,
            init_h,
            None,
            None,
            hinstance,
            None,
        )
    } {
        Ok(h) => h,
        Err(err) => {
            unsafe { drop(Box::from_raw(state_ptr)) };
            return Err(err);
        }
    };

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        present_layered_pin(
            hwnd,
            &*state_ptr,
            Some(POINT {
                x: init_x,
                y: init_y,
            }),
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    ACTIVE_PINS.with(|v| v.borrow_mut().push(hwnd));

    Ok(())
}

/// 将剪贴板中的图片、纯文本或 HEX 颜色值一键贴图到当前鼠标位置。
pub fn pin_from_clipboard() -> Result<bool, windows::core::Error> {
    let content = match read_clipboard_content() {
        Ok(Some(c)) => c,
        Ok(None) => return Ok(false),
        Err(err) => {
            error!("failed to read clipboard for pin: {err}");
            return Ok(false);
        }
    };

    let mut frame = match content {
        ClipboardContent::Image(f) => f,
        ClipboardContent::Text(text) => {
            if let Some(color) = parse_hex_color(text.trim()) {
                render_color_card(color)
            } else {
                render_text_card(text.trim())
            }
        }
    };

    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    frame.bounds.x = pt.x - (frame.width() as i32) / 2;
    frame.bounds.y = pt.y - (frame.height() as i32) / 2;
    spawn_pin_window(frame)?;
    Ok(true)
}

/// 恢复最近一次关闭的贴图窗口。
pub fn restore_last_pin() -> Result<bool, windows::core::Error> {
    let last = CLOSED_HISTORY.with(|h| h.borrow_mut().pop());
    match last.and_then(|a| CapturedFrame::decode_png(a.origin, &a.png_bytes)) {
        Some(frame) => {
            spawn_pin_window(frame)?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// 解除所有处于鼠标穿透状态的贴图窗口。
pub fn disable_all_click_through() {
    let hwnds: Vec<HWND> = CLICK_THROUGH_HWNDS.with(|v| std::mem::take(&mut *v.borrow_mut()));
    for hwnd in hwnds {
        unsafe {
            if !IsWindow(hwnd).as_bool() {
                continue;
            }
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex & WS_EX_TRANSPARENT.0) != 0 {
                SetWindowLongW(hwnd, GWL_EXSTYLE, (ex & !WS_EX_TRANSPARENT.0) as i32);
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
                if !ptr.is_null() {
                    present_layered_pin(hwnd, &*ptr, None);
                }
            }
        }
    }
}

/// 当前所有活动贴图是否均处于隐藏状态。
pub fn are_pins_hidden() -> bool {
    ACTIVE_PINS.with(|v| {
        let pins = v.borrow();
        !pins.is_empty()
            && pins
                .iter()
                .all(|&h| unsafe { !IsWindowVisible(h).as_bool() })
    })
}

/// 一键隐藏或恢复当前所有桌面贴图窗口（任意贴图可见时全部隐藏，否则全部恢复）。
pub fn toggle_all_pins_visibility() -> bool {
    let hwnds: Vec<HWND> = ACTIVE_PINS.with(|v| v.borrow().clone());
    if hwnds.is_empty() {
        return false;
    }
    let any_visible = hwnds
        .iter()
        .any(|&h| unsafe { IsWindowVisible(h).as_bool() });
    let cmd = if any_visible { SW_HIDE } else { SW_SHOWNA };
    for hwnd in hwnds {
        unsafe {
            let _ = ShowWindow(hwnd, cmd);
        }
    }
    any_visible
}

fn register_pin_class() {
    REGISTER_PIN_CLASS.call_once(|| unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            return;
        };
        let cursor = LoadCursorW(None, IDC_SIZEALL).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(pin_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            lpszClassName: PIN_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

unsafe extern "system" fn pin_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == WM_RBUTTONUP {
        show_pin_context_menu(hwnd, ptr);
        return LRESULT(0);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST => {
            // 外围柔和投影区透明穿透，仅在贴图卡片本体内响应悬停与拖拽。
            let gx = (lparam.0 & 0xFFFF) as i16 as i32;
            let gy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                let lx = gx - rc.left;
                let ly = gy - rc.top;
                let m = state.metrics();
                let (img_w, img_h) = state.display_image_size();
                let card_x1 = m.shadow_x + img_w + m.mat_pad * 2;
                let card_y1 = m.shadow_top + img_h + m.mat_pad * 2;
                if lx >= m.shadow_x && lx < card_x1 && ly >= m.shadow_top && ly < card_y1 {
                    return LRESULT(HTCLIENT as isize);
                }
                return LRESULT(HTTRANSPARENT as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_mouse {
                track_mouse_leave(hwnd);
                state.tracking_mouse = true;
            }
            if !state.hovered {
                state.hovered = true;
                present_layered_pin(hwnd, state, None);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse = false;
            if state.hovered {
                state.hovered = false;
                present_layered_pin(hwnd, state, None);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = ReleaseCapture();
            SendMessageW(
                hwnd,
                WM_NCLBUTTONDOWN,
                WPARAM(HTCAPTION as usize),
                LPARAM(0),
            );
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let action = PIN_PREFS.with(|slot| slot.borrow().double_click);
            match action {
                PinDoubleClick::Close => {
                    let _ = DestroyWindow(hwnd);
                }
                PinDoubleClick::Reset => {
                    reset_pin_view(hwnd, state);
                }
                PinDoubleClick::None => {}
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            if delta == 0 {
                return LRESULT(0);
            }
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            if ctrl {
                let opacity = if delta > 0 {
                    (state.opacity + PIN_OPACITY_STEP).min(MAX_PIN_OPACITY)
                } else {
                    (state.opacity - PIN_OPACITY_STEP).max(MIN_PIN_OPACITY)
                };
                set_pin_opacity(hwnd, state, opacity);
            } else if !state.collapsed {
                let factor = if delta > 0 { 1.1 } else { 1.0 / 1.1 };
                state.scale = (state.scale * factor).clamp(0.2, 5.0);
                resize_centered(hwnd, state);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            match vk {
                x if x == VK_ESCAPE.0 => {
                    let _ = DestroyWindow(hwnd);
                }
                x if x == b'C' as u16 && ctrl => copy_pin(state),
                x if x == b'S' as u16 && ctrl => save_pin(hwnd, state),
                x if x == b'T' as u16 && !ctrl => ocr_pin(state),
                x if x == b'Q' as u16 && !ctrl => scan_pin_qr(state),
                x if x == b'E' as u16 && !ctrl => request_annotate_pin(hwnd, state),
                x if x == b'R' as u16 && shift => rotate_pin_ccw(hwnd, state),
                x if x == b'R' as u16 => rotate_pin_cw(hwnd, state),
                x if x == b'H' as u16 => flip_pin_horizontal(hwnd, state),
                x if x == b'V' as u16 => flip_pin_vertical(hwnd, state),
                x if x == b'0' as u16 => reset_pin_view(hwnd, state),
                _ => {}
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let m = state.metrics();
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                state.frame.bounds.x = rc.left + m.img_offset_x();
                state.frame.bounds.y = rc.top + m.img_offset_y();
            }
            if let Ok(png_bytes) = state.frame.encode_png() {
                let archived = ArchivedPin {
                    origin: PhysicalPoint::new(state.frame.bounds.x, state.frame.bounds.y),
                    png_bytes,
                };
                CLOSED_HISTORY.with(|h| {
                    let mut hist = h.borrow_mut();
                    if hist.len() >= MAX_HISTORY {
                        hist.remove(0);
                    }
                    hist.push(archived);
                });
            }
            ACTIVE_PINS.with(|v| v.borrow_mut().retain(|&h| h != hwnd));
            CLICK_THROUGH_HWNDS.with(|v| v.borrow_mut().retain(|&h| h != hwnd));

            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            crate::memory::reclaim_after_transient_close();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_pin_context_menu(hwnd: HWND, ptr: *mut PinState) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };

    let (collapsed, topmost, opacity) = {
        let state = &*ptr;
        (state.collapsed, state.topmost, state.opacity)
    };
    let collapse_label = if collapsed {
        w!("展开原尺寸")
    } else {
        w!("折叠为缩略图")
    };
    let topmost_flag = if topmost {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING | MF_UNCHECKED
    };

    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_COPY as usize,
        w!("复制图片 (Ctrl+C)"),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_SAVE as usize,
        w!("保存为 PNG (Ctrl+S)"),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_OCR as usize,
        w!("识别文字 / 翻译 (T)"),
    );
    let _ = AppendMenuW(menu, MF_STRING, CMD_PIN_QR as usize, w!("识别二维码 (Q)"));
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_ANNOTATE as usize,
        w!("编辑标注 (E)"),
    );
    append_image_processing_menu(menu, opacity);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, topmost_flag, CMD_PIN_TOPMOST as usize, w!("窗口置顶"));
    let _ = AppendMenuW(menu, MF_STRING, CMD_PIN_COLLAPSE as usize, collapse_label);
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_CLICK_THROUGH as usize,
        w!("鼠标穿透 (托盘可恢复)"),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let has_history = CLOSED_HISTORY.with(|h| !h.borrow().is_empty());
    if has_history {
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_PIN_RESTORE_LAST as usize,
            w!("恢复上次关闭的贴图"),
        );
    }
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_HIDE_ALL as usize,
        w!("隐藏全部贴图"),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_CLOSE as usize,
        w!("关闭贴图 (Esc)"),
    );

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    )
    .0 as u32;
    let _ = DestroyMenu(menu);

    // 菜单的消息循环可能关闭贴图，处理命令前确认原窗口状态仍然有效。
    if cmd == 0 || GetWindowLongPtrW(hwnd, GWLP_USERDATA) != ptr as isize {
        return;
    }
    let state = &mut *ptr;
    match cmd {
        cmd if (CMD_PIN_OPACITY_BASE + u32::from(MIN_PIN_OPACITY)
            ..=CMD_PIN_OPACITY_BASE + u32::from(MAX_PIN_OPACITY))
            .contains(&cmd) =>
        {
            set_pin_opacity(hwnd, state, (cmd - CMD_PIN_OPACITY_BASE) as u8);
        }
        CMD_PIN_COPY => copy_pin(state),
        CMD_PIN_SAVE => save_pin(hwnd, state),
        CMD_PIN_OCR => ocr_pin(state),
        CMD_PIN_QR => scan_pin_qr(state),
        CMD_PIN_ANNOTATE => request_annotate_pin(hwnd, state),
        CMD_PIN_ROTATE_CW => rotate_pin_cw(hwnd, state),
        CMD_PIN_ROTATE_CCW => rotate_pin_ccw(hwnd, state),
        CMD_PIN_FLIP_H => flip_pin_horizontal(hwnd, state),
        CMD_PIN_FLIP_V => flip_pin_vertical(hwnd, state),
        CMD_PIN_RESET_VIEW => reset_pin_view(hwnd, state),
        CMD_PIN_TOPMOST => toggle_pin_topmost(hwnd, state),
        CMD_PIN_COLLAPSE => toggle_collapse(hwnd, state),
        CMD_PIN_CLICK_THROUGH => enable_click_through(hwnd, state),
        CMD_PIN_RESTORE_LAST => {
            let _ = restore_last_pin();
        }
        CMD_PIN_HIDE_ALL => {
            let _ = toggle_all_pins_visibility();
        }
        CMD_PIN_CLOSE => {
            let _ = DestroyWindow(hwnd);
        }
        _ => {}
    }
}

unsafe fn append_image_processing_menu(parent: HMENU, opacity: u8) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    for (command, label) in [
        (CMD_PIN_ROTATE_CW, w!("顺时针旋转 90° (R)")),
        (CMD_PIN_ROTATE_CCW, w!("逆时针旋转 90° (Shift+R)")),
        (CMD_PIN_FLIP_H, w!("水平镜像 (H)")),
        (CMD_PIN_FLIP_V, w!("垂直镜像 (V)")),
    ] {
        let _ = AppendMenuW(menu, MF_STRING, command as usize, label);
    }
    if let Ok(opacity_menu) = CreatePopupMenu() {
        for percent in (MIN_PIN_OPACITY..=MAX_PIN_OPACITY)
            .step_by(PIN_OPACITY_STEP.into())
            .rev()
        {
            let label = HSTRING::from(format!("{percent}%"));
            let checked = if percent == opacity {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
            let _ = AppendMenuW(
                opacity_menu,
                MF_STRING | checked,
                (CMD_PIN_OPACITY_BASE + u32::from(percent)) as usize,
                &label,
            );
        }
        let label = HSTRING::from(format!("不透明度 {opacity}%（Ctrl + 滚轮）"));
        if AppendMenuW(menu, MF_POPUP, opacity_menu.0 as usize, &label).is_err() {
            let _ = DestroyMenu(opacity_menu);
        }
    }
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_PIN_RESET_VIEW as usize,
        w!("还原缩放与不透明度 (0)"),
    );
    if AppendMenuW(parent, MF_POPUP, menu.0 as usize, w!("图像处理")).is_err() {
        let _ = DestroyMenu(menu);
    }
}

fn ocr_pin(state: &PinState) {
    let cfg = crate::config::AppConfig::load();
    let ocr_cfg = cfg.to_ocr_config();
    let translate_cfg = cfg.to_translate_config();
    match crate::translate_ui::spawn_translate_window(
        state.frame.clone(),
        ocr_cfg,
        translate_cfg,
        crate::translate_ui::TranslateWindowMode::TextExtract,
    ) {
        Ok(()) => info!("opened OCR window from pinned image"),
        Err(err) => error!("failed to open OCR window for pin: {err}"),
    }
}

fn scan_pin_qr(state: &PinState) {
    let results =
        rustpin_ocr::decode_qr_bgra(&state.frame.bgra, state.frame.width(), state.frame.height());
    if results.is_empty() {
        crate::toast::show_pill_toast("未检测到二维码".into());
        return;
    }
    let copied = if results.len() == 1 {
        results[0].text.clone()
    } else {
        results
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    if let Err(err) = write_text_to_clipboard(&copied) {
        error!("failed to copy pin QR text: {err}");
        crate::toast::show_pill_toast("复制二维码内容失败".into());
        return;
    }
    let preview: String = copied
        .replace(['\r', '\n', '\t'], " ")
        .chars()
        .take(48)
        .collect();
    let title = if results.len() == 1 {
        "已识别并复制二维码".to_string()
    } else {
        format!("已识别 {} 个二维码并复制", results.len())
    };
    crate::toast::show_toast(title, preview, None);
    info!(
        count = results.len(),
        "decoded QR code(s) from pinned image"
    );
}

unsafe fn request_annotate_pin(hwnd: HWND, state: &PinState) {
    let m = state.metrics();
    let mut frame = state.frame.clone();
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_ok() {
        frame.bounds.x = rc.left + m.img_offset_x();
        frame.bounds.y = rc.top + m.img_offset_y();
    }
    if let Err(err) = post_annotation_request(hwnd, frame) {
        error!("failed to open pin annotation editor: {err}");
    }
}

pub fn post_annotation_request(hwnd: HWND, frame: CapturedFrame) -> windows::core::Result<()> {
    let controller = HWND(CONTROLLER_HWND.load(Ordering::Relaxed) as *mut _);
    if controller.0.is_null() {
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_HANDLE,
        ));
    }
    let payload = Box::into_raw(Box::new((hwnd, frame)));
    unsafe {
        let result = PostMessageW(
            controller,
            WM_PIN_ANNOTATE,
            WPARAM(0),
            LPARAM(payload as isize),
        );
        if result.is_err() {
            drop(Box::from_raw(payload));
        }
        result
    }
}

unsafe fn reset_pin_view(hwnd: HWND, state: &mut PinState) {
    state.scale = 1.0;
    state.opacity = MAX_PIN_OPACITY;
    state.collapsed = false;
    resize_centered(hwnd, state);
}

unsafe fn set_pin_opacity(hwnd: HWND, state: &mut PinState, opacity: u8) {
    if state.opacity != opacity {
        state.opacity = opacity;
        present_layered_pin(hwnd, state, None);
    }
}

unsafe fn toggle_pin_topmost(hwnd: HWND, state: &mut PinState) {
    state.topmost = !state.topmost;
    let insert_after = if state.topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    let _ = SetWindowPos(
        hwnd,
        insert_after,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
    );
    present_layered_pin(hwnd, state, None);
}

fn copy_pin(state: &PinState) {
    match write_image_to_clipboard(&state.frame) {
        Ok(()) => info!("copied pinned image to clipboard"),
        Err(err) => error!("clipboard write failed: {err}"),
    }
}

fn save_pin(hwnd: HWND, state: &PinState) {
    match save_png_with_dialog(hwnd, &state.frame) {
        Ok(Some(path)) => info!(path = %path.display(), "saved pinned image"),
        Ok(None) => {}
        Err(err) => error!("failed to save pinned image: {err}"),
    }
}

unsafe fn enable_click_through(hwnd: HWND, state: &mut PinState) {
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    SetWindowLongW(hwnd, GWL_EXSTYLE, (ex | WS_EX_TRANSPARENT.0) as i32);
    state.hovered = false;
    present_layered_pin(hwnd, state, None);
    CLICK_THROUGH_HWNDS.with(|v| v.borrow_mut().push(hwnd));
}

unsafe fn toggle_collapse(hwnd: HWND, state: &mut PinState) {
    state.collapsed = !state.collapsed;
    let mut rc = RECT::default();
    let pos = if GetWindowRect(hwnd, &mut rc).is_ok() {
        Some(POINT {
            x: rc.left,
            y: rc.top,
        })
    } else {
        None
    };
    present_layered_pin(hwnd, state, pos);
}

fn rotate_frame_cw(frame: &CapturedFrame) -> Option<CapturedFrame> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let mut rotated = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let dst_x = h - 1 - y;
            let dst_y = x;
            let dst = (dst_y * h + dst_x) * 4;
            rotated[dst..dst + 4].copy_from_slice(&frame.bgra[src..src + 4]);
        }
    }
    let bounds = PhysicalRect::new(frame.bounds.x, frame.bounds.y, h as u32, w as u32);
    CapturedFrame::new(bounds, rotated).ok()
}

fn rotate_frame_ccw(frame: &CapturedFrame) -> Option<CapturedFrame> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let mut rotated = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let dst_x = y;
            let dst_y = w - 1 - x;
            let dst = (dst_y * h + dst_x) * 4;
            rotated[dst..dst + 4].copy_from_slice(&frame.bgra[src..src + 4]);
        }
    }
    let bounds = PhysicalRect::new(frame.bounds.x, frame.bounds.y, h as u32, w as u32);
    CapturedFrame::new(bounds, rotated).ok()
}

fn flip_frame_horizontal(frame: &mut CapturedFrame) {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    for y in 0..h {
        let row = &mut frame.bgra[y * w * 4..(y + 1) * w * 4];
        let pixels = row.as_chunks_mut::<4>().0;
        pixels.reverse();
    }
}

fn flip_frame_vertical(frame: &mut CapturedFrame) {
    let stride = frame.width() as usize * 4;
    let h = frame.height() as usize;
    for y in 0..(h / 2) {
        let top = y * stride;
        let bot = (h - 1 - y) * stride;
        let (head, tail) = frame.bgra.split_at_mut(bot);
        head[top..top + stride].swap_with_slice(&mut tail[..stride]);
    }
}

unsafe fn rotate_pin_cw(hwnd: HWND, state: &mut PinState) {
    if let Some(new_frame) = rotate_frame_cw(&state.frame) {
        state.frame = new_frame;
        if !state.collapsed {
            resize_centered(hwnd, state);
        } else {
            present_layered_pin(hwnd, state, None);
        }
    }
}

unsafe fn rotate_pin_ccw(hwnd: HWND, state: &mut PinState) {
    if let Some(new_frame) = rotate_frame_ccw(&state.frame) {
        state.frame = new_frame;
        if !state.collapsed {
            resize_centered(hwnd, state);
        } else {
            present_layered_pin(hwnd, state, None);
        }
    }
}

unsafe fn flip_pin_horizontal(hwnd: HWND, state: &mut PinState) {
    flip_frame_horizontal(&mut state.frame);
    present_layered_pin(hwnd, state, None);
}

unsafe fn flip_pin_vertical(hwnd: HWND, state: &mut PinState) {
    flip_frame_vertical(&mut state.frame);
    present_layered_pin(hwnd, state, None);
}

unsafe fn resize_centered(hwnd: HWND, state: &PinState) {
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_err() {
        present_layered_pin(hwnd, state, None);
        return;
    }
    let m = state.metrics();
    let (img_w, img_h) = state.display_image_size();
    let new_w = m.total_w(img_w);
    let new_h = m.total_h(img_h);
    let cx = (rc.left + rc.right) / 2;
    let cy = (rc.top + rc.bottom) / 2;
    present_layered_pin(
        hwnd,
        state,
        Some(POINT {
            x: cx - new_w / 2,
            y: cy - new_h / 2,
        }),
    );
}

/// 生成贴图悬浮卡片（自然多层投影 + 浅珠光底座 + 精雕描边 + 抗锯齿截图内容）的预乘 BGRA 缓冲，
/// 并通过 `UpdateLayeredWindow` 原子提交，避免缩放/悬停/调透明度时的闪烁。
unsafe fn present_layered_pin(hwnd: HWND, state: &PinState, pos: Option<POINT>) {
    let (img_w, img_h) = state.display_image_size();
    let (win_w, win_h, premul_bgra) = compose_pin_card_premul(
        &state.frame,
        img_w,
        img_h,
        state.elevated_card,
        state.topmost,
        state.hovered,
    );

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: win_w,
            biHeight: -win_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let screen_dc = GetDC(HWND::default());
    let mem_dc = CreateCompatibleDC(screen_dc);
    let mut bits = null_mut();
    if let Ok(bmp) = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
        let prev = SelectObject(mem_dc, bmp);
        std::ptr::copy_nonoverlapping(premul_bgra.as_ptr(), bits as *mut u8, premul_bgra.len());

        let dst_pos = pos.unwrap_or_else(|| {
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                POINT {
                    x: rc.left,
                    y: rc.top,
                }
            } else {
                POINT::default()
            }
        });
        let win_size = SIZE {
            cx: win_w,
            cy: win_h,
        };
        let src_pt = POINT { x: 0, y: 0 };
        // 穿透时临时降低显示不透明度，解除穿透后沿用用户选择的数值。
        let click_through = (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0) != 0;
        let opacity = if click_through {
            state.opacity.min(70)
        } else {
            state.opacity
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: (u16::from(opacity) * 255 / 100) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            Some(&dst_pos),
            Some(&win_size),
            mem_dc,
            Some(&src_pt),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        SelectObject(mem_dc, prev);
        let _ = DeleteObject(bmp);
    }
    let _ = DeleteDC(mem_dc);
    let _ = ReleaseDC(HWND::default(), screen_dc);
}

/// 合成贴图边框和光晕的预乘 BGRA 图像。
fn compose_pin_card_premul(
    frame: &CapturedFrame,
    img_w: i32,
    img_h: i32,
    elevated_card: bool,
    topmost: bool,
    hovered: bool,
) -> (i32, i32, Vec<u8>) {
    let m = PinChromeMetrics::for_style(elevated_card);
    let win_w = m.total_w(img_w);
    let win_h = m.total_h(img_h);
    let w_usize = win_w as usize;
    let h_usize = win_h as usize;
    let mut buf = vec![0u8; w_usize * h_usize * 4];

    let card_x = m.shadow_x;
    let card_y = m.shadow_top;
    let card_w = img_w + m.mat_pad * 2;
    let card_h = img_h + m.mat_pad * 2;
    let card_cx = card_x as f32 + card_w as f32 * 0.5;
    let card_cy = card_y as f32 + card_h as f32 * 0.5;
    let card_hx = card_w as f32 * 0.5 - m.card_radius;
    let card_hy = card_h as f32 * 0.5 - m.card_radius;

    let img_x = m.img_offset_x();
    let img_y = m.img_offset_y();

    let use_accent_glow = elevated_card && topmost;
    let (border, border_alpha) = if hovered {
        (ACCENT_ON_DARK, 0.98)
    } else if use_accent_glow {
        (ACCENT, 0.94)
    } else if topmost {
        (TEXT_HINT, 0.80)
    } else {
        (TEXT_SECONDARY, 0.72)
    };

    let (glow, glow_peak, glow_sigma) = if use_accent_glow {
        if hovered {
            (ACCENT_ON_DARK, 0.60, 5.1)
        } else {
            (ACCENT, 0.48, 4.7)
        }
    } else if elevated_card {
        (FLOATING_BG, 0.28, 4.8)
    } else {
        (TOOLBAR_ICON, 0.20, 3.4)
    };
    let dark_ambient_peak = if use_accent_glow { 0.14f32 } else { 0.0f32 };

    // 第一阶段：绘制外圈柔和外发光投影与紧贴截图的 1px 精致边框（跳过内部截图区，零多余开销）。
    for py in 0..win_h {
        let fy = py as f32 + 0.5;
        let dy_card = (fy - card_cy).abs() - card_hy;
        let dy_amb = (fy - (card_cy + 1.5)).abs() - card_hy;
        let row_off = py as usize * w_usize;
        let in_img_y = py >= img_y && py < img_y + img_h;

        for px in 0..win_w {
            if in_img_y && px >= img_x && px < img_x + img_w {
                continue;
            }
            let fx = px as f32 + 0.5;
            let dx_card = (fx - card_cx).abs() - card_hx;
            let d_card = sd_rounded_box(dx_card, dy_card, m.card_radius);
            let card_cov = (0.5 - d_card).clamp(0.0, 1.0);

            let mut dst_r = 0.0f32;
            let mut dst_g = 0.0f32;
            let mut dst_b = 0.0f32;
            let mut dst_a = 0.0f32;

            if card_cov < 1.0 {
                let d_out = d_card.max(0.0);
                // 先铺一层极淡的深色环境影，确保贴在纯白底色网页上也能保持轻盈层次感。
                if dark_ambient_peak > 0.0 {
                    let d_amb = sd_rounded_box(dx_card, dy_amb, m.card_radius).max(0.0);
                    let aa = dark_ambient_peak * (-(d_amb / 4.2).powf(1.6)).exp();
                    if aa > 0.002 {
                        dst_r = f32::from(FLOATING_BG.r) * aa;
                        dst_g = f32::from(FLOATING_BG.g) * aa;
                        dst_b = f32::from(FLOATING_BG.b) * aa;
                        dst_a = aa;
                    }
                }
                // 再叠加主题光晕或中性投影。
                let ga = glow_peak * (-(d_out / glow_sigma).powf(1.55)).exp();
                if ga > 0.002 {
                    let inv = 1.0 - ga;
                    dst_r = f32::from(glow.r) * ga + dst_r * inv;
                    dst_g = f32::from(glow.g) * ga + dst_g * inv;
                    dst_b = f32::from(glow.b) * ga + dst_b * inv;
                    dst_a = ga + dst_a * inv;
                }
            }

            if card_cov > 0.0 {
                let ba = border_alpha * card_cov;
                let inv_b = 1.0 - ba;
                dst_r = f32::from(border.r) * ba + dst_r * inv_b;
                dst_g = f32::from(border.g) * ba + dst_g * inv_b;
                dst_b = f32::from(border.b) * ba + dst_b * inv_b;
                dst_a = ba + dst_a * inv_b;
            }

            if dst_a > 0.001 {
                let idx = (row_off + px as usize) * 4;
                let a_u8 = (dst_a * 255.0).round().clamp(0.0, 255.0) as u8;
                buf[idx] = dst_b.round().clamp(0.0, a_u8 as f32) as u8;
                buf[idx + 1] = dst_g.round().clamp(0.0, a_u8 as f32) as u8;
                buf[idx + 2] = dst_r.round().clamp(0.0, a_u8 as f32) as u8;
                buf[idx + 3] = a_u8;
            }
        }
    }

    // 第二阶段：将截图原像素完整绘制进内框（1:1 原尺寸走高速直拷，缩放走双线性插值），零裁切零留白。
    let src_w = frame.width() as usize;
    let src_h = frame.height() as usize;
    let is_identity = src_w as i32 == img_w && src_h as i32 == img_h;
    let scale_x = src_w as f32 / img_w.max(1) as f32;
    let scale_y = src_h as f32 / img_h.max(1) as f32;

    for iy in 0..img_h {
        let py = img_y + iy;
        let row_dst = py as usize * w_usize;
        if is_identity {
            let src_row = &frame.bgra[iy as usize * src_w * 4..(iy as usize + 1) * src_w * 4];
            let dst_start = (row_dst + img_x as usize) * 4;
            let dst_row = &mut buf[dst_start..dst_start + src_w * 4];
            for (s, d) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                *d = [s[0], s[1], s[2], 255];
            }
        } else {
            for ix in 0..img_w {
                let (sb, sg, sr) =
                    sample_bilinear_bgra(&frame.bgra, src_w, src_h, ix, iy, scale_x, scale_y);
                let idx = (row_dst + (img_x + ix) as usize) * 4;
                buf[idx] = sb;
                buf[idx + 1] = sg;
                buf[idx + 2] = sr;
                buf[idx + 3] = 255;
            }
        }
    }

    (win_w, win_h, buf)
}

#[inline]
fn sd_rounded_box(dx: f32, dy: f32, radius: f32) -> f32 {
    let ox = dx.max(0.0);
    let oy = dy.max(0.0);
    let outside = (ox * ox + oy * oy).sqrt();
    let inside = dx.max(dy).min(0.0);
    outside + inside - radius
}

#[inline]
fn sample_bilinear_bgra(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dx: i32,
    dy: i32,
    scale_x: f32,
    scale_y: f32,
) -> (u8, u8, u8) {
    let fx = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (src_w - 1) as f32);
    let fy = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(src_w - 1);
    let y1 = (y0 + 1).min(src_h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    let i00 = (y0 * src_w + x0) * 4;
    let i10 = (y0 * src_w + x1) * 4;
    let i01 = (y1 * src_w + x0) * 4;
    let i11 = (y1 * src_w + x1) * 4;

    let b = src[i00] as f32 * w00
        + src[i10] as f32 * w10
        + src[i01] as f32 * w01
        + src[i11] as f32 * w11;
    let g = src[i00 + 1] as f32 * w00
        + src[i10 + 1] as f32 * w10
        + src[i01 + 1] as f32 * w01
        + src[i11 + 1] as f32 * w11;
    let r = src[i00 + 2] as f32 * w00
        + src[i10 + 2] as f32 * w10
        + src[i01 + 2] as f32 * w01
        + src[i11 + 2] as f32 * w11;
    (
        b.round().clamp(0.0, 255.0) as u8,
        g.round().clamp(0.0, 255.0) as u8,
        r.round().clamp(0.0, 255.0) as u8,
    )
}

fn parse_hex_color(s: &str) -> Option<Rgba> {
    let hex = s.strip_prefix('#')?;
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(Rgba::new(r, g, b, 255))
        }
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some(Rgba::new(r, g, b, 255))
        }
        _ => None,
    }
}

fn render_color_card(color: Rgba) -> CapturedFrame {
    let label = format!("{}\n{}", color.to_hex(), color.to_rgb_string());
    let w = 240i32;
    let h = 112i32;
    render_card_bitmap(w, h, Some(color), &label)
}

fn render_text_card(text: &str) -> CapturedFrame {
    let clipped: String = text.chars().take(600).collect();
    let max_w = 420i32;
    let pad = 16i32;

    let (tw, th) = measure_multiline_text(&clipped, (max_w - pad * 2) as f32, 15.0, false);
    let w = (tw + pad * 2).clamp(160, max_w);
    let h = (th + pad * 2).clamp(56, 360);

    render_card_bitmap(w, h, None, &clipped)
}

fn render_card_bitmap(w: i32, h: i32, swatch: Option<Rgba>, text: &str) -> CapturedFrame {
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

    let mut bgra = vec![255u8; (w as usize) * (h as usize) * 4];
    unsafe {
        let dc = CreateCompatibleDC(HDC::default());
        let mut bits = null_mut();
        if let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let prev_bmp = SelectObject(dc, bmp);
            let bg_brush = CreateSolidBrush(COLORREF(0x00FF_FFFF));
            let full_rc = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            FillRect(dc, &full_rc, bg_brush);
            let _ = DeleteObject(bg_brush);

            let text_left = if let Some(c) = swatch {
                let sw_brush = CreateSolidBrush(COLORREF(
                    (c.r as u32) | ((c.g as u32) << 8) | ((c.b as u32) << 16),
                ));
                let sw_rc = RECT {
                    left: 14,
                    top: 14,
                    right: 88,
                    bottom: h - 14,
                };
                FillRect(dc, &sw_rc, sw_brush);
                let _ = DeleteObject(sw_brush);
                104
            } else {
                16
            };

            let text_top = if swatch.is_some() { 32 } else { 14 };
            let text_rect = PhysicalRect::new(
                text_left,
                text_top,
                (w - 14 - text_left).max(0) as u32,
                (h - 14 - text_top).max(0) as u32,
            );
            draw_multiline_text(
                dc,
                text_rect,
                text,
                if swatch.is_some() { 14.5 } else { 15.0 },
                swatch.is_some(),
                Rgba::new(0x1F, 0x23, 0x29, 0xFF),
            );

            let slice = std::slice::from_raw_parts(bits as *const u8, bgra.len());
            bgra.copy_from_slice(slice);
            for px in bgra.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }

            SelectObject(dc, prev_bmp);
            let _ = DeleteObject(bmp);
        }
        let _ = DeleteDC(dc);
    }

    CapturedFrame::new(PhysicalRect::new(0, 0, w as u32, h as u32), bgra)
        .expect("card dimensions are valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_2x3_frame() -> CapturedFrame {
        // 2x3 图像，每个像素 B 通道写入 1..=6 便于验证变换坐标。
        let bgra = vec![
            1, 0, 0, 255, 2, 0, 0, 255, // y=0: [1, 2]
            3, 0, 0, 255, 4, 0, 0, 255, // y=1: [3, 4]
            5, 0, 0, 255, 6, 0, 0, 255, // y=2: [5, 6]
        ];
        CapturedFrame::new(PhysicalRect::new(10, 20, 2, 3), bgra).unwrap()
    }

    fn blue_grid(frame: &CapturedFrame) -> Vec<u8> {
        frame.bgra.as_chunks::<4>().0.iter().map(|p| p[0]).collect()
    }

    #[test]
    fn rotate_cw_and_ccw_are_inverses() {
        let f = sample_2x3_frame();
        let cw = rotate_frame_cw(&f).unwrap();
        assert_eq!((cw.width(), cw.height()), (3, 2));
        // 顺时针 90° 后：行 0 = [5, 3, 1]，行 1 = [6, 4, 2]
        assert_eq!(blue_grid(&cw), vec![5, 3, 1, 6, 4, 2]);

        let back = rotate_frame_ccw(&cw).unwrap();
        assert_eq!((back.width(), back.height()), (2, 3));
        assert_eq!(blue_grid(&back), vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn flip_horizontal_and_vertical() {
        let mut f = sample_2x3_frame();
        flip_frame_horizontal(&mut f);
        assert_eq!(blue_grid(&f), vec![2, 1, 4, 3, 6, 5]);
        flip_frame_vertical(&mut f);
        assert_eq!(blue_grid(&f), vec![6, 5, 4, 3, 2, 1]);
    }

    #[test]
    fn elevated_pin_card_keeps_premul_invariant_and_theme_glow_border() {
        // 模拟深色截图（例如 VS Code 编辑器区域）
        let w = 64u32;
        let h = 48u32;
        let mut dark = vec![0u8; (w * h * 4) as usize];
        for px in dark.as_chunks_mut::<4>().0 {
            *px = [30, 28, 26, 255];
        }
        let frame = CapturedFrame::new(PhysicalRect::new(0, 0, w, h), dark).unwrap();
        let (win_w, win_h, buf) =
            compose_pin_card_premul(&frame, w as i32, h as i32, true, true, false);
        let m = PinChromeMetrics::for_style(true);
        assert_eq!(win_w, m.total_w(w as i32));
        assert_eq!(win_h, m.total_h(h as i32));

        // 1. 全图满足预乘 Alpha 约束（B/G/R <= A），避免 UpdateLayeredWindow 边缘发亮伪影
        for px in buf.as_chunks::<4>().0 {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }

        // 2. 紧贴原图的边框使用主题蓝。
        let border_idx = (m.shadow_top as usize * win_w as usize + (win_w / 2) as usize) * 4;
        assert!(buf[border_idx + 3] > 200);
        assert!(buf[border_idx] > buf[border_idx + 2] + 100);

        // 3. 外圈存在柔和的蓝色投影。
        let glow_idx = ((m.shadow_top - 4) as usize * win_w as usize + (win_w / 2) as usize) * 4;
        assert!(
            buf[glow_idx + 3] > 15 && buf[glow_idx + 3] < 160,
            "expected soft theme glow alpha, got {}",
            buf[glow_idx + 3]
        );
        assert!(buf[glow_idx] > buf[glow_idx + 2]);

        // 4. 截图四角与中心像素 1:1 原样保留（无白边裁切）
        let top_left_img =
            (m.img_offset_y() as usize * win_w as usize + m.img_offset_x() as usize) * 4;
        assert_eq!(&buf[top_left_img..top_left_img + 4], &[30, 28, 26, 255]);
    }
}
