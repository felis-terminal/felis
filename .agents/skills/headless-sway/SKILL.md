---
name: headless-sway
description:
  Run the real felis window under a private headless sway compositor on Linux, capture its frames with grim, and drive
  it with wtype, without a display and without touching the user's own compositor or windows. Use to verify a rendering,
  shader, cursor or trail change in the GUI client end to end (before/after screenshots for a PR, a frame sequence of an
  animation, a pixel probe) when a GPU unit test cannot show it. Builds on the isolated-daemon skill.
compatibility: Linux with Nix; felis built (`cargo build` or `--release`).
allowed-tools:
  Bash(.agents/skills/headless-sway/scripts/*) Bash(.agents/skills/isolated-daemon/scripts/*) Bash(./target/debug/felis:*)
  Bash(./target/release/felis:*) Bash(nix shell:*) Bash(nix run:*) Read
---

# felis under a headless sway

A wlroots headless backend gives felis a real Wayland output with no screen behind it. Everything runs on a private
`XDG_RUNTIME_DIR`, so a capture can only ever contain the felis window.

## Start, run, capture, stop

```sh
sway=$(.agents/skills/headless-sway/scripts/headless-sway.sh start 800x500) || exit 1
eval "$sway"   # sets XDG_RUNTIME_DIR, WAYLAND_DISPLAY, SWAYSOCK, HEADLESS_SWAY
daemon=$(.agents/skills/isolated-daemon/scripts/isolated-daemon.sh start) || exit 1
eval "$daemon" # sets SOCK, LOG
env SHELL=/path/to/probe.sh ./target/release/felis --socket "$SOCK" --config /abs/felis.toml >/dev/null 2>&1 &
sleep 5
nix shell nixpkgs#grim -c grim /abs/out/frame.png             # the whole output: the window fills it
.agents/skills/isolated-daemon/scripts/isolated-daemon.sh stop "$SOCK"
.agents/skills/headless-sway/scripts/headless-sway.sh stop "$HEADLESS_SWAY"
```

A failed `start` prints nothing to evaluate, so a bare `eval "$(… start)"` would carry on with the user's display;
capture and check it as above. For a debug build, export `FELIS_DAEMON_BIN` and `FELIS_BIN` at `./target/debug/` before
starting the daemon (the isolated-daemon skill's defaults are the release binaries). The output is the size given to
`start`; the window is tiled to fill it, so screenshot pixels are window pixels at scale 1, over the `#808080` desktop a
translucent window shows.

## What the helper takes care of

- **The user's session stays out.** The `eval` unsets `DISPLAY` and points `WAYLAND_DISPLAY` and `SWAYSOCK` at the
  private sway, so every client and `swaymsg` started after it reaches that one. Never run `grim` or `swaymsg` without
  that environment: they would reach the user's screen.
- **Teardown.** `stop` takes only a directory `start` made, and signals only the user's own processes whose environment
  names it as `XDG_RUNTIME_DIR`: sway, the virtual keyboard, and anything started from the eval'd shell. Stop the
  isolated daemon first, as its skill says, so its clients do not reconnect.
- **Focus.** With no input devices the seat has no keyboard, nothing gets keyboard focus, and an unfocused felis paints
  neither its cursor nor the trail. The helper keeps a `wtype` virtual keyboard alive for an hour to give the seat one.
- **No GPU in the compositor.** sway composites with `WLR_RENDERER=pixman`; felis itself still renders through wgpu on
  whatever adapter the host has.

## Driving the screen

- Program output: point `SHELL` at a script that prints the escapes under test (cursor jumps, SGR, OSC), as the
  producer-traffic-debug skill does. A loop with sleeps gives a repeating animation to sample.
- Keyboard: `nix shell nixpkgs#wtype -c wtype 'text'` or `-k Return`, with the exported environment.
- An animation: capture in a loop (`for i in $(seq -w 1 40); do grim "f$i.png"; sleep 0.03; done`). grim takes tens of
  milliseconds per frame on pixman, so the frames sample the animation rather than catch every one.
- Pixels: `nix run nixpkgs#imagemagick -- frame.png -format '%[pixel:p{x,y}]' info:`.

A before/after comparison runs the same script against a worktree of the older commit (isolated-daemon "Comparing
against an older commit"), each on its own sway and daemon.
