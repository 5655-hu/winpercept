//! Pure-Rust Set-of-Marks (`SoM`) visual helpers: password/secret black-boxing,
//! ROI cropping/resizing, fast luma-contrast CV candidate proposals, 5x7 bitmap badge
//! overlay rendering, and PNG+base64 encoding.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use std::collections::VecDeque;
use wp_core::error::{ErrorCode, WpError};
use wp_core::protocol::Rect;
use wp_core::visual::CandidateBox;

const SOM_PALETTE_BGRA: [[u8; 4]; 5] = [
    [30, 30, 235, 255],
    [225, 115, 0, 255],
    [40, 175, 20, 255],
    [195, 30, 195, 255],
    [0, 150, 235, 255],
];

pub(crate) fn fill_black_box(bgra: &mut [u8], buf_w: u32, buf_h: u32, rect: Rect) {
    let needed = (buf_w as usize)
        .saturating_mul(buf_h as usize)
        .saturating_mul(4);
    if buf_w == 0 || buf_h == 0 || bgra.len() < needed {
        return;
    }
    let x0 = rect.left.clamp(0, buf_w as i32) as u32;
    let y0 = rect.top.clamp(0, buf_h as i32) as u32;
    let x1 = rect.right.clamp(0, buf_w as i32) as u32;
    let y1 = rect.bottom.clamp(0, buf_h as i32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    for y in y0..y1 {
        let row = (y as usize) * (buf_w as usize) * 4;
        for x in x0..x1 {
            let idx = row + (x as usize) * 4;
            bgra[idx..idx + 4].copy_from_slice(&[0, 0, 0, 255]);
        }
    }
}

pub(crate) fn crop_bgra(bgra: &[u8], src_w: u32, src_h: u32, crop: Rect) -> (u32, u32, Vec<u8>) {
    let needed = (src_w as usize)
        .saturating_mul(src_h as usize)
        .saturating_mul(4);
    if src_w == 0 || src_h == 0 || bgra.len() < needed {
        return (0, 0, Vec::new());
    }
    let x0 = crop.left.clamp(0, src_w as i32) as u32;
    let y0 = crop.top.clamp(0, src_h as i32) as u32;
    let x1 = crop.right.clamp(0, src_w as i32) as u32;
    let y1 = crop.bottom.clamp(0, src_h as i32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return (0, 0, Vec::new());
    }
    let cw = x1 - x0;
    let ch = y1 - y0;
    let row_bytes = (cw as usize) * 4;
    let mut out = vec![0u8; row_bytes * (ch as usize)];
    for dy in 0..ch {
        let sy = y0 + dy;
        let src_off = ((sy as usize) * (src_w as usize) + (x0 as usize)) * 4;
        let dst_off = (dy as usize) * row_bytes;
        out[dst_off..dst_off + row_bytes].copy_from_slice(&bgra[src_off..src_off + row_bytes]);
    }
    (cw, ch, out)
}

pub(crate) fn resize_bgra_nearest(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let src_len = (src_w as usize)
        .saturating_mul(src_h as usize)
        .saturating_mul(4);
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 || bgra.len() < src_len {
        return Vec::new();
    }
    if src_w == dst_w && src_h == dst_h {
        return bgra[..src_len].to_vec();
    }
    let mut out = vec![
        0u8;
        (dst_w as usize)
            .saturating_mul(dst_h as usize)
            .saturating_mul(4)
    ];
    for dy in 0..dst_h {
        let sy = ((dy as u64 * src_h as u64) / dst_h as u64).min(src_h as u64 - 1) as usize;
        for dx in 0..dst_w {
            let sx = ((dx as u64 * src_w as u64) / dst_w as u64).min(src_w as u64 - 1) as usize;
            let src_idx = (sy * src_w as usize + sx) * 4;
            let dst_idx = (dy as usize * dst_w as usize + dx as usize) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&bgra[src_idx..src_idx + 4]);
        }
    }
    out
}

#[inline]
fn bgra_luma(bgra: &[u8], idx: usize) -> u8 {
    let b = bgra[idx] as u32;
    let g = bgra[idx + 1] as u32;
    let r = bgra[idx + 2] as u32;
    ((r * 77 + g * 150 + b * 29) >> 8) as u8
}

