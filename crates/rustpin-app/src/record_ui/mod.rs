//! 区域录屏会话协调模块（MP4 H.264+AAC / GIF）。
//!
//! 分层架构：
//! - [`layout`]：工具栏与选项弹层的几何布局、提示文案与自绘渲染；
//! - [`hud_state`]：`WH_KEYBOARD_LL` / `WH_MOUSE_LL` 低级全局钩子与键鼠提示状态机；
//! - [`hud_render`]：实时透明点击穿透屏幕 HUD 浮窗与视频帧统一合成渲染器；
//! - [`worker`]：独立后台采集/编码线程（复用 GDI 缓冲、合成鼠标光标、无阻塞落盘）；
//! - `mod.rs`：会话生命周期管理、Win32 工具栏/弹层消息分发与各层协作编排。

mod hud_render;
mod hud_state;
mod layout;
mod worker;

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use rustpin_core::{PhysicalPoint, PhysicalRect};
use rustpin_platform::PlatformError;
use rustpin_recorder::{AudioSource, RecordFormat};
use tracing::info;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, KillTimer, RegisterClassW,
    SetTimer, ShowWindow, CS_HREDRAW, CS_VREDRAW, SW_HIDE, SW_SHOWNOACTIVATE, WM_DESTROY,
    WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOVE, WM_PAINT,
    WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::floating_ui::{
    apply_cursor, apply_rounded_window_region, begin_window_drag, compute_floating_bar_pos,
    compute_popover_placement, mouse_point, track_mouse_leave, window_scale_factor, CursorKind,
    FloatingTooltip, GlobalEscGuard, HollowFrameWindow, PopoverPlacement, WM_MOUSELEAVE,
};
use crate::text::FontSet;
use crate::theme::{ACCENT, DANGER};

use self::hud_render::{HudGlyphCache, InputHudOverlay};
use self::hud_state::{InputHudShared, LowLevelInputHook};
use self::layout::{
    fps_option_indices, render_record_bar, render_record_popup, RecordBarLayout,
    RecordBarRenderView, RecordBtn, RecordPhase, RecordPopupKind, DELAY_PRESETS, FPS_PRESETS,
    GIF_FPS_INDICES,
};
use self::worker::{RecorderWorker, WorkerParams};

pub use self::worker::{RecordFinishNotice, WM_RECORD_FINISHED};

const RECORD_BAR_CLASS: windows::core::PCWSTR = w!("RustPin.RecordBarWindow");
const RECORD_POPUP_CLASS: windows::core::PCWSTR = w!("RustPin.RecordMenuPopupWindow");

const TIMER_HUD: usize = 1;
const TIMER_TICK: usize = 2;
const TIMER_ESC_FALLBACK: usize = 3;
const HOTKEY_ESC_RECORD: i32 = 0x5102;
const HUD_REFRESH_MS: u32 = 16;

static CONTROLLER_HWND: AtomicIsize = AtomicIsize::new(0);

/// 绑定主控制器窗口句柄，供后台录屏保存完成后通过 `WM_RECORD_FINISHED` 推送非阻塞通知。
pub fn set_controller_hwnd(hwnd: HWND) {
    CONTROLLER_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
}

struct RecordSessionState {
    rect: PhysicalRect,
    frame: HollowFrameWindow,
    bar_hwnd: HWND,
    popup_hwnd: HWND,
    tooltip: FloatingTooltip,
    esc_guard: GlobalEscGuard,
    layout: RecordBarLayout,
    fonts: FontSet,
    bar_bgra: Vec<u8>,
    phase: RecordPhase,
    delay_idx: usize,
    format_idx: usize,
    fps_idx: usize,
    audio_idx: usize,
    show_input_hud: bool,
    hud_shared: Arc<InputHudShared>,
    hud_glyphs: Arc<HudGlyphCache>,
    _hud_hook: LowLevelInputHook,
    hud_overlay: Option<InputHudOverlay>,
    elapsed_secs: u32,
    worker: Option<RecorderWorker>,
    hovered: Option<RecordBtn>,
    hovering_grip: bool,
    tracking_bar: bool,
    active_popup: Option<RecordPopupKind>,
    popup_placement: Option<PopoverPlacement>,
    popup_hovered: Option<usize>,
    tracking_popup: bool,
}

