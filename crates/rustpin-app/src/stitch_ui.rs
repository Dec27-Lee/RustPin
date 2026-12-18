use std::cell::RefCell;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustpin_capture::gdi::capture_gdi;
use rustpin_core::{CapturedFrame, PhysicalPoint, PhysicalRect};
use rustpin_platform::{save_png_with_dialog, write_image_to_clipboard, PlatformError};
use rustpin_stitch::{ScrollStitcher, StitchDirection, StitchUpdate};
use tracing::{error, info, warn};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, HDC, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_WHEEL, MOUSEINPUT,
    VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetSystemMetrics, GetWindowRect,
    KillTimer, PostMessageW, RegisterClassW, SetCursorPos, SetTimer, SetWindowPos, ShowWindow,
    WindowFromPoint, CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN,
    SWP_NOACTIVATE, SW_HIDE, SW_SHOWNOACTIVATE, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOVE, WM_PAINT, WM_SETCURSOR,
    WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WS_VISIBLE,
};

use crate::floating_ui::{
    apply_cursor, apply_rounded_window_region, begin_window_drag, blit_surface_with_texts,
    compute_floating_bar_pos, compute_popover_placement, draw_toolbar_button_bg,
    draw_toolbar_divider, draw_toolbar_shell, exclude_window_from_capture, mouse_point,
    render_popover_menu_layered, toolbar_icon_color, track_mouse_leave, window_scale_factor,
    CursorKind, FloatingTooltip, GlobalEscGuard, HollowFrameWindow, PopoverMenuSpec,
    PopoverPlacement, WM_MOUSELEAVE,
};
use crate::icons::{
    draw_autoscroll_icon, draw_chevron_icon, draw_horizontal_resize_icon, draw_image_edit_icon,
    draw_vertical_resize_icon,
};
use crate::image_editor;
use crate::pin;
use crate::render::{draw_toolbar_icon, Surface};
use crate::session::ToolbarAction;
use crate::text::{FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    ToolbarTheme, ACCENT, SUCCESS_GREEN, TEXT_MUTED, TOOLBAR_ACTIVE, TOOLBAR_BORDER, TOOLBAR_HOVER,
    TOOLBAR_ICON,
};

const STITCH_BAR_CLASS: windows::core::PCWSTR = w!("RustPin.StitchBarWindow");
const STITCH_PREVIEW_CLASS: windows::core::PCWSTR = w!("RustPin.StitchPreviewWindow");
const STITCH_POPUP_CLASS: windows::core::PCWSTR = w!("RustPin.StitchPopupWindow");

const DIRECTION_OPTIONS: [StitchDirection; 2] =
    [StitchDirection::Vertical, StitchDirection::Horizontal];
const DIRECTION_MENU_ITEMS: [&str; 2] = ["纵向（向下）", "横向（向右）"];
const DIRECTION_POPUP_WIDTH_BASE: f32 = 136.0;

const TIMER_CAPTURE: usize = 1;
const TIMER_ANIM: usize = 2;
const HOTKEY_ESC_STITCH: i32 = 0x5101;
const CAPTURE_TICK_MS: u32 = 80;
const ANIM_TICK_MS: u32 = 50;
const AUTO_SCROLL_TICK_MS: u64 = 16;
const AUTO_SCROLL_IDLE: Duration = Duration::from_millis(1400);
const AUTO_SCROLL_INITIAL_IDLE: Duration = Duration::from_millis(2800);
const SMOOTH_WHEEL_DELTA: i16 = 10;
const COARSE_FULL_DELTA: i16 = 120;
const COARSE_POST_DELAY: Duration = Duration::from_millis(550);
const SEND_INPUT_FALLBACK_DELAY: Duration = Duration::from_millis(1050);
/// `SYNCHRONIZE | TIMER_MODIFY_STATE`，满足高精度等待计时器设置与等待的最小权限。
const WAITABLE_TIMER_ACCESS: u32 = 0x0010_0002;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollStepMode {
    SmoothPost,
    CoarsePost,
    SendInputFallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollCommand {
    PostMessage(i16),
    SendInput(i16),
}

/// 独立 60Hz 三级自适应滚动步进状态机。
///
/// 仅在拼接引擎实际产生有效位移（`note_appended`）后才锁定档位，防止闪烁光标/时钟动画误锁微步档：
/// - 一档（0..550ms）：60Hz `PostMessageW` 微步滚动，全程不触碰光标，覆盖现代浏览器/VS Code/Electron；
/// - 二档（550..1050ms）：`PostMessageW` 标准 120 步长，兼容忽略小增量的传统 Win32 控件；
/// - 三档（>=1050ms 或消息投递失败）：自动升级至硬件级 `SendInput` 滚轮兜底，兼容 Win10 UWP、
///   资源管理器、微信/Qt、Firefox 或在滚轮处理中校验真实光标位置的窗口。
struct AutoScrollDriver {
    active: bool,
    started_at: Instant,
    locked_mode: Option<ScrollStepMode>,
    current_mode: ScrollStepMode,
    ticks: u32,
    post_failures: u32,
}

impl AutoScrollDriver {
    fn new(now: Instant) -> Self {
        Self {
            active: false,
            started_at: now,
            locked_mode: None,
            current_mode: ScrollStepMode::SmoothPost,
            ticks: 0,
            post_failures: 0,
        }
    }

    fn start(&mut self, now: Instant) {
        self.active = true;
        self.started_at = now;
        self.locked_mode = None;
        self.current_mode = ScrollStepMode::SmoothPost;
        self.ticks = 0;
        self.post_failures = 0;
    }

    fn note_appended(&mut self) {
        if self.active && self.locked_mode.is_none() {
            self.locked_mode = Some(self.current_mode);
        }
    }

    fn note_post_failed(&mut self) {
        if self.active && self.locked_mode.is_none() {
            self.post_failures = self.post_failures.saturating_add(1);
        }
    }

    fn next_wheel_step(&mut self, now: Instant) -> Option<ScrollCommand> {
        if !self.active {
            return None;
        }
        self.ticks = self.ticks.saturating_add(1);
        let mode = if let Some(locked) = self.locked_mode {
            locked
        } else if self.post_failures >= 3 {
            ScrollStepMode::SendInputFallback
        } else {
            let elapsed = now.saturating_duration_since(self.started_at);
            if elapsed < COARSE_POST_DELAY {
                ScrollStepMode::SmoothPost
            } else if elapsed < SEND_INPUT_FALLBACK_DELAY {
                ScrollStepMode::CoarsePost
            } else {
                ScrollStepMode::SendInputFallback
            }
        };
        self.current_mode = mode;

        match mode {
            ScrollStepMode::SmoothPost => Some(ScrollCommand::PostMessage(match self.ticks {
                1 => 6,
                2 => 8,
                _ => SMOOTH_WHEEL_DELTA,
            })),
            ScrollStepMode::CoarsePost => self
                .ticks
                .is_multiple_of(8)
                .then_some(ScrollCommand::PostMessage(COARSE_FULL_DELTA)),
            ScrollStepMode::SendInputFallback => self
                .ticks
                .is_multiple_of(10)
                .then_some(ScrollCommand::SendInput(COARSE_FULL_DELTA)),
        }
    }
}

/// Windows 高精度等待计时器（RAII 句柄），避免默认 15.6ms 系统时钟粒度导致 60Hz 滚动节拍抖动。
struct HighResWaitTimer {
    handle: Option<HANDLE>,
}

impl HighResWaitTimer {
    fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                WAITABLE_TIMER_ACCESS,
            )
            .ok()
        };
        Self { handle }
    }

    fn sleep(&self, dur: Duration) {
        if dur.is_zero() {
            return;
        }
        if let Some(h) = self.handle {
            let ticks_100ns = -((dur.as_nanos() / 100) as i64).max(1_000);
            unsafe {
                if SetWaitableTimer(h, &ticks_100ns, 0, None, None, false).is_ok() {
                    let _ = WaitForSingleObject(h, INFINITE);
                    return;
                }
            }
        }
        std::thread::sleep(dur);
    }
}

