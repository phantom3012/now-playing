//! Hardware-accelerated OpenGL ES 2.0 renderer via SDL2 (`kmsdrm`).
//!
//! Matches Python's `display/display_base.py` state machine 1:1:
//! - Smoothstep dip-to-black / fade-from-black transitions (`FadeState::Out`
//!   -> swap scene while dark -> `FadeState::In`) for every screen change
//!   (`Clock`, `Status` message updates, and `Track` changes).
//! - Background travelling 5-stop diagonal gradient uses a 256x1 repeating
//!   RGBA texture blended with cosine easing in linear RGB (1 sample/pixel).
//! - Reusable textured-quad shader handles rotated sprites (spinning vinyl,
//!   refresh spinner), album sleeve, drop shadow, glow halo, text, clock,
//!   mosaic tiles, and the top-right Wi-Fi indicator.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use chrono::Local;
use glow::HasContext;
use sdl2::event::Event;
use sdl2::keyboard::Keycode;
use sdl2::video::{GLProfile, SwapInterval};
use signal_hook::consts::{SIGTERM, SIGUSR1};
use signal_hook::flag;
use tracing::{info, warn};

use crate::common::config::{Config, DisplayMode};
use crate::common::protocol::{DisplayMessage, Rgb, ThemeColors};
use crate::common::wifi::WifiStatus;
use crate::display::assets::{
    self, GLOW_TEX_SIZE, GRADIENT_TEX_WIDTH, SHADOW_TEX_SIZE, SPINNER_TEX_SIZE,
    TURNTABLE_SPAN_FACTOR, TURNTABLE_TEX_SIZE, VINYL_TEX_SIZE, WIFI_TEX_HEIGHT, WIFI_TEX_WIDTH,
};
use crate::display::mosaic::MosaicState;
use crate::display::text::{RasterizedText, TextRenderer};

const CLOCK_BG: (f32, f32, f32) = (12.0 / 255.0, 12.0 / 255.0, 15.0 / 255.0);
const ALBUM_TEX_SIZE: u32 = 512;
const MOSAIC_TEX_SIZE: u32 = 256;
const FONT_FILENAME: &str = "GoogleSans-VariableFont_GRAD,opsz,wght.ttf";
const STATUS_FONT_PX: f32 = 84.0;
const STATUS_SUB_FONT_PX: f32 = 54.0;
const FADE_HALF_DURATION_S: f32 = 0.45;

/// Curated ambient gradient palettes (one chosen per recognition session).
const STATUS_THEMES: [ThemeColors; 5] = [
    // Midnight Neon (pink + cyan)
    ThemeColors {
        bg: [20, 26, 52],
        primary: [255, 92, 168],
        secondary: [86, 198, 255],
        tertiary: [46, 28, 86],
        quaternary: [242, 245, 252],
    },
    // Sunset Amber (coral + gold)
    ThemeColors {
        bg: [36, 18, 34],
        primary: [255, 134, 82],
        secondary: [255, 200, 102],
        tertiary: [96, 32, 72],
        quaternary: [252, 244, 236],
    },
    // Aurora Emerald (mint + cobalt)
    ThemeColors {
        bg: [12, 32, 38],
        primary: [58, 224, 178],
        secondary: [82, 152, 255],
        tertiary: [24, 62, 78],
        quaternary: [236, 250, 246],
    },
    // Velvet Orchid (orchid + rose)
    ThemeColors {
        bg: [28, 16, 46],
        primary: [198, 102, 255],
        secondary: [255, 112, 158],
        tertiary: [64, 34, 102],
        quaternary: [248, 240, 252],
    },
    // Ocean Dusk (sky + periwinkle)
    ThemeColors {
        bg: [14, 24, 48],
        primary: [64, 178, 255],
        secondary: [122, 118, 255],
        tertiary: [26, 52, 86],
        quaternary: [238, 244, 255],
    },
];

/// Fullscreen gradient vertex shader: computes diagonal UV once per vertex.
const GRAD_VERT_SRC: &str = r"#version 100
attribute vec2 a_pos;
uniform float u_osc;
varying float v_grad_u;
void main() {
    vec2 uv = a_pos * 0.5 + 0.5;
    v_grad_u = (uv.x + (1.0 - uv.y)) * 0.35 + u_osc;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
";

/// Fullscreen gradient fragment shader: single hardware-filtered lookup.
const GRAD_FRAG_SRC: &str = r"#version 100
precision mediump float;
varying float v_grad_u;
uniform sampler2D u_grad_tex;
void main() {
    gl_FragColor = texture2D(u_grad_tex, vec2(v_grad_u, 0.5));
}
";

/// Positioned and rotatable textured-quad vertex shader.
const QUAD_VERT_SRC: &str = r"#version 100
attribute vec2 a_pos;
uniform vec4 u_rect;    // (center_x, center_y, half_w, half_h) in NDC
uniform vec2 u_rot;     // (cos(angle), sin(angle))
uniform vec2 u_u_range; // (u_min, u_max) horizontal texture sub-range
uniform float u_aspect; // width / height
varying vec2 v_uv;
void main() {
    // Flip V so row 0 of top-down RGBA images renders at the top edge.
    float tx = a_pos.x * 0.5 + 0.5;
    v_uv = vec2(mix(u_u_range.x, u_u_range.y, tx), 0.5 - a_pos.y * 0.5);
    vec2 local = a_pos * u_rect.zw;
    vec2 px = vec2(local.x * u_aspect, local.y);
    vec2 rot = vec2(px.x * u_rot.x - px.y * u_rot.y,
                    px.x * u_rot.y + px.y * u_rot.x);
    gl_Position = vec4(u_rect.x + rot.x / u_aspect, u_rect.y + rot.y, 0.0, 1.0);
}
";

/// Tinted textured-quad fragment shader.
const QUAD_FRAG_SRC: &str = r"#version 100
precision mediump float;
varying vec2 v_uv;
uniform sampler2D u_tex;
uniform vec4 u_color;
void main() {
    gl_FragColor = texture2D(u_tex, v_uv) * u_color;
}
";

/// Top-level visual mode matching Python's `CLOCK`, `IDLE`, and `PLAYING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Clock,
    Status,
    Track,
}

/// Dip-to-black smoothstep transition state matching `display_base.py`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FadeState {
    None,
    Out,
    In,
}

/// GPU handle + pixel dimensions for a dynamic rasterized texture.
struct TexAsset {
    tex: glow::Texture,
    width: i32,
    height: i32,
}

/// Converts an `[u8; 3]` RGB color into normalized `0.0..=1.0` floats.
fn rgb_to_vec3(rgb: Rgb) -> (f32, f32, f32) {
    (
        f32::from(rgb[0]) / 255.0,
        f32::from(rgb[1]) / 255.0,
        f32::from(rgb[2]) / 255.0,
    )
}

