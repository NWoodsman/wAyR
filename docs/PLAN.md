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
- **Push/pull (free layout only):** `Shift+Alt+wheel` in Navigate moves the aimed (or
  focused) panel along the line from the camera through it, 10% of its distance per notch
  (0.3–50 m), keeping its orientation; scrolling up pulls it closer. Tile and row panels
  are placed by their layout and ignore it.
- **Carry (free layout only):** `Ctrl+left drag` in Navigate grabs the panel under the
  reticle. While held, the grabbed point stays on the center ray at its grab distance and
  the panel faces the camera square-on (normal along the ray, no roll), so mouselook and
  movement carry it; no tween, and its border follows. Releasing leaves it there. Escape,
  Insert, 2D or a layout switch ends the drag.
- **Rebinding a rostrum** (`Ctrl+Shift+N`) moves its anchor to the current camera pose, and
  its panels tween along with it.
- **Tweens:** time-based, with lerp for positions, slerp for rotations, and easing
  (cubic in/out). Rostrum jumps use the same tween on the camera. All tweens use a
  monotonic clock and run in the frame callback, so they're frame-rate independent.
- **Frame callbacks / visibility:** see 2.3.1. Panels outside the frustum are hidden
  (no callbacks, `suspended`, low-rate watchdog).

### 2.6 Config
TOML at `$XDG_CONFIG_HOME/wayr/config.toml`, hot-reloaded with `notify`. User-written,
**never rewritten by the compositor**. Rostrums can be seeded in config. Runtime rebinds are
stored separately in `$XDG_STATE_HOME/wayr/state.toml`, and state overrides config.

**Saved panels** (`$XDG_STATE_HOME/wayr/panels`): each window's rostrum, size factor and
placement (free pose or tile), keyed by app id and the title it opened with. A window
that opens claims the first unclaimed entry for its app id (same title preferred) and
goes back where it was; a `[[rule]]` rostrum still wins. Written at most once a second
and on exit; the 100 most recently used entries are kept. **Reset workspace**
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
- Host redistributable scenes as **GitHub Release assets**; `scripts/fetch-scenes.sh`
  downloads them into `~/splats/` and verifies SHA-256 checksums.
- `CREDITS.md` lists each scene's author, source URL, license (and license URL), and any
  changes made (conversion, cropping, reorientation), as CC BY 4.0 requires. Keep the
  original `license.txt` beside each scene.
- First candidate: "Lego T-rex" by Olli Huttunen (https://superspl.at/scene/a39abad1),
  CC BY 4.0, and "SLC Back Alley" by dillthebill (https://superspl.at/scene/1194c3b9),
  CC BY 4.0 (3M splats, 707 MB; already in meters). The Mip-NeRF 360 / Deep Blending mirrors used in testing have unclear
  redistribution terms; don't ship them without checking.
- Local reference assets live in `ref/` (git-ignored).