impl Drop for HighResWaitTimer {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

struct AutoScrollShared {
    running: AtomicBool,
    appended_seen: AtomicBool,
}

#[derive(Clone, Copy)]
struct AutoScrollTarget {
    rect: PhysicalRect,
    direction: StitchDirection,
    excluded: [isize; 5],
}

/// 独立后台 60Hz 自动滚动控制器：完全脱离 UI 线程的抓屏与拼接耗时，保证首帧起即稳定推流并支持 Win10 兜底。
struct AutoScrollController {
    shared: Option<Arc<AutoScrollShared>>,
    last_progress: Instant,
    has_appended: bool,
}

impl AutoScrollController {
    fn new(now: Instant) -> Self {
        Self {
            shared: None,
            last_progress: now,
            has_appended: false,
        }
    }

    fn is_active(&self) -> bool {
        self.shared.is_some()
    }

    fn start(&mut self, target: AutoScrollTarget, now: Instant) {
        self.stop();
        let shared = Arc::new(AutoScrollShared {
            running: AtomicBool::new(true),
            appended_seen: AtomicBool::new(false),
        });
        self.shared = Some(Arc::clone(&shared));
        self.last_progress = now;
        self.has_appended = false;

        std::thread::spawn(move || {
            let timer = HighResWaitTimer::new();
            let mut driver = AutoScrollDriver::new(Instant::now());
            driver.start(Instant::now());
            let tick = Duration::from_millis(AUTO_SCROLL_TICK_MS);
            let mut next_deadline = Instant::now();

            while shared.running.load(Ordering::Acquire) {
                if shared.appended_seen.load(Ordering::Acquire) {
                    driver.note_appended();
                }
                let now = Instant::now();
                if let Some(cmd) = driver.next_wheel_step(now) {
                    if !shared.running.load(Ordering::Acquire) {
                        break;
                    }
                    match cmd {
                        ScrollCommand::PostMessage(delta) => {
                            if !post_smooth_wheel_scroll(
                                target.rect,
                                target.direction,
                                delta,
                                target.excluded,
                            ) {
                                driver.note_post_failed();
                            }
                        }
                        ScrollCommand::SendInput(delta) => {
                            send_input_wheel_scroll(target.rect, target.direction, delta, &timer);
                        }
                    }
                }

                next_deadline += tick;
                let after = Instant::now();
                if next_deadline <= after {
                    next_deadline = after;
                } else {
                    timer.sleep(next_deadline - after);
                }
            }
        });
    }

    fn stop(&mut self) {
        if let Some(shared) = self.shared.take() {
            shared.running.store(false, Ordering::Release);
        }
    }

    fn note_appended(&mut self, now: Instant) {
        self.last_progress = now;
        self.has_appended = true;
        if let Some(shared) = &self.shared {
            shared.appended_seen.store(true, Ordering::Release);
        }
    }

    fn is_idle_timeout(&self, now: Instant) -> bool {
        if !self.is_active() {
            return false;
        }
        let limit = if self.has_appended {
            AUTO_SCROLL_IDLE
        } else {
            AUTO_SCROLL_INITIAL_IDLE
        };
        now.saturating_duration_since(self.last_progress) >= limit
    }
}

impl Drop for AutoScrollController {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StitchBtn {
    Direction,
    AutoScroll,
    Annotate,
    Pin,
    Save,
    Cancel,
    Copy,
}

impl StitchBtn {
    const fn tooltip_parts(
        self,
        direction: StitchDirection,
        auto_scrolling: bool,
    ) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Direction => ("切换拼接方向", &[]),
            Self::AutoScroll => {
                if auto_scrolling {
                    ("停止滚动", &[])
                } else {
                    match direction {
                        StitchDirection::Vertical => ("自动向下滚动", &[]),
                        StitchDirection::Horizontal => ("自动向右滚动", &[]),
                    }
                }
            }
            Self::Annotate => ("编辑图片", &[]),
            Self::Pin => ("贴图", &[]),
            Self::Save => ("保存", &[]),
            Self::Cancel => ("取消", &["Esc"]),
            Self::Copy => ("复制", &[]),
        }
    }
}

#[derive(Clone, Copy)]
struct StitchBtnRect {
    kind: StitchBtn,
    rect: PhysicalRect,
}

struct StitchBarLayout {
    m: ToolbarTheme,
    width: i32,
    grip_rect: PhysicalRect,
    size_rect: PhysicalRect,
    arrow_cx: f32,
    divider_x: i32,
    dir_pill_rect: PhysicalRect,
    buttons: [StitchBtnRect; 6],
}

impl StitchBarLayout {
    fn compute(scale: f32) -> Self {
        let m = ToolbarTheme::for_scale(scale);
        let s = m.scale;
        let div_w = m.divider_w;
        let size_w = (114.0 * s).round() as i32;
        let arrow_w = (22.0 * s).round() as i32;
        let dir_w = (76.0 * s).round() as i32;
        let dir_h = (32.0 * s).round() as i32;
        let by = m.pad_y;

        let mut cx = m.pad_x;
        let grip_rect = PhysicalRect::new(cx, by, m.grip_w as u32, m.btn_size as u32);
        cx += m.grip_w + m.gap;

        let size_rect = PhysicalRect::new(cx, by, size_w as u32, m.btn_size as u32);
        cx += size_w;

        let arrow_cx = cx as f32 + arrow_w as f32 * 0.5;
        cx += arrow_w;

        let divider_x = cx + div_w / 2;
        cx += div_w;

        let dir_y = (m.bar_h - dir_h) / 2;
        let dir_pill_rect = PhysicalRect::new(cx, dir_y, dir_w as u32, dir_h as u32);
        cx += dir_w + (8.0 * s).round() as i32;

        let kinds = [
            StitchBtn::AutoScroll,
            StitchBtn::Annotate,
            StitchBtn::Pin,
            StitchBtn::Save,
            StitchBtn::Cancel,
            StitchBtn::Copy,
        ];
        let mut buttons = [StitchBtnRect {
            kind: StitchBtn::Copy,
            rect: PhysicalRect::default(),
        }; 6];
        for (i, kind) in kinds.into_iter().enumerate() {
            buttons[i] = StitchBtnRect {
                kind,
                rect: PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32),
            };
            cx += m.btn_size + m.gap;
        }
        let width = cx - m.gap + m.pad_x;

