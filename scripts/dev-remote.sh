#!/usr/bin/env bash
# Run wAyR nested inside a headless weston that serves an RDP desktop.
# For developing over SSH with no local display.
#
#   On the VM (inside `nix develop`):  scripts/dev-remote.sh --spawn foot
#   On your machine:                   ssh -L 13389:localhost:3389 <user>@<vm>
#   Then connect an RDP client to:     localhost:13389
#     sdl-freerdp /v:localhost:13389 /cert:ignore /sec:tls /u:dev /p:dev /smart-sizing
#
# Size: weston's RDP frontend ignores client resize requests, so the desktop is a fixed
# WAYR_RDP_WIDTH x WAYR_RDP_HEIGHT (default 1920x1080) and the client is forced to it.
# Use `/smart-sizing` to scale it into your client window, or set the size to match your
# window or monitor (e.g. WAYR_RDP_WIDTH=2560 WAYR_RDP_HEIGHT=1440 with `/f`).
#
# weston's RDP backend has no authentication, so it only listens on 127.0.0.1.
# The SSH tunnel is the access control. Extra args are passed to `cargo run --`.
set -euo pipefail

PORT="${WAYR_RDP_PORT:-3389}"
WIDTH="${WAYR_RDP_WIDTH:-1920}"
HEIGHT="${WAYR_RDP_HEIGHT:-1080}"
HOST_SOCKET="wayr-rdp-host"
TLS_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/wayr/rdp-tls"

if [[ ! -f "$TLS_DIR/key.pem" ]]; then
  mkdir -p "$TLS_DIR"
  chmod 700 "$TLS_DIR"
  openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=wayr-dev" \
    -keyout "$TLS_DIR/key.pem" -out "$TLS_DIR/cert.pem" 2>/dev/null
  echo "generated RDP TLS certificate in $TLS_DIR"
fi

unset DISPLAY
WAYLAND_DISPLAY= weston \
  --backend=rdp --renderer=gl --shell=kiosk --no-resizeable \
  --socket="$HOST_SOCKET" --address=127.0.0.1 --port="$PORT" \
  --width="$WIDTH" --height="$HEIGHT" \
  --rdp-tls-cert="$TLS_DIR/cert.pem" --rdp-tls-key="$TLS_DIR/key.pem" \
  >"${TMPDIR:-/tmp}/wayr-weston-rdp.log" 2>&1 &
WESTON_PID=$!
trap 'kill "$WESTON_PID" 2>/dev/null || true' EXIT

for _ in $(seq 50); do
  [[ -S "$XDG_RUNTIME_DIR/$HOST_SOCKET" ]] && break
  sleep 0.1
done
[[ -S "$XDG_RUNTIME_DIR/$HOST_SOCKET" ]] || { echo "weston failed to start; see ${TMPDIR:-/tmp}/wayr-weston-rdp.log"; exit 1; }

echo "RDP host listening on 127.0.0.1:$PORT at ${WIDTH}x${HEIGHT} (tunnel: ssh -L 13389:localhost:$PORT ...)"
WAYLAND_DISPLAY="$HOST_SOCKET" cargo run -- "$@"
