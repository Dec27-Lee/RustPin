use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Once;

use rustpin_core::{CapturedFrame, PhysicalPoint, PhysicalRect, Rgba};
use rustpin_ocr::{
    auto_target_lang, AiTranslator, AiTranslatorConfig, FreeWebTranslator, OcrConfig, OcrLine,
    OcrManager, OcrProviderKind, OcrResult, TranslateRequest, Translator,
};
use rustpin_platform::{write_text_to_clipboard, PlatformError};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, DeleteObject, EndPaint, GetStockObject, InvalidateRect, SetBkColor,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    FF_DONTCARE, FW_NORMAL, HDC, HFONT, OUT_DEFAULT_PRECIS, PAINTSTRUCT, WHITE_BRUSH,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics,
    GetWindowLongPtrW, MoveWindow, PostMessageW, RegisterClassW, SendMessageW, SetWindowLongPtrW,
    SetWindowTextW, ShowWindow, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_READONLY, GWLP_USERDATA, HTCLIENT, MINMAXINFO, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOW,
    WM_CTLCOLORSTATIC, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SETFONT,
    WM_SIZE, WM_USER, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE, WS_VSCROLL,
};

use crate::floating_ui::{
    apply_cursor, apply_window_app_icon, blit_surface_with_texts, draw_modern_button,
    draw_panel_card, mouse_point, track_mouse_leave, window_scale_factor, ButtonStyle,
    ButtonVariant, CursorKind, WM_MOUSELEAVE,
};
use crate::render::Surface;
use crate::text::{FontSet, TextAlign, TextRun, TextStyle};
use crate::theme::{
    PanelTheme, ACCENT, DANGER, PANEL_CANVAS_BG, SUCCESS_SOFT, SUCCESS_TEXT, TEXT_HINT,
    TOOLBAR_BORDER, TOOLBAR_ICON, WHITE,
};

const WM_OCR_DONE: u32 = WM_USER + 41;
const WM_TRANS_READY: u32 = WM_USER + 42;

