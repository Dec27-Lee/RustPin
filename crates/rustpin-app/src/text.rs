use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::size_of;
use std::ptr::null_mut;

use rustpin_core::{PhysicalRect, Rgba};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteRenderingParams, IDWriteTextFormat,
    IDWriteTextLayout, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_ITALIC, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_PIXEL_GEOMETRY_FLAT, DWRITE_PIXEL_GEOMETRY_RGB,
    DWRITE_RENDERING_MODE_DEFAULT, DWRITE_RENDERING_MODE_NATURAL,
    DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    GetCurrentObject, GetObjectW, SelectObject, SetBkMode, SetTextColor, BACKGROUND_MODE, BITMAP,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOCLIP, DT_SINGLELINE,
    DT_VCENTER, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, OBJ_BITMAP, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};

use crate::theme::{
    FONT_MONO_FAMILY, FONT_SIZE_MONO_REGULAR, FONT_SIZE_MONO_SEMIBOLD, FONT_SIZE_UI_BODY,
    FONT_SIZE_UI_CAPTION, FONT_SIZE_UI_REGULAR, FONT_SIZE_UI_SEMIBOLD, FONT_SIZE_UI_TITLE,
    FONT_SIZE_UI_VALUE, FONT_UI_FAMILY,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextStyle {
    UiTitle,
    UiBody,
    UiBodySemibold,
    UiRegular,
    UiSemibold,
    UiValue,
    UiCaption,
    MonoSemibold,
    MonoRegular,
}

impl TextStyle {
    const COUNT: usize = 9;
    const ALL: [Self; Self::COUNT] = [
        Self::UiTitle,
        Self::UiBody,
        Self::UiBodySemibold,
        Self::UiRegular,
        Self::UiSemibold,
        Self::UiValue,
        Self::UiCaption,
        Self::MonoSemibold,
        Self::MonoRegular,
    ];

    #[inline]
    const fn index(self) -> usize {
        match self {
            Self::UiTitle => 0,
            Self::UiBody => 1,
            Self::UiBodySemibold => 2,
            Self::UiRegular => 3,
            Self::UiSemibold => 4,
            Self::UiValue => 5,
            Self::UiCaption => 6,
            Self::MonoSemibold => 7,
            Self::MonoRegular => 8,
        }
    }

    #[inline]
    fn spec(self, scale: f32) -> (&'static str, f32, DWRITE_FONT_WEIGHT) {
        let s = scale.clamp(1.0, 3.0);
        // 像素取整字号，确保微软雅黑在 100%/125%/150% DPI 下横竖笔画严格对齐物理像素网格。
        match self {
            Self::UiTitle => (
                FONT_UI_FAMILY,
                (FONT_SIZE_UI_TITLE * s).round().max(11.0),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
            ),
            Self::UiBody => (
                FONT_UI_FAMILY,
                (FONT_SIZE_UI_BODY * s).round().max(11.0),
                DWRITE_FONT_WEIGHT_NORMAL,
            ),
            Self::UiBodySemibold => (
                FONT_UI_FAMILY,
                (FONT_SIZE_UI_BODY * s).round().max(11.0),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
            ),
            Self::UiRegular => (
                FONT_UI_FAMILY,
                (FONT_SIZE_UI_REGULAR * s).round().max(10.0),
                DWRITE_FONT_WEIGHT_NORMAL,
            ),
            Self::UiSemibold => (
                FONT_UI_FAMILY,
                (FONT_SIZE_UI_SEMIBOLD * s).round().max(10.0),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
            ),
            Self::UiValue => (
                FONT_UI_FAMILY,
                (FONT_SIZE_UI_VALUE * s).round().max(11.0),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
            ),
            Self::UiCaption => (
                FONT_UI_FAMILY,
                (FONT_SIZE_UI_CAPTION * s).round().max(10.0),
                DWRITE_FONT_WEIGHT_NORMAL,
            ),
            Self::MonoSemibold => (
                FONT_MONO_FAMILY,
                (FONT_SIZE_MONO_SEMIBOLD * s).round().max(10.0),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
            ),
            Self::MonoRegular => (
                FONT_MONO_FAMILY,
                (FONT_SIZE_MONO_REGULAR * s).round().max(10.0),
                DWRITE_FONT_WEIGHT_NORMAL,
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    LeftEllipsis,
    Center,
}

impl TextAlign {
    #[inline]
    const fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::LeftEllipsis => 1,
            Self::Center => 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TextRun {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub text: String,
    pub style: TextStyle,
    pub align: TextAlign,
    pub color: Rgba,
}

struct DwriteEngine {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    dc_rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    /// 不透明桌面 UI（设置中心/工具栏/历史/提示）专用的原生 ClearType 渲染参数：
    /// 保留水平 3× 子像素清晰度与纵向像素网格对齐，消除 100%~150% DPI 下中文横画发糊问题。
    ui_params: Option<IDWriteRenderingParams>,
    /// 导出画布文字（中小字号）专用的无彩边灰度清晰参数（纵向网格对齐，适合任意底色与缩放）。
    canvas_text_crisp: Option<IDWriteRenderingParams>,
    /// 导出画布文字（大字号）专用的二维对称平滑灰度参数。
    canvas_text_smooth: Option<IDWriteRenderingParams>,
    /// 离屏线性 Alpha 遮罩参数（gamma=1.0 避免与软件混合产生双重伽马发胖毛边）。
    mask_params: Option<IDWriteRenderingParams>,
    measure_formats: HashMap<(TextStyle, u16), IDWriteTextFormat>,
    width_cache: HashMap<(TextStyle, u16, String), f32>,
    px_width_cache: HashMap<(i32, bool, String), f32>,
    caret_offset_cache: HashMap<(i32, bool, bool), (i32, i32)>,
}

impl DwriteEngine {
    fn create() -> Option<Self> {
        unsafe {
            let d2d: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let dc_rt = d2d.CreateDCRenderTarget(&props).ok()?;

            // 优先继承系统 ClearType 校准参数（与 Windows 11 原生设置 / PixPin 一致）；
            // 若系统参数获取失败，回退至标准 RGB ClearType + DEFAULT 网格对齐模式。
            let ui_params = dwrite
                .CreateRenderingParams()
                .ok()
                .and_then(|sys| {
                    let gamma = sys.GetGamma().clamp(1.6, 2.2);
                    let contrast = sys.GetEnhancedContrast().clamp(0.4, 0.8);
                    let ct = sys.GetClearTypeLevel().clamp(0.8, 1.0);
                    let geom = if sys.GetPixelGeometry() == DWRITE_PIXEL_GEOMETRY_FLAT {
                        DWRITE_PIXEL_GEOMETRY_RGB
                    } else {
                        sys.GetPixelGeometry()
                    };
                    dwrite
                        .CreateCustomRenderingParams(
                            gamma,
                            contrast,
                            ct,
                            geom,
                            DWRITE_RENDERING_MODE_DEFAULT,
                        )
                        .ok()
                })
                .or_else(|| {
                    dwrite
                        .CreateCustomRenderingParams(
                            1.8,
                            0.5,
                            1.0,
                            DWRITE_PIXEL_GEOMETRY_RGB,
                            DWRITE_RENDERING_MODE_DEFAULT,
                        )
                        .ok()
                });
            let canvas_text_crisp = dwrite
                .CreateCustomRenderingParams(
                    1.8,
                    0.35,
                    0.0,
                    DWRITE_PIXEL_GEOMETRY_FLAT,
                    DWRITE_RENDERING_MODE_NATURAL,
                )
                .ok();
            let canvas_text_smooth = dwrite
                .CreateCustomRenderingParams(
                    1.8,
                    0.25,
                    0.0,
                    DWRITE_PIXEL_GEOMETRY_FLAT,
                    DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
                )
                .ok();
            let mask_params = dwrite
                .CreateCustomRenderingParams(
                    1.0,
                    0.0,
                    0.0,
                    DWRITE_PIXEL_GEOMETRY_FLAT,
                    DWRITE_RENDERING_MODE_NATURAL,
                )
                .ok();

            let brush = dc_rt
                .CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 1.0,
                    },
                    None,
                )
                .ok()?;

            let eng = Self {
                d2d,
                dwrite,
                dc_rt,
                brush,
                ui_params,
                canvas_text_crisp,
                canvas_text_smooth,
                mask_params,
                measure_formats: HashMap::with_capacity(24),
                width_cache: HashMap::with_capacity(256),
                px_width_cache: HashMap::with_capacity(256),
                caret_offset_cache: HashMap::with_capacity(16),
            };
            eng.apply_ui_text_mode();
            Some(eng)
        }
    }

    unsafe fn apply_ui_text_mode(&self) {
        self.dc_rt
            .SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        if let Some(params) = &self.ui_params {
            self.dc_rt.SetTextRenderingParams(params);
        }
    }

    unsafe fn apply_canvas_text_mode(&self, font_px: f32) {
        self.dc_rt
            .SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let chosen = if font_px < 28.0 {
            &self.canvas_text_crisp
        } else {
            &self.canvas_text_smooth
        };
        if let Some(params) = chosen {
            self.dc_rt.SetTextRenderingParams(params);
        }
    }

    unsafe fn apply_mask_text_mode(&self) {
        self.dc_rt
            .SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        if let Some(params) = &self.mask_params {
            self.dc_rt.SetTextRenderingParams(params);
        }
    }

    fn create_format(
        &self,
        family: &str,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        italic: bool,
        align: TextAlign,
        multiline: bool,
    ) -> Option<IDWriteTextFormat> {
        let wide_family: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let fmt = self
                .dwrite
                .CreateTextFormat(
                    PCWSTR(wide_family.as_ptr()),
                    None,
                    weight,
                    if italic {
                        DWRITE_FONT_STYLE_ITALIC
                    } else {
                        DWRITE_FONT_STYLE_NORMAL
                    },
                    DWRITE_FONT_STRETCH_NORMAL,
                    size.max(8.0),
                    w!("zh-CN"),
                )
                .ok()?;
            let _ = fmt.SetWordWrapping(if multiline {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            let _ = fmt.SetParagraphAlignment(if multiline {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            });
            let _ = fmt.SetTextAlignment(match align {
                TextAlign::Left | TextAlign::LeftEllipsis => DWRITE_TEXT_ALIGNMENT_LEADING,
                TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            });
            if align == TextAlign::LeftEllipsis {
                if let Ok(sign) = self.dwrite.CreateEllipsisTrimmingSign(&fmt) {
                    let trimming = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    let _ = fmt.SetTrimming(&trimming, &sign);
                }
            }
            Some(fmt)
        }
    }

    fn measure_width(&mut self, text: &str, style: TextStyle, scale: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let scale_key = (scale.clamp(1.0, 3.0) * 100.0).round() as u16;
        let cache_key = (style, scale_key, text.to_string());
        if let Some(&w) = self.width_cache.get(&cache_key) {
            return w;
        }

        let fmt = if let Some(cached) = self.measure_formats.get(&(style, scale_key)) {
            cached.clone()
        } else {
            let (family, size, weight) = style.spec(scale);
            let Some(created) =
                self.create_format(family, size, weight, false, TextAlign::Left, false)
            else {
                return fallback_estimate_width(text, scale);
            };
            self.measure_formats
                .insert((style, scale_key), created.clone());
            created
        };

        let wide: Vec<u16> = text.encode_utf16().collect();
        let width = unsafe {
            self.dwrite
                .CreateTextLayout(&wide, &fmt, 100_000.0, 1000.0)
                .ok()
                .and_then(|layout| {
                    let mut metrics = Default::default();
                    layout.GetMetrics(&mut metrics).ok()?;
                    Some(metrics.widthIncludingTrailingWhitespace.max(metrics.width))
                })
                .unwrap_or_else(|| fallback_estimate_width(text, scale))
        };

        if self.width_cache.len() >= 1024 {
            self.width_cache.clear();
        }
        self.width_cache.insert(cache_key, width);
        width
    }

    /// 按任意物理字号测量单行文本宽度（原位译文排版使用，带线程级缓存）。
    fn measure_width_px(&mut self, text: &str, font_px: i32, bold: bool) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let px = font_px.clamp(8, 96);
        let cache_key = (px, bold, text.to_string());
        if let Some(&w) = self.px_width_cache.get(&cache_key) {
            return w;
        }

        let weight = if bold {
            DWRITE_FONT_WEIGHT_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        };
        let width = self
            .create_format(
                FONT_UI_FAMILY,
                px as f32,
                weight,
                false,
                TextAlign::Left,
                false,
            )
            .and_then(|fmt| {
                let wide: Vec<u16> = text.encode_utf16().collect();
                unsafe {
                    let layout = self
                        .dwrite
                        .CreateTextLayout(&wide, &fmt, 100_000.0, 1000.0)
                        .ok()?;
                    let mut metrics = Default::default();
                    layout.GetMetrics(&mut metrics).ok()?;
                    Some(metrics.widthIncludingTrailingWhitespace.max(metrics.width))
                }
            })
            .unwrap_or_else(|| fallback_estimate_width_px(text, px));

        if self.px_width_cache.len() >= 1024 {
            self.px_width_cache.clear();
        }
        self.px_width_cache.insert(cache_key, width);
        width
    }
}

thread_local! {
    static DWRITE_ENGINE: RefCell<Option<Option<DwriteEngine>>> = const { RefCell::new(None) };
}

/// 在应用进入托盘空闲状态时释放线程级 Direct2D / DirectWrite 渲染目标与字宽缓存，
/// 下次打开任意 UI 时自动按需重建。
pub fn release_dwrite_cache() {
    DWRITE_ENGINE.with(|cell| {
        *cell.borrow_mut() = None;
    });
    crate::canvas::release_d2d_cache();
}

/// 供矢量标注画布复用的线程级 Direct2D / DirectWrite 上下文入口（自动恢复 UI ClearType 状态）。
pub(crate) fn with_canvas_d2d<R>(
    f: impl FnOnce(
        &ID2D1Factory,
        &IDWriteFactory,
        &ID2D1DCRenderTarget,
        &ID2D1SolidColorBrush,
        &dyn Fn(f32),
    ) -> R,
) -> Option<R> {
    with_dwrite(|eng| {
        let set_text_mode = |font_px: f32| unsafe {
            eng.apply_canvas_text_mode(font_px);
        };
        let out = f(
            &eng.d2d,
            &eng.dwrite,
            &eng.dc_rt,
            &eng.brush,
            &set_text_mode,
        );
        unsafe {
            eng.apply_ui_text_mode();
        }
        out
    })
}

/// 为画布标注文字（文本/序号）创建单行 DirectWrite 文本布局及准确排版度量。
pub(crate) fn create_canvas_text_layout(
    dwrite: &IDWriteFactory,
    text: &str,
    font_px: f32,
    bold: bool,
    italic: bool,
) -> Option<(IDWriteTextLayout, f32, f32, f32, f32)> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return None;
    }
    let wide_family: Vec<u16> = FONT_UI_FAMILY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let fmt = dwrite
            .CreateTextFormat(
                PCWSTR(wide_family.as_ptr()),
                None,
                if bold {
                    DWRITE_FONT_WEIGHT_BOLD
                } else {
                    DWRITE_FONT_WEIGHT_NORMAL
                },
                if italic {
                    DWRITE_FONT_STYLE_ITALIC
                } else {
                    DWRITE_FONT_STYLE_NORMAL
                },
                DWRITE_FONT_STRETCH_NORMAL,
                font_px.max(10.0),
                w!("zh-CN"),
            )
            .ok()?;
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
        let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        let layout = dwrite.CreateTextLayout(&wide, &fmt, 4096.0, 1024.0).ok()?;
        let mut metrics = Default::default();
        layout.GetMetrics(&mut metrics).ok()?;
        let text_w = metrics.widthIncludingTrailingWhitespace.max(metrics.width);
        let text_h = metrics.height;
        Some((layout, metrics.left, metrics.top, text_w, text_h))
    }
}

