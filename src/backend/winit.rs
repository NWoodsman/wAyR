//! Nested backend: runs inside a host Wayland/X11 session in a winit window.

use std::time::Duration;

use anyhow::{Context, Result};
use smithay::{
    backend::{
        egl::EGLDevice,
        renderer::{
            ImportDma, damage::OutputDamageTracker, element::surface::WaylandSurfaceRenderElement,
            gles::GlesRenderer,
        },
        winit::{self, WinitEvent, WinitGraphicsBackend},
    },
    desktop::space::render_output,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{calloop::EventLoop, wayland_server::Display},
    utils::{Rectangle, Transform},
    wayland::dmabuf::DmabufFeedbackBuilder,
};

use super::Backend;
use crate::state::WayrState;

const CLEAR_COLOR: [f32; 4] = [0.08, 0.08, 0.1, 1.0];

pub struct WinitData {
    pub backend: WinitGraphicsBackend<GlesRenderer>,
    pub output: Output,
    pub damage_tracker: OutputDamageTracker,
}

pub fn init(
    event_loop: &mut EventLoop<WayrState>,
    display: Display<WayrState>,
) -> Result<WayrState> {
    let dh = display.handle();
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
        anyhow::bail!(
            "the winit backend runs nested and needs a host session (WAYLAND_DISPLAY or DISPLAY). \
             Over SSH, use scripts/dev-remote.sh"
        );
    }
    let (mut backend, winit_loop) =
        winit::init::<GlesRenderer>().map_err(|e| anyhow::anyhow!("winit init: {e}"))?;

    let mode = Mode {
        size: backend.window_size(),
        refresh: 60_000,
    };
    let output = Output::new(
        "winit".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "wAyR".into(),
            model: "winit".into(),
        },
    );
    let _global = output.create_global::<WayrState>(&dh);
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        None,
        Some((0, 0).into()),
    );
    output.set_preferred(mode);

    let damage_tracker = OutputDamageTracker::from_output(&output);

    // Build dmabuf feedback from the renderer's render node; fall back to a plain global.
    let formats = backend.renderer().dmabuf_formats();
    let render_node = EGLDevice::device_for_display(backend.renderer().egl_context().display())
        .ok()
        .and_then(|dev| dev.try_get_render_node().ok().flatten());

    let mut state = WayrState::new(
        event_loop,
        display,
        Backend::Winit(WinitData {
            backend,
            output: output.clone(),
            damage_tracker,
        }),
    )?;

    let dmabuf_global = match render_node
        .map(|node| DmabufFeedbackBuilder::new(node.dev_id(), formats.clone()).build())
    {
        Some(Ok(feedback)) => state
            .dmabuf_state
            .create_global_with_default_feedback::<WayrState>(&dh, &feedback),
        _ => {
            tracing::warn!("no render node for dmabuf feedback; using dmabuf v3");
            state.dmabuf_state.create_global::<WayrState>(&dh, formats)
        }
    };
    state.dmabuf_global = Some(dmabuf_global);

    state.space.map_output(&output, (0, 0));

    // Kick off the render loop; each frame requests the next one.
    let Backend::Winit(data) = &state.backend;
    data.backend.window().request_redraw();

    event_loop
        .handle()
        .insert_source(winit_loop, move |event, _, state| {
            handle_event(state, event)
        })
        .map_err(|e| anyhow::anyhow!("winit source: {e}"))
        .context("inserting winit event source")?;

    Ok(state)
}

fn handle_event(state: &mut WayrState, event: WinitEvent) {
    match event {
        WinitEvent::Resized { size, .. } => {
            let Backend::Winit(data) = &mut state.backend;
            let mode = Mode {
                size,
                refresh: 60_000,
            };
            data.output
                .change_current_state(Some(mode), None, None, None);
            data.output.set_preferred(mode);
            state.reconfigure_windows();
        }
        WinitEvent::Input(event) => state.process_input_event(event),
        WinitEvent::Redraw => render(state),
        WinitEvent::CloseRequested => state.loop_signal.stop(),
        WinitEvent::Focus(_) => {}
    }
}

fn render(state: &mut WayrState) {
    let time = state.elapsed_ms();
    let Backend::Winit(data) = &mut state.backend;

    let size = data.backend.window_size();
    let damage = Rectangle::from_size(size);

    let render_result = {
        let (renderer, mut framebuffer) = match data.backend.bind() {
            Ok(bound) => bound,
            Err(err) => {
                tracing::error!(?err, "failed to bind winit backbuffer");
                return;
            }
        };
        render_output::<_, WaylandSurfaceRenderElement<GlesRenderer>, _, _>(
            &data.output,
            renderer,
            &mut framebuffer,
            1.0,
            0,
            [&state.space],
            &[],
            &mut data.damage_tracker,
            CLEAR_COLOR,
        )
    };

    match render_result {
        Ok(_) => {
            if let Err(err) = data.backend.submit(Some(&[damage])) {
                tracing::warn!(?err, "submit failed");
            }
        }
        Err(err) => tracing::error!(?err, "render failed"),
    }

    // Frame callbacks for everything on this output (hidden-window throttling: M2).
    let output = data.output.clone();
    for window in state.space.elements() {
        window.send_frame(
            &output,
            Duration::from_millis(time as u64),
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    }

    data.backend.window().request_redraw();
}
