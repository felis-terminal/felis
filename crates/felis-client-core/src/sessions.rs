//! The session verbs a headless client runs over one [`Connection`],
//! with typed results. A stream verb that returns before its stream's
//! terminal (a deadline, a stall, a dropped [`Search`]) leaves it open:
//! later stream verbs on the connection refuse with [`Error::Shared`].

mod plan;
#[cfg(test)]
mod tests;

use std::time::Duration;

use felis_protocol::messages::{
    InfoOutcome, OpsToClientMsg, Phase, RegionSource, RegionToClientMsg, RegionToDaemonMsg,
    SearchOptions, SearchSource, SearchToClientMsg, SearchToDaemonMsg, SendOutcome, SendRefusal,
    SessionInfo, StreamErrorReason, StreamId,
};
use felis_transport::ClientDriver;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;

pub use self::plan::{PayloadKind, PlanError, SendPlan, StepOrigin, key_event};
use crate::connector::{
    ConnectError, Connection, Event, StreamItem, check_session_addressed, check_value_minor,
};
use crate::session_id::{SessionPrefixError, validate_session_id_prefix};

/// How long a capture may take as a whole.
pub const CAPTURE_DEADLINE: Duration = Duration::from_secs(5);

/// How long a search may go between two answers.
pub const SEARCH_SILENCE: Duration = Duration::from_secs(10);

#[derive(Debug, Error)]
pub enum Error {
    /// Not 1 to 32 hex digits; nothing was sent.
    #[error("{0}")]
    InvalidPrefix(String),
    #[error(transparent)]
    Prefix(#[from] SessionPrefixError),
    /// The prefix lookup failed on the wire.
    #[error("session info: {0}")]
    Lookup(ConnectError),
    #[error(transparent)]
    Connect(#[from] ConnectError),
    /// A stream verb reads every event on the connection, so it needs
    /// one that is unattached and has no other stream open.
    #[error("the connection is attached or already has a stream open; dial a new one")]
    Shared,
    /// The connection ended before the stream's terminal.
    #[error("the daemon closed the connection")]
    Closed,
    #[error("the daemon did not answer within {}s", .0.as_secs())]
    Stalled(Duration),
    #[error(transparent)]
    Failed(#[from] StreamFailure),
    /// The daemon wrote none of the send, or not the step `origin` names.
    #[error("{detail}")]
    Refused {
        reason: SendRefusal,
        origin: Option<StepOrigin>,
        detail: String,
    },
}

/// A stream's error terminal.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[error("{}: {detail}", reason.as_str())]
pub struct StreamFailure {
    pub reason: StreamErrorReason,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub session: SessionInfo,
    /// The shortest prefix that names the session in the daemon's pool.
    pub short_id: String,
}

/// # Errors
/// [`Error::Prefix`] for a prefix naming no session or several.
pub async fn resolve<R, W>(conn: &mut Connection<R, W>, prefix: &str) -> Result<Resolved, Error>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let outcome = conn
        .session_info(checked(prefix)?)
        .await
        .map_err(Error::Lookup)?;
    match outcome {
        InfoOutcome::Found { session, short_id } => Ok(Resolved {
            session: *session,
            short_id,
        }),
        InfoOutcome::NoMatch => Err(no_match(prefix)),
        InfoOutcome::Ambiguous { matches } => Err(ambiguous(prefix, matches)),
    }
}

/// Whether `session` carries any of `tags`; an empty filter passes all.
#[must_use]
pub fn has_any_tag(session: &SessionInfo, tags: &[String]) -> bool {
    tags.is_empty() || session.tags.iter().any(|t| tags.contains(t))
}

/// The session's full id once it took the last step. An empty plan
/// writes nothing and only resolves `prefix`.
///
/// # Errors
/// [`Error::Refused`] when the daemon wrote nothing.
pub async fn send<R, W>(
    conn: &mut Connection<R, W>,
    prefix: &str,
    plan: SendPlan,
) -> Result<u128, Error>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if plan.is_empty() {
        return Ok(resolve(conn, prefix).await?.session.id);
    }
    let (steps, origins) = plan.into_parts();
    let outcome = conn.send_steps(checked(prefix)?, steps).await?;
    sent(outcome, prefix, &origins)
}

/// How a [`send_and_wait`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitEnd {
    /// `exit_code` is `None` for a bare `OSC 133 ; D`.
    Completed {
        id: u128,
        exit_code: Option<u32>,
    },
    /// The deadline passed before the session took the input.
    NotTaken,
    /// The session took the input; no command completed by the deadline.
    TimedOut,
    SessionEnded,
}

