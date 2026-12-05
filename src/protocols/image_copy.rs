//! ext-image-copy-capture-v1 with ext-image-capture-source-v1 (output and toplevel
//! sources) and ext-foreign-toplevel-list-v1, which names the toplevels: window capture
//! (`grim -T`, xdg-desktop-portal-wlr's window sharing, OBS) next to output capture.
//!
//! A session advertises XRGB8888 in shm and as a LINEAR dmabuf on our render node, at
//! the source's size (an output's mode, or a window's size × the output scale). When a
//! window resizes, its sessions get the new constraints and a frame in flight fails with
//! `buffer_constraints`. A session's first frame is served at once; later ones wait for
//! a frame that changed. A window's sessions stop when it closes. The copy itself is
//! `capture.rs`.
//!
//! Cursor sessions (`create_pointer_cursor_session`) are accepted, but their capture
//! session stops at once: wAyR has no separate cursor image to offer yet.

// Window hashes by pointer identity, so its interior mutability is harmless as a key.
#![allow(clippy::mutable_key_type)]

use std::{collections::HashMap, sync::Mutex};

use smithay::{
    backend::allocator::{Fourcc, Modifier},
    desktop::Window,
    output::Output,
    reexports::{
        wayland_protocols::ext::{
            foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
            image_capture_source::v1::server::{
                ext_foreign_toplevel_image_capture_source_manager_v1::{
                    self, ExtForeignToplevelImageCaptureSourceManagerV1,
                },
                ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
                ext_output_image_capture_source_manager_v1::{
                    self, ExtOutputImageCaptureSourceManagerV1,
                },
            },
            image_copy_capture::v1::server::{
                ext_image_copy_capture_cursor_session_v1::{
                    self, ExtImageCopyCaptureCursorSessionV1,
                },
                ext_image_copy_capture_frame_v1::{
                    self, ExtImageCopyCaptureFrameV1, FailureReason,
                },
                ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
                ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            protocol::{wl_buffer::WlBuffer, wl_shm},
        },
    },
    utils::{Physical, Rectangle, Size},
    wayland::{
        compositor::with_states,
        foreign_toplevel_list::{
            ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
        },
        shell::xdg::XdgToplevelSurfaceData,
    },
};

use super::capture::{Pending, Reply, Source, buffer_size, toplevel_size};
use crate::state::WayrState;

pub struct ImageCopyState {
    toplevel_list: ForeignToplevelListState,
    /// ext-foreign-toplevel-list handle of each window (and the title/app id sent).
    handles: HashMap<Window, (ForeignToplevelHandle, String, String)>,
    /// Live capture sessions (to stop them, update their constraints, and keep their
    /// windows unthrottled).
    sessions: Vec<ExtImageCopyCaptureSessionV1>,
}

impl ImageCopyState {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<WayrState, ExtOutputImageCaptureSourceManagerV1, _>(1, ());
        dh.create_global::<WayrState, ExtForeignToplevelImageCaptureSourceManagerV1, _>(1, ());
        dh.create_global::<WayrState, ExtImageCopyCaptureManagerV1, _>(1, ());
        Self {
            toplevel_list: ForeignToplevelListState::new_with_filter::<WayrState>(
                dh,
                crate::state::client_is_trusted,
            ),
            handles: HashMap::new(),
            sessions: Vec::new(),
        }
    }

    /// Windows that a live session captures (they keep getting frame callbacks).
    pub fn captured_windows(&self) -> Vec<Window> {
        self.sessions
            .iter()
            .filter_map(|s| match &session_info(s)?.lock().unwrap().source {
                Some(SessionSource::Toplevel(w)) => Some(w.clone()),
                _ => None,
            })
            .collect()
    }
}

/// What a capture source or session captures.
#[derive(Clone)]
enum SessionSource {
    Output(Output),
    Toplevel(Window),
}

/// User data of an `ext_image_capture_source_v1`: none if the output or toplevel was
/// already gone.
pub struct SourceData(Option<SessionSource>);

/// User data of a capture session.
pub struct SessionData(Mutex<SessionInfo>);

struct SessionInfo {
    /// None for a cursor session's capture session (stopped at once).
    source: Option<SessionSource>,
    paint_cursors: bool,
    /// The size last advertised.
    size: Option<Size<i32, Physical>>,
    /// A frame was delivered; later frames wait for damage.
    delivered: bool,
    stopped: bool,
}

/// User data of a frame.
pub struct FrameData {
    session: ExtImageCopyCaptureSessionV1,
    state: Mutex<FrameState>,
}

#[derive(Default)]
struct FrameState {
    buffer: Option<WlBuffer>,
    captured: bool,
}

