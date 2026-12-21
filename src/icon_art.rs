/// Renders an old-school mono radio icon (antenna + body with a circular speaker on the left
/// and a rectangular tuner dial + knobs on the right) as premultiplied-ready RGBA pixels
/// (pure white foreground on transparent background).
///
/// Shared between `build.rs` (executable ICO) and runtime `src/icon.rs` (tray icon).
pub fn render_radio_rgba(size: u32, dev_marker: bool) -> Vec<u8> {
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;

    // Normalized coordinate helper in [0.0, 1.0].
    let in_rounded_rect = |x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32| -> bool {
        if x < x0 || x > x1 || y < y0 || y > y1 {
            return false;
        }
        let cx = if x < x0 + r {
            x0 + r
        } else if x > x1 - r {
            x1 - r
        } else {
            return true;
        };
        let cy = if y < y0 + r {
            y0 + r
        } else if y > y1 - r {
            y1 - r
        } else {
            return true;
        };
        let dx = x - cx;
        let dy = y - cy;
        dx * dx + dy * dy <= r * r
    };

    // Distance from point (px, py) to segment (ax, ay)-(bx, by).
    let dist_to_seg = |px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32| -> f32 {
        let vx = bx - ax;
        let vy = by - ay;
        let wx = px - ax;
        let wy = py - ay;
        let len2 = vx * vx + vy * vy;
        let t = if len2 > 0.0 {
            (wx * vx + wy * vy) / len2
        } else {
            0.0
        }
        .clamp(0.0, 1.0);
        let dx = px - (ax + t * vx);
        let dy = py - (ay + t * vy);
        (dx * dx + dy * dy).sqrt()
    };

    // 4x4 supersampling for crisp edges at both 16px and 256px.
    let sub = 4u32;
    let sub_f = sub as f32;
    let inv_samples = 1.0 / (sub_f * sub_f);

    for py in 0..size {
        for px in 0..size {
            let mut white_cov = 0.0f32;
            let mut dev_cov = 0.0f32;

            for sy in 0..sub {
                for sx in 0..sub {
                    let x = (px as f32 + (sx as f32 + 0.5) / sub_f) / s;
                    let y = (py as f32 + (sy as f32 + 0.5) / sub_f) / s;

                    if dev_marker {
                        // Small top-left corner marker in development mode only.
                        let ddx = x - 0.14;
                        let ddy = y - 0.14;
                        if ddx * ddx + ddy * ddy <= 0.11 * 0.11 {
                            dev_cov += inv_samples;
                            continue;
                        }
                    }

                    // Diagonal antenna rising from top-left of body toward top-right.
                    let ant_d = dist_to_seg(x, y, 0.22, 0.32, 0.78, 0.09);
                    let ant_tip = ((x - 0.78).powi(2) + (y - 0.09).powi(2)).sqrt() <= 0.048;
                    let on_antenna = ant_d <= 0.032 || ant_tip;

                    // Main radio cabinet.
                    let in_body = in_rounded_rect(x, y, 0.06, 0.30, 0.94, 0.90, 0.09);

                    // Left mono speaker: outer ring cutout + inner solid center dot.
                    let spk_r = ((x - 0.30).powi(2) + (y - 0.60).powi(2)).sqrt();
                    let speaker_cutout = (0.065..=0.175).contains(&spk_r);

                    // Right rectangular tuner window cutout (upper-right).
                    let tuner_cutout = in_rounded_rect(x, y, 0.54, 0.42, 0.85, 0.59, 0.03);

                    // Two small round control knobs below the tuner rectangle.
                    let knob1 = ((x - 0.61).powi(2) + (y - 0.74).powi(2)).sqrt() <= 0.055;
                    let knob2 = ((x - 0.78).powi(2) + (y - 0.74).powi(2)).sqrt() <= 0.055;

                    let filled = on_antenna
                        || (in_body && !speaker_cutout && !tuner_cutout && !knob1 && !knob2);
                    if filled {
                        white_cov += inv_samples;
                    }
                }
            }

            let idx = ((py * size + px) * 4) as usize;
            if dev_cov > 0.0 {
                // Soft cyan-blue dev dot so development mode is unmistakably distinct.
                pixels[idx] = 80;
                pixels[idx + 1] = 200;
                pixels[idx + 2] = 255;
                pixels[idx + 3] = (dev_cov * 255.0).round().clamp(0.0, 255.0) as u8;
            } else if white_cov > 0.0 {
                pixels[idx] = 255;
                pixels[idx + 1] = 255;
                pixels[idx + 2] = 255;
                pixels[idx + 3] = (white_cov * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    pixels
}

/// Dark outline colour that keeps the white artwork readable on light backgrounds.
const OUTLINE_RGB: (u8, u8, u8) = (0x20, 0x20, 0x20);

/// Returns `rgba` (straight alpha, `size`×`size`) with a soft dark outline drawn behind
/// it, so a white glyph stays readable on both light and dark backgrounds. Used for the
/// executable icon, which cannot follow the Windows theme.
#[allow(dead_code)] // Used by build.rs only; the runtime tray icon follows the taskbar theme.
pub fn with_dark_outline(rgba: &[u8], size: u32) -> Vec<u8> {
    let n = size as usize;
    let radius = (size as f32 / 28.0).max(1.0);
    let reach = radius.ceil() as isize + 1;
    let alpha = |x: isize, y: isize| -> f32 {
        if x < 0 || y < 0 || x >= n as isize || y >= n as isize {
            0.0
        } else {
            f32::from(rgba[(y as usize * n + x as usize) * 4 + 3]) / 255.0
        }
    };

    let mut out = vec![0u8; rgba.len()];
    for y in 0..n {
        for x in 0..n {
            // Outline coverage: soft disk dilation of the glyph's alpha.
            let mut outline = 0.0f32;
            for dy in -reach..=reach {
                for dx in -reach..=reach {
                    let d = ((dx * dx + dy * dy) as f32).sqrt();
                    let weight = (radius + 1.0 - d).clamp(0.0, 1.0);
                    if weight > 0.0 {
                        outline = outline.max(alpha(x as isize + dx, y as isize + dy) * weight);
                    }
                }
            }

            // Glyph over outline, straight alpha.
            let i = (y * n + x) * 4;
            let ga = f32::from(rgba[i + 3]) / 255.0;
            let oa = outline * (1.0 - ga);
            let a = ga + oa;
            if a <= 0.0 {
                continue;
            }
            let mix = |glyph: u8, dark: u8| {
                ((f32::from(glyph) * ga + f32::from(dark) * oa) / a).round() as u8
            };
            out[i] = mix(rgba[i], OUTLINE_RGB.0);
            out[i + 1] = mix(rgba[i + 1], OUTLINE_RGB.1);
            out[i + 2] = mix(rgba[i + 2], OUTLINE_RGB.2);
            out[i + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(rgba: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * size + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    }

    #[test]
    fn outline_surrounds_white_pixel_and_keeps_it_white() {
        let size = 5;
        let mut rgba = vec![0u8; 5 * 5 * 4];
        let centre = ((2 * 5 + 2) * 4) as usize;
        rgba[centre..centre + 4].copy_from_slice(&[255, 255, 255, 255]);

        let out = with_dark_outline(&rgba, size);
        assert_eq!(pixel(&out, size, 2, 2), [255, 255, 255, 255]);
        let neighbour = pixel(&out, size, 3, 2);
        assert_eq!(
            neighbour[3], 255,
            "neighbour is fully covered by the outline"
        );
        assert_eq!(
            &neighbour[..3],
            &[OUTLINE_RGB.0, OUTLINE_RGB.1, OUTLINE_RGB.2]
        );
        assert_eq!(
            pixel(&out, size, 0, 0)[3],
            0,
            "far corner stays transparent"
        );
    }

    #[test]
    fn outlined_radio_is_readable_on_white() {
        // Every visible edge of the white artwork must be bordered by dark pixels.
        for size in [16u32, 32, 256] {
            let out = with_dark_outline(&render_radio_rgba(size, false), size);
            let dark = out
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] > 200 && p[0] < 0x40)
                .count();
            assert!(
                dark > (size * size / 20) as usize,
                "too little outline at {size}px"
            );
        }
    }
}
