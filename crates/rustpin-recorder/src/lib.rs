pub mod audio;
pub mod mp4;

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

pub use audio::AudioSource;
pub use mp4::Mp4Recorder;
use rustpin_core::CapturedFrame;

/// 录屏导出格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordFormat {
    Mp4,
    Gif,
}

impl RecordFormat {
    pub const ALL: [Self; 2] = [Self::Mp4, Self::Gif];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4",
            Self::Gif => "GIF",
        }
    }

    pub const fn menu_label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4 (H.264)",
            Self::Gif => "GIF 动图",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Gif => "gif",
        }
    }
}

/// 录屏配置
#[derive(Debug, Clone, Copy)]
pub struct RecordConfig {
    /// 目标帧率（如 15 / 24 / 30 / 60）
    pub fps: u32,
    /// 开始录制前的倒计时延迟（秒），支持 0/1/2/3/5/10
    pub delay_secs: u32,
    /// 最大缓存帧数，防止长时间录制内存无限增长
    pub max_frames: usize,
}

impl Default for RecordConfig {
    fn default() -> Self {
        Self {
            fps: 15,
            delay_secs: 0,
            max_frames: 900,
        }
    }
}

/// 已量化的一帧 GIF 数据
struct QuantizedFrame {
    left: u16,
    top: u16,
    width: u16,
    height: u16,
    indices: Vec<u8>,
    /// 该帧变化区域按实际内容量化出的 ≤256 色调色板（RGB）。
    palette: Vec<[u8; 3]>,
    delay_cs: u16,
}

/// 轻量级区域录屏与 GIF89a 动图编码器（零外部依赖）
///
/// 采集时直接将 BGRA 量化为 256 色索引帧（每像素仅 1 字节，大幅降低内存占用），
/// 录制结束时通过 LZW 压缩输出标准 GIF89a 动画。
pub struct GifRecorder {
    width: u16,
    height: u16,
    config: RecordConfig,
    frames: Vec<QuantizedFrame>,
    /// 上一帧完整 BGRA 画面，用于计算帧间变化矩形。
    prev: Vec<u8>,
}

/// 计算变化包围盒；无变化时返回 `min_x > max_x`。
fn diff_bounds(prev: &[u8], cur: &[u8], w: usize, h: usize) -> (usize, usize, usize, usize) {
    let mut min_x = w;
    let mut max_x = 0usize;
    let mut min_y = h;
    let mut max_y = 0usize;
    for y in 0..h {
        let row = y * w * 4;
        let a = &prev[row..row + w * 4];
        let b = &cur[row..row + w * 4];
        if a == b {
            continue;
        }
        let a4 = a.as_chunks::<4>().0;
        let b4 = b.as_chunks::<4>().0;
        let mut first = None;
        let mut last = 0usize;
        for (x, (pa, pb)) in a4.iter().zip(b4.iter()).enumerate() {
            if pa != pb {
                if first.is_none() {
                    first = Some(x);
                }
                last = x;
            }
        }
        if let Some(first) = first {
            min_x = min_x.min(first);
            max_x = max_x.max(last);
            min_y = min_y.min(y);
            max_y = y;
        }
    }
    (min_x, max_x, min_y, max_y)
}

/// 从指定矩形的 BGRA 像素采样，生成该区域的 256 色调色板 + 5-5-5 查表。
fn palette_and_lut(
    bgra: &[u8],
    stride: usize,
    x0: usize,
    y0: usize,
    cw: usize,
    ch: usize,
) -> (Vec<[u8; 3]>, Vec<u8>) {
    const MAX_SAMPLES: usize = 4096;
    let total = cw * ch;
    let step = (total / MAX_SAMPLES).max(1);
    let mut samples = Vec::with_capacity(MAX_SAMPLES.min(total));
    let mut index = 0usize;
    let mut next = 0usize;
    for y in y0..y0 + ch {
        let row = y * stride;
        for x in x0..x0 + cw {
            if index == next {
                let o = (row + x) * 4;
                samples.push([bgra[o + 2], bgra[o + 1], bgra[o]]);
                next = index + step;
            }
            index += 1;
        }
    }
    let palette = median_cut(&samples, 256);

    // 每个 5-5-5 颜色格子预计算最近的调色板下标，量化时 O(1)。
    let mut lut = vec![0u8; 32768];
    for r in 0..32usize {
        for g in 0..32usize {
            for b in 0..32usize {
                let cr = (r * 255 / 31) as u8;
                let cg = (g * 255 / 31) as u8;
                let cb = (b * 255 / 31) as u8;
                let idx = nearest_index(&palette, cr, cg, cb);
                lut[(r << 10) | (g << 5) | b] = idx as u8;
            }
        }
    }
    (palette, lut)
}

