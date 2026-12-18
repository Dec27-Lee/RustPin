#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod canvas;
mod color_picker;
mod config;
mod countdown;
mod floating_ui;
mod history;
mod history_ui;
mod icons;
mod image_editor;
mod logging;
mod memory;
mod overlay;
mod pin;
mod record_result;
mod record_ui;
mod render;
mod session;
mod settings_ui;
mod sha256;
mod size_editor;
mod stitch_ui;
mod text;
mod theme;
mod toast;
mod translate_layout;
mod translate_ui;
mod update_schedule;
mod updater;

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rustpin_capture::capture_desktop;
use rustpin_core::{CapturedFrame, PhysicalPoint, PhysicalRect};
use rustpin_platform::{
    enable_per_monitor_v2, enumerate_monitors, enumerate_visible_windows, is_capture_hotkey_id,
    save_png_with_dialog, write_image_to_clipboard, write_text_to_clipboard, HotKeyRegistration,
    PlatformError, SingleInstance, TrayIcon, CAPTURE_DELAY_SECONDS, CMD_CAPTURE,
    CMD_DELAYED_CAPTURE_BASE, CMD_DISABLE_UPDATE_NOTIFY, CMD_EXIT, CMD_HISTORY, CMD_IGNORE_UPDATE,
    CMD_PIN_CLIPBOARD, CMD_RECENT_COLOR_BASE, CMD_RESTORE_PIN, CMD_SETTINGS, CMD_TOGGLE_PINS,
    CMD_UNTHRU_PINS, CMD_UPDATE, HOTKEY_DELAYED_CAPTURE_ID, HOTKEY_PIN_ID, HOTKEY_QUICK_COPY_ID,
    HOTKEY_TOGGLE_PINS_ID, HOTKEY_TRANSLATE_ID, WM_TRAY_ICON,
};
use tracing::{error, info, warn};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW, SetTimer,
    SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA, MSG, WM_COMMAND, WM_HOTKEY,
    WM_LBUTTONDBLCLK, WM_POWERBROADCAST, WM_RBUTTONUP, WM_TIMECHANGE, WM_TIMER, WM_USER, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

const TIMER_IDLE_MAINTENANCE: usize = 0x4101;
const IDLE_MAINTENANCE_MS: u32 = 60_000;
const TIMER_BG_UPDATE_CHECK: usize = 0x4102;
const TIMER_DELAYED_CAPTURE: usize = 0x4103;
const BG_UPDATE_CHECK_INTERVAL_MS: u32 = 60 * 60 * 1000;
const WM_BG_UPDATE_DONE: u32 = WM_USER + 140;
const WM_OPEN_UPDATE_SETTINGS: u32 = WM_USER + 141;

use crate::config::AppConfig;
use crate::history::HistoryStore;
use crate::overlay::{ActiveOverlay, OverlayOptions, PinViewport, WM_CAPTURE_DONE};
use crate::session::CaptureOutcome;
use crate::settings_ui::ActiveHotkeys;

struct AppController {
    hwnd: HWND,
    tray: TrayIcon,
    capture_hotkey: Option<HotKeyRegistration>,
    capture_extra_hotkeys: Vec<Option<HotKeyRegistration>>,
    quick_copy_hotkey: Option<HotKeyRegistration>,
    delayed_capture_hotkey: Option<HotKeyRegistration>,
    pin_hotkey: Option<HotKeyRegistration>,
    toggle_pins_hotkey: Option<HotKeyRegistration>,
    translate_hotkey: Option<HotKeyRegistration>,
    overlay: Option<ActiveOverlay>,
    delayed_capture_at: Option<Instant>,
    overlay_quick_copy: bool,
    editing_pin: Option<HWND>,
    config: AppConfig,
    history: HistoryStore,
    update_in_flight: bool,
    update_notified_version: String,
}

fn update_interaction_active(c: &AppController) -> bool {
    c.overlay.is_some()
        || c.editing_pin.is_some()
        || c.delayed_capture_at.is_some()
        || record_ui::is_active()
        || image_editor::active_count() > 0
        || settings_ui::is_open()
}

fn maybe_notify_cached_update(hwnd: HWND, controller: &RefCell<AppController>) {
    let mut c = controller.borrow_mut();
    if update_interaction_active(&c) || !c.config.auto_check_update {
        return;
    }
    let Some(info) = updater::cached_available_update() else {
        return;
    };
    if update_schedule::should_suppress_version(&c.config.skipped_version, &info.latest)
        || c.update_notified_version == info.latest
    {
        return;
    }
    c.update_notified_version.clone_from(&info.latest);
    toast::show_action_toast(
        format!("RustPin 有新版本 {}", info.latest),
        format!(
            "来自 {} · 点击前往设置，右键托盘可关闭提醒",
            info.source.label()
        ),
        hwnd,
        WM_OPEN_UPDATE_SETTINGS,
    );
}

fn register_extra_capture_hotkeys(
    hwnd: HWND,
    specs: &[String],
) -> (Vec<Option<HotKeyRegistration>>, bool) {
    let mut regs = Vec::with_capacity(specs.len());
    let mut conflict = false;
    for (idx, spec) in specs.iter().enumerate() {
        match HotKeyRegistration::register_capture_extra(hwnd, idx, spec) {
            Ok(reg) => regs.push(Some(reg)),
            Err(err) => {
                warn!(index = idx, spec = %spec, "failed to bind extra capture hotkey: {err}");
                regs.push(None);
                conflict = true;
            }
        }
    }
    (regs, conflict)
}

