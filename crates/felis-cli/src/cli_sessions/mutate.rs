use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use felis_client_core::protocol::{SendRefusal, SessionHex};
use felis_client_core::sessions::{self, PayloadKind, PlanError, SendPlan, StepOrigin, WaitEnd};
use felis_client_core::{Carrier, ConnectError, Connection, Reconnector, spawn_args_from_cli};
use tokio::io::{AsyncRead, AsyncWrite};

use super::mouse::MouseArg;
use super::require_resolved;
use crate::cli_output::{ErrorKind, Reporter, SessionRef, TagResult, stdoutln};

pub(super) async fn cmd_send<R, W>(
    mut conn: Connection<R, W>,
    out: &Reporter,
    id_prefix: &str,
    plan: SendPlan,
    steps: &[SendStep],
    wait: Option<WaitParams>,
) -> Result<i32>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let Some(params) = wait else {
        // An empty payload still resolves the target, so a caller
        // learns the full id.
        return Ok(match sessions::send(&mut conn, id_prefix, plan).await {
            Ok(id) => {
                out.result(&SessionRef::new(id));
                0
            }
            Err(err) => send_failure(out, &err, steps),
        });
    };
    let wrote_input = !plan.is_empty();
    let deadline = crate::timeout_deadline(params.timeout);
    let secs = params.timeout.unwrap_or(0);
    Ok(
        match sessions::send_and_wait(&mut conn, id_prefix, plan, deadline).await {
            Ok(WaitEnd::NotTaken) if wrote_input => out.fail(
                ErrorKind::Timeout,
                format!(
                    "send: the session did not take the input within {secs}s — its child \
                     is not reading its stdin"
                ),
            ),
            // Nothing to take: the deadline only bounded the watch.
            Ok(WaitEnd::NotTaken) => report_wait_outcome(out, WaitEnd::TimedOut, secs),
            Ok(end) => report_wait_outcome(out, end, secs),
            Err(err) => send_failure(out, &err, steps),
        },
    )
}

/// The payload, then each `--key` and `--mouse` argument in order.
/// Built before dialing, so a request no daemon would take fails as
/// one.
pub(super) fn send_plan(
    out: &Reporter,
    bytes: Vec<u8>,
    raw: bool,
    steps: &[SendStep],
) -> Result<SendPlan, i32> {
    let kind = if raw {
        PayloadKind::Raw
    } else {
        PayloadKind::Paste
    };
    let invalid = |message: String| out.fail(ErrorKind::InvalidRequest, message);
    let mut plan = SendPlan::new(bytes, kind).map_err(|e| invalid(format!("send: {e}")))?;
    for step in steps {
        let pushed = match step {
            SendStep::Key(chord) => plan.key(chord),
            SendStep::Mouse(arg) => plan.mouse(arg.events()),
        };
        match pushed {
            Ok(()) => {}
            Err(e @ PlanError::Key(_)) => return Err(invalid(format!("send: {step}: {e}"))),
            Err(e) => return Err(invalid(format!("send: {e}"))),
        }
    }
    Ok(plan)
}

/// A send that failed before the session took it, or a wait that broke.
fn send_failure(out: &Reporter, err: &sessions::Error, steps: &[SendStep]) -> i32 {
    let sessions::Error::Refused {
        reason,
        origin,
        detail,
    } = err
    else {
        return super::session_failure(out, "send", err);
    };
    if *reason == SendRefusal::SessionEnded {
        return out.fail(
            ErrorKind::SessionEnded,
            "send: the session ended before it took the input",
        );
    }
    let message = match origin.and_then(|origin| match origin {
        StepOrigin::Arg(index) => steps.get(index),
        StepOrigin::Payload => None,
    }) {
        Some(step) => format!("send: {step}: {detail}"),
        None => format!("send: {detail}"),
    };
    out.fail(ErrorKind::InvalidRequest, message)
}

pub(super) struct WaitParams {
    pub(super) timeout: Option<u64>,
}

/// One `--key` or `--mouse` argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SendStep {
    Key(felis_client_core::Chord),
    Mouse(MouseArg),
}

impl std::fmt::Display for SendStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Key(chord) => write!(f, "--key {chord}"),
            Self::Mouse(arg) => write!(f, "--mouse {arg}"),
        }
    }
}

