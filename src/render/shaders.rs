//! GLSL ES 3.00 shaders for the scene pass.

/// Overlay geometry already in NDC (outlines, reticle).
///
/// `a_edge` antialiases strokes: (distance across the stroke from its center line,
/// distance along it from its midpoint, half width, half length), all in pixels. Plain
/// overlays leave the attribute array off, and its constant makes coverage 1.
pub const OVERLAY_VS: &str = r#"#version 300 es
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec4 a_edge;
out vec4 v_edge;
void main() {
    v_edge = a_edge;
    gl_Position = vec4(a_pos, 1.0);
}
"#;

pub const OVERLAY_FS: &str = r#"#version 300 es
precision highp float;
uniform vec4 u_color;
in vec4 v_edge;
out vec4 o_color;
void main() {
    // Box-filtered coverage of a pixel against the stroke's two pairs of edges.
    vec2 cov = clamp(v_edge.zw + 0.5 - abs(v_edge.xy), 0.0, 1.0);
    o_color = u_color * (cov.x * cov.y); // premultiplied
}
"#;

/// Full-screen triangle; passes NDC to the fragment stage.
pub const SKY_VS: &str = r#"#version 300 es
out vec2 v_ndc;
void main() {
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    v_ndc = p * 2.0 - 1.0;
    gl_Position = vec4(v_ndc, 0.0, 1.0);
}
"#;

/// Equirectangular environment: rebuild the view ray from inverse(proj * view_rotation).
/// u = 0.5 is straight ahead (-Z), increasing to the right (+X); v = 0 is the zenith.
pub const SKY_FS: &str = r#"#version 300 es
precision highp float;
in vec2 v_ndc;
uniform mat4 u_inv_view_proj;
uniform sampler2D u_pano;
out vec4 o_color;
const float PI = 3.14159265358979;
void main() {
    vec4 p = u_inv_view_proj * vec4(v_ndc, 1.0, 1.0);
    vec3 dir = normalize(p.xyz / p.w);
    float lon = atan(dir.x, -dir.z);
    float lat = asin(clamp(dir.y, -1.0, 1.0));
    vec2 uv = vec2(lon / (2.0 * PI) + 0.5, 0.5 - lat / PI);
    o_color = vec4(texture(u_pano, uv).rgb, 1.0);
}
"#;

/// Unit quad in [0,1]^2 -> centered quad, scaled/placed by u_mvp.
/// Texture row 0 is the top of the surface, so v = 1 - y (flipped again if y-inverted).
pub const PANEL_VS: &str = r#"#version 300 es
layout(location = 0) in vec2 a_pos;
uniform mat4 u_mvp;
uniform float u_y_inverted;
out vec2 v_uv;
void main() {
    float v = 1.0 - a_pos.y;
    v_uv = vec2(a_pos.x, mix(v, 1.0 - v, u_y_inverted));
    gl_Position = u_mvp * vec4(a_pos - 0.5, 0.0, 1.0);
}
"#;

/// Soft drop shadow over the unit quad: dark in the middle, fading out at the edges.
pub const SHADOW_FS: &str = r#"#version 300 es
precision mediump float;
in vec2 v_uv;
out vec4 o_color;
void main() {
    vec2 d = min(v_uv, 1.0 - v_uv);
    float edge = smoothstep(0.0, 0.12, min(d.x, d.y));
    o_color = vec4(0.0, 0.0, 0.0, 0.35 * edge);
}
"#;

/// Premultiplied output. `external` samples GL_TEXTURE_EXTERNAL_OES (some dmabufs).
pub fn panel_fs(external: bool) -> String {
    let (ext, sampler) = if external {
        (
            "#extension GL_OES_EGL_image_external_essl3 : require\n",
            "samplerExternalOES",
        )
    } else {
        ("", "sampler2D")
    };
    format!(
        r#"#version 300 es
{ext}precision mediump float;
in vec2 v_uv;
uniform {sampler} u_tex;
uniform float u_opaque;
out vec4 o_color;
void main() {{
    vec4 c = texture(u_tex, v_uv);
    o_color = mix(c, vec4(c.rgb, 1.0), u_opaque);
}}
"#
    )
}
