//! Our OpenGL ES 3 pipeline, running inside Smithay's GLES context (docs/PLAN.md §2.2).
//!
//! Smithay's framebuffers have no depth attachment, so the 3D scene renders into our own
//! FBO (color texture + depth renderbuffer) and is blitted into Smithay's target. All GL
//! state we touch is restored before returning, so Smithay can keep drawing (cursor, HUD).

mod panorama;
mod shaders;

use std::{collections::HashMap, num::NonZeroU32};

use anyhow::{Context as _, Result, anyhow};
use glam::Mat4;
use glow::HasContext;

pub use panorama::Panorama;

/// GL_OES_EGL_image_external (not in glow's constant set).
const TEXTURE_EXTERNAL_OES: u32 = 0x8D65;

/// One client texture to draw as a world-space quad.
pub struct PanelDraw {
    /// Smithay `GlesTexture::tex_id()`.
    pub tex_id: u32,
    pub y_inverted: bool,
    /// Ignore the texture's alpha (XRGB buffers carry garbage in the X byte).
    pub opaque: bool,
    /// Unit quad (centered, facing +Z) -> world.
    pub model: Mat4,
}

struct Programs {
    sky: glow::Program,
    panel: glow::Program,
    panel_external: Option<glow::Program>,
}

struct Target {
    fbo: glow::Framebuffer,
    color: glow::Texture,
    depth: glow::Renderbuffer,
    size: (i32, i32),
}

pub struct SceneRenderer {
    gl: glow::Context,
    programs: Programs,
    /// Unit quad, 4 vertices in [0,1]^2 as a triangle strip.
    quad_vao: glow::VertexArray,
    _quad_vbo: glow::Buffer,
    /// Attribute-less VAO for the full-screen triangle.
    empty_vao: glow::VertexArray,
    panorama: glow::Texture,
    target: Option<Target>,
    /// tex_id -> sampled as GL_TEXTURE_EXTERNAL_OES (Smithay doesn't expose this).
    external: HashMap<u32, bool>,
}

