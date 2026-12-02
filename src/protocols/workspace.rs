//! ext-workspace-v1: rostrums as workspaces (Waybar's `ext/workspaces`). One group on the
//! output; one workspace per bound rostrum, named by its number and layout ("2 tile",
//! key 0 = "10", renamed on Ctrl+L or a config reload); the current rostrum is active. Activating a workspace flies there (leaving 2D first).

use smithay::reexports::{
    wayland_protocols::ext::workspace::v1::server::{
        ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1},
        ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1},
        ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
    },
    wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
    },
};

use crate::{
    rostrum::{SLOTS, slot_name},
    scene::{ViewMode, layout::LayoutKind},
    state::WayrState,
};

const VERSION: u32 = 1;

/// One bound manager (one per client) and what it was last told.
struct Bound {
    manager: ExtWorkspaceManagerV1,
    group: ExtWorkspaceGroupHandleV1,
    workspaces: [Option<ExtWorkspaceHandleV1>; SLOTS],
    /// The layout each workspace's name last showed.
    layouts: [Option<LayoutKind>; SLOTS],
    active: Option<usize>,
    /// Set by `activate`, applied on `commit`.
    pending: Option<usize>,
}

#[derive(Default)]
pub struct WorkspaceState {
    bound: Vec<Bound>,
}

impl WorkspaceState {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<WayrState, ExtWorkspaceManagerV1, _>(VERSION, ());
        Self::default()
    }
}

impl WayrState {
    /// Send newly bound and unbound rostrums, layout renames and active-state changes.
    /// Called once per loop iteration.
    pub fn refresh_workspaces(&mut self) {
        let dh = self.display_handle.clone();
        let current = self.rostrums.current;
        let bound_slots: Vec<bool> = (0..SLOTS).map(|s| self.rostrums.get(s).is_some()).collect();
        let layouts: Vec<LayoutKind> = (0..SLOTS).map(|s| self.rostrums.layout(s)).collect();
        for b in &mut self.workspaces.bound {
            let mut changed = false;
            for (slot, &is_bound) in bound_slots.iter().enumerate() {
                if !is_bound && let Some(ws) = b.workspaces[slot].take() {
                    b.group.workspace_leave(&ws);
                    ws.removed();
                    b.layouts[slot] = None;
                    changed = true;
                }
                if is_bound && b.workspaces[slot].is_none() {
                    b.workspaces[slot] =
                        create_workspace(&dh, b, slot, slot == current, layouts[slot]);
                    b.layouts[slot] = Some(layouts[slot]);
                    changed = true;
                }
                if let Some(ws) = &b.workspaces[slot]
                    && b.layouts[slot] != Some(layouts[slot])
                {
                    ws.name(workspace_name(slot, layouts[slot]));
                    b.layouts[slot] = Some(layouts[slot]);
                    changed = true;
                }
            }
            if b.active != Some(current) {
                for (slot, ws) in b.workspaces.iter().enumerate() {
                    if let Some(ws) = ws
                        && (Some(slot) == b.active || slot == current)
                    {
                        ws.state(state_bits(slot == current));
                    }
                }
                b.active = Some(current);
                changed = true;
            }
            if changed {
                b.manager.done();
            }
        }
    }

    fn activate_rostrum(&mut self, slot: usize) {
        if self.rostrums.get(slot).is_none() {
            return;
        }
        tracing::info!(rostrum = slot_name(slot), "activated by workspace bar");
        if self.view == ViewMode::Desktop2D {
            self.exit_2d();
        }
        let from = crate::rostrum::Pose::of(&self.camera);
        if self.rostrums.fly(slot, from) {
            self.held_keys.clear();
            self.scene_dirty = true;
        }
    }
}

fn state_bits(active: bool) -> ext_workspace_handle_v1::State {
    if active {
        ext_workspace_handle_v1::State::Active
    } else {
        ext_workspace_handle_v1::State::empty()
    }
}

/// The name Waybar shows (`{name}`): the rostrum's number and its layout.
fn workspace_name(slot: usize, layout: LayoutKind) -> String {
    format!("{} {}", slot_name(slot), layout.name())
}

fn create_workspace(
    dh: &DisplayHandle,
    b: &Bound,
    slot: usize,
    active: bool,
    layout: LayoutKind,
) -> Option<ExtWorkspaceHandleV1> {
    let client = b.manager.client()?;
    let ws = client
        .create_resource::<ExtWorkspaceHandleV1, _, WayrState>(dh, b.manager.version(), slot)
        .ok()?;
    b.manager.workspace(&ws);
    ws.id(format!("rostrum-{}", slot_name(slot)));
    ws.name(workspace_name(slot, layout));
    ws.coordinates((slot as u32).to_ne_bytes().to_vec());
    ws.capabilities(ext_workspace_handle_v1::WorkspaceCapabilities::Activate);
    ws.state(state_bits(active));
    b.group.workspace_enter(&ws);
    Some(ws)
}

impl GlobalDispatch<ExtWorkspaceManagerV1, ()> for WayrState {
    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ExtWorkspaceManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let Ok(group) =
            client.create_resource::<ExtWorkspaceGroupHandleV1, _, Self>(dh, manager.version(), ())
        else {
            return;
        };
        manager.workspace_group(&group);
        group.capabilities(ext_workspace_group_handle_v1::GroupCapabilities::empty());
        if let Some(output) = state.space.outputs().next() {
            for wl_output in output.client_outputs(client) {
                group.output_enter(&wl_output);
            }
        }
        // Workspaces and the first `done` follow from the next refresh.
        state.workspaces.bound.push(Bound {
            manager,
            group,
            workspaces: Default::default(),
            layouts: [None; SLOTS],
            active: None,
            pending: None,
        });
        state.refresh_workspaces();
    }
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for WayrState {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ExtWorkspaceManagerV1,
        request: ext_workspace_manager_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_manager_v1::Request::Commit => {
                let pending = state
                    .workspaces
                    .bound
                    .iter_mut()
                    .find(|b| &b.manager == manager)
                    .and_then(|b| b.pending.take());
                if let Some(slot) = pending {
                    state.activate_rostrum(slot);
                }
            }
            ext_workspace_manager_v1::Request::Stop => {
                manager.finished();
                state.workspaces.bound.retain(|b| &b.manager != manager);
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, manager: &ExtWorkspaceManagerV1, _: &()) {
        state.workspaces.bound.retain(|b| &b.manager != manager);
    }
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for WayrState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _group: &ExtWorkspaceGroupHandleV1,
        _request: ext_workspace_group_handle_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        // create_workspace: rostrums are bound with Ctrl+Shift+N, not from a bar.
    }
}

impl Dispatch<ExtWorkspaceHandleV1, usize> for WayrState {
    fn request(
        state: &mut Self,
        _client: &Client,
        ws: &ExtWorkspaceHandleV1,
        request: ext_workspace_handle_v1::Request,
        slot: &usize,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_workspace_handle_v1::Request::Activate = request
            && let Some(b) = state
                .workspaces
                .bound
                .iter_mut()
                .find(|b| b.workspaces.iter().flatten().any(|w| w == ws))
        {
            b.pending = Some(*slot);
        }
    }
}
