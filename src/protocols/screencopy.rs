//! wlr-screencopy-unstable-v1 (v3): output capture for grim, wf-recorder, OBS (wlrobs)
//! and xdg-desktop-portal-wlr. Clients get `wl_shm` XRGB8888 or a `linux_dmabuf`
//! XRGB8888 buffer of the output's physical size (or of the requested region); the copy
//! itself is `capture.rs`. `copy_with_damage` waits for a frame that changed, as the
//! protocol asks; damage is reported as the whole region.

use std::sync::atomic::{AtomicBool, Ordering};

use smithay::{
    backend::allocator::Fourcc,
    output::Output,
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
            zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            protocol::wl_shm,
        },
    },
    utils::{Physical, Rectangle, Size},
};

use super::capture::{Pending, Reply, Source, buffer_size};
use crate::state::WayrState;

const VERSION: u32 = 3;

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<WayrState, ZwlrScreencopyManagerV1, _>(VERSION, ());
}

/// User data of a frame object.
pub struct FrameData {
    region: Option<Rectangle<i32, Physical>>,
    overlay_cursor: bool,
    used: AtomicBool,
}

/// An output's physical size and its logical → physical scale.
pub fn output_geometry(output: &Output) -> Option<(Size<i32, Physical>, f64)> {
    let mode = output.current_mode()?;
    Some((mode.size, output.current_scale().fractional_scale()))
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for WayrState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::state::client_is_trusted(&client)
    }

    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for WayrState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_screencopy_manager_v1::Request;
        let (frame, overlay_cursor, output, logical) = match request {
            Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor, output, None),
            Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => (
                frame,
                overlay_cursor,
                output,
                Some(Rectangle::<i32, smithay::utils::Logical>::new(
                    (x, y).into(),
                    (width, height).into(),
                )),
            ),
            Request::Destroy => return,
            _ => return,
        };
        // One output: whichever wl_output the client names, it's ours.
        let geometry = Output::from_resource(&output)
            .or_else(|| state.space.outputs().next().cloned())
            .and_then(|o| output_geometry(&o));
        let region = geometry.and_then(|(size, scale)| {
            let full = Rectangle::from_size(size);
            match logical {
                None => Some(full),
                Some(r) => {
                    // Regions are in output-local logical coordinates.
                    let r = r.to_f64().to_physical(scale).to_i32_round();
                    r.intersection(full)
                        .filter(|r| r.size.w > 0 && r.size.h > 0)
                }
            }
        });
        let frame = data_init.init(
            frame,
            FrameData {
                region,
                overlay_cursor: overlay_cursor != 0,
                used: AtomicBool::new(false),
            },
        );
        let Some(region) = region else {
            frame.failed();
            return;
        };
        let (w, h) = (region.size.w as u32, region.size.h as u32);
        frame.buffer(wl_shm::Format::Xrgb8888, w, h, w * 4);
        if frame.version() >= 3 {
            frame.linux_dmabuf(Fourcc::Xrgb8888 as u32, w, h);
            frame.buffer_done();
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, FrameData> for WayrState {
    fn request(
        state: &mut Self,
        client: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &FrameData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_screencopy_frame_v1::{Error, Request};
        let (buffer, with_damage) = match request {
            Request::Copy { buffer } => (buffer, false),
            Request::CopyWithDamage { buffer } => (buffer, true),
            Request::Destroy => {
                state.capture.forget(frame);
                return;
            }
            _ => return,
        };
        let Some(region) = data.region else {
            frame.failed();
            return;
        };
        if data.used.swap(true, Ordering::Relaxed) {
            frame.post_error(Error::AlreadyUsed, "frame already used");
            return;
        }
        if buffer_size(&buffer) != Some(region.size) {
            frame.post_error(
                Error::InvalidBuffer,
                "buffer doesn't match the advertised one",
            );
            return;
        }
        // A client's first copy_with_damage counts as fully damaged.
        let wait_for_damage = with_damage && !state.capture.damage_seen.insert(client.id());
        state.capture.push(Pending {
            buffer,
            source: Source::Output {
                region,
                cursor: data.overlay_cursor,
            },
            wait_for_damage,
            reply: Reply::Wlr {
                frame: frame.clone(),
                with_damage,
            },
        });
        if !wait_for_damage {
            // Serve it with the next frame, even if nothing moves.
            state.scene_dirty = true;
        }
    }
}