/// Standard cubic smoothstep easing (`0.0..=1.0` -> `0.0..=1.0`).
fn smoothstep01(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Compiles a single GLSL shader stage.
///
/// # Safety
/// Must be called with a valid, current GLES2 context.
unsafe fn compile_shader(gl: &glow::Context, stage: u32, src: &str) -> Result<glow::Shader> {
    unsafe {
        let shader = gl
            .create_shader(stage)
            .map_err(|e| anyhow!("create_shader failed: {e}"))?;
        gl.shader_source(shader, src);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            return Err(anyhow!("shader compile error: {log}"));
        }
        Ok(shader)
    }
}

/// Links vertex + fragment shaders into a GLES2 program with `a_pos` bound to `0`.
///
/// # Safety
/// Must be called with a valid, current GLES2 context.
unsafe fn link_program(
    gl: &glow::Context,
    vert_src: &str,
    frag_src: &str,
) -> Result<glow::Program> {
    unsafe {
        let vert = compile_shader(gl, glow::VERTEX_SHADER, vert_src)?;
        let frag = compile_shader(gl, glow::FRAGMENT_SHADER, frag_src)?;
        let prog = gl
            .create_program()
            .map_err(|e| anyhow!("create_program failed: {e}"))?;
        gl.attach_shader(prog, vert);
        gl.attach_shader(prog, frag);
        gl.bind_attrib_location(prog, 0, "a_pos");
        gl.link_program(prog);
        gl.delete_shader(vert);
        gl.delete_shader(frag);
        if !gl.get_program_link_status(prog) {
            let log = gl.get_program_info_log(prog);
            gl.delete_program(prog);
            return Err(anyhow!("program link error: {log}"));
        }
        Ok(prog)
    }
}

/// Creates a 2D RGBA texture with linear filtering and the given wrap mode.
///
/// # Safety
/// Must be called with a valid, current GLES2 context.
unsafe fn create_rgba_texture(
    gl: &glow::Context,
    width: i32,
    height: i32,
    wrap_s: i32,
    wrap_t: i32,
    pixels: &[u8],
) -> Result<glow::Texture> {
    unsafe {
        let tex = gl
            .create_texture()
            .map_err(|e| anyhow!("create_texture failed: {e}"))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR.cast_signed(),
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR.cast_signed(),
        );
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, wrap_s);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, wrap_t);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA.cast_signed(),
            width,
            height,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(pixels)),
        );
        Ok(tex)
    }
}

/// Owns all GLES2 shaders, buffers, static textures, and dynamic text/art textures.
struct GpuState {
    gl: glow::Context,
    width: i32,
    height: i32,
    aspect: f32,
    grad_program: glow::Program,
    grad_u_osc: Option<glow::UniformLocation>,
    grad_u_tex: Option<glow::UniformLocation>,
    grad_tex: glow::Texture,
    quad_program: glow::Program,
    quad_u_rect: Option<glow::UniformLocation>,
    quad_u_rot: Option<glow::UniformLocation>,
    quad_u_u_range: Option<glow::UniformLocation>,
    quad_u_aspect: Option<glow::UniformLocation>,
    quad_u_tex: Option<glow::UniformLocation>,
    quad_u_color: Option<glow::UniformLocation>,
    glow_tex: glow::Texture,
    shadow_tex: glow::Texture,
    circle_shadow_tex: glow::Texture,
    turntable_tex: glow::Texture,
    vinyl_tex: glow::Texture,
    spinner_tex: glow::Texture,
    wifi_tex: glow::Texture,
    white_tex: glow::Texture,
    cover_tex: Option<glow::Texture>,
    cover_disc_tex: Option<glow::Texture>,
    title_tex: Option<TexAsset>,
    artist_tex: Option<TexAsset>,
    meta_tex: Option<TexAsset>,
    status_tex: Option<TexAsset>,
    status_sub_tex: Option<TexAsset>,
    spinner_text_tex: Option<TexAsset>,
    clock_tex: Option<TexAsset>,
    date_tex: Option<TexAsset>,
    mosaic_cache: HashMap<usize, glow::Texture>,
    vbo: glow::Buffer,
}

/// Current animation & scene state passed into [`GpuState::draw_scene`].
struct SceneParams<'a> {
    mode: ViewMode,
    display_mode: DisplayMode,
    theme: &'a ThemeColors,
    osc: f32,
    smooth_rms: f32,
    fade_overlay_alpha: f32,
    brightness: f32,
    vinyl_angle: f32,
    spinner_angle: f32,
    refreshing: bool,
    jiggle_ndc: (f32, f32),
    track_elapsed_s: f32,
    mosaic: &'a MosaicState,
}

