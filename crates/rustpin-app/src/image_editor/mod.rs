//! 独立「图像编辑」窗口模块（长截图编辑入口，支持条带裁切、框选裁剪、平滑缩放平移与全套矢量标注）。
//!
//! 模块职责拆分：
//! - [state]：纯文档状态机、视口缩放平移变换、条带删减/框选裁剪像素算法与跨标注撤销栈；
//! - [render]：自定义白底标题栏、圆角点阵画布、高清晰度缩放图像 blitter、红色虚线裁切条带与底部工具栏自绘；
//! - mod.rs：Win32 无边框可调整大小窗口生命周期、鼠键/滚轮/IME 交互及贴图/保存/复制导出。

mod render;
mod state;

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Once;

use rustpin_core::{CapturedFrame, PhysicalPoint, PhysicalRect};
use rustpin_platform::{save_png_with_dialog, write_image_to_clipboard, PlatformError};
use tracing::{error, info};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, ScreenToClient, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::{
    ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow, CFS_POINT, COMPOSITIONFORM,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_ADD, VK_CONTROL, VK_ESCAPE, VK_OEM_MINUS,
    VK_OEM_PLUS, VK_RETURN, VK_SHIFT, VK_SUBTRACT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, IsZoomed, LoadCursorW, RegisterClassW, SetCursor,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW,
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT,
    HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_NOTOPMOST,
    HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS,
    IDC_SIZENWSE, IDC_SIZEWE, MINMAXINFO, NCCALCSIZE_PARAMS, SM_CXPADDEDBORDER, SM_CXSCREEN,
    SM_CXSIZEFRAME, SM_CYSCREEN, SPI_GETWORKAREA, SWP_NOMOVE, SWP_NOSIZE, SW_MINIMIZE, SW_SHOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_CHAR, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCDESTROY,
    WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WNDCLASSW, WS_CLIPCHILDREN,
    WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_THICKFRAME,
};

use crate::canvas::{MosaicEffect, ShapeKind, StrokeMode, ToolKind};
use crate::floating_ui::{
    apply_rounded_window_region, apply_window_app_icon, mouse_point, track_mouse_leave,
    window_scale_factor, WM_MOUSELEAVE,
};
use crate::pin;
use crate::text::FontSet;
use crate::toast;

use self::render::{
    render_editor_to_backbuffer, CompositeCache, EditorBackBuffer, EditorControl, EditorLayout,
    RenderScope,
};
use self::state::{
    CropHandle, EditorTool, ImageEditorDoc, StripAxisMode, StripOrientation, StripSelection,
};

const EDITOR_CLASS: PCWSTR = w!("RustPin.ImageEditorWindow");
static REGISTER_CLASS: Once = Once::new();
static ACTIVE_EDITOR_COUNT: AtomicUsize = AtomicUsize::new(0);

/// 返回当前处于打开状态的图像编辑窗口数量（供空闲内存回收协调使用）。
pub fn active_count() -> usize {
    ACTIVE_EDITOR_COUNT.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy)]
enum DragAction {
    Idle,
    Panning {
        start_client: PhysicalPoint,
        orig_pan_x: f32,
        orig_pan_y: f32,
    },
    NewStrip {
        anchor_img: PhysicalPoint,
        anchor_client: PhysicalPoint,
        locked: Option<StripOrientation>,
        had_existing: bool,
    },
    AdjustStrip {
        handle: CropHandle,
        orig: StripSelection,
        anchor_img: PhysicalPoint,
    },
    NewCrop {
        anchor_img: PhysicalPoint,
    },
    AdjustCrop {
        handle: CropHandle,
        orig: PhysicalRect,
        anchor_img: PhysicalPoint,
    },
    Annotating {
        anchor_img: PhysicalPoint,
    },
}

struct EditorWinState {
    scale: f32,
    width: i32,
    height: i32,
    topmost: bool,
    fonts: FontSet,
    backbuffer: Option<EditorBackBuffer>,
    backbuffer_ready: bool,
    chrome_dirty: bool,
    canvas_dirty: bool,
    full_invalidated: bool,
    canvas_invalidated: bool,
    doc: ImageEditorDoc,
    cache: CompositeCache,
    layout: EditorLayout,
    hovered: Option<EditorControl>,
    hovered_handle: Option<CropHandle>,
    tracking: bool,
    drag: DragAction,
}

impl EditorWinState {
    fn relayout(&mut self) {
        self.layout = EditorLayout::compute(self.width, self.height, self.scale, &self.doc);
    }

    fn sync_cut_confirm_button(&mut self) {
        self.layout.sync_cut_confirm_button(&self.doc);
    }

    fn ensure_backbuffer(&mut self) -> bool {
        let target = (self.width.max(1), self.height.max(1));
        if self.backbuffer.as_ref().is_some_and(|b| b.size() == target) {
            return true;
        }
        match EditorBackBuffer::new(target.0, target.1) {
            Ok(bb) => {
                self.backbuffer = Some(bb);
                self.backbuffer_ready = false;
                self.chrome_dirty = true;
                self.canvas_dirty = true;
                true
            }
            Err(err) => {
                error!("failed to allocate image editor backbuffer: {err}");
                false
            }
        }
    }