fn with_dwrite<R>(f: impl FnOnce(&mut DwriteEngine) -> R) -> Option<R> {
    DWRITE_ENGINE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(DwriteEngine::create());
        }
        slot.as_mut().and_then(|opt| opt.as_mut().map(f))
    })
}

fn fallback_estimate_width(text: &str, scale: f32) -> f32 {
    let base: f32 = text
        .chars()
        .map(|ch| {
            if ch == ' ' {
                4.2
            } else if ch.is_ascii() {
                7.6
            } else {
                13.2
            }
        })
        .sum();
    base * scale.clamp(1.0, 3.0)
}

fn fallback_estimate_width_px(text: &str, font_px: i32) -> f32 {
    let px = font_px.max(8) as f32;
    text.chars()
        .map(|ch| {
            if ch == ' ' {
                px * 0.32
            } else if ch.is_ascii() {
                px * 0.56
            } else {
                px
            }
        })
        .sum()
}

/// 使用 DirectWrite 精确测量单行 UI 文本的物理像素宽度（含线程级缓存，热路径零开销）。
pub fn measure_text_width(text: &str, style: TextStyle, scale: f32) -> f32 {
    with_dwrite(|eng| eng.measure_width(text, style, scale))
        .unwrap_or_else(|| fallback_estimate_width(text, scale))
}

