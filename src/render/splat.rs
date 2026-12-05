//! Gaussian splats as instanced screen-space quads (EWA splatting).
//!
//! Splat data lives in an RGBA32UI texture (two texels per splat, see `SplatCloud`), so
//! this works on plain GLES 3.0. The sorted order is a per-instance `uint` attribute:
//! instance i draws splat `order[i]`, farthest first, blended with premultiplied
//! "over". The vertex shader projects each 3D covariance to a 2D ellipse; the fragment
//! shader evaluates the Gaussian.

use std::sync::Arc;

use anyhow::{Result, anyhow};
use glam::{Mat4, Vec2};
use glow::HasContext;

use crate::splat::{SPLATS_PER_ROW, SplatCloud, SplatDraw, WORDS_PER_SPLAT};

const TEX_WIDTH: i32 = (SPLATS_PER_ROW * 2) as i32;
/// GL_EXT_disjoint_timer_query.
const TIME_ELAPSED_EXT: u32 = 0x88BF;
/// Log the average GPU time of the splat pass every this many frames.
const TIMING_FRAMES: u32 = 120;

pub struct SplatRenderer {
    program: glow::Program,
    vao: glow::VertexArray,
    _corner_vbo: glow::Buffer,
    index_vbo: glow::Buffer,
    data: Option<glow::Texture>,
    /// Uploaded cloud and order.
    cloud: Option<u64>,
    order_seq: Option<u64>,
    count: i32,
    /// GPU timing of the pass, when the driver has timer queries.
    timer: Option<Timer>,
}

struct Timer {
    query: glow::Query,
    in_flight: bool,
    total_ns: u64,
    frames: u32,
}

