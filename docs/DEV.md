# Developing wAyR

wAyR runs **nested** during development: it's a normal Wayland window inside a host
compositor, and wAyR's own clients (foot, etc.) run inside it. Resizing the host window
(e.g. a tiling resize) resizes wAyR's output, and its clients follow.

## Remote (VM with GPU, display elsewhere) — waypipe

The compositor runs and renders on the VM's GPU. waypipe forwards its window over SSH to
your desktop compositor (mango, sway, ...).

Requirements:
- `waypipe` on **both** machines, on the default `PATH` (waypipe starts the remote side
  before `nix develop`). On NixOS: `environment.systemPackages = [ pkgs.waypipe ];`,
  or `nix profile add nixpkgs#waypipe`. Keep versions close (0.10+; 0.11.x tested).

From your desktop:

```sh
waypipe --video=h264 ssh breton@<vm> -- code/rust/wAyR/scripts/run-nested.sh --spawn foot
```

**Use `--video=h264` (recommended) or `--no-gpu`; don't use plain GPU mode.** With
waypipe 0.11.3 and NVIDIA 595.x on the VM, waypipe's plain dmabuf path segfaults inside the
NVIDIA driver after a few seconds of updates (it frees a Vulkan staging buffer after diffing
our frame; see `coredumpctl list waypipe`). Both alternatives were stable for 30s+ of
continuous redraws:
- `--video=h264`: frames are encoded on the VM's GPU (NVENC) and decoded on the desktop.
  Lowest bandwidth; best for the 3D scene.
- `--no-gpu`: wAyR detects the missing linux-dmabuf and sends `wl_shm` frames via GPU
  readback. Lossless; more bandwidth.
- `--threads 1`: keeps the plain dmabuf path but avoids the crash, which is a race between
  waypipe worker threads. Draft upstream report: `docs/issues/waypipe-nvidia-dmabuf-segfault.md`.

Both ends should run the same waypipe version. MainBox pinned to the repo's nixpkgs:
`nix run github:NixOS/nixpkgs/<rev from flake.lock>#waypipe -- --video=h264 ssh ...`

(ssh re-joins and re-splits the remote command, so avoid inline `bash -c '...'` quoting.
The script `cd`s into the repo and runs `nix develop -c cargo run -- "$@"`.)

The window appears as `wAyR` (app_id `wayr`) and tiles like any other client.
Extra clients can be started from a second SSH session on the VM:
`WAYLAND_DISPLAY=wayland-N foot` (wAyR logs its socket name on startup).

Symptom `Broken pipe` in wAyR = waypipe died. At startup: usually the desktop's GPU/Vulkan
driver or a waypipe version mismatch. After a few seconds: the NVIDIA segfault above.
`WAYR_HOST_SHM=1` forces shm presentation regardless of the host.

Tips:
- `-c zstd` (`waypipe -c zstd ssh ...`) trades CPU for bandwidth on slow links.
- `RUST_LOG=info,wayr=debug` inside the quotes for more logging.
- If the VM has several GPUs, choose with `WAYR_RENDER_NODE=/dev/dri/renderD129`.

## Local (Linux desktop with a GPU)

Inside your Wayland session, from `nix develop`:

```sh
cargo run -- --spawn foot
```

Or, without a checkout, a release build from the flake (NixOS: the GPU driver comes from
`/run/opengl-driver`):

```sh
nix run github:NWoodsman/wAyR -- --spawn foot
nix run git+ssh://git@github.com/NWoodsman/wAyR -- --spawn foot   # private repo
```

The binary reads the same `~/.config/wayr/config.toml`; copy it (and the splat scene it
points to) to the machine.

### Recording footage

wAyR runs as a window in your compositor, so record that window with the host's tools.
`slurp` only picks a region; `wf-recorder` (wlroots screencopy) does the recording:

```sh
wf-recorder -g "$(slurp)" -f wayr.mp4                     # drag over the wAyR window
wf-recorder -g "$(slurp)" -c h264_nvenc -f wayr.mp4       # encode on an NVIDIA GPU
```

Stop with Ctrl+C. Fullscreen the wAyR window first for clean 1080p/1440p footage.

## Standalone (DRM backend)

wAyR drives a GPU and monitor itself when started from a text console (no
`WAYLAND_DISPLAY`; or force it with `--backend drm`). It needs an **active local
session**: log in on a TTY with the keyboard attached to the machine, not over SSH.

```sh
# on the console (Ctrl+Alt+F2), in the repo:
nix develop -c cargo run --release -- --spawn 'waybar & foot' > ~/wayr-drm.log 2>&1
```

- The log goes to a file because the console is hidden while wAyR runs; read it over SSH.
- **Ctrl+Alt+BackSpace** quits. **Ctrl+Alt+F1…F12** switch consoles (wAyR pauses and
  resumes when you come back).
