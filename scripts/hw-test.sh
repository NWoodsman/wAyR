#!/usr/bin/env bash
# Guided hardware checks for the DRM backend. Runs in a terminal inside wAyR (see
# `hw-run.sh`), with swaylock, grim, wf-recorder, lswt, xeyes, foot and wlopm on PATH.
# Each step says what to do and what to look for, then asks y/n (plus an optional
# note). Answers go to ~/hw-test/results.txt and captures to ~/hw-test/; check the
# files and ~/wayr-drm.log afterwards.
set -u
OUT=$HOME/hw-test
mkdir -p "$OUT"
RESULTS=$OUT/results.txt
WAYR=${WAYR_BIN:-$HOME/code/rust/wAyR/target/release/wayr}
echo "hw-test $(date -Is) $(git -C "$(dirname "$0")" rev-parse --short HEAD 2>/dev/null)" >"$RESULTS"

say() { printf '\n\033[1m== %s\033[0m\n' "$1"; shift; for line in "$@"; do echo "   $line"; done; }
ask() { # step-name question
  local answer note
  while :; do
    read -r -p "   $2 [y/n/s=skip] " answer
    case $answer in y|n|s) break ;; esac
  done
  [[ $answer == n ]] && read -r -p "   what went wrong? " note
  echo "$1: $answer${note:+ — $note}" | tee -a "$RESULTS"
}
pause() { read -r -p "   press Enter to start this step " _; }
msg() { "$WAYR" msg "$@" >/dev/null; }

foot --title hwclock -e sh -c 'while :; do date +%T.%N; sleep 0.1; done' &
CLOCK=$!
sleep 1

say "Welcome" \
  "You're typing into this terminal in 2D. Alt+F switches between 2D and 3D;" \
  "in 3D, Tab turns to face the next terminal; Alt+F on this one comes back here." \
  "Each step tells you what to do. Answer y (worked), n (didn't), s (skip)."

say "1. Default scene" \
  "Press Alt+F to go to 3D. You should be in an empty Parisian room (white walls," \
  "herringbone parquet), standing on the floor, with this terminal in front of you." \
  "Look around with the mouse, walk with WASD. Then Alt+F back here."
pause
ask scene "Was the room upright and solid, with you at eye height inside it?"
ask scene-smooth "Did looking around feel smooth (no obvious stutter)?"

say "2. Tab cycles panels" \
  "Press Alt+F for 3D, then Tab a few times: the camera should turn to face each" \
  "terminal (this one and the clock) in turn, outlining it. Shift+Tab goes back." \
  "Then Tab to this terminal and press Alt+F to come back."
pause
ask tab "Did Tab / Shift+Tab turn to face each terminal?"

say "3. Screen off and wake" \
  "In 3 seconds the screen turns off (wayr msg power off). The TV may say 'no" \
  "signal'. Wait about 5 seconds, then press any key: the screen should come back" \
  "showing this terminal."
pause
sleep 3
msg power off
read -r -n 1 -s _
sleep 1
ask power "Did the screen go dark, and come back on the key press?"

say "4. Captures (automatic)" "Taking screenshots and a 5-second recording…"
grim "$OUT/full.png" && echo "   full.png"
grim -c "$OUT/full-cursor.png" && echo "   full-cursor.png"
id=$(lswt -c ti 2>/dev/null | tr -d '"' | grep '^hwclock,' | cut -d, -f2 | head -1)
echo "clock window id: ${id:-none}" >>"$RESULTS"
if [[ -n $id ]]; then
  # The clock is hidden while this terminal is shown in 2D: it must still update.
  grim -T "$id" "$OUT/hidden-clock-1.png" && echo "   hidden-clock-1.png"
  sleep 2
  grim -T "$id" "$OUT/hidden-clock-2.png" && echo "   hidden-clock-2.png"
fi
# wf-recorder needs the screen to change (it waits for a frame after SIGINT too).
( for _ in $(seq 7); do printf '.'; sleep 1; done ) &
timeout -s INT -k 2 5 wf-recorder -f "$OUT/recording.mp4" >"$OUT/wf-recorder.log" 2>&1
wait; echo
echo "   recording.mp4 ($(du -h "$OUT/recording.mp4" 2>/dev/null | cut -f1))"
ask capture-done "Did the captures run without visible glitches on screen?"

if [[ -e /etc/pam.d/swaylock ]]; then
  say "5. Lock screen" \
    "swaylock starts now. While it's up, press Ctrl+Alt+BackSpace: wAyR must NOT" \
    "quit. Then type your password and Enter to unlock."
  pause
  swaylock
  ask lock "Did the lock show, ignore Ctrl+Alt+BackSpace, and unlock with your password?"

  say "6. Locker crash fails closed" \
    "A locker starts and is killed after 4 seconds. The screen must stay locked" \
    "(black, no windows) for 5 more seconds; then a new swaylock appears: unlock it."
  pause
  swaylock &
  sleep 4
  kill -9 $! 2>/dev/null
  sleep 5
  swaylock
  ask lock-crash "Did the screen stay black after the kill, and the second locker unlock?"

  say "7. Lock, then screen off" \
    "swaylock starts and the screen turns off. Wait 5 seconds, press a key: the lock" \
    "screen should show. Unlock it."
  pause
  swaylock &
  LOCK=$!
  sleep 2
  msg power off
  wait $LOCK
  ask lock-power "Did the lock screen come back on the key press and unlock?"
else
  echo "lock: skipped (no /etc/pam.d/swaylock)" | tee -a "$RESULTS"
fi

say "8. X11 app" "xeyes opens (through xwayland-satellite). Close it from here with Enter."
xeyes &
XEYES=$!
pause
kill $XEYES 2>/dev/null
ask x11 "Did xeyes show (as a window you could see), with eyes following the pointer?"

say "9. Fullscreen" \
  "A fullscreen terminal opens for 6 seconds. Afterwards, if you're in 3D, Tab to" \
  "this terminal and press Alt+F."
pause
foot -F -e sh -c 'echo "fullscreen: this should cover the whole screen, Waybar too"; sleep 6'
ask fullscreen "Did it cover the whole screen, and close cleanly?"

kill $CLOCK 2>/dev/null
say "Done" "Results: $RESULTS" "Quit wAyR with Ctrl+Alt+BackSpace."
cat "$RESULTS"
read -r -p "   (this terminal stays open until you press Enter) " _