/// Wait for the next command to complete; `deadline` bounds the whole
/// wait. The daemon watches before it writes, so an instant one is seen.
///
/// # Errors
/// As [`send`], or a connection that failed mid-wait.
pub async fn send_and_wait<R, W>(
    conn: &mut Connection<R, W>,
    prefix: &str,
    plan: SendPlan,
    deadline: Option<Instant>,
) -> Result<WaitEnd, Error>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    check_session_addressed(conn.effective_minor)?;
    exclusive(conn)?;
    let (steps, origins) = plan.into_parts();
    let stream = conn.open_send_and_wait(checked(prefix)?, steps).await?;
    let mut taken = None;
    let mut settled = None;
    let mut refused = None;
    let ended = loop {
        match next_on(conn, stream, deadline).await? {
            // Its terminal follows; read it so the stream closes here.
            Next::Item(StreamItem::Ops(OpsToClientMsg::WaitSent { outcome })) => {
                match sent(outcome, prefix, &origins) {
                    Ok(id) => taken = Some(id),
                    Err(err) => refused = Some(err),
                }
            }
            Next::Item(StreamItem::Ops(OpsToClientMsg::Mark { exit_code })) => {
                settled = taken.map(|id| WaitEnd::Completed { id, exit_code });
            }
            Next::Item(_) => {}
            // The daemon ends the watch `Unavailable` when the session
            // ends with no mark.
            Next::Failed(_) | Next::Eof => break WaitEnd::SessionEnded,
            Next::Elapsed if taken.is_none() => break WaitEnd::NotTaken,
            Next::End { .. } | Next::Elapsed => break WaitEnd::TimedOut,
        }
    };
    if let Some(err) = refused {
        return Err(err);
    }
    Ok(settled.unwrap_or(ended))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureOptions {
    pub source: RegionSource,
    /// Ask for each row's SGR reconstruction beside its text.
    pub ansi: bool,
    /// Keep only the last rows, cut by the daemon.
    pub max_rows: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedRow {
    /// In the region's own coordinates: scrollback negative, the live
    /// grid from 0, a mark range from 0.
    pub row: i32,
    pub text: String,
    pub ansi: Option<String>,
    pub soft_wrap_continued: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub rows: Vec<CapturedRow>,
    /// The exit code of the command a mark range closes on.
    pub exit_code: Option<u32>,
    /// The stream's error terminal: the rows before it stand, but the
    /// capture is not complete.
    pub failed: Option<StreamFailure>,
}

/// Capture one session's rows within [`CAPTURE_DEADLINE`].
///
/// # Errors
/// [`Error::Closed`] and [`Error::Stalled`] for a stream without its
/// terminal, so a truncated capture never passes for a complete one.
pub async fn capture<R, W>(
    conn: &mut Connection<R, W>,
    prefix: &str,
    options: CaptureOptions,
) -> Result<Capture, Error>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    // A daemon without session-addressed reads is refused before the
    // lookup writes anything.
    check_session_addressed(conn.effective_minor)?;
    exclusive(conn)?;
    let session = resolve(conn, prefix).await?.session.id;
    let stream = conn
        .open_session_stream(&RegionToDaemonMsg::Rows {
            source: options.source,
            ansi: options.ansi,
            max_rows: options.max_rows,
            session: Some(session),
        })
        .await?;
    let deadline = Instant::now() + CAPTURE_DEADLINE;
    let mut capture = Capture {
        rows: Vec::new(),
        exit_code: None,
        failed: None,
    };
    loop {
        match next_on(conn, stream, Some(deadline)).await? {
            Next::Item(StreamItem::Region(RegionToClientMsg::Row {
                row,
                text,
                ansi,
                soft_wrap_continued,
            })) => capture.rows.push(CapturedRow {
                row,
                text,
                ansi,
                soft_wrap_continued,
            }),
            // The stream is not over until its terminal lands.
            Next::Item(StreamItem::Region(RegionToClientMsg::RowsDone { exit_code })) => {
                capture.exit_code = exit_code;
            }
            Next::Item(_) => {}
            Next::End { .. } => return Ok(capture),
            Next::Failed(failure) => {
                capture.failed = Some(failure);
                return Ok(capture);
            }
            Next::Eof => return Err(Error::Closed),
            Next::Elapsed => return Err(Error::Stalled(CAPTURE_DEADLINE)),
        }
    }
}

/// A search's matches as the daemon finds them.
pub struct Search<'c, R, W> {
    conn: &'c mut Connection<R, W>,
    stream: StreamId,
    count: Option<u32>,
}

