//! Pure-Rust procedural textures and PNG loaders for the GLES2 renderer.
//!
//! All heavy pixel work (rounded corners, vinyl grooves, drop shadow,
//! cosine-eased linear-RGB gradient, radial glow, Wi-Fi icon, spinner) is
//! pre-baked once into compact RGBA textures so the `VideoCore` IV GPU only
//! performs cheap single-sample textured quad draws at 60 FPS.

use std::path::Path;

use anyhow::{Context, Result};
use image::imageops::FilterType;

use crate::common::protocol::{Rgb, ThemeColors};
use crate::common::wifi::WifiStatus;

/// Width of the seamless repeating 5-stop gradient strip texture.
pub const GRADIENT_TEX_WIDTH: i32 = 256;
/// Dimension of the pre-baked square radial glow texture.
pub const GLOW_TEX_SIZE: i32 = 128;
/// Dimension of the pre-baked square drop-shadow texture.
pub const SHADOW_TEX_SIZE: i32 = 192;
/// Dimension of the pre-baked square vinyl disc texture.
pub const VINYL_TEX_SIZE: i32 = 512;
/// Dimension of the pre-baked refresh spinner ring texture.
pub const SPINNER_TEX_SIZE: i32 = 64;
/// Width of the top-right Wi-Fi indicator texture (4x supersampled feel).
pub const WIFI_TEX_WIDTH: i32 = 112;
/// Height of the top-right Wi-Fi indicator texture.
pub const WIFI_TEX_HEIGHT: i32 = 88;

/// Converts a clamped `0.0..=1.0` float to a `0..=255` byte.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn unit_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Converts an sRGB channel (`0..=255`) into linear light (`0.0..=1.0`).
fn srgb_to_linear(c: u8) -> f32 {
    let v = f32::from(c) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts a linear light channel (`0.0..=1.0`) back to sRGB (`0..=255`).
fn linear_to_srgb(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let s = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    unit_to_u8(s)
}

/// Smoothly blends two `[u8; 3]` colors in linear RGB using cosine easing
/// so stop boundaries have zero slope discontinuity (no hard Mach bands).
fn smooth_blend_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let ease = 0.5 - 0.5 * (t * std::f32::consts::PI).cos();
    let mix = |ca: u8, cb: u8| {
        let la = srgb_to_linear(ca);
        let lb = srgb_to_linear(cb);
        linear_to_srgb(la + (lb - la) * ease)
    };
    [mix(a[0], b[0]), mix(a[1], b[1]), mix(a[2], b[2])]
}

/// Builds a seamless 5-stop `GRADIENT_TEX_WIDTH x 1` RGBA strip from a theme
/// using cosine-eased linear-RGB blending to avoid visible hard stops.
pub fn build_gradient_strip(theme: &ThemeColors) -> Vec<u8> {
    let stops = [
        theme.bg,
        theme.primary,
        theme.secondary,
        theme.tertiary,
        theme.bg,
    ];
    let width = usize::try_from(GRADIENT_TEX_WIDTH).unwrap_or(256);
    let width_f = f32::from(u16::try_from(GRADIENT_TEX_WIDTH).unwrap_or(256));
    let mut pixels = Vec::with_capacity(width * 4);
    for i in 0..GRADIENT_TEX_WIDTH {
        let u = f32::from(u16::try_from(i).unwrap_or(0)) / width_f;
        let scaled = u * 4.0;
        let seg = scaled.floor();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let idx = (seg as usize).min(3);
        let frac = scaled - seg;
        let c = smooth_blend_rgb(stops[idx], stops[idx + 1], frac);
        pixels.extend_from_slice(&[c[0], c[1], c[2], 255]);
    }
    pixels
}