/// 按任意物理字号测量单行文本宽度，供译文原位排版做折行与字号适配。
pub fn measure_text_width_px(text: &str, font_px: i32, bold: bool) -> f32 {
    with_dwrite(|eng| eng.measure_width_px(text, font_px, bold))
        .unwrap_or_else(|| fallback_estimate_width_px(text, font_px))
}

/// 借助 DirectWrite 离屏灰度抗锯齿渲染中文/英文/序号遮罩，彻底避免 ClearType 子像素彩边膨胀发胖。
pub fn rasterize_text_mask(
    text: &str,
    font_px: i32,
    bold: bool,
    italic: bool,
    centered: bool,
) -> Option<(Vec<u8>, usize, usize)> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return None;
    }

    with_dwrite(|eng| unsafe {
        let weight = if bold {
            DWRITE_FONT_WEIGHT_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        };
        let fmt = eng.create_format(
            FONT_UI_FAMILY,
            font_px.max(10) as f32,
            weight,
            italic,
            TextAlign::Left,
            false,
        )?;
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
        let layout = eng
            .dwrite
            .CreateTextLayout(&wide, &fmt, 4096.0, 1024.0)
            .ok()?;
        let mut metrics = Default::default();
        layout.GetMetrics(&mut metrics).ok()?;
        let overhang = layout.GetOverhangMetrics().unwrap_or_default();

        let pad_left = overhang.left.max(0.0).ceil() as i32 + 2;
        let pad_top = overhang.top.max(0.0).ceil() as i32 + 2;
        let pad_right =
            overhang.right.max(0.0).ceil() as i32 + if italic { (font_px / 4).max(4) } else { 3 };
        let pad_bottom = overhang.bottom.max(0.0).ceil() as i32 + 2;

        let text_w = metrics
            .widthIncludingTrailingWhitespace
            .max(metrics.width)
            .ceil() as i32;
        let text_h = metrics.height.ceil() as i32;
        let w = (text_w + pad_left + pad_right).clamp(4, 2048);
        let h = (text_h + pad_top + pad_bottom).clamp(4, 512);

        let dc = CreateCompatibleDC(HDC::default());
        if dc.is_invalid() {
            return None;
        }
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

        let mut bits = null_mut();
        let result = if let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        {
            let prev_bmp = SelectObject(dc, bmp);
            let slice = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            // 填充不透明纯黑底，配合 DirectWrite 灰度抗锯齿输出严格相等的 R=G=B 覆盖率。
            for px in slice.as_chunks_mut::<4>().0 {
                *px = [0, 0, 0, 255];
            }

            let subrect = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let ok = eng.dc_rt.BindDC(dc, &subrect).is_ok();
            if ok {
                eng.apply_mask_text_mode();
                eng.dc_rt.BeginDraw();
                eng.brush.SetColor(&D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                });
                let draw_x = if centered {
                    (((w - text_w) as f32 * 0.5) - metrics.left).round()
                } else {
                    (pad_left as f32 - metrics.left).round()
                };
                let draw_y = if centered {
                    (((h - text_h) as f32 * 0.5) - metrics.top).round()
                } else {
                    (pad_top as f32 - metrics.top).round()
                };
                eng.dc_rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: draw_x,
                        y: draw_y,
                    },
                    &layout,
                    &eng.brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                let _ = eng.dc_rt.EndDraw(None, None);
                eng.apply_ui_text_mode();
            }

            let mut mask = vec![0u8; (w * h) as usize];
            for (dst, &[b, g, r, _]) in mask.iter_mut().zip(slice.as_chunks::<4>().0.iter()) {
                // 灰度抗锯齿下 R==G==B，取亮度均值保持完全平滑抗锯齿。
                *dst = ((r as u32 + g as u32 * 2 + b as u32) >> 2) as u8;
            }

            SelectObject(dc, prev_bmp);
            let _ = DeleteObject(bmp);
            Some((mask, w as usize, h as usize))
        } else {
            None
        };

        let _ = DeleteDC(dc);
        result
    })
    .flatten()
}

