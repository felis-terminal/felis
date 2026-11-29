---
title: Build a client on the felis crates
sidebar:
  order: 12
---

Write a program in Rust that attaches to felis sessions or drives them: a host-terminal view, a window of your own, a
headless tool, or an app that ships felis inside it. The program joins the user's one daemon, so its sessions show up in
`felis sessions`, in the GUI's session switcher, and in `felis ssh`, alongside the GUI's own.

## Pick the dependencies

Depend on the core crates. `felis-client-core` re-exports the wire (`protocol`) and grid (`grid`) vocabulary and dials
the daemon from a path, so an ordinary client needs no direct dependency on `felis-protocol`, `felis-grid`, or
`felis-transport`.

| Your client                                        | Depend on                                                                |
| -------------------------------------------------- | ------------------------------------------------------------------------ |
| Drives sessions, or paints into a host terminal    | `felis-client-core`                                                      |
| Colors cells itself and draws text its own way     | `felis-client-core`, `felis-render-core` with `default-features = false` |
| Rasterizes glyphs with felis's software painter    | `felis-client-core`, `felis-render-core`, `felis-shaping`                |
| Draws with felis's GPU pipeline                    | `felis-client-core`, `felis-render-core`, `felis-render-wgpu`            |
| Runs in a browser behind a relay                   | `felis-client-core` with `default-features = false` and `json`           |
| Ships the daemon in its own executable (see below) | add `felis-daemon`                                                       |

`felis-render-core` decides how a cell looks (the theme, reverse video, faint, the 256-color palette). Use it rather
than deriving those rules again. A program that forwards or records frames without reading them sits on `felis-protocol`
and `felis-transport` instead. Wire compatibility follows the protocol version, not the crate version
([ipc.md "Versioning"](../reference/ipc.md#versioning)).

## Attach to a session

Resolve the socket the way the CLI does (a path the caller names, then `$FELIS_SOCKET`, then the per-user default) and
connect:

```rust
use felis_client_core::local_socket::resolve_local_socket;
use felis_client_core::{AttachIntent, Event, Offer, connect};

let socket = resolve_local_socket(None)?;
// `false`: the daemon pushes every frame. A pull-paced window (`true`)
// must request each one with `InputMsg::NextGridFrame`.
let mut conn = connect(socket.as_path(), Offer::window(false)).await?;
let info = conn.attach_by_prefix(prefix, AttachIntent::Deliberate).await?;
let (mut reader, outbox, writer) = conn.into_split();
tokio::spawn(writer.run());
while let Some(event) = reader.next().await? {
    if let Event::Grid(msg) = event {
        // apply `msg` to a `ShadowScreen`
    }
}
```

Frames arrive decoded as `Event` values. The connection's own methods run setup and requests (attach, create, the
roster); once attached, split it, keep the writer running (dropping it unfinished ends the connection), and send input,
resizes and scrolls through the `Outbox` (`send_input`, `send_session`). A client never matches on message kinds or
holds a frame writer. `crates/felis-client-core/examples/attach.rs` is a whole program that only reads: it attaches,
rebuilds the screen, and prints it as text. A client that paints into a host terminal turns rows into output with
`felis_client_core::grid::row_ansi`.

To start the daemon when none is running, use `connect_or_spawn_daemon` with `DaemonCommand::installed()`, which runs
the `felis-daemon` beside your executable or on `PATH`. Whether a verb may start a daemon is a choice the CLI makes per
verb ([cli.md "Auto-spawning"](../reference/cli.md#auto-spawning)); a tool that only reads sessions should not.

## Drive sessions without a window

`felis_client_core::sessions` is what `felis sessions` runs: `resolve` a session-id prefix to a session or a typed
no-match / ambiguous error, `send` a `SendPlan` of text and key chords, `send_and_wait` for the command it starts and
its exit code, `capture` rows, and `search` scrollback. Run them on a connection made with `Offer::ops()` that attaches
to nothing: a window connection may not send, and a stream verb on a connection already attached or streaming fails with
`sessions::Error::Shared`. Argument parsing and output formatting are left to you. A program that is not in Rust runs
the CLI verbs with `--format json` instead ([cli.md](../reference/cli.md)).

## Ship the daemon inside your client

A client that must work where felis is not installed can carry the daemon in its own executable. Route a subcommand of
your choosing to the daemon's command line before your program starts a Tokio runtime or sets up its own logging, and
name that subcommand in the `DaemonCommand` an autospawn runs. The order matters: the daemon blocks on a runtime of its
own, which panics inside another, and installs a log subscriber, which panics when one is already set.

```rust
use std::ffi::OsString;
use felis_client_core::{DaemonCommand, connect_or_spawn_daemon};

fn main() -> anyhow::Result<()> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    if argv.get(1).is_some_and(|arg| arg == "felis-daemon") {
        // The daemon reads its argv from the program name on.
        return felis_daemon::cli::run_from(argv[1..].iter().cloned());
    }
    init_logging();
    tokio::runtime::Runtime::new()?.block_on(client())
}

async fn client() -> anyhow::Result<()> {
    let daemon = DaemonCommand::new(std::env::current_exe()?, ["felis-daemon", "serve"]);
    let conn = connect_or_spawn_daemon(&socket, offer, &daemon).await?;
    // …
}
```

The autospawn appends `--socket <path>`. Leave the socket at its default: the bundled daemon then serves every felis
client of the user, and when one is already running your client attaches to it instead. The daemon carries its own
terminfo entry, so its sessions behave the same whichever executable started it
([terminal-identity.md](../reference/terminal-identity.md)).

When the running daemon speaks another protocol major, the dial fails with `ConnectError::MajorMismatch`
(`SpawnConnectError::Connect` wrapping it from `connect_or_spawn_daemon`, which then spawns nothing). Show that error as
it is; the user resolves it by updating one side (see [Update felis](update-felis.md)). Within a major, what a client
sends is checked against the effective minor: a request fails with `ConnectError::MinorTooOld` and an `Outbox` send with
`SendError::MinorTooOld`, each naming the feature an older daemon lacks.

Do not run a daemon of your own on a private `--socket` to avoid version skew. Its sessions are invisible to
`felis sessions`, the GUI's session switcher, `felis ssh`, `window retarget`, and `felis daemon upgrade`, and the skew
it avoids is the one the handshake above already handles
([overview.md](../explanation/architecture/overview.md#a-daemon-shipped-inside-a-client)).