/// `--key` and `--mouse` in command-line order. The derive would collect
/// each flag into its own `Vec` and lose how the two interleave, so the
/// pair is read back by argv index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SendSteps(pub(crate) Vec<SendStep>);

const KEY_ID: &str = "keys";
const MOUSE_ID: &str = "mouse";

impl clap::FromArgMatches for SendSteps {
    fn from_arg_matches(matches: &clap::ArgMatches) -> Result<Self, clap::Error> {
        fn indexed<'m, T: Clone + Send + Sync + 'static>(
            matches: &'m clap::ArgMatches,
            id: &str,
            step: impl Fn(T) -> SendStep + 'm,
        ) -> impl Iterator<Item = (usize, SendStep)> + 'm {
            let indices = matches.indices_of(id).into_iter().flatten();
            let values = matches.get_many::<T>(id).into_iter().flatten().cloned();
            indices.zip(values.map(step))
        }
        let mut steps: Vec<(usize, SendStep)> = indexed(matches, KEY_ID, SendStep::Key)
            .chain(indexed(matches, MOUSE_ID, SendStep::Mouse))
            .collect();
        steps.sort_by_key(|(index, _)| *index);
        Ok(Self(steps.into_iter().map(|(_, step)| step).collect()))
    }

    fn update_from_arg_matches(&mut self, matches: &clap::ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl clap::Args for SendSteps {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        use clap::{Arg, ArgAction};

        cmd.arg(
            Arg::new(KEY_ID)
                .long("key")
                .value_name("CHORD")
                .action(ArgAction::Append)
                .value_parser(parse_chord_arg)
                .help(
                    "Press a named key after the text: `--key up`, `--key enter`, \
                     `--key ctrl+c` (repeatable, in order with `--mouse`)",
                )
                .long_help(
                    "Press a named key after the text: `--key up`, `--key enter`, \
                     `--key ctrl+c` (repeatable, in order with `--mouse`).\n\n\
                     Keys are encoded against current keyboard modes; hand-written \
                     `--raw` escapes send the wrong bytes to mode-switched programs.",
                ),
        )
        .arg(
            Arg::new(MOUSE_ID)
                .long("mouse")
                .value_name("EVENT")
                .action(ArgAction::Append)
                .value_parser(clap::value_parser!(MouseArg))
                .help(
                    "Send a mouse event after the text: `--mouse click:12,4` clicks \
                     0-based column 12, row 4 (repeatable, in order with `--key`)",
                )
                .long_help(
                    "Send a mouse event after the text: `--mouse click:12,4` clicks \
                     0-based column 12, row 4 (repeatable, in order with `--key`).\n\n\
                     EVENT is `[MODS+]ACTION[-BUTTON]:COL,ROW`. ACTION is click, press, \
                     drag, release, wheel-up, wheel-down, wheel-left or wheel-right; \
                     BUTTON is left (the default), middle or right; MODS are shift, alt \
                     and ctrl. COL,ROW count from 0, as `search` and `capture` do.\n\n\
                     Encoded against the program's mouse modes. Refused with nothing \
                     sent when the program has not turned on reporting for the event \
                     or the cell is off the grid.",
                ),
        )
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        Self::augment_args(cmd)
    }
}

/// The keymap chord grammar (docs/reference/config.md `[keymap]`), so
/// `--key up` and a config binding spell a keystroke identically; a
/// parse failure is a clap usage error (exit 2).
pub(super) fn parse_chord_arg(s: &str) -> Result<felis_client_core::Chord, String> {
    s.parse().map_err(|e| format!("{e}"))
}

/// `0` a command completed (its exit code goes to stdout, never this
/// process's status), `1` timeout or session end. Human framing prints
/// the code in decimal, `-` for a bare `D`; the result object carries
/// `exit_code`, omitted for a bare `D`.
fn report_wait_outcome(out: &Reporter, end: WaitEnd, secs: u64) -> i32 {
    match end {
        WaitEnd::Completed { id, exit_code } => {
            if out.machine() {
                out.result(&SessionRef {
                    exit_code,
                    ..SessionRef::new(id)
                });
            } else {
                match exit_code {
                    Some(code) => stdoutln!("{code}"),
                    None => stdoutln!("-"),
                }
            }
            0
        }
        WaitEnd::NotTaken | WaitEnd::TimedOut => out.fail(
            ErrorKind::Timeout,
            format!("wait: no command completed within {secs}s"),
        ),
        WaitEnd::SessionEnded => out.fail(
            ErrorKind::SessionEnded,
            "wait: session ended before a command completed",
        ),
    }
}

