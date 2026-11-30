#!/usr/bin/env bash
# headless-sway.sh start [WIDTHxHEIGHT]  -> prints shell lines; eval them
# headless-sway.sh stop <dir>
set -euo pipefail

marker=.felis-headless-sway

# Our own processes started with this runtime dir: sway, the virtual
# keyboard, and anything run from the eval'd shell. A pid file could name
# a reused pid; a process's environment cannot be rewritten from outside.
pids_in() {
  local dir=$1 p
  for p in /proc/[0-9]*; do
    [ -O "$p" ] || continue
    { tr '\0' '\n' <"$p/environ"; } 2>/dev/null | grep -qxF "XDG_RUNTIME_DIR=$dir" && echo "${p#/proc/}"
  done
  return 0
}

teardown() {
  local dir=$1 pids
  pids=$(pids_in "$dir" | grep -vx "$$" || true)
  [ -n "$pids" ] && kill $pids 2>/dev/null || true
  sleep 0.3
  rm -rf -- "$dir"
}

case "${1:-}" in
start)
  size=${2:-800x500}
  # Under /tmp, not $TMPDIR: a long runtime dir overflows the socket path.
  dir=$(mktemp -d /tmp/felis-sway.XXXXXX)
  chmod 700 "$dir"
  : >"$dir/$marker"
  cat >"$dir/sway.cfg" <<CFG
output HEADLESS-1 resolution $size bg #808080 solid_color
default_border none
default_floating_border none
gaps inner 0
CFG
  (
    unset WAYLAND_DISPLAY DISPLAY SWAYSOCK
    export XDG_RUNTIME_DIR=$dir
    WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman \
      setsid nix shell nixpkgs#sway -c sway -c "$dir/sway.cfg" >"$dir/sway.log" 2>&1 &
  )
  for _ in $(seq 100); do [ -S "$dir/wayland-1" ] && break; sleep 0.1; done
  if [ ! -S "$dir/wayland-1" ]; then
    cp "$dir/sway.log" "${dir}.log" 2>/dev/null || true
    teardown "$dir"
    echo "sway did not start; its log is ${dir}.log" >&2
    exit 1
  fi
  # No seat keyboard means no keyboard focus, and an unfocused felis paints
  # neither its cursor nor the trail. A virtual keyboard idling for an hour
  # gives the seat one.
  (
    unset DISPLAY SWAYSOCK
    export XDG_RUNTIME_DIR=$dir WAYLAND_DISPLAY=wayland-1
    setsid nix shell nixpkgs#wtype -c wtype -s 3600000 -k Shift_L >"$dir/wtype.log" 2>&1 &
  )
  keyboard=
  for _ in $(seq 100); do
    for pid in $(pids_in "$dir"); do
      [ "$(cat "/proc/$pid/comm" 2>/dev/null)" = wtype ] && keyboard=$pid
    done
    [ -n "$keyboard" ] && break
    sleep 0.1
  done
  ipc=$(find "$dir" -maxdepth 1 -name 'sway-ipc.*.sock' -print -quit)
  if [ -z "$keyboard" ] || [ -z "$ipc" ]; then
    cat "$dir/sway.log" "$dir/wtype.log" >"${dir}.log" 2>/dev/null || true
    teardown "$dir"
    echo "the virtual keyboard or the sway IPC socket did not come up; logs in ${dir}.log" >&2
    exit 1
  fi
  printf 'unset DISPLAY; export XDG_RUNTIME_DIR=%q WAYLAND_DISPLAY=wayland-1 SWAYSOCK=%q HEADLESS_SWAY=%q\n' \
    "$dir" "$ipc" "$dir"
  ;;
stop)
  dir=${2:?usage: headless-sway.sh stop <dir>}
  case $dir in
  /tmp/felis-sway.*) ;;
  *) echo "not a headless-sway directory: $dir" >&2; exit 2 ;;
  esac
  [ -O "$dir" ] && [ -f "$dir/$marker" ] || { echo "not a headless-sway directory: $dir" >&2; exit 2; }
  teardown "$dir"
  ;;
*)
  echo "usage: headless-sway.sh start [WIDTHxHEIGHT] | stop <dir>" >&2
  exit 2
  ;;
esac