fn session_info(session: &ExtImageCopyCaptureSessionV1) -> Option<&Mutex<SessionInfo>> {
    session.data::<SessionData>().map(|d| &d.0)
}

/// A frame of this session was delivered: the next ones wait for damage.
pub fn delivered(session: &ExtImageCopyCaptureSessionV1) {
    if let Some(info) = session_info(session) {
        info.lock().unwrap().delivered = true;
    }
}

/// A window's title and app id.
pub fn toplevel_strings(window: &Window) -> (String, String) {
    window
        .toplevel()
        .map(|t| {
            with_states(t.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .map(|d| {
                        let d = d.lock().unwrap();
                        (
                            d.title.clone().unwrap_or_default(),
                            d.app_id.clone().unwrap_or_default(),
                        )
                    })
                    .unwrap_or_default()
            })
        })
        .unwrap_or_default()
}

impl WayrState {
    /// Per event-loop iteration: keep the toplevel list current, stop sessions whose
    /// window closed, and send new constraints to sessions whose source resized.
    pub fn refresh_image_copy(&mut self) {
        // ext-foreign-toplevel-list.
        let panels = self.panels.clone();
        let ic = &mut self.image_copy;
        for window in &panels {
            let (title, app_id) = toplevel_strings(window);
            match ic.handles.get_mut(window) {
                None => {
                    let handle = ic.toplevel_list.new_toplevel::<WayrState>(&title, &app_id);
                    ic.handles.insert(window.clone(), (handle, title, app_id));
                }
                Some((handle, t, a)) if *t != title || *a != app_id => {
                    if *t != title {
                        handle.send_title(&title);
                    }
                    if *a != app_id {
                        handle.send_app_id(&app_id);
                    }
                    handle.send_done();
                    *t = title;
                    *a = app_id;
                }
                Some(_) => {}
            }
        }
        let gone: Vec<Window> = ic
            .handles
            .keys()
            .filter(|w| !panels.contains(w))
            .cloned()
            .collect();
        for window in gone {
            if let Some((handle, ..)) = ic.handles.remove(&window) {
                handle.send_closed();
                ic.toplevel_list.remove_toplevel(&handle);
            }
        }

        // Sessions.
        let scale = self
            .space
            .outputs()
            .next()
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or(1.0);
        let dev = self.backend.render_dev();
        self.image_copy.sessions.retain(|s| s.is_alive());
        for session in self.image_copy.sessions.clone() {
            let Some(info) = session_info(&session) else {
                continue;
            };
            let mut info = info.lock().unwrap();
            if info.stopped {
                continue;
            }
            let size = match &info.source {
                Some(SessionSource::Toplevel(w)) if panels.contains(w) => {
                    Some(toplevel_size(w, scale))
                }
                Some(SessionSource::Output(o)) => {
                    super::screencopy::output_geometry(o).map(|g| g.0)
                }
                _ => None,
            };
            match size {
                None => {
                    info.stopped = true;
                    session.stopped();
                }
                Some(size) if info.size != Some(size) => {
                    info.size = Some(size);
                    send_constraints(&session, size, dev);
                }
                Some(_) => {}
            }
        }
    }
}

fn send_constraints(session: &ExtImageCopyCaptureSessionV1, size: Size<i32, Physical>, dev: u64) {
    session.buffer_size(size.w as u32, size.h as u32);
    session.shm_format(wl_shm::Format::Xrgb8888);
    session.dmabuf_device(dev.to_ne_bytes().to_vec());
    let linear: u64 = Modifier::Linear.into();
    session.dmabuf_format(Fourcc::Xrgb8888 as u32, linear.to_ne_bytes().to_vec());
    session.done();
}

// --- ext-foreign-toplevel-list -------------------------------------------------------

impl ForeignToplevelListHandler for WayrState {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.image_copy.toplevel_list
    }
}
smithay::delegate_foreign_toplevel_list!(WayrState);

// --- Source managers ------------------------------------------------------------------

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()> for WayrState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::state::client_is_trusted(&client)
    }

    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for WayrState {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_output_image_capture_source_manager_v1::Request::CreateSource {
            source,
            output,
        } = request
        {
            // One output: whichever wl_output the client names, it's ours.
            let output =
                Output::from_resource(&output).or_else(|| state.space.outputs().next().cloned());
            data_init.init(source, SourceData(output.map(SessionSource::Output)));
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for WayrState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::state::client_is_trusted(&client)
    }

    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for WayrState {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let window = window_for_handle(state, &toplevel_handle);
            data_init.init(source, SourceData(window.map(SessionSource::Toplevel)));
        }
    }
}

fn window_for_handle(state: &WayrState, resource: &ExtForeignToplevelHandleV1) -> Option<Window> {
    let handle = ForeignToplevelHandle::from_resource(resource)?;
    state
        .image_copy
        .handles
        .iter()
        .find(|(_, (h, ..))| h.identifier() == handle.identifier())
        .map(|(w, _)| w.clone())
}

