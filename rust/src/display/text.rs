//! Pure-Rust TrueType text rasterizer powered by `fontdue`.
//!
//! Renders single-line text into tightly cropped RGBA buffers once per text
//! change (track change, status change, or minute tick) so the GLES2 renderer
//! only draws cached textured quads at 60 FPS.

use std::path::Path;

use anyhow::{Context, Result};
use fontdue::{Font, FontSettings};

use crate::common::protocol::Rgb;

/// Safe upper bound below `VideoCore` IV's `GL_MAX_TEXTURE_SIZE` (2048px).
const MAX_TEX_WIDTH: f32 = 1960.0;

/// Tightly cropped RGBA bitmap produced from a single line of text.
#[derive(Debug, Clone)]
pub struct RasterizedText {
    /// Width of the bitmap in pixels.
    pub width: i32,
    /// Height of the bitmap in pixels.
    pub height: i32,
    /// Row-major RGBA bytes (`width * height * 4`).
    pub pixels: Vec<u8>,
}

/// Loaded font wrapper for `GoogleSans-VariableFont_GRAD,opsz,wght.ttf`.
pub struct TextRenderer {
    font: Font,
}

impl TextRenderer {
    /// Loads a TrueType/OpenType font file from `path`.
    pub fn from_path(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("failed to read font file {}", path.display()))?;
        let font = Font::from_bytes(bytes, FontSettings::default())
            .map_err(|err| anyhow::anyhow!("failed to parse font {}: {err}", path.display()))?;
        Ok(Self { font })
    }

    /// Rasterizes a single line of text at `px_size` with solid `color` RGB.
    pub fn rasterize_line(&self, text: &str, px_size: f32, color: Rgb) -> Option<RasterizedText> {
        if text.is_empty() {
            return None;
        }

        // Pre-measure width and scale `px_size` down if needed so the texture
        // never exceeds VideoCore IV's 2048px hardware limit.
        let est_width: f32 = text
            .chars()
            .map(|ch| self.font.metrics(ch, px_size).advance_width)
            .sum();
        let effective_px = if est_width > MAX_TEX_WIDTH {
            (px_size * (MAX_TEX_WIDTH / est_width)).max(16.0)
        } else {
            px_size
        };

        let metrics = self.font.horizontal_line_metrics(effective_px)?;
        let ascent = metrics.ascent.ceil();
        let descent = metrics.descent.floor();
        let line_h_f = (ascent - descent).max(effective_px).ceil();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let height = line_h_f as usize;

        let mut glyphs = Vec::with_capacity(text.len());
        let mut cursor_x = 0.0_f32;
        for ch in text.chars() {
            let (m, bitmap) = self.font.rasterize(ch, effective_px);
            #[allow(clippy::cast_possible_truncation)]
            let gx =
                (cursor_x + f32::from(u16::try_from(m.xmin.max(0)).unwrap_or(0))).round() as i32;
            let neg_x = if m.xmin < 0 { m.xmin } else { 0 };
            glyphs.push((m, bitmap, gx + neg_x));
            cursor_x += m.advance_width;
        }

        let pad_x = 4_usize;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let width = cursor_x.ceil().max(1.0) as usize + pad_x * 2;
        if width == 0 || height == 0 {
            return None;
        }

        let mut pixels = vec![0_u8; width * height * 4];
        #[allow(clippy::cast_possible_truncation)]
        let baseline = ascent as i32;

        for (m, bitmap, gx) in glyphs {
            let gy_top = baseline - m.ymin - i32::try_from(m.height).unwrap_or(0);
            for row in 0..m.height {
                let dst_y = gy_top + i32::try_from(row).unwrap_or(0);
                if dst_y < 0 {
                    continue;
                }
                let Ok(uy) = usize::try_from(dst_y) else {
                    continue;
                };
                if uy >= height {
                    continue;
                }
                for col in 0..m.width {
                    let coverage = bitmap[row * m.width + col];
                    if coverage == 0 {
                        continue;
                    }
                    let dst_x =
                        gx + i32::try_from(col).unwrap_or(0) + i32::try_from(pad_x).unwrap_or(2);
                    if dst_x < 0 {
                        continue;
                    }
                    let Ok(ux) = usize::try_from(dst_x) else {
                        continue;
                    };
                    if ux < pad_x || ux >= width - pad_x {
                        continue;
                    }
                    let idx = (uy * width + ux) * 4;
                    let existing_a = pixels[idx + 3];
                    pixels[idx] = color[0];
                    pixels[idx + 1] = color[1];
                    pixels[idx + 2] = color[2];
                    pixels[idx + 3] = existing_a.max(coverage);
                }
            }
        }

        Some(RasterizedText {
            width: i32::try_from(width).unwrap_or(1),
            height: i32::try_from(height).unwrap_or(1),
            pixels,
        })
    }
}

/// Applies a subtle lifted vertical gradient (`top -> bottom`) across the
/// non-transparent pixels of a rasterized text bitmap (matching `screensaver.py`).
pub fn apply_vertical_gradient(raster: &mut RasterizedText, top: Rgb, bottom: Rgb) {
    let lift = |c: u8| -> f32 { f32::from(c) * 0.55 + 245.0 * 0.45 };
    let (tr, tg, tb) = (lift(top[0]), lift(top[1]), lift(top[2]));
    let (br, bg, bb) = (lift(bottom[0]), lift(bottom[1]), lift(bottom[2]));
    let width = usize::try_from(raster.width.max(1)).unwrap_or(1);
    let height = usize::try_from(raster.height.max(1)).unwrap_or(1);
    #[allow(clippy::cast_precision_loss)]
    let denom = (height.saturating_sub(1).max(1)) as f32;

    for row in 0..height {
        #[allow(clippy::cast_precision_loss)]
        let frac = (row as f32 / denom).clamp(0.0, 1.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let red = (tr + (br - tr) * frac).round().clamp(0.0, 255.0) as u8;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let green = (tg + (bg - tg) * frac).round().clamp(0.0, 255.0) as u8;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let blue = (tb + (bb - tb) * frac).round().clamp(0.0, 255.0) as u8;
        let row_start = row * width * 4;
        for col in 0..width {
            let idx = row_start + col * 4;
            if idx + 3 < raster.pixels.len() && raster.pixels[idx + 3] > 0 {
                raster.pixels[idx] = red;
                raster.pixels[idx + 1] = green;
                raster.pixels[idx + 2] = blue;
            }
        }
    }
}
