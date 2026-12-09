# wAyR

A 3D spatial Wayland compositor. wAyR puts each application window on a panel in a 3D
scene, set against a panoramic image or a Gaussian-splat capture. You fly between
numbered viewpoints called **rostrums**. When you want an ordinary desktop, one key
flies the camera onto a window and hands it over as a plain 2D window, which can be
scanned out directly on the DRM backend.

Built on [smithay](https://github.com/Smithay/smithay) 0.7, with a custom OpenGL ES 3
scene pass written with [glow](https://github.com/grovesNL/glow).

- **Two backends:** *nested*, a window inside another Wayland compositor (local, or
  remote through waypipe), and *DRM*, standalone on a GPU and monitor from a text console.
- **Three layouts per rostrum:** `free` (windows stay where you place them), `tile` (a
  sphere of tiles around the viewpoint), and `row` (side-by-side rows around you).
- **Two 3D input modes:** *Navigate* (WASD and mouselook, apps get no input) and
  *Insert* (the keyboard goes to the focused panel and the pointer is projected onto it).
- **Persistent state:** rostrum poses and each window's rostrum, size and placement are
  saved and restored across restarts.
- **Waybar works** through `ext-workspace` (one workspace per rostrum) and
  `wlr-foreign-toplevel` (taskbar).

New here? [Typical workflow](#typical-workflow) walks through a first session.
Design notes are in [`docs/PLAN.md`](docs/PLAN.md), and the development workflow is in
[`docs/DEV.md`](docs/DEV.md).

## Status

wAyR is **early software** (0.1). It is usable as a daily session, with lock screens,
idle blanking, screenshots and screen sharing, X11 apps through xwayland-satellite, and
input methods. Known limitations:

- **One output.** Only the first connected monitor is used. Multiple monitors (one wide
  view across them) and hotplug are planned.
- **Tested mostly on NVIDIA.** Development has been on an NVIDIA GPU, and nested in sway.
  Reports from AMD and Intel are welcome.
- **Explicit sync** (`[drm] explicit_sync`) is experimental and off by default.
- **Portal file choosers** open centered in front of you, not in front of the window that
  asked for them (no `xdg-foreign` yet).
- **Splat scenes** cost a lot of GPU time per frame (12–19 ms on the test machine). Use a
  panorama or `scene = "none"` on weaker GPUs or on battery.
- No HDR, VRR or tearing control, touchpad gestures, or tablet support yet.

---

## Dependencies

### Rust

- Stable Rust, pinned by [`rust-toolchain.toml`](rust-toolchain.toml). The crate uses
  **edition 2024** and let-chains, so you need Rust 1.88 or newer.
- Main crates: `smithay` (Wayland server, EGL/GLES, DRM/GBM, libinput, libseat, udev),
  `smithay-client-toolkit` (for the nested backend's connection to the host), `glow`
  (raw GL), `glam` (math), `image` (PNG/JPEG panoramas), `half` (f16 packing for splats),
  `notify` (config hot-reload), `toml`/`serde`, `clap`, `tracing`.

### Native libraries

smithay links against some of these and `dlopen()`s others at runtime:

| Purpose | Libraries |
|---|---|
| Wayland and input | `wayland`, `libxkbcommon`, `libinput`, `udev`, `seatd` (libseat) |
| Graphics | `libdrm`, `libgbm`, `libglvnd` (libEGL / libGLESv2), `pixman` |
| Build | `pkg-config`, a C compiler (gcc or clang) |

### Runtime

- A GPU and driver with **EGL and OpenGL ES 3.0**. Development has been on NVIDIA.
  Some features are used only when the driver offers them:
  `GL_OES_EGL_image_external` (some dmabufs), `GL_EXT_texture_filter_anisotropic`, and
  `GL_EXT_disjoint_timer_query` (splat pass timing).
- **Nested:** a Wayland host compositor (e.g. sway or mango). If you
  run remotely, install `waypipe` 0.10+ on both machines.
- **DRM:** an active local session through logind or seatd.
- An xcursor theme. Adwaita is the default, and a built-in arrow is used if no theme loads.
- Optional clients: `foot` (the default terminal), `rofi` (the default launcher), `waybar`.

---

## Installation

### With Nix (recommended)

Run a release build without a checkout:

```sh
nix run github:NWoodsman/wAyR -- --spawn foot
```

Or build it from a checkout:

```sh
nix build            # result/bin/wayr
```

See [The Nix flake](#the-nix-flake) below for what the package and dev shell contain.

### With Cargo (any distribution)

Install the native libraries listed above (on most distributions, the `-dev`/`-devel`
packages), then:

```sh
git clone https://github.com/NWoodsman/wAyR.git
cd wAyR
cargo build --release
./target/release/wayr --spawn foot
```

When run inside the checkout, rustup picks up `rust-toolchain.toml` and installs the
pinned stable toolchain on its own. wAyR loads EGL and GLES at runtime, so
`libEGL.so.1` and `libGLESv2.so.2` must be on the loader path. Distribution Mesa and
NVIDIA packages already put them there.

### Arch Linux

```sh
sudo pacman -S --needed base-devel git rustup pkgconf \
    wayland libxkbcommon libinput systemd-libs seatd \
    libdrm mesa libglvnd pixman adwaita-cursors foot
rustup default stable

cargo install --locked --git https://github.com/NWoodsman/wAyR.git
wayr --spawn foot
```

`systemd-libs` provides libudev. `mesa` provides libgbm and the Mesa EGL/GLES drivers.
On NVIDIA, also install `nvidia-utils` (or `nvidia-open` with it) and enable DRM KMS
(`nvidia_drm.modeset=1`, the default on current drivers). `waybar`, `rofi` and
`waypipe` are in the official repositories too.

### Debian (13 "trixie" or newer) and Ubuntu (24.04 or newer)

```sh
sudo apt install build-essential git curl pkg-config \
    libwayland-dev libxkbcommon-dev libinput-dev libudev-dev libseat-dev \
    libdrm-dev libgbm-dev libegl-dev libgles-dev libpixman-1-dev \
    adwaita-icon-theme foot

# Distribution rustc is too old for edition 2024 on Debian 12 and some Ubuntu releases;
# use rustup instead.
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"

cargo install --locked --git https://github.com/NWoodsman/wAyR.git
wayr --spawn foot
```

On Debian 12 "bookworm" the same packages exist, but use rustup as shown, since the
distribution's Rust 1.63 can't build edition 2024. For NVIDIA, use the proprietary
driver packages (`nvidia-driver` from non-free) with `nvidia-drm.modeset=1`.

### Notes for both

- `cargo install` puts the binary in `~/.cargo/bin/wayr`. Make sure that directory is
  on your `PATH`, or copy the binary to `/usr/local/bin`. To update, run the same
  command again with `--force`.
- If you only have SSH access to the repository, use
  `--git ssh://git@github.com/NWoodsman/wAyR.git`.
- **Standalone (DRM) sessions** need a seat manager. systemd-logind (the default on
  Arch, Debian and Ubuntu) works without extra setup when you log in on a local TTY.
  If you use seatd instead, enable `seatd.service` and add yourself to the `seat` group.
- Without the Nix wrapper, set the cursor theme yourself if the default doesn't load:
  `XCURSOR_THEME=Adwaita XCURSOR_SIZE=24 wayr`.

### Running

```sh
wayr [--backend auto|nested|drm] [--view 3d|2d] [--spawn CMD] [--config PATH]
     [--drm-device /dev/dri/cardN] [--drm-connector HDMI-A-1] [--drm-mode 3840x2160@60]
```

- `--backend auto` (the default) runs nested when `WAYLAND_DISPLAY` is set, and
  standalone on DRM when it isn't.
- `--spawn` runs a shell command as a client once the compositor is up, e.g.
  `--spawn 'waybar & foot'`. wAyR logs its socket name, so you can start more clients
  with `WAYLAND_DISPLAY=wayland-N foot`.
- **Standalone:** start wAyR from a TTY on the machine itself, not over SSH.
  `Ctrl+Alt+BackSpace` quits, and `Ctrl+Alt+F1…F12` switch consoles.
- **Remote:** `waypipe --video=h264 ssh host -- path/to/wAyR/scripts/run-nested.sh --spawn foot`.
  [`docs/DEV.md`](docs/DEV.md) explains why to use `--video=h264` or `--no-gpu` on NVIDIA.

### As a login session

`wayr-session` runs wAyR as a full session: it sets `XDG_CURRENT_DESKTOP=wAyR`, logs to
the journal, restarts wAyR after a crash, and (through `wayr --session`) hands the
session environment to systemd and D-Bus and starts `wayr-session.target`, so portals
and user services work. Display managers find it as **wAyR** (`wayr.desktop`).

On NixOS, with the flake as an input:

```nix
{ imports = [ wayr.nixosModules.default ]; programs.wayr.enable = true; }
```

and in home-manager, `imports = [ wayr.homeManagerModules.default ];` with
`programs.wayr.settings` written to `~/.config/wayr/config.toml`.

### Scripting

`wayr msg` talks to the running compositor over `$WAYR_SOCKET` (JSON replies):

```sh
wayr msg windows            # id [rostrum, index], app_id, title, focused
wayr msg rostrum 3          # fly to rostrum 3
wayr msg layout row         # or cycle / free / tile
wayr msg focus firefox      # by app id, or: wayr msg focus 2 1
wayr msg view 2d            # toggle / 2d / 3d
wayr msg exec foot -e htop
wayr msg power off          # display off (DPMS on DRM); input or `power on` wakes it
```

### Idle, lock and screen off

wAyR supports `ext-idle-notify`, `ext-session-lock` and `wlr-output-power-management`,
so swayidle, swaylock and `wlopm` work as they do on sway. For example, in `[startup]`:

```sh
swayidle -w timeout 300 'swaylock -f' \
            timeout 600 'wayr msg power off' resume 'wayr msg power on' \
            before-sleep 'swaylock -f'
```

Any key or pointer motion also turns the display back on.

Sandboxed clients (Flatpak, through `security-context-v1`) can't capture the screen,
read the clipboard in the background, list windows, act as an input method, lock the
session or turn the display off.

### Configuration

Copy [`docs/config.example.toml`](docs/config.example.toml) to
`~/.config/wayr/config.toml`. Every key is optional, and the comments in the example
document each one. The file is reloaded as soon as you save it. If it has an error, the
error is logged and the previous configuration stays in effect.

`config.toml` is app configuration only, and wAyR never writes it. Everything tied to a
scene lives in that scene's own file, `~/.config/wayr/scenes/<hash>.toml`, where
`<hash>` is the first 16 hex digits of the scene file's SHA-256:

- `[placement]`: where the scene sits in the world (up, origin, position, yaw, scale).
  Edit it there; changes apply live.
- `[[rostrum]]` and `[[panel]]`: rostrums bound at runtime and saved window positions,
  written by wAyR. Each scene keeps its own layout, so switching scenes doesn't put
  your windows where they were in another scene.

A scene shown for the first time gets a new file, with its placement seeded from
`[environment.splat]` or the downloaded scene. Without a splat scene, the state goes in
`no-scene.toml`. Rostrums and panels from older versions (`~/.local/state/wayr/`) move
into the first scene file automatically.

### Keyboard and mouse

wAyR has three input states. **Navigate** (3D, the default) moves the camera and
arranges panels; keys never reach apps. **Insert** (3D) sends the keyboard to the
focused panel. **2D** is an ordinary flat desktop. The 32-pixel top-left corner of the
screen is a hot corner that always belongs to wAyR.

**Navigate: moving and looking**

| Shortcut | Action |
|---|---|
| `W` `A` `S` `D` or arrow keys | Move forward, left, back, right |
| `E` / `Q` | Move up / down |
| `Shift` (held) | Move faster |
| Mouse | Look around (once the pointer is captured) |
| Click | First click: capture the pointer. After that: focus the panel under the reticle |
| `Esc` | Release the pointer and the keyboard to the host (click to capture again) |

**Navigate: panels and rostrums**

| Shortcut | Action |
|---|---|
| `I` | Enter Insert on the focused panel |
| `Tab` / `Shift+Tab` | Turn to and focus the next / previous panel on this rostrum |
| `Ctrl+1` … `Ctrl+0` | Fly to rostrum 1–10 |
| `Ctrl+Shift+1` … `Ctrl+Shift+0` | Bind rostrum 1–10 to the current view |
| `Ctrl+L` | Cycle this rostrum's layout: free → tile → row. Each layout remembers where it put each panel, so cycling back returns them there |
| `Ctrl+drag` | Free: carry the panel under the reticle with your view; it stays where you let go. Row: move the panel along the row; the others make room, and the new order is saved |
| `Ctrl+wheel` | Panel width (scroll up to grow) |
| `Ctrl+Shift+wheel` | Panel height (scroll up to grow) |
| `Shift+Alt+wheel` | Free: push the panel away or pull it closer. Tile and row: grow or shrink the whole rostrum's sphere, so all its panels move straight out or in (tiles stop before they'd overlap). Scroll up to pull in |
| `Alt+\` | Open a terminal |
| `Alt+Enter` | Open the launcher |
| `Alt+Backspace` | Close the panel under the reticle |
| `Alt+F` | Switch to 2D |
| `Ctrl+Shift+R` | Reset the workspace: keep rostrum 1, unbind the others, gather every window at rostrum 1 |

The wheel shortcuts act on the panel under the reticle, or the focused panel if there
isn't one.

**Insert**

| Shortcut | Action |
|---|---|
| Keys, mouse on the panel | Go to the app |
| `Alt+I` | Back to Navigate |
| Double click in the hot corner or off the panel | Back to Navigate |
| `Alt+Tab` / `Alt+Shift+Tab` | Next / previous panel |
| `Alt+F` | Switch to 2D |

**2D**

| Shortcut | Action |
|---|---|
| Keys and mouse | Go to the window, as on any desktop |
| `Alt+Tab` / `Alt+Shift+Tab` | Show the next / previous window (any rostrum) |
| `Alt+F` | Back to 3D |
| Double click in the hot corner | Back to 3D |

You can rebind the keys under `[bindings.*]` in the config; the mouse gestures (click,
`Ctrl+drag` and the wheel combos) are fixed. Every bindable action has a key, so wAyR
can be used without a mouse; only carrying, resizing and pushing panels need one.

If camera motion makes you uncomfortable, set `reduced_motion = true` under `[camera]`:
rostrum flights, the 2D handoff and layout reflows then happen instantly. `Alt+F` then
gives you a flat 2D desktop, and `Alt+Tab` moves between windows without going back
to 3D.

### Environment variables

| Variable | Effect |
|---|---|
| `RUST_LOG` | Log filter (default `info`; try `info,wayr=debug`) |
| `WAYR_PANORAMA` / `WAYR_SPLAT` | Override the configured panorama / splat file |
| `WAYR_RENDER_NODE` | Render node for the nested backend, e.g. `/dev/dri/renderD129` |
| `WAYR_HOST_SHM=1` | Nested: present through `wl_shm` instead of dmabuf |
| `WAYR_LAUNCHER`, `TERMINAL` | Default launcher / terminal commands |
| `WAYR_NO_SHORTCUTS_INHIBIT` | Don't inhibit the host's shortcuts |
| `XKB_DEFAULT_LAYOUT` etc. | Keyboard layout, when `[input.keyboard]` leaves it unset |

---

## Typical workflow

This walks through a first session with a Gaussian splat of your own.

### 1. Decide where to run it

- **Inside your current Wayland desktop** (sway, Hyprland, GNOME, …): wAyR opens as a
  window. This is the easiest place to start.
- **Standalone on a text console** (`Ctrl+Alt+F3`, log in): wAyR takes the whole
  monitor. `Ctrl+Alt+BackSpace` quits.

The same command works in both; wAyR picks the backend on its own.

### 2. Point wAyR at your splat

`.ply` (3DGS training output) and `.splat` files work. Create
`~/.config/wayr/config.toml`:

```toml
[environment.splat]
path = "~/splats/myscene.ply"
up = [0.0, -1.0, 0.0]   # COLMAP default; fix later if the scene is tilted
scale = 1.0             # scene units → meters; fix later
```

For a quick try without a config file, set `WAYR_SPLAT=~/splats/myscene.ply` instead.

### 3. Launch it

```sh
nix run github:NWoodsman/wAyR -- --spawn foot
```

The first run builds for a few minutes. Large splats load in the background, so the
scene can appear a moment after the window does. If something looks wrong, run with
`RUST_LOG=info,wayr=debug` and keep the output.

### 4. Get your bearings

- **Click** once to capture the mouse, then **mouse** to look around.
- **WASD** moves, **E/Q** go up and down, and holding **Shift** goes faster.
- **Esc** gives the mouse back to your desktop.

### 5. Level and size the scene

Captures come in arbitrary orientations and units, so your scene will probably start
tilted or the wrong size. The first time it's shown, wAyR creates a scene file for it:

```sh
sha256sum ~/splats/myscene.ply | cut -c1-16   # → ~/.config/wayr/scenes/<that>.toml
```

Edit its `[placement]` section with wAyR visible; changes apply as soon as you save:

| Key | What it does |
|---|---|
| `up` | The scene's up direction. If the floor is a wall, try `[0,1,0]`, `[0,0,1]` and so on |
| `scale` | Scene units to meters. A room should feel room-sized, with panels 0.9 m tall |
| `origin` | A point in scene units, such as the middle of the floor |
| `position` | Where `origin` lands, in meters (eye height is about 1.6) |
| `yaw` | Turns the scene around the vertical axis |

The placement keys in `config.toml` only seed this file the first time; after that,
edit the scene file.

### 6. Open some windows

- **`Alt+\`** opens a terminal, and **`Alt+Enter`** opens the launcher (rofi).
- **`I`** types into the focused panel. **`Alt+I`** goes back to moving around.
- **`Alt+Backspace`** closes the panel under the reticle, and its saved place is
  forgotten.

### 7. Arrange them

- **`Ctrl+L`** cycles the layout: free → tile → row.
- **`Ctrl+drag`** carries a panel in free mode, or reorders it in row mode.
- **`Ctrl+wheel`** and **`Ctrl+Shift+wheel`** change a panel's width and height.
- **`Shift+Alt+wheel`** pushes a panel away or pulls it closer in free mode. In tile and
  row it grows or shrinks the whole sphere.
- **`Ctrl+Shift+1`…`0`** saves the current view as a rostrum, and **`Ctrl+1`…`0`** flies
  back to it.
- **`Alt+F`** flies onto the focused window and switches to a flat 2D desktop. `Alt+F`
  again goes back.

### 8. Quit and come back

Quit with `Ctrl+Alt+BackSpace` standalone, or close the window if you're running nested.
Run the same command again: your rostrums, and the windows that were open when you quit,
come back where they were.

If the scene is too slow, set `occlude_panels = false` under `[environment.splat]`.
Splats are the heaviest part of a frame.

---

## The renderer

### Overview

Smithay's `GlesRenderer` owns the EGL context, imports client buffers (shm and dmabuf),
and draws 2D elements. wAyR's 3D pass (`src/render/`) runs **inside that same GL
context** with raw `glow` calls. The pass saves the GL state Smithay depends on and
restores it afterwards, so Smithay can keep drawing on top.

Each frame is built in two layers (`src/backend/frame.rs`):

1. **Scene (3D):** environment, splats, panels, popups, outlines, reticle. Our GL code
   draws these into our own framebuffer.
2. **Overlay (2D):** the cursor and layer-shell surfaces (the HUD, e.g. Waybar), drawn
   as ordinary Smithay render elements over the scene. In 2D view this layer is the whole
   frame: the shown window plus its layers.

Both backends share this code. They differ only in how a finished frame reaches the
screen (see [Presentation](#presentation)).

### Panels

Each window's surface tree (the toplevel plus its subsurfaces) is composited into a
**cached texture per window**, at the output scale. Popups get their own textures.
Every cached texture gets a full **mip chain** and is sampled trilinearly with
anisotropic filtering, so text stays readable on panels viewed at an angle or from a
distance. The panel shader writes premultiplied alpha. XRGB buffers are drawn opaque,
and dmabufs that can only be sampled as `GL_TEXTURE_EXTERNAL_OES` get their own shader
variant.

Each panel is a world-space unit quad with a model matrix that comes from its rostrum's
layout (`src/scene/layout.rs`). When a window's target pose changes, the panel tweens
there. Quads are sorted far to near so translucent pixels blend correctly. Popups float
in front of their panel and cast a soft shadow onto it. Focus and aim borders are
screen-space strokes with antialiased edges and a constant pixel width.

Smithay's framebuffers have no depth attachment, so the scene is drawn into our own
**4× MSAA** framebuffer (color + depth). It is resolved to a single-sample texture and
then blitted, flipped vertically, into Smithay's target.

### Environment: panoramas

The background is an **equirectangular** image (PNG or JPEG, downscaled to fit the GL
texture limit). A full-screen triangle rebuilds each pixel's view ray from the inverse
rotation-only view-projection, so the environment sits at infinity and only turns with
the camera. Without a configured image, a generated test pattern is drawn (a red marker
shows forward, −Z).

World convention: right-handed, **Y up, −Z forward, units in meters**.

### Environment: Gaussian splats

**The default scene.** Run `wayr-fetch-scenes` (from a checkout:
`scripts/fetch-scenes.sh`) once to download the default scene, an empty Parisian
apartment room (96 MB), into `~/.local/share/wayr/scenes/haussmann/`. wAyR uses it
whenever the config has no `[environment.splat]` table. `[environment] scene = "none"`
turns it off. The scene is licensed **CC BY-NC 4.0** (non-commercial use only), not
under wAyR's license; see [`CREDITS.md`](CREDITS.md). Your own captures go in
`[environment.splat]`.

wAyR can draw a 3D Gaussian Splatting capture instead of (or over) the panorama
(`src/splat/`, `src/render/splat.rs`):

- **Formats:** `.ply` (INRIA 3DGS training output, SH degree 0) and `.splat`
  (antimatter15's 32-byte records). A file loads on a background thread. Changing
  `path` in the config loads the new scene without blocking the compositor.
- **GPU layout:** every splat is packed into two `RGBA32UI` texels: position as f32 bits,
  RGBA8 color, and the 3D covariance as six f16 values. This works on plain GLES 3.0
  with no SSBOs or compute shaders.
- **Drawing (EWA splatting):** instanced screen-space quads. The vertex shader projects
  each 3D covariance to a 2D ellipse, the fragment shader evaluates the Gaussian, and the
  results are blended back to front with premultiplied "over".
- **Sorting:** a worker thread orders splats by **distance from the camera position**,
  not by view depth. Turning the camera never needs a re-sort; one runs only after the
  camera has moved a set distance. The draw order is a per-instance `uint` attribute.
- **Placement:** captures come in arbitrary units and orientations. `up`, `origin`,
  `position`, `yaw` and `scale` in `[environment.splat]` level the scene and convert it
  to meters. All of them except `path` apply live.
- **Occlusion:** with `occlude_panels = true`, nearer splats hide panels, so windows can
  sit *inside* the scene. A depth-only pre-pass of the panels splits the splats into two
  passes: splats behind the nearest panel are drawn before the panels and splats in front
  after them. Panels are drawn exactly at the pre-pass depths (`LEQUAL`). The Insert-mode
  panel and its popups are always drawn last, so the window you are typing into is never
  hidden.
- If the driver supports `GL_EXT_disjoint_timer_query`, the average GPU time of the
  splat pass is logged every 120 frames.

### Visibility throttling

Panels outside the view frustum (widened slightly at the sides) stop getting frame
callbacks, are configured as `suspended`, and leave the output (`src/visibility.rs`).
Apps behind you therefore stop rendering. A watchdog callback about once a second keeps
clients that block on a frame callback from stalling.

### Presentation

- **Nested** (`src/backend/nested.rs`): wAyR renders offscreen on its own render node
  (GBM + EGL) into a swapchain of opaque XRGB8888 dmabufs, preferring the LINEAR
  modifier, and sends them to the host with `zwp_linux_dmabuf_v1` and buffer damage.
  Frames are paced by host frame callbacks. If the host has no linux-dmabuf (e.g.
  `waypipe --no-gpu`), each frame is read back and sent as `wl_shm` instead. The host's
  window size drives wAyR's output mode, so tiling resizes reach its clients. wAyR
  always draws its own cursor.
- **DRM** (`src/backend/drm.rs`): smithay's `DrmCompositor` on one output. The 3D scene
  is a single full-screen element, with the cursor and HUD as normal elements on top. In
  2D view, the shown window can be placed on a hardware plane (**direct scanout**).

### 3D and 2D views

`Alt+F` flies the camera until the focused panel exactly fills the view, then switches
to plain 2D (`src/desktop2d.rs`). Only that window is rendered, it gets ordinary desktop
input, and the 3D pass is skipped. A window of any other size is resized to fill the
screen (its panel grows or shrinks during the fly-in) and gets its size back when you
leave 2D. Pressing `Alt+F` again switches back at the
same framing and flies the camera back to where it was.

---

## The Nix flake

[`flake.nix`](flake.nix) targets `x86_64-linux` and `aarch64-linux`. Its inputs are
`nixpkgs` (unstable), `flake-utils`, and `rust-overlay`. The Rust toolchain comes from
`rust-toolchain.toml` through `rust-bin.fromRustupToolchainFile`, so Nix and rustup
builds use the same compiler.

### `packages.default` / `packages.wayr`

A release build with `buildRustPackage`, using `Cargo.lock`. Tests are skipped
(`doCheck = false`) because they need a GPU. The binary is wrapped with `makeWrapper` so
it runs on any NixOS machine:

- `LD_LIBRARY_PATH` gets the runtime libraries (wayland, libxkbcommon, libinput, udev,
  seatd, libdrm, libgbm, libglvnd, pixman). EGL/GLES are `dlopen()`ed, and on NixOS
  libglvnd finds the actual driver in `/run/opengl-driver`.
- `XCURSOR_PATH` gets the Adwaita icon theme, with `XCURSOR_THEME=Adwaita` and
  `XCURSOR_SIZE=24` as defaults you can override.

```sh
nix run github:NWoodsman/wAyR -- --spawn foot
nix run git+ssh://git@github.com/NWoodsman/wAyR -- --spawn foot   # private repo access
```

On non-NixOS systems the wrapped binary still needs a GPU driver that libglvnd can find.
[nixGL](https://github.com/nix-community/nixGL) is the usual workaround.

### `devShells.default`

`nix develop` (or `direnv allow`, since `.envrc` is `use flake`) provides:

- **Toolchain:** the pinned Rust (with `rustfmt`, `clippy`, `rust-src`, `rust-analyzer`),
  `pkg-config`, `clang`, `mold`, `cargo-watch`, `cargo-nextest`.
- **Test clients:** `foot`, `weston` (weston-terminal), `waybar`, `rofi`.
- **Debugging:** `wayland-info`, `wlr-randr`, `wev`, `drm_info`, `mesa-demos`
  (eglinfo, es2gears), `renderdoc`, `apitrace`, `tracy`, `glslang` (to validate the
  GLSL ES shaders).
- **Environment:** `LD_LIBRARY_PATH` for the runtime libraries, `LIBCLANG_PATH`,
  `RUST_SRC_PATH`, `RUST_BACKTRACE=1`, the Adwaita cursor theme, and `RUST_LOG=info`
  unless you already set `RUST_LOG`.

`scripts/run-nested.sh` changes into the repo and runs `nix develop -c cargo run -- "$@"`,
which makes it a convenient remote command for waypipe.

### `formatter`

`nix fmt` runs `nixpkgs-fmt`.

---

## Repository layout

```
src/
  main.rs            CLI, backend selection, event loop, signal handling
  backend/           nested (host Wayland client), drm (standalone), frame (shared frame building)
  render/            GLES 3 scene pass, panorama, splat renderer, shaders
  splat/             splat file loading, GPU packing, back-to-front sorting
  scene/             camera, view/input modes, layout geometry (free/tile/row)
  handlers/          smithay protocol handlers (xdg-shell, layer-shell, fractional scale, ...)
  protocols/         ext-workspace and wlr-foreign-toplevel for Waybar
  input.rs           input routing for Navigate / Insert / 2D
  rostrum.rs         numbered viewpoints and their persistence
  layout.rs          applies layouts to windows, tweens, push/pull
  panel_store.rs     saved per-app panel placement
  desktop2d.rs       3D ⇄ 2D transitions
  visibility.rs      off-screen throttling
  config.rs          TOML config with hot reload
examples/keys.rs     virtual keyboard/pointer for headless input tests
docs/                design plan, dev guide, example config
```

---

## License

wAyR is licensed under the [Apache License, Version 2.0](LICENSE).

Scenes downloaded by `wayr-fetch-scenes` (`scripts/fetch-scenes.sh`) are not part of
wAyR and keep their own licenses; see [`CREDITS.md`](CREDITS.md). The default scene is
CC BY-NC 4.0: free for non-commercial use only.