impl GpuState {
    /// Initializes GLES2 programs, shared unit quad VBO, and pre-baked textures.
    #[allow(clippy::too_many_lines)]
    fn new(
        gl: glow::Context,
        width: i32,
        height: i32,
        initial_theme: &ThemeColors,
        initial_wifi: WifiStatus,
    ) -> Result<Self> {
        #[allow(clippy::cast_possible_truncation)]
        let aspect = (f64::from(width) / f64::from(height.max(1))) as f32;
        let clamp = glow::CLAMP_TO_EDGE.cast_signed();

        unsafe {
            let grad_program = link_program(&gl, GRAD_VERT_SRC, GRAD_FRAG_SRC)?;
            let quad_program = link_program(&gl, QUAD_VERT_SRC, QUAD_FRAG_SRC)?;

            let verts: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
            let vbo = gl
                .create_buffer()
                .map_err(|e| anyhow!("create_buffer failed: {e}"))?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let bytes = std::slice::from_raw_parts(
                verts.as_ptr().cast::<u8>(),
                std::mem::size_of_val(&verts),
            );
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);

            let grad_tex = create_rgba_texture(
                &gl,
                GRADIENT_TEX_WIDTH,
                1,
                glow::REPEAT.cast_signed(),
                clamp,
                &assets::build_gradient_strip(initial_theme),
            )?;
            let glow_tex = create_rgba_texture(
                &gl,
                GLOW_TEX_SIZE,
                GLOW_TEX_SIZE,
                clamp,
                clamp,
                &assets::build_glow_texture(),
            )?;
            let shadow_tex = create_rgba_texture(
                &gl,
                SHADOW_TEX_SIZE,
                SHADOW_TEX_SIZE,
                clamp,
                clamp,
                &assets::build_shadow_texture(),
            )?;
            let circle_shadow_tex = create_rgba_texture(
                &gl,
                SHADOW_TEX_SIZE,
                SHADOW_TEX_SIZE,
                clamp,
                clamp,
                &assets::build_circle_shadow_texture(),
            )?;
            let turntable_tex = create_rgba_texture(
                &gl,
                TURNTABLE_TEX_SIZE,
                TURNTABLE_TEX_SIZE,
                clamp,
                clamp,
                &assets::build_turntable_hardware_texture(),
            )?;
            let vinyl_tex = create_rgba_texture(
                &gl,
                VINYL_TEX_SIZE,
                VINYL_TEX_SIZE,
                clamp,
                clamp,
                &assets::build_vinyl_texture(),
            )?;
            let spinner_tex = create_rgba_texture(
                &gl,
                SPINNER_TEX_SIZE,
                SPINNER_TEX_SIZE,
                clamp,
                clamp,
                &assets::build_spinner_texture(),
            )?;
            let wifi_tex = create_rgba_texture(
                &gl,
                WIFI_TEX_WIDTH,
                WIFI_TEX_HEIGHT,
                clamp,
                clamp,
                &assets::build_wifi_icon_texture(initial_wifi),
            )?;
            let white_tex = create_rgba_texture(&gl, 1, 1, clamp, clamp, &[255, 255, 255, 255])?;

            gl.viewport(0, 0, width, height);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            gl.clear_color(CLOCK_BG.0, CLOCK_BG.1, CLOCK_BG.2, 1.0);

            let grad_u_osc = gl.get_uniform_location(grad_program, "u_osc");
            let grad_u_tex = gl.get_uniform_location(grad_program, "u_grad_tex");
            let quad_u_rect = gl.get_uniform_location(quad_program, "u_rect");
            let quad_u_rot = gl.get_uniform_location(quad_program, "u_rot");
            let quad_u_u_range = gl.get_uniform_location(quad_program, "u_u_range");
            let quad_u_aspect = gl.get_uniform_location(quad_program, "u_aspect");
            let quad_u_tex = gl.get_uniform_location(quad_program, "u_tex");
            let quad_u_color = gl.get_uniform_location(quad_program, "u_color");

            Ok(Self {
                gl,
                width,
                height,
                aspect,
                grad_program,
                grad_u_osc,
                grad_u_tex,
                grad_tex,
                quad_program,
                quad_u_rect,
                quad_u_rot,
                quad_u_u_range,
                quad_u_aspect,
                quad_u_tex,
                quad_u_color,
                glow_tex,
                shadow_tex,
                circle_shadow_tex,
                turntable_tex,
                vinyl_tex,
                spinner_tex,
                wifi_tex,
                white_tex,
                cover_tex: None,
                cover_disc_tex: None,
                title_tex: None,
                artist_tex: None,
                meta_tex: None,
                status_tex: None,
                status_sub_tex: None,
                spinner_text_tex: None,
                clock_tex: None,
                date_tex: None,
                mosaic_cache: HashMap::new(),
                vbo,
            })
        }
    }

    fn update_gradient(&self, theme: &ThemeColors) {
        let pixels = assets::build_gradient_strip(theme);
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.grad_tex));
            self.gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                GRADIENT_TEX_WIDTH,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&pixels)),
            );
        }
    }

    fn update_wifi(&self, status: WifiStatus) {
        let pixels = assets::build_wifi_icon_texture(status);
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.wifi_tex));
            self.gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                WIFI_TEX_WIDTH,
                WIFI_TEX_HEIGHT,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&pixels)),
            );
        }
    }

    fn replace_tex_asset(
        gl: &glow::Context,
        slot: &mut Option<TexAsset>,
        raster: Option<RasterizedText>,
    ) {
        if let Some(old) = slot.take() {
            unsafe {
                gl.delete_texture(old.tex);
            }
        }
        if let Some(r) = raster {
            let clamp = glow::CLAMP_TO_EDGE.cast_signed();
            if let Ok(tex) =
                unsafe { create_rgba_texture(gl, r.width, r.height, clamp, clamp, &r.pixels) }
            {
                *slot = Some(TexAsset {
                    tex,
                    width: r.width,
                    height: r.height,
                });
            }
        }
    }

    fn update_cover(&mut self, path: Option<&str>) {
        if let Some(old) = self.cover_tex.take() {
            unsafe {
                self.gl.delete_texture(old);
            }
        }
        if let Some(old) = self.cover_disc_tex.take() {
            unsafe {
                self.gl.delete_texture(old);
            }
        }
        let Some(p) = path else {
            return;
        };
        let clamp = glow::CLAMP_TO_EDGE.cast_signed();
        let size_i32 = ALBUM_TEX_SIZE.cast_signed();
        if let Ok(pixels) = assets::load_album_png(Path::new(p), ALBUM_TEX_SIZE, true) {
            if let Ok(tex) =
                unsafe { create_rgba_texture(&self.gl, size_i32, size_i32, clamp, clamp, &pixels) }
            {
                self.cover_tex = Some(tex);
            }
        } else {
            warn!(path = p, "failed to load album cover image");
        }
        if let Ok(disc_px) = assets::load_album_circle_disc(Path::new(p), ALBUM_TEX_SIZE) {
            if let Ok(tex) =
                unsafe { create_rgba_texture(&self.gl, size_i32, size_i32, clamp, clamp, &disc_px) }
            {
                self.cover_disc_tex = Some(tex);
            }
        }
    }

    fn ensure_mosaic_tex(
        &mut self,
        path_idx: usize,
        mosaic: &MosaicState,
    ) -> Option<glow::Texture> {
        if let Some(&tex) = self.mosaic_cache.get(&path_idx) {
            return Some(tex);
        }
        let path = mosaic.path_for(path_idx)?;
        let pixels = assets::load_album_png(path, MOSAIC_TEX_SIZE, true).ok()?;
        let clamp = glow::CLAMP_TO_EDGE.cast_signed();
        let size_i32 = MOSAIC_TEX_SIZE.cast_signed();
        let tex = unsafe {
            create_rgba_texture(&self.gl, size_i32, size_i32, clamp, clamp, &pixels).ok()?
        };
        self.mosaic_cache.insert(path_idx, tex);
        Some(tex)
    }

    fn draw_quad(
        &self,
        tex: glow::Texture,
        rect: (f32, f32, f32, f32),
        angle_rad: f32,
        color: (f32, f32, f32, f32),
    ) {
        self.draw_quad_uv(tex, rect, angle_rad, color, (0.0, 1.0));
    }

    fn draw_quad_uv(
        &self,
        tex: glow::Texture,
        rect: (f32, f32, f32, f32),
        angle_rad: f32,
        color: (f32, f32, f32, f32),
        u_range: (f32, f32),
    ) {
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            self.gl
                .uniform_4_f32(self.quad_u_rect.as_ref(), rect.0, rect.1, rect.2, rect.3);
            self.gl
                .uniform_2_f32(self.quad_u_rot.as_ref(), angle_rad.cos(), angle_rad.sin());
            self.gl
                .uniform_2_f32(self.quad_u_u_range.as_ref(), u_range.0, u_range.1);
            self.gl.uniform_4_f32(
                self.quad_u_color.as_ref(),
                color.0,
                color.1,
                color.2,
                color.3,
            );
            self.gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }

    /// Draws a horizontally clipped shadowed quad strictly within `[clip_left, clip_right]`,
    /// avoiding `VideoCore` IV guard-band / off-screen vertex clipping artifacts.
    #[allow(clippy::too_many_arguments)]
    fn draw_shadowed_quad_clipped(
        &self,
        tex: glow::Texture,
        center_x: f32,
        center_y: f32,
        half_w: f32,
        half_h: f32,
        alpha: f32,
        clip_left: f32,
        clip_right: f32,
    ) {
        let draw_one = |cx: f32, cy: f32, color: (f32, f32, f32, f32)| {
            let full_l = cx - half_w;
            let full_r = cx + half_w;
            let vis_l = full_l.max(clip_left);
            let vis_r = full_r.min(clip_right);
            if vis_r <= vis_l || half_w <= 0.0 {
                return;
            }
            let span = full_r - full_l;
            let u0 = (vis_l - full_l) / span;
            let u1 = (vis_r - full_l) / span;
            let c_mid = f32::midpoint(vis_l, vis_r);
            let h_mid = (vis_r - vis_l) * 0.5;
            self.draw_quad_uv(tex, (c_mid, cy, h_mid, half_h), 0.0, color, (u0, u1));
        };
        draw_one(
            center_x + 0.0025,
            center_y - 0.0055,
            (0.0, 0.0, 0.0, alpha * 0.65),
        );
        draw_one(center_x, center_y, (1.0, 1.0, 1.0, alpha));
    }

    fn draw_shadowed_quad(
        &self,
        tex: glow::Texture,
        center_x: f32,
        center_y: f32,
        half_w: f32,
        half_h: f32,
        alpha: f32,
    ) {
        self.draw_quad(
            tex,
            (center_x + 0.0025, center_y - 0.0055, half_w, half_h),
            0.0,
            (0.0, 0.0, 0.0, alpha * 0.65),
        );
        self.draw_quad(
            tex,
            (center_x, center_y, half_w, half_h),
            0.0,
            (1.0, 1.0, 1.0, alpha),
        );
    }

    /// Exact Rust port of Python's `SyncedScrollGroup` continuous wrap-around marquee.
    fn draw_text_group_synced(
        &self,
        items: &[(Option<&TexAsset>, f32, f32)],
        left_x: f32,
        right_limit_x: f32,
        track_elapsed_s: f32,
    ) {
        let win_w = f64::from(self.width.max(1));
        let win_h = f64::from(self.height.max(1));
        let max_ndc_w = (right_limit_x - left_x).max(0.05);
        #[allow(clippy::cast_possible_truncation)]
        let max_w_px = (f64::from(max_ndc_w) * 0.5 * win_w) as f32;
        let gap_px = 150.0_f32;
        let speed_px_per_s = 115.0_f32;
        let pause_s = 1.5_f32;

        let mut max_overflow_cycle_px = 0.0_f32;
        for (asset_opt, _, _) in items {
            if let Some(asset) = asset_opt {
                #[allow(clippy::cast_possible_truncation)]
                let w_px = f64::from(asset.width) as f32;
                if w_px > max_w_px {
                    max_overflow_cycle_px = max_overflow_cycle_px.max(w_px + gap_px);
                }
            }
        }

        let needs_scroll = max_overflow_cycle_px > 0.0;
        let global_offset_px = if needs_scroll {
            let scroll_s = max_overflow_cycle_px / speed_px_per_s;
            let cycle_s = pause_s + scroll_s;
            let phase = track_elapsed_s.rem_euclid(cycle_s);
            if phase < pause_s {
                0.0
            } else {
                -((phase - pause_s) * speed_px_per_s)
            }
        } else {
            0.0
        };

        for &(asset_opt, center_y, alpha) in items {
            let Some(asset) = asset_opt else {
                continue;
            };
            #[allow(clippy::cast_possible_truncation)]
            let w_px = f64::from(asset.width) as f32;
            #[allow(clippy::cast_possible_truncation)]
            let half_w = (f64::from(asset.width) / win_w) as f32;
            #[allow(clippy::cast_possible_truncation)]
            let half_h = (f64::from(asset.height) / win_h) as f32;

            if w_px <= max_w_px {
                self.draw_shadowed_quad(
                    asset.tex,
                    left_x + half_w,
                    center_y,
                    half_w,
                    half_h,
                    alpha,
                );
            } else {
                let cycle_px = w_px + gap_px;
                let item_offset_px = global_offset_px.max(-cycle_px).round();
                #[allow(clippy::cast_possible_truncation)]
                let offset_ndc = (f64::from(item_offset_px) * 2.0 / win_w) as f32;
                #[allow(clippy::cast_possible_truncation)]
                let cycle_ndc = (f64::from(cycle_px) * 2.0 / win_w) as f32;
                #[allow(clippy::cast_possible_truncation)]
                let x1 = ((f64::from(left_x) * 0.5 + 0.5) * win_w).round() as f32 * 2.0
                    / (win_w as f32)
                    - 1.0
                    + offset_ndc
                    + half_w;
                self.draw_shadowed_quad_clipped(
                    asset.tex,
                    x1,
                    center_y,
                    half_w,
                    half_h,
                    alpha,
                    left_x,
                    right_limit_x,
                );
                self.draw_shadowed_quad_clipped(
                    asset.tex,
                    x1 + cycle_ndc,
                    center_y,
                    half_w,
                    half_h,
                    alpha,
                    left_x,
                    right_limit_x,
                );
            }
        }
    }

    fn draw_text_centered_shadowed(
        &self,
        asset: &TexAsset,
        center_x: f32,
        center_y: f32,
        alpha: f32,
    ) {
        #[allow(clippy::cast_possible_truncation)]
        let half_w = (f64::from(asset.width) / f64::from(self.width.max(1))) as f32;
        #[allow(clippy::cast_possible_truncation)]
        let half_h = (f64::from(asset.height) / f64::from(self.height.max(1))) as f32;
        self.draw_shadowed_quad(asset.tex, center_x, center_y, half_w, half_h, alpha);
    }

    fn draw_gradient_bg(&self, osc: f32) {
        unsafe {
            self.gl.disable(glow::BLEND);
            self.gl.use_program(Some(self.grad_program));
            self.gl.active_texture(glow::TEXTURE0);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.grad_tex));
            self.gl.uniform_1_i32(self.grad_u_tex.as_ref(), 0);
            self.gl.uniform_1_f32(self.grad_u_osc.as_ref(), osc);
            self.gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }

    /// Captures the current GLES2 backbuffer and writes it to `path` as PNG.
    fn save_screenshot(&self, path: &Path) {
        let Ok(w) = usize::try_from(self.width) else {
            return;
        };
        let Ok(h) = usize::try_from(self.height) else {
            return;
        };
        if w == 0 || h == 0 {
            return;
        }
        let row_bytes = w * 4;
        let mut raw = vec![0_u8; row_bytes * h];
        unsafe {
            self.gl.read_pixels(
                0,
                0,
                self.width,
                self.height,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut raw)),
            );
        }
        let mut flipped = vec![0_u8; row_bytes * h];
        for y in 0..h {
            let src_start = (h - 1 - y) * row_bytes;
            let dst_start = y * row_bytes;
            flipped[dst_start..dst_start + row_bytes]
                .copy_from_slice(&raw[src_start..src_start + row_bytes]);
        }
        if let Err(err) = image::save_buffer(
            path,
            &flipped,
            self.width.cast_unsigned(),
            self.height.cast_unsigned(),
            image::ColorType::Rgba8,
        ) {
            warn!(error = %err, path = %path.display(), "failed to save screenshot");
        } else {
            info!(path = %path.display(), width = self.width, height = self.height, "saved screenshot");
        }
    }

    fn begin_quads(&self) {
        unsafe {
            self.gl.enable(glow::BLEND);
            self.gl.use_program(Some(self.quad_program));
            self.gl.uniform_1_i32(self.quad_u_tex.as_ref(), 0);
            self.gl
                .uniform_1_f32(self.quad_u_aspect.as_ref(), self.aspect);
        }
    }

    fn draw_scene(&mut self, p: &SceneParams<'_>) {
        unsafe {
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        match p.mode {
            ViewMode::Clock => {
                self.begin_quads();
                self.draw_clock_layer(p);
            }
            ViewMode::Status => {
                self.draw_gradient_bg(p.osc);
                self.begin_quads();
                if let Some(ref st) = self.status_tex {
                    self.draw_text_centered_shadowed(st, 0.0, 0.0, 1.0);
                }
                if let Some(ref sub) = self.status_sub_tex {
                    self.draw_text_centered_shadowed(sub, 0.0, -0.78, 0.88);
                }
            }
            ViewMode::Track => {
                self.draw_gradient_bg(p.osc);
                self.begin_quads();
                self.draw_track_layer(p);
            }
        }

        // Combine software brightness dimmer and smoothstep dip-to-black veil in one pass.
        let dim_alpha = (1.0 - p.brightness.clamp(0.1, 1.0)).clamp(0.0, 0.9);
        let overlay_alpha = 1.0 - (1.0 - dim_alpha) * (1.0 - p.fade_overlay_alpha.clamp(0.0, 1.0));
        if overlay_alpha > 0.004 {
            self.draw_quad(
                self.white_tex,
                (0.0, 0.0, 1.0, 1.0),
                0.0,
                (0.0, 0.0, 0.0, overlay_alpha),
            );
        }
    }

    #[allow(clippy::too_many_lines)]
    fn draw_track_layer(&self, p: &SceneParams<'_>) {
        let sleeve_x = -0.44_f32;
        let sleeve_y = 0.0_f32;
        let sleeve_half_h = 0.54_f32;
        let sleeve_half_w = sleeve_half_h / self.aspect;

        let glow_scale = 0.80 + p.smooth_rms * 0.28;
        let glow_half_h = sleeve_half_h * 2.25 * glow_scale;
        let glow_half_w = glow_half_h / self.aspect;
        let (pr, pg, pb) = rgb_to_vec3(p.theme.primary);
        let (sr, sg, sb) = rgb_to_vec3(p.theme.secondary);
        let glow_a = 0.12 + p.smooth_rms * 0.64;
        self.draw_quad(
            self.glow_tex,
            (sleeve_x, sleeve_y, glow_half_w, glow_half_h),
            0.0,
            (
                f32::midpoint(pr, sr) * 0.65 + 0.35,
                f32::midpoint(pg, sg) * 0.65 + 0.35,
                f32::midpoint(pb, sb) * 0.65 + 0.35,
                glow_a,
            ),
        );

        if p.display_mode == DisplayMode::Vinyl {
            // Exact 1:1 port of Python spinning_vinyl.py: circular shadow + full-bleed
            // spinning picture-disc + belt-drive pulley & articulated tonearm overlay.
            let disc_half_h = sleeve_half_h * 1.02;
            let disc_half_w = disc_half_h / self.aspect;
            let shadow_h = disc_half_h * 1.18;
            let shadow_w = shadow_h / self.aspect;
            self.draw_quad(
                self.circle_shadow_tex,
                (sleeve_x + 0.010, sleeve_y - 0.018, shadow_w, shadow_h),
                0.0,
                (1.0, 1.0, 1.0, 1.0),
            );
            if let Some(disc) = self.cover_disc_tex {
                self.draw_quad(
                    disc,
                    (sleeve_x, sleeve_y, disc_half_w, disc_half_h),
                    p.vinyl_angle,
                    (1.0, 1.0, 1.0, 1.0),
                );
            } else {
                self.draw_quad(
                    self.vinyl_tex,
                    (sleeve_x, sleeve_y, disc_half_w, disc_half_h),
                    p.vinyl_angle,
                    (pr * 0.70 + 0.30, pg * 0.70 + 0.30, pb * 0.70 + 0.30, 1.0),
                );
            }
            let tt_h = disc_half_h * TURNTABLE_SPAN_FACTOR;
            let tt_w = tt_h / self.aspect;
            self.draw_quad(
                self.turntable_tex,
                (sleeve_x, sleeve_y, tt_w, tt_h),
                0.0,
                (1.0, 1.0, 1.0, 1.0),
            );
        } else {
            // Theme-tinted peeking vinyl behind the album sleeve (matching Python album_sleeve.py).
            let vinyl_half_h = sleeve_half_h * 0.90;
            let vinyl_half_w = vinyl_half_h / self.aspect;
            self.draw_quad(
                self.vinyl_tex,
                (
                    sleeve_x,
                    sleeve_y + sleeve_half_h * 0.46,
                    vinyl_half_w,
                    vinyl_half_h,
                ),
                p.vinyl_angle,
                (pr * 0.85 + 0.15, pg * 0.85 + 0.15, pb * 0.85 + 0.15, 1.0),
            );

            let shadow_half_h = sleeve_half_h * 1.18;
            let shadow_half_w = shadow_half_h / self.aspect;
            self.draw_quad(
                self.shadow_tex,
                (
                    sleeve_x + 0.012,
                    sleeve_y - 0.032,
                    shadow_half_w,
                    shadow_half_h,
                ),
                0.0,
                (1.0, 1.0, 1.0, 1.0),
            );

            if let Some(cover) = self.cover_tex {
                self.draw_quad(
                    cover,
                    (sleeve_x, sleeve_y, sleeve_half_w, sleeve_half_h),
                    0.0,
                    (1.0, 1.0, 1.0, 1.0),
                );
            } else {
                self.draw_quad(
                    self.white_tex,
                    (sleeve_x, sleeve_y, sleeve_half_w, sleeve_half_h),
                    0.0,
                    (pr, pg, pb, 1.0),
                );
            }
        }

        let text_x = sleeve_x + sleeve_half_w + 0.09;
        let text_right = 0.93_f32;
        let items = [
            (self.title_tex.as_ref(), 0.14, 1.0),
            (self.artist_tex.as_ref(), -0.02, 0.95),
            (self.meta_tex.as_ref(), -0.15, 0.86),
        ];
        self.draw_text_group_synced(&items, text_x, text_right, p.track_elapsed_s);

        if p.refreshing {
            let spinner_half_h = 0.048_f32;
            let spinner_half_w = spinner_half_h / self.aspect;
            self.draw_quad(
                self.spinner_tex,
                (0.90, 0.84, spinner_half_w, spinner_half_h),
                p.spinner_angle,
                (1.0, 1.0, 1.0, 0.85),
            );
            if let Some(ref digit) = self.spinner_text_tex {
                self.draw_text_centered_shadowed(digit, 0.90, 0.84, 0.95);
            }
        }
    }

    fn draw_clock_layer(&mut self, p: &SceneParams<'_>) {
        for tile in p.mosaic.tiles() {
            if let Some(tex) = self.ensure_mosaic_tex(tile.path_idx, p.mosaic) {
                let half_h = tile.size_frac;
                let half_w = half_h / self.aspect;
                let cx = tile.x * 2.0 - 1.0;
                let cy = 1.0 - tile.y * 2.0;
                self.draw_quad(
                    tex,
                    (cx, cy, half_w, half_h),
                    0.0,
                    (1.0, 1.0, 1.0, tile.alpha),
                );
            }
        }

        let (jx, jy) = p.jiggle_ndc;
        self.draw_quad(
            self.glow_tex,
            (jx, -0.05 + jy, 0.62, 0.68),
            0.0,
            (0.0, 0.0, 0.0, 0.62),
        );
        if let Some(ref clk) = self.clock_tex {
            self.draw_text_centered_shadowed(clk, jx, 0.06 + jy, 0.97);
        }
        if let Some(ref date) = self.date_tex {
            self.draw_text_centered_shadowed(date, jx, -0.22 + jy, 0.90);
        }

        #[allow(clippy::cast_possible_truncation)]
        let wifi_half_w = (f64::from(WIFI_TEX_WIDTH) / f64::from(self.width.max(1))) as f32 * 0.55;
        #[allow(clippy::cast_possible_truncation)]
        let wifi_half_h =
            (f64::from(WIFI_TEX_HEIGHT) / f64::from(self.height.max(1))) as f32 * 0.55;
        self.draw_quad(
            self.wifi_tex,
            (0.92, 0.87, wifi_half_w, wifi_half_h),
            0.0,
            (1.0, 1.0, 1.0, 0.92),
        );
    }
}