static REGISTER_CLASS: Once = Once::new();
static ACTIVE_TRANSLATE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// 返回当前处于打开状态的文字识别/翻译窗口数量。
pub fn active_count() -> usize {
    ACTIVE_TRANSLATE_COUNT.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BtnId {
    CopySelection,
    ToggleTranslate,
    ToggleOverlay,
    ToggleCompare,
    CardCopySource,
    CardCopyTrans,
}

#[derive(Clone, Copy)]
struct BtnHit {
    id: BtnId,
    rect: PhysicalRect,
}

struct SelectableWord {
    line_idx: usize,
    text: String,
    img_bounds: PhysicalRect,
}

struct OcrPayload {
    provider: String,
    result: Result<OcrResult, String>,
}

struct TransPayload {
    full_translated: String,
    line_translations: Vec<String>,
}

struct TranslateWinState {
    scale: f32,
    width: i32,
    height: i32,
    fonts: FontSet,
    edit_font: HFONT,
    source_edit: HWND,
    trans_edit: HWND,
    bgra: Vec<u8>,
    frame: CapturedFrame,
    ocr_config: OcrConfig,
    img_rect: PhysicalRect,
    provider: String,
    ocr_loading: bool,
    trans_loading: bool,
    ocr_error: Option<String>,
    lines: Vec<OcrLine>,
    words: Vec<SelectableWord>,
    selected_words: Vec<bool>,
    drag_anchor: Option<PhysicalPoint>,
    drag_current: Option<PhysicalPoint>,
    hovered_word: Option<usize>,
    hovered_btn: Option<BtnId>,
    tracking: bool,
    show_compare_pane: bool,
    show_translation_pane: bool,
    show_translation_overlay: bool,
    source_full_text: String,
    full_translated: String,
    line_translations: Vec<String>,
    toast: Option<&'static str>,
    btns: Vec<BtnHit>,
}

fn map_img_to_client(
    img_rect: PhysicalRect,
    frame_w: u32,
    frame_h: u32,
    r: PhysicalRect,
) -> PhysicalRect {
    if frame_w == 0 || frame_h == 0 {
        return PhysicalRect::default();
    }
    let sx = img_rect.width as f32 / frame_w as f32;
    let sy = img_rect.height as f32 / frame_h as f32;
    PhysicalRect::new(
        img_rect.x + (r.x as f32 * sx).floor() as i32,
        img_rect.y + (r.y as f32 * sy).floor() as i32,
        ((r.width as f32 * sx).ceil() as u32).max(2),
        ((r.height as f32 * sy).ceil() as u32).max(2),
    )
}

impl TranslateWinState {
    fn img_to_client(&self, r: PhysicalRect) -> PhysicalRect {
        map_img_to_client(self.img_rect, self.frame.width(), self.frame.height(), r)
    }

    fn hit_word(&self, pt: PhysicalPoint) -> Option<usize> {
        self.words.iter().enumerate().find_map(|(i, w)| {
            let cr = self.img_to_client(w.img_bounds);
            let padded = PhysicalRect::new(cr.x - 2, cr.y - 2, cr.width + 4, cr.height + 4);
            padded.contains(pt).then_some(i)
        })
    }

    fn has_selection(&self) -> bool {
        self.selected_words.iter().any(|&s| s)
    }

    fn selected_text(&self) -> String {
        if self.words.is_empty() {
            return self.source_full_text.clone();
        }
        let any_sel = self.has_selection();
        let mut out = String::new();
        let mut last_line: Option<usize> = None;
        let mut last_ascii = false;
        for (i, w) in self.words.iter().enumerate() {
            if any_sel && !self.selected_words.get(i).copied().unwrap_or(false) {
                continue;
            }
            if let Some(prev) = last_line {
                if prev != w.line_idx {
                    out.push('\n');
                } else {
                    let cur_ascii = w.text.chars().next().is_some_and(|c| c.is_ascii());
                    if last_ascii && cur_ascii {
                        out.push(' ');
                    }
                }
            }
            out.push_str(&w.text);
            last_line = Some(w.line_idx);
            last_ascii = w.text.chars().last().is_some_and(|c| c.is_ascii());
        }
        out
    }

    fn update_drag_selection(&mut self) {
        let (Some(a), Some(b)) = (self.drag_anchor, self.drag_current) else {
            return;
        };
        let drag_rc = PhysicalRect::from_points(a, b);
        let start_idx = self.hit_word(a);
        let end_idx = self.hit_word(b);
        let range = match (start_idx, end_idx) {
            (Some(i), Some(j)) => Some(i.min(j)..=i.max(j)),
            _ => None,
        };
        let img_rect = self.img_rect;
        let fw = self.frame.width();
        let fh = self.frame.height();
        for (i, sel) in self.selected_words.iter_mut().enumerate() {
            let in_range = range.as_ref().is_some_and(|r| r.contains(&i));
            let in_box = map_img_to_client(img_rect, fw, fh, self.words[i].img_bounds)
                .intersect(&drag_rc)
                .is_some();
            *sel = in_range || in_box;
        }
    }

    fn select_all(&mut self) {
        self.selected_words.fill(true);
    }

    /// 纯几何计算右侧「原文 / 译文对照栏」布局（译文默认隐藏，开启时再一分为二）。
    fn compute_compare_layout(&self) -> Option<(i32, PhysicalRect, Option<PhysicalRect>)> {
        if !self.show_compare_pane {
            return None;
        }
        let s = self.scale;
        let footer_h = (64.0 * s).round() as i32;
        let pane_w = ((self.width as f32 * 0.38).round() as i32)
            .clamp((280.0 * s).round() as i32, (420.0 * s).round() as i32);
        let pane_x = (self.width - pane_w).max(200);
        let pad = (14.0 * s).round() as i32;
        let gap = (12.0 * s).round() as i32;
        let card_w = (pane_w - pad * 2).max(120);
        let full_h = (self.height - footer_h - pad * 2).max(160);

        if !self.show_translation_pane {
            let card1 = PhysicalRect::new(pane_x + pad, pad, card_w as u32, full_h as u32);
            return Some((pane_x, card1, None));
        }

        let avail_h = (full_h - gap).max(160);
        let card_h = avail_h / 2;
        let card1 = PhysicalRect::new(pane_x + pad, pad, card_w as u32, card_h as u32);
        let card2 = PhysicalRect::new(
            pane_x + pad,
            pad + card_h + gap,
            card_w as u32,
            (avail_h - card_h) as u32,
        );
        Some((pane_x, card1, Some(card2)))
    }

    /// 仅在窗口初始化、尺寸变化或切换对照/译文开关时同步无边框编辑框位置。
    fn sync_compare_edits(&self) {
        let Some((_, card1, card2_opt)) = self.compute_compare_layout() else {
            unsafe {
                let _ = ShowWindow(self.source_edit, SW_HIDE);
                let _ = ShowWindow(self.trans_edit, SW_HIDE);
            }
            return;
        };
        let s = self.scale;
        let hdr_h = (36.0 * s).round() as i32;
        let inner_pad = (12.0 * s).round() as i32;
        unsafe {
            let _ = MoveWindow(
                self.source_edit,
                card1.x + inner_pad,
                card1.y + hdr_h,
                (card1.width as i32 - inner_pad * 2).max(40),
                (card1.height as i32 - hdr_h - inner_pad).max(30),
                true,
            );
            let _ = ShowWindow(self.source_edit, SW_SHOW);
            if let Some(card2) = card2_opt {
                let _ = MoveWindow(
                    self.trans_edit,
                    card2.x + inner_pad,
                    card2.y + hdr_h,
                    (card2.width as i32 - inner_pad * 2).max(40),
                    (card2.height as i32 - hdr_h - inner_pad).max(30),
                    true,
                );
                let _ = ShowWindow(self.trans_edit, SW_SHOW);
            } else {
                let _ = ShowWindow(self.trans_edit, SW_HIDE);
            }
        }
    }
}

/// 打开「左：原图划选复制 / 右：原文与译文对照栏」双栏交互浮窗。
pub fn spawn_translate_window(
    frame: CapturedFrame,
    ocr_config: OcrConfig,
) -> Result<(), PlatformError> {
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let class_name = w!("RustPin.TranslateWindow");

    REGISTER_CLASS.call_once(|| unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(translate_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);
    });

    let sx = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sy = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let scale = window_scale_factor(HWND::default());
    let footer_h = (64.0 * scale).round() as i32;
    let compare_w = (330.0 * scale).round() as i32;
    let pad = (20.0 * scale).round() as i32;
    let max_w = ((sx as f32 * 0.86).round() as i32).max(760);
    let max_h = ((sy as f32 * 0.82).round() as i32).max(460);
    let min_w = (820.0 * scale).round() as i32;
    let min_h = (480.0 * scale).round() as i32;

    let want_w = (frame.width() as i32 + compare_w + pad * 2 + 24).clamp(min_w, max_w);
    let want_h = (frame.height() as i32 + pad * 2 + footer_h + 44).clamp(min_h, max_h);
    let x = ((sx - want_w) / 2).max(16);
    let y = ((sy - want_h) / 2).max(16);

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            class_name,
            w!("RustPin 文字识别与翻译 · 识别中..."),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE,
            x,
            y,
            want_w,
            want_h,
            None,
            None,
            hinstance,
            None,
        )?
    };
    apply_window_app_icon(hwnd);

    let scale = window_scale_factor(hwnd);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let cw = (rc.right - rc.left).max(1);
    let ch = (rc.bottom - rc.top).max(1);

    let edit_font = unsafe {
        CreateFontW(
            -(14.5 * scale).round() as i32,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Microsoft YaHei UI"),
        )
    };
    let edit_style = WS_CHILD
        | WS_VISIBLE
        | WS_VSCROLL
        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
            (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
        );

    let (source_edit, trans_edit) = unsafe {
        let e1 = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            w!("正在识别图中文字..."),
            edit_style,
            0,
            0,
            100,
            100,
            hwnd,
            None,
            hinstance,
            None,
        )?;
        let e2 = CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            w!("等待翻译..."),
            edit_style,
            0,
            0,
            100,
            100,
            hwnd,
            None,
            hinstance,
            None,
        )?;
        SendMessageW(e1, WM_SETFONT, WPARAM(edit_font.0 as usize), LPARAM(1));
        SendMessageW(e2, WM_SETFONT, WPARAM(edit_font.0 as usize), LPARAM(1));
        (e1, e2)
    };

    let frame_for_ocr = frame.clone();
    let ocr_config_for_thread = ocr_config.clone();
    let state = Box::new(TranslateWinState {
        scale,
        width: cw,
        height: ch,
        fonts: FontSet::new(scale),
        edit_font,
        source_edit,
        trans_edit,
        bgra: vec![0u8; (cw as usize) * (ch as usize) * 4],
        frame,
        ocr_config,
        img_rect: PhysicalRect::default(),
        provider: String::new(),
        ocr_loading: true,
        trans_loading: false,
        ocr_error: None,
        lines: Vec::new(),
        words: Vec::new(),
        selected_words: Vec::new(),
        drag_anchor: None,
        drag_current: None,
        hovered_word: None,
        hovered_btn: None,
        tracking: false,
        show_compare_pane: true,
        show_translation_pane: false,
        show_translation_overlay: false,
        source_full_text: String::new(),
        full_translated: String::new(),
        line_translations: Vec::new(),
        toast: None,
        btns: Vec::with_capacity(8),
    });
    state.sync_compare_edits();

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        ACTIVE_TRANSLATE_COUNT.fetch_add(1, Ordering::Relaxed);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = InvalidateRect(hwnd, None, false);
    }

    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let ocr = OcrManager::new(ocr_config_for_thread);
        let configured_name = ocr.active_engine().name().to_string();
        match ocr.recognize_with_provider(&frame_for_ocr) {
            Ok((res, used_provider)) => {
                let payload = Box::into_raw(Box::new(OcrPayload {
                    provider: used_provider,
                    result: Ok(res),
                }));
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut _),
                        WM_OCR_DONE,
                        WPARAM(0),
                        LPARAM(payload as isize),
                    );
                }
            }
            Err(e) => {
                let payload = Box::into_raw(Box::new(OcrPayload {
                    provider: configured_name,
                    result: Err(e.to_string()),
                }));
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut _),
                        WM_OCR_DONE,
                        WPARAM(0),
                        LPARAM(payload as isize),
                    );
                }
            }
        }
    });

    Ok(())
}

