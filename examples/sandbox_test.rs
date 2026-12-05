//! Test client for security-context-v1: creates a security context (as Flatpak does),
//! connects through its socket, and prints which globals the sandboxed connection sees
//! compared with a normal one. Run inside wAyR:
//!
//!   WAYLAND_DISPLAY=wayland-N cargo run --example sandbox_test
//!
//! Exits non-zero if a privileged global is visible to the sandboxed client.

use std::{
    collections::BTreeSet,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::{UnixListener, UnixStream},
    },
};

use smithay_client_toolkit::reexports::client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry,
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};

/// Globals a sandboxed client must not see.
const PRIVILEGED: &[&str] = &[
    "ext_data_control_manager_v1",
    "zwlr_data_control_manager_v1",
    "zwlr_screencopy_manager_v1",
    "ext_image_copy_capture_manager_v1",
    "ext_output_image_capture_source_manager_v1",
    "ext_foreign_toplevel_image_capture_source_manager_v1",
    "ext_foreign_toplevel_list_v1",
    "zwlr_foreign_toplevel_manager_v1",
    "zwp_input_method_manager_v2",
    "ext_session_lock_manager_v1",
    "wp_security_context_manager_v1",
    "zwlr_output_power_manager_v1",
];

struct State;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
smithay_client_toolkit::reexports::client::delegate_noop!(State: ignore WpSecurityContextManagerV1);
smithay_client_toolkit::reexports::client::delegate_noop!(State: ignore WpSecurityContextV1);

fn globals(
    conn: &Connection,
) -> anyhow::Result<(
    BTreeSet<String>,
    smithay_client_toolkit::reexports::client::globals::GlobalList,
)> {
    let (list, mut queue) = registry_queue_init::<State>(conn)?;
    queue.roundtrip(&mut State)?;
    let names = list
        .contents()
        .clone_list()
        .into_iter()
        .map(|g| g.interface)
        .collect();
    Ok((names, list))
}

fn main() -> anyhow::Result<()> {
    let conn = Connection::connect_to_env()?;
    let (normal, list) = globals(&conn)?;
    let mut queue = conn.new_event_queue::<State>();
    let qh = queue.handle();
    let manager: WpSecurityContextManagerV1 = list
        .bind(&qh, 1..=1, ())
        .map_err(|e| anyhow::anyhow!("no wp_security_context_manager_v1: {e}"))?;

    let dir = std::env::temp_dir().join(format!("wayr-sandbox-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("wayland-sandbox");
    let listener = UnixListener::bind(&path)?;
    let (close_ours, close_theirs) = UnixStream::pair()?;
    let context = manager.create_listener(listener.as_fd(), close_theirs.as_fd(), &qh, ());
    context.set_sandbox_engine("org.example.wayr-test".into());
    context.set_app_id("org.example.SandboxTest".into());
    context.set_instance_id("1".into());
    context.commit();
    queue.roundtrip(&mut State)?;
    drop(listener);
    drop::<OwnedFd>(close_theirs.into());

    let sandboxed_conn = Connection::from_socket(UnixStream::connect(&path)?)?;
    let (sandboxed, _) = globals(&sandboxed_conn)?;

    let hidden: Vec<_> = normal.difference(&sandboxed).collect();
    println!(
        "normal client: {} globals; sandboxed: {}",
        normal.len(),
        sandboxed.len()
    );
    println!("hidden from the sandboxed client: {hidden:?}");
    let leaked: Vec<_> = PRIVILEGED
        .iter()
        .filter(|g| sandboxed.contains(**g))
        .collect();
    drop(close_ours);
    let _ = std::fs::remove_dir_all(&dir);
    if leaked.is_empty() {
        println!("ok: no privileged global is visible to the sandboxed client");
        Ok(())
    } else {
        anyhow::bail!("privileged globals visible to the sandboxed client: {leaked:?}")
    }
}