- GPU: the boot GPU if it can render and drives a connected monitor, else the first GPU
  that does. Override with `--drm-device /dev/dri/cardN`; pick the output with
  `--drm-connector HDMI-A-1` and the mode with `--drm-mode 3840x2160@60` (or `[drm]` in
  the config). Candidates are logged; `RUST_LOG=info,wayr=debug` also lists the modes.
- No 60 Hz at 4K? The driver only lists modes the HDMI link can carry. On LG TVs, enable
  *HDMI Ultra HD Deep Colour* for that input, and use an HDMI 2.0+ (18 Gbit/s) cable.
- Keyboard layout: `XKB_DEFAULT_LAYOUT` / `XKB_DEFAULT_VARIANT` / `XKB_DEFAULT_OPTIONS`.
- In Navigate, the first click captures the mouse for mouselook; Escape frees it.

## Fallback: RDP

`scripts/dev-remote.sh` serves a fixed-size weston desktop over RDP (no live resize; see
the script header). Useful when waypipe isn't available on the client.

## Headless tests (no display at all)

`scripts/headless-test.sh` runs the smoke tests in one go (IPC, sandboxed globals,
output power and wake on input, windows, Tab focus cycling, screencopy) and prints
`ok` / `FAIL` per check:

```sh
nix develop -c nix shell nixpkgs#sway nixpkgs#grim nixpkgs#wlopm nixpkgs#foot nixpkgs#wf-recorder \
  -c scripts/headless-test.sh
```

It needs a GPU render node (wAyR renders with GLES even when the host is headless),
so it isn't part of CI. The manual recipe below is for anything else.

Headless **sway** is the most useful host: it supports virtual keyboards and pointers, so
shortcuts and clicks can be scripted, and `grim` captures the right way up.

```sh
nix shell nixpkgs#sway nixpkgs#grim
export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
export XDG_STATE_HOME=$(mktemp -d)        # keep test rostrums out of ~/.local/state
sway -c /dev/null &                        # prints nothing; find its socket in $XDG_RUNTIME_DIR
export WAYLAND_DISPLAY=wayland-N
cargo run -- --spawn 'waybar & foot' &
cargo run --example keys -- move:640,400 alt+f sleep:1200 click:38,15 sleep:1500
grim shot.png
```

- `examples/keys.rs` injects input with a **real US keymap** (zwp_virtual_keyboard_v1) and a
  virtual pointer (zwlr_virtual_pointer_v1). Steps: `ctrl+shift+2`, `right:800` (hold),
  `sleep:500`, `move:X,Y`, `click:X,Y`. Run all pointer steps in **one** invocation: the
  pointer exists only while it runs, and the host seat loses its pointer when it exits.
- Don't use `wtype` (its synthetic keymap has no real modifiers, and keys arrive at
  made-up positions) or `wlrctl` (a new pointer per command never reaches wAyR).
- `WLR_RENDERER=pixman` makes wAyR present via wl_shm; `WLR_RENDERER=gles2
  WLR_RENDER_DRM_DEVICE=/dev/dri/renderD128` exercises the dmabuf path instead.
- Seed a rostrum layout with a scene file (here without a splat scene):
  `printf '[[rostrum]]\nnumber = 1\nposition = [0.0, 1.6, 0.0]\nyaw = 0.0\npitch = 0.0\nlayout = "row"\n' >
  $XDG_CONFIG_HOME/wayr/scenes/no-scene.toml`.

Weston also works as a host for rendering checks, but has no virtual input:

```sh
weston --backend=headless --renderer=pixman --socket=wayr-test --width=1280 --height=720 --debug &
WAYLAND_DISPLAY=wayr-test cargo run -- --spawn foot &
WAYLAND_DISPLAY=wayr-test weston-screenshooter   # image is flipped vertically
```

`--renderer=pixman` matters: the default headless renderer may be a no-op one that can't
take screenshots. Screenshots also wait for a repaint, so keep something animating
(`es2gears_wayland`) or the capture hangs.

## Waybar

wAyR speaks `ext/workspaces` (rostrums) and `wlr/taskbar`; the `sway/*` modules need
sway's IPC and stay disabled. Each rostrum's workspace is named by its number and
layout (`2 tile`) and renamed when Ctrl+L or a config reload changes it, so `{name}`
shows both. A minimal config:

```json
{ "position": "top",
  "modules-left": ["ext/workspaces", "wlr/taskbar"],
  "modules-right": ["idle_inhibitor", "clock"],
  "ext/workspaces": { "format": "{name}", "on-click": "activate" },
  "wlr/taskbar": { "format": "{title}", "on-click": "activate" } }
```
