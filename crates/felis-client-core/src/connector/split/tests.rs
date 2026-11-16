use std::time::Duration;

use felis_protocol::{
    ConnectionMode, MinorGated as _, codec,
    messages::{
        ConnToClientMsg, Correlation, GridMsg, InputMsg, MAX_PASTE_BYTES, MAX_SEARCH_PATTERN_BYTES,
        OpsToClientMsg, OpsToDaemonMsg, RequestId, SearchOptions, SearchSource, SearchToClientMsg,
        SearchToDaemonMsg, SessionToDaemonMsg, StreamErrorReason, Subject,
    },
};
use felis_transport::{FrameReader, FrameWriter};
use tokio::io::{DuplexStream, ReadHalf, WriteHalf};

use super::{EventReader, EventWriter, Outbox, SendError};
use crate::connector::{ConnectError, Connection, Event, Reply, StreamItem};
use crate::outgoing::OutgoingFrame;
use crate::stream::OpenFrom;

const PATIENCE: Duration = Duration::from_secs(10);

type Split = (
    EventReader<ReadHalf<DuplexStream>>,
    Outbox,
    EventWriter<WriteHalf<DuplexStream>>,
);
type PeerRead = FrameReader<ReadHalf<DuplexStream>>;
type PeerWrite = FrameWriter<WriteHalf<DuplexStream>>;

/// An attached window connection split three ways, and the daemon's end
/// of its wire.
fn attached_window() -> (Split, PeerRead, PeerWrite) {
    attached_window_at(felis_protocol::PROTOCOL_MINOR)
}

fn attached_window_at(effective_minor: u16) -> (Split, PeerRead, PeerWrite) {
    let (client, peer) = tokio::io::duplex(64 * 1024);
    let (read, write) = tokio::io::split(client);
    let mut conn = Connection::from_halves(
        FrameReader::new(read),
        FrameWriter::new(write, effective_minor),
        ConnectionMode::Window,
    );
    conn.driver.attached();
    let (peer_read, peer_write) = tokio::io::split(peer);
    (
        conn.into_split(),
        FrameReader::new(peer_read),
        FrameWriter::at_build_minor(peer_write),
    )
}

fn query(pattern: &str) -> SearchToDaemonMsg {
    SearchToDaemonMsg::Query {
        query: pattern.to_owned(),
        options: SearchOptions::default(),
        source: SearchSource::Scrollback,
        session: None,
    }
}

fn a_match() -> SearchToClientMsg {
    SearchToClientMsg::Match {
        line_index: 3,
        text: "x".to_owned(),
        byte_spans: Vec::new(),
        col_spans: Vec::new(),
        anchor: None,
    }
}

async fn next(
    reader: &mut EventReader<ReadHalf<DuplexStream>>,
) -> Result<Option<Event>, ConnectError> {
    tokio::time::timeout(PATIENCE, reader.next())
        .await
        .expect("the reader answered")
}

fn correlation_of(frame: &OutgoingFrame) -> Option<Correlation> {
    codec::peek_correlation(bytes::Bytes::copy_from_slice(&frame.frame().body()))
        .expect("a well-formed envelope")
}

#[tokio::test]
async fn a_search_streams_its_items_and_terminal_as_events() {
    let ((mut reader, outbox, _writer), _peer_read, mut peer_write) = attached_window();
    let stream = outbox
        .open_stream(&query("x"), OpenFrom::Attached)
        .expect("opened");

    peer_write
        .send_correlated(&a_match(), Correlation::stream(stream))
        .await
        .unwrap();
    peer_write
        .send(&ConnToClientMsg::End {
            stream_id: stream,
            count: 1,
        })
        .await
        .unwrap();

    assert_eq!(
        next(&mut reader).await.unwrap(),
        Some(Event::Item {
            stream,
            item: StreamItem::Search(a_match()),
        })
    );
    assert_eq!(
        next(&mut reader).await.unwrap(),
        Some(Event::End { stream, count: 1 })
    );
}

