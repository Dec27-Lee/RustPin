use std::cell::RefCell;
use std::mem::size_of;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};

use rustpin_core::{CapturedFrame, MonitorInfo, PhysicalPoint, PhysicalRect};
use rustpin_platform::{
    collect_window_elements, read_clipboard_content, write_text_to_clipboard, ClipboardContent,
    SnapWindow,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    GetUpdateRect, InvalidateRect, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::{
    ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow, CFS_POINT, COMPOSITIONFORM,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, RegisterHotKey, ReleaseCapture, SetCapture, SetFocus, UnregisterHotKey,
    HOT_KEY_MODIFIERS, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F2, VK_HOME,
    VK_LEFT, VK_NEXT, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, LoadCursorW,
    PostMessageW, RegisterClassW, SetCursor, SetCursorPos, SetForegroundWindow, SetWindowLongPtrW,
    ShowWindow, CS_DBLCLKS, GWLP_USERDATA, HCURSOR, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM,
    IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, SW_HIDE, SW_SHOW, WM_CHAR,
    WM_ERASEBKGND, WM_HOTKEY, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_RBUTTONUP, WM_SETCURSOR, WM_USER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::canvas::ToolKind;
use crate::color_picker::PickerHit;
use crate::config::AnnotationPrefs;

use crate::render::{render_monitor_incremental, MonitorCache, MonitorRenderState};
use crate::session::{
    ArrowHit, CaptureOutcome, CaptureSession, DragMode, HitTarget, PolylineHit, ResizeHandle,
    ShapeHit, SizeEditorClickResult, StyleAction, StylePopover, StyleWidget, ToolbarAction,
    ToolbarMenu,
};
use crate::size_editor::SizeEditorHit;
use crate::text::FontSet;

pub const WM_CAPTURE_DONE: u32 = WM_USER + 201;
const WM_SNAP_READY: u32 = WM_USER + 202;
const WM_QR_READY: u32 = WM_USER + 207;
const HOTKEY_ESC_OVERLAY: i32 = 0x5100;

const OVERLAY_CLASS: PCWSTR = w!("RustPin.OverlayWindow");
static REGISTER_CLASS: Once = Once::new();

struct BackBuffer {
    mem_dc: HDC,
    bitmap: HBITMAP,
    prev: HGDIOBJ,
    bits: *mut u8,
    byte_len: usize,
    width: i32,
    height: i32,
}

impl BackBuffer {
    fn new(width: i32, height: i32) -> Result<Self, windows::core::Error> {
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
            let mem_dc = CreateCompatibleDC(HDC::default());
            if mem_dc.is_invalid() {
                return Err(windows::core::Error::from_win32());
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let prev = SelectObject(mem_dc, bitmap);
            Ok(Self {
                mem_dc,
                bitmap,
                prev,
                bits: bits as *mut u8,
                byte_len: (width as usize) * (height as usize) * 4,
                width,
                height,
            })
        }
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.byte_len) }
    }
}

impl Drop for BackBuffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.prev);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

type PendingQrResult = Arc<Mutex<Option<(u64, Vec<rustpin_ocr::QrDetection>)>>>;

struct SharedState {
    controller: HWND,
    session: CaptureSession,
    pin_viewport: Option<PinViewport>,
    windows: Vec<HWND>,
    self_invalidated: Vec<bool>,
    force_full_blit: Vec<bool>,
    render_epoch: u64,
    outcome: Option<CaptureOutcome>,
    auto_translate: bool,
    snap_cancel: Arc<AtomicBool>,
    pending_elements: Arc<Mutex<Option<Vec<Vec<PhysicalRect>>>>>,
    qr_epoch: u64,
    pending_qr: PendingQrResult,
}

pub struct PinViewport {
    frame: CapturedFrame,
    screen_rect: PhysicalRect,
}

impl PinViewport {
    pub fn new(mut frame: CapturedFrame, monitor: &MonitorInfo) -> Self {
        let mb = monitor.bounds;
        let scale = monitor.scale_factor().clamp(1.0, 3.0);
        let side = ((16.0 * scale).round() as u32).min(mb.width / 8);
        let top = ((34.0 * scale).round() as u32).min(mb.height / 8);
        let bottom = ((124.0 * scale).round() as u32).min(mb.height / 3);
        let available_w = mb.width - side * 2;
        let available_h = mb.height - top - bottom;
        let width = frame.width().min(available_w);
        let height = frame.height().min(available_h);
        let x = mb.x + (side + (available_w - width) / 2) as i32;
        let y = mb.y + (top + (available_h - height) / 2) as i32;
        frame.bounds.x = x;
        frame.bounds.y = y;
        Self {
            frame,
            screen_rect: PhysicalRect::new(x, y, width, height),
        }
    }

    fn copy_visible_pixels(&self, snapshot: &mut CapturedFrame, visible: PhysicalRect) {
        let source_x = (visible.x - self.frame.bounds.x) as usize * 4;
        let source_y = (visible.y - self.frame.bounds.y) as usize;
        let dest_x = (visible.x - snapshot.bounds.x) as usize * 4;
        let dest_y = (visible.y - snapshot.bounds.y) as usize;
        let source_stride = self.frame.width() as usize * 4;
        let dest_stride = snapshot.width() as usize * 4;
        let row_bytes = visible.width as usize * 4;
        for row in 0..visible.height as usize {
            let src = (source_y + row) * source_stride + source_x;
            let dst = (dest_y + row) * dest_stride + dest_x;
            snapshot.bgra[dst..dst + row_bytes]
                .copy_from_slice(&self.frame.bgra[src..src + row_bytes]);
        }
    }
}

