//! OCR 行聚合为语义段落。
//!
//! OCR 引擎按视觉行返回文本，而原位译文覆盖需要以段落为单位重新排版。
//! 这里通过行距、水平重叠与字号一致性把相邻行合并成段落，并保留段落外接框
//! 与对齐信息，供 `rustpin-app` 的译文覆盖渲染使用。

use rustpin_core::PhysicalRect;

use crate::OcrLine;

/// 由一行或多行 OCR 文本聚合出的语义段落。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrParagraph {
    /// 参与本段落的原始行下标（与输入 `lines` 对应，按阅读顺序排列）。
    pub line_indices: Vec<usize>,
    /// 段落外接框（图像局部坐标）。
    pub bounds: PhysicalRect,
    /// 段落原文：行间按中英文排版规则拼接。
    pub text: String,
    /// 段落内各行高度的中位数，用于估算译文初始字号。
    pub line_height: u32,
    /// 原文是否整体居中，译文行随之居中排版。
    pub centered: bool,
}

/// 将逐行 OCR 结果按阅读顺序聚合为段落。
pub fn group_paragraphs(lines: &[OcrLine]) -> Vec<OcrParagraph> {
    let mut entries: Vec<(usize, &OcrLine)> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            !line.text.trim().is_empty() && line.bounds.width > 0 && line.bounds.height > 0
        })
        .collect();
    // OCR 结果可能因多列内容乱序；按行顶边与左边排序保证阅读顺序稳定。
    entries.sort_by_key(|(_, line)| (line.bounds.y, line.bounds.x));

    let mut groups: Vec<Vec<(usize, &OcrLine)>> = Vec::new();
    for entry in entries {
        let continues = groups
            .last()
            .and_then(|group| group.last())
            .is_some_and(|prev| same_paragraph(prev.1, entry.1));
        if continues {
            if let Some(group) = groups.last_mut() {
                group.push(entry);
                continue;
            }
        }
        groups.push(vec![entry]);
    }

    groups.into_iter().map(build_paragraph).collect()
}

/// 判断下一视觉行是否延续当前段落。
fn same_paragraph(prev: &OcrLine, next: &OcrLine) -> bool {
    let prev_h = prev.bounds.height.max(1) as i32;
    let next_h = next.bounds.height.max(1) as i32;
    let line_h = prev_h.max(next_h);

    // 字号差异悬殊（如正文与超大标题）不并入同一段。
    let ratio = prev_h as f32 / next_h as f32;
    if !(0.6..=1.67).contains(&ratio) {
        return false;
    }

    // 行距超过约 0.85 行高时视作段落间距；行间明显重叠也不合并。
    let gap = next.bounds.y - prev.bounds.bottom();
    if gap > ((line_h as f32 * 0.85).round() as i32).max(4) || gap < -(line_h * 3 / 4) {
        return false;
    }

    // 水平方向需要明显重叠，或左/右边界接近（兼容居中、右对齐文本）。
    let overlap = prev.bounds.right().min(next.bounds.right()) - prev.bounds.x.max(next.bounds.x);
    let min_width = prev.bounds.width.min(next.bounds.width) as i32;
    let near = (line_h as f32 * 1.6) as i32;
    let left_delta = (prev.bounds.x - next.bounds.x).abs();
    let right_delta = (prev.bounds.right() - next.bounds.right()).abs();
    overlap > min_width / 3 || left_delta <= near || right_delta <= near
}

fn build_paragraph(group: Vec<(usize, &OcrLine)>) -> OcrParagraph {
    let mut line_indices = Vec::with_capacity(group.len());
    let mut text = String::new();
    let mut heights = Vec::with_capacity(group.len());
    let mut line_spans = Vec::with_capacity(group.len());
    let mut bounds = group
        .first()
        .map(|(_, line)| line.bounds)
        .unwrap_or_default();

    for (idx, line) in group {
        line_indices.push(idx);
        heights.push(line.bounds.height.max(1));
        line_spans.push((line.bounds.x, line.bounds.right()));
        if text.is_empty() {
            text.push_str(line.text.trim());
        } else {
            append_line_text(&mut text, line.text.trim());
        }
        bounds = union_rect(bounds, line.bounds);
    }

    heights.sort_unstable();
    let line_height = heights[heights.len() / 2];
    let centered = detect_centered(bounds, &line_spans);

    OcrParagraph {
        line_indices,
        bounds,
        text,
        line_height,
        centered,
    }
}

/// 按中英文排版惯例拼接相邻视觉行：英文单词跨行补空格，中文直接相连。
fn append_line_text(out: &mut String, next: &str) {
    if next.is_empty() {
        return;
    }
    let prev_last = out.chars().last();
    let next_first = next.chars().next();

    // 英文断词连字符：保留语义时去掉行尾连字符并直接相连。
    if matches!(prev_last, Some('-')) && next_first.is_some_and(|c| c.is_ascii_lowercase()) {
        out.pop();
        out.push_str(next);
        return;
    }

    let need_space = prev_last.is_some_and(|c| c.is_ascii_alphanumeric())
        && next_first.is_some_and(|c| c.is_ascii_alphanumeric());
    if need_space {
        out.push(' ');
    }
    out.push_str(next);
}

fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    PhysicalRect::from_ltrb(
        a.x.min(b.x),
        a.y.min(b.y),
        a.right().max(b.right()),
        a.bottom().max(b.bottom()),
    )
}

/// 仅当各行左边界不一致、且左右边距基本平衡时判为居中段落；
/// 单行段落不做猜测，避免把普通左对齐文本误判为居中。
fn detect_centered(bounds: PhysicalRect, spans: &[(i32, i32)]) -> bool {
    if spans.len() <= 1 {
        return false;
    }
    let same_left = spans
        .windows(2)
        .all(|pair| (pair[0].0 - pair[1].0).abs() <= 2);
    if same_left {
        return false;
    }
    let tolerance = ((bounds.height as i32) / 2).max(6);
    spans.iter().all(|&(left, right)| {
        let left_margin = left - bounds.x;
        let right_margin = bounds.right() - right;
        (left_margin - right_margin).abs() <= tolerance
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, x: i32, y: i32, w: u32, h: u32) -> OcrLine {
        OcrLine {
            text: text.into(),
            bounds: PhysicalRect::new(x, y, w, h),
            words: Vec::new(),
        }
    }

    #[test]
    fn merges_wrapped_lines_into_one_paragraph() {
        let lines = vec![
            line("第一行文字", 10, 10, 200, 20),
            line("第二行文字", 10, 32, 180, 20),
        ];
        let paragraphs = group_paragraphs(&lines);
        assert_eq!(paragraphs.len(), 1);
        assert_eq!(paragraphs[0].line_indices, vec![0, 1]);
        assert_eq!(paragraphs[0].text, "第一行文字第二行文字");
        assert_eq!(paragraphs[0].bounds, PhysicalRect::new(10, 10, 200, 42));
        assert_eq!(paragraphs[0].line_height, 20);
    }

    #[test]
    fn splits_paragraphs_on_large_vertical_gap() {
        let lines = vec![
            line("第一段", 10, 10, 100, 20),
            line("第二段", 10, 80, 100, 20),
        ];
        let paragraphs = group_paragraphs(&lines);
        assert_eq!(paragraphs.len(), 2);
        assert_eq!(paragraphs[0].text, "第一段");
        assert_eq!(paragraphs[1].text, "第二段");
    }

    #[test]
    fn joins_ascii_lines_with_space_and_cjk_without() {
        let lines = vec![line("hello", 0, 0, 60, 16), line("world", 0, 18, 60, 16)];
        assert_eq!(group_paragraphs(&lines)[0].text, "hello world");

        let lines = vec![line("你好", 0, 0, 60, 16), line("世界", 0, 18, 60, 16)];
        assert_eq!(group_paragraphs(&lines)[0].text, "你好世界");
    }

    #[test]
    fn applies_hyphenated_line_break() {
        let lines = vec![line("trans-", 0, 0, 60, 16), line("lation", 0, 18, 60, 16)];
        assert_eq!(group_paragraphs(&lines)[0].text, "translation");
    }

    #[test]
    fn ignores_empty_lines() {
        let lines = vec![line("  ", 0, 0, 60, 16), line("正文", 0, 18, 60, 16)];
        let paragraphs = group_paragraphs(&lines);
        assert_eq!(paragraphs.len(), 1);
        assert_eq!(paragraphs[0].line_indices, vec![1]);
    }

    #[test]
    fn keeps_separate_columns_apart() {
        let lines = vec![line("左列", 0, 0, 80, 20), line("右列", 300, 0, 80, 20)];
        let paragraphs = group_paragraphs(&lines);
        assert_eq!(paragraphs.len(), 2);
    }

    #[test]
    fn detects_centered_paragraph() {
        let lines = vec![
            line("居中标题", 90, 10, 120, 20),
            line("副标题", 100, 32, 100, 20),
        ];
        // 左边界不同且左右边距平衡，应判定为居中。
        let paragraphs = group_paragraphs(&lines);
        assert_eq!(paragraphs.len(), 1);
        assert!(paragraphs[0].centered);
    }

    #[test]
    fn left_aligned_paragraph_is_not_centered() {
        let lines = vec![
            line("This is a long line", 10, 10, 200, 20),
            line("short", 10, 32, 60, 20),
        ];
        let paragraphs = group_paragraphs(&lines);
        assert!(!paragraphs[0].centered);
    }

    #[test]
    fn rejects_paragraphs_with_mismatched_font_sizes() {
        let lines = vec![
            line("大标题", 10, 10, 200, 40),
            line("正文行", 10, 52, 100, 16),
        ];
        let paragraphs = group_paragraphs(&lines);
        assert_eq!(paragraphs.len(), 2);
    }
}