#[tokio::test]
async fn a_reply_and_a_refusal_name_the_request_they_answer() {
    let ((mut reader, outbox, _writer), _peer_read, mut peer_write) = attached_window();
    let listed = outbox.request(&OpsToDaemonMsg::List).expect("queued");
    let refused = outbox.request(&OpsToDaemonMsg::List).expect("queued");

    peer_write
        .send_correlated(
            &OpsToClientMsg::Listed {
                sessions: Vec::new(),
            },
            Correlation::request(listed),
        )
        .await
        .unwrap();
    peer_write
        .send(&ConnToClientMsg::Error {
            subject: Subject::Request(refused),
            reason: StreamErrorReason::Unavailable,
            detail: "busy".to_owned(),
        })
        .await
        .unwrap();

    assert_eq!(
        next(&mut reader).await.unwrap(),
        Some(Event::Reply {
            request: listed,
            reply: Reply::Ops(OpsToClientMsg::Listed {
                sessions: Vec::new()
            }),
        })
    );
    assert_eq!(
        next(&mut reader).await.unwrap(),
        Some(Event::Refused {
            request: refused,
            reason: StreamErrorReason::Unavailable,
            detail: "busy".to_owned(),
        })
    );
}

#[tokio::test]
async fn a_frame_the_driver_refuses_ends_the_reader_with_an_error() {
    let ((mut reader, _outbox, _writer), _peer_read, mut peer_write) = attached_window();
    let unopened = felis_protocol::messages::StreamId::new(7).unwrap();
    peer_write
        .send_correlated(&a_match(), Correlation::stream(unopened))
        .await
        .unwrap();

    assert!(matches!(
        next(&mut reader).await,
        Err(ConnectError::Driver(_))
    ));
}

#[tokio::test]
async fn an_uncorrelated_push_arrives_as_its_family() {
    let ((mut reader, _outbox, _writer), _peer_read, mut peer_write) = attached_window();
    peer_write.send(&GridMsg::RehydrateEnd).await.unwrap();

    assert_eq!(
        next(&mut reader).await.unwrap(),
        Some(Event::Grid(GridMsg::RehydrateEnd))
    );
}

#[test]
fn clones_of_an_outbox_queue_requests_in_id_order() {
    let ((_reader, outbox, writer), _peer_read, _peer_write) = attached_window();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let outbox = outbox.clone();
            scope.spawn(move || {
                for _ in 0..50 {
                    outbox.request(&OpsToDaemonMsg::List).expect("queued");
                }
            });
        }
    });

    let ids: Vec<u64> = std::iter::from_fn(|| writer.try_next())
        .map(|frame| match correlation_of(&frame) {
            Some(Correlation::Request(id)) => id.get(),
            other => panic!("a request envelope, not {other:?}"),
        })
        .collect();
    assert_eq!(ids, (1..=200).collect::<Vec<_>>());
}

#[test]
fn an_unsendable_request_takes_no_id() {
    let ((_reader, outbox, writer), _peer_read, _peer_write) = attached_window();
    let too_long = "x".repeat(MAX_SEARCH_PATTERN_BYTES + 1);

    assert!(matches!(
        outbox.open_stream(&query(&too_long), OpenFrom::Attached),
        Err(SendError::OverLimit { .. })
    ));
    let opened = outbox
        .open_stream(&query("x"), OpenFrom::Attached)
        .expect("opened");

    assert_eq!(opened.get(), 1);
    assert_eq!(std::iter::from_fn(|| writer.try_next()).count(), 1);
}

#[tokio::test]
async fn a_full_queue_loses_the_connection_for_every_later_send_and_the_reader() {
    let ((mut reader, outbox, _writer), _peer_read, _peer_write) = attached_window();
    let paste = InputMsg::Paste(vec![b'x'; 64 * 1024]);
    let full = loop {
        match outbox.send(OutgoingFrame::input(&paste).unwrap()) {
            Ok(()) => {}
            Err(err) => break err,
        }
    };

    assert!(matches!(full, SendError::Full(_)));
    assert!(outbox.is_lost());
    assert!(matches!(
        outbox.send(OutgoingFrame::ordered(&SessionToDaemonMsg::Detach).unwrap()),
        Err(SendError::Lost)
    ));
    assert!(matches!(
        outbox.request(&OpsToDaemonMsg::List),
        Err(SendError::Lost)
    ));
    assert!(matches!(
        next(&mut reader).await,
        Err(ConnectError::SendLost)
    ));
}

