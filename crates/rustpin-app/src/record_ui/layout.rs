//! 区域录屏浮动工具栏与选项弹层的布局与自绘渲染模块。

use rustpin_core::{PhysicalPoint, PhysicalRect};
use rustpin_recorder::{AudioSource, RecordFormat};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HDC;

use crate::floating_ui::{
    blit_surface_with_texts, draw_toolbar_button_bg, draw_toolbar_divider, draw_toolbar_shell,
    render_popover_menu_layered, toolbar_icon_color, PopoverMenuSpec, PopoverPlacement,
};
use crate::icons::{
    draw_audio_icon, draw_keyboard_icon, draw_pause_toggle_icon, draw_record_toggle_icon,
    toolbar_icon_box_px,
};
use crate::render::{draw_toolbar_icon, Surface};
use crate::session::ToolbarAction;
use crate::text::{FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{ToolbarTheme, ACCENT, DANGER, DANGER_SOFT, TEXT_HINT, TOOLBAR_ICON};

pub(super) const DELAY_PRESETS: [u32; 6] = [0, 1, 2, 3, 5, 10];
pub(super) const DELAY_LABELS: [&str; 6] = ["无延迟", "-1s", "-2s", "-3s", "-5s", "-10s"];
pub(super) const FORMAT_LABELS: [&str; 2] = ["MP4 (H.264)", "GIF 动图"];
pub(super) const FPS_PRESETS: [u32; 4] = [15, 24, 30, 60];
pub(super) const FPS_LABELS: [&str; 4] = ["15FPS", "24FPS", "30FPS", "60FPS"];

/// GIF 可选的帧率（FPS_PRESETS 下标）：15FPS 与 30FPS。
pub(super) const GIF_FPS_INDICES: [usize; 2] = [0, 2];
pub(super) const GIF_FPS_LABELS: [&str; 2] = ["15FPS", "30FPS"];
const MP4_FPS_INDICES: [usize; 4] = [0, 1, 2, 3];

/// 帧率弹层选项对应的 FPS_PRESETS 下标。
pub(super) const fn fps_option_indices(format: RecordFormat) -> &'static [usize] {
    match format {
        RecordFormat::Gif => &GIF_FPS_INDICES,
        RecordFormat::Mp4 => &MP4_FPS_INDICES,
    }
}

