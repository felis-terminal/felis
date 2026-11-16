//! Inbound frames as typed events: the one place a client-side frame is
//! classified, decoded through the driver, and sorted by what it answers.

use felis_protocol::{
    MessageKind,
    codec::WireCodec,
    messages::{
        ConnToClientMsg, Correlation, Directed, GridMsg, ImageMsg, NotifyToClientMsg,
        OpsToClientMsg, PushMsg, RegionToClientMsg, RequestId, SearchToClientMsg,
        SessionToClientMsg, StreamErrorReason, StreamId, Subject,
    },
};
use felis_transport::{ClientDriver, Delivery, Incoming, OwnedFrame, Payload};

use super::ConnectError;

/// One daemon-to-client message, with what it answers already read off
/// its envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Grid(GridMsg),
    Image(ImageMsg),
    Push(PushMsg),
    /// A session-family message that answers no request: the attach and
    /// create outcomes.
    Session(SessionToClientMsg),
    /// The one reply to a request this connection issued; the driver has
    /// retired `request`.
    Reply {
        request: RequestId,
        reply: Reply,
    },
    /// The daemon's typed refusal of a request: its answer, not the end
    /// of the connection.
    Refused {
        request: RequestId,
        reason: StreamErrorReason,
        detail: String,
    },
    /// One item of a stream this connection opened.
    Item {
        stream: StreamId,
        item: StreamItem,
    },
    /// The stream's clean terminal, with the daemon's item count.
    End {
        stream: StreamId,
        count: u32,
    },
    /// The stream's failed terminal.
    Failed {
        stream: StreamId,
        reason: StreamErrorReason,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Ops(OpsToClientMsg),
    Region(RegionToClientMsg),
    Session(Box<SessionToClientMsg>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamItem {
    Ops(OpsToClientMsg),
    Region(RegionToClientMsg),
    Search(SearchToClientMsg),
    Notify(NotifyToClientMsg),
}

/// `Ok(None)` for a frame that carries nothing for the client: a cancel
/// racing its own terminal, or an item of a stream this side canceled.
/// Every frame the driver refuses is an error, and ends the connection.
pub(crate) fn decode_event(
    driver: &mut ClientDriver,
    frame: &OwnedFrame,
) -> Result<Option<Event>, ConnectError> {
    let payload = match driver.classify(frame)? {
        Incoming::Payload(payload) => payload,
        Incoming::CancelIgnored { .. } => return Ok(None),
        Incoming::Control(ConnToClientMsg::End { stream_id, count }) => {
            return Ok(Some(Event::End {
                stream: stream_id,
                count,
            }));
        }
        Incoming::Control(ConnToClientMsg::Error {
            subject,
            reason,
            detail,
        }) => {
            return Ok(Some(match subject {
                Subject::Stream(stream) => Event::Failed {
                    stream,
                    reason,
                    detail,
                },
                Subject::Request(request) => Event::Refused {
                    request,
                    reason,
                    detail,
                },
            }));
        }
        // The handshake arms are past by the time a client reads
        // events; one arriving now is a peer that lost the protocol.
        Incoming::Control(other) => {
            return Err(ClientDriver::unexpected(
                "a stream terminal or a request refusal",
                other.variant(),
            )
            .into());
        }
    };
    match payload.kind {
        MessageKind::Grid => {
            Ok(deliver::<GridMsg>(driver, &payload)?.map(|(msg, _)| Event::Grid(msg)))
        }
        MessageKind::Image => {
            Ok(deliver::<ImageMsg>(driver, &payload)?.map(|(msg, _)| Event::Image(msg)))
        }
        MessageKind::Push => {
            Ok(deliver::<PushMsg>(driver, &payload)?.map(|(msg, _)| Event::Push(msg)))
        }
        MessageKind::Session => deliver::<SessionToClientMsg>(driver, &payload)?
            .map(|(msg, correlation)| match correlation {
                None => Ok(Event::Session(msg)),
                Some(_) => sort(msg, correlation, |msg| Reply::Session(Box::new(msg)), None),
            })
            .transpose(),
        MessageKind::Ops => deliver::<OpsToClientMsg>(driver, &payload)?
            .map(|(msg, correlation)| sort(msg, correlation, Reply::Ops, Some(StreamItem::Ops)))
            .transpose(),
        MessageKind::Region => deliver::<RegionToClientMsg>(driver, &payload)?
            .map(|(msg, correlation)| {
                sort(msg, correlation, Reply::Region, Some(StreamItem::Region))
            })
            .transpose(),
        MessageKind::Search => deliver::<SearchToClientMsg>(driver, &payload)?
            .map(|(msg, correlation)| sort_item(msg, correlation, StreamItem::Search))
            .transpose(),
        MessageKind::Notify => deliver::<NotifyToClientMsg>(driver, &payload)?
            .map(|(msg, correlation)| sort_item(msg, correlation, StreamItem::Notify))
            .transpose(),
        // `admit_kind` refuses the families that never travel toward a
        // client, and `classify` answers `Conn` as a control frame.
        MessageKind::Input | MessageKind::Conn => {
            Err(ClientDriver::unexpected("a daemon-to-client family", payload.kind.as_str()).into())
        }
    }
}

fn deliver<M: WireCodec + Directed>(
    driver: &mut ClientDriver,
    payload: &Payload,
) -> Result<Option<(M, Option<Correlation>)>, ConnectError> {
    match driver.decode::<M>(payload)? {
        Delivery::Deliver(delivered) => {
            let correlation = delivered.correlation();
            Ok(Some((delivered.msg, correlation)))
        }
        // A daemon refuses a client's opener; a client opens nothing the
        // daemon sends, so neither side of this arm reaches it.
        Delivery::DroppedAfterCancel | Delivery::RefuseStream { .. } => Ok(None),
    }
}

/// The driver admitted the arm only with the correlation its class
/// declares, so the envelope alone says which shape it is.
fn sort<M>(
    msg: M,
    correlation: Option<Correlation>,
    reply: fn(M) -> Reply,
    item: Option<fn(M) -> StreamItem>,
) -> Result<Event, ConnectError> {
    match (correlation, item) {
        (Some(Correlation::Request(request)), _) => Ok(Event::Reply {
            request,
            reply: reply(msg),
        }),
        (Some(Correlation::Stream(stream)), Some(item)) => Ok(Event::Item {
            stream,
            item: item(msg),
        }),
        (found, _) => Err(ClientDriver::unexpected(
            "a reply or a stream item envelope",
            format!("{found:?}"),
        )
        .into()),
    }
}

fn sort_item<M>(
    msg: M,
    correlation: Option<Correlation>,
    item: fn(M) -> StreamItem,
) -> Result<Event, ConnectError> {
    match correlation {
        Some(Correlation::Stream(stream)) => Ok(Event::Item {
            stream,
            item: item(msg),
        }),
        found => {
            Err(ClientDriver::unexpected("a stream item envelope", format!("{found:?}")).into())
        }
    }
}