pub(crate) fn propose_cv_candidates(bgra: &[u8], width: u32, height: u32) -> Vec<CandidateBox> {
    const CELL: u32 = 8;
    let needed = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width < 16 || height < 16 || bgra.len() < needed {
        return Vec::new();
    }
    let gw = (width / CELL) as usize;
    let gh = (height / CELL) as usize;
    if gw == 0 || gh == 0 {
        return Vec::new();
    }

    let mut active = vec![false; gw * gh];
    for gy in 0..gh {
        for gx in 0..gw {
            let x0 = gx * CELL as usize;
            let y0 = gy * CELL as usize;
            let x1 = (x0 + CELL as usize + 1).min(width as usize);
            let y1 = (y0 + CELL as usize + 1).min(height as usize);
            let mut min_l = 255u8;
            let mut max_l = 0u8;
            let mut edge_sum = 0u32;
            for py in y0..y1 {
                let row = py * (width as usize) * 4;
                let mut prev = bgra_luma(bgra, row + x0 * 4);
                for px in x0..x1 {
                    let l = bgra_luma(bgra, row + px * 4);
                    min_l = min_l.min(l);
                    max_l = max_l.max(l);
                    edge_sum += l.abs_diff(prev) as u32;
                    if py + 1 < y1 {
                        let below = bgra_luma(bgra, (py + 1) * (width as usize) * 4 + px * 4);
                        edge_sum += l.abs_diff(below) as u32;
                    }
                    prev = l;
                }
            }
            if (max_l - min_l) >= 28 || edge_sum >= 140 {
                active[gy * gw + gx] = true;
            }
        }
    }

    let mut visited = vec![false; gw * gh];
    let mut queue = VecDeque::new();
    let mut boxes = Vec::new();
    let max_area = ((width as i64) * (height as i64) * 85) / 100;

    for sy in 0..gh {
        for sx in 0..gw {
            let start = sy * gw + sx;
            if !active[start] || visited[start] {
                continue;
            }
            visited[start] = true;
            queue.push_back((sx, sy));
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (sx, sy, sx, sy);
            while let Some((cx, cy)) = queue.pop_front() {
                min_x = min_x.min(cx);
                min_y = min_y.min(cy);
                max_x = max_x.max(cx);
                max_y = max_y.max(cy);
                let neighbors = [
                    (cx.wrapping_sub(1), cy, cx > 0),
                    (cx + 1, cy, cx + 1 < gw),
                    (cx, cy.wrapping_sub(1), cy > 0),
                    (cx, cy + 1, cy + 1 < gh),
                ];
                for (nx, ny, ok) in neighbors {
                    if ok {
                        let nidx = ny * gw + nx;
                        if active[nidx] && !visited[nidx] {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }
            let rect = Rect {
                left: (min_x as i32) * (CELL as i32),
                top: (min_y as i32) * (CELL as i32),
                right: (((max_x + 1) as i32) * (CELL as i32)).min(width as i32),
                bottom: (((max_y + 1) as i32) * (CELL as i32)).min(height as i32),
            };
            if rect.width() >= 16 && rect.height() >= 12 && rect.area() < max_area {
                boxes.push(CandidateBox {
                    rect,
                    text: String::new(),
                    source: "cv".to_string(),
                    score: 0.55,
                });
            }
        }
    }
    boxes.truncate(48);
    boxes
}

fn set_px(bgra: &mut [u8], w: u32, h: u32, x: i32, y: i32, color: [u8; 4]) {
    if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
        let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
        bgra[idx..idx + 4].copy_from_slice(&color);
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'v' | 'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'e' | 'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        _ => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
    }
}

pub(crate) fn draw_som_overlay(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    marks: &[(String, Rect)],
    scale: f64,
) {
    let needed = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0 || height == 0 || bgra.len() < needed {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };

    for (idx, (label, raw_rect)) in marks.iter().enumerate() {
        let color = SOM_PALETTE_BGRA[idx % SOM_PALETTE_BGRA.len()];
        let x0 = ((raw_rect.left as f64) * s)
            .round()
            .clamp(0.0, width as f64) as i32;
        let y0 = ((raw_rect.top as f64) * s)
            .round()
            .clamp(0.0, height as f64) as i32;
        let x1 = ((raw_rect.right as f64) * s)
            .round()
            .clamp(0.0, width as f64) as i32;
        let y1 = ((raw_rect.bottom as f64) * s)
            .round()
            .clamp(0.0, height as f64) as i32;
        if x1 - x0 < 2 || y1 - y0 < 2 {
            continue;
        }

        for t in 0..2 {
            for x in x0..x1 {
                set_px(bgra, width, height, x, y0 + t, color);
                set_px(bgra, width, height, x, y1 - 1 - t, color);
            }
            for y in y0..y1 {
                set_px(bgra, width, height, x0 + t, y, color);
                set_px(bgra, width, height, x1 - 1 - t, y, color);
            }
        }

        let chars: Vec<char> = label.chars().take(6).collect();
        if chars.is_empty() {
            continue;
        }
        let badge_w = (chars.len() as i32) * 6 + 3;
        let badge_h = 11i32;
        let bx = x0.min((width as i32 - badge_w).max(0));
        let by = if y0 >= badge_h {
            y0 - badge_h
        } else {
            y0.min((height as i32 - badge_h).max(0))
        };

        for y in by..(by + badge_h) {
            for x in bx..(bx + badge_w) {
                set_px(bgra, width, height, x, y, color);
            }
        }
        for (ci, ch) in chars.iter().enumerate() {
            let rows = glyph_5x7(*ch);
            let cx = bx + 2 + (ci as i32) * 6;
            let cy = by + 2;
            for (ry, bits) in rows.iter().enumerate() {
                for rx in 0..5 {
                    if (bits >> (4 - rx)) & 1 == 1 {
                        set_px(
                            bgra,
                            width,
                            height,
                            cx + rx,
                            cy + ry as i32,
                            [255, 255, 255, 255],
                        );
                    }
                }
            }
        }
    }
}

pub(crate) fn encode_bgra_to_png_base64(
    bgra: &[u8],
    width: u32,
    height: u32,
) -> Result<String, WpError> {
    let needed = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0 || height == 0 || bgra.len() < needed {
        return Err(WpError::new(
            ErrorCode::ZeroBounds,
            format!("cannot encode PNG for {width}x{height} len={}", bgra.len()),
        ));
    }
    let mut rgba = Vec::with_capacity(needed);
    for px in bgra[..needed].chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("png write_header failed: {e}"),
            )
        })?;
        writer.write_image_data(&rgba).map_err(|e| {
            WpError::new(
                ErrorCode::InternalError,
                format!("png write_image_data failed: {e}"),
            )
        })?;
    }
    Ok(BASE64_STANDARD.encode(&png_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_box_masking_clamps_and_zeros_rgb() {
        let mut buf = vec![200u8; 8 * 8 * 4];
        fill_black_box(
            &mut buf,
            8,
            8,
            Rect {
                left: -2,
                top: 2,
                right: 4,
                bottom: 5,
            },
        );
        for y in 0..8 {
            for x in 0..8 {
                let idx = (y * 8 + x) * 4;
                if x < 4 && (2..5).contains(&y) {
                    assert_eq!(&buf[idx..idx + 4], &[0, 0, 0, 255]);
                } else {
                    assert_eq!(&buf[idx..idx + 4], &[200, 200, 200, 200]);
                }
            }
        }
    }

    #[test]
    fn crop_and_resize_preserve_expected_pixels() {
        let mut src = vec![0u8; 4 * 4 * 4];
        for y in 0..4usize {
            for x in 0..4usize {
                let idx = (y * 4 + x) * 4;
                src[idx..idx + 4].copy_from_slice(&[x as u8 * 10, y as u8 * 10, 50, 255]);
            }
        }
        let (cw, ch, cropped) = crop_bgra(
            &src,
            4,
            4,
            Rect {
                left: 1,
                top: 1,
                right: 3,
                bottom: 3,
            },
        );
        assert_eq!((cw, ch), (2, 2));
        assert_eq!(&cropped[0..4], &[10, 10, 50, 255]);

        let resized = resize_bgra_nearest(&cropped, 2, 2, 4, 4);
        assert_eq!(resized.len(), 4 * 4 * 4);
        assert_eq!(&resized[0..4], &[10, 10, 50, 255]);
        assert_eq!(
            &resized[3 * 4 + 3 * 16..3 * 4 + 3 * 16 + 4],
            &[20, 20, 50, 255]
        );
    }

    #[test]
    fn propose_cv_candidates_detects_high_contrast_button() {
        let (w, h) = (96u32, 64u32);
        let mut buf = vec![240u8; (w * h * 4) as usize];
        for y in 16..32u32 {
            for x in 16..48u32 {
                let idx = ((y * w + x) * 4) as usize;
                buf[idx..idx + 4].copy_from_slice(&[10, 10, 10, 255]);
            }
        }
        let cands = propose_cv_candidates(&buf, w, h);
        assert!(!cands.is_empty());
        assert!(cands
            .iter()
            .any(|c| c.rect.left <= 16 && c.rect.right >= 40));
    }

    #[test]
    fn draw_som_overlay_renders_border_and_5x7_badge() {
        let (w, h) = (64u32, 48u32);
        let mut buf = vec![255u8; (w * h * 4) as usize];
        let marks = vec![(
            "v1".to_string(),
            Rect {
                left: 10,
                top: 16,
                right: 50,
                bottom: 40,
            },
        )];
        draw_som_overlay(&mut buf, w, h, &marks, 1.0);
        let border_idx = (16 * w as usize + 10) * 4;
        assert_eq!(&buf[border_idx..border_idx + 4], &SOM_PALETTE_BGRA[0]);
        let badge_idx = (5 * w as usize + 10) * 4;
        assert_eq!(&buf[badge_idx..badge_idx + 4], &SOM_PALETTE_BGRA[0]);
    }

    #[test]
    fn encode_bgra_to_png_base64_roundtrips_via_png_decoder() {
        let bgra = vec![
            10u8, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
        ];
        let b64 = encode_bgra_to_png_base64(&bgra, 2, 2).expect("png encode");
        let bytes = BASE64_STANDARD.decode(b64).expect("base64 decode");
        let decoder = png::Decoder::new(bytes.as_slice());
        let mut reader = decoder.read_info().expect("png header");
        let mut out = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut out).expect("png frame");
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(&out[0..4], &[30, 20, 10, 255]);
    }
}