        Self {
            m,
            width,
            grip_rect,
            size_rect,
            arrow_cx,
            divider_x,
            dir_pill_rect,
            buttons,
        }
    }

    fn hit_button(&self, pt: PhysicalPoint) -> Option<StitchBtnRect> {
        if self.dir_pill_rect.contains(pt) {
            return Some(StitchBtnRect {
                kind: StitchBtn::Direction,
                rect: self.dir_pill_rect,
            });
        }
        self.buttons.iter().copied().find(|b| b.rect.contains(pt))
    }
}

struct PreviewMetrics {
    direction: StitchDirection,
    x: i32,
    y: i32,
    bottom_anchor: i32,
    width: i32,
    height: i32,
    max_width: i32,
    max_height: i32,
}

impl PreviewMetrics {
    fn compute(
        rect: PhysicalRect,
        direction: StitchDirection,
        scale: f32,
        bar_rect: PhysicalRect,
        screen_w: i32,
        screen_h: i32,
    ) -> Self {
        let gap = (10.0 * scale).round() as i32;
        match direction {
            StitchDirection::Vertical => {
                let width = (rect.width as f32 * 0.22)
                    .round()
                    .clamp(150.0 * scale, 220.0 * scale) as i32;

                // 优先停靠在选区左侧底齐，左侧空间不足时自动切到右侧
                let x = if rect.x - gap - width >= 8 {
                    rect.x - gap - width
                } else if rect.right() + gap + width + 8 <= screen_w {
                    rect.right() + gap
                } else if rect.x > screen_w - rect.right() {
                    8
                } else {
                    (screen_w - width - 8).max(8)
                };

                let bottom_anchor = rect.bottom().min(screen_h - 8);
                let max_height = (rect.height as i32)
                    .min((bottom_anchor - 8).max(120))
                    .max(120);

                let init_h =
                    ((rect.height as u64 * width as u64) / rect.width.max(1) as u64) as i32;
                let height = init_h.clamp((64.0 * scale).round() as i32, max_height);
                let y = (bottom_anchor - height).max(8);

                Self {
                    direction,
                    x,
                    y,
                    bottom_anchor,
                    width,
                    height,
                    max_width: width,
                    max_height,
                }
            }
            StitchDirection::Horizontal => {
                let height = (rect.height as f32 * 0.22)
                    .round()
                    .clamp(100.0 * scale, 150.0 * scale) as i32;
                let bar_above = bar_rect.y < rect.y;

                // 避开悬浮工具栏：默认停靠在选区正上方，空间不足或工具栏在上方时自动避让至下方
                let y = if !bar_above {
                    if rect.y - gap - height >= 8 {
                        rect.y - gap - height
                    } else if bar_rect.bottom() + gap + height + 8 <= screen_h {
                        bar_rect.bottom() + gap
                    } else {
                        8
                    }
                } else if rect.bottom() + gap + height + 8 <= screen_h {
                    rect.bottom() + gap
                } else if bar_rect.y - gap - height >= 8 {
                    bar_rect.y - gap - height
                } else {
                    (screen_h - height - 8).max(8)
                };

                let x = rect.x.clamp(8, (screen_w - 120 - 8).max(8));
                let max_width = (rect.width as i32)
                    .min((screen_w - x - 8).max(120))
                    .max(120);
                let init_w =
                    ((rect.width as u64 * height as u64) / rect.height.max(1) as u64) as i32;
                let width = init_w.clamp((80.0 * scale).round() as i32, max_width);

                Self {
                    direction,
                    x,
                    y,
                    bottom_anchor: y + height,
                    width,
                    height,
                    max_width,
                    max_height: height,
                }
            }
        }
    }

    fn desired_rect(&self, total_w: u32, total_h: u32, scale: f32) -> (i32, i32, i32, i32) {
        match self.direction {
            StitchDirection::Vertical => {
                let scaled_h =
                    ((total_h as u64 * self.width as u64) / total_w.max(1) as u64) as i32;
                let height = scaled_h.clamp((64.0 * scale).round() as i32, self.max_height);
                let top_y = (self.bottom_anchor - height).max(8);
                (self.x, top_y, self.width, height)
            }
            StitchDirection::Horizontal => {
                let scaled_w =
                    ((total_w as u64 * self.height as u64) / total_h.max(1) as u64) as i32;
                let width = scaled_w.clamp((80.0 * scale).round() as i32, self.max_width);
                (self.x, self.y, width, self.height)
            }
        }
    }

    fn max_buffer_bytes(&self) -> usize {
        (self.max_width.max(1) as usize) * (self.max_height.max(1) as usize) * 4
    }
}

struct StitchSessionState {
    rect: PhysicalRect,
    frame: HollowFrameWindow,
    bar_hwnd: HWND,
    preview_hwnd: HWND,
    popup_hwnd: HWND,
    tooltip: FloatingTooltip,
    esc_guard: GlobalEscGuard,
    layout: StitchBarLayout,
    preview: PreviewMetrics,
    fonts: FontSet,
    bgra: Vec<u8>,
    preview_bgra: Vec<u8>,
    direction: StitchDirection,
    stitcher: ScrollStitcher,
    auto_scroll: AutoScrollController,
    capture_err_logged: bool,
    scroll_anim_phase: f32,
    hovered: Option<StitchBtn>,
    hovering_grip: bool,
    dragging_bar: bool,
    tracking_mouse: bool,
    popup_open: bool,
    popup_placement: Option<PopoverPlacement>,
    popup_hovered: Option<usize>,
    tracking_popup: bool,
}

thread_local! {
    static ACTIVE_STITCH: RefCell<Option<StitchSessionState>> = const { RefCell::new(None) };
}

/// 当前是否存在正在运行的长截图会话。
pub fn is_active() -> bool {
    ACTIVE_STITCH.with(|slot| slot.borrow().is_some())
}