impl Drop for GpuState {
    fn drop(&mut self) {
        unsafe {
            for (_, tex) in self.mosaic_cache.drain() {
                self.gl.delete_texture(tex);
            }
            for asset in [
                self.title_tex.take(),
                self.artist_tex.take(),
                self.meta_tex.take(),
                self.status_tex.take(),
                self.status_sub_tex.take(),
                self.spinner_text_tex.take(),
                self.clock_tex.take(),
                self.date_tex.take(),
            ]
            .into_iter()
            .flatten()
            {
                self.gl.delete_texture(asset.tex);
            }
            if let Some(tex) = self.cover_tex.take() {
                self.gl.delete_texture(tex);
            }
            if let Some(tex) = self.cover_disc_tex.take() {
                self.gl.delete_texture(tex);
            }
            self.gl.delete_texture(self.circle_shadow_tex);
            self.gl.delete_texture(self.turntable_tex);
            self.gl.delete_texture(self.white_tex);
            self.gl.delete_texture(self.wifi_tex);
            self.gl.delete_texture(self.spinner_tex);
            self.gl.delete_texture(self.vinyl_tex);
            self.gl.delete_texture(self.shadow_tex);
            self.gl.delete_texture(self.glow_tex);
            self.gl.delete_texture(self.grad_tex);
            self.gl.delete_buffer(self.vbo);
            self.gl.delete_program(self.quad_program);
            self.gl.delete_program(self.grad_program);
        }
    }
}