impl SceneRenderer {
    /// Must be called with Smithay's EGL context current (inside `with_context`).
    pub fn new(panorama: &Panorama) -> Result<Self> {
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                smithay::backend::egl::get_proc_address(name) as *const _
            })
        };
        unsafe {
            let version = gl.get_parameter_string(glow::VERSION);
            tracing::info!(%version, "scene renderer GL");

            let sky = link(&gl, shaders::SKY_VS, shaders::SKY_FS).context("sky shader")?;
            let panel =
                link(&gl, shaders::PANEL_VS, &shaders::panel_fs(false)).context("panel shader")?;
            let panel_external = if gl
                .supported_extensions()
                .contains("GL_OES_EGL_image_external_essl3")
            {
                match link(&gl, shaders::PANEL_VS, &shaders::panel_fs(true)) {
                    Ok(p) => Some(p),
                    Err(err) => {
                        tracing::warn!(?err, "external-texture panel shader failed");
                        None
                    }
                }
            } else {
                None
            };

            let quad_vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
            let quad_vbo = gl.create_buffer().map_err(|e| anyhow!(e))?;
            gl.bind_vertex_array(Some(quad_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad_vbo));
            let verts: [f32; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytemuck_f32(&verts), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            let empty_vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;

            let panorama_tex = upload_panorama(&gl, panorama)?;

            Ok(Self {
                gl,
                programs: Programs {
                    sky,
                    panel,
                    panel_external,
                },
                quad_vao,
                _quad_vbo: quad_vbo,
                empty_vao,
                panorama: panorama_tex,
                target: None,
                external: HashMap::new(),
            })
        }
    }

    /// Render the scene and blit it into the currently bound draw framebuffer
    /// (Smithay's target). Call inside `GlesFrame::with_context`.
    pub fn render(
        &mut self,
        size: (i32, i32),
        view: Mat4,
        view_rotation: Mat4,
        projection: Mat4,
        panels: &[PanelDraw],
    ) -> Result<()> {
        unsafe {
            let saved = SavedState::capture(&self.gl);
            let result = self.render_inner(size, view, view_rotation, projection, panels);
            saved.restore(&self.gl);
            result
        }
    }

    unsafe fn render_inner(
        &mut self,
        size: (i32, i32),
        view: Mat4,
        view_rotation: Mat4,
        projection: Mat4,
        panels: &[PanelDraw],
    ) -> Result<()> {
        let smithay_fbo = unsafe {
            self.gl
                .get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING)
        };
        let target_fbo = self.ensure_target(size)?;
        let gl = &self.gl;

        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target_fbo));
            gl.viewport(0, 0, size.0, size.1);
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.depth_mask(true);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);

            // Environment at infinity: rotation-only view, no depth.
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.programs.sky));
            let inv = (projection * view_rotation).inverse();
            set_mat4(gl, self.programs.sky, "u_inv_view_proj", &inv);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.panorama));
            set_i32(gl, self.programs.sky, "u_pano", 0);
            gl.bind_vertex_array(Some(self.empty_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);

            // Panels: depth-tested, premultiplied alpha.
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LESS);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.bind_vertex_array(Some(self.quad_vao));
        }

        // Far to near so translucent pixels blend over what's behind them.
        let view_proj = projection * view;
        let mut order: Vec<&PanelDraw> = panels.iter().collect();
        order.sort_by(|a, b| {
            let da = (view * a.model.w_axis).z;
            let db = (view * b.model.w_axis).z;
            da.total_cmp(&db)
        });
        for panel in order {
            let Some(tex) = NonZeroU32::new(panel.tex_id).map(glow::NativeTexture) else {
                continue;
            };
            let external = self.is_external(tex);
            let program = match (external, self.programs.panel_external) {
                (false, _) => self.programs.panel,
                (true, Some(p)) => p,
                (true, None) => continue,
            };
            let gl = &self.gl;
            unsafe {
                gl.use_program(Some(program));
                set_mat4(gl, program, "u_mvp", &(view_proj * panel.model));
                set_f32(
                    gl,
                    program,
                    "u_opaque",
                    if panel.opaque { 1.0 } else { 0.0 },
                );
                set_f32(
                    gl,
                    program,
                    "u_y_inverted",
                    if panel.y_inverted { 1.0 } else { 0.0 },
                );
                set_i32(gl, program, "u_tex", 0);
                gl.active_texture(glow::TEXTURE0);
                let target = if external {
                    TEXTURE_EXTERNAL_OES
                } else {
                    glow::TEXTURE_2D
                };
                gl.bind_texture(target, Some(tex));
                // Client textures have no mipmaps, and GL's default MIN_FILTER expects them
                // (incomplete texture -> samples black). Smithay only sets filters when it
                // draws a texture itself, so set them every time.
                gl.tex_parameter_i32(target, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(target, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(target, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
                gl.tex_parameter_i32(target, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                gl.bind_texture(target, None);
            }
        }

        // Into Smithay's target. GL's origin is bottom-left; Smithay's offscreen targets
        // store the top row first, so flip vertically.
        let gl = &self.gl;
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(target_fbo));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, smithay_fbo);
            gl.blit_framebuffer(
                0,
                0,
                size.0,
                size.1,
                0,
                size.1,
                size.0,
                0,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            let err = gl.get_error();
            if err != glow::NO_ERROR {
                return Err(anyhow!("GL error 0x{err:x} in scene pass"));
            }
        }
        Ok(())
    }

    fn ensure_target(&mut self, size: (i32, i32)) -> Result<glow::Framebuffer> {
        if let Some(t) = &self.target
            && t.size == size
        {
            return Ok(t.fbo);
        }
        let gl = &self.gl;
        unsafe {
            if let Some(old) = self.target.take() {
                gl.delete_framebuffer(old.fbo);
                gl.delete_texture(old.color);
                gl.delete_renderbuffer(old.depth);
            }
            let color = gl.create_texture().map_err(|e| anyhow!(e))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(color));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, size.0, size.1);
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
            gl.bind_texture(glow::TEXTURE_2D, None);

            let depth = gl.create_renderbuffer().map_err(|e| anyhow!(e))?;
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(depth));
            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::DEPTH_COMPONENT24, size.0, size.1);
            gl.bind_renderbuffer(glow::RENDERBUFFER, None);

            let fbo = gl.create_framebuffer().map_err(|e| anyhow!(e))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(color),
                0,
            );
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::DEPTH_ATTACHMENT,
                glow::RENDERBUFFER,
                Some(depth),
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                return Err(anyhow!("scene FBO incomplete: 0x{status:x}"));
            }
            tracing::debug!(?size, "scene target (re)created");
            self.target = Some(Target {
                fbo,
                color,
                depth,
                size,
            });
            Ok(fbo)
        }
    }

    /// Binding an external (OES) texture to GL_TEXTURE_2D raises INVALID_OPERATION.
    fn is_external(&mut self, tex: glow::Texture) -> bool {
        let gl = &self.gl;
        *self.external.entry(tex.0.get()).or_insert_with(|| unsafe {
            while gl.get_error() != glow::NO_ERROR {}
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            let external = gl.get_error() == glow::INVALID_OPERATION;
            gl.bind_texture(glow::TEXTURE_2D, None);
            external
        })
    }

    /// Forget cached per-texture info (texture names get reused after deletion).
    pub fn retain_textures(&mut self, live: impl Fn(u32) -> bool) {
        self.external.retain(|id, _| live(*id));
    }
}