/// 启动长截图悬浮框、侧边实时缩略图预览窗与自绘白底圆角工具栏
pub fn spawn_stitch_session(rect: PhysicalRect) -> Result<(), PlatformError> {
    close_active_stitch();

    // 等待 DWM 完成上一帧合成，确保刚关闭的全屏截图蒙层已从桌面表面移除，避免首帧误抓暗色蒙层残影。
    unsafe {
        let _ = DwmFlush();
        let _ = DwmFlush();
    }

    let first_frame = capture_gdi(rect).map_err(|_| windows::core::Error::from_win32())?;
    let direction = StitchDirection::Vertical;
    let stitcher = ScrollStitcher::with_direction(&first_frame, direction);

    let frame = HollowFrameWindow::new(rect, ACCENT)?;
    let scale = window_scale_factor(frame.hwnd());
    let layout = StitchBarLayout::compute(scale);
    let (bar_x, bar_y) = compute_floating_bar_pos(rect, layout.width, layout.m.bar_h, scale);
    let bar_rect = PhysicalRect::new(bar_x, bar_y, layout.width as u32, layout.m.bar_h as u32);

    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let preview = PreviewMetrics::compute(rect, direction, scale, bar_rect, screen_w, screen_h);

    let hinstance = unsafe { GetModuleHandleW(None)? };
    let bar_wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(bar_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: STITCH_BAR_CLASS,
        ..Default::default()
    };
    let preview_wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(preview_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: STITCH_PREVIEW_CLASS,
        ..Default::default()
    };
    let popup_wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(popup_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: STITCH_POPUP_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&bar_wc);
        RegisterClassW(&preview_wc);
        RegisterClassW(&popup_wc);
    }

    let bar_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            STITCH_BAR_CLASS,
            w!("RustPin 长截图"),
            WS_POPUP | WS_VISIBLE,
            bar_x,
            bar_y,
            layout.width,
            layout.m.bar_h,
            None,
            None,
            hinstance,
            None,
        )?
    };
    apply_rounded_window_region(
        bar_hwnd,
        layout.width,
        layout.m.bar_h,
        layout.m.bar_radius.round() as i32,
    );

    let preview_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            STITCH_PREVIEW_CLASS,
            w!(""),
            WS_POPUP | WS_VISIBLE,
            preview.x,
            preview.y,
            preview.width,
            preview.height,
            None,
            None,
            hinstance,
            None,
        )?
    };

    let popup_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            STITCH_POPUP_CLASS,
            w!(""),
            WS_POPUP,
            bar_x,
            bar_y,
            1,
            1,
            None,
            None,
            hinstance,
            None,
        )?
    };

    let esc_guard = GlobalEscGuard::register(bar_hwnd, HOTKEY_ESC_STITCH);
    let tooltip = FloatingTooltip::new(scale)?;
    // 仅排除悬浮控制窗（HollowFrameWindow 已通过镂空 HRGN 严格位于选区外，避免 Win10 抓屏异常）；
    // exclude_window_from_capture 内部会检测 Win10 2004+，旧版系统自动跳过以防黑块。
    for aux_hwnd in [bar_hwnd, preview_hwnd, popup_hwnd, tooltip.hwnd()] {
        exclude_window_from_capture(aux_hwnd);
    }
    let bgra = vec![0u8; (layout.width as usize) * (layout.m.bar_h as usize) * 4];
    let preview_bgra = vec![0u8; preview.max_buffer_bytes()];
    let fonts = FontSet::new(scale);

    ACTIVE_STITCH.with(|slot| {
        *slot.borrow_mut() = Some(StitchSessionState {
            rect,
            frame,
            bar_hwnd,
            preview_hwnd,
            popup_hwnd,
            tooltip,
            esc_guard,
            layout,
            preview,
            fonts,
            bgra,
            preview_bgra,
            direction,
            stitcher,
            auto_scroll: AutoScrollController::new(Instant::now()),
            capture_err_logged: false,
            scroll_anim_phase: 0.0,
            hovered: None,
            hovering_grip: false,
            dragging_bar: false,
            tracking_mouse: false,
            popup_open: false,
            popup_placement: None,
            popup_hovered: None,
            tracking_popup: false,
        });
    });

    unsafe {
        SetTimer(bar_hwnd, TIMER_CAPTURE, CAPTURE_TICK_MS, None);
        let _ = InvalidateRect(bar_hwnd, None, false);
        let _ = InvalidateRect(preview_hwnd, None, false);
    }

    info!(
        width = rect.width,
        height = rect.height,
        "started long screenshot session"
    );
    Ok(())
}

fn close_active_stitch() {
    let old = ACTIVE_STITCH.with(|slot| slot.borrow_mut().take());
    if let Some(mut state) = old {
        state.auto_scroll.stop();
        unsafe {
            let _ = KillTimer(state.bar_hwnd, TIMER_CAPTURE);
            let _ = KillTimer(state.bar_hwnd, TIMER_ANIM);
            let _ = DestroyWindow(state.popup_hwnd);
            let _ = DestroyWindow(state.preview_hwnd);
            let _ = DestroyWindow(state.bar_hwnd);
        }
        crate::memory::reclaim_after_transient_close();
    }
}

fn direction_index(direction: StitchDirection) -> usize {
    match direction {
        StitchDirection::Vertical => 0,
        StitchDirection::Horizontal => 1,
    }
}

fn render_direction_popup(state: &StitchSessionState) {
    let Some(placement) = state.popup_placement.as_ref() else {
        return;
    };
    let spec = PopoverMenuSpec {
        title: "拼接方向",
        items: &DIRECTION_MENU_ITEMS,
        selected: direction_index(state.direction),
        hovered: state.popup_hovered,
    };
    render_popover_menu_layered(
        state.popup_hwnd,
        placement,
        &spec,
        &state.fonts,
        state.layout.m.scale,
    );
}

fn update_direction_popup_placement(state: &mut StitchSessionState) -> bool {
    if !state.popup_open {
        state.popup_placement = None;
        return false;
    }
    let scale = state.layout.m.scale;
    let card_w = (DIRECTION_POPUP_WIDTH_BASE * scale).round() as i32;
    state.popup_placement = compute_popover_placement(
        state.bar_hwnd,
        state.layout.dir_pill_rect,
        card_w,
        DIRECTION_MENU_ITEMS.len(),
        scale,
    );
    state.popup_placement.is_some()
}

fn set_popup_open(state: &mut StitchSessionState, open: bool) {
    if state.popup_open == open {
        return;
    }
    state.popup_open = open;
    state.popup_hovered = None;
    if open {
        state.tooltip.hide();
        if update_direction_popup_placement(state) {
            render_direction_popup(state);
            unsafe {
                let _ = ShowWindow(state.popup_hwnd, SW_SHOWNOACTIVATE);
            }
        }
    } else {
        state.popup_placement = None;
        unsafe {
            let _ = ShowWindow(state.popup_hwnd, SW_HIDE);
        }
    }
    unsafe {
        let _ = InvalidateRect(state.bar_hwnd, None, false);
    }
}

