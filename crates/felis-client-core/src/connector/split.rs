//! A connection split for a client that reads on one task and sends from
//! another: [`EventReader`] yields typed events, [`Outbox`] queues sends
//! without awaiting, and [`EventWriter`] drains the queue onto the wire.
//! All three share one driver, so an id the outbox issues is live before
//! its answer can arrive.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use felis_protocol::{
    codec::{Correlated, WireCodec},
    convert::WireError,
    messages::{
        ConnToDaemonMsg, Correlation, Directed, InputMsg, RequestId, SessionToDaemonMsg, StreamId,
    },
    minor::MinorGated,
};
use felis_transport::{
    ClientDriver, DriverError, FrameReader, FrameWriter, OwnedFrame, TransportError,
};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;

use super::events::{Event, decode_event};
use super::{ConnectError, Connection};
use crate::outgoing::{OutgoingFrame, OutgoingFull, OutgoingQueue};
use crate::stream::{OpenFrom, begin_stream};

type SharedDriver = Arc<Mutex<ClientDriver>>;

struct Shared {
    queue: Mutex<OutgoingQueue>,
    /// Woken on every push and once when the last [`Outbox`] drops.
    ready: Notify,
    closed: AtomicBool,
    /// Latched by the first refused or failed send: an ordered message
    /// is gone, so the connection is over even if the queue later drains.
    lost: AtomicBool,
    /// Wakes a reader parked on the wire once [`Self::lost`] is set.
    lost_wake: Notify,
}

impl Shared {
    fn lose(&self) {
        self.lost.store(true, Ordering::Release);
        self.lost_wake.notify_one();
    }

    fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    fn queue(&self) -> MutexGuard<'_, OutgoingQueue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Why a send through an [`Outbox`] did not reach the queue.
#[derive(Debug, Error)]
pub enum SendError {
    /// A field past its per-operation limit
    /// ([`crate::protocol::limits`]). Nothing was sent, so the connection
    /// is still usable.
    #[error("{field} carried {len} {unit}, over the {cap} limit")]
    OverLimit {
        field: &'static str,
        len: usize,
        cap: usize,
        unit: &'static str,
    },
    /// Needs a later protocol minor than the daemon speaks. Nothing was
    /// sent.
    #[error("{what} needs protocol minor {needs}; the daemon speaks {effective}")]
    MinorTooOld {
        what: &'static str,
        needs: u16,
        effective: u16,
    },
    /// Unsendable as written for any other reason. Nothing was sent.
    #[error("not sendable: {0}")]
    Invalid(TransportError),
    /// The connection has no id left to issue. Nothing was queued.
    #[error("no id left on this connection: {0}")]
    Exhausted(DriverError),
    /// The queue is past its cap: the carrier has stopped draining. The
    /// connection is lost from this send on.
    #[error("the send queue is full ({} bytes queued)", .0.queued)]
    Full(OutgoingFull),
    /// An earlier send was refused or failed; nothing is queued after it.
    #[error("the connection is lost")]
    Lost,
}

impl From<TransportError> for SendError {
    fn from(err: TransportError) -> Self {
        match err {
            TransportError::Wire(WireError::OverLimit {
                field,
                len,
                cap,
                unit,
            }) => Self::OverLimit {
                field,
                len,
                cap,
                unit,
            },
            TransportError::MinorTooOld {
                what,
                needs,
                effective,
            } => Self::MinorTooOld {
                what,
                needs,
                effective,
            },
            other => Self::Invalid(other),
        }
    }
}

impl<R, W> Connection<R, W> {
    /// Split for a client that reads and sends on different tasks. The
    /// frames a verb parked while it waited come first out of the reader.
    #[must_use]
    pub fn into_split(self) -> (EventReader<R>, Outbox, EventWriter<W>) {
        let effective_minor = self.effective_minor;
        let driver = Arc::new(Mutex::new(self.driver));
        let shared = Arc::new(Shared {
            queue: Mutex::new(OutgoingQueue::default()),
            ready: Notify::new(),
            closed: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            lost_wake: Notify::new(),
        });
        (
            EventReader {
                reader: self.reader,
                driver: Arc::clone(&driver),
                pending: self.pending,
                shared: Arc::clone(&shared),
            },
            Outbox {
                inner: Arc::new(OutboxInner {
                    driver,
                    shared: Arc::clone(&shared),
                    effective_minor,
                }),
            },
            EventWriter {
                writer: self.writer,
                shared,
                drained: false,
            },
        )
    }
}

pub struct EventReader<R> {
    reader: FrameReader<R>,
    driver: SharedDriver,
    pending: VecDeque<OwnedFrame>,
    shared: Arc<Shared>,
}

impl<R: AsyncRead + Unpin> EventReader<R> {
    /// The next event, or `None` at the daemon's hangup.
    ///
    /// # Errors
    /// A refused frame or a failed read, which leave the connection
    /// unusable; [`ConnectError::SendLost`] once the outbox lost it.
    pub async fn next(&mut self) -> Result<Option<Event>, ConnectError> {
        loop {
            let frame = if let Some(frame) = self.pending.pop_front() {
                frame
            } else {
                let lost = self.shared.lost_wake.notified();
                tokio::pin!(lost);
                lost.as_mut().enable();
                if self.shared.is_lost() {
                    return Err(ConnectError::SendLost);
                }
                tokio::select! {
                    biased;
                    () = &mut lost => return Err(ConnectError::SendLost),
                    read = self.reader.next_frame() => match read? {
                        Some(frame) => frame,
                        None => return Ok(None),
                    },
                }
            };
            let decoded = {
                let mut driver = self.driver.lock().unwrap_or_else(PoisonError::into_inner);
                decode_event(&mut driver, &frame)?
            };
            if let Some(event) = decoded {
                return Ok(Some(event));
            }
        }
    }
}

/// The sending half: synchronous, never awaits, cheap to clone. The
/// writer stops once every clone is dropped and the queue has drained, so
/// a last `Detach` queued before the drop still goes out.
#[derive(Clone)]
pub struct Outbox {
    inner: Arc<OutboxInner>,
}

struct OutboxInner {
    driver: SharedDriver,
    shared: Arc<Shared>,
    effective_minor: u16,
}

impl Drop for OutboxInner {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        self.shared.ready.notify_one();
    }
}

