//! 离线二维码识别模块（基于轻量纯 Rust 解码库 `rqrr`）。
//!
//! 职责：
//! - 直接从 BGRA 像素缓冲转换为灰度图并检测、解码二维码（支持正常与暗底反色二维码）；
//! - 对超大选区先做 2× 快速下采样检测以压低后台线程耗时，未命中再按需回退全分辨率；
//! - 提供严格的 HTTP/HTTPS 链接白名单校验，防止恶意二维码诱导打开危险协议。

/// 单个二维码识别结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrDetection {
    pub text: String,
    pub is_url: bool,
}

/// 严格校验文本是否为可安全交给浏览器打开的 `http://` 或 `https://` 链接。
pub fn is_safe_http_url(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !host.starts_with('.') && host.contains('.')
}

/// 从 32 位 BGRA 像素缓冲中检测并解码全部二维码（按发现顺序去重）。
pub fn decode_qr_bgra(bgra: &[u8], width: u32, height: u32) -> Vec<QrDetection> {
    let w = width as usize;
    let h = height as usize;
    if w < 21 || h < 21 || bgra.len() < w.saturating_mul(h).saturating_mul(4) {
        return Vec::new();
    }

    // 超大选区优先 2× 下采样加速（5~15ms 内返回），若未检出且尺寸可控则回退全分辨率以覆盖微小高密二维码。
    if w.max(h) > 1200 {
        let (dw, dh, down) = bgra_to_gray_half(bgra, w, h);
        let fast = decode_gray_with_invert_fallback(&down, dw, dh);
        if !fast.is_empty() || w.max(h) > 2600 {
            return fast;
        }
    }

    let gray = bgra_to_gray(bgra, w, h);
    decode_gray_with_invert_fallback(&gray, w, h)
}

fn bgra_to_gray(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
    let count = w * h;
    let mut gray = Vec::with_capacity(count);
    for px in bgra[..count * 4].as_chunks::<4>().0 {
        let b = px[0] as u32;
        let g = px[1] as u32;
        let r = px[2] as u32;
        gray.push(((29 * b + 150 * g + 77 * r) >> 8) as u8);
    }
    gray
}

fn bgra_to_gray_half(bgra: &[u8], w: usize, h: usize) -> (usize, usize, Vec<u8>) {
    let dw = (w / 2).max(1);
    let dh = (h / 2).max(1);
    let mut gray = Vec::with_capacity(dw * dh);
    let stride = w * 4;
    for y in 0..dh {
        let row0 = (y * 2) * stride;
        let row1 = (y * 2 + 1).min(h - 1) * stride;
        for x in 0..dw {
            let x0 = (x * 2) * 4;
            let x1 = (x * 2 + 1).min(w - 1) * 4;
            let sum_b = bgra[row0 + x0] as u32
                + bgra[row0 + x1] as u32
                + bgra[row1 + x0] as u32
                + bgra[row1 + x1] as u32;
            let sum_g = bgra[row0 + x0 + 1] as u32
                + bgra[row0 + x1 + 1] as u32
                + bgra[row1 + x0 + 1] as u32
                + bgra[row1 + x1 + 1] as u32;
            let sum_r = bgra[row0 + x0 + 2] as u32
                + bgra[row0 + x1 + 2] as u32
                + bgra[row1 + x0 + 2] as u32
                + bgra[row1 + x1 + 2] as u32;
            gray.push(((29 * sum_b + 150 * sum_g + 77 * sum_r) >> 10) as u8);
        }
    }
    (dw, dh, gray)
}

fn decode_gray_with_invert_fallback(gray: &[u8], w: usize, h: usize) -> Vec<QrDetection> {
    let normal = decode_gray(gray, w, h, false);
    if !normal.is_empty() {
        return normal;
    }
    decode_gray(gray, w, h, true)
}