impl RecordSessionState {
    fn sync_hud_exclusions(&self) {
        let bar_rect = hwnd_screen_rect(self.bar_hwnd);
        let popup_rect = if self.active_popup.is_some() {
            hwnd_screen_rect(self.popup_hwnd)
        } else {
            PhysicalRect::default()
        };
        self.hud_shared.set_excluded_rects(bar_rect, popup_rect);
    }

    fn render_view(&self) -> RecordBarRenderView {
        RecordBarRenderView {
            phase: self.phase,
            delay_idx: self.delay_idx,
            format_idx: self.format_idx,
            fps_idx: self.fps_idx,
            audio_idx: self.audio_idx,
            show_input_hud: self.show_input_hud,
            elapsed_secs: self.elapsed_secs,
            hovered: self.hovered,
            active_popup: self.active_popup,
        }
    }
}

thread_local! {
    static ACTIVE_RECORD: RefCell<Option<RecordSessionState>> = const { RefCell::new(None) };
}

/// 当前是否存在正在进行的区域录屏会话。
pub fn is_active() -> bool {
    ACTIVE_RECORD.with(|slot| slot.borrow().is_some())
}

/// 启动区域录屏悬浮框、实时键鼠提示浮窗与自绘白底圆角工具栏。
pub fn spawn_record_session(rect: PhysicalRect) -> Result<(), PlatformError> {
    close_active_record();

    let frame = HollowFrameWindow::new(rect, ACCENT)?;
    let scale = window_scale_factor(frame.hwnd());
    let layout = RecordBarLayout::compute(scale);
    let (bar_x, bar_y) = compute_floating_bar_pos(rect, layout.width, layout.m.bar_h, scale);

    let hinstance = unsafe { GetModuleHandleW(None)? };
    let bar_wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(bar_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: RECORD_BAR_CLASS,
        ..Default::default()
    };
    let popup_wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(record_popup_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: RECORD_POPUP_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&bar_wc);
        RegisterClassW(&popup_wc);
    }

    let bar_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            RECORD_BAR_CLASS,
            w!("RustPin 区域录屏"),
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

    let popup_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            RECORD_POPUP_CLASS,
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

    let esc_guard = GlobalEscGuard::register(bar_hwnd, HOTKEY_ESC_RECORD);
    if !esc_guard.is_hotkey_registered() {
        unsafe {
            SetTimer(bar_hwnd, TIMER_ESC_FALLBACK, 80, None);
        }
    }

    let show_input_hud = true;
    let hud_shared = InputHudShared::new(rect, show_input_hud);
    let hud_glyphs = HudGlyphCache::new();
    let hud_hook = LowLevelInputHook::install(&hud_shared);
    let hud_overlay = InputHudOverlay::new(rect, scale);

    let tooltip = FloatingTooltip::new(scale)?;
    let bar_bgra = vec![0u8; (layout.width as usize) * (layout.m.bar_h as usize) * 4];
    let fonts = FontSet::new(scale);

    // 恢复上次选择的容器格式、帧率与录制延迟（首次运行默认 MP4 / 30FPS / 3 秒）。
    let saved = crate::config::AppConfig::load();
    let saved_format_idx = usize::from(saved.record_format == "gif");
    let saved_fps_idx = FPS_PRESETS
        .iter()
        .position(|&f| f == saved.record_fps)
        .unwrap_or(2);
    // GIF 只支持 15/30FPS，旧配置里的 24/60 归一到 15。
    let saved_fps_idx = if RecordFormat::ALL[saved_format_idx] == RecordFormat::Gif
        && !GIF_FPS_INDICES.contains(&saved_fps_idx)
    {
        0
    } else {
        saved_fps_idx
    };
    let saved_delay_idx = DELAY_PRESETS
        .iter()
        .position(|&d| d == saved.record_delay)
        .unwrap_or(3);

    let state = RecordSessionState {
        rect,
        frame,
        bar_hwnd,
        popup_hwnd,
        tooltip,
        esc_guard,
        layout,
        fonts,
        bar_bgra,
        phase: RecordPhase::Idle,
        delay_idx: saved_delay_idx,
        format_idx: saved_format_idx,
        fps_idx: saved_fps_idx,
        audio_idx: 1, // 默认采集系统声音
        show_input_hud,
        hud_shared,
        hud_glyphs,
        _hud_hook: hud_hook,
        hud_overlay,
        elapsed_secs: 0,
        worker: None,
        hovered: None,
        hovering_grip: false,
        tracking_bar: false,
        active_popup: None,
        popup_placement: None,
        popup_hovered: None,
        tracking_popup: false,
    };
    state.sync_hud_exclusions();

    ACTIVE_RECORD.with(|slot| *slot.borrow_mut() = Some(state));

    unsafe {
        SetTimer(bar_hwnd, TIMER_HUD, HUD_REFRESH_MS, None);
        let _ = InvalidateRect(bar_hwnd, None, false);
    }

    info!(
        width = rect.width,
        height = rect.height,
        "opened screen recorder overlay"
    );
    Ok(())
}