/// GL state Smithay relies on, saved around our pass.
struct SavedState {
    draw_fbo: Option<glow::Framebuffer>,
    read_fbo: Option<glow::Framebuffer>,
    viewport: [i32; 4],
    program: Option<glow::Program>,
    vao: Option<glow::VertexArray>,
    active_texture: u32,
    blend: bool,
    depth_test: bool,
    scissor: bool,
}

impl SavedState {
    unsafe fn capture(gl: &glow::Context) -> Self {
        unsafe {
            let mut viewport = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            Self {
                draw_fbo: gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING),
                read_fbo: gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING),
                viewport,
                program: gl.get_parameter_program(glow::CURRENT_PROGRAM),
                vao: gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING),
                active_texture: gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32,
                blend: gl.is_enabled(glow::BLEND),
                depth_test: gl.is_enabled(glow::DEPTH_TEST),
                scissor: gl.is_enabled(glow::SCISSOR_TEST),
            }
        }
    }

    unsafe fn restore(&self, gl: &glow::Context) {
        unsafe {
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, self.draw_fbo);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, self.read_fbo);
            let [x, y, w, h] = self.viewport;
            gl.viewport(x, y, w, h);
            gl.use_program(self.program);
            gl.bind_vertex_array(self.vao);
            gl.active_texture(self.active_texture);
            set_enabled(gl, glow::BLEND, self.blend);
            set_enabled(gl, glow::DEPTH_TEST, self.depth_test);
            set_enabled(gl, glow::SCISSOR_TEST, self.scissor);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.depth_mask(true);
        }
    }
}

unsafe fn set_enabled(gl: &glow::Context, cap: u32, on: bool) {
    unsafe { if on { gl.enable(cap) } else { gl.disable(cap) } }
}

unsafe fn link(gl: &glow::Context, vs: &str, fs: &str) -> Result<glow::Program> {
    unsafe {
        let program = gl.create_program().map_err(|e| anyhow!(e))?;
        let mut shaders = Vec::new();
        for (kind, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
            let shader = gl.create_shader(kind).map_err(|e| anyhow!(e))?;
            gl.shader_source(shader, src);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(anyhow!("compile: {}", gl.get_shader_info_log(shader)));
            }
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(anyhow!("link: {}", gl.get_program_info_log(program)));
        }
        for s in shaders {
            gl.detach_shader(program, s);
            gl.delete_shader(s);
        }
        Ok(program)
    }
}

unsafe fn upload_panorama(gl: &glow::Context, pano: &Panorama) -> Result<glow::Texture> {
    unsafe {
        let tex = gl.create_texture().map_err(|e| anyhow!(e))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            pano.width as i32,
            pano.height as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(&pano.rgba)),
        );
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        // No mipmaps: an equirect seam (u wraps 1 -> 0) would pick a tiny mip there.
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
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::REPEAT as i32);
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.bind_texture(glow::TEXTURE_2D, None);
        Ok(tex)
    }
}

unsafe fn set_mat4(gl: &glow::Context, program: glow::Program, name: &str, m: &Mat4) {
    unsafe {
        let loc = gl.get_uniform_location(program, name);
        gl.uniform_matrix_4_f32_slice(loc.as_ref(), false, &m.to_cols_array());
    }
}

unsafe fn set_f32(gl: &glow::Context, program: glow::Program, name: &str, v: f32) {
    unsafe {
        let loc = gl.get_uniform_location(program, name);
        gl.uniform_1_f32(loc.as_ref(), v);
    }
}

unsafe fn set_i32(gl: &glow::Context, program: glow::Program, name: &str, v: i32) {
    unsafe {
        let loc = gl.get_uniform_location(program, name);
        gl.uniform_1_i32(loc.as_ref(), v);
    }
}

fn bytemuck_f32(v: &[f32]) -> &[u8] {
    // SAFETY: f32 has no padding and any byte pattern is a valid u8.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), std::mem::size_of_val(v)) }
}