/// 按需启动后台翻译（仅当用户主动点击「显示译文」或「译文覆盖」时触发）。
fn trigger_translation_if_needed(hwnd: HWND, st: &mut TranslateWinState) {
    if st.trans_loading || !st.full_translated.is_empty() || st.source_full_text.trim().is_empty() {
        return;
    }
    st.trans_loading = true;
    unsafe {
        let _ = SetWindowTextW(st.trans_edit, w!("正在翻译..."));
    }

    let hwnd_raw = hwnd.0 as isize;
    let ocr_config = st.ocr_config.clone();
    let full_text = st.source_full_text.clone();
    let line_texts: Vec<String> = st.lines.iter().map(|l| l.text.clone()).collect();

    std::thread::spawn(move || {
        let prefer_ai_trans = ocr_config.provider == OcrProviderKind::AiVision;
        let ai_translator = AiTranslator::new(AiTranslatorConfig {
            protocol: ocr_config.ai_vision.protocol,
            endpoint: ocr_config.ai_vision.endpoint.clone(),
            api_key: ocr_config.ai_vision.api_key.clone(),
            model: ocr_config.ai_vision.model.clone(),
        });
        let target = auto_target_lang(&full_text);
        let req = TranslateRequest {
            text: full_text,
            source_lang: "auto".into(),
            target_lang: target.into(),
        };
        let web_translator = FreeWebTranslator;
        let used_ai = prefer_ai_trans && ai_translator.is_available();
        let full_translated = if used_ai {
            ai_translator
                .translate(&req)
                .or_else(|_| web_translator.translate(&req))
                .unwrap_or_else(|e| format!("翻译失败：{e}"))
        } else {
            web_translator
                .translate(&req)
                .or_else(|e| {
                    if ai_translator.is_available() {
                        ai_translator.translate(&req)
                    } else {
                        Err(e)
                    }
                })
                .unwrap_or_else(|e| format!("翻译失败：{e}"))
        };

        let mut line_translations: Vec<String> =
            full_translated.lines().map(ToOwned::to_owned).collect();
        if !used_ai && line_translations.len() != line_texts.len() && line_texts.len() <= 16 {
            line_translations = line_texts
                .iter()
                .map(|lt| {
                    web_translator
                        .translate(&TranslateRequest {
                            text: lt.clone(),
                            source_lang: "auto".into(),
                            target_lang: target.into(),
                        })
                        .unwrap_or_else(|_| lt.clone())
                })
                .collect();
        }

        let tp = Box::into_raw(Box::new(TransPayload {
            full_translated,
            line_translations,
        }));
        unsafe {
            let _ = PostMessageW(
                HWND(hwnd_raw as *mut _),
                WM_TRANS_READY,
                WPARAM(0),
                LPARAM(tp as isize),
            );
        }
    });
}