/// 录制区域中心（屏幕物理像素），倒计时浮窗的锚点。
fn record_rect_center(state: &RecordSessionState) -> PhysicalPoint {
    PhysicalPoint::new(
        state.rect.x + state.rect.width as i32 / 2,
        state.rect.y + state.rect.height as i32 / 2,
    )
}

/// 把当前选择的格式、帧率与录制延迟写回配置，下次打开录屏沿用。
fn save_record_prefs(state: &RecordSessionState) {
    let format = if RecordFormat::ALL[state.format_idx] == RecordFormat::Gif {
        "gif"
    } else {
        "mp4"
    };
    let fps = FPS_PRESETS[state.fps_idx];
    let delay = DELAY_PRESETS[state.delay_idx];
    let mut cfg = crate::config::AppConfig::load();
    if cfg.record_format != format || cfg.record_fps != fps || cfg.record_delay != delay {
        cfg.record_format = format.to_string();
        cfg.record_fps = fps;
        cfg.record_delay = delay;
        let _ = cfg.save();
    }
}

fn close_active_record() {
    crate::countdown::hide();
    let old = ACTIVE_RECORD.with(|slot| slot.borrow_mut().take());
    if let Some(state) = old {
        unsafe {
            let _ = KillTimer(state.bar_hwnd, TIMER_HUD);
            let _ = KillTimer(state.bar_hwnd, TIMER_TICK);
            let _ = KillTimer(state.bar_hwnd, TIMER_ESC_FALLBACK);
            let _ = DestroyWindow(state.popup_hwnd);
            let _ = DestroyWindow(state.bar_hwnd);
        }
        drop(state);
        crate::memory::reclaim_after_transient_close();
    }
}

fn hwnd_screen_rect(hwnd: HWND) -> PhysicalRect {
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
        PhysicalRect::from_ltrb(rc.left, rc.top, rc.right, rc.bottom)
    } else {
        PhysicalRect::default()
    }
}

fn render_active_popup(state: &RecordSessionState) {
    let (Some(kind), Some(placement)) = (state.active_popup, state.popup_placement.as_ref()) else {
        return;
    };
    let fmt = RecordFormat::ALL[state.format_idx];
    let selected = match kind {
        RecordPopupKind::Delay => state.delay_idx,
        RecordPopupKind::Format => state.format_idx,
        RecordPopupKind::Fps => fps_option_indices(fmt)
            .iter()
            .position(|&i| i == state.fps_idx)
            .unwrap_or(0),
        RecordPopupKind::Audio => state.audio_idx,
    };
    render_record_popup(
        state.popup_hwnd,
        kind,
        placement,
        fmt,
        selected,
        state.popup_hovered,
        &state.fonts,
        state.layout.m.scale,
    );
}

fn update_active_popup_placement(state: &mut RecordSessionState) -> bool {
    let Some(kind) = state.active_popup else {
        state.popup_placement = None;
        return false;
    };
    let scale = state.layout.m.scale;
    let card_w = (kind.card_width_base() * scale).round() as i32;
    let anchor = state.layout.button_rect(kind.trigger_button());
    state.popup_placement = compute_popover_placement(
        state.bar_hwnd,
        anchor,
        card_w,
        kind.items_for(RecordFormat::ALL[state.format_idx]).len(),
        scale,
    );
    state.popup_placement.is_some()
}