/// Initializes SDL2 (`kmsdrm`) and opens a native fullscreen GLES2 window.
fn init_sdl_window() -> Result<(
    sdl2::Sdl,
    sdl2::video::Window,
    sdl2::video::GLContext,
    glow::Context,
    i32,
    i32,
)> {
    if std::env::var_os("DISPLAY").is_none() {
        std::env::set_var("SDL_VIDEODRIVER", "kmsdrm");
    }
    std::env::set_var("SDL_NO_SIGNAL_HANDLERS", "1");

    let sdl = sdl2::init().map_err(|e| anyhow!("SDL2 init failed: {e}"))?;
    let video = sdl
        .video()
        .map_err(|e| anyhow!("SDL2 video init failed: {e}"))?;

    let gl_attr = video.gl_attr();
    gl_attr.set_context_profile(GLProfile::GLES);
    gl_attr.set_context_version(2, 0);
    gl_attr.set_double_buffer(true);

    let mode = video
        .current_display_mode(0)
        .map_err(|e| anyhow!("failed to query display mode: {e}"))?;
    let (width, height) = (mode.w, mode.h);
    info!(
        width,
        height,
        refresh = mode.refresh_rate,
        "Opening native GLES2 window"
    );

    let window = video
        .window(
            "Now Playing (Rust GLES2)",
            width.cast_unsigned(),
            height.cast_unsigned(),
        )
        .opengl()
        .fullscreen()
        .build()
        .context("failed to create SDL2 GLES2 window")?;
    sdl.mouse().show_cursor(false);

    let gl_ctx = window
        .gl_create_context()
        .map_err(|e| anyhow!("GLES2 context creation failed: {e}"))?;
    if let Err(err) = video.gl_set_swap_interval(SwapInterval::VSync) {
        warn!(error = %err, "VSync swap interval unsupported; continuing");
    }

    let gl = unsafe {
        glow::Context::from_loader_function(|s| video.gl_get_proc_address(s).cast::<_>())
    };
    Ok((sdl, window, gl_ctx, gl, width, height))
}