    fn request_full_repaint(&mut self, hwnd: HWND) {
        self.chrome_dirty = true;
        self.canvas_dirty = true;
        if !self.full_invalidated {
            self.full_invalidated = true;
            self.canvas_invalidated = true;
            unsafe {
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
    }

    fn request_canvas_repaint(&mut self, hwnd: HWND) {
        self.canvas_dirty = true;
        if !self.full_invalidated && !self.canvas_invalidated {
            self.canvas_invalidated = true;
            let pr = self.layout.canvas_paint_rect();
            let rc = RECT {
                left: pr.x,
                top: pr.y,
                right: pr.right(),
                bottom: pr.bottom(),
            };
            unsafe {
                let _ = InvalidateRect(hwnd, Some(&rc), false);
            }
        }
    }

    fn fit_to_canvas(&mut self) {
        let w = self.doc.width();
        let h = self.doc.height();
        let canvas_rc = self.layout.canvas_rect;
        let scale = self.scale;
        self.doc.viewport.fit_to_canvas(w, h, canvas_rc, scale);
    }
}

/// 打开独立的现代图像编辑窗口，默认以最佳自适应缩放居中展示并进入条带裁切模式。
pub fn open_image_editor(frame: CapturedFrame) -> Result<(), PlatformError> {
    let hinst = unsafe { GetModuleHandleW(None)? };
    REGISTER_CLASS.call_once(|| {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(editor_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: EDITOR_CLASS,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
    });

    let work = primary_work_area();
    let work_w = (work.right - work.left).max(800);
    let work_h = (work.bottom - work.top).max(600);
    let scale = window_scale_factor(HWND::default());

    let ideal_w = ((work_w as f32 * 0.72).round() as i32)
        .clamp((860.0 * scale).round() as i32, (work_w - 64).max(760));
    let ideal_h = ((work_h as f32 * 0.80).round() as i32)
        .clamp((620.0 * scale).round() as i32, (work_h - 64).max(540));
    let win_w = ideal_w.min(work_w - 32).max(720);
    let win_h = ideal_h.min(work_h - 32).max(480);
    let x = work.left + (work_w - win_w) / 2;
    let y = work.top + (work_h - win_h) / 2;

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            EDITOR_CLASS,
            w!("RustPin 图像编辑"),
            WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_CLIPCHILDREN,
            x,
            y,
            win_w,
            win_h,
            None,
            None,
            hinst,
            None,
        )?
    };
    apply_window_app_icon(hwnd);
    let scale = window_scale_factor(hwnd);
    apply_rounded_window_region(hwnd, win_w, win_h, (10.0 * scale).round() as i32);

    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let cw = (rc.right - rc.left).max(1);
    let ch = (rc.bottom - rc.top).max(1);

    let mut doc = ImageEditorDoc::new(frame);
    let layout = EditorLayout::compute(cw, ch, scale, &doc);
    doc.viewport
        .fit_to_canvas(doc.width(), doc.height(), layout.canvas_rect, scale);
    let layout = EditorLayout::compute(cw, ch, scale, &doc);

    let backbuffer = EditorBackBuffer::new(cw, ch).ok();
    let state = Box::new(RefCell::new(EditorWinState {
        scale,
        width: cw,
        height: ch,
        topmost: true,
        fonts: FontSet::new(scale),
        backbuffer,
        backbuffer_ready: false,
        chrome_dirty: true,
        canvas_dirty: true,
        full_invalidated: false,
        canvas_invalidated: false,
        doc,
        cache: CompositeCache::default(),
        layout,
        hovered: None,
        hovered_handle: None,
        tracking: false,
        drag: DragAction::Idle,
    }));
    let ptr = Box::into_raw(state);

    ACTIVE_EDITOR_COUNT.fetch_add(1, Ordering::Relaxed);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        let _ = InvalidateRect(hwnd, None, false);
    }

    info!(width = win_w, height = win_h, "opened image editor window");
    Ok(())
}

fn primary_work_area() -> RECT {
    let mut rc = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut rc as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if ok && rc.right > rc.left && rc.bottom > rc.top {
        rc
    } else {
        RECT {
            left: 0,
            top: 0,
            right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
            bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
        }
    }
}

enum DeferredAction {
    None,
    Close,
    Minimize,
    SetTopmost(bool),
    Pin(CapturedFrame),
    Save(CapturedFrame),
    Copy(CapturedFrame),
}

fn execute_deferred(hwnd: HWND, action: DeferredAction) {
    match action {
        DeferredAction::None => {}
        DeferredAction::Close => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        DeferredAction::Minimize => unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        },
        DeferredAction::SetTopmost(topmost) => unsafe {
            let after = if topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            let _ = SetWindowPos(hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            let _ = InvalidateRect(hwnd, None, false);
        },
        DeferredAction::Pin(frame) => {
            if let Err(err) = pin::spawn_pin_window(frame) {
                error!("failed to pin edited image: {err}");
            } else {
                toast::show_toast(
                    "已贴图到桌面".into(),
                    "可拖动、缩放或右键管理贴图".into(),
                    None,
                );
            }
        }
        DeferredAction::Save(frame) => match save_png_with_dialog(hwnd, &frame) {
            Ok(Some(path)) => {
                info!(?path, "saved edited image PNG");
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("已保存图片")
                    .to_string();
                toast::show_toast(
                    "图片已保存".into(),
                    format!("{name} · 点击打开位置"),
                    Some(path),
                );
            }
            Ok(None) => {}
            Err(err) => error!("failed to save edited image PNG: {err}"),
        },
        DeferredAction::Copy(frame) => match write_image_to_clipboard(&frame) {
            Ok(()) => {
                info!(
                    width = frame.width(),
                    height = frame.height(),
                    "copied edited image to clipboard"
                );
                toast::show_toast(
                    "已复制到剪贴板".into(),
                    format!("{} × {} 像素", frame.width(), frame.height()),
                    None,
                );
            }
            Err(err) => error!("failed to copy edited image: {err}"),
        },
    }
}