pub(super) const AUDIO_LABELS: [&str; 4] = ["不录制声音", "系统声音", "麦克风", "系统 + 麦克风"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordPopupKind {
    Delay,
    Format,
    Fps,
    Audio,
}

impl RecordPopupKind {
    pub(super) const fn title(self) -> &'static str {
        match self {
            Self::Delay => "录制延迟",
            Self::Format => "导出格式",
            Self::Fps => "录制帧率",
            Self::Audio => "声音采集",
        }
    }

    pub(super) const fn items_for(self, format: RecordFormat) -> &'static [&'static str] {
        match self {
            Self::Delay => &DELAY_LABELS,
            Self::Format => &FORMAT_LABELS,
            Self::Fps => match format {
                RecordFormat::Gif => &GIF_FPS_LABELS,
                RecordFormat::Mp4 => &FPS_LABELS,
            },
            Self::Audio => &AUDIO_LABELS,
        }
    }

    pub(super) const fn card_width_base(self) -> f32 {
        match self {
            Self::Delay | Self::Fps => 108.0,
            Self::Format => 126.0,
            Self::Audio => 136.0,
        }
    }

    pub(super) const fn trigger_button(self) -> RecordBtn {
        match self {
            Self::Delay => RecordBtn::TimerDelay,
            Self::Format => RecordBtn::Format,
            Self::Fps => RecordBtn::Fps,
            Self::Audio => RecordBtn::Audio,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordPhase {
    Idle,
    Countdown(u32),
    Recording,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordBtn {
    TimerDelay,
    Format,
    Fps,
    Audio,
    KeyMouseHud,
    RecordToggle,
    PauseToggle,
    Cancel,
}

impl RecordBtn {
    pub(super) fn tooltip_parts(
        self,
        phase: RecordPhase,
        format: RecordFormat,
        audio: AudioSource,
        show_input_hud: bool,
    ) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::TimerDelay => ("录制延迟", &[]),
            Self::Format => ("导出格式 (MP4 / GIF)", &[]),
            Self::Fps => ("切换帧率", &[]),
            Self::Audio => {
                if format == RecordFormat::Gif {
                    ("声音仅支持 MP4 格式", &[])
                } else {
                    (audio.label(), &[])
                }
            }
            Self::KeyMouseHud => {
                if show_input_hud {
                    ("键鼠实时提示：已开启", &[])
                } else {
                    ("键鼠实时提示：已关闭", &[])
                }
            }
            Self::RecordToggle => match phase {
                RecordPhase::Idle => ("开始录制", &[]),
                RecordPhase::Countdown(_) => ("取消倒计时", &[]),
                RecordPhase::Recording | RecordPhase::Paused => ("停止并保存", &[]),
            },
            Self::PauseToggle => match phase {
                RecordPhase::Paused => ("继续录制", &[]),
                _ => ("暂停录制", &[]),
            },
            Self::Cancel => ("取消", &["Esc"]),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct RecordBtnRect {
    pub(super) kind: RecordBtn,
    pub(super) rect: PhysicalRect,
}

pub(super) struct RecordBarLayout {
    pub(super) m: ToolbarTheme,
    pub(super) width: i32,
    pub(super) grip_rect: PhysicalRect,
    pub(super) divider_x: i32,
    pub(super) buttons: [RecordBtnRect; 8],
}

impl RecordBarLayout {
    pub(super) fn compute(scale: f32) -> Self {
        let m = ToolbarTheme::for_scale(scale);
        let s = m.scale;
        let div_w = m.divider_w;
        let timer_w = (68.0 * s).round() as i32;
        let fmt_w = (52.0 * s).round() as i32;
        let fps_w = (62.0 * s).round() as i32;
        let by = m.pad_y;

        let mut cx = m.pad_x;
        let grip_rect = PhysicalRect::new(cx, by, m.grip_w as u32, m.btn_size as u32);
        cx += m.grip_w + m.gap;

        let timer_rect = PhysicalRect::new(cx, by, timer_w as u32, m.btn_size as u32);
        cx += timer_w + m.gap;

        let fmt_rect = PhysicalRect::new(cx, by, fmt_w as u32, m.btn_size as u32);
        cx += fmt_w + m.gap;

        let fps_rect = PhysicalRect::new(cx, by, fps_w as u32, m.btn_size as u32);
        cx += fps_w + m.gap;

        let audio_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size + m.gap;

        let hud_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size + m.gap;

        let record_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size + m.gap;

        let pause_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size;

        let divider_x = cx + div_w / 2;
        cx += div_w;

        let cancel_rect = PhysicalRect::new(cx, by, m.btn_size as u32, m.btn_size as u32);
        cx += m.btn_size;

        Self {
            m,
            width: cx + m.pad_x,
            grip_rect,
            divider_x,
            buttons: [
                RecordBtnRect {
                    kind: RecordBtn::TimerDelay,
                    rect: timer_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::Format,
                    rect: fmt_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::Fps,
                    rect: fps_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::Audio,
                    rect: audio_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::KeyMouseHud,
                    rect: hud_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::RecordToggle,
                    rect: record_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::PauseToggle,
                    rect: pause_rect,
                },
                RecordBtnRect {
                    kind: RecordBtn::Cancel,
                    rect: cancel_rect,
                },
            ],
        }
    }

    pub(super) fn hit_button(&self, pt: PhysicalPoint) -> Option<RecordBtnRect> {
        self.buttons.iter().copied().find(|b| b.rect.contains(pt))
    }

    pub(super) fn button_rect(&self, kind: RecordBtn) -> PhysicalRect {
        self.buttons
            .iter()
            .find(|b| b.kind == kind)
            .map(|b| b.rect)
            .unwrap_or_default()
    }
}

/// 供渲染函数消费的只读工具栏快照，避免渲染层直接耦合会话控制状态。
pub(super) struct RecordBarRenderView {
    pub(super) phase: RecordPhase,
    pub(super) delay_idx: usize,
    pub(super) format_idx: usize,
    pub(super) fps_idx: usize,
    pub(super) audio_idx: usize,
    pub(super) show_input_hud: bool,
    pub(super) elapsed_secs: u32,
    pub(super) hovered: Option<RecordBtn>,
    pub(super) active_popup: Option<RecordPopupKind>,
}

pub(super) fn render_record_bar(
    layout: &RecordBarLayout,
    view: &RecordBarRenderView,
    bar_bgra: &mut [u8],
    fonts: &FontSet,
    hdc: HDC,
) {
    let m = layout.m;
    let w = layout.width;
    let h = m.bar_h;
    let s = m.scale;

    let mut texts = Vec::with_capacity(4);
    {
        let mut surface = Surface::new(w as usize, h as usize, bar_bgra);
        draw_toolbar_shell(&mut surface, w, h, layout.grip_rect, m);
        draw_toolbar_divider(&mut surface, layout.divider_x, h, s);

        for btn in layout.buttons {
            let hovered = view.hovered == Some(btn.kind);
            let is = m.icon_scale;
            let bcx = btn.rect.x as f32 + btn.rect.width as f32 * 0.5;
            let bcy = btn.rect.y as f32 + btn.rect.height as f32 * 0.5;

            match btn.kind {
                RecordBtn::TimerDelay => {
                    let popup_open = view.active_popup == Some(RecordPopupKind::Delay);
                    draw_toolbar_button_bg(
                        &mut surface,
                        btn.rect,
                        popup_open,
                        hovered,
                        view.phase != RecordPhase::Idle,
                        m,
                    );
                    let label = match view.phase {
                        RecordPhase::Countdown(sec) => format!("-{sec}s"),
                        RecordPhase::Idle if DELAY_PRESETS[view.delay_idx] > 0 => {
                            format!("-{}s", DELAY_PRESETS[view.delay_idx])
                        }
                        _ => format!(
                            "{:02}:{:02}",
                            view.elapsed_secs / 60,
                            view.elapsed_secs % 60
                        ),
                    };
                    let color = if matches!(view.phase, RecordPhase::Countdown(_)) {
                        DANGER
                    } else if popup_open {
                        ACCENT
                    } else {
                        TOOLBAR_ICON
                    };
                    texts.push(TextRun {
                        x: btn.rect.x,
                        y: btn.rect.y,
                        width: btn.rect.width as i32,
                        height: btn.rect.height as i32,
                        text: label,
                        style: TextStyle::UiValue,
                        align: TextAlign::Center,
                        color,
                    });
                }
                RecordBtn::Format => {
                    let popup_open = view.active_popup == Some(RecordPopupKind::Format);
                    draw_toolbar_button_bg(
                        &mut surface,
                        btn.rect,
                        popup_open,
                        hovered,
                        view.phase != RecordPhase::Idle,
                        m,
                    );
                    let fmt = RecordFormat::ALL[view.format_idx];
                    let color = if view.phase != RecordPhase::Idle {
                        TEXT_HINT
                    } else if popup_open {
                        ACCENT
                    } else {
                        TOOLBAR_ICON
                    };
                    texts.push(TextRun {
                        x: btn.rect.x,
                        y: btn.rect.y,
                        width: btn.rect.width as i32,
                        height: btn.rect.height as i32,
                        text: fmt.label().into(),
                        style: TextStyle::UiValue,
                        align: TextAlign::Center,
                        color,
                    });
                }
                RecordBtn::Fps => {
                    let popup_open = view.active_popup == Some(RecordPopupKind::Fps);
                    draw_toolbar_button_bg(
                        &mut surface,
                        btn.rect,
                        popup_open,
                        hovered,
                        view.phase != RecordPhase::Idle,
                        m,
                    );
                    let fps = FPS_PRESETS[view.fps_idx];
                    let color = if view.phase != RecordPhase::Idle {
                        TEXT_HINT
                    } else if popup_open {
                        ACCENT
                    } else {
                        TOOLBAR_ICON
                    };
                    texts.push(TextRun {
                        x: btn.rect.x,
                        y: btn.rect.y,
                        width: btn.rect.width as i32,
                        height: btn.rect.height as i32,
                        text: format!("{fps}FPS"),
                        style: TextStyle::UiValue,
                        align: TextAlign::Center,
                        color,
                    });
                }
                RecordBtn::Audio => {
                    let fmt = RecordFormat::ALL[view.format_idx];
                    let disabled = view.phase != RecordPhase::Idle || fmt == RecordFormat::Gif;
                    let audio = AudioSource::ALL[view.audio_idx];
                    let active = !disabled && audio != AudioSource::None;
                    let popup_open = view.active_popup == Some(RecordPopupKind::Audio);
                    draw_toolbar_button_bg(
                        &mut surface,
                        btn.rect,
                        active || popup_open,
                        hovered,
                        disabled,
                        m,
                    );
                    let ic = toolbar_icon_color(active || popup_open, disabled);
                    draw_audio_icon(&mut surface, bcx, bcy, is, active, ic);
                }
                RecordBtn::KeyMouseHud => {
                    let active = view.show_input_hud;
                    draw_toolbar_button_bg(&mut surface, btn.rect, active, hovered, false, m);
                    let ic = toolbar_icon_color(active, false);
                    draw_keyboard_icon(&mut surface, bcx, bcy, toolbar_icon_box_px(is), ic);
                }
                RecordBtn::RecordToggle => {
                    let is_active =
                        matches!(view.phase, RecordPhase::Recording | RecordPhase::Paused);
                    if is_active {
                        surface.fill_rounded_rect(btn.rect, m.btn_radius, DANGER_SOFT);
                    } else {
                        draw_toolbar_button_bg(&mut surface, btn.rect, false, hovered, false, m);
                    }
                    draw_record_toggle_icon(&mut surface, bcx, bcy, is, is_active, DANGER);
                }
                RecordBtn::PauseToggle => {
                    let enabled =
                        matches!(view.phase, RecordPhase::Recording | RecordPhase::Paused);
                    let paused = view.phase == RecordPhase::Paused;
                    draw_toolbar_button_bg(&mut surface, btn.rect, paused, hovered, !enabled, m);
                    let icon_color = toolbar_icon_color(paused, !enabled);
                    draw_pause_toggle_icon(&mut surface, bcx, bcy, is, paused, icon_color);
                }
                RecordBtn::Cancel => {
                    draw_toolbar_button_bg(&mut surface, btn.rect, false, hovered, false, m);
                    draw_toolbar_icon(
                        &mut surface,
                        ToolbarAction::Cancel,
                        bcx,
                        bcy,
                        is,
                        TOOLBAR_ICON,
                    );
                }
            }
        }
    }

    blit_surface_with_texts(hdc, w, h, bar_bgra, fonts, &texts);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_record_popup(
    popup_hwnd: HWND,
    kind: RecordPopupKind,
    placement: &PopoverPlacement,
    format: RecordFormat,
    selected: usize,
    hovered: Option<usize>,
    fonts: &FontSet,
    scale: f32,
) {
    let spec = PopoverMenuSpec {
        title: kind.title(),
        items: kind.items_for(format),
        selected,
        hovered,
    };
    render_popover_menu_layered(popup_hwnd, placement, &spec, fonts, scale);
}
