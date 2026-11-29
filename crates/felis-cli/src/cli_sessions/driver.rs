use std::ops::ControlFlow;

use anyhow::Result;
use felis_client_core::protocol::{
    OpsToClientMsg, RegionToClientMsg, SearchToClientMsg, StreamErrorReason, StreamId,
};
use felis_client_core::{ConnectError, Connection, Event, StreamItem};
use tokio::io::{AsyncRead, AsyncWrite};

pub(super) enum DrainTick {
    /// The per-attempt read timed out; the wall-clock deadline has not
    /// elapsed.
    TimedOut,
    DeadlineExceeded,
    Eof,
    /// The read failed below the driver.
    Error(ConnectError),
    /// The driver refused a frame. Fatal: the peer has already lost
    /// the stream position that would make the next frame meaningful,
    /// so no caller may answer this with [`Stall::Retry`].
    Corrupt(ConnectError),
}

pub(super) enum Stall {
    Retry,
    /// Stop with no error; [`drain_frames`] returns `Ok(false)`.
    Stop,
    /// Stop with a hard failure; the caller propagates the exit code
    /// without running its bookend (`Detach`), since the connection is
    /// presumed broken.
    Fail(i32),
}

pub(super) enum Drained<M> {
    Item(M),
    End {
        /// The daemon's own tally.
        count: u32,
    },
    Failed {
        reason: StreamErrorReason,
        detail: String,
    },
}

pub(super) fn ops_item(item: StreamItem) -> Option<OpsToClientMsg> {
    match item {
        StreamItem::Ops(msg) => Some(msg),
        _ => None,
    }
}

pub(super) fn region_item(item: StreamItem) -> Option<RegionToClientMsg> {
    match item {
        StreamItem::Region(msg) => Some(msg),
        _ => None,
    }
}

pub(super) fn search_item(item: StreamItem) -> Option<SearchToClientMsg> {
    match item {
        StreamItem::Search(msg) => Some(msg),
        _ => None,
    }
}

/// Drains `stream` until it terminates or `on_frame`/`on_stall` halts.
/// Events for anything else on the connection pass; a refused frame
/// aborts, since it leaves the stream's boundaries unknown.
/// Returns `Ok(true)` if stopped by `on_frame`, `Ok(false)` on `Stall::Stop`.
pub(super) async fn drain_frames<R, W, M>(
    conn: &mut Connection<R, W>,
    stream: StreamId,
    deadline: Option<tokio::time::Instant>,
    per_attempt: std::time::Duration,
    pick: impl Fn(StreamItem) -> Option<M>,
    mut on_stall: impl FnMut(DrainTick) -> Stall,
    mut on_frame: impl FnMut(Drained<M>) -> ControlFlow<()>,
) -> Result<bool, i32>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    loop {
        if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
            return match on_stall(DrainTick::DeadlineExceeded) {
                Stall::Fail(code) => Err(code),
                Stall::Retry | Stall::Stop => Ok(false),
            };
        }
        let tick = match tokio::time::timeout(per_attempt, conn.next_event()).await {
            Ok(Ok(Some(event))) => Ok(event),
            Ok(Ok(None)) => Err(DrainTick::Eof),
            // A retry would re-read past a frame that already broke the
            // contract, so every answer but `Fail` collapses to a stop.
            Ok(Err(err @ ConnectError::Driver(_))) => {
                return match on_stall(DrainTick::Corrupt(err)) {
                    Stall::Fail(code) => Err(code),
                    Stall::Retry | Stall::Stop => Ok(false),
                };
            }
            Ok(Err(err)) => Err(DrainTick::Error(err)),
            Err(_) => Err(DrainTick::TimedOut),
        };
        let event = match tick {
            Ok(event) => event,
            Err(tick) => match on_stall(tick) {
                Stall::Fail(code) => return Err(code),
                Stall::Stop => return Ok(false),
                Stall::Retry => continue,
            },
        };
        let drained = match event {
            Event::Item { stream: id, item } if id == stream => match pick(item) {
                Some(msg) => Drained::Item(msg),
                None => continue,
            },
            Event::End { stream: id, count } if id == stream => Drained::End { count },
            Event::Failed {
                stream: id,
                reason,
                detail,
            } if id == stream => Drained::Failed { reason, detail },
            _ => continue,
        };
        if on_frame(drained) == ControlFlow::Break(()) {
            return Ok(true);
        }
    }
}
