//! 录屏开始前的屏幕中央倒计时（3 → 2 → 1）。
//!
//! 点击穿透、置顶的浅色浮窗，位于录制区域中心。
//! 由 `record_ui` 在进入 / 递减 / 退出倒计时阶段时驱动。

use std::cell::RefCell;
use std::sync::Once;

use rustpin_core::PhysicalPoint;
use tracing::warn;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW,
    EndPaint, FillRect, FrameRgn, InvalidateRect, SelectObject, SetBkMode, SetTextColor,
    SetWindowRgn, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_QUALITY, DT_CENTER, DT_SINGLELINE,
    DT_VCENTER, FW_BOLD, HDC, OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, ShowWindow, CS_HREDRAW,
    CS_VREDRAW, SW_SHOWNOACTIVATE, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const CLASS: PCWSTR = w!("RustPin.CountdownWindow");
use crate::floating_ui::rgba_to_colorref;
use crate::theme::{ACCENT, CONTROL_BORDER, FEEDBACK_BG};

const SIZE: f32 = 112.0;

static REGISTER: Once = Once::new();

struct State {
    hwnd: HWND,
    remaining: u32,
    size: i32,
    radius: i32,
    border_width: i32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// 在指定屏幕点显示（或更新）倒计时大数字。
pub fn show(remaining: u32, center: PhysicalPoint) {
    let existing = STATE.with(|slot| slot.borrow().as_ref().map(|s| s.hwnd));
    if let Some(hwnd) = existing {
        STATE.with(|slot| {
            if let Some(st) = slot.borrow_mut().as_mut() {
                st.remaining = remaining;
            }
        });
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        return;
    }

    let Ok(module) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    let hinstance: HINSTANCE = module.into();
    REGISTER.call_once(|| {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
    });

    let scale = crate::floating_ui::window_scale_factor(HWND::default());
    let size = (SIZE * scale).round() as i32;
    let radius = (18.0 * scale).round() as i32;
    let x = center.x - size / 2;
    let y = center.y - size / 2;
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            CLASS,
            w!("RustPin 倒计时"),
            WS_POPUP,
            x,
            y,
            size,
            size,
            None,
            None,
            hinstance,
            None,
        )
    }) else {
        warn!("countdown window creation failed");
        return;
    };

    unsafe {
        let region = CreateRoundRectRgn(0, 0, size, size, radius * 2, radius * 2);
        if !region.is_invalid() && SetWindowRgn(hwnd, region, true) == 0 {
            let _ = DeleteObject(region);
        }
    }

    STATE.with(|slot| {
        *slot.borrow_mut() = Some(State {
            hwnd,
            remaining,
            size,
            radius,
            border_width: scale.round().max(1.0) as i32,
        })
    });
    warn!(remaining, x, y, size, "countdown window shown");
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

/// 关闭倒计时窗口（如有）。
pub fn hide() {
    let old = STATE.with(|slot| slot.borrow_mut().take());
    if let Some(st) = old {
        unsafe {
            let _ = DestroyWindow(st.hwnd);
        }
    }
}

unsafe extern "system" fn wnd_proc(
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
            STATE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    paint(st, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn paint(st: &State, hdc: HDC) {
    unsafe {
        let rc = RECT {
            left: 0,
            top: 0,
            right: st.size,
            bottom: st.size,
        };
        let brush = CreateSolidBrush(COLORREF(rgba_to_colorref(FEEDBACK_BG)));
        FillRect(hdc, &rc, brush);
        let _ = DeleteObject(brush);
        let region = CreateRoundRectRgn(0, 0, st.size, st.size, st.radius * 2, st.radius * 2);
        if !region.is_invalid() {
            let border = CreateSolidBrush(COLORREF(rgba_to_colorref(CONTROL_BORDER)));
            let _ = FrameRgn(hdc, region, border, st.border_width, st.border_width);
            let _ = DeleteObject(border);
            let _ = DeleteObject(region);
        }

        let font = CreateFontW(
            -(st.size as f32 * 0.48) as i32,
            0,
            0,
            0,
            FW_BOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            DEFAULT_QUALITY.0 as u32,
            0,
            w!("Segoe UI"),
        );
        let old = SelectObject(hdc, font);
        let _ = SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(rgba_to_colorref(ACCENT)));
        let text = st.remaining.to_string();
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rect = rc;
        DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        SelectObject(hdc, old);
        let _ = DeleteObject(font);
    }
}