fn format_capture_hotkey_summary(
    primary: Option<&HotKeyRegistration>,
    extras: &[Option<HotKeyRegistration>],
) -> String {
    let mut labels: Vec<&str> = Vec::with_capacity(1 + extras.len());
    if let Some(p) = primary {
        labels.push(p.label());
    }
    for reg in extras.iter().flatten() {
        labels.push(reg.label());
    }
    match labels.as_slice() {
        [] => "未绑定".to_string(),
        [only] => (*only).to_string(),
        [first, second] => format!("{first} / {second}"),
        [first, rest @ ..] => format!("{first} (+{})", rest.len()),
    }
}

impl AppController {
    fn active_hotkeys(&self) -> ActiveHotkeys {
        ActiveHotkeys {
            capture: self
                .capture_hotkey
                .as_ref()
                .map(|h| h.label().to_string())
                .unwrap_or_else(|| "未绑定".into()),
            capture_extra: self
                .capture_extra_hotkeys
                .iter()
                .map(|reg| reg.as_ref().map(|h| h.label().to_string()))
                .collect(),
            quick_copy: self
                .quick_copy_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            pin: self.pin_hotkey.as_ref().map(|h| h.label().to_string()),
            delayed_capture: self
                .delayed_capture_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            toggle_pins: self
                .toggle_pins_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
            translate: self
                .translate_hotkey
                .as_ref()
                .map(|h| h.label().to_string()),
        }
    }

    fn capture_summary_label(&self) -> String {
        format_capture_hotkey_summary(self.capture_hotkey.as_ref(), &self.capture_extra_hotkeys)
    }

    fn visible_available_update(&self) -> Option<String> {
        if !self.config.auto_check_update {
            return None;
        }
        let info = updater::cached_available_update()?;
        if update_schedule::should_suppress_version(&self.config.skipped_version, &info.latest) {
            return None;
        }
        Some(info.latest)
    }

    fn build_tray_tooltip(&self) -> String {
        let cap = self.capture_summary_label();
        let base = match self.pin_hotkey.as_ref().map(|h| h.label()) {
            Some(p) => format!("RustPin ({cap} / {p})"),
            None => format!("RustPin ({cap})"),
        };
        match self.visible_available_update() {
            Some(latest) => format!("{base} · 有新版本 {latest}"),
            None => base,
        }
    }

    fn refresh_tray_tooltip(&self) {
        let tooltip = self.build_tray_tooltip();
        self.tray.update_tooltip(&tooltip);
    }

    /// 释放旧热键并按当前配置重新注册全局热键，返回冲突提示（如有）。
    fn rebind_hotkeys(&mut self) -> Option<String> {
        self.capture_hotkey = None;
        self.capture_extra_hotkeys.clear();
        self.quick_copy_hotkey = None;
        self.delayed_capture_hotkey = None;
        self.pin_hotkey = None;
        self.toggle_pins_hotkey = None;
        self.translate_hotkey = None;

        let mut any_conflict = false;
        match HotKeyRegistration::register_capture(self.hwnd, &self.config.hotkey_capture) {
            Ok(reg) => self.capture_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind capture hotkey: {err}");
                any_conflict = true;
            }
        }
        let (extra_regs, extra_conflict) =
            register_extra_capture_hotkeys(self.hwnd, &self.config.hotkey_capture_extra);
        self.capture_extra_hotkeys = extra_regs;
        any_conflict |= extra_conflict;

