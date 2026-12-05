#!/usr/bin/env bash
# Run wAyR on the DRM backend (from a text console) with the guided checks of
# hw-test.sh in a terminal. Uses a copy of your config without [environment.splat], so
# the default scene (wayr-fetch-scenes) loads. Build first: cargo build --release.
#   scripts/hw-run.sh [extra wayr args, e.g. --drm-mode 1920x1080@60]
cd "$(dirname "$0")/.." || exit 1
REPO=$PWD
CONFIG=$HOME/.config/wayr/config.toml
TEST_CONFIG=$HOME/hw-test/config.toml
mkdir -p "$HOME/hw-test"
# Drop the [environment.splat] table (up to the next table header).
awk '/^\[environment\.splat\]/ {skip=1; next} /^\[/ {skip=0} !skip' "$CONFIG" >"$TEST_CONFIG" 2>/dev/null \
  || : >"$TEST_CONFIG"
echo
echo "  When two terminals appear, press Alt+F to type into the one with the instructions"
echo "  (if the clock shows instead: Alt+F, Tab until the other terminal, Alt+F)."
echo "  Quit wAyR: Ctrl+Alt+BackSpace.   Log: ~/wayr-drm.log"
echo
sleep 3
exec nix shell nixpkgs#swaylock nixpkgs#grim nixpkgs#wf-recorder nixpkgs#lswt \
  nixpkgs#xorg.xeyes nixpkgs#foot nixpkgs#wlopm -c \
  nix develop "$REPO" -c env RUST_LOG=info,wayr=debug,smithay::backend::drm=debug \
  "$REPO/target/release/wayr" --config "$TEST_CONFIG" "$@" \
  --spawn "foot -e $REPO/scripts/hw-test.sh" >"$HOME/wayr-drm.log" 2>&1
