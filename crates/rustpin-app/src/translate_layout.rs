//! 译文原位覆盖渲染。
//!
//! 把识别到的每个段落视为一个排版单元：从原截图采样段落底色与文字色，
//! 将译文按段落宽度自动折行、按可用高度自适应字号，最后直接合成回截图副本，
//! 形成「译文替换原文」的成品图。所有几何与排版计算保持纯逻辑，便于单元测试。

use std::collections::HashMap;

use rustpin_core::{CapturedFrame, PhysicalRect, Rgba};

use crate::text::{draw_text_line_bgra, measure_text_width_px};

/// 单个段落的原位覆盖输入。
pub struct InplaceParagraph<'a> {
    pub bounds: PhysicalRect,
    /// OCR 行高中位数，用于估算译文初始字号。
    pub line_height: u32,
    /// 原文是否居中排版。
    pub centered: bool,
    pub translation: &'a str,
}

/// 段落覆盖样式：原图采样得到的底色与文字色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParagraphStyle {
    pub background: Rgba,
    pub foreground: Rgba,
}

impl Default for ParagraphStyle {
    fn default() -> Self {
        Self {
            background: Rgba::new(0xFF, 0xFF, 0xFF, 0xFF),
            foreground: Rgba::new(0x1F, 0x23, 0x29, 0xFF),
        }
    }
}

