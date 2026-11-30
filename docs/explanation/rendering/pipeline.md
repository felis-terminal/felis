---
title: Render pipeline
sidebar:
  order: 1
---

The client owns all rendering.

## Process model

The client is one OS process whose screen state has a single owner. A tokio task reads grid, image, and control frames
from the daemon and forwards each one to the winit event loop as a user event; the event loop applies it to the
in-memory **shadow screen**, and the renderer runs synchronously inside the redraw callback. Reader and renderer never
touch the shadow at the same time, so it needs no lock: running both on the event loop serializes "apply a frame"
against "paint a frame" by construction.

A lock over a shared shadow is the alternative, and it costs more than it saves. The populate walk reads the grid and
its output (atlas slots, instance rows) is coherent only against one version of it, so the renderer would hold the lock
for the walk anyway; the reader would then block exactly where it was supposed to run free. Routing frames through the
event-loop queue also gives them a coalescing point the lock does not: the loop drains the queue and sets one sticky
redraw request, so a burst of frames costs one paint ([damage-tracking.md](damage-tracking.md) "Client repaint").

## Per-frame flow

```
1. winit dispatches RedrawRequested.
2. The renderer walks the rows the shadow marked since the
   last paint for glyphs, repaints them into the cell
   painter's display list and encodes that into their cell
   instances (damage-tracking.md), plus live image placements.
3. Each row is cut into shaping units: a ligature run where the
   fast path applies, a single cell otherwise (text-shaping.md).
   Shaped runs are memoized.
4. New glyphs land in the glyph atlas; images whose pixels
   changed are uploaded into the image atlas once a draw of
   theirs shows, and after an atlas reset every shown image a
   live placement references.
5. The renderer issues draw calls inside one render pass, in the
   layered order:
     a. clear (load op) + images z below the bg tier
     b. cell backgrounds other than the default (incl.
        cursor/selection markers, which are background-layer
        instances, not a separate pass)
     c. images z below text but above bg
     d. cell glyphs (incl. box-drawing and hyperlink underlines)
     e. SGR line decorations (underline family, strikethrough,
        overline), drawn over the glyphs
     f. images z>=0
6. Surface is presented at vsync.
```

While a chrome bar (search, confirmation, link preview) holds the bottom row, every quad built from producer-controlled
content (cell glyph, decoration, and image alike, at any `z`) is clipped at that row's top edge before the bar's own
instances are appended. Skipping the reserved row in the grid walk is not enough: a tall bitmap or an OSC 66 run scaled
across rows anchors above the row and reaches into it, and it rides the same foreground pass as the bar's text, where
nothing occludes anything. A bar a producer can paint over guarantees nothing; see
[the security model](../security-model.md) "OSC 8 hyperlinks and OSC 7 CWD" for what rests on that guarantee.

How a cell looks is decided before any instance exists. The cell painter in `felis-render-core` resolves each cell's
colors (reverse video, cursor, selection, the bidi warning, faint, minimum contrast), its decorations, the overlays and
bottom bars, and the chrome clip, and emits each row as a display list of rectangles, glyph draws and decorations in
physical pixels. The per-cell part is built without felis-shaping, so a client that draws text with its own fonts (a DOM
or canvas view) can paint a cell's colors and decorations by the same rules. `felis-render-wgpu` encodes that list into
the instance records of the tiers below. The display list is the seam a backend other than wgpu draws from; why it is
data rather than a trait the painter calls is recorded in [the architecture overview](../architecture/overview.md)
"Workspace: the crate-boundary decision record".

## wgpu surface and resources

### Backend and surface format

wgpu maps to one native backend per platform (Metal on macOS, Vulkan on Linux, DX12 on Windows) while all three share a
single WGSL shader path; see [the implementation doc](../implementation.md) for why wgpu over a per-platform native
renderer.

The surface format is whatever the surface advertises as sRGB-capable first, falling back to its first advertised format
when none is, rather than a hard-coded BGRA8. Hard-coding it is the thing that works on the developer's machine and
fails on a reviewer's: a surface that does not advertise the assumed format either refuses configuration or silently
mismatches the shader's color space. Losing the surface (`Lost` / `Outdated`) reconfigures and retries, because a
compositor may hand one back at any resize; `OutOfMemory` is fatal and the client exits, because there is nothing to
retry with.

### Text weight under linear blending

