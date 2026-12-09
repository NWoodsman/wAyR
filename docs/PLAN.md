# wAyR — Design Plan

A Wayland compositor that places client windows in a 3D scene as virtual monitors,
over a panoramic (phase 1) or gaussian-splat (phase 2) environment, with a
2D "desktop" state that hands one window straight to the display hardware.

---

## 1. Concepts and vocabulary

| Term | Meaning |
|---|---|
| **World** | Right-handed, **Y up, −Z forward, units = meters**. |
| **Pose** | `position: Vec3` + `rotation: Quat`. Config uses `[yaw, pitch, roll]` in degrees for readability. |
| **Panel** | A client toplevel placed in the world: pose + pixel size + `pixels_per_meter` → world-space quad. |
| **Camera** | Pose + vertical FOV. Moved with WASD + mouse in 3D state. |
| **Rostrum** | A numbered world anchor (pose), keys `1`–`9` and `0` (= rostrum **10**). **Rostrum 1 is the default home**: the startup camera pose and where windows land before any other rostrum is used. `Ctrl+Shift+N` binds the current camera pose to rostrum N; `Ctrl+N` flies the camera to it. Panels are arranged *at* a rostrum. |
| **Panel ID** | `(rostrum digit, window index)`, e.g. `3.2` = third rostrum, second window. Its world pose comes from the rostrum pose + the rostrum's layout + the index. |
| **Layout** | A function that maps a rostrum's N panels to N poses relative to the rostrum: `grid`, `radial`, `stack`. Called "projections" in the brief. |
| **State** | `Space3D` (navigation) or `Desktop2D` (one window, standard desktop input, ideally direct scanout). Two separate input/render states. |
| **HUD** | Waybar (layer-shell). Overlaid on the frame in 3D. Reserves its exclusive zone in 2D. |

---

## 2. Architecture

```
 ┌──────────────── calloop event loop ────────────────┐
 │                                                    │
 │  Backend (nested Wayland client | udev/DRM on TTY) │
 │     │ input events            ▲ frames             │
 │     ▼                         │                    │
 │  Input router ──► Bindings ──► Actions             │
 │     │ (Space3D / Desktop2D)        │               │
 │     ▼                              ▼               │
 │  Smithay protocol state      Scene (camera, panels,│
 │  (xdg-shell, layer-shell,     rostrums, layouts,   │
 │   seat, dmabuf, output…)      tweens, mode)        │
 │     │ client buffers               │               │
 │     ▼                              ▼               │
 │  Renderer: GlesRenderer + our GL pipeline (glow)   │
 │   Space3D:     [Env pass] → [Panel pass] → FBO     │
 │                → SceneElement + HUD elements       │
 │   Desktop2D:   WindowElement + HUD elements        │
 │                → DrmCompositor (plane assignment / │
 │                  direct scanout)                   │
 └────────────────────────────────────────────────────┘
```

### 2.1 Backends
- **nested** (development): wAyR is a Wayland client of a host compositor, either local
  or remote through **waypipe**. Our own SCTK client, not winit, so that we can:
  - render offscreen on our own render node and present opaque XRGB8888 dmabufs
    (preferring LINEAR), which waypipe forwards reliably (winit's NVIDIA ARGB surfaces
    arrived transparent through waypipe);
  - follow the host's xdg_toplevel size, so tiling resizes in the host reach our output
    and clients;
  - use `zwp_pointer_constraints_v1` + `zwp_relative_pointer_v1` for mouselook (M2).
  No scanout. `cargo run` (default `--backend nested`). See `docs/DEV.md`.
- **udev/DRM** (real session from a TTY): libseat session, libinput, GBM,
  `DrmCompositor` per output. This is where direct scanout and proper relative
  mouse motion live.

Both backends produce a `GlesRenderer` and feed the same `Scene` and render code.

**Wide view (multi-output):** all outputs form one virtual viewport, using the output layout
positions in pixels. There is one camera whose frustum covers the whole layout. Each output
renders its own **off-axis sub-frustum** (asymmetric `glFrustum`-style projection cut from the
full frustum by that output's rectangle), so the image continues seamlessly across monitors.
Bezels are ignored for now. In M0–M9 we develop on a single output with this math already in
place, and M10 enables multiple outputs on the DRM backend.

**Wayland only.** XWayland stays out of scope unless we hit apps we can't do without. The
smithay `xwayland` feature can be added later without changing the architecture.

### 2.2 Rendering pipeline (Space3D)
Smithay's `GlesRenderer` owns the EGL context. We draw our 3D scene **in the same
context** with our own GL code:

1. **Import client buffers** with Smithay's normal path (`ImportAll`/`ImportDma`,
   handled by `on_commit_buffer_handler` + `RendererSurfaceState`). Each surface
   gets a `GlesTexture`, and `tex_id()` gives us the raw GL name.
2. **Offscreen FBO with a depth attachment.** Smithay's framebuffers have no depth
   buffer, so the 3D pass renders into our own FBO (color texture + depth
   renderbuffer, optionally MSAA and then resolve).
   - **Env pass:** a full-screen triangle. The fragment shader rebuilds the view ray
     from `inverse(viewProj)` and samples the **equirectangular** panorama directly,
     so no cubemap conversion is needed. Depth write is off.
   - **Panel pass:** one textured quad per panel (`model * view * proj`), depth-tested
     and sorted back to front for alpha. Subsurfaces and popups are drawn as child
     quads with a small depth offset.
3. **Composite:** a custom `RenderElement` (`SceneElement`) draws the FBO texture to
   the output. Layer-shell (Waybar) elements stack on top of it as ordinary 2D
   Smithay elements. This keeps us inside Smithay's damage tracking and
   `DrmCompositor` flow.

**GL bindings:** use `glow`, loaded via Smithay's EGL `get_proc_address`. Smithay's
internal `ffi::Gles2` is GLES2-only, and we want ES 3.0 features (VAOs,
instancing, `texelFetch`, MRT). Run our calls inside `renderer.with_context(|gl| …)`
or `frame.with_context(…)`, and **save and restore the GL state Smithay relies on**
(bound FBO, program, blend state, viewport, scissor, VAO).

**Texture gotchas we'll need to handle:**
- Some dmabufs import as `GL_TEXTURE_EXTERNAL_OES`, so they need a `samplerExternalOES`
  shader variant.