impl Dispatch<ExtImageCaptureSourceV1, SourceData> for WayrState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ExtImageCaptureSourceV1,
        _: ext_image_capture_source_v1::Request,
        _: &SourceData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

// --- Capture manager and sessions -----------------------------------------------------

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, ()> for WayrState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::state::client_is_trusted(&client)
    }

    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for WayrState {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use ext_image_copy_capture_manager_v1::{Error, Options, Request};
        match request {
            Request::CreateSession {
                session,
                source,
                options,
            } => {
                let options = match options.into_result() {
                    Ok(o) => o,
                    Err(_) => {
                        manager.post_error(Error::InvalidOption, "unknown option bits");
                        return;
                    }
                };
                let source = source.data::<SourceData>().and_then(|d| d.0.clone());
                let session = data_init.init(
                    session,
                    SessionData(Mutex::new(SessionInfo {
                        source,
                        paint_cursors: options.contains(Options::PaintCursors),
                        size: None,
                        delivered: false,
                        stopped: false,
                    })),
                );
                state.image_copy.sessions.push(session);
                // Constraints (or `stopped`) now rather than on the next loop iteration.
                state.refresh_image_copy();
            }
            Request::CreatePointerCursorSession { session, .. } => {
                data_init.init(session, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for WayrState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } =
            request
        {
            // No separate cursor image yet: the session ends at once.
            let session = data_init.init(
                session,
                SessionData(Mutex::new(SessionInfo {
                    source: None,
                    paint_cursors: false,
                    size: None,
                    delivered: false,
                    stopped: true,
                })),
            );
            session.stopped();
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, SessionData> for WayrState {
    fn request(
        state: &mut Self,
        _: &Client,
        session: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        _: &SessionData,
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use ext_image_copy_capture_session_v1::Request;
        match request {
            Request::CreateFrame { frame } => {
                data_init.init(
                    frame,
                    FrameData {
                        session: session.clone(),
                        state: Mutex::new(FrameState::default()),
                    },
                );
            }
            Request::Destroy => {
                state.image_copy.sessions.retain(|s| s != session);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, FrameData> for WayrState {
    fn request(
        state: &mut Self,
        _: &Client,
        frame: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        data: &FrameData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use ext_image_copy_capture_frame_v1::{Error, Request};
        let mut fs = data.state.lock().unwrap();
        match request {
            Request::AttachBuffer { buffer } => {
                if fs.captured {
                    frame.post_error(Error::AlreadyCaptured, "attach after capture");
                    return;
                }
                fs.buffer = Some(buffer);
            }
            Request::DamageBuffer { width, height, .. } => {
                if fs.captured {
                    frame.post_error(Error::AlreadyCaptured, "damage after capture");
                } else if width <= 0 || height <= 0 {
                    frame.post_error(Error::InvalidBufferDamage, "empty damage");
                }
                // Every copy rewrites the whole buffer, so buffer damage isn't needed.
            }
            Request::Capture => {
                if fs.captured {
                    frame.post_error(Error::AlreadyCaptured, "frame already captured");
                    return;
                }
                let Some(buffer) = fs.buffer.clone() else {
                    frame.post_error(Error::NoBuffer, "capture without a buffer");
                    return;
                };
                fs.captured = true;
                drop(fs);
                let Some(info) = session_info(&data.session) else {
                    frame.failed(FailureReason::Unknown);
                    return;
                };
                let info = info.lock().unwrap();
                let (Some(source), false) = (info.source.clone(), info.stopped) else {
                    frame.failed(FailureReason::Stopped);
                    return;
                };
                let Some(size) = info.size else {
                    frame.failed(FailureReason::Unknown);
                    return;
                };
                if buffer_size(&buffer) != Some(size) {
                    frame.failed(FailureReason::BufferConstraints);
                    return;
                }
                let source = match source {
                    SessionSource::Output(_) => Source::Output {
                        region: Rectangle::from_size(size),
                        cursor: info.paint_cursors,
                    },
                    SessionSource::Toplevel(w) => Source::Toplevel(w),
                };
                let first = !info.delivered;
                drop(info);
                state.capture.push(Pending {
                    buffer,
                    source,
                    wait_for_damage: !first,
                    reply: Reply::Ext {
                        frame: frame.clone(),
                        session: data.session.clone(),
                    },
                });
                if first {
                    // Serve it with the next frame, even if nothing moves.
                    state.scene_dirty = true;
                }
            }
            Request::Destroy => {
                drop(fs);
                state.capture.forget(frame);
            }
            _ => {}
        }
    }
}
