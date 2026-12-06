#!/usr/bin/env bash
# Smoke tests without a display: headless sway as the host, wAyR (debug build) nested
# in it, then a few checks through real clients. Run from the dev shell with the test
# clients on PATH:
#
#   nix develop -c nix shell nixpkgs#sway nixpkgs#grim nixpkgs#wlopm nixpkgs#foot nixpkgs#wf-recorder \
#     -c scripts/headless-test.sh
#
# Logs and screenshots go to $WAYR_TEST_DIR (default: a new temporary directory).
set -uo pipefail
cd "$(dirname "$0")/.."

for tool in sway grim wlopm foot wf-recorder; do
  command -v "$tool" >/dev/null || { echo "missing $tool (see the usage above)"; exit 2; }
done
cargo build -q --bin wayr --examples || exit 2

OUT=${WAYR_TEST_DIR:-$(mktemp -d -t wayr-test.XXXXXX)}
mkdir -p "$OUT/state/wayr" "$OUT/config/wayr/scenes" "$OUT/data"
echo "logs: $OUT"
export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
export XDG_STATE_HOME=$OUT/state XDG_CONFIG_HOME=$OUT/config XDG_DATA_HOME=$OUT/data
# Rostrum 1 with the row layout (no splat scene: no-scene.toml).
printf '[[rostrum]]\nnumber = 1\nposition = [0.0, 1.6, 0.0]\nyaw = 0.0\npitch = 0.0\nlayout = "row"\n' \
  >"$OUT/config/wayr/scenes/no-scene.toml"
printf '[camera]\nreduced_motion = true\n[environment]\nscene = "none"\n' \
  >"$OUT/config/wayr/config.toml"

sockets() { ls "$XDG_RUNTIME_DIR" | grep -E '^wayland-[0-9]+$' | sort; }
new_socket() { # before-list
  local s
  for _ in $(seq 50); do
    s=$(comm -13 <(echo "$1") <(sockets) | head -1)
    [[ -n $s ]] && { echo "$s"; return; }
    sleep 0.2
  done
}

before=$(sockets)
sway -c /dev/null >"$OUT/sway.log" 2>&1 &
SWAY=$!
HOST=$(new_socket "$before")
before=$(sockets)
WAYLAND_DISPLAY=$HOST ./target/debug/wayr >"$OUT/wayr.log" 2>&1 &
WAYR=$!
INNER=$(new_socket "$before")
trap 'kill $WAYR $SWAY 2>/dev/null' EXIT
[[ -n $HOST && -n $INNER ]] || { echo "FAIL: compositors didn't start"; exit 1; }
export WAYLAND_DISPLAY=$INNER WAYR_SOCKET=$XDG_RUNTIME_DIR/wayr-$INNER.sock
sleep 1

failed=0
check() { # name command...
  local name=$1; shift
  if "$@" >>"$OUT/checks.log" 2>&1; then
    echo "ok    $name"
  else
    echo "FAIL  $name"
    failed=$((failed + 1))
  fi
}
msg() { ./target/debug/wayr msg "$@"; }
keys() { WAYLAND_DISPLAY=$HOST ./target/debug/examples/keys "$@"; }
focused_id() { msg windows | tr -d ' \n' | grep -o '"focused":true,[^}]*' | grep -o '\[[0-9],[0-9]\]'; }

check "ipc version" msg version
check "sandboxed clients see no privileged globals" ./target/debug/examples/sandbox_test
check "output power off (wlopm)" bash -c 'wlopm --off "*" && wlopm | grep -q " off"'
check "wake on input" bash -c "WAYLAND_DISPLAY=$HOST ./target/debug/examples/keys move:600,400 move:620,410 && wlopm | grep -q ' on'"
check "output power via ipc" bash -c './target/debug/wayr msg power off | grep -q false && ./target/debug/wayr msg power on | grep -q true'
for _ in 1 2 3; do msg exec foot >/dev/null; sleep 1; done
check "three windows" bash -c "./target/debug/wayr msg windows | grep -c '\"app_id\": \"foot\"' | grep -qx 3"
keys click:640,400 sleep:300 >/dev/null 2>&1
first=$(focused_id)
keys tab sleep:300 >/dev/null 2>&1
check "Tab focuses another panel" test "$(focused_id)" != "$first"
keys shift+tab sleep:300 >/dev/null 2>&1
check "Shift+Tab goes back" test "$(focused_id)" == "$first"
check "screenshot (wlr-screencopy)" grim "$OUT/screencopy.png"
# wf-recorder waits for one more frame after SIGINT: keep something changing.
msg exec "foot -e sh -c 'while :; do date +%T.%N; sleep 0.1; done'" >/dev/null
sleep 1
check "recording (wf-recorder, copy_with_damage)" bash -c "timeout -s INT -k 2 3 wf-recorder -f '$OUT/rec.mp4' >/dev/null 2>&1; test -s '$OUT/rec.mp4'"
check "host screenshot" bash -c "WAYLAND_DISPLAY=$HOST grim '$OUT/host.png'"

echo "$failed failed"
[[ $failed -eq 0 ]]