- Format swizzle (ARGB/XRGB vs RGBA), premultiplied alpha, and opaque formats (ignore alpha).
- Buffer transform, y-flip, and buffer scale/viewporter.
- **Minification aliasing:** client textures have no mipmaps, so panels far away or seen
  at steep angles shimmer. Options: anisotropic filtering where available, MSAA, or
  copy damaged textures into a mip-mapped texture (`glGenerateMipmap`) only for
  panels below 1:1 pixel density. Start with anisotropic filtering + MSAA.

### 2.3 Desktop2D state and direct scanout
- **Enter (hotkey in 3D):** take the aimed panel (the one under the center reticle) and tween
  the **camera** to a pose facing it at distance `d = (H_world / 2) / tan(fov_y / 2)`, so
  the panel fills the frustum where it will sit in 2D. Store the previous camera pose.
  When the tween finishes, switch to `Desktop2D`.
- **In Desktop2D:** render only `WaylandSurfaceRenderElement`s for that window + Waybar.
  `DrmCompositor` assigns planes. A window buffer goes to **direct scanout** when it is
  a dmabuf with a plane-compatible format/modifier and no transform. Otherwise it falls
  back to GL composition, which is still correct, just not zero-copy.
- **Exit (same hotkey):** switch back to `Space3D` at the 2D-equivalent camera pose, then
  tween back to the stored pose.
- **Panel size = usable screen area** by default (output mode minus Waybar's exclusive zone;
  per-window sizes: decision 4). A panel's
  3D size therefore equals its 2D geometry, so the last 3D frame and the first 2D frame match
  pixel for pixel with no resize. The enter tween targets the *usable* rectangle, not the
  full frustum. If the exclusive zone changes, all panels are reconfigured.
- **Scanout with a reserved Waybar zone:** the window doesn't cover the whole output, so it
  can't be the primary plane. Instead:
  - the window goes on an **overlay plane** and the primary plane holds a composited
    Waybar + background, or
  - if the hardware has no suitable overlay plane, everything is composited.
  Smithay's `DrmCompositor` makes this choice automatically each frame. `drm_info` shows
  what the hardware offers.
- Advertise **dmabuf feedback** with a scanout tranche for the 2D window so clients
  allocate scanout-capable buffers.
- The nested backend always composites (no scanout), but the behavior is otherwise identical.
- **Multi-output (wide view):** the 2D window occupies the output that contains the reticle.
  The **other outputs stop rendering**: no new frames are queued, so they keep the last
  scanned-out frame with no GPU work. Everything not shown is hidden (see 2.5, *Hidden windows*).

### 2.3.1 Hidden windows (background tasks)
We use the same mechanisms as sway, niri, KWin and Mutter, so clients throttle themselves
instead of being frozen by force:
1. **No frame callbacks.** A surface that isn't presented gets no `wl_surface.frame` done
   events. Well-behaved clients (anything using a frame-callback render loop: GTK, Qt,
   Chromium, foot, mpv) stop rendering and keep their state. This is the main mechanism.
2. **`xdg_toplevel` `suspended` state** (xdg-shell v6). Sent in a `configure` when a toplevel
   becomes hidden and cleared when it is shown again. Clients can pause animations, video
   decode, and so on. Smithay exposes it via `xdg_toplevel::State::Suspended`.
3. **`wl_surface.leave(output)`** when a panel is no longer shown on any output, and
   `enter` when it is shown again. Clients use this for scale and refresh decisions.
4. **Watchdog frame callback:** send one done event to hidden surfaces at a low rate
   (about every 1 s, as sway does) so clients waiting on a callback before shutting down or
   processing don't deadlock.
5. Clients keep their buffers. On return, the last committed buffer is shown immediately
   while the client resumes.

Hidden means: in **Desktop2D**, every panel except the 2D one (all outputs). In **Space3D**,
panels **outside every output's frustum** (frustum culling), so turning away from a
rostrum throttles it. Waybar instances on stopped outputs are hidden the same way.

### 2.4 Input model
Inputs arrive from libinput (TTY) or the host compositor (nested), go through the **binding filter**
(`KeyboardHandle::input` filter closure), and then:

Two states with **separate binding tables**:

| State | Mouse | Keyboard |
|---|---|---|
| **Space3D** | Relative motion → camera yaw/pitch. Cursor hidden, center reticle. Left click focuses the aimed panel; `I` enters Insert; `Alt+F` enters 2D on the focused panel. Clients get **no** input outside Insert. | WASD/QE move. Rostrum, layout, and 2D-toggle hotkeys. Nothing is forwarded to clients. |
| **Desktop2D** | Normal desktop pointer to the window and Waybar. | Normal keyboard focus on the window. Only `Alt+F` (back to 3D) and the hot-corner double click are intercepted; Ctrl+digits stay with apps. Movement bindings are disabled. |

**Aiming** in 3D uses one ray from the camera through the reticle, tested against the panel
rectangles (ray vs oriented rectangle, nearest hit wins). The aimed panel is the target for
both the 2D hotkey and the left click. Clients never receive input while in 3D.

**Aim highlight:** a **1–2 px outline** around the aimed panel's projected rectangle, with
constant screen-space width at any distance or angle. Implementation: project the 4 corners to
screen space, then draw each edge as a thin screen-space quad (`glLineWidth > 1` isn't
reliably supported on GLES drivers). It's drawn after the panel pass with depth test on, so
nearer panels occlude it. Color and width come from config.

Rostrum keys don't work in Desktop2D (apps keep `Ctrl+digit`); leave 2D first.

**Relative motion:** libinput gives this directly. The nested backend locks the host
pointer (`zwp_pointer_constraints_v1`) and reads `zwp_relative_pointer_v1` deltas, both of
which waypipe forwards.

### 2.5 Scene, rostrums, layouts, animation
- `Rostrum { digit: u8, pose: Pose, layout: LayoutKind, panels: Vec<PanelId> }`
- `Panel { id: (u8, usize), surface, pose, size_px, ppm, target: Option<Tween<Pose>> }`
- **Rostrums 1–10** (key `0` = 10). Rostrum 1 is home: it always exists (config or the world
  origin at eye height), and it's the startup camera pose and the initial current rostrum.
  Unbound rostrums are skipped by `Ctrl+N` (no-op) until bound.