fn decode_gray(gray: &[u8], w: usize, h: usize, invert: bool) -> Vec<QrDetection> {
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
        let v = gray[y * w + x];
        if invert {
            255 - v
        } else {
            v
        }
    });
    let mut results: Vec<QrDetection> = Vec::new();
    for grid in img.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                continue;
            }
            if results.iter().any(|r| r.text == trimmed) {
                continue;
            }
            results.push(QrDetection {
                is_url: is_safe_http_url(trimmed),
                text: trimmed.to_string(),
            });
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 最小 Version 1-L（21×21，Mask 0，字节模式，最多 17 字节）QR 矩阵生成器，仅用于单测端到端验证。
    fn encode_v1_l_qr_bgra(payload: &[u8], module_px: usize, invert: bool) -> (Vec<u8>, u32, u32) {
        assert!(payload.len() <= 17);
        // 1. 组装 19 字节数据码字（Byte mode 0100 + 8bit len + payload + 0000 + padding）
        let mut bits = Vec::with_capacity(19 * 8);
        let push_bits = |buf: &mut Vec<u8>, val: u32, n: usize| {
            for i in (0..n).rev() {
                buf.push(((val >> i) & 1) as u8);
            }
        };
        push_bits(&mut bits, 0b0100, 4);
        push_bits(&mut bits, payload.len() as u32, 8);
        for &b in payload {
            push_bits(&mut bits, b as u32, 8);
        }
        let rem = (19usize * 8).saturating_sub(bits.len()).min(4);
        push_bits(&mut bits, 0, rem);
        while bits.len() % 8 != 0 {
            bits.push(0);
        }
        let mut data = Vec::with_capacity(26);
        for chunk in bits.chunks(8) {
            let mut byte = 0u8;
            for &bit in chunk {
                byte = (byte << 1) | bit;
            }
            data.push(byte);
        }
        let pad_bytes = [0xECu8, 0x11u8];
        let mut pad_i = 0;
        while data.len() < 19 {
            data.push(pad_bytes[pad_i & 1]);
            pad_i += 1;
        }

        // 2. GF(256) (poly 0x11D) 计算 7 字节 Reed-Solomon 纠错码字
        // 生成多项式 (x - a^0)..(x - a^6) 的系数（降幂，首项 1 省略）
        let gf_mul = |mut a: u8, mut b: u8| -> u8 {
            let mut p = 0u8;
            for _ in 0..8 {
                if (b & 1) != 0 {
                    p ^= a;
                }
                let hi = a & 0x80;
                a <<= 1;
                if hi != 0 {
                    a ^= 0x1D;
                }
                b >>= 1;
            }
            p
        };
        let gen = [0x7Fu8, 0x7Au8, 0x9Au8, 0xA4u8, 0x0Bu8, 0x44u8, 0x75u8];
        let mut ec = [0u8; 7];
        for &b in &data {
            let factor = b ^ ec[0];
            ec.copy_within(1..7, 0);
            ec[6] = 0;
            for i in 0..7 {
                ec[i] ^= gf_mul(gen[i], factor);
            }
        }
        data.extend_from_slice(&ec);

        // 3. 填充 21×21 矩阵与保留功能区
        const N: usize = 21;
        let mut mat = [[false; N]; N];
        let mut reserved = [[false; N]; N];

        let place_finder =
            |mat: &mut [[bool; N]; N], res: &mut [[bool; N]; N], ox: isize, oy: isize| {
                for dy in -1..=7 {
                    for dx in -1..=7 {
                        let x = ox + dx;
                        let y = oy + dy;
                        if x < 0 || y < 0 || x >= N as isize || y >= N as isize {
                            continue;
                        }
                        res[y as usize][x as usize] = true;
                        let dark = (0..=6).contains(&dx)
                            && (0..=6).contains(&dy)
                            && (dx == 0
                                || dx == 6
                                || dy == 0
                                || dy == 6
                                || ((2..=4).contains(&dx) && (2..=4).contains(&dy)));
                        mat[y as usize][x as usize] = dark;
                    }
                }
            };
        place_finder(&mut mat, &mut reserved, 0, 0);
        place_finder(&mut mat, &mut reserved, 14, 0);
        place_finder(&mut mat, &mut reserved, 0, 14);

        for i in 8..13 {
            reserved[6][i] = true;
            mat[6][i] = i % 2 == 0;
            reserved[i][6] = true;
            mat[i][6] = i % 2 == 0;
        }
        // Format info reserved cells + dark module
        for i in 0..9 {
            if i != 6 {
                reserved[8][i] = true;
                reserved[i][8] = true;
            }
        }
        for i in 0..8 {
            reserved[8][N - 1 - i] = true;
            reserved[N - 1 - i][8] = true;
        }
        reserved[13][8] = true;
        mat[13][8] = true;

        // 4. 蛇形填充数据比特并应用 Mask 0: (row + col) % 2 == 0
        let mut bit_idx = 0usize;
        let mut col = (N - 1) as isize;
        let mut upward = true;
        while col > 0 {
            if col == 6 {
                col -= 1;
            }
            for step in 0..N {
                let row = if upward { N - 1 - step } else { step };
                for dc in 0..2 {
                    let c = (col - dc) as usize;
                    if reserved[row][c] {
                        continue;
                    }
                    let byte = data.get(bit_idx / 8).copied().unwrap_or(0);
                    let bit = ((byte >> (7 - (bit_idx % 8))) & 1) != 0;
                    bit_idx += 1;
                    mat[row][c] = bit ^ (row + c).is_multiple_of(2);
                }
            }
            upward = !upward;
            col -= 2;
        }

        // 5. 写入 Level L + Mask 0 格式信息（15-bit: 0b111011111000100）
        let fmt: u16 = 0b111_0111_1100_0100;
        let fmt_bit = |i: usize| ((fmt >> (14 - i)) & 1) != 0;
        let coords_a = [
            (8, 0),
            (8, 1),
            (8, 2),
            (8, 3),
            (8, 4),
            (8, 5),
            (8, 7),
            (8, 8),
            (7, 8),
            (5, 8),
            (4, 8),
            (3, 8),
            (2, 8),
            (1, 8),
            (0, 8),
        ];
        let coords_b = [
            (20, 8),
            (19, 8),
            (18, 8),
            (17, 8),
            (16, 8),
            (15, 8),
            (14, 8),
            (8, 13),
            (8, 14),
            (8, 15),
            (8, 16),
            (8, 17),
            (8, 18),
            (8, 19),
            (8, 20),
        ];
        for i in 0..15 {
            let dark = fmt_bit(i);
            mat[coords_a[i].0][coords_a[i].1] = dark;
            mat[coords_b[i].0][coords_b[i].1] = dark;
        }

        // 6. 渲染为带 4 模块静区的 BGRA 图像
        let quiet = 4usize;
        let side = (N + quiet * 2) * module_px;
        let mut bgra = vec![255u8; side * side * 4];
        for my in 0..(N + quiet * 2) {
            for mx in 0..(N + quiet * 2) {
                let is_dark = if mx >= quiet && mx < quiet + N && my >= quiet && my < quiet + N {
                    mat[my - quiet][mx - quiet]
                } else {
                    false
                };
                let dark = is_dark ^ invert;
                let v = if dark { 12u8 } else { 248u8 };
                for dy in 0..module_px {
                    let py = my * module_px + dy;
                    for dx in 0..module_px {
                        let px = mx * module_px + dx;
                        let off = (py * side + px) * 4;
                        bgra[off] = v;
                        bgra[off + 1] = v;
                        bgra[off + 2] = v;
                        bgra[off + 3] = 255;
                    }
                }
            }
        }
        (bgra, side as u32, side as u32)
    }

    #[test]
    fn decodes_standard_and_inverted_qr_and_detects_urls() {
        let (bgra, w, h) = encode_v1_l_qr_bgra(b"https://rust.rs", 6, false);
        let res = decode_qr_bgra(&bgra, w, h);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].text, "https://rust.rs");
        assert!(res[0].is_url);

        // 暗底白码（反色二维码）同样可正常解码
        let (inv_bgra, iw, ih) = encode_v1_l_qr_bgra("你好RustPin".as_bytes(), 6, true);
        let inv_res = decode_qr_bgra(&inv_bgra, iw, ih);
        assert_eq!(inv_res.len(), 1);
        assert_eq!(inv_res[0].text, "你好RustPin");
        assert!(!inv_res[0].is_url);

        // 空白画面快速返回空
        let blank = vec![240u8; 160 * 160 * 4];
        assert!(decode_qr_bgra(&blank, 160, 160).is_empty());
    }

    #[test]
    fn url_whitelist_rejects_dangerous_schemes() {
        assert!(is_safe_http_url("https://github.com/just4pepsi/RustPin"));
        assert!(is_safe_http_url("http://example.com/a?b=1"));
        assert!(!is_safe_http_url("file:///C:/Windows/System32/cmd.exe"));
        assert!(!is_safe_http_url("javascript:alert(1)"));
        assert!(!is_safe_http_url("ms-msdt:/id"));
        assert!(!is_safe_http_url("https://bad host/a"));
        assert!(!is_safe_http_url("https://localhost"));
        assert!(!is_safe_http_url("纯文本内容"));
    }
}