/// Open a search of one session.
///
/// # Errors
/// [`ConnectError::MinorTooOld`] before the lookup when the daemon
/// predates `source`: it would ignore the field and search scrollback.
pub async fn search<'c, R, W>(
    conn: &'c mut Connection<R, W>,
    prefix: &str,
    query: String,
    options: SearchOptions,
    source: SearchSource,
) -> Result<Search<'c, R, W>, Error>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut msg = SearchToDaemonMsg::Query {
        query,
        options,
        source,
        session: None,
    };
    check_session_addressed(conn.effective_minor)?;
    check_value_minor(&msg, conn.effective_minor)?;
    exclusive(conn)?;
    let id = resolve(conn, prefix).await?.session.id;
    let SearchToDaemonMsg::Query { session, .. } = &mut msg;
    *session = Some(id);
    let stream = conn.open_session_stream(&msg).await?;
    Ok(Search {
        conn,
        stream,
        count: None,
    })
}

impl<R, W> Search<'_, R, W>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    /// The next match, or `None` once the daemon ended the search.
    ///
    /// # Errors
    /// [`Error::Failed`] for the daemon's error terminal, and
    /// [`Error::Stalled`] after [`SEARCH_SILENCE`] without an answer.
    pub async fn next(&mut self) -> Result<Option<SearchToClientMsg>, Error> {
        if self.count.is_some() {
            return Ok(None);
        }
        loop {
            let silence = Some(Instant::now() + SEARCH_SILENCE);
            match next_on(self.conn, self.stream, silence).await? {
                Next::Item(StreamItem::Search(msg)) => return Ok(Some(msg)),
                Next::Item(_) => {}
                Next::End { count } => {
                    self.count = Some(count);
                    return Ok(None);
                }
                Next::Failed(failure) => return Err(failure.into()),
                Next::Eof => return Err(Error::Closed),
                Next::Elapsed => return Err(Error::Stalled(SEARCH_SILENCE)),
            }
        }
    }

    /// The daemon's own tally, once [`Self::next`] returned `None`.
    #[must_use]
    pub const fn count(&self) -> Option<u32> {
        self.count
    }
}

enum Next {
    Item(StreamItem),
    End { count: u32 },
    Failed(StreamFailure),
    Eof,
    Elapsed,
}

fn exclusive<R, W>(conn: &Connection<R, W>) -> Result<(), Error> {
    if conn.driver.phase() == Phase::Setup && conn.driver.outstanding_streams() == 0 {
        Ok(())
    } else {
        Err(Error::Shared)
    }
}

/// The next event on `stream`. On a connection [`exclusive`] admitted,
/// anything else is a daemon fault, never an event to drop.
async fn next_on<R, W>(
    conn: &mut Connection<R, W>,
    stream: StreamId,
    deadline: Option<Instant>,
) -> Result<Next, Error>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let event = match deadline {
        Some(deadline) => match tokio::time::timeout_at(deadline, conn.next_event()).await {
            Ok(event) => event?,
            Err(_elapsed) => return Ok(Next::Elapsed),
        },
        None => conn.next_event().await?,
    };
    Ok(match event {
        None => Next::Eof,
        Some(Event::Item { stream: id, item }) if id == stream => Next::Item(item),
        Some(Event::End { stream: id, count }) if id == stream => Next::End { count },
        Some(Event::Failed {
            stream: id,
            reason,
            detail,
        }) if id == stream => Next::Failed(StreamFailure { reason, detail }),
        Some(_) => {
            return Err(ConnectError::Driver(ClientDriver::unexpected(
                "an event of the session verb's own stream",
                "an event outside it",
            ))
            .into());
        }
    })
}

fn sent(outcome: SendOutcome, prefix: &str, origins: &[StepOrigin]) -> Result<u128, Error> {
    match outcome {
        SendOutcome::Sent { id } => Ok(id),
        SendOutcome::NoMatch => Err(no_match(prefix)),
        SendOutcome::Ambiguous { matches } => Err(ambiguous(prefix, matches)),
        SendOutcome::Refused {
            reason,
            step,
            detail,
        } => Err(Error::Refused {
            reason,
            origin: step
                .and_then(|step| origins.get(usize::try_from(step).ok()?))
                .copied(),
            detail,
        }),
    }
}

fn checked(prefix: &str) -> Result<String, Error> {
    validate_session_id_prefix(prefix).map_err(Error::InvalidPrefix)
}

fn no_match(prefix: &str) -> Error {
    SessionPrefixError::NoMatch {
        prefix: prefix.to_owned(),
    }
    .into()
}

fn ambiguous(prefix: &str, matches: u32) -> Error {
    SessionPrefixError::Ambiguous {
        prefix: prefix.to_owned(),
        matches: matches as usize,
    }
    .into()
}