impl SplatRenderer {
    pub unsafe fn new(gl: &glow::Context) -> Result<Self> {
        unsafe {
            let program = super::link(gl, VS, FS)?;
            let vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
            let corner_vbo = gl.create_buffer().map_err(|e| anyhow!(e))?;
            let index_vbo = gl.create_buffer().map_err(|e| anyhow!(e))?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(corner_vbo));
            // Quad corners in units of the ellipse axes (±2: the Gaussian is ~0 beyond).
            let corners: [f32; 8] = [-2.0, -2.0, 2.0, -2.0, -2.0, 2.0, 2.0, 2.0];
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                super::bytemuck_f32(&corners),
                glow::STATIC_DRAW,
            );
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(index_vbo));
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_i32(1, 1, glow::UNSIGNED_INT, 4, 0);
            gl.vertex_attrib_divisor(1, 1);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            let timer = gl
                .supported_extensions()
                .contains("GL_EXT_disjoint_timer_query")
                .then(|| gl.create_query().ok())
                .flatten()
                .map(|query| Timer {
                    query,
                    in_flight: false,
                    total_ns: 0,
                    frames: 0,
                });
            Ok(Self {
                program,
                vao,
                _corner_vbo: corner_vbo,
                index_vbo,
                data: None,
                cloud: None,
                order_seq: None,
                count: 0,
                timer,
            })
        }
    }

    /// Draw into the bound framebuffer. Expects blending on (ONE, ONE_MINUS_SRC_ALPHA)
    /// and depth writes off. Each splat sits at its center's depth, so with depth testing
    /// on it is drawn whole or not at all against the panels.
    pub unsafe fn draw(
        &mut self,
        gl: &glow::Context,
        splat: &SplatDraw,
        view: Mat4,
        projection: Mat4,
        size: (i32, i32),
    ) -> Result<()> {
        unsafe {
            if self.cloud != Some(splat.cloud.id) {
                self.upload_cloud(gl, &splat.cloud)?;
            }
            if self.order_seq != Some(splat.order.seq) && splat.order.cloud_id == splat.cloud.id {
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.index_vbo));
                gl.buffer_sub_data_u8_slice(
                    glow::ARRAY_BUFFER,
                    0,
                    bytemuck_u32(&splat.order.indices),
                );
                gl.bind_buffer(glow::ARRAY_BUFFER, None);
                self.order_seq = Some(splat.order.seq);
            }
            if self.order_seq.is_none() || self.count == 0 {
                return Ok(());
            }

            let viewport = Vec2::new(size.0 as f32, size.1 as f32);
            let focal = Vec2::new(projection.x_axis.x, projection.y_axis.y) * viewport * 0.5;
            let p = self.program;
            gl.use_program(Some(p));
            super::set_mat4(gl, p, "u_model_view", &(view * splat.model));
            super::set_mat4(gl, p, "u_projection", &projection);
            let loc = gl.get_uniform_location(p, "u_focal");
            gl.uniform_2_f32(loc.as_ref(), focal.x, focal.y);
            let loc = gl.get_uniform_location(p, "u_viewport");
            gl.uniform_2_f32(loc.as_ref(), viewport.x, viewport.y);
            super::set_i32(gl, p, "u_data", 0);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, self.data);
            gl.bind_vertex_array(Some(self.vao));
            gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, self.count);
            gl.bind_vertex_array(None);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        Ok(())
    }

    /// Start timing the frame's splat work (one or two `draw`s; with panel occlusion
    /// the panels drawn between them count too). Returns whether `end_timing` is due.
    pub unsafe fn begin_timing(&mut self, gl: &glow::Context) -> bool {
        let count = self.count;
        self.timer
            .as_mut()
            .is_some_and(|t| unsafe { t.begin(gl, count) })
    }

    pub unsafe fn end_timing(&mut self, gl: &glow::Context) {
        unsafe { gl.end_query(TIME_ELAPSED_EXT) };
    }

    unsafe fn upload_cloud(&mut self, gl: &glow::Context, cloud: &Arc<SplatCloud>) -> Result<()> {
        unsafe {
            if let Some(old) = self.data.take() {
                gl.delete_texture(old);
            }
            self.cloud = Some(cloud.id);
            self.order_seq = None;
            self.count = 0;

            let n = cloud.len();
            let rows = n.div_ceil(SPLATS_PER_ROW) as i32;
            let max = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
            if rows > max {
                return Err(anyhow!(
                    "{n} splats need a {TEX_WIDTH}×{rows} texture; the GPU allows {max}"
                ));
            }
            let started = std::time::Instant::now();
            let tex = gl.create_texture().map_err(|e| anyhow!(e))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA32UI, TEX_WIDTH, rows);
            // Integer textures can't be filtered: anything but NEAREST leaves them incomplete.
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::NEAREST as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::NEAREST as i32,
            );
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            let full_rows = n / SPLATS_PER_ROW;
            let row_words = SPLATS_PER_ROW * WORDS_PER_SPLAT;
            if full_rows > 0 {
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    TEX_WIDTH,
                    full_rows as i32,
                    glow::RGBA_INTEGER,
                    glow::UNSIGNED_INT,
                    glow::PixelUnpackData::Slice(Some(bytemuck_u32(
                        &cloud.packed[..full_rows * row_words],
                    ))),
                );
            }
            let rest = n - full_rows * SPLATS_PER_ROW;
            if rest > 0 {
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    full_rows as i32,
                    (rest * 2) as i32,
                    1,
                    glow::RGBA_INTEGER,
                    glow::UNSIGNED_INT,
                    glow::PixelUnpackData::Slice(Some(bytemuck_u32(
                        &cloud.packed[full_rows * row_words..],
                    ))),
                );
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
            self.data = Some(tex);

            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.index_vbo));
            gl.buffer_data_size(glow::ARRAY_BUFFER, (n * 4) as i32, glow::DYNAMIC_DRAW);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            self.count = n as i32;
            let err = gl.get_error();
            if err != glow::NO_ERROR {
                return Err(anyhow!("GL error 0x{err:x} uploading splats"));
            }
            tracing::info!(
                splats = n,
                mb = (n * WORDS_PER_SPLAT * 4) as f32 / 1e6,
                ms = started.elapsed().as_secs_f32() * 1000.0,
                "splats uploaded"
            );
        }
        Ok(())
    }
}

impl Timer {
    /// Collect the previous result if ready, and start a query unless one is pending.
    unsafe fn begin(&mut self, gl: &glow::Context, splats: i32) -> bool {
        unsafe {
            if self.in_flight {
                if gl.get_query_parameter_u32(self.query, glow::QUERY_RESULT_AVAILABLE) == 0 {
                    return false;
                }
                self.in_flight = false;
                // Nanoseconds; u32 holds up to 4 s.
                self.total_ns += gl.get_query_parameter_u32(self.query, glow::QUERY_RESULT) as u64;
                self.frames += 1;
                if self.frames == TIMING_FRAMES {
                    tracing::debug!(
                        splats,
                        gpu_ms = self.total_ns as f64 / self.frames as f64 / 1e6,
                        "splat pass"
                    );
                    self.total_ns = 0;
                    self.frames = 0;
                }
            }
            gl.begin_query(TIME_ELAPSED_EXT, self.query);
            self.in_flight = true;
            true
        }
    }
}