fn set_active_popup(state: &mut RecordSessionState, next: Option<RecordPopupKind>) {
    if state.active_popup == next {
        return;
    }
    state.active_popup = next;
    state.popup_hovered = None;
    if next.is_some() {
        state.tooltip.hide();
        if update_active_popup_placement(state) {
            render_active_popup(state);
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
    state.sync_hud_exclusions();
    unsafe {
        let _ = InvalidateRect(state.bar_hwnd, None, false);
    }
}

fn begin_recording_now(state: &mut RecordSessionState) {
    set_active_popup(state, None);
    state.hud_shared.reset();
    if let Some(overlay) = state.hud_overlay.as_mut() {
        overlay.hide();
    }

    let burn_hud = state
        .hud_overlay
        .as_ref()
        .is_none_or(InputHudOverlay::should_burn_into_frames);
    let worker = RecorderWorker::spawn(WorkerParams {
        rect: state.rect,
        fps: FPS_PRESETS[state.fps_idx],
        delay_secs: DELAY_PRESETS[state.delay_idx],
        format: RecordFormat::ALL[state.format_idx],
        audio: AudioSource::ALL[state.audio_idx],
        scale: state.layout.m.scale,
        burn_hud,
        hud: Arc::clone(&state.hud_shared),
        glyphs: Arc::clone(&state.hud_glyphs),
        controller_hwnd: CONTROLLER_HWND.load(Ordering::Relaxed),
    });

    state.worker = Some(worker);
    state.phase = RecordPhase::Recording;
    state.elapsed_secs = 0;
    state.frame.set_color(DANGER);
    unsafe {
        SetTimer(state.bar_hwnd, TIMER_TICK, 1000, None);
        let _ = InvalidateRect(state.bar_hwnd, None, false);
    }
}

unsafe extern "system" fn record_popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if !state.tracking_popup {
                        track_mouse_leave(hwnd);
                        state.tracking_popup = true;
                    }
                    let next = state.popup_placement.as_ref().and_then(|p| p.hit_item(pt));
                    if next != state.popup_hovered {
                        state.popup_hovered = next;
                        render_active_popup(state);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tracking_popup = false;
                    if state.popup_hovered.take().is_some() {
                        render_active_popup(state);
                    }
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let over = ACTIVE_RECORD.with(|slot| {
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
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    let hit = state.popup_placement.as_ref().and_then(|p| p.hit_item(pt));
                    if let (Some(kind), Some(idx)) = (state.active_popup, hit) {
                        match kind {
                            RecordPopupKind::Delay => state.delay_idx = idx,
                            RecordPopupKind::Format => {
                                state.format_idx = idx;
                                if RecordFormat::ALL[idx] == RecordFormat::Gif
                                    && !GIF_FPS_INDICES.contains(&state.fps_idx)
                                {
                                    state.fps_idx = 0; // GIF 仅支持 15/30FPS，24/60 回落 15
                                }
                            }
                            RecordPopupKind::Fps => {
                                let fmt = RecordFormat::ALL[state.format_idx];
                                if let Some(&fps_idx) = fps_option_indices(fmt).get(idx) {
                                    state.fps_idx = fps_idx;
                                }
                            }
                            RecordPopupKind::Audio => state.audio_idx = idx,
                        }
                        set_active_popup(state, None);
                        if matches!(
                            kind,
                            RecordPopupKind::Delay | RecordPopupKind::Format | RecordPopupKind::Fps
                        ) {
                            save_record_prefs(state);
                        }
                    }
                }
            });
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
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    let view = state.render_view();
                    render_record_bar(&state.layout, &view, &mut state.bar_bgra, &state.fonts, hdc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOVE => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tooltip.hide();
                    if state.active_popup.is_some() && update_active_popup_placement(state) {
                        render_active_popup(state);
                    }
                    state.sync_hud_exclusions();
                }
            });
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 == HOTKEY_ESC_RECORD as usize => {
            close_active_record();
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            close_active_record();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if !state.tracking_bar {
                        track_mouse_leave(hwnd);
                        state.tracking_bar = true;
                    }
                    let hit = state.layout.hit_button(pt);
                    let next = hit.map(|b| b.kind);
                    state.hovering_grip = state.layout.grip_rect.contains(pt);
                    if next != state.hovered {
                        state.hovered = next;
                        if let Some(btn) = hit {
                            let popup_matches = state
                                .active_popup
                                .is_some_and(|k| k.trigger_button() == btn.kind);
                            if popup_matches {
                                state.tooltip.hide();
                            } else {
                                let (label, keys) = btn.kind.tooltip_parts(
                                    state.phase,
                                    RecordFormat::ALL[state.format_idx],
                                    AudioSource::ALL[state.audio_idx],
                                    state.show_input_hud,
                                );
                                state.tooltip.show_for_button(hwnd, btn.rect, label, keys);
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
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tracking_bar = false;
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
            let kind = ACTIVE_RECORD.with(|slot| {
                slot.borrow().as_ref().map(|s| {
                    let clickable = match s.hovered {
                        Some(RecordBtn::TimerDelay | RecordBtn::Format | RecordBtn::Fps) => {
                            s.phase == RecordPhase::Idle
                        }
                        Some(RecordBtn::Audio) => {
                            s.phase == RecordPhase::Idle
                                && RecordFormat::ALL[s.format_idx] == RecordFormat::Mp4
                        }
                        Some(RecordBtn::KeyMouseHud) => true,
                        Some(RecordBtn::PauseToggle) => {
                            matches!(s.phase, RecordPhase::Recording | RecordPhase::Paused)
                        }
                        Some(RecordBtn::RecordToggle | RecordBtn::Cancel) => true,
                        None => false,
                    };
                    if clickable {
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
            handle_bar_click(hwnd, mouse_point(lparam));
            LRESULT(0)
        }
        WM_TIMER => {
            handle_bar_timer(wparam.0);
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn handle_bar_click(hwnd: HWND, pt: rustpin_core::PhysicalPoint) {
    let clicked = ACTIVE_RECORD.with(|slot| {
        let state = slot.borrow();
        let s = state.as_ref()?;
        if s.layout.grip_rect.contains(pt) {
            return Some(Err(()));
        }
        s.layout.hit_button(pt).map(|b| Ok(b.kind))
    });

    match clicked {
        Some(Err(())) => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.tooltip.hide();
                    set_active_popup(state, None);
                }
            });
            begin_window_drag(hwnd);
        }
        Some(Ok(RecordBtn::TimerDelay)) => toggle_popup(RecordPopupKind::Delay, true),
        Some(Ok(RecordBtn::Format)) => toggle_popup(RecordPopupKind::Format, true),
        Some(Ok(RecordBtn::Fps)) => toggle_popup(RecordPopupKind::Fps, true),
        Some(Ok(RecordBtn::Audio)) => toggle_popup(RecordPopupKind::Audio, false),
        Some(Ok(RecordBtn::KeyMouseHud)) => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    state.show_input_hud = !state.show_input_hud;
                    state.hud_shared.set_enabled(state.show_input_hud);
                    if !state.show_input_hud {
                        if let Some(overlay) = state.hud_overlay.as_mut() {
                            overlay.hide();
                        }
                    }
                    if let Some(btn) = state
                        .layout
                        .buttons
                        .iter()
                        .find(|b| b.kind == RecordBtn::KeyMouseHud)
                    {
                        let (label, keys) = RecordBtn::KeyMouseHud.tooltip_parts(
                            state.phase,
                            RecordFormat::ALL[state.format_idx],
                            AudioSource::ALL[state.audio_idx],
                            state.show_input_hud,
                        );
                        state.tooltip.show_for_button(hwnd, btn.rect, label, keys);
                    }
                    unsafe {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
        }
        Some(Ok(RecordBtn::RecordToggle)) => {
            let mut stopping_worker: Option<RecorderWorker> = None;
            let mut pending_countdown: Option<(u32, PhysicalPoint)> = None;
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    set_active_popup(state, None);
                    match state.phase {
                        RecordPhase::Idle => {
                            save_record_prefs(state);
                            let delay = DELAY_PRESETS[state.delay_idx];
                            if delay == 0 {
                                begin_recording_now(state);
                            } else {
                                state.phase = RecordPhase::Countdown(delay);
                                // 窗口创建放到 RefCell 借用之外，避免同步消息重入状态。
                                pending_countdown = Some((delay, record_rect_center(state)));
                                unsafe {
                                    SetTimer(state.bar_hwnd, TIMER_TICK, 1000, None);
                                    let _ = InvalidateRect(state.bar_hwnd, None, false);
                                }
                            }
                        }
                        RecordPhase::Countdown(_) => {
                            unsafe {
                                let _ = KillTimer(state.bar_hwnd, TIMER_TICK);
                            }
                            state.phase = RecordPhase::Idle;
                            unsafe {
                                let _ = InvalidateRect(state.bar_hwnd, None, false);
                            }
                        }
                        RecordPhase::Recording | RecordPhase::Paused => {
                            stopping_worker = state.worker.take();
                        }
                    }
                }
            });
            if let Some((remaining, center)) = pending_countdown {
                crate::countdown::show(remaining, center);
            }
            if let Some(worker) = stopping_worker {
                // 立刻关闭录屏框与工具栏，后台线程无阻塞封装落盘并通过 WM_RECORD_FINISHED 弹完成卡片。
                close_active_record();
                crate::toast::show_pill_toast_ms("正在保存…".into(), 15_000);
                worker.stop_and_save();
            }
        }
        Some(Ok(RecordBtn::PauseToggle)) => {
            ACTIVE_RECORD.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    match state.phase {
                        RecordPhase::Recording => {
                            state.phase = RecordPhase::Paused;
                            if let Some(w) = &state.worker {
                                w.set_paused(true);
                            }
                            state.frame.set_color(ACCENT);
                            unsafe {
                                let _ = InvalidateRect(state.bar_hwnd, None, false);
                            }
                        }
                        RecordPhase::Paused => {
                            state.phase = RecordPhase::Recording;
                            if let Some(w) = &state.worker {
                                w.set_paused(false);
                            }
                            state.frame.set_color(DANGER);
                            unsafe {
                                let _ = InvalidateRect(state.bar_hwnd, None, false);
                            }
                        }
                        _ => {}
                    }
                }
            });
        }
        Some(Ok(RecordBtn::Cancel)) => close_active_record(),
        None => {}
    }
}

