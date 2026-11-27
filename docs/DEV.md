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

## Fallback: RDP

`scripts/dev-remote.sh` serves a fixed-size weston desktop over RDP (no live resize; see
the script header). Useful when waypipe isn't available on the client.

## Headless smoke test (no display at all)

```sh
weston --backend=headless --renderer=gl --socket=wayr-test --width=1280 --height=720 &
WAYLAND_DISPLAY=wayr-test cargo run -- --spawn foot &
WAYLAND_DISPLAY=wayr-test weston-screenshooter   # needs weston --debug; image is flipped
```