impl Outbox {
    /// `min(ours, the daemon's)`: the writer refuses any frame that needs
    /// a later minor.
    #[must_use]
    pub fn effective_minor(&self) -> u16 {
        self.inner.effective_minor
    }

    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.inner.shared.is_lost()
    }

    /// End the connection from the client's side, as a refused send
    /// would: later sends return [`SendError::Lost`] and the reader ends
    /// with [`ConnectError::SendLost`].
    pub fn mark_lost(&self) {
        self.inner.shared.lose();
    }

    /// Queue input, coalescing it with a queued value it supersedes.
    ///
    /// # Errors
    /// As [`Self::send`]; [`SendError::OverLimit`] and
    /// [`SendError::MinorTooOld`] queue nothing.
    pub fn send_input(&self, msg: &InputMsg) -> Result<(), SendError> {
        self.gate(msg)?;
        self.send(OutgoingFrame::input(msg)?)
    }

    /// Queue a session-family message: resize, scroll, theme, detach.
    ///
    /// # Errors
    /// As [`Self::send_input`].
    pub fn send_session(&self, msg: &SessionToDaemonMsg) -> Result<(), SendError> {
        self.gate(msg)?;
        self.send(OutgoingFrame::ordered(msg)?)
    }

    /// Queue a frame that needs no id.
    ///
    /// # Errors
    /// [`SendError::Full`] for the send that finds the queue past its cap,
    /// and [`SendError::Lost`] for every send after it.
    pub fn send(&self, frame: OutgoingFrame) -> Result<(), SendError> {
        self.push(&mut self.inner.shared.queue(), frame)
    }

    /// Issue the next request id and queue `msg` under it as one step, so
    /// clones enqueue in the id order the daemon checks.
    ///
    /// # Errors
    /// See [`SendError`]; any failure once the id is issued loses the link.
    pub fn request<M: Correlated + MinorGated + Directed>(
        &self,
        msg: &M,
    ) -> Result<RequestId, SendError> {
        self.ensure_live()?;
        self.check(msg)?;
        let mut driver = self.lock_driver();
        let id = driver.issue_request().map_err(SendError::Exhausted)?;
        self.queue_issued(msg, Correlation::request(id))?;
        drop(driver);
        Ok(id)
    }

    /// Open the next stream with `msg` as its opener, as one step; see
    /// [`Self::request`].
    ///
    /// # Errors
    /// As [`Self::request`].
    pub fn open_stream<M: Correlated + MinorGated + Directed>(
        &self,
        msg: &M,
        from: OpenFrom,
    ) -> Result<StreamId, SendError> {
        self.ensure_live()?;
        self.check(msg)?;
        let mut driver = self.lock_driver();
        let id = begin_stream(&mut driver, from).map_err(SendError::Exhausted)?;
        self.queue_issued(msg, Correlation::stream(id))?;
        drop(driver);
        Ok(id)
    }

    /// Cancel a stream this connection opened. Its one terminal still
    /// arrives; items already on the wire are dropped by the reader.
    ///
    /// # Errors
    /// As [`Self::send`].
    pub fn cancel_stream(&self, stream_id: StreamId) -> Result<(), SendError> {
        self.ensure_live()?;
        let mut driver = self.lock_driver();
        driver.cancel_stream(stream_id);
        let frame = OutgoingFrame::ordered(&ConnToDaemonMsg::Cancel { stream_id })
            .map_err(SendError::from)?;
        let pushed = self.push(&mut self.inner.shared.queue(), frame);
        drop(driver);
        pushed
    }

    /// Before the driver is touched, so a lost connection issues no id
    /// and retires no stream; [`Self::push`] checks again under the lock.
    fn ensure_live(&self) -> Result<(), SendError> {
        if self.inner.shared.is_lost() {
            return Err(SendError::Lost);
        }
        Ok(())
    }

    /// Checked before an id is issued: a frame refused after the
    /// allocation would leave the daemon a skipped id.
    fn check<M: WireCodec + MinorGated>(&self, msg: &M) -> Result<(), SendError> {
        WireCodec::validate(msg).map_err(|err| SendError::from(TransportError::from(err)))?;
        self.gate(msg)
    }

    /// The writer would refuse the frame and lose the connection with it.
    fn gate<M: MinorGated>(&self, msg: &M) -> Result<(), SendError> {
        let requires = msg.requires();
        if requires.minor > self.inner.effective_minor {
            return Err(SendError::MinorTooOld {
                what: requires.what,
                needs: requires.minor,
                effective: self.inner.effective_minor,
            });
        }
        Ok(())
    }

    fn queue_issued<M: Correlated + MinorGated + Directed>(
        &self,
        msg: &M,
        correlation: Correlation,
    ) -> Result<(), SendError> {
        let frame = match OutgoingFrame::correlated(msg, correlation) {
            Ok(frame) => frame,
            Err(err) => {
                self.inner.shared.lose();
                return Err(err.into());
            }
        };
        self.push(&mut self.inner.shared.queue(), frame)
    }

    /// Latched under the queue's lock, so the answer cannot depend on
    /// whether the writer drained in between.
    fn push(&self, queue: &mut OutgoingQueue, frame: OutgoingFrame) -> Result<(), SendError> {
        let shared = &self.inner.shared;
        if shared.is_lost() {
            return Err(SendError::Lost);
        }
        if let Err(full) = queue.push(frame) {
            shared.lose();
            return Err(SendError::Full(full));
        }
        shared.ready.notify_one();
        Ok(())
    }

    fn lock_driver(&self) -> MutexGuard<'_, ClientDriver> {
        self.inner
            .driver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// The writing half: a pump the client spawns and owns the lifetime of.
