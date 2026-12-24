//! Hardware-accelerated OpenGL ES 2.0 renderer via SDL2 (`kmsdrm`).
//!
//! Optimized for the Raspberry Pi 3B VideoCore IV GPU at native resolution
//! (e.g., `2048x1152@60`):
//! - Background travelling 5-stop diagonal gradient uses a 64x1 repeating
//!   RGBA texture with UV interpolation computed in the vertex shader (one
//!   texture sample per pixel, zero branching or trig in the fragment shader).
//! - Audio-reactive radial halo is drawn as a separate alpha-blended quad
//!   sampling a pre-baked 128x128 soft radial texture.
//! - `CLOCK` screensaver dimming skips the gradient entirely when fully dark.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use glow::HasContext;
use sdl2::event::Event;
use sdl2::keyboard::Keycode;
use sdl2::video::{GLProfile, SwapInterval};
use signal_hook::consts::SIGTERM;
use signal_hook::flag;
use tracing::{info, warn};

use crate::protocol::{DisplayMessage, Rgb, ThemeColors};

const GRADIENT_TEX_WIDTH: usize = 256;
const GLOW_TEX_SIZE: usize = 128;

const CLOCK_BG: (f32, f32, f32) = (12.0 / 255.0, 12.0 / 255.0, 15.0 / 255.0);