fn switch_stitch_direction(state: &mut StitchSessionState, new_dir: StitchDirection) {
    set_popup_open(state, false);
    if new_dir == state.direction {
        return;
    }

    if state.auto_scroll.is_active() {
        state.auto_scroll.stop();
        unsafe {
            let _ = KillTimer(state.bar_hwnd, TIMER_ANIM);
        }
    }
    state.scroll_anim_phase = 0.0;
    state.direction = new_dir;

    if let Ok(fresh) = capture_gdi(state.rect) {
        state.stitcher = ScrollStitcher::with_direction(&fresh, new_dir);
    }

    let mut bar_rc = RECT::default();
    let bar_rect = unsafe {
        if GetWindowRect(state.bar_hwnd, &mut bar_rc).is_ok() {
            PhysicalRect::new(
                bar_rc.left,
                bar_rc.top,
                (bar_rc.right - bar_rc.left).max(1) as u32,
                (bar_rc.bottom - bar_rc.top).max(1) as u32,
            )
        } else {
            PhysicalRect::new(
                state.rect.x,
                state.rect.bottom(),
                state.layout.width as u32,
                state.layout.m.bar_h as u32,
            )
        }
    };
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    state.preview = PreviewMetrics::compute(
        state.rect,
        new_dir,
        state.layout.m.scale,
        bar_rect,
        screen_w,
        screen_h,
    );
    let min_bytes = state.preview.max_buffer_bytes();
    if state.preview_bgra.len() < min_bytes {
        state.preview_bgra.resize(min_bytes, 0);
    }

    unsafe {
        let _ = SetWindowPos(
            state.preview_hwnd,
            HWND_TOPMOST,
            state.preview.x,
            state.preview.y,
            state.preview.width,
            state.preview.height,
            SWP_NOACTIVATE,
        );
        let _ = InvalidateRect(state.bar_hwnd, None, false);
        let _ = InvalidateRect(state.preview_hwnd, None, false);
    }
    info!(
        direction = new_dir.label(),
        "switched long screenshot direction"
    );
}

fn export_snapshot() -> Option<CapturedFrame> {
    ACTIVE_STITCH.with(|slot| slot.borrow().as_ref().map(|s| s.stitcher.snapshot()))
}

/// 直接向选区中心下的目标窗口投递平滑滚轮消息（纵向 `WM_MOUSEWHEEL` / 横向 `WM_MOUSEHWHEEL`），
/// 全程不移动系统鼠标指针，彻底消除光标闪烁；返回是否成功投递至非本应用的目标窗口。
fn post_smooth_wheel_scroll(
    rect: PhysicalRect,
    direction: StitchDirection,
    step_magnitude: i16,
    excluded_hwnds: [isize; 5],
) -> bool {
    let cx = rect.x + rect.width as i32 / 2;
    let cy = rect.y + rect.height as i32 / 2;
    unsafe {
        let target = WindowFromPoint(POINT { x: cx, y: cy });
        let raw = target.0 as isize;
        if target.0.is_null() || excluded_hwnds.contains(&raw) {
            return false;
        }
        let mag = step_magnitude.abs().max(1);
        let (msg, delta): (u32, i16) = match direction {
            StitchDirection::Vertical => (WM_MOUSEWHEEL, -mag),
            StitchDirection::Horizontal => (WM_MOUSEHWHEEL, mag),
        };
        let wparam = WPARAM(((delta as u16) as usize) << 16);
        let lparam = LPARAM((((cy as u16) as isize) << 16) | ((cx as u16) as isize));
        PostMessageW(target, msg, wparam, lparam).is_ok()
    }
}

/// 硬件级 `SendInput` 滚轮兜底：用于 Win10 UWP、资源管理器、微信/Qt、Firefox 等忽略 `PostMessageW` 的窗口。
///
/// 若当前光标位于选区之外（例如停在“停止滚动”按钮上），仅在发送滚轮的 15ms 内短暂移至选区中心再自动归位，
/// 既保证 `win32k` 将真实滚轮事件路由到选区下窗口，又不影响用户随时点击停止。
fn send_input_wheel_scroll(
    rect: PhysicalRect,
    direction: StitchDirection,
    step_magnitude: i16,
    timer: &HighResWaitTimer,
) {
    let cx = rect.x + rect.width as i32 / 2;
    let cy = rect.y + rect.height as i32 / 2;
    let mag = step_magnitude.abs().max(1);
    let (flag, delta): (_, i32) = match direction {
        StitchDirection::Vertical => (MOUSEEVENTF_WHEEL, -(mag as i32)),
        StitchDirection::Horizontal => (MOUSEEVENTF_HWHEEL, mag as i32),
    };

    unsafe {
        let mut saved = POINT::default();
        let has_saved = GetCursorPos(&mut saved).is_ok();
        let already_inside = has_saved
            && saved.x >= rect.x + 4
            && saved.x < rect.right() - 4
            && saved.y >= rect.y + 4
            && saved.y < rect.bottom() - 4;
        let moved = if !already_inside {
            SetCursorPos(cx, cy).is_ok()
        } else {
            false
        };

        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: delta as u32,
                    dwFlags: flag,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let _ = SendInput(&[input], size_of::<INPUT>() as i32);

        if moved && has_saved {
            timer.sleep(Duration::from_millis(15));
            let mut after = POINT::default();
            if GetCursorPos(&mut after).is_ok()
                && (after.x - cx).abs() <= 4
                && (after.y - cy).abs() <= 4
            {
                let _ = SetCursorPos(saved.x, saved.y);
            }
        }
    }
}

fn sync_preview_window(state: &mut StitchSessionState) {
    let (nx, ny, nw, nh) = state.preview.desired_rect(
        state.stitcher.total_width(),
        state.stitcher.total_height(),
        state.layout.m.scale,
    );
    if nx != state.preview.x
        || ny != state.preview.y
        || nw != state.preview.width
        || nh != state.preview.height
    {
        state.preview.x = nx;
        state.preview.y = ny;
        state.preview.width = nw;
        state.preview.height = nh;
        unsafe {
            let _ = SetWindowPos(
                state.preview_hwnd,
                HWND_TOPMOST,
                nx,
                ny,
                nw,
                nh,
                SWP_NOACTIVATE,
            );
        }
    }
    unsafe {
        let _ = InvalidateRect(state.preview_hwnd, None, false);
    }
}

