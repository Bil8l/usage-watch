//! Shared Glass Burn SDF icon renderer (RGBA) + minimal pure-Rust PNG encoder.
//! Used by macOS menu bar / dock icons, Linux GTK/AppIndicator tray icons, and tests.

fn parse_accent_hex(accent_hex: &str) -> [f64; 3] {
    let hex = accent_hex.trim().strip_prefix('#').unwrap_or(accent_hex.trim());
    if hex.len() >= 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&hex[0..2], 16),
            u8::from_str_radix(&hex[2..4], 16),
            u8::from_str_radix(&hex[4..6], 16),
        ) {
            return [r as f64, g as f64, b as f64];
        }
    }
    [0x70 as f64, 0xEB as f64, 0xC0 as f64]
}

/// Renders the Glass Burn app/tray icon into a top-down RGBA8888 buffer (`size * size * 4` bytes).
pub fn render_glass_burn_rgba(accent_hex: &str, size: u32) -> Vec<u8> {
    let size = size.clamp(16, 1024);
    let accent = parse_accent_hex(accent_hex);
    let is_alert = accent[0] > 180.0;

    let center_bot = if is_alert {
        [accent[0] * 0.82, accent[1] * 0.58, accent[2] * 0.52]
    } else {
        [234.0, 88.0, 12.0]
    };
    let center_top = if is_alert {
        accent
    } else {
        [254.0, 240.0, 138.0]
    };
    let bars: [(f64, f64, f64, f64, f64, f64, [f64; 3], [f64; 3]); 3] = [
        (66.0, 194.0, 92.0, 86.0, 0.48, 13.0, [2.0, 132.0, 199.0], [125.0, 211.0, 252.0]),
        (116.0, 194.0, 146.0, 62.0, 0.76, 14.0, center_bot, center_top),
        (168.0, 194.0, 194.0, 86.0, 0.64, 13.0, [5.0, 150.0, 105.0], [110.0, 231.0, 183.0]),
    ];

    let scale = (size as f64) / 256.0;
    let aa = (1.0 / scale).max(1.0);
    let mut pixels = vec![0u8; (size * size * 4) as usize];

    for y in 0..size {
        for x in 0..size {
            let px = (x as f64 + 0.5) / scale;
            let py = (y as f64 + 0.5) / scale;

            // Rounded squircle SDF: rect x=4..252, y=4..252, rx=56
            let qx = (px - 128.0).abs() - 68.0;
            let qy = (py - 128.0).abs() - 68.0;
            let sdf = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - 56.0;
            let alpha = ((-sdf) / aa + 0.5).clamp(0.0, 1.0);
            let a = (255.0 * alpha).round().clamp(0.0, 255.0) as u8;
            if a == 0 {
                continue;
            }

            let bg_t = ((px + py) / 512.0).clamp(0.0, 1.0);
            let mut rgb = [
                22.0 + bg_t * (7.0 - 22.0),
                32.0 + bg_t * (9.0 - 32.0),
                56.0 + bg_t * (15.0 - 56.0),
            ];

            let shim_line = py + px * 0.45;
            if shim_line < 210.0 {
                let s = ((1.0 - (px + py) / 360.0).clamp(0.0, 1.0)) * 0.11;
                for c in 0..3 {
                    rgb[c] += (255.0 - rgb[c]) * s;
                }
            }

            let rim_dist = (sdf + 2.5).abs();
            if rim_dist < aa * 1.4 {
                let rim_cov = (1.0 - rim_dist / (aa * 1.4)).clamp(0.0, 1.0);
                let rim_op =
                    0.08 + 0.24 * (1.0 - ((px + py) / 512.0 - 0.5).abs() * 2.0).max(0.0).powi(2);
                let k = rim_cov * (0.28 - rim_op * 0.5);
                for c in 0..3 {
                    rgb[c] += (255.0 - rgb[c]) * k;
                }
            }

            for &(x1, y1, x2, y2, frac, hw, bot_col, top_col) in &bars {
                let dx = x2 - x1;
                let dy = y2 - y1;
                let len2 = dx * dx + dy * dy;
                let t_full = (((px - x1) * dx + (py - y1) * dy) / len2).clamp(0.0, 1.0);
                let d_full = (px - x1 - t_full * dx).hypot(py - y1 - t_full * dy);
                let track_cov = ((hw - d_full) / aa + 0.5).clamp(0.0, 1.0);
                if track_cov > 0.0 {
                    let k = track_cov * 0.16;
                    for c in 0..3 {
                        rgb[c] += (255.0 - rgb[c]) * k;
                    }
                }

                let fx = x1 + dx * frac;
                let fy = y1 + dy * frac;
                let fdx = fx - x1;
                let fdy = fy - y1;
                let flen2 = fdx * fdx + fdy * fdy;
                let t_fill = (((px - x1) * fdx + (py - y1) * fdy) / flen2).clamp(0.0, 1.0);
                let d_fill = (px - x1 - t_fill * fdx).hypot(py - y1 - t_fill * fdy);
                let fill_cov = ((hw - d_fill) / aa + 0.5).clamp(0.0, 1.0);
                if fill_cov > 0.0 {
                    for c in 0..3 {
                        let bar_c = bot_col[c] + t_fill * (top_col[c] - bot_col[c]);
                        rgb[c] = rgb[c] + fill_cov * (bar_c - rgb[c]);
                    }
                }
            }

            let idx = ((y * size + x) * 4) as usize;
            pixels[idx] = rgb[0].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = rgb[1].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = rgb[2].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 3] = a;
        }
    }
    pixels
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encodes an RGBA8888 buffer into a valid PNG (using stored zlib blocks, zero external deps).
pub fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let stride = (width as usize) * 4;
    let mut raw = Vec::with_capacity((stride + 1) * (height as usize));
    for y in 0..(height as usize) {
        raw.push(0u8); // Filter type 0 (None)
        let row_start = y * stride;
        let row_end = (row_start + stride).min(rgba.len());
        raw.extend_from_slice(&rgba[row_start..row_end]);
    }

    // Minimal valid zlib stream using uncompressed DEFLATE blocks (65535 bytes max per block).
    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.push(0x78); // CMF: deflate, 32K window
    zlib.push(0x01); // FLG: FCHECK so (0x7801 % 31 == 0)
    let mut pos = 0usize;
    while pos < raw.len() {
        let chunk_len = (raw.len() - pos).min(65535);
        let is_final = (pos + chunk_len) >= raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len_u16 = chunk_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len;
    }
    if raw.is_empty() {
        zlib.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    ihdr[10] = 0; // deflate
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // no interlace
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_glass_burn_rgba_and_encodes_valid_png() {
        let rgba = render_glass_burn_rgba("#70EBC0", 32);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        // Center pixel should be opaque, corner pixel should be transparent (squircle)
        assert_eq!(rgba[3], 0);
        let center_a = rgba[((16 * 32 + 16) * 4) + 3];
        assert_eq!(center_a, 255);

        let png = encode_rgba_png(&rgba, 32, 32);
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert!(png.windows(4).any(|w| w == b"IHDR"));
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        assert!(png.windows(4).any(|w| w == b"IEND"));
    }
}