fn handle_control_click(st: &mut EditorWinState, ctrl: EditorControl) -> DeferredAction {
    match ctrl {
        EditorControl::ToggleTopmost => {
            st.topmost = !st.topmost;
            DeferredAction::SetTopmost(st.topmost)
        }
        EditorControl::Minimize => DeferredAction::Minimize,
        EditorControl::Close => DeferredAction::Close,
        EditorControl::ZoomReset => {
            if (st.doc.viewport.zoom - 1.0).abs() < 0.02 {
                st.fit_to_canvas();
            } else {
                st.doc.viewport.reset_actual_size();
            }
            st.relayout();
            DeferredAction::None
        }
        EditorControl::Tool(tool) => {
            st.doc.toggle_tool(tool);
            st.relayout();
            DeferredAction::None
        }
        EditorControl::Undo => {
            if st.doc.undo() {
                st.relayout();
            }
            DeferredAction::None
        }
        EditorControl::Redo => {
            if st.doc.redo() {
                st.relayout();
            }
            DeferredAction::None
        }
        EditorControl::ConfirmCut => {
            if st.doc.apply_pending_cut() {
                st.relayout();
            }
            DeferredAction::None
        }
        EditorControl::Pin => DeferredAction::Pin(st.doc.export_frame()),
        EditorControl::Save => DeferredAction::Save(st.doc.export_frame()),
        EditorControl::Copy => DeferredAction::Copy(st.doc.export_frame()),
        EditorControl::StyleColor(idx) => {
            if let Some(&c) = st.doc.canvas.palette.get(idx) {
                st.doc.canvas.set_color(c);
            }
            DeferredAction::None
        }
        EditorControl::StyleShapeRect => {
            st.doc.canvas.set_shape_kind(ShapeKind::Rect);
            DeferredAction::None
        }
        EditorControl::StyleShapeEllipse => {
            st.doc.canvas.set_shape_kind(ShapeKind::Ellipse);
            DeferredAction::None
        }
        EditorControl::StyleShapeFilled => {
            st.doc.canvas.toggle_shape_filled();
            DeferredAction::None
        }
        EditorControl::StyleMosaicRect => {
            st.doc.canvas.mosaic_mode = StrokeMode::Rect;
            DeferredAction::None
        }
        EditorControl::StyleMosaicBrush => {
            st.doc.canvas.mosaic_mode = StrokeMode::Brush;
            DeferredAction::None
        }
        EditorControl::StyleMosaicPixelate => {
            st.doc.canvas.set_mosaic_effect(MosaicEffect::Pixelate);
            DeferredAction::None
        }
        EditorControl::StyleMosaicBlur => {
            st.doc.canvas.set_mosaic_effect(MosaicEffect::Blur);
            DeferredAction::None
        }
        EditorControl::StyleTextBold => {
            st.doc.canvas.toggle_text_bold();
            DeferredAction::None
        }
        EditorControl::StyleSizeMinus => {
            st.doc.canvas.adjust_thickness(-1);
            DeferredAction::None
        }
        EditorControl::StyleSizePlus => {
            st.doc.canvas.adjust_thickness(1);
            DeferredAction::None
        }
        EditorControl::StyleStripAuto => {
            st.doc.set_strip_axis(StripAxisMode::Auto);
            st.relayout();
            DeferredAction::None
        }
        EditorControl::StyleStripRow => {
            st.doc.set_strip_axis(StripAxisMode::Row);
            st.relayout();
            DeferredAction::None
        }
        EditorControl::StyleStripColumn => {
            st.doc.set_strip_axis(StripAxisMode::Column);
            st.relayout();
            DeferredAction::None
        }
    }
}