fn render_preview_window(state: &mut StitchSessionState, hdc: HDC) {
    let w = state.preview.width;
    let h = state.preview.height;
    let border = (2.0 * state.layout.m.scale).round().max(2.0) as i32;

    let total_w = state.stitcher.total_width().max(1) as usize;
    let total_h = state.stitcher.total_height().max(1) as usize;
    let frame_w = state.stitcher.frame_width().max(1) as usize;
    let frame_h = state.stitcher.frame_height().max(1) as usize;

    let (src_axis_start, src_axis_len) = match state.direction {
        StitchDirection::Vertical => {
            let visible_src_h = ((h as u64 * total_w as u64) / w.max(1) as u64).max(1) as usize;
            if total_h <= visible_src_h {
                (0, total_h)
            } else {
                (total_h - visible_src_h, visible_src_h)
            }
        }
        StitchDirection::Horizontal => {
            let visible_src_w = ((w as u64 * total_h as u64) / h.max(1) as u64).max(1) as usize;
            if total_w <= visible_src_w {
                (0, total_w)
            } else {
                (total_w - visible_src_w, visible_src_w)
            }
        }
    };

    let byte_len = (w as usize) * (h as usize) * 4;
    if state.preview_bgra.len() < byte_len {
        state.preview_bgra.resize(byte_len, 0);
    }
    let slice = &mut state.preview_bgra[..byte_len];

    // 铺满纯画面缩略图（无标题栏、无白边）
    state.stitcher.render_preview_into(
        slice,
        w as usize,
        0,
        0,
        w as usize,
        h as usize,
        src_axis_start,
        src_axis_len,
    );

    {
        let mut surface = Surface::new(w as usize, h as usize, slice);
        // 外围主题色边框（已拼接区域）
        surface.fill_rect(0, 0, w, border, ACCENT);
        surface.fill_rect(0, h - border, w, border, ACCENT);
        surface.fill_rect(0, 0, border, h, ACCENT);
        surface.fill_rect(w - border, 0, border, h, ACCENT);

        // 当前可视采集区绿色高亮框（纵向位于底部，横向位于右侧）
        match state.direction {
            StitchDirection::Vertical => {
                let cur_h = ((frame_h as u64 * h as u64) / src_axis_len.max(1) as u64)
                    .clamp(border as u64 * 4, h as u64) as i32;
                let cur_y = (h - cur_h).max(0);
                surface.fill_rect(0, cur_y, w, border, SUCCESS_GREEN);
                surface.fill_rect(0, h - border, w, border, SUCCESS_GREEN);
                surface.fill_rect(0, cur_y, border, cur_h, SUCCESS_GREEN);
                surface.fill_rect(w - border, cur_y, border, cur_h, SUCCESS_GREEN);
            }
            StitchDirection::Horizontal => {
                let cur_w = ((frame_w as u64 * w as u64) / src_axis_len.max(1) as u64)
                    .clamp(border as u64 * 4, w as u64) as i32;
                let cur_x = (w - cur_w).max(0);
                surface.fill_rect(cur_x, 0, cur_w, border, SUCCESS_GREEN);
                surface.fill_rect(cur_x, h - border, cur_w, border, SUCCESS_GREEN);
                surface.fill_rect(cur_x, 0, border, h, SUCCESS_GREEN);
                surface.fill_rect(w - border, 0, border, h, SUCCESS_GREEN);
            }
        }
    }

    blit_surface_with_texts(hdc, w, h, slice, &state.fonts, &[]);
}