- **Window assignment:** a new toplevel joins the **current rostrum** (the last one flown
  to or bound) at the next index, unless a config rule with a matching `app_id`/title names
  a rostrum. Closing a window compacts the indices and the layout reflows. A hotkey moves the
  aimed panel to another rostrum (`Super+Shift+N`).
- **Layouts** are pure functions `fn(n, params) -> Vec<Pose>` in **rostrum-local space**,
  composed with the rostrum pose. Each rostrum has its own layout:
  - `grid`: rows × cols on a plane at distance `r`, with a gap in meters.
  - `radial`: panels on an arc (or cylinder rows) of radius `r`, each facing the center.
  - `stack`: horizontal row at the same distance, flat or slightly curved.
- A hotkey cycles the current rostrum's layout, and its panels tween to their new poses.
- **Push/pull:** `Shift+Alt+wheel` in Navigate, 10% per notch (0.3–50 m); scrolling up
  pulls closer. Free layout: moves the aimed (or focused) panel along the line from the
  camera through it, keeping its orientation. Tile and row: changes the radius of that
  panel's rostrum, so all its panels move along the lines from the rostrum point (the
  sphere grows or shrinks), keeping their angles, size and facing; rows recompute their
  gaps for the new circle. Pulling tiles in stops where two of them would start to
  overlap (they keep their angles, so a smaller sphere brings their edges together). The radius is saved with the rostrum (`radius` in its
  `[[rostrum]]` entry); reset workspace restores the config's.
- **Carry (free and row layouts):** `Ctrl+left drag` in Navigate grabs the panel under
  the reticle. While held, the grabbed point stays on the center ray at its grab distance
  and the panel faces the camera square-on (normal along the ray, no roll), so mouselook
  and movement carry it; no tween, and its border follows. Free: releasing leaves it
  there. Row: it takes the slot whose direction from the rostrum point is nearest its
  own, the other panels tween aside, and releasing settles it into that slot; the new
  order is saved as the panels' row ranks. Escape, Insert, 2D or a layout switch ends
  the drag.
- **Rebinding a rostrum** (`Ctrl+Shift+N`) moves its anchor to the current camera pose, and
  its panels tween along with it.
- **Tweens:** time-based, with lerp for positions, slerp for rotations, and easing
  (cubic in/out). Rostrum jumps use the same tween on the camera. All tweens use a
  monotonic clock and run in the frame callback, so they're frame-rate independent.
- **Frame callbacks / visibility:** see 2.3.1. Panels outside the frustum are hidden
  (no callbacks, `suspended`, low-rate watchdog).

### 2.6 Config
TOML at `$XDG_CONFIG_HOME/wayr/config.toml`, hot-reloaded with `notify`. User-written,
**never rewritten by the compositor**. Rostrums can be seeded in config. Since 2026-12-05,
everything tied to a splat scene lives in its own file, `scenes/<sha256 prefix>.toml`
next to the config (`src/scene_store.rs`): `[placement]` (user-edited, hot-reloaded),
runtime rostrum binds (`[[rostrum]]`, override config seeds) and saved panels
(`[[panel]]`). Saved positions only make sense in the scene they were made in: global
state put alley-era windows outside the Parisian room's walls. `no-scene.toml` holds
the state without a splat scene.