#[tokio::test]
async fn the_writer_flushes_what_was_queued_before_the_last_outbox_dropped() {
    let ((_reader, outbox, writer), mut peer_read, _peer_write) = attached_window();
    outbox
        .send(OutgoingFrame::ordered(&SessionToDaemonMsg::Detach).unwrap())
        .unwrap();
    let clone = outbox.clone();
    drop(outbox);
    drop(clone);

    tokio::time::timeout(PATIENCE, writer.run())
        .await
        .expect("the writer stopped")
        .expect("wrote");
    let frame = peer_read.next_frame().await.unwrap().expect("the detach");
    let detach: SessionToDaemonMsg = codec::decode(&frame.body).unwrap();
    assert_eq!(detach, SessionToDaemonMsg::Detach);
}

#[tokio::test]
async fn dropping_a_writer_before_it_drained_loses_the_connection_and_wakes_the_reader() {
    let ((mut reader, outbox, writer), _peer_read, _peer_write) = attached_window();
    let parked = tokio::spawn(async move { reader.next().await });
    tokio::task::yield_now().await;
    drop(writer);

    let read = tokio::time::timeout(PATIENCE, parked)
        .await
        .expect("the reader woke")
        .unwrap();
    assert!(matches!(read, Err(ConnectError::SendLost)));
    assert!(matches!(
        outbox.send(OutgoingFrame::ordered(&SessionToDaemonMsg::Detach).unwrap()),
        Err(SendError::Lost)
    ));
}

#[tokio::test]
async fn a_writer_that_drained_leaves_the_reader_reading() {
    let ((mut reader, outbox, writer), _peer_read, mut peer_write) = attached_window();
    drop(outbox);
    tokio::time::timeout(PATIENCE, writer.run())
        .await
        .expect("the writer stopped")
        .expect("wrote");
    peer_write.send(&GridMsg::RehydrateEnd).await.unwrap();

    assert_eq!(
        next(&mut reader).await.unwrap(),
        Some(Event::Grid(GridMsg::RehydrateEnd))
    );
}

#[test]
fn request_ids_are_issued_by_the_shared_driver() {
    let ((_reader, outbox, _writer), _peer_read, _peer_write) = attached_window();
    assert_eq!(
        outbox.request(&OpsToDaemonMsg::List).unwrap(),
        RequestId::new(1).unwrap()
    );
}

#[test]
fn an_over_limit_paste_is_refused_with_its_limit_and_queues_nothing() {
    let ((_reader, outbox, writer), _peer_read, _peer_write) = attached_window();
    let paste = InputMsg::Paste(vec![b'x'; MAX_PASTE_BYTES + 1]);

    match outbox.send_input(&paste) {
        Err(SendError::OverLimit { len, cap, .. }) => {
            assert_eq!((len, cap), (MAX_PASTE_BYTES + 1, MAX_PASTE_BYTES));
        }
        other => panic!("expected OverLimit, got {other:?}"),
    }
    assert!(!outbox.is_lost());
    assert!(writer.try_next().is_none());
}

#[test]
fn input_the_daemon_predates_is_refused_and_queues_nothing() {
    let ((_reader, outbox, writer), _peer_read, _peer_write) = attached_window_at(2);
    let announce = InputMsg::AnnounceOutput { enabled: true };

    match outbox.send_input(&announce) {
        Err(SendError::MinorTooOld {
            needs, effective, ..
        }) => assert_eq!((needs, effective), (announce.requires().minor, 2)),
        other => panic!("expected MinorTooOld, got {other:?}"),
    }
    assert!(!outbox.is_lost());
    assert!(writer.try_next().is_none());
}

#[test]
fn a_session_message_is_queued_as_its_family() {
    let ((_reader, outbox, writer), _peer_read, _peer_write) = attached_window();
    outbox.send_session(&SessionToDaemonMsg::Detach).unwrap();

    let frame = writer.try_next().expect("queued");
    let detach: SessionToDaemonMsg = codec::decode(&*frame.frame().body()).unwrap();
    assert_eq!(detach, SessionToDaemonMsg::Detach);
}
