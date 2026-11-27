#!/usr/bin/env bash
# Build and run wAyR from the repo's dev shell, from any working directory.
# Meant as the remote command for waypipe, so no shell quoting is needed:
#
#   waypipe --video=h264 ssh breton@<vm> -- code/rust/wAyR/scripts/run-nested.sh --spawn foot
#
# Arguments are passed to wAyR. A --spawn command with spaces still needs quoting
# that survives ssh, e.g. --spawn "'foot -e htop'".
#
# WAYR_LOG=<file>: also write all output (stdout+stderr) to <file> on this machine,
# relative to the repo root (e.g. WAYR_LOG=target/trace.log).
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")/.."
if [[ -n "${WAYR_LOG:-}" ]]; then
  exec > >(tee "$WAYR_LOG") 2>&1
fi
exec nix develop --quiet -c cargo run -- "$@"