fn update_drag(st: &mut EditorWinState, pt: PhysicalPoint, shift: bool) -> bool {
    let canvas_rc = st.layout.canvas_rect;
    let img_w = st.doc.width() as i32;
    let img_h = st.doc.height() as i32;

    match st.drag {
        DragAction::Idle => false,
        DragAction::Panning {
            start_client,
            orig_pan_x,
            orig_pan_y,
        } => {
            let prev_x = st.doc.viewport.pan_x;
            let prev_y = st.doc.viewport.pan_y;
            st.doc.viewport.pan_x = orig_pan_x + (pt.x - start_client.x) as f32;
            st.doc.viewport.pan_y = orig_pan_y + (pt.y - start_client.y) as f32;
            let (iw, ih) = (st.doc.width(), st.doc.height());
            st.doc.viewport.clamp_pan(canvas_rc, iw, ih);
            if (st.doc.viewport.pan_x - prev_x).abs() < 1e-4
                && (st.doc.viewport.pan_y - prev_y).abs() < 1e-4
            {
                return false;
            }
            if st.doc.strip.is_some() || st.doc.crop_rect.is_some() {
                st.layout.sync_cut_confirm_button(&st.doc);
            }
            true
        }
        DragAction::NewStrip {
            anchor_img,
            anchor_client,
            mut locked,
            had_existing,
        } => {
            let dx = (pt.x - anchor_client.x).abs();
            let dy = (pt.y - anchor_client.y).abs();
            if locked.is_none() && (dx >= 6 || dy >= 6) {
                locked = Some(match st.doc.strip_axis {
                    StripAxisMode::Row => StripOrientation::Horizontal,
                    StripAxisMode::Column => StripOrientation::Vertical,
                    StripAxisMode::Auto => {
                        if dx >= dy {
                            StripOrientation::Vertical
                        } else {
                            StripOrientation::Horizontal
                        }
                    }
                });
                st.drag = DragAction::NewStrip {
                    anchor_img,
                    anchor_client,
                    locked,
                    had_existing,
                };
            }
            if let Some(orientation) = locked {
                let cur = st.doc.viewport.client_to_image_clamped(
                    pt,
                    canvas_rc,
                    st.doc.width(),
                    st.doc.height(),
                );
                let (start, end) = match orientation {
                    StripOrientation::Vertical => (anchor_img.x, cur.x),
                    StripOrientation::Horizontal => (anchor_img.y, cur.y),
                };
                let next = Some(StripSelection {
                    orientation,
                    start,
                    end,
                });
                if st.doc.strip == next {
                    return false;
                }
                st.doc.strip = next;
                st.layout.sync_cut_confirm_button(&st.doc);
                return true;
            }
            false
        }
        DragAction::AdjustStrip {
            handle,
            orig,
            anchor_img,
        } => {
            let cur = st.doc.viewport.client_to_image_clamped(
                pt,
                canvas_rc,
                st.doc.width(),
                st.doc.height(),
            );
            let (orig_a, orig_b) = orig.normalized();
            let limit = match orig.orientation {
                StripOrientation::Vertical => img_w,
                StripOrientation::Horizontal => img_h,
            };
            let delta = match orig.orientation {
                StripOrientation::Vertical => cur.x - anchor_img.x,
                StripOrientation::Horizontal => cur.y - anchor_img.y,
            };
            let (next_a, next_b) = match handle {
                CropHandle::StripStart => ((orig_a + delta).clamp(0, orig_b - 4), orig_b),
                CropHandle::StripEnd => (orig_a, (orig_b + delta).clamp(orig_a + 4, limit)),
                CropHandle::StripMove => {
                    let span = orig_b - orig_a;
                    let a = (orig_a + delta).clamp(0, (limit - span).max(0));
                    (a, a + span)
                }
                _ => (orig_a, orig_b),
            };
            let next = Some(StripSelection {
                orientation: orig.orientation,
                start: next_a,
                end: next_b,
            });
            if st.doc.strip == next {
                return false;
            }
            st.doc.strip = next;
            st.layout.sync_cut_confirm_button(&st.doc);
            true
        }
        DragAction::NewCrop { anchor_img } => {
            let cur = st.doc.viewport.client_to_image_clamped(
                pt,
                canvas_rc,
                st.doc.width(),
                st.doc.height(),
            );
            let next = Some(PhysicalRect::from_points(anchor_img, cur));
            if st.doc.crop_rect == next {
                return false;
            }
            st.doc.crop_rect = next;
            st.layout.sync_cut_confirm_button(&st.doc);
            true
        }
        DragAction::AdjustCrop {
            handle,
            orig,
            anchor_img,
        } => {
            let cur = st.doc.viewport.client_to_image_clamped(
                pt,
                canvas_rc,
                st.doc.width(),
                st.doc.height(),
            );
            let dx = cur.x - anchor_img.x;
            let dy = cur.y - anchor_img.y;
            let min_sz = 12;
            let mut l = orig.x;
            let mut t = orig.y;
            let mut r = orig.right();
            let mut b = orig.bottom();
            match handle {
                CropHandle::Move => {
                    let w = orig.width as i32;
                    let h = orig.height as i32;
                    l = (orig.x + dx).clamp(0, (img_w - w).max(0));
                    t = (orig.y + dy).clamp(0, (img_h - h).max(0));
                    r = l + w;
                    b = t + h;
                }
                CropHandle::Left => l = (orig.x + dx).clamp(0, r - min_sz),
                CropHandle::Right => r = (orig.right() + dx).clamp(l + min_sz, img_w),
                CropHandle::Top => t = (orig.y + dy).clamp(0, b - min_sz),
                CropHandle::Bottom => b = (orig.bottom() + dy).clamp(t + min_sz, img_h),
                CropHandle::TopLeft => {
                    l = (orig.x + dx).clamp(0, r - min_sz);
                    t = (orig.y + dy).clamp(0, b - min_sz);
                }
                CropHandle::TopRight => {
                    r = (orig.right() + dx).clamp(l + min_sz, img_w);
                    t = (orig.y + dy).clamp(0, b - min_sz);
                }
                CropHandle::BottomRight => {
                    r = (orig.right() + dx).clamp(l + min_sz, img_w);
                    b = (orig.bottom() + dy).clamp(t + min_sz, img_h);
                }
                CropHandle::BottomLeft => {
                    l = (orig.x + dx).clamp(0, r - min_sz);
                    b = (orig.bottom() + dy).clamp(t + min_sz, img_h);
                }
                _ => {}
            }
            let next = Some(PhysicalRect::new(
                l,
                t,
                (r - l).max(min_sz) as u32,
                (b - t).max(min_sz) as u32,
            ));
            if st.doc.crop_rect == next {
                return false;
            }
            st.doc.crop_rect = next;
            st.layout.sync_cut_confirm_button(&st.doc);
            true
        }
        DragAction::Annotating { anchor_img } => {
            let mut cur = st.doc.viewport.client_to_image_clamped(
                pt,
                canvas_rc,
                st.doc.width(),
                st.doc.height(),
            );
            if shift && st.doc.canvas.active_tool == Some(ToolKind::Arrow) {
                cur = crate::canvas::snap_45_degrees(anchor_img, cur);
            }
            st.doc.canvas.update_draw(anchor_img, cur);
            true
        }
    }
}

