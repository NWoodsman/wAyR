//! Frame building shared by the backends: the 3D scene's inputs and panel textures, the
//! 2D/HUD element list (cursor, layers, the 2D window), and frame callbacks.

// ObjectId's interior mutability (alive flag) isn't part of Hash/Eq.
#![allow(clippy::mutable_key_type)]

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use anyhow::Result;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, Frame as _, Offscreen, Renderer as _, Texture as _,
            element::{
                AsRenderElements, Kind,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            },
            gles::{GlesRenderer, GlesTexture},
            sync::SyncPoint,
            utils::{draw_render_elements, import_surface_tree},
        },
    },
    desktop::{Space, Window, layer_map_for_output},
    output::Output,
    reexports::wayland_server::{
        Resource as _, backend::ObjectId, protocol::wl_surface::WlSurface,
    },
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::shell::wlr_layer::Layer as WlrLayer,
};

use crate::{
    cursor::{Cursor, CursorRenderElement},
    render::{Outline, PanelDraw, SceneRenderer, ShadowDraw},
    scene::{self, InputMode, PanelGeom, ViewMode},
    state::{PopupGeom, WayrState},
};

/// Composited panel/popup textures, per root surface.
pub type TextureCache = HashMap<ObjectId, GlesTexture>;

/// The 2D-composited layer on top of (3D) or instead of (2D) the scene: cursor, layer
/// surfaces and windows, front to back.
///
/// - 3D: the cursor (when free) and the HUD layers (overlay, top, bottom; Waybar defaults
///   to the bottom layer). The background layer would cover the scene.
/// - 2D: the cursor, overlay and top layers, the shown window (or every window with
///   `--view 2d`), then the bottom and background layers.
///
/// Also returns how many leading elements are the cursor (screencopy may leave it out).
#[allow(clippy::too_many_arguments)]
pub fn overlay_elements(
    renderer: &mut GlesRenderer,
    output: &Output,
    cursor: &mut Cursor,
    space: &Space<Window>,
    desktop_window: Option<&Window>,
    fullscreen: Option<&Window>,
    pointer_pos: Point<f64, Logical>,
    inputs: Option<&SceneInputs>,
    lock: &crate::handlers::session_lock::LockState,
) -> (Vec<CursorRenderElement<GlesRenderer>>, usize) {
    // 2D: cursor at the pointer. 3D: at the host pointer when it's free (unlocked or
    // Insert); hidden behind the reticle while locked.
    let scale = output.current_scale().fractional_scale();
    let cursor_at = match inputs {
        None => Some(pointer_pos),
        Some(i) => i.cursor_at,
    };
    let mut elements = match cursor_at {
        Some(pos) => cursor.render_elements(renderer, pos, scale),
        None => Vec::new(),
    };
    let cursor_count = elements.len();
    // Locked: the lock surface alone (black until the locker draws).
    if lock.is_locked() {
        if let Some(surface) = lock.surface() {
            elements.extend(render_elements_from_surface_tree(
                renderer,
                surface.wl_surface(),
                Point::<i32, Physical>::default(),
                Scale::from(scale),
                1.0,
                Kind::Unspecified,
            ));
        }
        return (elements, cursor_count);
    }
    if inputs.is_some() {
        elements.extend(layer_elements(
            renderer,
            output,
            &[WlrLayer::Overlay, WlrLayer::Top, WlrLayer::Bottom],
        ));
        return (elements, cursor_count);
    }
    // Fullscreen: no HUD (only the overlay layer stays above the window).
    let fullscreen = fullscreen.is_some() && fullscreen == desktop_window;
    let upper: &[WlrLayer] = if fullscreen {
        &[WlrLayer::Overlay]
    } else {
        &[WlrLayer::Overlay, WlrLayer::Top]
    };
    elements.extend(layer_elements(renderer, output, upper));
    // Only the shown window: every window shares the same position in the Space.
    let windows: Vec<&Window> = match desktop_window {
        Some(w) => vec![w],
        None => space.elements().rev().collect(),
    };
    for window in windows {
        let location = space.element_location(window).unwrap_or_default() - window.geometry().loc;
        elements.extend(AsRenderElements::<GlesRenderer>::render_elements::<
            CursorRenderElement<GlesRenderer>,
        >(
            window,
            renderer,
            location.to_physical_precise_round(scale),
            Scale::from(scale),
            1.0,
        ));
    }
    if !fullscreen {
        elements.extend(layer_elements(
            renderer,
            output,
            &[WlrLayer::Bottom, WlrLayer::Background],
        ));
    }
    (elements, cursor_count)
}