/// 将译文原位合成到截图副本；段落译文为空时保留原图对应区域。
pub fn compose_translated_frame(
    frame: &CapturedFrame,
    paragraphs: &[InplaceParagraph<'_>],
) -> CapturedFrame {
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    if width == 0 || height == 0 || frame.bgra.len() < width * height * 4 {
        return frame.clone();
    }
    let mut bgra = frame.bgra.clone();

    for (idx, para) in paragraphs.iter().enumerate() {
        let translation = para.translation.trim();
        if translation.is_empty() || para.bounds.width == 0 || para.bounds.height == 0 {
            continue;
        }
        let style = sample_paragraph_style(frame, para.bounds);
        // 下一段顶部作为向下扩展的硬边界，避免译文压到后续段落。
        let next_top = paragraphs[idx + 1..]
            .iter()
            .map(|p| p.bounds.y)
            .filter(|&y| y > para.bounds.y)
            .min()
            .unwrap_or(height as i32);
        let max_bottom = (next_top - 2).max(para.bounds.bottom());
        let max_height = (max_bottom - para.bounds.y).max(para.bounds.height as i32);
        let initial_px = ((para.line_height as f32) * 0.82).round() as i32;
        let (font_px, lines) = fit_text(
            translation,
            (para.bounds.width as f32 - 2.0).max(8.0),
            max_height as f32,
            initial_px,
            &|text, px| measure_text_width_px(text, px, false),
        );
        if lines.is_empty() {
            continue;
        }

        let line_h = line_height_px(font_px);
        let text_height = lines.len() as i32 * line_h;
        let fill_height = text_height.max(para.bounds.height as i32).min(max_height);
        let fill_rect = PhysicalRect::from_ltrb(
            para.bounds.x - 1,
            para.bounds.y - 1,
            para.bounds.right() + 1,
            para.bounds.y + fill_height + 1,
        );
        fill_bgra_rect(&mut bgra, width, height, fill_rect, style.background);

        let start_y = para.bounds.y + ((para.bounds.height as i32 - text_height) / 2).max(0);
        for (line_idx, line) in lines.iter().enumerate() {
            let line_width = measure_text_width_px(line, font_px, false);
            let x = if para.centered {
                let offset = ((para.bounds.width as f32 - line_width) * 0.5).max(0.0);
                para.bounds.x + offset.round() as i32
            } else {
                para.bounds.x
            };
            draw_text_line_bgra(
                line,
                font_px,
                x,
                start_y + line_idx as i32 * line_h,
                style.foreground,
                &mut bgra,
                width,
                height,
            );
        }
    }

    CapturedFrame::new(frame.bounds, bgra).unwrap_or_else(|_| frame.clone())
}

/// 从段落框采样背景色与文字色；无法采样时回退为白底黑字。
pub fn sample_paragraph_style(frame: &CapturedFrame, bounds: PhysicalRect) -> ParagraphStyle {
    let Some(rect) = clamp_rect(bounds, frame.width(), frame.height()) else {
        return ParagraphStyle::default();
    };
    let frame_w = frame.width() as usize;
    let area = rect.width as u64 * rect.height as u64;
    // 大面积段落隔行采样，兼顾渐变背景与性能。
    let step = if area > 200_000 { 2 } else { 1 };

    let mut bins: HashMap<u32, ColorBin> = HashMap::with_capacity(16);
    let mut y = rect.y;
    while y < rect.bottom() {
        let row = y as usize * frame_w;
        let mut x = rect.x;
        while x < rect.right() {
            let idx = (row + x as usize) * 4;
            if idx + 3 < frame.bgra.len() && frame.bgra[idx + 3] != 0 {
                let b = frame.bgra[idx] as u32;
                let g = frame.bgra[idx + 1] as u32;
                let r = frame.bgra[idx + 2] as u32;
                let key = ((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4);
                let bin = bins.entry(key).or_default();
                bin.count += 1;
                bin.r += r as u64;
                bin.g += g as u64;
                bin.b += b as u64;
            }
            x += step;
        }
        y += step;
    }

    let Some((_, background)) = bins.iter().max_by_key(|(_, bin)| bin.count) else {
        return ParagraphStyle::default();
    };
    let background = Rgba::new(
        (background.r / background.count) as u8,
        (background.g / background.count) as u8,
        (background.b / background.count) as u8,
        0xFF,
    );

    // 与底色差异明显的像素视为文字笔画，取均值作为文字色。
    let mut sum = (0u64, 0u64, 0u64);
    let mut count = 0u64;
    let mut y = rect.y;
    while y < rect.bottom() {
        let row = y as usize * frame_w;
        let mut x = rect.x;
        while x < rect.right() {
            let idx = (row + x as usize) * 4;
            if idx + 3 < frame.bgra.len() && frame.bgra[idx + 3] != 0 {
                let b = frame.bgra[idx] as i32;
                let g = frame.bgra[idx + 1] as i32;
                let r = frame.bgra[idx + 2] as i32;
                let dist = (r - background.r as i32).abs()
                    + (g - background.g as i32).abs()
                    + (b - background.b as i32).abs();
                if dist > 120 {
                    sum.0 += r as u64;
                    sum.1 += g as u64;
                    sum.2 += b as u64;
                    count += 1;
                }
            }
            x += step;
        }
        y += step;
    }

    let foreground = if count >= (area / 500).max(4) {
        let r = (sum.0 / count) as u8;
        let g = (sum.1 / count) as u8;
        let b = (sum.2 / count) as u8;
        let candidate = Rgba::new(r, g, b, 0xFF);
        if luminance(candidate).abs_diff(luminance(background)) >= 50 {
            candidate
        } else {
            contrast_color(background)
        }
    } else {
        contrast_color(background)
    };

    ParagraphStyle {
        background,
        foreground,
    }
}

#[derive(Default)]
struct ColorBin {
    count: u64,
    r: u64,
    g: u64,
    b: u64,
}

fn luminance(c: Rgba) -> u32 {
    (c.r as u32 * 299 + c.g as u32 * 587 + c.b as u32 * 114) / 1000
}

fn contrast_color(background: Rgba) -> Rgba {
    if luminance(background) >= 128 {
        Rgba::new(0x1F, 0x23, 0x29, 0xFF)
    } else {
        Rgba::new(0xFF, 0xFF, 0xFF, 0xFF)
    }
}

fn clamp_rect(rect: PhysicalRect, width: u32, height: u32) -> Option<PhysicalRect> {
    let left = rect.x.max(0);
    let top = rect.y.max(0);
    let right = rect.right().min(width as i32);
    let bottom = rect.bottom().min(height as i32);
    (right > left && bottom > top).then(|| PhysicalRect::from_ltrb(left, top, right, bottom))
}

fn fill_bgra_rect(bgra: &mut [u8], width: usize, height: usize, rect: PhysicalRect, color: Rgba) {
    let Some(rc) = clamp_rect(rect, width as u32, height as u32) else {
        return;
    };
    for py in rc.y..rc.bottom() {
        let row = py as usize * width;
        for px in rc.x..rc.right() {
            let idx = (row + px as usize) * 4;
            bgra[idx] = color.b;
            bgra[idx + 1] = color.g;
            bgra[idx + 2] = color.r;
            bgra[idx + 3] = 255;
        }
    }
}

fn line_height_px(font_px: i32) -> i32 {
    ((font_px.max(10) as f32) * 1.25).ceil() as i32
}

/// 在给定宽度内贪心折行；中文按字断行，英文按词断行。
fn wrap_text<F>(text: &str, max_width: f32, font_px: i32, measure: &F) -> Vec<String>
where
    F: Fn(&str, i32) -> f32,
{
    let tokens = tokenize(text);
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut pending_space = false;

    for token in tokens {
        if token.chars().all(char::is_whitespace) {
            pending_space = !current.is_empty();
            continue;
        }
        let candidate = if current.is_empty() {
            token.clone()
        } else if pending_space {
            format!("{current} {token}")
        } else {
            format!("{current}{token}")
        };
        if current.is_empty() || measure(&candidate, font_px) <= max_width {
            current = candidate;
        } else {
            lines.push(current.trim_end().to_string());
            current = token;
        }
        pending_space = false;
    }
    if !current.is_empty() {
        lines.push(current.trim_end().to_string());
    }
    if lines.is_empty() && !text.trim().is_empty() {
        lines.push(text.trim().to_string());
    }
    lines
}

/// 逐级缩小字号直到译文能在段落可用高度内放下；最小字号仍放不下时按高度截断。
fn fit_text<F>(
    text: &str,
    max_width: f32,
    max_height: f32,
    initial_px: i32,
    measure: &F,
) -> (i32, Vec<String>)
where
    F: Fn(&str, i32) -> f32,
{
    let mut font_px = initial_px.clamp(10, 64);
    loop {
        let mut lines = wrap_text(text, max_width, font_px, measure);
        let line_h = line_height_px(font_px);
        if lines.len() as f32 * line_h as f32 <= max_height.max(1.0) || font_px <= 10 {
            let max_lines = ((max_height / line_h as f32).floor() as usize).max(1);
            if lines.len() > max_lines {
                lines.truncate(max_lines);
            }
            return (font_px, lines);
        }
        let next = (font_px as f32 * 0.9).floor() as i32;
        font_px = if next >= font_px { font_px - 1 } else { next }.max(10);
    }
}

/// 词法切分：英文单词/数字保持整体，CJK 与标点按单字符切分，空白作为软断点。
fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::with_capacity(text.chars().count());
    let mut word = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '\'' | '-' | '_' | '&') {
            word.push(ch);
        } else {
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            tokens.push(ch.to_string());
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_frame(width: u32, height: u32, fill: Rgba) -> CapturedFrame {
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        for px in bgra.as_chunks_mut::<4>().0 {
            px[0] = fill.b;
            px[1] = fill.g;
            px[2] = fill.r;
            px[3] = fill.a;
        }
        CapturedFrame::new(PhysicalRect::new(0, 0, width, height), bgra).expect("frame")
    }

    #[test]
    fn samples_white_background_and_dark_text() {
        let mut frame = test_frame(40, 40, Rgba::new(0xFF, 0xFF, 0xFF, 0xFF));
        // 在中间画一块深色「文字」区域，模拟 OCR 段落框中的笔画像素。
        let w = frame.width() as usize;
        for y in 12..28 {
            for x in 10..30 {
                let idx = (y * w + x) * 4;
                frame.bgra[idx] = 0x20;
                frame.bgra[idx + 1] = 0x20;
                frame.bgra[idx + 2] = 0x20;
            }
        }
        let style = sample_paragraph_style(&frame, PhysicalRect::new(5, 5, 30, 30));
        assert_eq!(style.background.r, 0xFF);
        assert_eq!(style.background.g, 0xFF);
        assert_eq!(style.background.b, 0xFF);
        assert!(style.foreground.r < 0x60);
        assert!(style.foreground.g < 0x60);
        assert!(style.foreground.b < 0x60);
    }

    #[test]
    fn samples_dark_background_and_light_text() {
        let mut frame = test_frame(40, 40, Rgba::new(0x20, 0x24, 0x2C, 0xFF));
        let w = frame.width() as usize;
        for y in 12..28 {
            for x in 10..30 {
                let idx = (y * w + x) * 4;
                frame.bgra[idx] = 0xF0;
                frame.bgra[idx + 1] = 0xF0;
                frame.bgra[idx + 2] = 0xF0;
            }
        }
        let style = sample_paragraph_style(&frame, PhysicalRect::new(5, 5, 30, 30));
        assert_eq!(style.background.r, 0x20);
        assert!(style.foreground.r > 0xB0);
    }

    #[test]
    fn falls_back_to_contrast_color_for_flat_region() {
        let frame = test_frame(20, 20, Rgba::new(0xFA, 0xFA, 0xFA, 0xFF));
        let style = sample_paragraph_style(&frame, PhysicalRect::new(0, 0, 20, 20));
        assert_eq!(style.background.r, 0xFA);
        // 无明显笔画时按背景亮度选择深色文字。
        assert!(style.foreground.r < 0x60);
    }

    #[test]
    fn wraps_cjk_by_character() {
        let measure = |text: &str, px: i32| text.chars().count() as f32 * px as f32;
        let lines = wrap_text("一二三四五六七八九十", 50.0, 10, &measure);
        assert_eq!(lines, vec!["一二三四五", "六七八九十"]);
    }

    #[test]
    fn wraps_ascii_by_word() {
        let measure = |text: &str, _px: i32| text.chars().count() as f32 * 7.0;
        let lines = wrap_text("hello world example", 90.0, 14, &measure);
        assert_eq!(lines, vec!["hello world", "example"]);
    }

    #[test]
    fn fit_text_shrinks_until_height_fits() {
        let measure = |text: &str, px: i32| text.chars().count() as f32 * px as f32 * 0.6;
        let (font_px, lines) = fit_text("一二三四五六七八九十", 40.0, 30.0, 20, &measure);
        assert!(font_px < 20);
        assert!(lines.len() as i32 * line_height_px(font_px) <= 30 || font_px == 10);
    }

    #[test]
    fn fit_text_truncates_at_minimum_size() {
        let measure = |text: &str, px: i32| text.chars().count() as f32 * px as f32;
        let text = "一".repeat(200);
        let (font_px, lines) = fit_text(&text, 40.0, 30.0, 20, &measure);
        assert_eq!(font_px, 10);
        assert!(!lines.is_empty());
        assert!(lines.len() as i32 * line_height_px(font_px) <= 30);
    }

    #[test]
    fn tokenize_keeps_ascii_words_whole() {
        let tokens = tokenize("hello world");
        assert_eq!(tokens, vec!["hello", " ", "world"]);
    }
}