fn finish_drag(st: &mut EditorWinState) -> Option<RenderScope> {
    let scope = match st.drag {
        DragAction::Idle => None,
        DragAction::Panning { .. } => None,
        DragAction::Annotating { .. } => {
            st.doc.canvas.finish_draw();
            // 标注落笔后底部「撤销/重做」图标可用态可能变化，刷新整窗状态栏。
            Some(RenderScope::Full)
        }
        DragAction::NewStrip {
            anchor_img,
            had_existing,
            ..
        } => {
            if !st
                .doc
                .strip
                .is_some_and(|s| s.is_valid(st.doc.width(), st.doc.height()))
            {
                st.doc.strip = None;
                // 若原先无选区且用户直接单击画布，在点击处立即落下一个可拖拽调节的裁切行/列
                if !had_existing {
                    st.doc.select_default_strip_at(anchor_img);
                }
            }
            st.layout.sync_cut_confirm_button(&st.doc);
            Some(RenderScope::CanvasOnly)
        }
        DragAction::NewCrop { .. } => {
            if !st
                .doc
                .crop_rect
                .is_some_and(|r| r.width >= 8 && r.height >= 8)
            {
                st.doc.crop_rect = None;
            }
            st.layout.sync_cut_confirm_button(&st.doc);
            Some(RenderScope::CanvasOnly)
        }
        DragAction::AdjustStrip { .. } | DragAction::AdjustCrop { .. } => None,
    };
    st.drag = DragAction::Idle;
    scope
}

fn cursor_for_handle(handle: CropHandle, strip_orient: Option<StripOrientation>) -> PCWSTR {
    match handle {
        CropHandle::StripStart | CropHandle::StripEnd => match strip_orient {
            Some(StripOrientation::Horizontal) => IDC_SIZENS,
            _ => IDC_SIZEWE,
        },
        CropHandle::StripMove | CropHandle::Move => IDC_SIZEALL,
        CropHandle::Top | CropHandle::Bottom => IDC_SIZENS,
        CropHandle::Left | CropHandle::Right => IDC_SIZEWE,
        CropHandle::TopLeft | CropHandle::BottomRight => IDC_SIZENWSE,
        CropHandle::TopRight | CropHandle::BottomLeft => IDC_SIZENESW,
    }
}