fn render_stitch_bar(state: &mut StitchSessionState, hdc: HDC) {
    let m = state.layout.m;
    let w = state.layout.width;
    let h = m.bar_h;
    let s = m.scale;
    let horizontal = state.direction == StitchDirection::Horizontal;

    let mut texts = Vec::with_capacity(4);
    {
        let mut surface = Surface::new(w as usize, h as usize, &mut state.bgra);
        draw_toolbar_shell(&mut surface, w, h, state.layout.grip_rect, m);

        let cy = h as f32 * 0.5;
        let size_text = format!(
            "{} x {}",
            state.stitcher.total_width(),
            state.stitcher.total_height()
        );
        texts.push(TextRun {
            x: state.layout.size_rect.x,
            y: state.layout.size_rect.y,
            width: state.layout.size_rect.width as i32,
            height: state.layout.size_rect.height as i32,
            text: size_text,
            style: TextStyle::UiValue,
            align: TextAlign::Center,
            color: TEXT_MUTED,
        });

        let ax = state.layout.arrow_cx;
        if horizontal {
            draw_horizontal_resize_icon(&mut surface, ax, cy, s, TOOLBAR_ICON);
        } else {
            draw_vertical_resize_icon(&mut surface, ax, cy, s, TOOLBAR_ICON);
        }

        draw_toolbar_divider(&mut surface, state.layout.divider_x, h, s);

        let pill = state.layout.dir_pill_rect;
        let pill_r = pill.height as f32 * 0.5;
        let dir_active = state.popup_open;
        let dir_hovered = state.hovered == Some(StitchBtn::Direction);
        if dir_active {
            surface.fill_rounded_rect(pill, pill_r, TOOLBAR_ACTIVE);
            surface.stroke_rounded_rect(pill, pill_r, 1.0, ACCENT);
        } else {
            surface.fill_rounded_rect(pill, pill_r, TOOLBAR_HOVER);
            if dir_hovered {
                surface.stroke_rounded_rect(pill, pill_r, 1.0, TOOLBAR_BORDER);
            }
        }
        let dir_fg = toolbar_icon_color(dir_active, false);
        texts.push(TextRun {
            x: pill.x + (6.0 * s).round() as i32,
            y: pill.y,
            width: (pill.width as i32 - (22.0 * s).round() as i32).max(24),
            height: pill.height as i32,
            text: state.direction.label().into(),
            style: TextStyle::UiSemibold,
            align: TextAlign::Center,
            color: dir_fg,
        });
        draw_chevron_icon(
            &mut surface,
            pill.right() as f32 - 12.0 * s,
            cy,
            s,
            dir_active,
            dir_fg,
        );

        for btn in state.layout.buttons {
            let active = btn.kind == StitchBtn::AutoScroll && state.auto_scroll.is_active();
            let hovered = state.hovered == Some(btn.kind);
            draw_toolbar_button_bg(&mut surface, btn.rect, active, hovered, false, m);
            let icon_color = toolbar_icon_color(active, false);
            let is = m.icon_scale;
            let bcx = btn.rect.x as f32 + btn.rect.width as f32 * 0.5;
            let bcy = btn.rect.y as f32 + btn.rect.height as f32 * 0.5;
            match btn.kind {
                StitchBtn::AutoScroll => {
                    draw_autoscroll_icon(
                        &mut surface,
                        bcx,
                        bcy,
                        is,
                        horizontal,
                        active.then_some(state.scroll_anim_phase),
                        icon_color,
                    );
                }
                StitchBtn::Annotate => draw_image_edit_icon(&mut surface, bcx, bcy, is, icon_color),
                StitchBtn::Pin => {
                    draw_toolbar_icon(&mut surface, ToolbarAction::Pin, bcx, bcy, is, icon_color)
                }
                StitchBtn::Save => {
                    draw_toolbar_icon(&mut surface, ToolbarAction::Save, bcx, bcy, is, icon_color)
                }
                StitchBtn::Cancel => draw_toolbar_icon(
                    &mut surface,
                    ToolbarAction::Cancel,
                    bcx,
                    bcy,
                    is,
                    icon_color,
                ),
                StitchBtn::Copy => {
                    draw_toolbar_icon(&mut surface, ToolbarAction::Copy, bcx, bcy, is, icon_color)
                }
                StitchBtn::Direction => {}
            }
        }
    }

    blit_surface_with_texts(hdc, w, h, &state.bgra, &state.fonts, &texts);
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            close_active_stitch();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            ACTIVE_STITCH.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if !state.tracking_popup {
                        track_mouse_leave(hwnd);
                        state.tracking_popup = true;
                    }
                    let next = state.popup_placement.as_ref().and_then(|p| p.hit_item(pt));
                    if next != state.popup_hovered {
                        state.popup_hovered = next;
                        render_direction_popup(state);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ACTIVE_STITCH.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tracking_popup = false;
                    if state.popup_hovered.take().is_some() {
                        render_direction_popup(state);
                    }
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let over = ACTIVE_STITCH.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|s| s.popup_hovered.is_some())
            });
            if apply_cursor(if over {
                CursorKind::Hand
            } else {
                CursorKind::Arrow
            }) {
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let pt = mouse_point(lparam);
            ACTIVE_STITCH.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if let Some(idx) = state.popup_placement.as_ref().and_then(|p| p.hit_item(pt)) {
                        if let Some(&dir) = DIRECTION_OPTIONS.get(idx) {
                            switch_stitch_direction(state, dir);
                        }
                    } else {
                        set_popup_open(state, false);
                    }
                }
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn preview_wnd_proc(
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
            ACTIVE_STITCH.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    render_preview_window(state, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn bar_wnd_proc(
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
            ACTIVE_STITCH.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    render_stitch_bar(state, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOVE => {
            ACTIVE_STITCH.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tooltip.hide();
                    if state.popup_open && update_direction_popup_placement(state) {
                        render_direction_popup(state);
                    }
                }
            });
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 == HOTKEY_ESC_STITCH as usize => {
            close_active_stitch();
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            close_active_stitch();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            ACTIVE_STITCH.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if !state.tracking_mouse {
                        track_mouse_leave(hwnd);
                        state.tracking_mouse = true;
                    }
                    let hit = state.layout.hit_button(pt);
                    let next = hit.map(|b| b.kind);
                    state.hovering_grip = state.layout.grip_rect.contains(pt);
                    if next != state.hovered {
                        state.hovered = next;
                        if let Some(btn) = hit {
                            if state.popup_open && btn.kind == StitchBtn::Direction {
                                state.tooltip.hide();
                            } else {
                                let (label, keys) = btn
                                    .kind
                                    .tooltip_parts(state.direction, state.auto_scroll.is_active());
                                state.tooltip.show_for_button_avoiding(
                                    hwnd,
                                    btn.rect,
                                    Some(state.rect),
                                    label,
                                    keys,
                                );
                            }
                        } else {
                            state.tooltip.hide();
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ACTIVE_STITCH.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tracking_mouse = false;
                    state.hovering_grip = false;
                    state.tooltip.hide();
                    if state.hovered.take().is_some() {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let kind = ACTIVE_STITCH.with(|slot| {
                slot.borrow().as_ref().map(|s| {
                    if s.hovered.is_some() {
                        CursorKind::Hand
                    } else if s.hovering_grip {
                        CursorKind::Move
                    } else {
                        CursorKind::Arrow
                    }
                })
            });
            if let Some(k) = kind {
                if apply_cursor(k) {
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let pt = mouse_point(lparam);
            let clicked = ACTIVE_STITCH.with(|slot| {
                let state = slot.borrow();
                let s = state.as_ref()?;
                if s.layout.grip_rect.contains(pt) {
                    return Some(Err(()));
                }
                s.layout.hit_button(pt).map(Ok)
            });

            match clicked {
                Some(Err(())) => {
                    ACTIVE_STITCH.with(|slot| {
                        if let Some(state) = slot.borrow_mut().as_mut() {
                            state.tooltip.hide();
                            set_popup_open(state, false);
                            state.dragging_bar = true;
                        }
                    });
                    begin_window_drag(hwnd);
                    ACTIVE_STITCH.with(|slot| {
                        if let Some(state) = slot.borrow_mut().as_mut() {
                            state.dragging_bar = false;
                        }
                    });
                }
                Some(Ok(btn)) if btn.kind == StitchBtn::Direction => {
                    ACTIVE_STITCH.with(|slot| {
                        if let Some(state) = slot.borrow_mut().as_mut() {
                            let next_open = !state.popup_open;
                            set_popup_open(state, next_open);
                        }
                    });
                }
                Some(Ok(btn)) if btn.kind == StitchBtn::AutoScroll => {
                    ACTIVE_STITCH.with(|slot| {
                        if let Some(state) = slot.borrow_mut().as_mut() {
                            set_popup_open(state, false);
                            state.scroll_anim_phase = 0.0;
                            if !state.auto_scroll.is_active() {
                                let target = AutoScrollTarget {
                                    rect: state.rect,
                                    direction: state.direction,
                                    excluded: [
                                        state.frame.hwnd().0 as isize,
                                        state.bar_hwnd.0 as isize,
                                        state.preview_hwnd.0 as isize,
                                        state.popup_hwnd.0 as isize,
                                        state.tooltip.hwnd().0 as isize,
                                    ],
                                };
                                state.auto_scroll.start(target, Instant::now());
                                SetTimer(state.bar_hwnd, TIMER_ANIM, ANIM_TICK_MS, None);
                                // 启动自动滚动后立即隐藏按钮气泡，避免“停止滚动”提示遮挡或侵入选区底部。
                                state.tooltip.hide();
                            } else {
                                state.auto_scroll.stop();
                                let _ = KillTimer(state.bar_hwnd, TIMER_ANIM);
                                let (label, keys) = btn
                                    .kind
                                    .tooltip_parts(state.direction, state.auto_scroll.is_active());
                                state.tooltip.show_for_button_avoiding(
                                    hwnd,
                                    btn.rect,
                                    Some(state.rect),
                                    label,
                                    keys,
                                );
                            }
                            let _ = InvalidateRect(state.bar_hwnd, None, false);
                        }
                    });
                }
                Some(Ok(btn)) if btn.kind == StitchBtn::Annotate => {
                    let frame = ACTIVE_STITCH.with(|slot| {
                        let slot = slot.borrow();
                        let state = slot.as_ref()?;
                        let mut frame = state.stitcher.snapshot();
                        frame.bounds.x = state.rect.x;
                        frame.bounds.y = state.rect.y;
                        Some(frame)
                    });
                    if let Some(frame) = frame {
                        close_active_stitch();
                        if let Err(err) = image_editor::open_image_editor(frame) {
                            error!("failed to open long screenshot image editor: {err}");
                        }
                    }
                }
                Some(Ok(btn)) if btn.kind == StitchBtn::Pin => {
                    if let Some(frame) = export_snapshot() {
                        close_active_stitch();
                        if let Err(err) = pin::spawn_pin_window(frame) {
                            error!("failed to pin stitched image: {err}");
                        }
                    }
                }
                Some(Ok(btn)) if btn.kind == StitchBtn::Save => {
                    if let Some(frame) = export_snapshot() {
                        close_active_stitch();
                        match save_png_with_dialog(HWND::default(), &frame) {
                            Ok(Some(path)) => info!(?path, "saved stitched PNG"),
                            Ok(None) => {}
                            Err(err) => error!("failed to save stitched PNG: {err}"),
                        }
                    }
                }
                Some(Ok(btn)) if btn.kind == StitchBtn::Copy => {
                    if let Some(frame) = export_snapshot() {
                        close_active_stitch();
                        if let Err(err) = write_image_to_clipboard(&frame) {
                            error!("failed to copy stitched image: {err}");
                        }
                    }
                }
                Some(Ok(btn)) if btn.kind == StitchBtn::Cancel => close_active_stitch(),
                _ => {
                    ACTIVE_STITCH.with(|slot| {
                        if let Some(state) = slot.borrow_mut().as_mut() {
                            set_popup_open(state, false);
                        }
                    });
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let timer_id = wparam.0;
            if timer_id == TIMER_CAPTURE {
                let mut should_close = false;
                ACTIVE_STITCH.with(|slot| {
                    if let Some(state) = slot.borrow_mut().as_mut() {
                        if state.esc_guard.poll_fallback_pressed() {
                            should_close = true;
                            return;
                        }
                        // 拖动工具栏期间暂停同步 GDI 抓屏与拼接，避免 80ms 定时抓屏阻塞拖拽消息循环导致掉帧。
                        if state.dragging_bar {
                            return;
                        }
                        match capture_gdi(state.rect) {
                            Ok(frame) => {
                                let now = Instant::now();
                                match state.stitcher.add_frame(&frame) {
                                    StitchUpdate::Appended { .. } => {
                                        state.auto_scroll.note_appended(now);
                                        let _ = InvalidateRect(state.bar_hwnd, None, false);
                                        sync_preview_window(state);
                                    }
                                    _ if state.auto_scroll.is_idle_timeout(now) => {
                                        state.auto_scroll.stop();
                                        let _ = KillTimer(state.bar_hwnd, TIMER_ANIM);
                                        let _ = InvalidateRect(state.bar_hwnd, None, false);
                                    }
                                    _ => {}
                                }
                            }
                            Err(err) => {
                                if !state.capture_err_logged {
                                    state.capture_err_logged = true;
                                    warn!("long screenshot capture_gdi failed: {err}");
                                }
                            }
                        }
                    }
                });
                if should_close {
                    close_active_stitch();
                }
            } else if timer_id == TIMER_ANIM {
                ACTIVE_STITCH.with(|slot| {
                    if let Some(state) = slot.borrow_mut().as_mut() {
                        if state.auto_scroll.is_active() {
                            state.scroll_anim_phase = (state.scroll_anim_phase + 0.08) % 1.0;
                            let _ = InvalidateRect(state.bar_hwnd, None, false);
                        }
                    }
                });
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_metrics_supports_vertical_and_horizontal_growth() {
        let rect = PhysicalRect::new(400, 300, 600, 400);
        let bar = PhysicalRect::new(450, 710, 460, 50);

        let v = PreviewMetrics::compute(rect, StitchDirection::Vertical, 1.0, bar, 1920, 1080);
        assert!(v.x + v.width <= rect.x);
        let (_, y1, w1, h1) = v.desired_rect(600, 400, 1.0);
        let (_, y2, w2, h2) = v.desired_rect(600, 1200, 1.0);
        assert_eq!(w1, w2);
        assert!(h2 > h1);
        assert!(y2 < y1);

        let h = PreviewMetrics::compute(rect, StitchDirection::Horizontal, 1.0, bar, 1920, 1080);
        assert!(h.y + h.height <= rect.y);
        let (hx1, hy1, hw1, hh1) = h.desired_rect(600, 400, 1.0);
        let (hx2, hy2, hw2, hh2) = h.desired_rect(1800, 400, 1.0);
        assert_eq!(hx1, hx2);
        assert_eq!(hy1, hy2);
        assert_eq!(hh1, hh2);
        assert!(hw2 > hw1);
        assert!(hw2 <= h.max_width);
    }

    #[test]
    fn auto_scroll_driver_locks_smooth_mode_and_falls_back_to_send_input() {
        let t0 = Instant::now();
        let mut drv = AutoScrollDriver::new(t0);
        drv.start(t0);

        // 起步 2 帧柔和斜坡后立即进入 60Hz 均匀微步模式
        assert_eq!(drv.next_wheel_step(t0), Some(ScrollCommand::PostMessage(6)));
        assert_eq!(
            drv.next_wheel_step(t0 + Duration::from_millis(16)),
            Some(ScrollCommand::PostMessage(8))
        );
        assert_eq!(
            drv.next_wheel_step(t0 + Duration::from_millis(32)),
            Some(ScrollCommand::PostMessage(SMOOTH_WHEEL_DELTA))
        );

        // 拼接实际产生位移后永久锁定 SmoothPost，即使超过 1050ms 也不降档卡顿
        drv.note_appended();
        assert_eq!(
            drv.next_wheel_step(t0 + Duration::from_millis(2000)),
            Some(ScrollCommand::PostMessage(SMOOTH_WHEEL_DELTA))
        );

        // 忽略 PostMessage 的 Win10 窗口（如 UWP/微信/Firefox）依次升级至 CoarsePost 与 SendInput 兜底
        let mut legacy = AutoScrollDriver::new(t0);
        legacy.start(t0);
        let mut hit_coarse_post = false;
        let mut hit_send_input = false;
        for tick in 1..=100 {
            let now = t0 + Duration::from_millis(tick * AUTO_SCROLL_TICK_MS);
            match legacy.next_wheel_step(now) {
                Some(ScrollCommand::PostMessage(COARSE_FULL_DELTA)) => hit_coarse_post = true,
                Some(ScrollCommand::SendInput(COARSE_FULL_DELTA)) => {
                    hit_send_input = true;
                    legacy.note_appended();
                }
                _ => {}
            }
        }
        assert!(hit_coarse_post);
        assert!(hit_send_input);
        assert_eq!(legacy.locked_mode, Some(ScrollStepMode::SendInputFallback));

        // 若 PostMessage 连续投递失败（如 UIPI 或窗口过滤），立即切换至 SendInput 兜底
        let mut blocked = AutoScrollDriver::new(t0);
        blocked.start(t0);
        blocked.note_post_failed();
        blocked.note_post_failed();
        blocked.note_post_failed();
        let mut escalated = false;
        for tick in 1..=12 {
            if matches!(
                blocked.next_wheel_step(t0 + Duration::from_millis(tick * AUTO_SCROLL_TICK_MS)),
                Some(ScrollCommand::SendInput(COARSE_FULL_DELTA))
            ) {
                escalated = true;
                break;
            }
        }
        assert!(escalated);
    }
}