/// Everything the 3D pass needs from `WayrState` (camera excluded).
pub struct SceneInputs {
    pub geoms: Vec<(Window, PanelGeom)>,
    /// Popups of all panels, floating in front of them, and whether they're clear.
    pub popups: Vec<(PopupGeom, bool)>,
    /// The popups' shadows.
    pub shadows: Vec<ShadowDraw>,
    /// The panel splats never hide: the focused one in Insert mode.
    pub clear: Option<Window>,
    /// Splats may hide panels (`[environment.splat] occlude_panels`).
    pub occlude: bool,
    pub outlines: Vec<Outline>,
    pub reticle: bool,
    /// The hot corner's size in output pixels, while it's lit.
    pub hot_corner: Option<f32>,
    /// Where to draw the pointer cursor, if visible.
    pub cursor_at: Option<Point<f64, Logical>>,
    /// Draw the panorama.
    pub sky: bool,
    pub splat: Option<crate::splat::SplatDraw>,
}

impl SceneInputs {
    pub fn gather(state: &WayrState) -> Self {
        // Hidden panels are culled: no compositing, drawing, or aiming.
        let mut geoms = state.panel_geometry();
        geoms.retain(|(w, _)| !state.hidden.contains(w));
        let navigate = state.input_mode == InputMode::Navigate;
        let locked = navigate && state.pointer_locked;

        let mut outlines = Vec::new();
        let outline = |window: &Window, color| {
            geoms
                .iter()
                .find(|(w, _)| w == window)
                .map(|(_, g)| Outline {
                    corners: g.corners(),
                    color,
                    width_px: state.config.file.colors.border_width_px,
                })
        };
        if let Some(focused) = &state.focused {
            let color = if navigate {
                state.config.focus
            } else {
                state.config.insert
            };
            outlines.extend(outline(focused, color));
        }
        if locked
            && let Some(aimed) = state.aimed_panel(&geoms)
            && Some(&aimed) != state.focused.as_ref()
        {
            outlines.extend(outline(&aimed, state.config.aim));
        }

        tracing::trace!(
            panels = geoms.len(),
            outlines = outlines.len(),
            focused = state.focused.is_some(),
            "scene inputs"
        );
        let mut popups = Vec::new();
        let mut shadows = Vec::new();
        let clear = (state.input_mode == InputMode::Insert)
            .then(|| state.focused.clone())
            .flatten();
        for (window, panel) in &geoms {
            let is_clear = clear.as_ref() == Some(window);
            for popup in state.popup_geometry(window, panel) {
                let pad = scene::SHADOW_PAD_PX;
                let (ox, oy) = scene::SHADOW_OFFSET_PX;
                let (x, y) = (popup.geom.origin_px.0 as f32, popup.geom.origin_px.1 as f32);
                let (w, h) = (popup.geom.size_px.0 as f32, popup.geom.size_px.1 as f32);
                let size = (w + 2.0 * pad, h + 2.0 * pad);
                let pose = panel.sub_pose((x - pad + ox, y - pad + oy), size, scene::SHADOW_LIFT_M);
                let ppm = panel.ppm();
                shadows.push(ShadowDraw {
                    model: pose.model((size.0 / ppm, size.1 / ppm)),
                    clear: is_clear,
                });
                popups.push((popup, is_clear));
            }
        }
        let splat_config = state.config.splat();
        let splat = state
            .splats
            .frame(state.camera.position, splat_config.model());
        Self {
            sky: splat.is_none() || splat_config.backdrop,
            splat,
            clear,
            occlude: splat_config.occlude_panels,
            geoms,
            popups,
            shadows,
            outlines,
            reticle: locked,
            hot_corner: (state.input_mode == InputMode::Insert && state.in_hot_corner())
                .then_some(crate::input::HOT_CORNER_PX as f32 * state.config.output_scale as f32),
            cursor_at: (!locked).then_some(state.screen_pointer),
        }
    }
}

/// Composite every panel (toplevel + subsurfaces) and every popup tree into textures and
/// pair them with their placement. Textures are cached per surface and get mipmaps.
/// `scale` is the output scale: clients draw at it, so textures are that much denser.
pub fn build_quads(
    renderer: &mut GlesRenderer,
    scene: &SceneRenderer,
    cache: &mut TextureCache,
    inputs: &SceneInputs,
    scale: f64,
) -> (Vec<PanelDraw>, Vec<PanelDraw>) {
    let mut used = HashSet::new();
    let mut quad = |renderer: &mut GlesRenderer,
                    cache: &mut TextureCache,
                    surface: &WlSurface,
                    surface_origin: Point<i32, Logical>,
                    geom: &PanelGeom,
                    clear: bool| {
        let bbox = Rectangle::new(geom.origin_px.into(), geom.size_px.into());
        let tex = composite_tree(
            renderer,
            cache,
            &mut used,
            surface,
            surface_origin,
            bbox,
            scale,
        )?;
        let _ = renderer.with_context(|_| scene.generate_mipmaps(tex.tex_id()));
        Some(PanelDraw {
            tex_id: tex.tex_id(),
            y_inverted: tex.is_y_inverted(),
            opaque: false,
            model: geom.model(),
            mipmapped: true,
            clear,
        })
    };

    let panels = inputs
        .geoms
        .iter()
        .filter_map(|(window, geom)| {
            let surface = window.toplevel()?.wl_surface().clone();
            let clear = inputs.clear.as_ref() == Some(window);
            quad(renderer, cache, &surface, (0, 0).into(), geom, clear)
        })
        .collect();
    let popups = inputs
        .popups
        .iter()
        .filter_map(|(p, clear)| {
            quad(
                renderer,
                cache,
                p.popup.wl_surface(),
                p.surface_origin,
                &p.geom,
                *clear,
            )
        })
        .collect();
    cache.retain(|id, _| used.contains(id));
    (panels, popups)
}