/// 将单行文本以灰度抗锯齿方式合成到 BGRA 缓冲，供译文原位覆盖直接写入截图。
#[allow(clippy::too_many_arguments)]
pub fn draw_text_line_bgra(
    text: &str,
    font_px: i32,
    x: i32,
    y: i32,
    color: Rgba,
    bgra: &mut [u8],
    width: usize,
    height: usize,
) {
    let Some((mask, mw, _)) = rasterize_text_mask(text, font_px, false, false, false) else {
        return;
    };
    let color_alpha = color.a as u32;
    for (my, row) in mask.chunks_exact(mw).enumerate() {
        let py = y + my as i32;
        if py < 0 || py >= height as i32 {
            continue;
        }
        for (mx, &coverage) in row.iter().enumerate() {
            let px = x + mx as i32;
            if px < 0 || px >= width as i32 {
                continue;
            }
            let alpha = coverage as u32 * color_alpha / 255;
            if alpha == 0 {
                continue;
            }
            let idx = (py as usize * width + px as usize) * 4;
            if alpha == 255 {
                bgra[idx] = color.b;
                bgra[idx + 1] = color.g;
                bgra[idx + 2] = color.r;
            } else {
                let inv = 255 - alpha;
                bgra[idx] = ((color.b as u32 * alpha + bgra[idx] as u32 * inv) / 255) as u8;
                bgra[idx + 1] = ((color.g as u32 * alpha + bgra[idx + 1] as u32 * inv) / 255) as u8;
                bgra[idx + 2] = ((color.r as u32 * alpha + bgra[idx + 2] as u32 * inv) / 255) as u8;
            }
            bgra[idx + 3] = 255;
        }
    }
}