/// Fullscreen gradient vertex shader: computes the diagonal UV coordinate
/// once per vertex (4 vertices total) instead of per pixel.
const GRAD_VERT_SRC: &str = r#"#version 100
attribute vec2 a_pos;
uniform float u_osc;
varying float v_grad_u;
void main() {
    vec2 uv = a_pos * 0.5 + 0.5;
    v_grad_u = (uv.x + (1.0 - uv.y)) * 0.35 + u_osc;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

/// Fullscreen gradient fragment shader: single hardware-filtered lookup.
const GRAD_FRAG_SRC: &str = r#"#version 100
precision mediump float;
varying float v_grad_u;
uniform sampler2D u_grad_tex;
void main() {
    gl_FragColor = texture2D(u_grad_tex, vec2(v_grad_u, 0.5));
}
"#;

/// Positioned textured-quad vertex shader (reused for glow, sleeve, vinyl, icons).
const QUAD_VERT_SRC: &str = r#"#version 100
attribute vec2 a_pos;
uniform vec4 u_rect; // (center_x, center_y, half_w, half_h) in NDC
varying vec2 v_uv;
void main() {
    v_uv = a_pos * 0.5 + 0.5;
    vec2 pos = u_rect.xy + a_pos * u_rect.zw;
    gl_Position = vec4(pos, 0.0, 1.0);
}
"#;

/// Tinted textured-quad fragment shader.
const QUAD_FRAG_SRC: &str = r#"#version 100
precision mediump float;
varying vec2 v_uv;
uniform sampler2D u_tex;
uniform vec4 u_color;
void main() {
    gl_FragColor = texture2D(u_tex, v_uv) * u_color;
}
"#;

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
    (s * 255.0).round() as u8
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
fn build_gradient_strip(theme: &ThemeColors) -> Vec<u8> {
    let stops = [
        theme.bg,
        theme.primary,
        theme.secondary,
        theme.tertiary,
        theme.bg,
    ];
    let mut pixels = Vec::with_capacity(GRADIENT_TEX_WIDTH * 4);
    for i in 0..GRADIENT_TEX_WIDTH {
        let u = i as f32 / GRADIENT_TEX_WIDTH as f32;
        let scaled = u * 4.0;
        let idx = (scaled.floor() as usize).min(3);
        let frac = scaled - idx as f32;
        let c = smooth_blend_rgb(stops[idx], stops[idx + 1], frac);
        pixels.extend_from_slice(&[c[0], c[1], c[2], 255]);
    }
    pixels
}

/// Pre-bakes a soft radial glow texture (`GLOW_TEX_SIZE x GLOW_TEX_SIZE` RGBA).
fn build_glow_texture() -> Vec<u8> {
    let mut pixels = Vec::with_capacity(GLOW_TEX_SIZE * GLOW_TEX_SIZE * 4);
    let denom = (GLOW_TEX_SIZE - 1) as f32;
    for y in 0..GLOW_TEX_SIZE {
        let ny = (y as f32 / denom) * 2.0 - 1.0;
        for x in 0..GLOW_TEX_SIZE {
            let nx = (x as f32 / denom) * 2.0 - 1.0;
            let dist = (nx * nx + ny * ny).sqrt();
            // Smoothstep falloff matching the original `smoothstep(1.0, 0.22, dist)`
            let t = ((1.0 - dist) / (1.0 - 0.22)).clamp(0.0, 1.0);
            let alpha = t * t * (3.0 - 2.0 * t);
            pixels.extend_from_slice(&[255, 255, 255, (alpha * 255.0).round() as u8]);
        }
    }
    pixels
}

/// Converts an `[u8; 3]` RGB color into normalized `0.0..=1.0` floats.
fn rgb_to_vec3(rgb: Rgb) -> (f32, f32, f32) {
    (
        f32::from(rgb[0]) / 255.0,
        f32::from(rgb[1]) / 255.0,
        f32::from(rgb[2]) / 255.0,
    )
}

/// Compiles a single GLSL shader stage.
///
/// # Safety
/// Must be called with a valid, current GLES2 context.
unsafe fn compile_shader(gl: &glow::Context, stage: u32, src: &str) -> Result<glow::Shader> {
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

/// Links vertex + fragment shaders into a GLES2 program.
///
/// # Safety
/// Must be called with a valid, current GLES2 context.
unsafe fn link_program(
    gl: &glow::Context,
    vert_src: &str,
    frag_src: &str,
) -> Result<glow::Program> {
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

/// Creates a 2D RGBA texture with linear filtering and the given wrap mode.
///
/// # Safety
/// Must be called with a valid, current GLES2 context.
unsafe fn create_rgba_texture(
    gl: &glow::Context,
    width: i32,
    height: i32,
    wrap_s: u32,
    wrap_t: u32,
    pixels: &[u8],
) -> Result<glow::Texture> {
    let tex = gl
        .create_texture()
        .map_err(|e| anyhow!("create_texture failed: {e}"))?;
    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
    gl.tex_parameter_i32(
        glow::TEXTURE_2D,
        glow::TEXTURE_MIN_FILTER,
        glow::LINEAR as i32,
    );
    gl.tex_parameter_i32(
        glow::TEXTURE_2D,
        glow::TEXTURE_MAG_FILTER,
        glow::LINEAR as i32,
    );
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, wrap_s as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, wrap_t as i32);
    gl.tex_image_2d(
        glow::TEXTURE_2D,
        0,
        glow::RGBA as i32,
        width,
        height,
        0,
        glow::RGBA,
        glow::UNSIGNED_BYTE,
        glow::PixelUnpackData::Slice(Some(pixels)),
    );
    Ok(tex)
}

/// Runs the native-resolution GLES2 render loop until `shutdown` becomes `true`.
pub fn run_gles2_loop(rx: Receiver<DisplayMessage>, shutdown: Arc<AtomicBool>) -> Result<()> {
    if std::env::var_os("DISPLAY").is_none() {
        std::env::set_var("SDL_VIDEODRIVER", "kmsdrm");
    }
    // Prevent SDL2 from swallowing SIGTERM/SIGINT so `timeout` and systemd stop work cleanly.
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
    let (width, height) = (mode.w as u32, mode.h as u32);
    info!(
        width,
        height,
        refresh = mode.refresh_rate,
        "Opening native GLES2 window"
    );

    let window = video
        .window("Now Playing (Rust GLES2)", width, height)
        .opengl()
        .fullscreen()
        .build()
        .context("failed to create SDL2 GLES2 window")?;
    sdl.mouse().show_cursor(false);

    let _gl_ctx = window
        .gl_create_context()
        .map_err(|e| anyhow!("GLES2 context creation failed: {e}"))?;
    if let Err(err) = video.gl_set_swap_interval(SwapInterval::VSync) {
        warn!(error = %err, "VSync swap interval unsupported; continuing");
    }

    let gl = unsafe {
        glow::Context::from_loader_function(|s| video.gl_get_proc_address(s) as *const _)
    };

    let mut theme = ThemeColors {
        bg: [24, 36, 54],
        primary: [255, 92, 168],
        secondary: [92, 200, 255],
        tertiary: [40, 32, 72],
        quaternary: [240, 244, 255],
    };

    let (
        grad_program,
        grad_u_osc,
        grad_u_tex,
        grad_tex,
        quad_program,
        quad_u_rect,
        quad_u_tex,
        quad_u_color,
        glow_tex,
        white_tex,
        vbo,
    ) = unsafe {
        let grad_program = link_program(&gl, GRAD_VERT_SRC, GRAD_FRAG_SRC)?;
        let quad_program = link_program(&gl, QUAD_VERT_SRC, QUAD_FRAG_SRC)?;

        // Shared unit quad (-1..1 triangle strip) for both shaders.
        let verts: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
        let vbo = gl
            .create_buffer()
            .map_err(|e| anyhow!("create_buffer failed: {e}"))?;
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        let bytes =
            std::slice::from_raw_parts(verts.as_ptr() as *const u8, std::mem::size_of_val(&verts));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STATIC_DRAW);

        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);

        let grad_u_osc = gl.get_uniform_location(grad_program, "u_osc");
        let grad_u_tex = gl.get_uniform_location(grad_program, "u_grad_tex");
        let quad_u_rect = gl.get_uniform_location(quad_program, "u_rect");
        let quad_u_tex = gl.get_uniform_location(quad_program, "u_tex");
        let quad_u_color = gl.get_uniform_location(quad_program, "u_color");

        let grad_pixels = build_gradient_strip(&theme);
        let grad_tex = create_rgba_texture(
            &gl,
            GRADIENT_TEX_WIDTH as i32,
            1,
            glow::REPEAT,
            glow::CLAMP_TO_EDGE,
            &grad_pixels,
        )?;

        let glow_pixels = build_glow_texture();
        let glow_tex = create_rgba_texture(
            &gl,
            GLOW_TEX_SIZE as i32,
            GLOW_TEX_SIZE as i32,
            glow::CLAMP_TO_EDGE,
            glow::CLAMP_TO_EDGE,
            &glow_pixels,
        )?;

        let white_tex = create_rgba_texture(
            &gl,
            1,
            1,
            glow::CLAMP_TO_EDGE,
            glow::CLAMP_TO_EDGE,
            &[255, 255, 255, 255],
        )?;

        gl.viewport(0, 0, width as i32, height as i32);
        gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
        gl.clear_color(CLOCK_BG.0, CLOCK_BG.1, CLOCK_BG.2, 1.0);

        (
            grad_program,
            grad_u_osc,
            grad_u_tex,
            grad_tex,
            quad_program,
            quad_u_rect,
            quad_u_tex,
            quad_u_color,
            glow_tex,
            white_tex,
            vbo,
        )
    };

    let mut events = sdl
        .event_pump()
        .map_err(|e| anyhow!("event_pump failed: {e}"))?;
    // Register SIGTERM after SDL2 subsystems & event pump are initialized.
    // Note: `signal_hook::flag::register` sets the AtomicBool to `true` on signal.
    flag::register(SIGTERM, Arc::clone(&shutdown)).context("failed to register SIGTERM handler")?;
    let start = Instant::now();
    let aspect = width as f32 / (height.max(1) as f32);
    let mut target_rms: f32 = 0.25;
    let mut smooth_rms: f32 = 0.25;
    let mut is_clock: f32 = 0.0;
    let mut target_clock: f32 = 0.0;
    let mut frame_count: u64 = 0;
    let mut fps_timer = Instant::now();

    while !shutdown.load(Ordering::Relaxed) {
        for event in events.poll_iter() {
            match event {
                Event::Quit { .. }
                | Event::KeyDown {
                    keycode: Some(Keycode::Escape),
                    ..
                } => {
                    shutdown.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
        }

        let mut theme_dirty = false;
        while let Ok(msg) = rx.try_recv() {
            match msg {
                DisplayMessage::Track { theme: t, .. } => {
                    theme = t;
                    theme_dirty = true;
                    target_clock = 0.0;
                }
                DisplayMessage::Clock => {
                    target_clock = 1.0;
                }
                DisplayMessage::Rms { level } => {
                    target_rms = level.clamp(0.0, 1.0);
                }
                DisplayMessage::Status { .. } | DisplayMessage::Refreshing { .. } => {}
            }
        }

        if theme_dirty {
            let grad_pixels = build_gradient_strip(&theme);
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(grad_tex));
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    GRADIENT_TEX_WIDTH as i32,
                    1,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&grad_pixels)),
                );
            }
        }

        let alpha_step = if target_rms > smooth_rms { 0.30 } else { 0.08 };
        smooth_rms += (target_rms - smooth_rms) * alpha_step;
        is_clock += (target_clock - is_clock) * 0.08;

        let t = start.elapsed().as_secs_f32();
        let osc = (t * 0.75).sin() * 0.22;

        unsafe {
            if is_clock >= 0.996 {
                gl.clear(glow::COLOR_BUFFER_BIT);
            } else {
                // 1. Fullscreen travelling diagonal gradient (1 texture fetch/pixel)
                gl.disable(glow::BLEND);
                gl.use_program(Some(grad_program));
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(grad_tex));
                gl.uniform_1_i32(grad_u_tex.as_ref(), 0);
                gl.uniform_1_f32(grad_u_osc.as_ref(), osc);
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

                // 2. Audio-reactive radial halo (textured quad around sleeve position)
                let radius = 0.42 + smooth_rms * 0.20;
                // UV height 1.0 == NDC height 2.0
                let half_h = radius * 2.0;
                let half_w = half_h / aspect;
                let (pr, pg, pb) = rgb_to_vec3(theme.primary);
                let (sr, sg, sb) = rgb_to_vec3(theme.secondary);
                let glow_r = ((pr + sr) * 0.5) * 0.65 + 0.35;
                let glow_g = ((pg + sg) * 0.5) * 0.65 + 0.35;
                let glow_b = ((pb + sb) * 0.5) * 0.65 + 0.35;
                let glow_a = 0.12 + smooth_rms * 0.52;

                gl.enable(glow::BLEND);
                gl.use_program(Some(quad_program));
                gl.bind_texture(glow::TEXTURE_2D, Some(glow_tex));
                gl.uniform_1_i32(quad_u_tex.as_ref(), 0);
                // Sleeve center is at UV (0.30, 0.50) -> NDC (-0.40, 0.0)
                gl.uniform_4_f32(quad_u_rect.as_ref(), -0.40, 0.0, half_w, half_h);
                gl.uniform_4_f32(quad_u_color.as_ref(), glow_r, glow_g, glow_b, glow_a);
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);

                // 3. Fade overlay when transitioning toward CLOCK screensaver mode
                if is_clock > 0.004 {
                    gl.bind_texture(glow::TEXTURE_2D, Some(white_tex));
                    gl.uniform_4_f32(quad_u_rect.as_ref(), 0.0, 0.0, 1.0, 1.0);
                    gl.uniform_4_f32(
                        quad_u_color.as_ref(),
                        CLOCK_BG.0,
                        CLOCK_BG.1,
                        CLOCK_BG.2,
                        is_clock,
                    );
                    gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                }
            }
        }
        window.gl_swap_window();

        frame_count += 1;
        if fps_timer.elapsed().as_secs_f32() >= 5.0 {
            let fps = frame_count as f32 / fps_timer.elapsed().as_secs_f32();
            info!(
                fps = format!("{fps:.1}"),
                width, height, "GLES2 render heartbeat"
            );
            frame_count = 0;
            fps_timer = Instant::now();
        }
    }

    unsafe {
        gl.delete_texture(white_tex);
        gl.delete_texture(glow_tex);
        gl.delete_texture(grad_tex);
        gl.delete_buffer(vbo);
        gl.delete_program(quad_program);
        gl.delete_program(grad_program);
    }
    info!("GLES2 renderer shut down cleanly");
    Ok(())
}