/// Dropped before [`Self::run`] has drained, it loses the connection:
/// queued and later sends have no path to the wire.
pub struct EventWriter<W> {
    writer: FrameWriter<W>,
    shared: Arc<Shared>,
    drained: bool,
}

impl<W> Drop for EventWriter<W> {
    fn drop(&mut self) {
        if !self.drained {
            self.shared.lose();
        }
    }
}

impl<W: AsyncWrite + Unpin> EventWriter<W> {
    /// Write queued frames until every [`Outbox`] is dropped and the queue
    /// is empty.
    ///
    /// # Errors
    /// The first failed write or flush, which latches the connection lost.
    pub async fn run(mut self) -> Result<(), ConnectError> {
        while let Some(out) = recv(&self.shared).await {
            let written = match self.writer.send_checked_unflushed(out.frame()).await {
                Ok(()) => self.writer.flush().await,
                Err(err) => Err(err),
            };
            if let Err(err) = written {
                self.shared.lose();
                return Err(err.into());
            }
        }
        self.drained = true;
        Ok(())
    }

    /// The next queued frame without waiting, for a caller that writes
    /// on its own schedule instead of through [`Self::run`].
    #[must_use]
    pub fn try_next(&self) -> Option<OutgoingFrame> {
        self.shared.queue().pop()
    }
}

async fn recv(shared: &Shared) -> Option<OutgoingFrame> {
    loop {
        // Registered before the queue is inspected, so a push that lands
        // between the two is not a lost wakeup.
        let ready = shared.ready.notified();
        tokio::pin!(ready);
        ready.as_mut().enable();
        let next = shared.queue().pop();
        if next.is_some() {
            return next;
        }
        if shared.closed.load(Ordering::Acquire) {
            return None;
        }
        ready.await;
    }
}

#[cfg(test)]
mod tests;