/// Mutable state for the 1:1 Python dip-to-black transition machine.
struct SceneController {
    mode: ViewMode,
    fade_state: FadeState,
    fade_progress: f32,
    pending_msg: Option<DisplayMessage>,
    theme: ThemeColors,
    recent_themes: VecDeque<ThemeColors>,
    themes_path: PathBuf,
    last_status_theme_idx: usize,
    last_status_text: String,
    retry_text: String,
    retry_dirty: bool,
    rng_state: u64,
    target_rms: f32,
    smooth_rms: f32,
    refreshing: bool,
    track_started: Instant,
}

impl SceneController {
    fn new(themes_path: PathBuf) -> Self {
        let mut recent_themes = VecDeque::with_capacity(20);
        if let Ok(raw) = std::fs::read_to_string(&themes_path) {
            if let Ok(saved) = serde_json::from_str::<Vec<ThemeColors>>(&raw) {
                for t in saved.into_iter().take(20) {
                    recent_themes.push_back(t);
                }
            }
        }
        if recent_themes.is_empty() {
            for t in &STATUS_THEMES {
                recent_themes.push_back(t.clone());
            }
        }
        let initial_theme = recent_themes
            .front()
            .cloned()
            .unwrap_or_else(|| STATUS_THEMES[0].clone());
        Self {
            mode: ViewMode::Clock,
            fade_state: FadeState::None,
            fade_progress: 0.0,
            pending_msg: None,
            theme: initial_theme,
            recent_themes,
            themes_path,
            last_status_theme_idx: 0,
            last_status_text: String::new(),
            retry_text: String::new(),
            retry_dirty: false,
            rng_state: 0xD1B5_4A32_D192_ED03,
            target_rms: 0.0,
            smooth_rms: 0.0,
            refreshing: false,
            track_started: Instant::now(),
        }
    }