impl SharedState {
    fn finish(&mut self, outcome: CaptureOutcome) {
        if self.outcome.is_none() {
            self.outcome = Some(outcome);
            unsafe {
                let _ = PostMessageW(self.controller, WM_CAPTURE_DONE, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn invalidate_all(&mut self) {
        // 仅标记脏区异步重绘，避免高频鼠标移动期间同步触发 WM_PAINT 造成 RefCell 重入与多余渲染；
        // 同一帧合并多次事件时跳过重复 InvalidateRect，并在外部系统暴露脏区时回退全量 BitBlt。
        self.render_epoch = self.render_epoch.wrapping_add(1);
        for (i, &hwnd) in self.windows.iter().enumerate() {
            if !self.self_invalidated[i] {
                unsafe {
                    let mut existing = RECT::default();
                    if GetUpdateRect(hwnd, Some(&mut existing), false).as_bool() {
                        self.force_full_blit[i] = true;
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
                self.self_invalidated[i] = true;
            }
        }
    }

    fn pin_view_offset(&self) -> PhysicalPoint {
        if let Some((viewport, visible)) = self.pin_viewport.as_ref().zip(self.session.selection) {
            PhysicalPoint::new(
                visible.x - viewport.screen_rect.x,
                visible.y - viewport.screen_rect.y,
            )
        } else {
            PhysicalPoint::default()
        }
    }

    fn scroll_pin_view(&mut self, dx: i32, dy: i32) {
        if self.session.drag != DragMode::Idle || self.session.color_picker.is_some() {
            return;
        }
        let Some((viewport, visible)) = self.pin_viewport.as_ref().zip(self.session.selection)
        else {
            return;
        };
        let target = PhysicalRect::new(
            visible.x.saturating_add(dx),
            visible.y.saturating_add(dy),
            visible.width,
            visible.height,
        )
        .clamp_within(&viewport.frame.bounds);
        if visible == target {
            return;
        }

        // 保留画布坐标，只移动显示器的绘制原点和视口，标注在滚动前后始终指向同一原图像素。
        let (dx, dy) = (target.x - visible.x, target.y - visible.y);
        let session = &mut self.session;
        session.monitors[0].bounds = session.monitors[0].bounds.translated(dx, dy);
        session.snapshot.bounds = session.snapshot.bounds.translated(dx, dy);
        session.selection = Some(target);
        viewport.copy_visible_pixels(&mut session.snapshot, target);
        session.on_mouse_move(PhysicalPoint::new(
            session.cursor.x + dx,
            session.cursor.y + dy,
        ));
        self.invalidate_all();
    }

    /// 选区定型后异步裁剪选区像素并在后台线程扫描二维码，旧请求通过 `qr_epoch` 自动丢弃。
    fn schedule_qr_scan(&mut self) {
        self.qr_epoch = self.qr_epoch.wrapping_add(1);
        self.session.clear_qr();
        if self.session.quick_copy_mode || self.pin_viewport.is_some() || self.windows.is_empty() {
            return;
        }
        let Some(sel) = self.session.selection else {
            return;
        };
        if sel.width < 24 || sel.height < 24 {
            return;
        }
        let Some(cropped) = self.session.snapshot.crop_global(sel) else {
            return;
        };
        let epoch = self.qr_epoch;
        let pending = Arc::clone(&self.pending_qr);
        let cancel = Arc::clone(&self.snap_cancel);
        let notify_raw = self.windows[0].0 as isize;
        std::thread::spawn(move || {
            let results =
                rustpin_ocr::decode_qr_bgra(&cropped.bgra, cropped.width(), cropped.height());
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(mut guard) = pending.lock() {
                *guard = Some((epoch, results));
            }
            unsafe {
                let _ = PostMessageW(
                    HWND(notify_raw as *mut _),
                    WM_QR_READY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }
}

struct WindowCtx {
    monitor_index: usize,
    shared: Rc<RefCell<SharedState>>,
    backbuffer: BackBuffer,
    cache: MonitorCache,
    fonts: FontSet,
    render_state: MonitorRenderState,
    last_monitor_bounds: PhysicalRect,
    last_rendered_epoch: u64,
    presented_once: bool,
}

struct OverlayInner {
    shared: Rc<RefCell<SharedState>>,
    // 使用定长堆切片确保各元素地址稳定，供 Win32 窗口的 GWLP_USERDATA 长期安全引用。
    ctxs: Box<[WindowCtx]>,
}

impl OverlayInner {
    fn destroy_windows(&mut self) {
        self.shared
            .borrow()
            .snap_cancel
            .store(true, Ordering::Relaxed);
        let hwnds = std::mem::take(&mut self.shared.borrow_mut().windows);
        for hwnd in hwnds {
            unsafe {
                let _ = UnregisterHotKey(hwnd, HOTKEY_ESC_OVERLAY);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                // 先立即隐藏再销毁，协助 Win10 DWM 尽快移除全屏蒙层，避免后续长截图首帧抓到残影。
                let _ = ShowWindow(hwnd, SW_HIDE);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

/// 截图蒙层启动偏好与初始状态配置。
pub struct OverlayOptions {
    pub show_shortcut_guide: bool,
    pub default_window_snap: bool,
    pub quick_copy_mode: bool,
    pub last_selection: Option<PhysicalRect>,
    pub initial_selection: Option<PhysicalRect>,
    pub annotation_prefs: AnnotationPrefs,
    pub pin_viewport: Option<PinViewport>,
    /// 选区完成后直接打开翻译窗口（全局翻译快捷键使用）。
    pub auto_translate: bool,
}

/// 为每块显示器独立创建物理像素 1:1 贴合的全屏无边框 Overlay，规避混合 DPI 跨屏模糊与错位。
pub struct ActiveOverlay {
    inner: Option<OverlayInner>,
}

impl ActiveOverlay {
    pub fn start(
        controller: HWND,
        monitors: Vec<MonitorInfo>,
        snapshot: CapturedFrame,
        snap_windows: Vec<SnapWindow>,
        options: OverlayOptions,
    ) -> Result<Self, windows::core::Error> {
        register_overlay_class();

        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }

        let uia_targets: Vec<(isize, PhysicalRect)> =
            snap_windows.iter().map(|w| (w.hwnd, w.bounds)).collect();
        let snap_cancel = Arc::new(AtomicBool::new(false));
        let pending_elements = Arc::new(Mutex::new(None));

        let mut session = CaptureSession::new(
            snapshot,
            monitors.clone(),
            snap_windows,
            PhysicalPoint::new(cursor.x, cursor.y),
        );
        session.apply_preferences(
            options.show_shortcut_guide,
            options.default_window_snap,
            options.last_selection,
        );
        session.quick_copy_mode = options.quick_copy_mode;
        session.apply_annotation_prefs(&options.annotation_prefs);
        if let Some(sel) = options.initial_selection {
            session.selection = Some(sel);
            session.hovered_snap = None;
        }
        if let Some(viewport) = &options.pin_viewport {
            session.pin_image_bounds = Some(viewport.frame.bounds);
            session.selection = Some(viewport.screen_rect);
            viewport.copy_visible_pixels(&mut session.snapshot, viewport.screen_rect);
        }

        let shared = Rc::new(RefCell::new(SharedState {
            controller,
            session,
            pin_viewport: options.pin_viewport,
            windows: Vec::with_capacity(monitors.len()),
            self_invalidated: vec![false; monitors.len()],
            force_full_blit: vec![false; monitors.len()],
            render_epoch: 0,
            outcome: None,
            auto_translate: options.auto_translate,
            snap_cancel: Arc::clone(&snap_cancel),
            pending_elements: Arc::clone(&pending_elements),
            qr_epoch: 0,
            pending_qr: Arc::new(Mutex::new(None)),
        }));

        let mut ctx_vec = Vec::with_capacity(monitors.len());
        for (idx, monitor) in monitors.iter().enumerate() {
            let b = monitor.bounds;
            let mut backbuffer = BackBuffer::new(b.width as i32, b.height as i32)?;
            let cache = MonitorCache::build(&shared.borrow().session.snapshot, monitor);
            let fonts = FontSet::new(monitor.scale_factor().clamp(1.0, 3.0));
            let mut render_state = MonitorRenderState::default();
            let output = render_monitor_incremental(
                &shared.borrow().session,
                monitor,
                &cache,
                backbuffer.pixels_mut(),
                &mut render_state,
            );
            fonts.draw_runs(backbuffer.mem_dc, &output.texts);
            ctx_vec.push(WindowCtx {
                monitor_index: idx,
                shared: Rc::clone(&shared),
                backbuffer,
                cache,
                fonts,
                render_state,
                last_monitor_bounds: b,
                last_rendered_epoch: 0,
                presented_once: false,
            });
        }
        let mut ctxs = ctx_vec.into_boxed_slice();

        let hinstance = unsafe { GetModuleHandleW(None)? };
        let mut focus_hwnd = HWND::default();

        for (idx, monitor) in monitors.iter().enumerate() {
            let b = monitor.bounds;
            let ctx_ptr = &mut ctxs[idx] as *mut WindowCtx as isize;
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    OVERLAY_CLASS,
                    w!("RustPin Overlay"),
                    WS_POPUP,
                    b.x,
                    b.y,
                    b.width as i32,
                    b.height as i32,
                    None,
                    None,
                    hinstance,
                    None,
                )?
            };

            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr);
                let _ = ShowWindow(hwnd, SW_SHOW);
            }

            if monitor
                .bounds
                .contains(PhysicalPoint::new(cursor.x, cursor.y))
                || focus_hwnd.0.is_null()
            {
                focus_hwnd = hwnd;
            }
            shared.borrow_mut().windows.push(hwnd);
        }

        if !focus_hwnd.0.is_null() {
            unsafe {
                let _ = RegisterHotKey(
                    focus_hwnd,
                    HOTKEY_ESC_OVERLAY,
                    HOT_KEY_MODIFIERS(0),
                    VK_ESCAPE.0 as u32,
                );
                let _ = SetForegroundWindow(focus_hwnd);
                let _ = SetFocus(focus_hwnd);
            }

            // 后台异步扫描可见窗口的 UIA 控件树，完成后通知主线程刷新最小单元吸附。
            let notify_raw = focus_hwnd.0 as isize;
            if !uia_targets.is_empty() {
                std::thread::spawn(move || {
                    let elements = collect_window_elements(&uia_targets, &snap_cancel);
                    if snap_cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Ok(mut guard) = pending_elements.lock() {
                        *guard = Some(elements);
                    }
                    unsafe {
                        let _ = PostMessageW(
                            HWND(notify_raw as *mut _),
                            WM_SNAP_READY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                });
            }
        }

        if shared.borrow().session.selection.is_some() && shared.borrow().pin_viewport.is_none() {
            shared.borrow_mut().schedule_qr_scan();
        }

        Ok(Self {
            inner: Some(OverlayInner { shared, ctxs }),
        })
    }

    /// 确认复制当前选区（或当前悬停吸附区域 / 全屏）到剪贴板并结束蒙层。
    pub fn confirm_copy(&self) -> bool {
        let Some(inner) = &self.inner else {
            return false;
        };
        let mut shared = inner.shared.borrow_mut();
        if let Some(outcome) = shared.session.confirm_copy() {
            shared.finish(outcome);
            true
        } else {
            false
        }
    }

    pub fn take_result(mut self) -> (CapturedFrame, Option<CaptureOutcome>, AnnotationPrefs) {
        let mut inner = self.inner.take().expect("active overlay already consumed");
        inner.destroy_windows();
        drop(inner.ctxs);
        let mut state = Rc::try_unwrap(inner.shared)
            .unwrap_or_else(|_| unreachable!("all overlay windows are destroyed"))
            .into_inner();
        let prefs = state.session.export_annotation_prefs();
        let mut snapshot = state
            .pin_viewport
            .map_or(state.session.snapshot, |view| view.frame);
        if !matches!(state.outcome, None | Some(CaptureOutcome::Cancelled)) {
            state.session.canvas.composite_onto_frame(&mut snapshot);
        }
        (snapshot, state.outcome, prefs)
    }
}

impl Drop for ActiveOverlay {
    fn drop(&mut self) {
        if let Some(mut inner) = self.inner.take() {
            inner.destroy_windows();
        }
    }
}

fn register_overlay_class() {
    REGISTER_CLASS.call_once(|| unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: OVERLAY_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

// 跨屏拖拽时鼠标捕获窗可能收到负客户区坐标，必须先按 i16 符号扩展再换算为全局坐标。
fn lparam_to_global(ctx: &WindowCtx, lparam: LPARAM) -> PhysicalPoint {
    let lx = (lparam.0 & 0xFFFF) as i16 as i32;
    let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let mb = ctx.shared.borrow().session.monitors[ctx.monitor_index].bounds;
    PhysicalPoint::new(mb.x + lx, mb.y + ly)
}

fn cursor_for_hit(hit: HitTarget) -> PCWSTR {
    match hit {
        HitTarget::Outside => IDC_CROSS,
        HitTarget::Inside => IDC_SIZEALL,
        HitTarget::Handle(ResizeHandle::TopLeft | ResizeHandle::BottomRight) => IDC_SIZENWSE,
        HitTarget::Handle(ResizeHandle::TopRight | ResizeHandle::BottomLeft) => IDC_SIZENESW,
        HitTarget::Handle(ResizeHandle::Top | ResizeHandle::Bottom) => IDC_SIZENS,
        HitTarget::Handle(ResizeHandle::Left | ResizeHandle::Right) => IDC_SIZEWE,
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowCtx;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ctx = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SNAP_READY => {
            let mut state = ctx.shared.borrow_mut();
            let elements = state
                .pending_elements
                .lock()
                .ok()
                .and_then(|mut g| g.take());
            if let Some(elements) = elements {
                state.session.attach_snap_elements(elements);
                state.invalidate_all();
            }
            LRESULT(0)
        }
        WM_QR_READY => {
            let mut state = ctx.shared.borrow_mut();
            let ready = state.pending_qr.lock().ok().and_then(|mut g| g.take());
            if let Some((epoch, results)) = ready {
                if epoch == state.qr_epoch && state.session.selection.is_some() {
                    state.session.set_qr_results(results);
                    state.invalidate_all();
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let (was_self, force_full, dirty_rects, full_redraw) = {
                let mut shared = ctx.shared.borrow_mut();
                let idx = ctx.monitor_index;
                let was_self = shared.self_invalidated.get(idx).copied().unwrap_or(false);
                let force_full = shared.force_full_blit.get(idx).copied().unwrap_or(false);
                if let Some(slot) = shared.self_invalidated.get_mut(idx) {
                    *slot = false;
                }
                if let Some(slot) = shared.force_full_blit.get_mut(idx) {
                    *slot = false;
                }
                let epoch = shared.render_epoch;
                if ctx.last_rendered_epoch != epoch {
                    let monitor = &shared.session.monitors[idx];
                    if ctx.last_monitor_bounds != monitor.bounds {
                        ctx.render_state = MonitorRenderState::default();
                        ctx.last_monitor_bounds = monitor.bounds;
                    }
                    let output = render_monitor_incremental(
                        &shared.session,
                        monitor,
                        &ctx.cache,
                        ctx.backbuffer.pixels_mut(),
                        &mut ctx.render_state,
                    );
                    ctx.fonts.draw_runs(ctx.backbuffer.mem_dc, &output.texts);
                    ctx.last_rendered_epoch = epoch;
                    (was_self, force_full, output.dirty_rects, output.full_redraw)
                } else {
                    (was_self, force_full, Vec::new(), false)
                }
            };

            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !ctx.presented_once || !was_self || force_full || full_redraw {
                let x = ps.rcPaint.left.clamp(0, ctx.backbuffer.width);
                let y = ps.rcPaint.top.clamp(0, ctx.backbuffer.height);
                let r = ps.rcPaint.right.clamp(x, ctx.backbuffer.width);
                let b = ps.rcPaint.bottom.clamp(y, ctx.backbuffer.height);
                if r > x && b > y {
                    let _ = BitBlt(
                        hdc,
                        x,
                        y,
                        r - x,
                        b - y,
                        ctx.backbuffer.mem_dc,
                        x,
                        y,
                        SRCCOPY,
                    );
                }
            } else {
                for rect in &dirty_rects {
                    let _ = BitBlt(
                        hdc,
                        rect.x,
                        rect.y,
                        rect.width as i32,
                        rect.height as i32,
                        ctx.backbuffer.mem_dc,
                        rect.x,
                        rect.y,
                        SRCCOPY,
                    );
                }
            }
            let _ = EndPaint(hwnd, &ps);
            ctx.presented_once = true;
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let shared = ctx.shared.borrow();
            let offset = shared.pin_view_offset();
            let gp = PhysicalPoint::new(pt.x + offset.x, pt.y + offset.y);
            // 橡皮擦笔刷模式：范围光标由画布自绘（圆环 + 中心准星），隐藏系统十字避免叠加干扰。
            let brush_cursor_hidden = shared.session.brush_cursor_at(gp);
            let cursor_id = if let Some(picker) = &shared.session.color_picker {
                if picker.eyedropper_active {
                    IDC_CROSS
                } else {
                    match picker.hit_test(gp) {
                        Some(PickerHit::TitleBar) => IDC_SIZEALL,
                        Some(PickerHit::SvBox) => IDC_CROSS,
                        Some(PickerHit::ColorInput | PickerHit::AlphaInput) => IDC_IBEAM,
                        Some(
                            PickerHit::CloseBtn
                            | PickerHit::EyedropperBtn
                            | PickerHit::HueTrack
                            | PickerHit::AlphaTrack
                            | PickerHit::FormatBtn
                            | PickerHit::FormatMenuItem(_)
                            | PickerHit::ConfirmBtn
                            | PickerHit::CancelBtn,
                        ) => IDC_HAND,
                        _ => IDC_ARROW,
                    }
                }
            } else if let Some(ed) = &shared.session.size_editor {
                match ed.hit_test(gp) {
                    Some(SizeEditorHit::Field(_)) => IDC_IBEAM,
                    Some(SizeEditorHit::ConfirmBtn) => IDC_HAND,
                    _ => IDC_ARROW,
                }
            } else if shared.session.hit_toolbar(gp).is_some()
                || shared.session.hit_style_bar(gp).is_some()
                || shared.session.hit_size_badge(gp).is_some()
            {
                IDC_HAND
            } else if shared.session.point_in_toolbar_menu(gp) {
                IDC_ARROW
            } else if let Some(hit) = shared
                .session
                .hit_active_shape(gp)
                .or_else(|| shared.session.hit_active_mosaic_rect(gp))
            {
                match hit {
                    ShapeHit::CornerRadius => IDC_HAND,
                    ShapeHit::Handle(h) => cursor_for_hit(HitTarget::Handle(h)),
                    ShapeHit::Inside => IDC_SIZEALL,
                }
            } else if let Some(hit) = shared.session.hit_active_arrow(gp) {
                match hit {
                    ArrowHit::Start | ArrowHit::End | ArrowHit::CurveControl => IDC_HAND,
                    ArrowHit::Shaft => IDC_SIZEALL,
                }
            } else if let Some(hit) = shared.session.hit_active_polyline(gp) {
                match hit {
                    PolylineHit::Vertex(_) | PolylineHit::CurveControl(_) => IDC_HAND,
                    PolylineHit::Segment => IDC_SIZEALL,
                }
            } else if shared.session.canvas.active_tool == Some(ToolKind::Text)
                && shared.session.hit_test(gp) == HitTarget::Inside
            {
                IDC_IBEAM
            } else if shared.session.canvas.active_tool == Some(ToolKind::Watermark)
                && shared.session.hit_test(gp) == HitTarget::Inside
            {
                IDC_SIZEALL
            } else if shared.session.canvas.active_tool.is_some()
                && shared.session.hit_test(gp) == HitTarget::Inside
            {
                IDC_CROSS
            } else {
                cursor_for_hit(shared.session.hit_test(gp))
            };
            if brush_cursor_hidden {
                // 传 NULL 收起系统光标，由画布自绘的范围指示替代。
                SetCursor(HCURSOR(null_mut()));
            } else if let Ok(cursor) = LoadCursorW(None, cursor_id) {
                SetCursor(cursor);
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let pt = lparam_to_global(ctx, lparam);
            let mut shared = ctx.shared.borrow_mut();
            shared.session.shift_down = GetKeyState(VK_SHIFT.0 as i32) < 0;
            if shared.session.color_picker.is_some() {
                if shared.session.color_picker_left_down(pt) {
                    SetCapture(hwnd);
                }
                let _ = SetFocus(hwnd);
                shared.invalidate_all();
                return LRESULT(0);
            }
            if shared.session.size_editor.is_some() {
                match shared.session.size_editor_left_down(pt) {
                    SizeEditorClickResult::DragText => {
                        SetCapture(hwnd);
                    }
                    SizeEditorClickResult::Confirmed { changed } => {
                        if changed {
                            shared.schedule_qr_scan();
                        }
                    }
                    SizeEditorClickResult::Handled => {}
                }
                let _ = SetFocus(hwnd);
                shared.invalidate_all();
                return LRESULT(0);
            }
            if shared.session.toolbar_menu != ToolbarMenu::None {
                if let Some(action) = shared.session.hit_toolbar(pt) {
                    execute_toolbar_action(&mut shared, action);
                    return LRESULT(0);
                }
                if shared.session.point_in_toolbar_menu(pt) {
                    return LRESULT(0);
                }
                shared.session.toolbar_menu = ToolbarMenu::None;
            }
            if let Some(action) = shared.session.hit_style_bar(pt) {
                if matches!(action, StyleAction::DragSlider(_)) {
                    SetCapture(hwnd);
                }
                shared.session.trigger_style_action(action, pt);
                shared.invalidate_all();
                return LRESULT(0);
            }
            shared.session.style_popover = StylePopover::None;
            if let Some(action) = shared.session.hit_toolbar(pt) {
                execute_toolbar_action(&mut shared, action);
                return LRESULT(0);
            }
            if let Some(badge_rect) = shared.session.hit_size_badge(pt) {
                shared.session.open_size_editor(badge_rect);
                let _ = SetFocus(hwnd);
                shared.invalidate_all();
                return LRESULT(0);
            }
            SetCapture(hwnd);
            let _ = SetFocus(hwnd);
            shared.session.on_left_down(pt);
            shared.invalidate_all();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = lparam_to_global(ctx, lparam);
            let shift_down = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let mut shared = ctx.shared.borrow_mut();
            if pt == shared.session.cursor && shift_down == shared.session.shift_down {
                return LRESULT(0);
            }
            shared.session.shift_down = shift_down;
            shared.session.on_mouse_move(pt);
            shared.invalidate_all();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let pt = lparam_to_global(ctx, lparam);
            let _ = ReleaseCapture();
            let mut shared = ctx.shared.borrow_mut();
            if shared.session.size_editor.is_some() {
                shared.session.size_editor_left_up();
                shared.invalidate_all();
                return LRESULT(0);
            }
            let prev_drag = shared.session.drag;
            shared.session.shift_down = GetKeyState(VK_SHIFT.0 as i32) < 0;
            shared.session.on_left_up(pt);
            if let Some(outcome) = shared.session.finish_quick_copy_if_ready() {
                shared.finish(outcome);
                return LRESULT(0);
            }
            if matches!(
                prev_drag,
                DragMode::Creating { .. } | DragMode::Moving { .. } | DragMode::Resizing { .. }
            ) {
                shared.schedule_qr_scan();
            }
            if shared.auto_translate && matches!(prev_drag, DragMode::Creating { .. }) {
                if let Some(rect) = shared.session.selection.filter(|rect| !rect.is_empty()) {
                    shared.finish(CaptureOutcome::TranslateImage(rect));
                    return LRESULT(0);
                }
            }
            shared.invalidate_all();
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let pt = lparam_to_global(ctx, lparam);
            let mut shared = ctx.shared.borrow_mut();
            if shared.session.color_picker.is_some() {
                let _ = shared.session.color_picker_left_down(pt);
                shared.invalidate_all();
                return LRESULT(0);
            }
            if shared.session.size_editor.is_some() {
                if let SizeEditorClickResult::Confirmed { changed: true } =
                    shared.session.size_editor_double_click(pt)
                {
                    shared.schedule_qr_scan();
                }
                shared.invalidate_all();
                return LRESULT(0);
            }
            if let Some(outcome) = shared.session.on_double_click(pt) {
                shared.finish(outcome);
            } else {
                shared.invalidate_all();
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let mut shared = ctx.shared.borrow_mut();
            if let Some(outcome) = shared.session.on_right_click() {
                shared.finish(outcome);
            } else {
                shared.invalidate_all();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            if delta == 0 {
                return LRESULT(0);
            }
            let mut shared = ctx.shared.borrow_mut();
            let step = delta.signum();
            let ctrl_down = GetKeyState(VK_CONTROL.0 as i32) < 0;
            if shared.pin_viewport.is_some() && shared.session.color_picker.is_none() && !ctrl_down
            {
                let scale = shared.session.monitors[0].scale_factor().clamp(1.0, 3.0);
                let pixels = (delta as f32 * scale * 0.8).round() as i32;
                if msg == WM_MOUSEHWHEEL {
                    shared.scroll_pin_view(pixels, 0);
                } else if GetKeyState(VK_SHIFT.0 as i32) < 0 {
                    shared.scroll_pin_view(-pixels, 0);
                } else {
                    shared.scroll_pin_view(0, -pixels);
                }
            } else if msg == WM_MOUSEWHEEL && shared.session.handle_wheel(step) {
                shared.invalidate_all();
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            // 将中文输入法候选框定位到当前文字标注光标或水印文字输入框下方。
            let shared = ctx.shared.borrow();
            let mb = shared.session.monitors[ctx.monitor_index].bounds;
            let ime_pos = if let Some(edit) = &shared.session.canvas.editing_text {
                Some(POINT {
                    x: edit.pos.x - mb.x,
                    y: edit.pos.y - mb.y + edit.font_size as i32 + 4,
                })
            } else if shared.session.canvas.editing_watermark {
                shared.session.style_bar_layout().and_then(|bar| {
                    bar.items
                        .iter()
                        .find(|it| it.widget == StyleWidget::WatermarkTextPill)
                        .map(|it| POINT {
                            x: it.rect.x - mb.x,
                            y: it.rect.bottom() - mb.y + 4,
                        })
                })
            } else {
                None
            };
            if let Some(pos) = ime_pos {
                let himc = ImmGetContext(hwnd);
                if !himc.0.is_null() {
                    let cf = COMPOSITIONFORM {
                        dwStyle: CFS_POINT,
                        ptCurrentPos: pos,
                        ..Default::default()
                    };
                    let _ = ImmSetCompositionWindow(himc, &cf);
                    let _ = ImmReleaseContext(hwnd, himc);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                let mut shared = ctx.shared.borrow_mut();
                if let Some(picker) = shared.session.color_picker.as_mut() {
                    if !picker.eyedropper_active && picker.push_char(ch) {
                        shared.session.sync_color_picker_preview();
                        shared.invalidate_all();
                    }
                    return LRESULT(0);
                }
                if let Some(ed) = shared.session.size_editor.as_mut() {
                    if ed.push_char(ch) {
                        shared.invalidate_all();
                    }
                    return LRESULT(0);
                }
                if shared.session.canvas.push_text_char(ch) {
                    shared.invalidate_all();
                    return LRESULT(0);
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 == HOTKEY_ESC_OVERLAY as usize => {
            handle_key_down(ctx, VK_ESCAPE.0);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            handle_key_down(ctx, wparam.0 as u16);
            LRESULT(0)
        }
        WM_KEYUP if wparam.0 as u16 == VK_SHIFT.0 => {
            let mut shared = ctx.shared.borrow_mut();
            if shared.session.shift_down {
                shared.session.shift_down = false;
                if shared.session.canvas.is_drawing_polyline() {
                    let pt = shared.session.cursor;
                    shared.session.on_mouse_move(pt);
                    shared.invalidate_all();
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn execute_toolbar_action(shared: &mut SharedState, action: ToolbarAction) {
    match action {
        ToolbarAction::QrCopy => {
            if let Some(qr) = shared.session.current_qr() {
                if write_text_to_clipboard(&qr.text).is_ok() {
                    shared.session.qr_copied = true;
                }
            }
            shared.invalidate_all();
        }
        ToolbarAction::QrOpenUrl => {
            if let Some(qr) = shared.session.current_qr() {
                if qr.is_url && rustpin_ocr::is_safe_http_url(&qr.text) {
                    let _ = std::process::Command::new("explorer.exe")
                        .arg(&qr.text)
                        .spawn();
                    shared.finish(CaptureOutcome::Cancelled);
                    return;
                }
            }
            shared.invalidate_all();
        }
        other => {
            if let Some(outcome) = shared.session.trigger_toolbar(other) {
                shared.finish(outcome);
            } else {
                shared.invalidate_all();
            }
        }
    }
}

fn handle_key_down(ctx: &WindowCtx, vk: u16) {
    let ctrl_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
    let shift_down = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
    let mut shared = ctx.shared.borrow_mut();
    shared.session.shift_down = shift_down;

    // 调色板弹窗打开时优先拦截键盘输入（吸管模式仅放行 Esc 与 Shift 切换颜色格式）。
    if shared.session.color_picker.is_some() {
        if shared.session.is_color_picker_eyedropper() {
            if vk == VK_ESCAPE.0 {
                if let Some(picker) = shared.session.color_picker.as_mut() {
                    picker.eyedropper_active = false;
                }
                shared.invalidate_all();
            } else if vk == VK_SHIFT.0 {
                shared.session.toggle_color_format();
                shared.invalidate_all();
            }
            return;
        }
        match vk {
            x if x == VK_ESCAPE.0 => {
                let close_menu = shared
                    .session
                    .color_picker
                    .as_ref()
                    .is_some_and(|p| p.format_menu_open);
                if close_menu {
                    if let Some(picker) = shared.session.color_picker.as_mut() {
                        picker.format_menu_open = false;
                    }
                } else {
                    shared.session.cancel_color_picker();
                }
                shared.invalidate_all();
            }
            x if x == VK_RETURN.0 => {
                shared.session.confirm_color_picker();
                shared.invalidate_all();
            }
            x if x == VK_BACK.0 => {
                let changed = shared
                    .session
                    .color_picker
                    .as_mut()
                    .is_some_and(|p| p.backspace());
                if changed {
                    shared.session.sync_color_picker_preview();
                    shared.invalidate_all();
                }
            }
            x if x == b'A' as u16 && ctrl_down => {
                if let Some(picker) = shared.session.color_picker.as_mut() {
                    picker.select_all_focused();
                    shared.invalidate_all();
                }
            }
            x if x == b'V' as u16 && ctrl_down => {
                if let Ok(Some(ClipboardContent::Text(text))) = read_clipboard_content() {
                    let changed = shared
                        .session
                        .color_picker
                        .as_mut()
                        .is_some_and(|p| p.paste_text(&text));
                    if changed {
                        shared.session.sync_color_picker_preview();
                        shared.invalidate_all();
                    }
                }
            }
            _ => {}
        }
        return;
    }

    // 选区尺寸与坐标内联编辑条打开时优先拦截键盘输入（支持全选、左右/Home/End 光标与选区、Ctrl+C/V、Tab 切换、上下步进、Enter 确认、Esc 回滚）。
    if shared.session.size_editor.is_some() {
        match vk {
            x if x == VK_ESCAPE.0 => {
                shared.session.cancel_size_editor();
                shared.invalidate_all();
            }
            x if x == VK_RETURN.0 => {
                if shared.session.confirm_size_editor() {
                    shared.schedule_qr_scan();
                }
                shared.invalidate_all();
            }
            x if x == VK_TAB.0 => {
                shared.session.sync_size_editor_preview();
                if let Some(ed) = shared.session.size_editor.as_mut() {
                    ed.cycle_focus(shift_down);
                }
                shared.invalidate_all();
            }
            x if x == VK_BACK.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.backspace())
                {
                    shared.invalidate_all();
                }
            }
            x if x == VK_DELETE.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.delete())
                {
                    shared.invalidate_all();
                }
            }
            x if x == VK_LEFT.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.move_caret_left(shift_down))
                {
                    shared.invalidate_all();
                }
            }
            x if x == VK_RIGHT.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.move_caret_right(shift_down))
                {
                    shared.invalidate_all();
                }
            }
            x if x == VK_HOME.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.move_caret_home(shift_down))
                {
                    shared.invalidate_all();
                }
            }
            x if x == VK_END.0 => {
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.move_caret_end(shift_down))
                {
                    shared.invalidate_all();
                }
            }
            x if x == b'A' as u16 && ctrl_down => {
                if let Some(ed) = shared.session.size_editor.as_mut() {
                    ed.select_all();
                }
                shared.invalidate_all();
            }
            x if x == b'C' as u16 && ctrl_down => {
                if let Some(ed) = &shared.session.size_editor {
                    let text = ed.copy_text();
                    if !text.is_empty() {
                        let _ = write_text_to_clipboard(&text);
                    }
                }
            }
            x if x == b'V' as u16 && ctrl_down => {
                if let Ok(Some(ClipboardContent::Text(text))) = read_clipboard_content() {
                    if shared
                        .session
                        .size_editor
                        .as_mut()
                        .is_some_and(|e| e.paste_text(&text))
                    {
                        shared.session.sync_size_editor_preview();
                        shared.invalidate_all();
                    }
                }
            }
            x if x == VK_UP.0 => {
                let step = if shift_down { 10 } else { 1 };
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.step_focused(step))
                {
                    shared.session.sync_size_editor_preview();
                    shared.invalidate_all();
                }
            }
            x if x == VK_DOWN.0 => {
                let step = if shift_down { -10 } else { -1 };
                if shared
                    .session
                    .size_editor
                    .as_mut()
                    .is_some_and(|e| e.step_focused(step))
                {
                    shared.session.sync_size_editor_preview();
                    shared.invalidate_all();
                }
            }
            _ => {}
        }
        return;
    }

    // 正在输入文字时，屏蔽单键快捷键，Esc 仅结束本次文字输入。
    if shared.session.canvas.is_editing_text() {
        if vk == VK_ESCAPE.0 {
            shared.session.canvas.commit_text();
            shared.invalidate_all();
        }
        return;
    }

    // 正在连续绘制折线时：Enter 结束提交、Esc 取消草稿、Backspace 撤回上一个折点。
    if shared.session.canvas.is_drawing_polyline() {
        match vk {
            x if x == VK_ESCAPE.0 => {
                shared.session.canvas.cancel_polyline();
                shared.invalidate_all();
                return;
            }
            x if x == VK_RETURN.0 => {
                shared.session.canvas.commit_polyline();
                shared.invalidate_all();
                return;
            }
            x if x == VK_BACK.0 => {
                shared.session.canvas.pop_polyline_vertex();
                shared.invalidate_all();
                return;
            }
            x if x == VK_SHIFT.0 => {
                let pt = shared.session.cursor;
                shared.session.on_mouse_move(pt);
                shared.invalidate_all();
                return;
            }
            _ => {}
        }
    }

    if shared.pin_viewport.is_some() {
        let view = shared
            .session
            .selection
            .expect("pin viewport has a selection");
        let (page_x, page_y) = (view.width as i32 * 9 / 10, view.height as i32 * 9 / 10);
        let (dx, dy) = match vk {
            x if x == VK_PRIOR.0 => {
                if shift_down {
                    (-page_x, 0)
                } else {
                    (0, -page_y)
                }
            }
            x if x == VK_NEXT.0 => {
                if shift_down {
                    (page_x, 0)
                } else {
                    (0, page_y)
                }
            }
            x if x == VK_HOME.0 => (i32::MIN, i32::MIN),
            x if x == VK_END.0 => (i32::MAX, i32::MAX),
            _ => (0, 0),
        };
        if dx != 0 || dy != 0 {
            shared.scroll_pin_view(dx, dy);
            return;
        }
    }

    match vk {
        x if x == VK_ESCAPE.0 => {
            if shared.session.toolbar_menu != ToolbarMenu::None {
                shared.session.toolbar_menu = ToolbarMenu::None;
                shared.invalidate_all();
            } else {
                shared.finish(CaptureOutcome::Cancelled);
            }
        }
        x if x == b'2' as u16 && shift_down && !ctrl_down && shared.session.selection.is_some() => {
            shared.session.select_arrow_group_tool(ToolKind::Polyline);
            shared.invalidate_all();
        }
        x if x == b'3' as u16 && shift_down && !ctrl_down && shared.session.selection.is_some() => {
            shared.session.select_arrow_group_tool(ToolKind::Arrow);
            shared.invalidate_all();
        }
        x if x == b'8' as u16 && shift_down && !ctrl_down && shared.session.selection.is_some() => {
            shared.session.select_text_group_tool(ToolKind::Text);
            shared.invalidate_all();
        }
        x if x == VK_OEM_MINUS.0
            && shift_down
            && !ctrl_down
            && shared.session.selection.is_some() =>
        {
            shared.session.select_text_group_tool(ToolKind::Watermark);
            shared.invalidate_all();
        }
        x if x == VK_RETURN.0 => {
            if let Some(outcome) = shared.session.confirm_copy() {
                shared.finish(outcome);
            }
        }
        x if x == VK_F2.0 => {
            if let Some(outcome) = shared.session.confirm_pin() {
                shared.finish(outcome);
            }
        }
        x if x == b'O' as u16 && !ctrl_down => {
            if let Some(outcome) = shared.session.confirm_extract_text() {
                shared.finish(outcome);
            }
        }
        x if x == b'T' as u16 && !ctrl_down => {
            if let Some(outcome) = shared.session.confirm_translate() {
                shared.finish(outcome);
            }
        }
        x if x == b'L' as u16 && !ctrl_down => {
            if let Some(outcome) = shared.session.confirm_long_screenshot() {
                shared.finish(outcome);
            }
        }
        x if x == b'G' as u16 && !ctrl_down => {
            if let Some(outcome) = shared.session.confirm_record_screen() {
                shared.finish(outcome);
            }
        }
        x if x == VK_TAB.0 && !ctrl_down => {
            if shared.session.toggle_snap_mode() {
                shared.invalidate_all();
            }
        }
        x if x == b'Z' as u16 && ctrl_down => {
            if shared.session.canvas.undo() {
                shared.invalidate_all();
            }
        }
        x if x == b'Y' as u16 && ctrl_down => {
            if shared.session.canvas.redo() {
                shared.invalidate_all();
            }
        }
        x if x == VK_SHIFT.0 => {
            shared.session.toggle_color_format();
            shared.invalidate_all();
        }
        x if x == b'C' as u16 => {
            if ctrl_down {
                if let Some(outcome) = shared.session.confirm_copy() {
                    shared.finish(outcome);
                }
            } else if let Some(outcome) = shared.session.confirm_copy_color() {
                shared.finish(outcome);
            }
        }
        x if x == b'S' as u16 && ctrl_down => {
            if let Some(outcome) = shared.session.confirm_save() {
                shared.finish(outcome);
            }
        }
        x if x == b'A' as u16 && ctrl_down => {
            shared.session.select_all();
            if let Some(outcome) = shared.session.finish_quick_copy_if_ready() {
                shared.finish(outcome);
                return;
            }
            shared.schedule_qr_scan();
            shared.invalidate_all();
        }
        x if x == b'R' as u16 && !ctrl_down => {
            if shift_down {
                if let Some(outcome) = shared.session.repeat_last_selection() {
                    shared.finish(outcome);
                }
            } else if shared.session.restore_last_selection().is_some() {
                if let Some(outcome) = shared.session.finish_quick_copy_if_ready() {
                    shared.finish(outcome);
                    return;
                }
                shared.schedule_qr_scan();
                shared.invalidate_all();
            }
        }
        x if (x == VK_OEM_COMMA.0 || x == VK_OEM_PERIOD.0) && !ctrl_down => {
            shared.finish(CaptureOutcome::OpenHistory);
        }
        x if x == b'M' as u16 && !ctrl_down => {
            shared.session.toggle_ruler();
            shared.invalidate_all();
        }
        // WASD 逐像素微调光标位置，便于精准取色与对齐。
        x if x == b'W' as u16 && !ctrl_down => nudge_cursor(&mut shared, 0, -1),
        x if x == b'S' as u16 && !ctrl_down => nudge_cursor(&mut shared, 0, 1),
        x if x == b'A' as u16 && !ctrl_down => nudge_cursor(&mut shared, -1, 0),
        x if x == b'D' as u16 && !ctrl_down => nudge_cursor(&mut shared, 1, 0),
        x if x == VK_LEFT.0 => adjust_selection_by_key(&mut shared, -1, 0, ctrl_down, shift_down),
        x if x == VK_RIGHT.0 => adjust_selection_by_key(&mut shared, 1, 0, ctrl_down, shift_down),
        x if x == VK_UP.0 => adjust_selection_by_key(&mut shared, 0, -1, ctrl_down, shift_down),
        x if x == VK_DOWN.0 => adjust_selection_by_key(&mut shared, 0, 1, ctrl_down, shift_down),
        _ => {}
    }
}

fn nudge_cursor(shared: &mut SharedState, dx: i32, dy: i32) {
    let bounds = shared.session.desktop_bounds();
    let nx = (shared.session.cursor.x + dx).clamp(bounds.x, bounds.right() - 1);
    let ny = (shared.session.cursor.y + dy).clamp(bounds.y, bounds.bottom() - 1);
    let offset = shared.pin_view_offset();
    unsafe {
        let _ = SetCursorPos(nx - offset.x, ny - offset.y);
    }
    shared.session.on_mouse_move(PhysicalPoint::new(nx, ny));
    shared.invalidate_all();
}

fn adjust_selection_by_key(shared: &mut SharedState, dx: i32, dy: i32, fast: bool, resize: bool) {
    let step = if fast { 10 } else { 1 };
    if shared.session.selection.is_some() {
        if resize {
            shared.session.resize_by(dx * step, dy * step);
        } else {
            shared.session.nudge(dx * step, dy * step);
        }
        shared.schedule_qr_scan();
        shared.invalidate_all();
    } else {
        nudge_cursor(shared, dx * step, dy * step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustpin_core::Rgba;

    #[test]
    fn annotates_the_last_pixels_of_a_scrolled_pin_without_cropping() {
        let monitor = MonitorInfo {
            id: 0,
            name: String::new(),
            bounds: PhysicalRect::new(-320, 40, 320, 240),
            dpi: 96,
            is_primary: false,
        };
        let white = [255; 4];
        let marker = [17, 25, 29, 255];
        let mut frame = CapturedFrame {
            bounds: PhysicalRect::new(0, 0, 400, 900),
            bgra: white.repeat(400 * 900),
        };
        frame.bgra[400 * 900 * 4 - 4..].copy_from_slice(&marker);

        let viewport = PinViewport::new(frame, &monitor);
        let image_bounds = viewport.frame.bounds;
        let screen_rect = viewport.screen_rect;
        let mut session = CaptureSession::new(
            CapturedFrame {
                bounds: monitor.bounds,
                bgra: vec![0; 320 * 240 * 4],
            },
            vec![monitor],
            Vec::new(),
            PhysicalPoint::new(screen_rect.x + 10, screen_rect.y + 10),
        );
        session.pin_image_bounds = Some(image_bounds);
        session.selection = Some(screen_rect);
        viewport.copy_visible_pixels(&mut session.snapshot, screen_rect);
        let mut state = SharedState {
            controller: HWND::default(),
            session,
            pin_viewport: Some(viewport),
            windows: Vec::new(),
            self_invalidated: Vec::new(),
            force_full_blit: Vec::new(),
            render_epoch: 0,
            outcome: None,
            auto_translate: false,
            snap_cancel: Arc::new(AtomicBool::new(false)),
            pending_elements: Arc::new(Mutex::new(None)),
            qr_epoch: 0,
            pending_qr: Arc::new(Mutex::new(None)),
        };

        let start = state.session.cursor;
        state.session.canvas.toggle_tool(ToolKind::Pen);
        state.session.canvas.set_color(Rgba::new(255, 0, 0, 255));
        state.session.on_left_down(start);
        state
            .session
            .on_left_up(PhysicalPoint::new(start.x + 16, start.y));

        state.scroll_pin_view(i32::MAX, i32::MAX);
        let view = state.session.selection.unwrap();
        assert_eq!(view.right(), image_bounds.right());
        assert_eq!(view.bottom(), image_bounds.bottom());
        assert_eq!(
            state
                .session
                .snapshot
                .pixel_at_global(PhysicalPoint::new(view.right() - 1, view.bottom() - 1)),
            Some(Rgba::from_bgra(marker))
        );
        let end = PhysicalPoint::new(view.right() - 32, view.bottom() - 8);
        state.session.on_left_down(end);
        state
            .session
            .on_left_up(PhysicalPoint::new(end.x + 16, end.y));
        assert!(
            matches!(state.session.confirm_copy(), Some(CaptureOutcome::CopyImage(rect)) if rect == image_bounds)
        );

        let mut exported = state.pin_viewport.take().unwrap().frame;
        state.session.canvas.composite_onto_frame(&mut exported);
        assert_eq!(exported.bounds, image_bounds);
        for point in [start, end] {
            let color = exported
                .pixel_at_global(PhysicalPoint::new(point.x + 8, point.y))
                .unwrap();
            assert!(color.g < 200, "missing pen stroke at {point:?}");
        }
        assert_eq!(exported.bgra[exported.bgra.len() - 4..], marker);
    }
}