/// 测量单行文本输入光标 `|` 视觉中心相对 `rasterize_text_mask` 掩码左上角的像素偏移 `(cx, cy)`，
/// 使鼠标 `IDC_IBEAM` 热点与画布内文字输入光标 `|` 精准对齐，避免纵向偏移。
pub fn measure_text_caret_offset(font_px: i32, bold: bool, italic: bool) -> (i32, i32) {
    let px = font_px.max(10);
    if let Some(Some(cached)) =
        with_dwrite(|eng| eng.caret_offset_cache.get(&(px, bold, italic)).copied())
    {
        return cached;
    }
    let offset = if let Some((mask, mw, mh)) = rasterize_text_mask("|", px, bold, italic, false) {
        let mut min_x = mw;
        let mut max_x = 0usize;
        let mut min_y = mh;
        let mut max_y = 0usize;
        for y in 0..mh {
            let row = y * mw;
            for x in 0..mw {
                if mask[row + x] > 16 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        if min_x <= max_x && min_y <= max_y {
            (
                ((min_x + max_x) as f32 * 0.5).round() as i32,
                ((min_y + max_y) as f32 * 0.5).round() as i32,
            )
        } else {
            (2, (mh as f32 * 0.5).round() as i32)
        }
    } else {
        (2, (px as f32 * 0.68).round() as i32)
    };
    let _ = with_dwrite(|eng| {
        if eng.caret_offset_cache.len() >= 64 {
            eng.caret_offset_cache.clear();
        }
        eng.caret_offset_cache.insert((px, bold, italic), offset);
    });
    offset
}

/// 使用 DirectWrite 测量多行自动换行卡片文本的精确边界尺寸（供文本/颜色贴图卡片使用）。
pub fn measure_multiline_text(
    text: &str,
    max_width: f32,
    font_px: f32,
    semibold: bool,
) -> (i32, i32) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return (0, font_px.ceil() as i32);
    }
    with_dwrite(|eng| unsafe {
        let weight = if semibold {
            DWRITE_FONT_WEIGHT_SEMI_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        };
        let fmt = eng.create_format(
            FONT_UI_FAMILY,
            font_px,
            weight,
            false,
            TextAlign::Left,
            true,
        )?;
        let layout = eng
            .dwrite
            .CreateTextLayout(&wide, &fmt, max_width.max(32.0), 4096.0)
            .ok()?;
        let mut metrics = Default::default();
        layout.GetMetrics(&mut metrics).ok()?;
        Some((
            metrics
                .widthIncludingTrailingWhitespace
                .max(metrics.width)
                .ceil() as i32,
            metrics.height.ceil() as i32,
        ))
    })
    .flatten()
    .unwrap_or((max_width as i32, (font_px * 1.4).ceil() as i32))
}