fn bytemuck_u32(v: &[u32]) -> &[u8] {
    // SAFETY: u32 has no padding and any byte pattern is a valid u8.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), std::mem::size_of_val(v)) }
}

/// View space looks down -Z. Pixel offsets are converted to NDC with the viewport size.
const VS: &str = r#"#version 300 es
precision highp float;
precision highp int;
precision highp usampler2D;
layout(location = 0) in vec2 a_corner;
layout(location = 1) in uint a_index;
uniform usampler2D u_data;
uniform mat4 u_model_view;
uniform mat4 u_projection;
uniform vec2 u_focal;
uniform vec2 u_viewport;
out vec4 v_color;
out vec2 v_pos;

void cull() { gl_Position = vec4(0.0, 0.0, 2.0, 1.0); }

void main() {
    int i = int(a_index);
    ivec2 tc = ivec2((i & 1023) * 2, i >> 10);
    uvec4 t0 = texelFetch(u_data, tc, 0);
    vec4 cam = u_model_view * vec4(uintBitsToFloat(t0.xyz), 1.0);
    vec4 clip = u_projection * cam;
    float lim = 1.3 * clip.w;
    // Behind (or at) the camera, or well outside the view. No far plane: distant
    // scenery stays.
    if (cam.z > -0.02 || abs(clip.x) > lim || abs(clip.y) > lim) { cull(); return; }

    uvec4 t1 = texelFetch(u_data, tc + ivec2(1, 0), 0);
    vec2 a = unpackHalf2x16(t1.x); // xx, xy
    vec2 b = unpackHalf2x16(t1.y); // xz, yy
    vec2 c = unpackHalf2x16(t1.z); // yz, zz
    mat3 sigma = mat3(a.x, a.y, b.x,
                      a.y, b.y, c.x,
                      b.x, c.x, c.y);
    // Jacobian of (x, y, z) -> pixels at this point (z is negative in front).
    float tz = -cam.z;
    mat3 J = mat3(u_focal.x / tz, 0.0, 0.0,
                  0.0, u_focal.y / tz, 0.0,
                  u_focal.x * cam.x / (tz * tz), u_focal.y * cam.y / (tz * tz), 0.0);
    mat3 T = J * mat3(u_model_view);
    mat3 cov = T * sigma * transpose(T);
    // Low-pass: every splat covers at least about a pixel (antialiasing).
    float xx = cov[0][0] + 0.3;
    float xy = cov[0][1];
    float yy = cov[1][1] + 0.3;

    float mid = 0.5 * (xx + yy);
    float r = length(vec2(0.5 * (xx - yy), xy));
    float l1 = mid + r;
    float l2 = mid - r;
    if (l2 <= 0.0) { cull(); return; }
    vec2 dir = abs(xy) > 1e-7 ? normalize(vec2(xy, l1 - xx))
                              : (xx >= yy ? vec2(1.0, 0.0) : vec2(0.0, 1.0));
    vec2 major = min(sqrt(2.0 * l1), 2048.0) * dir;
    vec2 minor = min(sqrt(2.0 * l2), 2048.0) * vec2(dir.y, -dir.x);

    uint rgba = t0.w;
    v_color = vec4(float(rgba & 255u), float((rgba >> 8) & 255u),
                   float((rgba >> 16) & 255u), float(rgba >> 24)) / 255.0;
    v_pos = a_corner;
    vec2 center = clip.xy / clip.w;
    vec2 offset = (a_corner.x * major + a_corner.y * minor) * 2.0 / u_viewport;
    // The center's depth for the whole quad, kept inside the clip volume: nearer than
    // the near plane counts as nearest, beyond the far plane as farthest (still drawn).
    float depth = clamp(clip.z / clip.w, -1.0, 0.99999);
    gl_Position = vec4(center + offset, depth, 1.0);
}
"#;

const FS: &str = r#"#version 300 es
precision highp float;
in vec4 v_color;
in vec2 v_pos;
out vec4 o_color;
void main() {
    float power = -dot(v_pos, v_pos);
    if (power < -4.0) discard;
    float alpha = min(0.99, exp(power) * v_color.a);
    if (alpha < 1.0 / 255.0) discard;
    o_color = vec4(v_color.rgb * alpha, alpha); // premultiplied
}
"#;