        match HotKeyRegistration::register_quick_copy(self.hwnd, &self.config.hotkey_quick_copy) {
            Ok(reg) => self.quick_copy_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind quick-copy hotkey: {err}");
                any_conflict = true;
            }
        }
        if !self.config.hotkey_delayed_capture.trim().is_empty() {
            match HotKeyRegistration::register_delayed_capture(
                self.hwnd,
                &self.config.hotkey_delayed_capture,
            ) {
                Ok(reg) => self.delayed_capture_hotkey = Some(reg),
                Err(err) => {
                    warn!("failed to bind delayed-capture hotkey: {err}");
                    any_conflict = true;
                }
            }
        }
        match HotKeyRegistration::register_pin(self.hwnd, &self.config.hotkey_pin) {
            Ok(reg) => self.pin_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind pin hotkey: {err}");
                any_conflict = true;
            }
        }
        match HotKeyRegistration::register_toggle_pins(self.hwnd, &self.config.hotkey_toggle_pins) {
            Ok(reg) => self.toggle_pins_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind toggle-pins hotkey: {err}");
                any_conflict = true;
            }
        }
        match HotKeyRegistration::register_translate(self.hwnd, &self.config.hotkey_translate) {
            Ok(reg) => self.translate_hotkey = Some(reg),
            Err(err) => {
                warn!("failed to bind translate hotkey: {err}");
                any_conflict = true;
            }
        }

        let tooltip = self.build_tray_tooltip();
        self.tray.update_tooltip(&tooltip);

        any_conflict.then(|| "部分快捷键被占用，请在设置中更换".to_string())
    }

    fn apply_config(&mut self, next: AppConfig) -> (ActiveHotkeys, Option<String>) {
        let hotkeys_changed = self.config.hotkey_capture != next.hotkey_capture
            || self.config.hotkey_capture_extra != next.hotkey_capture_extra
            || self.config.hotkey_quick_copy != next.hotkey_quick_copy
            || self.config.hotkey_delayed_capture != next.hotkey_delayed_capture
            || self.config.hotkey_pin != next.hotkey_pin
            || self.config.hotkey_toggle_pins != next.hotkey_toggle_pins
            || self.config.hotkey_translate != next.hotkey_translate;
        let auto_check_changed = self.config.update_check_interval != next.update_check_interval;
        let update_source_changed = self.config.update_source != next.update_source;
        let expected_history_dir = AppConfig::app_data_dir().join("history");
        if self.history.root() != expected_history_dir {
            self.history = HistoryStore::open(expected_history_dir);
            history_ui::refresh_if_open();
        }
        pin::apply_pin_preferences(
            &next.pin_card_style,
            &next.pin_double_click,
            next.pin_default_topmost,
        );
        self.config = next;
        if update_source_changed {
            self.config.update_etag.clear();
            updater::set_cached_available_update(None);
        }
        if !self.config.auto_check_update {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_BG_UPDATE_CHECK);
            }
            updater::set_cached_available_update(None);
        } else if auto_check_changed || update_source_changed {
            let delay = 60_000 + (update_schedule::unix_now() % 60_001) as u32;
            unsafe {
                let _ = SetTimer(self.hwnd, TIMER_BG_UPDATE_CHECK, delay, None);
            }
        }
        let warning = if hotkeys_changed {
            self.rebind_hotkeys()
        } else {
            if auto_check_changed {
                self.refresh_tray_tooltip();
            }
            None
        };
        (self.active_hotkeys(), warning)
    }

    fn remember_selection(&mut self, rect: PhysicalRect) {
        if self.config.last_selection != Some(rect) {
            self.config.last_selection = Some(rect);
            if let Err(err) = self.config.save_merging_record_prefs() {
                warn!("failed to persist last selection: {err}");
            }
        }
    }

    fn archive_capture(&mut self, frame: &CapturedFrame, kind: &str, auto_save: bool) {
        if let Err(err) = self
            .history
            .record_frame(frame, kind, self.config.history_limit)
        {
            error!("failed to record capture history: {err}");
        }
        if auto_save && self.config.auto_save {
            let dir = PathBuf::from(&self.config.save_dir);
            if std::fs::create_dir_all(&dir).is_ok() {
                let path = dir.join(self.config.format_auto_save_filename());
                if let Ok(bytes) = frame.encode_png() {
                    if let Err(err) = std::fs::write(&path, bytes) {
                        error!("auto-save PNG failed: {err}");
                    } else {
                        info!(path = %path.display(), "auto-saved screenshot");
                    }
                }
            }
        }
    }

    /// 一键框选复制到剪贴板：若当前正处于截图蒙层中，直接将当前选区/悬停区域复制到剪贴板；
    /// 否则进入直拷选区蒙层，框选/点选松手后立即复制到剪贴板且不弹出工具栏。
    fn trigger_quick_copy_capture(&mut self) {
        if let Some(overlay) = &self.overlay {
            if overlay.confirm_copy() {
                self.overlay_quick_copy = true;
            }
            return;
        }
        self.start_capture_with_mode(true, false);
    }

    fn start_capture(&mut self) {
        self.start_capture_with_mode(false, false);
    }

    /// 延时结束后再采集桌面，给用户留出打开目标菜单或弹窗的时间。
    fn schedule_delayed_capture(&mut self, seconds: u32) {
        if self.overlay.is_some() {
            return;
        }
        let duration = Duration::from_secs(u64::from(seconds));
        let deadline = Instant::now() + duration;
        if unsafe { SetTimer(self.hwnd, TIMER_DELAYED_CAPTURE, 32, None) } == 0 {
            error!("failed to schedule delayed capture");
            return;
        }
        self.delayed_capture_at = Some(deadline);
        toast::hide_capture_feedback();
        toast::show_capture_delay(deadline, duration);
    }

    /// 全局翻译快捷键：选区完成后直接打开翻译窗口，无需再按 T。
    fn start_translate_capture(&mut self) {
        self.start_capture_with_mode(false, true);
    }

    fn start_capture_with_mode(&mut self, quick_copy_mode: bool, auto_translate: bool) {
        if self.delayed_capture_at.take().is_some() {
            let _ = unsafe { KillTimer(self.hwnd, TIMER_DELAYED_CAPTURE) };
        }
        if toast::hide_capture_feedback() {
            // 等待桌面合成移除浮层，再采集屏幕。
            let _ = unsafe { DwmFlush() };
        }
        if self.overlay.is_some() {
            return;
        }

        let started = Instant::now();
        let monitors = match enumerate_monitors() {
            Ok(m) if !m.is_empty() => m,
            Ok(_) => {
                warn!("no display monitors detected");
                return;
            }
            Err(err) => {
                error!("monitor enumeration failed: {err}");
                return;
            }
        };

        // 在创建 Overlay 之前先采集可见窗口轮廓并冻结桌面帧，防止抢占焦点导致悬浮弹窗消失。
        let snapshot = match capture_desktop(&monitors) {
            Ok(frame) => frame,
            Err(err) => {
                error!("desktop capture failed: {err}");
                return;
            }
        };
        let snap_rects = enumerate_visible_windows(snapshot.bounds);

        match ActiveOverlay::start(
            self.hwnd,
            monitors,
            snapshot,
            snap_rects,
            OverlayOptions {
                show_shortcut_guide: self.config.show_shortcut_guide,
                default_window_snap: self.config.default_window_snap,
                quick_copy_mode,
                last_selection: self.config.last_selection,
                initial_selection: None,
                annotation_prefs: self.config.annotation.clone(),
                pin_viewport: None,
                auto_translate,
            },
        ) {
            Ok(overlay) => {
                self.editing_pin = None;
                self.overlay_quick_copy = quick_copy_mode;
                self.overlay = Some(overlay);
                info!(
                    elapsed_ms = started.elapsed().as_millis(),
                    quick_copy_mode, "capture overlay ready"
                );
            }
            Err(err) => error!("failed to open capture overlays: {err}"),
        }
    }

    /// 打开贴图二次标注：将原分辨率贴图合成到桌面画布并预选中该区域，复用完整矢量标注工具栏。
    fn start_pin_annotate(&mut self, pin_hwnd: HWND, pin_frame: CapturedFrame) {
        if self.overlay.is_some() {
            return;
        }
        let mut monitors = match enumerate_monitors() {
            Ok(m) if !m.is_empty() => m,
            _ => return,
        };

        let origin = PhysicalPoint::new(pin_frame.bounds.x, pin_frame.bounds.y);
        let monitor_index = monitors
            .iter()
            .position(|monitor| monitor.bounds.contains(origin))
            .or_else(|| monitors.iter().position(|monitor| monitor.is_primary))
            .unwrap_or(0);
        let bounds = monitors[monitor_index].bounds;
        let (snapshot, initial_selection, pin_viewport) = if pin_hwnd.0.is_null()
            || pin_frame.width() > bounds.width
            || pin_frame.height() > bounds.height
        {
            monitors = vec![monitors.swap_remove(monitor_index)];
            let viewport = PinViewport::new(pin_frame, &monitors[0]);
            let snapshot = CapturedFrame {
                bounds,
                bgra: [38, 32, 30, 255].repeat(bounds.width as usize * bounds.height as usize),
            };
            (snapshot, None, Some(viewport))
        } else {
            let mut snapshot = match capture_desktop(&monitors) {
                Ok(frame) => frame,
                Err(err) => {
                    error!("desktop capture failed for pin annotate: {err}");
                    return;
                }
            };
            let placed = place_frame_onto_snapshot(&mut snapshot, &pin_frame);
            (snapshot, Some(placed), None)
        };
        match ActiveOverlay::start(
            self.hwnd,
            monitors,
            snapshot,
            Vec::new(),
            OverlayOptions {
                show_shortcut_guide: false,
                default_window_snap: true,
                quick_copy_mode: false,
                last_selection: self.config.last_selection,
                initial_selection,
                annotation_prefs: self.config.annotation.clone(),
                pin_viewport,
                auto_translate: false,
            },
        ) {
            Ok(overlay) => {
                self.editing_pin = Some(pin_hwnd);
                self.overlay_quick_copy = false;
                self.overlay = Some(overlay);
                info!("opened vector annotation editor for pinned image");
            }
            Err(err) => error!("failed to open pin annotation overlay: {err}"),
        }
    }

    fn complete_capture(&mut self) {
        let Some(overlay) = self.overlay.take() else {
            return;
        };
        let editing_pin = self.editing_pin.take();
        let quick_copy = self.overlay_quick_copy;
        self.overlay_quick_copy = false;

        // 先销毁所有全屏置顶 Overlay，再持久化标注样式偏好并执行剪贴板/保存/贴图动作。
        let (snapshot, outcome, next_prefs) = overlay.take_result();
        if self.config.annotation != next_prefs {
            self.config.annotation = next_prefs;
            if let Err(err) = self.config.save_merging_record_prefs() {
                warn!("failed to persist annotation prefs: {err}");
            }
        }
        if let Some(outcome) = outcome {
            self.handle_capture_outcome(snapshot, outcome, editing_pin, quick_copy);
        }
        memory::reclaim_with_overlay_state(false);
    }

    fn handle_capture_outcome(
        &mut self,
        snapshot: CapturedFrame,
        outcome: CaptureOutcome,
        editing_pin: Option<HWND>,
        quick_copy: bool,
    ) {
        match outcome {
            CaptureOutcome::Cancelled => info!("capture cancelled"),
            CaptureOutcome::OpenHistory => {
                if let Err(err) = history_ui::open_history_window() {
                    error!("failed to open history window from overlay: {err}");
                }
            }
            CaptureOutcome::CopyColor(color) => match write_text_to_clipboard(&color) {
                Ok(()) => {
                    self.config.push_recent_color(&color);
                    let _ = self.config.save_merging_record_prefs();
                    info!(%color, "copied color to clipboard");
                }
                Err(err) => error!("failed to copy color: {err}"),
            },
            CaptureOutcome::CopyImage(rect) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                self.archive_capture(&cropped, "复制", true);
                match write_image_to_clipboard(&cropped) {
                    Ok(()) => {
                        if quick_copy {
                            toast::show_capture_copied();
                        }
                        info!(
                            width = cropped.width(),
                            height = cropped.height(),
                            quick_copy,
                            "copied screenshot to clipboard"
                        );
                    }
                    Err(err) => {
                        error!("clipboard write failed: {err}");
                        if quick_copy {
                            toast::show_pill_toast("写入剪贴板失败".into());
                        }
                    }
                }
            }
            CaptureOutcome::SaveImage(rect) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                self.archive_capture(&cropped, "保存", false);
                match save_png_with_dialog(self.hwnd, &cropped) {
                    Ok(Some(path)) => info!(path = %path.display(), "saved screenshot"),
                    Ok(None) => info!("save dialog dismissed"),
                    Err(err) => error!("failed to save PNG: {err}"),
                }
            }
            CaptureOutcome::PinImage(rect) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                self.archive_capture(&cropped, "贴图", true);
                if let Some(pin_hwnd) = editing_pin {
                    match pin::replace_pin_frame(pin_hwnd, cropped) {
                        Ok(()) => {
                            info!("updated pinned image with annotations");
                            return;
                        }
                        Err(frame) => return self.spawn_pin(frame),
                    }
                }
                self.spawn_pin(cropped);
            }
            CaptureOutcome::ExtractTextImage(rect) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                let ocr_cfg = self.config.to_ocr_config();
                let translate_cfg = self.config.to_translate_config();
                match translate_ui::spawn_translate_window(
                    cropped,
                    ocr_cfg,
                    translate_cfg,
                    translate_ui::TranslateWindowMode::TextExtract,
                ) {
                    Ok(()) => info!("opened screenshot text extraction window"),
                    Err(err) => error!("failed to open text extraction window: {err}"),
                }
            }
            CaptureOutcome::TranslateImage(rect) => {
                if editing_pin.is_none() {
                    self.remember_selection(rect);
                }
                let Some(cropped) = capture_image(snapshot, rect) else {
                    return;
                };
                let ocr_cfg = self.config.to_ocr_config();
                let translate_cfg = self.config.to_translate_config();
                match translate_ui::spawn_translate_window(
                    cropped,
                    ocr_cfg,
                    translate_cfg,
                    translate_ui::TranslateWindowMode::Translate,
                ) {
                    Ok(()) => info!("opened screenshot translation window"),
                    Err(err) => error!("failed to open translation window: {err}"),
                }
            }
            CaptureOutcome::LongScreenshot(rect) => {
                self.remember_selection(rect);
                match stitch_ui::spawn_stitch_session(rect) {
                    Ok(()) => info!("started long screenshot session"),
                    Err(err) => error!("failed to start long screenshot: {err}"),
                }
            }
            CaptureOutcome::RecordScreen(rect) => {
                self.remember_selection(rect);
                match record_ui::spawn_record_session(rect) {
                    Ok(()) => info!("started screen recording session"),
                    Err(err) => error!("failed to start screen recording: {err}"),
                }
            }
        }
    }

    fn spawn_pin(&self, frame: CapturedFrame) {
        match pin::spawn_pin_window(frame) {
            Ok(()) => info!("pinned screenshot to desktop"),
            Err(err) => error!("failed to spawn pin window: {err}"),
        }
    }
}