/// 用查表把矩形区域量化为调色板索引。
fn quantize(
    bgra: &[u8],
    stride: usize,
    x0: usize,
    y0: usize,
    cw: usize,
    ch: usize,
    lut: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(cw * ch);
    for y in y0..y0 + ch {
        let row = y * stride;
        for x in x0..x0 + cw {
            let o = (row + x) * 4;
            let idx = ((bgra[o + 2] as usize) >> 3) << 10
                | ((bgra[o + 1] as usize) >> 3) << 5
                | ((bgra[o] as usize) >> 3);
            out.push(lut[idx]);
        }
    }
    out
}

/// 对颜色样本做 median cut，产出至多 `max_colors` 个代表色。
fn median_cut(samples: &[[u8; 3]], max_colors: usize) -> Vec<[u8; 3]> {
    if samples.is_empty() {
        return vec![[0, 0, 0]];
    }
    let mut boxes: Vec<Vec<[u8; 3]>> = vec![samples.to_vec()];
    while boxes.len() < max_colors {
        let mut best: Option<(usize, u32)> = None;
        for (i, b) in boxes.iter().enumerate() {
            if b.len() < 2 {
                continue;
            }
            let range = channel_range(b);
            if best.is_none_or(|(_, r)| range > r) {
                best = Some((i, range));
            }
        }
        let Some((idx, range)) = best else { break };
        if range == 0 {
            break;
        }
        let b = &mut boxes[idx];
        let ch = max_range_channel(b);
        b.sort_unstable_by_key(|c| c[ch]);
        let mid = b.len() / 2;
        let right = b.split_off(mid);
        boxes.push(right);
    }
    boxes
        .iter()
        .map(|b| {
            let mut sum = [0u32; 3];
            for c in b {
                for (i, v) in c.iter().enumerate() {
                    sum[i] += *v as u32;
                }
            }
            let n = b.len().max(1) as u32;
            [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8]
        })
        .collect()
}

fn channel_range(b: &[[u8; 3]]) -> u32 {
    let mut lo = [255u8; 3];
    let mut hi = [0u8; 3];
    for c in b {
        for i in 0..3 {
            lo[i] = lo[i].min(c[i]);
            hi[i] = hi[i].max(c[i]);
        }
    }
    (0..3).map(|i| (hi[i] - lo[i]) as u32).max().unwrap_or(0)
}

fn max_range_channel(b: &[[u8; 3]]) -> usize {
    let mut lo = [255u8; 3];
    let mut hi = [0u8; 3];
    for c in b {
        for i in 0..3 {
            lo[i] = lo[i].min(c[i]);
            hi[i] = hi[i].max(c[i]);
        }
    }
    (0..3).max_by_key(|&i| (hi[i] - lo[i]) as u32).unwrap_or(0)
}

fn nearest_index(palette: &[[u8; 3]], r: u8, g: u8, b: u8) -> usize {
    let mut best = 0usize;
    let mut best_d = u32::MAX;
    for (i, p) in palette.iter().enumerate() {
        let dr = p[0] as i32 - r as i32;
        let dg = p[1] as i32 - g as i32;
        let db = p[2] as i32 - b as i32;
        let d = (dr * dr + dg * dg + db * db) as u32;
        if d < best_d {
            best_d = d;
            best = i;
        }
    }
    best
}