pub(super) async fn cmd_kill<R, W>(
    mut conn: Connection<R, W>,
    out: &Reporter,
    id_prefix: &str,
) -> Result<i32>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let resolved = match conn.destroy_session(id_prefix.to_owned()).await {
        Ok(r) => r,
        Err(e) => {
            return Ok(out.fail(
                ErrorKind::Protocol,
                format!("kill session `{id_prefix}`: {e}"),
            ));
        }
    };
    let id = match require_resolved(out, resolved, id_prefix) {
        Ok(id) => id,
        Err(code) => return Ok(code),
    };
    out.result(&SessionRef::new(id));
    Ok(0)
}

pub(super) async fn cmd_tag<R, W>(
    mut conn: Connection<R, W>,
    out: &Reporter,
    id_prefix: &str,
    add: Vec<String>,
    remove: Vec<String>,
) -> Result<i32>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let (resolved, tags, denied) = match conn.set_tags(id_prefix.to_owned(), add, remove).await {
        Ok(r) => r,
        Err(e) => {
            return Ok(out.fail(
                ErrorKind::Protocol,
                format!("tag session `{id_prefix}`: {e}"),
            ));
        }
    };
    let resolved = match require_resolved(out, resolved, id_prefix) {
        Ok(id) => id,
        Err(code) => return Ok(code),
    };
    if let Some(reason) = denied {
        // Exit 1 like a failed resolution: the daemon refused the
        // request, not the transport.
        return Ok(out.fail(
            ErrorKind::InvalidRequest,
            format!("tag session `{id_prefix}`: {reason}"),
        ));
    }
    // An emptied set prints a blank line / empty array with exit 0,
    // distinguishable from the not-found exit 1.
    if out.machine() {
        out.result(&tag_result(resolved, &tags));
    } else {
        stdoutln!("{}", tags.join(" "));
    }
    Ok(0)
}

/// `tags` is always present and arrives sorted from the daemon,
/// matching `list`/`info`.
pub(super) fn tag_result(id: u128, tags: &[String]) -> TagResult {
    TagResult {
        id: SessionHex(id).to_string(),
        tags: tags.to_vec(),
    }
}

/// Exit 0 once the session is back in the pool, whether or not a
/// client had to be evicted: the post-condition is the same.
/// `was_attached` informs the result object, not the exit code.
pub(super) async fn cmd_evict<R, W>(
    mut conn: Connection<R, W>,
    out: &Reporter,
    id_prefix: &str,
) -> Result<i32>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let (resolved, was_attached) = match conn.force_detach(id_prefix.to_owned()).await {
        Ok(r) => r,
        Err(e) => {
            return Ok(out.fail(
                ErrorKind::Protocol,
                format!("evict session `{id_prefix}`: {e}"),
            ));
        }
    };
    let id = match require_resolved(out, resolved, id_prefix) {
        Ok(id) => id,
        Err(code) => return Ok(code),
    };
    tracing::debug!(was_attached, "evict complete");
    out.result(&SessionRef {
        was_attached: Some(was_attached),
        ..SessionRef::new(id)
    });
    Ok(0)
}

pub(super) fn parse_env_pair(raw: &str) -> Result<(String, String), String> {
    raw.split_once('=')
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .ok_or_else(|| format!("`{raw}` is not `KEY=VAL`"))
}