**Saved panels** (the scene file's `[[panel]]`): each window's rostrum, size factor and
placement (free pose or tile), keyed by app id and the title it opened with. A window
that opens claims the first unclaimed entry for its app id (same title preferred) and
goes back where it was; a `[[rule]]` rostrum still wins. Closing a window deletes its
entry, so only the windows open at exit are restored after a restart, and a window opened
later never takes a closed one's place. Written at most once a second and on exit; the
100 most recently used entries are kept. **Reset workspace**
(`Ctrl+Shift+R`): rostrum 1 keeps its pose and layout, rostrums 2–10 are unbound (config
seeds come back, Waybar drops them), every window moves to rostrum 1 at its default
size (a free rostrum spreads them as a row would), saved panels are forgotten, and the
camera flies to rostrum 1. Windows stay open.

```toml
[camera]
fov_y = 70.0            # degrees
move_speed = 2.0        # m/s
look_sensitivity = 0.12 # deg per mouse count

[environment]
kind = "panorama"       # "panorama" | "splat" (phase 2) | "color"
path = "~/pano/fjord.jpg"
yaw_offset = 0.0

[panels]
size = "usable"         # output minus Waybar exclusive zone (only option for now)
pixels_per_meter = 3200 # 1920 px → 0.6 m, about a 27" monitor
default_layout = "radial"

[layouts.radial]
radius = 1.2
arc_degrees = 120

[highlight]
color = "#7fd4ff"
width_px = 1.5

[[rostrum]]
digit = 1               # home; key 0 = rostrum 10
position = [0.0, 1.6, 0.0]
rotation = [0.0, 0.0, 0.0]   # yaw, pitch, roll (deg)
layout = "radial"

[[rostrum]]
digit = 2
position = [0.0, 1.6, -8.0]
rotation = [180.0, 0.0, 0.0]
layout = "grid"

[[rule]]                # optional: send matching windows to a rostrum
app_id = "foot"
rostrum = 2

[bindings.space3d]
"Ctrl+Shift+{1-9}" = "rostrum-bind"
"Alt+{1-9}"        = "rostrum-go"
"Super+Shift+{1-9}"= "panel-move-to-rostrum"
"Super+L"          = "layout-cycle"
"Super+Return"     = "enter-2d"        # aimed panel
"W/A/S/D/Q/E"      = "move"            # built in, remappable

[bindings.desktop2d]
"Super+Return"     = "exit-2d"
"Alt+{1-9}"        = "rostrum-go"      # exits 2D and flies
```

### 2.7 Waybar / HUD
Waybar is a normal client that needs these protocols:
- **wlr-layer-shell** (`smithay::wayland::shell::wlr_layer` + `desktop::LayerMap`):
  required. Drawn as 2D HUD elements after the scene in both states. Its exclusive zone
  is **ignored in Space3D** (overlay) and **honored in Desktop2D** (it determines the
  usable area, which is the panel size).
- **Wide view:** one Waybar per output (Waybar's default), each anchored to its own output.
- **xdg-output** + `wl_output`: required for positioning.
- **wlr-foreign-toplevel-management**: needed for the taskbar module.
- **ext-workspace-v1**: optional. **Rostrums map naturally to workspaces**, so Waybar's
  workspace buttons show rostrums 1–9 (active = current) and clicking one flies there.
- Waybar's `sway/*` and `hyprland/*` modules use those compositors' IPC, and we
  won't emulate them.

### 2.8 Phase 2: gaussian splats
- Load `.ply` (3DGS), `.splat`, and later `.spz`.
- Render as instanced screen-space quads: per-splat 2D covariance projection in the vertex
  shader, Gaussian falloff in the fragment shader, blended back to front.
- **Depth sort** is the hard part. GLES 3.0 has no compute shaders, so do a CPU radix sort on a
  worker thread (as web splat viewers do), re-sorted when the camera moves past a threshold,
  with the index buffer uploaded asynchronously. Option: a GPU sort if we target ES 3.1.
- Splats replace the Env pass. **Panel occlusion** (`[environment.splat] occlude_panels`,
  default on): each splat quad sits at its center's depth, so a splat is entirely in
  front of a panel or behind it. Per frame: a depth-only pass of the panels and popups,
  splats behind them (`GREATER`), the panels at those depths (`LEQUAL`), splats in front
  (`LESS`), then the Insert-mode panel and its popups, which stay clear. Translucent
  panel pixels (rounded corners) show the splats behind them. Borders, reticle and hot
  corner stay on top. Off: splats are a background, as before.
- **Runtime scale (M9b).** `[environment.splat] scale` sets the base size. On top of it, a
  runtime multiplier `k` (keys, default `Ctrl+=` / `Ctrl+-`, ×1.1 per press with tweening,
  `Ctrl+0` resets) resizes the scene **about the camera's floor point**
  `P = (cam.x, 0, cam.z)`, so whatever you're looking at stays in the same direction and you
  stay standing on the floor: `position' = P + f·(position − P)`, `scale' = f·scale`.
  The scale affects only the splats: panels, rostrums and move speed stay in real meters.
  The current multiplier and position offset go in `$XDG_STATE_HOME/wayr/splat`,
  keyed by the scene path (the config is never rewritten), and a log line prints the
  equivalent `scale`/`position` to copy into the config. Changing `path` or `scale` in
  the config clears the override.

---

## 3. Source layout (proposed)

```
src/
  main.rs             CLI (--backend nested | tty), logging, event loop
  state.rs            WayrState: smithay *State structs + Scene
  handlers/           compositor, xdg_shell, layer_shell, seat, dmabuf,
                      output, xdg_output, foreign_toplevel, workspace
  backend/
    nested.rs         host Wayland client (SCTK): offscreen GBM swapchain → host dmabufs
    udev.rs           session, libinput, DRM devices, DrmCompositor per output
  input/
    router.rs         state-aware dispatch (Space3D / Desktop2D)
    bindings.rs       per-state binding tables, combo parsing → Action
  scene/
    camera.rs  panel.rs  rostrum.rs  layout.rs  tween.rs  pick.rs
    viewport.rs       wide-view layout → per-output off-axis projections
  render/
    gl.rs             glow context, shader/program helpers, state save/restore
    target.rs         offscreen FBO (color + depth, MSAA)
    env_panorama.rs   equirect background
    panels.rs         panel quad pass, external-OES variant
    element.rs        SceneElement: RenderElement wrapping the FBO
    shaders/*.glsl
  config/
    mod.rs  watch.rs
  env/splat/          (phase 2)
```

---

## 4. Dependencies

### 4.1 Rust crates
| Crate | Purpose | Phase |
|---|---|---|
| `smithay` (current features; no `xwayland`) | Compositor core, backends, GlesRenderer | 1 |
| `glow` | GLES 3 bindings for our pipeline | 1 |
| `glam` | Vec/Mat/Quat math | 1 |
| `image` (jpeg, png; maybe `hdr`/`exr`) | Load panoramas | 1 |
| `serde`, `toml` | Config + state file | 1 |
| `notify` | Config hot-reload | 1 |
| `directories` | XDG paths | 1 |
| `smithay-client-toolkit` | Nested backend: host Wayland client | 1 |
| `xcursor` | Cursor theme loading | 1 |
| `clap` | CLI (`--backend`, `--config`) | 1 |
| `tracing`, `tracing-subscriber` | Logging | 1 |
| `anyhow`, `thiserror` | Errors | 1 |
| `ply-rs` (or a hand-rolled parser) | Splat loading | 2 |
| `rayon` / `crossbeam-channel` | Splat sort worker | 2 |

Easing/tweens are small enough to write ourselves. Keysyms come from Smithay's
re-exported `xkbcommon`.

### 4.2 Dev shell additions
All the crates above are pure Rust and need nothing from Nix. The additions are tools only:

| Package | Why | When |
|---|---|---|
| `waybar` | HUD test client | now |
| `wev` | Check which keys and pointer events reach clients in 2D state | now |
| `glslang` | `glslangValidator` to check our GLSL ES shaders | now |
| `drm_info` | Inspect planes, formats, and modifiers (overlay-plane scanout with Waybar) | now |
| `tracy` | Frame profiler (with the `tracing-tracy` crate) for 3D frame timing | optional |
| `apitrace` | GL call capture, complementing RenderDoc | optional |

No XWayland/xcb additions, since we're Wayland only. The X11 libs in `runtimeLibs` are no
longer needed now that the winit backend is gone, and can be removed.

---

## 5. Milestones

| # | Milestone | Done when |
|---|---|---|
| **M0** ✅ | Minimal nested compositor: xdg-shell, seat, shm + dmabuf, 2D rendering, compositor-drawn cursor; nested SCTK backend usable over waypipe | `foot` runs inside it, follows host tile resizes |
| **M1** ✅ | 3D pipeline: offscreen FBO, camera, panels as quads, equirect panorama | Windows float in front of a panorama |
| **M2** ✅ | Space3D state: WASD + mouselook, reticle, picking, 1–2 px aim outline, frustum-culling visibility (hidden-window throttling) | Fly around, see the aimed panel outlined, off-screen clients throttle |
| **M3** ✅ | Rostrums: (config seeding → M7), `Ctrl+Shift+N` bind, `Ctrl+N` fly with tweens, window → `(digit, index)` assignment, state file | `Ctrl+N` flies smoothly, new windows land on the current rostrum |
| **M4** ✅ | Layouts per rostrum: **free** (new window at the center ray, fixed in space), **tile** (attach to the nearest tile edge on a sphere around the rostrum, arcing overhead), **row** (pack around the circle, compress gaps, then stack rows); `Ctrl+L` cycles, animated reflow; `Alt+\` opens a terminal (`Alt+Enter` launcher in M6) | `Ctrl+L` reflows a rostrum's panels |
| **M5** ✅ | Desktop2D state: `Alt+F` (from Navigate or Insert) flies until the focused panel fills the view, then only that window renders with plain desktop input and the others are hidden; `Alt+F` or a hot-corner double click flies back. Only those are intercepted in 2D. `examples/keys.rs` injects real-keymap shortcuts for headless tests | Seamless in/out when nested, typing works in 2D |
| **M6** ✅ | HUD. **6a** ✅: layer-shell (overlay/top/bottom layers as a HUD over 3D, Waybar defaults to bottom; exclusive zones shrink the usable area every window is sized to; 2D framing offsets for the zone), xdg-output, exclusive-keyboard layers (launchers), `Alt+Enter` → rofi. **6b** ✅: wlr-foreign-toplevel (taskbar: activate focuses and flies, or swaps the 2D window), ext-workspace ↔ bound rostrums (activate flies, leaving 2D), idle-inhibit forwarded to the host; 2D window input clipped to the usable area | Waybar works in both states |
| **M7** ✅ | Config (`~/.config/wayr/config.toml`, hot-reloaded via notify; `docs/config.example.toml`): camera, panel size/spacing, colors, commands, default layout, rostrum seeds (runtime binds in the state file win), `[[rule]]`s, bindings per state (Navigate/Insert/2D, `exec`, `none`) and positional movement keys | Edit config → live change |
| **M8** ✅ | udev/DRM backend: libseat, libinput relative motion, `DrmCompositor`, dmabuf feedback, **direct/overlay scanout in 2D** | `drm_info`/logs confirm the window on a hardware plane |
| **M9** | Gaussian splat environment. **9a**: `.ply`/`.splat` loading on a thread, `[environment.splat]` placement (up/origin/position/yaw/scale, live), EWA instanced quads from an RGBA32UI data texture, CPU radix sort by camera *distance* on a worker (mouselook never re-sorts). **9b**: runtime scale multiplier about the camera (keys, state file); cache the splat image while the camera is still; SH colour. **9c**: panel occlusion ✅ (Insert panel stays clear); GPU sort if needed, `.spz` | Splat scene replaces panorama |
| **M10** | Wide view on multiple outputs (off-axis sub-frusta) | Scene continues seamlessly across monitors |

HUD moved ahead of DRM because the 2D panel size depends on Waybar's exclusive zone.
M8 can move earlier if nested mouselook (M2) proves too awkward.

---

## 6. Decisions

| # | Topic | Decision |
|---|---|---|
| 1 | Input | Two states. Space3D = navigation only. The 2D hotkey switches to Desktop2D with standard desktop input and movement bindings disabled. |
| 2 | Window placement | Numbered **rostrums** (world anchors) mapped to digits. Each window = `(digit, index)` → pose via the rostrum's layout. |
| 3 | Waybar | Overlay HUD in 3D. Exclusive zone reserved in 2D. |
| 4 | Panel size | Default: the usable area (output minus Waybar zone), for a seamless 2D handoff. Per window, `Ctrl+wheel` / `Ctrl+Shift+wheel` (Navigate) resize width / height in 10% steps of the usable area (0.2–3×; the app reflows). In 2D a window that fits keeps its size, centered; a bigger one is resized to the usable area first and gets its size back on leaving 2D (`src/panel_size.rs`). |
| 5 | XWayland | Out of scope. Wayland only unless major app gaps appear. |
| 6 | Multi-monitor | One wide viewport with per-output off-axis projections. In 2D, the other outputs stop rendering. |
| 7 | Hidden windows | Canonical throttling: no frame callbacks, `xdg_toplevel` `suspended`, `wl_surface.leave`, ~1 s watchdog callback. Applies to non-2D panels and to off-frustum panels in 3D. |
| 8 | Rostrum numbering | Keys `1`–`9`, `0` = rostrum 10. Rostrum 1 = default home. |
| 9 | 3D clicking | Clicking the aimed panel = the 2D toggle. Aimed panel gets a 1–2 px screen-space outline. No other input reaches clients in 3D. |

## 7. Open questions
- None blocking. Revisit after M5 (2D handoff feel) and M8 (real scanout behavior).

## 8. Future: scene distribution and licensing
- Splat scenes are large (hundreds of MB) and stay **out of the git repo**: `nix develop`
  copies tracked files into the Nix store, and Git LFS bandwidth is metered on GitHub.
- Host redistributable scenes as **GitHub Release assets** under their own tag
  (`scenes-v1`, no bandwidth metering, 2 GiB per file); `scripts/fetch-scenes.sh`
  (packaged as `wayr-fetch-scenes`) downloads them into
  `$XDG_DATA_HOME/wayr/scenes/<name>/`, verifies SHA-256 checksums and writes the
  placement (`scene.toml`). `[environment] scene` (default `haussmann`) uses it when
  there is no `[environment.splat]`.
- Default scene (2026-12-05): "SA3D – Dataset – Haussmann" by Stéphane Agullo
  (https://superspl.at/scene/d5cac1c1), **CC BY-NC 4.0**, converted to `.splat` with
  `examples/ply2splat.rs` (96 MB, 3M splats). Release assets: `haussmann.splat`,
  `haussmann-license.txt`.
- `CREDITS.md` lists each scene's author, source URL, license (and license URL), and any
  changes made (conversion, cropping, reorientation), as CC BY 4.0 requires. Keep the
  original `license.txt` beside each scene.
- First candidate: "Lego T-rex" by Olli Huttunen (https://superspl.at/scene/a39abad1),
  CC BY 4.0, and "SLC Back Alley" by dillthebill (https://superspl.at/scene/1194c3b9),
  CC BY 4.0 (3M splats, 707 MB; already in meters). The Mip-NeRF 360 / Deep Blending mirrors used in testing have unclear
  redistribution terms; don't ship them without checking.
- Local reference assets live in `ref/` (git-ignored).

## 9. Future: wAyR as a daily-driver compositor

M0–M9 make wAyR a working 3D compositor for a terminal, a browser and Waybar. Using it as
the only session every day needs the protocols and session plumbing that people expect
from sway, niri or Hyprland. This section collects them, with what smithay 0.7 already
provides (most of it) and the questions that are specific to a 3D desktop.

Effort: **S** = wire up a smithay module (an afternoon), **M** = a few days, **L** = a
milestone of its own.

### 9.1 What's there today
xdg-shell (+ popups), layer-shell, wl_seat (pointer, keyboard, relative pointer, pointer
constraints, cursor-shape), shm + dmabuf, xdg-output, viewporter, fractional-scale,
idle-inhibit, wl_data_device (clipboard, drag and drop), wlr-foreign-toplevel,
ext-workspace; nested and DRM backends (libseat, VT switching, direct scanout in 2D).
Clients notice what's missing: foot already logs that there's no primary selection, no
xdg-activation, no text input and no decoration manager.

### 9.2 Blockers for daily use

| Need | Protocol / piece | smithay 0.7 | Effort | wAyR notes |
|---|---|---|---|---|
| Screenshots, recording, screen sharing | `wlr-screencopy-v1`, `ext-image-copy-capture-v1` (+ `ext-image-capture-source`, `ext-foreign-toplevel-image-capture-source` for single windows) | **no**: write it by hand from `wayland-protocols(-wlr)`, like foreign-toplevel | M–L | Output capture = the composed 3D frame (copy the resolved FBO). Window capture = the panel's composited texture, which we already keep per surface. A captured window must not be throttled while hidden (§2.3.1): capture counts as visible. Enables grim, wf-recorder, OBS and, via `xdg-desktop-portal-wlr`, browser/Zoom screen sharing |
| Lock screen | `ext-session-lock-v1` | yes | M | Swaylock/hyprlock surfaces render flat, full-screen, with no scene behind them and every other client hidden. **Fail closed**: if the locker dies, stay locked (blank) instead of showing windows |
| Idle / blanking | `ext-idle-notify-v1` | yes | S | Feeds swayidle/hypridle; we already forward idle-inhibit. DPMS-off on idle in DRM |
| Server-side decorations | `xdg-decoration` | yes | S | Ask for SSD so clients drop CSD title bars and shadows; panels already have our border, and title/close could become 3D affordances (§9.4) |
| Focus requests | `xdg-activation-v1` | yes | S | Activation = fly to the window (as foreign-toplevel activate does), or swap it in 2D. Ignore requests without a valid recent-input token (focus stealing) |
| Clipboard | primary selection; `ext-data-control` / `wlr-data-control` | yes | S | Middle-click paste; clipboard managers and `wl-paste --watch`. Restrict data-control to trusted clients (§9.3 security-context) |
| Keyboard / touchpad config | XKB layout, variant, options, repeat; libinput tap, natural scroll, accel profile | config only | S | New `[input]` table. Mouselook keeps raw motion (already) |
| Startup programs | `[startup] exec = [...]` | n/a | S | Waybar, mako, polkit agent etc. without `--spawn` (today Waybar only runs if the launch line starts it) |
| Displays | DRM hotplug, mode/refresh/scale per output, `wlr-output-management` (kanshi, wlr-randr) | partial | M | Single output today; multi-output is M10. Output scale already exists as `[output] scale` |
| Explicit sync | `linux-drm-syncobj-v1` | yes | M | Matters on NVIDIA (595.x): avoids flicker and stale frames in games and Chromium. Needs syncobj support in the DRM backend |
| X11 apps | XWayland | yes (`xwayland` feature), or spawn **xwayland-satellite** | S (satellite) / L (own XWM) | Decision 5 says out of scope; satellite (as niri does) runs X11 apps as ordinary Wayland toplevels, so no X window manager is needed. Covers Steam, older Electron and JetBrains |
| Dialogs and transient windows | `xdg-dialog-v1`, `xdg-foreign-v2`, `xdg_toplevel.set_parent` | yes | M | A child toplevel (file chooser, "save changes?") should open in front of its parent panel, not at the center ray; a modal blocks its parent's input. Portal dialogs use xdg-foreign to find their parent |

### 9.3 Expected polish

| Need | Protocol | smithay 0.7 | Effort | Notes |
|---|---|---|---|---|
| Input methods (CJK, emoji) | `text-input-v3`, `input-method-v2` | yes | M | fcitx5 popup positioned on the panel in 3D (like popups) |
| Fullscreen apps, games | `xdg_toplevel.set_fullscreen`, `tearing-control`, `content-type` | yes (partly) | M | Fullscreen = 2D with Waybar hidden and direct scanout (M8). Tearing and VRR for games in 2D only |
| Frame pacing | `presentation-time`, `fifo-v1`, `commit-timing-v1` | yes | S–M | Video players and games. Hidden panels keep their watchdog callbacks |
| VMs, remote desktops | `keyboard-shortcuts-inhibit` | yes | S | Always keep an escape key that's never inhibited (leave 2D) |
| Touchpad gestures, tablets | `pointer-gestures`, `tablet-v2` | yes | S / M | Gestures could also drive the camera in Navigate (swipe = strafe, pinch = push/pull) |
| Night light | `wlr-gamma-control` (gammastep, wlsunset) or built in | no / n/a | S | Built in is easy: a color matrix in the final blit, which also works nested |
| Sandboxing | `security-context-v1` | yes | S | Flatpak clients don't get screencopy, foreign-toplevel, data-control or virtual input |
| Small protocols | single-pixel-buffer, alpha-modifier, xdg-toplevel-icon, xdg-system-bell, xdg-toplevel-tag | yes | S each | Icons for a future 3D window switcher; the bell can flash the panel border |
| HDR / color | `color-management-v1` | no | L | Later; the splat pass would need a linear-light path |
| VR headsets | `drm-lease-v1` | yes | L | Lease an HMD to an OpenXR runtime; a true stereo mode for wAyR is its own project |

### 9.4 Session integration
- **Session entry**: a `wayland-sessions/wayr.desktop` and a `wayr-session` wrapper that
  exports `XDG_CURRENT_DESKTOP=wAyR`, runs `dbus-update-activation-environment
  --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP` and starts `graphical-session.target`,
  so portals, notifications and systemd user services find the session.
- **Portals**: `wayr-portals.conf` choosing `wlr` for ScreenCast/Screenshot (needs
  screencopy) and `gtk` for everything else (file chooser).
- **IPC**: a socket plus a `wayr msg` CLI (fly to a rostrum, list windows with their
  `(rostrum, index)`, cycle layout, reset workspace, reload). Scripts, status-bar
  modules and the per-rostrum layout label could then use it instead of protocol tricks.
- **Packaging**: the flake package (done), then a NixOS module and a home-manager module
  (config file, session entry, portals, startup programs).
- **Robustness**: if the compositor crashes, every client goes with it. Saved panels
  (§2.6) already bring windows back to their places when the apps are reopened;
  restart-on-crash in the session wrapper plus `[startup]` would make a crash cost a
  few seconds. Logs go to the journal.

### 9.5 Questions specific to a 3D desktop
- **What is "the screen"?** For output capture it's the rendered view (what you see).
  A "record this window" source should be the panel texture at its own resolution, so a
  window recording doesn't depend on where you're standing.
- **Comfort**: an option for reduced motion (instant rostrum jumps instead of flights,
  no reflow tweens) for people prone to motion sickness, and a clearly documented way to
  get back to a flat 2D desktop.
- **Power**: the splat pass costs 12–19 ms of GPU time per frame on the test VM. A
  daily driver needs the 9b still-camera cache, a lower-resolution environment option
  and a "flat" environment (solid color or panorama) on battery.
- **Keyboard-only use**: every action reachable from the keyboard, including
  aim-and-focus (cycle panels on a rostrum) without the mouse.
- **Window decorations in 3D**: with SSD, title, close and resize handles could be part
  of the panel border, used with the reticle.

### 9.6 Suggested order
1. **M11 Daily basics** ✅: `[startup]` (spawned clients are reaped), xdg-decoration
   (always server-side), xdg-activation (tokens from recent input by the focused client,
   10 s TTL; activation = taskbar activate), primary selection + ext/wlr data-control
   (all clients until security-context), `[input]` (XKB + repeat, live; libinput on DRM),
   ext-idle-notify (input resets, inhibitors pause), ext-session-lock (lock surface only,
   fail closed, confirmed after a blank frame, no Ctrl+Alt+BackSpace while locked).
   Still open: DPMS off on idle (needs `wlr-output-power-management`).
2. **M12 Capture** ✅: wlr-screencopy then ext-image-copy-capture (output and window), the
   portal config, so grim, wf-recorder, OBS and browser screen sharing work in both
   backends.
   - ✅ wlr-screencopy v3 (`src/protocols/screencopy.rs`): output and region, shm and
     dmabuf, `copy_with_damage` waits for a changed frame. The frame is drawn into an
     offscreen texture once per frame with captures (DRM: its elements again, so the
     cursor can be left out; nested: the host buffer, cursor included) using textured
     quads: on NVIDIA, `glBlitFramebuffer` out of an imported dmabuf silently writes
     nothing. Tested nested with grim (full, region) and wf-recorder.
   - ✅ `data/wayr-portals.conf` (installed by the flake package): wlr for
     ScreenCast/Screenshot, gtk otherwise. Takes effect once the session sets
     `XDG_CURRENT_DESKTOP=wAyR` (M14).
   - ✅ ext-image-copy-capture + ext-image-capture-source (output and toplevel sources)
     + ext-foreign-toplevel-list (`src/protocols/image_copy.rs`). A window is captured
     at its own resolution by rendering its surface tree alone, in 2D or 3D, on or off
     screen; captured windows aren't throttled. Sessions advertise shm and LINEAR dmabuf
     XRGB8888, follow window resizes, and stop when the window closes. While locked,
     window captures wait. Cursor sessions stop at once (no separate cursor image yet).
     Shared copy path: `src/protocols/capture.rs`. Tested nested: `grim` (ext output),
     `grim -T` (window), wf-recorder (wlr).
3. **M13 Apps** ✅ (but xdg-foreign): xwayland-satellite, transient/dialog placement, text-input + input
   method, keyboard-shortcuts-inhibit, fullscreen semantics, explicit sync.
   - ✅ xwayland-satellite (`src/xwayland.rs`, `[xwayland]`): started on a free display
     when found (the flake package ships it); programs wAyR launches get `DISPLAY`.
     Tested with xeyes.
   - ✅ keyboard-shortcuts-inhibit: granted; in Insert and 2D the focused window then
     gets every key (our bindings too) except Super+Escape, which toggles it.
   - ✅ Fullscreen: 2D over the whole output, HUD hidden, entered instantly from 3D;
     unfullscreen returns to 3D if fullscreen entered 2D. Alt+F, switching windows,
     and closing leave it. Tested with `foot -F`.
   - ✅ Dialogs (`src/dialogs.rs`): a child toplevel keeps its own size and floats
     centered in front of its parent in 3D (out of the layout, on the parent's
     rostrum); 2D shows the parent with its dialogs over it, and a closed dialog
     leaves 2D on its parent. xdg-dialog-v1 modal children take the keyboard whenever
     their parent would. Test client: `examples/dialog_test.rs`.
   - ✅ text-input-v3 + input-method-v2: the IME's candidate popup is tracked like an
     xdg popup (floats on the panel in 3D). Globals verified; not tried with fcitx5 yet.
     Also xdg-toplevel-icon (accepted, not drawn yet): foot starts with no missing-
     protocol warnings.
   - ✅ Explicit sync (linux-drm-syncobj-v1), DRM only and opt-in (`[drm] explicit_sync
     = true`, needs syncobj eventfd support): acquire points block the commit until
     signaled; smithay signals release points when the buffer is dropped. Untested on
     hardware.
   - Next: xdg-foreign (portal dialogs find their parent).
4. **M14 Session** ✅: session entry and wrapper, IPC + CLI, NixOS/home-manager modules.
   - IPC (`src/ipc.rs`): `$XDG_RUNTIME_DIR/wayr-<display>.sock`, one JSON request and
     reply per line; `wayr msg windows|rostrums|focus|rostrum|bind|layout|view|exec|
     reload|reset|quit|version` or raw JSON. Launched programs get `WAYR_SOCKET`.
   - `wayr-session` (desktop names, journal logging, restart after a crash, at most 3
     a minute) runs `wayr --session` (`src/session.rs`): exports the environment to
     systemd/D-Bus and starts `wayr-session.target` (binds
     `graphical-session.target`); stops it and unsets the environment on exit.
   - Flake package installs `wayr-session`, `wayland-sessions/wayr.desktop`, the user
     target and the portal config. `nixosModules.default` (`programs.wayr.enable`:
     session for display managers, portals, polkit, graphics) and
     `homeManagerModules.default` (`programs.wayr.settings` → config.toml).

### 9.7 Remaining tasks (as of 2026-12-03)

**Hardware testing (DRM backend, NVIDIA VM).** Everything below was only tested nested
in headless sway:
- [ ] Session lock: `swaylock`, unlock with the password; Ctrl+Alt+BackSpace is ignored
      while locked; killing the locker leaves the screen black.
- [ ] `[input.touchpad]` / `[input.mouse]` settings applied to libinput devices; live
      reload of `[input.keyboard]`.
- [ ] Capture on DRM: `grim`, `grim -c`, `grim -T <id>` (ids from `lswt`), wf-recorder,
      OBS / browser screen sharing through xdg-desktop-portal-wlr. The DRM path renders
      the frame's elements again (cursor left out unless asked) — check it matches the
      screen and its GPU cost while recording.
- [ ] Capture of an off-screen window (it must keep updating: captured windows aren't
      throttled).
- [ ] `[drm] explicit_sync = true`: log says enabled; games and Chromium without
      flicker. Decide whether it becomes the default.
- [ ] `wayr-session` from a console and from a display manager (NixOS module): the
      environment reaches systemd (`systemctl --user show-environment`), portals start,
      `wayr-session.target` stops on exit.
- [ ] Fullscreen direct scanout in 2D (`drm_info` / logs).
- [ ] Screen off: `wayr msg power off` blanks the monitor (it may report no signal),
      a key press brings it back with the same view; `swaylock` while off is confirmed
      and shows on wake.
- [ ] X11 apps via xwayland-satellite on the real session (Steam, an Electron app).

**Not yet exercised with a real client:**
- [ ] An input method (fcitx5): candidate popup on the panel in 3D and over the window
      in 2D.
- [ ] keyboard-shortcuts-inhibit (a VM viewer or remote desktop client), Super+Escape.
- [ ] xdg-activation between two apps (e.g. a link from a terminal opening the
      browser); tokens without recent input are refused.
- [ ] Modal dialogs (GTK file chooser, "save changes?").

**Still to build:**
- [ ] xdg-foreign-v2 (portal dialogs, e.g. the GTK file chooser opened through
      xdg-desktop-portal, find their parent and float in front of it like `set_parent`
      dialogs).
- [x] Idle screen-off (2026-12-05): `wlr-output-power-management`
      (`src/protocols/output_power.rs`) and `wayr msg power on|off|toggle`. On DRM, off
      = `DrmCompositor::clear()` (DPMS off, stays off across VT switches), frame
      callbacks at 1 Hz, a lock is confirmed at once; any input turns it back on.
      Nested only reports the mode. Tested nested with `wlopm` and the IPC; DPMS itself
      needs a hardware test.
- [ ] Cursor sessions in ext-image-copy-capture (currently stopped at once).
- [x] security-context-v1 (2026-12-05): clients connected through a security context
      (Flatpak) don't see data-control, screencopy, image-copy, foreign-toplevel lists,
      input methods, session lock or security-context (`client_is_trusted`). Tested
      nested with `examples/sandbox_test.rs`.
- [ ] Draw xdg-toplevel-icons (a 3D window switcher).
- [ ] §9.3 polish not started: presentation-time / fifo / commit-timing, pointer
      gestures and tablets, night light (color matrix in the final blit),
      single-pixel-buffer / alpha-modifier / system-bell / toplevel-tag, HDR, drm-lease.
- [x] §9.5 (2026-12-05): `[camera] reduced_motion` (flights, the 2D handoff and
      reflow tweens are instant); `focus-next` / `focus-prev` (Navigate `Tab` /
      `Shift+Tab` turn to face and focus the next panel on the rostrum; Insert and 2D
      `Alt+Tab` / `Alt+Shift+Tab`; 2D cycles windows on every rostrum, dialogs skipped).
- [ ] §9.5 still open: flat environment on battery, title/close affordances on the
      panel border.
- [ ] Renderer: M9b (still-camera splat cache, runtime scale, SH colour), M9c (GPU
      sort, `.spz`), M10 (multi-output wide view, after DRM hotplug and per-output
      modes).

**Housekeeping:**
- [x] `cargo fmt` over the whole tree (2026-12-05); CI checks it.
- [x] `scripts/headless-test.sh` (2026-12-05): IPC, sandboxed globals, output power,
      windows, focus cycling, screencopy. Still manual: wf-recorder, `grim -T`,
      dialog_test.
- [ ] When evaluating the flake from Nix expressions, use
      `builtins.getFlake "git+file://…"`, not a path: a path copies `target/` into the
      store (17 GB once).

### 9.8 First public release (0.1.0)

Done 2026-12-05: Apache-2.0 `LICENSE` and package metadata, security-context,
output power, reduced motion, keyboard focus cycling, the default scene
(`wayr-fetch-scenes`, `CREDITS.md`), `cargo fmt`, CI, README status section.

Before tagging:
- [ ] Hardware pass on DRM (`~/t3` = `scripts/hw-run.sh`). First run 2026-12-05:
      scene, Tab cycling, screen off/wake, screenshots, hidden-window capture, X11
      (xeyes) and fullscreen all OK. Splat pass 11–14 ms GPU at 1080p, spikes to
      22 ms: slight stutter when starting to move. wf-recorder got no frames (fixed
      in e19b6ce, rerun). Still to do: lock steps (needs
      `security.pam.services.swaylock` on the VM), wf-recorder rerun, fullscreen
      scanout confirmation (trace-level logs), `wayr-fetch-scenes` from the package.
- [ ] Create the GitHub release `scenes-v1` with `haussmann.splat` (from
      `~/splats/haussmann/scene.splat`) and `haussmann-license.txt`; check that
      `wayr-fetch-scenes` downloads them (the repo must be public first: assets of a
      private repo need authentication).
- [ ] README screenshots or a short GIF (3D view with panels in the scene, the 2D
      handoff).
- [ ] Make the repository public, watch the first CI run, tag `v0.1.0`.

Reference implementations to borrow from: smithay's `anvil`, **niri** (smithay-based;
xwayland-satellite, screencopy, portals, IPC) and **cosmic-comp** (smithay-based,
ext-image-copy-capture, session lock).