    fn pick_random_status_theme(&mut self) -> ThemeColors {
        let len = self.recent_themes.len();
        if len == 0 {
            return STATUS_THEMES[0].clone();
        }
        // Simple xorshift64 pseudo-random picker avoiding back-to-back repeats.
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        let mut idx = usize::try_from(x % (len as u64)).unwrap_or(0);
        if len > 1 && idx == self.last_status_theme_idx {
            idx = (idx + 1) % len;
        }
        self.last_status_theme_idx = idx;
        self.recent_themes[idx].clone()
    }

    fn record_album_theme(&mut self, theme: &ThemeColors) {
        if self.recent_themes.iter().any(|t| t == theme) {
            return;
        }
        if self.recent_themes.len() >= 20 {
            self.recent_themes.pop_front();
        }
        self.recent_themes.push_back(theme.clone());
        let list: Vec<&ThemeColors> = self.recent_themes.iter().collect();
        if let Ok(json) = serde_json::to_string_pretty(&list) {
            let _ = std::fs::write(&self.themes_path, json);
        }
    }

    fn ingest(&mut self, msg: DisplayMessage) {
        match msg {
            DisplayMessage::Rms { level } => self.target_rms = level.clamp(0.0, 1.0),
            DisplayMessage::Refreshing { active, retry_text } => {
                self.refreshing = active;
                if self.retry_text != retry_text {
                    self.retry_text = retry_text;
                    self.retry_dirty = true;
                }
            }
            DisplayMessage::Clock => {
                if self.mode != ViewMode::Clock || self.pending_msg.is_some() {
                    self.queue_fade(DisplayMessage::Clock);
                }
            }
            DisplayMessage::Status { ref message, fade } => {
                if self.mode == ViewMode::Status && self.last_status_text == *message {
                    return;
                }
                if fade {
                    self.queue_fade(msg);
                } else {
                    self.pending_msg = Some(msg);
                }
            }
            DisplayMessage::Track { .. } => self.queue_fade(msg),
        }
    }

    fn queue_fade(&mut self, msg: DisplayMessage) {
        self.pending_msg = Some(msg);
        if self.fade_state != FadeState::Out {
            self.fade_state = FadeState::Out;
            self.fade_progress = 0.0;
        }
    }

    fn step_fade(
        &mut self,
        dt: f32,
        gpu: &mut GpuState,
        tr: Option<&TextRenderer>,
        mosaic: &mut MosaicState,
    ) -> f32 {
        match self.fade_state {
            FadeState::None => {
                if let Some(msg) = self.pending_msg.take() {
                    self.apply_scene(msg, gpu, tr, mosaic);
                }
                0.0
            }
            FadeState::Out => {
                self.fade_progress = (self.fade_progress + dt / FADE_HALF_DURATION_S).min(1.0);
                let alpha = smoothstep01(self.fade_progress);
                if self.fade_progress >= 1.0 {
                    if let Some(msg) = self.pending_msg.take() {
                        self.apply_scene(msg, gpu, tr, mosaic);
                    }
                    self.fade_progress = 0.0;
                    self.fade_state = FadeState::In;
                }
                alpha
            }
            FadeState::In => {
                self.fade_progress = (self.fade_progress + dt / FADE_HALF_DURATION_S).min(1.0);
                let alpha = smoothstep01(1.0 - self.fade_progress);
                if self.fade_progress >= 1.0 {
                    self.fade_progress = 0.0;
                    self.fade_state = FadeState::None;
                }
                alpha
            }
        }
    }

    fn apply_scene(
        &mut self,
        msg: DisplayMessage,
        gpu: &mut GpuState,
        tr: Option<&TextRenderer>,
        mosaic: &mut MosaicState,
    ) {
        match msg {
            DisplayMessage::Clock => {
                self.mode = ViewMode::Clock;
                self.refreshing = false;
                self.last_status_text.clear();
            }
            DisplayMessage::Status { message, .. } => {
                if self.mode == ViewMode::Clock {
                    self.theme = self.pick_random_status_theme();
                    gpu.update_gradient(&self.theme);
                }
                self.mode = ViewMode::Status;
                self.last_status_text.clone_from(&message);
                if let Some(text_r) = tr {
                    let mut parts = message.splitn(2, '\n');
                    let main_msg = parts.next().unwrap_or("");
                    let sub_msg = parts.next().unwrap_or("");
                    let main_tex = text_r.rasterize_line(main_msg, STATUS_FONT_PX, [255, 255, 255]);
                    let sub_tex = if sub_msg.is_empty() {
                        None
                    } else {
                        text_r.rasterize_line(sub_msg, STATUS_SUB_FONT_PX, [235, 238, 245])
                    };
                    GpuState::replace_tex_asset(&gpu.gl, &mut gpu.status_tex, main_tex);
                    GpuState::replace_tex_asset(&gpu.gl, &mut gpu.status_sub_tex, sub_tex);
                }
            }
            DisplayMessage::Track {
                title,
                artist,
                album,
                release_year,
                cover_art_path,
                theme: next_theme,
            } => {
                let resolved_theme = if next_theme == ThemeColors::default() {
                    cover_art_path
                        .as_deref()
                        .and_then(|p| assets::dominant_theme_from_cover(Path::new(p)))
                        .unwrap_or(next_theme)
                } else {
                    next_theme
                };
                self.record_album_theme(&resolved_theme);
                self.theme = resolved_theme;
                gpu.update_gradient(&self.theme);
                gpu.update_cover(cover_art_path.as_deref());
                if let Some(ref p) = cover_art_path {
                    mosaic.add_if_unique(PathBuf::from(p));
                }
                if let Some(text_r) = tr {
                    let meta = match (album.is_empty(), release_year.is_empty()) {
                        (false, false) => format!("{album} • {release_year}"),
                        (false, true) => album,
                        (true, false) => release_year,
                        (true, true) => String::new(),
                    };
                    let white = [255, 255, 255];
                    let t = text_r.rasterize_line(&title, 108.0, white);
                    let a = text_r.rasterize_line(&artist, 72.0, white);
                    let m = text_r.rasterize_line(&meta, 48.0, white);
                    GpuState::replace_tex_asset(&gpu.gl, &mut gpu.title_tex, t);
                    GpuState::replace_tex_asset(&gpu.gl, &mut gpu.artist_tex, a);
                    GpuState::replace_tex_asset(&gpu.gl, &mut gpu.meta_tex, m);
                }
                self.mode = ViewMode::Track;
                self.refreshing = false;
                self.last_status_text.clear();
                self.track_started = Instant::now();
            }
            DisplayMessage::Rms { .. } | DisplayMessage::Refreshing { .. } => {}
        }
    }
}