/// Pre-bakes a soft radial glow texture (`GLOW_TEX_SIZE x GLOW_TEX_SIZE` RGBA).
pub fn build_glow_texture() -> Vec<u8> {
    let size = usize::try_from(GLOW_TEX_SIZE).unwrap_or(128);
    let denom = f32::from(u16::try_from(GLOW_TEX_SIZE - 1).unwrap_or(127));
    let mut pixels = Vec::with_capacity(size * size * 4);
    for y in 0..GLOW_TEX_SIZE {
        let ny = (f32::from(u16::try_from(y).unwrap_or(0)) / denom) * 2.0 - 1.0;
        for x in 0..GLOW_TEX_SIZE {
            let nx = (f32::from(u16::try_from(x).unwrap_or(0)) / denom) * 2.0 - 1.0;
            let dist = (nx * nx + ny * ny).sqrt();
            let t = ((1.0 - dist) / (1.0 - 0.22)).clamp(0.0, 1.0);
            let alpha = t * t * (3.0 - 2.0 * t);
            pixels.extend_from_slice(&[255, 255, 255, unit_to_u8(alpha)]);
        }
    }
    pixels
}

/// Pre-bakes a soft rounded-rectangle drop shadow (`SHADOW_TEX_SIZE x SHADOW_TEX_SIZE`).
pub fn build_shadow_texture() -> Vec<u8> {
    let size = usize::try_from(SHADOW_TEX_SIZE).unwrap_or(192);
    let denom = f32::from(u16::try_from(SHADOW_TEX_SIZE - 1).unwrap_or(191));
    let mut pixels = Vec::with_capacity(size * size * 4);
    let half_box = 0.72_f32;
    let corner_r = 0.08_f32;
    let blur = 0.22_f32;
    for y in 0..SHADOW_TEX_SIZE {
        let ny = (f32::from(u16::try_from(y).unwrap_or(0)) / denom) * 2.0 - 1.0;
        for x in 0..SHADOW_TEX_SIZE {
            let nx = (f32::from(u16::try_from(x).unwrap_or(0)) / denom) * 2.0 - 1.0;
            let qx = (nx.abs() - (half_box - corner_r)).max(0.0);
            let qy = (ny.abs() - (half_box - corner_r)).max(0.0);
            let sdf = (qx * qx + qy * qy).sqrt() - corner_r;
            let t = (1.0 - (sdf / blur)).clamp(0.0, 1.0);
            let alpha = t * t * (3.0 - 2.0 * t) * 0.65;
            pixels.extend_from_slice(&[0, 0, 0, unit_to_u8(alpha)]);
        }
    }
    pixels
}