/// Render one surface tree (no popups) into a cached texture covering `bbox`
/// (window-local), with the tree's root surface at `surface_origin`, at `scale` texels per
/// logical pixel.
fn composite_tree(
    renderer: &mut GlesRenderer,
    cache: &mut TextureCache,
    used: &mut HashSet<ObjectId>,
    surface: &WlSurface,
    surface_origin: Point<i32, Logical>,
    bbox: Rectangle<i32, Logical>,
    scale: f64,
) -> Option<GlesTexture> {
    let key = surface.id();
    used.insert(key.clone());
    let size: Size<i32, Physical> = bbox.size.to_f64().to_physical(scale).to_i32_round();
    let buffer_size: Size<i32, Buffer> = (size.w, size.h).into();
    let mut tex = match cache.get(&key) {
        Some(t) if t.size() == buffer_size => t.clone(),
        _ => {
            let t: GlesTexture =
                Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, buffer_size)
                    .map_err(|err| tracing::warn!(?err, "failed to allocate panel texture"))
                    .ok()?;
            cache.insert(key, t.clone());
            t
        }
    };

    if let Err(err) = import_surface_tree(renderer, surface) {
        tracing::warn!(?err, "failed to import client buffer");
    }
    let location = (surface_origin - bbox.loc)
        .to_f64()
        .to_physical(scale)
        .to_i32_round();
    let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(
            renderer,
            surface,
            location,
            scale,
            1.0,
            Kind::Unspecified,
        );

    let full = Rectangle::from_size(size);
    let result = (|| -> Result<SyncPoint> {
        let mut target = renderer.bind(&mut tex)?;
        let mut frame = renderer.render(&mut target, size, Transform::Normal)?;
        frame.clear(Color32F::new(0.0, 0.0, 0.0, 0.0), &[full])?;
        draw_render_elements(&mut frame, scale, &elements, &[full])?;
        Ok(frame.finish()?)
    })();
    match result {
        Ok(sync) => {
            let _ = sync.wait();
            Some(tex)
        }
        Err(err) => {
            tracing::warn!(?err, "failed to composite surface tree");
            None
        }
    }
}

/// Render elements for the given layers of `output`, front to back.
pub fn layer_elements(
    renderer: &mut GlesRenderer,
    output: &Output,
    layers: &[WlrLayer],
) -> Vec<CursorRenderElement<GlesRenderer>> {
    let map = layer_map_for_output(output);
    let scale = output.current_scale().fractional_scale();
    let mut elements = Vec::new();
    for &layer in layers {
        for surface in map.layers_on(layer).rev() {
            let Some(geo) = map.layer_geometry(surface) else {
                continue;
            };
            elements.extend(AsRenderElements::<GlesRenderer>::render_elements::<
                CursorRenderElement<GlesRenderer>,
            >(
                surface,
                renderer,
                geo.loc.to_physical_precise_round(scale),
                Scale::from(scale),
                1.0,
            ));
        }
    }
    elements
}

/// Frame callbacks for everything shown on `output` (hidden panels: watchdog only).
pub fn send_frame_callbacks(state: &mut WayrState, output: &Output, time: u32) {
    let watchdog = state.watchdog_due(time);
    let output = output.clone();
    let time = Duration::from_millis(time as u64);
    if state.lock.is_locked() {
        // Only the locker draws; the session's clients wait until unlock.
        if let Some(surface) = state.lock.surface() {
            smithay::desktop::utils::send_frames_surface_tree(
                surface.wl_surface(),
                &output,
                time,
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
        state.cursor.send_frames(&output, time);
        return;
    }
    for window in state.space.elements() {
        if !watchdog && state.hidden.contains(window) {
            continue;
        }
        window.send_frame(&output, time, Some(Duration::ZERO), |_, _| {
            Some(output.clone())
        });
    }
    // Layers: everything in 2D; in 3D everything but the background is shown.
    let space3d = state.view == ViewMode::Space3D;
    for layer in layer_map_for_output(&output).layers() {
        if space3d && layer.layer() == WlrLayer::Background {
            continue;
        }
        layer.send_frame(&output, time, Some(Duration::ZERO), |_, _| {
            Some(output.clone())
        });
    }
    state.cursor.send_frames(&output, time);
}