unsafe extern "system" fn editor_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCALCSIZE {
        if wparam.0 != 0 {
            if IsZoomed(hwnd).as_bool() {
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                let frame = GetSystemMetrics(SM_CXSIZEFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER);
                params.rgrc[0].left += frame;
                params.rgrc[0].top += frame;
                params.rgrc[0].right -= frame;
                params.rgrc[0].bottom -= frame;
            }
            return LRESULT(0);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<EditorWinState>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let cell = &*ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_GETMINMAXINFO => {
            if let Ok(st) = cell.try_borrow() {
                let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize.x = (720.0 * st.scale).round() as i32;
                mmi.ptMinTrackSize.y = (480.0 * st.scale).round() as i32;
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let gx = (lparam.0 & 0xFFFF) as i16 as i32;
            let gy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                if let Ok(st) = cell.try_borrow() {
                    let lx = gx - rc.left;
                    let ly = gy - rc.top;
                    let w = rc.right - rc.left;
                    let h = rc.bottom - rc.top;
                    if !IsZoomed(hwnd).as_bool() {
                        let b = (6.0 * st.scale).round().max(5.0) as i32;
                        let left = lx < b;
                        let right = lx >= w - b;
                        let top = ly < b;
                        let bottom = ly >= h - b;
                        if top && left {
                            return LRESULT(HTTOPLEFT as isize);
                        }
                        if top && right {
                            return LRESULT(HTTOPRIGHT as isize);
                        }
                        if bottom && left {
                            return LRESULT(HTBOTTOMLEFT as isize);
                        }
                        if bottom && right {
                            return LRESULT(HTBOTTOMRIGHT as isize);
                        }
                        if left {
                            return LRESULT(HTLEFT as isize);
                        }
                        if right {
                            return LRESULT(HTRIGHT as isize);
                        }
                        if top {
                            return LRESULT(HTTOP as isize);
                        }
                        if bottom {
                            return LRESULT(HTBOTTOM as isize);
                        }
                    }
                    if st.layout.is_titlebar_drag_area(PhysicalPoint::new(lx, ly)) {
                        return LRESULT(HTCAPTION as isize);
                    }
                }
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_SIZE => {
            let cw = (lparam.0 & 0xFFFF) as i32;
            let ch = ((lparam.0 >> 16) & 0xFFFF) as i32;
            if cw > 0 && ch > 0 {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.width = cw;
                    st.height = ch;
                    st.ensure_backbuffer();
                    st.relayout();
                    let canvas_rc = st.layout.canvas_rect;
                    let (iw, ih) = (st.doc.width(), st.doc.height());
                    st.doc.viewport.clamp_pan(canvas_rc, iw, ih);
                    st.relayout();
                    st.request_full_repaint(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.full_invalidated = false;
                st.canvas_invalidated = false;
                let dirty = PhysicalRect::new(
                    ps.rcPaint.left,
                    ps.rcPaint.top,
                    (ps.rcPaint.right - ps.rcPaint.left).max(0) as u32,
                    (ps.rcPaint.bottom - ps.rcPaint.top).max(0) as u32,
                );
                let scope = if st.chrome_dirty || !st.backbuffer_ready {
                    Some(RenderScope::Full)
                } else if st.canvas_dirty {
                    Some(RenderScope::CanvasOnly)
                } else {
                    None
                };
                if let Some(scope) = scope {
                    if st.ensure_backbuffer() {
                        let EditorWinState {
                            backbuffer,
                            fonts,
                            layout,
                            doc,
                            cache,
                            topmost,
                            hovered,
                            ..
                        } = &mut *st;
                        if let Some(bb) = backbuffer.as_mut() {
                            render_editor_to_backbuffer(
                                bb, fonts, layout, doc, cache, *topmost, *hovered, scope,
                            );
                            st.chrome_dirty = false;
                            st.canvas_dirty = false;
                            st.backbuffer_ready = true;
                        }
                    }
                }
                if let Some(bb) = st.backbuffer.as_ref() {
                    bb.present(hdc, dirty);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            if let Ok(mut st) = cell.try_borrow_mut() {
                if !st.tracking {
                    track_mouse_leave(hwnd);
                    st.tracking = true;
                }
                if !matches!(st.drag, DragAction::Idle) {
                    if update_drag(&mut st, pt, shift) {
                        st.request_canvas_repaint(hwnd);
                    }
                } else {
                    let next_hov = st.layout.hit_test(pt).map(|h| h.id);
                    let next_handle = if next_hov.is_none() && st.layout.canvas_rect.contains(pt) {
                        match st.doc.active_tool {
                            Some(EditorTool::StripCut) => {
                                st.doc.hit_strip_handle(pt, st.layout.canvas_rect, st.scale)
                            }
                            Some(EditorTool::RectCrop) => {
                                st.doc.hit_crop_handle(pt, st.layout.canvas_rect, st.scale)
                            }
                            Some(EditorTool::Annotate(_)) | None => None,
                        }
                    } else {
                        None
                    };
                    if next_hov != st.hovered {
                        st.hovered = next_hov;
                        st.hovered_handle = next_handle;
                        st.request_full_repaint(hwnd);
                    } else if next_handle != st.hovered_handle {
                        // 仅改变裁剪控点光标样式，不涉及像素变化，避免多余整窗重绘。
                        st.hovered_handle = next_handle;
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.tracking = false;
                st.hovered_handle = None;
                if st.hovered.take().is_some() {
                    st.request_full_repaint(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_code = (lparam.0 & 0xFFFF) as u32;
            if hit_code != HTCLIENT {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let cursor_id = cell
                .try_borrow()
                .ok()
                .map(|st| {
                    if st.hovered.is_some() {
                        return IDC_HAND;
                    }
                    if matches!(st.drag, DragAction::Panning { .. }) {
                        return IDC_SIZEALL;
                    }
                    if let Some(h) = st.hovered_handle {
                        return cursor_for_handle(h, st.doc.strip.map(|s| s.orientation));
                    }
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = ScreenToClient(hwnd, &mut pt);
                    let client_pt = PhysicalPoint::new(pt.x, pt.y);
                    if st.layout.canvas_rect.contains(client_pt) {
                        return match st.doc.active_tool {
                            None => IDC_SIZEALL,
                            Some(EditorTool::Annotate(ToolKind::Text)) => IDC_IBEAM,
                            Some(
                                EditorTool::StripCut
                                | EditorTool::RectCrop
                                | EditorTool::Annotate(_),
                            ) => IDC_CROSS,
                        };
                    }
                    IDC_ARROW
                })
                .unwrap_or(IDC_ARROW);
            if let Ok(cur) = LoadCursorW(None, cursor_id) {
                SetCursor(cur);
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MBUTTONDOWN => {
            let pt = mouse_point(lparam);
            if let Ok(mut st) = cell.try_borrow_mut() {
                if st.layout.canvas_rect.contains(pt) {
                    if st.hovered.take().is_some() {
                        st.request_full_repaint(hwnd);
                    }
                    st.drag = DragAction::Panning {
                        start_client: pt,
                        orig_pan_x: st.doc.viewport.pan_x,
                        orig_pan_y: st.doc.viewport.pan_y,
                    };
                    SetCapture(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            if let Ok(mut st) = cell.try_borrow_mut() {
                if matches!(st.drag, DragAction::Panning { .. }) {
                    st.drag = DragAction::Idle;
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let pt = mouse_point(lparam);
            let _ = SetFocus(hwnd);
            let mut deferred = DeferredAction::None;
            let mut capture = false;

            if let Ok(mut st) = cell.try_borrow_mut() {
                if let Some(hit) = st.layout.hit_test(pt) {
                    deferred = handle_control_click(&mut st, hit.id);
                    st.request_full_repaint(hwnd);
                } else if st.layout.canvas_rect.contains(pt) {
                    let cleared_hover = st.hovered.take().is_some();
                    let canvas_rc = st.layout.canvas_rect;
                    match st.doc.active_tool {
                        None => {
                            st.drag = DragAction::Panning {
                                start_client: pt,
                                orig_pan_x: st.doc.viewport.pan_x,
                                orig_pan_y: st.doc.viewport.pan_y,
                            };
                            capture = true;
                            if cleared_hover {
                                st.request_full_repaint(hwnd);
                            }
                        }
                        Some(tool) => {
                            let img_pt = st.doc.viewport.client_to_image_clamped(
                                pt,
                                canvas_rc,
                                st.doc.width(),
                                st.doc.height(),
                            );
                            match tool {
                                EditorTool::StripCut => {
                                    if let (Some(h), Some(orig)) = (
                                        st.doc.hit_strip_handle(pt, canvas_rc, st.scale),
                                        st.doc.strip,
                                    ) {
                                        st.drag = DragAction::AdjustStrip {
                                            handle: h,
                                            orig,
                                            anchor_img: img_pt,
                                        };
                                    } else {
                                        let had_existing = st.doc.strip.take().is_some();
                                        let initial_orient = match st.doc.strip_axis {
                                            StripAxisMode::Row => {
                                                Some(StripOrientation::Horizontal)
                                            }
                                            StripAxisMode::Column => {
                                                Some(StripOrientation::Vertical)
                                            }
                                            StripAxisMode::Auto => None,
                                        };
                                        st.drag = DragAction::NewStrip {
                                            anchor_img: img_pt,
                                            anchor_client: pt,
                                            locked: initial_orient,
                                            had_existing,
                                        };
                                    }
                                    st.sync_cut_confirm_button();
                                    capture = true;
                                    if cleared_hover {
                                        st.request_full_repaint(hwnd);
                                    } else {
                                        st.request_canvas_repaint(hwnd);
                                    }
                                }
                                EditorTool::RectCrop => {
                                    if let (Some(h), Some(orig)) = (
                                        st.doc.hit_crop_handle(pt, canvas_rc, st.scale),
                                        st.doc.crop_rect,
                                    ) {
                                        st.drag = DragAction::AdjustCrop {
                                            handle: h,
                                            orig,
                                            anchor_img: img_pt,
                                        };
                                    } else {
                                        st.doc.crop_rect = None;
                                        st.drag = DragAction::NewCrop { anchor_img: img_pt };
                                    }
                                    st.sync_cut_confirm_button();
                                    capture = true;
                                    if cleared_hover {
                                        st.request_full_repaint(hwnd);
                                    } else {
                                        st.request_canvas_repaint(hwnd);
                                    }
                                }
                                EditorTool::Annotate(kind) => {
                                    st.doc.canvas.begin_draw(img_pt);
                                    if !matches!(kind, ToolKind::Text | ToolKind::Step) {
                                        st.drag = DragAction::Annotating { anchor_img: img_pt };
                                        capture = true;
                                    }
                                    st.request_full_repaint(hwnd);
                                }
                            }
                        }
                    }
                }
            }

            if capture {
                SetCapture(hwnd);
            }
            execute_deferred(hwnd, deferred);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut had_drag = false;
            if let Ok(mut st) = cell.try_borrow_mut() {
                if !matches!(st.drag, DragAction::Idle) {
                    had_drag = true;
                    match finish_drag(&mut st) {
                        Some(RenderScope::Full) => st.request_full_repaint(hwnd),
                        Some(RenderScope::CanvasOnly) => st.request_canvas_repaint(hwnd),
                        None => {}
                    }
                }
            }
            if had_drag {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let pt = mouse_point(lparam);
            if let Ok(mut st) = cell.try_borrow_mut() {
                if st.layout.hit_test(pt).is_none()
                    && st.layout.canvas_rect.contains(pt)
                    && st.doc.active_tool.is_none()
                {
                    if (st.doc.viewport.zoom - 1.0).abs() < 0.02 {
                        st.fit_to_canvas();
                    } else {
                        st.doc.viewport.reset_actual_size();
                    }
                    st.relayout();
                    st.request_full_repaint(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Ok(mut st) = cell.try_borrow_mut() {
                if st.doc.canvas.is_editing_text() {
                    st.doc.canvas.commit_text();
                    st.request_full_repaint(hwnd);
                } else if st.doc.cancel_pending_cut() {
                    st.relayout();
                    st.request_full_repaint(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let anchor = PhysicalPoint::new(pt.x, pt.y);
            if let Ok(mut st) = cell.try_borrow_mut() {
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                if shift && matches!(st.doc.active_tool, Some(EditorTool::Annotate(_))) {
                    if st
                        .doc
                        .canvas
                        .adjust_thickness(if delta > 0 { 1 } else { -1 })
                    {
                        if st.hovered.is_some() {
                            st.request_full_repaint(hwnd);
                        } else {
                            st.request_canvas_repaint(hwnd);
                        }
                    }
                } else {
                    let steps = (delta.abs() as f32 / 120.0).clamp(0.25, 3.0);
                    let factor = if delta > 0 {
                        1.12f32.powf(steps)
                    } else {
                        (1.0 / 1.12f32).powf(steps)
                    };
                    let canvas_rc = st.layout.canvas_rect;
                    let center = if canvas_rc.contains(anchor) {
                        anchor
                    } else {
                        PhysicalPoint::new(
                            canvas_rc.x + canvas_rc.width as i32 / 2,
                            canvas_rc.y + canvas_rc.height as i32 / 2,
                        )
                    };
                    let (iw, ih) = (st.doc.width(), st.doc.height());
                    if st
                        .doc
                        .viewport
                        .zoom_around_point(factor, center, canvas_rc, iw, ih)
                    {
                        st.relayout();
                        st.request_full_repaint(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let mut deferred = DeferredAction::None;

            if let Ok(mut st) = cell.try_borrow_mut() {
                let mut dirty = false;
                if vk == VK_RETURN.0 {
                    if st.doc.canvas.is_editing_text() {
                        st.doc.canvas.commit_text();
                        dirty = true;
                    } else if st.doc.apply_pending_cut() {
                        st.relayout();
                        dirty = true;
                    }
                } else if vk == VK_ESCAPE.0 {
                    if st.doc.canvas.is_editing_text() {
                        st.doc.canvas.commit_text();
                        dirty = true;
                    } else if st.doc.cancel_pending_cut() {
                        st.relayout();
                        dirty = true;
                    } else {
                        deferred = DeferredAction::Close;
                    }
                } else if ctrl && vk == b'Z' as u16 && shift {
                    if st.doc.redo() {
                        st.relayout();
                        dirty = true;
                    }
                } else if ctrl && vk == b'Z' as u16 {
                    if st.doc.undo() {
                        st.relayout();
                        dirty = true;
                    }
                } else if ctrl && vk == b'Y' as u16 {
                    if st.doc.redo() {
                        st.relayout();
                        dirty = true;
                    }
                } else if ctrl && vk == b'C' as u16 {
                    deferred = DeferredAction::Copy(st.doc.export_frame());
                } else if ctrl && vk == b'S' as u16 {
                    deferred = DeferredAction::Save(st.doc.export_frame());
                } else if ctrl && vk == b'0' as u16 {
                    st.fit_to_canvas();
                    st.relayout();
                    dirty = true;
                } else if ctrl && vk == b'1' as u16 {
                    st.doc.viewport.reset_actual_size();
                    st.relayout();
                    dirty = true;
                } else if ctrl && (vk == VK_OEM_PLUS.0 || vk == VK_ADD.0) {
                    let rc = st.layout.canvas_rect;
                    let c =
                        PhysicalPoint::new(rc.x + rc.width as i32 / 2, rc.y + rc.height as i32 / 2);
                    let (iw, ih) = (st.doc.width(), st.doc.height());
                    if st.doc.viewport.zoom_around_point(1.2, c, rc, iw, ih) {
                        st.relayout();
                        dirty = true;
                    }
                } else if ctrl && (vk == VK_OEM_MINUS.0 || vk == VK_SUBTRACT.0) {
                    let rc = st.layout.canvas_rect;
                    let c =
                        PhysicalPoint::new(rc.x + rc.width as i32 / 2, rc.y + rc.height as i32 / 2);
                    let (iw, ih) = (st.doc.width(), st.doc.height());
                    if st.doc.viewport.zoom_around_point(1.0 / 1.2, c, rc, iw, ih) {
                        st.relayout();
                        dirty = true;
                    }
                }
                if dirty {
                    st.request_full_repaint(hwnd);
                }
            }

            execute_deferred(hwnd, deferred);
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    if st.doc.canvas.is_editing_text() && st.doc.canvas.push_text_char(ch) {
                        if st.hovered.is_some() {
                            st.request_full_repaint(hwnd);
                        } else {
                            st.request_canvas_repaint(hwnd);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            if let Ok(st) = cell.try_borrow() {
                if let Some(edit) = &st.doc.canvas.editing_text {
                    let (cx, cy) = st.doc.viewport.image_to_client(
                        edit.pos.x as f32,
                        edit.pos.y as f32 + edit.font_size as f32,
                        st.layout.canvas_rect,
                        st.doc.width(),
                        st.doc.height(),
                    );
                    let himc = ImmGetContext(hwnd);
                    if !himc.is_invalid() {
                        let cf = COMPOSITIONFORM {
                            dwStyle: CFS_POINT,
                            ptCurrentPos: POINT {
                                x: cx.round() as i32,
                                y: cy.round() as i32,
                            },
                            ..Default::default()
                        };
                        let _ = ImmSetCompositionWindow(himc, &cf);
                        let _ = ImmReleaseContext(hwnd, himc);
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr as *mut RefCell<EditorWinState>));
            ACTIVE_EDITOR_COUNT.fetch_sub(1, Ordering::Relaxed);
            crate::memory::reclaim_after_transient_close();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