fn blit_scaled_frame(
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
    frame: &CapturedFrame,
    rc: PhysicalRect,
) {
    let sw = frame.width() as usize;
    let sh = frame.height() as usize;
    let dw = rc.width as usize;
    let dh = rc.height as usize;
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    for y in 0..dh {
        let py = rc.y + y as i32;
        if py < 0 || py >= dst_h as i32 {
            continue;
        }
        let sy = (y * sh / dh).min(sh - 1);
        let src_row = sy * sw * 4;
        let dst_row = py as usize * dst_w * 4;
        for x in 0..dw {
            let px = rc.x + x as i32;
            if px < 0 || px >= dst_w as i32 {
                continue;
            }
            let sx = (x * sw / dw).min(sw - 1);
            let s_off = src_row + sx * 4;
            let d_off = dst_row + px as usize * 4;
            dst[d_off] = frame.bgra[s_off];
            dst[d_off + 1] = frame.bgra[s_off + 1];
            dst[d_off + 2] = frame.bgra[s_off + 2];
            dst[d_off + 3] = 255;
        }
    }
}

fn render_translate_win(st: &mut TranslateWinState, hdc: HDC) {
    let w = st.width;
    let h = st.height;
    if w <= 0 || h <= 0 {
        return;
    }
    let need = (w as usize) * (h as usize) * 4;
    if st.bgra.len() != need {
        st.bgra.resize(need, 0);
    }

    let pt = PanelTheme::for_scale(st.scale);
    let s = pt.scale;
    let footer_h = (64.0 * s).round() as i32;
    let pad = (16.0 * s).round() as i32;
    let compare_layout = st.compute_compare_layout();
    let left_area_w = compare_layout.map(|(px, _, _)| px).unwrap_or(w);
    let stage_w = (left_area_w - pad * 2).max(60);
    let stage_h = (h - footer_h - pad * 2).max(60);

    let fw = st.frame.width().max(1) as f32;
    let fh = st.frame.height().max(1) as f32;
    let ratio = (stage_w as f32 / fw).min(stage_h as f32 / fh).min(1.0);
    let draw_w = ((fw * ratio).round() as i32).max(1);
    let draw_h = ((fh * ratio).round() as i32).max(1);
    let img_x = pad + (stage_w - draw_w) / 2;
    let img_y = pad + (stage_h - draw_h) / 2;
    st.img_rect = PhysicalRect::new(img_x, img_y, draw_w as u32, draw_h as u32);

    st.btns.clear();
    let mut texts = Vec::with_capacity(40);

    // 1. 铺底画布与左侧原图
    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);
        surface.fill_rect(0, 0, w, h, PANEL_CANVAS_BG);
        surface.draw_soft_shadow(st.img_rect, 6.0 * s, (3.0 * s).round() as i32);
    }
    blit_scaled_frame(&mut st.bgra, w as usize, h as usize, &st.frame, st.img_rect);

    // 2. 叠加原图文字选中高亮 / 右侧对照栏卡片 / 底部现代操作栏
    let img_rect = st.img_rect;
    let frame_w = st.frame.width();
    let frame_h = st.frame.height();
    let has_sel = st.has_selection();
    {
        let mut surface = Surface::new(w as usize, h as usize, &mut st.bgra);
        surface.stroke_rounded_rect(img_rect, 2.0, 1.0, TOOLBAR_BORDER);

        if st.show_translation_overlay && !st.full_translated.is_empty() {
            let has_line_boxes = st
                .lines
                .iter()
                .any(|l| l.bounds.width > 0 && l.bounds.height > 0);
            if has_line_boxes && st.line_translations.len() == st.lines.len() {
                for (line, trans) in st.lines.iter().zip(&st.line_translations) {
                    let cr = map_img_to_client(img_rect, frame_w, frame_h, line.bounds);
                    let box_rc = PhysicalRect::new(
                        cr.x - 3,
                        cr.y - 2,
                        (cr.width + 6).max(40),
                        (cr.height + 4).max((22.0 * s).round() as u32),
                    );
                    surface.fill_rounded_rect(box_rc, 4.0 * s, Rgba::new(0xFF, 0xFF, 0xFF, 0xEE));
                    surface.stroke_rounded_rect(box_rc, 4.0 * s, 1.0, TOOLBAR_BORDER);
                    texts.push(TextRun {
                        x: box_rc.x + 4,
                        y: box_rc.y,
                        width: (box_rc.width as i32 - 8).max(20),
                        height: box_rc.height as i32,
                        text: trans.clone(),
                        style: TextStyle::UiSemibold,
                        align: TextAlign::LeftEllipsis,
                        color: TOOLBAR_ICON,
                    });
                }
            }
        } else {
            for (i, w_item) in st.words.iter().enumerate() {
                let cr = map_img_to_client(img_rect, frame_w, frame_h, w_item.img_bounds);
                let is_sel = st.selected_words.get(i).copied().unwrap_or(false);
                let is_hov = st.hovered_word == Some(i);
                if is_sel {
                    surface.fill_rounded_rect(
                        cr,
                        3.0 * s,
                        Rgba {
                            a: 0x62,
                            ..crate::theme::ACCENT
                        },
                    );
                } else if is_hov {
                    surface.fill_rounded_rect(
                        cr,
                        3.0 * s,
                        Rgba {
                            a: 0x22,
                            ..crate::theme::ACCENT
                        },
                    );
                    surface.stroke_rounded_rect(
                        cr,
                        3.0 * s,
                        1.0,
                        Rgba {
                            a: 0x88,
                            ..crate::theme::ACCENT
                        },
                    );
                }
            }
            if let (Some(a), Some(b)) = (st.drag_anchor, st.drag_current) {
                let drag_rc = PhysicalRect::from_points(a, b);
                if drag_rc.width > 3 || drag_rc.height > 3 {
                    surface.stroke_rounded_rect(drag_rc, 2.0, 1.0, ACCENT);
                }
            }
        }

        // 右侧「原文 / 译文对照栏」白色圆角卡片外框（译文默认不显示）
        if let Some((pane_x, card1, card2_opt)) = compare_layout {
            surface.fill_rect(pane_x, 0, 1, h - footer_h, TOOLBAR_BORDER);
            let hdr_h = (34.0 * s).round() as i32;
            let mini_w = (54.0 * s).round() as i32;
            let mini_h = (24.0 * s).round() as i32;

            let mut cards = vec![(
                card1,
                "识别原文",
                BtnId::CardCopySource,
                !st.source_full_text.trim().is_empty(),
            )];
            if let Some(card2) = card2_opt {
                cards.push((
                    card2,
                    "翻译结果",
                    BtnId::CardCopyTrans,
                    !st.full_translated.trim().is_empty(),
                ));
            }
            for (card, title, btn_id, enabled) in cards {
                draw_panel_card(&mut surface, card, pt);
                surface.fill_rect(
                    card.x + (10.0 * s).round() as i32,
                    card.y + hdr_h,
                    (card.width as i32 - (20.0 * s).round() as i32).max(20),
                    1,
                    TOOLBAR_BORDER,
                );
                texts.push(TextRun {
                    x: card.x + (12.0 * s).round() as i32,
                    y: card.y,
                    width: (card.width as i32 - mini_w - (28.0 * s).round() as i32).max(60),
                    height: hdr_h,
                    text: title.into(),
                    style: TextStyle::UiBodySemibold,
                    align: TextAlign::Left,
                    color: TOOLBAR_ICON,
                });
                let brc = PhysicalRect::new(
                    card.right() - (10.0 * s).round() as i32 - mini_w,
                    card.y + (hdr_h - mini_h) / 2,
                    mini_w as u32,
                    mini_h as u32,
                );
                draw_modern_button(
                    &mut surface,
                    brc,
                    "复制",
                    ButtonStyle {
                        variant: ButtonVariant::Secondary,
                        hovered: st.hovered_btn == Some(btn_id),
                        disabled: !enabled,
                    },
                    pt,
                    &mut texts,
                );
                st.btns.push(BtnHit {
                    id: btn_id,
                    rect: brc,
                });
            }
        }

        // 底部统一白底操作栏
        let fy = h - footer_h;
        surface.fill_rect(0, fy, w, footer_h, WHITE);
        surface.fill_rect(0, fy, w, 1, TOOLBAR_BORDER);

        let b_gap = (8.0 * s).round() as i32;
        let by = fy + (footer_h - pt.btn_h) / 2;
        let has_words = !st.words.is_empty() || !st.source_full_text.trim().is_empty();

        let cmp_w = (94.0 * s).round() as i32;
        let ovl_w = (94.0 * s).round() as i32;
        let trans_w = (92.0 * s).round() as i32;
        let copy_w = (102.0 * s).round() as i32;

        let cmp_rc = PhysicalRect::new(w - pad - cmp_w, by, cmp_w as u32, pt.btn_h as u32);
        let ovl_rc = PhysicalRect::new(cmp_rc.x - b_gap - ovl_w, by, ovl_w as u32, pt.btn_h as u32);
        let trans_rc = PhysicalRect::new(
            ovl_rc.x - b_gap - trans_w,
            by,
            trans_w as u32,
            pt.btn_h as u32,
        );
        let copy_rc = PhysicalRect::new(
            trans_rc.x - b_gap - copy_w,
            by,
            copy_w as u32,
            pt.btn_h as u32,
        );

        let copy_label = if has_sel {
            "复制选中"
        } else {
            "复制全文"
        };
        let trans_label = if st.show_translation_pane {
            "隐藏译文"
        } else {
            "显示译文"
        };
        let ovl_label = if st.show_translation_overlay {
            "原图选字"
        } else {
            "译文覆盖"
        };
        let cmp_label = if st.show_compare_pane {
            "隐藏原文"
        } else {
            "显示原文"
        };

        draw_modern_button(
            &mut surface,
            copy_rc,
            copy_label,
            ButtonStyle {
                variant: ButtonVariant::Primary,
                hovered: st.hovered_btn == Some(BtnId::CopySelection),
                disabled: !has_words,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            trans_rc,
            trans_label,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered_btn == Some(BtnId::ToggleTranslate),
                disabled: !has_words,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            ovl_rc,
            ovl_label,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered_btn == Some(BtnId::ToggleOverlay),
                disabled: !has_words,
            },
            pt,
            &mut texts,
        );
        draw_modern_button(
            &mut surface,
            cmp_rc,
            cmp_label,
            ButtonStyle {
                variant: ButtonVariant::Secondary,
                hovered: st.hovered_btn == Some(BtnId::ToggleCompare),
                disabled: false,
            },
            pt,
            &mut texts,
        );

        st.btns.push(BtnHit {
            id: BtnId::CopySelection,
            rect: copy_rc,
        });
        st.btns.push(BtnHit {
            id: BtnId::ToggleTranslate,
            rect: trans_rc,
        });
        st.btns.push(BtnHit {
            id: BtnId::ToggleOverlay,
            rect: ovl_rc,
        });
        st.btns.push(BtnHit {
            id: BtnId::ToggleCompare,
            rect: cmp_rc,
        });

        // 左侧状态 / 错误原因 / 复制成功 Toast
        if let Some(toast) = st.toast {
            let tw = (156.0 * s).round() as i32;
            let th = (28.0 * s).round() as i32;
            let tr = PhysicalRect::new(pad, fy + (footer_h - th) / 2, tw as u32, th as u32);
            surface.fill_rounded_rect(tr, th as f32 * 0.5, SUCCESS_SOFT);
            texts.push(TextRun {
                x: tr.x,
                y: tr.y,
                width: tw,
                height: th,
                text: format!("✓ {toast}"),
                style: TextStyle::UiCaption,
                align: TextAlign::Center,
                color: SUCCESS_TEXT,
            });
        } else {
            let (status, color) = if st.ocr_loading {
                ("正在识别图中文字...".to_string(), TEXT_HINT)
            } else if let Some(err) = &st.ocr_error {
                (format!("识别失败：{err}"), DANGER)
            } else if st.lines.is_empty() {
                ("未在截图中识别到文字".to_string(), TEXT_HINT)
            } else {
                (
                    format!(
                        "已识别 {} 行 · 左侧原图拖拽划选或右侧直接复制",
                        st.lines.len()
                    ),
                    TEXT_HINT,
                )
            };
            texts.push(TextRun {
                x: pad,
                y: fy,
                width: (copy_rc.x - pad - (12.0 * s).round() as i32).max(60),
                height: footer_h,
                text: status,
                style: TextStyle::UiCaption,
                align: TextAlign::LeftEllipsis,
                color,
            });
        }
    }

    blit_surface_with_texts(hdc, w, h, &st.bgra, &st.fonts, &texts);
}