fn toggle_popup(kind: RecordPopupKind, allow_gif: bool) {
    ACTIVE_RECORD.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            let fmt_ok = allow_gif || RecordFormat::ALL[state.format_idx] == RecordFormat::Mp4;
            if state.phase == RecordPhase::Idle && fmt_ok {
                let next = if state.active_popup == Some(kind) {
                    None
                } else {
                    Some(kind)
                };
                set_active_popup(state, next);
            }
        }
    });
}

fn handle_bar_timer(timer_id: usize) {
    let mut should_close = false;
    let mut pending_countdown: Option<(u32, PhysicalPoint)> = None;
    let mut hide_countdown = false;
    ACTIVE_RECORD.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            if timer_id == TIMER_ESC_FALLBACK {
                if state.esc_guard.poll_fallback_pressed() {
                    should_close = true;
                }
            } else if timer_id == TIMER_HUD {
                if let Some(overlay) = state.hud_overlay.as_mut() {
                    if state.show_input_hud {
                        let now = Instant::now();
                        let snap = state.hud_shared.snapshot(now);
                        overlay.sync(&snap, &state.hud_glyphs, now);
                    } else {
                        overlay.hide();
                    }
                }
            } else if timer_id == TIMER_TICK {
                match state.phase {
                    RecordPhase::Countdown(sec) if sec > 1 => {
                        state.phase = RecordPhase::Countdown(sec - 1);
                        pending_countdown = Some((sec - 1, record_rect_center(state)));
                        unsafe {
                            let _ = InvalidateRect(state.bar_hwnd, None, false);
                        }
                    }
                    RecordPhase::Countdown(_) => {
                        hide_countdown = true;
                        unsafe {
                            let _ = KillTimer(state.bar_hwnd, TIMER_TICK);
                        }
                        begin_recording_now(state);
                    }
                    RecordPhase::Recording => {
                        state.elapsed_secs += 1;
                        unsafe {
                            let _ = InvalidateRect(state.bar_hwnd, None, false);
                        }
                    }
                    _ => {}
                }
            }
        }
    });
    if hide_countdown {
        crate::countdown::hide();
    } else if let Some((remaining, center)) = pending_countdown {
        crate::countdown::show(remaining, center);
    }
    if should_close {
        close_active_record();
    }
}