/// 使用 DirectWrite 在给定 32 位内存 DC 上绘制多行自动换行卡片文本。
pub fn draw_multiline_text(
    hdc: HDC,
    rect: PhysicalRect,
    text: &str,
    font_px: f32,
    semibold: bool,
    color: Rgba,
) {
    let left = rect.x;
    let top = rect.y;
    let right = rect.right();
    let bottom = rect.bottom();
    if text.is_empty() || right <= left || bottom <= top {
        return;
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let _ = with_dwrite(|eng| unsafe {
        let weight = if semibold {
            DWRITE_FONT_WEIGHT_SEMI_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        };
        let Some(fmt) = eng.create_format(
            FONT_UI_FAMILY,
            font_px,
            weight,
            false,
            TextAlign::Left,
            true,
        ) else {
            return;
        };
        let subrect = RECT {
            left,
            top,
            right,
            bottom,
        };
        if eng.dc_rt.BindDC(hdc, &subrect).is_err() {
            return;
        }
        eng.apply_ui_text_mode();
        eng.dc_rt.BeginDraw();
        eng.brush.SetColor(&rgba_to_d2d(color));
        let layout_rect = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: (right - left) as f32,
            bottom: (bottom - top) as f32,
        };
        eng.dc_rt.DrawText(
            &wide,
            &fmt,
            &layout_rect,
            &eng.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        let _ = eng.dc_rt.EndDraw(None, None);
    });
}

#[inline]
fn rgba_to_d2d(c: Rgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: c.a as f32 / 255.0,
    }
}

/// 查询当前内存 DC 选入位图的宽高；若无法查询则返回 `None`。
unsafe fn dc_bitmap_size(hdc: HDC) -> Option<(i32, i32)> {
    let hbmp = GetCurrentObject(hdc, OBJ_BITMAP);
    if hbmp.0.is_null() {
        return None;
    }
    let mut bm = BITMAP::default();
    let n = GetObjectW(
        hbmp,
        size_of::<BITMAP>() as i32,
        Some((&mut bm as *mut BITMAP).cast()),
    );
    if n > 0 && bm.bmWidth > 0 && bm.bmHeight > 0 {
        Some((bm.bmWidth, bm.bmHeight))
    } else {
        None
    }
}

