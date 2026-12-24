//! Hardware-accelerated OpenGL ES 2.0 renderer via SDL2 (`kmsdrm`).
//!
//! Renders the travelling 5-stop diagonal gradient and audio-reactive radial
//! glow entirely on the VideoCore IV GPU at the display's native resolution
//! (e.g., `2048x1152@60`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use glow::HasContext;
use sdl2::event::Event;
use sdl2::keyboard::Keycode;
use sdl2::video::{GLProfile, SwapInterval};
use tracing::{info, warn};

use crate::protocol::{DisplayMessage, Rgb, ThemeColors};

const VERT_SRC: &str = r#"#version 100
attribute vec2 a_pos;
varying vec2 v_uv;
void main() {
    v_uv = a_pos * 0.5 + 0.5;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

const FRAG_SRC: &str = r#"#version 100
precision mediump float;
varying vec2 v_uv;

uniform float u_time;
uniform float u_rms;
uniform float u_is_clock;
uniform vec2 u_res;
uniform vec3 u_bg;
uniform vec3 u_prim;
uniform vec3 u_sec;
uniform vec3 u_tert;

vec3 gradient_stop(float r) {
    float p = clamp(r, 0.0, 0.9999) * 4.0;
    if (p < 1.0) {
        return mix(u_bg, u_prim, p);
    } else if (p < 2.0) {
        return mix(u_prim, u_sec, p - 1.0);
    } else if (p < 3.0) {
        return mix(u_sec, u_tert, p - 2.0);
    } else {
        return mix(u_tert, u_bg, p - 3.0);
    }
}

void main() {
    // 1. Travelling 5-stop diagonal gradient (computed per pixel on the GPU)
    float osc = sin(u_time * 0.75) * 0.22;
    float diag = (v_uv.x + (1.0 - v_uv.y)) * 0.5 + osc;
    vec3 col = gradient_stop(fract(diag));

    // 2. Subtle audio-reactive radial halo (positioned where the album sleeve sits)
    vec2 center = vec2(0.30, 0.50);
    vec2 aspect = vec2(u_res.x / max(1.0, u_res.y), 1.0);
    float dist = length((v_uv - center) * aspect);
    float radius = 0.42 + u_rms * 0.20;
    float halo = smoothstep(radius, 0.14, dist);
    vec3 glow_col = mix(u_prim, u_sec, clamp(dist * 1.4, 0.0, 1.0)) * 0.65 + vec3(0.35);
    col = mix(col, glow_col, halo * (0.12 + u_rms * 0.52));

    // 3. Dim to clean dark canvas when in CLOCK screensaver mode
    vec3 clock_bg = vec3(12.0 / 255.0, 12.0 / 255.0, 15.0 / 255.0);
    col = mix(col, clock_bg, u_is_clock);

    gl_FragColor = vec4(col, 1.0);
}
"#;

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

/// Runs the native-resolution GLES2 render loop until `running` becomes `false`.
pub fn run_gles2_loop(rx: Receiver<DisplayMessage>, running: Arc<AtomicBool>) -> Result<()> {
    if std::env::var_os("DISPLAY").is_none() {
        std::env::set_var("SDL_VIDEODRIVER", "kmsdrm");
    }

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

    let (program, vbo, u_time, u_rms, u_is_clock, u_res, u_bg, u_prim, u_sec, u_tert) = unsafe {
        let program = link_program(&gl, VERT_SRC, FRAG_SRC)?;
        gl.use_program(Some(program));

        // Full-screen triangle strip (4 vertices in clip space)
        let verts: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
        let vbo = gl
            .create_buffer()
            .map_err(|e| anyhow!("create_buffer failed: {e}"))?;
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        let bytes =
            std::slice::from_raw_parts(verts.as_ptr() as *const u8, std::mem::size_of_val(&verts));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STATIC_DRAW);

        let a_pos = gl
            .get_attrib_location(program, "a_pos")
            .ok_or_else(|| anyhow!("missing attribute a_pos"))?;
        gl.enable_vertex_attrib_array(a_pos);
        gl.vertex_attrib_pointer_f32(a_pos, 2, glow::FLOAT, false, 8, 0);

        let u_time = gl.get_uniform_location(program, "u_time");
        let u_rms = gl.get_uniform_location(program, "u_rms");
        let u_is_clock = gl.get_uniform_location(program, "u_is_clock");
        let u_res = gl.get_uniform_location(program, "u_res");
        let u_bg = gl.get_uniform_location(program, "u_bg");
        let u_prim = gl.get_uniform_location(program, "u_prim");
        let u_sec = gl.get_uniform_location(program, "u_sec");
        let u_tert = gl.get_uniform_location(program, "u_tert");

        gl.viewport(0, 0, width as i32, height as i32);
        (
            program, vbo, u_time, u_rms, u_is_clock, u_res, u_bg, u_prim, u_sec, u_tert,
        )
    };

    let mut events = sdl
        .event_pump()
        .map_err(|e| anyhow!("event_pump failed: {e}"))?;
    let start = Instant::now();
    let mut theme = ThemeColors {
        bg: [24, 36, 54],
        primary: [255, 92, 168],
        secondary: [92, 200, 255],
        tertiary: [40, 32, 72],
        quaternary: [240, 244, 255],
    };
    let mut target_rms: f32 = 0.25;
    let mut smooth_rms: f32 = 0.25;
    let mut is_clock: f32 = 0.0;
    let mut target_clock: f32 = 0.0;
    let mut frame_count: u64 = 0;
    let mut fps_timer = Instant::now();

    while running.load(Ordering::Relaxed) {
        for event in events.poll_iter() {
            match event {
                Event::Quit { .. }
                | Event::KeyDown {
                    keycode: Some(Keycode::Escape),
                    ..
                } => {
                    running.store(false, Ordering::Relaxed);
                }
                _ => {}
            }
        }

        while let Ok(msg) = rx.try_recv() {
            match msg {
                DisplayMessage::Track { theme: t, .. } => {
                    theme = t;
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

        let alpha_step = if target_rms > smooth_rms { 0.30 } else { 0.08 };
        smooth_rms += (target_rms - smooth_rms) * alpha_step;
        is_clock += (target_clock - is_clock) * 0.08;

        let t = start.elapsed().as_secs_f32();
        let (br, bg, bb) = rgb_to_vec3(theme.bg);
        let (pr, pg, pb) = rgb_to_vec3(theme.primary);
        let (sr, sg, sb) = rgb_to_vec3(theme.secondary);
        let (tr, tg, tb) = rgb_to_vec3(theme.tertiary);

        unsafe {
            gl.uniform_1_f32(u_time.as_ref(), t);
            gl.uniform_1_f32(u_rms.as_ref(), smooth_rms);
            gl.uniform_1_f32(u_is_clock.as_ref(), is_clock);
            gl.uniform_2_f32(u_res.as_ref(), width as f32, height as f32);
            gl.uniform_3_f32(u_bg.as_ref(), br, bg, bb);
            gl.uniform_3_f32(u_prim.as_ref(), pr, pg, pb);
            gl.uniform_3_f32(u_sec.as_ref(), sr, sg, sb);
            gl.uniform_3_f32(u_tert.as_ref(), tr, tg, tb);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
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
        gl.delete_buffer(vbo);
        gl.delete_program(program);
    }
    info!("GLES2 renderer shut down cleanly");
    Ok(())
}
