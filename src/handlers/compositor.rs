use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_shm,
    reexports::wayland_server::{
        Client, Resource,
        protocol::{wl_buffer, wl_surface::WlSurface},
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            CompositorClientState, CompositorHandler, CompositorState, get_parent,
            is_sync_subsurface,
        },
        shm::{ShmHandler, ShmState},
    },
};

use crate::state::{ClientState, WayrState};

impl CompositorHandler for WayrState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("every client is inserted with ClientState")
            .compositor_state
    }

    /// Explicit sync: hold a commit until its acquire point has signaled (the GPU has
    /// finished drawing the buffer), then let the transaction apply.
    fn new_surface(&mut self, surface: &WlSurface) {
        smithay::wayland::compositor::add_pre_commit_hook::<Self, _>(
            surface,
            |state, _dh, surface| {
                use smithay::wayland::{
                    compositor::{add_blocker, with_states},
                    drm_syncobj::DrmSyncobjCachedState,
                };
                if state.syncobj_state.is_none() {
                    return;
                }
                let acquire = with_states(surface, |data| {
                    data.cached_state
                        .get::<DrmSyncobjCachedState>()
                        .pending()
                        .acquire_point
                        .clone()
                });
                let Some(acquire) = acquire else {
                    return;
                };
                let Some(client) = surface.client() else {
                    return;
                };
                match acquire.generate_blocker() {
                    Ok((blocker, source)) => {
                        let res = state.loop_handle.insert_source(source, move |_, _, state| {
                            let dh = state.display_handle.clone();
                            state
                                .client_compositor_state(&client)
                                .blocker_cleared(state, &dh);
                            Ok(())
                        });
                        match res {
                            Ok(_) => add_blocker(surface, blocker),
                            Err(err) => {
                                tracing::warn!(?err, "syncobj blocker source not registered")
                            }
                        }
                    }
                    Err(err) => tracing::warn!(?err, "syncobj acquire blocker failed"),
                }
            },
        );
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.scene_dirty = true;
        super::scale::notify_scale(surface, self.config.output_scale);

        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            let window = self
                .space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
                .cloned();
            if let Some(window) = window {
                window.on_commit();
                self.window_committed(&window);
            }
        }

        super::xdg_shell::handle_commit(&mut self.popups, &self.space, surface);
        self.layer_commit(surface);
    }
}
delegate_compositor!(WayrState);

impl BufferHandler for WayrState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for WayrState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}
delegate_shm!(WayrState);