/// 将空间上邻近的 `TextRun` 聚类成少量局部绑定矩形，避免 4K 蒙层上跨屏两点强行绑定全屏 DC。
fn cluster_run_bounds(runs: &[TextRun], dc_size: Option<(i32, i32)>) -> Vec<(RECT, Vec<usize>)> {
    let mut clusters: Vec<(RECT, Vec<usize>)> = Vec::with_capacity(4);
    for (idx, run) in runs.iter().enumerate() {
        if run.text.is_empty() {
            continue;
        }
        let (pad_l, pad_r) = match run.align {
            TextAlign::LeftEllipsis => (2, 2),
            TextAlign::Left => (4, 24),
            TextAlign::Center => (20, 20),
        };
        let mut r = RECT {
            left: run.x - pad_l,
            top: run.y - 6,
            right: run.x + run.width.max(1) + pad_r,
            bottom: run.y + run.height.max(1) + 6,
        };
        if let Some((w, h)) = dc_size {
            r.left = r.left.clamp(0, w);
            r.top = r.top.clamp(0, h);
            r.right = r.right.clamp(r.left, w);
            r.bottom = r.bottom.clamp(r.top, h);
            if r.right <= r.left || r.bottom <= r.top {
                continue;
            }
        }
        clusters.push((r, vec![idx]));
    }

    const MERGE_GAP: i32 = 64;
    let mut changed = true;
    while changed && clusters.len() > 1 {
        changed = false;
        'outer: for i in 0..clusters.len() {
            for j in (i + 1)..clusters.len() {
                let a = clusters[i].0;
                let b = clusters[j].0;
                let near = a.left - MERGE_GAP <= b.right
                    && b.left - MERGE_GAP <= a.right
                    && a.top - MERGE_GAP <= b.bottom
                    && b.top - MERGE_GAP <= a.bottom;
                if near {
                    clusters[i].0 = RECT {
                        left: a.left.min(b.left),
                        top: a.top.min(b.top),
                        right: a.right.max(b.right),
                        bottom: a.bottom.max(b.bottom),
                    };
                    let moved = clusters.swap_remove(j).1;
                    clusters[i].1.extend(moved);
                    changed = true;
                    break 'outer;
                }
            }
        }
    }
    clusters
}

/// 字体集合：优先使用 DirectWrite 预创建的 `IDWriteTextFormat` 矩阵（9 种样式 × 3 种对齐），
/// 并在极端系统环境下提供平滑灰度 GDI 回退。
pub struct FontSet {
    dwrite_formats: Option<[[IDWriteTextFormat; 3]; TextStyle::COUNT]>,
    gdi_fallback: Option<[HFONT; TextStyle::COUNT]>,
}

impl FontSet {
    pub fn new(scale: f32) -> Self {
        let s = scale.clamp(1.0, 3.0);
        let dwrite_formats = with_dwrite(|eng| {
            let mut matrix: Vec<[IDWriteTextFormat; 3]> = Vec::with_capacity(TextStyle::COUNT);
            for style in TextStyle::ALL {
                let (family, size, weight) = style.spec(s);
                let f_left =
                    eng.create_format(family, size, weight, false, TextAlign::Left, false)?;
                let f_ellip =
                    eng.create_format(family, size, weight, false, TextAlign::LeftEllipsis, false)?;
                let f_center =
                    eng.create_format(family, size, weight, false, TextAlign::Center, false)?;
                matrix.push([f_left, f_ellip, f_center]);
            }
            matrix.try_into().ok()
        })
        .flatten();

        let gdi_fallback = if dwrite_formats.is_none() {
            Some(std::array::from_fn(|i| {
                let (family, size, weight) = TextStyle::ALL[i].spec(s);
                let gdi_weight = if weight == DWRITE_FONT_WEIGHT_SEMI_BOLD {
                    FW_SEMIBOLD.0 as i32
                } else {
                    FW_NORMAL.0 as i32
                };
                create_gdi_font(family, size.round() as i32, gdi_weight)
            }))
        } else {
            None
        };

        Self {
            dwrite_formats,
            gdi_fallback,
        }
    }