unsafe extern "system" fn translate_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TranslateWinState;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLORSTATIC => {
            // 让只读 EDIT 控件呈现纯白底色，无缝融入白色圆角对照卡片
            let hdc = HDC(wparam.0 as *mut _);
            SetBkColor(hdc, COLORREF(0x00FF_FFFF));
            SetTextColor(hdc, COLORREF(0x0029_231F));
            LRESULT(GetStockObject(WHITE_BRUSH).0 as isize)
        }
        WM_GETMINMAXINFO => {
            if !ptr.is_null() {
                let st = &*ptr;
                let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize.x = (660.0 * st.scale).round() as i32;
                mmi.ptMinTrackSize.y = (400.0 * st.scale).round() as i32;
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let nw = (lparam.0 & 0xFFFF) as i16 as i32;
                let nh = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if nw > 0 && nh > 0 {
                    st.width = nw;
                    st.height = nh;
                    st.sync_compare_edits();
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_OCR_DONE => {
            if lparam.0 != 0 {
                let payload = Box::from_raw(lparam.0 as *mut OcrPayload);
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    st.ocr_loading = false;
                    st.provider = payload.provider;
                    let title = HSTRING::from(format!("RustPin 文字识别与翻译 · {}", st.provider));
                    let _ = SetWindowTextW(hwnd, &title);
                    match payload.result {
                        Ok(res) => {
                            st.words.clear();
                            for (line_idx, line) in res.lines.iter().enumerate() {
                                if !line.words.is_empty() {
                                    for w_item in &line.words {
                                        st.words.push(SelectableWord {
                                            line_idx,
                                            text: w_item.text.clone(),
                                            img_bounds: w_item.bounds,
                                        });
                                    }
                                } else if line.bounds.width > 0 && line.bounds.height > 0 {
                                    st.words.push(SelectableWord {
                                        line_idx,
                                        text: line.text.clone(),
                                        img_bounds: line.bounds,
                                    });
                                }
                            }
                            st.selected_words = vec![false; st.words.len()];
                            st.source_full_text = res.full_text();
                            st.lines = res.lines;
                            st.ocr_error = None;
                            let src_display = if st.source_full_text.trim().is_empty() {
                                "未在选区内识别到文字。".to_string()
                            } else {
                                to_crlf(&st.source_full_text)
                            };
                            let _ = SetWindowTextW(st.source_edit, &HSTRING::from(src_display));
                            if st.source_full_text.trim().is_empty() {
                                let _ = SetWindowTextW(
                                    st.trans_edit,
                                    w!("请尝试放大选区或选择更清晰的文字区域。"),
                                );
                            }
                        }
                        Err(e) => {
                            st.ocr_error = Some(e.clone());
                            let hint = format!(
                                "识别失败：{e}\r\n\r\n排查建议：\r\n1. 打开托盘「设置中心 → 文字识别」\r\n2. 勾选「自动回退至 Windows 原生 OCR」或切换为 Windows 原生 OCR / AI 视觉模型 OCR"
                            );
                            let _ = SetWindowTextW(st.source_edit, &HSTRING::from(hint));
                            let _ = SetWindowTextW(st.trans_edit, w!(""));
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_TRANS_READY => {
            if lparam.0 != 0 {
                let tp = Box::from_raw(lparam.0 as *mut TransPayload);
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    st.trans_loading = false;
                    st.full_translated = tp.full_translated;
                    st.line_translations = tp.line_translations;
                    let _ =
                        SetWindowTextW(st.trans_edit, &HSTRING::from(to_crlf(&st.full_translated)));
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !ptr.is_null() {
                render_translate_win(&mut *ptr, hdc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let pt = mouse_point(lparam);
                if !st.tracking {
                    track_mouse_leave(hwnd);
                    st.tracking = true;
                }
                if st.drag_anchor.is_some() {
                    st.drag_current = Some(pt);
                    st.update_drag_selection();
                    let _ = InvalidateRect(hwnd, None, false);
                } else {
                    let next_btn = st.btns.iter().find(|b| b.rect.contains(pt)).map(|b| b.id);
                    let next_word = if next_btn.is_none() && !st.show_translation_overlay {
                        st.hit_word(pt)
                    } else {
                        None
                    };
                    if next_btn != st.hovered_btn || next_word != st.hovered_word {
                        let prev_btn = st.hovered_btn;
                        let word_changed = next_word != st.hovered_word;
                        st.hovered_btn = next_btn;
                        st.hovered_word = next_word;
                        if word_changed {
                            let _ = InvalidateRect(hwnd, None, false);
                        } else {
                            // 仅按钮悬停态变化时局部重绘按钮区域，不重刷文字与原图，彻底消除闪烁
                            for target_id in [prev_btn, next_btn].into_iter().flatten() {
                                if let Some(hit) = st.btns.iter().find(|b| b.id == target_id) {
                                    let rc = RECT {
                                        left: hit.rect.x - 2,
                                        top: hit.rect.y - 2,
                                        right: hit.rect.right() + 2,
                                        bottom: hit.rect.bottom() + 2,
                                    };
                                    let _ = InvalidateRect(hwnd, Some(&rc), false);
                                }
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                st.tracking = false;
                let prev_btn = st.hovered_btn.take();
                let prev_word = st.hovered_word.take();
                if prev_word.is_some() {
                    let _ = InvalidateRect(hwnd, None, false);
                } else if let Some(btn_id) = prev_btn {
                    if let Some(hit) = st.btns.iter().find(|b| b.id == btn_id) {
                        let rc = RECT {
                            left: hit.rect.x - 2,
                            top: hit.rect.y - 2,
                            right: hit.rect.right() + 2,
                            bottom: hit.rect.bottom() + 2,
                        };
                        let _ = InvalidateRect(hwnd, Some(&rc), false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_test = (lparam.0 & 0xFFFF) as u32;
            if !ptr.is_null() && wparam.0 == hwnd.0 as usize && hit_test == HTCLIENT {
                let st = &*ptr;
                let kind = if st.hovered_btn.is_some() {
                    CursorKind::Hand
                } else if st.drag_anchor.is_some() || st.hovered_word.is_some() {
                    CursorKind::IBeam
                } else {
                    CursorKind::Arrow
                };
                if apply_cursor(kind) {
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDBLCLK => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let pt = mouse_point(lparam);
                if !st.show_translation_overlay {
                    if let Some(wi) = st.hit_word(pt) {
                        let line_idx = st.words[wi].line_idx;
                        for (i, sel) in st.selected_words.iter_mut().enumerate() {
                            *sel = st.words[i].line_idx == line_idx;
                        }
                        st.toast = None;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let pt = mouse_point(lparam);
                if let Some(btn) = st.btns.iter().find(|b| b.rect.contains(pt)).map(|b| b.id) {
                    match btn {
                        BtnId::CopySelection => {
                            let text = st.selected_text();
                            if !text.trim().is_empty() && write_text_to_clipboard(&text).is_ok() {
                                st.toast = Some(if st.has_selection() {
                                    "已复制选中文字"
                                } else {
                                    "已复制全部原文"
                                });
                            }
                        }
                        BtnId::CardCopySource => {
                            if !st.source_full_text.trim().is_empty()
                                && write_text_to_clipboard(&st.source_full_text).is_ok()
                            {
                                st.toast = Some("已复制识别原文");
                            }
                        }
                        BtnId::ToggleTranslate => {
                            if !st.source_full_text.trim().is_empty() {
                                st.show_translation_pane = !st.show_translation_pane;
                                if st.show_translation_pane {
                                    st.show_compare_pane = true;
                                    trigger_translation_if_needed(hwnd, st);
                                }
                                st.sync_compare_edits();
                                st.toast = None;
                            }
                        }
                        BtnId::CardCopyTrans => {
                            if !st.full_translated.trim().is_empty()
                                && write_text_to_clipboard(&st.full_translated).is_ok()
                            {
                                st.toast = Some("已复制翻译结果");
                            }
                        }
                        BtnId::ToggleOverlay => {
                            if !st.source_full_text.trim().is_empty() {
                                st.show_translation_overlay = !st.show_translation_overlay;
                                if st.show_translation_overlay {
                                    trigger_translation_if_needed(hwnd, st);
                                }
                                st.toast = None;
                            }
                        }
                        BtnId::ToggleCompare => {
                            st.show_compare_pane = !st.show_compare_pane;
                            st.sync_compare_edits();
                            st.toast = None;
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                } else if !st.show_translation_overlay && st.img_rect.contains(pt) {
                    st.toast = None;
                    st.selected_words.fill(false);
                    st.drag_anchor = Some(pt);
                    st.drag_current = Some(pt);
                    st.update_drag_selection();
                    SetCapture(hwnd);
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                if st.drag_anchor.is_some() {
                    let _ = ReleaseCapture();
                    st.drag_anchor = None;
                    st.drag_current = None;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl_down = GetKeyState(VK_CONTROL.0 as i32) < 0;
            if !ptr.is_null() {
                let st = &mut *ptr;
                if vk == VK_ESCAPE.0 {
                    let _ = DestroyWindow(hwnd);
                } else if ctrl_down && vk == b'C' as u16 {
                    let text = st.selected_text();
                    if !text.trim().is_empty() && write_text_to_clipboard(&text).is_ok() {
                        st.toast = Some(if st.has_selection() {
                            "已复制选中文字"
                        } else {
                            "已复制全部原文"
                        });
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                } else if ctrl_down && vk == b'A' as u16 {
                    st.show_translation_overlay = false;
                    st.select_all();
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if !ptr.is_null() {
                let st = Box::from_raw(ptr);
                let _ = DeleteObject(st.edit_font);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                ACTIVE_TRANSLATE_COUNT.fetch_sub(1, Ordering::Relaxed);
                crate::memory::reclaim_after_transient_close();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn to_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}