fn main() {
    logging::init_logging();
    enable_per_monitor_v2();

    let _instance = match SingleInstance::acquire() {
        Ok(lock) => lock,
        Err(PlatformError::AlreadyRunning) => {
            warn!("RustPin is already running");
            return;
        }
        Err(err) => {
            error!("single-instance lock failed: {err}");
            return;
        }
    };

    updater::cleanup_stale_update_files();
    if let Err(err) = run_app() {
        error!("fatal error: {err}");
    }
}

fn run_app() -> Result<(), PlatformError> {
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let class_name = w!("RustPin.ControllerWindow");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(controller_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name,
            w!("RustPin"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        )?
    };

    let config = AppConfig::load();
    pin::apply_pin_preferences(
        &config.pin_card_style,
        &config.pin_double_click,
        config.pin_default_topmost,
    );
    let capture_hotkey = HotKeyRegistration::register_capture(hwnd, &config.hotkey_capture).ok();
    let (capture_extra_hotkeys, _) =
        register_extra_capture_hotkeys(hwnd, &config.hotkey_capture_extra);
    let quick_copy_hotkey =
        HotKeyRegistration::register_quick_copy(hwnd, &config.hotkey_quick_copy).ok();
    let delayed_capture_hotkey = (!config.hotkey_delayed_capture.trim().is_empty())
        .then(|| {
            HotKeyRegistration::register_delayed_capture(hwnd, &config.hotkey_delayed_capture).ok()
        })
        .flatten();
    let pin_hotkey = HotKeyRegistration::register_pin(hwnd, &config.hotkey_pin).ok();
    let toggle_pins_hotkey =
        HotKeyRegistration::register_toggle_pins(hwnd, &config.hotkey_toggle_pins).ok();
    let translate_hotkey =
        HotKeyRegistration::register_translate(hwnd, &config.hotkey_translate).ok();

    let capture_label =
        format_capture_hotkey_summary(capture_hotkey.as_ref(), &capture_extra_hotkeys);
    let tooltip = match pin_hotkey.as_ref().map(|h| h.label()) {
        Some(p) => format!("RustPin ({capture_label} / {p})"),
        None => format!("RustPin ({capture_label})"),
    };
    let tray = TrayIcon::create(hwnd, &tooltip)?;

    info!(hotkey = %capture_label, "RustPin ready in system tray");

    let auto_check_update = config.auto_check_update;
    let controller = Box::new(RefCell::new(AppController {
        hwnd,
        tray,
        capture_hotkey,
        capture_extra_hotkeys,
        quick_copy_hotkey,
        delayed_capture_hotkey,
        pin_hotkey,
        toggle_pins_hotkey,
        translate_hotkey,
        overlay: None,
        delayed_capture_at: None,
        overlay_quick_copy: false,
        editing_pin: None,
        config,
        history: HistoryStore::open_default(),
        update_in_flight: false,
        update_notified_version: String::new(),
    }));
    pin::set_controller_hwnd(hwnd);
    record_ui::set_controller_hwnd(hwnd);
    settings_ui::set_controller_hwnd(hwnd);
    let controller_ptr = Box::into_raw(controller);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, controller_ptr as isize);
        SetTimer(hwnd, TIMER_IDLE_MAINTENANCE, IDLE_MAINTENANCE_MS, None);
        if auto_check_update {
            let delay = 60_000 + (update_schedule::unix_now() % 60_001) as u32;
            SetTimer(hwnd, TIMER_BG_UPDATE_CHECK, delay, None);
        }
    }
    {
        let controller = unsafe { &*controller_ptr }.borrow();
        if controller.config.notify_on_startup
            && !controller
                .tray
                .show_notification("RustPin 已启动", "RustPin 正在系统托盘运行。")
        {
            warn!("failed to send RustPin startup notification");
        }
    }
    // 启动完成后立即修剪初始工作集，压低常驻内存基线。
    rustpin_platform::trim_working_set();

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(hwnd, TIMER_IDLE_MAINTENANCE);
        let _ = KillTimer(hwnd, TIMER_BG_UPDATE_CHECK);
        let _ = KillTimer(hwnd, TIMER_DELAYED_CAPTURE);
        toast::hide_capture_feedback();
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        drop(Box::from_raw(controller_ptr));
    }

    Ok(())
}