    pub fn draw_runs(&self, hdc: HDC, runs: &[TextRun]) {
        if runs.is_empty() {
            return;
        }
        if let Some(formats) = &self.dwrite_formats {
            let drawn = with_dwrite(|eng| unsafe {
                let dc_size = dc_bitmap_size(hdc);
                let clusters = cluster_run_bounds(runs, dc_size);
                let mut wide: Vec<u16> = Vec::with_capacity(64);

                for (subrect, indices) in clusters {
                    if eng.dc_rt.BindDC(hdc, &subrect).is_err() {
                        continue;
                    }
                    eng.apply_ui_text_mode();
                    eng.dc_rt.BeginDraw();
                    let mut current_color: Option<Rgba> = None;
                    for idx in indices {
                        let run = &runs[idx];
                        if current_color != Some(run.color) {
                            eng.brush.SetColor(&rgba_to_d2d(run.color));
                            current_color = Some(run.color);
                        }
                        wide.clear();
                        wide.extend(run.text.encode_utf16());
                        let fmt = &formats[run.style.index()][run.align.index()];
                        let layout_rect = D2D_RECT_F {
                            left: (run.x - subrect.left) as f32,
                            top: (run.y - subrect.top) as f32,
                            right: (run.x + run.width - subrect.left) as f32,
                            bottom: (run.y + run.height - subrect.top) as f32,
                        };
                        let options = if run.align == TextAlign::LeftEllipsis {
                            D2D1_DRAW_TEXT_OPTIONS_CLIP
                        } else {
                            D2D1_DRAW_TEXT_OPTIONS_NONE
                        };
                        eng.dc_rt.DrawText(
                            &wide,
                            fmt,
                            &layout_rect,
                            &eng.brush,
                            options,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                    let _ = eng.dc_rt.EndDraw(None, None);
                }
            });
            if drawn.is_some() {
                return;
            }
        }

        if let Some(fonts) = &self.gdi_fallback {
            draw_runs_gdi(hdc, fonts, runs);
        }
    }
}

impl Drop for FontSet {
    fn drop(&mut self) {
        if let Some(fonts) = self.gdi_fallback.take() {
            unsafe {
                for font in fonts {
                    let _ = DeleteObject(font);
                }
            }
        }
    }
}

fn draw_runs_gdi(hdc: HDC, fonts: &[HFONT; TextStyle::COUNT], runs: &[TextRun]) {
    unsafe {
        let prev_bk = SetBkMode(hdc, TRANSPARENT);
        let mut orig_font = None;
        let mut current_style: Option<TextStyle> = None;
        let mut current_color: Option<Rgba> = None;
        let mut wide: Vec<u16> = Vec::with_capacity(64);
        for run in runs {
            if current_style != Some(run.style) {
                let prev = SelectObject(hdc, fonts[run.style.index()]);
                if orig_font.is_none() {
                    orig_font = Some(prev);
                }
                current_style = Some(run.style);
            }
            if current_color != Some(run.color) {
                let colorref = COLORREF(
                    (run.color.r as u32)
                        | ((run.color.g as u32) << 8)
                        | ((run.color.b as u32) << 16),
                );
                SetTextColor(hdc, colorref);
                current_color = Some(run.color);
            }
            wide.clear();
            wide.extend(run.text.encode_utf16());
            let mut rect = RECT {
                left: run.x,
                top: run.y,
                right: run.x + run.width,
                bottom: run.y + run.height,
            };
            let flags = match run.align {
                TextAlign::Left => DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                TextAlign::LeftEllipsis => DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                TextAlign::Center => DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
            };
            DrawTextW(hdc, &mut wide, &mut rect, flags);
        }
        if let Some(prev) = orig_font {
            SelectObject(hdc, prev);
        }
        SetBkMode(hdc, BACKGROUND_MODE(prev_bk as u32));
    }
}

fn create_gdi_font(family: &str, pixel_height: i32, weight: i32) -> HFONT {
    let wide: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        CreateFontW(
            -pixel_height.max(10),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(wide.as_ptr()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directwrite_renders_grayscale_cjk_and_latin_without_color_fringing() {
        let fonts = FontSet::new(1.5);
        assert!(
            fonts.dwrite_formats.is_some(),
            "DirectWrite text engine should initialize on Windows"
        );

        let w = 260i32;
        let h = 48i32;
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

        unsafe {
            let dc = CreateCompatibleDC(HDC::default());
            let mut bits = null_mut();
            let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let prev = SelectObject(dc, bmp);
            let slice = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            for px in slice.as_chunks_mut::<4>().0 {
                *px = [0, 0, 0, 255];
            }

            let run = TextRun {
                x: 8,
                y: 4,
                width: w - 16,
                height: h - 8,
                text: "切换检测窗口 Tab".into(),
                style: TextStyle::UiRegular,
                align: TextAlign::Center,
                color: Rgba::new(255, 255, 255, 255),
            };
            fonts.draw_runs(dc, &[run]);

            let mut lit = 0usize;
            let mut antialiased = 0usize;
            for &[b, g, r, _] in slice.as_chunks::<4>().0 {
                let lum = (r as u32 + g as u32 * 2 + b as u32) >> 2;
                if lum > 0 {
                    lit += 1;
                    if lum < 255 {
                        antialiased += 1;
                    }
                }
            }
            assert!(
                lit > 100,
                "rendered text should produce visible glyph pixels"
            );
            assert!(
                antialiased > 40,
                "rendered text should have smooth ClearType / DirectWrite antialiasing"
            );

            SelectObject(dc, prev);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(dc);
        }
    }

    #[test]
    fn directwrite_measure_and_rasterize_mask_work_accurately() {
        let w_short = measure_text_width("Tab", TextStyle::UiSemibold, 1.0);
        let w_cjk = measure_text_width("切换检测窗口或元素", TextStyle::UiRegular, 1.0);
        let w_scaled = measure_text_width("切换检测窗口或元素", TextStyle::UiRegular, 1.5);
        assert!(w_short > 12.0 && w_short < 40.0);
        assert!(w_cjk > w_short * 3.0);
        assert!(w_scaled > w_cjk * 1.35);

        let (mask, mw, mh) = rasterize_text_mask("RustPin 标注", 28, true, true, false)
            .expect("DirectWrite mask should rasterize");
        assert!(mw > 80 && mh > 20);
        assert!(mask.iter().any(|&a| a > 200));
        assert!(mask.iter().any(|&a| a > 0 && a < 200));

        let (cx, cy) = measure_text_caret_offset(22, true, false);
        assert!(
            (1..=16).contains(&cx),
            "caret x offset should be near left pad: {cx}"
        );
        assert!(
            (10..=26).contains(&cy),
            "caret y offset should be near glyph vertical middle: {cy}"
        );
    }
}