/// Registers `SIGTERM` (shutdown) and `SIGUSR1` (one-shot PNG frame capture).
fn register_signals(shutdown: &Arc<AtomicBool>) -> Result<Arc<AtomicBool>> {
    flag::register(SIGTERM, Arc::clone(shutdown)).context("failed to register SIGTERM handler")?;
    let screenshot_requested = Arc::new(AtomicBool::new(false));
    flag::register(SIGUSR1, Arc::clone(&screenshot_requested))
        .context("failed to register SIGUSR1 handler")?;
    Ok(screenshot_requested)
}

/// Runs the full Phase 1 native-resolution GLES2 render loop until `shutdown` is `true`.
pub fn run_gles2_loop(
    config: &Config,
    rx: &Receiver<DisplayMessage>,
    shutdown: &Arc<AtomicBool>,
) -> Result<()> {
    let (sdl, window, _gl_ctx, gl, width, height) = init_sdl_window()?;
    let mut wifi = WifiStatus::read();
    let themes_path = config
        .album_cache_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("recent_themes.json");
    let mut ctrl = SceneController::new(themes_path);
    let mut gpu = GpuState::new(gl, width, height, &ctrl.theme, wifi)?;

    let font_path = config.resources_dir.join(FONT_FILENAME);
    let text_renderer = TextRenderer::from_path(&font_path)
        .inspect_err(|err| warn!(error = %err, "text rendering disabled"))
        .ok();
    let mut mosaic = MosaicState::from_cache_dir(&config.album_cache_dir);

    let mut events = sdl
        .event_pump()
        .map_err(|e| anyhow!("event_pump failed: {e}"))?;
    let screenshot_requested = register_signals(shutdown)?;

    let start = Instant::now();
    let mut last_frame = Instant::now();
    let mut wifi_timer = Instant::now();
    let mut fps_timer = Instant::now();
    let mut frame_count: u32 = 0;
    let mut last_minute = String::new();

    while !shutdown.load(Ordering::Relaxed) {
        if poll_should_quit(&mut events) {
            shutdown.store(true, Ordering::Relaxed);
        }

        let now = Instant::now();
        let dt = now.duration_since(last_frame).as_secs_f32().min(0.05);
        last_frame = now;

        while let Ok(msg) = rx.try_recv() {
            ctrl.ingest(msg);
        }

        if wifi_timer.elapsed().as_secs_f32() >= 5.0 {
            let next_wifi = WifiStatus::read();
            if next_wifi != wifi {
                wifi = next_wifi;
                gpu.update_wifi(wifi);
            }
            wifi_timer = now;
        }

        refresh_clock_textures(
            &mut gpu,
            text_renderer.as_ref(),
            &ctrl.theme,
            &mut last_minute,
        );
        update_retry_spinner(&mut gpu, text_renderer.as_ref(), &mut ctrl);

        let alpha_step = if ctrl.target_rms > ctrl.smooth_rms {
            0.30
        } else {
            0.08
        };
        ctrl.smooth_rms += (ctrl.target_rms - ctrl.smooth_rms) * alpha_step;
        let fade_overlay_alpha = ctrl.step_fade(dt, &mut gpu, text_renderer.as_ref(), &mut mosaic);
        if ctrl.mode == ViewMode::Clock {
            mosaic.update(dt);
        }

        let elapsed_s = start.elapsed().as_secs_f32();
        let scene = SceneParams {
            mode: ctrl.mode,
            display_mode: config.display_mode,
            theme: &ctrl.theme,
            osc: (elapsed_s * 0.22).sin() * 0.22,
            smooth_rms: ctrl.smooth_rms,
            fade_overlay_alpha,
            brightness: config.brightness,
            vinyl_angle: elapsed_s * 0.65,
            spinner_angle: -elapsed_s * 4.2,
            refreshing: ctrl.refreshing,
            jiggle_ndc: (
                (elapsed_s * 0.03).sin() * 0.025,
                (elapsed_s * 0.02).cos() * 0.020,
            ),
            track_elapsed_s: ctrl.track_started.elapsed().as_secs_f32(),
            mosaic: &mosaic,
        };
        gpu.draw_scene(&scene);
        if screenshot_requested.swap(false, Ordering::Relaxed) {
            gpu.save_screenshot(Path::new("/tmp/frame.png"));
        }
        window.gl_swap_window();

        frame_count += 1;
        let fps_elapsed = fps_timer.elapsed().as_secs_f64();
        if fps_elapsed >= 5.0 {
            let fps = f64::from(frame_count) / fps_elapsed;
            info!(
                fps = format!("{fps:.1}"),
                width, height, "GLES2 render heartbeat"
            );
            frame_count = 0;
            fps_timer = now;
        }
    }

    info!("GLES2 renderer shut down cleanly");
    Ok(())
}

fn poll_should_quit(events: &mut sdl2::EventPump) -> bool {
    events.poll_iter().any(|event| {
        matches!(
            event,
            Event::Quit { .. }
                | Event::KeyDown {
                    keycode: Some(Keycode::Escape),
                    ..
                }
        )
    })
}

fn update_retry_spinner(
    gpu: &mut GpuState,
    text_renderer: Option<&TextRenderer>,
    ctrl: &mut SceneController,
) {
    if !ctrl.retry_dirty {
        return;
    }
    if let Some(tr) = text_renderer {
        let tex = if ctrl.retry_text.is_empty() {
            None
        } else {
            tr.rasterize_line(&ctrl.retry_text, 28.0, [255, 255, 255])
        };
        GpuState::replace_tex_asset(&gpu.gl, &mut gpu.spinner_text_tex, tex);
    }
    ctrl.retry_dirty = false;
}

fn refresh_clock_textures(
    gpu: &mut GpuState,
    text_renderer: Option<&TextRenderer>,
    theme: &ThemeColors,
    last_minute: &mut String,
) {
    let dt_now = Local::now();
    let minute_key = dt_now.format("%H:%M").to_string();
    if minute_key == *last_minute {
        return;
    }
    if let Some(tr) = text_renderer {
        let date_str = dt_now.format("%A, %B %-d").to_string();
        let mut clk = tr.rasterize_line(&minute_key, 220.0, [242, 244, 248]);
        if let Some(ref mut r) = clk {
            crate::display::text::apply_vertical_gradient(r, theme.primary, theme.secondary);
        }
        let mut dt_tex = tr.rasterize_line(&date_str, 58.0, [234, 238, 246]);
        if let Some(ref mut r) = dt_tex {
            crate::display::text::apply_vertical_gradient(r, theme.primary, theme.secondary);
        }
        GpuState::replace_tex_asset(&gpu.gl, &mut gpu.clock_tex, clk);
        GpuState::replace_tex_asset(&gpu.gl, &mut gpu.date_tex, dt_tex);
    }
    *last_minute = minute_key;
}