unsafe extern "system" fn controller_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<AppController>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let controller = &*ptr;

    match msg {
        WM_HOTKEY => {
            if settings_ui::is_recording_hotkey() {
                return LRESULT(0);
            }
            match wparam.0 as i32 {
                id if is_capture_hotkey_id(id) => controller.borrow_mut().start_capture(),
                HOTKEY_QUICK_COPY_ID => controller.borrow_mut().trigger_quick_copy_capture(),
                HOTKEY_DELAYED_CAPTURE_ID => controller
                    .borrow_mut()
                    .schedule_delayed_capture(CAPTURE_DELAY_SECONDS[0]),
                HOTKEY_PIN_ID => {
                    if let Err(err) = crate::pin::pin_from_clipboard() {
                        error!("failed to pin clipboard: {err}");
                    }
                }
                HOTKEY_TOGGLE_PINS_ID => {
                    let _ = crate::pin::toggle_all_pins_visibility();
                }
                HOTKEY_TRANSLATE_ID => controller.borrow_mut().start_translate_capture(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CAPTURE_DONE => {
            controller.borrow_mut().complete_capture();
            LRESULT(0)
        }
        pin::WM_PIN_ANNOTATE => {
            if lparam.0 != 0 {
                let payload = Box::from_raw(lparam.0 as *mut (HWND, CapturedFrame));
                let (pin_hwnd, frame) = *payload;
                controller.borrow_mut().start_pin_annotate(pin_hwnd, frame);
            }
            LRESULT(0)
        }
        record_ui::WM_RECORD_FINISHED => {
            if lparam.0 != 0 {
                toast::hide_pill();
                let mut notice = Box::from_raw(lparam.0 as *mut record_ui::RecordFinishNotice);
                match notice.saved_path.clone() {
                    Some(path) => record_result::show(record_result::RecordResult {
                        path,
                        duration_ms: notice.duration_ms,
                        bytes: notice.bytes,
                        frames: notice.frames,
                        dropped: notice.dropped,
                        thumbnail: notice.thumbnail.take(),
                    }),
                    // 初始化或保存失败时没有可交互的成品，仍用轻提示说明原因。
                    None => toast::show_toast(notice.title, notice.subtitle, None),
                }
                memory::reclaim_after_transient_close();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_DELAYED_CAPTURE => {
            let mut c = controller.borrow_mut();
            if let Some(deadline) = c.delayed_capture_at {
                if Instant::now() >= deadline {
                    c.start_capture();
                } else {
                    toast::refresh_capture_delay();
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_IDLE_MAINTENANCE => {
            let has_overlay = controller.borrow().overlay.is_some();
            memory::periodic_idle_maintenance(has_overlay);
            maybe_notify_cached_update(hwnd, controller);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_BG_UPDATE_CHECK => {
            let (enabled, due, source_key, etag, started_at, already_running) = {
                let mut c = controller.borrow_mut();
                let enabled = c.config.update_check_interval != "manual";
                let now = update_schedule::unix_now();
                let due = update_schedule::is_due(
                    now,
                    c.config.last_check_time,
                    c.config.update_retry_at,
                    &c.config.update_check_interval,
                );
                let already_running = c.update_in_flight || settings_ui::update_is_busy();
                if enabled && due && !already_running {
                    c.update_in_flight = true;
                }
                (
                    enabled,
                    due,
                    c.config.update_source.clone(),
                    c.config.update_etag.clone(),
                    now,
                    already_running,
                )
            };
            if enabled {
                let _ = SetTimer(
                    hwnd,
                    TIMER_BG_UPDATE_CHECK,
                    BG_UPDATE_CHECK_INTERVAL_MS,
                    None,
                );
            } else {
                let _ = KillTimer(hwnd, TIMER_BG_UPDATE_CHECK);
            }
            if !enabled || !due || already_running {
                return LRESULT(0);
            }
            let pref = updater::UpdateSourcePref::from_key(&source_key);
            let hwnd_raw = hwnd.0 as isize;
            std::thread::spawn(move || {
                let res = updater::check_latest_release_cached(pref, &etag);
                let payload = Box::into_raw(Box::new((source_key, started_at, res)));
                if PostMessageW(
                    HWND(hwnd_raw as *mut _),
                    WM_BG_UPDATE_DONE,
                    WPARAM(0),
                    LPARAM(payload as isize),
                )
                .is_err()
                {
                    drop(Box::from_raw(payload));
                }
            });
            LRESULT(0)
        }
        WM_BG_UPDATE_DONE => {
            if lparam.0 != 0 {
                let (source_key, started_at, check) =
                    *Box::from_raw(lparam.0 as *mut (String, u64, updater::ReleaseCheck));
                let (enabled, ignored, config) = {
                    let mut c = controller.borrow_mut();
                    c.update_in_flight = false;
                    // 请求期间切换更新源或完成了较新的手动检查时，丢弃过期结果。
                    if c.config.update_source != source_key || c.config.last_check_time > started_at
                    {
                        return LRESULT(0);
                    }
                    c.config.record_update_check(&check, true);
                    if let Err(err) = c.config.save_merging_record_prefs() {
                        warn!("failed to persist update check schedule: {err}");
                    }
                    (
                        c.config.auto_check_update,
                        c.config.skipped_version.clone(),
                        c.config.clone(),
                    )
                };
                settings_ui::sync_update_metadata(&config);
                let res = check.result;
                if !enabled {
                    return LRESULT(0);
                }
                if let updater::UpdateCheckResult::UpdateAvailable {
                    ref latest, source, ..
                } = res
                {
                    if update_schedule::should_suppress_version(&ignored, latest) {
                        return LRESULT(0);
                    }
                    updater::sync_cached_from_check_result(&res);
                    controller.borrow().refresh_tray_tooltip();
                    settings_ui::refresh_update_badge();
                    info!(latest = %latest, source = source.label(), "background update available");
                    maybe_notify_cached_update(hwnd, controller);
                } else {
                    updater::sync_cached_from_check_result(&res);
                    controller.borrow().refresh_tray_tooltip();
                    settings_ui::refresh_update_badge();
                }
            }
            LRESULT(0)
        }
        WM_TIMECHANGE | WM_POWERBROADCAST => {
            if (msg == WM_TIMECHANGE || matches!(wparam.0, 7 | 18))
                && controller.borrow().config.auto_check_update
            {
                let _ = SetTimer(hwnd, TIMER_BG_UPDATE_CHECK, 60_000, None);
            }
            LRESULT(0)
        }
        settings_ui::WM_UPDATE_STATE_CHANGED => {
            controller.borrow().refresh_tray_tooltip();
            LRESULT(0)
        }
        WM_OPEN_UPDATE_SETTINGS => {
            let (current, active) = {
                let c = controller.borrow();
                (c.config.clone(), c.active_hotkeys())
            };
            let ctrl_addr = ptr as usize;
            if let Err(err) =
                settings_ui::open_settings_about(&current, active, false, move |next| {
                    let c = &*(ctrl_addr as *const RefCell<AppController>);
                    c.borrow_mut().apply_config(next)
                })
            {
                error!("failed to open settings about tab: {err}");
            }
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            match lparam.0 as u32 {
                WM_LBUTTONDBLCLK => controller.borrow_mut().start_capture(),
                WM_RBUTTONUP => {
                    let (capture_summary, active, colors, available_tag) = {
                        let c = controller.borrow();
                        (
                            c.capture_summary_label(),
                            c.active_hotkeys(),
                            c.config.recent_colors.clone(),
                            c.visible_available_update(),
                        )
                    };
                    TrayIcon::show_context_menu(
                        hwnd,
                        &capture_summary,
                        active.pin.as_deref(),
                        active.toggle_pins.as_deref(),
                        crate::pin::are_pins_hidden(),
                        &colors,
                        available_tag.as_deref(),
                    );
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            match cmd {
                CMD_CAPTURE => controller.borrow_mut().start_capture(),
                c if (CMD_DELAYED_CAPTURE_BASE
                    ..CMD_DELAYED_CAPTURE_BASE + CAPTURE_DELAY_SECONDS.len())
                    .contains(&c) =>
                {
                    let seconds = CAPTURE_DELAY_SECONDS[c - CMD_DELAYED_CAPTURE_BASE];
                    controller.borrow_mut().schedule_delayed_capture(seconds);
                }
                CMD_PIN_CLIPBOARD => {
                    if let Err(err) = crate::pin::pin_from_clipboard() {
                        error!("failed to pin clipboard: {err}");
                    }
                }
                CMD_TOGGLE_PINS => {
                    let _ = crate::pin::toggle_all_pins_visibility();
                }
                CMD_RESTORE_PIN => {
                    if let Err(err) = crate::pin::restore_last_pin() {
                        error!("failed to restore closed pin: {err}");
                    }
                }
                CMD_UNTHRU_PINS => crate::pin::disable_all_click_through(),
                c if (CMD_RECENT_COLOR_BASE..CMD_RECENT_COLOR_BASE + 10).contains(&c) => {
                    let idx = c - CMD_RECENT_COLOR_BASE;
                    if let Some(color) = controller.borrow().config.recent_colors.get(idx).cloned()
                    {
                        if let Err(err) = write_text_to_clipboard(&color) {
                            error!("failed to copy recent color: {err}");
                        }
                    }
                }
                CMD_HISTORY => {
                    if let Err(err) = history_ui::open_history_window() {
                        error!("failed to open history window: {err}");
                    }
                }
                CMD_SETTINGS => {
                    let (current, active) = {
                        let c = controller.borrow();
                        (c.config.clone(), c.active_hotkeys())
                    };
                    let ctrl_addr = ptr as usize;
                    if let Err(err) =
                        settings_ui::open_settings_window(&current, active, move |next| {
                            let c = &*(ctrl_addr as *const RefCell<AppController>);
                            c.borrow_mut().apply_config(next)
                        })
                    {
                        error!("failed to open settings window: {err}");
                    }
                }
                CMD_UPDATE => {
                    let (current, active) = {
                        let c = controller.borrow();
                        (c.config.clone(), c.active_hotkeys())
                    };
                    let ctrl_addr = ptr as usize;
                    if let Err(err) =
                        settings_ui::open_settings_about(&current, active, false, move |next| {
                            let c = &*(ctrl_addr as *const RefCell<AppController>);
                            c.borrow_mut().apply_config(next)
                        })
                    {
                        error!("failed to open settings for update: {err}");
                    }
                }
                CMD_IGNORE_UPDATE => {
                    if let Some(info) = updater::cached_available_update() {
                        let mut c = controller.borrow_mut();
                        c.config.ignored_update_version = info.latest;
                        c.config.skipped_version = c.config.ignored_update_version.clone();
                        if let Err(err) = c.config.save_merging_record_prefs() {
                            warn!("failed to persist ignored update version: {err}");
                        }
                        updater::set_cached_available_update(None);
                        toast::close_toast();
                        c.refresh_tray_tooltip();
                        settings_ui::sync_external_update_prefs(
                            c.config.auto_check_update,
                            &c.config.ignored_update_version,
                        );
                    }
                }
                CMD_DISABLE_UPDATE_NOTIFY => {
                    let mut c = controller.borrow_mut();
                    c.config.auto_check_update = false;
                    c.config.update_check_interval = "manual".into();
                    if let Err(err) = c.config.save_merging_record_prefs() {
                        warn!("failed to persist auto_check_update=false: {err}");
                    }
                    let _ = KillTimer(hwnd, TIMER_BG_UPDATE_CHECK);
                    updater::set_cached_available_update(None);
                    toast::close_toast();
                    c.refresh_tray_tooltip();
                    settings_ui::sync_external_update_prefs(
                        false,
                        &c.config.ignored_update_version,
                    );
                }
                CMD_EXIT => PostQuitMessage(0),
                _ => {}
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn capture_image(snapshot: CapturedFrame, rect: PhysicalRect) -> Option<CapturedFrame> {
    if snapshot.bounds == rect {
        Some(snapshot)
    } else {
        snapshot.crop_global(rect)
    }
}

/// 将贴图原分辨率画面贴合到桌面快照中（尽量保持原位置并限制在虚拟桌面内），返回预选区域。
fn place_frame_onto_snapshot(snapshot: &mut CapturedFrame, pin: &CapturedFrame) -> PhysicalRect {
    let sb = snapshot.bounds;
    let w = pin.width().min(sb.width);
    let h = pin.height().min(sb.height);
    let max_x = sb.right() - w as i32;
    let max_y = sb.bottom() - h as i32;
    let gx = pin.bounds.x.clamp(sb.x, max_x);
    let gy = pin.bounds.y.clamp(sb.y, max_y);

    let dst_x0 = (gx - sb.x) as usize;
    let dst_y0 = (gy - sb.y) as usize;
    let dst_w = sb.width as usize;
    let src_w = pin.width() as usize;
    let copy_bytes = w as usize * 4;

    for y in 0..h as usize {
        let src_off = y * src_w * 4;
        let dst_off = ((dst_y0 + y) * dst_w + dst_x0) * 4;
        snapshot.bgra[dst_off..dst_off + copy_bytes]
            .copy_from_slice(&pin.bgra[src_off..src_off + copy_bytes]);
    }
    PhysicalRect::new(gx, gy, w, h)
}