impl GifRecorder {
    pub fn new(width: u32, height: u32, config: RecordConfig) -> Self {
        Self {
            width: width.min(u16::MAX as u32) as u16,
            height: height.min(u16::MAX as u32) as u16,
            config,
            frames: Vec::new(),
            prev: Vec::new(),
        }
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// 追加一帧 BGRA 画面；若已达到上限则忽略后续帧以保护内存
    pub fn push_frame(&mut self, frame: &CapturedFrame, delay_ms: u32) -> bool {
        if self.frames.len() >= self.config.max_frames {
            return false;
        }
        let fw = frame.width();
        let fh = frame.height();
        let w = self.width as usize;
        let h = self.height as usize;
        if fw == 0 || fh == 0 || w == 0 || h == 0 {
            return false;
        }
        // 尺寸不一致时先缩放到录制尺寸（正常路径不会发生）。
        let owned;
        let bgra: &[u8] = if fw as usize == w && fh as usize == h {
            &frame.bgra
        } else {
            owned = scale_bgra(&frame.bgra, fw as usize, fh as usize, w, h);
            &owned
        };
        let delay_cs = ((delay_ms + 5) / 10).clamp(2, 600) as u16;

        // 首帧（或尺寸变化）：整帧写入，并按本帧内容建调色板。
        if self.prev.len() != bgra.len() {
            let (palette, lut) = palette_and_lut(bgra, w, 0, 0, w, h);
            let indices = quantize(bgra, w, 0, 0, w, h, &lut);
            self.frames.push(QuantizedFrame {
                left: 0,
                top: 0,
                width: w as u16,
                height: h as u16,
                indices,
                palette,
                delay_cs,
            });
            self.prev = bgra.to_vec();
            return true;
        }

        // 帧差：找出与上一帧的差异包围盒，只编码这块矩形（GIF 局部帧）。
        let (min_x, max_x, min_y, max_y) = diff_bounds(&self.prev, bgra, w, h);

        if min_x > max_x {
            // 画面完全没变：把这段时间并入上一帧的停留时长。
            if let Some(last) = self.frames.last_mut() {
                last.delay_cs = last.delay_cs.saturating_add(delay_cs);
            }
            self.prev = bgra.to_vec();
            return true;
        }

        let cw = max_x - min_x + 1;
        let ch = max_y - min_y + 1;
        // 调色板按变化区域的实际内容生成，保证该区域的 256 色都用得上。
        let (palette, lut) = palette_and_lut(bgra, w, min_x, min_y, cw, ch);
        let indices = quantize(bgra, w, min_x, min_y, cw, ch, &lut);
        self.frames.push(QuantizedFrame {
            left: min_x as u16,
            top: min_y as u16,
            width: cw as u16,
            height: ch as u16,
            indices,
            palette,
            delay_cs,
        });
        self.prev = bgra.to_vec();
        true
    }

    /// 将所有录制帧编码为 GIF89a 文件并落盘
    pub fn save_gif(&self, path: &Path) -> io::Result<()> {
        let file = File::create(path)?;
        let mut writer = BufWriter::new(file);
        self.encode_gif(&mut writer)?;
        writer.flush()
    }

    /// 编码为 GIF89a 字节流
    pub fn encode_gif<W: Write>(&self, w: &mut W) -> io::Result<()> {
        // 1. Header: GIF89a
        w.write_all(b"GIF89a")?;

        // 2. Logical Screen Descriptor（不写全局调色板，逐帧使用局部调色板）
        w.write_all(&self.width.to_le_bytes())?;
        w.write_all(&self.height.to_le_bytes())?;
        w.write_all(&[0x00, 0x00, 0x00])?;

        // 4. NETSCAPE2.0 Application Extension (无限循环播放)
        w.write_all(&[
            0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0',
            0x03, 0x01, 0x00, 0x00, 0x00,
        ])?;

        // 5. 先并行压缩每帧 LZW 数据（帧间互不依赖），再顺序写入文件。
        //    单线程时 89 帧要 ~20 秒，这里按帧分块并行可把大头压到核数分之一。
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(8);
        let compressed: Vec<Vec<u8>> = if threads > 1 && self.frames.len() > 1 {
            let per = self.frames.len().div_ceil(threads);
            std::thread::scope(|scope| -> io::Result<Vec<Vec<u8>>> {
                let mut handles = Vec::new();
                for chunk in self.frames.chunks(per) {
                    handles.push(scope.spawn(move || -> io::Result<Vec<Vec<u8>>> {
                        chunk
                            .iter()
                            .map(|f| {
                                let mut buf = Vec::new();
                                write_lzw_subblocks(&mut buf, &f.indices)?;
                                Ok(buf)
                            })
                            .collect()
                    }));
                }
                let mut out = Vec::with_capacity(self.frames.len());
                for handle in handles {
                    out.extend(handle.join().unwrap()?);
                }
                Ok(out)
            })?
        } else {
            self.frames
                .iter()
                .map(|f| {
                    let mut buf = Vec::new();
                    write_lzw_subblocks(&mut buf, &f.indices)?;
                    Ok(buf)
                })
                .collect::<io::Result<Vec<_>>>()?
        };

        // 6. 逐帧写入 Graphic Control Extension + Image Descriptor + LZW 数据
        for (frame, data) in self.frames.iter().zip(compressed.iter()) {
            // Graphic Control Extension
            w.write_all(&[0x21, 0xF9, 0x04, 0x04])?;
            w.write_all(&frame.delay_cs.to_le_bytes())?;
            w.write_all(&[0x00, 0x00])?;

            // Image Descriptor（局部帧 + 局部调色板：只写相对上一帧的变化矩形）
            w.write_all(&[0x2C])?;
            w.write_all(&frame.left.to_le_bytes())?;
            w.write_all(&frame.top.to_le_bytes())?;
            w.write_all(&frame.width.to_le_bytes())?;
            w.write_all(&frame.height.to_le_bytes())?;
            // Local Color Table Flag(1) | Interlace(0) | Sort(0) | Reserved(0) | Size(7 => 256)
            w.write_all(&[0x87])?;
            let mut table = [0u8; 768];
            for (i, p) in frame.palette.iter().take(256).enumerate() {
                table[i * 3] = p[0];
                table[i * 3 + 1] = p[1];
                table[i * 3 + 2] = p[2];
            }
            w.write_all(&table)?;

            // LZW 最小码长 = 8
            w.write_all(&[8u8])?;
            w.write_all(data)?;
            w.write_all(&[0x00])?; // Block Terminator
        }

        // 7. GIF Trailer
        w.write_all(&[0x3B])?;
        Ok(())
    }
}

/// BGRA 双线性缩放到目标尺寸。
fn scale_bgra(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * 4];
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return out;
    }
    let xr = sw as f32 / dw as f32;
    let yr = sh as f32 / dh as f32;
    for y in 0..dh {
        let sy = ((y as f32 + 0.5) * yr - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy - y0 as f32;
        for x in 0..dw {
            let sx = ((x as f32 + 0.5) * xr - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = sx - x0 as f32;
            let p00 = (y0 * sw + x0) * 4;
            let p10 = (y0 * sw + x1) * 4;
            let p01 = (y1 * sw + x0) * 4;
            let p11 = (y1 * sw + x1) * 4;
            let o = (y * dw + x) * 4;
            for c in 0..3 {
                let top = src[p00 + c] as f32 * (1.0 - fx) + src[p10 + c] as f32 * fx;
                let bottom = src[p01 + c] as f32 * (1.0 - fx) + src[p11 + c] as f32 * fx;
                out[o + c] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
            }
            out[o + 3] = 255;
        }
    }
    out
}

/// 标准 GIF LZW 编码器（变长码字 9..=12 bit，按 255 字节子块输出）
fn write_lzw_subblocks<W: Write>(w: &mut W, indices: &[u8]) -> io::Result<()> {
    const CLEAR_CODE: u16 = 256;
    const EOI_CODE: u16 = 257;
    const MAX_CODE: u16 = 4095;

    let mut bit_buf: u32 = 0;
    let mut bit_count: u8 = 0;
    let mut block = Vec::with_capacity(255);

    let flush_block = |w: &mut W, block: &mut Vec<u8>| -> io::Result<()> {
        if !block.is_empty() {
            w.write_all(&[block.len() as u8])?;
            w.write_all(block)?;
            block.clear();
        }
        Ok(())
    };

    let mut emit = |w: &mut W, code: u16, code_size: u8| -> io::Result<()> {
        bit_buf |= (code as u32) << bit_count;
        bit_count += code_size;
        while bit_count >= 8 {
            block.push((bit_buf & 0xFF) as u8);
            bit_buf >>= 8;
            bit_count -= 8;
            if block.len() == 255 {
                flush_block(w, &mut block)?;
            }
        }
        Ok(())
    };

    let mut dict: HashMap<u32, u16> = HashMap::with_capacity(4096);
    let mut next_code: u16 = 258;
    let mut code_size: u8 = 9;

    emit(w, CLEAR_CODE, code_size)?;

    if let Some((&first, rest)) = indices.split_first() {
        let mut prefix = first as u16;
        for &byte in rest {
            let key = ((prefix as u32) << 8) | byte as u32;
            if let Some(&found) = dict.get(&key) {
                prefix = found;
            } else {
                emit(w, prefix, code_size)?;
                if next_code <= MAX_CODE {
                    dict.insert(key, next_code);
                    if next_code == (1u16 << code_size) && code_size < 12 {
                        code_size += 1;
                    }
                    next_code += 1;
                } else {
                    emit(w, CLEAR_CODE, code_size)?;
                    dict.clear();
                    next_code = 258;
                    code_size = 9;
                }
                prefix = byte as u16;
            }
        }
        emit(w, prefix, code_size)?;
    }

    emit(w, EOI_CODE, code_size)?;
    if bit_count > 0 {
        block.push((bit_buf & 0xFF) as u8);
    }
    flush_block(w, &mut block)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustpin_core::PhysicalRect;

    #[test]
    fn encodes_valid_gif89a_animation() {
        let w = 32u32;
        let h = 24u32;
        let mut rec = GifRecorder::new(w, h, RecordConfig::default());
        for i in 0..3u8 {
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for px in bgra.as_chunks_mut::<4>().0 {
                px[0] = i * 80;
                px[1] = 120;
                px[2] = 200u8.saturating_sub(i * 50);
                px[3] = 255;
            }
            let frame = CapturedFrame {
                bounds: PhysicalRect::new(0, 0, w, h),
                bgra,
            };
            assert!(rec.push_frame(&frame, 66));
        }

        let mut bytes = Vec::new();
        rec.encode_gif(&mut bytes).unwrap();
        assert!(bytes.starts_with(b"GIF89a"));
        assert_eq!(*bytes.last().unwrap(), 0x3B);
        assert!(bytes.len() > 800);
    }

    #[test]
    fn gif_encodes_only_changed_region() {
        let w = 64u32;
        let h = 48u32;
        let mut rec = GifRecorder::new(w, h, RecordConfig::default());
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let frame = CapturedFrame {
            bounds: PhysicalRect::new(0, 0, w, h),
            bgra: bgra.clone(),
        };
        assert!(rec.push_frame(&frame, 100));

        // 只把 (10,10)-(13,13) 改成白色。
        let mut changed = bgra.clone();
        for y in 10..14usize {
            for x in 10..14usize {
                let o = (y * w as usize + x) * 4;
                changed[o] = 255;
                changed[o + 1] = 255;
                changed[o + 2] = 255;
            }
        }
        let frame2 = CapturedFrame {
            bounds: PhysicalRect::new(0, 0, w, h),
            bgra: changed.clone(),
        };
        assert!(rec.push_frame(&frame2, 100));
        assert_eq!(rec.frames.len(), 2);
        // 第二帧只覆盖变化矩形，而不是整屏（否则 4K 录屏体积救不回来）。
        let delta = &rec.frames[1];
        assert_eq!(
            (delta.left, delta.top, delta.width, delta.height),
            (10, 10, 4, 4)
        );

        // 画面完全没变化：不新增帧，把停留时长并入上一帧。
        let frame3 = CapturedFrame {
            bounds: PhysicalRect::new(0, 0, w, h),
            bgra: changed,
        };
        assert!(rec.push_frame(&frame3, 100));
        assert_eq!(rec.frames.len(), 2);
        assert_eq!(rec.frames[1].delay_cs, 20);
    }
}