/// Pre-bakes a realistic spinning vinyl record texture (`VINYL_TEX_SIZE x VINYL_TEX_SIZE`).
pub fn build_vinyl_texture() -> Vec<u8> {
    let size = usize::try_from(VINYL_TEX_SIZE).unwrap_or(512);
    let denom = f32::from(u16::try_from(VINYL_TEX_SIZE - 1).unwrap_or(511));
    let mut pixels = Vec::with_capacity(size * size * 4);
    for y in 0..VINYL_TEX_SIZE {
        let ny = (f32::from(u16::try_from(y).unwrap_or(0)) / denom) * 2.0 - 1.0;
        for x in 0..VINYL_TEX_SIZE {
            let nx = (f32::from(u16::try_from(x).unwrap_or(0)) / denom) * 2.0 - 1.0;
            let r = (nx * nx + ny * ny).sqrt();
            if r > 0.99 {
                pixels.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            // Anti-aliased outer edge
            let edge_alpha = ((0.99 - r) / 0.015).clamp(0.0, 1.0);
            // Center spindle hole
            if r < 0.045 {
                let hole_alpha = ((r - 0.035) / 0.010).clamp(0.0, 1.0);
                pixels.extend_from_slice(&[18, 18, 22, unit_to_u8(hole_alpha)]);
                continue;
            }
            // Center label
            if r < 0.30 {
                let ring = if r > 0.285 { 0.80 } else { 1.0 };
                pixels.extend_from_slice(&[
                    unit_to_u8(0.16 * ring),
                    unit_to_u8(0.16 * ring),
                    unit_to_u8(0.20 * ring),
                    unit_to_u8(edge_alpha),
                ]);
                continue;
            }
            // Vinyl grooves + subtle diagonal sheen (makes rotation visually legible)
            let groove = 0.5 + 0.5 * (r * 190.0).sin();
            let angle = ny.atan2(nx);
            let sheen = (angle * 2.0).sin().abs().powf(4.0) * 0.14;
            let base = 0.075 + groove * 0.045 + sheen;
            let rim = if r > 0.945 { 0.06 } else { 0.0 };
            let c = unit_to_u8(base + rim);
            pixels.extend_from_slice(&[
                c,
                c,
                unit_to_u8(base + rim + 0.015),
                unit_to_u8(edge_alpha),
            ]);
        }
    }
    pixels
}

/// Pre-bakes a smooth partial-ring spinner texture (`SPINNER_TEX_SIZE x SPINNER_TEX_SIZE`).
pub fn build_spinner_texture() -> Vec<u8> {
    let size = usize::try_from(SPINNER_TEX_SIZE).unwrap_or(64);
    let denom = f32::from(u16::try_from(SPINNER_TEX_SIZE - 1).unwrap_or(63));
    let mut pixels = Vec::with_capacity(size * size * 4);
    for y in 0..SPINNER_TEX_SIZE {
        let ny = (f32::from(u16::try_from(y).unwrap_or(0)) / denom) * 2.0 - 1.0;
        for x in 0..SPINNER_TEX_SIZE {
            let nx = (f32::from(u16::try_from(x).unwrap_or(0)) / denom) * 2.0 - 1.0;
            let r = (nx * nx + ny * ny).sqrt();
            let ring_dist = (r - 0.72).abs();
            let ring_alpha = (1.0 - (ring_dist - 0.09).max(0.0) / 0.06).clamp(0.0, 1.0);
            let angle = ny.atan2(nx);
            let arc =
                ((angle + std::f32::consts::PI) / (2.0 * std::f32::consts::PI)).clamp(0.0, 1.0);
            let sweep = if arc < 0.72 {
                1.0 - (0.72 - arc) * 0.65
            } else {
                0.0
            };
            pixels.extend_from_slice(&[255, 255, 255, unit_to_u8(ring_alpha * sweep)]);
        }
    }
    pixels
}

/// Pre-bakes the top-right phone-style Wi-Fi icon (`WIFI_TEX_WIDTH x WIFI_TEX_HEIGHT`).
pub fn build_wifi_icon_texture(status: WifiStatus) -> Vec<u8> {
    let w = usize::try_from(WIFI_TEX_WIDTH).unwrap_or(112);
    let h = usize::try_from(WIFI_TEX_HEIGHT).unwrap_or(88);
    let wf = f32::from(u16::try_from(WIFI_TEX_WIDTH).unwrap_or(112));
    let hf = f32::from(u16::try_from(WIFI_TEX_HEIGHT).unwrap_or(88));
    let cx = wf * 0.5;
    let cy = hf * 0.80;
    let radii = [20.0_f32, 36.0, 52.0];
    let thickness = 4.6_f32;
    let mut pixels = Vec::with_capacity(w * h * 4);

    for y in 0..WIFI_TEX_HEIGHT {
        let py = f32::from(u16::try_from(y).unwrap_or(0));
        for x in 0..WIFI_TEX_WIDTH {
            let px = f32::from(u16::try_from(x).unwrap_or(0));
            let dx = px - cx;
            let dy = cy - py;
            let dist = (dx * dx + dy * dy).sqrt();
            let in_cone = dy > 0.0 && dx.abs() <= dy * 1.12;

            let mut out = [0_u8, 0, 0, 0];

            // Base dot (bar 1)
            if dist <= 7.8 {
                let a = ((7.8 - dist) / 1.5).clamp(0.0, 1.0);
                let bright = status.connected && status.bars >= 1;
                let rgb = if bright {
                    [245, 247, 250]
                } else {
                    [90, 94, 104]
                };
                out = [rgb[0], rgb[1], rgb[2], unit_to_u8(a)];
            } else if in_cone {
                for (i, &rad) in radii.iter().enumerate() {
                    let d = (dist - rad).abs();
                    if d <= thickness + 1.5 {
                        let a = ((thickness + 1.5 - d) / 1.5).clamp(0.0, 1.0);
                        let req_bars = u8::try_from(i + 2).unwrap_or(4);
                        let lit = status.connected && status.bars >= req_bars;
                        let rgb = if lit { [245, 247, 250] } else { [90, 94, 104] };
                        out = [rgb[0], rgb[1], rgb[2], unit_to_u8(a)];
                    }
                }
            }

            // Diagonal red slash when disconnected
            if !status.connected {
                let sx = px / wf;
                let sy = py / hf;
                if (0.20..=0.80).contains(&sx) && (0.14..=0.88).contains(&sy) {
                    let line_d = (sx - sy).abs() * hf;
                    if line_d <= 4.0 {
                        let a = ((4.0 - line_d) / 1.4).clamp(0.0, 1.0);
                        out = [235, 76, 76, unit_to_u8(a.max(f32::from(out[3]) / 255.0))];
                    }
                }
            }

            pixels.extend_from_slice(&out);
        }
    }
    pixels
}

/// Applies anti-aliased rounded corners to a square RGBA pixel buffer in place.
pub fn apply_rounded_corners(pixels: &mut [u8], size: u32, radius_frac: f32) {
    let denom = f64::from(size.max(1));
    let radius = f64::from(radius_frac.clamp(0.0, 0.45));
    let half = 0.5_f64;
    let inner = half - radius;
    let aa = 1.5 / denom;

    for y in 0..size {
        let ny = (f64::from(y) + 0.5) / denom - half;
        for x in 0..size {
            let nx = (f64::from(x) + 0.5) / denom - half;
            let qx = (nx.abs() - inner).max(0.0);
            let qy = (ny.abs() - inner).max(0.0);
            let sdf = (qx * qx + qy * qy).sqrt() - radius;
            if sdf > -aa {
                let alpha = ((aa - sdf) / (2.0 * aa)).clamp(0.0, 1.0);
                let idx = (usize::try_from(y).unwrap_or(0) * usize::try_from(size).unwrap_or(0)
                    + usize::try_from(x).unwrap_or(0))
                    * 4
                    + 3;
                if let Some(byte) = pixels.get_mut(idx) {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let scaled = (f64::from(*byte) * alpha).round() as u8;
                    *byte = scaled;
                }
            }
        }
    }
}

/// Loads a PNG image from disk, resizes to a square `target_size x target_size`
/// RGBA buffer, and optionally applies rounded corners.
pub fn load_album_png(path: &Path, target_size: u32, rounded: bool) -> Result<Vec<u8>> {
    let img = image::ImageReader::open(path)
        .with_context(|| format!("failed to open album image {}", path.display()))?
        .with_guessed_format()
        .with_context(|| format!("failed to detect format for {}", path.display()))?
        .decode()
        .with_context(|| format!("failed to decode album image {}", path.display()))?;
    let resized = img
        .resize_exact(target_size, target_size, FilterType::Triangle)
        .to_rgba8();
    let mut pixels = resized.into_raw();
    if rounded {
        apply_rounded_corners(&mut pixels, target_size, 0.045);
    }
    Ok(pixels)
}

/// Computes a harmonious 5-color [`ThemeColors`] swatch from an album cover
/// image when Shazam omits `joecolor`.
pub fn dominant_theme_from_cover(path: &Path) -> Option<ThemeColors> {
    let reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let img = reader.decode().ok()?;
    let small = img.resize_exact(32, 32, FilterType::Triangle).to_rgb8();

    let (mut sum_r, mut sum_g, mut sum_b, mut count) = (0_u64, 0_u64, 0_u64, 0_u64);
    let mut best_sat = -1.0_f32;
    let mut accent: Rgb = [140, 170, 220];

    for px in small.pixels() {
        let [r, g, b] = px.0;
        sum_r += u64::from(r);
        sum_g += u64::from(g);
        sum_b += u64::from(b);
        count += 1;

        let rf = f32::from(r) / 255.0;
        let gf = f32::from(g) / 255.0;
        let bf = f32::from(b) / 255.0;
        let max_c = rf.max(gf).max(bf);
        let min_c = rf.min(gf).min(bf);
        let sat = if max_c > 0.08 && max_c < 0.96 {
            (max_c - min_c) / max_c
        } else {
            0.0
        };
        if sat > best_sat {
            best_sat = sat;
            accent = [r, g, b];
        }
    }

    if count == 0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    let avg: Rgb = [
        (sum_r / count) as u8,
        (sum_g / count) as u8,
        (sum_b / count) as u8,
    ];

    let scale = |c: Rgb, f: f32| -> Rgb {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        [
            (f32::from(c[0]) * f).clamp(0.0, 255.0) as u8,
            (f32::from(c[1]) * f).clamp(0.0, 255.0) as u8,
            (f32::from(c[2]) * f).clamp(0.0, 255.0) as u8,
        ]
    };
    let lift = |c: Rgb, amt: f32| -> Rgb {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        [
            (f32::from(c[0]) + (255.0 - f32::from(c[0])) * amt).clamp(0.0, 255.0) as u8,
            (f32::from(c[1]) + (255.0 - f32::from(c[1])) * amt).clamp(0.0, 255.0) as u8,
            (f32::from(c[2]) + (255.0 - f32::from(c[2])) * amt).clamp(0.0, 255.0) as u8,
        ]
    };

    let bg = scale(avg, 0.28);
    let primary = if best_sat > 0.20 {
        accent
    } else {
        lift(avg, 0.25)
    };
    let secondary = lift(avg, 0.35);
    let tertiary = scale(primary, 0.45);
    let quaternary = lift(secondary, 0.65);

    Some(ThemeColors {
        bg,
        primary,
        secondary,
        tertiary,
        quaternary,
    })
}

/// Computes an 8x8 perceptual average hash (`aHash`) for near-duplicate cover detection.
pub fn perceptual_hash_8x8(bytes: &[u8]) -> Option<u64> {
    let img = image::load_from_memory(bytes).ok()?;
    let gray = img.resize_exact(8, 8, FilterType::Triangle).to_luma8();
    let sum: u64 = gray.pixels().map(|p| u64::from(p.0[0])).sum();
    let mean = sum / 64;
    let mut hash = 0_u64;
    for (i, p) in gray.pixels().enumerate() {
        if u64::from(p.0[0]) >= mean {
            hash |= 1_u64 << i;
        }
    }
    Some(hash)
}

/// Dimension of the pre-baked turntable hardware overlay (`belt drive + tonearm`).
pub const TURNTABLE_TEX_SIZE: i32 = 1024;
/// Relative span of the turntable overlay compared to the record diameter.
pub const TURNTABLE_SPAN_FACTOR: f32 = 1.65;

/// Loads an album cover as a circular picture-disc vinyl texture with a black rim.
pub fn load_album_circle_disc(path: &Path, target_size: u32) -> Result<Vec<u8>> {
    let mut pixels = load_album_png(path, target_size, false)?;
    #[allow(clippy::cast_precision_loss)]
    let size_f = target_size as f32;
    let center = size_f * 0.5;
    let radius = size_f * 0.5;
    let rim_w = (size_f * 0.012).max(3.0);

    for y in 0..target_size {
        for x in 0..target_size {
            #[allow(clippy::cast_precision_loss)]
            let dx = (x as f32 + 0.5) - center;
            #[allow(clippy::cast_precision_loss)]
            let dy = (y as f32 + 0.5) - center;
            let dist = dx.hypot(dy);
            let idx = ((y * target_size + x) * 4) as usize;

            if dist > radius + 0.5 {
                pixels[idx + 3] = 0;
            } else if dist >= radius - rim_w {
                pixels[idx] = 15;
                pixels[idx + 1] = 15;
                pixels[idx + 2] = 15;
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let a = ((radius + 0.5 - dist).clamp(0.0, 1.0) * 255.0) as u8;
                pixels[idx + 3] = a;
            } else if dist >= radius - rim_w - 1.5 {
                pixels[idx] = 40;
                pixels[idx + 1] = 40;
                pixels[idx + 2] = 40;
                pixels[idx + 3] = 255;
            }
        }
    }
    Ok(pixels)
}

/// Pre-bakes a soft circular drop shadow matching `display_utils.create_circular_shadow`.
pub fn build_circle_shadow_texture() -> Vec<u8> {
    let size = usize::try_from(SHADOW_TEX_SIZE).unwrap_or(192);
    let mut pixels = vec![0_u8; size * size * 4];
    #[allow(clippy::cast_precision_loss)]
    let size_f = size as f32;
    let center = size_f * 0.5;
    let max_r = size_f * 0.5;
    let inner_r = size_f * 0.38;

    for y in 0..size {
        for x in 0..size {
            #[allow(clippy::cast_precision_loss)]
            let dx = (x as f32 + 0.5) - center;
            #[allow(clippy::cast_precision_loss)]
            let dy = (y as f32 + 0.5) - center;
            let dist = dx.hypot(dy);
            let alpha = if dist <= inner_r {
                0.55_f32
            } else if dist < max_r {
                let t = (dist - inner_r) / (max_r - inner_r);
                let s = 1.0 - t;
                s * s * 0.55
            } else {
                0.0
            };
            let idx = (y * size + x) * 4;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let a = (alpha * 255.0).round() as u8;
            pixels[idx + 3] = a;
        }
    }
    pixels
}

fn blend_px(buf: &mut [u8], size: i32, x: i32, y: i32, rgba: [u8; 4], cov: f32) {
    if x < 0 || y < 0 || x >= size || y >= size || cov <= 0.0 {
        return;
    }
    #[allow(clippy::cast_sign_loss)]
    let idx = ((y * size + x) * 4) as usize;
    let sa = (f32::from(rgba[3]) / 255.0) * cov.clamp(0.0, 1.0);
    let da = f32::from(buf[idx + 3]) / 255.0;
    let oa = sa + da * (1.0 - sa);
    if oa <= 1.0e-5 {
        return;
    }
    for c in 0..3 {
        let sc = f32::from(rgba[c]) / 255.0;
        let dc = f32::from(buf[idx + c]) / 255.0;
        let oc = (sc * sa + dc * da * (1.0 - sa)) / oa;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            buf[idx + c] = (oc * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        buf[idx + 3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

fn draw_disc_aa(buf: &mut [u8], size: i32, cx: f32, cy: f32, r: f32, rgba: [u8; 4]) {
    #[allow(clippy::cast_possible_truncation)]
    let (x0, x1) = ((cx - r - 2.0).floor() as i32, (cx + r + 2.0).ceil() as i32);
    #[allow(clippy::cast_possible_truncation)]
    let (y0, y1) = ((cy - r - 2.0).floor() as i32, (cy + r + 2.0).ceil() as i32);
    for y in y0..=y1 {
        for x in x0..=x1 {
            #[allow(clippy::cast_precision_loss)]
            let dist = ((x as f32 + 0.5) - cx).hypot((y as f32 + 0.5) - cy);
            let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_px(buf, size, x, y, rgba, cov);
            }
        }
    }
}

fn draw_ring_aa(buf: &mut [u8], size: i32, cx: f32, cy: f32, r: f32, width: f32, rgba: [u8; 4]) {
    let half = width * 0.5;
    #[allow(clippy::cast_possible_truncation)]
    let (x0, x1) = (
        (cx - r - half - 2.0).floor() as i32,
        (cx + r + half + 2.0).ceil() as i32,
    );
    #[allow(clippy::cast_possible_truncation)]
    let (y0, y1) = (
        (cy - r - half - 2.0).floor() as i32,
        (cy + r + half + 2.0).ceil() as i32,
    );
    for y in y0..=y1 {
        for x in x0..=x1 {
            #[allow(clippy::cast_precision_loss)]
            let dist = ((x as f32 + 0.5) - cx).hypot((y as f32 + 0.5) - cy);
            let edge = (dist - r).abs();
            let cov = (half + 0.5 - edge).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_px(buf, size, x, y, rgba, cov);
            }
        }
    }
}

fn draw_segment_aa(
    buf: &mut [u8],
    size: i32,
    p0: (f32, f32),
    p1: (f32, f32),
    width: f32,
    rgba: [u8; 4],
) {
    let half = width * 0.5;
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1.0e-5 {
        return;
    }
    #[allow(clippy::cast_possible_truncation)]
    let x0 = (p0.0.min(p1.0) - half - 2.0).floor() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let x1 = (p0.0.max(p1.0) + half + 2.0).ceil() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let y0 = (p0.1.min(p1.1) - half - 2.0).floor() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let y1 = (p0.1.max(p1.1) + half + 2.0).ceil() as i32;

    for y in y0..=y1 {
        for x in x0..=x1 {
            #[allow(clippy::cast_precision_loss)]
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let t = (((px - p0.0) * dx + (py - p0.1) * dy) / len_sq).clamp(0.0, 1.0);
            let proj_x = p0.0 + t * dx;
            let proj_y = p0.1 + t * dy;
            let dist = (px - proj_x).hypot(py - proj_y);
            let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_px(buf, size, x, y, rgba, cov);
            }
        }
    }
}

fn draw_rotated_box_aa(
    buf: &mut [u8],
    size: i32,
    center: (f32, f32),
    half_len: f32,
    half_wid: f32,
    dir: (f32, f32),
    rgba: [u8; 4],
) {
    let perp = (-dir.1, dir.0);
    let extent = half_len.hypot(half_wid) + 2.0;
    #[allow(clippy::cast_possible_truncation)]
    let (x0, x1) = (
        (center.0 - extent).floor() as i32,
        (center.0 + extent).ceil() as i32,
    );
    #[allow(clippy::cast_possible_truncation)]
    let (y0, y1) = (
        (center.1 - extent).floor() as i32,
        (center.1 + extent).ceil() as i32,
    );
    for y in y0..=y1 {
        for x in x0..=x1 {
            #[allow(clippy::cast_precision_loss)]
            let rx = (x as f32 + 0.5) - center.0;
            #[allow(clippy::cast_precision_loss)]
            let ry = (y as f32 + 0.5) - center.1;
            let u = (rx * dir.0 + ry * dir.1).abs();
            let v = (rx * perp.0 + ry * perp.1).abs();
            let cov_u = (half_len + 0.5 - u).clamp(0.0, 1.0);
            let cov_v = (half_wid + 0.5 - v).clamp(0.0, 1.0);
            let cov = cov_u.min(cov_v);
            if cov > 0.0 {
                blend_px(buf, size, x, y, rgba, cov);
            }
        }
    }
}

/// Pre-bakes the exact Python `spinning_vinyl.py` belt-drive motor, drive belt,
/// counterweight, gimbal pivot, brushed tonearm, headshell, and red stylus tip.
#[allow(clippy::too_many_lines)]
pub fn build_turntable_hardware_texture() -> Vec<u8> {
    let size = TURNTABLE_TEX_SIZE;
    let total = usize::try_from(size * size * 4).unwrap_or(0);
    let mut buf = vec![0_u8; total];
    #[allow(clippy::cast_precision_loss)]
    let size_f = size as f32;
    let cx = size_f * 0.5;
    let cy = size_f * 0.5;
    let art_size = size_f / TURNTABLE_SPAN_FACTOR;
    let record_r = art_size * 0.5;

    // --- 1. Belt-drive motor pulley (upper-left) & two tangent belt strands ---
    let pulley_r = (art_size * 0.07).max(12.0);
    let pulley_x = cx - art_size * 0.45;
    let pulley_y = cy - art_size * 0.47;
    let base_angle = (pulley_y - cy).atan2(pulley_x - cx);
    let wrap_spread = 55.0_f32.to_radians();
    let pulley_wrap = 80.0_f32.to_radians();

    let r_top = (
        cx + (base_angle + wrap_spread).cos() * record_r,
        cy + (base_angle + wrap_spread).sin() * record_r,
    );
    let r_bot = (
        cx + (base_angle - wrap_spread).cos() * record_r,
        cy + (base_angle - wrap_spread).sin() * record_r,
    );
    let p_top = (
        pulley_x + (base_angle + pulley_wrap).cos() * pulley_r,
        pulley_y + (base_angle + pulley_wrap).sin() * pulley_r,
    );
    let p_bot = (
        pulley_x + (base_angle - pulley_wrap).cos() * pulley_r,
        pulley_y + (base_angle - pulley_wrap).sin() * pulley_r,
    );

    draw_segment_aa(&mut buf, size, p_top, r_top, 6.0, [25, 25, 28, 255]);
    draw_segment_aa(&mut buf, size, p_bot, r_bot, 6.0, [25, 25, 28, 255]);
    draw_ring_aa(
        &mut buf,
        size,
        pulley_x,
        pulley_y,
        pulley_r,
        6.0,
        [25, 25, 28, 255],
    );
    draw_disc_aa(
        &mut buf,
        size,
        pulley_x,
        pulley_y,
        pulley_r,
        [15, 15, 17, 255],
    );
    draw_ring_aa(
        &mut buf,
        size,
        pulley_x,
        pulley_y,
        pulley_r,
        3.0,
        [55, 55, 60, 255],
    );
    draw_disc_aa(
        &mut buf,
        size,
        pulley_x,
        pulley_y,
        pulley_r * 0.18,
        [120, 120, 125, 255],
    );

    // --- 2. Articulated metallic tonearm (pivot top-right -> needle mid-right) ---
    let pivot_x = cx + art_size * 0.54;
    let pivot_y = cy - art_size * 0.46;
    let needle_x = cx + art_size * 0.25;
    let needle_y = cy + art_size * 0.15;
    let arm_angle = (needle_y - pivot_y).atan2(needle_x - pivot_x);
    let dir = (arm_angle.cos(), arm_angle.sin());

    // Counterweight extending behind the pivot
    let back_len = art_size * 0.14;
    let cw_x = pivot_x - dir.0 * back_len;
    let cw_y = pivot_y - dir.1 * back_len;
    draw_segment_aa(
        &mut buf,
        size,
        (pivot_x, pivot_y),
        (cw_x, cw_y),
        11.0,
        [150, 150, 150, 255],
    );
    draw_segment_aa(
        &mut buf,
        size,
        (pivot_x, pivot_y),
        (cw_x, cw_y),
        3.5,
        [220, 220, 220, 255],
    );
    let cw_r = (art_size * 0.05).max(12.0);
    draw_disc_aa(&mut buf, size, cw_x, cw_y, cw_r, [20, 20, 22, 255]);
    draw_ring_aa(&mut buf, size, cw_x, cw_y, cw_r, 3.0, [70, 70, 75, 255]);
    draw_disc_aa(
        &mut buf,
        size,
        cw_x - cw_r * 0.3,
        cw_y - cw_r * 0.3,
        (cw_r * 0.25).max(3.0),
        [110, 110, 115, 255],
    );

    // Main brushed-metal arm rod
    draw_segment_aa(
        &mut buf,
        size,
        (pivot_x, pivot_y),
        (needle_x, needle_y),
        12.0,
        [160, 160, 160, 255],
    );
    draw_segment_aa(
        &mut buf,
        size,
        (pivot_x, pivot_y),
        (needle_x, needle_y),
        4.5,
        [230, 230, 230, 255],
    );

    // 3-layer circular gimbal pivot base
    draw_disc_aa(
        &mut buf,
        size,
        pivot_x,
        pivot_y,
        art_size * 0.068,
        [30, 30, 30, 255],
    );
    draw_disc_aa(
        &mut buf,
        size,
        pivot_x,
        pivot_y,
        art_size * 0.043,
        [100, 100, 100, 255],
    );
    draw_disc_aa(
        &mut buf,
        size,
        pivot_x,
        pivot_y,
        art_size * 0.013,
        [20, 20, 20, 255],
    );

    // Headshell cartridge & red stylus tip
    let hh = art_size * 0.058;
    let hw = art_size * 0.029;
    draw_rotated_box_aa(
        &mut buf,
        size,
        (needle_x, needle_y),
        hh,
        hw,
        dir,
        [25, 25, 25, 255],
    );
    draw_disc_aa(
        &mut buf,
        size,
        needle_x + dir.0 * hh,
        needle_y + dir.1 * hh,
        (art_size * 0.009).max(3.0),
        [220, 40, 40, 255],
    );

    buf
}