/// Explicit `--cwd` wins. Local spawns inherit caller's cwd (or anchor
/// relative `--cwd` to it) rather than using the daemon's frozen cwd.
/// Remote `--host` spawns default to the remote cwd and pass relative
/// paths through untouched. Not `to_string_lossy`: the daemon chdirs
/// into what it is sent, so a lossy path spawns nothing.
pub(super) fn resolve_spawn_cwd(
    explicit: Option<&str>,
    is_local: bool,
    current: Option<PathBuf>,
) -> Result<String> {
    let utf8 = |p: PathBuf| {
        p.to_str()
            .map(str::to_owned)
            .with_context(|| format!("the spawn cwd `{}` is not valid UTF-8", p.display()))
    };
    match explicit {
        Some(c) if is_local && !Path::new(c).is_absolute() => {
            current.map_or_else(|| Ok(c.to_string()), |dir| utf8(dir.join(c)))
        }
        Some(c) => Ok(c.to_string()),
        None if is_local => current.map_or_else(|| Ok(String::new()), utf8),
        None => Ok(String::new()),
    }
}

/// Staged pre-dial because the cwd resolution reads this process's own
/// cwd. Empty `cmd` falls back to the daemon's default factory.
pub(super) fn spawn_args_for(
    target: &Reconnector,
    cwd: Option<&str>,
    env: &[(String, String)],
    rows: Option<u32>,
    cols: Option<u32>,
    tags: Vec<String>,
    cmd: &[String],
) -> Result<felis_client_core::protocol::SpawnArgs> {
    let args = felis_client_core::protocol::SpawnArgs {
        cwd: resolve_spawn_cwd(
            cwd,
            matches!(target.carrier, Carrier::Local(_)),
            std::env::current_dir().ok(),
        )?,
        env: env.to_vec(),
        // Absent geometry is the daemon's default; the flags are a
        // mutually-required pair, so a half-named grid never gets here.
        dims: rows
            .zip(cols)
            .map(|(rows, cols)| felis_client_core::protocol::RequestedDims {
                rows,
                cols,
                pixel_w: 0,
                pixel_h: 0,
            }),
        tags,
        ..spawn_args_from_cli(cmd.to_vec())
    };
    // Same carrier question as the cwd: only a local dial's environment
    // describes the host the child will run on.
    Ok(felis_client_core::env_base::fill_for_carrier(
        args,
        &target.carrier,
    ))
}

pub(super) async fn spawn_on<R, W>(
    mut conn: Connection<R, W>,
    out: &Reporter,
    spawn_args: felis_client_core::protocol::SpawnArgs,
) -> Result<i32>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let ack = match conn.spawn_session(spawn_args).await {
        Ok(a) => a,
        // A typed refusal is not a protocol break: the daemon named a
        // reason in a frame this build understands.
        Err(ConnectError::CreateFailed { reason, detail }) => {
            return Ok(out.fail(
                ErrorKind::from_create_failure(reason),
                format!("spawn session: {detail}"),
            ));
        }
        Err(e) => {
            return Ok(out.fail(ErrorKind::Protocol, format!("spawn session: {e}")));
        }
    };
    // Human framing prints the bare full id, pipeable into
    // `felis attach $(felis sessions spawn ...)`; only the full id
    // carries the never-reused guarantee, and this one is meant to be
    // stored.
    if out.machine() {
        out.result(&SessionRef::new(ack.id));
    } else {
        stdoutln!("{}", SessionHex(ack.id));
    }
    Ok(0)
}

/// Bare `-` is the only stdin trigger; anything else is the payload
/// itself.
pub(super) fn collect_send_payload(
    text: &str,
    cap: usize,
    stdin: impl Read,
) -> Result<(Vec<u8>, usize)> {
    if text == "-" {
        return read_send_payload(stdin, cap);
    }
    Ok((text.as_bytes().to_vec(), text.len()))
}

/// Reads bounded payload to prevent allocating huge files before refusal.
/// Reads up to `cap + 1` bytes into memory, then counts any remaining
/// bytes without buffering them so refusals report total payload size.
pub(super) fn read_send_payload(mut source: impl Read, cap: usize) -> Result<(Vec<u8>, usize)> {
    let mut buf = Vec::new();
    (&mut source)
        .take(cap as u64 + 1)
        .read_to_end(&mut buf)
        .context("read text from stdin")?;
    let mut len = buf.len();
    if len > cap {
        let rest =
            std::io::copy(&mut source, &mut std::io::sink()).context("read text from stdin")?;
        len = len.saturating_add(usize::try_from(rest).unwrap_or(usize::MAX));
    }
    Ok((buf, len))
}