An sRGB target blends in linear light, which is right for colors and images but makes the weight of anti-aliased text
depend on the theme. An edge pixel at half coverage lands halfway between the two colors in linear luminance, which
reads brighter than halfway, so light text on a dark background looks heavier and dark text on a light background
lighter than in a terminal that blends the encoded values. Fonts are tuned for the second kind: foot's
[`gamma-correct-blending`](https://codeberg.org/dnkl/foot/src/branch/master/doc/foot.ini.5.scd) notes that "many fonts
have been developed on systems that do not do gamma-correct blending".

So the shader remaps the coverage of every mask draw before blending: from the luminances of the foreground and the
background it takes the coverage at which the linear blend reaches the luminance an sRGB-space blend would. Colors still
mix in linear space; only the weight moves. This is ghostty's `linear-corrected`
[`alpha-blending`](https://github.com/ghostty-org/ghostty/blob/main/src/config/Config.zig), the same mapping as kitty's
`legacy` [`text_composition_strategy`](https://github.com/kovidgoyal/kitty/blob/master/kitty/options/definition.py). A
mask draw is one whose pixels are a coverage tinted by the foreground; color glyphs, images and backgrounds carry their
own color and blend unchanged. The renderer turns the remap on only for an sRGB target: a surface that falls back to a
non-sRGB format already blends encoded values, and the remap would correct twice.

The background the remap assumes is the resolved background of the draw's own cell (reverse video, cursor and selection
applied), and for the default background of a translucent window its configured opaque color. The remap is about text
against its own background; what the compositor shows behind the window is outside felis. Where text blends over
something other than its cell background (an overhang into a neighbor, an image between the layers, a search highlight,
a translucent backdrop), only edge pixels differ, and the error is accepted rather than tracked.

On macOS the remap composes with CoreText's font smoothing, which dilates each glyph by an amount its fill color picks
([text-shaping.md](text-shaping.md) "macOS outlines"): the mask arrives dilated for the foreground it is drawn in, and
the remap lands it on the encoded-space blend native text gets. A mask dilated for one fill and blended either way
cannot match both themes: dilated for white, it is heavier than native in a dark theme without the remap and in a light
theme with it. The rejected alternatives:

- **Plain linear blending everywhere.** The weight shift above, in both directions at once.
- **sRGB-space blending.** It matches the fonts' tuning, but mixing encoded values darkens the edge between saturated
  colors (red on green), the artifact ghostty documents for its `native` mode.
- **kitty's gamma and contrast knobs.** A tuning surface for a preference nobody has stated (Principle 1); if tuning is
  asked for, the two numbers of kitty's strategy (its [PR 5969](https://github.com/kovidgoyal/kitty/pull/5969)) can
  parameterize this remap.
- **FreeType stem darkening.** It changes outlines, not blending: it thickens all text whatever the theme, which the
  [FreeType text-rendering notes](https://freetype.org/freetype2/docs/hinting/text-rendering-general.html) pair with
  gamma-correct blending because gamma correction alone thins dark-on-light text, but it makes light-on-dark heavier
  still, and it needs verification at every size the atlas rasterizes.
- **A DirectWrite-equivalent correction on Windows**, as
  [Windows Terminal](https://github.com/microsoft/terminal/blob/main/src/renderer/atlas/dwrite_helpers.hlsl) does. It
  would match native Windows text more closely at the cost of a second shader path for one platform.

### Texture targets and host devices

A renderer draws into a window surface or into a texture felis owns, and it can run on a device the host built, so a
client composes the grid into a scene of its own (a title bar, a sidebar, several panes). felis encodes and submits each
frame in one call, and the host samples the texture in a later submission. The texture holds the bytes a surface of the
same alpha mode would receive, premultiplication on the sRGB encoding included, so a host that blends in linear light
converts before compositing.

Recording felis's draws into the host's render pass or encoder is the rejected alternative. The instance rings reuse a
buffer only once the submission that read it has retired, and on unified memory the atlas uploads run as a render pass
in felis's encoder, so both need felis to own the submission. A host pass also cannot be cleared for felis, and the
post-process passes cover their whole target.

Renderers on one context share their glyph sheets and the caches behind them when their glyph inputs are equal: the same
font stack (a clone, not an equal stack built anew), font size, cell scale and font features, the inputs that change a
bitmap, a slot or a shaped run. A frame holds its sheet's lock from the grid walk through its submission, and its glyph
uploads ride its own encoder, so the frames on a sheet walk, upload, draw and submit in queue order; renderers drawing
one font on several threads serialize there. Enqueueing each upload as the walk places it, which would release the lock
after the walk, is the rejected alternative: a reset by another renderer reuses sheet space that a walked but
unsubmitted frame still samples, and the reset's uploads would reach the queue ahead of that frame's draws.

A readback target, for a consumer that converts frames rather than showing them (a recording-to-video converter, a
screenshot test), takes a post-process chain, because no stage input comes from a clock the renderer reads itself: the
caller gives each frame its time (`FrameInput::now`), may pin the origin `time_s` counts from
(`RendererConfig::clock_origin`), and drives the trail state, without which the bundled trail paints the whole frame. A
converted sequence then repeats on every run. A single frame need not: a stage that declares `history` reads its
previous output.

### One instance buffer per draw tier

Everything downstream of the surface is per draw tier: one geometrically grown, frame-pooled instance buffer for each of
backgrounds, glyphs, decorations, and the three image z tiers, over one shared unit-quad vertex buffer. A tier is a
separate draw and its instances have to be contiguous, so the tiers cannot share a buffer.

Pipelines are fewer than tiers: backgrounds, glyphs and decorations get one each, and the three image tiers share a
single image pipeline, since they differ in when they are drawn and in nothing the GPU state has to know about. The
argument for the tiers themselves, and for the atlases they sample, is in "Prior art and alternatives considered" below.

There is no separate cursor pipeline: the cursor and the selection are background-layer instances, since both are
rectangles behind text and a pipeline of their own would buy a draw call. Both cover a wide character's two cells
together, from either half, or the glyph drawn across them would be half on the highlight and half off it.

The cell tiers hold one fixed-size slot per grid row, so a frame writes only the byte ranges of the rows it rebuilt,
except while the rows are packed because the slots would not fit ([damage-tracking.md](damage-tracking.md) "Client
repaint"); a buffer in one of the unified-memory rings below takes every row rebuilt since it was last written.

### Unified-memory uploads skip the staging copy

On a unified-memory GPU nothing a frame uploads goes through a copy. The instance buffers and the uniform blocks are
rings of three CPU-mappable buffers written in place, and glyph and image bitmaps are drawn into their atlas by a render
pass that reads the texels from a mappable storage buffer, instead of `Queue::write_buffer` and `Queue::write_texture`.

Both of those stage the data and copy it with a blit, and Apple's GPU driver charges the process a blit working set of
about 160 MB until a second passes with no blit, which a blinking cursor or a workload meeting new glyphs never allows.
Uploading through a render pass adds only draws the frame's working set already covers.

A discrete GPU keeps the staged path, since a mappable buffer there lives in host memory the GPU reads across the bus.
Its texels go through a staging belt the renderer reuses across frames, not through `Queue::write_texture`, whose
per-call staging allocation costs a large video frame more than the copy itself.

### Image quad sizing

Each placement is one textured quad, bilinear-sampled from the atlas. A _naturally_ sized placement (`c=`/`r=` absent)
is drawn at the image's **native pixel size**, not stretched to the rounded-up cell box. The daemon resolves natural
sizing to a cell count of `ceil(px / cell)` for cursor and clip bookkeeping, so stretching to that box would be a
non-integer resample that leaves a faint **vertical seam** on video wherever a high-contrast edge crosses a half-texel
boundary (vertical because a producer lands the height on a cell multiple but not the width).

The placement message therefore carries the `c=`/`r=` the put asked for beside the resolved count, and the renderer
draws kitty's destination rectangle from it: an automatic axis at native pixels, or at the image's aspect ratio against
a requested one; the last partial cell shows a few px of background, as kitty's does. Inferring the request from the
count is rejected: an explicit `c=` that happens to equal `ceil(native)` reads the same as an automatic one, and a
derived axis's width is generally no whole number of cells. That inference survives only for a daemon that sends no
request. An explicit `c=`/`r=` pair is scaled to fill its box, since there the producer has said what it wants.

Box-drawing and block-element glyphs (U+2500–U+259F) take the opposite treatment for the same reason: they are
CPU-rasterized to the exact cell box rather than scaled from a font outline, so adjacent rows' lines connect instead of
landing a fraction of a pixel apart.

## Synchronization with the daemon

The shadow screen is the client's local copy of what the daemon believes is on screen.

When a producer enters synchronized output mode (`CSI ? 2026 h`), the daemon holds diff emission: dirty rows accumulate
and nothing ships until the matching `CSI ? 2026 l` or a fixed 150 ms deadline flushes them, so a producer that crashes
mid-update cannot freeze the screen. The client carries no synchronized mode of its own: it renders whatever arrives,
and a synchronized update arrives as one batch, so a TUI rewriting a dozen rows appears as one frame, not as a partial
paint.

## Frame pacing

- Default: redraw on every IPC update that touches a visible cell, at most once per vsync.
- Cursor blink and animation: an internal timer requests redraw at the blink / animation rate.
- Idle: zero redraws. The renderer does not poll.

This paces _rendering_. The daemon→client _emission_ side is paced by the same clock, pulled across the IPC boundary:
the client's vsync is the only sampling clock anywhere; the daemon never owns a frame rate. This mirrors the Wayland
frame-callback model (`wl_surface.frame`, <https://wayland-book.com/surfaces/frames-events.html>; foot renders this way,
<https://codeberg.org/dnkl/foot>).

### Demand-driven emission

#### A pull per painted frame

The daemon advances the grid as PTY data arrives (the producer blocking on a full PTY buffer is the desired
backpressure, and is preserved), but emits a grid diff **only when a client pull is pending**. The client sends
`InputMsg::NextGridFrame` on the existing input wire once per painted frame, at the end of the redraw handler, so
winit's vsync paces the pulls.

The unit that answers one pull is a **cycle**, and the daemon states its end on the wire with `GridMsg::CycleEnd`
([ipc.md](../../reference/ipc.md) "Grid (kind = 2)"), which lists what a cycle contains. The client holds both its
outstanding pull and its grid paint until that marker, so one outstanding pull denotes one complete cycle and no redraw
(pending, blink, animation, facet push) can paint a `Scrolled` without the rows and cursor behind it.

Inferring the end from whichever message arrived first is the alternative, and it cannot hold either property: almost
every compose variant is a plausible first message, so a split row batch or a registry entry ahead of its rows would
release the pull and paint a screen the daemon was still describing. The rehydrate burst is a second boundary rather
than a cycle: it is eager, answers no pull, and ends at `RehydrateEnd`.

The pull is not armed from `about_to_wait`, which only flushes the coalesced redraw request: during a burst it runs once
per inbound frame, far faster than vsync, and pacing there would degenerate into a request-reply loop that floods the
daemon and starves the PTY drain. The pull is payload-free: the daemon tracks no per-client send position, and reattach
replays a full snapshot.

#### A frame that fails to present sends no pull

A frame counts as painted only once it is presented: a frame whose surface acquire fails sends no pull. A window that
cannot present (on macOS, an occluded window, or any window on a locked screen or a sleeping display) fails the acquire
at once instead of waiting for vsync, so pulling behind it would decode cycles as fast as the acquire fails and paint
none of them.

The window instead retries its redraw on a timer that starts at the refresh interval and doubles after each failure up
to one second, or at once when winit reports it visible again (`WindowEvent::Occluded(false)`), and its first presented
frame sends the one pull that the daemon answers with everything dirty since. Between retries every other redraw source
(a blink, a post shader's clock, an eager-push frame) waits for the next retry. The doubling is what keeps a window
hidden for hours near idle-zero: retrying at the refresh rate would run the frame's CPU preparation at that rate for as
long as the window stays hidden.

#### Emission coalesces; the parse runs decoupled from it

Everything accumulated since the last emission coalesces: the shifts of a band into one `Scrolled`, and the rows written
since into one `RowDelta` batch ([ipc.md](../../reference/ipc.md); the marks that make the two agree are
[damage-tracking.md](damage-tracking.md) "From damage to the wire"). A band shifted by its whole height drops its
directive and ships as rows, so the per-pull cost is bounded at ~screen-height rows no matter how many rows scrolled in
between.

The grid advance is fully decoupled from emission: the parser runs on the PTY **parse thread** (see
[implementation.md](../implementation.md) "Tokio (multi-thread)"), so it drains the PTY at full speed regardless of pull
cadence, and the child blocks on `write` only when the parse falls a full swap buffer behind, the desired backpressure.
The owner's async task only replays the parsed grid effects and composes diffs, gated to emit on a pending pull.

Because the parse is not on a Tokio task at all, a parse-bound flood cannot keep an always-ready read arm monopolizing a
runtime worker and starving the connection pump: the screen scrolls smoothly even when the parser is the bottleneck,
with no scheduler-yield workaround required.

Decoupling advance from emission means the diff must compose correctly across many intervening scrolls, not just one
tick.

#### The effect replay coalesces to a ~4 ms window

Because the parse-thread sink and the async task share the grid behind one lock, the async task must not re-lock on
every ~1 KiB chunk, or the two threads ping-pong the lock and throttle the parse, the pace that (via the swap-buffer
cap) bounds the child. Under a sustained flood the async task therefore **coalesces** its effect-replay to a ~4 ms
window (well inside a frame), leaving the lock to the sink between drains; an isolated update after a lull (a keystroke
echo) drains immediately, so echo latency is unchanged.

The window is counted from the end of a drain, not its start. A drain waits out the sink's hold on the lock, which under
a flood is about as long as the window, so a window counted from the start has elapsed by the time the drain returns and
the task drains again without yielding. The runtime worker it occupies then neither polls the connection socket nor runs
the outbound pump the cycle woke, so the next pull sits unread while the window stops repainting.

#### A fair lock hands the grid to the owner task

Coalescing keeps the async task off the lock between drains, but when it does ask, the lock must hand off to it. Under a
flood the sink relocks as soon as it unlocks, once per swap buffer. `std::sync::Mutex` (a futex lock on Linux) lets the
thread that just unlocked take the lock again before a woken waiter runs, so the async task cannot reliably acquire the
grid to answer a pull. The client holds its next pull until `CycleEnd`, so one unanswered pull stops emission: the
window stops repainting while the child keeps writing.

The grid therefore sits behind `parking_lot::Mutex`, whose eventual fairness forces a hand-off to a waiter on average
about every 0.5 ms (<https://docs.rs/parking_lot/0.12/parking_lot/type.Mutex.html>). That is an average, not a deadline,
and liveness is all a pull needs: under a DOOM-fire flood the fair lock answers about fifty times as many pulls as the
std one, with parse throughput unchanged.

#### The owner task takes the lock once per cycle

A fair lock bounds how long each acquisition waits, not how many acquisitions a cycle makes, so the owner task takes the
lock **once per cycle**. The effect replay, the damage fan-out, the facet collection, the compose for every pull-pending
subscriber, and the check whether a `DECSET 2048` resize report is owed all run under one guard. The pushes into the
subscribers' outboxes run after the guard drops, because an outbox that has died evicts its subscriber, and the eviction
reads the grid again (a cycle with an eviction therefore takes the lock a second time, as does one that owes the resize
report, whose write reads the grid for the geometry it states).

Letting each step take the lock for itself makes a pull wait out one fairness slice per step, about six per answered
pull: under a DOOM-fire flood on a 60 Hz output that answers about a quarter of the pulls one acquisition per cycle
does.

#### Rejected ways to keep the pull answerable

- **`MutexGuard::unlock_fair` after every sink chunk.** A strict hand-off on each swap buffer the async task contends,
  paying a context switch per chunk on the throughput path where eventual fairness pays one per ~0.5 ms.
- **A yield or sleep in the sink after each chunk.** A constant tuned to one machine's scheduler, paid as parse
  throughput on every chunk whether or not a pull waits.
- **A client-side deadline that paints without a cycle.** The daemon has nothing composed while it cannot take the lock,
  so the forced frame repaints the same screen.
- **A fair unlock in the sink only while a pull is pending.** Shortens each wait but not the number of waits a cycle
  makes, and one acquisition per cycle leaves it little to shorten.
- **Composing off the shared lock** (a grid snapshot or double buffer). Removes the contention instead of arbitrating
  it, but reshapes the parse/compose boundary for a liveness problem a fair lock already solves.

#### Client demand is the only clock that is correct everywhere

- The daemon is headless; the refresh rate exists only on the client. No daemon-side rate can serve 60, 120, and 144 Hz
  panels at once.
- Variable-refresh displays (ProMotion / G-Sync / FreeSync) have no fixed rate; only a live per-frame pull can track
  them.
- One daemon serves several clients; each connection paces independently, and dragging a window between monitors changes
  its rate for free.
- An occluded or minimized window stops pulling, so the daemon stops emitting: idle-zero-redraw holds across the IPC
  boundary.

Pull is request→reply, so a bulk grid update can cost up to one extra frame of latency; that is acceptable for bulk
output, and the input-echo path is independent and unaffected. `NextGridFrame` rides the never-dropped `input` channel,
so it must stay cheap and coalescible to avoid crowding real input.

#### Push fallback

Pull pacing is stated by `Hello.pull_paced` ([ipc.md](../../reference/ipc.md) "Versioning"); the GUI client states it by
default, while cross-host (ssh) attaches stay on eager push. For those peers the PTY drain is bounded by a small
daemon-side time slice so a burst cannot starve diff emission indefinitely. That time slice is the only daemon-side
interval anywhere, and it never claims to match a refresh rate.

#### Rejected pacing models

- **Unbounded eager push.** The daemon drains every queued PTY chunk before emitting anything; a producer faster than
  the parser (~14.7 MiB/s end-to-end vs the bare parser's multi-GiB/s) starves emission for the whole burst, so an 11
  MiB `cat` freezes for ~0.75 s and lands as one jump instead of a scroll. Fine emission is not the cost (`Scrolled`
  bounds each diff to the screen height); the missing piece is a pacing clock.
- **Daemon fixed-interval timer (16 ms ≈ 60 fps).** Bakes a frame rate into a refresh-rate-blind component: wrong for
  120/144 Hz, impossible for VRR, one rate for all clients, keeps emitting to hidden windows, and its phase beats
  against real vsync.
- **Daemon push at a fixed high cap; client coalesces down.** Cannot exceed the cap, wastes encode for low-refresh or
  occluded clients, and is still a daemon-owned rate that cannot represent VRR.
- **Client declares its refresh interval at handshake; daemon paces push to it.** Goes stale on every monitor change
  unless re-sent, cannot represent VRR, and still runs a daemon timer whose phase beats against vsync: strictly worse
  than pull, where the client is already the clock.
- **Client-side scroll-rate heuristic** (slow the apparent scroll so it is readable). Behavior driven by the _content_
  of shell output, which [principles.md](../principles.md) Principle 4 forbids; readability of fast output is the
  pager's job.

_Revisit if_ `NextGridFrame` at high refresh rates measurably crowds genuine input on the shared `input` channel: that
would justify a separate logical channel or priority.

## DPI and multi-monitor

- The window asks winit for a logical-to-physical scale factor and configures cell metrics from it.
- A monitor change (drag the window to another display) is a resize event. The client recomputes cell metrics and asks
  the daemon to resize the grid (`Resize` over IPC).
- Glyphs rasterize with grayscale anti-aliasing on every platform; there is no subpixel (LCD) anti-aliasing.

## Window transparency and OS backdrops

Two window-chrome knobs ride on the wgpu surface; the keys, their per-OS material vocabularies and their failure rows
are in [config.md](../../reference/config.md).

### `window.opacity` is background opacity

`window.opacity` is _background_ opacity, not whole-window opacity (the kitty `background_opacity` model): only the
default background bleeds through, and text and cells a program paints with an explicit background color stay solid. The
OS compositor does the blending, and felis adds no in-terminal blur of its own, because on Linux blur belongs to the
compositor and duplicating it there would fight the WM. It is decided at startup because the surface is: crossing the
opaque↔translucent boundary needs a relaunch, not a live reload.

Where the compositor takes premultiplied alpha, felis premultiplies the default background on its sRGB encoding, not in
linear light like the rest of its color math: compositors blend the stored, encoded values, and a product taken in
linear light encodes lighter than the configured color at that opacity.

### One backdrop key, per-OS materials

The OS-native backdrop is one key, `window.backdrop`, whose materials are per-OS. The user's intent (frost the window)
is one intent, so it gets one key; only the vocabulary of materials is platform-specific, because the OSes name theirs
differently. Honoring it only where the OS puts the material on the application rather than the compositor is a
[platform shim](../non-goals.md#cross-platform-constraints), not an OS-gated feature.

A key per platform (a macOS blur bool beside a Windows material enum) is the rejected alternative, and it buys nothing.
Two such keys are mutually exclusive in practice, since no window hosts both, so the pair can spell a state the domain
does not have; and a user who finds one of them still has to go looking for the other to learn what their own OS honors.

Nor does the split buy validation, because neither key can be checked against the running OS at parse time: one
`config.toml` is read on all three platforms, which is why a material the running OS does not provide is inert and logs
a note.

A _unified material taxonomy_ stays rejected from the other side: `mica` and `acrylic` are Windows terms with no macOS
equivalent (AppKit exposes a different set), so folding them into shared names like `light` / `heavy` would misdescribe
both.

How the two keys couple splits per material, which is why `blur` is not simply the macOS spelling of the same thing.
macOS vibrancy shows only _through_ a translucent surface, while the DWM backdrops always paint the OS-drawn caption
whatever the body opacity. "Title-bar-only glass" is therefore a first-class combination on Windows rather than an
accident, and it is the only one there: the DX12 swapchain advertises no translucent alpha mode, so a translucent body
renders opaque with a warning, and whole-window frost needs a DirectComposition surface path.

No value is a blur-strength number. Both platforms are driven through the window-vibrancy crate's wrappers over the
public OS APIs, and those APIs fix the blur by preset with no numeric radius; the only numeric knob on macOS is a
private SPI felis refuses to call.

_Revisit if_ a portable Wayland blur protocol stabilizes (add a Linux material), or a public macOS radius API appears (a
strength would need a companion key, since `backdrop` names materials).

## Cursor trail and user post-process shaders

felis has one optional post-process chain: when `shader.post` names one or more stages, the cell pass renders to an
offscreen texture instead of the swapchain, and each stage is a fullscreen pass that samples the output before it
through a user-replaceable fragment shader driven by a versioned uniform contract. The first consumer is a **cursor
trail**, shipped as a bundled WGSL shader on that contract; a user may substitute their own. There is no built-in-only
code path: the bundled trail exercises the same contract users get. With no shader configured the chain does not exist
and the pipeline stays single-pass. The normative surface (the resolution rules, the entry point, and every uniform) is
the reference twin, [shaders.md](../../reference/shaders.md); this section holds the argument.

### Relation to the evaluator ban

Principle 1 rejects any runtime evaluator inside the felis process ([principles.md](../principles.md)), and
[design.md](../design.md) "Composition across a process boundary" states what the ban guards: logic that runs _because_
the terminal did something belongs in a separate process. That is a control-plane boundary. A post-process shader sits
outside it: it is a pure function from typed uniforms and the rendered frame to pixels. It cannot emit actions, cannot
observe anything beyond its uniform block, and has no I/O. The only in-process work performed on user input is naga
validation, the same bounded pass felis's own shader goes through.

The user's code executes on the GPU, where non-termination is contained by the driver's watchdog reset (e.g. Windows
TDR, <https://learn.microsoft.com/en-us/windows-hardware/drivers/display/timeout-detection-and-recovery>): WGSL has no
recursion and no unbounded memory, but it can loop, so the containment is the driver's, not the language's. The matching
carve-out on the scripting non-goal is recorded in [non-goals.md](../non-goals.md) "Scripting and extensibility".

### The shader contract

The uniform struct, the bind-group layout, and the fragment entry point form a public, versioned surface: additive
evolution only. WGSL makes that natural, because a pipeline accepts any bound buffer at least as large as the declared
struct's minimum binding size (<https://www.w3.org/TR/webgpu/#minimum-buffer-binding-size>), so new fields append at the
tail and an existing shader keeps validating against a newer felis.

The field set ([shaders.md](../../reference/shaders.md) lists it) is chosen around two target uses. Mouse fields are
first-class because input-reactive presentation (a highlight following the pointer during a talk) is a target use, and
the full 256-color palette lets an effect track the user's theme instead of hard-coding colors. The accepted format is
WGSL text only because it is naga's first-class frontend and stays readable in a config review; naga's SPIR-V frontend
is second-class and is not accepted.

Source compatibility with kitty or ghostty shaders is a non-goal, but the uniform vocabulary those two converged on
independently (cursor current/previous geometry, cursor change time, time and frame, theme colors) is kept semantically
aligned, so a port is a mechanical GLSL-to-WGSL rewrite plus a uniform rename, and a flip of the vertical axis: both
source dialects count fragment coordinates from the bottom-left (GLSL's `gl_FragCoord`), while felis's UV counts from
the top-left.

### Idle-zero under animation

The frame-pacing invariant above (idle: zero redraws) is this design's binding constraint, and the two prior arts sit on
either side of it. kitty animates custom shaders through a dedicated event machinery (`animation_start` /
`animation_stop` directives with easing curves). ghostty instead runs a continuous draw timer whenever a custom shader
is loaded and the window is focused (`custom-shader-animation`), because the host cannot tell when a Shadertoy-style
shader has visually finished: the shader is a pure function of elapsed time, and only it knows its own duration.

felis closes that gap by keeping the animation state on the CPU, where the host can see the motion end. The trail's
eased corners are fields of the uniform contract rather than something the shader integrates
([shaders.md](../../reference/shaders.md) "Animation and the frame clock" states the easing model and the threshold that
arms it), and its redraw clock has the cursor-blink shape: armed by a cursor move, self-terminating once the corners
settle, and unarmed by the short moves ordinary typing makes. Mouse-reactive shaders redraw per mouse event, which is
input-driven, so idle still means zero frames; a session with no shader configured pays nothing at all.

That covers every effect whose motion felis can see the end of. It does not cover the other kind, and the prior art's
shaders show the gap: kitty's water caustics are a pure function of `time_s`, and under the rules above they hold still
on an idle window and step at the cursor-blink rate on a busy one, which reads as a bug rather than as a policy.

`shader.animate = "focused"` is the lever for that case: while a shader is loaded and the window holds focus, the client
redraws at 60 Hz. It is off by default, so nothing changes for a session that has not asked, and the _user_ asks, in
their own config: the contract still has no field through which a shader can request frames, because a shader that could
turn on a redraw loop by being installed would put the invariant back in the shader author's hands.

There is deliberately no unfocused variant (ghostty's `custom-shader-animation = always`). A background window burning a
core is the case the invariant most obviously exists to prevent, and the effect is not on screen to be watched.

A one-shot effect (a bell flash, a focus glow) is the trail's shape again, with the event as the arm: a stage's
`animation` names the events that start it and a duration, and the client draws until that duration ends, plus the one
frame that shows it finished. The host knows every end, so idle still means zero frames, and the bound is the duration
rather than focus, which is why such a run plays in an unfocused window where `shader.animate` does not: a bell in a
background window has to be able to flash, and a `focus_out` effect is unfocused by definition. The ten-second ceiling
on `duration_ms` keeps a run a short burst, so a continuous loop still has to be asked for through `shader.animate`. The
shader receives linear progress; an easing curve is a pure function it applies itself, so felis carries no curve
vocabulary (kitty's `animation_start` directives carry one).

A stage's history texture adds no frames either. An afterglow fades only on frames that happen for one of the reasons
above, and `time_delta_s` lets it fade by elapsed time rather than by frame count, so an idle window holds the last
frame instead of decaying in the background.

The SGR-blink rejection below rests on who triggers the flashing: a remote program can set blink on content, and the
user has no lever. A shader flashes only if the user installs one that does, in their own config. The two decisions
share the axis and do not conflict.

### One alpha representation inside the chain

Every texture a stage reads or writes holds premultiplied alpha in linear light, whatever the target composites, and a
felis-owned pass at the end of the chain converts to the target's representation when the window is translucent. The
alternative a contributor reaches for is a uniform naming the target's representation (straight, or premultiplied on the
sRGB encoding) and leaving the blend to the shader. That puts a branch into every stage for as long as the contract
lives, and each new target kind (an embedding host's texture, an HDR surface) adds a case every user shader must learn;
the conversion pass absorbs it once. Straight alpha as the single representation fails differently: a stage that samples
its neighbors (a blur, a distortion) bleeds the color of transparent texels into opaque ones, which premultiplied texels
filter without. The conversion costs one fullscreen pass, and only on a translucent window with a chain.

### Loading and failure

The config names each shader explicitly and says which kind it is, rather than covering both in one string classified by
its own shape (a bare name resolving under a `shaders/` subdirectory, anything with a path separator taken as a path,
one reserved word meaning the bundled trail). That form is rejected on two counts: it is content-sniffing on a value the
user wrote, which principle 4 rules out ([principles.md](../principles.md)), and the reserved word costs a capability,
since a file named `trail.wgsl` becomes unreachable and a shader sitting in the config directory cannot be spelled as
the path it is. What it buys, typing `"glow"` for a file under a directory felis picked, does not pay for either.

A shader that fails validation drops its stage rather than falling back to the bundled one: substituting a cursor trail
for the effect the user asked for is a silent change of behavior, where an absent stage reads as "your shader did not
run". The rest of a chain still runs, since each stage reads only what the stage before it produced. A stage is created
inside a device validation scope, so a shader the device refuses (a feature it did not enable, a fragment interface that
does not match the fixed vertex stage) drops its stage like one naga refuses, and the window keeps painting either way;
the failure rows are in [shaders.md](../../reference/shaders.md) "Failure handling". ghostty's failure mode is the
counterexample: an invalid shader can black the window and the error reaches only the log.

### Rejected alternatives

- **In-process runtime compilation of a source language.** kitty bundles `slangc` and compiles Slang at startup; ghostty
  bundles glslang plus spirv-cross and compiles Shadertoy GLSL on load. Either shape brings a compiler toolchain into
  the felis process for a job the user can run offline; accepting WGSL directly needs no dependency wgpu does not
  already carry (naga).
- **A closed enum of built-in effects, no user shaders.** A smaller surface (no user file, no contract), but it reopens
  this decision for every new effect and delivers none of the customization that motivated the feature. With a contract,
  the decision is made once and effects become data.
- **A continuous animation loop as the default, or with no way to turn it on** (the former is the ghostty model). Both
  extremes are wrong: running the loop whenever a shader is loaded charges every user for what few effects need, and
  offering no loop at all leaves the whole Shadertoy-shaped body of prior art broken in a way the user cannot fix.
  `shader.animate` splits them: default off, opt-in per config, focus-gated (previous section).
- **Source compatibility with kitty `.slang` or ghostty Shadertoy GLSL.** Would chain the contract to two moving
  external vocabularies and require exactly the in-process compilers rejected above. Semantic alignment of the uniform
  vocabulary is kept instead.
- **A render graph instead of a linear chain** (kitty's `.pipeline` groups with named scratch textures and per-group
  viewports). The target effects (an effect over the bundled trail, an afterglow, a motion blur) each need only the
  output before them and their own previous frame, which a chain plus a per-stage history texture provides. A graph
  would put a wiring language in the config and resources in the contract that no consumer reads.
- **Params through the uniform block or by rewriting the source.** A uniform block would grow the shared contract for
  one stage's knobs, and substituting text into the user's file is felis editing code it then validates. WGSL `override`
  constants are the language's own mechanism: typed by the declaration, set at pipeline creation, and invisible to a
  stage that declares none.

_Revisit if_ a real consumer needs the vertex stage.

## Performance principles

- **No allocation in the inner draw loop.** All buffers are pooled, including the staging an RGB image is widened into
  row by row, because a video producer uploads a multi-megabyte frame 24-60 times a second.
- **Uploads are deferred to one flush point per frame.** A glyph rasterized during the populate walk is queued and
  written after the walk, one upload per new entry, so the walk never interleaves texture writes with reads of the
  packer.
- **Damage decides what the daemon ships and how much of a frame the client rebuilds, not whether the client paints.**
  On the client, anything that changes sets one sticky redraw request, and the next frame rebuilds the rows the shadow
  marked ([damage-tracking.md](damage-tracking.md)). felis does not skip frames for energy reasons (a screen with a
  blinking cursor still ticks).
- **A background quad per run, not per cell.** A cell on the default background draws no quad, since the clear already
  holds it, and a row's run of one background color draws one, because a software adapter (llvmpipe, WARP) pays per quad
  more than per pixel.

## Prior art and alternatives considered

felis's rendering and atlas choices are mostly the modern-terminal consensus; this records the alternatives and why
felis landed where it did. (Frame-pacing alternatives are covered inline above, under "Rejected pacing models".)

### Cell drawing: instanced quads, not per-cell draws or compute raster

One instance buffer of ~32-byte cell records drawn over a unit quad is what Kitty, Alacritty, WezTerm, Ghostty, and foot
all use: a constant 1–2 draw calls regardless of grid size, over a linear GPU-friendly buffer.

The alternatives are worse at terminal scale: a draw call per cell (old xterm backends) collapses past 80×24, and
compute-shader glyph rasterization (a WezTerm experiment) wins nothing because the bottleneck is the parser and shaper,
not rasterizing. The atlas region is looked up from a `glyph_id` table rather than stored in the instance, keeping the
per-cell record flat.

### Layered draws, procedural decorations

One render pass issues layered draws through four pipelines (bg, fg, decoration, image, with images interleaved by z).
Backgrounds draw in a separate tier from glyphs because backgrounds need full cell coverage while a glyph's outline (an
ascender, a ligature, a wide emoji) may exceed the cell box; felis rasterizes pixel-aligned, so this is glyph overshoot,
not sub-pixel positioning.

SGR underlines (five styles: single, double, curly, dotted, dashed), strikethrough, and overline ride a dedicated
decoration pass drawn after the glyphs, computed procedurally in the fragment shader (a sine wave for curly, a modulo
for dotted/dashed) rather than stored as atlas sprites, which would multiply with every sized-run width. Kitty does the
same for curly underlines.

`FAINT` dims the foreground toward the background and `CONCEAL` drops the glyph entirely: a concealed cell (a shell's
password echo) must leave no ink, so conceal is a rendering guarantee, not a cosmetic attribute.

`theme.minimum_contrast` treats box-drawing, block and Powerline glyphs like any text, though a half-block image or a
graph drawn in near-background colors can shift with it. Exempting them would choose the behavior by the characters a
program printed, which [principle 4](../principles.md)'s Test rejects; a user who draws with such glyphs leaves the
ratio low.

### SGR blink is never drawn

The one SGR attribute the grid tracks but the renderer deliberately never draws is **blink** (SGR 5/6): the grid parses
and ships the flag for fidelity, but rendering a blinking cell is rejected on accessibility grounds: flashing content is
a photosensitivity and distraction hazard, and unlike the cursor's blink there is no lever to stop program-driven text
blink once a hostile or careless program sets it.

### Atlases

#### Glyph atlas: a first-fit shelf packer at a fixed size

Glyphs are cell-sized, so felis shelf-packs them into an `R8` mono sheet of `min(2048, max_texture_dimension_2d)` per
side, floored at 256 because no useful shelf fits below that. The ceiling is 2048 rather than the image atlas's 8192
because a sheet that size costs 4 MiB against 64 MiB to hold the same thousands of one-cell slots. On macOS the mono
sheet is `RGBA8`, one dilation lane per channel ([text-shaping.md](text-shaping.md) "macOS outlines"), so it costs 16
MiB; a mask without lanes fills all four when it is written. Color glyphs cost four bytes per pixel, so they take a
second, `RGBA8` sheet of `min(mono side, 1024)` per side, which at half the mono side costs the same bytes and still
holds hundreds of emoji.

Alacritty and Ghostty pack the same way; guillotine and max-rects (WezTerm) buy a density that a grid of one-cell boxes
does not need. There is no per-glyph eviction, and neither sheet grows: both are recycled whole (on a font / size / DPI
change, and on a shelf that fills mid-frame) rather than leaving the new glyph permanently unplaced (and invisible).

A full sheet bounds the slot map only as tightly as the glyphs are large. The output picks the slot keys (every
character in every OSC 66 sizing and style is a separate one), and a producer walking fractional sizings rasterizes each
character to a pixel or two, millions of which fit one sheet. So the sheets also count as full past a slot count, set
high enough that text at a readable size fills the sheet first, and recycle the same way. A per-entry eviction is not an
option: the shelf packer frees no single slot, so dropping an entry would leave its pixels allocated.

The slot map also remembers which glyphs rasterize blank, so a screen of spaces does not rasterize again every frame. A
blank takes no sheet space, so no recycle clears those entries; past a count of its own the map drops all of them at
once. Dropping one cannot change a frame, since a missing slot and a blank one both draw nothing.

A mid-frame reset invalidates the slots the frame's populate walk has already handed out, so the walk runs a second time
before instances are built. Without it those cells paint blank and stay blank: the client repaints only when something
asks it to, so nothing revisits them until unrelated traffic arrives. The retry is cheap: the CPU bitmap cache and the
run-shape memo are position-independent and survive a reset, so the second walk re-allocates rather than re-rasterizing.
It happens at most once: a second reset in one frame means the screen's distinct glyphs exceed the whole sheet, which no
number of resets fixes, so the frame keeps its blanks, logs once, and requests a repaint.

Overlay text (a chrome bar's label, the link preview and its clipping mark, the pre-edit) is laid out in the cells the
grid would print it in, and a multi-codepoint cluster in it is shaped the way a cluster cell is, so a flag or a skin
tone draws as itself rather than as its first codepoint. It is primed after the grid walk, since a walk that resets the
sheet would otherwise drop the overlay's slots and leave the bar's label absent for the frame. That ordering makes the
overlay the one thing that can overflow _after_ the grid has its slots, so the reported reset is read once more after
priming and drives the same bounded second walk.

#### No SDF / MSDF

Signed-distance-field text scales without re-rasterizing, but its one win (free zoom) does not apply to a terminal at
one or two fixed sizes; it is also mildly fuzzy next to native-size grayscale rasterization, which terminal users
notice.

#### Image atlas: one large, lazily-allocated texture

A single RGBA8 atlas (`min(8192, max_texture_dimension_2d)` per side, a 256 MiB byte cap, shelf packer), allocated on
the first Kitty-graphics upload so an image-free session pays no GPU memory. Kitty's per-size-class atlases reduce a
fragmentation felis accepts; one texture keeps batching simple. The atlas is the client's; the daemon owns the image
bytes and reships them on rehydration.

An image is uploaded only once one of its draws shows: a draw wholly under a later draw of an opaque (`f=24`) image does
not. mpv's `--vo=kitty` places each video frame as a new image over the last, so uploading every image that arrived
since the previous redraw sends frames nobody sees, and a redraw slowed by them lets more pile up for the next, a spiral
that held a large video to a few redraws a second. A hidden image stays pending until a draw of it is uncovered. An
`f=32` image never hides another, since proving it opaque would mean scanning its alpha.

There is no per-image eviction. A sheet that fills is recycled whole, and every shown image a live placement references
is re-uploaded before the same frame is built; the client already holds every live image's pixels in its image shadow,
so recovery costs an upload, not a round trip. The alternative, letting the dropped images reappear whenever their
producer retransmits, is not a policy at all: a producer has no reason to re-send an image it already delivered, so
those placements would draw nothing indefinitely. An image too large for even an empty sheet is skipped (logged once);
resetting again would free nothing it could use.
